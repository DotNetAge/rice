# rice 设计文档

最小化、可嵌入的 Agent Harness 库。单一 crate，Rust 原生重设计，与 goagent（Go）完全脱钩，只在**框架与功能级别**上对齐：goagent 有的能力，这里一样不少；goagent 没有的能力，这里也不加。

本文描述 rice 当前的设计：定位、调用面、公共类型、内核循环、事件序列、协议层、传输与 WASM 约束、模块边界与测试结构。goagent 的 `DESIGN.md`、`README.md` 及其 41 个测试函数是行为来源，对照关系见第三章；本文中的类型签名、事件顺序与文案均与源码一致。

## 一、定位与原则

三条原则按优先级排列，冲突时上位覆盖下位：

1. **简洁至上** — 调用面必须极简。常见用法三行以内；一切可选项有默认值、用消费式 builder 链式表达；不要求下游先学一套概念。
2. **单一职责** — 内核只做一件事：ReAct 循环编排（调模型 → 执行工具 → 回传结果 → 再思考）。会话存储、上下文压缩、RAG、沙箱、重试、并发调度、多 Provider 适配全部不做，留给宿主。
3. **最少可用、最简可用、最快可用** — 不为假设的未来需求加抽象；能用标准库 + 少量小依赖解决就不引入大框架；能静态排除的错误不放进运行时。

与 goagent 的关系：

- goagent 是**行为规格来源**，不是依赖、不是移植对象。
- 不沿用 Go 惯用法：没有 `Option` 函数、没有 `any` 载荷、没有全局单例、没有哨兵错误、没有 channel 生命周期管理。
- 传输只内置一种协议：OpenAI 兼容 HTTP SSE（覆盖 Ollama `/v1`、OpenAI、DeepSeek、Qwen、vLLM、OpenRouter 等）。不再拆出 gochat 式多 Provider 框架。
- 消息只有一种标准结构 `Message`，贯穿请求、流式累积、事件快照、宿主落盘、JS 边界。

非目标（明确不做，宿主需要时自行实现或注入）：

- 会话持久化、上下文压缩/滑动窗口、RAG 注入
- 沙箱与权限策略（挂起机制提供挂起点，策略在宿主）
- LLM 重试/退避（包装自定义 `Llm` 即可；tool 配对规范化已内建，见 5.2）
- 并发工具执行（对齐 goagent 当前串行语义）
- Anthropic 原生协议、非 OpenAI 兼容协议
- 内置会话/多 Agent 调度策略（只给 `subagent` 协议与工具）

## 二、调用面

### 2.1 最小用法

```rust
use rice::{Agent, Bash, Outcome};

let out = Agent::ask("当前目录下有哪些文件？")
    .tool(Bash::new())
    .run()
    .await?;

match out {
    Outcome::Answer { text, .. } => println!("{text}"),
    Outcome::Suspended { request, .. } => println!("需要外部输入: {request:?}"),
    Outcome::Aborted { reason, .. } => println!("中止: {reason}"),
}
```

零配置可运行：未设置模型相关方法时，内置 OpenAI 兼容客户端按环境变量取默认值（本机 Ollama 的 OpenAI 兼容端点），与 goagent 的零配置体验一致。

### 2.2 流式与事件

```rust
use rice::{Agent, Bash, Event};

let out = Agent::ask("查看当前目录，统计文件数量")
    .tool(Bash::new())
    .on_event(|ev| match ev {
        Event::ThinkingDelta(d) => print!("{d}"),
        Event::ContentDelta(d) => print!("{d}"),
        Event::ToolExecStart { name, args, .. } => println!("\n[tool] {name} {args}"),
        _ => {}
    })
    .run()
    .await?;
```

一个 `on_event` 闭包覆盖 goagent 的 EventBus + Callbacks 两套机制。需要异步消费（如转发 WebSocket）时在闭包里投递到宿主自己的 channel：

```rust
let (tx, mut rx) = futures::channel::mpsc::unbounded();
let out = Agent::ask("...").tool(Bash::new())
    .on_event(move |ev| { let _ = tx.unbounded_send(ev); })
    .run().await?;
// 宿主侧：tokio::spawn(async move { while let Some(ev) = rx.next().await { /* 广播 */ } });
```

回调在循环内同步触发：闭包必须快速返回，禁止在其中阻塞等待。慢消费不反压循环——事件要么被接收方立即处理，要么由接收方自行入队（与 goagent 的 `cancel()` + 宿主队列语义一致）。

### 2.3 自定义工具

```rust
use async_trait::async_trait;
use serde_json::{json, Value};
use rice::{BoxError, RunCx, Tool, ToolOutcome};

struct Weather;

#[async_trait]
impl Tool for Weather {
    fn name(&self) -> &str { "weather" }
    fn description(&self) -> &str { "查询指定城市天气" }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "city": { "type": "string", "description": "城市名" } },
            "required": ["city"]
        })
    }
    async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolOutcome, BoxError> {
        let city = args["city"].as_str().unwrap_or("");
        Ok(ToolOutcome::Done(format!("{city}：晴，22℃")))
    }
}
```

crate 根部重导出 `async_trait`，下游不必单独添加该依赖。

### 2.4 循环钩子

```rust
use async_trait::async_trait;
use rice::{BeforeLlm, HookResult, LoopHook, RunCx};

struct Budget { max: usize }

#[async_trait]
impl LoopHook for Budget {
    fn priority(&self) -> i32 { 10 }
    async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
        if input.iteration >= self.max {
            HookResult::Abort("预算耗尽".into())
        } else {
            HookResult::Continue
        }
    }
    // after_llm / abort 有默认实现，不关心可不写
}
```

`LoopHook` 三个方法全部有默认实现（`Continue` / 无操作），只实现关心的方法即可——比 goagent 的接口更轻。

### 2.5 挂起与恢复

```rust
#[async_trait]
impl Tool for GuardedBash {
    fn name(&self) -> &str { "bash" }
    // description / parameters 同上
    async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolOutcome, BoxError> {
        let cmd = args["command"].as_str().unwrap_or("");
        if is_dangerous(cmd) {
            return Ok(ToolOutcome::Suspend(ExternalInputRequest::permission(
                self.name(), args.clone(), json!({ "scope": "sandbox", "command": cmd }),
            )));
        }
        // 正常执行……
        Ok(ToolOutcome::Done(run_shell(cmd).await?))
    }
}
```

```rust
// 宿主收到 Outcome::Suspended { request, messages, .. } 后：
// 1. 按 request.kind 渲染授权弹窗或输入表单
// 2. 用户答复后补一条配对的 role=tool 消息
let mut msgs = messages.to_vec();
msgs.push(Message::tool(&request.tool_call_id, "用户已授权：允许执行该命令"));

// 3. 用 resume 发起新的一次运行（无新用户消息）
let out = Agent::resume(msgs)
    .tool(GuardedBash)
    .run()
    .await?;
```

### 2.6 运行时上下文注入

```rust
#[derive(Clone)]
struct Sandbox { /* ... */ }

Agent::ask("...")
    .value(Sandbox::new())          // 构造期注入，按类型为键；同类型后注入覆盖
    .tool(GuardedBash)
    .run()
    .await?;

// 工具/钩子/自定义 Llm 内：
if let Some(sb) = cx.get::<Sandbox>() { /* ... */ }
```

goagent 的 `NewRuntimeValue[T]("name")` 槽声明在 Rust 里不需要：类型本身就是键，`TypeId` 查表，错配不可能发生。

### 2.7 控制平面（Registry）

```rust
use rice::{Agent, Bash, Registry};

let reg = Registry::new();                 // 显式持有，可跨任务共享（Clone 即共享）

let run = Agent::ask("...")
    .tool(Bash::new())
    .registry(reg.clone())                 // 注入后才登记；不注入则纯本地运行
    .run_id("rt-0001")                     // 可选，默认自动生成 rt-<16 hex>
    .task_id("task-7")                     // 可选，默认等于 run_id
    .run();

// 另一个任务查询 / 取消：
if let Some(h) = reg.get("rt-0001") {
    h.cancel();
    h.done().await;
}
let out = run.await?;
```

### 2.8 子代理工具

```rust
struct MyDispatcher { reg: Registry }

#[async_trait]
impl SubAgentDispatcher for MyDispatcher {
    async fn submit(&self, _cx: &RunCx, req: SubAgentRequest) -> Result<SubAgentReceipt, BoxError> {
        let id = new_run_id();
        self.reg.register(&id);
        // 宿主启动子运行：Agent::ask(&req.task).run_id(&id).registry(self.reg.clone()).run()
        Ok(SubAgentReceipt::accepted(&id, "sess-01", "子任务标题"))
    }
}

let out = Agent::ask("把这个任务拆给子代理")
    .tool(SubAgent::new(MyDispatcher { reg: reg.clone() }))
    .run()
    .await?;
```

