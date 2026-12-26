---
updated: 2026-12-26
---
## Contents

- 1. Where Tools Sit in the Loop [L33-L45]
- 2. Minimal Tool Template [L46-L113]
  - 2.1 The Five Methods [L100-L113]
- 3. Return Value: One Type, Three Ingredients [L114-L178]
  - 3.1 `ToolResult { text, images }` [L118-L125]
  - 3.2 `request: Some(ExternalInputRequest)` — Asking a Human to Answer [L126-L148]
  - 3.3 `Err(BoxError)` [L149-L178]
- 4. Parameter Parsing [L179-L204]
- 5. Reading the Runtime Context `RunCx` [L205-L288]
- 6. Cancellation and Timeout [L289-L307]
- 7. Registration and Executors [L308-L387]
  - 7.1 `.tool(...)` and the Built-in `Toolbox` [L310-L338]
  - 7.2 Custom `ToolExecutor` [L339-L387]
- 8. Built-in `Bash` Tool [L388-L418]
- 9. Reference Tool Set (the `tools` Feature) [L419-L447]
- 10. Authoring Recommendations [L448-L460]
- 11. Testing Tools [L461-L490]
- 12. Common Pitfalls [L491-L504]
- 13. Complete Runnable Program (Stop → Supply Reply → Restart) [L505-L624]
# Tool Development Guide

Explains how to write custom tools for `ratom`: the `Tool` protocol, the three ingredients of the return value, parameter validation, context access, cancellation, authorization requests, `Toolbox` and custom `ToolExecutor`, plus a complete runnable program.

> Scope: `Tool::execute -> Result<ToolResult, BoxError>`, the kernel's image channel / result fallback / read-only concurrency, `bash`'s `justification` and `prefix_rule`, the three-part receipts from `tools::error`, and full-level parameter normalization in `tools::args`. The `tools` feature provides six file tools, `Toolkit` and `task_write` / `task_list` / `ask_user`; `skill` (kernel `src/skill.rs`) on native discovers `.agents/skills` → `~/.agents/skills` by default, and injecting a `SkillRegistry` from the host overrides that; `mcp` only parses the `.agents/mcp.json` → `~/.agents/mcp.json` manifest, and the client runtime belongs to the ecosystem package. Dispatching and multi-Agent orchestration are not part of this library (`DESIGN.md` §9).

Related documents (all inside the ratom repository): `docs/USAGE.md` (library usage), `docs/HOOK_GUIDE.md` (hooks), `docs/DESIGN.md` (design), `docs/DESIGN-TOOLS.md` (reference tool set).

## 1. Where Tools Sit in the Loop

Each round the kernel hands the model's `tool_calls` to `ToolExecutor` in order; consecutive read-only tools (`supports_parallel=true`) may run concurrently, with results and events still filled back in the original call order, while write-class and ask-user-class tools stay serial:

1. The kernel first parses the `arguments` text from the model with `serde_json`; empty or all whitespace is treated as `{}`, and invalid JSON means the tool is not called and a failed tool result is generated directly.
2. It calls `executor.execute(cx, name, args)`; the execution races against the cancellation token and is wrapped in a panic fallback (`catch_unwind`).
3. What happens next is decided by the returned `ToolResult` or error (the three ingredients share one exit):
   - `Ok(ToolResult { text, images, request: None })`: emits `ToolExecEnd { success: true, result: text }`, writes `text` verbatim into the context as a `role=tool` message, and continues to the next tool or the next round; `images` are stashed and appended as one user image message after the whole tool round ends (they do not enter `ToolExecEnd`).
   - `Ok(ToolResult { request: Some(req), .. })`: emits `ToolExecStart`, `NeedsInput`, `Complete`, `Stop(needs_input)` and returns `Outcome::Stopped { reason: NeedsInput, request: Some(req), .. }`; the remaining tools of this round do not run and no `ToolExecEnd` is emitted (stashed images are appended to the context before the early exit).
   - `Err(e)`: emits `ToolExecEnd { success: false, error: Some(e.to_string()) }`, writes `Tool failed: <e>` into the context as a `role=tool` message (the `Zh` pack writes a Chinese receipt instead), and the loop continues.

