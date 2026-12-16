// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::VecDeque;
use std::future::Future;
use std::io::Error;
use std::io::ErrorKind;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;
use std::task::Wake;
use std::task::Waker;

use qubit_atomic::atomic::primitive::AtomicBool;
use qubit_io::AsyncBufferedInput;
use qubit_io::AsyncBufferedOutput;
use qubit_io::AsyncClose;
use qubit_io::AsyncInput;
use qubit_io::AsyncOutput;
use qubit_io::BufferedOutputRecovery;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

enum ReadStep {
    Data(Vec<u16>),
    Error(ErrorKind),
    Pending,
    Eof,
}

struct ScriptedInput {
    steps: VecDeque<ReadStep>,
    marker: usize,
}

struct StringAsyncInput {
    values: VecDeque<String>,
}

impl StringAsyncInput {
    fn new(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            values: values.into_iter().map(Into::into).collect(),
        }
    }
}

impl AsyncInput for StringAsyncInput {
    type Item = String;

    unsafe fn poll_read_unchecked(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        output: &mut [String],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        let read = count.min(self.values.len());
        for destination in &mut output[index..index + read] {
            *destination = self
                .values
                .pop_front()
                .expect("the read count is bounded by queued values");
        }
        Poll::Ready(Ok(read))
    }
}

impl ScriptedInput {
    fn new(steps: impl IntoIterator<Item = ReadStep>) -> Self {
        Self {
            steps: steps.into_iter().collect(),
            marker: 0,
        }
    }
}

impl AsyncInput for ScriptedInput {
    type Item = u16;

    unsafe fn poll_read_unchecked(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        output: &mut [u16],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        if count == 0 {
            return Poll::Ready(Ok(0));
        }
        match self.steps.pop_front().unwrap_or(ReadStep::Eof) {
            ReadStep::Data(values) => {
                let read = count.min(values.len());
                output[index..index + read].copy_from_slice(&values[..read]);
                if read < values.len() {
                    self.steps.push_front(ReadStep::Data(values[read..].to_vec()));
                }
                Poll::Ready(Ok(read))
            }
            ReadStep::Error(kind) => Poll::Ready(Err(TransferError::from_io(
                Error::new(kind, "scripted read failure"),
                TransferProgress::Exact(0),
            ))),
            ReadStep::Pending => Poll::Pending,
            ReadStep::Eof => Poll::Ready(Ok(0)),
        }
    }
}

enum WriteStep {
    Accept(usize),
    Error(ErrorKind),
    Pending,
    Zero,
}

enum FlushStep {
    Ready,
    Error(ErrorKind),
    Pending,
}

struct ScriptedOutput {
    values: Vec<u16>,
    write_steps: VecDeque<WriteStep>,
    flush_steps: VecDeque<FlushStep>,
    marker: usize,
    closed: bool,
    close_error: Option<ErrorKind>,
    close_pending: bool,
}

#[derive(Default)]
struct StringAsyncOutput {
    values: Vec<String>,
}

impl AsyncOutput for StringAsyncOutput {
    type Item = String;

