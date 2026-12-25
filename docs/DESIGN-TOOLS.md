# ratom 工具集设计（DESIGN-TOOLS）

本文件描述 ratom 的**参考工具集**规格。它不是内核契约的一部分：内核只认 `Tool` / `ToolExecutor` 两个 trait（见 `DESIGN.md` 3.7、4），本文件描述的是「在这两个 trait 之上，一套生产可用的工具集应该长什么样、为什么这么切、Rust 里怎么落地」。

- 面向使用者的用法见 `TOOL_GUIDE.md`；本文件面向实现者与评审者。
- 与内核冲突时以 `DESIGN.md` 为准；本文件除三处已拍板的内核扩展（§2.7 读图通道、§10.3 结果兜底、§10.4 只读并发调度）外，不引入新的内核概念、事件或全局状态。这三处与 `DESIGN.md` / `AGENTS.md` 的既有红线直接冲突，已随阶段 A 落地同步修订（§十二）。阶段 A（内核边界、地基、文件类、`bash` 补齐）、阶段 B（任务类、提问类）与阶段 C（技能类）均已落地。
- 参考实现取自 goharness 的 `tools` 包（Go）。功能对齐，结构不照搬；差异与不做的工具集中在 §十一。
- 已按架构评审做过一轮删减（§十三 7–11）：不做读去重/负缓存/`Scope`、不做技能去重、不做 `Guarded` 装饰器、任务类合并为全量替换两工具。
- 已对照 OpenAI Codex（`codex-rs`，2026-12 主分支）做过一轮对标（§十三 12）：头尾截断、并行工具、三态授权 + 前缀规则、任务回执瘦身、`ask_user` 形状、读图独立限额与 `detail`、受保护路径；Codex 的持久命令会话、`apply_patch`、主动提权等记入 §十二 后续议题。

---

## 〇、类关系骨架

先看关系，再看每个工具的参数与回执。图是设计，后面各节的代码是这份设计的一种实现。

```mermaid
classDiagram
direction TB

    namespace kernel_protocol {
        class Tool {
            <<interface>>
            +name() str
            +description() str
            +parameters() Value
            +execute(cx, args) Result~ToolResult, BoxError~
            +supports_parallel() bool
        }
        class ToolExecutor {
            <<interface>>
            +execute(cx, name, args) Result~ToolResult, BoxError~
            +tools() ToolSpec
            +supports_parallel(name) bool
        }
    }

    namespace assembly {
        class Toolbox {
            <<ToolExecutor 实现>>
            +register(tool) Self
            +get(name) dyn Tool
        }
        class Toolkit {
            <<宿主便利层>>
            +file_state(s) Self
            +policy(p) Self
            +tasks(t) Self
            +skills(r) Self
            +preset(p) Self
            +with_limits(l) Self
            +bash_timeout(d) Self
            +bash_env(vars) Self
            +task_tools(agent) Agent
            +skill_tool(agent, r) Agent
            +install(agent) Agent
        }
    }

    namespace tool_impl {
        class Bash
        class FileTools {
            <<ls read grep glob write edit>>
        }
        class TaskTools {
            <<task_write task_list>>
        }
        class SkillTool
        class AskUserTool
    }

    namespace host_capability {
        class FileState {
            <<interface>>
        }
        class PermissionPolicy {
            <<interface>>
        }
        class TaskStore {
            <<interface>>
        }
        class SkillRegistry {
            <<interface>>
        }
    }

    class Agent {
        <<内核>>
    }

    Bash ..|> Tool
    FileTools ..|> Tool
    TaskTools ..|> Tool
    SkillTool ..|> Tool
    AskUserTool ..|> Tool

    Toolbox ..|> ToolExecutor
    Toolbox o--> Tool : 注册表
    Toolkit ..> Tool : 注册
    Toolkit ..> Agent : install（注册 + 注入）

    FileTools ..> FileState : 运行期 cx.get
    FileTools ..> PermissionPolicy : 运行期 cx.get
    TaskTools ..> TaskStore : 运行期 cx.get
    SkillTool --> SkillRegistry : 构造期绑定
```

读图三条规则：

1. **内核只认最上面两个框。** `Tool` 与 `ToolExecutor` 是内核契约（`DESIGN.md` 3.7、4）；下面所有工具、装配层、宿主能力本文件都是建议，宿主可以一套都不用。
2. **所有工具实现同一个接口，所以可以任意取用。** 注册 `read` + `write` 而不注册任务类，编译与运行都不受影响——这是 §1 第 2 条"可单独取用"在类型上的保证。内核侧没有"必须存在某工具"的假设。
3. **宿主能力分两个时刻进入，线型不同。**
   - `-->` **构造期绑定**：能力与工具身份绑定，工具构造时必需，缺了就拿不到实例。`SkillRegistry` 属此类。
   - `..>` **运行期取用**：状态与工作区/会话绑定，工具在 `execute` 里 `cx.get::<Arc<dyn T>>()` 取，缺了按 §4.3 降级表处理，不报错不 panic。`FileState` / `PermissionPolicy` / `TaskStore` 属此类。

   这个区分不是风格：构造期绑定的是"这个工具凭什么叫得了外部能力"，运行期取用的是"这一次执行发生在哪个工作区"。前者错了是装配错误，后者错了只是能力缺失。

### 扩展路径

三件事，全部在宿主侧完成，内核零改动：

| 要加什么 | 做什么 | 内核改动 |
|---|---|---|
| 一个新工具 | `impl Tool for X`，交给 `Toolbox`/`Toolkit` 注册 | 0 行 |
| 一种新的宿主能力 | 新增一个 `Send + Sync` trait，工具里 `cx.get` 取 | 0 行 |
| 一套工具组合 | 新增 `Preset` 分支，或链式增删 | 0 行 |

反过来说：**任何需要改内核才能加进来的工具，都说明它越界了**——它要么在造新事件，要么在改 ReAct 状态机，二者都属于 `AGENTS.md` §2 红线。

## 一、定位与边界

内核只做 ReAct 编排。工具是宿主注入的普通 Rust 类型，满足五个约束：

1. **内核感知最小**：工具不新增事件类型、不改 ReAct 状态机。输出只有一种形态 `Result<ToolResult, BoxError>`——成功带文本/图片，需要人回答就把请求放进 `ToolResult.request`，可恢复失败给 `Err`。内核侧仅三处已拍板扩展：读图通道（§2.7，追加一条携带 `Part::Image` 的用户消息）、结果硬上限与 panic 兜底（§10.3）、连续只读工具并发调度（§10.4）；除此之外不引入新的事件、消息语义或全局状态。
2. **可单独取用**：下游可以只注册 `read` + `write`，不注册任务类。工具之间不得有「缺了某个工具就编译不过」的依赖。
3. **不持有全局可变状态**（`AGENTS.md` §2）。工具有两种合法形态：
   - **无状态**：所有输入来自参数与 `RunCx`。
   - **外部持有状态**：状态由宿主构造，经 `.value(...)` 注入，工具从 `cx.get::<T>()` 取。
4. **模型参数一律不可信**：参数解析失败必须是 `Err`，回执必须带下一步指引。
5. **柔性异常处理是执行机制的一部分**（§三）：任何非正常路径都必须返回「错误事实 + 原因 + 下一步处理办法」，由内核以 `工具执行失败: <文本>` 反喂模型上下文；只陈述失败事实视为缺陷。

由此推出与 goharness 最大的结构差异：**工具集不内置存储、不内置权限引擎、不内置去重全局表**。内核有会话（`Session` trait 与默认实现，见 `DESIGN-SESSION.md`），但**工具不感知会话**；任何「按会话记住上一次读了什么」「按会话记录任务清单」「按会话记住授权」的能力，只能是宿主注入的 trait 对象；会话隔离由**注入实例本身**表达（§4.1），工具层**不引入 `Scope` 键**。

### 1.1 工具范围

本设计覆盖四类 10 个新增工具（不含既有的 `bash`；模型可见工具名合计 11 个）。

其中 9 个随 `tools` feature 落在 `src/tools/`；`skill` 在 `src/skill.rs`（内核，始终编译）。派发、收集、多 Agent 编排不在本文件范围内——它们属于应用层，见 `DESIGN.md` §九。

| 类 | 工具 | 状态 | 回执语义 | 关键差异 |
|---|---|---|---|---|
| 文件 | `ls` `read` `grep` `glob` `write` `edit` | 无（读前写校验靠注入 `FileState`） | 直接给内容（`read` 读图带图片附件） | 唯一有「读前写校验 + 读图」价值的一类 |
| 技能 | `skill` | 无状态（native 下默认发现 `.agents/skills`，可注入 `SkillRegistry` 覆盖） | 返回技能正文 | 只读，一次性加载进上下文 |
| 任务 | `task_write` `task_list` | 有（注入 `TaskStore`） | 返回清单快照 | 唯一有「模型自维护清单」的一类 |
| 提问 | `ask_user` | 无 | 停下来问人 | 唯一以「运行结束」收尾的一类 |

**命名规则**（已拍板，§十三 第 3 条）：

- **模型可见的工具名字符串一律 snake_case**（Rust 函数命名规则）：`bash` `ls` `read` `grep` `glob` `write` `edit` `skill` `task_write` `task_list` `ask_user`。
- **Rust 结构体一律 PascalCase**，新工具加 `Tool` 后缀（`LsTool` `ReadTool` `GrepTool` `GlobTool` `WriteTool` `EditTool` `SkillTool` `TaskWriteTool` `TaskListTool` `AskUserTool`），避免与 `std::io::Read` 等常见类型撞名。
- 既有结构体 `Bash`（`src/tools/bash.rs`）不改名；其工具名字符串本就是 `bash`，天然符合规则。

**明确不做**（goharness 有、ratom 不纳入；宿主需要时按 `TOOL_GUIDE.md` 自行实现 `Tool`；表中名称为 goharness 原名）：

| 工具 | 不做的理由 |
|---|---|
| `TeamCreate` / `TeamDelete` / `TeamList` / `TeamGetTasks` | 只是任务清单之上的登记表，无运行时语义；多 Agent 协作归应用层（`DESIGN.md` §九） |
| `RunScript` | 与 `bash` 职责重叠；解释器白名单、技能根目录约束、按技能建 venv 属宿主策略 |
| `WebSearch` / `WebFetch` | 引入网络抓取、HTML→Markdown、SSRF、缓存、多引擎回退等一大类依赖与策略；内核只内置 LLM 的 HTTP 客户端 |
| `Sleep` | 多余：阻塞主进程，"等一会儿"该由 `bash` 的 `timeout` 或宿主调度表达（goharness 自身也已停用） |

原设计里的独立授权工具**取消**：授权是工具语义的一部分，由写类工具在 `ToolResult.request` 里表达，宿主经 `PermissionPolicy` 记录批准（§2.5）；独立的授权工具会让「批准了什么」与「随后执行的工具」对不上。

### 1.2 注册粒度与预设

宿主按类注册（经 `Toolkit`，§4.4），不要散装拼装——否则每个宿主都要维护一份「哪几个工具配套使用才自洽」的隐性知识。配对约束：


- `task_write` / `task_list`（共享同一个 `TaskStore` 实例）
- `read` 与 `edit` / `write` 共享同一个 `FileState` 实例（读前写校验）

**预设（preset）**：工具数量直接影响每轮请求的固定开销（§2.2 预算），小模型也不需要一次看到全部工具。`Toolkit`（§4.4）提供三档：

| 预设 | 包含 | 适用 |
|---|---|---|
| `Minimal` | `bash` `read` `write` `edit` | 小模型、只做代码编辑 |
| `Standard` | Minimal + `ls` `grep` `glob` | 通用编码 Agent（默认） |
| `Full` | Standard + `task_write` `task_list` `ask_user` + `skill`（11 个） | 需要待办清单、技能与提问的宿主 |

预设只是注册便利，不是运行时约束；宿主仍可逐类增删。`Preset::Full` 在 native 下未注入 `SkillRegistry` 时自动使用 `FsSkillRegistry`（`.agents/skills` → `~/.agents/skills`），宿主注入即覆盖；wasm 下仅在注入 registry 时注册 `skill`。

---

## 二、Rust 化原则

### 2.1 参数：强类型结构体 + 别名容错

Go 版 `Execute(ctx, params map[string]any)` 由每个工具自己从 map 里取值，类型错了在运行期才发现。Rust 版：

```rust
#[derive(Deserialize)]
struct ReadArgs {
    #[serde(alias = "filePath", alias = "filepath", alias = "path")]
    file_path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}
```

`execute` 内 `serde_json::from_value(args)` 一次完成类型、重命名、别名、可选性校验；失败用 `error::invalid_args(tool, &e)`（§三）构造引导文本，不把 serde 原始报错直接甩给模型。

