// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::cell::Cell;
use std::cell::RefCell;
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
use qubit_io::AsyncBufferedInput;
use qubit_io::AsyncInput;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

use super::support_tests::PrefixThenForbiddenInput;
use super::support_tests::TestInput;
use super::support_tests::error_chain_contains;

#[test]
fn test_async_buffered_input_uses_requested_capacity() {
    let input = AsyncBufferedInput::with_capacity(TestInput, 3);
    assert_eq!(3, input.capacity());
}

struct ForbiddenInput;

impl AsyncInput for ForbiddenInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("the safe poll_read override must be used")
    }

    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, _output: &mut [u8]) -> Poll<TransferResult<usize>> {
        Poll::Ready(Err(TransferError::from_io(
            io::Error::new(io::ErrorKind::WouldBlock, "buffered input marker"),
            TransferProgress::Exact(0),
        )))
    }
}

struct OrdinaryErrorInput;

impl AsyncInput for OrdinaryErrorInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("the safe poll_read override must be used")
    }

    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, _output: &mut [u8]) -> Poll<TransferResult<usize>> {
        Poll::Ready(Err(TransferError::from_io(
            io::Error::new(io::ErrorKind::PermissionDenied, "buffered input permission marker"),
            TransferProgress::Exact(0),
        )))
    }
}

#[test]
fn test_buffered_input_preserves_ordinary_permission_denied_from_fill_more() {
    let mut wrapper = Box::pin(AsyncBufferedInput::with_capacity(OrdinaryErrorInput, 4));
    match wrapper.as_mut().poll_fill_more(&mut context()) {
        Poll::Ready(Err(error)) => {
            assert_eq!(io::ErrorKind::PermissionDenied, error.kind());
            assert_eq!(
                "buffered input permission marker",
                error
                    .raw_io_error()
                    .expect("structured error retains its I/O cause")
                    .to_string()
            );
        }
        _ => panic!("expected original PermissionDenied error"),
    }
    assert!(wrapper.unread().is_empty());
}

struct UncertainAsyncInput {
    calls: Rc<Cell<usize>>,
}

impl AsyncInput for UncertainAsyncInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        output: &mut [u8],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        self.calls.set(self.calls.get() + 1);
        if self.calls.get() == 1 {
            output[index] = b'x';
            Poll::Ready(Ok(1.min(count)))
        } else {
            Poll::Ready(Err(TransferError::from_io(
                io::Error::other("uncertain async source"),
                TransferProgress::AtLeast(0),
            )))
        }
    }
}

#[test]
fn test_async_buffered_input_latches_uncertain_refill_and_keeps_prefix() {
    let calls = Rc::new(Cell::new(0));
    let mut input = Box::pin(AsyncBufferedInput::with_capacity(
        UncertainAsyncInput {
            calls: Rc::clone(&calls),
        },
        4,
    ));
    assert!(matches!(
        input.as_mut().poll_fill_more(&mut context()),
        Poll::Ready(Ok(true))
    ));
    match input.as_mut().poll_fill_more(&mut context()) {
        Poll::Ready(Err(error)) => assert_eq!(TransferProgress::AtLeast(0), error.progress()),
        _ => panic!("uncertain refill should fail"),
    }
    assert_eq!(b"x", input.as_ref().get_ref().unread());
    let mut output = [0];
    assert!(matches!(
        unsafe { input.as_mut().poll_read_unchecked(&mut context(), &mut output, 0, 1) },
        Poll::Ready(Ok(1))
    ));
    assert_eq!([b'x'], output);
    match input.as_mut().poll_fill_more(&mut context()) {
        Poll::Ready(Err(error)) => {
            assert_eq!(io::ErrorKind::InvalidData, error.kind());
            assert!(error_chain_contains(&error, "uncertain async source"));
        }
        _ => panic!("the latched source position should reject another refill"),
    }
    assert_eq!(2, calls.get());
}

struct RefillAcrossPendingInput {
    calls: Rc<Cell<usize>>,
}