    unsafe fn poll_write_unchecked(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        input: &[String],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        self.values.extend_from_slice(&input[index..index + count]);
        Poll::Ready(Ok(count))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

impl ScriptedOutput {
    fn new(write_steps: impl IntoIterator<Item = WriteStep>, flush_steps: impl IntoIterator<Item = FlushStep>) -> Self {
        Self {
            values: Vec::new(),
            write_steps: write_steps.into_iter().collect(),
            flush_steps: flush_steps.into_iter().collect(),
            marker: 0,
            closed: false,
            close_error: None,
            close_pending: false,
        }
    }

    fn with_close_error(mut self, kind: ErrorKind) -> Self {
        self.close_error = Some(kind);
        self
    }

    fn with_close_pending(mut self) -> Self {
        self.close_pending = true;
        self
    }
}

impl AsyncClose for ScriptedOutput {
    fn poll_close(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        if self.close_pending {
            self.close_pending = false;
            return Poll::Pending;
        }
        if let Some(kind) = self.close_error.take() {
            return Poll::Ready(Err(TransferError::from_io(
                Error::new(kind, "scripted close failure"),
                TransferProgress::Exact(0),
            )));
        }
        self.closed = true;
        Poll::Ready(Ok(()))
    }
}

impl AsyncOutput for ScriptedOutput {
    type Item = u16;

    unsafe fn poll_write_unchecked(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        input: &[u16],
        index: usize,
        count: usize,
    ) -> Poll<TransferResult<usize>> {
        match self.write_steps.pop_front().unwrap_or(WriteStep::Accept(count)) {
            WriteStep::Accept(maximum) => {
                let written = count.min(maximum);
                self.values.extend_from_slice(&input[index..index + written]);
                Poll::Ready(Ok(written))
            }
            WriteStep::Error(kind) => Poll::Ready(Err(TransferError::from_io(
                Error::new(kind, "scripted write failure"),
                TransferProgress::Exact(0),
            ))),
            WriteStep::Pending => Poll::Pending,
            WriteStep::Zero => Poll::Ready(Ok(0)),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<TransferResult<()>> {
        match self.flush_steps.pop_front().unwrap_or(FlushStep::Ready) {
            FlushStep::Ready => Poll::Ready(Ok(())),
            FlushStep::Error(kind) => Poll::Ready(Err(TransferError::from_io(
                Error::new(kind, "scripted flush failure"),
                TransferProgress::Exact(0),
            ))),
            FlushStep::Pending => Poll::Pending,
        }
    }
}

fn complete<F>(future: F) -> F::Output
where
    F: Future,
{
    let mut context = Context::from_waker(Waker::noop());
    let mut future = std::pin::pin!(future);
    for _ in 0..256 {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
    }
    panic!("test future did not complete");
}

struct WakeFlag(AtomicBool);

impl Wake for WakeFlag {
    fn wake(self: Arc<Self>) {
        self.0.store_seq_cst(true);
    }
}

#[test]
fn test_async_buffered_input_preserves_generic_items_across_pending_refills() -> TransferResult<()> {
    let inner = ScriptedInput::new([
        ReadStep::Pending,
        ReadStep::Data(vec![10, 20]),
        ReadStep::Pending,
        ReadStep::Data(vec![30]),
    ]);
    let mut input = AsyncBufferedInput::with_capacity(inner, 4);
    let mut first = [0_u16; 1];
    let mut second = [0_u16; 3];

    assert!(input.is_buffered());
    assert_eq!(1, complete(input.read_async(&mut first))?);
    assert_eq!([10], first);
    assert_eq!(0, input.unread_len());
    assert_eq!(1, complete(input.read_async(&mut second))?);
    assert_eq!(20, second[0]);
    assert_eq!(1, complete(input.read_async(&mut second[1..]))?);
    assert_eq!([20, 30, 0], second);
    Ok(())
}

#[test]
fn test_scripted_input_retains_data_suffix_across_small_reads() {
    let mut input = ScriptedInput::new([ReadStep::Data(vec![1, 2, 3]), ReadStep::Eof]);
    let mut cx = Context::from_waker(Waker::noop());
    let mut first = [0_u16; 1];
    let mut rest = [0_u16; 2];
    assert_eq!(
        1,
        unsafe { Pin::new(&mut input).poll_read_unchecked(&mut cx, &mut first, 0, 1) }
            .expect_ready("first item should be ready")
            .expect("first read should succeed")
    );
    assert_eq!(
        2,
        unsafe { Pin::new(&mut input).poll_read_unchecked(&mut cx, &mut rest, 0, 2) }
            .expect_ready("suffix should be ready")
            .expect("suffix read should succeed")
    );
    assert_eq!([1, 2, 3], [first[0], rest[0], rest[1]]);
    assert_eq!(
        0,
        unsafe { Pin::new(&mut input).poll_read_unchecked(&mut cx, &mut rest, 0, 2) }
            .expect_ready("EOF should be ready")
            .expect("EOF should succeed")
    );
}

#[test]
fn test_async_buffered_input_refills_across_scripted_data_suffixes() -> TransferResult<()> {
    let inner = ScriptedInput::new([ReadStep::Data(vec![1, 2, 3, 4, 5]), ReadStep::Eof]);
    let mut input = AsyncBufferedInput::with_capacity(inner, 2);
    let mut result = Vec::new();
    for _ in 0..3 {
        let mut chunk = [0_u16; 2];
        let read = complete(input.read_async(&mut chunk))?;
        result.extend_from_slice(&chunk[..read]);
        if read == 0 {
            break;
        }
    }
    assert_eq!([1, 2, 3, 4, 5], result.as_slice());
    let mut eof = [0_u16; 1];
    assert_eq!(0, complete(input.read_async(&mut eof))?);
    Ok(())
}

#[test]
fn test_async_buffered_output_retains_items_until_async_flush() -> TransferResult<()> {
    let inner = ScriptedOutput::new([WriteStep::Pending, WriteStep::Accept(2), WriteStep::Accept(1)], []);
    let mut output = AsyncBufferedOutput::with_capacity(inner, 4);

    assert!(output.is_buffered());
    assert_eq!(3, complete(output.write_async(&[1, 2, 3]))?);
    assert!(output.inner().values.is_empty());
    assert_eq!(3, output.pending_len());

    complete(output.flush_async())?;
    assert_eq!(&[1, 2, 3], output.inner().values.as_slice());
    assert_eq!(0, output.pending_len());
    Ok(())
}

#[test]
fn test_async_buffered_io_supports_clone_only_items() -> TransferResult<()> {
    let mut input = AsyncBufferedInput::with_capacity(StringAsyncInput::new(["alpha", "beta", "gamma"]), 2);
    let mut read = vec![String::default(); 3];

    assert_eq!(3, complete(input.read_fully_async(&mut read))?);
    assert_eq!(read, ["alpha", "beta", "gamma"]);

    let mut output = AsyncBufferedOutput::with_capacity(StringAsyncOutput::default(), 2);
    complete(output.write_fully_async(&read))?;
    complete(output.flush_async())?;

    assert_eq!(output.inner().values, ["alpha", "beta", "gamma"]);
    Ok(())
}

#[test]
fn test_async_buffered_input_exposes_owned_parts_and_accessors() -> TransferResult<()> {
    let inner = ScriptedInput::new([ReadStep::Data(vec![1, 2])]);
    let mut input = AsyncBufferedInput::new(inner);
    assert!(input.capacity() > 1);
    assert_eq!(0, input.inner().marker);
    input.inner_mut().marker = 1;

    let mut output = [0_u16; 1];
    assert_eq!(1, complete(input.read_async(&mut output))?);
    assert_eq!([1], output);
    assert!(input.unread().is_empty());

    let (inner, buffer) = input.into_parts();
    assert_eq!(1, inner.marker);
    assert!(buffer.is_empty());

    let input = AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Eof]), 0);
    assert_eq!(1, input.capacity());
    let (inner, buffer) = input.into_parts();
    assert_eq!(0, inner.marker);
    assert!(buffer.is_empty());
    Ok(())
}

#[test]
fn test_async_buffered_input_handles_empty_direct_pending_eof_and_error_reads() {
    let mut cx = Context::from_waker(Waker::noop());
    let mut empty = AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Data(vec![1])]), 2);
    let mut output = [];
    assert_eq!(
        0,
        Pin::new(&mut empty)
            .poll_read(&mut cx, &mut output)
            .expect_ready("empty read should be ready")
            .expect("empty read should succeed")
    );

    let mut direct = AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Data(vec![3, 4, 5])]), 2);
    let mut output = [0_u16; 3];
    assert_eq!(
        3,
        Pin::new(&mut direct)
            .poll_read(&mut cx, &mut output)
            .expect_ready("direct read should be ready")
            .expect("direct read should succeed")
    );
    assert_eq!([3, 4, 5], output);
    assert_eq!(0, direct.unread_len());

    let mut pending =
        AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Pending, ReadStep::Data(vec![6])]), 2);
    let mut output = [0_u16; 1];
    assert!(Pin::new(&mut pending).poll_read(&mut cx, &mut output).is_pending());
    assert_eq!(
        1,
        Pin::new(&mut pending)
            .poll_read(&mut cx, &mut output)
            .expect_ready("second read should be ready")
            .expect("second read should succeed")
    );
    assert_eq!([6], output);

    let mut eof = AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Eof]), 2);
    assert_eq!(
        0,
        Pin::new(&mut eof)
            .poll_read(&mut cx, &mut output)
            .expect_ready("end-of-input read should be ready")
            .expect("end-of-input read should succeed")
    );

    let mut failing =
        AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Error(ErrorKind::PermissionDenied)]), 2);
    let error = Pin::new(&mut failing)
        .poll_read(&mut cx, &mut output)
        .expect_ready("scripted read error should be ready")
        .expect_err("scripted read should fail");
    assert_eq!(ErrorKind::PermissionDenied, error.kind());
}

