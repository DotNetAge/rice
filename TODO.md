# rice 待办

- 终止语义定型（需 owner 决策）：`Aborted` 走 `Ok(Outcome::Aborted)`，`MaxIterations` 走 `Err(Error::MaxIterations)`，两者都是「循环正常走完但没给答案」。要么 `Outcome` 加第四态，要么 `Aborted` 也进 `Err`。验收：`Outcome`/`Error`/`StopReason` 三处语义一致，且 `DESIGN.md` 3.4/5.1、`USAGE.md` 十、`AGENTS.md` 3 同步。卡点：与「对齐 goagent」红线冲突，必须先由 owner 选边。
- 库测试偶发超时（未定位）：`cargo test --lib` 全量曾在 1.55s 与 60.12s 之间波动；`tools::bash` 单独跑首次 120.14s、随后两次 0.81s。实测数据已记录，根因未确证。排查方向：首次运行时 14 个 Bash 测试并发启动子进程与 `kill_group` 的交互；`timeout_kills_process_group` 里 `pgrep` 用默认 120s 超时，与首个 120s 现象数值吻合但未证实。验收：连续三次全量 `cargo test` 均在 5s 内完成，且不得靠放宽断言实现。
