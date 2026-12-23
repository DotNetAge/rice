---
updated: 2026-12-23
---
## 目录
- 一、工具在循环中的位置 [L30-L42]
- 二、最小工具模板 [L43-L91]
  - 2.1 四个方法 [L92-L102]
- 三、返回值三态 [L103-L104]
  - 3.1 `ToolOutcome::Done(String)` [L105-L111]
  - 3.2 `ToolOutcome::Suspend(ExternalInputRequest)` [L112-L134]
  - 3.3 `Err(BoxError)` [L135-L155]
- 四、参数解析 [L156-L181]
- 五、读取运行时上下文 `RunCx` [L182-L256]
- 六、取消与超时 [L257-L275]
- 七、注册与执行器 [L276-L277]
  - 7.1 `.tool(...)` 与内置 `Toolbox` [L278-L306]
  - 7.2 自定义 `ToolExecutor` [L307-L349]
- 八、内置 `Bash` 工具 [L350-L377]
- 九、编写建议 [L378-L389]
- 十、测试工具 [L390-L430]
- 十一、常见坑 [L431-L443]
- 十二、配套示例 [L444-L457]

# 工具开发指南

说明如何为 `rice` 编写自定义工具：`Tool` 协议、返回值三态、参数校验、上下文读取、取消、挂起授权、`Toolbox` 与自定义 `ToolExecutor`。配套可运行示例为 `examples/tool_guide.rs`。

相关文档：[USAGE.md](USAGE.md)（库使用）、[HOOK_GUIDE.md](HOOK_GUIDE.md)（钩子）、[DESIGN.md](DESIGN.md)（设计）。

## 一、工具在循环中的位置

内核每轮把模型返回的 `tool_calls` 串行交给 `ToolExecutor` 执行：

1. 内核先用 `serde_json` 解析模型给出的 `arguments` 文本；空或全空白按 `{}` 处理，非法 JSON 则不调用工具，直接生成一条失败的工具结果。
2. 调用 `executor.execute(cx, name, args)`；执行过程与取消令牌竞速。
3. 根据返回的 `ToolOutcome` 或错误决定后续：
   - `Done(text)`：发 `ToolExecEnd { success: true, result: text }`，把 `text` 原样作为 `role=tool` 消息写入上下文，继续执行下一个工具或进入下一轮。
   - `Suspend(request)`：发 `MessagesSnapshot`、`Suspend`、`Complete`、`Stop(Suspended)`，返回 `Outcome::Suspended`，本轮不再执行剩余工具。
   - `Err(e)`：发 `ToolExecEnd { success: false, error: Some(e.to_string()) }`，把 `工具执行失败: <e>` 作为 `role=tool` 消息写入上下文，循环继续。

工具返回 `Err` 不会终止运行，也不会让 `run()` 返回 `Err`；它是给模型的反馈，模型可以据此修正参数或换一种做法。

## 二、最小工具模板

```rust
use async_trait::async_trait;
use rice::{BoxError, RunCx, Tool, ToolOutcome};
use serde_json::{Value, json};

struct WordCount;

#[async_trait]
impl Tool for WordCount {
    fn name(&self) -> &str {
        "word_count"
    }

    fn description(&self) -> &str {
        "统计一段文本的字符数与词数"
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "要统计的文本"}
            },
            "required": ["text"]
        })
    }

    async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolOutcome, BoxError> {
        let Some(text) = args.get("text").and_then(Value::as_str) else {
            return Err("缺少 text 参数（必须是字符串）".into());
        };
        let chars = text.chars().count();
        let words = text.split_whitespace().count();
        Ok(ToolOutcome::Done(format!("字符数: {chars}, 词数: {words}")))
    }
}
```

注册：

```rust
let out = Agent::ask("统计 hello rust world 的字符数和词数")
    .tool(WordCount)
    .run()
    .await?;
```

### 2.1 四个方法

