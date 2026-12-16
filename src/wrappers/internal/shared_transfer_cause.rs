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

use crate::TransferError;

/// Keeps a structured transfer failure available from a shared I/O cause.
#[must_use = "the shared tee error must be retained as a cause"]
#[derive(Debug)]
pub(super) struct SharedTransferCause(
    /// Original transfer error retained for repeated reports.
    Arc<TransferError>,
);

impl SharedTransferCause {
    /// Wraps a shared structured transfer failure.
    ///
    /// # Parameters
    ///
    /// - `cause`: Shared original error to retain in the source chain.
    #[inline]
    pub(super) fn new(cause: Arc<TransferError>) -> Self {
        Self(cause)
    }
}

impl Display for SharedTransferCause {
    /// Formats the original transfer error.
    ///
    /// # Parameters
    ///
    /// - `formatter`: Destination for the formatted error.
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        Display::fmt(self.0.as_ref(), formatter)
    }
}

impl Error for SharedTransferCause {
    /// Returns the original transfer error in the source chain.
    ///
    /// # Parameters
    ///
    /// This method has no parameters.
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.0.as_ref())
    }
}
