---
updated: 2026-12-26
---
## 目录

- 一、工具在循环中的位置 [L33-L45]
- 二、最小工具模板 [L46-L113]
  - 2.1 五个方法 [L100-L113]
- 三、返回值：一种类型，三种配料 [L114-L178]
  - 3.1 `ToolResult { text, images }` [L118-L125]
  - 3.2 `request: Some(ExternalInputRequest)` —— 要人回答 [L126-L148]
  - 3.3 `Err(BoxError)` [L149-L178]
- 四、参数解析 [L179-L204]
- 五、读取运行时上下文 `RunCx` [L205-L288]
- 六、取消与超时 [L289-L307]
- 七、注册与执行器 [L308-L387]
  - 7.1 `.tool(...)` 与内置 `Toolbox` [L310-L338]
  - 7.2 自定义 `ToolExecutor` [L339-L387]
- 八、内置 `Bash` 工具 [L388-L418]
- 九、参考工具集（`tools` feature） [L419-L447]
- 十、编写建议 [L448-L460]
- 十一、测试工具 [L461-L490]
- 十二、常见坑 [L491-L504]
- 十三、完整可运行程序（停 → 补答复 → 重起） [L505-L624]
# 工具开发指南

说明如何为 `ratom` 编写自定义工具：`Tool` 协议、返回值的三种配料、参数校验、上下文读取、取消、授权请求、`Toolbox` 与自定义 `ToolExecutor`，并给出完整可运行程序。

> 覆盖范围：`Tool::execute -> Result<ToolResult, BoxError>`、内核图片通道 / 结果兜底 / 只读并发、`bash` 的 `justification` 与 `prefix_rule`、`tools::error` 三段式回执与 `tools::args` 全层级参数归一化。`tools` feature 提供六个文件工具、`Toolkit` 与 `task_write` / `task_list` / `ask_user`；`skill`（内核 `src/skill.rs`）在 native 下默认按 `.agents/skills` → `~/.agents/skills` 发现，宿主注入 `SkillRegistry` 即覆盖；`mcp` 只解析 `.agents/mcp.json` → `~/.agents/mcp.json` 清单，客户端运行时归生态包。派发与多 Agent 编排不在本库（`DESIGN.md` §九）。

相关文档（均在 ratom 仓库内）：`docs/USAGE.md`（库使用）、`docs/HOOK_GUIDE.md`（钩子）、`docs/DESIGN.md`（设计）、`docs/DESIGN-TOOLS.md`（参考工具集）。

## 一、工具在循环中的位置

内核每轮把模型返回的 `tool_calls` 按顺序交给 `ToolExecutor` 执行；连续只读工具（`supports_parallel=true`）可并发，结果与事件仍按原始调用顺序回填，写类与「要问人」的类保持串行：

1. 内核先用 `serde_json` 解析模型给出的 `arguments` 文本；空或全空白按 `{}` 处理，非法 JSON 则不调用工具，直接生成一条失败的工具结果。
2. 调用 `executor.execute(cx, name, args)`；执行过程与取消令牌竞速，并外包 panic 兜底（`catch_unwind`）。
3. 根据返回的 `ToolResult` 或错误决定后续（三种配料走同一条出口）：
   - `Ok(ToolResult { text, images, request: None })`：发 `ToolExecEnd { success: true, result: text }`，把 `text` 原样作为 `role=tool` 消息写入上下文，继续执行下一个工具或进入下一轮；`images` 暂存，整轮工具结束后追加为一条 user 图片消息（不进 `ToolExecEnd`）。
   - `Ok(ToolResult { request: Some(req), .. })`：发 `ToolExecStart`、`NeedsInput`、`Complete`、`Stop(needs_input)`，返回 `Outcome::Stopped { reason: NeedsInput, request: Some(req), .. }`；本轮不再执行剩余工具，也不发 `ToolExecEnd`（提前退出前先把已暂存图片追加进上下文）。
   - `Err(e)`：发 `ToolExecEnd { success: false, error: Some(e.to_string()) }`，把 `工具执行失败: <e>` 作为 `role=tool` 消息写入上下文，循环继续。

工具返回 `Err` 不会终止运行，也不会让 `run()` 返回 `Err`；它是给模型的反馈，模型可以据此修正参数或换一种做法。