| 方法 | 作用 | 注意 |
|---|---|---|
| `name(&self) -> &str` | 工具名，模型调用时使用 | 稳定、唯一；`Toolbox` 中重名时后注册覆盖先注册；`ToolSpec` 按名称排序 |
| `description(&self) -> &str` | 工具用途说明，发给模型 | 写清“做什么、什么时候用、限制是什么”，模型据此决定是否调用 |
| `parameters(&self) -> Value` | JSON Schema 形式的参数定义 | 顶层应为 `{"type": "object", "properties": {...}, "required": [...]}`；标准 JSON Schema 字段最稳妥 |
| `async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolOutcome, BoxError>` | 执行工具 | 必须自己校验 `args`；不要 `unwrap`；错误通过 `Err` 返回 |

`Tool` 要求 `Send + Sync + 'static`，工具实例会被移动进 `Agent`。需要跨调用保存状态时用内部可变性（`Arc<Mutex<_>>`、原子类型等），不要依赖 `&mut self`（`execute` 只拿到 `&self`）。

## 三、返回值三态

### 3.1 `ToolOutcome::Done(String)`

- 文本原样作为工具结果发给模型；`ToolExecEnd` 的 `success` 恒为 `true`，`result` 为该文本。
- 即使文本内容表达的是业务失败，事件层仍是 `success=true`；如果希望 `success=false`，应返回 `Err`。
- 输出会进入上下文并在后续每一轮重新发送，务必精简；长输出请自行截断并说明截断。
- 空字符串是合法的，模型会收到空结果。

### 3.2 `ToolOutcome::Suspend(ExternalInputRequest)`

工具需要外部输入（人工授权、补充信息）时返回挂起，而不是阻塞等待：

```rust
use rice::ExternalInputRequest;

async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolOutcome, BoxError> {
    Ok(ToolOutcome::Suspend(ExternalInputRequest::permission(
        "delete_file",
        args,
        json!({"reason": "删除文件不可恢复，需要用户确认"}),
    )))
}
```

- `ExternalInputRequest::permission(tool, args, details)` 创建 `kind="permission"` 的请求；`ask_user` 创建 `kind="ask_user"` 的请求，`details` 可放问题列表等宿主自定义信息。
- `tool_call_id` 在构造时为空，由内核在挂起时回填为对应 `tool_calls[i].id`。
- 挂起后循环立即返回 `Outcome::Suspended { request, messages, .. }`；不发送 `ToolExecEnd`，不执行同轮剩余工具。
- 恢复时内核**不会**自动重跑该工具。宿主批准后应自行执行动作，把结果或拒绝原因写成 `Message::tool(&request.tool_call_id, ...)` 追加到 `messages`，再用 `Agent::resume(history)` 续跑。完整流程见 [USAGE.md](USAGE.md) 第八节与 `examples/custom_tool.rs`。

挂起适用于“需要人决定是否放行”的工具；不要用 `std::thread::sleep` 或轮询等外部输入，那会占住循环且无法被取消。

### 3.3 `Err(BoxError)`

返回 `Err` 的场景：

- 参数缺失、类型不对、取值越界；
- 文件不存在、命令失败、网络请求失败；
- 权限不足、路径越界、业务规则拒绝；
- 需要中止本次调用并让模型看到原因的任何情况。

内核把错误转成 `工具执行失败: <错误 Display>` 回传模型，并发出 `ToolExecEnd { success: false, error: Some(...) }`。错误信息应写清“哪里错了、模型可以怎么改”，例如 `缺少 text 参数（必须是字符串）` 比 `invalid args` 更有用。

注意区分：

| 场景 | 返回 | 模型看到 | 事件 `success` |
|---|---|---|---|
| 正常完成 | `Ok(Done(text))` | `text` | `true` |
| 业务上拒绝/参数错误 | `Err(e)` | `工具执行失败: <e>` | `false` |
| 需要人工决策 | `Ok(Suspend(request))` | 循环挂起，等待宿主 | 不发 `ToolExecEnd` |

