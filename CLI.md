# ratom CLI 使用说明

`ratom` 是本库自带的命令行程序：向一个 OpenAI 兼容的流式对话端点提问，自动调用 `Bash` 工具完成需要执行命令的任务，并把思考、工具调用过程与最终回答打印到终端。

实现位于 `src/bin/ratom.rs`，在 `Cargo.toml` 中以 `[[bin]] name = "ratom"` 声明。

## 安装与运行

```bash
# 方式零：Homebrew（macOS / Linuxbrew）或 APT（Debian / Ubuntu），装的是预编译二进制
brew install DotNetAge/ratom/ratom
# APT 先装一次 ratom-archive.deb 注册签名源，之后就是普通 apt 命令，详见 README「安装」段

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
ratom [-i <图片路径>]... [-f <文本文件路径>]... [问题...]
echo "<问题>" | ratom
```

- **参数传入**：除下面两个选项外，其余参数按单个空格拼接成问题。例如 `ratom 列出 当前 目录` 的问题文本是 `列出 当前 目录`。
- **标准输入传入**：没有传问题参数（或参数全是空白）时，从标准输入读到 EOF，去掉首尾空白后作为问题。
- **参数与标准输入同时存在**：只要参数拼出的文本非空白，就只使用参数，不再读取标准输入。
- **空问题**：两者都为空时向标准错误打印 `用法: ratom [-i <图片路径>]... [-f <文本文件路径>]... [问题...]，或通过标准输入传入问题`，退出码为 `1`，不发起任何网络请求。

### 选项（只有两个，均可重复）

| 选项 | 含义 |
|---|---|
| `-i <path>` / `--image <path>` | 把图片文件作为图片输入附加到本轮问题，可重复；运行时由 `Agent::image(...)` 读取并按扩展名推断 MIME（png/jpg/jpeg/gif/bmp/webp） |
| `-f <path>` / `--file <path>` | 读取一个 **UTF-8 文本文件**，把正文内联进问题文本，可重复；与位置参数按命令行出现顺序拼接 |

- 选项与位置参数可以混排，例如 `ratom -f notes.md 总结一下 -i shot.png 这张图`：文件片段、普通文本、图片按 argv 顺序进入本轮请求（图片作为独立的多模态片段，不参与文本拼接顺序）。
- `--` 之后的所有 token 一律按问题文本处理，包括形似选项的 `-i`、`-f`、`--help`；例如 `ratom -- -i not-an-option` 会把 `-i not-an-option` 整段当成问题。
- 选项只支持空格分隔的 `-i <path>` 形式；`-i=path`、`-ipath` 这类连写**不识别**，会按普通问题文本处理。
- 缺少选项值（如 `ratom -i` 后没有路径）时向标准错误打印双语错误与用法，退出码为 `1`，不发起网络请求。
- **向后兼容：无法识别的参数仍按旧规则拼成问题文本，不报错。** 因此 `--help`、`-h`、`--version`、`--model`、`--base-url`、`--zh` 等目前都不会被当作选项，而是原样进入问题发给模型；CLI 没有帮助/版本子命令，也没有 `--model` 之类的命令行配置开关，模型配置与语言只能通过环境变量调整。

### `-f/--file` 的边界（务必先读）

1. **只接受 UTF-8 文本**。文件不是合法 UTF-8（例如二进制、GBK 编码的文本）时，CLI 直接报错并以退出码 `1` 结束，**不会**把乱码或字节流发给模型；错误提示会指引：图片改用 `-i/--image`，其它二进制内容可用 `bash cat` 查看后把文本粘贴进问题。
2. **正文有字符上限**：单个文件正文最多 `25000` 个字符（与内核单条工具结果上限 `TOOL_RESULT_MAX_CHARS` 一致，按 `char` 计数而非字节）。超出时保留头尾、中间插入截断标记（中文环境为中文标记，否则英文标记），**不会整段无界塞进上下文**。文件外层的 `[file: <路径>]` / `[/file]` 边界标记不计入这 25000 字符正文上限。
3. 文件按 `[file: <路径>]\n<正文>\n[/file]` 包进问题，路径用于让模型识别来源；多个 `-f` 与位置参数之间用单个空格连接。
4. 文件读取失败（不存在、无权限、是目录等 IO 错误）同样报错退出，退出码 `1`。

### `-i/--image` 的边界