A tool returning `Err` neither ends the run nor makes `run()` return `Err`; it is feedback to the model, which can fix its arguments or try another approach.

## 2. Minimal Tool Template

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

Registration:

```rust
let out = Agent::ask("Count the characters and words in 'hello rust world'")
    .tool(WordCount)
    .run()
    .await?;
```

### 2.1 The Five Methods

| Method | Purpose | Notes |
|---|---|---|
| `name(&self) -> &str` | Tool name used when the model calls it | Stable and unique; in `Toolbox` a later registration with the same name overrides an earlier one; `ToolSpec`s are sorted by name |
| `description(&self, lang: Lang) -> &str` | Tool purpose text, picked by `lang` and sent to the model | State "what it does, when to use it, what the limits are"; the model decides whether to call based on this; branch on `lang.is_zh()` for the Chinese/English pair |
| `parameters(&self, lang: Lang) -> Value` | Parameter definition in JSON Schema form | Top level should be `{"type": "object", "properties": {...}, "required": [...]}`; standard JSON Schema fields are safest |
| `async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError>` | Executes the tool | Must validate `args` itself; no `unwrap`; return recoverable failures via `Err`; take the run language from `cx.lang()` |
| `fn supports_parallel(&self) -> bool` (default `false`) | Declares whether it may run concurrently with other read-only tools in the same round | Only read-only, side-effect free tools that never ask the user return `true`; write-class and ask-user-class stay `false` |

`Lang` has only two values, `En` (default) and `Zh`; the host calls `Agent::use_zh()` to switch to Chinese. Tool descriptions, the `description` field of parameter schemas, `tools::error` receipts and result markers all pick the corresponding pack by `Lang`.

`Tool` requires `Send + Sync + 'static`, and tool instances are moved into `Agent`. When state must persist across calls, use interior mutability (`Arc<Mutex<_>>`, atomics, etc.) and do not rely on `&mut self` (`execute` only gets `&self`).

## 3. Return Value: One Type, Three Ingredients

`Tool::execute` has only one success shape, `Ok(ToolResult)`, and one recoverable failure, `Err(BoxError)`. The three fields of `ToolResult` are ingredients, not three variants.

### 3.1 `ToolResult { text, images }`

- `text` and `images`: `text` is sent to the model verbatim as the tool result; `ToolExecEnd`'s `success` is always `true` and `result` is `text` (without images).
- `images` are visual attachments (`ImageData { mime, data }`, `data` is base64): the kernel appends one user image message after the whole tool-call round ends; `ToolExecEnd` carries no images, and the host reads them from `Outcome.messages`. The text branch must tell the model that "the images are in the message immediately following this one".
- Even when the text reports a business failure, the event layer still says `success=true`; if you want `success=false`, return `Err`.
- Output enters the context and is resent on every following round, so keep it lean; truncate long output yourself and say that it was truncated. The kernel keeps the head and tail of `text` longer than 25000 characters (inserting `…truncated N characters; narrow the range and retry…` in the middle under `En`; the `Zh` pack inserts a Chinese marker) and leaves `images` untouched.
- An empty string is legal; the model receives an empty result.

### 3.2 `request: Some(ExternalInputRequest)` — Asking a Human to Answer

When a tool needs external input (human authorization, extra information), put the request into the result and return it; **do not block and wait**:

```rust
use ratom::ExternalInputRequest;

async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
    Ok(ToolResult::needs_input(ExternalInputRequest::new(
        "delete_file",
        args,
        json!({"reason": "Deleting a file cannot be undone and needs user confirmation", "recoverable": true}),
    )))
}
```

- `ExternalInputRequest::new(tool, args, details)` only describes what is being asked; `details` carries host-defined information (authorization scope, question list, etc.) and must be serializable — it crosses process and language boundaries (GUI / TUI / WebSocket). `ask_user` puts the normalized `[{id, header, question, options}]` into `details.questions`.
- `tool_call_id` is empty at construction and filled in by the kernel before finishing with the corresponding `tool_calls[i].id`.
- After the request is returned, the kernel finishes this run normally right away: `Outcome::Stopped { reason: NeedsInput, request: Some(req), .. }`; no `ToolExecEnd` is sent, the remaining tools of the round do not run, and the round is not committed.
- How the host supplies the reply: append `Message::tool(&req.tool_call_id, reply.as_tool_text())` to a copy of `out.messages()`, then restart with `Agent::resume(history)`. For the complete flow see Section 13 of this guide and Section 8 of the `ratom-usage` skill.

