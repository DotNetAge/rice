# ratom 会话模块设计（DESIGN-SESSION）

> **落地状态与边界**：本文是**宿主侧文件会话的实现参考规范**，不是内核契约。内核只提供 `Session` 协议与 `MemorySession`（始终编译，含 wasm），不内置落盘实现；`FileSession` / `FileSessionStore` 等文件实现由宿主按同一接口自行实现，可参考本文的目录布局、JSONL 格式与崩溃恢复策略。事实来源：`src/` > `DESIGN.md` > 本文；已落地状态见 `TODO.md`。

本文只管一件事：**宿主需要落盘时，消息怎么可靠地存下去、怎么原样取回来。** 上下文策略（窗口、摘要、裁剪、检索）不在本文范围，也不在 `ratom` 范围；大对象路径引用（§8.3）不属于内核契约，内核 `Part::Image.data` 保持 base64 内嵌，宿主可在应用层另增 `ImageHook` 对工具结果重塑后再推入上下文。

**与既有文档的边界**：`DESIGN.md` 定义内核 ReAct 语义与 `Session` 协议；`DESIGN-TOOLS.md` 定义工具规格与注入契约；`AGENTS.md` §2/§3 的会话与文案红线以 `DESIGN.md` 和 `src/` 为准。本文 §1.2、§二、§7.3、§8.3、§九中关于「内核内置文件实现」的表述均按本段边界理解，不作为内核实现要求。

---

## 〇、骨架

本模块是 `DESIGN.md` 〇章总图里的第 6 个接入点。core 对它的全部认知是：一个标识、一个可变的读行为、一个可变的写行为。其余全部住在 core 外。

### 0.1 接入位置

```mermaid
flowchart LR
    HOST["宿主"] -->|构造文件实现| IMPL["FileSession / CursorSession / NullSession<br/>（宿主侧参考）"]
    HOST -->|run_with 借用| AGENT["Agent（core）"]
    AGENT -->|append / get| S["Session（core 协议）"]
    M["MemorySession<br/>（内核默认）"] -. 实现 .-> S
    IMPL -. 实现 .-> S
```

`Agent` 与 `Session` 之间只有两条边：`append` 和 `get`。会话不知道 LLM、工具、钩子、事件；`Agent` 不知道会话存在哪、怎么存、有没有窗口。

### 0.2 类图

```mermaid
classDiagram
direction TB

    namespace core_protocol {
        class Session {
            <<core interface>>
            +append(msg Message)
            +get() List~Message~
        }
        class SessionId {
            <<value>>
            +new() SessionId
            +from_string(str) SessionId
            +as_str() str
        }
        class Identity {
            <<tagged union>>
            Human(name)
            Agent(name)
            System
        }
    }

    namespace ratom_existing {
        class Message
        class Path {
            <<datatype>>
        }
    }

    namespace core_impl {
        class MemorySession
    }

    namespace host_reference {
        class SessionStore {
            <<host interface>>
            +create(sponsor, responder, workdir) Session
            +open(id) Session
            +list(filter) SessionMeta
        }
        class SessionMeta {
            <<readonly projection>>
        }
        class FileSessionStore
        class FileSession
        class NullSession
        class CursorSession {
            -inner Session
            -cursor usize
        }
    }

    Session --> SessionId : id
    Session --> Identity : sponsor / responder
    Session --> Path : workdir
    Session ..> Message : append / get

    FileSession ..|> Session
    MemorySession ..|> Session
    NullSession ..|> Session
    CursorSession ..|> Session
    CursorSession o-- Session : inner

    FileSessionStore ..|> SessionStore
    SessionStore ..> Session : 构造与返回
    SessionStore ..> SessionMeta : 只读投影
```

### 0.3 三条读图规则

