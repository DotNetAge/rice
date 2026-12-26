# ratom 设计文档

ratom 是一个最小化、可嵌入的 Agent Harness 库：给它一个模型和一个工具，它把「思考 → 动手 → 再思考」这个循环跑完，把过程以事件流吐出来，把结果以一次性的终局对象交回去。它不做别的。

本文只讲 ratom 自己的设计。全文按「总 → 分 → 总」组织：第一章是总图与一次运行的全景，第二到九章按调用链一层一层拆开，每层回答三个问题——**这层负责什么、对外接口是什么、怎么扩展**；第十章回到总体，给类型索引、模块结构与扩展点总表；最后是取舍、边界与验证方式。

三句话总纲：

1. **一次 `run` 是一次事务**，要么整轮提交、要么整轮不提交。
2. **core 里只有协议，没有实现**：六个接口由宿主注入，实现随时可换。
3. **「问人」不是一个状态**，它是运行结束的一个原因，不需要内核持有任何挂起态。

**事实来源：`src/` 是已落地现状的权威，本文是架构权威。** 实现与本文的差距记在 `TODO.md`，正文不标注进度。文档分三层：本文是 core 总图，`DESIGN-TOOLS.md`（参考工具集）、`DESIGN-SESSION.md`（宿主侧文件会话实现参考）与 `DESIGN-LANG.md`（模型面文案的语言选择）是挂在它下面的三棵子树。

## 一、总体

### 1.1 这是一个什么库

一句话：**只做 ReAct 编排的 kernel**。输入是「一句话 + 若干工具」，输出是「答案 + 完整上下文 + 一串事件」。

它做的事，只有这些：

| 能力 | 说明 |
|---|---|
| 编排循环 | 调模型 → 看有没有工具调用 → 执行 → 结果回灌 → 再调模型，直到给出答案或触到上限 |
| 流式 | 模型侧只有 SSE 一条路径，增量思考 / 增量内容 / 增量工具参数实时外抛 |
| 工具调度 | 单轮内按只读 / 写类分批次，只读并发、写类串行，结果按调用顺序回填 |
| 事务 | 一次运行是一个事务，成功才提交到会话，失败不留脏数据 |
| 瞬时故障重发 | 限流、抖动、超时、网关错误在事务内自动重发，不需要宿主介入 |
| 会话协议 | 定义 `Session` 接口并给一个内存实现；落盘实现由下游按同一接口做 |
| 技能通道 | `SkillRegistry` + `SkillTool`；native 下默认按 `.agents/skills` → `~/.agents/skills` 发现，宿主可覆盖 |
| MCP 配置清单 | `McpConfig` 解析 `.agents/mcp.json` → `~/.agents/mcp.json`，只给清单与扩展点，不启动服务 |
| 停下来问人 | 工具需要授权或选择时，把请求放进结果里，运行正常收尾，宿主补答复再起一次 |

它明确不做（宿主需要时自行实现或注入）：

- 上下文压缩 / 滑动窗口 / RAG 注入。会话只提供 append-only 落盘与恢复，不含任何裁剪策略。
- 沙箱与权限策略。内核只提供「停下来问人」的出口，判断与执行都在宿主。
- 通用并发工具调度。只读工具的批处理是唯一例外。
- Anthropic 原生协议、非 OpenAI 兼容协议。
- 多 Agent 调度策略。内核只给登记表（`Registry`：登记、查询、取消），不做派发、不做编排、也没有「子代理」概念；树状子代理与职责驱动编排都由应用层决定（§九）。
- 真正的退避等待。内核的瞬时重发是立即执行的；需要指数退避的宿主在 `Llm` 装饰器里做，那里有 tokio。

### 1.2 三条原则

按优先级排列，冲突时上位覆盖下位：

1. **简洁至上** — 调用面必须极简。常见用法三行以内；一切可选项有默认值、用消费式 builder 链式表达；不要求下游先学一套概念。
2. **单一职责** — 内核只做 ReAct 循环编排，含事务内的瞬时故障重发。其余全部留给宿主。唯一的例外是会话协议（`Session` trait + 内存实现）、技能通道（`SkillRegistry` + `SkillTool` + native 默认发现，§5.6）、单轮连续只读工具的批处理（§5.2）与 MCP 配置清单解析（`McpConfig` + `McpToolProvider`，只解析不执行），都已拍板。
3. **最少可用、最简可用、最快可用** — 不为假设的未来需求加抽象；能用标准库 + 少量小依赖解决就不引入大框架；能静态排除的错误不放进运行时。

几条不可让的约束：

- 没有全局单例、没有哨兵错误、没有 channel 生命周期管理、没有字符串槽名。
- 传输只内置一种协议：OpenAI 兼容 HTTP SSE（覆盖 Ollama `/v1`、OpenAI、DeepSeek、Qwen、vLLM、OpenRouter 等）。不拆多 Provider 框架。
- 消息只有一种标准结构 `Message`，贯穿请求、流式累积、事件流、宿主落盘、JS 边界。

### 1.3 骨架：谁是谁

先看形状，不看细节。这张图是设计，后面所有章节只是把其中某个节点放大。

```mermaid
classDiagram
    namespace ratom_core {
        class Agent {
            <<唯一具体编排器>>
            +ask(q) Agent
            +tool(Tool) Agent
            +llm(Llm) Agent
            +executor(ToolExecutor) Agent
            +hook(LoopHook) Agent
            +on_event(fn) Agent
            +run() Outcome
            +run_with(s) Outcome
        }
        class Llm {
            <<interface>>
            +stream(cx, req) LlmStream
        }
        class ToolExecutor {
            <<interface>>
            +execute(cx, name, args) ToolResult
            +tools() ToolSpec
            +supports_parallel(name) bool
        }
        class Tool {
            <<interface>>
            +name() str
            +description() str
            +parameters() Value
            +execute(cx, args) ToolResult
            +supports_parallel() bool
        }
        class LoopHook {
            <<interface>>
            +priority() i32
            +before_llm(cx, in) HookResult
            +after_llm(cx, in) HookResult
            +abort(cx, reason)
        }
        class Session {
            <<interface>>
            +id() SessionId
            +sponsor() Identity
            +responder() Identity
            +append(msg) Result
            +get() Vec~Message~
        }
    }

    namespace ratom_impl {
        class OpenAi
        class Toolbox
        class Bash
        class MemorySession
    }

    Agent o--> Llm : llm
    Agent o--> ToolExecutor : executor
    Agent o--> Tool : raw_tools
    Agent o--> LoopHook : hooks
    Agent ..> Session : 历史与提交

    OpenAi ..|> Llm
    Toolbox ..|> ToolExecutor
    Toolbox o--> Tool : 注册表
    Bash ..|> Tool
    MemorySession ..|> Session
```

**会话载体是横跨多次运行的**：`run()` 与 `run_with()` 只差一个会话实现，不差执行路径。

```mermaid
flowchart LR
    R["run()"] -->|"内置"| M["MemorySession<br/>进程内 · 跑完即弃"]
    RW["run_with(&mut s)"] -->|"借用"| F["宿主 FileSession<br/>落盘 · 可恢复续聊"]
    RW -->|"借用"| C["宿主自定义<br/>远程 / 数据库 / 加密"]
    M -. "实现" .-> S["Session"]
    F -. "实现" .-> S
    C -. "实现" .-> S
```

- `run()` 自带 `MemorySession`：语义就是"这次对话不存"。它既是默认值，也是所有测试的基线。
- `run_with(&mut s)` 换成任何实现：落盘的能跨重启恢复，远程的能跨设备续聊。
- `run()` 不是另一条执行路径，它就是 `run_with(&mut MemorySession::default())`。**两条路必须共用同一个 `exec_loop`**，否则事件序列基线会出现两份。

图里只画**接口与实现**。流经这些接口的载荷（`Message` / `ChatRequest` / `Event` / `Outcome` / `Failure` / `RunCx`）没有行为、只有字段，画进来只会把箭头搅成一团，它们统一列在 §10.1 的类型索引里。

读图三条规则：

1. 虚线箭头 = 「实现」。四个 `..|>` 与一个 `..>`（`Agent` 使用 `Session`）都跨在 `ratom_core` / `ratom_impl` 之间或指向内部接口，**没有一条从 `ratom_core` 反向指向 `ratom_impl`**——这就是内核单向依赖的全部含义。
2. 实线菱形 = 「持有」。`Agent` 持有一个 `Llm`、一个 `ToolExecutor`、若干 `Tool`、若干 `LoopHook`；`Toolbox` 持有 `Tool`；工具自己需要的外部能力（如 `SkillTool` 持有的 `SkillRegistry`）也以同样方式注入。持有关系可替换，换成什么由宿主在 builder 上决定。
3. 空心三角在左 = 「被调用者」。`Agent` 是全图唯一的具体类型，其余六个都是 trait。凡是要加能力，位置只有两个：**换一个实现**，或者**给 `Agent` 加一个注入点**。

五个接入点，各自对应后面的一章：

| 接入点 | 换成什么 | 章节 |
|---|---|---|
| `Llm` | 换模型端点、加退避装饰器 | §四 |
| `Tool` / `ToolExecutor` | 加工具、换调度策略 | §五 |
| `Session` | 换会话存储（落盘 / 远程 / 加密） | §六 |
| `LoopHook` | 在循环里插手（预算、改写、审计） | §七 |
| `Registry` / `Cancel` | 外部观察与强停 | §八 |

**接口一致性判据**：暂存与持久化的全部差异都在实现里，`Session` 的两个操作一个字都不用改。如果将来为了支持某种存储必须往接口上加方法，说明接口切错了位置。

### 1.4 一次运行的全景

宿主只说了一句 `ask`，到拿回 `Outcome` 之间发生的就是这一串。后面每一章对应其中一个参与者。

```mermaid
sequenceDiagram
    autonumber
    participant H as 宿主
    participant A as Agent（编排）
    participant S as Session
    participant L as Llm
    participant T as ToolExecutor

    H->>A: ask(q).tool(..).run()
    A->>S: get() — 已提交历史
    A->>A: 起点 = 历史 + q<br/>system 置首<br/>committed = base + len
    Note over A: 起始历史不广播事件

    loop 每轮 iteration（上限 max_iterations）
        A->>A: before_llm(hooks) — 可 Append / Abort / Fail
        A->>L: stream(ChatRequest{ messages, tools })
        L-->>A: Chunk* — 累积成一条 assistant 消息
        A-->>H: ThinkingDelta / ContentDelta / TokenUsage
        A->>A: after_llm(hooks)

        alt 没有 tool_calls
            A->>S: commit() — 追加本轮新消息
            A-->>H: FinalAnswer → Complete → Stop(Finished)
            A-->>H: Ok(Outcome::Answer)
        else 有 tool_calls
            A-->>H: Stop(ToolLoop)
            A->>T: execute(name, args)
            T-->>A: ToolResult { text, images, request }
            opt request 非空（要问人）
                A-->>H: NeedsInput → Complete → Stop(NeedsInput)
                A-->>H: Ok(Outcome::Stopped) — 不提交、不发 ToolExecEnd
            end
            A->>S: commit() — 本轮成功，推进游标
            A-->>H: LoopEnd
        end
    end

    Note over A,H: 取消 / 钩子中止 / 轮数耗尽：Complete → Abort 钩子(LIFO) → Stop(...)
```

三个观察点值得记住，它们决定了后面所有设计：

- **会话是横跨多次运行的**，事件只在一次运行内部流动。历史从 `Session` 读，增量从事件出——两条通道不重叠。
- **提交只在「这一轮确定成功」之后发生**，问人、取消、出错三条路径都不提交。
- **问人的那次运行已经结束了**，宿主拿到的是一个完整结果，不是一张空头支票。

## 二、入口层：宿主看到的东西

这一层是宿主唯一需要读的部分。它回答：怎么写最短的一行、怎么拿到答案、怎么看过程、怎么把我自己的东西塞进去。

### 2.1 最小用法

```rust
use ratom::{Agent, Bash, Outcome};

let out = Agent::ask("当前目录下有哪些文件？")
    .tool(Bash::new())
    .run()
    .await?;

match out {
    Outcome::Answer { text, .. } => println!("{text}"),
    Outcome::Stopped { request: Some(req), .. } => println!("需要人来回答: {req:?}"),
    Outcome::Stopped { reason, detail, .. } => println!("结束（{reason:?}）: {detail:?}"),
}
```

零配置可运行：未设置模型相关方法时，内置 OpenAI 兼容客户端按环境变量取默认值（本机 Ollama 的 OpenAI 兼容端点，模型 `minicpm-v4.6:latest`）。

### 2.2 结果：`Outcome` / `Error` / `Failure`

运行结束只有两种形态——**拿到答案**，或者**没拿到但停下了**：

```rust
pub enum Outcome {
    Answer {
        text: String,
        messages: Arc<[Message]>,
        usage: Usage,
        run_id: RunId,
    },
    Stopped {
        reason: StopReason,
        request: Option<ExternalInputRequest>,   // 只有 NeedsInput 时非空
        detail: Option<String>,                  // 钩子给的中止说明
        messages: Arc<[Message]>,
        usage: Usage,
        run_id: RunId,
    },
}

pub enum StopReason { Finished, ToolLoop, MaxIterations, Error, NeedsInput, HookAbort }

impl Outcome {
    pub fn answer(&self) -> Option<&str>;
    pub fn messages(&self) -> &Arc<[Message]>;
    pub fn usage(&self) -> Usage;
    pub fn run_id(&self) -> &RunId;
    pub fn stop(&self) -> StopReason;
    pub fn request(&self) -> Option<&ExternalInputRequest>;
}
```

两态而不是三态，是刻意的：只有 `Answer` 带 `text`，`Stopped` 必须说明原因，非法状态进不了类型。

失败不是 `Outcome` 的一个变体，而是 `Err(Failure)`：

```rust
#[derive(Debug)]
pub enum Error {
    MaxIterations,
    Cancelled,
    HookFailed(String),
    Llm(LlmError),
    Config(String),                 // 图片读取失败、非法配置
    State(String),                  // Registry ID 冲突 / 终态复用 / 历史与会话前缀不一致
}

pub enum LlmError {
    Http { status: u16, body: String },
    Transport(String),
    Protocol(String),               // SSE/JSON 解析失败、流内 error 帧
    Timeout,
}

/// 错误本身 + 中断那一刻的上下文快照。
pub struct Failure { error: Error, messages: Arc<[Message]> }

impl Failure {
    pub fn error(&self) -> &Error;
    pub fn messages(&self) -> &[Message];
    pub fn into_parts(self) -> (Error, Arc<[Message]>);
}
impl From<Failure> for Error;     // `?` 在 Result<_, Error> 里继续可用
```

