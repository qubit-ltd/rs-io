// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::any::type_name;
use std::future::Future;
use std::io::Error;
use std::io::ErrorKind;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use qubit_io::WriteFullyFuture;

use super::support_tests::BudgetWakeCounter;
use super::support_tests::CancellationOutput;
use super::support_tests::PollResult;
use super::support_tests::SafeErrorOutput;
use super::support_tests::SafeOverreportedOutput;
use super::support_tests::SafeScriptedOutput;
use super::support_tests::ScriptedOutput;
use super::support_tests::TestOutput;
use super::support_tests::assert_normalized_error;

#[test]
fn test_write_fully_future_type_is_public() {
    assert!(type_name::<WriteFullyFuture<'static, TestOutput>>().contains("WriteFullyFuture"));
}

#[test]
fn test_write_fully_future_normalizes_safe_override_would_block() {
    let mut output = SafeErrorOutput(std::io::Error::from(ErrorKind::WouldBlock));
    let input = [1_u8];
    let mut future = WriteFullyFuture::new(Pin::new(&mut output), &input);
    let mut cx = Context::from_waker(Waker::noop());
    match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => assert_eq!(ErrorKind::InvalidData, error.kind()),
        other => panic!("expected normalized error, got {other:?}"),
    }
}

#[test]
fn test_write_fully_future_preserves_progress_and_normalizes_all_errors() {
    for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let mut output = SafeScriptedOutput::new([
            PollResult::Write(1),
            PollResult::Error(Error::new(kind, "write-fully marker")),
        ]);
        let input = [1_u8, 2];
        let mut future = WriteFullyFuture::new(Pin::new(&mut output), &input);
        let mut cx = Context::from_waker(Waker::noop());
        match Future::poll(Pin::new(&mut future), &mut cx) {
            Poll::Ready(Err(error)) => {
                assert_normalized_error(&error, kind, "write-fully marker", qubit_io::TransferProgress::Exact(1))
            }
            other => panic!("expected normalized error, got {other:?}"),
        }
        assert_eq!(1, future.items_written());
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                let _ = Future::poll(Pin::new(&mut future), &mut cx);
            }))
            .is_err()
        );
        drop(future);
        assert_eq!([1], output.accepted.as_slice());
    }

    let mut output = SafeScriptedOutput::new([PollResult::Error(Error::new(
        ErrorKind::PermissionDenied,
        "write-fully payload",
    ))]);
    let input = [1_u8];
    let mut future = WriteFullyFuture::new(Pin::new(&mut output), &input);
    let mut cx = Context::from_waker(Waker::noop());
    match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => {
            assert_eq!(ErrorKind::PermissionDenied, error.kind());
            assert_eq!("write-fully payload", error.raw_io_error().unwrap().to_string());
        }
        other => panic!("expected original error, got {other:?}"),
    }
}

#[test]
fn test_write_fully_rejects_safe_overreported_count_and_preserves_valid_progress() {
    let mut output = SafeOverreportedOutput::new(1);
    let input = [1_u8, 2];
    let mut future = WriteFullyFuture::new(Pin::new(&mut output), &input);
    let mut cx = Context::from_waker(Waker::noop());

    match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => assert_eq!(ErrorKind::InvalidData, error.kind()),
        other => panic!("expected InvalidData, got {other:?}"),
    }
    assert_eq!(1, future.items_written());
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _ = Future::poll(Pin::new(&mut future), &mut cx);
        }))
        .is_err()
    );
    drop(future);
    assert_eq!([1], output.accepted.as_slice());
}

#[test]
fn test_write_fully_reports_no_progress_before_initial_overreport() {
    let mut output = SafeOverreportedOutput::new(0);
    let input = [1_u8, 2];
    let mut future = WriteFullyFuture::new(Pin::new(&mut output), &input);
    let mut cx = Context::from_waker(Waker::noop());

    match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => assert_eq!(ErrorKind::InvalidData, error.kind()),
        other => panic!("expected InvalidData, got {other:?}"),
    }
    assert_eq!(0, future.items_written());
}

#[test]
fn test_write_fully_future_completes_immediately_for_empty_input() {
    let mut output = TestOutput;
    let input: [u8; 0] = [];
    let mut future = WriteFullyFuture::new(Pin::new(&mut output), &input);
    let mut cx = Context::from_waker(Waker::noop());

    match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Ok(())) => {}
        Poll::Pending => {
            panic!("empty input should never return pending")
        }
        Poll::Ready(Err(error)) => {
            panic!("empty write_fully should not error, got: {error}")
        }
    }
}

