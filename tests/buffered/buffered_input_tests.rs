// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::VecDeque;
use std::error::Error as StdError;
use std::io::Cursor;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use qubit_io::BufferedInput;
use qubit_io::EnsuredBufferedInput;
use qubit_io::Input;
use qubit_io::SeekError;
use qubit_io::Seekable;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

enum RefillStep {
    Data(u8),
    MirrorOverreport,
    MainOverreport,
    Error(TransferProgress),
}

struct ScriptedRefillInput {
    steps: VecDeque<RefillStep>,
    calls: usize,
    requests: Vec<usize>,
    position: usize,
}

impl ScriptedRefillInput {
    fn new(steps: impl IntoIterator<Item = RefillStep>) -> Self {
        Self {
            steps: steps.into_iter().collect(),
            calls: 0,
            requests: Vec::new(),
            position: 0,
        }
    }
}

impl Input for ScriptedRefillInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        self.requests.push(count);
        match self.steps.pop_front() {
            Some(RefillStep::Data(byte)) => {
                if count != 0 {
                    output[index] = byte;
                    self.position += 1;
                    Ok(1)
                } else {
                    Ok(0)
                }
            }
            Some(RefillStep::MirrorOverreport) => {
                output[index] = b'b';
                let primary = TransferError::from_io(Error::from_raw_os_error(13), TransferProgress::Exact(1));
                let branch =
                    TransferError::from_io(Error::other("mirror branch refill failure"), TransferProgress::Exact(4));
                Err(TransferError::mirror(
                    Some(primary),
                    Some(branch),
                    TransferProgress::Exact(1),
                    TransferProgress::Exact(4),
                )
                .expect("both mirror causes are present"))
            }
            Some(RefillStep::MainOverreport) => {
                if count != 0 {
                    output[index] = b'b';
                }
                Err(TransferError::from_io(
                    Error::other("main refill overreported"),
                    TransferProgress::AtLeast(count + 1),
                ))
            }
            Some(RefillStep::Error(progress)) => {
                if count >= 2 {
                    output[index..index + 2].copy_from_slice(b"bc");
                }
                Err(TransferError::from_io(Error::other("scripted refill error"), progress))
            }
            None => Ok(0),
        }
    }
}

impl Seekable for ScriptedRefillInput {
    type Unit = u8;

    fn seek_to(&mut self, position: SeekFrom) -> std::result::Result<u64, SeekError> {
        let target = match position {
            SeekFrom::Start(position) => position,
            _ => 0,
        };
        self.position = target as usize;
        self.steps.clear();
        self.steps.push_back(RefillStep::Data(b'z'));
        Ok(target)
    }
}

fn scripted_mirror_refill() -> ScriptedRefillInput {
    ScriptedRefillInput::new([RefillStep::Data(b'a'), RefillStep::MirrorOverreport])
}

fn assert_mirror_refill_error(error: &TransferError, progress: TransferProgress) {
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(progress, error.progress());
    let mut source = StdError::source(error);
    let mut original = None;
    while let Some(cause) = source {
        let transfer = cause.downcast_ref::<TransferError>().or_else(|| {
            cause
                .downcast_ref::<Error>()
                .and_then(Error::get_ref)
                .and_then(|e| e.downcast_ref())
        });
        if let Some(transfer) = transfer
            && transfer.mirrored_progress().is_some()
        {
            original = Some(transfer);
            break;
        }
        source = cause.source();
    }
    let original = original.expect("normalized error should retain the original mirror");
    assert_eq!(TransferProgress::Exact(1), original.progress());
    assert_eq!(Some(TransferProgress::Exact(4)), original.mirrored_progress());
    let primary_leaf = original.primary_error().unwrap().raw_io_error().unwrap();
    let raw_leaf = error
        .raw_io_error()
        .expect("normalized error should expose the primary I/O leaf");
    assert_eq!(Some(13), raw_leaf.raw_os_error());
    assert!(std::ptr::eq(primary_leaf, raw_leaf));
    assert_eq!(
        "mirror branch refill failure",
        original.branch_error().unwrap().raw_io_error().unwrap().to_string()
    );
}

#[test]
fn test_refill_mirror_overreport_after_fill_more_preserves_only_prior_prefix() {
    let mut input = BufferedInput::with_capacity(scripted_mirror_refill(), 4);
    assert!(input.fill_more().expect("first refill should provide a"));
    let error = input.fill_more().expect_err("mirror overreport must fail");

    assert_mirror_refill_error(&error, TransferProgress::AtLeast(0));
    assert_eq!(b"a", input.unread());
    assert_eq!([4, 3], input.inner().requests.as_slice());
    assert_eq!(2, input.inner().calls);
    let latched = input.fill_more().unwrap_err();
    assert_eq!(ErrorKind::InvalidData, latched.kind());
    let recovery_cause = StdError::source(&latched)
        .and_then(|source| source.downcast_ref::<Error>())
        .and_then(Error::get_ref)
        .and_then(|source| source.downcast_ref::<TransferError>())
        .and_then(TransferError::recovery_cause)
        .expect("latched error should retain its recovery cause");
    assert!(std::ptr::eq(
        error.raw_io_error().unwrap(),
        recovery_cause
            .raw_io_error()
            .expect("recovery cause should retain the primary I/O leaf"),
    ));
    assert_eq!(2, input.inner().calls);
    assert!(input.seek_to(SeekFrom::Start(0)).is_ok());
    assert!(input.fill_more().expect("absolute seek should recover position"));
    assert_eq!(b"z", input.unread());
}

#[test]
fn test_refill_mirror_overreport_from_fill_until_retains_prior_prefix() {
    let mut input = BufferedInput::with_capacity(scripted_mirror_refill(), 4);
    let error = input.fill_until(4).expect_err("mirror overreport must fail");

    assert_mirror_refill_error(&error, TransferProgress::AtLeast(1));
    assert_eq!(b"a", input.unread());
    assert_eq!([4, 3], input.inner().requests.as_slice());
    assert_eq!(2, input.inner().calls);
}

#[test]
fn test_refill_mirror_overreport_from_ensure_available_retains_prior_prefix() {
    let mut input = BufferedInput::with_capacity(scripted_mirror_refill(), 4);
    let error = input.ensure_available(4).expect_err("mirror overreport must fail");

    assert_mirror_refill_error(&error, TransferProgress::AtLeast(1));
    assert_eq!(b"a", input.unread());
    assert_eq!([4, 3], input.inner().requests.as_slice());
    assert_eq!(2, input.inner().calls);
}

#[test]
fn test_refill_mirror_overreport_does_not_copy_failure_prefix_or_overwrite_sentinel() {
    let mut input = BufferedInput::with_capacity(scripted_mirror_refill(), 4);
    assert_eq!(1, input.read(&mut [0]).expect("first read should provide a"));
    let mut output = [0xcc; 3];

    let error = input.read(&mut output).expect_err("three-item refill should fail");

    assert_mirror_refill_error(&error, TransferProgress::AtLeast(0));
    assert_eq!([0xcc; 3], output);
    assert!(input.unread().is_empty());
    assert_eq!(3, input.inner().requests[1]);
}

#[test]
fn test_refill_main_route_overreport_exposes_no_failure_step_items() {
    let inner = ScriptedRefillInput::new([RefillStep::MainOverreport]);
    let mut input = BufferedInput::with_capacity(inner, 4);

    let error = input.fill_more().expect_err("main route overreport must fail");

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(TransferProgress::AtLeast(0), error.progress());
    assert!(input.unread().is_empty());
}

#[test]
fn test_refill_legal_exact_and_at_least_progress_exposes_confirmed_prefix() {
    for progress in [TransferProgress::Exact(1), TransferProgress::AtLeast(1)] {
        let inner = ScriptedRefillInput::new([RefillStep::Error(progress)]);
        let mut input = BufferedInput::with_capacity(inner, 4);
        let error = input.fill_more().expect_err("scripted refill should fail");

        assert_eq!(progress, error.progress());
        assert_eq!(b"b", input.unread());
        if matches!(progress, TransferProgress::AtLeast(_)) {
            assert_eq!(ErrorKind::InvalidData, input.fill_more().unwrap_err().kind());
            assert_eq!(1, input.inner().calls);
        }
    }
}

struct PrefixThenErrorInput {
    calls: usize,
}

impl Input for PrefixThenErrorInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        if self.calls == 1 {
            let read = count.min(2);
            output[index..index + read].copy_from_slice(b"ab".get(..read).expect("prefix fits"));
            return Ok(read);
        }
        output[index] = b'c';
        Err(TransferError::from_io(
            Error::other("scripted read failed after initializing a prefix"),
            TransferProgress::Exact(1),
        ))
    }
}

#[test]
fn test_refill_error_advances_only_the_initialized_read_prefix() {
    let mut input = BufferedInput::with_capacity(PrefixThenErrorInput { calls: 0 }, 4);
    assert!(input.fill_more().expect("initial read should refill the buffer"));
    assert_eq!(b"ab", input.unread());

    let error = input
        .fill_more()
        .expect_err("second read should fail after one initialized item");

    assert_eq!(TransferProgress::Exact(1), error.progress());
    assert_eq!(b"abc", input.unread());
}

struct RecoveryInterruptedInput {
    calls: usize,
}

impl Input for RecoveryInterruptedInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, _output: &mut [u8], _index: usize, _count: usize) -> TransferResult<usize> {
        self.calls += 1;
        if self.calls == 1 {
            let original = TransferError::from_io(Error::other("original failure"), TransferProgress::Exact(0));
            return Err(TransferError::from_io(
                Error::new(
                    ErrorKind::Interrupted,
                    TransferError::recovery_required(Arc::new(original)),
                ),
                TransferProgress::Exact(0),
            ));
        }
        Err(TransferError::from_io(
            Error::other("second event must not be consumed"),
            TransferProgress::Exact(0),
        ))
    }
}

#[test]
fn test_refill_nested_recovery_interrupted_error_is_not_retried() {
    let mut input = BufferedInput::with_capacity(RecoveryInterruptedInput { calls: 0 }, 4);

    let error = input
        .fill_more()
        .expect_err("recovery-required interruption should be returned on its first attempt");

    assert_eq!(1, input.inner().calls);
    assert!(input.unread().is_empty());
    assert_eq!(ErrorKind::Interrupted, error.kind());
    assert_eq!(TransferProgress::Exact(0), error.progress());
    let structured = error
        .raw_io_error()
        .and_then(Error::get_ref)
        .and_then(|cause| cause.downcast_ref::<TransferError>())
        .expect("outer I/O error should retain its structured recovery error");
    let original = structured
        .recovery_cause()
        .expect("structured error should retain the recovery cause");
    assert_eq!(ErrorKind::Other, original.kind());
    assert_eq!(TransferProgress::Exact(0), original.progress());
    assert_eq!("original failure", original.raw_io_error().unwrap().to_string());
}

struct CyclicErrorSource {
    source_calls: Arc<AtomicUsize>,
}

impl std::fmt::Display for CyclicErrorSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("cyclic interrupted source")
    }
}

impl std::fmt::Debug for CyclicErrorSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, formatter)
    }
}

impl StdError for CyclicErrorSource {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        let calls = self.source_calls.fetch_add(1, Ordering::SeqCst) + 1;
        assert!(calls <= 80, "source scan exceeded its fail-safe count");
        Some(self)
    }
}

struct PrefixThenCyclicInterruptedInput {
    calls: usize,
    source_calls: Arc<AtomicUsize>,
}

impl Input for PrefixThenCyclicInterruptedInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        if self.calls == 1 {
            let read = count.min(2);
            output[index..index + read].copy_from_slice(b"ab".get(..read).expect("prefix fits"));
            return Ok(read);
        }
        Err(TransferError::from_io(
            Error::new(
                ErrorKind::Interrupted,
                CyclicErrorSource {
                    source_calls: Arc::clone(&self.source_calls),
                },
            ),
            TransferProgress::Exact(0),
        ))
    }
}

