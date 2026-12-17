// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::pin::Pin;
use std::task::Context;
use std::task::Poll;

use crate::AsyncDrainState;
use crate::FlushFuture;
use crate::TransferResult;
use crate::WriteFullyFuture;
use crate::WriteFuture;
use crate::traits::validate_write_count;

/// Minimal runtime-independent asynchronous output interface over items.
///
/// `AsyncOutput` expresses readiness through [`Poll`] and does not depend on a
/// particular executor. File publication operations such as commit and abort
/// intentionally do not belong to this byte-transfer abstraction.
///
/// # Examples
///
/// Implement the trait for an in-memory output and inspect its buffering
/// behavior through the public API:
///
/// ```
/// use qubit_io::TransferResult;
/// use std::pin::Pin;
/// use std::task::Context;
/// use std::task::Poll;
/// use std::task::Waker;
///
/// use qubit_io::AsyncOutput;
///
/// #[derive(Default)]
/// struct VecOutput {
///     items: Vec<u8>,
/// }
///
/// impl AsyncOutput for VecOutput {
///     type Item = u8;
///
///     unsafe fn poll_write_unchecked(
///         self: Pin<&mut Self>,
///         _cx: &mut Context<'_>,
///         input: &[Self::Item],
///         index: usize,
///         count: usize,
///     ) -> Poll<TransferResult<usize>> {
///         let this = self.get_mut();
///         this.items.extend_from_slice(&input[index..index + count]);
///         Poll::Ready(Ok(count))
///     }
///
///     fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
///         Poll::Ready(Ok(()))
///     }
/// }
///
/// let mut output = VecOutput::default();
/// assert!(!output.is_buffered());
/// let mut cx = Context::from_waker(Waker::noop());
/// assert!(matches!(Pin::new(&mut output).poll_write(&mut cx, b"data"),
///                  Poll::Ready(Ok(4))));
/// assert!(matches!(Pin::new(&mut output).poll_flush(&mut cx),
///                  Poll::Ready(Ok(()))));
/// assert_eq!(b"data", output.items.as_slice());
/// ```
pub trait AsyncOutput {
    /// The item type written to this output.
    type Item;

    /// Returns whether this output already buffers items internally.
    ///
    /// # Returns
    ///
    /// `true` when callers should avoid automatically adding another generic
    /// item buffer.
    #[inline(always)]
    #[must_use]
    fn is_buffered(&self) -> bool {
        false
    }

    /// Polls an indexed write without checking the source range.
    ///
    /// # Parameters
    ///
    /// * `cx` - Task context used to register interest when output is pending.
    /// * `input` - Source storage.
    /// * `index` - Start index inside `input`.
    /// * `count` - Maximum number of items to write.
    ///
    /// # Returns
    ///
    /// [`Poll::Pending`] when no result is currently available, or a ready I/O
    /// result containing a count in `0..=count`. A zero `count` must
    /// immediately return `Poll::Ready(Ok(0))`.
    ///
    /// Before returning [`Poll::Pending`], the implementation must arrange for
    /// `cx`'s waker to be notified when progress may be possible. Neither
    /// `Poll::Pending` nor `Poll::Ready(Err(_))` may accept items.
    /// `WouldBlock` and `Interrupted` are forbidden at this asynchronous
    /// boundary. The safe method normalizes either kind to `InvalidData` while
    /// retaining the original error as its cause. A valid error reports exactly
    /// `Exact(0)` progress; `AtLeast(0)` and nonzero `Exact` progress are
    /// invalid. For a [`crate::TransferError::Mirror`], both lanes must report
    /// `Exact(0)`.
    ///
    /// # Errors
    ///
    /// Returns the output error reported by the implementation. A valid error
    /// reports `Exact(0)` progress; a [`crate::TransferError::Mirror`] must
    /// report `Exact(0)` on both lanes. The safe [`Self::poll_write`] method
    /// normalizes `WouldBlock` and `Interrupted` to `InvalidData`, retaining
    /// the original error as its cause. Invalid progress is normalized to
    /// `InvalidData` with `AtLeast(0)`, also retaining the original error.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `index..index + count` is a valid range
    /// inside `input` and that the addition does not overflow.
    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        input: &[Self::Item],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>>;