impl AsyncInput for RefillAcrossPendingInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("the safe poll_read override should be used")
    }

    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, output: &mut [u8]) -> Poll<TransferResult<usize>> {
        let this = self.get_mut();
        let call = this.calls.get() + 1;
        this.calls.set(call);
        match call {
            1 => {
                output[0] = b'x';
                Poll::Ready(Ok(1))
            }
            2 => Poll::Pending,
            _ => Poll::Ready(Err(TransferError::from_io(
                io::Error::other("failure after pending"),
                TransferProgress::AtLeast(0),
            ))),
        }
    }
}

#[test]
fn test_async_ensure_accumulates_refill_progress_across_pending() {
    let calls = Rc::new(Cell::new(0));
    let mut input = AsyncBufferedInput::with_capacity(
        RefillAcrossPendingInput {
            calls: Rc::clone(&calls),
        },
        4,
    );
    {
        let future = input.ensure_available_async(3);
        let mut future = std::pin::pin!(future);
        let mut cx = context();
        assert!(matches!(Future::poll(future.as_mut(), &mut cx), Poll::Pending));
        match Future::poll(future.as_mut(), &mut cx) {
            Poll::Ready(Err(error)) => assert_eq!(TransferProgress::AtLeast(1), error.progress()),
            _ => panic!("the retry should return the scripted refill error"),
        }
    }
    assert_eq!(b"x", input.unread());
    assert_eq!(3, calls.get());
}

#[test]
fn test_buffered_input_normalizes_forbidden_error_from_fill_more() {
    let mut wrapper = Box::pin(AsyncBufferedInput::with_capacity(ForbiddenInput, 4));
    assert_invalid_data_source(wrapper.as_mut().poll_fill_more(&mut context()));
    assert!(wrapper.unread().is_empty());
}

#[test]
fn test_buffered_input_normalizes_forbidden_error_from_fill_until() {
    let mut wrapper = Box::pin(AsyncBufferedInput::with_capacity(ForbiddenInput, 4));
    assert_invalid_data_source(wrapper.as_mut().poll_fill_until(&mut context(), 1));
    assert!(wrapper.unread().is_empty());
}

#[test]
fn test_buffered_input_normalizes_forbidden_error_from_ensure_available() {
    let mut wrapper = Box::pin(AsyncBufferedInput::with_capacity(ForbiddenInput, 4));
    assert_invalid_data_source(wrapper.as_mut().poll_ensure_available(&mut context(), 1));
    assert!(wrapper.unread().is_empty());
}

#[test]
fn test_buffered_input_preserves_unread_prefix_before_fill_until_error() {
    for kind in [io::ErrorKind::WouldBlock, io::ErrorKind::Interrupted] {
        let mut wrapper = std::pin::pin!(AsyncBufferedInput::with_capacity(
            PrefixThenForbiddenInput::new(kind),
            4,
        ));
        assert_invalid_data_cause(
            wrapper.as_mut().poll_fill_until(&mut context(), 2),
            "buffered input prefix marker",
        );
        assert_eq!(b"x", wrapper.unread());
        assert_eq!(1, wrapper.unread_len());
    }
}

#[test]
fn test_buffered_input_preserves_unread_prefix_before_ensure_available_error() {
    for kind in [io::ErrorKind::WouldBlock, io::ErrorKind::Interrupted] {
        let mut wrapper = std::pin::pin!(AsyncBufferedInput::with_capacity(
            PrefixThenForbiddenInput::new(kind),
            4,
        ));
        assert_invalid_data_cause(
            wrapper.as_mut().poll_ensure_available(&mut context(), 2),
            "buffered input prefix marker",
        );
        assert_eq!(b"x", wrapper.unread());
        assert_eq!(1, wrapper.unread_len());
    }
}

#[test]
fn test_buffered_input_normalizes_forbidden_error_from_fill_more_async() {
    let mut wrapper = AsyncBufferedInput::with_capacity(ForbiddenInput, 4);
    let result = {
        let mut future = std::pin::pin!(wrapper.fill_more_async());
        std::future::Future::poll(future.as_mut(), &mut context()).map(|result| result.map(|_| ()))
    };
    assert_invalid_data_source(result);
    assert!(wrapper.unread().is_empty());
}

