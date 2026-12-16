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

use tokio::io::AsyncWrite;

use crate::AsyncClose;
use crate::TransferError;
use crate::traits::validate_write_count;

/// Exposes a Qubit byte [`crate::AsyncOutput`] as a Tokio [`AsyncWrite`].
///
/// # Type Parameters
///
/// - `O`: Qubit byte output type.
///
/// # Examples
///
/// ```
/// use qubit_io::TransferResult;
/// use std::pin::Pin;
/// use std::sync::Arc;
/// use std::task::Context;
/// use std::task::Poll;
/// use std::task::Wake;
/// use tokio::io::AsyncWrite;
///
/// use qubit_io::AsyncClose;
/// use qubit_io::AsyncOutput;
/// use qubit_io::TokioAsyncWrite;
///
/// struct Sink;
///
/// impl AsyncOutput for Sink {
///     type Item = u8;
///
///     unsafe fn poll_write_unchecked(
///         self: Pin<&mut Self>,
///         _cx: &mut Context<'_>,
///         input: &[u8],
///         _index: usize,
///         count: usize,
///     ) -> Poll<TransferResult<usize>> {
///         Poll::Ready(Ok(count.min(input.len())))
///     }
///
///     fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
///         Poll::Ready(Ok(()))
///     }
/// }
///
/// impl AsyncClose for Sink {
///     fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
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
/// let mut writer = TokioAsyncWrite::new(Sink);
/// let waker = std::task::Waker::from(Arc::new(NoopWake));
/// let mut context = Context::from_waker(&waker);
/// assert!(matches!(
///     AsyncWrite::poll_write(Pin::new(&mut writer), &mut context, b"data"),
///     Poll::Ready(Ok(4)),
/// ));
/// ```
#[must_use]
#[repr(transparent)]
pub struct TokioAsyncWrite<O> {
    /// Qubit byte output exposed through Tokio.
    inner: O,
}

impl<O> TokioAsyncWrite<O> {
    /// Creates a Tokio writer around a Qubit byte output.
    ///
    /// # Parameters
    ///
    /// - `inner`: Qubit byte output to expose.
    ///
    /// # Returns
    ///
    /// Returns a Tokio writer adapter that owns `inner`.
    #[inline(always)]
    pub const fn new(inner: O) -> Self {
        Self { inner }
    }

    /// Returns a shared reference to the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns the wrapped Qubit output.
    #[inline(always)]
    #[must_use = "the wrapped output reference should be used"]
    pub const fn get_ref(&self) -> &O {
        &self.inner
    }

    /// Returns a mutable reference to the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns the wrapped Qubit output with mutable access.
    #[inline(always)]
    #[must_use = "the wrapped output reference should be used"]
    pub const fn get_mut(&mut self) -> &mut O {
        &mut self.inner
    }

    /// Projects a pinned adapter to its pinned wrapped output.
    ///
    /// # Returns
    ///
    /// Returns a pinned mutable reference to the wrapped Qubit output without
    /// moving it.
    #[inline(always)]
    #[must_use]
    pub fn get_pin_mut(self: Pin<&mut Self>) -> Pin<&mut O> {
        // SAFETY: The projection does not move `inner`, and the transparent
        // adapter never exposes a way to replace a pinned inner value.
        unsafe { self.map_unchecked_mut(|this| &mut this.inner) }
    }

    /// Consumes the adapter and returns the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns the owned Qubit output.
    #[inline(always)]
    #[must_use = "the wrapped output should be used"]
    pub fn into_inner(self) -> O {
        self.inner
    }
}

impl<O> AsyncWrite for TokioAsyncWrite<O>
where
    O: AsyncClose<Item = u8>,
{
    /// Polls one Tokio write through the wrapped Qubit output.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    /// - `input`: Source byte slice.
    ///
    /// # Returns
    ///
    /// Returns [`Poll::Pending`] when the output is not ready. A ready result
    /// contains the number of bytes accepted.
    ///
    /// # Errors
    ///
    /// Returns an I/O error reported by the wrapped output.
    /// Returns [`std::io::ErrorKind::InvalidData`] if the output reports more
    /// bytes than requested, or reports `WouldBlock` or `Interrupted`. These
    /// checks cannot roll back output side effects that already occurred.
    #[inline(always)]
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, input: &[u8]) -> Poll<std::io::Result<usize>> {
        if input.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let requested = input.len();
        self.get_pin_mut().poll_write(cx, input).map(|result| {
            let written =
                result.map_err(|error| transfer_error_to_io(crate::async_io::normalize_async_poll_error(error)))?;
            validate_write_count(written, requested)?;
            Ok(written)
        })
    }

    /// Polls flushing through the wrapped Qubit output.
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
    /// Returns an I/O error reported by the wrapped output. Invalid
    /// asynchronous error kinds are normalized to
    /// [`std::io::ErrorKind::InvalidData`].
    #[inline(always)]
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        self.get_pin_mut()
            .poll_flush(cx)
            .map(|result| result.map_err(transfer_error_to_io))
    }

    /// Polls closing through the wrapped Qubit output.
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
    /// Returns an I/O error reported by the wrapped output. Invalid
    /// asynchronous error kinds are normalized to
    /// [`std::io::ErrorKind::InvalidData`].
    #[inline(always)]
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        self.get_pin_mut()
            .poll_close(cx)
            .map(|result| result.map_err(transfer_error_to_io))
    }
}

/// Converts a transfer error for the Tokio I/O interface.
///
/// # Parameters
///
/// - `error`: Structured error to preserve as the standard I/O error cause.
fn transfer_error_to_io(error: TransferError) -> std::io::Error {
    let kind = match error.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted => std::io::ErrorKind::InvalidData,
        kind => kind,
    };
    std::io::Error::new(kind, error)
}
