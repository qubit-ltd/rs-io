// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::fmt::Display;
use std::fmt::Formatter;

/// Describes the continuous prefix transferred before an I/O operation failed.
///
/// `Exact(n)` means exactly `n` items were transferred by the current
/// operation. `AtLeast(n)` means the first `n` items are confirmed, but later
/// effects are unknown. The unit is the item type accepted by the operation.
///
/// # Examples
///
/// ```
/// use qubit_io::TransferProgress;
///
/// let previous = TransferProgress::Exact(4);
/// let failed_step = TransferProgress::AtLeast(2);
/// assert_eq!(previous.checked_add(failed_step), Some(TransferProgress::AtLeast(6)));
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TransferProgress {
    /// Confirms that exactly this many items were transferred.
    Exact(#[doc = "Number of transferred items."] usize),
    /// Confirms this many leading items while leaving later effects unknown.
    AtLeast(#[doc = "Minimum number of transferred items."] usize),
}

impl TransferProgress {
    /// Adds progress from consecutive operation steps without losing certainty.
    ///
    /// The result is `Exact` only when both inputs are exact. Arithmetic
    /// overflow returns `None`, allowing the caller to report invalid
    /// accounting without wrapping the confirmed count.
    ///
    /// # Parameters
    ///
    /// - `next`: Progress reported by the next operation step.
    ///
    /// # Returns
    ///
    /// `Some` contains the safely accumulated progress; `None` indicates that
    /// the confirmed item count overflowed `usize`.
    #[must_use]
    #[inline]
    pub const fn checked_add(self, next: Self) -> Option<Self> {
        let (current_count, current_exact) = match self {
            Self::Exact(count) => (count, true),
            Self::AtLeast(count) => (count, false),
        };
        let (next_count, next_exact) = match next {
            Self::Exact(count) => (count, true),
            Self::AtLeast(count) => (count, false),
        };
        let Some(count) = current_count.checked_add(next_count) else {
            return None;
        };
        if current_exact && next_exact {
            Some(Self::Exact(count))
        } else {
            Some(Self::AtLeast(count))
        }
    }
}

impl Display for TransferProgress {
    /// Formats the certainty and item count for diagnostics.
    ///
    /// # Parameters
    ///
    /// - `formatter`: Destination formatter.
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exact(count) => write!(formatter, "exactly {count} items"),
            Self::AtLeast(count) => write!(formatter, "at least {count} items"),
        }
    }
}
