// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Future implementations backing the asynchronous I/O convenience methods.

use std::io::Error;
use std::io::ErrorKind;

use crate::TransferError;

/// Normalizes forbidden errors at the asynchronous boundary while retaining
/// structured transfer details and progress.
///
/// # Parameters
///
/// - `error`: Structured error returned by an asynchronous operation.
///
/// # Returns
///
/// The same failure with forbidden error kinds normalized to `InvalidData`.
pub(crate) fn normalize_async_transfer_error(error: TransferError) -> TransferError {
    /// Replaces error kinds forbidden by the async single-poll contract.
    ///
    /// # Parameters
    ///
    /// - `cause`: I/O failure returned by the asynchronous operation.
    fn normalize_io(cause: Error) -> Error {
        match cause.kind() {
            ErrorKind::WouldBlock | ErrorKind::Interrupted => crate::transfer_error::normalized_async_io_error(cause),
            _ => cause,
        }
    }

    match error {
        TransferError::Io { cause, progress } => TransferError::from_io(normalize_io(cause), progress),
        TransferError::Flush { cause, progress } => TransferError::flush(normalize_io(cause), progress),
        TransferError::Drain { cause, progress } => {
            TransferError::drain(normalize_async_transfer_error(*cause), progress)
        }
        TransferError::Mirror {
            primary,
            branch,
            progress,
            mirrored,
        } => TransferError::Mirror {
            primary: primary.map(|cause| Box::new(normalize_async_transfer_error(*cause))),
            branch: branch.map(|cause| Box::new(normalize_async_transfer_error(*cause))),
            progress,
            mirrored,
        },
        TransferError::RecoveryRequired { cause, progress } => {
            let cause = if matches!(cause.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) {
                std::sync::Arc::new(TransferError::shared_reason_view(cause, ErrorKind::InvalidData))
            } else {
                cause
            };
            TransferError::RecoveryRequired { cause, progress }
        }
    }
}

/// Enforces the zero-progress contract for a single asynchronous poll error.
///
/// Batch futures add progress from earlier successful polls separately. A
/// failed poll itself may therefore report only `Exact(0)`; even
/// `AtLeast(0)` means that the poll's side effects are uncertain.
///
/// # Parameters
///
/// - `error`: Failure returned by one asynchronous poll.
///
/// # Returns
///
/// The error if its single-poll progress is exactly zero; otherwise an
/// `InvalidData` failure that marks the effects as uncertain.
pub(crate) fn normalize_async_poll_error(error: TransferError) -> TransferError {
    let error = normalize_async_transfer_error(error);
    let has_exact_zero_progress = match &error {
        TransferError::Mirror { progress, mirrored, .. } => {
            *progress == crate::TransferProgress::Exact(0) && *mirrored == crate::TransferProgress::Exact(0)
        }
        _ => error.progress() == crate::TransferProgress::Exact(0),
    };
    if has_exact_zero_progress {
        error
    } else {
        TransferError::from_shared_cause_with_kind(
            std::sync::Arc::new(error),
            ErrorKind::InvalidData,
            crate::TransferProgress::AtLeast(0),
        )
    }
}

/// Normalizes one buffered-drain failure and attaches the operation's
/// confirmed delivery prefix.
///
/// # Parameters
///
/// - `error`: Failure returned by one buffered-drain poll.
/// - `delivered`: Confirmed item prefix accumulated by the driving operation.
///
/// # Returns
///
/// A drain-stage error with the operation-relative confirmed prefix.
pub(crate) fn normalize_async_drain_error(error: TransferError, delivered: usize) -> TransferError {
    let error = normalize_async_transfer_error(error);
    let valid_phase_report = match error.progress() {
        crate::TransferProgress::Exact(0) => true,
        crate::TransferProgress::Exact(count) => count <= delivered,
        crate::TransferProgress::AtLeast(_) => false,
    } && error
        .mirrored_progress()
        .is_none_or(|progress| matches!(progress, crate::TransferProgress::Exact(count) if count <= delivered));
    let progress = if valid_phase_report {
        crate::TransferProgress::Exact(delivered)
    } else {
        crate::TransferProgress::AtLeast(delivered)
    };
    TransferError::drain(error, progress)
}

mod async_drain_state;
mod close_future;
#[cfg(feature = "digest")]
mod digest_all_future;
mod drain_layer_kind;
mod flush_future;
mod read_exact_future;
mod read_fully_future;
mod read_future;
mod write_fully_future;
mod write_future;

pub use async_drain_state::AsyncDrainState;
pub use close_future::CloseFuture;
#[cfg(feature = "digest")]
pub use digest_all_future::DigestAllFuture;
pub use flush_future::FlushFuture;
pub use read_exact_future::ReadExactFuture;
pub(crate) use read_fully_future::MAX_READY_OPERATIONS_PER_POLL;
pub use read_fully_future::ReadFullyFuture;
pub use read_future::ReadFuture;
pub use write_fully_future::WriteFullyFuture;
pub use write_future::WriteFuture;
