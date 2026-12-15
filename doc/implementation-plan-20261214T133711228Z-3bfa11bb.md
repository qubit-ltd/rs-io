# rs-io 第三轮评审改进实施计划

基线为 `96a288f8422cbb79242bc1e8e7058512c0d00557`。采纳三项，修正手册校验器的误判和同步缓冲输出的恢复文档。改动限于 rs-io，无公开 API 或行为变化，依赖约束和 CI 配置保持现有设置。工作区里的未跟踪下游迁移文档继续保留，既有关闭项不安排重复修复。

## 执行约束

- 当前约束和构建配置允许的最新第三方依赖用于验证。排除降级、最低版本、旧版兼容和切换依赖版本的矩阵轮次。
- 使用约定开发分支最新的路径依赖并记录分支、SHA 和规范包目录。先验证依赖快照，再验收 rs-io。rs-atomic 仅作为路径依赖读取，无跨仓源码交付。
- 保留现有工作区和非本轮改动，无下游构建、迁移、发布验收或 registry 安装步骤。
- 本轮无遗留待验证项。实施中遇到新疑点时，先用相应的现有入口取证，再决定修复范围。

所有 Cargo 命令继承以下设置，争用同一目标目录的命令串行。

```sh
export CARGO_TARGET_DIR="/data_nvme/cargo/target/paseo/3bfa11bb-0706-4f39-9cae-2d38dbfc25da"
export RS_INFRA_REUSE_CARGO_TARGET_DIR=1
```

## 调度图

| 任务 | 前置 | 最小解锁产物 | 写入集合 | 本地验证 | 集成归属 | 审查时机 |
| --- | --- | --- | --- | --- | --- | --- |
| T1 | 无 | 生效的版本拒绝条件与可重复反例 | `tests/user_guide_versions_tests.rs` | 手册校验测试目标 | T3 | 批量 |
| T2 | 无 | 双语恢复说明与 Rustdoc 一致 | `README.md`、`README.zh_CN.md`、`doc/user_guide.md`、`doc/user_guide.zh_CN.md`、两个 buffered 源文件的 Rustdoc | 静态分支对照及差异检查 | T3 | 立即 |
| T3 | T1、T2 | 最终候选的依赖与门禁证据 | 无计划源码写入 | 最终门禁 | T3 | 立即 |

```mermaid
flowchart TD
  T1[手册版本校验] --> T3[最终验收]
  T2[同步恢复契约文档] --> T3
```

T1 与 T2 可并行编辑，安装声明文本不在 T2 的变更范围。T3 按最终候选重读两个真实手册。

### T1 拒绝冲突的开篇版本和无效的安装版本

采纳 `GUIDE_VERSION_VALIDATOR_FALSE_ACCEPTANCE`。现有完整字符串读取仍允许任意一次匹配掩盖正式要求的错误，数字形状检查也未排除溢出。

- [ ] 在 `tests/user_guide_versions_tests.rs:193` 起的夹具区增加两个用例。保持四处安装声明均合法，开篇先写错误要求 `Rust 1.100.10`，同段再写 `Rust 1.100.1`，预期拒绝并报告 Rust 字段冲突。另用合法开篇配 `0.20.18446744073709551616`，预期拒绝并报告安装版本数值无效。用既有 fixture 可构造任意版本，不依赖当前手册的硬编码替换。运行 `cargo test --locked --test user_guide_versions_tests`，确认基线行为确实会接受这两类反例。
- [ ] 修改 :22–30 与 :87–95 的开篇校验。针对每个字段用现有的完整版本 token 提取逻辑遍历开篇匹配项。缺失项保持缺失诊断；发现两个不同的完整值时报告字段冲突、实际值和期望值；唯一值须与传入期望相等。错误值前后出现正确值都须被拒绝，包系列字段应用同一规则。
- [ ] 修改 :55–60 与 :163–170 的版本校验。保留分量数、非空、ASCII 数字和无前导零检查。对每个分量加 `component.parse::<u64>().is_ok()`，使语法合法但越界的分量失败。保留四组配置的出现次数与合法版本系列判断。既有负例和模拟未来版本夹具稳定运行，无新增依赖。
- [ ] 重跑 `cargo test --locked --test user_guide_versions_tests`。关闭条件为两份真实手册、既有负例和未来版本夹具通过；新增两个反例各得到对应诊断。必要时把同一冲突用例参数化为正反顺序。