#[test]
fn test_async_buffered_output_exposes_pending_parts_and_direct_writes() -> TransferResult<()> {
    let inner = ScriptedOutput::new([], []);
    let mut output = AsyncBufferedOutput::new(inner);
    assert!(output.capacity() > 1);
    assert_eq!(0, output.inner().marker);
    output.inner_mut().marker = 1;
    assert_eq!(2, complete(output.write_async(&[1, 2]))?);
    assert_eq!(&[1, 2], output.pending());

    let (inner, buffer) = output.into_parts();
    assert_eq!(1, inner.marker);
    assert!(matches!(buffer, BufferedOutputRecovery::Pending(buffer) if buffer.readable() == [1, 2]));

    let mut direct = AsyncBufferedOutput::with_capacity(ScriptedOutput::new([], []), 2);
    assert_eq!(3, complete(direct.write_async(&[3, 4, 5]))?);
    assert_eq!(&[3, 4, 5], direct.inner().values.as_slice());
    assert_eq!(0, direct.pending_len());

    let mut cx = Context::from_waker(Waker::noop());
    assert_eq!(
        0,
        Pin::new(&mut direct)
            .poll_write(&mut cx, &[])
            .expect_ready("empty write should be ready")
            .expect("empty write should succeed")
    );
    Ok(())
}

