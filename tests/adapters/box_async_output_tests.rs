// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::cell::Cell;
use std::cell::RefCell;
use std::marker::PhantomPinned;
use std::pin::Pin;
use std::rc::Rc;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use qubit_io::AsyncClose;
use qubit_io::AsyncCountingOutput;
use qubit_io::AsyncOutput;
use qubit_io::BoxAsyncOutput;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

/// State recorded by the pinned asynchronous output.
#[derive(Default)]
struct OutputState {
    items: Vec<u8>,
    flushed: bool,
    closed: bool,
}

/// Non-`Unpin` byte output used to exercise pinned trait-object forwarding.
struct PinnedByteOutput {
    state: Rc<RefCell<OutputState>>,
    _pinned: PhantomPinned,
}

impl AsyncOutput for PinnedByteOutput {
    type Item = u8;

    fn is_buffered(&self) -> bool {
        true
    }

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        input: &[u8],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        // SAFETY: The pinned field is not moved while accessing the shared
        // state.
        let this = unsafe { self.get_unchecked_mut() };
        this.state
            .borrow_mut()
            .items
            .extend_from_slice(&input[index..index + count]);
        Poll::Ready(Ok(count))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
        // SAFETY: The pinned field is not moved while accessing the shared
        // state.
        let this = unsafe { self.get_unchecked_mut() };
        this.state.borrow_mut().flushed = true;
        Poll::Ready(Ok(()))
    }
}

impl AsyncClose for PinnedByteOutput {
    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
        // SAFETY: The pinned field is not moved while accessing the shared
        // state.
        let this = unsafe { self.get_unchecked_mut() };
        this.state.borrow_mut().closed = true;
        Poll::Ready(Ok(()))
    }
}

/// Creates a task context backed by the no-op waker.
fn context() -> Context<'static> {
    Context::from_waker(Waker::noop())
}

/// Forwards writes, flushes, and closes through a pinned boxed output object.
#[test]
fn test_box_async_output_forwards_pinned_trait_object_output() {
    let state = Rc::new(RefCell::new(OutputState::default()));
    let inner: Box<dyn AsyncClose<Item = u8>> = Box::new(PinnedByteOutput {
        state: Rc::clone(&state),
        _pinned: PhantomPinned,
    });
    let mut output = BoxAsyncOutput::new(inner);
    let mut context = context();

    assert!(output.is_buffered());
    assert!(output.get_ref().is_buffered());
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut context, &[4, 5]),
        Poll::Ready(Ok(2))
    ));
    assert!(matches!(
        AsyncOutput::poll_flush(Pin::new(&mut output), &mut context),
        Poll::Ready(Ok(()))
    ));
    assert!(matches!(
        AsyncClose::poll_close(Pin::new(&mut output), &mut context),
        Poll::Ready(Ok(()))
    ));

    let inner = output.into_inner();
    assert!(inner.as_ref().get_ref().is_buffered());

    let state = state.borrow();
    assert_eq!(&[4, 5], state.items.as_slice());
    assert!(state.flushed);
    assert!(state.closed);
}

/// Output whose drain override mutates an operation-owned counter.
struct DrainOverrideOutput;

impl AsyncOutput for DrainOverrideOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &[u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        unreachable!("the test exercises only the drain override")
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_drain_buffer(self: Pin<&mut Self>, _: &mut Context<'_>, delivered: &mut usize) -> Poll<TransferResult<()>> {
        *delivered += 1;
        Poll::Pending
    }
}

#[test]
fn test_box_async_output_forwards_drain_counter_and_pending_result() {
    let mut output = BoxAsyncOutput::new(Box::new(DrainOverrideOutput));
    let mut delivered = 4;
    assert!(matches!(
        AsyncOutput::poll_drain_buffer(Pin::new(&mut output), &mut context(), &mut delivered),
        Poll::Pending,
    ));
    assert_eq!(5, delivered);
}