#[test]
fn test_buffered_input_normalizes_forbidden_error_from_fill_until_async() {
    let mut wrapper = AsyncBufferedInput::with_capacity(ForbiddenInput, 4);
    let result = {
        let mut future = std::pin::pin!(wrapper.fill_until_async(1));
        std::future::Future::poll(future.as_mut(), &mut context()).map(|result| result.map(|_| ()))
    };
    assert_invalid_data_source(result);
    assert!(wrapper.unread().is_empty());
}

#[test]
fn test_buffered_input_normalizes_forbidden_error_from_ensure_available_async() {
    let mut wrapper = AsyncBufferedInput::with_capacity(ForbiddenInput, 4);
    let result = {
        let mut future = std::pin::pin!(wrapper.ensure_available_async(1));
        std::future::Future::poll(future.as_mut(), &mut context()).map(|result| result.map(|_| ()))
    };
    assert_invalid_data_source(result);
    assert!(wrapper.unread().is_empty());
}

#[test]
fn test_async_buffered_input_try_with_capacity_reports_allocation_failure() {
    assert!(AsyncBufferedInput::try_with_capacity(TestInput, usize::MAX).is_err());
}

struct OverreportInput;

impl AsyncInput for OverreportInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("the safe poll_read override must be used")
    }

    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, output: &mut [u8]) -> Poll<TransferResult<usize>> {
        Poll::Ready(Ok(output.len() + 1))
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
            assert!(error_chain_contains(&error, "buffered input marker"));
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
fn test_async_buffered_input_async_buffered_overreport_fill_more() {
    let mut wrapper = Box::pin(AsyncBufferedInput::with_capacity(OverreportInput, 4));
    assert_invalid_data(wrapper.as_mut().poll_fill_more(&mut context()));
    assert_eq!(0, wrapper.unread_len());
    assert!(wrapper.unread().is_empty());
}

struct NestedCoordinateErrorInput;

impl AsyncInput for NestedCoordinateErrorInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        unreachable!("the safe poll_read override must be used")
    }

    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, _output: &mut [u8]) -> Poll<TransferResult<usize>> {
        let nested = TransferError::from_io(io::Error::other("other read coordinate"), TransferProgress::AtLeast(1));
        Poll::Ready(Err(TransferError::from_io(
            io::Error::new(io::ErrorKind::InvalidData, nested),
            TransferProgress::AtLeast(0),
        )))
    }
}

#[test]
fn test_async_buffered_input_does_not_use_nested_coordinate_as_read_progress() {
    let mut input = Box::pin(AsyncBufferedInput::with_capacity(NestedCoordinateErrorInput, 4));
    let result = input.as_mut().poll_fill_more(&mut context());
    assert_invalid_data(result);
    assert!(input.unread().is_empty());
}

#[test]
fn test_async_buffered_input_async_buffered_overreport_refill_and_direct() {
    for requested in [1, 4] {
        let mut wrapper = Box::pin(AsyncBufferedInput::with_capacity(OverreportInput, 4));
        let mut output = [0; 4];
        let result = unsafe {
            wrapper
                .as_mut()
                .poll_read_unchecked(&mut context(), &mut output, 0, requested)
        };
        assert_invalid_data(result);
        assert_eq!(0, wrapper.unread_len());
        assert!(wrapper.unread().is_empty());
    }
}

struct CountedOverreportInput(Rc<Cell<usize>>);

impl AsyncInput for CountedOverreportInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("the safe poll_read override must be used")
    }

    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, output: &mut [u8]) -> Poll<TransferResult<usize>> {
        self.0.set(self.0.get() + 1);
        Poll::Ready(Ok(output.len() + 1))
    }
}

