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
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use qubit_io::AsyncBufferedInput;
use qubit_io::AsyncClose;
use qubit_io::AsyncInput;
use qubit_io::AsyncOutput;
use qubit_io::ReadExactFuture;
use qubit_io::ReadFullyFuture;
use qubit_io::ReadFuture;
use qubit_io::FlushFuture;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::WriteFullyFuture;
use qubit_io::WriteFuture;

enum Step {
    Pending,
    Count(usize),
    Error(ErrorKind),
    ErrorProgress(ErrorKind, TransferProgress),
    RawError(Error),
    TransferError(TransferError),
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
            Step::ErrorProgress(kind, progress) => {
                let confirmed = match progress {
                    TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
                };
                if confirmed <= count {
                    output[index..index + confirmed].fill(7);
                }
                Poll::Ready(Err(TransferError::from_io(
                    Error::new(kind, "scripted read failure"),
                    progress,
                )))
            }
            Step::RawError(error) => Poll::Ready(Err(TransferError::from_io(
                error,
                TransferProgress::Exact(0),
            ))),
            Step::TransferError(error) => Poll::Ready(Err(error)),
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
            Step::RawError(error) => Poll::Ready(Err(TransferError::from_io(
                error,
                TransferProgress::Exact(0),
            ))),
            Step::TransferError(error) => Poll::Ready(Err(error)),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<qubit_io::TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[derive(Debug)]
struct IdentityPayload(Arc<()>);

impl std::fmt::Display for IdentityPayload {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("identity payload")
    }
}

impl std::error::Error for IdentityPayload {}

struct FlushErrorOutput(Option<Error>);

impl AsyncOutput for FlushErrorOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &[u8],
        _: usize,
        _: usize,
    ) -> Poll<qubit_io::TransferResult<usize>> {
        unreachable!("flush-only fixture")
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<qubit_io::TransferResult<()>> {
        Poll::Ready(Err(TransferError::flush(
            self.get_mut().0.take().expect("one flush poll"),
            TransferProgress::Exact(0),
        )))
    }
}

#[test]
fn test_async_flush_normalization_preserves_forbidden_raw_leaf() {
    let mut output = FlushErrorOutput(Some(Error::new(ErrorKind::WouldBlock, "flush leaf")));
    let mut future = FlushFuture::new(Pin::new(&mut output));
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };

    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(error.progress(), TransferProgress::Exact(0));
    assert_eq!(
        error.raw_io_error().expect("flush retains its raw leaf").kind(),
        ErrorKind::WouldBlock
    );
    assert!(error_chain_contains(&error, "flush leaf"));
}

#[test]
fn test_async_forbidden_kind_normalization_preserves_raw_leaf_and_source() {
    for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let identity = Arc::new(());
        let error = Error::new(kind, IdentityPayload(Arc::clone(&identity)));
        let mut input = ScriptInput(VecDeque::from([Step::RawError(error)]));
        let mut output = [0; 1];
        let mut future = ReadFuture::new(Pin::new(&mut input), &mut output);
        let mut cx = Context::from_waker(Waker::noop());
        let error = match Future::poll(Pin::new(&mut future), &mut cx) {
            Poll::Ready(Err(error)) => error,
            other => panic!("unexpected result: {other:?}"),
        };

        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert_eq!(error.progress(), TransferProgress::Exact(0));
        let raw = error.raw_io_error().expect("normalized error retains raw I/O leaf");
        assert_eq!(raw.kind(), kind);
        let payload = raw
            .get_ref()
            .and_then(|source| source.downcast_ref::<IdentityPayload>())
            .expect("raw error retains custom payload");
        assert!(Arc::ptr_eq(&identity, &payload.0));
        assert!(std::error::Error::source(raw).is_none());
    }
}

#[cfg(unix)]
#[test]
fn test_async_interrupted_system_error_preserves_raw_os_code() {
    let error = Error::from_raw_os_error(4);
    assert_eq!(error.kind(), ErrorKind::Interrupted, "fixture must be EINTR");
    let mut input = ScriptInput(VecDeque::from([Step::RawError(error)]));
    let mut output = [0; 1];
    let mut future = ReadFuture::new(Pin::new(&mut input), &mut output);
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };

    let raw = error.raw_io_error().expect("normalized error retains system error");
    assert_eq!(raw.kind(), ErrorKind::Interrupted);
    assert_eq!(raw.raw_os_error(), Some(4));
}

