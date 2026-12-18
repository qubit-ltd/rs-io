// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::cell::RefCell;
use std::io::Error;
use std::io::ErrorKind;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::sync::Arc;
use std::sync::Mutex;

use qubit_atomic::atomic::primitive::AtomicBool;
use qubit_atomic::atomic::primitive::AtomicUsize;
use qubit_io::BoxOutput;
use qubit_io::BufferedOutput;
use qubit_io::BufferedOutputRecovery;
use qubit_io::CountingOutput;
use qubit_io::Output;
use qubit_io::SeekError;
use qubit_io::Seekable;
use qubit_io::TransferError;
use qubit_io::TransferProgress;
use qubit_io::TransferResult;

#[derive(Clone, Default)]
struct PanicState {
    bytes: Vec<u8>,
    calls: usize,
    panic_next_write: bool,
    panic_next_flush: bool,
}

#[derive(Clone, Default)]
struct PanicOnceSink(Arc<Mutex<PanicState>>);

impl Output for PanicOnceSink {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        let should_panic = {
            let mut state = self.0.lock().expect("panic sink mutex should be available");
            state.calls += 1;
            if state.panic_next_write {
                state.panic_next_write = false;
                if count > 0 {
                    state.bytes.push(input[index]);
                }
                true
            } else {
                state.bytes.extend_from_slice(&input[index..index + count]);
                false
            }
        };
        if should_panic {
            panic!("scripted write panic");
        }
        Ok(count)
    }

    fn flush(&mut self) -> TransferResult<()> {
        let mut state = self.0.lock().expect("panic sink mutex should be available");
        state.calls += 1;
        let should_panic = state.panic_next_flush;
        state.panic_next_flush = false;
        drop(state);
        if should_panic {
            panic!("scripted flush panic");
        }
        Ok(())
    }
}

#[test]
fn test_panic_marks_recovery_indeterminate_and_blocks_io() {
    let sink = PanicOnceSink::default();
    let state = Arc::clone(&sink.0);
    let mut output = BufferedOutput::with_capacity(sink, 8);
    output.write_fully(b"abc").expect("buffer should accept input");
    state.lock().expect("state mutex should be available").panic_next_write = true;

    let result = catch_unwind(AssertUnwindSafe(|| output.flush()));
    assert!(result.is_err());
    let calls_after_panic = state.lock().expect("state mutex should be available").calls;

    assert_eq!(
        ErrorKind::Other,
        output.write(b"z").expect_err("poisoned write must fail").kind()
    );
    assert_eq!(
        ErrorKind::Other,
        output.flush().expect_err("poisoned flush must fail").kind()
    );
    assert_eq!(
        calls_after_panic,
        state.lock().expect("state mutex should be available").calls
    );

    let (sink, recovery) = output.into_parts();
    assert_eq!(
        b"a",
        sink.0.lock().expect("state mutex should be available").bytes.as_slice()
    );
    match recovery {
        BufferedOutputRecovery::Indeterminate(buffer) => assert_eq!(b"abc", buffer.readable()),
        BufferedOutputRecovery::Pending(_) => panic!("a panicking write must be indeterminate"),
    }
}

#[derive(Default)]
struct RawErrorFlushSink {
    writes: usize,
    flushes: usize,
}

impl Output for RawErrorFlushSink {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, _input: &[u8], _index: usize, count: usize) -> TransferResult<usize> {
        self.writes += 1;
        Ok(count)
    }

    fn flush(&mut self) -> TransferResult<()> {
        self.flushes += 1;
        Err(TransferError::from_io(
            Error::from_raw_os_error(13),
            TransferProgress::Exact(0),
        ))
    }
}

#[test]
fn test_flush_preserves_raw_io_leaf_for_empty_and_drained_buffers() {
    for (buffered, expected_progress, expected_writes) in [(false, 0, 0), (true, 3, 1)] {
        let mut output = BufferedOutput::with_capacity(RawErrorFlushSink::default(), 8);
        if buffered {
            output.write_fully(b"abc").expect("input should be buffered");
        }

        let error = output.flush().expect_err("terminal flush should fail");
        assert!(matches!(
            error,
            TransferError::Flush {
                progress: TransferProgress::Exact(progress),
                ..
            } if progress == expected_progress
        ));
        let mut current: Option<&(dyn std::error::Error + 'static)> = Some(&error);
        let mut leaf = None;
        while let Some(cause) = current {
            if let Some(TransferError::Io { cause, progress }) = cause.downcast_ref::<TransferError>() {
                assert_eq!(TransferProgress::Exact(0), *progress);
                leaf = Some(cause);
            }
            current = cause.source();
        }
        let leaf = leaf.expect("source chain should retain the typed terminal I/O leaf");
        let raw = error
            .raw_io_error()
            .expect("outer error should expose terminal I/O leaf");
        assert_eq!(Some(13), raw.raw_os_error());
        assert!(std::ptr::eq(raw, leaf));
        let sink = output.inner();
        assert_eq!(expected_writes, sink.writes);
        assert_eq!(1, sink.flushes);
    }
}

#[derive(Default)]
struct ErrorAfterPrefixSink {
    calls: usize,
    bytes: Vec<u8>,
}

impl Output for ErrorAfterPrefixSink {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        if self.calls == 1 {
            let written = count.min(1);
            self.bytes.extend_from_slice(&input[index..index + written]);
            Ok(written)
        } else {
            Err(TransferError::from_io(
                Error::other("scripted write error"),
                TransferProgress::AtLeast(0),
            ))
        }
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

struct ExactFailureOnceSink {
    calls: usize,
    bytes: Vec<u8>,
}

impl Output for ExactFailureOnceSink {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        if self.calls == 1 {
            let accepted = count.min(2);
            self.bytes.extend_from_slice(&input[index..index + accepted]);
            return Err(TransferError::from_io(
                Error::other("scripted exact-prefix write failure"),
                TransferProgress::Exact(accepted),
            ));
        }
        self.bytes.extend_from_slice(&input[index..index + count]);
        Ok(count)
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_exact_failed_progress_removes_prefix_and_retries_only_suffix() {
    let sink = ExactFailureOnceSink {
        calls: 0,
        bytes: Vec::new(),
    };
    let mut output = BufferedOutput::with_capacity(sink, 8);
    output.write_fully(b"abc").expect("input should buffer");

    let error = output.flush().expect_err("first drain should fail after two items");

    assert_eq!(TransferProgress::Exact(2), error.progress());
    let (sink, recovery) = output.into_parts();
    assert_eq!(b"ab", sink.bytes.as_slice());
    assert!(matches!(recovery, BufferedOutputRecovery::Pending(buffer) if buffer.readable() == b"c"));
}

#[test]
fn test_exact_failed_progress_from_direct_large_write_is_returned_to_caller() {
    let sink = ExactFailureOnceSink {
        calls: 0,
        bytes: Vec::new(),
    };
    let mut output = BufferedOutput::with_capacity(sink, 2);

    let error = output
        .write(b"abcd")
        .expect_err("direct write should fail after two items");

    assert_eq!(TransferProgress::Exact(2), error.progress());
    let (sink, recovery) = output.into_parts();
    assert_eq!(b"ab", sink.bytes.as_slice());
    assert!(matches!(recovery, BufferedOutputRecovery::Pending(buffer) if buffer.is_empty()));
}

struct AtLeastFailureOnceSink {
    state: Arc<Mutex<PanicState>>,
}

struct RawOsAtLeastFailureSink {
    cause: Option<Error>,
    calls: Arc<Mutex<usize>>,
}

#[derive(Debug)]
struct CustomIoPayload {
    source: CustomPayloadSource,
}

#[derive(Debug)]
struct CustomPayloadSource;

impl std::fmt::Display for CustomPayloadSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("custom payload source")
    }
}

impl std::error::Error for CustomPayloadSource {}

impl std::fmt::Display for CustomIoPayload {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("custom lower-level payload")
    }
}