- **参数主名一律 snake_case**（与工具名规则一致）：schema 与结构体字段用 `file_path`，`filePath` / `filepath` / `path` 作为 `alias` 容错（对齐 goharness `GetFilePath` 的四别名互认）；`working_dir` 接受常见大小写/驼峰变体。模型写错命名风格不应直接变成「缺参」。
- schema 以 JSON 常量提供，**不引入 `schemars`**：schema 常量与 struct 双份维护是确定的成本，但换来零依赖、零宏展开、可逐字审阅的模型契约文本；等 schema 漂移开始出事故再评估。
- **一致性由测试守护**：每个工具必须有 `schema 必填字段 ⊆ struct 必填字段` 用例，且每个 `alias` 都有解析用例，防止 schema 声明了 `required` 而 struct 是 `Option`（模型给了值却被静默忽略）。

### 2.2 元信息：不加 ToolMeta，description 承担两层文本，且有预算

goharness `ToolInfo` 的 `Tags`、`SecurityLevel`、`IsIdempotent`、`IsReadOnly`、`TimeoutSec`、`MaxResultSizeChars` 在 ratom 里**不加**对应结构：

| 字段 | goharness 的消费者 | ratom 的对应机制 |
|---|---|---|
| `SecurityLevel` | 沙箱策略、注册表过滤、审计 | 无沙箱/审计层；安全语义由工具自己用 `ToolResult::needs_input`（可覆盖授权）与硬拒绝表达（§2.5） |
| `Tags` | `FindAvailable` 的 keyword/terms 过滤（工具组是独立的 `toolGroupMaps`） | 注册即分组（§1.2），不做动态过滤 |
| `IsIdempotent` | 重试器 | ratom 不做重试（红线） |
| `IsReadOnly` | 权限引擎、审计 | 无审计层；只读工具不问人即可 |
| `TimeoutSec` | 执行器统一施加 deadline（默认 5 分钟） | 工具自己管（`grep`/`glob` 30s、`bash` 默认 120s、上限 300s）；内核兜底见 §10.3 |
| `MaxResultSizeChars` | 执行器默认 25000 字符截断（`-1` 关闭） | 工具自己裁剪（§10.2）；内核硬上限见 §10.3 |

**但 `ToolInfo.Prompt` 对应的一层不能丢**：goharness 每个工具有 `Description`（一行）+ `Prompt`（使用纪律），adapter 把两者合并成发给 LLM 的 description。ratom 的 `Tool` 没有独立 `prompt()`，约定由 `description()` 承担两层文本：

- 首行一句话：这是什么（供模型在工具列表里做选择）。
- 空行后：使用纪律（何时用、何时不用、怎么用）。例：`bash`「文件搜索、内容检索、文件读取与编辑请用 glob/grep/read/edit/write，bash 只承担构建、测试、进程管理」；`edit`「同一文件的连续编辑无需重复 read；多处替换用 replace_all 或 limit」；`write`「覆盖已有文件前必须先用 read 读取」。
- 纪律不写进参数 `description`（schema 只讲参数），不写模型没有概念的内部机制（daemon、轮询器、幂等状态机）。
- `ToolSpec.description` 原样发送，`Toolbox::specs()` 不需要合并逻辑，description 合并无需内核改动。

**description 预算（硬约束）**：工具描述与 schema 是每轮都进请求的固定成本，必须设上限并用测试断言：

- 单工具 `description()` ≤ 1200 字符（约 300 token）；schema 的 `description` 字段只写参数含义，≤ 200 字符。
- 分层字符预算（按字符数断言，与 `src/tools/toolkit.rs` 的门禁一致）：`Standard` 全量 `Toolbox::specs()` < 12000 字符，`Full` < 15000 字符；超预算的测试失败，倒逼删减纪律文案或拆 preset。
- **描述里引用的工具名必须在同一注册集内**：`Minimal` 预设没有 `grep`/`glob`，`bash` 描述不能写「请用 glob/grep」；要么按预设提供不同描述常量，要么纪律文案不点名未注册工具（由 `Toolkit` 选择与预设匹配的描述）。

### 2.3 返回值：一种形态，三个配料

```rust
// src/tool.rs
#[async_trait]
pub trait Tool {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn parameters(&self) -> Value;
    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError>;
    fn supports_parallel(&self) -> bool { false }
}

#[derive(Debug, Clone, Default)]
pub struct ToolResult {
    pub text: String,                        // 回给模型的文本
    pub images: Vec<ImageData>,              // 图片附件
    pub request: Option<ExternalInputRequest>, // 非空 = 这次调用要人给一个回答
}

#[derive(Debug, Clone)]
pub struct ImageData {
    pub mime: String,
    pub data: Arc<str>, // base64，与 Part::Image 同构，零拷贝转 Part
}

impl ToolResult {
    pub fn text(text: impl Into<String>) -> Self;
    pub fn needs_input(request: ExternalInputRequest) -> Self;
    pub fn needs_input_pending(&self) -> bool;
    pub fn is_empty(&self) -> bool;
}
```

**只有一个返回类型，没有「要不要停」的第二个枚举。** 文本、图片、问人请求是同一件事的三种配料：工具只管把这三样装进 `ToolResult` 返回，「这一轮要不要就此收尾」由内核看到 `request` 之后决定（`DESIGN.md` §5.1）。这比把「要不要停」做成第二个枚举少一层包装，也少一处「工具在替内核做编排决定」的错位。

- 文本成功 → `Ok(ToolResult::text(文本))`。
- 带图片的成功（`read` 读图）→ `Ok(ToolResult { text, images, request: None })`（§2.7）。
- 要人回答（授权 / 选择）→ `Ok(ToolResult::needs_input(req))`，`text` 为空：结论还没资格给模型。
- 可恢复失败 → `Err(引导文本)`（§三），内核回传 `工具执行失败: <文本>`，`success=false`。
- 不完整成功（截断、跳过、超时部分结果、仍有任务运行中）→ `Ok`，但文本必须带 `[未完成]` / `[已截断]` / `[跳过 N]` 标记与下一步指引（§3.2 R6）。
- **工具是唯一的格式化责任人**，回执必须自解释；不允许「见上文」式短回执（这是不做读去重的原因之一，§十三 第 7 条）。
- JSON 只在返回值本身就是给下游程序解析的结构时使用，并附人类可读摘要。

### 2.4 状态注入契约，不是全局表

goharness 的读前写状态是包级 `sync.Map`。ratom 明禁可变全局状态，改为宿主注入的 `FileState`（§四）；**取不到就不做读前写校验**，不降级为全局表。会话隔离靠「注入实例即作用域」：宿主想按会话分片就注入按会话构造的实例，想共享就注入同一个实例，工具不猜会话（§4.1）。

### 2.5 权限：把决定交出去，由宿主回答

goharness 的权限是「执行前 `Grant()` 预检 → 未放行则存 `PendingPermission` → 用户 `PermissionAllow` 后由 runtime 用原参数**执行工具** → 把真实结果作为 tool 结果追加」，LLM 全程看不到授权中间态。

ratom 不持有任何 pending 状态：写类工具在副作用**之前**把决定权交出去，返回 `ToolResult::needs_input`，内核就此收尾本次运行。宿主回答后重起一次运行，模型按回执重新调用工具，第二次 `decide` 命中 `Allow` 才真的执行（**重入式**，§十三 第 1 条）：

```
1. 写类工具在副作用前调用 policy.decide(tool, args) → ApprovalDecision（§4.2）
   （policy 由宿主经 .value(Arc<dyn PermissionPolicy>) 注入）。
   - Allow  → 直接执行。
   - Forbid(reason) → 硬拒绝：Guided Err，回执写明原因与「批准也无法继续」（§三 R9）。
   - Prompt → 进入第 2 步。
2. Prompt 且操作可覆盖 → 返回
   Ok(ToolResult::needs_input(ExternalInputRequest::new(
       "bash", args.clone(),
       json!({"path": ..., "reason": "...", "justification": "...",
              "prefix_rule": ["git", "pull"], "recoverable": true}),
   )))
   不产生任何副作用。
   justification / prefix_rule 来自模型填写的同名参数（bash 专用，§5.7），宿主授权界面原样展示。
3. 宿主渲染并回答：结果是一个 ExternalReply（approved + answer），
   approved=false（含用户取消）与拒绝同义。
4. 宿主把回答写成 tool 消息后重起一次运行：
   let mut msgs = out.messages().to_vec();
   msgs.push(Message::tool(call_id, reply.as_tool_text()));
   Agent::resume(msgs).run_with(&mut session)
5. 模型重新调用工具 → decide 命中 Allow → 真正执行并返回结果。
```

- **宿主恢复写法**：问人那轮不提交（`DESIGN.md` §3.3），所以会话停在上次提交的位置；`out.messages()` 是完整快照，宿主在其副本上追加 tool 消息再续跑。新运行是新 `run_id`，但注入的 `PermissionPolicy` 实例必须跨两次 run 复用（同一实例即同一作用域，§4.1），否则第二次 `decide` 看不到刚登记的批准。
- **`details` 的键按工具而异**：`write`/`edit` 给 `{path, reason, recoverable}`，`bash` 给 `{command?, working_dir?, justification?, prefix_rule?, recoverable}`；宿主 UI 按存在的键渲染，不假设固定 schema。
- **策略三态、回答二值，两者不在同一层**（`DESIGN.md` §5.3）：三态是**预判**（要不要问、能不能问）；人的实际回答只有「配合 / 不配合」两种，取消归入不配合。`Forbid` 不经过人，所以不产生请求。收窄的是回答的态数，不是策略的态数——混起来会把「硬拒绝、不给问」这个能力砍掉。
- **问人就是这次运行结束**：宿主补答复后新起一次运行即可，内核不保留状态，也没有 pending 队列。代价是模型多一轮调用；零额外轮次需要 resume-execute，本版不做（§十三 第 1 条）。
- **前缀批准（`prefix_rule`）**：`bash` 的授权按命令前缀复用（如 `["git", "pull"]` 批准后，同前缀命令不再逐次询问），由宿主策略对象决定是否采纳、生效范围（一次性 / 会话级）。其他工具仍按「相同工具与参数」匹配。
- **为什么不是宿主批准后内核自动执行**：`RunCx` 只由内核构造（`pub(crate)`），宿主无法直接调用 `Tool::execute`；`Agent::resume` 只接续消息、不重放工具调用。重入式授权在授权闭环本身零内核改动下完成闭环，代价是模型多一轮调用（由 tool 回执明确指示，模型稳定执行）。零额外轮次需要内核提供 resume-execute 能力，**本版不做**，留待后续内核版本评估。
- **未注入 `PermissionPolicy`**：越界写返回 Guided Err（配置缺失，§三），**不产生请求**——否则重入后永远无法放行，形成死循环。工作区内写不需要策略。
- **硬拒绝不产生请求**（`.ssh/`、`.env` 类凭据、设备文件、二进制目标、`.git/`、`.agents/`、`.codex/`、`.aws/`，§5.5 全表）：直接 Guided Err，并说明「批准也无法继续」。理由：`request` 表达「用户可以覆盖的决定」，`Err` 表达「无论如何都不做」；混用会让用户以为批准就能写 `.ssh`。
- **一次性 vs 会话级**由宿主策略实现：`decide` 可以消费批准（一次性）或保持（白名单），`bash` 可按 `prefix_rule` 登记前缀批准。ratom 不规定存储形式。

### 2.6 取消：每个长耗时工具自己查

`grep` / `glob` / `read`（大文件、大图）/ `bash` 在循环中定期检查 `cx.is_cancelled()`（每 1000 个文件或每 50 ms），命中即返回 Guided Err（`我执行 <tool> 时收到取消…不要重试，等待用户下一步指示`）。不查取消的搜索工具会在用户按停止后继续烧 CPU。内核在工具不配合时也会放弃等待并返回 `Error::Cancelled`，但工具仍应尽快自停以释放资源。

### 2.7 读图通道（内核扩展，已拍板）

`read` 要能读图片并与 goharness 功能一致（长边 512px 压缩 + 文本摘要 + 图片进上下文），而旧的「只回一个字符串」只能回文本，必须扩展内核边界。方案即 §2.3 的 `ToolResult { text, images }`（单结构体，不新增变体，以后加音频/文件附件不炸变体）：

**内核行为**（`src/agent.rs`）：

1. 收到 `Done(result)`：`result.text` 进 `Message::tool(call_id, text)`，`ToolExecEnd.result` 只放 `text`（`success=true`）；`result.images` 暂存。
2. 本轮所有工具调用处理完后，若暂存非空，追加一条 `Role::User` 消息（`Message::images(parts)`：`role=User`、`content` 为 `Part::Image` 列表、其余字段为空），经既有 `append_message` 写入并发出 `MessageAppended`（宿主按该事件流重建上下文时不能漏掉图片消息）。
3. **提前退出必须 flush**：同轮后续工具要求人回答、或运行被取消时，循环会提前返回；返回前先把已暂存的图片消息追加进 `messages` 再取快照，否则 `read` 的文本已告知模型「图像在紧随其后的消息里」而实际没有，且 `MessageAppended` 流与 `Complete` 快照不一致。取消路径在收尾 `Complete` 前同样 flush。
4. 图片不进 `Event::ToolExecEnd`（事件只描述文本结果）；需要展示图片的宿主从 `Outcome.messages` / 快照读。
5. 历史只追加：图片消息一经追加不修改、不剔除；`Agent::resume` 的快照天然带上它。

