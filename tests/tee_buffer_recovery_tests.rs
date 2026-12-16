// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io::Error;
use std::io::ErrorKind;

use qubit_io::BufferedOutput;
use qubit_io::BufferedOutputRecovery;
use qubit_io::Output;
use qubit_io::TeeOutput;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

/// Output that records one confirmed prefix and fails the same operation.
struct PrefixThenErrorOutput {
    items: Vec<u8>,
    accepted: usize,
    calls: usize,
}

impl PrefixThenErrorOutput {
    /// Creates a scripted output with the specified confirmed prefix.
    fn new(accepted: usize) -> Self {
        Self {
            items: Vec::new(),
            accepted,
            calls: 0,
        }
    }
}

impl Output for PrefixThenErrorOutput {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        let accepted = self.accepted.min(count);
        self.items.extend_from_slice(&input[index..index + accepted]);
        Err(TransferError::from_io(
            Error::other("scripted prefix failure"),
            TransferProgress::Exact(accepted),
        ))
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_buffered_tee_failure_preserves_prefix_window_and_mirror_state() {
    let primary = PrefixThenErrorOutput::new(2);
    let branch = PrefixThenErrorOutput::new(1);
    let tee = TeeOutput::new(primary, branch);
    let mut buffered = BufferedOutput::with_capacity(tee, 4);

    buffered
        .write_fully(b"ABC")
        .expect("the buffer should accept the complete request");
    assert_eq!(0, buffered.inner_mut().inner().calls);
    assert_eq!(0, buffered.inner_mut().branch().calls);

    let error = buffered
        .flush()
        .expect_err("the scripted two-route failure should surface during drain");
    assert_eq!(TransferProgress::Exact(2), error.progress());
    assert_eq!(Some(TransferProgress::Exact(1)), error.mirrored_progress());
    assert_eq!(Some(ErrorKind::Other), error.primary_error().map(TransferError::kind));
    assert_eq!(Some(ErrorKind::Other), error.branch_error().map(TransferError::kind));
    assert_eq!(b"AB", buffered.inner_mut().inner().items.as_slice());
    assert_eq!(b"A", buffered.inner_mut().branch().items.as_slice());
    assert_eq!(1, buffered.inner_mut().inner().calls);
    assert_eq!(1, buffered.inner_mut().branch().calls);

    let rejected = buffered
        .flush()
        .expect_err("the unresolved mirror must reject a second drain");
    assert_eq!(TransferProgress::Exact(0), rejected.progress());
    assert!(rejected.recovery_cause().is_some());
    assert_eq!(1, buffered.inner_mut().inner().calls);
    assert_eq!(1, buffered.inner_mut().branch().calls);

    let (tee, recovery) = buffered.into_parts();
    match recovery {
        BufferedOutputRecovery::Pending(_) => {
            panic!("divergent mirror prefixes must not be replayable")
        }
        BufferedOutputRecovery::Indeterminate(buffer) => assert_eq!(b"C", buffer.readable()),
    }

    let (primary, branch, mirror_error) = tee.into_parts();
    assert_eq!(b"AB", primary.items.as_slice());
    assert_eq!(b"A", branch.items.as_slice());
    assert!(mirror_error.is_some(), "the tee should retain the mirror failure");
}
