---
name: rice-tool-dev
description: >
  为 rice 编写自定义工具：实现 Tool trait、选择 ToolOutcome 三态（Done / Suspend / Err）、
  校验参数、读取 RunCx 注入值、协作取消、挂起授权、使用 Toolbox 或自定义 ToolExecutor，
  以及包装内置 Bash。当要新增或修改 rice 工具、排查工具未被调用、工具失败回传或
  挂起授权流程时使用；触发词：自定义工具、Tool trait、ToolOutcome、ToolExecutor、Toolbox、
  工具挂起、permission、ask_user、参数 schema、Bash 工具、rice 工具。
metadata:
  name_zh: Rice 工具开发
  version: "1.0.0"
  author: Ray
---

# Rice 工具开发指南

工具通过 `Tool` trait 声明名称、描述、JSON Schema 与异步执行逻辑，返回 `ToolOutcome`（正常完成或挂起）或 `Err`（回传模型失败信息）。完整说明与示例见 [references/tool-guide.md](references/tool-guide.md)。

## 何时使用

- 为 `rice` 新增自定义 `Tool`
- 工具需要读取宿主配置、协作取消、超时或人工授权挂起
- 实现或排查自定义 `ToolExecutor`、`Toolbox` 注册与工具分发
- 需要包装或约束内置 `Bash` 工具

库的整体调用、事件、挂起恢复与 `Registry` 见 `rice-usage` 技能；钩子见 `rice-hook-dev` 技能。

## 核心决策路由

### 1. 先选返回值

| 场景 | 返回 | 内核行为 | 事件 |
|---|---|---|---|
| 正常完成 | `Ok(ToolOutcome::Done(text))` | 发 `tool_exec_end(success=true, result=text)`，`text` 原样作为 `role=tool` 消息 | `success=true` |
| 业务/参数/IO 错误 | `Err(e)` | 发 `tool_exec_end(success=false, error)`，回传 `工具执行失败: <e>`，循环继续 | `success=false` |
| 需要人工授权或补充信息 | `Ok(ToolOutcome::Suspend(request))` | 发 `messages_snapshot`、`suspend`、`complete`、`stop(suspended)`，返回 `Outcome::Suspended` | 不发 `tool_exec_end` |

`Done` 即使文本表达失败，`success` 仍为 `true`；需要 `success=false` 就返回 `Err`。

### 2. 最小 Tool 模板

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

注册：`Agent::ask("...").tool(WordCount).run().await?`。

- `Tool` 要求 `Send + Sync + 'static`；`execute` 只有 `&self`，跨调用状态用 `Arc<Mutex<_>>`、原子类型。
- `name` 稳定且唯一；`description` 与参数说明写给模型看，必须说明用途、限制与参数格式。
- `parameters` 顶层为 `{"type":"object","properties":{...},"required":[...]}`。

### 3. 参数校验

内核先把模型输出的 `arguments` 文本解析为 `Value`：

- 空或全空白 → `{}`；
- 非法 JSON → 不调用工具，回传 `工具执行失败: 参数解析失败: <serde_json 错误>`；
- 合法 JSON 原样传入，可能是对象、数组、字符串、数字或 `null`。

工具必须自己校验：

```rust
let Some(text) = args.get("text").and_then(Value::as_str) else {
    return Err("缺少 text 参数（必须是字符串）".into());
};
```

禁止 `args["x"].as_str().unwrap()`；对路径、命令、URL、ID 做边界校验；错误信息写清缺什么、允许范围与修正方向。

### 4. 读取 RunCx 与宿主注入值

宿主：`.value(AppConfig { allowed_dir })`。工具：`cx.get::<AppConfig>()`（按类型为键，未注入返回 `None`，同类型后注入覆盖先注入）。

```rust
use std::path::{Component, Path};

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
    let content = std::fs::read_to_string(cfg.allowed_dir.join(rel_path))
        .map_err(|e| format!("读取失败: {e}"))?;
    let shown: String = content.chars().take(2000).collect();
    Ok(ToolOutcome::Done(shown))
}
```

`cx` 还提供 `run_id()`、`task_id()`、`is_cancelled()`、`cancelled().await`。`cx.get` 返回借用，不能跨 `await` 持有；需要时先克隆所需数据。大文件或阻塞 IO 用异步 IO 或 `spawn_blocking`。

### 5. 挂起授权

```rust
use rice::ExternalInputRequest;

Ok(ToolOutcome::Suspend(ExternalInputRequest::permission(
    "delete_file",
    args,
    json!({"reason": "删除文件不可恢复，需要用户确认"}),
)))
```

- `permission(tool, args, details)` 生成 `kind="permission"`；`ask_user(tool, args, details)` 生成 `kind="ask_user"`，`details` 放宿主自定义信息（如问题列表）。
- `request.tool_call_id` 由内核挂起时回填；挂起不发送 `tool_exec_end`，同轮剩余工具不执行。
- 恢复时内核**不会**重跑工具：宿主批准后自行执行动作，把结果或拒绝原因写入 `Message::tool(&request.tool_call_id, decision)`，再 `Agent::resume(history)`。
- 同一 assistant 消息有多个工具调用时串行执行，首个挂起即返回；后续调用没有 `tool` 结果，端点要求配对时宿主补 `Message::tool`。

### 6. 取消与超时

内核用 `select` 将工具 future 与取消令牌竞速，取消时丢弃 future 并以 `Error::Cancelled` 收尾。工具协作方式：

```rust
tokio::select! {
    result = do_work() => result,
    _ = cx.cancelled() => Err("操作被取消".into()),
}
```

