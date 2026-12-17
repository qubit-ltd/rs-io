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

use crate::AsyncClose;
use crate::AsyncDrainState;
use crate::AsyncOutput;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::async_io::normalize_async_transfer_error;
use crate::traits::validate_write_count;

/// Adapts an owned pinned boxed asynchronous output, including a trait object.
///
/// # Type Parameters
///
/// - `O`: The boxed asynchronous output type, which may be unsized and
///   non-`Unpin`.
///
/// # Examples
///
/// ```
/// use qubit_io::AsyncOutput;
/// use qubit_io::BoxAsyncOutput;
/// use qubit_io::TransferResult;
/// use std::pin::Pin;
/// use std::task::Context;
/// use std::task::Poll;
///
/// struct DiscardOutput;
///
/// impl AsyncOutput for DiscardOutput {
///     type Item = u8;
///
///     unsafe fn poll_write_unchecked(
///         self: Pin<&mut Self>,
///         _cx: &mut Context<'_>,
///         _input: &[u8],
///         _index: usize,
///         count: usize,
///     ) -> Poll<TransferResult<usize>> {
///         Poll::Ready(Ok(count))
///     }
///
///     fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
///         Poll::Ready(Ok(()))
///     }
/// }
///
/// let output = BoxAsyncOutput::new(Box::new(DiscardOutput));
/// assert!(!output.is_buffered());
/// ```
#[must_use]
#[repr(transparent)]
pub struct BoxAsyncOutput<O>
where
    O: AsyncOutput + ?Sized,
{
    /// Pinned asynchronous output owned by this adapter.
    inner: Pin<Box<O>>,
}

impl<O> BoxAsyncOutput<O>
where
    O: AsyncOutput + ?Sized,
{
    /// Creates an asynchronous output adapter around `inner`.
    ///
    /// # Parameters
    ///
    /// - `inner`: Boxed asynchronous output to pin and adapt.
    ///
    /// # Returns
    ///
    /// Returns an adapter that owns and pins `inner`.
    #[inline(always)]
    pub fn new(inner: Box<O>) -> Self {
        Self {
            inner: Box::into_pin(inner),
        }
    }

    /// Creates an adapter from an already pinned boxed asynchronous output.
    ///
    /// This moves only the pinned box handle. It does not unpin or move the
    /// output, allocate, or perform I/O.
    ///
    /// # Parameters
    ///
    /// - `inner`: Pinned boxed asynchronous output to adapt.
    ///
    /// # Returns
    ///
    /// Returns an adapter that owns the same pinned output.
    ///
    /// # Examples
    ///
    /// ```
    /// use qubit_io::{AsyncOutput, BoxAsyncOutput};
    /// use qubit_io::TransferResult;
    /// use std::pin::Pin;
    /// use std::task::{Context, Poll};
    ///
    /// struct DiscardOutput;
    ///
    /// impl AsyncOutput for DiscardOutput {
    ///     type Item = u8;
    ///
    ///     unsafe fn poll_write_unchecked(
    ///         self: Pin<&mut Self>,
    ///         _cx: &mut Context<'_>,
    ///         _input: &[u8],
    ///         _index: usize,
    ///         count: usize,
    ///     ) -> Poll<TransferResult<usize>> {
    ///         Poll::Ready(Ok(count))
    ///     }
    ///
    ///     fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
    ///         Poll::Ready(Ok(()))
    ///     }
    /// }
    ///
    /// let output: Pin<Box<dyn AsyncOutput<Item = u8>>> = Box::pin(DiscardOutput);
    /// let output = BoxAsyncOutput::from_pin(output);
    /// assert!(!output.is_buffered());
    /// ```
    #[inline]
    pub fn from_pin(inner: Pin<Box<O>>) -> Self {
        Self { inner }
    }

    /// Returns a shared reference to the boxed asynchronous output.
    ///
    /// # Returns
    ///
    /// Returns the wrapped asynchronous output.
    #[inline(always)]
    #[must_use]
    pub fn get_ref(&self) -> &O {
        self.inner.as_ref().get_ref()
    }

    /// Projects a pinned adapter to its pinned boxed asynchronous output.
    ///
    /// # Returns
    ///
    /// Returns a pinned mutable reference to the wrapped output without moving
    /// it.
    #[inline(always)]
    #[must_use]
    pub fn get_pin_mut(self: Pin<&mut Self>) -> Pin<&mut O> {
        // SAFETY: Accessing the field through a pinned mutable reference does
        // not move `inner`, whose allocation remains pinned.
        let this = unsafe { self.get_unchecked_mut() };
        this.inner.as_mut()
    }

    /// Consumes this adapter and returns its pinned boxed asynchronous output.
    ///
    /// # Returns
    ///
    /// Returns the pinned boxed output so a potentially non-`Unpin` value stays
    /// pinned after extraction.
    #[inline(always)]
    #[must_use]
    pub fn into_inner(self) -> Pin<Box<O>> {
        self.inner
    }
}

