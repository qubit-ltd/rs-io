// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::TryReserveError;
use std::future::poll_fn;
use std::io::Error;
use std::io::ErrorKind;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;

use qubit_utils::SliceRange;

use crate::AsyncInput;
use crate::Buffer;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::async_io::MAX_READY_OPERATIONS_PER_POLL;
use crate::async_io::normalize_async_transfer_error;
use crate::buffered::DEFAULT_BUFFER_CAPACITY;
use crate::traits::validate_read_count;

/// Recovers the original lower bound from the wrapper's validation error.
///
/// # Parameters
///
/// - `error`: Normalized transfer error returned by the wrapped input.
///
/// # Returns
///
/// The progress reported before position-unknown validation was applied.
fn original_reported_progress(error: &TransferError) -> TransferProgress {
    let direct = error.progress();
    if direct == TransferProgress::AtLeast(0)
        && error.kind() == ErrorKind::InvalidData
        && let Some(raw) = error.raw_io_error()
        && raw.kind() == ErrorKind::InvalidData
        && let Some(nested) = raw.get_ref().and_then(|cause| cause.downcast_ref::<TransferError>())
        && nested.progress() != TransferProgress::Exact(0)
    {
        return nested.progress();
    }
    direct
}

/// Validates the confirmed prefix reported by one failed buffered read poll.
///
/// # Parameters
///
/// - `error`: Error reported by the wrapped input.
/// - `requested`: Maximum number of bytes requested from that poll.
///
/// # Returns
///
/// The normalized error and the validated confirmed-prefix length.
fn normalize_buffered_input_error(error: TransferError, requested: usize) -> (TransferError, usize) {
    let error = normalize_async_transfer_error(error);
    if let Some(mirrored) = error.mirrored_progress() {
        if error.progress() == TransferProgress::Exact(0) && mirrored == TransferProgress::Exact(0) {
            return (error, 0);
        }
        return (
            TransferError::from_io(Error::new(ErrorKind::InvalidData, error), TransferProgress::AtLeast(0)),
            0,
        );
    }
    let reported = original_reported_progress(&error);
    match reported {
        TransferProgress::Exact(0) => (error, 0),
        TransferProgress::Exact(count) | TransferProgress::AtLeast(count) if count <= requested => (
            TransferError::from_io(
                Error::new(ErrorKind::InvalidData, error),
                TransferProgress::AtLeast(count),
            ),
            count,
        ),
        TransferProgress::Exact(_) | TransferProgress::AtLeast(_) => (
            TransferError::from_io(Error::new(ErrorKind::InvalidData, error), TransferProgress::AtLeast(0)),
            0,
        ),
    }
}

