// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::any::type_name;
use std::cell::Cell;
use std::error::Error as StdError;
use std::future::Future;
use std::io::Error;
use std::io::ErrorKind;
use std::pin::Pin;
use std::rc::Rc;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use qubit_io::AsyncBufferedOutput;
use qubit_io::AsyncCountingOutput;
use qubit_io::AsyncOutput;
use qubit_io::FlushFuture;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

struct AcceptOneThenZero {
    calls: Rc<Cell<usize>>,
}

struct RecordingAcceptOneThenZero {
    calls: Rc<Cell<usize>>,
    written: Vec<u8>,
}

impl AsyncOutput for AcceptOneThenZero {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        let this = self.get_mut();
        let calls = this.calls.get();
        this.calls.set(calls + 1);
        Poll::Ready(Ok(if calls == 0 { count.min(1) } else { 0 }))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncOutput for RecordingAcceptOneThenZero {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        input: &[u8],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        let this = self.get_mut();
        let calls = this.calls.get();
        this.calls.set(calls + 1);
        let accepted = if calls == 0 { count.min(1) } else { 0 };
        this.written.extend_from_slice(&input[index..index + accepted]);
        Poll::Ready(Ok(accepted))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

fn buffered_counting_output() -> (
    AsyncCountingOutput<AsyncBufferedOutput<AcceptOneThenZero>>,
    Rc<Cell<usize>>,
) {
    let calls = Rc::new(Cell::new(0));
    let inner = AcceptOneThenZero {
        calls: Rc::clone(&calls),
    };
    (
        AsyncCountingOutput::new(AsyncBufferedOutput::with_capacity(inner, 4)),
        calls,
    )
}

fn buffer_abc(output: &mut AsyncCountingOutput<AsyncBufferedOutput<AcceptOneThenZero>>) {
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(
        Pin::new(output).poll_write(&mut cx, b"abc"),
        Poll::Ready(Ok(3))
    ));
}

use super::support_tests::DrainPoll;
use super::support_tests::DrainTrackingOutput;
use super::support_tests::ForbiddenErrorOutput;
use super::support_tests::TestOutput;

struct ShortThenZeroFlushOutput {
    calls: usize,
    written: Vec<u8>,
}

#[derive(Default)]
struct RawErrorFlushOutput {
    writes: usize,
    flushes: usize,
}

impl AsyncOutput for RawErrorFlushOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        let this = self.get_mut();
        this.writes += 1;
        Poll::Ready(Ok(count))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        let this = self.get_mut();
        this.flushes += 1;
        Poll::Ready(Err(TransferError::from_io(
            Error::from_raw_os_error(13),
            TransferProgress::Exact(0),
        )))
    }
}

struct AcceptThenUnknownOutput {
    calls: usize,
    flush_calls: usize,
    written: Vec<u8>,
    flush_error: Option<TransferError>,
    unknown_write: bool,
}

impl AsyncOutput for AcceptThenUnknownOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        input: &[u8],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        let this = self.get_mut();
        if this.unknown_write && this.calls > 0 {
            return Poll::Ready(Err(TransferError::from_io(
                Error::other("write effect unknown"),
                TransferProgress::AtLeast(0),
            )));
        }
        this.calls += 1;
        let accepted = if this.unknown_write { count.min(1) } else { count };
        this.written.extend_from_slice(&input[index..index + accepted]);
        Poll::Ready(Ok(accepted))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        let this = self.get_mut();
        this.flush_calls += 1;
        match this.flush_error.take() {
            Some(error) => Poll::Ready(Err(error)),
            None => Poll::Ready(Ok(())),
        }
    }
}

struct PublicFlushBuffer {
    pending: Vec<u8>,
    written: Vec<u8>,
    flush_progress: TransferProgress,
}

struct LegacyHookThenTerminalFlush {
    legacy_pending: Vec<u8>,
    flush_pending: Vec<u8>,
    written: Vec<u8>,
    stage_progress: TransferProgress,
}

struct MirrorBranchTerminalFlush {
    branch: AsyncBufferedOutput<RecordingAcceptOneThenZero>,
    legacy_pending: Vec<u8>,
    written: Vec<u8>,
}

impl AsyncOutput for LegacyHookThenTerminalFlush {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        input: &[u8],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        let this = self.get_mut();
        this.legacy_pending.extend_from_slice(&input[index..index + count]);
        Poll::Ready(Ok(count))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        let this = self.get_mut();
        this.written.extend_from_slice(&this.flush_pending);
        this.flush_pending.clear();
        Poll::Ready(Err(TransferError::flush(
            Error::other("terminal flush diagnostic"),
            this.stage_progress,
        )))
    }

    fn poll_drain_buffer(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        delivered: &mut usize,
    ) -> Poll<TransferResult<()>> {
        let this = self.get_mut();
        let count = this.legacy_pending.len();
        *delivered += count;
        this.written.extend_from_slice(&this.legacy_pending);
        this.legacy_pending.clear();
        Poll::Ready(Ok(()))
    }
}

