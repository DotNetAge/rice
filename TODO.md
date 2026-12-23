# rice 待办

- 终止语义定型（需 owner 决策）：`Aborted` 走 `Ok(Outcome::Aborted)`，`MaxIterations` 走 `Err(Error::MaxIterations)`，两者都是「循环正常走完但没给答案」。要么 `Outcome` 加第四态，要么 `Aborted` 也进 `Err`。验收：`Outcome`/`Error`/`StopReason` 三处语义一致，且 `DESIGN.md` 3.4/5.1、`USAGE.md` 十、`AGENTS.md` 3 同步。卡点：与「对齐 goagent」红线冲突，必须先由 owner 选边。