impl std::error::Error for CustomIoPayload {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

struct IndeterminateMirrorFailureSink {
    primary_cause: Option<Error>,
}

impl Output for IndeterminateMirrorFailureSink {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, _input: &[u8], _index: usize, _count: usize) -> TransferResult<usize> {
        Err(TransferError::mirror(
            Some(TransferError::from_io(
                self.primary_cause
                    .take()
                    .expect("primary raw OS cause is available for the first write"),
                TransferProgress::AtLeast(1),
            )),
            Some(TransferError::from_io(
                Error::new(
                    ErrorKind::BrokenPipe,
                    CustomIoPayload {
                        source: CustomPayloadSource,
                    },
                ),
                TransferProgress::AtLeast(2),
            )),
            TransferProgress::AtLeast(1),
            TransferProgress::AtLeast(2),
        )
        .expect("mirror failure has causes"))
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

struct CustomPayloadAtLeastFailureSink;

impl Output for RawOsAtLeastFailureSink {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, _input: &[u8], _index: usize, _count: usize) -> TransferResult<usize> {
        *self.calls.lock().expect("sink call counter should be available") += 1;
        Err(TransferError::from_io(
            self.cause
                .take()
                .expect("raw OS cause is available for the first write"),
            TransferProgress::AtLeast(2),
        ))
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

impl Output for CustomPayloadAtLeastFailureSink {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, _input: &[u8], _index: usize, _count: usize) -> TransferResult<usize> {
        Err(TransferError::from_io(
            Error::other(CustomIoPayload {
                source: CustomPayloadSource,
            }),
            TransferProgress::AtLeast(2),
        ))
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

impl Output for AtLeastFailureOnceSink {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        let mut state = self.state.lock().expect("sink state should be available");
        state.calls += 1;
        let accepted = count.min(2);
        state.bytes.extend_from_slice(&input[index..index + accepted]);
        Err(TransferError::from_io(
            Error::other("scripted lower-bound write failure"),
            TransferProgress::AtLeast(accepted),
        ))
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_at_least_failed_progress_is_indeterminate_and_drop_does_not_replay() {
    let state = Arc::new(Mutex::new(PanicState::default()));
    let sink = AtLeastFailureOnceSink {
        state: Arc::clone(&state),
    };
    let mut output = BufferedOutput::with_capacity(sink, 8);
    output.write_fully(b"abcde").expect("input should buffer");

    let error = output.flush().expect_err("scripted write should fail");

    assert_eq!(TransferProgress::AtLeast(2), error.progress());
    let calls_after_failure = state.lock().expect("sink state should be available").calls;
    let rejected = output
        .write(b"z")
        .expect_err("uncertain output must reject more writes");
    assert_eq!(TransferProgress::Exact(0), rejected.progress());
    assert!(matches!(
        &rejected,
        TransferError::RecoveryRequired { cause, .. }
            if cause.progress() == TransferProgress::AtLeast(2)
    ));
    assert_eq!(
        "scripted lower-bound write failure",
        rejected
            .raw_io_error()
            .expect("rejection retains the first diagnostic")
            .to_string()
    );
    let rejected_again = output
        .flush()
        .expect_err("repeated recovery rejection must retain its cause");
    assert_eq!(
        "scripted lower-bound write failure",
        rejected_again
            .raw_io_error()
            .expect("second rejection retains the first diagnostic")
            .to_string()
    );
    assert_eq!(
        calls_after_failure,
        state.lock().expect("sink state should be available").calls
    );
    let calls_after_error = state.lock().expect("sink state should be available").calls;
    drop(output);
    assert_eq!(
        calls_after_error,
        state.lock().expect("sink state should be available").calls,
        "dropping recovered output must not replay the uncertain suffix"
    );
    assert_eq!(
        b"ab",
        state.lock().expect("sink state should be available").bytes.as_slice()
    );
}

#[test]
fn test_counting_output_at_least_failure_keeps_only_unconfirmed_outer_suffix() {
    let state = Arc::new(Mutex::new(PanicState::default()));
    let counting = CountingOutput::new(AtLeastFailureOnceSink {
        state: Arc::clone(&state),
    });
    let mut output = BufferedOutput::with_capacity(counting, 8);
    output.write_fully(b"abc").expect("outer buffer accepts data");

    let error = output.flush().expect_err("underlying write fails after prefix");
    assert_eq!(TransferProgress::AtLeast(2), error.progress());
    let (counting, recovery) = output.into_parts();
    assert_eq!(2, counting.items_written());
    assert!(matches!(recovery, BufferedOutputRecovery::Indeterminate(buffer)
        if buffer.readable() == b"c"));
    assert_eq!(
        b"ab",
        state.lock().expect("sink state should be available").bytes.as_slice()
    );
}

#[test]
fn test_mirror_indeterminate_failure_preserves_each_branch_through_recovery() {
    let primary_creation_error = Error::from_raw_os_error(13);
    let primary_kind = primary_creation_error.kind();
    let primary_code = primary_creation_error.raw_os_error();
    let mut output = BufferedOutput::with_capacity(
        IndeterminateMirrorFailureSink {
            primary_cause: Some(primary_creation_error),
        },
        8,
    );
    output.write_fully(b"abc").expect("input should buffer");

    let first = output.flush().expect_err("mirror write should fail");
    let primary = first.primary_error().expect("primary branch");
    let branch = first.branch_error().expect("mirrored branch");
    assert_eq!(primary_kind, primary.kind());
    assert_eq!(ErrorKind::BrokenPipe, branch.kind());
    let primary_io = primary.raw_io_error().unwrap();
    assert_eq!(primary_code, primary_io.raw_os_error());
    let branch_io = branch.raw_io_error().expect("branch I/O error");
    let payload = branch_io
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<CustomIoPayload>())
        .expect("branch custom payload");
    assert!(std::error::Error::source(payload).is_some());

