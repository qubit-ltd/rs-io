// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use crate::ByteInput;

/// Capability required to expose a byte input as a standard [`std::io::Read`].
///
/// The standard trait reports errors without a byte count. [`StdRead`] uses
/// this capability to return a confirmed positive prefix first and defer its
/// structured error to the next non-empty read or to `into_parts`.
///
/// # Examples
///
/// A function can offer an exact-progress input through the standard reader
/// interface without knowing its concrete type:
///
/// ```
/// use std::io::Read;
///
/// use qubit_io::ExactReadProgress;
/// use qubit_io::StdRead;
///
/// fn read_first_byte(input: impl ExactReadProgress) -> std::io::Result<u8> {
///     let mut reader = StdRead::new(input);
///     let mut byte = [0];
///     reader.read_exact(&mut byte)?;
///     Ok(byte[0])
/// }
/// ```
///
/// # Safety
///
/// For every failed [`Input::read`] and [`Input::read_vectored`] operation,
/// implementors must report `TransferProgress::Exact(n)` where `n` does not
/// exceed the request and exactly the first `n` bytes in the destination were
/// initialized with data from that operation. The input must not have consumed
/// any additional bytes beyond that prefix. This guarantee lets [`StdRead`]
/// surface `n` through `Read::read` before reporting the deferred error.
///
/// [`Input::read`]: crate::Input::read
/// [`Input::read_vectored`]: crate::Input::read_vectored
/// [`StdRead`]: crate::StdRead
pub unsafe trait ExactReadProgress: ByteInput {
    // empty
}