**为什么失败要带上下文**：一次失败不该让宿主丢掉整段会话——UI 要展示半截过程，日志要能复盘。`Failure` 就是「错误 + 当时的 `Arc<[Message]>`」。注意这份快照用于展示与诊断，**不是提交**：失败轮不进会话文件（§3.3）。

### 2.3 观测：`on_event`

```rust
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

一个闭包就是全部观测手段——没有订阅者注册、没有回调对象、没有通道生命周期。需要异步消费时在闭包里投递到宿主自己的 channel：

```rust
let (tx, mut rx) = futures::channel::mpsc::unbounded();
let out = Agent::ask("...").tool(Bash::new())
    .on_event(move |ev| { let _ = tx.unbounded_send(ev); })
    .run().await?;
```

回调在循环内同步触发：闭包必须快速返回，禁止在其中阻塞等待。慢消费不反压循环——事件要么被接收方立即处理，要么由接收方自行入队。

`Event` 共 13 种，`#[serde(tag = "type", content = "data", rename_all = "snake_case")]`，`type` 字符串即变体的 snake_case 名，宿主可直接转发 JSON-RPC：

| 变体 | 载荷 | 触发时机 |
|---|---|---|
| `ThinkingDelta(String)` | 思考增量 | 流式每个思考分片 |
| `ContentDelta(String)` | 回答增量 | 流式每个内容分片 |
| `ToolUseDelta(ToolCallDelta)` | 工具参数增量 | 流式每个工具调用分片 |
| `ThinkingDone` | — | 流结束后（无论有无思考） |
| `TokenUsage { iteration, usage, duration }` | 单轮消耗 | 每轮 LLM 调用后 |
| `LoopEnd { iteration }` | — | 一轮工具全部执行完 |
| `ToolExecStart { name, call_id, args }` | `args: Value` | 每个工具执行前 |
| `ToolExecEnd { name, call_id, duration, success, result, error }` | 结果摘要 | 工具执行后（要问人时**不发**） |
| `MessageAppended(Arc<Message>)` | 单条消息 | 本次运行**新产生**的每条消息 |
| `NeedsInput(ExternalInputRequest)` | 待回答的问题 | 工具要求人回答 |
| `FinalAnswer(String)` | 最终答案 | 无工具调用的终局 |
| `Stop(StopReason)` | 停止原因 | 每轮 + 终局 |
| `Complete(Arc<[Message]>)` | 完整上下文 | 所有终止路径各一次 |

**事件只承载本次事务的动态流。** 起始历史不重播——历史由 `Session` 提供。事件是"事务进行中敲一个洞漏给界面"的通道，不是历史的第二份副本，所以也不设全量快照事件：整份上下文只在终局的 `Complete` / `Outcome::messages()` 出现一次。

### 2.4 注入：把宿主的东西塞进去

五个无状态接入点，全部走 builder：

**上下文注入（类型即键）**

```rust
Agent::ask("...")
    .value(Sandbox::new())          // 构造期注入，按类型为键；同类型后注入覆盖
    .tool(GuardedBash)
    .run().await?;

// 工具 / 钩子 / 自定义 Llm 内：
if let Some(sb) = cx.get::<Sandbox>() { /* ... */ }
```

没有"槽名"这一层概念：类型本身就是键，`TypeId` 查表，错配不可能发生。

**自定义工具**

```rust
#[async_trait]
impl Tool for Weather {
    fn name(&self) -> &str { "weather" }
    fn description(&self) -> &str { "查询指定城市天气" }
    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": { "city": { "type": "string" } }, "required": ["city"] })
    }
    async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        Ok(ToolResult::text(format!("{}：晴，22℃", args["city"].as_str().unwrap_or(""))))
    }
}
```

crate 根部重导出 `async_trait`，下游不必单独添加该依赖。

**循环钩子**

```rust
#[async_trait]
impl LoopHook for Budget {
    fn priority(&self) -> i32 { 10 }
    async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
        if input.iteration >= self.max { HookResult::Abort("预算耗尽".into()) } else { HookResult::Continue }
    }
    // after_llm / abort 有默认实现，不关心可不写
}
```

**控制平面**

```rust
let reg = Registry::new();                 // 显式持有，可跨任务共享（Clone 即共享）

let run = Agent::ask("...")
    .tool(Bash::new())
    .registry(reg.clone())                 // 注入后才登记；不注入则纯本地运行
    .run_id("rt-0001")                     // 可选，默认自动生成 rt-<16 hex>
    .run();

// 另一个任务查询 / 取消：
if let Some(h) = reg.get("rt-0001") { h.cancel(); h.done().await; }
let out = run.await?;
```

**多实例并行（宿主自己编排）**

内核没有子代理，只有登记表。要并行跑几个 Agent，就是宿主起几个 `run`、把它们登记进同一个 `Registry`，各自配自己的 `Session`：

```rust
let reg = Registry::new();
let mut tasks = Vec::new();
for (i, job) in jobs.into_iter().enumerate() {
    let id = format!("job-{i}");
    let mut session = MemorySession::new(Identity::Human("ops".into()), Identity::Agent(id.clone()))?
        .with_workdir(cwd.clone());
    reg.register(&id)?;                       // 可选：不登记也能跑，只是查不到
    let reg2 = reg.clone();
    let handle = tokio::spawn(async move {
        let out = Agent::ask(job)
            .registry(reg2.clone())           // builder 必须在 run_with 之前
            .run_id(id.clone())
            .run_with(&mut session)
            .await;
        reg2.unregister(&id);                 // 摘除是宿主的活
        (id, out)
    });
    tasks.push(handle);
}

// 任何时刻都能看现在有哪些实例、跑到哪一步：
for h in reg.list() { println!("{} {:?}", h.id(), h.status()); }
```

内核在 `run()` 开始把它置 `Running`，收尾按取消 / 错误 / 完成结算终态，**宿主不需要也不能替它结算**：`Registry::complete(id, ..)` 与 `Registry::fail(id, ..)` 只对 `Pending` 生效，用于「登记了却根本没跑」的实例。

### 2.5 起点与会话载体：两个正交维度

宿主最常混的两件事，其实是分开的：

- `history(msgs)` / `resume(msgs)` 决定**起点历史**（这次运行从哪段上下文开始）。
- `run()` / `run_with(&mut s)` 决定**会话载体**（这段上下文存不存、存到哪）。

两者合起来的唯一规则：

```text
起点 = if 传了 history { msgs } else { s.get()? + ask }
前提 = 起点以 s.get() 为前缀        // 否则 Error::State：历史与会话对不上
游标 = system 位（有则 1）+ s.get()?.len()
```

这条规则一次覆盖三种场景：

| 场景 | history | 起点 | 提交什么 |
|---|---|---|---|
| 新会话 | 无（或播种） | `s.get()` 为空 + `ask` | 全量 |
| 连续对话 | 不传 | 即 `s.get()` + `ask` | 只提交新轮 |
| 问人之后接着跑 | 传 `out.messages()` | 天然以 `s` 为前缀 | 只补未提交的那一轮 |

**问人那次内核不提交，所以宿主手里那份 `out.messages()` 就是"未提交部分"的唯一副本——这正是要把 `history` 传回去的原因。**

### 2.6 Builder 全表

除 `run` / `run_with` 是终结方法外，其余全部消费 `self` 返回 `Self`、全部可选。入口两个：`Agent::ask` 与 `Agent::resume`。

| 方法 | 默认值 | 说明 |
|---|---|---|
| `Agent::ask(q)` | — | 新问题：`q` 追加在会话历史之后 |
| `Agent::resume(msgs)` | — | 以 `msgs` 为起点续跑（等价 `history(msgs)` 且不追加问题） |
| `.system(s)` | 无 | system 消息置首，且不写入会话 |
| `.tool(t)` | 无 | 可重复；`impl Tool + 'static` |
| `.image(path)` | 无 | 可重复；run 时读文件转 base64，并入末尾 user 消息（末尾不是 user 时另起一条，见 §3.5） |
| `.history(msgs)` | 空 | 置于当前问题之前 |
| `.model(s)` | env / `minicpm-v4.6:latest` | 内置客户端 |
| `.base_url(s)` | env / `http://localhost:11434/v1` | 内置客户端 |
| `.api_key(s)` | env / `ollama` | 内置客户端 |
| `.temperature(f)` | `0.7` | |
| `.params(p)` | `ModelParams::default()`（七个类型化字段全部缺省、`extra` 为空 map） | 聚合设置采样/生成参数：`max_tokens` / `top_p` / `top_k` / `seed` / `stop` / `presence_penalty` / `frequency_penalty`，外加端点专有顶层键透传 `extra`；整体替换，详见 §4.1、§4.2 |
| `.timeout(d)` | `10min` | 单次模型请求超时 |
| `.max_iterations(n)` | `30` | |
| `.thinking(bool)` | `true` | 请求体 `enable_thinking` |
| `.echo_reasoning(bool)` | `true` | 关闭后历史 assistant 消息不带 `reasoning_content`，用于严格 OpenAI 端点 |
| `.llm(c)` | 内置 `OpenAi` | `impl Llm + 'static` |
| `.executor(e)` | 内置 `Toolbox` | `impl ToolExecutor + 'static` |
| `.hook(h)` | 无 | 可重复；按 `priority()` 稳定升序 |
| `.on_event(f)` | 无 | `Fn(Event) + Send + Sync + 'static` |
| `.value(v)` | 无 | 按类型为键，构造期写入 |
| `.registry(reg.clone())` | 不登记 | 显式注入，无全局单例 |
| `.run_id(id)` | 自动 `rt-<16hex>` | |
| `.cancel(tok)` | 无 | `Cancel` 令牌 |
| `.run().await` | — | 返回 `Result<Outcome, Failure>`；内置 `MemorySession` |
| `.run_with(&mut s).await` | — | 同上，历史从 `s` 读、成功轮次写回 `s` |

库在 `run()` 时读取的环境变量（优先级低于 builder 方法，空串视为未设置）：`RATOM_BASE_URL`、`RATOM_API_KEY`、`RATOM_MODEL`。CLI（`src/bin/ratom.rs`）额外读取三个仅作用于命令行进程的变量：`RATOM_THINKING`（`0`/`false`/`off` 关闭思考，未设置/空/其它值保持默认开启；**只控制是否发送 `enable_thinking`，不发送任何厂商专有键**）、`RATOM_MAX_TOKENS`（正整数，空或非法视为未设置，等价于 `.params(ModelParams { max_tokens: .. })`）与 `RATOM_EXTRA_JSON`（非空 JSON 对象，解析为 `ModelParams.extra` 平铺进请求体；非法 JSON / 非对象 / 空对象 / 含保留键一律 exit 1 并打印双语指引，不静默忽略）；它们不是库的配置契约，宿主内嵌库时仍只走 builder。CLI 完整环境变量清单见 `CLI.md`。

几条结构性保证：

| 项 | 说明 |
|---|---|
| 同一 Agent 并发运行 | 静态不可表示：`run(self)` 消费实例 |
| 终局状态 | `Outcome` 两态 + `Error` 变体；非法状态进不了类型 |
| 上下文出口 | `Outcome::*` 的 `messages` + `Event::Complete`；成功 / 问人 / 出错 / 轮数耗尽都产出完整上下文 |
| LLM 路径 | 只有流式一条，`run()` 仍返回终局，调用体验不变 |
| 取消 | `.cancel(tok)` 与运行载体无关（不绑 tokio） |

## 三、编排层：一次 run 里发生什么

这一层是 `Agent` 的全部工作。它负责：把起点拼成一条消息序列、驱动模型、调度工具、在正确的时机提交、在任何出口都给出一个完整结果和一条诚实的事件序列。

它对外只有一个方法族（`ask` / `resume` + builder + `run` / `run_with`），对内是一条循环。所有复杂度都在循环的边界条件上：什么时候停、停下来算什么、停了之后历史算不算数。

### 3.1 主循环

