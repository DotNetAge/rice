# ratom

**追求极致速度与性能、开箱即用的轻量化 Agent Harness。**

[![CI](https://github.com/DotNetAge/ratom/actions/workflows/ci.yml/badge.svg)](https://github.com/DotNetAge/ratom/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/ratom.svg)](https://crates.io/crates/ratom)
[![docs.rs](https://docs.rs/ratom/badge.svg)](https://docs.rs/ratom)
[![license: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![rust: 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://github.com/DotNetAge/ratom)
[![target: wasm32](https://img.shields.io/badge/wasm32--unknown--unknown-supported-green.svg)](#wasm)

[使用指南](docs/USAGE.md) · [工具开发](docs/TOOL_GUIDE.md) · [钩子开发](docs/HOOK_GUIDE.md) · [命令行](CLI.md) · [设计文档](docs/DESIGN.md) · [English](README.md)

ratom 运行 Agent 的核心循环：调模型、执行工具、回传结果、继续思考，直到答完、停下来问人或中止。

```console
$ ratom "src/ 里哪些文件提到了 TODO？"
问题: src/ 里哪些文件提到了 TODO？
思考: 用户要在 src/ 里搜索，我用 Bash 跑 grep…
正在执行 bash, command="grep -rn TODO src/"
[工具] 执行结束: bash (成功)
      结果: src/agent.rs:120: // TODO: … 共 12 处

回答: `grep -rn TODO src/` 命中 12 处，集中在 agent.rs 与 llm/openai.rs…
```

## 特色

1. 安全，极致的性能
2. 支持多轮思考循环调用 LLM
3. 能作为轻量化 Agent Harness 嵌入你的应用，将你的应用升级为 AI 原生
4. 提供最常用，并可产品化的通用工具
5. 追求极致简单的使用方式，流行的链式调用
6. 丰富实用的 API 可进行任意的应用级扩展，开发你的专属 Agent Harness
7. 事件驱动 + 钩子机制，将 LLM 的思维循环变得透明而可扩展
8. 自带 CLI，开箱即用
9. 默认兼容社区约定：按 `.agents/skills` → `~/.agents/skills` 发现技能，按 `.agents/mcp.json` → `~/.agents/mcp.json` 读取 MCP 清单，每一步都可由宿主覆盖

## 示例

```toml
[dependencies]
ratom = "0.2.0"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] } # 仅宿主自己的 main 需要
```

```rust
use ratom::{Agent, Bash, Event, Outcome};

#[tokio::main]
async fn main() -> Result<(), ratom::Error> {
    let out = Agent::ask("当前目录下有哪些文件？")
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

配置只需三个环境变量（`RATOM_BASE_URL` / `RATOM_API_KEY` / `RATOM_MODEL`），对接任意 OpenAI 兼容端点；默认指向本机 Ollama。其余全部可选：模型客户端、工具、执行器、钩子、会话、控制平面都是可插拔的 trait，见[使用指南](docs/USAGE.md)。

模型面文案有两套：默认英文，调用 `Agent::use_zh()` 后工具描述、参数说明、错误回执与结果标记全部转中文，与主模型的语言保持一致——中文模型用中文推理更准，英文模型用英文。自带 CLI 用环境变量切换同一开关：`RATOM_LANG=zh ratom "…"`。

## WASM

同一个 crate 可编译到 `wasm32-unknown-unknown`：Agent 循环直接跑在浏览器里，对接允许跨域的端点。验证命令 `cargo check --target wasm32-unknown-unknown --lib`；`examples/browser/` 演示把回答流式写进 DOM。

## 更多示例

`examples/` 下 8 个可运行示例，与指南一一对应：

```bash
cargo run --example usage_guide          # API 全景
cargo run --example stream -- "你好"     # 打印完整事件流
cargo run --example custom_tool          # 自定义工具 + 授权 + 重起
cargo run --example session -- /tmp/chat.jsonl "你好"   # 会话落盘
```

## 安装

```bash
# macOS / Linux 走 Homebrew —— 预编译，不需要 Rust 工具链
brew install DotNetAge/ratom/ratom

# Debian / Ubuntu —— 先注册一次签名源，之后就是普通 apt 命令
curl -fsSL -o /tmp/ratom-archive.deb https://dotnetage.github.io/ratom/ratom-archive.deb
sudo apt install /tmp/ratom-archive.deb
sudo apt update && sudo apt install ratom
# 此后 apt upgrade 会自动带上 ratom，和其它包一样

# 或者源码编译 / 取预编译二进制放进 ~/.cargo/bin
cargo install ratom
cargo binstall ratom
```

每个版本都发布 macOS 与 Linux 的 `aarch64` / `x86_64` 共四份 `ratom-<version>-<target>.tar.gz` 与 `.deb`，并附 `SHA256SUMS`。Homebrew tap 仓库在 [DotNetAge/homebrew-ratom](https://github.com/DotNetAge/homebrew-ratom)。

APT 源用一把专用密钥签名，公钥在本仓库的 [`apt-key.gpg`](apt-key.gpg)，同时发布在源的 `/ratom-archive-keyring.gpg`；`ratom-archive.deb` 会替你装好公钥并写入 `signed-by` 源条目。指纹：

```
1367 27E2 ADEE 3C02 BAC2  C312 69BE 6F82 E1C9 AE21
```

不想装配置包，就手动导公钥、自己写源条目：

```bash
curl -fsSL https://dotnetage.github.io/ratom/ratom-archive-keyring.gpg \
  | sudo gpg --dearmor -o /usr/share/keyrings/ratom-archive-keyring.gpg
echo "deb [signed-by=/usr/share/keyrings/ratom-archive-keyring.gpg] https://dotnetage.github.io/ratom ./" \
  | sudo tee /etc/apt/sources.list.d/ratom.list
```

克隆仓库后可用 `gpg --show-keys apt-key.gpg` 核对指纹，也可与装好的 keyring 里 `apt-key fingerprint` 的输出比对。

## 测试

`cargo test` 库测试 186 个，默认不触网；`--features tools` 下库测试达 276 个。真实端点联调通过 `RATOM_BASE_URL` 显式开启。

## 状态

当前版本 `0.2.0`，已发布至 [crates.io](https://crates.io/crates/ratom)，API 文档见 [docs.rs](https://docs.rs/ratom)。API 仍在收敛，破坏性变更以 `feat!` 提交标注。

欢迎贡献；小修之外的改动请先开 issue 讨论。

## 许可

MIT。
