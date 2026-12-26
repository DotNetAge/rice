---
updated: 2026-12-26
---
## Contents

- 1. What Hooks Can and Cannot Do [L36-L55]
- 2. Execution Model [L56-L105]
  - 2.1 Registration and Ordering [L58-L63]
  - 2.2 Per-Round Timing [L64-L87]
  - 2.3 Teardown and LIFO [L88-L105]
- 3. Trait and Inputs [L106-L152]
  - 3.1 `BeforeLlm` [L125-L132]
  - 3.2 `AfterLlm` [L133-L142]
  - 3.3 `RunCx` [L143-L152]
- 4. The Four `HookResult` States [L153-L186]
  - 4.1 Details of `Append` [L162-L169]
  - 4.2 `Abort` vs `Fail` [L170-L176]
  - 4.3 `AbortReason` [L177-L186]
- 5. Complete Example [L187-L421]
  - 5.1 Running and Measured Output [L362-L421]
- 6. Typical Patterns [L422-L503]
  - 6.1 Per-Round Rule Injection (Inject Once) [L424-L436]
  - 6.2 Auditing and Metrics [L437-L460]
  - 6.3 Policy Abort [L461-L473]
  - 6.4 Round/Budget Guard [L474-L488]
  - 6.5 LIFO Resource Cleanup [L489-L503]
- 7. Division of Labor with Events [L504-L515]
- 8. Notes [L516-L530]
- 9. Testing Hooks [L531-L551]
# Hook Development Guide

Explains `LoopHook`'s execution timing, ordering, the four return-value semantics, `AbortReason`, and teardown rules, with a complete runnable example and common patterns.

Related documents (all inside the ratom repository): `docs/USAGE.md` (library usage), `docs/TOOL_GUIDE.md` (tool development), `docs/DESIGN.md` (design).

## 1. What Hooks Can and Cannot Do

`LoopHook` inserts custom asynchronous logic "before the model call" and "after the model returns" each round, and can append messages to the context, abort the loop, or terminate the loop with an error.

Can do:

- append reminders, constraints, or context before the request (`BeforeLLM` + `HookResult::Append`);
- observe each round's input and output for auditing, metrics, and logging (`BeforeLLM` / `AfterLLM`);
- abort the loop by policy, returning the normal final outcome `Outcome::Stopped { reason: HookAbort, .. }` (`HookResult::Abort`);
- terminate the loop with an error, returning `Err(Error::HookFailed)` (`HookResult::Fail`);
- clean up in LIFO order on teardown after an error / hook abort / iteration exhaustion (`abort`).

Cannot do:

- modify or delete existing messages, or reorder messages; append to the tail only;
- rewrite this round's model output text or tool results (`HookResult` has no Replace variant);
- modify this round's tool definition list (`BeforeLlm.tools` is a read-only slice);
- stop and wait for external input (only possible when a tool returns `ToolResult::needs_input`);
- trigger the `abort` callback on the normal `Answer` or `Stopped` paths (see Section 4).

## 2. Execution Model

### 2.1 Registration and Ordering

- `.hook(h)` can be called repeatedly; at `run()` hooks are stably sorted by `priority()` ascending (smaller numbers run first; equal priorities keep registration order).
- `priority()` returns `0` by default.
- `before_llm` and `after_llm` are called in sorted order; each hook's two methods and `abort` all have default implementations (default `Continue` / no-op), so only implement the parts you care about.

### 2.2 Per-Round Timing

```text
for iteration in 0..max_iterations:
    check cancellation
    BeforeLLM hooks (priority ascending):
        Continue → next hook
        Append(msgs) → appended immediately to the end of messages, visible to later hooks and this round's request
        Abort(reason) → record reason, skip remaining hooks in this phase, end the loop
        Fail(err) → record HookFailed, skip remaining hooks in this phase, end the loop
    call the model (streaming) → TokenUsage event → MessageAppended → assistant message written to messages
    AfterLLM hooks (priority ascending):
        Continue / Append / Abort / Fail, same semantics as above
    if the assistant has no tool_calls:
        FinalAnswer → Complete → Stop(Finished) → return Outcome::Answer
    else:
        Stop(ToolLoop) → execute tools serially → LoopEnd
```

