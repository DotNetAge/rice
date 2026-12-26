---
name: ratom-tool-dev-zh
description: >
  为 ratom 编写自定义工具：实现 Tool trait、返回 ToolResult（text / images / request）或 Err、
  校验参数、读取 RunCx 注入值、协作取消、发授权请求、使用 Toolbox 或自定义 ToolExecutor，
  以及包装内置 Bash。当要新增或修改 ratom 工具、排查工具未被调用、工具失败回传或
  授权请求流程时使用；触发词：自定义工具、Tool trait、ToolResult、ToolExecutor、Toolbox、
  工具问人、permission、ask_user、参数 schema、Bash 工具、ratom 工具。
metadata:
  name_zh: Ratom 工具开发
  version: "1.0.0"
  author: Ray
---

# Ratom 工具开发指南

工具通过 `Tool` trait 声明名称、描述、JSON Schema 与异步执行逻辑，返回 `ToolResult`（文本 / 图片 / 问人请求）或 `Err`（回传模型失败信息）。完整说明与示例见 [references/tool-guide.md](references/tool-guide.md)。

## 何时使用

- 为 `ratom` 新增自定义 `Tool`
- 工具需要读取宿主配置、协作取消、超时或人工授权
- 实现或排查自定义 `ToolExecutor`、`Toolbox` 注册与工具分发
- 需要包装或约束内置 `Bash` 工具

库的整体调用、事件、问人与重起、`Registry`、参考工具集 `Toolkit` 与 `skill`/`mcp` 清单见 `ratom-usage-zh` 技能；派发与多 Agent 编排不在本库（`docs/DESIGN.md` §九）；钩子见 `ratom-hook-dev-zh` 技能。

## 核心决策路由

### 1. 先选返回值

| 场景 | 返回 | 内核行为 | 事件 |
|---|---|---|---|
| 正常完成 | `Ok(ToolResult::text(text))` | 发 `tool_exec_end(success=true, result=text)`，`text` 原样作为 `role=tool` 消息 | `success=true` |
| 业务/参数/IO 错误 | `Err(e)` | 发 `tool_exec_end(success=false, error)`，回传错误文案（`Agent::use_zh()` 后为 `工具执行失败: <e>`，默认英文 `Tool failed: <e>`），循环继续 | `success=false` |
| 需要人授权或补充信息 | `Ok(ToolResult::needs_input(request))` | 发 `needs_input`、`complete`、`stop(needs_input)`，返回 `Outcome::Stopped{reason: NeedsInput}` | 不发 `tool_exec_end` |

`Ok` 即使文本表达失败，`success` 仍为 `true`；需要 `success=false` 就返回 `Err`。`ToolResult` 带 `text` / `images` / `request`：`images` 不进 `tool_exec_end`，整轮工具结束后追加为一条 user 图片消息；超 25000 字符的 `text` 由内核头尾截断兜底。

模型面文案有 `En`（默认）与 `Zh` 两套：`Tool::description(&self, lang)` 与 `Tool::parameters(&self, lang)` 收 `Lang` 决定返回哪套文案，执行期用 `cx.lang()` 取本次运行语言；宿主调 `Agent::use_zh()` 切中文。

### 2. 最小 Tool 模板

```rust
use async_trait::async_trait;
use ratom::{BoxError, Lang, RunCx, Tool, ToolResult};
use serde_json::{Value, json};

struct WordCount;

#[async_trait]
impl Tool for WordCount {
    fn name(&self) -> &str {
        "word_count"
    }

    fn description(&self, _lang: Lang) -> &str {
        "统计一段文本的字符数与词数"
    }

    fn parameters(&self, _lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "要统计的文本"}
            },
            "required": ["text"]
        })
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let lang = cx.lang();
        let args =
            ratom::tools::args::normalize_args("word_count", lang, &self.parameters(lang), &args)?;
        let Some(text) = args.get("text").and_then(Value::as_str) else {
            return Err(ratom::tools::error::missing_param(lang, "word_count", "text").into());
        };
        let chars = text.chars().count();
        let words = text.split_whitespace().count();
        Ok(ToolResult::text(format!(
            "字符数: {chars}, 词数: {words}"
        )))
    }
}
```

注册：`Agent::ask("...").tool(WordCount).run().await?`。

