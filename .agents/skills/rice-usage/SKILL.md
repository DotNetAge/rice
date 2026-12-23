---
name: rice-usage
description: >
  rice 库使用指南：用 Agent::ask / Agent::resume 发起运行、配置模型与工具、
  处理事件流与 Outcome 三态、挂起恢复、取消、Registry 控制平面与 SubAgent 派发。
  当使用 rice 开发 Agent 应用、接入 OpenAI 兼容端点、处理流式事件或排查
  Agent 运行结果时使用；触发词：rice、Agent::ask、Agent::resume、Outcome、
  挂起恢复、事件回调、Registry、SubAgent、Bash 工具、rice。
metadata:
  name_zh: Rice 应用
  version: "1.0.0"
  author: Ray
---

# Rice 应用指南

`rice` 是消费式 builder 的最小 Agent Harness 库：`Agent::ask(...).tool(...).run().await` 完成多轮思考-工具循环，终局为 `Outcome` 三态（Answer / Suspended / Aborted）。

完整调用面、事件表、协议细节与示例输出见 [references/usage-guide.md](references/usage-guide.md)；本文覆盖常规任务所需的决策与模板。

## 何时使用

- 在 Rust 项目中引入 `rice`，实现 Agent 对话、工具循环或流式输出
- 配置模型端点、环境变量、自定义 `OpenAi` 或自定义 `Llm`
- 处理 `Outcome`、错误、事件顺序、取消与 `Registry` 状态
- 接入或排查 SubAgent 派发

工具实现改用 `rice-tool-dev` 技能；钩子实现改用 `rice-hook-dev` 技能。

## 核心决策路由

### 1. 引入与最小运行

```toml
[dependencies]
rice = { path = "../rice" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
serde_json = "1"
async-trait = "0.1"
futures = "0.3"
```

```rust
use rice::{Agent, Bash, Outcome};

let out = Agent::ask("当前目录下有哪些文件？")
    .system("你是简洁的助手；需要查看文件时使用 bash 工具。")
    .tool(Bash::new())
    .run()
    .await?;

match out {
    Outcome::Answer { text, usage, .. } => println!("{text}\n{usage:?}"),
    Outcome::Suspended { request, .. } => println!("挂起: {request:?}"),
    Outcome::Aborted { reason, .. } => println!("中止: {reason}"),
}
```

### 2. 选入口

| 场景 | 入口 |
|---|---|
| 新问题 | `Agent::ask(question)` |
| 挂起恢复 / 已有上下文续跑 | `Agent::resume(messages)`，不追加用户消息 |
| 多轮新问题 | `Agent::ask(新问题).history(上一轮 messages.iter().cloned())` |

`history` 是前置拼接，多次调用 `.history(a).history(b)` 得到 `b` 在前、`a` 在后；一次传入完整历史。上一轮 `messages` 已含 `system` 时不要再次 `.system()`。

### 3. 配置模型

| 配置 | 默认值 | 覆盖 |
|---|---|---|
| 端点 | `http://localhost:11434/v1` | `.base_url()` 或 `RICE_BASE_URL` |
| 模型 | `minicpm-v4.6:latest` | `.model()` 或 `RICE_MODEL` |
| 密钥 | `ollama` | `.api_key()` 或 `RICE_API_KEY` |
| 温度 | `0.7` | `.temperature()` |
| 单次请求超时 | `600s` | `.timeout()` |
| 最大轮数 | `30` | `.max_iterations()` |
| 思考模式 | 开启 | `.thinking()` |

优先级 builder > 环境变量 > 默认值；环境变量空串视为未设置。`timeout` 只作用于单次模型请求。

注入 `OpenAi` 时的两个坑：

- 模型名取 Agent 的 `ChatRequest.model`（`.model()` / 环境变量 / 默认值），`OpenAi::new` 的模型参数仅兜底。
- `enable_thinking` 由 `OpenAi` 实例自己的 `.thinking(...)` 决定，Agent 上的 `.thinking(false)` 不改写已注入的 `OpenAi`。

自定义 `Llm` 离线替换模型：