**为什么用独立 user 消息而不是塞进 tool 消息**：OpenAI 兼容端点的 `role=tool` 消息 `content` 只接受文本，混入 `image_url` 会被 400；goharness 同样把工具图片作为独立 user 消息追加（`ImageHook` → `ToolResult.ImageBlocks`）。ratom 的 `to_wire_message` 已支持 user 消息里的 `Part::Image`（转 `image_url` data URL），**适配器零改动**。

**顺序已核对**：`normalize_tool_pairs` 会把 tool 结果拉回所属 assistant 之后、其余消息保持相对顺序；`assistant(tool_calls) → tool… → user(images)` 重排后顺序不变，不会拆散配对。`Message` 目前没有承载图片的 user 构造器（`agent.rs::build_messages` 是手工拼 `Message { role: User, content: parts, .. }`），内核需新增 `Message::images(Vec<Part>)`，`.image()` 与工具图片通道共用。

**`read` 的图片分支**：

- 开关：`FileLimits::image_reading`，**默认 false**（对应 goharness `EnableImageReading`）。理由：图片对非视觉模型无意义且白占上下文；`ReadTool::with_image_reading(true)` 或 `with_limits` 开启。
- 扩展名（大小写不敏感）：`.png .jpg .jpeg .gif .bmp .webp .svg`。
- 预读：**独立限额** `max_image_bytes`（默认 `MAX_IMAGE_BYTES`=10 MiB，可配），不走文本的 `max_read_bytes`（256 KiB 会把截图全拒掉）；超限 `too_large` 引导。
- `detail` 参数（仅图片分支生效，文本分支忽略）：`high`（缺省，压缩到长边 ≤ 512）或 `original`（不缩放、不转码，原始字节 base64 + 原 mime，仍受 `max_image_bytes` 限制；SVG 恒为 original）。对齐 Codex `view_image` 的 `detail: high | original`。注意 `original` 下 10 MiB 原图 base64 后约 13 MiB 直接进上下文，宿主应按模型窗口调低 `max_image_bytes`。
- SVG：不解码不缩放，原文 base64，mime `image/svg+xml`，宽高记 0。
- 位图（`detail=high`）：`image::load_from_memory` 解码（`image` crate，`default-features = false`，features = `png` `jpeg` `gif` `bmp` `webp`）→ 最长边缩到 ≤ 512（不放大）→ 最近邻缩放（对齐 goharness）→ JPEG 编码，质量按原文件大小分档（<1 MiB 90；1–5 MiB 85；>5 MiB 70）。解码失败：原样 base64 + 按扩展名取 mime，宽高 0，文本注明「未能解码，按原始字节回传」。
- 文本摘要（`ToolResult.text`）沿用 goharness 措辞（工具名 snake_case）：

```
[图片已读取并压缩：a.png (512×384 px, 原始 81234 字节, 压缩后 23145 字节)] 图像本体作为视觉附件放进紧随其后的一条消息；要判断画面内容，请看那条消息里的图，不要因为这里只有元数据而认为没读到图。
```

  宽高为 0 时用 `[图片已读取：a.svg (原始 N 字节)] 图像本体作为视觉附件放进紧随其后的一条消息，请以那条消息里的图为准。`
  `detail=original` 时用 `[图片已读取（原始分辨率）：a.png (1920×1080 px, 原始 N 字节)] 图像本体作为视觉附件放进紧随其后的一条消息…`（不写压缩后字节）。

- **不写 `FileState`**：不写 `record_stale`（图片不是 `edit` 的对象）；路径规范化、黑名单、取消检查照常。
- `image_reading=false` 时遇到图片：Guided Err「当前宿主未开启图片读取；图片无法按文本读取。下一步我应该：告知用户该文件是图片，或由宿主用 `.image()` 附带 / 开启 `image_reading`」。
- base64 编码复用内核既有 `base64_encode`（`src/agent.rs` 改为 `pub(crate)` 或移到共享模块），**不新增 base64 依赖**。
- 平台：读图通道（`Done(ToolResult)` + 内核追加）与平台无关，wasm 上的自建工具也可用；`read` 本身属文件类，wasm 下整体 cfg 掉（§五）。

---

## 三、柔性异常处理（所有工具的统一执行机制）

**定义**：工具在任何非正常路径（异常返回、意外中断、超限、资源缺失、部分完成）上，不得只返回错误事实；必须返回「**错误事实 + 原因 + 下一步处理办法**」。内核把 `Err(文本)` 转成 `工具执行失败: <文本>` 的 `role=tool` 消息反喂模型，模型据此自行纠正，而不是面对裸错误原地重试。

### 3.1 统一格式

```rust
// tools::error
pub fn guide(action: &str, cause: &str, next: &str) -> String {
    format!("我{action}。\n原因：{cause}。\n下一步我应该：{next}")
}

/// 原因即错误本身（缺参、解析失败、取值非法）时省掉原因行，避免同义反复。
pub fn guide_short(action: &str, next: &str) -> String {
    format!("我{action}。\n下一步我应该：{next}")
}
```

最终模型看到的是：

```
工具执行失败: 我尝试读取文件 "/x"，但该文件不存在。
原因：目标路径在文件系统中不存在（ENOENT），可能是路径拼写或相对基准有误。
下一步我应该：使用 glob 或 ls 工具定位正确路径后重新读取。
```

缺参场景（`guide_short`）：

```
工具执行失败: 我调用 read 时缺少参数 "file_path"。
下一步我应该：按工具参数说明补齐 file_path 后重新调用。
```

`工具执行失败: ` 前缀由内核添加（`AGENTS.md` §3 固定），**工具文本内不得重复该前缀**。

### 3.2 硬规则

- **R1** 所有 `Err` 必须由 `tools::error` 构造，禁止裸字符串错误。测试守护：每个工具每个 `Err` 分支断言回执含 `下一步我应该`。
- **R2** 可预知错误给精确指引；**未知错误原样返回，禁止「请重试」式空话**——未知错误无法预知解法，空泛话术会诱导（尤其是小模型）陷入重试死循环。
- **R3** 已是引导格式的错误（含 `下一步我应该`）不得二次包装，避免破坏精确指引。
- **R4** 底层错误只作补充：`pub fn with_detail(cause: &str, err: impl std::fmt::Display) -> String` 把底层错误截断到 120 字符后附在原因末尾，不整段塞进 `cause`。
- **R5** 指引写进**回执文本**，不写进 `description`（description 只放「这是什么、参数怎么用」；它是每轮都进请求的持久开销）。
- **R6** **不完整成功**（截断、跳过、超时部分结果、部分任务运行中）走 `Done`，但文本必须带标记与下一步：`…已截断 N 字符…`（头尾保留，§10.3）、`[跳过 K 个超大文件]`、`[未搜完：超时 30s，结果不完整]`。只给部分结果而不标注，模型会误以为「没有更多」。
- **R7** 文件不存在统一经 `error::file_error` 分类，并附加同目录相似路径建议（最多 3 个，`您是不是要找以下其中一个?`）。
- **R8** 失败必须保留现场：`bash` 非零退出把 stdout/stderr 随错误带回；`edit` 未命中带文件行数与最近似行；唯一性冲突带各出现行号；`read` 超预算带当前范围与总行数。
- **R9** 可覆盖授权（`ToolResult::needs_input`）与硬拒绝（Guided Err）严格分离（§2.5），硬拒绝必须写明「批准也无法继续」。
- **R10** 引导方向遵循「续跑优先」：能继续既有工作（缩小范围、分页、修正参数、复用会话）就不引导重新开始；只在无锚点时引导新建/重新派发。
- **R11** **原因可省**：`missing_param` / `invalid_value` 两类的原因就是错误本身，允许用 `guide_short` 省略原因行（模板表中标注「原因可省」）；`invalid_args` 保留原因行（serde 报错是模型修正参数的唯一线索，经 `with_detail` 截断到 120 字符）；其余模板的原因必须写，且不得与动作重复。
- **R12** **全工具统一**：柔性异常适用于**所有工具**，包括 `tools` feature 的文件 / 任务 / 提问工具、无条件编译的 `Bash`，以及内核 `skill`；不因工具归属内核或工具集而采用不同强度的错误回执。

### 3.3 模板（`tools::error` 提供构造器，禁止各工具自拼文案）

| 构造器 | 场景 | 输出骨架 |
|---|---|---|
| `missing_param(tool, name)` | 缺必填参数（原因可省） | `我调用 <tool> 时缺少参数 "<name>"。\n下一步我应该：按工具参数说明补齐 <name> 后重新调用。` |
| `invalid_args(tool, err)` | serde 解析失败（原因行保留，经 `with_detail` 截断） | `我调用 <tool> 时参数无法解析。\n原因：<截断后的 serde 原因>。\n下一步我应该：对照工具参数说明检查类型与字段名后重新调用。` |
| `invalid_value(tool, name, got, hint)` | 取值非法（原因可省，`hint` 即原因） | `我调用 <tool> 时参数 "<name>" 取值 <got> 不在允许范围。\n下一步我应该：<hint>。` |
| `not_found(kind, id, hint)` | 资源不存在 | `我尝试访问<kind> "<id>"，但它不存在。\n原因：…\n下一步我应该：<hint>。` |
| `file_error(verb, path, err)` | 文件 IO 分类（权限/不存在/已存在/非法） | `我{verb} "<path>" 时遇到文件系统错误。\n原因：{分类原因}。\n下一步我应该：{按类别给出的指引}。`（不存在时附相似路径建议） |
| `too_large(path, size, limit)` | 文件超预读上限 | `我尝试读取 "<path>"，但文件大小 {size} 字节超过上限 {limit} 字节。\n原因：单文件超过预读上限，无法整体读入。\n下一步我应该：用 grep 定位需要的片段，或用 bash（如 head/sed）查看局部；也可以由宿主调高 with_limits 的 max_read_bytes。` |
| `output_budget(range, chars, max, total)` | 输出超预算 | `我读取的范围输出 {chars} 字符，超过单次上限 {max} 字符（该范围共 {total} 行）。\n原因：输出超过单次返回预算。\n下一步我应该：用 offset/limit 缩小范围（如 offset=1 limit=200）后重试。` |
| `missing_context(tool, what)` | 宿主未注入必需依赖 | `我调用 <tool> 时缺少宿主注入的 <what>。\n原因：这是宿主装配问题，工具本身无法继续。\n下一步我应该：不要重试；告知用户检查宿主装配（注入 <what>）。` |
| `cancelled(tool)` | 运行被取消 | `我执行 <tool> 时收到取消信号，已停止。\n原因：运行被取消。\n下一步我应该：不要重试；等待用户下一步指示。` |
| `command_failed(code, output)` | `bash` 非零退出（首行 `命令退出码 <code>` 冻结，输出保留现场） | `命令退出码 {code}\n{output}\n原因：命令以非零状态退出（退出码 {code}）。\n下一步我应该：根据上面的输出定位并修正问题后再执行；如果输出显示缺少依赖或权限，先补齐依赖或调整权限。`（输出为空时原因改为「命令以非零状态退出且没有输出」） |
| `command_timeout(seconds)` | `bash` 超时且无任何输出 | `我执行 bash 命令时超时，超过 {seconds} 秒未完成，已终止进程组。\n原因：命令在超时上限内没有产生任何输出。\n下一步我应该：把命令拆成更小的步骤，或调大 timeout（上限 300 秒）后重试。`（有部分输出时走 `Done` + `[已超时：超过 N 秒被终止，输出可能不完整]`，§5.7） |
| `unknown_param(tool, got, suggestions)` | 参数名归一化后仍无匹配 | `我调用 <tool> 时参数 "<got>" 不在允许范围。\n原因：该工具没有这个参数（可能拼写有误）。\n下一步我应该：将 "<got>" 改为 "<建议>" 后重新调用。`（最多 3 个候选；无近似候选时列出该工具的合法参数名） |
| `duplicate_param(tool, canonical, kept, ignored)` | 多个参数名归一化到同一规范名 | `我调用 <tool> 时参数 "<kept>" 与 "<ignored>" 指向同一个参数 "<canonical>"。\n原因：多个写法的参数名归一化后冲突，无法判断该采用哪一个。\n下一步我应该：只保留 "<canonical>" 一个参数后重新调用。` |

所有工具（含 `Bash` 与内核 `skill`）一律使用上表构造器；内核 `skill` 的失败路径复用 `missing_param` / `invalid_value` / `not_found` / `guide`，不另立文案体系。

