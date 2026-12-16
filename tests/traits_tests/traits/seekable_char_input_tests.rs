// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io;
use std::io::SeekFrom;

use qubit_io::CountingInput;
use qubit_io::Input;
use qubit_io::SeekError;
use qubit_io::Seekable;
use qubit_io::SeekableCharInput;
use qubit_io::SeekableInput;

struct CharStream {
    items: [char; 3],
    position: usize,
}

impl CharStream {
    fn new() -> Self {
        Self {
            items: ['你', '🦀', '\u{0301}'],
            position: 0,
        }
    }
}

impl Input for CharStream {
    type Item = char;

    unsafe fn read_unchecked(
        &mut self,
        output: &mut [char],
        index: usize,
        count: usize,
    ) -> qubit_io::TransferResult<usize> {
        let count = count.min(self.items.len() - self.position);
        output[index..index + count].copy_from_slice(&self.items[self.position..self.position + count]);
        self.position += count;
        Ok(count)
    }
}

impl Seekable for CharStream {
    type Unit = char;

    fn seek_to(&mut self, position: SeekFrom) -> std::result::Result<u64, SeekError> {
        let position = match position {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::Current(offset) => self.position as i128 + i128::from(offset),
            SeekFrom::End(offset) => self.items.len() as i128 + i128::from(offset),
        };
        if !(0..=self.items.len() as i128).contains(&position) {
            return Err(SeekError::primary(
                io::Error::new(io::ErrorKind::InvalidInput, "invalid character position"),
                None,
                None,
            ));
        }
        self.position = position as usize;
        Ok(position as u64)
    }
}

fn transfer<S: SeekableCharInput + ?Sized>(stream: &mut S) {
    assert_eq!(stream.seek_to(SeekFrom::Start(1)).expect("seek should succeed"), 1);
    let mut item = ['\0'];
    stream.read_exactly(&mut item).expect("read should succeed");
    assert_eq!(item, ['🦀']);
    assert_eq!(stream.seek_to(SeekFrom::Current(0)).expect("query should succeed"), 2);
}

#[test]
fn test_accepts_opaque_seekable_char_input_return() {
    fn stream() -> impl SeekableCharInput {
        CharStream::new()
    }
    transfer(&mut stream());
}

#[test]
fn test_unsized_base_trait_automatically_satisfies_bound() {
    let mut stream = CharStream::new();
    let stream: &mut dyn SeekableInput<Item = char, Unit = char> = &mut stream;
    transfer(stream);
}

#[test]
fn test_trait_object_preserves_wrapper_seek_capability() {
    let mut stream: Box<dyn SeekableCharInput> = Box::new(CountingInput::new(CharStream::new()));
    transfer(stream.as_mut());
}
