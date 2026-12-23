---
updated: 2026-12-23
---
## 目录
- 一、引入 [L40-L52]
  - feature 与裁剪 [L53-L68]
- 二、最小可运行示例 [L69-L99]
- 三、调用面速查 [L100-L103]
  - 3.1 入口 [L104-L110]
  - 3.2 Builder 方法 [L111-L137]
  - 3.3 Outcome 三态 [L138-L175]
  - 3.4 失败：Failure [L176-L204]
  - 3.5 错误类型 [L205-L227]
- 四、消息与上下文构造 [L228-L266]
- 五、模型配置 [L267-L268]
  - 5.1 默认值与环境变量 [L269-L282]
  - 5.2 内置 OpenAI 兼容客户端 [L283-L314]
  - 5.3 自定义模型客户端 [L315-L348]
- 六、工具接入 [L349-L366]
- 七、事件与流式输出 [L367-L370]
  - 7.1 14 种事件（13 种对齐 goagent + 1 种 rice 扩展） [L371-L391]
  - 7.2 事件顺序基线 [L392-L444]
  - 7.3 会话持久化（宿主职责） [L445-L473]
- 八、挂起与恢复 [L474-L520]
- 九、取消 [L521-L554]
- 十、控制平面 Registry [L555-L577]
  - 10.1 状态机 [L578-L594]
  - 10.2 RunHandle 方法 [L595-L607]
- 十一、子代理 SubAgent [L608-L656]
- 十二、WASM 目标 [L657-L664]
- 十三、常见坑 [L665-L681]
- 十四、配套示例 [L682-L694]

# Rice 使用指南

面向库使用者的完整说明：如何引入、配置、发起运行、读取事件、处理三种终局、挂起恢复、取消、控制平面与子代理。所有 API 以当前 `src/` 实现为准，配套可运行示例为 `examples/usage_guide.rs`。

相关文档：命令行用法见 [CLI.md](CLI.md)，工具开发见 [TOOL_GUIDE.md](TOOL_GUIDE.md)，钩子开发见 [HOOK_GUIDE.md](HOOK_GUIDE.md)，设计取舍见 [DESIGN.md](DESIGN.md)。

## 一、引入

```toml
[dependencies]
rice = { path = "../rice" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] } # 仅宿主自己的异步入口需要
serde_json = "1"     # 自定义工具时解析参数
async-trait = "0.1"  # 自定义 Tool / LoopHook / Llm 时使用
futures = "0.3"      # 自定义 Llm 时构造流
```

库本身不暴露 tokio 类型，核心只依赖 `futures`、`serde`、`serde_json`、`web-time`、`getrandom`。宿主使用任何异步运行时都可以驱动 `Agent::run()`。

### feature 与裁剪

| feature | 默认 | 作用 |
|---|---|---|
| `openai` | 开 | 内置 HTTP 客户端（含 wasm 绑定）；关闭后必须自己实现 `Llm` |
| `control` | 开 | `Registry` / `RunHandle` / `Status` 控制平面与 `Agent::registry()` |
| `subagent` | 开（隐含 `control`） | `subagent` 模块与 `SubAgent` 工具 |

只要纯循环内核：

```toml
rice = { path = "../rice", default-features = false }
```

实测依赖规模（`cargo tree -e normal`）：默认 133 个 crate，`default-features = false` 39 个，差额全在内置 HTTP 栈。关闭 `control` 后 `RunId` / `TaskId` 仍在，事件与 `Outcome` 照常携带运行 ID。

## 二、最小可运行示例

```rust
use rice::{Agent, Bash, Outcome};

#[tokio::main]
async fn main() -> Result<(), rice::Error> {
    let out = Agent::ask("当前目录下有哪些文件？")
        .system("你是简洁的助手；需要查看文件时使用 bash 工具。")
        .tool(Bash::new())
        .run()
        .await?;

    match out {
        Outcome::Answer { text, usage, .. } => {
            println!("{text}");
            println!("用量: {usage:?}");
        }
        Outcome::Suspended { request, .. } => println!("需要外部输入: {request:?}"),
        Outcome::Aborted { reason, .. } => println!("中止: {reason}"),
    }
    Ok(())
}
```

完整示例 `examples/usage_guide.rs` 额外演示了历史消息、事件回调、控制平面 `Registry` 的登记与查询：

```bash
cargo run --example usage_guide -- "请用 bash 查看当前目录下有哪些文件，然后简要总结"
```

## 三、调用面速查

`Agent` 是消费式 builder：每个方法接收 `self` 并返回 `Self`，`run()` 消费实例并执行完整循环。一次 `run()` 结束后实例不可复用，需要新开 `Agent`。

### 3.1 入口

| 方法 | 说明 |
|---|---|
| `Agent::ask(question)` | 新建对话，`question` 作为本轮用户消息追加在历史之后 |
| `Agent::resume(messages)` | 从已有上下文续跑，不追加新的用户消息；用于挂起恢复与多轮续跑 |

### 3.2 Builder 方法

