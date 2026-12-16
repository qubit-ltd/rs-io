// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::error::Error;
use std::fmt::Display;
use std::fmt::Formatter;
use std::io;

use crate::SeekErrorStage;
use crate::TransferError;

/// A failed seek that preserves its stage, known positions, and cause.
///
/// `None` means the corresponding position could not be confirmed. This is
/// distinct from position zero. A drain failure carries the structured
/// transfer error that prevented seeking; primary and branch failures retain
/// their original I/O error.
///
/// # Examples
///
/// ```
/// use qubit_io::SeekError;
/// use qubit_io::SeekErrorStage;
///
/// let error = SeekError::branch(
///     std::io::Error::other("branch seek failed"),
///     Some(12),
///     None,
/// );
/// assert_eq!(error.stage(), SeekErrorStage::Branch);
/// assert_eq!(error.primary_position(), Some(12));
/// assert_eq!(error.branch_position(), None);
/// ```
#[derive(Debug)]
pub enum SeekError {
    /// Earlier output could not be delivered before the seek began.
    Drain {
        /// The transfer failure that stopped the drain.
        cause: TransferError,
        /// The known primary position, if it was queried successfully.
        primary_position: Option<u64>,
        /// The known branch position, if it was queried successfully.
        branch_position: Option<u64>,
    },
    /// Seeking the primary stream failed.
    Primary {
        /// The underlying seek failure.
        cause: io::Error,
        /// The primary position if it remains known after the failure.
        primary_position: Option<u64>,
        /// The branch position if it was known when the primary seek failed.
        branch_position: Option<u64>,
    },
    /// Seeking the branch failed after the primary stream moved.
    Branch {
        /// The underlying branch seek failure.
        cause: io::Error,
        /// The primary position after its successful seek.
        primary_position: Option<u64>,
        /// The branch position if it remains known after the failure.
        branch_position: Option<u64>,
    },
}

impl SeekError {
    /// Creates an error for a drain that prevented a seek operation.
    ///
    /// # Parameters
    ///
    /// - `cause`: Structured failure returned while draining pending data.
    /// - `primary_position`: Confirmed primary position after the drain.
    /// - `branch_position`: Confirmed branch position after the drain.
    ///
    /// # Returns
    ///
    /// A drain-stage seek error retaining both known positions and the
    /// structured transfer cause.
    #[must_use]
    #[inline]
    pub const fn drain(cause: TransferError, primary_position: Option<u64>, branch_position: Option<u64>) -> Self {
        Self::Drain {
            cause,
            primary_position,
            branch_position,
        }
    }

    /// Creates an error for a failed primary-stream seek.
    ///
    /// # Parameters
    ///
    /// - `cause`: I/O cause returned by the primary stream.
    /// - `primary_position`: Confirmed primary position after failure.
    /// - `branch_position`: Confirmed branch position after failure.
    ///
    /// # Returns
    ///
    /// A primary-stage seek error. `None` records that the post-failure
    /// position could not be confirmed.
    #[must_use]
    #[inline]
    pub const fn primary(cause: io::Error, primary_position: Option<u64>, branch_position: Option<u64>) -> Self {
        Self::Primary {
            cause,
            primary_position,
            branch_position,
        }
    }

    /// Creates an error for a failed branch seek after the primary moved.
    ///
    /// # Parameters
    ///
    /// - `cause`: I/O cause returned by the branch stream.
    /// - `primary_position`: Confirmed primary position after its seek.
    /// - `branch_position`: Confirmed branch position after failure.
    ///
    /// # Returns
    ///
    /// A branch-stage seek error with independently confirmed primary and
    /// branch positions.
    #[must_use]
    #[inline]
    pub const fn branch(cause: io::Error, primary_position: Option<u64>, branch_position: Option<u64>) -> Self {
        Self::Branch {
            cause,
            primary_position,
            branch_position,
        }
    }

    /// Returns the operation stage that failed.
    ///
    /// # Returns
    ///
    /// The drain, primary, or branch stage represented by this error.
    #[must_use]
    #[inline]
    pub const fn stage(&self) -> SeekErrorStage {
        match self {
            Self::Drain { .. } => SeekErrorStage::Drain,
            Self::Primary { .. } => SeekErrorStage::Primary,
            Self::Branch { .. } => SeekErrorStage::Branch,
        }
    }

    /// Returns the confirmed primary position after the failed operation.
    ///
    /// # Returns
    ///
    /// `Some` contains the confirmed primary position; `None` means it is
    /// unknown after the failure.
    #[must_use]
    #[inline]
    pub const fn primary_position(&self) -> Option<u64> {
        match self {
            Self::Drain { primary_position, .. }
            | Self::Primary { primary_position, .. }
            | Self::Branch { primary_position, .. } => *primary_position,
        }
    }

    /// Returns the confirmed branch position after the failed operation.
    ///
    /// # Returns
    ///
    /// `Some` contains the confirmed branch position; `None` means it was not
    /// queried or could not be confirmed.
    #[must_use]
    #[inline]
    pub const fn branch_position(&self) -> Option<u64> {
        match self {
            Self::Drain { branch_position, .. }
            | Self::Primary { branch_position, .. }
            | Self::Branch { branch_position, .. } => *branch_position,
        }
    }

    /// Returns the nested transfer failure when draining stopped the seek.
    ///
    /// # Returns
    ///
    /// `Some` contains the drain failure; primary and branch seek failures
    /// return `None`.
    #[must_use]
    #[inline]
    pub const fn transfer_error(&self) -> Option<&TransferError> {
        match self {
            Self::Drain { cause, .. } => Some(cause),
            Self::Primary { .. } | Self::Branch { .. } => None,
        }
    }

    /// Returns the original I/O cause for a primary or branch seek failure.
    ///
    /// # Returns
    ///
    /// `Some` contains the raw cause, recursively searching a drain failure;
    /// `None` means no raw I/O cause was retained.
    #[must_use]
    #[inline]
    pub fn raw_io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Drain { cause, .. } => cause.raw_io_error(),
            Self::Primary { cause, .. } | Self::Branch { cause, .. } => Some(cause),
        }
    }

    /// Returns the error kind of the most relevant underlying cause.
    ///
    /// # Returns
    ///
    /// The kind of the transfer failure or direct seek cause.
    #[must_use]
    #[inline]
    pub fn kind(&self) -> io::ErrorKind {
        match self {
            Self::Drain { cause, .. } => cause.kind(),
            Self::Primary { cause, .. } | Self::Branch { cause, .. } => cause.kind(),
        }
    }
}

impl Display for SeekError {
    /// Formats the failed seek stage and the available position information.
    ///
    /// # Parameters
    ///
    /// - `formatter`: Destination formatter.
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Drain {
                cause,
                primary_position,
                branch_position,
            } => write!(
                formatter,
                "could not seek because draining failed (primary position {primary_position:?}, branch position {branch_position:?}): {cause}",
            ),
            Self::Primary {
                cause,
                primary_position,
                branch_position,
            } => write!(
                formatter,
                "primary seek failed (primary position {primary_position:?}, branch position {branch_position:?}): {cause}",
            ),
            Self::Branch {
                cause,
                primary_position,
                branch_position,
            } => write!(
                formatter,
                "branch seek failed (primary position {primary_position:?}, branch position {branch_position:?}): {cause}",
            ),
        }
    }
}

impl Error for SeekError {
    /// Exposes the transfer error or original I/O error that stopped seeking.
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Drain { cause, .. } => Some(cause),
            Self::Primary { cause, .. } | Self::Branch { cause, .. } => Some(cause),
        }
    }
}
