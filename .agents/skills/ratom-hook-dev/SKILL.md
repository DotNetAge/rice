---
name: ratom-hook-dev
description: >
  为 ratom 编写循环钩子：实现 LoopHook、BeforeLLM / AfterLLM 注入与审计、
  选择 HookResult（Continue / Append / Abort / Fail）、理解 priority 升序与 abort LIFO 收尾、
  AbortReason 三类原因。当要新增或修改 ratom 钩子、做提醒注入、审计统计、策略中止、
  预算保护或清理收尾，以及排查钩子未生效、顺序错误、中止语义时使用；触发词：
  LoopHook、BeforeLLM、AfterLLM、HookResult、AbortReason、钩子、LIFO、ratom hook。
metadata:
  name_zh: Ratom 钩子开发
  version: "1.0.0"
  author: Ray
---

# Ratom 钩子开发指南

`LoopHook` 在每轮模型调用前后插入异步逻辑，可追加消息、中止循环或报错，并在错误/中止/轮数耗尽时按 LIFO 收尾。完整说明与实测输出见 [references/hook-guide.md](references/hook-guide.md)。

## 何时使用

- 在请求前注入提醒、规则或补充上下文
- 审计每轮模型输出、统计轮次与工具调用
- 按策略主动中止循环，或以错误终止循环
- 在异常收尾时按 LIFO 顺序清理资源

工具实现用 `ratom-tool-dev` 技能；库整体使用、事件与「停下来问人」用 `ratom-usage` 技能。

## 核心决策路由

### 1. 能力边界

钩子能做：追加消息（`Append`）、观察输入输出、主动中止（`Abort`）、以错误结束（`Fail`）、收尾清理（`abort`）。

钩子不能做：修改/删除/重排已有消息、改写本轮模型文本或工具结果、修改工具列表、停下来等外部输入（只有工具返回 `ToolResult::needs_input` 才可能发生）、在正常 `Answer` 或 `Stopped` 路径触发 `abort`。

### 2. 执行时序

```text
每轮 iteration（从 0 开始）:
    检查取消
    BeforeLLM 钩子（priority 升序，稳定排序）:
        Continue → 下一个
        Append(msgs) → 立即追加到 messages 末尾，后续钩子与本轮请求可见
        Abort(reason) / Fail(err) → 跳过同阶段剩余钩子，结束循环
    模型调用（流式）→ token_usage 事件 → assistant 消息写入 messages
    AfterLLM 钩子（priority 升序）:
        语义同上；此时 messages 已含本轮 assistant 输出，尚无工具结果
    无 tool_calls → final_answer → complete → stop(finished) → Outcome::Answer
    有 tool_calls → stop(tool_loop) → 串行执行工具 → loop_end
```

- `priority()` 默认 `0`，数值越小越先执行；同优先级保持注册顺序。
- `abort` 按与 priority 相反顺序（LIFO）执行，且对全部已注册钩子执行，包括本轮尚未运行 `before_llm` 的钩子。
- 只有三类路径调用 `abort`：错误（模型错误、取消、钩子 `Fail`）、钩子 `Abort`、达到 `max_iterations`。正常 `Answer` 与 `Stopped` 直接返回，不调用 `abort`。
- 收尾事件顺序：`complete` 事件 → `abort` 钩子（LIFO，无事件）→ `stop` 事件。

### 3. HookResult 四态

| 变体 | 语义 | 最终结果 |
|---|---|---|
| `Continue` | 继续 | 正常进入下一步 |
| `Append(Vec<Message>)` | 向 `messages` 末尾追加后继续 | 消息进入上下文 |
| `Abort(String)` | 立即结束，视为正常终局 | `Ok(Outcome::Stopped { reason: HookAbort, detail: Some(reason), .. })`；事件 `complete` + `stop(hook_abort)` |
| `Fail(BoxError)` | 以错误结束 | `Err(Error::HookFailed(e.to_string()))`；事件 `complete` + `stop(error)` |

`Abort` 与 `Fail` 的区别：`Abort` 是预期内策略终止，调用方拿到 `Ok` 与 `reason`；`Fail` 是钩子自身出错，调用方拿到 `Err`。两者都跳过同阶段剩余钩子并触发全部钩子的 `abort`。