### 2.9 Builder 方法全表

全部方法消费 `self` 返回 `Self`，全部可选，只有 `Agent::ask` / `Agent::resume` 是入口。

| 方法 | 默认值 | 对应 goagent | 说明 |
|---|---|---|---|
| `Agent::ask(q)` | — | `Ask(q)` | 新问题，`q` 作为唯一 user 消息 |
| `Agent::resume(msgs)` | — | 挂起恢复的 `History(msgs)` | 无新用户消息，从已有上下文续跑 |
| `.system(s)` | 无 | `System(s)` | system 消息置首 |
| `.tool(t)` | 无 | `Tools(t...)` | 可重复；`impl Tool + 'static` |
| `.image(path)` | 无 | `Images(path...)` | 可重复；run 时读文件转 base64，附到最后一条历史消息 |
| `.history(msgs)` | 空 | `History(msgs)` | 置于当前问题之前 |
| `.model(s)` | env / `minicpm-v4.6:latest` | `WithModel` | 内置客户端 |
| `.base_url(s)` | env / `http://localhost:11434/v1` | `WithBaseURL` | 内置客户端 |
| `.api_key(s)` | env / `ollama` | `WithAPIKey` | 内置客户端 |
| `.temperature(f)` | `0.7` | `WithTemperature` | |
| `.timeout(d)` | `10min` | `WithTimeout` | 单次模型请求超时 |
| `.max_iterations(n)` | `30` | `WithMaxIterations` | |
| `.thinking(bool)` | `true` | 流式默认 `WithThinking(0)` | 请求体 `enable_thinking` |
| `.echo_reasoning(bool)` | `true` | `reasoning_content` 回传（gochat 默认行为） | 关闭后历史 assistant 消息不带 `reasoning_content`，用于严格 OpenAI 端点 |
| `.llm(c)` | 内置 `OpenAi` | `WithLLMClient` | `impl Llm + 'static` |
| `.executor(e)` | 内置 `Toolbox` | `WithToolExecutor` | `impl ToolExecutor + 'static` |
| `.hook(h)` | 无 | `WithLoopHooks` | 可重复；按 `priority()` 稳定升序 |
| `.on_event(f)` | 无 | `WithEventBus` + `Callbacks` | `Fn(Event) + Send + Sync + 'static` |
| `.value(v)` | 无 | `WithRuntimeValue` | 按类型为键，构造期写入 |
| `.registry(reg.clone())` | 不登记 | `DefaultRuntimeManager()` | 显式注入，无全局单例 |
| `.run_id(id)` | 自动 `rt-<16hex>` | `WithRuntimeID` | |
| `.task_id(id)` | 等于 run_id | `WithTaskID` | |
| `.cancel(tok)` | 无 | `ChatCtx(ctx)` | `Cancel` 令牌 |
| `.run().await` | — | `Chat` / `ChatCtx` / `ChatStream*` | 返回 `Result<Outcome, Failure>` |

环境变量（优先级低于 builder 方法）：`RICE_BASE_URL`、`RICE_API_KEY`、`RICE_MODEL`。

## 三、功能对齐清单

逐条对照 goagent 的能力清单。对照表即功能边界：表内每一项在 rice 中都有对应实现，见各表说明与第九章测试覆盖。

### 3.1 构造与输入

| goagent | rice | 说明 |
|---|---|---|
| `Ask(question)` | `Agent::ask(q)` | |
| `Config(With*...)` 14 个 Option | builder 方法（2.9 全表） | 一一对应 |
| `System(s)` | `.system(s)` | 作为第一条 `system` 消息进入上下文与 Complete 快照 |
| `Tools(t...)` | `.tool(t)` 重复调用 | 未注入 executor 时合入内置 `Toolbox` |
| `Images(paths...)` | `.image(path)` 重复调用 | 扩展名定 MIME（png/webp/gif/bmp，其余 jpeg）；读文件失败 → `Error::Config` |
| `History(msgs)` | `.history(msgs)` / `.resume(msgs)` | 原始消息注入（含思考内容、tool_calls、role=tool） |
| `Complete(fn)` 回调 | `Outcome::*` 的 `messages` + `Event::Complete` | 成功/挂起/出错/轮数耗尽都产出完整上下文 |
| 环境变量三件套 | `RICE_*` 三件套 | 默认值语义相同 |

### 3.2 运行入口与结果

| goagent | rice | 说明 |
|---|---|---|
| `Chat()` | `.run().await` | 内部走 SSE，返回终局 |
| `ChatCtx(ctx)` | `.run().await` + `.cancel(tok)` | 取消令牌运行无关 |
| `ChatStream(cb)` / `ChatStreamCtx(ctx, cb)` | `.on_event(f).run().await` | 同一入口，事件含增量 |
| `LastStopReason()` | `Outcome` 三态 + `Error` 变体 | 终局状态在返回类型里，不再靠事后 getter |
| `Callbacks{ThinkCallback, BeforeToolExec, AfterToolExec, Finished, OnComplete, Stop}` | `Event` 对应变体 | Think=ThinkingDelta+ContentDelta；Before/AfterToolExec=ToolExecStart/End；Finished=FinalAnswer；OnComplete=Complete；Stop=Stop |
| 同一 Agent 并发运行返回错误 | 静态不可表示 | `run(self)` 消费实例 |
| `Agent.RuntimeID()` | `Outcome::run_id()` / `RunHandle::id()` | |
| 流式与非流式两条 LLM 路径 | 单一流式路径 | 见 3.9 差异说明 |

### 3.3 事件（14 种：13 种对齐 goagent + 1 种 rice 扩展）

`Event` 为 enum，`#[serde(tag = "type", content = "data", rename_all = "snake_case")]`，`type` 字符串与 goagent 的 `EventType` 完全一致，宿主可直接转发 JSON-RPC。

| goagent EventType | rice 变体 | 载荷 | 触发时机 |
|---|---|---|---|
| `thinking_delta` | `ThinkingDelta(String)` | 思考增量 | 流式每个思考分片 |
| `content_delta` | `ContentDelta(String)` | 回答增量 | 流式每个内容分片 |
| `tool_use_delta` | `ToolUseDelta(ToolCallDelta)` | 工具参数增量 | 流式每个工具调用分片 |
| `thinking_done` | `ThinkingDone` | — | 流结束后（无论有无思考） |
| `token_usage` | `TokenUsage { iteration, usage: Option<Usage>, duration }` | 单轮消耗 | 每轮 LLM 调用后 |
| `loop_end` | `LoopEnd { iteration }` | — | 一轮工具全部执行完 |
| `tool_exec_start` | `ToolExecStart { name, call_id, args }` | `args: Value` | 每个工具执行前 |
| `tool_exec_end` | `ToolExecEnd { name, call_id, duration, success, result, error }` | 同 goagent 字段 | 工具执行后（挂起不发） |
| —（rice 扩展） | `MessageAppended(Message)` | 单条消息 | 每条消息首次进入本次运行的上下文（含起始 system / 历史 / 首问） |
| `messages_snapshot` | `MessagesSnapshot(Arc<[Message]>)` | 完整上下文不可变快照 | 每轮循环末 + 挂起前 |
| `suspend` | `Suspend(ExternalInputRequest)` | 挂起请求 | 工具返回挂起 |
| `final_answer` | `FinalAnswer(String)` | 最终答案 | 无工具调用的终局 |
| `stop` | `Stop(StopReason)` | 停止原因 | 每轮 + 终局（见 3.4） |
| `complete` | `Complete(Arc<[Message]>)` | 完整上下文 | 所有终止路径各一次 |

### 3.4 停止原因与终局语义

| 场景 | goagent | rice |
|---|---|---|
| 正常答完 | `StopFinished`，`("answer", nil)` | `Ok(Outcome::Answer{text, ..})`，事件 `Stop(Finished)` |
| 工具挂起 | `StopSuspended`，`("", nil)`，`LastStopReason()=suspended` | `Ok(Outcome::Suspended{request, messages, ..})`，事件 `Stop(Suspended)` |
| 钩子中止（`Abort=true`） | `StopFinished`，`("", nil)` | `Ok(Outcome::Aborted{reason, ..})`，事件 `Stop(Finished)` |
| 出错（传输/钩子 Error/取消） | `StopError`，`("", err)` | `Err(Error::Llm/HookFailed/Cancelled)`，事件 `Stop(Error)` |
| 轮数耗尽 | `StopMaxIterations`，`("", err)` | `Err(Error::MaxIterations)`，事件 `Stop(MaxIterations)` |
| 每轮工具调用后 | `EvStop(StopToolLoop)` | `Event::Stop(ToolLoop)` |

