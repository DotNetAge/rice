//! Bash 工具：在 shell 中执行命令，带超时、输出上限与进程组击杀。

use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::context::RunCx;
use crate::error::BoxError;
use crate::tool::{Tool, ToolOutcome};

/// 单条命令的默认超时。
pub const DEFAULT_BASH_TIMEOUT: Duration = Duration::from_secs(120);
/// 命令输出上限（字节）。
pub const BASH_OUTPUT_LIMIT: usize = 256 * 1024;

/// Bash 工具。不做命令白名单校验——需要授权门控时用自定义 `Tool` 返回挂起。
pub struct Bash {
    work_dir: Option<PathBuf>,
    timeout: Option<Duration>,
}

impl Bash {
    /// 创建默认 Bash 工具。
    pub fn new() -> Self {
        Self {
            work_dir: None,
            timeout: None,
        }
    }

    /// 设置命令工作目录；默认继承当前进程。
    pub fn work_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.work_dir = Some(dir.into());
        self
    }

    /// 设置单条命令超时；默认 2 分钟。
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

impl Default for Bash {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for Bash {
    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        "在 shell 中执行命令，返回标准输出与标准错误"
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "要执行的 shell 命令"}
            },
            "required": ["command"]
        })
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolOutcome, BoxError> {
        if cx.is_cancelled() {
            return Err("命令被取消".into());
        }
        let command = args.get("command").and_then(Value::as_str).unwrap_or("");
        if command.trim().is_empty() {
            return Err("缺少 command 参数".into());
        }
        let timeout = self.timeout.unwrap_or(DEFAULT_BASH_TIMEOUT);

        let mut cmd = tokio::process::Command::new("bash");
        cmd.arg("-c")
            .arg(command)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = &self.work_dir {
            cmd.current_dir(dir);
        }
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        cmd.kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| format!("启动命令失败: {e}"))?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // 子进程是否已退出：读取侧据此收尾，不必等管道 EOF。
        let exited = Arc::new(AtomicBool::new(false));

        // 边读边计数：超过上限的字节直接丢弃，绝不把整段输出留在内存里。
        // 三条流并行推进，且都不依赖「管道 EOF」与「SIGCHLD 事件投递」这两个外部信号：
        // 读取靠短超时轮询检查退出标志，等待靠 try_wait 轮询。
        let fut = async {
            let (out, err, status) = tokio::join!(
                read_capped(stdout, &exited),
                read_capped(stderr, &exited),
                wait_poll(&mut child, &exited)
            );
            (out, err, status)
        };

        let (stdout, stderr, status) = tokio::select! {
            _ = cx.cancelled() => {
                kill_group(pid);
                return Err("命令被取消".into());
            }
            r = tokio::time::timeout(timeout, fut) => match r {
                Ok((out, err, status)) => {
                    let status = status.map_err(|e| format!("执行命令失败: {e}"))?;
                    (out, err, status)
                }
                Err(_) => {
                    kill_group(pid);
                    return Err(format!("命令超时（上限 {timeout:?}）").into());
                }
            }
        };

        let (text, _dropped) = merge_output(stdout, stderr);
        if status.success() {
            Ok(ToolOutcome::Done(text))
        } else {
            // 失败时同样把输出带回模型：编译错误、权限拒绝、路径不存在的原因都在这里，
            // 只给退出码会让模型只能盲猜重试。
            let code = status.code().unwrap_or(-1);
            if text.is_empty() {
                Err(format!("命令退出码 {code}").into())
            } else {
                Err(format!("命令退出码 {code}\n{text}").into())
            }
        }
    }
}

/// 读取轮询间隔：无数据时也按此周期醒来检查子进程是否已退出。
const READ_POLL: Duration = Duration::from_millis(50);
/// 子进程退出后继续汲取管道残留数据的宽限期。超过即停止读取。
/// 存在的理由：孙进程可能仍持有管道写端（`cmd &`、管道里的第二个命令），
/// 此时 EOF 永不到来；若死等 EOF，整个命令会一直拖到外层 timeout。
const DRAIN_GRACE: Duration = Duration::from_millis(300);
/// `try_wait` 轮询的退避上限。
const WAIT_POLL_MAX: Duration = Duration::from_millis(50);

