// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io;
use std::sync::Arc;

use crate::Output;
use crate::SeekError;
use crate::TransferError;
use crate::TransferProgress;
use crate::traits::validate_write_count;
use crate::wrappers::internal::shared_tee_error::shared_seek_error;
use crate::wrappers::internal::shared_tee_error::shared_transfer_error;

/// Writes the already-confirmed primary prefix without retrying `Interrupted`.
///
/// # Parameters
///
/// - `branch`: Output that receives the bytes already accepted by the primary.
/// - `input`: Confirmed primary prefix to mirror.
///
/// # Type Parameters
///
/// - `O`: Output used by the mirrored route.
pub(crate) fn mirror_write<O: Output>(branch: &mut O, input: &[O::Item]) -> Result<usize, TransferError> {
    let mut confirmed = 0;
    while confirmed < input.len() {
        match branch.write(&input[confirmed..]) {
            Ok(0) => {
                return Err(TransferError::from_io(
                    io::Error::from(io::ErrorKind::WriteZero),
                    TransferProgress::Exact(confirmed),
                ));
            }
            Ok(written) => {
                if let Err(error) = validate_write_count(written, input.len() - confirmed) {
                    return Err(TransferError::from_io(error, TransferProgress::AtLeast(confirmed)));
                }
                confirmed += written;
            }
            Err(error) => {
                return Err(error.with_accumulated_progress(confirmed, input.len() - confirmed));
            }
        }
    }
    Ok(confirmed)
}

/// Stores the first unresolved tee failure as a structured transfer error.
#[derive(Debug, Default)]
pub(crate) struct TeeFailure {
    /// First unresolved mirror or seek failure.
    error: Option<Arc<TransferError>>,
}

/// Operations for retaining and reporting unresolved tee failures.
impl TeeFailure {
    /// Creates a state that has not recorded a failure.
    #[must_use]
    #[inline]
    pub(crate) const fn new() -> Self {
        Self { error: None }
    }

    /// Reports a previously latched failure with zero progress.
    ///
    /// # Parameters
    ///
    /// This method has no parameters.
    #[inline]
    pub(crate) fn check(&self) -> Result<(), TransferError> {
        match &self.error {
            Some(error) => Err(TransferError::recovery_required(Arc::clone(error))),
            None => Ok(()),
        }
    }

    /// Returns whether a previous operation left the routes unreconciled.
    ///
    /// # Parameters
    ///
    /// This method has no parameters.
    #[inline]
    pub(crate) fn is_latched(&self) -> bool {
        self.error.is_some()
    }

    /// Builds a recovery rejection for the retained original failure.
    ///
    /// # Parameters
    ///
    /// This method has no parameters.
    #[inline]
    pub(crate) fn recovery_error(&self) -> Option<TransferError> {
        self.error
            .as_ref()
            .map(|cause| TransferError::recovery_required(Arc::clone(cause)))
    }

    /// Creates the first Mirror error and retains its structured cause.
    ///
    /// The returned error and the stored error each contain route-specific
    /// reporting nodes. Their source chains point to the same original route
    /// errors, so neither cause has to be cloned or flattened into a string.
    ///
    /// # Parameters
    ///
    /// - `primary`: Failure from the primary route, if it failed.
    /// - `branch`: Failure from the mirrored route, if it failed.
    /// - `progress`: Confirmed prefix transferred by the primary route.
    /// - `mirrored`: Confirmed prefix transferred by the mirrored route.
    pub(crate) fn mirror(
        &mut self,
        primary: Option<TransferError>,
        branch: Option<TransferError>,
        progress: TransferProgress,
        mirrored: TransferProgress,
    ) -> TransferError {
        let primary = primary.map(Arc::new);
        let branch = branch.map(Arc::new);
        let make = || {
            TransferError::mirror(
                primary.as_ref().map(|cause| shared_transfer_error(Arc::clone(cause))),
                branch.as_ref().map(|cause| shared_transfer_error(Arc::clone(cause))),
                progress,
                mirrored,
            )
            .expect("a mirror failure must have at least one cause")
        };
        let first = make();
        self.error = Some(Arc::new(make()));
        first
    }

    /// Latches a seek failure without losing its known-position diagnostics.
    ///
    /// # Parameters
    ///
    /// - `error`: Seek failure and position state to retain.
    pub(crate) fn record_seek(&mut self, error: SeekError) -> SeekError {
        if self.error.is_none() {
            let kind = error.kind();
            let error = Arc::new(error);
            self.error = Some(Arc::new(TransferError::from_io(
                io::Error::new(kind, shared_seek_error(Arc::clone(&error))),
                TransferProgress::Exact(0),
            )));
            return shared_seek_error(error);
        }
        error
    }

    /// Clears the state after an explicit successful reconciliation.
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.error = None;
    }

    /// Returns the unresolved cause for ownership decomposition.
    ///
    /// # Parameters
    ///
    /// This method has no parameters.
    pub(crate) fn into_error(self) -> Option<TransferError> {
        self.error.map(|cause| match Arc::try_unwrap(cause) {
            Ok(cause) => cause,
            Err(cause) => shared_transfer_error(cause),
        })
    }
}
