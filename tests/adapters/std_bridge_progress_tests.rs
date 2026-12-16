// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io::Error;
use std::io::ErrorKind;
use std::io::IoSlice;
use std::io::IoSliceMut;
use std::io::Read;
use std::io::Write;

use qubit_io::ExactReadProgress;
use qubit_io::ExactWriteProgress;
use qubit_io::Input;
use qubit_io::Output;
use qubit_io::StdRead;
use qubit_io::StdWrite;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

struct PartialErrorInput {
    calls: usize,
}

impl Input for PartialErrorInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        if self.calls == 1 {
            let read = count.min(3);
            output[index..index + read].copy_from_slice(&b"abc"[..read]);
            Err(TransferError::from_io(
                Error::new(ErrorKind::BrokenPipe, "partial read failure"),
                TransferProgress::Exact(read),
            ))
        } else {
            Err(TransferError::from_io(
                Error::new(ErrorKind::BrokenPipe, "partial read failure"),
                TransferProgress::Exact(0),
            ))
        }
    }

    fn read_vectored(&mut self, buffers: &mut [&mut [u8]]) -> TransferResult<usize> {
        self.calls += 1;
        let mut remaining = 3;
        for buffer in buffers {
            let read = remaining.min(buffer.len());
            buffer[..read].copy_from_slice(&b"abc"[3 - remaining..3 - remaining + read]);
            remaining -= read;
            if remaining == 0 {
                break;
            }
        }
        Err(TransferError::from_io(
            Error::new(ErrorKind::BrokenPipe, "partial vectored read failure"),
            TransferProgress::Exact(3 - remaining),
        ))
    }
}

unsafe impl ExactReadProgress for PartialErrorInput {}

struct PartialErrorOutput {
    calls: usize,
    accepted: Vec<u8>,
}

impl Output for PartialErrorOutput {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        let written = count.min(2);
        self.accepted.extend_from_slice(&input[index..index + written]);
        Err(TransferError::from_io(
            Error::new(ErrorKind::BrokenPipe, "partial write failure"),
            TransferProgress::Exact(written),
        ))
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }

    fn write_vectored(&mut self, buffers: &[&[u8]]) -> TransferResult<usize> {
        self.calls += 1;
        let mut remaining = 3;
        for buffer in buffers {
            let accepted = remaining.min(buffer.len());
            self.accepted.extend_from_slice(&buffer[..accepted]);
            remaining -= accepted;
            if remaining == 0 {
                break;
            }
        }
        Err(TransferError::from_io(
            Error::new(ErrorKind::BrokenPipe, "partial vectored write failure"),
            TransferProgress::Exact(3 - remaining),
        ))
    }
}

unsafe impl ExactWriteProgress for PartialErrorOutput {}

fn assert_wrapped_transfer_error(error: &Error, expected_progress: TransferProgress) {
    let transfer_error = error
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<TransferError>())
        .expect("deferred standard I/O error must retain the transfer error");
    assert_eq!(ErrorKind::BrokenPipe, error.kind());
    assert_eq!(expected_progress, transfer_error.progress());
}

#[test]
fn test_std_read_returns_positive_failure_progress_then_deferred_error() {
    let mut reader = StdRead::new(PartialErrorInput { calls: 0 });
    let mut output = [0; 5];

    assert_eq!(3, Read::read(&mut reader, &mut output).unwrap());
    assert_eq!(&output[..3], b"abc");

    let error = Read::read(&mut reader, &mut output).unwrap_err();

    assert_wrapped_transfer_error(&error, TransferProgress::Exact(3));
    assert_eq!(1, reader.get_ref().calls, "deferred error must not call input again");
}

#[test]
fn test_std_read_empty_request_does_not_consume_deferred_error() {
    let mut reader = StdRead::new(PartialErrorInput { calls: 0 });
    let mut output = [0; 5];
    assert_eq!(3, Read::read(&mut reader, &mut output).unwrap());
    assert_eq!(0, Read::read(&mut reader, &mut []).unwrap());

    let error = Read::read(&mut reader, &mut output).unwrap_err();

    assert_wrapped_transfer_error(&error, TransferProgress::Exact(3));
    assert_eq!(1, reader.get_ref().calls);
}

#[test]
fn test_std_read_into_parts_returns_deferred_error_without_io() {
    let mut reader = StdRead::new(PartialErrorInput { calls: 0 });
    let mut output = [0; 5];
    assert_eq!(3, Read::read(&mut reader, &mut output).unwrap());

    let (inner, pending_error) = reader.into_parts();

    assert_eq!(1, inner.calls);
    let transfer_error = pending_error.expect("pending error must be recoverable");
    assert_eq!(TransferProgress::Exact(3), transfer_error.progress());
}

