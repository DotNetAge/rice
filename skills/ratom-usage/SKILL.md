---
name: ratom-usage
description: >
  ratom library usage guide: start runs with Agent::ask / Agent::resume, configure models and tools,
  handle the event stream and the two Outcome states, stop to ask a human then resume, cancel,
  the Registry control plane, and multi-agent registration.
  Use when building Agent applications with ratom, connecting to OpenAI-compatible endpoints,
  handling streaming events, or debugging Agent run results; triggers: ratom, Agent::ask,
  Agent::resume, Outcome, needs input and resume, event callback, Registry, multi-agent, streaming.
metadata:
  name_zh: Ratom 应用
  version: "1.0.0"
  author: Ray
---

# Ratom Application Guide

`ratom` is a minimal Agent Harness library built around a consuming builder: `Agent::ask(...).tool(...).run().await` runs the multi-turn think-tool loop and ends in the two-state `Outcome` (`Answer` / `Stopped`).

For the complete call surface, event table, protocol details and sample output see [references/usage-guide.md](references/usage-guide.md); this document covers the decisions and templates needed for ordinary tasks.

## When to use

- Add `ratom` to a Rust project to implement Agent conversations, tool loops or streaming output
- Configure model endpoints, environment variables, a custom `OpenAi` or a custom `Llm`
- Handle `Outcome`, errors, event ordering, cancellation and `Registry` state
- Run several Agent instances in parallel: each with its own `Session` plus a shared `Registry` for registration and lookup

For tool implementation use the `ratom-tool-dev` skill; for hook implementation use the `ratom-hook-dev` skill.

## Core decision routing

### 1. Setup and minimal run

```toml
[dependencies]
ratom = "0.2.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
serde_json = "1"
async-trait = "0.1"
futures = "0.3"
```

```rust
use ratom::{Agent, Bash, Outcome};

let out = Agent::ask("What files are in the current directory?")
    .system("You are a concise assistant; use the bash tool when you need to inspect files.")
    .tool(Bash::new())
    .run()
    .await?;

match out {
    Outcome::Answer { text, usage, .. } => println!("{text}\n{usage:?}"),
    Outcome::Stopped { request, detail, .. } => match (request, detail) {
        (Some(req), _) => println!("needs a human answer: {req:?}"),
        (None, Some(reason)) => println!("aborted: {reason}"),
        (None, None) => println!("stopped"),
    },
}
```

### 2. Choosing the entry point

| Scenario | Entry point |
|---|---|
| New question | `Agent::ask(question)` |
| Resume after supplying a reply / continue from existing context | `Agent::resume(messages)`, appends no user message |
| New question in a multi-turn conversation | `Agent::ask(new_question).history(previous_messages.iter().cloned())` |

`history` is prepended: calling `.history(a).history(b)` repeatedly puts `b` before `a`; pass the complete history in a single call. When the previous `messages` already contain `system`, do not call `.system()` again.

### 3. Model configuration

| Setting | Default | Override |
|---|---|---|
| Endpoint | `http://localhost:11434/v1` | `.base_url()` or `RATOM_BASE_URL` |
| Model | `minicpm-v4.6:latest` | `.model()` or `RATOM_MODEL` |
| API key | `ollama` | `.api_key()` or `RATOM_API_KEY` |
| Temperature | `0.7` | `.temperature()` |
| Per-request timeout | `600s` | `.timeout()` |
| Max iterations | `30` | `.max_iterations()` |
| Thinking mode | on | `.thinking()` |
| Model-facing text language | English (`Lang::En`) | `.use_zh()` switches to Chinese (`Lang::Zh`); a custom `Tool`'s `description(lang)` / `parameters(lang)` choose text by `Lang`, and `cx.lang()` returns the language of the current run |
| Sampling/generation params (`max_tokens`/`top_p`/`top_k`/`seed`/`stop`/`presence_penalty`/`frequency_penalty`) | all unset, omitted from the wire body | `.params(ModelParams { .. })` replaces the whole struct |
| Endpoint-specific / untyped top-level keys (e.g. Ollama `/v1`'s `reasoning_effort`, native `/api/chat`'s `think`) | `extra` is an empty map, no keys sent | `ModelParams.extra: BTreeMap<String, serde_json::Value>`, flattened into the request body |

Precedence: builder > environment variables > defaults; an empty environment variable is treated as unset. `timeout` applies to a single model request only.