#[test]
fn test_read_fully_returns_interrupted_error_with_cyclic_source_after_prefix() {
    let source_calls = Arc::new(AtomicUsize::new(0));
    let inner = PrefixThenCyclicInterruptedInput {
        calls: 0,
        source_calls: Arc::clone(&source_calls),
    };
    let mut input = BufferedInput::with_capacity(inner, 4);
    let mut output = [0; 4];

    let error = input
        .read_fully(&mut output)
        .expect_err("cyclic interrupted source must stop aggregate retry");

    assert_eq!(ErrorKind::Interrupted, error.kind());
    assert_eq!(TransferProgress::Exact(2), error.progress());
    assert_eq!(b"ab\0\0", &output);
    assert_eq!(2, input.inner().calls);
    assert_eq!(64, source_calls.load(Ordering::SeqCst));
    let original_source = error
        .raw_io_error()
        .and_then(Error::get_ref)
        .and_then(|cause| cause.downcast_ref::<CyclicErrorSource>())
        .expect("original interrupted I/O error payload must be preserved");
    assert!(Arc::ptr_eq(&source_calls, &original_source.source_calls));
}

struct FiniteErrorSource {
    next: Box<dyn StdError + Send + Sync>,
    source_calls: Arc<AtomicUsize>,
}

impl std::fmt::Display for FiniteErrorSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("finite interrupted source")
    }
}

impl std::fmt::Debug for FiniteErrorSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, formatter)
    }
}

impl StdError for FiniteErrorSource {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source_calls.fetch_add(1, Ordering::SeqCst);
        Some(self.next.as_ref())
    }
}

struct FiniteRecoveryInterruptedInput {
    calls: usize,
    error: Error,
}

impl Input for FiniteRecoveryInterruptedInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, _output: &mut [u8], _index: usize, _count: usize) -> TransferResult<usize> {
        self.calls += 1;
        Err(TransferError::from_io(
            std::mem::replace(&mut self.error, Error::other("input retried after interruption")),
            TransferProgress::Exact(0),
        ))
    }
}

fn finite_recovery_error(recovery_position: usize, source_calls: Arc<AtomicUsize>) -> Error {
    let recovery = TransferError::recovery_required(Arc::new(TransferError::from_io(
        Error::other("original recovery failure"),
        TransferProgress::Exact(0),
    )));
    let mut next: Box<dyn StdError + Send + Sync> = Box::new(recovery);
    for _ in 0..recovery_position.saturating_sub(2) {
        next = Box::new(FiniteErrorSource {
            next,
            source_calls: Arc::clone(&source_calls),
        });
    }
    Error::new(ErrorKind::Interrupted, FiniteErrorSource { next, source_calls })
}

fn assert_finite_recovery_chain_is_not_retried(recovery_position: usize, expected_source_calls: usize) {
    let source_calls = Arc::new(AtomicUsize::new(0));
    let error = finite_recovery_error(recovery_position, Arc::clone(&source_calls));
    let mut input = BufferedInput::with_capacity(FiniteRecoveryInterruptedInput { calls: 0, error }, 4);

    let error = input
        .read_fully(&mut [0; 1])
        .expect_err("recovery-required interrupted error must be returned");

    assert_eq!(ErrorKind::Interrupted, error.kind());
    assert_eq!(TransferProgress::Exact(0), error.progress());
    assert_eq!(1, input.inner().calls);
    assert_eq!(expected_source_calls, source_calls.load(Ordering::SeqCst));
    let original_source = error
        .raw_io_error()
        .and_then(Error::get_ref)
        .and_then(|cause| cause.downcast_ref::<FiniteErrorSource>())
        .expect("original interrupted I/O payload must remain available");
    assert!(Arc::ptr_eq(&source_calls, &original_source.source_calls));
}

#[test]
fn test_interrupted_source_scan_checks_last_budget_node() {
    assert_finite_recovery_chain_is_not_retried(64, 63);
}

#[test]
fn test_interrupted_source_scan_refuses_unexamined_node_beyond_budget() {
    assert_finite_recovery_chain_is_not_retried(65, 64);
}

#[test]
fn test_read_fully_error_counts_buffered_and_newly_initialized_prefixes() {
    let mut input = BufferedInput::with_capacity(PrefixThenErrorInput { calls: 0 }, 4);
    assert!(input.fill_more().expect("initial read should refill the buffer"));
    let mut output = [0; 4];

    let error = input
        .read_fully(&mut output)
        .expect_err("second read should fail after filling three output items");

    assert_eq!(TransferProgress::Exact(3), error.progress());
    assert_eq!(b"abc\0", &output);
    assert!(input.unread().is_empty());
}

struct UncertainRefillInput {
    calls: usize,
}

impl Input for UncertainRefillInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        if self.calls == 1 {
            output[index] = b'a';
            return Ok(1.min(count));
        }
        output[index] = b'b';
        Err(TransferError::from_io(
            Error::other("uncertain refill"),
            TransferProgress::AtLeast(1),
        ))
    }
}

#[test]
fn test_fill_until_accumulates_new_items_before_uncertain_error() {
    let mut input = BufferedInput::with_capacity(UncertainRefillInput { calls: 0 }, 4);
    let error = input.fill_until(4).expect_err("second refill should fail");

    assert_eq!(TransferProgress::AtLeast(2), error.progress());
    assert_eq!(b"ab", input.unread());
    assert_eq!(2, input.inner().calls);
    assert_eq!(
        ErrorKind::InvalidData,
        input
            .fill_more()
            .expect_err("uncertain source must stay blocked")
            .kind()
    );
    assert_eq!(2, input.inner().calls);
}

#[test]
fn test_ensure_available_latches_position_after_uncertain_refill() {
    let mut input = BufferedInput::with_capacity(UncertainRefillInput { calls: 0 }, 4);
    let error = input.ensure_available(4).expect_err("second refill should fail");

    assert_eq!(TransferProgress::AtLeast(2), error.progress());
    assert_eq!(b"ab", input.unread());
    assert_eq!(2, input.inner().calls);
    let result = input.fill_more();
    assert_eq!(2, input.inner().calls);
    assert_eq!(
        ErrorKind::InvalidData,
        result.expect_err("uncertain source must stay blocked").kind()
    );
}

struct DirectUncertainInput {
    calls: usize,
}

impl Input for DirectUncertainInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        output[index] = b'a';
        Err(TransferError::from_io(
            Error::other("uncertain direct read"),
            TransferProgress::AtLeast(1.min(count)),
        ))
    }
}

#[test]
fn test_direct_uncertain_read_blocks_later_source_access() {
    let mut input = BufferedInput::with_capacity(DirectUncertainInput { calls: 0 }, 2);
    let error = input.read(&mut [0; 2]).expect_err("direct read should be uncertain");
    assert_eq!(TransferProgress::AtLeast(1), error.progress());
    assert_eq!(
        "I/O failed after at least 1 items: I/O failed after at least 1 items: uncertain direct read",
        error.to_string()
    );
    let shared_cause = StdError::source(&error)
        .and_then(StdError::source)
        .expect("shared transfer failure should be exposed in the source chain");
    assert!(shared_cause.to_string().contains("uncertain direct read"));

    let error = input
        .read(&mut [0; 2])
        .expect_err("source position must remain guarded");
    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(1, input.inner().calls);
}

struct UncertainPositionInput {
    data: Vec<u8>,
    position: usize,
    calls: usize,
    fail_first_read: bool,
}

impl Input for UncertainPositionInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        if self.fail_first_read {
            self.fail_first_read = false;
            self.position = self.position.saturating_add(1);
            return Err(TransferError::from_io(
                Error::other("unknown read position"),
                TransferProgress::AtLeast(0),
            ));
        }
        let read = count.min(self.data.len().saturating_sub(self.position));
        output[index..index + read].copy_from_slice(&self.data[self.position..self.position + read]);
        self.position += read;
        Ok(read)
    }
}

impl Seekable for UncertainPositionInput {
    type Unit = u8;

    fn seek_to(&mut self, position: SeekFrom) -> std::result::Result<u64, SeekError> {
        let target = match position {
            SeekFrom::Start(position) => i128::from(position),
            SeekFrom::Current(offset) => self.position as i128 + i128::from(offset),
            SeekFrom::End(offset) => self.data.len() as i128 + i128::from(offset),
        };
        self.position = usize::try_from(target).map_err(|_| {
            SeekError::primary(Error::new(ErrorKind::InvalidInput, "invalid seek position"), None, None)
        })?;
        Ok(self.position as u64)
    }
}

#[test]
fn test_absolute_seek_recovers_after_uncertain_direct_read() {
    let inner = UncertainPositionInput {
        data: b"abc".to_vec(),
        position: 0,
        calls: 0,
        fail_first_read: true,
    };
    let mut input = BufferedInput::with_capacity(inner, 2);
    assert!(input.read(&mut [0; 2]).is_err());
    assert_eq!(
        ErrorKind::InvalidData,
        input
            .read(&mut [0; 2])
            .expect_err("unknown position blocks reads")
            .kind()
    );
    assert_eq!(1, input.inner().calls);

    assert_eq!(
        1,
        input.seek_to(SeekFrom::Start(1)).expect("absolute seek should recover")
    );
    let mut output = [0];
    assert_eq!(1, input.read(&mut output).expect("read should resume after recovery"));
    assert_eq!([b'b'], output);
    assert_eq!(2, input.inner().calls);
}

struct OverreportedErrorInput {
    calls: usize,
    position: usize,
}

impl Input for OverreportedErrorInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        let read = count.min(b"abcd".len().saturating_sub(self.position));
        output[index..index + read].copy_from_slice(&b"abcd"[self.position..self.position + read]);
        self.position += read;
        Ok(read)
    }

    unsafe fn read_fully_unchecked(
        &mut self,
        _output: &mut [u8],
        _index: usize,
        count: usize,
    ) -> TransferResult<usize> {
        self.calls += 1;
        if self.calls == 1 {
            return Err(TransferError::from_io(
                Error::other("overreported direct read"),
                TransferProgress::Exact(count + 1),
            ));
        }
        Ok(0)
    }
}

impl Seekable for OverreportedErrorInput {
    type Unit = u8;

    fn seek_to(&mut self, position: SeekFrom) -> std::result::Result<u64, SeekError> {
        let SeekFrom::Start(position) = position else {
            return Err(SeekError::primary(
                Error::new(ErrorKind::InvalidInput, "absolute seek required"),
                None,
                None,
            ));
        };
        self.position = position as usize;
        Ok(position)
    }
}

#[test]
fn test_direct_overreported_error_latches_position_until_absolute_seek() {
    for (capacity, requested) in [(2, 2), (2, 3)] {
        let inner = OverreportedErrorInput { calls: 0, position: 0 };
        let mut input = BufferedInput::with_capacity(inner, capacity);
        let error = input
            .read_fully(&mut vec![0; requested])
            .expect_err("overreported exact progress should be rejected");

        assert_eq!(ErrorKind::InvalidData, error.kind());
        assert_eq!(TransferProgress::AtLeast(0), error.progress());
        assert!(
            StdError::source(&error)
                .and_then(StdError::source)
                .is_some_and(|source| source.to_string().contains("overreported direct read"))
        );
        assert_eq!(
            ErrorKind::InvalidData,
            input
                .read(&mut [0])
                .expect_err("latched position should reject subsequent reads")
                .kind()
        );
        assert_eq!(1, input.inner().calls);

        input.seek_to(SeekFrom::Start(0)).expect("absolute seek should recover");
        let mut output = [0; 1];
        assert_eq!(1, input.read(&mut output).expect("read should resume after recovery"));
        assert_eq!([b'a'], output);
    }
}

struct OverreportedReadErrorInput {
    calls: usize,
    position: usize,
}

impl Input for OverreportedReadErrorInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, _output: &mut [u8], _index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        if self.calls == 1 {
            return Err(TransferError::from_io(
                Error::other("overreported single read"),
                TransferProgress::Exact(count + 1),
            ));
        }
        Ok(0)
    }

    unsafe fn read_fully_unchecked(
        &mut self,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> TransferResult<usize> {
        panic!("single read regression must use read_unchecked")
    }
}

impl Seekable for OverreportedReadErrorInput {
    type Unit = u8;

    fn seek_to(&mut self, position: SeekFrom) -> std::result::Result<u64, SeekError> {
        let SeekFrom::Start(position) = position else {
            return Err(SeekError::primary(
                Error::new(ErrorKind::InvalidInput, "absolute seek required"),
                None,
                None,
            ));
        };
        self.position = position as usize;
        Ok(position)
    }
}