#[test]
fn test_async_buffered_output_writes_exact_capacity_directly_when_empty() -> TransferResult<()> {
    let mut output = AsyncBufferedOutput::with_capacity(ScriptedOutput::new([], []), 2);

    assert_eq!(2, complete(output.write_async(&[1, 2]))?);
    assert_eq!(&[1, 2], output.inner().values.as_slice());
    assert_eq!(0, output.pending_len());
    Ok(())
}

#[test]
fn test_async_buffered_output_buffers_write_that_exactly_fills_remaining_capacity() -> TransferResult<()> {
    let mut output = AsyncBufferedOutput::with_capacity(ScriptedOutput::new([], []), 2);

    assert_eq!(1, complete(output.write_async(&[1]))?);
    assert_eq!(1, complete(output.write_async(&[2]))?);
    assert!(output.inner().values.is_empty());
    assert_eq!(&[1, 2], output.pending());
    Ok(())
}

#[test]
fn test_async_buffered_output_handles_pending_and_partial_drains() -> TransferResult<()> {
    let inner = ScriptedOutput::new(
        [
            WriteStep::Pending,
            WriteStep::Accept(1),
            WriteStep::Accept(1),
            WriteStep::Accept(1),
        ],
        [FlushStep::Pending, FlushStep::Ready],
    );
    let mut output = AsyncBufferedOutput::with_capacity(inner, 2);
    assert_eq!(1, complete(output.write_async(&[1]))?);
    assert_eq!(1, complete(output.write_async(&[2]))?);

    let mut cx = Context::from_waker(Waker::noop());
    let input = [3];
    let mut future = output.write_async(&input);
    assert!(Future::poll(Pin::new(&mut future), &mut cx).is_pending());
    assert_eq!(
        1,
        Future::poll(Pin::new(&mut future), &mut cx).expect_ready("draining write should complete")?
    );
    drop(future);
    assert_eq!(&[3], output.pending());

    let mut future = output.flush_async();
    assert!(Future::poll(Pin::new(&mut future), &mut cx).is_pending());
    Future::poll(Pin::new(&mut future), &mut cx).expect_ready("inner flush should complete")?;
    drop(future);
    assert_eq!(&[1, 2, 3], output.inner().values.as_slice());
    assert_eq!(0, output.pending_len());
    Ok(())
}

#[test]
fn test_async_buffered_output_recreates_cancelled_flush() -> TransferResult<()> {
    let inner = ScriptedOutput::new([WriteStep::Accept(1), WriteStep::Pending, WriteStep::Accept(2)], []);
    let mut output = AsyncBufferedOutput::with_capacity(inner, 4);
    assert_eq!(3, complete(output.write_async(&[97, 98, 99]))?);
    let mut cx = Context::from_waker(Waker::noop());
    let mut flush = output.flush_async();
    assert!(Future::poll(Pin::new(&mut flush), &mut cx).is_pending());
    drop(flush);

    assert_eq!(&[97], output.inner().values.as_slice());
    assert_eq!(&[98, 99], output.pending());
    complete(output.flush_async())?;
    assert_eq!(&[97, 98, 99], output.inner().values.as_slice());
    assert!(output.pending().is_empty());
    Ok(())
}

#[test]
fn test_async_buffered_output_recreates_cancelled_write_after_drain() -> TransferResult<()> {
    let inner = ScriptedOutput::new([WriteStep::Accept(1), WriteStep::Pending, WriteStep::Accept(2)], []);
    let mut output = AsyncBufferedOutput::with_capacity(inner, 4);
    assert_eq!(3, complete(output.write_async(&[97, 98, 99]))?);
    let mut cx = Context::from_waker(Waker::noop());
    let mut write = output.write_async(&[100, 101]);
    assert!(Future::poll(Pin::new(&mut write), &mut cx).is_pending());
    drop(write);

    assert_eq!(&[97], output.inner().values.as_slice());
    assert_eq!(&[98, 99], output.pending());
    assert_eq!(2, complete(output.write_async(&[100, 101]))?);
    complete(output.flush_async())?;
    assert_eq!(&[97, 98, 99, 100, 101], output.inner().values.as_slice());
    assert!(output.pending().is_empty());
    Ok(())
}