    let second = output.flush().expect_err("indeterminate retry must be rejected");
    assert!(matches!(second, TransferError::RecoveryRequired { .. }));
    let recovery = second.recovery_cause().expect("original mirror cause");
    assert_eq!(primary_kind, recovery.primary_error().unwrap().kind());
    assert_eq!(ErrorKind::BrokenPipe, recovery.branch_error().unwrap().kind());
    let recovery_primary_io = recovery.primary_error().unwrap().raw_io_error().unwrap();
    assert_eq!(primary_code, recovery_primary_io.raw_os_error());
    assert!(std::ptr::eq(primary_io, recovery_primary_io));
    let recovery_payload = recovery
        .branch_error()
        .unwrap()
        .raw_io_error()
        .unwrap()
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<CustomIoPayload>())
        .expect("recovery branch custom payload");
    assert!(std::ptr::eq(payload, recovery_payload));
}

#[test]
fn test_at_least_failure_and_recovery_share_original_io_cause() {
    let expected_error = Error::from_raw_os_error(5);
    let expected_kind = expected_error.kind();
    let expected_code = expected_error.raw_os_error();
    let mut output = BufferedOutput::with_capacity(
        RawOsAtLeastFailureSink {
            cause: Some(expected_error),
            calls: Arc::new(Mutex::new(0)),
        },
        8,
    );
    output.write_fully(b"abcde").expect("input should buffer");

    let first = output.flush().expect_err("scripted write should fail");
    let first_io = first.raw_io_error().expect("first error should retain I/O cause");
    assert_eq!(expected_kind, first.kind());
    assert_eq!(expected_code, first_io.raw_os_error());
    assert_eq!(TransferProgress::AtLeast(2), first.progress());
    let first_shared_cause =
        transfer_error_in_source_chain(&first).expect("first error source should retain the shared transfer cause");
    assert!(std::ptr::eq(
        first_io,
        first_shared_cause.raw_io_error().expect("shared source I/O cause"),
    ));

    let second = output.flush().expect_err("indeterminate output should reject retry");
    let second_io = second.raw_io_error().expect("recovery error should retain I/O cause");
    assert_eq!(expected_kind, second.kind());
    assert_eq!(expected_code, second_io.raw_os_error());
    assert!(matches!(second, TransferError::RecoveryRequired { .. }));
    assert!(std::ptr::eq(first_io, second_io));
    assert!(std::ptr::eq(
        transfer_error_in_source_chain(&second).expect("recovery source should retain the shared transfer cause"),
        second.recovery_cause().expect("original recovery cause"),
    ));
}

#[test]
fn test_nested_direct_write_and_recovery_share_original_io_cause() {
    let expected_error = Error::from_raw_os_error(5);
    let expected_kind = expected_error.kind();
    let expected_code = expected_error.raw_os_error();
    let calls = Arc::new(Mutex::new(0));
    let inner = BufferedOutput::with_capacity(
        RawOsAtLeastFailureSink {
            cause: Some(expected_error),
            calls: Arc::clone(&calls),
        },
        4,
    );
    let mut outer = BufferedOutput::with_capacity(inner, 4);

    let first = outer.write(b"abcde").expect_err("nested direct write should fail");
    let first_io = first.raw_io_error().expect("first error should retain an I/O cause");
    assert_eq!(TransferProgress::AtLeast(2), first.progress());
    let first_shared_cause =
        transfer_error_in_source_chain(&first).expect("first error source should retain the selected structured cause");
    let original_io = first_shared_cause
        .raw_io_error()
        .expect("structured cause should locate the original I/O leaf");
    let second = outer
        .write(b"abcde")
        .expect_err("latched output should reject another write");
    let second_io = second
        .raw_io_error()
        .expect("recovery error should retain an I/O cause");
    assert!(matches!(
        &second,
        TransferError::RecoveryRequired {
            progress: TransferProgress::Exact(0),
            ..
        }
    ));
    let recovery_cause =
        transfer_error_in_source_chain(&second).expect("recovery source should retain the shared cause");
    let recovery_io = recovery_cause
        .raw_io_error()
        .expect("recovery structured cause should locate the original I/O leaf");
    assert_eq!(expected_kind, recovery_io.kind());
    assert_eq!(expected_code, recovery_io.raw_os_error());
    assert!(std::ptr::eq(original_io, recovery_io));
    assert!(std::ptr::eq(
        recovery_cause,
        second
            .recovery_cause()
            .expect("recovery error should expose its original cause"),
    ));
    assert_eq!(1, *calls.lock().expect("sink call counter should be available"));
    assert_eq!(
        (
            expected_kind,
            expected_code,
            true,
            expected_kind,
            expected_code,
            true,
            true,
        ),
        (
            first.kind(),
            first_io.raw_os_error(),
            std::ptr::eq(first_io, original_io),
            second.kind(),
            second_io.raw_os_error(),
            std::ptr::eq(first_io, second_io),
            std::ptr::eq(second_io, recovery_io),
        ),
        "both accessors should expose the same original raw OS error",
    );
}

fn transfer_error_in_source_chain<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a TransferError> {
    let mut error = error.source()?;
    loop {
        if let Some(transfer_error) = error.downcast_ref::<TransferError>() {
            return Some(transfer_error);
        }
        error = error.source()?;
    }
}

fn mirror_diagnostic(error: &TransferError) -> Option<&TransferError> {
    if error.branch_error().is_some() {
        return Some(error);
    }
    let mut source: &(dyn std::error::Error + 'static) = error;
    loop {
        source = source.source()?;
        if let Some(diagnostic) = source.downcast_ref::<TransferError>()
            && diagnostic.branch_error().is_some()
        {
            return Some(diagnostic);
        }
    }
}

#[derive(Clone, Copy)]
enum MirrorWriteResult {
    Error {
        primary: TransferProgress,
        mirrored: TransferProgress,
    },
    Success(usize),
}

struct MirrorWriteStep {
    request: &'static [u8],
    result: MirrorWriteResult,
}

struct MirrorOverreportSink {
    steps: Vec<MirrorWriteStep>,
    writes: usize,
    flushes: usize,
}

impl Output for MirrorOverreportSink {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        let step = self.steps.get(self.writes).expect("unexpected underlying write");
        assert_eq!(step.request, &input[index..index + count]);
        self.writes += 1;
        match step.result {
            MirrorWriteResult::Error { primary, mirrored } => {
                let cause = TransferError::from_io(Error::other("scripted mirrored write error"), mirrored);
                Err(TransferError::mirror(None, Some(cause), primary, mirrored)
                    .expect("mirror failure has a branch cause"))
            }
            MirrorWriteResult::Success(written) => Ok(written),
        }
    }

    fn flush(&mut self) -> TransferResult<()> {
        self.flushes += 1;
        panic!("unexpected final flush")
    }
}

#[test]
fn test_sync_drain_mirror_overreport_preserves_window() {
    let scenarios = [
        (
            vec![MirrorWriteStep {
                request: b"abc",
                result: MirrorWriteResult::Error {
                    primary: TransferProgress::Exact(1),
                    mirrored: TransferProgress::Exact(4),
                },
            }],
            TransferProgress::AtLeast(0),
            TransferProgress::Exact(4),
            b"abc".as_slice(),
            1,
        ),
        (
            vec![
                MirrorWriteStep {
                    request: b"abc",
                    result: MirrorWriteResult::Success(1),
                },
                MirrorWriteStep {
                    request: b"bc",
                    result: MirrorWriteResult::Error {
                        primary: TransferProgress::Exact(1),
                        mirrored: TransferProgress::Exact(3),
                    },
                },
            ],
            TransferProgress::AtLeast(1),
            TransferProgress::Exact(3),
            b"bc".as_slice(),
            2,
        ),
    ];

    for (steps, expected_progress, expected_mirrored, expected_window, expected_writes) in scenarios {
        let mut output = BufferedOutput::with_capacity(
            MirrorOverreportSink {
                steps,
                writes: 0,
                flushes: 0,
            },
            4,
        );
        output.write_fully(b"abc").expect("input should buffer");

        let error = output.flush().expect_err("over-reported mirror progress must fail");
        assert_eq!(ErrorKind::InvalidData, error.kind());
        assert_eq!(expected_progress, error.progress());
        let diagnostic = mirror_diagnostic(&error).expect("mirror diagnostic is retained");
        assert_eq!(TransferProgress::Exact(1), diagnostic.progress());
        assert!(diagnostic.primary_error().is_none());
        assert_eq!(
            Some(expected_mirrored),
            diagnostic.branch_error().map(TransferError::progress)
        );

        let retry = output.flush().expect_err("indeterminate output must reject retry");
        assert!(matches!(
            retry,
            TransferError::RecoveryRequired {
                progress: TransferProgress::Exact(0),
                ..
            }
        ));
        let (sink, recovery) = output.into_parts();
        match recovery {
            BufferedOutputRecovery::Indeterminate(buffer) => assert_eq!(expected_window, buffer.readable()),
            BufferedOutputRecovery::Pending(_) => panic!("over-reported mirror progress is indeterminate"),
        }
        assert_eq!(expected_writes, sink.writes);
        assert_eq!(0, sink.flushes);
    }

    let mut output = BufferedOutput::with_capacity(
        MirrorOverreportSink {
            steps: vec![MirrorWriteStep {
                request: b"abc",
                result: MirrorWriteResult::Error {
                    primary: TransferProgress::Exact(1),
                    mirrored: TransferProgress::Exact(2),
                },
            }],
            writes: 0,
            flushes: 0,
        },
        4,
    );
    output.write_fully(b"abc").expect("input should buffer");

    let error = output.flush().expect_err("primary write failure must be returned");
    assert_eq!(TransferProgress::Exact(1), error.progress());
    let diagnostic = mirror_diagnostic(&error).expect("mirror diagnostic is retained");
    assert_eq!(TransferProgress::Exact(1), diagnostic.progress());
    assert!(diagnostic.primary_error().is_none());
    assert_eq!(
        Some(TransferProgress::Exact(2)),
        diagnostic.branch_error().map(TransferError::progress)
    );
    let (sink, recovery) = output.into_parts();
    assert_eq!(1, sink.writes);
    assert_eq!(0, sink.flushes);
    assert!(matches!(recovery, BufferedOutputRecovery::Pending(buffer) if buffer.readable() == b"bc"));
}

fn custom_payload_source_in_source_chain<'a>(
    mut error: &'a (dyn std::error::Error + 'static),
) -> Option<&'a CustomPayloadSource> {
    loop {
        if let Some(source) = error.downcast_ref::<CustomPayloadSource>() {
            return Some(source);
        }
        error = error.source()?;
    }
}

