# ratom

**追求极致速度与性能、开箱即用的轻量化 Agent Harness。**

我要的不是重型框架，是一个足够小、足够快、能扩展、又能快速接入应用的 Agent Harness。手上的旧项目、新开的项目，都能因此快速接上 AI 能力。这是写 ratom 的初心。

[![CI](https://github.com/DotNetAge/ratom/actions/workflows/ci.yml/badge.svg)](https://github.com/DotNetAge/ratom/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/ratom.svg)](https://crates.io/crates/ratom)
[![docs.rs](https://docs.rs/ratom/badge.svg)](https://docs.rs/ratom)
[![license: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![rust: 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://github.com/DotNetAge/ratom)
[![target: wasm32](https://img.shields.io/badge/wasm32--unknown--unknown-supported-green.svg)](#wasm)

[使用指南](docs/USAGE.md) · [工具开发](docs/TOOL_GUIDE.md) · [钩子开发](docs/HOOK_GUIDE.md) · [命令行](CLI.md) · [设计文档](docs/DESIGN.md) · [English](README.md)

```console
$ brew install DotNetAge/ratom/ratom
$ ratom "src/ 里哪些文件提到了 TODO？"
问题: src/ 里哪些文件提到了 TODO？
思考: 用户要在 src/ 里搜索，我用 Bash 跑 grep…
正在执行 bash, command="grep -rn TODO src/"
[工具] 执行结束: bash (成功)
      结果: src/agent.rs:120: // TODO: … 共 12 处

回答: `grep -rn TODO src/` 命中 12 处，集中在 agent.rs 与 llm/openai.rs…
```

![架构：冻结的 ReAct 内核与宿主注入的扩展点](docs/architecture.png)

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
10. Agent First：使用、工具开发、钩子开发三套技能随仓库提供，中英双语

## 安全

以下约束在内核与工具层执行，不依赖模型自觉：

- 操作授权与意图澄清，策略由宿主注入
- 写前读校验，过期内容拒绝落笔
- 模型参数按不可信输入做类型与边界校验
- 子进程超时与取消杀进程组，输出边读边截断

## 快速开始

```toml
[dependencies]
ratom = "0.2.1"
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

## 更多示例

`examples/` 下 8 个可运行示例，与指南一一对应：

```bash
cargo run --example usage_guide          # API 全景
cargo run --example stream -- "你好"     # 打印完整事件流
cargo run --example custom_tool          # 自定义工具 + 授权 + 重起
cargo run --example session -- /tmp/chat.jsonl "你好"   # 会话落盘
```

## 内核与生态

ratom 只固定一件事：ReAct 循环。这是所有 Agent 应用共用的骨架，不因业务不同而变化，所以我们把它冻结下来。

循环之外恰恰是最容易分叉的地方。同一个 Agent，会话落文件还是落数据库、上下文原样带上还是压缩检索、单 Agent 还是多 Agent 编排、技能从本地目录来还是从内部服务来，四种选择组合出四种完全不同的系统，没有哪一种能称为标准答案。框架在这些位置替你定了，就把你的架构选择写死了。

所以内核不预设这些模块的实现，只保证每个位置都能整块接上：

- 会话持久化：文件、数据库、远程、加密各有取舍
- 上下文管理：压缩策略取决于你的历史形态与成本模型
- 模型接入：各家线协议与扩展键差异仍在扩大
- 工具与技能来源：静态注册、动态注册、远程代理是三种形态
- Agent 运行管理：编排语义属于业务，不属于循环

这些位置由独立包或你自己的实现填充。内核不内置编排、不内置存储、不内置沙箱，因此也没有替你藏起来的决定。

同一条赛道上的库，取向各不相同，选错了方向会一直在跟它较劲。rig-core 自述是 opinionated 的库：提供商抽象、向量检索直接做在库里，派生宏随默认 features 打开，crate 内约 10.8 万行 Rust，该版本要求 Rust 1.97.1（以上取自 crates.io 0.47.2 公开元数据）。ratom 相反：src 下 1.9 万行，MSRV 停在 1.88，默认只带一条 OpenAI 兼容 SSE 与一套 ReAct 循环。要的是把提供商、检索、编排都替你抽象好，选前者；要的是这些位置空着等你填、并且整块能塞进宿主进程或浏览器，选 ratom。

## 技能

三套技能覆盖库使用、工具开发、钩子开发，中英双语，写给编码 Agent：装上之后，你的 Agent 写 ratom 代码时会自己查到它们，写出来的就符合本项目的约定。

```bash
git clone https://github.com/DotNetAge/ratom
mkdir -p ~/.agents/skills
cp -r ratom/skills/ratom-* ~/.agents/skills/
```

技能源文件在仓库的 `skills/` 下，所以 clone 之后要有上面这一步，把它们放进发现目录才会被加载。`~/.agents/skills` 是所有 Agent 的公共约定目录；只想在单个项目生效，放进该项目的 `.agents/skills` 即可。ratom 自己运行 Agent 时也按同一目录发现技能。

## 体积与开销

端到端延迟由模型决定，内核这一层只负责不添开销。

| 项目 | 实测 |
|---|---|
| release 二进制 | 4.9 MB |
| 直接依赖 | 6 个 |
| 源码 | 1.9 万行 Rust |
| 后台进程 | 无 |
| 绑定的异步运行时 | 无（公开 API 不出现 tokio 类型） |

## WASM

同一个 crate 编译到 `wasm32-unknown-unknown`，Agent 循环跑在用户浏览器里。服务端不必按会话准备进程；用户文件不必先上传；页面直连允许跨域的模型端点，含用户本机跑的模型服务（Ollama 需放开跨域）。浏览器不提供 shell 与文件系统，`Bash` 与文件类工具不随包发布，宿主自注册工具。

验证命令 `cargo check --target wasm32-unknown-unknown --lib`；`examples/browser/` 演示把回答流式写进 DOM。

## 安装

### macOS

```bash
brew install DotNetAge/ratom/ratom
```

预编译，不需要 Rust 工具链。tap 仓库在 [DotNetAge/homebrew-ratom](https://github.com/DotNetAge/homebrew-ratom)。

### Linux（Debian / Ubuntu）

先注册一次签名源，之后就是普通 apt 命令：

```bash
curl -fsSL -o /tmp/ratom-archive.deb https://dotnetage.github.io/ratom/ratom-archive.deb
sudo apt install /tmp/ratom-archive.deb
sudo apt update && sudo apt install ratom
```

此后 `apt upgrade` 会自动带上 ratom，和其它包一样。

APT 源用一把专用密钥签名，公钥在本仓库的 [`apt-key.gpg`](apt-key.gpg)，同时发布在源的 `/ratom-archive-keyring.gpg`；上面的 `ratom-archive.deb` 会替你装好公钥并写入 `signed-by` 源条目。指纹：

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

### 任意平台

```bash
cargo install ratom    # 源码编译
cargo binstall ratom   # 预编译二进制，装进 ~/.cargo/bin
```

### 发布物

每个版本都发布 macOS 与 Linux 的 `aarch64` / `x86_64` 共四份 `ratom-<version>-<target>.tar.gz` 与 `.deb`，并附 `SHA256SUMS`。

## 测试

`cargo test` 库测试 196 个，默认不触网；`--features tools` 下达 285 个。真实端点联调通过 `RATOM_BASE_URL` 显式开启。

## 状态

当前版本 `0.2.1`，已发布至 [crates.io](https://crates.io/crates/ratom)，API 文档见 [docs.rs](https://docs.rs/ratom)。API 仍在收敛，破坏性变更以 `feat!` 提交标注。

欢迎贡献；小修之外的改动请先开 issue 讨论。

## 许可

MIT。
