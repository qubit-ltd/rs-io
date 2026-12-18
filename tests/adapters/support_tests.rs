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
use std::sync::Arc;

#[cfg(any(feature = "futures-io", feature = "tokio"))]
use qubit_io::TransferError;

#[cfg(any(feature = "futures-io", feature = "tokio"))]
#[derive(Debug)]
pub(super) struct IdentityPayload(pub(super) u64);

#[cfg(any(feature = "futures-io", feature = "tokio"))]
impl std::fmt::Display for IdentityPayload {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "identity payload {}", self.0)
    }
}

#[cfg(any(feature = "futures-io", feature = "tokio"))]
impl std::error::Error for IdentityPayload {}

/// Returns whether an error chain retains an I/O cause with the given kind.
#[cfg(any(feature = "futures-io", feature = "tokio"))]
pub(super) fn error_chain_has_io_kind(error: &TransferError, expected_kind: ErrorKind) -> bool {
    format!("{error:?}").contains(&format!("kind: {expected_kind:?}"))
}

/// Confirms a normalized error and its shared recovery view retain one payload.
#[cfg(any(feature = "futures-io", feature = "tokio"))]
pub(super) fn assert_raw_payload_identity(
    error: TransferError,
    expected_kind: ErrorKind,
    payload: &Arc<IdentityPayload>,
) {
    let raw = error.raw_io_error().expect("normalized error retains raw I/O error");
    assert_eq!(expected_kind, raw.kind());
    let original = raw
        .get_ref()
        .and_then(|source| source.downcast_ref::<Arc<IdentityPayload>>())
        .expect("raw I/O error retains identity-bearing payload");
    assert!(Arc::ptr_eq(payload, original));

    let recovery = TransferError::recovery_required(Arc::new(error));
    let shared_raw = recovery.raw_io_error().expect("shared recovery retains raw I/O error");
    let shared_payload = shared_raw
        .get_ref()
        .and_then(|source| source.downcast_ref::<Arc<IdentityPayload>>())
        .expect("shared raw error retains identity-bearing payload");
    assert!(Arc::ptr_eq(payload, shared_payload));
}

/// Checks whether an adapter error is reported at the direct or flush stage.
#[cfg(any(feature = "futures-io", feature = "tokio"))]
pub(super) fn assert_error_stage(error: &TransferError, flush: bool) {
    match (flush, error) {
        (false, TransferError::Io { progress, .. }) => {
            assert_eq!(qubit_io::TransferProgress::Exact(0), *progress);
        }
        (true, TransferError::Flush { progress, .. }) => {
            assert_eq!(qubit_io::TransferProgress::Exact(0), *progress);
        }
        (false, _) => panic!("read or write failure should be reported at the I/O stage: {error:?}"),
        (true, _) => panic!("flush or close failure should be reported at the flush stage: {error:?}"),
    }
}