### 3.4 测试要求

- `tools::error` 单测：`guide` / `guide_short` 格式、`with_detail` 120 字符截断、`file_error` 四类分类、`R3` 不二次包装、`unknown_param` 候选排序。
- 每个工具：**每个 `Err` 分支**至少一条断言「回执含 `下一步我应该`」；每个「不完整成功」分支断言标记存在；参数名归一化至少覆盖 6 种命名法、嵌套对象、精确匹配优先、未知键引导。

### 3.5 参数名全命名法兼容（全层级归一化 + 柔性引导）

**目的**：模型输出 JSON 参数时经常在大小写与分隔符上漂移。工具层应容忍六种命名法，把「参数名拼错」变成自动纠正或精确引导，而不是裸报错重试。

- **六种命名法等价**：`PascalCase`、`camelCase`、`snake_case`、`kebab-case`、`全小写`、`全大写` 视为同一个参数名。例：`FilePath` / `filePath` / `file_path` / `file-path` / `filepath` / `FILEPATH` 全部归一化为 `file_path`。
- **归一化算法**：按非 ASCII 字母数字字符（ `_` `-` 空格等）切分，并在「小写或数字 → 大写」及「连续大写 → 大写后跟小写」处插边界，全部转小写后用 `_` 连接；已有的单个 `_` 分隔符保留。非 ASCII 键原样保留。
- **全层级覆盖**：输入 JSON 对象的**每一层**——顶层、嵌套对象、数组中的对象——都做键归一化；值（含字符串内容）原样保留。由 `tools::args` 公共层统一提供，各工具不得各写一套解析。
- **匹配优先级**：同一 canonical 键命中多个输入键时，精确等于 canonical 名的键优先；否则取输入顺序第一个。重复键不静默互相覆盖，按 `unknown_param` / 柔性引导提示保留了哪个。
- **未知键处理**：不静默丢弃，也不以裸 `serde` 错误结束；用归一化后的编辑距离与前缀相似度找最接近的合法参数名，经 `error::unknown_param` 返回「错误事实 + 原因 + 下一步我应该」（最多 3 个候选；无候选时列出该工具全部合法参数名）。
- **与内核的边界**：`ToolCall.arguments` 仍是模型输出的原始 JSON 文本，原样进入历史与事件；归一化只作用于工具入口的解析副本，**不改写上下文**（`DESIGN.md` §4.1、`AGENTS.md` §1）。

---

## 四、宿主注入契约

### 4.1 工具不感知会话，也不设 Scope 键

会话协议是内核的事（`Session` trait + `MemorySession`，落盘实现归宿主，见 `DESIGN-SESSION.md`），**不进工具签名**：`Tool::execute` 拿不到 `Session`，也看不到 `SessionId`。

- **注入实例即作用域**：`FileState` / `TaskStore` / `PermissionPolicy` / `SkillRegistry` 的实例就是作用域边界。宿主想按会话隔离，就按会话构造实例并注入；想共享，就注入同一个实例。工具不猜会话。
- **授权不需要会话**：宿主策略对象可接到自己的会话白名单上；工具只调用 `decide`（§4.2）。

理由：工具真正需要的三件事是「身份」（注入实例）、「状态持有」（注入 trait）、「执行上下文」（`RunCx` 里的工作目录与取消令牌），会话不是其中之一。把会话塞进工具签名会让工具层跟着会话演进一起改，也会把「会话怎么存」这个与工具无关的决定绑进工具契约。若将来出现「共享一个实例但必须按会话隔离」的真实需求，再在工具层引入键。

### 4.2 注入 trait 一览

```rust
/// 读前写 / 过期检测（仅 3 个方法）。不注入 = 不做校验，write/edit 直接写。
/// `FileState` 是纯状态存储、零文件 I/O：当前 mtime 与内容哈希由工具算好传入。
pub trait FileState: Send + Sync {
    fn check_stale(&self, path: &Path, mtime: SystemTime, content_hash: u64) -> StaleCheck;
    fn record_stale(&self, path: &Path, mtime: SystemTime, content_hash: u64);
    fn clear_stale(&self, path: &Path);
}

pub enum StaleCheck { Fresh, Stale, NotRead }

// `content_hash` 为无依赖的稳定 64 位 FNV-1a（tools::hash::fnv1a64(&[u8]) -> u64），
// 只做变更检测；不引入 sha2 依赖。StaleCheck 判定：无记录 → NotRead；
// mtime 相同，或 mtime 不同但哈希相同 → Fresh；mtime 不同且哈希不同 → Stale。

/// 授权策略。三态（对齐 Codex execpolicy 的 allow/prompt/forbidden）；工具只读。
pub trait PermissionPolicy: Send + Sync {
    fn decide(&self, tool: &str, args: &serde_json::Value) -> ApprovalDecision;
}

pub enum ApprovalDecision {
    Allow,           // 直接执行
    Prompt,          // 可覆盖：工具返回 ToolResult::needs_input，由宿主问人
    Forbid(String),  // 硬拒绝：理由进 Guided Err 回执，不产生请求
}

/// 任务清单：全量读取 / 全量替换（实例即作用域）。
pub trait TaskStore: Send + Sync {
    fn load(&self) -> Result<Vec<TaskItem>, BoxError>;
    fn replace(&self, items: Vec<TaskItem>) -> Result<Vec<TaskItem>, BoxError>;
}

/// 按名称加载技能（构造 `SkillTool` 时绑定）。
pub trait SkillRegistry: Send + Sync {
    fn get(&self, name: &str) -> Result<Option<SkillDoc>, BoxError>;
    fn catalog(&self) -> Vec<SkillSummary>;
}

```

**内置内存实现（已拍板，§十三 第 5 条）**：`tools::memory` 随 `tools` feature 提供 `MemoryFileState` / `MemoryTaskStore`（`Mutex<HashMap>` / `Mutex<Vec>`，会话内不落盘），宿主**显式注入**即用；**不默认生效**——不注入时按 §4.3 降级表处理。注入面共 4 个 trait（`FileState` / `PermissionPolicy` / `TaskStore` / `SkillRegistry`），`SkillRegistry` 在构造工具时绑定，实际经 `.value()` 注入的是另外 3 个。

### 4.3 注入方式与规则

```rust
let out = Agent::ask("...")
    .value(Arc::new(MemoryFileState::new()) as Arc<dyn FileState>)
    .value(Arc::new(SessionPolicy::new()) as Arc<dyn PermissionPolicy>)
    .value(Arc::new(MemoryTaskStore::new()) as Arc<dyn TaskStore>)
    .tool(ReadTool::new())
    .tool(WriteTool::new())
    .run()
    .await?;
```

- **类型即键**：`Arc<dyn TaskStore>` 与 `Arc<MemoryTaskStore>` 是两个不同的键。注入与读取必须用同一个类型（统一用 `Arc<dyn Trait>`）。这条规则容易踩，优先用 §4.4 的 `Toolkit` 消除手写。
- **工具侧读取**：`let state = cx.get::<Arc<dyn FileState>>();` 拿到 `Option<&Arc<dyn FileState>>`，用 `state.map(|s| s.as_ref())` 调用 trait 方法。`FileState` / `PermissionPolicy` / `TaskStore` 由工具在 `execute` 时取（运行上下文绑定）；`SkillRegistry` 在构造工具时绑定。
- **绑定方式**：与工具身份绑定的能力在构造时注入（`SkillTool::new(registry)`）；与运行上下文绑定的状态经 `.value()` 注入，工具在 `execute` 时 `cx.get::<Arc<dyn T>>()` 取。
- **缺省降级表**：

| 缺失的注入 | 行为 |
|---|---|
| `FileState` | 不做读前写/过期校验，`write`/`edit` 直接写 |
| `PermissionPolicy` | 不调用 `decide`：工作区内写照常；越界写返回 Guided Err（配置缺失），不产生请求 |
| `TaskStore` | `task_write` / `task_list` 返回 Guided Err（`missing_context`） |
| `SkillRegistry` | 无法构造 `SkillTool`（构造期必需） |

### 4.4 `Toolkit`：注册、绑定、注入一体

`Toolkit` 把「注册哪些工具 + 每个工具要哪个依赖 + 用哪个类型键注入」收进一处，宿主不再手写 `Arc<dyn Trait>` 转换，也不会漏注：

```rust
let toolkit = Toolkit::new(workdir)
    .file_state(Arc::new(MemoryFileState::new()))
    .policy(Arc::new(SessionPolicy::new()))
    .tasks(Arc::new(MemoryTaskStore::new()))
    .preset(Preset::Standard);
let agent = toolkit.install(Agent::ask("...")); // 注册工具 + 以 Arc<dyn Trait> 键注入
```

- `Toolkit` 内部固定用 `Arc<dyn Trait>` 键注入，键与工具读取时的类型永远一致；未提供的依赖按 §4.3 降级（不报错、不 panic）。
- `preset(Preset)` 决定注册集合（§1.2）；也可在 `install` 后按需追加 `.task_tools(agent)` 或 `.skill_tool(agent, registry)`（两者均为 `&self` 方法，不重复注册）。`Preset::Full` 的 `skill` 在 native 下默认自动发现，宿主 `.skills(registry)` 注入即覆盖；wasm 下未注入则不注册（不报错）。
- `Toolkit` 是便利层不是强制层：不用它，手写 `.tool()` + `.value()` 一样工作。

---

## 五、文件类

六个工具（`ls` `read` `grep` `glob` `write` `edit`）的共同约束：

- **路径解析**：以 `WorkDir` 为根做规范化（`std::path::absolute` + 折叠 `..`），解析后必须仍在根内；符号链接先 `canonicalize` 再校验，防 `..` 与链接双重逃逸；创建路径（`write`）对不存在的尾段做词法校验。比较前根与目标都要 `canonicalize`（macOS `/var` → `/private/var`、`/tmp` → `/private/tmp`，否则前缀判定误判逃逸）。
- **根的来源**：文件工具构造时必须传入根目录（`ReadTool::new(root)`、`WriteTool::new(root)` 等），`Toolkit::new(workdir)` 统一注入；`Bash` 的 `work_dir` 保持可选（缺省进程当前目录），`Toolkit` 安装时显式设为同一 workdir。
- **设备文件黑名单**（零 I/O 字符串比对）：`/dev/zero` `/dev/random` `/dev/urandom` `/dev/null` `/dev/tty` `/dev/stdin` `/dev/stdout` `/dev/stderr` `/dev/fd/{0,1,2}` `/proc/self/fd/{0,1,2}`。
- **二进制扩展名黑名单**：`.exe .dll .so .dylib .bin .dat .o .a .class .pyc .pyo .pyd .deb .rpm .dmg .iso .img .zip .gz .bz2 .xz .tar .7z .rar`。
- **富文档（PDF/DOCX/XLSX/EPUB）不支持**：`read` 遇到这些扩展名返回 Guided Err，指明「本工具只读文本与图片；富文档请由宿主注册专用工具」。理由：ratom 不引入文档解析依赖。**图片支持**（png/jpg/jpeg/gif/bmp/webp/svg），走 §2.7 的读图分支。
- **路径参数四别名**：主名 `file_path`（snake_case），别名 `filePath` / `filepath` / `path` 互认（§2.1）；`ls`/`grep`/`glob` 的目录参数主名 `path`。
- **可配置上限**：每个文件工具接受 `FileLimits`（`ReadTool::with_limits(...)` 等），默认值见 §10.2；不配置时用默认值。
- **wasm**：文件类依赖 `std::fs`，整体 `#[cfg(not(target_arch = "wasm32"))]`；wasm 宿主用自建工具或纯内存工具（读图通道本身跨平台可用）。

### 5.1 `ls`

| 项 | 规格 |
|---|---|
| 参数 | `path`（默认 `.`）、`recursive`（bool，默认 false，为 true 时递归 2 层）、`show_hidden`（bool，默认 false） |
| 回执 | 每行 `类型 大小 修改时间 名称`，目录在前、同类按名排序；末尾 `[共 N 项]` |
| 上限 | `max_list_chars`（默认 20000 字符），超限截断并标注 `[已截断]` |
| 约束 | 不跟随符号链接目录（避免环）；目录不存在/无权限走 `file_error` 引导 |

### 5.2 `read`

