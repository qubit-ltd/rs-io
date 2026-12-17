// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::sync::Arc;

use crate::Input;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::traits::validate_read_count;

/// Input wrapper that exposes at most a fixed number of items.
/// Confirmed read prefixes reduce the remaining limit. An unknown stream
/// position is latched until the input and remaining limit are reconciled.
///
/// # Examples
///
/// ```
/// use qubit_io::LimitInput;
/// use qubit_io::Input;
///
/// let mut input = LimitInput::new(std::io::empty(), 3);
/// assert_eq!(input.remaining(), 3);
/// assert_eq!(input.read(&mut [0_u8; 1]).unwrap(), 0);
/// ```
///
/// # Type Parameters
///
/// * `I` - Wrapped input type.
#[must_use]
#[derive(Debug)]
pub struct LimitInput<I> {
    /// Input constrained by this wrapper.
    inner: I,
    /// Number of items still exposed.
    remaining: u64,
    /// Original uncertainty that must be reconciled before another read.
    recovery_error: Option<Arc<TransferError>>,
}

impl<I> LimitInput<I> {
    /// Creates an input that exposes at most `limit` items.
    ///
    /// # Parameters
    ///
    /// - `inner`: Input constrained by this wrapper.
    /// - `limit`: Maximum number of items the wrapper exposes.
    ///
    /// # Returns
    ///
    /// Returns a wrapper with `limit` remaining items.
    #[inline(always)]
    pub const fn new(inner: I, limit: u64) -> Self {
        Self {
            inner,
            remaining: limit,
            recovery_error: None,
        }
    }

    /// Returns the number of items still exposed by this wrapper.
    ///
    /// # Returns
    ///
    /// Returns the remaining number of items this wrapper can expose.
    #[inline(always)]
    #[must_use]
    pub const fn remaining(&self) -> u64 {
        self.remaining
    }

    /// Reconciles the inner input and installs its known remaining limit.
    ///
    /// Call this only after external recovery has established the inner
    /// stream position and the number of items still permitted. This clears a
    /// lock created by an `AtLeast` read error.
    ///
    /// # Parameters
    ///
    /// - `remaining`: Correct item limit after the inner stream is reconciled.
    pub fn recover_with_remaining(&mut self, remaining: u64) {
        self.remaining = remaining;
        self.recovery_error = None;
    }

    /// Returns the input, its remaining limit, and any unresolved failure.
    ///
    /// Use this after an uncertain read to reconcile the underlying input
    /// without losing the cause that locked this wrapper.
    ///
    /// # Returns
    ///
    /// The wrapped input, remaining limit and optional recovery cause.
    pub fn into_parts(self) -> (I, u64, Option<Arc<TransferError>>) {
        (self.inner, self.remaining, self.recovery_error)
    }

    /// Returns a shared reference to the wrapped input.
    ///
    /// # Returns
    ///
    /// Returns the wrapped input without allowing mutation.
    #[inline(always)]
    #[must_use = "use the wrapped input through the returned reference"]
    pub const fn inner(&self) -> &I {
        &self.inner
    }

    /// Returns mutable access to the wrapped input.
    ///
    /// Reads made through the returned reference bypass the remaining-item
    /// limit and do not change [`Self::remaining`].
    ///
    /// # Returns
    ///
    /// Returns mutable access to the wrapped input.
    #[inline(always)]
    #[must_use = "use the wrapped input through the returned reference"]
    pub fn inner_mut(&mut self) -> &mut I {
        &mut self.inner
    }

    /// Consumes this wrapper and returns the wrapped input.
    ///
    /// # Returns
    ///
    /// Returns the wrapped input.
    #[inline(always)]
    #[must_use]
    pub fn into_inner(self) -> I {
        self.inner
    }
}

impl<I> Input for LimitInput<I>
where
    I: Input,
{
    /// Item type exposed by the limited input.
    type Item = I::Item;

    /// Returns the wrapped input's buffering declaration.
    ///
    /// # Returns
    ///
    /// Returns whether the wrapped input reports itself as buffered.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        self.inner.is_buffered()
    }

    /// Reads only the still-exposed prefix of the requested item range.
    ///
    /// # Parameters
    ///
    /// - `output`: Destination item slice.
    /// - `index`: Starting destination index.
    /// - `count`: Maximum number of items requested.
    ///
    /// # Returns
    ///
    /// Returns the number of items read within the remaining limit.
    ///
    /// # Errors
    ///
    /// Returns an error from the wrapped input, including
    /// [`std::io::ErrorKind::InvalidData`] when it reports an impossible count.
    /// Any confirmed prefix reduces the remaining limit; an uncertain prefix
    /// also locks subsequent reads until the input is reconciled.
    ///
    /// An overreported count returns [`std::io::ErrorKind::InvalidData`] with
    /// `AtLeast(0)` progress and locks subsequent reads until recovery.
    ///
    /// # Safety
    ///
    /// `index..index + count` must be a valid range in `output`.
    #[inline]
    unsafe fn read_unchecked(
        &mut self,
        output: &mut [Self::Item],
        index: usize,
        count: usize,
    ) -> TransferResult<usize> {
        if let Some(cause) = &self.recovery_error {
            return Err(TransferError::recovery_required(Arc::clone(cause)));
        }
        if self.remaining == 0 || count == 0 {
            return Ok(0);
        }
        let requested = usize::try_from(self.remaining).unwrap_or(usize::MAX).min(count);
        let read = match self
            .inner
            .read(&mut output[index..index + requested])
            .map_err(|error| error.with_accumulated_progress(0, requested))
        {
            Ok(read) => read,
            Err(error) => {
                let progress = error.progress();
                let confirmed = match progress {
                    TransferProgress::Exact(count) | TransferProgress::AtLeast(count) => count,
                };
                self.remaining -= u64::try_from(confirmed).unwrap_or(u64::MAX);
                if matches!(progress, TransferProgress::AtLeast(_))
                    || matches!(&error, TransferError::RecoveryRequired { .. })
                {
                    let cause = Arc::new(error);
                    self.recovery_error = Some(Arc::clone(&cause));
                    return Err(TransferError::RecoveryRequired { cause, progress });
                }
                return Err(error);
            }
        };
        if let Err(error) = validate_read_count(read, requested) {
            let cause = Arc::new(TransferError::from_io(error, TransferProgress::AtLeast(0)));
            self.recovery_error = Some(Arc::clone(&cause));
            return Err(TransferError::RecoveryRequired {
                cause,
                progress: TransferProgress::AtLeast(0),
            });
        }
        self.remaining -= u64::try_from(read).unwrap_or(u64::MAX);
        Ok(read)
    }
}
