// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io;
use std::io::SeekFrom;
use std::sync::Arc;

use digest::Digest;

use crate::ByteInput;
use crate::DEFAULT_COPY_BUFFER_SIZE;
use crate::Input;
use crate::SeekError;
use crate::Seekable;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::traits::validate_read_count;

/// Adds an operation's progress to an earlier digest prefix without wrapping.
///
/// # Parameters
///
/// - `error`: Transfer failure whose progress follows the current read.
/// - `confirmed_before`: Confirmed bytes from earlier successful reads.
/// - `requested`: Maximum bytes requested by the failing read.
///
/// # Returns
///
/// Returns the combined progress, saturating the lower bound at `usize::MAX`.
fn accumulate_digest_progress(
    error: TransferError,
    confirmed_before: TransferProgress,
    requested: usize,
) -> TransferError {
    let step = match error.progress() {
        TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
    };
    let (confirmed_count, confirmed_is_exact) = match confirmed_before {
        TransferProgress::Exact(count) => (count, true),
        TransferProgress::AtLeast(count) => (count, false),
    };
    if confirmed_count.checked_add(step).is_some() {
        let accumulated = error.with_accumulated_progress(confirmed_count, requested);
        if confirmed_is_exact {
            accumulated
        } else {
            let total = match accumulated.progress() {
                TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
            };
            TransferError::from_io(
                io::Error::new(accumulated.kind(), accumulated),
                TransferProgress::AtLeast(total),
            )
        }
    } else {
        TransferError::from_io(
            io::Error::new(io::ErrorKind::InvalidData, error),
            TransferProgress::AtLeast(usize::MAX),
        )
    }
}