```text
run(self)                = run_with(&mut MemorySession::default())     // 同一条路径，只换会话载体
run_with(&mut s) -> Result<Outcome, Failure>:

  cx = RunCx { cancel, values, run_id }
  llm  = 注入的 Llm，或按配置构建 OpenAi（from_env + builder 覆盖）
  exec = 注入的 ToolExecutor，或 Toolbox(收集到的 .tool())
  hooks = 按 priority 稳定升序
  history = s.get()?                  // 会话里已提交的部分，跨运行上下文的唯一来源
  messages = match cfg.seed {         // seed = history(msgs) / resume(msgs) 给的起点
      Some(msgs) => msgs,             // 恢复 / 显式播种：调用方负责让它以 history 为前缀
      None       => { let mut m = history.clone(); m.extend(cfg.ask); m }   // ask 追加在会话之后
  }
  if !messages.starts_with(&history) { return Err(State("历史与会话前缀不一致")) }   // 见 §2.5
  base = 0
  if let Some(sys) = cfg.system { messages.insert(0, Message::system(&sys)); base = 1 }   // system 永远在最前，且不入会话
  committed = base + history.len()    // 已提交游标 = system 位 + 会话里已提交的部分，见 §3.3
  apply_images(&mut messages, cfg.images).await   // 并入末尾 user 消息，末尾不是 user 就另起一条；末尾那条若属已提交区则一律另起，绝不改写已提交消息（native 下阻塞读取走 spawn_blocking）
  // 起始历史不广播：历史由 Session 提供，事件只承载本次事务内新产生的消息（见 §3.5）
  // 下文 append(m) 只做「通知 + 进内存」：先 emit MessageAppended(Arc::new(m.clone()))，再 messages.push(m)
  // clone 是浅的（文本/图片均为 Arc<str>），只搬结构体与引用计数
  // 它不负责持久化。落盘由 commit() 调 s.append 在「整轮确定成功」之后做，见 §3.3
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
      // 一轮模型调用（内部消费 LlmStream，含瞬时故障重发，见 §3.4）
      t0 = Instant::now()
      (msg, finish_reason, round_usage) = round(cx, llm, &messages, &tools)
      emit TokenUsage { iteration: i, usage: round_usage, duration: t0.elapsed() }
      usage += round_usage
      append(msg.clone())
      // AfterLLM（顺序执行，语义同 BeforeLLM）
      for h in hooks: h.after_llm(cx, AfterLlm{...})
      // 无工具调用 → 终局
      if msg.tool_calls.is_empty():
          commit(s, &mut committed, &messages)   // 最后一轮也成功，本轮也要落盘
          emit FinalAnswer(msg.text())
          emit Complete(messages)
          emit Stop(Finished)
          return Ok(Outcome::Answer { ... })
      if cx.is_cancelled(): loop_err = Cancelled; break outer
      emit Stop(ToolLoop)
      // 工具执行（连续只读批处理 + 写类串行；结果按 call_id 顺序回填）
      // 每个工具前检查取消，执行中与 cx.cancelled() 做 select；exec.execute 外包 catch_unwind
      pending_images = []
      for batch in plan_batches(msg.tool_calls, exec):   // 连续 supports_parallel=true 合成一批，否则单调用串行
          for call in batch:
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
                  Ok(mut result) if result.request.is_some() => {
                      flush_images(pending_images)        // 提前退出前先追加 user 图片消息
                      result.request.tool_call_id = call.id
                      emit NeedsInput(result.request)
                      emit Complete(messages)
                      emit Stop(NeedsInput)
                      return Ok(Outcome::Stopped { reason: NeedsInput, request: result.request, ... })   // 不发 ToolExecEnd
                  }
                  Ok(result) => {
                      text = truncate_middle(result.text, TOOL_RESULT_MAX_CHARS)   // 头尾保留
                      emit ToolExecEnd { success: true, result: text, error: None, ... }
                      append(Message::tool(call.id, text))
                      pending_images.extend(result.images)
                  }
                  Err(e) => {
                      text = format!("工具执行失败: {e}")
                      emit ToolExecEnd { success: false, result: "", error: Some(e.to_string()), ... }
                      append(Message::tool(call.id, text))
                  }
          // 批次内并发，结果与事件按原始 call_id 顺序回填
      flush_images(pending_images)   // 整轮结束追加一条 user 图片消息（Message::images + MessageAppended）
      commit(s, &mut committed, &messages)   // 本轮成功：把 [committed..] 逐条 s.append 后推进游标
      emit LoopEnd { iteration: i }

  // 收尾（循环耗尽 / 被中止）
  emit Complete(messages)
  match:
      loop_err => { for h in hooks.rev(): h.abort(cx, AbortReason::Error(..)); emit Stop(Error); return Err(Failure) }
      last_abort => { for h in hooks.rev(): h.abort(cx, AbortReason::HookAbort(..)); emit Stop(HookAbort); return Ok(Outcome::Stopped{ reason: HookAbort, detail: last_abort, .. }) }
      _ => { for h in hooks.rev(): h.abort(cx, AbortReason::MaxIterations); emit Stop(MaxIterations); return Err(MaxIterations) }
```

### 3.2 停止原因与终局

`Outcome` 只有两态：拿到了答案，或者没拿到但停下了。停下时给一个原因，需要人回答时再附一个请求。

| 场景 | 返回 | 事件 |
|---|---|---|
| 正常答完 | `Ok(Outcome::Answer { text, .. })` | `Stop(Finished)` |
| 工具要求人回答 | `Ok(Outcome::Stopped { reason: NeedsInput, request: Some(..), .. })` | `NeedsInput` → `Complete` → `Stop(NeedsInput)` |
| 钩子中止 | `Ok(Outcome::Stopped { reason: HookAbort, detail: Some(..), .. })` | `Complete` → Abort 钩子(LIFO) → `Stop(HookAbort)` |
| 出错（传输 / 钩子 `Fail` / 取消） | `Err(Failure { error: Llm / HookFailed / Cancelled, .. })` | `Complete` → Abort 钩子(LIFO) → `Stop(Error)` |
| 轮数耗尽 | `Err(Error::MaxIterations)` | `Complete` → Abort 钩子(LIFO) → `Stop(MaxIterations)` |
| 每轮工具调用后 | — | `Stop(ToolLoop)` |

- `Stop` 每轮都发一次 `ToolLoop`；真正的终局只有 `Finished` / `NeedsInput` / `HookAbort` / `Error` / `MaxIterations`。
- `Complete` 在所有返回路径上各发一次，问人那条也发。
- **"需要人回答"不是一个状态，只是一个原因。** 内核里没有挂起队列、没有恢复游标、没有 pending 状态机——只有"这次结束了，原因是 `NeedsInput`，要问什么在 `request` 里"。

由此，**外部输入不需要内核机制**：它是宿主在两次 `run` 之间做的决定。重试则相反——它落在**事务内部**，是"这一步再做一次"、不跨运行（§3.4）。

### 3.3 事务与提交

**一次 `run` 是一次事务。** 从一句提问发起，到模型反复调工具、消息不断追加，中间过程再复杂，都归属同一个事务：要么整轮提交，要么整轮不提交，没有中间态。

会话写入只发生在「这一轮确定成功」之后，用 committed 游标记录已提交位置：

```rust
// 每轮成功末尾调用一次；失败、取消、问人三条路径都不调用
fn commit(s: &mut dyn Session, committed: &mut usize, messages: &[Message]) -> Result<(), Error> {
    for msg in &messages[*committed..] {
        if msg.role == Role::System { continue; }   // system 每轮由宿主重建，不入会话，否则会重复
        s.append(msg)?;
    }
    *committed = messages.len();     // 只有整轮成功才推进（跳过 system 也照样推进）
    Ok(())
}
```

游标初值 = `system` 位（有则 1）+ `s.get()?.len()`。

**事件与提交是两回事。** `MessageAppended` 是通知（UI 可以立刻看到模型吐字），`Session::append` 是提交（决定这一轮算不算数）。**宿主不得用 `on_event` 做持久化**：逐条广播落盘等于逐条提交，失败的一轮会留下脏数据，重试就不再是"原样"。这条是硬约束。

技术上重放 `MessageAppended` 得到的序列确实与 `Outcome::messages()` 逐条相等，但重放会把失败轮次一起落下，所以不得这么做。

**外部可以强停，也可以重来。** `Cancel` 在每个迭代边界、`llm.stream` 前、以及重试循环的每次重发前都查一次——宿主想停，事务立刻断、不提交。想继续就再 `run_with` 一次，起点仍是会话里已提交的那段历史；内核不保留任何未提交的中间态，所以"重来"是干净的。

### 3.4 瞬时故障重发

重试按错误语义判，不按 4xx / 5xx 区间判。内核持一张表（`agent.rs` 私有纯函数 `retry_class(&LlmError) -> RetryClass`），三个出口：

| 出口 | 判据 | 动作 |
|---|---|---|
| `Transient` | 限流、抖动、超时、网关 | 立刻重发同一请求，游标不动，最多 `MAX_LLM_RETRIES`（=2，总共 3 次尝试） |
| `NeedsUser` | 请求本身或配置不对，重发也不会变 | 结束运行，返回 `Failure` 并带原始错误；宿主弹窗让人去修（换 key / 充值 / 换模型 / 缩上下文），修好后重跑 |
| `Fatal` | 重发用尽，或协议层连续坏 | 结束运行，宿主只展示，不提示重试 |

具体判定：

| code / 来源 | 含义 | 出口 |
|---|---|---|
| 408 | 请求超时 | `Transient` |
| 425 | 过早请求 | `Transient` |
| 429 | 限流 | `Transient` |
| 500 / 502 / 503 / 504 | 服务端、网关错误 | `Transient` |
| 其它 5xx | 未知服务端错误 | `Transient`，用尽转 `Fatal` |
| `Transport` | 连接失败、读流中断 | `Transient` |
| `Timeout` | 本地超时（未收到响应头） | `Transient` |
| `Protocol` | SSE / JSON 解析失败、流内 error 帧 | 先 `Transient` 一次，再坏转 `Fatal` |
| 400 | 请求体或参数不合法 | `NeedsUser` |
| 401 | 认证失败（key 无效或过期） | `NeedsUser` |
| 402 | 额度耗尽或欠费（部分厂商用 402 表限流） | `NeedsUser`（若某厂商语义确为限流，宿主在 `Llm` 装饰器里可改判 `Transient`） |
| 403 | 无权限或被禁用 | `NeedsUser` |
| 404 | 模型名或端点不存在 | `NeedsUser` |
| 413 | 请求体过大 | `NeedsUser`（要缩上下文） |
| 422 | 语义校验失败 | `NeedsUser` |
| 其它 4xx | 未知客户端错误 | `NeedsUser` |

**为什么不按区间一刀切。** 5xx 光看 code 分不出"网关抖一下"和"模型配置错了"——先按 `Transient` 重发两次，都失败就转 `Fatal`：抖动能吸收，配置错也只是多花两次请求，比一律不重试省用户一次手动操作。反过来 4xx 里也有该重试的（408、425），所以判据是语义，不是数字段。

**为什么 `NeedsUser` 不走「问人」通道。** 问人通道绑的是一次工具调用的 `tool_call_id`，LLM 调用失败时没有这个 id，硬塞会让 `normalize_tool_pairs` 补出一个不存在的工具结果。交给 `Failure` 更干净：宿主本来就有"重试 / 放弃"两个按钮，和二值回答的语义天然对得上。

**两个重试层次要分清。** 内核做的是"这一步再发一次"：同一事务内，已提交部分不动，只重发失败的那次请求——它是循环编排的固有内容，不算外部机制。宿主做的是"整个事务再做一次"：上一个事务已宣告不提交，从干净起点重来。两者不冲突，也不能互相替代。

**内核不 `sleep`。** `sleep` 是多余的：它阻塞主进程，而"等一会儿"的语义本就该由 `bash` 的 `timeout` 或宿主调度表达。所以内核的瞬时重发是**立即执行**——没有等待、没有退避曲线。要指数退避的宿主在 `Llm` 装饰器里做，那里有 tokio，可以真的等。

**落点。** 内联在 `let stream = llm.stream(&cx, req).await` 外层包一个有限循环，其余流程一行不改；分类函数只读 `LlmError`，不依赖状态码之外的任何信息。`RetryClass` 只有三个变体，放在 `agent.rs` 内部、不导出——它是内核的私有判断，宿主看到的是 `Failure` 或 `Outcome`，不是这张表。

### 3.5 行为细则

- **消息序列**：`system?` + 起点历史 + 本次新产生的消息。起点历史由 `Session` 给：`Agent::ask(q)` 在会话历史之后追加 `user(q)`；`.history(msgs)` / `.resume(msgs)` 直接指定起点，必须与会话内容前缀一致（§2.5），`resume` 不追加新问题。`images` 并入末尾 user 消息的 content；末尾不是 user（`resume` 且历史以 assistant/tool 结尾）时另起一条 user 消息承载，NEVER 挂到 assistant/tool 上——那会把图片归给错误的一方。
- **工具图片通道**：`ToolResult` 的 `text` 进 `role=tool` 消息，`ToolExecEnd.result` 只放文本；`images` 暂存到整轮工具调用结束后，追加一条 `Message::images(parts)`（`role=User`）并发 `MessageAppended`。同轮后续工具要求人回答或取消导致提前退出时，返回快照前先 flush 已暂存图片；否则 `read` 的文本已告知模型「图在紧随其后的消息里」而实际没有，且 `MessageAppended` 流与快照不一致。`normalize_tool_pairs` 重排后顺序为 `assistant(tool_calls) → tool… → user(images)`，不拆散配对。`images` 不进 `ToolExecEnd`。
- **结果兜底**：`ToolResult.text` 超过 `TOOL_RESULT_MAX_CHARS`（25000 字符）时保留头尾、中间插 `…已截断 N 字符；请缩小范围后重试…`（按字符边界切，不切断 UTF-8；`images` 不动）；内核与工具共用 `truncate_middle`——未超限时直接返回原串（move，不复制），只有真需要截断才分配新串。`exec.execute` 外包 `futures::FutureExt::catch_unwind(AssertUnwindSafe(fut))`，panic 转 Guided Err 文本回传模型，run 不中断；panic 后的 future 丢弃不复用。工具侧 `Bash` 的 256 KiB 流式上限是内存护栏，内核硬上限在其后生效。
- **只读并发**：按调用顺序把连续的 `supports_parallel=true` 调用合成一批，用 `futures::future::join_all` 并发执行；遇到 `false` 调用即屏障，等前面批次完成、串行执行、再继续。批次内并发、结果与 `ToolExecEnd` 事件按原始 `call_id` 顺序回填，保证历史与事件流确定性。只读工具不会要求人回答，所以「停下来的那一轮，后面的调用不再执行」语义不变；写类工具串行，不会两个写操作交错。
- **流式归一化**：`round()` 消费 `LlmStream`，把 `Chunk::Content` / `Thinking` / `ToolCall` 同时累积进消息并发出 `ContentDelta` / `ThinkingDelta` / `ToolUseDelta`；流结束后发一次 `ThinkingDone`。`Chunk::Done` 只出现一次，携带 `finish_reason` 与 `usage`。
- **工具调用参数**：`arguments` 保持模型输出的原始 JSON 文本（不重排键序，保证上下文前缀稳定）；执行前解析为 `Value`，解析失败不调用工具，直接回传 `工具执行失败: 参数解析失败: <err>`。
- **tool 配对规范化**：每次请求前对副本重排一次——每个 assistant 的 `tool_call` 后紧跟同 id 的 `role=tool` 结果，缺结果的补 `工具调用未执行: 会话在结果返回前中断`，无出处的 `tool` 消息丢弃。DeepSeek 一类严格端点对配对是硬校验，少一条或错位即整轮 400、会话作废；而错位是内核自己会造的（在第 k 个工具处提前返回、工具循环中途取消、钩子在工具执行前 `Append`）。只作用于请求副本，不改内核 `messages` 与 `message_appended` 流。线格式上 user/tool/system 即使 content 为空也 MUST 发出空字符串的 content 字段——省略整个字段会被严格端点当必填缺失处理；只有带 `tool_calls` 的 assistant 允许省略 content。
- **工具数量上界**：单轮工具调用数上限 64（`MAX_TOOL_CALLS_PER_TURN`）。`ToolCallDelta.index` 来自模型输出、属于不可信输入，越界 MUST 以 `Error::Llm(LlmError::Protocol)` 终止本轮，不按 index 扩容、不静默丢弃。
- **快照**：`Arc<[Message]>` 不可变；`Vec<Message>` 转 `Arc<[Message]>` 是一次分配 + 结构体搬移，载荷是 `Arc<str>`，字节不复制。发出后内核继续追加不影响快照。上下文只在终局转换一次 `Arc`（两态 Answer / Stopped），`Complete` 与 `Outcome` 共用同一份。
- **失败也带上下文**：`run()` 的 Err 分支返回 `Failure`，携带 `Error` 与中断时的 `Arc<[Message]>` 快照；配置阶段失败（未注入 `Llm`、`acquire` 冲突、历史构建失败）给空上下文。`Failure` 与收尾的 `Complete` 事件共用同一份 `Arc`。失败轮**不提交**（§3.3）。
- **子进程等待（`Bash`）**：NEVER 用 `Child::wait()`——它的完成依赖运行时把子进程退出通知投递到当前 runtime；实测（数据与跑法见 `tests/wait_probe.rs`）在 8 个 runtime 并发、乃至单 runtime 串行时，`wait()` 都不被主动唤醒，耗时精确吃满外层超时值，只有 `try_wait` 轮询能稳定拿到退出状态。读取侧同理：孙进程可能长期持有管道写端，EOF 永不到来，因此以「退出标志 + 300ms 宽限期」收尾，读取本身用 50ms 短超时轮询，保证即使没有数据也能周期性检查。两项合起来，命令的总耗时只由命令本身决定，不再被外部事件投递时机绑架。
- **事件按需构造**：所有事件经 `emit_with` 发出——没有 `on_event` 观察者时闭包根本不执行，事件与其中的 payload 都不构造，热路径不为无人订阅的事件付费。
- **历史只追加**：内核只 `push` 消息，从不删改已有消息；`Outcome::messages` 是本次运行结果的唯一权威，跨轮次的完整历史以 `Session` 为准。
- **取消**：`Cancel` 令牌在每个迭代边界、每个工具调用前检查；在 `llm.stream()`、工具执行、超时等待处与 `cancelled()` 做 `select`；`Bash` 启动前也检查取消。取消路径以 `Error::Cancelled` 收尾并触发 Abort 钩子（`AbortReason::Error`）。
- **错误文本**：模型可见文案是冻结契约（`工具执行失败: …`、`达到最大思考轮数，仍未得到最终答案` 等）；`Bash` 非零退出首行 `命令退出码 <code>`，其后完整输出，再接原因与下一步（走 `tools::error` 模板，`AGENTS.md` §3 同步）。

