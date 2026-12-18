// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::hash_map::DefaultHasher;
use std::io;
use std::io::Cursor;
use std::io::ErrorKind;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::task::Waker;

use qubit_io::AsyncChecksumInput;
use qubit_io::AsyncChecksumOutput;
use qubit_io::AsyncCountingInput;
use qubit_io::AsyncCountingOutput;
#[cfg(feature = "digest")]
use qubit_io::AsyncDigestInput;
#[cfg(feature = "digest")]
use qubit_io::AsyncDigestOutput;
use qubit_io::AsyncInput;
use qubit_io::AsyncLimitInput;
use qubit_io::AsyncLimitOutput;
use qubit_io::AsyncOutput;
use qubit_io::ChecksumInput;
use qubit_io::ChecksumOutput;
#[cfg(feature = "digest")]
use qubit_io::DigestInput;
#[cfg(feature = "digest")]
use qubit_io::DigestOutput;
use qubit_io::Input;
use qubit_io::LimitInput;
use qubit_io::LimitOutput;
use qubit_io::Output;
use qubit_io::TeeInput;
use qubit_io::TeeOutput;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;
#[cfg(feature = "digest")]
use sha2::Digest;
#[cfg(feature = "digest")]
use sha2::Sha256;

use super::support_tests::StatefulOverreportInput;
use super::support_tests::StatefulOverreportOutput;

#[cfg(feature = "digest")]
struct ConfirmedAsyncInput;

#[cfg(feature = "digest")]
impl AsyncInput for ConfirmedAsyncInput {
    type Item = u8;

