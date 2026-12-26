---
updated: 2026-12-26
---
## 目录

- 一、钩子能做什么、不能做什么 [L36-L55]
- 二、执行模型 [L56-L105]
  - 2.1 注册与排序 [L58-L63]
  - 2.2 每轮时序 [L64-L87]
  - 2.3 收尾与 LIFO [L88-L105]
- 三、Trait 与入参 [L106-L152]
  - 3.1 `BeforeLlm` [L125-L132]
  - 3.2 `AfterLlm` [L133-L142]
  - 3.3 `RunCx` [L143-L152]
- 四、`HookResult` 四态 [L153-L186]
  - 4.1 `Append` 的细节 [L162-L169]
  - 4.2 `Abort` 与 `Fail` 的区别 [L170-L176]
  - 4.3 `AbortReason` [L177-L186]
- 五、完整示例 [L187-L419]
  - 5.1 运行与实测输出 [L362-L419]
- 六、典型模式 [L420-L501]
  - 6.1 每轮注入规则（只注入一次） [L422-L434]
  - 6.2 审计与指标 [L435-L458]
  - 6.3 按策略中止 [L459-L471]
  - 6.4 轮数/预算保护 [L472-L486]
  - 6.5 LIFO 资源清理 [L487-L501]
- 七、与事件的分工 [L502-L513]
- 八、注意事项 [L514-L528]
- 九、测试钩子 [L529-L549]
# 钩子开发指南

说明 `LoopHook` 的执行时机、顺序、四种返回值语义、`AbortReason` 与收尾规则，并给出完整可运行示例与常见模式。

相关文档（均在 ratom 仓库内）：`docs/USAGE.md`（库使用）、`docs/TOOL_GUIDE.md`（工具开发）、`docs/DESIGN.md`（设计）。

## 一、钩子能做什么、不能做什么

`LoopHook` 在每轮「模型调用前」和「模型返回后」插入自定义异步逻辑，并可向上下文追加消息、中止循环或以错误终止循环。

能做：

- 在请求前追加提醒、约束、上下文（`BeforeLLM` + `HookResult::Append`）；
- 观察每轮输入与输出，做审计、指标统计、日志（`BeforeLLM` / `AfterLLM`）；
- 按策略主动中止循环，返回正常终局 `Outcome::Stopped { reason: HookAbort, .. }`（`HookResult::Abort`）；
- 以错误终止循环，返回 `Err(Error::HookFailed)`（`HookResult::Fail`）；
- 在错误 / 钩子中止 / 轮数耗尽收尾时按 LIFO 顺序做清理（`abort`）。

不能做：

- 修改或删除已有消息、重排消息；只能向尾部追加；
- 改写模型本轮输出文本或工具结果（`HookResult` 没有 Replace 变体）；
- 修改本轮工具定义列表（`BeforeLlm.tools` 是只读切片）；
- 停下来等外部输入（只有工具返回 `ToolResult::needs_input` 才可能发生）；
- 在正常 `Answer` 或 `Stopped` 路径上触发 `abort` 回调（见第四节）。

## 二、执行模型

### 2.1 注册与排序

- `.hook(h)` 可重复调用；`run()` 时按 `priority()` 稳定升序排序（数值越小越先执行，同优先级保持注册顺序）。
- `priority()` 默认返回 `0`。
- `before_llm` 与 `after_llm` 按排序后的顺序依次调用；每个钩子的这两个方法与 `abort` 都有默认实现（默认 `Continue` / 空操作），只需实现关心的部分。

### 2.2 每轮时序

```text
for iteration in 0..max_iterations:
    检查取消
    BeforeLLM 钩子（priority 升序）:
        Continue → 下一个钩子
        Append(msgs) → 立即追加到 messages 末尾，后续钩子与本轮请求可见
        Abort(reason) → 记录原因，跳过同阶段剩余钩子，结束循环
        Fail(err) → 记录 HookFailed，跳过同阶段剩余钩子，结束循环
    调用模型（流式）→ TokenUsage 事件 → MessageAppended → assistant 消息写入 messages
    AfterLLM 钩子（priority 升序）:
        Continue / Append / Abort / Fail，语义同上
    若 assistant 没有 tool_calls:
        FinalAnswer → Complete → Stop(Finished) → 返回 Outcome::Answer
    否则:
        Stop(ToolLoop) → 串行执行工具 → LoopEnd
```

