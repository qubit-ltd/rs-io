// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Adapter from a Qubit synchronous input to the standard library reader.

use std::io::Error;
use std::io::ErrorKind;
use std::io::IoSliceMut;
use std::io::Read;
use std::io::Result;
use std::io::Seek;
use std::io::SeekFrom;

use crate::ByteInput;
use crate::Input;
use crate::SeekError;
use crate::Seekable;
use crate::TransferError;
use crate::TransferProgress;
use crate::adapters::ExactReadProgress;
use crate::traits::validate_read_count;
use crate::util::byte_slices_mut;
use crate::util::requested_items;

/// Adapts an exact-progress [`ByteInput`] to [`std::io::Read`].
///
/// When an input fails after confirming a positive prefix, `Read::read` first
/// returns that prefix and stores the failure. The next non-empty read or
/// `into_parts` returns it without another call to the input. Empty reads do
/// not consume it. `read_exact` and `read_to_end` inherit the same behavior
/// from the standard library's repeated calls to `read`.
///
/// Vectored methods count the logical concatenation of the supplied buffers.
///
/// # Type Parameters
///
/// - `I`: Byte input that promises exact error progress.
///
/// # Examples
///
/// ```
/// use qubit_io::StdRead;
/// use std::io::Read;
///
/// let input = std::io::Cursor::new(b"hello".to_vec());
/// let mut reader = StdRead::new(input);
/// let mut bytes = Vec::new();
/// reader.read_to_end(&mut bytes).expect("reading should succeed");
/// assert_eq!(bytes, b"hello");
/// let (inner, pending_error) = reader.into_parts();
/// assert!(pending_error.is_none());
/// assert_eq!(inner.into_inner(), b"hello");
/// ```
///
/// A read-only input without the exact-progress capability cannot be exposed
/// as a standard reader:
///
/// ```compile_fail
/// use qubit_io::Input;
/// use qubit_io::StdRead;
/// use qubit_io::TransferResult;
/// use std::io::Read;
///
/// struct UnknownInput;
/// impl Input for UnknownInput {
///     type Item = u8;
///     unsafe fn read_unchecked(
///         &mut self,
///         _output: &mut [u8],
///         _index: usize,
///         _count: usize,
///     ) -> TransferResult<usize> {
///         Ok(0)
///     }
/// }
/// fn require_read(reader: impl Read) {}
/// require_read(StdRead::new(UnknownInput));
/// ```
#[must_use]
pub struct StdRead<I> {
    /// Wrapped byte input.
    inner: I,
    /// A failure whose exact positive prefix has already been returned as `Ok`.
    pending_error: Option<TransferError>,
}

impl<I> StdRead<I> {
    /// Creates a standard reader around `inner`.
    ///
    /// # Parameters
    ///
    /// - `inner`: Byte input that supplies data to the standard reader.
    ///
    /// # Returns
    ///
    /// A reader with no pending failure and no I/O performed.
    #[inline]
    pub const fn new(inner: I) -> Self {
        Self {
            inner,
            pending_error: None,
        }
    }

    /// Returns a shared reference to the wrapped input.
    ///
    /// # Returns
    ///
    /// The inner input borrowed for the lifetime of `self`.
    #[must_use = "the wrapped input reference should be used"]
    #[inline]
    pub const fn get_ref(&self) -> &I {
        &self.inner
    }

    /// Returns mutable access to the wrapped input.
    ///
    /// Any deferred error remains stored and will be reported before a later
    /// non-empty standard read invokes the inner input.
    ///
    /// # Returns
    ///
    /// The inner input mutably borrowed for the lifetime of `self`.
    #[must_use = "the wrapped input reference should be used"]
    #[inline]
    pub fn get_mut(&mut self) -> &mut I {
        &mut self.inner
    }

    /// Returns the inner input and any error not yet reported to `Read`.
    ///
    /// This operation performs no I/O. The caller can reconcile the input
    /// before retrying it or pass the deferred error to its own error path.
    ///
    /// # Returns
    ///
    /// The owned input together with its unreported structured failure, if any.
    #[inline]
    pub fn into_inner(self) -> (I, Option<TransferError>) {
        (self.inner, self.pending_error)
    }

    /// Returns the inner input and any error not yet reported to `Read`.
    ///
    /// # Returns
    ///
    /// The same object/error pair returned by [`into_inner`](Self::into_inner).
    #[inline]
    pub fn into_parts(self) -> (I, Option<TransferError>) {
        self.into_inner()
    }
}

impl<I> Read for StdRead<I>
where
    I: ByteInput + ExactReadProgress,
{
    /// Reads bytes from the wrapped input into `output`.
    ///
    /// # Parameters
    ///
    /// - `output`: Buffer that receives bytes from the wrapped input.
    ///
    /// # Returns
    ///
    /// The number of bytes read. An exact positive prefix from a failed input
    /// operation is returned first; the associated error is deferred.
    ///
    /// # Errors
    ///
    /// Returns a zero-progress input failure immediately, or a deferred
    /// failure from the prior operation. Returns `InvalidData` if the input
    /// violates the exact-progress contract or reports more bytes than fit.
    #[inline]
    fn read(&mut self, output: &mut [u8]) -> Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        if let Some(error) = self.pending_error.take() {
            return Err(transfer_error_to_io(error));
        }
        match Input::read(&mut self.inner, output) {
            Ok(read) => {
                validate_read_count(read, output.len())?;
                Ok(read)
            }
            Err(error) => report_or_defer(error, output.len(), &mut self.pending_error),
        }
    }

    /// Reads into the supplied buffers in order, forwarding the inner
    /// vectored override.
    ///
    /// Progress is measured across the concatenated buffers, including a
    /// prefix that crosses a buffer boundary.
    ///
    /// # Parameters
    ///
    /// - `buffers`: Mutable buffers filled in order by the wrapped input.
    ///
    /// # Returns
    ///
    /// The number of bytes read. Empty buffers return zero without consuming a
    /// deferred error.
    ///
    /// # Errors
    ///
    /// Returns sizing/allocation errors before I/O, zero-progress input
    /// failures, or previously deferred failures. Invalid progress is reported
    /// as `InvalidData`.
    #[inline]
    fn read_vectored(&mut self, buffers: &mut [IoSliceMut<'_>]) -> Result<usize> {
        if buffers.iter().all(|buffer| buffer.is_empty()) {
            return Ok(0);
        }
        if let Some(error) = self.pending_error.take() {
            return Err(transfer_error_to_io(error));
        }
        let capacity = requested_items(buffers.iter().map(|buffer| buffer.len()))?;
        let count = if let [buffer] = buffers {
            let mut slices = [&mut buffer[..]];
            Input::read_vectored(&mut self.inner, &mut slices)
        } else {
            let mut slices = byte_slices_mut(buffers)?;
            Input::read_vectored(&mut self.inner, &mut slices)
        };
        match count {
            Ok(read) => {
                validate_read_count(read, capacity)?;
                Ok(read)
            }
            Err(error) => report_or_defer(error, capacity, &mut self.pending_error),
        }
    }
}

impl<I> Seek for StdRead<I>
where
    I: ByteInput + ExactReadProgress + Seekable<Unit = u8>,
{
    /// Seeks the wrapped input to a byte position.
    ///
    /// # Parameters
    ///
    /// - `position`: Target byte position or offset.
    ///
    /// # Returns
    ///
    /// The new absolute byte position.
    ///
    /// # Errors
    ///
    /// Returns any deferred read failure before performing a seek, or the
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