- `iteration` starts at `0` and increments every round.
- `messages` received by `BeforeLLM` is the current full context (including `system`, history, the question, and messages appended by earlier hooks); `tools` is the tool definitions sent to the model this round.
- `AfterLLM` runs after the assistant message is written to `messages` and before tools are executed; at that point `messages` already contains this round's model output, but no tool results yet.
- If any hook in a phase returns `Abort` or `Fail`, later hooks in the same phase do not run; the loop goes straight to teardown.

### 2.3 Teardown and LIFO

Only three paths run the `abort` callback:

1. the loop ends due to an error: model error, cancellation, hook `Fail`;
2. a hook returns `Abort`;
3. the maximum number of thinking rounds `max_iterations` is reached.

`abort` runs in the reverse order of `priority` (LIFO), and runs for **all registered hooks**, including hooks that have not yet run `before_llm` this round. `abort` returns `()`, so it cannot change the final outcome.

Normal `Outcome::Answer` and `Outcome::Stopped` return directly without calling any hook's `abort`. If you need to release resources on all paths, use the `Complete` / `Stop` events or host code after the run ends; do not rely on `abort` alone.

Relative order of events and hooks (teardown phase):

```text
Complete event → abort hooks (LIFO) → Stop event
```

## 3. Trait and Inputs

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

| Field | Type | Meaning |
|---|---|---|
| `iteration` | `usize` | Current round, starting from 0 |
| `messages` | `&[Message]` | The complete message sequence about to be sent to the model |
| `tools` | `&[ToolSpec]` | This round's tool definitions (empty slice when there are no tools) |

### 3.2 `AfterLlm`

| Field | Type | Meaning |
|---|---|---|
| `iteration` | `usize` | Current round |
| `content` | `&str` | Text of this round's assistant message (empty string when the turn is tool calls only) |
| `reasoning` | `&str` | This round's reasoning content; `""` when absent |
| `finish_reason` | `&str` | `finish_reason` from the stream tail; empty string when a custom `Llm` did not emit `Chunk::Done` |
| `tool_calls` | `&[ToolCall]` | Tool calls initiated by the model this round |

### 3.3 `RunCx`

Hooks can read through `cx`:

- `cx.get::<T>()`: a value injected by the host via `.value(v)` (keyed by type);
- `cx.run_id()`;
- `cx.is_cancelled()`, `cx.cancelled().await`.

A hook instance is reused for the whole run (`&self`); to accumulate state across rounds use interior mutability such as `Arc<AtomicUsize>` or `Arc<Mutex<_>>`; you cannot rely on `&mut self`.

## 4. The Four `HookResult` States

| Variant | Semantics | Where applicable | Final result |
|---|---|---|---|
| `Continue` | Keep going | Both | Proceed normally to the next step |
| `Append(Vec<Message>)` | Append messages to the end of `messages`, then continue | Both | Messages enter the context; visible this round / in later rounds |
| `Abort(String)` | End the loop immediately, treated as a normal end | Both | `Ok(Outcome::Stopped { reason: HookAbort, detail: Some(reason), .. })`; `Stop(HookAbort)` |
| `Fail(BoxError)` | End the loop with an error | Both | `Err(Error::HookFailed(e.to_string()))`; `Stop(Error)` |

### 4.1 Details of `Append`

- Appending in `BeforeLLM`: the message enters `messages` immediately and is visible to later hooks in the same phase, to this round's request sent to the model, and to later snapshots this round. The appended message stays in the context and is resent every subsequent round.
- Appending in `AfterLLM`: the message is appended after this round's assistant message.
  - If this round has no tool calls, the loop ends immediately with `Answer`; the appended message enters `messages` and the `Complete` event, but is never sent to the model.
  - If this round has tool calls, the appended message sits between the assistant message and the subsequent tool result messages; some endpoints that strictly validate the adjacency order of `tool_call` and `tool` messages may reject such a sequence. When you need to append content in a tool round, prefer appending in the next round's `BeforeLLM`, or append only in rounds with no tool calls.
- Do not append reminders unconditionally every round, or the context keeps growing; use `iteration == 0` or a state flag to append only once.

### 4.2 `Abort` vs `Fail`