## 二、最小工具模板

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

注册：

```rust
let out = Agent::ask("统计 hello rust world 的字符数和词数")
    .tool(WordCount)
    .run()
    .await?;
```

### 2.1 五个方法

| 方法 | 作用 | 注意 |
|---|---|---|
| `name(&self) -> &str` | 工具名，模型调用时使用 | 稳定、唯一；`Toolbox` 中重名时后注册覆盖先注册；`ToolSpec` 按名称排序 |
| `description(&self, lang: Lang) -> &str` | 工具用途说明，按 `lang` 取文案发给模型 | 写清“做什么、什么时候用、限制是什么”，模型据此决定是否调用；中英两套时按 `lang.is_zh()` 分支 |
| `parameters(&self, lang: Lang) -> Value` | JSON Schema 形式的参数定义 | 顶层应为 `{"type": "object", "properties": {...}, "required": [...]}`；标准 JSON Schema 字段最稳妥 |
| `async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError>` | 执行工具 | 必须自己校验 `args`；不要 `unwrap`；可恢复失败通过 `Err` 返回；本次运行语言取 `cx.lang()` |
| `fn supports_parallel(&self) -> bool`（默认 `false`） | 声明是否可与同轮其它只读工具并发 | 只有只读、无副作用、不问人的工具才返回 `true`；写类与问人类的保持 `false` |

`Lang` 只有 `En`（默认）与 `Zh` 两值；宿主调 `Agent::use_zh()` 切中文。工具描述、参数 schema 的 `description`、`tools::error` 回执、结果标记都按 `Lang` 取对应 pack。

`Tool` 要求 `Send + Sync + 'static`，工具实例会被移动进 `Agent`。需要跨调用保存状态时用内部可变性（`Arc<Mutex<_>>`、原子类型等），不要依赖 `&mut self`（`execute` 只拿到 `&self`）。

## 三、返回值：一种类型，三种配料

`Tool::execute` 只有一种成功形态 `Ok(ToolResult)`，以及一种可恢复失败 `Err(BoxError)`。`ToolResult` 的三个字段是配料，不是三个变体。

### 3.1 `ToolResult { text, images }`

- `text` 与 `images`：`text` 原样作为工具结果发给模型；`ToolExecEnd` 的 `success` 恒为 `true`，`result` 为 `text`（不含图片）。
- `images` 是视觉附件（`ImageData { mime, data }`，`data` 为 base64）：内核在整轮工具调用结束后追加一条 user 图片消息；`ToolExecEnd` 不携带图片，宿主从 `Outcome.messages` 读取。文本分支必须告诉模型「图像在紧随其后的消息里」。
- 即使文本内容表达的是业务失败，事件层仍是 `success=true`；如果希望 `success=false`，应返回 `Err`。
- 输出会进入上下文并在后续每一轮重新发送，务必精简；长输出请自行截断并说明截断。内核会对超过 25000 字符的 `text` 做头尾保留（中间插 `…已截断 N 字符；请缩小范围后重试…`），`images` 不动。
- 空字符串是合法的，模型会收到空结果。

### 3.2 `request: Some(ExternalInputRequest)` —— 要人回答

工具需要外部输入（人工授权、补充信息）时，把请求装进结果返回，**不要阻塞等待**：

```rust
use ratom::ExternalInputRequest;

async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
    Ok(ToolResult::needs_input(ExternalInputRequest::new(
        "delete_file",
        args,
        json!({"reason": "删除文件不可恢复，需要用户确认", "recoverable": true}),
    )))
}
```

- `ExternalInputRequest::new(tool, args, details)` 只描述「要问什么」；`details` 放宿主自定义信息（授权范围、问题列表等），必须可序列化——它要跨进程、跨语言边界（GUI / TUI / WebSocket）。`ask_user` 在 `details.questions` 放归一化后的 `[{id, header, question, options}]`。
- `tool_call_id` 在构造时为空，由内核在收尾前回填为对应 `tool_calls[i].id`。
- 返回请求之后，内核立即把本次运行正常收尾：`Outcome::Stopped { reason: NeedsInput, request: Some(req), .. }`；不发 `ToolExecEnd`，不执行同轮剩余工具，这一轮也不提交。
- 宿主补答复的方式：在 `out.messages()` 副本上追加 `Message::tool(&req.tool_call_id, reply.as_tool_text())`，再 `Agent::resume(history)` 重起一次运行。完整流程见本文第十三节与 `ratom-usage-zh` 技能第八节。

