---
updated: 2026-12-24
---
## 目录
- 一、引入 [L7-L14]
  - feature 与裁剪 [L16-L28]
- 二、最小可运行示例 [L30-L54]
- 三、调用面速查 [L56-L56]
  - 3.1 入口 [L58-L67]
  - 3.2 Builder 方法 [L69-L85]
  - 3.3 Outcome 两态 [L87-L106]
  - 3.4 失败：`Failure` [L108-L118]
  - 3.5 错误类型 [L120-L131]
- 四、消息与上下文构造 [L133-L147]
- 五、模型配置 [L149-L149]
  - 5.1 默认值与环境变量 [L151-L164]
  - 5.2 内置 OpenAI 兼容客户端 [L166-L181]
  - 5.3 自定义模型客户端 [L183-L201]
- 六、工具接入 [L203-L246]
- 七、事件与流式输出 [L248-L248]
  - 7.1 13 种事件 [L250-L268]
  - 7.2 事件顺序基线 [L270-L279]
  - 7.3 会话 [L281-L299]
- 八、停下来问人 [L301-L322]
- 九、取消 [L324-L338]
- 十、控制平面 Registry [L340-L363]
  - 10.1 状态机 [L365-L367]
  - 10.2 RunHandle 方法 [L369-L378]
- 十一、多 Agent：内核只给登记表 [L380-L421]
  - 技能：`skill` 与 `SkillRegistry` [L423-L454]
- 十二、WASM 目标 [L456-L460]
- 十三、常见坑 [L462-L470]
- 十四、配套示例 [L472-L500]

# Rice 使用指南

面向库使用者的说明：如何引入、配置、发起运行、读事件、处理终局、问人、取消、登记多个实例。所有 API 以当前 `src/` 为准，可运行示例在 `examples/usage_guide.rs`。

相关文档：命令行见 [CLI.md](CLI.md)，工具开发见 [TOOL_GUIDE.md](TOOL_GUIDE.md)，钩子见 [HOOK_GUIDE.md](HOOK_GUIDE.md)，设计取舍见 [DESIGN.md](DESIGN.md)，宿主侧文件会话实现参考见 [DESIGN-SESSION.md](DESIGN-SESSION.md)。

## 一、引入

```toml
[dependencies]
rice = { path = "../rice" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] } # 宿主自己的异步入口
serde_json = "1"     # 自定义工具时解析参数
```

### feature 与裁剪

| feature | 默认 | 作用 |
|---|---|---|
| `openai` | 开 | 内置 HTTP 客户端（含 wasm 绑定）；关闭后必须自己实现 `Llm` |
| `control` | 开 | `Registry` / `RunHandle` / `Status` 控制平面与 `Agent::registry()` |
| `tools` | 关 | 参考工具集：`tools::file` 六个文件工具、`tools::task`（`task_write`/`task_list`）、`tools::ask_user`（`ask_user`）、`Toolkit` 与 `Preset`、`tools::limits`/`memory`；native 侧启用 `regex`/`globset`/`image` 可选依赖。`tools::error`/`hash`/`state`/`path` 始终编译 |

只要纯循环内核：

```toml
rice = { path = "../rice", default-features = false }
```

## 二、最小可运行示例

```rust
use rice::{Agent, Bash, Outcome};

#[tokio::main]
async fn main() -> Result<(), rice::Error> {
    let out = Agent::ask("当前目录下有哪些文件？")
        .tool(Bash::new())
        .run()
        .await?;

    match out {
        Outcome::Answer { text, .. } => println!("{text}"),
        Outcome::Stopped { request, detail, .. } => match (request, detail) {
            (Some(req), _) => println!("需要人回答: {req:?}"),
            (None, Some(reason)) => println!("中止: {reason}"),
            (None, None) => println!("已停止"),
        },
    }
    Ok(())
}
```

默认连本机 Ollama（`http://localhost:11434/v1`、模型 `minicpm-v4.6:latest`），不配任何东西就能跑。

## 三、调用面速查

### 3.1 入口

| 方法 | 语义 |
|---|---|
| `Agent::ask(text)` | 新对话，以一条 user 消息开始 |
| `Agent::resume(messages)` | 接续既有消息序列（换进程、补答复、续跑都走它） |
| `run()` | 等价于 `run_with(&mut MemorySession::default())`：这次对话不存 |
| `run_with(&mut session)` | 用给定 `Session` 承载；内核只在「这一轮确定成功」之后 `append` |

