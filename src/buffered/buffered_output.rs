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
use std::mem::ManuallyDrop;
use std::ptr;
use std::sync::Arc;

use crate::Buffer;
use crate::Output;
use crate::SeekError;
use crate::Seekable;
use crate::SeekableOutput;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult as Result;
use crate::buffered::BufferedOutputRecovery;
use crate::buffered::DEFAULT_BUFFER_CAPACITY;
use crate::buffered::EnsuredBufferedOutput;
use crate::traits::validate_write_count;

/// Returns the primary accepted prefix and whether every reported stream count
/// fits the request.
///
/// # Parameters
///
/// - `error`: The structured failure returned by the wrapped output.
/// - `requested`: The number of items offered in the failed write operation.
///
/// # Returns
///
/// The primary confirmed prefix and whether all reported route counts are
/// within the request.
fn progress_within_request(error: &TransferError, requested: usize) -> (usize, bool) {
    let (primary, primary_valid) = match error.progress() {
        TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => (count, count <= requested),
    };
    let mirrored_valid = error.mirrored_progress().is_none_or(|progress| match progress {
        TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count <= requested,
    });
    (primary, primary_valid && mirrored_valid)
}

/// Checks whether all stream effects represented by an error are precisely
/// known.
///
/// # Parameters
///
/// - `error`: The structured failure to inspect, including nested causes.
///
/// # Returns
///
/// `true` when every reported transfer effect is exact.
fn is_fully_determinate(error: &TransferError) -> bool {
    match error {
        TransferError::Io { progress, .. } | TransferError::Flush { progress, .. } => {
            matches!(progress, TransferProgress::Exact(_))
        }
        TransferError::Drain { cause, progress } => {
            matches!(progress, TransferProgress::Exact(_)) && is_fully_determinate(cause)
        }
        TransferError::Mirror {
            primary,
            branch,
            progress,
            mirrored,
        } => {
            matches!(progress, TransferProgress::Exact(_))
                && matches!(mirrored, TransferProgress::Exact(_))
                && primary.as_deref().is_none_or(is_fully_determinate)
                && branch.as_deref().is_none_or(is_fully_determinate)
        }
        TransferError::RecoveryRequired { .. } => false,
    }
}

/// Buffered item output over a wrapped output sink.
///
/// This type keeps a fixed-size item buffer in front of an underlying output so
/// small item writes can be accumulated before they are written to the I/O
/// target. Large writes may bypass the buffer after pending buffered items
/// have been flushed.
///
/// `BufferedOutput` is deliberately item-oriented. It performs no binary
/// encoding, text encoding, or record framing. Higher-level writers can either
/// use the [`Output`] implementation or write directly into
/// [`Self::spare_raw_parts_mut`] and then call [`Self::advance`] after
/// validating the range they initialized.
/// Call [`Self::flush`] before [`Self::into_parts`] when pending items must be
/// written before recovering the wrapped writer. Recovery reports whether
/// pending items are safe to retry or may overlap with effects of an
/// indeterminate inner write.
///
/// A nonempty drain that receives `Ok(0)` returns `WriteZero` after recording
/// the exact successful prefix, so the remaining window stays determinate.
/// Before consuming a prefix from a failed write, both primary and mirrored
/// progress counts must be within that write's requested range; if either
/// route over-reports, no prefix is consumed. A valid error with `Exact(n)`
/// progress also leaves a determinate suffix only
/// when the complete structured transfer error is determinate. This check
/// recurses through `Drain` and both `Mirror` branches, and treats
/// `RecoveryRequired` as indeterminate. For `Io` and `Flush`, it examines the
/// variant's own progress; it does not inspect an arbitrary `std::io::Error`
/// payload's source chain. Thus an outer `Io/Exact(0)` can contain an I/O
/// payload describing `AtLeast` progress and still leave the window
/// `Pending`.
/// A new write request that first drains older buffered items reports a drain
/// failure as `Drain/Exact(0)` for the new request; its nested cause retains
/// progress made while draining the older window. For example, with old
/// window `ab` and new input `c`, if the sink writes `a` and then returns
/// `Ok(0)`, the error is outer `Drain/Exact(0)` with nested
/// `WriteZero/Exact(1)`, and `b` remains pending.
///
/// Dropping a `BufferedOutput` with determinate recovery makes a best-effort
/// attempt to write pending buffered items, but drop-time errors are ignored.
/// An indeterminate value skips this attempt. For arbitrary item types,
/// `BufferedOutput` also supports [`Seekable`]-based seeking in item offsets.
///
/// # Type Parameters
///
/// - `O`: Wrapped item output type.
///
/// # Examples
///
/// ```
/// use qubit_io::BufferedOutput;
/// use qubit_io::Output;
/// use std::io::Cursor;
///
/// let mut output = BufferedOutput::with_capacity(Cursor::new(Vec::new()), 4);
/// output.write(&[1, 2, 3])?;
/// output.flush()?;
/// let (inner, recovery) = output.into_parts();
/// assert!(matches!(recovery, qubit_io::BufferedOutputRecovery::Pending(buffer) if buffer.is_empty()));
/// assert_eq!(inner.into_inner(), vec![1, 2, 3]);
/// # Ok::<(), qubit_io::TransferError>(())
/// ```
#[must_use]
#[derive(Debug)]
pub struct BufferedOutput<O>
where
    O: Output,
    O::Item: Clone + Default,
{
    /// Output receiving buffered items.
    inner: O,
    /// Storage retaining accepted but unwritten items.
    buffer: Buffer<O::Item>,
    /// Whether an inner I/O operation is active or recovery is indeterminate.
    recovery_indeterminate: bool,
    /// Failure that explains why the retained window needs reconciliation.
    recovery_cause: Option<Arc<TransferError>>,
}

