# ratom CLI 使用说明

`ratom` 是本库自带的命令行程序：向一个 OpenAI 兼容的流式对话端点提问，自动调用 `Bash` 工具完成需要执行命令的任务，并把思考、工具调用过程与最终回答打印到终端。

实现位于 `src/bin/ratom.rs`，在 `Cargo.toml` 中以 `[[bin]] name = "ratom"` 声明。

## 安装与运行

```bash
# 方式零：Homebrew（macOS / Linuxbrew）或 APT（Debian / Ubuntu），装的是预编译二进制
brew install DotNetAge/ratom/ratom
echo "deb [trusted=yes] https://dotnetage.github.io/ratom ./" | sudo tee /etc/apt/sources.list.d/ratom.list
sudo apt-get update && sudo apt-get install ratom

# 方式一：安装为全局命令（安装到 ~/.cargo/bin/ratom）
cargo install --path .

# 方式二：不安装，直接用 cargo 运行
cargo run --bin ratom -- "当前目录下有哪些文件？"

# 方式三：使用已构建的二进制
cargo build --bin ratom
./target/debug/ratom "当前目录下有哪些文件？"
```

安装后可在任意目录直接执行 `ratom`。

## 用法

```
ratom <问题>
echo "<问题>" | ratom
```

- **参数传入**：第一个参数之后的所有参数按单个空格拼接成问题。例如 `ratom 列出 当前 目录` 的问题文本是 `列出 当前 目录`。
- **标准输入传入**：没有传参数（或参数全是空白）时，从标准输入读到 EOF，去掉首尾空白后作为问题。
- **参数与标准输入同时存在**：只要参数拼出的文本非空白，就只使用参数，不再读取标准输入。
- **空问题**：两者都为空时向标准错误打印 `用法: ratom <问题>，或通过标准输入传入问题`，退出码为 `1`，不发起任何网络请求。

注意：CLI 不解析任何选项。`--help`、`-h`、`--version` 都会像普通问题一样被拼成问题文本发给模型，不会被当作帮助或版本请求。目前也没有 `--model`、`--base-url`、`--zh` 之类的命令行开关，模型配置与模型面文案语言只能通过环境变量或修改源码调整。

## 环境变量

| 变量 | 作用 | 默认值 |
|---|---|---|
| `RATOM_BASE_URL` | OpenAI 兼容端点的基础地址（包含 `/v1`） | `http://localhost:11434/v1`（本机 Ollama） |
| `RATOM_API_KEY` | 请求头 `Authorization: Bearer <key>` 使用的密钥 | `ollama` |
| `RATOM_MODEL` | 模型名 | `minicpm-v4.6:latest` |
| `RATOM_LANG` | 模型面与终端文案语言：`zh` / `zh-cn` / `cn` / `chinese` 为中文，其余或未设置为英文 | 未设置（英文） |

- 变量为空字符串时等同于未设置，回退到默认值。
- 三个变量都在每次运行时读取，修改后无需重新安装。
- `RATOM_LANG` 同时改变发给**模型**的文案（工具描述、参数说明、错误回执、结果标记）与屏幕上的 CLI 输出标签。默认英文；跑中文模型时设 `RATOM_LANG=zh`。
- 默认端点面向本机 Ollama；接入其他服务时同时设置 `RATOM_BASE_URL` 与 `RATOM_API_KEY`，并确认模型名存在。
- 端点的请求路径固定为 `<base_url>/chat/completions`，`base_url` 末尾多余的 `/` 会被去掉。

示例：

```bash
# 切换本机 Ollama 的模型
RATOM_MODEL=qwen3.5:2b ratom "用一句话介绍 Rust"

# 接入其他 OpenAI 兼容服务
RATOM_BASE_URL=https://api.example.com/v1 \
RATOM_API_KEY=sk-xxx \
RATOM_MODEL=some-model \
ratom "当前目录下有哪些文件？"
```

## 系统提示：自动加载工作目录的 `AGENTS.md`