#[test]
fn test_box_async_output_from_pin_recomposes_and_preserves_close() {
    let state = Rc::new(RefCell::new(OutputState::default()));
    let inner: Pin<Box<dyn AsyncClose<Item = u8>>> = Box::pin(PinnedByteOutput {
        state: Rc::clone(&state),
        _pinned: PhantomPinned,
    });
    let address = inner.as_ref().get_ref() as *const dyn AsyncClose<Item = u8>;
    let mut output = BoxAsyncOutput::from_pin(inner);
    let mut cx = context();
    assert!(output.is_buffered());
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, &[4]),
        Poll::Ready(Ok(1))
    ));
    let inner = output.into_inner();
    assert!(std::ptr::eq(address, inner.as_ref().get_ref()));
    let mut output = AsyncCountingOutput::new(BoxAsyncOutput::from_pin(inner));
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, &[5, 6]),
        Poll::Ready(Ok(2))
    ));
    assert_eq!(2, output.items_written());
    assert!(matches!(
        AsyncOutput::poll_flush(Pin::new(&mut output), &mut cx),
        Poll::Ready(Ok(()))
    ));
    assert!(matches!(
        AsyncClose::poll_close(Pin::new(&mut output), &mut cx),
        Poll::Ready(Ok(()))
    ));
    let state = state.borrow();
    assert_eq!(&[4, 5, 6], state.items.as_slice());
    assert!(state.flushed);
    assert!(state.closed);
}

struct SafeOverrideOutput;

impl AsyncOutput for SafeOverrideOutput {
    type Item = u8;

    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<TransferResult<usize>> {
        Poll::Ready(Ok(1))
    }

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &[u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("boxed output must preserve the safe poll_write override")
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_box_async_output_forwards_safe_override_and_short_circuits_zero_count() {
    let mut output = BoxAsyncOutput::new(Box::new(SafeOverrideOutput));
    let mut cx = context();
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, &[]),
        Poll::Ready(Ok(0))
    ));
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, &[1]),
        Poll::Ready(Ok(1))
    ));
    // SAFETY: The zero-count range is valid in the source.
    assert!(matches!(
        unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[1], 0, 0) },
        Poll::Ready(Ok(0))
    ));
}

struct ErrorOutput(std::io::ErrorKind);

impl AsyncOutput for ErrorOutput {
    type Item = u8;

    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<TransferResult<usize>> {
        Poll::Ready(Err(TransferError::from_io(
            std::io::Error::new(self.0, "scripted write error"),
            TransferProgress::Exact(0),
        )))
    }

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &[u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("safe override must be forwarded")
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Err(TransferError::flush(
            std::io::Error::new(self.0, "scripted flush error"),
            TransferProgress::Exact(0),
        )))
    }
}

impl AsyncClose for ErrorOutput {
    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Err(TransferError::flush(
            std::io::Error::new(self.0, "scripted close error"),
            TransferProgress::Exact(0),
        )))
    }
}

#[test]
fn test_box_async_output_normalizes_forbidden_errors_on_write_flush_and_close() {
    for kind in [std::io::ErrorKind::WouldBlock, std::io::ErrorKind::Interrupted] {
        let mut output = BoxAsyncOutput::new(Box::new(ErrorOutput(kind)));
        let mut cx = context();
        let write = AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, &[1]);
        assert!(
            matches!(write, Poll::Ready(Err(ref error)) if error.kind() == std::io::ErrorKind::InvalidData && error.progress() == TransferProgress::Exact(0))
        );
        let flush = AsyncOutput::poll_flush(Pin::new(&mut output), &mut cx);
        assert!(
            matches!(flush, Poll::Ready(Err(ref error)) if error.kind() == std::io::ErrorKind::InvalidData && error.progress() == TransferProgress::Exact(0))
        );
        let close = AsyncClose::poll_close(Pin::new(&mut output), &mut cx);
        assert!(
            matches!(close, Poll::Ready(Err(ref error)) if error.kind() == std::io::ErrorKind::InvalidData && error.progress() == TransferProgress::Exact(0))
        );
    }
}

struct UncheckedOverreportOutput;