The request is meant for tools where "a human must decide whether to allow it"; do not use `std::thread::sleep` or polling to wait for external input, because that occupies the loop and cannot be cancelled.

### 3.3 `Err(BoxError)`

Cases that return `Err`:

- Missing parameters, wrong types, out-of-range values;
- Missing files, failed commands, failed network requests;
- Insufficient permission, path escape, rejection by business rules;
- Any situation where this call must be aborted and the model must see why.

The kernel turns the error into an error receipt back to the model (default English pack: `Tool failed: <error Display>`; the `Zh` pack returns a Chinese receipt) and emits `ToolExecEnd { success: false, error: Some(...) }`. Error messages should say "what went wrong and how the model can fix it" — for example `missing the text parameter (must be a string)` is more useful than `invalid args`.

Built-in tools (including `bash`) uniformly build three-part receipts through `tools::error` (action / cause / next step; the cause line may be omitted when the cause is the error itself), and the first parameter of every constructor is `Lang`. Custom tools follow this format:

```text
I called read without the required parameter "file_path".
Next I should: fill in file_path as documented by the tool and call it again.
```

Under `Lang::En` the same template outputs the English three-part text above (`I ...\nCause: ...\nNext I should: ...`); under `Lang::Zh` it outputs the equivalent Chinese three-part text.

Note the distinction:

| Scenario | Return | What the model sees | Event `success` |
|---|---|---|---|
| Normal completion | `Ok(ToolResult::text(text))` | `text` | `true` |
| Business rejection / parameter error | `Err(e)` | `Tool failed: <e>` | `false` |
| Human answer needed | `Ok(ToolResult::needs_input(request))` | This run finishes; waits for the host to supply the reply | No `ToolExecEnd` |

Tools MUST avoid panics themselves; the kernel uses `futures::FutureExt::catch_unwind` as a fallback, turning a panic into error text with a "next step" sent back to the model without interrupting the run — but the fallback is not permission: `unwrap()`, out-of-bounds indexing and division by zero are still defects.

## 4. Parameter Parsing

Parameter handling has two layers:

1. The kernel first parses the model's `arguments` string into a `Value`:
   - Empty or all whitespace → `{}`;
   - Invalid JSON → the tool is not called; `Tool failed: could not parse arguments: <serde_json error>` is fed back (the `Zh` pack feeds back the same receipt in Chinese);
   - Valid JSON → passed to `execute` as-is (it may be an object, array, string, number or `null`; do not assume it must be an object).
2. The tool extracts fields from the `Value` and validates types itself:

```rust
async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
    let Some(text) = args.get("text").and_then(Value::as_str) else {
        return Err("missing the text parameter (must be a string)".into());
    };
    // ...
}
```

Recommendations:

- Check each required parameter one by one; return a clear `Err` for both missing and mistyped values.
- Give optional parameters default values and validate ranges (e.g. timeout seconds cannot be negative, counts cannot be huge).
- Do not trust paths, commands, URLs or identifiers supplied by the model; tools touching the filesystem or network must bounds-check (see the example in the next section).
- Keep the parameter schema as simple as possible; complex structures (nested objects, arrays) are costly to parse and the model errs more easily.

## 5. Reading the Runtime Context `RunCx`

The `&RunCx` passed to `execute` provides:

| Method | Purpose |
|---|---|
| `cx.get::<T>()` | Reads a value the host injected via `.value(v)`; keyed by type, returns `None` when not injected |
| `cx.lang()` | Model-facing text language for this run (`Lang::En` / `Lang::Zh`), used for `description`/`parameters`/`tools::error` |
| `cx.run_id()` | ID of this run instance |
| `cx.is_cancelled()` | Whether cancellation has been requested |
| `cx.cancelled().await` | Waits for cancellation to happen (can be awaited multiple times) |

Injection example (host side):

