// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Tests for [`qubit_io::CountingInput`].

use std::io::Cursor;
use std::io::ErrorKind;
use std::io::SeekFrom;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use qubit_io::CountingInput;
use qubit_io::Input;
use qubit_io::Seekable;

use super::support_tests::ScriptedInput;

struct PrefixFailureInput(Arc<AtomicUsize>);
struct ErrorOverreportInput;

impl Input for ErrorOverreportInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, _: &mut [u8], _: usize, _: usize) -> qubit_io::TransferResult<usize> {
        Err(qubit_io::TransferError::from_io(
            std::io::Error::other("overreported error"),
            qubit_io::TransferProgress::AtLeast(3),
        ))
    }
}

impl Input for PrefixFailureInput {
    type Item = u8;

    unsafe fn read_unchecked(
        &mut self,
        output: &mut [u8],
        index: usize,
        count: usize,
    ) -> qubit_io::TransferResult<usize> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let accepted = count.min(2);
        output[index..index + accepted].copy_from_slice(b"ab");
        Err(qubit_io::TransferError::from_io(
            std::io::Error::other("prefix read"),
            qubit_io::TransferProgress::AtLeast(accepted),
        ))
    }
}

#[test]
fn test_counting_input_counts_successful_generic_items() {
    let mut input = CountingInput::new(ScriptedInput::items(vec![3_u16, 5, 8]));
    input.inner_mut().buffered = true;
    let mut output = [0_u16; 2];

    assert!(input.is_buffered());
    assert_eq!(0, input.items_read());
    assert_eq!(2, input.read(&mut output).expect("read should succeed"));
    assert_eq!([3, 5], output);
    assert_eq!(2, input.items_read());
    assert_eq!(1, input.inner().remaining_len());
}

#[test]
fn test_counting_input_exposes_byte_count_and_inner_input() {
    let mut input = CountingInput::new(Cursor::new(b"abc".to_vec()));
    input.inner_mut().set_position(1);
    let mut output = [0_u8; 4];

    assert_eq!(2, input.read(&mut output).expect("read should succeed"));
    assert_eq!(b"bc", &output[..2]);
    assert_eq!(2, input.bytes_read());
    assert_eq!(3, input.into_inner().position());
}

#[test]
fn test_counting_input_preserves_count_on_read_errors_and_invalid_progress() {
    let mut failing = CountingInput::new(ScriptedInput::<u16>::failing("read failed"));
    let mut output = [0_u16; 2];
    let error = failing.read(&mut output).expect_err("read error should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(0, failing.items_read());

    let mut invalid = CountingInput::new(ScriptedInput::<u16>::invalid_count());
    let error = invalid
        .read(&mut output)
        .expect_err("invalid progress should be rejected");

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(0, invalid.items_read());
}

#[test]
fn test_counting_input_forwards_seek_without_changing_count() {
    let mut input = CountingInput::new(ScriptedInput::items(vec![1_u16]));

    assert_eq!(7, input.seek_to(SeekFrom::Start(7)).expect("seek should succeed"));
    assert_eq!(0, input.items_read());
    assert_eq!(7, input.inner().position);
}

#[test]
fn test_counting_input_rejects_safe_overreported_count() {
    let mut wrapper = qubit_io::CountingInput::new(super::support_tests::SafeOverreportInput);
    let mut bytes = [0_u8; 2];
    let error = qubit_io::Input::read(&mut wrapper, &mut bytes).unwrap_err();
    assert_eq!(std::io::ErrorKind::InvalidData, error.kind());
    assert_eq!(0, wrapper.items_read());
    let retry = qubit_io::Input::read(&mut wrapper, &mut bytes).unwrap_err();
    assert!(matches!(retry, qubit_io::TransferError::RecoveryRequired { .. }));
}

#[test]
fn test_counting_input_latches_first_failure_progress_and_cause() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut wrapper = CountingInput::new(PrefixFailureInput(Arc::clone(&calls)));
    let mut bytes = [0; 3];
    let error = Input::read(&mut wrapper, &mut bytes).unwrap_err();
    assert_eq!(&b"ab"[..], &bytes[..2]);
    assert_eq!(qubit_io::TransferProgress::AtLeast(2), error.progress());
    assert_eq!(2, wrapper.items_read());
    assert!(matches!(&error, qubit_io::TransferError::RecoveryRequired { cause, .. }
        if cause.progress() == qubit_io::TransferProgress::AtLeast(2)));

    let retry = Input::read(&mut wrapper, &mut bytes).unwrap_err();
    assert_eq!(qubit_io::TransferProgress::Exact(0), retry.progress());
    assert_eq!(2, wrapper.items_read());
    assert_eq!(1, calls.load(Ordering::SeqCst));
}

#[test]
fn test_counting_input_rejects_overreported_error_progress_without_counting() {
    let mut input = CountingInput::new(ErrorOverreportInput);
    let error = Input::read(&mut input, &mut [0; 2]).unwrap_err();
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(qubit_io::TransferProgress::AtLeast(0), error.progress());
    assert_eq!(0, input.items_read());
}

#[cfg(target_pointer_width = "64")]
#[test]
fn test_counting_input_saturates_at_usize_max_after_boundary_crossing() {
    struct ZeroSizedInput;

    impl Input for ZeroSizedInput {
        type Item = ();

        unsafe fn read_unchecked(&mut self, _: &mut [()], _: usize, count: usize) -> qubit_io::TransferResult<usize> {
            Ok(count)
        }
    }

    let mut input = CountingInput::new(ZeroSizedInput);
    let ptr = std::ptr::NonNull::<()>::dangling().as_ptr();
    // SAFETY: Zero-sized slices have no byte range; the dangling pointer is
    // non-null and correctly aligned, including at this theoretical length.
    let huge = unsafe { std::slice::from_raw_parts_mut(ptr, usize::MAX - 1) };
    assert_eq!(usize::MAX - 1, input.read(huge).unwrap());
    let two = unsafe { std::slice::from_raw_parts_mut(ptr, 2) };
    assert_eq!(2, input.read(two).unwrap());
    assert_eq!(u64::MAX, input.items_read());
}

#[test]
fn test_counting_input_preserves_short_progress_before_overreport() {
    let mut input = CountingInput::new(super::support_tests::SafeProgressThenOverreportInput::default());
    let mut output = [0_u8; 2];

    assert_eq!(1, input.read(&mut output).expect("short read should succeed"));
    let error = input.read(&mut output).expect_err("overreport should fail");
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(1, input.items_read());
}