两者都返回 `Result<Outcome, Failure>`。

### 3.2 Builder 方法

| 方法 | 作用 |
|---|---|
| `.system(text)` | 追加一条 system 消息（多轮续聊时上一次已含 system，不要重复加） |
| `.history(messages)` | 追加起始历史 |
| `.image(path)` | 本轮附一张图（读失败在运行前报 `Error::Config`） |
| `.tool(impl Tool)` | 注册工具 |
| `.executor(impl ToolExecutor)` | 整体替换工具执行器（替代内置 `Toolbox`，此时 `.tool(...)` 不再生效） |
| `.hook(impl LoopHook)` | 注册循环钩子，可多个，按优先级执行 |
| `.on_event(fn(Event))` | 订阅事件；重复调用只保留最后一个闭包 |
| `.value(T)` | 注入任意 `Send + Sync` 值，以类型为键，工具/钩子内 `cx.get::<T>()` 取 |
| `.model/.base_url/.api_key/.temperature/.timeout/.max_iterations/.thinking/.echo_reasoning` | 模型与循环参数 |
| `.llm(impl Llm)` | 自定义模型客户端 |
| `.registry(Registry)` | 注入控制平面（`control`），运行即登记 |
| `.run_id(id)` | 指定本次运行 ID，默认自动生成 `rt-<16 hex>` |
| `.cancel(Cancel)` | 外部取消令牌 |

### 3.3 Outcome 两态

```rust
pub enum Outcome {
    Answer { text: String, messages: Arc<[Message]>, usage: Usage, run_id: RunId },
    Stopped {
        reason: StopReason,
        request: Option<ExternalInputRequest>,
        detail: Option<String>,
        messages: Arc<[Message]>,
        usage: Usage,
        run_id: RunId,
    },
}
```

- `Answer`：模型给出了最终答案。`answer()` / `messages()` / `usage()` / `run_id()` 是两态共有的取值方法。
- `Stopped`：没给出最终答案。`stop()` 给 `StopReason`（`Finished` / `ToolLoop` / `MaxIterations` / `Error` / `NeedsInput` / `HookAbort`），`request()` 给问人单据，`detail()` 给中止或失败说明。

**怎么写判断**：`Stopped` 且 `request().is_some()` 是「等你回答」；`detail().is_some()` 是「有原因的中止（钩子/错误）」；都不是就是自然停下。

### 3.4 失败：`Failure`

`run()` / `run_with()` 的 Err 是 `Failure`，错误与失败那一刻的完整上下文绑在一起：

| 方法 | 返回 |
|---|---|
| `error()` | `&Error` |
| `messages()` | 失败时已累积的全部消息（含 system、历史、已完成的往返） |
| `into_parts()` | `(Error, Arc<[Message]>)` |

只想把错误往上抛时 `?` 会经 `From<Failure> for Error` 丢掉上下文；要留历史就别用 `?`，改用 `into_parts()`。

### 3.5 错误类型

| `Error` 变体 | 何时 |
|---|---|
| `MaxIterations` | 达到 `.max_iterations(...)` 仍无最终答案 |
| `Cancelled` | 运行被取消 |
| `HookFailed(String)` | 钩子返回 `HookResult::Fail` |
| `Llm(LlmError)` | 模型调用失败；`LlmError` 四态：`Http{status, body}` / `Transport` / `Protocol` / `Timeout` |
| `Config(String)` | 配置或输入错误（如读图失败） |
| `State(String)` | 控制平面状态错误（ID 冲突、终态复用等） |

`Error` 是 `#[non_exhaustive]`：下游匹配必须带 `_` 兜底。

## 四、消息与上下文构造

```rust
use rice::Message;

Message::system("你是...");
Message::user("问题");
Message::assistant("回答");
Message::tool("call_id", "工具结果");     // 必须与对应 tool_call.id 配对
Message::images(vec![/* Part::Image */]); // 图片通道：本轮工具产出的图片作为一条 user 消息
```

- `messages()` 返回 `Arc<[Message]>`，内核与事件共享同一份载荷，克隆不复制消息体。
- 每次请求前内核会对**副本**做 tool 配对规范化：assistant 后必须紧跟同 id 的 tool 结果，缺结果补 `工具调用未执行: 会话在结果返回前中断`，无出处的 tool 消息丢弃。内核自己的 `messages` 与事件流不被改写。
- 图片通道上限：单图 10 MiB、长边压到 512，超出压成 JPEG；`read` 读图需 `.with_image_reading(true)`（`Toolkit`）。