### 3.6 事件序列基线

以下序列是内核的规范性顺序（golden 测试逐项断言）：

```text
token_usage(0) → message_appended(assistant)
→ stop(tool_loop) → tool_exec_start → tool_exec_end → message_appended(tool)
→ loop_end(0) → token_usage(1) → message_appended(assistant)
→ final_answer → complete → stop(finished)
```

起始上下文**不发任何事件**（`system?` + 历史 + 首问都由宿主与 `Session` 掌握）。工具图片通道追加的 user 图片消息在整轮工具结束后发一条 `message_appended`（紧随最后一条 `message_appended(tool)` 之后）；停下来问人或取消导致提前退出时，先 flush 该消息再返回。

流式尾部：

```text
thinking_delta* → content_delta* → thinking_done → token_usage(0)
→ message_appended(assistant) → final_answer → complete → stop(finished)
```

要问人：

```text
tool_exec_start → needs_input → complete → stop(needs_input)
```

问人前不发 `message_appended`：工具还没产出结果，那条 `role=tool` 消息由宿主补上答复后续跑时补入。

钩子中止 / 出错 / 轮数耗尽：

```text
complete → (Abort 钩子 LIFO) → stop(hook_abort | error | max_iterations)
```

## 四、模型层：一套 messages 怎么变成一次回答

这一层负责：把 `Vec<Message>` 编码成 OpenAI 兼容的 HTTP 请求、把 SSE 字节流解码成分片、把分片累积回一条 assistant 消息。它是唯一碰网络的地方，也是唯一与具体厂商格式打交道的地方。

对外只有一个 trait（`Llm`），一个请求结构（`ChatRequest`），一个产出流（`LlmStream`）。换模型端点的全部工作就是实现这一个 trait。

### 4.1 消息结构与接口

**`Message` 是全局唯一的数据结构**，请求、流式累积、事件、落盘、JS 边界都用它：

```rust
pub struct Message {
    pub role: Role,
    pub content: Vec<Part>,              // 空则省略序列化
    pub reasoning: Option<Arc<str>>,     // reasoning_content
    pub tool_calls: Vec<ToolCall>,       // 空则省略
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn system(text: impl Into<String>) -> Self;
    pub fn user(text: impl Into<String>) -> Self;
    pub fn images(parts: Vec<Part>) -> Self;   // role=User、content=parts（工具图片通道用）
    pub fn tool(call_id: &str, text: impl Into<String>) -> Self;
    pub fn text(&self) -> String;              // 拼接全部 Text 段
}

pub enum Role { System, Developer, User, Assistant, Tool }

pub enum Part {
    Text { text: Arc<str> },
    Image { mime: Arc<str>, data: Arc<str> },   // data 为 base64
}

pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Arc<str>,                    // 原始 JSON 文本，按模型输出原样保留
}

pub struct ToolCallDelta {
    pub index: usize,
    pub id: Option<String>,
    pub name: Option<String>,
    pub arguments: Option<String>,
}

pub struct ToolSpec { pub name: String, pub description: String, pub parameters: Value }

pub struct Usage { pub prompt_tokens: u32, pub completion_tokens: u32, pub total_tokens: u32 }
```

**大对象边界**：内核的 `Part::Image.data` 始终内嵌 base64，不做路径引用、不引入 `blobs/` 目录；`DESIGN-SESSION.md` §8.3 的路径引用方案不作为内核契约生效。宿主若要把大对象外置，可在应用层另增 `ImageHook` 对工具结果重塑后再推入上下文，内核保持最直接简单的形态。

**一条规则：会变大的文本一律 `Arc<str>`。** 内核每轮都要把整份历史交给模型（`ChatRequest.messages`），终局还要转一次 `Arc<[Message]>` 快照。若文本是 `String`，每次复制都要重新分配并 memcpy 全部字节——而单条工具结果上限 25000 字符，十轮三十条就是近百 KB 的重复搬运。改成 `Arc<str>` 后 `Message::clone` 退化为"搬结构体 + 引用计数"，字节一次都不动。

代价只有两处：构造时 `Arc::from`（与 `String` 的分配等价）、serde 需开 `rc` feature。规则覆盖 `Part::Text`、`Part::Image.mime`、`ToolCall::arguments`、`Message::reasoning`——这些字段都可能很大，也都会被反复复制。**`ToolCallDelta` 例外**：它是流式增量，生命周期只到一次累积结束，合入 `ToolCall` 时才转 `Arc<str>`。

**模型接口**：

```rust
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
    /// 采样/生成参数聚合；全部缺省时线格式与旧版完全一致（七个类型化键与 extra 都不出现）。
    pub params: ModelParams,
}

/// 采样与生成参数（与 `temperature` 同级挂在 `ChatRequest` 上）。
///
/// 七个采样字段都是类型化的 `Option<T>`；`stop` 用 `Vec<String>`，空向量与 `None` 语义相同：
/// 线格式里对应键整个省略，保证严格 OpenAI 端点不会因未知/空字段返回 400。
/// 仅 `Agent::params(ModelParams)` 一个聚合入口，不提供七个散 builder。
///
/// `extra` 是「不使用 `serde_json::Value` 万能载荷」红线的唯一窄口径例外（决策 17、`AGENTS.md` §2）：
/// 只承载端点专有、尚无类型化字段的请求体顶层未知键，见字段文档与 §4.2。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelParams {
    pub max_tokens: Option<u32>,          // 生成 token 上限
    pub top_p: Option<f32>,               // nucleus sampling，端点通常要求 (0, 1]
    pub top_k: Option<u32>,               // 厂商扩展（Ollama/vLLM）；官方 OpenAI 线协议无此字段
    pub seed: Option<i64>,                // 随机种子（有符号整数）
    pub stop: Vec<String>,                // 停止序列；空 → 不发 `stop`
    pub presence_penalty: Option<f32>,    // 存在惩罚，端点通常要求 [-2, 2]
    pub frequency_penalty: Option<f32>,   // 频率惩罚，端点通常要求 [-2, 2]
    /// 端点专有顶层键透传；`BTreeMap` 保证键序确定，序列化时 `#[serde(flatten)]` 平铺。
    pub extra: BTreeMap<String, serde_json::Value>,
}

pub enum Chunk {
    Content(String),
    Thinking(String),
    ToolCall(ToolCallDelta),
    Done { finish_reason: String, usage: Option<Usage> },   // 流尾归一化后恰好一次
}
```

**参数只挂在 `ChatRequest.params` 上**：内置 `OpenAi` 每次请求从 `req.params` 取值编码，不存在「`OpenAi` 自身字段决定一套、`ChatRequest` 再带一套」的割裂（`enable_thinking` 是历史例外，仍由 `OpenAi.thinking` 决定，见 §4.5）。自定义 `Llm` 同样能从 `req.params` 读到七个类型化参数与 `extra` 透传 map。`Agent::params(p)` 整体替换本次运行的参数集，`RunCfg` 按值持有、每轮克隆进 `ChatRequest`；未调用时为 `ModelParams::default()`。

`top_k` 不是 OpenAI 官方 `/chat/completions` 字段，属于 Ollama / vLLM 等端点的扩展；严格官方端点可能以未知字段 400。默认不发送（`None`），只有宿主显式设置时才发，兼容性由宿主按目标端点负责。`top_p` / 惩罚项的数值范围以目标端点校验为准，内核只拒绝无法编码为 JSON 数字的非有限浮点（`NaN` / `+∞` / `-∞`，`serde_json` 会序列化成 `null` 而被端点判非法），不替端点做范围裁剪。

**只有流式一条路径。** 没有非流式的 `complete()`——`run()` 返回终局只是把流消费完再返回，调用体验不变，却少了一套需要同步维护的第二实现。

**扩展方式**：实现 `Llm` 即换端点。要加退避、要加缓存、要加日志、要在 402 语义上改判，都写一个包装 `Llm` 的装饰器，内核不知道也不需要知道。这也正是「退避等待归宿主」的落点——宿主装饰器里有 tokio，可以真的 `sleep`。

### 4.2 线格式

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

`params` 全缺省（`ModelParams::default()`，含空 `extra`）时，请求体与 0.2.0 完全一致：下面七个采样键与任何 extra 键一个都不出现，也不会多发 `"extra":{}`。显式设置类型化字段时按字段追加（`stop` 为数组；未设置的键仍省略）：

```json
{
  "max_tokens": 32,
  "top_p": 0.9,
  "top_k": 20,
  "seed": 42,
  "stop": ["\n"],
  "presence_penalty": 0.0,
  "frequency_penalty": 0.0
}
```

- `tools` 为空时不发该字段；`thinking=false` 时不发 `enable_thinking`。
- `max_tokens` / `top_p` / `top_k` / `seed` / `presence_penalty` / `frequency_penalty` 为 `None` 时不发对应键；`stop` 为空向量时不发 `stop`（`stop` 只发数组形式，不发裸字符串）。
- `top_k` 是厂商扩展字段，默认省略；目标端点不接受时会返回 400，此时不要设置它（安全默认即 `None`）。各字段在本机 Ollama 的实测接受情况以 `CLI.md`「端点兼容性实测（本机 Ollama）」一节的表格为准；未实测的端点/字段标「未验」。
- `messages` 的线格式映射：
  - `content` 仅一个 `Part::Text` → 发字符串；含图片 → 发数组 `[{"type":"text","text":...}, {"type":"image_url","image_url":{"url":"data:{mime};base64,{data}"}}]`；空 → 省略。
  - `tool_calls` → `[{"id":..., "type":"function", "function":{"name":..., "arguments":...}}]`（`arguments` 原样字符串）。
  - `tool_call_id` 原样；`reasoning` 非空 → 发 `reasoning_content`（DeepSeek/Qwen 多轮回传要求）。`.echo_reasoning(false)` 时不发该字段（严格 OpenAI 端点会对未知消息字段返回 400）。
- `enable_thinking` 默认 `true`；目标端点不接受该字段时用 `.thinking(false)` 关闭。
- **`extra` 平铺透传（决策 17）**：`params.extra` 是 `BTreeMap<String, serde_json::Value>`，经 `#[serde(flatten)]` 把每个键作为请求体**顶层键**序列化，与 `model` / `messages` / `temperature` 等已知键同级，不会嵌套成 `"extra": {...}`；`BTreeMap` 使附加键按字典序确定输出。例如 `extra = {"reasoning_effort": "none", "keep_alive": "5m"}` 在类型化字段之后追加：

  ```json
  {
    "reasoning_effort": "none",
    "keep_alive": "5m"
  }
  ```

  - 空 map 不产生任何键（单测 `empty_extra_emits_no_key_and_keeps_legacy_key_set` 守护默认键集合与旧版逐键等价）。
  - 保留键黑名单 `RESERVED_WIRE_KEYS`（14 个，与 `WireRequest` 字段一一对应：`model`、`messages`、`tools`、`temperature`、`stream`、`stream_options`、`enable_thinking`、`max_tokens`、`top_p`、`top_k`、`seed`、`stop`、`presence_penalty`、`frequency_penalty`）禁止经 `extra` 出现；空字符串键同样拒绝。冲突在**发请求前**本地返回 `LlmError::Protocol`，错误信息点名冲突键并指引改用类型化字段。
  - `extra` 只用于端点专有或尚未类型化的顶层协议键（如 Ollama `/v1` 的 `reasoning_effort`、原生 `/api/chat` 的 `think`/`keep_alive`/`options`），不是业务参数万能载荷；端点是否识别这些键由宿主按目标端点与通道负责，未知键可能被忽略（本机 Ollama `/v1` 对未支持的顶层键不报错，见 `CLI.md` 实测表）。
  - 思考开关随端点/通道而不同：`thinking=false`（CLI `RATOM_THINKING=0`）只是**省略** `enable_thinking`，不会自动写入任何厂商键。本机 Ollama `0.40.25` 实测（2026-12-26，真图 A/B，数字见 `CLI.md`「端点专有键与思考开关」）：`/v1/chat/completions` 不识别顶层 `think`（它是原生 `/api/chat` 与 `/v1/responses` 的键），`enable_thinking:false` 与 `think:false` 均未清空 reasoning；该端点官方记载的思考控制是 `reasoning_effort`（布尔模型传 `"none"` 即关），可经 `extra` 透传 `{"reasoning_effort":"none"}` 且实测 reasoning 归零。`extra` 只保证键原样平铺送达，是否生效由端点决定。

