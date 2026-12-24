# rice

**追求极致速度与性能的轻量化 Agent Harness。**

单一 crate，零全局状态，极简调用面，同一份代码编译到 native 与 `wasm32-unknown-unknown`。

## 特色

**核心能力**

- 链式 builder 调用：`Agent::ask("…").tool(…).run().await?`
- 多轮 ReAct 循环：调模型 → 执行工具 → 回传结果 → 继续思考，直到答完、停下来问人或中止
- 13 种运行事件（思考/内容/工具增量、单条消息追加、工具起止、问人、用量、停止、完成…）经 `on_event` 闭包逐条发出，JSON 可直接序列化转发；事件只做事务内的动态流，不做历史通道
- 工具系统：自定义 `Tool`、内置 `Bash`（超时、输出上限、进程组、流式截断、轮询等待不依赖子进程退出事件）、显式 `Toolbox` 注册表、自定义 `ToolExecutor`
- 停下来问人：工具返回 `ToolResult::needs_input(ExternalInputRequest)`（授权 / 提问），内核就此收尾本次运行；宿主补一条 `role=tool` 消息后 `Agent::resume` 重起即可续跑
- 循环钩子 `LoopHook`：`before_llm` / `after_llm` / `abort`，按 `priority` 升序执行，收尾逆序（LIFO）
- 运行控制平面 `Registry`：`RunHandle` 状态机（Pending / Running / Completed / Failed / Cancelled）、跨任务查询与取消
- 多 Agent 只给登记表：`Registry` 让应用层自己登记、查询、取消并行实例；派发与编排不进内核
- 运行时上下文注入：`.value(v)` 写入任意值，工具/钩子/模型内按类型 `cx.get::<T>()` 取用
- 全局唯一的标准 `Message` 结构，贯穿请求、流式累积、事件快照、宿主落盘与 JS 边界
- 模型协议：OpenAI 兼容 HTTP SSE，**流式是唯一路径**；支持 `reasoning_content` 思考字段与回传开关
- 可取消：`Cancel` 令牌贯穿模型请求、工具执行与轮次之间
- 环境变量 `RICE_BASE_URL` / `RICE_API_KEY` / `RICE_MODEL` 零配置起步（默认指向本机 Ollama）
- 命令行 `rice`：流式打印思考与回答、工具执行起止、默认 `Bash` 工具，自动加载工作目录 `AGENTS.md` 作为系统提示
- 示例与开发指南配套：`examples/` 下 8 个可运行示例（含会话持久化落盘）+ 浏览器 wasm 示例

**Rust 原生 · 性能 · 轻量**

- **上下文按快照共享**：`Outcome`、`Failure` 与收尾事件里的 `messages` 是同一个 `Arc<[Message]>`，只递增引用计数；循环内累积的历史仍是 `Vec<Message>`，每轮按需重建请求（19 条消息 / 788 KB 的一次全量克隆实测 32 μs，比一次模型调用低三个数量级）
- **小体积热路径**：`Part::Image` 的 base64 数据用 `Arc<str>` 承载，复制消息只搬指针；工具流式读数边读边丢，超过 256KB 不整段进内存
- **无全局状态**：`Registry`、`Cancel`、`Extensions` 全部显式注入，多实例互不干扰，可并行跑在任意线程与运行时上
- **无 tokio 公开类型**：内核的公开 API 不出现 tokio 类型，不绑定执行器；时间与取消统一走 `web-time` 与 `AtomicBool + Waker`。内核自身依赖 `futures` / `serde` / `serde_json` / `async-trait` / `web-time` / `getrandom`；内置 HTTP 客户端与 wasm 绑定由默认开启的 `openai` feature 控制，`default-features = false` 时连同 `reqwest` 一起移出依赖图（实测 133 → 39 个 crate）
- **静态排除错误**：`Outcome` 非法状态不可表示；`run(self)` 消费实例，同一 Agent 并发运行不可能；类型即键的 `Extensions` 错配不可能
- **单一流式路径**：不维护两套模型代码，SSE 增量事件总是发出，调用方按需订阅
- **可裁剪到 WASM**：`reqwest`、`tokio`、`libc` 仅在 native 引入；wasm 目标用 `fetch` + `ReadableStream` 读字节流，`AbortController` 负责超时与取消；`Bash` 仅在 native 存在
- **单 crate 平铺重导出**：无宏、无子 crate，调用面全部在根部 `use rice::{…}`
- **失败也带上下文**：`run()` 返回 `Result<Outcome, Failure>`；`Failure` 同时带 `Error` 与中断那一刻的 `messages`，`impl From<Failure> for Error` 让 `?` 的常见写法照旧编译
- **能力可裁剪**：`openai`（HTTP 客户端与 wasm 绑定）、`control`（`Registry` / `RunHandle` 控制平面）两个 feature，默认全开；`--no-default-features` 只剩纯循环内核，依赖 133 → 39 个 crate
- **边界都有上限**：SSE 单行 1 MiB、HTTP 错误体 4 KiB、工具输出 256 KiB，超限即中止解码或边读边丢并计数，不会把无界流读进内存
- **文档到字段级**：`#![warn(missing_docs)]` 常开，公开类型、枚举变体与结构体字段全部有文档