impl AsyncOutput for MirrorBranchTerminalFlush {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        input: &[u8],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        let this = self.get_mut();
        this.legacy_pending.extend_from_slice(&input[index..index + count]);
        Poll::Ready(Ok(count))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        let this = self.get_mut();
        this.written.extend_from_slice(b"bcd");
        let mut branch = Pin::new(&mut this.branch);
        match branch.as_mut().poll_write(cx, b"bcd") {
            Poll::Ready(Ok(3)) => {}
            other => panic!("mirror branch should buffer bcd: {other:?}"),
        }
        let branch_error = match branch.poll_flush(cx) {
            Poll::Ready(Err(error)) => error,
            other => panic!("mirror branch should fail after short write: {other:?}"),
        };
        assert_eq!(ErrorKind::WriteZero, branch_error.kind());
        let mirrored = branch_error.progress();
        Poll::Ready(Err(TransferError::mirror(
            Some(TransferError::flush(
                Error::other("primary terminal flush diagnostic"),
                TransferProgress::Exact(3),
            )),
            Some(branch_error),
            TransferProgress::Exact(3),
            mirrored,
        )
        .expect("both mirror causes are present")))
    }

    fn poll_drain_buffer(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        delivered: &mut usize,
    ) -> Poll<TransferResult<()>> {
        let this = self.get_mut();
        let count = this.legacy_pending.len();
        *delivered += count;
        this.written.extend_from_slice(&this.legacy_pending);
        this.legacy_pending.clear();
        Poll::Ready(Ok(()))
    }
}

impl AsyncOutput for PublicFlushBuffer {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        input: &[u8],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        let this = self.get_mut();
        this.pending.extend_from_slice(&input[index..index + count]);
        Poll::Ready(Ok(count))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        let this = self.get_mut();
        if let Some(item) = this.pending.first().copied() {
            this.written.push(item);
            this.pending.remove(0);
        }
        Poll::Ready(Err(TransferError::from_io(
            Error::new(ErrorKind::WriteZero, "inner flush diagnostic"),
            this.flush_progress,
        )))
    }
}

impl AsyncOutput for ShortThenZeroFlushOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        input: &[u8],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        let this = self.get_mut();
        let accepted = if this.calls == 0 { count.min(1) } else { 0 };
        this.calls += 1;
        this.written.extend_from_slice(&input[index..index + accepted]);
        Poll::Ready(Ok(accepted))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_nested_flush_future_counts_delivered_batch_once() {
    let bottom = ShortThenZeroFlushOutput {
        calls: 0,
        written: Vec::new(),
    };
    let inner = AsyncBufferedOutput::with_capacity(bottom, 8);
    let mut output = AsyncBufferedOutput::with_capacity(inner, 8);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(
        Pin::new(&mut output).poll_write(&mut cx, b"abc"),
        Poll::Ready(Ok(3))
    ));
    let mut future = FlushFuture::new(Pin::new(&mut output));

    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("nested flush should fail after a short write: {other:?}"),
    };

    assert_eq!(ErrorKind::WriteZero, error.kind());
    assert_eq!(TransferProgress::Exact(1), error.progress());
    assert_eq!(b"a", output.inner().inner().written.as_slice());
    assert!(output.pending().is_empty());
    assert_eq!(b"bc", output.inner().pending());
}

#[test]
fn test_nested_flush_drain_failure_reports_deepest_uncertain_layer() {
    let bottom = AcceptThenUnknownOutput {
        calls: 0,
        flush_calls: 0,
        written: Vec::new(),
        flush_error: None,
        unknown_write: true,
    };
    let mut output = AsyncBufferedOutput::with_capacity(AsyncBufferedOutput::with_capacity(bottom, 8), 8);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(
        Pin::new(&mut output).poll_write(&mut cx, b"abc"),
        Poll::Ready(Ok(3))
    ));
    let mut future = FlushFuture::new(Pin::new(&mut output));

    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("nested drain should fail with unknown effects: {other:?}"),
    };

    assert_eq!(TransferProgress::AtLeast(1), error.progress());
    assert_eq!(b"a", output.inner().inner().written.as_slice());
    assert_eq!(b"bc", output.inner().pending());
    assert!(error.to_string().contains("write effect unknown"));
}