#[test]
fn test_at_least_failure_and_recovery_retain_custom_payload_source_chain() {
    let mut output = BufferedOutput::with_capacity(CustomPayloadAtLeastFailureSink, 8);
    output.write_fully(b"abcde").expect("input should buffer");

    let first = output.flush().expect_err("scripted write should fail");
    assert!(matches!(
        &first,
        TransferError::Io {
            progress: TransferProgress::AtLeast(2),
            ..
        }
    ));
    let first_io = first.raw_io_error().expect("first error should retain I/O cause");
    let first_shared_cause =
        transfer_error_in_source_chain(&first).expect("first error source should retain the shared transfer cause");
    assert!(std::ptr::eq(
        first_io,
        first_shared_cause.raw_io_error().expect("shared source I/O cause"),
    ));
    let first_payload = first_io
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<CustomIoPayload>())
        .expect("first I/O error should retain its custom payload");
    let first_payload_source = std::error::Error::source(first_payload)
        .and_then(|source| source.downcast_ref::<CustomPayloadSource>())
        .expect("first custom payload should expose its source");
    assert!(std::ptr::eq(
        first_payload_source,
        std::error::Error::source(first_io)
            .and_then(|source| source.downcast_ref::<CustomPayloadSource>())
            .expect("original I/O error should expose the payload source"),
    ));
    assert!(std::ptr::eq(
        first_payload_source,
        custom_payload_source_in_source_chain(&first).expect("first error chain should reach payload source"),
    ));

    let second = output.flush().expect_err("indeterminate output should reject retry");
    assert!(matches!(
        &second,
        TransferError::RecoveryRequired {
            progress: TransferProgress::Exact(0),
            ..
        }
    ));
    assert_eq!(
        TransferProgress::AtLeast(2),
        second.recovery_cause().expect("original cause").progress()
    );
    let second_io = second.raw_io_error().expect("recovery error should retain I/O cause");
    assert!(std::ptr::eq(
        std::error::Error::source(&second)
            .and_then(|source| source.downcast_ref::<TransferError>())
            .expect("recovery source should retain the shared transfer cause"),
        second.recovery_cause().expect("original recovery cause"),
    ));
    let second_payload = second_io
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<CustomIoPayload>())
        .expect("recovery I/O error should retain the same custom payload");
    assert!(std::ptr::eq(first_io, second_io));
    assert!(std::ptr::eq(first_payload, second_payload));
    let second_payload_source = std::error::Error::source(second_payload)
        .and_then(|source| source.downcast_ref::<CustomPayloadSource>())
        .expect("recovery custom payload should expose its source");
    assert!(std::ptr::eq(first_payload_source, second_payload_source));
    assert!(std::ptr::eq(
        second_payload_source,
        std::error::Error::source(second_io)
            .and_then(|source| source.downcast_ref::<CustomPayloadSource>())
            .expect("recovery I/O error should expose the payload source"),
    ));
    assert!(std::ptr::eq(
        second_payload_source,
        custom_payload_source_in_source_chain(&second).expect("recovery chain should reach payload source"),
    ));
}

