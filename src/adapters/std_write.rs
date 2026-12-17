// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Adapter from a Qubit synchronous output to the standard library writer.

use std::io::Error;
use std::io::ErrorKind;
use std::io::IoSlice;
use std::io::Result;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;

use crate::ByteOutput;
use crate::Output;
use crate::SeekError;
use crate::Seekable;
use crate::TransferError;
use crate::TransferProgress;
use crate::adapters::ExactWriteProgress;
use crate::traits::validate_write_count;

/// Adapts an exact-progress [`ByteOutput`] to [`std::io::Write`].
///
/// When an output fails after accepting a confirmed positive prefix,
/// `Write::write` returns that count as success and stores the error. The next
/// non-empty write, `flush`, seek, or `into_parts` reports the failure without
/// another call to the output. Empty writes do not consume it. `write_all`
/// inherits this behavior from the standard library's repeated calls to
/// `write`.
///
/// Vectored methods count the logical concatenation of the supplied buffers.
///
/// # Type Parameters
///
/// - `O`: Byte output that promises exact error progress.
///
/// # Examples
///
/// ```
/// use qubit_io::StdWrite;
/// use std::io::Write;
///
/// let mut writer = StdWrite::new(std::io::Cursor::new(Vec::new()));
/// writer.write_all(b"hello").expect("writing should succeed");
/// assert_eq!(writer.into_inner().0.into_inner(), b"hello");
/// ```
///
/// An output without the exact-progress capability cannot be exposed as a
/// standard writer:
///
/// ```compile_fail
/// use qubit_io::Output;
/// use qubit_io::StdWrite;
/// use qubit_io::TransferResult;
/// use std::io::Write;
///
/// struct UnknownOutput;
/// impl Output for UnknownOutput {
///     type Item = u8;
///     unsafe fn write_unchecked(
///         &mut self,
///         _input: &[u8],
///         _index: usize,
///         count: usize,
///     ) -> TransferResult<usize> {
///         Ok(count)
///     }
///     fn flush(&mut self) -> TransferResult<()> { Ok(()) }
/// }
/// fn require_write(writer: impl Write) {}
/// require_write(StdWrite::new(UnknownOutput));
/// ```
#[must_use]
pub struct StdWrite<O> {
    /// Wrapped byte output.
    inner: O,
    /// A failure whose exact positive prefix has already been returned as `Ok`.
    pending_error: Option<TransferError>,
}

impl<O> StdWrite<O> {
    /// Creates a standard writer around `inner`.
    ///
    /// # Parameters
    ///
    /// - `inner`: Byte output to expose through [`std::io::Write`].
    ///
    /// # Returns
    ///
    /// A writer with no pending failure and no I/O performed.
    #[inline]
    pub const fn new(inner: O) -> Self {
        Self {
            inner,
            pending_error: None,
        }
    }

    /// Returns a shared reference to the wrapped output.
    ///
    /// # Returns
    ///
    /// The inner output borrowed for the lifetime of `self`.
    #[must_use = "inspect the wrapped output"]
    #[inline]
    pub const fn get_ref(&self) -> &O {
        &self.inner
    }

    /// Returns mutable access to the wrapped output.
    ///
    /// Any deferred error remains stored and is reported before a later
    /// non-empty standard write invokes the inner output.
    ///
    /// # Returns
    ///
    /// The inner output mutably borrowed for the lifetime of `self`.
    #[must_use = "use the mutable access to the wrapped output"]
    #[inline]
    pub fn get_mut(&mut self) -> &mut O {
        &mut self.inner
    }

    /// Returns the inner output and any error not yet reported to `Write`.
    ///
    /// This operation performs no I/O. The caller can reconcile the output
    /// before retrying it or pass the deferred error to its own error path.
    ///
    /// # Returns
    ///
    /// The owned output together with its unreported structured failure, if
    /// any.
    #[inline]
    pub fn into_inner(self) -> (O, Option<TransferError>) {
        (self.inner, self.pending_error)
    }

    /// Returns the inner output and any error not yet reported to `Write`.
    ///
    /// # Returns
    ///
    /// The same object/error pair returned by [`into_inner`](Self::into_inner).
    #[inline]
    pub fn into_parts(self) -> (O, Option<TransferError>) {
        self.into_inner()
    }
}

