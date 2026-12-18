// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::cell::Cell;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::error::Error;
use std::future::Future;
use std::io;
use std::marker::PhantomPinned;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;
use std::task::Wake;
use std::task::Waker;

use qubit_atomic::atomic::primitive::AtomicBool;
use qubit_io::AsyncBufferedOutput;
use qubit_io::AsyncClose;
use qubit_io::AsyncCountingOutput;
use qubit_io::AsyncOutput;
use qubit_io::BoxAsyncOutput;
use qubit_io::BufferedOutputRecovery;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

use super::support_tests::PrefixThenForbiddenOutput;
use super::support_tests::TestOutput;
use super::support_tests::error_chain_contains;

fn error_chain_has_payload(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(cause) = current {
        if cause.downcast_ref::<io::Error>().is_some_and(|error| {
            error
                .get_ref()
                .and_then(|payload| payload.downcast_ref::<RecoveryPayload>())
                .is_some()
        }) {
            return true;
        }
        current = cause.source();
    }
    false
}

fn error_chain_has_system_code(error: &(dyn std::error::Error + 'static), code: i32) -> bool {
    let mut current = Some(error);
    while let Some(cause) = current {
        if cause.downcast_ref::<io::Error>().and_then(io::Error::raw_os_error) == Some(code) {
            return true;
        }
        current = cause.source();
    }
    false
}

#[derive(Debug)]
struct RecoveryPayload;

impl std::fmt::Display for RecoveryPayload {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("recovery payload")
    }
}

impl std::error::Error for RecoveryPayload {}

#[test]
fn test_async_recovery_preserves_drain_payload_and_pending_suffix() {
    let original = io::Error::new(io::ErrorKind::BrokenPipe, RecoveryPayload);
    let (mut output, state) = drain_accounting_output(
        vec![DrainStep::Accept(1), DrainStep::UnknownError(original)],
        false,
        false,
    );
    buffer_abc(&mut output);
    let mut cx = context();
    let first = match output.as_mut().poll_flush(&mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("indeterminate drain should fail: {other:?}"),
    };
    assert!(error_chain_has_payload(&first));
    assert_eq!(b"bc", output.as_ref().get_ref().pending());
    let calls = state.borrow().write_calls;
    let recovery = match output.as_mut().poll_flush(&mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("latched recovery should reject another drain: {other:?}"),
    };
    assert!(
        recovery
            .recovery_cause()
            .is_some_and(|cause| error_chain_has_payload(cause))
    );
    assert_eq!(calls, state.borrow().write_calls);
    assert_eq!(b"bc", output.as_ref().get_ref().pending());
}

struct SystemCodeOutput {
    calls: Rc<Cell<usize>>,
}

impl AsyncOutput for SystemCodeOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        unreachable!("the safe poll_write override should be used")
    }

    fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, _input: &[u8]) -> Poll<TransferResult<usize>> {
        self.calls.set(self.calls.get() + 1);
        Poll::Ready(Err(TransferError::from_io(
            io::Error::from_raw_os_error(13),
            TransferProgress::AtLeast(0),
        )))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_async_recovery_preserves_direct_write_system_code() {
    let calls = Rc::new(Cell::new(0));
    let inner = SystemCodeOutput {
        calls: Rc::clone(&calls),
    };
    let mut output = std::pin::pin!(AsyncBufferedOutput::with_capacity(inner, 4));
    let mut cx = context();
    let first = unsafe { output.as_mut().poll_write_unchecked(&mut cx, b"large", 0, 5) };
    let first = match first {
        Poll::Ready(Err(error)) => error,
        other => panic!("indeterminate direct write should fail: {other:?}"),
    };
    assert!(error_chain_has_system_code(&first, 13));
    assert!(matches!(
        unsafe { output.as_mut().poll_write_unchecked(&mut cx, &[], 0, 0) },
        Poll::Ready(Ok(0))
    ));
    assert_eq!(1, calls.get());
    let recovery = match unsafe { output.as_mut().poll_write_unchecked(&mut cx, b"next", 0, 4) } {
        Poll::Ready(Err(error)) => error,
        other => panic!("latched recovery should reject another write: {other:?}"),
    };
    assert!(
        recovery
            .recovery_cause()
            .is_some_and(|cause| error_chain_has_system_code(cause, 13))
    );
    assert_eq!(1, calls.get());
}

struct TerminalFlushFailure {
    flush_calls: Rc<Cell<usize>>,
}

impl AsyncOutput for TerminalFlushFailure {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        unreachable!("the flush-only test output must not be written")
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        self.flush_calls.set(self.flush_calls.get() + 1);
        Poll::Ready(Err(TransferError::from_io(
            io::Error::from_raw_os_error(13),
            TransferProgress::Exact(0),
        )))
    }
}

struct RecoveryDecorator {
    cause: Arc<TransferError>,
    write_calls: Rc<Cell<usize>>,
}