    fn poll_read(self: Pin<&mut Self>, _: &mut Context<'_>, output: &mut [u8]) -> Poll<TransferResult<usize>> {
        output[..2].copy_from_slice(b"xy");
        Poll::Ready(Err(TransferError::from_io(
            io::Error::from(ErrorKind::BrokenPipe),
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

#[cfg(feature = "digest")]
struct ConfirmedAsyncOutput;

#[cfg(feature = "digest")]
impl AsyncOutput for ConfirmedAsyncOutput {
    type Item = u8;

    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<TransferResult<usize>> {
        Poll::Ready(Err(TransferError::from_io(
            io::Error::from(ErrorKind::BrokenPipe),
            TransferProgress::AtLeast(2),
        )))
    }

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &[u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("safe override must be called")
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[derive(Default)]
struct ExcessProgressInput {
    calls: usize,
    position: usize,
}

impl Input for ExcessProgressInput {
    type Item = u8;

    fn read(&mut self, output: &mut [u8]) -> TransferResult<usize> {
        self.calls += 1;
        self.position += output.len();
        output.fill(b'x');
        Err(TransferError::from_io(
            io::Error::from(ErrorKind::BrokenPipe),
            TransferProgress::AtLeast(output.len() + 1),
        ))
    }

    unsafe fn read_unchecked(&mut self, _: &mut [u8], _: usize, _: usize) -> TransferResult<usize> {
        panic!("safe override must be called")
    }
}

impl AsyncInput for ExcessProgressInput {
    type Item = u8;

    fn poll_read(mut self: Pin<&mut Self>, _: &mut Context<'_>, output: &mut [u8]) -> Poll<TransferResult<usize>> {
        self.calls += 1;
        self.position += output.len();
        output.fill(b'x');
        Poll::Ready(Err(TransferError::from_io(
            io::Error::from(ErrorKind::BrokenPipe),
            TransferProgress::AtLeast(output.len() + 1),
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

#[derive(Default)]
struct ExcessProgressOutput {
    calls: usize,
    accepted: Vec<u8>,
}

impl Output for ExcessProgressOutput {
    type Item = u8;

    fn write(&mut self, input: &[u8]) -> TransferResult<usize> {
        self.calls += 1;
        self.accepted.extend_from_slice(input);
        Err(TransferError::from_io(
            io::Error::from(ErrorKind::BrokenPipe),
            TransferProgress::AtLeast(input.len() + 1),
        ))
    }

    unsafe fn write_unchecked(&mut self, _: &[u8], _: usize, _: usize) -> TransferResult<usize> {
        panic!("safe override must be called")
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

impl AsyncOutput for ExcessProgressOutput {
    type Item = u8;

    fn poll_write(mut self: Pin<&mut Self>, _: &mut Context<'_>, input: &[u8]) -> Poll<TransferResult<usize>> {
        self.calls += 1;
        self.accepted.extend_from_slice(input);
        Poll::Ready(Err(TransferError::from_io(
            io::Error::from(ErrorKind::BrokenPipe),
            TransferProgress::AtLeast(input.len() + 1),
        )))
    }

    unsafe fn poll_write_unchecked(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &[u8],
        _: usize,
        _: usize,
    ) -> Poll<TransferResult<usize>> {
        panic!("safe override must be called")
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<TransferResult<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn test_stateful_overreport_latches_limit_and_uses_truncated_request() {
    let mut input = LimitInput::new(StatefulOverreportInput::default(), 2);
    let mut bytes = [0_u8; 5];

    assert_eq!(ErrorKind::InvalidData, input.read(&mut bytes).unwrap_err().kind());
    assert_eq!(2, input.remaining());
    assert_eq!(2, input.inner().position);
    assert!(matches!(
        input.read(&mut bytes),
        Err(TransferError::RecoveryRequired { .. })
    ));
    assert_eq!(1, input.inner().calls);

    let mut output = LimitOutput::new(StatefulOverreportOutput::default(), 2);
    assert_eq!(ErrorKind::InvalidData, output.write(b"abcde").unwrap_err().kind());
    assert_eq!(2, output.remaining());
    assert_eq!(b"ab", output.inner().accepted.as_slice());
    assert!(matches!(
        output.write(b"retry"),
        Err(TransferError::RecoveryRequired { .. })
    ));
    assert_eq!(1, output.inner().calls);
}

#[test]
fn test_stateful_overreport_latches_checksum_without_hashing_unknown_data() {
    let mut input = ChecksumInput::new(StatefulOverreportInput::default(), DefaultHasher::new());
    let before = input.checksum();
    let mut bytes = [0_u8; 3];
    assert_eq!(ErrorKind::InvalidData, input.read(&mut bytes).unwrap_err().kind());
    assert_eq!(before, input.checksum());
    assert!(matches!(
        input.read(&mut bytes),
        Err(TransferError::RecoveryRequired { .. })
    ));
    assert_eq!(1, input.inner().calls);

    let mut output = ChecksumOutput::new(StatefulOverreportOutput::default(), DefaultHasher::new());
    let before = output.checksum();
    assert_eq!(ErrorKind::InvalidData, output.write(b"abc").unwrap_err().kind());
    assert_eq!(before, output.checksum());
    assert!(matches!(
        output.write(b"retry"),
        Err(TransferError::RecoveryRequired { .. })
    ));
    assert_eq!(1, output.inner().calls);
}

#[test]
#[cfg(feature = "digest")]
fn test_stateful_overreport_latches_digest_without_hashing_unknown_data() {
    let mut input = DigestInput::<_, Sha256>::new(StatefulOverreportInput::default(), Sha256::new());
    let mut bytes = [0_u8; 3];
    assert_eq!(ErrorKind::InvalidData, input.read(&mut bytes).unwrap_err().kind());
    assert_eq!(Sha256::digest(b""), input.digest());
    assert!(matches!(
        input.read(&mut bytes),
        Err(TransferError::RecoveryRequired { .. })
    ));
    assert_eq!(1, input.inner().calls);

    let mut output = DigestOutput::<_, Sha256>::new(StatefulOverreportOutput::default(), Sha256::new());
    assert_eq!(ErrorKind::InvalidData, output.write(b"abc").unwrap_err().kind());
    assert_eq!(Sha256::digest(b""), output.digest());
    assert!(matches!(
        output.write(b"retry"),
        Err(TransferError::RecoveryRequired { .. })
    ));
    assert_eq!(1, output.inner().calls);
}

#[test]
fn test_stateful_overreport_latches_tee_before_reusing_either_route() {
    let mut input = TeeInput::new(Cursor::new(b"abc"), StatefulOverreportOutput::default());
    let mut bytes = [0_u8; 3];
    let error = input.read(&mut bytes).unwrap_err();
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(Some(qubit_io::TransferProgress::AtLeast(0)), error.mirrored_progress());
    assert_eq!(3, input.inner().position() as usize);
    assert_eq!(1, input.branch().calls);
    assert!(input.read(&mut bytes).is_err());
    assert_eq!(1, input.branch().calls);

    let mut output = TeeOutput::new(Vec::<u8>::new(), StatefulOverreportOutput::default());
    let error = output.write(b"abc").unwrap_err();
    assert_eq!(Some(qubit_io::TransferProgress::AtLeast(0)), error.mirrored_progress());
    assert_eq!(b"abc", output.inner().as_slice());
    assert_eq!(b"abc", output.branch().accepted.as_slice());
    assert_eq!(1, output.branch().calls);
    assert!(output.write(b"retry").is_err());
    assert_eq!(1, output.branch().calls);
    assert_eq!(b"abc", output.inner().as_slice());
}

#[test]
fn test_stateful_primary_overreport_latches_tee_without_touching_branch() {
    let mut input = TeeInput::new(StatefulOverreportInput::default(), Vec::<u8>::new());
    let mut bytes = [0_u8; 3];
    assert!(input.read(&mut bytes).is_err());
    assert_eq!(1, input.inner().calls);
    assert!(input.branch().is_empty());
    assert!(input.read(&mut bytes).is_err());
    assert_eq!(1, input.inner().calls);

    let mut output = TeeOutput::new(StatefulOverreportOutput::default(), Vec::<u8>::new());
    assert!(output.write(b"abc").is_err());
    assert_eq!(b"abc", output.inner().accepted.as_slice());
    assert!(output.branch().is_empty());
    assert!(output.write(b"retry").is_err());
    assert_eq!(1, output.inner().calls);
    assert!(output.branch().is_empty());
}

#[test]
fn test_async_stateful_overreport_latches_limit_checksum_and_digest() {
    let mut cx = Context::from_waker(Waker::noop());
    let mut bytes = [0_u8; 5];

    let mut input = AsyncCountingInput::new(StatefulOverreportInput::default());
    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut bytes),
        Poll::Ready(Err(_))
    ));
    assert_eq!(0, input.items_read());
    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut bytes),
        Poll::Ready(Err(_))
    ));
    assert_eq!(1, input.inner().calls);

    let mut output = AsyncCountingOutput::new(StatefulOverreportOutput::default());
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, b"abc"),
        Poll::Ready(Err(_))
    ));
    assert_eq!(0, output.items_written());
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, b"retry"),
        Poll::Ready(Err(_))
    ));
    assert_eq!(1, output.inner().calls);

    let mut input = AsyncLimitInput::new(StatefulOverreportInput::default(), 2);
    let error = match AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut bytes) {
        Poll::Ready(Err(error)) => error,
        result => panic!("expected invalid count error, got {result:?}"),
    };
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(2, input.remaining());
    assert_eq!(2, input.inner().position);
    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut bytes),
        Poll::Ready(Err(TransferError::RecoveryRequired { .. }))
    ));
    assert_eq!(1, input.inner().calls);