#[test]
fn test_named_flush_inline_old_window_uncertainty_preserves_layer_diagnostics() {
    let bottom = AcceptThenUnknownOutput {
        calls: 0,
        flush_calls: 0,
        written: Vec::new(),
        flush_error: None,
        unknown_write: true,
    };
    let inner = AsyncBufferedOutput::with_capacity(bottom, 4);
    let mut output = AsyncBufferedOutput::with_capacity(inner, 8);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(
        Pin::new(output.inner_mut()).poll_write(&mut cx, b"xy"),
        Poll::Ready(Ok(2))
    ));
    assert!(matches!(
        Pin::new(&mut output).poll_write(&mut cx, b"abc"),
        Poll::Ready(Ok(3))
    ));

    let mut future = FlushFuture::new(Pin::new(&mut output));
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("named flush should report inline old-window uncertainty: {other:?}"),
    };
    assert_eq!(TransferProgress::AtLeast(0), error.progress());
    assert_eq!(b"abc", output.pending());
    assert_eq!(b"y", output.inner().pending());
    assert_eq!(b"x", output.inner().inner().written.as_slice());
    assert_eq!(1, output.inner().inner().calls);
    assert_eq!(0, output.inner().inner().flush_calls);
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(&error);
    let mut drain_progress = Vec::new();
    while let Some(cause) = current {
        if let Some(transfer) = cause.downcast_ref::<TransferError>() {
            drain_progress.push(transfer.progress());
        }
        current = cause.source();
    }
    assert!(
        drain_progress.contains(&TransferProgress::Exact(0)),
        "{drain_progress:?}"
    );
    assert!(
        drain_progress.contains(&TransferProgress::AtLeast(1)),
        "{drain_progress:?}"
    );
}

#[test]
fn test_nested_flush_same_numeric_progress_uses_deepest_layer_certainty() {
    let bottom = AcceptThenUnknownOutput {
        calls: 0,
        flush_calls: 0,
        written: Vec::new(),
        flush_error: None,
        unknown_write: true,
    };
    let mut output = AsyncBufferedOutput::with_capacity(AsyncBufferedOutput::with_capacity(bottom, 8), 8);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(
        Pin::new(output.inner_mut()).poll_write(&mut cx, b"bc"),
        Poll::Ready(Ok(2))
    ));
    assert!(matches!(
        Pin::new(&mut output).poll_write(&mut cx, b"a"),
        Poll::Ready(Ok(1))
    ));
    let mut future = FlushFuture::new(Pin::new(&mut output));

    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("nested drain should fail with unknown effects: {other:?}"),
    };

    assert_eq!(TransferProgress::AtLeast(1), error.progress());
}

#[test]
fn test_nested_flush_final_zero_progress_retains_completed_inner_buffer() {
    let bottom = AcceptThenUnknownOutput {
        calls: 0,
        flush_calls: 0,
        written: Vec::new(),
        flush_error: Some(TransferError::flush(
            Error::other("terminal flush failed"),
            TransferProgress::Exact(0),
        )),
        unknown_write: false,
    };
    let inner = AsyncBufferedOutput::with_capacity(bottom, 8);
    let mut output = AsyncBufferedOutput::with_capacity(inner, 8);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(
        Pin::new(output.inner_mut()).poll_write(&mut cx, b"ab"),
        Poll::Ready(Ok(2))
    ));
    let mut future = FlushFuture::new(Pin::new(&mut output));

    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("terminal flush should fail after drain: {other:?}"),
    };

    assert_eq!(TransferProgress::Exact(2), error.progress());
    assert_eq!(b"ab", output.inner().inner().written.as_slice());
    assert!(output.inner().pending().is_empty());
}

#[test]
fn test_nested_flush_final_at_least_zero_retains_completed_inner_buffer() {
    let bottom = AcceptThenUnknownOutput {
        calls: 0,
        flush_calls: 0,
        written: Vec::new(),
        flush_error: Some(TransferError::flush(
            Error::other("terminal flush effect uncertain"),
            TransferProgress::AtLeast(0),
        )),
        unknown_write: false,
    };
    let inner = AsyncBufferedOutput::with_capacity(bottom, 8);
    let mut output = AsyncBufferedOutput::with_capacity(inner, 8);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(
        Pin::new(output.inner_mut()).poll_write(&mut cx, b"ab"),
        Poll::Ready(Ok(2))
    ));
    let mut future = FlushFuture::new(Pin::new(&mut output));

    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("terminal flush should fail after drain: {other:?}"),
    };

    assert_eq!(TransferProgress::AtLeast(2), error.progress());
    assert_eq!(b"ab", output.inner().inner().written.as_slice());
    assert!(output.inner().pending().is_empty());
}

#[test]
fn test_flush_future_type_is_public() {
    assert!(type_name::<FlushFuture<'static, TestOutput>>().contains("FlushFuture"));
}

#[test]
fn test_bare_flush_preserves_progress_from_buffer_drain_failure() {
    let (mut output, calls) = buffered_counting_output();
    buffer_abc(&mut output);
    let mut cx = Context::from_waker(Waker::noop());

    let error = match Pin::new(&mut output).poll_flush(&mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("flush should fail after a zero write: {other:?}"),
    };

    assert_eq!(ErrorKind::WriteZero, error.kind());
    assert_eq!(TransferProgress::Exact(1), error.progress());
    assert_eq!(b"bc", output.inner().pending());
    assert_eq!(2, calls.get());
}

#[test]
fn test_named_flush_preserves_progress_from_buffer_drain_failure() {
    let (mut output, calls) = buffered_counting_output();
    buffer_abc(&mut output);
    let mut future = output.flush_async();
    let mut cx = Context::from_waker(Waker::noop());

    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("flush should fail after a zero write: {other:?}"),
    };

    assert_eq!(ErrorKind::WriteZero, error.kind());
    assert_eq!(TransferProgress::Exact(1), error.progress());
    assert_eq!(b"bc", output.inner().pending());
    assert_eq!(2, calls.get());
}