#[test]
fn test_read_rejects_overreported_error_progress_and_absolute_seek_recovers() {
    for (capacity, requested) in [(2, 2), (2, 3)] {
        let mut input = BufferedInput::with_capacity(OverreportedReadErrorInput { calls: 0, position: 0 }, capacity);
        let error = input
            .read(&mut vec![0; requested])
            .expect_err("single read must reject overreported error progress");

        assert_eq!(ErrorKind::InvalidData, error.kind());
        assert_eq!(TransferProgress::AtLeast(0), error.progress());
        assert!(
            StdError::source(&error)
                .and_then(StdError::source)
                .is_some_and(|source| source.to_string().contains("overreported single read"))
        );
        assert_eq!(
            ErrorKind::InvalidData,
            input
                .read(&mut [0])
                .expect_err("latched position must reject reads")
                .kind()
        );
        assert_eq!(1, input.inner().calls);

        input.seek_to(SeekFrom::Start(0)).expect("absolute seek should recover");
        assert_eq!(0, input.read(&mut [0; 1]).expect("read should resume after recovery"));
        assert_eq!(2, input.inner().calls);
    }
}

struct PartialExactErrorInput {
    calls: usize,
}

impl Input for PartialExactErrorInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, _output: &mut [u8], _index: usize, _count: usize) -> TransferResult<usize> {
        panic!("large direct read should use read_fully_unchecked")
    }

    unsafe fn read_fully_unchecked(&mut self, output: &mut [u8], index: usize, _count: usize) -> TransferResult<usize> {
        self.calls += 1;
        if self.calls == 1 {
            output[index] = b'a';
            return Err(TransferError::from_io(
                Error::other("partial direct read"),
                TransferProgress::Exact(1),
            ));
        }
        Ok(0)
    }
}

#[test]
fn test_direct_partial_exact_error_progress_remains_valid() {
    let mut input = BufferedInput::with_capacity(PartialExactErrorInput { calls: 0 }, 2);
    let mut output = [0; 2];
    let error = input
        .read_fully(&mut output)
        .expect_err("source should return its partial error");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(TransferProgress::Exact(1), error.progress());
    assert_eq!([b'a', 0], output);
    assert_eq!(
        0,
        input
            .read_fully(&mut [0; 2])
            .expect("exact progress does not invalidate position")
    );
    assert_eq!(2, input.inner().calls);
}

struct PartialExactReadErrorInput {
    calls: usize,
}

impl Input for PartialExactReadErrorInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, _count: usize) -> TransferResult<usize> {
        self.calls += 1;
        if self.calls == 1 {
            output[index] = b'a';
            return Err(TransferError::from_io(
                Error::other("partial exact single read"),
                TransferProgress::Exact(1),
            ));
        }
        Ok(0)
    }

    unsafe fn read_fully_unchecked(
        &mut self,
        _output: &mut [u8],
        _index: usize,
        _count: usize,
    ) -> TransferResult<usize> {
        panic!("single read regression must use read_unchecked")
    }
}

#[test]
fn test_read_preserves_legal_partial_exact_error_progress() {
    let mut input = BufferedInput::with_capacity(PartialExactReadErrorInput { calls: 0 }, 2);
    let mut output = [0; 2];
    let error = input
        .read(&mut output)
        .expect_err("source should return its partial error");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(TransferProgress::Exact(1), error.progress());
    assert_eq!([b'a', 0], output);
    assert_eq!(0, input.read(&mut [0; 2]).expect("exact progress keeps position known"));
    assert_eq!(2, input.inner().calls);
}

#[test]
fn test_buffered_input_try_with_capacity_reports_allocation_failure() {
    let input = Cursor::new(Vec::<u8>::new());
    assert!(BufferedInput::try_with_capacity(input, usize::MAX).is_err());
}

struct U16Input {
    chunks: VecDeque<Vec<u16>>,
    buffered: bool,
}

impl U16Input {
    fn new(chunks: Vec<Vec<u16>>) -> Self {
        Self {
            chunks: VecDeque::from(chunks),
            buffered: false,
        }
    }

    fn new_buffered(chunks: Vec<Vec<u16>>) -> Self {
        Self {
            chunks: VecDeque::from(chunks),
            buffered: true,
        }
    }
}

impl Input for U16Input {
    type Item = u16;

    fn is_buffered(&self) -> bool {
        self.buffered
    }

    unsafe fn read_unchecked(&mut self, output: &mut [u16], index: usize, count: usize) -> TransferResult<usize> {
        let Some(chunk) = self.chunks.pop_front() else {
            return Ok(0);
        };
        let read = count.min(chunk.len());
        output[index..index + read].copy_from_slice(&chunk[..read]);
        if read < chunk.len() {
            self.chunks.push_front(chunk[read..].to_vec());
        }
        Ok(read)
    }
}

struct SpecializedReadFullyInput {
    data: Vec<u16>,
    position: usize,
    read_fully_unchecked_calls: usize,
}

impl SpecializedReadFullyInput {
    fn new(data: Vec<u16>) -> Self {
        Self {
            data,
            position: 0,
            read_fully_unchecked_calls: 0,
        }
    }
}

impl Input for SpecializedReadFullyInput {
    type Item = u16;

    unsafe fn read_unchecked(&mut self, output: &mut [u16], index: usize, count: usize) -> TransferResult<usize> {
        if self.position >= self.data.len() {
            return Ok(0);
        }
        let read = count.min(1).min(self.data.len() - self.position);
        output[index..index + read].copy_from_slice(&self.data[self.position..self.position + read]);
        self.position += read;
        Ok(read)
    }

    unsafe fn read_fully_unchecked(&mut self, output: &mut [u16], index: usize, count: usize) -> TransferResult<usize> {
        self.read_fully_unchecked_calls += 1;
        let read = count.min(self.data.len() - self.position);
        output[index..index + read].copy_from_slice(&self.data[self.position..self.position + read]);
        self.position += read;
        Ok(read)
    }
}

enum ReadFullyStep {
    Data(Vec<u16>),
    Interrupted,
    Error(ErrorKind, &'static str),
    Overreport,
}

struct ScriptedReadFullyInput {
    steps: VecDeque<ReadFullyStep>,
    read_fully_unchecked_calls: usize,
}

impl ScriptedReadFullyInput {
    fn new(steps: Vec<ReadFullyStep>) -> Self {
        Self {
            steps: VecDeque::from(steps),
            read_fully_unchecked_calls: 0,
        }
    }
}

impl Input for ScriptedReadFullyInput {
    type Item = u16;

    unsafe fn read_unchecked(&mut self, _output: &mut [u16], _index: usize, _count: usize) -> TransferResult<usize> {
        panic!("read_unchecked should not be used for large direct reads")
    }

    unsafe fn read_fully_unchecked(&mut self, output: &mut [u16], index: usize, count: usize) -> TransferResult<usize> {
        if count == 0 {
            return Ok(0);
        }
        self.read_fully_unchecked_calls += 1;
        match self.steps.pop_front() {
            Some(ReadFullyStep::Data(data)) => {
                let read = count.min(data.len());
                output[index..index + read].copy_from_slice(&data[..read]);
                if read < data.len() {
                    self.steps.push_front(ReadFullyStep::Data(data[read..].to_vec()));
                }
                Ok(read)
            }
            Some(ReadFullyStep::Interrupted) => Err(TransferError::from_io(
                Error::new(ErrorKind::Interrupted, "interrupted"),
                TransferProgress::Exact(0),
            )),
            Some(ReadFullyStep::Error(kind, message)) => Err(TransferError::from_io(
                Error::new(kind, message),
                TransferProgress::Exact(0),
            )),
            Some(ReadFullyStep::Overreport) => Ok(count + 1),
            None => Ok(0),
        }
    }
}

#[test]
fn test_scripted_read_fully_input_preserves_data_suffix_across_small_reads() {
    let mut input = ScriptedReadFullyInput::new(vec![ReadFullyStep::Data(vec![1, 2, 3, 4, 5])]);
    let mut first = [0; 4];
    assert_eq!(4, input.read_fully(&mut first).expect("first read should succeed"));
    assert_eq!([1, 2, 3, 4], first);
    let mut empty = [];
    assert_eq!(
        0,
        input.read_fully(&mut empty).expect("zero-length read should succeed")
    );
    let mut second = [0; 1];
    assert_eq!(1, input.read_fully(&mut second).expect("suffix read should succeed"));
    assert_eq!([5], second);
    assert_eq!(
        0,
        input.read_fully(&mut empty).expect("zero-length read should succeed")
    );
    assert_eq!(0, input.read_fully(&mut second).expect("scripted EOF should succeed"));
}

#[test]
fn test_scripted_read_fully_input_zero_length_read_does_not_consume_data() {
    let mut input = ScriptedReadFullyInput::new(vec![ReadFullyStep::Data(vec![7])]);
    let mut empty = [];
    // SAFETY: The empty destination and zero count require no memory access;
    // index zero is valid.
    assert_eq!(
        0,
        unsafe { input.read_fully_unchecked(&mut empty, 0, 0) }.expect("empty read should succeed")
    );
    assert_eq!(0, input.read_fully_unchecked_calls);
    let mut output = [0];
    assert_eq!(1, input.read_fully(&mut output).expect("data should remain available"));
    assert_eq!([7], output);
}

#[test]
fn test_scripted_read_fully_input_zero_length_read_does_not_consume_error_step() {
    let mut input = ScriptedReadFullyInput::new(vec![ReadFullyStep::Interrupted, ReadFullyStep::Data(vec![7])]);
    let mut empty = [];
    // SAFETY: The empty destination and zero count require no memory access;
    // index zero is valid.
    assert_eq!(
        0,
        unsafe { input.read_fully_unchecked(&mut empty, 0, 0) }.expect("empty read should succeed")
    );
    assert_eq!(0, input.read_fully_unchecked_calls);
    let mut output = [0];
    assert_eq!(
        ErrorKind::Interrupted,
        input
            .read_fully(&mut output)
            .expect_err("interrupted step should remain")
            .kind()
    );
    assert_eq!(1, input.read_fully(&mut output).expect("data should follow the error"));
    assert_eq!([7], output);
}

struct OverreportingInput;

impl Input for OverreportingInput {
    type Item = u16;

    unsafe fn read_unchecked(&mut self, _output: &mut [u16], _index: usize, count: usize) -> TransferResult<usize> {
        Ok(count + 1)
    }
}

#[derive(Default)]
struct StringInput {
    values: VecDeque<String>,
}

impl StringInput {
    fn new(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            values: values.into_iter().map(Into::into).collect(),
        }
    }
}

impl Input for StringInput {
    type Item = String;

    unsafe fn read_unchecked(&mut self, output: &mut [String], index: usize, count: usize) -> TransferResult<usize> {
        let read = count.min(self.values.len());
        for destination in &mut output[index..index + read] {
            *destination = self
                .values
                .pop_front()
                .expect("the read count is bounded by queued values");
        }
        Ok(read)
    }
}

#[test]
fn test_buffered_input_reads_generic_items() {
    let inner = U16Input::new(vec![vec![1, 2, 3], vec![4, 5]]);
    let mut input = BufferedInput::with_capacity(inner, 4);

    assert!(input.fill_more().expect("initial refill should succeed"));
    assert_eq!(&[1, 2, 3], unread_units(&input).as_slice());
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }

    assert!(input.fill_until(4).expect("refill should append items"));
    assert_eq!(&[2, 3, 4, 5], unread_units(&input).as_slice());

    let mut output = [0_u16; 3];
    // SAFETY: `output[0..3]` is a valid destination range.
    let read = unsafe {
        input
            .read_unchecked(&mut output, 0, 3)
            .expect("buffered read should succeed")
    };

    assert_eq!(3, read);
    assert_eq!([2, 3, 4], output);
    assert_eq!(&[5], unread_units(&input).as_slice());
}

#[test]
fn test_buffered_input_reads_clone_only_items() {
    let inner = StringInput::new(["alpha", "beta", "gamma", "delta"]);
    let mut input = BufferedInput::with_capacity(inner, 3);
    let mut output = vec![String::default(); 2];

    assert_eq!(2, input.read(&mut output).expect("buffered string read should succeed"));
    assert_eq!(output, ["alpha", "beta"]);
    assert!(input.fill_until(2).expect("compacting string buffer should succeed"));

    let mut unread = vec![String::default(); 2];
    let unread_len = unread.len();
    // SAFETY: The test filled two unread items and the destination fits them.
    unsafe {
        input.copy_unread_to(&mut unread, 0, unread_len);
    }
    assert_eq!(unread, ["gamma", "delta"]);
}