- `iteration` 从 `0` 开始，每轮递增。
- `BeforeLLM` 收到的 `messages` 是当前完整上下文（含 `system`、历史、问题以及此前钩子追加的消息）；`tools` 是本轮发给模型的工具定义。
- `AfterLLM` 在 assistant 消息写入 `messages` 之后、工具执行之前调用；此时 `messages` 已包含本轮模型输出，但还没有工具结果。
- 任一阶段某个钩子返回 `Abort` 或 `Fail`，同一阶段排在后面的钩子不再执行，直接进入收尾。

### 2.3 收尾与 LIFO

只有三类路径会执行 `abort` 回调：

1. 循环因错误结束：模型错误、取消、钩子 `Fail`；
2. 钩子返回 `Abort`；
3. 达到最大思考轮数 `max_iterations`。

`abort` 按与 `priority` 相反的顺序执行（LIFO），且对**全部已注册钩子**执行，包括本轮尚未执行到 `before_llm` 的钩子。`abort` 的返回值是 `()`，不能改变终局。

正常 `Outcome::Answer` 与 `Outcome::Stopped` 直接返回，不调用任何钩子的 `abort`。如果需要在所有路径上释放资源，请使用事件 `Complete` / `Stop` 或运行结束后的宿主代码，不要只依赖 `abort`。

事件与钩子的相对顺序（收尾阶段）：

```text
Complete 事件 → abort 钩子（LIFO）→ Stop 事件
```

## 三、Trait 与入参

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

### 3.1 `BeforeLlm`

| 字段 | 类型 | 含义 |
|---|---|---|
| `iteration` | `usize` | 当前轮次，从 0 开始 |
| `messages` | `&[Message]` | 即将发送给模型的完整消息序列 |
| `tools` | `&[ToolSpec]` | 本轮工具定义（无工具时为空切片） |

### 3.2 `AfterLlm`

| 字段 | 类型 | 含义 |
|---|---|---|
| `iteration` | `usize` | 当前轮次 |
| `content` | `&str` | 本轮 assistant 消息的文本（仅工具调用时为空字符串） |
| `reasoning` | `&str` | 本轮思考内容；没有时为 `""` |
| `finish_reason` | `&str` | 流尾的 `finish_reason`；自定义 `Llm` 未产出 `Chunk::Done` 时为空字符串 |
| `tool_calls` | `&[ToolCall]` | 本轮模型发起的工具调用 |

### 3.3 `RunCx`

钩子可通过 `cx` 读取：

- `cx.get::<T>()`：宿主通过 `.value(v)` 注入的值（按类型为键）；
- `cx.run_id()`；
- `cx.is_cancelled()`、`cx.cancelled().await`。

钩子实例在整个运行期间复用（`&self`），需要跨轮累计状态时使用 `Arc<AtomicUsize>`、`Arc<Mutex<_>>` 等内部可变性，不能依赖 `&mut self`。

## 四、`HookResult` 四态

| 变体 | 语义 | 适用位置 | 最终结果 |
|---|---|---|---|
| `Continue` | 继续执行 | 两处 | 正常进入下一步 |
| `Append(Vec<Message>)` | 向 `messages` 末尾追加消息后继续 | 两处 | 消息进入上下文；本轮/后续轮次可见 |
| `Abort(String)` | 立即结束循环，视为正常结束 | 两处 | `Ok(Outcome::Stopped { reason: HookAbort, detail: Some(reason), .. })`；`Stop(HookAbort)` |
| `Fail(BoxError)` | 以错误结束循环 | 两处 | `Err(Error::HookFailed(e.to_string()))`；`Stop(Error)` |

### 4.1 `Append` 的细节

