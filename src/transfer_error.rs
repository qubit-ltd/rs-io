// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::error::Error;
use std::fmt::Display;
use std::fmt::Formatter;
use std::io;
use std::sync::Arc;

use crate::TransferProgress;

const INTERRUPTED_ERROR_SOURCE_SCAN_BUDGET: usize = 64;

mod close_diagnostic;
mod flush_diagnostic;
mod normalized_io_error;
mod pre_close_diagnostic;
mod transfer_error_cause;
mod transfer_error_path;

use self::close_diagnostic::CloseDiagnostic;
use self::flush_diagnostic::FlushDiagnostic;
use self::pre_close_diagnostic::PreCloseDiagnostic;
use self::transfer_error_cause::TransferErrorCause;
use self::transfer_error_path::TransferErrorPath;

/// Wraps a forbidden asynchronous error with a library-private transparent
/// marker.
///
/// # Parameters
///
/// - `error`: Original asynchronous I/O error to retain.
///
/// # Returns
///
/// An `InvalidData` error whose source preserves the original error.
pub(crate) fn normalized_async_io_error(error: io::Error) -> io::Error {
    normalized_io_error::wrap(error, None)
}

/// Wraps an asynchronous adapter error while retaining its context and source.
///
/// # Parameters
///
/// - `error`: Original asynchronous I/O error to retain.
/// - `message`: Context describing the violated asynchronous I/O contract.
///
/// # Returns
///
/// An `InvalidData` error whose source preserves the original error.
#[cfg(any(feature = "futures-io", feature = "tokio"))]
pub(crate) fn normalized_async_contract_io_error(error: io::Error, message: &'static str) -> io::Error {
    normalized_io_error::wrap(error, Some(message))
}

/// Returns an original I/O error held by the asynchronous normalization marker.
///
/// # Parameters
///
/// - `error`: Error whose immediate payload may be the private marker.
///
/// # Returns
///
/// The original I/O error when `error` carries the marker, or `None` otherwise.
pub(super) fn normalized_io_error_from(error: &io::Error) -> Option<&io::Error> {
    normalized_io_error::original(error)
}

/// An I/O failure together with confirmed transfer and recovery information.
///
/// Errors preserve the current operation's confirmed prefix. Nested drain
/// failures identify work performed before a new operation began, mirror
/// failures retain both stream causes, and recovery-required failures prevent
/// callers from assuming that a known prefix alone makes retry safe.
///
/// # Examples
///
/// ```
/// use std::io::Error;
/// use std::io::ErrorKind;
///
/// use qubit_io::TransferError;
/// use qubit_io::TransferProgress;
///
/// let failure = TransferError::from_io(
///     Error::new(ErrorKind::PermissionDenied, "device rejected output"),
///     TransferProgress::Exact(2),
/// );
/// assert_eq!(failure.progress(), TransferProgress::Exact(2));
/// assert_eq!(failure.kind(), ErrorKind::PermissionDenied);
/// assert_eq!(failure.raw_io_error().unwrap().kind(), ErrorKind::PermissionDenied);
/// ```
#[derive(Debug)]
pub enum TransferError {
    /// A direct read or write failure.
    Io {
        /// The underlying I/O failure.
        cause: io::Error,
        /// The confirmed prefix transferred by this operation.
        progress: TransferProgress,
    },
    /// Failure while delivering previously buffered data.
    Drain {
        /// The underlying transfer failure.
        cause: Box<TransferError>,
        /// The confirmed prefix transferred by this drain operation.
        progress: TransferProgress,
    },
    /// Failure while flushing a stream after the caller's data was accepted.
    Flush {
        /// The underlying flush failure.
        cause: io::Error,
        /// The confirmed prefix delivered before flushing failed.
        progress: TransferProgress,
    },
    /// Failure in either or both sides of a mirrored transfer.
    #[non_exhaustive]
    Mirror {
        /// The primary stream failure, when that stream failed.
        primary: Option<Box<TransferError>>,
        /// The mirrored stream failure, when that stream failed.
        branch: Option<Box<TransferError>>,
        /// The confirmed prefix transferred by the primary stream.
        progress: TransferProgress,
        /// The confirmed prefix transferred by the mirrored stream.
        mirrored: TransferProgress,
    },
    /// A previous failure requires reconciliation before another transfer.
    ///
    /// The rejected transfer itself always has zero progress. Its original
    /// failure, including any progress made by that earlier operation, remains
    /// available through `cause`.
    RecoveryRequired {
        /// The original failure that explains the unresolved stream state.
        cause: Arc<TransferError>,
        /// Progress confirmed by the current operation, usually zero.
        progress: TransferProgress,
    },
}

/// A transfer result that preserves failure progress.
///
/// # Type Parameters
///
/// - `T`: Value returned when the transfer succeeds.
///
/// # Examples
///
/// ```
/// use qubit_io::TransferError;
/// use qubit_io::TransferProgress;
/// use qubit_io::TransferResult;
///
/// fn send_two() -> TransferResult<usize> {
///     Err(TransferError::from_io(
///         std::io::Error::other("device unavailable"),
///         TransferProgress::Exact(1),
///     ))
/// }
///
/// let error = send_two().unwrap_err();
/// assert_eq!(error.progress(), TransferProgress::Exact(1));
/// ```
pub type TransferResult<T> = Result<T, TransferError>;

impl TransferError {
    /// Takes ownership of an error tree and returns its shared view and owner.
    ///
    /// # Parameters
    ///
    /// - `error`: Shared original error retained by recovery state.
    ///
    /// # Returns
    ///
    /// A structurally equivalent view and an owner retaining the original
    /// error tree. Each I/O leaf in the view resolves to its matching original
    /// leaf through the shared owner.
    pub(crate) fn into_shared_cause(error: Self) -> (Self, Arc<Self>) {
        let root = Arc::new(error);
        let view = Self::shared_view_inner(&root, root.as_ref(), &mut Vec::new());
        (view, root)
    }

    /// Rebuilds a nested error while linking each I/O leaf to the shared root.
    ///
    /// # Parameters
    ///
    /// - `root`: Shared owner of the original error cause.
    /// - `error`: Error structure whose progress and nesting are preserved.
    ///
    /// # Returns
    ///
    /// A structurally equivalent error view linked to `root`.
    fn shared_view_inner(root: &Arc<Self>, error: &Self, path: &mut Vec<TransferErrorPath>) -> Self {
        match error {
            Self::Io { cause, progress } => Self::from_shared_leaf(root, path, cause.kind(), *progress),
            Self::Drain { cause, progress } => {
                path.push(TransferErrorPath::Drain);
                let view = Self::shared_view_inner(root, cause, path);
                path.pop();
                Self::drain(view, *progress)
            }
            Self::Flush { cause, progress } => Self::flush(
                io::Error::new(
                    cause.kind(),
                    TransferErrorCause {
                        cause: Arc::clone(root),
                        path: path.clone(),
                    },
                ),
                *progress,
            ),
            Self::Mirror {
                primary,
                branch,
                progress,
                mirrored,
            } => Self::Mirror {
                primary: primary.as_deref().map(|cause| {
                    path.push(TransferErrorPath::MirrorPrimary);
                    let view = Self::shared_view_inner(root, cause, path);
                    path.pop();
                    Box::new(view)
                }),
                branch: branch.as_deref().map(|cause| {
                    path.push(TransferErrorPath::MirrorBranch);
                    let view = Self::shared_view_inner(root, cause, path);
                    path.pop();
                    Box::new(view)
                }),
                progress: *progress,
                mirrored: *mirrored,
            },
            Self::RecoveryRequired { cause, progress } => {
                path.push(TransferErrorPath::RecoveryRequired);
                let view = Self::shared_view_inner(root, cause, path);
                path.pop();
                Self::RecoveryRequired {
                    cause: Arc::new(view),
                    progress: *progress,
                }
            }
        }
    }