#[test]
fn test_buffered_input_reports_buffered() {
    let input = BufferedInput::with_capacity(U16Input::new(vec![]), 4);

    assert!(input.is_buffered());
}

#[test]
fn test_buffered_input_ensure_wraps_unbuffered_input() {
    let input = U16Input::new(vec![vec![1, 2, 3]]);
    let mut input = BufferedInput::ensure(input);

    assert!(matches!(input, EnsuredBufferedInput::Buffered(_)));
    assert!(input.is_buffered());

    let mut output = [0; 2];
    let read = input
        .read(&mut output)
        .expect("ensured buffered input should read items");

    assert_eq!(read, 2);
    assert_eq!(output, [1, 2]);
}

#[test]
fn test_buffered_input_ensure_keeps_buffered_input() {
    let input = U16Input::new_buffered(vec![vec![1, 2, 3]]);
    let input = BufferedInput::ensure(input);

    assert!(matches!(input, EnsuredBufferedInput::AlreadyBuffered(_)));
    let mut input = match input {
        EnsuredBufferedInput::AlreadyBuffered(input) => input,
        EnsuredBufferedInput::Buffered(_) => {
            panic!("buffered input should have been kept")
        }
    };

    let mut output = [0; 3];
    let read = input
        .read_fully(&mut output)
        .expect("already buffered input should still read fully");

    assert_eq!(read, 3);
    assert_eq!(output, [1, 2, 3]);
}

#[test]
fn test_buffered_input_ensure_delegates_safe_reads_for_both_branches() {
    let input = U16Input::new(vec![vec![1, 2]]);
    let mut input = BufferedInput::ensure(input);
    let mut output = [0; 2];
    let read = input
        .read_fully(&mut output)
        .expect("wrapped input should support safe full reads");

    assert_eq!(read, 2);
    assert_eq!(output, [1, 2]);

    let input = U16Input::new(vec![vec![3, 4]]);
    let mut input = EnsuredBufferedInput::AlreadyBuffered(input);
    assert!(input.is_buffered());
    let mut output = [0; 2];
    let read = input
        .read(&mut output)
        .expect("already buffered input should support safe reads");

    assert_eq!(read, 2);
    assert_eq!(output, [3, 4]);
    assert_eq!(
        0,
        input
            .read_fully(&mut [])
            .expect("already buffered input should support empty full reads")
    );
}

#[test]
fn test_buffered_input_ensure_delegates_unchecked_reads() {
    let input = U16Input::new(vec![vec![1, 2, 3]]);
    let mut input = BufferedInput::ensure(input);
    let mut output = [0; 3];

    // SAFETY: `output[1..3]` is a valid destination range.
    let read =
        unsafe { input.read_unchecked(&mut output, 1, 2) }.expect("wrapped input should support unchecked reads");

    assert_eq!(read, 2);
    assert_eq!(output, [0, 1, 2]);

    let input = U16Input::new(vec![vec![4, 5, 6]]);
    let mut input = EnsuredBufferedInput::AlreadyBuffered(input);
    let mut output = [0; 3];

    // SAFETY: `output[0..2]` is a valid destination range.
    let read = unsafe { input.read_unchecked(&mut output, 0, 2) }
        .expect("already buffered input should support unchecked reads");

    assert_eq!(read, 2);
    assert_eq!(output, [4, 5, 0]);
}

#[test]
fn test_buffered_input_ensure_delegates_unchecked_read_fully() {
    let input = U16Input::new(vec![vec![1], vec![2, 3]]);
    let mut input = BufferedInput::ensure(input);
    let mut output = [0; 3];

    // SAFETY: `output[0..3]` is a valid destination range.
    let read = unsafe { input.read_fully_unchecked(&mut output, 0, 3) }
        .expect("wrapped input should support unchecked full reads");

    assert_eq!(read, 3);
    assert_eq!(output, [1, 2, 3]);

    let input = U16Input::new(vec![vec![4], vec![5, 6]]);
    let mut input = EnsuredBufferedInput::AlreadyBuffered(input);
    let mut output = [0; 3];

    // SAFETY: `output[0..3]` is a valid destination range.
    let read = unsafe { input.read_fully_unchecked(&mut output, 0, 3) }
        .expect("already buffered input should support unchecked full reads");

    assert_eq!(read, 3);
    assert_eq!(output, [4, 5, 6]);
}

#[test]
fn test_buffered_input_ensure_delegates_seek() {
    let input = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::ensure(input);
    let position = input
        .seek_to(SeekFrom::Start(3))
        .expect("wrapped seekable input should seek");

    assert_eq!(position, 3);

    let input = Cursor::new(b"abcdef".to_vec());
    let mut input = EnsuredBufferedInput::AlreadyBuffered(input);
    let position = input
        .seek_to(SeekFrom::Start(4))
        .expect("already buffered seekable input should seek");

    assert_eq!(position, 4);
}

#[test]
fn test_buffered_input_ensure_boxed_wraps_unbuffered_input() {
    let input = U16Input::new(vec![vec![1, 2, 3]]);
    let mut input = BufferedInput::ensure_boxed(input);

    assert!(input.is_buffered());

    let mut output = [0; 3];
    let read = input
        .read_fully(&mut output)
        .expect("boxed ensured input should read fully");

    assert_eq!(read, 3);
    assert_eq!(output, [1, 2, 3]);
}

#[test]
fn test_buffered_input_ensure_boxed_keeps_buffered_input() {
    let input = U16Input::new_buffered(vec![vec![1, 2]]);
    let mut input = BufferedInput::ensure_boxed(input);

    assert!(input.is_buffered());

    let mut output = [0; 2];
    let read = input
        .read(&mut output)
        .expect("boxed already buffered input should read");

    assert_eq!(read, 2);
    assert_eq!(output, [1, 2]);
}

#[test]
fn test_buffered_input_implements_input_for_generic_items() {
    let inner = U16Input::new(vec![vec![1, 2, 3]]);
    let mut input = BufferedInput::with_capacity(inner, 4);
    let input: &mut dyn Input<Item = u16> = &mut input;
    let mut output = [0_u16; 2];

    // SAFETY: `output[0..2]` is a valid destination range.
    let read = unsafe {
        input
            .read_unchecked(&mut output, 0, 2)
            .expect("buffered input should implement Input")
    };

    assert_eq!(2, read);
    assert_eq!([1, 2], output);
    assert!(input.is_buffered());

    let mut single = [0_u16; 1];
    assert_eq!(
        1,
        input
            .read(&mut single)
            .expect("buffered input should support safe trait reads")
    );
    assert_eq!([3], single);
    assert_eq!(
        0,
        input
            .read_fully(&mut single)
            .expect("buffered input should report EOF through read_fully")
    );
    // SAFETY: `single[0..1]` is a valid destination range.
    assert_eq!(
        0,
        unsafe { input.read_fully_unchecked(&mut single, 0, 1) }
            .expect("buffered input should report EOF through indexed reads")
    );
}

#[test]
fn test_buffered_input_trait_read_fully_unchecked_for_generic_items() {
    let inner = U16Input::new(vec![vec![1], vec![2, 3]]);
    let mut input = BufferedInput::with_capacity(inner, 2);
    let mut output = [0_u16; 4];

    // SAFETY: `output[1..4]` is a valid destination range.
    let read = unsafe {
        <BufferedInput<U16Input> as Input>::read_fully_unchecked(&mut input, &mut output, 1, 3)
            .expect("trait read_fully_unchecked should fill through buffer")
    };

    assert_eq!(3, read);
    assert_eq!([0, 1, 2, 3], output);
}

#[test]
fn test_buffered_input_trait_read_fully_for_generic_items() {
    let inner = U16Input::new(vec![vec![1, 2], vec![3]]);
    let mut input = BufferedInput::with_capacity(inner, 2);
    let mut output = [0_u16; 4];

    let read = <BufferedInput<U16Input> as Input>::read_fully(&mut input, &mut output)
        .expect("trait read_fully should return partial count at EOF");

    assert_eq!(3, read);
    assert_eq!([1, 2, 3, 0], output);
}

#[test]
fn test_buffered_input_read_fully_empty_output_does_not_read() {
    let mut input = BufferedInput::with_capacity(PanicOnRead, 4);
    let mut output = [];

    let read = input
        .read_fully(&mut output)
        .expect("empty read_fully should not read inner");

    assert_eq!(0, read);
}

#[test]
fn test_buffered_input_read_fully_small_empty_buffer_returns_zero_at_eof() {
    let reader = ScriptedReader::new(vec![ReadStep::Eof]);
    let mut input = BufferedInput::with_capacity(reader, 4);
    let mut output = [0_u8; 3];

    let read = input
        .read_fully(&mut output)
        .expect("small read_fully should return zero at EOF");

    assert_eq!(0, read);
    assert_eq!([0, 0, 0], output);
}

#[test]
fn test_buffered_input_read_fully_serves_satisfied_range_from_unread() {
    let inner = U16Input::new(vec![vec![1, 2, 3, 4], vec![5]]);
    let mut input = BufferedInput::with_capacity(inner, 4);
    let mut output = [0_u16; 2];

    assert!(input.fill_more().expect("initial refill should succeed"));

    let read = input
        .read_fully(&mut output)
        .expect("buffered unread bytes should satisfy read fully");

    assert_eq!(2, read);
    assert_eq!([1, 2], output);
    assert_eq!(&[3, 4], unread_units(&input).as_slice());
}

#[test]
fn test_buffered_input_read_fully_delegates_large_remainder_to_inner() {
    let inner = SpecializedReadFullyInput::new(vec![1, 2, 3, 4, 5, 6]);
    let mut input = BufferedInput::with_capacity(inner, 4);
    let mut output = [0_u16; 5];

    assert!(input.fill_more().expect("initial refill should succeed"));

    // SAFETY: `output[..5]` is a valid destination range.
    let read = unsafe {
        input
            .read_fully_unchecked(&mut output, 0, 5)
            .expect("large remaining read should delegate to inner")
    };

    assert_eq!(5, read);
    assert_eq!([1, 2, 3, 4, 5], output);
    assert_eq!(0, input.unread_len());
    assert_eq!(1, input.inner().read_fully_unchecked_calls);
}

#[test]
fn test_buffered_input_read_fully_direct_inner_retries_interrupted() {
    let inner = ScriptedReadFullyInput::new(vec![ReadFullyStep::Interrupted, ReadFullyStep::Data(vec![1, 2, 3, 4])]);
    let mut input = BufferedInput::with_capacity(inner, 4);
    let mut output = [0_u16; 4];

    let read = input
        .read_fully(&mut output)
        .expect("direct inner read_fully should retry interrupted errors");

    assert_eq!(4, read);
    assert_eq!([1, 2, 3, 4], output);
    assert_eq!(2, input.inner().read_fully_unchecked_calls);
}

#[test]
fn test_buffered_input_read_fully_direct_inner_returns_error() {
    let inner = ScriptedReadFullyInput::new(vec![ReadFullyStep::Error(ErrorKind::PermissionDenied, "read failed")]);
    let mut input = BufferedInput::with_capacity(inner, 4);
    let mut output = [0_u16; 4];

    let error = input
        .read_fully(&mut output)
        .expect_err("direct inner read_fully should return errors");

    assert_eq!(ErrorKind::PermissionDenied, error.kind());
    assert_eq!(
        "read failed",
        error
            .raw_io_error()
            .expect("structured error retains its I/O cause")
            .to_string()
    );
    assert_eq!(1, input.inner().read_fully_unchecked_calls);
}

#[test]
fn test_buffered_input_read_fully_direct_inner_rejects_overreported_count() {
    let inner = ScriptedReadFullyInput::new(vec![ReadFullyStep::Overreport]);
    let mut input = BufferedInput::with_capacity(inner, 4);
    let mut output = [0_u16; 4];

    let error = input
        .read_fully(&mut output)
        .expect_err("direct inner read_fully should validate reported count");

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(
        "reader reported 5 items for a 4-item buffer",
        error
            .raw_io_error()
            .expect("structured error retains its I/O cause")
            .to_string()
    );
    assert_eq!(1, input.inner().read_fully_unchecked_calls);
}

