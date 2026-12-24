# 参数名全层级归一化与全工具柔性异常统一

## 已定边界

- 事实来源：`src/` 为现状权威，`DESIGN.md` 为架构权威，差距记 `TODO.md`；`DESIGN-SESSION.md` 降格为宿主侧文件会话实现参考，内核只给 `Session` 协议 + `MemorySession`（含 wasm，无 `session` feature）。
- 内核不收 `FileSession`、不做大对象路径引用：内核 `Part::Image.data` 保持 base64，宿主可在应用层另增 `ImageHook` 重塑工具结果后再推入上下文。
- 所有工具（含内核 `skill`）统一柔性异常；参数名兼容大驼峰 / 小驼峰 / 下划线 / 连字符 / 全小写 / 全大写，全层级归一化 + 柔性引导。

## 实现要点

- `src/tools/args.rs`（跨平台、无条件编译）提供 `normalize_key`、`normalize_args`、`normalize_args_with_aliases`。归一化按 ASCII 大小写与分隔符切词， compact（去下划线小写）用于「全小写 / 全大写」与 canonical 的等价匹配；`HTTPServer` → `http_server`，`LABEL` → `label`。
- 未知键不静默丢弃，经 `error::unknown_param` 给最多 3 个编辑距离候选；重复键经 `error::duplicate_param` 提示，不静默覆盖。归一化只作用于工具入口解析副本，`ToolCall.arguments` 与历史原文不变。
- 接入方式：文件六工具统一在 `file/mod.rs::parse_args` 内按 schema 归一化（并保留 `path` → `file_path` 别名）；`bash`、`task_write`、`task_list`、`ask_user`、`skill` 各自在 `execute` 入口调用 `normalize_args`，参数取自 `self.parameters()`。
- `src/skill.rs` 四处失败路径全部改为 `Err(tools::error::...)`，不再返回 `Ok(ToolResult::text("加载失败：…"))`；`AGENTS.md` §3 冻结文案同步。

## 下次遇到同类问题

- 下次我看到「新增工具或改造工具参数名、错误文案」时，我将先检查 `execute` 入口是否调用了 `tools::args::normalize_args`，以及每个 `Err` 分支是否经 `tools::error` 构造，避免绕过统一契约。
- 下次我看到「设计文档与源码对某项归属说法相反」时，我将先按 `src/` 现状与 `DESIGN.md` 架构权威定边界，把未落地目标态降格为参考规范并写清状态，而不是两边各改一半。