- 图片在运行时读取并编码为 data URL 随多模态消息发送；文件不存在或无法读取时由库返回错误，CLI 打印 `Error: ...` 并以退出码 `1` 结束。
- 图片能否被理解取决于当前模型是否具备视觉能力；纯文本模型可能返回协议错误或忽略图片，这属于端点/模型能力，CLI 不做能力探测。
- CLI 不做图片压缩或格式转换，直接发送原文件字节。

## 环境变量

| 变量 | 作用 | 默认值 |
|---|---|---|
| `RATOM_BASE_URL` | OpenAI 兼容端点的基础地址（包含 `/v1`） | `http://localhost:11434/v1`（本机 Ollama） |
| `RATOM_API_KEY` | 请求头 `Authorization: Bearer <key>` 使用的密钥 | `ollama` |
| `RATOM_MODEL` | 模型名 | `minicpm-v4.6:latest` |
| `RATOM_LANG` | 模型面与终端文案语言：`zh` / `zh-cn` / `cn` / `chinese` 为中文，其余或未设置为英文 | 未设置（英文） |
| `RATOM_THINKING` | CLI 思考开关：仅 `0` / `false` / `off`（忽略首尾空白与大小写）关闭思考；未设置、空串或其它任何取值（含 `1`/`true`/`on`）都保持默认开启 | 开启 |
| `RATOM_MAX_TOKENS` | 单次请求的生成 token 上限，正整数（`u32`）；空串、`0`、负数、小数、非数字或溢出值一律视为未设置，不发送 `max_tokens` | 未设置（不发该键，由端点默认值决定） |
| `RATOM_EXTRA_JSON` | 请求体顶层键的 JSON 对象（端点专有或尚未类型化的扩展，如 Ollama `/v1` 的 `{"reasoning_effort":"none"}`），解析为 `ModelParams.extra` 并**平铺**进请求体；未设置或空串视为不附加。非法 JSON、顶层不是对象、空对象 `{}`、含保留键（见下）一律 exit 1 并打印中英双语错误与下一步，**不会静默忽略** | 未设置（空 map，请求体与旧版逐键等价） |

- 前四个变量（`RATOM_BASE_URL` / `RATOM_API_KEY` / `RATOM_MODEL` / `RATOM_LANG`）是库层与 CLI 共用的配置；后三个（`RATOM_THINKING` / `RATOM_MAX_TOKENS` / `RATOM_EXTRA_JSON`）**只由 CLI 解析**，库本身不读取它们——宿主程序请用 `Agent::thinking(...)` 与 `Agent::params(ModelParams { max_tokens: .., extra: .., .. })` 显式设置。
- 变量为空字符串时等同于未设置，回退到默认值（`RATOM_EXTRA_JSON=""` 视为空 map，不报错）。
- 所有变量都在每次运行时读取，修改后无需重新安装。
- `RATOM_LANG` 同时改变发给**模型**的文案（工具描述、参数说明、错误回执、结果标记）与屏幕上的 CLI 输出标签。默认英文；跑中文模型时设 `RATOM_LANG=zh`。
- 默认端点面向本机 Ollama；接入其他服务时同时设置 `RATOM_BASE_URL` 与 `RATOM_API_KEY`，并确认模型名存在。
- 端点的请求路径固定为 `<base_url>/chat/completions`，`base_url` 末尾多余的 `/` 会被去掉。
- `RATOM_THINKING=0` 在请求体中的实际线格式是**省略** `enable_thinking` 键（库的既有约定：开启时发 `"enable_thinking":true`，关闭时不发该键），而不是发 `"enable_thinking":false`。它**不会**自动发送任何厂商键。在本机 Ollama `0.40.25` 的 `/v1/chat/completions` 上，仅省略 `enable_thinking` 并不能停思考，实测有效的 `/v1` 开关是 `reasoning_effort:"none"`（经 `RATOM_EXTRA_JSON` 透传）；原生 `/api/chat` 的 `think:false` 不被 `/v1` 识别，详见下文「端点专有键与思考开关」。
- `RATOM_MAX_TOKENS` 只设置 `max_tokens` 一个字段；`top_p` / `top_k` / `seed` / `stop` / 惩罚项等其它 `ModelParams` 字段 CLI 没有环境变量入口，需要在宿主代码中通过 `Agent::params(...)` 设置。
- `RATOM_EXTRA_JSON` 的键是请求体**顶层键**（端点专有键或尚未类型化的标准扩展），值为任意 JSON（字符串、数字、布尔、数组、嵌套对象均可），与 `model` / `messages` / `temperature` 等同级，不会嵌套成 `extra` 对象。保留键共 14 个，禁止经此覆盖或重复：`model`、`messages`、`tools`、`temperature`、`stream`、`stream_options`、`enable_thinking`、`max_tokens`、`top_p`、`top_k`、`seed`、`stop`、`presence_penalty`、`frequency_penalty`；空字符串键同样拒绝。错误在发起网络请求前打印到标准错误（中英双语）并以退出码 `1` 结束。
- `RATOM_EXTRA_JSON` 只负责把键原样送达请求体，**不保证端点识别或生效**：哪些键有效取决于端点、版本与模型。例如 Ollama 原生 `/api/chat` 用 `think:false`，而 OpenAI 兼容 `/v1/chat/completions` 用 `reasoning_effort:"none"`；不要把一个端点的键照搬到另一个通道。

