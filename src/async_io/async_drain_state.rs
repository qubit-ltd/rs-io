// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

/// Operation-owned progress for one layer of an asynchronous drain.
#[derive(Debug, Default)]
pub struct AsyncDrainState {
    /// Items delivered by this layer.
    pub(crate) delivered: usize,
    /// Deepest layer's cumulative delivery count for operation reporting.
    pub(crate) deepest_delivered: usize,
    /// Whether this layer's own buffer has been drained.
    pub(crate) own_complete: bool,
    /// State retained for the wrapped layer.
    pub(crate) inner: Option<Box<Self>>,
}

impl AsyncDrainState {
    /// Creates an empty operation state.
    pub(crate) const fn new() -> Self {
        Self {
            delivered: 0,
            deepest_delivered: 0,
            own_complete: false,
            inner: None,
        }
    }

    /// Creates or returns the state for the next layer.
    pub(crate) fn inner(&mut self) -> &mut Self {
        self.inner.get_or_insert_with(|| Box::new(Self::default()))
    }
}