1. **接口只有两个操作，身份是关联。** `id` / `workdir` / `sponsor` / `responder` 不是字段而是关联，四者自创建起不可变，用 `&self`；`append` / `get` 可变，用 `&mut self`。可变与不可变由签名自己声明，不靠文档约束。`get()` 取 `&mut` 是与 `append` 对称的借用形态（内核不内置压缩，宿主实现可用它维护读取游标或缓存）。
2. **游标是装饰器，不是属性。** `CursorSession` 实现 `Session` 并聚合另一个 `Session`，游标是它的私有字段。由此可叠层：一层是一个窗口，两层是分层摘要，`Agent` 那边看到的始终只是一个 `Session`。
3. **meta 没有消失，是降格为只读投影。** `SessionStore` 不继承 `Session`——前者是跨会话视野，后者是单会话视野。`SessionMeta` 只在 store 侧、只有读操作，它不是需要维护一致性的状态。所以"两个文件要保持一致 → 需要原子写 → 原子写只能重写 → 重写才需要 roll up"这条链条的起点不存在。

`Session` 是整个模块对 core 的唯一接触面：

```rust
pub async fn run_with(self, session: &mut (dyn Session + Send)) -> Result<Outcome, Failure>
```

除这个签名外，core 里没有任何一行代码知道会话存在。验证方法：`grep -c Session src/*.rs`，除本模块与这个签名外应为 0。

---

## 一、定位与边界

### 1.1 有状态，但不是状态容器

会话**持有**写句柄和下一个序号——它是有状态的。会话**不持有**消息全量、游标、摘要、索引、上下文——这些它一概不知道。

区分标准：会话状态只服务于「追加」这一个动作。需要读的时候，从磁盘重新推。

**协议面不承诺存储形态。** `Session` 是 trait，只声明身份与两个行为。文件实现、内存实现、装饰器实现的私有字段互不相干，core 只依赖签名。

下面是文件实现（`FileSession`）的参考形态，**属于实现层，不是协议**：

```rust
pub struct SessionId(String);          // 形如 01JD3K7M-9F2A4C1E

pub struct FileSession {
    id: SessionId,
    workdir: PathBuf,
    sponsor: Identity,
    responder: Identity,
    out: BufWriter<File>,              // 写句柄，Drop 时 flush
    next_seq: u64,                     // 只在 append 里用
}

impl Session for FileSession {
    fn id(&self) -> &SessionId { &self.id }
    fn workdir(&self) -> &Path { &self.workdir }
    fn sponsor(&self) -> &Identity { &self.sponsor }
    fn responder(&self) -> &Identity { &self.responder }
    fn append(&mut self, msg: &Message) -> Result<(), Error> { /* 写一行 */ }
    fn get(&mut self) -> Result<Vec<Message>, Error> { /* 读回当前上下文 */ }
}
```

`next_seq` 是唯一的内存序号，因为写事件需要它；打开时反向读末行即可恢复，不需要额外文件。换成 `MemorySession`，`out` 和 `next_seq` 都不必存在；换成 `CursorSession`，连落盘都不需要有。

### 1.2 内核提供什么、宿主规范提供什么

| 内核（`src/session.rs`） | 宿主参考规范（本文） | 都不内置 |
|---|---|---|
| `Session` 协议、`SessionId` 生成与还原、`MemorySession` | 目录布局与归属、事件流 append-only 落盘、原样读回、会话列举 | 上下文压缩 / 摘要 / 滑动窗口、检索 / 向量化 / 排序、裁剪策略的自动应用、白名单 / 权限策略、成本统计 |

界线一句话：**管「消息存在哪、怎么原样取回」，不管「取回来装不装得下」。**

### 1.3 与 DESIGN-TOOLS §4.1 的关系

§4.1 的论证是：把 Session 纳入内核会连带引入「会话存储、压缩游标、KVStore、白名单、PendingPermission 一整套状态」。这个担忧成立，但它的对象是**状态容器式的 Session**。

本文的会话没有压缩游标、没有 KVStore、没有白名单、没有 PendingPermission——这四样都在 §1.2 第二列。所以 §4.1 的结论收窄，不被推翻：

> 原文的担忧针对「状态容器式的 Session」，而本文的会话没有那四样东西。最终边界：`Session` 协议与 `MemorySession` 进内核，文件实现（`FileSession` / `FileSessionStore`）归宿主，本文提供其参考规范；`DESIGN-TOOLS.md` §4.1「不引入会话存储实现」的分界线保持有效。

---

