// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::VecDeque;
use std::future::Future;
use std::io::Error;
use std::io::ErrorKind;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use qubit_io::AsyncInput;
use qubit_io::AsyncOutput;
use qubit_io::ReadExactFuture;
use qubit_io::ReadFullyFuture;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::WriteFullyFuture;

enum Step {
    Pending,
    Count(usize),
    Error(ErrorKind),
    ErrorProgress(ErrorKind, TransferProgress),
}

struct ScriptInput(VecDeque<Step>);

impl AsyncInput for ScriptInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        output: &mut [u8],
        index: usize,
        count: usize,
    ) -> Poll<qubit_io::TransferResult<usize>> {
        match self.0.pop_front().expect("script step") {
            Step::Pending => Poll::Pending,
            Step::Count(read) => {
                if read <= count {
                    output[index..index + read].fill(7);
                }
                Poll::Ready(Ok(read))
            }
            Step::Error(kind) => Poll::Ready(Err(TransferError::from_io(
                Error::new(kind, "scripted read failure"),
                TransferProgress::Exact(0),
            ))),
            Step::ErrorProgress(kind, progress) => Poll::Ready(Err(TransferError::from_io(
                Error::new(kind, "scripted read failure"),
                progress,
            ))),
        }
    }
}

struct ScriptOutput(VecDeque<Step>);

impl AsyncOutput for ScriptOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        count: usize,
    ) -> Poll<qubit_io::TransferResult<usize>> {
        match self.0.pop_front().expect("script step") {
            Step::Pending => Poll::Pending,
            Step::Count(written) => Poll::Ready(Ok(written.min(count))),
            Step::Error(kind) => Poll::Ready(Err(TransferError::from_io(
                Error::new(kind, "scripted write failure"),
                TransferProgress::Exact(0),
            ))),
            Step::ErrorProgress(kind, progress) => Poll::Ready(Err(TransferError::from_io(
                Error::new(kind, "scripted write failure"),
                progress,
            ))),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<qubit_io::TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_async_read_pending_keeps_future_pending_and_then_reports_zero_progress_error() {
    let mut input = ScriptInput(VecDeque::from([
        Step::Pending,
        Step::Error(ErrorKind::PermissionDenied),
    ]));
    let mut output = [0; 2];
    let mut future = ReadFullyFuture::new(Pin::new(&mut input), &mut output);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(Future::poll(Pin::new(&mut future), &mut cx), Poll::Pending));
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };
    assert_eq!(error.progress(), TransferProgress::Exact(0));
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
}

#[test]
fn test_read_fully_adds_partial_progress_before_a_later_error() {
    let mut input = ScriptInput(VecDeque::from([
        Step::Count(2),
        Step::Error(ErrorKind::PermissionDenied),
    ]));
    let mut output = [0; 4];
    let mut future = ReadFullyFuture::new(Pin::new(&mut input), &mut output);
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };
    assert_eq!(error.progress(), TransferProgress::Exact(2));
    assert_eq!(future.items_read(), 2);
}

#[test]
fn test_aggregate_read_rejects_failed_step_progress_beyond_remaining_request() {
    let mut input = ScriptInput(VecDeque::from([
        Step::Count(2),
        Step::ErrorProgress(ErrorKind::BrokenPipe, TransferProgress::Exact(3)),
    ]));
    let mut output = [0; 4];
    let mut future = ReadFullyFuture::new(Pin::new(&mut input), &mut output);
    let mut cx = Context::from_waker(Waker::noop());

    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };

    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(error.progress(), TransferProgress::AtLeast(2));
    assert_eq!(future.items_read(), 2);
}

#[test]
fn test_read_exactly_eof_reports_confirmed_prefix() {
    let mut input = ScriptInput(VecDeque::from([Step::Count(1), Step::Count(0)]));
    let mut output = [0; 3];
    let mut future = ReadExactFuture::new(Pin::new(&mut input), &mut output);
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };
    assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
    assert_eq!(error.progress(), TransferProgress::Exact(1));
}

#[test]
fn test_write_fully_preserves_partial_progress_before_error() {
    let mut output = ScriptOutput(VecDeque::from([Step::Count(3), Step::Error(ErrorKind::BrokenPipe)]));
    let input = [1, 2, 3, 4, 5];
    let mut future = WriteFullyFuture::new(Pin::new(&mut output), &input);
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };
    assert_eq!(error.progress(), TransferProgress::Exact(3));
    assert_eq!(future.items_written(), 3);
}

#[test]
fn test_async_read_rejects_overreport_with_uncertain_zero_progress() {
    let mut input = ScriptInput(VecDeque::from([Step::Count(4)]));
    let mut output = [0; 2];
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Pin::new(&mut input).poll_read(&mut cx, &mut output) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(error.progress(), TransferProgress::AtLeast(0));
}

#[test]
fn test_async_read_rejects_error_progress_under_single_poll_contract() {
    let mut input = ScriptInput(VecDeque::from([Step::ErrorProgress(
        ErrorKind::BrokenPipe,
        TransferProgress::Exact(1),
    )]));
    let mut output = [0; 2];
    let mut cx = Context::from_waker(Waker::noop());

    let error = match Pin::new(&mut input).poll_read(&mut cx, &mut output) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };

    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(error.progress(), TransferProgress::AtLeast(0));
}

#[test]
fn test_async_write_rejects_error_progress_under_single_poll_contract() {
    let mut output = ScriptOutput(VecDeque::from([Step::ErrorProgress(
        ErrorKind::BrokenPipe,
        TransferProgress::AtLeast(1),
    )]));
    let input = [1, 2];
    let mut cx = Context::from_waker(Waker::noop());

    let error = match Pin::new(&mut output).poll_write(&mut cx, &input) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };

    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(error.progress(), TransferProgress::AtLeast(0));
}
