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

/// Retains an inner flush failure and identifies progress shared with a drain
/// hook.
#[derive(Debug)]
pub(super) struct FlushDiagnostic {
    /// Structured failure returned by the wrapped output.
    pub(super) cause: Box<TransferError>,
    /// Whether this progress overlaps the caller's drain-hook count.
    pub(super) overlaps_delivered: bool,
    /// Whether the overlap was explicitly reported by a drain stage.
    pub(super) actual_overlap: bool,
}

impl Display for FlushDiagnostic {
    /// Formats the retained structured failure.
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

impl Error for FlushDiagnostic {
    /// Returns the retained structured failure.
    ///
    /// # Returns
    ///
    /// The retained failure as an error source.
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

impl FlushDiagnostic {
    /// Returns the retained failure's original I/O error, when present.
    pub(super) fn raw_io_error(&self) -> Option<&std::io::Error> {
        self.cause.raw_io_error()
    }
}