| 项 | 规格 |
|---|---|
| 参数 | `file_path`（必填，四别名）、`offset`（1 起）、`limit`、`detail`（可选，`high` 默认 / `original`；仅图片分支生效，文本分支忽略） |
| 预读检查 | 文本文件 > `max_read_bytes`（256 KiB）→ Guided Err（整文件超限，`offset`/`limit` 不能绕过；引导改用 `grep` 定位片段或 `bash` 查看局部，或宿主调高 `with_limits`）；图片走独立的 `max_image_bytes`（默认 10 MiB） |
| 后读检查 | 本次范围输出 > `max_read_chars` → Guided Err，引导用 `offset`/`limit` 缩小范围 |
| 默认行数 | `limit` 缺省时取 `DEFAULT_READ_LINES`（500）；`FileLimits::dynamic_default_lines=true` 时改为 `min(500, total/20 + 50)`（默认 false，对齐 goharness） |
| 回执 | 每行 `行号\t内容`（制表符分隔，与 goharness 一致）；末尾 `[共 N 行]` 或 `[已读 a-b 行，共 N 行；还有 M 行未读，用 offset=<next> 继续]` |
| 行号纪律 | `description` 写明：复制文本给 `edit` 的 `old_string` 时去掉行号与前缀制表符 |
| 读前写 | 文本读取成功后 `FileState::record_stale(path, mtime, fnv1a64(content))`；图片不写 |
| 不存在 | `error::file_error` + 同目录相似路径建议（最多 3 个） |
| 图片 | `image_reading` 开启时按 §2.7：`detail=high`（默认）解码 → 长边 ≤ 512 → JPEG（质量分档）；`detail=original` 原样回传；均走 `Done(ToolResult { text: 摘要, images })`。未开启给 Guided Err；`description` 写明「图片会作为紧随其后消息里的视觉附件返回，不要因为文本只有元数据就认为没读到图」 |
| 约束 | 不读设备文件、二进制、富文档、目录；空文件返回 `[文件为空]` 并提示确认路径 |

### 5.3 `grep`

| 项 | 规格 |
|---|---|
| 参数 | `pattern`（必填）、`path`、`include`、`exclude`（glob 模式）、`output_mode`（`content`/`files_with_matches`/`count`，默认 content）、`ignore_case`、`context`（同时设前后行数）、`context_before` / `context_after`（覆盖 `context` 对应侧）、`head_limit`（默认 100）、`offset`（跳过前 N 条命中，与 `head_limit` 配合分页） |
| 匹配 | 完整正则（`regex` crate），默认 smart-case（模式不含大写才忽略大小写，与 ripgrep 一致） |
| 引擎 | 优先调用外部 `rg`（输出达到上限即终止进程）；不可用时回退内置遍历；两引擎语义与分页一致 |
| 跳过 | `.git` `node_modules` `dist` `build` `target` `vendor` `__pycache__` `.venv` 与隐藏目录；> 1 MiB 的单文件跳过并计数 |
| 回执 | content 模式 `路径:行号: 内容`；末尾 `[命中 N 处，来自 M 个文件]`；有跳过时附 `[跳过 K 个超大文件]` |
| 上限 | `max_grep_chars`（20000 字符）；超长行单行截断到 500 字符并标注 `[行过长已截断]` |
| 超时 | `search_timeout`（默认 30s）：返回已得的部分结果 + `[未搜完：超过 30s，结果不完整]`，不返回裸超时错误 |
| 取消 | 每 1000 个文件或每 50 ms 查 `cx.is_cancelled()`，命中返回 `error::cancelled("grep")` |

「超时返回部分结果」必须带 `[未搜完]` 标记，否则模型会认为「没搜到」。

### 5.4 `glob`

| 项 | 规格 |
|---|---|
| 参数 | `pattern`（必填）、`path`、`head_limit`（默认 200） |
| 语义 | 不含 `/` 的模式按文件名在任意深度匹配；含 `/` 时按相对路径分层匹配，`**` 匹配零或多层 |
| 排序 | 修改时间降序（最近改的优先） |
| 回执 | 每行绝对路径；末尾 `[共 N 个匹配，显示前 K 个]` |
| 上限 | `max_list_chars`（20000 字符） |
| 跳过 | 同 `grep` 的重目录与隐藏目录 |
| 超时 | `search_timeout`（默认 30s）；超时返回部分结果 + `[未搜完]` |
| 取消 | 同 `grep` |

### 5.5 `write`

| 项 | 规格 |
|---|---|
| 参数 | `file_path`（必填，四别名）、`content`（必填）、`append`（bool，默认 false） |
| 授权 | 目标在 `WorkDir` 外 → `PermissionPolicy::decide`：`Allow` 直接写、`Prompt` 则返回 `ToolResult::needs_input`（§2.5）、`Forbid(reason)` 返回 Guided Err；内 → 直接写 |
| 硬拒绝 | 设备文件、二进制目标路径、`.git/` 内部（含 `.git` 为指针文件时解析 `gitdir:` 指向的真实目录）、`.agents/`、`.codex/`、`.aws/`、`.ssh/`、`.env` 类凭据文件（文件名 `.env` 或前缀 `.env.`）→ Guided Err（不产生请求，写明批准也无法继续）。路径比对按小写做，避免 macOS 大小写不敏感文件系统绕过。受保护路径组对齐 Codex |
| 读前写 | 覆盖已存在文件前，工具算当前 mtime 与 `fnv1a64(content)` 后调 `FileState::check_stale(path, mtime, hash)`：`NotRead` → Guided Err「当前会话没有 read 记录，请先 read 再覆盖」；`Stale` → Guided Err「文件在读取后已被修改，请重新 read」；`Fresh` 才写（并刷新 mtime 记录） |
| 父目录 | 不存在时自动创建（`create_dir_all`，对齐 goharness）；创建失败走 `file_error` |
| 追加 | `append=true`：若原文件非空且末尾不是 `\n`，自动前置一个换行；不要求先 read |
| 原子性 | 覆盖/新建走同目录临时文件 + `rename`，避免写一半留半截文件 |
| 回执 | `已写入 <路径>（<N> 字节，<新建/覆盖/追加>）`；写入成功后 `record_stale` 刷新。**不内联 diff**：模型刚写完 `content`，回显 diff 是把同一信息换形式再塞回上下文；需要 diff 的宿主从文件状态自行生成 |
| 覆盖前提示 | 覆盖已有文件时附 `[覆盖前共 M 行，现 K 行]`，足以让模型确认规模变化 |

### 5.6 `edit`

| 项 | 规格 |
|---|---|
| 参数 | `file_path`（必填，四别名）、`old_string`（必填非空）、`new_string`（必填，可为空）、`replace_all`（bool，默认 false）、`limit`（整数，`-1` 全部，`>0` 前 N 次，设置时覆盖 `replace_all`；`0` 或 `< -1` → `invalid_value`） |
| 匹配 | 三层降级：精确匹配 → 弯引号归一（仅定位，不改写文件）→ 末尾换行容错；`old_string` 为空一律拒绝（建文件用 `write`，一个工具一件事） |
| 唯一性 | 出现 > 1 次且未设 `replace_all`/`limit` → Guided Err，列出各出现行号，引导扩大上下文或用 `replace_all`/`limit` |
| 未命中 | Guided Err，附文件当前行数与最近似的行（引导先 `read`） |
| 读前写 | 同 `write` 的 `check_stale`（工具先算当前 mtime 与哈希再查，`Fresh` 时刷新记录） |
| 回执 | `已替换 N 处（模式：精确/全部/limit=K），文件共 M 行`；附 unified diff（仅小文件，≤ `DIFF_INLINE_MAX`）与 `±行数`（`edit` 的 diff 是确认「改在了哪里」，有信息量）；成功后 `record_stale` |
| 约束 | 同 `write` 的路径与授权规则 |

### 5.7 `bash` 能力补齐（已有工具，已拍板）

`bash` 不属新增工具，但对比 goharness 存在能力缺口，已随阶段 A 补齐（§十三 第 6 条）：

| 项 | 规格 |
|---|---|
| 参数新增 | `timeout`（可选，秒；上限 `BASH_MAX_TIMEOUT`=300，超上限或 ≤0 → `invalid_value` 引导并写明上限）、`working_dir`（可选，相对路径以基准目录解析，解析后必须在基准内，越界按 §2.5 授权/硬拒绝处理） |
| 缺省优先级 | `timeout`：per-call > 构造器 `Bash::timeout(Duration)` > `BASH_DEFAULT_TIMEOUT`=120s，最终统一受 `BASH_MAX_TIMEOUT`=300s 截顶；`working_dir`：per-call > 构造器 `Bash::work_dir(PathBuf)` > 进程当前目录（`Toolkit` 安装时把构造器 `work_dir` 设为 toolkit 的 workdir，使基准一致） |
| 输出上限 | 保持既有流式上限 `BASH_OUTPUT_LIMIT`=256 KiB（字节，边读边丢，超限尾部标注 `[输出超过 262144 字节上限，已截断，丢弃 N 字节]`，`AGENTS.md` §3 冻结文案）；内核的 `TOOL_RESULT_MAX_CHARS`（§10.3）在其后对文本做头尾截断 |
| 审批上下文 | `justification`（可选，模型填写的审批理由，宿主授权界面原样展示）、`prefix_rule`（可选，string 数组，如 `["git","pull"]`；模型建议的可复用批准前缀，宿主可采纳为一次性/会话级前缀批准，§2.5）；仅 `Prompt` 路径进入 `request.details`，`Allow` 时忽略 |
| 缺参 / 空命令 | 缺 `command` → `missing_param("bash", "command")`；空串或纯空白 → `invalid_value("bash", "command", "\"\"", "command 不能为空；填入要执行的 shell 命令后重新调用")` |
| 超时行为 | 到期终止子进程组，回执保留已产生输出并带 `[已超时：超过 N 秒被终止，输出可能不完整]`（R6，`Done`）；无任何输出时返回 `error::command_timeout(seconds)` Guided Err，说明「拆小步骤或调大 timeout（上限 300s）」 |
| 非零退出 | `error::command_failed(code, output)` Guided Err：首行保留 `命令退出码 <code>`，其后完整输出（R8），再接原因与下一步 |
| 环境注入 | 构造期 `Bash::with_env([("FOO", "bar")])` 追加/覆盖子进程环境变量（`ProcessEnv`）；默认沿用当前进程环境，不隐式清空 |
| 取消 | 与内核取消协作：`cx.is_cancelled()` 命中即终止子进程并返回 `error::cancelled("bash")` |
| **不是沙箱** | `working_dir` 只约束子进程的启动目录，命令内 `cd ..`、绝对路径访问仍可离开 `WorkDir`；进程级隔离是宿主责任，ratom 不做沙箱，文档与 `description` 不得暗示有隔离 |
| 同步义务 | `AGENTS.md` §3 的 bash 文案（错误文本从裸 `命令退出码 <code>` 改为保留该首行并追加原因/下一步；取消/超时/缺参文案同步）、`CLI.md` 的 bash 说明、`TOOL_GUIDE.md` 参数表与既有 bash 逐字测试一并更新 |

### 5.8 依赖与 feature

- `grep` 需要 `regex`，`glob` 需要 `globset`，`read` 读图需要 `image`（`default-features = false`，features = `png` `jpeg` `gif` `bmp` `webp`）。三者均为 **native 可选依赖**，由单个 `tools` feature 开启（**已拍板**，§十三 第 4 条）；`tools` 不加入默认 feature（默认构建保持零额外依赖）。新增依赖同步 `DESIGN.md` 7.3。`image` 的编译时间与体积是真实代价，若后续敏感可再拆 `tools-images`。`tokio` 已是 native 非可选依赖（`DESIGN.md` 7.3），不随 `tools` 变化。
- **`tools` feature 的边界**：门控 9 个新增工具（文件 / 任务 / 提问）与 `Toolkit` / `memory` / `limits`；`skill` 属内核，不在 `tools` 内。`tools::error` / `hash` / `path` / `state` 与 `bash` 的能力补齐（`timeout`/`working_dir`/`with_env`/错误模板）不依赖第三方库，**无条件编译**——否则关闭 `tools` 时 `bash` 行为与冻结文案会随 feature 变化，`AGENTS.md` §3 无法只写一套契约。
- **wasm 门控调整**：`src/lib.rs` 的 `pub mod tools` 无条件编译，模块内再按目标 cfg 划分：`bash` 与文件类（`file`/`toolkit`）及 `ask_user` native-only，`error`/`hash`/`path`/`state` 跨平台无条件编译，`limits`/`memory`/`task` 随 `tools` feature 提供（`task_write`/`task_list` 跨平台可用）。
- base64 不引依赖：复用内核 `base64_encode`（§2.7）。

---

## 六、技能类

### 6.1 `skill`

| 项 | 规格 |
|---|---|
| 参数 | `name`（必填） |
| 回执 | 技能正文（`SkillDoc.instructions`）；末尾附 `[可用资源：scripts/…, references/…]`、`[资源基准：<location>]`（`resources` 与 `location` 非空时）与 `[可用工具：...]`（`allowed_tools` 非空时）；资源读取权限由宿主 `FileState` 决定 |
| 上限 | `max_grep_chars`（20000 字符），超限截断并标注 |
| 只读 | 是 |
| 不去重 | **每次调用都返回全文**。技能正文的价值在于持续在场；回一句「已加载，请直接引用」等于要求模型凭记忆执行长指令，省一次正文换来指令遵循率下降（§十三 第 8 条） |
| 语义 | 三级渐进披露：目录（宿主写进 system prompt）→ 正文（本工具）→ 资源（模型用 `read` 取） |

