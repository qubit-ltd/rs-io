// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::VecDeque;
use std::io::Error;
use std::io::ErrorKind;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;

use qubit_io::AsyncInput;
use qubit_io::Output;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

enum WriteStep {
    Error(TransferProgress),
    Accept,
}

struct ScriptedOutput {
    steps: VecDeque<WriteStep>,
    accepted: Vec<u8>,
    calls: usize,
}

impl Output for ScriptedOutput {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        match self.steps.pop_front().unwrap_or(WriteStep::Accept) {
            WriteStep::Error(progress) => {
                let confirmed = match progress {
                    TransferProgress::Exact(confirmed) | TransferProgress::AtLeast(confirmed) => confirmed,
                };
                self.accepted.extend_from_slice(&input[index..index + confirmed]);
                Err(TransferError::from_io(Error::from(ErrorKind::Interrupted), progress))
            }
            WriteStep::Accept => {
                self.accepted.extend_from_slice(&input[index..index + count]);
                Ok(count)
            }
        }
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_write_fully_retries_interrupted_only_with_exact_zero_progress() {
    let mut retrying = ScriptedOutput {
        steps: VecDeque::from([WriteStep::Error(TransferProgress::Exact(0)), WriteStep::Accept]),
        accepted: Vec::new(),
        calls: 0,
    };

    retrying
        .write_fully(b"ab")
        .expect("an exact zero-progress interruption can be retried");
    assert_eq!(2, retrying.calls);
    assert_eq!(b"ab", retrying.accepted.as_slice());

    for progress in [TransferProgress::Exact(1), TransferProgress::AtLeast(0)] {
        let mut output = ScriptedOutput {
            steps: VecDeque::from([WriteStep::Error(progress), WriteStep::Accept]),
            accepted: Vec::new(),
            calls: 0,
        };

        let error = output
            .write_fully(b"ab")
            .expect_err("non-exact-zero progress must not be retried");
        assert_eq!(1, output.calls);
        assert_eq!(ErrorKind::Interrupted, error.kind());
        assert_eq!(progress, error.progress());
    }
}

struct VectoredOutput(Vec<u8>);

impl Output for VectoredOutput {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, _input: &[u8], _index: usize, _count: usize) -> TransferResult<usize> {
        panic!("the test must use the vectored override")
    }

    fn write_vectored(&mut self, buffers: &[&[u8]]) -> TransferResult<usize> {
        let mut remaining = 3;
        let mut written = 0;
        for buffer in buffers {
            let count = remaining.min(buffer.len());
            self.0.extend_from_slice(&buffer[..count]);
            written += count;
            remaining -= count;
            if remaining == 0 {
                break;
            }
        }
        Ok(written)
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_vectored_output_count_tracks_concatenated_prefix_across_buffers() {
    let mut output = VectoredOutput(Vec::new());

    let count = output.write_vectored(&[b"ab", b"cd"]).unwrap();

    assert_eq!(3, count);
    assert_eq!(b"abc", output.0.as_slice());
}

struct UnknownZeroProgressInput;

impl AsyncInput for UnknownZeroProgressInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        Poll::Ready(Err(TransferError::from_io(
            Error::new(ErrorKind::PermissionDenied, "scripted unknown progress"),
            TransferProgress::AtLeast(0),
        )))
    }
}

#[test]
fn test_single_async_poll_rejects_at_least_zero_error_progress() {
    let mut input = UnknownZeroProgressInput;
    let mut output = [0];
    let mut cx = Context::from_waker(std::task::Waker::noop());

    let error = match Pin::new(&mut input).poll_read(&mut cx, &mut output) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unknown progress must be rejected immediately: {other:?}"),
    };

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::AtLeast(0), error.progress());
}