`ModelParams` is an aggregate struct (`Default` works; the seven sampling fields are `Option` or an empty `Vec`): `None` / an empty `stop` means the whole key is omitted from the wire format, so strict OpenAI endpoints never return 400 for unknown fields; `top_k` is a vendor extension (official OpenAI has no such field), set it only after confirming the endpoint supports it; `top_p`/`presence_penalty`/`frequency_penalty` that are non-finite floats (NaN/Inf) fail locally with `LlmError::Protocol` before sending, the library does no endpoint range clamping. Parameters ride only on `ChatRequest.params`, and the built-in `OpenAi` reads them from `req.params`. `extra` is the single narrow exception to "do not use `serde_json::Value` as a catch-all payload" (`AGENTS.md` §2, `docs/DESIGN.md` decision 17): it only passes through endpoint-specific unknown top-level keys, flattened via `#[serde(flatten)]`, with an empty map by default giving a request body key-for-key identical to older versions; the 14 reserved keys (one-to-one with `WireRequest` fields, including `enable_thinking`/`max_tokens`) and empty keys are rejected locally by `validate_extra` before sending. For a complete example see section 7 of `references/usage-guide.md`.

CLI (`src/bin/ratom.rs`) only environment variables, not read by the library itself: `RATOM_THINKING=0/false/off` turns thinking off (the wire format **omits** `enable_thinking`; any other value keeps the default of on; **no vendor key is written**); `RATOM_MAX_TOKENS=<positive integer>` caps length (invalid/empty/0/negative/decimal/overflow counts as unset); `RATOM_EXTRA_JSON='{"reasoning_effort":"none"}'` passes through endpoint-specific / untyped top-level keys (must be a non-empty JSON object; invalid JSON / non-object / empty object / reserved keys all exit 1 with bilingual guidance, never silently ignored). Note the channel difference: on `/v1/chat/completions`, `RATOM_THINKING=0`, `enable_thinking:false` and top-level `think:false` all fail to clear reasoning (`think` is a native `/api/chat` key); the effective switch on that `/v1` endpoint is `reasoning_effort:"none"`, which gives reasoning=0 when sent via `RATOM_EXTRA_JSON`. See "the endpoint-specific keys section" of `CLI.md`. The CLI also supports repeatable `-i/--image <path>` and `-f/--file <path>` (UTF-8 text only, body capped at 25000 characters, head-and-tail truncation on overflow); everything after `--` is question text, and unrecognized arguments are still joined into the question under the old rule; see `CLI.md`.

Two pitfalls when injecting `OpenAi`:

- The model name comes from the Agent's `ChatRequest.model` (`.model()` / environment variable / default); the model argument of `OpenAi::new` is only a fallback.
- `enable_thinking` is decided by the `OpenAi` instance's own `.thinking(...)`; `.thinking(false)` on the Agent does not rewrite an already injected `OpenAi`; `ModelParams` does not follow that pattern and is always read from `ChatRequest.params`.

Custom `Llm` replacing the model offline:

```rust
use futures::stream;
use ratom::{async_trait, ChatRequest, Chunk, Llm, LlmError, LlmStream, RunCx};

struct FixedLlm;

#[async_trait]
impl Llm for FixedLlm {
    async fn stream(&self, _cx: &RunCx, _req: ChatRequest) -> Result<LlmStream, LlmError> {
        let chunks = vec![
            Chunk::Content("Fixed reply".into()),
            Chunk::Done { finish_reason: "stop".into(), usage: None },
        ];
        Ok(Box::pin(stream::iter(chunks.into_iter().map(Ok))))
    }
}
```

The kernel only takes the streaming path; a custom `Llm` must yield `Chunk::Done`.

### 4. Message construction order

`run()` always builds context in the order `system?` → `history` → `question` (`ask` only) → images merged into the trailing user message.

- Construct with `Message::system / user / tool(call_id, text)`; `message.text()` concatenates the text.
- `.image(path)` reads a local file at `run()` time and converts it to base64, inferring MIME from the extension (png/webp/gif/bmp, otherwise jpeg); failure returns `Error::Config`. WASM cannot read local paths, construct a `Message` carrying `Part::Image` directly.
- When the tail is not a user message (`resume` with history ending in assistant/tool), a separate user message containing only the images is added; NEVER attach images to assistant/tool messages.

### 5. Tool integration