#[test]
fn test_async_buffered_output_recovers_parts_after_cancelled_flush() -> TransferResult<()> {
    let inner = ScriptedOutput::new([WriteStep::Accept(1), WriteStep::Pending], []);
    let mut output = AsyncBufferedOutput::with_capacity(inner, 4);
    assert_eq!(3, complete(output.write_async(&[97, 98, 99]))?);
    let mut cx = Context::from_waker(Waker::noop());
    let mut flush = output.flush_async();
    assert!(Future::poll(Pin::new(&mut flush), &mut cx).is_pending());
    drop(flush);

    let (inner, pending) = output.into_parts();
    assert_eq!(&[97], inner.values.as_slice());
    assert!(matches!(pending, BufferedOutputRecovery::Pending(buffer) if buffer.readable() == [98, 99]));
    Ok(())
}

#[test]
fn test_async_buffered_output_recreates_cancelled_close() -> TransferResult<()> {
    let inner =
        ScriptedOutput::new([WriteStep::Accept(1), WriteStep::Pending, WriteStep::Accept(2)], []).with_close_pending();
    let mut output = AsyncBufferedOutput::with_capacity(inner, 4);
    assert_eq!(3, complete(output.write_async(&[97, 98, 99]))?);
    let mut cx = Context::from_waker(Waker::noop());

    let mut close = output.close_async();
    assert!(Future::poll(Pin::new(&mut close), &mut cx).is_pending());
    drop(close);
    assert_eq!(&[97], output.inner().values.as_slice());
    assert_eq!(&[98, 99], output.pending());
    assert!(!output.inner().closed);

    let mut close = output.close_async();
    assert!(Future::poll(Pin::new(&mut close), &mut cx).is_pending());
    drop(close);
    assert_eq!(&[97, 98, 99], output.inner().values.as_slice());
    assert!(!output.inner().closed);
    complete(output.close_async())?;
    assert!(output.inner().closed);
    assert!(output.pending().is_empty());
    Ok(())
}

#[test]
fn test_async_buffered_output_reports_drain_and_flush_failures() -> TransferResult<()> {
    let mut zero = AsyncBufferedOutput::with_capacity(ScriptedOutput::new([WriteStep::Zero], []), 2);
    assert_eq!(1, complete(zero.write_async(&[1]))?);
    let error = complete(zero.write_async(&[2, 3])).expect_err("zero-length drain should fail");
    assert_eq!(ErrorKind::WriteZero, error.kind());
    assert_eq!(&[1], zero.pending());

    let mut failing_write =
        AsyncBufferedOutput::with_capacity(ScriptedOutput::new([WriteStep::Error(ErrorKind::BrokenPipe)], []), 2);
    assert_eq!(1, complete(failing_write.write_async(&[1]))?);
    let error = complete(failing_write.write_async(&[2, 3])).expect_err("drain error should be preserved");
    assert_eq!(ErrorKind::BrokenPipe, error.kind());

    let mut failing_drain_flush = AsyncBufferedOutput::with_capacity(
        ScriptedOutput::new([WriteStep::Error(ErrorKind::ConnectionReset)], []),
        2,
    );
    assert_eq!(1, complete(failing_drain_flush.write_async(&[1]))?);
    let error = complete(failing_drain_flush.flush_async()).expect_err("flush should preserve its drain error");
    assert_eq!(ErrorKind::ConnectionReset, error.kind());

    let mut failing_inner_flush =
        AsyncBufferedOutput::with_capacity(ScriptedOutput::new([], [FlushStep::Error(ErrorKind::Other)]), 1);
    let error = complete(failing_inner_flush.flush_async()).expect_err("inner flush error should be preserved");
    assert_eq!(ErrorKind::Other, error.kind());
    Ok(())
}

#[test]
fn test_async_buffered_output_rejects_forbidden_flush_and_close_error_kinds() {
    for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let mut flushing = AsyncBufferedOutput::new(ScriptedOutput::new([], [FlushStep::Error(kind)]));
        let mut closing = AsyncBufferedOutput::new(ScriptedOutput::new([], []).with_close_error(kind));
        let mut cx = Context::from_waker(Waker::noop());

        let flush_error = Pin::new(&mut flushing)
            .poll_flush(&mut cx)
            .expect_ready("buffered flush error should be ready")
            .expect_err("buffered flush should reject a forbidden error");
        let close_error = AsyncClose::poll_close(Pin::new(&mut closing), &mut cx)
            .expect_ready("buffered close error should be ready")
            .expect_err("buffered close should reject a forbidden error");

        assert_eq!(ErrorKind::InvalidData, flush_error.kind());
        assert_eq!(ErrorKind::InvalidData, close_error.kind());
    }
}

