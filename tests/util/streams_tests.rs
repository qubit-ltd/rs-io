// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::VecDeque;
use std::io::Cursor;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
use std::rc::Rc;

use qubit_io::DEFAULT_BUFFER_CAPACITY;
use qubit_io::Input;
use qubit_io::Output;
use qubit_io::Streams;
use qubit_io::TransferResult;
use qubit_io::std_io::ext::ReadExt;

struct InterruptedOnceReader {
    interrupted: bool,
    data: Cursor<Vec<u8>>,
}

struct ShortReadReader {
    data: Cursor<Vec<u8>>,
    max_read: usize,
    interrupted: bool,
}

impl ShortReadReader {
    fn new(data: &[u8], max_read: usize) -> Self {
        Self {
            data: Cursor::new(data.to_vec()),
            max_read,
            interrupted: false,
        }
    }
}

impl Read for ShortReadReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if !self.interrupted {
            self.interrupted = true;
            return Err(Error::new(ErrorKind::Interrupted, "interrupted once"));
        }
        let count = self.max_read.min(buffer.len());
        Read::read(&mut self.data, &mut buffer[..count])
    }
}

impl InterruptedOnceReader {
    fn new(data: &[u8]) -> Self {
        Self {
            interrupted: false,
            data: Cursor::new(data.to_vec()),
        }
    }
}

impl Read for InterruptedOnceReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if !self.interrupted {
            self.interrupted = true;
            return Err(Error::new(ErrorKind::Interrupted, "interrupted once"));
        }
        Read::read(&mut self.data, buffer)
    }
}

struct FailingReader;

impl Read for FailingReader {
    fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
        Err(Error::other("read failed"))
    }
}

struct OverreportingByteReader {
    valid_prefix: bool,
    calls: usize,
}

impl Read for OverreportingByteReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.calls += 1;
        if self.valid_prefix && self.calls == 1 {
            assert!(buffer.len() >= 2);
            buffer[..2].copy_from_slice(b"ab");
            return Ok(2);
        }
        buffer.fill(b'c');
        Ok(buffer.len() + 1)
    }
}

fn assert_overreported_byte_read(
    valid_prefix: bool,
    copy: impl FnOnce(&mut OverreportingByteReader, &mut Vec<u8>) -> std::io::Result<u64>,
) {
    let mut reader = OverreportingByteReader { valid_prefix, calls: 0 };
    let mut output = Vec::new();
    let error = copy(&mut reader, &mut output).expect_err("overreported byte read must fail");
    assert_eq!(ErrorKind::InvalidData, error.kind());
    let expected: &[u8] = if valid_prefix { b"ab" } else { b"" };
    assert_eq!(expected, output.as_slice());
    assert_eq!(if valid_prefix { 2 } else { 1 }, reader.calls);
}

struct FailingWriter;

impl Write for FailingWriter {
    fn write(&mut self, _buffer: &[u8]) -> std::io::Result<usize> {
        Err(Error::other("write failed"))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct PanicOnRead;

impl Read for PanicOnRead {
    fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
        panic!("zero-byte copy must not read")
    }
}

struct InterruptThenEofReader {
    data: Cursor<Vec<u8>>,
    interrupted: bool,
}

impl InterruptThenEofReader {
    fn new(data: &[u8]) -> Self {
        Self {
            data: Cursor::new(data.to_vec()),
            interrupted: false,
        }
    }
}

impl Read for InterruptThenEofReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.data.position() < self.data.get_ref().len() as u64 {
            return Read::read(&mut self.data, buffer);
        }
        if !self.interrupted {
            self.interrupted = true;
            return Err(Error::new(ErrorKind::Interrupted, "interrupted at eof"));
        }
        Ok(0)
    }
}

struct FailAfterDataReader {
    data: Cursor<Vec<u8>>,
}

impl FailAfterDataReader {
    fn new(data: &[u8]) -> Self {
        Self {
            data: Cursor::new(data.to_vec()),
        }
    }
}

impl Read for FailAfterDataReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.data.position() < self.data.get_ref().len() as u64 {
            return Read::read(&mut self.data, buffer);
        }
        Err(Error::other("tail read failed"))
    }
}

struct ChunkInput {
    chunks: VecDeque<Vec<u16>>,
}

struct ProgressFailureInput {
    chunks: VecDeque<Vec<u16>>,
    failed: bool,
}

#[derive(Debug)]
struct CustomReadPayload;

impl std::fmt::Display for CustomReadPayload {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("custom read payload")
    }
}

impl std::error::Error for CustomReadPayload {}

struct CustomFailureInput;

impl Input for CustomFailureInput {
    type Item = u16;

    unsafe fn read_unchecked(&mut self, _output: &mut [u16], _index: usize, _count: usize) -> TransferResult<usize> {
        Err(qubit_io::TransferError::from_io(
            Error::other(CustomReadPayload),
            qubit_io::TransferProgress::Exact(0),
        ))
    }
}

impl ProgressFailureInput {
    fn new(chunks: Vec<Vec<u16>>) -> Self {
        Self {
            chunks: VecDeque::from(chunks),
            failed: false,
        }
    }
}

impl Input for ProgressFailureInput {
    type Item = u16;

    unsafe fn read_unchecked(&mut self, output: &mut [u16], index: usize, count: usize) -> TransferResult<usize> {
        if let Some(chunk) = self.chunks.pop_front() {
            let read = count.min(chunk.len());
            output[index..index + read].copy_from_slice(&chunk[..read]);
            if read < chunk.len() {
                self.chunks.push_front(chunk[read..].to_vec());
            }
            return Ok(read);
        }
        if !self.failed {
            self.failed = true;
            return Err(qubit_io::TransferError::from_io(
                Error::from_raw_os_error(5),
                qubit_io::TransferProgress::Exact(2),
            ));
        }
        Ok(0)
    }
}

struct EofThenInput {
    calls: usize,
    error_after_eof: bool,
}

impl Input for EofThenInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, count: usize) -> TransferResult<usize> {
        if count == 0 {
            return Ok(0);
        }
        self.calls += 1;
        match self.calls {
            1 => {
                output[index] = b'a';
                Ok(1)
            }
            2 => Ok(0),
            _ if self.error_after_eof => Err(qubit_io::TransferError::from_io(
                Error::other("read after EOF"),
                qubit_io::TransferProgress::Exact(0),
            )),
            _ => {
                output[index] = b'b';
                Ok(1)
            }
        }
    }
}