- `Abort` is a "policy-driven normal end": the caller gets `Ok(Outcome::Stopped { reason: HookAbort, .. })` and can read `detail` (the reason given by the hook) and `messages`; the events are `Complete` + `Stop(HookAbort)`. Suitable for expected terminations such as "content does not comply", "policy limit exceeded", or "user stopped deliberately".
- `Fail` is "the hook itself errored": the caller gets `Err(Error::HookFailed(msg))`, the events are `Complete` + `Stop(Error)`; the reason received by `abort` hooks is an `AbortReason::Error` holding the hook failure error, whose text the library renders in Chinese. Suitable for abnormal cases such as an unavailable audit backend or a required context load failing.
- Both skip the remaining hooks in the same phase and trigger `abort` on all hooks (LIFO).
- When `BeforeLLM` returns `Abort` or `Fail`, the model is not called this round, and no `ThinkingDone` or `TokenUsage` events are emitted; only `Complete` and `Stop` are emitted.

### 4.3 `AbortReason`

| Variant | Trigger | `String` contents |
|---|---|---|
| `AbortReason::Error(String)` | Model error, cancellation, hook `Fail`, other `Error` | The error's Display text; the library renders these as fixed Chinese strings (model request timeout, run cancelled, hook failed with its reason) |
| `AbortReason::HookAbort(String)` | Hook returns `HookResult::Abort(reason)` | The original `reason` given by the hook |
| `AbortReason::MaxIterations` | `max_iterations` rounds exhausted without a final answer | No string |

When cancellation triggers teardown, `abort` hooks are also called, with an `AbortReason::Error` carrying the library's cancellation error (the library renders that reason text in Chinese).

## 5. Complete Example

Below is a complete runnable program: three hooks with priorities `-10`, `0`, and `10`; `Mode` selects the normal / abort / fail run mode:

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

/// priority = -10: runs BeforeLLM first; triggers the abort/fail.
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
            "[policy hook] BeforeLLM round {} (priority=-10, runs first)",
            input.iteration
        );
        match self.mode {
            Mode::Abort => HookResult::Abort("policy demo: aborting on purpose".into()),
            Mode::Fail => HookResult::Fail(std::io::Error::other("policy demo: hook failed").into()),
            Mode::Normal => HookResult::Continue,
        }
    }

    async fn abort(&self, _cx: &RunCx, reason: AbortReason) {
        println!("[policy hook] abort teardown: {reason:?}");
    }
}

/// priority = 0: appends one reminder message in round 0's BeforeLLM.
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
            println!("[reminder hook] appending reminder message in round 0");
            return HookResult::Append(vec![Message::user("Please append [checked] to the end of your answer")]);
        }
        HookResult::Continue
    }

    async fn abort(&self, _cx: &RunCx, reason: AbortReason) {
        println!("[reminder hook] abort teardown: {reason:?}");
    }
}

/// priority = 10: runs BeforeLLM last, audits each round's model output.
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
            "[audit hook] BeforeLLM round {}: {} messages, {} tools",
            input.iteration,
            input.messages.len(),
            input.tools.len()
        );
        HookResult::Continue
    }

    async fn after_llm(&self, _cx: &RunCx, input: &AfterLlm<'_>) -> HookResult {
        self.after_calls.fetch_add(1, Ordering::Relaxed);
        println!(
            "[audit hook] AfterLLM round {}: content {} chars, reasoning {} chars, finish_reason={}, tool calls {}",
            input.iteration,
            input.content.chars().count(),
            input.reasoning.chars().count(),
            input.finish_reason,
            input.tool_calls.len()
        );
        HookResult::Continue
    }

    async fn abort(&self, _cx: &RunCx, reason: AbortReason) {
        println!("[audit hook] abort teardown: {reason:?}");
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
        "Introduce Rust in one sentence".to_string()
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
            println!("outcome: {:?}", out.stop());
            match out {
                Outcome::Answer { text, .. } => println!("answer: {text}"),
                Outcome::Stopped {
                    request, detail, ..
                } => match (request, detail) {
                    (Some(req), _) => println!("needs an answer: {req:?}"),
                    (None, Some(reason)) => println!("abort reason: {reason}"),
                    (None, None) => println!("stopped"),
                },
            }
        }
        Err(e) => {
            println!("run error: {e}");
            if let Error::HookFailed(msg) = e.error() {
                println!("hook failure message: {msg}");
            }
            println!("messages carried on failure: {}", e.messages().len());
        }
    }

    println!(
        "Reminder appends: {}, AfterLLM calls: {}",
        appended.load(Ordering::Relaxed),
        after_calls.load(Ordering::Relaxed)
    );
    Ok(())
}
```

### 5.1 Running and Measured Output

The program above accepts three run modes (the first two do not touch the network):

```bash
# No network: BeforeLLM aborts immediately; observe LIFO teardown
cargo run -- --abort