示例：

```bash
# 切换本机 Ollama 的模型
RATOM_MODEL=qwen3.5:2b ratom "用一句话介绍 Rust"

# 关闭思考并限制生成长度（纯 CPU 上避免思考模型无界跑几百秒）
# RATOM_THINKING=0 只省略 enable_thinking；Ollama /v1 上还要透传 reasoning_effort=none 才真正停思考
RATOM_MODEL=qwen3.5:2b RATOM_THINKING=0 RATOM_MAX_TOKENS=64 \
  RATOM_EXTRA_JSON='{"reasoning_effort":"none"}' \
  ratom "用一句话介绍 Rust"

# 把仓库里的文本文件内联进问题，并附一张图片
ratom -f docs/USAGE.md "总结这份文档的章节" -i shot.png "图里有什么？"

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

CLI 直接使用库的默认配置，除 `RATOM_THINKING`、`RATOM_MAX_TOKENS` 与 `RATOM_EXTRA_JSON` 外不暴露其它参数开关：

| 参数 | 取值 | 是否可通过环境变量覆盖 |
|---|---|---|
| 温度 | `0.7` | 否（需改源码或用库 API） |
| 单次模型请求超时 | `600` 秒 | 否 |
| 最大思考轮数 | `30` | 否 |
| 思考模式（`enable_thinking`） | 默认开启；`RATOM_THINKING=0/false/off` 时关闭（线格式为省略该键） | 是，仅上述三个关闭值；**不写厂商键** |
| 生成 token 上限 `max_tokens` | 默认不发送（由端点决定）；`RATOM_MAX_TOKENS=<正整数>` 时发送 | 是，仅正整数 |
| 端点专有/未类型化顶层键（如 Ollama `/v1` 的 `reasoning_effort`） | 默认不发送（`extra` 为空 map）；`RATOM_EXTRA_JSON='{"键":值}'` 时平铺进请求体 | 是，仅一个非空 JSON 对象；保留键、空对象、非法 JSON 被拒绝（exit 1） |
| 其它采样参数（`top_p`/`top_k`/`seed`/`stop`/`presence_penalty`/`frequency_penalty`） | 全部缺省、线格式省略 | 否（需用库 `Agent::params(ModelParams { .. })`） |
| 流式输出 | 始终开启 | 否 |
| 系统提示 | 自动加载当前工作目录的 `AGENTS.md`（存在且非空时） | 否 |

如果模型端点不接受 `enable_thinking` 字段、思考耗时过长，或需要调整温度 / 超时 / 最大轮数 / 其它采样参数，需要修改 `src/bin/ratom.rs` 中的 builder 调用（如 `.thinking(false)`、`.params(..)`、`.timeout(...)`、`.max_iterations(...)`），或直接在宿主程序中使用库 API。端点专有键（如 Ollama 的 `think`）优先用 `RATOM_EXTRA_JSON` 透传，不必为此改源码。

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

# 关闭思考 + 限长，避免纯 CPU 上思考无界生成
RATOM_THINKING=0 RATOM_MAX_TOKENS=64 RATOM_MODEL=qwen3.5:2b ratom "用一句话介绍 Rust"

# Ollama /v1 上真正停止思考：RATOM_THINKING=0 只省略 enable_thinking，还要透传 reasoning_effort=none
RATOM_EXTRA_JSON='{"reasoning_effort":"none"}' RATOM_THINKING=0 RATOM_MAX_TOKENS=400 \
  RATOM_MODEL=minicpm-v4.6:latest ratom -i /tmp/a_Q版.jpg "用中文写一句50字以内的相册描述"

# 内联一个 UTF-8 文本文件并提问（文件超长会在 25000 字符处头尾截断）
ratom -f README.md "用三句话概括这个项目"

# 附一张本地图片（模型需具备视觉能力）
ratom -i /tmp/shot.png "图里的主色是什么？用一个词回答"

# 多个文件与图片、位置参数混排，顺序即拼接顺序
ratom -f a.md "先读这个" -f b.md "再读这个" -i c.png "最后看图"
```