#[test]
fn test_async_mirror_keeps_normalized_primary_and_branch_raw_leaves_queryable() {
    let primary = TransferError::from_io(
        Error::new(ErrorKind::WouldBlock, "primary forbidden error"),
        TransferProgress::Exact(0),
    );
    let branch = TransferError::from_io(
        Error::new(ErrorKind::BrokenPipe, "branch error"),
        TransferProgress::Exact(0),
    );
    let mirror = TransferError::mirror(
        Some(primary),
        Some(branch),
        TransferProgress::Exact(0),
        TransferProgress::Exact(0),
    )
    .expect("mirror has both causes");
    let mut input = ScriptInput(VecDeque::from([Step::TransferError(mirror)]));
    let mut output = [0; 1];
    let mut future = ReadFuture::new(Pin::new(&mut input), &mut output);
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };

    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert_eq!(error.progress(), TransferProgress::Exact(0));
    assert_eq!(
        error.raw_io_error().expect("primary mirror leaf").kind(),
        ErrorKind::WouldBlock
    );
    assert_eq!(
        error
            .branch_error()
            .and_then(TransferError::raw_io_error)
            .expect("branch mirror leaf")
            .kind(),
        ErrorKind::BrokenPipe
    );
}

impl AsyncClose for ScriptOutput {
    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<qubit_io::TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

struct RecoveryInput(ErrorKind);

impl AsyncInput for RecoveryInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> Poll<qubit_io::TransferResult<usize>> {
        let kind = self.get_mut().0;
        let cause = TransferError::from_io(
            Error::new(kind, "recognizable recovery source"),
            TransferProgress::Exact(0),
        );
        Poll::Ready(Err(TransferError::RecoveryRequired {
            cause: Arc::new(cause),
            progress: TransferProgress::Exact(0),
        }))
    }
}

struct RecoveryOutput(ErrorKind);

impl AsyncOutput for RecoveryOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<qubit_io::TransferResult<usize>> {
        let kind = self.get_mut().0;
        let cause = TransferError::from_io(
            Error::new(kind, "recognizable recovery source"),
            TransferProgress::Exact(0),
        );
        Poll::Ready(Err(TransferError::RecoveryRequired {
            cause: Arc::new(cause),
            progress: TransferProgress::Exact(0),
        }))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<qubit_io::TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncClose for RecoveryOutput {
    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<qubit_io::TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

struct SafeOverrideInput;

impl AsyncInput for SafeOverrideInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> Poll<qubit_io::TransferResult<usize>> {
        unreachable!("the safe poll method is overridden")
    }

    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
    ) -> Poll<qubit_io::TransferResult<usize>> {
        Poll::Ready(Err(TransferError::from_io(
            Error::new(ErrorKind::BrokenPipe, "safe override read failure"),
            TransferProgress::Exact(1),
        )))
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

fn error_chain_contains(error: &(dyn std::error::Error + 'static), message: &str) -> bool {
    let mut current = Some(error);
    while let Some(cause) = current {
        if cause.to_string().contains(message) {
            return true;
        }
        current = cause.source();
    }
    false
}

fn assert_recovery_error(error: &TransferError, expected: ErrorKind) {
    assert_eq!(error.kind(), expected);
    assert_eq!(error.progress(), TransferProgress::Exact(0));
    assert!(matches!(error, TransferError::RecoveryRequired { .. }));
    assert!(error_chain_contains(error, "recognizable recovery source"));
}

#[test]
fn test_async_recovery_read_normalizes_forbidden_cause_kinds_at_safe_and_future_boundaries() {
    for kind in [ErrorKind::Interrupted, ErrorKind::WouldBlock] {
        let mut input = RecoveryInput(kind);
        let mut bytes = [0; 1];
        let mut cx = Context::from_waker(Waker::noop());
        let error = match Pin::new(&mut input).poll_read(&mut cx, &mut bytes) {
            Poll::Ready(Err(error)) => error,
            other => panic!("unexpected result: {other:?}"),
        };
        assert_recovery_error(&error, ErrorKind::InvalidData);
        assert_eq!(error.raw_io_error().expect("shared cause exposes raw leaf").kind(), kind);

        let mut input = RecoveryInput(kind);
        let mut bytes = [0; 1];
        let mut future = ReadFuture::new(Pin::new(&mut input), &mut bytes);
        let error = match Future::poll(Pin::new(&mut future), &mut cx) {
            Poll::Ready(Err(error)) => error,
            other => panic!("unexpected result: {other:?}"),
        };
        assert_recovery_error(&error, ErrorKind::InvalidData);
    }
}

#[test]
fn test_async_recovery_write_normalizes_forbidden_cause_kinds_at_safe_and_future_boundaries() {
    for kind in [ErrorKind::Interrupted, ErrorKind::WouldBlock] {
        let mut output = RecoveryOutput(kind);
        let mut cx = Context::from_waker(Waker::noop());
        let error = match Pin::new(&mut output).poll_write(&mut cx, b"x") {
            Poll::Ready(Err(error)) => error,
            other => panic!("unexpected result: {other:?}"),
        };
        assert_recovery_error(&error, ErrorKind::InvalidData);

        let mut output = RecoveryOutput(kind);
        let mut future = WriteFuture::new(Pin::new(&mut output), b"x");
        let error = match Future::poll(Pin::new(&mut future), &mut cx) {
            Poll::Ready(Err(error)) => error,
            other => panic!("unexpected result: {other:?}"),
        };
        assert_recovery_error(&error, ErrorKind::InvalidData);
    }
}

#[test]
fn test_async_recovery_keeps_ordinary_broken_pipe_kind_and_cause() {
    let mut input = RecoveryInput(ErrorKind::BrokenPipe);
    let mut bytes = [0; 1];
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Pin::new(&mut input).poll_read(&mut cx, &mut bytes) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };
    assert_recovery_error(&error, ErrorKind::BrokenPipe);

    let mut output = RecoveryOutput(ErrorKind::BrokenPipe);
    let error = match Pin::new(&mut output).poll_write(&mut cx, b"x") {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };
    assert_recovery_error(&error, ErrorKind::BrokenPipe);

    let mut input = RecoveryInput(ErrorKind::BrokenPipe);
    let mut bytes = [0; 1];
    let mut future = ReadFuture::new(Pin::new(&mut input), &mut bytes);
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };
    assert_recovery_error(&error, ErrorKind::BrokenPipe);

    let mut output = RecoveryOutput(ErrorKind::BrokenPipe);
    let mut future = WriteFuture::new(Pin::new(&mut output), b"x");
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };
    assert_recovery_error(&error, ErrorKind::BrokenPipe);
}