- `EvStop` 每轮都发，真正终局是 `Finished` / `Error` / `MaxIterations` / `Suspended`（对齐 README 实测 trace）。
- `EvComplete` 只在最终返回时发一次；挂起路径同样发（顺序见 3.5）。
- `Outcome::Aborted` 的 `stop()` 返回 `Finished`（对齐 goagent 的 `StopFinished` 语义），中止原因在 `reason` 字段。

### 3.5 挂起

| goagent | rice | 说明 |
|---|---|---|
| `ErrNeedExternalInput` 哨兵 + `errors.As` | `ToolOutcome::Suspend(ExternalInputRequest)` | 挂起是正常返回值，不是错误 |
| `ExternalInputRequest{ToolName, ToolCallID, Arguments, Kind, Details any}` | `ExternalInputRequest{tool_name, tool_call_id, arguments: Value, kind: String, details: Value}` | `details` 用 JSON Value（可序列化、跨边界） |
| `NewPermissionRequest` / `NewAskUserRequest` | `ExternalInputRequest::permission(tool, args, details)` / `::ask_user(...)` | `kind` 取 `"permission"` / `"ask_user"` |
| 内核回填 `ToolCallID` | 内核回填 `tool_call_id` | 工具可留空 |
| 挂起事件顺序：快照 → suspend → complete → stop | 相同顺序 | 挂起路径**不发** `ToolExecEnd` |
| 恢复：补 `role=tool` 消息（`tool_call_id` 配对）+ `History(msgs)` 新运行 | 补 `Message::tool(call_id, text)` + `Agent::resume(msgs)` | 新运行、新 run_id，可用新 task_id 或沿用 |
| 包装错误只带哨兵不携带请求体 → 按普通失败处理 | 不存在该情形 | 类型上 `Suspend` 必带请求 |

### 3.6 钩子

| goagent | rice | 说明 |
|---|---|---|
| `Priority() int` | `priority() -> i32`（默认 0） | 数值小先执行；稳定排序，同优先级保注册顺序 |
| `BeforeLLM(ctx, BeforeLLMInput{Iteration, Messages, Tools})` | `before_llm(&self, cx, &BeforeLlm{iteration, messages, tools})` | `Messages` 为当前完整序列 |
| `AfterLLM(ctx, AfterLLMInput{Iteration, ResponseContent, Reasoning, FinishReason, ToolCalls})` | `after_llm(&self, cx, &AfterLlm{...})` | 字段同名 |
| `HookResult{Abort, AbortReason, Error, AppendMessages}` | `HookResult::{Continue, Append(Vec<Message>), Abort(String), Fail(BoxError)}` | 四态互斥，goagent 的「Error 优先于 Abort」歧义消失 |
| `AppendMessages` 追加到对话尾部 | `HookResult::Append(msgs)` | 立即进入本轮请求与后续快照，不破坏前缀 |
| `Abort(ctx, reason)`：`"error:…"` / `"hook_abort:…"` / `"max_iterations"` | `abort(&self, cx, AbortReason::{Error(String), HookAbort(String), MaxIterations})` | 逆序（LIFO）执行 |
| `Abort` 只在错误/钩子中止/轮数耗尽触发；正常答完与挂起不触发 | 相同 | |
| 收尾顺序：Complete → Abort 钩子 → Stop | 相同 | |

### 3.7 工具与执行器

| goagent | rice | 说明 |
|---|---|---|
| `ToolCall{Name, Description, Parameters, Execute}` | `Tool{name, description, parameters, execute}` | `parameters() -> Value`（JSON Schema） |
| `ToolExecutor.Execute(ctx, name, args)` | `ToolExecutor::execute(&self, cx, name, args: Value)` | |
| 可选 `ToolEnumerator.Tools()` | `ToolExecutor::tools(&self) -> Vec<ToolSpec>`（默认返回空） | 默认方法替代可选接口 |
| `DefaultToolExecutor`（Register/Get/Tools/Execute） | `Toolbox`（`register` / `get` / `tools` / `execute`） | 工具按名称排序保证稳定 |
| 未注册工具错误 `goagent: 未注册工具 "x"` | `rice: 未注册工具 "x"` | 作为工具结果回传，模型自纠 |
| 工具 error → 回传文本 `工具执行失败: <err>` | 相同前缀与格式 | `success=false`，`error=Some(<err>)` |
| 参数 JSON 解析失败由工具自行返回 error | 内核解析 `arguments` 为 `Value`；解析失败不调用工具，直接按 `工具执行失败: 参数解析失败: <err>` 回传 | 空 `arguments` 视为 `{}` |
| `tools.Bash{WorkDir, Timeout}` | `tools::Bash::new().work_dir(p).timeout(d)` | 默认超时 2min，输出上限 256KB（边读边丢，不整段进内存），超限截断并标注丢弃字节数，超时按进程组 SIGKILL（unix）；退出码非 0 时错误文本为 `命令退出码 <code>` 并在其后附上完整输出。等待退出用 `try_wait` 轮询（退避 5→50ms），读取侧以「退出标志 + 300ms 宽限期」收尾，两者都不依赖子进程退出通知事件或管道 EOF——见 5.2「子进程等待」 |
| 未注册工具名/描述/参数文案 | 与 goagent 逐字一致 | 模型可见契约 |

### 3.8 控制平面

| goagent | rice | 说明 |
|---|---|---|
| `RuntimeStatus` 5 态 | `Status::{Pending, Running, Completed, Failed, Cancelled}` | 跃迁规则完全相同 |
| `Runtime` 接口 8 个方法 | `RunHandle::{id, task_id, status, started_at, ended_at, done, reason, result, cancel}` | `Done() <-chan` → `done().await`（可多次 await） |
| `DefaultRuntimeManager()` 全局唯一 | `Registry::new()` 显式注入 | 不注入不登记；无全局可变状态 |
| `Register(id)` | `register(&id)` | 同 ID 非终态幂等返回；终态报错 `Error::State` |
| `Get` / `List` / `GetByTask` | `get` / `list` / `by_task` | `by_task`：进行中优先，同类取最新（启动/结束时间） |
| `Fail(id, reason)` / `Complete(id, result)` | `fail(id, reason)` / `complete(id, result)` | 仅对 Pending 生效 |
| `Unregister(id)` | `unregister(id)` | 内核永不自动移除终态条目 |
| `Cancel()`：Pending→Failed("cancelled")；Running→取消循环；终态 no-op | 相同，幂等 | Running 的终态由内核收尾结算 |
| `newRuntimeID()` `rt-` + 16 hex | 相同格式 | |
| 预登记 Pending → 内核接管 Running | 相同 | `.run_id()` + `.registry()` 命中预登记条目 |
| 同一 runtimeID 终态后复用报错 | 相同（`Error::State`） | fail fast |
| `Runtime.Result()` 仅宿主直结的 Pending 有值 | 相同 | |
| 内核结算：取消→Cancelled；错误/轮数耗尽→Failed；正常/挂起/钩子中止→Completed | 相同 | 取消优先于错误判定（`runCtx.Err() != nil` 先判） |

### 3.9 与 goagent 的刻意差异（Rust 侧取舍）

| 差异 | 原因 |
|---|---|
| 无全局 `DefaultRuntimeManager`，Registry 显式注入 | 无隐藏全局状态；一进程可多实例互不干扰；测试无需隔离钩子 |
| 只有流式一条 LLM 路径 | 协议只有 SSE；`run()` 仍返回终局，调用体验不变。增量事件总是发出（goagent 仅流式入口发），是能力超集 |
| `on_event` 闭包替代 `EventBus` 接口与 `Callbacks` 旧层 | 一个机制覆盖两种用法；不引入订阅者通道生命周期问题 |
| `ToolOutcome::Suspend` 值替代哨兵错误 | 编译器强制处理挂起分支；无「只带哨兵不带请求体」的畸形态 |
| `Outcome` 三态 + `Error` 枚举替代 `LastStopReason` 字段 | 非法状态不可表示：`Answer` 变体才带 `text`，挂起不会出现空 answer |
| `run(self)` 消费实例 | 并发运行错误静态消除 |
| 工具/钩子/Llm 全异步 | 工具做 IO、钩子可能做检索；同步签名会阻塞执行器 |
| `RuntimeValue` 槽声明消失，类型即键 | `TypeId` 查表，无字符串槽名冲突 |
| `Cancel` 令牌运行无关 | 不绑定 tokio；wasm 与 native 共用 |
| `subagent` 是 crate 内模块而非独立包 | 单 crate 保持最小；模块只依赖 `Tool` trait，不引用内核内部 |
| `tools::Bash` 在 wasm 目标下不存在 | 浏览器无 shell；宿主提供自己的工具 |
| `Usage` 不保留 `prompt_tokens_details` 等细分字段 | 最小化；需要原始细分的宿主自定义 `Llm` |