请求适用于「需要人决定是否放行」的工具；不要用 `std::thread::sleep` 或轮询等外部输入，那会占住循环且无法被取消。

### 3.3 `Err(BoxError)`

返回 `Err` 的场景：

- 参数缺失、类型不对、取值越界；
- 文件不存在、命令失败、网络请求失败；
- 权限不足、路径越界、业务规则拒绝；
- 需要中止本次调用并让模型看到原因的任何情况。

内核把错误转成错误回执回传模型（中文 pack：`工具执行失败: <错误 Display>`；默认英文 pack：`Tool failed: <错误 Display>`），并发出 `ToolExecEnd { success: false, error: Some(...) }`。错误信息应写清“哪里错了、模型可以怎么改”，例如 `缺少 text 参数（必须是字符串）` 比 `invalid args` 更有用。

内置工具（含 `bash`）统一用 `tools::error` 构造三段式回执（动作 / 原因 / 下一步；原因即错误本身时可省原因行），每个构造函数第一个参数都是 `Lang`，自定义工具照此格式：

```text
我调用 read 时缺少参数 "file_path"。
下一步我应该：按工具参数说明补齐 file_path 后重新调用。
```

`Lang::En` 下同一模板输出英文三段式（`I ...\nCause: ...\nNext I should: ...`）；`Lang::Zh` 下为上面的中文模板。

注意区分：

| 场景 | 返回 | 模型看到 | 事件 `success` |
|---|---|---|---|
| 正常完成 | `Ok(ToolResult::text(text))` | `text` | `true` |
| 业务上拒绝/参数错误 | `Err(e)` | `工具执行失败: <e>` | `false` |
| 需要人回答 | `Ok(ToolResult::needs_input(request))` | 本次运行收尾，等宿主补答复 | 不发 `ToolExecEnd` |

工具 MUST 自行避免 panic；内核用 `futures::FutureExt::catch_unwind` 兜底，把 panic 转成带「下一步」的错误文本回传模型，run 不中断——但兜底不是许可：`unwrap()`、越界索引、除零仍属缺陷。

## 四、参数解析

参数处理分两层：

1. 内核先把模型输出的 `arguments` 字符串解析为 `Value`：
   - 空或全空白 → `{}`；
   - 非法 JSON → 不调用工具，回传 `工具执行失败: 参数解析失败: <serde_json 错误>`；
   - 合法 JSON → 原样传给 `execute`（可能是对象、数组、字符串、数字或 `null`，不要假设一定是对象）。
2. 工具自己从 `Value` 取字段并校验类型：

```rust
async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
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
| `cx.lang()` | 本次运行的模型面文案语言（`Lang::En` / `Lang::Zh`），用于 `description`/`parameters`/`tools::error` |
| `cx.run_id()` | 本次运行实例 ID |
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
    fn description(&self, _lang: Lang) -> &str { "读取允许目录内的文本文件（最多返回 2000 个字符）" }
    fn parameters(&self, _lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "相对于允许目录的文件路径"}
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let lang = cx.lang();
        let args =
            ratom::tools::args::normalize_args("read_file", lang, &self.parameters(lang), &args)?;
        let Some(rel) = args.get("path").and_then(Value::as_str) else {
            return Err(ratom::tools::error::missing_param(lang, "read_file", "path").into());
        };
        let Some(cfg) = cx.get::<AppConfig>() else {
            return Err(ratom::tools::error::missing_context(lang, "read_file", "AppConfig").into());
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
        let total = content.chars().count();
        let shown: String = content.chars().take(2000).collect();
        let suffix = if total > 2000 { "\n[内容过长，已截断]" } else { "" };
        Ok(ToolResult::text(format!("{shown}{suffix}")))
    }
}
```

- `RunCx` 由内核构造并传入，外部代码不能自行构造（`RunCx::new` 是 crate 内部 API）；离线测试请通过自定义 `Llm` 驱动 `Agent`，见第十一节。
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
- 取消是协作式的：future 被丢弃后，已经发生的外部副作用不会回滚；高风险操作应先发出授权请求，待宿主确认后再执行。

