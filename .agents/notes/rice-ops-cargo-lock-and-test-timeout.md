# cargo 卡死与库测试超时：两个现象，两种成因

## 现象一：cargo 命令 0% CPU 卡住十几分钟

**识别信号**：`cargo clippy` / `cargo check` 长时间无输出，或只打印
`Blocking waiting for file lock on build directory` 后永久停住；
`ps -o pid,ppid,lstart,etime,%cpu,command -p <pid>` 显示若干 `cargo` 进程 0.0% CPU、
存活十几分钟，且父子链呈现 `cargo-clippy → cargo check → cargo check` 多层嵌套。

**成因**：上一次被中断（超时、强杀、工具调用超时）的 cargo 调用留下了持锁子进程。
target 目录的文件锁没有释放，后续每个 cargo 都在等这把永远不会放开的锁。
0% CPU 是判据——真在编译的 rustc/cargo 不会长时间 0% CPU。

**处置**：`ps aux | grep "[c]argo"` 找到那些 0% CPU 的残留进程，`kill -9`，
然后重跑。杀完立刻恢复，实测 clippy 30s 内完成。

**不要**把它当成代码问题去改代码，也不要因为卡住就反复重试——重试只会再起一批等锁进程。

## 现象二：`cargo test --lib` 偶发 60s / 120s

**识别信号**：全量 `cargo test` 的 lib 行报 `finished in 60.19s` 或 `120.14s`，
而其余时候同一套测试 0.8~2.5s。

**已确认的事实**（均实测）：

- 热态单线程 2.19s / 2.54s；8 线程连跑 10 次全部 0.83~1.05s；2/4 线程 0.92~1.61s。
- 强制重编译后单线程首次运行 2.19s，**未**复现。
- 两次慢值精确落在 Bash 的 60s / 120s 超时兜底上（`output_is_truncated_with_marker`
  用 `timeout(60s)`，其余 Bash 测试用默认 120s），但没有一条测试在受控条件下复现。

**未确认**：具体是哪条测试、以及为什么只在"编译后首次运行"出现。

**不要**为了让数字好看去放宽断言或砍测试。要定位得在 Bash 测试里加进程树与耗时打点，
或给 `run_inner` 加临时计时，一次抓现场。这一点与现象一无关，别混为一谈——
现象一是等锁，测试计时来自测试二进制内部，等锁期间测试根本没开始。