#[test]
fn test_async_buffered_input_overreport_latches_before_any_later_inner_read() {
    for entry in [0, 1, 2] {
        let polls = Rc::new(Cell::new(0));
        let mut wrapper = std::pin::pin!(AsyncBufferedInput::with_capacity(
            CountedOverreportInput(Rc::clone(&polls)),
            4,
        ));
        let mut output = [0; 4];
        let first = match entry {
            0 => wrapper
                .as_mut()
                .poll_fill_more(&mut context())
                .map(|result| result.map(|_| 0)),
            1 => unsafe { wrapper.as_mut().poll_read_unchecked(&mut context(), &mut output, 0, 1) },
            _ => unsafe { wrapper.as_mut().poll_read_unchecked(&mut context(), &mut output, 0, 4) },
        };
        match first {
            Poll::Ready(Err(error)) => {
                assert_eq!(io::ErrorKind::InvalidData, error.kind());
                assert_eq!(TransferProgress::AtLeast(0), error.progress());
            }
            _ => panic!("expected invalid overreport"),
        }
        let second = match entry {
            0 => wrapper
                .as_mut()
                .poll_fill_more(&mut context())
                .map(|result| result.map(|_| 0)),
            1 | 2 => unsafe { wrapper.as_mut().poll_read_unchecked(&mut context(), &mut output, 0, 1) },
            _ => unreachable!(),
        };
        assert_invalid_data(second);
        assert_eq!(1, polls.get());
    }
}

struct CountedErrorInput {
    polls: Rc<Cell<usize>>,
    progress: TransferProgress,
}

impl AsyncInput for CountedErrorInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("the safe poll_read override must be used")
    }

    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, output: &mut [u8]) -> Poll<TransferResult<usize>> {
        self.polls.set(self.polls.get() + 1);
        let confirmed = match self.progress {
            TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
        };
        if confirmed <= output.len() {
            output[..confirmed].fill(7);
        }
        Poll::Ready(Err(TransferError::from_io(
            io::Error::new(io::ErrorKind::BrokenPipe, "scripted input failure"),
            self.progress,
        )))
    }
}

#[test]
fn test_async_buffered_input_discards_progress_from_failed_direct_poll() {
    let polls = Rc::new(Cell::new(0));
    let mut wrapper = std::pin::pin!(AsyncBufferedInput::with_capacity(
        CountedErrorInput {
            polls: Rc::clone(&polls),
            progress: TransferProgress::Exact(1)
        },
        4,
    ));
    let mut output = [0; 1];
    match unsafe { wrapper.as_mut().poll_read_unchecked(&mut context(), &mut output, 0, 1) } {
        Poll::Ready(Err(error)) => {
            assert_eq!(io::ErrorKind::InvalidData, error.kind());
            assert_eq!(TransferProgress::AtLeast(0), error.progress());
            assert!(error_chain_contains(&error, "scripted input failure"));
        }
        _ => panic!("expected uncertain input failure"),
    }
    let second = unsafe { wrapper.as_mut().poll_read_unchecked(&mut context(), &mut output, 0, 1) };
    assert_invalid_data(second);
    assert_eq!(1, polls.get());
}

#[test]
fn test_async_buffered_input_does_not_advance_for_failed_poll_prefix() {
    let polls = Rc::new(Cell::new(0));
    let mut wrapper = Box::pin(AsyncBufferedInput::with_capacity(
        CountedErrorInput {
            polls: Rc::clone(&polls),
            progress: TransferProgress::Exact(2),
        },
        4,
    ));
    match wrapper.as_mut().poll_fill_more(&mut context()) {
        Poll::Ready(Err(error)) => {
            assert_eq!(io::ErrorKind::InvalidData, error.kind());
            assert_eq!(TransferProgress::AtLeast(0), error.progress());
            assert!(error_chain_contains(&error, "scripted input failure"));
        }
        _ => panic!("expected invalidated source position"),
    }
    assert!(wrapper.unread().is_empty());
    match wrapper.as_mut().poll_fill_more(&mut context()) {
        Poll::Ready(Err(error)) => {
            assert_eq!(io::ErrorKind::InvalidData, error.kind());
            assert!(error_chain_contains(&error, "scripted input failure"));
        }
        _ => panic!("the latched position must reject another inner read"),
    }
    assert!(wrapper.unread().is_empty());
    let (inner, buffer) = Pin::into_inner(wrapper).into_parts();
    assert_eq!(1, inner.polls.get());
    assert!(buffer.readable().is_empty());
}

