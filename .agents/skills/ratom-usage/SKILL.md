---
name: ratom-usage
description: >
  ratom 库使用指南：用 Agent::ask / Agent::resume 发起运行、配置模型与工具、
  处理事件流与 Outcome 两态、停下来问人后重起、取消、Registry 控制平面与多 Agent 登记。
  当使用 ratom 开发 Agent 应用、接入 OpenAI 兼容端点、处理流式事件或排查
  Agent 运行结果时使用；触发词：ratom、Agent::ask、Agent::resume、Outcome、
  问人与重起、事件回调、Registry、多 Agent、Bash 工具、ratom。
metadata:
  name_zh: Ratom 应用
  version: "1.0.0"
  author: Ray
---

# Ratom 应用指南

`ratom` 是消费式 builder 的最小 Agent Harness 库：`Agent::ask(...).tool(...).run().await` 完成多轮思考-工具循环，终局为 `Outcome` 两态（`Answer` / `Stopped`）。

完整调用面、事件表、协议细节与示例输出见 [references/usage-guide.md](references/usage-guide.md)；本文覆盖常规任务所需的决策与模板。

参考工具集与技能机制已落地：native 下 `Preset::Full` 自动按 `.agents/skills` → `~/.agents/skills` 发现技能（宿主可注入覆盖），`mcp` 只解析 `.agents/mcp.json` → `~/.agents/mcp.json` 清单，客户端运行时归生态包。派发与多 Agent 编排不在本库，见 `DESIGN.md` §九。

## 何时使用

- 在 Rust 项目中引入 `ratom`，实现 Agent 对话、工具循环或流式输出
- 配置模型端点、环境变量、自定义 `OpenAi` 或自定义 `Llm`
- 处理 `Outcome`、错误、事件顺序、取消与 `Registry` 状态
- 并行跑多个 Agent 实例：各自的 `Session` + 共用的 `Registry` 登记与查询

工具实现改用 `ratom-tool-dev` 技能；钩子实现改用 `ratom-hook-dev` 技能。

## 核心决策路由

### 1. 引入与最小运行

```toml
[dependencies]
ratom = { path = "../ratom" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
serde_json = "1"
async-trait = "0.1"
futures = "0.3"
```

```rust
use ratom::{Agent, Bash, Outcome};

let out = Agent::ask("当前目录下有哪些文件？")
    .system("你是简洁的助手；需要查看文件时使用 bash 工具。")
    .tool(Bash::new())
    .run()
    .await?;

match out {
    Outcome::Answer { text, usage, .. } => println!("{text}\n{usage:?}"),
    Outcome::Stopped { request, detail, .. } => match (request, detail) {
        (Some(req), _) => println!("需要人回答: {req:?}"),
        (None, Some(reason)) => println!("中止: {reason}"),
        (None, None) => println!("已停止"),
    },
}
```

### 2. 选入口

| 场景 | 入口 |
|---|---|
| 新问题 | `Agent::ask(question)` |
| 补答复后重起 / 已有上下文续跑 | `Agent::resume(messages)`，不追加用户消息 |
| 多轮新问题 | `Agent::ask(新问题).history(上一轮 messages.iter().cloned())` |

`history` 是前置拼接，多次调用 `.history(a).history(b)` 得到 `b` 在前、`a` 在后；一次传入完整历史。上一轮 `messages` 已含 `system` 时不要再次 `.system()`。

### 3. 配置模型

| 配置 | 默认值 | 覆盖 |
|---|---|---|
| 端点 | `http://localhost:11434/v1` | `.base_url()` 或 `RATOM_BASE_URL` |
| 模型 | `minicpm-v4.6:latest` | `.model()` 或 `RATOM_MODEL` |
| 密钥 | `ollama` | `.api_key()` 或 `RATOM_API_KEY` |
| 温度 | `0.7` | `.temperature()` |
| 单次请求超时 | `600s` | `.timeout()` |
| 最大轮数 | `30` | `.max_iterations()` |
| 思考模式 | 开启 | `.thinking()` |
| 采样/生成参数（`max_tokens`/`top_p`/`top_k`/`seed`/`stop`/`presence_penalty`/`frequency_penalty`） | 全部缺省，wire 体省略 | `.params(ModelParams { .. })` 整体替换 |
| 端点专有/未类型化顶层键（如 Ollama `/v1` 的 `reasoning_effort`、原生 `/api/chat` 的 `think`） | `extra` 为空 map，不发任何键 | `ModelParams.extra: BTreeMap<String, serde_json::Value>`，平铺进请求体 |

