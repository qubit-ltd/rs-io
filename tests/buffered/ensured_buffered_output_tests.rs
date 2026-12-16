// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::cell::Cell;
use std::io::Cursor;
use std::rc::Rc;

use qubit_io::BufferedOutput;
use qubit_io::EnsuredBufferedOutput;
use qubit_io::Output;
use qubit_io::TransferResult;

struct VectoredOutput(Rc<Cell<usize>>);

impl Output for VectoredOutput {
    type Item = u8;

    fn is_buffered(&self) -> bool {
        true
    }

    unsafe fn write_unchecked(&mut self, _: &[u8], _: usize, _: usize) -> TransferResult<usize> {
        panic!("scalar write called")
    }

    fn write_vectored(&mut self, buffers: &[&[u8]]) -> TransferResult<usize> {
        self.0.set(self.0.get() + 1);
        Ok(buffers.iter().map(|buffer| buffer.len()).sum())
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_ensured_buffered_output_reports_buffered_variant() {
    let output = BufferedOutput::new(Cursor::new(Vec::<u8>::new()));
    let ensured = BufferedOutput::ensure(output);
    assert!(
        matches!(ensured, EnsuredBufferedOutput::AlreadyBuffered(_)),
        "an ensured buffered output should retain the already-buffered variant"
    );
}

#[test]
fn test_ensured_buffered_output_forwards_vectored_override_and_empty_list() {
    let calls = Rc::new(Cell::new(0));
    let mut output = BufferedOutput::ensure(VectoredOutput(Rc::clone(&calls)));
    assert_eq!(2, output.write_vectored(&[b"a", b"b"]).unwrap());
    assert_eq!(0, output.write_vectored(&[]).unwrap());
    assert_eq!(2, calls.get(), "both vectored calls should reach the override");
}

#[test]
fn test_ensured_buffered_output_vectored_write_works_in_buffered_variant() {
    let mut output = BufferedOutput::ensure(Cursor::new(Vec::<u8>::new()));
    assert!(matches!(output, EnsuredBufferedOutput::Buffered(_)));
    assert_eq!(1, output.write_vectored(&[b"x", b"y"]).unwrap());
    assert_eq!(0, output.write_vectored(&[]).unwrap());
}
