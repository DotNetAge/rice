# ratom AGENTS

适用对象：在本仓库读写代码、文档、技能的 LLM。每条规则每次改动都生效，无例外。
事实来源优先级：`src/` > `DESIGN.md` > 指南 / 技能。引用默认值、文案、事件顺序前先读 `src/`；无据推断必须标注「猜测」。`skill` 机制在内核（`src/skill.rs`），native 下默认按 `.agents/skills` → `~/.agents/skills` 发现，宿主注入 `SkillRegistry` 即覆盖；`mcp` 只解析社区配置清单并提供扩展点，不启动服务；**内核没有「子代理」**，派发/收集/编排归应用层（`DESIGN.md` §九）。

## 1. 上下文不可变（最高优先级）

- NEVER 改写、删除、重排、合并、去重任何已有 `Message`（库内与宿主侧）。
- 唯一允许的上下文变更：尾部追加（`HookResult::Append`、宿主补 `Message::tool`、内核在整轮工具结束后追加的 user 图片消息）。
- 停下来问人之后重起 MUST 补 `Message::tool(&request.tool_call_id, ...)`；内核不重跑那个工具，也不保留 pending 状态。

## 2. 设计红线

- 功能范围与公开 API 以 `DESIGN.md` 为准，不擅自扩张；新增公开能力先更新 `DESIGN.md` 再实现。
- 内核只做 ReAct 编排（调模型 → 执行工具 → 回传结果 → 再思考）；NEVER 加入会话存储实现、上下文压缩、RAG、沙箱、通用并发调度、多 Provider。三处已拍板例外：单轮连续只读工具批处理并发（`DESIGN.md` §3.5、`DESIGN-TOOLS.md` §10.4）、瞬时故障重发（`DESIGN.md` §3.4，判定与重发在核内，退避与等待在宿主）、`Session` 作为 core 内置协议（`DESIGN.md` §六，只定 trait + 内存实现，落盘/寻址由宿主实现）。
- 单一 `Message` 贯穿全链路；只内置 OpenAI 兼容 HTTP SSE 一种协议；流式是唯一 LLM 路径，自定义 `Llm` MUST 产出 `Chunk::Done`。
- NEVER 引入可变全局状态、哨兵错误、`any` 载荷、tokio 公开类型。允许的例外只有两类，且 MUST 就地注释说明为何不构成可变全局状态：不可变的进程级缓存（`transport::native` 的 `OnceLock<Client>`）、无副作用的原子计数（`runtime` 的 run id 兜底序号）。
- `any` 载荷的唯一窄口径例外：`ModelParams.extra`（`BTreeMap<String, serde_json::Value>`）仅用于透传请求体顶层的端点专有/未类型化键（如 Ollama `/v1` 的 `reasoning_effort`、原生 `/api/chat` 的 `think`/`keep_alive`），平铺进请求体，键是否生效由端点决定；保留键黑名单 `RESERVED_WIRE_KEYS`（与 `WireRequest` 字段一一对应）在发送前本地拒绝，默认空 map 不产生任何键、请求体与旧版逐键等价；不得借此承载业务参数或嵌套载荷（`DESIGN.md` 决策 17）。
- 核心依赖仅 `futures` / `serde` / `serde_json` / `async-trait` / `web-time` / `getrandom`；新增依赖 MUST 同步 `DESIGN.md` 7.3。
- 三个 feature 及其边界（`default = ["openai", "control"]`，`tools` 默认关闭）：`openai` 只覆盖 `reqwest` 与 wasm 绑定；`control` 只覆盖 `Registry` / `RunHandle` / `Status` / `Agent::registry()`；`tools` 覆盖参考工具集（9 个：六个文件工具、`task_write`/`task_list`、`ask_user`）、`Toolkit`、`tools::limits`/`memory`/`task`/`ask_user`/`toolkit`/`file` 与 native 可选依赖 `regex`/`globset`/`image`（`tools::error`/`hash`/`state`/`path` 与 `Bash` 能力补齐不随 feature 门控；`skill` 默认发现与 `mcp` 清单解析随内核无条件编译，文件发现仅 native）。`tokio` NEVER 进任何 feature（Bash 与图片读取必需）。任何 feature 组合（`""` / `control` / `openai` / `tools` / 全开含 `tools`）MUST 编译零 error 零 warning，关闭 `openai` 时 `run()` 未注入 `Llm` MUST 返回 `Error::Config`（不得静默降级）。
- 事件 MUST 经 `emit_with` 按需构造：没有 `on_event` 观察者时闭包不执行、事件不构造。NEVER 先把事件与 payload 克隆好再判断有没有观察者。
- native 专属 MUST `cfg` 隔离（`tools::Bash`、`skill::fs`、`mcp` 文件发现仅 native）；改动后 wasm 目标 MUST 可编译。
- 参考工具集（文件/任务/提问三类）规格以 `DESIGN-TOOLS.md` 为准，模型可见工具名 9 个新增 + 既有 `bash`，另有内核 `skill`，且 MUST 零内核感知：不新增事件、不改 ReAct 状态机、不引入全局状态；除 `DESIGN-TOOLS.md` §2.7（读图 user 消息）、§10.3（结果兜底）、§10.4（只读并发）三处已拍板内核扩展外，不改内核语义。工具状态 MUST 由宿主注入（`FileState` / `PermissionPolicy` / `TaskStore` / `SkillRegistry`），NEVER 引入包级可变全局表（Go 侧 `sync.Map` 那类写法在 ratom 里禁止）。**所有工具**（含内核 `skill`、内置工具与自定义工具）的 `Err` 与不完整成功回执 MUST 自带下一步指引，只陈述失败事实视为缺陷；`Err` MUST 经 `tools::error` 模板构造；参数名解析 MUST 经 `tools::args::normalize_args`，全层级（顶层与嵌套对象、数组内对象）兼容大驼峰 / 小驼峰 / 下划线 / 连字符 / 全小写 / 全大写，精确匹配优先，未知键 MUST 走 `tools::error::unknown_param` 柔性引导，不得静默忽略。

