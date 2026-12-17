// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io;
use std::io::Cursor;
use std::io::Error;
use std::io::ErrorKind;
use std::io::SeekFrom;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;

use qubit_io::AsyncInput;
use qubit_io::AsyncOutput;
use qubit_io::Input;
use qubit_io::Output;
use qubit_io::SeekError;
use qubit_io::Seekable;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

/// Returns a malformed single-poll read error with uncertain progress.
pub(crate) struct NonzeroProgressErrorInput {
    pub(crate) calls: usize,
}

impl AsyncInput for NonzeroProgressErrorInput {
    type Item = u8;

    fn poll_read(mut self: Pin<&mut Self>, _: &mut Context<'_>, _: &mut [u8]) -> Poll<TransferResult<usize>> {
        self.calls += 1;
        Poll::Ready(Err(TransferError::from_io(
            Error::new(ErrorKind::BrokenPipe, "malformed single-poll read error"),
            TransferProgress::AtLeast(3),
        )))
    }

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut [u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("safe read override must be called")
    }
}

/// Returns a malformed single-poll write error with uncertain progress.
pub(crate) struct NonzeroProgressErrorOutput {
    pub(crate) calls: usize,
}

impl AsyncOutput for NonzeroProgressErrorOutput {
    type Item = u8;