    let mut output = AsyncLimitOutput::new(StatefulOverreportOutput::default(), 2);
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, b"abcde"),
        Poll::Ready(Err(_))
    ));
    assert_eq!(2, output.remaining());
    assert_eq!(b"ab", output.inner().accepted.as_slice());
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, b"retry"),
        Poll::Ready(Err(TransferError::RecoveryRequired { .. }))
    ));
    assert_eq!(1, output.inner().calls);

    let mut input = AsyncChecksumInput::new(StatefulOverreportInput::default(), DefaultHasher::new());
    let before = input.checksum();
    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut bytes),
        Poll::Ready(Err(_))
    ));
    assert_eq!(before, input.checksum());
    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut bytes),
        Poll::Ready(Err(TransferError::RecoveryRequired { .. }))
    ));
    assert_eq!(1, input.inner().calls);

    let mut output = AsyncChecksumOutput::new(StatefulOverreportOutput::default(), DefaultHasher::new());
    let before = output.checksum();
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, b"abc"),
        Poll::Ready(Err(_))
    ));
    assert_eq!(before, output.checksum());
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, b"retry"),
        Poll::Ready(Err(TransferError::RecoveryRequired { .. }))
    ));
    assert_eq!(1, output.inner().calls);

    #[cfg(feature = "digest")]
    {
        let mut input = AsyncDigestInput::<_, Sha256>::new(StatefulOverreportInput::default(), Sha256::new());
        assert!(matches!(
            AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut bytes),
            Poll::Ready(Err(_))
        ));
        assert_eq!(Sha256::digest(b""), input.digest());
        assert!(matches!(
            AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut bytes),
            Poll::Ready(Err(TransferError::RecoveryRequired { .. }))
        ));
        assert_eq!(1, input.inner().calls);

        let mut output = AsyncDigestOutput::<_, Sha256>::new(StatefulOverreportOutput::default(), Sha256::new());
        assert!(matches!(
            AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, b"abc"),
            Poll::Ready(Err(_))
        ));
        assert_eq!(Sha256::digest(b""), output.digest());
        assert!(matches!(
            AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, b"retry"),
            Poll::Ready(Err(TransferError::RecoveryRequired { .. }))
        ));
        assert_eq!(1, output.inner().calls);
    }
}

