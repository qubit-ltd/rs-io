// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Internal read and refill stages for [`super::BufferedInput`].

use std::io::Error;
use std::io::ErrorKind;

use crate::Buffer;
use crate::Input;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult as Result;
use crate::traits::validate_read_count;
use crate::util::SliceRange;

/// Appends one chunk from a type-erased input to a buffer.
///
/// Retries direct I/O `Interrupted` errors with `Exact(0)` progress only when
/// their bounded source-chain scan completes without a structured recovery
/// refusal. An incomplete scan or refusal may be returned as `Interrupted`.
///
/// # Type Parameters
///
/// - `T`: Cloneable input item type.
///
/// # Parameters
///
/// - `inner`: Input that supplies the next chunk.
/// - `buffer`: Buffer whose spare tail receives the chunk.
///
/// # Returns
///
/// Returns `Ok(true)` when at least one item is appended, or `Ok(false)` when
/// this read returns zero items. A zero read can mean temporary unavailability
/// as well as EOF.
///
/// # Errors
///
/// Returns [`ErrorKind::InvalidData`] if the input reports more items than the
/// spare tail can hold. Other input errors, including `Interrupted` errors
/// ineligible for retry, are propagated from the input.
///
/// # Panics
///
/// Panics in debug builds if `buffer` has no spare capacity.
///
/// # Type Parameters
///
/// - `T`: Item stored in the input buffer.
///
/// # Parameters
///
/// - `inner`: Input source whose items are appended to the buffer.
/// - `buffer`: Buffer receiving successfully read items.
///
/// # Returns
///
/// `true` when items were appended, or `false` when this read returned zero.
/// A zero read can mean temporary unavailability as well as EOF.
pub(super) fn read_more_impl<T>(inner: &mut dyn Input<Item = T>, buffer: &mut Buffer<T>) -> Result<bool>
where
    T: Clone + Default,
{
    read_more_limited_impl(inner, buffer, buffer.spare_capacity())
}

/// Appends at most `count` initialized items from a type-erased input.
///
/// # Type Parameters
///
/// - `T`: Item stored in the input buffer.
///
/// # Parameters
///
/// - `inner`: Input source whose items are appended to the buffer.
/// - `buffer`: Buffer receiving successfully read items.
/// - `count`: Maximum number of spare items to fill.
///
/// # Returns
///
/// `true` when items were appended, or `false` when this read returned zero.
/// A zero read can mean temporary unavailability as well as EOF.
fn read_more_limited_impl<T>(inner: &mut dyn Input<Item = T>, buffer: &mut Buffer<T>, count: usize) -> Result<bool>
where
    T: Clone + Default,
{
    debug_assert!(count <= buffer.spare_capacity());
    debug_assert!(count > 0, "buffer has no tail capacity");
    loop {
        let limit = buffer.limit();
        // SAFETY: `limit` is within `buffer`, and `count` is the remaining
        // capacity from `limit` to the end of `buffer`.
        match unsafe { inner.read_unchecked(buffer.data_mut(), limit, count) } {
            Ok(0) => return Ok(false),
            Ok(read) => {
                if let Err(error) = validate_read_count(read, count) {
                    return Err(TransferError::from_io(error, TransferProgress::AtLeast(0)));
                }
                // SAFETY: The validated count fits the spare buffer range.
                unsafe {
                    buffer.advance(read);
                }
                return Ok(true);
            }
            Err(error) if error.is_retryable_interrupted() => continue,
            Err(error) => {
                let confirmed = match error.progress() {
                    TransferProgress::Exact(confirmed) | TransferProgress::AtLeast(confirmed) if confirmed <= count => {
                        confirmed
                    }
                    _ => {
                        return Err(TransferError::from_io(
                            Error::new(ErrorKind::InvalidData, error),
                            TransferProgress::AtLeast(0),
                        ));
                    }
                };
                // SAFETY: TransferError reports a confirmed prefix within the
                // initialized spare range, which is exposed before returning.
                unsafe {
                    buffer.advance(confirmed);
                }
                return Err(error);
            }
        }
    }
}