### 3.10 测试对照

goagent 现有 41 个测试函数是行为基线（`agent_test` 9、`events_test` 5、`runtime_test` 13、`runtimevalue_test` 4、`subagent_test` 5、`bash_test` 5）。这些场景已逐条翻译为 Rust 测试，文件映射与覆盖范围见第九章。

### 3.11 子代理协议

模块 `subagent`，内核零感知（只依赖 `Tool` trait）。模型可见契约与 goagent 逐字一致：

| 项 | 值 |
|---|---|
| 工具名 | `"subagent"`（常量 `SUBAGENT_TOOL_NAME`） |
| 描述 | `派发子任务给另一个 Agent 异步执行。调用后立即同步返回受理回执（含跟踪句柄），子任务在后台独立运行；之后用收集工具按跟踪句柄等待并汇总结果。` |
| 参数 schema | `{"type":"object","properties":{"agent_name":{"type":"string","description":"目标 Agent 配置名"},"task":{"type":"string","description":"要委托给子 Agent 的任务描述，需自包含（子 Agent 看不到本对话的上下文）"},"session_id":{"type":"string","description":"可选：显式复用某个已存在的子会话以延续其上下文；留空则由系统按复用策略决定"}},"required":["agent_name","task"]}` |
| 参数解析失败 | `派发被拒绝：参数解析失败（{err}）` |
| 缺 `agent_name` | `派发被拒绝：agent_name 不能为空` |
| 缺 `task` | `派发被拒绝：task 不能为空` |
| Dispatcher 返回错误 | `派发失败：{err}` |
| `accepted=false` | `派发被拒绝：{reason}` |
| 受理成功 | `子任务已受理并开始运行。跟踪句柄：{task_id}。请用收集工具等待该句柄的结果，不要重复派发。` |

- 以上拒绝/失败文案都作为 `ToolOutcome::Done(text)` 正常回传（不是工具错误），让模型依据回执自纠——与 goagent 一致。
- `SubAgentDispatcher::submit` 在 Rust 侧是异步（宿主受理可能落盘/建会话）；Go 侧为同步。
- 工具与请求都不携带发起者身份（Sponsor 由宿主与 Dispatcher 的绑定关系决定）。

## 四、公共类型

```rust
// ── 消息 ──────────────────────────────────────────────
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Message {
    pub role: Role,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<Part>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,          // reasoning_content
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}
impl Message {
    pub fn system(text: impl Into<String>) -> Self;
    pub fn user(text: impl Into<String>) -> Self;
    pub fn tool(call_id: &str, text: impl Into<String>) -> Self;
    pub fn text(&self) -> String;           // 拼接全部 Text 段
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role { System, Developer, User, Assistant, Tool }

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text { text: String },
    /// data 为 base64；用 `Arc<str>` 让每轮上下文复制只搬指针（图片是唯一兆级字段）
    Image { mime: String, data: Arc<str> },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,                  // 原始 JSON 文本，按模型输出原样保留
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCallDelta {
    pub index: usize,
    #[serde(skip_serializing_if = "Option::is_none")] pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub arguments: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolSpec { pub name: String, pub description: String, pub parameters: Value }

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Usage { pub prompt_tokens: u32, pub completion_tokens: u32, pub total_tokens: u32 }

// ── 事件与停止原因 ────────────────────────────────────
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Event {
    ThinkingDelta(String),
    ContentDelta(String),
    ToolUseDelta(ToolCallDelta),
    ThinkingDone,
    TokenUsage { iteration: usize, usage: Option<Usage>, duration: Duration },
    LoopEnd { iteration: usize },
    ToolExecStart { name: String, call_id: String, args: Value },
    ToolExecEnd { name: String, call_id: String, duration: Duration,
                  success: bool, result: String, error: Option<String> },
    MessageAppended(Message),
    MessagesSnapshot(Arc<[Message]>),
    Suspend(ExternalInputRequest),
    FinalAnswer(String),
    Stop(StopReason),
    Complete(Arc<[Message]>),
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StopReason { Finished, ToolLoop, MaxIterations, Error, Suspended }

// ── 结果与错误 ────────────────────────────────────────
#[derive(Clone, Debug)]
pub enum Outcome {
    Answer { text: String, messages: Arc<[Message]>, usage: Usage, run_id: RunId },
    Suspended { request: ExternalInputRequest, messages: Arc<[Message]>, usage: Usage, run_id: RunId },
    Aborted { reason: String, messages: Arc<[Message]>, usage: Usage, run_id: RunId },
}
impl Outcome {
    pub fn answer(&self) -> Option<&str>;
    pub fn messages(&self) -> &Arc<[Message]>;
    pub fn usage(&self) -> Usage;
    pub fn run_id(&self) -> &RunId;
    pub fn stop(&self) -> StopReason;                 // Aborted → Finished（对齐 goagent）
    pub fn suspended(&self) -> Option<&ExternalInputRequest>;
}

#[derive(Debug)]
pub enum Error {
    MaxIterations,
    Cancelled,
    HookFailed(String),
    Llm(LlmError),
    Config(String),                 // 图片读取失败、非法配置
    State(String),                  // Registry ID 冲突 / 终态复用
}

/// 运行失败：错误本身 + 中断那一刻的上下文快照。
/// `run()` / `exec_loop()` 的 Err 分支返回它，宿主据此落盘半截会话。
#[derive(Debug)]
pub struct Failure {
    error: Error,
    messages: Arc<[Message]>,
}
impl Failure {
    pub fn new(error: Error, messages: Arc<[Message]>) -> Self;
    pub fn error(&self) -> &Error;
    pub fn messages(&self) -> &[Message];
    pub fn into_parts(self) -> (Error, Arc<[Message]>);
}
impl fmt::Display for Failure;
impl std::error::Error for Failure;      // source 指向内部 Error
impl From<Failure> for Error;            // `?` 在 Result<_, Error> 里继续可用

#[derive(Debug)]
pub enum LlmError {
    Http { status: u16, body: String },
    Transport(String),
    Protocol(String),               // SSE/JSON 解析失败、流内 error 帧
    Timeout,
}

pub type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;

// ── 工具 ──────────────────────────────────────────────
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn parameters(&self) -> Value;
    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolOutcome, BoxError>;
}

#[derive(Debug)]
pub enum ToolOutcome { Done(String), Suspend(ExternalInputRequest) }

#[async_trait]
pub trait ToolExecutor: Send + Sync {
    async fn execute(&self, cx: &RunCx, name: &str, args: Value) -> Result<ToolOutcome, BoxError>;
    fn tools(&self) -> Vec<ToolSpec> { Vec::new() }
}

// ── 钩子 ──────────────────────────────────────────────
#[async_trait]
pub trait LoopHook: Send + Sync {
    fn priority(&self) -> i32 { 0 }
    async fn before_llm(&self, cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult { HookResult::Continue }
    async fn after_llm(&self, cx: &RunCx, input: &AfterLlm<'_>) -> HookResult { HookResult::Continue }
    async fn abort(&self, cx: &RunCx, reason: AbortReason) {}
}

pub struct BeforeLlm<'a> { pub iteration: usize, pub messages: &'a [Message], pub tools: &'a [ToolSpec] }
pub struct AfterLlm<'a> { pub iteration: usize, pub content: &'a str, pub reasoning: &'a str,
                          pub finish_reason: &'a str, pub tool_calls: &'a [ToolCall] }

pub enum HookResult { Continue, Append(Vec<Message>), Abort(String), Fail(BoxError) }
pub enum AbortReason { Error(String), HookAbort(String), MaxIterations }

// ── 挂起 ──────────────────────────────────────────────
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExternalInputRequest {
    pub tool_name: String,
    pub tool_call_id: String,
    pub arguments: Value,
    pub kind: String,               // "permission" | "ask_user"
    pub details: Value,
}
impl ExternalInputRequest {
    pub fn permission(tool: &str, args: Value, details: Value) -> Self;
    pub fn ask_user(tool: &str, args: Value, details: Value) -> Self;
}

// ── 运行时上下文与控制平面 ────────────────────────────
pub struct RunCx { /* cancel, values, run_id, task_id */ }
impl RunCx {
    pub fn is_cancelled(&self) -> bool;
    pub async fn cancelled(&self);
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T>;
    pub fn run_id(&self) -> &RunId;
    pub fn task_id(&self) -> &TaskId;
}

#[derive(Clone)]
pub struct Cancel { /* Arc<AtomicBool + 等待者表（序号, Waker）> */ }
impl Cancel {
    pub fn new() -> Self;
    pub fn cancel(&self);
    pub fn is_cancelled(&self) -> bool;
    pub async fn cancelled(&self);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status { Pending, Running, Completed, Failed, Cancelled }

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RunId(String);
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskId(String);
pub fn new_run_id() -> RunId;               // "rt-" + 16 位十六进制（getrandom）

#[derive(Clone)]
pub struct Registry { /* Arc<...> */ }
impl Registry {
    pub fn new() -> Self;
    pub fn register(&self, id: impl AsRef<str>) -> Result<RunHandle, Error>;
    pub fn get(&self, id: &str) -> Option<RunHandle>;
    pub fn by_task(&self, task_id: &str) -> Option<RunHandle>;
    pub fn list(&self) -> Vec<RunHandle>;
    pub fn fail(&self, id: &str, reason: &str);
    pub fn complete(&self, id: &str, result: &str);
    pub fn unregister(&self, id: &str);
}

pub struct RunHandle { /* Arc<entry> */ }
impl RunHandle {
    pub fn id(&self) -> &str;
    pub fn task_id(&self) -> &str;
    pub fn status(&self) -> Status;
    pub fn started_at(&self) -> Option<SystemTime>;
    pub fn ended_at(&self) -> Option<SystemTime>;
    pub fn done(&self) -> impl Future<Output = ()> + '_;   // 可多次 await；drop 时摘除自己的 waker
    pub fn reason(&self) -> Option<&str>;
    pub fn result(&self) -> Option<&str>;
    pub fn cancel(&self);
}

// ── 模型接口 ──────────────────────────────────────────
#[async_trait]
pub trait Llm: Send + Sync {
    async fn stream(&self, cx: &RunCx, req: ChatRequest) -> Result<LlmStream, LlmError>;
}
pub type LlmStream = Pin<Box<dyn Stream<Item = Result<Chunk, LlmError>> + Send>>;

pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub temperature: f32,
    pub thinking: bool,
}

pub enum Chunk {
    Content(String),
    Thinking(String),
    ToolCall(ToolCallDelta),
    Done { finish_reason: String, usage: Option<Usage> },   // 流尾归一化后恰好一次
}

// ── 子代理 ────────────────────────────────────────────
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubAgentRequest {
    pub agent_name: String,
    pub task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubAgentReceipt {
    pub accepted: bool,
    pub task_id: String,
    pub session_id: String,
    pub title: String,
    pub reason: String,
}

#[async_trait]
pub trait SubAgentDispatcher: Send + Sync {
    async fn submit(&self, cx: &RunCx, req: SubAgentRequest) -> Result<SubAgentReceipt, BoxError>;
}

impl SubAgentReceipt {
    pub fn accepted(task_id: &str, session_id: &str, title: &str) -> Self;
    pub fn rejected(reason: &str) -> Self;
}

pub const SUBAGENT_TOOL_NAME: &str = "subagent";
pub struct SubAgent { /* Arc<dyn SubAgentDispatcher> */ }
impl SubAgent {
    pub fn new(dispatcher: impl SubAgentDispatcher + 'static) -> Self;   // impl Tool
}
```