#[test]
#[cfg(feature = "digest")]
fn test_async_digest_does_not_apply_nonzero_poll_error_progress() {
    let mut cx = Context::from_waker(Waker::noop());
    let mut input = AsyncDigestInput::<_, Sha256>::new(ConfirmedAsyncInput, Sha256::new());
    let mut bytes = [0_u8; 3];
    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut input), &mut cx, &mut bytes),
        Poll::Ready(Err(_))
    ));
    assert_eq!(Sha256::digest(b""), input.digest());

    let mut output = AsyncDigestOutput::<_, Sha256>::new(ConfirmedAsyncOutput, Sha256::new());
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut output), &mut cx, b"xyz"),
        Poll::Ready(Err(_))
    ));
    assert_eq!(Sha256::digest(b""), output.digest());
}

#[test]
fn test_sync_wrappers_clamp_excess_error_progress_and_latch_unknown_state() {
    let mut bytes = [0_u8; 2];

    let mut limit = LimitInput::new(ExcessProgressInput::default(), 2);
    let error = limit.read(&mut bytes).unwrap_err();
    assert_eq!(TransferProgress::AtLeast(0), error.progress());
    assert_eq!(2, limit.remaining());
    assert!(limit.read(&mut bytes).is_err());
    assert_eq!(1, limit.inner().calls);

    let mut checksum = ChecksumInput::new(ExcessProgressInput::default(), DefaultHasher::new());
    let before = checksum.checksum();
    assert_eq!(
        TransferProgress::AtLeast(0),
        checksum.read(&mut bytes).unwrap_err().progress()
    );
    assert_eq!(before, checksum.checksum());
    assert!(checksum.read(&mut bytes).is_err());
    assert_eq!(1, checksum.inner().calls);

    #[cfg(feature = "digest")]
    {
        let mut digest = DigestInput::<_, Sha256>::new(ExcessProgressInput::default(), Sha256::new());
        assert_eq!(
            TransferProgress::AtLeast(0),
            digest.read(&mut bytes).unwrap_err().progress()
        );
        assert_eq!(Sha256::digest(b""), digest.digest());
        assert!(digest.read(&mut bytes).is_err());
        assert_eq!(1, digest.inner().calls);
    }

    let mut limit = LimitOutput::new(ExcessProgressOutput::default(), 2);
    assert_eq!(TransferProgress::AtLeast(0), limit.write(b"ab").unwrap_err().progress());
    assert_eq!(2, limit.remaining());
    assert!(limit.write(b"retry").is_err());
    assert_eq!(1, limit.inner().calls);

    let mut checksum = ChecksumOutput::new(ExcessProgressOutput::default(), DefaultHasher::new());
    let before = checksum.checksum();
    assert_eq!(
        TransferProgress::AtLeast(0),
        checksum.write(b"ab").unwrap_err().progress()
    );
    assert_eq!(before, checksum.checksum());
    assert!(checksum.write(b"retry").is_err());
    assert_eq!(1, checksum.inner().calls);

    #[cfg(feature = "digest")]
    {
        let mut digest = DigestOutput::<_, Sha256>::new(ExcessProgressOutput::default(), Sha256::new());
        assert_eq!(
            TransferProgress::AtLeast(0),
            digest.write(b"ab").unwrap_err().progress()
        );
        assert_eq!(Sha256::digest(b""), digest.digest());
        assert!(digest.write(b"retry").is_err());
        assert_eq!(1, digest.inner().calls);
    }
}

