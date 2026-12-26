---
name: ratom-hook-dev
description: >
  Write loop hooks for ratom: implement LoopHook, inject and audit with BeforeLLM / AfterLLM,
  choose a HookResult (Continue / Append / Abort / Fail), understand ascending priority and
  LIFO abort teardown, and the three AbortReason causes. Use when adding or modifying a ratom
  hook, injecting reminders, auditing and metrics, policy aborts, budget guards or cleanup
  teardown, and when debugging hooks that never fire, run in the wrong order, or have unclear
  abort semantics. Triggers: LoopHook, BeforeLLM, AfterLLM, HookResult, AbortReason, hook, LIFO,
  ratom hook.
metadata:
  name_zh: Ratom 钩子开发
  version: "1.0.0"
  author: Ray
---

# Ratom Hook Development Guide

`LoopHook` inserts asynchronous logic before and after each model call; it can append messages, abort the loop, or fail with an error, and on error / abort / iteration exhaustion it tears down in LIFO order. Full details and measured output: [references/hook-guide.md](references/hook-guide.md).

## When to Use

- Inject reminders, rules, or supplementary context before the request
- Audit each round's model output, count rounds and tool calls
- Abort the loop by policy, or terminate the loop with an error
- Clean up resources in LIFO order on abnormal teardown

For tool implementation use the `ratom-tool-dev` skill; for overall library usage, events, and "stop and ask a human" use the `ratom-usage` skill.

## Core Decision Routing

### 1. Capability Boundaries

Hooks can: append messages (`Append`), observe input and output, abort deliberately (`Abort`), end with an error (`Fail`), clean up on teardown (`abort`).

Hooks cannot: modify/delete/reorder existing messages, rewrite this round's model text or tool results, modify the tool list, stop and wait for external input (only possible when a tool returns `ToolResult::needs_input`), trigger `abort` on the normal `Answer` or `Stopped` paths.

### 2. Execution Timing

```text
Each iteration (starting from 0):
    check cancellation
    BeforeLLM hooks (priority ascending, stable sort):
        Continue → next
        Append(msgs) → appended immediately to the end of messages, visible to later hooks and this round's request
        Abort(reason) / Fail(err) → skip remaining hooks in this phase, end the loop
    model call (streaming) → token_usage event → assistant message written to messages
    AfterLLM hooks (priority ascending):
        same semantics as above; messages now contains this round's assistant output, no tool results yet
    no tool_calls → final_answer → complete → stop(finished) → Outcome::Answer
    has tool_calls → stop(tool_loop) → execute tools serially → loop_end
```

- `priority()` defaults to `0`; smaller numbers run first; equal priorities keep registration order.
- `abort` runs in the reverse order of priority (LIFO), and runs for all registered hooks, including hooks that have not yet run `before_llm` in this round.
- Only three paths call `abort`: errors (model error, cancellation, hook `Fail`), hook `Abort`, and reaching `max_iterations`. Normal `Answer` and `Stopped` return directly without calling `abort`.
- Teardown event order: `complete` event → `abort` hooks (LIFO, no event) → `stop` event.

### 3. The Four HookResult States

| Variant | Semantics | Final result |
|---|---|---|
| `Continue` | Continue | Proceed normally to the next step |
| `Append(Vec<Message>)` | Append to the end of `messages`, then continue | The message enters the context |
| `Abort(String)` | End immediately, treated as a normal final outcome | `Ok(Outcome::Stopped { reason: HookAbort, detail: Some(reason), .. })`; events `complete` + `stop(hook_abort)` |
| `Fail(BoxError)` | End with an error | `Err(Error::HookFailed(e.to_string()))`; events `complete` + `stop(error)` |

The difference between `Abort` and `Fail`: `Abort` is an expected policy termination — the caller gets `Ok` plus `reason`; `Fail` is the hook itself erroring — the caller gets `Err`. Both skip the remaining hooks in the same phase and trigger `abort` on all hooks.

When `BeforeLLM` returns `Abort` or `Fail`, the model is not called this round and no `thinking_done` or `token_usage` is emitted; only `complete` and `stop` are emitted.

### 4. AbortReason

| Variant | Trigger | String contents |
|---|---|---|
| `Error(String)` | Model error, cancellation, hook `Fail`, other errors | The error's Display text; the library renders these as fixed Chinese strings (model request timeout, run cancelled, hook failed with its reason) |
| `HookAbort(String)` | Hook returns `Abort(reason)` | The original `reason` |
| `MaxIterations` | `max_iterations` reached without a final answer | No string |

When cancellation triggers teardown, `abort` receives an `AbortReason::Error` carrying the library's cancellation error (the library renders that reason text in Chinese); when `max_iterations` is exhausted it receives `AbortReason::MaxIterations` and `run()` returns `Error::MaxIterations`.

