// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Tests for [`qubit_io::SyncSeekTeeInput`].

use std::io::Cursor;
use std::io::ErrorKind;
use std::io::SeekFrom;

use qubit_io::Input;
use qubit_io::Output;
use qubit_io::Seekable;
use qubit_io::SyncSeekTeeInput;
use qubit_io::TransferError;
use qubit_io::TransferProgress;

use super::support_tests::ErrorBranch;
use super::support_tests::InputAction;
use super::support_tests::SafeOverreportInput;
use super::support_tests::ScriptedInput;
use super::support_tests::ScriptedOutput;
use super::support_tests::SeekFailOnceOutput;

fn assert_original_os_error(error: &TransferError) {
    fn find_os_error(error: &(dyn std::error::Error + 'static)) -> Option<i32> {
        if let Some(error) = error.downcast_ref::<std::io::Error>()
            && let Some(code) = error.raw_os_error()
        {
            return Some(code);
        }
        std::error::Error::source(error).and_then(find_os_error)
    }
    assert_eq!(Some(2), find_os_error(error));
}

#[test]
fn test_sync_seek_tee_input_repeated_error_retains_original_source() {
    let mut input = SyncSeekTeeInput::new(Cursor::new(b"abc"), ErrorBranch::os_error());
    let mut byte = [0];
    let error = input.read(&mut byte).expect_err("mirror failure must be immediate");
    assert_eq!(TransferProgress::Exact(1), error.progress());
    assert_eq!(b'a', byte[0]);
    assert_original_os_error(&error);
    let rejected = input.read(&mut byte).unwrap_err();
    assert_eq!(TransferProgress::Exact(0), rejected.progress());
    assert_original_os_error(&rejected);
    let seek_error = input.seek_to(SeekFrom::Current(0)).unwrap_err();
    assert!(seek_error.transfer_error().unwrap().recovery_cause().is_some());
    input
        .seek_to(SeekFrom::Start(0))
        .expect("absolute seek reconciles both routes");
    assert_eq!(0, input.inner().position());
    assert_eq!(1, input.branch().write_calls);
    assert_eq!(1, input.branch().seek_calls);
}

#[test]
fn test_sync_seek_tee_input_mirrors_generic_items_and_exposes_parts() {
    let mut source = ScriptedInput::items(vec![10_u16, 20]);
    source.buffered = true;
    let branch = ScriptedOutput::accepting();
    let mut input = SyncSeekTeeInput::new(source, branch);
    let mut output = [0_u16; 2];

    assert!(input.is_buffered());
    assert_eq!(2, input.read(&mut output).expect("read should succeed"));
    assert_eq!([10, 20], output);
    assert_eq!(vec![10, 20], input.branch().items);

    let (source, branch, error) = input.into_parts();
    assert!(error.is_none());
    assert_eq!(0, source.remaining_len());
    assert_eq!(vec![10, 20], branch.items);
}

#[test]
fn test_sync_seek_tee_input_mutable_accessors_modify_both_paths() {
    let mut input = SyncSeekTeeInput::new(ScriptedInput::items(vec![1_u16]), ScriptedOutput::accepting());
    input.inner_mut().action = InputAction::Items(vec![2]);
    input.branch_mut().items.push(1);
    let mut output = [0_u16; 1];

    assert_eq!(1, input.read(&mut output).expect("read should succeed"));
    assert_eq!([2], output);
    assert_eq!(vec![1, 2], input.branch().items);
}

#[test]
fn test_sync_seek_tee_input_empty_read_does_not_touch_healthy_paths() {
    let mut input = SyncSeekTeeInput::new(
        ScriptedInput::<u16>::failing("empty read touched source"),
        ScriptedOutput::<u16>::failing_write("empty read touched branch"),
    );
    assert_eq!(0, input.read(&mut []).expect("empty read should succeed"));
    assert_eq!(0, input.inner().position);
    assert_eq!(0, input.branch().position);
    assert!(input.branch().items.is_empty());
}

#[test]
fn test_sync_seek_tee_input_propagates_read_path_errors() {
    let mut source_failure = SyncSeekTeeInput::new(
        ScriptedInput::<u16>::failing("source failed"),
        ScriptedOutput::accepting(),
    );
    let mut output = [0_u16; 2];
    let error = source_failure
        .read(&mut output)
        .expect_err("source error should be returned");
    assert_eq!(ErrorKind::Other, error.kind());
    assert!(source_failure.branch().items.is_empty());

    let mut branch_failure = SyncSeekTeeInput::new(
        ScriptedInput::items(vec![1_u16, 2]),
        ScriptedOutput::failing_write("branch failed"),
    );
    let error = branch_failure
        .read(&mut output)
        .expect_err("branch error is returned immediately");
    assert_eq!(TransferProgress::Exact(2), error.progress());
    assert_eq!(Some(TransferProgress::Exact(0)), error.mirrored_progress());
    assert_eq!([1, 2], output);
    assert_eq!(0, branch_failure.inner().remaining_len());
    let source_position = branch_failure.inner().position;
    let branch_position = branch_failure.branch().position;
    branch_failure.inner_mut().action = InputAction::Error("empty read touched source");
    assert_eq!(
        0,
        branch_failure
            .read(&mut [])
            .expect("empty read should succeed after failure")
    );
    assert_eq!(source_position, branch_failure.inner().position);
    assert_eq!(branch_position, branch_failure.branch().position);
    assert_eq!(
        ErrorKind::Other,
        branch_failure
            .seek_to(SeekFrom::Current(0))
            .expect_err("seek after branch failure should be rejected")
            .kind()
    );
    assert_eq!(source_position, branch_failure.inner().position);
    assert_eq!(branch_position, branch_failure.branch().position);
    assert_eq!(
        TransferProgress::Exact(0),
        branch_failure.read(&mut output).unwrap_err().progress()
    );
    assert_eq!(0, branch_failure.inner().remaining_len());
}

#[test]
fn test_sync_seek_tee_input_preserves_read_prefix_on_mirror_error() {
    let mut input = SyncSeekTeeInput::new(Cursor::new(&b"abcd"[..]), FailingSeekableOutput);
    let mut bytes = [0; 3];
    let error = Input::read(&mut input, &mut bytes).expect_err("qubit Input exposes the mirror failure immediately");
    assert_eq!(TransferProgress::Exact(3), error.progress());
    assert_eq!(Some(TransferProgress::Exact(0)), error.mirrored_progress());
    assert_eq!(&bytes, b"abc");
    let recovery = Input::read(&mut input, &mut [0]).unwrap_err();
    assert_eq!(TransferProgress::Exact(0), recovery.progress());
    assert!(recovery.recovery_cause().is_some());
    assert_eq!(3, input.inner().position());
}

/// Fails every branch write with zero confirmed branch progress.
struct FailingSeekableOutput;

impl Output for FailingSeekableOutput {
    type Item = u8;

    unsafe fn write_unchecked(
        &mut self,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> qubit_io::TransferResult<usize> {
        Err(TransferError::from_io(
            std::io::Error::from(ErrorKind::WriteZero),
            TransferProgress::Exact(0),
        ))
    }

    fn flush(&mut self) -> qubit_io::TransferResult<()> {
        Ok(())
    }
}

impl Seekable for FailingSeekableOutput {
    type Unit = u8;

    fn seek_to(&mut self, _position: SeekFrom) -> Result<u64, qubit_io::SeekError> {
        Ok(0)
    }
}

#[test]
fn test_sync_seek_tee_input_seeks_source_then_aligns_branch() {
    let mut input = SyncSeekTeeInput::new(ScriptedInput::items(vec![1_u16]), ScriptedOutput::accepting());
    assert_eq!(5, input.seek_to(SeekFrom::Start(5)).expect("seek should succeed"));
    assert_eq!(5, input.inner().position);
    assert_eq!(5, input.branch().position);

    input.inner_mut().seek_error = Some("source seek failed");
    let error = input
        .seek_to(SeekFrom::Start(7))
        .expect_err("source seek error should be returned");
    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(qubit_io::SeekErrorStage::Primary, error.stage());
    assert_eq!(5, input.branch().position);

    input.inner_mut().seek_error = None;
    input.branch_mut().seek_error = Some("branch seek failed");
    let error = input
        .seek_to(SeekFrom::Start(9))
        .expect_err("branch seek error should be returned");
    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(qubit_io::SeekErrorStage::Branch, error.stage());
    assert_eq!(9, input.inner().position);
    assert_eq!(5, input.branch().position);
}

#[test]
fn test_sync_seek_tee_input_primary_seek_failure_does_not_probe_branch() {
    let mut primary = ScriptedInput::<u8>::items(vec![]);
    primary.seek_error = Some("source seek failed");
    let mut input = SyncSeekTeeInput::new(primary, ErrorBranch::os_error());

    let error = input
        .seek_to(SeekFrom::Start(7))
        .expect_err("source seek error should be returned");
    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(qubit_io::SeekErrorStage::Primary, error.stage());
    assert_eq!(None, error.primary_position());
    assert_eq!(None, error.branch_position());
    assert_eq!(0, input.branch().seek_calls);
    assert_eq!(0, input.branch().write_calls);

    input.inner_mut().seek_error = None;
    assert_eq!(
        7,
        input
            .seek_to(SeekFrom::Start(7))
            .expect("absolute recovery aligns both routes")
    );
    assert_eq!(7, input.inner().position);
    assert_eq!(7, input.branch().position);
}

#[test]
fn test_sync_seek_tee_input_seek_failure_recovery_contract() {
    let branch = SeekFailOnceOutput {
        inner: Cursor::new(vec![b'.'; 6]),
        fail_next_seek: true,
    };
    let mut input = SyncSeekTeeInput::new(Cursor::new(b"abcdef".to_vec()), branch);
    let error = input
        .seek_to(SeekFrom::Start(2))
        .expect_err("first branch seek should fail");
    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(Some(2), error.primary_position());
    assert_eq!(Some(0), error.branch_position());
    assert!(error.to_string().contains("branch seek failed"));
    let retained = std::error::Error::source(error.raw_io_error().expect("seek I/O cause"))
        .expect("shared seek wrapper should retain the original report");
    assert!(retained.to_string().contains("branch seek failed"));
    let original = std::error::Error::source(retained).expect("shared seek wrapper source");
    assert!(original.to_string().contains("scripted branch seek failure"));
    assert_eq!(2, input.inner().position());
    assert_eq!(0, input.branch().inner.position());
    let mut byte = [0];
    assert_eq!(
        TransferProgress::Exact(0),
        input.read(&mut byte).unwrap_err().progress()
    );
    assert_eq!(
        4,
        input.seek_to(SeekFrom::Start(4)).expect("resynchronization succeeds")
    );
    assert_eq!(4, input.inner().position());
    assert_eq!(4, input.branch().inner.position());
    input.read_exactly(&mut byte).expect("aligned read succeeds");
    assert_eq!(b"e", &byte);
    assert_eq!(5, input.inner().position());
    assert_eq!(5, input.branch().inner.position());
    assert_eq!(b"....e.", input.branch().inner.get_ref().as_slice());
}

#[test]
fn test_sync_seek_tee_input_rejects_branch_seek_position_mismatch() {
    let branch = MisreportSeekOutput {
        inner: Cursor::new(vec![b'.'; 8]),
        mismatches_remaining: 2,
    };
    let mut input = SyncSeekTeeInput::new(Cursor::new(b"abcdef".to_vec()), branch);
    let error = input.seek_to(SeekFrom::Start(4)).unwrap_err();
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(Some(4), error.primary_position());
    assert_eq!(Some(3), error.branch_position());
    assert!(error.to_string().contains("requested position 4"));
    assert!(error.to_string().contains("reached 3"));
    assert_eq!(4, input.inner().position());
    assert_eq!(3, input.branch().inner.position());
    assert_eq!(b"........", input.branch().inner.get_ref().as_slice());
    let mut bytes = [0; 1];
    assert_eq!(
        TransferProgress::Exact(0),
        input.read(&mut bytes).unwrap_err().progress()
    );
    let recovery_error = input.seek_to(SeekFrom::Start(4)).unwrap_err();
    assert_eq!(ErrorKind::InvalidData, recovery_error.kind());
    assert_eq!(Some(4), recovery_error.primary_position());
    assert_eq!(Some(3), recovery_error.branch_position());
    assert_eq!(4, input.seek_to(SeekFrom::Start(4)).unwrap());
    input.read_exactly(&mut bytes).unwrap();
    assert_eq!(b"e", &bytes);
    assert_eq!(5, input.inner().position());
    assert_eq!(5, input.branch().inner.position());
}

struct MisreportSeekOutput {
    inner: Cursor<Vec<u8>>,
    mismatches_remaining: usize,
}

impl Output for MisreportSeekOutput {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> qubit_io::TransferResult<usize> {
        unsafe { Output::write_unchecked(&mut self.inner, input, index, count) }
    }

    fn flush(&mut self) -> qubit_io::TransferResult<()> {
        Output::flush(&mut self.inner)
    }
}

impl Seekable for MisreportSeekOutput {
    type Unit = u8;

    fn seek_to(&mut self, position: SeekFrom) -> Result<u64, qubit_io::SeekError> {
        if self.mismatches_remaining > 0 && position == SeekFrom::Start(4) {
            self.mismatches_remaining -= 1;
            return self.inner.seek_to(SeekFrom::Start(3));
        }
        self.inner.seek_to(position)
    }
}

#[test]
fn test_sync_seek_tee_input_rejects_safe_overreported_count() {
    let mut wrapper = SyncSeekTeeInput::new(SafeOverreportInput, ScriptedOutput::<u8>::accepting());
    let mut bytes = [0_u8; 2];
    let error = Input::read(&mut wrapper, &mut bytes).expect_err("overreported read count should be rejected");
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert!(wrapper.branch().items.is_empty());
    let retry = Input::read(&mut wrapper, &mut bytes).expect_err("unknown primary position must stay latched");
    assert!(retry.recovery_cause().is_some());
    assert!(wrapper.branch().items.is_empty());
}