    /// Builds a view leaf whose source and raw error resolve to the original
    /// I/O node selected by `path` in `root`.
    ///
    /// # Parameters
    ///
    /// - `root`: Shared owner of the original structured error.
    /// - `path`: Route from the root to the original I/O leaf.
    /// - `kind`: I/O kind reported by the view leaf.
    /// - `progress`: Confirmed progress reported by the view leaf.
    ///
    /// # Returns
    ///
    /// An I/O error view linked to its matching original leaf.
    fn from_shared_leaf(
        root: &Arc<Self>,
        path: &[TransferErrorPath],
        kind: io::ErrorKind,
        progress: TransferProgress,
    ) -> Self {
        Self::from_io(
            io::Error::new(
                kind,
                TransferErrorCause {
                    cause: Arc::clone(root),
                    path: path.to_vec(),
                },
            ),
            progress,
        )
    }

    /// Reports a shared structured transfer cause through the I/O source
    /// chain while assigning progress to the new operation.
    ///
    /// # Parameters
    ///
    /// - `cause`: Shared earlier transfer failure to expose through the source
    ///   chain.
    /// - `progress`: Confirmed prefix for the new operation.
    ///
    /// # Returns
    ///
    /// An I/O transfer error retaining the shared failure as its cause.
    #[must_use]
    #[inline]
    pub(crate) fn from_shared_cause(cause: Arc<Self>, progress: TransferProgress) -> Self {
        let kind = cause.kind();
        Self::from_shared_cause_with_kind(cause, kind, progress)
    }

    /// Reports a shared structured transfer cause with an explicit I/O kind
    /// and progress while retaining the original error in the source chain.
    ///
    /// # Parameters
    ///
    /// - `cause`: Shared earlier transfer failure to expose through the source
    ///   chain.
    /// - `kind`: I/O kind reported by the new reason view.
    /// - `progress`: Confirmed prefix for the new operation.
    ///
    /// # Returns
    ///
    /// An I/O transfer error retaining the shared failure as its cause.
    #[must_use]
    #[inline]
    pub(crate) fn from_shared_cause_with_kind(
        cause: Arc<Self>,
        kind: io::ErrorKind,
        progress: TransferProgress,
    ) -> Self {
        Self::from_io(
            io::Error::new(
                kind,
                TransferErrorCause {
                    cause,
                    path: Vec::new(),
                },
            ),
            progress,
        )
    }

    /// Creates a reason view with a normalized I/O kind while retaining the
    /// original structured error in the source chain.
    ///
    /// # Parameters
    ///
    /// - `cause`: Shared owner of the original structured error.
    /// - `kind`: I/O kind reported by the new reason view.
    ///
    /// # Returns
    ///
    /// An I/O transfer error with zero reason progress and a source link to
    /// the original structured error. The caller assigns operation progress
    /// on its outer transfer error.
    pub(crate) fn shared_reason_view(cause: Arc<Self>, kind: io::ErrorKind) -> Self {
        Self::from_shared_cause_with_kind(cause, kind, TransferProgress::Exact(0))
    }

    /// Wraps a close-stage failure with the preceding delivered drain amount.
    ///
    /// # Parameters
    ///
    /// - `delivered`: Confirmed amount delivered before close was attempted.
    /// - `cause`: Original error returned by the close operation.
    ///
    /// # Returns
    ///
    /// A zero-progress error carrying a private typed close diagnostic when
    /// close itself failed. For a pre-close drain failure, the pre-close
    /// marker is retained; nonzero local delivery is nested as a `Drain` stage
    /// so each buffer layer keeps its own count.
    #[allow(dead_code)] // The async close implementation consumes this in T4.
    pub(crate) fn close_failure(delivered: TransferProgress, cause: Self) -> Self {
        let recovery_required = matches!(cause, Self::RecoveryRequired { .. });
        if cause.is_pre_close_failure() {
            let cause = match delivered {
                TransferProgress::Exact(0) => cause,
                _ => Self::drain(cause, delivered),
            };
            let diagnostic = Self::pre_close_failure(cause);
            return if recovery_required {
                Self::recovery_required(Arc::new(diagnostic))
            } else {
                diagnostic
            };
        }
        let kind = cause.kind();
        Self::from_io(
            io::Error::new(
                kind,
                CloseDiagnostic {
                    delivered,
                    cause: Box::new(cause),
                },
            ),
            TransferProgress::Exact(0),
        )
    }

    /// Restores per-buffer close counts recorded by a named close operation.
    ///
    /// # Parameters
    ///
    /// - `deliveries`: Confirmed counts for buffering layers from outermost to
    ///   innermost.
    pub(crate) fn restore_close_buffer_deliveries(&mut self, deliveries: &[usize]) {
        /// Restores one close diagnostic and its nested cause recursively.
        ///
        /// # Parameters
        ///
        /// - `error`: Error node to update.
        /// - `deliveries`: Confirmed counts for buffer layers.
        /// - `index`: Next count to restore.
        fn restore(error: &mut TransferError, deliveries: &[usize], index: &mut usize) {
            match error {
                TransferError::Io { cause, .. } | TransferError::Flush { cause, .. } => {
                    if let Some(diagnostic) =
                        diagnostic_io_source_mut(cause).and_then(|source| source.downcast_mut::<CloseDiagnostic>())
                    {
                        if let Some(delivered) = deliveries.get(*index) {
                            let restored = match diagnostic.delivered {
                                TransferProgress::Exact(current) if current > *delivered => {
                                    TransferProgress::Exact(current)
                                }
                                TransferProgress::AtLeast(current) if current >= *delivered => {
                                    TransferProgress::AtLeast(current)
                                }
                                TransferProgress::AtLeast(_) => TransferProgress::AtLeast(*delivered),
                                TransferProgress::Exact(_) => TransferProgress::Exact(*delivered),
                            };
                            diagnostic.set_delivered(restored);
                            *index += 1;
                        }
                        restore(&mut diagnostic.cause, deliveries, index);
                    }
                }
                TransferError::Drain { cause, .. } => restore(cause, deliveries, index),
                TransferError::RecoveryRequired { .. } | TransferError::Mirror { .. } => {}
            }
        }

        restore(self, deliveries, &mut 0);
    }

    /// Marks a failure that occurred before the wrapped output was closed.
    ///
    /// # Parameters
    ///
    /// - `cause`: Structured error that prevented the close operation.
    ///
    /// # Returns
    ///
    /// A zero-progress error retaining the pre-close failure.
    pub(crate) fn pre_close_failure(cause: Self) -> Self {
        let kind = cause.kind();
        Self::from_io(
            io::Error::new(kind, PreCloseDiagnostic { cause: Box::new(cause) }),
            TransferProgress::Exact(0),
        )
    }

    /// Reports whether this error contains a failure from before close.
    ///
    /// # Returns
    ///
    /// `true` when a nested cause marks a pre-close failure.
    pub(crate) fn is_pre_close_failure(&self) -> bool {
        match self {
            Self::Io { cause, .. } | Self::Flush { cause, .. } => diagnostic_io_source(cause).is_some_and(|source| {
                source.downcast_ref::<PreCloseDiagnostic>().is_some()
                    || source
                        .downcast_ref::<TransferErrorCause>()
                        .is_some_and(|source| source.leaf().is_pre_close_failure())
            }),
            Self::Drain { cause, .. } => cause.is_pre_close_failure(),
            Self::RecoveryRequired { cause, .. } => cause.is_pre_close_failure(),
            Self::Mirror { primary, branch, .. } => {
                primary.as_deref().is_some_and(Self::is_pre_close_failure)
                    || branch.as_deref().is_some_and(Self::is_pre_close_failure)
            }
        }
    }

    /// Wraps an I/O error with the confirmed progress of the failed operation.
    ///
    /// # Parameters
    ///
    /// - `cause`: Underlying I/O failure.
    /// - `progress`: Confirmed prefix transferred by the failed operation.
    ///
    /// # Returns
    ///
    /// An error that retains the original I/O cause and operation progress.
    #[must_use]
    #[inline]
    pub const fn from_io(cause: io::Error, progress: TransferProgress) -> Self {
        Self::Io { cause, progress }
    }