## 限制

- 单轮问答：每次运行只提问一次，不支持交互式多轮对话。
- 无自定义系统提示：系统提示只来自当前工作目录的 `AGENTS.md`，没有额外内置提示词。
- 图片输入仅支持 `-i/--image <path>` 附加本地图片，文本文件仅支持 `-f/--file <path>` 内联 UTF-8 文本；没有自定义历史上下文、自定义工具、循环钩子、运行控制平面等库能力，这些需要在宿主代码中使用库 API。
- 不支持程序内取消：CLI 没有接入 `Cancel` 令牌，Ctrl-C 只会按系统默认行为直接终止整个进程，不会走库的取消路径。
- 流式阶段思考与正文混在一起，且最终回答会重复打印一次，适合人工观察，不适合直接作为机器解析的最终答案；脚本里请从输出末尾的 `Answer: ` 行（中文 `回答: `）或直接使用库 API 获取 `Outcome::Answer`。
- 仍然没有 `--help` / `--version`：这两个 token 以及任何未识别选项都会按旧规则拼成问题文本（`--` 之后尤其如此）；CLI 只解析 `-i/--image` 与 `-f/--file`，模型配置只能通过环境变量覆盖，没有 `--model` 一类命令行参数。

## 端点专有键与思考开关（2026-12-26 真图实测）

`RATOM_EXTRA_JSON` 是端点专有键的透传通道，但**键是否生效取决于端点与通道**。本节是 2026-12-26 在本机 Ollama `0.40.25`（Intel i5-10500，纯 CPU，单并发槽，串行）上用同一张真图 `/tmp/bega-ai/a_Q版.jpg`（130992 字节 JPEG）和固定提问「用中文写一句50字以内的相册描述」测得；每个模型先做一次同图 `max_tokens=1` 热身把视觉塔与权重载入内存，热身耗时不计入。HTTP 探针走 `/v1/chat/completions`（`temperature=0.7`、`max_tokens=400`、流式 `stream_options.include_usage`），原始 SSE 与结果 JSON 留存于本单验收 artifacts 的 `r6/`。

### 关键结论：`think:false` 是原生 `/api/chat` 的键，不是 `/v1/chat/completions` 的开关

- Ollama 官方文档的 `/v1/chat/completions` 支持字段表包含 `reasoning_effort` / `reasoning` / `effort`，**不包含** `think` 与 `enable_thinking`；`think` 记载在原生 `/api/chat`（与 `/api/generate`）以及 `/v1/responses` 扩展下。来源：<https://docs.ollama.com/api/openai-compatibility>、<https://docs.ollama.com/capabilities/thinking.md>。
- `/api/show` 元数据：`qwen3.5:2b` 为 `thinking.values=[false,true]`（支持布尔关闭）；`minicpm-v4.6:latest` 的 `thinking` 为 `null`（无关闭值元数据，文档说明这类模型可能沿用自身行为，不能关闭时降到最低档）。
- 因此在 CLI 使用的 `/v1` 通道上，`RATOM_THINKING=0`（省略 `enable_thinking`）与 `RATOM_EXTRA_JSON='{"think":false}'` 都**没有**清空 reasoning；实测有效的 `/v1` 开关是 `RATOM_EXTRA_JSON='{"reasoning_effort":"none"}'`（布尔模型上 `"none"` 映射为 `false`）。

### 表 A：`minicpm-v4.6:latest`（CLI 默认模型），热缓存配对

三次请求背靠背、同一图片与提问，`prompt_tokens=354/356`、`cached_tokens≈352`（前缀与图片已缓存），仅顶层额外键不同：

| 请求体顶层键 | elapsed | reasoning 字符 | content 字符 | completion / prompt tokens | finish_reason |
|---|---:|---:|---:|---:|---|
| 无（等价 `RATOM_THINKING=0`，省略 `enable_thinking`） | 5.91s | 232 | 40 | 159 / 354 | `stop` |
| `"think":false`（简报中的 B，`/v1`） | 6.31s | 206 | 37 | 171 / 354 | `stop` |
| `"reasoning_effort":"none"` | **1.17s** | **0** | 57 | **31** / 356 | `stop` |