- `Tool` 要求 `Send + Sync + 'static`；`execute` 只有 `&self`，跨调用状态用 `Arc<Mutex<_>>`、原子类型。
- `name` 稳定且唯一；`description(lang)` 与 `parameters(lang)` 写给模型看，必须说明用途、限制与参数格式；需要中英两套文案时按 `lang` 分支（`lang.is_zh()`）。
- `parameters(lang)` 顶层为 `{"type":"object","properties":{...},"required":[...]}`。
- 可选实现 `fn supports_parallel(&self) -> bool`（默认 `false`）；只有只读、无副作用、不问人的工具才返回 `true`。

### 3. 参数校验

内核先把模型输出的 `arguments` 文本解析为 `Value`：

- 空或全空白 → `{}`；
- 非法 JSON → 不调用工具，回传参数解析失败文案（中文 pack：`工具执行失败: 参数解析失败: <serde_json 错误>`）；
- 合法 JSON 原样传入，可能是对象、数组、字符串、数字或 `null`。

工具必须自己校验：

```rust
let lang = cx.lang();
let args = ratom::tools::args::normalize_args("word_count", lang, &self.parameters(lang), &args)?;
let Some(text) = args.get("text").and_then(Value::as_str) else {
    return Err(ratom::tools::error::missing_param(lang, "word_count", "text").into());
};
```

禁止 `args["x"].as_str().unwrap()`；对路径、命令、URL、ID 做边界校验；错误信息写清缺什么、允许范围与修正方向。**所有工具（含内核 `skill`、内置工具与自定义工具）必须使用 `tools::error` 三段式柔性异常（动作 / 原因 / 下一步），每个构造函数第一个参数都是 `Lang`**，不得裸返回「加载失败」或「请重试」；参数名解析统一走 `tools::args::normalize_args(tool, lang, &self.parameters(lang), &args)`，它把顶层与嵌套对象的键归一化到 canonical snake_case（兼容大驼峰、小驼峰、下划线、连字符、全小写、全大写）、精确匹配优先，未知键经 `tools::error::unknown_param(lang, tool, got, suggestions)` 给出最接近的合法参数名与下一步引导。

### 4. 读取 RunCx 与宿主注入值

宿主：`.value(AppConfig { allowed_dir })`。工具：`cx.get::<AppConfig>()`（按类型为键，未注入返回 `None`，同类型后注入覆盖先注入）。

```rust
use std::path::{Component, Path};

async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
    let lang = cx.lang();
    let args =
        ratom::tools::args::normalize_args("read_allowed", lang, &self.parameters(lang), &args)?;
    let Some(rel) = args.get("path").and_then(Value::as_str) else {
        return Err(ratom::tools::error::missing_param(lang, "read_allowed", "path").into());
    };
    let Some(cfg) = cx.get::<AppConfig>() else {
        return Err(ratom::tools::error::missing_context(lang, "read_allowed", "AppConfig").into());
    };
    let rel_path = Path::new(rel);
    if rel_path.is_absolute()
        || rel_path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(ratom::tools::error::guide(
            lang,
            "尝试读取允许目录外的路径",
            "路径越界，工具只允许读取配置目录内的相对路径",
            "改用允许目录内的相对路径后重新调用",
        )
        .into());
    }
    let target = cfg.allowed_dir.join(rel_path);
    let content = std::fs::read_to_string(&target)
        .map_err(|e| ratom::tools::error::file_error(lang, "读取", &target, &e))?;
    let shown: String = content.chars().take(2000).collect();
    Ok(ToolResult::text(shown))
}
```

`cx` 还提供 `lang()`、`run_id()`、`is_cancelled()`、`cancelled().await`。`cx.get` 返回借用，不能跨 `await` 持有；需要时先克隆所需数据。大文件或阻塞 IO 用异步 IO 或 `spawn_blocking`。`tools::error::guide(lang, action, cause, next)` 在 `Lang::En` 下输出英文三段式，`Lang::Zh` 下输出「我…。\n原因：…。\n下一步我应该：…。」。

### 5. 授权请求

```rust
use ratom::ExternalInputRequest;

Ok(ToolResult::needs_input(ExternalInputRequest::new(
    "delete_file",
    args,
    json!({"reason": "删除文件不可恢复，需要用户确认", "recoverable": true}),
)))
```