#[test]
fn test_buffered_input_read_fully_retries_interrupted_reads() {
    let reader = ScriptedReader::new(vec![ReadStep::Interrupted, ReadStep::Data(b"abc".to_vec())]);
    let mut input = BufferedInput::with_capacity(reader, 4);
    let mut output = [0_u8; 3];

    let read = input
        .read_fully(&mut output)
        .expect("read_fully should retry interrupted reads");

    assert_eq!(3, read);
    assert_eq!(b"abc", &output);
}

#[test]
fn test_buffered_input_read_fully_returns_non_interrupted_error() {
    let reader = ScriptedReader::new(vec![ReadStep::Error(ErrorKind::PermissionDenied, "read failed")]);
    let mut input = BufferedInput::with_capacity(reader, 4);
    let mut output = [0_u8; 3];

    let error = input
        .read_fully(&mut output)
        .expect_err("read_fully should return non-interrupted errors");

    assert_eq!(ErrorKind::PermissionDenied, error.kind());
    assert_eq!(
        "read failed",
        error
            .raw_io_error()
            .expect("structured error retains its I/O cause")
            .to_string()
    );
}

#[test]
fn test_buffered_input_adapts_std_read_as_u8_input() {
    let cursor = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    let mut output = [0_u8; 5];

    // SAFETY: `output[1..4]` is a valid destination range.
    let read = unsafe {
        input
            .read_unchecked(&mut output, 1, 3)
            .expect("std reader should be an Input<Item = u8>")
    };

    assert_eq!(3, read);
    assert_eq!([0, b'a', b'b', b'c', 0], output);
}

#[test]
fn test_buffered_input_rejects_overreported_item_count() {
    let mut input = BufferedInput::with_capacity(OverreportingInput, 4);

    let error = input.fill_more().expect_err("overreported read count should fail");

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(
        "reader reported 5 items for a 4-item buffer",
        error
            .raw_io_error()
            .expect("structured error retains its I/O cause")
            .to_string()
    );
}

#[test]
fn test_input_u8_blanket_impl_reuses_std_read_errors() {
    struct FailingReader;

    impl std::io::Read for FailingReader {
        fn read(&mut self, _output: &mut [u8]) -> std::io::Result<usize> {
            Err(Error::other("read failed"))
        }
    }

    let mut reader = FailingReader;
    let mut output = [0_u8; 1];

    // SAFETY: The full output range is valid.
    let error = unsafe { Input::read_unchecked(&mut reader, &mut output, 0, 1) }
        .expect_err("std read error should be propagated");

    assert_eq!(ErrorKind::Other, error.kind());
}

enum ReadStep {
    Data(Vec<u8>),
    Interrupted,
    Error(ErrorKind, &'static str),
    Eof,
}

struct ScriptedReader {
    steps: VecDeque<ReadStep>,
}

impl ScriptedReader {
    fn new(steps: Vec<ReadStep>) -> Self {
        Self {
            steps: VecDeque::from(steps),
        }
    }
}

impl Read for ScriptedReader {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        match self.steps.pop_front().unwrap_or(ReadStep::Eof) {
            ReadStep::Data(data) => {
                let count = data.len().min(output.len());
                output[..count].copy_from_slice(&data[..count]);
                if count < data.len() {
                    self.steps.push_front(ReadStep::Data(data[count..].to_vec()));
                }
                Ok(count)
            }
            ReadStep::Interrupted => Err(Error::new(ErrorKind::Interrupted, "interrupted")),
            ReadStep::Error(kind, message) => Err(Error::new(kind, message)),
            ReadStep::Eof => Ok(0),
        }
    }
}

struct PanicOnRead;

impl Read for PanicOnRead {
    fn read(&mut self, _output: &mut [u8]) -> std::io::Result<usize> {
        panic!("read should not be called")
    }
}

struct OverreportingReader;

impl Read for OverreportingReader {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        Ok(output.len() + 1)
    }
}

struct TrackingSeekReader {
    data: Vec<u8>,
    position: u64,
    seek_calls: usize,
}

impl TrackingSeekReader {
    fn new(data: &[u8]) -> Self {
        Self {
            data: data.to_vec(),
            position: 0,
            seek_calls: 0,
        }
    }
}

impl Read for TrackingSeekReader {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        let position = usize::try_from(self.position)
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "position exceeds usize"))?;
        if position >= self.data.len() {
            return Ok(0);
        }
        let count = (self.data.len() - position).min(output.len());
        output[..count].copy_from_slice(&self.data[position..position + count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for TrackingSeekReader {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.seek_calls += 1;
        let current = i128::from(self.position);
        let end = i128::try_from(self.data.len())
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "stream length exceeds i128"))?;
        let target = match position {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::Current(offset) => current + i128::from(offset),
            SeekFrom::End(offset) => end + i128::from(offset),
        };
        let position =
            u64::try_from(target).map_err(|_| Error::new(ErrorKind::InvalidInput, "seek target is negative"))?;
        self.position = position;
        Ok(self.position)
    }
}

#[cfg(target_pointer_width = "64")]
struct ZstSeekReader {
    seek_calls: usize,
}

#[cfg(target_pointer_width = "64")]
impl ZstSeekReader {
    fn new() -> Self {
        Self { seek_calls: 0 }
    }
}

#[cfg(target_pointer_width = "64")]
impl Input for ZstSeekReader {
    type Item = ();

    unsafe fn read_unchecked(&mut self, _output: &mut [()], _index: usize, count: usize) -> TransferResult<usize> {
        Ok(count)
    }
}

#[cfg(target_pointer_width = "64")]
impl Seekable for ZstSeekReader {
    type Unit = ();

    fn seek_to(&mut self, _position: SeekFrom) -> std::result::Result<u64, SeekError> {
        self.seek_calls += 1;
        Ok(u64::MAX)
    }
}

struct InconsistentPositionReader {
    data: Vec<u8>,
    position: u64,
}

struct MoveThenFailPositionInput {
    data: Vec<u8>,
    position: usize,
    read_calls: usize,
    seek_calls: usize,
    fail_next_seek: bool,
    fail_position_query: bool,
}

impl MoveThenFailPositionInput {
    fn new(data: &[u8]) -> Self {
        Self {
            data: data.to_vec(),
            position: 0,
            read_calls: 0,
            seek_calls: 0,
            fail_next_seek: false,
            fail_position_query: true,
        }
    }
}

impl Input for MoveThenFailPositionInput {
    type Item = u8;

    unsafe fn read_unchecked(&mut self, output: &mut [u8], index: usize, count: usize) -> TransferResult<usize> {
        self.read_calls += 1;
        let read = count.min(self.data.len().saturating_sub(self.position));
        output[index..index + read].copy_from_slice(&self.data[self.position..self.position + read]);
        self.position += read;
        Ok(read)
    }
}

impl Seekable for MoveThenFailPositionInput {
    type Unit = u8;

    fn seek_to(&mut self, position: SeekFrom) -> std::result::Result<u64, SeekError> {
        self.seek_calls += 1;
        if self.fail_next_seek || (matches!(position, SeekFrom::Current(0)) && self.fail_position_query) {
            self.fail_next_seek = false;
            self.fail_position_query = false;
            self.position += 2;
            return Err(SeekError::primary(
                Error::other("scripted seek moved then failed"),
                None,
                None,
            ));
        }
        let target = match position {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::Current(offset) => self.position as i128 + i128::from(offset),
            SeekFrom::End(offset) => self.data.len() as i128 + i128::from(offset),
        };
        let next = usize::try_from(target).map_err(|_| {
            SeekError::primary(Error::new(ErrorKind::InvalidInput, "invalid seek position"), None, None)
        })?;
        self.position = next;
        Ok(self.position as u64)
    }
}

struct RejectingCurrentSeekReader {
    data: Vec<u8>,
    position: usize,
}

impl RejectingCurrentSeekReader {
    fn new(data: &[u8]) -> Self {
        Self {
            data: data.to_vec(),
            position: 0,
        }
    }
}

impl Read for RejectingCurrentSeekReader {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        let count = output.len().min(self.data.len() - self.position);
        output[..count].copy_from_slice(&self.data[self.position..self.position + count]);
        self.position += count;
        Ok(count)
    }
}

impl Seek for RejectingCurrentSeekReader {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        match position {
            SeekFrom::Current(_) => Err(Error::other("current seek rejected")),
            SeekFrom::Start(position) => {
                self.position = usize::try_from(position)
                    .map_err(|_| Error::new(ErrorKind::InvalidInput, "position exceeds usize"))?;
                Ok(position)
            }
            SeekFrom::End(_) => Err(Error::new(ErrorKind::Unsupported, "end seek unsupported")),
        }
    }
}

impl InconsistentPositionReader {
    fn new(data: &[u8]) -> Self {
        Self {
            data: data.to_vec(),
            position: 0,
        }
    }
}

impl Read for InconsistentPositionReader {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        let position = usize::try_from(self.position)
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "position exceeds usize"))?;
        if position >= self.data.len() {
            return Ok(0);
        }
        let read = (self.data.len() - position).min(output.len());
        output[..read].copy_from_slice(&self.data[position..position + read]);
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for InconsistentPositionReader {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        let current = i128::from(self.position);
        let end = i128::try_from(self.data.len())
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "stream length exceeds i128"))?;
        let target = match position {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::Current(offset) => current + i128::from(offset),
            SeekFrom::End(offset) => end + i128::from(offset),
        };
        self.position =
            u64::try_from(target).map_err(|_| Error::new(ErrorKind::InvalidInput, "seek target is negative"))?;
        if let SeekFrom::Current(0) = position {
            Ok(0)
        } else {
            Ok(self.position)
        }
    }
}

struct FailingSeekReader;

impl Read for FailingSeekReader {
    fn read(&mut self, _output: &mut [u8]) -> std::io::Result<usize> {
        Ok(0)
    }
}

impl Seek for FailingSeekReader {
    fn seek(&mut self, _position: SeekFrom) -> std::io::Result<u64> {
        Err(Error::other("seek failed"))
    }
}

fn unread_units<I>(input: &BufferedInput<I>) -> Vec<I::Item>
where
    I: Input,
    I::Item: Clone + Default,
{
    let count = input.unread_len();
    let mut unread = vec![I::Item::default(); count];
    // SAFETY: `unread[..count]` is a valid destination range that does not
    // overlap with the buffered input storage.
    unsafe {
        input.copy_unread_to(&mut unread, 0, count);
    }
    unread
}

#[test]
fn test_new_and_accessors_expose_inner_reader() {
    let mut input = BufferedInput::new(Cursor::new(b"abc".to_vec()));

    assert_eq!(0, input.unread_len());
    assert_eq!(0, input.inner().position());

    input.inner_mut().set_position(2);
    let (cursor, unread) = input.into_parts();

    assert_eq!(2, cursor.position());
    assert!(unread.is_empty());
}

#[test]
fn test_into_parts_preserves_inner_position_and_unread_bytes() {
    let cursor = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested item is currently buffered.
    unsafe {
        input.consume(1);
    }

    let (cursor, unread) = input.into_parts();

    assert_eq!(4, cursor.position());
    assert_eq!(b"bcd", unread.readable());
}

#[test]
fn test_capacity_returns_internal_buffer_capacity() {
    let cursor = Cursor::new(b"abc".to_vec());
    let input = BufferedInput::with_capacity(cursor, 4);

    assert_eq!(4, input.capacity());
}

#[test]
fn test_try_reserve_capacity_preserves_unread_bytes() {
    let cursor = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: Four bytes are buffered, so consuming one is valid.
    unsafe {
        input.consume(1);
    }

    input
        .try_reserve_capacity(8)
        .expect("input buffer growth should succeed");

    assert_eq!(8, input.capacity());
    assert_eq!(3, input.unread_len());
    assert_eq!(b"bcd", input.unread());
}

#[test]
fn test_try_reserve_capacity_preserves_allocation_error() {
    let cursor = Cursor::new(Vec::<u8>::new());
    let mut input = BufferedInput::with_capacity(cursor, 4);

    let error = input
        .try_reserve_capacity(usize::MAX)
        .expect_err("oversized input buffer growth should fail");

    assert!(!error.to_string().is_empty());
    assert_eq!(4, input.capacity());
}