impl AsyncOutput for UncheckedOverreportOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &[u8],
        _: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        Poll::Ready(Ok(count + 1))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_box_async_output_unchecked_validates_counts_and_zero_count() {
    let mut output = BoxAsyncOutput::new(Box::new(UncheckedOverreportOutput));
    let mut cx = context();
    // SAFETY: The one-item range is valid.
    let result = unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[1], 0, 1) };
    assert!(
        matches!(result, Poll::Ready(Err(ref error)) if error.kind() == std::io::ErrorKind::InvalidData && error.progress() == TransferProgress::AtLeast(0))
    );
    // SAFETY: The zero-count range is valid.
    assert!(matches!(
        unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[], 0, 0) },
        Poll::Ready(Ok(0))
    ));
}

struct UncheckedErrorOutput;

impl AsyncOutput for UncheckedErrorOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &[u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        Poll::Ready(Err(TransferError::from_io(
            std::io::Error::other("unchecked write failed"),
            TransferProgress::Exact(0),
        )))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_box_async_output_unchecked_preserves_inner_error() {
    let mut output = BoxAsyncOutput::new(Box::new(UncheckedErrorOutput));
    let mut cx = context();
    // SAFETY: The one-item range is valid.
    let result = unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[1], 0, 1) };
    let Poll::Ready(Err(error)) = result else {
        panic!("unchecked write error should be forwarded");
    };

    assert_eq!(std::io::ErrorKind::Other, error.kind());
    assert_eq!(TransferProgress::Exact(0), error.progress());
    assert_eq!("unchecked write failed", error.raw_io_error().unwrap().to_string());
}

struct OverreportSafeOutput;

impl AsyncOutput for OverreportSafeOutput {
    type Item = u8;

    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, input: &[u8]) -> Poll<TransferResult<usize>> {
        Poll::Ready(Ok(input.len() + 1))
    }

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &[u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("safe override must be forwarded")
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_box_async_output_rejects_safe_overreported_count() {
    let mut output = BoxAsyncOutput::new(Box::new(OverreportSafeOutput));
    let mut cx = context();
    let result = AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, &[1]);
    assert!(
        matches!(result, Poll::Ready(Err(ref error)) if error.kind() == std::io::ErrorKind::InvalidData && error.progress() == TransferProgress::AtLeast(0))
    );
}

struct PollOutput {
    result: Rc<RefCell<Option<Poll<TransferResult<usize>>>>>,
    safe_calls: Rc<Cell<usize>>,
    unchecked_calls: Rc<Cell<usize>>,
}