## 3. 行为契约（逐字固定，禁止擅改）

- 事件：13 种变体、`StopReason`（六值）、事件顺序以 `DESIGN.md` §3.6 为基线（正常轮 / 最终轮 / 问人 / 错误四条路径）。事件只承载本次事务的动态流：起始历史不广播，且没有全量快照事件。
- **文案在每套 pack 内逐字固定**（`docs/DESIGN-LANG.md`）：模型面文本有 `Zh` / `En` 两套 pack，`Agent::use_zh()` 切换，不调用即 `En`。任一文案改动 MUST 同时更新两套 pack 与本条。两套清单如下，逐字不得改动。
  - `Zh` pack：`工具执行失败: <err>`；`ratom: 未注册工具 "<name>"`；`工具执行失败: 参数解析失败: <原因>`；`[输出超过 262144 字节上限，已截断，丢弃 N 字节]`；`工具调用未执行: 会话在结果返回前中断`；`命令退出码 <code>`（Bash 首行，其后换行附完整输出，再经 `tools::error::command_failed` 追加原因与下一步）；`skill` 的成功回执 `[可用资源：…]` / `[资源基准：…]` / `[可用工具：…]`；截断标记 `…已截断 {n} 字符；请缩小范围后重试…`。
  - `En` pack：`Tool failed: <err>`；`ratom: tool is not registered "<name>"`；`Tool failed: could not parse arguments: <reason>`；`[output exceeded the 262144-byte limit and was truncated; dropped N byte(s)]`（N 为 1 用单数 `byte`，其余 `bytes`，经 `lang::en_plural` 取）；`tool call not executed: the session was interrupted before the result arrived`；`Command exited with code <code>`；`skill` 回执 `[Available resources: …]` / `[Resource base: …]` / `[Available tools: …]`；截断标记 `…truncated {n} characters; narrow the range and retry…`。
  - `En` pack 的计数名词一律经 `lang::en_plural(n, one, many)` 取：`entry/entries`、`file/files`、`line/lines`、`byte/bytes`、`hit/hits`、`match/matches`、`item/items`、`task/tasks`、`occurrence/occurrences`、`character/characters`。NEVER 写出 `[1 entries]`、`1 occurrence(s)` 这类句子；`Zh` 侧不区分单复数，文案不变。
  - 失败路径统一走 `tools::error` 三段式柔性异常（`Zh` 为「我…。\n原因：…。\n下一步我应该：…」，`En` 为「I ….\nCause: ….\nNext I should: …」；原 `加载失败：…` 废弃）。`tools::error` 的模板与调用点短语 MUST 按 `Lang` 取，NEVER 让中文短语落进 `En` 回执。宿主可见面（CLI 输出、`Error` 的 `Display`、日志）不进模型上下文，固定中文，不做双语。