struct ShortReadThenFailure {
    polls: Rc<Cell<usize>>,
}

impl AsyncInput for ShortReadThenFailure {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        unreachable!("the safe poll_read override must be used")
    }

    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, output: &mut [u8]) -> Poll<TransferResult<usize>> {
        let this = self.get_mut();
        this.polls.set(this.polls.get() + 1);
        if this.polls.get() == 1 {
            output[0] = b'a';
            Poll::Ready(Ok(1))
        } else {
            Poll::Ready(Err(TransferError::from_io(
                io::Error::new(io::ErrorKind::BrokenPipe, "after short read"),
                TransferProgress::Exact(0),
            )))
        }
    }
}

#[test]
fn test_async_buffered_input_keeps_short_success_before_zero_progress_failure() {
    let polls = Rc::new(Cell::new(0));
    let mut input = Box::pin(AsyncBufferedInput::with_capacity(
        ShortReadThenFailure {
            polls: Rc::clone(&polls),
        },
        4,
    ));
    match input.as_mut().poll_fill_until(&mut context(), 2) {
        Poll::Ready(Err(error)) => {
            assert_eq!(io::ErrorKind::BrokenPipe, error.kind());
            assert_eq!(TransferProgress::Exact(1), error.progress());
        }
        other => panic!("the second refill should fail after a short success: {other:?}"),
    }
    assert_eq!(b"a", input.unread());
    assert_eq!(2, polls.get());
    assert!(matches!(
        input.as_mut().poll_fill_more(&mut context()),
        Poll::Ready(Err(_))
    ));
    assert_eq!(b"a", input.unread());
    assert_eq!(3, polls.get());
}

#[test]
fn test_async_buffered_input_discards_out_of_bounds_error_prefix() {
    let polls = Rc::new(Cell::new(0));
    let mut wrapper = Box::pin(AsyncBufferedInput::with_capacity(
        CountedErrorInput {
            polls: Rc::clone(&polls),
            progress: TransferProgress::Exact(5),
        },
        4,
    ));
    match wrapper.as_mut().poll_fill_more(&mut context()) {
        Poll::Ready(Err(error)) => {
            assert_eq!(io::ErrorKind::InvalidData, error.kind());
            assert_eq!(TransferProgress::AtLeast(0), error.progress());
            assert!(error_chain_contains(&error, "scripted input failure"));
        }
        _ => panic!("expected malformed error progress"),
    }
    assert!(wrapper.unread().is_empty());
    assert_eq!(1, polls.get());
}

#[test]
fn test_async_buffered_input_exact_zero_error_does_not_latch_position() {
    let polls = Rc::new(Cell::new(0));
    let mut wrapper = std::pin::pin!(AsyncBufferedInput::with_capacity(
        CountedErrorInput {
            polls: Rc::clone(&polls),
            progress: TransferProgress::Exact(0)
        },
        4,
    ));
    for _ in 0..2 {
        match wrapper.as_mut().poll_fill_more(&mut context()) {
            Poll::Ready(Err(error)) => assert_eq!(io::ErrorKind::BrokenPipe, error.kind()),
            _ => panic!("expected ordinary zero-progress error"),
        }
    }
    assert_eq!(2, polls.get());
}

struct PinnedInputState {
    bytes: Vec<u8>,
    position: usize,
    pending: usize,
}

struct PinnedInput {
    state: Rc<RefCell<PinnedInputState>>,
    address: Rc<Cell<Option<usize>>>,
    polls: Rc<Cell<usize>>,
    _pinned: PhantomPinned,
}