#[test]
fn test_named_flush_preserves_raw_io_leaf_for_empty_and_drained_buffers() {
    for (buffered, expected_progress, expected_writes) in [(false, 0, 0), (true, 3, 1)] {
        let mut output = AsyncBufferedOutput::with_capacity(RawErrorFlushOutput::default(), 8);
        let mut cx = Context::from_waker(Waker::noop());
        if buffered {
            assert!(matches!(
                Pin::new(&mut output).poll_write(&mut cx, b"abc"),
                Poll::Ready(Ok(3))
            ));
        }
        let mut future = FlushFuture::new(Pin::new(&mut output));
        let error = match Future::poll(Pin::new(&mut future), &mut cx) {
            Poll::Ready(Err(error)) => error,
            other => panic!("named flush should return terminal error: {other:?}"),
        };

        assert!(matches!(
            error,
            TransferError::Flush {
                progress: TransferProgress::Exact(progress),
                ..
            } if progress == expected_progress
        ));
        let mut current: Option<&(dyn StdError + 'static)> = Some(&error);
        let mut leaf = None;
        while let Some(cause) = current {
            if let Some(transfer) = cause.downcast_ref::<TransferError>() {
                if let TransferError::Io { cause, progress } = transfer {
                    assert_eq!(TransferProgress::Exact(0), *progress);
                    leaf = Some(cause);
                }
            }
            current = cause.source();
        }
        let leaf = leaf.expect("source chain should retain the typed terminal I/O leaf");
        let raw = error.raw_io_error().expect("outer error should expose terminal I/O leaf");
        assert_eq!(Some(13), raw.raw_os_error());
        assert!(std::ptr::eq(raw, leaf));
        assert_eq!(expected_writes, output.inner().writes);
        assert_eq!(1, output.inner().flushes);
    }
}

#[test]
fn test_named_flush_preserves_delegated_inner_flush_progress_and_cause() {
    let bottom = PublicFlushBuffer {
        pending: Vec::new(),
        written: Vec::new(),
        flush_progress: TransferProgress::Exact(1),
    };
    let mut output = AsyncBufferedOutput::with_capacity(bottom, 8);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(
        Pin::new(&mut output).poll_write(&mut cx, b"abc"),
        Poll::Ready(Ok(3))
    ));
    let mut future = FlushFuture::new(Pin::new(&mut output));

    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("named flush should fail after inner flush writes a prefix: {other:?}"),
    };

    assert_eq!(ErrorKind::WriteZero, error.kind());
    assert_eq!(TransferProgress::Exact(1), error.progress());
    assert_eq!(b"a", output.inner().written.as_slice());
    assert_eq!(b"bc", output.inner().pending.as_slice());
    assert_eq!(
        ErrorKind::WriteZero,
        error.raw_io_error().expect("inner flush cause").kind()
    );
    assert!(error.to_string().contains("inner flush diagnostic"));
}

#[test]
fn test_named_flush_preserves_at_least_delegated_progress_without_double_counting() {
    let bottom = PublicFlushBuffer {
        pending: Vec::new(),
        written: Vec::new(),
        flush_progress: TransferProgress::AtLeast(1),
    };
    let mut output = AsyncBufferedOutput::with_capacity(bottom, 8);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(
        Pin::new(&mut output).poll_write(&mut cx, b"abc"),
        Poll::Ready(Ok(3))
    ));
    let mut future = FlushFuture::new(Pin::new(&mut output));

    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("named flush should preserve delegated lower bound: {other:?}"),
    };

    assert_eq!(TransferProgress::AtLeast(1), error.progress());
    assert_eq!(b"a", output.inner().written.as_slice());
    assert_eq!(b"bc", output.inner().pending.as_slice());
    let diagnostic = error.raw_io_error().expect("flush retains its inner diagnostic");
    assert!(diagnostic.to_string().contains("inner flush diagnostic"));
}

#[test]
fn test_named_flush_legacy_drain_failure_preserves_uncertainty_and_cause() {
    let mut output = UncertainLegacyDrain;
    let mut future = FlushFuture::new(Pin::new(&mut output));
    let mut cx = Context::from_waker(Waker::noop());

    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("legacy drain should fail with uncertain effects: {other:?}"),
    };

    assert!(matches!(error, TransferError::Drain { .. }));
    assert_eq!(TransferProgress::AtLeast(1), error.progress());
    assert!(error.to_string().contains("legacy drain effect unknown"));
}

