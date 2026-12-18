# Qubit IO 用户手册

[English](user_guide.md) | [项目介绍](../README.zh_CN.md) | [API 文档](https://docs.rs/qubit-io)

本手册面向需要处理字节、字符或业务对象流的 Rust 开发者，以及需要扩展流实现的库作者。内容适用于 `qubit-io 0.21` 系列，要求 Rust 1.100.1 或更新版本，使用 Rust 2024 edition。API 链接打开最新发布版本的文档；使用其他版本时，请在 docs.rs 选择对应版本。

## 目录

1. [认识泛型输入输出流](#1-认识泛型输入输出流)
2. [构建第一条对象处理管道](#2-构建第一条对象处理管道)
3. [掌握基本读写语义](#3-掌握基本读写语义)
4. [连接标准库字节流](#4-连接标准库字节流)
5. [为流添加缓冲](#5-为流添加缓冲)
6. [限制与统计传输量](#6-限制与统计传输量)
7. [校验和与内容摘要](#7-校验和与内容摘要)
8. [镜像输入与输出](#8-镜像输入与输出)
9. [定位、复制与比较](#9-定位复制与比较)
10. [使用异步泛型流](#10-使用异步泛型流)
11. [实现自己的输入输出流](#11-实现自己的输入输出流)
12. [排障与能力速查](#12-排障与能力速查)

初次接入请顺序阅读第 1—3 章，再按需要选择包装器；已有标准字节流可先读第 4 章。异步使用者继续阅读第 10 章，自定义实现者阅读第 11 章。API 文档提供精确签名，本手册解释如何组合、检查结果和处理失败。

## 1. 认识泛型输入输出流

一个批处理任务需要读取销售记录，生成分类收入记录，再交给下一个处理阶段。如果每个阶段的接口都只接收字节，业务处理就需要反复参与序列化。Qubit IO 为这些阶段提供统一的泛型流接口：

```text
Input<Item = Sale> → 业务处理 → Output<Item = CategoryRevenue>
```

`Input` 将元素读入调用方提供的切片，`Output` 从切片接收元素。关联类型 `Item` 决定元素类型；`u8`、`char`、`String` 和业务结构体都可以成为流的元素。一次读取或写入返回的数量以元素为单位，因此读取 10 条记录和读取 10 个字节是不同的操作。

核心 trait 本身没有统一的 `Copy`、`Clone` 或 `Default` 约束。具体实现和包装器可以增加要求：当前缓冲要求 `Clone + Default`，校验和与摘要只接受字节。泛型对象流不负责对象的磁盘或网络编码；跨这些边界时，仍需由编码层将对象与字节互相转换。

围绕这两个接口，可以逐层添加缓冲、限量、计数、镜像等行为。处理函数依赖输入输出接口，调用方决定数据来源、目标及包装顺序。标准库 `Read`、`Write` 自动接入字节流；异步接口提供同样的元素模型，并通过适配器接入不同生态。

本库的职责是传输元素。路径、文件身份、提交、撤销和持久化属于更高层；可参考 [qubit-fs](https://docs.rs/qubit-fs)。字节中的基本类型读写见 [qubit-io-binary](https://docs.rs/qubit-io-binary)，文本编码见 [qubit-io-text](https://docs.rs/qubit-io-text)。只需原生字节 I/O 的应用也可以直接使用标准库或运行时接口。

## 2. 构建第一条对象处理管道

### 准备项目

创建 Rust 2024 二进制项目，在 `Cargo.toml` 中添加：

```toml
[dependencies]
qubit-io = "0.21.0"
```

默认 feature 为空，不需要异步运行时。将下列完整程序保存为 `src/main.rs`，运行 `cargo run`。程序使用内存来源和接收端作为入门练习；断言全部通过且退出码为 0 即表示成功，不产生终端输出。

### 读取销售记录，生成分类收入记录

程序只允许前三条销售记录中的两条进入本次任务；记录包含 `String`，无需先编码成字节。`map_sales` 将每条销售记录映射成一条收入记录，不执行分类求和。后续聚合由接收端或下游阶段负责。

`Records` 和 `Collected` 是本例自行实现的内存适配器，不是库内置类型。阅读时可以先看 `map_sales` 与 `main`；第 11 章解释底层实现契约。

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

// 应用自行实现的适配器，并非 qubit-io 提供的类型。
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

这条管道的职责如下：

| 层 | 本例中的职责 |
| --- | --- |
| `Records<Sale>` | 提供已经构造好的销售记录 |
| `LimitInput` | 最多暴露两条记录，不消耗第三条 |
| `BufferedInput` | 以记录为单位缓冲，容量为四条 |
| `CountingInput` | 统计处理函数真正读到的记录 |
| `map_sales` | 将销售记录映射成收入记录 |
| `CountingOutput<BufferedOutput<_>>` | 统计已接纳的收入记录；显式刷新后再检查接收端 |
| `Collected<CategoryRevenue>` | 保存本练习的最终结果 |

现在你已经验证了对象流输入、不同类型的输出、包装器组合、刷新和结果检查。`output.flush()?` 失败时不会继续执行成功断言；实际应用应保留输出对象，按第 5 章检查待写数据。

在真实项目中，应用负责准备数据来源和接收端、创建管道、调用处理函数，并决定失败后的重试或补偿。`map_sales` 可以独立放进业务模块；这里的两个内存适配器可由执行引擎提供的对象流实现替代。它们不代表持久化存储，也不包含事务或审计交付保证。

仓库还提供较短的、使用 `Copy` 记录的[类型化记录示例](../examples/typed_records.rs)：在仓库根目录执行 `cargo run --example typed_records`。该示例验证映射、限量、缓冲、计数与双路内存输出，不覆盖本章含 `String` 的记录或真实存储集成。

## 3. 掌握基本读写语义

`Input`、`Output` 以切片为批次操作，并不意味着每次都会完成整批传输。

| 操作 | 成功结果与结束条件 |
| --- | --- |
| `read` | 单次读取，返回实际元素数；非空请求返回 0 表示本次暂无数据或已到 EOF，不能证明永久 EOF |
| `read_fully` | 重复读取直到填满或某次读取返回 0；只在直接 I/O 的 `Interrupted/Exact(0)` 原因链能在有界扫描中完整检查且不含结构化 `RecoveryRequired` 时重试 |
| `read_exactly` | 必须填满；未填满时某次读取返回 0，则返回 `UnexpectedEof` |
| `write` | 单次写入，返回实际接纳数量，可能短写 |
| `write_fully` | 重复写入直到全部接纳；只在直接 I/O 的 `Interrupted/Exact(0)` 原因链能在有界扫描中完整检查且不含结构化 `RecoveryRequired` 时重试；零进展返回 `WriteZero` |
| `flush` | 请求输出实现完成其刷新职责，须检查结果 |

非空请求的一次读取返回 0，只表示本次没有数据或流已到末尾；零进度也可能只是暂时的，不能证明永久 EOF。空请求返回 0 同样不能确定 EOF。聚合读取遇到 0 就停止：`read_fully` 返回已读取数量；若目标尚未填满，`read_exactly` 返回 `UnexpectedEof`。读取后只处理 `buffer[..n]`，不要把未填充的尾部当作有效元素。聚合方法返回错误时，前面的读取或写入可能已发生；错误不会自动恢复流位置，也不会提供事务回滚。

### 重试前先检查失败进度

Qubit 的传输失败会返回 `TransferError`。重试前先读取 `progress()`：`Exact(n)` 表示本次操作已确认前 `n` 个元素，`AtLeast(n)` 则表示至少确认了这个前缀，后续效果仍不确定。数量按流元素计数；字节流按字节，字符流按字符，对象流按对象。`read_fully` 和 `write_fully` 还会把本次调用此前成功轮次的前缀累计到错误中。

缓冲写入返回的错误属于原始操作失败；之后被拒绝的操作返回 `RecoveryRequired`，其结构化原因保留原错误类别。合法且完全确定的 `WriteZero/Exact(0)` 会保留整个窗口；部分 `Exact(n)` 只移除已确认的前缀。确定性检查沿结构化 `Drain` 原因和 `Mirror` 两路递归，`RecoveryRequired` 本身不确定；`Io` 与 `Flush` 按各自 variant 的 progress 判断，不检查任意 I/O payload 的 source 链。因此，外层 `Io/Exact(0)` 即使包含描述 `AtLeast` 的 I/O payload，恢复窗口仍可为 `Pending`。例如，即使外层为 `Exact(2)`、镜像分支为 `AtLeast(0)`，也会先消费两个已确认元素，但剩余窗口会成为 `Indeterminate`，须核对两路后才可重放。不可能的超报数量会被拒绝，不按无效数值消费，并使恢复状态不确定。`BufferedOutput::into_parts` 同时交还底层流和 `BufferedOutputRecovery`：`Pending` 表示窗口恰是未发送后缀；`Indeterminate` 即使缓冲区为空也必须核对。内层写入、flush、位置查询或 seek unwind 也会使恢复状态不确定；只有 unwind 未返回原始错误时，`RecoveryRequired` 才使用合成的 `Other/AtLeast(0)` 原因；其它情况继承锁存原因的 kind。正常返回的 flush、位置查询或 seek 错误本身不会锁存不确定写入状态。定位失败使用 `SeekError`，标明失败阶段并保留已知位置。

从 `std::io`、Tokio 或 futures-io 接入时，如果源接口不报告已完成数量，适配器会把错误标成零进度。反向转换到标准 `Read`/`Write` 时，必须显式声明实现能精确报告进度：已确认的正数先作为成功数量返回，关联错误留到下一次非空操作或完成操作再交付。将自定义流暴露为标准 reader/writer 前，请先阅读适配器章节。

### 简化字节流 API 的约束

只处理字节的 API 可以把 `I: Input<Item = u8>` 写成 `I: ByteInput`，
把 `O: Output<Item = u8>` 写成 `O: ByteOutput`。这两个子 trait 不增加方法，
通过 blanket impl 自动覆盖所有符合条件的流，包括 `?Sized` 类型。
因此，标准库读写类型和已有的 Qubit 字节包装器都可以直接使用；自定义流仍只需实现
`Input` 或 `Output`，并将 `Item` 定义为 `u8`。

下面的独立程序同时展示参数约束和返回值写法。输入以 trait 对象传入泛型函数；目标向量保留
具体类型，再由标准 `Write` 能力支持 `OutputRef` 桥接并追加一个字节：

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

最终断言检查了两次写入的结果：前四个字节由 Qubit 接口复制，末尾的 `!` 由标准库接口追加。
换用短约束不会改变错误语义：头部不完整时，`read_exactly` 仍返回 `UnexpectedEof`；
接收端无法继续写入时，`write_fully` 仍返回 `WriteZero`。这两个 trait 本身不增加
缓冲、分配或错误处理。

`ByteInput`、`ByteOutput` 是 trait，不能直接当作具体返回类型。
应使用 `impl ByteInput`／`impl ByteOutput`、具体流类型，或 `Box<dyn ByteInput>`
这样的指针类型。将具体返回类型改成 `impl ByteInput` 后，调用方就不能直接调用原类型的
专有方法。参数上的 `?Sized` 允许传入借用的 trait 对象；若 API 需要拥有一个实现
`Input`／`Output` 的值，可用 `BoxInput`／`BoxOutput` 包装拥有的 trait 对象。
异步字节流则可以使用 `AsyncByteInput`、`AsyncByteOutput`。

### 为字符流和异步流使用短约束

四种基础接口都有固定元素类型的子 trait：

| 基础接口 | `Item = u8` | `Item = char` |
| --- | --- | --- |
| `Input` | `ByteInput` | `CharInput` |
| `Output` | `ByteOutput` | `CharOutput` |
| `AsyncInput` | `AsyncByteInput` | `AsyncCharInput` |
| `AsyncOutput` | `AsyncByteOutput` | `AsyncCharOutput` |

这些 trait 继承基础接口的操作，并自动覆盖元素类型匹配的流，包括 unsized trait 对象。
自定义实现仍放在基础 trait 上，不要再显式实现对应的短约束 trait。
参数和返回值的用法与前面的字节示例相同，例如 `I: CharInput`、
`-> impl AsyncCharOutput`。它们不会额外要求 `Send`、`Sync` 或 `Unpin`。

下面是供调用方接入的 API 定义片段，分别展示同步字符操作、异步字符读取和异步字节写入。
具体流由调用方提供；异步调用还需要已固定的借用和任务上下文：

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

如果流包含 `['你', '🦀']`，一次完整读取返回两个元素；同样的文本编码为 UTF-8 后需要
七个字节。一个 `char` 表示一个 Unicode 标量值，不一定是用户看到的一个完整字符；
组合序列可能包含多个元素。上述 trait 不执行文本编解码、规范化或字素簇分割，
字符流也不能直接调用 `into_std_read()`、`into_std_write()`。跨越字节边界时需要编码层。

异步短约束保留基础接口的就绪规则：返回 `Pending` 时不能传输元素，实现还必须安排唤醒。
`!Unpin` 流须先固定再轮询；需要返回 Future 的辅助方法时，可使用
`PinnedAsyncInputExt`、`PinnedAsyncOutputExt`。Tokio、`futures-io` 类型仍需通过
现有适配器接入；仅实现运行时自己的异步接口，不会自动实现 `AsyncByteInput`、
`AsyncByteOutput`。

## 4. 连接标准库字节流

反方向使用 `input.into_std_read()`、`output.into_std_write()`，得到 `StdRead`、`StdWrite`。转换消费原值；通过 `InputRef`、`OutputRef` 包装借用后再转换，可以保留原对象的所有权。下面的独立程序演示双向接入，并使用限定调用解决方法同名问题：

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

`StdRead`、`StdWrite` 提供 `get_ref`、`get_mut`、`into_inner`，在内部流实现字节单位的 `Seekable` 时也转发标准 `Seek`。转换时只构造包装器，不分配、不传输数据、不刷新或关闭。它们的标准向量方法会转发给内部的 `read_vectored` 或 `write_vectored` 覆写；实际能否散布/聚集取决于该实现和平台。恰好一个描述符时桥接使用栈上存储；多个描述符可能为临时描述符分配内存，底层实现也可能自行分配。总长度溢出会在内部 I/O 调用前返回 `InvalidInput`，多描述符准备失败会在调用前返回 `OutOfMemory`；计数超过总容量则在调用后返回 `InvalidData`，不会撤销底层副作用。普通状态包装器则可能使用 trait 默认的“只处理首个非空切片”策略。

动态分发时，借用的 `dyn Input<Item = u8>` 可先放进 `InputRef`，拥有的 boxed trait object 使用 `BoxInput`；输出分别使用 `OutputRef`、`BoxOutput`。这些适配器也适用于对象流，但转换成标准 `Read`、`Write` 仍只允许 `u8`。

已经实现标准 `Read` 的具体类型，不能再直接实现另一套 `Input<Item = Sale>`，因为已有 blanket impl。为对象语义新建包装类型；`Write`/`Output` 和 `Seek`/`Seekable` 有对应的兼容性边界。

## 5. 为流添加缓冲

### 以元素为单位配置容量

`BufferedInput`、`BufferedOutput` 要求 `Item: Clone + Default`，所以 `String` 和满足条件的业务对象都可以缓冲。`new` 使用库的默认容量，`with_capacity(inner, n)` 指定元素槽位数；零容量会调整为一个槽位。需要处理分配失败时，选择 `try_with_capacity`、`try_reserve_capacity`。

如果底层定位或位置查询在 `BufferedInput` 仍保留预读元素时失败，它会丢弃整个窗口，并将逻辑位置标记为未知。此后非空读取、补充、相对定位和位置查询都会立即返回 `InvalidData`，不会再访问底层输入。只有 `seek_to(SeekFrom::Start(...))` 或 `seek_to(SeekFrom::End(...))` 成功后才能恢复；恢复失败时仍保持阻止状态。失效时可能丢弃已经预读但尚未交付的元素。原先依赖定位错误后继续读取的调用方，现在应先定位到已知绝对检查点。失效后调用 `into_parts()` 会得到空缓冲；接管底层输入的调用方需自行决定如何重新定位。

对象缓冲不是零成本移动：初始化和传输可能调用 `Default`、`Clone`。四个 `String` 槽位不意味着最多占用四个字节；元素拥有的堆内存和深拷贝成本也要计入。对象数量上限不能替代对象大小的资源约束。

`BufferedInput::ensure`、`BufferedOutput::ensure` 根据 `is_buffered()` 决定是否增加缓冲，返回 `EnsuredBufferedInput`、`EnsuredBufferedOutput`；`ensure_boxed` 用于需要 boxed 边界的代码。标准 `BufReader`、`BufWriter` 经 blanket impl 接入时不能被这种检查识别，已有标准缓冲时不要据此再次自动包装。

### 预读、待写数据与所有权恢复

输入可能预读。`unread()`、`unread_len()` 查看尚未交给调用方的元素；`fill_more`、`fill_until` 可以补充缓冲，`ensure_available` 在无法取得所需数量时返回错误。非空回填本次返回零项表示本次没有可读数据，可能只是暂时无数据，并不能证明 EOF；未读窗口已满足请求时不会回填。`into_parts()` 不执行 I/O，返回底层输入和 `Buffer`，后者的 `readable()` 是必须先处理的未读窗口。零请求和未读窗口已满足的请求都不会回填，超出缓冲容量的请求会报错且不改变窗口。同步 `BufferedInput` 的 `fill_until(n)` 在非空回填返回零且不足 `n` 项时返回 `false`，并保留可见的未读前缀；`ensure_available(n)` 则合成 `UnexpectedEof` 并消费不足窗口。由于零读也可能是暂时无数据，这个错误只表示本次调用未满足，不证明底层流已永久结束；其进度只计算本次调用新回填的元素。合法的底层直接错误保留其报告类别和原始 I/O 叶，保留可读窗口，并在进度中累计本次操作此前成功的回填；已有未读窗口不计入进度。例如先回填 `ab`，之后收到带结构化 `RecoveryRequired` 拒绝的直接 `Interrupted/Exact(0)`，两种聚合方法都会停止重试，返回 `Interrupted/Exact(2)`，保留可读的 `ab`，并在原因链中保留原始诊断。若之后收到直接合法的 `UnexpectedEof/Exact(0)`，同样报告 `Exact(2)` 并保留 `ab`。只有直接 I/O `Interrupted/Exact(0)` 且完整原因链的有界扫描结束、未发现结构化恢复拒绝时才重试；部分或不确定进度、扫描未完成及恢复拒绝都会停止重试。非法进度按该次读取实际申请的 spare 数量规范化，只累计已确认数量；`AtLeast` 进度会锁存源位置，在成功进行绝对定位前，后续底层读取都会被拒绝。若失败路径是零读而非直接错误，`fill_until` 保留不足窗口并返回 `false`，`ensure_available` 则消费该窗口并合成 `UnexpectedEof`。

`AsyncBufferedInput` 遵循不同契约：poll 返回的 `WouldBlock` 和 `Interrupted` 不允许穿过异步边界，会规范化为 `InvalidData`，并将原错误保留为原因。非空零读返回 `false`，也可能只是暂时无数据。`poll_fill_until` 返回 `false` 或 `Pending` 时保留可读前缀；成功读取的前缀也会跨 `Pending` 保留。不确定的 poll 错误会锁存源位置：调用方通过 `into_parts()` 取出输入和缓冲并完成对账前，后续源读取都会以 `InvalidData` 拒绝。只有零读后，`poll_ensure_available` 才合成 `UnexpectedEof` 并消费不足窗口；直接返回的错误会保留它。异步零请求、已经满足的请求不会回填，容量错误也不改变窗口。需要保留截断内容时使用同步 `fill_until`；同步 `ensure_available` 因零读失败后，不要假设该窗口仍然存在。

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


`BufferedInput::into_parts()` 和 `AsyncBufferedInput::into_parts()` 返回未读窗口和底层输入，不执行恢复；两个元组都不携带锁存诊断。只有在源位置已知且返回窗口有效时，才可先消费窗口，再顺序读取底层输入。上方示例中的通常情况满足这些前提：此前没有定位操作失败，可读窗口包含后续连续元素。如果操作导致位置或连续性不确定，应保留原始错误和可靠检查点，确认连续性并恢复到已确认边界后再继续；否则不能根据返回元组推断已恢复。

输出的 `write_fully` 成功可能仅表示进入缓冲。正常结束时应显式调用 `flush` 并检查结果。`into_parts()` 不会刷新，而是返回底层输出和 `BufferedOutputRecovery` 状态。底层写入正常返回错误后，先验证当前请求的主路和镜像路计数都未超出该请求范围；只有两路均有效，才移除主路进度确认的前缀，再依据完整结构化错误判断确定性。只有每个结构化原因均确定，`Pending` 才恰好包含未发送后缀：检查会递归经过 `Drain` 和两路 `Mirror`，将 `RecoveryRequired` 视为不确定，并以 `Io`、`Flush` variant 自身的进度作为叶节点；不会检查任意 I/O payload 的 source 链。直接返回 `WriteZero/Exact(0)` 会保留整个窗口。即使外层部分 `Exact(2)`，嵌套镜像分支的 `AtLeast(0)` 仍会使剩余窗口成为 `Indeterminate`；重放前先对账两路效果。镜像路超报时，先保留此前已确认的排空进度，但不消费该失败步骤的主路前缀。例如先确认 `a` 后，对 `bc` 的主路 `Exact(1)`、镜像路 `Exact(3)` 会规范化为 `InvalidData/AtLeast(1)`，并保留 `bc`；没有此前进度时下界为零。两路计数通过当前请求范围检查后，再消费主路确认的前缀并判断完整结构化原因树。`AtLeast`、不可能的超报数量，或写入、flush、位置查询、定位调用 unwind，都会使恢复状态不确定；重放前须核对外部效果。正常返回的 flush、位置查询或定位错误本身不会使恢复状态不确定。定位若先排空待写输出，该排空仍按写入进度及结构化原因判断。排空时底层返回 `Ok(0)` 会生成 `WriteZero/Exact(n)`，其中 `n` 是本次调用此前已确认排空的数量。超报会生成 `InvalidData/AtLeast(n)`：不会消费无效数量，已确认前缀仍被消费，并锁存 `Indeterminate`。普通定位的排空失败，以及调用开始时因恢复已锁存而被拒绝，都会表示为 `SeekError::Drain { cause, primary_position, branch_position }`，并保留结构化排空原因；开始时被拒绝的 `RecoveryRequired` 两个位置字段均为 `None`；委托后返回的定位错误保留底层 `SeekError` 形状，包括 `TeeOutput` 分支错误 `SeekError::Branch { cause, primary_position, branch_position }`。`Current(0)` 和 `stream_position()` 会直接查询底层位置，再对本层待写数量做溢出检查；溢出属于 primary 定位阶段。以下程序拆开未刷新的输出，展示调用方如何处理正常的 `Pending` 状态：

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
        qubit_io::BufferedOutputRecovery::Indeterminate(_) => unreachable!("底层 I/O 未发生 panic"),
    };
    sink.write_fully(pending.readable())?;
    Output::flush(&mut sink)?;
    assert_eq!(sink, b"abc");
    Ok(())
}
```

这些输出状态和中毒行为描述的是同步 `BufferedOutput`。先验证当前请求的主路和镜像路计数都在请求范围内，再从待写窗口移除主路进度确认的前缀；任一路超出范围时都不消费该请求的任何元素。随后检查完整结构化原因；不要重发整批数据。嵌套缓冲输出时，外层排空可能收到内层包装器生成的 `Drain` 错误；检查累计进度和结构化原因树，区分外层接纳数量与内层失败位置。同步计数器、摘要和校验和跟踪器也会在返回错误前累计 `Exact` 或 `AtLeast` 确认的前缀。`AtLeast` 表示该操作后续效果仍不明；包装器若无法安全继续，会锁存故障并要求先取回所有权。若类型提供 `into_parts` 或 `into_parts_with_recovery`，应检查返回状态，并在重放前核对底层流。委托给底层的大块单次 `write` 会将 `Ok(0)` 作为合法的零进度透传。成功返回数量超过请求，或失败错误报告的进度超过请求时，都会拒绝为 `InvalidData/AtLeast(0)`，只保留已知下界并锁存 `Indeterminate`；合法但不确定的直写错误通过共享视图返回，仍可访问原始诊断。绕过缓冲的输入仍由调用者持有。绕过缓冲的大块 `write_fully` 仍需进度而底层返回 `Ok(0)` 时，包装器生成 `WriteZero/Exact(written)`；`written` 是当前请求累计确认的前缀，未写后缀仍由调用者持有。排空旧窗口则报告该次排空的累计进度。若新写请求先排空旧窗口 `ab`，写出 `a` 后收到 `Ok(0)`，新请求报告外层 `Drain/Exact(0)`，嵌套原因为 `WriteZero/Exact(1)`；`b` 留在 `Pending`，新输入仍由调用者持有。`ensure_spare_capacity` 只会重试直接 I/O `Interrupted/Exact(0)`，且必须在有界扫描中完整检查原因链并未发现结构化 `RecoveryRequired`；其他排空错误（包括 `Interrupted/Exact(1)`）均连同累计排空进度返回。只有完整结构化原因完全确定时，未发送后缀才是 `Pending`；`AtLeast` 报告或不确定的 `Drain`/`Mirror` 原因会使恢复状态变为 `Indeterminate`，重放前须先核对外部效果。例如容量为 2 时，`write_fully(b"abc")` 直写先接纳 `a` 后返回 `Ok(0)`，会得到 `WriteZero/Exact(1)`，恢复窗口为空，而 `bc` 仍由调用者持有。底层直接返回写入错误时，先验证主路和镜像路进度都未超出当前请求；只有两路均有效，才消费主路 `Exact` 或 `AtLeast` 确认的前缀，再检查完整结构化原因。只有每个 `Drain` 和 `Mirror` 进度及原因均确定，合法 `Exact` 才具确定性；`RecoveryRequired` 不确定。`Io` 和 `Flush` 是依据自身进度判断的叶节点，任意 I/O payload 的 source 链不参与检查。例如，即使 I/O payload 报告 `AtLeast` 进度，外层 `Io/Exact(0)` 仍可使窗口保持 `Pending`。`WriteZero/Exact(0)` 保留整个窗口。外层部分 `Exact(2)` 即使嵌套镜像分支报告 `AtLeast(0)` 也先移除两个元素，但该分支会令恢复状态锁存为 `Indeterminate`；对账效果后再重放剩余后缀。因此，只有所有路由计数均在请求范围内，主路确认前缀才可消费；之后再检查完整原因树。双层缓冲容量均为 4、内层旧窗 `abc`、外层旧窗 `de` 时，终端可能先写出 `a`，内层排空再报告 `AtLeast(1)`，因为 `b` 也可能已产生效果：外层错误为 `Drain/Exact(0)` 并嵌套该不确定原因，分别拆解得到外层 `Indeterminate(de)`、内层 `Indeterminate(bc)`。外层精确零不描述内层效果，重放 `bc` 可能重复写入 `b`；两层都须对账后再重放。相反，内层先确认 `a` 再返回 `Ok(0)` 时，错误为确定的 `WriteZero/Exact(1)`，内层留下 `Pending(bc)`，外层留下 `Pending(de)`。写入错误或排空原因的结构化分支中，任何 `AtLeast` 都表示后续效果未知，必须先核对。排空时底层返回 `Ok(0)`，包装器生成的 `WriteZero` 会记录已确认的排空前缀并保留 `Pending` 后缀。例如旧窗口为 `ab`、新写入为 `c`，底层写出 `a` 后返回 `Ok(0)`，新请求错误为外层 `Drain/Exact(0)`，嵌套排空错误为 `WriteZero/Exact(1)`，窗口保留 `b`。单次写入错误中的 `AtLeast`、不确定的结构化 `Drain`/`Mirror` 原因、不可能的写入数量，或写入、flush、位置查询、定位调用 unwind，都会使缓冲写入恢复状态变为不确定。零进度规则适用于单次写入；最终 flush 阶段遵循自身进度约定。最终 flush 正常报错返回 `Flush/Exact(n)`，其中 `n` 是本层在委托底层 flush 前确认排空的元素数；该阶段按自身进度处理，不会仅因错误而锁存缓冲写入恢复状态。正常返回的 flush、位置查询和 seek 错误本身不会使缓冲写入恢复状态不确定。普通定位会先排空；`Current(0)` 查询逻辑位置但不排空。定位时的排空错误由 `SeekError` 标明排空阶段。报告超出请求数量的计数，或写入、flush、位置查询、定位调用 unwind，都会使恢复状态不确定。

同步缓冲输出会分别报告旧窗口排空进度和当前请求进度。若排空旧窗口 `ab` 时先写出 `a`、随后底层返回 `Ok(0)`，新的单次或批量写入会针对当前请求报告外层 `Drain/Exact(0)`，并在嵌套原因中报告排空的 `WriteZero/Exact(1)`；`b` 仍保留为 `Pending`。若排空时底层超报，则返回 `InvalidData/AtLeast(drained)`，只移除已确认前缀，并将恢复状态标记为 `Indeterminate`。对绕过缓冲的大块单次写入，`Ok(0)` 是合法结果；合法且确定的错误正常返回，合法但不确定的错误通过共享诊断视图返回并锁存恢复状态。`Output` trait 入口沿用相同规则。`flush` 先排空，再调用底层 `Output::flush`，即使窗口为空也会调用；排空失败则跳过该调用。最终刷新正常返回的错误包装为 `Flush/Exact(delivered)`，保留原 I/O 错误叶，且不会锁存不确定恢复。底层写入或最终刷新 unwind 时没有正常错误可供分类，因此会锁存不确定恢复。

`AsyncBufferedOutput::into_parts()` 返回 `(inner, BufferedOutputRecovery<item>)`。`Pending(buffer)` 表示剩余窗口恰为尚未发送的后缀；空的 `Pending` 无需重放，可继续写入。`Indeterminate(buffer)` 表示底层报告使交付状态不确定，即使缓冲为空，也要先核对外部副作用再决定是否重放。捕获 panic 是另一种限制：异步缓冲不会记录 panic 中毒，因此捕获底层 I/O panic 后，无论返回窗口如何都应核对外部副作用。正常返回的排空错误会从窗口移除已确认前缀，并保留剩余后缀。嵌套缓冲输出会报告外层排空的累计进度并保留内层排空原因。大块写入绕过缓冲时，源切片仍归调用者所有；应按返回进度选择后缀，不要期待它出现在 `into_parts()` 中。`Exact(n)` 只确认同一请求、阶段和包装层中的前缀；如果嵌套原因或此前操作仍不确定，它本身不能证明剩余后缀可重放。`AtLeast(n)` 只给出已确认下界，后续效果未知，应检查错误并核对后再重放。进度分别属于请求、阶段和包装层：不要把嵌套排空中重叠的数量相加。`pending()` 可见窗口本身不能判定恢复分类；应使用 `into_parts()` 并检查完整原因树，区分 `Pending` 与 `Indeterminate`。新排空请求的 `Exact(0)` 只表示本次请求没有确认交付任何元素，不会清除较早操作留下的不确定性。较早的不确定操作可能留下 `AtLeast(1)`，而后续排空报告 `Exact(0)`；具名外层 flush 也可能汇总为 `AtLeast(0)`，其结构化排空原因保留较早进度。只有结构化原因精确确定后缀，且没有尚未解决的先前不确定性时，才可重试。例如排空 `abc` 时写出 `a` 后得到确定的 `WriteZero`，窗口剩下 `bc`；恢复后只重试 `bc`，成功排空后才调用一次 close。若裸 close 前排空写出 `a` 后遇到不确定错误，关闭请求是 `Exact(0)`，嵌套排空原因为 `AtLeast(1)`，`pending()` 仍显示 `bc`；但 `into_parts()` 将该窗口分类为 `Indeterminate(bc)`，且底层终止关闭从未调用。异步计数器和跟踪器也按已确认前缀更新统计；若后续操作可能造成重复计数，则会锁存效果未知的故障。计数器包装器提供 `into_inner()`，只返回底层流，不会返回计数值或锁存原因。校验和与摘要包装器的普通 `into_parts()` 返回 `(inner, hasher)`，不含锁存原因；需要保留该原因时，使用 `into_parts_with_recovery()` 获取底层流、跟踪状态和可选的锁存原因。摘要包装器的 `finalize()` 会消费包装器并返回 `(inner, digest)`，既不执行 I/O，也不返回锁存原因；校验和包装器没有 `finalize()`。同步计数器、校验和和摘要会在返回错误前，将错误中已确认的 `Exact(n)` 或 `AtLeast(n)` 前缀计入统计。异步取消会保留包装器已报告的进度和待写窗口，但不能自行消除外部效果的不确定性。这些恢复规则以底层 I/O 调用遵守正常返回合同为前提。

同步缓冲输出的新写请求若先排空旧缓冲且排空失败，新请求报告
`Drain/Exact(0)`；嵌套排空原因保留旧窗口已排出的数量。

同步 `BufferedOutput` 析构只尽力排空自身缓冲，忽略错误，不能代替显式 `flush`。异步缓冲析构不执行 I/O。通过 `inner_mut()` 直接读取可能越过预读数据，直接写入可能排在待写数据之前；正常传输应经过包装器。

`Buffer<T>` 是这些包装器使用的底层存储，提供已消费、可读、空闲窗口。普通调用者优先使用缓冲流；只有专用驱动或编码器需要直接管理窗口时，才使用其 `unsafe` 状态修改方法，并遵守范围契约。

`AsyncBufferedOutput::spare_raw_parts_mut()` 返回 `(storage, index, count)`，可写范围是 `storage[index..index + count]`。其中 `count` 是剩余元素数量，不是结束索引；只初始化这段范围，再调用 `advance(count)`。

## 6. 限制与统计传输量

`LimitInput` 和 `LimitOutput` 的限额是 `u64` 元素数。`remaining()` 查看剩余额度，成功传输后扣减。输入额度耗尽返回 0，即使底层还有元素；输出额度耗尽也返回 0，因此超额的 `write_fully` 最终返回 `WriteZero`，已写前缀保留。

`CountingInput`、`CountingOutput` 对已确认的传输量进行饱和计数，不会因 `u64` 溢出回绕。内部操作以错误结束时，若进度为 `Exact(n)` 或 `AtLeast(n)`，计数器会先计入已确认前缀，再返回错误；`AtLeast` 同时表示后续效果未知，不能直接重放。遇到超报数量等无法确定效果的错误时，有状态包装器会锁存故障，后续操作需通过对应的所有权恢复方法处理。对象流使用 `items_read()`、`items_written()`；字节流另有 `bytes_read()`、`bytes_written()`。计数值无法揭示底层未报告的副作用。

下面的独立程序比较两个观测位置，并检查额度耗尽后的结果：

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
处理函数 → CountingInput → BufferedInput → 来源
           统计消费量
处理函数 → BufferedInput → CountingInput → 来源
                           统计拉取量（含预读）
```

第 2 章将输入限量放在缓冲内侧，因此缓冲不能预读超过两条记录。若限量在缓冲外侧，虽然处理函数最多读两条，缓冲仍可能从来源多取记录。输出同理：限量位于缓冲外侧限制接纳量；位于内侧则可能在缓冲排空时才暴露额度不足。

`remaining() == 0` 不能证明底层恰好结束。业务若要求整个输入必须不超过上限，应使用第 9 章的完整输入验证方法。经 `inner_mut()` 绕过限量或计数的传输不会记账。

## 7. 校验和与内容摘要

### 基于 Hasher 的校验和

`ChecksumInput`、`ChecksumOutput` 接受调用方提供的 `std::hash::Hasher`，只处理 `u8`。它们将成功传输的字节前缀传给 hasher，`checksum()` 返回当前 `u64` 值。每次成功的非空传输都会将该次前缀传给 `Hasher::write`，因此校验和可能受传输分块和 hasher 实现影响。空操作和零进展不会更新 hasher。若需要不受传输分块影响的内容摘要，请使用 `Digest` 包装器。下面用 `DefaultHasher` 演示接口，不将其数值作为稳定的跨版本文件格式或密码学摘要：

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

### 内容摘要

需要 SHA-256 等固定长度摘要时，在项目依赖中启用 `digest` 并添加兼容算法：

```toml
[dependencies]
qubit-io = { version = "0.21.0", features = ["digest"] }
sha2 = "0.11"
```

`DigestInput`、`DigestOutput` 接受 `digest::Digest` 实现；当前接口版本为 `digest 0.11`，基于 0.10 的算法不能直接混用。以下独立程序计算整个剩余输入的指纹，再验证输出摘要：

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

选择方法时先确定需要覆盖哪些数据：

| 方法 | 行为 |
| --- | --- |
| `DigestInput::<_, D>::digest_all(&mut input)` | 创建新算法状态，从当前位置读取，直到非空读请求首次返回 `Ok(0)`；输入所有权保留在调用方 |
| `new(inner, hasher)` | 保留传入算法的初始状态，随正常读写累计 |
| `digest()` | 克隆并终结状态副本，得到快照后仍可继续传输；要求 `D: Clone` |
| `finalize()` | 消费包装器，返回 `(inner, digest)` |
| `into_parts()` | 返回 `(inner, hasher)`，供调用方继续计算 |

`digest_all` 使用固定 16 KiB 读缓冲，不将整个输入载入内存，也无须先根据 `is_buffered()` 再包一层。它从当前位置读取，直到非空读请求首次返回 `Ok(0)`；若输入可能暂时为空，调用方须确保所需范围可读后再调用。要计算完整原始输入的指纹，应从输入起点调用。它只重试直接 I/O 的 `Interrupted/Exact(0)`，且原因链必须能在有界扫描中完整检查并且不含结构化 `RecoveryRequired`。若扫描未完成或遇到恢复拒绝，则返回原错误。符合条件的重试会保留此前成功读取的前缀和摘要状态。其他错误不会返回部分摘要，也不会回退已消费的位置；再次调用会从当前输入位置开始创建新的摘要状态。

校验和与摘要包装器累计已确认的字节前缀。同步写入失败若报告 `Exact(2)`，返回错误前仍会把确认的两个字节计入摘要；`AtLeast(2)` 则计入已确认下界，但后缀效果仍未知。符合合同的单次异步 poll 错误报告 `Exact(0)`，不增加字节；`Pending` 也不增加字节。若 poll 覆写在错误时报告正进度，库会将其规范化为 `InvalidData` 和 `AtLeast(0)`，因为该轮副作用不确定。多轮操作仍可报告此前成功 poll 确认的前缀；若失败 poll 的效果未知，累计进度为 `AtLeast`，其后缀须先核对。`inner_mut()` 绕过跟踪，`hasher_mut()` 直接改变算法状态。跟踪状态不确定时，检查 `into_parts_with_recovery()`，并先核对流和算法状态再继续。

`finalize()`、`into_parts()` 不读到 EOF、不刷新也不关闭。`DigestOutput::finalize()` 返回 `(inner, digest)`；需要继续计算时用 `into_parts()`，要保留未解决原因时用 `into_parts_with_recovery()`。摘要和校验和包装器的普通 `into_parts()` 都不包含锁存原因。输出摘要可能已经覆盖内部缓冲接纳、但尚未交付的字节，应先检查显式刷新或关闭结果。刷新失败不会撤回摘要。

包装顺序沿用第 6 章的规则：`DigestInput<BufferedInput<_>, _>` 记录消费量；缓冲包在摘要外侧可能提前计入预读字节。同步 seek 会转发到底层，但不重置摘要或校验和；重复读取、覆盖写入都按传输顺序累计，结果不自动等于最终文件内容的摘要。

## 8. 镜像输入与输出

第 2 章若需要两路收入输出，可将原来的 `Collected(Vec::new())` 替换为 `TeeOutput::new(Collected(Vec::new()), Collected(Vec::new()))`，并导入 `TeeOutput`；其余缓冲与计数层保持原位置。结果检查时将接收端用 `into_parts()` 拆开，检查两个 `Collected` 和额外返回的错误。两路实际的业务接收端由应用提供。

`TeeInput` 先读取来源，再把成功读取的前缀写入分支；`TeeOutput` 先写主路，再将主路接纳的前缀完整写入分支。它们支持非字节元素，但有序执行，不提供原子性。

下面的独立字节示例展示正常镜像和分支额度不足。镜像失败会由触发它的操作立即返回，错误分别记录主路和分支的进度。此后包装器会拒绝普通操作，直到两路完成对账；`into_parts()` 会交还尚未解决的故障。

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

镜像失败发生时，当前操作直接返回包含两路进度和原因的 `TransferError::Mirror`；来源、目标切片或主路输出都可能已经推进。应用应停止常规处理，检查两路状态，并按自身的幂等或补偿机制处理，不能盲目重放已接收的前缀。外层计数器也未必反映分支副作用。首次镜像错误会锁存；后续传输或刷新得到零进度 `RecoveryRequired`，直到成功的绝对 seek 完成对账。

`TeeOutput::flush` 在已有镜像故障时返回零进度的恢复拒绝；状态正常时才依次刷新主路和分支。结束输出时仍要检查刷新结果。`into_parts()` 不刷新，返回 `(primary, branch, error)`，三个值都要检查。`TeeInput` 的分支是输出端，需要调用方自行刷新，例如经 `branch_mut()`；两路失配后可通过 `into_parts()` 接管。经 `inner_mut()` 或 `branch_mut()` 直接传输会使两路分离。

seek 也要选对语义：普通 `TeeInput` 仅定位来源；`TeeInput::with_sync_branch_seek` 返回 `SyncSeekTeeInput`，定位来源后再对齐分支。`TeeOutput` 同样先定位主路，再对齐分支。第二路定位失败不回滚第一路。这些类型目前没有对应的异步 tee 包装器。

主路定位失败时立即返回结构化错误，分支位置为 `None`，且不会调用分支定位；主路定位不会回滚。主路成功、分支定位失败时，错误包含两路位置结果，且不会回滚主路。发生错误后应先停止普通传输；处理底层定位失败后，通过同一个 tee 显式定位到选定的绝对位置，确认成功后再继续。重新定位只对齐后续传输，不会修复已经写到错误位置的内容，也不会回滚先前副作用。

## 9. 定位、复制与比较

### 定位和恢复位置

`Seekable` 以关联类型 `Unit` 为位置单位。`SeekableInput`、`SeekableOutput` 组合流与匹配单位的定位能力，不额外实现存储。标准 `Seek` 接入时单位为 `u8`；对象流的单位可以是记录，不能把传入的 `SeekFrom` 一概理解成字节偏移。

只处理字节时，可使用 `SeekableByteInput`、`SeekableByteOutput`，它们将
`Item` 和 `Unit` 都固定为 `u8`。字符流对应 `SeekableCharInput`、
`SeekableCharOutput`，两个关联类型都固定为 `char`。满足约束的流（包括动态大小的流）
会自动实现这些接口。它们可用于泛型约束、`impl Trait` 返回值，或
`Box<dyn SeekableByteInput>` 这样的 trait object，无须重复指定关联类型。
字符位置按 Unicode 标量值计数，不是编码后的字节数或字素簇数；这些接口不负责文本
编解码，也不保证定位具有常数时间复杂度。

`PositionGuard` 会记录创建时的位置。底层定位操作返回普通 `Err` 时，显式调用 `restore()` 会收到该错误；析构函数不能返回错误，因此会忽略普通错误，也不会记录日志。底层定位操作若发生 panic，无论是在显式 `restore()` 还是析构期间，panic 都会继续传播。如果线程正在展开另一个 panic 时析构又发生 panic，Rust 会终止进程。若所用的定位实现可能 panic，并且不希望析构再次定位，应先调用 `dismiss()`。缓冲输入定位会按逻辑位置处理未读窗口；缓冲输出的一般定位会先排空待写数据，`Current(0)` 查询则不刷新。

下面的独立程序先临时读取开头并恢复位置，再验证泛型有界复制的超限行为：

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

### 选择复制策略

`Streams` 是工具命名空间，通过关联函数调用。下面的方法不自动关闭或刷新输出，成功后仍由应用检查 `flush`。

| 任务 | 泛型元素流 | 标准字节流 |
| --- | --- | --- |
| 复制到 EOF | `copy_input_to_output` | `copy` |
| 最多复制 N 个元素或字节 | `copy_input_to_output_at_most` | `copy_at_most` |
| 要求整个剩余输入不超过 N | `copy_input_to_output_end_limited` | `copy_to_end_limited` |

普通泛型复制方法每次成功读到一个前缀后就先写出，再继续读取。之后来源读取失败时，顶层进度只表示已交付给目标端的确切前缀；来源错误本身（包括失败读取内的进度）保留在错误原因中，失败读取的内容不会转发。目标写入失败时，进度则会累计先前批次和当前写操作报告的进度。两种情况都不会回滚已消费的输入或此前的输出；复制也不会自动刷新，或为失败写入返回恢复缓冲。完整输入限长版本仍先收集并确认 EOF，随后才写出。

泛型复制要求 `Clone + Default`。两种完整输入限长方法都可能消费一个额外元素来检测超限，但输出行为不同：泛型版本先收集，超限或读入阶段失败时不写输出，临时内存可增长到上限对应的元素规模；确认 EOF 后写出仍可能部分失败。标准字节版本边读边写，超限时输出可能已有 N 字节。第 6 章的 `LimitInput` 只截断可见范围，不提供这种完整输入验证。对失败流进行校验或复制时，应把报告的进度视为已确认前缀：`Exact(2)` 表示已知传输了两个元素；`AtLeast(2)` 只确认下界，后续后缀仍未知。符合合同的单次异步 poll 错误进度为 `Exact(0)`；若覆写在错误时报告正进度，库会将该轮错误规范化为 `InvalidData`/`AtLeast(0)`。多轮操作只累计此前成功 poll 确认的前缀；失败 poll 的副作用不确定时，整体进度为 `AtLeast(n)`。`Pending` 不增加进度。保留错误原因，并在重试前核对未知后缀。

`Streams::content_eq`、`compare_content` 比较标准字节流从当前位置开始的剩余内容，后者返回字典序。比较会推进位置，可能读取到首个差异之后的块边界；需要保留位置时使用位置守卫并检查恢复结果。

### 标准 I/O 扩展

直接处理标准字节流时，从 `qubit_io::std_io::ext` 导入所需扩展 trait：

| Trait | 常用操作 |
| --- | --- |
| `ReadExt` | `read_exact_array`、`read_exact_vec_limited`、`read_to_end_limited`、`read_to_string_limited`、复制和丢弃 |
| `BufReadExt` | `read_until_limited`、`read_line_limited`、`discard_until_limited` |
| `ReadSeekExt` | `peek_exact_or_eof`、`read_exact_or_eof_at` |
| `WriteSeekExt` | `write_all_at_preserving_position` |
| `SeekExt` | `stream_size` |
| `WriteExt` | 面向已证明合法范围的低层写入方法 |

`BufReadExt` 有界方法遇到中断读取时会保留已累计进度并继续重试；其他 I/O 错误会直接返回。

下面的独立程序观察超限后的位置和输出，不假设错误意味着回滚：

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

有界字符串方法要求有效 UTF-8；行和分隔符读取的上限按字节计，分隔符读入结果时也计入上限。`*_into` 是否恢复目标集合、输入多消费多少，以及定位恢复失败时返回什么，都按具体方法的 API 契约处理；例如 `read_to_end_limited_into` 失败会恢复目标向量原长度，却不恢复来源位置。处理不可信数据前，应先确定需要“截断成功”还是“超限拒绝”。

## 10. 使用异步泛型流

### 同一元素模型，独立异步驱动

`AsyncInput<Item = T>`、`AsyncOutput<Item = T>` 保留泛型元素模型，通过 `Pin`、`Poll` 表达就绪状态，不选择执行器。它们不是把同步方法自动放进后台；同步驱动与异步驱动需要分别实现。

当前提供 `AsyncBufferedInput`、`AsyncBufferedOutput`，以及异步 limit、counting、checksum、digest 包装器。缓冲仍要求 `Clone + Default`，校验和与摘要仍只用于字节。同步 seek 和 tee 不能假定存在异步对应物。

### 接入 Tokio

在独立项目的 `Cargo.toml` 中使用以下依赖。Tokio 的运行时和宏由应用显式启用，Qubit IO 的 `tokio` feature 只负责 I/O 适配。

```toml
[dependencies]
qubit-io = { version = "0.21.0", features = ["tokio"] }
tokio = { version = "1", features = ["rt", "macros", "io-util"] }
```

将下列完整程序保存为 `src/main.rs`，执行 `cargo run`。它把三个字节传入缓冲输出，显式刷新、关闭并检查结果；最后演示反向适配：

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

`transfer` 的算法仅依赖 Qubit trait，使用其他生态时可原样保留。此处关闭内存输出只是演示能力调用；实际 socket 的关闭行为由底层适配器决定。`AsyncClose` 是独立的可选能力，不能只凭 `AsyncOutput` 就调用关闭。flush 成功不等于 transport shutdown，更不证明远端业务处理完成或数据已持久化。

### 接入 futures-io

在另一个独立项目中使用：

```toml
[dependencies]
qubit-io = { version = "0.21.0", features = ["futures-io"] }
futures = "0.3"
```

以下完整程序用 `futures` 的内存流和执行器演示双向接入；执行 `cargo run` 后断言通过，无终端输出。执行器由应用选择，库本身不要求 `futures::executor`。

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

适配器方向如下；所有生态桥接都只用于字节：

| 已有接口 | 目标接口 | Tokio | futures-io |
| --- | --- | --- | --- |
| 生态异步 reader | Qubit `AsyncInput` | `TokioInput` | `FuturesInput` |
| 生态异步 writer | Qubit `AsyncOutput` | `TokioOutput` | `FuturesOutput` |
| Qubit `AsyncInput` | 生态 `AsyncRead` | `TokioAsyncRead` | `FuturesAsyncRead` |
| Qubit `AsyncOutput` | 生态 `AsyncWrite` | `TokioAsyncWrite` | `FuturesAsyncWrite` |

反向 writer 还需要内部实现 `AsyncClose`，才能满足生态 writer 的 shutdown/close 接口；仅有 `AsyncOutput` 不够。

### 固定值、取消与进度

普通 `read_async`、`write_fully_async` 等便利方法要求 `Unpin`。需要直接操作已固定的 `!Unpin` 流或 trait object 时，可在 pinned borrow 上使用 `PinnedAsyncInputExt`、`PinnedAsyncOutputExt`。需要拥有 pinned box 并与包装器组合时，可使用 `BoxAsyncInput::from_pin` 或 `BoxAsyncOutput::from_pin`；它们不会分配或解除固定，也会保留底层位置。下面的程序先读取前缀，再取出 pinned input 并重新包装，继续从原位置读取：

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

输出可使用对应的 `BoxAsyncOutput::from_pin`。内部类型实现 `AsyncClose` 时，适配后的输出仍保留关闭能力。

`AsyncBufferedInput` 和 `AsyncBufferedOutput` 也为底层 `!Unpin` 流提供 pinned 窗口方法。输入窗口可通过共享引用查看，使用 `consume_pinned` 消费，并在 `try_reserve_capacity_pinned` 扩大存储时保留未读项。输出窗口的形式为 `(storage, index, count)`，可写范围是 `storage[index..index + count]`；初始化该范围中的元素后调用 `advance_pinned`。两个 reserve 方法都可能返回分配错误；元素初始化或克隆 panic 时也可能 panic。unsafe consume/advance 调用要求数量不超过当前未读/空闲元素窗口。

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
        out[index..index + read].copy_from_slice(&this.bytes[self.position.get()..self.position.get() + read]);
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

`InputRef`/`OutputRef` 用于同步借用；拥有的异步 boxed 边界可使用 `BoxAsyncInput`、`BoxAsyncOutput`。已经固定的值应继续保持其固定状态，不应为取得所有权而移动底层 `!Unpin` 值。

对单次异步读写 primitive 请求，符合合同的错误进度为 `Exact(0)`；`Pending` 不传输该请求中的元素。若安全 poll 覆写在错误时报告正进度或不确定进度，库会将无效报告规范化为 `InvalidData` 和 `AtLeast(0)`，因为失败 poll 的副作用不确定。这些规则只针对单次 primitive 请求，不适用于整个排空或刷新操作：已确认的排空进度会跨 `Pending` 保留。裸 `poll_flush` 的错误报告最终刷新阶段的进度，可能计入本层交接量，而底层委托进度保留在结构化原因中。同单位的重叠交接进度不会重复相加，独立阶段才相加。例如，缓冲刷新写出 `b` 后遇到 `WriteZero`，报告 `Exact(1)`，`cd` 仍待发送。关闭失败只计量实际关闭调用，先前排空进度另行记录；具名 `CloseFuture` 会跨 `Pending` 保留排空进度。聚合 future 报错前可能已经有过成功 poll，因此整体进度会包含此前确认的前缀；若失败 poll 不确定，则为 `AtLeast(n)`。`Exact(n)` 表示完整前缀已确认；`AtLeast(n)` 只确认一个下界，剩余效果未知。轮询期间可保留具名 future，并在取消前查看 `items_read()` 或 `items_written()`；错误后再检查 `progress()`，存在未知后缀时先核对外部状态再重试。库提供的 future 和缓冲 refill/drain 辅助入口会将安全 poll 覆写返回的 `WouldBlock`、`Interrupted` 规范化为 `InvalidData`，并在原因链中保留原错误；它们不会重试，也不会撤销已有副作用。自定义覆写仍须正确处理就绪状态和中断。需要取消并恢复时，先保留具名 future，在丢弃前读取 `items_read()` 或 `items_written()`；读取进度不是协议解析状态，应用仍要维护消息或批次状态，不能从头重试并假设没有副作用。

异步摘要还提供 `AsyncDigestInput::<_, D>::digest_all(input.as_mut())`，接收 `Pin<&mut I>`，返回 `DigestAllFuture`。它在多次 poll 间保留状态，每次 poll 最多进行 64 次成功读取后让出执行机会；取消会丢弃部分摘要，输入位置保留。完成后再次 poll 会 panic。异步摘要包装器支持底层 `!Unpin`；获取快照可通过共享引用，消费型 `finalize()` 则需要包装器所有权。

异步输出必须显式调用 `flush_async`；如果实现了关闭能力，再按应用生命周期调用 `close_async`。`AsyncBufferedOutput` 会先排空缓冲，再关闭底层。`TransferError::close_details()` 只适用于带类型标记的实际关闭失败；普通 `Drain`、`Flush` 错误（包括关闭前排空失败）都会返回 `None`。直接调用 `poll_close` 时，关闭自身的合规错误报告 `Exact(0)`，因为该轮只执行关闭；若关闭实现给出无效的正进度，库会规范化为 `InvalidData`/`AtLeast(0)`。若关闭前排空失败，关闭 poll 自身仍报告 `Exact(0)`，嵌套 `Drain` 原因则分别保留各层交接进度。例如外层缓冲交给内层 3 个元素、内层向 sink 交付 1 个后遇到 `Ok(0)`，原因链依次记录 `Drain/Exact(3)` 和 `Drain/Exact(1)`；这是不同层的坐标，不应相加。具名 `CloseFuture` 会跨 `Pending` 累计排空进度；若关闭前排空失败或实际关闭失败，错误会带上本次操作累计的进度。丢弃 future 会取消操作并清零本次操作计数，但已经送达的数据不会撤回；新建的 future 会从零开始累计。若之后实际关闭失败，`close_details()` 会给出实际关闭调用之前已排空的缓冲元素数及底层关闭原因。失败后应保留输出对象并检查恢复窗口；析构不能代替异步 I/O。

## 11. 实现自己的输入输出流

### 从同步适配器开始

同步聚合操作只重试直接 I/O 返回、进度为 `Exact(0)`，且原因链可在有界扫描中完整检查并且不含结构化 `RecoveryRequired` 的 `Interrupted`；缓冲 refill/drain 与 `digest_all` 也遵循此规则。原因链扫描未完成或遇到恢复拒绝时可能返回 `Interrupted`。有效前缀按各入口的进度契约处理；直接委托的单次读取沿用底层语义。若中断报告已确认的部分前缀或不确定效果（`AtLeast`），错误会返回调用方；检查进度并先核对再重试。每次被重试的 primitive 调用都不得有已确认传输。若 primitive 已传输合法前缀，应先返回 `Ok(n)`，再由后续调用报告错误。聚合操作之后即使返回错误，也不会撤销此前成功调用的效果。领域错误若已有副作用或副作用不确定，不应为了触发重试而映射成可重试的 `Interrupted`。此同步规则不同于异步 trait；异步实现必须内部处理 `Interrupted`，不能向外返回。

第 2 章给出了完整的 `Records<T>`、`Collected<T>` 实现。它们使用 `T: Clone` 是自身的复制策略，不是核心 trait 的统一要求。实现输入需要 `type Item` 与 `read_unchecked`；实现输出需要 `type Item`、`write_unchecked` 和 `flush`。

底层方法声明为 `unsafe`，因为调用者负责证明 `index..index + count` 在切片内且加法不溢出。实现者仍须遵守该范围、返回不超过 `count` 的数量，并正确推进自身状态。示例采用安全切片操作，也必须保留 trait 要求的 `unsafe fn` 签名。上层算法应优先调用安全的 `read`、`write` 等方法。

针对自己的流检查这些行为：空请求、尾批不足、EOF、短写、零进展、`Interrupted`、错误后的可观察状态，以及自定义对象的克隆语义。安全入口会将超出请求数量的报告转为 `InvalidData`，但这不能补救实现中已经发生的越界内存访问。

### 接入业务模块

将业务处理函数保留为 `I: Input<Item = Sale>`、`O: Output<Item = CategoryRevenue>` 边界，由应用装配。第 2 章的 `?Sized` 允许借用 trait object；需要把所有权交给另一层时选择 `BoxInput`、`BoxOutput`。不要为了兼容字节 API 而给对象流直接实现标准 `Read`；应使用独立编码层和新类型表达不同元素语义。

### 实现异步流前确认就绪机制

异步输入实现 `poll_read_unchecked`，输出实现 `poll_write_unchecked` 和 `poll_flush`；真实关闭能力另外实现 `AsyncClose::poll_close`。除了同步的范围与数量要求，还必须遵守：

- 空读写请求立即返回 `Ready(Ok(0))`。
- 尚不能推进时，先注册当前 waker 的通知机制，再返回 `Pending`；不能只返回 `Pending` 而无人唤醒。
- 单次读写 primitive poll 返回 `Pending` 或错误时，该请求不传输元素。部分成功应返回 `Ready(Ok(n))`；排空和刷新操作遵循各自的进度规则。
- `WouldBlock` 应转成就绪等待，`Interrupted` 在实现内部处理，不能穿过异步边界；安全入口和相关包装器会把这两类契约违规错误转为 `InvalidData`，保留原错误作为原因。
- 尊重 pinning，不移动已固定的内部值。支持 `!Unpin` 时必须正确处理字段投影。

内存就绪流不需要制造 `Pending`；网络流应使用底层生态的就绪机制，优先采用已有适配器。同步阻塞 I/O 不能仅因为包了一层 `AsyncInput` 就变成非阻塞操作。

## 12. 排障与能力速查

| 症状 | 检查与处理 |
| --- | --- |
| 对象流不能使用缓冲 | 检查 `Clone + Default`；`String` 本身满足条件，核心流无需这些统一约束 |
| `read`、`write`、`flush` 调用歧义 | 同时导入了标准和 Qubit trait；使用 `Input::read`、`Output::write`、`std::io::Write::flush` 等限定调用 |
| 自定义实现报冲突 | 具体类型可能已有标准 I/O blanket impl；使用新类型区分字节流和对象流 |
| 额度耗尽后误以为原始输入结束 | 检查 `remaining()`，区分限量产生的 EOF 与底层 EOF；完整验证使用 end-limited 方法 |
| 输出出现 `WriteZero` | 检查限额和底层零进展；已写前缀不回滚，勿直接重发整批 |
| 精确读取报 `UnexpectedEof` | 检查协议截断、错误的预期长度或外层额度；已读取部分不会恢复 |
| 计数或摘要比业务消费量大 | 检查是否位于缓冲内侧，或发生重复读取；根据观测需求调整顺序 |
| 返回错误但两路输出不一致 | tee 可能已推进主路；拆开检查并按应用幂等或补偿策略处理 |
| 写入成功却看不到最终输出 | 显式检查 flush/close；缓冲接纳、传输完成与持久化是不同阶段 |
| 异步 `InvalidData` 带有 WouldBlock/Interrupted 原因 | 底层实现违反异步契约；修正就绪或重试处理，不把它当普通 EOF |
| 异步操作一直不再执行 | 检查返回 `Pending` 前是否注册了当前 waker，以及应用是否持续驱动执行器 |
| SHA 算法类型不兼容 | 检查是否使用兼容 `digest 0.11` 的算法版本 |

| 能力 | 元素与约束 | Feature / 范围 |
| --- | --- | --- |
| `Input`、`Output` | 泛型元素，无统一克隆约束 | 默认 |
| `AsyncInput`、`AsyncOutput` | 泛型元素，poll 接口 | 默认；应用选择执行器 |
| 同步与异步缓冲 | `Clone + Default` | 默认 |
| 同步与异步限量、计数 | 泛型元素 | 默认 |
| `TeeInput`、`TeeOutput`、`SyncSeekTeeInput` | 泛型元素；定位按底层能力 | 当前为同步 |
| 同步与异步 checksum | `u8` + `Hasher` | 默认 |
| 同步与异步 digest | `u8` + `digest::Digest` | `digest` |
| 标准桥接与扩展 | 字节流 | 默认 |
| Tokio 双向桥接 | 异步字节流 | `tokio` |
| futures-io 双向桥接 | 异步字节流 | `futures-io` |
| 泛型复制工具 | `Clone + Default` | 同步 `Streams` |

接下来可查阅[API 文档](https://docs.rs/qubit-io)，或回到[项目介绍](../README.zh_CN.md)。本手册的英文版本见 [English user guide](user_guide.md)。
