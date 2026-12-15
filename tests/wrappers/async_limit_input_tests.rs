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
fn test_async_limit_input_unchecked_contract() {
    super::support_tests::check_async_input_wrapper_contract(|kind| {
        let inner = super::support_tests::AsyncErrorInput(kind);
        qubit_io::AsyncLimitInput::new(inner, 1)
    });
}