#[test]
fn test_manual_flush_composition_uses_delegate_progress_and_preserves_cause() {
    let bottom = PublicFlushBuffer {
        pending: Vec::new(),
        written: Vec::new(),
        flush_progress: TransferProgress::Exact(1),
    };
    let mut output = AsyncBufferedOutput::with_capacity(bottom, 8);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(
        Pin::new(&mut output).poll_write(&mut cx, b"abc"),
        Poll::Ready(Ok(3))
    ));

    let mut delivered = 0;
    assert!(matches!(
        Pin::new(&mut output).poll_drain_buffer(&mut cx, &mut delivered),
        Poll::Ready(Ok(()))
    ));
    assert_eq!(3, delivered);

    let error = match Pin::new(&mut output).poll_flush(&mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("manual flush should fail after delivering a prefix: {other:?}"),
    };
    assert_eq!(TransferProgress::Exact(1), error.progress());
    let combined = error.flush_progress_after_drain(delivered);
    assert_eq!(TransferProgress::Exact(1), combined);
    assert_eq!(
        ErrorKind::WriteZero,
        error.raw_io_error().expect("original inner I/O cause").kind()
    );
    assert_eq!(b"a", output.inner().written.as_slice());
    assert_eq!(b"bc", output.inner().pending.as_slice());
}

#[test]
fn test_manual_flush_composition_preserves_at_least_delegate_progress_and_cause() {
    let bottom = PublicFlushBuffer {
        pending: Vec::new(),
        written: Vec::new(),
        flush_progress: TransferProgress::AtLeast(1),
    };
    let mut output = AsyncBufferedOutput::with_capacity(bottom, 8);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(
        Pin::new(&mut output).poll_write(&mut cx, b"abc"),
        Poll::Ready(Ok(3))
    ));

    let mut delivered = 0;
    assert!(matches!(
        Pin::new(&mut output).poll_drain_buffer(&mut cx, &mut delivered),
        Poll::Ready(Ok(()))
    ));
    assert_eq!(3, delivered);

    let error = match Pin::new(&mut output).poll_flush(&mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("manual flush should preserve uncertain delegated progress: {other:?}"),
    };
    assert_eq!(TransferProgress::AtLeast(1), error.progress());
    assert_eq!(
        TransferProgress::AtLeast(1),
        error.flush_progress_after_drain(delivered)
    );
    assert_eq!(
        ErrorKind::WriteZero,
        error.raw_io_error().expect("original inner I/O cause").kind()
    );
    assert_eq!(b"a", output.inner().written.as_slice());
    assert_eq!(b"bc", output.inner().pending.as_slice());
}

#[test]
fn test_manual_flush_composition_adds_independent_same_unit_stages() {
    let failure = TransferError::from_io(Error::other("stage failed"), TransferProgress::Exact(2));

    assert_eq!(TransferProgress::Exact(5), failure.flush_progress_after_drain(3));

    let uncertain = TransferError::from_io(Error::other("stage effect unknown"), TransferProgress::AtLeast(0));
    assert_eq!(TransferProgress::AtLeast(3), uncertain.flush_progress_after_drain(3));
}

#[test]
fn test_manual_flush_composition_overflow_preserves_lower_bound() {
    let failure = TransferError::from_io(Error::other("stage failed"), TransferProgress::AtLeast(1));

    assert_eq!(
        TransferProgress::AtLeast(usize::MAX),
        failure.flush_progress_after_drain(usize::MAX)
    );
}

