// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use crate::ByteOutput;

/// An output that reports the exact accepted prefix for every failure.
///
/// This capability permits an adapter to expose the output through
/// [`std::io::Write`], which can return a successful short count but cannot
/// return both a positive count and an error from one call.
///
/// # Safety
///
/// For every failed `write`, `write_vectored`, and `flush` operation, the
/// [`TransferError`](crate::TransferError) must report
/// [`TransferProgress::Exact`](crate::TransferProgress::Exact) for the
/// accepted prefix of that operation. The count must not exceed the logical
/// concatenation of the buffers offered to the failed operation. An
/// implementation must never report `AtLeast` progress or a count that
/// cannot be reconciled with the output's accepted prefix.
///
/// Implementing this trait is an assertion relied upon by `StdWrite`; an
/// incorrect implementation can cause data duplication or loss.
///
/// # Examples
///
/// ```
/// use qubit_io::ExactWriteProgress;
/// use qubit_io::Output;
/// use qubit_io::TransferError;
/// use qubit_io::TransferProgress;
/// use qubit_io::TransferResult;
///
/// struct ExactOutput;
///
/// impl Output for ExactOutput {
///     type Item = u8;
///
///     unsafe fn write_unchecked(
///         &mut self,
///         _input: &[u8],
///         _index: usize,
///         count: usize,
///     ) -> TransferResult<usize> {
///         Ok(count)
///     }
///
///     fn flush(&mut self) -> TransferResult<()> {
///         Ok(())
///     }
/// }
///
/// // SAFETY: ExactOutput's implementation never fails, so it cannot report
/// // inaccurate failure progress.
/// unsafe impl ExactWriteProgress for ExactOutput {}
///
/// let _failure = TransferError::from_io(
///     std::io::Error::other("device rejected output"),
///     TransferProgress::Exact(0),
/// );
/// ```
pub unsafe trait ExactWriteProgress: ByteOutput {
    // empty
}
