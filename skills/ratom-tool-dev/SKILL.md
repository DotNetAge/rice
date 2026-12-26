---
name: ratom-tool-dev
description: >
  Write custom tools for ratom: implement the Tool trait, return ToolResult (text / images / request) or Err,
  validate parameters, read RunCx injected values, cooperate with cancellation, send authorization requests,
  use Toolbox or a custom ToolExecutor, and wrap the built-in Bash tool. Use when adding or modifying a ratom
  tool, debugging a tool that is never called, tool failure feedback, or the authorization request flow;
  triggers: custom tool, Tool trait, ToolResult, ToolExecutor, Toolbox, ask_user, permission,
  parameter schema, Bash, ratom tool.
metadata:
  name_zh: Ratom 工具开发
  version: "1.0.0"
  author: Ray
---

# Ratom Tool Development Guide

A tool declares its name, description, JSON Schema and async execution logic through the `Tool` trait, and returns `ToolResult` (text / images / ask-user request) or `Err` (failure feedback to the model). For the full explanation and examples see [references/tool-guide.md](references/tool-guide.md).

## When to Use

- Adding a custom `Tool` to `ratom`
- A tool needs to read host configuration, cooperate with cancellation, time out, or request human authorization
- Implementing or troubleshooting a custom `ToolExecutor`, `Toolbox` registration and tool dispatch
- Wrapping or constraining the built-in `Bash` tool

For overall library usage, events, asking the user and restarting, `Registry`, the reference tool set `Toolkit` and the `skill`/`mcp` manifests, see the `ratom-usage` skill; dispatching and multi-Agent orchestration are not part of this library (`docs/DESIGN.md` §9); for hooks see the `ratom-hook-dev` skill.

## Core Decision Routing

### 1. Choose the Return Value First

| Scenario | Return | Kernel behavior | Event |
|---|---|---|---|
| Normal completion | `Ok(ToolResult::text(text))` | Emits `tool_exec_end(success=true, result=text)`; `text` becomes a `role=tool` message verbatim | `success=true` |
| Business / parameter / IO error | `Err(e)` | Emits `tool_exec_end(success=false, error)`; feeds the error text back to the model (`Tool failed: <e>` under the default `En` pack; the `Zh` pack selected by `Agent::use_zh()` returns a Chinese receipt); the loop continues | `success=false` |
| Human authorization or extra information needed | `Ok(ToolResult::needs_input(request))` | Emits `needs_input`, `complete`, `stop(needs_input)`; returns `Outcome::Stopped{reason: NeedsInput}` | No `tool_exec_end` |

Even when the text reports a failure, `Ok` still yields `success=true`; return `Err` when you need `success=false`. `ToolResult` carries `text` / `images` / `request`: `images` do not enter `tool_exec_end` and are appended as one user image message after the whole tool round ends; `text` longer than 25000 characters is truncated head-and-tail by the kernel as a fallback.

Model-facing text comes in two packs, `En` (default) and `Zh`: `Tool::description(&self, lang)` and `Tool::parameters(&self, lang)` receive `Lang` and decide which pack to return; at execution time use `cx.lang()` for the current run's language; the host calls `Agent::use_zh()` to switch to Chinese.

### 2. Minimal Tool Template

```rust
use async_trait::async_trait;
use ratom::{BoxError, Lang, RunCx, Tool, ToolResult};
use serde_json::{Value, json};

struct WordCount;

#[async_trait]
impl Tool for WordCount {
    fn name(&self) -> &str {
        "word_count"
    }

    fn description(&self, _lang: Lang) -> &str {
        "Count the characters and words in a text"
    }

    fn parameters(&self, _lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "The text to count"}
            },
            "required": ["text"]
        })
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let lang = cx.lang();
        let args =
            ratom::tools::args::normalize_args("word_count", lang, &self.parameters(lang), &args)?;
        let Some(text) = args.get("text").and_then(Value::as_str) else {
            return Err(ratom::tools::error::missing_param(lang, "word_count", "text").into());
        };
        let chars = text.chars().count();
        let words = text.split_whitespace().count();
        Ok(ToolResult::text(format!(
            "characters: {chars}, words: {words}"
        )))
    }
}
```