    fn poll_write(mut self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<TransferResult<usize>> {
        self.calls += 1;
        Poll::Ready(Err(TransferError::from_io(
            Error::new(ErrorKind::BrokenPipe, "malformed single-poll write error"),
            TransferProgress::AtLeast(3),
        )))
    }

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &[u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("safe write override must be called")
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Branch that fails a nonempty write with a generated error.
pub(super) struct ErrorBranch {
    pub(super) make_error: fn() -> io::Error,
    pub(super) write_calls: usize,
    pub(super) seek_calls: usize,
    pub(super) position: u64,
}

impl ErrorBranch {
    pub(super) fn os_error() -> Self {
        Self {
            make_error: || io::Error::from_raw_os_error(2),
            write_calls: 0,
            seek_calls: 0,
            position: 0,
        }
    }
}

impl Output for ErrorBranch {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, _: &[u8], _: usize, count: usize) -> TransferResult<usize> {
        if count == 0 {
            return Ok(0);
        }
        self.write_calls += 1;
        Err(TransferError::from_io((self.make_error)(), TransferProgress::Exact(0)))
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

impl Seekable for ErrorBranch {
    type Unit = u8;

    fn seek_to(&mut self, position: SeekFrom) -> Result<u64, SeekError> {
        self.seek_calls += 1;
        match position {
            SeekFrom::Start(position) => {
                self.position = position;
                Ok(position)
            }
            _ => Err(SeekError::primary(
                Error::new(ErrorKind::InvalidInput, "unsupported test seek"),
                Some(self.position),
                None,
            )),
        }
    }
}

/// Stores bytes at real cursor offsets and can reject the next seek.
pub(super) struct SeekFailOnceOutput {
    pub(super) inner: Cursor<Vec<u8>>,
    pub(super) fail_next_seek: bool,
}

impl Output for SeekFailOnceOutput {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        Output::write(&mut self.inner, &input[index..index + count])
    }

    fn flush(&mut self) -> TransferResult<()> {
        Output::flush(&mut self.inner)
    }
}

impl Seekable for SeekFailOnceOutput {
    type Unit = u8;

    fn seek_to(&mut self, position: SeekFrom) -> Result<u64, SeekError> {
        if self.fail_next_seek {
            self.fail_next_seek = false;
            return Err(SeekError::primary(
                Error::other("scripted branch seek failure"),
                Some(self.inner.position()),
                None,
            ));
        }
        self.inner.seek_to(position)
    }
}

/// Marker used by compile-time async wrapper surface tests.
pub(crate) struct TestStream;

/// Script selected for the next input operation.
pub(crate) enum InputAction<T> {
    /// Returns items from the stored sequence.
    Items(Vec<T>),
    /// Returns an error with the stored message.
    Error(&'static str),
    /// Violates the input contract by reporting too much progress.
    InvalidCount,
}

/// Configurable generic input used by synchronous wrapper tests.
pub(crate) struct ScriptedInput<T> {
    /// Script selected for reads.
    pub(crate) action: InputAction<T>,
    /// Buffering declaration returned by the input.
    pub(crate) buffered: bool,
    /// Logical position used by seek tests.
    pub(crate) position: u64,
    /// Optional seek failure.
    pub(crate) seek_error: Option<&'static str>,
}

impl<T> ScriptedInput<T> {
    /// Creates an input over `items`.
    pub(crate) fn items(items: Vec<T>) -> Self {
        Self {
            action: InputAction::Items(items),
            buffered: false,
            position: 0,
            seek_error: None,
        }
    }

    /// Creates an input that fails reads.
    pub(crate) fn failing(message: &'static str) -> Self {
        Self {
            action: InputAction::Error(message),
            buffered: false,
            position: 0,
            seek_error: None,
        }
    }

    /// Creates an input that reports an invalid count.
    pub(crate) fn invalid_count() -> Self {
        Self {
            action: InputAction::InvalidCount,
            buffered: false,
            position: 0,
            seek_error: None,
        }
    }

    /// Returns the number of unread scripted items.
    pub(crate) fn remaining_len(&self) -> usize {
        match &self.action {
            InputAction::Items(items) => items.len(),
            InputAction::Error(_) | InputAction::InvalidCount => 0,
        }
    }
}

impl<T> Input for ScriptedInput<T>
where
    T: Clone,
{
    type Item = T;

    fn is_buffered(&self) -> bool {
        self.buffered
    }

    unsafe fn read_unchecked(
        &mut self,
        output: &mut [Self::Item],
        index: usize,
        count: usize,
    ) -> TransferResult<usize> {
        match &mut self.action {
            InputAction::Items(items) => {
                let read = items.len().min(count);
                output[index..index + read].clone_from_slice(&items[..read]);
                items.drain(..read);
                self.position += u64::try_from(read).expect("test count fits");
                Ok(read)
            }
            InputAction::Error(message) => Err(TransferError::from_io(
                Error::other(*message),
                TransferProgress::Exact(0),
            )),
            InputAction::InvalidCount => Ok(count.saturating_add(1)),
        }
    }
}

impl<T> Seekable for ScriptedInput<T> {
    type Unit = T;

    fn seek_to(&mut self, position: SeekFrom) -> Result<u64, SeekError> {
        if let Some(message) = self.seek_error {
            return Err(SeekError::primary(Error::other(message), Some(self.position), None));
        }
        self.position = seek_position(self.position, position)
            .map_err(|error| SeekError::primary(error, Some(self.position), None))?;
        Ok(self.position)
    }
}

/// Configurable generic output used by synchronous wrapper tests.
pub(crate) struct ScriptedOutput<T> {
    /// Items successfully accepted.
    pub(crate) items: Vec<T>,
    /// Maximum progress per write.
    pub(crate) max_chunk: usize,
    /// Optional write failure.
    pub(crate) write_error: Option<&'static str>,
    /// Optional flush failure.
    pub(crate) flush_error: Option<&'static str>,
    /// Whether writes report an invalid count.
    pub(crate) invalid_count: bool,
    /// Buffering declaration returned by the output.
    pub(crate) buffered: bool,
    /// Number of flush calls.
    pub(crate) flush_calls: usize,
    /// Logical position used by seek tests.
    pub(crate) position: u64,
    /// Optional seek failure.
    pub(crate) seek_error: Option<&'static str>,
}

impl<T> ScriptedOutput<T> {
    /// Creates an output that accepts all requested items.
    pub(crate) fn accepting() -> Self {
        Self::short(usize::MAX)
    }

    /// Creates an output with bounded progress per write.
    pub(crate) fn short(max_chunk: usize) -> Self {
        Self {
            items: Vec::new(),
            max_chunk,
            write_error: None,
            flush_error: None,
            invalid_count: false,
            buffered: false,
            flush_calls: 0,
            position: 0,
            seek_error: None,
        }
    }

    /// Creates an output that fails writes.
    pub(crate) fn failing_write(message: &'static str) -> Self {
        Self {
            write_error: Some(message),
            ..Self::accepting()
        }
    }

    /// Creates an output that fails flushes.
    pub(crate) fn failing_flush(message: &'static str) -> Self {
        Self {
            flush_error: Some(message),
            ..Self::accepting()
        }
    }

    /// Creates an output that reports an invalid count.
    pub(crate) fn invalid_count() -> Self {
        Self {
            invalid_count: true,
            ..Self::accepting()
        }
    }
}

impl<T> Output for ScriptedOutput<T>
where
    T: Clone,
{
    type Item = T;

    fn is_buffered(&self) -> bool {
        self.buffered
    }

    unsafe fn write_unchecked(&mut self, input: &[Self::Item], index: usize, count: usize) -> TransferResult<usize> {
        if let Some(message) = self.write_error {
            return Err(TransferError::from_io(
                Error::other(message),
                TransferProgress::Exact(0),
            ));
        }
        if self.invalid_count {
            return Ok(count.saturating_add(1));
        }
        let written = count.min(self.max_chunk);
        self.items.extend_from_slice(&input[index..index + written]);
        self.position += u64::try_from(written).expect("test count fits");
        Ok(written)
    }

    fn flush(&mut self) -> TransferResult<()> {
        self.flush_calls += 1;
        if let Some(message) = self.flush_error {
            Err(TransferError::from_io(
                Error::other(message),
                TransferProgress::Exact(0),
            ))
        } else {
            Ok(())
        }
    }
}

impl<T> Seekable for ScriptedOutput<T> {
    type Unit = T;

    fn seek_to(&mut self, position: SeekFrom) -> Result<u64, SeekError> {
        if let Some(message) = self.seek_error {
            return Err(SeekError::primary(Error::other(message), Some(self.position), None));
        }
        self.position = seek_position(self.position, position)
            .map_err(|error| SeekError::primary(error, Some(self.position), None))?;
        Ok(self.position)
    }
}

/// Resolves a test seek without requiring a backing collection.
fn seek_position(current: u64, position: SeekFrom) -> io::Result<u64> {
    match position {
        SeekFrom::Start(position) => Ok(position),
        SeekFrom::Current(offset) => {
            let target = i128::from(current) + i128::from(offset);
            u64::try_from(target).map_err(|_| Error::new(ErrorKind::InvalidInput, "negative seek"))
        }
        SeekFrom::End(_) => Err(Error::new(ErrorKind::Unsupported, "end-relative seek is unsupported")),
    }
}

#[test]
fn test_wrapper_support_stream_is_constructible() {
    let _ = TestStream;
}

/// Input whose safe methods overreport while unchecked methods panic.
pub(crate) struct SafeOverreportInput;

impl Input for SafeOverreportInput {
    type Item = u8;

    fn read(&mut self, output: &mut [u8]) -> TransferResult<usize> {
        Ok(output.len() + 1)
    }

    unsafe fn read_unchecked(&mut self, _: &mut [u8], _: usize, _: usize) -> TransferResult<usize> {
        panic!("safe override must be called")
    }
}

impl Seekable for SafeOverreportInput {
    type Unit = ();

    fn seek_to(&mut self, _: SeekFrom) -> Result<u64, SeekError> {
        Ok(0)
    }
}

/// Safe input that changes position before returning an overreported count.
#[derive(Debug, Default)]
pub(crate) struct StatefulOverreportInput {
    pub(crate) calls: usize,
    pub(crate) position: usize,
}

impl Input for StatefulOverreportInput {
    type Item = u8;

    fn read(&mut self, output: &mut [u8]) -> TransferResult<usize> {
        self.calls += 1;
        self.position += output.len();
        output.fill(b'x');
        Ok(output.len() + 1)
    }

    unsafe fn read_unchecked(&mut self, _: &mut [u8], _: usize, _: usize) -> TransferResult<usize> {
        panic!("safe override must be called")
    }
}

impl AsyncInput for StatefulOverreportInput {
    type Item = u8;

    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        output: &mut [u8],
    ) -> std::task::Poll<TransferResult<usize>> {
        self.calls += 1;
        self.position += output.len();
        output.fill(b'x');
        std::task::Poll::Ready(Ok(output.len() + 1))
    }

    unsafe fn poll_read_unchecked(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &mut [u8],
        _: usize,
        _: usize,
    ) -> std::task::Poll<TransferResult<usize>> {
        panic!("safe override must be called")
    }
}

impl AsyncInput for SafeOverreportInput {
    type Item = u8;

    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        output: &mut [u8],
    ) -> std::task::Poll<TransferResult<usize>> {
        std::task::Poll::Ready(Ok(output.len() + 1))
    }

    unsafe fn poll_read_unchecked(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &mut [u8],
        _: usize,
        _: usize,
    ) -> std::task::Poll<TransferResult<usize>> {
        panic!("safe override must be called")
    }
}

/// Output whose safe methods overreport while unchecked methods panic.
pub(crate) struct SafeOverreportOutput;

impl Output for SafeOverreportOutput {
    type Item = u8;

    fn write(&mut self, input: &[u8]) -> TransferResult<usize> {
        Ok(input.len() + 1)
    }

    unsafe fn write_unchecked(&mut self, _: &[u8], _: usize, _: usize) -> TransferResult<usize> {
        panic!("safe override must be called")
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

/// Safe output that accepts data before returning an overreported count.
#[derive(Debug, Default)]
pub(crate) struct StatefulOverreportOutput {
    pub(crate) calls: usize,
    pub(crate) accepted: Vec<u8>,
}

impl Output for StatefulOverreportOutput {
    type Item = u8;

    fn write(&mut self, input: &[u8]) -> TransferResult<usize> {
        self.calls += 1;
        self.accepted.extend_from_slice(input);
        Ok(input.len() + 1)
    }

    unsafe fn write_unchecked(&mut self, _: &[u8], _: usize, _: usize) -> TransferResult<usize> {
        panic!("safe override must be called")
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

impl AsyncOutput for StatefulOverreportOutput {
    type Item = u8;

    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        input: &[u8],
    ) -> std::task::Poll<TransferResult<usize>> {
        self.calls += 1;
        self.accepted.extend_from_slice(input);
        std::task::Poll::Ready(Ok(input.len() + 1))
    }

    unsafe fn poll_write_unchecked(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &[u8],
        _: usize,
        _: usize,
    ) -> std::task::Poll<TransferResult<usize>> {
        panic!("safe override must be called")
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<TransferResult<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

impl AsyncOutput for SafeOverreportOutput {
    type Item = u8;

    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        input: &[u8],
    ) -> std::task::Poll<TransferResult<usize>> {
        std::task::Poll::Ready(Ok(input.len() + 1))
    }

    unsafe fn poll_write_unchecked(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &[u8],
        _: usize,
        _: usize,
    ) -> std::task::Poll<TransferResult<usize>> {
        panic!("safe override must be called")
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<TransferResult<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// Safe input that makes one valid short transfer before overreporting.
#[derive(Default)]
pub(crate) struct SafeProgressThenOverreportInput(std::cell::Cell<bool>);

impl Input for SafeProgressThenOverreportInput {
    type Item = u8;

    fn read(&mut self, output: &mut [u8]) -> TransferResult<usize> {
        if self.0.replace(true) {
            Ok(output.len() + 1)
        } else {
            Ok(output.len().min(1))
        }
    }

    unsafe fn read_unchecked(&mut self, _: &mut [u8], _: usize, _: usize) -> TransferResult<usize> {
        panic!("safe override must be called")
    }
}

impl AsyncInput for SafeProgressThenOverreportInput {
    type Item = u8;

    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        output: &mut [u8],
    ) -> std::task::Poll<TransferResult<usize>> {
        let this = self.get_mut();
        let read = if this.0.replace(true) {
            output.len() + 1
        } else {
            output.len().min(1)
        };
        std::task::Poll::Ready(Ok(read))
    }

    unsafe fn poll_read_unchecked(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &mut [u8],
        _: usize,
        _: usize,
    ) -> std::task::Poll<TransferResult<usize>> {
        panic!("safe override must be called")
    }
}

/// Safe output that makes one valid short transfer before overreporting.
#[derive(Default)]
pub(crate) struct SafeProgressThenOverreportOutput(std::cell::Cell<bool>);

impl Output for SafeProgressThenOverreportOutput {
    type Item = u8;

    fn write(&mut self, input: &[u8]) -> TransferResult<usize> {
        if self.0.replace(true) {
            Ok(input.len() + 1)
        } else {
            Ok(input.len().min(1))
        }
    }

    unsafe fn write_unchecked(&mut self, _: &[u8], _: usize, _: usize) -> TransferResult<usize> {
        panic!("safe override must be called")
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

impl AsyncOutput for SafeProgressThenOverreportOutput {
    type Item = u8;

    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        input: &[u8],
    ) -> std::task::Poll<TransferResult<usize>> {
        let this = self.get_mut();
        let written = if this.0.replace(true) {
            input.len() + 1
        } else {
            input.len().min(1)
        };
        std::task::Poll::Ready(Ok(written))
    }

    unsafe fn poll_write_unchecked(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &[u8],
        _: usize,
        _: usize,
    ) -> std::task::Poll<TransferResult<usize>> {
        panic!("safe override must be called")
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<TransferResult<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// Asynchronous input whose safe read returns a selected forbidden error.
pub(crate) struct AsyncErrorInput(pub(crate) ErrorKind);

impl AsyncInput for AsyncErrorInput {
    type Item = u8;

    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &mut [u8],
    ) -> std::task::Poll<TransferResult<usize>> {
        std::task::Poll::Ready(Err(TransferError::from_io(
            Error::new(self.0, "scripted async input error"),
            TransferProgress::Exact(0),
        )))
    }

    unsafe fn poll_read_unchecked(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &mut [u8],
        _: usize,
        _: usize,
    ) -> std::task::Poll<TransferResult<usize>> {
        panic!("the safe override must be used")
    }
}

/// Asynchronous output whose safe write returns a selected forbidden error.
pub(crate) struct AsyncErrorOutput(pub(crate) ErrorKind);

impl AsyncOutput for AsyncErrorOutput {
    type Item = u8;

    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &[u8],
    ) -> std::task::Poll<TransferResult<usize>> {
        std::task::Poll::Ready(Err(TransferError::from_io(
            Error::new(self.0, "scripted async output error"),
            TransferProgress::Exact(0),
        )))
    }

    unsafe fn poll_write_unchecked(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &[u8],
        _: usize,
        _: usize,
    ) -> std::task::Poll<TransferResult<usize>> {
        panic!("the safe override must be used")
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<TransferResult<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// Verifies an unchecked async input wrapper skips zero counts and normalizes
/// errors.
pub(crate) fn check_async_input_wrapper_contract<W, F>(make: F)
where
    W: AsyncInput<Item = u8> + Unpin,
    F: Fn(ErrorKind) -> W,
{
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let mut output = [0_u8; 1];
    let mut wrapper = make(ErrorKind::Other);
    // SAFETY: The zero-count range is valid in the output.
    assert!(matches!(
        unsafe { AsyncInput::poll_read_unchecked(std::pin::Pin::new(&mut wrapper), &mut cx, &mut output, 0, 0,) },
        std::task::Poll::Ready(Ok(0))
    ));

    for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let mut wrapper = make(kind);
        // SAFETY: The one-item range is valid in the output.
        let result =
            unsafe { AsyncInput::poll_read_unchecked(std::pin::Pin::new(&mut wrapper), &mut cx, &mut output, 0, 1) };
        assert!(matches!(result, std::task::Poll::Ready(Err(ref error)) if error.kind() == ErrorKind::InvalidData));
    }
}

/// Verifies an unchecked async output wrapper skips zero counts and normalizes
/// errors.
pub(crate) fn check_async_output_wrapper_contract<W, F>(make: F)
where
    W: AsyncOutput<Item = u8> + Unpin,
    F: Fn(ErrorKind) -> W,
{
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let input = [0_u8; 1];
    let mut wrapper = make(ErrorKind::Other);
    // SAFETY: The zero-count range is valid in the input.
    assert!(matches!(
        unsafe { AsyncOutput::poll_write_unchecked(std::pin::Pin::new(&mut wrapper), &mut cx, &input, 0, 0,) },
        std::task::Poll::Ready(Ok(0))
    ));

    for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let mut wrapper = make(kind);
        // SAFETY: The one-item range is valid in the input.
        let result =
            unsafe { AsyncOutput::poll_write_unchecked(std::pin::Pin::new(&mut wrapper), &mut cx, &input, 0, 1) };
        assert!(matches!(result, std::task::Poll::Ready(Err(ref error)) if error.kind() == ErrorKind::InvalidData));
    }
}