impl PinnedInput {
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

impl AsyncInput for PinnedInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut [u8],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        self.as_ref().observe();
        let mut state = self.as_ref().get_ref().state.borrow_mut();
        if state.pending > 0 {
            state.pending -= 1;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        let read = count.min(state.bytes.len() - state.position);
        output[index..index + read].copy_from_slice(&state.bytes[state.position..state.position + read]);
        state.position += read;
        Poll::Ready(Ok(read))
    }
}

fn pinned_input(pending: usize) -> PinnedInput {
    PinnedInput {
        state: Rc::new(RefCell::new(PinnedInputState {
            bytes: b"abcdef".to_vec(),
            position: 0,
            pending,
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

fn drive_input<T>(mut poll: impl FnMut(&mut Context<'_>) -> Poll<TransferResult<T>>) -> T {
    let woke = Arc::new(AtomicBool::new(false));
    let waker = Waker::from(Arc::new(FlagWake(woke.clone())));
    let mut cx = Context::from_waker(&waker);
    for _ in 0..64 {
        woke.store_seq_cst(false);
        match poll(&mut cx) {
            Poll::Ready(Ok(value)) => return value,
            Poll::Ready(Err(error)) => panic!("pinned input failed: {error}"),
            Poll::Pending => assert!(woke.load_seq_cst(), "Pending must wake"),
        }
    }
    panic!("pinned input exceeded the poll limit")
}

#[derive(Clone, Default)]
struct NonUnpinItem {
    value: u8,
    _pinned: PhantomPinned,
}

struct NonUnpinItemInput {
    values: Vec<u8>,
    position: usize,
    pending_once: bool,
}

impl AsyncInput for NonUnpinItemInput {
    type Item = NonUnpinItem;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut [Self::Item],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        let this = self.get_mut();
        if count == 0 {
            return Poll::Ready(Ok(0));
        }
        if this.pending_once {
            this.pending_once = false;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        let read = count.min(1).min(this.values.len() - this.position);
        for (item, value) in output[index..index + read]
            .iter_mut()
            .zip(&this.values[this.position..this.position + read])
        {
            item.value = *value;
        }
        this.position += read;
        Poll::Ready(Ok(read))
    }
}

#[test]
fn test_async_buffered_input_helpers_accept_non_unpin_items() {
    fn require_unpin<T: Unpin>(_: &T) {}

    let source = NonUnpinItemInput {
        values: (1..=3).collect(),
        position: 0,
        pending_once: true,
    };
    let mut input = AsyncBufferedInput::with_capacity(source, 4);
    require_unpin(&input);
    let mut operation = Box::pin(async {
        assert!(input.fill_more_async().await?);
        assert_eq!(input.unread()[0].value, 1);
        assert!(input.fill_until_async(2).await?);
        assert_eq!(input.unread().len(), 2);
        input.ensure_available_async(3).await?;
        let actual: Vec<u8> = input.unread().iter().map(|item| item.value).collect();
        assert_eq!(actual, vec![1, 2, 3]);
        Ok(())
    });
    drive_input(|cx| operation.as_mut().poll(cx));
}

#[test]
fn test_async_buffered_input_async_buffered_non_unpin_fill_more_and_until() {
    let inner = pinned_input(2);
    let state = inner.state.clone();
    let observer_address = inner.address.clone();
    let polls = inner.polls.clone();
    let mut wrapper = Box::pin(AsyncBufferedInput::with_capacity(inner, 4));
    let filled = drive_input(|cx| wrapper.as_mut().poll_fill_more(cx));
    assert!(filled);
    assert_eq!(b"abcd", wrapper.unread());
    // Consume a prefix so fill_until exercises compact plus another refill.
    let mut prefix = [0; 2];
    let consumed = drive_input(|cx| unsafe { wrapper.as_mut().poll_read_unchecked(cx, &mut prefix, 0, 2) });
    assert_eq!(2, consumed);
    assert_eq!(b"ab", &prefix);
    let full = drive_input(|cx| wrapper.as_mut().poll_fill_until(cx, 4));
    assert!(full);
    assert_eq!(b"cdef", wrapper.unread());
    assert_eq!(6, state.borrow().position);
    assert!(observer_address.get().is_some());
    assert!(polls.get() > 1);
}

#[test]
fn test_async_buffered_input_async_buffered_non_unpin_refill_and_direct() {
    let inner = pinned_input(1);
    let observer_address = inner.address.clone();
    let polls = inner.polls.clone();
    let mut wrapper = Box::pin(AsyncBufferedInput::with_capacity(inner, 4));
    let mut result = [0; 1];
    let read = drive_input(|cx| unsafe { wrapper.as_mut().poll_read_unchecked(cx, &mut result, 0, 1) });
    assert_eq!(1, read);
    assert_eq!(b"a", &result);
    assert!(wrapper.unread().is_empty());
    let mut consumed = [0; 3];
    let count = drive_input(|cx| unsafe { wrapper.as_mut().poll_read_unchecked(cx, &mut consumed, 0, 3) });
    assert_eq!(3, count);
    assert_eq!(b"bcd", &consumed);
    assert!(wrapper.unread().is_empty());
    let mut direct = [0; 4];
    let read = drive_input(|cx| unsafe { wrapper.as_mut().poll_read_unchecked(cx, &mut direct, 0, 4) });
    assert_eq!(2, read);
    assert_eq!(b"ef", &direct[..read]);
    assert!(observer_address.get().is_some());
    assert!(polls.get() > 1);
}

#[test]
fn test_non_unpin_window_consume_and_reserve() {
    let inner = pinned_input(1);
    let polls = inner.polls.clone();
    let address = inner.address.clone();
    let mut input = Box::pin(AsyncBufferedInput::with_capacity(inner, 4));
    assert!(drive_input(|cx| input.as_mut().poll_fill_more(cx)));
    let original_address = address.get().expect("inner was polled");
    assert_eq!(b"abcd", input.as_ref().get_ref().unread());
    let before = polls.get();
    // SAFETY: The unread window contains four items.
    unsafe {
        input.as_mut().consume_pinned(2);
    }
    input.as_mut().try_reserve_capacity_pinned(8).expect("reserve");
    assert_eq!(before, polls.get(), "window operations perform no I/O");
    assert!(input.as_ref().get_ref().capacity() >= 8);
    assert_eq!(b"cd", input.as_ref().get_ref().unread());
    assert!(drive_input(|cx| input.as_mut().poll_fill_until(cx, 4)));
    assert_eq!(b"cdef", input.as_ref().get_ref().unread());
    assert_eq!(Some(original_address), address.get());
    // SAFETY: Consuming zero is within the unread window.
    unsafe {
        input.as_mut().consume_pinned(0);
    }
}

#[test]
fn test_async_buffered_input_unchecked_zero_count_short_circuits() {
    let mut input = AsyncBufferedInput::with_capacity(TestInput, 1);
    let mut cx = Context::from_waker(Waker::noop());
    let mut output = [0_u8; 1];
    // SAFETY: The zero-count range is valid in the destination.
    assert!(matches!(
        unsafe { AsyncInput::poll_read_unchecked(Pin::new(&mut input), &mut cx, &mut output, 0, 0) },
        Poll::Ready(Ok(0))
    ));
}

#[test]
fn test_async_buffered_input_unchecked_normalizes_inner_errors() {
    for kind in [std::io::ErrorKind::WouldBlock, std::io::ErrorKind::Interrupted] {
        let mut input = AsyncBufferedInput::with_capacity(PrefixThenForbiddenInput::new(kind), 1);
        let mut cx = Context::from_waker(Waker::noop());
        let mut output = [0_u8; 1];
        // SAFETY: Both one-item ranges are valid destinations.
        assert!(matches!(
            unsafe { AsyncInput::poll_read_unchecked(Pin::new(&mut input), &mut cx, &mut output, 0, 1) },
            Poll::Ready(Ok(1))
        ));
        let result = unsafe { AsyncInput::poll_read_unchecked(Pin::new(&mut input), &mut cx, &mut output, 0, 1) };
        assert!(matches!(result, Poll::Ready(Err(ref error)) if error.kind() == std::io::ErrorKind::InvalidData));
    }
}