struct StringItemInput {
    values: VecDeque<String>,
}

impl StringItemInput {
    fn new(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            values: values.into_iter().map(Into::into).collect(),
        }
    }
}

impl Input for StringItemInput {
    type Item = String;

    unsafe fn read_unchecked(&mut self, output: &mut [String], index: usize, count: usize) -> TransferResult<usize> {
        let read = count.min(self.values.len());
        for destination in &mut output[index..index + read] {
            *destination = self
                .values
                .pop_front()
                .expect("the read count is bounded by queued values");
        }
        Ok(read)
    }
}

impl ChunkInput {
    fn new(chunks: Vec<Vec<u16>>) -> Self {
        Self {
            chunks: VecDeque::from(chunks),
        }
    }
}

impl Input for ChunkInput {
    type Item = u16;

    unsafe fn read_unchecked(&mut self, output: &mut [u16], index: usize, count: usize) -> TransferResult<usize> {
        let Some(chunk) = self.chunks.pop_front() else {
            return Ok(0);
        };
        let read = count.min(chunk.len());
        output[index..index + read].copy_from_slice(&chunk[..read]);
        if read < chunk.len() {
            self.chunks.push_front(chunk[read..].to_vec());
        }
        Ok(read)
    }
}

struct InterruptedItemInput {
    interrupted: bool,
    inner: ChunkInput,
}

struct EventInput {
    step: usize,
    fail_tail: bool,
    events: Rc<RefCell<Vec<&'static str>>>,
}

impl Input for EventInput {
    type Item = u16;

    unsafe fn read_unchecked(&mut self, output: &mut [u16], index: usize, count: usize) -> TransferResult<usize> {
        if count == 0 {
            return Ok(0);
        }
        self.events.borrow_mut().push("read");
        if self.step < 2 {
            output[index] = self.step as u16 + 1;
            self.step += 1;
            Ok(1)
        } else if self.fail_tail {
            Err(qubit_io::TransferError::from_io(
                Error::other("tail read failed"),
                qubit_io::TransferProgress::Exact(0),
            ))
        } else {
            Ok(0)
        }
    }
}

struct EventOutput {
    values: Vec<u16>,
    events: Rc<RefCell<Vec<&'static str>>>,
}

#[derive(Default)]
struct PartialAcceptOutput {
    values: Vec<u16>,
    accepted_once: bool,
}

impl Output for PartialAcceptOutput {
    type Item = u16;