    /// Wraps a failure that occurred while draining earlier accepted data.
    ///
    /// # Parameters
    ///
    /// - `cause`: Earlier structured transfer failure.
    /// - `progress`: Confirmed prefix transferred while draining.
    ///
    /// # Returns
    ///
    /// A drain-stage error whose nested cause retains the earlier transfer
    /// failure.
    #[must_use]
    #[inline]
    pub fn drain(cause: Self, progress: TransferProgress) -> Self {
        Self::Drain {
            cause: Box::new(cause),
            progress,
        }
    }

    /// Wraps a flush failure with data delivered before the flush was
    /// attempted.
    ///
    /// # Parameters
    ///
    /// - `cause`: Underlying flush failure.
    /// - `progress`: Data delivered before the flush was attempted.
    ///
    /// # Returns
    ///
    /// A flush-stage error with the delivered prefix and original flush cause.
    #[must_use]
    #[inline]
    pub const fn flush(cause: io::Error, progress: TransferProgress) -> Self {
        Self::Flush { cause, progress }
    }

    /// Wraps an inner flush failure with progress and overlap metadata.
    ///
    /// # Parameters
    ///
    /// - `cause`: Structured failure returned by the inner flush.
    /// - `progress`: Confirmed progress associated with the failure.
    /// - `overlaps_delivered`: Whether that progress overlaps a drain-hook
    ///   count.
    ///
    /// # Returns
    ///
    /// A flush error retaining the inner failure and overlap state.
    pub(crate) fn flush_with_diagnostic(
        cause: Self,
        progress: TransferProgress,
        overlaps_delivered: bool,
        actual_overlap: bool,
    ) -> Self {
        let kind = cause.kind();
        Self::flush(
            io::Error::new(
                kind,
                FlushDiagnostic {
                    cause: Box::new(cause),
                    overlaps_delivered,
                    actual_overlap,
                },
            ),
            progress,
        )
    }

    /// Returns whether the primary flush progress overlaps a prior drain-hook
    /// count.
    ///
    /// Mirror branch diagnostics do not describe primary-stream accounting.
    pub(crate) fn flush_overlaps_delivered(&self) -> bool {
        match self {
            Self::Io { cause, .. } | Self::Flush { cause, .. } => diagnostic_io_source(cause)
                .and_then(|source| source.downcast_ref::<FlushDiagnostic>())
                .is_some_and(|diagnostic| diagnostic.overlaps_delivered),
            Self::Drain { cause, .. } => cause.flush_overlaps_delivered(),
            Self::RecoveryRequired { cause, .. } => cause.flush_overlaps_delivered(),
            Self::Mirror { primary, .. } => primary.as_deref().is_some_and(Self::flush_overlaps_delivered),
        }
    }

    /// Returns whether the primary flush diagnostic reports overlapping drain
    /// progress.
    ///
    /// Mirror branch diagnostics do not describe primary-stream accounting.
    pub(crate) fn flush_has_actual_overlap(&self) -> bool {
        match self {
            Self::Io { cause, .. } | Self::Flush { cause, .. } => diagnostic_io_source(cause)
                .and_then(|source| source.downcast_ref::<FlushDiagnostic>())
                .is_some_and(|diagnostic| diagnostic.actual_overlap),
            Self::Drain { cause, .. } => cause.flush_has_actual_overlap(),
            Self::RecoveryRequired { cause, .. } => cause.flush_has_actual_overlap(),
            Self::Mirror { primary, .. } => primary.as_deref().is_some_and(Self::flush_has_actual_overlap),
        }
    }

    /// Marks a structured flush failure whose progress overlaps a drain hook.
    pub(crate) fn with_flush_overlap(self) -> Self {
        match self {
            Self::Io { cause, progress } => {
                let kind = cause.kind();
                Self::from_io(
                    io::Error::new(
                        kind,
                        FlushDiagnostic {
                            cause: Box::new(Self::from_io(cause, progress)),
                            overlaps_delivered: true,
                            actual_overlap: true,
                        },
                    ),
                    progress,
                )
            }
            Self::Flush { cause, progress } => {
                let kind = cause.kind();
                Self::flush(
                    io::Error::new(
                        kind,
                        FlushDiagnostic {
                            cause: Box::new(Self::flush(cause, progress)),
                            overlaps_delivered: true,
                            actual_overlap: true,
                        },
                    ),
                    progress,
                )
            }
            Self::Drain { cause, progress } => Self::drain(cause.with_flush_overlap(), progress),
            Self::Mirror {
                primary,
                branch,
                progress,
                mirrored,
            } => Self::Mirror {
                primary: primary.map(|cause| Box::new(cause.with_flush_overlap())),
                branch: branch.map(|cause| Box::new(cause.with_flush_overlap())),
                progress,
                mirrored,
            },
            Self::RecoveryRequired { cause, progress } => {
                let kind = cause.kind();
                Self::from_io(
                    io::Error::new(
                        kind,
                        FlushDiagnostic {
                            cause: Box::new(Self::RecoveryRequired { cause, progress }),
                            overlaps_delivered: true,
                            actual_overlap: true,
                        },
                    ),
                    progress,
                )
            }
        }
    }