#[test]
fn test_std_read_vectored_returns_prefix_before_deferred_error() {
    let mut reader = StdRead::new(PartialErrorInput { calls: 0 });
    let mut first = [0; 2];
    let mut second = [0; 3];

    assert_eq!(
        3,
        Read::read_vectored(
            &mut reader,
            &mut [IoSliceMut::new(&mut first), IoSliceMut::new(&mut second)],
        )
        .unwrap()
    );
    assert_eq!(&first, b"ab");
    assert_eq!(second[0], b'c');

    let error = Read::read(&mut reader, &mut [0; 1]).unwrap_err();

    assert_wrapped_transfer_error(&error, TransferProgress::Exact(3));
    assert_eq!(1, reader.get_ref().calls);
}

#[test]
fn test_read_exact_reports_deferred_error_after_confirmed_prefix() {
    let mut reader = StdRead::new(PartialErrorInput { calls: 0 });
    let mut output = [0; 5];

    let error = Read::read_exact(&mut reader, &mut output).unwrap_err();

    assert_wrapped_transfer_error(&error, TransferProgress::Exact(3));
    assert_eq!(&output[..3], b"abc");
    assert_eq!(1, reader.get_ref().calls);
}

#[test]
fn test_std_write_returns_positive_failure_progress_then_deferred_error() {
    let mut writer = StdWrite::new(PartialErrorOutput {
        calls: 0,
        accepted: Vec::new(),
    });

    assert_eq!(2, Write::write(&mut writer, b"abcd").unwrap());
    assert_eq!(b"ab", writer.get_ref().accepted.as_slice());

    let error = Write::write(&mut writer, b"cd").unwrap_err();

    assert_wrapped_transfer_error(&error, TransferProgress::Exact(2));
    assert_eq!(1, writer.get_ref().calls, "deferred error must not call output again");
}

#[test]
fn test_std_write_empty_request_does_not_consume_deferred_error() {
    let mut writer = StdWrite::new(PartialErrorOutput {
        calls: 0,
        accepted: Vec::new(),
    });
    assert_eq!(2, Write::write(&mut writer, b"abcd").unwrap());
    assert_eq!(0, Write::write(&mut writer, b"").unwrap());

    let error = Write::write(&mut writer, b"cd").unwrap_err();

    assert_wrapped_transfer_error(&error, TransferProgress::Exact(2));
    assert_eq!(1, writer.get_ref().calls);
}

#[test]
fn test_std_write_flush_reports_deferred_error_without_another_write() {
    let mut writer = StdWrite::new(PartialErrorOutput {
        calls: 0,
        accepted: Vec::new(),
    });
    assert_eq!(2, Write::write(&mut writer, b"abcd").unwrap());

    let error = Write::flush(&mut writer).unwrap_err();

    assert_wrapped_transfer_error(&error, TransferProgress::Exact(2));
    assert_eq!(1, writer.get_ref().calls);
}

#[test]
fn test_std_write_vectored_counts_logical_prefix_and_defers_error() {
    let mut writer = StdWrite::new(PartialErrorOutput {
        calls: 0,
        accepted: Vec::new(),
    });

    assert_eq!(
        3,
        Write::write_vectored(&mut writer, &[IoSlice::new(b"ab"), IoSlice::new(b"cd")],).unwrap()
    );
    assert_eq!(b"abc", writer.get_ref().accepted.as_slice());

    let error = Write::write(&mut writer, b"d").unwrap_err();

    assert_wrapped_transfer_error(&error, TransferProgress::Exact(3));
    assert_eq!(1, writer.get_ref().calls);
}

#[test]
fn test_write_all_reports_deferred_error_after_confirmed_prefix() {
    let mut writer = StdWrite::new(PartialErrorOutput {
        calls: 0,
        accepted: Vec::new(),
    });

    let error = Write::write_all(&mut writer, b"abcd").unwrap_err();

    assert_wrapped_transfer_error(&error, TransferProgress::Exact(2));
    assert_eq!(b"ab", writer.get_ref().accepted.as_slice());
    assert_eq!(1, writer.get_ref().calls);
}

#[test]
fn test_std_write_into_parts_returns_deferred_error_without_io() {
    let mut writer = StdWrite::new(PartialErrorOutput {
        calls: 0,
        accepted: Vec::new(),
    });
    assert_eq!(2, Write::write(&mut writer, b"abcd").unwrap());

    let (inner, pending_error) = writer.into_parts();

    assert_eq!(1, inner.calls);
    let transfer_error = pending_error.expect("pending error must be recoverable");
    assert_eq!(TransferProgress::Exact(2), transfer_error.progress());
}
