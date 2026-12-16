// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io::Cursor;

use qubit_io::BufferedInput;
use qubit_io::EnsuredBufferedInput;
use qubit_io::Input;
use qubit_io::TransferResult;

struct VectoredInput(usize);

impl Input for VectoredInput {
    type Item = u8;

    fn is_buffered(&self) -> bool {
        true
    }

    unsafe fn read_unchecked(&mut self, _: &mut [u8], _: usize, _: usize) -> TransferResult<usize> {
        panic!("scalar read called")
    }

    fn read_vectored(&mut self, buffers: &mut [&mut [u8]]) -> TransferResult<usize> {
        self.0 += 1;
        if let Some(buffer) = buffers.iter_mut().find(|buffer| !buffer.is_empty()) {
            buffer[0] = b'x';
            Ok(1)
        } else {
            Ok(0)
        }
    }
}

#[test]
fn test_ensured_buffered_input_reports_buffered_variant() {
    let input = BufferedInput::new(Cursor::new(Vec::<u8>::new()));
    let ensured = BufferedInput::ensure(input);
    assert!(
        matches!(ensured, EnsuredBufferedInput::AlreadyBuffered(_)),
        "already-buffered inputs should remain unwrapped"
    );
}

#[test]
fn test_ensured_buffered_input_forwards_vectored_override_and_empty_list() {
    let mut input = BufferedInput::ensure(VectoredInput(0));
    let mut bytes = [0];
    assert_eq!(1, input.read_vectored(&mut [&mut bytes]).unwrap());
    assert_eq!(b'x', bytes[0]);
    assert_eq!(0, input.read_vectored(&mut []).unwrap());
    let EnsuredBufferedInput::AlreadyBuffered(inner) = input else {
        panic!("buffered input should remain in the already-buffered variant");
    };
    assert_eq!(2, inner.0, "both vectored calls should reach the override");
}

#[test]
fn test_ensured_buffered_input_vectored_read_works_in_buffered_variant() {
    let mut input = BufferedInput::ensure(Cursor::new(b"xy"));
    assert!(matches!(input, EnsuredBufferedInput::Buffered(_)));
    let mut first = [0];
    let mut second = [0];
    assert_eq!(1, input.read_vectored(&mut [&mut first, &mut second]).unwrap());
    assert_eq!(b'x', first[0]);
    assert_eq!(0, input.read_vectored(&mut []).unwrap());
}
