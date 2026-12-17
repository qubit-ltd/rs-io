// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
mod async_checksum_input_tests;
mod async_checksum_output_tests;
mod async_counting_input_tests;
mod async_counting_output_tests;
#[cfg(feature = "digest")]
mod async_digest_input_tests;
#[cfg(feature = "digest")]
mod async_digest_output_tests;
mod async_limit_input_tests;
mod async_limit_output_tests;
mod async_stream_wrappers_tests;
mod checksum_input_tests;
mod checksum_output_tests;
mod counting_input_tests;
mod counting_output_tests;
#[cfg(feature = "digest")]
mod digest_input_tests;
#[cfg(feature = "digest")]
mod digest_output_tests;
#[cfg(feature = "digest")]
mod digest_support_tests;
mod limit_input_tests;
mod limit_output_tests;
mod position_guard_tests;
mod stateful_overreport_tests;
mod support_tests;
mod sync_seek_tee_input_tests;
mod tee_input_tests;
mod tee_output_tests;