优先级 builder > 环境变量 > 默认值；环境变量空串视为未设置。`timeout` 只作用于单次模型请求。

`ModelParams` 是聚合结构（`Default` 可用，七个采样字段为 `Option` 或空 `Vec`）：`None` / 空 `stop` 在线格式中整键省略，保证严格 OpenAI 端点不会因未知字段 400；`top_k` 是厂商扩展（官方 OpenAI 无此字段），确认端点支持再设；`top_p`/`presence_penalty`/`frequency_penalty` 为非有限浮点（NaN/Inf）时在发送前本地报 `LlmError::Protocol`，库不做端点范围裁剪。参数只挂在 `ChatRequest.params` 上，内置 `OpenAi` 从 `req.params` 取。`extra` 是「不用 `serde_json::Value` 当万能载荷」的唯一窄口径例外（`AGENTS.md` §2、`DESIGN.md` 决策 17）：仅透传端点专有顶层未知键，`#[serde(flatten)]` 平铺、默认空 map 与旧请求体逐键等价；14 个保留键（与 `WireRequest` 字段一一对应，含 `enable_thinking`/`max_tokens` 等）和空键由 `validate_extra` 发送前本地拒绝。示例见 `examples/model_params.rs`。

CLI（`src/bin/ratom.rs`）专属环境变量，库本身不读取：`RATOM_THINKING=0/false/off` 关闭思考（线格式为**省略** `enable_thinking`，其余取值保持默认开启；**不写任何厂商键**）；`RATOM_MAX_TOKENS=<正整数>` 限长（非法/空/0/负数/小数/溢出视为未设置）；`RATOM_EXTRA_JSON='{"reasoning_effort":"none"}'` 透传端点专有/未类型化顶层键（必须是非空 JSON 对象；非法 JSON/非对象/空对象/保留键一律 exit 1 并给中英双语指引，不静默忽略）。注意通道差异（2026-12-26 Ollama 0.40.25 真图实测）：`/v1/chat/completions` 上 `RATOM_THINKING=0`、`enable_thinking:false`、顶层 `think:false` 都未清空 reasoning（`think` 是原生 `/api/chat` 的键）；该 `/v1` 端点实测有效的是 `reasoning_effort:"none"`，经 `RATOM_EXTRA_JSON` 发送后 reasoning=0。详见 `CLI.md`「端点专有键与思考开关」。CLI 另支持可重复的 `-i/--image <path>` 与 `-f/--file <path>`（仅 UTF-8 文本，正文上限 25000 字符，超限头尾截断），`--` 后全为问题文本，未识别参数仍按旧规则拼成问题；详见 `CLI.md`。

注入 `OpenAi` 时的两个坑：

- 模型名取 Agent 的 `ChatRequest.model`（`.model()` / 环境变量 / 默认值），`OpenAi::new` 的模型参数仅兜底。
- `enable_thinking` 由 `OpenAi` 实例自己的 `.thinking(...)` 决定，Agent 上的 `.thinking(false)` 不改写已注入的 `OpenAi`。注意这是 `thinking` 字段的历史割裂；新增的 `ModelParams` 不沿用该模式，始终从 `ChatRequest.params` 读取。

自定义 `Llm` 离线替换模型：

```rust
use futures::stream;
use ratom::{async_trait, ChatRequest, Chunk, Llm, LlmError, LlmStream, RunCx};

struct FixedLlm;

#[async_trait]
impl Llm for FixedLlm {
    async fn stream(&self, _cx: &RunCx, _req: ChatRequest) -> Result<LlmStream, LlmError> {
        let chunks = vec![
            Chunk::Content("固定回复".into()),
            Chunk::Done { finish_reason: "stop".into(), usage: None },
        ];
        Ok(Box::pin(stream::iter(chunks.into_iter().map(Ok))))
    }
}
```

内核只走流式路径，自定义 `Llm` 必须产出 `Chunk::Done`。

### 4. 消息构造顺序

`run()` 固定按 `system?` → `history` → `question`（仅 `ask`）→ 图片并入末尾 user 消息 生成上下文。

- `Message::system / user / tool(call_id, text)` 构造；`message.text()` 拼接文本。
- `.image(path)` 在 `run()` 时读本地文件转 base64，按扩展名推断 MIME（png/webp/gif/bmp，其余 jpeg），失败返回 `Error::Config`。WASM 不能读本地路径，直接构造带 `Part::Image` 的 `Message`。
- 末尾不是 user 消息（`resume` 且历史以 assistant/tool 结尾）时另起一条只含图片的 user 消息，NEVER 挂到 assistant/tool 上。