impl AsyncOutput for RecoveryDecorator {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        self.write_calls.set(self.write_calls.get() + 1);
        Poll::Ready(Err(TransferError::recovery_required(Arc::clone(&self.cause))))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_shared_flush_diagnostic_preserves_original_io_leaf_on_write_recovery() {
    let flush_calls = Rc::new(Cell::new(0));
    let terminal = TerminalFlushFailure {
        flush_calls: Rc::clone(&flush_calls),
    };
    let mut inner = AsyncBufferedOutput::with_capacity(terminal, 4);
    let saved_flush = match Pin::new(&mut inner).poll_flush(&mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("empty inner flush should report the terminal failure: {other:?}"),
    };
    assert!(matches!(saved_flush, TransferError::Flush { .. }));
    assert_eq!(TransferProgress::Exact(0), saved_flush.progress());
    let saved_flush = Arc::new(saved_flush);
    let terminal_leaf = saved_flush.raw_io_error().expect("terminal flush I/O leaf");
    assert_eq!(Some(13), terminal_leaf.raw_os_error());

    let write_calls = Rc::new(Cell::new(0));
    let decorator = RecoveryDecorator {
        cause: Arc::clone(&saved_flush),
        write_calls: Rc::clone(&write_calls),
    };
    let mut outer = Box::pin(AsyncBufferedOutput::with_capacity(decorator, 4));
    let first = match outer.as_mut().poll_write(&mut context(), b"large") {
        Poll::Ready(Err(error)) => error,
        other => panic!("direct write should report the recovery failure: {other:?}"),
    };
    assert!(matches!(first, TransferError::RecoveryRequired { .. }));
    assert_eq!(TransferProgress::Exact(0), first.progress());
    let first_cause = first.recovery_cause().expect("first error recovery cause");
    assert!(matches!(first_cause, TransferError::Flush { .. }));
    assert_eq!(TransferProgress::Exact(0), first_cause.progress());
    let first_leaf = first.raw_io_error().expect("first error terminal I/O leaf");
    assert_eq!(Some(13), first_leaf.raw_os_error());
    assert!(std::ptr::eq(terminal_leaf, first_leaf));
    assert!(std::ptr::eq(saved_flush.raw_io_error().unwrap(), first_leaf));
    assert!(outer.as_ref().get_ref().pending().is_empty());

    let later = match outer.as_mut().poll_write(&mut context(), b"again") {
        Poll::Ready(Err(error)) => error,
        other => panic!("latched recovery should reject another write: {other:?}"),
    };
    assert!(matches!(later, TransferError::RecoveryRequired { .. }));
    assert_eq!(TransferProgress::Exact(0), later.progress());
    let later_cause = later.recovery_cause().expect("later error recovery cause");
    assert!(matches!(later_cause, TransferError::RecoveryRequired { .. }));
    let selected_flush = later_cause
        .recovery_cause()
        .expect("latched cause should retain the selected flush node");
    assert!(matches!(selected_flush, TransferError::Flush { .. }));
    assert_eq!(TransferProgress::Exact(0), selected_flush.progress());
    let later_leaf = later.raw_io_error().expect("later error terminal I/O leaf");
    assert_eq!(Some(13), later_leaf.raw_os_error());
    assert!(std::ptr::eq(terminal_leaf, later_leaf));
    assert!(std::ptr::eq(saved_flush.raw_io_error().unwrap(), later_leaf));
    assert!(outer.as_ref().get_ref().pending().is_empty());
    assert_eq!(1, write_calls.get());
    assert_eq!(1, flush_calls.get());

    let (_, recovery) = Pin::into_inner(outer).into_parts();
    match recovery {
        BufferedOutputRecovery::Indeterminate(buffer) => assert!(buffer.readable().is_empty()),
        BufferedOutputRecovery::Pending(_) => panic!("uncertain direct write must be indeterminate"),
    }
}

#[test]
fn test_async_buffered_output_uses_requested_capacity() {
    let output = AsyncBufferedOutput::with_capacity(TestOutput, 3);
    assert_eq!(3, output.capacity());
}

struct ForbiddenOutput;

impl AsyncOutput for ForbiddenOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("the safe poll_write override must be used")
    }

    fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, _input: &[u8]) -> Poll<TransferResult<usize>> {
        Poll::Ready(Err(TransferError::from_io(
            io::Error::new(io::ErrorKind::Interrupted, "buffered output marker"),
            TransferProgress::Exact(0),
        )))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

struct OrdinaryErrorOutput;

impl AsyncOutput for OrdinaryErrorOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("the safe poll_write override must be used")
    }

    fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, _input: &[u8]) -> Poll<TransferResult<usize>> {
        Poll::Ready(Err(TransferError::from_io(
            io::Error::new(io::ErrorKind::PermissionDenied, "buffered output permission marker"),
            TransferProgress::Exact(0),
        )))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

struct DirectPositiveFailureOutput;

impl AsyncOutput for DirectPositiveFailureOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        unreachable!("the safe poll_write override must be used")
    }

    fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, _input: &[u8]) -> Poll<TransferResult<usize>> {
        Poll::Ready(Err(TransferError::from_io(
            io::Error::other("direct positive failure"),
            TransferProgress::Exact(1),
        )))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_async_buffered_output_latches_positive_failed_direct_poll() {
    let mut output = Box::pin(AsyncBufferedOutput::with_capacity(DirectPositiveFailureOutput, 4));
    let first = unsafe { output.as_mut().poll_write_unchecked(&mut context(), b"abcd", 0, 4) };
    match first {
        Poll::Ready(Err(error)) => {
            assert_eq!(io::ErrorKind::InvalidData, error.kind());
            assert_eq!(TransferProgress::AtLeast(0), error.progress());
            assert!(error_chain_contains(&error, "direct positive failure"));
        }
        other => panic!("positive failed-poll progress should be rejected: {other:?}"),
    }
    assert!(output.pending().is_empty());
    let repeated = unsafe { output.as_mut().poll_write_unchecked(&mut context(), b"x", 0, 1) };
    match repeated {
        Poll::Ready(Err(error)) => {
            assert!(matches!(error, TransferError::RecoveryRequired { .. }));
            assert!(error_chain_contains(&error, "direct positive failure"));
        }
        other => panic!("latched direct failure should reject another write: {other:?}"),
    }
}

enum DrainStep {
    Accept(usize),
    Pending,
    Error(io::Error),
    UnknownError(io::Error),
}

#[derive(Default)]
struct DrainState {
    steps: VecDeque<DrainStep>,
    written: Vec<u8>,
    offered: Vec<Vec<u8>>,
    write_calls: usize,
    flush_calls: usize,
    close_calls: usize,
    fail_flush: bool,
    fail_close: bool,
    unknown_close_report: bool,
    terminal_close_error: Option<TransferError>,
}

struct DrainAccountingOutput(Rc<RefCell<DrainState>>);

impl AsyncOutput for DrainAccountingOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        input: &[u8],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        let this = self.get_mut();
        let mut state = this.0.borrow_mut();
        state.write_calls += 1;
        state.offered.push(input[index..index + count].to_vec());
        match state.steps.pop_front().unwrap_or(DrainStep::Accept(usize::MAX)) {
            DrainStep::Accept(maximum) => {
                let written = count.min(maximum);
                state.written.extend_from_slice(&input[index..index + written]);
                Poll::Ready(Ok(written))
            }
            DrainStep::Pending => {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
            DrainStep::Error(error) => Poll::Ready(Err(TransferError::from_io(error, TransferProgress::Exact(0)))),
            DrainStep::UnknownError(error) => {
                Poll::Ready(Err(TransferError::from_io(error, TransferProgress::AtLeast(0))))
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        let mut state = self.get_mut().0.borrow_mut();
        state.flush_calls += 1;
        if state.fail_flush {
            Poll::Ready(Err(TransferError::from_io(
                io::Error::other("scripted inner flush error"),
                TransferProgress::Exact(0),
            )))
        } else {
            Poll::Ready(Ok(()))
        }
    }
}

impl AsyncClose for DrainAccountingOutput {
    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        let mut state = self.get_mut().0.borrow_mut();
        state.close_calls += 1;
        if state.unknown_close_report {
            Poll::Ready(Err(TransferError::from_io(
                io::Error::other("scripted invalid close report"),
                TransferProgress::AtLeast(0),
            )))
        } else if let Some(error) = state.terminal_close_error.take() {
            Poll::Ready(Err(error))
        } else if state.fail_close {
            Poll::Ready(Err(TransferError::from_io(
                io::Error::other("scripted inner close error"),
                TransferProgress::Exact(0),
            )))
        } else {
            Poll::Ready(Ok(()))
        }
    }
}

struct OverreportedMirrorDrainOutput {
    calls: Rc<Cell<usize>>,
}

impl AsyncOutput for OverreportedMirrorDrainOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        unreachable!("the safe write override must be used")
    }

    fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, input: &[u8]) -> Poll<TransferResult<usize>> {
        self.calls.set(self.calls.get() + 1);
        let primary = TransferError::from_io(
            io::Error::new(io::ErrorKind::PermissionDenied, "mirror primary failure"),
            TransferProgress::Exact(0),
        );
        let branch = TransferError::from_io(
            io::Error::new(io::ErrorKind::BrokenPipe, "mirror branch failure"),
            TransferProgress::Exact(0),
        );
        Poll::Ready(Err(TransferError::mirror(
            Some(primary),
            Some(branch),
            TransferProgress::Exact(0),
            TransferProgress::Exact(input.len() + 1),
        )
        .expect("both mirror causes are present")))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

fn drain_accounting_output(
    steps: Vec<DrainStep>,
    fail_flush: bool,
    fail_close: bool,
) -> (
    Pin<Box<AsyncBufferedOutput<DrainAccountingOutput>>>,
    Rc<RefCell<DrainState>>,
) {
    let state = Rc::new(RefCell::new(DrainState {
        steps: VecDeque::from(steps),
        fail_flush,
        fail_close,
        ..DrainState::default()
    }));
    (
        Box::pin(AsyncBufferedOutput::with_capacity(
            DrainAccountingOutput(Rc::clone(&state)),
            8,
        )),
        state,
    )
}

type BoxedDrainAccountingOutput = Pin<Box<AsyncBufferedOutput<BoxAsyncOutput<DrainAccountingOutput>>>>;
type DrainStateHandle = Rc<RefCell<DrainState>>;

fn boxed_drain_accounting_output(
    steps: Vec<DrainStep>,
    fail_close: bool,
) -> (BoxedDrainAccountingOutput, DrainStateHandle) {
    let state = Rc::new(RefCell::new(DrainState {
        steps: VecDeque::from(steps),
        fail_close,
        ..DrainState::default()
    }));
    let terminal = BoxAsyncOutput::new(Box::new(DrainAccountingOutput(Rc::clone(&state))));
    (Box::pin(AsyncBufferedOutput::with_capacity(terminal, 8)), state)
}

fn buffer_boxed_abc(output: &mut Pin<Box<AsyncBufferedOutput<BoxAsyncOutput<DrainAccountingOutput>>>>) {
    assert!(matches!(
        unsafe { output.as_mut().poll_write_unchecked(&mut context(), b"abc", 0, 3) },
        Poll::Ready(Ok(3))
    ));
}

fn buffer_abc(output: &mut Pin<Box<AsyncBufferedOutput<DrainAccountingOutput>>>) {
    assert!(matches!(
        unsafe { output.as_mut().poll_write_unchecked(&mut context(), b"abc", 0, 3) },
        Poll::Ready(Ok(3))
    ));
}

fn assert_close_leaf_identity(error: &TransferError, expected_code: i32) {
    let mut deepest = error;
    while let Some((_, cause)) = deepest.close_details() {
        deepest = cause;
    }
    let raw = error.raw_io_error().expect("top-level original I/O leaf");
    let deepest_raw = deepest.raw_io_error().expect("deepest close I/O leaf");
    assert_eq!(Some(expected_code), raw.raw_os_error());
    assert!(std::ptr::eq(raw, deepest_raw));
}

fn assert_invalid_terminal_close_identity(error: &TransferError, expected_code: i32) {
    assert_eq!(io::ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::AtLeast(0), error.progress());
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    let mut terminal_cause = None;
    while let Some(current) = source {
        if let Some(TransferError::Io { cause, .. }) = current.downcast_ref::<TransferError>()
            && cause.raw_os_error() == Some(expected_code)
        {
            terminal_cause = Some(cause);
            break;
        }
        source = current.source();
    }
    let cause = terminal_cause.expect("source chain should reach original terminal TransferError I/O cause");
    assert_eq!(
        Some(expected_code),
        error.raw_io_error().and_then(io::Error::raw_os_error)
    );
    let raw = error.raw_io_error().expect("original terminal I/O leaf");
    assert!(std::ptr::eq(raw, cause));
}

fn terminal_close_output(
    steps: Vec<DrainStep>,
    terminal_progress: TransferProgress,
) -> (
    Pin<Box<AsyncBufferedOutput<DrainAccountingOutput>>>,
    Rc<RefCell<DrainState>>,
) {
    let (mut output, state) = drain_accounting_output(steps, false, false);
    state.borrow_mut().terminal_close_error = Some(TransferError::from_io(
        io::Error::from_raw_os_error(13),
        terminal_progress,
    ));
    buffer_abc(&mut output);
    (output, state)
}

fn nested_terminal_close_output() -> (
    AsyncBufferedOutput<AsyncBufferedOutput<DrainAccountingOutput>>,
    Rc<RefCell<DrainState>>,
) {
    let (inner, state) = drain_accounting_output(vec![DrainStep::Accept(3)], false, false);
    state.borrow_mut().terminal_close_error = Some(TransferError::from_io(
        io::Error::from_raw_os_error(13),
        TransferProgress::Exact(0),
    ));
    let mut output = AsyncBufferedOutput::with_capacity(*Pin::into_inner(inner), 8);
    assert!(matches!(
        unsafe { Pin::new(&mut output).poll_write_unchecked(&mut context(), b"abc", 0, 3) },
        Poll::Ready(Ok(3))
    ));
    (output, state)
}

#[test]
fn test_direct_bare_close_traverses_terminal_close_diagnostic() {
    let (mut output, state) = terminal_close_output(vec![DrainStep::Accept(3)], TransferProgress::Exact(0));
    let error = match output.as_mut().poll_close(&mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("bare close should retain terminal failure: {other:?}"),
    };
    assert_close_leaf_identity(&error, 13);
    assert_eq!(TransferProgress::Exact(3), error.close_details().unwrap().0);
    assert_eq!(b"abc", state.borrow().written.as_slice());
    assert_eq!(1, state.borrow().write_calls);
    assert_eq!(1, state.borrow().close_calls);
}

#[test]
fn test_direct_named_close_traverses_terminal_close_diagnostic() {
    let (output, state) = terminal_close_output(vec![DrainStep::Accept(3)], TransferProgress::Exact(0));
    let mut output = std::pin::pin!(AsyncCountingOutput::new(*Pin::into_inner(output)));
    let future = output.as_mut().get_mut().close_async();
    let error = {
        let mut future = std::pin::pin!(future);
        match Future::poll(future.as_mut(), &mut context()) {
            Poll::Ready(Err(error)) => error,
            other => panic!("named close should retain terminal failure: {other:?}"),
        }
    };
    assert_close_leaf_identity(&error, 13);
    assert_eq!(TransferProgress::Exact(3), error.close_details().unwrap().0);
    assert_eq!(b"abc", state.borrow().written.as_slice());
    assert_eq!(1, state.borrow().write_calls);
    assert_eq!(1, state.borrow().close_calls);
}

#[test]
fn test_direct_bare_terminal_close_normalizes_unknown_progress_and_preserves_leaf() {
    for progress in [TransferProgress::AtLeast(0), TransferProgress::Exact(1)] {
        let (mut output, state) = terminal_close_output(vec![DrainStep::Accept(3)], progress);
        let error = match output.as_mut().poll_close(&mut context()) {
            Poll::Ready(Err(error)) => error,
            other => panic!("bare close should retain terminal failure: {other:?}"),
        };
        assert_invalid_terminal_close_identity(&error, 13);
        assert_eq!(TransferProgress::Exact(3), error.close_details().unwrap().0);
        assert_eq!(b"abc", state.borrow().written.as_slice());
        assert_eq!(1, state.borrow().write_calls);
        assert_eq!(1, state.borrow().close_calls);
    }
}

#[test]
fn test_direct_named_terminal_close_normalizes_unknown_progress_and_preserves_leaf() {
    for progress in [TransferProgress::AtLeast(0), TransferProgress::Exact(1)] {
        let (output, state) = terminal_close_output(vec![DrainStep::Accept(3)], progress);
        let mut output = std::pin::pin!(AsyncCountingOutput::new(*Pin::into_inner(output)));
        let future = output.as_mut().get_mut().close_async();
        let error = {
            let mut future = std::pin::pin!(future);
            match Future::poll(future.as_mut(), &mut context()) {
                Poll::Ready(Err(error)) => error,
                other => panic!("named close should retain terminal failure: {other:?}"),
            }
        };
        assert_invalid_terminal_close_identity(&error, 13);
        assert_eq!(TransferProgress::Exact(3), error.close_details().unwrap().0);
        assert_eq!(b"abc", state.borrow().written.as_slice());
        assert_eq!(1, state.borrow().write_calls);
        assert_eq!(1, state.borrow().close_calls);
    }
}

#[test]
fn test_nested_bare_close_traverses_terminal_close_diagnostic() {
    let (output, state) = nested_terminal_close_output();
    let mut output = std::pin::pin!(output);
    let error = match output.as_mut().poll_close(&mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("nested bare close should retain terminal failure: {other:?}"),
    };
    assert_close_leaf_identity(&error, 13);
    assert_eq!(b"abc", state.borrow().written.as_slice());
    assert_eq!(1, state.borrow().write_calls);
    assert_eq!(1, state.borrow().close_calls);
}

#[test]
fn test_nested_named_close_traverses_terminal_close_diagnostic() {
    let (output, state) = nested_terminal_close_output();
    let mut output = std::pin::pin!(output);
    let future = output.as_mut().get_mut().close_async();
    let error = {
        let mut future = std::pin::pin!(future);
        match Future::poll(future.as_mut(), &mut context()) {
            Poll::Ready(Err(error)) => error,
            other => panic!("nested named close should retain terminal failure: {other:?}"),
        }
    };
    assert_close_leaf_identity(&error, 13);
    assert_eq!(b"abc", state.borrow().written.as_slice());
    assert_eq!(1, state.borrow().write_calls);
    assert_eq!(1, state.borrow().close_calls);
}

#[test]
fn test_flush_future_accumulates_buffer_drain_across_pending() {
    let (mut output, state) = drain_accounting_output(
        vec![DrainStep::Accept(2), DrainStep::Pending, DrainStep::Accept(1)],
        true,
        false,
    );
    buffer_abc(&mut output);
    let future = output.as_mut().get_mut().flush_async();
    let mut future = std::pin::pin!(future);
    let mut cx = context();

    assert!(matches!(Future::poll(future.as_mut(), &mut cx), Poll::Pending));
    assert_eq!(b"ab", state.borrow().written.as_slice());
    match Future::poll(future.as_mut(), &mut cx) {
        Poll::Ready(Err(error)) => {
            assert_eq!(io::ErrorKind::Other, error.kind());
            assert_eq!(TransferProgress::Exact(3), error.progress());
            assert!(error_chain_contains(&error, "scripted inner flush error"));
            assert!(error.close_details().is_none());
        }
        _ => panic!("flush should fail after draining the remaining item"),
    }
    assert_eq!(b"abc", state.borrow().written.as_slice());
    assert_eq!(3, state.borrow().write_calls);
    assert_eq!(1, state.borrow().flush_calls);
}

#[test]
fn test_nested_flush_preserves_inner_confirmed_progress() {
    let (inner, state) = drain_accounting_output(vec![DrainStep::Accept(1), DrainStep::Accept(0)], false, false);
    let inner = *Pin::into_inner(inner);
    let mut output = Box::pin(AsyncBufferedOutput::with_capacity(inner, 8));
    let mut cx = context();
    assert!(matches!(
        unsafe { Pin::new(output.as_mut().get_mut().inner_mut()).poll_write_unchecked(&mut cx, b"abc", 0, 3) },
        Poll::Ready(Ok(3))
    ));

    let error = match output.as_mut().poll_flush(&mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("inner buffered flush should fail after a short write: {other:?}"),
    };

    assert_eq!(io::ErrorKind::WriteZero, error.kind());
    assert_eq!(TransferProgress::Exact(1), error.progress());
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert_eq!(b"bc", output.as_ref().get_ref().inner().pending());
}

#[test]
fn test_nested_flush_preserves_unknown_inner_effect_lower_bound() {
    let (inner, state) = drain_accounting_output(
        vec![DrainStep::UnknownError(io::Error::other("unknown inner write effect"))],
        false,
        false,
    );
    let inner = *Pin::into_inner(inner);
    let mut output = Box::pin(AsyncBufferedOutput::with_capacity(inner, 8));
    let mut cx = context();
    assert!(matches!(
        unsafe { Pin::new(output.as_mut().get_mut().inner_mut()).poll_write_unchecked(&mut cx, b"abc", 0, 3) },
        Poll::Ready(Ok(3))
    ));

    let error = match output.as_mut().poll_flush(&mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("inner buffered flush should preserve unknown effect: {other:?}"),
    };

    assert_eq!(TransferProgress::AtLeast(0), error.progress());
    assert!(error_chain_contains(&error, "unknown inner write effect"));
    assert!(state.borrow().written.is_empty());
    assert_eq!(b"abc", output.as_ref().get_ref().inner().pending());
}

#[test]
fn test_nested_flush_uses_local_progress_and_keeps_inner_diagnostic() {
    let (inner, state) = drain_accounting_output(vec![DrainStep::Accept(1), DrainStep::Accept(0)], false, false);
    let inner = *Pin::into_inner(inner);
    let mut output = Box::pin(AsyncBufferedOutput::with_capacity(inner, 8));
    let mut cx = context();
    assert!(matches!(
        Pin::new(output.as_mut().get_mut().inner_mut()).poll_write(&mut cx, b"z"),
        Poll::Ready(Ok(1))
    ));
    assert!(matches!(
        output.as_mut().poll_write(&mut cx, b"abc"),
        Poll::Ready(Ok(3))
    ));

    let error = match output.as_mut().poll_flush(&mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("nested flush should fail after local delivery: {other:?}"),
    };

    assert_eq!(io::ErrorKind::WriteZero, error.kind());
    assert_eq!(TransferProgress::Exact(3), error.progress());
    assert!(error_chain_contains(&error, "exactly 1"));
    assert_eq!(b"z", state.borrow().written.as_slice());
    assert_eq!(b"abc", output.as_ref().get_ref().inner().pending());
}

#[test]
fn test_nested_flush_future_does_not_count_the_same_batch_twice() {
    let (inner, state) = drain_accounting_output(vec![DrainStep::Accept(1), DrainStep::Accept(0)], false, false);
    let inner = *Pin::into_inner(inner);
    let mut output = Box::pin(AsyncBufferedOutput::with_capacity(inner, 8));
    let mut cx = context();
    assert!(matches!(
        unsafe { output.as_mut().poll_write_unchecked(&mut cx, b"abc", 0, 3) },
        Poll::Ready(Ok(3))
    ));

    let future = output.as_mut().get_mut().flush_async();
    let mut future = std::pin::pin!(future);
    let error = match Future::poll(future.as_mut(), &mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("nested flush should fail after writing one byte: {other:?}"),
    };

    assert_eq!(io::ErrorKind::WriteZero, error.kind());
    assert_eq!(TransferProgress::Exact(1), error.progress());
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert!(output.as_ref().get_ref().pending().is_empty());
    assert_eq!(b"bc", output.as_ref().get_ref().inner().pending());
}

#[test]
fn test_cancelled_flush_restart_counts_only_its_own_buffer_drain() {
    let (mut output, state) = drain_accounting_output(
        vec![DrainStep::Accept(2), DrainStep::Pending, DrainStep::Accept(1)],
        true,
        false,
    );
    buffer_abc(&mut output);
    {
        let future = output.as_mut().get_mut().flush_async();
        let mut future = std::pin::pin!(future);
        assert!(matches!(Future::poll(future.as_mut(), &mut context()), Poll::Pending));
    }
    assert_eq!(b"ab", state.borrow().written.as_slice());

    let future = output.as_mut().get_mut().flush_async();
    let mut future = std::pin::pin!(future);
    match Future::poll(future.as_mut(), &mut context()) {
        Poll::Ready(Err(error)) => {
            assert_eq!(TransferProgress::Exact(1), error.progress());
            assert!(error_chain_contains(&error, "scripted inner flush error"));
        }
        _ => panic!("restarted flush should fail after draining its remaining item"),
    }
    assert_eq!(b"abc", state.borrow().written.as_slice());
    assert_eq!(3, state.borrow().write_calls);
    assert_eq!(1, state.borrow().flush_calls);
}

#[test]
fn test_capacity_helper_retains_delivery_count_across_pending_and_resets_on_restart() {
    let (mut output, state) = drain_accounting_output(
        vec![
            DrainStep::Accept(1),
            DrainStep::Pending,
            DrainStep::Error(io::Error::new(io::ErrorKind::BrokenPipe, "capacity drain failed")),
        ],
        false,
        false,
    );
    assert_eq!(
        3,
        drive_output(|cx| unsafe { output.as_mut().poll_write_unchecked(cx, b"abc", 0, 3) })
    );
    // Fill the remaining capacity so the helper must drain the old window.
    assert_eq!(
        2,
        drive_output(|cx| unsafe { output.as_mut().poll_write_unchecked(cx, b"de", 0, 2) })
    );

    let error = {
        let mut operation = std::pin::pin!(output.as_mut().get_mut().ensure_spare_capacity_async(5));
        let mut cx = context();
        assert!(matches!(Future::poll(operation.as_mut(), &mut cx), Poll::Pending));
        match Future::poll(operation.as_mut(), &mut cx) {
            Poll::Ready(Err(error)) => error,
            other => panic!("capacity helper should fail after pending: {other:?}"),
        }
    };
    assert_eq!(io::ErrorKind::BrokenPipe, error.kind());
    assert_eq!(TransferProgress::Exact(1), error.progress());
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert_eq!(b"bcde", output.as_ref().get_ref().pending());
}

#[test]
fn test_cancelled_capacity_helper_restart_does_not_repeat_delivery() {
    let (mut output, state) = drain_accounting_output(
        vec![
            DrainStep::Accept(1),
            DrainStep::Pending,
            DrainStep::Error(io::Error::new(io::ErrorKind::BrokenPipe, "capacity drain failed")),
        ],
        false,
        false,
    );
    drive_output(|cx| unsafe { output.as_mut().poll_write_unchecked(cx, b"abc", 0, 3) });
    drive_output(|cx| unsafe { output.as_mut().poll_write_unchecked(cx, b"de", 0, 2) });
    {
        let mut cancelled = std::pin::pin!(output.as_mut().get_mut().ensure_spare_capacity_async(5));
        assert!(matches!(
            Future::poll(cancelled.as_mut(), &mut context()),
            Poll::Pending
        ));
    }

    let error = {
        let mut restarted = std::pin::pin!(output.as_mut().get_mut().ensure_spare_capacity_async(5));
        match Future::poll(restarted.as_mut(), &mut context()) {
            Poll::Ready(Err(error)) => error,
            other => {
                panic!("restarted capacity helper should report the scripted failure: {other:?}")
            }
        }
    };
    assert_eq!(io::ErrorKind::BrokenPipe, error.kind());
    assert_eq!(TransferProgress::Exact(0), error.progress());
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert_eq!(b"bcde", output.as_ref().get_ref().pending());
}

#[test]
fn test_close_future_drains_then_reports_same_poll_close_failure() {
    let (mut output, state) = drain_accounting_output(vec![DrainStep::Accept(3)], false, true);
    buffer_abc(&mut output);
    let future = output.as_mut().get_mut().close_async();
    let mut future = std::pin::pin!(future);

    match Future::poll(future.as_mut(), &mut context()) {
        Poll::Ready(Err(error)) => {
            assert_eq!(io::ErrorKind::Other, error.kind());
            assert_eq!(TransferProgress::Exact(0), error.progress());
            assert!(error_chain_contains(&error, "scripted inner close error"));
            let (delivered, close_error) = error.close_details().expect("close details");
            assert_eq!(TransferProgress::Exact(3), delivered);
            assert_eq!(TransferProgress::Exact(0), close_error.progress());
            assert_eq!(io::ErrorKind::Other, close_error.kind());
        }
        _ => panic!("close should fail after draining in this poll"),
    }
    let state = state.borrow();
    assert_eq!(b"abc", state.written.as_slice());
    assert_eq!(1, state.write_calls);
    assert_eq!(1, state.close_calls);
}

#[test]
fn test_close_future_retains_buffered_progress_after_pending_before_close_failure() {
    let (mut output, state) = drain_accounting_output(
        vec![DrainStep::Accept(1), DrainStep::Pending, DrainStep::Accept(2)],
        false,
        true,
    );
    buffer_abc(&mut output);
    let future = output.as_mut().get_mut().close_async();
    let mut future = std::pin::pin!(future);
    assert!(matches!(Future::poll(future.as_mut(), &mut context()), Poll::Pending));
    let error = match Future::poll(future.as_mut(), &mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("close should fail after the pending drain completes: {other:?}"),
    };

    assert_eq!(TransferProgress::Exact(0), error.progress());
    let (delivered, close_error) = error.close_details().expect("close details");
    assert_eq!(TransferProgress::Exact(3), delivered);
    assert_eq!(io::ErrorKind::Other, close_error.kind());
    assert_eq!(b"abc", state.borrow().written.as_slice());
    assert_eq!(1, state.borrow().close_calls);
}

#[test]
fn test_close_drain_failure_preserves_prefix_and_skips_inner_close() {
    let (mut output, state) = drain_accounting_output(
        vec![
            DrainStep::Accept(1),
            DrainStep::Error(io::Error::new(io::ErrorKind::BrokenPipe, "drain failed")),
        ],
        false,
        true,
    );
    buffer_abc(&mut output);
    {
        let future = output.as_mut().get_mut().close_async();
        let mut future = std::pin::pin!(future);
        let error = match Future::poll(future.as_mut(), &mut context()) {
            Poll::Ready(Err(error)) => error,
            other => panic!("close drain should fail after one item: {other:?}"),
        };
        assert_eq!(io::ErrorKind::BrokenPipe, error.kind());
        assert_eq!(TransferProgress::Exact(1), error.progress());
        assert!(error.close_details().is_none());
        assert!(matches!(error, TransferError::Drain { .. }));
    };
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert_eq!(b"bc", output.as_ref().get_ref().pending());
    assert_eq!(0, state.borrow().close_calls);
}

#[test]
fn test_flush_drain_write_zero_preserves_exact_prefix_and_retries_suffix() {
    let (mut output, state) = drain_accounting_output(vec![DrainStep::Accept(1), DrainStep::Accept(0)], false, false);
    buffer_abc(&mut output);
    {
        let future = output.as_mut().get_mut().flush_async();
        let mut future = std::pin::pin!(future);
        let error = match Future::poll(future.as_mut(), &mut context()) {
            Poll::Ready(Err(error)) => error,
            other => panic!("flush should report zero progress after one item: {other:?}"),
        };
        assert_eq!(io::ErrorKind::WriteZero, error.kind());
        assert_eq!(TransferProgress::Exact(1), error.progress());
        assert!(matches!(error, TransferError::Drain { .. }));
        assert!(error.close_details().is_none());
    };
    assert_eq!(b"bc", output.as_ref().get_ref().pending());

    drive_output(|cx| output.as_mut().poll_flush(cx));
    assert_eq!(b"abc", state.borrow().written.as_slice());
}

#[test]
fn test_flush_drain_exact_zero_error_preserves_original_kind_and_prefix() {
    let (mut output, state) = drain_accounting_output(
        vec![
            DrainStep::Accept(1),
            DrainStep::Error(io::Error::new(io::ErrorKind::BrokenPipe, "inner drain failed")),
        ],
        false,
        false,
    );
    buffer_abc(&mut output);
    {
        let future = output.as_mut().get_mut().flush_async();
        let mut future = std::pin::pin!(future);
        let error = match Future::poll(future.as_mut(), &mut context()) {
            Poll::Ready(Err(error)) => error,
            other => panic!("flush should retain the inner zero-progress error: {other:?}"),
        };
        assert_eq!(io::ErrorKind::BrokenPipe, error.kind());
        assert_eq!(TransferProgress::Exact(1), error.progress());
        assert!(matches!(error, TransferError::Drain { .. }));
    };
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert_eq!(b"bc", output.as_ref().get_ref().pending());
    drive_output(|cx| output.as_mut().poll_flush(cx));
    assert_eq!(b"abc", state.borrow().written.as_slice());
}

#[test]
fn test_close_drain_write_zero_preserves_exact_prefix_and_retries_suffix() {
    let (mut output, state) = drain_accounting_output(vec![DrainStep::Accept(1), DrainStep::Accept(0)], false, false);
    buffer_abc(&mut output);
    {
        let future = output.as_mut().get_mut().close_async();
        let mut future = std::pin::pin!(future);
        let error = match Future::poll(future.as_mut(), &mut context()) {
            Poll::Ready(Err(error)) => error,
            other => panic!("close should report zero progress after one item: {other:?}"),
        };
        assert_eq!(io::ErrorKind::WriteZero, error.kind());
        assert_eq!(TransferProgress::Exact(1), error.progress());
        assert!(matches!(error, TransferError::Drain { .. }));
    };
    assert_eq!(b"bc", output.as_ref().get_ref().pending());
    assert_eq!(0, state.borrow().close_calls);

    drive_output(|cx| output.as_mut().poll_close(cx));
    assert_eq!(b"abc", state.borrow().written.as_slice());
    assert_eq!(1, state.borrow().close_calls);
}

#[test]
fn test_close_drain_exact_zero_error_preserves_original_kind_and_prefix() {
    let (mut output, state) = drain_accounting_output(
        vec![
            DrainStep::Accept(1),
            DrainStep::Error(io::Error::new(io::ErrorKind::BrokenPipe, "inner drain failed")),
        ],
        false,
        false,
    );
    buffer_abc(&mut output);
    {
        let future = output.as_mut().get_mut().close_async();
        let mut future = std::pin::pin!(future);
        let error = match Future::poll(future.as_mut(), &mut context()) {
            Poll::Ready(Err(error)) => error,
            other => panic!("close should retain the inner zero-progress error: {other:?}"),
        };
        assert_eq!(io::ErrorKind::BrokenPipe, error.kind());
        assert_eq!(TransferProgress::Exact(1), error.progress());
        assert!(matches!(error, TransferError::Drain { .. }));
    };
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert_eq!(b"bc", output.as_ref().get_ref().pending());
    assert_eq!(0, state.borrow().close_calls);
    drive_output(|cx| output.as_mut().poll_close(cx));
    assert_eq!(b"abc", state.borrow().written.as_slice());
    assert_eq!(1, state.borrow().close_calls);
}

#[test]
fn test_close_unknown_drain_error_keeps_confirmed_lower_bound() {
    let (mut output, state) = drain_accounting_output(
        vec![
            DrainStep::Accept(1),
            DrainStep::UnknownError(io::Error::new(io::ErrorKind::BrokenPipe, "unknown drain outcome")),
        ],
        false,
        true,
    );
    buffer_abc(&mut output);
    let future = output.as_mut().get_mut().close_async();
    let mut future = std::pin::pin!(future);
    let error = match Future::poll(future.as_mut(), &mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("unknown drain error should be returned: {other:?}"),
    };

    assert_eq!(io::ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::AtLeast(1), error.progress());
    assert!(error_chain_contains(&error, "unknown drain outcome"));
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert_eq!(b"bc", output.as_ref().get_ref().pending());
    assert_eq!(0, state.borrow().close_calls);
}

#[test]
fn test_mirror_overreport_latches_before_consuming_buffered_suffix() {
    let calls = Rc::new(Cell::new(0));
    let inner = OverreportedMirrorDrainOutput {
        calls: Rc::clone(&calls),
    };
    let mut output = Box::pin(AsyncBufferedOutput::with_capacity(inner, 4));
    let mut cx = context();
    assert!(matches!(
        unsafe { output.as_mut().poll_write_unchecked(&mut cx, b"abc", 0, 3) },
        Poll::Ready(Ok(3))
    ));

    let error = match output.as_mut().poll_flush(&mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("mirror overreport should fail the drain: {other:?}"),
    };
    assert_eq!(io::ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::AtLeast(0), error.progress());
    assert!(error_chain_contains(&error, "mirror primary failure"));
    assert_eq!(b"abc", output.pending());
    assert_eq!(1, calls.get());

    let recovery = match output.as_mut().poll_flush(&mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("indeterminate drain must block repeat send: {other:?}"),
    };
    assert!(matches!(recovery, TransferError::RecoveryRequired { .. }));
    assert_eq!(TransferProgress::Exact(0), recovery.progress());
    assert_eq!(1, calls.get());
    assert_eq!(b"abc", output.pending());
}

struct ExactPartialThenSuccessOutput {
    calls: usize,
    written: Vec<u8>,
}

impl AsyncOutput for ExactPartialThenSuccessOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("the safe poll_write override should be used")
    }

    fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, input: &[u8]) -> Poll<TransferResult<usize>> {
        let this = self.get_mut();
        this.calls += 1;
        if this.calls == 1 {
            this.written.extend_from_slice(&input[..2]);
            Poll::Ready(Err(TransferError::from_io(
                io::Error::other("exact partial acceptance"),
                TransferProgress::Exact(2),
            )))
        } else {
            this.written.extend_from_slice(input);
            Poll::Ready(Ok(input.len()))
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_async_flush_latches_positive_failed_poll_without_consuming_window() {
    let inner = ExactPartialThenSuccessOutput {
        calls: 0,
        written: Vec::new(),
    };
    let mut output = Box::pin(AsyncBufferedOutput::with_capacity(inner, 8));
    let mut cx = context();
    assert!(matches!(
        unsafe { output.as_mut().poll_write_unchecked(&mut cx, b"abc", 0, 3) },
        Poll::Ready(Ok(3))
    ));

    match output.as_mut().poll_flush(&mut cx) {
        Poll::Ready(Err(error)) => {
            assert_eq!(io::ErrorKind::InvalidData, error.kind());
            assert_eq!(TransferProgress::AtLeast(0), error.progress());
            assert!(error_chain_contains(&error, "exact partial acceptance"));
        }
        _ => panic!("positive failed-poll progress should be rejected"),
    }
    assert_eq!(b"abc", output.pending());
    assert_eq!(2, output.inner().written.len());

    let recovery = match output.as_mut().poll_flush(&mut cx) {
        Poll::Ready(Err(error)) => error,
        _ => panic!("uncertain delivery must block another drain"),
    };
    assert!(matches!(recovery, TransferError::RecoveryRequired { .. }));
    assert_eq!(1, output.inner().calls);
}

#[test]
fn test_async_flush_preserves_short_success_before_zero_progress_failure() {
    let (mut output, state) = drain_accounting_output(
        vec![
            DrainStep::Accept(1),
            DrainStep::Error(io::Error::other("zero progress after short success")),
        ],
        false,
        false,
    );
    buffer_abc(&mut output);
    let error = match output.as_mut().poll_flush(&mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("the second drain poll should fail: {other:?}"),
    };
    assert_eq!(TransferProgress::Exact(1), error.progress());
    assert_eq!(b"bc", output.as_ref().get_ref().pending());
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert_eq!(2, state.borrow().write_calls);

    assert!(matches!(
        output.as_mut().poll_flush(&mut context()),
        Poll::Ready(Ok(()))
    ));
    assert_eq!(b"abc", state.borrow().written.as_slice());
    assert_eq!(3, state.borrow().write_calls);
    assert!(output.as_ref().get_ref().pending().is_empty());
}

#[test]
fn test_buffered_output_preserves_ordinary_permission_denied_from_flush() {
    let mut wrapper = Box::pin(AsyncBufferedOutput::with_capacity(OrdinaryErrorOutput, 4));
    let mut cx = context();
    assert!(matches!(
        unsafe { wrapper.as_mut().poll_write_unchecked(&mut cx, b"ab", 0, 2) },
        Poll::Ready(Ok(2))
    ));
    match wrapper.as_mut().poll_flush(&mut cx) {
        Poll::Ready(Err(error)) => {
            assert_eq!(io::ErrorKind::PermissionDenied, error.kind());
            assert_eq!(
                "buffered output permission marker",
                error
                    .raw_io_error()
                    .expect("structured error retains its I/O cause")
                    .to_string()
            );
        }
        _ => panic!("expected original PermissionDenied error"),
    }
    assert_eq!(b"ab", wrapper.pending());
}

impl AsyncClose for ForbiddenOutput {
    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_buffered_output_normalizes_forbidden_error_from_drain() {
    let mut wrapper = Box::pin(AsyncBufferedOutput::with_capacity(ForbiddenOutput, 4));
    let mut cx = context();
    assert!(matches!(
        unsafe { wrapper.as_mut().poll_write_unchecked(&mut cx, b"ab", 0, 2) },
        Poll::Ready(Ok(2))
    ));
    assert_invalid_data_source(wrapper.as_mut().poll_flush(&mut cx));
    assert_eq!(b"ab", wrapper.pending());
}

#[test]
fn test_buffered_output_normalizes_forbidden_error_from_capacity_helper() {
    let mut wrapper = Box::pin(AsyncBufferedOutput::with_capacity(ForbiddenOutput, 4));
    let mut cx = context();
    assert!(matches!(
        unsafe { wrapper.as_mut().poll_write_unchecked(&mut cx, b"ab", 0, 2) },
        Poll::Ready(Ok(2))
    ));
    assert_invalid_data_source(wrapper.as_mut().poll_ensure_spare_capacity(&mut cx, 3));
    assert_eq!(b"ab", wrapper.pending());
}

#[test]
fn test_buffered_output_normalizes_forbidden_error_from_capacity_async_helper() {
    let mut wrapper = Box::pin(AsyncBufferedOutput::with_capacity(ForbiddenOutput, 4));
    let mut cx = context();
    assert!(matches!(
        unsafe { wrapper.as_mut().poll_write_unchecked(&mut cx, b"ab", 0, 2) },
        Poll::Ready(Ok(2))
    ));
    let result = {
        let future = wrapper.as_mut().get_mut().ensure_spare_capacity_async(3);
        let mut future = std::pin::pin!(future);
        std::future::Future::poll(future.as_mut(), &mut cx)
    };
    assert_invalid_data_source(result);
    assert_eq!(b"ab", wrapper.pending());
}

#[test]
fn test_buffered_output_normalizes_forbidden_error_from_flush_async() {
    let mut wrapper = Box::pin(AsyncBufferedOutput::with_capacity(ForbiddenOutput, 4));
    let mut cx = context();
    assert!(matches!(
        unsafe { wrapper.as_mut().poll_write_unchecked(&mut cx, b"ab", 0, 2) },
        Poll::Ready(Ok(2))
    ));
    let result = {
        let future = wrapper.as_mut().get_mut().flush_async();
        let mut future = std::pin::pin!(future);
        std::future::Future::poll(future.as_mut(), &mut cx)
    };
    assert_invalid_data_source(result);
    assert_eq!(b"ab", wrapper.pending());
}

#[test]
fn test_buffered_output_normalizes_forbidden_error_from_close_async() {
    let mut wrapper = Box::pin(AsyncBufferedOutput::with_capacity(ForbiddenOutput, 4));
    let mut cx = context();
    assert!(matches!(
        unsafe { wrapper.as_mut().poll_write_unchecked(&mut cx, b"ab", 0, 2) },
        Poll::Ready(Ok(2))
    ));
    let result = {
        let future = wrapper.as_mut().get_mut().close_async();
        let mut future = std::pin::pin!(future);
        std::future::Future::poll(future.as_mut(), &mut cx)
    };
    assert_invalid_data_source(result);
    assert_eq!(b"ab", wrapper.pending());
}

#[test]
fn test_buffered_output_normalizes_forbidden_error_from_close() {
    let mut wrapper = Box::pin(AsyncBufferedOutput::with_capacity(ForbiddenOutput, 4));
    let mut cx = context();
    assert!(matches!(
        unsafe { wrapper.as_mut().poll_write_unchecked(&mut cx, b"ab", 0, 2) },
        Poll::Ready(Ok(2))
    ));
    assert_invalid_data_source(AsyncClose::poll_close(wrapper.as_mut(), &mut cx));
    assert_eq!(b"ab", wrapper.pending());
}

#[test]
fn test_buffered_output_keeps_pending_suffix_after_prefix_then_forbidden_error() {
    for kind in [io::ErrorKind::WouldBlock, io::ErrorKind::Interrupted] {
        let mut wrapper = Box::pin(AsyncBufferedOutput::with_capacity(
            PrefixThenForbiddenOutput::new(kind),
            4,
        ));
        let mut cx = context();
        assert!(matches!(
            unsafe { wrapper.as_mut().poll_write_unchecked(&mut cx, b"abc", 0, 3) },
            Poll::Ready(Ok(3))
        ));

        assert_invalid_data_cause(wrapper.as_mut().poll_flush(&mut cx), "buffered output prefix marker");
        assert_eq!(b"a", wrapper.inner().accepted());
        assert_eq!(b"bc", wrapper.pending());

        assert_invalid_data_cause(wrapper.as_mut().poll_flush(&mut cx), "buffered output prefix marker");
        assert_eq!(b"a", wrapper.inner().accepted());
        assert_eq!(b"bc", wrapper.pending());
    }
}

#[test]
fn test_async_buffered_output_try_with_capacity_reports_allocation_failure() {
    assert!(
        AsyncBufferedOutput::try_with_capacity(TestOutput, usize::MAX).is_err(),
        "an unallocatable capacity should return an allocation error"
    );
}

struct OverreportOutput {
    overreport: bool,
    overreport_after_first: bool,
    calls: usize,
    written: Vec<u8>,
}

impl AsyncOutput for OverreportOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("the safe poll_write override must be used")
    }

    fn poll_write(mut self: Pin<&mut Self>, _cx: &mut Context<'_>, input: &[u8]) -> Poll<TransferResult<usize>> {
        self.calls += 1;
        if self.overreport && (!self.overreport_after_first || self.calls > 1) {
            Poll::Ready(Ok(input.len() + 1))
        } else {
            let written = if self.overreport_after_first {
                input.len().min(1)
            } else {
                input.len()
            };
            self.written.extend_from_slice(&input[..written]);
            Poll::Ready(Ok(written))
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncClose for OverreportOutput {
    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

fn context() -> Context<'static> {
    Context::from_waker(Waker::noop())
}

fn assert_invalid_data(result: Poll<TransferResult<impl Sized>>) {
    match result {
        Poll::Ready(Err(error)) => assert_eq!(io::ErrorKind::InvalidData, error.kind()),
        other => panic!(
            "expected InvalidData, got poll result variant: {}",
            match other {
                Poll::Pending => "Pending",
                Poll::Ready(Ok(_)) => "Ready(Ok)",
                Poll::Ready(Err(_)) => "Ready(Err)",
            }
        ),
    }
}

fn assert_invalid_data_source(result: Poll<TransferResult<impl Sized>>) {
    match result {
        Poll::Ready(Err(error)) => {
            assert_eq!(io::ErrorKind::InvalidData, error.kind());
            assert!(error_chain_contains(&error, "buffered output marker"));
        }
        _ => panic!("expected normalized error with original cause"),
    }
}

fn assert_invalid_data_cause(result: Poll<TransferResult<impl Sized>>, marker: &str) {
    match result {
        Poll::Ready(Err(error)) => {
            assert_eq!(io::ErrorKind::InvalidData, error.kind());
            assert!(error_chain_contains(&error, marker));
        }
        _ => panic!("expected normalized error with original cause"),
    }
}

#[test]
fn test_async_buffered_output_async_buffered_overreport_drain_and_direct() {
    let inner = OverreportOutput {
        overreport: true,
        overreport_after_first: false,
        calls: 0,
        written: Vec::new(),
    };
    let mut wrapper = Box::pin(AsyncBufferedOutput::with_capacity(inner, 4));
    let mut cx = context();
    let accepted = unsafe { wrapper.as_mut().poll_write_unchecked(&mut cx, b"ab", 0, 2) };
    assert!(matches!(accepted, Poll::Ready(Ok(2))));
    assert_invalid_data(wrapper.as_mut().poll_flush(&mut cx));
    assert_eq!(b"ab", wrapper.pending());

    let inner = OverreportOutput {
        overreport: true,
        overreport_after_first: false,
        calls: 0,
        written: Vec::new(),
    };
    let mut wrapper = Box::pin(AsyncBufferedOutput::with_capacity(inner, 4));
    let result = unsafe { wrapper.as_mut().poll_write_unchecked(&mut cx, b"abcd", 0, 4) };
    assert_invalid_data(result);
    assert!(wrapper.pending().is_empty());
}

#[test]
fn test_async_buffered_output_async_buffered_overreport_recovery() {
    let inner = OverreportOutput {
        overreport: true,
        overreport_after_first: true,
        calls: 0,
        written: Vec::new(),
    };
    let mut wrapper = Box::pin(AsyncBufferedOutput::with_capacity(inner, 4));
    let mut cx = context();
    let accepted = unsafe { wrapper.as_mut().poll_write_unchecked(&mut cx, b"ab", 0, 2) };
    assert!(matches!(accepted, Poll::Ready(Ok(2))));
    assert_invalid_data(wrapper.as_mut().poll_flush(&mut cx));
    assert_eq!(b"b", wrapper.pending());
    let calls_after_uncertain_error = wrapper.as_ref().get_ref().inner().calls;
    assert_eq!(b"a", wrapper.as_ref().get_ref().inner().written.as_slice());
    wrapper.as_mut().get_mut().inner_mut().overreport = false;
    let error = match wrapper.as_mut().poll_flush(&mut cx) {
        Poll::Ready(Err(error)) => error,
        other => panic!("uncertain suffix should be rejected, got {other:?}"),
    };
    assert_eq!(TransferProgress::Exact(0), error.progress());
    assert!(matches!(error, TransferError::RecoveryRequired { .. }));
    assert_eq!(calls_after_uncertain_error, wrapper.as_ref().get_ref().inner().calls);
    assert_eq!(b"a", wrapper.as_ref().get_ref().inner().written.as_slice());
    assert_eq!(b"b", wrapper.pending());
}

struct PinnedOutputState {
    written: Vec<u8>,
    pending_write: usize,
    pending_flush: usize,
    pending_close: usize,
    flushes: usize,
    closes: usize,
}

struct PinnedOutput {
    state: Rc<RefCell<PinnedOutputState>>,
    address: Rc<Cell<Option<usize>>>,
    polls: Rc<Cell<usize>>,
    _pinned: PhantomPinned,
}

impl PinnedOutput {
    fn observe(self: Pin<&Self>) {
        let this = self.get_ref();
        let address = this as *const Self as usize;
        if let Some(previous) = this.address.get() {
            assert_eq!(previous, address);
        } else {
            this.address.set(Some(address));
        }
        this.polls.set(this.polls.get() + 1);
    }
}

impl AsyncOutput for PinnedOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        input: &[u8],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        self.as_ref().observe();
        let mut state = self.as_ref().get_ref().state.borrow_mut();
        if state.pending_write > 0 {
            state.pending_write -= 1;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        let written = count.min(2);
        state.written.extend_from_slice(&input[index..index + written]);
        Poll::Ready(Ok(written))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        self.as_ref().observe();
        let mut state = self.as_ref().get_ref().state.borrow_mut();
        state.flushes += 1;
        if state.pending_flush > 0 {
            state.pending_flush -= 1;
            cx.waker().wake_by_ref();
            Poll::Pending
        } else {
            Poll::Ready(Ok(()))
        }
    }
}

impl AsyncClose for PinnedOutput {
    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        self.as_ref().observe();
        let mut state = self.as_ref().get_ref().state.borrow_mut();
        state.closes += 1;
        if state.pending_close > 0 {
            state.pending_close -= 1;
            cx.waker().wake_by_ref();
            Poll::Pending
        } else {
            Poll::Ready(Ok(()))
        }
    }
}

fn pinned_output() -> PinnedOutput {
    PinnedOutput {
        state: Rc::new(RefCell::new(PinnedOutputState {
            written: Vec::new(),
            pending_write: 1,
            pending_flush: 1,
            pending_close: 1,
            flushes: 0,
            closes: 0,
        })),
        address: Rc::new(Cell::new(None)),
        polls: Rc::new(Cell::new(0)),
        _pinned: PhantomPinned,
    }
}

struct FlagWake(Arc<AtomicBool>);
impl Wake for FlagWake {
    fn wake(self: Arc<Self>) {
        self.0.store_seq_cst(true);
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.store_seq_cst(true);
    }
}

fn drive_output<T>(mut poll: impl FnMut(&mut Context<'_>) -> Poll<TransferResult<T>>) -> T {
    let woke = Arc::new(AtomicBool::new(false));
    let waker = Waker::from(Arc::new(FlagWake(woke.clone())));
    let mut cx = Context::from_waker(&waker);
    for _ in 0..64 {
        woke.store_seq_cst(false);
        match poll(&mut cx) {
            Poll::Ready(Ok(value)) => return value,
            Poll::Ready(Err(error)) => panic!("pinned output failed: {error}"),
            Poll::Pending => assert!(woke.load_seq_cst(), "Pending must wake"),
        }
    }
    panic!("pinned output exceeded the poll limit")
}

#[derive(Clone, Default)]
struct NonUnpinItem {
    value: u8,
    _pinned: PhantomPinned,
}

struct NonUnpinItemOutput {
    values: Vec<u8>,
    flushes: usize,
}

impl AsyncOutput for NonUnpinItemOutput {
    type Item = NonUnpinItem;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        input: &[Self::Item],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        let this = self.get_mut();
        let written = count.min(1);
        this.values
            .extend(input[index..index + written].iter().map(|item| item.value));
        Poll::Ready(Ok(written))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        self.get_mut().flushes += 1;
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_async_buffered_output_helper_accepts_non_unpin_items() {
    fn require_unpin<T: Unpin>(_: &T) {}

    let sink = NonUnpinItemOutput {
        values: Vec::new(),
        flushes: 0,
    };
    let mut output = AsyncBufferedOutput::with_capacity(sink, 4);
    require_unpin(&output);
    let values: Vec<NonUnpinItem> = (1..=3)
        .map(|value| NonUnpinItem {
            value,
            _pinned: PhantomPinned,
        })
        .collect();
    {
        let mut operation = Box::pin(async {
            output.write_fully_async(&values).await?;
            assert_eq!(output.pending().len(), 3);
            output.ensure_spare_capacity_async(4).await?;
            assert!(output.pending().is_empty());
            Ok(())
        });
        drive_output(|cx| operation.as_mut().poll(cx));
    }
    assert_eq!(output.inner().values, vec![1, 2, 3]);
    assert_eq!(output.inner().flushes, 0, "capacity helper must not flush inner output");
}

#[test]
fn test_async_buffered_output_async_buffered_non_unpin_buffered_write_flush_close() {
    let inner = pinned_output();
    let observer_address = inner.address.clone();
    let polls = inner.polls.clone();
    let state = inner.state.clone();
    let mut wrapper = Box::pin(AsyncBufferedOutput::with_capacity(inner, 4));
    let first = drive_output(|cx| unsafe { wrapper.as_mut().poll_write_unchecked(cx, b"ab", 0, 2) });
    assert_eq!(2, first);
    assert_eq!(b"ab", wrapper.pending());
    let second = drive_output(|cx| unsafe { wrapper.as_mut().poll_write_unchecked(cx, b"cdef", 0, 4) });
    assert_eq!(2, second);
    let third = drive_output(|cx| unsafe { wrapper.as_mut().poll_write_unchecked(cx, b"cdef", 2, 2) });
    assert_eq!(2, third);
    assert_eq!(b"ef", wrapper.pending());
    drive_output(|cx| wrapper.as_mut().poll_flush(cx));
    assert!(wrapper.pending().is_empty());
    drive_output(|cx| wrapper.as_mut().poll_close(cx));
    assert_eq!(b"abcdef".as_slice(), state.borrow().written.as_slice());
    assert_eq!(2, state.borrow().flushes);
    assert_eq!(2, state.borrow().closes);
    assert!(observer_address.get().is_some());
    assert!(polls.get() > 1);
}

#[test]
fn test_async_buffered_output_async_buffered_non_unpin_direct_write() {
    let inner = pinned_output();
    let observer_address = inner.address.clone();
    let polls = inner.polls.clone();
    let state = inner.state.clone();
    let mut wrapper = Box::pin(AsyncBufferedOutput::with_capacity(inner, 4));
    let written = drive_output(|cx| unsafe { wrapper.as_mut().poll_write_unchecked(cx, b"abcd", 0, 4) });
    assert_eq!(2, written);
    let written = drive_output(|cx| unsafe { wrapper.as_mut().poll_write_unchecked(cx, b"abcd", 2, 2) });
    assert_eq!(2, written);
    drive_output(|cx| wrapper.as_mut().poll_flush(cx));
    assert_eq!(b"abcd".as_slice(), state.borrow().written.as_slice());
    assert!(observer_address.get().is_some());
    assert!(polls.get() > 1);
}

#[test]
fn test_non_unpin_spare_window_advance_and_reserve() {
    let inner = pinned_output();
    let state = inner.state.clone();
    let address = inner.address.clone();
    let polls = inner.polls.clone();
    let mut output = Box::pin(AsyncBufferedOutput::with_capacity(inner, 4));
    {
        let (storage, index, count) = output.as_mut().spare_raw_parts_mut_pinned();
        assert_eq!((0, 4), (index, count));
        storage[index..index + 2].copy_from_slice(b"ab");
    }
    // SAFETY: Two initialized items fit the spare window.
    unsafe {
        output.as_mut().advance_pinned(2);
    }
    {
        let (storage, index, count) = output.as_mut().spare_raw_parts_mut_pinned();
        assert_eq!((2, 2), (index, count));
        storage[index..index + count].copy_from_slice(b"cd");
    }
    // SAFETY: The remaining two spare items were filled above.
    unsafe {
        output.as_mut().advance_pinned(2);
    }
    let before = polls.get();
    output.as_mut().try_reserve_capacity_pinned(8).expect("reserve");
    assert_eq!(before, polls.get(), "reserve performs no I/O");
    assert!(output.as_ref().get_ref().capacity() >= 8);
    assert_eq!(b"abcd", output.as_ref().get_ref().pending());
    drive_output(|cx| output.as_mut().poll_flush(cx));
    assert_eq!(b"abcd", state.borrow().written.as_slice());
    assert!(output.as_ref().get_ref().pending().is_empty());
    let first_address = address.get().expect("inner was polled");
    // SAFETY: Advancing zero always fits the spare window.
    unsafe {
        output.as_mut().advance_pinned(0);
    }
    drive_output(|cx| output.as_mut().poll_flush(cx));
    assert_eq!(Some(first_address), address.get());
}

#[test]
fn test_async_buffered_output_unchecked_zero_count_short_circuits() {
    let mut output = AsyncBufferedOutput::with_capacity(TestOutput, 1);
    let mut cx = Context::from_waker(Waker::noop());
    // SAFETY: The zero-count range is valid in the source.
    assert!(matches!(
        unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[0_u8], 0, 0) },
        Poll::Ready(Ok(0))
    ));
}

#[test]
fn test_async_buffered_output_unchecked_normalizes_inner_errors() {
    for kind in [std::io::ErrorKind::WouldBlock, std::io::ErrorKind::Interrupted] {
        let mut output = AsyncBufferedOutput::with_capacity(PrefixThenForbiddenOutput::new(kind), 1);
        let mut cx = Context::from_waker(Waker::noop());
        // SAFETY: Both one-item ranges are valid sources.
        assert!(matches!(
            unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[1], 0, 1) },
            Poll::Ready(Ok(1))
        ));
        let result = unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[2], 0, 1) };
        assert!(matches!(result, Poll::Ready(Err(ref error)) if error.kind() == std::io::ErrorKind::InvalidData));
    }
}