impl AsyncOutput for PollOutput {
    type Item = u8;

    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<TransferResult<usize>> {
        self.safe_calls.set(self.safe_calls.get() + 1);
        self.result.borrow_mut().take().expect("one scripted poll")
    }

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &[u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        self.unchecked_calls.set(self.unchecked_calls.get() + 1);
        self.result.borrow_mut().take().expect("one scripted poll")
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

fn marked_output_error(kind: std::io::ErrorKind, progress: TransferProgress) -> TransferError {
    TransferError::from_io(std::io::Error::new(kind, "marked output failure"), progress)
}

#[test]
fn test_box_async_output_normalizes_illegal_progress_and_preserves_legal_poll_results() {
    for unchecked in [false, true] {
        let broken_pipe = marked_output_error(std::io::ErrorKind::BrokenPipe, TransferProgress::AtLeast(0));
        let overreported = marked_output_error(std::io::ErrorKind::Other, TransferProgress::Exact(1));
        let primary = marked_output_error(std::io::ErrorKind::Other, TransferProgress::Exact(0));
        let branch = marked_output_error(std::io::ErrorKind::BrokenPipe, TransferProgress::AtLeast(0));
        let mirrored = TransferError::mirror(
            Some(primary),
            Some(branch),
            TransferProgress::Exact(0),
            TransferProgress::AtLeast(0),
        )
        .unwrap();
        for error in [broken_pipe, overreported, mirrored] {
            let result = Rc::new(RefCell::new(Some(Poll::Ready(Err(error)))));
            let safe_calls = Rc::new(Cell::new(0));
            let unchecked_calls = Rc::new(Cell::new(0));
            let mut output = BoxAsyncOutput::new(Box::new(PollOutput {
                result,
                safe_calls: Rc::clone(&safe_calls),
                unchecked_calls: Rc::clone(&unchecked_calls),
            }));
            let mut cx = context();
            let polled = if unchecked {
                // SAFETY: The one-item source range is valid.
                unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[1], 0, 1) }
            } else {
                AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, &[1])
            };
            let Poll::Ready(Err(error)) = polled else {
                panic!("scripted error must be returned")
            };
            assert_eq!(std::io::ErrorKind::InvalidData, error.kind());
            assert_eq!(TransferProgress::AtLeast(0), error.progress());
            let actual = error.raw_io_error().unwrap();
            assert!(actual.to_string().contains("marked output failure"));
            let mut source = std::error::Error::source(&error);
            let mut retained_raw = None;
            while let Some(cause) = source {
                if let Some(transfer) = cause.downcast_ref::<TransferError>() {
                    retained_raw = transfer.raw_io_error();
                    if retained_raw.is_some() {
                        break;
                    }
                }
                source = cause.source();
            }
            let retained_raw = retained_raw.expect("retained cause tree includes the original I/O leaf");
            assert!(std::ptr::eq(actual, retained_raw));
            assert_eq!(usize::from(!unchecked), safe_calls.get());
            assert_eq!(usize::from(unchecked), unchecked_calls.get());
        }
    }

    for unchecked in [false, true] {
        let error = marked_output_error(std::io::ErrorKind::BrokenPipe, TransferProgress::Exact(0));
        let result = Rc::new(RefCell::new(Some(Poll::Ready(Err(error)))));
        let safe_calls = Rc::new(Cell::new(0));
        let unchecked_calls = Rc::new(Cell::new(0));
        let mut output = BoxAsyncOutput::new(Box::new(PollOutput {
            result,
            safe_calls: Rc::clone(&safe_calls),
            unchecked_calls: Rc::clone(&unchecked_calls),
        }));
        let mut cx = context();
        let polled = if unchecked {
            // SAFETY: The one-item source range is valid.
            unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[1], 0, 1) }
        } else {
            AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, &[1])
        };
        assert!(
            matches!(polled, Poll::Ready(Err(ref error)) if error.kind() == std::io::ErrorKind::BrokenPipe && error.progress() == TransferProgress::Exact(0))
        );
        assert_eq!(usize::from(!unchecked), safe_calls.get());
        assert_eq!(usize::from(unchecked), unchecked_calls.get());
    }

    let safe_calls = Rc::new(Cell::new(0));
    let unchecked_calls = Rc::new(Cell::new(0));
    let result = Rc::new(RefCell::new(Some(Poll::Pending)));
    let mut output = BoxAsyncOutput::new(Box::new(PollOutput {
        result,
        safe_calls: Rc::clone(&safe_calls),
        unchecked_calls: Rc::clone(&unchecked_calls),
    }));
    let mut cx = context();
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, &[1]),
        Poll::Pending
    ));
    assert_eq!(1, safe_calls.get());
    assert_eq!(0, unchecked_calls.get());
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, &[]),
        Poll::Ready(Ok(0))
    ));
    assert_eq!(1, safe_calls.get());
    assert_eq!(0, unchecked_calls.get());
    // SAFETY: The empty source has a valid zero-length range.
    assert!(matches!(
        unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[], 0, 0) },
        Poll::Ready(Ok(0))
    ));
    assert_eq!(1, safe_calls.get());
    assert_eq!(0, unchecked_calls.get());

    let safe_calls = Rc::new(Cell::new(0));
    let unchecked_calls = Rc::new(Cell::new(0));
    let result = Rc::new(RefCell::new(Some(Poll::Ready(Ok(1)))));
    let mut output = BoxAsyncOutput::new(Box::new(PollOutput {
        result,
        safe_calls: Rc::clone(&safe_calls),
        unchecked_calls: Rc::clone(&unchecked_calls),
    }));
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, &[1]),
        Poll::Ready(Ok(1))
    ));
    assert_eq!(1, safe_calls.get());
    assert_eq!(0, unchecked_calls.get());
}