### 5. Trait and Inputs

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

- `BeforeLlm`: `iteration: usize`, `messages: &[Message]` (the current full context), `tools: &[ToolSpec]` (this round's tool definitions).
- `AfterLlm`: `iteration`, `content: &str` (empty string when the turn is tool calls only), `reasoning: &str` (`""` when absent), `finish_reason: &str`, `tool_calls: &[ToolCall]`.
- `RunCx`: `get::<T>()` (read a value injected via `.value()`), `run_id()`, `is_cancelled()`, `cancelled().await`.
- Hooks are reused across rounds via `&self`; keep state in `Arc<AtomicUsize>`, `Arc<Mutex<_>>`; do not rely on `&mut self`.

### 6. Minimal Hook Template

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
            return HookResult::Append(vec![Message::user("Please append [checked] to the end of your answer")]);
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
            "round {}: content {} chars, reasoning {} chars, finish_reason={}, tool calls {}",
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

### 7. Details of Append

- `BeforeLLM` append: enters `messages` immediately; visible to later hooks in the same phase, this round's model request, and the final `Complete`; the message stays in the context and is resent every subsequent round.
- `AfterLLM` append:
  - No tool calls this round: the loop ends immediately with `Answer`; the appended message enters `messages` and `complete`, and is never sent to the model.
  - Tool calls this round: the appended message sits between the assistant message and the subsequent tool result messages; strict endpoints that validate `tool_call` / `tool` adjacency may reject it. When a tool round needs appended content, append in the next round's `BeforeLLM` instead.
- Use `iteration == 0` or a state flag to append only once; unconditional appends every round keep growing the context.

### 8. Typical Patterns

Auditing and metrics:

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

Policy abort (intercept before the request, no model call):

```rust
async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
    if input.messages.iter().any(|m| m.text().contains("forbidden word")) {
        return HookResult::Abort("forbidden-word policy hit".into());
    }
    HookResult::Continue
}
```

Round/budget guard: use `.max_iterations(n)` for a hard cap; custom conditions return `Abort` from `BeforeLLM` based on `iteration`. `AfterLlm` has no token usage field; for token budget control, listen for `Event::TokenUsage` in `on_event` and accumulate into shared state, then have the next round's `BeforeLLM` read it and abort.

LIFO resource cleanup: register resources in `BeforeLLM` and release them in reverse order in `abort`; normal `Answer` and `Stopped` do not call `abort`, so for cleanup on all paths also use `Event::Complete` or a host-side `Drop` guard.

## Reference and Verification

- Full timing, complete runnable program with measured output, typical patterns and tests: `references/hook-guide.md` (complete program in Section 5)
- Offline verification: set the complete program's `Mode` to `Abort` / `Fail` (run modes `--abort` / `--fail`) to observe priority ordering, LIFO teardown, and `Error::HookFailed` without network access; expected output in references 5.1

## Discipline Boundaries

- Do not rewrite, delete, or reorder existing messages in a hook; only `Append` is allowed.
- Do not treat an `AfterLLM` `Append` as an injection that reaches the model, unless the round really has tool calls and the endpoint accepts the insertion position.
- Do not rely on `abort` to release resources on the normal completion or ask-a-human paths.
- Do not unconditionally append messages every round in `BeforeLLM`.
- Do not panic in a hook; return external errors via `HookResult::Fail`.
- Do not run long blocking operations in a hook or recursively call the same `Agent`.
- Do not confuse `Abort` (normal final outcome) with `Fail` (error final outcome).

### Failure Modes (Symptom → Cause → Action)

| Symptom | Cause | Action |
|---|---|---|
| Hook order is wrong | `priority` numbers understood backwards, or equal priorities rely on registration order | Smaller number runs first; equal priorities keep registration order; confirm with logs |
| `abort` is not called | The final outcome is `Answer` or `Stopped` | Use `Event::Complete` or host-side cleanup to cover all paths |
| Reminder never reaches the model request | Appended in `AfterLLM` on a round with no tool calls | Append in `BeforeLLM` instead |
| Endpoint reports a tool message order error | `AfterLLM` appended a message in a tool round | Remove that append; move it to the next round's `BeforeLLM` or a `System` injection |
| Caller does not get `Err` | Used `Abort` | Use `HookResult::Fail` when an error final outcome is required |
| Model is still called after a hook abort | The abort happened in `AfterLLM` or no `Abort` was returned | Returning `Abort` from `BeforeLLM` skips the model call |
| Context grows every round | `BeforeLLM` appends unconditionally every round | Use `iteration == 0` or a state flag to append only once |