- `.tool(tool)` can be called repeatedly and adds to the built-in `Toolbox`; a duplicate name overrides the earlier registration; `specs(lang)` is sorted by name.
- `.executor(custom)` fully replaces the built-in `Toolbox`, at which point tools registered via `.tool()` are ignored; a custom executor must itself return definitions from `tools(lang)` and dispatch `execute()`.
- Built-in `Bash`: name `bash`, argument `command` (required; optional `timeout` / `working_dir` / `justification` / `prefix_rule`), working directory inherited from the current process, per-command timeout `120s` (overridable per call via `timeout`, capped at `300s`), output capped at `262144` bytes, on Unix a timeout/cancel kills the process group, a non-zero exit code returns a first line `Command exited with code <code>` followed by the full output, then appends the cause and next step (the Zh pack emits these receipts in Chinese); WASM has no `Bash` (the `tools` module still exists, `tools::error` is cross-platform).
- Reference tool set (`features = ["tools"]`): `ratom::tools::Toolkit` assembles a preset in one call (`Minimal` = `bash`+`read`/`write`/`edit`; `Standard` = adds `ls`/`grep`/`glob`; `Full` = adds `task_write`/`task_list`/`ask_user`), dependencies are injected keyed by `Arc<dyn Trait>` via `.file_state(...)` / `.policy(...)` / `.tasks(...)`; `task_write`/`task_list` share the injected `TaskStore` (returns a `missing_context` guidance error when not injected), `ask_user` returns `ToolResult::needs_input` and carries the normalized question list in `details.questions`; `read` needs `.with_image_reading(true)` to read images; `skill` (kernel `src/skill.rs`, `SkillRegistry` + `SkillTool`) on native is discovered by default by `FsSkillRegistry` along `.agents/skills` → `~/.agents/skills` (project overrides user), `Toolkit` overrides it when a custom implementation is injected via `.skills(...)`, and `Preset::Full` enables it automatically; `ratom::mcp::discover` only reads the `.agents/mcp.json` → `~/.agents/mcp.json` manifest, and `McpToolProvider` lets ecosystem packages produce a `ToolExecutor`.
- An unregistered tool returns `ratom: tool is not registered "<name>"`; invalid JSON arguments do not invoke the tool and return `Tool failed: could not parse arguments: <reason>`; empty arguments are treated as `{}` (the Zh pack emits these model-facing receipts in Chinese).

### 6. Events

`.on_event(f)` keeps a single callback; calling it repeatedly overrides the previous one; the callback runs synchronously, do not block. 13 kinds of events:

`thinking_delta`, `content_delta`, `tool_use_delta`, `thinking_done`, `token_usage`, `loop_end`, `tool_exec_start`, `tool_exec_end`, `message_appended`, `needs_input`, `final_answer`, `stop`, `complete`. Events carry only the dynamic stream of the current transaction: the starting history is not broadcast, and there is no full-snapshot event.

Normal turn order: streaming deltas → `thinking_done` → `token_usage` → `message_appended` (assistant) → `stop(tool_loop)` → for each tool `tool_exec_start`/`tool_exec_end`/`message_appended` → `loop_end`. Consecutive read-only tools may run concurrently, but the events above are still emitted in the original call order; when a tool returns images, a `message_appended` for a user image message is appended after the last `message_appended(tool)`. Final turn: streaming deltas → `thinking_done` → `token_usage` → `message_appended` (assistant) → `final_answer` → `complete` → `stop(finished)`.

### 6.1 Session persistence

- Persistence implements `Session` (`append` / `get`); `message_appended` is only a notification and must not be treated as a commit signal, nor may `on_event` be used for persistence.
- Resuming: `run_with(&mut session)` continues directly on the session; one-off cases can use `.history(loaded)`. When the first history entry is `system`, do not call `.system(...)` again, otherwise the context ends up with two system messages.
- Strip `reasoning` when persisting (or set `.echo_reasoning(false)` globally), otherwise strict endpoints reject the echoed `reasoning_content`.
- The `Err` value is a `Failure`, whose context is in `Failure::messages()`; the same snapshot as the `complete` event.
- `system` never enters the session (rebuilt by the host each turn); the session holds only user / assistant / tool. For a complete `FileSession` implementation see `references/usage-guide.md` 19.2.

Ask-a-human path: `stop(tool_loop)` → `tool_exec_start` → `needs_input` → `complete` → `stop(needs_input)`; no `tool_exec_end` and no `loop_end` are emitted. Error/abort/iteration exhaustion: `complete` → `abort` hook (LIFO, no events) → `stop(error|max_iterations|finished)`.