技能不是工具：它不执行任何东西，只把一段指令文本放进上下文。`description` 必须说清「什么时候该调用」，不能只写「加载技能」。

```rust
pub struct SkillDoc {
    pub name: String,
    pub instructions: String,       // 技能正文（Markdown），原样进上下文
    pub resources: Vec<String>,     // 可用资源相对路径（相对 location）
    pub allowed_tools: Vec<String>, // 为空表示不限制
    pub location: Option<String>,   // 技能目录绝对路径，回执给出资源基准
}

pub struct SkillSummary {
    pub name: String,
    pub description: String,        // 一行用途，供宿主拼进 system prompt 目录
}
```

`SkillRegistry` 只做 `get` / `catalog`；native 默认实现 `FsSkillRegistry`（`src/skill/fs.rs`）按 `.agents/skills` → `~/.agents/skills` 动态发现 `SKILL.md`（兼容 `skill.md`），同名项目覆盖用户，只解析 `name` / `description` / `allowed-tools` 等简单 frontmatter 字段，不引入 YAML 依赖，`with_roots` 可扩展其它目录。宿主注入自己的 `SkillRegistry` 即覆盖默认发现。`catalog()` 只给宿主拼 system prompt 用，`skill` 工具只调 `get`。

MCP 清单同理：`src/mcp.rs` 的 `McpConfig::parse` / `discover` 只读 `.agents/mcp.json` → `~/.agents/mcp.json` 的 `mcpServers`，`McpToolProvider` 供生态包产出 `ToolExecutor`；内核不启动 MCP 服务、不解析密钥占位符。

---

## 七、任务类

### 7.1 数据模型与存储

```rust
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskItem {
    pub content: String,               // 任务内容（一句话）
    pub status: TaskStatus,            // pending | in_progress | completed
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_form: Option<String>,   // 进行时描述，供宿主 UI 显示（可选）
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus { Pending, InProgress, Completed }
```

`TaskStore` 只有两个方法（`load` / `replace`），实例即作用域（§4.1）。内置 `MemoryTaskStore`（`Mutex<Vec<TaskItem>>`，会话内不落盘），宿主**显式注入**即用；不注入时 `task_write` / `task_list` 返回 `missing_context` 引导错误。需要跨进程持久化时宿主自行实现 `TaskStore`。

### 7.2 两个工具：`task_write` + `task_list`

| 工具 | 参数 | 说明 |
|---|---|---|
| `task_write` | `tasks`（必填，数组，每项 `{content, status?, active_form?}`；`status` 缺省 `pending`） | **全量替换**：传入的就是当前完整清单，未出现的旧任务即被删除。**回执只给摘要，不回显整表**（模型刚写完清单，回显是重复 token）：`已更新任务清单：共 N 条（pending X，in_progress Y，completed Z）`；有 `in_progress` 时附 `进行中：<content>`（多个则逐条列出并提示「建议只保留一个进行中」） |
| `task_list` | 无 | 返回当前完整快照（每行 `[状态] 内容`）+ 汇总；模型需要核对或上下文里找不到上次清单时调用；`TaskStore` 未注入 → `missing_context` |

校验（全部走 Guided Err）：

- `content` 为空 → `invalid_value`。
- `status` 不在三态内 → `invalid_value`，列出合法值。
- `tasks` 为空数组合法：表示清空清单，回执 `已清空任务清单`。

`description` 必须写明三条：①全量替换：每次传入完整清单，不要只传改动项；②建议同一时刻只保留一个 `in_progress`（不强制，多于一个只在回执提示）；③步骤没有 id，按数组顺序引用（对齐 Codex `update_plan` 的 `{step, status}` 形状）。

**不采纳 Codex 的 `explanation` 字段**：Codex 把它送进 TUI 的 `PlanUpdate` 事件；ratom 工具没有事件通道，该字段没有消费者，宿主 UI 如需说明可由 `active_form` 或任务正文承载。

### 7.3 为什么是全量替换，不是四工具 + 状态机

- **无状态机**：全量替换天然没有「非法转移」概念——模型重写整表即完成任意状态变更；也就没有 `completed`/`cancelled` 终态约束、没有循环依赖检测、没有 `blocks`/`blocked_by` 双向维护。
- **无删除悬空**：任务被删就是不在列表里，不存在引用别的任务的字段，也就没有 `task_delete` 与级联问题。
- **无 ID 字段**：位置即标识（对齐 Codex `update_plan` 的 `steps` 数组），不需要生成、校验或记忆 id；模型按顺序引用步骤，整表重写时顺序自然稳定。
- **成本可接受**：清单通常 < 20 条，一次全量写入几十到一两百 token；相比四工具各自往返与状态机引导文案，全量替换更省轮次。
- **不做的字段**：`blocks`/`blocked_by` 依赖图、`owner`、`metadata`、`created_at` 在没有宿主 UI 消费前不建——模型既是唯一写入者也是唯一读者，这些字段只会变成需要校验、需要引导的负担。需要时由宿主在 `TaskStore` 实现层扩展字段，或另立专用工具。

### 7.4 与 `Registry` 的区别

| | `TaskStore`（本节的 `task_write` / `task_list`） | `Registry`（`runtime.rs`） |
|---|---|---|
| 用途 | 给模型看的待办清单，是推理的脚手架 | 给宿主看的运行实例生命周期表 |
| 谁写 | 模型通过工具写 | 宿主代码写 |
| 跨运行 | 存续（宿主决定） | 终态条目保留，ID 不复用 |
| 粒度 | 一个清单可跨多次运行 | 一次 `run()` 一个实例 |

不要在 `task_write` / `task_list` 里操作 `Registry`，也不要用 `Registry` 实现 `TaskStore`。

---

## 八、多 Agent：不在本文件范围

派发、收集、编排都不是工具集的事，也不在内核。`subagent` 工具、`SubAgentDispatcher` / `SubAgentCollector` 协议与 `collect_results` 已全部删除。

要求只有一条：**多 Agent 不是工具类，是应用层的编排。** 宿主需要并行跑多个 Agent 时，起多个 `run`、各自配 `Session`、共用一个 `Registry`（`register` / `get` / `list` / `unregister` + 句柄的 `status` / `result` / `cancel`）。真要提供给模型一个「看看其他实例跑到哪了」的工具，那是宿主自己写的 `Tool`，读它自己注入的 `Registry`，不占本库的任何名字。

理由与判据见 `DESIGN.md` §九。

---

## 九、提问类

### 9.1 `ask_user`

| 项 | 规格 |
|---|---|
| 参数 | `questions`（必填数组，1–3 题；对齐 Codex `request_user_input`，不再有单题简写与 `multiSelect`） |
| 每题 | `id`（snake_case 稳定标识；缺省补 `q1`…，重复 ID 依次加 `_2` / `_3` 后缀）、`header`（UI 短标签，按字符截断到 12，UTF-8 边界安全，超长不报错）、`question`（单句）、`options`（2–3 项互斥，每项 `label` + `description`，也接受纯字符串项并归一化为 `{label, description: ""}`） |
| 回执 | `ToolResult::needs_input(ExternalInputRequest::new("ask_user", args, details))`，`details` 带归一化后的问题列表 `[{id, header, question, options}]`；客户端自动为每题附加自由输入「其他」 |
| 校验 | 无选项/少于 2 项 → Guided Err（说明「不允许开放式提问，界面选项下方自带其他补充」）；超过 3 题 / 3 选项、`questions` 为空数组、题面为空 → Guided Err |
| 约束 | **禁止开放式提问**：每题至少 2 个、至多 3 个互斥选项；一次至多 3 题；上限数字只在一处定义（schema `maxItems` 与实际校验共用同一常量） |
| 调用纪律 | `description` 写明：优先只问 1 题，不超过 3 题；一次运行只调用一次；推荐选项放第一并在 `label` 末尾加 `(Recommended)`；**不要自带「其他」选项**（界面自动附加自由输入）；同时问多件事用一次调用的多题形式 |

选项是硬性要求：没有选项的题在界面上只剩空输入框，等于把该由模型想清楚的方案原样甩回用户。`header` 给宿主 UI 做标签页/摘要用，`description` 写清每个选项的影响与取舍（Codex 要求「一句话说明选了会怎样」）。

### 9.2 问人的硬约束

ratom 的问人语义（`DESIGN.md` §5.3）：工具返回 `ToolResult::needs_input` 之后，**同轮剩余工具不执行，不发 `ToolExecEnd`，本次运行就此收尾**。因此：

- 一轮里出现多个问人型调用时，只有第一个生效，其余被丢弃且不产生 tool 结果 → 模型下一轮会看到缺失结果的工具调用；`normalize_tool_pairs` 会补 `工具调用未执行: 会话在结果返回前中断`，会话不会坏，但浪费一轮。
- 从提交角度：问人那轮不提交（`DESIGN.md` §3.3），所以下次运行看不到半轮残留；`normalize_tool_pairs` 补的是**请求副本**里的缺口，不改已存消息。二者分工明确——存储保持忠实，请求保证合法。
- 事件序列止于 `NeedsInput → Complete → Stop(NeedsInput)`：界面据此弹授权框 / 问题面板，`Complete` 里拿到的快照就是宿主补答复的底本。
- 宿主补答复的方式只有一个：在 `out.messages()` 副本上追加 `Message::tool(call_id, reply.as_tool_text())`，然后用 `Agent::resume(msgs).run_with(&mut session)` 再起一次运行。**没有「恢复」接口，也没有 pending 队列**——重起的就是一次普通运行。

## 十、共享机制

### 10.1 读前写 / 过期检测

- `read` 成功后 `record_stale(path, mtime, fnv1a64(content))`；图片不写。
- `write`（覆盖）与 `edit` 在写前由工具 stat 并读取当前内容算 `current_mtime` / `current_hash`，调 `check_stale(path, current_mtime, current_hash)`：
  - `NotRead` → Guided Err「当前会话没有 read 记录，请先 read 再写入」；
  - `Stale`（mtime 不同且哈希不同）→ Guided Err「文件在读取后已被外部修改，请重新 read 后再改」；
  - `Fresh`（mtime 相同，或 mtime 不同但哈希相同）→ 放行，并先 `record_stale(path, current_mtime, current_hash)` 刷新 mtime（哈希相同说明只是 touched，内容未变）。
- 写入成功后刷新 `record_stale`（保持「连续多次 edit 无需重复 read」），`write` 追加/新建后也刷新。
- 条目上限 256，超限整表清空（失败方向安全：下次 edit 报「尚未读取」引导重读）。
- 隔离靠注入实例：宿主按会话注入 `FileState` 即按会话隔离；别的会话读过不代表当前会话知道文件内容。
- **不做读去重与负缓存**：短回执不自解释（违反 §2.3）、省一次 stat 抵不上失效链风险（§十三 第 7 条）。

### 10.2 硬上限集中定义

所有数字常量集中在 `tools::limits`（`FileLimits` 默认值），每个文件工具可 `with_limits` 覆盖；回执里的「上限 N」从配置取值，不写死字面量。

```rust
pub struct FileLimits {
    pub max_read_bytes: usize,        // MAX_READ_BYTES
    pub max_image_bytes: usize,       // MAX_IMAGE_BYTES
    pub max_read_chars: usize,        // MAX_READ_CHARS
    pub default_read_lines: usize,    // DEFAULT_READ_LINES
    pub dynamic_default_lines: bool,  // 默认 false
    pub image_reading: bool,          // 默认 false；with_image_reading(true) 是它的快捷写法
    pub max_grep_chars: usize,        // MAX_GREP_CHARS
    pub max_list_chars: usize,        // MAX_LIST_CHARS
    pub max_skip_file_bytes: u64,     // MAX_SKIP_FILE_BYTES
    pub search_timeout: Duration,     // SEARCH_TIMEOUT
    pub grep_default_head_limit: usize,
    pub glob_default_head_limit: usize,
    pub diff_inline_max: usize,       // DIFF_INLINE_MAX
}
```

