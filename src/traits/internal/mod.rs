// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Internal helpers that enforce synchronous and asynchronous I/O contracts.

#[cfg(any(feature = "futures-io", feature = "tokio"))]
mod async_contract_error;
mod io_contract;

#[cfg(any(feature = "futures-io", feature = "tokio"))]
pub(crate) use io_contract::normalize_async_error;
pub(crate) use io_contract::validate_read_count;
pub(crate) use io_contract::validate_write_count;
