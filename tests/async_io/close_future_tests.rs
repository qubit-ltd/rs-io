// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::future::Future;
use std::io::ErrorKind;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use qubit_io::AsyncClose;
use qubit_io::AsyncOutput;
use qubit_io::CloseFuture;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

use super::support_tests::DrainPoll;
use super::support_tests::DrainTrackingOutput;
use super::support_tests::ForbiddenErrorOutput;
use super::support_tests::TestOutput;

#[test]
fn test_close_future_type_is_public_and_panics_after_completion() {
    let mut output = TestOutput;
    let mut future = CloseFuture::new(Pin::new(&mut output));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(Future::poll(Pin::new(&mut future), &mut cx).is_ready());

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = Future::poll(Pin::new(&mut future), &mut cx);
    }));
    assert!(result.is_err());
}

#[test]
fn test_close_future_rejects_forbidden_error_kinds() {
    for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let mut output = ForbiddenErrorOutput::new(kind);
        let mut future = CloseFuture::new(Pin::new(&mut output));
        let mut cx = Context::from_waker(Waker::noop());

        let error = match Future::poll(Pin::new(&mut future), &mut cx) {
            Poll::Ready(Err(error)) => error,
            result => {
                panic!("forbidden close error should be ready: {result:?}")
            }
        };

        assert_eq!(ErrorKind::InvalidData, error.kind());
        assert_eq!(qubit_io::TransferProgress::Exact(0), error.progress());
        let normalized = error.raw_io_error().unwrap();
        assert_eq!(ErrorKind::InvalidData, normalized.kind());
        assert!(normalized.to_string().contains("forbidden close error"));
        assert!(
            normalized
                .get_ref()
                .is_some_and(|source| source.to_string().contains("forbidden close error"))
        );
    }
}

#[test]
fn test_close_future_preserves_close_stage_progress_after_pending_drain() {
    let mut output = DrainTrackingOutput::new(
        [DrainPoll::Pending(2), DrainPoll::Ready(3)],
        None,
        Some(std::io::Error::new(ErrorKind::PermissionDenied, "close failed")),
    );
    let mut future = CloseFuture::new(Pin::new(&mut output));
    let mut cx = Context::from_waker(Waker::noop());

    assert!(matches!(Future::poll(Pin::new(&mut future), &mut cx), Poll::Pending));
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected close result: {other:?}"),
    };

    assert!(matches!(error, TransferError::Io { .. }));
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    assert_eq!(error.progress(), TransferProgress::Exact(0));
    let (delivered, close_error) = error.close_details().expect("close details");
    assert_eq!(TransferProgress::Exact(5), delivered);
    assert_eq!(TransferProgress::Exact(0), close_error.progress());
    assert_eq!(ErrorKind::PermissionDenied, close_error.kind());
    assert_eq!("close failed", close_error.raw_io_error().unwrap().to_string());
}

#[test]
fn test_close_future_retains_drain_progress_when_close_fails_in_same_poll() {
    let mut output = DrainTrackingOutput::new(
        [DrainPoll::Ready(3)],
        None,
        Some(std::io::Error::new(ErrorKind::PermissionDenied, "close failed")),
    );
    let mut future = CloseFuture::new(Pin::new(&mut output));
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected close result: {other:?}"),
    };

    assert_eq!(TransferProgress::Exact(0), error.progress());
    let (delivered, close_error) = error.close_details().expect("close details");
    assert_eq!(TransferProgress::Exact(3), delivered);
    assert_eq!(ErrorKind::PermissionDenied, close_error.kind());
    assert_eq!("close failed", close_error.raw_io_error().unwrap().to_string());
}

#[test]
fn test_close_future_restart_starts_a_fresh_delivery_count() {
    let mut output = DrainTrackingOutput::new(
        [
            DrainPoll::Pending(2),
            DrainPoll::Error(3, std::io::Error::new(ErrorKind::BrokenPipe, "drain failed")),
        ],
        None,
        None,
    );
    let mut first = CloseFuture::new(Pin::new(&mut output));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(Future::poll(Pin::new(&mut first), &mut cx), Poll::Pending));
    drop(first);

    let mut restarted = CloseFuture::new(Pin::new(&mut output));
    let error = match Future::poll(Pin::new(&mut restarted), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected restarted close result: {other:?}"),
    };

    assert!(matches!(error, TransferError::Drain { .. }));
    assert_eq!(error.progress(), TransferProgress::Exact(3));
    assert!(error.close_details().is_none());
}

#[test]
fn test_close_future_preserves_unknown_close_effect_progress() {
    struct InvalidCloseOutput;

    impl AsyncOutput for InvalidCloseOutput {
        type Item = u8;

        unsafe fn poll_write_unchecked(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _input: &[u8],
            _index: usize,
            _count: usize,
        ) -> Poll<TransferResult<usize>> {
            unreachable!("the close future only polls close")
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_drain_buffer(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            delivered: &mut usize,
        ) -> Poll<TransferResult<()>> {
            *delivered += 2;
            Poll::Ready(Ok(()))
        }
    }

    impl AsyncClose for InvalidCloseOutput {
        fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
            Poll::Ready(Err(TransferError::from_io(
                std::io::Error::other("invalid close progress"),
                TransferProgress::AtLeast(0),
            )))
        }
    }

    let mut output = InvalidCloseOutput;
    let mut future = CloseFuture::new(Pin::new(&mut output));
    let mut cx = Context::from_waker(Waker::noop());

    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("invalid close report should fail: {other:?}"),
    };

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::AtLeast(0), error.progress());
    let (delivered, close_error) = error.close_details().expect("typed close details");
    assert_eq!(TransferProgress::Exact(2), delivered);
    assert_eq!(TransferProgress::AtLeast(0), close_error.progress());
    assert_eq!(ErrorKind::InvalidData, close_error.kind());
}