    /// Creates a mirrored failure and rejects a failure without either cause.
    ///
    /// Returning an error for an empty cause pair keeps callers from creating
    /// a mirror failure that has no underlying failure to explain it.
    ///
    /// # Parameters
    ///
    /// - `primary`: Failure from the primary stream, when present.
    /// - `branch`: Failure from the mirrored stream, when present.
    /// - `progress`: Confirmed primary-stream prefix.
    /// - `mirrored`: Confirmed mirrored-stream prefix.
    ///
    /// # Errors
    ///
    /// Returns `InvalidInput` when neither stream supplied a failure cause.
    ///
    /// # Returns
    ///
    /// A mirror error retaining both optional causes and each stream's
    /// confirmed progress.
    pub fn mirror(
        primary: Option<Self>,
        branch: Option<Self>,
        progress: TransferProgress,
        mirrored: TransferProgress,
    ) -> Result<Self, io::Error> {
        if primary.is_none() && branch.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a mirrored transfer error requires at least one cause",
            ));
        }
        Ok(Self::Mirror {
            primary: primary.map(Box::new),
            branch: branch.map(Box::new),
            progress,
            mirrored,
        })
    }

    /// Marks a stream as requiring reconciliation before another transfer.
    ///
    /// # Parameters
    ///
    /// - `cause`: Original failure that left the stream state unresolved.
    ///
    /// # Returns
    ///
    /// A recovery-required error retaining the shared original failure.
    #[must_use]
    #[inline]
    pub const fn recovery_required(cause: Arc<Self>) -> Self {
        Self::RecoveryRequired {
            cause,
            progress: TransferProgress::Exact(0),
        }
    }

    /// Returns the confirmed progress carried by this error.
    ///
    /// For a mirror failure, this is the primary stream's progress; use
    /// [`mirrored_progress`](Self::mirrored_progress) for the branch count.
    /// A recovery-required error from the first latched failure reports that
    /// operation's validated progress. Later rejected operations report
    /// `Exact(0)`; inspect [`recovery_cause`](Self::recovery_cause) for the original
    /// failure's progress.
    ///
    /// # Returns
    ///
    /// The primary or direct operation's confirmed prefix, in that operation's
    /// item units.
    #[must_use]
    #[inline]
    pub fn progress(&self) -> TransferProgress {
        match self {
            Self::Io { progress, .. }
            | Self::Drain { progress, .. }
            | Self::Flush { progress, .. }
            | Self::Mirror { progress, .. } => *progress,
            Self::RecoveryRequired { progress, .. } => *progress,
        }
    }

    /// Composes this flush failure with progress reported by a separate drain
    /// hook for the same operation.
    ///
    /// This error's raw progress is measured at its failing flush stage. A
    /// buffered layer may report its local handoff count while retaining the
    /// delegated flush progress in its structured cause; if it made no local
    /// handoff, it may report the delegated progress directly. This method
    /// follows nested overlapping flush diagnostics to the deepest delegated
    /// progress. Otherwise, it adds only independent drain and flush stages
    /// measured in the same item unit. Manual pollers should call it after
    /// `poll_drain_buffer` and `poll_flush`, passing the count confirmed by
    /// that call to `poll_drain_buffer`. It combines only stages those manual
    /// calls actually drove; unlike [`crate::FlushFuture`], it does not drive a
    /// wrapped output's layered drain hook.
    ///
    /// # Parameters
    ///
    /// - `delivered`: Items confirmed by the separate drain hook.
    ///
    /// # Returns
    ///
    /// The combined progress. Overflow preserves the confirmed lower bound as
    /// `AtLeast(usize::MAX)`.
    #[must_use]
    pub fn flush_progress_after_drain(&self, delivered: usize) -> TransferProgress {
        if let Some(progress) = self.flush_delegate_progress() {
            progress
        } else {
            TransferProgress::Exact(delivered)
                .checked_add(self.progress())
                .unwrap_or(TransferProgress::AtLeast(usize::MAX))
        }
    }

    /// Returns progress from a flush delegate diagnostic, when present.
    ///
    /// # Returns
    ///
    /// Returns the delegate's progress when this error retains a flush
    /// diagnostic; otherwise returns `None`.
    fn flush_delegate_progress(&self) -> Option<TransferProgress> {
        let diagnostic = match self {
            Self::Io { cause, .. } | Self::Flush { cause, .. } => {
                diagnostic_io_source(cause).and_then(|source| source.downcast_ref::<FlushDiagnostic>())
            }
            Self::Drain { cause, .. } => return cause.flush_delegate_progress(),
            Self::RecoveryRequired { cause, .. } => return cause.flush_delegate_progress(),
            Self::Mirror { primary, .. } => {
                return primary.as_deref().and_then(Self::flush_delegate_progress);
            }
        }?;
        if !diagnostic.overlaps_delivered {
            return None;
        }
        diagnostic
            .cause
            .flush_delegate_progress()
            .or(Some(diagnostic.cause.progress()))
    }

    /// Adds confirmed progress from earlier successful steps in a batch
    /// operation while retaining this failure's structured cause.
    ///
    /// If the failed step claims progress beyond the request, only the earlier
    /// prefix remains confirmed and the result becomes an `InvalidData` error.
    ///
    /// # Parameters
    ///
    /// - `confirmed_before`: Exact prefix completed before this failed step.
    /// - `requested`: Maximum number of items offered in the failed step.
    ///
    /// # Returns
    ///
    /// The failure with batch-relative progress.
    #[must_use]
    pub(crate) fn with_accumulated_progress(self, confirmed_before: usize, requested: usize) -> Self {
        let step = self.progress();
        let (step_count, step_is_exact) = match step {
            TransferProgress::Exact(count) => (count, true),
            TransferProgress::AtLeast(count) => (count, false),
        };
        let mirrored_step_count = match &self {
            Self::Mirror { mirrored, .. } => match mirrored {
                TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => *count,
            },
            _ => 0,
        };
        if step_count > requested || mirrored_step_count > requested {
            return Self::from_shared_cause_with_kind(
                Arc::new(self),
                io::ErrorKind::InvalidData,
                TransferProgress::AtLeast(confirmed_before),
            );
        }
        let Some(total) = confirmed_before.checked_add(step_count) else {
            return Self::from_shared_cause_with_kind(
                Arc::new(self),
                io::ErrorKind::InvalidData,
                TransferProgress::AtLeast(confirmed_before),
            );
        };
        let progress = if step_is_exact {
            TransferProgress::Exact(total)
        } else {
            TransferProgress::AtLeast(total)
        };
        match self {
            Self::Io { cause, .. } => Self::Io { cause, progress },
            Self::Drain { cause, .. } => Self::Drain { cause, progress },
            Self::Flush { cause, .. } => Self::Flush { cause, progress },
            Self::Mirror {
                primary,
                branch,
                mirrored,
                ..
            } => {
                let mirrored_progress = match mirrored {
                    TransferProgress::Exact(count) => confirmed_before
                        .checked_add(count)
                        .map_or(TransferProgress::AtLeast(confirmed_before), TransferProgress::Exact),
                    TransferProgress::AtLeast(count) => confirmed_before
                        .checked_add(count)
                        .map_or(TransferProgress::AtLeast(confirmed_before), TransferProgress::AtLeast),
                };
                Self::Mirror {
                    primary,
                    branch,
                    progress,
                    mirrored: mirrored_progress,
                }
            }
            Self::RecoveryRequired { cause, .. } => Self::RecoveryRequired { cause, progress },
        }
    }

    /// Returns whether this is an explicitly zero-progress interrupted I/O
    /// error that an aggregate operation may retry.
    #[must_use]
    #[inline]
    pub(crate) fn is_retryable_interrupted(&self) -> bool {
        matches!(
            self,
            Self::Io {
                cause,
                progress: TransferProgress::Exact(0),
            } if cause.kind() == io::ErrorKind::Interrupted && !Self::io_error_requires_recovery(cause)
        )
    }

    /// Returns whether an I/O error's structured payload requires recovery.
    ///
    /// # Parameters
    ///
    /// - `error`: I/O error whose payload and source chain are inspected.
    ///
    /// # Returns
    ///
    /// `true` when the error chain contains a recovery-required transfer error.
    fn io_error_requires_recovery(error: &io::Error) -> bool {
        let mut source = error.get_ref().map(|cause| cause as &(dyn Error + 'static));
        for _ in 0..INTERRUPTED_ERROR_SOURCE_SCAN_BUDGET {
            let Some(cause) = source else {
                return false;
            };
            if cause
                .downcast_ref::<Self>()
                .is_some_and(|error| matches!(error, Self::RecoveryRequired { .. }))
            {
                return true;
            }
            source = cause
                .downcast_ref::<io::Error>()
                .and_then(io::Error::get_ref)
                .map(|cause| cause as &(dyn Error + 'static))
                .or_else(|| cause.source());
        }
        source.is_some()
    }

    /// Returns the I/O error kind of the most relevant underlying cause.
    ///
    /// # Returns
    ///
    /// The direct cause's kind, the nested drain's kind, or the primary mirror
    /// cause's kind. A mirror with only a branch cause reports that branch's
    /// kind.
    #[must_use]
    #[inline]
    pub fn kind(&self) -> io::ErrorKind {
        match self {
            Self::Io { cause, .. } | Self::Flush { cause, .. } => cause.kind(),
            Self::Drain { cause, .. } => cause.kind(),
            Self::Mirror { primary, branch, .. } => primary
                .as_deref()
                .or(branch.as_deref())
                .map_or(io::ErrorKind::Other, Self::kind),
            Self::RecoveryRequired { cause, .. } => cause.kind(),
        }
    }

    /// Returns the original I/O error, searching nested causes in order.
    ///
    /// # Returns
    ///
    /// `Some` contains the first underlying I/O error, preferring the primary
    /// mirror cause; `None` means the error chain contains no raw I/O cause.
    #[must_use]
    #[inline]
    pub fn raw_io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Io { cause, .. } | Self::Flush { cause, .. } => raw_io_error_from(cause),
            Self::Drain { cause, .. } => cause.raw_io_error(),
            Self::Mirror { primary, branch, .. } => primary
                .as_deref()
                .and_then(Self::raw_io_error)
                .or_else(|| branch.as_deref().and_then(Self::raw_io_error)),
            Self::RecoveryRequired { cause, .. } => cause.raw_io_error(),
        }
    }

    /// Returns the mirrored stream's confirmed progress when this is a mirror
    /// error.
    ///
    /// # Returns
    ///
    /// `Some` contains the branch's confirmed prefix for mirror errors; other
    /// variants return `None`.
    #[must_use]
    #[inline]
    pub const fn mirrored_progress(&self) -> Option<TransferProgress> {
        match self {
            Self::Mirror { mirrored, .. } => Some(*mirrored),
            _ => None,
        }
    }

    /// Returns the primary stream cause for a mirror error.
    ///
    /// # Returns
    ///
    /// `Some` contains the primary stream cause for a mirror error; other
    /// variants and mirror errors without a primary cause return `None`.
    #[must_use]
    #[inline]
    pub fn primary_error(&self) -> Option<&Self> {
        match self {
            Self::Mirror { primary, .. } => primary.as_deref(),
            _ => None,
        }
    }

    /// Returns the mirrored stream cause for a mirror error.
    ///
    /// # Returns
    ///
    /// `Some` contains the branch cause for a mirror error; other variants and
    /// mirror errors without a branch cause return `None`.
    #[must_use]
    #[inline]
    pub fn branch_error(&self) -> Option<&Self> {
        match self {
            Self::Mirror { branch, .. } => branch.as_deref(),
            _ => None,
        }
    }

    /// Returns the original failure that requires stream reconciliation.
    ///
    /// # Returns
    ///
    /// `Some` contains the earlier failure for a recovery-required error;
    /// other variants return `None`.
    #[must_use]
    #[inline]
    pub fn recovery_cause(&self) -> Option<&Self> {
        match self {
            Self::RecoveryRequired { cause, .. } => {
                let diagnostic = match cause.as_ref() {
                    Self::Io { cause, .. } | Self::Flush { cause, .. } => {
                        diagnostic_io_source(cause).and_then(|source| source.downcast_ref::<PreCloseDiagnostic>())
                    }
                    _ => None,
                };
                diagnostic
                    .and_then(|diagnostic| pre_close_recovery_cause(&diagnostic.cause))
                    .or(Some(cause.as_ref()))
            }
            _ => None,
        }
    }

    /// Returns the delivered drain progress and close failure retained by an
    /// error that wraps close details in its shared source.
    ///
    /// # Returns
    ///
    /// `Some((progress, cause))` when this error contains a typed close-stage
    /// diagnostic; ordinary drain and flush errors return `None`.
    #[must_use]
    pub fn close_details(&self) -> Option<(TransferProgress, &Self)> {
        match self {
            Self::Drain { cause, .. } => cause.close_details(),
            Self::Io { cause, .. } | Self::Flush { cause, .. } => {
                if diagnostic_io_source(cause)
                    .is_some_and(|source| source.downcast_ref::<PreCloseDiagnostic>().is_some())
                {
                    None
                } else {
                    diagnostic_io_source(cause)
                        .and_then(|source| source.downcast_ref::<CloseDiagnostic>())
                        .map(|details| (details.delivered, details.cause.as_ref()))
                        .or_else(|| {
                            diagnostic_io_source(cause)
                                .and_then(|source| source.downcast_ref::<TransferErrorCause>())
                                .and_then(|source| source.leaf().close_details())
                        })
                }
            }
            Self::RecoveryRequired { cause, .. } => cause.close_details(),
            Self::Mirror { primary, branch, .. } => primary
                .as_deref()
                .and_then(Self::close_details)
                .or_else(|| branch.as_deref().and_then(Self::close_details)),
        }
    }
}

/// Finds the original I/O error nested in a transfer or flush diagnostic.
///
/// # Parameters
///
/// - `cause`: I/O error whose structured source may wrap the original failure.
///
/// # Returns
///
/// The original I/O error when one is available, or `cause` itself otherwise.
fn raw_io_error_from(cause: &io::Error) -> Option<&io::Error> {
    let original = normalized_io_error_from(cause);
    let Some(source) = diagnostic_io_source(cause) else {
        return Some(original.unwrap_or(cause));
    };
    if let Some(diagnostic) = source.downcast_ref::<PreCloseDiagnostic>() {
        return diagnostic.cause.raw_io_error();
    }
    if let Some(diagnostic) = source.downcast_ref::<CloseDiagnostic>() {
        return diagnostic.cause.raw_io_error().or(Some(original.unwrap_or(cause)));
    }
    source
        .downcast_ref::<TransferErrorCause>()
        .and_then(TransferErrorCause::io_error)
        .or_else(|| {
            source
                .downcast_ref::<FlushDiagnostic>()
                .and_then(FlushDiagnostic::raw_io_error)
        })
        .or(Some(original.unwrap_or(cause)))
}

/// Returns the original cause held by a recovery refusal inside a close-stage
/// diagnostic, following only that diagnostic's drain nesting.
///
/// # Parameters
///
/// - `error`: Transfer error whose close-stage diagnostic is inspected.
///
/// # Returns
///
/// The original transfer error when a close-stage recovery refusal is found.
fn pre_close_recovery_cause(error: &TransferError) -> Option<&TransferError> {
    match error {
        TransferError::RecoveryRequired { cause, .. } => {
            let cause = cause.as_ref();
            if direct_pre_close_diagnostic(cause).is_some() {
                pre_close_recovery_cause(cause).or(Some(cause))
            } else {
                Some(cause)
            }
        }
        TransferError::Drain { cause, .. } => pre_close_recovery_cause(cause),
        _ => direct_pre_close_diagnostic(error).and_then(|diagnostic| pre_close_recovery_cause(&diagnostic.cause)),
    }
}

/// Returns a pre-close diagnostic directly wrapped by an I/O or flush error.
///
/// # Parameters
///
/// - `error`: Transfer error to inspect without traversing its nested causes.
///
/// # Returns
///
/// The directly wrapped pre-close diagnostic, if present.
fn direct_pre_close_diagnostic(error: &TransferError) -> Option<&PreCloseDiagnostic> {
    match error {
        TransferError::Io { cause, .. } | TransferError::Flush { cause, .. } => {
            diagnostic_io_source(cause).and_then(|source| source.downcast_ref::<PreCloseDiagnostic>())
        }
        _ => None,
    }
}

/// Returns the immediate error payload used for known private diagnostics.
///
/// A normalized marker is unwrapped by one level only; callers must downcast
/// the result to a library-private diagnostic and must not traverse sources.
///
/// # Parameters
///
/// - `error`: I/O error whose immediate payload is inspected.
///
/// # Returns
///
/// The immediate payload, if the error stores one.
fn diagnostic_io_source(error: &io::Error) -> Option<&(dyn Error + Send + Sync + 'static)> {
    normalized_io_error_from(error)
        .and_then(io::Error::get_ref)
        .or_else(|| error.get_ref())
}

/// Returns the mutable immediate payload used for known private diagnostics.
///
/// # Parameters
///
/// - `error`: I/O error whose immediate payload is inspected and mutably
///   borrowed.
///
/// # Returns
///
/// The immediate payload, if the error stores one.
fn diagnostic_io_source_mut(error: &mut io::Error) -> Option<&mut (dyn Error + Send + Sync + 'static)> {
    normalized_io_error::diagnostic_payload_mut(error)
}

impl Display for TransferError {
    /// Formats the failure stage, confirmed prefix, and underlying cause.
    ///
    /// # Parameters
    ///
    /// - `formatter`: Destination formatter.
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io { cause, progress } => {
                write!(formatter, "I/O failed after {progress}: {cause}")
            }
            Self::Drain { cause, progress } => {
                write!(formatter, "drain failed after {progress}: {cause}")
            }
            Self::Flush { cause, progress } => {
                write!(formatter, "flush failed after {progress}: {cause}")
            }
            Self::Mirror {
                primary,
                branch,
                progress,
                mirrored,
            } => {
                write!(
                    formatter,
                    "mirrored transfer failed (primary {progress}, branch {mirrored}; primary cause: "
                )?;
                if let Some(error) = primary {
                    Display::fmt(error, formatter)?;
                } else {
                    formatter.write_str("none")?;
                }
                formatter.write_str("; branch cause: ")?;
                if let Some(error) = branch {
                    Display::fmt(error, formatter)?;
                } else {
                    formatter.write_str("none")?;
                }
                formatter.write_str(")")
            }
            Self::RecoveryRequired { cause, progress } => {
                write!(formatter, "transfer recovery is required after {progress}: {cause}")
            }
        }
    }
}