内核不捕获 panic；`unwrap()`、越界索引、除零会让任务 panic。所有外部输入都要先校验再使用。

## 四、参数解析

参数处理分两层：

1. 内核先把模型输出的 `arguments` 字符串解析为 `Value`：
   - 空或全空白 → `{}`；
   - 非法 JSON → 不调用工具，回传 `工具执行失败: 参数解析失败: <serde_json 错误>`；
   - 合法 JSON → 原样传给 `execute`（可能是对象、数组、字符串、数字或 `null`，不要假设一定是对象）。
2. 工具自己从 `Value` 取字段并校验类型：

```rust
async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolOutcome, BoxError> {
    let Some(text) = args.get("text").and_then(Value::as_str) else {
        return Err("缺少 text 参数（必须是字符串）".into());
    };
    // ...
}
```

建议：

- 对必填参数逐一检查，缺失或类型不符都返回明确的 `Err`。
- 对可选参数给出默认值，并校验范围（如超时秒数不能为负、数量不能过大）。
- 不要信任模型给出的路径、命令、URL、标识符；涉及文件系统或网络的工具必须做边界校验（见下一节示例）。
- 参数 schema 尽量简单；复杂结构（嵌套对象、数组）解析成本高，模型也更容易出错。

## 五、读取运行时上下文 `RunCx`

`execute` 的 `&RunCx` 提供：

| 方法 | 用途 |
|---|---|
| `cx.get::<T>()` | 读取宿主通过 `.value(v)` 注入的值；按类型为键，未注入返回 `None` |
| `cx.run_id()` | 本次运行实例 ID |
| `cx.task_id()` | 本次任务归属 ID |
| `cx.is_cancelled()` | 是否已请求取消 |
| `cx.cancelled().await` | 等待取消发生（可多次 await） |

注入配置示例（宿主侧）：

```rust
struct AppConfig {
    allowed_dir: std::path::PathBuf,
}

let out = Agent::ask("读取 Cargo.toml")
    .tool(ReadFile)
    .value(AppConfig { allowed_dir: std::env::current_dir()? })
    .run()
    .await?;
```

工具侧读取并做边界校验：

```rust
use std::path::{Component, Path};

struct ReadFile;

#[async_trait]
impl Tool for ReadFile {
    fn name(&self) -> &str { "read_file" }
    fn description(&self) -> &str { "读取允许目录内的文本文件（最多返回 2000 个字符）" }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "相对于允许目录的文件路径"}
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolOutcome, BoxError> {
        let Some(rel) = args.get("path").and_then(Value::as_str) else {
            return Err("缺少 path 参数（必须是字符串）".into());
        };
        let Some(cfg) = cx.get::<AppConfig>() else {
            return Err("宿主未注入 AppConfig".into());
        };
        let rel_path = Path::new(rel);
        if rel_path.is_absolute()
            || rel_path.components().any(|c| matches!(c, Component::ParentDir))
        {
            return Err("路径越界：只允许读取允许目录内的相对路径".into());
        }
        let target = cfg.allowed_dir.join(rel_path);
        let content = std::fs::read_to_string(&target)
            .map_err(|e| format!("读取 {} 失败: {e}", target.display()))?;
        let total = content.chars().count();
        let shown: String = content.chars().take(2000).collect();
        let suffix = if total > 2000 { "\n[内容过长，已截断]" } else { "" };
        Ok(ToolOutcome::Done(format!("{shown}{suffix}")))
    }
}
```

- `RunCx` 由内核构造并传入，外部代码不能自行构造（`RunCx::new` 是 crate 内部 API）；离线测试请通过自定义 `Llm` 驱动 `Agent`，见第十节。
- 同类型值后注入覆盖先注入；`cx.get` 返回借用，不能跨 `await` 持有（必要时先 `clone` 所需数据）。
- 上例的 `std::fs::read_to_string` 是阻塞 IO；在单线程运行时上读取大文件会占住线程，生产工具可改用异步 IO 或 `tokio::task::spawn_blocking`。