| 方法 | 说明 |
|---|---|
| `.system(text)` | 设置系统提示，非空时作为第一条 `system` 消息 |
| `.tool(tool)` | 注册工具，可重复调用；使用内置 `Toolbox` 执行 |
| `.image(path)` | 附加本地图片，可重复调用；`run()` 时读取并并入末尾 user 消息（末尾非 user 则另起一条） |
| `.history(messages)` | 注入历史消息，置于当前问题之前；实现为前置拼接，多次调用时后调用的排在前面 |
| `.model(name)` | 设置模型名；默认取 `RICE_MODEL` 或内置默认值 |
| `.base_url(url)` | 设置端点基础地址（包含 `/v1`） |
| `.api_key(key)` | 设置 API 密钥 |
| `.temperature(f32)` | 采样温度，默认 `0.7` |
| `.timeout(Duration)` | 单次模型请求超时，默认 `600s` |
| `.max_iterations(usize)` | 最大思考轮数，默认 `30` |
| `.thinking(bool)` | 是否开启思考，默认 `true`；内置客户端为 `false` 时省略 `enable_thinking` 字段 |
| `.echo_reasoning(bool)` | 历史消息是否回传 `reasoning_content`，默认 `true`；严格 OpenAI 端点请关闭 |
| `.llm(llm)` | 注入自定义 `Llm` 客户端，跳过内置 OpenAI 兼容客户端 |
| `.executor(executor)` | 注入自定义 `ToolExecutor`，跳过内置 `Toolbox`；此时 `.tool()` 注册的工具不会生效 |
| `.hook(hook)` | 注册循环钩子，可重复调用；按 `priority()` 稳定升序执行 |
| `.on_event(f)` | 注册事件回调；只保留一个，重复调用会覆盖前一个 |
| `.value(v)` | 注入运行时上下文值，按类型为键；同类型后注入覆盖先注入 |
| `.registry(registry)` | 注入控制平面登记表；不注入则纯本地运行、不登记 |
| `.run_id(id)` | 指定本次运行实例 ID；默认自动生成 `rt-<16 位十六进制>` |
| `.task_id(id)` | 指定任务归属 ID；默认等于 `run_id` |
| `.cancel(token)` | 注入取消令牌 |
| `.run()` | 执行完整循环，返回 `Result<Outcome, Failure>` |

### 3.3 Outcome 三态

```rust
pub enum Outcome {
    Answer {
        text: String,
        messages: Arc<[Message]>,
        usage: Usage,
        run_id: RunId,
    },
    Suspended {
        request: ExternalInputRequest,
        messages: Arc<[Message]>,
        usage: Usage,
        run_id: RunId,
    },
    Aborted {
        reason: String,
        messages: Arc<[Message]>,
        usage: Usage,
        run_id: RunId,
    },
}
```

辅助方法：

| 方法 | 行为 |
|---|---|
| `outcome.answer()` | 仅 `Answer` 返回 `Some(&str)` |
| `outcome.messages()` | 三种终局都返回完整上下文 `&Arc<[Message]>` |
| `outcome.usage()` | 返回累计 `Usage`（跨轮累加） |
| `outcome.run_id()` | 返回本次运行 ID |
| `outcome.stop()` | `Suspended` 映射为 `StopReason::Suspended`；`Answer` 与 `Aborted` 均映射为 `StopReason::Finished` |
| `outcome.suspended()` | 仅 `Suspended` 返回 `Some(&ExternalInputRequest)` |

`MaxIterations`、取消、钩子失败等都不是 `Outcome`，而是 `Err(Failure)`。

### 3.4 失败：`Failure`

`Failure` 把错误和中断那一刻的上下文一起带回来，宿主不必因为一次失败丢掉整段会话：

```rust
pub struct Failure { /* error: Error, messages: Arc<[Message]> */ }

impl Failure {
    pub fn error(&self) -> &Error;                      // 具体错在哪
    pub fn messages(&self) -> &[Message];               // 中断时的完整上下文
    pub fn into_parts(self) -> (Error, Arc<[Message]>); // 两个都要时一次取走
}
```

```rust
match Agent::ask("…").tool(Bash::new()).run().await {
    Ok(out) => { /* 三态处理 */ }
    Err(failure) => {
        // 半截会话照样可以落盘，下次接着聊
        persist(failure.messages());
        eprintln!("失败: {}（已保留 {} 条消息）", failure.error(), failure.messages().len());
    }
}
```

- 配置阶段失败（没注入 `Llm`、`Registry` ID 冲突、历史构建失败）时 `messages()` 为空。
- `impl From<Failure> for Error`：函数签名仍写 `Result<_, Error>` 时用 `?` 可以直接传播，代价是丢上下文。
- `Failure` 实现了 `Display` 与 `std::error::Error`，`source()` 指向内部 `Error`。

### 3.5 错误类型

