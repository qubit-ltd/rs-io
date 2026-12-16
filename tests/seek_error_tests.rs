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

use qubit_io::SeekError;
use qubit_io::SeekErrorStage;
use qubit_io::TransferError;
use qubit_io::TransferProgress;

#[test]
fn test_seek_error_records_stage_known_positions_and_cause() {
    let failure = SeekError::branch(
        IoError::new(ErrorKind::PermissionDenied, "branch seek failed"),
        Some(12),
        None,
    );

    assert_eq!(failure.stage(), SeekErrorStage::Branch);
    assert_eq!(failure.primary_position(), Some(12));
    assert_eq!(failure.branch_position(), None);
    assert_eq!(failure.kind(), ErrorKind::PermissionDenied);
    assert_eq!(failure.raw_io_error().unwrap().to_string(), "branch seek failed");
    assert_eq!(Error::source(&failure).unwrap().to_string(), "branch seek failed");
}

#[test]
fn test_seek_error_retains_drain_transfer_error() {
    let transfer_error = TransferError::from_io(
        IoError::new(ErrorKind::BrokenPipe, "drain failed"),
        TransferProgress::Exact(3),
    );
    let failure = SeekError::drain(transfer_error, Some(7), Some(6));

    assert_eq!(failure.stage(), SeekErrorStage::Drain);
    assert_eq!(failure.primary_position(), Some(7));
    assert_eq!(failure.branch_position(), Some(6));
    assert_eq!(failure.transfer_error().unwrap().progress(), TransferProgress::Exact(3));
    assert_eq!(failure.kind(), ErrorKind::BrokenPipe);
}

#[test]
fn test_seek_error_primary_failure_preserves_both_known_positions() {
    let failure = SeekError::primary(
        IoError::new(ErrorKind::PermissionDenied, "primary seek failed"),
        None,
        Some(9),
    );

    assert_eq!(failure.stage(), SeekErrorStage::Primary);
    assert_eq!(failure.primary_position(), None);
    assert_eq!(failure.branch_position(), Some(9));
    assert_eq!(failure.raw_io_error().unwrap().to_string(), "primary seek failed");
}