#[test]
fn test_three_layer_manual_flush_composition_uses_deepest_overlapping_progress() {
    for (inner_progress, expected) in [
        (TransferProgress::Exact(1), TransferProgress::Exact(1)),
        (TransferProgress::AtLeast(1), TransferProgress::AtLeast(1)),
    ] {
        let bottom = PublicFlushBuffer {
            pending: Vec::new(),
            written: Vec::new(),
            flush_progress: inner_progress,
        };
        let middle = AsyncBufferedOutput::with_capacity(bottom, 8);
        let mut output = AsyncBufferedOutput::with_capacity(middle, 8);
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(
            Pin::new(&mut output).poll_write(&mut cx, b"abc"),
            Poll::Ready(Ok(3))
        ));
        let mut delivered = 0;
        assert!(matches!(
            Pin::new(&mut output).poll_drain_buffer(&mut cx, &mut delivered),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(3, delivered);
        let error = match Pin::new(&mut output).poll_flush(&mut cx) {
            Poll::Ready(Err(error)) => error,
            other => panic!("nested manual flush should fail: {other:?}"),
        };
        assert_eq!(expected, error.flush_progress_after_drain(delivered));
        assert_eq!(b"a", output.inner().inner().written.as_slice());
        assert_eq!(b"bc", output.inner().inner().pending.as_slice());
    }
}

struct HookThenReportedProgressFlush {
    stage_progress: TransferProgress,
}

struct UncertainLegacyDrain;

impl AsyncOutput for UncertainLegacyDrain {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        unreachable!("the fixture only exercises its legacy drain hook")
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_drain_buffer(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        delivered: &mut usize,
    ) -> Poll<TransferResult<()>> {
        *delivered += 1;
        Poll::Ready(Err(TransferError::from_io(
            Error::other("legacy drain effect unknown"),
            TransferProgress::AtLeast(1),
        )))
    }
}

impl AsyncOutput for HookThenReportedProgressFlush {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        unreachable!("the fixture only exercises flush")
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        let nested = TransferError::from_io(Error::other("nested diagnostic progress"), TransferProgress::Exact(9));
        let stage_progress = self.get_mut().stage_progress;
        Poll::Ready(Err(TransferError::flush(Error::other(nested), stage_progress)))
    }

    fn poll_drain_buffer(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        delivered: &mut usize,
    ) -> Poll<TransferResult<()>> {
        *delivered += 1;
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_named_flush_retains_legacy_hook_delivery_on_zero_progress_terminal_failure() {
    let mut output = HookThenReportedProgressFlush {
        stage_progress: TransferProgress::Exact(0),
    };
    let mut future = FlushFuture::new(Pin::new(&mut output));
    let mut cx = Context::from_waker(Waker::noop());

    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("terminal flush should fail after legacy-hook delivery: {other:?}"),
    };

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(TransferProgress::Exact(1), error.progress());
    assert!(error.to_string().contains("nested diagnostic progress"));
}

#[test]
fn test_named_flush_retains_independent_terminal_stages_through_empty_buffer() {
    for progress in [TransferProgress::Exact(3), TransferProgress::AtLeast(3)] {
        let terminal = LegacyHookThenTerminalFlush {
            legacy_pending: b"a".to_vec(),
            flush_pending: b"bcd".to_vec(),
            written: Vec::new(),
            stage_progress: progress,
        };
        let mut direct = terminal;
        let mut future = FlushFuture::new(Pin::new(&mut direct));
        let mut cx = Context::from_waker(Waker::noop());
        let error = match Future::poll(Pin::new(&mut future), &mut cx) {
            Poll::Ready(Err(error)) => error,
            other => panic!("terminal flush should fail after legacy-hook delivery: {other:?}"),
        };
        let expected = match progress {
            TransferProgress::Exact(_) => TransferProgress::Exact(4),
            TransferProgress::AtLeast(_) => TransferProgress::AtLeast(4),
        };
        assert_eq!(expected, error.progress());
        assert_eq!(b"abcd", direct.written.as_slice());
        assert!(error.to_string().contains("terminal flush diagnostic"));

        let terminal = LegacyHookThenTerminalFlush {
            legacy_pending: b"a".to_vec(),
            flush_pending: b"bcd".to_vec(),
            written: Vec::new(),
            stage_progress: progress,
        };
        let mut buffered = AsyncBufferedOutput::with_capacity(terminal, 4);
        let mut future = FlushFuture::new(Pin::new(&mut buffered));
        let error = match Future::poll(Pin::new(&mut future), &mut cx) {
            Poll::Ready(Err(error)) => error,
            other => panic!("wrapped terminal flush should fail after legacy-hook delivery: {other:?}"),
        };
        assert_eq!(expected, error.progress());
        assert_eq!(b"abcd", buffered.inner().written.as_slice());
        assert!(error.to_string().contains("terminal flush diagnostic"));
    }
}

#[test]
fn test_named_flush_keeps_primary_progress_when_mirror_branch_overlaps() {
    fn mirror_error<'a>(error: &'a (dyn StdError + 'static)) -> &'a TransferError {
        let mut current = error;
        loop {
            if let Some(transfer_error) = current.downcast_ref::<TransferError>()
                && matches!(transfer_error, TransferError::Mirror { .. })
            {
                return transfer_error;
            }
            current = if let Some(io_error) = current.downcast_ref::<Error>() {
                match io_error.get_ref() {
                    Some(cause) => cause,
                    None => io_error.source().expect("mirror error node is absent"),
                }
            } else {
                current.source().expect("mirror error node is absent")
            };
        }
    }

    let make_terminal = || MirrorBranchTerminalFlush {
        branch: AsyncBufferedOutput::with_capacity(
            RecordingAcceptOneThenZero {
                calls: Rc::new(Cell::new(0)),
                written: Vec::new(),
            },
            8,
        ),
        legacy_pending: b"a".to_vec(),
        written: Vec::new(),
    };
    let mut cx = Context::from_waker(Waker::noop());

    let mut direct = make_terminal();
    let mut future = FlushFuture::new(Pin::new(&mut direct));
    let direct_error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("direct named flush should fail on mirror branch: {other:?}"),
    };
    assert_eq!(TransferProgress::Exact(4), direct_error.progress());
    assert_eq!(b"abcd", direct.written.as_slice());
    assert_eq!(b"b", direct.branch.inner().written.as_slice());
    assert_eq!(b"cd", direct.branch.pending());
    assert_eq!(2, direct.branch.inner().calls.get());
    let direct_mirror = mirror_error(&direct_error);
    assert_eq!(TransferProgress::Exact(3), direct_mirror.progress());
    assert_eq!(TransferProgress::Exact(1), direct_mirror.mirrored_progress().unwrap());
    let direct_primary = direct_mirror.primary_error().expect("primary cause is present");
    assert_eq!(TransferProgress::Exact(3), direct_primary.progress());
    assert!(
        direct_primary
            .source()
            .expect("primary raw diagnostic is present")
            .to_string()
            .contains("primary terminal flush diagnostic")
    );
    let direct_branch = direct_mirror.branch_error().expect("branch cause is present");
    assert_eq!(ErrorKind::WriteZero, direct_branch.kind());
    assert_eq!(TransferProgress::Exact(1), direct_branch.progress());

    let mut buffered = AsyncBufferedOutput::with_capacity(make_terminal(), 8);
    let mut future = FlushFuture::new(Pin::new(&mut buffered));
    let buffered_error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("wrapped named flush should fail on mirror branch: {other:?}"),
    };
    assert_eq!(TransferProgress::Exact(4), buffered_error.progress());
    assert_eq!(b"abcd", buffered.inner().written.as_slice());
    assert_eq!(b"b", buffered.inner().branch.inner().written.as_slice());
    assert_eq!(b"cd", buffered.inner().branch.pending());
    assert_eq!(2, buffered.inner().branch.inner().calls.get());
    let buffered_mirror = mirror_error(&buffered_error);
    assert_eq!(TransferProgress::Exact(3), buffered_mirror.progress());
    assert_eq!(TransferProgress::Exact(1), buffered_mirror.mirrored_progress().unwrap());
    let buffered_primary = buffered_mirror.primary_error().expect("primary cause is present");
    assert_eq!(TransferProgress::Exact(3), buffered_primary.progress());
    assert!(
        buffered_primary
            .source()
            .expect("primary raw diagnostic is present")
            .to_string()
            .contains("primary terminal flush diagnostic")
    );
    let buffered_branch = buffered_mirror.branch_error().expect("branch cause is present");
    assert_eq!(ErrorKind::WriteZero, buffered_branch.kind());
    assert_eq!(TransferProgress::Exact(1), buffered_branch.progress());
}

