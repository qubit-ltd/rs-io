// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io;
use std::io::SeekFrom;

use crate::Output;
use crate::SeekError;
use crate::Seekable;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::traits::validate_write_count;
use crate::wrappers::internal::tee_failure::TeeFailure;
use crate::wrappers::internal::tee_failure::mirror_write;

/// Output wrapper that mirrors successfully accepted items to a branch output.
///
/// Operations are ordered and not transactional. A branch write failure is
/// returned immediately with both route progress values and latches the tee
/// until an explicit successful absolute seek reconciles both outputs.
///
/// # Type Parameters
///
/// * `P` - Primary output type.
/// * `B` - Branch output type receiving mirrored items.
///
/// # Examples
///
/// ```
/// use qubit_io::Output;
/// use qubit_io::TeeOutput;
///
/// let primary = std::io::Cursor::new(Vec::new());
/// let branch = std::io::Cursor::new(Vec::new());
/// let mut output = TeeOutput::new(primary, branch);
///
/// assert_eq!(output.write(b"abc").unwrap(), 3);
/// assert_eq!(output.branch().get_ref(), b"abc");
/// ```
#[must_use]
#[derive(Debug)]
pub struct TeeOutput<P, B> {
    /// Primary output.
    inner: P,
    /// Branch output receiving mirrored items.
    branch: B,
    /// First unresolved mirror or seek failure retained for later reporting.
    failure: TeeFailure,
}

impl<P, B> TeeOutput<P, B> {
    /// Creates a tee output around `inner` and `branch`.
    ///
    /// # Parameters
    ///
    /// - `inner`: Primary output.
    /// - `branch`: Output that receives mirrored items.
    ///
    /// # Returns
    ///
    /// Returns a wrapper that mirrors successfully accepted items.
    #[inline(always)]
    pub const fn new(inner: P, branch: B) -> Self {
        Self {
            inner,
            branch,
            failure: TeeFailure::new(),
        }
    }

    /// Returns a shared reference to the primary output.
    ///
    /// # Returns
    ///
    /// Returns the primary output without allowing mutation.
    #[inline(always)]
    #[must_use = "the primary output should be inspected or used"]
    pub const fn inner(&self) -> &P {
        &self.inner
    }

    /// Returns a shared reference to the branch output.
    ///
    /// # Returns
    ///
    /// Returns the branch output without allowing mutation.
    #[inline(always)]
    #[must_use = "the branch output should be inspected or used"]
    pub const fn branch(&self) -> &B {
        &self.branch
    }

    /// Returns mutable access to the primary output.
    ///
    /// Direct writes, flushes, and seeks bypass the branch.
    ///
    /// # Returns
    ///
    /// Returns mutable access to the primary output.
    #[inline(always)]
    #[must_use = "the primary output should be used or updated"]
    pub fn inner_mut(&mut self) -> &mut P {
        &mut self.inner
    }

    /// Returns mutable access to the branch output.
    ///
    /// Direct operations can make the branch diverge from the primary output.
    ///
    /// # Returns
    ///
    /// Returns mutable access to the branch output.
    #[inline(always)]
    #[must_use = "the branch output should be used or updated"]
    pub fn branch_mut(&mut self) -> &mut B {
        &mut self.branch
    }

    /// Consumes this wrapper without flushing either output.
    ///
    /// This method performs no I/O. Any buffering owned by the returned primary
    /// or branch output remains pending and unchanged.
    ///
    /// # Returns
    ///
    /// Returns the primary output, branch output, and unresolved structured
    /// transfer error.
    #[inline(always)]
    #[must_use = "the outputs and first branch error should be handled"]
    pub fn into_parts(self) -> (P, B, Option<TransferError>) {
        (self.inner, self.branch, self.failure.into_error())
    }
}