## 五、模型配置

### 5.1 默认值与环境变量

| 项 | 默认 | 覆盖方式 |
|---|---|---|
| 端点 | `http://localhost:11434/v1`（本机 Ollama） | `.base_url(...)` 或 `RICE_BASE_URL` |
| 模型 | `minicpm-v4.6:latest` | `.model(...)` 或 `RICE_MODEL` |
| 密钥 | `ollama` | `.api_key(...)` 或 `RICE_API_KEY` |
| 温度 | `0.7` | `.temperature(...)` |
| 单次请求超时 | `600s` | `.timeout(...)` |
| 最大思考轮数 | `30` | `.max_iterations(...)` |
| 思考模式 | 开启 | `.thinking(...)` |
| 回传推理内容 | 开启 | `.echo_reasoning(...)` |

优先级：builder > 环境变量 > 默认值；环境变量为空串视为未设置，在 `run()` 时读取。`timeout` 是单次模型请求的上限，不是整次运行的墙钟上限；工具超时由工具自己管（`Bash` 默认 120s）。

### 5.2 内置 OpenAI 兼容客户端

```rust
use std::time::Duration;
use rice::{Agent, OpenAi};

let llm = OpenAi::new("qwen3.5:2b")
    .base_url("http://localhost:11434/v1")
    .api_key("ollama")
    .timeout(Duration::from_secs(120))
    .thinking(false);

let out = Agent::ask("你好").llm(llm).run().await?;
```

`OpenAi::from_env()` 从三个 `RICE_*` 环境变量取默认值；`.echo_reasoning(bool)` 控制是否把 `reasoning_content` 回传进下一轮。客户端按 SSE 解码，服务端未返回 `usage` 时事件里的 `usage` 为 `None`。

### 5.3 自定义模型客户端

```rust
use rice::{ChatRequest, Llm, LlmError, LlmStream};

struct MyLlm;

#[async_trait::async_trait]
impl Llm for MyLlm {
    async fn stream(&self, req: ChatRequest) -> Result<LlmStream, LlmError> {
        // 返回 Chunk 的增量流：思考增量 / 文本增量 / 工具调用增量 / 结束
        todo!()
    }
}

let out = Agent::ask("你好").llm(MyLlm).run().await?;
```

`Llm` 只有一个方法，返回增量流；接非 OpenAI 兼容端点时把 SDK 自己封一层即可。

## 六、工具接入

```rust
use rice::{BoxError, RunCx, Tool, ToolResult};

struct Weather;

#[async_trait::async_trait]
impl Tool for Weather {
    fn name(&self) -> &str { "weather" }
    fn description(&self) -> &str { "查询指定城市天气" }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"]
        })
    }
    async fn execute(&self, _cx: &RunCx, args: serde_json::Value)
        -> Result<ToolResult, BoxError>
    {
        Ok(ToolResult::text(format!("{}：晴，22℃", args["city"].as_str().unwrap_or(""))))
    }
}

let out = Agent::ask("广州天气").tool(Weather).run().await?;
```

- `ToolResult` 三个出口：`text`（回传模型）、`images`（图片附件）、`request`（要人回答，运行就此收尾）；用 `ToolResult::text(...)` / `ToolResult::needs_input(...)` 构造。
- `supports_parallel()` 返回 `true` 表示只读，内核会把同一轮里的只读调用批到一批执行（`read` / `ls` / `grep` / `glob` / `skill` 已开启）。
- 单条结果超过 `TOOL_RESULT_MAX_CHARS`（25000 字符）由内核头尾截断；工具自己的分页预算（20000）必须更低。
- 参考工具集的 9 个工具、注入契约（`FileState` / `PermissionPolicy` / `TaskStore`）与文案模板见 [TOOL_GUIDE.md](TOOL_GUIDE.md)。

参考工具集一套装配：

```rust
use rice::tools::{Preset, Toolkit};

let agent = Toolkit::new(".")
    .preset(Preset::Standard)      // bash + 六个文件工具
    .install(Agent::ask("找出所有 TODO 并汇总"));
```

`Preset::Full` 再加 `task_write` / `task_list` / `ask_user`，注入 `skills(registry)` 时再加 `skill`。

## 七、事件与流式输出

### 7.1 13 种事件