- 默认值：`base_url=http://localhost:11434/v1`、`model=minicpm-v4.6:latest`、`api_key=ollama`、`temperature=0.7`、`timeout=600s`、`max_iterations=30`、`thinking=true`、`echo_reasoning=true`；Bash `timeout=120s`、输出上限 `262144` 字节。
- 硬上限常量：SSE 单行 `MAX_BUFFER = 1 MiB`（超限 `LlmError::Protocol` 并中止解码）、HTTP 错误体 `ERROR_BODY_LIMIT = 4 KiB`（边读边丢）、单轮工具调用 `MAX_TOOL_CALLS_PER_TURN = 64`、单条工具结果 `TOOL_RESULT_MAX_CHARS = 25000` 字符（头尾保留；内置工具字符预算 20000 MUST 低于它）。前三条都不可放宽成「读完整段再截断」。
- 配置优先级：builder > 环境变量 `RATOM_BASE_URL` / `RATOM_API_KEY` / `RATOM_MODEL`（空串视为未设置）> 默认值。
- 注入 `OpenAi`：模型名取 `ChatRequest.model`；`enable_thinking` 取 `OpenAi` 自身 `.thinking()`；`reasoning_content` 回传取 `.echo_reasoning()`（默认开启）。
- `Outcome` 两态（`Answer` / `Stopped{reason, request, detail, ...}`）、`Tool::execute -> Result<ToolResult, BoxError>` 与 `ToolResult{text, images, request}`、`Session` trait 六成员、`ExternalInputRequest` / `ExternalReply`（回答二值：`approved` 真/假，取消归入假）、`Error` 变体、`Failure` 的 `error()` / `messages()` / `into_parts()` 语义、`StopReason` 语义禁止随意增删。
- 失败 MUST 携带上下文：`run()` / `exec_loop()` 的 Err 类型是 `Failure`（`Error` + 中断时的 `Arc<[Message]>`），收尾路径 MUST 与 `Event::Complete` 共用同一份 `Arc`；配置阶段失败给空上下文。`impl From<Failure> for Error` MUST 保留，否则下游 `?` 全线编译失败。
- **tool 配对**：每次请求前 MUST 调 `normalize_tool_pairs` 重排副本（assistant 后紧跟同 id 的 tool 结果、缺结果补 `工具调用未执行: 会话在结果返回前中断`、无出处 tool 消息丢弃）。删掉这一步，DeepSeek 一类严格端点会以 400 让整个会话作废。该函数 MUST 只作用于请求副本，NEVER 改写内核 `messages` 或 `message_appended` 流。
- **工具索引上界**：`ToolCallDelta.index` 属于不可信输入，单轮工具调用数上限 `MAX_TOOL_CALLS_PER_TURN = 64`；越界 MUST 转成 `Error::Llm(LlmError::Protocol)`，NEVER 静默丢弃或按 index 扩容。
- **图片归属**：`.image()` 必须落在 user 消息上——末尾是 user 就并入，否则另起一条 user；NEVER 追加到 assistant / tool 消息。
- `on_event` 同步执行，NEVER 阻塞或做长同步 IO；重复调用只保留最后一个。
- **会话持久化**：内核只定 `Session` 协议（`id` / `workdir` / `sponsor` / `responder` / `append` / `get`）与内存实现，落盘由宿主实现 `Session`。落盘 MUST 走 `Session::append`；`Event::MessageAppended` 只是通知，**NEVER 当作提交信号，NEVER 用 `on_event` 做持久化**（逐条广播落盘等于逐条提交，失败的一轮会留下脏数据）。轮次成功才 `commit()`，失败轮与问人轮都不提交。成功路径 `Outcome::messages()` 与失败路径 `Failure::messages()` 与 `Event::Complete` 是同一份快照；示例、指南、技能 NEVER 示范「只在成功分支落盘、失败即丢历史」的会话实现。
- **上下文重建**：`run_with(&mut session)` 的起点历史 MUST 是 `Session::get()` 的前缀，否则 `Error::State`（`agent::tests::…rebuilds_exact_context` 类测试守护）。历史首条为 `system` 时宿主 MUST NOT 再调 `.system(...)`；落盘 MUST 清空 `reasoning`，或宿主全局设 `.echo_reasoning(false)`。
- `message_appended` 只覆盖本次运行新产生的消息（assistant / tool / 图片 user）；起始上下文（`system?` + 历史 + 首问）不广播，问人路径不为其补发，`role=tool` 消息由宿主补答复时追加。`commit()` MUST 跳过 `Role::System`：system 每轮由宿主重建，不入会话。
- **提交游标**：`committed` 初值 = `cfg.system.is_some() as usize + session.get()?.len()`；只有「这一轮确定成功」才 `commit()` 推进。行为判据见 `tests/session_persistence.rs` 与 `examples/session.rs`。