```rust
struct AppConfig {
    allowed_dir: std::path::PathBuf,
}

let out = Agent::ask("Read Cargo.toml")
    .tool(ReadFile)
    .value(AppConfig { allowed_dir: std::env::current_dir()? })
    .run()
    .await?;
```

The tool side reads it and bounds-checks:

```rust
use std::path::{Component, Path};

struct ReadFile;

#[async_trait]
impl Tool for ReadFile {
    fn name(&self) -> &str { "read_file" }
    fn description(&self, _lang: Lang) -> &str { "Read a text file inside the allowed directory (returns at most 2000 characters)" }
    fn parameters(&self, _lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path relative to the allowed directory"}
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let lang = cx.lang();
        let args =
            ratom::tools::args::normalize_args("read_file", lang, &self.parameters(lang), &args)?;
        let Some(rel) = args.get("path").and_then(Value::as_str) else {
            return Err(ratom::tools::error::missing_param(lang, "read_file", "path").into());
        };
        let Some(cfg) = cx.get::<AppConfig>() else {
            return Err(ratom::tools::error::missing_context(lang, "read_file", "AppConfig").into());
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
        let total = content.chars().count();
        let shown: String = content.chars().take(2000).collect();
        let suffix = if total > 2000 { "\n[content too long, truncated]" } else { "" };
        Ok(ToolResult::text(format!("{shown}{suffix}")))
    }
}
```

- `RunCx` is constructed and passed in by the kernel; external code cannot construct it itself (`RunCx::new` is a crate-internal API). For offline tests drive `Agent` with a custom `Llm`, see Section 11.
- A later injection of the same type overrides an earlier one; `cx.get` returns a borrow and must not be held across `await` (clone the data you need first).
- `std::fs::read_to_string` in the example above is blocking IO; reading large files on a single-threaded runtime occupies the thread, so production tools can switch to async IO or `tokio::task::spawn_blocking`.

## 6. Cancellation and Timeout

While a tool executes, the kernel races against the cancellation token with `select`: once cancelled, the tool future is dropped and the loop ends with `Error::Cancelled`. Tools should cooperate as much as possible:

- Check `cx.is_cancelled()` before executing or inside long loops;
- When waiting for external resources, race against `cx.cancelled()`, for example:

```rust
tokio::select! {
    result = do_work() => result,
    _ = cx.cancelled() => Err("the operation was cancelled".into()),
}
```

- A tool that has spawned child processes should terminate the child and its process group on cancellation or timeout to avoid leftovers; the built-in `Bash` kills the process group.
- Cancellation is cooperative: once the future is dropped, external side effects that already happened are not rolled back; high-risk operations should send an authorization request first and execute only after the host confirms.

Timeouts are the tool's own responsibility: `Bash` defaults to `120s` (adjusted via the constructor `Bash::timeout` or a per-call `timeout`, capped at `300s`); if a custom tool makes external calls, wrap them in `tokio::time::timeout` and return a readable error (e.g. `I timed out while running the command; it did not finish within 2 seconds.\nNext I should: split the command into smaller steps and retry.`), rather than leaving timeouts to luck on model retries.

## 7. Registration and Executors

### 7.1 `.tool(...)` and the Built-in `Toolbox`

```rust
let out = Agent::ask("...")
    .tool(WordCount)
    .tool(ReadFile)
    .tool(DeleteFile)
    .value(AppConfig { allowed_dir: std::env::current_dir()? })
    .run()
    .await?;
```

- Each `.tool()` boxes the tool and stores it in `Agent`; at `run()` time they are registered into the built-in `Toolbox` in order.
- `Toolbox` is indexed by name, and a later registration overrides an earlier one with the same name; `specs(lang)` sorts by name before sending to the model.
- An unregistered tool name returns an error (English pack `ratom: tool is not registered "<name>"`; the `Zh` pack returns a Chinese receipt), and the kernel feeds it back to the model as an ordinary tool error.

Using `Toolbox` directly:

```rust
let mut toolbox = Toolbox::new();
toolbox.register(WordCount).register(ReadFile);
let specs = toolbox.specs(Lang::Zh); // Vec<ToolSpec>, sorted by name
if let Some(tool) = toolbox.get("word_count") {
    println!("{}", tool.description(Lang::Zh));
}
```

`Toolbox` also implements `ToolExecutor`, so it can be passed directly as `.executor(toolbox)`.