| 事件 | 时机 / 载荷 |
|---|---|
| `ThinkingDelta(String)` | 思考增量（流式） |
| `ContentDelta(String)` | 回答文本增量（流式） |
| `ToolUseDelta(ToolCallDelta)` | 工具调用参数增量 |
| `ThinkingDone` | 思考阶段结束 |
| `TokenUsage { iteration, usage, duration }` | 每次 LLM 调用后 |
| `LoopEnd { iteration }` | 一轮 Think-Act 结束 |
| `ToolExecStart { name, call_id, args }` | 工具开始执行 |
| `ToolExecEnd { name, call_id, duration, success, result, error }` | 工具执行完成（问人路径不发） |
| `MessageAppended(Arc<Message>)` | 本次事务内新产生一条消息 |
| `NeedsInput(ExternalInputRequest)` | 工具要求人回答 |
| `FinalAnswer(String)` | 最终答案文本 |
| `Stop(StopReason)` | 每轮一次，终局再发一次 |
| `Complete(Arc<[Message]>)` | 所有终止路径各一次，带完整上下文 |

序列化形态 `{"type": "...", "data": ...}`，`type` 是变体名的 snake_case。

### 7.2 事件顺序基线

| 路径 | 顺序 |
|---|---|
| 正常轮 | `ThinkingDelta*` → `ThinkingDone` → `ContentDelta*` → `TokenUsage` → `LoopEnd` →（有工具时）`ToolExecStart` / `ToolExecEnd` → 下一轮 |
| 最终轮 | … → `FinalAnswer` → `Stop(Finished)` → `Complete` |
| 问人 | … → `NeedsInput` → `Stop(NeedsInput)` → `Complete`（无 `ToolExecEnd`） |
| 错误 / 中止 | … → `Stop(Error \| HookAbort \| MaxIterations)` → `Complete` |

`MessageAppended` 是通知，不是提交：**不要在 `on_event` 里持久化**，逐条落盘等于逐条提交，失败轮会留下脏数据。要存，用 `Session`。

### 7.3 会话

```rust
use rice::{Agent, Identity, MemorySession};

let mut session =
    MemorySession::new(Identity::Human("ray".into()), Identity::Agent("rice".into()))?
        .with_workdir(".");

let out = Agent::ask("先看看 Cargo.toml")
    .run_with(&mut session)
    .await?;
```

`Session` trait 六个成员：`id()` / `workdir()` / `sponsor()` / `responder()` / `append(&Message)` / `get() -> Vec<Message>`。协议上**不做**批量追加、按区间读取、回滚——那会逼出部分提交，而事务语义正是要避免它。

- `MemorySession`：进程内，跑完即弃；`run()` 的默认载体。
- 宿主侧落盘实现：内核不内置 `FileSession`；`DESIGN-SESSION.md` 给出宿主侧参考规范（`.agents/sessions/` 下每会话一个 JSONL、崩溃残行处理、按 id 反向读恢复），`examples/session.rs` 给出最小可运行范例。
- 宿主也可自己实现 `Session`（远程、加密、共享存储），内核不知道差别。

## 八、停下来问人

工具需要人给一个输入（授权、选择）时返回 `ToolResult::needs_input(request)`，内核把这次运行**正常收尾**：

```rust
use rice::{Agent, ExternalReply, Message, Outcome};

if let Outcome::Stopped { request: Some(req), messages, .. } = out {
    // req.details 自带 UI 需要的全部信息（问题列表、授权范围…）
    let reply = ExternalReply::approve();           // 或 ::answer("…") / ::deny("理由") / ::cancel()
    let mut history: Vec<Message> = messages.to_vec();
    history.push(Message::tool(&req.tool_call_id, reply.as_tool_text()));
    let out = Agent::resume(history).run().await?;
}
```

要点：

- **没有暂停/恢复机制**：这次 run 已经结束，宿主补一条 tool 消息再起一次。所以不存在跨进程等待，也没有挂起状态要存。
- `ExternalReply` 只有两个字段：`approved` 与 `answer`。**取消不是暂停**，取消就是一次回答（`approved = false`），模型据此决定下一步。
- `as_tool_text()` 把回答转成回灌给模型的那条 tool 文本（`用户已授权` / `用户未授权：理由` 等）。
- `ask_user` 工具是这套协议的一个实现，`details` 的形态是 `{"questions":[{"id","header","question","options":[{"label","description"}]}]}`，每题 2–3 个互斥选项，界面自动附「其他」自由输入。

