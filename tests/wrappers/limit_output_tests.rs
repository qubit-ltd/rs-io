// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Tests for [`qubit_io::LimitOutput`].

use std::io::ErrorKind;

use qubit_io::LimitOutput;
use qubit_io::Output;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

use super::support_tests::SafeOverreportOutput;
use super::support_tests::ScriptedOutput;

struct PartialFailureOutput {
    requested: Vec<usize>,
    progress: TransferProgress,
}

impl Output for PartialFailureOutput {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, _input: &[u8], _index: usize, count: usize) -> TransferResult<usize> {
        self.requested.push(count);
        Err(TransferError::from_io(
            std::io::Error::new(ErrorKind::BrokenPipe, "partial write"),
            self.progress,
        ))
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_limit_output_writes_at_most_the_remaining_generic_items() {
    let mut output = LimitOutput::new(ScriptedOutput::accepting(), 2);
    output.inner_mut().buffered = true;

    assert!(output.is_buffered());
    assert_eq!(2, output.remaining());
    assert_eq!(2, output.write(&[1_u16, 2, 3]).expect("write should succeed"));
    assert_eq!(0, output.remaining());
    assert_eq!(vec![1, 2], output.inner().items);
    assert_eq!(0, output.write(&[4]).expect("limit returns zero"));
    assert_eq!(vec![1, 2], output.into_inner().items);
}

#[test]
fn test_limit_output_zero_count_does_not_call_inner_output() {
    let mut output = LimitOutput::new(ScriptedOutput::<u16>::failing_write("unused"), 1);

    assert_eq!(0, output.write(&[]).expect("empty write succeeds"));
    assert_eq!(1, output.remaining());
}

#[test]
fn test_limit_output_preserves_remaining_on_error_and_invalid_progress() {
    let mut failing = LimitOutput::new(ScriptedOutput::<u16>::failing_write("failed"), 3);
    let error = failing.write(&[1_u16, 2]).expect_err("write error should be returned");
    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(3, failing.remaining());

    let mut invalid = LimitOutput::new(ScriptedOutput::<u16>::invalid_count(), 2);
    let error = invalid
        .write(&[1_u16, 2])
        .expect_err("invalid progress should be rejected");
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(2, invalid.remaining());
}

#[test]
fn test_limit_output_forwards_flush() {
    let mut output = LimitOutput::new(ScriptedOutput::<u16>::accepting(), 2);

    output.flush().expect("flush should succeed");
    assert_eq!(1, output.inner().flush_calls);
}

#[test]
fn test_limit_output_rejects_safe_overreported_count() {
    let mut wrapper = LimitOutput::new(SafeOverreportOutput, 1);
    let error = unsafe { Output::write_unchecked(&mut wrapper, b"abcd", 0, 4) }.unwrap_err();
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(1, wrapper.remaining());
}

#[test]
fn test_limit_output_applies_confirmed_error_progress_to_remaining_limit() {
    let inner = PartialFailureOutput {
        requested: Vec::new(),
        progress: TransferProgress::Exact(3),
    };
    let mut output = LimitOutput::new(inner, 10);

    let error = output.write(b"0123456789abcdef").unwrap_err();

    assert_eq!(vec![10], output.inner().requested);
    assert_eq!(TransferProgress::Exact(3), error.progress());
    assert_eq!(7, output.remaining());
}

#[test]
fn test_limit_output_locks_after_at_least_progress_and_preserves_cause() {
    let inner = PartialFailureOutput {
        requested: Vec::new(),
        progress: TransferProgress::AtLeast(3),
    };
    let mut output = LimitOutput::new(inner, 10);

    let error = output.write(b"0123456789abcdef").unwrap_err();

    assert_eq!(TransferProgress::AtLeast(3), error.progress());
    assert_eq!(7, output.remaining());
    assert_eq!(vec![10], output.inner().requested);
    let cause = error.recovery_cause().expect("uncertain write cause");
    assert_eq!(TransferProgress::AtLeast(3), cause.progress());

    let retry = output.write(b"retry").unwrap_err();
    assert_eq!(TransferProgress::Exact(0), retry.progress());
    assert_eq!(vec![10], output.inner().requested);
}
