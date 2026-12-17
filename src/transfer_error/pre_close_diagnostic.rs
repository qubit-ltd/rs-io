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

use super::TransferError;

/// Marks failures that happen before an output's close operation is reached.
#[derive(Debug)]
pub(super) struct PreCloseDiagnostic {
    /// Structured failure that occurred before close.
    pub(super) cause: Box<TransferError>,
}

impl Display for PreCloseDiagnostic {
    /// Formats the retained pre-close failure.
    ///
    /// # Parameters
    ///
    /// - `formatter`: Destination formatter.
    ///
    /// # Returns
    ///
    /// The formatter result.
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        Display::fmt(self.cause.as_ref(), formatter)
    }
}

impl Error for PreCloseDiagnostic {
    /// Returns the retained pre-close failure.
    ///
    /// # Returns
    ///
    /// The retained failure as an error source.
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.cause.as_ref())
    }
}