## 五、内核循环

### 5.1 流程（与 goagent 的 `execLoop` 同构）

```text
run(self) -> Result<Outcome, Failure>:
  cx = RunCx { cancel, values, run_id, task_id }
  llm  = 注入的 Llm，或按配置构建 OpenAi（from_env + builder 覆盖）
  exec = 注入的 ToolExecutor，或 Toolbox(收集到的 .tool())
  hooks = 按 priority 稳定升序
  messages = build_messages().await  // system? + history + 首问；images 并入末尾 user 消息（native 下阻塞读取走 spawn_blocking）
  for m in messages: emit MessageAppended(m)   // 起始上下文逐条广播，宿主可据此零重放重建会话
  // 下文 append(m) 是唯一写入口：先 emit MessageAppended(m)，再 messages.push(m)
  tools = exec.tools()
  usage = Usage::default()

  for i in 0..max_iterations:
      if cx.is_cancelled(): loop_err = Cancelled; break
      // BeforeLLM（顺序执行）
      for h in hooks:
          match h.before_llm(cx, BeforeLlm{i, &messages, &tools}):
              Continue  => {}
              Append(ms) => for m in ms: append(m)     // 逐条广播后再入 messages，后续钩子与本轮请求立即可见
              Abort(r)  => { last_abort = Some(r); break outer }
              Fail(e)   => { loop_err = HookFailed(e); break outer }
      // 一轮模型调用（内部消费 LlmStream）
      t0 = Instant::now()
      (msg, finish_reason, round_usage) = round(cx, llm, &messages, &tools)
      emit TokenUsage { iteration: i, usage: round_usage, duration: t0.elapsed() }
      usage += round_usage
      append(msg.clone())
      // AfterLLM（顺序执行，语义同 BeforeLLM）
      for h in hooks: h.after_llm(cx, AfterLlm{...})
      // 无工具调用 → 终局
      if msg.tool_calls.is_empty():
          emit FinalAnswer(msg.text())
          emit Complete(messages)
          emit Stop(Finished)
          return Ok(Outcome::Answer { ... })
      if cx.is_cancelled(): loop_err = Cancelled; break outer
      emit Stop(ToolLoop)
      // 工具串行执行（每个工具前检查取消，执行中与 cx.cancelled() 做 select）
      for call in msg.tool_calls:
          if cx.is_cancelled(): loop_err = Cancelled; break outer
          emit ToolExecStart { name: call.name, call_id: call.id, args: parsed_or_null }
          args = match parse_args(call.arguments):          // 空串 → {}；非法 JSON → 不调用工具
              Ok(v)  => v
              Err(e) => {
                  text = format!("工具执行失败: 参数解析失败: {e}")
                  emit ToolExecEnd { success: false, result: "", error: Some(e.to_string()), ... }
                  append(Message::tool(call.id, text))
                  continue
              }
          match exec.execute(cx, &call.name, args):
              Ok(Done(text)) => {
                  emit ToolExecEnd { success: true, result: text, error: None, ... }
                  append(Message::tool(call.id, text))
              }
              Ok(Suspend(mut req)) => {
                  req.tool_call_id = call.id
                  emit MessagesSnapshot(messages)
                  emit Suspend(req)
                  emit Complete(messages)
                  emit Stop(Suspended)
                  return Ok(Outcome::Suspended { request: req, ... })   // 不发 ToolExecEnd
              }
              Err(e) => {
                  text = format!("工具执行失败: {e}")
                  emit ToolExecEnd { success: false, result: "", error: Some(e.to_string()), ... }
                  append(Message::tool(call.id, text))
              }
      emit LoopEnd { iteration: i }
      emit MessagesSnapshot(messages)

  // 收尾（循环耗尽 / 被中止）
  emit Complete(messages)
  match:
      loop_err => { for h in hooks.rev(): h.abort(cx, AbortReason::Error(..)); emit Stop(Error); return Err }
      last_abort => { for h in hooks.rev(): h.abort(cx, AbortReason::HookAbort(..)); emit Stop(Finished); return Ok(Outcome::Aborted{..}) }
      _ => { for h in hooks.rev(): h.abort(cx, AbortReason::MaxIterations); emit Stop(MaxIterations); return Err(MaxIterations) }
```

### 5.2 行为细则

