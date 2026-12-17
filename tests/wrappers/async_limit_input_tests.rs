// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io::ErrorKind;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use qubit_io::AsyncInput;
use qubit_io::AsyncLimitInput;
use qubit_io::TransferProgress;

use super::support_tests::NonzeroProgressErrorInput;
use super::support_tests::TestStream;

#[test]
fn test_async_limit_input_exposes_initial_limit() {
    let input = AsyncLimitInput::new(TestStream, 7);
    assert_eq!(7, input.remaining());
}

#[test]
fn test_async_limit_input_rejects_safe_overreported_count() {
    let mut wrapper = AsyncLimitInput::new(super::support_tests::SafeOverreportInput, 1);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut bytes = [0_u8; 2];
    let result = AsyncInput::poll_read(Pin::new(&mut wrapper), &mut cx, &mut bytes);
    assert!(matches!(result, Poll::Ready(Err(ref error)) if error.kind() == ErrorKind::InvalidData));
    assert_eq!(1, wrapper.remaining());
}

#[test]
fn test_async_limit_input_preserves_limit_on_nonzero_poll_error_progress() {
    let inner = NonzeroProgressErrorInput { calls: 0 };
    let mut input = AsyncLimitInput::new(inner, 10);
    let mut cx = Context::from_waker(Waker::noop());
    let mut bytes = [0_u8; 4];
    let error = match Pin::new(&mut input).poll_read(&mut cx, &mut bytes) {
        Poll::Ready(Err(error)) => error,
        result => panic!("expected a ready error, got {result:?}"),
    };

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::AtLeast(0), error.progress());
    assert!(error.to_string().contains("malformed single-poll read error"));
    assert_eq!(10, input.remaining());
    assert_eq!(1, input.inner().calls);

    assert!(matches!(
        Pin::new(&mut input).poll_read(&mut cx, &mut bytes),
        Poll::Ready(Err(_))
    ));
    assert_eq!(10, input.remaining());
    assert_eq!(1, input.inner().calls);
}
#[test]
fn test_async_limit_input_unchecked_contract() {
    super::support_tests::check_async_input_wrapper_contract(|kind| {
        let inner = super::support_tests::AsyncErrorInput(kind);
        qubit_io::AsyncLimitInput::new(inner, 1)
    });
}

#[test]
fn test_async_limit_input_unchecked_empty_call_bypasses_recovery_latch() {
    let inner = NonzeroProgressErrorInput { calls: 0 };
    let mut input = AsyncLimitInput::new(inner, 10);
    let mut cx = Context::from_waker(Waker::noop());
    let mut bytes = [0_u8; 1];
    assert!(matches!(
        unsafe { Pin::new(&mut input).poll_read_unchecked(&mut cx, &mut bytes, 0, 1) },
        Poll::Ready(Err(_))
    ));
    assert_eq!(1, input.inner().calls);

    let result = unsafe { Pin::new(&mut input).poll_read_unchecked(&mut cx, &mut [], 0, 0) };
    assert!(matches!(result, Poll::Ready(Ok(0))));
    assert_eq!(1, input.inner().calls);

    assert!(matches!(
        unsafe { Pin::new(&mut input).poll_read_unchecked(&mut cx, &mut bytes, 0, 1) },
        Poll::Ready(Err(_))
    ));
    assert_eq!(1, input.inner().calls);
}