## 4. 工具

- NEVER `unwrap()`、越界索引、除零、panic；模型参数一律视为不可信输入，MUST 校验类型与边界。
- 失败 MUST 用 `Err`，NEVER 用 `Ok(ToolResult)` 表达失败（`Ok` 恒 `success=true`）。
- 不可逆副作用 MUST 在授权之后；工具返回 `request` 的路径不发 `ToolExecEnd`，同轮剩余工具不执行，那一轮不提交。
- 长耗时工具 MUST 响应取消（`cx.is_cancelled()` / `cx.cancelled()`）；子进程取消或超时 MUST 杀进程组。
- 子进程等待 NEVER 用 `Child::wait()`（依赖退出通知投递到当前 runtime，实测会被拖到超时值），MUST 用 `try_wait` 轮询；输出读取 NEVER 只靠管道 EOF 收尾，MUST 以「退出标志 + 宽限期」兜底（孙进程可能长期持有写端）。判据与实测数据见 `DESIGN.md` 5.2 与 `tests/wait_probe.rs`。
- NEVER 长同步阻塞（用异步 IO 或 `spawn_blocking`）；输出 MUST 边读边截断（不得先整段进内存）并告知模型。
- 工具失败 MUST 把上下文带回模型：只给退出码而不给输出等于让模型盲猜重试。
- 工具 `Err` MUST 用 `tools::error` 模板（`guide` 三段式：动作/原因/下一步）；只陈述失败事实视为缺陷（既有 `Bash` 已同步迁移）。
- 工具结果硬上限由内核兜底（头尾保留 25000 字符）；内置工具字符预算 MUST 低于该上限，让自己的分页/截断指引先触发。
- `Tool::supports_parallel` 默认 false；只读、无副作用且不问人的工具才可返回 true，内核仅对连续只读批次并发、结果按调用顺序回填。
- `.executor(...)` 完全替代 `Toolbox`，此时 `.tool(...)` 失效；自定义执行器 MUST 自行返回 `tools()`。