#[test]
fn test_async_buffered_output_drains_before_closing_inner() -> TransferResult<()> {
    let inner = ScriptedOutput::new([WriteStep::Accept(2)], []);
    let mut output = AsyncBufferedOutput::with_capacity(inner, 3);
    assert_eq!(2, complete(output.write_async(&[1, 2]))?);
    let mut cx = Context::from_waker(Waker::noop());

    AsyncClose::poll_close(Pin::new(&mut output), &mut cx).expect_ready("close should complete")?;

    assert_eq!(&[1, 2], output.inner().values.as_slice());
    assert!(output.inner().closed);
    assert_eq!(0, output.pending_len());
    Ok(())
}

#[test]
fn test_async_buffered_output_close_preserves_pending_data_while_drain_is_pending() -> TransferResult<()> {
    let inner = ScriptedOutput::new([WriteStep::Pending, WriteStep::Accept(2)], []);
    let mut output = AsyncBufferedOutput::with_capacity(inner, 3);
    assert_eq!(2, complete(output.write_async(&[1, 2]))?);
    let mut cx = Context::from_waker(Waker::noop());

    assert!(AsyncClose::poll_close(Pin::new(&mut output), &mut cx).is_pending());
    assert_eq!(&[1, 2], output.pending());
    assert!(!output.inner().closed);

    AsyncClose::poll_close(Pin::new(&mut output), &mut cx).expect_ready("close should finish after draining")?;
    assert_eq!(&[1, 2], output.inner().values.as_slice());
    assert!(output.inner().closed);
    assert_eq!(0, output.pending_len());
    Ok(())
}

#[test]
fn test_async_buffered_output_close_preserves_drain_error() -> TransferResult<()> {
    let inner = ScriptedOutput::new([WriteStep::Error(ErrorKind::BrokenPipe)], []);
    let mut output = AsyncBufferedOutput::with_capacity(inner, 3);
    assert_eq!(2, complete(output.write_async(&[1, 2]))?);
    let mut cx = Context::from_waker(Waker::noop());

    let error = AsyncClose::poll_close(Pin::new(&mut output), &mut cx)
        .expect_ready("close drain error should be ready")
        .expect_err("close should preserve its drain error");
    assert_eq!(ErrorKind::BrokenPipe, error.kind());
    assert_eq!(&[1, 2], output.pending());
    assert!(output.inner().values.is_empty());
    assert!(!output.inner().closed);
    Ok(())
}

#[test]
fn test_async_buffered_input_exposes_window_refill_and_consume_operations() -> TransferResult<()> {
    let inner = ScriptedInput::new([ReadStep::Data(vec![1, 2]), ReadStep::Data(vec![3, 4])]);
    let mut input = AsyncBufferedInput::with_capacity(inner, 4);
    let mut cx = Context::from_waker(Waker::noop());

    assert!(
        Pin::new(&mut input)
            .poll_fill_until(&mut cx, 2)
            .expect_ready("first refill should be ready")?
    );
    assert_eq!(&[1, 2], input.unread());

    let mut copied = [0_u16; 1];
    unsafe {
        input.copy_unread_to(&mut copied, 0, 1);
        input.consume(1);
    }
    assert_eq!([1], copied);
    assert_eq!(&[2], input.unread());

    assert!(
        Pin::new(&mut input)
            .poll_fill_until(&mut cx, 3)
            .expect_ready("compacting refill should be ready")?
    );
    assert_eq!(&[2, 3, 4], input.unread());

    input.try_reserve_capacity(6).expect("buffer capacity should grow");
    assert!(input.capacity() >= 6);
    Ok(())
}

#[test]
fn test_async_buffered_input_yields_after_bounded_ready_refills() -> TransferResult<()> {
    let inner = ScriptedInput::new((0_u16..65).map(|item| ReadStep::Data(vec![item])));
    let mut input = AsyncBufferedInput::with_capacity(inner, 65);
    let flag = Arc::new(WakeFlag(AtomicBool::new(false)));
    let waker = Waker::from(Arc::clone(&flag));
    let mut cx = Context::from_waker(&waker);

    assert!(!flag.0.load_seq_cst());
    assert!(Pin::new(&mut input).poll_fill_until(&mut cx, 65).is_pending());
    assert_eq!(64, input.unread_len());
    assert!(flag.0.seq_cst().swap(false), "budget exhaustion should schedule a wake");

    assert!(
        Pin::new(&mut input)
            .poll_fill_until(&mut cx, 65)
            .expect_ready("second refill should complete")?
    );
    assert_eq!(65, input.unread_len());
    assert_eq!(Some(&0), input.unread().first());
    assert_eq!(Some(&64), input.unread().last());
    Ok(())
}