CLI 启动时读取**当前工作目录**下的 `AGENTS.md`：

- 存在且去掉首尾空白后非空：内容作为系统提示（`Agent::system(...)`）注入本轮对话。
- 不存在、为空或读取失败：不注入系统提示，静默继续。
- 只读当前工作目录这一份，不向上查找父目录，也不读取子目录。
- 不解析其内容格式，原样交给模型；文件中的 `MUST` / `NEVER` 等措辞由模型自行遵循。

因此在该目录下运行 `ratom` 时，目录里的 `AGENTS.md` 会自动成为模型的系统级指令。

## 固定行为

CLI 直接使用库的默认配置，不暴露以下参数的开关：

| 参数 | 取值 |
|---|---|
| 温度 | `0.7` |
| 单次模型请求超时 | `600` 秒 |
| 最大思考轮数 | `30` |
| 思考模式（`enable_thinking`） | 开启 |
| 流式输出 | 始终开启 |
| 系统提示 | 自动加载当前工作目录的 `AGENTS.md`（存在且非空时） |

如果模型端点不接受 `enable_thinking` 字段或思考耗时过长，需要修改 `src/bin/ratom.rs` 中的 builder 调用（如 `.thinking(false)`、`.timeout(...)`、`.max_iterations(...)`），CLI 本身没有对应环境变量。

## 内置工具

CLI 只注册一个工具：`Bash`。

| 项 | 说明 |
|---|---|
| 工具名 | `bash` |
| 参数 | `command`（字符串，必填，空白视为非法），在 shell 中执行；可选 `timeout`（秒，上限 300）、`working_dir`（须在基准目录内）、`justification`、`prefix_rule`（越界需授权时随 `request.details` 交给宿主审批界面） |
| 工作目录 | 继承启动 `ratom` 时的当前目录（可用 `working_dir` 指定，须解析到基准目录内；`working_dir` 不构成沙箱） |
| 单条命令超时 | `120` 秒（可由 per-call `timeout` 覆盖，上限 300 秒），超时后终止整个进程组 |
| 输出上限 | `256 KiB`，超出部分被截断并在末尾标注丢弃字节数 |
| 失败判定 | 退出码非 0 视为失败，错误文本首行为 `命令退出码 <code>`，其后为完整输出，再追加原因与下一步（`tools::error::command_failed`） |

- 工具在 Unix 上以独立进程组运行，超时或取消时向进程组发送 `SIGKILL`，避免子进程残留。
- 工具失败时，模型收到的工具结果文本为 `工具执行失败: <原因>`，CLI 在终端打印 `失败: <原因>`（原因可含多行：首行 `命令退出码 <code>`、完整输出、原因与下一步）。
- `Bash` 只在 native 目标可用；wasm 目标不包含 `Bash` 与文件类工具（`tools` 模块仍存在，`tools::error` 等跨平台），CLI 也只面向 native 构建。
- 模型生成的工具参数如果不是合法 JSON，不会执行命令，而是把 `工具执行失败: 参数解析失败: <原因>` 回传给模型。
- 模型调用了未注册的工具名时，回传 `ratom: 未注册工具 "<name>"`。

工具调用完全自动执行，没有人工确认或授权步骤。

## 输出格式

所有正常输出写到标准输出，只有空问题提示与顶层错误写到标准错误。

一次典型运行的输出顺序（默认英文，`RATOM_LANG=zh` 时标签切换为中文）：

```text
Question: <问题原文>
Thinking: <思考增量与正文增量直接拼接输出>
Running <工具名>, <参数列表>
[tool] finished: <工具名> (<状态>)
      result: <结果摘要>

Answer: <最终回答>
```

逐项说明：

