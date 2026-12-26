# DESIGN-LANG：模型面文案的双语开关

本文是 `DESIGN.md` 的子文档，只规定一件事：**发给大模型的文本用中文还是英文**。

设计只有两句话：

1. 库内置**两套**模型面文案：英文、中文。
2. 一个开关方法 `use_zh()`，**不调用即英文**，调用即全中文。

## 一、边界

### 1.1 库管什么

| 属于库 | 说明 |
|---|---|
| 两套文案本身 | 工具描述、参数 schema 的 description、错误回执、结果标记 |
| 一个开关 | `Agent::use_zh()`，不调用即英文 |
| 全链一致 | 一次 run 内所有模型面文本用同一种语言，不出现中英混搭 |

### 1.2 库不管什么

**哪种模型该配哪种语言，是应用端的知识。**

模型命名、网关改写、同一端点换模型、新模型不断出现——这些是持续变化的事实，变化速度远高于一个库的发布节奏。库若内置一份「模型名 → 语言」的映射，几个月后必然过时，且要靠不断发新版本来追。这是把易变的判断塞进稳定的层。

因此库不做推断，只提供确定的文字和一个开关。宿主知道自己在跑什么模型，就调一行；不知道就不调，得到英文。

### 1.3 为什么默认英文

两个方向的代价不对称：

- 英文文案给中文模型：模型仍能理解，只是深度不如母语。**可用的降级。**
- 中文文案给英文模型：工具描述与错误回执的理解明显劣化。**不可用的降级。**

未知情形下选代价小的那侧。默认英文同时符合库的国际开源定位：多数使用者开箱即得预期行为，中文使用者显式声明一行。

## 二、两套文案

### 2.1 Lang

```rust
/// 模型面文案的语言。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lang {
    #[default]
    En,
    Zh,
}
```

只有两种。第三种语言没有对应的模型群体，为它维护 pack 是纯成本。

### 2.2 取文的唯一入口

新增 `src/lang.rs`：

```rust
/// 按语言二选一。zh 放在前面，因为它是现有文案，对照时不必换位置。
pub(crate) const fn pick(lang: Lang, zh: &'static str, en: &'static str) -> &'static str {
    match lang {
        Lang::Zh => zh,
        Lang::En => en,
    }
}
```

所有模型面文案通过 `pick` 取用，不写 `if lang == Lang::Zh`。一个函数，无宏，无框架，无依赖。

### 2.3 逐工具落地

每个工具模块内成对声明常量，并对外只暴露一个取文函数：

```rust
const DESC_ZH: &str = "…";          // 现有原文，一字不改
const DESC_EN: &str = "…";          // 对应英文

fn desc(lang: Lang) -> &'static str { pick(lang, DESC_ZH, DESC_EN) }
```

参数 schema 的每个 `"description"` 字段同样走 `pick`。

### 2.3.1 英文 pack 的单复数

中文没有单复数，英文有。计数类标记在英文侧一律走 `lang::en_plural(n, one, many)`：

```rust
format!("[{total} {}]", en_plural(total, "entry", "entries"))
```

否则会写出 `[1 entries]`、`1 occurrence(s)` 这类句子——它们不影响模型理解，却一眼看出是机器翻译，和「工具描述写给模型看」的定位不符。`Zh` 侧不调用它，文案一字不动。

### 2.4 错误回执

`src/tools/error.rs` 的 `guide` / `guide_short` 等函数首参加 `Lang`，模板按语言切换，运行时事实（路径、错误文本、退出码）不翻译：

```rust
pub fn guide(lang: Lang, action: &str, cause: &str, next: &str) -> String {
    match lang {
        Lang::Zh => format!("我{action}。\n原因：{cause}。\n下一步我应该：{next}"),
        Lang::En => format!("I {action}.\nCause: {cause}.\nNext I should: {next}"),
    }
}
```

调用点的短语同样用 `pick(cx.lang(), "读取文件", "read the file")`。短语清单随调用点走，不集中在语言模块——集中会让一个工具的语言改动要跨文件来回跳。

## 三、开关

```rust
impl Agent {
    /// 模型面文案改用中文。
    pub fn use_zh(mut self) -> Self;
}
```

无参数，一次调用，之后的每一次 run 都生效。不调用即英文。

这是唯一的公开开关。不提供 `lang(Lang)`：既然只有两套文案、一个方向需要声明，那么"传一个枚举"就是多余的表达能力，只会让调用点多一层括号。需要英文就不调，需要中文就调 `use_zh()`。

[`Lang`] 仍是公开类型（`Tool` trait 的签名要它），但宿主的日常路径不接触它。

### 3.1 CLI 怎么选

CLI 是库自带的一个宿主，它不新增开关方法，只读一个环境变量：

```
RATOM_LANG=zh ratom "列出当前目录"
```

`zh` / `zh-cn` / `zh_cn` / `cn` / `chinese`（大小写不敏感）调 `use_zh()`；未设置、空串、其它取值一律英文。之所以不提供 `--zh` 命令行开关：CLI 只做最小选项解析，目前仅识别 `-i/--image` 与 `-f/--file`（见 `CLI.md`），语言这种进程级配置统一走环境变量，避免再增加一个需要在问题文本里区分的开关；`--zh` 以及其它未识别参数仍按旧规则拼成问题文本（`--` 之后一律是问题文本），保持向后兼容。