- `BeforeLLM` 中追加：消息立即进入 `messages`，同一阶段排在后面的钩子、本轮发给模型的请求、本轮后续快照都能看到。追加的消息会留在上下文里，在后续每一轮重新发送。
- `AfterLLM` 中追加：消息追加在本轮 assistant 消息之后。
  - 若本轮没有工具调用，循环随即以 `Answer` 结束，追加的消息进入 `messages` 与 `Complete` 事件，但不会再发送给模型。
  - 若本轮有工具调用，追加的消息位于 assistant 消息与后续工具结果消息之间；某些严格校验 `tool_call` 与 `tool` 消息相邻顺序的端点可能拒绝这种序列。需要在工具轮追加内容时，优先在下一轮的 `BeforeLLM` 追加，或仅在无工具调用的轮次追加。
- 不要每轮无条件追加提醒，否则上下文会持续膨胀；用 `iteration == 0` 或状态标记控制只追加一次。

### 4.2 `Abort` 与 `Fail` 的区别

- `Abort` 是“策略性正常结束”：调用方拿到 `Ok(Outcome::Stopped { reason: HookAbort, .. })`，可以读取 `detail`（钩子给的理由）与 `messages`；事件为 `Complete` + `Stop(HookAbort)`。适合“内容不合规”“超过策略限制”“用户主动停止”等预期内终止。
- `Fail` 是“钩子自身出错”：调用方拿到 `Err(Error::HookFailed(msg))`，事件为 `Complete` + `Stop(Error)`；`abort` 钩子收到的原因是 `AbortReason::Error("钩子执行失败: <msg>")`。适合审计后端不可用、必要的上下文加载失败等异常情况。
- 两者都会跳过同阶段剩余钩子，并触发全部钩子的 `abort`（LIFO）。
- 在 `BeforeLLM` 返回 `Abort` 或 `Fail` 时，本轮不会调用模型，也不会发 `ThinkingDone`、`TokenUsage` 事件；只发 `Complete` 与 `Stop`。

### 4.3 `AbortReason`

| 变体 | 触发条件 | `String` 内容 |
|---|---|---|
| `AbortReason::Error(String)` | 模型错误、取消、钩子 `Fail`、其他 `Error` | 错误的 Display 文本，如 `模型请求超时`、`运行已取消`、`钩子执行失败: <原因>` |
| `AbortReason::HookAbort(String)` | 钩子返回 `HookResult::Abort(reason)` | 钩子给出的原始 `reason` |
| `AbortReason::MaxIterations` | 跑满 `max_iterations` 轮仍未得到最终答案 | 无字符串 |

取消触发收尾时 `abort` 钩子同样会被调用，原因为 `AbortReason::Error("运行已取消")`。

## 五、完整示例

下面是一份完整可运行程序：三个钩子 priority 分别为 `-10`、`0`、`10`，`Mode` 控制正常 / 中止 / 失败三种运行方式：

