# rice

最小化、可嵌入的 Agent Harness 库。功能与 goagent 对齐，但完全按 Rust 重新设计：没有全局状态、没有 tokio 公开类型，核心只依赖 `futures` / `serde` / `serde_json` / `async-trait` / `web-time` / `getrandom`，同一份代码可编译到 native 与 `wasm32-unknown-unknown`。

- 全局唯一的标准 `Message` 结构；内置 OpenAI 兼容 HTTP SSE 客户端（流式是唯一路径）
- 消费式 builder：`Agent::ask("…").tool(…).run().await?`
- 终局三态 `Outcome`（Answer / Suspended / Aborted），非法状态不可表示
- 13 种事件经 `on_event` 闭包发出，事件名与 goagent 逐字一致
- 工具挂起与恢复、循环钩子、运行实例控制平面 `Registry`、SubAgent 派发协议
- 设计文档见 [DESIGN.md](DESIGN.md)

## 文档

| 文档 | 内容 |
|---|---|
| [AGENTS.md](AGENTS.md) | 项目铁则：每次改动都必须执行的硬规则与验证清单 |
| [USAGE.md](USAGE.md) | Rice 使用指南：调用面、消息、模型配置、事件、终局、挂起恢复、取消、Registry、SubAgent、WASM |
| [TOOL_GUIDE.md](TOOL_GUIDE.md) | 工具开发指南：Tool 协议、返回值三态、参数校验、RunCx、取消、挂起授权、Toolbox 与自定义 ToolExecutor |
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

挂起与恢复（自定义工具返回 `ToolOutcome::Suspend`）：

```rust
let out = Agent::ask("给 alice 转 100 元").tool(TransferMoney).run().await?;
if let Outcome::Suspended { request, messages, .. } = out {
    let mut history = messages.to_vec();
    history.push(Message::tool(&request.tool_call_id, "已授权"));
    let done = Agent::resume(history).tool(TransferMoney).run().await?;
}
```

## 命令行

```bash
cargo install --path .                                  # 安装全局命令 rice
rice "当前目录下有哪些文件？"                       # 参数传入问题
echo "当前目录下有哪些文件？" | rice                # 标准输入传入问题
```

行为对齐 goagent 的 CLI：打印问题 → 流式思考与回答 → 工具执行开始/结束（结果截断到 120 字符）→ 最终答案；默认工具为 `Bash`。当前工作目录存在 `AGENTS.md` 时自动作为系统提示注入。默认连接本机 Ollama，用 `RICE_BASE_URL` / `RICE_API_KEY` / `RICE_MODEL` 覆盖端点、密钥与模型。

完整用法、输出格式、退出码与限制见 [CLI.md](CLI.md)。

## 示例

| 示例 | 说明 | 运行 |
|---|---|---|
| `examples/usage_guide.rs` | 《Rice 使用指南》配套：system、history、Bash、事件、Registry | `cargo run --example usage_guide` |
| `examples/stream.rs` | 打印完整事件流与载荷 | `cargo run --example stream -- "你好"` |
| `examples/custom_tool.rs` | 自定义工具 + 挂起授权 + 恢复 | `cargo run --example custom_tool` |
| `examples/tool_guide.rs` | 《工具开发指南》配套：自定义工具、错误、配置注入、挂起、自定义 ToolExecutor | `cargo run --example tool_guide -- --check` |
| `examples/hooks.rs` | 钩子基础示例 | `cargo run --example hooks -- "问题"` |
| `examples/hook_guide.rs` | 《钩子开发指南》配套：优先级、Append、审计、Abort/Fail、LIFO | `cargo run --example hook_guide -- --abort` |
| `examples/subagent.rs` | SubAgent 工具 + 宿主 Dispatcher 后台跑子 Agent | `cargo run --example subagent` |
| `examples/browser/` | 浏览器 wasm 示例（流式写 DOM） | 见下方 WASM 节 |

## 模块地图

