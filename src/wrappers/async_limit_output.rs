// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::pin::Pin;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;

use crate::AsyncClose;
use crate::AsyncDrainState;
use crate::AsyncOutput;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::async_io::normalize_async_poll_error;
use crate::async_io::normalize_async_transfer_error;
use crate::traits::validate_write_count;

/// Asynchronous output that accepts at most a fixed number of items.
/// Successful prefixes reduce the remaining limit. Nonzero error progress is
/// uncertain and leaves the limit unchanged while latching the output position
/// until recovery installs a known limit and output position.
///
/// # Examples
///
/// ```
/// use std::future::Future;
/// use std::io;
/// use std::pin::Pin;
/// use std::task::Context;
/// use std::task::Poll;
/// use std::task::Waker;
///
/// use qubit_io::AsyncLimitOutput;
/// use qubit_io::TransferResult;
/// use qubit_io::AsyncOutput;
///
/// struct VecOutput {
///     bytes: Vec<u8>,
/// }
///
/// impl AsyncOutput for VecOutput {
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
///         Poll::Ready(Ok(()))
///     }
/// }
///
/// let mut output = AsyncLimitOutput::new(VecOutput { bytes: Vec::new() }, 2);
/// let waker = Waker::noop();
/// let mut cx = Context::from_waker(waker);
/// let mut write = output.write_async(b"abc");
/// assert!(matches!(Pin::new(&mut write).poll(&mut cx), Poll::Ready(Ok(2))));
/// assert_eq!(output.remaining(), 0);
/// assert_eq!(output.inner().bytes, b"ab");
/// ```
///
/// # Type Parameters
///
/// - `O`: Wrapped asynchronous output type.
#[must_use]
#[derive(Debug)]
pub struct AsyncLimitOutput<O> {
    /// Output constrained by this wrapper.
    inner: O,
    /// Number of items still accepted.
    remaining: u64,
    /// Cause that requires reconciliation before another limited write.
    recovery_error: Option<Arc<TransferError>>,
}

impl<O> AsyncClose for AsyncLimitOutput<O>
where
    O: AsyncClose,
{
    /// Polls closing through the wrapped output.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    ///
    /// # Returns
    ///
    /// Returns [`Poll::Pending`] while closing is incomplete, otherwise a
    /// ready success result.
    ///
    /// # Errors
    ///
    /// Returns an error reported by the wrapped output. Invalid asynchronous
    /// error kinds are normalized to [`std::io::ErrorKind::InvalidData`].
    #[inline(always)]
    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        // SAFETY: `inner` is never moved while projecting this pinned wrapper.
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: The pinned wrapper keeps `inner` at a stable address.
        unsafe { Pin::new_unchecked(&mut this.inner) }
            .poll_close(cx)
            .map(|result| result.map_err(normalize_async_transfer_error))
    }
}

impl<O> AsyncLimitOutput<O> {
    /// Creates a limited asynchronous output.
    ///
    /// # Parameters
    ///
    /// - `inner`: Asynchronous output to wrap.
    /// - `limit`: Maximum item count accepted by this wrapper.
    ///
    /// # Returns
    ///
    /// Returns an output with `limit` items remaining.
    #[inline(always)]
    pub const fn new(inner: O, limit: u64) -> Self {
        Self {
            inner,
            remaining: limit,
            recovery_error: None,
        }
    }

    /// Returns the remaining accepted item count.
    ///
    /// # Returns
    ///
    /// Returns zero after the configured limit has been consumed.
    #[inline(always)]
    #[must_use]
    pub const fn remaining(&self) -> u64 {
        self.remaining
    }

    /// Returns the unresolved error that prevents reliable limit accounting.
    #[inline(always)]
    #[must_use]
    pub fn recovery_error(&self) -> Option<&Arc<TransferError>> {
        self.recovery_error.as_ref()
    }

    /// Reconciles the wrapped output externally and resumes with a new limit.
    ///
    /// # Parameters
    ///
    /// - `remaining`: Number of items available at the reconciled output
    ///   position.
    #[inline(always)]
    pub fn recover_with_remaining(&mut self, remaining: u64) {
        self.remaining = remaining;
        self.recovery_error = None;
    }

    /// Consumes the wrapper while preserving any unresolved recovery cause.
    #[inline(always)]
    #[must_use]
    pub fn into_parts(self) -> (O, u64, Option<Arc<TransferError>>) {
        (self.inner, self.remaining, self.recovery_error)
    }

    /// Returns a shared reference to the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns the wrapped asynchronous output.
    #[inline(always)]
    #[must_use = "the wrapped output should be used"]
    pub const fn inner(&self) -> &O {
        &self.inner
    }

    /// Returns a mutable reference to the wrapped output.
    ///
    /// Writes performed directly on the returned output bypass this wrapper's
    /// remaining-item limit.
    ///
    /// # Returns
    ///
    /// Returns the wrapped asynchronous output.
    #[inline(always)]
    #[must_use = "the wrapped output should be used"]
    pub fn inner_mut(&mut self) -> &mut O {
        &mut self.inner
    }

    /// Consumes this wrapper and returns the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns the asynchronous output.
    #[inline(always)]
    #[must_use = "the wrapped output should be used"]
    pub fn into_inner(self) -> O {
        self.inner
    }
}

