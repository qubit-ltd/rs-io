// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! # Qubit IO
//!
//! Runtime-neutral synchronous and asynchronous item-stream I/O for Rust.
//!
//! [`Input`] and [`Output`] model synchronous item transfer. [`AsyncInput`] and
//! [`AsyncOutput`] expose the same boundary through `Pin` and `Poll` without
//! selecting an executor. Standard-library byte streams implement the
//! synchronous traits automatically; optional newtypes bridge Tokio and
//! `futures-io` asynchronous streams without overlapping blanket impls.
//! [`ByteInput`], [`ByteOutput`], [`AsyncByteInput`], and [`AsyncByteOutput`]
//! name byte-stream bounds. [`CharInput`], [`CharOutput`], [`AsyncCharInput`],
//! and [`AsyncCharOutput`] name streams of Unicode scalar values.
//! [`AsyncClose`] represents a real close operation rather than a flush.
//! Named futures preserve multi-poll progress, while [`PinnedAsyncInputExt`]
//! and [`PinnedAsyncOutputExt`] support pinned `!Unpin` values and trait
//! objects. Async implementations must register the current waker before
//! returning `Pending`, transfer no items on `Pending` or errors, and prevent
//! `WouldBlock` and `Interrupted` from crossing the trait boundary.
//!
//! Item-oriented buffering includes [`BufferedInput`], [`BufferedOutput`],
//! [`AsyncBufferedInput`], and [`AsyncBufferedOutput`]. Limit, counting, and
//! checksum wrappers are available for both operation modes. The optional
//! `digest` feature adds fixed-output content digests and helpers that read
//! from the current position until a nonempty read returns the first `Ok(0)`.
//! Binary and text codecs remain in sibling crates.
//! Buffered refill operations stop on the first read for a nonempty request
//! that returns zero; this reports no data for that call and may be temporary,
//! so it does not prove permanent EOF.
//!
//! The concrete trait definitions and wrapper types live in dedicated modules
//! and are re-exported from the crate root for ergonomic use.

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme_en {}

#[cfg(doctest)]
#[doc = include_str!("../README.zh_CN.md")]
mod readme_zh_cn {}

#[cfg(doctest)]
#[doc = include_str!("../doc/user_guide.md")]
mod guide_en {}

#[cfg(doctest)]
#[doc = include_str!("../doc/user_guide.zh_CN.md")]
mod guide_zh_cn {}

#[cfg(test)]
mod tests;

// qubit-style: allow coverage-cfg
mod adapters;
mod async_io;
pub mod buffered;
mod capacity_const;
mod seek_error;
mod seek_error_stage;
pub mod std_io;
mod traits;
mod transfer_error;
mod transfer_progress;
mod util;
mod wrappers;

