# rice AGENTS

适用对象：在本仓库读写代码、文档、技能的 LLM。每条规则每次改动都生效，无例外。
事实来源优先级：`src/` > `DESIGN.md` > 指南 / 技能。引用默认值、文案、事件顺序前先读 `src/`；无据推断必须标注「猜测」。

## 1. 上下文不可变（最高优先级）

- NEVER 改写、删除、重排、合并、去重任何已有 `Message`（库内与宿主侧）。
- 唯一允许的上下文变更：尾部追加（`HookResult::Append`、宿主补 `Message::tool`）。
- 挂起恢复 MUST 补 `Message::tool(&request.tool_call_id, ...)`；内核不重跑挂起工具。

## 2. 设计红线

- 功能范围与公开 API 以 `DESIGN.md` 为准，不擅自扩张；新增公开能力先更新 `DESIGN.md` 再实现。
- 内核只做 ReAct 编排（调模型 → 执行工具 → 回传结果 → 再思考）；NEVER 加入会话存储、上下文压缩、RAG、沙箱、重试、并发调度、多 Provider。
- 单一 `Message` 贯穿全链路；只内置 OpenAI 兼容 HTTP SSE 一种协议；流式是唯一 LLM 路径，自定义 `Llm` MUST 产出 `Chunk::Done`。
- NEVER 引入可变全局状态、哨兵错误、`any` 载荷、tokio 公开类型。允许的例外只有两类，且 MUST 就地注释说明为何不构成可变全局状态：不可变的进程级缓存（`transport::native` 的 `OnceLock<Client>`、`subagent` 的 `OnceLock<Value>` schema）、无副作用的原子计数（`runtime` 的 run id 兜底序号）。
- 核心依赖仅 `futures` / `serde` / `serde_json` / `async-trait` / `web-time` / `getrandom`；新增依赖 MUST 同步 `DESIGN.md` 7.3。
- 三个 feature 及其边界（`default = ["openai", "control", "subagent"]`，`subagent = ["control"]`）：`openai` 只覆盖 `reqwest` 与 wasm 绑定；`control` 只覆盖 `Registry` / `RunHandle` / `Status` / `Agent::registry()`；`subagent` 只覆盖 `subagent` 模块与 `SubAgent` 工具。`tokio` NEVER 进任何 feature（Bash 与图片读取必需）。任何 feature 组合（`""` / `control` / `subagent` / `openai` / 全开）MUST 编译零 error 零 warning，关闭 `openai` 时 `run()` 未注入 `Llm` MUST 返回 `Error::Config`（不得静默降级）。
- 事件 MUST 经 `emit_with` 按需构造：没有 `on_event` 观察者时闭包不执行、事件不构造。NEVER 先把事件与 payload 克隆好再判断有没有观察者。
- native 专属 MUST `cfg` 隔离（`tools::Bash` 仅 native）；改动后 wasm 目标 MUST 可编译。

## 3. 行为契约（逐字固定，禁止擅改）

