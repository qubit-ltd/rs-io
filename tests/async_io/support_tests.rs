// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::VecDeque;
use std::io::Error;
use std::io::ErrorKind;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;
use std::task::Wake;

use qubit_atomic::atomic::primitive::AtomicUsize;
use qubit_io::AsyncClose;
use qubit_io::AsyncInput;
use qubit_io::AsyncOutput;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult as Result;

pub(super) fn transfer_error(cause: Error) -> TransferError {
    TransferError::from_io(cause, TransferProgress::Exact(0))
}

#[derive(Default)]
pub(super) struct BudgetWakeCounter(pub(super) AtomicUsize);

impl Wake for BudgetWakeCounter {
    fn wake(self: Arc<Self>) {
        self.0.seq_cst().fetch_add(1);
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.seq_cst().fetch_add(1);
    }
}

/// Input that emits an optional valid prefix, then reports one item too many.
pub(super) struct SafeOverreportedInput {
    prefix: usize,
    prefix_emitted: bool,
}

impl SafeOverreportedInput {
    pub(super) const fn new(prefix: usize) -> Self {
        Self {
            prefix,
            prefix_emitted: false,
        }
    }
}

impl AsyncInput for SafeOverreportedInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> Poll<Result<usize>> {
        unreachable!("test must exercise the safe override")
    }

    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, output: &mut [u8]) -> Poll<Result<usize>> {
        let this = self.get_mut();
        if !this.prefix_emitted && this.prefix > 0 {
            let n = this.prefix.min(output.len());
            output[..n].fill(0xA5);
            this.prefix_emitted = true;
            return Poll::Ready(Ok(n));
        }
        Poll::Ready(Ok(output.len() + 1))
    }
}

/// Output that accepts an optional valid prefix, then reports one too many.
pub(super) struct SafeOverreportedOutput {
    prefix: usize,
    prefix_emitted: bool,
    pub(super) accepted: Vec<u8>,
}

/// Input whose safe polling override returns a forbidden asynchronous error.
pub(super) struct SafeErrorInput(pub(super) Error);

impl AsyncInput for SafeErrorInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> Poll<Result<usize>> {
        unreachable!("test must exercise the safe override")
    }

    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, _output: &mut [u8]) -> Poll<Result<usize>> {
        Poll::Ready(Err(transfer_error(std::mem::replace(
            &mut self.get_mut().0,
            Error::other("polled twice"),
        ))))
    }
}

/// Output whose safe polling override returns a forbidden asynchronous error.
pub(super) struct SafeErrorOutput(pub(super) Error);

impl AsyncOutput for SafeErrorOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<Result<usize>> {
        unreachable!("test must exercise the safe override")
    }

    fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, _input: &[u8]) -> Poll<Result<usize>> {
        Poll::Ready(Err(transfer_error(std::mem::replace(
            &mut self.get_mut().0,
            Error::other("polled twice"),
        ))))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl SafeOverreportedOutput {
    pub(super) fn new(prefix: usize) -> Self {
        Self {
            prefix,
            prefix_emitted: false,
            accepted: Vec::new(),
        }
    }
}

impl AsyncOutput for SafeOverreportedOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<Result<usize>> {
        unreachable!("test must exercise the safe override")
    }

    fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, input: &[u8]) -> Poll<Result<usize>> {
        let this = self.get_mut();
        if !this.prefix_emitted && this.prefix > 0 {
            let n = this.prefix.min(input.len());
            this.accepted.extend_from_slice(&input[..n]);
            this.prefix_emitted = true;
            return Poll::Ready(Ok(n));
        }
        Poll::Ready(Ok(input.len() + 1))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<()>> {
        Poll::Ready(Ok(()))
    }
}

pub(super) struct TestInput;

impl AsyncInput for TestInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> Poll<qubit_io::TransferResult<usize>> {
        Poll::Ready(Ok(0))
    }
}

pub(super) struct TestOutput;