#[test]
fn test_bare_close_reports_drain_failure_as_nested_drain_progress() {
    let (mut output, state) = drain_accounting_output(
        vec![
            DrainStep::Accept(1),
            DrainStep::Error(io::Error::new(io::ErrorKind::BrokenPipe, "drain failed")),
        ],
        false,
        false,
    );
    buffer_abc(&mut output);

    let error = match output.as_mut().poll_close(&mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("bare close should report the drain failure: {other:?}"),
    };

    assert_eq!(io::ErrorKind::BrokenPipe, error.kind());
    assert_eq!(TransferProgress::Exact(0), error.progress());
    assert!(error.close_details().is_none());
    assert!(error_chain_contains(&error, "drain failed"));
    let mut cause = std::error::Error::source(&error);
    let mut drain_progress = None;
    while let Some(source) = cause {
        if let Some(TransferError::Drain {
            cause: drain_cause,
            progress,
        }) = source.downcast_ref::<TransferError>()
        {
            assert_eq!(io::ErrorKind::BrokenPipe, drain_cause.kind());
            drain_progress = Some(*progress);
            break;
        }
        cause = std::error::Error::source(source);
    }
    assert_eq!(Some(TransferProgress::Exact(1)), drain_progress);
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert_eq!(b"bc", output.as_ref().get_ref().pending());
    assert_eq!(2, state.borrow().write_calls);
    assert_eq!(0, state.borrow().close_calls);
}

