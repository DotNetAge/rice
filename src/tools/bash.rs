//! Bash 工具：在 shell 中执行命令，带超时、输出上限与进程组击杀。

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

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

        // 边读边计数：超过上限的字节直接丢弃，绝不把整段输出留在内存里。
        let fut = async move {
            let (out, err, status) =
                futures::join!(read_capped(stdout), read_capped(stderr), child.wait());
            (out, err, status)
        };
        futures::pin_mut!(fut);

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

/// 读一个输出流，最多保留 `BASH_OUTPUT_LIMIT` 字节，其余只计数不落内存。
async fn read_capped<R>(reader: Option<R>) -> (Vec<u8>, u64)
where
    R: AsyncRead + Unpin,
{
    let mut kept = Vec::new();
    let mut dropped = 0u64;
    let Some(mut reader) = reader else {
        return (kept, dropped);
    };
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            // EOF 或读错误：已读到的部分照常返回，不再继续。
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = BASH_OUTPUT_LIMIT.saturating_sub(kept.len());
                let take = room.min(n);
                kept.extend_from_slice(&buf[..take]);
                dropped += (n - take) as u64;
            }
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
    use std::time::Instant;

    use crate::context::{Cancel, Extensions};
    use crate::runtime::{RunId, TaskId};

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
        let (kept, dropped) = read_capped(Some(&payload[..])).await;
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
        let (kept, dropped) = read_capped::<&[u8]>(None).await;
        assert!(kept.is_empty() && dropped == 0);

        let (kept, dropped) = read_capped(Some(&b"hello"[..])).await;
        assert_eq!(kept, b"hello");
        assert_eq!(dropped, 0, "未超上限时不得计入丢弃");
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
