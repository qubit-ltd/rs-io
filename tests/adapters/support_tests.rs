// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

#[cfg(any(feature = "futures-io", feature = "tokio"))]
use std::io::ErrorKind;

#[cfg(any(feature = "futures-io", feature = "tokio"))]
use qubit_io::TransferError;

/// Returns whether an error chain retains an I/O cause with the given kind.
#[cfg(any(feature = "futures-io", feature = "tokio"))]
pub(super) fn error_chain_has_io_kind(error: &TransferError, expected_kind: ErrorKind) -> bool {
    format!("{error:?}").contains(&format!("kind: {expected_kind:?}"))
}
