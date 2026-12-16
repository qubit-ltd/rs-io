// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use qubit_io::TransferProgress;

#[test]
fn test_transfer_progress_accumulates_exact_and_lower_bound_counts() {
    assert_eq!(
        TransferProgress::Exact(4).checked_add(TransferProgress::Exact(2)),
        Some(TransferProgress::Exact(6)),
    );
    assert_eq!(
        TransferProgress::Exact(4).checked_add(TransferProgress::AtLeast(2)),
        Some(TransferProgress::AtLeast(6)),
    );
    assert_eq!(
        TransferProgress::AtLeast(4).checked_add(TransferProgress::Exact(2)),
        Some(TransferProgress::AtLeast(6)),
    );
    assert_eq!(
        TransferProgress::Exact(usize::MAX).checked_add(TransferProgress::Exact(1)),
        None,
    );
}