### 7. Outcomes and errors

| Outcome | Trigger | `stop()` |
|---|---|---|
| `Outcome::Answer` | No tool calls, produced final text | `Finished` |
| `Outcome::Stopped{reason: NeedsInput}` | A tool returned `ToolResult::needs_input` | `NeedsInput` |
| `Outcome::Stopped{reason: HookAbort}` | A hook returned `HookResult::Abort` | `HookAbort` |

Helper methods: `answer()`, `messages()`, `usage()`, `run_id()`, `stop()`, `request()`, `detail()`. `Error` variants: `MaxIterations`, `Cancelled`, `HookFailed(String)`, `Llm(LlmError)`, `Config(String)`, `State(String)`.

A tool returning `Err` only produces a `Tool failed: <e>` tool message (Chinese text under the Zh pack) and the loop continues; it never makes `run()` return `Err`. If the model keeps failing, `Error::MaxIterations` only arrives once the iteration limit is exhausted.

### 8. Stopping to ask a human

After a tool returns `ToolResult::needs_input`, this run finishes normally as `Outcome::Stopped { reason: NeedsInput, request: Some(req), .. }`; `request.tool_call_id` is filled in by the kernel, and that turn is not committed. The host resumes after supplying a reply (`TransferMoney` is a tool that requires authorization):

```rust
let reply = ExternalReply::approve();          // use deny(reason) to cancel / reject
let mut history = out.messages().to_vec();
history.push(Message::tool(&request.tool_call_id, reply.as_tool_text()));
let done = Agent::resume(history).tool(TransferMoney).run_with(&mut session).await?;
```

- There is no "resume" API and no pending queue: stop → append one `role=tool` message → start again. The kernel does not re-run that tool automatically; authorization is re-entrant, the model calls again on the next turn and the tool only truly executes when the policy hits `Allow`.
- When one assistant message holds multiple tool calls they run serially, and the run wraps up immediately at the first call that asks a human; later calls are not executed and have no `tool` result. The host does not need to patch them: before every request the kernel normalizes pairing (missing results get `tool call not executed: the session was interrupted before the result arrived` (Chinese text under the Zh pack), misplaced results are moved after their assistant message, orphan `tool` messages are dropped), otherwise strict endpoints like DeepSeek return 400 for the whole turn.
- Asking a human settles as `Completed` in `Registry`; the restart uses a new `run_id`, and the same thread is tied together by the same `Session` handed down by the host.

### 9. Cancellation

```rust
let cancel = Cancel::new();
let token = cancel.clone();
let handle = tokio::spawn(async move {
    Agent::ask("...").cancel(token).run().await
});
cancel.cancel();
match handle.await.expect("task did not panic") {
    Ok(out) => println!("{:?}", out.stop()),
    Err(f) if matches!(f.error(), ratom::Error::Cancelled) => println!("cancelled"),
    Err(f) => println!("{f}"),
}
```