    unsafe fn write_unchecked(&mut self, input: &[u16], index: usize, count: usize) -> TransferResult<usize> {
        let accepted = if self.accepted_once { count } else { count.min(2) };
        self.values.extend_from_slice(&input[index..index + accepted]);
        self.accepted_once = true;
        Ok(accepted)
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

impl Output for EventOutput {
    type Item = u16;

    unsafe fn write_unchecked(&mut self, input: &[u16], index: usize, count: usize) -> TransferResult<usize> {
        self.events.borrow_mut().push("write");
        self.values.extend_from_slice(&input[index..index + count]);
        Ok(count)
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

struct OverreportingSafeReadItemInput;

impl Input for OverreportingSafeReadItemInput {
    type Item = u16;

    unsafe fn read_unchecked(&mut self, _output: &mut [u16], _index: usize, _count: usize) -> TransferResult<usize> {
        panic!("the safe read override must be used")
    }

    fn read(&mut self, output: &mut [u16]) -> TransferResult<usize> {
        Ok(output.len() + 1)
    }
}

impl InterruptedItemInput {
    fn new(chunks: Vec<Vec<u16>>) -> Self {
        Self {
            interrupted: false,
            inner: ChunkInput::new(chunks),
        }
    }
}

impl Input for InterruptedItemInput {
    type Item = u16;

    unsafe fn read_unchecked(&mut self, output: &mut [u16], index: usize, count: usize) -> TransferResult<usize> {
        if !self.interrupted {
            self.interrupted = true;
            return Err(qubit_io::TransferError::from_io(
                Error::new(ErrorKind::Interrupted, "interrupted"),
                qubit_io::TransferProgress::Exact(0),
            ));
        }
        // SAFETY: The caller supplied the same valid destination range.
        unsafe { self.inner.read_unchecked(output, index, count) }
    }
}

struct OverreportingItemInput;

impl Input for OverreportingItemInput {
    type Item = u16;

    unsafe fn read_unchecked(&mut self, _output: &mut [u16], _index: usize, count: usize) -> TransferResult<usize> {
        Ok(count + 1)
    }
}

struct OverreportingFullyItemInput;

impl Input for OverreportingFullyItemInput {
    type Item = u16;

    unsafe fn read_unchecked(&mut self, _output: &mut [u16], _index: usize, _count: usize) -> TransferResult<usize> {
        Ok(0)
    }

    fn read_fully(&mut self, output: &mut [u16]) -> TransferResult<usize> {
        Ok(output.len() + 1)
    }

    unsafe fn read_fully_unchecked(
        &mut self,
        _output: &mut [u16],
        _index: usize,
        count: usize,
    ) -> TransferResult<usize> {
        Ok(count + 1)
    }
}

struct FailingItemInput;

impl Input for FailingItemInput {
    type Item = u16;

    unsafe fn read_unchecked(&mut self, _output: &mut [u16], _index: usize, _count: usize) -> TransferResult<usize> {
        Err(qubit_io::TransferError::from_io(
            Error::other("read failed"),
            qubit_io::TransferProgress::Exact(0),
        ))
    }
}

#[derive(Default)]
struct CollectOutput {
    values: Vec<u16>,
}

#[derive(Default)]
struct StringItemOutput {
    values: Vec<String>,
}

impl Output for StringItemOutput {
    type Item = String;

    unsafe fn write_unchecked(&mut self, input: &[String], index: usize, count: usize) -> TransferResult<usize> {
        self.values.extend_from_slice(&input[index..index + count]);
        Ok(count)
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

impl Output for CollectOutput {
    type Item = u16;

    unsafe fn write_unchecked(&mut self, input: &[u16], index: usize, count: usize) -> TransferResult<usize> {
        self.values.extend_from_slice(&input[index..index + count]);
        Ok(count)
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

struct FailOnWriteItemOutput {
    values: Vec<u16>,
    fail: bool,
}

impl Output for FailOnWriteItemOutput {
    type Item = u16;

    unsafe fn write_unchecked(&mut self, input: &[u16], index: usize, count: usize) -> TransferResult<usize> {
        if self.fail {
            return Err(qubit_io::TransferError::from_io(
                Error::other("write failed"),
                qubit_io::TransferProgress::Exact(0),
            ));
        }
        self.values.extend_from_slice(&input[index..index + count]);
        Ok(count)
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

struct PartialThenFailItemOutput {
    values: Vec<u16>,
    fail_after: usize,
}

impl Output for PartialThenFailItemOutput {
    type Item = u16;

    unsafe fn write_unchecked(&mut self, input: &[u16], index: usize, count: usize) -> TransferResult<usize> {
        if self.values.len() >= self.fail_after {
            return Err(qubit_io::TransferError::from_io(
                Error::other("write failed after prefix"),
                qubit_io::TransferProgress::Exact(0),
            ));
        }
        let writable = (self.fail_after - self.values.len()).min(count);
        self.values.extend_from_slice(&input[index..index + writable]);
        Ok(writable)
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_copy_at_most_copies_at_most_requested_bytes() {
    let mut input = Cursor::new(b"abcdef".to_vec());
    let mut output = Vec::new();

    let copied = Streams::copy_at_most(&mut input, &mut output, 4).expect("copy should succeed");

    assert_eq!(4, copied);
    assert_eq!(b"abcd", output.as_slice());
    assert_eq!(4, input.position());
}

#[test]
fn test_copy_at_most_rejects_overreported_byte_read() {
    assert_overreported_byte_read(false, |reader, output| Streams::copy_at_most(reader, output, 3));
    assert_overreported_byte_read(false, |reader, output| {
        Streams::copy_at_most_with_buffer_size(reader, output, 3, 2)
    });
}

#[test]
fn test_copy_at_most_tail_rejects_overreported_byte_read() {
    assert_overreported_byte_read(true, |reader, output| {
        Streams::copy_at_most_with_buffer_size(reader, output, 3, 2)
    });
    assert_overreported_byte_read(true, |reader, output| Streams::copy_at_most(reader, output, 3));
}

#[test]
fn test_copy_delegates_reject_overreported_byte_read() {
    for valid_prefix in [false, true] {
        assert_overreported_byte_read(valid_prefix, |reader, output| {
            Streams::copy_to_end_limited(reader, output, 3)
        });
        assert_overreported_byte_read(valid_prefix, |reader, output| reader.copy_to_at_most(output, 3));
        assert_overreported_byte_read(valid_prefix, |reader, output| reader.copy_to_end_limited(output, 3));
    }
}

#[test]
fn test_copy_at_most_returns_partial_count_at_eof() {
    let mut input = Cursor::new(b"abc".to_vec());
    let mut output = Vec::new();

    let copied = Streams::copy_at_most(&mut input, &mut output, 5).expect("copy should stop at EOF");

    assert_eq!(3, copied);
    assert_eq!(b"abc", output.as_slice());
}

#[test]
fn test_copy_at_most_zero_bytes_does_not_read() {
    let mut input = PanicOnRead;
    let mut output = Vec::new();

    let copied = Streams::copy_at_most(&mut input, &mut output, 0).expect("zero-byte copy should succeed");

    assert_eq!(0, copied);
    assert!(output.is_empty());
}

#[test]
fn test_copy_at_most_retries_interrupted_reads() {
    let mut input = InterruptedOnceReader::new(b"abc");
    let mut output = Vec::new();

    let copied = Streams::copy_at_most(&mut input, &mut output, 3).expect("interrupted reads should be retried");

    assert_eq!(3, copied);
    assert_eq!(b"abc", output.as_slice());
}

#[test]
fn test_copy_at_most_returns_read_error() {
    let mut input = FailingReader;
    let mut output = Vec::new();

    let error =
        Streams::copy_at_most(&mut input, &mut output, 3).expect_err("non-interrupted read errors should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!("read failed", error.to_string());
}

#[test]
fn test_copy_at_most_returns_write_error() {
    let mut input = Cursor::new(b"abc".to_vec());
    let mut output = FailingWriter;

    let error = Streams::copy_at_most(&mut input, &mut output, 3).expect_err("write errors should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!("write failed", error.to_string());
}

#[test]
fn test_copy_at_most_with_buffer_size_copies_at_most_requested_bytes() {
    let mut input = Cursor::new(b"abcdef".to_vec());
    let mut output = Vec::new();

    let copied = Streams::copy_at_most_with_buffer_size(&mut input, &mut output, 4, 1)
        .expect("copy should succeed with a caller-selected buffer");

    assert_eq!(4, copied);
    assert_eq!(b"abcd", output.as_slice());
    assert_eq!(4, input.position());
}

#[test]
fn test_copy_at_most_with_large_buffer_allocates_only_active_limit() {
    let mut input = Cursor::new(b"a".to_vec());
    let mut output = Vec::new();

    let copied = Streams::copy_at_most_with_buffer_size(&mut input, &mut output, 1, usize::MAX)
        .expect("copy should allocate only the active one-byte limit");

    assert_eq!(1, copied);
    assert_eq!(b"a", output.as_slice());
}

#[test]
fn test_copy_at_most_zero_limit_skips_large_buffer_allocation() {
    let mut input = PanicOnRead;
    let mut output = Vec::new();

    let copied = Streams::copy_at_most_with_buffer_size(&mut input, &mut output, 0, usize::MAX)
        .expect("zero-byte copy should not allocate its copy buffer");

    assert_eq!(0, copied);
    assert!(output.is_empty());
}

#[test]
fn test_copy_at_most_with_buffer_size_rejects_zero_size() {
    let mut input = Cursor::new(b"abc".to_vec());
    let mut output = Vec::new();

    let error = Streams::copy_at_most_with_buffer_size(&mut input, &mut output, 3, 0)
        .expect_err("zero-sized copy buffers should be rejected");

    assert_eq!(ErrorKind::InvalidInput, error.kind());
    assert_eq!("copy buffer size must be greater than zero", error.to_string());
}

#[test]
fn test_copy_copies_until_eof() {
    let mut input = Cursor::new(b"abcdef".to_vec());
    let mut output = Vec::new();

    let copied = Streams::copy(&mut input, &mut output).expect("copy should reach EOF");

    assert_eq!(6, copied);
    assert_eq!(b"abcdef", output.as_slice());
}

#[test]
fn test_copy_returns_read_error() {
    let mut input = FailingReader;
    let mut output = Vec::new();

    let error = Streams::copy(&mut input, &mut output).expect_err("std copy read errors should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!("read failed", error.to_string());
}

#[test]
fn test_copy_functions_work_on_dyn_read_write() {
    let mut input = Cursor::new(b"abcdef".to_vec());
    let reader: &mut dyn Read = &mut input;
    let mut output = Vec::new();
    let writer: &mut dyn Write = &mut output;

    let copied = Streams::copy_at_most::<dyn Read, dyn Write>(reader, writer, 3).expect("dyn copy should succeed");

    assert_eq!(3, copied);
    assert_eq!(b"abc", output.as_slice());

    let mut input = Cursor::new(b"xyz".to_vec());
    let reader: &mut dyn Read = &mut input;
    let mut output = Vec::new();
    let writer: &mut dyn Write = &mut output;

    let copied = Streams::copy_to_end_limited::<dyn Read, dyn Write>(reader, writer, 3)
        .expect("dyn end-limited copy should succeed");

    assert_eq!(3, copied);
    assert_eq!(b"xyz", output.as_slice());
}

#[test]
fn test_copy_to_method_copies_remaining_bytes() {
    let mut input = Cursor::new(b"abcdef".to_vec());
    let mut output = Vec::new();

    let copied = input.copy_to(&mut output).expect("copy_to should copy until EOF");

    assert_eq!(6, copied);
    assert_eq!(b"abcdef", output.as_slice());
}

#[test]
fn test_copy_to_end_limited_returns_dyn_tail_probe_error() {
    let mut input = FailingReader;
    let reader: &mut dyn Read = &mut input;
    let mut output = Vec::new();

    let error = Streams::copy_to_end_limited::<dyn Read, Vec<u8>>(reader, &mut output, 0)
        .expect_err("dyn tail probe errors should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!("read failed", error.to_string());
}

#[test]
fn test_copy_to_end_limited_validates_tail_probe_read_count() {
    let mut input = OverreportingByteReader {
        valid_prefix: false,
        calls: 0,
    };
    let mut output = Vec::new();
    let error = Streams::copy_to_end_limited(&mut input, &mut output, 0)
        .expect_err("overreported tail probe count should be rejected");

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!("reader reported 2 items for a 1-item buffer", error.to_string());
    assert!(output.is_empty());
}

#[test]
fn test_copy_to_at_most_method_copies_at_most_requested_bytes() {
    let mut input = Cursor::new(b"abcdef".to_vec());
    let mut output = Vec::new();

    let copied = input
        .copy_to_at_most(&mut output, 4)
        .expect("copy_to_at_most should stop at the limit");

    assert_eq!(4, copied);
    assert_eq!(b"abcd", output.as_slice());
    assert_eq!(4, input.position());
}

#[test]
fn test_copy_to_end_limited_copies_exact_length() {
    let mut input = Cursor::new(b"abcd".to_vec());
    let mut output = Vec::new();

    let copied = Streams::copy_to_end_limited(&mut input, &mut output, 4)
        .expect("copy_to_end_limited should accept exact-length input");

    assert_eq!(4, copied);
    assert_eq!(b"abcd", output.as_slice());
    assert_eq!(4, input.position());
}

#[test]
fn test_copy_to_end_limited_copies_shorter_input() {
    let mut input = Cursor::new(b"abc".to_vec());
    let mut output = Vec::new();

    let copied =
        Streams::copy_to_end_limited(&mut input, &mut output, 4).expect("copy_to_end_limited should stop at EOF");

    assert_eq!(3, copied);
    assert_eq!(b"abc", output.as_slice());
    assert_eq!(3, input.position());
}

#[test]
fn test_copy_to_end_limited_rejects_oversized_input() {
    let mut input = Cursor::new(b"abcdef".to_vec());
    let mut output = Vec::new();

    let error = Streams::copy_to_end_limited(&mut input, &mut output, 4)
        .expect_err("copy_to_end_limited should reject oversized input");

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!("input exceeds maximum length of 4 bytes", error.to_string());
    assert_eq!(b"abcd", output.as_slice());
    assert_eq!(5, input.position());
}

#[test]
fn test_copy_to_end_limited_retries_interrupted_tail_probe() {
    let mut input = InterruptThenEofReader::new(b"abcd");
    let mut output = Vec::new();

    let copied =
        Streams::copy_to_end_limited(&mut input, &mut output, 4).expect("interrupted EOF probe should be retried");

    assert_eq!(4, copied);
    assert_eq!(b"abcd", output.as_slice());
}

#[test]
fn test_copy_to_end_limited_returns_copy_read_error() {
    let mut input = FailingReader;
    let mut output = Vec::new();

    let error =
        Streams::copy_to_end_limited(&mut input, &mut output, 4).expect_err("copy read errors should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!("read failed", error.to_string());
    assert!(output.is_empty());
}

#[test]
fn test_copy_to_end_limited_returns_copy_write_error() {
    let mut input = Cursor::new(b"abcd".to_vec());
    let mut output = FailingWriter;

    let error =
        Streams::copy_to_end_limited(&mut input, &mut output, 4).expect_err("copy write errors should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!("write failed", error.to_string());
}

#[test]
fn test_copy_to_end_limited_returns_tail_probe_error() {
    let mut input = FailAfterDataReader::new(b"abcd");
    let mut output = Vec::new();

    let error = Streams::copy_to_end_limited(&mut input, &mut output, 4)
        .expect_err("tail probe read errors should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!("tail read failed", error.to_string());
    assert_eq!(b"abcd", output.as_slice());
}

#[test]
fn test_copy_to_end_limited_method_rejects_oversized_input() {
    let mut input = Cursor::new(b"abcdef".to_vec());
    let mut output = Vec::new();

    let error = input
        .copy_to_end_limited(&mut output, 4)
        .expect_err("copy_to_end_limited method should reject oversized input");

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(b"abcd", output.as_slice());
    assert_eq!(5, input.position());
}

#[test]
fn test_read_to_end_limited_returns_vec_when_input_fits() {
    let mut input = Cursor::new(b"abc".to_vec());

    let data = input.read_to_end_limited(3).expect("input within limit should be read");

    assert_eq!(b"abc", data.as_slice());
}

#[test]
fn test_read_to_end_limited_rejects_input_beyond_limit() {
    let mut input = Cursor::new(b"abcd".to_vec());

    let error = input
        .read_to_end_limited(3)
        .expect_err("input beyond limit should fail");

    assert_eq!(ErrorKind::InvalidData, error.kind());
}

#[test]
fn test_copy_input_to_output_copies_all_remaining_items() {
    let mut input = ChunkInput::new(vec![vec![1, 2], vec![3, 4]]);
    let mut output = CollectOutput::default();

    let copied = Streams::copy_input_to_output(&mut input, &mut output).expect("item copy should reach EOF");

    assert_eq!(4, copied);
    assert_eq!(&[1, 2, 3, 4], output.values.as_slice());
}

#[test]
fn test_copy_item_streams_support_clone_only_items() {
    let mut input = StringItemInput::new(["alpha", "beta", "gamma"]);
    let mut output = StringItemOutput::default();

    assert_eq!(
        3,
        Streams::copy_input_to_output(&mut input, &mut output).expect("string item copy should succeed")
    );
    assert_eq!(output.values, ["alpha", "beta", "gamma"]);

    let mut input = StringItemInput::new(["delta", "epsilon"]);
    let mut output = StringItemOutput::default();
    assert_eq!(
        1,
        Streams::copy_input_to_output_at_most(&mut input, &mut output, 1)
            .expect("bounded string item copy should succeed")
    );
    assert_eq!(output.values, ["delta"]);

    let mut input = StringItemInput::new(["zeta", "eta"]);
    let mut output = StringItemOutput::default();
    assert_eq!(
        2,
        Streams::copy_input_to_output_end_limited(&mut input, &mut output, 2)
            .expect("length-limited string item copy should succeed")
    );
    assert_eq!(output.values, ["zeta", "eta"]);
}

#[test]
fn test_copy_input_to_output_retries_interrupted_reads() {
    let mut input = InterruptedItemInput::new(vec![vec![1, 2, 3]]);
    let mut output = CollectOutput::default();

    let copied =
        Streams::copy_input_to_output(&mut input, &mut output).expect("interrupted item reads should be retried");

    assert_eq!(3, copied);
    assert_eq!(&[1, 2, 3], output.values.as_slice());
}

#[test]
fn test_copy_input_to_output_forwards_each_read_before_next_read() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut input = EventInput {
        step: 0,
        fail_tail: false,
        events: Rc::clone(&events),
    };
    let mut output = EventOutput {
        values: Vec::new(),
        events: Rc::clone(&events),
    };
    assert_eq!(Streams::copy_input_to_output(&mut input, &mut output).unwrap(), 2);
    assert_eq!(output.values, [1, 2]);
    assert_eq!(*events.borrow(), ["read", "write", "read", "write", "read"]);
}

#[test]
fn test_copy_input_to_output_at_most_forwards_each_read_before_next_read() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut input = EventInput {
        step: 0,
        fail_tail: true,
        events: Rc::clone(&events),
    };
    let mut output = EventOutput {
        values: Vec::new(),
        events: Rc::clone(&events),
    };
    assert_eq!(
        Streams::copy_input_to_output_at_most(&mut input, &mut output, 2).unwrap(),
        2
    );
    assert_eq!(output.values, [1, 2]);
    assert_eq!(*events.borrow(), ["read", "write", "read", "write"]);
}

#[test]
fn test_copy_input_to_output_keeps_forwarded_prefix_on_later_read_error() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut input = EventInput {
        step: 0,
        fail_tail: true,
        events: Rc::clone(&events),
    };
    let mut output = EventOutput {
        values: Vec::new(),
        events: Rc::clone(&events),
    };
    let error = Streams::copy_input_to_output(&mut input, &mut output).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Other);
    assert_eq!(qubit_io::TransferProgress::Exact(2), error.progress());
    assert_eq!("tail read failed", error.raw_io_error().unwrap().to_string());
    assert_eq!(output.values, [1, 2]);
}

#[test]
fn test_copy_input_to_output_at_most_keeps_forwarded_prefix_on_later_read_error() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut input = EventInput {
        step: 0,
        fail_tail: true,
        events: Rc::clone(&events),
    };
    let mut output = EventOutput {
        values: Vec::new(),
        events: Rc::clone(&events),
    };
    let error = Streams::copy_input_to_output_at_most(&mut input, &mut output, 3).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Other);
    assert_eq!(qubit_io::TransferProgress::Exact(2), error.progress());
    assert_eq!("tail read failed", error.raw_io_error().unwrap().to_string());
    assert_eq!(output.values, [1, 2]);
}

#[test]
fn test_copy_source_error_keeps_source_progress_in_cause_chain() {
    let mut input = ProgressFailureInput::new(vec![vec![1, 2, 3, 4]]);
    let mut output = CollectOutput::default();

    let error = Streams::copy_input_to_output(&mut input, &mut output).unwrap_err();

    assert_eq!(qubit_io::TransferProgress::Exact(4), error.progress());
    assert_eq!([1, 2, 3, 4], output.values.as_slice());
    let source = std::error::Error::source(&error).unwrap().source().unwrap();
    let original = source.downcast_ref::<qubit_io::TransferError>().unwrap();
    assert_eq!(qubit_io::TransferProgress::Exact(2), original.progress());
    assert_eq!(Some(5), original.raw_io_error().unwrap().raw_os_error());
}

#[test]
fn test_copy_end_limited_source_error_reports_no_destination_progress() {
    let mut input = ProgressFailureInput::new(vec![vec![1, 2, 3, 4]]);
    let mut output = CollectOutput::default();

    let error = Streams::copy_input_to_output_end_limited(&mut input, &mut output, 8).unwrap_err();

    assert_eq!(qubit_io::TransferProgress::Exact(0), error.progress());
    assert!(output.values.is_empty());
    let source = std::error::Error::source(&error).unwrap().source().unwrap();
    let original = source.downcast_ref::<qubit_io::TransferError>().unwrap();
    assert_eq!(qubit_io::TransferProgress::Exact(6), original.progress());
}

#[test]
fn test_copy_source_error_preserves_custom_cause_payload() {
    let mut input = CustomFailureInput;
    let mut output = CollectOutput::default();

    let error = Streams::copy_input_to_output(&mut input, &mut output).unwrap_err();
    let payload = error
        .raw_io_error()
        .and_then(Error::get_ref)
        .and_then(|cause| cause.downcast_ref::<CustomReadPayload>());

    assert!(payload.is_some());
}

#[test]
fn test_copy_partial_target_acceptance_then_source_failure_reports_delivered_prefix() {
    let mut input = ProgressFailureInput::new(vec![vec![1, 2, 3, 4]]);
    let mut output = PartialAcceptOutput::default();

    let error = Streams::copy_input_to_output_at_most(&mut input, &mut output, 8).unwrap_err();

    assert_eq!(qubit_io::TransferProgress::Exact(4), error.progress());
    assert_eq!([1, 2, 3, 4], output.values.as_slice());
    let source = std::error::Error::source(&error).unwrap().source().unwrap();
    let original = source.downcast_ref::<qubit_io::TransferError>().unwrap();
    assert_eq!(qubit_io::TransferProgress::Exact(2), original.progress());
}

#[test]
fn test_copy_input_to_output_at_most_retries_interrupted_reads() {
    let mut input = InterruptedItemInput::new(vec![vec![1, 2, 3]]);
    let mut output = CollectOutput::default();
    assert_eq!(
        Streams::copy_input_to_output_at_most(&mut input, &mut output, 2).unwrap(),
        2
    );
    assert_eq!(output.values, [1, 2]);
    let mut remaining = [0; 1];
    assert_eq!(input.read(&mut remaining).unwrap(), 1);
    assert_eq!(remaining, [3]);
}

#[test]
fn test_copy_input_to_output_returns_read_error() {
    let mut input = FailingItemInput;
    let mut output = CollectOutput::default();

    let error =
        Streams::copy_input_to_output(&mut input, &mut output).expect_err("item read errors should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(qubit_io::TransferProgress::Exact(0), error.progress());
    assert_eq!("read failed", error.raw_io_error().unwrap().to_string());
    assert!(output.values.is_empty());
}

#[test]
fn test_copy_input_to_output_returns_write_error() {
    let mut input = ChunkInput::new(vec![vec![1, 2, 3]]);
    let mut output = FailOnWriteItemOutput {
        values: Vec::new(),
        fail: true,
    };

    let error =
        Streams::copy_input_to_output(&mut input, &mut output).expect_err("item write errors should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(qubit_io::TransferProgress::Exact(0), error.progress());
    assert_eq!("write failed", error.raw_io_error().unwrap().to_string());
    assert!(output.values.is_empty());
}

#[test]
fn test_copy_input_to_output_rejects_overreported_read_count() {
    let mut input = OverreportingItemInput;
    let mut output = CollectOutput::default();

    let error =
        Streams::copy_input_to_output(&mut input, &mut output).expect_err("overreported item read counts should fail");

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert!(output.values.is_empty());
}

#[test]
fn test_copy_input_to_output_rejects_overridden_safe_read_count() {
    let mut input = OverreportingSafeReadItemInput;
    let mut output = CollectOutput::default();

    let error = Streams::copy_input_to_output(&mut input, &mut output)
        .expect_err("overridden read_fully count should be validated");

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert!(output.values.is_empty());
}

#[test]
fn test_copy_input_to_output_at_most_copies_requested_items() {
    let mut input = ChunkInput::new(vec![vec![1, 2], vec![3, 4]]);
    let mut output = CollectOutput::default();

    let copied = Streams::copy_input_to_output_at_most(&mut input, &mut output, 3)
        .expect("bounded item copy should stop at the limit");

    assert_eq!(3, copied);
    assert_eq!(&[1, 2, 3], output.values.as_slice());
}

#[test]
fn test_copy_input_to_output_at_most_zero_returns_immediately() {
    let mut input = ChunkInput::new(vec![vec![1, 2, 3]]);
    let mut output = CollectOutput::default();

    let copied = Streams::copy_input_to_output_at_most(&mut input, &mut output, 0)
        .expect("zero-length item copy should succeed");

    assert_eq!(0, copied);
    assert!(output.values.is_empty());
}

#[test]
fn test_copy_input_to_output_at_most_stops_at_eof() {
    let mut input = ChunkInput::new(vec![vec![1, 2]]);
    let mut output = CollectOutput::default();

    let copied = Streams::copy_input_to_output_at_most(&mut input, &mut output, 10)
        .expect("bounded item copy should stop at EOF");

    assert_eq!(2, copied);
    assert_eq!(&[1, 2], output.values.as_slice());
}

#[test]
fn test_copy_input_to_output_at_most_returns_read_error() {
    let mut input = FailingItemInput;
    let mut output = CollectOutput::default();

    let error = Streams::copy_input_to_output_at_most(&mut input, &mut output, 3)
        .expect_err("bounded item copy should propagate read errors");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(qubit_io::TransferProgress::Exact(0), error.progress());
    assert_eq!("read failed", error.raw_io_error().unwrap().to_string());
    assert!(output.values.is_empty());
}

#[test]
fn test_copy_input_to_output_at_most_returns_write_error() {
    let mut input = ChunkInput::new(vec![vec![1, 2, 3]]);
    let mut output = FailOnWriteItemOutput {
        values: Vec::new(),
        fail: true,
    };

    let error = Streams::copy_input_to_output_at_most(&mut input, &mut output, 3)
        .expect_err("bounded item copy should propagate write errors");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(qubit_io::TransferProgress::Exact(0), error.progress());
    assert_eq!("write failed", error.raw_io_error().unwrap().to_string());
}

#[test]
fn test_copy_input_to_output_at_most_rejects_overridden_safe_read_count() {
    let mut input = OverreportingSafeReadItemInput;
    let mut output = CollectOutput::default();

    let error = Streams::copy_input_to_output_at_most(&mut input, &mut output, 3)
        .expect_err("overridden read_fully count should be validated");

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert!(output.values.is_empty());
}

#[test]
fn test_copy_input_to_output_end_limited_copies_within_limit() {
    let mut input = ChunkInput::new(vec![vec![1, 2], vec![3]]);
    let mut output = CollectOutput::default();

    let copied = Streams::copy_input_to_output_end_limited(&mut input, &mut output, 4)
        .expect("end-limited item copy should accept short input");

    assert_eq!(3, copied);
    assert_eq!(&[1, 2, 3], output.values.as_slice());
}

#[test]
fn test_copy_input_to_output_end_limited_stops_at_first_eof_before_error() {
    let mut input = EofThenInput {
        calls: 0,
        error_after_eof: true,
    };
    let mut output = Vec::new();

    let copied = Streams::copy_input_to_output_end_limited(&mut input, &mut output, 3)
        .expect("copy should stop at the first EOF");

    assert_eq!(1, copied);
    assert_eq!(b"a", output.as_slice());
    assert_eq!(2, input.calls);
}

#[test]
fn test_copy_input_to_output_end_limited_preserves_data_after_first_eof() {
    let mut input = EofThenInput {
        calls: 0,
        error_after_eof: false,
    };
    let mut output = Vec::new();

    let copied = Streams::copy_input_to_output_end_limited(&mut input, &mut output, 3)
        .expect("copy should stop at the first EOF");

    assert_eq!(1, copied);
    assert_eq!(b"a", output.as_slice());
    assert_eq!(2, input.calls);

    let mut next = [0];
    assert_eq!(1, input.read(&mut next).expect("remaining item should be readable"));
    assert_eq!(b'b', next[0]);
}

#[test]
fn test_copy_input_to_output_end_limited_accepts_empty_input() {
    let mut input = ChunkInput::new(vec![]);
    let mut output = CollectOutput::default();

    let copied = Streams::copy_input_to_output_end_limited(&mut input, &mut output, 3)
        .expect("end-limited item copy should accept empty input");

    assert_eq!(0, copied);
    assert!(output.values.is_empty());
}

#[test]
fn test_copy_input_to_output_end_limited_rejects_oversized_input() {
    let mut input = ChunkInput::new(vec![vec![1, 2], vec![3, 4]]);
    let mut output = CollectOutput::default();

    let error = Streams::copy_input_to_output_end_limited(&mut input, &mut output, 3)
        .expect_err("oversized item input should be rejected");

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(qubit_io::TransferProgress::Exact(0), error.progress());
    assert_eq!(
        "input exceeds maximum length of 3 items",
        error.raw_io_error().unwrap().to_string()
    );
    assert!(output.values.is_empty());
}

#[test]
fn test_copy_input_to_output_end_limited_retries_interrupted_reads() {
    let mut input = InterruptedItemInput::new(vec![vec![1, 2, 3]]);
    let mut output = CollectOutput::default();

    let copied = Streams::copy_input_to_output_end_limited(&mut input, &mut output, 3)
        .expect("end-limited item copy should retry interrupted reads");

    assert_eq!(3, copied);
    assert_eq!(&[1, 2, 3], output.values.as_slice());
}

#[test]
fn test_copy_input_to_output_end_limited_returns_read_error() {
    let mut input = FailingItemInput;
    let mut output = CollectOutput::default();

    let error = Streams::copy_input_to_output_end_limited(&mut input, &mut output, 3)
        .expect_err("end-limited item copy should propagate read errors");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(qubit_io::TransferProgress::Exact(0), error.progress());
    assert_eq!("read failed", error.raw_io_error().unwrap().to_string());
    assert!(output.values.is_empty());
}

#[test]
fn test_copy_input_to_output_end_limited_returns_write_error() {
    let mut input = ChunkInput::new(vec![vec![1, 2, 3]]);
    let mut output = FailOnWriteItemOutput {
        values: Vec::new(),
        fail: true,
    };

    let error = Streams::copy_input_to_output_end_limited(&mut input, &mut output, 3)
        .expect_err("flush of collected items should propagate errors");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(qubit_io::TransferProgress::Exact(0), error.progress());
    assert_eq!("write failed", error.raw_io_error().unwrap().to_string());
    assert!(output.values.is_empty());
}

#[test]
fn test_copy_input_to_output_end_limited_rejects_overridden_read_fully_count() {
    let mut input = OverreportingFullyItemInput;
    let mut output = CollectOutput::default();
    let max_items = DEFAULT_BUFFER_CAPACITY as u64 + 1;

    let error = Streams::copy_input_to_output_end_limited(&mut input, &mut output, max_items)
        .expect_err("overridden read_fully count should be validated");

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert!(output.values.is_empty());
}

#[test]
fn test_copy_input_to_output_end_limited_write_error_may_leave_partial_output() {
    let mut input = ChunkInput::new(vec![vec![1, 2, 3]]);
    let mut output = PartialThenFailItemOutput {
        values: Vec::new(),
        fail_after: 1,
    };

    let error = Streams::copy_input_to_output_end_limited(&mut input, &mut output, 3)
        .expect_err("write errors after EOF should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(qubit_io::TransferProgress::Exact(1), error.progress());
    assert_eq!("write failed after prefix", error.raw_io_error().unwrap().to_string());
    assert_eq!(&[1], output.values.as_slice());
}

#[test]
fn test_content_eq_compares_streams() {
    let mut left = Cursor::new(b"abc".to_vec());
    let mut same = Cursor::new(b"abc".to_vec());

    assert!(Streams::content_eq(&mut left, &mut same).expect("equal streams should compare"));

    let mut left = Cursor::new(b"abc".to_vec());
    let mut different = Cursor::new(b"abd".to_vec());

    assert!(!Streams::content_eq(&mut left, &mut different).expect("different streams should compare"));
}

#[test]
fn test_content_eq_returns_read_error() {
    let mut left = FailingReader;
    let mut right = Cursor::new(b"abc".to_vec());

    let error = Streams::content_eq(&mut left, &mut right).expect_err("content_eq should return compare read errors");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!("read failed", error.to_string());
}

#[test]
fn test_compare_content_returns_lexicographic_ordering() {
    let mut less = Cursor::new(b"abc".to_vec());
    let mut greater = Cursor::new(b"abd".to_vec());
    let mut prefix = Cursor::new(b"ab".to_vec());
    let mut full = Cursor::new(b"abc".to_vec());

    assert_eq!(
        Ordering::Less,
        Streams::compare_content(&mut less, &mut greater).expect("streams should compare")
    );
    assert_eq!(
        Ordering::Less,
        Streams::compare_content(&mut prefix, &mut full).expect("prefix should compare")
    );

    let mut full = Cursor::new(b"abc".to_vec());
    let mut prefix = Cursor::new(b"ab".to_vec());
    assert_eq!(
        Ordering::Greater,
        Streams::compare_content(&mut full, &mut prefix).expect("full stream should compare")
    );

    let mut left = Cursor::new(b"abc".to_vec());
    let mut right = Cursor::new(b"abc".to_vec());
    assert_eq!(
        Ordering::Equal,
        Streams::compare_content(&mut left, &mut right).expect("equal streams should compare")
    );
}

#[test]
fn test_compare_content_with_buffer_size_uses_requested_size() {
    let mut left = Cursor::new(b"abc".to_vec());
    let mut right = Cursor::new(b"abd".to_vec());

    assert_eq!(
        Ordering::Less,
        Streams::compare_content_with_buffer_size(&mut left, &mut right, 1)
            .expect("streams should compare with a caller-selected buffer")
    );
    assert_eq!(3, left.position());
    assert_eq!(3, right.position());
}

#[test]
fn test_compare_content_with_buffer_size_rejects_zero_size() {
    let mut left = Cursor::new(b"abc".to_vec());
    let mut right = Cursor::new(b"abc".to_vec());

    let error = Streams::compare_content_with_buffer_size(&mut left, &mut right, 0)
        .expect_err("zero-sized compare buffers should be rejected");

    assert_eq!(ErrorKind::InvalidInput, error.kind());
    assert_eq!("compare buffer size must be greater than zero", error.to_string());
}

#[test]
fn test_compare_content_returns_left_read_error() {
    let mut left = FailingReader;
    let mut right = Cursor::new(b"abc".to_vec());

    let error = Streams::compare_content(&mut left, &mut right).expect_err("left read errors should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!("read failed", error.to_string());
}

#[test]
fn test_compare_content_returns_right_read_error() {
    let mut left = Cursor::new(b"abc".to_vec());
    let mut right = FailingReader;

    let error = Streams::compare_content(&mut left, &mut right).expect_err("right read errors should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!("read failed", error.to_string());
}

#[test]
fn test_copy_at_most_impl_retries_interrupted_reads_for_typed_streams() {
    let mut input = InterruptedOnceReader::new(b"abc");
    let mut output = Vec::new();

    let copied =
        Streams::copy_at_most(&mut input, &mut output, 3).expect("typed copy_at_most should retry interrupted reads");

    assert_eq!(3, copied);
    assert_eq!(b"abc", output.as_slice());
}

#[test]
fn test_compare_content_with_buffer_size_continues_across_equal_chunks() {
    let mut left = Cursor::new(b"abcdef".to_vec());
    let mut right = Cursor::new(b"abcdef".to_vec());

    assert_eq!(
        Ordering::Equal,
        Streams::compare_content_with_buffer_size(&mut left, &mut right, 2)
            .expect("equal streams should compare across multiple chunks")
    );
    assert_eq!(6, left.position());
    assert_eq!(6, right.position());
}

#[test]
fn test_compare_content_with_buffer_size_detects_shorter_stream() {
    let mut left = Cursor::new(b"abc".to_vec());
    let mut right = Cursor::new(b"abcd".to_vec());

    assert_eq!(
        Ordering::Less,
        Streams::compare_content_with_buffer_size(&mut left, &mut right, 4)
            .expect("shorter stream should compare as less")
    );
}

#[test]
fn test_compare_short_reads_ignore_chunk_boundaries() {
    let cases = [
        ("equal", b"abcdef".as_slice(), b"abcdef".as_slice(), Ordering::Equal),
        (
            "different less",
            b"abcdef".as_slice(),
            b"abcxef".as_slice(),
            Ordering::Less,
        ),
        (
            "different greater",
            b"abcxef".as_slice(),
            b"abcdef".as_slice(),
            Ordering::Greater,
        ),
        ("shorter", b"abc".as_slice(), b"abcd".as_slice(), Ordering::Less),
        ("longer", b"abcd".as_slice(), b"abc".as_slice(), Ordering::Greater),
    ];

    for (name, left_bytes, right_bytes, expected) in cases {
        let mut left = ShortReadReader::new(left_bytes, 1);
        let mut right = ShortReadReader::new(right_bytes, 2);
        assert_eq!(
            expected,
            Streams::compare_content(&mut left, &mut right)
                .unwrap_or_else(|error| panic!("{name}: streams should compare: {error}")),
            "{name}: compare_content ordering"
        );
        assert!(left.interrupted, "{name}: left reader should have been interrupted");
        assert!(right.interrupted, "{name}: right reader should have been interrupted");

        let mut left = ShortReadReader::new(left_bytes, 1);
        let mut right = ShortReadReader::new(right_bytes, 2);
        assert_eq!(
            expected == Ordering::Equal,
            Streams::content_eq(&mut left, &mut right)
                .unwrap_or_else(|error| panic!("{name}: streams should compare: {error}")),
            "{name}: content_eq result"
        );
        assert!(left.interrupted, "{name}: left reader should have been interrupted");
        assert!(right.interrupted, "{name}: right reader should have been interrupted");
    }
}

#[test]
fn test_compare_content_with_buffer_size_returns_allocation_error() {
    let mut left = Cursor::new(b"a".to_vec());
    let mut right = Cursor::new(b"a".to_vec());

    let error = Streams::compare_content_with_buffer_size(&mut left, &mut right, usize::MAX)
        .expect_err("absurd compare buffers should fail allocation");

    assert_eq!(ErrorKind::OutOfMemory, error.kind());
}

#[test]
fn test_copy_at_most_with_buffer_size_returns_allocation_error() {
    let mut input = Cursor::new(b"abc".to_vec());
    let mut output = Vec::new();

    let error = Streams::copy_at_most_with_buffer_size(&mut input, &mut output, u64::MAX, usize::MAX)
        .expect_err("absurd copy buffers should fail allocation");

    assert_eq!(ErrorKind::OutOfMemory, error.kind());
}