### T2 同步 README、手册和 Rustdoc 的零进度与恢复契约

- [ ] 采纳 `BUFFERED_RECOVERY_PANIC_DOC`。修改 `README.md:303–305`、`README.zh_CN.md:279–280`、`doc/user_guide.md:428,462–464`、`doc/user_guide.zh_CN.md:414,448–450`。将简述和详细定义对齐到 `src/buffered/buffered_output_recovery.rs:21–25` 与 `BufferedOutput::into_parts`。列明底层 I/O unwind（含 flush、位置查询及 seek）、非 Interrupted 写错误和超报。只对实际排空的普通定位写“先排空”，另说明 `Current(0)` 不排空，且正常返回的位置查询或定位错误本身不改变恢复标记。关闭时逐处核对区别，并保留空窗口仍可能需要外部对账的说明。
- [ ] 采纳 `BUFFERED_SINGLE_WRITE_ZERO_DOC`。修订 `src/buffered/buffered_output_recovery.rs:14–19` 和前述双语手册段落。按 `src/buffered/buffered_output.rs:767–771,907–911,995–1001` 区分三条支路。空缓冲容量 4、单次写 4 项且底层报 `Ok(0)` 时透传零计数；排空和 `write_fully` 需要进度时才合成 `WriteZero`；底层直接 `Err(WriteZero)` 仍是非 Interrupted 的写失败并导致不确定。查看 `src/buffered/buffered_output.rs` 对这些入口的 Rustdoc，仅在措辞需对齐时修订。按三条分支逐字静态对照即可关闭。
- [ ] 执行 `git diff --check`，核对双语范围和修改仅是文字。保留现有可执行示例。文档构建交由 T3。若实际需要修改可执行示例，在 T3 记录涉及的 feature 和对应示例验证。

### T3 最终快照和门禁

- [ ] 记录最终候选提交或 diff 指纹，比较基线与候选差异。实际用户手册和 Rustdoc 的文字触发差异检查与文档构建；Rust 测试目标变化触发适用的项目格式、lint、测试、feature 矩阵和覆盖率。用 `git diff --check` 及仓库风格检查核对，必要时仅整理受影响文件。无条件套用全量 align-ci 或默认聚合任务范围会引入不相关验证。
- [ ] 在隔离环境确认 `rs-atomic` 的 `dev-starfish` 最新 SHA，核对实际检出及包目录。执行 `./.infra/bin/prepare-local-path-dependencies.sh --check-locked` 和根、fuzz 两份锁的 `cargo update --dry-run`；分别记录 `cargo metadata --locked --format-version 1` 的默认关闭、all-features 集合与必要的 fuzz 路径解析。记录本轮实际版本和 feature。若第三方解析已前移，在隔离副本按最新版验证，记录隔离锁差异，原有锁文件不因本轮文档与测试改动引入无关更新。
- [ ] 在本机适用配置下运行 `./.infra/bin/ci-check.sh --only style,clippy,feature-matrix,strict-doc,readme,coverage --matrix-jobs 1` 或相同配置的逐项入口。style、Clippy 对应测试代码变化，feature 矩阵中的现有五组承担常规测试，strict-doc 对应 Rustdoc，readme 对应改动的双语 README，coverage 保留本轮门禁并沿用现有阈值。两种真实手册与反例均须在候选测试结果中可定位。若修改可执行示例且矩阵未覆盖该配置，补跑相关 doctest 或示例命令。全量 verify 或额外平台门禁由实际变化、仓库强制规则或用户明确要求触发。
- [ ] 每项记录候选、实际依赖、工具版本、命令、退出码及通过、失败或未执行。聚合入口中断时保留原中断结果，重用同候选同配置的有效结果，逐项补跑缺失或失败的门禁并诊断真正的阻塞。若存在基线、源码、测试或工具链阻塞，做必要的最小修复并按实际差异重新核对。聚合入口成功退出仅在另有明确要求时作为独立完成条件。
- [ ] 本机仅执行适用 feature 组合，其他平台如实写明证据限制，交叉编译仅计编译。基线远程 CI 结果已知，正常验收无需等待候选远程运行；有明确要求或强制保护时按适用规则执行。三个编号各自达到关闭条件且必过门禁证据齐备后结束。
