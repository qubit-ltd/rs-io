// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::hash::Hasher;
use std::io::SeekFrom;
use std::sync::Arc;

use crate::ByteInput;
use crate::Input;
use crate::SeekError;
use crate::Seekable;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::traits::validate_read_count;

/// Byte input wrapper that hashes successfully returned bytes.
///
/// Seeking changes only the source position; it does not reset or otherwise
/// modify the accumulated checksum.
///
/// Each successful non-empty read prefix is passed to [`Hasher::write`] as a
/// separate chunk. Chunk boundaries are preserved, and whether different
/// chunkings produce the same checksum depends on the supplied hasher. Empty
/// reads do not update the hasher. Use a digest API when a content fingerprint
/// independent of read boundaries is required. Confirmed prefixes reported by
/// failed reads are hashed; unknown stream positions are latched until the
/// input and hasher are reconciled.
///
/// # Examples
///
/// ```
/// use std::collections::hash_map::DefaultHasher;
///
/// use qubit_io::ChecksumInput;
/// use qubit_io::Input;
///
/// let mut input = ChecksumInput::new(std::io::Cursor::new(b"abc"), DefaultHasher::new());
/// let mut bytes = [0; 3];
/// assert_eq!(input.read(&mut bytes).expect("read input"), 3);
/// assert_eq!(&bytes, b"abc");
/// assert_ne!(input.checksum(), 0);
/// ```
///
/// # Type Parameters
///
/// * `I` - Wrapped byte input type.
/// * `H` - Hasher updated with successfully returned bytes.
#[must_use]
#[derive(Debug)]
pub struct ChecksumInput<I, H> {
    /// Input whose successful bytes are hashed.
    inner: I,
    /// Hasher updated after successful reads.
    hasher: H,
    /// Original uncertainty that must be reconciled before another read.
    recovery_error: Option<Arc<TransferError>>,
}

impl<I, H> ChecksumInput<I, H>
where
    H: Hasher,
{
    /// Creates a checksum input around `inner` and `hasher`.
    ///
    /// # Parameters
    ///
    /// - `inner`: Input that supplies bytes.
    /// - `hasher`: Hasher updated with successfully returned bytes.
    ///
    /// # Returns
    ///
    /// Returns a wrapper with the supplied input and hasher.
    #[inline(always)]
    pub const fn new(inner: I, hasher: H) -> Self {
        Self {
            inner,
            hasher,
            recovery_error: None,
        }
    }

    /// Returns the current checksum value.
    ///
    /// # Returns
    ///
    /// Returns the value reported by the wrapped hasher.
    #[inline(always)]
    #[must_use]
    pub fn checksum(&self) -> u64 {
        self.hasher.finish()
    }

    /// Returns the original error that currently prevents reads, if any.
    #[must_use]
    pub fn recovery_error(&self) -> Option<&TransferError> {
        self.recovery_error.as_deref()
    }

    /// Replaces the hasher after the input stream has been reconciled.
    ///
    /// The replacement must represent every byte that should contribute to
    /// the checksum at the reconciled input position.
    ///
    /// # Parameters
    ///
    /// - `hasher`: Replacement checksum state for the reconciled input
    ///   position.
    pub fn recover_with_hasher(&mut self, hasher: H) {
        self.hasher = hasher;
        self.recovery_error = None;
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
    pub const fn hasher(&self) -> &H {
        &self.hasher
    }

    /// Returns mutable access to the wrapped hasher.
    ///
    /// Direct changes become part of the checksum state exposed by this
    /// wrapper.
    ///
    /// # Returns
    ///
    /// Returns mutable access to the wrapped hasher.
    #[inline(always)]
    #[must_use]
    pub fn hasher_mut(&mut self) -> &mut H {
        &mut self.hasher
    }

    /// Consumes this wrapper and returns its input and hasher.
    ///
    /// # Returns
    ///
    /// Returns the wrapped input and hasher.
    #[inline(always)]
    #[must_use]
    pub fn into_parts(self) -> (I, H) {
        (self.inner, self.hasher)
    }

    /// Consumes the wrapper and preserves any unresolved transfer cause.
    ///
    /// # Returns
    ///
    /// The input, hasher and optional uncertainty that must be reconciled.
    pub fn into_parts_with_recovery(self) -> (I, H, Option<Arc<TransferError>>) {
        (self.inner, self.hasher, self.recovery_error)
    }
}

impl<I, H> Input for ChecksumInput<I, H>
where
    I: ByteInput,
    H: Hasher,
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
    /// `index..index + count` must be valid in `output`.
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
                    self.hasher.write(&output[index..index + confirmed]);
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
            self.hasher.write(&output[index..index + read]);
        }
        Ok(read)
    }
}

impl<I, H> Seekable for ChecksumInput<I, H>
where
    I: Seekable,
    H: Hasher,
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
