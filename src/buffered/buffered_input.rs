// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::TryReserveError;
use std::io::Error;
use std::io::ErrorKind;
use std::io::SeekFrom;
use std::sync::Arc;

use crate::Buffer;
use crate::Input;
use crate::SeekError;
use crate::Seekable;
use crate::SeekableInput;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult as Result;
use crate::buffered::DEFAULT_BUFFER_CAPACITY;
use crate::buffered::EnsuredBufferedInput;
use crate::util::SliceRange;

#[path = "internal.rs"]
mod internal;

use internal::ensure_available_impl;
use internal::fill_more_impl;
use internal::fill_until_impl;
use internal::read_fully_unchecked_impl;
use internal::read_unchecked_impl;

/// Buffered item input over a wrapped input source.
///
/// This type owns a wrapped input object and an internal item buffer. It keeps
/// unread items in `buffer[position..limit]` so callers can inspect or consume
/// the current item window before refilling it.
///
/// `BufferedInput` is deliberately item-oriented. It performs no binary
/// decoding, text decoding, or record parsing; higher-level stream adapters can
/// build those concerns on top of [`Self::ensure_available`],
/// [`Self::copy_unread_to`], and [`Self::read_unchecked`]. The type also
/// implements [`Input`] and [`Seekable`] directly, so it can be passed to
/// item-oriented APIs without converting through standard byte traits.
///
/// If a delegated seek or position query fails while items remain in the
/// retained window, the window is discarded and position-dependent operations
/// fail with [`ErrorKind::InvalidData`] until an absolute seek succeeds. An
/// uncertain read failure latches the same guard while retaining any confirmed
/// unread prefix for consumption or decomposition.
///
/// # Examples
///
/// ```
/// use qubit_io::BufferedInput;
/// use qubit_io::Input;
/// use std::io::Cursor;
///
/// let mut input = BufferedInput::new(Cursor::new(b"abc"));
/// let mut output = [0; 2];
/// assert_eq!(Input::read(&mut input, &mut output).unwrap(), 2);
/// assert_eq!(&output, b"ab");
/// ```
///
/// # Type Parameters
///
/// - `I`: Wrapped item input type.
#[must_use]
#[derive(Debug)]
pub struct BufferedInput<I>
where
    I: Input,
    I::Item: Clone + Default,
{
    /// Input supplying items to the buffer.
    inner: I,
    /// Storage retaining fetched but unread items.
    buffer: Buffer<I::Item>,
    /// Whether a failed seek made the retained window's position uncertain.
    position_invalid: bool,
    /// Original uncertain read failure retained for later rejection errors.
    position_error: Option<Arc<TransferError>>,
}