/// Buffered asynchronous item input.
///
/// This wrapper preserves unread items across [`Poll::Pending`] and performs
/// no runtime-specific work. An uncertain read failure preserves the confirmed
/// window and blocks later source reads until the caller reconciles the input
/// through [`Self::into_parts`]. The wrapped input can be `!Unpin`; pin
/// projection is kept internal and the input is never moved while this
/// wrapper is pinned.
///
/// # Examples
///
/// `ByteSlice` is always ready, so this example does not need to arrange a
/// wakeup:
///
/// ```
/// use qubit_io::{AsyncBufferedInput, AsyncInput, TransferResult};
/// use std::pin::Pin;
/// use std::task::{Context, Poll, Waker};
/// struct ByteSlice<'a> { items: &'a [u8], position: usize }
/// impl AsyncInput for ByteSlice<'_> {
///     type Item = u8;
///     unsafe fn poll_read_unchecked(self: Pin<&mut Self>, _cx: &mut Context<'_>, output: &mut [u8], index: usize, count: usize) -> Poll<TransferResult<usize>> {
///         let this = self.get_mut();
///         let n = count.min(this.items.len() - this.position);
///         output[index..index + n].copy_from_slice(&this.items[this.position..this.position + n]);
///         this.position += n;
///         Poll::Ready(Ok(n))
///     }
/// }
/// let mut input = Box::pin(AsyncBufferedInput::with_capacity(ByteSlice { items: b"abcd", position: 0 }, 2));
/// let mut cx = Context::from_waker(Waker::noop());
/// assert!(matches!(input.as_mut().poll_fill_until(&mut cx, 2), Poll::Ready(Ok(true))));
/// assert_eq!(input.as_ref().get_ref().unread(), b"ab");
/// // SAFETY: The unread window contains the two items being consumed.
/// unsafe { input.as_mut().consume_pinned(2); }
/// assert!(matches!(input.as_mut().poll_fill_until(&mut cx, 2), Poll::Ready(Ok(true))));
/// assert_eq!(input.as_ref().get_ref().unread(), b"cd");
/// let mut tail = [0; 2];
/// assert!(matches!(input.as_mut().poll_read(&mut cx, &mut tail), Poll::Ready(Ok(2))));
/// assert_eq!(&tail, b"cd");
/// assert!(matches!(input.as_mut().poll_read(&mut cx, &mut tail), Poll::Ready(Ok(0))));
/// ```
///
/// # Type Parameters
///
/// - `I`: Asynchronous item input type.
#[must_use]
#[derive(Debug)]
pub struct AsyncBufferedInput<I>
where
    I: AsyncInput,
    I::Item: Clone + Default,
{
    /// Asynchronous input being buffered.
    inner: I,
    /// Storage retaining fetched but unread items.
    buffer: Buffer<I::Item>,
    /// Whether a failed read made the wrapped input position uncertain.
    source_position_invalid: bool,
    /// Original uncertain read error shared with repeated rejection results.
    source_position_error: Option<Arc<TransferError>>,
}

// The buffer is not structurally pinned.
impl<I> Unpin for AsyncBufferedInput<I>
where
    I: AsyncInput + Unpin,
    I::Item: Clone + Default,
{
}

impl<I> AsyncBufferedInput<I>
where
    I: AsyncInput,
    I::Item: Clone + Default,
{
    /// Retains an uncertain source failure and returns its first error result.
    ///
    /// # Parameters
    ///
    /// - `error`: Transfer failure whose uncertain progress may invalidate the
    ///   wrapped input position.
    ///
    /// # Returns
    ///
    /// The original failure, with shared recovery state retained when its
    /// progress is uncertain.
    fn latch_position_unknown(&mut self, error: TransferError) -> TransferError {
        if matches!(error.progress(), TransferProgress::AtLeast(_)) {
            self.source_position_invalid = true;
            let progress = error.progress();
            let cause = Arc::new(error);
            self.source_position_error = Some(Arc::clone(&cause));
            TransferError::from_shared_cause(cause, progress)
        } else {
            error
        }
    }

    /// Repeats the latched diagnostic without calling the wrapped input.
    fn position_invalid_error(&self) -> TransferError {
        let error = self.source_position_error.as_ref().map_or_else(
            || {
                Error::new(
                    ErrorKind::InvalidData,
                    "buffered input position is invalid; reconcile the wrapped input before reading",
                )
            },
            |cause| {
                Error::new(
                    ErrorKind::InvalidData,
                    TransferError::recovery_required(Arc::clone(cause)),
                )
            },
        );
        TransferError::from_io(error, TransferProgress::Exact(0))
    }
}

