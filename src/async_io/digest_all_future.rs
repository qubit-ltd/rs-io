// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::future::Future;
use std::io::Error;
use std::io::ErrorKind;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;

use digest::Digest;
use digest::Output;

use crate::AsyncByteInput;
use crate::DEFAULT_COPY_BUFFER_SIZE;
use crate::TransferProgress;
use crate::async_io::MAX_READY_OPERATIONS_PER_POLL;
use crate::async_io::normalize_async_poll_error;
use crate::traits::validate_read_count;

/// Adds newly confirmed digest input bytes without wrapping the progress count.
///
/// # Parameters
///
/// - `progress`: Confirmed count and its current certainty.
/// - `read`: Newly confirmed byte count.
///
/// # Returns
///
/// The safely accumulated progress, saturating at `AtLeast(usize::MAX)`.
fn add_confirmed_bytes(progress: TransferProgress, read: usize) -> TransferProgress {
    progress
        .checked_add(TransferProgress::Exact(read))
        .unwrap_or(TransferProgress::AtLeast(usize::MAX))
}

/// Converts confirmed digest progress into the lower bound for an uncertain
/// step.
///
/// # Parameters
///
/// - `progress`: Confirmed digest byte count.
///
/// # Returns
///
/// The same count with lower-bound certainty.
fn lower_bound(progress: TransferProgress) -> TransferProgress {
    match progress {
        TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => TransferProgress::AtLeast(count),
    }
}

/// Future that reads the remaining bytes of an input and returns their digest.
///
/// # Examples
///
/// Read a short in-memory input to EOF and verify its SHA-256 digest:
///
/// ```
/// use std::future::Future;
/// use qubit_io::TransferResult;
/// use std::pin::Pin;
/// use std::task::{Context, Poll, Waker};
///
/// use qubit_io::{AsyncInput, DigestAllFuture};
/// use sha2::{Digest, Sha256};
///
/// struct Input { bytes: &'static [u8], position: usize }
///
/// impl AsyncInput for Input {
///     type Item = u8;
///
///     unsafe fn poll_read_unchecked(
///         mut self: Pin<&mut Self>, _cx: &mut Context<'_>, output: &mut [u8],
///         index: usize, count: usize,
///     ) -> Poll<TransferResult<usize>> {
///         let read = (self.bytes.len() - self.position).min(count);
///         output[index..index + read]
///             .copy_from_slice(&self.bytes[self.position..self.position + read]);
///         self.position += read;
///         Poll::Ready(Ok(read))
///     }
/// }
///
/// let mut input = Input { bytes: b"abc", position: 0 };
/// let mut future = DigestAllFuture::<_, Sha256>::new(Pin::new(&mut input));
/// let mut cx = Context::from_waker(Waker::noop());
/// let digest = match Future::poll(Pin::new(&mut future), &mut cx) {
///     Poll::Ready(Ok(digest)) => digest,
///     other => panic!("unexpected result: {other:?}"),
/// };
/// assert_eq!(digest, Sha256::digest(b"abc"));
/// ```
///
/// Available with the `digest` feature. Uses a fresh algorithm state and a
/// fixed-size bulk-read buffer. Progress survives `Pending`; cancellation
/// discards the partial digest without rewinding the input. One poll performs
/// at most 64 successful reads before self-waking to preserve executor
/// fairness.
///
/// # Panics
///
/// Polling after completion panics, including after an error.
///
/// # Type Parameters
///
/// - `'a`: Lifetime of the borrowed input.
/// - `I`: Asynchronous byte input, including pinned `!Unpin` inputs and trait
///   objects.
/// - `D`: Fixed-output digest algorithm.
#[must_use = "futures do nothing unless polled"]
pub struct DigestAllFuture<'a, I, D>
where
    I: AsyncByteInput + ?Sized,
    D: Digest,
{
    /// Input kept pinned for the entire borrow.
    input: Pin<&'a mut I>,
    /// Algorithm state, removed when the operation completes.
    hasher: Option<D>,
    /// Reused bulk-read storage, independent of input length.
    buffer: [u8; DEFAULT_COPY_BUFFER_SIZE],
    /// Number of bytes confirmed and incorporated into the digest.
    bytes_read: TransferProgress,
}

// No field is structurally pinned: the input itself stays behind Pin<&mut I>,
// and the algorithm is never exposed through a pinned reference.
impl<I, D> Unpin for DigestAllFuture<'_, I, D>
where
    I: AsyncByteInput + ?Sized,
    D: Digest,
{
}

impl<'a, I, D> DigestAllFuture<'a, I, D>
where
    I: AsyncByteInput + ?Sized,
    D: Digest,
{
    /// Creates a future with a fresh digest state at the current input
    /// position.
    ///
    /// # Parameters
    ///
    /// - `input`: Pinned byte input to read until EOF.
    ///
    /// # Returns
    ///
    /// Returns an unpolled future; construction performs no I/O.
    #[inline]
    pub fn new(input: Pin<&'a mut I>) -> Self {
        Self {
            input,
            hasher: Some(D::new()),
            buffer: [0; DEFAULT_COPY_BUFFER_SIZE],
            bytes_read: TransferProgress::Exact(0),
        }
    }
}