impl<O> AsyncOutput for BoxAsyncOutput<O>
where
    O: AsyncOutput + ?Sized,
{
    /// Item type written to the wrapped asynchronous output.
    type Item = O::Item;

    /// Returns the wrapped output's buffering capability.
    ///
    /// # Returns
    ///
    /// Returns `true` when the wrapped output is buffered.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        self.get_ref().is_buffered()
    }

    /// Forwards a safe write while preserving the wrapped output's override.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    /// - `input`: Source item slice.
    ///
    /// # Returns
    ///
    /// Returns a pending state or the wrapped output's validated write result.
    ///
    /// # Errors
    ///
    /// Returns an error reported by the wrapped output, normalized to
    /// [`std::io::ErrorKind::InvalidData`] for forbidden async error kinds.
    #[inline(always)]
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, input: &[Self::Item]) -> Poll<TransferResult<usize>> {
        if input.is_empty() {
            return Poll::Ready(Ok(0));
        }
        self.get_pin_mut().poll_write(cx, input).map(|result| {
            result
                .map_err(|error| normalize_async_transfer_error(error).with_accumulated_progress(0, 0))
                .and_then(|written| {
                    validate_write_count(written, input.len())
                        .map(|()| written)
                        .map_err(|error| TransferError::from_io(error, TransferProgress::AtLeast(0)))
                })
        })
    }

    /// Forwards an unchecked asynchronous write to the pinned boxed output.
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
    /// Returns a pending state or the wrapped output's ready write result.
    ///
    /// # Errors
    ///
    /// Returns an error reported by the wrapped output.
    ///
    /// # Safety
    ///
    /// The range `index..index + count` must be valid for `input`.
    #[inline(always)]
    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        input: &[Self::Item],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        if count == 0 {
            return Poll::Ready(Ok(0));
        }
        // SAFETY: The caller's valid-range guarantee is forwarded unchanged.
        unsafe { self.get_pin_mut().poll_write_unchecked(cx, input, index, count) }.map(|result| {
            result
                .map_err(|error| normalize_async_transfer_error(error).with_accumulated_progress(0, 0))
                .and_then(|written| {
                    validate_write_count(written, count)
                        .map(|()| written)
                        .map_err(|error| TransferError::from_io(error, TransferProgress::AtLeast(0)))
                })
        })
    }

    /// Forwards an asynchronous flush to the pinned boxed output.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    ///
    /// # Returns
    ///
    /// Returns a pending state or the wrapped output's ready flush result.
    ///
    /// # Errors
    ///
    /// Returns an error reported while flushing the wrapped output.
    #[inline(always)]
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        self.get_pin_mut()
            .poll_flush(cx)
            .map(|result| result.map_err(normalize_async_transfer_error))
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
        self.get_pin_mut().poll_drain_buffer(cx, delivered)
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
        self.get_pin_mut().poll_drain_buffer_with_state(cx, state)
    }
}

impl<O> AsyncClose for BoxAsyncOutput<O>
where
    O: AsyncClose + ?Sized,
{
    /// Forwards an asynchronous close to the pinned boxed output.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    ///
    /// # Returns
    ///
    /// Returns a pending state or the wrapped output's ready close result.
    ///
    /// # Errors
    ///
    /// Returns an error reported while closing the wrapped output.
    #[inline(always)]
    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        self.get_pin_mut()
            .poll_close(cx)
            .map(|result| result.map_err(normalize_async_transfer_error))
    }
}