| 常量 | 默认值 | 用于 |
|---|---|---|
| `MAX_READ_BYTES` | 256 KiB | `read` 文本预读 |
| `MAX_IMAGE_BYTES` | 10 MiB | `read` 图片预读（独立于文本上限，§2.7） |
| `MAX_READ_CHARS` | 20000 | `read` 后读 |
| `DEFAULT_READ_LINES` | 500 | `read` 默认行数上限 |
| `IMAGE_MAX_EDGE` | 512 px | `read` 读图压缩最长边 |
| `IMAGE_JPEG_QUALITY` | 90 / 85 / 70（<1 MiB / 1–5 MiB / >5 MiB） | `read` 读图 JPEG 质量分档 |
| `MAX_GREP_CHARS` | 20000 | `grep` / `skill` |
| `MAX_LIST_CHARS` | 20000 | `ls` / `glob` |
| `MAX_SKIP_FILE_BYTES` | 1 MiB | `grep` 单文件跳过 |
| `SEARCH_TIMEOUT` | 30s | `grep` / `glob` |
| `GREP_DEFAULT_HEAD_LIMIT` | 100 | `grep` |
| `GLOB_DEFAULT_HEAD_LIMIT` | 200 | `glob` |
| `STALE_STATE_MAX` | 256 | 读前写表 |
| `DIFF_INLINE_MAX` | 64 KiB | `edit` 回执内联 diff |
| `BASH_DEFAULT_TIMEOUT` | 120s | `bash` 缺省超时（既有常量对齐） |
| `BASH_MAX_TIMEOUT` | 300s | `bash` per-call `timeout` 上限 |
| `BASH_OUTPUT_LIMIT` | 256 KiB（字节） | `bash` 流式输出内存上限（既有常量，冻结文案；§5.7、§10.3） |
| `TOOL_RESULT_MAX_CHARS` | 25000 | 内核单条工具结果硬上限，头尾保留（§10.3） |

**内置工具预算必须低于内核硬上限**：`MAX_READ_CHARS` / `MAX_GREP_CHARS` / `MAX_LIST_CHARS` 统一取 20000（< `TOOL_RESULT_MAX_CHARS` 25000），保证内置工具自己的分页/截断指引（带 `offset` 等下一步）先于内核截断触发，内核硬上限只对宿主自建工具与失控输出兜底。测试断言「所有内置工具字符预算 < `TOOL_RESULT_MAX_CHARS`」。

若与 `AGENTS.md` §3 的常量清单冲突，以本表为准并同步 §3。

### 10.3 内核兜底：头尾截断与 panic 恢复

去掉宿主侧装饰器后，两件兜底归内核（已拍板，§十三 第 9、12 条），对所有工具生效（含宿主自建工具）：

- **单条结果硬上限（头尾保留）**：`Done(ToolResult)` 的 `text` 超过 `TOOL_RESULT_MAX_CHARS`（25000 字符，对齐 goharness 默认值）时，**保留头尾各一半、省略中间**，插入标记 `…已截断 N 字符；请缩小范围后重试…`（R6：标记 + 下一步指引），`images` 不动。不砍尾：命令报错、堆栈、测试失败几乎都在输出末尾，只留头等于丢现场；对齐 Codex `truncate_middle`（保留头尾、中间标 `…N tokens truncated…`）。预算按字符计（中文 1 字符≈1 token，比按字节保守）。
- **共享实现**：内核与工具共用 `truncate_middle(s, max_chars, marker)`（按字符边界切，不切断 UTF-8）；工具侧**结果格式化阶段**的裁剪一律用同一策略，不各写一套。`bash` 的 `BASH_OUTPUT_LIMIT`（256 KiB 字节）是流式读取阶段的内存护栏，保持既有行为与冻结文案（只留头、尾部标注丢弃字节），不改为头尾截断；内核硬上限在其后对文本生效。
- **panic 恢复**：异步 future 的 panic 只在 poll 时抛出，内核用 `futures::FutureExt::catch_unwind(AssertUnwindSafe(fut))` 包住 `exec.execute(cx, name, args)`（`futures` 已是核心依赖）；panic payload 按 `&str` / `String` 取文本，其余写「未知 panic」。转为 Guided Err 文本 `我执行 <tool> 时发生内部错误（panic: …）。\n下一步我应该：不要重试同一调用；换一种方式完成，或告知用户该工具异常。`（R8 保留现场），run 不中断；panic 后的 future 直接丢弃，不复用。
- 取消仍由既有 `select(fut, cx.cancelled())` 负责（§2.6）。

### 10.4 并行工具执行（内核，已拍板）

内核按工具声明的并发能力批量执行同一轮的 `tool_calls`（对齐 Codex `tools/parallel.rs` 的读/写锁模型），保持结果顺序：

```rust
// src/tool.rs
pub trait Tool: Send + Sync {
    /* ... 现有 name / description / parameters / execute ... */
    /// 是否可与同轮其它只读工具并发执行。默认 false（保守）；无副作用、不问人的工具才返回 true。
    fn supports_parallel(&self) -> bool { false }
}

pub trait ToolExecutor: Send + Sync {
    /* ... 现有 execute / tools ... */
    /// 按工具名声明并发能力。内核只持有 `ToolExecutor`，拿不到 `Tool` 实例，
    /// 所以必须在这一层暴露；默认 false（自定义执行器不声明即串行）。
    fn supports_parallel(&self, name: &str) -> bool { false }
}
```

- **`Toolbox` 实现**：按名查表委托给 `Tool::supports_parallel`；未注册工具返回 false。自定义 `ToolExecutor` 若想让工具并发，必须自行覆盖该方法。
- **声明**：`read` `grep` `glob` `ls` 返回 true；`write` `edit` `bash` `task_write` `ask_user` 及一切会问人/有副作用的工具保持 false。
- **调度**：按调用顺序扫描本轮 `tool_calls`，**连续**的 `supports_parallel=true` 调用合成一批，用 `futures::future::join_all` 并发执行；遇到 false 调用即作为屏障，等前面批次完成、串行执行它、再继续。等价于 Codex 的「只读共享读锁、写类独占写锁」，但不引入异步锁依赖，wasm 可用。
- **结果顺序**：批次内并发、结果按原始 `call_id` 顺序回填消息与 `ToolExecEnd` 事件（先全部完成后按序发），保证会话历史与事件流确定性。
- **语义边界**：只读工具不会要求人回答，所以「同轮出现请求后剩余调用不执行」的语义（§9.2）不受影响；写类工具串行，不会出现两个写操作交错。
- **取消**：批次内每个 future 仍与 `cx.cancelled()` `select`；命中后整批丢弃并按取消返回。
- **收益**：模型一轮同时读多个文件 / 跑多个搜索时，延迟从「和」降到「最大值」——这是「极致速度」目标下最直接的一刀。

---

## 十一、与 goharness 的差异

| 项 | goharness | ratom | 原因 |
|---|---|---|---|
| 工具元信息 | `ToolInfo` 多字段 | 无 `ToolMeta`；`description()` 承担 Description+Prompt 两层，且有字符预算 | 无消费者（§2.2） |
| 权限 | `Grant()` 预检 + 魔法词 + 会话白名单 + `execpolicy` 前缀规则（allow/prompt/forbidden），批准后 runtime 执行工具 | `PermissionPolicy::decide` 三态（`Allow`/`Prompt`/`Forbid(reason)`）+ `ToolResult::needs_input` 重入式执行；`bash` 带 `justification`/`prefix_rule` 前缀批准（批准后模型多一轮重调） | 内核不做策略；`RunCx` 不可由宿主构造；零额外轮次本版不做（§2.5、§十三 1、13） |
| 返回值 | `any` + 宿主格式化 + `MetaProvider` 旁路 | `Done(ToolResult { text, images })`；无结构化 meta 旁路 | 格式化责任单一；单结构体不加变体（§2.3） |
| 读取去重 / 负缓存 | 有（包级缓存） | 不做 | 短回执不自解释；省一次 stat 抵不上失效风险（§十三 7） |
| 读前写状态 | 包级 `sync.Map` | 注入 `FileState`（3 方法，当前 mtime/hash 由工具传入，内置 `MemoryFileState`，显式注入；FNV-1a 64 位哈希，无依赖） | 禁全局可变状态（§4.2） |
| 作用域 | `sessionID` + 压缩游标 | 无 `Scope`：注入实例即作用域，会话句柄为不透明字符串 | 内核仅有 `Session` 协议 + `MemorySession`，无落盘、无压缩（§4.1） |
| 任务工具 | `update_plan`：`explanation` + `plan[{step, status}]` 全量替换，回执 `Plan updated` | 单 `task_write` 全量替换 + `task_list`；无 `id`/`explanation`/依赖图/状态机/owner/metadata；回执只给摘要 | 形状对齐 Codex，去掉无消费者的字段与回显（§7.2、§7.3） |
| 工具并发 | 读写锁按 `supports_parallel` 并发，结果按调用顺序收集 | 连续只读调用成批 `join_all` 并发、写类为屏障，结果按序回填 | 延迟从「和」降到「最大值」（§10.4） |
| 结果截断 | 保留头尾，中间 `…N tokens truncated…` | 保留头尾，中间 `…已截断 N 字符…`；内核与工具共用实现 | 末尾是报错现场，只砍尾会丢证据（§10.3） |
| 提问 | `request_user_input`：1–3 题、2–3 选项、`header` ≤12、推荐项置首加 `(Recommended)`、无「其他」、无 multiSelect | 同形状（1–3 题、2–3 选项、`header`、推荐项约定、无 multiSelect） | 对齐 Codex（§9.1、§十三 15） |
| 受保护路径 | `.git`（含指针文件 gitdir）、`.agents`、`.codex`、`.aws` 在可写根内仍只读 | `write`/`edit` 硬拒绝同组路径 | 对齐 Codex（§5.5） |
| 任务存储 | KVStore 按会话前缀 | 注入 `TaskStore` 实例（`load`/`replace`，内置 `MemoryTaskStore`） | 不内置存储（§7.1） |
| 技能去重 | 版本指纹去重 | 不去重，每次返回全文 | 指令持续在场优先（§6.1） |
| 执行器兜底 | 执行器统一四道兜底（超时/panic/截断/相似路径） | 内核只做结果硬上限与 panic 兜底；超时与精细裁剪归工具；相似路径归 `file_error` | 去掉宿主装饰器，兜底不散落三处（§10.3） |
| `edit` 空 `old_string` 建文件 | 允许 | 拒绝 | 一个工具一件事（§5.6） |
| `write` 父目录 | 自动创建 | 自动创建 | 对齐（§5.5） |
| 图片读取 | 独立 `view_image` 工具（`path` + `detail: high｜original`），返回 `image_url` | `read` 的图片分支（`image_reading` 开关 + `detail: high｜original`），`Done(ToolResult)` + 内核追加 user 图片消息；独立 `max_image_bytes` 10 MiB | 保留内嵌形态（对齐 goharness），吸收 Codex 的 `detail` 与独立限额（§2.7、§5.2） |
| 富文档（PDF/DOCX/XLSX/EPUB）读取 | 支持 | 不支持 | 不引入文档解析依赖（§五） |
| 工具名风格 | 全 PascalCase | 全 snake_case；结构体 PascalCase + `Tool` 后缀 | 已拍板按 Rust 命名规则（§1.1、§十三 3） |
| `bash` 参数 | per-call `timeout` / `working_dir` / 环境注入 | 已随阶段 A 补齐（§5.7） | 已拍板对齐（§十三 6） |
| `Team*` / `RunScript` / `Web*` / `Sleep` | 有 | 不做 | §1.1 |
| 独立授权工具 | 无 | 无（原设计取消） | 授权由工具的 `ToolResult::needs_input` 表达（§1.1） |

---

## 十二、实施计划

三个阶段，每阶段独立可发布、独立可回退。**每阶段开始前先确认上一阶段门禁全绿。**

### 阶段 A（0.2.0）：内核边界 + 地基 + 文件类 —— 已落地

- **内核（`src/tool.rs` / `src/agent.rs` / `src/message.rs` / `DESIGN.md`）**：`ToolResult { text, images, request }`、`ImageData`、`Message::images(Vec<Part>)`、内核在工具结果后追加 user 图片消息（含提前退出 flush 与 `MessageAppended`）、头尾截断 `truncate_middle`（与工具共用）、`catch_unwind` panic 恢复、`Tool::supports_parallel` + `ToolExecutor::supports_parallel(name)` 与批量并发调度、`base64_encode` 共享化（§2.7、§10.3、§10.4）；测试覆盖 `normalize_tool_pairs` 顺序不变、resume 保留图片消息、`ToolExecEnd` 只含文本、超限头尾保留与标记、panic 转 Guided Err、并发批次结果按调用顺序回填、问人/取消提前退出时已收集图片不丢失。
- `tools/error.rs`（§三全部构造器与单测，跨平台、不随 `tools` feature 门控）、`tools/state.rs`（`FileState` / `StaleCheck` / `PermissionPolicy` / `ApprovalDecision` / `TaskStore` 契约类型）、`tools/memory.rs`（`MemoryFileState` / `MemoryTaskStore`，`tools` feature）、`tools/limits.rs`、`tools/path.rs`（路径规范化与黑名单、受保护路径）、`tools/toolkit.rs`（`Toolkit` 与预设，§4.4）；`src/lib.rs` 解除 `pub mod tools` 的 wasm 整体门控，模块内按目标 cfg 文件类与 `bash`。
- 六个文件工具（`LsTool` `ReadTool` `GrepTool` `GlobTool` `WriteTool` `EditTool`）+ `regex` / `globset` / `image` 可选依赖 + 单个 `tools` feature；`read` 读图（`detail`、独立 `max_image_bytes`，§2.7、§5.2）；只读工具声明 `supports_parallel() = true`。
- `bash` 增加可选参数 `timeout` / `working_dir` / `justification` / `prefix_rule` 与 `Bash::with_env`（§5.7）。
- 测试：每个工具覆盖「正常 / 参数非法（含别名）/ 越界 / 二进制或设备文件 / schema 与 struct 一致 / **每个 Err 分支含下一步指引**」；`read` 额外覆盖读前写三态、读图（压缩、`original`、SVG、解码失败回退、开关关闭引导、不写 FileState）；`bash` 覆盖 timeout 缺省/上限/超时标记、非零退出首行与下一步、取消/缺参文案与 working_dir 越界；全量 `Toolbox::specs()` 字符预算断言（§2.2）与「内置工具字符预算 < `TOOL_RESULT_MAX_CHARS`」断言（§10.2）。
- 破坏性：`Tool::execute` 返回 `String` → 返回 `ToolResult`（`Bash`、测试与下游构造点需改）；`Tool` trait 新增默认方法 `supports_parallel`、`ToolExecutor` 新增默认方法 `supports_parallel(name)`（均不破坏既有实现）；`PermissionPolicy` 为新增 trait，非破坏；`bash` 新参数可选、工具名不变；`Bash` 错误分支改走 `tools::error`（`AGENTS.md` §3 与既有 bash 测试同步）。
- 门禁：`AGENTS.md` §7 全套 + `tools` feature 组合（`""` / `tools` / 全开）与 wasm `--features tools` 检查。