## 文档

| 文档 | 内容 |
|---|---|
| [AGENTS.md](AGENTS.md) | 项目铁则：每次改动都必须执行的硬规则与验证清单 |
| [USAGE.md](USAGE.md) | Rice 使用指南：调用面、消息、模型配置、事件、终局、问人与重起、取消、Registry、多 Agent、WASM |
| [TOOL_GUIDE.md](TOOL_GUIDE.md) | 工具开发指南：Tool 协议、返回值三种配料、参数校验、RunCx、取消、授权请求、Toolbox 与自定义 ToolExecutor |
| [HOOK_GUIDE.md](HOOK_GUIDE.md) | 钩子开发指南：执行顺序、HookResult 四态、AbortReason、LIFO 收尾、典型模式与测试 |
| [CLI.md](CLI.md) | 命令行使用说明：安装、用法、环境变量、输出格式、退出码与限制 |
| [DESIGN.md](DESIGN.md) | 设计文档：定位与原则、调用面、功能对照、公共类型、内核循环与事件基线、协议层、WASM 约束、模块结构、测试结构与设计决策 |

## 快速开始

要求 Rust 1.88 及以上（`rust-version = "1.88"`：`reqwest → url → icu_*` 的传递依赖决定的实测下限）。

```toml
[dependencies]
rice = { path = "../rice" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] } # 仅宿主自己的 main 需要
```

```rust
use rice::{Agent, Bash, Outcome};

#[tokio::main]
async fn main() -> Result<(), rice::Error> {
    let out = Agent::ask("当前目录下有哪些文件？")
        .tool(Bash::new())
        .run()
        .await?;
    if let Outcome::Answer { text, .. } = out {
        println!("{text}");
    }
    Ok(())
}
```

默认配置：端点 `http://localhost:11434/v1`（本机 Ollama）、模型 `minicpm-v4.6:latest`、密钥 `ollama`、温度 `0.7`、单次请求超时 `600s`、最大思考轮数 `30`、`enable_thinking` 开启、`reasoning_content` 回传开启（严格 OpenAI 端点用 `.echo_reasoning(false)` 关闭）。环境变量 `RICE_BASE_URL` / `RICE_API_KEY` / `RICE_MODEL` 覆盖默认值，builder 方法优先级最高。

流式与事件：

```rust
use rice::{Agent, Bash, Event};

let out = Agent::ask("列一下当前目录")
    .tool(Bash::new())
    .on_event(|event| match event {
        Event::ContentDelta(delta) => print!("{delta}"),
        Event::ToolExecStart { name, args, .. } => println!("\n[工具] {name} {args}"),
        _ => {}
    })
    .run()
    .await?;
```

停下来问人（自定义工具返回 `ToolResult::needs_input`）：

```rust
let mut out = Agent::ask("给 alice 转 100 元").tool(TransferMoney).run().await?;
while let Some(request) = out.request().cloned() {
    let reply = ExternalReply::approve();              // 取消 / 拒绝用 deny(reason)
    let mut history = out.messages().to_vec();
    history.push(Message::tool(&request.tool_call_id, reply.as_tool_text()));
    out = Agent::resume(history).tool(TransferMoney).run().await?;
}
```