Registration: `Agent::ask("...").tool(WordCount).run().await?`.

- `Tool` requires `Send + Sync + 'static`; `execute` only receives `&self`, so use `Arc<Mutex<_>>` or atomics for state that lives across calls.
- `name` must be stable and unique; `description(lang)` and `parameters(lang)` are read by the model and must state purpose, limits and parameter format; branch on `lang` (`lang.is_zh()`) when you need both Chinese and English text.
- The top level of `parameters(lang)` is `{"type":"object","properties":{...},"required":[...]}`.
- Optionally implement `fn supports_parallel(&self) -> bool` (default `false`); return `true` only for tools that are read-only, side-effect free and never ask the user.

### 3. Parameter Validation

The kernel first parses the model's `arguments` text into a `Value`:

- Empty or all whitespace → `{}`;
- Invalid JSON → the tool is not called; the argument parse failure text is fed back (`Tool failed: could not parse arguments: <serde_json error>` under `En`; the `Zh` pack returns the same receipt in Chinese);
- Valid JSON is passed through as-is; it may be an object, array, string, number or `null`.

The tool must validate on its own:

```rust
let lang = cx.lang();
let args = ratom::tools::args::normalize_args("word_count", lang, &self.parameters(lang), &args)?;
let Some(text) = args.get("text").and_then(Value::as_str) else {
    return Err(ratom::tools::error::missing_param(lang, "word_count", "text").into());
};
```

Never use `args["x"].as_str().unwrap()`; bounds-check paths, commands, URLs and IDs; error messages must state what is missing, the allowed range and how to fix it. **All tools (including the kernel `skill`, built-in tools and custom tools) must use the three-part soft error from `tools::error` (action / cause / next step), and the first parameter of every constructor is `Lang`** — never return a bare `load failed` or `please retry` message; parameter name resolution always goes through `tools::args::normalize_args(tool, lang, &self.parameters(lang), &args)`, which normalizes keys of both the top-level and nested objects to canonical snake_case (accepting PascalCase, camelCase, underscore, hyphen, all-lowercase and all-uppercase), prefers exact matches, and reports unknown keys through `tools::error::unknown_param(lang, tool, got, suggestions)` with the closest legal parameter name and next-step guidance.

### 4. Reading RunCx and Host-Injected Values

Host: `.value(AppConfig { allowed_dir })`. Tool: `cx.get::<AppConfig>()` (keyed by type; returns `None` when not injected; a later injection of the same type overrides an earlier one).

```rust
use std::path::{Component, Path};

async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
    let lang = cx.lang();
    let args =
        ratom::tools::args::normalize_args("read_allowed", lang, &self.parameters(lang), &args)?;
    let Some(rel) = args.get("path").and_then(Value::as_str) else {
        return Err(ratom::tools::error::missing_param(lang, "read_allowed", "path").into());
    };
    let Some(cfg) = cx.get::<AppConfig>() else {
        return Err(ratom::tools::error::missing_context(lang, "read_allowed", "AppConfig").into());
    };
    let rel_path = Path::new(rel);
    if rel_path.is_absolute()
        || rel_path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(ratom::tools::error::guide(
            lang,
            "attempted to read a path outside the allowed directory",
            "the path escapes the allowed directory; the tool only reads relative paths inside the configured directory",
            "retry with a relative path inside the allowed directory",
        )
        .into());
    }
    let target = cfg.allowed_dir.join(rel_path);
    let content = std::fs::read_to_string(&target)
        .map_err(|e| ratom::tools::error::file_error(lang, "read", &target, &e))?;
    let shown: String = content.chars().take(2000).collect();
    Ok(ToolResult::text(shown))
}
```

`cx` also provides `lang()`, `run_id()`, `is_cancelled()` and `cancelled().await`. `cx.get` returns a borrow and must not be held across `await`; clone the data you need first. Use async IO or `spawn_blocking` for large files or blocking IO. `tools::error::guide(lang, action, cause, next)` outputs the English three-part text under `Lang::En`, and the equivalent Chinese three-part text under `Lang::Zh`.

### 5. Authorization Requests