#[test]
fn test_single_poll_normalization_keeps_the_original_fault_traceable() {
    let mut input = ScriptInput(VecDeque::from([Step::ErrorProgress(
        ErrorKind::BrokenPipe,
        TransferProgress::Exact(1),
    )]));
    let mut bytes = [0; 2];
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Pin::new(&mut input).poll_read(&mut cx, &mut bytes) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };

    assert_eq!(error.progress(), TransferProgress::AtLeast(0));
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert!(error_chain_contains(&error, "scripted read failure"));
}

#[test]
fn test_named_single_poll_future_normalizes_safe_override_progress() {
    let mut input = ScriptInput(VecDeque::from([Step::ErrorProgress(
        ErrorKind::BrokenPipe,
        TransferProgress::Exact(1),
    )]));
    let mut bytes = [0; 2];
    let mut future = qubit_io::ReadFuture::new(Pin::new(&mut input), &mut bytes);
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };

    assert_eq!(error.progress(), TransferProgress::AtLeast(0));
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert!(error_chain_contains(&error, "scripted read failure"));
}

#[test]
fn test_buffered_input_rejects_progress_from_same_single_poll_violation() {
    let mut input = Box::pin(AsyncBufferedInput::with_capacity(
        ScriptInput(VecDeque::from([Step::ErrorProgress(
            ErrorKind::BrokenPipe,
            TransferProgress::Exact(1),
        )])),
        4,
    ));
    let mut cx = Context::from_waker(Waker::noop());
    let error = match input.as_mut().poll_fill_more(&mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::AtLeast(0), error.progress());
    assert!(error_chain_contains(&error, "scripted read failure"));
    assert!(input.unread().is_empty());
}

#[test]
fn test_aggregate_future_normalizes_safe_override_before_accumulating() {
    let mut input = SafeOverrideInput;
    let mut bytes = [0; 2];
    let mut future = ReadFullyFuture::new(Pin::new(&mut input), &mut bytes);
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };

    assert_eq!(error.progress(), TransferProgress::AtLeast(0));
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert!(error_chain_contains(&error, "safe override read failure"));
}

#[test]
fn test_default_poll_accepts_valid_short_success() {
    let mut input = ScriptInput(VecDeque::from([Step::Count(1)]));
    let mut bytes = [0; 3];
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(
        Pin::new(&mut input).poll_read(&mut cx, &mut bytes),
        Poll::Ready(Ok(1))
    ));
}