在 `BeforeLLM` 返回 `Abort` 或 `Fail` 时，本轮不调用模型，不发 `thinking_done` 与 `token_usage`，只发 `complete` 与 `stop`。

### 4. AbortReason

| 变体 | 触发 | 字符串内容 |
|---|---|---|
| `Error(String)` | 模型错误、取消、钩子 `Fail`、其他错误 | 错误 Display，如 `模型请求超时`、`运行已取消`、`钩子执行失败: <原因>` |
| `HookAbort(String)` | 钩子返回 `Abort(reason)` | 原始 `reason` |
| `MaxIterations` | 跑满 `max_iterations` 仍无最终答案 | 无字符串 |

取消触发收尾时 `abort` 收到 `AbortReason::Error("运行已取消")`；`max_iterations` 耗尽时收到 `AbortReason::MaxIterations` 且 `run()` 返回 `Error::MaxIterations`。

### 5. Trait 与入参

```rust
#[async_trait]
pub trait LoopHook: Send + Sync {
    fn priority(&self) -> i32 { 0 }

    async fn before_llm(&self, cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
        HookResult::Continue
    }

    async fn after_llm(&self, cx: &RunCx, input: &AfterLlm<'_>) -> HookResult {
        HookResult::Continue
    }

    async fn abort(&self, cx: &RunCx, reason: AbortReason) {}
}
```

- `BeforeLlm`：`iteration: usize`、`messages: &[Message]`（当前完整上下文）、`tools: &[ToolSpec]`（本轮工具定义）。
- `AfterLlm`：`iteration`、`content: &str`（仅工具调用时为空串）、`reasoning: &str`（无则 `""`）、`finish_reason: &str`、`tool_calls: &[ToolCall]`。
- `RunCx`：`get::<T>()`（读取 `.value()` 注入值）、`run_id()`、`is_cancelled()`、`cancelled().await`。
- 钩子以 `&self` 跨轮复用；状态用 `Arc<AtomicUsize>`、`Arc<Mutex<_>>`，不使用 `&mut self`。

### 6. 最小钩子模板

```rust
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use async_trait::async_trait;
use ratom::{
    AbortReason, AfterLlm, BeforeLlm, HookResult, LoopHook, Message, RunCx,
};

struct ReminderHook {
    appended: Arc<AtomicUsize>,
}

#[async_trait]
impl LoopHook for ReminderHook {
    fn priority(&self) -> i32 { 0 }

    async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
        if input.iteration == 0 {
            self.appended.fetch_add(1, Ordering::Relaxed);
            return HookResult::Append(vec![Message::user("请在回答末尾加上 [已检查]")]);
        }
        HookResult::Continue
    }

    async fn abort(&self, _cx: &RunCx, reason: AbortReason) {
        println!("abort: {reason:?}");
    }
}

struct AuditHook {
    after_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl LoopHook for AuditHook {
    fn priority(&self) -> i32 { 10 }

    async fn after_llm(&self, _cx: &RunCx, input: &AfterLlm<'_>) -> HookResult {
        self.after_calls.fetch_add(1, Ordering::Relaxed);
        println!(
            "第 {} 轮：正文 {} 字，思考 {} 字，finish_reason={}，工具调用 {} 个",
            input.iteration,
            input.content.chars().count(),
            input.reasoning.chars().count(),
            input.finish_reason,
            input.tool_calls.len()
        );
        HookResult::Continue
    }
}

let out = Agent::ask(question)
    .hook(ReminderHook { appended: appended.clone() })
    .hook(AuditHook { after_calls: after_calls.clone() })
    .run()
    .await;
```

### 7. Append 的细节

- `BeforeLLM` 追加：立即进入 `messages`，同阶段后续钩子、本轮模型请求、终局 `Complete` 都可见；消息保留在上下文中，后续每轮重发。
- `AfterLLM` 追加：
  - 本轮无工具调用：循环立即以 `Answer` 结束，追加消息进入 `messages` 与 `complete`，不会发送给模型。
  - 本轮有工具调用：追加消息位于 assistant 消息与后续工具结果消息之间；严格校验 `tool_call` 与 `tool` 相邻顺序的端点可能拒绝。工具轮需要追加时改在下一轮 `BeforeLLM` 追加。