```rust
use ratom::ExternalInputRequest;

Ok(ToolResult::needs_input(ExternalInputRequest::new(
    "delete_file",
    args,
    json!({"reason": "Deleting a file cannot be undone and needs user confirmation", "recoverable": true}),
)))
```

- `ExternalInputRequest::new(tool, args, details)` only describes what is being asked; `details` carries host-defined information (authorization scope, question list) and must be serializable — it crosses process and language boundaries (GUI / TUI / WebSocket). The reference tool set's `ask_user` puts the normalized `[{id, header, question, options}]` into `details.questions`.
- `request.tool_call_id` is filled in by the kernel before finishing; after a request is returned no `tool_exec_end` is sent, the remaining tools of the round do not run, and that round is not committed.
- The kernel does **not** re-run the tool: the host appends `Message::tool(&request.tool_call_id, reply.as_tool_text())` and restarts with `Agent::resume(history)`. Authorization is re-entrant — approval is recorded on the injected policy instance, and the action really executes only when the model calls again next round and `decide` hits `Allow`. There are only two replies: approve / decline (cancellation counts as decline).
- Among multiple tool calls in one assistant message, write-class and ask-user-class tools run serially (only consecutive read-only tools may run concurrently, and results are still filled back in call order); the first request ends the round, later calls have no `tool` result, and the kernel's `normalize_tool_pairs` fills them in when the endpoint requires pairing.

### 6. Cancellation and Timeout

The kernel races the tool future against the cancellation token with `select`; on cancellation the future is dropped and the run ends with `Error::Cancelled`. How a tool cooperates:

```rust
tokio::select! {
    result = do_work() => result,
    _ = cx.cancelled() => Err("the operation was cancelled".into()),
}
```

- A tool that spawns child processes must terminate the child process and its process group on cancellation or timeout.
- Cancellation does not roll back side effects that already happened; for high-risk operations send an authorization request first, then execute.
- Wrap external calls in `tokio::time::timeout` and return a readable error; do not leave timeouts to model retries.

Built-in `Bash` behavior:

| Item | Value |
|---|---|
| Name / parameters | `bash` / `command` required; optional `timeout` (seconds, max `300`), `working_dir`, `justification`, `prefix_rule` |
| Working directory | Constructor `Bash::new().work_dir(dir)` or per-call `working_dir` (per-call wins, must stay within the base directory); if neither is set, inherits the current process |
| Timeout | Constructor `timeout(d)` or per-call `timeout` (default `120s`, max `300s`); on timeout the process group is killed; with partial output it returns `Done` plus `[Timed out: killed after N s, output may be incomplete]`, with no output it returns the three-part `command_timeout` |
| Output limit | `262144` bytes; truncation marker `[output exceeded the 262144-byte limit and was truncated; dropped N bytes]` |
| Output merging | `stdout` first, then `stderr`, concatenated |
| Failure | Non-zero exit code returns `Err`, first line `Command exited with code <code>`, then the full output, then cause and next step (`tools::error::command_failed`) |
| Cancellation | Returns the three-part `error::cancelled(cx.lang(), "bash")` and kills the process group |
| Environment injection | Constructor `Bash::with_env([("FOO", "bar")])` appends/overrides; inherits the current process by default |
| Waiting | `try_wait` polling (5→50ms backoff); does not use `Child::wait()` (it depends on the exit notification being delivered to the runtime, and in practice gets dragged out to the timeout value); output reading ends on "exit flag + 300ms grace period" instead of waiting for pipe EOF |
| Safety | No command allowlist; `working_dir` is not a sandbox; when authorization gating is needed, wrap it in a custom `Tool` that sends the request before executing |
| Platform | Native only; WASM does not compile `bash` or the file tools (`tools::error` is cross-platform) |

### 7. Registration, Toolbox and Custom Executor

- `.tool(...)` registers into the built-in `Toolbox`: indexed by name, a later registration with the same name overrides an earlier one; `specs(lang)` is sorted by name.
- `.executor(...)` replaces the built-in `Toolbox`, and tools registered through `.tool()` are ignored; a custom executor's `tools(lang)` returns empty by default and `supports_parallel(name)` returns `false` by default, so the model sees no tools / gets no concurrency.
- An unregistered tool name returns an error (`ratom: tool is not registered "<name>"` under the default `En` pack; the `Zh` pack selected by `use_zh()` returns a Chinese receipt).

