# Qubit IO User Guide

[简体中文](user_guide.zh_CN.md) | [Project overview](../README.md) | [API documentation](https://docs.rs/qubit-io)

This guide is for Rust developers processing streams of bytes, characters, or business objects, and library authors implementing new streams. It covers the `qubit-io 0.21` series and requires Rust 1.100.1 or later, using the Rust 2024 edition. API links open the latest published documentation; select the matching version on docs.rs when using another release.

## Contents

1. [Understand generic input and output streams](#1-understand-generic-input-and-output-streams)
2. [Build an object-processing pipeline](#2-build-an-object-processing-pipeline)
3. [Handle reads, writes, and end of input](#3-handle-reads-writes-and-end-of-input)
4. [Connect standard-library byte streams](#4-connect-standard-library-byte-streams)
5. [Add buffering](#5-add-buffering)
6. [Limit and count transferred items](#6-limit-and-count-transferred-items)
7. [Compute checksums and content digests](#7-compute-checksums-and-content-digests)
8. [Mirror input and output](#8-mirror-input-and-output)
9. [Seek, copy, and compare](#9-seek-copy-and-compare)
10. [Use asynchronous generic streams](#10-use-asynchronous-generic-streams)
11. [Implement your own streams](#11-implement-your-own-streams)
12. [Troubleshooting and capability reference](#12-troubleshooting-and-capability-reference)

For a first integration, read chapters 1–3 and then select the wrappers you need. Start with chapter 4 if you already have standard byte streams. Async callers should continue with chapter 10; implementors should read chapter 11. API documentation provides exact signatures; this guide explains composition, observable results, and failure handling.

## 1. Understand generic input and output streams

A batch job reads sales records, produces category-revenue records, and passes them to another processing stage. If every stage only accepts bytes, business processing repeatedly becomes involved in serialization. Qubit IO gives these stages a common generic stream interface:

```text
Input<Item = Sale> → business processing → Output<Item = CategoryRevenue>
```

`Input` reads items into a caller-provided slice; `Output` accepts items from a slice. The associated type `Item` selects the element type: `u8`, `char`, `String`, and business structs can all be stream items. Counts returned by reads and writes measure items, so reading ten records is different from reading ten bytes.

The core traits impose no universal `Copy`, `Clone`, or `Default` bound. Concrete implementations and wrappers can add requirements: current buffering requires `Clone + Default`, while checksums and digests are byte-only. Generic object streams do not encode objects for disk or networks. An encoding layer must still convert between objects and bytes at those boundaries.

Buffering, limits, counting, and mirroring compose around these interfaces. A processing function depends on its input and output contracts; its caller selects the source, destination, and wrapper order. Standard `Read` and `Write` implementations participate as byte streams automatically. Async traits retain the item model and connect to different ecosystems through adapters.

This library transfers items. Paths, file identity, publication, commit, abort, and persistence belong at a higher layer; see [qubit-fs](https://docs.rs/qubit-fs). For typed values encoded in bytes, see [qubit-io-binary](https://docs.rs/qubit-io-binary); for text encoding, see [qubit-io-text](https://docs.rs/qubit-io-text). Applications needing only native byte I/O can use standard-library or runtime interfaces directly.

## 2. Build an object-processing pipeline

### Prepare a project

Create a Rust 2024 binary project and add this dependency to `Cargo.toml`:

```toml
[dependencies]
qubit-io = "0.21.0"
```

The default feature set is empty; no async runtime is needed. Save the complete program below as `src/main.rs` and run `cargo run`. Its in-memory source and sink are an introductory exercise. Passing assertions and exit code 0 indicate success; the program prints nothing.

### Read sales and produce category-revenue records

This job exposes only two of the three source records. Records contain `String` fields and do not need to be encoded into bytes first. `map_sales` maps each sale to one revenue record; it does not sum categories. Aggregation belongs to the receiver or a downstream stage.

`Records` and `Collected` are application-owned in-memory adapters, not library types. You can read `map_sales` and `main` first; chapter 11 explains the implementation contracts.

```rust
use qubit_io::{BufferedInput, BufferedOutput, CountingInput, CountingOutput,
               Input, LimitInput, Output};

#[derive(Clone, Debug, Default, PartialEq)]
struct Sale {
    category: String,
    amount_cents: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct CategoryRevenue {
    category: String,
    amount_cents: u64,
}

// Application-owned adapters; not types provided by qubit-io.
struct Records<T> {
    items: Vec<T>,
    position: usize,
}

impl<T: Clone> Input for Records<T> {
    type Item = T;

    unsafe fn read_unchecked(
        &mut self, output: &mut [T], index: usize, count: usize,
    ) -> qubit_io::TransferResult<usize> {
        let n = count.min(self.items.len() - self.position);
        output[index..index + n]
            .clone_from_slice(&self.items[self.position..self.position + n]);
        self.position += n;
        Ok(n)
    }
}

struct Collected<T>(Vec<T>);

impl<T: Clone> Output for Collected<T> {
    type Item = T;

    unsafe fn write_unchecked(
        &mut self, input: &[T], index: usize, count: usize,
    ) -> qubit_io::TransferResult<usize> {
        self.0.extend_from_slice(&input[index..index + count]);
        Ok(count)
    }

    fn flush(&mut self) -> qubit_io::TransferResult<()> { Ok(()) }
}

fn map_sales<I, O>(input: &mut I, output: &mut O) -> qubit_io::TransferResult<()>
where
    I: Input<Item = Sale> + ?Sized,
    O: Output<Item = CategoryRevenue> + ?Sized,
{
    let mut batch = std::array::from_fn::<_, 2, _>(|_| Sale::default());
    loop {
        let n = input.read(&mut batch)?;
        if n == 0 { return Ok(()); }
        for sale in &batch[..n] {
            let revenue = CategoryRevenue {
                category: sale.category.clone(),
                amount_cents: sale.amount_cents,
            };
            output.write_fully(&[revenue])?;
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = Records {
        items: vec![
            Sale { category: "books".into(), amount_cents: 300 },
            Sale { category: "books".into(), amount_cents: 500 },
            Sale { category: "games".into(), amount_cents: 900 },
        ],
        position: 0,
    };
    let mut input = CountingInput::new(BufferedInput::with_capacity(
        LimitInput::new(source, 2), 4,
    ));
    let mut output = CountingOutput::new(BufferedOutput::with_capacity(
        Collected(Vec::new()), 4,
    ));
    map_sales(&mut input, &mut output)?;
    output.flush()?;
    assert_eq!(input.items_read(), 2);
    assert_eq!(output.items_written(), 2);
    let (sink, recovery) = output.into_inner().into_parts();
    assert!(matches!(recovery, qubit_io::BufferedOutputRecovery::Pending(buffer) if buffer.is_empty()));
    assert_eq!(sink.0, vec![
        CategoryRevenue { category: "books".into(), amount_cents: 300 },
        CategoryRevenue { category: "books".into(), amount_cents: 500 },
    ]);
    Ok(())
}
```

Each layer has a specific responsibility:

| Layer | Responsibility in this example |
| --- | --- |
| `Records<Sale>` | Supplies sales records already constructed by the application |
| `LimitInput` | Exposes at most two records without consuming the third |
| `BufferedInput` | Buffers records with a capacity of four items |
| `CountingInput` | Counts records actually read by the processing function |
| `map_sales` | Maps sales to revenue records |
| `CountingOutput<BufferedOutput<_>>` | Counts accepted revenue records; explicitly flush before checking the sink |
| `Collected<CategoryRevenue>` | Retains the final results for this exercise |

You have now checked object input, a different output item type, wrapper composition, flushing, and result inspection. If `output.flush()?` fails, the success assertions do not run. In an application, retain the output and inspect pending data as described in chapter 5.

In a real project, the application prepares sources and sinks, constructs the pipeline, calls the processor, and decides on retry or compensation. `map_sales` can live in a business module; the two adapters can be replaced by object streams supplied by an execution engine. These memory adapters provide no persistent storage, transactions, or audit-delivery guarantees.

The repository also provides a shorter [typed-record example](../examples/typed_records.rs) using `Copy` records. Run `cargo run --example typed_records` from the repository root. It checks mapping, limits, buffering, counting, and two in-memory outputs. It does not exercise this chapter's `String` records or real storage integration.

## 3. Handle reads, writes, and end of input

`Input` and `Output` operate on slices, but a single operation need not transfer the entire batch.

| Operation | Successful result and stopping condition |
| --- | --- |
| `read` | One read; returns the actual count. Zero on a nonempty request means no data now or EOF; it does not establish permanent EOF |
| `read_fully` | Repeats until the slice is full or one read returns zero; retries direct I/O `Interrupted/Exact(0)` errors only when their source chains can be fully checked within a bounded scan and contain no structured `RecoveryRequired` |
| `read_exactly` | Must fill the slice; if a read returns zero before it is full, returns `UnexpectedEof` |
| `write` | One write; returns the accepted count and may be short |
| `write_fully` | Repeats until all items are accepted; retries direct I/O `Interrupted/Exact(0)` errors only when their source chains can be fully checked within a bounded scan and contain no structured `RecoveryRequired`; returns `WriteZero` on zero progress |
| `flush` | Requests the output implementation's flushing behavior; check its result |

A zero result from one read on a nonempty request means only that this call had no data or reached the end; it can be temporary and does not promise permanent EOF. A zero result for an empty request also cannot establish EOF. Aggregators stop when a read returns zero: `read_fully` returns the count already read, and `read_exactly` returns `UnexpectedEof` if the destination is still short. Process only `buffer[..n]` after reading; remaining slots are not valid input. Aggregates may have transferred a prefix before returning an error, and errors do not restore positions or roll back transfers.

### Read failure progress before retrying

Every failed Qubit transfer returns a `TransferError`. Inspect `progress()` before deciding what to do: `Exact(n)` confirms the first `n` items for this operation, while `AtLeast(n)` confirms that prefix but leaves later effects unknown. Counts use the stream item type, so they mean records or characters on those streams and bytes on a byte stream. Errors from `read_fully` and `write_fully` also include the prefix completed by earlier iterations of that aggregate call.

For a buffered write, the returned error is the original operation failure; later rejected operations return `RecoveryRequired`, inherit the latched cause's error kind, and preserve that cause structurally. A synthetic `Other/AtLeast(0)` cause is used only when an inner call unwinds without returning an error. A valid fully determinate `WriteZero/Exact(0)` retains the whole pending window. A partial `Exact(n)` consumes only its confirmed prefix. Recovery is `Pending` when the structured `Drain` and `Mirror` branches are determinate: an outer `Exact(2)` still consumes two confirmed items if a nested mirror branch says `AtLeast(0)`, but the remaining window becomes `Indeterminate` and both destinations must be reconciled before replay. `Io` and `Flush` are leaves classified by their own progress; arbitrary I/O payload source chains are opaque. Thus an outer `Io/Exact(0)` can leave the whole window `Pending` even when its I/O payload describes `AtLeast` progress. An impossible over-reported count is rejected without consuming that invalid count and makes recovery indeterminate. `BufferedOutput::into_parts` returns the inner stream and a `BufferedOutputRecovery`: `Pending` means the window is the exact unsent suffix, while `Indeterminate` requires reconciliation even if empty. An unwind during an inner write, flush, position query, or seek also makes recovery indeterminate; only when no error was returned does `RecoveryRequired` use a synthetic `Other/AtLeast(0)` cause. Otherwise it inherits the latched cause's error kind. Normal returned flush, position-query, and seek errors alone do not latch uncertain write recovery. Positioning failures use `SeekError`, which identifies the failed stage and retains known positions.

Errors entering from `std::io`, Tokio, or futures-io adapters have zero progress when those interfaces do not report a completed prefix. In the opposite direction, standard `Read`/`Write` adapters require an explicit exact-progress capability: a positive prefix is returned first, and its associated error is delivered by the next nonempty operation or a completion operation. See the adapter chapter before exposing a custom stream as a standard reader or writer.

### Simplify byte-stream API bounds

For APIs that only transfer bytes, use `I: ByteInput` in place of
`I: Input<Item = u8>`, and `O: ByteOutput` in place of
`O: Output<Item = u8>`. These are method-free subtraits with blanket
implementations for every matching stream, including `?Sized` streams.
Standard readers and writers therefore satisfy them automatically, as do
byte-oriented Qubit wrappers. Custom stream types still implement `Input` or
`Output`, with `Item = u8`.

This independent program uses the short bounds in parameters and opaque
return types. The input passes through the generic function as a trait object. A concrete
`Vec<u8>` remains available for the standard-library bridge, whose exact
progress capability comes from its standard `Write` implementation:

```rust
use std::io::{Cursor, Write};
use qubit_io::{ByteInput, ByteOutput, Input, Output, OutputRef};

fn input() -> impl ByteInput {
    Cursor::new(b"QBIT")
}

fn copy_magic<I: ByteInput + ?Sized, O: ByteOutput + ?Sized>(
    input: &mut I, output: &mut O,
) -> qubit_io::TransferResult<()> {
    let mut magic = [0; 4];
    input.read_exactly(&mut magic)?;
    output.write_fully(&magic)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut source = input();
    let mut bytes = Vec::new();
    {
        let input: &mut dyn ByteInput = &mut source;
        copy_magic(input, &mut bytes)?;

        let mut writer = OutputRef::new(&mut bytes).into_std_write();
        Write::write_all(&mut writer, b"!")?;
        Write::flush(&mut writer)?;
    }
    assert_eq!(bytes, b"QBIT!");
    Ok(())
}
```

The final assertion verifies both the Qubit transfer and the standard write.
`read_exactly` still returns `UnexpectedEof` for a truncated header;
`write_fully` still returns `WriteZero` if the sink stops making progress.
Changing the bound adds no buffering, allocation, or error handling.

`ByteInput` and `ByteOutput` are traits, not concrete type aliases. A return
type must use `impl ByteInput` / `impl ByteOutput`, a concrete stream type,
or a pointer such as `Box<dyn ByteInput>`. Replacing a concrete return type
with `impl ByteInput` hides its type-specific methods. `?Sized` on the
parameters permits borrowed trait objects. For owned trait objects, use
`BoxInput` / `BoxOutput` when an API requires an owned `Input` / `Output`
implementor. For asynchronous bytes, use `AsyncByteInput` / `AsyncByteOutput`.

### Name character and asynchronous stream bounds

All four base interfaces have item-specific subtraits:

| Base interface | `Item = u8` | `Item = char` |
| --- | --- | --- |
| `Input` | `ByteInput` | `CharInput` |
| `Output` | `ByteOutput` | `CharOutput` |
| `AsyncInput` | `AsyncByteInput` | `AsyncCharInput` |
| `AsyncOutput` | `AsyncByteOutput` | `AsyncCharOutput` |

They inherit the base operations and automatically apply to matching streams,
including unsized trait objects. Implement the base trait rather than adding
an explicit implementation of a specialized trait. Generic parameters and
opaque return types follow the byte example above, such as `I: CharInput` or
`-> impl AsyncCharOutput`. These names do not add `Send`, `Sync`, or `Unpin`
requirements.

The following API-definition fragments illustrate synchronous character
operations and asynchronous character/byte polling. The caller supplies the
concrete stream; asynchronous callers also supply its pinned borrow and task
context:

```rust
use std::pin::Pin;
use std::task::{Context, Poll};
use qubit_io::{AsyncByteOutput, AsyncCharInput, CharInput, CharOutput};

fn read_char<I: CharInput + ?Sized>(input: &mut I) -> qubit_io::TransferResult<char> {
    let mut chars = ['\0'];
    input.read_exactly(&mut chars)?;
    Ok(chars[0])
}

fn write_chars<O: CharOutput + ?Sized>(output: &mut O, chars: &[char]) -> qubit_io::TransferResult<()> {
    output.write_fully(chars)
}

fn poll_chars<I: AsyncCharInput + ?Sized>(
    input: Pin<&mut I>, cx: &mut Context<'_>, chars: &mut [char],
) -> Poll<qubit_io::TransferResult<usize>> {
    input.poll_read(cx, chars)
}

fn poll_bytes<O: AsyncByteOutput + ?Sized>(
    output: Pin<&mut O>, cx: &mut Context<'_>, bytes: &[u8],
) -> Poll<qubit_io::TransferResult<usize>> {
    output.poll_write(cx, bytes)
}
```

For a stream containing `['你', '🦀']`, a successful full read returns two
items, even though its UTF-8 encoding occupies seven bytes. A `char` is one
Unicode scalar value, not a grapheme cluster; combining sequences can contain
multiple items. These traits perform no text encoding, decoding, normalization,
or segmentation, and character streams cannot directly use `into_std_read()`
or `into_std_write()`. Use an encoding layer when crossing a byte boundary.

Async bounds preserve the base readiness rules: `Pending` transfers no items
and the implementation arranges a wakeup. Pin a `!Unpin` stream before polling;
for future-returning helpers on pinned streams, use `PinnedAsyncInputExt` /
`PinnedAsyncOutputExt`. Tokio and `futures-io` values still require their
existing adapters; implementing a runtime's async interface alone does not
implement `AsyncByteInput` or `AsyncByteOutput`.

## 4. Connect standard-library byte streams

In the other direction, `input.into_std_read()` and `output.into_std_write()` produce `StdRead` and `StdWrite`. They consume the original value. Wrap a borrow in `InputRef` or `OutputRef` first to retain ownership. This independent program demonstrates both directions, using qualified calls where method names overlap:

```rust
use std::io::{self, Cursor, Read, Write};
use qubit_io::{Input, InputRef, Output};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut source = Cursor::new(b"QBIT");
    let mut magic = [0; 4];
    Input::read_exactly(&mut source, &mut magic)?;
    assert_eq!(&magic, b"QBIT");

    let mut reader = InputRef::new(&mut source).into_std_read();
    let mut rest = Vec::new();
    Read::read_to_end(&mut reader, &mut rest)?;
    assert!(rest.is_empty());
    let (borrow, reader_error) = reader.into_inner();
    assert!(reader_error.is_none());
    let _borrow = borrow;

    let mut writer = Vec::<u8>::new().into_std_write();
    Write::write_all(&mut writer, b"QBIT")?;
    Write::flush(&mut writer)?;
    let (output, writer_error) = writer.into_inner();
    assert!(writer_error.is_none());
    assert_eq!(output, b"QBIT");
    Ok(())
}
```

`StdRead` and `StdWrite` provide `get_ref`, `get_mut`, and `into_inner`, and forward standard `Seek` when the inner stream implements byte-oriented `Seekable`. Conversion constructs a wrapper without allocating, transferring, flushing, or closing. Their standard vectored methods forward to the inner `read_vectored` or `write_vectored` override; actual scatter/gather behavior depends on that implementation and the platform. Exactly one descriptor uses stack storage in the bridge; multiple descriptors may allocate temporary descriptor storage. The inner implementation may allocate independently. Length overflow returns `InvalidInput` and descriptor allocation failure returns `OutOfMemory` before the inner I/O call; a count exceeding total capacity returns `InvalidData` after that call, without undoing its side effects. Ordinary state wrappers may instead use the trait's default first-non-empty-slice fallback.

For dynamic dispatch, use `InputRef` around a borrowed `dyn Input<Item = u8>` and `BoxInput` around an owned boxed input trait object. The output equivalents are `OutputRef` and `BoxOutput`. These adapters also support object streams, but conversion to standard `Read` or `Write` remains restricted to `u8`.

A concrete type implementing standard `Read` cannot also directly implement `Input<Item = Sale>` because its blanket implementation already exists. Introduce a newtype for the object semantics. Corresponding coherence boundaries apply to `Write`/`Output` and `Seek`/`Seekable`.

## 5. Add buffering

### Configure capacity in items

`BufferedInput` and `BufferedOutput` require `Item: Clone + Default`. This includes `String` and business records satisfying those bounds. `new` uses the library's default capacity; `with_capacity(inner, n)` selects an item-slot count. Zero capacity is normalized to one slot. Use `try_with_capacity` and `try_reserve_capacity` when allocation failure must be handled.

When a delegated seek or position query fails while `BufferedInput` retains prefetched items, it discards that window and marks its logical position unknown. Nonempty reads, refills, relative seeks, and position queries then return `InvalidData` without touching the wrapped input. Recover through a successful `seek_to(SeekFrom::Start(...))` or `seek_to(SeekFrom::End(...))`; failed recovery leaves the input blocked. This can discard unread items that were already prefetched. Callers that used to continue reading after such an error must now seek to a known absolute checkpoint first. `into_parts()` returns an empty buffer after invalidation, so callers taking ownership must decide how to reposition the wrapped input themselves.

Object buffering is not a zero-cost move: initialization and transfer may call `Default` and `Clone`. Four `String` slots do not imply a four-byte memory bound. Include owned allocations and deep-clone costs when budgeting memory; limiting object count does not limit individual object sizes.

`BufferedInput::ensure` and `BufferedOutput::ensure` consult `is_buffered()` before adding buffering and return `EnsuredBufferedInput` or `EnsuredBufferedOutput`. `ensure_boxed` serves boxed boundaries. Standard `BufReader` and `BufWriter` entering through blanket implementations cannot be detected this way. Do not automatically wrap existing standard buffers again on the strength of that check.

### Recover prefetched and pending data

Inputs can prefetch. Inspect `unread()` and `unread_len()` for items not yet delivered. `fill_more` and `fill_until` replenish the window; `ensure_available` reports an error if the requested count cannot be obtained. A nonempty refill that returns zero reports no items available on that call, which may be temporary and does not prove EOF. A request already satisfied by the unread window does not refill. `into_parts()` performs no I/O and returns the inner input plus its `Buffer`. Process that buffer's `readable()` window before continuing with the inner source.

A zero request and a request already satisfied by the unread window do not refill. A request above buffer capacity fails without changing the window. For synchronous `BufferedInput`, `fill_until(n)` returns `false` when a nonempty refill returns zero before `n` items are available and keeps the visible unread prefix. `ensure_available(n)` instead synthesizes `UnexpectedEof` and consumes the insufficient window. Since zero can be temporary, this error reports the call's shortfall, not permanent end of the source; its progress counts only items newly refilled during the call. A directly returned legal wrapped-input error preserves its reported kind and original I/O leaf, leaves the readable window available, and includes successful refills from earlier in this operation in its progress; items already in the window are not counted. For example, after refilling `ab`, a structured `RecoveryRequired` refusal carrying direct `Interrupted/Exact(0)` stops retrying: both `fill_until(3)` and `ensure_available(3)` return `Interrupted/Exact(2)`, retain readable `ab`, and preserve the original diagnostic through the cause chain. A direct legal `UnexpectedEof/Exact(0)` after that refill likewise reports `Exact(2)` and retains `ab`. Retry only direct I/O `Interrupted/Exact(0)` when a bounded scan completes over the full source chain without a structured recovery refusal. Stop for partial or uncertain progress, an incomplete scan, or a recovery refusal. An invalid progress report is normalized against the actual spare request for that read; only its confirmed amount is added. `AtLeast` progress latches the source position, so later reads from the source are rejected until a successful absolute seek. With a zero read instead of a direct error, `fill_until` keeps the insufficient window and returns `false`, while `ensure_available` consumes it and synthesizes `UnexpectedEof`.

`AsyncBufferedInput` has a distinct contract: `WouldBlock` and `Interrupted` from a poll are forbidden at its boundary and are normalized to `InvalidData`, retaining the original error as a cause. A nonempty zero read returns `false`; it can be temporary. `poll_fill_until` keeps the readable prefix when it returns `false` or `Pending`, and successful prefixes remain visible across `Pending`. An uncertain poll error latches the source position: later source reads are rejected with `InvalidData` until the caller takes the input and buffer through `into_parts()` and reconciles them. `poll_ensure_available` synthesizes `UnexpectedEof` and consumes the insufficient window only after a zero read; a directly returned error preserves it. Async zero requests and already satisfied windows perform no refill, and capacity errors do not change the window. Use the synchronous `fill_until` when truncated data must be retained; after synchronous `ensure_available` fails from a zero read, do not expect that window to remain available.

```rust
use std::io;
use std::io::Cursor;
use std::io::ErrorKind;

use qubit_io::BufferedInput;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut retained = BufferedInput::with_capacity(Cursor::new(b"ab"), 3);
    assert!(!retained.fill_until(3)?);
    assert_eq!(b"ab", retained.unread());

    let mut consumed = BufferedInput::with_capacity(Cursor::new(b"ab"), 3);
    let error = consumed.ensure_available(3).expect_err("input is truncated");
    assert_eq!(ErrorKind::UnexpectedEof, error.kind());
    assert!(consumed.unread().is_empty());
    Ok(())
}
```


`BufferedInput::into_parts()` and `AsyncBufferedInput::into_parts()` return the unread window and underlying input without performing recovery; neither tuple carries a latched diagnostic. Concatenate the window followed by reads from the input only when the source position is known and the returned window is valid. The usual case in the example above satisfies those preconditions: no position operation failed, and the readable window contains the next items in sequence. If an operation leaves position or continuity uncertain, preserve its original error and a reliable checkpoint, establish continuity, and recover to a confirmed boundary before resuming; otherwise do not infer recovery from the returned tuple.

A successful output `write_fully` can mean acceptance into a buffer. On normal completion, explicitly `flush` and check the result. `into_parts()` does not flush: it returns the inner output and a `BufferedOutputRecovery` state. For each failed drain write, validate the primary and mirrored counts against that complete request before consuming any prefix; if either route over-reports, normalize the failure to `InvalidData/AtLeast(n)`, where `n` is the amount confirmed before that failing step in this drain. Consume none of that step, preserve earlier confirmed drain progress, and retain the remaining window as `Indeterminate`. For example, a request for `abc` with primary `Exact(1)` and mirror `Exact(4)` does not consume `a`. If an earlier step confirmed `a`, then the next request for `bc` with primary `Exact(1)` and mirror `Exact(3)` is reported as `InvalidData/AtLeast(1)`: `b` is not consumed and `bc` remains retained. After a normally returned inner write error, a valid confirmed prefix is removed before the complete structured error is checked for determinacy. `Pending` contains the exact unsent suffix only when every structured cause is determinate: the check recurses through `Drain` and both `Mirror` branches, treats `RecoveryRequired` as indeterminate, and uses the variant progress as the leaf for `Io` and `Flush`. It does not inspect an arbitrary I/O payload's source chain. Direct `WriteZero/Exact(0)` leaves the whole window pending. A partial outer `Exact(2)` removes the first two items even when a nested mirror branch reports `AtLeast(0)`; that uncertainty then makes recovery `Indeterminate`, so do not replay the remaining window until both routes are reconciled. An exact count is therefore usable only after every route count is in range; once validated, consume the confirmed primary prefix before classifying the complete cause tree. In a nested buffered example with capacity 4, inner window `abc`, and outer window `de`, the terminal can write `a` before the inner drain reports `AtLeast(1)` because `b` may also have taken effect: the outer failure is `Drain/Exact(0)` with that nested uncertainty, and `into_parts()` yields outer `Indeterminate(de)` and inner `Indeterminate(bc)`. The outer exact zero says nothing about the inner layer’s effects; replaying `bc` could duplicate `b`, so reconcile both layers before replay. By contrast, if the inner drain confirms `a` and then returns `Ok(0)`, it reports determinate `WriteZero/Exact(1)`, leaving inner `Pending(bc)` and outer `Pending(de)`. The same rule applies to the mirror example above: consume the primary's confirmed prefix first, then classify the complete structured cause tree. An `AtLeast` write report, an uncertain structured `Drain`/`Mirror` cause, an impossible write count, or an unwind during an inner write, flush, position query, or seek makes buffered write recovery indeterminate; reconcile external effects before replay. A directly delegated single `write` may return `Ok(0)` unchanged. If it reports a successful count above the request, or returns an error whose progress exceeds the request, the wrapper returns `InvalidData/AtLeast(0)`, retains only the known lower bound, and latches recovery as `Indeterminate`. A valid uncertain direct-write error is returned through a shared view that preserves access to its original diagnostic. A normally returned final flush error is `Flush/Exact(n)`, where `n` is this layer's confirmed drain count before delegation; it follows the flush stage's own progress and does not by itself latch buffered write recovery. Normally returned flush, position-query, and seek errors alone do not make buffered write recovery indeterminate. A seek that first drains pending output applies the write progress and structured cause checks to that drain. Drain `Ok(0)` becomes `WriteZero/Exact(n)`, where `n` is the already confirmed count drained in this call. For an old window `ab` and new input `c`, if the sink writes `a` and then returns `Ok(0)`, the new request reports outer `Drain/Exact(0)`, the nested drain reports `WriteZero/Exact(1)`, and `b` remains pending. An over-report becomes `InvalidData/AtLeast(n)`: the invalid count is not consumed, the confirmed prefix remains consumed, and recovery is latched `Indeterminate`. An ordinary seek drain failure and a call rejected on entry for latched recovery both appear as `SeekError::Drain { cause, primary_position, branch_position }`, retaining the structured drain cause; rejection on entry has both position fields `None`. Errors after delegation preserve the inner `SeekError` shape, including `SeekError::Branch { cause, primary_position, branch_position }` from a `TeeOutput` branch. `Current(0)` and `stream_position()` directly query the inner position and checked-add this layer's pending count; overflow is a primary seek error. This program splits an unflushed output to show how the caller handles the normal `Pending` case:

```rust
use std::io::{self, Cursor};
use qubit_io::{BufferedInput, BufferedOutput, Input, Output};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = BufferedInput::with_capacity(Cursor::new(b"abcdef"), 4);
    assert!(input.fill_until(4)?);
    let mut first = [0; 1];
    input.read_exactly(&mut first)?;
    assert_eq!(&first, b"a");
    let (mut source, unread) = input.into_parts();
    let mut rest = unread.readable().to_vec();
    let mut tail = [0; 8];
    let n = source.read_fully(&mut tail)?;
    rest.extend_from_slice(&tail[..n]);
    assert_eq!(rest, b"bcdef");

    let mut output = BufferedOutput::with_capacity(Vec::<u8>::new(), 8);
    output.write_fully(b"abc")?;
    let (mut sink, recovery) = output.into_parts();
    assert!(sink.is_empty());
    let pending = match recovery {
        qubit_io::BufferedOutputRecovery::Pending(buffer) => buffer,
        qubit_io::BufferedOutputRecovery::Indeterminate(_) => unreachable!("no inner I/O panic occurred"),
    };
    sink.write_fully(pending.readable())?;
    Output::flush(&mut sink)?;
    assert_eq!(sink, b"abc");
    Ok(())
}
```

These output states and poisoning behavior describe synchronous `BufferedOutput`. Validate the primary and mirrored counts against the current request before removing any prefix from the pending window; if either route is out of range, consume none of that request. After both counts pass, remove the prefix confirmed by primary progress and check the complete structured cause; do not replay the entire batch. With nested buffered output, an outer drain can receive a `Drain` error from the inner wrapper; check accumulated progress and the structured cause tree to distinguish the count accepted by the outer layer from the inner failure point. Synchronous counters, digests, and checksums also accumulate prefixes confirmed by `Exact` or `AtLeast` before returning an error. `AtLeast` means later effects of that operation remain unknown; wrappers that cannot safely continue latch the failure and require ownership recovery first. If a type provides `into_parts` or `into_parts_with_recovery`, inspect the returned state and reconcile the underlying stream before replay. A large single `write` delegated to the inner output passes through its `Ok(0)` as valid zero progress; an over-reported count is rejected as `InvalidData/AtLeast(0)`. The bypassed input remains with the caller. A direct large `write_fully` that still requires progress turns inner `Ok(0)` into `WriteZero/Exact(written)`, where `written` is the confirmed prefix accumulated for the current request; its unwritten suffix remains with the caller. Draining an old window instead reports cumulative progress for that drain. If a new write first drains old window `ab`, writes `a`, and then receives `Ok(0)`, the new request reports outer `Drain/Exact(0)` with nested `WriteZero/Exact(1)`; `b` remains in `Pending` and the new input remains with the caller. `ensure_spare_capacity` retries only direct I/O `Interrupted/Exact(0)` when a bounded scan completes over the full cause chain and finds no structured `RecoveryRequired`; other drain errors, including `Interrupted/Exact(1)`, return with cumulative drain progress. The unsent suffix is `Pending` only when the complete structured cause is determinate; an `AtLeast` report or uncertain `Drain`/`Mirror` cause makes recovery `Indeterminate` and requires reconciling external effects before replay. If the inner output directly returns a write error, first validate both primary and mirrored progress against the current request. Only when both are in range, consume the prefix confirmed by primary `Exact` or `AtLeast` progress, then recursively check the complete structured cause. A valid `Exact` is determinate only when every `Drain` and `Mirror` progress and cause is determinate; `RecoveryRequired` is not determinate. `Io` and `Flush` are leaves judged by their own progress, so an arbitrary I/O payload's source chain is opaque to this check. For example, `Io/Exact(0)` can leave the window `Pending` even when its I/O payload reports `AtLeast` progress. `WriteZero/Exact(0)` retains the whole window. An outer partial `Exact(2)` removes two items even if a nested mirror branch reports `AtLeast(0)`, but that branch latches recovery as `Indeterminate`; reconcile the effects before replaying the remaining suffix. Any `AtLeast` in a structured write or drain cause means later effects are unknown and must be reconciled. If the inner output returns `Ok(0)` while draining, the wrapper generates `WriteZero` with `Exact(n)` for the prefix already drained in this call and preserves the remaining suffix in `Pending`. The zero-progress rule applies to a single write transfer; the flush stage follows its own progress contract. A normally returned final flush error is `Flush/Exact(n)`, where `n` is the number of items drained by this layer before the inner flush call. A later recovery refusal is `RecoveryRequired/Exact(0)` and inherits the latched cause's error kind. Normally returned position-query and seek errors do not make recovery indeterminate. An ordinary seek drains first; `Current(0)` queries the logical position without draining. Drain failures during seek are marked with the drain stage in `SeekError`. An over-reported count, or an unwind during a write, flush, position query, or seek, makes recovery indeterminate.

Synchronous buffered output separates old-window drain progress from the current request. If draining old window `ab` writes `a` and then the sink returns `Ok(0)`, a new single or bulk write reports outer `Drain/Exact(0)` for the current request and nested `WriteZero/Exact(1)` for the drain; `b` remains `Pending`. A drain over-report instead reports `InvalidData/AtLeast(drained)`, consumes only the confirmed prefix, and makes recovery `Indeterminate`. For a direct large single write, `Ok(0)` remains valid, a valid determinate error is returned normally, and a valid but uncertain error is returned through a shared diagnostic view and latches recovery. For a capacity-2 `write_fully(b"abc")`, if the direct write accepts `a` and then returns `Ok(0)`, the wrapper returns `WriteZero/Exact(1)`, leaves the recovery window empty, and leaves `bc` with the caller. The `Output` trait entries forward these same rules. `flush` drains first and then calls the wrapped `Output::flush`, even with an empty window; a drain failure skips that call. A normally returned final-flush error is `Flush/Exact(delivered)` and retains the original I/O error leaf without latching indeterminate recovery. An unwind during the inner write or final flush has no returned error to classify and does latch indeterminate recovery.

`AsyncBufferedOutput::into_parts()` returns `(inner, BufferedOutputRecovery<item>)`. `Pending(buffer)` means the remaining window is exactly the unsent suffix; an empty `Pending` window needs no replay and permits continuing with later writes. `Indeterminate(buffer)` means an inner report left delivery uncertain, so reconcile external effects before replay even when the buffer is empty. A caught panic is a separate limitation: async buffering does not record panic poisoning, so after catching an inner I/O panic, reconcile external effects regardless of the returned window. On a normally returned drain error, confirmed prefixes are removed from the window and the remaining suffix is retained. Nested buffered outputs report progress across the outer drain and preserve the inner drain cause. If a large write bypasses the buffer, its source slice remains owned by the caller; use returned progress to select any suffix, and do not expect it in `into_parts()`. `Exact(n)` confirms a prefix only for the same request, stage, and wrapper layer; it does not by itself prove that a remaining suffix is replayable if a nested cause or earlier operation is uncertain. `AtLeast(n)` gives only a confirmed lower bound and leaves later effects unknown, so inspect the error and reconcile before replay. Progress belongs to a request, stage, and wrapper layer: do not add overlapping counts from nested drains. A visible `pending()` window is not a recovery classification; use `into_parts()` and the complete cause tree to decide whether it is `Pending` or `Indeterminate`. A new drain's `Exact(0)` says that this request confirmed no items; it does not clear uncertainty retained from an earlier operation. An older uncertain operation can leave `AtLeast(1)` while a later drain reports `Exact(0)`; a named outer flush can summarize the error as `AtLeast(0)` while its structured drain cause retains that older progress. Retry a suffix only when the structured causes establish it exactly and no earlier uncertainty remains. For example, if draining `abc` writes `a` and then returns a determinate `WriteZero`, the window is `bc`; after recovery, retry `bc` only, finish draining it successfully, and only then invoke close once. If a bare close follows a drain that writes `a` and then returns an uncertain error, the close request is `Exact(0)`, the nested drain cause is `AtLeast(1)`, and `pending()` still shows `bc`; nevertheless, `into_parts()` classifies that window as `Indeterminate(bc)`, and the terminal close was never called. Async wrapper counters and trackers follow the same rule: they account for the confirmed prefix, but latch unknown-effect failures when continuing would risk double counting. Counting wrappers expose `into_inner()`, which returns only the wrapped stream; it does not return the counter or a latched cause. Checksum and digest wrappers' ordinary `into_parts()` returns `(inner, hasher)` without a latched cause; use `into_parts_with_recovery()` to also receive the optional latched cause. Digest `finalize()` consumes the digest wrapper and returns `(inner, digest)` without performing I/O or returning a latched cause; checksum wrappers have no `finalize()` method. Synchronous counters, checksums, and digests add an error’s confirmed `Exact(n)` or `AtLeast(n)` prefix to their statistics before returning the error. Cancellation preserves async wrapper progress and pending windows, but does not itself resolve an unknown external effect. These recovery rules assume inner I/O calls obey their normal return contracts.

When a new synchronous buffered write first drains older buffered items and
that drain fails, the new request reports `Drain/Exact(0)`; the nested drain
cause retains how many older items were drained.

Synchronous `BufferedOutput` drop only attempts to drain its own buffer and ignores errors; it does not replace explicit `flush`. Async buffering performs no I/O on drop. Direct reads through `inner_mut()` may skip unread prefetched items; direct writes may overtake pending output. Transfer normally through the wrapper.

`Buffer<T>` is the backing storage used by these wrappers, exposing consumed, readable, and spare windows. Prefer buffered streams for ordinary use. Specialized drivers and encoders can manage the windows directly, but must satisfy the range contracts of its `unsafe` state-changing methods.

`AsyncBufferedOutput::spare_raw_parts_mut()` returns `(storage, index, count)`, where the writable range is `storage[index..index + count]`. `count` is the number of spare items, not the end index. Initialize exactly that range before calling `advance(count)`.

## 6. Limit and count transferred items

`LimitInput` and `LimitOutput` accept `u64` item quotas. Inspect `remaining()`; successful transfers reduce it. An exhausted input returns zero even if its source contains more items. An exhausted output also returns zero, so an oversized `write_fully` eventually returns `WriteZero` with its accepted prefix retained.

`CountingInput` and `CountingOutput` saturating-count confirmed transfers without wrapping on `u64` overflow. If an inner operation fails with `Exact(n)` or `AtLeast(n)`, the counter includes that confirmed prefix before returning the error; an `AtLeast` error also means the suffix effect is unknown, so do not replay it blindly. Impossible over-reported counts are treated as unknown-effect failures and latch stateful wrappers; later transfers require recovery through the wrapper’s ownership-recovery method. Use `items_read()` and `items_written()` for objects; byte streams also provide `bytes_read()` and `bytes_written()`. A count cannot reveal inner effects that were never reported.

This independent program compares observation points and checks exhausted quotas:

```rust
use std::io::{self, Cursor, ErrorKind};
use qubit_io::{BufferedInput, CountingInput, Input, LimitInput,
               LimitOutput, Output};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut consumed = CountingInput::new(
        BufferedInput::with_capacity(Cursor::new(b"abcdef"), 4));
    consumed.read_exactly(&mut [0; 1])?;
    assert_eq!(consumed.items_read(), 1);

    let mut fetched = BufferedInput::with_capacity(
        CountingInput::new(Cursor::new(b"abcdef")), 4);
    assert!(fetched.fill_until(4)?);
    fetched.read_exactly(&mut [0; 1])?;
    assert_eq!(fetched.inner().items_read(), 4);

    let mut limited = LimitInput::new(Cursor::new(b"abc"), 2);
    assert_eq!(limited.read_fully(&mut [0; 4])?, 2);
    assert_eq!(limited.remaining(), 0);
    assert_eq!(limited.read(&mut [0; 1])?, 0);
    assert_eq!(limited.into_inner().position(), 2);

    let mut output = LimitOutput::new(Vec::<u8>::new(), 2);
    assert_eq!(output.write_fully(b"abc").unwrap_err().kind(),
               ErrorKind::WriteZero);
    assert_eq!(output.into_inner(), b"ab");
    Ok(())
}
```

```text
processor → CountingInput → BufferedInput → source
            counts consumption
processor → BufferedInput → CountingInput → source
                            counts fetching, including prefetch
```

Chapter 2 puts the input limit inside the buffer, preventing prefetch beyond two records. A limit outside the buffer still restricts delivery to the processor, but the buffer can fetch more records. For output, an outer limit restricts acceptance; an inner limit may only expose quota exhaustion when buffered items are drained.

`remaining() == 0` does not prove that the underlying input ended exactly at the quota. To validate the size of the entire remaining input, use the end-limited methods in chapter 9. Transfers through `inner_mut()` bypass limits and counters.

## 7. Compute checksums and content digests

### Hasher-based checksums

`ChecksumInput` and `ChecksumOutput` accept a caller-supplied `std::hash::Hasher` and operate only on `u8`. They feed successfully transferred prefixes to the hasher; `checksum()` returns the current `u64`. Each successful non-empty transfer prefix is passed to `Hasher::write` in that operation; the resulting checksum can therefore depend on transfer chunking and the hasher implementation. Empty operations and zero progress do not update the hasher. Use the `Digest` wrappers when the requirement is a content digest whose result is independent of transfer chunk boundaries. This example uses `DefaultHasher` to demonstrate the interface, not as a stable cross-version file format or cryptographic digest:

```rust
use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::io::{self, Cursor};
use qubit_io::{ChecksumInput, Input};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = ChecksumInput::new(Cursor::new(b"abc"), DefaultHasher::new());
    let mut bytes = [0; 3];
    input.read_exactly(&mut bytes)?;
    let mut expected = DefaultHasher::new();
    expected.write(&bytes);
    assert_eq!(input.checksum(), expected.finish());
    Ok(())
}
```

### Content digests

For fixed-output digests such as SHA-256, enable `digest` and add a compatible algorithm:

```toml
[dependencies]
qubit-io = { version = "0.21.0", features = ["digest"] }
sha2 = "0.11"
```

`DigestInput` and `DigestOutput` accept a `digest::Digest` implementation. The current interface uses `digest 0.11`; algorithms built against 0.10 cannot be mixed in directly. This independent program fingerprints the entire remaining input and checks the output digest:

```rust
# #[cfg(feature = "digest")]
# mod doc_example {
# #![cfg(feature = "digest")]
use std::io::{self, Cursor};
use qubit_io::{DigestInput, DigestOutput, Output};
use sha2::{Digest, Sha256};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = Cursor::new(b"hello world");
    let fingerprint = DigestInput::<_, Sha256>::digest_all(&mut input)?;
    assert_eq!(fingerprint, Sha256::digest(b"hello world"));

    let mut output = DigestOutput::new(Vec::<u8>::new(), Sha256::new());
    output.write_fully(b"hello ")?;
    assert_eq!(output.digest(), Sha256::digest(b"hello "));
    output.write_fully(b"world")?;
    output.flush()?;
    let (bytes, written_digest) = output.finalize();
    assert_eq!(bytes, b"hello world");
    assert_eq!(written_digest, fingerprint);
    Ok(())
}
# pub fn run_example() {
#     main().unwrap();
# }
# }
# #[cfg(feature = "digest")]
# fn main() {
#     doc_example::run_example();
# }
# #[cfg(not(feature = "digest"))]
# fn main() {}
```

Choose a method according to the data you want to cover:

| Method | Behavior |
| --- | --- |
| `DigestInput::<_, D>::digest_all(&mut input)` | Creates fresh algorithm state and reads from the current position until a nonempty read first returns `Ok(0)`; the caller retains input ownership |
| `new(inner, hasher)` | Preserves supplied initial state and accumulates during ordinary transfers |
| `digest()` | Clones and finalizes a snapshot, allowing transfers to continue; requires `D: Clone` |
| `finalize()` | Consumes the wrapper and returns `(inner, digest)` |
| `into_parts()` | Returns `(inner, hasher)` for continued computation |

`digest_all` uses a fixed 16 KiB read buffer rather than retaining the entire input, and does not require another wrapper based on `is_buffered()`. It starts at the current position and ends when a nonempty read first returns `Ok(0)`; for an input that can be temporarily empty, the caller must ensure the needed range is readable before calling. Start at the beginning to fingerprint the full original input. It retries only a direct I/O `Interrupted/Exact(0)` error whose source chain can be fully checked within a bounded scan and contains no structured `RecoveryRequired`. If the scan cannot finish or contains a recovery refusal, the original error is returned. Eligible retries preserve the hasher state and successfully read prefix. Other errors return no partial digest and do not rewind consumed input; a fresh call starts a new digest from the input's current position.

Checksum and digest wrappers track confirmed byte prefixes. For synchronous operations, a failed write reporting `Exact(2)` adds those two confirmed bytes before returning; `AtLeast(2)` adds the confirmed lower bound but leaves the suffix effect unknown. One compliant async poll error reports `Exact(0)` and adds no bytes; `Pending` also adds no bytes. If a poll override reports positive progress with an error, the library normalizes it to `InvalidData` with `AtLeast(0)`, because that poll’s effects are uncertain. A multi-poll operation can still report the prefix confirmed by earlier successful polls, with `AtLeast` marking the failing poll’s unknown suffix. `inner_mut()` bypasses tracking; `hasher_mut()` directly changes algorithm state. If tracking becomes uncertain, inspect `into_parts_with_recovery()` and reconcile the stream and hasher before continuing.

`finalize()` and `into_parts()` do not read to EOF, flush, or close. `DigestOutput::finalize()` returns `(inner, digest)`; use `into_parts()` when computation must continue, or `into_parts_with_recovery()` to retain an unresolved cause. For both digest and checksum output wrappers, ordinary `into_parts()` omits the cause. An output digest can already cover bytes accepted into an inner buffer but not yet delivered. Check explicit flush or close results before treating delivery as successful; flush failure does not undo the digest.

Wrapper order follows chapter 6: `DigestInput<BufferedInput<_>, _>` tracks consumption, while an outer buffer can cause prefetched bytes to enter the digest early. Synchronous seek is forwarded without resetting checksums or digests. Repeated reads and overwriting writes accumulate in transfer order, so the result is not automatically a fingerprint of final file contents.

## 8. Mirror input and output

To give chapter 2 two revenue sinks, replace `Collected(Vec::new())` with `TeeOutput::new(Collected(Vec::new()), Collected(Vec::new()))`, and import `TeeOutput`. Keep buffering and counting in their existing positions. At result inspection, split the sink using `into_parts()` and check both `Collected` values and the returned error. The application supplies the actual business sinks.

`TeeInput` reads the source first, then writes the successful prefix to its branch. `TeeOutput` writes its primary first, then fully mirrors the accepted prefix. Both support non-byte items, but execute in order without atomicity.

This independent byte example demonstrates a healthy mirror and a branch with an insufficient quota. A mirror failure is returned by the operation that encounters it, with separate primary and branch progress. The wrapper then rejects later operations until the streams are reconciled; `into_parts()` returns the unresolved failure for inspection.

```rust
use std::io::{self, ErrorKind};
use qubit_io::{LimitOutput, Output, TeeOutput};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut success = TeeOutput::new(Vec::<u8>::new(), Vec::<u8>::new());
    success.write_fully(b"abc")?;
    success.flush()?;
    let (primary, branch, error) = success.into_parts();
    assert!(error.is_none());
    assert_eq!(primary, branch);

    let mut failed = TeeOutput::new(Vec::<u8>::new(),
                                   LimitOutput::new(Vec::<u8>::new(), 2));
    let error = failed.write_fully(b"abc").expect_err("branch quota is too small");
    assert_eq!(qubit_io::TransferProgress::Exact(3), error.progress());
    assert_eq!(Some(qubit_io::TransferProgress::Exact(2)), error.mirrored_progress());
    assert_eq!(ErrorKind::WriteZero, error.kind());
    let rejected = failed.flush().expect_err("mirror must be reconciled first");
    assert_eq!(qubit_io::TransferProgress::Exact(0), rejected.progress());
    let (primary, branch, stored_error) = failed.into_parts();
    assert_eq!(primary, b"abc");
    assert_eq!(branch.into_inner(), b"ab");
    assert_eq!(stored_error.unwrap().kind(), ErrorKind::WriteZero);
    // The primary has already accepted abc. Do not replay its prefix blindly.
    Ok(())
}
```

On mirror failure, the current operation returns a `TransferError::Mirror` with separate primary and branch progress. The source and caller's destination slice for `TeeInput` may have advanced or changed, and a `TeeOutput` primary may contain more items than its branch. Stop ordinary processing, inspect both paths, and apply application-specific idempotency or compensation. Do not blindly replay the primary prefix. An outer counter may not reflect these branch side effects either.

`TeeOutput::flush` first reports a zero-progress recovery rejection when a prior mirror failure is latched; while healthy, it flushes the primary and then the branch. Check its result when finishing output. `into_parts()` does not flush and returns `(primary, branch, error)`; inspect all three values. A `TeeInput` branch is an output that the caller must flush separately, for example through `branch_mut()`. Direct transfers through `inner_mut()` or `branch_mut()` can make the paths diverge.

Choose seek semantics explicitly: ordinary `TeeInput` seeks only its source. `TeeInput::with_sync_branch_seek` returns `SyncSeekTeeInput`, which seeks the source and then aligns the branch. `TeeOutput` likewise seeks its primary before aligning the branch. A second-path seek failure does not roll back the first. These types currently have no async tee equivalents.

If primary seeking fails, the tee returns immediately with branch position `None` and does not call the branch seek. If primary seeking succeeds but branch seeking fails, the structured error contains both position results; the primary position is not rolled back. Stop ordinary transfers after such an error; once the underlying seek failure is resolved, explicitly seek both streams through the same tee to a chosen absolute position and check success before resuming. Repositioning aligns future transfers; it does not repair bytes already mirrored at an incorrect offset or roll back effects.

## 9. Seek, copy, and compare

### Seek and restore positions

`Seekable` measures positions using its associated `Unit`. `SeekableInput` and `SeekableOutput` combine stream and matching-unit seek capabilities without implementing storage. Standard `Seek` integrations use `u8`; object streams may use records. Do not assume every `SeekFrom` offset measures bytes.

For byte-only APIs, use `SeekableByteInput` or `SeekableByteOutput`; both fix
`Item` and `Unit` to `u8`. For character APIs, `SeekableCharInput` and
`SeekableCharOutput` fix both to `char`. Matching streams implement these traits
automatically, including unsized streams. They work as generic bounds, opaque
return types, or trait objects such as `Box<dyn SeekableByteInput>`, without
repeating associated types. Character positions count Unicode scalar values,
not encoded bytes or grapheme clusters; the traits do not encode or decode
text or promise constant-time seeking.

`PositionGuard` captures the position on creation. If `restore()` receives an ordinary `Err` from the underlying seek, it returns that error; drop ignores ordinary errors because it cannot return one, and does not log them. A panic from the underlying seek propagates from both explicit `restore()` and drop. If drop panics while the thread is already unwinding another panic, Rust aborts the process. When using a seek implementation that may panic, call `dismiss()` before seeking if automatic restoration should not run. Buffered input seeking accounts for unread items in its logical position. General buffered output seeks drain pending items first; a `Current(0)` query does not flush.

This independent program reads the beginning temporarily and restores the position, then checks an oversized generic copy:

```rust
use std::io::{self, Cursor, ErrorKind, SeekFrom};
use qubit_io::{Input, PositionGuard, Seekable, Streams};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut source = Cursor::new(b"abcdef");
    source.seek_to(SeekFrom::Start(2))?;
    {
        let mut guard = PositionGuard::new(&mut source)?;
        guard.inner_mut().seek_to(SeekFrom::Start(0))?;
        let mut magic = [0; 2];
        guard.inner_mut().read_exactly(&mut magic)?;
        assert_eq!(&magic, b"ab");
        guard.restore()?;
    }
    assert_eq!(source.position(), 2);

    let mut input = Cursor::new(b"abc");
    let mut output = Vec::new();
    let error = Streams::copy_input_to_output_end_limited(
        &mut input, &mut output, 2).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert!(output.is_empty());
    assert_eq!(input.position(), 3);
    Ok(())
}
```

### Choose a copy policy

Call `Streams` methods as associated functions; it is a utility namespace. These methods do not automatically close or flush the output. The application still checks `flush` after successful copying.

| Task | Generic item streams | Standard byte streams |
| --- | --- | --- |
| Copy to EOF | `copy_input_to_output` | `copy` |
| Copy at most N items or bytes | `copy_input_to_output_at_most` | `copy_at_most` |
| Require the entire remaining input to fit within N | `copy_input_to_output_end_limited` | `copy_to_end_limited` |

The ordinary generic copy methods forward each successful read prefix before reading again. On a later source-read error, the top-level progress identifies only the exact prefix already delivered to the destination; the source error, including any progress within the failing read, remains available through the error cause. The current failed read is not forwarded. A destination-write error instead accumulates earlier chunks with progress from that write. Neither path rolls back consumed input or prior output, and copying does not flush or return a recovery buffer. The end-limited generic method keeps its collect-before-write policy.

Generic copying requires `Clone + Default`. Both end-limited variants can consume one excess item to detect oversized input, but their output behavior differs. The generic version collects first: oversized input and failures during collection leave the output untouched, at the cost of temporary memory growing to the item limit. After EOF is confirmed, output can still fail partially. The standard byte variant streams into the writer, so oversized input can leave N bytes in the output. Chapter 6's `LimitInput` only truncates the visible range; it does not validate the entire input this way. When validating or copying through a fallible stream, treat reported progress as a confirmed prefix: `Exact(2)` means two items are known to have transferred, while `AtLeast(2)` confirms only a lower bound and leaves the later suffix unknown. A compliant single async poll error has `Exact(0)` progress. If an override reports positive progress with an error, the library normalizes that poll failure to `InvalidData`/`AtLeast(0)`; a multi-poll operation then includes only the prefix confirmed by earlier successful polls, as `AtLeast(n)` when the failed poll’s effects are uncertain. `Pending` adds no progress. Retain the error cause and reconcile an unknown suffix before retrying.

`Streams::content_eq` and `compare_content` compare the remaining contents of standard byte streams from their current positions; the latter returns lexicographic ordering. Comparison advances positions and may read past the first difference to a chunk boundary. Use position guards and check restoration when positions must be preserved.

### Standard I/O extensions

Import the required extension traits from `qubit_io::std_io::ext` when working directly with standard byte streams:

| Trait | Common operations |
| --- | --- |
| `ReadExt` | `read_exact_array`, `read_exact_vec_limited`, `read_to_end_limited`, `read_to_string_limited`, copying and discarding |
| `BufReadExt` | `read_until_limited`, `read_line_limited`, `discard_until_limited` |
| `ReadSeekExt` | `peek_exact_or_eof`, `read_exact_or_eof_at` |
| `WriteSeekExt` | `write_all_at_preserving_position` |
| `SeekExt` | `stream_size` |
| `WriteExt` | Low-level writes over ranges whose validity has already been proved |

The bounded `BufReadExt` methods retry interrupted reads without resetting accumulated progress; other I/O errors are returned.

This independent program checks source position and output after quota failure instead of assuming rollback:

```rust
use std::io::{self, Cursor, ErrorKind};
use qubit_io::std_io::ext::ReadExt;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut source = Cursor::new(b"abc");
    assert_eq!(source.read_to_end_limited(2).unwrap_err().kind(),
               ErrorKind::InvalidData);
    assert_eq!(source.position(), 3);

    let mut source = Cursor::new(b"abc");
    let mut destination = Vec::new();
    assert_eq!(source.copy_to_end_limited(&mut destination, 2)
                     .unwrap_err().kind(), ErrorKind::InvalidData);
    assert_eq!(destination, b"ab");
    assert_eq!(source.position(), 3);
    Ok(())
}
```

Bounded string methods require valid UTF-8. Line and delimiter limits count bytes, including a delimiter returned in the result. Consult each method's contract for collection rollback, consumed input, and position-restoration errors. For example, failure in `read_to_end_limited_into` restores the destination vector's original length but does not restore the reader's position. Decide whether truncation should succeed or oversized input should be rejected before processing untrusted data.

## 10. Use asynchronous generic streams

### The same item model with a separate async driver

`AsyncInput<Item = T>` and `AsyncOutput<Item = T>` retain the generic item model and express readiness through `Pin` and `Poll` without selecting an executor. They do not automatically move synchronous methods into a background worker: blocking and async drivers are separate implementations.

The library currently provides `AsyncBufferedInput`, `AsyncBufferedOutput`, and async limit, counting, checksum, and digest wrappers. Buffering still requires `Clone + Default`; checksums and digests remain byte-only. Do not assume synchronous seek and tee have async equivalents.

### Connect Tokio

Use these dependencies in an independent project's `Cargo.toml`. The application explicitly enables Tokio's runtime and macros; Qubit IO's `tokio` feature supplies I/O adaptation only.

```toml
[dependencies]
qubit-io = { version = "0.21.0", features = ["tokio"] }
tokio = { version = "1", features = ["rt", "macros", "io-util"] }
```

Save this complete program as `src/main.rs` and run `cargo run`. It transfers three bytes to buffered output, explicitly flushes and closes, checks the result, and then demonstrates reverse adaptation:

```rust
# #[cfg(feature = "tokio")]
# mod doc_example {
# #![cfg(feature = "tokio")]
use std::io;
use qubit_io::{AsyncBufferedOutput, AsyncClose, AsyncCountingInput, BufferedOutputRecovery,
               AsyncInput, AsyncLimitInput, AsyncOutput,
               TokioAsyncRead, TokioInput, TokioOutput};

async fn transfer<I, O>(input: &mut I, output: &mut O) -> qubit_io::TransferResult<()>
where
    I: AsyncInput<Item = u8> + Unpin,
    O: AsyncOutput<Item = u8> + Unpin,
{
    let mut batch = [0; 16];
    loop {
        let n = input.read_async(&mut batch).await?;
        if n == 0 { break; }
        output.write_fully_async(&batch[..n]).await?;
    }
    output.flush_async().await
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = TokioInput::new(&b"abc"[..]);
    let mut input = AsyncCountingInput::new(AsyncLimitInput::new(source, 3));
    let mut output = AsyncBufferedOutput::with_capacity(
        TokioOutput::new(Vec::<u8>::new()), 8);
    transfer(&mut input, &mut output).await?;
    assert_eq!(input.items_read(), 3);
    output.close_async().await?;
    let (sink, recovery) = output.into_parts();
    match recovery {
        BufferedOutputRecovery::Pending(buffer) => assert!(buffer.readable().is_empty()),
        BufferedOutputRecovery::Indeterminate(_) => panic!("successful close is determinate"),
    }
    assert_eq!(sink.into_inner(), b"abc");

    let mut reader = TokioAsyncRead::new(TokioInput::new(&b"xyz"[..]));
    let mut bytes = [0; 3];
    tokio::io::AsyncReadExt::read_exact(&mut reader, &mut bytes).await?;
    assert_eq!(&bytes, b"xyz");
    Ok(())
}
# pub fn run_example() {
#     main().unwrap();
# }
# }
# #[cfg(feature = "tokio")]
# fn main() {
#     doc_example::run_example();
# }
# #[cfg(not(feature = "tokio"))]
# fn main() {}
```

`transfer` depends only on Qubit traits and can be retained unchanged for another ecosystem. Closing a memory output here demonstrates capability invocation; real socket shutdown behavior belongs to its underlying adapter. `AsyncClose` is a separate optional capability, so `AsyncOutput` alone does not permit closing. A successful flush does not mean transport shutdown, remote business completion, or persistence.

### Connect futures-io

In another independent project, use:

```toml
[dependencies]
qubit-io = { version = "0.21.0", features = ["futures-io"] }
futures = "0.3"
```

This complete program demonstrates both directions using `futures` memory streams and its executor. Run `cargo run`; assertions pass without terminal output. Executor selection belongs to the application; the library does not require `futures::executor`.

```rust
# #[cfg(feature = "futures-io")]
# mod doc_example {
# #![cfg(feature = "futures-io")]
use std::io;
use qubit_io::{AsyncInput, AsyncOutput, FuturesAsyncRead,
               FuturesInput, FuturesOutput};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    futures::executor::block_on(async {
        let mut input = FuturesInput::new(futures::io::Cursor::new(b"abc"));
        let mut output = FuturesOutput::new(futures::io::Cursor::new(Vec::new()));
        let mut bytes = [0; 3];
        input.read_exactly_async(&mut bytes).await?;
        output.write_fully_async(&bytes).await?;
        output.flush_async().await?;
        assert_eq!(output.into_inner().into_inner(), b"abc");

        let mut reader = FuturesAsyncRead::new(
            FuturesInput::new(futures::io::Cursor::new(b"xyz")));
        futures::io::AsyncReadExt::read_exact(&mut reader, &mut bytes).await?;
        assert_eq!(&bytes, b"xyz");
        Ok(())
    })
}
# pub fn run_example() {
#     main().unwrap();
# }
# }
# #[cfg(feature = "futures-io")]
# fn main() {
#     doc_example::run_example();
# }
# #[cfg(not(feature = "futures-io"))]
# fn main() {}
```

Adapter directions are listed below. All ecosystem bridges are byte-only:

| Existing interface | Target interface | Tokio | futures-io |
| --- | --- | --- | --- |
| Ecosystem async reader | Qubit `AsyncInput` | `TokioInput` | `FuturesInput` |
| Ecosystem async writer | Qubit `AsyncOutput` | `TokioOutput` | `FuturesOutput` |
| Qubit `AsyncInput` | Ecosystem `AsyncRead` | `TokioAsyncRead` | `FuturesAsyncRead` |
| Qubit `AsyncOutput` | Ecosystem `AsyncWrite` | `TokioAsyncWrite` | `FuturesAsyncWrite` |

Reverse writer adapters additionally require inner `AsyncClose` to satisfy the ecosystem's shutdown/close operation. `AsyncOutput` alone is insufficient.

### Pinned values, cancellation, and progress

Convenience methods such as `read_async` and `write_fully_async` require `Unpin`. Use `PinnedAsyncInputExt` and `PinnedAsyncOutputExt` directly on a pinned borrow when you want to operate on a pinned `!Unpin` stream or trait object. When you need to own a pinned box and compose it with wrappers, use `BoxAsyncInput::from_pin` or `BoxAsyncOutput::from_pin`; these constructors preserve the inner position without allocating or unpinning it. This program reads a prefix, extracts the pinned input, then wraps it again and continues from the same position:

```rust
# #[cfg(feature = "tokio")]
# mod doc_example {
# #![cfg(feature = "tokio")]
use std::io;
use std::pin::Pin;
use qubit_io::{AsyncCountingInput, AsyncInput, BoxAsyncInput, TokioInput};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input: Pin<Box<dyn AsyncInput<Item = u8>>> =
        Box::pin(TokioInput::new(&b"abc"[..]));
    let mut input = AsyncCountingInput::new(BoxAsyncInput::from_pin(input));
    let mut prefix = [0; 1];
    input.read_exactly_async(&mut prefix).await?;
    assert_eq!(&prefix, b"a");
    assert_eq!(input.items_read(), 1);
    let inner = input.into_inner().into_inner();
    let mut input = AsyncCountingInput::new(BoxAsyncInput::from_pin(inner));
    let mut tail = [0; 2];
    input.read_exactly_async(&mut tail).await?;
    assert_eq!(&tail, b"bc");
    assert_eq!(input.items_read(), 2);
    Ok(())
}
# pub fn run_example() {
#     main().unwrap();
# }
# }
# #[cfg(feature = "tokio")]
# fn main() {
#     doc_example::run_example();
# }
# #[cfg(not(feature = "tokio"))]
# fn main() {}
```

The output counterpart is `BoxAsyncOutput::from_pin`. It preserves the inner output's capabilities: closing remains available when the inner type implements `AsyncClose`.

`AsyncBufferedInput` and `AsyncBufferedOutput` also expose pinned window methods for `!Unpin` inner streams. The input window can be inspected through a shared reference, consumed with `consume_pinned`, and retained while `try_reserve_capacity_pinned` grows storage. The output window is `(storage, index, count)`; its writable range is `storage[index..index + count]`. After initializing items in that range, call `advance_pinned`. Both reserve methods can return an allocation error and may panic if item initialization or cloning panics. The unsafe consume/advance calls require their counts to fit the current unread/spare item windows.

```rust
use qubit_io::{AsyncBufferedInput, AsyncBufferedOutput, AsyncInput, AsyncOutput};
use std::cell::Cell;
use std::io;
use std::marker::PhantomPinned;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

struct MemoryInput { bytes: &'static [u8], position: Cell<usize>, _pinned: PhantomPinned }
impl AsyncInput for MemoryInput {
    type Item = u8;
    unsafe fn poll_read_unchecked(self: Pin<&mut Self>, _cx: &mut Context<'_>, out: &mut [u8], index: usize, count: usize) -> Poll<qubit_io::TransferResult<usize>> {
        let this = self.as_ref().get_ref();
        let read = count.min(this.bytes.len() - this.position.get());
        out[index..index + read].copy_from_slice(&this.bytes[this.position.get()..this.position.get() + read]);
        this.position.set(this.position.get() + read);
        Poll::Ready(Ok(read))
    }
}
struct MemoryOutput { bytes: Vec<u8>, _pinned: PhantomPinned }
impl AsyncOutput for MemoryOutput {
    type Item = u8;
    unsafe fn poll_write_unchecked(self: Pin<&mut Self>, _cx: &mut Context<'_>, input: &[u8], index: usize, count: usize) -> Poll<qubit_io::TransferResult<usize>> {
        // SAFETY: Only the ordinary bytes field is mutated; the pinned marker is untouched.
        let this = unsafe { self.get_unchecked_mut() };
        this.bytes.extend_from_slice(&input[index..index + count]);
        Poll::Ready(Ok(count))
    }
    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<qubit_io::TransferResult<()>> { Poll::Ready(Ok(())) }
}
fn main() {
    let mut cx = Context::from_waker(Waker::noop());
let mut input = Box::pin(AsyncBufferedInput::with_capacity(MemoryInput { bytes: b"data", position: Cell::new(0), _pinned: PhantomPinned }, 2));
assert!(matches!(input.as_mut().poll_fill_until(&mut cx, 2), Poll::Ready(Ok(true))));
assert_eq!(b"da", input.as_ref().get_ref().unread());
// SAFETY: Two items are present in the unread window.
unsafe { input.as_mut().consume_pinned(2); }
input.as_mut().try_reserve_capacity_pinned(4).expect("reserve input");
assert!(matches!(input.as_mut().poll_fill_until(&mut cx, 2), Poll::Ready(Ok(true))));
assert_eq!(b"ta", input.as_ref().get_ref().unread());
let mut output = Box::pin(AsyncBufferedOutput::with_capacity(MemoryOutput { bytes: Vec::new(), _pinned: PhantomPinned }, 4));
{
    let (storage, index, count) = output.as_mut().spare_raw_parts_mut_pinned();
    storage[index..index + 2].copy_from_slice(b"ok");
    assert!(count >= 2);
}
// SAFETY: The two advanced items were initialized in the returned spare range.
unsafe { output.as_mut().advance_pinned(2); }
output.as_mut().try_reserve_capacity_pinned(8).expect("reserve output");
assert_eq!(b"ok", output.as_ref().get_ref().pending());
}
```

`InputRef`/`OutputRef` serve synchronous borrows. Owned boxed async boundaries can use `BoxAsyncInput` and `BoxAsyncOutput`. Keep pinned values pinned; do not move an inner `!Unpin` value merely to recover ownership.

A single compliant async read or write primitive poll returning an error has `Exact(0)` progress; `Pending` transfers no items for that request. If a safe poll override returns an error with positive or uncertain progress, library futures normalize that invalid report to `InvalidData` with `AtLeast(0)`, since the failed poll’s effects are uncertain. These rules concern one primitive request, not an aggregate drain or flush: confirmed drain progress is retained across `Pending`. A bare `poll_flush` error reports its final stage and may count items handed off by this layer while the delegate's progress remains in the structured cause. Overlapping same-unit handoff progress is not added twice; independent stages in the same units are added. For example, if a buffered flush writes `b` and then gets `WriteZero`, it reports `Exact(1)` while `cd` remains pending. An aggregate future can fail after earlier successful polls: its progress includes that confirmed prefix, and becomes `AtLeast(n)` when the failing poll is uncertain. `Exact(n)` confirms the complete prefix; `AtLeast(n)` confirms only a lower bound and leaves the remaining effect unknown. Retain a named future while polling and inspect `items_read()` or `items_written()` before cancellation; after an error, use `progress()` and reconcile any unknown suffix before retrying. Library futures and buffered refill/drain helpers normalize `WouldBlock` and `Interrupted` returned by safe poll overrides to `InvalidData`, retaining the original error in the cause chain; they do not retry or undo side effects. Custom overrides still must handle readiness and interruption correctly. If cancellation and recovery need exact progress, retain a named future and inspect `items_read()` or `items_written()` before dropping it. A count is not protocol state: the application must retain its own message or batch state and cannot assume restarting has no side effects.

Async digests also provide `AsyncDigestInput::<_, D>::digest_all(input.as_mut())`, taking `Pin<&mut I>` and returning `DigestAllFuture`. It retains state across polls and yields after at most 64 successful reads per poll. Cancellation discards the partial digest while retaining the advanced input position. Polling after completion panics. Async digest wrappers support inner `!Unpin` values; snapshots can be obtained through shared references, while consuming `finalize()` requires ownership of the wrapper.

Explicitly call `flush_async` on async output, and use `close_async` according to the application lifecycle when closing is supported. `AsyncBufferedOutput` drains its buffer before closing the inner output. `TransferError::close_details()` applies only to a typed diagnostic for failure of the actual close call; ordinary `Drain` and `Flush` errors, including a pre-close drain failure, return `None`. With bare `poll_close`, the close call's own valid error reports `Exact(0)` because that poll concerns closing, while an invalid positive close report is normalized to `InvalidData` with `AtLeast(0)`. If the preceding drain fails, the close poll itself still reports `Exact(0)`, and nested `Drain` causes retain each layer's own handoff progress. For example, if an outer buffered output hands three items to an inner buffer and the inner buffer hands one item to its sink before `Ok(0)`, the cause chain records `Drain/Exact(3)` then `Drain/Exact(1)`; these are layer coordinates, not quantities to add together. The named `CloseFuture` retains aggregate drain progress across `Pending` and reports it if pre-close draining fails or actual close fails. Dropping it cancels the operation and discards its operation count; output already delivered remains delivered. A newly created future starts a fresh count. If actual closing later fails, `close_details()` exposes the buffered items delivered before that close call and its underlying close cause. Retain the output and inspect its recovery window after failure; drop cannot replace async I/O.

## 11. Implement your own streams

### Start with synchronous adapters

Synchronous aggregators retry only a direct I/O `Interrupted` error that reports `Exact(0)` and whose source chain can be fully checked within a bounded scan without a structured `RecoveryRequired`, including buffered refill/drain paths and `digest_all`. An incomplete scan or recovery refusal may return `Interrupted`. Valid prefixes are handled according to each entry point's progress contract. Directly delegated single reads keep the wrapped input's behavior. If an interruption reports a confirmed partial prefix or uncertain effects (`AtLeast`), it is returned to the caller; inspect its progress and reconcile before retrying. Each retried primitive call must have made no confirmed transfer. If a primitive transferred a valid prefix, return that success first and report any later error on a subsequent call. An aggregate that later returns an error does not undo earlier successful calls. Do not map a domain error with applied or uncertain side effects to retryable `Interrupted` merely to trigger a retry. This synchronous rule is distinct from async traits, where `Interrupted` must be handled internally and must not cross the async boundary.

Chapter 2 contains complete `Records<T>` and `Collected<T>` implementations. Their `T: Clone` bounds reflect their copying strategy, not a universal core-trait requirement. Input implementors provide `type Item` and `read_unchecked`; output implementors provide `type Item`, `write_unchecked`, and `flush`.

The primitive methods are `unsafe` because callers must prove that `index..index + count` fits the slice and addition does not overflow. Implementors must still respect that range, return no more than `count`, and advance their own state correctly. Even an implementation using safe slice operations retains the trait's `unsafe fn` signature. Higher-level algorithms should prefer safe methods such as `read` and `write`.

Check empty requests, short final batches, EOF, short writes, zero progress, `Interrupted`, observable state after failure, and object-cloning semantics. Safe entry points reject impossible reported counts with `InvalidData`; this cannot repair an out-of-bounds memory access already performed inside an implementation.

### Integrate with business modules

Keep business functions expressed in terms of `I: Input<Item = Sale>` and `O: Output<Item = CategoryRevenue>` and assemble them in the application. Chapter 2's `?Sized` allows borrowed trait objects. Use `BoxInput` and `BoxOutput` when ownership crosses a layer boundary. Do not directly implement standard `Read` on an object stream merely to satisfy byte-oriented APIs; use an encoding layer and newtypes to express distinct element semantics.

### Establish readiness before implementing async streams

Async inputs implement `poll_read_unchecked`; outputs implement `poll_write_unchecked` and `poll_flush`. Implement real closing separately through `AsyncClose::poll_close`. In addition to range and count requirements:

- Empty read/write requests return `Ready(Ok(0))` immediately.
- Arrange notification through the current waker before returning `Pending`. Returning `Pending` without a wake-up mechanism leaves the operation stalled.
- A single read or write primitive poll returning `Pending` or an error transfers no items for that request. Report partial success with `Ready(Ok(n))`; drain and flush operations follow their own progress rules.
- Convert `WouldBlock` to readiness waiting and handle `Interrupted` internally. These kinds must not cross the async boundary. Safe entry points and relevant wrappers normalize violations to `InvalidData`, retaining the original error as a cause.
- Respect pinning and never move pinned inner values. Supporting `!Unpin` requires correct field projection.

An always-ready memory stream need not manufacture `Pending`. Network streams should use their ecosystem's readiness machinery, preferably through existing adapters. Wrapping blocking I/O in an `AsyncInput` implementation does not make it nonblocking.

## 12. Troubleshooting and capability reference

| Symptom | Check and action |
| --- | --- |
| Object stream cannot use buffering | Check `Clone + Default`; `String` satisfies both. Core traits have no universal bound |
| Ambiguous `read`, `write`, or `flush` | Standard and Qubit traits are both imported; qualify calls with `Input::read`, `Output::write`, or `std::io::Write::flush` |
| Conflicting custom implementation | The type may already have a standard I/O blanket implementation; distinguish byte and object semantics with a newtype |
| Exhausted quota mistaken for original EOF | Inspect `remaining()` and distinguish synthetic EOF from underlying EOF; use an end-limited method to validate the whole input |
| `WriteZero` | Check output quotas and zero progress; accepted prefixes are not rolled back, so do not resend blindly |
| `UnexpectedEof` from exact reading | Check truncation, expected length, and outer quotas; consumed prefixes are not restored |
| Count or digest exceeds business consumption | Check for an inner observation point below buffering or repeated reads; adjust order for the intended boundary |
| Error leaves mirrored outputs different | Tee may have advanced the primary; inspect both paths and use application idempotency or compensation |
| Successful writes but missing final output | Check explicit flush/close; buffered acceptance, transfer completion, and persistence are different stages |
| Async `InvalidData` caused by WouldBlock/Interrupted | The implementation violated the async contract; fix readiness or interruption handling rather than treating it as EOF |
| Async operation never resumes | Check current-waker registration before `Pending` and whether the application keeps driving its executor |
| Incompatible SHA algorithm type | Check that the algorithm uses a compatible `digest 0.11` interface |

| Capability | Items and requirements | Feature / scope |
| --- | --- | --- |
| `Input`, `Output` | Generic items; no universal cloning bound | Default |
| `AsyncInput`, `AsyncOutput` | Generic items; poll interface | Default; application selects executor |
| Sync and async buffering | `Clone + Default` | Default |
| Sync and async limits, counting | Generic items | Default |
| `TeeInput`, `TeeOutput`, `SyncSeekTeeInput` | Generic items; seeking depends on inner capabilities | Currently synchronous |
| Sync and async checksum | `u8` + `Hasher` | Default |
| Sync and async digest | `u8` + `digest::Digest` | `digest` |
| Standard bridges and extensions | Byte streams | Default |
| Bidirectional Tokio bridges | Async byte streams | `tokio` |
| Bidirectional futures-io bridges | Async byte streams | `futures-io` |
| Generic copy utilities | `Clone + Default` | Synchronous `Streams` |

Continue with the [API documentation](https://docs.rs/qubit-io) or return to the [project overview](../README.md). The Chinese counterpart is the [简体中文用户手册](user_guide.zh_CN.md).
