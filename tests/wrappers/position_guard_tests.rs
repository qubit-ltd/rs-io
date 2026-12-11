// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Tests for [`qubit_io::PositionGuard`].

use std::io::Cursor;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Seek;
use std::io::SeekFrom;

use qubit_io::PositionGuard;
use qubit_io::Seekable;

/// Seekable stream that does not implement `std::io::Seek`.
struct SeekableOnly {
    /// Current position maintained by the custom stream.
    position: u64,
}

impl Seekable for SeekableOnly {
    type Unit = u8;

    fn seek_to(&mut self, position: SeekFrom) -> Result<u64, Error> {
        self.position = match position {
            SeekFrom::Start(position) => position,
            SeekFrom::Current(offset) => self
                .position
                .checked_add_signed(offset)
                .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "seek position out of range"))?,
            SeekFrom::End(_) => {
                return Err(Error::new(ErrorKind::Unsupported, "end-relative seeks are unsupported"));
            }
        };
        Ok(self.position)
    }
}

#[test]
fn test_position_guard_accepts_seekable_without_std_seek() {
    let mut stream = SeekableOnly { position: 3 };

    {
        let mut guard = PositionGuard::new(&mut stream).expect("guard should capture position");
        guard
            .inner_mut()
            .seek_to(SeekFrom::Start(8))
            .expect("seek should succeed");
    }

    assert_eq!(3, stream.position);
}

struct PositionFailingSeek;

impl Seek for PositionFailingSeek {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        match position {
            SeekFrom::Current(0) => Err(Error::other("position failed")),
            SeekFrom::Start(position) => Ok(position),
            SeekFrom::Current(_) | SeekFrom::End(_) => Err(Error::new(ErrorKind::Unsupported, "unsupported seek")),
        }
    }
}

struct RestoreFailingSeek {
    position: u64,
    calls: usize,
    panic_on_restore: bool,
}

impl RestoreFailingSeek {
    fn new(position: u64) -> Self {
        Self {
            position,
            calls: 0,
            panic_on_restore: false,
        }
    }
}

impl Seek for RestoreFailingSeek {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.calls += 1;
        match position {
            SeekFrom::Current(0) => Ok(self.position),
            SeekFrom::Start(position) if position == self.position && self.panic_on_restore => {
                panic!("restore panicked");
            }
            SeekFrom::Start(position) if position == self.position => Err(Error::other("restore failed")),
            SeekFrom::Start(position) => {
                self.position = position;
                Ok(position)
            }
            SeekFrom::Current(_) | SeekFrom::End(_) => Err(Error::new(ErrorKind::Unsupported, "unsupported seek")),
        }
    }
}

#[test]
fn test_position_guard_restores_on_drop() {
    let mut cursor = Cursor::new(b"abcdef".to_vec());
    cursor.seek(SeekFrom::Start(2)).expect("initial seek should succeed");

    {
        let mut guard = PositionGuard::new(&mut cursor).expect("guard should capture position");
        assert_eq!(2, guard.position());
        guard
            .inner_mut()
            .seek(SeekFrom::Start(5))
            .expect("seek through guard should succeed");
    }

    assert_eq!(
        2,
        cursor.stream_position().expect("drop should restore original position")
    );
}

#[test]
fn test_position_guard_restore_restores_immediately() {
    let mut cursor = Cursor::new(b"abcdef".to_vec());
    cursor.seek(SeekFrom::Start(1)).expect("initial seek should succeed");
    let mut guard = PositionGuard::new(&mut cursor).expect("guard should capture position");

    guard
        .inner_mut()
        .seek(SeekFrom::Start(4))
        .expect("seek through guard should succeed");
    guard.restore().expect("restore should succeed");

    assert_eq!(
        1,
        guard
            .inner_mut()
            .stream_position()
            .expect("position should be restored")
    );
}

#[test]
fn test_position_guard_dismiss_skips_drop_restore() {
    let mut cursor = Cursor::new(b"abcdef".to_vec());
    cursor.seek(SeekFrom::Start(1)).expect("initial seek should succeed");

    {
        let mut guard = PositionGuard::new(&mut cursor).expect("guard should capture position");
        guard
            .inner_mut()
            .seek(SeekFrom::Start(4))
            .expect("seek through guard should succeed");
        guard.dismiss();
    }

    assert_eq!(4, cursor.stream_position().expect("dismissed guard should not restore"));
}

#[test]
fn test_position_guard_returns_position_error() {
    let mut stream = PositionFailingSeek;

    let error = match PositionGuard::new(&mut stream) {
        Ok(_) => panic!("position error should be returned"),
        Err(error) => error,
    };

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!("position failed", error.to_string());
}

#[test]
fn test_position_guard_restore_returns_restore_error() {
    let mut stream = RestoreFailingSeek::new(2);
    let mut guard = PositionGuard::new(&mut stream).expect("guard should capture position");

    let error = guard.restore().expect_err("restore error should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!("restore failed", error.to_string());
}

#[test]
fn test_position_guard_drop_ignores_restore_error() {
    let mut stream = RestoreFailingSeek::new(2);

    {
        let _guard = PositionGuard::new(&mut stream).expect("guard should capture position");
    }

    assert_eq!(2, stream.calls, "creation and drop should each seek once");
}

#[test]
fn test_position_guard_drop_panics_during_normal_exit() {
    let mut stream = RestoreFailingSeek::new(2);
    stream.panic_on_restore = true;
    let guard = PositionGuard::new(&mut stream).expect("guard should capture position");

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(guard)));

    assert!(result.is_err(), "drop-time panic should unwind");
}

#[test]
fn test_position_guard_restore_propagates_panic() {
    let mut stream = RestoreFailingSeek::new(2);
    stream.panic_on_restore = true;
    let mut guard = PositionGuard::new(&mut stream).expect("guard should capture position");

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| guard.restore()));

    assert!(result.is_err(), "explicit restore should propagate panic");
    guard.dismiss();
}
