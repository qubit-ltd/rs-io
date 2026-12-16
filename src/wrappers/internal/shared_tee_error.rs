// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io;
use std::sync::Arc;

use crate::SeekError;
use crate::TransferError;
use crate::TransferProgress;
use crate::wrappers::internal::shared_seek_cause::SharedSeekCause;
use crate::wrappers::internal::shared_transfer_cause::SharedTransferCause;

/// Makes an independently owned reporting node that points to `cause`.
///
/// `TransferError` intentionally owns `io::Error`, which is not cloneable.
/// This node preserves the original structured value through the standard
/// error source chain while keeping the operation's progress and error kind
/// available directly.
///
/// # Parameters
///
/// - `cause`: Shared original error to retain in the source chain.
#[inline]
pub(super) fn shared_transfer_error(cause: Arc<TransferError>) -> TransferError {
    let kind = cause.kind();
    let progress = cause.progress();
    TransferError::from_io(io::Error::new(kind, SharedTransferCause::new(cause)), progress)
}

/// Builds an independent seek report whose source is the original report.
///
/// # Parameters
///
/// - `cause`: Shared seek error to retain as the original source.
pub(super) fn shared_seek_error(cause: Arc<SeekError>) -> SeekError {
    match cause.as_ref() {
        SeekError::Drain {
            primary_position,
            branch_position,
            ..
        } => SeekError::drain(
            TransferError::from_io(
                io::Error::new(cause.kind(), SharedSeekCause(Arc::clone(&cause))),
                TransferProgress::Exact(0),
            ),
            *primary_position,
            *branch_position,
        ),
        SeekError::Primary {
            primary_position,
            branch_position,
            ..
        } => SeekError::primary(
            io::Error::new(cause.kind(), SharedSeekCause(Arc::clone(&cause))),
            *primary_position,
            *branch_position,
        ),
        SeekError::Branch {
            primary_position,
            branch_position,
            ..
        } => SeekError::branch(
            io::Error::new(cause.kind(), SharedSeekCause(Arc::clone(&cause))),
            *primary_position,
            *branch_position,
        ),
    }
}
