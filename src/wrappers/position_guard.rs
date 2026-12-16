// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
use std::io::SeekFrom;

use crate::SeekError;
use crate::Seekable;

/// Guard that restores a seekable stream to its original position.
///
/// `PositionGuard` captures the stream position when it is created and seeks
/// back to that position when the guard is dropped, unless
/// [`PositionGuard::restore`] or [`PositionGuard::dismiss`] has already
/// completed. If restoration returns an ordinary error, `restore()` returns
/// it and drop ignores it because [`Drop::drop`] cannot return a result; a
/// failed drop-time restore is not logged. A panic from the underlying seek is
/// not caught: it propagates from `restore()` and from drop. If drop panics
/// while the thread is already unwinding another panic, Rust aborts the
/// process.
///
/// # Examples
/// ```
/// use std::io::{
///     Cursor,
///     SeekFrom,
/// };
///
/// use qubit_io::PositionGuard;
/// use qubit_io::Seekable;
///
/// let mut stream = Cursor::new(b"abcdef".to_vec());
/// stream.seek_to(SeekFrom::Start(2))?;
///
/// {
///     let mut guard = PositionGuard::new(&mut stream)?;
///     guard.inner_mut().seek_to(SeekFrom::End(0))?;
/// }
///
/// assert_eq!(2, stream.position());
/// # Ok::<(), qubit_io::SeekError>(())
/// ```
///
/// # Type Parameters
///
/// - `'a`: Lifetime of the guarded stream borrow.
/// - `S`: Seekable stream type.
#[must_use = "dropping an unused guard restores the captured position immediately"]
pub struct PositionGuard<'a, S>
where
    S: Seekable + ?Sized,
{
    /// Mutable stream borrow retained by the guard.
    stream: &'a mut S,
    /// Position captured when the guard was created.
    position: u64,
    /// Whether automatic restoration has been disabled.
    done: bool,
}

impl<'a, S> PositionGuard<'a, S>
where
    S: Seekable + ?Sized,
{
    /// Captures the current position of `stream`.
    ///
    /// # Parameters
    /// - `stream`: Seekable stream to guard.
    ///
    /// # Returns
    /// A guard that will restore the captured position on drop.
    ///
    /// # Errors
    /// Returns the error reported by [`Seekable::seek_to`] when the current
    /// position cannot be read.
    #[inline]
    pub fn new(stream: &'a mut S) -> Result<Self, SeekError> {
        let position = stream.seek_to(SeekFrom::Current(0))?;
        Ok(Self {
            stream,
            position,
            done: false,
        })
    }

    /// Returns the captured stream position.
    ///
    /// # Returns
    /// The position captured when this guard was created.
    #[inline(always)]
    #[must_use]
    pub fn position(&self) -> u64 {
        self.position
    }

    /// Returns a mutable reference to the guarded stream.
    ///
    /// # Returns
    /// The guarded stream reference.
    #[inline(always)]
    #[must_use]
    pub fn inner_mut(&mut self) -> &mut S {
        self.stream
    }

    /// Restores the captured position immediately.
    ///
    /// After a successful restore, drop-time restoration is disabled. If
    /// restoring fails, drop will still make a best-effort restore attempt.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after restoring the captured position.
    ///
    /// # Errors
    /// Returns the error reported by [`Seekable::seek_to`] when the stream
    /// cannot seek back to the captured position.
    ///
    /// # Panics
    /// Panics if the underlying [`Seekable::seek_to`] panics. The panic is
    /// propagated, and drop-time restoration remains enabled if it unwinds.
    #[inline]
    pub fn restore(&mut self) -> Result<(), SeekError> {
        self.stream.seek_to(SeekFrom::Start(self.position)).map(|_| {
            self.done = true;
        })
    }

    /// Disables drop-time restoration without moving the stream.
    ///
    /// This is useful when the caller intentionally wants to keep the stream at
    /// its current position.
    #[inline(always)]
    pub fn dismiss(mut self) {
        self.done = true;
    }
}

impl<S> Drop for PositionGuard<'_, S>
where
    S: Seekable + ?Sized,
{
    /// Attempts best-effort restoration when it remains enabled.
    ///
    /// Any seek error is ignored because destructors cannot report it.
    fn drop(&mut self) {
        if !self.done {
            drop(self.stream.seek_to(SeekFrom::Start(self.position)));
        }
    }
}