#[test]
fn test_named_flush_combines_independent_terminal_stages_after_outer_handoff() {
    for progress in [TransferProgress::Exact(3), TransferProgress::AtLeast(3)] {
        let terminal = LegacyHookThenTerminalFlush {
            legacy_pending: Vec::new(),
            flush_pending: b"bcd".to_vec(),
            written: Vec::new(),
            stage_progress: progress,
        };
        let mut buffered = AsyncBufferedOutput::with_capacity(terminal, 4);
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(
            Pin::new(&mut buffered).poll_write(&mut cx, b"a"),
            Poll::Ready(Ok(1))
        ));
        assert_eq!(b"a", buffered.pending());
        assert!(buffered.inner().legacy_pending.is_empty());
        assert_eq!(b"bcd", buffered.inner().flush_pending.as_slice());

        let mut future = FlushFuture::new(Pin::new(&mut buffered));
        let error = match Future::poll(Pin::new(&mut future), &mut cx) {
            Poll::Ready(Err(error)) => error,
            other => panic!("terminal flush should fail after outer handoff: {other:?}"),
        };
        let expected = match progress {
            TransferProgress::Exact(_) => TransferProgress::Exact(4),
            TransferProgress::AtLeast(_) => TransferProgress::AtLeast(4),
        };
        assert_eq!(expected, error.progress());
        assert_eq!(b"abcd", buffered.inner().written.as_slice());
        assert!(buffered.pending().is_empty());
        assert!(buffered.inner().legacy_pending.is_empty());
        assert!(buffered.inner().flush_pending.is_empty());
        assert!(error.to_string().contains("terminal flush diagnostic"));
    }
}

#[test]
fn test_manual_flush_combines_only_polled_stages() {
    let terminal = LegacyHookThenTerminalFlush {
        legacy_pending: b"a".to_vec(),
        flush_pending: b"bcd".to_vec(),
        written: Vec::new(),
        stage_progress: TransferProgress::Exact(3),
    };
    let mut manual = AsyncBufferedOutput::with_capacity(terminal, 4);
    let mut cx = Context::from_waker(Waker::noop());
    let mut delivered = 0;
    assert!(matches!(
        Pin::new(&mut manual).poll_drain_buffer(&mut cx, &mut delivered),
        Poll::Ready(Ok(()))
    ));
    assert_eq!(0, delivered);
    let error = match Pin::new(&mut manual).poll_flush(&mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("manual flush should fail after its final stage: {other:?}"),
    };
    assert_eq!(TransferProgress::Exact(3), error.progress());
    assert_eq!(TransferProgress::Exact(3), error.flush_progress_after_drain(delivered));
    assert_eq!(b"bcd", manual.inner().written.as_slice());
    assert_eq!(b"a", manual.inner().legacy_pending.as_slice());

    let terminal = LegacyHookThenTerminalFlush {
        legacy_pending: b"a".to_vec(),
        flush_pending: b"bcd".to_vec(),
        written: Vec::new(),
        stage_progress: TransferProgress::Exact(3),
    };
    let mut named = AsyncBufferedOutput::with_capacity(terminal, 4);
    let mut future = FlushFuture::new(Pin::new(&mut named));
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("named flush should fail after layered draining: {other:?}"),
    };
    assert_eq!(TransferProgress::Exact(4), error.progress());
    assert_eq!(b"abcd", named.inner().written.as_slice());
    assert!(named.inner().legacy_pending.is_empty());
    assert!(named.inner().flush_pending.is_empty());
}

