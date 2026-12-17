// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io;
use std::io::SeekFrom;

use crate::Input;
use crate::Output;
use crate::SeekError;
use crate::Seekable;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::traits::validate_read_count;
use crate::wrappers::internal::tee_failure::TeeFailure;
use crate::wrappers::internal::tee_failure::mirror_write;

/// Tee input whose branch position follows every source seek.
///
/// A branch write failure is returned immediately with both route progress
/// values and latched until a successful absolute seek reconciles both routes.
///
/// # Examples
///
/// ```
/// use std::io::Cursor;
/// use std::io::SeekFrom;
///
/// use qubit_io::Input;
/// use qubit_io::Seekable;
/// use qubit_io::SyncSeekTeeInput;
///
/// let mut input = SyncSeekTeeInput::new(Cursor::new(b"abc"), Cursor::new(Vec::new()));
/// let mut bytes = [0; 2];
/// assert_eq!(2, input.read(&mut bytes)?);
/// assert_eq!(&bytes, b"ab");
/// assert_eq!(1, input.seek_to(SeekFrom::Start(1))?);
/// assert_eq!(1, input.inner().position());
/// assert_eq!(1, input.branch().position());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// Construction does not align the branch with the source. Seek and mirror
/// operations are ordered but not transactional; a branch error can leave the
/// source advanced while the branch is behind.
///
/// # Type Parameters
///
/// * `I` - Source input type.
/// * `B` - Seekable branch output receiving mirrored items.
#[must_use]
#[derive(Debug)]
pub struct SyncSeekTeeInput<I, B> {
    /// Source input.
    inner: I,
    /// Branch output receiving mirrored items.
    branch: B,
    /// First unresolved mirror or seek failure retained for later reports.
    failure: TeeFailure,
}

impl<I, B> SyncSeekTeeInput<I, B> {
    /// Creates a synchronized-seek tee input.
    ///
    /// # Parameters
    ///
    /// - `inner`: Source input.
    /// - `branch`: Seekable output that receives mirrored items.
    ///
    /// # Returns
    ///
    /// Returns a wrapper that keeps the branch position synchronized on seeks.
    #[inline(always)]
    pub const fn new(inner: I, branch: B) -> Self {
        Self {
            inner,
            branch,
            failure: TeeFailure::new(),
        }
    }

    /// Returns a shared reference to the source input.
    ///
    /// # Returns
    ///
    /// Returns the source input without allowing mutation.
    #[inline(always)]
    #[must_use]
    pub const fn inner(&self) -> &I {
        &self.inner
    }

    /// Returns mutable access to the source input.
    ///
    /// Direct reads and seeks bypass branch synchronization.
    ///
    /// # Returns
    ///
    /// Returns mutable access to the source input.
    #[inline(always)]
    #[must_use]
    pub fn inner_mut(&mut self) -> &mut I {
        &mut self.inner
    }

    /// Returns a shared reference to the branch output.
    ///
    /// # Returns
    ///
    /// Returns the branch output without allowing mutation.
    #[inline(always)]
    #[must_use]
    pub const fn branch(&self) -> &B {
        &self.branch
    }

    /// Returns mutable access to the branch output.
    ///
    /// Direct operations can make the branch diverge from the source.
    ///
    /// # Returns
    ///
    /// Returns mutable access to the branch output.
    #[inline(always)]
    #[must_use]
    pub fn branch_mut(&mut self) -> &mut B {
        &mut self.branch
    }

    /// Consumes this wrapper and returns its source and branch.
    ///
    /// # Returns
    ///
    /// Returns the source input, branch output, and unresolved structured
    /// transfer error.
    #[inline(always)]
    #[must_use = "inspect the returned branch error before discarding the parts"]
    pub fn into_parts(self) -> (I, B, Option<TransferError>) {
        (self.inner, self.branch, self.failure.into_error())
    }
}