### 4.3 SSE 解码

独立模块 `llm::sse`，**纯同步、不依赖 IO 与运行时**，因此可以完全单测：`push(&[u8]) -> Vec<SseEvent>`、`finish()`。规则：

- 按 `\n` 分行，去行尾 `\r`；空行分发一个事件。
- 以 `:` 开头的行是注释，忽略；`data:` 去一个前导空格后收集；同一事件多行 `data:` 用 `\n` 连接；`event:`/`id:`/`retry:` 忽略（OpenAI 只用 `data:`）。
- 跨 chunk 的不完整行留在缓冲区；按字节缓冲，完整行再解码 UTF-8，避免多字节字符被分片切断。
- `data: [DONE]` 由 `OpenAi` 客户端识别为流结束。
- 单行缓冲上限 1 MiB（`MAX_BUFFER`）：超限以 `LlmError::Protocol` 中止解码并置流为已结束，避免畸形端点把无界行读进内存；`push` / `finish` 因此返回 `Result`。

### 4.4 分片累积

- `choices[i].delta.content` 追加到 content；`delta.reasoning_content` 追加到 reasoning；`delta.refusal` 视为 content（`content_filter` 场景）。
- `choices[i].delta.tool_calls[]`：按 `index` 合并；`id` / `name` 非空时覆盖（不追加）；`arguments` 追加。结束后按 `index` 升序产出 `Vec<ToolCall>`。
- `finish_reason`：取第一个非空值，后续空值不覆盖（`include_usage` 的尾帧 `choices` 为空）。
- `usage`：取最后一次非空（`choices: []` 的尾帧携带）。
- `error` 帧（`{"error": {"message": ...}}`）→ `LlmError::Protocol`；HTTP 非 2xx → `LlmError::Http { status, body }`（body 边读边丢、上限 4 KiB，`ERROR_BODY_LIMIT`）。
- 流在未收到 `finish_reason` 时 EOF：按正常结束处理（`finish_reason` 为空串）。
- 客户端把流归一化为 `Chunk`：`Content` / `Thinking` / `ToolCall` 逐个发出，结束时发一次 `Done { finish_reason, usage }`。

思考增量字段有厂商差异：Ollama 的 OpenAI 兼容端点放在 `delta.reasoning`，DeepSeek / vLLM 用 `delta.reasoning_content`；`WireDelta` 以 serde `alias` 同时接受两者。

### 4.5 内置客户端

```rust
pub struct OpenAi { /* base_url, api_key, model, timeout, thinking, echo_reasoning */ }
impl OpenAi {
    pub fn new(model: impl Into<String>) -> Self;
    pub fn from_env() -> Self;                        // RATOM_* 三件套
    pub fn base_url(self, url: impl Into<String>) -> Self;
    pub fn api_key(self, key: impl Into<String>) -> Self;
    pub fn timeout(self, d: Duration) -> Self;
    pub fn thinking(self, on: bool) -> Self;
    pub fn echo_reasoning(self, on: bool) -> Self;    // 历史是否回传 reasoning_content
}
impl Llm for OpenAi { /* ... */ }
```

`Agent` 的 `.model/.base_url/.api_key/.timeout/.thinking/.echo_reasoning` 与内置客户端共用同一份配置；显式 `.llm(...)` 时这些字段只用于 `ChatRequest` 的 `model`/`temperature`/`thinking`（`params` 不受影响，七个类型化参数与 `extra` 仍随 `ChatRequest` 传给自定义 `Llm`，由其自行决定如何编码）。

### 4.6 传输层与 WASM

传输层唯一职责：把 `ChatRequest` 编码为 HTTP 请求、返回字节流 + 状态码。SSE 解码与消息转换不依赖平台，所以能共用。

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

- native：`reqwest`（rustls、stream、json）；取消用 `tokio::select!` + 丢弃响应流；超时用 `reqwest::RequestBuilder::timeout`。进程级 `OnceLock<reqwest::Client>` 共享连接池与 TLS 会话——它是不可变句柄，不构成"全局可变状态"。
- wasm：`web-sys` 的 `fetch` + `Response::body().get_reader()`（`ReadableStreamDefaultReader`）读字节块；取消/超时用 `AbortController`（`fetch` 的 `signal`）；`wasm-bindgen-futures` 驱动。

**WASM 硬约束**：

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

**依赖清单（保持最小）**：

- 核心：`serde`（开 `rc`，为 `Arc<str>` 序列化）、`serde_json`、`futures`、`async-trait`、`web-time`、`getrandom`
- native：`reqwest`（`default-features = false`，`rustls-tls`、`json`、`stream`）、`tokio`（`io-util`、`macros`、`process`、`rt`、`sync`、`time`，供 Bash、图片读取与传输内部使用；`sync` 原先靠 reqwest 间接启用，关闭 `openai` 后必须显式声明）、`libc`（unix 进程组）
- native 可选（`tools` feature）：`regex`（`grep`）、`globset`（`glob`）、`image`（`default-features = false`，features = `png` `jpeg` `gif` `bmp` `webp`）
- wasm：`wasm-bindgen`、`wasm-bindgen-futures`、`js-sys`、`web-sys`（`Request`、`RequestInit`、`Response`、`ReadableStream`、`ReadableStreamDefaultReader`、`AbortController`、`AbortSignal`、`Headers`、`Window`）
- dev：`tokio`（`rt-multi-thread`、`macros`、`time`、`io-util`、`net`）

**feature 边界**：`default = ["openai", "control"]`，`tools` 默认关闭。

| feature | 打开后多出 | 关闭后消失 |
|---|---|---|
| `openai` | `reqwest`、wasm 绑定、`OpenAi` 客户端 | 传输层与内置客户端；不注入 `Llm` 时 `run()` 返回 `Error::Config`，`ratom` 二进制因 `required-features` 不构建 |
| `control` | `Registry` / `RunHandle` / `Status` 状态机、`Agent::registry()` | 控制平面类型与方法整体消失（`RunId` 仍保留，事件与 `Outcome` 照常带 id） |
| `tools`（默认关） | `tools::file` 六个文件工具（`ls`/`read`/`grep`/`glob`/`write`/`edit`）、`tools::task`（`task_write`/`task_list`）、`tools::ask_user`、`Toolkit` 与 `Preset`（`Minimal`/`Standard`/`Full`）；`tools::memory`/`limits`；native 侧启用 `regex`/`globset`/`image` 可选依赖 | 参考工具集整体；`tools::error`/`hash`/`path`/`state` 与 `Bash` 能力补齐不随此 feature 变化（始终编译） |

`tokio` 不属于任何 feature：Bash（`tokio::process`）与图片读取（`spawn_blocking`）依赖它，所以 native 侧始终存在。实测依赖规模（`cargo tree -e normal`）：默认 133 个 crate，`--no-default-features` 39 个，差额 94 个全部来自内置 HTTP 客户端。不使用：tokio 全量、hyper、anyhow、thiserror、tracing、uuid（run id 用 `getrandom` 8 字节转 16 位 hex）。

## 五、工具层：模型怎么动手

这一层负责：告诉模型有哪些工具可用、按名字分发到具体实现、把结果（文本 / 图片 / 问人请求）整理成能回灌给模型的东西。

对外两个 trait（`Tool` 单个工具、`ToolExecutor` 分发器）加一个默认实现（`Toolbox`）。内核只持有 `ToolExecutor` —— 所以"工具怎么找"这件事完全归宿主。

### 5.1 接口

```rust
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn parameters(&self) -> Value;                       // JSON Schema
    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError>;
    fn supports_parallel(&self) -> bool { false }        // 只读无副作用工具才声明 true
}

/// 工具的一次产出。`request` 非空 = 工具要求内核停下来问人（§5.3）。
pub struct ToolResult {
    pub text: String,
    pub images: Vec<ImageData>,
    pub request: Option<ExternalInputRequest>,
}

impl ToolResult {
    pub fn text(t: impl Into<String>) -> Self;
    pub fn needs_input(req: ExternalInputRequest) -> Self;
}

pub struct ImageData { pub mime: Arc<str>, pub data: Arc<str> }   // base64，与 Part::Image 同构

#[async_trait]
pub trait ToolExecutor: Send + Sync {
    async fn execute(&self, cx: &RunCx, name: &str, args: Value) -> Result<ToolResult, BoxError>;
    fn tools(&self) -> Vec<ToolSpec> { Vec::new() }
    fn supports_parallel(&self, name: &str) -> bool { false }
}
```

**为什么工具只有一种返回形态。** 三个出口（给模型看的结果、给模型看的图片、要问人的请求）都在 `ToolResult` 一个结构里，因为它们在语义上是同一件事的三种配料，而不是三种不同的操作。返回 `Result<ToolResult, BoxError>` 就够了——**不存在"要不要停"的第二个枚举**，因为"要不要停"不是工具的决定，是内核看到 `request` 之后的处理。

**并发能力必须在执行器层暴露**：`ToolExecutor::supports_parallel(name)` 是内核唯一能问的入口，因为内核不持有具体工具，只持有执行器。

**默认分发器**：

```rust
pub struct Toolbox { /* name -> Box<dyn Tool> */ }
impl Toolbox {
    pub fn register(&mut self, tool: impl Tool + 'static);
    pub fn get(&self, name: &str) -> Option<&dyn Tool>;
}
impl ToolExecutor for Toolbox { /* ... */ }
```

工具按名称排序输出，保证 `tools()` 顺序稳定（前缀稳定，缓存与测试都受益）。

### 5.2 一次工具调用的出入

| 环节 | 规格 |
|---|---|
| 未注册工具 | 回传 `ratom: 未注册工具 "x"`，模型自纠 |
| 参数解析失败 | 内核解析 `arguments`，失败则不调用工具，直接回传 `工具执行失败: 参数解析失败: <err>`；空 `arguments` 视为 `{}` |
| 工具报错 | 回传 `工具执行失败: <err>`，`success=false`，`error=Some(<err>)` |
| 结果超限 | 超 `TOOL_RESULT_MAX_CHARS`（25000 字符）保留头尾、中间标注截断；按字符边界切，不切断 UTF-8（详见 §3.5） |
| panic | `exec.execute` 外包 `catch_unwind`，panic 转错误文本回传模型，run 不中断 |
| 图片 | `images` 不进 `ToolExecEnd`；整轮工具结束后追加一条 `role=user` 图片消息（§3.5） |
| 问人 | `request` 非空则立即收尾，不发 `ToolExecEnd`（§5.3） |
| 并发 | 连续 `supports_parallel=true` 合成一批并发，遇到 `false` 即屏障；结果按 `call_id` 顺序回填（§3.5） |

**模型可见文案是冻结契约**：工具名、描述、参数 schema、错误文本都不许随手改，见 `AGENTS.md` §3。

### 5.3 问人：`ToolResult.request`

工具需要人给一个输入（授权、选择）时，**不是抛错、也不是把会话挂起来**——它把问题放进自己的结果里返回，内核看到就把这次运行正常收尾。

```rust
#[async_trait]
impl Tool for GuardedBash {
    async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let cmd = args["command"].as_str().unwrap_or("");
        if is_dangerous(cmd) {
            return Ok(ToolResult::needs_input(ExternalInputRequest::new(
                self.name(), args.clone(), json!({ "scope": "sandbox", "command": cmd }),
            )));
        }
        Ok(ToolResult::text(run_shell(cmd).await?))
    }
}
```

**请求结构**：

```rust
pub struct ExternalInputRequest {
    pub tool_name: String,
    pub tool_call_id: String,     // 内核回填，工具可留空
    pub arguments: Value,         // 原始调用参数
    pub details: Value,           // 授权范围、问题列表等，宿主自定义
}
impl ExternalInputRequest {
    pub fn new(tool: &str, args: Value, details: Value) -> Self;
}
```

`details` 用 JSON `Value` 而不是泛型，因为请求要跨进程、跨语言边界（GUI / TUI / WebSocket），必须可序列化。

**回答只有一个形状**：

```rust
pub struct ExternalReply {
    pub approved: bool,          // 配不配合
    pub answer: Option<String>,  // 内容或理由，可空
}
```

| 场景 | `approved` | `answer` |
|---|---|---|
| ask：用户回答 | `true` | `Some("用 Redis")` |
| ask：用户取消 | `false` | `None` |
| permission：允许 | `true` | `None` |
| permission：拒绝 | `false` | `Some("不许写系统目录")` |

四行、两个字段。GUI 与 TUI 各只需一个「确认 / 取消 + 可选输入」面板，不必区分请求类型——所以请求里不需要 `kind` 字段，权限与提问合并成一个构造器。

**取消不是暂停，是一次回答。** 用户只有两种行为：给内容、或不给。取消归入"不给"，作为 `approved: false` 回填给模型，由模型自己决定下一步。这保证"人"这个输入源**必定返回**——一旦允许"没返回"，内核就必须持有状态，而那正是要避免的。

**三态策略与二值回答不在同一层。** 权限策略的 Allow / Prompt / Forbid 是**策略层**判断（要不要问、能不能问）；`ExternalReply` 是**用户回答层**。`Forbid` 从不经过用户，所以不在这个 pair 里。收窄的是回答的态数，不是策略的态数。

**宿主侧怎么用**（三步，没有任何状态要维护）：

```rust
// 1. 上一次运行：let out = agent.run().await?;
// 2. 收到 Outcome::Stopped { request: Some(req), .. } —— 这次运行已经结束，不是暂停
//    渲授权弹窗或输入表单；用户只有两种回答：配合 / 不配合（取消 = 不配合）
// 3. 把答复补成一条配对的 role=tool 消息，新起一次运行（新 run_id，不追加用户消息）
let mut msgs = out.messages().to_vec();
msgs.push(Message::tool(&req.tool_call_id, "用户已授权：允许执行该命令"));
let out = Agent::resume(msgs)
    .tool(GuardedBash)
    .run()                    // 换成 .run_with(&mut session) 即可写进持久化会话
    .await?;
```

缺口（缺的那条 `tool_result`）由 `normalize_tool_pairs` 在请求前补齐（§3.5），宿主不需要自己造格式。

### 5.4 内置工具：`Bash`

默认构建只内置 `Bash`，且仅 native。

```rust
tools::Bash::new().work_dir(p).timeout(d).with_env([("K", "v")])
```