## 六、取消与超时

内核在工具执行期间用 `select` 与取消令牌竞速：一旦取消，工具 future 被丢弃，循环以 `Error::Cancelled` 收尾。工具自身应尽量配合：

- 执行前或长循环中检查 `cx.is_cancelled()`；
- 等待外部资源时与 `cx.cancelled()` 竞速，例如：

```rust
tokio::select! {
    result = do_work() => result,
    _ = cx.cancelled() => Err("操作被取消".into()),
}
```

- 启动了子进程的工具应在取消或超时时终止子进程及其进程组，避免残留；内置 `Bash` 即采用进程组击杀。
- 取消是协作式的：future 被丢弃后，已经发生的外部副作用不会回滚；高风险操作应先挂起等待授权，再执行。

超时由工具自己负责：`Bash` 默认 `120s`（可通过 `Bash::timeout` 调整）；自定义工具如果执行外部调用，建议用 `tokio::time::timeout` 包住并返回可读的错误（如 `命令超时（上限 2s）`），不要把超时交给模型重试碰运气。

## 七、注册与执行器

### 7.1 `.tool(...)` 与内置 `Toolbox`

```rust
let out = Agent::ask("...")
    .tool(WordCount)
    .tool(ReadFile)
    .tool(DeleteFile)
    .value(AppConfig { allowed_dir: std::env::current_dir()? })
    .run()
    .await?;
```

- 每次 `.tool()` 把工具装箱存入 `Agent`；`run()` 时依次注册进内置 `Toolbox`。
- `Toolbox` 按名称索引，重名时后注册的覆盖先注册的；`specs()` 按名称排序后发给模型。
- 未注册工具名返回错误 `rice: 未注册工具 "<name>"`，内核按普通工具错误回传模型。

直接使用 `Toolbox`：

```rust
let mut toolbox = Toolbox::new();
toolbox.register(WordCount).register(ReadFile);
let specs = toolbox.specs(); // Vec<ToolSpec>，按名称排序
if let Some(tool) = toolbox.get("word_count") {
    println!("{}", tool.description());
}
```

`Toolbox` 也实现了 `ToolExecutor`，可以直接作为 `.executor(toolbox)` 传入。

### 7.2 自定义 `ToolExecutor`

需要动态路由、日志、限流、从数据库加载工具或接管工具定义时，实现 `ToolExecutor`：

```rust
use async_trait::async_trait;
use rice::{BoxError, RunCx, ToolExecutor, ToolOutcome, ToolSpec, Toolbox};

struct LoggingExecutor {
    inner: Toolbox,
}

#[async_trait]
impl ToolExecutor for LoggingExecutor {
    async fn execute(&self, cx: &RunCx, name: &str, args: Value) -> Result<ToolOutcome, BoxError> {
        println!("[executor] 调用 {name}，参数 {args}");
        self.inner.execute(cx, name, args).await
    }

    fn tools(&self) -> Vec<ToolSpec> {
        self.inner.tools()
    }
}
```

使用方式：

```rust
let mut inner = Toolbox::new();
inner.register(WordCount).register(ReadFile);
let out = Agent::ask("...")
    .executor(LoggingExecutor { inner })
    .run()
    .await?;
```

关键点：

- 注入 `.executor(...)` 后，内置 `Toolbox` 不再创建，`.tool()` 注册的工具会被忽略（不会报错，也不会发给模型）。
- `tools()` 返回的 `Vec<ToolSpec>` 就是发给模型的工具定义；默认实现返回空，模型将看不到任何工具。自定义执行器必须自行返回完整定义。
- `execute()` 必须自己按名称分发；未注册名称建议返回与内置一致的 `rice: 未注册工具 "<name>"`。
- `ToolExecutor` 要求 `Send + Sync + 'static`，执行器随 `Agent` 移动，不能借用局部数据。