```rust
use futures::stream;
use rice::{async_trait, ChatRequest, Chunk, Llm, LlmError, LlmStream, RunCx};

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
- 内置 `Bash`：名称 `bash`，参数 `command`，工作目录继承当前进程，单条命令超时 `120s`，输出上限 `262144` 字节，Unix 下超时/取消杀进程组，非零退出码返回 `命令退出码 <code>` 并在其后附完整输出；WASM 不提供。
- 未注册工具回传 `rice: 未注册工具 "<name>"`；非法 JSON 参数不调用工具，回传 `工具执行失败: 参数解析失败: <原因>`；空参数按 `{}`。

### 6. 事件

`.on_event(f)` 只保留一个回调，重复调用会覆盖；回调同步执行，不要阻塞。14 种事件（13 种对齐 goagent + 1 种 rice 扩展）：

`thinking_delta`、`content_delta`、`tool_use_delta`、`thinking_done`、`token_usage`、`loop_end`、`tool_exec_start`、`tool_exec_end`、`message_appended`、`messages_snapshot`、`suspend`、`final_answer`、`stop`、`complete`。

正常轮次顺序：`message_appended`（起始上下文，每条一次）→ 流式增量 → `thinking_done` → `token_usage` → `message_appended`（assistant）→ `stop(tool_loop)` → 每个工具 `tool_exec_start`/`tool_exec_end`/`message_appended` → `loop_end` → `messages_snapshot`。最终轮：流式增量 → `thinking_done` → `token_usage` → `message_appended`（assistant）→ `final_answer` → `complete` → `stop(finished)`。

### 6.1 会话持久化

- 落盘只订阅 `message_appended`（append-only，每条一行 JSON）；不要每轮重写 `messages_snapshot`。
- 恢复：读回 JSON 行 → `.history(loaded)`。历史首条是 `system` 时不要再 `.system(...)`，否则上下文出现两条 system。
- 落盘清空 `reasoning`（或全局设 `.echo_reasoning(false)`），否则严格端点拒绝回传的 `reasoning_content`。
- `Err` 路径（取消 / 断网 / 轮数耗尽）没有 `messages` 载荷，上下文只能从 `complete` 事件取，不能只看 `run()` 返回值。
- 重放 `message_appended` 必须与 `Outcome::messages()` 逐条相等；完整示例见 `examples/session.rs`。

挂起路径：`stop(tool_loop)` → `tool_exec_start` → `messages_snapshot` → `suspend` → `complete` → `stop(suspended)`；不发 `tool_exec_end` 与 `loop_end`。错误/中止/轮数耗尽：`complete` → `abort` 钩子（LIFO，无事件）→ `stop(error|max_iterations|finished)`。

### 7. 终局与错误

| 终局 | 触发 | `stop()` |
|---|---|---|
| `Outcome::Answer` | 无工具调用，产出最终文本 | `Finished` |
| `Outcome::Suspended` | 工具返回 `ToolOutcome::Suspend` | `Suspended` |
| `Outcome::Aborted` | 钩子返回 `HookResult::Abort` | `Finished`（不是 Error） |

辅助方法：`answer()`、`messages()`、`usage()`、`run_id()`、`suspended()`。`Error` 变体：`MaxIterations`、`Cancelled`、`HookFailed(String)`、`Llm(LlmError)`、`Config(String)`、`State(String)`。

工具返回 `Err` 只产生 `工具执行失败: <e>` 工具消息，循环继续，不会让 `run()` 返回 `Err`；模型持续失败直到轮数耗尽才得到 `Error::MaxIterations`。

### 8. 挂起与恢复

工具挂起后返回 `Outcome::Suspended { request, messages, .. }`；`request.tool_call_id` 由内核回填。恢复必须补对应 `tool` 消息（`TransferMoney` 是返回 `Suspend` 的工具）：

```rust
let mut history = messages.to_vec();
history.push(Message::tool(&request.tool_call_id, "已授权"));
let done = Agent::resume(history).tool(TransferMoney).run().await?;
```

- 内核不会在恢复时自动重跑挂起的工具；宿主批准后自行执行动作，把结果写入 `tool` 消息。
- 同一 assistant 消息多个工具调用时串行执行，遇到第一个挂起立即返回；后续调用未执行且没有 `tool` 结果。宿主不用补：每次请求前内核会规范化配对（缺结果补 `工具调用未执行: 会话在结果返回前中断`、误位结果归拢到所属 assistant 之后、无出处 `tool` 消息丢弃），否则 DeepSeek 一类严格端点整轮 400。
- 挂起在 `Registry` 中结算为 `Completed`；恢复用新 `run_id`、相同 `task_id` 关联。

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
    Err(rice::Error::Cancelled) => println!("已取消"),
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
    .task_id("task-1")
    .run()
    .await?;
handle.done().await;
println!("{:?}", handle.status());
registry.unregister("run-1");
```

