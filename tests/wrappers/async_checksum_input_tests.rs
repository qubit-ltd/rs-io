// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::io;
use std::io::ErrorKind;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use qubit_io::AsyncChecksumInput;
use qubit_io::AsyncInput;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

use super::support_tests::TestStream;

/// Records each hasher write call so tests can inspect chunk boundaries.
#[derive(Default)]
struct RecordingHasher {
    calls: Vec<Vec<u8>>,
}

impl Hasher for RecordingHasher {
    fn finish(&self) -> u64 {
        self.calls.len() as u64
    }

    fn write(&mut self, bytes: &[u8]) {
        self.calls.push(bytes.to_vec());
    }
}

struct SliceInput {
    bytes: &'static [u8],
    position: usize,
}

struct ConfirmedPrefixErrorInput;

impl AsyncInput for ConfirmedPrefixErrorInput {
    type Item = u8;

    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, output: &mut [u8]) -> Poll<TransferResult<usize>> {
        output[..2].copy_from_slice(b"xy");
        Poll::Ready(Err(TransferError::from_io(
            io::Error::new(io::ErrorKind::BrokenPipe, "malformed checksum input poll error"),
            TransferProgress::AtLeast(2),
        )))
    }

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut [u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("safe override must be called")
    }
}

impl AsyncInput for SliceInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        output: &mut [u8],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        // SAFETY: Accessing fields through this mutable reference does not move
        // the pinned value, and `SliceInput` has no address-sensitive fields.
        let this = unsafe { self.get_unchecked_mut() };
        let read = count.min(this.bytes.len() - this.position);
        output[index..index + read].copy_from_slice(&this.bytes[this.position..this.position + read]);
        this.position += read;
        Poll::Ready(Ok(read))
    }
}

#[test]
fn test_async_checksum_input_starts_with_hasher_checksum() {
    let hasher = DefaultHasher::new();
    let expected = hasher.finish();
    let input = AsyncChecksumInput::new(TestStream, hasher);
    assert_eq!(expected, input.checksum());
}

#[test]
fn test_async_checksum_input_rejects_safe_overreported_count() {
    let mut wrapper = AsyncChecksumInput::new(super::support_tests::SafeOverreportInput, DefaultHasher::new());
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let before = wrapper.checksum();
    let mut bytes = [0_u8; 2];
    let result = AsyncInput::poll_read(Pin::new(&mut wrapper), &mut cx, &mut bytes);
    assert!(matches!(result, Poll::Ready(Err(ref error)) if error.kind() == ErrorKind::InvalidData));
    assert_eq!(before, wrapper.checksum());
}

#[test]
fn test_async_checksum_input_preserves_chunks_and_skips_empty_reads() {
    let mut input = AsyncChecksumInput::new(
        SliceInput {
            bytes: b"abc",
            position: 0,
        },
        RecordingHasher::default(),
    );
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut empty = [];
    assert!(matches!(
        Pin::new(&mut input).poll_read(&mut cx, &mut empty),
        Poll::Ready(Ok(0))
    ));
    let mut first = [0; 1];
    assert!(matches!(
        Pin::new(&mut input).poll_read(&mut cx, &mut first),
        Poll::Ready(Ok(1))
    ));
    let mut rest = [0; 2];
    assert!(matches!(
        Pin::new(&mut input).poll_read(&mut cx, &mut rest),
        Poll::Ready(Ok(2))
    ));
    assert_eq!(vec![b"a".to_vec(), b"bc".to_vec()], input.hasher().calls);
}

#[test]
fn test_async_checksum_input_does_not_hash_nonzero_poll_error_progress() {
    let mut input = AsyncChecksumInput::new(ConfirmedPrefixErrorInput, RecordingHasher::default());
    let mut cx = Context::from_waker(Waker::noop());
    let mut bytes = [0_u8; 3];

    let error = match Pin::new(&mut input).poll_read(&mut cx, &mut bytes) {
        Poll::Ready(Err(error)) => error,
        result => panic!("expected a ready error, got {result:?}"),
    };

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::AtLeast(0), error.progress());
    assert!(error.to_string().contains("malformed checksum input poll error"));
    assert!(input.hasher().calls.is_empty());
}
#[test]
fn test_async_checksum_input_unchecked_contract() {
    super::support_tests::check_async_input_wrapper_contract(|kind| {
        let inner = super::support_tests::AsyncErrorInput(kind);
        qubit_io::AsyncChecksumInput::new(inner, std::collections::hash_map::DefaultHasher::new())
    });
}