### 阶段 B（0.3.0）：任务类 + 提问类 —— 已落地

- `TaskWriteTool` / `TaskListTool`（`src/tools/task.rs`，随 `tools` feature、跨平台可编译）：全量替换、无 id、摘要回执、空清单合法；`TaskStore` 未注入走 `missing_context`；`Toolkit::tasks(store)` 注入已就绪，`Toolkit::task_tools()` 提供逐类注册；测试覆盖替换语义、摘要回执、多 `in_progress` 提示、非法字段引导、`task_list` 快照与未注入降级。
- `AskUserTool`（`src/tools/ask_user.rs`，native-only，工具名 `ask_user`）：只负责发出请求，不做 UI；`details` 携带归一化问题列表（id 缺省补 `q1`… 重复依次加 `_2`/`_3`、`header` 按字符截断到 12、纯字符串选项归一化为 `{label, description: ""}`、1–3 题与 2–3 选项校验、禁止开放式提问）；schema 的 `minItems`/`maxItems` 与实际校验共用常量；测试覆盖上述归一化与越界引导。
- `Toolkit` 的 `Preset::Full` 注册 `Standard` + `task_write`/`task_list`/`ask_user` + `skill`（11 个）；native 下未注入 `skills(registry)` 时自动用 `FsSkillRegistry` 发现，宿主注入即覆盖；wasm 下未注入则跳过（不报错）。
- 破坏性：无（新增模块与常量，不改既有公开 API）。

### 阶段 C（0.4.0）：技能类（已落地）

- `SkillRegistry` / `SkillDoc` / `SkillSummary` / `SkillTool` 在 `src/skill.rs`，始终编译；`src/skill/fs.rs` 提供 native 默认发现（`.agents/skills` → `~/.agents/skills`，项目覆盖用户，§6.1）。`src/mcp.rs` 提供 `McpConfig` 清单解析与 `McpToolProvider` 扩展点，MCP 客户端运行时归生态包。
- 派发 / 收集协议（`SubAgent`、`SubAgentDispatcher`、`SubAgentCollector`、`CollectResultsTool`）不属本库，已删除；多 Agent 编排归应用层（§8、`DESIGN.md` §九）。
- 破坏性：删除 `subagent` feature 与相关公开类型；下游若曾用它们，改为在自己的应用层实现。

### 同步义务

按 `AGENTS.md` §7 的顺序：`src/` → 测试 → `DESIGN.md` → `TOOL_GUIDE.md` → `.agents/skills/ratom-tool-dev/references/tool-guide.md` → `examples/`。每个新工具的 description 与回执文案都属模型可见契约，需要与 `AGENTS.md` §3 同级审阅。本版必须同步的既有文档点：

- `DESIGN.md`：2 设计原则（非目标里的「并发调度」「串行语义」→ 改为「单轮只读并发、写类串行」，对齐 §10.4）；3.7（`ToolResult` 三配料、`Tool` / `ToolExecutor` 的 `supports_parallel`、参考工具集指向本文件、`Bash` 参数与文案）；7.3（`regex` / `globset` / `image` 可选依赖与 `tools` feature）；11 已知边界（「单轮串行语义」「默认工具仅 Bash」两条）。
- `AGENTS.md`：§2 红线（「并发调度」「参考工具集零内核感知/不改 Message」加已拍板的三个例外；feature 清单加入 `tools`）；§3 冻结契约（`Tool::execute` 签名与 `ToolResult` 字段、`Bash` 文案、`TOOL_RESULT_MAX_CHARS`）；§7 CI 门（feature 组合从 5 种扩为含 `tools` 的 6 种，wasm 追加 `--features tools` 检查）；§8 路由表（「15 个」与 PascalCase 旧名改 snake_case 11 个）。
- `TOOL_GUIDE.md` 与 `ratom-tool-dev` 参考：`Done(String)` → `Done(ToolResult)`、§八 Bash 参数表与错误文案、新增 `supports_parallel` 说明。
- `CLI.md`：`bash` 的 `timeout` / `working_dir` 说明。
- `Cargo.toml`：`include` 列表补 `DESIGN-SESSION.md`（当前未打包）。

### 后续议题（0.5+，未排期）

对照 Codex 后确认的能力缺口，**本版不做**，记录备查：

1. **持久命令会话**：Codex `exec_command` + `write_stdin`（`yield_time_ms` 到期返回 `session_id` 而不杀进程、`tty`、按次 `max_output_tokens`、stdin 续写、进程清理与 TTL）。ratom 的 `bash` 是一次性的，起 dev server / REPL 必被超时杀掉；需要进程管理器、输出环形缓冲与清理策略，改动在内核与 `bash`。
2. **`apply_patch` 可选工具**：一次补丁多文件 Add/Update/Delete/Move，`@@` 上下文行消歧，先全量校验再写（Codex 用 freeform + Lark 语法）。补上当前「无删除/改名工具，只能走 bash」的缺口；ratom 的 JSON 函数工具只能退化为 `patch: String` 参数，且不同模型家族对补丁格式熟练度差异大（GPT 系熟 `apply_patch`、Claude 系熟 `edit`），定位为宿主可选工具、不做默认。
3. **模型主动提权**：Codex `request_permissions`（模型带 reason 申请文件/网络权限，按 turn 或 session 生效）。ratom 只有工具撞墙后的「问人」请求；当前由 `bash` 的 `justification` / `prefix_rule` 近似覆盖，不单立工具。
4. **`tool_search` / `defer_loading`**：工具很多（MCP、宿主自建）时按需加载 description。当前由 `Preset` + description 字符预算覆盖；接入 MCP 后再评估。
5. **`shell_snapshot`**：缓存 shell 环境快照加速重复命令；纯性能项，等 `bash` 有实测瓶颈再看。

---

## 十三、拍板结论（已定）

1. **授权闭环：重入式**（§2.5）。宿主批准后追加「已获授权，请重新调用该工具（参数不变）」并 `Agent::resume`，模型多一轮重调即放行。授权闭环本身零内核改动（本版另有三处已拍板内核扩展：§2.7 读图、§10.3 兜底、§10.4 并发）；**零额外轮次（resume-execute）本版不做**，留待后续内核版本评估。
2. **`read` 读图：内核加图片通道 + 内联压缩**（§2.7、§5.2）。`ToolResult { text, images, request }`；内核把图片作为紧随工具结果后的 user 消息追加（对齐 goharness `ImageHook`，避免 OpenAI `role=tool` 不接受图片）；`read` 用 `image` crate 解码，长边 ≤ 512、最近邻缩放、JPEG 质量 90/85/70 分档，SVG 原样回传；`image_reading` 默认关闭；不写 `FileState`。需同步改 `DESIGN.md`。
3. **命名：工具名字符串全 snake_case，结构体 PascalCase + `Tool` 后缀**（§1.1）。既有 `bash` 工具名与 `Bash` 结构体不变。
4. **feature：单个 `tools` feature**（§5.8），覆盖 9 个新增工具与 `tools::limits`/`memory`/`task`/`ask_user`/`file`/`toolkit` 及 native 可选依赖 `regex`/`globset`/`image`；`tools::error`/`hash`/`path`/`state` 与 `bash` 能力补齐无条件编译，`skill` 属内核，不在其中；后续遇依赖或体积敏感再拆。
5. **内存状态实现内置、需显式注入**（§4.2、§7.1）。`MemoryFileState` / `MemoryTaskStore` 随 `tools` feature 提供；不注入按 §4.3 降级（任务工具 `missing_context`，读前写不启用）。
6. **`bash` 随阶段 A 补齐 per-call `timeout` / `working_dir` 与环境注入**（§5.7，已落地）。`timeout` 缺省 120s、上限 300s；`working_dir` 必须解析到 `WorkDir` 内且不构成沙箱；`Bash::with_env` 追加/覆盖环境变量；同步 `AGENTS.md` §3、`CLI.md`、`TOOL_GUIDE.md`。
7. **不做读去重、负缓存与 `Scope`**（§4.1、§10.1）。`FileState` 只保留读前写 3 个方法；实例即作用域；回执必须自解释。
8. **技能不去重**（§6.1）。不设 `SkillState`，每次返回全文。
9. **删除 `Guarded` 装饰器**（§10.3）。panic 恢复与单条结果硬上限进内核；超时与精细裁剪归工具。
10. **任务类合并为 `task_write`（全量替换）+ `task_list`**（§7.2、§7.3）。无依赖图、状态机、`owner`、`metadata`。
11. **其余精简**：`write` 回执不内联 diff（`edit` 保留）；错误模板同义原因可省（R11、`guide_short`）；新增 `Toolkit` 构建器与预设（§4.4）、description 字符预算（§2.2）；`working_dir` 明确非沙箱（§5.7）。
12. **内核：头尾截断 + 并行执行**（§10.3、§10.4，对标 Codex）。单条结果超 `TOOL_RESULT_MAX_CHARS` 保留头尾、中间标 `…已截断 N 字符…`，内核与工具共用 `truncate_middle`；`Tool::supports_parallel` 默认 false，`read`/`grep`/`glob`/`ls` 为 true，连续只读成批并发、写类为屏障、结果按调用顺序回填。
13. **授权三态 + 前缀规则**（§2.5、§4.2）。`PermissionPolicy::decide` 返回 `Allow` / `Prompt` / `Forbid(reason)`；`bash` 增加 `justification` 与 `prefix_rule`，宿主可按命令前缀复用批准。
14. **任务类去 `id`、回执只给摘要**（§7.2、§7.3）。`TaskItem { content, status, active_form }`；不加 `explanation`（工具无事件通道，无消费者）。
15. **`ask_user` 对齐 Codex**（§9.1）：1–3 题、2–3 选项、`header` ≤12 字符、推荐项置首 + `(Recommended)`、无「其他」选项、去掉 `multiSelect` 与单题简写。
16. **读图独立限额与 `detail`**（§2.7、§5.2）：`MAX_IMAGE_BYTES`=10 MiB 独立于文本 256 KiB；`detail: high | original`。
17. **受保护路径补全**（§5.5）：`.agents/`、`.codex/`、`.aws/` 与 `.git` 指针文件解析出的 gitdir 一并硬拒绝。
18. **P1 后续议题不排期**（§十二 后续议题）：持久命令会话（`exec_command`/`write_stdin`）、`apply_patch` 可选工具、`request_permissions` 主动提权、`tool_search`/`defer_loading`、`shell_snapshot`。
19. **内置工具输出预算 ≤ 20000 字符**（§10.2）：低于内核 `TOOL_RESULT_MAX_CHARS` 25000，保证工具自己的分页/截断指引先触发，内核硬上限只兜底。
20. **`FileState` 内容哈希用 FNV-1a 64 位**（§4.2、§10.1）：无依赖；当前 mtime 与哈希由工具算好传入，`FileState` 纯状态零 I/O；`Fresh` 判定为 mtime 相同或哈希相同。
21. **派发 / 收集不进内核**（§8、`DESIGN.md` §九）：`subagent` 工具与相关协议已删除；应用层要编排就用自己的 `Tool` + `Registry`，不再占本库的工具名。
22. **`bash` 错误走 `tools::error`**（§3.3、§5.7）：新增 `command_failed` / `command_timeout` 模板，非零退出保留 `命令退出码 <code>` 首行与完整输出，取消/超时/缺参统一模板；同步 `AGENTS.md` §3 与既有 bash 测试。