## 二、为什么宿主通常需要落盘

### 2.1 内核发出的标识，宿主按同一接口接住

`Session` trait 的每个产出都带 `SessionId`：运行结束回传它、事件带着它、`Failure` 也带着它。宿主拿这个 id 要做的事只有一件——**把同一条会话线接上来继续**（下次启动、换个进程、另一台机器）。

内核生成 `SessionId` 并提供 `Session` 协议与 `MemorySession`；按 id 找回的落盘实现由宿主按同一接口提供。这样内核不引入文件 I/O 依赖，而宿主可以复用本文的参考布局与崩溃恢复策略，不必每次从零设计。

### 2.2 工作目录即会话根

工具的作用域是工作目录（`Read` / `Write` / `Glob` / `Bash` 都相对它），会话的作用域也是工作目录：一次会话里读过的文件、跑过的命令、写下的产物，都属于这个目录的语境。

两个作用域对齐后，寻址退化成**路径问题**：不需要中心注册表、数据库、常驻服务索引。这让会话能在 `cargo run` 的示例里直接跑，不需要先部署任何东西。

### 2.3 会话外置会退化成什么

会话不由内核给、每宿主自己实现时，能保证的只有「本轮 `messages` 在内存里」。其余能力一律变成宿主的重复劳动：

| 能力 | 会话外置时 |
|---|---|
| 本轮上下文 | 可用（内存 `Vec<Message>`） |
| 接着上次继续 | 各写一套序列化与恢复 |
| 跨重启 / 换进程恢复 | 各写一套文件格式与损坏处理 |
| 身份与会话的对应 | 各写一套映射表 |
| 成本归集、按会话隔离状态 | 各写一套 |

结果是同一份 JSONL 追加逻辑、同一套崩溃残行处理、同一种原子写被实现很多遍，且彼此不兼容。本文给出一份宿主侧参考实现（`FileSession`），内核只给 `Session` 协议与 `MemorySession`：不需要落盘的人直接用内存实现，需要落盘的人按同一 trait 接入或参考本文——「可裁剪」与「不用重复写」同时成立。

---

## 三、目录布局

### 3.1 每会话一个文件

```
<workdir>/.agents/sessions/
    01JD3K7M-9F2A4C1E.jsonl          # 会话本体（唯一源头）
    01JE2N8Q-A1B2C3D4.jsonl
    01JD3K7M-9F2A4C1E/               # 该会话的大对象，仅在有内容时创建
        blobs/<hash>
```

不用 `<id>/events.jsonl` 的两层结构：几千个会话就是几千个目录，`list` 要多一次 `stat`。平铺后一个会话就是一个 inode。只有会话里真的出现了大对象，才为它建同名目录（§8.3）；没有大对象的会话永远只有一个文件。

### 3.2 为什么不是 `.sessions/`

摊在工作目录根有三个后果，前两个是可观测的功能缺陷：

1. **污染模型上下文**：`Glob("**/*")` 与 `Grep` 会吃到会话文件，模型会看到自己的对话记录，甚至当项目文件引用。
2. **git 污染**：仓库里出现未跟踪文件，而库无法替宿主的仓库加 `.gitignore`。
3. **敏感信息外泄**：会话含完整对话，可能有密钥、内部路径；放在项目目录里容易被误提交。

收敛到 `.agents/` 单点命名空间后，忽略规则只需一行；会话与 `.agents/skills`、`.agents/notes` 同族，人用工具翻记录时一个目录看完。

**军规：不自动改用户的 `.gitignore`。** 检测到 `.git/` 存在且 `.agents/` 未被忽略时，返回一条警告，由宿主决定怎么处理。库在用户仓库里偷偷追加文件是惊喜，不是便利。

### 3.3 归属：平铺，身份记在首条事件里

不按 responder 名建子目录。三个理由：

| 问题 | 后果 |
|---|---|
| 目录名即 responder 名 → 改名即失联 | 重命名后旧会话永远找不回，属于数据可用性问题 |
| 身份名可能含 `../` 或非法字符 | 路径注入 |
| 归属语义写死在文件系统里 | 想按「任务线」而非「responder」归组时无法重构 |

