// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Tests for [`qubit_io::TeeOutput`].

use std::error::Error;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fmt::Result as FmtResult;
use std::io;
use std::io::Cursor;
use std::io::ErrorKind;
use std::io::SeekFrom;

use qubit_io::BufferedOutput;
use qubit_io::CountingOutput;
use qubit_io::LimitOutput;
use qubit_io::Output;
use qubit_io::SeekErrorStage;
use qubit_io::Seekable;
use qubit_io::TeeOutput;
use qubit_io::TransferError;
use qubit_io::TransferProgress;

use super::support_tests::ErrorBranch;
use super::support_tests::SafeOverreportOutput;
use super::support_tests::ScriptedOutput;
use super::support_tests::SeekFailOnceOutput;

fn assert_original_os_error(error: &TransferError) {
    fn find_os_error(error: &(dyn Error + 'static)) -> Option<i32> {
        if let Some(error) = error.downcast_ref::<io::Error>()
            && let Some(code) = error.raw_os_error()
        {
            return Some(code);
        }
        Error::source(error).and_then(find_os_error)
    }
    assert_eq!(Some(2), find_os_error(error));
}

#[test]
fn test_tee_output_repeated_error_retains_original_source() {
    let mut output = TeeOutput::new(Cursor::new(Vec::new()), ErrorBranch::os_error());
    let first_error = output.write(b"abc").unwrap_err();
    assert_eq!(TransferProgress::Exact(3), first_error.progress());
    assert_original_os_error(&first_error);
    let rejected_write = output.write(b"d").unwrap_err();
    assert_eq!(TransferProgress::Exact(0), rejected_write.progress());
    assert!(rejected_write.recovery_cause().unwrap().branch_error().is_some());
    assert_original_os_error(&rejected_write);
    let rejected_flush = output.flush().unwrap_err();
    assert_eq!(TransferProgress::Exact(0), rejected_flush.progress());
    assert_original_os_error(&rejected_flush);
    let seek_error = output.seek_to(SeekFrom::Current(0)).unwrap_err();
    assert_eq!(SeekErrorStage::Drain, seek_error.stage());
    let transfer_error = seek_error.transfer_error().expect("seek must retain transfer error");
    assert_original_os_error(transfer_error);
    assert_eq!(b"abc", output.inner().get_ref().as_slice());
    assert_eq!(3, output.inner().position());
    assert_eq!(1, output.branch().write_calls);
    assert_eq!(0, output.branch().seek_calls);
}

#[test]
fn test_tee_output_shared_into_parts_retains_original_source() {
    let mut output = TeeOutput::new(Cursor::new(Vec::new()), ErrorBranch::os_error());
    let report = output.write(b"a").unwrap_err();
    let (_, _, error) = output.into_parts();
    let error = error.unwrap();
    assert_original_os_error(&report);
    assert_original_os_error(&error);
}

#[test]
fn test_tee_output_unique_into_parts_returns_original_error() {
    let mut output = TeeOutput::new(Cursor::new(Vec::new()), ErrorBranch::os_error());
    output.write(b"a").unwrap_err();
    let (_, _, error) = output.into_parts();
    assert_original_os_error(&error.unwrap());
}

#[test]
fn test_tee_output_custom_payload_survives_shared_report() {
    #[derive(Debug)]
    struct TestCause;
    impl Display for TestCause {
        fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
            f.write_str("test cause")
        }
    }
    impl Error for TestCause {}

    let branch = ErrorBranch {
        make_error: || io::Error::other(TestCause),
        write_calls: 0,
        seek_calls: 0,
        position: 0,
    };
    let mut output = TeeOutput::new(Cursor::new(Vec::new()), branch);
    let report = output.write(b"a").unwrap_err();
    fn contains_test_cause(error: &(dyn Error + 'static)) -> bool {
        if error.is::<TestCause>() {
            return true;
        }
        if let Some(io_error) = error.downcast_ref::<io::Error>()
            && io_error.get_ref().is_some_and(|cause| contains_test_cause(cause))
        {
            return true;
        }
        Error::source(error).is_some_and(contains_test_cause)
    }
    assert!(contains_test_cause(&report));
}

#[test]
fn test_tee_output_returns_both_route_errors_and_progress_immediately() {
    let primary = PrefixThenErrorOutput::new(2, "primary rejected suffix");
    let branch = PrefixThenErrorOutput::new(1, "branch rejected suffix");
    let mut output = TeeOutput::new(primary, branch);

    let error = output.write(b"ABC").expect_err("both route errors are immediate");
    assert_eq!(TransferProgress::Exact(2), error.progress());
    assert_eq!(Some(TransferProgress::Exact(1)), error.mirrored_progress());
    assert_eq!(Some(ErrorKind::Other), error.primary_error().map(TransferError::kind));
    assert_eq!(Some(ErrorKind::Other), error.branch_error().map(TransferError::kind));
    assert_eq!(b"AB", output.inner().items.as_slice());
    assert_eq!(b"A", output.branch().items.as_slice());
    let rejected = output.write(b"D").expect_err("the unresolved mirror state is latched");
    assert_eq!(TransferProgress::Exact(0), rejected.progress());
    assert!(rejected.recovery_cause().unwrap().primary_error().is_some());
    assert!(rejected.recovery_cause().unwrap().branch_error().is_some());
}

struct PrefixThenErrorOutput {
    items: Vec<u8>,
    accepted: usize,
    message: &'static str,
}

impl PrefixThenErrorOutput {
    fn new(accepted: usize, message: &'static str) -> Self {
        Self {
            items: Vec::new(),
            accepted,
            message,
        }
    }
}

impl Output for PrefixThenErrorOutput {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> qubit_io::TransferResult<usize> {
        let accepted = self.accepted.min(count);
        self.items.extend_from_slice(&input[index..index + accepted]);
        Err(TransferError::from_io(
            io::Error::other(self.message),
            TransferProgress::Exact(accepted),
        ))
    }

    fn flush(&mut self) -> qubit_io::TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_tee_output_mirrors_primary_prefix_and_exposes_parts() {
    let primary = ScriptedOutput::short(2);
    let branch = ScriptedOutput::short(1);
    let mut output = TeeOutput::new(primary, branch);

    assert!(!output.is_buffered());
    assert_eq!(2, output.write(&[7_u16, 9, 11]).expect("write should succeed"));
    assert_eq!(vec![7, 9], output.inner().items);
    assert_eq!(vec![7, 9], output.branch().items);

    let (primary, branch, error) = output.into_parts();
    assert!(error.is_none());
    assert_eq!(vec![7, 9], primary.items);
    assert_eq!(vec![7, 9], branch.items);
}

#[test]
fn test_tee_output_is_buffered_only_when_both_paths_are_buffered() {
    let mut output = TeeOutput::new(ScriptedOutput::<u16>::accepting(), ScriptedOutput::accepting());
    output.inner_mut().buffered = true;
    assert!(!output.is_buffered());
    output.branch_mut().buffered = true;
    assert!(output.is_buffered());
}

#[test]
fn test_tee_output_mutable_accessors_modify_both_paths() {
    let mut output = TeeOutput::new(ScriptedOutput::accepting(), ScriptedOutput::accepting());
    output.inner_mut().items.push(1_u16);
    output.branch_mut().items.push(2);

    assert_eq!(1, output.write(&[3]).expect("write should succeed"));
    assert_eq!(vec![1, 3], output.inner().items);
    assert_eq!(vec![2, 3], output.branch().items);
}

#[test]
fn test_tee_output_returns_primary_errors_without_writing_branch() {
    let mut output = TeeOutput::new(
        ScriptedOutput::<u16>::failing_write("primary failed"),
        ScriptedOutput::accepting(),
    );
    let error = output.write(&[1]).expect_err("primary error should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert!(output.branch().items.is_empty());

    let mut invalid = TeeOutput::new(ScriptedOutput::<u16>::invalid_count(), ScriptedOutput::accepting());
    let error = invalid.write(&[1]).expect_err("invalid progress should be rejected");
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert!(invalid.branch().items.is_empty());
}

#[test]
fn test_tee_output_empty_write_does_not_touch_healthy_paths() {
    let mut output = TeeOutput::new(
        ScriptedOutput::<u16>::failing_write("empty write touched primary"),
        ScriptedOutput::<u16>::failing_write("empty write touched branch"),
    );
    assert_eq!(0, output.write(&[]).expect("empty write should succeed"));
    assert!(output.inner().items.is_empty());
    assert!(output.branch().items.is_empty());
}

#[test]
fn test_tee_output_reports_branch_error_after_primary_progress() {
    let mut output = TeeOutput::new(
        ScriptedOutput::accepting(),
        ScriptedOutput::<u16>::failing_write("branch failed"),
    );
    let first_error = output.write(&[1_u16, 2]).unwrap_err();
    assert_eq!(TransferProgress::Exact(2), first_error.progress());
    assert_eq!(
        Some(ErrorKind::Other),
        first_error.branch_error().map(|error| error.kind())
    );
    assert_eq!(vec![1, 2], output.inner().items);
    output.inner_mut().write_error = Some("empty write touched primary");
    let primary_position = output.inner().position;
    let branch_position = output.branch().position;
    assert_eq!(0, output.write(&[]).expect("empty write should succeed after failure"));
    assert_eq!(primary_position, output.inner().position);
    assert_eq!(branch_position, output.branch().position);
    assert_eq!(
        SeekErrorStage::Drain,
        output
            .seek_to(SeekFrom::Current(42))
            .expect_err("seek after branch failure should be rejected")
            .stage()
    );
    assert_eq!(primary_position, output.inner().position);
    assert_eq!(branch_position, output.branch().position);
    let rejected_write = output.write(&[3]).unwrap_err();
    assert_eq!(TransferProgress::Exact(0), rejected_write.progress());
    assert!(rejected_write.recovery_cause().is_some());
    assert_eq!(vec![1, 2], output.inner().items);
    assert_eq!(TransferProgress::Exact(0), output.flush().unwrap_err().progress());
    assert_eq!(0, output.inner().flush_calls);
    let (_, _, error) = output.into_parts();
    assert!(error.is_some());
}

#[test]
fn test_tee_output_composes_with_counting_and_buffering() {
    let tee = TeeOutput::new(Vec::<u8>::new(), LimitOutput::new(Vec::<u8>::new(), 2));
    let mut counted = CountingOutput::new(tee);
    let error = counted
        .write(b"abc")
        .expect_err("tee reports mirror failures immediately");
    assert_eq!(3, counted.items_written());
    assert_eq!(
        Some(ErrorKind::WriteZero),
        error.branch_error().map(TransferError::kind)
    );

    let tee = TeeOutput::new(Vec::<u8>::new(), LimitOutput::new(Vec::<u8>::new(), 2));
    let mut buffered = BufferedOutput::with_capacity(tee, 4);
    buffered.write_fully(b"abc").expect("buffer should accept input");
    let mirror = buffered.flush().unwrap_err();
    assert_eq!(TransferProgress::Exact(3), mirror.progress());
    assert_eq!(Some(TransferProgress::Exact(2)), mirror.mirrored_progress());
    assert_eq!(b"abc", buffered.inner_mut().inner().as_slice());
    let recovery = buffered.flush().unwrap_err();
    assert_eq!(TransferProgress::Exact(0), recovery.progress());
    assert!(recovery.to_string().contains("transfer recovery is required"));
    let shared_cause = Error::source(&recovery)
        .and_then(Error::source)
        .expect("shared tee failure should remain in the error source chain");
    assert!(shared_cause.to_string().contains("mirrored transfer failed"));
    let mut current: Option<&(dyn Error + 'static)> = Some(&recovery);
    let mut tee_recovery = None;
    while let Some(cause) = current {
        if let Some(transfer) = cause.downcast_ref::<TransferError>()
            && transfer.mirrored_progress().is_some()
        {
            tee_recovery = Some(transfer);
        }
        current = cause.source();
    }
    assert_eq!(
        Some(TransferProgress::Exact(3)),
        tee_recovery.map(|error| error.progress())
    );
    assert!(recovery.recovery_cause().is_none());
    // The buffered wrapper drained the confirmed primary prefix once; the
    // repeated flush reports the tee latch without replaying the accepted data.
    assert_eq!(b"abc", buffered.inner_mut().inner().as_slice());
}

#[test]
fn test_tee_output_write_fully_latches_interrupted_without_retrying() {
    let mut output = TeeOutput::new(Vec::<u8>::new(), InterruptedFullyOutput);
    let error = output
        .write(b"abc")
        .expect_err("interrupted mirror failure is returned");
    assert_eq!(ErrorKind::Interrupted, error.kind());
    assert_eq!(TransferProgress::Exact(0), output.write(b"d").unwrap_err().progress());
    assert_eq!(b"abc", output.inner().as_slice());
}

#[test]
fn test_tee_output_write_fully_returns_branch_failure_immediately() {
    let mut output = TeeOutput::new(Vec::<u8>::new(), LimitOutput::new(Vec::<u8>::new(), 2));
    let error = output
        .write_fully(b"abc")
        .expect_err("mirror failure is returned immediately");
    assert_eq!(b"abc", output.inner().as_slice());
    assert_eq!(Some(TransferProgress::Exact(2)), error.mirrored_progress());
}

struct InterruptedFullyOutput;

impl Output for InterruptedFullyOutput {
    type Item = u8;

    unsafe fn write_unchecked(
        &mut self,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> qubit_io::TransferResult<usize> {
        Err(TransferError::from_io(
            io::Error::from(ErrorKind::Interrupted),
            TransferProgress::Exact(0),
        ))
    }

    fn flush(&mut self) -> qubit_io::TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_tee_output_does_not_touch_branch_after_zero_primary_progress() {
    let mut output = TeeOutput::new(
        ScriptedOutput::short(0),
        ScriptedOutput::<u16>::failing_write("must not run"),
    );

    assert_eq!(0, output.write(&[1_u16]).expect("zero write succeeds"));
    assert!(output.branch().items.is_empty());
}

#[test]
fn test_tee_output_flushes_in_primary_then_branch_order() {
    let mut success = TeeOutput::new(ScriptedOutput::<u16>::accepting(), ScriptedOutput::accepting());
    success.flush().expect("flush should succeed");
    assert_eq!(1, success.inner().flush_calls);
    assert_eq!(1, success.branch().flush_calls);

    let mut primary_failure = TeeOutput::new(
        ScriptedOutput::<u16>::failing_flush("primary flush failed"),
        ScriptedOutput::accepting(),
    );
    let error = primary_failure
        .flush()
        .expect_err("primary flush error should be returned");
    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(0, primary_failure.branch().flush_calls);

    let mut branch_failure = TeeOutput::new(
        ScriptedOutput::<u16>::accepting(),
        ScriptedOutput::failing_flush("branch flush failed"),
    );
    let error = branch_failure
        .flush()
        .expect_err("branch flush error should be returned");
    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(1, branch_failure.inner().flush_calls);
    assert_eq!(1, branch_failure.branch().flush_calls);
}

#[test]
fn test_tee_output_seeks_primary_then_aligns_branch() {
    let mut output = TeeOutput::new(ScriptedOutput::<u16>::accepting(), ScriptedOutput::accepting());
    assert_eq!(7, output.seek_to(SeekFrom::Start(7)).expect("seek should succeed"));
    assert_eq!(7, output.inner().position);
    assert_eq!(7, output.branch().position);

    output.inner_mut().seek_error = Some("primary seek failed");
    let error = output
        .seek_to(SeekFrom::Start(9))
        .expect_err("primary seek error should be returned");
    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(None, error.primary_position());
    assert_eq!(None, error.branch_position());
    assert_eq!(7, output.branch().position);

    output.inner_mut().seek_error = None;
    output.branch_mut().seek_error = Some("branch seek failed");
    let error = output
        .seek_to(SeekFrom::Start(11))
        .expect_err("branch seek error should be returned");
    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(SeekErrorStage::Branch, error.stage());
    assert_eq!(Some(11), error.primary_position());
    assert_eq!(None, error.branch_position());
    assert_eq!(11, output.inner().position);
    assert_eq!(7, output.branch().position);
}

#[test]
fn test_tee_output_primary_seek_failure_does_not_probe_branch() {
    let mut primary = ScriptedOutput::<u8>::accepting();
    primary.seek_error = Some("primary seek failed");
    let mut output = TeeOutput::new(primary, ErrorBranch::os_error());

    let error = output
        .seek_to(SeekFrom::Start(9))
        .expect_err("primary seek error should be returned");
    assert_eq!(SeekErrorStage::Primary, error.stage());
    assert_eq!(None, error.primary_position());
    assert_eq!(None, error.branch_position());
    assert_eq!(0, output.branch().seek_calls);
    assert_eq!(0, output.branch().write_calls);

    output.inner_mut().seek_error = None;
    assert_eq!(
        9,
        output
            .seek_to(SeekFrom::Start(9))
            .expect("absolute recovery aligns both routes")
    );
    assert_eq!(9, output.inner().position);
    assert_eq!(9, output.branch().position);
}

#[test]
fn test_tee_output_primary_seek_failure_preserves_nested_buffered_branch() {
    let mut pending_branch = BufferedOutput::with_capacity(ErrorBranch::os_error(), 8);
    pending_branch
        .write_fully(b"pending")
        .expect("buffer accepts pending bytes");
    let nested = TeeOutput::new(ScriptedOutput::<u8>::accepting(), pending_branch);
    let mut primary = ScriptedOutput::<u8>::accepting();
    primary.seek_error = Some("primary seek failed");
    let mut output = TeeOutput::new(primary, nested);

    let error = output
        .seek_to(SeekFrom::Start(9))
        .expect_err("primary seek error should be returned");
    assert_eq!(SeekErrorStage::Primary, error.stage());
    assert_eq!(None, error.branch_position());
    assert_eq!(0, output.branch_mut().branch_mut().inner_mut().write_calls);
    assert_eq!(0, output.branch_mut().branch_mut().inner_mut().seek_calls);

    let (_, nested, _) = output.into_parts();
    let (_, pending_branch, _) = nested.into_parts();
    let (inner, recovery) = pending_branch.into_parts();
    assert_eq!(0, inner.write_calls);
    assert_eq!(0, inner.seek_calls);
    match recovery {
        qubit_io::BufferedOutputRecovery::Pending(buffer) => assert_eq!(b"pending", buffer.readable()),
        qubit_io::BufferedOutputRecovery::Indeterminate(_) => panic!("pending bytes were not written"),
    }
}

#[test]
fn test_tee_output_seek_failure_recovery_contract() {
    let branch = SeekFailOnceOutput {
        inner: Cursor::new(vec![b'.'; 6]),
        fail_next_seek: true,
    };
    let mut output = TeeOutput::new(Cursor::new(vec![b'.'; 6]), branch);
    let error = output.seek_to(SeekFrom::Start(2)).unwrap_err();
    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(Some(2), error.primary_position());
    assert_eq!(Some(0), error.branch_position());
    assert_eq!(2, output.inner().position());
    assert_eq!(0, output.branch().inner.position());
    let rejected = output
        .write(b"x")
        .expect_err("seek mismatch latches transfer rejection");
    assert_eq!(TransferProgress::Exact(0), rejected.progress());
    assert_eq!(
        4,
        output.seek_to(SeekFrom::Start(4)).expect("resynchronization succeeds")
    );
    assert_eq!(4, output.inner().position());
    assert_eq!(4, output.branch().inner.position());
    output.write_fully(b"y").expect("aligned write succeeds");
    assert_eq!(b"....y.", output.inner().get_ref().as_slice());
    assert_eq!(b"....y.", output.branch().inner.get_ref().as_slice());
}

#[test]
fn test_tee_output_rejects_branch_seek_position_mismatch() {
    let branch = MisreportSeekOutput {
        inner: Cursor::new(vec![b'.'; 8]),
        mismatches_remaining: 2,
    };
    let mut output = TeeOutput::new(Cursor::new(vec![b'.'; 8]), branch);
    let error = output.seek_to(SeekFrom::Start(4)).unwrap_err();
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(Some(4), error.primary_position());
    assert_eq!(Some(3), error.branch_position());
    assert!(error.to_string().contains("requested position 4"));
    assert!(error.to_string().contains("reached 3"));
    assert_eq!(4, output.inner().position());
    assert_eq!(3, output.branch().inner.position());
    assert_eq!(b"........", output.branch().inner.get_ref().as_slice());
    assert_eq!(TransferProgress::Exact(0), output.write(b"x").unwrap_err().progress());
    let recovery_error = output.seek_to(SeekFrom::Start(4)).unwrap_err();
    assert_eq!(ErrorKind::InvalidData, recovery_error.kind());
    assert_eq!(Some(4), recovery_error.primary_position());
    assert_eq!(Some(3), recovery_error.branch_position());
    assert_eq!(4, output.seek_to(SeekFrom::Start(4)).unwrap());
    output.write_fully(b"y").unwrap();
    assert_eq!(5, output.inner().position());
    assert_eq!(5, output.branch().inner.position());
    assert_eq!(b"....y...", output.inner().get_ref().as_slice());
    assert_eq!(b"....y...", output.branch().inner.get_ref().as_slice());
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
fn test_tee_output_rejects_safe_overreported_count() {
    let mut wrapper = TeeOutput::new(SafeOverreportOutput, ScriptedOutput::<u8>::accepting());
    let error = unsafe { Output::write_unchecked(&mut wrapper, b"abcd", 1, 2) }.unwrap_err();
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert!(wrapper.branch().items.is_empty());
}