/// Preserves unread items and appends one chunk from a type-erased input.
///
/// # Type Parameters
///
/// - `T`: Cloneable input item type.
///
/// # Parameters
///
/// - `inner`: Input that supplies the next chunk.
/// - `buffer`: Buffer whose unread items must be preserved.
///
/// # Returns
///
/// Returns `Ok(true)` when at least one item is appended, or `Ok(false)` when
/// this read returns zero. A zero read can mean temporary unavailability as
/// well as EOF.
///
/// # Errors
///
/// Returns [`ErrorKind::InvalidInput`] when the buffer is full and has no
/// consumed prefix to reclaim. Returns [`ErrorKind::InvalidData`] for an
/// invalid count reported by `inner`; other input errors, including
/// `Interrupted` errors ineligible for retry, are propagated.
pub(in crate::buffered) fn fill_more_impl<T>(inner: &mut dyn Input<Item = T>, buffer: &mut Buffer<T>) -> Result<bool>
where
    T: Clone + Default,
{
    if buffer.available() == 0 {
        buffer.clear();
    } else if buffer.spare_capacity() == 0 {
        buffer.compact();
        if buffer.spare_capacity() == 0 {
            return Err(TransferError::from_io(
                Error::new(
                    ErrorKind::InvalidInput,
                    "buffered input is full; consume buffered items before refilling",
                ),
                TransferProgress::Exact(0),
            ));
        }
    }
    read_more_impl(inner, buffer)
}

/// Refills a buffer to a requested unread item count.
///
/// # Type Parameters
///
/// - `T`: Cloneable input item type.
///
/// # Parameters
///
/// - `inner`: Input that supplies additional items.
/// - `buffer`: Buffer retaining unread items.
/// - `count`: Required unread item count.
///
/// # Returns
///
/// Returns `Ok(true)` when `count` items are available, or `Ok(false)` when a
/// refill returns zero first. A zero read can mean temporary unavailability as
/// well as EOF; any partial unread window is retained.
///
/// # Errors
///
/// Returns [`ErrorKind::InvalidInput`] when `count` exceeds the buffer
/// capacity. Returns [`ErrorKind::InvalidData`] for an invalid count reported
/// by `inner`; other input errors, including `Interrupted` errors ineligible
/// for retry, are propagated.
pub(in crate::buffered) fn fill_until_impl<T>(
    inner: &mut dyn Input<Item = T>,
    buffer: &mut Buffer<T>,
    count: usize,
) -> Result<bool>
where
    T: Clone + Default,
{
    if count > buffer.capacity() {
        return Err(TransferError::from_io(
            Error::new(
                ErrorKind::InvalidInput,
                "requested available items exceed buffered input capacity",
            ),
            TransferProgress::Exact(0),
        ));
    }
    let initial_available = buffer.available();
    while buffer.available() < count {
        let available = buffer.available();
        if available == 0 {
            buffer.clear();
        } else {
            let missing = count - available;
            if buffer.spare_capacity() < missing {
                buffer.compact();
            }
        }
        match read_more_impl(inner, buffer) {
            Ok(true) => {}
            Ok(false) => return Ok(false),
            Err(error) => {
                let progress = error.progress();
                let (confirmed, requested) = match progress {
                    TransferProgress::Exact(value) | TransferProgress::AtLeast(value) => {
                        let requested = buffer.spare_capacity().saturating_add(value);
                        (value, requested)
                    }
                };
                let added_before_failure = buffer
                    .available()
                    .saturating_sub(initial_available)
                    .saturating_sub(confirmed);
                return Err(error.with_accumulated_progress(added_before_failure, requested));
            }
        }
    }
    Ok(true)
}

/// Ensures a requested unread item count through a type-erased input.
///
/// # Type Parameters
///
/// - `T`: Cloneable input item type.
///
/// # Parameters
///
/// - `inner`: Input that supplies additional items.
/// - `buffer`: Buffer retaining unread items.
/// - `count`: Required unread item count.
///
/// # Returns
///
/// Returns `Ok(())` when `count` unread items are available.
///
/// # Errors
///
/// Returns [`ErrorKind::UnexpectedEof`] when a refill returns zero before the
/// requested count (consuming the partial unread window),
/// [`ErrorKind::InvalidInput`] when `count` exceeds the buffer capacity, or
/// [`ErrorKind::InvalidData`] for an invalid count reported by `inner`. Other
/// input errors, including `Interrupted` errors ineligible for retry, are
/// propagated.
pub(in crate::buffered) fn ensure_available_impl<T>(
    inner: &mut dyn Input<Item = T>,
    buffer: &mut Buffer<T>,
    count: usize,
) -> Result<()>
where
    T: Clone + Default,
{
    let initial_available = buffer.available();
    if fill_until_impl(inner, buffer, count)? {
        return Ok(());
    }
    let available = buffer.available();
    let added = available.saturating_sub(initial_available);
    // SAFETY: `available` is the current readable item count.
    unsafe {
        buffer.consume(available);
    }
    Err(TransferError::from_io(
        Error::new(ErrorKind::UnexpectedEof, "failed to fill whole buffer"),
        TransferProgress::Exact(added),
    ))
}