- 用 `iteration == 0` 或状态标记控制只追加一次；每轮无条件追加会持续膨胀上下文。

### 8. 典型模式

审计与指标：

```rust
struct Metrics {
    rounds: AtomicUsize,
    tool_calls: AtomicUsize,
}

#[async_trait]
impl LoopHook for Metrics {
    async fn after_llm(&self, _cx: &RunCx, input: &AfterLlm<'_>) -> HookResult {
        self.rounds.fetch_add(1, Ordering::Relaxed);
        self.tool_calls.fetch_add(input.tool_calls.len(), Ordering::Relaxed);
        HookResult::Continue
    }
}
```

策略中止（请求前拦截，不调用模型）：

```rust
async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
    if input.messages.iter().any(|m| m.text().contains("触发禁用词")) {
        return HookResult::Abort("命中禁用词策略".into());
    }
    HookResult::Continue
}
```

轮数/预算保护：硬上限用 `.max_iterations(n)`；自定义条件在 `BeforeLLM` 按 `iteration` 返回 `Abort`。`AfterLlm` 没有 token 用量字段，按 token 预算控制时在 `on_event` 中监听 `Event::TokenUsage` 累计到共享状态，再由下一轮 `BeforeLLM` 读取并中止。

LIFO 资源清理：在 `BeforeLLM` 登记资源，在 `abort` 逆序释放；正常 `Answer` 与 `Stopped` 不调用 `abort`，全路径清理同时配合 `Event::Complete` 或宿主 `Drop` 守卫。

## 参考与验证

- 完整时序、三钩子示例与实测输出、典型模式与测试：`references/hook-guide.md`
- 项目示例：`examples/hook_guide.rs`（`--abort`、`--fail` 无需模型端点）、`examples/hooks.rs`
- 改动后验证：

```bash
cargo run --example hook_guide -- --abort
cargo run --example hook_guide -- --fail
cargo run --example hook_guide -- "用一句话介绍 Rust"
cargo test
```

`--abort` 观察 `abort` 收尾顺序为 priority 降序（LIFO）；`--fail` 观察 `运行错误: 钩子执行失败: ...` 与 `AbortReason::Error(...)`。

## 纪律边界

- 禁止在钩子中改写、删除、重排已有消息；只允许 `Append`。
- 禁止把 `AfterLLM` 的 `Append` 当作会发送给模型的注入，除非本轮确有工具调用且端点接受插入位置。
- 禁止依赖 `abort` 处理正常完成或问人路径的资源释放。
- 禁止在 `BeforeLLM` 无条件重复追加消息。
- 禁止在钩子中 panic；外部错误用 `HookResult::Fail` 返回。
- 禁止在钩子中执行长时间阻塞操作或递归调用同一个 `Agent`。
- 禁止混淆 `Abort`（正常终局）与 `Fail`（错误终局）。

### 失败模式（现象 → 原因 → 动作）

| 现象 | 原因 | 动作 |
|---|---|---|
| 钩子顺序不对 | `priority` 数值理解反了或同优先级依赖注册顺序 | 数值越小越先；同优先级保持注册顺序；用日志确认 |
| `abort` 没被调用 | 终局是 `Answer` 或 `Stopped` | 改用 `Event::Complete` 或宿主侧清理覆盖全路径 |
| 提醒没进模型请求 | 在 `AfterLLM` 追加且本轮无工具调用 | 改在 `BeforeLLM` 追加 |
| 端点报 tool 消息顺序错误 | `AfterLLM` 在工具轮追加了消息 | 移除该追加，改到下一轮 `BeforeLLM` 或 `System` 注入 |
| 调用方拿不到 `Err` | 使用了 `Abort` | 需要错误终局时改用 `HookResult::Fail` |
| 钩子中止后模型仍被调用 | 中止发生在 `AfterLLM` 或未返回 `Abort` | 在 `BeforeLLM` 返回 `Abort` 可跳过模型调用 |
| 上下文逐轮膨胀 | `BeforeLLM` 每轮无条件 `Append` | 用 `iteration == 0` 或状态标记只追加一次 |
