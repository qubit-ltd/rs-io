// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io::Error;
use std::io::ErrorKind;

use super::validate_write_count;
use crate::ByteOutput;
use crate::StdWrite;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::util::SliceRange;

/// Minimal indexed output interface over items.
///
/// `Output` is intentionally smaller and lower-level than [`std::io::Write`].
/// Its unchecked primitive writes up to `count` items from `input[index..index
/// + count]`, plus an explicit flush operation. The caller owns range
/// validation for unchecked calls so hot paths can avoid repeated slicing and
/// bounds checks. Safe full-slice writes are available through
/// [`Output::write`] and complete writes through [`Output::write_fully`].
///
/// # Examples
///
/// ```
/// use std::io::Cursor;
///
/// use qubit_io::Output;
///
/// let mut output = Cursor::new(Vec::new());
/// output.write_fully(b"hello")?;
/// assert_eq!(output.into_inner(), b"hello");
/// # Ok::<(), qubit_io::TransferError>(())
/// ```
///
/// # Coherence note
///
/// Every [`std::io::Write`] value automatically implements `Output<Item = u8>`
/// through the standard I/O integration. Because [`Output::Item`] is an
/// associated type rather than a trait parameter, a concrete type that
/// implements [`std::io::Write`] cannot also provide any other direct `Output`
/// implementation for the same type, including one with a different item type.
///
/// Use a wrapper/newtype when a type needs item-oriented output semantics that
/// differ from its byte-oriented [`std::io::Write`] implementation.
///
/// # Method name overlap
///
/// `Output::write` has the same method name as [`std::io::Write::write`]
/// because both perform a safe single write for their respective abstraction
/// layer. In generic code where both traits are in scope for the same value,
/// use fully qualified syntax to choose the intended operation:
///
/// ```
/// use std::io::Write;
///
/// use qubit_io::Output;
///
/// fn flush_buffered<T>(output: &mut T) -> qubit_io::TransferResult<()>
/// where
///     T: Output + Write,
/// {
///     <T as Output>::flush(output)
/// }
///
/// fn write_all_items<T>(output: &mut T, input: &[u8]) -> qubit_io::TransferResult<()>
/// where
///     T: Output<Item = u8> + Write,
/// {
///     unsafe { <T as Output>::write_fully_unchecked(output, input, 0, input.len()) }
/// }
///
/// fn write_output_items<T>(output: &mut T, input: &[u8]) -> qubit_io::TransferResult<usize>
/// where
///     T: Output<Item = u8> + Write,
/// {
///     Output::write(output, input)
/// }
///
/// fn flush_bytes<T>(output: &mut T) -> std::io::Result<()>
/// where
///     T: Output + Write,
/// {
///     Write::flush(output)
/// }
/// ```
pub trait Output {
    /// The item type written to this output.
    type Item;

    /// Converts this byte output into a standard library writer.
    ///
    /// The conversion only wraps `self`; it performs no I/O, flush, or
    /// allocation. The wrapped output can be recovered with
    /// [`StdWrite::into_inner`].
    ///
    /// # Examples
    ///
    /// ```
    /// use qubit_io::Output;
    /// use std::io::Write;
    ///
    /// let output = std::io::Cursor::new(Vec::new());
    /// let mut writer = output.into_std_write();
    /// writer.write_all(b"hello").unwrap();
    /// std::io::Write::flush(&mut writer).unwrap();
    /// let (output, deferred_error) = writer.into_inner();
    /// assert!(deferred_error.is_none());
    /// assert_eq!(output.into_inner(), b"hello");
    /// ```
    ///
    /// Non-byte outputs cannot be converted:
    ///
    /// ```compile_fail
    /// use qubit_io::Output;
    ///
    /// fn convert<O: Output<Item = char>>(output: O) {
    ///     let _writer = output.into_std_write();
    /// }
    /// ```
    #[must_use = "the returned writer is the converted output"]
    #[inline]
    fn into_std_write(self) -> StdWrite<Self>
    where
        Self: Sized + ByteOutput,
    {
        StdWrite::new(self)
    }