- 无键与 `think:false` 两档耗时、reasoning 长度接近，**未观察到** `think:false` 在 `/v1` 上的关闭效果；`reasoning_effort:"none"` 使 reasoning 归零、completion tokens 约降到 1/5（159→31）、热缓存墙钟约降到 1/5（5.91s→1.17s）。
- 三次 content 都含只有看图才能说出的细节（青绿色长发/发丝、花朵/花饰、花纹服饰），视觉输入生效。`reasoning_effort:"none"` 那次正文为：「这是一位 adorned 的可爱女孩，青绿色的长发点缀着五彩花朵，穿着花纹服饰，眼神温柔，整体充满童话般的梦幻感。」（其中混入英文单词 `adorned` 是该模型本次生成质量问题，原样记录。）
- 温度采样存在波动：热身之后的第一轮（缓存 350）无键档为 10.71s / reasoning 412 字 / content 40 字 / 270 tokens，`think:false` 档为 5.79s / 201 字 / 49 字 / 155 tokens；与上表方向一致（`think` 无稳定清空效果），但单次数字不做跨轮拼接。

### 表 B：`qwen3.5:2b` 同图同问（补充对照，模型与表 A 不同，禁止跨表拼数字）

`/v1` 三档为非流式（`stream:false`），`reasoning_effort` 一档为流式，耗时受流式/非流式影响，**只比较 reasoning/content/tokens/finish**：

| 通道与顶层键 | elapsed | reasoning 字符 | content 字符 | completion / prompt tokens | finish_reason |
|---|---:|---:|---:|---:|---|
| `/v1` 无额外键（A） | 46.14s | 658 | 0 | 400 / 687 | `length`（思考耗尽预算，正文为空） |
| `/v1` `"think":false` | 37.63s | 484 | 38 | 331 / 687 | `stop` |
| `/v1` `"enable_thinking":false` | 46.40s | 634 | 0 | 400 / 687 | `length` |
| `/v1` `"reasoning_effort":"none"` | 5.25s（流式） | **0** | 61 | **45** / 689 | `stop` |
| 原生 `/api/chat` `"think":false`（地面真值对照） | 24.31s | **0** | 49 | 34 / 685 | `stop` |

- `qwen3.5:2b` 上 `/v1` 的 `think:false` 与 `enable_thinking:false` 仍有数百字 reasoning；`reasoning_effort:"none"` 与原生 `/api/chat` 的 `think:false` 都把 reasoning 压到 0，且 content 含「青绿色长发、繁花/花环、和服花纹」等看图细节。
- 原生 `/api/chat` 那组证明模型本身**可以**关闭思考，差异在通道键位，而非模型不支持。

### CLI 端到端证据（真实二进制，`target/debug/ratom`，mtime 新于源码）

在无 `AGENTS.md` 的目录运行（CLI 仍会带 `Bash` 工具声明，故 prompt token 与纯 HTTP 探针不同，不与表 A/B 直接比 token）：

```bash
# 简报指定的 think:false：接线成功，但 /v1 不识别，思考段仍在（rc=0，real 47.98s，最终 Answer 为空，撞 400 token 上限；同命令早先一次为 31.14s，同样思考段很长、Answer 空）
RATOM_THINKING=0 RATOM_MAX_TOKENS=400 \
  RATOM_EXTRA_JSON='{"think":false}' \
  ratom -i /tmp/bega-ai/a_Q版.jpg "用中文写一句50字以内的相册描述"

# 同一透传通道换成 /v1 有效键：rc=0，real 1.64s，无思考段，正文含看图细节
RATOM_THINKING=0 RATOM_MAX_TOKENS=400 \
  RATOM_EXTRA_JSON='{"reasoning_effort":"none"}' \
  ratom -i /tmp/bega-ai/a_Q版.jpg "用中文写一句50字以内的相册描述"
```

第二次终端实际输出（流式区与最终 `Answer:` 各打印一次正文；模型本次混入英文单词 `sparkle`，原样记录）：

```text
Question: 用中文写一句50字以内的相册描述
Thinking: 这是一位色彩斑斓的动漫女孩，青绿色头发上缀满五彩花朵，眼睛 sparkle，身穿印花服饰，传递着童话般的梦幻感。

Answer: 这是一位色彩斑斓的动漫女孩，青绿色头发上缀满五彩花朵，眼睛 sparkle，身穿印花服饰，传递着童话般的梦幻感。
```