struct PollCloseOutput {
    results: Rc<RefCell<Vec<Poll<TransferResult<()>>>>>,
    calls: Rc<Cell<usize>>,
}

impl AsyncOutput for PollCloseOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &[u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        unreachable!("the test exercises only close")
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
        unreachable!("the test exercises only close")
    }
}

impl AsyncClose for PollCloseOutput {
    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
        self.calls.set(self.calls.get() + 1);
        self.results.borrow_mut().remove(0)
    }
}

#[test]
fn test_box_async_output_close_progress_contract() {
    let broken_pipe_exact_one = marked_output_error(std::io::ErrorKind::BrokenPipe, TransferProgress::Exact(1));
    let broken_pipe_at_least_zero = marked_output_error(std::io::ErrorKind::BrokenPipe, TransferProgress::AtLeast(0));
    let mirror_primary = marked_output_error(std::io::ErrorKind::Other, TransferProgress::Exact(0));
    let mirror_branch = marked_output_error(std::io::ErrorKind::BrokenPipe, TransferProgress::AtLeast(0));
    let illegal_mirror = TransferError::mirror(
        Some(mirror_primary),
        Some(mirror_branch),
        TransferProgress::Exact(0),
        TransferProgress::AtLeast(0),
    )
    .unwrap();

    for original in [broken_pipe_exact_one, broken_pipe_at_least_zero, illegal_mirror] {
        let results = Rc::new(RefCell::new(vec![Poll::Ready(Err(original))]));
        let calls = Rc::new(Cell::new(0));
        let mut output = BoxAsyncOutput::new(Box::new(PollCloseOutput {
            results,
            calls: Rc::clone(&calls),
        }));
        let error = match AsyncClose::poll_close(Pin::new(&mut output), &mut context()) {
            Poll::Ready(Err(error)) => error,
            other => panic!("illegal close progress should fail: {other:?}"),
        };
        assert_eq!(std::io::ErrorKind::InvalidData, error.kind());
        assert_eq!(TransferProgress::AtLeast(0), error.progress());
        assert_eq!("marked output failure", error.raw_io_error().unwrap().to_string());
        let mut source = std::error::Error::source(&error);
        let mut retained = false;
        while let Some(cause) = source {
            if let Some(transfer) = cause.downcast_ref::<TransferError>()
                && transfer.raw_io_error().is_some()
            {
                retained = true;
                break;
            }
            source = cause.source();
        }
        assert!(retained, "the original structured transfer error remains queryable");
        assert_eq!(1, calls.get());
    }

    let legal = marked_output_error(std::io::ErrorKind::BrokenPipe, TransferProgress::Exact(0));
    let results = Rc::new(RefCell::new(vec![Poll::Ready(Err(legal))]));
    let calls = Rc::new(Cell::new(0));
    let mut output = BoxAsyncOutput::new(Box::new(PollCloseOutput {
        results,
        calls: Rc::clone(&calls),
    }));
    let error = match AsyncClose::poll_close(Pin::new(&mut output), &mut context()) {
        Poll::Ready(Err(error)) => error,
        other => panic!("legal zero-progress close error should be preserved: {other:?}"),
    };
    assert_eq!(std::io::ErrorKind::BrokenPipe, error.kind());
    assert_eq!(TransferProgress::Exact(0), error.progress());
    assert_eq!(1, calls.get());

    let results = Rc::new(RefCell::new(vec![Poll::Pending, Poll::Ready(Ok(()))]));
    let calls = Rc::new(Cell::new(0));
    let mut output = BoxAsyncOutput::new(Box::new(PollCloseOutput {
        results,
        calls: Rc::clone(&calls),
    }));
    assert!(matches!(
        AsyncClose::poll_close(Pin::new(&mut output), &mut context()),
        Poll::Pending
    ));
    assert_eq!(1, calls.get());
    assert!(matches!(
        AsyncClose::poll_close(Pin::new(&mut output), &mut context()),
        Poll::Ready(Ok(()))
    ));
    assert_eq!(2, calls.get());
}
