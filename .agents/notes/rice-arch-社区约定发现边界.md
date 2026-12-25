# 社区约定发现只进「发现」，不进「执行」

- 识别信号：提出「让内核按社区默认目录自动发现技能 / MCP 工具」时；或讨论 `.agents/skills`、`~/.agents/skills`、`.agents/mcp.json` 归属时。
- 结论：技能目录 `.agents/skills` → `~/.agents/skills` 与 MCP 清单 `.agents/mcp.json` → `~/.agents/mcp.json` 是跨客户端互操作约定（Agent Skills 规范不强制目录位置，`.agents` 协议给出清单形状）；同名项目覆盖用户并告警。内核只承担只读发现与默认实现，不把目录路径、子进程、网络传输、鉴权或资源读取权限一并收进来。
- 下次我看到「要不要把 X 的社区默认位置直接内置进内核」，我将先拆成「配置文件/清单的只读发现」与「运行时执行」两层：前者可给 native 默认实现 + 可替换 trait，后者留给生态包；并用 `cfg(not(target_arch = "wasm32"))` 隔离文件发现，保住 wasm 编译与单一职责。
- 指针：`src/skill/fs.rs`（`FsSkillRegistry`）、`src/mcp.rs`（`McpConfig` / `McpToolProvider`）、`src/tools/toolkit.rs`（`resolve_skills`）、`docs/DESIGN.md` §5.6 / §11.2 / §11.3 15、`docs/DESIGN-TOOLS.md` §6.1。
