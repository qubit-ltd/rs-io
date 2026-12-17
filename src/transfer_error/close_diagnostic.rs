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

/// Typed details for a failure returned by the close operation itself.
#[derive(Debug)]
pub(super) struct CloseDiagnostic {
    /// Items delivered before close was called.
    pub(super) delivered: crate::TransferProgress,
    /// Original failure returned by close.
    pub(super) cause: Box<TransferError>,
}

impl Display for CloseDiagnostic {
    /// Formats the original close failure.
    ///
    /// # Parameters
    ///
    /// - `formatter`: Destination formatter.
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        Display::fmt(self.cause.as_ref(), formatter)
    }
}

impl Error for CloseDiagnostic {
    /// Returns the original close failure.
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

impl CloseDiagnostic {
    /// Replaces the drain count while preserving the close failure cause.
    ///
    /// # Parameters
    ///
    /// - `delivered`: Confirmed amount delivered by this buffering layer.
    pub(super) fn set_delivered(&mut self, delivered: crate::TransferProgress) {
        self.delivered = delivered;
    }
}