## 5. 钩子

- 只能 `Append` 或返回 `Continue` / `Abort` / `Fail`；NEVER 改写已有消息。
- NEVER 在 `BeforeLLM` 每轮无条件追加。
- NEVER panic；外部错误 MUST 用 `HookResult::Fail`。
- `Abort` = 正常终局 `Ok(Outcome::Stopped { reason: HookAbort, detail: Some(理由), .. })`；`Fail` = `Err(Error::HookFailed)`；禁止混淆。
- `abort` 仅在错误 / 钩子 `Abort` / `max_iterations` 三类路径触发，按 priority 降序（LIFO）对全部已注册钩子执行；NEVER 依赖它清理正常或问人路径。
- 钩子以 `&self` 跨轮复用，状态用 `Arc` 内部可变；NEVER 阻塞、NEVER 递归调用同一 `Agent`。

## 6. Registry 与取消

- 身份只有两级：`SessionId`（一段会持续追加的对话）与 `RunId`（一次 `run()` 调用）。NEVER 引入第三级聚合 ID（如把多次 run 归组成一个 task）；同一线索靠宿主传同一个 `Session` 串起来。
- `Error` 标 `#[non_exhaustive]`；其余公开枚举 MUST 保持可穷尽匹配，NEVER 顺手加 `#[non_exhaustive]`。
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
# 改动 feature 门控、新增/移动带 cfg 的类型或测试时追加（6 种组合全绿才算完）：
for f in "" control openai tools "openai,control,tools"; do
  cargo test --no-default-features ${f:+--features $f} --no-run
done
# 改动 tools feature 或 tools 模块门控时追加：
cargo check --target wasm32-unknown-unknown --lib --no-default-features --features tools
```

- 同一套门由 `.github/workflows/ci.yml` 在 push / PR 上自动执行（fmt / test / clippy / wasm / MSRV 1.88）；本地绿了不等于 CI 绿，CI 红必须修到绿再推。macOS 任务为信号不作阻塞门（GitHub hosted runner 容量问题与代码无关）。
- 改指南或技能：`.agents/skills/ratom-*/references/` 与对应指南保持同步，重新生成其目录索引，并确认技能校验通过（`ok=true`、`issues=0`）。
- 改公开 API / 文案 / 默认值 / 事件顺序：按序同步 `src/` → 测试 → `DESIGN.md` → `docs/USAGE.md`/`TOOL_GUIDE.md`/`HOOK_GUIDE.md` → `.agents/skills/ratom-*/references/` → `examples/`，README 首屏文案有涉及再同步 README，缺一即失败；涉及参考工具集或三处内核扩展时同时更新 `DESIGN-TOOLS.md`。
- README 文风铁则：README 是高星开源项目式的首屏（定义句 + badge + 链接行 + 演示 + 特色清单 + 一段上手代码 + 短节指针），完整参考表一律放 `docs/USAGE.md`；全文陈述句，直接明白，只陈述能力与事实；NEVER 使用修辞性对比句、口号、卖弄措辞；项目定义句「追求极致速度与性能、开箱即用的轻量化 Agent Harness」（英文 "A lightweight Agent Harness built for maximum speed and performance, ready to use out of the box"）与八条特色清单 MUST 逐字照抄用户定稿，NEVER 加粗改写、NEVER 追加佐证句或技术细节（用户给的是成品，不是素材）；README NEVER 写入不存在的能力（多 Agent 已移除，不得出现）；README 内示例输出 MUST 与 CLI/源码实际输出逐字一致。
- 真实端点验证仅在显式设置 `RATOM_BASE_URL` 时执行（`cargo test --test live`、`cargo test --features tools --test live_multi_agent`、示例），NEVER 写入默认测试。多 Agent / 问人 / 取消这类跨进程行为 MUST 由 live 测试覆盖，不得只用 mock 单测宣称可用。
- live 测试文件 MUST 按它用到的能力做文件级 / 单项 feature 门控（`tests/live_multi_agent.rs` 整体 `#![cfg(feature = "control")]`，`ask_user` 那项再加 `#[cfg(feature = "tools")]`）：否则在 `--no-default-features` 的 feature 组合下 `--all-targets` 编译失败。
- 测试 NEVER 依赖子进程吞吐或并发时序：截断/上限类断言 MUST 直接喂内存 reader（如 `read_capped(Some(&payload[..]))`）。端到端 shell 测试的 `timeout` MUST 显式设为秒级（15s 量级），出现「吃满 timeout 值」的耗时必须当成 bug 追，不得调大上限掩盖。