| 变体 | 含义 | Display 文案 |
|---|---|---|
| `Error::MaxIterations` | 达到最大思考轮数仍未得到最终答案 | `达到最大思考轮数，仍未得到最终答案` |
| `Error::Cancelled` | 运行被取消 | `运行已取消` |
| `Error::HookFailed(String)` | 钩子返回 `HookResult::Fail` | `钩子执行失败: <原因>` |
| `Error::Llm(LlmError)` | 模型调用失败 | 见下表 |
| `Error::Config(String)` | 配置或输入错误（如图片读取失败） | 原始消息 |
| `Error::Llm(LlmError::Protocol(..))` | 端点返回异常数据（SSE 解析失败、工具索引超出单轮上限 64） | 原始消息 |
| `Error::State(String)` | 控制平面状态错误（ID 冲突、终态复用等） | 原始消息 |

`LlmError` 四种（HTTP 错误体在传输层边读边丢，最多保留 4 KiB）：

| 变体 | 含义 | Display 文案 |
|---|---|---|
| `Http { status, body }` | 服务端返回非 2xx | `模型服务返回错误 HTTP <status>: <body>` |
| `Transport(String)` | 网络或传输层错误 | `模型请求传输失败: <msg>` |
| `Protocol(String)` | SSE / JSON 解析失败或流内 `error` 帧 | `模型响应协议错误: <msg>` |
| `Timeout` | 请求超时 | `模型请求超时` |

工具执行失败不会直接变成 `Err(Error)`：内核把它转成一条 `role=tool` 的 `工具执行失败: <原因>` 消息回传给模型，循环继续。只有模型持续失败直到轮数耗尽才返回 `Error::MaxIterations`。

## 四、消息与上下文构造

`Message` 是全局唯一标准消息结构：

```rust
pub struct Message {
    pub role: Role,
    pub content: Vec<Part>,
    pub reasoning: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: Option<String>,
}
```

- `Role`：`System`、`Developer`、`User`、`Assistant`、`Tool`。
- `Part`：`Part::Text { text }`、`Part::Image { mime, data }`（`data` 为 base64，类型是 `Arc<str>`：图片是上下文里唯一兆级字段，共享底层缓冲让每轮复制只搬指针）。
- 构造器：`Message::system(text)`、`Message::user(text)`、`Message::tool(call_id, text)`；`message.text()` 拼接全部文本片段。
- `ToolCall`：`id`、`name`、`arguments`（模型输出的原始 JSON 文本）；`ToolSpec`：`name`、`description`、`parameters`（JSON Schema）。

`run()` 构造消息的顺序固定为：

1. `.system(...)` 非空时生成一条 `system` 消息；
2. `.history(...)` 中的消息；
3. `.ask(question)` 时追加一条 `user` 消息（`Agent::resume` 不追加）；
4. `.image(path)` 的图片并入末尾 user 消息的 `content`；若末尾是 assistant / tool 消息（`resume` 常见），另起一条只含图片的 user 消息——NEVER 把图片挂到 assistant / tool 上。

图片细节：

- 按扩展名推断 MIME：`png`、`webp`、`gif`、`bmp`，其余一律 `image/jpeg`。
- 文件在 `run()` 时读取并 base64 编码；读取失败返回 `Error::Config("读取图片 <路径> 失败: <原因>")`。
- 历史为空且没有问题时（`resume(Vec::new())` + `.image(...)`），会创建一条只含图片的 user 消息，不会静默丢弃；`.image()` 依赖本地文件读取，WASM 环境请直接构造带 `Part::Image` 的 `Message`。
- 线格式中，单段文本发字符串，多段内容发 OpenAI 多模态数组（`image_url` 使用 `data:<mime>;base64,<data>`）。

多轮对话：

- 新问题续聊：`Agent::ask("下一问").history(上一轮 messages.iter().cloned())`。注意 `messages` 里通常已经包含 `system` 消息，不要再调用 `.system()`，否则会出现两条 `system`。
- 挂起恢复：`Agent::resume(messages)`，见第八节。
- `.history()` 是前置拼接：多次调用 `.history(a).history(b)` 的结果是 `b` 在前、`a` 在后。建议一次传入完整历史。

## 五、模型配置

### 5.1 默认值与环境变量

| 配置 | 默认值 | 覆盖方式 |
|---|---|---|
| 端点 | `http://localhost:11434/v1`（本机 Ollama） | `.base_url(...)` 或 `RICE_BASE_URL` |
| 模型 | `minicpm-v4.6:latest` | `.model(...)` 或 `RICE_MODEL` |
| 密钥 | `ollama` | `.api_key(...)` 或 `RICE_API_KEY` |
| 温度 | `0.7` | `.temperature(...)` |
| 单次请求超时 | `600s` | `.timeout(...)` |
| 最大思考轮数 | `30` | `.max_iterations(...)` |
| 思考模式 | 开启 | `.thinking(...)` |

优先级：builder 方法 > 环境变量 > 默认值。环境变量为空字符串时视为未设置。环境变量在 `run()` 时读取，无需重新编译。`timeout` 作用于单次模型请求，不是整次运行的墙钟上限；工具超时由工具自身控制（`Bash` 默认 `120s`）。

### 5.2 内置 OpenAI 兼容客户端

`OpenAi` 也可直接构造并注入：