#[test]
fn test_async_buffered_input_ensure_available_discards_incomplete_eof_window() {
    let mut input = AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Data(vec![1]), ReadStep::Eof]), 2);
    let mut cx = Context::from_waker(Waker::noop());

    let error = Pin::new(&mut input)
        .poll_ensure_available(&mut cx, 2)
        .expect_ready("EOF should complete the availability check")
        .expect_err("incomplete EOF window should fail");

    assert_eq!(ErrorKind::UnexpectedEof, error.kind());
    assert!(input.unread().is_empty());
}

#[test]
fn test_async_buffered_input_covers_refill_error_and_pending_paths() {
    let mut cx = Context::from_waker(Waker::noop());

    let mut full = AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Data(vec![1, 2])]), 2);
    assert!(
        Pin::new(&mut full)
            .poll_fill_more(&mut cx)
            .expect_ready("initial refill should be ready")
            .expect("initial refill should succeed")
    );
    let error = Pin::new(&mut full)
        .poll_fill_more(&mut cx)
        .expect_ready("full refill should be ready")
        .expect_err("full unread buffer should reject refilling");
    assert_eq!(ErrorKind::InvalidInput, error.kind());

    let mut failing =
        AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Error(ErrorKind::BrokenPipe)]), 2);
    let error = Pin::new(&mut failing)
        .poll_fill_more(&mut cx)
        .expect_ready("read error should be ready")
        .expect_err("read error should be propagated");
    assert_eq!(ErrorKind::BrokenPipe, error.kind());

    let mut pending = AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Pending]), 2);
    assert!(Pin::new(&mut pending).poll_fill_more(&mut cx).is_pending());

    let mut invalid_count = AsyncBufferedInput::with_capacity(ScriptedInput::new([]), 2);
    let error = Pin::new(&mut invalid_count)
        .poll_fill_until(&mut cx, 3)
        .expect_ready("oversized refill should be ready")
        .expect_err("oversized refill should fail");
    assert_eq!(ErrorKind::InvalidInput, error.kind());

    let mut failed_until =
        AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Error(ErrorKind::ConnectionReset)]), 2);
    let error = Pin::new(&mut failed_until)
        .poll_fill_until(&mut cx, 1)
        .expect_ready("refill error should be ready")
        .expect_err("refill error should be propagated");
    assert_eq!(ErrorKind::ConnectionReset, error.kind());

    let mut pending_until = AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Pending]), 2);
    assert!(Pin::new(&mut pending_until).poll_fill_until(&mut cx, 1).is_pending());

    let mut ready_ensure = AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Data(vec![9])]), 2);
    Pin::new(&mut ready_ensure)
        .poll_ensure_available(&mut cx, 1)
        .expect_ready("available item should satisfy ensure")
        .expect("ensure should succeed");

    let mut failed_ensure =
        AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Error(ErrorKind::Other)]), 2);
    let error = Pin::new(&mut failed_ensure)
        .poll_ensure_available(&mut cx, 1)
        .expect_ready("refill error should be ready")
        .expect_err("ensure should propagate refill error");
    assert_eq!(ErrorKind::Other, error.kind());

    let mut pending_ensure = AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Pending]), 2);
    assert!(
        Pin::new(&mut pending_ensure)
            .poll_ensure_available(&mut cx, 1)
            .is_pending()
    );

    let mut zero_read = AsyncBufferedInput::with_capacity(ScriptedInput::new([ReadStep::Data(vec![1])]), 2);
    let mut output = [];
    assert_eq!(
        0,
        unsafe { Pin::new(&mut zero_read).poll_read_unchecked(&mut cx, &mut output, 0, 0,) }
            .expect_ready("zero-length unchecked read should be ready")
            .expect("zero-length unchecked read should succeed")
    );
}

#[test]
fn test_async_buffered_output_exposes_spare_window_and_async_capacity_check() -> TransferResult<()> {
    let mut output = AsyncBufferedOutput::with_capacity(ScriptedOutput::new([], []), 3);
    let (spare, index, available) = output.spare_raw_parts_mut();
    assert_eq!(0, index);
    assert_eq!(3, available);
    spare[..2].copy_from_slice(&[7, 8]);
    unsafe {
        output.advance(2);
    }
    assert_eq!(&[7, 8], output.pending());

    let mut cx = Context::from_waker(Waker::noop());
    Pin::new(&mut output)
        .poll_ensure_spare_capacity(&mut cx, 2)
        .expect_ready("draining capacity check should be ready")?;
    assert_eq!(&[7, 8], output.inner().values.as_slice());
    assert_eq!(3, output.spare_capacity());

    output.try_reserve_capacity(6).expect("buffer capacity should grow");
    assert!(output.capacity() >= 6);
    Ok(())
}