#[derive(Default)]
struct ExactPartialErrorSink {
    calls: usize,
    bytes: Vec<u8>,
}

impl Output for ExactPartialErrorSink {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        if self.calls == 1 {
            self.bytes.push(input[index]);
            return Err(TransferError::from_io(
                Error::other("scripted drain failure after one item"),
                TransferProgress::Exact(1),
            ));
        }
        self.bytes.extend_from_slice(&input[index..index + count]);
        Ok(count)
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_new_write_reports_old_buffer_drain_progress_separately() {
    let sink = ExactPartialErrorSink::default();
    let mut output = BufferedOutput::with_capacity(sink, 2);
    assert_eq!(1, output.write(b"a").expect("first item should buffer"));
    assert_eq!(1, output.write(b"b").expect("second item should buffer"));

    let error = output.write(b"c").expect_err("draining old data should fail");

    assert_eq!(TransferProgress::Exact(0), error.progress());
    match &error {
        TransferError::Drain { cause, progress } => {
            assert_eq!(TransferProgress::Exact(0), *progress);
            assert_eq!(TransferProgress::Exact(1), cause.progress());
        }
        _ => panic!("new write should report a structured old-buffer drain failure"),
    }
    let (sink, recovery) = output.into_parts();
    assert_eq!(b"a", sink.bytes.as_slice());
    assert!(matches!(recovery, BufferedOutputRecovery::Pending(buffer) if buffer.readable() == b"b"));
}

#[test]
fn test_regular_write_error_recovers_pending_suffix() {
    let mut output = BufferedOutput::with_capacity(ErrorAfterPrefixSink::default(), 4);
    output.write_fully(b"abc").expect("buffer should accept input");
    let error = output.flush().expect_err("second write should fail");

    let (sink, recovery) = output.into_parts();
    assert_eq!(ErrorKind::Other, error.kind());
    assert_eq!(b"a", sink.bytes.as_slice());
    match recovery {
        BufferedOutputRecovery::Indeterminate(buffer) => assert_eq!(b"bc", buffer.readable()),
        BufferedOutputRecovery::Pending(_) => panic!("ordinary write errors may have side effects"),
    }
}

#[derive(Default)]
struct KnownZeroBrokenPipeSink {
    calls: usize,
    bytes: Vec<u8>,
}

impl Output for KnownZeroBrokenPipeSink {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        if self.calls == 2 {
            return Err(TransferError::from_io(
                Error::new(ErrorKind::BrokenPipe, "scripted zero-progress failure"),
                TransferProgress::Exact(0),
            ));
        }
        self.bytes.extend_from_slice(&input[index..index + count]);
        Ok(count)
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_known_zero_error_keeps_suffix_pending_and_retry_does_not_duplicate() {
    let mut output = BufferedOutput::with_capacity(BoxOutput::new(Box::new(KnownZeroBrokenPipeSink::default())), 8);
    output.write_fully(b"^").expect("first byte should buffer");
    output.flush().expect("first write should deliver the prefix");
    output.write_fully(b"A!").expect("remaining bytes should buffer");

    let error = output.flush().expect_err("second write should fail");
    assert_eq!(ErrorKind::BrokenPipe, error.kind());
    output.flush().expect("retry should drain the confirmed suffix");
    let (sink, recovery) = output.into_parts();
    assert_eq!(b"^A!", sink.get_ref().bytes.as_slice());
    assert!(matches!(recovery, BufferedOutputRecovery::Pending(buffer) if buffer.is_empty()));
}

struct ExactOuterErrorWithAtLeastPayloadSink;

impl Output for ExactOuterErrorWithAtLeastPayloadSink {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, _input: &[u8], _index: usize, _count: usize) -> TransferResult<usize> {
        let payload = TransferError::from_io(
            Error::other("payload reports uncertain progress"),
            TransferProgress::AtLeast(1),
        );
        Err(TransferError::from_io(
            Error::new(ErrorKind::BrokenPipe, payload),
            TransferProgress::Exact(0),
        ))
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_exact_outer_io_progress_does_not_inspect_payload_source_progress() {
    let mut output = BufferedOutput::with_capacity(ExactOuterErrorWithAtLeastPayloadSink, 8);
    output.write_fully(b"abc").expect("input should buffer");

    let error = output.flush().expect_err("scripted write should fail");

    assert_eq!(ErrorKind::BrokenPipe, error.kind());
    assert_eq!(TransferProgress::Exact(0), error.progress());
    let (_, recovery) = output.into_parts();
    assert!(matches!(recovery, BufferedOutputRecovery::Pending(buffer) if buffer.readable() == b"abc"));
}

#[derive(Clone, Default)]
struct ObservableErrorSink(Arc<Mutex<(usize, Vec<u8>)>>);

impl Output for ObservableErrorSink {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        let mut state = self.0.lock().expect("observable sink mutex should be available");
        state.0 += 1;
        match state.0 {
            1 => {
                state.1.push(input[index]);
                Ok(1)
            }
            2 => {
                state.1.push(input[index]);
                Err(TransferError::from_io(
                    Error::other("scripted side-effecting write error"),
                    TransferProgress::AtLeast(0),
                ))
            }
            _ => {
                state.1.extend_from_slice(&input[index..index + count]);
                Ok(count)
            }
        }
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_nested_old_buffer_drain_latches_outer_recovery() {
    let sink = ObservableErrorSink::default();
    let state = Arc::clone(&sink.0);
    let mut inner = BufferedOutput::with_capacity(sink, 4);
    inner
        .write_fully(b"abc")
        .expect("inner buffer should accept the old window");
    let mut outer = BufferedOutput::with_capacity(inner, 4);
    outer
        .write_fully(b"de")
        .expect("outer buffer should accept the new window");

    let first_error = outer
        .flush()
        .expect_err("outer flush should fail while draining the inner old window");
    assert_eq!(ErrorKind::Other, first_error.kind());
    match &first_error {
        TransferError::Drain { cause, progress } => {
            assert_eq!(TransferProgress::Exact(0), *progress);
            assert_eq!(TransferProgress::AtLeast(1), cause.progress());
        }
        _ => panic!("outer flush should retain the nested old-window drain error"),
    }
    {
        let terminal = state.lock().expect("observable sink mutex should be available");
        assert_eq!(2, terminal.0);
        assert_eq!(b"ab", terminal.1.as_slice());
    }

    let rejected = outer
        .write(b"z")
        .expect_err("outer recovery latch must reject a new write immediately");
    assert_eq!(TransferProgress::Exact(0), rejected.progress());
    match &rejected {
        TransferError::RecoveryRequired { cause, progress } => {
            assert_eq!(TransferProgress::Exact(0), *progress);
            match cause.as_ref() {
                TransferError::Drain { cause, progress } => {
                    assert_eq!(TransferProgress::Exact(0), *progress);
                    assert_eq!(TransferProgress::AtLeast(1), cause.progress());
                }
                _ => panic!("recovery error should retain the original outer drain"),
            }
        }
        _ => panic!("latched outer recovery should reject the write"),
    }
    {
        let terminal = state.lock().expect("observable sink mutex should be available");
        assert_eq!(2, terminal.0, "rejected write must not reach the terminal sink");
        assert_eq!(b"ab", terminal.1.as_slice());
    }

    let (inner, outer_recovery) = outer.into_parts();
    match outer_recovery {
        BufferedOutputRecovery::Indeterminate(buffer) => {
            assert_eq!(b"de", buffer.readable());
        }
        BufferedOutputRecovery::Pending(_) => {
            panic!("nested indeterminate drain must latch outer recovery")
        }
    }
    let (terminal_sink, inner_recovery) = inner.into_parts();
    match inner_recovery {
        BufferedOutputRecovery::Indeterminate(buffer) => {
            assert_eq!(b"bc", buffer.readable());
        }
        BufferedOutputRecovery::Pending(_) => {
            panic!("side-effecting inner drain must remain indeterminate")
        }
    }
    drop(terminal_sink);
    let terminal = state.lock().expect("observable sink mutex should be available");
    assert_eq!(2, terminal.0, "decomposition must not retry terminal writes");
    assert_eq!(b"ab", terminal.1.as_slice());
}

#[test]
fn test_side_effecting_write_error_is_not_replayed_or_classified_pending() {
    let sink = ObservableErrorSink::default();
    let state = Arc::clone(&sink.0);
    let mut output = BufferedOutput::with_capacity(sink, 4);
    output.write_fully(b"abc").expect("buffer should accept input");
    let error = output
        .flush()
        .expect_err("second write should fail after its side effect");
    assert_eq!(ErrorKind::Other, error.kind());
    let after_error = state.lock().expect("state mutex should be available").clone();
    assert_eq!(2, after_error.0);
    assert_eq!(b"ab", after_error.1.as_slice());
    drop(output);
    let after_drop = state.lock().expect("state mutex should be available").clone();
    assert_eq!(after_error, after_drop, "drop must not replay uncertain bytes");
}

#[test]
fn test_side_effecting_write_error_parts_keep_only_unconfirmed_suffix() {
    let sink = ObservableErrorSink::default();
    let state = Arc::clone(&sink.0);
    let mut output = BufferedOutput::with_capacity(sink, 4);
    output.write_fully(b"abc").expect("buffer should accept input");
    let error = output
        .flush()
        .expect_err("second write should fail after its side effect");
    assert_eq!(ErrorKind::Other, error.kind());
    let (sink, recovery) = output.into_parts();
    assert_eq!(2, state.lock().expect("state mutex should be available").0);
    match recovery {
        BufferedOutputRecovery::Indeterminate(buffer) => assert_eq!(b"bc", buffer.readable()),
        BufferedOutputRecovery::Pending(_) => panic!("ordinary write errors may have side effects"),
    }
    drop(sink);
    assert_eq!(2, state.lock().expect("state mutex should be available").0);
}

#[test]
fn test_large_direct_write_error_is_indeterminate_with_no_buffered_suffix() {
    let sink = ObservableErrorSink::default();
    let state = Arc::clone(&sink.0);
    state.lock().expect("state mutex should be available").0 = 1;
    let mut output = BufferedOutput::with_capacity(sink, 4);
    let error = output
        .write(b"large")
        .expect_err("direct write should fail after side effect");
    assert_eq!(ErrorKind::Other, error.kind());
    let after_error = state.lock().expect("state mutex should be available").clone();
    assert_eq!(2, after_error.0);
    assert_eq!(b"l", after_error.1.as_slice());
    let (sink, recovery) = output.into_parts();
    assert!(matches!(recovery, BufferedOutputRecovery::Indeterminate(buffer) if buffer.is_empty()));
    drop(sink);
    assert_eq!(after_error, *state.lock().expect("state mutex should be available"));
}

#[test]
fn test_direct_write_and_inner_flush_panics_poison_all_write_paths() {
    let sink = PanicOnceSink::default();
    let state = Arc::clone(&sink.0);
    let mut output = BufferedOutput::with_capacity(sink, 4);
    state.lock().expect("state mutex should be available").panic_next_write = true;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| output.write(b"large")));
    assert!(result.is_err());

