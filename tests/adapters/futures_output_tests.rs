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
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use futures_io::AsyncWrite;
use qubit_io::AsyncOutput;
use qubit_io::AsyncClose;
use qubit_io::FuturesOutput;
use qubit_io::TransferProgress;

struct ErrorWriter(ErrorKind, Arc<super::support_tests::IdentityPayload>);

impl AsyncWrite for ErrorWriter {
    fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, _buffer: &[u8]) -> Poll<std::io::Result<usize>> {
        Poll::Ready(Err(Error::new(self.0, Arc::clone(&self.1))))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Err(Error::new(self.0, Arc::clone(&self.1))))
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Err(Error::new(self.0, Arc::clone(&self.1))))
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
        let payload = Arc::new(super::support_tests::IdentityPayload(4));
        let mut output = FuturesOutput::new(ErrorWriter(kind, Arc::clone(&payload)));
        let mut cx = context();

        // SAFETY: The requested range covers the one-element source.
        let write_result = unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[1], 0, 1) };
        let Poll::Ready(Err(write_error)) = write_result else {
            panic!("forbidden futures-io write error should be ready");
        };
        assert_eq!(ErrorKind::InvalidData, write_error.kind());
        assert_eq!(TransferProgress::Exact(0), write_error.progress());
        assert_eq!(
            Some(kind),
            write_error.raw_io_error().map(Error::kind)
        );
        assert!(super::support_tests::error_chain_has_io_kind(&write_error, kind));
        super::support_tests::assert_error_stage(&write_error, false);
        super::support_tests::assert_raw_payload_identity(write_error, kind, &payload);

        let flush_result = AsyncOutput::poll_flush(Pin::new(&mut output), &mut cx);
        let Poll::Ready(Err(flush_error)) = flush_result else {
            panic!("forbidden futures-io flush error should be ready");
        };
        assert_eq!(ErrorKind::InvalidData, flush_error.kind());
        assert_eq!(TransferProgress::Exact(0), flush_error.progress());
        assert_eq!(
            Some(kind),
            flush_error.raw_io_error().map(Error::kind)
        );
        assert!(super::support_tests::error_chain_has_io_kind(&flush_error, kind));
        super::support_tests::assert_error_stage(&flush_error, true);
        super::support_tests::assert_raw_payload_identity(flush_error, kind, &payload);

        let Poll::Ready(Err(close_error)) = AsyncClose::poll_close(Pin::new(&mut output), &mut cx) else {
            panic!("forbidden futures-io close error should be ready");
        };
        assert_eq!(ErrorKind::InvalidData, close_error.kind());
        assert_eq!(TransferProgress::Exact(0), close_error.progress());
        super::support_tests::assert_error_stage(&close_error, true);
        super::support_tests::assert_raw_payload_identity(close_error, kind, &payload);
    }
}

#[test]
fn test_futures_output_broken_pipe_is_passed_through_for_write_flush_and_close() {
    let payload = Arc::new(super::support_tests::IdentityPayload(7));
    let mut output = FuturesOutput::new(ErrorWriter(ErrorKind::BrokenPipe, Arc::clone(&payload)));
    let mut cx = context();

    // SAFETY: The requested range covers the one-element source.
    let Poll::Ready(Err(write_error)) =
        (unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[1], 0, 1) })
    else {
        panic!("BrokenPipe write error should be returned");
    };
    assert_eq!(ErrorKind::BrokenPipe, write_error.kind());
    assert_eq!(TransferProgress::Exact(0), write_error.progress());
    assert_eq!(Some(ErrorKind::BrokenPipe), write_error.raw_io_error().map(Error::kind));
    super::support_tests::assert_error_stage(&write_error, false);

    let Poll::Ready(Err(flush_error)) = AsyncOutput::poll_flush(Pin::new(&mut output), &mut cx) else {
        panic!("BrokenPipe flush error should be returned");
    };
    assert_eq!(ErrorKind::BrokenPipe, flush_error.kind());
    assert_eq!(TransferProgress::Exact(0), flush_error.progress());
    assert_eq!(Some(ErrorKind::BrokenPipe), flush_error.raw_io_error().map(Error::kind));
    super::support_tests::assert_error_stage(&flush_error, true);

    let Poll::Ready(Err(close_error)) = AsyncClose::poll_close(Pin::new(&mut output), &mut cx) else {
        panic!("BrokenPipe close error should be returned");
    };
    assert_eq!(ErrorKind::BrokenPipe, close_error.kind());
    assert_eq!(TransferProgress::Exact(0), close_error.progress());
    assert_eq!(Some(ErrorKind::BrokenPipe), close_error.raw_io_error().map(Error::kind));
    super::support_tests::assert_error_stage(&close_error, true);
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
    assert!(
        matches!(&result, Poll::Ready(Err(error)) if error.kind() == ErrorKind::InvalidData && error.progress() == TransferProgress::AtLeast(0))
    );
    // SAFETY: The zero-count range is valid in the source.
    assert!(matches!(
        unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[], 0, 0) },
        Poll::Ready(Ok(0))
    ));
}