impl<O> Write for StdWrite<O>
where
    O: ByteOutput + ExactWriteProgress,
{
    /// Writes a prefix of `input` through the wrapped byte output.
    ///
    /// # Parameters
    ///
    /// - `input`: Bytes offered to the wrapped output.
    ///
    /// # Returns
    ///
    /// The number of bytes accepted. A confirmed positive prefix from a failed
    /// output operation is returned first and its error is deferred.
    ///
    /// # Errors
    ///
    /// Returns a zero-progress output failure immediately, a deferred failure
    /// from a prior operation, or `InvalidData` for invalid progress.
    #[inline]
    fn write(&mut self, input: &[u8]) -> Result<usize> {
        if input.is_empty() {
            return Ok(0);
        }
        if let Some(error) = self.pending_error.take() {
            return Err(transfer_error_to_io(error));
        }
        match Output::write(&mut self.inner, input) {
            Ok(written) => {
                validate_write_count(written, input.len())?;
                Ok(written)
            }
            Err(error) => report_or_defer(error, input.len(), &mut self.pending_error),
        }
    }

    /// Writes from the supplied buffers in order, forwarding the inner
    /// vectored override.
    ///
    /// Progress is measured across the concatenated buffers, including a
    /// prefix that crosses a buffer boundary.
    ///
    /// # Parameters
    ///
    /// - `buffers`: Byte descriptors whose contents are offered in order.
    ///
    /// # Returns
    ///
    /// The number of bytes accepted. Empty buffers return zero without
    /// consuming a deferred error.
    ///
    /// # Errors
    ///
    /// Returns sizing/allocation errors before I/O, a zero-progress output
    /// failure, or a prior deferred failure. Invalid progress is reported as
    /// `InvalidData`.
    #[inline]
    fn write_vectored(&mut self, buffers: &[IoSlice<'_>]) -> Result<usize> {
        if buffers.iter().all(|buffer| buffer.is_empty()) {
            return Ok(0);
        }
        if let Some(error) = self.pending_error.take() {
            return Err(transfer_error_to_io(error));
        }
        let capacity = crate::util::requested_items(buffers.iter().map(|buffer| buffer.len()))?;
        let count = if let [buffer] = buffers {
            let slices = [&buffer[..]];
            Output::write_vectored(&mut self.inner, &slices)
        } else {
            let slices = crate::util::byte_slices(buffers)?;
            Output::write_vectored(&mut self.inner, &slices)
        };
        match count {
            Ok(written) => {
                validate_write_count(written, capacity)?;
                Ok(written)
            }
            Err(error) => report_or_defer(error, capacity, &mut self.pending_error),
        }
    }

    /// Flushes the wrapped byte output.
    ///
    /// # Errors
    ///
    /// Returns a deferred write error before calling the inner flush, or the
    /// structured flush failure from the inner output.
    #[inline]
    fn flush(&mut self) -> Result<()> {
        if let Some(error) = self.pending_error.take() {
            return Err(transfer_error_to_io(error));
        }
        Output::flush(&mut self.inner).map_err(transfer_error_to_io)
    }
}

impl<O> Seek for StdWrite<O>
where
    O: ByteOutput + ExactWriteProgress + Seekable<Unit = u8>,
{
    /// Changes the wrapped output's position.
    ///
    /// # Parameters
    ///
    /// - `position`: Positioning operation to apply to the wrapped output.
    ///
    /// # Returns
    ///
    /// The resulting position in bytes.
    ///
    /// # Errors
    ///
    /// Returns a deferred write failure before performing a seek, or the
    /// structured seek failure wrapped as a standard I/O error.
    #[inline]
    fn seek(&mut self, position: SeekFrom) -> Result<u64> {
        if let Some(error) = self.pending_error.take() {
            return Err(transfer_error_to_io(error));
        }
        Seekable::seek_to(&mut self.inner, position).map_err(seek_error_to_io)
    }
}

/// Reports an error with no confirmed progress or defers it after a prefix.
///
/// # Parameters
///
/// - `error`: Structured transfer failure to report or defer.
/// - `requested`: Item count offered by the current standard I/O call.
/// - `pending_error`: Slot that retains an error after returning its confirmed
///   prefix.
fn report_or_defer(error: TransferError, requested: usize, pending_error: &mut Option<TransferError>) -> Result<usize> {
    match error.progress() {
        TransferProgress::Exact(0) => Err(transfer_error_to_io(error)),
        TransferProgress::Exact(count) if count <= requested => {
            *pending_error = Some(error);
            Ok(count)
        }
        TransferProgress::Exact(_) | TransferProgress::AtLeast(_) => Err(Error::new(ErrorKind::InvalidData, error)),
    }
}

/// Wraps a structured transfer failure as a standard I/O error.
///
/// # Parameters
///
/// - `error`: Transfer failure to preserve as the cause.
fn transfer_error_to_io(error: TransferError) -> Error {
    let kind = if error.kind() == ErrorKind::Interrupted && !error.is_retryable_interrupted() {
        ErrorKind::Other
    } else {
        error.kind()
    };
    Error::new(kind, error)
}

/// Wraps a structured seek failure as a standard I/O error.
///
/// # Parameters
///
/// - `error`: Seek failure to preserve as the cause.
fn seek_error_to_io(error: SeekError) -> Error {
    Error::new(error.kind(), error)
}
