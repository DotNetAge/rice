---
updated: 2026-12-26
---
## Contents

- 1. Setup and Feature Flags [L38-L58]
- 2. Entry Points [L59-L69]
- 3. Builder Methods [L70-L89]
- 4. The Two Outcome States [L90-L110]
- 5. Failures and Errors [L111-L133]
- 6. Messages and Context Construction [L134-L149]
- 7. Model Configuration [L150-L248]
  - Sampling and Generation Parameters (`ModelParams`) [L168-L248]
    - Endpoint-Specific Key Pass-Through (`extra`) [L203-L248]
- 8. Tool Integration [L249-L291]
- 9. Events [L292-L322]
- 10. Sessions [L323-L342]
- 11. Stopping to Ask a Human [L343-L365]
- 12. Cancellation [L366-L381]
- 13. Registry Control Plane [L382-L400]
- 14. Skills and MCP Manifests [L401-L454]
  - Default Discovery (native) [L403-L417]
  - Custom Sources [L418-L450]
  - MCP Manifest [L451-L454]
- 15. Common Pitfalls [L455-L465]
- 16. WASM [L466-L473]
- 17. Scope Boundaries [L474-L480]
- 18. Model-Facing Text [L481-L495]
- 19. Complete Runnable Examples [L496-L703]
  - 19.1 Minimal main program: system prompt, history, tools, events, control plane and outcomes [L498-L578]
  - 19.2 File session persistence: complete `FileSession` implementation [L579-L703]
# Ratom Usage Guide

A complete guide for library users: how to add the crate, configure it, start runs, read events, handle outcomes, ask a human, cancel, and register run instances; section 19 gives two complete runnable programs.

Related documents (all inside the ratom repository): for the project overview see `README.md`, for the command line see `CLI.md`, for tool development see `docs/TOOL_GUIDE.md`, for hooks see `docs/HOOK_GUIDE.md`, for design trade-offs see `docs/DESIGN.md`, and for the host-side file session reference specification see `docs/DESIGN-SESSION.md`.

## 1. Setup and Feature Flags

```toml
[dependencies]
ratom = "0.2.1"   # use path for local development
tokio = { version = "1", features = ["macros", "rt-multi-thread"] } # the host's own async entry point
serde_json = "1"     # parse arguments in custom tools
```

| feature | Default | Effect |
|---|---|---|
| `openai` | on | Built-in HTTP client (including the wasm binding); when off you must implement `Llm` yourself |
| `control` | on | `Registry` / `RunHandle` / `Status` control plane and `Agent::registry()` |
| `tools` | off | Reference tool set: the six file tools in `tools::file`, `tools::task` (`task_write`/`task_list`), `tools::ask_user`, `Toolkit` and `Preset`, `tools::limits`/`memory`; on native it enables the optional `regex`/`globset`/`image` dependencies. `tools::error`/`hash`/`state`/`path` are always compiled |

For only the pure loop kernel:

```toml
ratom = { version = "0.2.1", default-features = false }
```

## 2. Entry Points

| Method | Semantics |
|---|---|
| `Agent::ask(text)` | New conversation starting with one user message |
| `Agent::resume(messages)` | Continue an existing message sequence (a new process, supplying a reply, resuming — all go through it) |
| `run()` | Equivalent to `run_with(&mut MemorySession::default())`: this conversation is not stored |
| `run_with(&mut session)` | Uses the given `Session`; the kernel only `append`s after "this turn definitely succeeded" |

Both return `Result<Outcome, Failure>`.

## 3. Builder Methods