## 8. 发布物与分发

- 包内文件路径与依赖只有唯一真相源：`Cargo.toml` 的 `[package.metadata.deb]`（`assets`、`depends`）。`scripts/pack_deb.py` MUST 读它，NEVER 另写一份路径或依赖清单。
- 改 `pack_deb.py`、deb 元数据或 `.github/workflows/apt.yml` 后，MUST 用容器真装验证：`docker run --rm -v /tmp/probe.sh:/p.sh ubuntu:22.04 /bin/bash /p.sh`，脚本里 `apt-get update` + `apt-get install ratom` + 跑一次 `ratom`。`dpkg-deb -c/-f` 与 CI 里的静态校验 NEVER 当作「可安装」的证据——`data.tar` 缺目录条目这类缺陷只有真装才暴露。
- APT 源为 GPG 签名源（`InRelease` + `Release.gpg`，公钥在仓库根 `apt-key.gpg` 与源的 `/ratom-archive-keyring.gpg`）。签名密钥指纹 `1367 27E2 ADEE 3C02 BAC2 C312 69BE 6F82 E1C9 AE21`，私钥只存于仓库 Secret `GPG_PRIVATE_KEY`，不落仓库、不落日志。轮换时同步三处：`apt-key.gpg`、`apt.yml` 的 `GPG_KEY_ID`、README / README.zh-CN 的指纹段。
- 用户的安装入口是 `scripts/pack_repo_config.py` 产出的 `ratom-archive.deb`（公钥 + `signed-by` 源条目），URL 固定为源的 `/ratom-archive.deb`。它的版本号独立于 crate 版本，改内容时才进位。README 里 MUST 以「装一次配置包 → 之后 `apt install ratom`」为主路径，手动 dearmor 那一套只作备选。
- 发布新版本后，Homebrew tap（`DotNetAge/homebrew-ratom`）用 `python3 scripts/bump.py <tag>` 重算校验和；Linux 产物重建后要重跑 `apt.yml` 刷新 gh-pages，否则源里的 deb 与 Release 校验和会与 Release 页不一致。

## 9. 任务路由

| 改动对象 | 先读 |
|---|---|
| 内核 / 类型 / 协议 / 传输 / WASM | `DESIGN.md` |
| 应用 / 模型配置 / 事件 / 问人与重起 / 会话 | `docs/USAGE.md`、`.agents/skills/ratom-usage/SKILL.md` |
| 工具 / 自定义执行器 / Bash | `TOOL_GUIDE.md`、`.agents/skills/ratom-tool-dev/SKILL.md` |
| 钩子 | `HOOK_GUIDE.md`、`.agents/skills/ratom-hook-dev/SKILL.md` |
| CLI | `CLI.md`、`src/bin/ratom.rs` |
| 参考工具集（`read`/`grep`/`task_write`/`ask_user` 等 10 个：9 个新增 + `bash`） | `DESIGN-TOOLS.md`、`TOOL_GUIDE.md` |