- **消息序列**：`system?` + `history`（含挂起恢复时补入的 `role=tool`）。`Agent::ask(q)` 的历史初始为 `[user(q)]`；`.history(msgs)` 前插；`.resume(msgs)` 直接以 `msgs` 为历史、不追加新问题。`images` 并入末尾 user 消息的 content；末尾不是 user（`resume` 且历史以 assistant/tool 结尾）时另起一条 user 消息承载，NEVER 挂到 assistant/tool 上——那会把图片归给错误的一方。
- **流式归一化**：`round()` 消费 `LlmStream`，把 `Chunk::Content` / `Thinking` / `ToolCall` 同时累积进消息并发出 `ContentDelta` / `ThinkingDelta` / `ToolUseDelta`；流结束后发一次 `ThinkingDone`。`Chunk::Done` 只出现一次，携带 `finish_reason` 与 `usage`。
- **工具调用参数**：`arguments` 保持模型输出的原始 JSON 文本（不重排键序，保证上下文前缀稳定）；执行前解析为 `Value`，解析失败不调用工具，直接回传 `工具执行失败: 参数解析失败: <err>`。
- **tool 配对规范化**：每次请求前对副本重排一次——每个 assistant 的 `tool_call` 后紧跟同 id 的 `role=tool` 结果，缺结果的补 `工具调用未执行: 会话在结果返回前中断`，无出处的 `tool` 消息丢弃。DeepSeek 一类严格端点对配对是硬校验，少一条或错位即整轮 400、会话作废；而错位是内核自己会造的（挂起在第 k 个工具提前返回、工具循环中途取消、钩子在工具执行前 `Append`）。只作用于请求副本，不改内核 `messages` 与 `message_appended` 流。线格式上 user/tool/system 即使 content 为空也 MUST 发出空字符串的 content 字段——省略整个字段会被严格端点当必填缺失处理；只有带 `tool_calls` 的 assistant 允许省略 content。
- **工具数量上界**：单轮工具调用数上限 64（`MAX_TOOL_CALLS_PER_TURN`）。`ToolCallDelta.index` 来自模型输出、属于不可信输入，越界 MUST 以 `Error::Llm(LlmError::Protocol)` 终止本轮，不按 index 扩容、不静默丢弃。
- **快照**：`Arc<[Message]>` 不可变、零拷贝（`Vec<Message>` 转 `Arc<[Message]>` 时一次分配）。发出后内核继续追加不影响快照。终局三态（Answer / Suspended / Aborted）各自的上下文只转换一次 `Arc`，`Complete` 与 `Outcome` 共用同一份。
- **失败也带上下文**：`run()` 的 Err 分支返回 `Failure`，携带 `Error` 与中断时的 `Arc<[Message]>` 快照；配置阶段失败（未注入 `Llm`、`acquire` 冲突、历史构建失败）给空上下文。`Failure` 与收尾的 `Complete` 事件共用同一份 `Arc`，宿主一次落盘即可。
- **子进程等待（`tools::Bash`）**：NEVER 用 `Child::wait()`——它的完成依赖运行时把子进程退出通知投递到当前 runtime；实测（数据与跑法见 `tests/wait_probe.rs`）在 8 个 runtime 并发、乃至单 runtime 串行时，`wait()` 都不被主动唤醒，耗时精确吃满外层超时值，只有 `try_wait` 轮询能稳定拿到退出状态。读取侧同理：孙进程可能长期持有管道写端，EOF 永不到来，因此以「退出标志 + 300ms 宽限期」收尾，读取本身用 50ms 短超时轮询，保证即使没有数据也能周期性检查。两项合起来，命令的总耗时只由命令本身决定，不再被外部事件投递时机绑架。
- **事件按需构造**：所有事件经 `emit_with` 发出——没有 `on_event` 观察者时闭包根本不执行，事件与其中的 payload 都不构造，热路径不为无人订阅的事件付费。
- **持久化**：`MessageAppended` 是唯一为 append-only 落盘设计的通路，每条消息一次、O(1)；`MessagesSnapshot` 每轮重发全量快照（`Vec` 深拷贝），只适合调试与全量消费者。宿主重放 `MessageAppended` 得到的序列与 `Outcome::messages()` 逐条相等。
- **历史只追加**：内核只 `push` 消息，从不删改已有消息；`Outcome::messages` 与 `MessagesSnapshot` 是宿主下一轮 `history`/`resume` 的唯一来源。
- **取消**：`Cancel` 令牌在每个迭代边界、每个工具调用前检查；在 `llm.stream()`、工具执行、超时等待处与 `cancelled()` 做 `select`；`Bash` 启动前也检查取消。取消路径以 `Error::Cancelled` 收尾并触发 Abort 钩子（`AbortReason::Error`）。
- **错误文本**：模型可见文案与 goagent 逐字一致（`工具执行失败: …`、`达到最大思考轮数，仍未得到最终答案` 等）。

### 5.3 事件序列基线

以下序列是内核的规范性顺序（golden 测试逐项断言），其中非流式 trace 对齐 goagent README 实测记录，Rust 版在其之前多出增量事件，其余顺序一致：

```text
message_appended*(起始上下文) → token_usage(0) → message_appended(assistant)
→ stop(tool_loop) → tool_exec_start → tool_exec_end → message_appended(tool)
→ loop_end(0) → messages_snapshot → token_usage(1) → message_appended(assistant)
→ final_answer → complete → stop(finished)
```

`message_appended*` 表示起始上下文的每条消息各一次（`system?` + 历史 + 首问）。

流式尾部：

```text
message_appended(首问) → thinking_delta* → content_delta* → thinking_done → token_usage(1)
→ message_appended(assistant) → final_answer → complete → stop(finished)
```

挂起：

```text
tool_exec_start → messages_snapshot → suspend → complete → stop(suspended)
```

挂起前不发 `message_appended`：挂起工具尚未产出结果，其 `role=tool` 消息由宿主的恢复调用补入。

钩子中止 / 出错 / 轮数耗尽：

```text
complete → (Abort 钩子 LIFO) → stop(finished | error | max_iterations)
```

## 六、协议层：OpenAI 兼容 SSE

### 6.1 请求

`POST {base_url}/chat/completions`，头：`Authorization: Bearer {api_key}`、`Content-Type: application/json`、`Accept: text/event-stream`。

```json
{
  "model": "minicpm-v4.6:latest",
  "messages": [ ... ],
  "tools": [ { "type": "function", "function": { "name": "...", "description": "...", "parameters": { ... } } } ],
  "temperature": 0.7,
  "stream": true,
  "stream_options": { "include_usage": true },
  "enable_thinking": true
}
```

- `tools` 为空时不发该字段；`thinking=false` 时不发 `enable_thinking`。
- `messages` 的线格式映射（与 gochat 的 `MessagesToWire` 一致）：
  - `content` 仅一个 `Part::Text` → 发字符串；含图片 → 发数组 `[{"type":"text","text":...}, {"type":"image_url","image_url":{"url":"data:{mime};base64,{data}"}}]`；空 → 省略。
  - `tool_calls` → `[{"id":..., "type":"function", "function":{"name":..., "arguments":...}}]`（`arguments` 原样字符串）。
  - `tool_call_id` 原样；`reasoning` 非空 → 发 `reasoning_content`（DeepSeek/Qwen 多轮回传要求；与 gochat 一致）。`.echo_reasoning(false)` 时不发该字段（严格 OpenAI 端点会对未知消息字段返回 400）。
- `enable_thinking` 默认 `true`（对齐 goagent 流式默认开启思考）；目标端点不接受该字段时用 `.thinking(false)` 关闭。

### 6.2 SSE 解码器（纯同步、可单测）

独立模块 `llm::sse`，不依赖 IO 与运行时：`push(&[u8]) -> Vec<SseEvent>`、`finish()`。规则：

- 按 `\n` 分行，去行尾 `\r`；空行分发一个事件。
- 以 `:` 开头的行是注释，忽略；`data:` 去一个前导空格后收集；同一事件多行 `data:` 用 `\n` 连接；`event:`/`id:`/`retry:` 忽略（OpenAI 只用 `data:`）。
- 跨 chunk 的不完整行留在缓冲区；按字节缓冲，完整行再解码 UTF-8，避免多字节字符被分片切断。
- `data: [DONE]` 由 `OpenAi` 客户端识别为流结束。
- 单行缓冲上限 1 MiB（`MAX_BUFFER`）：超限以 `LlmError::Protocol` 中止解码并置流为已结束，避免畸形端点把无界行读进内存；`push` / `finish` 因此返回 `Result`。

### 6.3 分片累积规则（与 gochat 一致）

- `choices[i].delta.content` 追加到 content；`delta.reasoning_content` 追加到 reasoning；`delta.refusal` 视为 content（`content_filter` 场景）。
- `choices[i].delta.tool_calls[]`：按 `index` 合并；`id` / `name` 非空时覆盖（不追加）；`arguments` 追加。结束后按 `index` 升序产出 `Vec<ToolCall>`。
- `finish_reason`：取第一个非空值，后续空值不覆盖（`include_usage` 的尾帧 `choices` 为空）。
- `usage`：取最后一次非空（`choices: []` 的尾帧携带）。
- `error` 帧（`{"error": {"message": ...}}`）→ `LlmError::Protocol`；HTTP 非 2xx → `LlmError::Http { status, body }`（body 边读边丢、上限 4 KiB，`ERROR_BODY_LIMIT`）。
- 流在未收到 `finish_reason` 时 EOF：按正常结束处理（`finish_reason` 为空串），与 gochat 行为一致。
- 客户端把流归一化为 `Chunk`：`Content` / `Thinking` / `ToolCall` 逐个发出，结束时发一次 `Done { finish_reason, usage }`。

