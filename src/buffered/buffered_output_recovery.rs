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
/// Before consuming a reported prefix, the output validates the current
/// request's progress on both the primary route and any top-level mirror
/// route. If either route reports an invalid count, that failed drain step
/// consumes zero items and its error is normalized to `InvalidData` with
/// `AtLeast(previously_confirmed)` progress. The retained window is unchanged,
/// and the original structured diagnostic remains available in the error.
/// When both route counts are valid, a primary `Exact` prefix may be consumed
/// even if a nested cause is indeterminate; acceptance at this layer does not
/// establish what an older, lower-layer window did.
///
/// `Pending` contains items not reported as written only when the complete
/// structured transfer error, including nested drain and mirror causes, is
/// determinate. A valid primary `Exact` count identifies the confirmed prefix
/// only after both routes have been validated. `Indeterminate` can retain a
/// window whose accepted amount is known at this layer while a nested layer's
/// prior window or effects remain uncertain. For example, an outer
/// `Drain/Exact(0)` can wrap an inner failure after the terminal accepted `a`
/// and may have accepted `b`; the outer `de` window and inner `bc` window are
/// both `Indeterminate`. Replaying `bc` could duplicate `b`, while writing
/// `de` before reconciling the old inner window could violate stream order.
/// Reconcile external effects before replaying either suffix.
///
/// By contrast, if the inner drain confirms `a` and then receives `Ok(0)`, the
/// wrapper reports `WriteZero/Exact(1)` and retains `Pending(bc)`. An outer
/// drain that then reports determinate `Drain/Exact(0)` retains its separate
/// `Pending(de)` window; process the older inner `bc` suffix before `de`. The
/// wrapper converts `Ok(0)` to `WriteZero` when a nonempty buffered drain or
/// `write_fully` still requires progress. This wrapper-generated error records
/// the progress already confirmed for that operation. A suffix already in the
/// buffer remains pending, while uncached caller input remains caller-owned.
/// A large single `write` delegated directly to the inner output instead
/// passes through `Ok(0)`. A directly returned `WriteZero` retains its error
/// kind when its progress reports are valid, independently of recovery status;
/// recovery is `Pending` only when the complete structured cause is
/// determinate, and is otherwise `Indeterminate`, including when an exact
/// outer count wraps an indeterminate nested cause. Progress counts belong to
/// their individual transfer operations and must not be combined across
/// nested layers. Determinacy follows `Drain` and `Mirror` causes recursively;
/// `RecoveryRequired` is indeterminate, while `Io` and `Flush` leaves are
/// classified by their own progress.
///
/// For synchronous buffered output, `Indeterminate` may result when an
/// underlying write, flush, position query, or seek unwinds; a write reports
/// uncertain progress or an impossible count; or its complete structured
/// cause, including nested drain and mirror causes, is not determinate. Thus,
/// a valid exact outer report can still accompany an indeterminate older
/// window. The call may have produced external effects that cannot be matched
/// to the retained buffer. A normally returned final flush, position query,
/// or seek error does not itself change
/// this status, though an ordinary seek first drains pending items.
/// `Current(0)` queries position without draining. Use `into_parts()` and
/// reconcile external effects before deciding whether any retained items can be
/// replayed, even when the buffer is empty.
///
/// In asynchronous output, an ordinary poll error is classified from its
/// structured progress and causes: a determinate error can leave `Pending`,
/// while an uncertain error leaves `Indeterminate`. Async output does not use
/// the synchronous unwind latch. A caught inner I/O panic also does not latch
/// poisoning, but may have occurred after external effects; reconcile them
/// before replay regardless of the returned recovery window.
///
/// In the nested `abc` then `de` example above, the indeterminate `bc` window
/// risks duplicating `b` if replayed, and replaying `de` first risks violating
/// stream order. In the determinate contrast, the retained windows are
/// `Pending(bc)` after `WriteZero/Exact(1)` and `Pending(de)` after
/// `Drain/Exact(0)`; write the older inner suffix `bc` before the outer suffix
/// `de`.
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
    /// Both the primary and any top-level mirror count must be valid for the
    /// current request before a valid in-range primary exact count identifies
    /// a confirmed prefix. If either route is invalid, the failed step consumes
    /// zero, a drain error is normalized to `InvalidData` with
    /// `AtLeast(previously_confirmed)` progress, the window is retained, and
    /// the original structured diagnostic is preserved. After valid route
    /// checks, the primary prefix may be consumed even if a nested cause is
    /// indeterminate. The retained suffix is replayable only if every nested
    /// drain or mirror cause is also
    /// determinate; an exact outer count does not resolve an indeterminate
    /// nested cause. For example, an outer `Drain/Exact(0)` can
    /// wrap an inner failure after the terminal accepted `a` and may have
    /// accepted `b`; the outer `de` window and inner `bc` window are both
    /// `Indeterminate`. The outer layer knows its request accepted nothing, but
    /// this does not resolve the inner layer's earlier window or effects.
    /// Replaying `bc` could duplicate `b`. By contrast, a determinate
    /// `WriteZero/Exact(1)` leaves `Pending(bc)` as the known unsent suffix,
    /// and a determinate outer `Drain/Exact(0)` can leave a separate
    /// `Pending(de)`; process `bc` before `de`. The contained buffer remains in
    /// logical write order and may be retried, subject to any direct changes
    /// made through `inner_mut`.
    Pending(
        #[doc = "The retained items in logical write order after both the primary and any top-level mirror progress have been validated and a confirmed prefix identified; retry only when the complete structured transfer error is determinate, and account for direct changes made through `inner_mut`."]
         Buffer<T>,
    ),
    /// Items retained when a write, its nested structured cause, or an
    /// underlying I/O outcome leaves delivery or lower-layer effects
    /// indeterminate, including an exact outer count that contains an
    /// indeterminate nested cause. This layer's accepted amount may still be
    /// known when the nested layer's earlier window or effects remain
    /// uncertain.
    ///
    /// For example, an outer `Drain/Exact(0)` can wrap an inner failure after
    /// the terminal accepted `a` and may have accepted `b`; the outer `de`
    /// window and inner `bc` window are both `Indeterminate`. The outer layer
    /// knows its own request accepted nothing, but this does not resolve the
    /// inner layer's earlier window or effects. Replaying `bc` could duplicate
    /// `b`. An empty buffer also does not prove that the call had no effects.
    /// Use `into_parts()` and reconcile external effects before deciding
    /// whether replay is safe.
    Indeterminate(
        #[doc = "The retained items in logical write order whose delivery or nested-layer effects are unresolved after an indeterminate write or cause, underlying I/O unwind, or impossible write count; replay may duplicate output and requires external-effect reconciliation, even when this layer's accepted amount is known or the buffer is empty."]
         Buffer<T>,
    ),
}