| 项 | 规格 |
|---|---|
| per-call 参数 | 可选 `timeout` / `working_dir` / `justification` / `prefix_rule` |
| 默认超时 | 2min（per-call 上限 300s） |
| 输出上限 | 256 KiB，边读边丢，不整段进内存；超限截断并标注丢弃字节数 |
| 超时处理 | 按进程组 SIGKILL（unix） |
| 非零退出 | 首行 `命令退出码 <code>`，其后完整输出，再接原因与下一步（`tools::error::command_failed`） |
| 等待方式 | `try_wait` 轮询（5→50ms 退避），不用 `Child::wait()`；读取侧「退出标志 + 300ms 宽限期」（原理见 §3.5） |

### 5.5 参考工具集

`DESIGN-TOOLS.md` 描述一组**可选实现**（文件、任务、提问三类，9 个新增工具 + 既有 `bash`），由 `tools` feature 门控、默认关闭。技能工具单列在 §5.6。

它不属内核，只是本节契约之上的一层实现。**它对内核只提出三处扩展**，都已拍板：

| 扩展 | 作用 |
|---|---|
| 读图 user 消息通道 | `ToolResult.images` → 一条 `role=user` 图片消息（§3.5） |
| 结果头尾截断 + panic 兜底 | 大输出不把上下文撑爆，工具 panic 不炸掉 run（§3.5） |
| 连续只读工具并发调度 | 只读工具批处理并发（§3.5） |

除此之外不改变本节任何语义。

### 5.6 技能与 MCP 清单归内核，编排与连接不归内核

| 能力 | 归属 | 判据 |
|---|---|---|
| `skill` 协议与工具 | `src/skill.rs`，始终编译 | 它只把一段正文按名字放进上下文，不碰进程、不碰会话。`SkillRegistry` 是按名字取正文的通道，`SkillTool` 是把它变成一次工具调用的薄壳。 |
| 技能默认发现 | `src/skill/fs.rs`，native-only | 按社区约定 `.agents/skills` → `~/.agents/skills` 动态发现 `SKILL.md`（兼容 `skill.md`），同名项目覆盖用户；只解析 `name` / `description` / `allowed-tools` 等简单 frontmatter 字段，不引入 YAML 依赖。宿主注入自己的 `SkillRegistry` 即覆盖，`FsSkillRegistry::with_roots(...)` 可扩展其它目录。 |
| MCP 清单与扩展点 | `src/mcp.rs`，协议始终编译、文件发现 native-only | `McpConfig::parse` / `discover` 只读 `mcpServers` 清单（`.agents/mcp.json` → `~/.agents/mcp.json`，项目覆盖用户）；`McpToolProvider` 由生态包实现，产出 `ToolExecutor` 经 `Agent::executor(...)` 注入。内核不启动子进程、不发起网络请求、不保存凭据。 |
| 派发 / 收集 / 编排 | 不入内核 | 「谁把任务给谁跑、跑完怎么收」是应用层的编排策略，不是 Harness 的执行语义。内核只提供 `Registry` 这张登记表与 `Session` 这条会话线（§九）。 |

`Toolkit::Preset::Full` 在 native 下未注入 registry 时自动使用 `FsSkillRegistry`（宿主注入即覆盖）；wasm 下仅在宿主注入 registry 时注册 `skill`。`SkillDoc.location` 给资源基准目录，但内核不放宽 `read` 的路径策略——宿主需要模型读技能资源时，自行把技能目录加入 `FileState` 允许范围。

## 六、会话层：上下文从哪来、提交到哪去

这一层负责一件事：**保存已提交的对话**。它是内核里唯一有状态的东西，也是唯一被 `&mut` 借用的东西。

它不负责裁剪、不负责压缩、不负责索引、不负责检索。它就是一个 append-only 的消息列表，加一次事务化的提交。

### 6.1 接口

```rust
pub trait Session {
    fn id(&self) -> &SessionId;
    fn workdir(&self) -> &Path;
    fn sponsor(&self) -> &Identity;        // 发起者
    fn responder(&self) -> &Identity;      // 应答者；构造期不变量：sponsor != responder

    fn append(&mut self, msg: &Message) -> Result<(), Error>;
    fn get(&mut self) -> Result<Vec<Message>, Error>;
}

pub struct SessionId(String);             // "<毫秒时间戳 base36>-<8 位随机 base36>"

pub enum Identity { Human(String), Agent(String), System }
```

六个成员，四读两写。四个读的都是元信息（这是哪个会话、在哪个目录、谁问的、谁答的），两个是数据面（追加一条、取出全部）。

**为什么 `get` 要 `&mut`**：取历史可能需要打开文件、定位、反序列化。用 `&self` 会迫使实现内部塞 `RefCell` 或 `Mutex`——那是把实现的难处转嫁给协议。

**为什么 `sponsor != responder` 是构造期不变量**：它让"谁在问、谁在答"永远可判，而不需要在运行期做 `Option` 判断。单 Agent 场景就是 `Human(用户) != Agent(名字)`。

**为什么接口只有这两个数据操作**：提交粒度由内核决定（整轮成功后逐条 `append`，§3.3），读取粒度也由内核决定（运行开始一次 `get`）。接口上不做"批量追加""按区间读取""回滚"，因为一旦有了这些，实现就得支持部分提交，而事务语义正是要避免部分提交。

**接口一致性判据**：暂存与持久化的全部差异都在实现里，`Session` 的两个数据操作一个字都不用改。如果将来为了支持某种存储必须往接口上加方法，说明接口切错了位置。

### 6.2 默认实现：`MemorySession`

```rust
pub struct MemorySession { /* Vec<Message> + id + workdir + sponsor + responder */ }
impl Session for MemorySession { /* ... */ }
```

进程内、跑完即弃。语义就是「这次对话不存」。它既是 `run()` 的默认值，也是所有测试的基线。

`run()` 等价于 `run_with(&mut MemorySession::default())` —— **两条路必须共用同一个 `exec_loop`**，否则事件序列基线会出现两份，任何一处行为改动都要改两遍。

### 6.3 用法组合

同样的接口，四种用法，差别只在宿主怎么调（规则见 §2.5）：

| 场景 | 载体 | 起点 | 提交 | 效果 |
|---|---|---|---|---|
| 一次性问答 | `run()` | 空 + `ask` | 进内存，随对象丢弃 | 对话不存 |
| 连续对话 | `run_with(&mut s)` | `s.get()` + `ask` | 只提交新轮 | 跨多轮累积 |
| 跨重启续聊 | `run_with(&mut s)`，`s` 是落盘实现 | 从磁盘 `get()` | 逐轮落盘 | 关掉再开还能接着说 |
| 问人后续跑 | `resume(out.messages())` + `run()`/`run_with()` | 传进来的 `msgs` | 只补未提交那一轮 | 缺口对齐 |

### 6.4 扩展方式与边界

**扩展就是实现这个 trait**。三种典型实现：

- **文件**：一条 JSONL 追加写，`get` 时顺序读回。格式、目录布局、损坏处理、`open` 首行语义见 `DESIGN-SESSION.md`。
- **远程 / 数据库**：把 `append` 映射成一次 insert，`get` 映射成一次 query。因为有 `WorkingDir` 与 `Identity`，多用户多工作区天然可分区。
- **加密 / 压缩**：在 `append` 里编码、`get` 里解码，内核完全不知道。

**边界**（不在这一层做的事）：压缩、摘要、窗口滑动、向量化。它们要么由宿主的 `LoopHook::before_llm` 做（它每轮都能看到完整消息序列，可以改写），要么由宿主在两次运行之间做——都不是会话的职责。会话只保证"存进去的和取出来的一样"。

## 七、钩子层：在哪里插手

这一层负责：在每轮模型调用的前后，给宿主一个插入判断的机会；在异常收尾时，给宿主一个清理的机会。

对外一个 trait（`LoopHook`），四个返回值（`HookResult`）。它是唯一被按顺序、多次调用的接入点。

### 7.1 接口

```rust
#[async_trait]
pub trait LoopHook: Send + Sync {
    fn priority(&self) -> i32 { 0 }
    async fn before_llm(&self, cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult { HookResult::Continue }
    async fn after_llm(&self, cx: &RunCx, input: &AfterLlm<'_>) -> HookResult { HookResult::Continue }
    async fn abort(&self, cx: &RunCx, reason: AbortReason) {}
}

pub struct BeforeLlm<'a> {
    pub iteration: usize,
    pub messages: &'a [Message],      // 当前完整序列
    pub tools: &'a [ToolSpec],
}
pub struct AfterLlm<'a> {
    pub iteration: usize,
    pub content: &'a str,
    pub reasoning: &'a str,
    pub finish_reason: &'a str,
    pub tool_calls: &'a [ToolCall],
}

pub enum HookResult { Continue, Append(Vec<Message>), Abort(String), Fail(BoxError) }
pub enum AbortReason { Error(String), HookAbort(String), MaxIterations }
```

**三个方法全部有默认实现**，只想插手一处就只写一处。

**参数是借用而不是拥有**：钩子只看、不拿。要往上下文里加东西，用 `Append` 返回值——这让"改动上下文"这件事在类型上可见，比允许钩子直接改 `Vec` 好得多。

### 7.2 规格

| 项 | 规格 |
|---|---|
| 优先级 | `priority() -> i32`（默认 0）；数值小先执行；稳定排序，同优先级保注册顺序 |
| 前置 | `before_llm`；`messages` 是当前完整序列（含此前钩子 `Append` 的内容） |
| 后置 | `after_llm`；看到本轮模型产出的 content / reasoning / finish_reason / tool_calls |
| 返回四态 | `Continue` 继续 / `Append(msgs)` 插入后继续 / `Abort(reason)` 中止 / `Fail(err)` 出错 |
| 追加语义 | `Append(msgs)` 立即进入本轮请求与后续轮次，不破坏前缀 |
| 收尾 | `abort()`，**逆序**（LIFO）执行——后注册的先清理 |
| 触发条件 | `abort` 只在错误 / 钩子中止 / 轮数耗尽时触发；正常答完与问人不触发 |
| 收尾顺序 | `Complete` → Abort 钩子（LIFO）→ `Stop` |

### 7.3 典型用途与边界

**能做**：预算控制（超了就 `Abort`）、上下文注入（检索结果用 `Append` 塞进去）、内容审计（`after_llm` 里看过再决定）、可观测性埋点、资源清理（`abort` 里关句柄）。

**不做**：`before_llm` 里发网络请求会阻塞整个循环——想异步就投递给自己的后台任务。钩子不是中间件管道，它不该改变控制流之外的东西。

**扩展方式**：实现 `LoopHook`，`.hook(h)` 可重复注入多个。多个钩子的语义是"依次过滤"，不是"链式包装"——每个都看到前一个的结果，都能独立决定 `Abort` / `Fail`。

## 八、控制平面：外部怎么观察和停止

这一层负责：让运行之外的人（另一个任务、管理界面、测试）能查到某个运行的进行状态，能取消它，能等它结束。

它是**可选**的：不注入 `Registry` 就是纯本地运行，什么都不登记。

**身份只有两级。** `SessionId` 标识一段会持续追加的对话（跨多次运行不变，持久化以它为单位，见 §6）；`RunId` 标识一次 `run()` 调用（本次执行的唯一键，事件与 `Outcome` 都带它）。不设「任务」这第三级聚合：同一件事跑了几次 run，由宿主传同一个 `Session` 串起来，内核不需要再发明一个把多次 run 归组的 ID——那等于在会话之上再造一个更弱的会话。

### 8.1 接口

```rust
pub enum Status { Pending, Running, Completed, Failed, Cancelled }

pub struct Registry { /* Arc<...> */ }
impl Registry {
    pub fn new() -> Self;
    pub fn register(&self, id: impl AsRef<str>) -> Result<RunHandle, Error>;
    pub fn get(&self, id: &str) -> Option<RunHandle>;
    pub fn list(&self) -> Vec<RunHandle>;
    pub fn fail(&self, id: &str, reason: &str);
    pub fn complete(&self, id: &str, result: &str);
    pub fn unregister(&self, id: &str);
}

pub struct RunHandle { /* Arc<entry> */ }
impl RunHandle {
    pub fn id(&self) -> &str;
    pub fn status(&self) -> Status;
    pub fn started_at(&self) -> Option<SystemTime>;
    pub fn ended_at(&self) -> Option<SystemTime>;
    pub fn done(&self) -> impl Future<Output = ()> + '_;   // 可多次 await；drop 时摘除自己的 waker
    pub fn reason(&self) -> Option<&str>;
    pub fn result(&self) -> Option<&str>;
    pub fn cancel(&self);
}

pub struct RunId(String);   // "rt-" + 16 位十六进制（getrandom）
pub fn new_run_id() -> RunId;
```

`Registry` 是 `Clone` 即共享的句柄，`RunHandle` 是单个运行的门把手。**没有全局单例**：要共享就显式传，不传就没有。

### 8.2 规格

| 项 | 规格 |
|---|---|
| 注册 | `register(&id)`：同 ID 非终态幂等返回；终态报错 `Error::State` |
| 查询 | `get` 单个、`list` 全部 |
| 结算 | `fail` / `complete` 仅对 Pending 生效；内核永不自动移除终态条目 |
| 取消 | Pending→Failed("cancelled")；Running→取消循环；终态 no-op；幂等 |
| 预登记 | `.run_id()` + `.registry()` 命中预登记条目，Pending→Running 由内核接管 |
| 终态复用 | 报 `Error::State`，fail fast |
| 内核结算 | 取消→Cancelled；错误 / 轮数耗尽→Failed；正常 / 问人 / 钩子中止→Completed；**取消优先于错误判定** |
| `done()` | 可多次 `await`；等待者 drop 时摘除自己的 waker，不泄漏 |

**扩展方式**：`Registry` 本身就是"多运行管理"的参考实现，宿主想在它之上加持久化、加 HTTP 查询接口，包装一层即可——它是 `Clone` 句柄，不含生命周期约束。

### 8.3 取消令牌

```rust
pub struct Cancel { /* Arc<AtomicBool + 等待者表（序号, Waker）> */ }
impl Cancel {
    pub fn new() -> Self;
    pub fn cancel(&self);
    pub fn is_cancelled(&self) -> bool;
    pub async fn cancelled(&self);
}

pub struct RunCx { /* cancel, values, run_id */ }
impl RunCx {
    pub fn is_cancelled(&self) -> bool;
    pub async fn cancelled(&self);
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T>;
    pub fn run_id(&self) -> &RunId;
}
```

`Cancel` 自己实现（`AtomicBool` + `Waker` 列表，约 30 行），**不绑 tokio**——这样 wasm 与 native 共用同一套取消语义。它是"边沿触发"：一旦置位，之后所有 `cancelled()` 立即返回。

