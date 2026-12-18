// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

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

/// Output wrapper that counts successfully accepted items. An unknown stream
/// position, including an overreported count, is latched; recover the output
/// externally and rebuild the wrapper before writing again.
///
/// The counter saturates at [`u64::MAX`].
///
/// # Type Parameters
///
/// * `O` - Wrapped output type.
///
/// # Examples
///
/// ```
/// use qubit_io::CountingOutput;
/// use qubit_io::Output;
///
/// let mut output = CountingOutput::new(Vec::new());
/// assert_eq!(output.write(b"abc").unwrap(), 3);
/// assert_eq!(output.bytes_written(), 3);
/// ```
#[must_use]
#[derive(Debug)]
pub struct CountingOutput<O> {
    /// Output whose successful transfers are counted.
    inner: O,
    /// Saturating count of accepted items.
    items_written: u64,
    /// Failure retained while the underlying stream position is unknown.
    recovery_error: Option<Arc<TransferError>>,
}

impl<O> CountingOutput<O> {
    /// Creates a counting output around `inner` with a zero item count.
    ///
    /// # Parameters
    ///
    /// - `inner`: Output whose successful transfers are counted.
    ///
    /// # Returns
    ///
    /// Returns a wrapper with its item count initialized to zero.
    #[inline(always)]
    pub const fn new(inner: O) -> Self {
        Self {
            inner,
            items_written: 0,
            recovery_error: None,
        }
    }

    /// Returns the saturating number of items successfully accepted through
    /// this wrapper.
    ///
    /// # Returns
    ///
    /// Returns the saturating count of successful item transfers.
    #[inline(always)]
    #[must_use]
    pub const fn items_written(&self) -> u64 {
        self.items_written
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
    /// Writes through the returned reference do not affect this wrapper's
    /// counter.
    ///
    /// # Returns
    ///
    /// Returns mutable access to the wrapped output.
    #[inline(always)]
    #[must_use]
    pub fn inner_mut(&mut self) -> &mut O {
        &mut self.inner
    }

    /// Consumes this wrapper and returns the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns the wrapped output.
    #[inline(always)]
    #[must_use]
    pub fn into_inner(self) -> O {
        self.inner
    }
}

impl<O> CountingOutput<O>
where
    O: ByteOutput,
{
    /// Returns the successfully accepted byte count.
    ///
    /// # Returns
    ///
    /// Returns the saturating number of successfully accepted bytes.
    #[inline(always)]
    #[must_use]
    pub const fn bytes_written(&self) -> u64 {
        self.items_written
    }
}

impl<O> Output for CountingOutput<O>
where
    O: Output,
{
    /// Item type accepted by the wrapped output.
    type Item = O::Item;

    /// Returns the wrapped output's buffering declaration.
    ///
    /// # Returns
    ///
    /// Returns whether the wrapped output reports itself as buffered.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        self.inner.is_buffered()
    }

    /// Writes items and counts only a successful, validated result.
    ///
    /// # Parameters
    ///
    /// - `input`: Source item slice.
    /// - `index`: Starting source index.
    /// - `count`: Maximum number of items to write.
    ///
    /// # Returns
    ///
    /// Returns the number of items written and added to the counter.
    ///
    /// # Errors
    ///
    /// Returns an error from the wrapped output, including
    /// [`std::io::ErrorKind::InvalidData`] when it reports an impossible count.
    ///
    /// An invalid count returns [`std::io::ErrorKind::InvalidData`] with an
    /// unknown progress lower bound and latches the wrapper. Later writes
    /// return `RecoveryRequired` without calling the wrapped output; use
    /// [`into_inner`](Self::into_inner) to reconcile it externally.
    ///
    /// # Safety
    ///
    /// `index..index + count` must be a valid range in `input`.
    #[inline]
    unsafe fn write_unchecked(&mut self, input: &[Self::Item], index: usize, count: usize) -> TransferResult<usize> {
        if let Some(cause) = &self.recovery_error {
            return Err(TransferError::recovery_required(Arc::clone(cause)));
        }
        let source = &input[index..index + count];
        let written = match self
            .inner
            .write(source)
            .map_err(|error| error.with_accumulated_progress(0, source.len()))
        {
            Ok(written) => written,
            Err(error) => {
                let confirmed = match error.progress() {
                    TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
                };
                self.items_written = self
                    .items_written
                    .saturating_add(u64::try_from(confirmed).unwrap_or(u64::MAX));
                if matches!(error.progress(), TransferProgress::AtLeast(_))
                    || matches!(&error, TransferError::RecoveryRequired { .. })
                {
                    let progress = error.progress();
                    let cause = Arc::new(error);
                    self.recovery_error = Some(Arc::clone(&cause));
                    return Err(TransferError::RecoveryRequired { cause, progress });
                }
                return Err(error);
            }
        };
        if let Err(error) = validate_write_count(written, source.len()) {
            let cause = Arc::new(TransferError::from_io(error, TransferProgress::AtLeast(0)));
            self.recovery_error = Some(Arc::clone(&cause));
            return Err(TransferError::RecoveryRequired {
                cause,
                progress: TransferProgress::AtLeast(0),
            });
        }
        let written_u64 = u64::try_from(written).unwrap_or(u64::MAX);
        self.items_written = self.items_written.saturating_add(written_u64);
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

impl<O> Seekable for CountingOutput<O>
where
    O: Seekable,
{
    /// Unit used by the wrapped output for stream positions.
    type Unit = O::Unit;

    /// Seeks the wrapped output without changing the item count.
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