1. **问题行**：`Question: <问题>`（中文 `问题: `），在任何网络请求之前打印。
2. **流式区**：先打印 `Thinking: ` 前缀（中文 `思考: `）且不换行；随后 `ThinkingDelta` 与 `ContentDelta` 两种事件都直接追加到标准输出，不插入分隔符。也就是说流式阶段不区分思考与正文，模型正文也会接在 `Thinking:` 后面；每个增量到达后都会立即刷新标准输出。
3. **工具开始**：`Running <name>, <args>`（中文 `正在执行 <name>, <args>`），前面带一个换行。参数为 JSON 对象时格式化为 `key=value` 列表（按 key 字典序排序，值使用 JSON 字面量），对象为空或不是对象时直接打印 JSON 原文。
4. **工具结束**：`[tool] finished: <name> (<状态>)`（中文 `[工具] 执行结束: <name> (<状态>)`）。状态为 `ok`、`failed: <错误>` 或 `failed`（中文 `成功`、`失败: <错误>` 或 `失败`）。
5. **结果摘要**：仅当工具结果去掉首尾空白后非空时打印。内容中的换行替换为空格，取前 `120` 个字符，超出时追加 `...`。失败且结果为空时不打印这一行。
6. **最终回答**：结束时另起两行打印 `Answer: <text>`（中文 `回答: <text>`）。由于流式阶段已把正文输出过一次，回答内容会在这里再完整出现一次。
7. **问人与中止**：若 `Outcome::Stopped` 带 `request`，打印 `Needs your input: <请求调试格式>`（中文 `需要你回答:`）；若带 `detail`，打印 `Stopped: <原因>`（中文 `中止:`）；否则打印 `Stopped`（中文 `已停止`）。当前 CLI 只注册不会问人的 `Bash`，也没有钩子或取消入口，这两个分支实际不会触发，保留用于与库的 `Outcome` 两态对齐。
8. **错误**：顶层错误打印到标准错误，格式为 `Error: <错误信息>`（中文 `错误:`）。

真实运行片段（默认英文，本机 Ollama，模型为 `qwen3.5:2b` 时的一次输出）：

```text
Question: What is 1+1? Reply with the number only.
Thinking: Okay, the user is asking "What is 1+1? Reply with the number only." ...
Running bash, command="1+1"
[tool] finished: bash (failed: exit code 127
bash: line 1: 1+1: command not found)
... 2

Answer: 2
```

## 退出码

| 退出码 | 场景 |
|---|---|
| `0` | 运行结束并得到 `Answer` / `Stopped` 之一 |
| `1` | 没有提供问题，或运行返回顶层错误（配置错误、HTTP 错误、协议错误、达到最大思考轮数等） |

工具执行失败不会让 CLI 以非零码退出：错误会作为工具结果回传给模型，模型仍可给出最终回答，此时退出码为 `0`。

## 常见场景

```bash
# 询问当前目录内容（模型会调用 bash 执行 ls）
ratom "当前目录下有哪些文件？"

# 通过标准输入传问题
echo "统计当前目录下所有 .rs 文件的行数" | ratom

# 多行问题
ratom "检查 git 状态，并总结有哪些未提交的改动"

# 在脚本中使用，只保留最终输出
ratom "当前目录下有几个 Cargo.toml？" > answer.txt 2> error.txt

# 指定其他模型
RATOM_MODEL=qwen3.5:2b ratom "用一句话介绍 Rust"
```

## 限制

- 单轮问答：每次运行只提问一次，不支持交互式多轮对话。
- 无自定义系统提示：系统提示只来自当前工作目录的 `AGENTS.md`，没有额外内置提示词。
- 无自定义历史上下文、图片输入、自定义工具、循环钩子、运行控制平面等库能力；这些需要在宿主代码中使用库 API。
- 不支持程序内取消：CLI 没有接入 `Cancel` 令牌，Ctrl-C 只会按系统默认行为直接终止整个进程，不会走库的取消路径。
- 流式阶段思考与正文混在一起，且最终回答会重复打印一次，适合人工观察，不适合直接作为机器解析的最终答案；脚本里请从输出末尾的 `Answer: ` 行（中文 `回答: `）或直接使用库 API 获取 `Outcome::Answer`。
- 没有 `--help` / `--version`，也没有命令行参数覆盖模型配置。