/// Reads an indexed range through a type-erased input and retained buffer.
///
/// # Type Parameters
///
/// - `T`: Cloneable input item type.
///
/// # Parameters
///
/// - `inner`: Input that supplies items when the buffer is empty.
/// - `buffer`: Buffer retaining unread items.
/// - `output`: Destination item slice.
/// - `output_index`: Starting destination index.
/// - `count`: Maximum number of items to read.
///
/// # Returns
///
/// Returns the number of items copied or read.
///
/// # Errors
///
/// Returns [`ErrorKind::InvalidData`] if `inner` reports more than `count`
/// items. Other errors are propagated from `inner`.
///
/// # Panics
///
/// Panics in debug builds if the requested output range does not fit.
///
/// # Safety
///
/// The caller must guarantee that `output_index..output_index + count` is a
/// valid range inside `output` and that the addition does not overflow.
pub(in crate::buffered) unsafe fn read_unchecked_impl<T>(
    inner: &mut dyn Input<Item = T>,
    buffer: &mut Buffer<T>,
    output: &mut [T],
    output_index: usize,
    count: usize,
) -> Result<usize>
where
    T: Clone + Default,
{
    debug_assert!(
        SliceRange::range_fits(output.len(), output_index, count),
        "unchecked read output range exceeds destination buffer"
    );
    if count == 0 {
        return Ok(0);
    }
    if buffer.available() == 0 {
        buffer.clear();
        if count >= buffer.capacity() {
            // SAFETY: Forwarded from the caller.
            let read = match unsafe { inner.read_unchecked(output, output_index, count) } {
                Ok(read) => read,
                Err(error) => {
                    return Err(error.with_accumulated_progress(0, count));
                }
            };
            if let Err(error) = validate_read_count(read, count) {
                return Err(TransferError::from_io(error, TransferProgress::AtLeast(0)));
            }
            return Ok(read);
        }
        match read_more_limited_impl(inner, buffer, count) {
            Ok(false) => return Ok(0),
            Ok(true) => {}
            Err(error) => {
                let copied = count.min(buffer.available());
                if copied != 0 {
                    // SAFETY: The confirmed initialized prefix fits the
                    // caller's requested output range.
                    unsafe {
                        buffer.copy_to(output, output_index, copied);
                    }
                }
                return Err(error);
            }
        }
    }
    let read_count = count.min(buffer.available());
    // SAFETY: The count fits the output range and readable buffer window.
    unsafe {
        buffer.copy_to(output, output_index, read_count);
    }
    Ok(read_count)
}

/// Clones the available buffered prefix into an output range.
///
/// Returns the number of cloned items. The caller must guarantee that the
/// output range contains at least `count` items after `output_index`.
///
/// # Type Parameters
///
/// - `T`: Cloneable item type stored in the buffer and output slice.
///
/// # Parameters
///
/// - `buffer`: Source of the currently available buffered prefix.
/// - `output`: Destination slice for cloned items.
/// - `output_index`: Starting index of the destination range.
/// - `count`: Maximum number of buffered items to clone.
///
/// # Panics
///
/// Panics if cloning a buffered item panics.
///
/// # Safety
///
/// `output_index..output_index + count` must be a valid range in `output`,
/// and the addition must not overflow.
unsafe fn copy_available_to_output<T>(
    buffer: &mut Buffer<T>,
    output: &mut [T],
    output_index: usize,
    count: usize,
) -> usize
where
    T: Clone + Default,
{
    let copied = count.min(buffer.available());
    if copied != 0 {
        // SAFETY: `copied` fits both the readable window and caller output.
        unsafe {
            buffer.copy_to(output, output_index, copied);
        }
    }
    copied
}

