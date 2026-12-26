# ratom

**A lightweight Agent Harness built for maximum speed and performance, ready to use out of the box.**

[![CI](https://github.com/DotNetAge/ratom/actions/workflows/ci.yml/badge.svg)](https://github.com/DotNetAge/ratom/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/ratom.svg)](https://crates.io/crates/ratom)
[![docs.rs](https://docs.rs/ratom/badge.svg)](https://docs.rs/ratom)
[![license: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![rust: 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://github.com/DotNetAge/ratom)
[![target: wasm32](https://img.shields.io/badge/wasm32--unknown--unknown-supported-green.svg)](#webassembly)

[Usage guide](docs/USAGE.md) · [Tool guide](docs/TOOL_GUIDE.md) · [Hook guide](docs/HOOK_GUIDE.md) · [CLI](CLI.md) · [Design](docs/DESIGN.md) · [简体中文](README.zh-CN.md)

ratom runs the core loop of an agent — call the model, execute tools, feed results back, keep thinking — until it answers, stops to ask a human, or is cancelled.

```console
$ ratom "which files in src/ mention the TODO marker?"
Question: which files in src/ mention the TODO marker?
Thinking: The user wants a search over src/, I'll run grep via Bash…
Running bash, command="grep -rn TODO src/"
[tool] finished: bash (ok)
      result: src/agent.rs:120: // TODO: … 12 matches

Answer: `grep -rn TODO src/` finds 12 hits, mostly in agent.rs and llm/openai.rs…
```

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

## Example

```toml
[dependencies]
ratom = "0.2.0"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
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

## WebAssembly

The same crate builds for `wasm32-unknown-unknown`: the agent loop runs in the browser against CORS-enabled endpoints. Filesystem discovery (`skill::fs`, `mcp` config discovery) and `Bash` are native-only; the skill protocol, MCP config parsing and the core loop remain available. Check with `cargo check --target wasm32-unknown-unknown --lib`; the demo in [`examples/browser/`](examples/browser/) streams answers into the DOM.

## Examples

Eight runnable examples in [`examples/`](examples/), each mapped to a guide:

```bash
cargo run --example usage_guide          # full API tour
cargo run --example stream -- "hello"    # print every event
cargo run --example custom_tool          # tool + authorization + resume
cargo run --example session -- /tmp/chat.jsonl "hi"   # persist a conversation
```

## Installation

```bash
# macOS / Linux via Homebrew — prebuilt, no Rust toolchain needed
brew install DotNetAge/ratom/ratom

# Debian / Ubuntu — register the signed repository once, then use plain apt
curl -fsSL -o /tmp/ratom-archive.deb https://dotnetage.github.io/ratom/ratom-archive.deb
sudo apt install /tmp/ratom-archive.deb
sudo apt update && sudo apt install ratom
# from now on: apt upgrade keeps ratom current, like any other package

# Or from source / prebuilt binary into ~/.cargo/bin
cargo install ratom
cargo binstall ratom
```

Every release ships `ratom-<version>-<target>.tar.gz` and `.deb` for `aarch64` and `x86_64` on macOS and Linux, with a `SHA256SUMS` beside them. The Homebrew tap lives at [DotNetAge/homebrew-ratom](https://github.com/DotNetAge/homebrew-ratom).

The APT repository is signed with a dedicated key, published in this repo as [`apt-key.gpg`](apt-key.gpg) and served at `/ratom-archive-keyring.gpg`; `ratom-archive.deb` installs that key plus the `signed-by` source entry for you. Fingerprint:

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

## Testing

`cargo test` runs 186 library tests with no network access; `--features tools` raises the library count to 276. Live-endpoint tests are opt-in via `RATOM_BASE_URL`.

## Status

Version `0.2.0`, published on [crates.io](https://crates.io/crates/ratom) with API docs at [docs.rs](https://docs.rs/ratom). The API is still changing; breaking changes ship as `feat!` commits.

Contributions are welcome. For anything beyond a small fix, open an issue first.

## License

MIT.
