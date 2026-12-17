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

use qubit_io::AsyncCountingOutput;
use qubit_io::AsyncOutput;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

use super::support_tests::SafeOverreportOutput;
use super::support_tests::SafeProgressThenOverreportOutput;
use super::support_tests::TestStream;

struct ProgressErrorOutput {
    calls: usize,
}

impl AsyncOutput for ProgressErrorOutput {
    type Item = u8;

    fn poll_write(mut self: Pin<&mut Self>, _cx: &mut Context<'_>, _input: &[u8]) -> Poll<TransferResult<usize>> {
        self.calls += 1;
        Poll::Ready(Err(TransferError::from_io(
            std::io::Error::new(ErrorKind::BrokenPipe, "async partial count output"),
            TransferProgress::AtLeast(3),
        )))
    }

    unsafe fn poll_write_unchecked(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        self.calls += 1;
        Poll::Ready(Err(TransferError::from_io(
            std::io::Error::new(ErrorKind::BrokenPipe, "async partial count output"),
            TransferProgress::Exact(3),
        )))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_async_counting_output_starts_at_zero() {
    let output = AsyncCountingOutput::new(TestStream);
    assert_eq!(0, output.items_written());
}

#[test]
fn test_async_counting_output_rejects_safe_overreported_count() {
    let mut wrapper = AsyncCountingOutput::new(SafeOverreportOutput);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let result = AsyncOutput::poll_write(Pin::new(&mut wrapper), &mut cx, b"ab");
    assert!(matches!(result, Poll::Ready(Err(ref error)) if error.kind() == ErrorKind::InvalidData));
    assert_eq!(0, wrapper.items_written());
}

#[cfg(target_pointer_width = "64")]
#[test]
fn test_async_counting_output_saturates_at_usize_max_after_boundary_crossing() {
    struct ZeroSizedOutput;

    impl AsyncOutput for ZeroSizedOutput {
        type Item = ();

        unsafe fn poll_write_unchecked(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &[()],
            _: usize,
            count: usize,
        ) -> Poll<TransferResult<usize>> {
            Poll::Ready(Ok(count))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
            Poll::Ready(Ok(()))
        }
    }

    let mut output = AsyncCountingOutput::new(ZeroSizedOutput);
    let mut cx = Context::from_waker(Waker::noop());
    let ptr = std::ptr::NonNull::<()>::dangling().as_ptr();
    // SAFETY: Zero-sized slices have no byte range; the dangling pointer is
    // non-null and correctly aligned, including at this theoretical length.
    let huge = unsafe { std::slice::from_raw_parts(ptr, usize::MAX - 1) };
    assert!(
        matches!(Pin::new(&mut output).poll_write(&mut cx, huge), Poll::Ready(Ok(count)) if count == usize::MAX - 1)
    );
    let two = unsafe { std::slice::from_raw_parts(ptr, 2) };
    assert!(matches!(
        Pin::new(&mut output).poll_write(&mut cx, two),
        Poll::Ready(Ok(2))
    ));
    assert_eq!(u64::MAX, output.items_written());
}

#[test]
fn test_async_counting_output_preserves_short_progress_before_overreport() {
    let mut output = AsyncCountingOutput::new(SafeProgressThenOverreportOutput::default());
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);

    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, b"ab"),
        Poll::Ready(Ok(1))
    ));
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, b"ab"),
        Poll::Ready(Err(ref error)) if error.kind() == ErrorKind::InvalidData
    ));
    assert_eq!(1, output.items_written());
}

#[test]
fn test_async_counting_output_rejects_nonzero_poll_error_progress() {
    let mut output = AsyncCountingOutput::new(ProgressErrorOutput { calls: 0 });
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);

    let error = match Pin::new(&mut output).poll_write(&mut cx, b"0123456789abcdef") {
        Poll::Ready(Err(error)) => error,
        result => panic!("expected one ready error, got {result:?}"),
    };

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::AtLeast(0), error.progress());
    assert!(error.to_string().contains("async partial count output"));
    assert_eq!(0, output.items_written());
    assert_eq!(1, output.inner().calls);
}

#[test]
fn test_async_counting_output_unchecked_contract() {
    super::support_tests::check_async_output_wrapper_contract(|kind| {
        let inner = super::support_tests::AsyncErrorOutput(kind);
        qubit_io::AsyncCountingOutput::new(inner)
    });
}