    assert_eq!(
        ErrorKind::Other,
        output.write(b"").expect_err("empty writes must check poison").kind()
    );
    // SAFETY: The empty range is valid for the empty source slice.
    assert_eq!(
        ErrorKind::Other,
        unsafe { output.write_unchecked(&[], 0, 0) }
            .expect_err("unchecked writes must check poison")
            .kind()
    );
    // SAFETY: The empty range is valid for the empty source slice.
    assert_eq!(
        ErrorKind::Other,
        unsafe { Output::write_unchecked(&mut output, &[], 0, 0) }
            .expect_err("trait writes must check poison")
            .kind()
    );
    // SAFETY: The empty range is valid for the empty source slice.
    assert_eq!(
        ErrorKind::Other,
        unsafe { Output::write_fully_unchecked(&mut output, &[], 0, 0) }
            .expect_err("trait write_fully_unchecked must check poison")
            .kind()
    );
    assert_eq!(
        ErrorKind::Other,
        output
            .write_fully(b"")
            .expect_err("write_fully must check poison")
            .kind()
    );
    assert_eq!(
        ErrorKind::Other,
        output.flush().expect_err("flush must check poison").kind()
    );
    assert_eq!(
        ErrorKind::Other,
        output
            .ensure_spare_capacity(0)
            .expect_err("capacity ensure must check poison")
            .kind()
    );
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = output.spare_raw_parts_mut();
        }))
        .is_err()
    );
    // SAFETY: The count is zero and no elements are initialized.
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { output.advance(0) })).is_err());
    let calls_before_parts = state.lock().expect("state mutex should be available").calls;

    let (sink, recovery) = output.into_parts();
    assert_eq!(
        calls_before_parts,
        sink.0.lock().expect("state mutex should be available").calls
    );
    assert!(matches!(&recovery, BufferedOutputRecovery::Indeterminate(_)));
}