### 6.4 内置客户端

```rust
pub struct OpenAi { /* base_url, api_key, model, timeout, thinking, echo_reasoning */ }
impl OpenAi {
    pub fn new(model: impl Into<String>) -> Self;
    pub fn from_env() -> Self;                        // RICE_* 三件套
    pub fn base_url(self, url: impl Into<String>) -> Self;
    pub fn api_key(self, key: impl Into<String>) -> Self;
    pub fn timeout(self, d: Duration) -> Self;
    pub fn thinking(self, on: bool) -> Self;
    pub fn echo_reasoning(self, on: bool) -> Self;    // 历史是否回传 reasoning_content
}
impl Llm for OpenAi { /* ... */ }
```

`Agent` 的 `.model/.base_url/.api_key/.timeout/.thinking/.echo_reasoning` 与内置客户端共用同一份配置；显式 `.llm(...)` 时这些字段只用于 `ChatRequest` 的 `model`/`temperature`/`thinking`。

## 七、传输层与 WASM

### 7.1 目标与边界

- 目标矩阵：native（macOS/Linux/Windows）+ `wasm32-unknown-unknown`（浏览器）。
- 内核只依赖 `futures`、`std`、`serde`，**公开 API 不出现 tokio 类型**；native 传输内部可用 tokio/reqwest。
- 传输层唯一职责：把 `ChatRequest` 编码为 HTTP 请求、返回字节流 + 状态码。SSE 解码与消息转换不依赖平台。

```rust
// 内部 trait，不对外暴露
#[async_trait]
pub(crate) trait Transport: Send + Sync {
    async fn post(&self, url: &str, headers: Vec<(String, String)>, body: Vec<u8>,
                  cancel: &Cancel, timeout: Duration)
        -> Result<ByteStream, LlmError>;
}
pub(crate) type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, LlmError>> + Send>>;
```

- native：`reqwest`（rustls、stream、json）；取消用 `tokio::select!` + 丢弃响应流；超时用 `reqwest::RequestBuilder::timeout`。
- wasm：`web-sys` 的 `fetch` + `Response::body().get_reader()`（`ReadableStreamDefaultReader`）读字节块；取消/超时用 `AbortController`（`fetch` 的 `signal`）；`wasm-bindgen-futures` 驱动。

### 7.2 WASM 硬约束

| 约束 | 处理 |
|---|---|
| 无 `std::time::Instant` / `SystemTime` | 统一用 `web-time`（native 透传 std，wasm 走 `performance.now` / `Date`） |
| 浏览器无线程、无 tokio runtime | 内核不 spawn、不用 tokio；只用 `futures` 与 `std::sync`（单线程下 `Mutex` 可用）；`Cancel` 自实现（`AtomicBool` + `Waker` 列表，约 30 行） |
| `Send + Sync` 边界 | 核心 trait 一律保持 `Send + Sync`（wasm 单线程照样编译），不在核心里使用 `Rc` |
| 无 shell | `tools::Bash` 以 `#[cfg(not(target_arch = "wasm32"))]` 排除 |
| 超时边界 | native 的 reqwest 超时覆盖整个请求（含响应体）；wasm 的 `AbortController` + 定时器覆盖 fetch 建立连接与响应头，流式响应体读取依赖取消令牌 |
| `getrandom` | 启用 `wasm_js` feature 以生成 run id |
| CORS | 浏览器直连模型端点需端点允许跨域（或宿主走同源代理）；这是浏览器约束，文档注明 |
| 二进制体积 | wasm 目标下 reqwest/tokio 不进依赖图；核心 + serde + futures 为体积主体 |

### 7.3 依赖清单（保持最小）

- 核心：`serde`、`serde_json`、`futures`、`async-trait`、`web-time`、`getrandom`
- native：`reqwest`（`default-features = false`，`rustls-tls`、`json`、`stream`；进程级 `OnceLock` 共享连接池）、`tokio`（`io-util`、`macros`、`process`、`rt`、`sync`、`time`，供 Bash、图片读取与传输内部使用；`sync` 原先靠 reqwest 间接启用，关闭 `openai` 后必须显式声明）、`libc`（unix 进程组）
- wasm：`wasm-bindgen`、`wasm-bindgen-futures`、`js-sys`、`web-sys`（`Request`、`RequestInit`、`Response`、`ReadableStream`、`ReadableStreamDefaultReader`、`AbortController`、`AbortSignal`、`Headers`、`Window`）
- dev：`tokio`（`rt-multi-thread`、`macros`、`time`、`io-util`、`net`）

**feature 边界**：`default = ["openai", "control", "subagent"]`，三者互不隐含（`subagent = ["control"]`）。

| feature | 打开后多出 | 关闭后消失 |
|---|---|---|
| `openai` | `reqwest`、wasm 绑定、`OpenAi` 客户端 | 传输层与内置客户端；不注入 `Llm` 时 `run()` 返回 `Error::Config`，`rice` 二进制因 `required-features` 不构建 |
| `control` | `Registry` / `RunHandle` / `Status` 状态机、`Agent::registry()` | 控制平面类型与方法整体消失（`RunId` / `TaskId` 仍保留，事件与 `Outcome` 照常带 id） |
| `subagent` | `subagent` 模块与 `SubAgent` 工具 | 子代理协议 |

`tokio` 不属于任何 feature：Bash（`tokio::process`）与图片读取（`spawn_blocking`）依赖它，所以 native 侧始终存在。实测依赖规模（`cargo tree -e normal`）：默认 133 个 crate，`--no-default-features` 39 个，差额 94 个全部来自内置 HTTP 客户端。
- 不使用：tokio 全量、hyper、anyhow、thiserror、tracing、uuid（run id 用 `getrandom` 8 字节转 16 位 hex，与 goagent 格式一致）

## 八、模块结构

```text
rice/
├── Cargo.toml
├── README.md / DESIGN.md / USAGE.md / TOOL_GUIDE.md / HOOK_GUIDE.md / CLI.md / AGENTS.md
├── src/
│   ├── lib.rs          # 平铺重导出全部公共类型；pub use async_trait::async_trait
│   ├── agent.rs        # Agent builder + run() 主循环
│   ├── message.rs      # Message / Role / Part / ToolCall / ToolSpec / Usage
│   ├── event.rs        # Event / StopReason
│   ├── error.rs        # Error / Failure / LlmError / BoxError
│   ├── hook.rs         # LoopHook / HookResult / BeforeLlm / AfterLlm / AbortReason
│   ├── tool.rs         # Tool / ToolOutcome / ToolExecutor / Toolbox
│   ├── suspend.rs      # ExternalInputRequest
│   ├── context.rs      # RunCx / Extensions / Cancel
│   ├── runtime.rs      # Registry / RunHandle / Status（feature: control）/ RunId / TaskId
│   ├── llm/
│   │   ├── mod.rs      # Llm / ChatRequest / Chunk / LlmStream / OpenAi
│   │   ├── openai.rs   # 线格式转换 + 累积器 + 请求构建
│   │   └── sse.rs      # 纯同步 SSE 解码器
│   ├── transport/
│   │   ├── mod.rs      # Transport trait + cfg 选择
│   │   ├── native.rs   # reqwest
│   │   └── wasm.rs     # fetch + ReadableStream
│   ├── subagent.rs     # SubAgentRequest / Receipt / Dispatcher / SubAgent 工具（feature: subagent）
│   ├── tools/
│   │   ├── mod.rs      # 导出 Bash
│   │   └── bash.rs     # Bash 工具（native only）
│   └── bin/
│       └── rice.rs     # 全局命令 CLI（问题/思考/工具/最终答案）
├── tests/
│   ├── cli.rs          # CLI 端到端测试（回环服务验证 AGENTS.md 注入）
│   ├── live.rs         # 真实端点集成测试（RICE_BASE_URL 门控，默认跳过）
│   └── session_persistence.rs  # 会话落盘/恢复契约（脚本化 Llm，不触网）
├── examples/
│   ├── stream.rs       # 事件流打印
│   ├── custom_tool.rs  # 自定义工具 + 挂起授权 + 恢复
│   ├── hooks.rs        # 钩子
│   ├── subagent.rs     # 子代理派发
│   ├── usage_guide.rs  # 《Rice 使用指南》配套示例
│   ├── tool_guide.rs   # 《工具开发指南》配套示例（--check 离线自检）
│   ├── hook_guide.rs   # 《钩子开发指南》配套示例（--abort / --fail 离线自检）
│   ├── session.rs      # 会话持久化：JSONL 追加落盘 + 重放恢复
│   └── browser/        # 浏览器 wasm 示例（独立 crate）
└── .agents/skills/     # 与三份指南同源的项目技能：rice-usage / rice-tool-dev / rice-hook-dev
```

