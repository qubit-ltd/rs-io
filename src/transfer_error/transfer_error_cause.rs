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
use std::sync::Arc;

use super::TransferError;

/// A route through nested transfer errors to an I/O leaf.
#[derive(Clone, Copy, Debug)]
pub(super) enum TransferErrorPath {
    Drain,
    MirrorPrimary,
    MirrorBranch,
    RecoveryRequired,
}

/// Exposes the corresponding original I/O leaf through a shared transfer tree.
#[derive(Debug)]
pub(super) struct TransferErrorCause {
    /// Shared transfer failure retained as the I/O error source.
    pub(super) cause: Arc<TransferError>,
    /// Path from the root to this I/O leaf.
    pub(super) path: Vec<TransferErrorPath>,
}

impl TransferErrorCause {
    pub(super) fn leaf(&self) -> &TransferError {
        let mut error = self.cause.as_ref();
        for step in &self.path {
            error = match (step, error) {
                (TransferErrorPath::Drain, TransferError::Drain { cause, .. }) => cause,
                (TransferErrorPath::MirrorPrimary, TransferError::Mirror { primary: Some(cause), .. }) => cause,
                (TransferErrorPath::MirrorBranch, TransferError::Mirror { branch: Some(cause), .. }) => cause,
                (TransferErrorPath::RecoveryRequired, TransferError::RecoveryRequired { cause, .. }) => cause,
                _ => error,
            };
        }
        error
    }
}

/// Typed details for a failure returned by the close operation itself.
#[derive(Debug)]
pub(super) struct CloseDiagnostic {
    /// Items delivered before close was called.
    pub(super) delivered: crate::TransferProgress,
    /// Original failure returned by close.
    pub(super) cause: Box<TransferError>,
}

impl Display for CloseDiagnostic {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        Display::fmt(self.cause.as_ref(), formatter)
    }
}

impl Error for CloseDiagnostic {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

impl Display for TransferErrorCause {
    /// Formats the retained transfer failure for an I/O error.
    ///
    /// # Parameters
    ///
    /// - `formatter`: Destination formatter.
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        Display::fmt(self.leaf(), formatter)
    }
}

impl Error for TransferErrorCause {
    /// Returns the retained transfer failure as the error source.
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.leaf())
    }
}
