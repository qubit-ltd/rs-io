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
use std::io::Result;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use qubit_io::AsyncOutput;
use qubit_io::AsyncClose;
use qubit_io::PinnedAsyncOutputExt;
use qubit_io::TokioOutput;
use qubit_io::TransferProgress;
use tokio::io::AsyncWrite;

struct ErrorWriter(ErrorKind, Arc<super::support_tests::IdentityPayload>);

impl AsyncWrite for ErrorWriter {
    fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, _buffer: &[u8]) -> Poll<Result<usize>> {
        Poll::Ready(Err(Error::new(self.0, Arc::clone(&self.1))))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<()>> {
        Poll::Ready(Err(Error::new(self.0, Arc::clone(&self.1))))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<()>> {
        Poll::Ready(Err(Error::new(self.0, Arc::clone(&self.1))))
    }
}

/// Creates a task context backed by the no-op waker.
fn context() -> Context<'static> {
    Context::from_waker(Waker::noop())
}

#[test]
fn test_tokio_output_type_is_public() {
    assert!(std::any::type_name::<TokioOutput<Cursor<Vec<u8>>>>().contains("TokioOutput"));
}

/// Tests that the Tokio output adapter rejects forbidden error kinds.
#[test]
fn test_tokio_output_rejects_forbidden_error_kinds() {
    for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let payload = Arc::new(super::support_tests::IdentityPayload(2));
        let mut output = TokioOutput::new(ErrorWriter(kind, Arc::clone(&payload)));
        let mut cx = context();

        // SAFETY: The requested range covers the one-element source.
        let write_result = unsafe { AsyncOutput::poll_write_unchecked(Pin::new(&mut output), &mut cx, &[1], 0, 1) };
        let Poll::Ready(Err(write_error)) = write_result else {
            panic!("forbidden Tokio write error should be ready");
        };
        assert_eq!(ErrorKind::InvalidData, write_error.kind());
        assert_eq!(TransferProgress::Exact(0), write_error.progress());
        assert_eq!(
            Some(kind),
            write_error.raw_io_error().map(Error::kind)
        );
        assert!(super::support_tests::error_chain_has_io_kind(&write_error, kind));
        assert!(write_error.to_string().contains("asynchronous I/O implementation returned"));
        super::support_tests::assert_error_stage(&write_error, false);
        super::support_tests::assert_raw_payload_identity(write_error, kind, &payload);

        let flush_result = AsyncOutput::poll_flush(Pin::new(&mut output), &mut cx);
        let Poll::Ready(Err(flush_error)) = flush_result else {
            panic!("forbidden Tokio flush error should be ready");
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
            panic!("forbidden Tokio shutdown error should be ready");
        };
        assert_eq!(ErrorKind::InvalidData, close_error.kind());
        assert_eq!(TransferProgress::Exact(0), close_error.progress());
        super::support_tests::assert_error_stage(&close_error, true);
        super::support_tests::assert_raw_payload_identity(close_error, kind, &payload);
    }
}

#[test]
fn test_tokio_output_broken_pipe_is_passed_through_for_write_flush_and_shutdown() {
    let payload = Arc::new(super::support_tests::IdentityPayload(5));
    let mut output = TokioOutput::new(ErrorWriter(ErrorKind::BrokenPipe, Arc::clone(&payload)));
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
        panic!("BrokenPipe shutdown error should be returned");
    };
    assert_eq!(ErrorKind::BrokenPipe, close_error.kind());
    assert_eq!(TransferProgress::Exact(0), close_error.progress());
    assert_eq!(Some(ErrorKind::BrokenPipe), close_error.raw_io_error().map(Error::kind));
    super::support_tests::assert_error_stage(&close_error, true);
}

#[test]
fn test_tokio_write_fully_future_preserves_raw_error_after_second_normalization() {
    let payload = Arc::new(super::support_tests::IdentityPayload(6));
    let mut output = TokioOutput::new(ErrorWriter(ErrorKind::Interrupted, Arc::clone(&payload)));
    let mut pinned = Pin::new(&mut output);
    let mut future = pinned.write_fully_async(&[1]);
    let mut cx = context();
    let Poll::Ready(Err(error)) = Future::poll(Pin::new(&mut future), &mut cx) else {
        panic!("named write-fully future should return forbidden error");
    };
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::Exact(0), error.progress());
    super::support_tests::assert_error_stage(&error, false);
    super::support_tests::assert_raw_payload_identity(error, ErrorKind::Interrupted, &payload);
}

struct OverreportWriter;

impl AsyncWrite for OverreportWriter {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, input: &[u8]) -> Poll<Result<usize>> {
        Poll::Ready(Ok(input.len() + 1))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_tokio_output_unchecked_rejects_overreported_count_and_zero_count_skips_io() {
    let mut output = TokioOutput::new(OverreportWriter);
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