代价是 `list` 要读首条事件才知道归属；需要快就建派生索引（可删可重建）。

### 3.4 session_id 格式

`<毫秒时间戳 base36>-<8 位随机 base36>`，例如 `01JD3K7M-9F2A4C1E`。

- 字典序即时间序，`ls` 天然按先后排列；
- 不引入新依赖：时间戳用 `web-time`，随机用 `getrandom`，两者都在核心依赖表内；
- 不需要密码学强度——它不是安全令牌。

文件名不承载语义（agent 名、任务标题）。语义留在首条事件里。

---

## 四、文件格式

### 4.1 单一事件流，首行即会话本身

```
{"t":"open","v":1,"at":1766534400000,"agent":"researcher","sponsor":null}
{"t":"msg","seq":1,"m":{"role":"system","content":[{"t":"text","text":"…"}]}}
{"t":"msg","seq":2,"m":{"role":"user","content":[{"t":"text","text":"你好"}]}}
{"t":"msg","seq":3,"m":{"role":"assistant","content":[{"t":"text","text":"…"}]}}
```

没有 `meta.json`。理由不是省一个文件，是**拆两个文件就必须维护两者一致，一致需要原子写，原子写靠重写，重写才需要 roll up**。这条链的起点就是拆文件。

合并之后消掉的问题：

| 原来要处理 | 现在 |
|---|---|
| `meta.json` 的原子写 | 不存在，单次 append |
| `updated_at` 造成元信息高频重写 | 不存在，时间在每条事件上 |
| 元信息与消息不一致（写一半崩溃） | 不存在，同一个流 |
| 「建目录 + 写 meta + 写首条消息」三步 | 一步：append 首行 |
| 扩展区的往返约束 | 就是 `open` 事件的一个字段 |

第三条最要命：元信息说 `sponsor=X`、消息里却没有对应内容，这种半截会话**不会报错**，只在恢复时表现诡异。

### 4.2 `open` 事件

```json
{
  "t": "open",
  "v": 1,
  "at": 1766534400000,
  "workdir": "/Users/ray/workspaces/proj",
  "sponsor": { "kind": "human", "name": "ray" },
  "responder": { "kind": "agent", "name": "researcher" },
  "x": {}
}
```

- `v`：格式版本。唯一必须预留的元信息——将来基础字段变更时旧文件要能被识别。
- `at`：创建时刻（毫秒）。此后不再变，不需要更新它。
- `workdir`：会话根，绝对路径。恢复时必须校验其存在，不存在就报错——**不静默 fallback 到当前目录**，否则 Bash 与文件工具会在错误的目录下执行。
- `sponsor` / `responder`：发起方与应答方身份，三态 `human` / `agent` / `system`。`responder` 决定这个会话用哪套提示与工具箱；`sponsor` 为 `agent` 时即表示这是子会话，据此屏蔽多 Agent 工具防「子派孙」。构造期不变量：两者不可相同。
- 会话 id 不写进正文——文件名就是 id，重复一次只会制造两个真相源。
- `x`：**内核不解释、原样往返**的扩展区（`serde(flatten)`）。约束一条：**只能放无法从消息重建的真相**（租户、团队、父会话、标签）。凡是能算出来的都不许进，否则源头会混入伪真相。

以上六项自创建起不可变，事件流里不再出现第二次——这正是它不需要 `meta.json` 的原因：**它会变的部分全部走 `append`，不会变的留在首行。**

### 4.3 `msg` 事件与五条硬规则

四条已被 `examples/session.rs` 与 `tests/session_persistence.rs` 验证并固定：

1. **只落 `Event::MessageAppended` 对应的消息**，append 一行；禁止每轮重写全量快照。
2. **恢复时跳过文件已有条数**：起始历史不广播事件（`DESIGN.md` §3.6），事件只承载本次事务内新产生的消息；跳过已有条数是为了不把起始历史与本次增量混写。
3. **历史首条是 `system` 时不得再调 `.system(...)`**，否则上下文出现两条 system。
4. **落盘前清空 `reasoning`**：严格 OpenAI 兼容端点拒绝回传思考内容。

第五条由本设计新增：

