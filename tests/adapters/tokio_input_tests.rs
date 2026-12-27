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

use qubit_io::AsyncInput;
use qubit_io::TokioInput;
use qubit_io::TransferProgress;
use tokio::io::AsyncRead;
use tokio::io::ReadBuf;

struct ErrorReader(ErrorKind, Arc<super::support_tests::IdentityPayload>);

impl AsyncRead for ErrorReader {
    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, _buffer: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Err(Error::new(self.0, Arc::clone(&self.1))))
    }
}

#[cfg(unix)]
struct HostSystemErrorReader(Option<Error>);

#[cfg(unix)]
impl AsyncRead for HostSystemErrorReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Ready(Err(self.0.take().expect("host error is returned once")))
    }
}

/// Creates a task context backed by the no-op waker.
fn context() -> Context<'static> {
    Context::from_waker(Waker::noop())
}

#[test]
fn test_tokio_input_type_is_public() {
    assert!(std::any::type_name::<TokioInput<Cursor<Vec<u8>>>>().contains("TokioInput"));
}

/// Tests that the Tokio input adapter rejects forbidden error kinds.
#[test]
fn test_tokio_input_rejects_forbidden_error_kinds() {
    for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let payload = Arc::new(super::support_tests::IdentityPayload(1));
        let mut input = TokioInput::new(ErrorReader(kind, Arc::clone(&payload)));
        let mut buffer = [0_u8; 1];
        let mut cx = context();

        // SAFETY: The requested range covers the one-element destination.
        let result = unsafe { AsyncInput::poll_read_unchecked(Pin::new(&mut input), &mut cx, &mut buffer, 0, 1) };
        let Poll::Ready(Err(error)) = result else {
            panic!("forbidden Tokio read error should be ready");
        };
        assert_eq!(ErrorKind::InvalidData, error.kind());
        assert_eq!(TransferProgress::Exact(0), error.progress());
        assert_eq!(Some(kind), error.raw_io_error().map(Error::kind));
        assert!(super::support_tests::error_chain_has_io_kind(&error, kind));
        assert!(error.to_string().contains("asynchronous I/O implementation returned"));
        super::support_tests::assert_error_stage(&error, false);
        super::support_tests::assert_raw_payload_identity(error, kind, &payload);
    }
}

#[cfg(unix)]
#[test]
fn test_tokio_input_preserves_interrupted_host_os_error_code() {
    // EINTR is 4 on the supported Unix host used for this adapter test.
    let original = Error::from_raw_os_error(4);
    assert_eq!(ErrorKind::Interrupted, original.kind());
    let expected_os_error = original.raw_os_error();
    let mut input = TokioInput::new(HostSystemErrorReader(Some(original)));
    let mut buffer = [0_u8; 1];
    let mut cx = context();

    // SAFETY: The requested range covers the one-element destination.
    let result = unsafe { AsyncInput::poll_read_unchecked(Pin::new(&mut input), &mut cx, &mut buffer, 0, 1) };
    let Poll::Ready(Err(error)) = result else {
        panic!("host Interrupted error should be normalized");
    };
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::Exact(0), error.progress());
    let raw = error.raw_io_error().expect("raw host system error is retained");
    assert_eq!(ErrorKind::Interrupted, raw.kind());
    assert_eq!(expected_os_error, raw.raw_os_error());
    super::support_tests::assert_error_stage(&error, false);
}