### 7.2 Custom `ToolExecutor`

Implement `ToolExecutor` when you need dynamic routing, logging, rate limiting, loading tools from a database, or taking over tool definitions:

```rust
use async_trait::async_trait;
use ratom::{BoxError, Lang, RunCx, ToolExecutor, ToolResult, ToolSpec, Toolbox};

struct LoggingExecutor {
    inner: Toolbox,
}

#[async_trait]
impl ToolExecutor for LoggingExecutor {
    async fn execute(&self, cx: &RunCx, name: &str, args: Value) -> Result<ToolResult, BoxError> {
        println!("[executor] calling {name} with args {args}");
        self.inner.execute(cx, name, args).await
    }

    fn tools(&self, lang: Lang) -> Vec<ToolSpec> {
        self.inner.tools(lang)
    }

    // Custom executors do not support concurrency by default; declare it per name when needed, and the kernel only runs consecutive read-only batches concurrently.
    fn supports_parallel(&self, name: &str) -> bool {
        self.inner.supports_parallel(name)
    }
}
```

Usage:

```rust
let mut inner = Toolbox::new();
inner.register(WordCount).register(ReadFile);
let out = Agent::ask("...")
    .executor(LoggingExecutor { inner })
    .run()
    .await?;
```

Key points:

- Once `.executor(...)` is injected, the built-in `Toolbox` is no longer created and tools registered via `.tool()` are ignored (no error, and they are not sent to the model).
- The `Vec<ToolSpec>` returned by `tools(lang)` is exactly the tool definition sent to the model; the default implementation returns empty, so the model sees no tools. A custom executor must return the complete definitions itself.
- `supports_parallel(name)` returns `false` (serial) by default; only consecutive calls that declare `true` run concurrently, and results are still filled back in call order.
- `execute()` must dispatch by name itself; for unknown names, returning the same error text as the built-in is recommended (English pack `ratom: tool is not registered "<name>"`; the `Zh` pack returns a Chinese receipt).
- `ToolExecutor` requires `Send + Sync + 'static`; the executor moves with `Agent` and cannot borrow local data.

## 8. Built-in `Bash` Tool

```rust
use std::time::Duration;
use ratom::Bash;

let bash = Bash::new()
    .work_dir("/path/to/project")
    .timeout(Duration::from_secs(30));
```

| Item | Behavior |
|---|---|
| Tool name | `bash` |
| Parameters | `command` (required); optional `timeout` (seconds, max `300`), `working_dir` (must be within the base directory), `justification`, `prefix_rule` |
| Parameter validation | Missing `command` → three-part `missing_param`; blank → three-part `invalid_value` |
| Execution | `bash -c <command>` |
| Working directory | Constructor `work_dir` or per-call `working_dir` (per-call wins, must be within the base directory); if neither is set, inherits the current process |
| Default timeout | Constructor `timeout` (default `120s`), overridden by per-call `timeout`, finally capped at `300s`; on timeout the whole process group is terminated |
| Timeout behavior | With partial output: returns `Done` with `[Timed out: killed after N s, output may be incomplete]`; with no output: three-part `command_timeout` |
| Output limit | `256 KiB` (`262144` bytes), dropped while reading so the excess never occupies memory, marked at the end with `[output exceeded the 262144-byte limit and was truncated; dropped N bytes]` |
| Failure detection | Non-zero exit code returns `Err`, first line `Command exited with code <code>`, then the full output, then cause and next step (`tools::error::command_failed`) |
| Cancellation | Watches `cx.cancelled()`, kills the process group on cancellation and returns the three-part `error::cancelled(cx.lang(), "bash")` |
| Environment injection | Constructor `Bash::with_env([("FOO", "bar")])` appends/overrides child process environment variables; inherits the current process by default |
| Waiting | `try_wait` polling (5→50ms backoff), not `Child::wait()`: the latter relies on the exit notification being delivered to the current runtime and gets dragged out to the timeout value in multi-runtime scenarios |
| Shutdown | Output reading does not wait for pipe EOF: after the child exits it drains for at most another 300ms, avoiding a grandchild holding the write end and never finishing |
| Platform | Native targets only; WASM targets do not compile `bash`, `file`/`ask_user`/`toolkit`, but `tools::error` and `task` are cross-platform |
| Safety | No command allowlist validation, commands from the model are executed directly; `working_dir` is not a sandbox (`cd ..` or absolute paths inside the command can still escape); when authorization gating is needed, wrap it in a custom `Tool` that returns the authorization request before executing |