impl<O> AsyncOutput for AsyncLimitOutput<O>
where
    O: AsyncOutput,
{
    /// Item type accepted by the limited output.
    type Item = O::Item;

    /// Preserves the wrapped output's buffering declaration.
    ///
    /// # Returns
    ///
    /// Returns the wrapped output's buffering declaration.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        self.inner.is_buffered()
    }

    /// Polls a write bounded by the remaining item count.
    ///
    /// The method completes with zero items without polling `inner` when the
    /// limit is exhausted or `count` is zero.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    /// - `input`: Source item slice.
    /// - `index`: Starting source index.
    /// - `count`: Maximum number of items offered.
    ///
    /// # Returns
    ///
    /// Returns [`Poll::Pending`] when the output is not ready. A ready success
    /// contains the number of items accepted within the remaining limit.
    ///
    /// # Errors
    ///
    /// Returns an I/O error reported by the wrapped output without consuming
    /// the remaining limit. Nonzero poll-error progress is normalized to
    /// uncertain `AtLeast(0)` progress and latches the wrapper for recovery.
    ///
    /// An overreported count returns [`std::io::ErrorKind::InvalidData`] with
    /// `AtLeast(0)` progress, retains the cause and rejects later writes until
    /// recovery installs a known remaining limit.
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
        // SAFETY: `inner` is never moved while projecting this pinned wrapper.
        let this = unsafe { self.as_mut().get_unchecked_mut() };
        if let Some(cause) = &this.recovery_error {
            return Poll::Ready(Err(TransferError::recovery_required(Arc::clone(cause))));
        }
        if this.remaining == 0 {
            return Poll::Ready(Ok(0));
        }
        let requested = usize::try_from(this.remaining).unwrap_or(usize::MAX).min(count);
        let source = &input[index..index + requested];
        // SAFETY: The pinned wrapper never moves `inner`.
        let inner = unsafe { Pin::new_unchecked(&mut this.inner) };
        match inner.poll_write(cx, source) {
            Poll::Ready(Ok(written)) => {
                if let Err(error) = validate_write_count(written, requested) {
                    let cause = Arc::new(TransferError::from_io(error, TransferProgress::AtLeast(0)));
                    this.recovery_error = Some(Arc::clone(&cause));
                    return Poll::Ready(Err(TransferError::RecoveryRequired {
                        cause,
                        progress: TransferProgress::AtLeast(0),
                    }));
                }
                this.remaining -= written as u64;
                Poll::Ready(Ok(written))
            }
            Poll::Ready(Err(error)) => {
                let error = normalize_async_poll_error(error).with_accumulated_progress(0, requested);
                let progress = error.progress();
                let confirmed = match progress {
                    TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
                };
                if confirmed != 0 {
                    this.remaining = this.remaining.saturating_sub(confirmed as u64);
                }
                let uncertain = matches!(progress, TransferProgress::AtLeast(_))
                    || matches!(&error, TransferError::RecoveryRequired { .. });
                if uncertain {
                    let cause = Arc::new(error);
                    this.recovery_error = Some(Arc::clone(&cause));
                    Poll::Ready(Err(TransferError::RecoveryRequired { cause, progress }))
                } else {
                    Poll::Ready(Err(error))
                }
            }
            Poll::Pending => Poll::Pending,
        }
    }

    /// Polls the wrapped output's flush operation.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    ///
    /// # Returns
    ///
    /// Returns [`Poll::Pending`] while flushing is incomplete, otherwise a
    /// ready success result.
    ///
    /// # Errors
    ///
    /// Returns an error reported by the wrapped output. Invalid asynchronous
    /// error kinds are normalized to [`std::io::ErrorKind::InvalidData`].
    #[inline(always)]
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        // SAFETY: `inner` is never moved while projecting this pinned wrapper.
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: The pinned wrapper keeps `inner` at a stable address.
        unsafe { Pin::new_unchecked(&mut this.inner) }
            .poll_flush(cx)
            .map(|result| result.map_err(normalize_async_transfer_error))
    }

    /// Forwards the legacy buffered-delivery hook and operation counter.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    /// - `delivered`: Count of items already confirmed by this operation.
    ///
    /// # Returns
    ///
    /// Returns the wrapped output's drain result without resetting its count.
    fn poll_drain_buffer(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        delivered: &mut usize,
    ) -> Poll<TransferResult<()>> {
        // SAFETY: `inner` is never moved while projecting this pinned wrapper.
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: The pinned wrapper keeps `inner` at a stable address.
        unsafe { Pin::new_unchecked(&mut this.inner) }.poll_drain_buffer(cx, delivered)
    }

    /// Forwards layered buffered delivery with per-layer operation state.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    /// - `state`: Operation-owned progress for this output and wrapped layers.
    ///
    /// # Returns
    ///
    /// Returns the wrapped output's drain result and deepest-layer progress.
    fn poll_drain_buffer_with_state(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        state: &mut AsyncDrainState,
    ) -> Poll<TransferResult<()>> {
        state.mark_transparent();
        // SAFETY: The pinned wrapper keeps `inner` at a stable address.
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: `inner` is never moved while projecting this pinned wrapper.
        let inner = unsafe { Pin::new_unchecked(&mut this.inner) };
        let (result, delivered, deepest_delivered) = {
            let inner_state = state.inner();
            let result = inner.poll_drain_buffer_with_state(cx, inner_state);
            (result, inner_state.delivered, inner_state.deepest_delivered)
        };
        state.delivered = delivered;
        state.deepest_delivered = deepest_delivered;
        result
    }
}