impl<I, B> Input for SyncSeekTeeInput<I, B>
where
    I: Input,
    B: Output<Item = I::Item>,
{
    /// Item type returned by the source input.
    type Item = I::Item;

    /// Returns the source input's buffering declaration.
    ///
    /// # Returns
    ///
    /// Returns whether the source input reports itself as buffered.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        self.inner.is_buffered()
    }

    /// Reads from the source and mirrors the successful item prefix.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination item slice.
    /// - `index`: Starting destination index.
    /// - `count`: Maximum number of items to read.
    ///
    /// # Returns
    ///
    /// Returns the number of items read from the primary source.
    ///
    /// # Errors
    ///
    /// Returns a structured mirror error immediately if the branch cannot
    /// accept the source's confirmed prefix. The error reports both route
    /// progress values. The first failure is latched; later reads and seeks
    /// are rejected until a successful absolute seek reconciles both routes.
    ///
    /// An invalid count returns [`io::ErrorKind::InvalidData`] before the
    /// branch is written.
    ///
    /// # Safety
    ///
    /// `index..index + count` must be valid in `output`.
    #[inline]
    unsafe fn read_unchecked(
        &mut self,
        output: &mut [Self::Item],
        index: usize,
        count: usize,
    ) -> TransferResult<usize> {
        if count == 0 {
            return Ok(0);
        }
        self.failure.check()?;
        let (read, primary_error) = match self.inner.read(&mut output[index..index + count]) {
            Ok(read) => (read, None),
            Err(error) => {
                let confirmed = match error.progress() {
                    TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
                };
                (confirmed, Some(error))
            }
        };
        if let Err(error) = validate_read_count(read, count) {
            let error = TransferError::from_io(error, TransferProgress::AtLeast(0));
            return Err(self.failure.mirror(
                Some(error),
                None,
                TransferProgress::AtLeast(0),
                TransferProgress::Exact(0),
            ));
        }
        let branch_error = if read == 0 {
            None
        } else {
            mirror_write(&mut self.branch, &output[index..index + read]).err()
        };
        if let Some(branch_error) = branch_error {
            let primary_progress = primary_error
                .as_ref()
                .map_or(TransferProgress::Exact(read), TransferError::progress);
            let mirrored = branch_error.progress();
            return Err(self
                .failure
                .mirror(primary_error, Some(branch_error), primary_progress, mirrored));
        }
        if let Some(error) = primary_error {
            if matches!(error.progress(), TransferProgress::AtLeast(_)) {
                let progress = error.progress();
                return Err(self
                    .failure
                    .mirror(Some(error), None, progress, TransferProgress::Exact(read)));
            }
            return Err(error);
        }
        Ok(read)
    }
}

impl<I, B> Seekable for SyncSeekTeeInput<I, B>
where
    I: Seekable,
    B: Seekable<Unit = I::Unit>,
{
    /// Unit used by both stream positions.
    type Unit = I::Unit;

    /// Seeks the source and then aligns the branch output.
    ///
    /// # Parameters
    ///
    /// - `position`: Target source position.
    ///
    /// # Returns
    ///
    /// Returns the resulting absolute position after both streams are aligned.
    ///
    /// # Errors
    ///
    /// Returns an earlier latched branch transfer error without seeking either
    /// stream. Such an error means the streams may already be out of sync.
    ///
    /// Returns a source seek error without seeking the branch. If the branch
    /// seek fails, the source remains at its new position.
    ///
    /// Any seek that cannot establish alignment is latched. Only a successful
    /// absolute seek of both routes reconciles the state; repositioning does
    /// not repair bytes already mirrored at an incorrect offset.
    #[inline]
    fn seek_to(&mut self, position: SeekFrom) -> Result<u64, SeekError> {
        let recovering = self.failure.is_latched();
        if recovering && !matches!(position, SeekFrom::Start(_)) {
            return Err(SeekError::drain(
                self.failure.recovery_error().expect("latched error"),
                None,
                None,
            ));
        }
        let position = match self.inner.seek_to(position) {
            Ok(position) => position,
            Err(error) => {
                let seek_error = SeekError::primary(
                    io::Error::new(error.kind(), error),
                    self.inner.seek_to(SeekFrom::Current(0)).ok(),
                    self.branch.seek_to(SeekFrom::Current(0)).ok(),
                );
                return Err(self.failure.record_seek(seek_error));
            }
        };
        let branch_position = match self.branch.seek_to(SeekFrom::Start(position)) {
            Ok(actual) if actual == position => actual,
            Ok(actual) => {
                let error = io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("branch seek requested position {position}, reached {actual}"),
                );
                let seek_error = SeekError::branch(error, Some(position), Some(actual));
                return Err(self.failure.record_seek(seek_error));
            }
            Err(error) => {
                let branch_position = self.branch.seek_to(SeekFrom::Current(0)).ok();
                let seek_error =
                    SeekError::branch(io::Error::new(error.kind(), error), Some(position), branch_position);
                return Err(self.failure.record_seek(seek_error));
            }
        };
        debug_assert_eq!(position, branch_position);
        if recovering {
            self.failure.clear();
        }
        Ok(position)
    }
}