#[test]
fn test_unread_returns_current_buffered_window() {
    let cursor = Cursor::new(b"abcd".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }

    assert_eq!(b"bcd", input.unread());
}

#[test]
fn test_consume_advances_without_bounds_check() {
    let cursor = Cursor::new(b"abcd".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));

    // SAFETY: The buffer has four readable bytes, so consuming two is valid.
    unsafe {
        input.consume(2);
    }

    assert_eq!(b"cd", unread_units(&input).as_slice());
}

#[test]
fn test_into_parts_returns_inner_and_unread_bytes() {
    let cursor = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }

    let (cursor, unread) = input.into_parts();

    assert_eq!(4, cursor.position());
    assert_eq!(b"bcd", unread.readable());
}

#[test]
fn test_copy_unread_to_copies_backing_buffer_window() {
    let cursor = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }

    let mut unread = [0_u8; 5];
    // SAFETY: `unread[1..4]` is a valid destination range that does not
    // overlap with the buffered input storage.
    unsafe {
        input.copy_unread_to(&mut unread, 1, 3);
    }

    assert_eq!([0, b'b', b'c', b'd', 0], unread);
}

#[test]
fn test_fill_more_exposes_unread_bytes() {
    let cursor = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);

    assert!(input.fill_more().expect("fill_more should refill from wrapped reader"));
    assert_eq!(b"abcd", input.unread());
    // SAFETY: The test has ensured two items are currently buffered.
    unsafe {
        input.consume(2);
    }
    assert_eq!(b"cd", input.unread());
    // SAFETY: The test has ensured two items are currently buffered.
    unsafe {
        input.consume(2);
    }
    assert!(input.fill_more().expect("fill_more should refill after consumption"));
    assert_eq!(b"ef", input.unread());
}

#[test]
fn test_fill_more_preserves_unread_tail_and_appends_new_bytes() {
    let cursor = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);

    assert!(input.fill_more().expect("initial refill should succeed"));
    assert_eq!(b"abcd", unread_units(&input).as_slice());

    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(2);
    }
    assert_eq!(b"cd", unread_units(&input).as_slice());

    assert!(input.fill_more().expect("second refill should succeed"));
    assert_eq!(b"cdef", unread_units(&input).as_slice());
}

#[test]
fn test_fill_until_buffers_requested_available_bytes() {
    let reader = ScriptedReader::new(vec![ReadStep::Data(b"abc".to_vec()), ReadStep::Data(b"de".to_vec())]);
    let mut input = BufferedInput::with_capacity(reader, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }

    assert!(
        input
            .fill_until(4)
            .expect("fill_until should read until requested bytes are buffered")
    );

    assert_eq!(b"bcde", unread_units(&input).as_slice());
}

#[test]
fn test_fill_until_returns_false_when_eof_prevents_requested_bytes() {
    let reader = ScriptedReader::new(vec![ReadStep::Data(b"ab".to_vec()), ReadStep::Eof]);
    let mut input = BufferedInput::with_capacity(reader, 4);

    assert!(
        !input
            .fill_until(3)
            .expect("EOF before requested count should not be an I/O error")
    );

    assert_eq!(b"ab", unread_units(&input).as_slice());
}

#[test]
fn test_fill_until_returns_read_error() {
    let reader = ScriptedReader::new(vec![ReadStep::Error(ErrorKind::PermissionDenied, "fill failed")]);
    let mut input = BufferedInput::with_capacity(reader, 4);

    let error = input.fill_until(1).expect_err("fill_until should return reader errors");

    assert_eq!(ErrorKind::PermissionDenied, error.kind());
    assert_eq!(
        "fill failed",
        error
            .raw_io_error()
            .expect("structured error retains its I/O cause")
            .to_string()
    );
}

#[test]
fn test_ensure_available_preserves_window_on_direct_unexpected_eof() {
    let reader = ScriptedReader::new(vec![
        ReadStep::Data(b"ab".to_vec()),
        ReadStep::Error(ErrorKind::UnexpectedEof, "direct unexpected eof"),
    ]);
    let mut input = BufferedInput::with_capacity(reader, 4);

    let error = input
        .ensure_available(3)
        .expect_err("direct UnexpectedEof should be returned");

    assert_eq!(ErrorKind::UnexpectedEof, error.kind());
    assert_eq!(TransferProgress::Exact(2), error.progress());
    assert_eq!(
        "direct unexpected eof",
        error
            .raw_io_error()
            .expect("wrapped input error should be preserved")
            .to_string()
    );
    assert_eq!(b"ab", input.unread());
}

#[test]
fn test_fill_until_rejects_count_exceeding_capacity() {
    let cursor = Cursor::new(b"abc".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);

    let error = input
        .fill_until(5)
        .expect_err("count beyond capacity should be rejected");

    assert_eq!(ErrorKind::InvalidInput, error.kind());
}

#[test]
fn test_ensure_available_returns_unexpected_eof_and_consumes_partial_bytes() {
    let reader = ScriptedReader::new(vec![
        ReadStep::Data(b"a".to_vec()),
        ReadStep::Data(b"b".to_vec()),
        ReadStep::Eof,
    ]);
    let mut input = BufferedInput::with_capacity(reader, 4);

    assert!(input.fill_more().expect("initial refill should succeed"));
    assert_eq!(b"a", input.unread());

    let error = input
        .ensure_available(3)
        .expect_err("ensure_available should require the full byte count");

    assert_eq!(ErrorKind::UnexpectedEof, error.kind());
    assert_eq!(TransferProgress::Exact(1), error.progress());
    assert_eq!(0, input.unread_len());
}

#[test]
fn test_ensure_available_succeeds_when_requested_bytes_are_buffered() {
    let cursor = Cursor::new(b"abcd".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);

    input
        .ensure_available(3)
        .expect("ensure_available should succeed with enough bytes");

    assert_eq!(b"abcd", unread_units(&input).as_slice());
}

#[test]
fn test_fill_more_returns_false_at_eof() {
    let cursor = Cursor::new(Vec::new());
    let mut input = BufferedInput::with_capacity(cursor, 4);

    assert!(!input.fill_more().expect("EOF refill should succeed"));
    assert_eq!(0, input.unread_len());
}

#[test]
fn test_fill_more_leaves_empty_unread_slice_at_eof() {
    let cursor = Cursor::new(Vec::new());
    let mut input = BufferedInput::with_capacity(cursor, 4);

    assert!(!input.fill_more().expect("fill_more at EOF should succeed"));
    assert_eq!(b"", input.unread());
}

#[test]
fn test_fill_more_returns_refill_error() {
    let reader = ScriptedReader::new(vec![ReadStep::Error(ErrorKind::PermissionDenied, "fill_buf failed")]);
    let mut input = BufferedInput::with_capacity(reader, 4);

    let error = input.fill_more().expect_err("fill_more should return refill errors");

    assert_eq!(ErrorKind::PermissionDenied, error.kind());
    assert_eq!(
        "fill_buf failed",
        error
            .raw_io_error()
            .expect("structured error retains its I/O cause")
            .to_string()
    );
}

#[test]
fn test_fill_more_retries_interrupted_reads() {
    let reader = ScriptedReader::new(vec![ReadStep::Interrupted, ReadStep::Data(b"ab".to_vec())]);
    let mut input = BufferedInput::with_capacity(reader, 4);

    assert!(input.fill_more().expect("interrupted read should be retried"));
    assert_eq!(b"ab", unread_units(&input).as_slice());
}

#[test]
fn test_fill_more_appends_when_tail_capacity_remains() {
    let reader = ScriptedReader::new(vec![ReadStep::Data(b"ab".to_vec()), ReadStep::Data(b"cd".to_vec())]);
    let mut input = BufferedInput::with_capacity(reader, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }

    assert!(input.fill_more().expect("second refill should append"));

    assert_eq!(b"bcd", unread_units(&input).as_slice());
}

#[test]
fn test_fill_more_rejects_refill_when_buffer_is_full() {
    let cursor = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    assert_eq!(4, input.unread_len());

    let error = input
        .fill_more()
        .expect_err("full buffer should require consumption before refill");

    assert_eq!(ErrorKind::InvalidInput, error.kind());
    assert_eq!(
        "buffered input is full; consume buffered items before refilling",
        error
            .raw_io_error()
            .expect("structured error retains its I/O cause")
            .to_string()
    );
    assert_eq!(b"abcd", unread_units(&input).as_slice());
}

#[test]
fn test_fill_more_returns_non_interrupted_error() {
    let reader = ScriptedReader::new(vec![ReadStep::Error(ErrorKind::PermissionDenied, "read failed")]);
    let mut input = BufferedInput::with_capacity(reader, 4);

    let error = input
        .fill_more()
        .expect_err("non-interrupted read error should be returned");

    assert_eq!(ErrorKind::PermissionDenied, error.kind());
    assert_eq!(
        "read failed",
        error
            .raw_io_error()
            .expect("structured error retains its I/O cause")
            .to_string()
    );
}

#[test]
fn test_read_forwards_through_buffered_input() {
    let cursor = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }

    let mut output = [0_u8; 3];
    let count = input.read(output.as_mut_slice()).expect("buffered read should succeed");

    assert_eq!(3, count);
    assert_eq!(b"bcd", &output);
}

#[test]
fn test_read_unchecked_writes_at_output_index_and_count() {
    let cursor = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }
    let mut output = [b'.'; 6];

    // SAFETY: `output[2..5]` is a valid writable range.
    let count = unsafe {
        input
            .read_unchecked(output.as_mut_slice(), 2, 3)
            .expect("indexed unchecked read should succeed")
    };

    assert_eq!(3, count);
    assert_eq!(b"..bcd.", &output);
    assert_eq!(0, input.unread_len());
}

#[test]
fn test_read_empty_output_does_not_read() {
    let mut input = BufferedInput::with_capacity(PanicOnRead, 4);
    let mut output = [];

    let count = input
        .read(output.as_mut_slice())
        .expect("empty output should be accepted");

    assert_eq!(0, count);
}

#[test]
fn test_read_delegates_large_empty_buffer_read() {
    let cursor = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    let mut output = [0_u8; 6];

    let count = input
        .read(output.as_mut_slice())
        .expect("large read should be delegated");

    assert_eq!(6, count);
    assert_eq!(b"abcdef", &output);
}

#[test]
fn test_read_delegated_large_empty_buffer_returns_zero_at_eof() {
    let cursor = Cursor::new(Vec::new());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    let mut output = [1_u8; 4];

    let count = input
        .read(output.as_mut_slice())
        .expect("delegated EOF read should succeed");

    assert_eq!(0, count);
    assert_eq!([1, 1, 1, 1], output);
}

#[test]
fn test_read_delegated_large_empty_buffer_returns_reader_error() {
    let reader = ScriptedReader::new(vec![ReadStep::Error(
        ErrorKind::PermissionDenied,
        "delegated read failed",
    )]);
    let mut input = BufferedInput::with_capacity(reader, 4);
    let mut output = [0_u8; 4];

    let error = input
        .read(output.as_mut_slice())
        .expect_err("delegated reader error should be returned");

    assert_eq!(ErrorKind::PermissionDenied, error.kind());
    assert_eq!(
        "delegated read failed",
        error
            .raw_io_error()
            .expect("structured error retains its I/O cause")
            .to_string()
    );
}

#[test]
fn test_read_refills_small_empty_buffer_read() {
    let cursor = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    let mut output = [0_u8; 2];

    let count = input
        .read(output.as_mut_slice())
        .expect("small read should refill the internal buffer");

    assert_eq!(2, count);
    assert_eq!(b"ab", &output);
    assert!(unread_units(&input).is_empty());
}

#[test]
fn test_read_returns_zero_when_small_read_reaches_eof() {
    let cursor = Cursor::new(Vec::new());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    let mut output = [0_u8; 2];

    let count = input
        .read(output.as_mut_slice())
        .expect("EOF should be reported as zero bytes read");

    assert_eq!(0, count);
}