impl AsyncOutput for TestOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        count: usize,
    ) -> Poll<qubit_io::TransferResult<usize>> {
        Poll::Ready(Ok(count))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<qubit_io::TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncClose for TestOutput {
    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<qubit_io::TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

pub(super) enum DrainPoll {
    Pending(usize),
    Ready(usize),
    Error(usize, Error),
}

pub(super) struct DrainTrackingOutput {
    steps: VecDeque<DrainPoll>,
    flush_error: Option<Error>,
    close_error: Option<Error>,
}

impl DrainTrackingOutput {
    pub(super) fn new(
        steps: impl IntoIterator<Item = DrainPoll>,
        flush_error: Option<Error>,
        close_error: Option<Error>,
    ) -> Self {
        Self {
            steps: VecDeque::from_iter(steps),
            flush_error,
            close_error,
        }
    }
}

impl AsyncOutput for DrainTrackingOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<Result<usize>> {
        unreachable!("drain tracking output is used only by flush and close futures")
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<()>> {
        match self.get_mut().flush_error.take() {
            Some(error) => Poll::Ready(Err(transfer_error(error))),
            None => Poll::Ready(Ok(())),
        }
    }

    fn poll_drain_buffer(self: Pin<&mut Self>, _cx: &mut Context<'_>, delivered: &mut usize) -> Poll<Result<()>> {
        match self.get_mut().steps.pop_front().expect("scripted drain step") {
            DrainPoll::Pending(count) => {
                *delivered += count;
                Poll::Pending
            }
            DrainPoll::Ready(count) => {
                *delivered += count;
                Poll::Ready(Ok(()))
            }
            DrainPoll::Error(count, error) => {
                *delivered += count;
                Poll::Ready(Err(transfer_error(error)))
            }
        }
    }
}

impl AsyncClose for DrainTrackingOutput {
    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<()>> {
        match self.get_mut().close_error.take() {
            Some(error) => Poll::Ready(Err(transfer_error(error))),
            None => Poll::Ready(Ok(())),
        }
    }
}

#[derive(Debug)]
pub(super) enum PollResult {
    Pending,
    Read(usize),
    Write(usize),
    Error(Error),
}

pub(super) fn assert_normalized_error(
    error: &TransferError,
    original_kind: ErrorKind,
    marker: &str,
    expected_progress: TransferProgress,
) {
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(expected_progress, error.progress());
    let normalized = error
        .raw_io_error()
        .expect("normalized error should retain its I/O cause");
    assert_eq!(ErrorKind::InvalidData, normalized.kind());
    assert!(
        normalized
            .get_ref()
            .is_some_and(|source| source.to_string().contains(marker))
    );
    assert!(error.to_string().contains(&format!("{original_kind:?}")) || error.to_string().contains(marker));
}

#[derive(Debug)]
pub(super) struct ScriptedInput {
    steps: VecDeque<PollResult>,
}

/// Scripted input overriding the safe polling method.
pub(super) struct SafeScriptedInput {
    steps: VecDeque<PollResult>,
}

impl SafeScriptedInput {
    pub(super) fn new(steps: impl IntoIterator<Item = PollResult>) -> Self {
        Self {
            steps: VecDeque::from_iter(steps),
        }
    }
}

impl AsyncInput for SafeScriptedInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> Poll<Result<usize>> {
        unreachable!("test must exercise the safe override")
    }

    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, output: &mut [u8]) -> Poll<Result<usize>> {
        match self.get_mut().steps.pop_front().unwrap_or(PollResult::Read(0)) {
            PollResult::Pending => Poll::Pending,
            PollResult::Read(count) => {
                let count = count.min(output.len());
                output[..count].fill(0xA5);
                Poll::Ready(Ok(count))
            }
            PollResult::Error(error) => Poll::Ready(Err(transfer_error(error))),
            PollResult::Write(_) => Poll::Ready(Err(transfer_error(Error::new(
                ErrorKind::InvalidInput,
                "read/write script mismatch",
            )))),
        }
    }
}

impl ScriptedInput {
    pub(super) fn new(steps: impl IntoIterator<Item = PollResult>) -> Self {
        Self {
            steps: VecDeque::from_iter(steps),
        }
    }
}

impl AsyncInput for ScriptedInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        output: &mut [u8],
        _index: usize,
        count: usize,
    ) -> Poll<Result<usize>> {
        let this = self.get_mut();
        let step = this.steps.pop_front().unwrap_or(PollResult::Read(0));

        match step {
            PollResult::Pending => Poll::Pending,
            PollResult::Error(error) => Poll::Ready(Err(transfer_error(error))),
            PollResult::Read(read) => {
                let read = read.min(count).min(output.len());
                for value in output.iter_mut().take(read) {
                    *value = 0xA5;
                }
                Poll::Ready(Ok(read))
            }
            PollResult::Write(_) => Poll::Ready(Err(transfer_error(Error::new(
                ErrorKind::InvalidInput,
                "invalid script: read requested, write provided",
            )))),
        }
    }
}

#[derive(Debug)]
pub(super) struct ScriptedOutput {
    steps: VecDeque<PollResult>,
    pub(super) accepted: Vec<u8>,
}

/// Scripted output overriding the safe polling method.
pub(super) struct SafeScriptedOutput {
    steps: VecDeque<PollResult>,
    pub(super) accepted: Vec<u8>,
}