impl<P, B> Output for TeeOutput<P, B>
where
    P: Output,
    B: Output<Item = P::Item>,
{
    /// Item type accepted by the primary output.
    type Item = P::Item;

    /// Returns true only when both output paths are buffered.
    ///
    /// # Returns
    ///
    /// Returns `true` only when both outputs report themselves as buffered.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        self.inner.is_buffered() && self.branch.is_buffered()
    }

    /// Writes to the primary output and mirrors its successful item prefix.
    ///
    /// # Parameters
    ///
    /// - `input`: Source item slice.
    /// - `index`: Starting source index.
    /// - `count`: Maximum number of items to write.
    ///
    /// # Returns
    ///
    /// Returns the number of items accepted by the primary output.
    ///
    /// # Errors
    ///
    /// Returns a structured mirror error immediately if the branch cannot
    /// accept the primary's confirmed prefix. The error reports progress for
    /// both routes. That first failure is latched and later non-empty writes
    /// and flushes are rejected until a successful absolute seek reconciles
    /// both routes.
    ///
    /// An invalid count returns [`io::ErrorKind::InvalidData`] before the
    /// branch is written.
    ///
    /// # Safety
    ///
    /// `index..index + count` must be valid in `input`.
    #[inline]
    unsafe fn write_unchecked(&mut self, input: &[Self::Item], index: usize, count: usize) -> TransferResult<usize> {
        if count == 0 {
            return Ok(0);
        }
        self.failure.check()?;
        let (written, primary_error) = match self.inner.write(&input[index..index + count]) {
            Ok(written) => (written, None),
            Err(error) => {
                let confirmed = match error.progress() {
                    TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
                };
                (confirmed, Some(error))
            }
        };
        if let Err(error) = validate_write_count(written, count) {
            let error = TransferError::from_io(error, TransferProgress::AtLeast(0));
            let failure = self.failure.mirror(
                Some(error),
                None,
                TransferProgress::AtLeast(0),
                TransferProgress::Exact(0),
            );
            return Err(failure);
        }
        let branch_error = if written == 0 {
            None
        } else {
            mirror_write(&mut self.branch, &input[index..index + written]).err()
        };
        if let Some(branch_error) = branch_error {
            let primary_progress = primary_error
                .as_ref()
                .map_or(TransferProgress::Exact(written), TransferError::progress);
            let mirrored = branch_error.progress();
            return Err(self
                .failure
                .mirror(primary_error, Some(branch_error), primary_progress, mirrored));
        }
        if let Some(error) = primary_error {
            // An inexact primary count leaves alignment uncertain even if the
            // confirmed prefix was mirrored successfully.
            if matches!(error.progress(), TransferProgress::AtLeast(_)) {
                let progress = error.progress();
                let failure = self
                    .failure
                    .mirror(Some(error), None, progress, TransferProgress::Exact(written));
                return Err(failure);
            }
            return Err(error);
        }
        Ok(written)
    }

    /// Flushes the primary and then the branch when no failure is latched.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after both outputs are flushed.
    ///
    /// # Errors
    ///
    /// Returns a zero-progress recovery error without flushing either output
    /// while the routes remain unreconciled. The primary may still contain
    /// buffered items; use [`into_parts`](Self::into_parts) to recover them.
    ///
    /// If no branch write error is latched, returns the primary flush error
    /// without flushing the branch, or returns the branch flush error after the
    /// primary has flushed successfully.
    #[inline]
    fn flush(&mut self) -> TransferResult<()> {
        self.failure.check()?;
        if let Err(error) = self.inner.flush() {
            return Err(self.failure.mirror(
                Some(error),
                None,
                TransferProgress::Exact(0),
                TransferProgress::Exact(0),
            ));
        }
        if let Err(error) = self.branch.flush() {
            return Err(self.failure.mirror(
                None,
                Some(error),
                TransferProgress::Exact(0),
                TransferProgress::Exact(0),
            ));
        }
        Ok(())
    }
}

impl<P, B> Seekable for TeeOutput<P, B>
where
    P: Seekable,
    B: Seekable<Unit = P::Unit>,
{
    /// Unit used by both output positions.
    type Unit = P::Unit;

    /// Seeks the primary output and then aligns the branch output.
    ///
    /// # Parameters
    ///
    /// - `position`: Target primary-output position.
    ///
    /// # Returns
    ///
    /// Returns the resulting absolute position after both outputs are aligned.
    ///
    /// # Errors
    ///
    /// Returns an earlier latched branch transfer error without seeking either
    /// output. Such an error means the outputs may already be out of sync.
    ///
    /// Returns a primary seek error without seeking the branch. If the branch
    /// seek fails, the primary remains at its new position.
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
