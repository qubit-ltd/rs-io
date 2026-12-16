// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::VecDeque;
use std::io::Error;
use std::io::ErrorKind;

use qubit_io::Input;
use qubit_io::Output;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

enum WriteAction {
    Accept(usize),
    Overreport,
    ErrorOverreport,
    Fail(TransferProgress),
    FailInterrupted(TransferProgress),
}

struct ScriptedOutput {
    actions: VecDeque<WriteAction>,
    accepted: Vec<u8>,
}

impl ScriptedOutput {
    fn fail(
        &mut self,
        input: &[u8],
        index: usize,
        count: usize,
        progress: TransferProgress,
        kind: ErrorKind,
    ) -> TransferResult<usize> {
        let confirmed = match progress {
            TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
        };
        assert!(confirmed <= count);
        self.accepted.extend_from_slice(&input[index..index + confirmed]);
        Err(TransferError::from_io(
            Error::new(kind, "scripted write failure"),
            progress,
        ))
    }
}

impl Output for ScriptedOutput {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        match self.actions.pop_front().expect("script action") {
            WriteAction::Accept(count_to_accept) => {
                assert!(count_to_accept <= count);
                self.accepted.extend_from_slice(&input[index..index + count_to_accept]);
                Ok(count_to_accept)
            }
            WriteAction::Overreport => Ok(count + 1),
            WriteAction::ErrorOverreport => Err(TransferError::from_io(
                Error::new(ErrorKind::BrokenPipe, "scripted invalid write progress"),
                TransferProgress::Exact(count + 1),
            )),
            WriteAction::Fail(progress) => self.fail(input, index, count, progress, ErrorKind::BrokenPipe),
            WriteAction::FailInterrupted(progress) => self.fail(input, index, count, progress, ErrorKind::Interrupted),
        }
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

enum ReadAction {
    Read(usize),
    ErrorOverreport,
}

struct ScriptedInput {
    actions: VecDeque<ReadAction>,
}

impl Input for ScriptedInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, count: usize) -> TransferResult<usize> {
        match self.actions.pop_front().expect("script action") {
            ReadAction::Read(read) => {
                assert!(read <= count);
                output[index..index + read].fill(b'r');
                Ok(read)
            }
            ReadAction::ErrorOverreport => Err(TransferError::from_io(
                Error::new(ErrorKind::BrokenPipe, "scripted invalid read progress"),
                TransferProgress::AtLeast(count + 1),
            )),
        }
    }
}

#[test]
fn test_write_fully_accumulates_exact_failed_step_progress() {
    let mut output = ScriptedOutput {
        actions: VecDeque::from([WriteAction::Accept(4), WriteAction::Fail(TransferProgress::Exact(2))]),
        accepted: Vec::new(),
    };

    let error = output.write_fully(b"abcdef").unwrap_err();

    assert_eq!(output.accepted, b"abcdef");
    assert_eq!(error.progress(), TransferProgress::Exact(6));
    assert_eq!(error.kind(), ErrorKind::BrokenPipe);
    assert_eq!(error.raw_io_error().unwrap().to_string(), "scripted write failure");
}

#[test]
fn test_write_fully_preserves_uncertain_failed_step_progress() {
    let mut output = ScriptedOutput {
        actions: VecDeque::from([WriteAction::Accept(4), WriteAction::Fail(TransferProgress::AtLeast(2))]),
        accepted: Vec::new(),
    };

    let error = output.write_fully(b"abcdef").unwrap_err();

    assert_eq!(error.progress(), TransferProgress::AtLeast(6));
    assert_eq!(error.raw_io_error().unwrap().to_string(), "scripted write failure");
}

#[test]
fn test_write_fully_rejects_an_overreported_step_without_losing_prior_prefix() {
    let mut output = ScriptedOutput {
        actions: VecDeque::from([WriteAction::Accept(4), WriteAction::Overreport]),
        accepted: Vec::new(),
    };

    let error = output.write_fully(b"abcdef").unwrap_err();

    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(error.progress(), TransferProgress::AtLeast(4));
    assert_eq!(output.accepted, b"abcd");
}

#[test]
fn test_aggregate_does_not_retry_interrupted_error_with_confirmed_progress() {
    let mut output = ScriptedOutput {
        actions: VecDeque::from([WriteAction::FailInterrupted(TransferProgress::Exact(1))]),
        accepted: Vec::new(),
    };

    let error = output.write_fully(b"abc").unwrap_err();

    assert_eq!(error.kind(), ErrorKind::Interrupted);
    assert_eq!(error.progress(), TransferProgress::Exact(1));
    assert_eq!(output.accepted, b"a");
}

#[test]
fn test_read_fully_returns_eof_prefix_and_read_exactly_reports_it() {
    let mut partial = ScriptedInput {
        actions: VecDeque::from([ReadAction::Read(2), ReadAction::Read(0)]),
    };
    let mut output = [0; 4];

    assert_eq!(partial.read_fully(&mut output).unwrap(), 2);
    assert_eq!(&output[..2], b"rr");

    let mut exact = ScriptedInput {
        actions: VecDeque::from([ReadAction::Read(2), ReadAction::Read(0)]),
    };
    let error = exact.read_exactly(&mut output).unwrap_err();

    assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
    assert_eq!(error.progress(), TransferProgress::Exact(2));
    assert_eq!(&output[..2], b"rr");
}

#[test]
fn test_read_rejects_error_progress_beyond_requested_slice() {
    let mut input = ScriptedInput {
        actions: VecDeque::from([ReadAction::ErrorOverreport]),
    };
    let mut output = [0; 2];

    let error = input.read(&mut output).unwrap_err();

    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(error.progress(), TransferProgress::AtLeast(0));
}

#[test]
fn test_write_rejects_error_progress_beyond_requested_slice() {
    let mut output = ScriptedOutput {
        actions: VecDeque::from([WriteAction::ErrorOverreport]),
        accepted: Vec::new(),
    };

    let error = output.write(b"abc").unwrap_err();

    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(error.progress(), TransferProgress::AtLeast(0));
}
