// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::sync::Arc;

use crate::Output;
use crate::TransferError;
use crate::TransferProgress;
use crate::TransferResult;
use crate::traits::validate_write_count;

/// Output wrapper that accepts at most a fixed number of items.
/// Confirmed write prefixes reduce the remaining limit. An unknown stream
/// position is latched until the output and remaining limit are reconciled.
///
/// # Examples
///
/// ```
/// use qubit_io::LimitOutput;
/// use qubit_io::Output;
///
/// let mut output = LimitOutput::new(Vec::new(), 2);
/// assert_eq!(Output::write(&mut output, b"abc").unwrap(), 2);
/// assert_eq!(output.remaining(), 0);
/// assert_eq!(output.into_inner(), b"ab");
/// ```
///
/// # Type Parameters
///
/// * `O` - Wrapped output type.
#[must_use]
#[derive(Debug)]
pub struct LimitOutput<O> {
    /// Output constrained by this wrapper.
    inner: O,
    /// Number of items still accepted.
    remaining: u64,
    /// Original uncertainty that must be reconciled before another write.
    recovery_error: Option<Arc<TransferError>>,
}

impl<O> LimitOutput<O> {
    /// Creates an output that accepts at most `limit` items.
    ///
    /// # Parameters
    ///
    /// - `inner`: Output constrained by this wrapper.
    /// - `limit`: Maximum number of items the wrapper accepts.
    ///
    /// # Returns
    ///
    /// Returns a wrapper with `limit` remaining items.
    #[inline(always)]
    pub const fn new(inner: O, limit: u64) -> Self {
        Self {
            inner,
            remaining: limit,
            recovery_error: None,
        }
    }

    /// Returns the number of items still accepted by this wrapper.
    ///
    /// # Returns
    ///
    /// Returns the remaining number of items this wrapper can accept.
    #[inline(always)]
    #[must_use]
    pub const fn remaining(&self) -> u64 {
        self.remaining
    }

    /// Reconciles the inner output and installs its known remaining limit.
    ///
    /// Call this only after external recovery has established the inner
    /// stream state and the number of items still permitted. This clears a
    /// lock created by an `AtLeast` write error.
    ///
    /// # Parameters
    ///
    /// - `remaining`: Correct item limit after the inner stream is reconciled.
    pub fn recover_with_remaining(&mut self, remaining: u64) {
        self.remaining = remaining;
        self.recovery_error = None;
    }

    /// Returns the output, its remaining limit, and any unresolved failure.
    ///
    /// Use this after an uncertain write to reconcile the underlying output
    /// without losing the cause that locked this wrapper.
    ///
    /// # Returns
    ///
    /// The wrapped output, remaining limit and optional recovery cause.
    pub fn into_parts(self) -> (O, u64, Option<Arc<TransferError>>) {
        (self.inner, self.remaining, self.recovery_error)
    }

    /// Returns a shared reference to the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns the wrapped output without allowing mutation.
    #[inline(always)]
    #[must_use]
    pub const fn inner(&self) -> &O {
        &self.inner
    }

    /// Returns mutable access to the wrapped output.
    ///
    /// Writes made through the returned reference bypass the remaining-item
    /// limit and do not change [`Self::remaining`].
    ///
    /// # Returns
    ///
    /// Returns mutable access to the wrapped output.
    #[inline(always)]
    #[must_use]
    pub fn inner_mut(&mut self) -> &mut O {
        &mut self.inner
    }

    /// Consumes this wrapper and returns the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns the wrapped output.
    #[inline(always)]
    #[must_use]
    pub fn into_inner(self) -> O {
        self.inner
    }
}

impl<O> Output for LimitOutput<O>
where
    O: Output,
{
    /// Item type accepted by the limited output.
    type Item = O::Item;

    /// Returns the wrapped output's buffering declaration.
    ///
    /// # Returns
    ///
    /// Returns whether the wrapped output reports itself as buffered.
    #[inline(always)]
    fn is_buffered(&self) -> bool {
        self.inner.is_buffered()
    }

    /// Writes only the still-accepted prefix of the requested item range.
    ///
    /// # Parameters
    ///
    /// - `input`: Source item slice.
    /// - `index`: Starting source index.
    /// - `count`: Maximum number of items offered.
    ///
    /// # Returns
    ///
    /// Returns the number of items written within the remaining limit.
    ///
    /// # Errors
    ///
    /// Returns an error from the wrapped output, including
    /// [`std::io::ErrorKind::InvalidData`] when it reports an impossible count.
    /// Any confirmed prefix reduces the remaining limit; an uncertain prefix
    /// also locks subsequent writes until the output is reconciled.
    ///
    /// An overreported count returns [`std::io::ErrorKind::InvalidData`] with
    /// `AtLeast(0)` progress and locks subsequent writes until recovery.
    ///
    /// # Safety
    ///
    /// `index..index + count` must be a valid range in `input`.
    #[inline]
    unsafe fn write_unchecked(&mut self, input: &[Self::Item], index: usize, count: usize) -> TransferResult<usize> {
        if let Some(cause) = &self.recovery_error {
            return Err(TransferError::recovery_required(Arc::clone(cause)));
        }
        if self.remaining == 0 || count == 0 {
            return Ok(0);
        }
        let requested = usize::try_from(self.remaining).unwrap_or(usize::MAX).min(count);
        let written = match self
            .inner
            .write(&input[index..index + requested])
            .map_err(|error| error.with_accumulated_progress(0, requested))
        {
            Ok(written) => written,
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
        if let Err(error) = validate_write_count(written, requested) {
            let cause = Arc::new(TransferError::from_io(error, TransferProgress::AtLeast(0)));
            self.recovery_error = Some(Arc::clone(&cause));
            return Err(TransferError::RecoveryRequired {
                cause,
                progress: TransferProgress::AtLeast(0),
            });
        }
        self.remaining -= u64::try_from(written).unwrap_or(u64::MAX);
        Ok(written)
    }

    /// Flushes the wrapped output.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after the wrapped output is flushed.
    ///
    /// # Errors
    ///
    /// Returns an error reported by the wrapped output.
    #[inline(always)]
    fn flush(&mut self) -> TransferResult<()> {
        self.inner.flush()
    }
}