`stdout` and `stderr` are concatenated in order and returned as the result text (`stdout` first, then `stderr`, with no guarantee of interleaving by time). On a non-zero exit code the first line of the error text is `Command exited with code <code>`, followed by the full output: the reason a command failed (compile error, permission denied, missing path) is in the output, and giving only the exit code would make the model guess blindly and retry; append cause and next step after the output. `justification` and `prefix_rule` are passed to the host approval UI in `request.details` when `Prompt` is used.

## 9. Reference Tool Set (the `tools` Feature)

`DESIGN-TOOLS.md` is the complete specification of the reference tool set; this section only lists the entry points. The `tools` feature is off by default; when enabled, assemble it in one step through `Toolkit`:

```rust
use std::sync::Arc;
use ratom::tools::{MemoryFileState, Preset, Toolkit};
use ratom::tools::state::{FileState, TaskStore};
use ratom::tools::memory::MemoryTaskStore;

let agent = Toolkit::new(workdir)
    .file_state(Arc::new(MemoryFileState::new()) as Arc<dyn FileState>)
    .tasks(Arc::new(MemoryTaskStore::new()) as Arc<dyn TaskStore>)
    .preset(Preset::Full)
    .install(Agent::ask("Organize the todos in this project"));
```

| Preset | Registered tools |
|---|---|
| `Preset::Minimal` | `bash` `read` `write` `edit` |
| `Preset::Standard` (default) | Minimal + `ls` `grep` `glob` |
| `Preset::Full` | Standard + `task_write` `task_list` `ask_user` + `skill` (11 tools); on native, if `skills(registry)` is not injected it discovers by community convention automatically and injection overrides it; on wasm it is skipped when not injected |

