// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

/// Identifies the operation that failed while seeking a stream.
///
/// # Examples
///
/// ```
/// use qubit_io::SeekError;
/// use qubit_io::SeekErrorStage;
///
/// let error = SeekError::primary(std::io::Error::other("seek failed"), None, None);
/// assert_eq!(error.stage(), SeekErrorStage::Primary);
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SeekErrorStage {
    /// Buffered output could not be drained before seeking.
    Drain,
    /// Seeking the primary stream failed.
    Primary,
    /// Seeking the mirrored branch failed after the primary moved.
    Branch,
}
