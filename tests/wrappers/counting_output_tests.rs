// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Tests for [`qubit_io::CountingOutput`].

use std::io::ErrorKind;
use std::io::SeekFrom;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use qubit_io::CountingOutput;
use qubit_io::Output;
use qubit_io::Seekable;

use super::support_tests::SafeOverreportOutput;
use super::support_tests::SafeProgressThenOverreportOutput;
use super::support_tests::ScriptedOutput;

struct PrefixFailureOutput(Arc<AtomicUsize>);
struct ErrorOverreportOutput;

impl Output for ErrorOverreportOutput {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, _: &[u8], _: usize, _: usize) -> qubit_io::TransferResult<usize> {
        Err(qubit_io::TransferError::from_io(
            std::io::Error::other("overreported error"),
            qubit_io::TransferProgress::AtLeast(3),
        ))
    }

    fn flush(&mut self) -> qubit_io::TransferResult<()> {
        Ok(())
    }
}

impl Output for PrefixFailureOutput {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> qubit_io::TransferResult<usize> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let accepted = count.min(2);
        assert_eq!(b"ab", &input[index..index + accepted]);
        Err(qubit_io::TransferError::from_io(
            std::io::Error::other("prefix accepted"),
            qubit_io::TransferProgress::AtLeast(accepted),
        ))
    }

    fn flush(&mut self) -> qubit_io::TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_counting_output_counts_successful_generic_items() {
    let mut output = CountingOutput::new(ScriptedOutput::accepting());
    output.inner_mut().buffered = true;

    assert!(output.is_buffered());
    assert_eq!(0, output.items_written());
    assert_eq!(2, output.write(&[13_u16, 21]).expect("write should succeed"));
    assert_eq!(2, output.items_written());
    assert_eq!(vec![13, 21], output.inner().items);
}

#[test]
fn test_counting_output_exposes_byte_count_and_inner_output() {
    let mut output = CountingOutput::new(Vec::new());
    output.inner_mut().extend_from_slice(b"x");

    assert_eq!(2, Output::write(&mut output, b"ab").expect("write succeeds"));
    assert_eq!(2, output.bytes_written());
    assert_eq!(b"xab", output.into_inner().as_slice());
}

#[test]
fn test_counting_output_preserves_count_on_write_errors_and_invalid_progress() {
    let mut failing = CountingOutput::new(ScriptedOutput::<u16>::failing_write("failed"));
    let error = failing.write(&[1_u16]).expect_err("write error should be returned");
    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(0, failing.items_written());

    let mut invalid = CountingOutput::new(ScriptedOutput::<u16>::invalid_count());
    let error = invalid
        .write(&[1_u16])
        .expect_err("invalid progress should be rejected");
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(0, invalid.items_written());
}

#[test]
fn test_counting_output_forwards_flush_and_seek_without_counting() {
    let mut output = CountingOutput::new(ScriptedOutput::<u16>::accepting());

    output.flush().expect("flush should succeed");
    assert_eq!(1, output.inner().flush_calls);
    assert_eq!(4, output.seek_to(SeekFrom::Start(4)).expect("seek should succeed"));
    assert_eq!(0, output.items_written());
    assert_eq!(4, output.inner().position);
}

#[test]
fn test_counting_output_rejects_safe_overreported_count() {
    let mut wrapper = CountingOutput::new(SafeOverreportOutput);
    let error = Output::write(&mut wrapper, b"ab").unwrap_err();
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(0, wrapper.items_written());
    let retry = Output::write(&mut wrapper, b"ab").unwrap_err();
    assert!(matches!(retry, qubit_io::TransferError::RecoveryRequired { .. }));
}

#[test]
fn test_counting_output_latches_first_failure_progress_and_cause() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut wrapper = CountingOutput::new(PrefixFailureOutput(Arc::clone(&calls)));
    let error = Output::write(&mut wrapper, b"abc").unwrap_err();
    assert_eq!(qubit_io::TransferProgress::AtLeast(2), error.progress());
    assert_eq!(2, wrapper.items_written());
    assert!(matches!(&error, qubit_io::TransferError::RecoveryRequired { cause, .. }
        if cause.progress() == qubit_io::TransferProgress::AtLeast(2)));

    let retry = Output::write(&mut wrapper, b"abc").unwrap_err();
    assert_eq!(qubit_io::TransferProgress::Exact(0), retry.progress());
    assert_eq!(2, wrapper.items_written());
    assert_eq!(1, calls.load(Ordering::SeqCst));
}

#[test]
fn test_counting_output_rejects_overreported_error_progress_without_counting() {
    let mut output = CountingOutput::new(ErrorOverreportOutput);
    let error = Output::write(&mut output, b"ab").unwrap_err();
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(qubit_io::TransferProgress::AtLeast(0), error.progress());
    assert_eq!(0, output.items_written());
}

#[cfg(target_pointer_width = "64")]
#[test]
fn test_counting_output_saturates_at_usize_max_after_boundary_crossing() {
    struct ZeroSizedOutput;

    impl Output for ZeroSizedOutput {
        type Item = ();

        unsafe fn write_unchecked(&mut self, _: &[()], _: usize, count: usize) -> qubit_io::TransferResult<usize> {
            Ok(count)
        }

        fn flush(&mut self) -> qubit_io::TransferResult<()> {
            Ok(())
        }
    }

    let mut output = CountingOutput::new(ZeroSizedOutput);
    let ptr = std::ptr::NonNull::<()>::dangling().as_ptr();
    // SAFETY: Zero-sized slices have no byte range; the dangling pointer is
    // non-null and correctly aligned, including at this theoretical length.
    let huge = unsafe { std::slice::from_raw_parts(ptr, usize::MAX - 1) };
    assert_eq!(usize::MAX - 1, output.write(huge).unwrap());
    let two = unsafe { std::slice::from_raw_parts(ptr, 2) };
    assert_eq!(2, output.write(two).unwrap());
    assert_eq!(u64::MAX, output.items_written());
}

#[test]
fn test_counting_output_preserves_short_progress_before_overreport() {
    let mut output = CountingOutput::new(SafeProgressThenOverreportOutput::default());

    assert_eq!(
        1,
        Output::write(&mut output, b"ab").expect("short write should succeed")
    );
    let error = Output::write(&mut output, b"ab").expect_err("overreport should fail");
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(1, output.items_written());
}