```rust
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use ratom::{
    AbortReason, AfterLlm, Agent, BeforeLlm, Error, HookResult, LoopHook, Message, Outcome, RunCx,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Abort,
    Fail,
}

/// priority = -10：最先执行 BeforeLLM；中止/失败时由它触发。
struct PolicyHook {
    mode: Mode,
}

#[async_trait]
impl LoopHook for PolicyHook {
    fn priority(&self) -> i32 {
        -10
    }

    async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
        println!(
            "[策略钩子] BeforeLLM 第 {} 轮（priority=-10，最先执行）",
            input.iteration
        );
        match self.mode {
            Mode::Abort => HookResult::Abort("策略演示：主动中止".into()),
            Mode::Fail => HookResult::Fail(std::io::Error::other("策略演示：钩子失败").into()),
            Mode::Normal => HookResult::Continue,
        }
    }

    async fn abort(&self, _cx: &RunCx, reason: AbortReason) {
        println!("[策略钩子] abort 收尾: {reason:?}");
    }
}

/// priority = 0：第 0 轮 BeforeLLM 追加一条提醒消息。
struct ReminderHook {
    appended: Arc<AtomicUsize>,
}

#[async_trait]
impl LoopHook for ReminderHook {
    fn priority(&self) -> i32 {
        0
    }

    async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
        if input.iteration == 0 {
            self.appended.fetch_add(1, Ordering::Relaxed);
            println!("[提醒钩子] 第 0 轮追加提醒消息");
            return HookResult::Append(vec![Message::user("请在回答末尾加上 [已检查]")]);
        }
        HookResult::Continue
    }

    async fn abort(&self, _cx: &RunCx, reason: AbortReason) {
        println!("[提醒钩子] abort 收尾: {reason:?}");
    }
}

/// priority = 10：最后执行 BeforeLLM，审计每轮模型输出。
struct AuditHook {
    after_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl LoopHook for AuditHook {
    fn priority(&self) -> i32 {
        10
    }

    async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
        println!(
            "[审计钩子] BeforeLLM 第 {} 轮：消息 {} 条，工具 {} 个",
            input.iteration,
            input.messages.len(),
            input.tools.len()
        );
        HookResult::Continue
    }

    async fn after_llm(&self, _cx: &RunCx, input: &AfterLlm<'_>) -> HookResult {
        self.after_calls.fetch_add(1, Ordering::Relaxed);
        println!(
            "[审计钩子] AfterLLM 第 {} 轮：正文 {} 字，思考 {} 字，finish_reason={}，工具调用 {} 个",
            input.iteration,
            input.content.chars().count(),
            input.reasoning.chars().count(),
            input.finish_reason,
            input.tool_calls.len()
        );
        HookResult::Continue
    }

    async fn abort(&self, _cx: &RunCx, reason: AbortReason) {
        println!("[审计钩子] abort 收尾: {reason:?}");
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut mode = Mode::Normal;
    let mut words = Vec::new();
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--abort" => mode = Mode::Abort,
            "--fail" => mode = Mode::Fail,
            _ => words.push(arg),
        }
    }
    let question = if words.is_empty() {
        "用一句话介绍 Rust".to_string()
    } else {
        words.join(" ")
    };

    let appended = Arc::new(AtomicUsize::new(0));
    let after_calls = Arc::new(AtomicUsize::new(0));

    let result = Agent::ask(question)
        .hook(PolicyHook { mode })
        .hook(ReminderHook {
            appended: appended.clone(),
        })
        .hook(AuditHook {
            after_calls: after_calls.clone(),
        })
        .run()
        .await;

    match result {
        Ok(out) => {
            println!("终局: {:?}", out.stop());
            match out {
                Outcome::Answer { text, .. } => println!("回答: {text}"),
                Outcome::Stopped {
                    request, detail, ..
                } => match (request, detail) {
                    (Some(req), _) => println!("需要回答: {req:?}"),
                    (None, Some(reason)) => println!("中止原因: {reason}"),
                    (None, None) => println!("已停止"),
                },
            }
        }
        Err(e) => {
            println!("运行错误: {e}");
            if let Error::HookFailed(msg) = e.error() {
                println!("钩子失败消息: {msg}");
            }
            println!("失败时携带的消息条数: {}", e.messages().len());
        }
    }

    println!(
        "Reminder 追加次数: {}，AfterLLM 调用次数: {}",
        appended.load(Ordering::Relaxed),
        after_calls.load(Ordering::Relaxed)
    );
    Ok(())
}
```

### 5.1 运行与实测输出

上述程序接受三个运行模式（前两个不访问网络）：

```bash
# 不访问网络：BeforeLLM 直接中止，观察 LIFO 收尾
cargo run -- --abort

# 不访问网络：BeforeLLM 返回 Fail，观察 Err(Error::HookFailed) 与 LIFO 收尾
cargo run -- --fail

# 真实模型：观察 priority 排序、Append 生效与 AfterLLM 审计
cargo run -- "用一句话介绍 Rust"
```

`--abort` 实测输出：

```text
[策略钩子] BeforeLLM 第 0 轮（priority=-10，最先执行）
[审计钩子] abort 收尾: HookAbort("策略演示：主动中止")
[提醒钩子] abort 收尾: HookAbort("策略演示：主动中止")
[策略钩子] abort 收尾: HookAbort("策略演示：主动中止")
终局: Finished
中止原因: 策略演示：主动中止
Reminder 追加次数: 0，AfterLLM 调用次数: 0
```

`--fail` 实测输出：