## 九、取消

```rust
use rice::{Agent, Cancel};

let cancel = Cancel::new();
let c2 = cancel.clone();
tokio::spawn(async move { c2.cancel() });

let out = Agent::ask("...").cancel(cancel).run().await;
```

- 取消是协作式的：模型请求、工具执行、钩子都在检查点看 `cx.is_cancelled()` / `cx.cancelled().await`。
- 工具间取消立即生效：正在跑的工具不会被强杀，但下一次检查点返回 `Error::Cancelled`，`Failure` 带上下文。
- 控制平面的 `RunHandle::cancel()` 与 `.cancel(Cancel)` 是同一条路径。

## 十、控制平面 Registry

```rust
use rice::{Agent, Registry};

let reg = Registry::new();
let run = Agent::ask("...").registry(reg.clone()).run_id("rt-0001").run();

if let Some(h) = reg.get("rt-0001") {
    h.cancel();
    h.done().await;
}

let out = run.await?;
reg.unregister("rt-0001");
```

| 方法 | 语义 |
|---|---|
| `register(id)` | 登记并返回句柄；同 ID 非终态幂等，终态报错 |
| `get(id)` / `list()` / `unregister(id)` | 查询与摘除（宿主负责摘除） |
| `complete(id, result)` / `fail(id, reason)` | 只对 `Pending` 生效 |

不注入 `registry` 也能运行，只是不登记。

### 10.1 状态机

`Pending` → `Running` → `Completed` / `Failed` / `Cancelled`。内核在 `run()` 开始时预登记并进入 `Running`，收尾按「取消优先 → 错误 → 完成」结算；终态条目保留、ID 不可复用。

### 10.2 RunHandle 方法

| 方法 | 说明 |
|---|---|
| `id()` / `status()` | 标识与当前状态 |
| `started_at()` / `ended_at()` | 进入 `Running` / 终态的时间 |
| `done()` | 等待进入终态，可多次 `await` |
| `reason()` | `fail` 写的原因；`Pending` 被取消时为 `"cancelled"` |
| `result()` | 宿主 `complete` 写入的结果 |
| `cancel()` | 取消；幂等，终态无操作 |

## 十一、多 Agent：内核只给登记表

rice 没有「子代理」，也没有 `subagent` / `collect_results` 工具。派发、收集、编排都是应用层的事。

内核提供两件东西，够应用层自己搭任何一种编排：

- `Registry`（§十）：登记、查询、取消并行实例；状态由内核自己结算（`Pending` → `Running` → 终态），宿主只在「登记了却没跑」时用 `Registry::complete/fail`。
- `Session`（§七 7.3）：每个实例一条独立会话线，跨重启按会话恢复。

```rust
use std::sync::Arc;

use rice::{Agent, Identity, MemorySession, Registry};

let reg = Registry::new();
let cwd = std::env::current_dir()?;

let mut handles = Vec::new();
for (i, job) in ["统计 src 行数", "列出 TODO"].into_iter().enumerate() {
    let id = format!("job-{i}");
    let mut session =
        MemorySession::new(Identity::Human("ops".into()), Identity::Agent(id.clone()))?
            .with_workdir(cwd.clone());
    reg.register(&id)?;                                  // 可选：不登记也能跑，只是查不到
    let reg2 = reg.clone();
    handles.push(tokio::spawn(async move {
        let out = Agent::ask(job)
            .registry(reg2.clone())      // builder 全部在 run_with 之前
            .run_id(id.clone())
            .run_with(&mut session)
            .await;
        reg2.unregister(&id);            // 摘除由宿主做
        out
    }));
}

for h in reg.list() { println!("{} {:?}", h.id(), h.status()); }   // 任何时刻都能查
for h in handles { let _ = h.await; }
```

- 树状子代理（父派发、子回灌）与职责驱动编排，都在这两件之上由应用层实现：一个 `Tool` + 自己的句柄表 + 调度策略。
- 想让模型看到「其他实例跑到哪了」，写一个读 `Registry` 的只读工具即可，不占本库的工具名。判据见 `DESIGN.md` §九。

### 技能：`skill` 与 `SkillRegistry`

技能机制在内核，目录扫描与 frontmatter 解析归宿主。宿主实现 `SkillRegistry`，既可自己拼目录进 system prompt，也可让模型用 `skill` 工具按名字取正文：

