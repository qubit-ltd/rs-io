// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io::SeekFrom;

use crate::SeekError;

/// Minimal seek interface measured in stream items.
///
/// Unlike [`std::io::Seek`], which measures positions and offsets in bytes,
/// `Seekable` measures them in units of [`Self::Unit`]. For byte streams,
/// set `Unit = u8`; offsets passed through [`SeekFrom`] then count units
/// rather than bytes.
///
/// The return value of [`Seekable::seek_to`] is the new absolute position from
/// the start of the stream, in items.
///
/// # Byte- and item-oriented seeking
///
/// [`Seekable::seek_to`] expresses positions in `Self::Unit`, while
/// [`std::io::Seek::seek`] always expresses positions in bytes. In generic code
/// where both traits are implemented for the same value, fully qualified syntax
/// can make the selected unit semantics explicit:
///
/// ```
/// use std::io::{
///     Seek,
///     SeekFrom,
/// };
///
/// use qubit_io::{SeekError, Seekable};
///
/// fn seek_items<T>(stream: &mut T, position: SeekFrom) -> Result<u64, SeekError>
/// where
///     T: Seekable + Seek,
/// {
///     <T as Seekable>::seek_to(stream, position)
/// }
///
/// fn seek_bytes<T>(stream: &mut T, position: SeekFrom) -> std::io::Result<u64>
/// where
///     T: Seekable + Seek,
/// {
///     Seek::seek(stream, position)
/// }
/// ```
///
/// A standard-library byte stream can use the blanket implementation:
///
/// ```
/// use std::io::SeekFrom;
///
/// use qubit_io::Seekable;
///
/// let mut stream = std::io::Cursor::new(b"hello".to_vec());
/// assert_eq!(Seekable::seek_to(&mut stream, SeekFrom::Start(2)).unwrap(), 2);
/// ```
///
/// # Coherence note
///
/// The standard I/O integration maps [`std::io::Seek`] to `Unit = u8` for
/// binary compatibility. If a concrete type already implements `Seek`, it
/// already has an implicit `Seekable<Unit = u8>` impl from this blanket, so
/// another `Seekable` impl for that same `Self` would be a coherence conflict.
///
/// The conflict is attached to `Self`: the blanket impl already covers the
/// type, and choosing a different associated `Unit` does not remove that
/// overlap. For example, this is rejected by the compiler:
///
/// ```rust,compile_fail,E0119
/// use std::io::{Result, Seek, SeekFrom};
///
/// use qubit_io::Seekable;
///
/// struct LegacyStream;
///
/// impl Seek for LegacyStream {
///     fn seek(&mut self, _pos: SeekFrom) -> std::io::Result<u64> {
///         Ok(0)
///     }
/// }
///
/// impl Seekable for LegacyStream {
///     type Unit = char;
///     fn seek_to(&mut self, _pos: SeekFrom) -> Result<u64, qubit_io::SeekError> {
///         Ok(0)
///     }
/// }
/// ```
///
/// ```text
/// error[E0119]: conflicting implementations of trait `Seekable`
/// for type `LegacyStream`
/// ```
///
/// The stable workaround is to keep byte-positioned seeking on the original
/// type and introduce a wrapper/newtype when another item interpretation is
/// needed: implement `Seekable` for the wrapper with a different `Unit`, and
/// keep `std::io::Seek`/byte semantics on the original type.
pub trait Seekable {
    /// The unit type used to measure seek positions and offsets.
    type Unit;

    /// Seeks to a position in the stream.
    ///
    /// # Parameters
    ///
    /// * `position` - Target position relative to the start, end, or current
    ///   logical position. All offsets are counted in units of [`Self::Unit`].
    ///
    /// # Returns
    ///
    /// The new absolute stream position, in items.
    ///
    /// # Errors
    ///
    /// Returns a [`SeekError`] identifying whether draining pending output, the
    /// primary seek, or the branch seek failed. It retains the structured
    /// transfer cause for a drain failure and the original I/O cause for a
    /// primary or branch failure. [`SeekError::primary_position`] and
    /// [`SeekError::branch_position`] report positions confirmed after the
    /// failure; `None` means that position could not be confirmed.
    fn seek_to(&mut self, position: SeekFrom) -> Result<u64, SeekError>;
}
