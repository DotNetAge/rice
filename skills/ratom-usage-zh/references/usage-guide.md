---
updated: 2026-12-26
---
## 目录

- 一、引入与 Feature 开关 [L38-L58]
- 二、入口 [L59-L69]
- 三、Builder 方法 [L70-L89]
- 四、Outcome 两态 [L90-L110]
- 五、失败与错误 [L111-L133]
- 六、消息与上下文构造 [L134-L149]
- 七、模型配置 [L150-L248]
  - 采样与生成参数（`ModelParams`） [L168-L248]
    - 端点专有键透传（`extra`） [L203-L248]
- 八、工具接入 [L249-L291]
- 九、事件 [L292-L322]
- 十、会话 [L323-L342]
- 十一、停下来问人 [L343-L365]
- 十二、取消 [L366-L381]
- 十三、控制平面 Registry [L382-L400]
- 十四、技能与 MCP 清单 [L401-L454]
  - 默认发现（native） [L403-L417]
  - 自定义来源 [L418-L450]
  - MCP 清单 [L451-L454]
- 十五、常见坑 [L455-L465]
- 十六、WASM [L466-L473]
- 十七、范围边界 [L474-L480]
- 十八、模型面文案 [L481-L495]
- 十九、完整可运行示例 [L496-L703]
  - 19.1 最小主程序：系统提示、历史、工具、事件、控制平面与终局 [L498-L578]
  - 19.2 文件会话持久化：`FileSession` 完整实现 [L579-L703]
# Ratom 使用指南

面向库使用者的完整说明：如何引入、配置、发起运行、读事件、处理终局、问人、取消、登记运行实例；第十九节给出两个完整可运行程序。

相关文档（均在 ratom 仓库内）：项目总览见 `README.md`，命令行见 `CLI.md`，工具开发见 `docs/TOOL_GUIDE.md`，钩子见 `docs/HOOK_GUIDE.md`，设计取舍见 `docs/DESIGN.md`，宿主侧文件会话实现参考见 `docs/DESIGN-SESSION.md`。

## 一、引入与 Feature 开关

```toml
[dependencies]
ratom = "0.2.1"   # 本地开发可改用 path
tokio = { version = "1", features = ["macros", "rt-multi-thread"] } # 宿主自己的异步入口
serde_json = "1"     # 自定义工具时解析参数
```

| feature | 默认 | 作用 |
|---|---|---|
| `openai` | 开 | 内置 HTTP 客户端（含 wasm 绑定）；关闭后必须自己实现 `Llm` |
| `control` | 开 | `Registry` / `RunHandle` / `Status` 控制平面与 `Agent::registry()` |
| `tools` | 关 | 参考工具集：`tools::file` 六个文件工具、`tools::task`（`task_write`/`task_list`）、`tools::ask_user`、`Toolkit` 与 `Preset`、`tools::limits`/`memory`；native 侧启用 `regex`/`globset`/`image` 可选依赖。`tools::error`/`hash`/`state`/`path` 始终编译 |

只要纯循环内核：

```toml
ratom = { version = "0.2.1", default-features = false }
```

## 二、入口

| 方法 | 语义 |
|---|---|
| `Agent::ask(text)` | 新对话，以一条 user 消息开始 |
| `Agent::resume(messages)` | 接续既有消息序列（换进程、补答复、续跑都走它） |
| `run()` | 等价于 `run_with(&mut MemorySession::default())`：这次对话不存 |
| `run_with(&mut session)` | 用给定 `Session` 承载；内核只在「这一轮确定成功」之后 `append` |

两者都返回 `Result<Outcome, Failure>`。

## 三、Builder 方法

