// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::any::type_name;
use std::io::Cursor;
use std::io::Error;
use std::io::ErrorKind;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use qubit_io::AsyncClose;
use qubit_io::AsyncOutput;
use qubit_io::TokioAsyncWrite;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;
use tokio::io::AsyncWrite;

#[test]
fn test_tokio_async_write_type_is_public() {
    assert!(type_name::<TokioAsyncWrite<Cursor<Vec<u8>>>>().contains("TokioAsyncWrite"));
}

#[derive(Clone, Copy)]
enum Action {
    Count(usize),
    Error(ErrorKind),
    PositiveProgressError,
    Pending,
}

struct Writer(Action, usize);

impl AsyncOutput for Writer {
    type Item = u8;
    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("safe poll_write override must be used")
    }
    fn poll_write(mut self: Pin<&mut Self>, _cx: &mut Context<'_>, _input: &[u8]) -> Poll<TransferResult<usize>> {
        self.1 += 1;
        match self.0 {
            Action::Count(n) => Poll::Ready(Ok(n)),
            Action::Error(k) => Poll::Ready(Err(TransferError::from_io(
                Error::new(k, "inner marker"),
                TransferProgress::Exact(0),
            ))),
            Action::PositiveProgressError => Poll::Ready(Err(TransferError::from_io(
                Error::new(ErrorKind::PermissionDenied, "positive progress is invalid for one poll"),
                TransferProgress::Exact(1),
            ))),
            Action::Pending => Poll::Pending,
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncClose for Writer {
    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

fn poll(action: Action, input: &[u8]) -> (Poll<std::io::Result<usize>>, usize) {
    let mut writer = TokioAsyncWrite::new(Writer(action, 0));
    let mut cx = Context::from_waker(Waker::noop());
    let result = AsyncWrite::poll_write(Pin::new(&mut writer), &mut cx, input);
    (result, writer.get_ref().1)
}

#[test]
fn test_tokio_async_write_validates_count_and_errors() {
    let (result, calls) = poll(Action::Count(1), b"ab");
    assert!(matches!(result, Poll::Ready(Ok(1))));
    assert_eq!(calls, 1);
    let error = match poll(Action::Count(3), b"ab").0 {
        Poll::Ready(Err(e)) => e,
        other => panic!("expected error, got {other:?}"),
    };
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let error = match poll(Action::Error(kind), b"ab").0 {
            Poll::Ready(Err(e)) => e,
            other => panic!("expected error, got {other:?}"),
        };
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        let transfer_error = error
            .get_ref()
            .and_then(|source| source.downcast_ref::<TransferError>())
            .expect("I/O error must retain the transfer error");
        assert!(super::support_tests::error_chain_has_io_kind(transfer_error, kind));
    }
    let error = match poll(Action::Error(ErrorKind::Other), b"ab").0 {
        Poll::Ready(Err(e)) => e,
        other => panic!("expected error, got {other:?}"),
    };
    assert_eq!(error.kind(), ErrorKind::Other);
    let error = match poll(Action::PositiveProgressError, b"ab").0 {
        Poll::Ready(Err(error)) => error,
        other => panic!("expected normalized error, got {other:?}"),
    };
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(
        Some(TransferProgress::AtLeast(0)),
        error
            .get_ref()
            .and_then(|source| source.downcast_ref::<TransferError>())
            .map(TransferError::progress)
    );
    assert!(matches!(poll(Action::Pending, b"ab").0, Poll::Pending));
}

#[test]
fn test_tokio_async_write_empty_input_skips_inner_poll() {
    let (result, calls) = poll(Action::Count(0), &[]);
    assert!(matches!(result, Poll::Ready(Ok(0))));
    assert_eq!(0, calls);
}