```rust
use std::time::Duration;
use rice::{Agent, OpenAi};

let llm = OpenAi::new("qwen3.5:2b")
    .base_url("http://localhost:11434/v1")
    .api_key("ollama")
    .timeout(Duration::from_secs(120))
    .thinking(false);

let out = Agent::ask("你好")
    .model("qwen3.5:2b")
    .llm(llm)
    .run()
    .await?;
```

协议行为：

- 请求地址固定为 `<base_url>/chat/completions`，末尾多余的 `/` 会被去掉；请求头 `Authorization: Bearer <api_key>`、`Content-Type: application/json`、`Accept: text/event-stream`。
- 始终流式：`stream: true`、`stream_options.include_usage: true`；思考开启时发送 `"enable_thinking": true`，关闭时省略该字段（不发送 `false`）。
- 历史消息的 `reasoning` 非空时按 `reasoning_content` 回传（DeepSeek / Qwen / Ollama 的多轮习惯）；`.echo_reasoning(false)` 时不发该字段，用于严格 OpenAI 端点。
- 响应归一化为 `Chunk`：`Content`、`Thinking`、`ToolCall`、`Done { finish_reason, usage }`。`finish_reason` 取第一个非空值，`usage` 取最后一个非空值；`[DONE]` 或流结束保证产出一次 `Done`。
- 思考增量兼容 `reasoning_content` 与 `reasoning`（Ollama 使用后者）；`refusal` 按正文内容处理；流内 `{"error": ...}` 帧转为 `LlmError::Protocol`。
- 工具调用增量按 `index` 在核心里合并：`id` / `name` 后值覆盖，`arguments` 追加。

注意：注入自定义 `OpenAi` 时，模型名取自 Agent 的 `ChatRequest.model`（即 `.model()` / 环境变量 / 默认值），`OpenAi::new` 的模型参数仅在 `req.model` 为空时兜底；`enable_thinking` 由 `OpenAi` 实例自己的 `.thinking(...)` 决定，Agent 上的 `.thinking(false)` 不会改写已注入的 `OpenAi`。两者请保持一致地设置。

### 5.3 自定义模型客户端

实现 `Llm` 即可替换模型来源，适合离线测试、接入私有协议或做回放：

```rust
use futures::stream;
use rice::{
    async_trait, Agent, ChatRequest, Chunk, Llm, LlmError, LlmStream, Outcome, RunCx,
};

struct FixedLlm;

#[async_trait]
impl Llm for FixedLlm {
    async fn stream(&self, _cx: &RunCx, _req: ChatRequest) -> Result<LlmStream, LlmError> {
        let chunks = vec![
            Chunk::Content("你好，我是固定回复。".into()),
            Chunk::Done {
                finish_reason: "stop".into(),
                usage: None,
            },
        ];
        Ok(Box::pin(stream::iter(chunks.into_iter().map(Ok))))
    }
}

let out = Agent::ask("你好").llm(FixedLlm).run().await?;
assert_eq!(out.answer(), Some("你好，我是固定回复。"));
```

- `ChatRequest` 包含 `model`、`messages`、`tools`、`temperature`、`thinking`。
- `LlmStream = Pin<Box<dyn Stream<Item = Result<Chunk, LlmError>> + Send>>`。
- 内核只走流式一条路径；即使模拟回复也必须产出 `Chunk::Done`，`finish_reason` 会传给 `AfterLlm` 钩子，`usage` 会累加到 `Outcome::usage()`。

## 六、工具接入

最简单的接入是注册实现了 `Tool` 的类型：

```rust
let out = Agent::ask("列一下当前目录")
    .tool(Bash::new().work_dir("/tmp").timeout(std::time::Duration::from_secs(30)))
    .run()
    .await?;
```

- `.tool()` 可重复调用；内置 `Toolbox` 按名称索引，重名时后注册的覆盖先注册的；发给模型的工具定义按名称字典序排序。
- `.executor(...)` 会完全替代内置 `Toolbox`，此时 `.tool()` 注册的工具被忽略；自定义执行器必须自己返回 `tools()` 定义并分发 `execute()`。
- 内置 `Bash` 工具：工具名 `bash`，参数 `command`，默认工作目录继承当前进程，单条命令超时 `120s`，输出上限 `256 KiB`（超出截断并标注丢弃字节数），Unix 下超时/取消会杀掉整个进程组，输出边读边丢，超过上限的字节不会先进内存再截断；退出码非 0 返回错误，首行是 `命令退出码 <code>`，其后附上完整输出（编译错误、权限拒绝等真实原因靠它传给模型）。`Bash` 仅在 native 目标提供，WASM 目标不包含该模块。
- 模型调用未注册工具时，内核回传 `rice: 未注册工具 "<name>"`；模型给出非法 JSON 参数时，工具不会被调用，回传 `工具执行失败: 参数解析失败: <原因>`；参数为空或全空白时按 `{}` 处理。

工具编写、挂起授权、自定义执行器的完整说明见 [TOOL_GUIDE.md](TOOL_GUIDE.md)。

## 七、事件与流式输出