#[test]
fn test_async_wrappers_clamp_excess_error_progress_and_latch_unknown_state() {
    let mut cx = Context::from_waker(Waker::noop());
    let mut bytes = [0_u8; 2];

    let mut limit = AsyncLimitInput::new(ExcessProgressInput::default(), 2);
    assert!(
        matches!(AsyncInput::poll_read(Pin::new(&mut limit), &mut cx, &mut bytes), Poll::Ready(Err(ref error)) if error.progress() == TransferProgress::AtLeast(0))
    );
    assert_eq!(2, limit.remaining());
    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut limit), &mut cx, &mut bytes),
        Poll::Ready(Err(_))
    ));
    assert_eq!(1, limit.inner().calls);

    let mut checksum = AsyncChecksumInput::new(ExcessProgressInput::default(), DefaultHasher::new());
    let before = checksum.checksum();
    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut checksum), &mut cx, &mut bytes),
        Poll::Ready(Err(_))
    ));
    assert_eq!(before, checksum.checksum());
    assert!(matches!(
        AsyncInput::poll_read(Pin::new(&mut checksum), &mut cx, &mut bytes),
        Poll::Ready(Err(_))
    ));
    assert_eq!(1, checksum.inner().calls);

    #[cfg(feature = "digest")]
    {
        let mut digest = AsyncDigestInput::<_, Sha256>::new(ExcessProgressInput::default(), Sha256::new());
        assert!(matches!(
            AsyncInput::poll_read(Pin::new(&mut digest), &mut cx, &mut bytes),
            Poll::Ready(Err(_))
        ));
        assert_eq!(Sha256::digest(b""), digest.digest());
        assert!(matches!(
            AsyncInput::poll_read(Pin::new(&mut digest), &mut cx, &mut bytes),
            Poll::Ready(Err(_))
        ));
        assert_eq!(1, digest.inner().calls);
    }

    let mut limit = AsyncLimitOutput::new(ExcessProgressOutput::default(), 2);
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut limit), &mut cx, b"ab"),
        Poll::Ready(Err(_))
    ));
    assert_eq!(2, limit.remaining());
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut limit), &mut cx, b"retry"),
        Poll::Ready(Err(_))
    ));
    assert_eq!(1, limit.inner().calls);

    let mut checksum = AsyncChecksumOutput::new(ExcessProgressOutput::default(), DefaultHasher::new());
    let before = checksum.checksum();
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut checksum), &mut cx, b"ab"),
        Poll::Ready(Err(_))
    ));
    assert_eq!(before, checksum.checksum());
    assert!(matches!(
        AsyncOutput::poll_write(Pin::new(&mut checksum), &mut cx, b"retry"),
        Poll::Ready(Err(_))
    ));
    assert_eq!(1, checksum.inner().calls);

    #[cfg(feature = "digest")]
    {
        let mut digest = AsyncDigestOutput::<_, Sha256>::new(ExcessProgressOutput::default(), Sha256::new());
        assert!(matches!(
            AsyncOutput::poll_write(Pin::new(&mut digest), &mut cx, b"ab"),
            Poll::Ready(Err(_))
        ));
        assert_eq!(Sha256::digest(b""), digest.digest());
        assert!(matches!(
            AsyncOutput::poll_write(Pin::new(&mut digest), &mut cx, b"retry"),
            Poll::Ready(Err(_))
        ));
        assert_eq!(1, digest.inner().calls);
    }
}