超时由工具自己负责：`Bash` 默认 `120s`（构造器 `Bash::timeout` 或 per-call `timeout` 调整，上限 `300s`）；自定义工具如果执行外部调用，建议用 `tokio::time::timeout` 包住并返回可读的错误（如 `我执行命令时超时，超过 2 秒未完成。\n下一步我应该：把命令拆成更小的步骤后重试。`），不要把超时交给模型重试碰运气。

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
- `Toolbox` 按名称索引，重名时后注册的覆盖先注册的；`specs(lang)` 按名称排序后发给模型。
- 未注册工具名返回错误（中文 pack `ratom: 未注册工具 "<name>"`，英文 pack `ratom: tool is not registered "<name>"`），内核按普通工具错误回传模型。

直接使用 `Toolbox`：

```rust
let mut toolbox = Toolbox::new();
toolbox.register(WordCount).register(ReadFile);
let specs = toolbox.specs(Lang::Zh); // Vec<ToolSpec>，按名称排序
if let Some(tool) = toolbox.get("word_count") {
    println!("{}", tool.description(Lang::Zh));
}
```

`Toolbox` 也实现了 `ToolExecutor`，可以直接作为 `.executor(toolbox)` 传入。

### 7.2 自定义 `ToolExecutor`

需要动态路由、日志、限流、从数据库加载工具或接管工具定义时，实现 `ToolExecutor`：

```rust
use async_trait::async_trait;
use ratom::{BoxError, Lang, RunCx, ToolExecutor, ToolResult, ToolSpec, Toolbox};

struct LoggingExecutor {
    inner: Toolbox,
}

#[async_trait]
impl ToolExecutor for LoggingExecutor {
    async fn execute(&self, cx: &RunCx, name: &str, args: Value) -> Result<ToolResult, BoxError> {
        println!("[executor] 调用 {name}，参数 {args}");
        self.inner.execute(cx, name, args).await
    }

    fn tools(&self, lang: Lang) -> Vec<ToolSpec> {
        self.inner.tools(lang)
    }

    // 自定义执行器默认不支持并发；需要时按名称声明，内核只对连续只读批次并发。
    fn supports_parallel(&self, name: &str) -> bool {
        self.inner.supports_parallel(name)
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
- `tools(lang)` 返回的 `Vec<ToolSpec>` 就是发给模型的工具定义；默认实现返回空，模型将看不到任何工具。自定义执行器必须自行返回完整定义。
- `supports_parallel(name)` 默认返回 `false`（串行）；只有连续声明 `true` 的调用才会并发，结果仍按调用顺序回填。
- `execute()` 必须自己按名称分发；未注册名称建议返回与内置一致的错误文案（中文 pack `ratom: 未注册工具 "<name>"`，英文 pack `ratom: tool is not registered "<name>"`）。
- `ToolExecutor` 要求 `Send + Sync + 'static`，执行器随 `Agent` 移动，不能借用局部数据。

## 八、内置 `Bash` 工具

```rust
use std::time::Duration;
use ratom::Bash;

let bash = Bash::new()
    .work_dir("/path/to/project")
    .timeout(Duration::from_secs(30));
```

