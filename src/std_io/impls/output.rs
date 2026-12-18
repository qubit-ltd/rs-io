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
use crate::util::io_slices;
use crate::util::standard_descriptor_items;
use crate::util::standard_descriptor_limit;

/// Writes to standard vectored buffers after validating each descriptor length.
///
/// # Type Parameters
///
/// - `W`: A standard writer, which may be unsized.
///
/// # Parameters
///
/// - `writer`: The standard writer to invoke after validation.
/// - `buffers`: Source buffers supplied to the writer.
/// - `descriptor_limit`: Maximum permitted length of each descriptor.
///
/// # Returns
///
/// The number of bytes reported by the standard writer.
///
/// # Errors
///
/// Returns `InvalidInput` before invoking the writer if a descriptor exceeds
/// the limit, or propagates a standard write error with transfer progress.
fn write_vectored<W: Write + ?Sized>(
    writer: &mut W,
    buffers: &[&[u8]],
    descriptor_limit: usize,
) -> TransferResult<usize> {
    let capacity = standard_descriptor_items(buffers.iter().map(|buffer| buffer.len()), descriptor_limit)
        .map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))?;
    if capacity == 0 {
        return Ok(0);
    }
    let count = if let [buffer] = buffers {
        let slices = [std::io::IoSlice::new(buffer)];
        Write::write_vectored(writer, &slices)
            .map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))?
    } else {
        let slices = io_slices(buffers).map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))?;
        Write::write_vectored(writer, &slices)
            .map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))?
    };
    validate_write_count(count, capacity)
        .map_err(|error| TransferError::from_io(error, TransferProgress::AtLeast(0)))?;
    Ok(count)
}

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
        write_vectored(self, buffers, standard_descriptor_limit())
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

#[cfg(test)]
mod tests {
    use std::io;
    use std::io::IoSlice;
    use std::io::Write;

    use super::write_vectored;

    struct CountedWriter {
        calls: usize,
    }

    impl Write for CountedWriter {
        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            unreachable!()
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn write_vectored(&mut self, buffers: &[IoSlice<'_>]) -> io::Result<usize> {
            self.calls += 1;
            Ok(buffers.iter().map(|buffer| buffer.len()).sum())
        }
    }

    #[test]
    fn test_write_vectored_rejects_each_over_limit_descriptor_before_io() {
        let storage = [[0_u8; 3]; 2];
        for lengths in [vec![3], vec![1, 3]] {
            let buffers: Vec<&[u8]> = if lengths == [3] {
                vec![&storage[0][..3]]
            } else {
                vec![&storage[0][..1], &storage[1][..3]]
            };
            let mut writer = CountedWriter { calls: 0 };
            let error = write_vectored(&mut writer, &buffers, 2).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(error.progress(), crate::TransferProgress::Exact(0));
            assert_eq!(writer.calls, 0);
        }
    }

    #[test]
    fn test_write_vectored_calls_terminal_for_legal_descriptor_lengths() {
        let storage = [[0_u8; 2]; 2];
        for (buffers, expected) in [
            (vec![&storage[0][..2]], 2),
            (vec![&storage[0][..1], &storage[1][..2]], 3),
        ] {
            let mut writer = CountedWriter { calls: 0 };
            assert_eq!(write_vectored(&mut writer, &buffers, 2).unwrap(), expected);
            assert_eq!(writer.calls, 1);
        }
    }
}