依赖方向（单向，无环）：`message/event/error` ← `tool/hook/suspend/context` ← `llm` ← `agent`；`runtime` 仅被 `agent` 与宿主使用；`subagent` 只依赖 `tool`；`tools::bash` 只依赖 `tool`。`subagent` 不引用 `agent` 内部，内核不感知子代理——与 goagent 的分层一致，只是用模块边界而非独立包表达。

## 九、测试结构

默认 `cargo test` 不触网，共 124 个测试（118 个库测试 + 3 个 CLI 单元测试 + 1 个 CLI 端到端测试 + 1 个未设 `RICE_BASE_URL` 时直接通过的 live 测试 + 1 个会话持久化集成测试）+ 1 个文档测试，按职责分布：

1. **协议层单元测试**（`llm/sse.rs`、`llm/openai.rs`）：
   - `sse` 解码器：分片边界（跨 chunk 行、CRLF、多字节字符切断、注释行、`[DONE]`）、单行超 1 MiB 被拒、上限内的长行仍可解码。
   - `openai` 累积器与请求构建：工具调用增量按 index 合并、`id/name` 覆盖、`arguments` 追加、`finish_reason` 不被尾帧清空、usage 尾帧、refusal、`reasoning_content` / `reasoning` 双字段、`enable_thinking` 开关、`echo_reasoning` 开关、消息线格式映射。
2. **内核 golden 测试**（`agent.rs`）：mock `Llm` 返回脚本化 `Chunk` 序列（`futures::stream::iter`），断言：
   - 事件序列与 5.3 基线逐项一致；
   - 每轮消息追加与 `Outcome::messages` 内容；
   - 工具错误文本、未注册工具文本、参数解析失败文本；
   - 钩子优先级/稳定排序/Append/Abort/Fail/LIFO Abort 触发条件；
   - 挂起时序与恢复（`resume` 补 tool 消息后跑完）；
   - `max_iterations`、取消令牌、工具索引越界转协议错误、`resume` 带图片时另起 user 消息、等待者 drop 后摘除 waker、tool 配对规范化（补孤儿、丢无出处、钩子打断后归拢）、空 content 的线格式补空串、Registry 状态机（Pending/Running/Completed/Failed/Cancelled、`by_task` 优先级、`fail/complete` 仅 Pending、终态保留与复用报错）、`Failure` 的 `messages` 角色序列与 `into_parts()`。
3. **goagent 41 个测试的对应实现**（另含 Rust 侧补充测试：SSE EOF 刷新、工具间取消等）：`agent_test` → `agent.rs`、`events_test` → `event.rs`、`runtime_test` → `runtime.rs`、`runtimevalue_test` → `context.rs`、`subagent_test` → `subagent.rs`、`bash_test` → `tools/bash.rs`。
4. **集成测试**：`tests/session_persistence.rs` 用脚本化 `Llm` 跑两轮会话，断言 JSONL 只增量落盘、system 不重复、`reasoning` 被剥离；`tests/cli.rs` 起本机回环 HTTP 服务，运行 `rice` 二进制并断言工作目录 `AGENTS.md` 被作为 `system` 消息注入；`tests/live.rs` 仅在设置了 `RICE_BASE_URL` 时请求真实 OpenAI 兼容端点并断言流式输出，未设置时直接跳过。
5. **诊断探针**（`tests/wait_probe.rs`，两个 `#[ignore]` 测试）：对比 `Child::wait()` 与 `try_wait` 轮询在多 runtime 并发 / 单 runtime 串行下的耗时，用来固定 5.2「子进程等待」那条结论；默认不跑，`cargo test --test wait_probe -- --ignored --nocapture` 手动执行。
6. **wasm 编译检查**：`cargo check --target wasm32-unknown-unknown --lib` 与 `examples/browser` 的 wasm check 保证传输层与内核在无 tokio 目标下可编译；浏览器内的真实网络行为属于外部环境验证，见第十一章。

## 十、设计决策

1. **crate 名 `rice`**（lib 名 `rice`，CLI 名 `rice`），环境变量前缀 `RICE_`。
2. **内置默认端点** `http://localhost:11434/v1` + 默认模型 `minicpm-v4.6:latest`，沿用 goagent 的零配置本地 Ollama 体验；环境变量 `RICE_BASE_URL` / `RICE_API_KEY` / `RICE_MODEL` 覆盖，builder 方法优先级最高。
3. **`enable_thinking` 默认 `true`**（对齐 goagent 流式默认开启思考）；严格 OpenAI 端点不接受该字段时用 `.thinking(false)` 关闭。`reasoning_content` 回传默认开启（对齐 gochat 的多轮习惯），严格 OpenAI 端点用 `.echo_reasoning(false)` 关闭。
4. **CLI 以 `src/bin/rice.rs` 提供**（`[[bin]] name = "rice"`，可 `cargo install --path .` 安装），库本体保持最小；CLI 只依赖库的公开 API，启动时读取当前工作目录的 `AGENTS.md`（存在且非空时作为 system prompt）。
5. **共享传输连接池**：native 传输用进程级 `OnceLock<reqwest::Client>` 复用连接与 TLS 会话。它是不可变句柄，不构成"全局可变状态"，与"无全局单例"的约束不冲突。
6. **MSRV 1.88**：`rust-version` 取实测下限——`reqwest → url → icu_*` 的传递依赖要求 1.88，1.85 会在依赖解析阶段直接拒绝。
7. **feature 分层而非拆包**：`openai` / `control` / `subagent` 用 `cfg` 裁剪同一 crate 的公开面，不拆子 crate——依赖方向保持单向、调用面保持平铺；下游要更小的体积只需 `default-features = false` 后按需打开。
8. **失败即上下文**：错误类型不再只是标签，`Failure` 同时给出 `Error` 与中断时的快照，宿主不会因为一次失败丢掉整段会话；`From<Failure> for Error` 保留 `?` 的人体工学。
9. **项目内技能与指南同源**：`.agents/skills/rice-usage`、`rice-tool-dev`、`rice-hook-dev` 的 `references/` 分别对应 `USAGE.md`、`TOOL_GUIDE.md`、`HOOK_GUIDE.md` 的裁剪版，随指南同步维护。

## 十一、已知边界与外部依赖

- **wasm 构建产物生成**：`examples/browser` 需 `cargo build --target wasm32-unknown-unknown --release --lib` + `wasm-bindgen --target web --out-dir pkg --out-name rice_browser_demo`（或等价的 `wasm-pack build --target web --out-dir pkg`）生成 `pkg/`，再由静态服务器托管 `index.html`。
- **浏览器内已验证**：真实 Chrome（headless + CDP）加载 `index.html` 跑通：流式增量逐字追加（思考/内容）、`[完成]` 与用量输出；`fetch` 失败（连接拒绝/中断）、HTTP 非 2xx、SSE `error` 帧、流中 `AbortController` 取消均以 `[错误]` 收尾；wasm 传输层的超时分支（`模型请求超时`）与取消令牌分支（`模型请求传输失败: 请求已取消`）经导出探测确认。
- **CORS**：浏览器直连模型端点需端点允许跨域（Ollama 设 `OLLAMA_ORIGINS`），否则宿主经同源代理转发。
- **思考增量字段差异**：Ollama 的 OpenAI 兼容端点把思考增量放在 `delta.reasoning`，DeepSeek / vLLM 用 `delta.reasoning_content`；`WireDelta` 以 serde `alias` 同时接受两者。
- **单轮串行语义**：工具按模型给出的顺序串行执行，不做并发调度（对齐 goagent）；需要并发由工具自身或宿主 `SubAgentDispatcher` 承担。
- **默认工具仅 `Bash` 且仅 native**：wasm 目标下不存在 `tools::Bash`，宿主自行提供工具。
- **wasm 流式超时**：`timeout` 在 wasm 上覆盖 fetch 建连与响应头；响应体流式读取阶段只响应取消令牌，不单独计时。
