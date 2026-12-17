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

use crate::ByteOutput;
use crate::Output;
use crate::SeekError;
use crate::Seekable;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::traits::validate_write_count;

/// Byte output wrapper that hashes successfully accepted bytes.
///
/// Seeking changes only the output position; it does not reset or otherwise
/// modify the accumulated checksum.
///
/// Each successful non-empty written prefix is passed to [`Hasher::write`] as
/// a separate chunk. Chunk boundaries are preserved, and whether different
/// chunkings produce the same checksum depends on the supplied hasher. Empty
/// writes do not update the hasher. Use a digest API when a content fingerprint
/// independent of write boundaries is required. Confirmed prefixes reported by
/// failed writes are hashed; unknown stream positions are latched until the
/// output and hasher are reconciled.
///
/// # Type Parameters
///
/// * `O` - Wrapped byte output type.
/// * `H` - Hasher updated with successfully accepted bytes.
///
/// # Examples
///
/// ```
/// use std::collections::hash_map::DefaultHasher;
/// use std::hash::Hasher;
///
/// use qubit_io::{ChecksumOutput, Output};
///
/// let mut output = ChecksumOutput::new(Vec::<u8>::new(), DefaultHasher::new());
/// output.write_fully(b"abc").unwrap();
/// output.flush().unwrap();
/// let mut expected = DefaultHasher::new();
/// expected.write(b"abc");
/// assert_eq!(output.checksum(), expected.finish());
/// assert_eq!(output.inner(), b"abc");
/// ```
#[must_use]
#[derive(Debug)]
pub struct ChecksumOutput<O, H> {
    /// Output whose successful bytes are hashed.
    inner: O,
    /// Hasher updated after successful writes.
    hasher: H,
    /// Original uncertainty that must be reconciled before another write.
    recovery_error: Option<Arc<TransferError>>,
}

impl<O, H> ChecksumOutput<O, H>
where
    H: Hasher,
{
    /// Creates a checksum output around `inner` and `hasher`.
    ///
    /// # Parameters
    ///
    /// - `inner`: Output that accepts bytes.
    /// - `hasher`: Hasher updated with successfully accepted bytes.
    ///
    /// # Returns
    ///
    /// Returns a wrapper with the supplied output and hasher.
    #[inline(always)]
    pub const fn new(inner: O, hasher: H) -> Self {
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

    /// Returns the original error that currently prevents writes, if any.
    #[must_use]
    pub fn recovery_error(&self) -> Option<&TransferError> {
        self.recovery_error.as_deref()
    }

    /// Replaces the hasher after the output stream has been reconciled.
    ///
    /// The replacement must represent every byte that should contribute to
    /// the checksum at the reconciled output position.
    ///
    /// # Parameters
    ///
    /// - `hasher`: Replacement checksum state for the reconciled output
    ///   position.
    pub fn recover_with_hasher(&mut self, hasher: H) {
        self.hasher = hasher;
        self.recovery_error = None;
    }

    /// Returns a shared reference to the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns the wrapped output without allowing mutation.
    #[inline(always)]
    #[must_use]
    pub const fn inner(&self) -> &O {
        &self.inner
    }

    /// Returns mutable access to the wrapped output.
    ///
    /// Writes made through the returned reference bypass the hasher.
    ///
    /// # Returns
    ///
    /// Returns mutable access to the wrapped output.
    #[inline(always)]
    #[must_use]
    pub fn inner_mut(&mut self) -> &mut O {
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

    /// Consumes this wrapper without flushing the wrapped output.
    ///
    /// This method performs no I/O. Any buffering owned by the returned output
    /// remains pending and unchanged.
    ///
    /// # Returns
    ///
    /// Returns the wrapped output and its hasher state.
    #[inline(always)]
    #[must_use]
    pub fn into_parts(self) -> (O, H) {
        (self.inner, self.hasher)
    }

    /// Consumes the wrapper and preserves any unresolved transfer cause.
    ///
    /// # Returns
    ///
    /// The output, hasher and optional uncertainty that must be reconciled.
    pub fn into_parts_with_recovery(self) -> (O, H, Option<Arc<TransferError>>) {
        (self.inner, self.hasher, self.recovery_error)
    }
}

impl<O, H> Output for ChecksumOutput<O, H>
where
    O: ByteOutput,
    H: Hasher,
{
    /// Byte item accepted by this output.
    type Item = u8;

    /// Returns the wrapped output's buffering declaration.
    ///
    /// # Returns
    ///
    /// Returns whether the wrapped output reports itself as buffered.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        self.inner.is_buffered()
    }

    /// Writes bytes and hashes only the successful prefix.
    ///
    /// # Parameters
    ///
    /// - `input`: Source byte slice.
    /// - `index`: Starting source index.
    /// - `count`: Maximum number of bytes to write.
    ///
    /// # Returns
    ///
    /// Returns the number of bytes written and added to the hasher.
    ///
    /// # Errors
    ///
    /// Returns an error from the wrapped output, including
    /// [`std::io::ErrorKind::InvalidData`] when it reports an impossible count.
    /// Any confirmed prefix is added to the hasher. An uncertain prefix also
    /// locks subsequent writes until the output is reconciled.
    ///
    /// An overreported count returns [`std::io::ErrorKind::InvalidData`] with
    /// `AtLeast(0)` progress. The wrapper retains the cause and rejects later
    /// writes until the stream and hasher are reconciled.
    ///
    /// # Safety
    ///
    /// `index..index + count` must be valid in `input`.
    #[inline]
    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        if let Some(cause) = &self.recovery_error {
            return Err(TransferError::recovery_required(Arc::clone(cause)));
        }
        let written = match self
            .inner
            .write(&input[index..index + count])
            .map_err(|error| error.with_accumulated_progress(0, count))
        {
            Ok(written) => written,
            Err(error) => {
                let progress = error.progress();
                let confirmed = match progress {
                    TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
                };
                if confirmed != 0 {
                    self.hasher.write(&input[index..index + confirmed]);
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
        if let Err(error) = validate_write_count(written, count) {
            let cause = Arc::new(TransferError::from_io(error, TransferProgress::AtLeast(0)));
            self.recovery_error = Some(Arc::clone(&cause));
            return Err(TransferError::RecoveryRequired {
                cause,
                progress: TransferProgress::AtLeast(0),
            });
        }
        if written != 0 {
            self.hasher.write(&input[index..index + written]);
        }
        Ok(written)
    }

    /// Flushes the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after the wrapped output is flushed.
    ///
    /// # Errors
    ///
    /// Returns an error reported by the wrapped output.
    #[inline(always)]
    fn flush(&mut self) -> TransferResult<()> {
        self.inner.flush()
    }
}

impl<O, H> Seekable for ChecksumOutput<O, H>
where
    O: Seekable,
    H: Hasher,
{
    /// Unit used by the wrapped output for stream positions.
    type Unit = O::Unit;

    /// Seeks the wrapped output without changing the hasher.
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
    /// Returns an error reported by the wrapped output.
    #[inline(always)]
    fn seek_to(&mut self, position: SeekFrom) -> Result<u64, SeekError> {
        self.inner.seek_to(position)
    }
}
