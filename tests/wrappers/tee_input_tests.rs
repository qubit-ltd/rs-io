// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Tests for [`qubit_io::TeeInput`].

use std::error::Error as StdError;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fmt::Result as FmtResult;
use std::io::Cursor;
use std::io::Error;
use std::io::ErrorKind;
use std::io::SeekFrom;

use qubit_io::Input;
use qubit_io::Output;
use qubit_io::Seekable;
use qubit_io::TeeInput;
use qubit_io::TransferError;
use qubit_io::TransferProgress;

use super::support_tests::ErrorBranch;
use super::support_tests::InputAction;
use super::support_tests::ScriptedInput;
use super::support_tests::ScriptedOutput;

fn assert_original_os_error(error: &TransferError) {
    fn find_os_error(error: &(dyn StdError + 'static)) -> Option<i32> {
        if let Some(error) = error.downcast_ref::<Error>()
            && let Some(code) = error.raw_os_error()
        {
            return Some(code);
        }
        StdError::source(error).and_then(find_os_error)
    }
    assert_eq!(Some(2), find_os_error(error));
}

#[test]
fn test_tee_input_repeated_error_retains_original_source() {
    let mut input = TeeInput::new(Cursor::new(b"abc"), ErrorBranch::os_error());
    let mut byte = [0];
    let error = input.read(&mut byte).unwrap_err();
    assert_eq!(TransferProgress::Exact(1), error.progress());
    assert_eq!(b'a', byte[0]);
    assert_original_os_error(&error);
    let rejected = input.read(&mut byte).unwrap_err();
    assert_eq!(TransferProgress::Exact(0), rejected.progress());
    assert_original_os_error(&rejected);
    assert_eq!(Some(TransferProgress::Exact(0)), error.mirrored_progress());
    let seek_error = input.seek_to(SeekFrom::Start(0)).unwrap_err();
    assert_original_os_error(seek_error.transfer_error().unwrap());
    assert_eq!(1, input.inner().position());
    assert_eq!(1, input.branch().write_calls);
    assert_eq!(0, input.branch().seek_calls);
}

#[test]
fn test_tee_input_mirrors_generic_items_and_exposes_parts() {
    let mut source = ScriptedInput::items(vec![4_u16, 6, 8]);
    source.buffered = true;
    let branch = PrefixThenErrorU16::new(1);
    let mut input = TeeInput::new(source, branch);
    let mut output = [0_u16; 2];

    assert!(input.is_buffered());
    assert_eq!(3, input.inner().remaining_len());
    assert!(input.branch().items.is_empty());
    let error = input
        .read(&mut output)
        .expect_err("short branch write is immediately reported");
    assert_eq!(TransferProgress::Exact(2), error.progress());
    assert_eq!(Some(TransferProgress::Exact(1)), error.mirrored_progress());
    assert_eq!([4, 6], output);
    assert_eq!(vec![4], input.branch().items);

    let (source, branch, error) = input.into_parts();
    assert!(error.is_some());
    assert_eq!(1, source.remaining_len());
    assert_eq!(vec![4], branch.items);
}

struct PrefixThenErrorU16 {
    items: Vec<u16>,
    accepted: usize,
}

impl PrefixThenErrorU16 {
    fn new(accepted: usize) -> Self {
        Self {
            items: Vec::new(),
            accepted,
        }
    }
}

impl Output for PrefixThenErrorU16 {
    type Item = u16;

    unsafe fn write_unchecked(&mut self, input: &[u16], index: usize, count: usize) -> qubit_io::TransferResult<usize> {
        let accepted = self.accepted.min(count);
        self.items.extend_from_slice(&input[index..index + accepted]);
        Err(TransferError::from_io(
            Error::other("branch stopped"),
            TransferProgress::Exact(accepted),
        ))
    }

    fn flush(&mut self) -> qubit_io::TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_tee_input_mutable_accessors_modify_both_paths() {
    let source = ScriptedInput::items(vec![1_u16]);
    let branch = ScriptedOutput::accepting();
    let mut input = TeeInput::new(source, branch);
    input.inner_mut().action = InputAction::Items(vec![2, 3]);
    input.branch_mut().items.push(1);
    let mut output = [0_u16; 2];

    assert_eq!(2, input.read(&mut output).expect("read should succeed"));
    assert_eq!([2, 3], output);
    assert_eq!(vec![1, 2, 3], input.branch().items);
}

#[test]
fn test_tee_input_returns_source_errors_without_writing_branch() {
    let mut input = TeeInput::new(
        ScriptedInput::<u16>::failing("source failed"),
        ScriptedOutput::accepting(),
    );
    let mut output = [0_u16; 2];
    let error = input.read(&mut output).expect_err("source error should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert!(input.branch().items.is_empty());
}

#[test]
fn test_tee_input_empty_read_does_not_touch_healthy_paths() {
    let mut input = TeeInput::new(
        ScriptedInput::<u16>::failing("empty read touched source"),
        ScriptedOutput::<u16>::failing_write("empty read touched branch"),
    );
    assert_eq!(0, input.read(&mut []).expect("empty read should succeed"));
    assert_eq!(0, input.inner().position);
    assert!(input.branch().items.is_empty());
}

#[test]
fn test_tee_input_reports_branch_error_after_source_progress() {
    let mut input = TeeInput::new(
        ScriptedInput::items(vec![1_u16, 2]),
        ScriptedOutput::failing_write("branch failed"),
    );
    let mut output = [0_u16; 2];
    let error = input
        .read(&mut output)
        .expect_err("branch failure is returned with read progress");
    assert_eq!(TransferProgress::Exact(2), error.progress());
    assert_eq!(Some(TransferProgress::Exact(0)), error.mirrored_progress());
    assert_eq!([1, 2], output);
    assert_eq!(0, input.inner().remaining_len());
    let source_position = input.inner().position;
    input.inner_mut().action = InputAction::Error("empty read touched source");
    assert_eq!(0, input.read(&mut []).expect("empty read should succeed after failure"));
    assert_eq!(source_position, input.inner().position);
    assert_eq!(
        ErrorKind::Other,
        input
            .seek_to(SeekFrom::Start(42))
            .expect_err("seek after branch failure should be rejected")
            .kind()
    );
    assert_eq!(source_position, input.inner().position);
    let rejected = input.read(&mut output).unwrap_err();
    assert_eq!(TransferProgress::Exact(0), rejected.progress());
    assert!(rejected.recovery_cause().is_some());
    assert_eq!(0, input.inner().remaining_len());
    let (_, _, error) = input.into_parts();
    assert!(error.is_some());
}

#[test]
fn test_tee_input_supports_non_copy_items() {
    let mut input = TeeInput::new(
        ScriptedInput::items(vec![String::from("one"), String::from("two")]),
        ScriptedOutput::accepting(),
    );
    let mut output = [String::new(), String::new()];
    assert_eq!(2, input.read(&mut output).expect("read should succeed"));
    assert_eq!(output, ["one", "two"]);
    assert_eq!(input.branch().items, ["one", "two"]);
}

#[test]
fn test_tee_input_read_exactly_keeps_primary_success_and_error_cause() {
    let branch = FailingCauseOutput;
    let mut input = TeeInput::new(Cursor::new(*b"abc"), branch);
    let mut bytes = [0; 3];
    let error = input
        .read_exactly(&mut bytes)
        .expect_err("branch failure must surface with source prefix");
    assert_eq!(&bytes, b"abc");
    assert_eq!(TransferProgress::Exact(3), error.progress());
    assert_eq!(Some(ErrorKind::Other), error.branch_error().map(TransferError::kind));
    assert_eq!(3, input.inner().position());
    let (_, _, error) = input.into_parts();
    let error = error.expect("latched branch error should be returned");
    assert_eq!(ErrorKind::Other, error.kind());
    assert!(StdError::source(&error).is_some());
}

struct FailingCauseOutput;

impl Output for FailingCauseOutput {
    type Item = u8;

    unsafe fn write_unchecked(
        &mut self,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> qubit_io::TransferResult<usize> {
        Err(TransferError::from_io(
            Error::other(UnderlyingCause),
            TransferProgress::Exact(0),
        ))
    }

    fn flush(&mut self) -> qubit_io::TransferResult<()> {
        Ok(())
    }
}

#[derive(Debug)]
struct UnderlyingCause;

impl Display for UnderlyingCause {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        formatter.write_str("underlying cause")
    }
}

impl StdError for UnderlyingCause {}

#[test]
fn test_tee_input_rejects_invalid_source_progress() {
    let mut input = TeeInput::new(ScriptedInput::<u16>::invalid_count(), ScriptedOutput::accepting());
    let mut output = [0_u16; 2];
    let error = input
        .read(&mut output)
        .expect_err("invalid progress should be rejected");

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert!(input.branch().items.is_empty());
}

#[test]
fn test_tee_input_forwards_seek_only_to_source() {
    let mut input = TeeInput::new(ScriptedInput::items(vec![1_u16]), ScriptedOutput::<u16>::accepting());

    assert_eq!(9, input.seek_to(SeekFrom::Start(9)).expect("seek should succeed"));
    assert_eq!(9, input.inner().position);
    assert_eq!(0, input.branch().position);
}

#[test]
fn test_tee_input_can_create_synchronized_seek_variant() {
    let mut input =
        TeeInput::with_sync_branch_seek(ScriptedInput::items(vec![1_u16]), ScriptedOutput::<u16>::accepting());

    assert_eq!(3, input.seek_to(SeekFrom::Start(3)).expect("seek should succeed"));
    assert_eq!(3, input.inner().position);
    assert_eq!(3, input.branch().position);
}

#[test]
fn test_tee_input_rejects_safe_overreported_count() {
    let mut wrapper = TeeInput::new(
        super::support_tests::SafeOverreportInput,
        super::support_tests::ScriptedOutput::<u8>::accepting(),
    );
    let mut bytes = [0_u8; 4];
    let error = unsafe { Input::read_unchecked(&mut wrapper, &mut bytes, 1, 2) }.unwrap_err();
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert!(wrapper.branch().items.is_empty());
}