#[test]
fn test_inner_flush_panic_is_indeterminate_and_into_parts_does_not_retry() {
    let sink = PanicOnceSink::default();
    let state = Arc::clone(&sink.0);
    let mut output = BufferedOutput::with_capacity(sink, 4);
    output.write_fully(b"x").expect("buffer should accept input");
    state.lock().expect("state mutex should be available").panic_next_flush = true;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| output.flush()));
    assert!(result.is_err());
    let calls_after_panic = state.lock().expect("state mutex should be available").calls;
    let (sink, recovery) = output.into_parts();
    assert!(matches!(&recovery, BufferedOutputRecovery::Indeterminate(_)));
    drop(sink);
    drop(recovery);
    assert_eq!(
        calls_after_panic,
        state.lock().expect("state mutex should be available").calls
    );
}

#[test]
fn test_poisoned_buffered_output_drop_does_not_retry_pending_write() {
    let sink = PanicOnceSink::default();
    let state = Arc::clone(&sink.0);
    let mut output = BufferedOutput::with_capacity(sink, 8);
    output.write_fully(b"abc").expect("buffer accepts input");
    state.lock().expect("state lock").panic_next_write = true;
    assert!(catch_unwind(AssertUnwindSafe(|| output.flush())).is_err());
    assert_eq!(3, output.capacity() - output.spare_capacity());
    let before = {
        let state = state.lock().expect("state lock");
        (state.calls, state.bytes.clone())
    };
    assert_eq!(1, before.0);
    assert_eq!(b"a", before.1.as_slice());
    drop(output);
    let after = state.lock().expect("state lock");
    assert_eq!(before.0, after.calls, "drop must not retry inner I/O");
    assert_eq!(before.1, after.bytes, "drop must not replay uncertain bytes");
}

