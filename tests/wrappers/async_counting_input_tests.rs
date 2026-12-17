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

use qubit_io::AsyncCountingInput;
use qubit_io::AsyncInput;
use qubit_io::TransferProgress;

use super::support_tests::NonzeroProgressErrorInput;
use super::support_tests::SafeOverreportInput;
use super::support_tests::SafeProgressThenOverreportInput;
use super::support_tests::TestStream;

#[test]
fn test_async_counting_input_starts_at_zero() {
    let input = AsyncCountingInput::new(TestStream);
    assert_eq!(0, input.items_read());
}

#[test]
fn test_async_counting_input_rejects_safe_overreported_count() {
    let mut wrapper = AsyncCountingInput::new(SafeOverreportInput);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut bytes = [0_u8; 2];
    let result = AsyncInput::poll_read(Pin::new(&mut wrapper), &mut cx, &mut bytes);
    assert!(matches!(result, Poll::Ready(Err(ref error)) if error.kind() == ErrorKind::InvalidData));
    assert_eq!(0, wrapper.items_read());
}

#[test]
fn test_async_counting_input_does_not_count_nonzero_poll_error_progress() {
    let inner = NonzeroProgressErrorInput { calls: 0 };
    let mut input = AsyncCountingInput::new(inner);
    let mut cx = Context::from_waker(Waker::noop());
    let mut bytes = [0_u8; 4];
    let error = match Pin::new(&mut input).poll_read(&mut cx, &mut bytes) {
        Poll::Ready(Err(error)) => error,
        result => panic!("expected a ready error, got {result:?}"),
    };

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::AtLeast(0), error.progress());
    assert!(error.to_string().contains("malformed single-poll read error"));
    assert_eq!(0, input.items_read());
    assert_eq!(1, input.inner().calls);

    assert!(matches!(
        Pin::new(&mut input).poll_read(&mut cx, &mut bytes),
        Poll::Ready(Err(_))
    ));
    assert_eq!(0, input.items_read());
    assert_eq!(1, input.inner().calls);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn test_async_counting_input_saturates_at_usize_max_after_boundary_crossing() {
    struct ZeroSizedInput;

    impl AsyncInput for ZeroSizedInput {
        type Item = ();

        unsafe fn poll_read_unchecked(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut [()],
            _: usize,
            count: usize,
        ) -> Poll<qubit_io::TransferResult<usize>> {
            Poll::Ready(Ok(count))
        }
    }

    let mut input = AsyncCountingInput::new(ZeroSizedInput);
    let mut cx = Context::from_waker(Waker::noop());
    let ptr = std::ptr::NonNull::<()>::dangling().as_ptr();
    // SAFETY: Zero-sized slices have no byte range; the dangling pointer is
    // non-null and correctly aligned, including at this theoretical length.
    let huge = unsafe { std::slice::from_raw_parts_mut(ptr, usize::MAX - 1) };
    assert!(matches!(Pin::new(&mut input).poll_read(&mut cx, huge), Poll::Ready(Ok(count)) if count == usize::MAX - 1));
    let two = unsafe { std::slice::from_raw_parts_mut(ptr, 2) };
    assert!(matches!(
        Pin::new(&mut input).poll_read(&mut cx, two),
        Poll::Ready(Ok(2))
    ));
    assert_eq!(u64::MAX, input.items_read());
}

#[test]
fn test_async_counting_input_preserves_short_progress_before_overreport() {
    let mut input = AsyncCountingInput::new(SafeProgressThenOverreportInput::default());
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut output = [0_u8; 2];

    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut output),
        Poll::Ready(Ok(1))
    ));
    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut output),
        Poll::Ready(Err(ref error)) if error.kind() == ErrorKind::InvalidData
    ));
    assert_eq!(1, input.items_read());
}
#[test]
fn test_async_counting_input_unchecked_contract() {
    super::support_tests::check_async_input_wrapper_contract(|kind| {
        let inner = super::support_tests::AsyncErrorInput(kind);
        qubit_io::AsyncCountingInput::new(inner)
    });
}