| 项 | 行为 |
|---|---|
| 工具名 | `bash` |
| 参数 | `command`（必填）；可选 `timeout`（秒，上限 `300`）、`working_dir`（须在基准目录内）、`justification`、`prefix_rule` |
| 参数校验 | 缺 `command` → `missing_param` 三段式；空白 → `invalid_value` 三段式 |
| 执行方式 | `bash -c <command>` |
| 工作目录 | 构造器 `work_dir` 或 per-call `working_dir`（per-call 优先，须在基准目录内）；都未指定继承当前进程 |
| 默认超时 | 构造器 `timeout`（缺省 `120s`），per-call `timeout` 覆盖，最终受 `300s` 上限；超时终止整个进程组 |
| 超时行为 | 有部分输出：返回 `Done` 并带 `[已超时：超过 N 秒被终止，输出可能不完整]`；无输出：`command_timeout` 三段式 |
| 输出上限 | `256 KiB`（`262144` 字节），边读边丢、超出部分不占内存，末尾标注 `[输出超过 262144 字节上限，已截断，丢弃 N 字节]` |
| 失败判定 | 退出码非 0 返回 `Err`，首行 `命令退出码 <code>`，其后附完整输出，再接原因与下一步（`tools::error::command_failed`） |
| 取消 | 监听 `cx.cancelled()`，取消时杀掉进程组并返回 `error::cancelled(cx.lang(), "bash")` 三段式 |
| 环境注入 | 构造器 `Bash::with_env([("FOO", "bar")])` 追加/覆盖子进程环境变量；默认继承当前进程 |
| 等待方式 | `try_wait` 轮询（5→50ms 退避），不用 `Child::wait()`：后者依赖退出通知投递到当前 runtime，多 runtime 场景下会被拖到超时值 |
| 收尾 | 输出读取不等管道 EOF：子进程退出后最多再汲取 300ms，避免孙进程持有写端导致永不结束 |
| 平台 | 仅 native 目标；WASM 目标不编译 `bash`、`file`/`ask_user`/`toolkit`，但 `tools::error` 与 `task` 跨平台 |
| 安全 | 不做命令白名单校验，模型给出的命令会直接执行；`working_dir` 不是沙箱（命令内 `cd ..`、绝对路径仍可离开）；需要授权门控时包一层自定义 `Tool`，先返回授权请求再执行 |

`stdout` 与 `stderr` 依次拼接后作为结果文本返回（先 `stdout` 后 `stderr`，不保证按时间交错）。退出码非 0 时错误文本首行为 `命令退出码 <code>`，其后是完整输出：命令失败的原因（编译错误、权限拒绝、路径不存在）都在输出里，只给退出码会让模型盲猜重试；在输出后再追加原因与下一步。`justification` 与 `prefix_rule` 在 `Prompt` 时随 `request.details` 交给宿主审批界面。

## 九、参考工具集（`tools` feature）

`DESIGN-TOOLS.md` 是参考工具集的完整规格；本节只列使用入口。`tools` feature 默认关闭，开启后经 `Toolkit` 一次装配：

```rust
use std::sync::Arc;
use ratom::tools::{MemoryFileState, Preset, Toolkit};
use ratom::tools::state::{FileState, TaskStore};
use ratom::tools::memory::MemoryTaskStore;

let agent = Toolkit::new(workdir)
    .file_state(Arc::new(MemoryFileState::new()) as Arc<dyn FileState>)
    .tasks(Arc::new(MemoryTaskStore::new()) as Arc<dyn TaskStore>)
    .preset(Preset::Full)
    .install(Agent::ask("整理一下这个项目的待办"));
```

| 预设 | 注册的工具 |
|---|---|
| `Preset::Minimal` | `bash` `read` `write` `edit` |
| `Preset::Standard`（默认） | Minimal + `ls` `grep` `glob` |
| `Preset::Full` | Standard + `task_write` `task_list` `ask_user` + `skill`（11 个）；native 下未注入 `skills(registry)` 时自动按社区约定发现，注入即覆盖，wasm 下未注入则跳过 |

- **文件类**：`ls` `read`（支持读图，需 `with_image_reading(true)`）`grep` `glob` 只读，声明 `supports_parallel() = true`；`write` `edit` 写前校验（注入 `FileState` 时）、受保护路径硬拒绝、工作目录外写走 `PermissionPolicy` 三态。上限集中在 `FileLimits`（各字符预算 20000，低于内核 `TOOL_RESULT_MAX_CHARS = 25000`）。
- **任务类**（`task_write` / `task_list`）：全量替换清单（无 id、无状态机），回执只给摘要；`TaskStore` 未注入时返回 `missing_context` 引导错误。`Toolkit::task_tools(agent)` 可单独追加这两个工具。
- **提问类**（`ask_user`）：只负责发出请求，不做 UI；一次 1–3 题、每题 2–3 个互斥选项、`header` ≤12 字符，`details.questions` 为归一化后的问题列表。约束：同轮只会有第一个请求生效，其余被丢弃（`DESIGN-TOOLS.md` §9.2）。
- **技能与 MCP 清单**：native 下 `FsSkillRegistry::new(workdir)` 按 `.agents/skills` → `~/.agents/skills` 动态发现 `SKILL.md`（兼容 `skill.md`，项目覆盖用户），`with_roots` 可扩展目录；`SkillDoc.location` 在回执中给出资源基准，但读取权限仍由宿主 `FileState` 决定。`ratom::mcp::discover(workdir)` 按 `.agents/mcp.json` → `~/.agents/mcp.json` 读 `mcpServers`，`McpToolProvider` 供生态包产出 `ToolExecutor`；内核不启动 MCP 服务。
- **模板库**：所有工具（含 `Bash`、文件/任务/提问类及内核 `skill`）的错误统一经 `ratom::tools::error` 构造（`guide` 三段式、`missing_param`、`invalid_value`、`unknown_param`、`missing_context`、`cancelled`、`command_failed` 等）；参数名解析统一经 `ratom::tools::args` 全层级归一化，兼容六种命名法，自定义工具可直接复用。