#[test]
fn test_aggregate_future_keeps_successful_prefix_and_original_fault() {
    let mut input = ScriptInput(VecDeque::from([
        Step::Count(2),
        Step::ErrorProgress(ErrorKind::BrokenPipe, TransferProgress::Exact(1)),
    ]));
    let mut bytes = [0; 4];
    let mut future = ReadFullyFuture::new(Pin::new(&mut input), &mut bytes);
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };

    assert_eq!(error.progress(), TransferProgress::AtLeast(2));
    assert_eq!(future.items_read(), 2);
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert!(error_chain_contains(&error, "scripted read failure"));
}

#[cfg(feature = "tokio")]
#[test]
fn test_tokio_read_only_advances_filled_cursor_by_validated_count() {
    use qubit_io::TokioAsyncRead;
    use tokio::io::AsyncRead as _;
    use tokio::io::ReadBuf;

    let mut reader = TokioAsyncRead::new(ScriptInput(VecDeque::from([Step::Count(3)])));
    let mut storage = [0; 2];
    let mut output = ReadBuf::new(&mut storage);
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Pin::new(&mut reader).poll_read(&mut cx, &mut output) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };

    assert_eq!(output.filled().len(), 0);
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert!(error_chain_contains(&error, "reported"));
}

#[cfg(feature = "tokio")]
#[test]
fn test_tokio_read_normalizes_same_single_poll_violation_without_advancing_cursor() {
    use qubit_io::TokioAsyncRead;
    use tokio::io::AsyncRead as _;
    use tokio::io::ReadBuf;

    let mut reader = TokioAsyncRead::new(ScriptInput(VecDeque::from([Step::ErrorProgress(
        ErrorKind::BrokenPipe,
        TransferProgress::Exact(1),
    )])));
    let mut storage = [0; 2];
    let mut output = ReadBuf::new(&mut storage);
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Pin::new(&mut reader).poll_read(&mut cx, &mut output) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert!(error_chain_contains(&error, "scripted read failure"));
    let transfer_error = error
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<TransferError>())
        .expect("normalized transfer error remains the I/O cause");
    assert_eq!(TransferProgress::AtLeast(0), transfer_error.progress());
    assert!(output.filled().is_empty());
}

#[cfg(feature = "futures-io")]
#[test]
fn test_futures_bridge_normalizes_scripted_error_and_keeps_source() {
    use futures_io::AsyncRead as _;
    use qubit_io::FuturesAsyncRead;

    let mut reader = FuturesAsyncRead::new(ScriptInput(VecDeque::from([Step::ErrorProgress(
        ErrorKind::BrokenPipe,
        TransferProgress::Exact(1),
    )])));
    let mut bytes = [0; 2];
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Pin::new(&mut reader).poll_read(&mut cx, &mut bytes) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };

    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert!(error_chain_contains(&error, "scripted read failure"));
    let transfer_error = error
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<TransferError>())
        .expect("normalized transfer error remains the I/O cause");
    assert_eq!(TransferProgress::AtLeast(0), transfer_error.progress());
}

#[cfg(feature = "futures-io")]
#[test]
fn test_futures_write_bridge_normalizes_scripted_error_and_keeps_source() {
    use futures_io::AsyncWrite as _;
    use qubit_io::FuturesAsyncWrite;

    let mut writer = FuturesAsyncWrite::new(ScriptOutput(VecDeque::from([Step::ErrorProgress(
        ErrorKind::BrokenPipe,
        TransferProgress::Exact(1),
    )])));
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Pin::new(&mut writer).poll_write(&mut cx, b"xy") {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };

    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert!(error_chain_contains(&error, "scripted write failure"));
}

#[cfg(feature = "tokio")]
#[test]
fn test_tokio_write_bridge_normalizes_scripted_error_and_keeps_source() {
    use qubit_io::TokioAsyncWrite;
    use tokio::io::AsyncWrite as _;

    let mut writer = TokioAsyncWrite::new(ScriptOutput(VecDeque::from([Step::ErrorProgress(
        ErrorKind::BrokenPipe,
        TransferProgress::Exact(1),
    )])));
    let mut cx = Context::from_waker(Waker::noop());
    let error = match Pin::new(&mut writer).poll_write(&mut cx, b"xy") {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected result: {other:?}"),
    };

    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert!(error_chain_contains(&error, "scripted write failure"));
}