#[test]
fn test_bare_close_preserves_latched_write_as_pre_close_recovery() {
    let (inner_output, state) = drain_accounting_output(
        vec![DrainStep::UnknownError(io::Error::other(RecoveryPayload))],
        false,
        false,
    );
    let (terminal, _) = Pin::into_inner(inner_output).into_parts();
    let mut inner = AsyncBufferedOutput::with_capacity(terminal, 1);
    let write_error = match Pin::new(&mut inner).poll_write(&mut context(), b"larger") {
        Poll::Ready(Err(error)) => error,
        other => panic!("oversized write should report the terminal failure: {other:?}"),
    };
    assert_eq!(io::ErrorKind::InvalidData, write_error.kind());
    assert_eq!(TransferProgress::AtLeast(0), write_error.progress());
    let ordinary_rejection = match Pin::new(&mut inner).poll_write(&mut context(), b"again") {
        Poll::Ready(Err(error)) => error,
        other => panic!("ordinary write should reject the latched failure: {other:?}"),
    };
    let ordinary_cause = ordinary_rejection
        .recovery_cause()
        .expect("ordinary write rejection should expose the original failure");
    assert_eq!(TransferProgress::AtLeast(0), ordinary_cause.progress());
    let write_io_error = ordinary_rejection.raw_io_error().expect("original I/O error");
    assert!(error_chain_has_payload(write_io_error));

    let direct_close = match Pin::new(&mut inner).poll_close(&mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("bare close should reject the latched write failure: {other:?}"),
    };
    assert!(matches!(direct_close, TransferError::RecoveryRequired { .. }));
    assert_eq!(io::ErrorKind::InvalidData, direct_close.kind());
    assert_eq!(TransferProgress::Exact(0), direct_close.progress());
    assert!(direct_close.close_details().is_none());
    let direct_cause = direct_close
        .recovery_cause()
        .expect("close rejection should retain the write failure");
    assert_eq!(TransferProgress::AtLeast(0), direct_cause.progress());
    assert!(std::ptr::eq(
        direct_close.raw_io_error().expect("original I/O error"),
        write_io_error,
    ));

    let mut outer = Box::pin(AsyncBufferedOutput::with_capacity(inner, 4));
    assert!(outer.as_ref().get_ref().pending().is_empty());
    let outer_close = match outer.as_mut().poll_close(&mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("outer bare close should preserve the pre-close rejection: {other:?}"),
    };
    assert!(matches!(outer_close, TransferError::RecoveryRequired { .. }));
    assert_eq!(io::ErrorKind::InvalidData, outer_close.kind());
    assert_eq!(TransferProgress::Exact(0), outer_close.progress());
    assert!(outer_close.close_details().is_none());
    let outer_cause = outer_close
        .recovery_cause()
        .expect("nested close rejection should retain the write failure");
    assert_eq!(TransferProgress::AtLeast(0), outer_cause.progress());
    assert!(std::ptr::eq(
        outer_close.raw_io_error().expect("original I/O error"),
        write_io_error,
    ));
    assert_eq!(1, state.borrow().write_calls);
    assert_eq!(0, state.borrow().close_calls);
}

