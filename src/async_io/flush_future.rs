// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::future::Future;
use std::io::Error;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;

use crate::AsyncDrainState;
use crate::AsyncOutput;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::async_io::normalize_async_drain_error;
use crate::async_io::normalize_async_transfer_error;

/// Future that drains buffered items through the layered drain hook and flushes
/// an [`AsyncOutput`].
///
/// Confirmed buffered delivery is retained across polls in this Future. If the
/// Future is cancelled, its operation count is discarded with it.
/// Manual pollers that drive [`AsyncOutput::poll_drain_buffer`] and
/// [`AsyncOutput::poll_flush`] themselves can compose the error's counts with
/// [`TransferError::flush_progress_after_drain`], but those manual calls drive
/// only the legacy drain hook and final flush stage they invoke. This future
/// uses the layered drain hook, which can continue through wrapped outputs,
/// before final flushing. Only independent stages expressed in the same item
/// unit may be added.
///
/// # Panics
///
/// [`Future::poll`] panics when called again after this future has returned
/// [`Poll::Ready`].
///
/// # Type Parameters
///
/// - `'a`: Lifetime of the borrowed output.
/// - `O`: Asynchronous output type.
///
/// # Examples
///
/// ```
/// use qubit_io::AsyncOutput;
/// use qubit_io::FlushFuture;
/// use std::future::Future;
/// use qubit_io::TransferResult;
/// use std::pin::Pin;
/// use std::sync::Arc;
/// use std::task::Context;
/// use std::task::Poll;
/// use std::task::Wake;
/// use std::task::Waker;
///
/// struct Output;
///
/// impl AsyncOutput for Output {
///     type Item = u8;
///
///     unsafe fn poll_write_unchecked(
///         self: Pin<&mut Self>,
///         _cx: &mut Context<'_>,
///         _input: &[u8],
///         _index: usize,
///         _count: usize,
///     ) -> Poll<TransferResult<usize>> {
///         unreachable!("the example only flushes the output")
///     }
///
///     fn poll_flush(
///         self: Pin<&mut Self>,
///         _cx: &mut Context<'_>,
///     ) -> Poll<TransferResult<()>> {
///         Poll::Ready(Ok(()))
///     }
/// }
///
/// struct NoopWake;
///
/// impl Wake for NoopWake {
///     fn wake(self: Arc<Self>) {}
/// }
///
/// let mut output = Output;
/// let mut flush = Box::pin(FlushFuture::new(Pin::new(&mut output)));
/// let waker = Waker::from(Arc::new(NoopWake));
/// let mut context = Context::from_waker(&waker);
/// assert!(matches!(flush.as_mut().poll(&mut context), Poll::Ready(Ok(()))));
/// ```
#[must_use = "futures do nothing unless polled"]
pub struct FlushFuture<'a, O>
where
    O: AsyncOutput + ?Sized,
{
    /// Output being flushed.
    output: Pin<&'a mut O>,
    /// Number of buffered items delivered by this flush operation.
    drain_state: AsyncDrainState,
    /// Whether the flush operation has completed.
    completed: bool,
}

impl<'a, O> FlushFuture<'a, O>
where
    O: AsyncOutput + ?Sized,
{
    /// Creates a flush future from a pinned output.
    ///
    /// # Parameters
    ///
    /// - `output`: Pinned asynchronous output.
    ///
    /// # Returns
    ///
    /// Returns a future representing the flush operation.
    #[inline(always)]
    pub const fn new(output: Pin<&'a mut O>) -> Self {
        Self {
            output,
            drain_state: AsyncDrainState::new(),
            completed: false,
        }
    }
}

impl<O> Future for FlushFuture<'_, O>
where
    O: AsyncOutput + ?Sized,
{
    /// Result produced when the flush operation becomes ready.
    type Output = TransferResult<()>;

    /// Polls the flush operation.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    ///
    /// # Returns
    ///
    /// Returns [`Poll::Pending`] while flushing is incomplete. A ready result
    /// indicates whether flushing succeeded.
    ///
    /// # Errors
    ///
    /// Returns an I/O error reported by the output. Invalid asynchronous error
    /// kinds are normalized to [`std::io::ErrorKind::InvalidData`].
    ///
    /// # Panics
    ///
    /// Panics when polled after returning [`Poll::Ready`].
    #[inline]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        assert!(!this.completed, "FlushFuture polled after completion");
        match this
            .output
            .as_mut()
            .poll_drain_buffer_with_state(cx, &mut this.drain_state)
        {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(error)) => {
                this.completed = true;
                let delivered = this.drain_state.deepest_delivered;
                let progress = if this.drain_state.deepest_failure_uncertain() {
                    crate::TransferProgress::AtLeast(delivered)
                } else {
                    crate::TransferProgress::Exact(delivered)
                };
                return Poll::Ready(Err(normalize_async_drain_error(
                    TransferError::drain(error, progress),
                    delivered,
                )));
            }
            Poll::Ready(Ok(())) => {}
        }
        let result = this.output.as_mut().poll_flush(cx).map(|result| {
            result.map_err(|error| {
                let error = normalize_async_transfer_error(error);
                let terminal_hook = this.drain_state.has_default_terminal() || this.drain_state.has_legacy_terminal();
                let independent_legacy_delivery = this
                    .drain_state
                    .legacy_terminal_delivery()
                    .filter(|_| !error.flush_has_actual_overlap());
                let progress = if let (true, Some(delivered)) = (terminal_hook, independent_legacy_delivery) {
                    let combined = TransferProgress::Exact(delivered)
                        .checked_add(error.progress())
                        .unwrap_or(TransferProgress::AtLeast(usize::MAX));
                    match (this.drain_state.deepest_failure_uncertain(), combined) {
                        (true, TransferProgress::Exact(count)) => TransferProgress::AtLeast(count),
                        (_, progress) => progress,
                    }
                } else if terminal_hook
                    && matches!(
                        error.progress(),
                        crate::TransferProgress::Exact(0) | crate::TransferProgress::AtLeast(0)
                    )
                    && !error.flush_has_actual_overlap()
                {
                    this.drain_state
                        .deepest_buffer_delivery()
                        .map(|delivered| {
                            if error.progress() == crate::TransferProgress::AtLeast(0)
                                || this.drain_state.deepest_failure_uncertain()
                            {
                                crate::TransferProgress::AtLeast(delivered)
                            } else {
                                crate::TransferProgress::Exact(delivered)
                            }
                        })
                        .unwrap_or_else(|| error.flush_progress_after_drain(this.drain_state.delivered))
                } else {
                    error.flush_progress_after_drain(this.drain_state.delivered)
                };
                TransferError::flush(Error::new(error.kind(), error), progress)
            })
        });
        if result.is_ready() {
            this.completed = true;
        }
        result
    }
}