```text
[策略钩子] BeforeLLM 第 0 轮（priority=-10，最先执行）
[审计钩子] abort 收尾: Error("钩子执行失败: 策略演示：钩子失败")
[提醒钩子] abort 收尾: Error("钩子执行失败: 策略演示：钩子失败")
[策略钩子] abort 收尾: Error("钩子执行失败: 策略演示：钩子失败")
运行错误: 钩子执行失败: 策略演示：钩子失败
钩子失败消息: 策略演示：钩子失败
Reminder 追加次数: 0，AfterLLM 调用次数: 0
```

真实模型（默认 `minicpm-v4.6:latest`）实测输出：

```text
[策略钩子] BeforeLLM 第 0 轮（priority=-10，最先执行）
[提醒钩子] 第 0 轮追加提醒消息
[审计钩子] BeforeLLM 第 0 轮：消息 2 条，工具 0 个
[审计钩子] AfterLLM 第 0 轮：正文 41 字，思考 206 字，finish_reason=stop，工具调用 0 个
终局: Finished
回答: Rust 是一种安全、可靠的编程语言，特别适合构建高效和安全的软件系统。[已检查]
Reminder 追加次数: 1，AfterLLM 调用次数: 1
```

从输出可以确认：

- `BeforeLLM` 顺序为 `-10 → 0 → 10`；
- `abort` 顺序为 `10 → 0 → -10`（LIFO）；
- 提醒钩子追加后，审计钩子看到的消息从 1 条变为 2 条，模型回答末尾出现 `[已检查]`；
- `--abort` / `--fail` 在 `BeforeLLM` 就结束，没有调用模型，也没有 `AfterLLM` 调用。

## 六、典型模式

### 6.1 每轮注入规则（只注入一次）

```rust
async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
    if input.iteration == 0 {
        return HookResult::Append(vec![Message::user("回答必须使用简体中文，并给出处")]);
    }
    HookResult::Continue
}
```

用 `iteration == 0` 控制只追加一次，避免每轮重复追加导致上下文膨胀。追加内容会进入 `messages`，后续每轮都会重新发送给模型。

### 6.2 审计与指标

```rust
struct Metrics {
    rounds: AtomicUsize,
    tool_call_rounds: AtomicUsize,
    tool_calls: AtomicUsize,
}

#[async_trait]
impl LoopHook for Metrics {
    async fn after_llm(&self, _cx: &RunCx, input: &AfterLlm<'_>) -> HookResult {
        self.rounds.fetch_add(1, Ordering::Relaxed);
        if !input.tool_calls.is_empty() {
            self.tool_call_rounds.fetch_add(1, Ordering::Relaxed);
            self.tool_calls.fetch_add(input.tool_calls.len(), Ordering::Relaxed);
        }
        HookResult::Continue
    }
}
```

指标对象放在 `Arc<Metrics>` 中，运行结束后由宿主读取。

### 6.3 按策略中止

```rust
async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
    if input.messages.iter().any(|m| m.text().contains("触发禁用词")) {
        return HookResult::Abort("命中禁用词策略".into());
    }
    HookResult::Continue
}
```

返回 `Abort` 后不会请求模型，调用方得到 `Outcome::Stopped { reason: HookAbort, detail }`。

### 6.4 轮数/预算保护

硬上限优先用 `.max_iterations(n)`；需要按自定义条件提前结束时，在 `AfterLLM` 或 `BeforeLLM` 累计状态并返回 `Abort`：

```rust
async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
    if input.iteration >= 5 {
        return HookResult::Abort("达到自定义轮数上限 5".into());
    }
    HookResult::Continue
}
```

注意 `AfterLLM` 看不到 token 用量；若需要按 token 预算控制，请在 `on_event` 中监听 `Event::TokenUsage` 累计，再通过共享状态让钩子读取并中止（下一轮 `BeforeLLM` 生效）。

### 6.5 LIFO 资源清理

```rust
async fn before_llm(&self, _cx: &RunCx, _input: &BeforeLlm<'_>) -> HookResult {
    // 打开资源、登记句柄
    HookResult::Continue
}

async fn abort(&self, _cx: &RunCx, reason: AbortReason) {
    // 按相反顺序关闭资源
}
```

再次强调：`abort` 只在错误、钩子中止、轮数耗尽时调用，正常 `Answer` 与 `Stopped` 不会调用。资源清理如需覆盖所有路径，请同时在宿主侧使用 `Drop` 守卫或监听 `Event::Complete`。