#[test]
fn test_double_layer_bare_close_skips_close_after_zero_progress_drain() {
    let (inner, state) = drain_accounting_output(vec![DrainStep::Accept(1), DrainStep::Accept(0)], false, false);
    let mut output = std::pin::pin!(AsyncBufferedOutput::with_capacity(
        AsyncBufferedOutput::with_capacity(*Pin::into_inner(inner), 8),
        8,
    ));
    assert!(matches!(
        unsafe { output.as_mut().poll_write_unchecked(&mut context(), b"abc", 0, 3) },
        Poll::Ready(Ok(3))
    ));

    let error = match output.as_mut().poll_close(&mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("double-layer close should report its drain failure: {other:?}"),
    };

    assert!(error.close_details().is_none());
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert_eq!(b"bc", output.as_ref().get_ref().inner().inner().pending());
    assert_eq!(2, state.borrow().write_calls);
    assert_eq!(0, state.borrow().close_calls);
}

#[test]
fn test_counted_named_close_skips_close_after_nested_pre_close_drain_failure() {
    let (inner, state) = drain_accounting_output(
        vec![
            DrainStep::Accept(1),
            DrainStep::Error(io::Error::new(io::ErrorKind::BrokenPipe, "inner drain failed")),
        ],
        false,
        false,
    );
    let inner_buffered = AsyncBufferedOutput::with_capacity(*Pin::into_inner(inner), 8);
    let buffered = AsyncBufferedOutput::with_capacity(inner_buffered, 8);
    let mut output = Box::pin(AsyncCountingOutput::new(buffered));
    assert!(matches!(
        unsafe { output.as_mut().poll_write_unchecked(&mut context(), b"abc", 0, 3) },
        Poll::Ready(Ok(3))
    ));

    let future = output.as_mut().get_mut().close_async();
    let error = {
        let mut future = std::pin::pin!(future);
        match Future::poll(future.as_mut(), &mut context()) {
            Poll::Ready(Err(error)) => error,
            other => panic!("counted named close should report its drain failure: {other:?}"),
        }
    };

    assert_eq!(3, output.as_ref().get_ref().items_written());
    assert!(matches!(
        &error,
        TransferError::Drain {
            progress: TransferProgress::Exact(3),
            ..
        }
    ));
    assert!(error.close_details().is_none());
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert_eq!(b"bc", output.as_ref().get_ref().inner().inner().inner().pending());
    assert_eq!(2, state.borrow().write_calls);
    assert_eq!(0, state.borrow().close_calls);
    let mut source = std::error::Error::source(&error);
    let mut inner_drain_progress = None;
    while let Some(cause) = source {
        if let Some(TransferError::Drain { progress, .. }) = cause.downcast_ref::<TransferError>() {
            inner_drain_progress = Some(*progress);
        }
        source = cause.source();
    }
    assert_eq!(Some(TransferProgress::Exact(1)), inner_drain_progress);
}