`.on_event(f)` 接收 `Fn(Event) + Send + Sync + 'static`，内核在循环中同步调用。回调里不要做阻塞操作；需要异步处理时，在闭包里向 channel 发送消息，由宿主任务消费。重复调用 `.on_event` 会覆盖前一个回调，多路消费请在一个闭包内分发。

### 7.1 14 种事件（13 种对齐 goagent + 1 种 rice 扩展）

| 变体 | 线格式 `type` | 载荷 | 触发时机 |
|---|---|---|---|
| `ThinkingDelta(String)` | `thinking_delta` | 思考增量文本 | 流式收到思考分片 |
| `ContentDelta(String)` | `content_delta` | 回答增量文本 | 流式收到正文分片 |
| `ToolUseDelta(ToolCallDelta)` | `tool_use_delta` | 工具调用增量 | 流式收到工具调用分片 |
| `ThinkingDone` | `thinking_done` | 无 | 每轮流结束 |
| `TokenUsage { iteration, usage, duration }` | `token_usage` | 轮次、单轮用量（可能 `None`）、耗时 | 每轮模型调用返回后 |
| `LoopEnd { iteration }` | `loop_end` | 迭代号（从 0 开始） | 一轮工具全部执行完、进入下一轮前 |
| `ToolExecStart { name, call_id, args }` | `tool_exec_start` | 工具名、调用 ID、解析后的参数（解析失败为 `null`） | 每次工具执行前 |
| `ToolExecEnd { name, call_id, duration, success, result, error }` | `tool_exec_end` | 执行结果或错误 | 工具成功/失败后；挂起路径不发 |
| `MessageAppended(Message)` | `message_appended` | 单条消息 | 每条消息首次进入本次运行的上下文（含起始 system / 历史 / 首问） |
| `MessagesSnapshot(Arc<[Message]>)` | `messages_snapshot` | 消息快照 | 每轮循环末与挂起前 |
| `Suspend(ExternalInputRequest)` | `suspend` | 挂起请求 | 工具返回挂起时 |
| `FinalAnswer(String)` | `final_answer` | 最终答案文本 | 无工具调用的终局轮 |
| `Stop(StopReason)` | `stop` | `finished` / `tool_loop` / `max_iterations` / `error` / `suspended` | 每轮转工具时与所有终局路径 |
| `Complete(Arc<[Message]>)` | `complete` | 完整上下文 | 所有终止路径各一次 |

事件序列化形态为 `{"type": "...", "data": ...}`，事件名与 goagent 逐字一致。`ThinkingDone` 为无载荷单元变体，序列化为 `{"type": "thinking_done"}`。

### 7.2 事件顺序基线

正常工具循环（每轮）：

```text
（起始上下文：message_appended 每条一次）
（流式增量：thinking_delta / content_delta / tool_use_delta）
thinking_done
token_usage
message_appended（本轮 assistant 消息）
stop(tool_loop)
tool_exec_start
tool_exec_end
message_appended（tool 结果）
（同一轮多个工具按串行顺序重复 start/end/appended）
loop_end
messages_snapshot
```

最终回答轮：

```text
（流式增量）
thinking_done
token_usage
message_appended（assistant）
final_answer
complete
stop(finished)
```

挂起路径：

```text
（流式增量）
thinking_done
token_usage
stop(tool_loop)
tool_exec_start
messages_snapshot
suspend
complete
stop(suspended)
```

挂起路径不发 `tool_exec_end`，也不发 `loop_end`。错误、取消、钩子中止、轮数耗尽的收尾顺序为：先发 `complete`，再按 LIFO 执行 `abort` 钩子（不产生事件），最后发 `stop`（`error`、`max_iterations` 或 `finished`）。如果 `BeforeLLM` 钩子直接中止或失败，本轮不会调用模型，只发 `complete` 与 `stop`。

完整事件流打印见 `examples/stream.rs`：

```bash
cargo run --example stream -- "你好"
```

### 7.3 会话持久化（宿主职责）

内核不存会话、不做压缩，只负责把"进入上下文的每条消息"和"终局完整上下文"交出来。落盘与恢复都在宿主：

- **落盘**：订阅 `Event::MessageAppended`，每条写一行 JSON（append-only，崩溃安全）。不要每轮重写 `messages_snapshot`，那是全量深拷贝。
- **恢复**：读回 JSON 行，交给 `.history(loaded)`。起始上下文也会逐条广播 `message_appended`，所以重放事件流得到的序列与 `Outcome::messages()` 逐条相等。
- **失败路径**：`run()` 返回 `Err` 时**没有** `messages` 载荷（`Error` 的六个变体都不带上下文）。此时唯一来源是 `Event::Complete`——它在全部终止路径上、`stop` 之前各发一次。不要 `?` 一抛就把上下文丢了。
- **两个必须处理的坑**：
  1. 历史首条是 `system` 时不要再调 `.system(...)`。`build_messages` 的顺序是"先 system 再 history"，重复设置会得到两条 system。
  2. `reasoning` 不要原样落盘回灌：严格 OpenAI 兼容端点会拒绝回传的 `reasoning_content`。落盘时清空该字段，或全局设 `.echo_reasoning(false)`。