| 能力 | 模块 | 说明 |
|---|---|---|
| 主循环与 builder | `agent.rs` | `Agent::ask/resume` + 24 个 builder 方法 + `Outcome` |
| 消息 | `message.rs` | `Message` / `Role` / `Part` / `ToolCall` / `ToolSpec` / `Usage` |
| 事件 | `event.rs` | `Event`（13 种）/ `StopReason`（5 种） |
| 错误 | `error.rs` | `Error` / `LlmError` / `BoxError` |
| 工具 | `tool.rs`、`tools/bash.rs` | `Tool` / `ToolOutcome` / `ToolExecutor` / `Toolbox` / `Bash` |
| 钩子 | `hook.rs` | `LoopHook`（priority 升序，Abort LIFO）/ `HookResult` |
| 挂起 | `suspend.rs` | `ExternalInputRequest::permission / ask_user` |
| 上下文 | `context.rs` | `RunCx` / `Extensions`（类型即键）/ `Cancel` |
| 控制平面 | `runtime.rs` | `Registry` / `RunHandle` / `Status` / `RunId` / `TaskId` |
| 模型协议 | `llm/` | `Llm` / `ChatRequest` / `Chunk` / `OpenAi` / `sse.rs` |
| 子代理 | `subagent.rs` | `SubAgent` / `SubAgentDispatcher` / `SubAgentRequest` / `SubAgentReceipt` |

与 goagent 的刻意差异（无全局 RuntimeManager、`on_event` 替代 EventBus、`Outcome` 三态、`ToolOutcome::Suspend` 值等）见 DESIGN.md 3.9。

## WASM

```bash
cargo check --target wasm32-unknown-unknown --lib
```

- `tools::Bash` 在 wasm 目标下不存在（浏览器无 shell），宿主自行提供工具
- `getrandom` 的 wasm 后端需要 `--cfg getrandom_backend="wasm_js"`，仓库内 `.cargo/config.toml` 已配置
- 传输层用 `fetch` + `ReadableStream` 读字节块，超时与取消走 `AbortController`
- 浏览器直连模型端点需端点允许跨域（Ollama：`OLLAMA_ORIGINS='*'`），或宿主经同源代理
- 浏览器示例：`cd examples/browser && cargo build --target wasm32-unknown-unknown --release --lib && wasm-bindgen --target web --out-dir pkg --out-name rice_browser_demo target/wasm32-unknown-unknown/release/rice_browser_demo.wasm`（或 `wasm-pack build --target web --out-dir pkg`），再在 `examples/browser` 下起静态服务器打开 `index.html`
- 浏览器内行为已在真实 Chrome（headless）验证：流式追加、连接失败/HTTP 错误/SSE error 帧/流中 abort 均正常收尾，传输层超时与取消分支可用

## 测试

```bash
cargo test
```

107 个无网络测试覆盖（103 库 + 3 CLI 单测 + 1 CLI 端到端）：内核 golden 事件序列（对齐 DESIGN.md 5.3）、流式累积与 EOF 残留事件刷新、工具错误与未注册工具文案、参数解析失败、钩子优先级/Append/Abort/Fail/LIFO、挂起时序与恢复、`max_iterations`、取消（含工具间取消）、Registry 状态机与 `by_task`、SubAgent 协议与嵌套派发、Bash 超时/进程组/流式截断/失败保留输出/工作目录、SSE 解码与 OpenAI 分片归一化（含 `echo_reasoning` 开关）、CLI 自动加载 `AGENTS.md`（端到端验证 system 消息注入）。

真实端点联调不进入默认测试：

```bash
# 设置 RICE_BASE_URL 后 tests/live.rs 才真正请求端点，未设置时直接跳过
RICE_BASE_URL=http://localhost:11434/v1 cargo test --test live

# 手动跑示例观察真实输出
cargo run --example stream -- "你好，请用一句话回答：1+1等于几"
RICE_MODEL=qwen3.5:2b cargo run --example subagent
```