- 事件：14 种变体（13 种对齐 goagent + 1 种 rice 扩展 `MessageAppended`）、`StopReason`、事件顺序以 `DESIGN.md` 5.3 为基线（正常轮 / 最终轮 / 挂起 / 错误四条路径）。
- 文案逐字：`工具执行失败: <err>`；`rice: 未注册工具 "<name>"`；`工具执行失败: 参数解析失败: <原因>`；`[输出超过 262144 字节上限，已截断，丢弃 N 字节]`；`工具调用未执行: 会话在结果返回前中断`；`命令退出码 <code>`（Bash 首行，其后换行附上完整输出）；SubAgent 回执与 `派发被拒绝：` / `派发失败：`。
- 默认值：`base_url=http://localhost:11434/v1`、`model=minicpm-v4.6:latest`、`api_key=ollama`、`temperature=0.7`、`timeout=600s`、`max_iterations=30`、`thinking=true`、`echo_reasoning=true`；Bash `timeout=120s`、输出上限 `262144` 字节。
- 硬上限常量：SSE 单行 `MAX_BUFFER = 1 MiB`（超限 `LlmError::Protocol` 并中止解码）、HTTP 错误体 `ERROR_BODY_LIMIT = 4 KiB`（边读边丢）、单轮工具调用 `MAX_TOOL_CALLS_PER_TURN = 64`。三者都不可放宽成「读完整段再截断」。
- 配置优先级：builder > 环境变量 `RICE_BASE_URL` / `RICE_API_KEY` / `RICE_MODEL`（空串视为未设置）> 默认值。
- 注入 `OpenAi`：模型名取 `ChatRequest.model`；`enable_thinking` 取 `OpenAi` 自身 `.thinking()`；`reasoning_content` 回传取 `.echo_reasoning()`（默认开启）。
- `Outcome` 三态、`ToolOutcome::{Done,Suspend}`、`Error` 变体、`Failure` 的 `error()` / `messages()` / `into_parts()` 语义、`StopReason` 语义禁止随意增删；`Outcome::Aborted` 的 `stop()` 是 `Finished`。
- 失败 MUST 携带上下文：`run()` / `exec_loop()` 的 Err 类型是 `Failure`（`Error` + 中断时的 `Arc<[Message]>`），收尾路径 MUST 与 `Event::Complete` 共用同一份 `Arc`；配置阶段失败给空上下文。`impl From<Failure> for Error` MUST 保留，否则下游 `?` 全线编译失败。
- **tool 配对**：每次请求前 MUST 调 `normalize_tool_pairs` 重排副本（assistant 后紧跟同 id 的 tool 结果、缺结果补 `工具调用未执行: 会话在结果返回前中断`、无出处 tool 消息丢弃）。删掉这一步，DeepSeek 一类严格端点会以 400 让整个会话作废。该函数 MUST 只作用于请求副本，NEVER 改写内核 `messages` 或 `message_appended` 流。
- **工具索引上界**：`ToolCallDelta.index` 属于不可信输入，单轮工具调用数上限 `MAX_TOOL_CALLS_PER_TURN = 64`；越界 MUST 转成 `Error::Llm(LlmError::Protocol)`，NEVER 静默丢弃或按 index 扩容。
- **图片归属**：`.image()` 必须落在 user 消息上——末尾是 user 就并入，否则另起一条 user；NEVER 追加到 assistant / tool 消息。
- `on_event` 同步执行，NEVER 阻塞或做长同步 IO；重复调用只保留最后一个。
- **会话持久化**：内核不存会话。宿主落盘 MUST 只订阅 `Event::MessageAppended`（append-only），NEVER 每轮重写 `messages_snapshot`。成功路径 `Outcome::messages()` 与失败路径 `Failure::messages()` 都能拿到上下文，二者与 `Event::Complete` 是同一份快照；示例、指南、技能 NEVER 示范「只在成功分支落盘、失败即丢历史」的会话实现。
- **上下文重建**：重放 `message_appended` MUST 与 `Outcome::messages()` 逐条相等（`agent::tests::message_appended_stream_rebuilds_exact_context` 守护）。历史首条为 `system` 时宿主 MUST NOT 再调 `.system(...)`；落盘 MUST 清空 `reasoning`，或宿主全局设 `.echo_reasoning(false)`。
- `message_appended` 覆盖起始上下文（`system?` + 历史 + 首问）；挂起路径不为其补发，`role=tool` 消息由宿主恢复调用补入。
- **增量落盘**：起始上下文会重新广播已落盘的历史，宿主恢复时 MUST 按已落盘条数跳过（示例用 `AtomicUsize` 递减计数），NEVER 让同一批历史被二次写入。行为判据见 `tests/session_persistence.rs`。

## 4. 工具

- NEVER `unwrap()`、越界索引、除零、panic；模型参数一律视为不可信输入，MUST 校验类型与边界。
- 失败 MUST 用 `Err`，NEVER 用 `Done` 表达失败（`Done` 恒 `success=true`）。
- 不可逆副作用 MUST 在挂起授权之后；`Suspend` 路径不发 `ToolExecEnd`，同轮剩余工具不执行。
- 长耗时工具 MUST 响应取消（`cx.is_cancelled()` / `cx.cancelled()`）；子进程取消或超时 MUST 杀进程组。
- 子进程等待 NEVER 用 `Child::wait()`（依赖退出通知投递到当前 runtime，实测会被拖到超时值），MUST 用 `try_wait` 轮询；输出读取 NEVER 只靠管道 EOF 收尾，MUST 以「退出标志 + 宽限期」兜底（孙进程可能长期持有写端）。判据与实测数据见 `DESIGN.md` 5.2 与 `tests/wait_probe.rs`。
- NEVER 长同步阻塞（用异步 IO 或 `spawn_blocking`）；输出 MUST 边读边截断（不得先整段进内存）并告知模型。
- 工具失败 MUST 把上下文带回模型：只给退出码而不给输出等于让模型盲猜重试。
- `.executor(...)` 完全替代 `Toolbox`，此时 `.tool(...)` 失效；自定义执行器 MUST 自行返回 `tools()`。