## 七、与事件的分工

| 维度 | 钩子 `LoopHook` | 事件 `on_event` |
|---|---|---|
| 方向 | 可影响流程（`Append` / `Abort` / `Fail`） | 只读观察 |
| 异步 | `async fn`，可 `await` | 同步闭包 `Fn(Event)` |
| 时序 | 精确插入模型调用前后 | 流式增量、工具、快照、停止等生命周期节点 |
| 顺序 | `priority` 升序，`abort` LIFO | 按发生顺序同步调用 |
| 典型用途 | 注入上下文、策略中止、审计、清理 | 打印流式输出、UI 更新、指标上报、记录快照 |

事件收尾顺序与钩子的关系：`Complete` 事件先于 `abort` 钩子发出，`Stop` 事件在 `abort` 钩子之后发出。`BeforeLLM` 返回 `Abort`/`Fail` 时，只会有 `Complete` 与 `Stop` 两个事件。

## 八、注意事项

1. 钩子按 `&self` 调用，跨轮状态用 `Arc<Atomic*>`、`Arc<Mutex<_>>` 等；不要把状态放在需要 `&mut self` 的字段上。
2. 钩子内不要做长时间阻塞；`BeforeLLM` / `AfterLLM` 会直接拖慢整个循环。需要耗时操作时先收集数据，异步提交到后台任务。
3. 钩子内不要再次调用同一个 `Agent` 或向同一运行时递归发起长时间对话，容易造成资源竞争与不可控成本。
4. 钩子内发生 panic 会直接打断任务；外部错误用 `HookResult::Fail` 返回，不要 `unwrap`。
5. 同一阶段某个钩子 `Abort` / `Fail` 后，排在后面的钩子不会执行；但收尾时全部钩子的 `abort` 都会按 LIFO 执行。
6. 正常 `Answer` 与 `Stopped` 不触发 `abort`；需要全路径清理请配合事件或宿主代码。
7. `AfterLLM` 的 `Append` 在无工具调用时不会发送给模型；在有工具调用时会插在 assistant 消息与工具结果之间，注意端点兼容性。
8. `BeforeLLM` 的 `Append` 每轮都追加会持续膨胀上下文并增加 token 成本；只追加一次或按明确条件追加。
9. 钩子不能改写模型输出、工具结果、工具列表或已有消息，只能追加、中止或报错。
10. `HookResult::Abort` 的终局是 `Ok(Outcome::Stopped { reason: HookAbort, .. })`；需要让调用方拿到 `Err` 时用 `Fail`。
11. 多个钩子同优先级时按注册顺序执行（稳定排序），不要依赖未文档化的顺序。
12. 取消会触发 `abort` 钩子，原因为 `AbortReason::Error("运行已取消")`；`max_iterations` 耗尽时原因为 `AbortReason::MaxIterations`。

## 九、测试钩子

推荐用 `Arc<Mutex<Vec<String>>>` 记录调用顺序，用自定义 `Llm`（或直接依赖 `BeforeLLM` 中止/失败不调用模型）做离线测试：

```rust
let log = Arc::new(Mutex::new(Vec::new()));
let out = Agent::ask("hi")
    .hook(HookA { log: log.clone() }) // priority 10
    .hook(HookB { log: log.clone() }) // priority 5
    .run()
    .await?;
```

- 验证排序：`before_llm` 记录顺序应为 priority 升序；`abort` 记录顺序应为降序。
- 验证 `Append`：在后续钩子或 `messages` 中检查追加内容。
- 验证 `Abort`：`matches!(out, Outcome::Stopped { reason: StopReason::HookAbort, .. })`，并确认模型未被调用（可用自定义 `Llm` 计数）。
- 验证 `Fail`：`matches!(err, Error::HookFailed(_))`。
- 验证 `max_iterations`：设置 `.max_iterations(1)`，让模型每轮都返回工具调用，确认 `abort` 收到 `AbortReason::MaxIterations` 且 `run()` 返回 `Error::MaxIterations`。

第五节的完整程序带 `--abort` 与 `--fail` 模式，不需要任何模型端点即可离线验证排序、LIFO 收尾与 `HookFailed`；期望输出见 5.1。
