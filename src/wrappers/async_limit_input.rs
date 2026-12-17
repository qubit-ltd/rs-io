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

use crate::AsyncInput;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::async_io::normalize_async_poll_error;
use crate::traits::validate_read_count;

/// Asynchronous input that exposes at most a fixed number of items.
/// Successful prefixes reduce the remaining limit. Nonzero error progress is
/// uncertain and leaves the limit unchanged while latching the input position
/// until recovery installs a known limit and input position.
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
/// use qubit_io::AsyncLimitInput;
/// use qubit_io::TransferResult;
/// use qubit_io::AsyncInput;
///
/// struct SliceInput {
///     bytes: &'static [u8],
///     position: usize,
/// }
///
/// impl AsyncInput for SliceInput {
///     type Item = u8;
///
///     unsafe fn poll_read_unchecked(
///         self: Pin<&mut Self>,
///         _cx: &mut Context<'_>,
///         output: &mut [u8],
///         index: usize,
///         count: usize,
///     ) -> Poll<TransferResult<usize>> {
///         let this = self.get_mut();
///         let count = count.min(this.bytes.len() - this.position);
///         output[index..index + count]
///             .copy_from_slice(&this.bytes[this.position..this.position + count]);
///         this.position += count;
///         Poll::Ready(Ok(count))
///     }
/// }
///
/// let mut input = AsyncLimitInput::new(SliceInput {
///     bytes: b"abc",
///     position: 0,
/// }, 2);
/// let mut output = [0; 3];
/// let waker = Waker::noop();
/// let mut cx = Context::from_waker(waker);
/// let mut read = input.read_async(&mut output);
/// assert!(matches!(Pin::new(&mut read).poll(&mut cx), Poll::Ready(Ok(2))));
/// assert_eq!(&output[..2], b"ab");
/// assert_eq!(input.remaining(), 0);
/// ```
///
/// # Type Parameters
///
/// - `I`: Wrapped asynchronous input type.
#[must_use]
#[derive(Debug)]
pub struct AsyncLimitInput<I> {
    /// Input constrained by this wrapper.
    inner: I,
    /// Number of items still exposed.
    remaining: u64,
    /// Cause that requires reconciliation before another limited read.
    recovery_error: Option<Arc<TransferError>>,
}

impl<I> AsyncLimitInput<I> {
    /// Creates a limited asynchronous input.
    ///
    /// # Parameters
    ///
    /// - `inner`: Asynchronous input to wrap.
    /// - `limit`: Maximum item count exposed by this wrapper.
    ///
    /// # Returns
    ///
    /// Returns an input with `limit` items remaining.
    #[inline(always)]
    pub const fn new(inner: I, limit: u64) -> Self {
        Self {
            inner,
            remaining: limit,
            recovery_error: None,
        }
    }

    /// Returns the remaining exposed item count.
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

    /// Reconciles the wrapped input externally and resumes with a new limit.
    ///
    /// # Parameters
    ///
    /// - `remaining`: Number of items available from the reconciled input
    ///   position.
    #[inline(always)]
    pub fn recover_with_remaining(&mut self, remaining: u64) {
        self.remaining = remaining;
        self.recovery_error = None;
    }

    /// Consumes the wrapper while preserving any unresolved recovery cause.
    #[inline(always)]
    #[must_use]
    pub fn into_parts(self) -> (I, u64, Option<Arc<TransferError>>) {
        (self.inner, self.remaining, self.recovery_error)
    }

    /// Returns a shared reference to the wrapped input.
    ///
    /// # Returns
    ///
    /// Returns the wrapped asynchronous input.
    #[inline(always)]
    #[must_use = "the wrapped input should be used"]
    pub const fn inner(&self) -> &I {
        &self.inner
    }

    /// Returns a mutable reference to the wrapped input.
    ///
    /// Reads performed directly on the returned input bypass this wrapper's
    /// remaining-item limit.
    ///
    /// # Returns
    ///
    /// Returns the wrapped asynchronous input.
    #[inline(always)]
    #[must_use = "the wrapped input should be used"]
    pub fn inner_mut(&mut self) -> &mut I {
        &mut self.inner
    }

    /// Consumes this wrapper and returns the wrapped input.
    ///
    /// # Returns
    ///
    /// Returns the asynchronous input without changing its position.
    #[inline(always)]
    #[must_use = "the wrapped input should be used"]
    pub fn into_inner(self) -> I {
        self.inner
    }
}

impl<I> AsyncInput for AsyncLimitInput<I>
where
    I: AsyncInput,
{
    /// Item type exposed by the limited input.
    type Item = I::Item;

    /// Preserves the wrapped input's buffering declaration.
    ///
    /// # Returns
    ///
    /// Returns the wrapped input's buffering declaration.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        self.inner.is_buffered()
    }

    /// Polls a read bounded by the remaining item count.
    ///
    /// The method completes with zero items without polling `inner` when the
    /// limit is exhausted or `count` is zero.
    ///
    /// # Parameters
    ///
    /// - `cx`: Task context used to register a wake-up.
    /// - `output`: Destination item slice.
    /// - `index`: Starting destination index.
    /// - `count`: Maximum number of items requested.
    ///
    /// # Returns
    ///
    /// Returns [`Poll::Pending`] when the input is not ready. A ready success
    /// contains the number of items read within the remaining limit.
    ///
    /// # Errors
    ///
    /// Returns an I/O error reported by the wrapped input without consuming the
    /// remaining limit. Nonzero poll-error progress is normalized to uncertain
    /// `AtLeast(0)` progress and latches the wrapper for recovery.
    ///
    /// An overreported count returns [`std::io::ErrorKind::InvalidData`] with
    /// `AtLeast(0)` progress, retains the cause and rejects later reads until
    /// recovery installs a known remaining limit.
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
        // SAFETY: `inner` is never moved while projecting this pinned wrapper.
        let this = unsafe { self.as_mut().get_unchecked_mut() };
        if let Some(cause) = &this.recovery_error {
            return Poll::Ready(Err(TransferError::recovery_required(Arc::clone(cause))));
        }
        if this.remaining == 0 {
            return Poll::Ready(Ok(0));
        }
        let requested = usize::try_from(this.remaining).unwrap_or(usize::MAX).min(count);
        let destination = &mut output[index..index + requested];
        // SAFETY: The pinned wrapper never moves `inner`.
        let inner = unsafe { Pin::new_unchecked(&mut this.inner) };
        match inner.poll_read(cx, destination) {
            Poll::Ready(Ok(read)) => {
                if let Err(error) = validate_read_count(read, requested) {
                    let cause = Arc::new(TransferError::from_io(error, TransferProgress::AtLeast(0)));
                    this.recovery_error = Some(Arc::clone(&cause));
                    return Poll::Ready(Err(TransferError::RecoveryRequired {
                        cause,
                        progress: TransferProgress::AtLeast(0),
                    }));
                }
                this.remaining -= read as u64;
                Poll::Ready(Ok(read))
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
}