/// 轮询等待子进程退出，并在退出时置位 `exited`。
///
/// 不用 `Child::wait()`：它依赖运行时把 `SIGCHLD` 事件投递到当前 runtime 的 driver，
/// 同一进程内存在多个 runtime 并发时该事件可能落到别的 driver 上，`wait()` 便一直挂到外层超时。
async fn wait_poll(
    child: &mut tokio::process::Child,
    exited: &AtomicBool,
) -> std::io::Result<ExitStatus> {
    let mut delay = Duration::from_millis(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exited.store(true, Ordering::Relaxed);
                return Ok(status);
            }
            Ok(None) => {}
            Err(e) => {
                exited.store(true, Ordering::Relaxed);
                return Err(e);
            }
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(WAIT_POLL_MAX);
    }
}

/// 读一个输出流，最多保留 `BASH_OUTPUT_LIMIT` 字节，其余只计数不落内存。
///
/// 收尾条件有三个，任一满足即停：管道 EOF、读错误、`exited` 置位后超过 [`DRAIN_GRACE`]。
async fn read_capped<R>(reader: Option<R>, exited: &AtomicBool) -> (Vec<u8>, u64)
where
    R: AsyncRead + Unpin,
{
    let mut kept = Vec::new();
    let mut dropped = 0u64;
    let Some(mut reader) = reader else {
        return (kept, dropped);
    };
    let mut buf = [0u8; 8192];
    let mut grace: Option<Instant> = None;
    loop {
        if exited.load(Ordering::Relaxed) {
            let started = *grace.get_or_insert_with(Instant::now);
            if started.elapsed() >= DRAIN_GRACE {
                break;
            }
        }
        match tokio::time::timeout(READ_POLL, reader.read(&mut buf)).await {
            // EOF 或读错误：已读到的部分照常返回，不再继续。
            Ok(Ok(0)) | Ok(Err(_)) => break,
            Ok(Ok(n)) => {
                let room = BASH_OUTPUT_LIMIT.saturating_sub(kept.len());
                let take = room.min(n);
                kept.extend_from_slice(&buf[..take]);
                dropped += (n - take) as u64;
            }
            // 一个轮询周期内没有数据：回到循环顶部检查退出标志与宽限期。
            Err(_) => {}
        }
    }
    (kept, dropped)
}

/// 合并 stdout 与 stderr（先 stdout 后 stderr），总量截断到上限并标注丢弃字节数。
fn merge_output(stdout: (Vec<u8>, u64), stderr: (Vec<u8>, u64)) -> (String, u64) {
    let (mut buf, out_dropped) = stdout;
    let (err_buf, err_dropped) = stderr;
    buf.extend_from_slice(&err_buf);
    let mut dropped = out_dropped + err_dropped;
    if buf.len() > BASH_OUTPUT_LIMIT {
        dropped += (buf.len() - BASH_OUTPUT_LIMIT) as u64;
        buf.truncate(BASH_OUTPUT_LIMIT);
    }
    (render_output(&buf, dropped), dropped)
}

fn render_output(buf: &[u8], dropped: u64) -> String {
    let kept = String::from_utf8_lossy(buf);
    if dropped == 0 {
        kept.into_owned()
    } else {
        format!("{kept}\n[输出超过 {BASH_OUTPUT_LIMIT} 字节上限，已截断，丢弃 {dropped} 字节]")
    }
}

