// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use crate::Buffer;

/// Describes the recovery status of items retained by a buffered output.
/// The state distinction applies to both synchronous and asynchronous buffered
/// outputs; the unwind and panic behavior differs by implementation.
///
/// `Pending` contains items not reported as written when every inner write
/// returned a determinate result. A valid in-range `Exact` count identifies
/// the confirmed prefix, but a retained suffix is `Pending` only when the
/// complete structured transfer error, including nested drain and mirror
/// causes, is determinate. An exact outer count can contain an indeterminate
/// nested cause: in a two-layer example the terminal bytes are `ab`, the outer
/// recovery is `Indeterminate(de)`, and the inner recovery is
/// `Indeterminate(bc)`. Reconcile external effects before deciding whether to
/// replay either suffix. By contrast, determinate `WriteZero/Exact(1)` leaves
/// `Pending(bc)` as the known unsent suffix. An underlying `Ok(0)` while
/// draining buffered items or while `write_fully` still needs progress is
/// converted by the
/// wrapper to `WriteZero` after recording zero progress. A suffix already in
/// the buffer remains pending; a large `write_fully` request sent directly to
/// the inner output remains owned by the caller. A large single `write`
/// delegated directly to the inner output instead passes through `Ok(0)`. An
/// underlying call that directly returns an error with kind `WriteZero` is
/// passed through. Recovery is `Pending` only when the output implementation
/// explicitly reports an exact accepted prefix through the structured
/// progress attached to a failed write and the complete structured error is
/// determinate; otherwise it is `Indeterminate`, including when an outer
/// exact count wraps an indeterminate nested cause. Progress counts belong to
/// their individual transfer operations and must not be combined across
/// nested layers. Determinacy follows `Drain` and `Mirror` causes recursively;
/// `RecoveryRequired` is indeterminate, while `Io` and `Flush` leaves are
/// classified by their own progress.
///
/// For synchronous buffered output, `Indeterminate` means an underlying
/// write, flush, position query, or seek unwound; a write returned an error
/// without reporting its exact accepted prefix; or a write reported an
/// impossible count. The call may have produced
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
    /// the completed progress and the complete structured transfer error is
    /// determinate.
    ///
    /// A valid in-range exact count identifies the confirmed prefix. The
    /// retained suffix is replayable only if every nested drain or mirror
    /// cause is also determinate; an exact outer count does not resolve an
    /// indeterminate nested cause. For example, terminal bytes `ab` can
    /// coexist with outer `Indeterminate(de)` and inner `Indeterminate(bc)`;
    /// reconcile external effects before deciding whether to replay. A
    /// determinate `WriteZero/Exact(1)` instead leaves `Pending(bc)` as the
    /// known unsent suffix. The contained buffer remains in logical write
    /// order and may be retried, subject to any direct changes made through
    /// `inner_mut`.
    Pending(
        #[doc = "The retained items in logical write order after a valid confirmed prefix; retry only when the complete structured transfer error is determinate, and account for direct changes made through `inner_mut`."]
         Buffer<T>,
    ),
    /// Items retained when a write, its nested structured cause, or an
    /// underlying I/O outcome leaves the committed prefix indeterminate,
    /// including an exact outer count that contains an indeterminate nested
    /// cause.
    ///
    /// For example, terminal bytes `ab` can leave outer `Indeterminate(de)`
    /// and inner `Indeterminate(bc)` even though the outer request reports
    /// `Exact(0)`. The underlying call may have committed an unknown prefix, so
    /// replaying either retained suffix could duplicate output. An empty buffer
    /// does not prove that the call had no effects. Use `into_parts()` and
    /// reconcile external effects before deciding whether replay is safe.
    Indeterminate(
        #[doc = "The retained items whose committed prefix is unknown after an indeterminate write or nested cause, underlying I/O unwind, or impossible write count; replay may duplicate output and requires external-effect reconciliation."]
         Buffer<T>,
    ),
}