pub use adapters::BoxAsyncInput;
pub use adapters::BoxAsyncOutput;
pub use adapters::BoxInput;
pub use adapters::BoxOutput;
pub use adapters::ExactReadProgress;
pub use adapters::ExactWriteProgress;
#[cfg(feature = "futures-io")]
pub use adapters::FuturesAsyncRead;
#[cfg(feature = "futures-io")]
pub use adapters::FuturesAsyncWrite;
#[cfg(feature = "futures-io")]
pub use adapters::FuturesInput;
#[cfg(feature = "futures-io")]
pub use adapters::FuturesOutput;
pub use adapters::InputRef;
pub use adapters::OutputRef;
pub use adapters::StdRead;
pub use adapters::StdWrite;
#[cfg(feature = "tokio")]
pub use adapters::TokioAsyncRead;
#[cfg(feature = "tokio")]
pub use adapters::TokioAsyncWrite;
#[cfg(feature = "tokio")]
pub use adapters::TokioInput;
#[cfg(feature = "tokio")]
pub use adapters::TokioOutput;
pub use async_io::AsyncDrainState;
pub use async_io::CloseFuture;
#[cfg(feature = "digest")]
pub use async_io::DigestAllFuture;
pub use async_io::FlushFuture;
pub use async_io::ReadExactFuture;
pub use async_io::ReadFullyFuture;
pub use async_io::ReadFuture;
pub use async_io::WriteFullyFuture;
pub use async_io::WriteFuture;
pub use buffered::AsyncBufferedInput;
pub use buffered::AsyncBufferedOutput;
pub use buffered::Buffer;
pub use buffered::BufferedInput;
pub use buffered::BufferedOutput;
pub use buffered::BufferedOutputRecovery;
pub use buffered::EnsuredBufferedInput;
pub use buffered::EnsuredBufferedOutput;
pub use capacity_const::DEFAULT_BUFFER_CAPACITY;
pub use capacity_const::DEFAULT_COMPARE_BUFFER_SIZE;
pub use capacity_const::DEFAULT_COPY_BUFFER_SIZE;
pub use seek_error::SeekError;
pub use seek_error_stage::SeekErrorStage;
pub use traits::AsyncByteInput;
pub use traits::AsyncByteOutput;
pub use traits::AsyncCharInput;
pub use traits::AsyncCharOutput;
pub use traits::AsyncClose;
pub use traits::AsyncInput;
pub use traits::AsyncOutput;
pub use traits::ByteInput;
pub use traits::ByteOutput;
pub use traits::CharInput;
pub use traits::CharOutput;
pub use traits::Input;
pub use traits::Output;
pub use traits::PinnedAsyncInputExt;
pub use traits::PinnedAsyncOutputExt;
pub use traits::Seekable;
pub use traits::SeekableByteInput;
pub use traits::SeekableByteOutput;
pub use traits::SeekableCharInput;
pub use traits::SeekableCharOutput;
pub use traits::SeekableInput;
pub use traits::SeekableOutput;
pub use transfer_error::TransferError;
pub use transfer_error::TransferResult;
pub use transfer_progress::TransferProgress;
pub use util::Streams;
#[cfg(coverage)]
#[doc(hidden)]
pub use util::coverage_add_item_count_overflow;
#[cfg(coverage)]
#[doc(hidden)]
pub use util::coverage_fail_next_add_item_count;
#[cfg(coverage)]
#[doc(hidden)]
pub use util::coverage_fail_next_reserve;
#[cfg(coverage)]
#[doc(hidden)]
pub use util::coverage_fail_next_string_reserve;
#[cfg(coverage)]
#[doc(hidden)]
pub use util::coverage_fail_reserve_above;
#[cfg(coverage)]
#[doc(hidden)]
pub use util::coverage_fail_reserve_after;
#[cfg(coverage)]
#[doc(hidden)]
pub use util::coverage_reset_add_item_count_hooks;
#[cfg(coverage)]
#[doc(hidden)]
pub use util::coverage_reset_reserve_hooks;
pub use wrappers::AsyncChecksumInput;
pub use wrappers::AsyncChecksumOutput;
pub use wrappers::AsyncCountingInput;
pub use wrappers::AsyncCountingOutput;
#[cfg(feature = "digest")]
pub use wrappers::AsyncDigestInput;
#[cfg(feature = "digest")]
pub use wrappers::AsyncDigestOutput;
pub use wrappers::AsyncLimitInput;
pub use wrappers::AsyncLimitOutput;
pub use wrappers::ChecksumInput;
pub use wrappers::ChecksumOutput;
pub use wrappers::CountingInput;
pub use wrappers::CountingOutput;
#[cfg(feature = "digest")]
pub use wrappers::DigestInput;
#[cfg(feature = "digest")]
pub use wrappers::DigestOutput;
pub use wrappers::LimitInput;
pub use wrappers::LimitOutput;
pub use wrappers::PositionGuard;
pub use wrappers::SyncSeekTeeInput;
pub use wrappers::TeeInput;
pub use wrappers::TeeOutput;