#[test]
fn test_named_flush_adds_hook_progress_once_to_indeterminate_stage_progress() {
    let mut output = HookThenReportedProgressFlush {
        stage_progress: TransferProgress::AtLeast(0),
    };
    let mut future = FlushFuture::new(Pin::new(&mut output));
    let mut cx = Context::from_waker(Waker::noop());

    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("flush should preserve indeterminate stage progress: {other:?}"),
    };

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(TransferProgress::AtLeast(1), error.progress());
}

#[test]
fn test_named_flush_adds_exact_stage_progress_to_hook_progress_once() {
    let mut output = HookThenReportedProgressFlush {
        stage_progress: TransferProgress::Exact(3),
    };
    let mut future = FlushFuture::new(Pin::new(&mut output));
    let mut cx = Context::from_waker(Waker::noop());

    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("flush should preserve exact stage progress: {other:?}"),
    };

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(TransferProgress::Exact(4), error.progress());
}

#[test]
fn test_flush_future_rejects_forbidden_error_kinds() {
    for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let mut output = ForbiddenErrorOutput::new(kind);
        let mut future = FlushFuture::new(Pin::new(&mut output));
        let mut cx = Context::from_waker(Waker::noop());

        let error = match Future::poll(Pin::new(&mut future), &mut cx) {
            Poll::Ready(Err(error)) => error,
            result => {
                panic!("forbidden flush error should be ready: {result:?}")
            }
        };

        assert_eq!(ErrorKind::InvalidData, error.kind());
        assert_eq!(qubit_io::TransferProgress::Exact(0), error.progress());
        let normalized = error.raw_io_error().unwrap();
        assert_eq!(ErrorKind::InvalidData, normalized.kind());
        assert!(normalized.to_string().contains("forbidden flush error"));
        assert!(
            normalized
                .get_ref()
                .is_some_and(|source| source.to_string().contains("forbidden flush error"))
        );
    }
}

#[test]
fn test_drain_adapter_is_object_safe_and_default_resets_delivered() {
    let mut output = TestOutput;
    let mut pinned = Pin::new(&mut output);
    let mut output: Pin<&mut dyn AsyncOutput<Item = u8>> = pinned.as_mut();
    let mut delivered = 9;
    let mut cx = Context::from_waker(Waker::noop());

    assert!(matches!(
        output.as_mut().poll_drain_buffer(&mut cx, &mut delivered),
        Poll::Ready(Ok(())),
    ));
    assert_eq!(delivered, 0);
}

#[test]
fn test_flush_future_accumulates_drained_progress_across_pending() {
    let mut output = DrainTrackingOutput::new(
        [DrainPoll::Pending(2), DrainPoll::Ready(3)],
        Some(Error::new(ErrorKind::BrokenPipe, "flush failed after drain")),
        None,
    );
    let mut future = FlushFuture::new(Pin::new(&mut output));
    let mut cx = Context::from_waker(Waker::noop());

    assert!(matches!(Future::poll(Pin::new(&mut future), &mut cx), Poll::Pending));
    let error = match Future::poll(Pin::new(&mut future), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected flush result: {other:?}"),
    };

    assert!(matches!(error, TransferError::Flush { .. }));
    assert_eq!(error.progress(), TransferProgress::Exact(5));
}

#[test]
fn test_flush_future_restart_starts_a_fresh_delivery_count() {
    let mut output = DrainTrackingOutput::new(
        [
            DrainPoll::Pending(2),
            DrainPoll::Error(3, Error::new(ErrorKind::BrokenPipe, "drain failed")),
        ],
        None,
        None,
    );
    let mut first = FlushFuture::new(Pin::new(&mut output));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(matches!(Future::poll(Pin::new(&mut first), &mut cx), Poll::Pending));
    drop(first);

    let mut restarted = FlushFuture::new(Pin::new(&mut output));
    let error = match Future::poll(Pin::new(&mut restarted), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unexpected restarted flush result: {other:?}"),
    };

    assert!(matches!(error, TransferError::Drain { .. }));
    assert_eq!(error.progress(), TransferProgress::Exact(3));
}