    /// Returns whether this output already buffers items internally.
    ///
    /// # Returns
    ///
    /// `true` when callers should avoid wrapping this output in another generic
    /// item buffer automatically.
    #[inline(always)]
    #[must_use]
    fn is_buffered(&self) -> bool {
        false
    }

    /// Writes items from an indexed input range without checking the range.
    ///
    /// # Parameters
    ///
    /// * `input` - Source storage.
    /// * `index` - Start index inside `input`.
    /// * `count` - Maximum number of items to write.
    ///
    /// # Returns
    ///
    /// The number of items accepted from `input[index..index + count]`. The
    /// value must be in `0..=count`. A successful call accepts a prefix of the
    /// requested range and may be short. For a non-empty request, `Ok(0)`
    /// reports that no items were accepted in this call.
    /// [`Output::write_fully`] treats this as [`ErrorKind::WriteZero`];
    /// already accepted prefixes are not rolled back. For a zero-length
    /// request, a successful call returns zero, which does not establish
    /// that later writes cannot make progress. Empty requests are not
    /// guaranteed to suppress implementation errors or avoid an inner call.
    ///
    /// # Errors
    ///
    /// Returns the structured transfer error reported by the implementation.
    /// The error carries this call's confirmed progress. Aggregate methods add
    /// their earlier successful prefix before returning a later failure.
    /// Aggregate output methods retry only direct I/O
    /// [`Interrupted`](ErrorKind::Interrupted) errors with
    /// `TransferProgress::Exact(0)` whose source chains can be fully checked
    /// within the bounded scan without a structured
    /// [`TransferError::RecoveryRequired`]. An incomplete source-chain scan or
    /// recovery refusal returns the original error.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `index..index + count` is a valid range
    /// inside `input` and that the addition does not overflow.
    unsafe fn write_unchecked(&mut self, input: &[Self::Item], index: usize, count: usize) -> TransferResult<usize>;

    /// Writes items from the full input slice.
    ///
    /// This method performs at most one write operation and keeps the same
    /// short-write behavior as [`Output::write_unchecked`].
    ///
    /// # Parameters
    ///
    /// * `input` - Source items.
    ///
    /// # Returns
    ///
    /// The number of items accepted from `input`. A successful call accepts a
    /// prefix and may be short. For a non-empty request, `Ok(0)` reports that
    /// no items were accepted in this call. [`Output::write_fully`] treats
    /// this as [`ErrorKind::WriteZero`]; already accepted prefixes are not
    /// rolled back. For a zero-length request, a successful call returns
    /// zero, which does not establish that later writes cannot make progress.
    /// Empty requests are not guaranteed to suppress implementation errors or
    /// avoid an inner call.
    ///
    /// # Errors
    ///
    /// Returns the structured output error, including confirmed progress.
    /// Returns [`ErrorKind::InvalidData`] if the implementation reports
    /// accepting more items than requested; that malformed count has unknown
    /// side effects.
    #[inline(always)]
    fn write(&mut self, input: &[Self::Item]) -> TransferResult<usize> {
        // SAFETY: The full input slice is a valid source range.
        let written = unsafe { self.write_unchecked(input, 0, input.len()) }
            .map_err(|error| error.with_accumulated_progress(0, input.len()))?;
        validate_write_count(written, input.len())
            .map_err(|error| TransferError::from_io(error, TransferProgress::AtLeast(0)))?;
        Ok(written)
    }