- `ExternalInputRequest::new(tool, args, details)` 只描述「要问什么」；`details` 放宿主自定义信息（授权范围、问题列表），必须可序列化——它要跨进程、跨语言边界（GUI / TUI / WebSocket）。参考工具集的 `ask_user` 在 `details.questions` 放归一化后的 `[{id, header, question, options}]`。
- `request.tool_call_id` 由内核收尾前回填；返回请求后不发送 `tool_exec_end`，同轮剩余工具不执行，那一轮不提交。
- 内核**不会**重跑工具：宿主补一条 `Message::tool(&request.tool_call_id, reply.as_tool_text())` 后 `Agent::resume(history)` 重起。授权是重入式的——批准登记在注入的 policy 实例上，模型下一轮重调时 `decide` 命中 `Allow` 才真执行。回答只有两种：配合 / 不配合（取消归入不配合）。
- 同一 assistant 消息的多个工具调用中，写类与问人类串行（仅连续只读工具可并发，结果仍按调用顺序回填）；首个请求即收尾，后续调用没有 `tool` 结果，端点要求配对时内核的 `normalize_tool_pairs` 会补。

### 6. 取消与超时

内核用 `select` 将工具 future 与取消令牌竞速，取消时丢弃 future 并以 `Error::Cancelled` 收尾。工具协作方式：

```rust
tokio::select! {
    result = do_work() => result,
    _ = cx.cancelled() => Err("操作被取消".into()),
}
```

- 启动子进程的工具在取消或超时时终止子进程及进程组。
- 取消不回滚已发生副作用；高风险操作先发授权请求，再执行。
- 外部调用用 `tokio::time::timeout` 包住并返回可读错误，不把超时留给模型重试。

内置 `Bash` 行为：

| 项 | 值 |
|---|---|
| 名称 / 参数 | `bash` / `command` 必填；可选 `timeout`（秒，上限 `300`）、`working_dir`、`justification`、`prefix_rule` |
| 工作目录 | 构造器 `Bash::new().work_dir(dir)` 或 per-call `working_dir`（per-call 优先，须在基准内）；都未指定继承当前进程 |
| 超时 | 构造器 `timeout(d)` 或 per-call `timeout`（缺省 `120s`，上限 `300s`）；超时杀进程组；有部分输出走 `Done` + `[已超时：超过 N 秒被终止，输出可能不完整]`，无输出走 `command_timeout` 三段式 |
| 输出上限 | `262144` 字节，截断标注 `[输出超过 262144 字节上限，已截断，丢弃 N 字节]` |
| 输出合并 | 先 `stdout` 后 `stderr` 拼接 |
| 失败 | 退出码非 0 返回 `Err`，首行 `命令退出码 <code>`，其后完整输出，再接原因与下一步（`tools::error::command_failed`） |
| 取消 | 返回 `error::cancelled(cx.lang(), "bash")` 三段式并杀进程组 |
| 环境注入 | 构造器 `Bash::with_env([("FOO", "bar")])` 追加/覆盖；默认继承当前进程 |
| 等待 | `try_wait` 轮询（5→50ms 退避），不用 `Child::wait()`（依赖退出通知投递到 runtime，实测被拖到超时值）；读取以「退出标志 + 300ms 宽限期」收尾，不等管道 EOF |
| 安全 | 不做命令白名单；`working_dir` 不是沙箱；需要授权门控时包一层自定义 `Tool`，先发请求再执行 |
| 平台 | 仅 native；WASM 不编译 `bash` 与文件类工具（`tools::error` 跨平台） |

### 7. 注册、Toolbox 与自定义 Executor

- `.tool(...)` 注册到内置 `Toolbox`：按名称索引，重名后注册覆盖先注册；`specs(lang)` 按名称排序。
- `.executor(...)` 替代内置 `Toolbox`，`.tool()` 注册的工具被忽略；自定义执行器的 `tools(lang)` 默认返回空，`supports_parallel(name)` 默认返回 `false`，模型将看不到工具 / 不会并发。
- 未注册工具名返回错误（`use_zh()` 后 `ratom: 未注册工具 "<name>"`，默认英文 `ratom: tool is not registered "<name>"`）。

