// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Standard [`Read`](std::io::Read) implementations of item input traits.

use std::io::Read;

use crate::Input;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::traits::validate_read_count;
use crate::util::UncheckedSlice;
use crate::util::io_slices_mut;
use crate::util::standard_descriptor_items;
use crate::util::standard_descriptor_limit;

/// Reads from standard vectored buffers after validating each descriptor
/// length.
///
/// # Type Parameters
///
/// - `R`: A standard reader, which may be unsized.
///
/// # Parameters
///
/// - `reader`: The standard reader to invoke after validation.
/// - `buffers`: Destination buffers supplied to the reader.
/// - `descriptor_limit`: Maximum permitted length of each descriptor.
///
/// # Returns
///
/// The number of bytes reported by the standard reader.
///
/// # Errors
///
/// Returns `InvalidInput` before invoking the reader if a descriptor exceeds
/// the limit, or propagates a standard read error with transfer progress.
fn read_vectored<R: Read + ?Sized>(
    reader: &mut R,
    buffers: &mut [&mut [u8]],
    descriptor_limit: usize,
) -> TransferResult<usize> {
    let capacity = standard_descriptor_items(buffers.iter().map(|buffer| buffer.len()), descriptor_limit)
        .map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))?;
    if capacity == 0 {
        return Ok(0);
    }
    let count = if let [buffer] = buffers {
        let mut slices = [std::io::IoSliceMut::new(buffer)];
        Read::read_vectored(reader, &mut slices)
            .map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))?
    } else {
        let mut slices =
            io_slices_mut(buffers).map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))?;
        Read::read_vectored(reader, &mut slices)
            .map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))?
    };
    validate_read_count(count, capacity)
        .map_err(|error| TransferError::from_io(error, TransferProgress::AtLeast(0)))?;
    Ok(count)
}

/// Bridges byte-oriented standard readers to item-oriented input.
impl<R> Input for R
where
    R: Read + ?Sized,
{
    /// Bytes read by the standard Read implementation.
    type Item = u8;

    /// Reads bytes into a caller-validated indexed output range.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination byte slice.
    /// - `index`: Start offset inside `output`.
    /// - `count`: Maximum number of bytes to read.
    ///
    /// # Returns
    ///
    /// The number of bytes reported by the standard reader.
    ///
    /// A successful call may read fewer than `count` bytes. A return value of
    /// zero indicates that no bytes were read; for a nonempty request this
    /// normally signals end of input. This method does not retry short reads.
    ///
    /// # Errors
    ///
    /// Returns the error reported by the standard reader.
    ///
    /// # Panics
    ///
    /// Panics in debug builds if the requested destination range does not fit.
    ///
    /// # Safety
    ///
    /// The caller must ensure that index through index plus count is a valid
    /// range inside output without overflowing.
    #[inline(always)]
    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, count: usize) -> TransferResult<usize> {
        // SAFETY: The caller guarantees that the range is valid inside output.
        let target = unsafe { UncheckedSlice::subslice_mut(output, index, count) };
        Read::read(self, target).map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))
    }

    /// Reads bytes into the complete output slice.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination byte slice.
    ///
    /// # Returns
    ///
    /// The number of bytes read into `output`.
    ///
    /// A successful call may fill only part of `output`; zero means no bytes
    /// were read and normally signals end of input for a nonempty buffer. This
    /// method does not retry short reads.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::ErrorKind::InvalidData`] if the reader reports more
    /// bytes than `output` holds, or the error reported by the standard reader.
    #[inline(always)]
    fn read(&mut self, output: &mut [Self::Item]) -> TransferResult<usize> {
        let read =
            Read::read(self, output).map_err(|error| TransferError::from_io(error, TransferProgress::Exact(0)))?;
        validate_read_count(read, output.len())
            .map_err(|error| TransferError::from_io(error, TransferProgress::AtLeast(0)))?;
        Ok(read)
    }

    /// Reads from the buffers in order using the standard reader's vectored
    /// method. A single descriptor uses stack storage; multiple descriptors
    /// may allocate descriptor storage, and the reader may allocate
    /// independently. Short progress and reader errors are returned without
    /// retrying or undoing underlying side effects.
    ///
    /// # Parameters
    ///
    /// - `buffers`: Mutable byte buffers to fill in order.
    ///
    /// # Returns
    ///
    /// The number of bytes reported by the standard reader, up to the total
    /// capacity of `buffers`.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::ErrorKind::InvalidInput`] if a buffer exceeds the
    /// platform descriptor limit or the total buffer length overflows,
    /// [`std::io::ErrorKind::OutOfMemory`] if multiple-descriptor
    /// preparation fails before I/O, [`std::io::ErrorKind::InvalidData`] if
    /// the reader reports more than the total capacity, or the error reported
    /// by the standard reader.
    fn read_vectored(&mut self, buffers: &mut [&mut [u8]]) -> TransferResult<usize> {
        read_vectored(self, buffers, standard_descriptor_limit())
    }
}

unsafe impl<R> crate::adapters::ExactReadProgress for R where R: Read + ?Sized {}

#[cfg(test)]
mod tests {
    use std::io;
    use std::io::IoSliceMut;
    use std::io::Read;

    use super::read_vectored;

    struct CountedReader {
        calls: usize,
    }

    impl Read for CountedReader {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            unreachable!()
        }

        fn read_vectored(&mut self, buffers: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
            self.calls += 1;
            Ok(buffers.iter().map(|buffer| buffer.len()).sum())
        }
    }

    #[test]
    fn test_read_vectored_rejects_each_over_limit_descriptor_before_io() {
        for lengths in [vec![3], vec![1, 3]] {
            let mut storage = [[0_u8; 3]; 2];
            let mut buffers: Vec<&mut [u8]> = if lengths == [3] {
                vec![&mut storage[0][..3]]
            } else {
                let (first, second) = storage.split_at_mut(1);
                vec![&mut first[0][..1], &mut second[0][..3]]
            };
            let mut reader = CountedReader { calls: 0 };
            let error = read_vectored(&mut reader, &mut buffers, 2).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(error.progress(), crate::TransferProgress::Exact(0));
            assert_eq!(reader.calls, 0);
        }
    }

    #[test]
    fn test_read_vectored_calls_terminal_for_legal_descriptor_lengths() {
        for lengths in [vec![2], vec![1, 2]] {
            let mut storage = [[0_u8; 2]; 2];
            let mut buffers: Vec<&mut [u8]> = if lengths == [2] {
                vec![&mut storage[0][..2]]
            } else {
                let (first, second) = storage.split_at_mut(1);
                vec![&mut first[0][..1], &mut second[0][..2]]
            };
            let mut reader = CountedReader { calls: 0 };
            assert_eq!(
                read_vectored(&mut reader, &mut buffers, 2).unwrap(),
                lengths.iter().sum()
            );
            assert_eq!(reader.calls, 1);
        }
    }
}