5. **`seq` 单调递增且不跳号**。它是定位的唯一依据，跳号会让按序号的范围读取失效。

### 4.4 为什么是 JSONL 而不是单一 JSON / SQLite

- **单一 JSON**：每次追加要重写整个文件，崩溃即全丢，退化成 O(n²) 写放大。
- **SQLite / bbolt**：引入依赖。核心依赖只有 6 个（`AGENTS.md` §2），一个会话存储不值这个代价；且二进制不可 `cat`、`grep`、diff，排障成本高。
- **JSONL**：追加一行即一次写，崩溃最多丢最后一行；`wc -l` 看轮数、`tail -1` 看末条；与 `message_appended` 一一对应。

---

## 五、所有权与 API 形状

这一节决定其余一切，因为 Rust 的所有权不可绕过。

### 5.1 三条硬约束

1. `Agent::run(self)` **消费** self；
2. `on_event(f: impl Fn(Event) + Send + Sync + 'static)` 要求 `'static`；
3. `hook(h: impl LoopHook + 'static)` 同样要求 `'static`。

推论：**任何通过 builder 注入的扩展点都无法借用 `&mut dyn Session`。** 所以会话不能像 `on_event` 那样挂上去。

### 5.2 因此只有一种形状

```rust
impl Agent {
    pub async fn run(self) -> Result<Outcome, Failure>;                 // 不变
    pub async fn run_with(self, session: &mut (dyn Session + Send)) -> Result<Outcome, Failure>;
}
```

`run_with` 内部与 `run` 走同一实现，只在循环体内多一件事：每轮结束后把本轮新增消息追加进会话。

```rust
// exec_loop 内
// 起点 = system 位（有则 1）+ 会话里已提交的条数；system 由宿主每轮重建，不入会话
let mut committed = cfg.system.is_some() as usize + session.get()?.len();
// …每轮…
for msg in &messages[committed..] {
    session.append(msg)?;
}
committed = messages.len();
```

用切片下标而不是事件转发，是为了少一层 clone：`on_event` 需要 `Arc` 与 `'static`，而这里 `&mut dyn Session` 就在作用域内。

`&mut dyn` 而不是泛型 `S: Session`：这部分取实现层的取舍，不是设计约束——图上只写了"借用 Session"，两种都满足。这里选 `dyn` 是因为 `exec_loop` 只有一处会话调用，虚表开销在微秒级，而全泛型会让循环体被单态化多份。

### 5.3 被否决的形状

| 形状 | 否决理由 |
|---|---|
| `Arc<Mutex<Session>>` 挂到 builder | 每轮加锁，与极致性能直接冲突 |
| 全局单例会话 | 违反 `AGENTS.md` §2 无可变全局状态 |
| `Session` 实现 `LoopHook` | trait 要求 `'static`，借用进不去 |
| `Agent<'a>` 带生命周期存 `&'a mut Session` | 生命周期参数污染整个 builder 类型，代价远大于一个方法 |

### 5.4 协议面与实现面

**协议面（core 认识的全部）**：六个成员，四条关联 + 两个操作。

```rust
pub trait Session {
    // 身份：创建后不可变，&self
    fn id(&self) -> &SessionId;
    fn workdir(&self) -> &Path;
    fn sponsor(&self) -> &Identity;
    fn responder(&self) -> &Identity;

    // 状态：会变，&mut self
    fn append(&mut self, msg: &Message) -> Result<(), Error>;
    fn get(&mut self) -> Result<Vec<Message>, Error>;
}
```

`get()` 返回 `Vec` 而不是迭代器：`run` 拿到之后要构造 `ChatRequest { messages: Vec<Message> }`，最终仍要 collect，迭代器在这里只是把 collect 的位置挪了一下。迭代器真正的价值在分页读取超长历史，那属于 store 层的可选增强，不在协议里。

**实现面（core 不认识，按需提供）**：

| 能力 | 归属 | 说明 |
|---|---|---|
| `create(workdir, sponsor, responder)` | `SessionStore` | 原子创建（`create_new`），写 open 事件 |
| `open(id)` | `SessionStore` | 反向读末行恢复 `next_seq` 与已有条数 |
| `list(filter)` | `SessionStore` | 列举，返回 `SessionMeta` |
| 已有条数 | 实现内部 | 等价 `get()?.len()`，不单独暴露 |