## 八、内置 `Bash` 工具

```rust
use std::time::Duration;
use rice::Bash;

let bash = Bash::new()
    .work_dir("/path/to/project")
    .timeout(Duration::from_secs(30));
```

| 项 | 行为 |
|---|---|
| 工具名 | `bash` |
| 参数 | `{"command": "<shell 命令>"}`，`command` 缺失或空白返回 `Err("缺少 command 参数")` |
| 执行方式 | `bash -c <command>` |
| 工作目录 | `work_dir` 指定；未指定继承当前进程 |
| 默认超时 | `120s`，超时终止整个进程组并返回错误 |
| 输出上限 | `256 KiB`（`262144` 字节），边读边丢、超出部分不占内存，末尾标注 `[输出超过 262144 字节上限，已截断，丢弃 N 字节]` |
| 失败判定 | 退出码非 0 返回 `Err`，首行 `命令退出码 <code>`，其后附完整输出 |
| 取消 | 监听 `cx.cancelled()`，取消时杀掉进程组并返回 `Err("命令被取消")` |
| 等待方式 | `try_wait` 轮询（5→50ms 退避），不用 `Child::wait()`：后者依赖退出通知投递到当前 runtime，多 runtime 场景下会被拖到超时值 |
| 收尾 | 输出读取不等管道 EOF：子进程退出后最多再汲取 300ms，避免孙进程持有写端导致永不结束 |
| 平台 | 仅 native 目标；WASM 目标不编译 `tools` 模块 |
| 安全 | 不做命令白名单校验，模型给出的命令会直接执行；需要授权门控时包一层自定义 `Tool`，先返回挂起再执行 |

`stdout` 与 `stderr` 依次拼接后作为结果文本返回（先 `stdout` 后 `stderr`，不保证按时间交错）。退出码非 0 时错误文本为 `命令退出码 <code>\n<完整输出>`：命令失败的原因（编译错误、权限拒绝、路径不存在）都在输出里，只给退出码会让模型盲猜重试。

## 九、编写建议

1. **描述与 schema 面向模型**：说明“何时使用、参数含义、返回什么、有什么限制”；参数描述写清格式与示例值，减少模型猜测。
2. **工具粒度适中**：一个工具做一件事；不要把几十种操作塞进一个 `action` 参数里，也不要拆得过碎导致模型要调用很多轮。
3. **控制输出体积**：工具结果会进入上下文并在后续每轮重新发送，长输出会显著增加 token 成本；默认截断（如 2000 字符或 256 KiB）并告知模型已截断。
4. **错误信息可行动**：告诉模型缺什么、允许范围是什么、下一步可以怎么做；不要把内部堆栈或敏感信息回传给模型。
5. **校验所有输入**：路径穿越、绝对路径、超长字符串、非法枚举、负数、空值都要处理；不要 `unwrap`。
6. **幂等与副作用**：模型可能重复调用同一工具；写操作要能识别重复或通过挂起让宿主确认。内核不会自动去重。
7. **高风险操作先挂起**：删除、转账、发消息、执行不可逆命令等工具先返回 `ToolOutcome::Suspend(permission)`，由宿主决定是否执行。
8. **异步友好**：`execute` 是 `async fn`，长耗时操作要能被取消；阻塞 IO 用 `spawn_blocking` 或异步替代。
9. **名称稳定**：工具名进入模型提示与历史，改名会让旧上下文里的调用失效；升级工具时尽量保持名称与参数兼容。

## 十、测试工具

外部代码无法直接构造 `RunCx`，因此工具的离线测试推荐两种方式：