内核不保留任何挂起状态：本次运行在工具要求人回答时就结束了，宿主补一条 `role=tool` 消息再重起一次即可。

## 命令行

```bash
cargo install --path .                                  # 安装全局命令 rice
rice "当前目录下有哪些文件？"                           # 参数传入问题
echo "当前目录下有哪些文件？" | rice                    # 标准输入传入问题
```

打印问题 → 流式思考与回答 → 工具执行开始/结束（结果截断到 120 字符）→ 最终答案；默认工具为 `Bash`。当前工作目录存在 `AGENTS.md` 时自动作为系统提示注入。默认连接本机 Ollama，用 `RICE_BASE_URL` / `RICE_API_KEY` / `RICE_MODEL` 覆盖端点、密钥与模型。

完整用法、输出格式、退出码与限制见 [CLI.md](CLI.md)。

## 示例

| 示例 | 说明 | 运行 |
|---|---|---|
| `examples/usage_guide.rs` | 《Rice 使用指南》配套：system、history、Bash、事件、Registry | `cargo run --example usage_guide` |
| `examples/stream.rs` | 打印完整事件流与载荷 | `cargo run --example stream -- "你好"` |
| `examples/custom_tool.rs` | 自定义工具 + 授权请求 + 重起 | `cargo run --example custom_tool` |
| `examples/tool_guide.rs` | 《工具开发指南》配套：自定义工具、错误、配置注入、问人、自定义 ToolExecutor | `cargo run --example tool_guide -- --check` |
| `examples/hooks.rs` | 钩子基础示例 | `cargo run --example hooks -- "问题"` |
| `examples/hook_guide.rs` | 《钩子开发指南》配套：优先级、Append、审计、Abort/Fail、LIFO | `cargo run --example hook_guide -- --abort` |
| `examples/session.rs` | 会话持久化：订阅 `MessageAppended` 逐条落 JSONL，下次从文件重放恢复上下文 | `cargo run --example session -- /tmp/chat.jsonl 你好` |
| `examples/browser/` | 浏览器 wasm 示例（流式写 DOM） | 见下方 WASM 节 |

## 模块地图

| 能力 | 模块 | 说明 |
|---|---|---|
| 主循环与 builder | `agent.rs` | `Agent::ask/resume` + 23 个 builder 方法 + `Outcome` |
| 消息 | `message.rs` | `Message` / `Role` / `Part` / `ToolCall` / `ToolSpec` / `Usage` |
| 事件 | `event.rs` | `Event`（14 种）/ `StopReason`（5 种） |
| 错误 | `error.rs` | `Error` / `Failure`（错误 + 中断时的上下文）/ `LlmError` / `BoxError` |
| 工具 | `tool.rs`、`tools/` | `Tool` / `ToolResult{text,images,request}` / `ToolExecutor` / `Toolbox` / `Bash`；`tools` feature 下提供 `Toolkit` + `Preset`、六个文件工具（`ls`/`read`/`grep`/`glob`/`write`/`edit`，`read` 支持读图）、任务两工具（`task_write`/`task_list`）与 `ask_user`（要人回答）；`tools::error` / `hash` / `state` / `path` 与 `task` 跨平台 |
| 钩子 | `hook.rs` | `LoopHook`（priority 升序，Abort LIFO）/ `HookResult` |
| 外问 | `input.rs` | `ExternalInputRequest` / `ExternalReply`（授权与提问共用两张单据） |
| 上下文 | `context.rs` | `RunCx` / `Extensions`（类型即键）/ `Cancel` |
| 控制平面 | `runtime.rs` | `Registry` / `RunHandle` / `Status` / `RunId` |
| 模型协议 | `llm/` | `Llm` / `ChatRequest` / `Chunk` / `OpenAi` / `sse.rs` |
| 技能 | `skill.rs` | `SkillRegistry` / `SkillDoc` / `SkillSummary` / `SkillTool` |

## WASM