`open()` 用反向读恢复 `next_seq`，O(1) 摊还：从文件尾 `seek` + 分块读，找到最后一个行边界。这一步必须是反向读，因为 append-only 文件没有正向索引，正向扫一遍才能知道末尾在哪。

**为什么这三个不进 trait**：`create` / `open` / `list` 都需要跨会话视野——要看目录、要列举、要知道别的会话存的什么。而 `Session` 是单会话视野。混进一个接口，内存实现和装饰器实现就会被逼着去实现自己根本不该有的方法。

**没有 `tail`。** 「显示最近 N 条」是界面的需要，不是存储的能力：拿 `get()` 之后截尾就能满足，为它单开一个反向分块读接口，等于给协议加一条只为省一次全量的快路径，而全量本来就在缓存里。真到了历史长到不能全量读的量级，解法是派生索引（可删可重算），不是把它塞进协议。

---

## 六、读写契约

### 6.1 追加

`append` 只做：序列化一行 → 写 → 换行 →（`fsync` 开启时）`sync_data`。不做校验、不读已有内容、不加锁（同一会话并发写由宿主保证）。句柄常驻，`Drop` 时 flush。

**追加的粒度由调用方决定，库不猜。** `append` 是单条写；"什么时候写"是 `run_with` 的职责——只在整轮确定成功后提交 `messages[committed..]`（`DESIGN.md` §5.4）。这条分工让失败、取消、问人三条路径天然成立：三者都不推进游标，会话停在上次提交的位置，重试因此就是"原样重发"。

反过来，如果调用方不分成败地逐条 append，重试就会带上脏数据。库不阻止这种写法，也不为它提供任何语义——**提交边界是调用方的不变量，不是存储的能力。**

### 6.2 读回与损坏处理

逐行解析，遇到失败的行：

- **末行失败**：视为崩溃残行，截断到最后一个完整行，记警告，正常返回；
- **中间失败**：返回 `Error::Config` 并指出行号，**不静默跳过**——中间坏行意味着后面的行不可信，继续读会产出错误上下文。

残行处理必须实现。追加写单行没有原子性保证（超一个扇区可能撕裂），一次崩溃后若残行留在文件里，后续所有 append 都接在坏行后面，该会话永久读不回来。

### 6.3 列举

`list(workdir)` 遍历目录、读各文件首条 `open` 事件，按 `at` 或文件名（时间序）排序。首条事件缺失或损坏的文件跳过并记警告，不阻断列表。

### 6.4 并发

同一会话的并发写不属于库的责任。不同会话完全独立，无锁。

---

## 七、延迟与持久性

### 7.1 不进热路径

`append` 发生在 ReAct 循环的回合边界，不在流式解码的每个 chunk 上。走 `BufWriter`，每行一次写。

### 7.2 默认 fsync，可关

```rust
FileSession::create(...).fsync(false)    // 默认 true
```

默认 `append` 返回前 `sync_data`：拔电不丢已提交的消息。追求吞吐的宿主可以关掉（批量导入、离线重放），代价是丢电时可能丢最后几条。

fsync 的开关粒度是**单个会话句柄**，不是全局配置——同一个进程里审计会话可以开、临时会话可以关。

### 7.3 目标与 wasm

- 内核的 `Session` 协议与 `MemorySession` 随内核无条件编译（含 `wasm32-unknown-unknown`），**没有 `session` feature**，也不对 wasm 做 `cfg` 剔除；`SessionId::new()` 用 `web-time` 取时钟。
- 本文的 `FileSession` 依赖 `std::fs`，属宿主侧 native 参考实现；浏览器的持久化该由宿主选（IndexedDB / OPFS），内核不替它决定。
- wasm 下 `message_appended` 事件照常广播，宿主可自行落盘，能力与 native 一致。

---

## 八、源头、大对象、派生

### 8.1 三类文件

