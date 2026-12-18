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

use futures_io::AsyncRead;
use qubit_io::AsyncInput;
use qubit_io::FuturesInput;
use qubit_io::TransferProgress;

struct ErrorReader(ErrorKind, Arc<super::support_tests::IdentityPayload>);

impl AsyncRead for ErrorReader {
    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, _buffer: &mut [u8]) -> Poll<std::io::Result<usize>> {
        Poll::Ready(Err(Error::new(self.0, Arc::clone(&self.1))))
    }
}

/// Creates a task context backed by the no-op waker.
fn context() -> Context<'static> {
    Context::from_waker(Waker::noop())
}

#[test]
fn test_futures_input_type_is_public() {
    assert!(std::any::type_name::<FuturesInput<Cursor<Vec<u8>>>>().contains("FuturesInput"));
}

/// Tests that the futures-io input adapter rejects forbidden error kinds.
#[test]
fn test_futures_input_rejects_forbidden_error_kinds() {
    for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let payload = Arc::new(super::support_tests::IdentityPayload(3));
        let mut input = FuturesInput::new(ErrorReader(kind, Arc::clone(&payload)));
        let mut buffer = [0_u8; 1];
        let mut cx = context();

        // SAFETY: The requested range covers the one-element destination.
        let result = unsafe { AsyncInput::poll_read_unchecked(Pin::new(&mut input), &mut cx, &mut buffer, 0, 1) };
        let Poll::Ready(Err(error)) = result else {
            panic!("forbidden futures-io read error should be ready");
        };
        assert_eq!(ErrorKind::InvalidData, error.kind());
        assert_eq!(TransferProgress::Exact(0), error.progress());
        assert_eq!(Some(kind), error.raw_io_error().map(Error::kind));
        assert!(super::support_tests::error_chain_has_io_kind(&error, kind));
        super::support_tests::assert_error_stage(&error, false);
        super::support_tests::assert_raw_payload_identity(error, kind, &payload);
    }
}

struct OverreportReader;

impl AsyncRead for OverreportReader {
    fn poll_read(self: Pin<&mut Self>, _: &mut Context<'_>, output: &mut [u8]) -> Poll<std::io::Result<usize>> {
        Poll::Ready(Ok(output.len() + 1))
    }
}

#[test]
fn test_futures_input_unchecked_rejects_overreported_count_and_zero_count() {
    let mut input = FuturesInput::new(OverreportReader);
    let mut cx = context();
    let mut bytes = [0_u8; 1];
    // SAFETY: The requested range covers the one-element destination.
    let result = unsafe { AsyncInput::poll_read_unchecked(Pin::new(&mut input), &mut cx, &mut bytes, 0, 1) };
    assert!(
        matches!(&result, Poll::Ready(Err(error)) if error.kind() == ErrorKind::InvalidData && error.progress() == TransferProgress::AtLeast(0))
    );
    // SAFETY: The zero-count range is valid in the destination.
    assert!(matches!(
        unsafe { AsyncInput::poll_read_unchecked(Pin::new(&mut input), &mut cx, &mut bytes, 0, 0) },
        Poll::Ready(Ok(0))
    ));
}