| Method | Effect |
|---|---|
| `.system(text)` | Append a system message (in multi-turn conversations the previous messages already contain system, do not add it again) |
| `.history(messages)` | Append the starting history |
| `.image(path)` | Attach one image to this turn (a read failure reports `Error::Config` before the run) |
| `.tool(impl Tool)` | Register a tool |
| `.executor(impl ToolExecutor)` | Replace the tool executor entirely (`.tool(...)` no longer takes effect) |
| `.hook(impl LoopHook)` | Register a loop hook, multiple allowed, executed by priority |
| `.on_event(fn(Event))` | Subscribe to events; repeated calls keep only the last closure |
| `.value(T)` | Inject any `Send + Sync` value keyed by its type, read inside tools/hooks via `cx.get::<T>()` |
| `.model/.base_url/.api_key/.temperature/.timeout/.max_iterations/.thinking/.echo_reasoning` | Model and loop parameters |
| `.params(ModelParams)` | Set sampling/generation parameters as a group: `max_tokens` / `top_p` / `top_k` / `seed` / `stop` / `presence_penalty` / `frequency_penalty`, plus the endpoint-specific top-level key pass-through `extra`; replaces the whole struct, unset fields are omitted from the wire format, see [section 7](#7-model-configuration) |
| `.llm(impl Llm)` | Custom model client |
| `.registry(Registry)` | Inject the control plane (`control`), a run registers immediately |
| `.run_id(id)` | Specify this run's ID, defaults to auto-generated `rt-<16 hex>` |
| `.cancel(Cancel)` | External cancellation token |
| `.use_zh()` | Switch model-facing text to Chinese (English if not called, see [Model-Facing Text](#18-model-facing-text)) |

## 4. The Two Outcome States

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

- `Answer`: the model gave a final answer. `answer()` / `messages()` / `usage()` / `run_id()` are accessors shared by both states.
- `Stopped`: no final answer was given. `stop()` gives the `StopReason` (`Finished` / `ToolLoop` / `MaxIterations` / `Error` / `NeedsInput` / `HookAbort`), `request()` gives the request-for-human form, `detail()` gives the abort or failure description.

How to tell them apart: `Stopped` with `request().is_some()` means "waiting for your answer"; `detail().is_some()` means "an abort with a reason (hook/error)"; neither means a natural stop.

## 5. Failures and Errors

The Err of `run()` is a `Failure`: the error is bound together with the complete context at the moment of failure:

| Method | Returns |
|---|---|
| `error()` | `&Error` |
| `messages()` | All messages accumulated at failure time (including system, history and completed round trips) |
| `into_parts()` | `(Error, Arc<[Message]>)` |

When you only want to propagate the error upward, `?` goes through `From<Failure> for Error` and drops the context; if you need to keep the history, do not use `?`, use `into_parts()` instead.

| `Error` variant | When |
|---|---|
| `MaxIterations` | Reached `.max_iterations(...)` with still no final answer |
| `Cancelled` | The run was cancelled |
| `HookFailed(String)` | A hook returned `HookResult::Fail` |
| `Llm(LlmError)` | Model call failed; `LlmError` has four states: `Http{status, body}` / `Transport` / `Protocol` / `Timeout` |
| `Config(String)` | Configuration or input error (e.g. image read failure) |
| `State(String)` | Control plane state error (ID conflict, terminal state reuse, etc.) |

`Error` is `#[non_exhaustive]`: downstream matches must include a `_` fallback arm.

## 6. Messages and Context Construction

```rust
use ratom::Message;

Message::system("You are ...");
Message::user("Question");
Message::assistant("Answer");
Message::tool("call_id", "Tool result");     // must be paired with the corresponding tool_call.id
Message::images(vec![/* Part::Image */]); // image channel: images produced by this turn's tools become one user message
```

- `messages()` returns `Arc<[Message]>`; the kernel and events share the same payload, so cloning does not copy the message bodies.
- Before every request the kernel normalizes tool pairing on a **copy**: an assistant message must be followed directly by a tool result with the same id, missing results get `tool call not executed: the session was interrupted before the result arrived` (Chinese text under the Zh pack), and orphan tool messages are dropped. The kernel's own `messages` and the event stream are not rewritten.
- Image channel limits: 10 MiB per image, long edge downscaled to 512, anything over is compressed to JPEG; `read` needs `.with_image_reading(true)` to read images (`Toolkit`).

## 7. Model Configuration

Precedence: builder method > environment variable > default. An empty environment variable is treated as unset; variables are read at `run()` time.

| Item | Default | Override |
|---|---|---|
| Endpoint | `http://localhost:11434/v1` (local Ollama) | `.base_url(...)` or `RATOM_BASE_URL` |
| Model | `minicpm-v4.6:latest` | `.model(...)` or `RATOM_MODEL` |
| API key | `ollama` | `.api_key(...)` or `RATOM_API_KEY` |
| Temperature | `0.7` | `.temperature(...)` |
| Per-request timeout | `600s` | `.timeout(...)` |
| Max thinking iterations | `30` | `.max_iterations(...)` |
| Thinking mode | on | `.thinking(...)` |
| Echo reasoning content | on | `.echo_reasoning(...)` |
| Generation cap / sampling / stop sequences / endpoint-specific keys | none sent (`ModelParams::default()`, `extra` is an empty map) | `.params(...)`, see below |

`timeout` caps a single model request, not the wall-clock duration of the whole run; tool timeouts are managed by the tools themselves (`Bash` defaults to 120s). Strict endpoints (DeepSeek and the like) should use `.echo_reasoning(false)` to turn off echoing reasoning content.

### Sampling and Generation Parameters (`ModelParams`)

The seven sampling parameters are aggregated with types in `ChatRequest.params`, with a single builder entry `.params(ModelParams)`; there are no seven separate methods. `None` (an empty `stop` vector) means "not set", and the corresponding key is omitted entirely from the wire format, so under default parameters the request body is key-for-key identical to older versions and strict OpenAI endpoints never receive unknown fields:

```rust
use std::collections::BTreeMap;
use ratom::{Agent, ModelParams};
use serde_json::json;

let params = ModelParams {
    max_tokens: Some(32),          // generation token cap; None sends no max_tokens
    top_p: Some(0.9),              // nucleus sampling
    top_k: Some(20),               // vendor extension (Ollama/vLLM); official OpenAI protocol has no such field
    seed: Some(42),                // signed integer seed
    stop: vec!["\n".to_string()],   // stop sequences; an empty Vec sends no stop (wire format is an array)
    presence_penalty: Some(0.0),
    frequency_penalty: Some(0.0),
    // Pass-through for endpoint-specific / untyped top-level keys; empty map by default, sends no extra keys.
    // The example below is the thinking-off key that actually works on Ollama 0.40.25 /v1/chat/completions;
    // native /api/chat uses think:false, do not mix the two on the same channel.
    extra: BTreeMap::from([
        ("reasoning_effort".to_string(), json!("none")),
    ]),
};

let out = Agent::ask("Introduce Rust in one sentence")
    .params(params)
    .run()
    .await?;
```

- The parameters travel with every `ChatRequest` to the built-in `OpenAi`; with an injected custom `Llm` they can also be read from `req.params` (including `extra`).
- `top_k` is not an official OpenAI `/chat/completions` field, so strict official endpoints may return 400 for an unknown field; the default `None` sends nothing, set it only when the target endpoint is confirmed to support it.
- The value ranges of `top_p` / the penalty terms follow the target endpoint's validation; the kernel only rejects, before sending, non-finite floats (`NaN` / infinity) that cannot be encoded as JSON numbers.

#### Endpoint-Specific Key Pass-Through (`extra`)

`extra: BTreeMap<String, serde_json::Value>` is the single narrow exception to the "do not use `serde_json::Value` as a catch-all payload" red line, used only for **endpoint-specific or not-yet-typed top-level request body keys** (such as `reasoning_effort` on Ollama `/v1`, and `think`, `keep_alive`, `options` on native `/api/chat`):

- Keys are **flattened** into the top level of the request body, at the same level as `model` / `temperature`, never nested as `"extra": {...}`; `BTreeMap` guarantees deterministic key order.
- The default empty map produces no keys, so the request body is key-for-key identical to older versions (no extra `"extra":{}`).
- The 14 reserved keys (`model` / `messages` / `tools` / `temperature` / `stream` / `stream_options` / `enable_thinking` / `max_tokens` / `top_p` / `top_k` / `seed` / `stop` / `presence_penalty` / `frequency_penalty`) and the empty-string key must not be put into `extra`; a conflict returns `LlmError::Protocol` locally before the request is sent, and never overwrites or duplicates a key.
- Whether the endpoint recognizes these keys is the host's responsibility for the target endpoint; when unrecognized, whether it ignores them or returns 400 depends on the endpoint.

> The thinking switch differs by endpoint/channel: `.thinking(false)` only **omits** the `enable_thinking` key and never writes any vendor key automatically. On local Ollama `0.40.25`: on `/v1/chat/completions` neither `think:false` (a native `/api/chat` key) nor `enable_thinking:false` cleared reasoning; the effective switch on that endpoint is `reasoning_effort:"none"`, which can be passed through via `extra`. For endpoint differences see "the endpoint-specific keys section" of `CLI.md`.

- The library itself does not read the `RATOM_THINKING` / `RATOM_MAX_TOKENS` / `RATOM_EXTRA_JSON` environment variables; these three variables are process-level switches of the bundled CLI (`RATOM_EXTRA_JSON` parses into `ModelParams.extra`), see `CLI.md`.

Built-in OpenAI-compatible client:

```rust
use std::time::Duration;
use ratom::{Agent, OpenAi};

let llm = OpenAi::new("qwen3.5:2b")
    .base_url("http://localhost:11434/v1")
    .api_key("ollama")
    .timeout(Duration::from_secs(120))
    .thinking(false);

let out = Agent::ask("Hello").llm(llm).run().await?;
```

`OpenAi::from_env()` takes defaults from the three `RATOM_*` environment variables; when the server returns no `usage`, the `usage` in events is `None`.

To connect a non-OpenAI-compatible endpoint implement `Llm`; the trait has only one method:

```rust
use ratom::{ChatRequest, Llm, LlmError, LlmStream};

struct MyLlm;

#[async_trait::async_trait]
impl Llm for MyLlm {
    async fn stream(&self, req: ChatRequest) -> Result<LlmStream, LlmError> {
        // Return a delta stream of Chunks: thinking deltas / text deltas / tool call deltas / end
        todo!()
    }
}
```

## 8. Tool Integration

```rust
use ratom::{BoxError, Lang, RunCx, Tool, ToolResult};

struct Weather;

#[async_trait::async_trait]
impl Tool for Weather {
    fn name(&self) -> &str { "weather" }
    fn description(&self, _lang: Lang) -> &str { "Look up the weather of a given city" }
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
        Ok(ToolResult::text(format!("{}: sunny, 22°C", args["city"].as_str().unwrap_or(""))))
    }
}

let out = Agent::ask("Weather in Guangzhou").tool(Weather).run().await?;
```

- `ToolResult` has three outlets: `text` (sent back to the model), `images` (image attachments), `request` (ask a human to answer, the run wraps up there); construct with `ToolResult::text(...)` / `ToolResult::needs_input(...)`.
- `supports_parallel()` returning `true` means read-only; the kernel batches read-only calls within the same turn into one batch (`read` / `ls` / `grep` / `glob` / `skill` have it enabled).
- A single result exceeding `TOOL_RESULT_MAX_CHARS` (25000 characters) is head-and-tail truncated by the kernel; a tool's own paging budget (20000) must be lower.
- Assembling the reference tool set in one call:

```rust
use ratom::tools::{Preset, Toolkit};

let agent = Toolkit::new(".")
    .preset(Preset::Standard)      // bash + the six file tools
    .install(Agent::ask("Find all TODOs and summarize them"));
```

`Preset::Full` adds `task_write` / `task_list` / `ask_user` and `skill` (11 tools); on native, when `skills(registry)` is not injected, skills are discovered automatically per community convention, injecting from the host overrides that, and on wasm it is skipped when not injected. For writing your own tools see `docs/TOOL_GUIDE.md`.

## 9. Events

| Event | Timing / payload |
|---|---|
| `ThinkingDelta(String)` | Thinking delta (streaming) |
| `ContentDelta(String)` | Answer text delta (streaming) |
| `ToolUseDelta(ToolCallDelta)` | Tool call argument delta |
| `ThinkingDone` | Thinking phase ended |
| `TokenUsage { iteration, usage, duration }` | After each LLM call |
| `LoopEnd { iteration }` | One Think-Act turn ended |
| `ToolExecStart { name, call_id, args }` | Tool started executing |
| `ToolExecEnd { name, call_id, duration, success, result, error }` | Tool finished executing (not emitted on the ask-a-human path) |
| `MessageAppended(Arc<Message>)` | A new message was produced within this transaction |
| `NeedsInput(ExternalInputRequest)` | A tool asks a human to answer |
| `FinalAnswer(String)` | Final answer text |
| `Stop(StopReason)` | Once per turn, plus once more at the end |
| `Complete(Arc<[Message]>)` | Once on every termination path, with the complete context |

The serialized form is `{"type": "...", "data": ...}`, where `type` is the snake_case variant name.

Event order baseline:

| Path | Order |
|---|---|
| Normal turn | `ThinkingDelta*` → `ThinkingDone` → `ContentDelta*` → `TokenUsage` → `LoopEnd` → (when tools exist) `ToolExecStart` / `ToolExecEnd` → next turn |
| Final turn | … → `FinalAnswer` → `Stop(Finished)` → `Complete` |
| Ask a human | … → `NeedsInput` → `Stop(NeedsInput)` → `Complete` (no `ToolExecEnd`) |
| Error / abort | … → `Stop(Error \| HookAbort \| MaxIterations)` → `Complete` |

`MessageAppended` is a notification, not a commit: **do not persist inside `on_event`** — persisting entry by entry equals committing entry by entry, and a failed turn leaves dirty data. To persist, use `Session`.

## 10. Sessions

```rust
use ratom::{Agent, Identity, MemorySession};

let mut session =
    MemorySession::new(Identity::Human("ray".into()), Identity::Agent("ratom".into()))?
        .with_workdir(".");

let out = Agent::ask("Take a look at Cargo.toml first")
    .run_with(&mut session)
    .await?;
```

The `Session` trait has six members: `id()` / `workdir()` / `sponsor()` / `responder()` / `append(&Message)` / `get() -> Vec<Message>`. The protocol deliberately offers no batch append, range read or rollback — that would force partial commits, and transaction semantics exist precisely to avoid that.

- `MemorySession`: in-process, discarded once the run ends; the default carrier of `run()`.
- The kernel does not ship `FileSession`: `docs/DESIGN-SESSION.md` gives the host-side reference specification (one JSONL per session under `.agents/sessions/`, handling of crash-truncated lines, reverse-read recovery by id), and section 19 gives a complete runnable JSONL `FileSession` implementation.
- The host may also implement `Session` itself (remote, encrypted, shared storage); the kernel cannot tell the difference.

## 11. Stopping to Ask a Human

When a tool needs input from a human (authorization, a choice) it returns `ToolResult::needs_input(request)`, and the kernel wraps this run up normally:

```rust
use ratom::{Agent, ExternalReply, Message, Outcome};

if let Outcome::Stopped { request: Some(req), messages, .. } = out {
    // req.details carries everything the UI needs (question list, authorization scope, ...)
    let reply = ExternalReply::approve();           // or ::answer("…") / ::deny("reason") / ::cancel()
    let mut history: Vec<Message> = messages.to_vec();
    history.push(Message::tool(&req.tool_call_id, reply.as_tool_text()));
    let out = Agent::resume(history).run().await?;
}
```

Key points:

- There is no pause/resume mechanism: this run has already ended, the host appends one tool message and starts again. There is no cross-process waiting and no suspended state to store.
- `ExternalReply` has only two fields: `approved` and `answer`. Cancelling is not a pause, cancelling is just an answer (`approved = false`), and the model decides its next step from it.
- `as_tool_text()` turns the reply into the tool text fed back to the model (English pack: `The user approved` / `The user denied: <reason>`, etc.; the Zh pack emits these in Chinese).
- The `ask_user` tool is one implementation of this protocol; the shape of `details` is `{"questions":[{"id","header","question","options":[{"label","description"}]}]}`, each question has 2–3 mutually exclusive options, and the UI automatically appends an "Other" free-input option.

## 12. Cancellation

```rust
use ratom::{Agent, Cancel};

let cancel = Cancel::new();
let c2 = cancel.clone();
tokio::spawn(async move { c2.cancel() });

let out = Agent::ask("...").cancel(cancel).run().await;
```

- Cancellation is cooperative: model requests, tool execution and hooks all check `cx.is_cancelled()` / `cx.cancelled().await` at checkpoints.
- Cancellation takes effect immediately between tools: a running tool is not force-killed, but the next checkpoint returns `Error::Cancelled`, and the `Failure` carries the context.
- `RunHandle::cancel()` on the control plane and `.cancel(Cancel)` are the same path.

## 13. Registry Control Plane

```rust
use ratom::{Agent, Registry};

let reg = Registry::new();
let run = Agent::ask("...").registry(reg.clone()).run_id("rt-0001").run();

if let Some(h) = reg.get("rt-0001") {
    h.cancel();
    h.done().await;
}

let out = run.await?;
reg.unregister("rt-0001");   // removal is the host's job
```

State machine: `Pending` → `Running` → `Completed` / `Failed` / `Cancelled`. The kernel pre-registers at the start of `run()` and moves the entry to `Running`, and settles at wrap-up in the order "cancel first → error → completion"; terminal entries are kept and IDs are not reusable. `RunHandle` provides `id()` / `status()` / `started_at()` / `ended_at()` / `done()` / `reason()` / `result()` / `cancel()`. Running without injecting a `registry` also works, it just does not register.

## 14. Skills and MCP Manifests

### Default Discovery (native)

`Preset::Full` and `FsSkillRegistry::new(workdir)` scan `SKILL.md` (also accepting `skill.md`) under `.agents/skills` → `~/.agents/skills` per community convention, with the project overriding the user, and additions or deletions taking effect immediately during a run. Only simple frontmatter fields such as `name` / `description` / `allowed-tools` are parsed, no YAML dependency is pulled in. To add other directories from the host use `FsSkillRegistry::with_roots([...])`.

```rust
use std::sync::Arc;
use ratom::tools::{Preset, Toolkit};

// Explicitly specify the default discoverer; Preset::Full uses it automatically on native when not injected
let agent = Toolkit::new(".")
    .skills(Arc::new(ratom::FsSkillRegistry::new(".")))
    .preset(Preset::Full)
    .install(Agent::ask("Follow the steps given by the skill"));
```

### Custom Sources

Injecting your own `SkillRegistry` from the host overrides default discovery; `catalog()` can be used to build a catalog for the system prompt:

```rust
use std::sync::Arc;
use ratom::{BoxError, SkillDoc, SkillRegistry, SkillSummary, SkillTool};

struct MySkills;

impl SkillRegistry for MySkills {
    fn get(&self, name: &str) -> Result<Option<SkillDoc>, BoxError> {
        Ok(Some(SkillDoc {
            name: name.to_string(),
            instructions: "# Steps\n1. ...".to_string(),
            resources: vec!["references/api.md".to_string()],
            allowed_tools: vec!["read".to_string()],
            location: Some("/path/to/skill".to_string()),
        }))
    }
    fn catalog(&self) -> Vec<SkillSummary> { Vec::new() }
}

let out = Agent::ask("Follow the steps given by the skill")
    .tool(SkillTool::new(Arc::new(MySkills)))
    .run()
    .await?;
```

- Every call returns the full text (no deduplication); over 20000 characters is truncated with head and tail kept.
- The receipt ends with `[Available resources: …]`, `[Resource base: …]` and `[Available tools: …]` (the Zh pack emits these markers in Chinese). Resources are resolved relative to `location`, but the kernel does not relax `read`'s path policy — when the model needs to read skill resources, the host adds the skill directory to `FileState`'s allowed scope itself.
- When a skill is not found or arguments are invalid, the error is returned per the soft-error pattern with the failure fact, cause and "Next I should" (`tools::error` template).

### MCP Manifest

`ratom::mcp::discover(workdir)` reads `mcpServers` along `.agents/mcp.json` → `~/.agents/mcp.json` (project overrides user) and returns only the manifest; it starts no subprocesses and makes no network requests. Ecosystem packages implement `McpToolProvider::build(&config)` to produce a `ToolExecutor`, which can be injected via `Agent::executor(...)` to bring remote tools into the kernel; only `enabled_servers()` should be connected.

## 15. Common Pitfalls

1. Repeated `.on_event` keeps only the last one; fan out multiple consumers inside a single closure.
2. `MessageAppended` cannot be used as a commit; persistence goes only through `Session`.
3. In multi-turn conversations the previous `messages` already contain system, so do not call `.system()` again.
4. Tool output enters the context and is resent every turn, so tools truncate their own output; the kernel then applies a 25000-character fallback.
5. After asking a human do not resend the original question: append `Message::tool(&req.tool_call_id, …)` then `Agent::resume(…)`.
6. Strict endpoints (DeepSeek and the like) are sensitive to tool pairing; do not bypass the kernel to assemble requests yourself.
7. After injecting `.registry(...)` you must `unregister` yourself, otherwise the entry stays in the table forever.
8. `RATOM_THINKING=0` / `.thinking(false)` only **omits** `enable_thinking`, which does not mean every endpoint stops thinking. On local Ollama `0.40.25`: on `/v1/chat/completions` both `enable_thinking:false` and top-level `think:false` (the latter is a native `/api/chat` key) failed to clear reasoning; the effective switch on that `/v1` endpoint is `reasoning_effort:"none"`, which zeroes reasoning when sent via `ModelParams.extra` (CLI: `RATOM_EXTRA_JSON='{"reasoning_effort":"none"}'`). Do not treat "`enable_thinking` not sent" as "the model did not think"; go by whether `reasoning_content` is actually empty. For endpoint/version/model differences see `CLI.md`.

## 16. WASM

- `cargo check --target wasm32-unknown-unknown --lib` compiles; on wasm the transport layer uses the browser `fetch` + `ReadableStream`, with `AbortController` handling timeouts and cancellation.
- `Bash` does not exist on the wasm target (the browser has no shell); `file` / `ask_user` / `toolkit`, `skill::fs` and `mcp` file discovery are likewise native-only; the kernel, the SSE transport layer and the cross-platform tool components (`tools::error` / `hash` / `state` / `path`, plus `task` under the `tools` feature, as well as the `skill` protocol and `mcp` config parsing) compile to `wasm32`.
- The wasm backend of `getrandom` requires `--cfg getrandom_backend="wasm_js"`; the repository's `.cargo/config.toml` already sets it, and hosts pulling it in themselves must set it too.
- Browser direct access to a model endpoint requires the endpoint to allow cross-origin requests (Ollama: `OLLAMA_ORIGINS='*'`), or the host goes through a same-origin proxy.
- On wasm the event stream and transport layer can drive the DOM directly: streaming append, connection failure / HTTP error / SSE error frame / mid-stream abort all wrap up normally.

## 17. Scope Boundaries

The following capabilities are explicitly not part of ratom:

- Context compression: conversation history is append-only, never truncated, evicted or rewritten. Vendor KV/prefix caches assume immutable history; token control happens only before entering history (budgets, caps, duplicate-call gates)
- Multi-vendor SDKs: one protocol is built in (OpenAI-compatible SSE); other backends implement the `Llm` trait

## 18. Model-Facing Text

Text sent to the model comes in two sets, English (`Lang::En`) and Chinese (`Lang::Zh`): tool descriptions, `description` fields in parameter schemas, error receipts, result markers (things like `[N entries]`, `…truncated …`). English by default; one chained call switches to Chinese:

```rust
let out = Agent::ask("…").tool(Bash::new()).use_zh().run().await?;
```

- The language is decided at construction time and used by every later `run()`; there is no runtime hot-switching.
- The library does not infer "which model goes with which language": model naming, gateway rewriting and the arrival of new models are application-side knowledge; the library only provides two sets of text and one switch. Chinese models call `use_zh()`, English models do not.
- A custom `Tool`'s `description(&self, lang)` / `parameters(&self, lang)` receive `Lang`; the implementation decides whether to provide two sets.
- CLI output, `Error`'s `Display` and logs are host-facing, do not enter the model context, and are not bilingual.

For the design rationale see `docs/DESIGN-LANG.md`.

## 19. Complete Runnable Examples

### 19.1 Minimal main program: system prompt, history, tools, events, control plane and outcomes

```rust
use ratom::{Agent, Bash, Event, Message, Outcome, Registry};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let registry = Registry::new();
    let run_id = "usage-demo-1";

    // Pre-registered as Pending; the kernel takes over as Running at run time and settles to a terminal state at the end.
    let handle = registry.register(run_id)?;

    let out = Agent::ask("Use bash to list the files in the current directory, then summarize briefly")
        .system("You are a concise assistant; use the bash tool when you need to inspect files or run commands.")
        .history([Message::user(
            "Previous turn: we are looking into this project's directory structure.",
        )])
        .tool(Bash::new())
        .registry(registry.clone())
        .run_id(run_id)
        .on_event(|event| match event {
            Event::ToolExecStart { name, args, .. } => {
                println!("[event] tool execution started {name}: {args}");
            }
            Event::ToolExecEnd {
                name,
                success,
                result,
                error,
                ..
            } => {
                let status = if success {
                    "ok".to_string()
                } else {
                    format!("failed: {}", error.unwrap_or_default())
                };
                println!(
                    "[event] tool {name} finished ({status}), result {} chars",
                    result.len()
                );
            }
            Event::TokenUsage {
                iteration,
                usage,
                duration,
            } => {
                println!("[event] iteration {iteration} usage: {usage:?}, took {duration:?}");
            }
            Event::LoopEnd { iteration } => println!("[event] iteration {iteration} loop ended"),
            _ => {}
        })
        .run()
        .await?;

    match &out {
        Outcome::Answer { text, .. } => println!("\nanswer: {text}"),
        Outcome::Stopped {
            request, detail, ..
        } => match (request, detail) {
            (Some(req), _) => println!("\nneeds an answer: {req:?}"),
            (None, Some(reason)) => println!("\naborted: {reason}"),
            (None, None) => println!("\nstopped"),
        },
    }

    // All three outcomes carry the complete context, usage and run ID.
    println!("stop reason: {:?}", out.stop());
    println!("run ID: {}", out.run_id());
    println!("total usage: {:?}", out.usage());
    println!("message count: {}", out.messages().len());

    // The kernel never removes terminal entries automatically; the host reads them as needed and then cleans up.
    handle.done().await;
    println!("registry status: {:?}", handle.status());
    registry.unregister(run_id);

    Ok(())
}
```

### 19.2 File session persistence: complete `FileSession` implementation

```rust
use std::error::Error;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use ratom::{Agent, Bash, Error as RatomError, Identity, Message, Outcome, Session, SessionId};

/// A file session: `get` reads everything, `append` appends one line.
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
        // Thinking content is not echoed back: strip it before persisting (edit the clone, not the one the kernel holds).
        let mut stored = msg.clone();
        stored.reasoning = None;
        let line = serde_json::to_string(&stored)
            .map_err(|e| RatomError::State(format!("failed to serialize message: {e}")))?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| RatomError::State(format!("failed to open session file: {e}")))?;
        writeln!(file, "{line}").map_err(|e| RatomError::State(format!("failed to write session: {e}")))?;
        file.flush()
            .map_err(|e| RatomError::State(format!("failed to flush session: {e}")))?;
        self.messages.push(stored);
        Ok(())
    }

    fn get(&mut self) -> Result<Vec<Message>, RatomError> {
        Ok(self.messages.clone())
    }
}

/// Read the session file line by line; a missing file counts as an empty session.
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

    let mut agent = Agent::ask("Hello, introduce yourself in one sentence").tool(Bash::new());
    // If the history already has system, do not set it again to avoid duplication.
    if !has_system {
        agent = agent.system("You are a concise assistant.");
    }

    let out = agent.run_with(&mut session).await?;

    match out {
        Outcome::Answer { text, usage, .. } => {
            println!("{text}\n\n[usage] {usage:?}");
        }
        Outcome::Stopped {
            request, detail, ..
        } => match (request, detail) {
            (Some(req), _) => println!("needs an answer: {req:?}"),
            (None, Some(reason)) => println!("aborted: {reason}"),
            (None, None) => println!("stopped"),
        },
    }
    Ok(())
}
```

Two rules: persisting is the job of `Session::append`, do not persist with `on_event` (persisting entry by entry equals committing entry by entry, and a failed turn leaves dirty data); when the history already contains `system`, do not call `.system(...)` again.