```rust
use ratom::{Lang, ToolExecutor, ToolSpec, Toolbox};

struct LoggingExecutor {
    inner: Toolbox,
}

#[async_trait]
impl ToolExecutor for LoggingExecutor {
    async fn execute(&self, cx: &RunCx, name: &str, args: Value) -> Result<ToolResult, BoxError> {
        println!("[executor] {name} {args}");
        self.inner.execute(cx, name, args).await
    }

    fn tools(&self, lang: Lang) -> Vec<ToolSpec> {
        self.inner.tools(lang)
    }

    // 默认不支持并发；需要时按名称声明。
    fn supports_parallel(&self, name: &str) -> bool {
        self.inner.supports_parallel(name)
    }
}
```

`Toolbox` 本身实现 `ToolExecutor`，可直接 `.executor(toolbox)`。

### 8. 测试工具

`RunCx::new` 是 crate 内部 API，外部无法直接构造；离线测试两条路：

1. 把参数校验、路径检查、格式化输出抽成普通函数单测。
2. 用自定义 `Llm` 返回固定 `Chunk` 序列驱动 `Agent`：第一轮返回若干 `Chunk::ToolCall(ToolCallDelta { index, id: Some(..), name: Some(..), arguments: Some(..) })` 加 `Chunk::Done`，补答复重起后第二轮返回 `Chunk::Content` 加 `Chunk::Done`。完整可运行程序（含 `ScriptedLlm` 与「停 → 补答复 → 重起」）见 `references/tool-guide.md` 第十三节。

### 9. 易忽略细节

1. 非法 JSON 参数不会进入 `execute`，工具无法在内部补救。
2. `args` 可能是任意 JSON 类型，直接索引或 `unwrap` 会 panic。
3. 取消时 future 被丢弃，异步清理不能只依赖 `Drop`。
4. `Bash` 无命令白名单，高风险命令先经自定义工具发授权请求。

## 参考与验证

- 完整协议、Bash 细节、自定义执行器、脚本化模型测试与完整可运行程序：`references/tool-guide.md`（完整程序见第十三节）
- 自测：`cargo check`；离线验证用脚本化 `Llm` 驱动（模板见 `references/tool-guide.md` 第十一节），不需要模型端点

## 纪律边界

- 禁止 `unwrap()`、越界索引、除零等 panic；内核有 `catch_unwind` 兜底，但 panic 后 future 被丢弃、兜底不是许可。
- 禁止把模型提供的路径、命令、URL、标识符直接当作可信输入。
- 禁止在授权前执行不可逆副作用；授权必须发生在动作之前。
- 禁止忽略取消：长耗时工具必须检查 `cx.is_cancelled()` 或等待 `cx.cancelled()`。
- 禁止在工具里阻塞长时间同步 IO；使用异步 IO 或 `spawn_blocking`。
- 禁止依赖 `Ok(ToolResult)` 触发失败事件；失败语义用 `Err`。
- 禁止在 `.executor(...)` 模式中假定 `.tool(...)` 仍生效。

### 失败模式（现象 → 原因 → 动作）

| 现象 | 原因 | 动作 |
|---|---|---|
| 工具完全没被调用 | 参数 JSON 非法或工具名未注册 | 检查模型输出与 `tools(lang)` 定义；对齐 `name` |
| 模型看不到工具 | `.executor` 忽略 `.tool`，或 `tools(lang)` 返回空 | 改用 `.tool()`，或让 `tools(lang)` 返回完整 `ToolSpec` |
| 工具失败但 `success=true` | 返回了 `Ok(ToolResult)` 而非 `Err` | 改为 `Err(...)` 返回 |
| 补答复后动作没执行 | 内核不重跑那个工具 | 宿主批准时执行动作并写入 `Message::tool`，或依赖重入式授权 |
| 外部测试构造不了 `RunCx` | `RunCx::new` 为 crate 内部 API | 用自定义 `Llm` 驱动 `Agent`，或抽纯函数单测 |
| 工具结果让上下文爆炸 | 输出未截断且每轮重发 | 截断输出并告知模型已截断 |
| 取消后子进程残留 | 未终止进程组 | 取消/超时分支杀掉进程组并等待退出 |