`RunCx` 贯穿一次运行的全过程，是工具 / 钩子 / `Llm` 拿运行时信息（取消、扩展值、run id）的唯一入口。它 `Copy` 不了，但可以 `&` 到处传。

## 九、多 Agent：内核只给登记表，不给编排

结论先说：**ratom 没有「子代理」这个东西，也没有 `subagent` 工具。** 派发、收集、编排全部归应用层（Agent Daemon / Agent Server）或一个独立的编排库。

### 9.1 为什么不做

「子代理」在通常实现里意味着一棵树：父 Agent 派发、子 Agent 跑、结果回灌父上下文，还要处理深度、去重、挂起与回收。这套语义一旦进内核，内核就不再是最小 Harness，而被绑死在一种编排模型上。

实际需要的东西更朴素：**多个 Agent 各自独立运行，内核知道现在有哪些在跑、跑到哪了。** 这不是树，是并行的多个实例，每个实例有自己的会话。所以正确的抽象是登记表，不是派遣协议。

### 9.2 内核给的两件东西

| 件 | 位置 | 能做什么 |
|---|---|---|
| `Registry` / `RunHandle` / `Status` | `runtime.rs`（`control`） | `register(id)` / `get(id)` / `list()` / `unregister(id)`；句柄带 `status` / `started_at` / `ended_at` / `result` / `reason` / `cancel` / `done` |
| `Session` / `SessionId` | `session.rs`（内核，见 `DESIGN-SESSION.md`） | 每个实例一条独立会话线；跨重启按会话恢复 |

宿主编排一段并行工作的写法就是普通 Rust：起若干 `run`、每个配自己的 `Session`、共用一个 `Registry`、需要时 `list()` 看进展、`cancel()` 停某个实例（§2.4 示例）。

### 9.3 上层可以做两种编排，内核都不感知

| 编排模型 | 典型形态 | 需要的东西 |
|---|---|---|
| 树状子代理 | 父派发、子回灌、深度与去重策略 | 一个 `Tool` 实现 + 宿主自己的句柄表与调度器；结果作为新消息发起下一轮 |
| 职责驱动编排 | 按职责给实例分配任务与生命周期，实例间不构成父子 | 同上，外加宿主的调度与重试策略 |

两者都只需要 §9.2 那两件东西。如果将来做独立编排库，它对本库的唯一依赖也是这两处——这也正是它们的接口必须稳的原因：不接受「按会话查实例」这类需求进内核，编排库就只能在会话与登记表之上自己拼，而这正是它该做的事。

### 9.4 判据

任何新能力想进内核，先看它描述的是哪一类事实：

| 它描述的是 | 归属 |
|---|---|
| 谁把任务给谁、派发还是收集、深度与去重、谁等谁 | 应用层（本库只提供 `Registry` 与 `Session`） |
| 怎么算一次运行、上下文从哪来、现在谁在跑、能不能停 | 内核 |

跨过这条线的代价很具体：工具名与逐字回执会被冻结进内核契约，而那本是应用层的策略，下游再想换一种编排就得绕开内核自己重造一套。

## 十、回到总体

前面各章是拆开看。这一章合起来看：有哪些类型、代码怎么分文件、要加东西该往哪儿加。

### 10.1 公共类型索引

全部公共类型都在这里，一句话说清它是干什么的、详细在哪一节。

| 类型 | 所在 | 职责 | 详见 |
|---|---|---|---|
| `Agent` | `agent.rs` | 唯一具体编排器，builder + 循环 | §2、§3 |
| `Message` / `Role` / `Part` | `message.rs` | 唯一消息结构，贯穿全链 | §4.1 |
| `ToolCall` / `ToolCallDelta` / `ToolSpec` | `message.rs` | 工具调用与工具声明 | §4.1 |
| `Usage` | `message.rs` | token 用量 | §4.1 |
| `Event` / `StopReason` | `event.rs` | 13 种事件与 6 种停止原因 | §2.3、§3.2 |
| `Outcome` | `agent.rs` | 终局两态 | §2.2 |
| `Error` / `LlmError` / `BoxError` | `error.rs` | 错误分类 | §2.2 |
| `Failure` | `error.rs` | 错误 + 上下文快照 | §2.2 |
| `Llm` / `ChatRequest` / `ModelParams` / `Chunk` / `LlmStream` | `llm/mod.rs` | 模型接口与采样参数聚合（含 `extra` 端点专有键透传、`RESERVED_WIRE_KEYS` / `validate_extra`） | §4.1、§4.2 |
| `OpenAi` | `llm/openai.rs` | 内置 OpenAI 兼容客户端 | §4.5 |
| `Tool` / `ToolResult` / `ImageData` | `tool.rs` | 单个工具契约 | §5.1 |
| `ToolExecutor` / `Toolbox` | `tool.rs` | 工具分发 | §5.1 |
| `ExternalInputRequest` / `ExternalReply` | `input.rs` | 问人与回答的单据 | §5.3 |
| `Session` / `SessionId` / `Identity` / `MemorySession` | `session.rs` | 会话协议与默认实现 | §6 |
| `SkillDoc` / `SkillSummary` / `SkillRegistry` / `SkillTool` | `skill.rs` | 技能的取用通道与工具（始终编译） | §5.6 |
| `FsSkillRegistry` / `default_roots` | `skill/fs.rs` | native 技能目录默认发现 | §5.6 |
| `McpConfig` / `McpServerConfig` / `McpToolProvider` | `mcp.rs` | MCP 配置清单与生态包扩展点 | §5.6 |
| `LoopHook` / `HookResult` / `BeforeLlm` / `AfterLlm` / `AbortReason` | `hook.rs` | 循环钩子 | §7 |
| `Registry` / `RunHandle` / `Status` | `runtime.rs` | 控制平面（`control`） | §8 |
| `RunId` / `new_run_id` | `runtime.rs` | 运行标识（始终存在） | §8 |
| `Cancel` / `RunCx` / `Extensions` | `context.rs` | 取消令牌与运行时上下文 | §8.3 |
| `Bash` + 参考工具集 | `tools/` | 内置工具与可选工具集 | §5.4、§5.5 |

### 10.2 模块结构与依赖方向

```text
ratom/
├── Cargo.toml
├── README.md / README.zh-CN.md / CLI.md / AGENTS.md（DESIGN.md / DESIGN-TOOLS.md / DESIGN-SESSION.md / DESIGN-LANG.md / USAGE.md / TOOL_GUIDE.md / HOOK_GUIDE.md 在 docs/ 下）
├── src/
│   ├── lib.rs          # 平铺重导出全部公共类型；pub use async_trait::async_trait
│   ├── agent.rs        # Agent builder + run() / run_with() 主循环
│   ├── message.rs      # Message / Role / Part / ToolCall / ToolSpec / Usage
│   ├── skill.rs        # SkillRegistry / SkillDoc / SkillSummary / SkillTool
│   │   └── fs.rs       # FsSkillRegistry（native-only，.agents/skills → ~/.agents/skills）
│   ├── mcp.rs          # McpConfig / McpServerConfig / McpToolProvider（发现 native-only）
│   ├── session.rs      # Session trait / SessionId / Identity / MemorySession
│   ├── event.rs        # Event / StopReason
│   ├── error.rs        # Error / Failure / LlmError / BoxError
│   ├── hook.rs         # LoopHook / HookResult / BeforeLlm / AfterLlm / AbortReason
│   ├── tool.rs         # Tool / ToolResult / ToolExecutor / Toolbox
│   ├── input.rs        # ExternalInputRequest / ExternalReply
│   ├── context.rs      # RunCx / Extensions / Cancel
│   ├── runtime.rs      # Registry / RunHandle / Status（control）/ RunId
│   ├── llm/
│   │   ├── mod.rs      # Llm / ChatRequest / Chunk / LlmStream / OpenAi
│   │   ├── openai.rs   # 线格式转换 + 累积器 + 请求构建
│   │   └── sse.rs      # 纯同步 SSE 解码器
│   ├── transport/
│   │   ├── mod.rs      # Transport trait + cfg 选择
│   │   ├── native.rs   # reqwest
│   │   └── wasm.rs     # fetch + ReadableStream
│   ├── tools/
│   │   ├── mod.rs      # 导出 Bash；error 跨平台；tools feature 下导出参考工具集
│   │   ├── bash.rs     # Bash 工具（native only）
│   │   ├── error.rs    # 柔性异常模板（始终编译）
│   │   ├── hash.rs     # FNV-1a 64 位内容哈希（始终编译）
│   │   ├── state.rs    # FileState / PermissionPolicy / TaskStore 契约（跨平台）
│   │   ├── memory.rs   # MemoryFileState / MemoryTaskStore（tools）
│   │   ├── limits.rs / path.rs   # 上限常量、路径规范化与受保护路径
│   │   ├── task.rs     # task_write / task_list（tools，跨平台）
│   │   ├── ask_user.rs # ask_user 工具（native only）
│   │   ├── toolkit.rs  # Toolkit 与预设（native only）
│   │   └── file/       # ls / read / grep / glob / write / edit（native only）
│   └── bin/
│       └── ratom.rs     # 全局命令 CLI（问题/思考/工具/最终答案）
├── tests/
│   ├── cli.rs          # CLI 端到端测试（回环服务验证 AGENTS.md 注入）
│   ├── live.rs         # 真实端点集成测试（RATOM_BASE_URL 门控，默认跳过）
│   └── session_persistence.rs  # 会话落盘/恢复契约（脚本化 Llm，不触网）
├── examples/
│   ├── stream.rs       # 事件流打印
│   ├── custom_tool.rs  # 自定义工具 + 停下来问人 + 续跑
│   ├── hooks.rs        # 钩子
│   ├── usage_guide.rs  # 《Ratom 使用指南》配套示例
│   ├── tool_guide.rs   # 《工具开发指南》配套示例（--check 离线自检）
│   ├── hook_guide.rs   # 《钩子开发指南》配套示例（--abort / --fail 离线自检）
│   ├── session.rs      # 会话持久化：JSONL 追加落盘 + 重放恢复
│   └── browser/        # 浏览器 wasm 示例（独立 crate）
└── .agents/skills/     # 与三份指南同源的项目技能：ratom-usage / ratom-tool-dev / ratom-hook-dev
```

**依赖方向（单向，无环）**：

```text
message / event / error
        ↑
     session
        ↑
tool / hook / input / context
        ↑
       llm
        ↑
      agent
```

- `session` 只依赖 `message` 与 `error`，不依赖 `agent`、不依赖任何传输或运行时类型——所以 `MemorySession` 能和内核一起在 wasm 下编译。
- `runtime` 仅被 `agent` 与宿主使用（登记与查询）；内核其它模块不依赖它，`skill` 也不依赖它。
- `skill` 协议层只依赖 `tool`、`context`、`error`；`skill::fs` 仅在 native 下做社区目录发现与少量 frontmatter 解析，wasm 下不编译。`mcp` 只依赖 `serde` 与 `tool::ToolExecutor`，不依赖 `agent`。
- `tools::bash` 只依赖 `tool` 与 `tools::error`；`tools::error` 无内部依赖。
- 参考工具集只依赖 `tool`、`tools::error`、`tools::state` / `limits` / `path` 与注入 trait，不引用 `agent` 内部。

**判据**：删掉 `tools/`、`skill.rs`、`transport/`，内核仍能编译（只是没有内置工具、没有技能、没有网络）。这是分层是否真的单向的检验方式。

### 10.3 扩展点一览：要加东西该往哪儿加

| 想做的事 | 往哪儿加 | 要不要改内核 |
|---|---|---|
| 换个模型端点 / 加退避 / 加缓存 | 实现或包装 `Llm` | 不改 |
| 加一个工具 | 实现 `Tool`，`.tool(...)` | 不改 |
| 换工具查找方式（动态注册、远程代理） | 实现 `ToolExecutor` | 不改 |
| 接入 MCP 服务器 | 用 `mcp::discover` 读清单，实现 `McpToolProvider` 产出 `ToolExecutor` 注入 `Agent::executor(...)` | 不改 |
| 换技能来源 / 追加技能目录 | 注入 `SkillRegistry`，或用 `FsSkillRegistry::with_roots(...)` 扩展目录 | 不改 |
| 每轮插一手（预算、检索注入、审计） | 实现 `LoopHook` | 不改 |
| 观测（打印、转发 WebSocket、写日志） | `.on_event(...)` | 不改 |
| 换存储（文件、数据库、远程、加密） | 实现 `Session` | 不改 |
| 管理多个运行、查询状态、取消 | 用 `Registry` 或包装它 | 不改 |
| 派发子任务、编排多个 Agent | 宿主的 `Tool` + 自己的句柄表，登记进 `Registry`；或独立编排库 | 不改 |
| 往工具 / 钩子里传共享状态 | `.value(v)`，工具内 `cx.get::<T>()` | 不改 |
| 需要新的工具返回值种类（如流式工具输出） | 改 `ToolResult` | **要改**，需过设计评审 |
| 需要新的停止原因 | 改 `StopReason` | **要改**，会动冻结契约 |
| 需要新的内核扩展通道 | 改 `exec_loop` | **要改**，`DESIGN-TOOLS.md` §10.3 / §10.4 那三处是目前唯一已拍板的 |

前三行覆盖 90% 的需求。要改内核的三种情况，都是"给所有下游加约束"的事，不做默认选项。

## 十一、取舍、边界与决策

### 11.1 设计取舍

| 取舍 | 原因 |
|---|---|
| 无全局注册表，`Registry` 显式注入 | 无隐藏全局状态；一进程可多实例互不干扰；测试无需隔离 |
| 只有流式一条 LLM 路径 | 协议只有 SSE；`run()` 仍返回终局，增量事件总是发出 |
| `on_event` 闭包就是唯一观测面 | 一个机制覆盖同步打印与异步转发；不引入订阅者生命周期 |
| 「问人」是工具结果里的一个字段，不是独立机制 | 内核不持状态；GUI 与 TUI 只需同一种面板 |
| `Outcome` 两态 + `Error` 枚举 | 非法状态不可表示：只有 `Answer` 带 `text`，`Stopped` 必须说明原因 |
| `run(self)` 消费实例 | 并发运行错误静态消除 |
| 工具 / 钩子 / `Llm` 全异步 | 工具做 IO、钩子可能做检索；同步签名会阻塞执行器 |
| 类型即键，没有槽名 | `TypeId` 查表，无字符串冲突 |
| `Cancel` 与运行载体无关 | 不绑定 tokio；wasm 与 native 共用 |
| `Bash` 在 wasm 目标下不存在 | 浏览器无 shell；宿主提供自己的工具 |
| `Usage` 不保留 `prompt_tokens_details` 等细分字段 | 最小化；需要原始细分的宿主自定义 `Llm` |
| 文本载荷一律 `Arc<str>` | 「每轮把整份历史交给模型」这个动作不随历史增长而变慢 |
| 事件只做事务内的动态流 | 历史由 `Session` 负责，事件不兼任第二份副本；轮内无全量搬移 |
| 重试在核内、按错误语义分档 | 防抖是编排的固有内容；不按 4xx/5xx 区间一刀切，不引 `sleep` |

