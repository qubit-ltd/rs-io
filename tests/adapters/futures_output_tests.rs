// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io::Cursor;
use std::io::Error;
use std::io::ErrorKind;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use futures_io::AsyncWrite;
use qubit_io::AsyncOutput;
use qubit_io::FuturesOutput;

struct ErrorWriter(ErrorKind);

impl AsyncWrite for ErrorWriter {
    fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, _buffer: &[u8]) -> Poll<std::io::Result<usize>> {
        Poll::Ready(Err(Error::new(self.0, "invalid async write error")))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Err(Error::new(self.0, "invalid async flush error")))
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Creates a task context backed by the no-op waker.
fn context() -> Context<'static> {
    Context::from_waker(Waker::noop())
}

#[test]
fn test_futures_output_type_is_public() {
    assert!(std::any::type_name::<FuturesOutput<Cursor<Vec<u8>>>>().contains("FuturesOutput"));
}

/// Tests that the futures-io output adapter rejects forbidden error kinds.
#[test]
fn test_futures_output_rejects_forbidden_error_kinds() {
    for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let mut output = FuturesOutput::new(ErrorWriter(kind));
        let mut cx = context();

        // SAFETY: The requested range covers the one-element source.
        let write_result = unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[1], 0, 1) };
        let Poll::Ready(Err(write_error)) = write_result else {
            panic!("forbidden futures-io write error should be ready");
        };
        assert_eq!(ErrorKind::InvalidData, write_error.kind());

        let flush_result = AsyncOutput::poll_flush(Pin::new(&mut output), &mut cx);
        let Poll::Ready(Err(flush_error)) = flush_result else {
            panic!("forbidden futures-io flush error should be ready");
        };
        assert_eq!(ErrorKind::InvalidData, flush_error.kind());
    }
}

struct OverreportWriter;

impl AsyncWrite for OverreportWriter {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, input: &[u8]) -> Poll<std::io::Result<usize>> {
        Poll::Ready(Ok(input.len() + 1))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_futures_output_unchecked_rejects_overreported_count_and_zero_count() {
    let mut output = FuturesOutput::new(OverreportWriter);
    let mut cx = context();
    // SAFETY: The requested range covers the one-element source.
    let result = unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[1], 0, 1) };
    assert!(matches!(result, Poll::Ready(Err(ref error)) if error.kind() == ErrorKind::InvalidData));
    // SAFETY: The zero-count range is valid in the source.
    assert!(matches!(
        unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[], 0, 0) },
        Poll::Ready(Ok(0))
    ));
}
