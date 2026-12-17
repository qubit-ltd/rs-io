// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use crate::async_io::drain_layer_kind::DrainLayerKind;

/// Operation-owned progress for one layer of an asynchronous drain.
#[derive(Debug, Default)]
pub struct AsyncDrainState {
    /// Items delivered by this layer.
    pub(crate) delivered: usize,
    /// Deepest layer's cumulative delivery count for operation reporting.
    pub(crate) deepest_delivered: usize,
    /// Kind of operation node represented by this state.
    layer_kind: DrainLayerKind,
    /// Whether the deepest failed drain had uncertain effects.
    pub(crate) failure_uncertain: bool,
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
            layer_kind: DrainLayerKind::Transparent,
            failure_uncertain: false,
            own_complete: false,
            inner: None,
        }
    }

    /// Creates or returns the state for the next layer.
    pub(crate) fn inner(&mut self) -> &mut Self {
        self.inner.get_or_insert_with(|| Box::new(Self::default()))
    }

    /// Marks this node as a transparent operation-state delegate.
    pub(crate) fn mark_transparent(&mut self) {
        self.layer_kind = DrainLayerKind::Transparent;
    }

    /// Marks this node as a real buffering layer.
    pub(crate) fn mark_buffer(&mut self) {
        self.layer_kind = DrainLayerKind::Buffer;
    }

    /// Marks this node as the default terminal hook with no drain progress.
    pub(crate) fn mark_terminal_default(&mut self) {
        self.layer_kind = DrainLayerKind::TerminalDefault;
    }

    /// Marks this node as a terminal layer using the original drain hook.
    pub(crate) fn mark_terminal_legacy(&mut self) {
        self.layer_kind = DrainLayerKind::TerminalLegacy;
    }

    /// Returns the deepest confirmed count from a real buffering layer.
    pub(crate) fn deepest_buffer_delivery(&self) -> Option<usize> {
        let inner = self.inner.as_deref().and_then(Self::deepest_buffer_delivery);
        if inner.is_some() {
            inner
        } else if self.layer_kind == DrainLayerKind::Buffer
            || (self.layer_kind == DrainLayerKind::TerminalLegacy && self.delivered != 0)
        {
            Some(self.delivered)
        } else {
            None
        }
    }

    /// Returns whether any delegated terminal layer used the default hook.
    pub(crate) fn has_default_terminal(&self) -> bool {
        self.layer_kind == DrainLayerKind::TerminalDefault
            || self.inner.as_deref().is_some_and(Self::has_default_terminal)
    }

    /// Returns whether any delegated terminal layer used the original hook.
    pub(crate) fn has_legacy_terminal(&self) -> bool {
        self.layer_kind == DrainLayerKind::TerminalLegacy
            || self.inner.as_deref().is_some_and(Self::has_legacy_terminal)
    }

    /// Returns confirmed delivery from the legacy terminal hook, if any.
    pub(crate) fn legacy_terminal_delivery(&self) -> Option<usize> {
        self.inner
            .as_deref()
            .and_then(Self::legacy_terminal_delivery)
            .or_else(|| {
                (self.layer_kind == DrainLayerKind::TerminalLegacy && self.delivered > 0)
                    .then_some(self.delivered)
            })
    }

    /// Returns uncertainty recorded by the deepest failed drain layer.
    pub(crate) fn deepest_failure_uncertain(&self) -> bool {
        self.failure_uncertain || self.inner.as_deref().is_some_and(Self::deepest_failure_uncertain)
    }
}