| 类别 | 内容 | 可否删除 | 判据 |
|---|---|---|---|
| **源头** | `<id>.jsonl` | 不可删 | 删了信息永久丢失 |
| **大对象** | `blobs/` | 不可删（可被源头引用） | 内容无法从消息推导 |
| **派生** | 索引、摘要、缓存、成本统计 | 随时可删 | 能从源头重新算出来 |

### 8.2 验收判据

> 删掉 `<id>.jsonl` 与 `blobs/` 之外的一切，会话必须仍能工作。

这比任何形容词都硬，一条命令就能验证。它保证后来的所有机制（窗口、摘要、记忆、索引）都在派生区做实验——**做错了删掉重算，永远碰不到源头**。

### 8.3 大对象（宿主侧参考，非内核契约）

内核的 `Part::Image.data` 始终内嵌 base64，不做路径引用、不引入 `blobs/` 目录。宿主若要把大对象外置，应在应用层另增 `ImageHook` 对工具结果重塑后再推入上下文，内核保持最直接简单的形态。

以下是宿主自行实现外置存储时的参考布局，不作为 `ratom` 的契约：图片、文件、视频这类大对象不写进会话文件，原文件落在该会话自己的 `blobs/` 目录下，`messages` 里只写路径引用。

```
.agents/sessions/01JD3K7M-9F2A4C1E.jsonl
.agents/sessions/01JD3K7M-9F2A4C1E/blobs/<hash>.png
```

- 引用是相对会话目录的路径，会话整体搬走仍然可用；
- 文件名用内容哈希，同一张图重复出现只存一份；
- 组装请求时由宿主的应用层（如 `ImageHook`）按引用读回原文件并转 base64 后再推入上下文；内核传输层不感知路径引用；
- 会话文件因此只随消息条数增长，不随贴图体积增长；`list` / `get` 也不会因为读历史而一次性加载几十兆字节。

---

## 九、现状与宿主侧实施参考

**内核已落地（`src/session.rs`）**

1. `Session` trait（六成员：四个身份只读访问器 + `append` / `get`）、`SessionId`（`new` / `from_string` / `as_str`）、`Identity`、`MemorySession`；始终编译（含 wasm）。
2. `Agent::run_with(&mut dyn Session)` 与默认 `run()`（内部 `MemorySession::default()`），两条路共用同一 `exec_loop`；事务成功才提交。
3. `Event::MessageAppended` 与 `message_appended` 事件流；起始历史不广播。

**宿主侧参考实现（本文，不纳入内核）**

1. `FileSession` / `FileSessionStore` / `SessionMeta` / `NullSession` / `CursorSession`：按 §1.1、§3、§4、§7 的目录布局、JSONL 格式、崩溃残行处理与 fsync 策略实现。
2. `examples/session.rs` 与 `tests/session_persistence.rs` 是宿主手写 `FileSession` 的可运行范例与回归基线。
3. 大对象外置（§8.3）若要启用，由应用层 `ImageHook` 在结果入上下文前重塑，不改内核 `Part::Image`。

**同步义务**：`AGENTS.md` §2/§3、`DESIGN.md` §1/§6 的会话红线以 `DESIGN.md` 和 `src/` 为准，本文不要求改动内核红线；差距记在 `TODO.md`。

---

## 十、拍板结论

下表为宿主侧文件实现的参考选择，内核契约以 `src/session.rs` 与 `DESIGN.md` 为准。

| 项 | 结论 |
|---|---|
| 目录名 | `.agents/sessions/`，与 `.agents/skills`、`.agents/notes` 同族 |
| `tail` | 不提供。协议只有 `append` / `get`；要看最近几条自己截，长为代价换协议最小 |
| fsync 默认 | 默认开，`FileSession::fsync(false)` 可关；粒度是单会话句柄 |
| 大对象 | 内核 `Part::Image.data` 保持 base64 内嵌；宿主可在应用层另增 `ImageHook` 重塑工具结果后再推入上下文（§8.3 的 `blobs/` 仅为宿主参考布局） |
| 源头 / 派生 | 会话文件与大对象是不可重建的真相，只增不删；索引、摘要、缓存、成本统计全是派生，随时可删重算（§8.2 判据不变） |