#[test]
fn test_read_returns_refill_error() {
    let reader = ScriptedReader::new(vec![ReadStep::Error(ErrorKind::PermissionDenied, "refill failed")]);
    let mut input = BufferedInput::with_capacity(reader, 4);
    let mut output = [0_u8; 2];

    let error = input
        .read(output.as_mut_slice())
        .expect_err("refill error should be returned");

    assert_eq!(ErrorKind::PermissionDenied, error.kind());
    assert_eq!(
        "refill failed",
        error
            .raw_io_error()
            .expect("structured error retains its I/O cause")
            .to_string()
    );
}

#[test]
fn test_fill_more_rejects_invalid_read_count() {
    let mut input = BufferedInput::with_capacity(OverreportingReader, 4);

    let error = input
        .fill_more()
        .expect_err("overreported read count should be rejected");

    assert_eq!(ErrorKind::InvalidData, error.kind());
}

#[test]
fn test_read_rejects_invalid_delegated_read_count() {
    let mut input = BufferedInput::with_capacity(OverreportingReader, 4);
    let mut output = [0_u8; 4];

    let error = input
        .read(output.as_mut_slice())
        .expect_err("overreported delegated read count should be rejected");

    assert_eq!(ErrorKind::InvalidData, error.kind());
}

#[test]
fn test_seek_current_accounts_for_prefetched_bytes() {
    let cursor = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }

    let position = input.stream_position().expect("seek should use logical position");

    assert_eq!(1, position);
}

#[test]
fn test_seek_current_within_buffer_preserves_prefetched_bytes() {
    let reader = TrackingSeekReader::new(b"abcdef");
    let mut input = BufferedInput::with_capacity(reader, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }
    assert_eq!(b"bcd", unread_units(&input).as_slice());

    let position = input
        .seek_to(SeekFrom::Current(2))
        .expect("current seek within buffer should succeed");

    assert_eq!(3, position);
    assert_eq!(1, input.inner().seek_calls);
    assert_eq!(b"d", unread_units(&input).as_slice());
}

#[test]
fn test_seek_window_failure_discards_unread() {
    for (consume_count, offset) in [(1, 1), (2, -1)] {
        let mut input = BufferedInput::with_capacity(RejectingCurrentSeekReader::new(&[1, 2, 3, 4, 5]), 5);
        assert!(input.fill_more().expect("initial refill should succeed"));
        let mut consumed = vec![0; consume_count];
        input
            .read_exactly(&mut consumed)
            .expect("buffered bytes should be consumed");

        let error = input.seek_to(SeekFrom::Current(offset)).expect_err("query must fail");
        assert_eq!(ErrorKind::Other, error.kind());
        assert!(input.unread().is_empty());
        let mut next = [0];
        let error = input.read(&mut next).expect_err("invalid position must reject reads");
        assert_eq!(ErrorKind::InvalidData, error.kind());
    }

    for (consume_count, offset) in [(1, 1), (2, -1)] {
        let mut input = BufferedInput::with_capacity(InconsistentPositionReader::new(&[1, 2, 3, 4, 5]), 5);
        assert!(input.fill_more().expect("initial refill should succeed"));
        let mut consumed = vec![0; consume_count];
        input
            .read_exactly(&mut consumed)
            .expect("buffered bytes should be consumed");

        let error = input
            .seek_to(SeekFrom::Current(offset))
            .expect_err("inconsistent position must fail");
        assert_eq!(ErrorKind::InvalidData, error.kind());
        assert!(input.unread().is_empty());
        assert_eq!(
            ErrorKind::InvalidData,
            input
                .read(&mut [0])
                .expect_err("inconsistent position must block reads")
                .kind(),
        );
    }
}

#[test]
fn test_seek_current_large_offset_outside_buffer_delegates_to_inner_seek() {
    let reader = TrackingSeekReader::new(b"abcdef");
    let mut input = BufferedInput::with_capacity(reader, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }

    let large_offset = i64::from(u32::MAX) + 1;
    let position = input
        .seek_to(SeekFrom::Current(large_offset))
        .expect("large current seek outside buffer should delegate");

    assert_eq!(u64::try_from(large_offset).expect("offset is positive") + 1, position);
    assert_eq!(1, input.inner().seek_calls);
    assert_eq!(0, input.unread_len());
}

#[cfg(target_pointer_width = "64")]
#[test]
fn test_seek_current_rejects_unread_zst_count_exceeding_i64() {
    let reader = ZstSeekReader::new();
    let mut input = BufferedInput::with_capacity(reader, usize::MAX);
    assert!(input.fill_more().expect("ZST refill should succeed"));
    assert_eq!(usize::MAX, input.unread_len());

    let error = input
        .seek_to(SeekFrom::Current(-1))
        .expect_err("relative seek should reject an unread count exceeding i64");

    assert_eq!(ErrorKind::InvalidInput, error.kind());
    assert_eq!(0, input.inner().seek_calls);
    assert_eq!(usize::MAX, input.unread_len());
}

#[test]
fn test_seek_current_within_buffer_uses_retained_window() {
    let reader = TrackingSeekReader::new(b"abcdef");
    let mut input = BufferedInput::with_capacity(reader, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }
    assert_eq!(b"bcd", unread_units(&input).as_slice());

    input
        .seek_to(SeekFrom::Current(2))
        .expect("relative seek within buffer should succeed");

    assert_eq!(1, input.inner().seek_calls);
    assert_eq!(b"d", unread_units(&input).as_slice());
}

#[test]
fn test_seek_current_within_buffer_rewinds_prefix() {
    let reader = TrackingSeekReader::new(b"abcdef");
    let mut input = BufferedInput::with_capacity(reader, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(3);
    }

    input
        .seek_to(SeekFrom::Current(-2))
        .expect("negative seek inside buffer should rewind");

    assert_eq!(1, input.inner().seek_calls);
    assert_eq!(b"bcd", unread_units(&input).as_slice());
}

#[test]
fn test_seek_relative_outside_buffer_delegates_to_underlying_seek() {
    let reader = TrackingSeekReader::new(b"abcdef");
    let mut input = BufferedInput::with_capacity(reader, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }
    assert_eq!(b"bcd", unread_units(&input).as_slice());

    input
        .seek_to(SeekFrom::Current(6))
        .expect("seek beyond buffer should call underlying seek");

    assert_eq!(1, input.inner().seek_calls);
    assert_eq!(7, input.inner().position);
    assert_eq!(0, input.unread_len());
}

#[test]
fn test_seekable_trait_object_dispatches_to_seek_impl() {
    let reader = TrackingSeekReader::new(b"abcdef");
    let mut input = BufferedInput::with_capacity(reader, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));

    let _ = <BufferedInput<TrackingSeekReader> as Seekable>::seek_to(&mut input, SeekFrom::Current(1))
        .expect("seekable trait impl should be callable");

    assert!(input.unread_len() <= 3);
}

#[test]
fn test_seekable_trait_object_seek_from_start_and_end() {
    let reader = TrackingSeekReader::new(b"abcdef");
    let mut input = BufferedInput::with_capacity(reader, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));

    let position = <BufferedInput<TrackingSeekReader> as Seekable>::seek_to(&mut input, SeekFrom::Start(2))
        .expect("trait seek start should call underlying source");

    assert_eq!(2, position);
    assert_eq!(0, input.unread_len());
    assert_eq!(1, input.inner().seek_calls);

    let reader = TrackingSeekReader::new(b"abcdef");
    let mut input = BufferedInput::with_capacity(reader, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));

    let position = <BufferedInput<TrackingSeekReader> as Seekable>::seek_to(&mut input, SeekFrom::End(-1))
        .expect("trait seek end should call underlying source");

    assert_eq!(5, position);
    assert_eq!(0, input.unread_len());
    assert_eq!(1, input.inner().seek_calls);
}

#[test]
fn test_seekable_ufcs_methods_cover_trait_impl() {
    let reader = TrackingSeekReader::new(b"abcdef");
    let mut input = BufferedInput::with_capacity(reader, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }
    assert_eq!(b"bcd", unread_units(&input).as_slice());

    let position = Seekable::seek_to(&mut input, SeekFrom::Current(2))
        .expect("trait seek within buffer should use existing cache");
    assert_eq!(3, position);
    assert_eq!(1, input.inner().seek_calls);

    let position =
        Seekable::seek_to(&mut input, SeekFrom::Start(1)).expect("absolute trait seek should delegate to inner seek");
    assert_eq!(1, position);
    assert_eq!(2, input.inner().seek_calls);
    assert_eq!(0, input.unread_len());

    Seekable::seek_to(&mut input, SeekFrom::Current(6))
        .expect("trait seek_relative outside buffer should delegate to inner seek");
    assert_eq!(3, input.inner().seek_calls);
    assert_eq!(0, input.unread_len());

    let position = input
        .stream_position()
        .expect("stream_position should use buffered logical position");
    assert_eq!(7, position);
}

#[test]
fn test_seek_to_current_error_from_inner_seek() {
    let mut input = BufferedInput::with_capacity(FailingSeekReader, 4);

    let error = input
        .seek_to(SeekFrom::Current(1))
        .expect_err("underlying seek error should be surfaced");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(
        "seek failed",
        error
            .raw_io_error()
            .expect("structured error retains its I/O cause")
            .to_string()
    );
}

#[test]
fn test_ensure_available_u16_reader_consumes_partial_on_eof() {
    let mut input = BufferedInput::with_capacity(U16Input::new(vec![vec![42]]), 4);

    let error = input
        .ensure_available(2)
        .expect_err("ensure_available should fail when source ends early");

    assert_eq!(ErrorKind::UnexpectedEof, error.kind());
    assert_eq!(0, input.unread_len());
}

#[test]
fn test_stream_position_preserves_prefetched_bytes() {
    let reader = TrackingSeekReader::new(b"abcdef");
    let mut input = BufferedInput::with_capacity(reader, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }

    let position = input
        .stream_position()
        .expect("stream position should use logical position");

    assert_eq!(1, position);
    assert_eq!(1, input.inner().seek_calls);
    assert_eq!(b"bcd", unread_units(&input).as_slice());
}

#[test]
fn test_window_position_query_failure_discards_retained_items() {
    let reader = MoveThenFailPositionInput::new(b"abcdef");
    let mut input = BufferedInput::with_capacity(reader, 5);
    assert!(input.fill_more().expect("initial refill should succeed"));
    let mut first = [0];
    input.read_exactly(&mut first).expect("first item should be read");
    assert_eq!(b'a', first[0]);

    let error = input
        .seek_to(SeekFrom::Current(0))
        .expect_err("position query should return the scripted error");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(
        "scripted seek moved then failed",
        error
            .raw_io_error()
            .expect("structured error retains its I/O cause")
            .to_string()
    );
    assert_eq!(0, input.unread_len(), "a failed query must discard the stale window");
}