impl<I, D> Future for DigestAllFuture<'_, I, D>
where
    I: AsyncByteInput + ?Sized,
    D: Digest,
{
    /// Full digest of bytes read from the initial position to EOF.
    type Output = crate::TransferResult<Output<D>>;

    /// Polls bulk reads, retaining digest state across pending operations.
    ///
    /// # Parameters
    ///
    /// - `self`: Pinned mutable access to this future; polling after completion
    ///   panics.
    /// - `cx`: Task context used to register for input readiness and to wake
    ///   the executor when another poll is needed for fairness.
    ///
    /// # Errors
    ///
    /// Returns the input's read error, normalizing `WouldBlock` and
    /// `Interrupted` to [`std::io::ErrorKind::InvalidData`] while retaining the
    /// original error in the cause chain, or
    /// [`std::io::ErrorKind::InvalidData`] if the input reports more bytes than
    /// requested. Errors do not rewind consumed bytes or return a partial
    /// digest.
    ///
    /// # Panics
    ///
    /// Panics when polled after returning `Ready`.
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        assert!(this.hasher.is_some(), "DigestAllFuture polled after completion");
        for _ in 0..MAX_READY_OPERATIONS_PER_POLL {
            match this.input.as_mut().poll_read(cx, &mut this.buffer) {
                Poll::Ready(Ok(0)) => {
                    let hasher = this.hasher.take().expect("digest state is present until completion");
                    return Poll::Ready(Ok(hasher.finalize()));
                }
                Poll::Ready(Ok(read)) => {
                    if let Err(error) = validate_read_count(read, this.buffer.len()) {
                        this.hasher = None;
                        return Poll::Ready(Err(crate::TransferError::from_io(error, lower_bound(this.bytes_read))));
                    }
                    this.hasher
                        .as_mut()
                        .expect("digest state is present until completion")
                        .update(&this.buffer[..read]);
                    this.bytes_read = add_confirmed_bytes(this.bytes_read, read);
                }
                Poll::Ready(Err(error)) => {
                    this.hasher = None;
                    let error = normalize_async_poll_error(error);
                    let error = match this.bytes_read {
                        TransferProgress::Exact(count) => error.with_accumulated_progress(count, this.buffer.len()),
                        TransferProgress::AtLeast(count) => crate::TransferError::from_io(
                            Error::new(ErrorKind::InvalidData, error),
                            TransferProgress::AtLeast(count),
                        ),
                    };
                    return Poll::Ready(Err(error));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::task::Context;
    use std::task::Poll;
    use std::task::Waker;

    use sha2::Sha256;

    use super::DigestAllFuture;
    use super::add_confirmed_bytes;
    use crate::AsyncInput;
    use crate::TransferError;
    use crate::TransferProgress;

    #[test]
    fn test_digest_progress_saturates_and_retains_uncertainty() {
        assert_eq!(
            add_confirmed_bytes(TransferProgress::Exact(usize::MAX - 1), 1),
            TransferProgress::Exact(usize::MAX),
        );
        assert_eq!(
            add_confirmed_bytes(TransferProgress::Exact(usize::MAX - 1), 2),
            TransferProgress::AtLeast(usize::MAX),
        );
        assert_eq!(
            add_confirmed_bytes(TransferProgress::AtLeast(usize::MAX), 1),
            TransferProgress::AtLeast(usize::MAX),
        );
    }

    struct FailingInput;

    impl AsyncInput for FailingInput {
        type Item = u8;

        unsafe fn poll_read_unchecked(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _output: &mut [u8],
            _index: usize,
            _count: usize,
        ) -> Poll<crate::TransferResult<usize>> {
            Poll::Ready(Err(TransferError::from_io(
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, "digest source failure"),
                TransferProgress::Exact(0),
            )))
        }
    }

    #[test]
    fn test_digest_future_preserves_saturated_prefix_on_later_error() {
        let mut input = FailingInput;
        let mut future = DigestAllFuture::<_, Sha256>::new(Pin::new(&mut input));
        future.bytes_read = TransferProgress::AtLeast(usize::MAX);
        let mut cx = Context::from_waker(Waker::noop());

        let error = match Future::poll(Pin::new(&mut future), &mut cx) {
            Poll::Ready(Err(error)) => error,
            other => panic!("unexpected result: {other:?}"),
        };

        assert_eq!(error.progress(), TransferProgress::AtLeast(usize::MAX));
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("digest source failure"));
    }

    struct OverreportInput;

    impl AsyncInput for OverreportInput {
        type Item = u8;

        unsafe fn poll_read_unchecked(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _output: &mut [u8],
            _index: usize,
            _count: usize,
        ) -> Poll<crate::TransferResult<usize>> {
            Poll::Ready(Ok(usize::MAX))
        }
    }

    #[test]
    fn test_digest_future_preserves_saturated_prefix_on_later_overreport() {
        let mut input = OverreportInput;
        let mut future = DigestAllFuture::<_, Sha256>::new(Pin::new(&mut input));
        future.bytes_read = TransferProgress::AtLeast(usize::MAX);
        let mut cx = Context::from_waker(Waker::noop());

        let error = match Future::poll(Pin::new(&mut future), &mut cx) {
            Poll::Ready(Err(error)) => error,
            other => panic!("unexpected result: {other:?}"),
        };

        assert_eq!(error.progress(), TransferProgress::AtLeast(usize::MAX));
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }
}