impl<O> BufferedOutput<O>
where
    O: Output,
    O::Item: Clone + Default,
{
    /// Creates a buffered item output with the default capacity.
    ///
    /// # Parameters
    ///
    /// - `inner`: Output that receives items when the internal buffer is
    ///   flushed.
    ///
    /// # Returns
    ///
    /// Returns a new buffered item output using `DEFAULT_BUFFER_CAPACITY`.
    ///
    /// # Panics
    ///
    /// Panics if `O::Item::default()` or `O::Item::clone()` panics, or the
    /// default backing length exceeds [`Vec`]'s supported capacity.
    #[inline(always)]
    pub fn new(inner: O) -> Self {
        Self::with_capacity(inner, DEFAULT_BUFFER_CAPACITY)
    }

    /// Creates a buffered item output with at least the requested capacity.
    ///
    /// # Parameters
    ///
    /// - `inner`: Output that receives items when the internal buffer is
    ///   flushed.
    /// - `capacity`: Requested internal buffer capacity in items.
    ///
    /// # Returns
    ///
    /// Returns a new buffered item output whose actual buffer capacity is
    /// `capacity.max(1)`.
    ///
    /// # Panics
    ///
    /// Panics if `O::Item::default()` or `O::Item::clone()` panics, or the
    /// requested backing length exceeds [`Vec`]'s supported capacity.
    #[inline]
    pub fn with_capacity(inner: O, capacity: usize) -> Self {
        Self {
            inner,
            buffer: Buffer::with_capacity(capacity),
            recovery_indeterminate: false,
            recovery_cause: None,
        }
    }

    /// Tries to create a buffered item output with a requested capacity.
    ///
    /// # Parameters
    ///
    /// - `inner`: Output receiving items when the buffer is flushed.
    /// - `capacity`: Requested internal buffer capacity in items.
    ///
    /// # Returns
    ///
    /// Returns a buffered item output whose actual buffer capacity is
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
    /// `O::Item::default()` or `O::Item::clone()` and either operation panics.
    #[inline]
    pub fn try_with_capacity(inner: O, capacity: usize) -> std::result::Result<Self, TryReserveError> {
        Ok(Self {
            inner,
            buffer: Buffer::try_with_capacity(capacity)?,
            recovery_indeterminate: false,
            recovery_cause: None,
        })
    }

    /// Ensures that an output is buffered.
    ///
    /// # Parameters
    ///
    /// - `output`: Output to keep or wrap.
    ///
    /// # Returns
    ///
    /// [`EnsuredBufferedOutput::AlreadyBuffered`] when `output` already
    /// reports buffered status, or [`EnsuredBufferedOutput::Buffered`]
    /// wrapping `output` in [`BufferedOutput`] otherwise.
    ///
    /// This check only observes [`Output::is_buffered`]. Standard-library
    /// [`std::io::BufWriter`] values use the blanket [`std::io::Write`]
    /// implementation and are therefore not detected.
    ///
    /// # Panics
    ///
    /// Panics while wrapping an unbuffered output if `O::Item::default()` or
    /// `O::Item::clone()` panics, or the default backing length exceeds
    /// [`Vec`]'s supported capacity.
    #[inline]
    pub fn ensure(output: O) -> EnsuredBufferedOutput<O> {
        if output.is_buffered() {
            EnsuredBufferedOutput::AlreadyBuffered(output)
        } else {
            EnsuredBufferedOutput::Buffered(Self::new(output))
        }
    }

    /// Ensures that an output is buffered and boxes the resulting output.
    ///
    /// # Type Parameters
    ///
    /// - `'a`: Lifetime required for the returned trait object.
    ///
    /// # Parameters
    ///
    /// - `output`: Concrete output to keep or wrap.
    ///
    /// # Returns
    ///
    /// A boxed output trait object. The original output is boxed directly when
    /// it already reports buffered status; otherwise it is first wrapped in
    /// [`BufferedOutput`].
    ///
    /// This check only observes [`Output::is_buffered`]. Standard-library
    /// [`std::io::BufWriter`] values use the blanket [`std::io::Write`]
    /// implementation and are therefore not detected.
    ///
    /// # Panics
    ///
    /// Panics while wrapping an unbuffered output if `O::Item::default()` or
    /// `O::Item::clone()` panics, or the default backing length exceeds
    /// [`Vec`]'s supported capacity.
    #[inline]
    #[must_use]
    pub fn ensure_boxed<'a>(output: O) -> Box<dyn Output<Item = O::Item> + 'a>
    where
        O: 'a,
        O::Item: 'a,
    {
        if output.is_buffered() {
            Box::new(output)
        } else {
            Box::new(Self::new(output))
        }
    }

    /// Returns a shared reference to the wrapped writer.
    ///
    /// # Returns
    ///
    /// An immutable reference to the underlying writer. Pending items may
    /// still be present in the internal buffer and are not flushed by this
    /// method.
    #[inline(always)]
    #[must_use]
    pub const fn inner(&self) -> &O {
        &self.inner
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

    /// Returns the unused capacity in the internal buffer.
    ///
    /// # Returns
    ///
    /// Returns the number of items that can still be appended to the internal
    /// buffer before it must be flushed.
    #[inline(always)]
    #[must_use]
    pub fn spare_capacity(&self) -> usize {
        self.buffer.spare_capacity()
    }

    /// Returns raw spare-buffer parts for hot-path callers.
    ///
    /// The returned slice is the full internal backing storage. `index` is the
    /// start of the spare item window, and `count` is the number of spare
    /// items. Callers that need a slice can use `&mut buffer[index..index +
    /// count]`; callers that already validated bounds can pass `buffer` and
    /// `index` directly to indexed unchecked codecs.
    ///
    /// Mutating items outside `index..index + count` changes pending output
    /// items and may corrupt the logical stream.
    ///
    /// # Returns
    ///
    /// Returns the backing storage, the spare start index, and the spare item
    /// count.
    ///
    /// # Panics
    ///
    /// Panics if an inner I/O operation has indeterminate recovery.
    #[inline(always)]
    #[must_use]
    pub fn spare_raw_parts_mut(&mut self) -> (&mut [O::Item], usize, usize) {
        assert!(
            !self.recovery_indeterminate,
            "buffered output recovery is indeterminate"
        );
        self.buffer.spare_raw_parts_mut()
    }

    /// Returns an exclusive reference to the wrapped writer.
    ///
    /// Pending items may still be present in the internal buffer and are not
    /// flushed by this method. Writing through the returned reference can place
    /// new items before those pending items.
    ///
    /// # Returns
    ///
    /// Returns a mutable reference to the underlying writer.
    #[inline(always)]
    #[must_use]
    pub fn inner_mut(&mut self) -> &mut O {
        &mut self.inner
    }

    /// Consumes this buffered output without flushing pending items.
    ///
    /// This method does not call [`Self::flush`] and performs no I/O. Pending
    /// items that have been accepted into the internal buffer but not written
    /// to the wrapped writer remain in the readable window of the returned
    /// buffer. Call [`Self::flush`] first for normal completion; a successful
    /// flush leaves that buffer empty. Calling this method first transfers
    /// responsibility for pending items to the caller.
    ///
    /// # Returns
    ///
    /// Returns the wrapped output and the recovery state holding items in
    /// logical write order. A valid in-range `Exact` count identifies the
    /// confirmed prefix and removes it from the retained buffer after both
    /// primary and mirrored counts have been validated against the full
    /// request. If either count is invalid, no prefix is consumed and the
    /// entire window is `Indeterminate`. After a failed write, the retained
    /// suffix is `Pending` only when the complete structured
    /// transfer error is determinate, including every nested drain or mirror
    /// cause. An exact outer count alone is not enough: in a two-layer example,
    /// the terminal may have written `ab` while the outer request reports
    /// `Drain/Exact(0)` and the nested old-buffer drain is indeterminate. The
    /// outer recovery is `Indeterminate(de)` and, after extracting the inner
    /// layer, its recovery is `Indeterminate(bc)`. Reconcile those external
    /// effects before deciding whether to replay either suffix. By contrast, a
    /// determinate `WriteZero/Exact(1)` for the old-buffer drain leaves the
    /// known suffix `bc` as `Pending`.
    ///
    /// A large write delegated directly to the inner output is not stored in
    /// the returned buffer; its source slice remains the caller's
    /// responsibility. `AtLeast` progress, an impossible write count, an
    /// indeterminate structured cause, or an unwind during a write, flush,
    /// position query, or seek yields `Indeterminate` and requires
    /// reconciliation before replay, even if the returned buffer is empty.
    /// Determinacy follows nested `Drain` and `Mirror` causes recursively;
    /// `RecoveryRequired` is indeterminate, while `Io` and `Flush` leaves use
    /// their own progress.
    /// A normally returned final flush, position query, or seek error does not
    /// itself change recovery status; an ordinary seek may first drain pending
    /// items, while `Current(0)` does not drain.
    /// This method does not perform I/O. Call [`Self::flush`] first for normal
    /// completion; a successful flush leaves the buffer empty. Further
    /// operations after indeterminate recovery are rejected with
    /// `RecoveryRequired` using the latched cause's error kind and preserving
    /// that cause structurally. Only an unwind without a returned error uses
    /// a synthetic `Other/AtLeast(0)` cause.
    #[inline]
    #[must_use = "the returned inner output and pending buffer must be handled"]
    pub fn into_parts(self) -> (O, BufferedOutputRecovery<O::Item>) {
        let this = ManuallyDrop::new(self);
        // SAFETY: `this` will not be dropped, so reading the fields moves them
        // out exactly once. Read the recovery flag before moving either field.
        unsafe {
            let recovery_indeterminate = this.recovery_indeterminate;
            let recovery_cause = ptr::read(&this.recovery_cause);
            let inner = ptr::read(&this.inner);
            let buffer = ptr::read(&this.buffer);
            drop(recovery_cause);
            let recovery = if recovery_indeterminate {
                BufferedOutputRecovery::Indeterminate(buffer)
            } else {
                BufferedOutputRecovery::Pending(buffer)
            };
            (inner, recovery)
        }
    }

    /// Tries to ensure that the internal buffer has at least `capacity` items.
    ///
    /// Pending items are preserved and this method performs no I/O.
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
    /// Panics if growing the buffer requires `O::Item::default()` or
    /// `O::Item::clone()` and either operation panics.
    #[inline(always)]
    pub fn try_reserve_capacity(
        &mut self,
        capacity: usize,
    ) -> std::result::Result<(), std::collections::TryReserveError> {
        self.buffer.try_reserve_capacity(capacity)
    }

    /// Marks spare items as written without checking bounds.
    ///
    /// # Parameters
    ///
    /// - `count`: Number of initialized spare items to make pending for output.
    ///
    /// # Panics
    ///
    /// Panics in debug builds if `count > self.spare_capacity()`.
    /// Panics if an inner I/O operation has indeterminate recovery.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `count <= self.spare_capacity()` and
    /// that the corresponding items in the spare range reported by
    /// [`Self::spare_raw_parts_mut`] have been initialized.
    #[inline(always)]
    pub unsafe fn advance(&mut self, count: usize) {
        assert!(
            !self.recovery_indeterminate,
            "buffered output recovery is indeterminate"
        );
        // SAFETY: The caller guarantees that `count` is within spare capacity.
        unsafe {
            self.buffer.advance(count);
        }
    }

    /// Ensures that at least `count` items are available in the spare buffer.
    ///
    /// # Parameters
    ///
    /// - `count`: Number of spare items required.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after at least `count` spare items are available.
    ///
    /// # Errors
    ///
    /// Returns errors produced while draining buffered items. The drain retries
    /// only a direct I/O `Interrupted/Exact(0)` when its complete cause chain
    /// is checked within the bounded scan and contains no structured
    /// `RecoveryRequired`. Every other drain error is returned with cumulative
    /// progress for that drain call and its structured diagnostic retained. In
    /// particular, `Interrupted/Exact(1)` is returned without retrying; a
    /// determinate error leaves the exact unsent suffix in `Pending`, while an
    /// indeterminate error latches its cause. Returns
    /// [`ErrorKind::InvalidInput`] if `count` exceeds the buffer capacity, or
    /// [`ErrorKind::InvalidData`] if the wrapped writer reports
    /// more items than the pending buffer range contained. Also returns
    /// `RecoveryRequired` with the latched cause's error kind if an inner I/O
    /// operation has indeterminate recovery.
    #[inline]
    pub fn ensure_spare_capacity(&mut self, count: usize) -> Result<()> {
        self.ensure_recovery_is_determinate()?;
        if count > self.buffer.capacity() {
            return Err(TransferError::from_io(
                Error::new(
                    ErrorKind::InvalidInput,
                    "requested spare capacity exceeds buffered output capacity",
                ),
                TransferProgress::Exact(0),
            ));
        }
        if self.spare_capacity() < count {
            self.flush_buffer()?;
        }
        Ok(())
    }

    /// Writes items from the input slice and reports the accepted item count.
    ///
    /// This is the buffered implementation for single-write callers.
    /// Small inputs are appended to the buffer and reported as fully accepted;
    /// large inputs may be delegated to the wrapped writer after pending items
    /// are flushed.
    ///
    /// # Parameters
    ///
    /// - `input`: Source item slice.
    /// - `input_index`: Starting source index.
    /// - `count`: Maximum number of items to accept.
    ///
    /// # Returns
    ///
    /// Returns the number of items accepted. Buffered writes return `count`;
    /// direct writes return the item count reported by the wrapped writer,
    /// including a direct `Ok(0)`.
    ///
    /// # Errors
    ///
    /// Returns errors produced while draining pending items or writing a large
    /// input directly. If this request first drains an older window and that
    /// drain fails, the new request reports `Drain/Exact(0)`; the nested cause
    /// retains the old window's progress. For example, draining old window
    /// `ab` by writing `a` and then receiving `Ok(0)` produces
    /// `Drain/Exact(0)` around `WriteZero/Exact(1)`, leaving `b` pending. An
    /// over-report while draining instead produces
    /// `InvalidData/AtLeast(drained)`: the invalid count is not consumed, the
    /// confirmed prefix is removed, and recovery is indeterminate. A direct
    /// large-write `Ok(0)` is valid zero progress and is returned unchanged.
    /// A directly returned error whose progress fits the request is returned
    /// unchanged when its structured causes are determinate. If its structured
    /// causes are uncertain, the shared error view retains the original
    /// diagnostic and latches recovery; later operations return
    /// `RecoveryRequired` with that cause structurally preserved. Determinacy
    /// recurses through `Drain` and both `Mirror` branches; `RecoveryRequired`
    /// is indeterminate. `Io` and `Flush` nodes use their own progress, while
    /// ordinary I/O payload source chains are opaque. A successful count or
    /// failed-error progress beyond the direct request is normalized to
    /// `InvalidData/AtLeast(0)` and latches indeterminate recovery. A normally
    /// returned error follows these reported-progress rules; an unwind during
    /// an inner call has no returned error and latches a synthetic
    /// `Other/AtLeast(0)` cause.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors. Also panics in debug builds
    /// if the requested input range does not fit.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `input_index..input_index + count` is a
    /// valid range inside `input` and that the addition does not overflow.
    #[inline]
    pub unsafe fn write_unchecked(&mut self, input: &[O::Item], input_index: usize, count: usize) -> Result<usize> {
        self.ensure_recovery_is_determinate()?;
        // Keep this boundary in sync with `std::io::BufWriter`: it uses
        // `< spare_capacity()` intentionally so buffer-sized writes skip the
        // memcpy+advance hot path. That path is only for strictly smaller
        // inputs as an in-memory append optimization.
        if count < self.spare_capacity() {
            // SAFETY: The branch proves that the input fits in spare capacity.
            unsafe {
                self.write_to_buffer(input, input_index, count);
            }
            Ok(count)
        } else {
            // SAFETY: The caller guarantees the source range is valid.
            unsafe { self.write_cold(input, input_index, count) }
        }
    }

    /// Writes items from the full input slice.
    ///
    /// # Parameters
    ///
    /// - `input`: Source items.
    ///
    /// # Returns
    ///
    /// Returns the number of items accepted from `input`. A large request
    /// delegated directly to the wrapped writer returns its count unchanged,
    /// including `Ok(0)`.
    ///
    /// # Errors
    ///
    /// Returns errors produced while draining pending items or writing a large
    /// input directly. Draining converts an underlying `Ok(0)` into
    /// [`ErrorKind::WriteZero`] and an impossible count into
    /// [`ErrorKind::InvalidData`]. A direct `Ok(0)` is valid zero progress for
    /// this single write operation and is returned unchanged. A directly
    /// returned error whose progress fits the request is preserved, including
    /// its ordinary I/O payload as a leaf; uncertain structured causes are
    /// returned through a shared view so the original diagnostic remains
    /// available. A successful count over-report or a failed error whose
    /// progress exceeds the request becomes `InvalidData/AtLeast(0)` for this
    /// single request, keeps only the known lower bound, and latches
    /// indeterminate recovery.
    /// A direct large write is not stored in the recovery buffer; the caller
    /// retains its source slice and uses returned progress to select
    /// any suffix. Valid fully determinate progress leaves the buffered
    /// unsent suffix determinate, including `WriteZero/Exact(0)`; partial
    /// `Exact` consumes only its confirmed prefix. An `AtLeast` report or
    /// uncertain structured `Drain`/`Mirror` cause makes recovery
    /// indeterminate, even with outer `Exact` progress. `Io` and `Flush` nodes
    /// are classified by their own progress; arbitrary I/O payload source
    /// chains are opaque to this check. An impossible count is rejected
    /// without consuming the reported count. Later operations return
    /// `RecoveryRequired`, inherit the
    /// latched cause's error kind, and preserve the cause structurally. An
    /// unwind without a returned error is represented by a synthetic
    /// `Other/AtLeast(0)` cause. Returns `RecoveryRequired` with the latched
    /// cause's error kind if recovery is already indeterminate on entry. If
    /// this new request first drains older buffered items and that drain fails,
    /// the outer error is `Drain/Exact(0)` for this request; the nested drain
    /// cause retains progress made while draining the old window.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors.
    #[inline]
    pub fn write(&mut self, input: &[O::Item]) -> Result<usize> {
        // SAFETY: The full input slice is a valid source range.
        let written = unsafe { self.write_unchecked(input, 0, input.len()) }?;
        validate_write_count(written, input.len())
            .map_err(|error| TransferError::from_io(error, TransferProgress::AtLeast(0)))?;
        Ok(written)
    }

    /// Writes all items through the internal buffer.
    ///
    /// Small inputs are appended to the internal buffer.  Inputs that do not
    /// fit may flush the buffer first, and inputs at least as large as the
    /// buffer may be written directly to the wrapped writer.
    ///
    /// # Parameters
    ///
    /// - `input`: Source item slice.
    /// - `input_index`: Starting source index.
    /// - `count`: Number of items to write.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after all requested items have been accepted.
    ///
    /// # Errors
    ///
    /// Follows [`BufferedOutput::write_fully`] for progress, recovery, and
    /// error semantics. A large direct request reports its accumulated
    /// current-request prefix and leaves the unwritten suffix with the caller;
    /// a failure draining an older window reports `Drain/Exact(0)` for this
    /// request, with cumulative old-window progress in the nested cause. The
    /// unsent old suffix is `Pending` only when the complete structured cause
    /// is determinate; an `AtLeast` report or uncertain nested cause makes
    /// recovery `Indeterminate` and requires reconciling external effects
    /// before replay.
    ///
    /// # Panics
    ///
    /// Panics in debug builds if the requested input range does not fit.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `input_index..input_index + count` is a
    /// valid range inside `input` and that the addition does not overflow.
    #[inline]
    pub unsafe fn write_fully_unchecked(&mut self, input: &[O::Item], input_index: usize, count: usize) -> Result<()> {
        self.ensure_recovery_is_determinate()?;
        // Keep this boundary in sync with `std::io::BufWriter`: it uses
        // `< spare_capacity()` intentionally so buffer-sized writes skip the
        // memcpy+advance hot path. That path is only for strictly smaller
        // inputs as an in-memory append optimization.
        if count < self.spare_capacity() {
            // SAFETY: The branch proves that the input fits in spare capacity.
            unsafe {
                self.write_to_buffer(input, input_index, count);
            }
            Ok(())
        } else {
            // SAFETY: The caller guarantees the source range is valid.
            unsafe { self.write_fully_cold(input, input_index, count) }
        }
    }

    /// Writes all items from the full input slice through the internal buffer.
    ///
    /// # Parameters
    ///
    /// - `input`: Source items.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after every source item has been accepted.
    ///
    /// # Errors
    ///
    /// A direct large request returns `WriteZero/Exact(written)` when the
    /// wrapped writer returns `Ok(0)` while progress is still required;
    /// `written` is the confirmed prefix accumulated for this request, and the
    /// unwritten suffix remains with the caller rather than the recovery
    /// buffer. Other direct write errors likewise report this request's
    /// accumulated confirmed prefix. If this request first drains an older
    /// window and that drain fails, the outer error is `Drain/Exact(0)` for the
    /// new request, while the nested cause reports cumulative progress made
    /// draining the old window. For example, draining old window `ab` by
    /// writing `a` and then receiving `Ok(0)` produces
    /// `Drain/Exact(0)` around `WriteZero/Exact(1)`; `b` remains in `Pending`
    /// and the new input remains with the caller. Indeterminate structured
    /// causes latch recovery; impossible counts are rejected without consuming
    /// the reported count. This method does not call [`Self::flush`]; final
    /// flush errors are returned by that method. Later operations return
    /// `RecoveryRequired` with the latched cause's error kind.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors.
    #[inline(always)]
    pub fn write_fully(&mut self, input: &[O::Item]) -> Result<()> {
        // SAFETY: The full input slice is a valid source range.
        unsafe { self.write_fully_unchecked(input, 0, input.len()) }
    }

    /// Flushes buffered items and then flushes the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` once pending buffered items and the wrapped output are
    /// flushed.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::WriteZero`] if an underlying write returns
    /// `Ok(0)` while draining the buffer; this wrapper-generated error reports
    /// `Exact(delivered)` for the prefix drained in this call, leaving the
    /// unwritten suffix in `Pending`. An over-report instead returns
    /// `InvalidData/AtLeast(delivered)`, does not consume the invalid count,
    /// and makes recovery indeterminate. An error returned by a drain write
    /// reports this call's accumulated drain progress and retains the
    /// underlying diagnostic. A valid `Exact` confirms the prefix already
    /// drained plus the failed write's confirmed prefix; the remaining suffix
    /// stays in `Pending` only when its structured cause is determinate. An
    /// `AtLeast` report or uncertain structured cause makes recovery
    /// indeterminate, even when the outer progress is `Exact`. `Io` and
    /// `Flush` causes are classified by their own progress, without inspecting
    /// an arbitrary I/O payload's source chain. If delivery is indeterminate,
    /// the returned error shares its diagnostic with the latched recovery
    /// cause. Also returns
    /// [`ErrorKind::InvalidData`] if the writer reports an impossible item
    /// count. After the pending window drains successfully, this method calls
    /// [`Output::flush`] on the wrapped output, including when the window was
    /// empty. A drain error returns immediately and skips that final flush. A
    /// normally returned wrapped flush error is wrapped in
    /// [`TransferError::Flush`] with `Exact(delivered)`, where `delivered` is
    /// the number of items this layer drained in this call; the original I/O
    /// error remains the diagnostic leaf. Such a returned flush error does not
    /// make recovery indeterminate. An unwind during a write or the final
    /// flush does make recovery indeterminate, because no normal result is
    /// available to classify. Normally returned position-query and seek
    /// errors likewise do not latch uncertain write recovery. If recovery is
    /// already indeterminate on entry, returns `RecoveryRequired` with the
    /// latched cause's error kind.
    ///
    /// # Panics
    ///
    /// If an underlying write or flush call unwinds, recovery is indeterminate.
    #[inline]
    pub fn flush(&mut self) -> Result<()> {
        self.ensure_recovery_is_determinate()?;
        let delivered = self.flush_buffer()?;
        self.recovery_indeterminate = true;
        let result = Output::flush(&mut self.inner);
        self.recovery_indeterminate = false;
        self.recovery_cause = None;
        result.map_err(|error| {
            TransferError::flush_with_diagnostic(error, TransferProgress::Exact(delivered), false, false)
        })
    }

    /// Returns the logical output position without flushing pending items.
    ///
    /// The returned position is the wrapped output's current position plus the
    /// number of items currently pending in this buffer.
    ///
    /// # Returns
    ///
    /// Returns the logical stream position in output items.
    ///
    /// # Errors
    ///
    /// Returns any error normally produced while querying the wrapped output
    /// position. Such a returned seek error is passed through and does not
    /// make recovery indeterminate. Returns [`ErrorKind::InvalidData`] if
    /// adding the pending item count overflows `u64`, or `RecoveryRequired`
    /// with the latched cause's error kind if recovery is already
    /// indeterminate on entry. That refusal is `SeekError::Drain` with the
    /// `RecoveryRequired` cause and both position fields `None`. Overflow is
    /// [`SeekError::Primary`]; errors returned by the inner position query
    /// retain their original [`SeekError`] shape.
    ///
    /// # Panics
    ///
    /// If the underlying position query unwinds, recovery is indeterminate.
    #[inline]
    pub fn stream_position(&mut self) -> std::result::Result<u64, SeekError>
    where
        O: SeekableOutput,
    {
        self.ensure_recovery_is_determinate()
            .map_err(|error| SeekError::drain(error, None, None))?;
        self.recovery_indeterminate = true;
        let result = Seekable::seek_to(&mut self.inner, SeekFrom::Current(0));
        self.recovery_indeterminate = false;
        let position = result?;
        position.checked_add(self.buffer.available() as u64).ok_or_else(|| {
            SeekError::primary(
                Error::new(
                    ErrorKind::InvalidData,
                    "buffered pending items overflow wrapped output position",
                ),
                Some(position),
                None,
            )
        })
    }

    /// Seeks the wrapped output in items.
    ///
    /// For [`SeekFrom::Current`] (0), returns the logical position including
    /// pending items without draining the buffer. Other seek requests drain
    /// pending items before repositioning the inner output. Call
    /// [`Self::flush`] explicitly and check its result when buffered data
    /// must be passed to the inner output.
    ///
    /// # Parameters
    ///
    /// - `position`: Target seek position in output items.
    ///
    /// # Returns
    ///
    /// Returns the new stream position in items.
    ///
    /// # Errors
    ///
    /// Returns a draining error if pending items cannot be written, including
    /// the wrapper-generated [`ErrorKind::WriteZero`] after an underlying
    /// `Ok(0)` (known zero progress), or [`ErrorKind::InvalidData`] if the
    /// writer reports an impossible count. A drain error, including an
    /// underlying `WriteZero`, reports progress accumulated across that drain
    /// call and retains its structured diagnostic. The confirmed prefix is
    /// removed; the exact suffix remains pending only when the cause is
    /// determinate. An `AtLeast` report or uncertain structured cause makes
    /// recovery indeterminate. For `Io` and `Flush` causes, the variant's own
    /// progress is the leaf; an
    /// arbitrary I/O payload's source chain is not inspected. An impossible
    /// count is rejected without consuming the reported count and makes
    /// recovery indeterminate. After a successful drain, a normally returned
    /// seek error is marked as the seek stage by [`SeekError`] and does not
    /// make recovery indeterminate. A `Current(0)` position query has the
    /// same rule and does not drain the buffer. Returns `RecoveryRequired`
    /// with the latched cause's error kind if recovery is already
    /// indeterminate on entry, represented as `SeekError::Drain` with the
    /// `RecoveryRequired` cause and both position fields `None`. Drain
    /// failures before delegation also use `SeekError::Drain`; after a
    /// successful drain,
    /// delegated seek errors retain their inner shape, including
    /// [`SeekError::Branch`] from a tee output.
    ///
    /// # Panics
    ///
    /// If an underlying write or seek call unwinds, recovery is indeterminate.
    #[inline]
    pub fn seek_to(&mut self, position: SeekFrom) -> std::result::Result<u64, SeekError>
    where
        O: SeekableOutput,
    {
        self.ensure_recovery_is_determinate()
            .map_err(|error| SeekError::drain(error, None, None))?;
        match position {
            SeekFrom::Current(0) => self.stream_position(),
            other => {
                self.flush_buffer()
                    .map_err(|error| SeekError::drain(error, None, None))?;
                self.recovery_indeterminate = true;
                let result = Seekable::seek_to(&mut self.inner, other);
                self.recovery_indeterminate = false;
                result
            }
        }
    }

    /// Rejects further operations after an inner write leaves recovery
    /// indeterminate.
    fn ensure_recovery_is_determinate(&self) -> Result<()> {
        if self.recovery_indeterminate {
            let cause = self.recovery_cause.clone().unwrap_or_else(|| {
                Arc::new(TransferError::from_io(
                    Error::other("an output operation did not return"),
                    TransferProgress::AtLeast(0),
                ))
            });
            return Err(TransferError::recovery_required(cause));
        }
        Ok(())
    }

    /// Records an uncertain output failure while preserving its first error.
    ///
    /// # Parameters
    ///
    /// - `cause`: The first failure whose side effects are not fully known.
    fn mark_recovery_indeterminate(&mut self, cause: TransferError) -> TransferError {
        let (shared_view, cause) = TransferError::into_shared_cause(cause);
        self.recovery_cause = Some(cause);
        self.recovery_indeterminate = true;
        shared_view
    }

    /// Flushes buffered items to the wrapped writer.
    ///
    /// The method retries interrupted writes. If an error occurs after some
    /// items have been written, the already-written items are removed from the
    /// front of the buffer and the unwritten suffix is kept for a later retry.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` once all currently buffered items have been written to
    /// the wrapped writer.
    ///
    /// # Errors
    ///
    /// Returns errors from writes to the wrapped output. Each returned drain
    /// error accumulates the prefix confirmed earlier in this call and retains
    /// the failed write's structured diagnostic. A fully determinate error
    /// consumes its confirmed prefix and leaves the exact unsent suffix in
    /// `Pending`; an `AtLeast` report or uncertain structured `Drain`/`Mirror`
    /// cause makes recovery indeterminate. `Io` and `Flush` cause nodes use
    /// their own progress, and arbitrary I/O payload source chains are opaque.
    /// If the writer returns `Ok(0)` before all buffered
    /// items are drained, the wrapper generates [`ErrorKind::WriteZero`] with
    /// `Exact(drained)` after recording the confirmed prefix, so the remaining
    /// suffix stays `Pending`. If the writer over-reports, the wrapper returns
    /// [`ErrorKind::InvalidData`] with `AtLeast(drained)`: it does not consume
    /// the invalid count, keeps earlier confirmed progress consumed, and marks
    /// recovery indeterminate. This helper drains the buffer only; the final
    /// wrapped flush is a separate stage with its own progress contract.
    ///
    /// # Panics
    ///
    /// If an underlying write call unwinds, recovery is indeterminate.
    fn flush_buffer(&mut self) -> Result<usize> {
        let mut drained = 0;
        while !self.buffer.is_empty() {
            let position = self.buffer.position();
            let available = self.buffer.available();
            // SAFETY: `position..position + available` is the current readable
            // range maintained by `Buffer`.
            self.recovery_indeterminate = true;
            let result = unsafe { self.inner.write_unchecked(self.buffer.data(), position, available) };
            match result {
                Ok(0) => {
                    self.recovery_indeterminate = false;
                    self.buffer.compact();
                    return Err(TransferError::from_io(
                        Error::new(ErrorKind::WriteZero, "failed to write buffered data"),
                        TransferProgress::Exact(drained),
                    ));
                }
                Ok(written) => {
                    if let Err(error) = validate_write_count(written, available) {
                        let cause = TransferError::from_io(error, TransferProgress::AtLeast(drained));
                        return Err(self.mark_recovery_indeterminate(cause));
                    }
                    self.recovery_indeterminate = false;
                    // SAFETY: The validated count is in `0..=available`.
                    unsafe {
                        self.buffer.consume(written);
                    }
                    drained += written;
                }
                Err(error) if error.is_retryable_interrupted() => {
                    self.recovery_indeterminate = false;
                }
                Err(error) => {
                    let delivered_before_error = drained;
                    let (written, progress_is_valid) = progress_within_request(&error, available);
                    if progress_is_valid && written != 0 {
                        // SAFETY: The implementation confirmed this accepted
                        // prefix and the count is within the offered range.
                        unsafe {
                            self.buffer.consume(written);
                        }
                    }
                    self.buffer.compact();
                    let error = error.with_accumulated_progress(delivered_before_error, available);
                    if !progress_is_valid || !is_fully_determinate(&error) {
                        return Err(self.mark_recovery_indeterminate(error));
                    }
                    self.recovery_indeterminate = false;
                    self.recovery_cause = None;
                    return Err(error);
                }
            }
        }
        self.buffer.clear();
        self.recovery_cause = None;
        Ok(drained)
    }

    /// Writes items into the internal buffer without checking spare capacity.
    ///
    /// # Parameters
    ///
    /// - `input`: Source items.
    /// - `input_index`: Starting index in `input`.
    /// - `count`: Number of items to copy.
    ///
    /// # Panics
    ///
    /// Panics in debug builds if the input range does not fit or `count`
    /// exceeds the spare buffer capacity. May also panic if cloning an item
    /// panics while copying through the buffer; such panics are not returned
    /// as I/O errors.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `input_index..input_index + count` is valid
    /// in `input`, that `count <= self.spare_capacity()`, and that the copied
    /// source range does not overlap with the destination range in the internal
    /// buffer.
    #[inline]
    unsafe fn write_to_buffer(&mut self, input: &[O::Item], input_index: usize, count: usize) {
        // SAFETY: The caller guarantees valid source and spare destination
        // ranges, and the buffer advances only after cloning succeeds.
        unsafe {
            self.buffer.copy_from(input, input_index, count);
        }
    }

    /// Writes items to the wrapped writer and validates the reported count.
    ///
    /// # Parameters
    ///
    /// - `input`: Source storage.
    /// - `input_index`: Starting index inside `input`.
    /// - `count`: Maximum number of items to write.
    ///
    /// # Returns
    ///
    /// Returns the number of items accepted by the wrapped writer.
    ///
    /// # Errors
    ///
    /// Returns the wrapped writer's I/O error, or [`ErrorKind::InvalidData`]
    /// if it reports an item count larger than `count`.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `input_index..input_index + count` is a
    /// valid range inside `input` and that the addition does not overflow.
    #[inline]
    unsafe fn write_inner(&mut self, input: &[O::Item], input_index: usize, count: usize) -> Result<usize> {
        // SAFETY: The caller guarantees the source range is valid.
        self.recovery_indeterminate = true;
        let result = unsafe { self.inner.write_unchecked(input, input_index, count) };
        self.finish_inner_write(result, count)
    }

    /// Classifies a normally returned inner write result for recovery.
    ///
    /// # Parameters
    ///
    /// - `result`: The wrapped writer's returned write result.
    /// - `count`: The maximum number of items requested from the writer.
    ///
    /// # Returns
    ///
    /// Returns the validated write result and updates whether recovery is
    /// determinate.
    ///
    /// # Errors
    ///
    /// Returns the wrapped writer's error, or [`ErrorKind::InvalidData`] if it
    /// reports more items than requested. Valid, fully determinate progress
    /// leaves recovery determinate; uncertain nested progress leaves it
    /// indeterminate. An impossible count is rejected without consuming the
    /// reported count. The returned original error is distinct from later
    /// `RecoveryRequired` errors, whose structured cause retains its class. An
    /// unwind has no returned original error and is represented later by a
    /// synthetic `Other/AtLeast(0)` cause.
    fn finish_inner_write(&mut self, result: Result<usize>, count: usize) -> Result<usize> {
        match result {
            Ok(written) => {
                if let Err(error) = validate_write_count(written, count) {
                    let cause = TransferError::from_io(error, TransferProgress::AtLeast(0));
                    return Err(self.mark_recovery_indeterminate(cause));
                }
                self.recovery_indeterminate = false;
                self.recovery_cause = None;
                Ok(written)
            }
            Err(error) if error.is_retryable_interrupted() => {
                self.recovery_indeterminate = false;
                Err(error)
            }
            Err(error) => {
                let (_, progress_is_valid) = progress_within_request(&error, count);
                if !progress_is_valid {
                    let cause =
                        TransferError::from_io(Error::new(ErrorKind::InvalidData, error), TransferProgress::AtLeast(0));
                    return Err(self.mark_recovery_indeterminate(cause));
                }
                if is_fully_determinate(&error) {
                    self.recovery_indeterminate = false;
                    self.recovery_cause = None;
                } else {
                    return Err(self.mark_recovery_indeterminate(error));
                }
                Err(error)
            }
        }
    }

    /// Writes all items in an indexed source range to the wrapped writer.
    ///
    /// # Parameters
    ///
    /// - `input`: Source storage.
    /// - `input_index`: Starting index inside `input`.
    /// - `count`: Number of items to write.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after every requested item is written.
    ///
    /// # Errors
    ///
    /// Returns the wrapped writer's error with progress accumulated from the
    /// confirmed prefix in this request, [`ErrorKind::WriteZero`] with
    /// `Exact(written)` if the writer cannot make progress, or
    /// [`ErrorKind::InvalidData`] if it reports an impossible item count. A
    /// returned suffix remains owned by the caller.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `input_index..input_index + count` is a
    /// valid range inside `input` and that the addition does not overflow.
    unsafe fn write_fully_inner(&mut self, input: &[O::Item], input_index: usize, count: usize) -> Result<()> {
        let mut written = 0;
        while written < count {
            let remaining = count - written;
            // SAFETY: `written < count`, so this suffix remains inside the
            // caller-validated source range.
            match unsafe { self.write_inner(input, input_index + written, remaining) } {
                Ok(0) => {
                    return Err(TransferError::from_io(
                        Error::new(ErrorKind::WriteZero, "failed to write whole buffer"),
                        TransferProgress::Exact(written),
                    ));
                }
                Ok(count) => written += count,
                Err(error) if error.is_retryable_interrupted() => {}
                Err(error) => return Err(error.with_accumulated_progress(written, remaining)),
            }
        }
        Ok(())
    }

    /// Handles slow-path raw writes that must flush or bypass the buffer.
    ///
    /// # Parameters
    ///
    /// - `input`: Source item slice.
    /// - `input_index`: Starting source index.
    /// - `count`: Number of items to write after the fast path determined that
    ///   they do not fit comfortably in the current spare buffer capacity.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after all requested items have been accepted either by
    /// the buffer or by the wrapped writer.
    ///
    /// # Errors
    ///
    /// Returns any I/O error produced while flushing pending items or writing a
    /// large input directly to the wrapped writer. Flush failures include
    /// [`ErrorKind::WriteZero`] if the writer reports that zero items were
    /// written before the buffer is drained, and [`ErrorKind::InvalidData`] if
    /// it reports more items than the requested range contained.
    ///
    /// # Safety
    ///
    /// The range `input_index..input_index + count` must be valid for `input`.
    #[cold]
    #[inline(never)]
    unsafe fn write_fully_cold(&mut self, input: &[O::Item], input_index: usize, count: usize) -> Result<()> {
        if count > self.spare_capacity() {
            self.flush_buffer()
                .map_err(|error| TransferError::drain(error, TransferProgress::Exact(0)))?;
        }
        if count >= self.buffer.capacity() {
            // SAFETY: The range covers the full source slice.
            unsafe { self.write_fully_inner(input, input_index, count) }
        } else {
            // SAFETY: After the optional flush, any input smaller than the
            // buffer capacity fits in the empty or sufficiently spare buffer.
            unsafe {
                self.write_to_buffer(input, input_index, count);
            }
            Ok(())
        }
    }

    /// Handles slow-path raw writes for single-write semantics.
    ///
    /// The method may accept fewer items than the input length when the write
    /// is delegated directly to the wrapped output.
    ///
    /// # Parameters
    ///
    /// - `input`: Source item slice.
    /// - `input_index`: Starting source index.
    /// - `count`: Maximum number of items to accept after the fast path
    ///   determined that they do not fit comfortably in the current spare
    ///   buffer capacity.
    ///
    /// # Returns
    ///
    /// Returns the number of items accepted. Buffered writes return `count`;
    /// direct writes return the item count reported by the wrapped writer.
    ///
    /// # Errors
    ///
    /// Returns any I/O error produced while flushing pending items or writing a
    /// large input directly to the wrapped writer. Flush failures include
    /// [`ErrorKind::WriteZero`] if the writer reports that zero items were
    /// written before the buffer is drained, and [`ErrorKind::InvalidData`] if
    /// it reports more items than the requested range contained.
    ///
    /// # Safety
    ///
    /// The range `input_index..input_index + count` must be valid for `input`.
    #[cold]
    #[inline(never)]
    unsafe fn write_cold(&mut self, input: &[O::Item], input_index: usize, count: usize) -> Result<usize> {
        if count > self.spare_capacity() {
            self.flush_buffer()
                .map_err(|error| TransferError::drain(error, TransferProgress::Exact(0)))?;
        }
        if count >= self.buffer.capacity() {
            // SAFETY: The range covers the full source slice.
            unsafe { self.write_inner(input, input_index, count) }
        } else {
            // SAFETY: After the optional flush, any input smaller than the
            // buffer capacity fits in the empty or sufficiently spare buffer.
            unsafe {
                self.write_to_buffer(input, input_index, count);
            }
            Ok(count)
        }
    }
}

impl<O> Output for BufferedOutput<O>
where
    O: Output,
    O::Item: Clone + Default,
{
    /// Item type accepted by the buffered output.
    type Item = O::Item;

    /// Reports that this output already buffers items internally.
    ///
    /// # Returns
    ///
    /// Always returns `true`.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        true
    }

    /// Writes items through the internal buffer.
    ///
    /// # Parameters
    ///
    /// - `input`: Source item slice.
    /// - `input_index`: Starting source index.
    /// - `count`: Maximum number of items to accept.
    ///
    /// # Returns
    ///
    /// Returns the number of items accepted. A large request delegated directly
    /// to the wrapped writer returns its count unchanged, including `Ok(0)`.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::WriteZero`] if a nonempty pending window cannot
    /// make progress, [`ErrorKind::InvalidData`] if the wrapped output reports
    /// an invalid count, or a write error from the wrapped output. The
    /// wrapper-generated `WriteZero` records `Exact(drained)` for the prefix
    /// already drained in this call and preserves the determinate suffix. A
    /// directly returned error preserves the window
    /// only when its progress and complete structured `Drain`/`Mirror` cause
    /// tree are determinate; `Io` and `Flush` cause nodes use their own
    /// progress, and arbitrary I/O payload source chains are opaque to this
    /// check. A success count over-report or failed progress over-report is
    /// rejected as `InvalidData/AtLeast(0)` for a direct write, preserving
    /// only the known lower bound and latching recovery as indeterminate. If
    /// the request first drains older buffered items and that drain
    /// fails, the outer error is `Drain/Exact(0)` for this request while its
    /// nested cause retains progress from draining the old window. An
    /// indeterminate failure latches its cause; later operations
    /// return `RecoveryRequired` with the cause's error kind.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors. Also panics in debug builds
    /// if the requested input range does not fit.
    ///
    /// # Safety
    ///
    /// The range `input_index..input_index + count` must be valid for `input`.
    #[inline(always)]
    unsafe fn write_unchecked(&mut self, input: &[O::Item], input_index: usize, count: usize) -> Result<usize> {
        // SAFETY: Forwarded from the trait caller.
        unsafe { BufferedOutput::write_unchecked(self, input, input_index, count) }
    }

    /// Writes items from the full input slice.
    ///
    /// # Parameters
    ///
    /// - `input`: Source item slice.
    ///
    /// # Returns
    ///
    /// Returns the number of items accepted.
    ///
    /// # Errors
    ///
    /// Follows [`BufferedOutput::write`]. In particular, a direct large write
    /// returns its accepted count, including zero; an error with valid
    /// determinate progress preserves the exact buffered suffix, while an
    /// uncertain structured cause latches recovery. If this request first
    /// drains older buffered items and that drain fails, the outer error is
    /// `Drain/Exact(0)` for this request and the nested cause retains the old
    /// window's drain progress.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors.
    #[inline(always)]
    fn write(&mut self, input: &[Self::Item]) -> Result<usize> {
        BufferedOutput::write(self, input)
    }

    /// Writes all items through the internal buffer.
    ///
    /// # Parameters
    ///
    /// - `input`: Source item slice.
    /// - `index`: Starting source index.
    /// - `count`: Number of items to write.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after every requested item is accepted.
    ///
    /// # Errors
    ///
    /// Follows [`BufferedOutput::write_fully`]. A direct large request that
    /// returns an error reports this request's accumulated confirmed prefix;
    /// its unwritten suffix remains with the caller rather than the recovery
    /// buffer. If this request first drains older buffered items and that
    /// drain fails, the outer error is `Drain/Exact(0)` for this request and
    /// the nested cause retains the old window's drain progress.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors. Also panics in debug builds
    /// if the requested input range does not fit.
    ///
    /// # Safety
    ///
    /// The range `index..index + count` must be valid for `input`.
    #[inline(always)]
    unsafe fn write_fully_unchecked(&mut self, input: &[Self::Item], index: usize, count: usize) -> Result<()> {
        // SAFETY: Forwarded from the trait caller.
        unsafe { BufferedOutput::write_fully_unchecked(self, input, index, count) }
    }

    /// Writes all items from the full input slice through the internal buffer.
    ///
    /// # Parameters
    ///
    /// - `input`: Source item slice.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after every item is accepted.
    ///
    /// # Errors
    ///
    /// Follows [`BufferedOutput::write_fully`], including its accumulated
    /// confirmed prefix and caller-owned unwritten suffix on direct-write
    /// failure. If this request first drains older buffered items and that
    /// drain fails, the outer error is `Drain/Exact(0)` for this request and
    /// the nested cause retains the old window's drain progress.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors.
    #[inline(always)]
    fn write_fully(&mut self, input: &[Self::Item]) -> Result<()> {
        BufferedOutput::write_fully(self, input)
    }

    /// Flushes pending items through the internal buffer.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after pending items and the wrapped output are flushed.
    ///
    /// # Errors
    ///
    /// Applies the same drain-error conversion and final-flush contract as
    /// [`BufferedOutput::flush`]. In particular, a drain error reports
    /// accumulated progress and retains its structured diagnostic; a
    /// determinate failure preserves the exact unsent suffix, while an
    /// indeterminate failure latches its cause. A drain failure returns
    /// without calling the wrapped output's final `flush`; after a successful
    /// drain it calls that method even for an empty window. A normally returned
    /// final-flush error is reported as [`TransferError::Flush`] with
    /// `Exact(n)`, where `n` is the number of items drained by this layer; the
    /// wrapped flush error and its progress remain in the structured cause.
    #[inline(always)]
    fn flush(&mut self) -> Result<()> {
        BufferedOutput::flush(self)
    }
}