#[test]
fn test_write_fully_future_constructs_and_reports_progress() {
    let mut output = TestOutput;
    let input = [1_u8];
    let mut future = WriteFullyFuture::new(Pin::new(&mut output), &input);
    let mut cx = Context::from_waker(Waker::noop());

    assert_eq!(0, future.items_written());
    match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Ok(())) => {}
        Poll::Ready(Err(error)) => panic!("write should not fail: {error}"),
        Poll::Pending => panic!("test output should not pend"),
    }
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _ = Future::poll(Pin::new(&mut future), &mut cx);
        }))
        .is_err()
    );
}

#[test]
fn test_write_fully_future_supports_pending_writes_before_progress() {
    let mut output = ScriptedOutput::new([PollResult::Pending, PollResult::Write(1), PollResult::Write(1)]);
    let input = [0_u8; 2];
    let mut future = WriteFullyFuture::new(Pin::new(&mut output), &input);
    let mut cx = Context::from_waker(Waker::noop());

    assert!(matches!(Future::poll(Pin::new(&mut future), &mut cx), Poll::Pending));
    assert!(matches!(
        Future::poll(Pin::new(&mut future), &mut cx),
        Poll::Ready(Ok(()))
    ));
}

#[test]
fn test_write_fully_future_constructs_and_propagates_io_error() {
    let mut output = ScriptedOutput::new([
        PollResult::Write(1),
        PollResult::Error(std::io::Error::new(ErrorKind::BrokenPipe, "pipe broken")),
    ]);
    let input = [0_u8; 3];
    let mut future = WriteFullyFuture::new(Pin::new(&mut output), &input);
    let mut cx = Context::from_waker(Waker::noop());

    match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => {
            assert_eq!(ErrorKind::BrokenPipe, error.kind());
        }
        Poll::Ready(Ok(())) => panic!("write should not suppress I/O errors"),
        Poll::Pending => panic!("scripted output should write immediately"),
    }
}

#[test]
fn test_write_fully_future_pauses_when_ready_budget_is_exhausted() {
    let mut output = ScriptedOutput::new(std::iter::repeat_with(|| PollResult::Write(1)).take(65));
    let input = [0x5A_u8; 65];
    let mut future = WriteFullyFuture::new(Pin::new(&mut output), &input);
    let counter = Arc::new(BudgetWakeCounter::default());
    let waker = Waker::from(Arc::clone(&counter));
    let mut cx = Context::from_waker(&waker);
    let before = counter.0.load_seq_cst();

    assert!(matches!(Future::poll(Pin::new(&mut future), &mut cx), Poll::Pending));
    assert_eq!(64, future.items_written());
    assert!(
        counter.0.load_seq_cst() > before,
        "budget Pending must schedule another poll"
    );
    assert!(matches!(
        Future::poll(Pin::new(&mut future), &mut cx),
        Poll::Ready(Ok(()))
    ));
    assert_eq!(65, future.items_written());
    drop(future);
    assert_eq!([0x5A; 65], output.accepted.as_slice());
}

#[test]
fn test_write_fully_future_reports_write_zero_after_progress() {
    let mut output = ScriptedOutput::new([PollResult::Write(1), PollResult::Write(0)]);
    let input = [1_u8; 2];
    let mut future = WriteFullyFuture::new(Pin::new(&mut output), &input);
    let mut cx = Context::from_waker(Waker::noop());

    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        Poll::Ready(Ok(_)) => {
            panic!("partial write should not succeed after zero-acceptance")
        }
        Poll::Pending => panic!("expected WriteZero to return ready"),
    };
    assert_eq!(ErrorKind::WriteZero, error.kind());
}

#[test]
fn test_write_fully_cancellation_resume() {
    for pending_after in [Some(2), None] {
        let expected: Vec<u8> = (0_u8..65).collect();
        let mut output = CancellationOutput {
            bytes: Vec::new(),
            pending_after,
        };
        let mut cx = Context::from_waker(Waker::noop());
        let mut future = WriteFullyFuture::new(Pin::new(&mut output), &expected);
        assert!(matches!(Future::poll(Pin::new(&mut future), &mut cx), Poll::Pending));
        let done = future.items_written();
        assert_eq!(pending_after.unwrap_or(64), done);
        drop(future);
        assert_eq!(&expected[..done], output.bytes.as_slice());
        let mut resumed = WriteFullyFuture::new(Pin::new(&mut output), &expected[done..]);
        assert!(matches!(
            Future::poll(Pin::new(&mut resumed), &mut cx),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(65, done + resumed.items_written());
        drop(resumed);
        assert_eq!(expected, output.bytes);
    }
}