- 内核在 `run()` 开始时接管：预登记 `Pending` → `Running`；未登记则自动新建并进入 `Running`。未注入 `registry` 时纯本地运行。
- 结算：取消优先 → `Cancelled`；否则错误 → `Failed`；否则 `Completed`（含 `Answer`、`Aborted`、`Suspended`）。
- 终态条目保留且 ID 不可复用，同 ID 再跑返回 `Error::State`；宿主负责 `unregister`。
- `register` 同 ID 非终态幂等；终态报错。`fail(id, reason)` / `complete(id, result)` 只对 `Pending` 生效。
- `by_task(task_id)`：进行中优先，其次取最近启动/最近结束；未设 `task_id` 的实例以自身 `run_id` 作为任务 ID。

### 11. SubAgent

`SubAgent::new(dispatcher)` 提供工具 `subagent`（参数 `agent_name`、`task` 必填，`session_id` 可选）。`SubAgentDispatcher::submit(cx, req)` 同步返回 `SubAgentReceipt`：

- `SubAgentReceipt::accepted(task_id, session_id, title)`：回传模型 `子任务已受理并开始运行。跟踪句柄：<task_id>。请用收集工具等待该句柄的结果，不要重复派发。`
- `SubAgentReceipt::rejected(reason)` 与参数错误通过 `ToolOutcome::Done` 文本回传（`ToolExecEnd.success` 仍为 `true`）：`派发被拒绝：...`、`派发失败：...`。
- 子任务生命周期由宿主管理；父 Agent 取消不会自动传播给子 Agent。

### 12. 易忽略细节

1. 重复 `.on_event` 只生效最后一个；多路消费在单个闭包内分发。
2. `AfterLLM` 的 `Append` 在无工具调用轮次不会发送给模型。
3. 多轮续聊时上一轮 `messages` 已含 `system`，不要再次 `.system()`。
4. 工具输出会进入上下文并在每轮重发，由工具自己截断。

## 参考与验证

- 完整调用面、事件表、错误文案、模型协议、SubAgent 与示例输出：`references/usage-guide.md`
- 项目示例：`examples/usage_guide.rs`、`examples/stream.rs`、`examples/custom_tool.rs`、`examples/subagent.rs`
- 改动后验证：`cargo test`；真实端点运行 `cargo run --example usage_guide`

## 纪律边界

- 禁止改写、删除、重排已有消息；库只允许在尾部追加（钩子 `Append`）或由宿主补 `tool` 消息。
- 禁止在挂起恢复时跳过 `Message::tool(&request.tool_call_id, ...)`，否则模型看到不完整的工具调用序列。
- 禁止把 `Outcome::Aborted`、工具 `Err`、`Outcome::Suspended` 误判为运行错误；`run()` 返回 `Result<Outcome, Failure>`，按三态与 `Failure::error()` 匹配处理。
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
| 挂起恢复无进展 | 未补对应 `tool_call_id` 的 `tool` 消息 | 追加 `Message::tool(&request.tool_call_id, decision)` 后 `Agent::resume` |
| 取消后拿不到 `Outcome` | 取消是 `Err(Error::Cancelled)` | 匹配 `Err` 分支，不按 `Outcome` 处理 |
| `Error::State` 生命周期已结束 | `Registry` 复用终态 ID | 生成新 `run_id`，旧条目 `unregister` |
| 运行失败后会话丢了 | 只处理了 `Ok` 分支 | 用 `Err(Failure)` 的 `failure.messages()` 落盘；配置阶段失败时它为空 |
| 依赖太重 / 只想用循环内核 | 默认 feature 全开 | `default-features = false` 后按需开 `openai` / `control` / `subagent` |