impl Error for TransferError {
    /// Exposes the primary cause first while retaining the branch via its
    /// accessor.
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { cause, .. } | Self::Flush { cause, .. } => Some(cause),
            Self::Drain { cause, .. } => Some(cause.as_ref()),
            Self::Mirror { primary, branch, .. } => primary
                .as_deref()
                .or(branch.as_deref())
                .map(|error| error as &(dyn Error + 'static)),
            Self::RecoveryRequired { cause, .. } => Some(cause.as_ref()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as StdError;
    use std::io::Error;
    use std::sync::Arc;

    use super::TransferError;
    use super::flush_diagnostic::FlushDiagnostic;
    use crate::TransferProgress;

    #[derive(Debug)]
    struct DiagnosticPayload(Arc<()>);

    impl std::fmt::Display for DiagnosticPayload {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("diagnostic payload")
        }
    }

    impl StdError for DiagnosticPayload {}

    #[derive(Debug)]
    struct NestedIoPayload(Error);

    impl std::fmt::Display for NestedIoPayload {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("nested caller I/O payload")
        }
    }

    impl StdError for NestedIoPayload {
        fn source(&self) -> Option<&(dyn StdError + 'static)> {
            Some(&self.0)
        }
    }

    fn assert_diagnostic_payload(error: &TransferError, identity: &Arc<()>) {
        let payload = error
            .raw_io_error()
            .and_then(Error::get_ref)
            .and_then(|source| source.downcast_ref::<DiagnosticPayload>())
            .expect("query returns the diagnostic's original I/O leaf");
        assert!(Arc::ptr_eq(identity, &payload.0));
    }

    fn error_chain_contains(error: &(dyn StdError + 'static), text: &str) -> bool {
        let mut current = Some(error);
        while let Some(cause) = current {
            if cause.to_string().contains(text) {
                return true;
            }
            current = cause.source();
        }
        false
    }

    #[test]
    fn test_normalized_close_diagnostic_remains_queryable_and_restorable() {
        let close = TransferError::close_failure(
            TransferProgress::Exact(3),
            TransferError::from_io(
                Error::new(std::io::ErrorKind::WouldBlock, "close"),
                TransferProgress::Exact(0),
            ),
        );
        let mut normalized = crate::async_io::normalize_async_transfer_error(close);
        normalized.restore_close_buffer_deliveries(&[7]);

        let (delivered, cause) = normalized.close_details().expect("close details survive normalization");
        assert_eq!(TransferProgress::Exact(7), delivered);
        assert_eq!(std::io::ErrorKind::WouldBlock, cause.raw_io_error().unwrap().kind());
        assert!(error_chain_contains(&normalized, "close"));
    }

    #[test]
    fn test_normalized_pre_close_diagnostic_keeps_pre_close_and_recovery_queries() {
        let pre_close = TransferError::pre_close_failure(TransferError::from_io(
            Error::new(std::io::ErrorKind::Interrupted, "pre-close"),
            TransferProgress::Exact(0),
        ));
        let normalized = crate::async_io::normalize_async_transfer_error(pre_close);

        assert!(normalized.is_pre_close_failure());
        assert!(normalized.close_details().is_none());
        assert!(normalized.recovery_cause().is_none());
        assert!(error_chain_contains(&normalized, "pre-close"));

        let recovery = TransferError::recovery_required(Arc::new(normalized));
        assert!(recovery.is_pre_close_failure());
        assert_eq!(
            std::io::ErrorKind::Interrupted,
            recovery.recovery_cause().unwrap().raw_io_error().unwrap().kind()
        );
    }

    #[test]
    fn test_normalized_flush_diagnostic_keeps_stage_progress_queries() {
        let flush = TransferError::flush_with_diagnostic(
            TransferError::from_io(
                Error::new(std::io::ErrorKind::WouldBlock, "flush"),
                TransferProgress::Exact(2),
            ),
            TransferProgress::Exact(2),
            true,
            true,
        );
        let normalized = crate::async_io::normalize_async_transfer_error(flush);

        assert!(normalized.flush_overlaps_delivered());
        assert!(normalized.flush_has_actual_overlap());
        assert!(error_chain_contains(&normalized, "flush"));
        assert_eq!(TransferProgress::Exact(2), normalized.flush_progress_after_drain(99));
        assert_eq!(
            std::io::ErrorKind::WouldBlock,
            normalized.raw_io_error().unwrap().kind()
        );
    }

    #[test]
    fn test_normalized_typed_diagnostics_keep_direct_and_shared_raw_leaf_identity() {
        let close_identity = Arc::new(());
        let close = TransferError::close_failure(
            TransferProgress::Exact(2),
            TransferError::from_io(
                Error::new(
                    std::io::ErrorKind::WouldBlock,
                    DiagnosticPayload(Arc::clone(&close_identity)),
                ),
                TransferProgress::Exact(0),
            ),
        );
        let normalized_close = crate::async_io::normalize_async_transfer_error(close);
        assert_diagnostic_payload(&normalized_close, &close_identity);
        let shared_close = TransferError::from_shared_cause(Arc::new(normalized_close), TransferProgress::Exact(0));
        assert_diagnostic_payload(&shared_close, &close_identity);

        let flush_identity = Arc::new(());
        let flush = TransferError::flush_with_diagnostic(
            TransferError::from_io(
                Error::new(
                    std::io::ErrorKind::Interrupted,
                    DiagnosticPayload(Arc::clone(&flush_identity)),
                ),
                TransferProgress::Exact(0),
            ),
            TransferProgress::Exact(0),
            false,
            false,
        );
        let normalized_flush = crate::async_io::normalize_async_transfer_error(flush);
        assert_diagnostic_payload(&normalized_flush, &flush_identity);
        let shared_flush = TransferError::from_shared_cause(Arc::new(normalized_flush), TransferProgress::Exact(0));
        assert_diagnostic_payload(&shared_flush, &flush_identity);
    }

    #[test]
    fn test_normalized_caller_payload_does_not_scan_nested_io_source() {
        let error = Error::new(
            std::io::ErrorKind::WouldBlock,
            NestedIoPayload(Error::new(std::io::ErrorKind::BrokenPipe, "nested caller leaf")),
        );
        let normalized =
            crate::async_io::normalize_async_transfer_error(TransferError::from_io(error, TransferProgress::Exact(0)));

        let raw = normalized
            .raw_io_error()
            .expect("caller error remains the raw I/O object");
        assert_eq!(std::io::ErrorKind::WouldBlock, raw.kind());
        let payload = raw
            .get_ref()
            .and_then(|source| source.downcast_ref::<NestedIoPayload>())
            .expect("caller payload remains opaque to private diagnostics");
        assert_eq!(std::io::ErrorKind::BrokenPipe, payload.0.kind());
    }

    #[test]
    fn test_mirror_flush_progress_ignores_branch_overlap_diagnostic() {
        let primary = TransferError::from_io(Error::other("primary failure"), TransferProgress::Exact(4));
        let branch = TransferError::from_io(
            Error::other(FlushDiagnostic {
                cause: Box::new(TransferError::from_io(
                    Error::other("branch delegate failure"),
                    TransferProgress::Exact(2),
                )),
                overlaps_delivered: true,
                actual_overlap: true,
            }),
            TransferProgress::Exact(2),
        );
        let mirror = TransferError::mirror(
            Some(primary),
            Some(branch),
            TransferProgress::Exact(4),
            TransferProgress::Exact(2),
        )
        .expect("both mirror causes are present");

        assert_eq!(TransferProgress::Exact(8), mirror.flush_progress_after_drain(4));
    }

    #[test]
    fn test_close_details_reads_drain_progress_from_shared_cause() {
        let direct_close = TransferError::close_failure(
            TransferProgress::Exact(2),
            TransferError::from_io(Error::other("direct close failed"), TransferProgress::Exact(0)),
        );
        let close_io = StdError::source(&direct_close)
            .and_then(|source| source.downcast_ref::<Error>())
            .expect("close error retains its I/O wrapper");
        assert_eq!(
            "I/O failed after exactly 0 items: direct close failed",
            close_io.to_string()
        );
        let diagnostic = StdError::source(close_io).expect("close diagnostic is an error source");
        assert_eq!(
            "I/O failed after exactly 0 items: direct close failed",
            diagnostic.to_string()
        );
        assert!(StdError::source(diagnostic).is_some());

        let close_failure = TransferError::from_io(Error::other("close failed"), TransferProgress::Exact(0));
        let details = TransferError::drain(close_failure, TransferProgress::AtLeast(3));
        let close_error = TransferError::from_shared_cause(Arc::new(details), TransferProgress::Exact(0));

        assert!(close_error.close_details().is_none());

        let close_error = TransferError::close_failure(
            TransferProgress::AtLeast(3),
            TransferError::drain(
                TransferError::from_io(Error::other("close failed"), TransferProgress::Exact(0)),
                TransferProgress::Exact(1),
            ),
        );

        let (delivered, cause) = close_error.close_details().expect("close drain details");

        assert_eq!(TransferProgress::AtLeast(3), delivered);
        assert!(matches!(cause, TransferError::Drain { .. }));
        assert_eq!(
            "I/O failed after exactly 0 items: close failed",
            std::error::Error::source(cause).unwrap().to_string()
        );
        assert_eq!(
            "close failed",
            cause.raw_io_error().expect("close I/O error").to_string()
        );
        assert!(
            TransferError::from_io(Error::other("direct"), TransferProgress::Exact(0))
                .close_details()
                .is_none()
        );
    }

    #[test]
    fn test_shared_pre_close_failure_stays_pre_close_when_wrapped_again() {
        let before_close = TransferError::pre_close_failure(TransferError::drain(
            TransferError::from_io(Error::other("drain failed"), TransferProgress::Exact(0)),
            TransferProgress::Exact(1),
        ));
        let (shared, _root) = TransferError::into_shared_cause(before_close);

        let wrapped = TransferError::close_failure(TransferProgress::Exact(1), shared);

        assert!(wrapped.close_details().is_none());
        assert!(matches!(wrapped, TransferError::Io { .. }));
        let mut source = StdError::source(&wrapped);
        let mut drain_progress = None;
        while let Some(error) = source {
            if let Some(TransferError::Drain { progress, .. }) = error.downcast_ref::<TransferError>() {
                drain_progress = Some(*progress);
                break;
            }
            source = StdError::source(error);
        }
        assert_eq!(Some(TransferProgress::Exact(1)), drain_progress);
    }

    #[test]
    fn test_shared_cause_keeps_each_mirror_io_leaf() {
        let primary_io = Error::from_raw_os_error(13);
        let primary_kind = primary_io.kind();
        let primary_code = primary_io.raw_os_error();
        let branch_io = Error::new(std::io::ErrorKind::BrokenPipe, "branch payload");
        let branch_kind = branch_io.kind();
        let primary = TransferError::from_io(primary_io, TransferProgress::AtLeast(1));
        let branch = TransferError::from_io(branch_io, TransferProgress::AtLeast(2));
        let error = TransferError::mirror(
            Some(primary),
            Some(branch),
            TransferProgress::AtLeast(1),
            TransferProgress::AtLeast(2),
        )
        .expect("both mirror causes are present");

        let (view, stored) = TransferError::into_shared_cause(error);
        let (root_primary_io, root_branch_io) = match stored.as_ref() {
            TransferError::Mirror {
                primary: Some(primary),
                branch: Some(branch),
                ..
            } => (
                primary.raw_io_error().expect("root primary I/O leaf"),
                branch.raw_io_error().expect("root branch I/O leaf"),
            ),
            _ => panic!("stored root retains both mirror leaves"),
        };
        let first_branch = view.branch_error().unwrap().raw_io_error().unwrap();
        let first_primary = view.primary_error().unwrap().raw_io_error().unwrap();
        assert_eq!(primary_kind, view.primary_error().unwrap().kind());
        assert_eq!(branch_kind, view.branch_error().unwrap().kind());
        assert_eq!(primary_code, first_primary.raw_os_error());
        assert_eq!(None, first_branch.raw_os_error());
        assert!(std::ptr::eq(root_primary_io, first_primary));
        assert!(std::ptr::eq(root_branch_io, first_branch));

        let root_identity = Arc::as_ptr(&stored);
        let recovery = TransferError::recovery_required(Arc::clone(&stored));
        let recovery_root = recovery.recovery_cause().unwrap();
        assert!(std::ptr::eq(root_identity, recovery_root as *const TransferError));
        let recovery_primary = recovery_root.primary_error().unwrap();
        let recovery_branch = recovery_root.branch_error().unwrap();
        assert_eq!(primary_kind, recovery_primary.kind());
        assert_eq!(branch_kind, recovery_branch.kind());
        assert_eq!(primary_code, recovery_primary.raw_io_error().unwrap().raw_os_error());
        assert_eq!(None, recovery_branch.raw_io_error().unwrap().raw_os_error());
        assert!(std::ptr::eq(root_primary_io, recovery_primary.raw_io_error().unwrap()));
        assert!(std::ptr::eq(root_branch_io, recovery_branch.raw_io_error().unwrap()));
    }

    #[test]
    fn test_shared_nested_flush_leaf_keeps_original_io_source() {
        let original_io = Error::from_raw_os_error(13);
        let original_kind = original_io.kind();
        let original_code = original_io.raw_os_error();
        let flush = TransferError::flush(original_io, TransferProgress::Exact(4));
        let mirror = TransferError::mirror(
            Some(flush),
            Some(TransferError::from_io(
                Error::new(std::io::ErrorKind::BrokenPipe, "branch failure"),
                TransferProgress::Exact(1),
            )),
            TransferProgress::Exact(4),
            TransferProgress::Exact(1),
        )
        .expect("mirror has both branches");
        let original = TransferError::drain(mirror, TransferProgress::Exact(2));
        let (shared, stored) = TransferError::into_shared_cause(original);
        let (original_io_ptr, original_io_display) = match stored.as_ref() {
            TransferError::Drain { cause, .. } => match cause.as_ref() {
                TransferError::Mirror {
                    primary: Some(primary), ..
                } => match primary.as_ref() {
                    TransferError::Flush { cause, .. } => (cause as *const Error, cause.to_string()),
                    _ => panic!("stored primary branch remains a flush error"),
                },
                _ => panic!("stored drain retains mirror"),
            },
            _ => panic!("stored error retains outer drain"),
        };
        let flush = match shared {
            TransferError::Drain { cause, .. } => cause,
            _ => panic!("shared error retains outer drain"),
        };
        let mirror = match flush.as_ref() {
            TransferError::Mirror {
                primary: Some(primary), ..
            } => primary,
            _ => panic!("shared drain retains mirror"),
        };
        let shared_flush = mirror.as_ref();
        let raw = shared_flush.raw_io_error().expect("shared flush raw I/O error");

        assert_eq!(original_kind, shared_flush.kind());
        assert_eq!(original_code, raw.raw_os_error());
        assert!(std::ptr::eq(original_io_ptr, raw));
        assert_eq!(
            format!("flush failed after exactly 4 items: {original_io_display}"),
            shared_flush.to_string()
        );
        let source = StdError::source(shared_flush).expect("flush exposes its I/O source");
        let flush_wrapper = source.downcast_ref::<Error>().expect("source is the wrapped I/O error");
        let diagnostic = flush_wrapper
            .get_ref()
            .and_then(|source| source.downcast_ref::<super::transfer_error_cause::TransferErrorCause>())
            .expect("shared source wrapper");
        let reported_source = StdError::source(diagnostic).expect("shared wrapper exposes original I/O source");
        assert!(std::ptr::eq(
            original_io_ptr,
            reported_source
                .downcast_ref::<Error>()
                .expect("reported source retains the original I/O error type")
        ));
    }

    #[test]
    fn test_shared_mirror_view_and_close_details_branch_fallback() {
        let branch = TransferError::close_failure(
            TransferProgress::AtLeast(2),
            TransferError::from_io(Error::other("branch close failed"), TransferProgress::Exact(0)),
        );
        let mirror = TransferError::mirror(
            Some(TransferError::from_io(
                Error::other("primary failure"),
                TransferProgress::Exact(0),
            )),
            Some(branch),
            TransferProgress::Exact(0),
            TransferProgress::Exact(0),
        )
        .expect("mirror should retain both stream causes");
        let (delivered, close_cause) = mirror.close_details().expect("branch close details");
        assert_eq!(TransferProgress::AtLeast(2), delivered);
        assert_eq!("branch close failed", close_cause.raw_io_error().unwrap().to_string());

        let (shared, _shared_root) = TransferError::into_shared_cause(mirror);
        assert!(matches!(shared, TransferError::Mirror { .. }));
        assert!(shared.primary_error().unwrap().close_details().is_none());
        let (branch_delivered, branch_close) = shared.branch_error().unwrap().close_details().unwrap();
        assert_eq!(TransferProgress::AtLeast(2), branch_delivered);
        assert_eq!("branch close failed", branch_close.raw_io_error().unwrap().to_string());
        assert_eq!(
            "branch close failed",
            shared.close_details().unwrap().1.raw_io_error().unwrap().to_string()
        );
        assert_eq!(
            TransferProgress::Exact(0),
            shared.primary_error().expect("shared primary cause").progress()
        );
        assert_eq!(
            TransferProgress::Exact(0),
            shared.branch_error().expect("shared branch cause").progress()
        );
    }

    #[test]
    fn test_shared_close_diagnostic_io_leaf_matches_owned_tree() {
        let original = Error::from_raw_os_error(13);
        let code = original.raw_os_error();
        let close = TransferError::close_failure(
            TransferProgress::Exact(3),
            TransferError::from_io(original, TransferProgress::Exact(0)),
        );
        let (view, stored) = TransferError::into_shared_cause(close);
        let owned_leaf = stored
            .close_details()
            .expect("owned close diagnostic")
            .1
            .raw_io_error()
            .expect("owned original I/O leaf");
        let view_leaf = view.raw_io_error().expect("shared close diagnostic I/O leaf");
        assert_eq!(code, view_leaf.raw_os_error());
        assert!(std::ptr::eq(owned_leaf, view_leaf));

        let shared_source = StdError::source(&view)
            .and_then(|source| source.downcast_ref::<Error>())
            .and_then(Error::get_ref)
            .and_then(|source| source.downcast_ref::<super::transfer_error_cause::TransferErrorCause>())
            .expect("shared I/O source selects a TransferErrorCause");
        let selected_leaf = shared_source.io_error().expect("selected shared I/O leaf");
        assert_eq!(code, selected_leaf.raw_os_error());
        assert!(std::ptr::eq(owned_leaf, selected_leaf));
    }

    #[test]
    fn test_source_keeps_direct_io_and_shared_transfer_nodes() {
        let direct = TransferError::from_io(Error::other("direct failure"), TransferProgress::Exact(0));
        assert!(std::ptr::eq(
            StdError::source(&direct)
                .and_then(|source| source.downcast_ref::<Error>())
                .expect("direct source is its I/O error"),
            direct.raw_io_error().expect("direct I/O cause"),
        ));

        let shared = Arc::new(TransferError::from_io(
            Error::other("shared failure"),
            TransferProgress::AtLeast(1),
        ));
        let view = TransferError::from_shared_cause(Arc::clone(&shared), TransferProgress::AtLeast(1));
        assert!(std::ptr::eq(
            StdError::source(&view)
                .and_then(|source| source.downcast_ref::<Error>())
                .expect("shared source retains its I/O error layer")
                .get_ref()
                .and_then(|source| source.downcast_ref::<super::TransferErrorCause>())
                .and_then(|source| StdError::source(source))
                .and_then(|source| source.downcast_ref::<TransferError>())
                .expect("shared source is the shared transfer error"),
            shared.as_ref(),
        ));
    }

    #[test]
    fn test_accumulated_progress_overflow_preserves_confirmed_prefix() {
        let expected_content = Error::from_raw_os_error(13).to_string();
        let failure = TransferError::from_io(Error::from_raw_os_error(13), TransferProgress::Exact(1));
        let normalized = failure.with_accumulated_progress(usize::MAX, usize::MAX);

        assert_eq!(std::io::ErrorKind::InvalidData, normalized.kind());
        assert_eq!(TransferProgress::AtLeast(usize::MAX), normalized.progress());
        let raw = normalized.raw_io_error().expect("original I/O cause");
        assert_eq!(Some(13), raw.raw_os_error());
        assert_eq!(expected_content, raw.to_string());
    }

    #[test]
    fn test_accumulated_mirror_overreport_falls_back_to_branch_io_leaf() {
        let primary = TransferError::Mirror {
            primary: None,
            branch: None,
            progress: TransferProgress::Exact(0),
            mirrored: TransferProgress::Exact(0),
        };
        assert!(primary.raw_io_error().is_none());

        let branch = TransferError::from_io(Error::from_raw_os_error(13), TransferProgress::Exact(2));
        let failure = TransferError::mirror(
            Some(primary),
            Some(branch),
            TransferProgress::Exact(0),
            TransferProgress::Exact(2),
        )
        .expect("primary mirror node is present");
        let normalized = failure.with_accumulated_progress(5, 1);

        assert_eq!(std::io::ErrorKind::InvalidData, normalized.kind());
        assert_eq!(TransferProgress::AtLeast(5), normalized.progress());
        let raw = normalized
            .raw_io_error()
            .expect("mirror branch should be used as a fallback");
        assert_eq!(Some(13), raw.raw_os_error());
        let source = StdError::source(&normalized)
            .and_then(|source| source.downcast_ref::<Error>())
            .expect("normalized source should be its I/O error");
        let shared = source
            .get_ref()
            .and_then(|source| source.downcast_ref::<super::transfer_error_cause::TransferErrorCause>())
            .expect("normalized I/O error should retain its shared transfer cause");
        let branch_leaf = shared
            .cause
            .branch_error()
            .and_then(TransferError::raw_io_error)
            .expect("shared original mirror should retain its branch leaf");
        assert!(std::ptr::eq(branch_leaf, raw));
    }

    #[test]
    fn test_accumulated_progress_preserves_flush_failure() {
        let failure = TransferError::flush(Error::other("flush failed"), TransferProgress::Exact(1));
        let normalized = failure.with_accumulated_progress(2, 4);

        assert_eq!(TransferProgress::Exact(3), normalized.progress());
        assert_eq!(
            "flush failed",
            normalized.raw_io_error().expect("flush cause").to_string()
        );
    }

    #[test]
    fn test_flush_diagnostic_retains_inner_failure_and_overlap() {
        let failure = TransferError::from_io(Error::other("inner flush failed"), TransferProgress::AtLeast(1));
        let diagnostic = TransferError::flush_with_diagnostic(failure, TransferProgress::Exact(3), true, false);

        assert_eq!(TransferProgress::Exact(3), diagnostic.progress());
        assert!(diagnostic.flush_overlaps_delivered());
        assert_eq!(
            "inner flush failed",
            diagnostic.raw_io_error().expect("inner I/O failure").to_string()
        );
    }

    #[test]
    fn test_accumulated_mirror_progress_saturates_at_usize_max() {
        let primary = TransferError::from_io(Error::other("primary"), TransferProgress::Exact(0));
        let branch = TransferError::from_io(Error::other("branch"), TransferProgress::Exact(1));
        let failure = TransferError::mirror(
            Some(primary),
            Some(branch),
            TransferProgress::Exact(0),
            TransferProgress::Exact(1),
        )
        .expect("mirror has both stream causes");
        let normalized = failure.with_accumulated_progress(usize::MAX, usize::MAX);

        assert_eq!(TransferProgress::Exact(usize::MAX), normalized.progress());
        assert_eq!(
            Some(TransferProgress::AtLeast(usize::MAX)),
            normalized.mirrored_progress()
        );
        assert_eq!(std::io::ErrorKind::Other, normalized.kind());
        assert!(normalized.primary_error().is_some());
        assert!(normalized.branch_error().is_some());
    }
}