impl<I> BufferedInput<I>
where
    I: Input,
    I::Item: Clone + Default,
{
    /// Creates a buffered item input with the default capacity.
    ///
    /// # Parameters
    ///
    /// - `inner`: Input object wrapped by this buffer.
    ///
    /// # Returns
    ///
    /// Returns a new buffered item input whose internal buffer has at least
    /// `DEFAULT_BUFFER_CAPACITY` items.
    ///
    /// # Panics
    ///
    /// Panics if `I::Item::default()` or `I::Item::clone()` panics, or the
    /// default backing length exceeds [`Vec`]'s supported capacity.
    #[inline(always)]
    pub fn new(inner: I) -> Self {
        Self::with_capacity(inner, DEFAULT_BUFFER_CAPACITY)
    }

    /// Creates a buffered item input with at least the requested capacity.
    ///
    /// The actual capacity is raised to `1` when the requested value is `0`.
    ///
    /// # Parameters
    ///
    /// - `inner`: Input object wrapped by this buffer.
    /// - `capacity`: Requested internal buffer capacity, in items.
    ///
    /// # Returns
    ///
    /// Returns a new buffered item input whose internal buffer capacity is
    /// `capacity.max(1)`.
    ///
    /// # Panics
    ///
    /// Panics if `I::Item::default()` or `I::Item::clone()` panics, or the
    /// requested backing length exceeds [`Vec`]'s supported capacity.
    #[inline]
    pub fn with_capacity(inner: I, capacity: usize) -> Self {
        Self {
            inner,
            buffer: Buffer::with_capacity(capacity),
            position_invalid: false,
            position_error: None,
        }
    }

    /// Tries to create a buffered item input with a requested capacity.
    ///
    /// # Parameters
    ///
    /// - `inner`: Input supplying items to the buffer.
    /// - `capacity`: Requested internal buffer capacity in items.
    ///
    /// # Returns
    ///
    /// Returns a buffered item input whose actual capacity is
    /// `capacity.max(1)`.
    ///
    /// # Errors
    ///
    /// Returns the allocation error when the backing buffer cannot be
    /// allocated.
    ///
    /// # Panics
    ///
    /// Panics if initializing the backing buffer requires
    /// `I::Item::default()` or `I::Item::clone()` and either operation panics.
    #[inline]
    pub fn try_with_capacity(inner: I, capacity: usize) -> std::result::Result<Self, TryReserveError> {
        Ok(Self {
            inner,
            buffer: Buffer::try_with_capacity(capacity)?,
            position_invalid: false,
            position_error: None,
        })
    }

    /// Ensures that an input is buffered.
    ///
    /// # Parameters
    ///
    /// - `input`: Input to keep or wrap.
    ///
    /// # Returns
    ///
    /// [`EnsuredBufferedInput::AlreadyBuffered`] when `input` already reports
    /// buffered status, or [`EnsuredBufferedInput::Buffered`] wrapping `input`
    /// in [`BufferedInput`] otherwise.
    ///
    /// This check only observes [`Input::is_buffered`]. Standard-library
    /// [`std::io::BufReader`] values use the blanket [`std::io::Read`]
    /// implementation and are therefore not detected.
    ///
    /// # Panics
    ///
    /// Panics while wrapping an unbuffered input if `I::Item::default()` or
    /// `I::Item::clone()` panics, or the default backing length exceeds
    /// [`Vec`]'s supported capacity.
    #[inline]
    pub fn ensure(input: I) -> EnsuredBufferedInput<I> {
        if input.is_buffered() {
            EnsuredBufferedInput::AlreadyBuffered(input)
        } else {
            EnsuredBufferedInput::Buffered(Self::new(input))
        }
    }

    /// Ensures that an input is buffered and boxes the resulting input.
    ///
    /// # Type Parameters
    ///
    /// - `'a`: Lifetime required for the returned trait object.
    ///
    /// # Parameters
    ///
    /// - `input`: Concrete input to keep or wrap.
    ///
    /// # Returns
    ///
    /// A boxed input trait object. The original input is boxed directly when it
    /// already reports buffered status; otherwise it is first wrapped in
    /// [`BufferedInput`].
    ///
    /// This check only observes [`Input::is_buffered`]. Standard-library
    /// [`std::io::BufReader`] values use the blanket [`std::io::Read`]
    /// implementation and are therefore not detected.
    ///
    /// # Panics
    ///
    /// Panics while wrapping an unbuffered input if `I::Item::default()` or
    /// `I::Item::clone()` panics, or the default backing length exceeds
    /// [`Vec`]'s supported capacity.
    #[inline]
    #[must_use = "the boxed input must be retained or used"]
    pub fn ensure_boxed<'a>(input: I) -> Box<dyn Input<Item = I::Item> + 'a>
    where
        I: 'a,
        I::Item: 'a,
    {
        if input.is_buffered() {
            Box::new(input)
        } else {
            Box::new(Self::new(input))
        }
    }

    /// Returns a shared reference to the wrapped input object.
    ///
    /// # Returns
    ///
    /// Returns a shared reference to the inner input object.
    #[inline(always)]
    #[must_use]
    pub const fn inner(&self) -> &I {
        &self.inner
    }

    /// Returns an exclusive reference to the wrapped input object.
    ///
    /// Mutating the wrapped object directly may invalidate assumptions about
    /// items already buffered by this value.
    ///
    /// # Returns
    ///
    /// Returns an exclusive reference to the wrapped input object.
    #[inline(always)]
    #[must_use]
    pub fn inner_mut(&mut self) -> &mut I {
        &mut self.inner
    }

    /// Consumes this buffered input and returns the wrapped input object plus
    /// its buffer.
    ///
    /// This method performs no I/O or recovery, and the returned tuple carries
    /// no latched diagnostic. Units that have already been read from the
    /// wrapped input but not consumed by this buffered input remain in the
    /// readable window of the returned buffer. Sequentially concatenate that
    /// window and the returned input only when the source position is known and
    /// the window is valid; consume the window before reading from the input,
    /// whose physical position may already be ahead of those items. If position
    /// or continuity is uncertain, preserve the original error and a reliable
    /// checkpoint, establish continuity, and recover to a confirmed boundary
    /// before resuming. Do not infer recovery from this tuple.
    ///
    /// # Returns
    ///
    /// Returns the wrapped input object and the buffer holding unread items in
    /// logical read order.
    #[inline(always)]
    #[must_use = "the returned inner input and unread buffer must be handled"]
    pub fn into_parts(self) -> (I, Buffer<I::Item>) {
        (self.inner, self.buffer)
    }

    /// Returns the internal buffer capacity.
    ///
    /// # Returns
    ///
    /// The total number of items that can be held by the internal buffer.
    #[inline(always)]
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.buffer.capacity()
    }

    /// Returns the number of unread items currently buffered.
    ///
    /// # Returns
    ///
    /// Returns the length of `buffer[position..limit]`, in items.
    #[inline(always)]
    #[must_use]
    pub fn unread_len(&self) -> usize {
        self.buffer.available()
    }

    /// Returns the currently buffered unread items.
    ///
    /// # Returns
    ///
    /// Returns the `buffer[position..limit]` unread item window. The slice may
    /// be empty when no items are currently buffered.
    #[inline(always)]
    #[must_use]
    pub fn unread(&self) -> &[I::Item] {
        self.buffer.readable()
    }

    /// Tries to ensure that the internal buffer has at least `capacity` items.
    ///
    /// Buffered unread items are preserved and this method performs no I/O.
    ///
    /// # Parameters
    ///
    /// - `capacity`: Required total buffer capacity.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after the requested capacity is available.
    ///
    /// # Errors
    ///
    /// Returns the original allocation error when the buffer cannot grow.
    ///
    /// # Panics
    ///
    /// Panics if growing the buffer requires `I::Item::default()` or
    /// `I::Item::clone()` and either operation panics.
    #[inline(always)]
    pub fn try_reserve_capacity(
        &mut self,
        capacity: usize,
    ) -> std::result::Result<(), std::collections::TryReserveError> {
        self.buffer.try_reserve_capacity(capacity)
    }

    /// Advances the unread cursor without checking bounds.
    ///
    /// # Parameters
    ///
    /// - `count`: Number of currently unread items to consume.
    ///
    /// # Panics
    ///
    /// Panics in debug builds if `count > self.unread_len()`.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `count <= self.unread_len()`.
    #[inline(always)]
    pub unsafe fn consume(&mut self, count: usize) {
        // SAFETY: The caller guarantees that `count` is within the readable
        // input window.
        unsafe {
            self.buffer.consume(count);
        }
    }

    /// Copies unread items into an indexed output range without consuming them.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination storage that receives a copy of unread items.
    /// - `output_index`: Start index inside `output`.
    /// - `count`: Number of unread items to copy.
    ///
    /// # Panics
    ///
    /// Panics if cloning an unread item panics. Debug builds also panic if the
    /// output range does not fit or `count` exceeds the unread item count.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `output_index..output_index + count` is
    /// a valid range inside `output`, that the addition does not overflow, that
    /// `count <= self.unread_len()`, and that the destination range does not
    /// overlap with the unread range stored inside this buffer.
    #[inline]
    pub unsafe fn copy_unread_to(&self, output: &mut [I::Item], output_index: usize, count: usize) {
        debug_assert!(
            SliceRange::range_fits(output.len(), output_index, count),
            "unchecked unread destination range exceeds output buffer"
        );
        debug_assert!(
            count <= self.buffer.available(),
            "unchecked unread copy exceeds available buffer items"
        );
        unsafe {
            let source = self.buffer.readable().get_unchecked(..count);
            let output = output.get_unchecked_mut(output_index..output_index + count);
            output.clone_from_slice(source);
        }
    }

    /// Refills the internal buffer after preserving unread items.
    ///
    /// Consumed items may be discarded, and unread items may be moved to the
    /// front of the buffer before the wrapped reader is called.
    ///
    /// # Returns
    ///
    /// Returns `Ok(true)` if at least one item was appended, or `Ok(false)` if
    /// this read returned zero items. A zero read can mean temporary
    /// unavailability as well as EOF.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidData`] if the wrapped input reports an
    /// invalid read count. Other errors from the wrapped reader are returned
    /// with their reported kind and original I/O leaf. A direct error leaves
    /// readable items available. Only direct I/O `Interrupted` errors with
    /// `Exact(0)` progress are retried, and only when a bounded scan completes
    /// over the full source chain without finding a structured recovery
    /// refusal. Partial or uncertain progress, an incomplete scan, and a
    /// structured recovery refusal stop without retrying.
    /// Returns [`ErrorKind::InvalidInput`] when the buffer is already full and
    /// no unread items have been consumed; callers must consume buffered items
    /// before refilling in that state. Returns [`ErrorKind::InvalidData`] if a
    /// previous seek failure or uncertain read left the wrapped input position
    /// unknown.
    #[inline(always)]
    pub fn fill_more(&mut self) -> Result<bool> {
        self.ensure_position_valid()?;
        let result = fill_more_impl(&mut self.inner, &mut self.buffer);
        result.map_err(|error| self.latch_position_unknown(error))
    }

    /// Refills the buffer until at least `count` unread items are available.
    ///
    /// This method may discard consumed items or move unread items to the front
    /// of the buffer before reading more data. It stops as soon as the unread
    /// window reaches `count` items or a refill returns zero.
    ///
    /// # Parameters
    ///
    /// - `count`: Minimum number of unread items required.
    ///
    /// # Returns
    ///
    /// Returns `Ok(true)` if at least `count` unread items are buffered.
    /// `Ok(false)` means a refill returned zero before the requested item count
    /// became available. A nonempty request already satisfied by the unread
    /// window performs no refill. If a refill returns zero before the count is
    /// met, this method returns `false` and keeps the partial unread window;
    /// zero can mean temporary unavailability as well as EOF.
    ///
    /// A request larger than the buffer capacity returns an error without
    /// changing the unread window. A nonempty refill that returns zero before
    /// `count` items are available leaves the partial window readable; zero
    /// can mean temporary unavailability and does not establish permanent EOF.
    /// Errors from the wrapped input, including
    /// [`ErrorKind::UnexpectedEof`], also leave already readable items in the
    /// window. If an earlier refill succeeded before a later refill fails, the
    /// returned error includes that successful progress and any valid prefix
    /// reported by the failing read; progress counts items added during this
    /// call, not items already in the unread window. A zero request is already
    /// satisfied and performs no refill; the same is true when the unread
    /// window already contains `count` items.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidInput`] when `count` exceeds the internal
    /// buffer capacity. Returns [`ErrorKind::InvalidData`] if the wrapped
    /// reader reports more items than the spare buffer range could hold.
    /// Returns errors produced by the wrapped reader while refilling the
    /// buffer, preserving its readable items. For a legal wrapped-input error,
    /// the reported kind and original I/O leaf are preserved. Only direct I/O
    /// `Interrupted` errors with `Exact(0)` progress are retried, and only when
    /// a bounded scan completes over the full source chain without finding a
    /// structured recovery refusal. Partial or uncertain progress, an
    /// incomplete scan, and a structured recovery refusal stop without retry;
    /// an earlier successful refill is included in the returned progress. An
    /// invalid progress report is normalized to `InvalidData`, bounded by the
    /// actual spare request for that read, and only its confirmed amount is
    /// added to the readable prefix. An `AtLeast` result latches the source
    /// position, so later source reads are rejected until an absolute seek
    /// succeeds. Also returns [`ErrorKind::InvalidData`]
    /// if a previous seek failure or uncertain read left the wrapped input
    /// position unknown.
    #[inline(always)]
    pub fn fill_until(&mut self, count: usize) -> Result<bool> {
        if count > self.capacity() {
            return fill_until_impl(&mut self.inner, &mut self.buffer, count);
        }
        if count != 0 && self.buffer.available() < count {
            self.ensure_position_valid()?;
        }
        let result = fill_until_impl(&mut self.inner, &mut self.buffer, count);
        result.map_err(|error| self.latch_position_unknown(error))
    }

    /// Ensures that at least `count` unread items are available.
    ///
    /// Unlike [`Self::fill_until`], this method treats a nonempty zero read
    /// before the requested item count is available as
    /// [`ErrorKind::UnexpectedEof`]. A zero read can mean temporary
    /// unavailability as well as EOF, so this error reports that this call
    /// failed to meet the request, not that the source has permanently ended.
    /// Any partial items buffered
    /// before that zero read are consumed so callers observe the same
    /// logical position as a failed exact read. A zero request or a request
    /// already satisfied by the unread window performs no refill. A request
    /// larger than capacity leaves the unread window unchanged. A direct input
    /// error with a valid progress report, including
    /// [`ErrorKind::UnexpectedEof`], preserves readable items, its reported
    /// kind and original I/O leaf, and any successful refill progress
    /// accumulated earlier in this call. That progress counts only items added
    /// during this operation, not items already in the unread window. A report
    /// beyond the actual spare request for that read is invalid: it becomes
    /// [`ErrorKind::InvalidData`], confirms zero items for that read, retains
    /// the readable window, and includes earlier valid refills in accumulated
    /// progress. Because the source position is then unknown, later source
    /// reads are rejected until an absolute seek succeeds.
    ///
    /// # Parameters
    ///
    /// - `count`: Minimum number of unread items required.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` once at least `count` unread items are available.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::UnexpectedEof`] if a nonempty refill returns zero
    /// before `count` items are available. This zero read may be temporary.
    /// The synthesized error consumes the insufficient unread window; its
    /// progress counts items successfully refilled during this call. A directly
    /// returned wrapped-input error with a valid progress report preserves its
    /// reported kind and original I/O leaf, includes earlier successful refill
    /// progress, and leaves the readable window available. A report beyond the
    /// actual spare request for that read is invalid and becomes
    /// [`ErrorKind::InvalidData`]. That read confirms zero items; earlier valid
    /// refills remain in accumulated progress, and the existing readable
    /// window is retained. The resulting uncertain progress latches the source
    /// position, so later source reads are rejected until an absolute seek
    /// succeeds.
    /// Returns [`ErrorKind::InvalidInput`] when `count`
    /// exceeds the internal buffer capacity. Returns [`ErrorKind::InvalidData`]
    /// if the wrapped reader reports more items than the spare buffer range
    /// could hold. Returns other errors produced by the wrapped reader while
    /// refilling the buffer. Only direct I/O `Interrupted` errors with
    /// `Exact(0)` progress are retried, and only when a bounded scan completes
    /// over the full source chain without a structured recovery refusal.
    /// Partial or uncertain progress, an incomplete scan, and a structured
    /// recovery refusal stop without retry. Errors include earlier successful
    /// refills in this operation's progress, but not items already in the
    /// unread window.
    /// Returns [`ErrorKind::InvalidData`] if a previous seek failure left the
    /// wrapped input position unknown.
    #[inline(always)]
    pub fn ensure_available(&mut self, count: usize) -> Result<()> {
        if count > self.capacity() {
            return ensure_available_impl(&mut self.inner, &mut self.buffer, count);
        }
        if count != 0 && self.buffer.available() < count {
            self.ensure_position_valid()?;
        }
        let result = ensure_available_impl(&mut self.inner, &mut self.buffer, count);
        result.map_err(|error| self.latch_position_unknown(error))
    }

    /// Reads items through the internal buffer into an indexed output range.
    ///
    /// If the internal buffer is empty and `count` is at least as large as the
    /// internal buffer capacity, the read is delegated directly to the wrapped
    /// reader to avoid an unnecessary copy. Otherwise, items are served from
    /// the internal buffer.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination storage that receives items.
    /// - `output_index`: Start index inside `output`.
    /// - `count`: Maximum number of items to read.
    ///
    /// # Returns
    ///
    /// Returns the number of items written into
    /// `output[output_index..output_index + count]`. A return value of `0`
    /// means that `count` was zero or EOF was reached before any items were
    /// read.
    ///
    /// # Errors
    ///
    /// Returns any I/O error produced by the wrapped reader. Returns
    /// [`ErrorKind::InvalidData`] if the wrapped reader reports more items
    /// than the requested destination range could hold or a previous seek
    /// failure left the wrapped input position unknown. A buffered read retries
    /// only direct I/O `Interrupted` errors with `Exact(0)` progress when a
    /// bounded source-chain scan completes without a structured recovery
    /// refusal. An incomplete scan or refusal may be returned as `Interrupted`.
    /// Refills use this rule; direct delegated reads follow the wrapped input's
    /// single-read behavior.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors. Also panics in debug builds
    /// if the requested output range does not fit.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `output_index..output_index + count` is
    /// a valid range inside `output` and that the addition does not overflow.
    #[inline(always)]
    pub unsafe fn read_unchecked(
        &mut self,
        output: &mut [I::Item],
        output_index: usize,
        count: usize,
    ) -> Result<usize> {
        if count != 0 && self.buffer.available() == 0 {
            self.ensure_position_valid()?;
        }
        // SAFETY: Forwarded from the caller.
        let result = unsafe { read_unchecked_impl(&mut self.inner, &mut self.buffer, output, output_index, count) };
        result.map_err(|error| self.latch_position_unknown(error))
    }

    /// Reads items into the full output slice.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination storage.
    ///
    /// # Returns
    ///
    /// Returns the number of items read into `output`.
    ///
    /// # Errors
    ///
    /// Returns the input error reported by the implementation, or
    /// [`ErrorKind::InvalidData`] if a previous seek failure left the wrapped
    /// input position unknown.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors.
    #[inline(always)]
    pub fn read(&mut self, output: &mut [I::Item]) -> Result<usize> {
        // SAFETY: The caller ensured the destination slice is valid.
        unsafe { self.read_unchecked(output, 0, output.len()) }
    }

    /// Reads items through the internal buffer until the target range is full
    /// or EOF is reached.
    ///
    /// Buffered unread items are copied first. If the remaining destination
    /// range is at least as large as the internal buffer capacity, the
    /// remaining read is delegated directly to the wrapped input to avoid
    /// refilling and draining the internal buffer.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination storage that receives items.
    /// - `output_index`: Start index inside `output`.
    /// - `count`: Maximum number of items to read.
    ///
    /// # Returns
    ///
    /// Returns the number of items written into
    /// `output[output_index..output_index + count]`.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidData`] if the wrapped reader reports more
    /// items than requested or a previous seek failure left the wrapped input
    /// position unknown. Other errors from the wrapped reader, including
    /// `Interrupted` errors ineligible for retry, are returned.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors. Also panics in debug builds
    /// if the requested output range does not fit.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `output_index..output_index + count` is a
    /// valid range inside `output` and that the addition does not overflow.
    #[inline(always)]
    pub unsafe fn read_fully_unchecked(
        &mut self,
        output: &mut [I::Item],
        output_index: usize,
        count: usize,
    ) -> Result<usize> {
        if count != 0 && self.buffer.available() < count {
            self.ensure_position_valid()?;
        }
        // SAFETY: Forwarded from the caller.
        let result =
            unsafe { read_fully_unchecked_impl(&mut self.inner, &mut self.buffer, output, output_index, count) };
        result.map_err(|error| self.latch_position_unknown(error))
    }

    /// Reads items into the full output slice until it is full or EOF is
    /// reached.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination storage to fill as far as possible.
    ///
    /// # Returns
    ///
    /// Returns the number of items written into `output`.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidData`] if the buffered position is invalid
    /// or the wrapped input reports an invalid read count. Other errors from
    /// the wrapped reader, including `Interrupted` errors ineligible for
    /// retry, are returned.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors.
    #[inline(always)]
    pub fn read_fully(&mut self, output: &mut [I::Item]) -> Result<usize> {
        // SAFETY: The full output slice is a valid destination range.
        unsafe { self.read_fully_unchecked(output, 0, output.len()) }
    }

    /// Seeks the wrapped reader and discards buffered items after success.
    ///
    /// For [`SeekFrom::Current`], the offset is adjusted by the number of
    /// unread items already buffered, so seeking is relative to the logical
    /// position observed by callers of this buffered input.
    ///
    /// # Parameters
    ///
    /// - `position`: Target seek position.
    ///
    /// # Returns
    ///
    /// Returns the new absolute stream position reported by the wrapped reader,
    /// in items.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidInput`] if a [`SeekFrom::Current`] offset
    /// cannot be adjusted by the unread buffered item count. Returns any seek
    /// error produced by the wrapped reader. If a delegated seek or in-window
    /// position query fails while a window is retained, the window is discarded
    /// and an explicit successful absolute seek is required before continuing
    /// only when unread prefetched items were discarded. A consumed prefix is
    /// discarded on failure without invalidating the logical position.
    pub fn seek_to(&mut self, position: SeekFrom) -> std::result::Result<u64, SeekError>
    where
        I: SeekableInput,
    {
        if self.position_invalid {
            return match position {
                SeekFrom::Start(_) | SeekFrom::End(_) => match Seekable::seek_to(&mut self.inner, position) {
                    Ok(position) => {
                        self.discard_buffer();
                        self.position_invalid = false;
                        self.position_error = None;
                        Ok(position)
                    }
                    Err(error) => Err(error),
                },
                SeekFrom::Current(_) => Err(SeekError::primary(self.position_invalid_error(), None, None)),
            };
        }
        match position {
            SeekFrom::Current(offset) => {
                let previous_cursor = self.buffer.position();
                let target_cursor = if offset >= 0 {
                    let count = offset as u64;
                    if count > self.unread_len() as u64 {
                        None
                    } else {
                        Some(previous_cursor + count as usize)
                    }
                } else {
                    let count = offset.unsigned_abs();
                    if count > previous_cursor as u64 {
                        None
                    } else {
                        Some(previous_cursor - count as usize)
                    }
                };
                if let Some(target_cursor) = target_cursor {
                    let physical_position = match Seekable::seek_to(&mut self.inner, SeekFrom::Current(0)) {
                        Ok(position) => position,
                        Err(error) => {
                            self.invalidate_position_if_window_retained();
                            return Err(error);
                        }
                    };
                    let target_unread = self.buffer.limit() - target_cursor;
                    let Some(logical_position) = physical_position.checked_sub(target_unread as u64) else {
                        self.discard_buffer();
                        self.position_invalid = true;
                        self.position_error = None;
                        return Err(SeekError::primary(
                            Error::new(
                                ErrorKind::InvalidData,
                                "buffered unread items exceed wrapped input position",
                            ),
                            Some(physical_position),
                            None,
                        ));
                    };
                    if target_cursor > previous_cursor {
                        // SAFETY: The computed cursor is within the unread
                        // window.
                        unsafe { self.buffer.consume(target_cursor - previous_cursor) };
                    } else if target_cursor < previous_cursor {
                        // SAFETY: The computed cursor is within the retained
                        // prefix.
                        unsafe { self.buffer.rewind(previous_cursor - target_cursor) };
                    }
                    return Ok(logical_position);
                }
                let adjusted = self
                    .adjusted_current_offset(offset)
                    .map_err(|error| SeekError::primary(error, None, None))?;
                let position = match Seekable::seek_to(&mut self.inner, SeekFrom::Current(adjusted)) {
                    Ok(position) => position,
                    Err(error) => {
                        self.invalidate_position_if_window_retained();
                        return Err(error);
                    }
                };
                self.discard_buffer();
                Ok(position)
            }
            other => {
                // Absolute seeks currently delegate to the wrapped input and
                // discard the buffer. A future optimization could satisfy
                // SeekFrom::Start targets that fall inside the retained
                // backing buffer by moving only the buffer cursor, provided we
                // track or cheaply derive the absolute position of the
                // retained window.
                let position = match Seekable::seek_to(&mut self.inner, other) {
                    Ok(position) => position,
                    Err(error) => {
                        self.invalidate_position_if_window_retained();
                        return Err(error);
                    }
                };
                self.discard_buffer();
                Ok(position)
            }
        }
    }

    /// Returns the logical input position without discarding buffered items.
    ///
    /// The returned position is the wrapped input's current position minus the
    /// number of items currently unread in this buffer.
    ///
    /// # Returns
    ///
    /// Returns the logical stream position in input items.
    ///
    /// # Errors
    ///
    /// Returns any seek error produced while querying the wrapped input's
    /// current position. Returns [`ErrorKind::InvalidData`] if the wrapped
    /// input reports a position before the unread buffered window or a prior
    /// failed seek left its position unknown. A query error or inconsistent
    /// position discards the retained window; position remains invalid only
    /// if unread prefetched items were discarded. Recover an invalid position
    /// with a successful [`SeekFrom::Start`] or [`SeekFrom::End`] seek.
    #[inline]
    pub fn stream_position(&mut self) -> std::result::Result<u64, SeekError>
    where
        I: SeekableInput,
    {
        self.ensure_position_valid()
            .map_err(|error| SeekError::primary(Error::new(error.kind(), error), None, None))?;
        let position = match Seekable::seek_to(&mut self.inner, SeekFrom::Current(0)) {
            Ok(position) => position,
            Err(error) => {
                self.invalidate_position_if_window_retained();
                return Err(error);
            }
        };
        let unread = self.unread_len() as u64;
        position.checked_sub(unread).ok_or_else(|| {
            let error = Error::new(
                ErrorKind::InvalidData,
                "buffered unread items exceed wrapped input position",
            );
            self.invalidate_position_if_window_retained();
            SeekError::primary(error, Some(position), None)
        })
    }

    /// Rejects position-dependent operations while the logical position is
    /// unknown.
    fn ensure_position_valid(&self) -> Result<()> {
        if self.position_invalid {
            let error = self.position_error.as_ref().map_or_else(
                || self.position_invalid_error(),
                |cause| {
                    Error::new(
                        ErrorKind::InvalidData,
                        TransferError::recovery_required(Arc::clone(cause)),
                    )
                },
            );
            Err(TransferError::from_io(error, TransferProgress::Exact(0)))
        } else {
            Ok(())
        }
    }

    /// Latches an unknown wrapped-input position after an uncertain read.
    ///
    /// # Parameters
    ///
    /// - `error`: Transfer failure whose uncertain progress makes the source
    ///   position unknown.
    ///
    /// # Returns
    ///
    /// The original failure, retaining its cause for later recovery errors
    /// when its progress is uncertain.
    fn latch_position_unknown(&mut self, error: TransferError) -> TransferError {
        if matches!(error.progress(), TransferProgress::AtLeast(_)) {
            self.position_invalid = true;
            let progress = error.progress();
            let cause = Arc::new(error);
            self.position_error = Some(Arc::clone(&cause));
            TransferError::from_shared_cause(cause, progress)
        } else {
            error
        }
    }

    /// Creates the stable error returned until an absolute seek succeeds.
    fn position_invalid_error(&self) -> Error {
        Error::new(
            ErrorKind::InvalidData,
            "buffered input position is invalid; seek to an absolute position to recover",
        )
    }

    /// Discards a retained window and latches position invalidity when needed.
    fn invalidate_position_if_window_retained(&mut self) {
        let has_unread_items = !self.buffer.is_empty();
        self.discard_buffer();
        if has_unread_items {
            self.position_invalid = true;
            self.position_error = None;
        }
    }

    /// Adjusts a current seek offset to the wrapped input's physical position.
    ///
    /// # Parameters
    ///
    /// - `offset`: Relative offset in input items.
    ///
    /// # Returns
    ///
    /// Returns the adjusted offset passed to the wrapped input.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidInput`] if `offset` cannot be adjusted by
    /// the unread buffered item count. This local validation performs no I/O
    /// and does not affect a retained buffer window.
    #[inline]
    fn adjusted_current_offset(&self, offset: i64) -> std::io::Result<i64> {
        let unread = i64::try_from(self.unread_len())
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "buffered unread item count exceeds i64"))?;
        offset.checked_sub(unread).ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidInput,
                "current seek offset underflows after buffered adjustment",
            )
        })
    }

    /// Invalidates all buffered items.
    ///
    /// After this call, the buffer is considered empty and subsequent reads
    /// will refill it from the wrapped input.
    #[inline(always)]
    fn discard_buffer(&mut self) {
        self.buffer.clear();
    }
}