- 启动子进程的工具在取消或超时时终止子进程及进程组。
- 取消不回滚已发生副作用；高风险操作先挂起授权，再执行。
- 外部调用用 `tokio::time::timeout` 包住并返回可读错误，不把超时留给模型重试。

内置 `Bash` 行为：

| 项 | 值 |
|---|---|
| 名称 / 参数 | `bash` / `{"command": "<shell 命令>"}` |
| 工作目录 | `Bash::new().work_dir(dir)`，默认继承当前进程 |
| 超时 | 默认 `120s`，`Bash::new().timeout(d)` 调整；超时杀进程组 |
| 输出上限 | `262144` 字节，截断标注 `[输出超过 262144 字节上限，已截断，丢弃 N 字节]` |
| 输出合并 | 先 `stdout` 后 `stderr` 拼接 |
| 失败 | 退出码非 0 返回 `命令退出码 <code>`，其后附完整输出 |
| 取消 | 返回 `命令被取消` 并杀进程组 |
| 等待 | `try_wait` 轮询（5→50ms 退避），不用 `Child::wait()`（依赖退出通知投递到 runtime，实测被拖到超时值）；读取以「退出标志 + 300ms 宽限期」收尾，不等管道 EOF |
| 安全 | 不做命令白名单；需要授权门控时包一层自定义 `Tool`，先挂起再执行 |
| 平台 | 仅 native；WASM 不编译 `tools` 模块 |

### 7. 注册、Toolbox 与自定义 Executor

- `.tool(...)` 注册到内置 `Toolbox`：按名称索引，重名后注册覆盖先注册；`specs()` 按名称排序。
- `.executor(...)` 替代内置 `Toolbox`，`.tool()` 注册的工具被忽略；自定义执行器的 `tools()` 默认返回空，模型将看不到工具。
- 未注册工具名返回 `rice: 未注册工具 "<name>"`。

```rust
use rice::{ToolExecutor, ToolSpec, Toolbox};

struct LoggingExecutor {
    inner: Toolbox,
}

#[async_trait]
impl ToolExecutor for LoggingExecutor {
    async fn execute(&self, cx: &RunCx, name: &str, args: Value) -> Result<ToolOutcome, BoxError> {
        println!("[executor] {name} {args}");
        self.inner.execute(cx, name, args).await
    }

    fn tools(&self) -> Vec<ToolSpec> {
        self.inner.tools()
    }
}
```

`Toolbox` 本身实现 `ToolExecutor`，可直接 `.executor(toolbox)`。

### 8. 测试工具

`RunCx::new` 是 crate 内部 API，外部无法直接构造；离线测试两条路：

1. 把参数校验、路径检查、格式化输出抽成普通函数单测。
2. 用自定义 `Llm` 返回固定 `Chunk` 序列驱动 `Agent`，覆盖成功、错误、挂起与恢复；参考 `examples/tool_guide.rs` 的 `--check` 模式：

```bash
cargo run --example tool_guide -- --check
```

脚本化模型每轮返回 `Vec<Chunk>`：第一轮多个 `Chunk::ToolCall(ToolCallDelta { index, id, name, arguments })` 加 `Chunk::Done`；恢复后第二轮返回 `Chunk::Content` 加 `Chunk::Done`。

### 9. 易忽略细节

1. 非法 JSON 参数不会进入 `execute`，工具无法在内部补救。
2. `args` 可能是任意 JSON 类型，直接索引或 `unwrap` 会 panic。
3. 取消时 future 被丢弃，异步清理不能只依赖 `Drop`。
4. `Bash` 无命令白名单，高风险命令先经自定义工具挂起授权。

## 参考与验证

- 完整协议、示例代码、Bash 细节、自定义执行器与测试模板：`references/tool-guide.md`
- 项目示例：`examples/tool_guide.rs`（`--check` 离线覆盖成功/错误/挂起/恢复）、`examples/custom_tool.rs`
- 改动后验证：`cargo test`、`cargo clippy --all-targets`、`cargo run --example tool_guide -- --check`

## 纪律边界

- 禁止 `unwrap()`、越界索引、除零等 panic；内核不捕获工具 panic。
- 禁止把模型提供的路径、命令、URL、标识符直接当作可信输入。
- 禁止在挂起前执行不可逆副作用；授权必须发生在动作之前。
- 禁止忽略取消：长耗时工具必须检查 `cx.is_cancelled()` 或等待 `cx.cancelled()`。
- 禁止在工具里阻塞长时间同步 IO；使用异步 IO 或 `spawn_blocking`。
- 禁止依赖 `Done` 触发失败事件；失败语义用 `Err`。
- 禁止在 `.executor(...)` 模式中假定 `.tool(...)` 仍生效。

### 失败模式（现象 → 原因 → 动作）

| 现象 | 原因 | 动作 |
|---|---|---|
| 工具完全没被调用 | 参数 JSON 非法或工具名未注册 | 检查模型输出与 `tools()` 定义；对齐 `name` |
| 模型看不到工具 | `.executor` 忽略 `.tool`，或 `tools()` 返回空 | 改用 `.tool()`，或让 `tools()` 返回完整 `ToolSpec` |
| 工具失败但 `success=true` | 返回了 `Done` 而非 `Err` | 改为 `Err(...)` 返回 |
| 挂起恢复后动作没执行 | 内核不重跑挂起的工具 | 宿主批准时执行动作并写入 `Message::tool` |
| 外部测试构造不了 `RunCx` | `RunCx::new` 为 crate 内部 API | 用自定义 `Llm` 驱动 `Agent`，或抽纯函数单测 |
| 工具结果让上下文爆炸 | 输出未截断且每轮重发 | 截断输出并告知模型已截断 |
| 取消后子进程残留 | 未终止进程组 | 取消/超时分支杀掉进程组并等待退出 |