# No network: BeforeLLM returns Fail; observe Err(Error::HookFailed) and LIFO teardown
cargo run -- --fail

# Real model: observe priority ordering, Append taking effect, and AfterLLM auditing
cargo run -- "Introduce Rust in one sentence"
```

Measured output of `--abort`:

```text
[policy hook] BeforeLLM round 0 (priority=-10, runs first)
[audit hook] abort teardown: HookAbort("policy demo: aborting on purpose")
[reminder hook] abort teardown: HookAbort("policy demo: aborting on purpose")
[policy hook] abort teardown: HookAbort("policy demo: aborting on purpose")
outcome: Finished
abort reason: policy demo: aborting on purpose
Reminder appends: 0, AfterLLM calls: 0
```

Measured output of `--fail`:

```text
[policy hook] BeforeLLM round 0 (priority=-10, runs first)
[audit hook] abort teardown: Error("hook failed: policy demo: hook failed")
[reminder hook] abort teardown: Error("hook failed: policy demo: hook failed")
[policy hook] abort teardown: Error("hook failed: policy demo: hook failed")
run error: hook failed: policy demo: hook failed
hook failure message: policy demo: hook failed
Reminder appends: 0, AfterLLM calls: 0
```

Measured output with a real model (default `minicpm-v4.6:latest`):

```text
[policy hook] BeforeLLM round 0 (priority=-10, runs first)
[reminder hook] appending reminder message in round 0
[audit hook] BeforeLLM round 0: 2 messages, 0 tools
[audit hook] AfterLLM round 0: content 41 chars, reasoning 206 chars, finish_reason=stop, tool calls 0
outcome: Finished
answer: Rust is a safe, reliable programming language, especially suited to building efficient and secure software systems. [checked]
Reminder appends: 1, AfterLLM calls: 1
```

Text rendered by the library itself (`Error`'s Display) and the model's reply are shown translated into English above; in actual runs the library renders `Error` in fixed Chinese strings and the model replies in the language it chooses.

The output confirms:

- `BeforeLLM` order is `-10 → 0 → 10`;
- `abort` order is `10 → 0 → -10` (LIFO);
- after the reminder hook appends, the messages seen by the audit hook go from 1 to 2, and the model's answer ends with `[checked]`;
- `--abort` / `--fail` end in `BeforeLLM`, without calling the model and without any `AfterLLM` call.

## 6. Typical Patterns

### 6.1 Per-Round Rule Injection (Inject Once)

```rust
async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
    if input.iteration == 0 {
        return HookResult::Append(vec![Message::user("Answer in Simplified Chinese and cite your sources")]);
    }
    HookResult::Continue
}
```

Use `iteration == 0` to append only once, avoiding context growth caused by repeated appends every round. Appended content enters `messages` and is resent to the model every subsequent round.

### 6.2 Auditing and Metrics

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

Keep the metrics object in `Arc<Metrics>` and have the host read it after the run ends.

### 6.3 Policy Abort

```rust
async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
    if input.messages.iter().any(|m| m.text().contains("forbidden word")) {
        return HookResult::Abort("forbidden-word policy hit".into());
    }
    HookResult::Continue
}
```

After returning `Abort` the model is not requested; the caller gets `Outcome::Stopped { reason: HookAbort, detail }`.

### 6.4 Round/Budget Guard

Prefer `.max_iterations(n)` for a hard cap; to stop early on a custom condition, accumulate state in `AfterLLM` or `BeforeLLM` and return `Abort`:

```rust
async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
    if input.iteration >= 5 {
        return HookResult::Abort("custom round cap of 5 reached".into());
    }
    HookResult::Continue
}
```

Note that `AfterLLM` cannot see token usage; if you need token budget control, listen for `Event::TokenUsage` in `on_event` and accumulate, then let the hook read the shared state and abort (takes effect on the next round's `BeforeLLM`).

### 6.5 LIFO Resource Cleanup

```rust
async fn before_llm(&self, _cx: &RunCx, _input: &BeforeLlm<'_>) -> HookResult {
    // open the resource, register the handle
    HookResult::Continue
}