    /// Polls one write from the full source slice.
    ///
    /// # Parameters
    ///
    /// * `cx` - Task context used to register interest when output is pending.
    /// * `input` - Source storage.
    ///
    /// # Returns
    ///
    /// [`Poll::Pending`] or a ready result containing the accepted item count.
    /// A successful count above the source length is returned as `InvalidData`
    /// with `AtLeast(0)` progress. An error with `Exact(0)` progress is
    /// preserved, except `WouldBlock` and `Interrupted` become `InvalidData`
    /// with `Exact(0)`; the original error is retained as cause. Invalid
    /// progress, including a `Mirror` whose lanes are not both `Exact(0)`,
    /// becomes `InvalidData` with `AtLeast(0)`, retaining its cause. A future
    /// spanning multiple polls may include progress from earlier successful
    /// polls in its aggregate error.
    ///
    /// # Errors
    ///
    /// The default implementation converts `WouldBlock` and `Interrupted`
    /// errors from the underlying operation to
    /// [`std::io::ErrorKind::InvalidData`], retaining the original error in
    /// the cause chain. Other errors with valid `Exact(0)` progress are
    /// returned unchanged. A `Mirror` error is valid only when both lanes
    /// report `Exact(0)`. An error reporting invalid progress is normalized to
    /// `InvalidData` with `AtLeast(0)`, retaining the original error as its
    /// cause. It also returns `InvalidData` with
    /// `AtLeast(0)` progress if the implementation reports more items than
    /// requested. A future spanning multiple polls may include progress from
    /// earlier successful polls in its aggregate error.
    #[inline]
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, input: &[Self::Item]) -> Poll<TransferResult<usize>> {
        if input.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let requested = input.len();
        // SAFETY: The full input slice is a valid source range.
        match unsafe { self.poll_write_unchecked(cx, input, 0, requested) } {
            Poll::Ready(Ok(written)) => Poll::Ready(
                validate_write_count(written, requested)
                    .map(|()| written)
                    .map_err(|error| crate::TransferError::from_io(error, crate::TransferProgress::AtLeast(0))),
            ),
            Poll::Ready(Err(error)) => Poll::Ready(Err(crate::async_io::normalize_async_poll_error(error))),
            Poll::Pending => Poll::Pending,
        }
    }

    /// Polls delivery through this output and every wrapped buffering layer.
    ///
    /// The state belongs to the operation driving the hook and must be kept
    /// across polls. The default delegates to [`Self::poll_drain_buffer`],
    /// preserving implementations of the original drain hook.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    /// - `state`: Operation-owned progress for this layer and wrapped layers.
    ///
    /// # Returns
    ///
    /// Returns [`Poll::Pending`] while delivery is incomplete or a ready result
    /// after this output's drain hook completes.
    #[inline]
    fn poll_drain_buffer_with_state(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        state: &mut AsyncDrainState,
    ) -> Poll<TransferResult<()>> {
        let result = self.poll_drain_buffer(cx, &mut state.delivered);
        state.deepest_delivered = state.delivered;
        if let Poll::Ready(Err(error)) = &result {
            let valid_progress = match error.progress() {
                crate::TransferProgress::Exact(0) => true,
                crate::TransferProgress::Exact(count) => count <= state.delivered,
                crate::TransferProgress::AtLeast(_) => false,
            } && error.mirrored_progress().is_none_or(
                |progress| matches!(progress, crate::TransferProgress::Exact(count) if count <= state.delivered),
            );
            state.failure_uncertain = !valid_progress;
            state.mark_terminal_legacy();
        } else if state.delivered == 0 {
            state.mark_terminal_default();
        } else {
            state.mark_terminal_legacy();
        }
        result
    }

    /// Polls delivery of buffered items without performing the final flush.
    ///
    /// `delivered` is owned by the operation driving this method. An
    /// implementation that drains buffered items adds each newly confirmed
    /// item to it exactly once, including before returning [`Poll::Pending`].
    /// The caller may retain the count across polls and discard it when the
    /// operation is cancelled. Implementations must not retain this reference
    /// or operation count after returning.
    ///
    /// The default is for outputs without an internal drain phase: it resets
    /// `delivered` to zero and completes immediately.
    /// Overrides preserve the incoming count and add only newly confirmed
    /// deliveries to it.
    ///
    /// # Parameters
    ///
    /// * `cx` - Task context used to register interest when delivery is
    ///   pending.
    /// * `delivered` - Operation-owned count of items confirmed delivered while
    ///   draining.
    ///
    /// # Returns
    ///
    /// [`Poll::Pending`] while buffered delivery is incomplete, or a ready
    /// result after this output's legacy drain hook completes. This call does
    /// not itself drive wrapped outputs' layered drain hooks; named operations
    /// such as [`FlushFuture`] use `poll_drain_buffer_with_state` for that.
    ///
    /// # Errors
    ///
    /// Returns a structured error if buffered delivery fails.
    #[inline]
    fn poll_drain_buffer(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        delivered: &mut usize,
    ) -> Poll<TransferResult<()>> {
        let _ = cx;
        *delivered = 0;
        Poll::Ready(Ok(()))
    }

    /// Polls the flushing of internally buffered items.
    ///
    /// # Parameters
    ///
    /// * `cx` - Task context used to register interest when flushing is
    ///   pending.
    ///
    /// # Returns
    ///
    /// [`Poll::Pending`] or the ready flush result.
    ///
    /// This call performs the final flush stage. Manual callers that first
    /// call `poll_drain_buffer` should combine only the progress from those
    /// calls with [`crate::TransferError::flush_progress_after_drain`]. Named
    /// operations such as [`FlushFuture`] use the layered drain hook before
    /// this final stage.
    ///
    /// Before returning [`Poll::Pending`], the implementation must arrange for
    /// `cx`'s waker to be notified when flushing may progress. `WouldBlock` and
    /// `Interrupted` must not cross this asynchronous boundary.
    ///
    /// On error, the returned [`crate::TransferError`] reports progress for
    /// the failing stage. If this call hands items to a delegate, the report
    /// may count this layer's handoff while the delegate's progress remains in
    /// the structured cause. With no local handoff, the report may use the
    /// delegate's progress. Independent stages at the same layer and in the
    /// same item unit may be added; overlapping reports must be composed with
    /// [`crate::TransferError::flush_progress_after_drain`]. Manual pollers
    /// should use that method for whole-operation progress instead of adding
    /// raw reports themselves.
    ///
    /// # Errors
    ///
    /// Returns the flush error reported by the implementation.
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<TransferResult<()>>;

    /// Creates a future that performs one asynchronous write operation.
    ///
    /// # Type Parameters
    ///
    /// * `'a` - Shared lifetime of the output borrow and source slice.
    ///
    /// # Parameters
    ///
    /// * `input` - Source storage.
    ///
    /// # Returns
    ///
    /// A future that resolves with the number of accepted items.
    #[inline(always)]
    fn write_async<'a>(&'a mut self, input: &'a [Self::Item]) -> WriteFuture<'a, Self>
    where
        Self: Sized + Unpin,
    {
        WriteFuture::new(Pin::new(self), input)
    }

    /// Creates a future that writes the entire source slice.
    ///
    /// The returned future reports [`std::io::ErrorKind::WriteZero`] when
    /// output makes no progress.
    ///
    /// # Type Parameters
    ///
    /// * `'a` - Shared lifetime of the output borrow and source slice.
    ///
    /// # Parameters
    ///
    /// * `input` - Source storage.
    ///
    /// # Returns
    ///
    /// A future that resolves when every item has been accepted.
    #[inline(always)]
    fn write_fully_async<'a>(&'a mut self, input: &'a [Self::Item]) -> WriteFullyFuture<'a, Self>
    where
        Self: Sized + Unpin,
    {
        WriteFullyFuture::new(Pin::new(self), input)
    }

    /// Creates a future that flushes internally buffered items.
    ///
    /// # Returns
    ///
    /// A future that resolves with the flush result.
    #[inline(always)]
    fn flush_async(&mut self) -> FlushFuture<'_, Self>
    where
        Self: Sized + Unpin,
    {
        FlushFuture::new(Pin::new(self))
    }
}
