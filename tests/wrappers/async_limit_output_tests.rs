// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io;
use std::io::ErrorKind;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use qubit_io::AsyncLimitOutput;
use qubit_io::AsyncOutput;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

use super::support_tests::NonzeroProgressErrorOutput;
use super::support_tests::SafeOverreportOutput;
use super::support_tests::TestStream;

struct ProgressErrorOutput {
    calls: usize,
    requested: Vec<usize>,
}

impl AsyncOutput for ProgressErrorOutput {
    type Item = u8;

    fn poll_write(mut self: Pin<&mut Self>, _cx: &mut Context<'_>, input: &[u8]) -> Poll<TransferResult<usize>> {
        self.calls += 1;
        self.requested.push(input.len());
        Poll::Ready(Err(TransferError::from_io(
            io::Error::new(ErrorKind::BrokenPipe, "async partial output"),
            TransferProgress::AtLeast(3),
        )))
    }

    unsafe fn poll_write_unchecked(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        self.calls += 1;
        self.requested.push(count);
        Poll::Ready(Err(TransferError::from_io(
            io::Error::new(ErrorKind::BrokenPipe, "async partial output"),
            TransferProgress::AtLeast(3),
        )))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_async_limit_output_exposes_initial_limit() {
    let output = AsyncLimitOutput::new(TestStream, 7);
    assert_eq!(7, output.remaining());
}

#[test]
fn test_async_limit_output_rejects_safe_overreported_count() {
    let mut wrapper = AsyncLimitOutput::new(SafeOverreportOutput, 1);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let result = AsyncOutput::poll_write(Pin::new(&mut wrapper), &mut cx, b"ab");
    assert!(
        matches!(result, Poll::Ready(Err(ref error)) if error.kind() == ErrorKind::InvalidData),
        "expected an InvalidData error for a safe overreported write count"
    );
    assert_eq!(1, wrapper.remaining());
}

#[test]
fn test_async_limit_output_rejects_nonzero_poll_error_progress_and_locks_limit() {
    let inner = ProgressErrorOutput {
        calls: 0,
        requested: Vec::new(),
    };
    let mut output = AsyncLimitOutput::new(inner, 10);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);

    let error = match Pin::new(&mut output).poll_write(&mut cx, b"0123456789abcdef") {
        Poll::Ready(Err(error)) => error,
        result => panic!("expected one ready error, got {result:?}"),
    };

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::AtLeast(0), error.progress());
    assert!(error.to_string().contains("async partial output"));
    assert_eq!(10, output.remaining());
    assert_eq!(1, output.inner().calls);
    assert_eq!(vec![10], output.inner().requested);

    let retry = Pin::new(&mut output).poll_write(&mut cx, b"retry");
    assert!(matches!(retry, Poll::Ready(Err(ref error)) if error.progress() == TransferProgress::Exact(0)));
    assert_eq!(1, output.inner().calls);
}
#[test]
fn test_async_limit_output_unchecked_contract() {
    super::support_tests::check_async_output_wrapper_contract(|kind| {
        let inner = super::support_tests::AsyncErrorOutput(kind);
        qubit_io::AsyncLimitOutput::new(inner, 1)
    });
}

#[test]
fn test_async_limit_output_unchecked_empty_call_bypasses_recovery_latch() {
    let inner = NonzeroProgressErrorOutput { calls: 0 };
    let mut output = AsyncLimitOutput::new(inner, 10);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(
        unsafe { Pin::new(&mut output).poll_write_unchecked(&mut cx, b"x", 0, 1) },
        Poll::Ready(Err(_))
    ));
    assert_eq!(1, output.inner().calls);

    assert!(matches!(
        unsafe { Pin::new(&mut output).poll_write_unchecked(&mut cx, &[], 0, 0) },
        Poll::Ready(Ok(0))
    ));
    assert_eq!(1, output.inner().calls);

    assert!(matches!(
        unsafe { Pin::new(&mut output).poll_write_unchecked(&mut cx, b"x", 0, 1) },
        Poll::Ready(Err(_))
    ));
    assert_eq!(1, output.inner().calls);
}
