// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

/// A route through nested transfer errors to an I/O leaf.
#[derive(Clone, Copy, Debug)]
pub(super) enum TransferErrorPath {
    /// Descend through a buffered-drain wrapper.
    Drain,
    /// Descend through the primary mirror branch.
    MirrorPrimary,
    /// Descend through the mirrored branch.
    MirrorBranch,
    /// Descend through a recovery-required wrapper.
    RecoveryRequired,
}
