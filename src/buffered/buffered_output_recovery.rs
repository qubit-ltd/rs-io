// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use crate::Buffer;

/// Describes the recovery status of items retained by a synchronous buffered
/// output.
///
/// `Pending` contains items not reported as written when every inner write
/// returned a determinate result. An underlying `Ok(0)` while draining buffered
/// items or while `write_fully` still needs progress is converted by the
/// wrapper to `WriteZero` after recording zero progress. A suffix already in
/// the buffer remains pending; a large `write_fully` request sent directly to
/// the inner output remains owned by the caller. A large single `write`
/// delegated directly to the inner output instead passes through `Ok(0)`. An
/// underlying call that directly returns an error with kind `WriteZero` is
/// passed through. Recovery is `Pending` only when the output implementation
/// explicitly reports an exact accepted prefix through
/// the structured progress attached to a failed write; otherwise it is
/// `Indeterminate`, like any other error with unknown effects.
///
/// `Indeterminate` means an underlying write, flush, position query, or seek
/// unwound; a write returned an error without reporting its exact accepted
/// prefix; or a write reported an impossible count. The call may have produced
/// external effects that cannot be matched to the retained buffer. A normally
/// returned flush, position query, or seek error does not itself change this
/// status, though an ordinary seek first drains pending items. `Current(0)`
/// queries position without draining. Use `into_parts()` and reconcile external
/// effects before deciding whether any retained items can be replayed, even
/// when the buffer is empty.
///
/// # Type Parameters
///
/// - `T`: Cloneable item type retained by the recovery buffer.
///
/// # Examples
///
/// ```
/// use qubit_io::{BufferedOutput, BufferedOutputRecovery};
/// use std::io::Cursor;
///
/// let mut output = BufferedOutput::with_capacity(Cursor::new(Vec::new()), 8);
/// output.write_fully(b"pending")?;
/// let (inner, recovery) = output.into_parts();
/// match recovery {
///     BufferedOutputRecovery::Pending(buffer) => assert_eq!(buffer.readable(), b"pending"),
///     BufferedOutputRecovery::Indeterminate(_) => unreachable!(),
/// }
/// drop(inner);
/// # Ok::<(), qubit_io::TransferError>(())
/// ```
#[must_use]
#[derive(Debug)]
pub enum BufferedOutputRecovery<T>
where
    T: Clone + Default,
{
    /// Items not reported as written when every inner write outcome established
    /// the completed progress.
    ///
    /// The contained buffer remains in logical write order and may be retried,
    /// subject to any direct changes made through `inner_mut`.
    Pending(
        #[doc = "The retained items in logical write order; they may be retried after accounting for direct changes made through `inner_mut`."]
         Buffer<T>,
    ),
    /// Items retained after an underlying I/O call unwound, a write returned
    /// an error without exact accepted-prefix information, or a write
    /// reported an impossible count.
    ///
    /// The underlying call may have committed an unknown prefix, so replaying
    /// the buffer could duplicate output. An empty buffer does not prove that
    /// the call had no effects. Use `into_parts()` and reconcile external
    /// effects before deciding whether replay is safe.
    Indeterminate(
        #[doc = "The retained items whose committed prefix is unknown after an underlying I/O unwind, an unclassified write error, or impossible write count; replay may duplicate output."]
         Buffer<T>,
    ),
}