#[test]
fn test_failed_delegated_seeks_block_io_until_absolute_recovery() {
    for failed_seek in [
        SeekFrom::Current(10),
        SeekFrom::Start(0),
        SeekFrom::End(0),
        SeekFrom::Current(0),
    ] {
        let reader = MoveThenFailPositionInput::new(b"abcdef");
        let mut input = BufferedInput::with_capacity(reader, 5);
        assert!(input.fill_more().expect("initial refill should succeed"));
        let mut first = [0];
        input.read_exactly(&mut first).expect("first item should be read");
        if failed_seek != SeekFrom::Current(0) {
            input.inner_mut().fail_next_seek = true;
        }

        let error = input.seek_to(failed_seek).expect_err("scripted seek should fail");

        assert_eq!(ErrorKind::Other, error.kind());
        assert_eq!(
            "scripted seek moved then failed",
            error
                .raw_io_error()
                .expect("structured error retains its I/O cause")
                .to_string()
        );
        assert!(input.unread().is_empty());
        let read_calls = input.inner().read_calls;
        let seek_calls_before_blocked_operations = input.inner().seek_calls;

        let error = input.read(&mut [0]).expect_err("read must be blocked");
        assert_eq!(ErrorKind::InvalidData, error.kind());
        assert_eq!(
            "buffered input position is invalid; seek to an absolute position to recover",
            error
                .raw_io_error()
                .expect("structured error retains its I/O cause")
                .to_string()
        );
        let error = input.read_fully(&mut [0]).expect_err("read_fully must be blocked");
        assert_eq!(ErrorKind::InvalidData, error.kind());
        assert_eq!(
            ErrorKind::InvalidData,
            input.fill_more().expect_err("refill must be blocked").kind()
        );
        assert_eq!(
            ErrorKind::InvalidData,
            input.fill_until(1).expect_err("fill_until must be blocked").kind()
        );
        assert_eq!(
            ErrorKind::InvalidData,
            input
                .ensure_available(1)
                .expect_err("ensure_available must be blocked")
                .kind(),
        );
        assert_eq!(
            ErrorKind::InvalidData,
            input.stream_position().expect_err("position must be blocked").kind()
        );
        assert_eq!(
            ErrorKind::InvalidData,
            input
                .seek_to(SeekFrom::Current(1))
                .expect_err("relative seek must be blocked")
                .kind(),
        );
        assert_eq!(
            read_calls,
            input.inner().read_calls,
            "blocked operations must not read the source"
        );
        assert_eq!(seek_calls_before_blocked_operations, input.inner().seek_calls);

        input.inner_mut().fail_next_seek = true;
        let error = input
            .seek_to(SeekFrom::Start(2))
            .expect_err("failed recovery must remain an error");
        assert_eq!(ErrorKind::Other, error.kind());
        assert_eq!(
            ErrorKind::InvalidData,
            input.read(&mut [0]).expect_err("failed recovery stays blocked").kind()
        );

        let recovery = if failed_seek == SeekFrom::End(0) {
            SeekFrom::End(0)
        } else {
            SeekFrom::Start(1)
        };
        let position = input.seek_to(recovery).expect("absolute seek should recover position");
        let mut next = [0];
        let count = input.read(&mut next).expect("read should resume after recovery");
        if recovery == SeekFrom::Start(1) {
            assert_eq!(1, position);
            assert_eq!([b'b'], next);
            assert_eq!(1, count);
            assert_eq!(
                2,
                input
                    .stream_position()
                    .expect("position should be observable after recovery")
            );
        } else {
            assert_eq!(6, position);
            assert_eq!(0, count);
        }
    }
}

#[test]
fn test_invalid_position_keeps_zero_item_operations_as_noops() {
    let reader = MoveThenFailPositionInput::new(b"abcdef");
    let mut input = BufferedInput::with_capacity(reader, 5);
    assert!(input.fill_more().expect("initial refill should succeed"));
    let error = input
        .seek_to(SeekFrom::Current(0))
        .expect_err("position query should fail");
    assert_eq!(ErrorKind::Other, error.kind());
    let read_calls = input.inner().read_calls;

    assert_eq!(0, input.read(&mut []).expect("empty read should remain a no-op"));
    assert_eq!(
        0,
        input
            .read_fully(&mut [])
            .expect("empty full read should remain a no-op")
    );
    assert!(input.fill_until(0).expect("zero-item fill should remain a no-op"));
    input
        .ensure_available(0)
        .expect("zero-item ensure should remain a no-op");
    // SAFETY: The zero count produces an empty output range.
    assert_eq!(
        0,
        unsafe { input.read_unchecked(&mut [], 0, 0) }.expect("zero unchecked read is a no-op")
    );
    assert_eq!(read_calls, input.inner().read_calls);
}

#[test]
fn test_position_invalidity_is_forwarded_through_ensured_and_boxed_inputs() {
    let reader = MoveThenFailPositionInput::new(b"abcdef");
    let mut input = BufferedInput::with_capacity(reader, 5);
    assert!(input.fill_more().expect("initial refill should succeed"));
    let error = input
        .seek_to(SeekFrom::Current(0))
        .expect_err("position query should fail");
    assert_eq!(ErrorKind::Other, error.kind());
    let mut ensured = BufferedInput::ensure(input);
    let mut output = [0];
    assert_eq!(
        ErrorKind::InvalidData,
        ensured
            .read(&mut output)
            .expect_err("ensured wrapper must stay guarded")
            .kind()
    );

    let reader = MoveThenFailPositionInput::new(b"abcdef");
    let mut input = BufferedInput::with_capacity(reader, 5);
    assert!(input.fill_more().expect("initial refill should succeed"));
    let error = input
        .seek_to(SeekFrom::Current(0))
        .expect_err("position query should fail");
    assert_eq!(ErrorKind::Other, error.kind());
    let mut boxed = BufferedInput::ensure_boxed(input);
    assert_eq!(
        ErrorKind::InvalidData,
        boxed
            .read(&mut output)
            .expect_err("boxed input must stay guarded")
            .kind()
    );
}

#[test]
fn test_stream_position_errors_when_inner_reports_too_early_position() {
    let reader = InconsistentPositionReader::new(b"abcdef");
    let mut input = BufferedInput::with_capacity(reader, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: The test has ensured the requested items are currently buffered.
    unsafe {
        input.consume(1);
    }

    let error = input
        .stream_position()
        .expect_err("stream position should validate buffered state");

    assert_eq!(ErrorKind::InvalidData, error.kind());
    assert_eq!(
        "buffered unread items exceed wrapped input position",
        error
            .raw_io_error()
            .expect("structured error retains its I/O cause")
            .to_string()
    );
}

#[test]
fn test_seek_rejects_current_offset_underflow() {
    let cursor = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));

    let error = input
        .seek_to(SeekFrom::Current(i64::MIN))
        .expect_err("underflowing adjusted offset should be rejected");

    assert_eq!(ErrorKind::InvalidInput, error.kind());
    assert_eq!(4, input.unread_len(), "local offset validation must retain the window");
    let mut next = [0];
    input
        .read_exactly(&mut next)
        .expect("retained window remains readable after local validation");
    assert_eq!(b'a', next[0]);
}

#[test]
fn test_seek_accepts_absolute_position_and_discards_buffer() {
    let cursor = Cursor::new(b"abcdef".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));

    let position = input.seek_to(SeekFrom::Start(3)).expect("absolute seek should succeed");
    let mut output = [0_u8; 2];
    let count = input
        .read(output.as_mut_slice())
        .expect("read after seek should succeed");

    assert_eq!(3, position);
    assert_eq!(2, count);
    assert_eq!(b"de", &output);
}

#[test]
fn test_seek_returns_underlying_seek_error() {
    let mut input = BufferedInput::with_capacity(FailingSeekReader, 4);

    let error = input
        .seek_to(SeekFrom::Start(0))
        .expect_err("underlying seek error should be returned");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(
        "seek failed",
        error
            .raw_io_error()
            .expect("structured error retains its I/O cause")
            .to_string()
    );
}

#[test]
fn test_stream_position_returns_underlying_seek_error() {
    let mut input = BufferedInput::with_capacity(FailingSeekReader, 4);

    let error = input
        .stream_position()
        .expect_err("stream_position should propagate underlying seek errors");

    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(
        "seek failed",
        error
            .raw_io_error()
            .expect("structured error retains its I/O cause")
            .to_string()
    );
}

#[test]
fn test_failed_position_query_after_consumed_window_clears_prefix_without_invalidating() {
    let reader = MoveThenFailPositionInput::new(b"abcdefghij");
    let mut input = BufferedInput::with_capacity(reader, 5);
    assert!(input.fill_more().expect("initial refill should succeed"));
    let mut consumed = [0; 5];
    assert_eq!(5, input.read(&mut consumed).expect("buffered read should succeed"));
    assert_eq!(0, input.unread_len());

    let error = input
        .stream_position()
        .expect_err("scripted position query should fail");
    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(0, input.unread_len(), "failed query should clear the consumed prefix");
    let mut next = [0];
    assert_eq!(1, input.read(&mut next).expect("reads should remain enabled"));
    assert_eq!(b'h', next[0]);
}

#[test]
fn test_failed_current_seek_after_consumed_window_delegates_negative_offset() {
    let reader = MoveThenFailPositionInput::new(b"abcdefghij");
    let mut input = BufferedInput::with_capacity(reader, 5);
    assert!(input.fill_more().expect("initial refill should succeed"));
    let mut consumed = [0; 5];
    assert_eq!(5, input.read(&mut consumed).expect("buffered read should succeed"));

    let error = input
        .seek_to(SeekFrom::Current(0))
        .expect_err("scripted position query should fail");
    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(0, input.unread_len());
    assert_eq!(
        6,
        input
            .seek_to(SeekFrom::Current(-1))
            .expect("negative seek should delegate")
    );
    let mut next = [0];
    assert_eq!(
        1,
        input
            .read(&mut next)
            .expect("delegated seek should leave reads enabled")
    );
    assert_eq!(b'g', next[0]);
}

#[test]
fn test_ensure_available_propagates_fill_until_error() {
    let mut input = BufferedInput::new(Cursor::new(b"abc".to_vec()));

    let error = input
        .ensure_available(input.capacity() + 1)
        .expect_err("ensure_available should propagate fill_until errors");

    assert_eq!(ErrorKind::InvalidInput, error.kind());
}

#[test]
fn test_buffered_input_trait_read_via_dyn_input() {
    let cursor = Cursor::new(b"abc".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);
    assert!(input.fill_more().expect("initial refill should succeed"));
    let input: &mut dyn Input<Item = u8> = &mut input;
    assert!(input.is_buffered());
    let mut output = [0_u8; 1];

    let read = input
        .read(&mut output)
        .expect("BufferedInput should implement Input::read");

    assert_eq!(1, read);
    assert_eq!(b"a", &output);

    // SAFETY: `output[0..1]` is a valid destination range.
    let read = unsafe { input.read_unchecked(&mut output, 0, 1) }
        .expect("BufferedInput should implement Input::read_unchecked");
    assert_eq!(1, read);
    assert_eq!(b"b", &output);

    assert_eq!(
        1,
        input
            .read_fully(&mut output)
            .expect("BufferedInput should implement Input::read_fully")
    );
    assert_eq!(b"c", &output);

    // SAFETY: `output[0..1]` is a valid destination range.
    assert_eq!(
        0,
        unsafe { input.read_fully_unchecked(&mut output, 0, 1) }
            .expect("BufferedInput should report EOF through indexed reads")
    );
}

#[test]
fn test_buffered_input_with_zero_capacity_uses_one() {
    let cursor = Cursor::new(b"a".to_vec());
    let input = BufferedInput::with_capacity(cursor, 0);

    assert_eq!(1, input.capacity());
}

#[test]
fn test_inner_returns_wrapped_input() {
    let cursor = Cursor::new(b"abc".to_vec());
    let input = BufferedInput::new(cursor);

    assert_eq!(0, input.inner().position());
}

#[test]
fn test_fill_more_backshifts_when_buffer_is_full_with_unread() {
    let cursor = Cursor::new(b"abcdefgh".to_vec());
    let mut input = BufferedInput::with_capacity(cursor, 4);

    assert!(input.fill_more().expect("initial refill should succeed"));
    // SAFETY: One buffered item is consumed to leave unread data at the tail.
    unsafe {
        input.consume(1);
    }
    assert!(input.fill_more().expect("backshift refill should succeed"));
    assert_eq!(4, input.unread_len());
    assert_eq!(b"bcde", unread_units(&input).as_slice());
}

#[test]
fn test_u16_ensure_available_succeeds_when_items_are_buffered() {
    let inner = U16Input::new(vec![vec![1, 2, 3]]);
    let mut input = BufferedInput::with_capacity(inner, 4);

    assert!(input.fill_more().expect("initial refill should succeed"));
    input
        .ensure_available(2)
        .expect("ensure_available should succeed for generic item inputs");
    assert_eq!(&[1, 2, 3], unread_units(&input).as_slice());
}

#[test]
fn test_buffered_input_read_rejects_overreported_delegated_count() {
    let mut input = BufferedInput::with_capacity(OverreportingInput, 4);
    let mut output = [0_u16; 4];

    let error = input
        .read(&mut output)
        .expect_err("delegated reads should validate reported counts");

    assert_eq!(ErrorKind::InvalidData, error.kind());
}

#[test]
fn test_ensure_available_succeeds_after_refill_from_empty_buffer() {
    let mut input = BufferedInput::new(Cursor::new(b"abc".to_vec()));

    input
        .ensure_available(2)
        .expect("ensure_available should refill an initially empty buffer");

    assert!(input.unread_len() >= 2);
    assert_eq!(b'a', unread_units(&input)[0]);
    assert_eq!(b'b', unread_units(&input)[1]);
}
