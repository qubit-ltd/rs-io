// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::TryReserveError;
use std::future::poll_fn;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;

use crate::AsyncClose;
use crate::AsyncDrainState;
use crate::AsyncOutput;
use crate::Buffer;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::async_io::MAX_READY_OPERATIONS_PER_POLL;
use crate::async_io::normalize_async_poll_error;
use crate::async_io::normalize_async_transfer_error;
use crate::buffered::BufferedOutputRecovery;
use crate::buffered::DEFAULT_BUFFER_CAPACITY;
use crate::traits::validate_write_count;

/// Buffered asynchronous item output.
///
/// Accepted items remain owned by this wrapper until the inner output accepts
/// them. Partial writes are committed before another [`Poll::Pending`], making
/// flushing cancellation-safe. Dropping this type cannot perform asynchronous
/// I/O; callers that need delivery guarantees must poll `flush` to completion
/// or recover the pending buffer through [`Self::into_parts`].
/// Recovery assumes that inner I/O calls obey their normal return contracts.
/// This type does not track poisoning or indeterminate delivery after an inner
/// I/O panic. If such a panic is caught, pending items may overlap with
/// external side effects; do not retry flushing or replay them without
/// reconciliation. Cancellation after normally returned polls retains the
/// reported progress, but does not provide a panic-recovery guarantee.
///
/// # Examples
///
/// ```
/// use std::future::Future;
/// use qubit_io::AsyncBufferedOutput;
/// use qubit_io::{AsyncOutput, TransferError, TransferResult};
/// use std::pin::Pin;
/// use std::sync::Arc;
/// use std::task::{Context, Poll, Wake, Waker};
///
/// struct RecordingOutput {
///     bytes: Vec<u8>,
///     flushed: bool,
/// }
///
/// impl AsyncOutput for RecordingOutput {
///     type Item = u8;
///
///     unsafe fn poll_write_unchecked(
///         self: Pin<&mut Self>,
///         _cx: &mut Context<'_>,
///         input: &[u8],
///         index: usize,
///         count: usize,
///     ) -> Poll<TransferResult<usize>> {
///         self.get_mut().bytes.extend_from_slice(&input[index..index + count]);
///         Poll::Ready(Ok(count))
///     }
///
///     fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
///         self.get_mut().flushed = true;
///         Poll::Ready(Ok(()))
///     }
/// }
///
/// struct NoopWake;
/// impl Wake for NoopWake {
///     fn wake(self: Arc<Self>) {}
/// }
///
/// let waker = Waker::from(Arc::new(NoopWake));
/// let mut cx = Context::from_waker(&waker);
/// let mut output = AsyncBufferedOutput::with_capacity(
///     RecordingOutput { bytes: Vec::new(), flushed: false },
///     8,
/// );
/// let operation = async {
///     output.write_fully_async(b"abc").await?;
///     assert_eq!(output.pending(), b"abc");
///     assert!(output.inner().bytes.is_empty());
///     output.flush_async().await?;
///     assert!(output.pending().is_empty());
///     assert_eq!(output.inner().bytes, b"abc");
///     assert!(output.inner().flushed);
///     Ok::<(), TransferError>(())
/// };
/// let mut operation = std::pin::pin!(operation);
/// match operation.as_mut().poll(&mut cx) {
///     Poll::Ready(Ok(())) => {}
///     Poll::Ready(Err(error)) => panic!("I/O failed: {error}"),
///     Poll::Pending => panic!("the recording output must always be ready"),
/// }
/// ```
///
/// # Type Parameters
///
/// - `O`: Asynchronous item output type.
#[must_use]
#[derive(Debug)]
pub struct AsyncBufferedOutput<O>
where
    O: AsyncOutput,
    O::Item: Clone + Default,
{
    /// Asynchronous output receiving buffered items.
    inner: O,
    /// Storage retaining accepted but undelivered items.
    buffer: Buffer<O::Item>,
    /// Whether uncertain write effects require explicit reconciliation.
    recovery_indeterminate: bool,
    /// Failure explaining the indeterminate output state.
    recovery_cause: Option<Arc<TransferError>>,
}