```bash
cargo check --target wasm32-unknown-unknown --lib
```

- `tools::Bash` 在 wasm 目标下不存在（浏览器无 shell），宿主自行提供工具；`tools` 模块整体保留（`tools::error` / `hash` / `state` / `path` 与 `task` 跨平台可用），仅 `Bash` 与 `file`/`ask_user`/`toolkit` 按目标 cfg 排除；`tools` feature 下的 `limits`/`memory` 可编译但文件类工具 native-only
- `getrandom` 的 wasm 后端需要 `--cfg getrandom_backend="wasm_js"`，仓库内 `.cargo/config.toml` 已配置
- 传输层用 `fetch` + `ReadableStream` 读字节块，超时与取消走 `AbortController`
- 浏览器直连模型端点需端点允许跨域（Ollama：`OLLAMA_ORIGINS='*'`），或宿主经同源代理
- 浏览器示例：`cd examples/browser && cargo build --target wasm32-unknown-unknown --release --lib && wasm-bindgen --target web --out-dir pkg --out-name rice_browser_demo target/wasm32-unknown-unknown/release/rice_browser_demo.wasm`（或 `wasm-pack build --target web --out-dir pkg`），再在 `examples/browser` 下起静态服务器打开 `index.html`
- 浏览器内行为已在真实 Chrome（headless）验证：流式追加、连接失败/HTTP 错误/SSE error 帧/流中 abort 均正常收尾，传输层超时与取消分支可用

## 测试

```bash
cargo test                      # 默认特性（内核 + Bash + 控制平面）
cargo test --features tools     # 追加参考工具集（文件/任务/提问工具、Toolkit、读图）测试
```

默认特性 164 个测试（164 库 + 3 CLI 单测 + 1 CLI 端到端 + 1 文档 + 1 live 跳过占位 + 2 live 多 Agent 跳过占位 + 1 会话持久化；`--all-features` 下库测试 247 个），默认不触网：内核 golden 事件序列、流式累积与 EOF 残留事件刷新、工具错误与未注册工具文案、参数解析失败、钩子优先级/Append/Abort/Fail/LIFO、问人收尾与补答复重起、`max_iterations`、取消（含工具间取消）、Registry 状态机、`skill` 取用/截断/缺失提示、Bash 超时收尾两条分支（有输出带标记 / 无输出给引导）/进程组/流式截断/失败保留输出/工作目录、SSE 解码与 OpenAI 分片归一化（含 `echo_reasoning` 开关）、会话前缀校验与「system 不入会话」、工具索引越界转协议错误、`resume` 带图片另起 user 消息、等待者 drop 摘除 waker、tool 配对规范化、空 content 线格式补空串、CLI 自动加载 `AGENTS.md`（端到端验证 system 消息注入）；`tools` feature 覆盖六个文件工具（正常 / 参数非法 / 越界 / 二进制或设备文件 / 受保护路径 / 读前写三态 / 读图压缩与回退 / 分页截断）、任务类（全量替换摘要回执 / 空清单清空 / 非法字段引导 / `task_list` 快照 / 未注入降级）、`ask_user`（id 补齐与去重 / `header` 截断 / 字符串选项归一化 / 1–3 题与 2–3 选项校验）、`bash` 新参数与超时/取消模板、`Toolkit` 三档预设注册与字符预算、内核图片通道与提前退出 flush、超限头尾截断、panic 兜底与只读并发批次。

真实端点联调不进入默认测试：

```bash
# 设置 RICE_BASE_URL 后才真正请求端点，未设置时三个 live 测试各自直接跳过
RICE_BASE_URL=http://localhost:11434/v1 cargo test --test live

# 多 Agent 登记表 / 问人后重起 / 取消：真实工具调用与真实模型决策
RICE_BASE_URL=http://localhost:11434/v1 RICE_MODEL=minicpm-v4.6:latest \
  cargo test --features tools --test live_multi_agent -- --nocapture --test-threads=1

# 手动跑示例观察真实输出
cargo run --example stream -- "你好，请用一句话回答：1+1等于几"
RICE_MODEL=qwen3.5:2b cargo run --example usage_guide
```