### 5. 工具接入

- `.tool(tool)` 可重复调用，进入内置 `Toolbox`；重名后注册覆盖先注册；`specs()` 按名称排序。
- `.executor(custom)` 完全替代内置 `Toolbox`，此时 `.tool()` 注册的工具被忽略；自定义执行器必须自己返回 `tools()` 定义并分发 `execute()`。
- 内置 `Bash`：名称 `bash`，参数 `command`（必填；可选 `timeout` / `working_dir` / `justification` / `prefix_rule`），工作目录继承当前进程，单条命令超时 `120s`（可由 per-call `timeout` 覆盖，上限 `300s`），输出上限 `262144` 字节，Unix 下超时/取消杀进程组，非零退出码返回首行 `命令退出码 <code>` 并附完整输出，再追加原因与下一步；WASM 不提供 `Bash`（`tools` 模块仍存在，`tools::error` 跨平台）。
- 参考工具集（`features = ["tools"]`）：`ratom::tools::Toolkit` 一次装配预设（`Minimal` = `bash`+`read`/`write`/`edit`；`Standard` = 加 `ls`/`grep`/`glob`；`Full` = 加 `task_write`/`task_list`/`ask_user`），依赖经 `.file_state(...)` / `.policy(...)` / `.tasks(...)` 以 `Arc<dyn Trait>` 键注入；`task_write`/`task_list` 共享注入的 `TaskStore`（未注入返回 `missing_context` 引导错误），`ask_user` 返回 `ToolResult::needs_input` 并在 `details.questions` 带归一化问题列表；`read` 读图需 `.with_image_reading(true)`；`skill`（内核 `src/skill.rs`，`SkillRegistry` + `SkillTool`）在 native 下默认由 `FsSkillRegistry` 按 `.agents/skills` → `~/.agents/skills` 发现（项目覆盖用户），`Toolkit` 用 `.skills(...)` 注入自定义实现即覆盖，`Preset::Full` 自动启用；`ratom::mcp::discover` 只读 `.agents/mcp.json` → `~/.agents/mcp.json` 清单，`McpToolProvider` 供生态包产出 `ToolExecutor`。
- 未注册工具回传 `ratom: 未注册工具 "<name>"`；非法 JSON 参数不调用工具，回传 `工具执行失败: 参数解析失败: <原因>`；空参数按 `{}`。

### 6. 事件

`.on_event(f)` 只保留一个回调，重复调用会覆盖；回调同步执行，不要阻塞。13 种事件：

`thinking_delta`、`content_delta`、`tool_use_delta`、`thinking_done`、`token_usage`、`loop_end`、`tool_exec_start`、`tool_exec_end`、`message_appended`、`needs_input`、`final_answer`、`stop`、`complete`。事件只做本次事务的动态流：起始历史不广播，没有全量快照事件。

正常轮次顺序：流式增量 → `thinking_done` → `token_usage` → `message_appended`（assistant）→ `stop(tool_loop)` → 每个工具 `tool_exec_start`/`tool_exec_end`/`message_appended` → `loop_end`。连续只读工具可并发执行，但上述事件仍按原始调用顺序发出；工具返回图片时在最后一条 `message_appended(tool)` 之后追加一条 user 图片消息的 `message_appended`。最终轮：流式增量 → `thinking_done` → `token_usage` → `message_appended`（assistant）→ `final_answer` → `complete` → `stop(finished)`。

### 6.1 会话持久化

- 落盘实现 `Session`（`append` / `get`）；`message_appended` 只是通知，不得当作提交信号，也不得用 `on_event` 做持久化。
- 恢复：`run_with(&mut session)` 直接接着会话跑；一次性场景可用 `.history(loaded)`。历史首条是 `system` 时不要再 `.system(...)`，否则上下文出现两条 system。
- 落盘清空 `reasoning`（或全局设 `.echo_reasoning(false)`），否则严格端点拒绝回传的 `reasoning_content`。
- `Err` 返回的是 `Failure`，上下文在 `Failure::messages()`；与 `complete` 事件同一份快照。
- `system` 不入会话（每轮由宿主重建），会话里只有 user / assistant / tool。完整示例见 `examples/session.rs` 与 `tests/session_persistence.rs`。

