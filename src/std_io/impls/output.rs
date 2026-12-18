// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Standard [`Write`](std::io::Write) implementations of item output traits.

use std::io::Write;

use crate::Output;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::traits::validate_write_count;
use crate::util::UncheckedSlice;

/// Bridges byte-oriented standard writers to item-oriented output.
impl<W> Output for W
where
    W: Write + ?Sized,
{
    /// Bytes written by the standard Write implementation.
    type Item = u8;

    /// Writes bytes from a caller-validated indexed input range.
    ///
    /// # Parameters
    ///
    /// - `input`: Source byte slice.
    /// - `index`: Start offset inside `input`.
    /// - `count`: Maximum number of bytes to write.
    ///
    /// # Returns
    ///
    /// The number of bytes reported by the standard writer.
    ///
    /// # Errors
    ///
    /// Returns the error reported by the standard writer.
    ///
    /// # Panics
    ///
    /// Panics in debug builds if the requested source range does not fit.
    ///
    /// # Safety
    ///
    /// The caller must ensure that index through index plus count is a valid
    /// range inside input without overflowing.
    #[inline(always)]
    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        // SAFETY: The caller guarantees that the range is valid inside input.
        let source = unsafe { UncheckedSlice::subslice(input, index, count) };
        Write::write(self, source).map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))
    }

    /// Writes bytes from the complete input slice.
    ///
    /// # Parameters
    ///
    /// - `input`: Source byte slice.
    ///
    /// # Returns
    ///
    /// The number of bytes written from `input`.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::ErrorKind::InvalidData`] if the writer reports more
    /// bytes than `input` contains, or the error reported by the standard
    /// writer.
    #[inline(always)]
    fn write(&mut self, input: &[Self::Item]) -> TransferResult<usize> {
        let written =
            Write::write(self, input).map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))?;
        validate_write_count(written, input.len())
            .map_err(|error| TransferError::from_io(error, TransferProgress::AtLeast(0)))?;
        Ok(written)
    }

    /// Writes from the buffers in order using the standard writer's vectored
    /// method. A single descriptor uses stack storage; multiple descriptors
    /// may allocate descriptor storage, and the writer may allocate
    /// independently. Short progress and writer errors are returned without
    /// retrying or undoing underlying side effects.
    ///
    /// # Parameters
    ///
    /// - `buffers`: Ordered source byte slices.
    ///
    /// # Returns
    ///
    /// The number of bytes reported by the standard writer, up to the total
    /// buffer length. Returns zero without calling the writer when all buffers
    /// are empty.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::ErrorKind::InvalidInput`] if a buffer exceeds the
    /// platform descriptor limit or the total buffer length overflows,
    /// [`std::io::ErrorKind::OutOfMemory`] if multiple-descriptor
    /// preparation fails before I/O, [`std::io::ErrorKind::InvalidData`] if
    /// the writer reports more than the total buffer length, or the error
    /// returned by the standard writer.
    fn write_vectored(&mut self, buffers: &[&[u8]]) -> TransferResult<usize> {
        let capacity = crate::util::standard_descriptor_items(buffers.iter().map(|buffer| buffer.len()))
            .map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))?;
        if capacity == 0 {
            return Ok(0);
        }
        let count = if let [buffer] = buffers {
            let slices = [std::io::IoSlice::new(buffer)];
            Write::write_vectored(self, &slices)
                .map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))?
        } else {
            let slices = crate::util::io_slices(buffers)
                .map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))?;
            Write::write_vectored(self, &slices)
                .map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))?
        };
        validate_write_count(count, capacity)
            .map_err(|error| TransferError::from_io(error, TransferProgress::AtLeast(0)))?;
        Ok(count)
    }

    /// Flushes the standard writer.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after the standard writer is flushed.
    ///
    /// # Errors
    ///
    /// Returns the error reported by the standard writer.
    #[inline(always)]
    fn flush(&mut self) -> TransferResult<()> {
        Write::flush(self).map_err(|error| TransferError::flush(error, TransferProgress::Exact(0)))
    }
}

unsafe impl<W> crate::adapters::ExactWriteProgress for W where W: Write + ?Sized {}
