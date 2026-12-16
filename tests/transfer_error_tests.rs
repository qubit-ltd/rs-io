// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::error::Error;
use std::io::Error as IoError;
use std::io::ErrorKind;
use std::sync::Arc;

use qubit_io::TransferError;
use qubit_io::TransferProgress;

#[test]
fn test_transfer_error_preserves_raw_os_error_and_progress() {
    let cause = IoError::from_raw_os_error(5);
    let expected_kind = cause.kind();
    let failure = TransferError::from_io(cause, TransferProgress::Exact(2));

    assert_eq!(failure.progress(), TransferProgress::Exact(2));
    assert_eq!(failure.kind(), expected_kind);
    assert_eq!(failure.raw_io_error().unwrap().raw_os_error(), Some(5));
    assert_eq!(
        Error::source(&failure).unwrap().to_string(),
        failure.raw_io_error().unwrap().to_string()
    );
}

#[test]
fn test_transfer_error_retains_nested_drain_failure() {
    let inner = TransferError::from_io(
        IoError::new(ErrorKind::BrokenPipe, "buffer drain stopped"),
        TransferProgress::Exact(2),
    );
    let failure = TransferError::drain(inner, TransferProgress::Exact(0));

    assert_eq!(failure.progress(), TransferProgress::Exact(0));
    assert_eq!(failure.kind(), ErrorKind::BrokenPipe);
    assert_eq!(failure.raw_io_error().unwrap().kind(), ErrorKind::BrokenPipe);
    assert_eq!(
        Error::source(&failure).unwrap().to_string(),
        "I/O failed after exactly 2 items: buffer drain stopped"
    );
}

#[test]
fn test_transfer_error_keeps_flush_progress_separate() {
    let failure = TransferError::flush(
        IoError::new(ErrorKind::PermissionDenied, "flush rejected"),
        TransferProgress::Exact(6),
    );

    assert_eq!(failure.progress(), TransferProgress::Exact(6));
    assert_eq!(failure.kind(), ErrorKind::PermissionDenied);
    assert_eq!(failure.raw_io_error().unwrap().to_string(), "flush rejected");
}

#[test]
fn test_transfer_error_mirror_retains_both_causes_and_counts() {
    let primary = TransferError::from_io(
        IoError::new(ErrorKind::BrokenPipe, "primary failed"),
        TransferProgress::Exact(2),
    );
    let branch = TransferError::from_io(
        IoError::new(ErrorKind::PermissionDenied, "branch failed"),
        TransferProgress::Exact(1),
    );
    let failure = TransferError::mirror(
        Some(primary),
        Some(branch),
        TransferProgress::Exact(2),
        TransferProgress::Exact(1),
    )
    .unwrap();

    assert_eq!(failure.progress(), TransferProgress::Exact(2));
    assert_eq!(failure.mirrored_progress(), Some(TransferProgress::Exact(1)));
    assert_eq!(
        failure.primary_error().unwrap().raw_io_error().unwrap().to_string(),
        "primary failed"
    );
    assert_eq!(
        failure.branch_error().unwrap().raw_io_error().unwrap().to_string(),
        "branch failed"
    );
    assert_eq!(failure.kind(), ErrorKind::BrokenPipe);
    assert_eq!(
        Error::source(&failure).unwrap().to_string(),
        "I/O failed after exactly 2 items: primary failed"
    );
}

#[test]
fn test_transfer_error_mirror_can_expose_branch_as_source() {
    let branch = TransferError::from_io(
        IoError::new(ErrorKind::PermissionDenied, "branch failed"),
        TransferProgress::Exact(0),
    );
    let failure = TransferError::mirror(
        None,
        Some(branch),
        TransferProgress::Exact(0),
        TransferProgress::Exact(0),
    )
    .unwrap();

    assert_eq!(failure.kind(), ErrorKind::PermissionDenied);
    assert_eq!(
        Error::source(&failure).unwrap().to_string(),
        "I/O failed after exactly 0 items: branch failed"
    );
}

#[test]
fn test_transfer_error_rejects_mirror_without_a_cause() {
    let result = TransferError::mirror(None, None, TransferProgress::Exact(0), TransferProgress::Exact(0));

    assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidInput);
}

#[test]
fn test_transfer_error_recovery_required_retains_zero_progress_cause() {
    let cause = Arc::new(TransferError::from_io(
        IoError::new(ErrorKind::Interrupted, "stream state uncertain"),
        TransferProgress::Exact(2),
    ));
    let failure = TransferError::recovery_required(Arc::clone(&cause));

    assert_eq!(failure.progress(), TransferProgress::Exact(0));
    assert_eq!(failure.kind(), ErrorKind::Interrupted);
    assert_eq!(failure.recovery_cause().unwrap().progress(), TransferProgress::Exact(2));
    assert!(Arc::ptr_eq(
        &cause,
        match &failure {
            TransferError::RecoveryRequired { cause, .. } => cause,
            _ => unreachable!(),
        }
    ));
    assert_eq!(
        Error::source(&failure).unwrap().to_string(),
        "I/O failed after exactly 2 items: stream state uncertain"
    );
}