#[derive(Default)]
struct PanicSeekSink(AtomicBool);

impl Output for PanicSeekSink {
    type Item = u8;

    unsafe fn write_unchecked(&mut self, _input: &[u8], _index: usize, count: usize) -> TransferResult<usize> {
        Ok(count)
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

impl Seekable for PanicSeekSink {
    type Unit = u8;

    fn seek_to(&mut self, _position: std::io::SeekFrom) -> std::result::Result<u64, SeekError> {
        if self.0.seq_cst().swap(false) {
            panic!("scripted seek panic");
        }
        Ok(0)
    }
}

#[test]
fn test_seek_panic_is_indeterminate_and_blocks_position_queries() {
    let inner = PanicSeekSink::default();
    inner.0.store_seq_cst(true);
    let mut output = BufferedOutput::with_capacity(inner, 4);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        output.seek_to(std::io::SeekFrom::Start(0))
    }));
    assert!(result.is_err());
    assert_eq!(
        ErrorKind::Other,
        output
            .stream_position()
            .expect_err("position query must check poison")
            .kind()
    );
    assert_eq!(
        ErrorKind::Other,
        output
            .seek_to(std::io::SeekFrom::Current(0))
            .expect_err("seek must check poison")
            .kind()
    );
    let (_, recovery) = output.into_parts();
    assert!(matches!(&recovery, BufferedOutputRecovery::Indeterminate(_)));
}

thread_local! {
    static DROP_COUNTS: RefCell<Option<Arc<(AtomicUsize, AtomicUsize)>>> =
        const { RefCell::new(None) };
}

struct DropItem(Arc<(AtomicUsize, AtomicUsize)>);

impl Default for DropItem {
    fn default() -> Self {
        DROP_COUNTS.with(|counts| {
            let counts = counts.borrow();
            let counts = counts.as_ref().expect("drop counters should be installed");
            counts.0.seq_cst().fetch_add(1);
            Self(Arc::clone(counts))
        })
    }
}

impl Clone for DropItem {
    fn clone(&self) -> Self {
        self.0.0.seq_cst().fetch_add(1);
        Self(Arc::clone(&self.0))
    }
}

impl Drop for DropItem {
    fn drop(&mut self) {
        self.0.1.seq_cst().fetch_add(1);
    }
}

struct PanicDropSink;

impl Output for PanicDropSink {
    type Item = DropItem;

    unsafe fn write_unchecked(&mut self, _input: &[DropItem], _index: usize, _count: usize) -> TransferResult<usize> {
        panic!("scripted non-Copy write panic");
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

#[derive(Default)]
struct ErrorDropSink {
    calls: usize,
}

impl Output for ErrorDropSink {
    type Item = DropItem;

    unsafe fn write_unchecked(&mut self, _input: &[DropItem], _index: usize, count: usize) -> TransferResult<usize> {
        self.calls += 1;
        if self.calls == 1 {
            Ok(count.min(1))
        } else {
            Err(TransferError::from_io(
                Error::other("scripted non-Copy write error"),
                TransferProgress::AtLeast(0),
            ))
        }
    }

    fn flush(&mut self) -> TransferResult<()> {
        Ok(())
    }
}

#[test]
fn test_non_copy_items_are_dropped_once_after_panic_recovery() {
    let counts = Arc::new((AtomicUsize::new(0), AtomicUsize::new(0)));
    DROP_COUNTS.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&counts)));
    let input = [DropItem::default()];
    let mut output = BufferedOutput::with_capacity(PanicDropSink, 4);
    output.write_fully(&input).expect("buffer should clone non-Copy item");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| output.flush()));
    assert!(result.is_err());
    let (_inner, recovery) = output.into_parts();
    assert!(matches!(recovery, BufferedOutputRecovery::Indeterminate(_)));
    drop(recovery);
    drop(input);
    assert_eq!(counts.0.load_seq_cst(), counts.1.load_seq_cst());
    DROP_COUNTS.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn test_non_copy_items_are_dropped_once_after_indeterminate_error_recovery() {
    let counts = Arc::new((AtomicUsize::new(0), AtomicUsize::new(0)));
    DROP_COUNTS.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&counts)));
    let input = [DropItem::default(), DropItem::default()];
    let mut output = BufferedOutput::with_capacity(ErrorDropSink::default(), 4);
    output.write_fully(&input).expect("buffer should clone non-Copy items");
    let error = output.flush().expect_err("second write should fail");
    let (_inner, recovery) = output.into_parts();
    assert_eq!(ErrorKind::Other, error.kind());
    match &recovery {
        BufferedOutputRecovery::Indeterminate(buffer) => assert_eq!(1, buffer.readable().len()),
        BufferedOutputRecovery::Pending(_) => {
            panic!("ordinary write errors may have side effects")
        }
    }
    drop(recovery);
    drop(input);
    assert_eq!(counts.0.load_seq_cst(), counts.1.load_seq_cst());
    DROP_COUNTS.with(|slot| *slot.borrow_mut() = None);
}
