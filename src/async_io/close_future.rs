// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;

use crate::AsyncClose;
use crate::AsyncDrainState;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::async_io::normalize_async_drain_error;
use crate::async_io::normalize_async_poll_error;

/// Collects confirmed counts from completed buffer layers in outer-to-inner
/// order.
///
/// # Parameters
///
/// - `state`: Operation state whose completed buffers are collected.
/// - `deliveries`: Destination for the confirmed counts.
fn collect_completed_buffer_deliveries(state: &AsyncDrainState, deliveries: &mut Vec<usize>) {
    if state.own_complete {
        deliveries.push(state.delivered);
    }
    if let Some(inner) = state.inner.as_deref() {
        collect_completed_buffer_deliveries(inner, deliveries);
    }
}

/// Future that drains buffered items and closes an [`AsyncClose`] output.
///
/// Confirmed buffered delivery is retained across polls in this Future. If the
/// Future is cancelled, its operation count is discarded while processed
/// output remains processed. A failure during pre-close delivery reports its
/// drain stage and progress directly. A compliant close-stage failure reports
/// `Exact(0)` progress; an invalid report retains `AtLeast(0)` to mark unknown
/// effects. [`TransferError::close_details`] retains the prior drain count and
/// underlying close failure.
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
/// use qubit_io::AsyncClose;
/// use qubit_io::AsyncOutput;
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
///         unreachable!("the example only closes the output")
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
/// impl AsyncClose for Output {
///     fn poll_close(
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
/// let waker = Waker::from(Arc::new(NoopWake));
/// let mut context = Context::from_waker(&waker);
/// let mut close = Box::pin(output.close_async());
/// assert!(matches!(close.as_mut().poll(&mut context), Poll::Ready(Ok(()))));
/// ```
#[must_use = "futures do nothing unless polled"]
pub struct CloseFuture<'a, O>
where
    O: AsyncClose + ?Sized,
{
    /// Output being closed.
    output: Pin<&'a mut O>,
    /// Number of buffered items delivered by this close operation.
    drain_state: AsyncDrainState,
    /// Whether the close operation has completed.
    completed: bool,
}

impl<'a, O> CloseFuture<'a, O>
where
    O: AsyncClose + ?Sized,
{
    /// Creates a close future from a pinned output.
    ///
    /// # Parameters
    ///
    /// - `output`: Pinned asynchronous output.
    ///
    /// # Returns
    ///
    /// Returns a future representing the close operation.
    #[inline(always)]
    pub const fn new(output: Pin<&'a mut O>) -> Self {
        Self {
            output,
            drain_state: AsyncDrainState::new(),
            completed: false,
        }
    }
}

impl<O> Future for CloseFuture<'_, O>
where
    O: AsyncClose + ?Sized,
{
    /// Result produced when the close operation becomes ready.
    type Output = TransferResult<()>;

    /// Polls the close operation.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    ///
    /// # Returns
    ///
    /// Returns [`Poll::Pending`] while closing is incomplete. A ready result
    /// indicates whether closing succeeded.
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
        assert!(!this.completed, "CloseFuture polled after completion");
        match this
            .output
            .as_mut()
            .poll_drain_buffer_with_state(cx, &mut this.drain_state)
        {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(error)) => {
                this.completed = true;
                let error = normalize_async_drain_error(error, this.drain_state.delivered);
                return Poll::Ready(Err(error));
            }
            Poll::Ready(Ok(())) => {}
        }
        let result = this.output.as_mut().poll_close(cx).map(|result| {
            result.map_err(|error| {
                if error.is_pre_close_failure() {
                    let error = normalize_async_poll_error(error);
                    return TransferError::drain(error, TransferProgress::Exact(this.drain_state.delivered));
                }
                let close_kind = error.kind();
                let mut deliveries = Vec::new();
                collect_completed_buffer_deliveries(&this.drain_state, &mut deliveries);
                let normalized_error = normalize_async_poll_error(error);
                let normalized_progress = normalized_error.progress();
                let normalized_kind = normalized_error.kind();
                let mut close_error = normalized_error;
                if normalized_progress != TransferProgress::Exact(0) || normalized_kind != close_kind {
                    for delivered in deliveries.iter().rev() {
                        close_error = TransferError::close_failure(TransferProgress::Exact(*delivered), close_error);
                    }
                } else {
                    close_error.restore_close_buffer_deliveries(&deliveries);
                }
                let delivered = deliveries.first().copied().unwrap_or(this.drain_state.delivered);
                let details = TransferError::close_failure(TransferProgress::Exact(delivered), close_error);
                if normalized_progress == TransferProgress::Exact(0) {
                    details
                } else {
                    TransferError::from_shared_cause(Arc::new(details), normalized_progress)
                }
            })
        });
        if result.is_ready() {
            this.completed = true;
        }
        result
    }
}
