// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Tests for vectored-buffer utility contracts.

use crate::util::checked_items;
use crate::util::requested_items;

#[test]
fn test_vectored_lengths_reject_overflow_without_io() {
    let error = requested_items([usize::MAX, 1].into_iter()).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn test_standard_descriptor_lengths_enforce_per_descriptor_limit() {
    let limit = u32::MAX as usize;
    assert_eq!(checked_items([limit].into_iter(), limit).unwrap(), limit);

    if let Some(over_limit) = limit.checked_add(1) {
        let error = checked_items([over_limit].into_iter(), limit).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);

        let error = checked_items([1, over_limit].into_iter(), limit).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }
}