## 十、编写建议

1. **描述与 schema 面向模型**：说明“何时使用、参数含义、返回什么、有什么限制”；参数描述写清格式与示例值，减少模型猜测。
2. **工具粒度适中**：一个工具做一件事；不要把几十种操作塞进一个 `action` 参数里，也不要拆得过碎导致模型要调用很多轮。
3. **控制输出体积**：工具结果会进入上下文并在后续每轮重新发送，长输出会显著增加 token 成本；默认截断（如 2000 字符或 256 KiB）并告知模型已截断。
4. **错误信息可行动**：所有工具（含内核 `skill`）都必须走柔性异常，用三段式说清动作、原因与下一步（`tools::error` 模板：`我…。\n原因：…。\n下一步我应该：…。`）；不要把内部堆栈或敏感信息回传给模型。
5. **校验所有输入**：路径穿越、绝对路径、超长字符串、非法枚举、负数、空值都要处理；不要 `unwrap`。
6. **幂等与副作用**：模型可能重复调用同一工具；写操作要能识别重复或通过授权请求让宿主确认。内核不会自动去重。
7. **高风险操作先问人**：删除、转账、发消息、执行不可逆命令等工具先返回 `ToolResult::needs_input(...)`，由宿主决定是否放行。
8. **异步友好**：`execute` 是 `async fn`，长耗时操作要能被取消；阻塞 IO 用 `spawn_blocking` 或异步替代。
9. **名称稳定**：工具名进入模型提示与历史，改名会让旧上下文里的调用失效；升级工具时尽量保持名称与参数兼容。
10. **容忍参数名漂移**：用 `tools::args` 解析入参，兼容大驼峰、小驼峰、下划线、连字符、全小写、全大写（顶层与嵌套对象均归一化）；未知键不要静默忽略，按 `tools::error::unknown_param` 给出最接近的合法参数名。

## 十一、测试工具

外部代码无法直接构造 `RunCx`，因此工具的离线测试推荐两种方式：

1. **把纯逻辑抽成普通函数单测**：参数校验、路径检查、格式化输出等写成不依赖 `RunCx` 的函数，直接 `#[test]`。
2. **用自定义 `Llm` 驱动完整循环**：写一个返回固定 `Chunk` 序列的脚本化模型，让 `Agent` 真正调用工具并检查 `Outcome::Stopped { request: Some(_), .. }`、`Outcome::Answer` 与 `messages`。完整可运行程序见第十三节。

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

第一轮返回若干 `Chunk::ToolCall(ToolCallDelta { index, id: Some(..), name: Some(..), arguments: Some(..) })` 与一个 `Chunk::Done`；第二轮返回 `Chunk::Content` 与 `Chunk::Done`。恢复时复用同一个 `ScriptedLlm` 克隆，轮次游标自然前进。

## 十二、常见坑