最小骨架：

```rust
let history = load_jsonl(&path)?;
let out = Agent::ask(question)
    .history(history) // 已有 system 时不要再 .system()
    .on_event(move |e| {
        if let Event::MessageAppended(mut m) = e {
            m.reasoning = None; // 思考内容不回传
            append_jsonl(&path, &m);
        }
    })
    .run()
    .await?;
```

完整可运行代码见 `examples/session.rs`。起始上下文也会逐条广播，恢复时必须跳过已持久化的条数，否则历史会被重复写入；示例用 `AtomicUsize` 计数跳过。

## 八、挂起与恢复

工具返回 `ToolOutcome::Suspend(request)` 时，循环立即返回 `Outcome::Suspended`：

- `request.tool_call_id` 由内核回填为对应工具调用的 ID；
- `request.kind` 为 `"permission"` 或 `"ask_user"`，由工具用 `ExternalInputRequest::permission / ask_user` 构造；
- `messages` 是挂起前的完整上下文：包含挂起前的 assistant 消息（带 `tool_calls`）和同一轮中已经执行完成的工具结果，不包含当前挂起工具的 `tool` 结果。

恢复的标准写法（`TransferMoney` 是一个返回 `ToolOutcome::Suspend` 的工具，完整实现见 `examples/custom_tool.rs`）：

```rust
let mut history: Vec<Message> = Vec::new();
let mut pending = Some("请帮我给 alice 转账 100 元".to_string());

loop {
    let out = match pending.take() {
        Some(q) => Agent::ask(q).tool(TransferMoney).run().await?,
        None => Agent::resume(history.clone()).tool(TransferMoney).run().await?,
    };

    match out {
        Outcome::Answer { text, .. } => {
            println!("回答: {text}");
            break;
        }
        Outcome::Suspended { request, messages, .. } => {
            // 宿主裁决：真实场景可读标准输入或弹授权窗
            let decision = "已授权";
            history = messages.to_vec();
            history.push(Message::tool(&request.tool_call_id, decision));
        }
        Outcome::Aborted { reason, .. } => {
            println!("中止: {reason}");
            break;
        }
    }
}
```

要点：

- 恢复时必须为挂起的 `tool_call_id` 补一条 `role=tool` 消息，内容是宿主裁决或执行结果；`Agent::resume` 不会追加新的用户消息。
- 内核不会在恢复时自动重跑该工具。宿主若批准执行，应自行执行动作并把执行结果写入 `tool` 消息，或把拒绝原因写回让模型调整。
- 同一条 assistant 消息包含多个工具调用时，内核串行执行，遇到第一个挂起立即返回；同轮中排在挂起之后的工具调用不会执行，也不会有对应的 `tool` 结果。宿主不用手工补——内核在每次发请求前会做一次配对规范化，为缺结果的 `tool_call` 补 `工具调用未执行: 会话在结果返回前中断`，把误位的 `tool` 结果归拢到所属 assistant 之后，丢弃没有出处的 `tool` 消息。DeepSeek 一类严格端点对配对是硬校验，少一条或错位就整轮 400；这一步就是为了不让会话死在这里。
- 挂起后实例在 `Registry` 中结算为 `Completed`（挂起属于正常返回）。恢复运行建议使用新的 `run_id`，通过相同的 `task_id` 关联，`Registry::by_task` 可查到同一任务的最新实例。
- 完整可运行示例：`examples/custom_tool.rs` 与 `examples/tool_guide.rs`。

## 九、取消

`Cancel` 是运行无关的取消令牌，可克隆共享、可多次 `await`、取消幂等：

```rust
use rice::{Agent, Cancel};

let cancel = Cancel::new();
let token = cancel.clone();
let handle = tokio::spawn(async move {
    Agent::ask("写一篇很长的文章")
        .cancel(token)
        .run()
        .await
});

// 宿主决定取消
cancel.cancel();

match handle.await? {
    Ok(out) => println!("结束: {:?}", out.stop()),
    Err(rice::Error::Cancelled) => println!("已取消"),
    Err(e) => println!("其他错误: {e}"),
}
```

行为细节：

- 运行前令牌已取消：循环在第一轮开始前检查并返回 `Err(Error::Cancelled)`，不会调用模型。
- 流式调用中取消：内核用 `select` 与取消令牌竞速，立即返回 `Err(Error::Cancelled)`。
- 工具执行中取消：内核同样用 `select` 丢弃工具 future；工具应自行协作处理（`Bash` 会杀掉进程组；自定义工具可检查 `cx.is_cancelled()` 或 `select!` 等待 `cx.cancelled()`）。
- 取消属于错误终局：事件以 `complete`、`stop(error)` 收尾，`abort` 钩子收到 `AbortReason::Error("运行已取消")`；`Registry` 状态结算为 `Cancelled`。
- 通过 `RunHandle::cancel()` 取消 `Running` 实例等价于触发其取消令牌；取消 `Pending` 实例不会进入 `Cancelled`，而是置为 `Failed` 且 `reason` 为 `"cancelled"`（对齐控制平面约定）。终态实例调用 `cancel` 为无操作。