| 方法 | 作用 |
|---|---|
| `.system(text)` | 追加一条 system 消息（多轮续聊时上一次已含 system，不要重复加） |
| `.history(messages)` | 追加起始历史 |
| `.image(path)` | 本轮附一张图（读失败在运行前报 `Error::Config`） |
| `.tool(impl Tool)` | 注册工具 |
| `.executor(impl ToolExecutor)` | 整体替换工具执行器（此时 `.tool(...)` 不再生效） |
| `.hook(impl LoopHook)` | 注册循环钩子，可多个，按优先级执行 |
| `.on_event(fn(Event))` | 订阅事件；重复调用只保留最后一个闭包 |
| `.value(T)` | 注入任意 `Send + Sync` 值，以类型为键，工具/钩子内 `cx.get::<T>()` 取 |
| `.model/.base_url/.api_key/.temperature/.timeout/.max_iterations/.thinking/.echo_reasoning` | 模型与循环参数 |
| `.params(ModelParams)` | 聚合设置采样/生成参数：`max_tokens` / `top_p` / `top_k` / `seed` / `stop` / `presence_penalty` / `frequency_penalty`，以及端点专有顶层键透传 `extra`；整体替换，缺省字段在线格式中省略，见[第七节](#七模型配置) |
| `.llm(impl Llm)` | 自定义模型客户端 |
| `.registry(Registry)` | 注入控制平面（`control`），运行即登记 |
| `.run_id(id)` | 指定本次运行 ID，默认自动生成 `rt-<16 hex>` |
| `.cancel(Cancel)` | 外部取消令牌 |
| `.use_zh()` | 模型面文案改用中文（不调用即英文，见[模型面文案](#十八模型面文案)） |

## 四、Outcome 两态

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

判断方法：`Stopped` 且 `request().is_some()` 是「等你回答」；`detail().is_some()` 是「有原因的中止（钩子/错误）」；都不是就是自然停下。

## 五、失败与错误

`run()` 的 Err 是 `Failure`，错误与失败那一刻的完整上下文绑在一起：

| 方法 | 返回 |
|---|---|
| `error()` | `&Error` |
| `messages()` | 失败时已累积的全部消息（含 system、历史、已完成的往返） |
| `into_parts()` | `(Error, Arc<[Message]>)` |

只想把错误往上抛时 `?` 会经 `From<Failure> for Error` 丢掉上下文；要留历史就别用 `?`，改用 `into_parts()`。

| `Error` 变体 | 何时 |
|---|---|
| `MaxIterations` | 达到 `.max_iterations(...)` 仍无最终答案 |
| `Cancelled` | 运行被取消 |
| `HookFailed(String)` | 钩子返回 `HookResult::Fail` |
| `Llm(LlmError)` | 模型调用失败；`LlmError` 四态：`Http{status, body}` / `Transport` / `Protocol` / `Timeout` |
| `Config(String)` | 配置或输入错误（如读图失败） |
| `State(String)` | 控制平面状态错误（ID 冲突、终态复用等） |

`Error` 是 `#[non_exhaustive]`：下游匹配必须带 `_` 兜底。

## 六、消息与上下文构造

```rust
use ratom::Message;

Message::system("你是...");
Message::user("问题");
Message::assistant("回答");
Message::tool("call_id", "工具结果");     // 必须与对应 tool_call.id 配对
Message::images(vec![/* Part::Image */]); // 图片通道：本轮工具产出的图片作为一条 user 消息
```

- `messages()` 返回 `Arc<[Message]>`，内核与事件共享同一份载荷，克隆不复制消息体。
- 每次请求前内核会对**副本**做 tool 配对规范化：assistant 后必须紧跟同 id 的 tool 结果，缺结果补 `工具调用未执行: 会话在结果返回前中断`，无出处的 tool 消息丢弃。内核自己的 `messages` 与事件流不被改写。
- 图片通道上限：单图 10 MiB、长边压到 512，超出压成 JPEG；`read` 读图需 `.with_image_reading(true)`（`Toolkit`）。

## 七、模型配置

优先级：builder 方法 > 环境变量 > 默认值。环境变量为空串视为未设置，在 `run()` 时读取。

| 项 | 默认 | 覆盖方式 |
|---|---|---|
| 端点 | `http://localhost:11434/v1`（本机 Ollama） | `.base_url(...)` 或 `RATOM_BASE_URL` |
| 模型 | `minicpm-v4.6:latest` | `.model(...)` 或 `RATOM_MODEL` |
| 密钥 | `ollama` | `.api_key(...)` 或 `RATOM_API_KEY` |
| 温度 | `0.7` | `.temperature(...)` |
| 单次请求超时 | `600s` | `.timeout(...)` |
| 最大思考轮数 | `30` | `.max_iterations(...)` |
| 思考模式 | 开启 | `.thinking(...)` |
| 回传推理内容 | 开启 | `.echo_reasoning(...)` |
| 生成上限 / 采样 / 停止序列 / 端点专有键 | 全部不发送（`ModelParams::default()`，`extra` 为空 map） | `.params(...)`，见下 |

`timeout` 是单次模型请求的上限，不是整次运行的墙钟上限；工具超时由工具自己管（`Bash` 默认 120s）。严格端点（DeepSeek 一类）用 `.echo_reasoning(false)` 关闭推理内容回传。

### 采样与生成参数（`ModelParams`）

七个采样参数类型化聚合在 `ChatRequest.params`，只有一个 builder 入口 `.params(ModelParams)`；不提供七个散方法。`None`（`stop` 为空向量）表示不设置，线格式里对应键整个省略，因此默认参数下请求体与旧版逐键等价，严格 OpenAI 端点不会收到未知字段：

```rust
use std::collections::BTreeMap;
use ratom::{Agent, ModelParams};
use serde_json::json;

let params = ModelParams {
    max_tokens: Some(32),          // 生成 token 上限；None 不发 max_tokens
    top_p: Some(0.9),              // nucleus sampling
    top_k: Some(20),               // 厂商扩展（Ollama/vLLM）；官方 OpenAI 协议无此字段
    seed: Some(42),                // 有符号整数种子
    stop: vec!["\n".to_string()],   // 停止序列；空 Vec 不发 stop（线格式为数组）
    presence_penalty: Some(0.0),
    frequency_penalty: Some(0.0),
    // 端点专有/未类型化顶层键透传；默认空 map，不发任何额外键。
    // 下例是 Ollama 0.40.25 的 /v1/chat/completions 实测有效的关思考键；
    // 原生 /api/chat 用的是 think:false，二者不要混用到同一通道。
    extra: BTreeMap::from([
        ("reasoning_effort".to_string(), json!("none")),
    ]),
};

let out = Agent::ask("用一句话介绍 Rust")
    .params(params)
    .run()
    .await?;
```

- 参数随每个 `ChatRequest` 发给内置 `OpenAi`；注入自定义 `Llm` 时也能从 `req.params` 读到（含 `extra`）。
- `top_k` 不是 OpenAI 官方 `/chat/completions` 字段，严格官方端点可能以未知字段返回 400；默认 `None` 不发送，只有目标端点确认支持时再设置。
- `top_p` / 惩罚项的取值范围以目标端点校验为准；内核只在发送前拒绝无法编码为 JSON 数字的非有限浮点（`NaN` / 无穷大）。

#### 端点专有键透传（`extra`）

`extra: BTreeMap<String, serde_json::Value>` 是「不用 `serde_json::Value` 当万能载荷」红线的唯一窄口径例外，只用于**端点专有或尚未类型化的请求体顶层键**（如 Ollama `/v1` 的 `reasoning_effort`，原生 `/api/chat` 的 `think`、`keep_alive`、`options`）：

- 键会**平铺**到请求体顶层，与 `model` / `temperature` 等同级，不会嵌套成 `"extra": {...}`；`BTreeMap` 保证键序确定。
- 默认空 map 不产生任何键，请求体与旧版逐键等价（不会多发 `"extra":{}`）。
- 14 个保留键（`model` / `messages` / `tools` / `temperature` / `stream` / `stream_options` / `enable_thinking` / `max_tokens` / `top_p` / `top_k` / `seed` / `stop` / `presence_penalty` / `frequency_penalty`）和空字符串键禁止放进 `extra`；冲突在发请求前本地返回 `LlmError::Protocol`，不会覆盖或重复发送。
- 端点是否识别这些键由宿主按目标端点负责；不识别时是忽略还是 400 取决于端点。

> 思考开关随端点/通道而不同：`.thinking(false)` 只是**省略** `enable_thinking` 键，不会自动写入任何厂商键。本机 Ollama `0.40.25` 上：`/v1/chat/completions` 上 `think:false`（原生 `/api/chat` 的键）与 `enable_thinking:false` 都没能清空 reasoning；该端点的有效开关是 `reasoning_effort:"none"`，可经 `extra` 透传。端点差异见 `CLI.md`「端点专有键与思考开关」。

- 库本身不读取 `RATOM_THINKING` / `RATOM_MAX_TOKENS` / `RATOM_EXTRA_JSON` 环境变量；这三个变量是自带 CLI 的进程级开关（`RATOM_EXTRA_JSON` 解析为 `ModelParams.extra`），见 `CLI.md`。

内置 OpenAI 兼容客户端：

```rust
use std::time::Duration;
use ratom::{Agent, OpenAi};

let llm = OpenAi::new("qwen3.5:2b")
    .base_url("http://localhost:11434/v1")
    .api_key("ollama")
    .timeout(Duration::from_secs(120))
    .thinking(false);

let out = Agent::ask("你好").llm(llm).run().await?;
```

`OpenAi::from_env()` 从三个 `RATOM_*` 环境变量取默认值；服务端未返回 `usage` 时事件里的 `usage` 为 `None`。

接非 OpenAI 兼容端点时实现 `Llm`，该 trait 只有一个方法：

```rust
use ratom::{ChatRequest, Llm, LlmError, LlmStream};

struct MyLlm;

#[async_trait::async_trait]
impl Llm for MyLlm {
    async fn stream(&self, req: ChatRequest) -> Result<LlmStream, LlmError> {
        // 返回 Chunk 的增量流：思考增量 / 文本增量 / 工具调用增量 / 结束
        todo!()
    }
}
```

## 八、工具接入

```rust
use ratom::{BoxError, Lang, RunCx, Tool, ToolResult};

struct Weather;

#[async_trait::async_trait]
impl Tool for Weather {
    fn name(&self) -> &str { "weather" }
    fn description(&self, _lang: Lang) -> &str { "查询指定城市天气" }
    fn parameters(&self, _lang: Lang) -> serde_json::Value {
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
- 参考工具集一套装配：

```rust
use ratom::tools::{Preset, Toolkit};

let agent = Toolkit::new(".")
    .preset(Preset::Standard)      // bash + 六个文件工具
    .install(Agent::ask("找出所有 TODO 并汇总"));
```

`Preset::Full` 再加 `task_write` / `task_list` / `ask_user` 与 `skill`（11 个）；native 下未注入 `skills(registry)` 时自动按社区约定发现技能，宿主注入即覆盖，wasm 下未注入则跳过。写自己的工具见 `docs/TOOL_GUIDE.md`。

## 九、事件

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

事件顺序基线：

| 路径 | 顺序 |
|---|---|
| 正常轮 | `ThinkingDelta*` → `ThinkingDone` → `ContentDelta*` → `TokenUsage` → `LoopEnd` →（有工具时）`ToolExecStart` / `ToolExecEnd` → 下一轮 |
| 最终轮 | … → `FinalAnswer` → `Stop(Finished)` → `Complete` |
| 问人 | … → `NeedsInput` → `Stop(NeedsInput)` → `Complete`（无 `ToolExecEnd`） |
| 错误 / 中止 | … → `Stop(Error \| HookAbort \| MaxIterations)` → `Complete` |

`MessageAppended` 是通知，不是提交：**不要在 `on_event` 里持久化**，逐条落盘等于逐条提交，失败轮会留下脏数据。要存，用 `Session`。

## 十、会话

```rust
use ratom::{Agent, Identity, MemorySession};

let mut session =
    MemorySession::new(Identity::Human("ray".into()), Identity::Agent("ratom".into()))?
        .with_workdir(".");

let out = Agent::ask("先看看 Cargo.toml")
    .run_with(&mut session)
    .await?;
```

`Session` trait 六个成员：`id()` / `workdir()` / `sponsor()` / `responder()` / `append(&Message)` / `get() -> Vec<Message>`。协议上不做批量追加、按区间读取、回滚——那会逼出部分提交，而事务语义正是要避免它。

- `MemorySession`：进程内，跑完即弃；`run()` 的默认载体。
- 内核不内置 `FileSession`：`docs/DESIGN-SESSION.md` 给出宿主侧参考规范（`.agents/sessions/` 下每会话一个 JSONL、崩溃残行处理、按 id 反向读恢复），第十九节给出完整可运行的 JSONL `FileSession` 实现。
- 宿主也可自己实现 `Session`（远程、加密、共享存储），内核不知道差别。

## 十一、停下来问人

工具需要人给一个输入（授权、选择）时返回 `ToolResult::needs_input(request)`，内核把这次运行正常收尾：

```rust
use ratom::{Agent, ExternalReply, Message, Outcome};

if let Outcome::Stopped { request: Some(req), messages, .. } = out {
    // req.details 自带 UI 需要的全部信息（问题列表、授权范围…）
    let reply = ExternalReply::approve();           // 或 ::answer("…") / ::deny("理由") / ::cancel()
    let mut history: Vec<Message> = messages.to_vec();
    history.push(Message::tool(&req.tool_call_id, reply.as_tool_text()));
    let out = Agent::resume(history).run().await?;
}
```

要点：

- 没有暂停/恢复机制：这次 run 已经结束，宿主补一条 tool 消息再起一次。不存在跨进程等待，也没有挂起状态要存。
- `ExternalReply` 只有两个字段：`approved` 与 `answer`。取消不是暂停，取消就是一次回答（`approved = false`），模型据此决定下一步。
- `as_tool_text()` 把回答转成回灌给模型的那条 tool 文本（`用户已授权` / `用户未授权：理由` 等）。
- `ask_user` 工具是这套协议的一个实现，`details` 的形态是 `{"questions":[{"id","header","question","options":[{"label","description"}]}]}`，每题 2–3 个互斥选项，界面自动附「其他」自由输入。

## 十二、取消

```rust
use ratom::{Agent, Cancel};

let cancel = Cancel::new();
let c2 = cancel.clone();
tokio::spawn(async move { c2.cancel() });

let out = Agent::ask("...").cancel(cancel).run().await;
```

- 取消是协作式的：模型请求、工具执行、钩子都在检查点看 `cx.is_cancelled()` / `cx.cancelled().await`。
- 工具间取消立即生效：正在跑的工具不会被强杀，但下一次检查点返回 `Error::Cancelled`，`Failure` 带上下文。
- 控制平面的 `RunHandle::cancel()` 与 `.cancel(Cancel)` 是同一条路径。

## 十三、控制平面 Registry

```rust
use ratom::{Agent, Registry};

let reg = Registry::new();
let run = Agent::ask("...").registry(reg.clone()).run_id("rt-0001").run();

if let Some(h) = reg.get("rt-0001") {
    h.cancel();
    h.done().await;
}

let out = run.await?;
reg.unregister("rt-0001");   // 摘除由宿主做
```

状态机：`Pending` → `Running` → `Completed` / `Failed` / `Cancelled`。内核在 `run()` 开始时预登记并进入 `Running`，收尾按「取消优先 → 错误 → 完成」结算；终态条目保留、ID 不可复用。`RunHandle` 提供 `id()` / `status()` / `started_at()` / `ended_at()` / `done()` / `reason()` / `result()` / `cancel()`。不注入 `registry` 也能运行，只是不登记。

## 十四、技能与 MCP 清单

### 默认发现（native）

`Preset::Full` 与 `FsSkillRegistry::new(workdir)` 按社区约定扫描 `.agents/skills` → `~/.agents/skills` 下的 `SKILL.md`（兼容 `skill.md`），同名项目覆盖用户，运行期间新增或删除即时生效。只解析 `name` / `description` / `allowed-tools` 等简单 frontmatter 字段，不引入 YAML 依赖。宿主追加其它目录时用 `FsSkillRegistry::with_roots([...])`。

```rust
use std::sync::Arc;
use ratom::tools::{Preset, Toolkit};

// 显式指定默认发现器；Preset::Full 在 native 下未注入时会自动使用它
let agent = Toolkit::new(".")
    .skills(Arc::new(ratom::FsSkillRegistry::new(".")))
    .preset(Preset::Full)
    .install(Agent::ask("按技能给出的步骤做事"));
```

### 自定义来源

宿主注入自己的 `SkillRegistry` 即覆盖默认发现；`catalog()` 可用来拼 system prompt 目录：

```rust
use std::sync::Arc;
use ratom::{BoxError, SkillDoc, SkillRegistry, SkillSummary, SkillTool};

struct MySkills;

impl SkillRegistry for MySkills {
    fn get(&self, name: &str) -> Result<Option<SkillDoc>, BoxError> {
        Ok(Some(SkillDoc {
            name: name.to_string(),
            instructions: "# 步骤\n1. ...".to_string(),
            resources: vec!["references/api.md".to_string()],
            allowed_tools: vec!["read".to_string()],
            location: Some("/path/to/skill".to_string()),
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
- 回执末尾附 `[可用资源：…]`、`[资源基准：…]` 与 `[可用工具：…]`。资源相对 `location` 解析，但内核不放宽 `read` 的路径策略——需要模型读技能资源时，宿主自行把技能目录加入 `FileState` 允许范围。
- 找不到技能或参数非法时按柔性异常返回错误事实、原因与「下一步我应该」（`tools::error` 模板）。

### MCP 清单

`ratom::mcp::discover(workdir)` 按 `.agents/mcp.json` → `~/.agents/mcp.json` 读取 `mcpServers`（项目覆盖用户），只返回清单，不启动子进程、不发起网络请求。生态包实现 `McpToolProvider::build(&config)` 产出 `ToolExecutor`，经 `Agent::executor(...)` 注入即可把远端工具接入内核；只应接入 `enabled_servers()`。

## 十五、常见坑

1. 重复 `.on_event` 只生效最后一个，多路消费在单个闭包内分发。
2. `MessageAppended` 不能当提交用，持久化只走 `Session`。
3. 多轮续聊时上一轮 `messages` 已含 system，不要再 `.system()`。
4. 工具输出会进入上下文并在每轮重发，工具自己截断；内核再按 25000 字符兜底。
5. 问人之后不要重发原问题：补 `Message::tool(&req.tool_call_id, …)` 再 `Agent::resume(…)`。
6. 严格端点（DeepSeek 一类）对 tool 配对敏感，别绕过内核自己拼请求。
7. `.registry(...)` 注入后要自己 `unregister`，否则条目会一直留在表里。
8. `RATOM_THINKING=0` / `.thinking(false)` 只是**省略** `enable_thinking`，不等于所有端点都停止思考。本机 Ollama `0.40.25` 上：`/v1/chat/completions` 上 `enable_thinking:false` 与顶层 `think:false`（后者是原生 `/api/chat` 的键）都未清空 reasoning；该 `/v1` 端点的有效开关是 `reasoning_effort:"none"`，经 `ModelParams.extra`（CLI：`RATOM_EXTRA_JSON='{"reasoning_effort":"none"}'`）发送后 reasoning 归零。不要把「没发 `enable_thinking`」当成「模型没思考」，以 `reasoning_content` 实际为空为准；端点/版本/模型差异见 `CLI.md`。

## 十六、WASM

- `cargo check --target wasm32-unknown-unknown --lib` 可编译；传输层在 wasm 下用浏览器 `fetch` + `ReadableStream`，`AbortController` 处理超时与取消。
- `Bash` 在 wasm 目标下不存在（浏览器无 shell），`file` / `ask_user` / `toolkit`、`skill::fs` 与 `mcp` 文件发现同样仅 native；内核、SSE 传输层与跨平台工具组件（`tools::error` / `hash` / `state` / `path`，`tools` feature 下还有 `task`，以及 `skill` 协议与 `mcp` 配置解析）可编译到 `wasm32`。
- `getrandom` 的 wasm 后端需要 `--cfg getrandom_backend="wasm_js"`；仓库 `.cargo/config.toml` 已配置，宿主自行引入时也要配置。
- 浏览器直连模型端点需端点允许跨域（Ollama：`OLLAMA_ORIGINS='*'`），或宿主经同源代理。
- wasm 下事件流与传输层可直接驱动 DOM：流式追加、连接失败/HTTP 错误/SSE error 帧/流中 abort 都能正常收尾。

## 十七、范围边界

以下能力明确不在 ratom 内：

- 上下文压缩：会话历史只追加，不截断、不淘汰、不改写。供应商 KV/前缀缓存以历史不可变为前提；token 控制只发生在进历史之前（预算、上限、重复调用闸门）
- 多供应商 SDK：内置一种协议（OpenAI 兼容 SSE），其余后端实现 `Llm` trait

## 十八、模型面文案

发给模型的文本有英文（`Lang::En`）与中文（`Lang::Zh`）两套：工具描述、参数 schema 的 `description`、错误回执、结果标记（`[共 N 项]`、`[已截断 …]` 一类）。默认英文，一次链式调用切中文：

```rust
let out = Agent::ask("…").tool(Bash::new()).use_zh().run().await?;
```

- 语言在构造期决定，之后的每次 `run()` 都用它；不做运行期热切换。
- 库不推断「哪种模型配哪种语言」：模型命名、网关改写、新模型出现都是应用端知识，库只提供两套文字和一个开关。中文模型调 `use_zh()`，英文模型不调。
- 自定义 `Tool` 的 `description(&self, lang)` / `parameters(&self, lang)` 收 `Lang`，由实现自己决定是否两套。
- CLI 输出、`Error` 的 `Display`、日志属宿主可见面，不进模型上下文，不做双语。

设计口径见 `docs/DESIGN-LANG.md`。

## 十九、完整可运行示例

### 19.1 最小主程序：系统提示、历史、工具、事件、控制平面与终局

```rust
use ratom::{Agent, Bash, Event, Message, Outcome, Registry};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let registry = Registry::new();
    let run_id = "usage-demo-1";

    // 预登记为 Pending；运行时内核接管为 Running，结束时结算为终态。
    let handle = registry.register(run_id)?;

    let out = Agent::ask("请用 bash 查看当前目录下有哪些文件，然后简要总结")
        .system("你是简洁的助手；需要查看文件或执行命令时使用 bash 工具。")
        .history([Message::user(
            "上一轮对话：我们正在了解这个项目的目录结构。",
        )])
        .tool(Bash::new())
        .registry(registry.clone())
        .run_id(run_id)
        .on_event(|event| match event {
            Event::ToolExecStart { name, args, .. } => {
                println!("[事件] 开始执行工具 {name}: {args}");
            }
            Event::ToolExecEnd {
                name,
                success,
                result,
                error,
                ..
            } => {
                let status = if success {
                    "成功".to_string()
                } else {
                    format!("失败: {}", error.unwrap_or_default())
                };
                println!(
                    "[事件] 工具 {name} 结束（{status}），结果 {} 字符",
                    result.len()
                );
            }
            Event::TokenUsage {
                iteration,
                usage,
                duration,
            } => {
                println!("[事件] 第 {iteration} 轮用量: {usage:?}，耗时 {duration:?}");
            }
            Event::LoopEnd { iteration } => println!("[事件] 第 {iteration} 轮循环结束"),
            _ => {}
        })
        .run()
        .await?;

    match &out {
        Outcome::Answer { text, .. } => println!("\n回答: {text}"),
        Outcome::Stopped {
            request, detail, ..
        } => match (request, detail) {
            (Some(req), _) => println!("\n需要回答: {req:?}"),
            (None, Some(reason)) => println!("\n中止: {reason}"),
            (None, None) => println!("\n已停止"),
        },
    }

    // 三种终局都携带完整上下文、用量与运行 ID。
    println!("停止原因: {:?}", out.stop());
    println!("运行 ID: {}", out.run_id());
    println!("累计用量: {:?}", out.usage());
    println!("消息条数: {}", out.messages().len());

    // 内核不会自动移除终态条目；宿主按需读取后清理。
    handle.done().await;
    println!("登记表状态: {:?}", handle.status());
    registry.unregister(run_id);

    Ok(())
}
```

### 19.2 文件会话持久化：`FileSession` 完整实现

```rust
use std::error::Error;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use ratom::{Agent, Bash, Error as RatomError, Identity, Message, Outcome, Session, SessionId};

/// 一个文件会话：`get` 读全量、`append` 追一行。
struct FileSession {
    id: SessionId,
    workdir: PathBuf,
    sponsor: Identity,
    responder: Identity,
    messages: Vec<Message>,
    path: PathBuf,
}

impl FileSession {
    fn open(path: impl Into<PathBuf>) -> Result<Self, Box<dyn Error>> {
        let path = path.into();
        let workdir = std::env::current_dir()?;
        Ok(Self {
            id: SessionId::from_string("file-session"),
            workdir,
            sponsor: Identity::Human("user".into()),
            responder: Identity::Agent("ratom".into()),
            messages: load(&path)?,
            path,
        })
    }
}

impl Session for FileSession {
    fn id(&self) -> &SessionId {
        &self.id
    }

    fn workdir(&self) -> &Path {
        &self.workdir
    }

    fn sponsor(&self) -> &Identity {
        &self.sponsor
    }

    fn responder(&self) -> &Identity {
        &self.responder
    }

    fn append(&mut self, msg: &Message) -> Result<(), RatomError> {
        // 思考内容不回传：落盘前剥离（在克隆上改，不动内核手里那条）。
        let mut stored = msg.clone();
        stored.reasoning = None;
        let line = serde_json::to_string(&stored)
            .map_err(|e| RatomError::State(format!("序列化消息失败: {e}")))?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| RatomError::State(format!("打开会话文件失败: {e}")))?;
        writeln!(file, "{line}").map_err(|e| RatomError::State(format!("写入会话失败: {e}")))?;
        file.flush()
            .map_err(|e| RatomError::State(format!("刷新会话失败: {e}")))?;
        self.messages.push(stored);
        Ok(())
    }

    fn get(&mut self) -> Result<Vec<Message>, RatomError> {
        Ok(self.messages.clone())
    }
}

/// 逐行读取会话文件；文件不存在视为空会话。
fn load(path: &Path) -> Result<Vec<Message>, Box<dyn Error>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut messages = Vec::new();
    for line in BufReader::new(std::fs::File::open(path)?).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        messages.push(serde_json::from_str(&line)?);
    }
    Ok(messages)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut session = FileSession::open("/tmp/chat.jsonl")?;
    let has_system = session
        .get()?
        .first()
        .is_some_and(|m| matches!(m.role, ratom::Role::System));

    let mut agent = Agent::ask("你好，请用一句话介绍你自己").tool(Bash::new());
    // 历史里已有 system 就不再设，避免重复。
    if !has_system {
        agent = agent.system("你是一个简洁的助手。");
    }

    let out = agent.run_with(&mut session).await?;

    match out {
        Outcome::Answer { text, usage, .. } => {
            println!("{text}\n\n[用量] {usage:?}");
        }
        Outcome::Stopped {
            request, detail, ..
        } => match (request, detail) {
            (Some(req), _) => println!("需要回答: {req:?}"),
            (None, Some(reason)) => println!("中止: {reason}"),
            (None, None) => println!("已停止"),
        },
    }
    Ok(())
}
```

两条规则：落盘是 `Session::append` 的职责，不要用 `on_event` 持久化（逐条落盘等于逐条提交，失败轮会留下脏数据）；历史里已有 `system` 时不要再 `.system(...)`。
