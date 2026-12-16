// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io;

use crate::Output;
use crate::Seekable;

/// Adapts an owned boxed output, including a boxed output trait object.
///
/// # Type Parameters
///
/// - `O`: The boxed output type, which may be unsized.
///
/// # Examples
///
/// ```
/// use qubit_io::BoxOutput;
/// use qubit_io::Output;
///
/// let mut output = BoxOutput::new(Box::new(Vec::new()));
/// output.write_fully(b"hello").unwrap();
/// assert_eq!(output.into_inner().as_slice(), b"hello");
/// ```
#[must_use]
#[repr(transparent)]
pub struct BoxOutput<O>
where
    O: Output + ?Sized,
{
    /// Owned output being adapted.
    inner: Box<O>,
}

impl<O> BoxOutput<O>
where
    O: Output + ?Sized,
{
    /// Creates an output adapter around `inner`.
    ///
    /// # Parameters
    ///
    /// - `inner`: Boxed output to adapt.
    ///
    /// # Returns
    ///
    /// Returns an adapter that owns `inner`.
    #[inline(always)]
    pub const fn new(inner: Box<O>) -> Self {
        Self { inner }
    }

    /// Returns a shared reference to the boxed output.
    ///
    /// # Returns
    ///
    /// Returns the wrapped output.
    #[inline(always)]
    #[must_use]
    pub fn get_ref(&self) -> &O {
        self.inner.as_ref()
    }

    /// Returns mutable access to the boxed output.
    ///
    /// # Returns
    ///
    /// Returns the wrapped output with mutable access.
    #[inline(always)]
    #[must_use]
    pub fn get_mut(&mut self) -> &mut O {
        self.inner.as_mut()
    }

    /// Consumes this adapter and returns its boxed output.
    ///
    /// # Returns
    ///
    /// Returns the owned boxed output.
    #[inline(always)]
    #[must_use]
    pub fn into_inner(self) -> Box<O> {
        self.inner
    }
}

impl<O> Output for BoxOutput<O>
where
    O: Output + ?Sized,
{
    /// Item type written to the wrapped output.
    type Item = O::Item;

    /// Returns the wrapped output's buffering capability.
    ///
    /// # Returns
    ///
    /// Returns `true` when the wrapped output is buffered.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        self.inner.is_buffered()
    }

    /// Forwards error progress classification to the boxed output.
    ///
    /// # Parameters
    ///
    /// - `error`: Error from the immediately preceding write.
    /// - `requested`: Number of items offered by that write.
    ///
    /// # Returns
    ///
    /// Returns the exact accepted prefix when the wrapped output can establish
    /// it, or `None` when its effects are unknown.
    #[inline(always)]
    fn write_error_progress(&self, error: &io::Error, requested: usize) -> Option<usize> {
        self.inner.write_error_progress(error, requested)
    }

    /// Forwards an unchecked write to the boxed output.
    ///
    /// # Parameters
    ///
    /// - `input`: Source slice.
    /// - `index`: Starting source index.
    /// - `count`: Maximum number of items to write.
    ///
    /// # Returns
    ///
    /// Returns the number of items written.
    ///
    /// # Errors
    ///
    /// Returns an error reported by the wrapped output.
    ///
    /// # Safety
    ///
    /// The range `index..index + count` must be valid for `input`.
    #[inline(always)]
    unsafe fn write_unchecked(&mut self, input: &[Self::Item], index: usize, count: usize) -> io::Result<usize> {
        // SAFETY: The caller's valid-range guarantee is forwarded unchanged.
        unsafe { self.inner.write_unchecked(input, index, count) }
    }

    /// Forwards a checked write to the boxed output.
    ///
    /// # Parameters
    ///
    /// - `input`: Source slice.
    ///
    /// # Returns
    ///
    /// Returns the number of items written.
    ///
    /// # Errors
    ///
    /// Returns an error reported by the wrapped output.
    #[inline(always)]
    fn write(&mut self, input: &[Self::Item]) -> io::Result<usize> {
        self.inner.write(input)
    }

    /// Forwards a vectored write to the boxed output.
    ///
    /// # Parameters
    ///
    /// - `buffers`: Source slices passed to the boxed output.
    ///
    /// # Returns
    ///
    /// Returns the number of items actually written, which may be less than
    /// the total length of the slices.
    ///
    /// # Errors
    ///
    /// Returns an error reported by the boxed output. This adapter does not
    /// guarantee that the underlying output uses scatter/gather I/O.
    #[inline(always)]
    fn write_vectored(&mut self, buffers: &[&[Self::Item]]) -> io::Result<usize> {
        self.inner.as_mut().write_vectored(buffers)
    }

    /// Forwards an unchecked complete write to the boxed output.
    ///
    /// # Parameters
    ///
    /// - `input`: Source slice.
    /// - `index`: Starting source index.
    /// - `count`: Number of items to write.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after every requested item is written.
    ///
    /// # Errors
    ///
    /// Returns an error reported by the wrapped output, including premature
    /// write-zero failures.
    ///
    /// # Safety
    ///
    /// The range `index..index + count` must be valid for `input`.
    #[inline(always)]
    unsafe fn write_fully_unchecked(&mut self, input: &[Self::Item], index: usize, count: usize) -> io::Result<()> {
        // SAFETY: The caller's valid-range guarantee is forwarded unchanged.
        unsafe { self.inner.write_fully_unchecked(input, index, count) }
    }

    /// Forwards a complete write to the boxed output.
    ///
    /// # Parameters
    ///
    /// - `input`: Source slice.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after every item is written.
    ///
    /// # Errors
    ///
    /// Returns an error reported by the wrapped output, including premature
    /// write-zero failures.
    #[inline(always)]
    fn write_fully(&mut self, input: &[Self::Item]) -> io::Result<()> {
        self.inner.write_fully(input)
    }

    /// Flushes the boxed output.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after the wrapped output is flushed.
    ///
    /// # Errors
    ///
    /// Returns an error reported while flushing the wrapped output.
    #[inline(always)]
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<O> Seekable for BoxOutput<O>
where
    O: Output + Seekable + ?Sized,
{
    /// Unit used for seek offsets by the wrapped output.
    type Unit = O::Unit;

    /// Forwards a seek to the boxed output.
    ///
    /// # Parameters
    ///
    /// - `position`: Target position passed to the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns the new absolute stream position.
    ///
    /// # Errors
    ///
    /// Returns the seek error reported by the wrapped output.
    #[inline(always)]
    fn seek_to(&mut self, position: std::io::SeekFrom) -> io::Result<u64> {
        self.inner.seek_to(position)
    }
}
