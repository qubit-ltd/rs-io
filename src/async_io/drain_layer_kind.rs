// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

/// Identifies the kind of node represented in an asynchronous drain state.
#[derive(Debug, Default, Eq, PartialEq)]
pub(super) enum DrainLayerKind {
    /// A wrapper that delegates its drain state to another layer.
    #[default]
    Transparent,
    /// A layer that owns and drains a buffer.
    Buffer,
    /// The terminal layer using the default zero-progress drain hook.
    TerminalDefault,
    /// A terminal layer using the original drain hook.
    TerminalLegacy,
}