- **File-class**: `ls` `read` (supports image reading, requires `with_image_reading(true)`) `grep` `glob` are read-only and declare `supports_parallel() = true`; `write` `edit` validate before writing (when `FileState` is injected), hard-reject protected paths, and route writes outside the working directory through the three-state `PermissionPolicy`. Limits are centralized in `FileLimits` (each character budget 20000, below the kernel's `TOOL_RESULT_MAX_CHARS = 25000`).
- **Task-class** (`task_write` / `task_list`): replaces the whole list (no ids, no state machine), and the receipt gives only a summary; when `TaskStore` is not injected it returns a `missing_context` guidance error. `Toolkit::task_tools(agent)` can add these two tools separately.
- **Ask-class** (`ask_user`): only sends the request and does no UI; 1–3 questions per call, 2–3 mutually exclusive options per question, `header` ≤12 characters, `details.questions` is the normalized question list. Constraint: only the first request in a round takes effect and the rest are dropped (`DESIGN-TOOLS.md` §9.2).
- **Skills and MCP manifest**: on native, `FsSkillRegistry::new(workdir)` dynamically discovers `SKILL.md` under `.agents/skills` → `~/.agents/skills` (accepting `skill.md`, project overrides user), and `with_roots` extends the directories; `SkillDoc.location` gives the resource base in the receipt, but read permission is still decided by the host's `FileState`. `ratom::mcp::discover(workdir)` reads `mcpServers` from `.agents/mcp.json` → `~/.agents/mcp.json`, and `McpToolProvider` lets the ecosystem package produce a `ToolExecutor`; the kernel does not start MCP servers.
- **Template library**: errors of all tools (including `Bash`, the file/task/ask classes and the kernel `skill`) are built through `ratom::tools::error` (`guide` three-part, `missing_param`, `invalid_value`, `unknown_param`, `missing_context`, `cancelled`, `command_failed`, etc.); parameter name resolution goes through `ratom::tools::args` full-level normalization accepting six naming conventions, which custom tools can reuse directly.

## 10. Authoring Recommendations

1. **Descriptions and schemas are for the model**: state "when to use it, what the parameters mean, what it returns, what limits apply"; write format and example values in parameter descriptions to reduce guessing.
2. **Moderate tool granularity**: one tool does one thing; do not cram dozens of operations into a single `action` parameter, and do not split so finely that the model needs many rounds.
3. **Control output size**: tool results enter the context and are resent every round, so long output significantly raises token cost; truncate by default (e.g. 2000 characters or 256 KiB) and tell the model it was truncated.
4. **Actionable error messages**: all tools (including the kernel `skill`) must go through the soft error, stating action, cause and next step in three parts (`tools::error` template: `I ...\nCause: ...\nNext I should: ...`; the `Zh` pack returns the Chinese three-part text); do not feed internal stack traces or sensitive information back to the model.
5. **Validate all input**: handle path traversal, absolute paths, overlong strings, invalid enums, negative numbers and empty values; no `unwrap`.
6. **Idempotency and side effects**: the model may call the same tool repeatedly; write operations should detect duplicates or have the host confirm through an authorization request. The kernel does not deduplicate automatically.
7. **Ask the user first for high-risk operations**: tools that delete, transfer, send messages or run irreversible commands return `ToolResult::needs_input(...)` first and let the host decide whether to allow it.
8. **Be async-friendly**: `execute` is an `async fn`, and long-running operations must be cancellable; use `spawn_blocking` or an async alternative for blocking IO.
9. **Stable names**: tool names enter the model prompt and history, so renaming invalidates calls in old context; keep names and parameters compatible when upgrading a tool.
10. **Tolerate parameter name drift**: parse inputs with `tools::args`, accepting PascalCase, camelCase, underscore, hyphen, all-lowercase and all-uppercase (normalized at both top level and nested objects); do not silently ignore unknown keys — report them through `tools::error::unknown_param` with the closest legal parameter name.

## 11. Testing Tools

External code cannot construct `RunCx` directly, so two approaches are recommended for offline testing of tools:

1. **Extract pure logic into plain function unit tests**: write parameter validation, path checks, output formatting and the like as functions that do not depend on `RunCx`, and `#[test]` them directly.
2. **Drive the full loop with a custom `Llm`**: write a scripted model that returns a fixed sequence of `Chunk`s, let `Agent` really call the tool and check `Outcome::Stopped { request: Some(_), .. }`, `Outcome::Answer` and `messages`. For a complete runnable program see Section 13.

Key points of a scripted model implementation:

```rust
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use futures::stream;

#[derive(Clone)]
struct ScriptedLlm {
    rounds: Arc<Mutex<VecDeque<Vec<Chunk>>>>,
}

#[async_trait]
impl Llm for ScriptedLlm {
    async fn stream(&self, _cx: &RunCx, _req: ChatRequest) -> Result<LlmStream, LlmError> {
        let chunks = self.rounds.lock().unwrap().pop_front().unwrap_or_default();
        Ok(Box::pin(stream::iter(chunks.into_iter().map(Ok))))
    }
}
```

The first round returns several `Chunk::ToolCall(ToolCallDelta { index, id: Some(..), name: Some(..), arguments: Some(..) })` plus one `Chunk::Done`; the second round returns `Chunk::Content` and `Chunk::Done`. When resuming, reuse a clone of the same `ScriptedLlm` and the round cursor advances naturally.

## 12. Common Pitfalls

1. Even when the text reports failure, `Ok(ToolResult)` still has `ToolExecEnd.success == true`; return `Err` when you need failure semantics. `images` do not enter `ToolExecEnd` and are appended as a user image message after the round ends.
2. `request: Some(_)` does not send `ToolExecEnd`, and the remaining tools of the round do not execute either; before the early exit the kernel appends the already stashed images to the context.
3. After the reply is supplied and the run restarted, the kernel does not re-run the tool; the host must perform the action itself and write the `tool` message (or rely on the tool's re-entrant authorization).
4. Invalid JSON arguments never reach `execute`; the tool never sees that call. Do not rely on re-parsing the raw string inside the tool.
5. `args` may be any JSON type; call `args.get(...)` first and then extract the type — do not use `args["x"].as_str().unwrap()` directly.
6. Mixing `.executor(...)` with `.tool(...)` discards tools registered via `.tool()`; a custom executor's `tools(lang)` returns empty by default.
7. Tool output enters the context and is resent every round; long output is both slow and expensive.
8. A tool future is dropped on cancellation, so async cleanup (closing connections, rolling back temporary state) cannot rely on async work inside `Drop`; handle it explicitly in the cancellation branch.
9. `Bash` does no command allowlist validation; when authorization is needed, wrap it in a custom tool that sends an authorization request.
10. WASM targets have no `Bash` or file-class tools; custom tools should also avoid depending on the local filesystem and process APIs.
11. The kernel uses `catch_unwind` as a fallback for tool panics, but after a panic that future is dropped and the state of side effects cannot be guaranteed; do not treat the fallback as permission — `unwrap()` and out-of-bounds indexing remain forbidden inside tools.

## 13. Complete Runnable Program (Stop → Supply Reply → Restart)

The program below needs no model endpoint: the scripted model calls `delete_file` in the first round, the tool returns an authorization request, and the run stops at `NeedsInput`; the host appends one `tool` message and continues with `resume`, and the model gives the final answer in the second round.

```rust
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::stream;
use ratom::{
    Agent, BoxError, ChatRequest, Chunk, ExternalInputRequest, Lang, Llm, LlmError, LlmStream,
    Message, Outcome, RunCx, Tool, ToolCallDelta, ToolResult,
};
use serde_json::{Value, json};

struct DeleteFile;

#[async_trait]
impl Tool for DeleteFile {
    fn name(&self) -> &str {
        "delete_file"
    }

    fn description(&self, _lang: Lang) -> &str {
        "Delete the specified file (high-risk operation, requires user authorization)"
    }

    fn parameters(&self, _lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Path of the file to delete"}
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        Ok(ToolResult::needs_input(ExternalInputRequest::new(
            "delete_file",
            args,
            json!({"reason": "Deleting a file cannot be undone and needs user confirmation", "recoverable": true}),
        )))
    }
}

#[derive(Clone)]
struct ScriptedLlm {
    rounds: Arc<Mutex<VecDeque<Vec<Chunk>>>>,
}

#[async_trait]
impl Llm for ScriptedLlm {
    async fn stream(&self, _cx: &RunCx, _req: ChatRequest) -> Result<LlmStream, LlmError> {
        let chunks = self.rounds.lock().unwrap().pop_front().unwrap_or_default();
        Ok(Box::pin(stream::iter(chunks.into_iter().map(Ok))))
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let llm = ScriptedLlm {
        rounds: Arc::new(Mutex::new(VecDeque::from([
            vec![
                Chunk::ToolCall(ToolCallDelta {
                    index: 0,
                    id: Some("call-1".into()),
                    name: Some("delete_file".into()),
                    arguments: Some(r#"{"path":"/tmp/demo.txt"}"#.into()),
                }),
                Chunk::Done {
                    finish_reason: "tool_calls".into(),
                    usage: None,
                },
            ],
            vec![
                Chunk::Content("Deleted /tmp/demo.txt".into()),
                Chunk::Done {
                    finish_reason: "stop".into(),
                    usage: None,
                },
            ],
        ]))),
    };

    // First round: the tool returns an authorization request; the run stops at NeedsInput.
    let out = Agent::ask("Delete /tmp/demo.txt")
        .tool(DeleteFile)
        .llm(llm.clone())
        .run()
        .await?;
    let Outcome::Stopped {
        request: Some(req),
        messages,
        ..
    } = out
    else {
        return Err("expected to stop at an authorization request".into());
    };
    println!("authorization needed: tool={} args={}", req.tool_name, req.arguments);

    // After performing the action, the host appends a tool message and restarts with resume.
    let mut history = messages.to_vec();
    history.push(Message::tool(
        &req.tool_call_id,
        "Approved: the delete has been simulated",
    ));
    let done = Agent::resume(history)
        .tool(DeleteFile)
        .llm(llm)
        .run()
        .await?;
    println!("answer: {:?}", done.answer());
    Ok(())
}
```

Key points: `messages` inside `Outcome::Stopped { request: Some(req), messages, .. }` is the complete context at the stop point; the supplied reply must carry `req.tool_call_id`; restart with `Agent::resume(history)` — the kernel does not re-run the tool, the host performs the action itself.