    /// Writes all items from an indexed input range.
    ///
    /// This method repeatedly calls [`Output::write_unchecked`] until all
    /// `count` items are accepted. Eligible interrupted writes are retried
    /// under the [`Output::write_unchecked`] retry contract. A zero progress
    /// report before the range is complete is converted to
    /// [`ErrorKind::WriteZero`].
    ///
    /// # Parameters
    ///
    /// * `input` - Source storage.
    /// * `index` - Start index inside `input`.
    /// * `count` - Number of items to write.
    ///
    /// # Returns
    ///
    /// `Ok(())` after the requested range has been written completely.
    ///
    /// # Errors
    ///
    /// Returns the structured output error with any earlier prefix added to
    /// its progress. Returns [`ErrorKind::WriteZero`] with that exact prefix if
    /// the implementation accepts zero items before completion. Returns
    /// [`ErrorKind::InvalidData`] if the implementation reports an impossible
    /// item count.
    ///
    /// # Panics
    ///
    /// Panics in debug builds if the requested input range does not fit.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `index..index + count` is a valid range
    /// inside `input` and that the addition does not overflow.
    unsafe fn write_fully_unchecked(&mut self, input: &[Self::Item], index: usize, count: usize) -> TransferResult<()> {
        debug_assert!(
            SliceRange::range_fits(input.len(), index, count),
            "unchecked write-fully range exceeds input buffer"
        );
        let mut written = 0;
        while written < count {
            let remaining = count - written;
            // SAFETY: The caller guarantees the original source range is valid;
            // `written < count`, so this suffix remains inside it.
            match unsafe { self.write_unchecked(input, index + written, remaining) } {
                Ok(0) => {
                    return Err(TransferError::from_io(
                        Error::new(ErrorKind::WriteZero, "failed to write whole output range"),
                        TransferProgress::Exact(written),
                    ));
                }
                Ok(progress) => {
                    validate_write_count(progress, remaining)
                        .map_err(|error| TransferError::from_io(error, TransferProgress::AtLeast(written)))?;
                    written += progress;
                }
                Err(error) if error.is_retryable_interrupted() => {}
                Err(error) => return Err(error.with_accumulated_progress(written, remaining)),
            }
        }
        Ok(())
    }

    /// Writes all items from the full input slice.
    ///
    /// # Parameters
    /// - `input`: Source items.
    ///
    /// # Returns
    /// `Ok(())` after every item in `input` has been written.
    ///
    /// # Errors
    /// Returns the output error reported by the implementation. Returns
    /// [`ErrorKind::WriteZero`] if no progress is made before all items are
    /// accepted, or [`ErrorKind::InvalidData`] for impossible reported counts.
    #[inline(always)]
    fn write_fully(&mut self, input: &[Self::Item]) -> TransferResult<()> {
        // SAFETY: The full input slice is a valid source range.
        unsafe { self.write_fully_unchecked(input, 0, input.len()) }
    }

