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
use std::io;

/// Marks an I/O error normalized at an asynchronous boundary while retaining
/// the original error as its source.
#[derive(Debug)]
struct NormalizedIoError(
    /// Original error whose kind and payload remain available to callers.
    io::Error,
    /// Optional context added by an asynchronous adapter boundary.
    Option<&'static str>,
);

impl Display for NormalizedIoError {
    /// Formats the marker using the original I/O error's display text.
    ///
    /// # Parameters
    ///
    /// - `formatter`: Destination formatter.
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        if let Some(message) = self.1 {
            write!(formatter, "{message}: {}", self.0)
        } else {
            Display::fmt(&self.0, formatter)
        }
    }
}

impl Error for NormalizedIoError {
    /// Returns the retained original I/O error as this marker's source.
    ///
    /// # Returns
    ///
    /// The original I/O error.
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.0)
    }
}

/// Wraps an original asynchronous I/O error in a private normalization marker.
///
/// # Parameters
///
/// - `error`: Original asynchronous I/O error to retain.
///
/// # Returns
///
/// An `InvalidData` error whose source preserves `error`.
pub(super) fn wrap(error: io::Error, message: Option<&'static str>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, NormalizedIoError(error, message))
}

/// Finds the original I/O error held by an immediate normalization marker.
///
/// # Parameters
///
/// - `error`: I/O error whose immediate payload is inspected.
///
/// # Returns
///
/// The retained original error, or `None` when no marker is present.
pub(super) fn original(error: &io::Error) -> Option<&io::Error> {
    error
        .get_ref()
        .and_then(|source| source.downcast_ref::<NormalizedIoError>())
        .map(|source| &source.0)
}

/// Returns the payload inside a normalization marker for private diagnostics.
///
/// # Parameters
///
/// - `error`: I/O error whose immediate payload is inspected and mutably
///   borrowed.
///
/// # Returns
///
/// The marker's original I/O error payload, or the direct payload when no
/// marker is present.
pub(super) fn diagnostic_payload_mut(error: &mut io::Error) -> Option<&mut (dyn Error + Send + Sync + 'static)> {
    let source = error.get_mut()?;
    if source.is::<NormalizedIoError>() {
        source.downcast_mut::<NormalizedIoError>()?.0.get_mut()
    } else {
        Some(source)
    }
}