问人路径：`stop(tool_loop)` → `tool_exec_start` → `needs_input` → `complete` → `stop(needs_input)`；不发 `tool_exec_end` 与 `loop_end`。错误/中止/轮数耗尽：`complete` → `abort` 钩子（LIFO，无事件）→ `stop(error|max_iterations|finished)`。

### 7. 终局与错误

| 终局 | 触发 | `stop()` |
|---|---|---|
| `Outcome::Answer` | 无工具调用，产出最终文本 | `Finished` |
| `Outcome::Stopped{reason: NeedsInput}` | 工具返回 `ToolResult::needs_input` | `NeedsInput` |
| `Outcome::Stopped{reason: HookAbort}` | 钩子返回 `HookResult::Abort` | `HookAbort` |

辅助方法：`answer()`、`messages()`、`usage()`、`run_id()`、`stop()`、`request()`、`detail()`。`Error` 变体：`MaxIterations`、`Cancelled`、`HookFailed(String)`、`Llm(LlmError)`、`Config(String)`、`State(String)`。

工具返回 `Err` 只产生 `工具执行失败: <e>` 工具消息，循环继续，不会让 `run()` 返回 `Err`；模型持续失败直到轮数耗尽才得到 `Error::MaxIterations`。

### 8. 停下来问人

工具返回 `ToolResult::needs_input` 后，本次运行正常收尾为 `Outcome::Stopped { reason: NeedsInput, request: Some(req), .. }`；`request.tool_call_id` 由内核回填，那一轮不提交。宿主补答复后重起（`TransferMoney` 是要求授权的工具）：

```rust
let reply = ExternalReply::approve();          // 取消 / 拒绝用 deny(reason)
let mut history = out.messages().to_vec();
history.push(Message::tool(&request.tool_call_id, reply.as_tool_text()));
let done = Agent::resume(history).tool(TransferMoney).run_with(&mut session).await?;
```

- 没有「恢复」接口，也没有 pending 队列：停 → 补一条 `role=tool` 消息 → 重起。内核不会自动重跑那个工具；授权是重入式的，模型下一轮重调、policy 命中 `Allow` 才真执行。
- 同一 assistant 消息多个工具调用时串行执行，遇到第一个要求人回答的调用立即收尾；后续调用未执行且没有 `tool` 结果。宿主不用补：每次请求前内核会规范化配对（缺结果补 `工具调用未执行: 会话在结果返回前中断`、误位结果归拢到所属 assistant 之后、无出处 `tool` 消息丢弃），否则 DeepSeek 一类严格端点整轮 400。
- 问人在 `Registry` 中结算为 `Completed`；重起用新 `run_id`，同一条线索由宿主传下去的同一个 `Session` 串起来。

### 9. 取消

```rust
let cancel = Cancel::new();
let token = cancel.clone();
let handle = tokio::spawn(async move {
    Agent::ask("...").cancel(token).run().await
});
cancel.cancel();
match handle.await? {
    Ok(out) => println!("{:?}", out.stop()),
    Err(ratom::Error::Cancelled) => println!("已取消"),
    Err(e) => println!("{e}"),
}
```

- 取消返回 `Err(Error::Cancelled)`，不是 `Outcome`；事件以 `complete` + `stop(error)` 收尾，`abort` 钩子收到 `AbortReason::Error("运行已取消")`。
- 运行前已取消不调用模型；流式与工具执行中取消立即生效，工具 future 被丢弃；工具应协作检查 `cx.is_cancelled()` 或与 `cx.cancelled()` 竞速。
- `RunHandle::cancel()` 对 `Running` 触发取消令牌并结算 `Cancelled`；对 `Pending` 置为 `Failed` 且 `reason="cancelled"`；终态无操作。

### 10. Registry 控制平面

```rust
let registry = Registry::new();
let handle = registry.register("run-1")?; // Pending
let out = Agent::ask("...")
    .registry(registry.clone())
    .run_id("run-1")
    .run()
    .await?;
handle.done().await;
println!("{:?}", handle.status());
registry.unregister("run-1");
```

- 内核在 `run()` 开始时接管：预登记 `Pending` → `Running`；未登记则自动新建并进入 `Running`。未注入 `registry` 时纯本地运行。
- 结算：取消优先 → `Cancelled`；否则错误 → `Failed`；否则 `Completed`（含 `Answer` 与 `Stopped`）。
- 终态条目保留且 ID 不可复用，同 ID 再跑返回 `Error::State`；宿主负责 `unregister`。
- `register` 同 ID 非终态幂等；终态报错。`fail(id, reason)` / `complete(id, result)` 只对 `Pending` 生效。