impl<I> AsyncBufferedInput<I>
where
    I: AsyncInput,
    I::Item: Clone + Default,
{
    /// Creates a buffered input with the default item capacity.
    ///
    /// # Parameters
    ///
    /// - `inner`: Asynchronous item input to buffer.
    ///
    /// # Returns
    ///
    /// Returns a buffered input with [`DEFAULT_BUFFER_CAPACITY`] items.
    ///
    /// # Panics
    ///
    /// Panics if `I::Item::default()` or `I::Item::clone()` panics, or the
    /// default backing length exceeds [`Vec`]'s supported capacity.
    #[inline(always)]
    pub fn new(inner: I) -> Self {
        Self::with_capacity(inner, DEFAULT_BUFFER_CAPACITY)
    }

    /// Creates a buffered input with a requested item capacity.
    ///
    /// # Parameters
    ///
    /// - `inner`: Asynchronous item input to buffer.
    /// - `capacity`: Requested number of buffered items.
    ///
    /// # Returns
    ///
    /// Returns a buffered input whose actual capacity is at least one.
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
            source_position_invalid: false,
            source_position_error: None,
        }
    }

    /// Tries to create a buffered input with a requested item capacity.
    ///
    /// # Parameters
    ///
    /// - `inner`: Asynchronous item input to buffer.
    /// - `capacity`: Requested number of buffered items.
    ///
    /// # Returns
    ///
    /// Returns a buffered input whose actual capacity is at least one.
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
    pub fn try_with_capacity(inner: I, capacity: usize) -> Result<Self, TryReserveError> {
        Ok(Self {
            inner,
            buffer: Buffer::try_with_capacity(capacity)?,
            source_position_invalid: false,
            source_position_error: None,
        })
    }

    /// Returns a shared reference to the wrapped input.
    ///
    /// # Returns
    ///
    /// Returns the wrapped asynchronous input.
    #[inline(always)]
    #[must_use]
    pub const fn inner(&self) -> &I {
        &self.inner
    }

    /// Returns a mutable reference to the wrapped input.
    ///
    /// Direct reads can invalidate the logical position represented by unread
    /// buffered items.
    ///
    /// # Returns
    ///
    /// Returns the wrapped asynchronous input.
    #[inline(always)]
    #[must_use]
    pub fn inner_mut(&mut self) -> &mut I {
        &mut self.inner
    }

    /// Consumes this wrapper and preserves its unread buffer without I/O.
    ///
    /// The returned input can be physically ahead of the returned buffer. To
    /// continue the same logical stream, consume the buffer's readable window
    /// before reading from that input.
    ///
    /// # Returns
    ///
    /// Returns the wrapped input and buffer. Unread items remain in the
    /// buffer's readable window.
    #[inline(always)]
    #[must_use = "the returned inner input and unread buffer must be handled"]
    pub fn into_parts(self) -> (I, Buffer<I::Item>) {
        (self.inner, self.buffer)
    }

    /// Returns the internal item capacity.
    ///
    /// # Returns
    ///
    /// Returns the total number of items in the backing buffer.
    #[inline(always)]
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.buffer.capacity()
    }

    /// Returns the number of unread buffered items.
    ///
    /// # Returns
    ///
    /// Returns the readable-window length.
    #[inline(always)]
    #[must_use]
    pub const fn unread_len(&self) -> usize {
        self.buffer.available()
    }

    /// Returns the unread buffered item window.
    ///
    /// # Returns
    ///
    /// Returns items already fetched but not yet returned to the caller.
    #[inline(always)]
    #[must_use]
    pub fn unread(&self) -> &[I::Item] {
        self.buffer.readable()
    }

    /// Tries to ensure that the internal item capacity is at least `capacity`.
    ///
    /// Existing unread items are retained and this method performs no I/O.
    ///
    /// # Parameters
    ///
    /// - `capacity`: Minimum total item capacity to reserve.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after the backing buffer has at least `capacity`
    /// item slots.
    ///
    /// # Errors
    ///
    /// Returns the allocation error when the backing buffer cannot grow.
    ///
    /// # Panics
    ///
    /// Panics if growing the backing buffer requires `I::Item::default()` or
    /// `I::Item::clone()` and either operation panics.
    #[inline(always)]
    pub fn try_reserve_capacity(&mut self, capacity: usize) -> Result<(), TryReserveError> {
        self.buffer.try_reserve_capacity(capacity)
    }

    /// Tries to reserve at least `capacity` item slots through a pinned borrow.
    ///
    /// Existing unread items are retained. This method performs no I/O and
    /// does not move the pinned inner input.
    ///
    /// # Parameters
    ///
    /// - `capacity`: Minimum total item capacity to reserve.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` when the backing buffer has at least `capacity` slots.
    ///
    /// # Errors
    ///
    /// Returns the allocation error if the backing buffer cannot grow.
    ///
    /// # Panics
    ///
    /// Panics if growth requires `I::Item::default()` or `I::Item::clone()` and
    /// either operation panics.
    #[inline]
    pub fn try_reserve_capacity_pinned(self: Pin<&mut Self>, capacity: usize) -> Result<(), TryReserveError> {
        // SAFETY: Only the non-structurally-pinned buffer is accessed; the
        // pinned inner input remains untouched.
        let this = unsafe { self.get_unchecked_mut() };
        this.buffer.try_reserve_capacity(capacity)
    }

    /// Advances the unread cursor without checking bounds.
    ///
    /// # Parameters
    ///
    /// - `count`: Number of unread items to consume.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `count <= self.unread_len()`.
    #[inline(always)]
    pub unsafe fn consume(&mut self, count: usize) {
        // SAFETY: The caller guarantees that `count` fits the unread window.
        unsafe {
            self.buffer.consume(count);
        }
    }

    /// Consumes unread items through a pinned borrow without polling the input.
    ///
    /// # Parameters
    ///
    /// - `count`: Number of items to consume.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `count <= self.unread_len()`. The count
    /// is measured in items; zero is valid.
    #[inline]
    pub unsafe fn consume_pinned(self: Pin<&mut Self>, count: usize) {
        // SAFETY: Only the non-structurally-pinned buffer is accessed; the
        // pinned inner input remains untouched.
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: The caller guarantees that count fits the unread window.
        unsafe {
            this.buffer.consume(count);
        }
    }

    /// Copies unread items into an indexed output range without consuming them.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination item slice.
    /// - `output_index`: First destination index to write.
    /// - `count`: Number of unread items to copy.
    ///
    /// # Panics
    ///
    /// Panics if cloning an unread item panics. Debug builds also panic if the
    /// output range does not fit or `count` exceeds the unread item count.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that the indexed destination range fits,
    /// `count <= self.unread_len()`, and the destination does not overlap the
    /// unread window.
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

    /// Polls one refill while preserving unread items.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    ///
    /// # Returns
    ///
    /// Returns `Ok(true)` after appending at least one item, `Ok(false)` at
    /// EOF, or [`Poll::Pending`] while the wrapped input is not ready.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidInput`] when the buffer is full with no
    /// consumed prefix to reclaim, [`ErrorKind::InvalidData`] when the wrapped
    /// input reports more items than requested, or another error reported by
    /// the wrapped input. `WouldBlock` and `Interrupted` are normalized to
    /// [`ErrorKind::InvalidData`] with the original error in the cause chain.
    /// An error does not advance this buffer's readable window.
    pub fn poll_fill_more(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<TransferResult<bool>> {
        // SAFETY: `inner` remains pinned for the duration of this projection.
        let this = unsafe { self.as_mut().get_unchecked_mut() };
        if this.source_position_invalid {
            return Poll::Ready(Err(this.position_invalid_error()));
        }
        if this.buffer.available() == 0 {
            this.buffer.clear();
        } else if this.buffer.spare_capacity() == 0 {
            this.buffer.compact();
            if this.buffer.spare_capacity() == 0 {
                return Poll::Ready(Err(TransferError::from_io(
                    Error::new(
                        ErrorKind::InvalidInput,
                        "buffered input is full; consume buffered items before refilling",
                    ),
                    TransferProgress::Exact(0),
                )));
            }
        }

        let requested = this.buffer.spare_capacity();
        let result = {
            // SAFETY: The projection does not move `inner`.
            let inner = unsafe { Pin::new_unchecked(&mut this.inner) };
            inner.poll_read(cx, this.buffer.spare_mut())
        };
        match result {
            Poll::Ready(Ok(0)) => Poll::Ready(Ok(false)),
            Poll::Ready(Ok(read)) => {
                if let Err(error) = validate_read_count(read, requested) {
                    let error = TransferError::from_io(error, TransferProgress::AtLeast(0));
                    return Poll::Ready(Err(this.latch_position_unknown(error)));
                }
                // SAFETY: The local check validated `read` against the spare
                // tail.
                unsafe {
                    this.buffer.advance(read);
                }
                Poll::Ready(Ok(true))
            }
            Poll::Ready(Err(error)) => {
                let (error, confirmed) = normalize_buffered_input_error(error, requested);
                // SAFETY: The error's confirmed prefix was validated against
                // the offered spare range before changing the readable window.
                unsafe {
                    this.buffer.advance(confirmed);
                }
                Poll::Ready(Err(this.latch_position_unknown(error)))
            }
            Poll::Pending => Poll::Pending,
        }
    }

    /// Polls refills until `count` unread items are available or EOF occurs.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    /// - `count`: Minimum number of unread items to make available.
    ///
    /// A request larger than capacity returns an error without changing the
    /// unread window. Normal EOF before `count` items returns `Ok(false)` and
    /// preserves the partial window. An error returned by the wrapped input,
    /// including [`std::io::ErrorKind::UnexpectedEof`], preserves already
    /// readable items.
    ///
    /// [`Poll::Pending`] can mean the wrapped input is waiting, or that this
    /// poll reached its ready-operation budget. Budget exhaustion wakes the
    /// task before yielding; items already read remain in the window.
    ///
    /// # Returns
    ///
    /// Returns `Ok(true)` when `count` items are available, `Ok(false)` at
    /// EOF, or [`Poll::Pending`] while more polling is needed.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidInput`] when `count` exceeds the buffer
    /// capacity, [`ErrorKind::InvalidData`] when the wrapped input reports an
    /// excessive count, or another error reported by the wrapped input.
    pub fn poll_fill_until(mut self: Pin<&mut Self>, cx: &mut Context<'_>, count: usize) -> Poll<TransferResult<bool>> {
        if count > self.as_ref().get_ref().buffer.capacity() {
            return Poll::Ready(Err(TransferError::from_io(
                Error::new(
                    ErrorKind::InvalidInput,
                    "requested available items exceed buffered input capacity",
                ),
                TransferProgress::Exact(0),
            )));
        }
        let mut ready_operations = 0;
        let initial_available = self.as_ref().get_ref().buffer.available();
        while self.as_ref().get_ref().buffer.available() < count {
            match self.as_mut().poll_fill_more(cx) {
                Poll::Ready(Ok(true)) => {
                    ready_operations += 1;
                    if self.as_ref().get_ref().buffer.available() < count
                        && ready_operations >= MAX_READY_OPERATIONS_PER_POLL
                    {
                        cx.waker().wake_by_ref();
                        return Poll::Pending;
                    }
                }
                Poll::Ready(Ok(false)) => return Poll::Ready(Ok(false)),
                Poll::Ready(Err(error)) => {
                    // SAFETY: The pinned input remains in place while only
                    // its unpinned buffer metadata is inspected.
                    let this = unsafe { self.as_mut().get_unchecked_mut() };
                    let confirmed = match error.progress() {
                        TransferProgress::Exact(value) | TransferProgress::AtLeast(value) => value,
                    };
                    let added_before_failure = this
                        .buffer
                        .available()
                        .saturating_sub(initial_available)
                        .saturating_sub(confirmed);
                    let requested = this.buffer.spare_capacity().saturating_add(confirmed);
                    return Poll::Ready(Err(error.with_accumulated_progress(added_before_failure, requested)));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
        Poll::Ready(Ok(true))
    }

    /// Polls refills until `count` unread items are available.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    /// - `count`: Minimum number of unread items to make available.
    ///
    /// A request larger than capacity returns an error without changing the
    /// unread window. If normal EOF arrives before `count` items, this method
    /// consumes the incomplete window and returns
    /// [`std::io::ErrorKind::UnexpectedEof`]. Errors returned directly by the
    /// wrapped input, including [`std::io::ErrorKind::UnexpectedEof`], preserve
    /// readable items.
    ///
    /// [`Poll::Pending`] can mean the wrapped input is waiting, or that the
    /// delegated fill reached its ready-operation budget. Budget exhaustion
    /// wakes the task, and items already read remain in the window.
    ///
    /// # Returns
    ///
    /// Returns a ready success after `count` items are available, or
    /// [`Poll::Pending`] while more polling is needed.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::ErrorKind::UnexpectedEof`] after discarding an
    /// incomplete unread window, [`ErrorKind::InvalidInput`] when `count`
    /// exceeds the buffer capacity, [`ErrorKind::InvalidData`] when the wrapped
    /// input reports an excessive count, or another error reported by the
    /// wrapped input.
    pub fn poll_ensure_available(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        count: usize,
    ) -> Poll<TransferResult<()>> {
        let initial_available = self.as_ref().get_ref().buffer.available();
        match self.as_mut().poll_fill_until(cx, count) {
            Poll::Ready(Ok(true)) => Poll::Ready(Ok(())),
            Poll::Ready(Ok(false)) => {
                // SAFETY: The complete unread window is available for discard.
                let this = unsafe { self.as_mut().get_unchecked_mut() };
                let available = this.buffer.available();
                let added = available.saturating_sub(initial_available);
                unsafe {
                    this.buffer.consume(available);
                }
                Poll::Ready(Err(TransferError::from_io(
                    Error::new(ErrorKind::UnexpectedEof, "failed to fill whole buffer"),
                    TransferProgress::Exact(added),
                )))
            }
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<I> AsyncBufferedInput<I>
where
    I: AsyncInput + Unpin,
    I::Item: Clone + Default,
{
    /// Asynchronously reads and appends at least one item to the unread buffer.
    ///
    /// # Returns
    ///
    /// Returns `Ok(true)` when data was appended or `Ok(false)` at end of
    /// input.
    ///
    /// # Errors
    ///
    /// Returns an error when the buffer is full and cannot reclaim space, or
    /// when the wrapped input returns an error.
    pub async fn fill_more_async(&mut self) -> TransferResult<bool> {
        poll_fn(|cx| Pin::new(&mut *self).poll_fill_more(cx)).await
    }

    /// Asynchronously fills the unread buffer until it contains at least
    /// `count` items.
    ///
    /// # Parameters
    ///
    /// - `count`: Minimum number of unread items to make available.
    ///
    /// # Returns
    ///
    /// Returns `Ok(true)` when `count` items are available or `Ok(false)` when
    /// the wrapped input reaches end of input first.
    ///
    /// # Errors
    ///
    /// Returns an error when `count` exceeds the buffer capacity or when the
    /// wrapped input returns an error.
    pub async fn fill_until_async(&mut self, count: usize) -> TransferResult<bool> {
        let mut added_before_pending = 0usize;
        poll_fn(|cx| {
            let before = self.buffer.available();
            let result = Pin::new(&mut *self).poll_fill_until(cx, count);
            let after = self.buffer.available();
            match result {
                Poll::Pending => {
                    added_before_pending = added_before_pending.saturating_add(after.saturating_sub(before));
                    Poll::Pending
                }
                Poll::Ready(Err(error)) if added_before_pending != 0 => Poll::Ready(Err(
                    error.with_accumulated_progress(added_before_pending, self.buffer.capacity())
                )),
                other => other,
            }
        })
        .await
    }

    /// Asynchronously ensures that the unread buffer contains at least `count`
    /// items.
    ///
    /// # Parameters
    ///
    /// - `count`: Minimum number of unread items to make available.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after `count` items are available.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::ErrorKind::UnexpectedEof`] after discarding
    /// incomplete unread data when the wrapped input ends early,
    /// [`ErrorKind::InvalidInput`] when `count` exceeds the buffer capacity, or
    /// an error from the wrapped input.
    pub async fn ensure_available_async(&mut self, count: usize) -> TransferResult<()> {
        let mut added_before_pending = 0usize;
        poll_fn(|cx| {
            let before = self.buffer.available();
            let result = Pin::new(&mut *self).poll_ensure_available(cx, count);
            let after = self.buffer.available();
            match result {
                Poll::Pending => {
                    added_before_pending = added_before_pending.saturating_add(after.saturating_sub(before));
                    Poll::Pending
                }
                Poll::Ready(Err(error)) if added_before_pending != 0 => Poll::Ready(Err(
                    error.with_accumulated_progress(added_before_pending, self.buffer.capacity())
                )),
                other => other,
            }
        })
        .await
    }
}

impl<I> AsyncInput for AsyncBufferedInput<I>
where
    I: AsyncInput,
    I::Item: Clone + Default,
{
    /// Item type produced by the wrapped input.
    type Item = I::Item;

    /// Reports that this input already buffers items.
    ///
    /// # Returns
    ///
    /// Always returns `true`.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        true
    }

    /// Polls one read through the retained item buffer.
    ///
    /// A zero-length request completes immediately. Unread items are returned
    /// before polling the wrapped input.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    /// - `output`: Destination item slice.
    /// - `index`: Starting destination index.
    /// - `count`: Maximum number of items to read.
    ///
    /// # Returns
    ///
    /// Returns [`Poll::Pending`] when the wrapped input is not ready. A ready
    /// result contains the number of items read.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidData`] when the wrapped input reports more
    /// items than requested, or another I/O error reported by the wrapped
    /// input. An invalid count does not advance this buffer's readable window.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors. It may also panic if a
    /// nonzero requested output range does not fit when the method copies
    /// buffered or newly fetched items into `output`.
    ///
    /// # Safety
    ///
    /// The range `index..index + count` must be valid for `output`.
    unsafe fn poll_read_unchecked(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut [Self::Item],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        if count == 0 {
            return Poll::Ready(Ok(0));
        }

        // SAFETY: `inner` is never moved after projecting from this pinned
        // wrapper. `buffer` does not structurally pin any value.
        let this = unsafe { self.as_mut().get_unchecked_mut() };
        if !this.buffer.is_empty() {
            let read = count.min(this.buffer.available());
            output[index..index + read].clone_from_slice(&this.buffer.readable()[..read]);
            // SAFETY: `read` was bounded by the readable-window length.
            unsafe {
                this.buffer.consume(read);
            }
            return Poll::Ready(Ok(read));
        }

        if this.source_position_invalid {
            return Poll::Ready(Err(this.position_invalid_error()));
        }

        this.buffer.clear();
        if count >= this.buffer.capacity() {
            let destination = &mut output[index..index + count];
            // SAFETY: The pinned wrapper never moves `inner`.
            let inner = unsafe { Pin::new_unchecked(&mut this.inner) };
            return match inner.poll_read(cx, destination) {
                Poll::Ready(Ok(read)) => {
                    Poll::Ready(validate_read_count(read, count).map(|()| read).map_err(|error| {
                        this.latch_position_unknown(TransferError::from_io(error, TransferProgress::AtLeast(0)))
                    }))
                }
                Poll::Ready(Err(error)) => {
                    let (error, _) = normalize_buffered_input_error(error, count);
                    Poll::Ready(Err(this.latch_position_unknown(error)))
                }
                Poll::Pending => Poll::Pending,
            };
        }

        let requested = count.min(this.buffer.capacity());
        let result = {
            // SAFETY: The pinned wrapper never moves `inner`.
            let inner = unsafe { Pin::new_unchecked(&mut this.inner) };
            inner.poll_read(cx, &mut this.buffer.spare_mut()[..requested])
        };
        match result {
            Poll::Ready(Ok(0)) => Poll::Ready(Ok(0)),
            Poll::Ready(Ok(fetched)) => {
                if let Err(error) = validate_read_count(fetched, requested) {
                    let error = TransferError::from_io(error, TransferProgress::AtLeast(0));
                    return Poll::Ready(Err(this.latch_position_unknown(error)));
                }
                // SAFETY: The local check validated `fetched` against the
                // backing buffer.
                unsafe {
                    this.buffer.advance(fetched);
                }
                let read = count.min(fetched);
                output[index..index + read].clone_from_slice(&this.buffer.readable()[..read]);
                // SAFETY: `read <= fetched` items are readable.
                unsafe {
                    this.buffer.consume(read);
                }
                Poll::Ready(Ok(read))
            }
            Poll::Ready(Err(error)) => {
                let (error, confirmed) = normalize_buffered_input_error(error, requested);
                // SAFETY: The error's confirmed prefix was validated against
                // the offered spare range before changing the readable window.
                unsafe {
                    this.buffer.advance(confirmed);
                }
                Poll::Ready(Err(this.latch_position_unknown(error)))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}