// The buffer is not structurally pinned.
impl<O> Unpin for AsyncBufferedOutput<O>
where
    O: AsyncOutput + Unpin,
    O::Item: Clone + Default,
{
}

impl<O> AsyncBufferedOutput<O>
where
    O: AsyncOutput,
    O::Item: Clone + Default,
{
    /// Creates a buffered output with the default item capacity.
    ///
    /// # Parameters
    ///
    /// - `inner`: Asynchronous item output to buffer.
    ///
    /// # Returns
    ///
    /// Returns a buffered output with [`DEFAULT_BUFFER_CAPACITY`] items.
    ///
    /// # Panics
    ///
    /// Panics if `O::Item::default()` or `O::Item::clone()` panics, or the
    /// default backing length exceeds [`Vec`]'s supported capacity.
    #[inline(always)]
    pub fn new(inner: O) -> Self {
        Self::with_capacity(inner, DEFAULT_BUFFER_CAPACITY)
    }

    /// Creates a buffered output with a requested item capacity.
    ///
    /// # Parameters
    ///
    /// - `inner`: Asynchronous item output to buffer.
    /// - `capacity`: Requested number of buffered items.
    ///
    /// # Returns
    ///
    /// Returns a buffered output whose actual capacity is at least one.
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

    /// Tries to create a buffered output with a requested item capacity.
    ///
    /// # Parameters
    ///
    /// - `inner`: Asynchronous item output to buffer.
    /// - `capacity`: Requested number of buffered items.
    ///
    /// # Returns
    ///
    /// Returns a buffered output whose actual capacity is at least one.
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
    pub fn try_with_capacity(inner: O, capacity: usize) -> Result<Self, TryReserveError> {
        Ok(Self {
            inner,
            buffer: Buffer::try_with_capacity(capacity)?,
            recovery_indeterminate: false,
            recovery_cause: None,
        })
    }

    /// Returns a shared reference to the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns the wrapped output. Items may still be pending in this wrapper.
    #[inline(always)]
    #[must_use = "use the wrapped output reference"]
    pub const fn inner(&self) -> &O {
        &self.inner
    }

    /// Returns a mutable reference to the wrapped output.
    ///
    /// Direct output calls can be ordered before items retained in the buffer.
    ///
    /// # Returns
    ///
    /// Returns the wrapped output.
    #[inline(always)]
    #[must_use = "use the mutable wrapped output reference"]
    pub fn inner_mut(&mut self) -> &mut O {
        &mut self.inner
    }

    /// Consumes this wrapper without flushing the wrapped output.
    ///
    /// This method does not call [`AsyncOutput::flush_async`] and performs no
    /// asynchronous I/O. Call [`AsyncOutput::flush_async`] before this method
    /// for normal completion. Otherwise, the returned buffer contains the
    /// pending items that the caller must write before continuing the logical
    /// stream. Recovery assumes that inner I/O calls obey their normal return
    /// contracts. This type does not track poisoning or indeterminate delivery
    /// after an inner I/O panic; if such a panic is caught, reconcile external
    /// side effects before retrying or replaying pending items.
    ///
    /// # Returns
    ///
    /// Returns the wrapped output and a [`BufferedOutputRecovery`] value.
    ///
    /// `Pending(buffer)` contains exactly the unsent suffix; an empty `Pending`
    /// window may be retried or needs no replay. A large write that bypasses
    /// the buffer remains caller-owned: use its reported progress to identify
    /// any unsent suffix, which is not stored in this buffer.
    /// `Indeterminate(buffer)` means delivery must be reconciled before replay,
    /// even when the buffer is
    /// empty. Async buffering does not latch panic poisoning: if an inner I/O
    /// call panicked and the panic was caught, reconcile external effects
    /// regardless of the returned window. The returned wrapper state is
    /// consumed and is not available for another flush.
    #[inline(always)]
    #[must_use = "the returned inner output and pending buffer must be handled"]
    pub fn into_parts(self) -> (O, BufferedOutputRecovery<O::Item>) {
        let recovery = if self.recovery_indeterminate {
            BufferedOutputRecovery::Indeterminate(self.buffer)
        } else {
            BufferedOutputRecovery::Pending(self.buffer)
        };
        (self.inner, recovery)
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

    /// Returns the number of pending buffered items.
    ///
    /// # Returns
    ///
    /// Returns the readable-window length awaiting delivery.
    #[inline(always)]
    #[must_use]
    pub const fn pending_len(&self) -> usize {
        self.buffer.available()
    }

    /// Returns the pending buffered item window.
    ///
    /// # Returns
    ///
    /// Returns items accepted by this wrapper but not yet accepted by the
    /// inner output.
    #[inline(always)]
    #[must_use]
    pub fn pending(&self) -> &[O::Item] {
        self.buffer.readable()
    }

    /// Returns the unused capacity in the internal buffer.
    ///
    /// # Returns
    ///
    /// Returns the number of items that can be buffered without draining.
    #[inline(always)]
    #[must_use]
    pub fn spare_capacity(&self) -> usize {
        self.buffer.spare_capacity()
    }

    /// Returns the full backing storage and the start and length of its spare
    /// tail.
    ///
    /// Call [`Self::advance`] after writing initialized items into the returned
    /// spare range.
    ///
    /// # Returns
    ///
    /// Returns `(storage, index, count)`, where `storage` is the full backing
    /// storage, `index` is the start of the spare range, and `count` is the
    /// number of spare items. The spare range is
    /// `storage[index..index + count]`.
    #[inline(always)]
    #[must_use]
    pub fn spare_raw_parts_mut(&mut self) -> (&mut [O::Item], usize, usize) {
        self.buffer.spare_raw_parts_mut()
    }

    /// Returns the spare item window through a pinned borrow.
    ///
    /// The returned slice does not structurally pin its items and is tied to
    /// this mutable borrow. Write initialized items in `storage[index..index +
    /// count]`, then call [`Self::advance_pinned`] before borrowing again.
    ///
    /// # Returns
    ///
    /// Returns `(storage, index, count)`, where the writable range is
    /// `storage[index..index + count]` and `count` is measured in items.
    #[inline]
    #[must_use]
    pub fn spare_raw_parts_mut_pinned(self: Pin<&mut Self>) -> (&mut [O::Item], usize, usize) {
        // SAFETY: The returned ordinary slice does not structurally pin items;
        // the pinned inner output remains untouched.
        let this = unsafe { self.get_unchecked_mut() };
        this.buffer.spare_raw_parts_mut()
    }

    /// Tries to ensure that the internal item capacity is at least `capacity`.
    ///
    /// Pending items are retained and this method performs no I/O.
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
    /// Panics if growing the backing buffer requires `O::Item::default()` or
    /// `O::Item::clone()` and either operation panics.
    #[inline(always)]
    pub fn try_reserve_capacity(&mut self, capacity: usize) -> Result<(), TryReserveError> {
        self.buffer.try_reserve_capacity(capacity)
    }

    /// Tries to reserve at least `capacity` item slots through a pinned borrow.
    ///
    /// Existing pending items are retained. This method performs no I/O and
    /// does not move the pinned inner output.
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
    /// Panics if growth requires `O::Item::default()` or `O::Item::clone()` and
    /// either operation panics.
    #[inline]
    pub fn try_reserve_capacity_pinned(self: Pin<&mut Self>, capacity: usize) -> Result<(), TryReserveError> {
        // SAFETY: Only the non-structurally-pinned buffer is accessed; the
        // pinned inner output remains untouched.
        let this = unsafe { self.get_unchecked_mut() };
        this.buffer.try_reserve_capacity(capacity)
    }

    /// Advances the pending-item limit without checking bounds.
    ///
    /// # Parameters
    ///
    /// - `count`: Number of initialized spare items to mark as pending.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `count <= self.spare_capacity()` and
    /// that the corresponding spare items have been initialized.
    #[inline(always)]
    pub unsafe fn advance(&mut self, count: usize) {
        // SAFETY: The caller guarantees that initialized items fit the spare
        // tail.
        unsafe {
            self.buffer.advance(count);
        }
    }

    /// Marks initialized spare items as pending through a pinned borrow.
    ///
    /// # Parameters
    ///
    /// - `count`: Number of initialized spare items to mark as pending.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `count <= self.spare_capacity()` and
    /// that the corresponding spare items have been initialized. The count is
    /// measured in items; zero is valid.
    #[inline]
    pub unsafe fn advance_pinned(self: Pin<&mut Self>, count: usize) {
        // SAFETY: Only the non-structurally-pinned buffer is accessed; the
        // pinned inner output remains untouched.
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: The caller guarantees the spare range is initialized and
        // fits.
        unsafe {
            this.buffer.advance(count);
        }
    }

    /// Polls delivery of pending items when `count` spare items are needed.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    /// - `count`: Minimum number of spare item slots to make available.
    ///
    /// # Returns
    ///
    /// Returns a ready success when the requested spare capacity is available,
    /// or [`Poll::Pending`] while the wrapped output is not ready.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidInput`] when `count` exceeds the buffer
    /// capacity, [`ErrorKind::WriteZero`] when draining makes no progress, or
    /// an error reported by the wrapped output.
    pub fn poll_ensure_spare_capacity(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        count: usize,
    ) -> Poll<TransferResult<()>> {
        let mut delivered = 0;
        self.poll_ensure_spare_capacity_with_progress(cx, count, &mut delivered)
    }

    /// Polls a capacity request while retaining its operation delivery count.
    ///
    /// # Parameters
    ///
    /// - `self`: Pinned buffered output whose pending bytes may be drained.
    /// - `cx`: Task context used to poll the wrapped output.
    /// - `count`: Spare capacity requested by the caller.
    /// - `delivered`: Operation-local count of bytes accepted while making
    ///   room.
    ///
    /// # Returns
    ///
    /// Pending while the wrapped output is pending, or the capacity result.
    fn poll_ensure_spare_capacity_with_progress(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        count: usize,
        delivered: &mut usize,
    ) -> Poll<TransferResult<()>> {
        if let Some(error) = self.as_ref().get_ref().recovery_error() {
            return Poll::Ready(Err(error));
        }
        if count > self.as_ref().get_ref().buffer.capacity() {
            return Poll::Ready(Err(TransferError::from_io(
                Error::new(
                    ErrorKind::InvalidInput,
                    "requested spare capacity exceeds buffered output capacity",
                ),
                TransferProgress::Exact(0),
            )));
        }
        if self.as_ref().get_ref().buffer.spare_capacity() < count {
            return self
                .as_mut()
                .poll_drain_pending(cx, delivered)
                .map(|result| result.map(|_| ()));
        }
        Poll::Ready(Ok(()))
    }

    /// Polls pending-item delivery without flushing the inner output.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    ///
    /// # Returns
    ///
    /// Returns [`Poll::Pending`] while the inner output is not ready, or a
    /// ready success after all pending items are delivered.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::WriteZero`] if the inner output accepts no
    /// pending item. `WouldBlock` and `Interrupted` from the inner output are
    /// normalized to [`io::ErrorKind::InvalidData`] with the original error in
    /// the cause chain. Other errors are returned unchanged.
    fn poll_drain_pending(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        delivered: &mut usize,
    ) -> Poll<TransferResult<()>> {
        if let Some(error) = self.as_ref().get_ref().recovery_error() {
            return Poll::Ready(Err(error));
        }
        // SAFETY: `inner` is never moved after projecting from this pinned
        // wrapper. `buffer` does not structurally pin any value.
        let this = unsafe { self.as_mut().get_unchecked_mut() };
        let mut ready_operations = 0;
        while !this.buffer.is_empty() {
            let result = {
                let pending = this.buffer.readable();
                // SAFETY: The pinned wrapper never moves `inner`.
                let inner = unsafe { Pin::new_unchecked(&mut this.inner) };
                inner.poll_write(cx, pending)
            };
            match result {
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(TransferError::from_io(
                        io::ErrorKind::WriteZero.into(),
                        TransferProgress::Exact(*delivered),
                    )));
                }
                Poll::Ready(Ok(written)) => {
                    if let Err(error) = validate_write_count(written, this.buffer.available()) {
                        let cause = TransferError::from_io(error, TransferProgress::AtLeast(*delivered));
                        return Poll::Ready(Err(this.mark_recovery_indeterminate(cause)));
                    }
                    // SAFETY: The local check validated `written` against the
                    // pending slice.
                    unsafe {
                        this.buffer.consume(written);
                    }
                    *delivered = delivered.saturating_add(written);
                    ready_operations += 1;
                    if !this.buffer.is_empty() && ready_operations >= MAX_READY_OPERATIONS_PER_POLL {
                        cx.waker().wake_by_ref();
                        return Poll::Pending;
                    }
                }
                Poll::Ready(Err(error)) => {
                    let error = normalize_async_poll_error(error);
                    let requested = this.buffer.available();
                    let uncertain = matches!(error.progress(), TransferProgress::AtLeast(_));

                    let error = error.with_accumulated_progress(*delivered, requested);
                    *delivered = match error.progress() {
                        TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
                    };
                    if uncertain || !async_error_is_determinate(&error) {
                        return Poll::Ready(Err(this.mark_recovery_indeterminate(error)));
                    }
                    return Poll::Ready(Err(error));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
        this.buffer.clear();
        Poll::Ready(Ok(()))
    }
}

impl<O> AsyncBufferedOutput<O>
where
    O: AsyncOutput,
    O::Item: Clone + Default,
{
    /// Returns a reconciliation error when earlier writes had uncertain
    /// effects.
    fn recovery_error(&self) -> Option<TransferError> {
        self.recovery_cause
            .as_ref()
            .map(|cause| TransferError::recovery_required(Arc::clone(cause)))
    }

    /// Records an uncertain first error while preserving it for the caller.
    ///
    /// # Parameters
    ///
    /// - `cause`: The original error whose progress or nested causes are not
    ///   safe to discard.
    fn mark_recovery_indeterminate(&mut self, cause: TransferError) -> TransferError {
        let (view, cause) = TransferError::into_shared_cause(cause);
        self.recovery_cause = Some(cause);
        self.recovery_indeterminate = true;
        view
    }
}

impl<O> AsyncBufferedOutput<O>
where
    O: AsyncOutput + Unpin,
    O::Item: Clone + Default,
{
    /// Asynchronously ensures that the pending buffer has room for at least
    /// `count` more items.
    ///
    /// Pending items are written to the wrapped output when necessary; this
    /// does not flush the wrapped output itself.
    ///
    /// # Parameters
    ///
    /// - `count`: Minimum number of spare item slots to make available.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` when the requested spare capacity is available.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidInput`] when `count` exceeds the buffer
    /// capacity, [`ErrorKind::WriteZero`] when the wrapped output makes no
    /// progress, or an error from the wrapped output.
    pub async fn ensure_spare_capacity_async(&mut self, count: usize) -> TransferResult<()> {
        let mut delivered = 0;
        poll_fn(|cx| Pin::new(&mut *self).poll_ensure_spare_capacity_with_progress(cx, count, &mut delivered)).await
    }
}

/// Checks that every stream effect represented by an asynchronous error is
/// exact.
///
/// # Parameters
///
/// - `error`: The error whose reported transfer effects are checked.
///
/// # Returns
///
/// `true` when the error and all nested causes report exact progress.
fn async_error_is_determinate(error: &TransferError) -> bool {
    match error {
        TransferError::Io { progress, .. } | TransferError::Flush { progress, .. } => {
            matches!(progress, TransferProgress::Exact(_))
        }
        TransferError::Drain { cause, progress } => {
            matches!(progress, TransferProgress::Exact(_)) && async_error_is_determinate(cause)
        }
        TransferError::Mirror {
            primary,
            branch,
            progress,
            mirrored,
        } => {
            matches!(progress, TransferProgress::Exact(_))
                && matches!(mirrored, TransferProgress::Exact(_))
                && primary.as_deref().is_none_or(async_error_is_determinate)
                && branch.as_deref().is_none_or(async_error_is_determinate)
        }
        TransferError::RecoveryRequired { .. } => false,
    }
}

impl<O> AsyncOutput for AsyncBufferedOutput<O>
where
    O: AsyncOutput,
    O::Item: Clone + Default,
{
    /// Item type accepted by the wrapped output.
    type Item = O::Item;

    /// Reports that this output already buffers items.
    ///
    /// # Returns
    ///
    /// Always returns `true`.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        true
    }

    /// Drains pending buffered items into an operation-owned progress count.
    ///
    /// # Parameters
    ///
    /// - `self`: Pinned buffered output whose pending items are delivered.
    /// - `cx`: Task context used to register a wake-up.
    /// - `delivered`: Counter updated with the confirmed delivered prefix.
    ///
    /// # Returns
    ///
    /// [`Poll::Pending`] while delivery needs another poll, or a ready result
    /// after the pending buffer is drained or an error occurs.
    fn poll_drain_buffer(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        delivered: &mut usize,
    ) -> Poll<TransferResult<()>> {
        self.poll_drain_pending(cx, delivered)
    }

    /// Drains this buffer, then continues through any wrapped buffer layers.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    /// - `state`: Operation-owned per-layer drain progress.
    ///
    /// # Returns
    ///
    /// Returns [`Poll::Pending`] while this layer or a wrapped layer has more
    /// items to deliver, or a ready result after the drain completes.
    fn poll_drain_buffer_with_state(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        state: &mut AsyncDrainState,
    ) -> Poll<TransferResult<()>> {
        state.mark_buffer();
        if !state.own_complete {
            match self.as_mut().poll_drain_pending(cx, &mut state.delivered) {
                Poll::Pending => {
                    state.deepest_delivered = state.delivered;
                    return Poll::Pending;
                }
                Poll::Ready(Err(error)) => {
                    state.deepest_delivered = state.delivered;
                    state.failure_uncertain = !async_error_is_determinate(&error);
                    let progress = error.progress();
                    return Poll::Ready(Err(TransferError::drain(error, progress)));
                }
                Poll::Ready(Ok(())) => {
                    state.own_complete = true;
                    state.deepest_delivered = state.delivered;
                }
            }
        }
        // SAFETY: Pinning this wrapper pins its inner output for the duration
        // of this call; the buffer and drain state are not structurally pinned.
        let this = unsafe { self.as_mut().get_unchecked_mut() };
        let inner = unsafe { Pin::new_unchecked(&mut this.inner) };
        let inner_state = state.inner();
        let result = inner.poll_drain_buffer_with_state(cx, inner_state);
        let (deepest_delivered, failure_uncertain) = (inner_state.deepest_delivered, inner_state.failure_uncertain);
        state.deepest_delivered = deepest_delivered;
        state.failure_uncertain = failure_uncertain;
        match result {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
            Poll::Ready(Err(error)) => Poll::Ready(Err(TransferError::drain(
                error,
                TransferProgress::Exact(state.delivered),
            ))),
        }
    }

    /// Polls one write through the retained item buffer.
    ///
    /// A zero-length request completes immediately. The method first uses
    /// spare buffer capacity, then drains pending items when necessary.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    /// - `input`: Source item slice.
    /// - `index`: Starting source index.
    /// - `count`: Maximum number of items to accept.
    ///
    /// # Returns
    ///
    /// Returns [`Poll::Pending`] when pending items cannot yet be delivered. A
    /// ready success contains the number of newly accepted items.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::WriteZero`] if draining makes no progress,
    /// [`io::ErrorKind::InvalidData`] if the wrapped output reports more items
    /// than requested, or another error from the wrapped output. An invalid
    /// count does not consume this buffer's pending window.
    ///
    /// # Panics
    ///
    /// May panic if cloning an item panics while copying through the buffer.
    /// Such panics are not returned as I/O errors. It may also panic if a
    /// nonzero requested input range does not fit. Debug builds validate
    /// buffered-copy ranges before copying.
    ///
    /// # Safety
    ///
    /// The range `index..index + count` must be valid for `input`.
    unsafe fn poll_write_unchecked(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        input: &[Self::Item],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        if count == 0 {
            return Poll::Ready(Ok(0));
        }
        if let Some(error) = self.as_ref().get_ref().recovery_error() {
            return Poll::Ready(Err(error));
        }

        // SAFETY: This projection only inspects the unpinned buffer field.
        let (spare, capacity) = unsafe {
            let this = self.as_mut().get_unchecked_mut();
            (this.buffer.spare_capacity(), this.buffer.capacity())
        };
        // Keep exact remaining-space writes buffered, but let a full-capacity
        // write into an empty buffer take the direct path below.
        if count <= spare && count < capacity {
            // SAFETY: The caller guarantees the source range and the branch
            // proves that the destination spare range is large enough.
            unsafe {
                self.as_mut().get_unchecked_mut().buffer.copy_from(input, index, count);
            }
            return Poll::Ready(Ok(count));
        }

        let mut delivered = 0;
        match self.as_mut().poll_drain_pending(cx, &mut delivered) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(error)) => {
                return Poll::Ready(Err(TransferError::drain(error, TransferProgress::Exact(0))));
            }
            Poll::Pending => return Poll::Pending,
        }

        // SAFETY: `inner` is never moved after projecting from this pinned
        // wrapper.
        let this = unsafe { self.as_mut().get_unchecked_mut() };
        if count >= capacity {
            let source = &input[index..index + count];
            // SAFETY: The pinned wrapper never moves `inner`.
            let inner = unsafe { Pin::new_unchecked(&mut this.inner) };
            return match inner.poll_write(cx, source) {
                Poll::Ready(Ok(written)) => match validate_write_count(written, count) {
                    Ok(()) => Poll::Ready(Ok(written)),
                    Err(error) => {
                        let cause = TransferError::from_io(error, TransferProgress::AtLeast(0));
                        let this = unsafe { self.as_mut().get_unchecked_mut() };
                        Poll::Ready(Err(this.mark_recovery_indeterminate(cause)))
                    }
                },
                Poll::Ready(Err(error)) => {
                    let error = normalize_async_poll_error(error);
                    if matches!(error.progress(), TransferProgress::AtLeast(_)) || !async_error_is_determinate(&error) {
                        let this = unsafe { self.get_unchecked_mut() };
                        return Poll::Ready(Err(this.mark_recovery_indeterminate(error)));
                    }
                    Poll::Ready(Err(error))
                }
                Poll::Pending => Poll::Pending,
            };
        }

        // SAFETY: Draining cleared the buffer, `count` fits its total
        // capacity, and the caller guarantees the source range.
        unsafe {
            this.buffer.copy_from(input, index, count);
        }
        Poll::Ready(Ok(count))
    }

    /// Polls delivery of pending items followed by the inner flush operation.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    ///
    /// # Returns
    ///
    /// Returns [`Poll::Pending`] while delivery or flushing is incomplete,
    /// otherwise a ready success result.
    ///
    /// On error, when this layer hands pending items to its inner output, the
    /// error's progress may report that local handoff count; the inner
    /// progress remains available in the structured cause. If this layer has
    /// no pending items to hand off, the error may report the inner progress
    /// directly. Counts from independent same-layer stages may be added, but
    /// overlapping reports must be combined with
    /// [`TransferError::flush_progress_after_drain`].
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::WriteZero`] if draining makes no progress,
    /// [`io::ErrorKind::InvalidData`] if the wrapped output reports an
    /// excessive count, or another error from the wrapped output. Invalid
    /// asynchronous error kinds from the flush operation are normalized to
    /// [`io::ErrorKind::InvalidData`].
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        if let Some(error) = self.as_ref().get_ref().recovery_error() {
            return Poll::Ready(Err(error));
        }
        let mut delivered = 0;
        match self.as_mut().poll_drain_pending(cx, &mut delivered) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error.with_flush_overlap())),
            Poll::Pending => return Poll::Pending,
        }
        // SAFETY: The pinned wrapper never moves `inner`.
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: `inner` remains pinned in place for this call.
        match unsafe { Pin::new_unchecked(&mut this.inner) }.poll_flush(cx) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
            Poll::Ready(Err(error)) => {
                let error = normalize_async_transfer_error(error);
                let progress = if delivered == 0 {
                    error.progress()
                } else if matches!(error.progress(), TransferProgress::AtLeast(_)) {
                    TransferProgress::AtLeast(delivered)
                } else {
                    TransferProgress::Exact(delivered)
                };
                let overlaps_delivered = error.flush_overlaps_delivered()
                    || matches!(
                        progress,
                        TransferProgress::Exact(count) | TransferProgress::AtLeast(count) if count > 0
                    );
                let actual_overlap = error.flush_has_actual_overlap() || delivered > 0;
                Poll::Ready(Err(TransferError::flush_with_diagnostic(
                    error,
                    progress,
                    overlaps_delivered,
                    actual_overlap,
                )))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<O> AsyncClose for AsyncBufferedOutput<O>
where
    O: AsyncClose,
    O::Item: Clone + Default,
{
    /// Polls delivery of pending items followed by closing the inner output.
    /// A failure during delivery is nested as a drain-stage cause while the
    /// outer result reports zero close-stage progress. A failure from the
    /// inner close operation is retained in the typed close details.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    ///
    /// # Returns
    ///
    /// Returns [`Poll::Pending`] while delivery or closing is incomplete,
    /// otherwise a ready success result.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::WriteZero`] if draining makes no progress,
    /// [`io::ErrorKind::InvalidData`] if the wrapped output reports an
    /// excessive count, or another error from the wrapped output. Invalid
    /// asynchronous error kinds from the close operation are normalized to
    /// [`io::ErrorKind::InvalidData`].
    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        if let Some(cause) = self.as_ref().get_ref().recovery_cause.as_ref() {
            let cause = TransferError::pre_close_failure(TransferError::from_shared_cause(
                Arc::clone(cause),
                TransferProgress::Exact(0),
            ));
            return Poll::Ready(Err(TransferError::recovery_required(Arc::new(cause))));
        }
        let mut delivered = 0;
        match self.as_mut().poll_drain_pending(cx, &mut delivered) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(error)) => {
                let progress = error.progress();
                let drain = TransferError::drain(error, progress);
                return Poll::Ready(Err(TransferError::pre_close_failure(TransferError::from_shared_cause(
                    Arc::new(drain),
                    TransferProgress::Exact(0),
                ))));
            }
            Poll::Pending => return Poll::Pending,
        }
        // SAFETY: The pinned wrapper never moves `inner`.
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: `inner` remains pinned in place for this call.
        match unsafe { Pin::new_unchecked(&mut this.inner) }.poll_close(cx) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
            Poll::Ready(Err(error)) => {
                let error = normalize_async_poll_error(error);
                let close_progress = error.progress();
                let details = TransferError::close_failure(TransferProgress::Exact(delivered), error);
                let result = if details.is_pre_close_failure() {
                    TransferError::recovery_required(Arc::new(details))
                } else if close_progress == TransferProgress::Exact(0) {
                    details
                } else {
                    TransferError::from_shared_cause(Arc::new(details), close_progress)
                };
                Poll::Ready(Err(result))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}
