// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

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

/// Input wrapper that counts successfully returned items.
///
/// Failed reads add their confirmed prefix to the counter, including when the
/// error reports only an [`AtLeast`](crate::TransferProgress::AtLeast) lower
/// bound. An unknown stream position, including an overreported count, is
/// latched and further reads fail until recovery. Use
/// [`into_inner`](Self::into_inner) to take the input, reconcile its position
/// using the error's progress, then rebuild the wrapper before reading again;
/// retain this wrapper's count separately if it is needed after rebuilding.
/// The counter saturates at [`u64::MAX`].
///
/// # Type Parameters
///
/// * `I` - Wrapped input type.
///
/// # Examples
///
/// ```
/// use qubit_io::CountingInput;
/// use qubit_io::Input;
///
/// let input = std::io::Cursor::new(&b"abc"[..]);
/// let mut counting_input = CountingInput::new(input);
/// let mut buffer = [0; 3];
///
/// assert_eq!(counting_input.read(&mut buffer).unwrap(), 3);
/// assert_eq!(buffer, *b"abc");
/// assert_eq!(counting_input.bytes_read(), 3);
/// ```
#[must_use]
#[derive(Debug)]
pub struct CountingInput<I> {
    /// Input whose successful transfers are counted.
    inner: I,
    /// Saturating count of returned items.
    items_read: u64,
    /// Failure retained while the underlying stream position is unknown.
    recovery_error: Option<Arc<TransferError>>,
}

impl<I> CountingInput<I> {
    /// Creates a counting input around `inner` with a zero item count.
    ///
    /// # Parameters
    ///
    /// - `inner`: Input whose successful transfers are counted.
    ///
    /// # Returns
    ///
    /// Returns a wrapper with its item count initialized to zero.
    #[inline(always)]
    pub const fn new(inner: I) -> Self {
        Self {
            inner,
            items_read: 0,
            recovery_error: None,
        }
    }

    /// Returns the saturating number of items successfully returned through
    /// this wrapper.
    ///
    /// # Returns
    ///
    /// Returns the saturating count of successful item transfers.
    #[inline(always)]
    #[must_use]
    pub const fn items_read(&self) -> u64 {
        self.items_read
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
    /// Reads through the returned reference do not affect this wrapper's
    /// counter.
    ///
    /// # Returns
    ///
    /// Returns mutable access to the wrapped input.
    #[inline(always)]
    #[must_use]
    pub fn inner_mut(&mut self) -> &mut I {
        &mut self.inner
    }

    /// Consumes this wrapper and returns the wrapped input.
    ///
    /// # Returns
    ///
    /// Returns the wrapped input.
    #[inline(always)]
    #[must_use]
    pub fn into_inner(self) -> I {
        self.inner
    }
}

impl<I> CountingInput<I>
where
    I: ByteInput,
{
    /// Returns the successfully returned byte count.
    ///
    /// # Returns
    ///
    /// Returns the saturating number of successfully returned bytes.
    #[inline(always)]
    #[must_use]
    pub const fn bytes_read(&self) -> u64 {
        self.items_read
    }
}

impl<I> Input for CountingInput<I>
where
    I: Input,
{
    /// Item type returned by the wrapped input.
    type Item = I::Item;

    /// Returns the wrapped input's buffering declaration.
    ///
    /// # Returns
    ///
    /// Returns whether the wrapped input reports itself as buffered.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        self.inner.is_buffered()
    }

    /// Reads items and counts only a successful, validated result.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination item slice.
    /// - `index`: Starting destination index.
    /// - `count`: Maximum number of items to read.
    ///
    /// # Returns
    ///
    /// Returns the number of items read and added to the counter.
    ///
    /// # Errors
    ///
    /// Returns an error from the wrapped input, including
    /// [`std::io::ErrorKind::InvalidData`] when it reports an impossible count.
    ///
    /// An invalid count returns [`std::io::ErrorKind::InvalidData`] with an
    /// unknown progress lower bound and latches the wrapper. Later reads return
    /// `RecoveryRequired` without calling the wrapped input; use
    /// [`into_inner`](Self::into_inner) to reconcile it externally.
    ///
    /// # Safety
    ///
    /// `index..index + count` must be a valid range in `output`.
    #[inline]
    unsafe fn read_unchecked(
        &mut self,
        output: &mut [Self::Item],
        index: usize,
        count: usize,
    ) -> TransferResult<usize> {
        if let Some(cause) = &self.recovery_error {
            return Err(TransferError::recovery_required(Arc::clone(cause)));
        }
        let destination = &mut output[index..index + count];
        let read = match self
            .inner
            .read(destination)
            .map_err(|error| error.with_accumulated_progress(0, destination.len()))
        {
            Ok(read) => read,
            Err(error) => {
                let confirmed = match error.progress() {
                    TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
                };
                self.items_read = self
                    .items_read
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
        if let Err(error) = validate_read_count(read, destination.len()) {
            let cause = Arc::new(TransferError::from_io(error, TransferProgress::AtLeast(0)));
            self.recovery_error = Some(Arc::clone(&cause));
            return Err(TransferError::RecoveryRequired {
                cause,
                progress: TransferProgress::AtLeast(0),
            });
        }
        let read_u64 = u64::try_from(read).unwrap_or(u64::MAX);
        self.items_read = self.items_read.saturating_add(read_u64);
        Ok(read)
    }
}

impl<I> Seekable for CountingInput<I>
where
    I: Seekable,
{
    /// Unit used by the wrapped input for stream positions.
    type Unit = I::Unit;

    /// Seeks the wrapped input without changing the item count.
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