fn kill_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        // 负 PID 表示向整个进程组发信号，击杀命令派生的孙进程。
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::context::{Cancel, Extensions};
    use crate::runtime::{RunId, TaskId};

    /// 永不置位的退出标志：模拟「子进程仍在运行」，读取只靠 EOF 收尾。
    fn live() -> AtomicBool {
        AtomicBool::new(false)
    }

    /// 永不 EOF 的读取源：模拟孙进程仍持有管道写端。
    struct NoEof {
        left: usize,
    }

    impl AsyncRead for NoEof {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            if self.left == 0 {
                // 有数据读完之后就永远 Pending——不返回 EOF。
                return std::task::Poll::Pending;
            }
            let n = self.left.min(buf.remaining());
            buf.put_slice(&vec![b'x'; n]);
            self.left -= n;
            std::task::Poll::Ready(Ok(()))
        }
    }

    fn cx() -> RunCx {
        RunCx::new(
            Cancel::new(),
            Extensions::new(),
            RunId::from("rt-test"),
            TaskId::from("rt-test"),
        )
    }

    async fn run(bash: &Bash, command: &str) -> Result<String, String> {
        let args = json!({ "command": command });
        match bash.execute(&cx(), args).await {
            Ok(ToolOutcome::Done(out)) => Ok(out),
            Ok(ToolOutcome::Suspend(_)) => panic!("bash 不应挂起"),
            Err(e) => Err(e.to_string()),
        }
    }

    #[test]
    fn metadata_matches_goagent() {
        let bash = Bash::new();
        assert_eq!(bash.name(), "bash");
        assert_eq!(
            bash.description(),
            "在 shell 中执行命令，返回标准输出与标准错误"
        );
        let schema = bash.parameters();
        assert_eq!(schema["properties"]["command"]["type"], "string");
        assert_eq!(schema["required"], json!(["command"]));
        assert_eq!(DEFAULT_BASH_TIMEOUT, Duration::from_secs(120));
    }

    #[tokio::test]
    async fn normal_execute_returns_output() {
        let out = run(&Bash::new().timeout(Duration::from_secs(15)), "echo hello")
            .await
            .unwrap();
        assert!(out.contains("hello"), "输出应包含 hello，得到 {out:?}");
    }

    #[tokio::test]
    async fn stderr_is_merged_into_output() {
        let out = run(
            &Bash::new().timeout(Duration::from_secs(15)),
            "echo out; echo err 1>&2",
        )
        .await
        .unwrap();
        assert!(out.contains("out"));
        assert!(out.contains("err"));
    }

    #[tokio::test]
    async fn work_dir_sets_current_directory() {
        let dir = std::env::temp_dir();
        let out = run(
            &Bash::new().work_dir(&dir).timeout(Duration::from_secs(15)),
            "pwd",
        )
        .await
        .unwrap();
        let canonical = std::fs::canonicalize(&dir).unwrap();
        assert_eq!(
            std::fs::canonicalize(out.trim()).unwrap(),
            canonical,
            "命令应在指定工作目录执行"
        );
    }

    #[tokio::test]
    async fn read_capped_keeps_limit_and_counts_dropped() {
        // 512 KiB（2 倍上限）：读取必须边读边丢，不能先整段进内存再截断。
        // 直接喂内存 reader，不经子进程：该断言只考察读取层的截断与计数。
        let payload = vec![b'a'; 512 * 1024];
        let (kept, dropped) = read_capped(Some(&payload[..]), &live()).await;
        assert_eq!(kept.len(), BASH_OUTPUT_LIMIT, "保留量应恰为上限");
        assert_eq!(
            dropped,
            (512 * 1024 - BASH_OUTPUT_LIMIT) as u64,
            "丢弃量应覆盖超出上限的全部字节"
        );
        let (text, dropped) = merge_output((kept, dropped), (Vec::new(), 0));
        assert!(
            text.len() <= BASH_OUTPUT_LIMIT + 200,
            "渲染后不得超上限太多"
        );
        assert!(text.contains("已截断"), "截断输出应带标注");
        assert!(text.contains("输出超过"));
        assert!(
            text.contains(&format!("丢弃 {dropped} 字节")),
            "丢弃字节数应写进标注，得到尾部 {:?}",
            &text[text.len().saturating_sub(80)..]
        );
    }

    #[tokio::test]
    async fn read_capped_handles_no_stream_and_short_output() {
        let (kept, dropped) = read_capped::<&[u8]>(None, &live()).await;
        assert!(kept.is_empty() && dropped == 0);

        let (kept, dropped) = read_capped(Some(&b"hello"[..]), &live()).await;
        assert_eq!(kept, b"hello");
        assert_eq!(dropped, 0, "未超上限时不得计入丢弃");
    }

    #[tokio::test]
    async fn read_capped_stops_after_exit_without_eof() {
        // 孙进程持有写端时 EOF 永不到来：必须靠「退出标志 + 宽限期」收尾，
        // 否则整条命令会被拖到外层 timeout（历史上表现为耗时精确吃满 timeout 值）。
        let exited = Arc::new(AtomicBool::new(false));
        let flag = exited.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            flag.store(true, Ordering::Relaxed);
        });
        let start = Instant::now();
        let (kept, _dropped) = read_capped(Some(NoEof { left: 100 }), &exited).await;
        let elapsed = start.elapsed();
        assert_eq!(kept.len(), 100, "置位前到达的数据必须被读入");
        assert!(
            elapsed < DRAIN_GRACE + Duration::from_millis(500),
            "退出后应在宽限期内收尾，实际 {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn wait_poll_returns_exit_status_and_sets_flag() {
        let mut child = tokio::process::Command::new("bash")
            .arg("-c")
            .arg("exit 7")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn bash");
        let exited = AtomicBool::new(false);
        let start = Instant::now();
        let status = wait_poll(&mut child, &exited)
            .await
            .expect("wait_poll 应返回退出状态");
        assert_eq!(status.code(), Some(7));
        assert!(exited.load(Ordering::Relaxed), "退出时必须置位 exited");
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "轮询等待应秒级返回"
        );
    }

    #[tokio::test]
    async fn timeout_kills_command() {
        let start = Instant::now();
        let bash = Bash::new().timeout(Duration::from_millis(300));
        let err = run(&bash, "sleep 30").await.unwrap_err();
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "超时应约 300ms 内返回，实际 {:?}",
            start.elapsed()
        );
        assert!(err.contains("超时"), "错误应携带超时语义，得到 {err}");
    }

    #[tokio::test]
    async fn timeout_kills_process_group() {
        let start = Instant::now();
        let bash = Bash::new().timeout(Duration::from_millis(500));
        let err = run(&bash, "sleep 60 & wait").await.unwrap_err();
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "超时应约 500ms 内返回，实际 {:?}",
            start.elapsed()
        );
        assert!(err.contains("超时"), "超时命令应返回超时错误，得到 {err}");
        tokio::time::sleep(Duration::from_millis(200)).await;
        // 若只杀 bash 不杀进程组，后台 sleep 60 会驻留
        let out = run(&Bash::new(), "pgrep -f '[s]leep 60' | head -1")
            .await
            .unwrap();
        assert!(
            out.trim().is_empty(),
            "子进程树应被整组击杀，仍发现存活进程: {out:?}"
        );
    }

    #[tokio::test]
    async fn cancel_token_kills_running_command() {
        let cancel = Cancel::new();
        let cx = RunCx::new(
            cancel.clone(),
            Extensions::new(),
            RunId::from("rt-test"),
            TaskId::from("rt-test"),
        );
        let bash = Bash::new().timeout(Duration::from_secs(30));
        let task = tokio::spawn(async move {
            let args = json!({"command": "sleep 30"});
            match bash.execute(&cx, args).await {
                Ok(_) => "ok".to_string(),
                Err(e) => e.to_string(),
            }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let start = Instant::now();
        cancel.cancel();
        let err = task.await.unwrap();
        assert!(start.elapsed() < Duration::from_secs(5), "取消应尽快生效");
        assert!(err.contains("取消"), "取消应返回取消错误，得到 {err}");
    }

    #[tokio::test]
    async fn pre_cancelled_token_returns_cancelled_without_running() {
        let cancel = Cancel::new();
        cancel.cancel();
        let cx = RunCx::new(
            cancel,
            Extensions::new(),
            RunId::from("rt-test"),
            TaskId::from("rt-test"),
        );
        let marker =
            std::env::temp_dir().join(format!("rice-bash-precancel-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let command = format!("touch {}", marker.display());
        let err = Bash::new()
            .execute(&cx, json!({"command": command}))
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(err, "命令被取消");
        assert!(!marker.exists(), "已取消时不得真正执行命令");
    }

    #[tokio::test]
    async fn non_zero_exit_code_is_error() {
        let err = run(&Bash::new(), "exit 7").await.unwrap_err();
        assert_eq!(err, "命令退出码 7");
    }

    #[tokio::test]
    async fn failed_command_keeps_output() {
        let err = run(&Bash::new(), "echo boom; echo bang 1>&2; exit 3")
            .await
            .unwrap_err();
        assert!(
            err.starts_with("命令退出码 3\n"),
            "首行应是退出码，得到 {err:?}"
        );
        assert!(err.contains("boom"), "stdout 应随错误返回，得到 {err:?}");
        assert!(err.contains("bang"), "stderr 应随错误返回，得到 {err:?}");
    }

    #[tokio::test]
    async fn empty_or_missing_command_is_rejected() {
        let err = run(&Bash::new(), "  ").await.unwrap_err();
        assert!(err.contains("缺少 command"), "空命令应被拒绝，得到 {err}");
        let err = match Bash::new().execute(&cx(), json!({})).await {
            Ok(_) => panic!("缺少 command 参数应报错"),
            Err(e) => e.to_string(),
        };
        assert_eq!(err, "缺少 command 参数");
    }

    #[test]
    fn render_output_marks_dropped_bytes() {
        let buf = vec![b'a'; BASH_OUTPUT_LIMIT];
        let out = render_output(&buf, 10);
        assert!(out.contains("丢弃 10 字节"));
        let short = render_output(b"hello", 0);
        assert_eq!(short, "hello");
    }

    #[test]
    fn merge_output_keeps_total_within_limit() {
        let half = BASH_OUTPUT_LIMIT / 2;
        let (text, dropped) = merge_output((vec![b'a'; half], 0), (vec![b'b'; half + 100], 0));
        assert_eq!(dropped, 100, "合并后超出的部分应计入丢弃");
        assert!(text.len() <= BASH_OUTPUT_LIMIT + 200);
        assert!(text.contains("丢弃 100 字节"));
    }
}
