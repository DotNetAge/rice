# rice 待办

- 终止语义定型（需 owner 决策）：`Aborted` 走 `Ok(Outcome::Aborted)`，`MaxIterations` 走 `Err(Error::MaxIterations)`，两者都是「循环正常走完但没给答案」。要么 `Outcome` 加第四态，要么 `Aborted` 也进 `Err`。验收：`Outcome`/`Error`/`StopReason` 三处语义一致，且 `DESIGN.md` 3.4/5.1、`USAGE.md` 十、`AGENTS.md` 3 同步。卡点：与「对齐 goagent」红线冲突，必须先由 owner 选边。
- 每轮请求的全量上下文拷贝（需 owner 决策）：`round()` 每次 `messages.to_vec()` + `tools.to_vec()` 交给 `ChatRequest`，N 轮工具循环是 O(n²)。可行解是把 `ChatRequest.messages` 改成 `Arc<[Message]>` 或 `Arc<Vec<Message>>`（内核侧 `Arc::make_mut` 在无外部持有时可原地追加）。验收：10 轮会话的累计拷贝量从 O(n²) 降到 O(n)，且公开 API 变更同步 `DESIGN.md` 四/5.2、`USAGE.md`、`AGENTS.md` 3。卡点：这是公开 trait 签名变更，破坏下游 `Llm` 实现。
- 公开枚举是否加 `#[non_exhaustive]`（需 owner 决策）：当前 `Error`/`Event`/`Outcome`/`HookResult`/`ToolOutcome`/`Chunk`/`Status` 全部可扩展但未标注，加变体即破坏下游 match。倾向：`Error` 加（错误变体是实现细节，下游不应穷尽）；`Event`/`Outcome`/`HookResult`/`ToolOutcome` 不加（穷尽 match 才能让编译器在新语义出现时强制宿主处理）。验收：`AGENTS.md` 3 给出逐类型的取舍理由。
- 库测试偶发超时（未定位）：现象是**编译后首次运行**偶发整数超时——`cargo test --lib` 曾报 60.19s / 120.14s，而热态单线程 2.19~2.54s、8 线程连跑 10 次均 0.83~1.05s、强制重编译后单线程 2.19s 未复现。数值精确落在 Bash 的 60s/120s 超时兜底上，但无一条测试在受控条件下复现。排查方向：首次运行时 14 个 Bash 测试并发 `spawn` 与 `kill_group` 的交互。验收：连续三次全量 `cargo test` 均在 5s 内完成，且不得靠放宽断言或砍测试实现。