配置错误在发请求前 exit 1（中英双语，`RATOM_LANG` 只决定先后顺序，两种语言都打印）：`RATOM_EXTRA_JSON='{}'`（空对象）、`'{"model":"evil"}'`（保留键）、`'{not-json'`（非法 JSON）均为退出码 `1`，stderr 含下一步与 `reasoning_effort` 示例；完整输出见验收 artifacts 的 `r6/cli-*.log`。

### 与此前一手数字的关系

本单开工前记录的「省略 `enable_thinking` 47.6s / 显式 `false` 16.5s / 原生 `think:false` 5.0s 无 reasoning」来自不同脚本与通道：其中生效的 `think:false`（`/tmp/bega-ai/vtest3.py`、`vtest.py`、`bench2.py`）请求的是**原生 `/api/chat`**；CLI 只说 `/v1`，所以 CLI 端到端仍会思考。本单在同一 `/v1` 通道、同一真图上复现并定位了这一差异，未把原生通道的耗时与 `/v1` 数字拼成一条提速曲线。

## 端点兼容性实测（本机 Ollama）

以下为 2026-12-26 在本机对 `http://localhost:11434/v1/chat/completions`（Ollama `0.40.25`，模型 `qwen3.5:0.8b`，纯 CPU）的**直接 HTTP 实测**，每个请求都带 `max_tokens=16` 与 `enable_thinking=false` 兜底以避免无界生成；结论只代表该端点与该模型版本。

| 字段 | 实测 HTTP | 可观察到的效果 | 结论档位 |
|---|---|---|---|
| `max_tokens` | 200 | `usage.completion_tokens=16`、`finish_reason="length"`（达到上限截断） | 已验：端点接受且限长生效 |
| `top_p` | 200 | 仅确认被接受；采样分布变化未做对照 | 已验接受；生成效果未验 |
| `top_k` | 200 | 仅确认被接受（Ollama 支持该厂商扩展）；采样效果未验 | 已验接受；生成效果未验 |
| `seed` | 200 | 仅确认被接受；同种子可复现性未做对照 | 已验接受；复现效果未验 |
| `stop` | 200 | 传入 `["\n"]` 时 `finish_reason="stop"`、`completion_tokens=4`，在换行处提前结束 | 已验：停止序列生效（该次请求） |
| `presence_penalty` | 200 | 仅确认被接受；惩罚效果未做对照 | 已验接受；生成效果未验 |
| `frequency_penalty` | 200 | 仅确认被接受；惩罚效果未做对照 | 已验接受；生成效果未验 |
| 七字段组合 | 200 | `stop` 仍提前结束（`finish_reason="stop"`） | 已验：组合请求被接受 |
| 未知字段 `__not_a_real_field__`（对照） | 200 | Ollama 忽略未知字段，未返回 400 | 已验：本机 Ollama 不做严格字段校验 |

补充与边界：

- 以上「200」只证明**该 Ollama 版本不拒绝这些键**，不代表所有 OpenAI 兼容端点都接受。`top_k` 不是官方 OpenAI 线协议字段，严格端点可能返回 400；因此库的默认值是 `None`（线格式省略），只有确认端点支持时才通过 `ModelParams.top_k` 设置。
- 库在发送前会拒绝 `top_p` / `presence_penalty` / `frequency_penalty` 的非有限浮点（`NaN` / 无穷大），因为 serde 会把它们序列化成 `null`，而端点通常要求数字；这是本地错误（`LlmError::Protocol`），不会发出请求。库**不**做端点取值范围裁剪（例如不强制 `top_p∈[0,1]`），范围合法性由端点判定。
- **思考开关已有真图对照结论（2026-12-26）**：早先在 `max_tokens=16/32` 小预算下观察到 `enable_thinking:false`、`think:false`、`/no_think` 的 `reasoning` 仍非空、`content` 为空且 `finish_reason="length"`，当时因预算太小标记为未验。本单给足 `max_tokens=400` 并用真图同问对照后确认：在 Ollama `0.40.25` 的 `/v1/chat/completions` 上，`enable_thinking:false` 与顶层 `think:false` 均不能清空 reasoning（`think` 属原生 `/api/chat` 与 `/v1/responses`），而 `reasoning_effort:"none"` 可将其压到 0；详见上文「端点专有键与思考开关」。库仍只按既有约定发送 `enable_thinking`（开启为 `true`，关闭为省略），`reasoning_effort` 等扩展键经 `ModelParams.extra` / `RATOM_EXTRA_JSON` 透传，不做内置字段。
- 表中没有覆盖 `response_format` 与 `reasoning_effort`：这两个字段不在本次 `ModelParams` 范围内，库不会发送。