1. **把纯逻辑抽成普通函数单测**：参数校验、路径检查、格式化输出等写成不依赖 `RunCx` 的函数，直接 `#[test]`。
2. **用自定义 `Llm` 驱动完整循环**：写一个返回固定 `Chunk` 序列的脚本化模型，让 `Agent` 真正调用工具并检查 `Outcome::Suspended`、`Outcome::Answer` 与 `messages`。`examples/tool_guide.rs` 的 `--check` 模式就是完整示范：

```bash
cargo run --example tool_guide -- --check
```

该模式依次触发：

- `word_count` 正常返回 → 工具消息 `字符数: 16, 词数: 3`；
- `read_file` 传入 `../etc/passwd` → 工具消息 `工具执行失败: 路径越界：只允许读取允许目录内的相对路径`；
- `delete_file` 返回挂起 → `Outcome::Suspended`，挂起前上下文包含前两个工具结果；
- 宿主补 `Message::tool(call_id, "已授权：删除操作已模拟完成")` 后 `Agent::resume` 续跑 → 模型返回最终答案。

脚本化模型实现要点：

```rust
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use futures::stream;

#[derive(Clone)]
struct ScriptedLlm {
    rounds: Arc<Mutex<VecDeque<Vec<Chunk>>>>,
}

#[async_trait]
impl Llm for ScriptedLlm {
    async fn stream(&self, _cx: &RunCx, _req: ChatRequest) -> Result<LlmStream, LlmError> {
        let chunks = self.rounds.lock().unwrap().pop_front().unwrap_or_default();
        Ok(Box::pin(stream::iter(chunks.into_iter().map(Ok))))
    }
}
```

第一轮返回三个 `Chunk::ToolCall(ToolCallDelta { index, id, name, arguments })` 与一个 `Chunk::Done`；第二轮返回 `Chunk::Content` 与 `Chunk::Done`。恢复时复用同一个 `ScriptedLlm` 克隆，轮次游标自然前进。

## 十一、常见坑

1. `ToolOutcome::Done` 即使文本表示失败，`ToolExecEnd.success` 仍为 `true`；需要失败语义请返回 `Err`。
2. `ToolOutcome::Suspend` 不会发送 `ToolExecEnd`，同轮剩余工具也不会执行。
3. 挂起恢复后内核不会重跑工具，宿主必须自己执行动作并把结果写入 `tool` 消息。
4. 非法 JSON 参数不会进入 `execute`，工具看不到这次调用；不要依赖工具内部再解析原始字符串。
5. `args` 可能是任意 JSON 类型，先 `args.get(...)` 再取类型，不要直接 `args["x"].as_str().unwrap()`。
6. `.executor(...)` 与 `.tool(...)` 混用会丢弃 `.tool()` 注册的工具；自定义执行器的 `tools()` 默认返回空。
7. 工具输出会进入上下文并在每轮重复发送，长输出既慢又贵。
8. 工具 future 在取消时会被丢弃，异步清理（关闭连接、回滚临时状态）不能依赖 `Drop` 中的异步操作，应在取消分支里显式处理。
9. `Bash` 不做命令白名单校验；需要授权时用自定义工具包一层挂起。
10. WASM 目标没有 `Bash`，自定义工具也要避免依赖本地文件系统与进程 API。

## 十二、配套示例

```bash
# 离线校验：脚本化模型依次调用三个工具，覆盖成功、错误、挂起与恢复
cargo run --example tool_guide -- --check

# 真实模型：让模型自行决定调用 word_count / read_file / delete_file
cargo run --example tool_guide -- "请用 word_count 统计文本 hello rust world，用 read_file 读取 Cargo.toml 的前几行，再用 delete_file 删除 /tmp/demo.txt"

# 挂起授权最小示例
cargo run --example custom_tool
```

`examples/tool_guide.rs` 包含完整可运行代码：`WordCount`、`ReadFile`（读取 `.value` 注入的 `AppConfig` 并做路径校验）、`DeleteFile`（返回挂起）、`ScriptedLlm` 离线模型与挂起恢复循环。