### 11. 多 Agent：只用 Registry

内核没有「子代理」，也没有 `subagent` / `collect_results` 工具。并行跑多个实例只要三件事：

```rust
let reg = Registry::new();
reg.register("job-0")?;                                   // 可选：不登记也能跑
let reg2 = reg.clone();
tokio::spawn(async move {
    let out = Agent::ask("...")
        .registry(reg2.clone())          // builder 全部在 run_with 之前
        .run_id("job-0")
        .run_with(&mut session)
        .await;
    reg2.unregister("job-0");
});
for h in reg.list() { println!("{} {:?}", h.id(), h.status()); }
```

- 每个实例配自己的 `Session`；`Registry` 只回答「有哪些实例在跑、状态如何、能不能取消」。终态由内核自己结算，宿主不替它结算（`Registry::complete/fail` 只对 `Pending` 生效）。
- 树状派发、职责驱动编排都由应用层自己实现（一个 `Tool` + 自己的句柄表）。见 `DESIGN.md` §九。

### 12. 易忽略细节

1. 重复 `.on_event` 只生效最后一个；多路消费在单个闭包内分发。
2. `AfterLLM` 的 `Append` 在无工具调用轮次不会发送给模型。
3. 多轮续聊时上一轮 `messages` 已含 `system`，不要再次 `.system()`。
4. 工具输出会进入上下文并在每轮重发，由工具自己截断；内核再对单条结果做 25000 字符头尾保留兜底（内置工具预算 20000 低于它）。

## 参考与验证

- 完整调用面、事件表、错误文案、模型协议与示例输出：`references/usage-guide.md`
- 项目示例：`examples/usage_guide.rs`、`examples/model_params.rs`、`examples/stream.rs`、`examples/custom_tool.rs`
- 改动后验证：`cargo test`；真实端点运行 `cargo run --example usage_guide` 或 `cargo run --example model_params`

## 纪律边界

- 禁止改写、删除、重排已有消息；库只允许在尾部追加（钩子 `Append`）或由宿主补 `tool` 消息。
- 禁止在补答复重起时跳过 `Message::tool(&request.tool_call_id, ...)`，否则模型看到不完整的工具调用序列。
- 禁止把钩子 `Abort`、工具 `Err`、`Outcome::Stopped{NeedsInput}` 误判为运行错误；`run()` 返回 `Result<Outcome, Failure>`，按两态与 `Failure::error()` 匹配处理。
- 禁止在 `Err` 分支直接丢弃历史：`Failure::messages()` 就是中断时的完整上下文，落盘或续聊都靠它。
- 禁止在 `.executor(...)` 模式下依赖 `.tool(...)` 注册的工具。
- 禁止在事件回调中阻塞或执行长时间同步 IO；需要异步处理时发到 channel。
- 禁止在未核对源码的情况下引用默认值、错误文案或事件顺序；以 `src/` 与 `references/usage-guide.md` 为准。

### 失败模式（现象 → 原因 → 动作）

| 现象 | 原因 | 动作 |
|---|---|---|
| 模型看不到工具 | `.executor` 忽略 `.tool` 或 `tools()` 返回空 | 改用 `.tool()`，或让自定义执行器 `tools()` 返回完整 `ToolSpec` |
| 工具调用回传未注册 | 名称不一致或未注册 | 对齐 `Tool::name()`、`ToolSpec.name` 与执行器分发 |
| 运行返回 `MaxIterations` | 模型反复调工具未给最终答案 | 查 `messages` 与工具错误，修 schema/工具，必要时提高 `.max_iterations` |
| 补答复后重起无进展 | 未补对应 `tool_call_id` 的 `tool` 消息 | 追加 `Message::tool(&request.tool_call_id, decision)` 后 `Agent::resume` |
| 取消后拿不到 `Outcome` | 取消是 `Err(Error::Cancelled)` | 匹配 `Err` 分支，不按 `Outcome` 处理 |
| `Error::State` 生命周期已结束 | `Registry` 复用终态 ID | 生成新 `run_id`，旧条目 `unregister` |
| 运行失败后会话丢了 | 只处理了 `Ok` 分支 | 用 `Err(Failure)` 的 `failure.messages()` 落盘；配置阶段失败时它为空 |
| 依赖太重 / 只想用循环内核 | 默认 feature 全开 | `default-features = false` 后按需开 `openai` / `control` |
