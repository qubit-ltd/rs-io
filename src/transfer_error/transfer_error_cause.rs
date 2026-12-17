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

/// Exposes a shared transfer failure as a typed source of an I/O error.
#[derive(Debug)]
pub(super) struct TransferErrorCause {
    /// Shared transfer failure retained as the I/O error source.
    pub(super) cause: Arc<TransferError>,
}

impl Display for TransferErrorCause {
    /// Formats the retained transfer failure for an I/O error.
    ///
    /// # Parameters
    ///
    /// - `formatter`: Destination formatter.
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        Display::fmt(self.cause.as_ref(), formatter)
    }
}

impl Error for TransferErrorCause {
    /// Returns the retained transfer failure as the error source.
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.cause.as_ref())
    }
}