impl<O> Seekable for BufferedOutput<O>
where
    O: SeekableOutput,
    <O as Output>::Item: Clone + Default,
{
    /// Item unit used for seek offsets.
    type Unit = <O as Output>::Item;

    /// Seeks the buffered output in item offsets.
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
    /// Returns an error reported while draining pending items or seeking the
    /// wrapped output, or `RecoveryRequired` with the latched cause's error
    /// kind if an inner I/O operation has indeterminate recovery. Entry-time
    /// recovery rejection is wrapped in `SeekError::Drain` with the
    /// `RecoveryRequired` cause and both position fields `None`. Drain
    /// failures before delegation use the same `SeekError::Drain` shape.
    /// Errors returned after delegation preserve the wrapped seek error shape.
    #[inline(always)]
    fn seek_to(&mut self, position: SeekFrom) -> std::result::Result<u64, SeekError> {
        BufferedOutput::seek_to(self, position)
    }
}

impl<O> Drop for BufferedOutput<O>
where
    O: Output,
    O::Item: Clone + Default,
{
    /// Attempts a best-effort drain unless an inner write has left recovery
    /// indeterminate.
    ///
    /// Any drain error is ignored because destructors cannot report it.
    fn drop(&mut self) {
        if !self.recovery_indeterminate {
            drop(self.flush_buffer());
        }
    }
}
