# ratom

**A lightweight Agent Harness built for maximum speed and performance, ready to use out of the box.**

What I wanted was not another heavyweight framework, but an Agent Harness small enough, fast enough, extensible enough and quick enough to wire into an application — so the projects already on the shelf, and the new ones, can gain AI capability fast. That is why ratom exists.

[![CI](https://github.com/DotNetAge/ratom/actions/workflows/ci.yml/badge.svg)](https://github.com/DotNetAge/ratom/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/ratom.svg)](https://crates.io/crates/ratom)
[![docs.rs](https://docs.rs/ratom/badge.svg)](https://docs.rs/ratom)
[![license: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![rust: 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://github.com/DotNetAge/ratom)
[![target: wasm32](https://img.shields.io/badge/wasm32--unknown--unknown-supported-green.svg)](#webassembly)

[Usage guide](docs/USAGE.md) · [Tool guide](docs/TOOL_GUIDE.md) · [Hook guide](docs/HOOK_GUIDE.md) · [CLI](CLI.md) · [Design](docs/DESIGN.md) · [简体中文](README.zh-CN.md)

```console
$ brew install DotNetAge/ratom/ratom
$ ratom "which files in src/ mention the TODO marker?"
Question: which files in src/ mention the TODO marker?
Thinking: The user wants a search over src/, I'll run grep via Bash…
Running bash, command="grep -rn TODO src/"
[tool] finished: bash (ok)
      result: src/agent.rs:120: // TODO: … 12 matches

Answer: `grep -rn TODO src/` finds 12 hits, mostly in agent.rs and llm/openai.rs…
```

![Architecture: a frozen ReAct kernel with host-injected extension points](docs/architecture.en.png)

## Features

1. Safe, with extreme performance.
2. Supports multi-round thinking loops calling the LLM.
3. Embeds into your application as a lightweight Agent Harness, upgrading it to AI-native.
4. Provides the most common, productizable general-purpose tools.
5. Pursues the simplest possible usage, with the popular chained-call style.
6. Rich, practical APIs for arbitrary application-level extension — build your own Agent Harness.
7. Event-driven plus a hook mechanism, making the LLM's thinking loop transparent and extensible.
8. Ships with a CLI, ready to use out of the box.
9. Community-ready by default: discovers skills from `.agents/skills` → `~/.agents/skills` and reads MCP server manifests from `.agents/mcp.json` → `~/.agents/mcp.json`, with every discovery step replaceable by the host.
10. Agent First: three skill packs — using the library, writing tools, writing hooks — ship with the repository, in Chinese and English.

## Safety

These hold in the kernel and the tool layer, not by the model's good behaviour:

- Operation authorization and intent clarification, with the policy injected by the host
- Read-before-write checks; a stale file is refused before a single character is written
- Model-supplied arguments validated for type and bounds as untrusted input
- Subprocess timeouts and cancellation kill the process group; output is truncated while it is read

## Quick start

```toml
[dependencies]
ratom = "0.2.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] } # only for your own main
```

```rust
use ratom::{Agent, Bash, Event, Outcome};

#[tokio::main]
async fn main() -> Result<(), ratom::Error> {
    let out = Agent::ask("What files are in the current directory?")
        .tool(Bash::new())
        .on_event(|e| {
            if let Event::ContentDelta(d) = e {
                print!("{d}");
            }
        })
        .run()
        .await?;

    if let Outcome::Answer { text, .. } = out {
        println!("\n{text}");
    }
    Ok(())
}
```

Configuration is three environment variables (`RATOM_BASE_URL` / `RATOM_API_KEY` / `RATOM_MODEL`) against any OpenAI-compatible endpoint; the defaults point at local Ollama. Everything else is optional: model clients, tools, executors, hooks, sessions, and the control plane are all pluggable traits — see the [usage guide](docs/USAGE.md).

Model-facing text ships in two packs. It is English unless you call `Agent::use_zh()`, which switches tool descriptions, parameter docs, error feedback and result markers to Chinese. Match it to the language of the model you run: a Chinese model reasons better in Chinese, an English model in English. The bundled CLI takes the same switch from the environment: `RATOM_LANG=zh ratom "…"`.

## More examples

Eight runnable examples in [`examples/`](examples/), each mapped to a guide:

```bash
cargo run --example usage_guide          # full API tour
cargo run --example stream -- "hello"    # print every event
cargo run --example custom_tool          # tool + authorization + resume
cargo run --example session -- /tmp/chat.jsonl "hi"   # persist a conversation
```

## Kernel and ecosystem

ratom fixes exactly one thing: the ReAct loop. It is the skeleton every agent application shares and does not vary with the business, so we froze it.

Everything around the loop is where designs diverge. The same agent can persist sessions to files or a database, carry history as-is or compress and retrieve it, run one agent or orchestrate many, load skills from a local directory or an internal service. Four such choices already compose four very different systems, and none of them is the standard answer. A framework that decides these for you has hardcoded your architecture.

So the kernel prescribes no implementation for these modules and only guarantees that each position accepts a whole replacement:

- Session persistence: files, databases, remote, encrypted — each with its own trade-offs
- Context management: compaction depends on the shape of your history and your cost model
- Model access: wire protocols and extension keys keep diverging between providers
- Tool and skill sources: static registration, dynamic registration and remote proxies are three different shapes
- Run management: orchestration semantics belong to the business, not to the loop

Independent packages or your own code fill these positions. The kernel embeds no orchestration, no storage, no sandbox, so there are no decisions hidden from you either.

Libraries on the same track differ in temperament, and picking the wrong direction means fighting it forever. rig-core describes itself as opinionated: provider abstractions and vector retrieval live in the crate, derive macros come on by default, roughly 108k lines of Rust in the crate, and that release requires Rust 1.97.1 (all figures from public crates.io metadata for 0.47.2). ratom is the opposite: 19k lines under `src/`, MSRV pinned at 1.88, one OpenAI-compatible SSE and one ReAct loop by default. If you want providers, retrieval and orchestration abstracted for you, take the former. If you want those positions left open for you to fill, and the whole thing to fit inside a host process or a browser, take ratom.

## Skills

Three skill packs cover using the library, writing tools and writing hooks, in Chinese and English, written for coding agents: install them and your agent looks them up while writing ratom code, and what it writes follows this project's conventions.

```bash
git clone https://github.com/DotNetAge/ratom
mkdir -p ~/.agents/skills
cp -r ratom/skills/ratom-* ~/.agents/skills/
```

The skill sources live under `skills/` in the repository, which is why the copy step above is needed after cloning — they load once they sit in a discovery directory. `~/.agents/skills` is the shared convention directory for all agents; to scope it to a single project, drop them in that project's `.agents/skills` instead. ratom discovers skills through the same directories when it runs agents itself.

## Size and overhead

End-to-end latency belongs to the model. The kernel's job is to add none of its own.

| Item | Measured |
|---|---|
| Release binary | 4.9 MB |
| Direct dependencies | 6 |
| Source | 19k lines of Rust |
| Background process | none |
| Bound async runtime | none (tokio types never appear in the public API) |

## WebAssembly

The same crate builds for `wasm32-unknown-unknown`, and the agent loop runs in the user's browser. No server process per session; user files never need uploading first; the page talks directly to any CORS-enabled endpoint, including a model server running on the user's own machine (Ollama needs CORS enabled). Browsers offer no shell or filesystem, so `Bash` and the file tools are not shipped in the wasm build — register your own tools.

Check with `cargo check --target wasm32-unknown-unknown --lib`; the demo in [`examples/browser/`](examples/browser/) streams answers into the DOM.

## Installation

### macOS

```bash
brew install DotNetAge/ratom/ratom
```

Prebuilt, no Rust toolchain needed. The tap lives at [DotNetAge/homebrew-ratom](https://github.com/DotNetAge/homebrew-ratom).

### Linux (Debian / Ubuntu)

Register the signed repository once, then use plain apt:

```bash
curl -fsSL -o /tmp/ratom-archive.deb https://dotnetage.github.io/ratom/ratom-archive.deb
sudo apt install /tmp/ratom-archive.deb
sudo apt update && sudo apt install ratom
```

From then on `apt upgrade` keeps ratom current, like any other package.

The APT repository is signed with a dedicated key, published in this repo as [`apt-key.gpg`](apt-key.gpg) and served at `/ratom-archive-keyring.gpg`; the `ratom-archive.deb` above installs that key and writes the `signed-by` source entry for you. Fingerprint:

```
1367 27E2 ADEE 3C02 BAC2  C312 69BE 6F82 E1C9 AE21
```

Prefer not to install the config package? Import the key and write the source entry by hand:

```bash
curl -fsSL https://dotnetage.github.io/ratom/ratom-archive-keyring.gpg \
  | sudo gpg --dearmor -o /usr/share/keyrings/ratom-archive-keyring.gpg
echo "deb [signed-by=/usr/share/keyrings/ratom-archive-keyring.gpg] https://dotnetage.github.io/ratom ./" \
  | sudo tee /etc/apt/sources.list.d/ratom.list
```

Check the fingerprint with `gpg --show-keys apt-key.gpg` after cloning, and compare with the value printed by `apt-key fingerprint` inside the keyring you installed.

### Any platform

```bash
cargo install ratom    # build from source
cargo binstall ratom   # prebuilt binary into ~/.cargo/bin
```

### Release artifacts

Every release ships `ratom-<version>-<target>.tar.gz` and `.deb` for `aarch64` and `x86_64` on macOS and Linux — four targets — with a `SHA256SUMS` beside them.

## Testing

`cargo test` runs 196 library tests with no network access; `--features tools` raises the library count to 285. Live-endpoint tests are opt-in via `RATOM_BASE_URL`.

## Status

Version `0.2.1`, published on [crates.io](https://crates.io/crates/ratom) with API docs at [docs.rs](https://docs.rs/ratom). The API is still changing; breaking changes ship as `feat!` commits.

Contributions are welcome. For anything beyond a small fix, open an issue first.

## License

MIT.