```rust
use std::sync::Arc;

use rice::{BoxError, SkillDoc, SkillRegistry, SkillSummary, SkillTool};

struct MySkills;

impl SkillRegistry for MySkills {
    fn get(&self, name: &str) -> Result<Option<SkillDoc>, BoxError> {
        Ok(Some(SkillDoc {
            name: name.to_string(),
            instructions: "# 步骤\n1. ...".to_string(),
            resources: vec!["references/api.md".to_string()],
            allowed_tools: vec!["read".to_string()],
        }))
    }
    fn catalog(&self) -> Vec<SkillSummary> { Vec::new() }
}

let out = Agent::ask("按技能给出的步骤做事")
    .tool(SkillTool::new(Arc::new(MySkills)))
    .run()
    .await?;
```

- 每次调用都返回全文（不去重）；超 20000 字符按头尾保留截断。
- 回执末尾附 `[可用资源：…]` 与 `[可用工具：…]`，资源文件让模型自己用 `read` 取。
- 取不到时回 `加载失败：…`，不当作错误抛出。

## 十二、WASM 目标

- `cargo check --target wasm32-unknown-unknown --lib` 可编译；传输层在 wasm 下用浏览器 `fetch` + `ReadableStream`，`AbortController` 处理超时与取消。
- `tools::Bash` 在 wasm 下不编译（浏览器无 shell），`file` / `ask_user` / `toolkit` 也仅 native；跨平台部分（`tools::error` / `hash` / `state` / `path`，`tools` feature 下还有 `task`）可用。
- `getrandom` 的 wasm 后端需要 `--cfg getrandom_backend="wasm_js"`；仓库 `.cargo/config.toml` 已配置，宿主自行引入时也要配。

## 十三、常见坑

1. 重复 `.on_event` 只生效最后一个，多路消费在单个闭包内分发。
2. `MessageAppended` 不能当提交用，持久化只走 `Session`。
3. 多轮续聊时上一轮 `messages` 已含 system，不要再 `.system()`。
4. 工具输出会进入上下文并在每轮重发，工具自己截断；内核再按 25000 字符兜底。
5. 问人之后不要重发原问题：补 `Message::tool(&req.tool_call_id, …)` 再 `Agent::resume(…)`。
6. 严格端点（DeepSeek 一类）对 tool 配对敏感，别绕过内核自己拼请求。
7. `.registry(...)` 注入后要自己 `unregister`，否则条目会一直留在表里。

## 十四、配套示例

| 示例 | 内容 | 运行 |
|---|---|---|
| `examples/usage_guide.rs` | 最小循环、事件订阅、工具与终局处理 | `cargo run --example usage_guide` |
| `examples/stream.rs` | 流式打印思考与回答增量 | `cargo run --example stream` |
| `examples/custom_tool.rs` | 自定义工具与 `cx.get` 取值 | `cargo run --example custom_tool` |
| `examples/tool_guide.rs` | 参考工具集装配（`Toolkit` / `Preset`） | `cargo run --example tool_guide` |
| `examples/hook_guide.rs` | 钩子优先级、Append / Abort / Fail | `cargo run --example hook_guide` |
| `examples/session.rs` | `run_with(&mut session)` 与会话恢复 | `cargo run --example session` |
| `examples/browser/` | wasm 目标演示 | 见目录内说明 |

真实端点运行示例：

```bash
RICE_MODEL=qwen3.5:2b cargo run --example usage_guide
```

真机集成测试（不设 `RICE_BASE_URL` 时各自跳过，不触网）：

```bash
RICE_BASE_URL=http://localhost:11434/v1 cargo test --test live            # 流式 + Outcome
RICE_BASE_URL=http://localhost:11434/v1 RICE_MODEL=minicpm-v4.6:latest \
  cargo test --features tools --test live_multi_agent -- --nocapture --test-threads=1
```

`live_multi_agent` 需要 `control`（`Registry`），其中 `ask_user` 那项另需 `tools`：整个文件在 `control` 关闭时不参与编译，单项在 `tools` 关闭时不参与编译，因此 5 种 feature 组合下 `--all-targets` 都能编译。

`live_multi_agent` 覆盖三件 mock 测不出来的事：并行两个实例共用一张登记表（运行中查到 `Running`、终态由内核结算）、`ask_user` 走到 `NeedsInput` 后补答复重起、已取消的令牌在启动前立刻停且失败仍带上下文。
