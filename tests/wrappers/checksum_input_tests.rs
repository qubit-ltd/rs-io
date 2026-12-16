// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Tests for [`qubit_io::ChecksumInput`].

use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::io;
use std::io::Cursor;
use std::io::ErrorKind;
use std::io::SeekFrom;

use qubit_io::ChecksumInput;
use qubit_io::Input;
use qubit_io::Seekable;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

use super::support_tests::SafeOverreportInput;
use super::support_tests::ScriptedInput;

#[derive(Default)]
struct RecordingHasher {
    calls: Vec<Vec<u8>>,
}

struct PartialErrorInput {
    progress: TransferProgress,
    calls: usize,
}

impl Input for PartialErrorInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        let confirmed = match self.progress {
            TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
        };
        assert!(confirmed <= count);
        output[index..index + confirmed].copy_from_slice(&b"0123456789abcdef"[..confirmed]);
        Err(TransferError::from_io(
            io::Error::new(ErrorKind::BrokenPipe, "partial checksum input"),
            self.progress,
        ))
    }
}

impl Hasher for RecordingHasher {
    fn finish(&self) -> u64 {
        self.calls.len() as u64
    }
    fn write(&mut self, bytes: &[u8]) {
        self.calls.push(bytes.to_vec());
    }
}

fn expected_checksum(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}

#[test]
fn test_checksum_input_hashes_successful_bytes_and_exposes_accessors() {
    let mut input = ChecksumInput::new(Cursor::new(b"abc".to_vec()), DefaultHasher::new());
    input.inner_mut().set_position(1);
    input.hasher_mut().write(b"x");
    let mut output = [0_u8; 2];

    assert!(!input.is_buffered());
    assert_eq!(2, input.read(&mut output).expect("read should succeed"));
    assert_eq!(b"bc", &output);
    assert_eq!(3, input.inner().position());
    assert_eq!(expected_checksum(b"xbc"), input.checksum());
    assert_eq!(expected_checksum(b"xbc"), input.hasher().finish());

    let (source, hasher) = input.into_parts();
    assert_eq!(3, source.position());
    assert_eq!(expected_checksum(b"xbc"), hasher.finish());
}

#[test]
fn test_checksum_input_does_not_hash_failed_or_invalid_reads() {
    let mut failing = ChecksumInput::new(ScriptedInput::<u8>::failing("read failed"), DefaultHasher::new());
    let mut output = [0_u8; 2];
    let error = failing.read(&mut output).expect_err("read error should be returned");
    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(expected_checksum(b""), failing.checksum());

    let mut invalid = ChecksumInput::new(ScriptedInput::<u8>::invalid_count(), DefaultHasher::new());
    let error = invalid
        .read(&mut output)
        .expect_err("invalid progress should be rejected");
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(expected_checksum(b""), invalid.checksum());
}

#[test]
fn test_checksum_input_forwards_seek_without_hashing() {
    let mut input = ChecksumInput::new(ScriptedInput::items(vec![1_u8]), DefaultHasher::new());

    assert_eq!(6, input.seek_to(SeekFrom::Start(6)).expect("seek should succeed"));
    assert_eq!(expected_checksum(b""), input.checksum());
}

#[test]
fn test_checksum_input_rejects_safe_overreported_count() {
    let mut wrapper = ChecksumInput::new(SafeOverreportInput, DefaultHasher::new());
    let before = wrapper.hasher().finish();
    let mut bytes = [0_u8; 4];
    let error = unsafe { Input::read_unchecked(&mut wrapper, &mut bytes, 1, 2) }.unwrap_err();
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(before, wrapper.hasher().finish());
}

#[test]
fn test_checksum_input_preserves_nonempty_chunks_and_skips_empty_reads() {
    let mut input = ChecksumInput::new(Cursor::new(b"abc".to_vec()), RecordingHasher::default());
    let mut empty = [];
    assert_eq!(0, input.read(&mut empty).expect("empty read should succeed"));
    let mut first = [0; 1];
    assert_eq!(1, input.read(&mut first).expect("first read should succeed"));
    let mut rest = [0; 2];
    assert_eq!(2, input.read(&mut rest).expect("second read should succeed"));
    assert_eq!(vec![b"a".to_vec(), b"bc".to_vec()], input.hasher().calls);
}

#[test]
fn test_checksum_input_hashes_initialized_prefix_from_failed_read() {
    let mut input = ChecksumInput::new(
        PartialErrorInput {
            progress: TransferProgress::Exact(3),
            calls: 0,
        },
        RecordingHasher::default(),
    );
    let mut output = [0; 10];

    let error = input.read(&mut output).unwrap_err();

    assert_eq!(b"012", &output[..3]);
    assert_eq!(vec![b"012".to_vec()], input.hasher().calls);
    assert_eq!(TransferProgress::Exact(3), error.progress());
}

#[test]
fn test_checksum_input_locks_after_at_least_progress() {
    let mut input = ChecksumInput::new(
        PartialErrorInput {
            progress: TransferProgress::AtLeast(3),
            calls: 0,
        },
        RecordingHasher::default(),
    );
    let mut output = [0; 10];

    let error = input.read(&mut output).unwrap_err();

    assert_eq!(b"012", &output[..3]);
    assert_eq!(vec![b"012".to_vec()], input.hasher().calls);
    assert_eq!(TransferProgress::AtLeast(3), error.progress());
    assert_eq!(TransferProgress::AtLeast(3), error.recovery_cause().unwrap().progress());
    assert_eq!(
        TransferProgress::Exact(0),
        input.read(&mut output).unwrap_err().progress()
    );
    assert_eq!(1, input.inner().calls);
}