- Cancellation returns `Err(Failure)`, with `failure.error()` being `Error::Cancelled` (not an `Outcome`); events end with `complete` + `stop(error)`, and the `abort` hook receives `AbortReason::Error` carrying the cancellation message (host-facing text, fixed Chinese in the library's `Error::Cancelled` Display).
- If already cancelled before the run, the model is never called; cancellation takes effect immediately during streaming and tool execution, the tool future is dropped; tools should cooperatively check `cx.is_cancelled()` or race against `cx.cancelled()`.
- `RunHandle::cancel()` triggers the cancel token and settles as `Cancelled` for `Running`; sets `Failed` with `reason="cancelled"` for `Pending`; no-op for terminal states.

### 10. Registry control plane

```rust
let registry = Registry::new();
let handle = registry.register("run-1")?; // Pending
let out = Agent::ask("...")
    .registry(registry.clone())
    .run_id("run-1")
    .run()
    .await?;
handle.done().await;
println!("{:?}", handle.status());
registry.unregister("run-1");
```

- The kernel takes over at the start of `run()`: pre-registered `Pending` → `Running`; if not registered, it creates the entry automatically and moves it to `Running`. Without an injected `registry` the run is purely local.
- Settlement: cancellation first → `Cancelled`; otherwise error → `Failed`; otherwise `Completed` (covers both `Answer` and `Stopped`).
- Terminal entries are kept and their IDs are not reusable; running again with the same ID returns `Error::State`; the host is responsible for `unregister`.
- `register` with the same ID is idempotent for non-terminal entries and errors for terminal ones. `fail(id, reason)` / `complete(id, result)` only take effect on `Pending`.

### 11. Multi-agent: Registry only

The kernel has no "sub-agent", and no `subagent` / `collect_results` tool. Running multiple instances in parallel needs only three things:

```rust
let reg = Registry::new();
reg.register("job-0")?;                                   // optional: runs fine without registering
let reg2 = reg.clone();
tokio::spawn(async move {
    let out = Agent::ask("...")
        .registry(reg2.clone())          // all builder calls happen before run_with
        .run_id("job-0")
        .run_with(&mut session)
        .await;
    reg2.unregister("job-0");
});
for h in reg.list() { println!("{} {:?}", h.id(), h.status()); }
```

- Each instance has its own `Session`; `Registry` only answers "which instances are running, what state are they in, can they be cancelled". Terminal states are settled by the kernel itself, the host does not settle them (`Registry::complete/fail` only take effect on `Pending`).
- Tree-style dispatch and responsibility-driven orchestration are implemented by the application layer (one `Tool` plus its own handle table). See `docs/DESIGN.md` Section 9.

### 12. Easy-to-miss details

1. Repeated `.on_event` keeps only the last one; fan-out to multiple consumers inside a single closure.
2. An `AfterLLM` hook's `Append` is not sent to the model on turns with no tool calls.
3. In multi-turn conversations the previous `messages` already contain `system`, so do not call `.system()` again.
4. Tool output enters the context and is resent every turn, so tools truncate their own output; the kernel additionally applies a 25000-character head-and-tail fallback per result (built-in tools use a 20000 budget, below that).

## References and verification

- Complete call surface, event table, error messages, model protocol and sample output: `references/usage-guide.md`
- Two complete runnable programs (minimal main program, `FileSession` persistence): `references/usage-guide.md` section 19
- Self-check: `cargo check`; offline verification uses a custom `Llm` returning fixed `Chunk`s (template in section 3), no model endpoint needed

## Discipline boundaries

- Never rewrite, delete or reorder existing messages; the library may only append at the tail (hook `Append`) or the host appends a `tool` message.
- Never skip `Message::tool(&request.tool_call_id, ...)` when resuming after a reply, otherwise the model sees an incomplete tool call sequence.
- Never mistake a hook `Abort`, a tool `Err`, or `Outcome::Stopped{NeedsInput}` for a run error; `run()` returns `Result<Outcome, Failure>`, match on the two states and `Failure::error()`.
- Never drop history in the `Err` branch: `Failure::messages()` is the complete context at interruption time, and both persisting and continuing the conversation rely on it.
- Never rely on tools registered via `.tool(...)` in `.executor(...)` mode.
- Never block or perform long synchronous IO in an event callback; send work to a channel when async handling is needed.
- Never cite defaults, error messages or event ordering without checking the source; `src/` and `references/usage-guide.md` are authoritative.

### Failure modes (symptom → cause → action)

| Symptom | Cause | Action |
|---|---|---|
| Model cannot see the tool | `.executor` ignores `.tool`, or `tools(lang)` returns empty | Switch to `.tool()`, or make the custom executor's `tools(lang)` return complete `ToolSpec`s |
| Tool call returns unregistered | Name mismatch or not registered | Align `Tool::name()`, `ToolSpec.name` and executor dispatch |
| Run returns `MaxIterations` | Model keeps calling tools without producing a final answer | Inspect `messages` and tool errors, fix schema/tools, raise `.max_iterations` if needed |
| No progress after resuming with a reply | The `tool` message for the matching `tool_call_id` was not supplied | Append `Message::tool(&request.tool_call_id, decision)` then `Agent::resume` |
| No `Outcome` after cancellation | Cancellation is `Err(Error::Cancelled)` | Match the `Err` branch, do not handle it as an `Outcome` |
| `Error::State` lifecycle already ended | `Registry` reuses a terminal ID | Generate a new `run_id`, `unregister` the old entry |
| Session lost after a failed run | Only the `Ok` branch was handled | Persist `failure.messages()` from `Err(Failure)`; it is empty when failure happens during configuration |
| Dependency too heavy / only want the loop kernel | Default features all on | Set `default-features = false` then enable `openai` / `control` as needed |
