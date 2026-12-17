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

use crate::AsyncByteOutput;
use crate::AsyncClose;
use crate::AsyncDrainState;
use crate::AsyncOutput;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::async_io::normalize_async_poll_error;
use crate::async_io::normalize_async_transfer_error;
use crate::traits::validate_write_count;

/// Asynchronous output that counts confirmed accepted items. An unknown stream
/// position, including an overreported count, is latched; take the inner
/// output with [`into_inner`](Self::into_inner), reconcile it externally, then
/// rebuild the wrapper before writing again.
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
/// use qubit_io::AsyncCountingOutput;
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
/// let mut output = AsyncCountingOutput::new(VecOutput { bytes: Vec::new() });
/// let waker = Waker::noop();
/// let mut cx = Context::from_waker(waker);
/// let mut write = output.write_async(b"abc");
/// assert!(matches!(Pin::new(&mut write).poll(&mut cx), Poll::Ready(Ok(3))));
/// assert_eq!(output.items_written(), 3);
/// assert_eq!(output.inner().bytes, b"abc");
/// ```
///
/// # Type Parameters
///
/// - `O`: Wrapped asynchronous output type.
#[must_use]
#[derive(Debug)]
pub struct AsyncCountingOutput<O> {
    /// Output whose successful writes are counted.
    inner: O,
    /// Saturating count of accepted items.
    items_written: u64,
    /// Failure retained while the underlying stream position is unknown.
    recovery_error: Option<Arc<TransferError>>,
}

impl<O> AsyncClose for AsyncCountingOutput<O>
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

impl<O> AsyncCountingOutput<O> {
    /// Creates a counting asynchronous output.
    ///
    /// # Parameters
    ///
    /// - `inner`: Asynchronous output to wrap.
    ///
    /// # Returns
    ///
    /// Returns an output whose item count starts at zero.
    #[inline(always)]
    pub const fn new(inner: O) -> Self {
        Self {
            inner,
            items_written: 0,
            recovery_error: None,
        }
    }

    /// Returns the successfully accepted item count.
    ///
    /// # Returns
    ///
    /// Returns a count that saturates at [`u64::MAX`].
    #[inline(always)]
    #[must_use]
    pub const fn items_written(&self) -> u64 {
        self.items_written
    }

    /// Returns a shared reference to the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns the wrapped asynchronous output.
    #[inline(always)]
    #[must_use]
    pub const fn inner(&self) -> &O {
        &self.inner
    }

    /// Returns a mutable reference to the wrapped output.
    ///
    /// Writes performed directly on the returned output are not included in
    /// this wrapper's item count.
    ///
    /// # Returns
    ///
    /// Returns the wrapped asynchronous output.
    #[inline(always)]
    #[must_use]
    pub fn inner_mut(&mut self) -> &mut O {
        &mut self.inner
    }

    /// Consumes this wrapper and returns the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns the asynchronous output.
    #[inline(always)]
    #[must_use]
    pub fn into_inner(self) -> O {
        self.inner
    }
}

impl<O> AsyncCountingOutput<O>
where
    O: AsyncByteOutput,
{
    /// Returns the successfully accepted byte count.
    ///
    /// # Returns
    ///
    /// Returns the same value as [`Self::items_written`].
    #[inline(always)]
    #[must_use]
    pub const fn bytes_written(&self) -> u64 {
        self.items_written
    }
}

impl<O> AsyncOutput for AsyncCountingOutput<O>
where
    O: AsyncOutput,
{
    /// Item type counted after successful writes.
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

    /// Forwards buffered delivery and its operation-owned progress counter.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register interest when delivery is pending.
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
        // SAFETY: `inner` is never moved while projecting this pinned wrapper.
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: The pinned wrapper keeps `inner` at a stable address.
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

    /// Polls a write and counts only a successful ready result.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    /// - `input`: Source item slice.
    /// - `index`: Starting source index.
    /// - `count`: Maximum number of items to write.
    ///
    /// # Returns
    ///
    /// Returns [`Poll::Pending`] when the output is not ready. A ready success
    /// contains the number of items accepted and added to the saturating count.
    ///
    /// # Errors
    ///
    /// Returns an I/O error reported by the wrapped output without changing the
    /// count. Nonzero poll-error progress is normalized to uncertain
    /// `AtLeast(0)` progress and latches the wrapper for recovery.
    ///
    /// An overreported count returns [`std::io::ErrorKind::InvalidData`] with
    /// `AtLeast(0)` progress and locks later writes until external recovery.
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
        let source = &input[index..index + count];
        let requested = source.len();
        // SAFETY: The pinned wrapper keeps `inner` at a stable address.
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
                let written_u64 = u64::try_from(written).unwrap_or(u64::MAX);
                this.items_written = this.items_written.saturating_add(written_u64);
                Poll::Ready(Ok(written))
            }
            Poll::Ready(Err(error)) => {
                let error = normalize_async_poll_error(error).with_accumulated_progress(0, requested);
                let progress = error.progress();
                let confirmed = match progress {
                    TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
                };
                this.items_written = this
                    .items_written
                    .saturating_add(u64::try_from(confirmed).unwrap_or(u64::MAX));
                if matches!(progress, TransferProgress::AtLeast(_))
                    || matches!(&error, TransferError::RecoveryRequired { .. })
                {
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
}