1. `Ok(ToolResult)` 即使文本表示失败，`ToolExecEnd.success` 仍为 `true`；需要失败语义请返回 `Err`。`images` 不进 `ToolExecEnd`，整轮结束后追加为 user 图片消息。
2. `request: Some(_)` 不会发送 `ToolExecEnd`，同轮剩余工具也不会执行；提前退出前内核会先把已暂存的图片追加进上下文。
3. 补答复重起后内核不会重跑工具，宿主必须自己执行动作并写入 `tool` 消息（或依赖工具的重入式授权）。
4. 非法 JSON 参数不会进入 `execute`，工具看不到这次调用；不要依赖工具内部再解析原始字符串。
5. `args` 可能是任意 JSON 类型，先 `args.get(...)` 再取类型，不要直接 `args["x"].as_str().unwrap()`。
6. `.executor(...)` 与 `.tool(...)` 混用会丢弃 `.tool()` 注册的工具；自定义执行器的 `tools(lang)` 默认返回空。
7. 工具输出会进入上下文并在每轮重复发送，长输出既慢又贵。
8. 工具 future 在取消时会被丢弃，异步清理（关闭连接、回滚临时状态）不能依赖 `Drop` 中的异步操作，应在取消分支里显式处理。
9. `Bash` 不做命令白名单校验；需要授权时用自定义工具包一层授权请求。
10. WASM 目标没有 `Bash` 与文件类工具，自定义工具也要避免依赖本地文件系统与进程 API。
11. 内核用 `catch_unwind` 兜底工具 panic，但 panic 后该 future 被丢弃、无法保证副作用状态；不要把兜底当许可，工具内仍禁止 `unwrap()` 与越界索引。

## 十三、完整可运行程序（停 → 补答复 → 重起）

下面的程序不需要任何模型端点：脚本化模型第一轮调用 `delete_file`，工具返回授权请求，运行停在 `NeedsInput`；宿主补一条 `tool` 消息后 `resume` 续跑，第二轮模型给出最终答案。

```rust
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::stream;
use ratom::{
    Agent, BoxError, ChatRequest, Chunk, ExternalInputRequest, Lang, Llm, LlmError, LlmStream,
    Message, Outcome, RunCx, Tool, ToolCallDelta, ToolResult,
};
use serde_json::{Value, json};

struct DeleteFile;

#[async_trait]
impl Tool for DeleteFile {
    fn name(&self) -> &str {
        "delete_file"
    }

    fn description(&self, _lang: Lang) -> &str {
        "删除指定文件（高风险操作，需要用户授权）"
    }

    fn parameters(&self, _lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "要删除的文件路径"}
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        Ok(ToolResult::needs_input(ExternalInputRequest::new(
            "delete_file",
            args,
            json!({"reason": "删除文件不可恢复，需要用户确认", "recoverable": true}),
        )))
    }
}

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

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let llm = ScriptedLlm {
        rounds: Arc::new(Mutex::new(VecDeque::from([
            vec![
                Chunk::ToolCall(ToolCallDelta {
                    index: 0,
                    id: Some("call-1".into()),
                    name: Some("delete_file".into()),
                    arguments: Some(r#"{"path":"/tmp/demo.txt"}"#.into()),
                }),
                Chunk::Done {
                    finish_reason: "tool_calls".into(),
                    usage: None,
                },
            ],
            vec![
                Chunk::Content("已删除 /tmp/demo.txt".into()),
                Chunk::Done {
                    finish_reason: "stop".into(),
                    usage: None,
                },
            ],
        ]))),
    };

    // 第一轮：工具返回授权请求，运行停在 NeedsInput。
    let out = Agent::ask("删除 /tmp/demo.txt")
        .tool(DeleteFile)
        .llm(llm.clone())
        .run()
        .await?;
    let Outcome::Stopped {
        request: Some(req),
        messages,
        ..
    } = out
    else {
        return Err("预期停在授权请求".into());
    };
    println!("需要授权: 工具={} 参数={}", req.tool_name, req.arguments);

    // 宿主执行动作后补一条 tool 消息，再 resume 重起。
    let mut history = messages.to_vec();
    history.push(Message::tool(
        &req.tool_call_id,
        "已授权：删除操作已模拟完成",
    ));
    let done = Agent::resume(history)
        .tool(DeleteFile)
        .llm(llm)
        .run()
        .await?;
    println!("回答: {:?}", done.answer());
    Ok(())
}
```

要点：`Outcome::Stopped { request: Some(req), messages, .. }` 里的 `messages` 是停下来的完整上下文；补答复必须带上 `req.tool_call_id`；重起用 `Agent::resume(history)`，内核不会重跑工具，动作由宿主自己执行。