impl SafeScriptedOutput {
    pub(super) fn new(steps: impl IntoIterator<Item = PollResult>) -> Self {
        Self {
            steps: VecDeque::from_iter(steps),
            accepted: Vec::new(),
        }
    }
}

impl AsyncOutput for SafeScriptedOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        _count: usize,
    ) -> Poll<Result<usize>> {
        unreachable!("test must exercise the safe override")
    }

    fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, input: &[u8]) -> Poll<Result<usize>> {
        let this = self.get_mut();
        match this.steps.pop_front().unwrap_or(PollResult::Write(input.len())) {
            PollResult::Pending => Poll::Pending,
            PollResult::Write(count) => {
                let count = count.min(input.len());
                this.accepted.extend_from_slice(&input[..count]);
                Poll::Ready(Ok(count))
            }
            PollResult::Error(error) => Poll::Ready(Err(transfer_error(error))),
            PollResult::Read(_) => Poll::Ready(Err(transfer_error(Error::new(
                ErrorKind::InvalidInput,
                "write/read script mismatch",
            )))),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl ScriptedOutput {
    pub(super) fn new(steps: impl IntoIterator<Item = PollResult>) -> Self {
        Self {
            steps: VecDeque::from_iter(steps),
            accepted: Vec::new(),
        }
    }
}

impl AsyncOutput for ScriptedOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        input: &[u8],
        index: usize,
        _count: usize,
    ) -> Poll<Result<usize>> {
        let this = self.get_mut();
        let step = this.steps.pop_front().unwrap_or(PollResult::Write(0));

        match step {
            PollResult::Pending => Poll::Pending,
            PollResult::Error(error) => Poll::Ready(Err(transfer_error(error))),
            PollResult::Write(written) => {
                let start = index.min(input.len());
                let end = start + written.min(input.len() - start);
                this.accepted.extend_from_slice(&input[start..end]);
                Poll::Ready(Ok(written))
            }
            PollResult::Read(_) => Poll::Ready(Err(transfer_error(Error::new(
                ErrorKind::InvalidInput,
                "invalid script: write requested, read provided",
            )))),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncClose for ScriptedOutput {
    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<()>> {
        Poll::Ready(Ok(()))
    }
}

pub(super) struct ForbiddenErrorOutput {
    kind: ErrorKind,
}

impl ForbiddenErrorOutput {
    pub(super) const fn new(kind: ErrorKind) -> Self {
        Self { kind }
    }
}

impl AsyncOutput for ForbiddenErrorOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _input: &[u8],
        _index: usize,
        count: usize,
    ) -> Poll<qubit_io::TransferResult<usize>> {
        Poll::Ready(Ok(count))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<qubit_io::TransferResult<()>> {
        Poll::Ready(Err(transfer_error(Error::new(self.kind, "forbidden flush error"))))
    }
}

impl AsyncClose for ForbiddenErrorOutput {
    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<qubit_io::TransferResult<()>> {
        Poll::Ready(Err(transfer_error(Error::new(self.kind, "forbidden close error"))))
    }
}

/// Emits distinct bytes one at a time and optionally yields once after a
/// prefix.
pub(super) struct CancellationInput {
    pub(super) bytes: Vec<u8>,
    pub(super) position: usize,
    pub(super) pending_after: Option<usize>,
}

impl AsyncInput for CancellationInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut [u8],
        index: usize,
        count: usize,
    ) -> Poll<Result<usize>> {
        let this = self.get_mut();
        if count == 0 {
            return Poll::Ready(Ok(0));
        }
        if this.pending_after == Some(this.position) {
            this.pending_after = None;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        if this.position == this.bytes.len() {
            return Poll::Ready(Ok(0));
        }
        output[index] = this.bytes[this.position];
        this.position += 1;
        Poll::Ready(Ok(1))
    }
}

/// Records actual accepted bytes, optionally yielding once after a prefix.
pub(super) struct CancellationOutput {
    pub(super) bytes: Vec<u8>,
    pub(super) pending_after: Option<usize>,
}

impl AsyncOutput for CancellationOutput {
    type Item = u8;

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        input: &[u8],
        index: usize,
        count: usize,
    ) -> Poll<Result<usize>> {
        let this = self.get_mut();
        if count == 0 {
            return Poll::Ready(Ok(0));
        }
        if this.pending_after == Some(this.bytes.len()) {
            this.pending_after = None;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        this.bytes.push(input[index]);
        Poll::Ready(Ok(1))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<()>> {
        Poll::Ready(Ok(()))
    }
}