#[test]
fn test_async_buffered_output_spare_raw_parts_nonzero_start() -> TransferResult<()> {
    let mut output = AsyncBufferedOutput::with_capacity(ScriptedOutput::new([], []), 8);
    let (storage, index, count) = output.spare_raw_parts_mut();
    assert_eq!((0, 8), (index, count));
    storage[..2].copy_from_slice(&[7, 8]);
    // SAFETY: Two initialized elements fit in the reported spare range.
    unsafe {
        output.advance(2);
    }

    let (storage, index, count) = output.spare_raw_parts_mut();
    assert_eq!((2, 6), (index, count));
    assert_eq!(6, storage[index..index + count].len());
    storage[index..index + count].copy_from_slice(&[9, 10, 11, 12, 13, 14]);
    // SAFETY: All six initialized elements fit in the reported spare range.
    unsafe {
        output.advance(count);
    }

    assert_eq!(&[7, 8, 9, 10, 11, 12, 13, 14], output.pending());
    let (storage, index, count) = output.spare_raw_parts_mut();
    assert_eq!(0, storage[index..].len());
    assert_eq!(0, count);

    let mut cx = Context::from_waker(Waker::noop());
    Pin::new(&mut output)
        .poll_ensure_spare_capacity(&mut cx, 1)
        .expect_ready("draining should make spare capacity available")?;
    assert_eq!(&[7, 8, 9, 10, 11, 12, 13, 14], output.inner().values.as_slice());
    Ok(())
}

#[test]
fn test_async_buffered_output_yields_after_bounded_ready_drains() -> TransferResult<()> {
    let inner = ScriptedOutput::new(std::iter::repeat_with(|| WriteStep::Accept(1)).take(65), []);
    let mut output = AsyncBufferedOutput::with_capacity(inner, 65);
    let flag = Arc::new(WakeFlag(AtomicBool::new(false)));
    let waker = Waker::from(Arc::clone(&flag));
    let mut cx = Context::from_waker(&waker);
    let first: Vec<_> = (0_u16..64).collect();

    assert_eq!(64, complete(output.write_async(&first))?);
    assert_eq!(1, complete(output.write_async(&[64]))?);
    assert_eq!(65, output.pending_len());

    assert!(!flag.0.load_seq_cst());
    assert!(Pin::new(&mut output).poll_flush(&mut cx).is_pending());
    assert_eq!(1, output.pending_len());
    assert_eq!(64, output.inner().values.len());
    assert!(flag.0.seq_cst().swap(false), "budget exhaustion should schedule a wake");

    Pin::new(&mut output)
        .poll_flush(&mut cx)
        .expect_ready("second flush should complete")?;
    assert_eq!(0, output.pending_len());
    assert_eq!((0_u16..65).collect::<Vec<_>>(), output.inner().values);
    Ok(())
}

#[test]
fn test_async_buffered_input_async_fill_helpers_delegate_to_poll_operations() -> TransferResult<()> {
    let inner = ScriptedInput::new([ReadStep::Data(vec![10]), ReadStep::Data(vec![20])]);
    let mut input = AsyncBufferedInput::with_capacity(inner, 2);

    assert!(complete(input.fill_more_async())?);
    assert_eq!(&[10], input.unread());
    assert!(complete(input.fill_until_async(2))?);
    assert_eq!(&[10, 20], input.unread());
    complete(input.ensure_available_async(2))?;

    Ok(())
}

#[test]
fn test_async_buffered_output_async_capacity_helper_drains_pending_items() -> TransferResult<()> {
    let mut output = AsyncBufferedOutput::with_capacity(ScriptedOutput::new([], []), 3);
    let (spare, index, available) = output.spare_raw_parts_mut();
    assert_eq!(0, index);
    assert_eq!(3, available);
    spare[..2].copy_from_slice(&[7, 8]);
    unsafe {
        output.advance(2);
    }

    complete(output.ensure_spare_capacity_async(2))?;
    assert_eq!(&[7, 8], output.inner().values.as_slice());
    assert_eq!(3, output.spare_capacity());

    Ok(())
}

trait PollResultExt<T> {
    fn expect_ready(self, message: &str) -> T;
}

impl<T> PollResultExt<T> for Poll<T> {
    fn expect_ready(self, message: &str) -> T {
        match self {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("{message}"),
        }
    }
}