## 十、控制平面 Registry

`Registry` 是显式创建、克隆共享的运行实例登记表；不注入时 `Agent` 纯本地运行，不产生任何全局状态。

```rust
use rice::{Agent, Bash, Registry, Status};

let registry = Registry::new();
let handle = registry.register("my-run-1")?; // Pending
let out = Agent::ask("列一下目录")
    .tool(Bash::new())
    .registry(registry.clone())
    .run_id("my-run-1")
    .task_id("my-task-1")
    .run()
    .await?;

handle.done().await; // 等待终态，可多次 await
println!("状态: {:?}", handle.status()); // 通常为 Completed
println!("任务: {}", handle.task_id());
registry.unregister("my-run-1"); // 宿主负责清理
```

### 10.1 状态机

```text
Pending ──内核接管──> Running ──正常结束/钩子中止/挂起──> Completed
   │                     ├──错误/轮数耗尽/钩子 Fail────> Failed
   │                     └──取消────────────────────────> Cancelled
   ├──register 后 fail/complete（仅 Pending 可被宿主直接结算）
   └──cancel() 置为 Failed，reason="cancelled"
```

- 内核在 `run()` 开始时接管：已预登记为 `Pending` 则转为 `Running`；未登记则自动新建并直接进入 `Running`。
- 内核结算规则：先看是否已取消，是则 `Cancelled`；否则有错误则 `Failed`；否则 `Completed`（包括 `Answer`、`Aborted`、`Suspended`）。轮数耗尽与 `HookResult::Fail` 属于错误，结算为 `Failed`。
- 终态条目不会自动移除；ID 进入终态后不可复用，同 ID 再次运行返回 `Error::State`（文案含 `生命周期已结束` 或 `已在运行中`）。宿主需要新运行请生成新 `run_id`。
- `register` 对同 ID 非终态实例幂等返回已有视图；终态返回 `Error::State`。
- `fail(id, reason)` 与 `complete(id, result)` 只对 `Pending` 生效，写入 `reason` / `result` 并置终态；对 `Running` 或终态无操作。
- `by_task(task_id)`：同一任务下进行中优先；同为进行中取启动时间最新；同为终态取结束时间最新；未显式设置 `task_id` 的实例以自身 `run_id` 作为任务 ID。

### 10.2 RunHandle 方法

| 方法 | 说明 |
|---|---|
| `id()` | 运行实例 ID |
| `task_id()` | 任务归属 ID；未显式指定时等于 `id()` |
| `status()` | 当前状态 |
| `started_at()` / `ended_at()` | 首次进入 `Running` / 进入终态的时间（`SystemTime`） |
| `done()` | 等待进入终态，可多次 `await` |
| `reason()` | `fail` 写入的原因；`Pending` 被 `cancel` 时写入 `"cancelled"`；其余路径为 `None` |
| `result()` | 宿主 `complete` 写入的结果；仅 Pending 直结实例有值 |
| `cancel()` | 取消实例；幂等；终态无操作 |

## 十一、子代理 SubAgent

`SubAgent` 是工具协议而非内核能力：父 Agent 把 `subagent` 工具调用交给宿主实现的 `SubAgentDispatcher`，派发器同步返回 `SubAgentReceipt`，子任务的生命周期由宿主编排。

```rust
use std::sync::{Arc, Mutex};
use async_trait::async_trait;
use rice::{
    Agent, Bash, BoxError, Outcome, RunCx, SubAgent, SubAgentDispatcher, SubAgentReceipt,
    SubAgentRequest, new_run_id,
};

struct HostDispatcher {
    children: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

#[async_trait]
impl SubAgentDispatcher for HostDispatcher {
    async fn submit(&self, _cx: &RunCx, req: SubAgentRequest) -> Result<SubAgentReceipt, BoxError> {
        let task_id = format!("child-{}", new_run_id());
        let child = Agent::ask(req.task.clone()).tool(Bash::new());
        let id = task_id.clone();
        let title = req.task.clone();
        let handle = tokio::spawn(async move {
            if let Ok(Outcome::Answer { text, .. }) = child.run().await {
                println!("[子任务 {id}] 完成: {text}");
            }
        });
        self.children.lock().unwrap().push(handle);
        Ok(SubAgentReceipt::accepted(&task_id, &task_id, &title))
    }
}

let dispatcher = HostDispatcher {
    children: Arc::new(Mutex::new(Vec::new())),
};
let out = Agent::ask("把“列出当前目录文件”这个任务派发给子代理")
    .tool(SubAgent::new(dispatcher))
    .run()
    .await?;
```

