// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io::SeekFrom;

use crate::Input;
use crate::Output;
use crate::Seekable;
use crate::SyncSeekTeeInput;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::traits::validate_read_count;
use crate::wrappers::internal::tee_failure::TeeFailure;
use crate::wrappers::internal::tee_failure::mirror_write;

/// Input wrapper that mirrors successfully returned items to a branch output.
///
/// A branch failure is returned immediately with primary and branch progress
/// and latched until ownership is recovered with [`into_parts`](Self::into_parts).
/// This wrapper cannot reconcile the branch position after a failed mirror.
///
/// # Type Parameters
///
/// * `I` - Source input type.
/// * `B` - Branch output type receiving mirrored items.
///
/// # Examples
///
/// ```
/// use qubit_io::Input;
/// use qubit_io::TeeInput;
///
/// let source = std::io::Cursor::new(&b"abc"[..]);
/// let branch = std::io::Cursor::new(Vec::new());
/// let mut input = TeeInput::new(source, branch);
/// let mut buffer = [0; 3];
///
/// assert_eq!(input.read(&mut buffer).unwrap(), 3);
/// assert_eq!(buffer, *b"abc");
/// assert_eq!(input.branch().get_ref(), b"abc");
/// ```
#[must_use]
#[derive(Debug)]
pub struct TeeInput<I, B> {
    /// Source input.
    inner: I,
    /// Branch output receiving mirrored items.
    branch: B,
    /// First unresolved mirror failure retained after source progress.
    failure: TeeFailure,
}

impl<I, B> TeeInput<I, B> {
    /// Creates a tee input around `inner` and `branch`.
    ///
    /// # Parameters
    ///
    /// - `inner`: Source input.
    /// - `branch`: Output that receives mirrored items.
    ///
    /// # Returns
    ///
    /// Returns a wrapper that mirrors successfully returned items.
    #[inline(always)]
    pub const fn new(inner: I, branch: B) -> Self {
        Self {
            inner,
            branch,
            failure: TeeFailure::new(),
        }
    }

    /// Creates a tee input whose branch position follows source seeks.
    ///
    /// # Parameters
    ///
    /// - `inner`: Source input.
    /// - `branch`: Seekable output that receives mirrored items.
    ///
    /// # Returns
    ///
    /// Returns a synchronized-seek tee input.
    #[inline(always)]
    pub const fn with_sync_branch_seek(inner: I, branch: B) -> SyncSeekTeeInput<I, B> {
        SyncSeekTeeInput::new(inner, branch)
    }

    /// Returns a shared reference to the source input.
    ///
    /// # Returns
    ///
    /// Returns the source input without allowing mutation.
    #[inline(always)]
    #[must_use = "the source input reference must be used"]
    pub const fn inner(&self) -> &I {
        &self.inner
    }

    /// Returns mutable access to the source input.
    ///
    /// Reads and seeks made through the returned reference bypass the branch.
    ///
    /// # Returns
    ///
    /// Returns mutable access to the source input.
    #[inline(always)]
    #[must_use = "the mutable source input reference must be used"]
    pub fn inner_mut(&mut self) -> &mut I {
        &mut self.inner
    }

    /// Returns a shared reference to the branch output.
    ///
    /// # Returns
    ///
    /// Returns the branch output without allowing mutation.
    #[inline(always)]
    #[must_use = "the branch output reference must be used"]
    pub const fn branch(&self) -> &B {
        &self.branch
    }

    /// Returns mutable access to the branch output.
    ///
    /// Direct writes can make branch content diverge from the source.
    ///
    /// # Returns
    ///
    /// Returns mutable access to the branch output.
    #[inline(always)]
    #[must_use = "the mutable branch output reference must be used"]
    pub fn branch_mut(&mut self) -> &mut B {
        &mut self.branch
    }

    /// Consumes this wrapper and returns both streams and any latched branch
    /// structured transfer error.
    ///
    /// # Returns
    ///
    /// Returns the source input, branch output, and first branch error, if any.
    /// The error is `Some` after a branch write failure and `None` otherwise.
    #[inline(always)]
    #[must_use = "the returned error must be checked when mirroring may have failed"]
    pub fn into_parts(self) -> (I, B, Option<TransferError>) {
        (self.inner, self.branch, self.failure.into_error())
    }
}

impl<I, B> Input for TeeInput<I, B>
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
    /// accept the source's confirmed prefix. The error reports progress for
    /// both routes. That failure is latched; this wrapper has no operation
    /// that can prove the branch is reconciled, so recover ownership with
    /// [`into_parts`](Self::into_parts).
    ///
    /// An invalid count returns [`std::io::ErrorKind::InvalidData`] before the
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

impl<I, B> Seekable for TeeInput<I, B>
where
    I: Seekable,
{
    /// Unit used by the source input for stream positions.
    type Unit = I::Unit;

    /// Seeks only the source input.
    ///
    /// # Parameters
    ///
    /// - `position`: Target source position.
    ///
    /// # Returns
    ///
    /// Returns the resulting absolute source position.
    ///
    /// # Errors
    ///
    /// Returns an earlier latched branch transfer error without seeking the
    /// source. Such an error means the streams may already be out of sync.
    ///
    /// Returns an error reported by the source input.
    #[inline(always)]
    fn seek_to(&mut self, position: SeekFrom) -> Result<u64, crate::SeekError> {
        self.failure
            .check()
            .map_err(|error| crate::SeekError::drain(error, None, None))?;
        self.inner.seek_to(position)
    }
}
