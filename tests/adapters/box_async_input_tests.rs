// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::marker::PhantomPinned;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use qubit_io::AsyncInput;
use qubit_io::BoxAsyncInput;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

/// Non-`Unpin` byte input used to exercise pinned trait-object forwarding.
struct PinnedByteInput {
    items: Vec<u8>,
    position: usize,
    _pinned: PhantomPinned,
}

impl AsyncInput for PinnedByteInput {
    type Item = u8;

    fn is_buffered(&self) -> bool {
        true
    }

    unsafe fn poll_read_unchecked(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        output: &mut [u8],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        // SAFETY: The pinned field is not moved while accessing the other
        // fields.
        let this = unsafe { self.as_mut().get_unchecked_mut() };
        let remaining = this.items.len() - this.position;
        let read = remaining.min(count);
        // SAFETY: The caller guarantees `index..index + count` is in bounds,
        // and `read` does not exceed `count`.
        output[index..index + read].copy_from_slice(&this.items[this.position..this.position + read]);
        this.position += read;
        Poll::Ready(Ok(read))
    }
}

/// Creates a task context backed by the no-op waker.
fn context() -> Context<'static> {
    Context::from_waker(Waker::noop())
}

/// Forwards reads through a pinned boxed asynchronous input trait object.
#[test]
fn test_box_async_input_forwards_pinned_trait_object_input() {
    let inner: Box<dyn AsyncInput<Item = u8>> = Box::new(PinnedByteInput {
        items: vec![1, 2, 3],
        position: 0,
        _pinned: PhantomPinned,
    });
    let mut input = BoxAsyncInput::new(inner);
    let mut context = context();
    let mut output = [0_u8; 2];

    assert!(input.is_buffered());
    assert!(input.get_ref().is_buffered());
    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut input), &mut context, &mut output),
        Poll::Ready(Ok(2))
    ));
    assert_eq!([1, 2], output);

    let mut inner = input.into_inner();
    assert!(matches!(
        AsyncInput::poll_read(inner.as_mut(), &mut context, &mut output[..1]),
        Poll::Ready(Ok(1))
    ));
    assert_eq!(3, output[0]);
}

#[test]
fn test_box_async_input_from_pin_recomposes_without_resetting_position() {
    let inner: Pin<Box<dyn AsyncInput<Item = u8>>> = Box::pin(PinnedByteInput {
        items: vec![1, 2, 3],
        position: 0,
        _pinned: PhantomPinned,
    });
    let address = inner.as_ref().get_ref() as *const dyn AsyncInput<Item = u8>;
    let mut input = BoxAsyncInput::from_pin(inner);
    let mut cx = context();
    let mut first = [0_u8; 1];
    assert!(input.is_buffered());
    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut first),
        Poll::Ready(Ok(1))
    ));
    assert_eq!([1], first);
    let inner = input.into_inner();
    assert!(std::ptr::eq(address, inner.as_ref().get_ref()));
    let mut input = qubit_io::AsyncCountingInput::new(BoxAsyncInput::from_pin(inner));
    let mut rest = [0_u8; 2];
    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut rest),
        Poll::Ready(Ok(2))
    ));
    assert_eq!([2, 3], rest);
    assert_eq!(2, input.items_read());
    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut first),
        Poll::Ready(Ok(0))
    ));
    assert_eq!(2, input.items_read());
}

struct SafeOverrideInput;

impl AsyncInput for SafeOverrideInput {
    type Item = u8;

    fn poll_read(self: Pin<&mut Self>, _: &mut Context<'_>, output: &mut [u8]) -> Poll<TransferResult<usize>> {
        output[0] = 42;
        Poll::Ready(Ok(1))
    }

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut [u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("boxed input must preserve the safe poll_read override")
    }
}

#[test]
fn test_box_async_input_forwards_safe_override_and_short_circuits_zero_count() {
    let mut input = BoxAsyncInput::new(Box::new(SafeOverrideInput));
    let mut cx = context();
    let mut output = [0_u8; 1];
    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut output),
        Poll::Ready(Ok(1))
    ));
    assert_eq!([42], output);
    // SAFETY: The zero-count range is valid in the destination.
    assert!(matches!(
        unsafe { AsyncInput::poll_read_unchecked(Pin::new(&mut input), &mut cx, &mut output, 0, 0) },
        Poll::Ready(Ok(0))
    ));
}

struct ErrorInput(std::io::ErrorKind);

impl AsyncInput for ErrorInput {
    type Item = u8;

    fn poll_read(self: Pin<&mut Self>, _: &mut Context<'_>, _: &mut [u8]) -> Poll<TransferResult<usize>> {
        Poll::Ready(Err(TransferError::from_io(
            std::io::Error::new(self.0, "scripted read error"),
            TransferProgress::Exact(0),
        )))
    }

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut [u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("safe override must be forwarded")
    }
}

#[test]
fn test_box_async_input_normalizes_errors_and_validates_safe_counts() {
    for kind in [std::io::ErrorKind::WouldBlock, std::io::ErrorKind::Interrupted] {
        let mut input = BoxAsyncInput::new(Box::new(ErrorInput(kind)));
        let mut cx = context();
        let result = AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut [0]);
        assert!(
            matches!(result, Poll::Ready(Err(ref error)) if error.kind() == std::io::ErrorKind::InvalidData && error.progress() == TransferProgress::Exact(0))
        );
    }

    let mut input = BoxAsyncInput::new(Box::new(SafeOverrideInput));
    let mut cx = context();
    let result = AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut []);
    assert!(matches!(result, Poll::Ready(Ok(0))));
}

struct UncheckedErrorInput(std::io::ErrorKind);

impl AsyncInput for UncheckedErrorInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut [u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        Poll::Ready(Err(TransferError::from_io(
            std::io::Error::new(self.0, "unchecked read error"),
            TransferProgress::Exact(0),
        )))
    }
}

#[test]
fn test_box_async_input_unchecked_normalizes_and_validates_counts() {
    let mut cx = context();
    for kind in [std::io::ErrorKind::WouldBlock, std::io::ErrorKind::Interrupted] {
        let mut input = BoxAsyncInput::new(Box::new(UncheckedErrorInput(kind)));
        // SAFETY: The one-item range is valid.
        let result = unsafe { AsyncInput::poll_read_unchecked(Pin::new(&mut input), &mut cx, &mut [0], 0, 1) };
        assert!(
            matches!(result, Poll::Ready(Err(ref error)) if error.kind() == std::io::ErrorKind::InvalidData && error.progress() == TransferProgress::Exact(0))
        );
    }
}

struct OverreportSafeInput;

impl AsyncInput for OverreportSafeInput {
    type Item = u8;

    fn poll_read(self: Pin<&mut Self>, _: &mut Context<'_>, output: &mut [u8]) -> Poll<TransferResult<usize>> {
        Poll::Ready(Ok(output.len() + 1))
    }

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut [u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("safe override must be forwarded")
    }
}

#[test]
fn test_box_async_input_rejects_safe_overreported_count() {
    let mut input = BoxAsyncInput::new(Box::new(OverreportSafeInput));
    let mut cx = context();
    let result = AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut [0]);
    assert!(
        matches!(result, Poll::Ready(Err(ref error)) if error.kind() == std::io::ErrorKind::InvalidData && error.progress() == TransferProgress::AtLeast(0))
    );
}
