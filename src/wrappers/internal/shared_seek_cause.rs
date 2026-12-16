// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::error::Error;
use std::fmt::Display;
use std::fmt::Formatter;
use std::sync::Arc;

use crate::SeekError;

/// Keeps seek-stage and position information available when a seek is shared.
#[derive(Debug)]
pub(super) struct SharedSeekCause(
    /// Original seek error retained for repeated reports.
    pub(super) Arc<SeekError>,
);

impl Display for SharedSeekCause {
    /// Formats the original seek error.
    ///
    /// # Parameters
    ///
    /// - `formatter`: Destination for the formatted error.
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        Display::fmt(self.0.as_ref(), formatter)
    }
}

impl Error for SharedSeekCause {
    /// Returns the original seek error in the source chain.
    ///
    /// # Parameters
    ///
    /// This method has no parameters.
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.0.as_ref())
    }
}