#[test]
fn test_bare_close_retains_typed_actual_close_failure() {
    let (mut output, state) = drain_accounting_output(vec![DrainStep::Accept(3)], false, true);
    buffer_abc(&mut output);

    let error = match output.as_mut().poll_close(&mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("bare close should report the inner close failure: {other:?}"),
    };

    assert_eq!(io::ErrorKind::Other, error.kind());
    assert_eq!(TransferProgress::Exact(0), error.progress());
    let (delivered, close_error) = error.close_details().expect("typed close details");
    assert_eq!(TransferProgress::Exact(3), delivered);
    assert_eq!(TransferProgress::Exact(0), close_error.progress());
    assert_eq!(io::ErrorKind::Other, close_error.kind());
    assert_eq!(b"abc", state.borrow().written.as_slice());
    assert_eq!(0, output.as_ref().get_ref().pending().len());
    assert_eq!(1, state.borrow().write_calls);
    assert_eq!(1, state.borrow().close_calls);
}

#[test]
fn test_bare_nested_close_retains_outer_and_inner_drain_progress() {
    let state = Rc::new(RefCell::new(DrainState {
        steps: VecDeque::from(vec![DrainStep::Accept(1), DrainStep::Accept(0)]),
        ..DrainState::default()
    }));
    let inner = DrainAccountingOutput(Rc::clone(&state));
    let mut output = Box::pin(AsyncBufferedOutput::with_capacity(
        AsyncBufferedOutput::with_capacity(inner, 8),
        8,
    ));
    assert!(matches!(
        unsafe { output.as_mut().poll_write_unchecked(&mut context(), b"abc", 0, 3) },
        Poll::Ready(Ok(3))
    ));

    let error = match output.as_mut().poll_close(&mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("bare nested close should fail while draining: {other:?}"),
    };
    assert_eq!(io::ErrorKind::WriteZero, error.kind());
    assert_eq!(TransferProgress::Exact(0), error.progress());
    assert!(error.recovery_cause().is_none());
    assert!(error.close_details().is_none());
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(&error);
    let mut drain_progress = Vec::new();
    while let Some(cause) = current {
        if let Some(transfer_error) = cause.downcast_ref::<TransferError>() {
            if let TransferError::Drain { progress, .. } = transfer_error {
                drain_progress.push(*progress);
            }
            current = match transfer_error {
                TransferError::Io { cause, .. } | TransferError::Flush { cause, .. } => cause
                    .get_ref()
                    .map(|source| source as &(dyn std::error::Error + 'static))
                    .or_else(|| cause.source()),
                _ => transfer_error.source(),
            };
        } else {
            current = cause.source();
        }
    }
    assert_eq!(
        vec![TransferProgress::Exact(3), TransferProgress::Exact(1)],
        drain_progress
    );
    assert_eq!(
        io::ErrorKind::WriteZero,
        error.raw_io_error().expect("terminal drain I/O error").kind()
    );
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert!(output.as_ref().get_ref().pending().is_empty());
    assert_eq!(b"bc", output.as_ref().get_ref().inner().pending());
    assert_eq!(0, state.borrow().close_calls);

    assert!(matches!(
        output.as_mut().poll_close(&mut context()),
        Poll::Ready(Ok(()))
    ));
    assert_eq!(
        vec![b"abc".to_vec(), b"bc".to_vec(), b"bc".to_vec()],
        state.borrow().offered
    );
    assert_eq!(b"abc", state.borrow().written.as_slice());
    assert!(output.as_ref().get_ref().pending().is_empty());
    assert!(output.as_ref().get_ref().inner().pending().is_empty());
    assert_eq!(1, state.borrow().close_calls);
}

#[test]
fn test_bare_close_preserves_unknown_close_effect_progress() {
    let (mut output, state) = drain_accounting_output(vec![DrainStep::Accept(2)], false, false);
    buffer_abc(&mut output);
    state.borrow_mut().unknown_close_report = true;

    let error = match output.as_mut().poll_close(&mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("invalid close report should fail: {other:?}"),
    };

    assert_eq!(io::ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::AtLeast(0), error.progress());
    let (delivered, close_error) = error.close_details().expect("typed close details");
    assert_eq!(TransferProgress::Exact(3), delivered);
    assert_eq!(TransferProgress::AtLeast(0), close_error.progress());
    assert_eq!(io::ErrorKind::InvalidData, close_error.kind());
    assert_eq!(b"abc", state.borrow().written.as_slice());
    assert_eq!(1, state.borrow().close_calls);
}

#[test]
fn test_named_nested_close_tracks_each_layer_and_skips_close_after_drain_error() {
    let state = Rc::new(RefCell::new(DrainState {
        steps: VecDeque::from(vec![DrainStep::Accept(1), DrainStep::Pending, DrainStep::Accept(0)]),
        ..DrainState::default()
    }));
    let inner = DrainAccountingOutput(Rc::clone(&state));
    let mut output = Box::pin(AsyncBufferedOutput::with_capacity(
        AsyncBufferedOutput::with_capacity(inner, 8),
        8,
    ));
    assert!(matches!(
        unsafe { output.as_mut().poll_write_unchecked(&mut context(), b"abc", 0, 3) },
        Poll::Ready(Ok(3))
    ));

    assert_eq!(b"abc", output.as_ref().get_ref().pending(), "outer before poll 1");
    assert!(
        output.as_ref().get_ref().inner().pending().is_empty(),
        "inner before poll 1"
    );
    let error = {
        let future = output.as_mut().get_mut().close_async();
        let mut future = std::pin::pin!(future);
        assert!(matches!(Future::poll(future.as_mut(), &mut context()), Poll::Pending));
        assert_eq!(
            vec![b"abc".to_vec(), b"bc".to_vec()],
            state.borrow().offered,
            "bottom inputs through poll 1"
        );
        match Future::poll(future.as_mut(), &mut context()) {
            Poll::Ready(Err(error)) => error,
            other => panic!("nested close should fail while draining inner data: {other:?}"),
        }
    };

    assert_eq!(TransferProgress::Exact(3), error.progress());
    assert!(error.close_details().is_none());
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert_eq!(
        vec![b"abc".to_vec(), b"bc".to_vec(), b"bc".to_vec()],
        state.borrow().offered,
        "bottom inputs through poll 2"
    );
    assert_eq!(
        b"bc",
        output.as_ref().get_ref().inner().pending(),
        "inner suffix after future borrow ends"
    );
    assert_eq!(0, state.borrow().close_calls);
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(&error);
    let mut drain_counts = Vec::new();
    while let Some(cause) = current {
        if let Some(TransferError::Drain { progress, .. }) = cause.downcast_ref::<TransferError>() {
            drain_counts.push(*progress);
        }
        current = cause.source();
    }
    assert!(
        drain_counts.contains(&TransferProgress::Exact(3)),
        "drain counts: {drain_counts:?}"
    );
    assert!(
        drain_counts.contains(&TransferProgress::Exact(1)),
        "drain counts: {drain_counts:?}"
    );
}

#[test]
fn test_named_nested_close_reports_completed_inner_drain() {
    let (inner, state) = drain_accounting_output(
        vec![DrainStep::Accept(1), DrainStep::Pending, DrainStep::Accept(1)],
        false,
        true,
    );
    let inner_output = *Pin::into_inner(inner);
    let mut output = std::pin::pin!(AsyncBufferedOutput::with_capacity(inner_output, 8));
    assert!(matches!(
        unsafe {
            Pin::new(output.as_mut().get_unchecked_mut().inner_mut()).poll_write_unchecked(&mut context(), b"ab", 0, 2)
        },
        Poll::Ready(Ok(2))
    ));

    let error = {
        let future = output.as_mut().get_mut().close_async();
        let mut future = std::pin::pin!(future);
        assert!(matches!(Future::poll(future.as_mut(), &mut context()), Poll::Pending));
        match Future::poll(future.as_mut(), &mut context()) {
            Poll::Ready(Err(error)) => error,
            other => panic!("nested close should fail at the inner close: {other:?}"),
        }
    };

    assert_eq!(TransferProgress::Exact(0), error.progress());
    let (summary_delivered, outer_error) = error.close_details().expect("operation close summary");
    assert_eq!(TransferProgress::Exact(0), summary_delivered);
    let (outer_delivered, inner_error) = outer_error.close_details().expect("outer buffer close details");
    assert_eq!(TransferProgress::Exact(0), outer_delivered);
    let (inner_delivered, close_error) = inner_error.close_details().expect("inner buffer close details");
    assert_eq!(TransferProgress::Exact(2), inner_delivered);
    assert_eq!(io::ErrorKind::Other, close_error.kind());
    assert!(error_chain_contains(close_error, "scripted inner close error"));
    assert!(error_chain_contains(&error, "scripted inner close error"));
    assert_eq!(b"ab", state.borrow().written.as_slice());
    assert_eq!(3, state.borrow().write_calls);
    assert_eq!(1, state.borrow().close_calls);
}

#[test]
fn test_named_nested_close_preserves_details_after_invalid_terminal_report() {
    let (inner, state) = drain_accounting_output(
        vec![DrainStep::Accept(1), DrainStep::Pending, DrainStep::Accept(1)],
        false,
        false,
    );
    let inner_output = *Pin::into_inner(inner);
    let mut output = std::pin::pin!(AsyncBufferedOutput::with_capacity(inner_output, 8));
    assert!(matches!(
        unsafe {
            Pin::new(output.as_mut().get_unchecked_mut().inner_mut()).poll_write_unchecked(&mut context(), b"ab", 0, 2)
        },
        Poll::Ready(Ok(2))
    ));
    state.borrow_mut().unknown_close_report = true;

    assert!(output.as_ref().get_ref().pending().is_empty());
    assert_eq!(b"ab", output.as_ref().get_ref().inner().pending());
    let error = {
        let future = output.as_mut().get_mut().close_async();
        let mut future = std::pin::pin!(future);
        assert!(matches!(Future::poll(future.as_mut(), &mut context()), Poll::Pending));
        match Future::poll(future.as_mut(), &mut context()) {
            Poll::Ready(Err(error)) => error,
            other => panic!("nested close should reject the invalid terminal report: {other:?}"),
        }
    };

    assert_eq!(io::ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::AtLeast(0), error.progress());
    let (summary_delivered, outer_error) = error.close_details().expect("operation close summary");
    assert_eq!(TransferProgress::Exact(0), summary_delivered);
    let (outer_delivered, inner_error) = outer_error.close_details().expect("outer buffer close details");
    assert_eq!(TransferProgress::Exact(0), outer_delivered);
    let (inner_delivered, close_error) = inner_error.close_details().expect("inner buffer close details");
    assert_eq!(TransferProgress::Exact(2), inner_delivered);
    assert_eq!(io::ErrorKind::InvalidData, close_error.kind());
    assert_eq!(TransferProgress::AtLeast(0), close_error.progress());
    assert!(error_chain_contains(close_error, "scripted invalid close report"));
    assert!(error_chain_contains(&error, "scripted invalid close report"));
    assert_eq!(b"ab", state.borrow().written.as_slice());
    assert_eq!(1, state.borrow().close_calls);
}

#[test]
fn test_named_nested_close_counts_outer_pending_data_before_close_failure() {
    let (inner, state) = drain_accounting_output(vec![DrainStep::Pending, DrainStep::Accept(usize::MAX)], false, true);
    let mut inner_output = Box::pin(*Pin::into_inner(inner));
    assert!(matches!(
        unsafe { inner_output.as_mut().poll_write_unchecked(&mut context(), b"xy", 0, 2) },
        Poll::Ready(Ok(2))
    ));
    let inner_output = *Pin::into_inner(inner_output);
    let mut output = std::pin::pin!(AsyncBufferedOutput::with_capacity(inner_output, 8));
    assert!(matches!(
        unsafe { output.as_mut().poll_write_unchecked(&mut context(), b"abc", 0, 3) },
        Poll::Ready(Ok(3))
    ));

    let error = {
        let future = output.as_mut().get_mut().close_async();
        let mut future = std::pin::pin!(future);
        assert!(matches!(Future::poll(future.as_mut(), &mut context()), Poll::Pending));
        match Future::poll(future.as_mut(), &mut context()) {
            Poll::Ready(Err(error)) => error,
            other => panic!("nested close should fail at the inner close: {other:?}"),
        }
    };

    assert_eq!(TransferProgress::Exact(0), error.progress());
    let (summary_delivered, outer_error) = error.close_details().expect("operation close summary");
    assert_eq!(TransferProgress::Exact(3), summary_delivered);
    let (outer_delivered, inner_error) = outer_error.close_details().expect("outer buffer close details");
    assert_eq!(TransferProgress::Exact(3), outer_delivered);
    let (inner_delivered, close_error) = inner_error.close_details().expect("inner buffer close details");
    assert_eq!(TransferProgress::Exact(5), inner_delivered);
    assert_eq!(io::ErrorKind::Other, close_error.kind());
    assert!(error_chain_contains(close_error, "scripted inner close error"));
    assert!(error_chain_contains(&error, "scripted inner close error"));
    assert_eq!(b"xyabc", state.borrow().written.as_slice());
    assert_eq!(2, state.borrow().write_calls);
    assert_eq!(1, state.borrow().close_calls);
}

#[test]
fn test_bare_close_keeps_uncertain_drain_progress_nested() {
    let (mut output, state) = drain_accounting_output(
        vec![
            DrainStep::Accept(1),
            DrainStep::UnknownError(io::Error::new(io::ErrorKind::BrokenPipe, "uncertain drain")),
        ],
        false,
        false,
    );
    buffer_abc(&mut output);

    let error = match output.as_mut().poll_close(&mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("bare close should report the uncertain drain: {other:?}"),
    };

    assert_eq!(TransferProgress::Exact(0), error.progress());
    assert!(error.close_details().is_none());
    let mut cause = std::error::Error::source(&error);
    let mut drain_progress = None;
    while let Some(source) = cause {
        if let Some(TransferError::Drain {
            cause: drain_cause,
            progress,
        }) = source.downcast_ref::<TransferError>()
        {
            assert_eq!(io::ErrorKind::InvalidData, drain_cause.kind());
            drain_progress = Some(*progress);
            break;
        }
        cause = std::error::Error::source(source);
    }
    assert_eq!(Some(TransferProgress::AtLeast(1)), drain_progress);
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert_eq!(b"bc", output.as_ref().get_ref().pending());
    assert_eq!(0, state.borrow().close_calls);

    let (_, recovery) = Pin::into_inner(output).into_parts();
    match recovery {
        BufferedOutputRecovery::Indeterminate(buffer) => assert_eq!(b"bc", buffer.readable()),
        BufferedOutputRecovery::Pending(_) => panic!("uncertain drain must be indeterminate"),
    }
}

#[test]
fn test_boxed_buffered_close_drain_failure_skips_terminal_close() {
    let (mut output, state) = boxed_drain_accounting_output(
        vec![
            DrainStep::Accept(1),
            DrainStep::Error(io::Error::new(io::ErrorKind::BrokenPipe, "boxed drain failed")),
        ],
        true,
    );
    buffer_boxed_abc(&mut output);

    let error = match output.as_mut().poll_close(&mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("boxed close should stop at the drain failure: {other:?}"),
    };
    assert_eq!(io::ErrorKind::BrokenPipe, error.kind());
    assert_eq!(TransferProgress::Exact(0), error.progress());
    assert!(error.close_details().is_none());
    assert!(error_chain_contains(&error, "boxed drain failed"));
    let mut cause = std::error::Error::source(&error);
    let mut drain_progress = None;
    while let Some(source) = cause {
        if let Some(TransferError::Drain { progress, .. }) = source.downcast_ref::<TransferError>() {
            drain_progress = Some(*progress);
            break;
        }
        cause = std::error::Error::source(source);
    }
    assert_eq!(Some(TransferProgress::Exact(1)), drain_progress);
    assert_eq!(b"a", state.borrow().written.as_slice());
    assert_eq!(b"bc", output.as_ref().get_ref().pending());
    assert_eq!(0, state.borrow().close_calls);
}

#[test]
fn test_boxed_buffered_named_close_retains_typed_terminal_diagnostic() {
    let (mut output, state) = boxed_drain_accounting_output(vec![DrainStep::Accept(3)], true);
    buffer_boxed_abc(&mut output);
    let future = output.as_mut().get_mut().close_async();
    let mut future = std::pin::pin!(future);

    let error = match Future::poll(future.as_mut(), &mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("boxed named close should report the terminal failure: {other:?}"),
    };
    let (delivered, terminal) = error.close_details().expect("typed close details");
    assert_eq!(TransferProgress::Exact(3), delivered);
    assert_eq!(TransferProgress::Exact(0), terminal.progress());
    assert_eq!(io::ErrorKind::Other, terminal.kind());
    assert_eq!(3, state.borrow().written.len());
    assert_eq!(1, state.borrow().close_calls);
}