## 5. 钩子

- 只能 `Append` 或返回 `Continue` / `Abort` / `Fail`；NEVER 改写已有消息。
- NEVER 在 `BeforeLLM` 每轮无条件追加。
- NEVER panic；外部错误 MUST 用 `HookResult::Fail`。
- `Abort` = 正常终局 `Ok(Outcome::Aborted)`；`Fail` = `Err(Error::HookFailed)`；禁止混淆。
- `abort` 仅在错误 / 钩子 `Abort` / `max_iterations` 三类路径触发，按 priority 降序（LIFO）对全部已注册钩子执行；NEVER 依赖它清理正常或挂起路径。
- 钩子以 `&self` 跨轮复用，状态用 `Arc` 内部可变；NEVER 阻塞、NEVER 递归调用同一 `Agent`。

## 6. Registry 与取消

- `Registry` 终态条目保留，ID 不可复用；同 ID 非终态重复登记报错；`fail` / `complete` 仅对 `Pending` 生效；宿主负责 `unregister`。
- 取消是协作式的，返回 `Err(Error::Cancelled)`，不是 `Outcome`；`Pending` 取消置 `Failed` 且 `reason="cancelled"`；运行前已取消不调用模型。

## 7. 每次改动必跑（缺一不可）

```bash
cargo fmt --check
cargo test
cargo clippy --all-targets
cargo check --target wasm32-unknown-unknown --lib
# 改动传输层或依赖时追加：
cd examples/browser && cargo check --target wasm32-unknown-unknown
# 改动 Cargo feature、reqwest/tokio/wasm 绑定或依赖清单时追加：
cargo clippy --all-targets --no-default-features -- -D warnings
cargo check --target wasm32-unknown-unknown --lib --no-default-features
# 改动 feature 门控、新增/移动带 cfg 的类型或测试时追加（5 种组合全绿才算完）：
for f in "" control subagent openai "openai,control,subagent"; do
  cargo test --no-default-features ${f:+--features $f} --no-run
done
```

- 同一套门由 `.github/workflows/ci.yml` 在 push / PR 上自动执行（fmt / test / clippy / wasm / MSRV 1.88）；本地绿了不等于 CI 绿，CI 红必须修到绿再推。macOS 任务为信号不作阻塞门（GitHub hosted runner 容量问题与代码无关）。
- 改指南或技能：`.agents/skills/rice-*/references/` 与对应指南保持同步，重新生成其目录索引，并确认技能校验通过（`ok=true`、`issues=0`）。
- 改公开 API / 文案 / 默认值 / 事件顺序：按序同步 `src/` → 测试 → `DESIGN.md` → `USAGE.md`/`TOOL_GUIDE.md`/`HOOK_GUIDE.md` → `.agents/skills/rice-*/references/` → `examples/`，缺一即失败。
- 真实端点验证仅在显式设置 `RICE_BASE_URL` 时执行（`cargo test --test live`、示例），NEVER 写入默认测试。
- 测试 NEVER 依赖子进程吞吐或并发时序：截断/上限类断言 MUST 直接喂内存 reader（如 `read_capped(Some(&payload[..]))`）。端到端 shell 测试的 `timeout` MUST 显式设为秒级（15s 量级），出现「吃满 timeout 值」的耗时必须当成 bug 追，不得调大上限掩盖。

## 8. 任务路由

| 改动对象 | 先读 |
|---|---|
| 内核 / 类型 / 协议 / 传输 / WASM | `DESIGN.md` |
| 应用 / 模型配置 / 事件 / 挂起恢复 / Registry | `USAGE.md`、`.agents/skills/rice-usage/SKILL.md` |
| 工具 / 自定义执行器 / Bash | `TOOL_GUIDE.md`、`.agents/skills/rice-tool-dev/SKILL.md` |
| 钩子 | `HOOK_GUIDE.md`、`.agents/skills/rice-hook-dev/SKILL.md` |
| CLI | `CLI.md`、`src/bin/rice.rs` |