```rust
use ratom::{Lang, ToolExecutor, ToolSpec, Toolbox};

struct LoggingExecutor {
    inner: Toolbox,
}

#[async_trait]
impl ToolExecutor for LoggingExecutor {
    async fn execute(&self, cx: &RunCx, name: &str, args: Value) -> Result<ToolResult, BoxError> {
        println!("[executor] {name} {args}");
        self.inner.execute(cx, name, args).await
    }

    fn tools(&self, lang: Lang) -> Vec<ToolSpec> {
        self.inner.tools(lang)
    }

    // Parallel execution is off by default; declare it per name when needed.
    fn supports_parallel(&self, name: &str) -> bool {
        self.inner.supports_parallel(name)
    }
}
```

`Toolbox` itself implements `ToolExecutor`, so it can be passed directly as `.executor(toolbox)`.

### 8. Testing Tools

`RunCx::new` is a crate-internal API and cannot be constructed from outside; there are two offline testing routes:

1. Extract parameter validation, path checks and output formatting into plain functions and unit-test them.
2. Drive `Agent` with a custom `Llm` that returns a fixed sequence of `Chunk`s: the first round returns several `Chunk::ToolCall(ToolCallDelta { index, id: Some(..), name: Some(..), arguments: Some(..) })` plus `Chunk::Done`, and after the reply is supplied and the run restarted, the second round returns `Chunk::Content` plus `Chunk::Done`. For a complete runnable program (including `ScriptedLlm` and "stop → supply reply → restart") see `references/tool-guide.md` Section 13.

### 9. Easy-to-Miss Details

1. Invalid JSON arguments never reach `execute`; the tool cannot compensate internally.
2. `args` may be any JSON type; indexing directly or calling `unwrap` will panic.
3. On cancellation the future is dropped, so async cleanup cannot rely on `Drop` alone.
4. `Bash` has no command allowlist; route high-risk commands through a custom tool that sends an authorization request first.

## References and Verification

- Full protocol, Bash details, custom executors, scripted-model testing and a complete runnable program: `references/tool-guide.md` (the complete program is in Section 13)
- Self-check: `cargo check`; for offline verification drive a scripted `Llm` (template in `references/tool-guide.md` Section 11) — no model endpoint needed

## Discipline Boundaries

- No panics such as `unwrap()`, out-of-bounds indexing or division by zero; the kernel has a `catch_unwind` fallback, but after a panic the future is dropped and the fallback is not permission.
- Never treat paths, commands, URLs or identifiers supplied by the model as trusted input.
- Never perform irreversible side effects before authorization; authorization must happen before the action.
- Never ignore cancellation: long-running tools must check `cx.is_cancelled()` or await `cx.cancelled()`.
- Never block on long synchronous IO inside a tool; use async IO or `spawn_blocking`.
- Never rely on `Ok(ToolResult)` to trigger failure events; express failure semantics with `Err`.
- Never assume `.tool(...)` still takes effect in `.executor(...)` mode.

### Failure Modes (Symptom → Cause → Action)

| Symptom | Cause | Action |
|---|---|---|
| The tool is never called at all | Argument JSON is invalid, or the tool name is not registered | Check the model output and the `tools(lang)` definition; align `name` |
| The model cannot see the tool | `.executor` ignores `.tool`, or `tools(lang)` returns empty | Switch back to `.tool()`, or have `tools(lang)` return complete `ToolSpec`s |
| The tool fails but `success=true` | Returned `Ok(ToolResult)` instead of `Err` | Return `Err(...)` instead |
| The action is not executed after the reply is supplied | The kernel does not re-run that tool | Have the host perform the action when approving and write it into `Message::tool`, or rely on re-entrant authorization |
| External tests cannot construct `RunCx` | `RunCx::new` is a crate-internal API | Drive `Agent` with a custom `Llm`, or extract plain functions for unit tests |
| Tool results blow up the context | Output is not truncated and is resent every round | Truncate the output and tell the model it was truncated |
| Child processes linger after cancellation | The process group was not terminated | Kill the process group in the cancel/timeout branch and wait for exit |