- 工具名固定为 `subagent`；参数 `agent_name`、`task` 必填，`session_id` 可选。
- 工具描述与参数说明面向模型，`task` 必须自包含（子 Agent 看不到父对话上下文）。
- `SubAgentReceipt::accepted(task_id, session_id, title)` 与 `rejected(reason)`；成功时回传模型：`子任务已受理并开始运行。跟踪句柄：<task_id>。请用收集工具等待该句柄的结果，不要重复派发。`
- 拒绝与失败也通过 `ToolOutcome::Done` 文本回传模型（因此 `ToolExecEnd` 的 `success` 为 `true`）：`派发被拒绝：参数解析失败（<e>）`、`派发被拒绝：agent_name 不能为空`、`派发被拒绝：task 不能为空`、`派发失败：<e>`、`派发被拒绝：<reason>`。
- 父 Agent 的取消不会自动传播到子 Agent；是否继承取消、如何收集子任务结果由宿主派发器决定。
- 完整示例：`examples/subagent.rs`。

## 十二、WASM 目标

- `cargo check --target wasm32-unknown-unknown --lib` 可编译；库的传输层在 wasm 下使用浏览器 `fetch` + `ReadableStream` 读取字节流，`AbortController` 处理超时与取消。
- `tools::Bash` 在 wasm 目标下不编译（浏览器无 shell），宿主自行提供工具或仅使用无工具对话。
- `getrandom` 的 wasm 后端需要 `--cfg getrandom_backend="wasm_js"`；仓库 `.cargo/config.toml` 已配置，宿主工程自行引入本库时也需要同样配置。
- 浏览器直连模型端点需要端点允许跨域（Ollama 设置 `OLLAMA_ORIGINS='*'`），或由同源代理转发。
- 浏览器示例位于 `examples/browser/`，详见 README 的 WASM 节。

## 十三、常见坑

1. `.on_event` 只保留最后一个回调，多次调用会覆盖。
2. `.executor(...)` 与 `.tool(...)` 同时使用时，`.tool()` 注册的工具被忽略，需要由自定义执行器提供工具定义与分发。
3. `AfterLLM` 返回 `Append` 时，如果本轮没有工具调用，循环会立刻以 `Answer` 结束，追加的消息进入 `messages` 与 `Complete`，但不会再发送给模型。
4. `Outcome::Aborted` 是正常返回，`stop()` 为 `Finished`，不是 `Error`。
5. 工具返回 `Err` 不会让 `run()` 失败，只会变成 `工具执行失败: ...` 回传给模型（`Bash` 的错误文本会带完整输出）；若模型一直失败直到轮数耗尽，最终是 `Error::MaxIterations`。
6. 挂起后恢复必须补对应 `tool_call_id` 的 `tool` 消息；内核不会自动重跑挂起的工具。
7. `.history()` 多次调用是前置拼接，后调用的排在前面；续聊时注意不要把旧的 `system` 消息和新的 `.system()` 重复叠加（见 7.3）。
8. `.image()` 只会落在 user 消息上（末尾不是 user 就另起一条），且依赖本地文件读取；WASM 环境请直接构造 `Message`。
8.1 `role=tool` 的消息必须有出处：历史里一条 `tool` 消息若找不到对应的 assistant `tool_call_id`，请求前会被丢弃；反过来 assistant 的 `tool_call` 没有结果时会被补一条说明。所以自行拼历史或迁移数据时，不必追求完美配对，但别指望无出处的 `tool` 消息能被送到模型。
9. 注入自定义 `OpenAi` 时，`enable_thinking` 由 `OpenAi` 自己的 `.thinking(...)` 决定，模型名由 Agent 的 `.model(...)` 决定。
10. `Registry` 不会自动清理终态条目，长期运行的宿主需要定期 `unregister`；终态 ID 不可复用。
11. 工具结果会进入上下文并在后续每一轮重新发送，工具输出应尽量精简并自行截断。
12. 内核不捕获工具 panic；工具实现中避免 `unwrap` 与越界索引，参数错误返回 `Err`。
13. 失败路径（取消、断网、轮数耗尽）的上下文只能从 `Event::Complete` 取；只看 `run()` 的返回值会丢掉整段会话。

## 十四、配套示例

| 示例 | 说明 | 运行 |
|---|---|---|
| `examples/usage_guide.rs` | 本指南配套：system、history、Bash、事件、Registry | `cargo run --example usage_guide` |
| `examples/stream.rs` | 打印完整事件流与载荷 | `cargo run --example stream -- "你好"` |
| `examples/custom_tool.rs` | 自定义工具 + 挂起授权 + 恢复 | `cargo run --example custom_tool` |
| `examples/tool_guide.rs` | 工具开发指南配套：自定义工具、错误、注入配置、挂起 | `cargo run --example tool_guide -- --check` |
| `examples/hooks.rs` | 钩子基础示例 | `cargo run --example hooks -- "问题"` |
| `examples/hook_guide.rs` | 钩子开发指南配套：优先级、Append、审计、Abort/Fail、LIFO | `cargo run --example hook_guide -- --abort` |
| `examples/subagent.rs` | SubAgent 工具 + 宿主派发器 | `cargo run --example subagent` |
| `examples/session.rs` | 会话持久化：JSONL 落盘 + 重放恢复 | `cargo run --example session -- /tmp/chat.jsonl 你好` |
| `examples/browser/` | 浏览器 wasm 示例 | 见 README 的 WASM 节 |
