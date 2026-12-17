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

use super::TransferError;

/// Marks failures that happen before an output's close operation is reached.
#[derive(Debug)]
pub(super) struct PreCloseDiagnostic(pub(super) Box<TransferError>);

impl Display for PreCloseDiagnostic {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        Display::fmt(self.0.as_ref(), formatter)
    }
}

impl Error for PreCloseDiagnostic {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.0.as_ref())
    }
}