impl<I> Input for BufferedInput<I>
where
    I: Input,
    I::Item: Clone + Default,
{
    /// Item type produced by the buffered input.
    type Item = I::Item;

    /// Reports that this input already buffers items internally.
    ///
    /// # Returns
    ///
    /// Always returns `true`.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        true
    }

    /// Reads items through the internal buffer.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination item slice.
    /// - `output_index`: Starting destination index.
    /// - `count`: Maximum number of items to read.
    ///
    /// # Returns
    ///
    /// Returns the number of items read.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidData`] if the wrapped input reports an
    /// invalid count. Other errors are propagated from the wrapped input.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors. Also panics in debug builds
    /// if the requested output range does not fit.
    ///
    /// # Safety
    ///
    /// The range `output_index..output_index + count` must be valid for
    /// `output`.
    #[inline(always)]
    unsafe fn read_unchecked(&mut self, output: &mut [I::Item], output_index: usize, count: usize) -> Result<usize> {
        // SAFETY: Forwarded from the trait caller.
        unsafe { BufferedInput::read_unchecked(self, output, output_index, count) }
    }

    /// Reads items into the full output slice.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination item slice.
    ///
    /// # Returns
    ///
    /// Returns the number of items read.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidData`] if the wrapped input reports an
    /// invalid count. Other errors are propagated from the wrapped input.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors.
    #[inline(always)]
    fn read(&mut self, output: &mut [I::Item]) -> Result<usize> {
        BufferedInput::read(self, output)
    }

    /// Reads items through the internal buffer until the target range is full
    /// or EOF is reached.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination item slice.
    /// - `index`: Starting destination index.
    /// - `count`: Number of items requested.
    ///
    /// # Returns
    ///
    /// Returns the number of items read before the range filled or EOF was
    /// reached.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidData`] if the wrapped input reports an
    /// invalid count. Other errors from the wrapped input, including
    /// `Interrupted` errors ineligible for retry, are propagated.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors. Also panics in debug builds
    /// if the requested output range does not fit.
    ///
    /// # Safety
    ///
    /// The range `index..index + count` must be valid for `output`.
    #[inline(always)]
    unsafe fn read_fully_unchecked(&mut self, output: &mut [Self::Item], index: usize, count: usize) -> Result<usize> {
        // SAFETY: Forwarded from the trait caller.
        unsafe { BufferedInput::read_fully_unchecked(self, output, index, count) }
    }

    /// Reads items into the full output slice through the internal buffer.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination item slice.
    ///
    /// # Returns
    ///
    /// Returns the number of items read before the slice filled or EOF was
    /// reached.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidData`] if the wrapped input reports an
    /// invalid count. Other errors from the wrapped input, including
    /// `Interrupted` errors ineligible for retry, are propagated.
    #[inline(always)]
    fn read_fully(&mut self, output: &mut [Self::Item]) -> Result<usize> {
        BufferedInput::read_fully(self, output)
    }
}

impl<I> Seekable for BufferedInput<I>
where
    I: SeekableInput,
    <I as Input>::Item: Clone + Default,
{
    /// Item unit used for seek offsets.
    type Unit = <I as Input>::Item;

    /// Seeks the buffered input in item offsets.
    ///
    /// # Parameters
    ///
    /// - `position`: Target item offset.
    ///
    /// # Returns
    ///
    /// Returns the resulting absolute item position.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidInput`] if a relative offset cannot be
    /// adjusted by the unread item count. Returns [`ErrorKind::InvalidData`] if
    /// the wrapped position precedes the unread window. Other seek errors are
    /// propagated from the wrapped input.
    #[inline(always)]
    fn seek_to(&mut self, position: SeekFrom) -> std::result::Result<u64, SeekError> {
        BufferedInput::seek_to(self, position)
    }
}
