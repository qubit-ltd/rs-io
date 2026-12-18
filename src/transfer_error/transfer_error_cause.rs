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
use super::TransferErrorPath;

/// Exposes the corresponding original I/O leaf through a shared transfer tree.
#[derive(Debug)]
pub(super) struct TransferErrorCause {
    /// Shared transfer failure retained as the I/O error source.
    pub(super) cause: Arc<TransferError>,
    /// Path from the root to this I/O leaf.
    pub(super) path: Vec<TransferErrorPath>,
}

impl TransferErrorCause {
    /// Resolves this typed path to the original error node it identifies.
    ///
    /// # Returns
    ///
    /// The matching nested node, or the deepest valid node when the path does
    /// not match the stored tree.
    pub(super) fn leaf(&self) -> &TransferError {
        let mut error = self.cause.as_ref();
        for step in &self.path {
            error = match (step, error) {
                (TransferErrorPath::Drain, TransferError::Drain { cause, .. }) => cause,
                (
                    TransferErrorPath::MirrorPrimary,
                    TransferError::Mirror {
                        primary: Some(cause), ..
                    },
                ) => cause,
                (
                    TransferErrorPath::MirrorBranch,
                    TransferError::Mirror {
                        branch: Some(cause), ..
                    },
                ) => cause,
                (TransferErrorPath::RecoveryRequired, TransferError::RecoveryRequired { cause, .. }) => cause,
                _ => error,
            };
        }
        error
    }

    /// Returns the selected node's original I/O cause without re-entering a
    /// Flush wrapper through its own shared source.
    ///
    /// # Returns
    ///
    /// The original I/O error for an I/O node, or the first I/O error nested
    /// below a structured node.
    pub(super) fn io_error(&self) -> Option<&std::io::Error> {
        /// Searches an error subtree for its first I/O cause, preferring the
        /// primary mirror branch.
        ///
        /// # Returns
        ///
        /// The first original I/O error, or `None` when the subtree has none.
        ///
        /// # Parameters
        ///
        /// - `error`: Error subtree to search.
        fn find(error: &TransferError) -> Option<&std::io::Error> {
            match error {
                TransferError::Io { cause, .. } | TransferError::Flush { cause, .. } => {
                    let original = super::normalized_io_error_from(cause);
                    let source = super::diagnostic_io_source(cause);
                    if let Some(diagnostic) = source.and_then(|s| s.downcast_ref::<super::PreCloseDiagnostic>()) {
                        diagnostic.cause.raw_io_error()
                    } else if let Some(diagnostic) = source.and_then(|s| s.downcast_ref::<super::CloseDiagnostic>()) {
                        diagnostic.cause.raw_io_error().or(Some(original.unwrap_or(cause)))
                    } else if let Some(shared) = source.and_then(|s| s.downcast_ref::<TransferErrorCause>()) {
                        find(shared.leaf()).or(Some(original.unwrap_or(cause)))
                    } else if let Some(diagnostic) = source.and_then(|s| s.downcast_ref::<super::FlushDiagnostic>()) {
                        diagnostic.raw_io_error().or(Some(original.unwrap_or(cause)))
                    } else {
                        Some(original.unwrap_or(cause))
                    }
                }
                TransferError::Drain { cause, .. } => find(cause),
                TransferError::Mirror { primary, branch, .. } => primary
                    .as_deref()
                    .and_then(find)
                    .or_else(|| branch.as_deref().and_then(find)),
                TransferError::RecoveryRequired { cause, .. } => find(cause),
            }
        }
        find(self.leaf())
    }

    /// Returns the selected node's representation for display and source use.
    ///
    /// # Returns
    ///
    /// A Flush node's original I/O error, or the selected structured node for
    /// all other variants.
    fn source_node(&self) -> &(dyn Error + 'static) {
        match self.leaf() {
            TransferError::Flush { cause, .. } => cause,
            error => error,
        }
    }
}

impl Display for TransferErrorCause {
    /// Formats the retained transfer failure for an I/O error.
    ///
    /// # Parameters
    ///
    /// - `formatter`: Destination formatter.
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        Display::fmt(self.source_node(), formatter)
    }
}

impl Error for TransferErrorCause {
    /// Returns the retained transfer failure as the error source.
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source_node())
    }
}