### 11.2 已知边界

- **单轮工具调度**：连续只读工具（`supports_parallel=true`）批处理并发，写类与需要人回答的串行；结果始终按调用顺序回填。通用并发调度不做，需要并发的工具或宿主自行承担。
- **默认工具仅 `Bash` 且仅 native**：默认构建只内置 `Bash`（native）；参考工具集由 `tools` feature 开启。`tools` 模块在 wasm 下仍存在（`tools::error`/`hash`/`state`/`path` 与 `task` 跨平台），`file`/`ask_user`/`toolkit` 与 `Bash` 仅 native（`skill` 协议与内存对象、MCP 配置解析跨平台，wasm 下可用）；wasm 目标下宿主自行提供文件类工具。
- **技能发现与 MCP 清单的信任边界**：`FsSkillRegistry` 默认读取 `~/.agents/skills`（用户目录），`mcp::discover` 默认读取 `~/.agents/mcp.json`；两者都是只读、不执行任何脚本，但技能正文会进入模型上下文、MCP 配置中的命令与凭据由生态包消费。宿主在不可信环境下应显式注入自己的 `SkillRegistry` / `McpConfig`，不要用默认发现。
- **MCP 客户端不在内核**：`mcp` 只解析 `mcpServers` 清单并提供 `McpToolProvider` 扩展点；stdio / HTTP 传输、鉴权、生命周期与远端工具映射由 `ratom-mcp` 等生态包实现。
- **wasm 构建产物生成**：`examples/browser` 需 `cargo build --target wasm32-unknown-unknown --release --lib` + `wasm-bindgen --target web --out-dir pkg --out-name ratom_browser_demo`（或等价的 `wasm-pack build --target web --out-dir pkg`）生成 `pkg/`，再由静态服务器托管 `index.html`。
- **wasm 验收项**（浏览器内用真实 Chrome 加载 `index.html` 逐项过）：流式增量逐字追加（思考 / 内容）、`[完成]` 与用量输出；`fetch` 失败（连接拒绝 / 中断）、HTTP 非 2xx、SSE `error` 帧、流中 `AbortController` 取消，四种异常都以 `[错误]` 收尾；超时文案 `模型请求超时`、取消文案 `模型请求传输失败: 请求已取消`。
- **CORS**：浏览器直连模型端点需端点允许跨域（Ollama 设 `OLLAMA_ORIGINS`），否则宿主经同源代理转发。
- **wasm 流式超时**：`timeout` 在 wasm 上覆盖 fetch 建连与响应头；响应体流式读取阶段只响应取消令牌，不单独计时。
- **思考增量字段差异**：Ollama 用 `delta.reasoning`，DeepSeek / vLLM 用 `delta.reasoning_content`；`WireDelta` 以 serde `alias` 同时接受两者。

### 11.3 设计决策

1. **crate 名 `ratom`**（lib 名 `ratom`，CLI 名 `ratom`），环境变量前缀 `RATOM_`。
2. **内置默认端点** `http://localhost:11434/v1` + 默认模型 `minicpm-v4.6:latest`，按零配置直连本机 Ollama 的取向；环境变量 `RATOM_BASE_URL` / `RATOM_API_KEY` / `RATOM_MODEL` 覆盖，builder 方法优先级最高。
3. **`enable_thinking` 默认 `true`**；严格 OpenAI 端点不接受该字段时用 `.thinking(false)` 关闭。`reasoning_content` 回传默认开启（DeepSeek / Qwen 多轮回传需要），严格 OpenAI 端点用 `.echo_reasoning(false)` 关闭。
4. **CLI 以 `src/bin/ratom.rs` 提供**（`[[bin]] name = "ratom"`，可 `cargo install --path .` 安装），库本体保持最小；CLI 只依赖库的公开 API，启动时读取当前工作目录的 `AGENTS.md`（存在且非空时作为 system prompt）。
5. **共享传输连接池**：native 传输用进程级 `OnceLock<reqwest::Client>` 复用连接与 TLS 会话。它是不可变句柄，不构成"全局可变状态"，与"无全局单例"的约束不冲突。
6. **MSRV 1.88**：`rust-version` 取实测下限——`reqwest → url → icu_*` 的传递依赖要求 1.88，1.85 会在依赖解析阶段直接拒绝。
7. **feature 分层而非拆包**：`openai` / `control` / `tools` 用 `cfg` 裁剪同一 crate 的公开面，不拆子 crate——依赖方向保持单向、调用面保持平铺；下游要更小的体积只需 `default-features = false` 后按需打开。
8. **失败即上下文**：`Failure` 同时给出 `Error` 与中断时的快照，宿主不会因为一次失败丢掉整段会话；`From<Failure> for Error` 保留 `?` 的人体工学。
9. **项目内技能与指南同源**：`.agents/skills/ratom-usage`、`ratom-tool-dev`、`ratom-hook-dev` 的 `references/` 分别对应 `docs/USAGE.md`、`TOOL_GUIDE.md`、`HOOK_GUIDE.md` 的裁剪版，随指南同步维护。
10. **参考工具集以单个 `tools` feature 门控**（默认关闭）：9 个工具（文件 6、任务 2、提问 1）与 `Toolkit` 归 `tools`；技能工具与默认目录发现、MCP 清单解析归内核（§5.6）；`tools::error` 与 `Bash` 能力补齐不依赖第三方库、始终编译，避免冻结文案随 feature 变化。
11. **重试在核内，按错误语义分档**（§3.4）：`Transient`（408/425/429/5xx/传输中断/超时）立刻重发，最多 2 次；`NeedsUser`（400/401/402/403/404/413/422 及其它未列 4xx）直接 `Failure` 交宿主弹窗；`Fatal` 终结。
12. **文本载荷一律 `Arc<str>`**（§4.1）。
13. **事件只做事务内的动态流**（§3.3、§3.6）：起始历史不广播、不设全量快照事件；事件共 13 种。
14. **「问人」不是一个状态，是运行结束的一个原因**（§3.2、§5.3）：工具把 `ExternalInputRequest` 放进 `ToolResult.request` 返回，内核就收尾；`Outcome::Stopped { reason: NeedsInput, request }` 把"要问什么"带走，宿主补答复再起一次运行。内核里没有挂起队列、没有恢复游标、没有 pending 状态机。
15. **社区约定只进「发现」，不进「执行」**（§5.6）：技能按 `.agents/skills` → `~/.agents/skills` 动态发现，MCP 按 `.agents/mcp.json` → `~/.agents/mcp.json` 读清单，同名项目覆盖用户并可扩展目录；技能资源基准路径给在回执里，读取权限仍由宿主 `FileState` 决定，MCP 客户端运行时留给生态包。
16. **采样参数走一个聚合结构 `ModelParams`**（§4.1、§4.2）：七个生成参数类型化挂在 `ChatRequest.params`，`Agent::params(ModelParams)` 是唯一聚合 builder，不堆七个散方法、不用 `serde_json::Value` 当万能载荷；`None`/空集合即省略 wire 键，默认请求体与旧版逐键等价。CLI 的 `RATOM_THINKING` / `RATOM_MAX_TOKENS` 只是命令行进程的环境变量入口，不进入库的配置优先级契约。
17. **`ModelParams.extra` 是 `any` 载荷红线的唯一窄口径例外**（§4.2、`AGENTS.md` §2）：真机对照（2026-12-26，Ollama `0.40.25`，本机纯 CPU，模型 `minicpm-v4.6:latest` 与 `qwen3.5:2b`，同一真图 `/tmp/bega-ai/a_Q版.jpg` 与固定提问，先热身再计时）确认：OpenAI 兼容 `/v1/chat/completions` 通道上 `enable_thinking:false` 与顶层 `think:false` 都不能清空 reasoning——Ollama 官方 OpenAI 兼容文档的 `/v1/chat/completions` 支持字段表不含 `think` 与 `enable_thinking`，`think` 是原生 `/api/chat` 与 `/v1/responses` 的键（原生 `/api/chat` 传 `think:false` 实测 reasoning=0）；`/v1` 记载的思考控制是 `reasoning_effort` / `reasoning.effort`，对仅支持布尔开关的模型 `"none"` 映射为 `false`。经 `extra` 透传 `{"reasoning_effort":"none"}` 后两个模型 reasoning 均为 0、content 非空且含只有看图才能说出的细节：minicpm 热缓存配对 5.91s/232 字 reasoning/159 completion tokens → 1.17s/0 字/31 tokens；qwen3.5:2b 46.14s/658 字/400 tokens 截断（content 0）→ 5.25s/0 字/45 tokens。为避免每接一个厂商或版本专有键就给内核加一个类型化字段，新增 `extra: BTreeMap<String, serde_json::Value>`，经 `#[serde(flatten)]` 平铺为请求体顶层键。边界：① 仅请求体顶层键（含端点专有键与尚未类型化的标准扩展如 `reasoning_effort`），不承载业务参数、不做嵌套载荷；② 14 个保留键（与 `WireRequest` 字段一一对应）与空键在发请求前由 `validate_extra` 本地拒绝（`LlmError::Protocol`），禁止覆盖或重复；③ 默认空 map 不产生任何 wire 键，请求体与决策 16 之前逐键等价（单测守护键集合）；④ CLI 经 `RATOM_EXTRA_JSON` 传入，非法 JSON / 非对象 / 空对象 / 保留键一律 exit 1 并给中英双语下一步，不静默忽略——静默丢掉关思考键会让纯 CPU 上的用户白等一次无界思考。`RATOM_THINKING=0` 仍只表示省略 `enable_thinking`，不自动改写任何键；`extra` 只负责原样送达，键是否生效由端点/版本/模型决定，不把任一厂商键写成所有端点的通用开关。是否把 `reasoning_effort` 提升为类型化字段，待第二个端点的证据出现后另开决策，本决策不提前泛化。

## 十二、怎么验证

默认 `cargo test` 不触网（live 测试在未设 `RATOM_BASE_URL` 时直接通过）。按职责分布：

1. **协议层单元测试**（`llm/sse.rs`、`llm/openai.rs`）
   - `sse` 解码器：分片边界（跨 chunk 行、CRLF、多字节字符切断、注释行、`[DONE]`）、单行超 1 MiB 被拒、上限内的长行仍可解码。
   - `openai` 累积器与请求构建：工具调用增量按 index 合并、`id/name` 覆盖、`arguments` 追加、`finish_reason` 不被尾帧清空、usage 尾帧、refusal、`reasoning_content` / `reasoning` 双字段、`enable_thinking` 开关、`echo_reasoning` 开关、消息线格式映射；`ModelParams` 全缺省时七个新键全部省略、显式设置时按名序列化（`stop` 为空省略）、非有限浮点参数在发送前报 `LlmError::Protocol`；`extra` 键平铺到请求体顶层且不出现嵌套 `extra`、空 map 时请求体键集合与旧版逐键等价、14 个保留键与空键在发送前本地报 `LlmError::Protocol`。

2. **内核 golden 测试**（`agent.rs`）：mock `Llm` 返回脚本化 `Chunk` 序列（`futures::stream::iter`），断言：
   - 事件序列与 §3.6 基线逐项一致；
   - 每轮消息追加与 `Outcome::messages` 内容；
   - 工具错误文本、未注册工具文本、参数解析失败文本；
   - 钩子优先级/稳定排序/Append/Abort/Fail/LIFO Abort 触发条件；
   - 问人时序与续跑（`resume` 补 tool 消息后跑完）；
   - `max_iterations`、取消令牌、工具索引越界转协议错误、`resume` 带图片时另起 user 消息、等待者 drop 后摘除 waker、tool 配对规范化（补孤儿、丢无出处、钩子打断后归拢）、空 content 的线格式补空串；
   - Registry 状态机（Pending/Running/Completed/Failed/Cancelled、`fail/complete` 仅 Pending、终态保留与复用报错）；
   - `Failure` 的 `messages` 角色序列与 `into_parts()`；
   - `retry_class` 三档判定（429 重发后成功且只落一次盘、401 直接 `Failure` 不进重发、5xx 用尽转 `Fatal`、`Cancel` 在重发前生效）；
   - 事务语义（失败轮不提交，重跑看不到脏消息）。

3. **模块级测试**：`agent.rs`（编排）、`event.rs`（事件序列化）、`runtime.rs`（状态机）、`context.rs`（扩展值）、`skill.rs`（取用与截断）、`tools/bash.rs`（进程与超时）。

4. **集成测试**
   - `tests/session_persistence.rs`：用脚本化 `Llm` 跑两轮会话，断言 JSONL 只增量落盘、system 不重复、`reasoning` 被剥离。
   - `tests/cli.rs`：起本机回环 HTTP 服务，运行 `ratom` 二进制并断言工作目录 `AGENTS.md` 被作为 `system` 消息注入；`RATOM_EXTRA_JSON` 成功时厂商键平铺进请求体，非法 JSON / 非对象 / 空对象 / 保留键四类配置错误 exit 1 且 stderr 含双语指引。
   - `tests/live.rs`：仅在设置了 `RATOM_BASE_URL` 时请求真实 OpenAI 兼容端点并断言流式输出，未设置时直接跳过。

5. **诊断探针**（`tests/wait_probe.rs`，两个 `#[ignore]` 测试）：对比 `Child::wait()` 与 `try_wait` 轮询在多 runtime 并发 / 单 runtime 串行下的耗时，用来验证 §3.5「子进程等待」的结论；默认不跑，`cargo test --test wait_probe -- --ignored --nocapture` 手动执行。

6. **wasm 编译检查**：`cargo check --target wasm32-unknown-unknown --lib` 与 `examples/browser` 的 wasm check 保证传输层与内核在无 tokio 目标下可编译；浏览器内的真实网络行为属于外部环境验证，见 §11.2。
