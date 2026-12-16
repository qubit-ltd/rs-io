// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Adapters between Qubit I/O traits and boxed, borrowed, futures-io, or Tokio
//! values.

mod box_async_input;
mod box_async_output;
mod box_input;
mod box_output;
mod exact_read_progress;
mod exact_write_progress;
#[cfg(feature = "futures-io")]
mod futures_async_read;
#[cfg(feature = "futures-io")]
mod futures_async_write;
#[cfg(feature = "futures-io")]
mod futures_input;
#[cfg(feature = "futures-io")]
mod futures_output;
mod input_ref;
mod output_ref;
mod std_read;
mod std_write;
#[cfg(feature = "tokio")]
mod tokio_async_read;
#[cfg(feature = "tokio")]
mod tokio_async_write;
#[cfg(feature = "tokio")]
mod tokio_input;
#[cfg(feature = "tokio")]
mod tokio_output;

pub use box_async_input::BoxAsyncInput;
pub use box_async_output::BoxAsyncOutput;
pub use box_input::BoxInput;
pub use box_output::BoxOutput;
pub use exact_read_progress::ExactReadProgress;
pub use exact_write_progress::ExactWriteProgress;
#[cfg(feature = "futures-io")]
pub use futures_async_read::FuturesAsyncRead;
#[cfg(feature = "futures-io")]
pub use futures_async_write::FuturesAsyncWrite;
#[cfg(feature = "futures-io")]
pub use futures_input::FuturesInput;
#[cfg(feature = "futures-io")]
pub use futures_output::FuturesOutput;
pub use input_ref::InputRef;
pub use output_ref::OutputRef;
pub use std_read::StdRead;
pub use std_write::StdWrite;
#[cfg(feature = "tokio")]
pub use tokio_async_read::TokioAsyncRead;
#[cfg(feature = "tokio")]
pub use tokio_async_write::TokioAsyncWrite;
#[cfg(feature = "tokio")]
pub use tokio_input::TokioInput;
#[cfg(feature = "tokio")]
pub use tokio_output::TokioOutput;