之所以不跟随 `LANG` / 界面语言：那正是第 8 节列的自动切换。`RATOM_LANG` 是显式声明，与 `RATOM_MODEL` 同级——宿主知道自己在跑什么模型，就把它写在环境里。

## 四、贯穿点

语言必须在一次 run 内全链一致。漏掉任一面都会产出中英混搭的上下文，这比整篇单语更糟。

| 面 | 现有落点 | 改动 |
|---|---|---|
| 工具描述 | `Tool::description(&self) -> &str`（`src/tool.rs:108`） | 收 `lang: Lang` |
| 参数 schema | `Tool::parameters(&self) -> Value`，各工具手写 JSON | 收 `lang: Lang`，其中 `"description"` 按语言取 |
| 错误回执 | `tools::error::guide` / `guide_short` / `command_failed` / `unknown_param` | 首参加 `lang`，调用点从 `RunCx` 取 |
| 结果标记 | `[未搜完]`、`[跳过 N 个超大文件]`、`[可用资源：…]` 等 | 走 `pick` |
| 运行期载体 | `RunCx { cancel, values, run_id }`（`src/context.rs:147`） | 增加 `lang: Lang`，构造时由 Agent 写入 |

### 4.1 为什么 RunCx 必须带 lang

错误回执在 `execute()` 内部按运行时事实生成。同一工具实例可能被两个 Agent 在两种语言下同时使用，工具本身不知道本次该用哪种语言。`RunCx` 是每次调用都独立存在、且不共享的载体，把 `Lang` 放这里是唯一不引入全局状态的做法。

描述与 schema 走参数传递即可：它们在每轮组装 `tools` 数组时生成，此时 `Agent` 的 `Lang` 就在手上，不必进 `RunCx`。

分工因此是：**描述与 schema 是"发请求时"的静态文本，错误回执是"执行时"的动态文本。**

### 4.2 人面输出不进 pack

CLI 输出、`Err` 的 `Display`、tracing 日志一行都不会进模型上下文，固定英文，不做双语化。把它们的文案量翻倍只会带来版本漂移，不带来任何模型侧收益。

## 五、契约：逐字固定改为逐 pack 固定

`AGENTS.md` §3 现有条款要求文案逐字固定（`工具执行失败: <err>`、`[输出超过 262144 字节上限，已截断，丢弃 N 字节]` 等）。双语化后改写为：

> 文案在每套 pack 内逐字固定。`Zh` pack 的文本即当前所列原文；`En` pack 为其对应英文，写入 `AGENTS.md` 并同样受逐字约束。任何文案改动 MUST 同时更新两套 pack 与 `AGENTS.md`。

`Zh` pack 保持一字不改是刻意的：现有测试与消费者看到的中文回执不变，中文模型上的行为不变。

## 六、一致性校验

落地为 `src/tools/toolkit.rs` 的 `tests::lang_packs_are_complete_and_never_mixed`：对 `Minimal` / `Standard` / `Full` 三种 preset 各取一遍 `En` 与 `Zh` 的 `ToolSpec`，逐工具比对。

两条断言，防止半年后只剩一侧在演进：

1. **两套齐全**：遍历每个工具 × `[En, Zh]`，`description` 与 `parameters()` 中所有 `"description"` 字段非空且不含占位符。
2. **无混搭**：`En` 下任何模型面字符串不含 CJK；`Zh` 下不含固定英文短语（`Recommended`、`Tool failed`、`Next I should` 等清单）。不检查"中文里含 ASCII"——`bash`、`glob`、`json`、`SKILL.md`、`262144` 这类术语必须保留。

两条断言直接对照两套 `ToolSpec`，任何一侧漏译或混入对方语言都会失败。

## 七、版本与兼容

`Tool::description` / `Tool::parameters` / `tools::error::*` 的签名变更属于破坏性改动，按 semver 发布 `0.2.0`。

`Agent::use_zh()` 是新增，不破坏兼容：不调用即 `Lang::En`，与改造前的默认行为对齐到英文 pack。

不提供旧签名的兼容层：`Tool` 是核心扩展点，两套签名并存会让每个自定义工具写两遍实现，代价高于一次破坏性升级。

## 八、非目标

- 不按模型名推断语言。
- 不探测 system prompt 的语言。
- 不按用户 locale 或界面语言自动切换。
- 不做第三种语言。
- 不引入 `gettext` / `fluent` / `rust-i18n` 一类框架。
- 不做运行期热切换：语言在 `Agent` 构造期确定，变更从下一次构造生效。

## 九、验收

1. 不调 `use_zh()`：所有工具的描述与 schema 无 CJK。
2. 调 `use_zh()`：所有工具的描述与 schema 无英文残句。
3. 一次 `Err` 路径实测：`En` 下英文三段式、`Zh` 下中文三段式，互不混入。
4. 第五、六节的两类测试通过。
5. `AGENTS.md` §3 按第五节改写，两套 pack 逐字登记。
6. 真机验证：`minicpm` 跑一次完整工具链路（`Zh`），确认描述与回执全中文。