/// Reads a requested suffix directly from the wrapped input, retrying on
/// interruptions.
///
/// Returns the validated item count reported by the wrapped input. The caller
/// must guarantee that the indexed output range is valid.
///
/// # Type Parameters
///
/// - `T`: Item type transferred by the wrapped input.
///
/// # Parameters
///
/// - `inner`: Input that supplies the requested items.
/// - `output`: Destination slice for the items.
/// - `output_index`: Starting index of the destination range.
/// - `count`: Maximum number of items to read.
///
/// # Safety
///
/// `output_index..output_index + count` must be a valid range in `output`,
/// and the addition must not overflow.
unsafe fn read_direct_fully<T>(
    inner: &mut dyn Input<Item = T>,
    output: &mut [T],
    output_index: usize,
    count: usize,
) -> Result<usize> {
    loop {
        // SAFETY: Forwarded from the caller.
        match unsafe { inner.read_fully_unchecked(output, output_index, count) } {
            Ok(read) => {
                if let Err(error) = validate_read_count(read, count) {
                    return Err(TransferError::from_io(error, TransferProgress::AtLeast(0)));
                }
                return Ok(read);
            }
            Err(error) if error.is_retryable_interrupted() => continue,
            Err(error) => return Err(error.with_accumulated_progress(0, count)),
        }
    }
}

/// Reads a requested suffix through the internal buffer until zero or full.
///
/// Returns the accumulated number of items read. The caller must guarantee
/// that the indexed output range is valid.
///
/// # Type Parameters
///
/// - `T`: Cloneable item type stored in the buffer and output slice.
///
/// # Parameters
///
/// - `inner`: Input that supplies additional items.
/// - `buffer`: Temporary storage for items read from `inner`.
/// - `output`: Destination slice for the requested range.
/// - `output_index`: Starting index of the destination range.
/// - `count`: Number of additional items to read at most.
///
/// # Panics
///
/// Panics if cloning a buffered item panics.
///
/// # Safety
///
/// `output_index..output_index + count` must be a valid range in `output`,
/// and each offset added to `output_index` must remain in that range.
unsafe fn read_buffered_remainder<T>(
    inner: &mut dyn Input<Item = T>,
    buffer: &mut Buffer<T>,
    output: &mut [T],
    output_index: usize,
    count: usize,
) -> Result<usize>
where
    T: Clone + Default,
{
    let mut total = 0;
    while total < count {
        let remaining = count - total;
        // SAFETY: `total` stays below `count`, so the suffix fits caller
        // output.
        match unsafe { read_unchecked_impl(inner, buffer, output, output_index + total, remaining) } {
            Ok(0) => break,
            Ok(read) => total += read,
            Err(error) => return Err(error.with_accumulated_progress(total, remaining)),
        }
    }
    Ok(total)
}

/// Fills an indexed range through a type-erased input and retained buffer.
///
/// # Type Parameters
///
/// - `T`: Cloneable input item type.
///
/// # Parameters
///
/// - `inner`: Input that supplies items after buffered items are consumed.
/// - `buffer`: Buffer retaining unread items.
/// - `output`: Destination item slice.
/// - `output_index`: Starting destination index.
/// - `count`: Number of items requested.
///
/// # Returns
///
/// Returns the number of items read before the range filled or a refill
/// returned zero. A zero read can mean temporary unavailability as well as EOF.
///
/// # Errors
///
/// Returns [`ErrorKind::InvalidData`] if `inner` reports more items than
/// requested. Other input errors, including `Interrupted` errors ineligible
/// for retry, are propagated from `inner`.
///
/// # Panics
///
/// Panics in debug builds if the requested output range does not fit.
///
/// # Safety
///
/// The caller must guarantee that `output_index..output_index + count` is a
/// valid range inside `output` and that the addition does not overflow.
pub(in crate::buffered) unsafe fn read_fully_unchecked_impl<T>(
    inner: &mut dyn Input<Item = T>,
    buffer: &mut Buffer<T>,
    output: &mut [T],
    output_index: usize,
    count: usize,
) -> Result<usize>
where
    T: Clone + Default,
{
    debug_assert!(
        SliceRange::range_fits(output.len(), output_index, count),
        "unchecked read-fully output range exceeds destination buffer"
    );
    if count == 0 {
        return Ok(0);
    }

    // SAFETY: The caller guarantees the complete output range is valid.
    let total = unsafe { copy_available_to_output(buffer, output, output_index, count) };
    if total == count {
        return Ok(total);
    }

    let remaining = count - total;
    if remaining >= buffer.capacity() {
        buffer.clear();
        // SAFETY: The remaining suffix is inside the caller's output range.
        let read = unsafe { read_direct_fully(inner, output, output_index + total, remaining) }
            .map_err(|error| error.with_accumulated_progress(total, remaining))?;
        return Ok(total + read);
    }

    // SAFETY: The remaining suffix is inside the caller's output range.
    let read = unsafe { read_buffered_remainder(inner, buffer, output, output_index + total, remaining) }
        .map_err(|error| error.with_accumulated_progress(total, remaining))?;
    Ok(total + read)
}