    /// Writes items from multiple buffers in list order.
    ///
    /// The buffers form one logical sequence in list order. `Ok(n)` means that
    /// the first `n` items of that sequence were written, and `n` must not
    /// exceed the total requested length. A write may make short progress and
    /// need not consume every buffer; `n` may cross a buffer boundary.
    ///
    /// The default implementation skips empty buffers and calls
    /// [`Output::write`] once on the first non-empty buffer. It does not
    /// continue to later buffers after a short write. This is only the default
    /// strategy, not a limit on overrides. Empty lists and lists whose buffers
    /// are all empty return `Ok(0)` without performing I/O. Interrupted errors
    /// are not retried. An error does not undo progress from earlier
    /// independent calls. An override must uphold the sequence and count
    /// contract itself; this trait does not validate counts returned by
    /// arbitrary overrides. Use UFCS when a standard I/O method with the same
    /// name is also in scope.
    ///
    /// # Parameters
    ///
    /// - `buffers`: Immutable source slices, in the order to write them.
    ///
    /// # Returns
    ///
    /// The number of items written from the start of the logical sequence.
    ///
    /// # Errors
    ///
    /// Returns an error from the output operation. The default implementation
    /// returns [`ErrorKind::InvalidData`] if the selected buffer reports more
    /// items than it contains. The standard I/O blanket implementation also
    /// returns [`ErrorKind::InvalidInput`] if the total length overflows,
    /// [`ErrorKind::OutOfMemory`] if preparing descriptors fails, or
    /// [`ErrorKind::InvalidData`] if the standard writer reports more than the
    /// total capacity. A custom override is responsible for its own checks.
    ///
    /// # Examples
    ///
    /// A byte-output trait object can use the generic interface. The default
    /// method need not consume every buffer; an override may use them all.
    ///
    /// ```
    /// use qubit_io::ByteOutput;
    /// use qubit_io::Output;
    ///
    /// let mut bytes = Vec::new();
    /// let output: &mut dyn ByteOutput = &mut bytes;
    /// let count = Output::write_vectored(output, &[&b"ab"[..], &b"cd"[..]])?;
    /// assert!(count <= 4);
    /// assert_eq!(bytes.as_slice(), &b"abcd"[..count]);
    /// # Ok::<(), qubit_io::TransferError>(())
    /// ```
    ///
    /// A vectored write can stop across a buffer boundary. The returned count
    /// describes a prefix of the concatenated buffers, so the next request
    /// starts at the remaining suffix.
    ///
    /// ```
    /// use std::io;
    /// use std::io::IoSlice;
    /// use std::io::Write;
    ///
    /// use qubit_io::Output;
    /// use qubit_io::StdWrite;
    /// use qubit_io::ExactWriteProgress;
    ///
    /// #[derive(Default)]
    /// struct PrefixOutput(Vec<u8>);
    ///
    /// impl Output for PrefixOutput {
    ///     type Item = u8;
    ///
    ///     unsafe fn write_unchecked(
    ///         &mut self,
    ///         _input: &[u8],
    ///         _index: usize,
    ///         _count: usize,
    ///     ) -> qubit_io::TransferResult<usize> {
    ///         panic!("this example must use the vectored override")
    ///     }
    ///
    ///     fn write_vectored(&mut self, buffers: &[&[u8]]) -> qubit_io::TransferResult<usize> {
    ///         let mut remaining = 3_usize;
    ///         let mut written = 0;
    ///         for buffer in buffers {
    ///             let count = remaining.min(buffer.len());
    ///             self.0.extend_from_slice(&buffer[..count]);
    ///             written += count;
    ///             remaining -= count;
    ///             if remaining == 0 {
    ///                 break;
    ///             }
    ///         }
    ///         Ok(written)
    ///     }
    ///
    ///     fn flush(&mut self) -> qubit_io::TransferResult<()> {
    ///         Ok(())
    ///     }
    /// }
    ///
    /// // SAFETY: This fixture reports only successful writes and flushes, so
    /// // any write failure must have accepted an exact zero-length prefix.
    /// unsafe impl ExactWriteProgress for PrefixOutput {}
    ///
    /// let mut writer = StdWrite::new(PrefixOutput::default());
    /// let count = Write::write_vectored(
    ///     &mut writer,
    ///     &[IoSlice::new(b"ab"), IoSlice::new(b"cd")],
    /// )?;
    /// assert_eq!(count, 3);
    /// let (output, deferred_error) = writer.into_inner();
    /// assert!(deferred_error.is_none());
    /// assert_eq!(output.0, b"abc");
    /// // The next request must start at the remaining suffix, b"d".
    /// # Ok::<(), io::Error>(())
    /// ```
    fn write_vectored(&mut self, buffers: &[&[Self::Item]]) -> TransferResult<usize> {
        let Some(buffer) = buffers.iter().find(|buffer| !buffer.is_empty()) else {
            return Ok(0);
        };
        let count = self.write(buffer)?;
        validate_write_count(count, buffer.len())
            .map_err(|error| TransferError::from_io(error, TransferProgress::AtLeast(0)))?;
        Ok(count)
    }

    /// Flushes any internally buffered items.
    ///
    /// # Returns
    ///
    /// `Ok(())` after all internally buffered items have been flushed.
    ///
    /// # Errors
    ///
    /// Returns the output error reported by the implementation. Implementors
    /// that wrap a flush failure should report progress according to the flush
    /// stage's contract; a buffered output may include items drained before
    /// delegating this call.
    fn flush(&mut self) -> TransferResult<()>;
}