async fn abort(&self, _cx: &RunCx, reason: AbortReason) {
    // close resources in reverse order
}
```

Again: `abort` is only called on error, hook abort, or iteration exhaustion; normal `Answer` and `Stopped` do not call it. If resource cleanup must cover all paths, also use a host-side `Drop` guard or listen for `Event::Complete`.

## 7. Division of Labor with Events

| Dimension | Hooks `LoopHook` | Events `on_event` |
|---|---|---|
| Direction | Can influence the flow (`Append` / `Abort` / `Fail`) | Read-only observation |
| Async | `async fn`, can `await` | Synchronous closure `Fn(Event)` |
| Timing | Precisely inserted before and after the model call | Lifecycle points such as streaming deltas, tools, snapshots, and stop |
| Order | `priority` ascending, `abort` LIFO | Called synchronously in order of occurrence |
| Typical use | Inject context, policy abort, auditing, cleanup | Print streaming output, UI updates, metrics reporting, snapshot recording |

How event teardown relates to hooks: the `Complete` event is emitted before `abort` hooks, and the `Stop` event after `abort` hooks. When `BeforeLLM` returns `Abort`/`Fail`, only two events occur: `Complete` and `Stop`.

## 8. Notes

1. Hooks are called via `&self`; keep cross-round state in `Arc<Atomic*>`, `Arc<Mutex<_>>`, etc.; do not put state in fields that require `&mut self`.
2. Do not block for long inside a hook; `BeforeLLM` / `AfterLLM` directly slow down the whole loop. For expensive work, collect the data first and submit it asynchronously to a background task.
3. Do not call the same `Agent` again from inside a hook, or recursively start a long conversation on the same runtime; it easily causes resource contention and uncontrollable cost.
4. A panic inside a hook interrupts the task outright; return external errors via `HookResult::Fail`; do not `unwrap`.
5. After a hook in a phase returns `Abort` / `Fail`, later hooks do not run; but on teardown, `abort` runs for all hooks in LIFO order.
6. Normal `Answer` and `Stopped` do not trigger `abort`; for cleanup on all paths, pair with events or host code.
7. An `AfterLLM` `Append` is not sent to the model when there are no tool calls; when there are tool calls it is inserted between the assistant message and the tool results — mind endpoint compatibility.
8. Appending in `BeforeLLM` every round keeps growing the context and increasing token cost; append once, or only under explicit conditions.
9. Hooks cannot rewrite model output, tool results, the tool list, or existing messages; they can only append, abort, or fail.
10. The final outcome of `HookResult::Abort` is `Ok(Outcome::Stopped { reason: HookAbort, .. })`; use `Fail` when the caller must get an `Err`.
11. Multiple hooks with the same priority run in registration order (stable sort); do not rely on undocumented ordering.
12. Cancellation triggers `abort` hooks with an `AbortReason::Error` carrying the library's cancellation error (the library renders that reason text in Chinese); exhausting `max_iterations` uses `AbortReason::MaxIterations`.

## 9. Testing Hooks

It is recommended to record call order in `Arc<Mutex<Vec<String>>>` and use a custom `Llm` (or rely directly on `BeforeLLM` abort/fail not calling the model) for offline tests:

```rust
let log = Arc::new(Mutex::new(Vec::new()));
let out = Agent::ask("hi")
    .hook(HookA { log: log.clone() }) // priority 10
    .hook(HookB { log: log.clone() }) // priority 5
    .run()
    .await?;
```

- Verify ordering: the recorded `before_llm` order should be priority ascending; the recorded `abort` order should be descending.
- Verify `Append`: check the appended content in a later hook or in `messages`.
- Verify `Abort`: `matches!(out, Outcome::Stopped { reason: StopReason::HookAbort, .. })`, and confirm the model was not called (a custom `Llm` can count calls).
- Verify `Fail`: `matches!(err, Error::HookFailed(_))`.
- Verify `max_iterations`: set `.max_iterations(1)` and make the model return tool calls every round, confirming `abort` receives `AbortReason::MaxIterations` and `run()` returns `Error::MaxIterations`.

The complete program in Section 5 has `--abort` and `--fail` modes, so ordering, LIFO teardown, and `HookFailed` can be verified offline without any model endpoint; expected output in 5.1.