/// Adds confirmed bytes while retaining whether the accumulated total is exact.
///
/// # Parameters
///
/// - `total`: Progress accumulated before the latest successful read.
/// - `count`: Number of bytes confirmed by that read.
///
/// # Returns
///
/// Combined progress, saturating an overflowing lower bound at `usize::MAX`.
fn add_digest_progress(total: TransferProgress, count: usize) -> TransferProgress {
    match total {
        TransferProgress::Exact(previous) => previous
            .checked_add(count)
            .map_or(TransferProgress::AtLeast(usize::MAX), TransferProgress::Exact),
        TransferProgress::AtLeast(previous) => TransferProgress::AtLeast(previous.saturating_add(count)),
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::accumulate_digest_progress;
    use super::add_digest_progress;
    use crate::TransferError;
    use crate::TransferProgress;

    fn failed_step() -> TransferError {
        TransferError::from_io(io::Error::other("controlled failure"), TransferProgress::Exact(0))
    }

    #[test]
    fn test_digest_progress_accumulation_preserves_exact_maximum() {
        let total = add_digest_progress(TransferProgress::Exact(usize::MAX - 1), 1);
        assert_eq!(TransferProgress::Exact(usize::MAX), total);
        assert_eq!(TransferProgress::Exact(0), failed_step().progress());
        let error = accumulate_digest_progress(failed_step(), total, 1);

        assert_eq!(TransferProgress::Exact(usize::MAX), error.progress());
    }

    #[test]
    fn test_digest_progress_accumulation_preserves_at_least_maximum() {
        let total = add_digest_progress(TransferProgress::Exact(usize::MAX - 1), 2);
        assert_eq!(TransferProgress::AtLeast(usize::MAX), total);
        assert_eq!(TransferProgress::Exact(0), failed_step().progress());
        let error = accumulate_digest_progress(failed_step(), total, 1);

        assert_eq!(TransferProgress::AtLeast(usize::MAX), error.progress());
    }
}

/// Byte input wrapper that computes a digest of successfully returned bytes.
///
/// Available with the `digest` feature.
///
/// Seeking changes only the source position; it does not reset or otherwise
/// modify the accumulated digest. The digest follows transfer order, including
/// repeated reads; it does not reconstruct the original file contents.
/// Confirmed prefixes reported by failed reads are digested; unknown stream
/// positions are latched until the input and digest state are reconciled.
///
/// # Examples
///
/// ```
/// use sha2::Digest;
/// use sha2::Sha256;
///
/// use qubit_io::DigestInput;
/// use qubit_io::Input;
///
/// let mut input = DigestInput::new(std::io::Cursor::new(b"abc"), Sha256::new());
/// let mut bytes = [0; 3];
/// assert_eq!(input.read(&mut bytes).expect("read input"), 3);
/// assert_eq!(&bytes, b"abc");
/// assert_eq!(input.digest(), Sha256::digest(b"abc"));
/// ```
///
/// # Type Parameters
///
/// * `I` - Wrapped byte input type.
/// * `D` - Digest state updated with successfully returned bytes.
#[must_use]
#[derive(Debug)]
pub struct DigestInput<I, D> {
    /// Input whose successful bytes are hashed.
    inner: I,
    /// Digest state updated after successful reads.
    hasher: D,
    /// Original uncertainty that must be reconciled before another read.
    recovery_error: Option<Arc<TransferError>>,
}

impl<I, D> DigestInput<I, D>
where
    D: Digest,
{
    /// Creates a digest input around `inner` and `hasher`.
    ///
    /// # Parameters
    ///
    /// - `inner`: Input that supplies bytes.
    /// - `hasher`: Digest state updated with successfully returned bytes.
    ///
    /// # Returns
    ///
    /// Returns a wrapper preserving the supplied initial digest state.
    #[inline(always)]
    pub const fn new(inner: I, hasher: D) -> Self {
        Self {
            inner,
            hasher,
            recovery_error: None,
        }
    }

    /// Reads from the input's current position through the first `Ok(0)` and
    /// computes a fresh digest of the bytes returned by those reads. The first
    /// zero-item read ends the operation but does not prove permanent EOF.
    ///
    /// Starts at the current input position with a new algorithm state. Uses a
    /// fixed-size buffer for bulk reads, whether or not the input is buffered.
    /// The input remains accessible to the caller after success or failure.
    ///
    /// # Parameters
    ///
    /// - `input`: Byte input to consume from its current position until a read
    ///   returns `Ok(0)`.
    ///
    /// # Returns
    ///
    /// Returns the digest of all bytes read by this call. To digest an entire
    /// original stream, position it at the beginning before calling.
    ///
    /// # Errors
    ///
    /// Retries only a direct I/O [`std::io::ErrorKind::Interrupted`] error with
    /// `TransferProgress::Exact(0)`, and only when its source chain can be
    /// fully checked within the bounded scan without finding a structured
    /// [`TransferError::RecoveryRequired`]. If the scan cannot finish or
    /// contains a recovery refusal, the
    /// original error is returned. Returns any other input error, or
    /// [`std::io::ErrorKind::InvalidData`] if the input reports more bytes than
    /// the buffer can hold. The returned error's progress includes confirmed
    /// bytes from earlier reads and from the failed read:
    /// [`TransferProgress::Exact`] reports an exact prefix, while
    /// [`TransferProgress::AtLeast`] reports only a confirmed lower bound.
    /// Bytes already consumed are not rewound, and no partial digest is
    /// returned on error. The input remains with the caller, who must
    /// reconcile its position using the reported progress before reusing it;
    /// this helper does not create a wrapper recovery latch or return wrapper
    /// parts. A temporary empty read ends this digest call, so callers whose
    /// input may be temporarily short must ensure the requested range is
    /// readable before calling.
    ///
    /// This associated helper requires a sized input type. For a byte-input
    /// trait object, wrap its mutable reference in [`crate::InputRef`] and pass
    /// that wrapper to this method.
    ///
    /// # Examples
    ///
    /// ```
    /// use qubit_io::DigestInput;
    /// use sha2::{Digest, Sha256};
    ///
    /// let mut input = std::io::Cursor::new(b"abc");
    /// let digest = DigestInput::<_, Sha256>::digest_all(&mut input)?;
    /// assert_eq!(digest, Sha256::digest(b"abc"));
    /// # Ok::<(), qubit_io::TransferError>(())
    /// ```
    pub fn digest_all(input: &mut I) -> TransferResult<digest::Output<D>>
    where
        I: ByteInput,
    {
        let mut hasher = D::new();
        let mut buffer = [0; DEFAULT_COPY_BUFFER_SIZE];
        let mut total_read = TransferProgress::Exact(0);
        loop {
            let read = match input.read(&mut buffer) {
                Ok(read) => read,
                Err(error) => {
                    let error = error.with_accumulated_progress(0, buffer.len());
                    let confirmed = match error.progress() {
                        TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
                    };
                    if confirmed != 0 {
                        hasher.update(&buffer[..confirmed]);
                    }
                    if error.is_retryable_interrupted() {
                        continue;
                    }
                    return Err(accumulate_digest_progress(error, total_read, buffer.len()));
                }
            };
            if let Err(error) = validate_read_count(read, buffer.len()) {
                let confirmed = match total_read {
                    TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
                };
                return Err(TransferError::from_io(error, TransferProgress::AtLeast(confirmed)));
            }
            if read == 0 {
                return Ok(hasher.finalize());
            }
            hasher.update(&buffer[..read]);
            total_read = add_digest_progress(total_read, read);
        }
    }

    /// Returns a snapshot of the current digest without changing its state.
    ///
    /// Clones the algorithm state and finalizes the clone. Further transfers
    /// continue accumulating into the original state.
    ///
    /// # Returns
    ///
    /// Returns the algorithm's full, fixed-size digest of bytes tracked so far.
    #[inline]
    #[must_use]
    pub fn digest(&self) -> digest::Output<D>
    where
        D: Clone,
    {
        self.hasher.clone().finalize()
    }

    /// Returns the original error that currently prevents reads, if any.
    #[must_use]
    pub fn recovery_error(&self) -> Option<&TransferError> {
        self.recovery_error.as_deref()
    }

    /// Replaces the digest state after the input stream has been reconciled.
    ///
    /// The replacement must represent every byte that should contribute to
    /// the digest at the reconciled input position.
    ///
    /// # Parameters
    ///
    /// - `hasher`: Replacement digest state for the reconciled input position.
    pub fn recover_with_hasher(&mut self, hasher: D) {
        self.hasher = hasher;
        self.recovery_error = None;
    }

    /// Consumes this wrapper and finalizes the digest without performing I/O.
    ///
    /// Does not read any remaining input. To digest the complete original
    /// input, start at its beginning and read it to EOF before finalizing.
    ///
    /// # Returns
    ///
    /// Returns the wrapped stream and the algorithm's full, fixed-size digest.
    #[inline]
    #[must_use]
    pub fn finalize(self) -> (I, digest::Output<D>) {
        (self.inner, self.hasher.finalize())
    }

    /// Returns a shared reference to the wrapped input.
    ///
    /// # Returns
    ///
    /// Returns the wrapped input without allowing mutation.
    #[inline(always)]
    #[must_use]
    pub const fn inner(&self) -> &I {
        &self.inner
    }

    /// Returns mutable access to the wrapped input.
    ///
    /// Reads made through the returned reference bypass the hasher.
    ///
    /// # Returns
    ///
    /// Returns mutable access to the wrapped input.
    #[inline(always)]
    #[must_use]
    pub fn inner_mut(&mut self) -> &mut I {
        &mut self.inner
    }

    /// Returns a shared reference to the wrapped hasher.
    ///
    /// # Returns
    ///
    /// Returns the wrapped hasher without allowing mutation.
    #[inline(always)]
    #[must_use]
    pub const fn hasher(&self) -> &D {
        &self.hasher
    }

    /// Returns mutable access to the wrapped hasher.
    ///
    /// Direct changes become part of the digest state exposed by this
    /// wrapper.
    ///
    /// # Returns
    ///
    /// Returns mutable access to the wrapped hasher.
    #[inline(always)]
    #[must_use]
    pub fn hasher_mut(&mut self) -> &mut D {
        &mut self.hasher
    }

    /// Consumes this wrapper and returns its input and hasher.
    ///
    /// # Returns
    ///
    /// Returns the wrapped input and hasher.
    #[inline(always)]
    #[must_use]
    pub fn into_parts(self) -> (I, D) {
        (self.inner, self.hasher)
    }

    /// Consumes the wrapper and preserves any unresolved transfer cause.
    ///
    /// # Returns
    ///
    /// The input, digest state and optional uncertainty that must be
    /// reconciled.
    pub fn into_parts_with_recovery(self) -> (I, D, Option<Arc<TransferError>>) {
        (self.inner, self.hasher, self.recovery_error)
    }
}

impl<I, D> Input for DigestInput<I, D>
where
    I: ByteInput,
    D: Digest,
{
    /// Byte item returned by this input.
    type Item = u8;

    /// Returns the wrapped input's buffering declaration.
    ///
    /// # Returns
    ///
    /// Returns whether the wrapped input reports itself as buffered.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        self.inner.is_buffered()
    }

    /// Reads bytes and hashes only the successful prefix.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination byte slice.
    /// - `index`: Starting destination index.
    /// - `count`: Maximum number of bytes to read.
    ///
    /// # Returns
    ///
    /// Returns the number of bytes read and added to the hasher.
    ///
    /// # Errors
    ///
    /// Returns an error from the wrapped input, including
    /// [`std::io::ErrorKind::InvalidData`] when it reports an impossible count.
    /// Any confirmed prefix is added to the hasher. An uncertain prefix also
    /// locks subsequent reads until the input is reconciled.
    ///
    /// An overreported count returns [`std::io::ErrorKind::InvalidData`] with
    /// `AtLeast(0)` progress. The wrapper retains the cause and rejects later
    /// reads until the stream and hasher are reconciled.
    ///
    /// # Safety
    ///
    /// `index..index + count` must be valid in `output`, and adding `index` and
    /// `count` must not overflow.
    #[inline]
    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, count: usize) -> TransferResult<usize> {
        if let Some(cause) = &self.recovery_error {
            return Err(TransferError::recovery_required(Arc::clone(cause)));
        }
        let read = match self
            .inner
            .read(&mut output[index..index + count])
            .map_err(|error| error.with_accumulated_progress(0, count))
        {
            Ok(read) => read,
            Err(error) => {
                let progress = error.progress();
                let confirmed = match progress {
                    TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
                };
                if confirmed != 0 {
                    self.hasher.update(&output[index..index + confirmed]);
                }
                if matches!(progress, TransferProgress::AtLeast(_))
                    || matches!(&error, TransferError::RecoveryRequired { .. })
                {
                    let cause = Arc::new(error);
                    self.recovery_error = Some(Arc::clone(&cause));
                    return Err(TransferError::RecoveryRequired { cause, progress });
                }
                return Err(error);
            }
        };
        if let Err(error) = validate_read_count(read, count) {
            let cause = Arc::new(TransferError::from_io(error, TransferProgress::AtLeast(0)));
            self.recovery_error = Some(Arc::clone(&cause));
            return Err(TransferError::RecoveryRequired {
                cause,
                progress: TransferProgress::AtLeast(0),
            });
        }
        if read != 0 {
            self.hasher.update(&output[index..index + read]);
        }
        Ok(read)
    }
}

impl<I, D> Seekable for DigestInput<I, D>
where
    I: Seekable,
    D: Digest,
{
    /// Unit used by the wrapped input for stream positions.
    type Unit = I::Unit;

    /// Seeks the wrapped input without changing the hasher.
    ///
    /// # Parameters
    ///
    /// - `position`: Target stream position.
    ///
    /// # Returns
    ///
    /// Returns the resulting absolute stream position.
    ///
    /// # Errors
    ///
    /// Returns an error reported by the wrapped input.
    #[inline(always)]
    fn seek_to(&mut self, position: SeekFrom) -> Result<u64, SeekError> {
        self.inner.seek_to(position)
    }
}

#[cfg(test)]
mod progress_tests {
    use std::io;

    use super::accumulate_digest_progress;
    use crate::TransferError;
    use crate::TransferProgress;

    #[test]
    fn test_digest_progress_saturates_at_usize_max() {
        let error = TransferError::from_io(io::Error::from(io::ErrorKind::BrokenPipe), TransferProgress::AtLeast(2));
        let error = accumulate_digest_progress(error, TransferProgress::Exact(usize::MAX - 1), 8);
        assert_eq!(TransferProgress::AtLeast(usize::MAX), error.progress());
    }
}
