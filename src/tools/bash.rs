//! Bash 工具：在 shell 中执行命令，带超时、输出上限与进程组击杀。
//!
//! 契约（`DESIGN-TOOLS.md` §5.7）：
//! - per-call `timeout`（秒，>0 且 ≤ `BASH_MAX_TIMEOUT`）> 构造器 `Bash::timeout` > `BASH_DEFAULT_TIMEOUT`；
//!   最终统一受 `BASH_MAX_TIMEOUT` 截顶。
//! - per-call `working_dir` > 构造器 `Bash::work_dir` > 进程当前目录；解析后必须在基准目录内，
//!   越界按 `PermissionPolicy` 三态处理（未注入 → 引导错误）。
//! - 超时：有部分输出 → `Done` + `[已超时：超过 N 秒被终止，输出可能不完整]`；
//!   无输出 → `error::command_timeout`。
//! - 非零退出 → `error::command_failed`（首行 `命令退出码 <code>` 冻结，保留完整输出）。
//! - 取消 → `error::cancelled(cx.lang(), "bash")`。
//! - 不是沙箱：`working_dir` 只约束子进程启动目录，命令内仍可离开基准目录。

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
use crate::input::ExternalInputRequest;
use crate::lang::{Lang, en_plural, pick};
use crate::tool::{Tool, ToolResult};
use crate::tools::error::{self, BASH_MAX_TIMEOUT_SECS};
use crate::tools::path::WorkDir;
use crate::tools::state::{ApprovalDecision, PermissionPolicy};

/// 单条命令的默认超时。
pub const DEFAULT_BASH_TIMEOUT: Duration = Duration::from_secs(120);
/// 单条命令超时上限（per-call `timeout` 与构造器 `Bash::timeout` 都受它截顶）。
pub const BASH_MAX_TIMEOUT: Duration = Duration::from_secs(BASH_MAX_TIMEOUT_SECS);
/// 命令输出上限（字节）。
pub const BASH_OUTPUT_LIMIT: usize = 256 * 1024;

pub(crate) const DESC_ZH: &str = "在 shell 中执行命令，返回标准输出与标准错误。\n\nbash 只承担构建、测试、进程管理；文件搜索、内容检索、文件读取与编辑请用 glob/grep/read/edit/write。可选参数：timeout（秒，上限 300，缺省 120）、working_dir（相对基准目录，必须在工作目录内）、justification / prefix_rule（申请授权时的理由与可复用命令前缀）。不是沙箱：working_dir 只约束启动目录，命令内 cd .. 或绝对路径仍可离开工作目录。";

pub(crate) const DESC_EN: &str = "Run a command in a shell and return stdout and stderr.\n\nbash is only for building, testing and process management; use glob/grep/read/edit/write for file search, content search, file reading and editing. Optional parameters: timeout (seconds, max 300, default 120), working_dir (relative to the base directory, must stay inside the working directory), justification / prefix_rule (reason shown for an approval request, and a reusable command prefix). This is not a sandbox: working_dir only constrains the starting directory; cd .. or an absolute path inside the command can still leave it.";

pub(crate) const DESC_MINIMAL_ZH: &str = "在 shell 中执行命令，返回标准输出与标准错误。\n\nbash 只承担构建、测试、进程管理；文件读取与编辑请用 read/edit/write。可选参数：timeout（秒，上限 300，缺省 120）、working_dir（相对基准目录，必须在工作目录内）、justification / prefix_rule（申请授权时的理由与可复用命令前缀）。不是沙箱：working_dir 只约束启动目录，命令内 cd .. 或绝对路径仍可离开工作目录。";

pub(crate) const DESC_MINIMAL_EN: &str = "Run a command in a shell and return stdout and stderr.\n\nbash is only for building, testing and process management; use read/edit/write for file reading and editing. Optional parameters: timeout (seconds, max 300, default 120), working_dir (relative to the base directory, must stay inside the working directory), justification / prefix_rule (reason shown for an approval request, and a reusable command prefix). This is not a sandbox: working_dir only constrains the starting directory; cd .. or an absolute path inside the command can still leave it.";

/// 按语言与 preset 取默认描述。
pub(crate) fn desc(lang: Lang, minimal: bool) -> &'static str {
    match (minimal, lang) {
        (false, Lang::Zh) => DESC_ZH,
        (false, Lang::En) => DESC_EN,
        (true, Lang::Zh) => DESC_MINIMAL_ZH,
        (true, Lang::En) => DESC_MINIMAL_EN,
    }
}

/// Bash 工具。不做命令白名单校验——需要授权门控时由宿主经 `PermissionPolicy` 注入。
pub struct Bash {
    work_dir: Option<PathBuf>,
    timeout: Option<Duration>,
    envs: Vec<(String, String)>,
    description: Option<String>,
    minimal: bool,
}

impl Bash {
    /// 创建默认 Bash 工具。
    pub fn new() -> Self {
        Self {
            work_dir: None,
            timeout: None,
            envs: Vec::new(),
            description: None,
            minimal: false,
        }
    }

    /// 设置命令工作目录；默认继承当前进程。
    pub fn work_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.work_dir = Some(dir.into());
        self
    }

    /// 设置单条命令超时（缺省 120 秒，最终受 300 秒上限截顶）。
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// 追加/覆盖子进程环境变量（默认沿用当前进程环境，不隐式清空）。
    pub fn with_env<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        for (k, v) in vars {
            self.envs.push((k.into(), v.into()));
        }
        self
    }

    /// 覆盖模型可见的 description（宿主自定义文案，两套语言共用这一份）。
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// 声明当前预设是 Minimal（`Toolkit` 用），决定默认描述点名哪些工具。
    ///
    /// 只改取哪一份默认文案，不覆盖语言：语言仍由 [`Lang`] 决定。
    pub fn minimal(mut self, minimal: bool) -> Self {
        self.minimal = minimal;
        self
    }
}

impl Default for Bash {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(serde::Deserialize)]
struct BashArgs {
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    timeout: Option<f64>,
    #[serde(default)]
    working_dir: Option<String>,
    #[serde(default)]
    justification: Option<String>,
    #[serde(default)]
    prefix_rule: Option<Vec<String>>,
}

#[async_trait]
impl Tool for Bash {
    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self, lang: Lang) -> &str {
        match &self.description {
            Some(d) => d,
            None => desc(lang, self.minimal),
        }
    }

    fn parameters(&self, lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": pick(lang, "要执行的 shell 命令", "The shell command to run")},
                "timeout": {"type": "number", "description": pick(lang, "超时秒数（大于 0，上限 300），缺省 120", "Timeout in seconds (> 0, max 300), default 120")},
                "working_dir": {"type": "string", "description": pick(lang, "子进程启动目录（相对工作目录，必须在工作目录内）；缺省沿用基准目录", "Starting directory of the child process (relative to the working directory, must stay inside it); defaults to the base directory")},
                "justification": {"type": "string", "description": pick(lang, "申请授权时给用户看的理由（仅授权请求时使用）", "Reason shown to the user when asking for approval (approval requests only)")},
                "prefix_rule": {"type": "array", "items": {"type": "string"}, "description": pick(lang, "建议可复用的命令前缀，如 [\"git\", \"pull\"]（仅授权请求时使用）", "Suggested reusable command prefix, e.g. [\"git\", \"pull\"] (approval requests only)")}
            },
            "required": ["command"]
        })
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        if cx.is_cancelled() {
            return Err(error::cancelled(cx.lang(), "bash").into());
        }
        let args =
            super::args::normalize_args("bash", cx.lang(), &self.parameters(cx.lang()), &args)?;
        let raw_args = args.clone();
        let parsed: BashArgs = match serde_json::from_value(args) {
            Ok(p) => p,
            Err(e) => {
                let msg = e.to_string();
                if let Some(field) = msg
                    .strip_prefix("missing field `")
                    .and_then(|r| r.split('`').next())
                {
                    return Err(error::missing_param(cx.lang(), "bash", field).into());
                }
                return Err(error::invalid_args(cx.lang(), "bash", msg).into());
            }
        };
        let Some(command) = parsed.command.as_deref() else {
            return Err(error::missing_param(cx.lang(), "bash", "command").into());
        };
        if command.trim().is_empty() {
            return Err(error::invalid_value(
                cx.lang(),
                "bash",
                "command",
                "\"\"",
                pick(
                    cx.lang(),
                    "command 不能为空；填入要执行的 shell 命令后重新调用",
                    "command must not be empty; pass the shell command to run, then call again",
                ),
            )
            .into());
        }

        // 超时：per-call > 构造器 > 默认，统一受上限截顶
        let max_secs = BASH_MAX_TIMEOUT.as_secs_f64();
        let timeout = match parsed.timeout {
            Some(secs) => {
                if !secs.is_finite() || secs <= 0.0 || secs > max_secs {
                    return Err(error::invalid_value(cx.lang(),
                        "bash",
                        "timeout",
                        &format!("{secs}"),
                        &match cx.lang() {
                            Lang::Zh => format!(
                                "timeout 必须是大于 0 且不超过 {} 秒的数；拆小命令或调低 timeout 后重新调用",
                                BASH_MAX_TIMEOUT.as_secs()
                            ),
                            Lang::En => format!(
                                "timeout must be greater than 0 and at most {} seconds; split the command or lower the timeout, then call again",
                                BASH_MAX_TIMEOUT.as_secs()
                            ),
                        },
                    )
                    .into());
                }
                Duration::from_secs_f64(secs).min(BASH_MAX_TIMEOUT)
            }
            None => self
                .timeout
                .unwrap_or(DEFAULT_BASH_TIMEOUT)
                .min(BASH_MAX_TIMEOUT),
        };

        // 工作目录：per-call > 构造器 > 进程当前目录；越界按授权策略三态处理
        let base = WorkDir::new(
            self.work_dir
                .clone()
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))),
        );
        let run_dir = match parsed
            .working_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => base.root().to_path_buf(),
            Some(raw) => {
                let (path, inside) = base.resolve_write_target(
                    cx.lang(),
                    raw,
                    pick(cx.lang(), "切换工作目录", "change the working directory"),
                )?;
                if !path.is_dir() {
                    return Err(error::guide(cx.lang(),
                        &match cx.lang() {
                            Lang::Zh => format!("尝试把 bash 的工作目录切到 \"{raw}\"，但它不是目录"),
                            Lang::En => format!(
                                "tried to switch the bash working directory to \"{raw}\", but it is not a directory"
                            ),
                        },
                        pick(
                            cx.lang(),
                            "目标路径存在但不是目录",
                            "the target path exists but is not a directory",
                        ),
                        pick(
                            cx.lang(),
                            "确认要进入的目录路径后重新调用，或省略 working_dir 使用默认工作目录",
                            "confirm the directory path and call again, or omit working_dir to use the default one",
                        ),
                    )
                    .into());
                }
                if inside {
                    path
                } else {
                    let Some(policy) = cx.get::<Arc<dyn PermissionPolicy>>().cloned() else {
                        return Err(error::guide(cx.lang(),
                            &match cx.lang() {
                                Lang::Zh => format!(
                                    "尝试把 bash 的工作目录切到基准目录外的 \"{raw}\"，但宿主未注入 PermissionPolicy"
                                ),
                                Lang::En => format!(
                                    "tried to switch the bash working directory to \"{raw}\" outside the base directory, but the host injected no PermissionPolicy"
                                ),
                            },
                            pick(
                                cx.lang(),
                                "越界工作目录需要宿主策略放行，当前没有可用的授权策略",
                                "a working directory outside the base directory needs a host policy, and none is available",
                            ),
                            pick(
                                cx.lang(),
                                "只使用工作目录内的 working_dir；或由宿主注入 PermissionPolicy 后重试",
                                "use a working_dir inside the working directory, or have the host inject a PermissionPolicy and retry",
                            ),
                        )
                        .into());
                    };
                    match policy.decide("bash", &raw_args) {
                        ApprovalDecision::Allow => path,
                        ApprovalDecision::Prompt => {
                            let mut details = json!({
                                "working_dir": path.display().to_string(),
                                "reason": "工作目录在基准目录之外",
                                "recoverable": true,
                            });
                            if let Some(obj) = details.as_object_mut() {
                                obj.insert("command".into(), json!(command));
                                if let Some(j) = &parsed.justification {
                                    obj.insert("justification".into(), json!(j));
                                }
                                if let Some(p) = &parsed.prefix_rule {
                                    obj.insert("prefix_rule".into(), json!(p));
                                }
                            }
                            return Ok(ToolResult::needs_input(ExternalInputRequest::new(
                                "bash",
                                raw_args.clone(),
                                details,
                            )));
                        }
                        ApprovalDecision::Forbid(reason) => {
                            return Err(error::guide(cx.lang(),
                                &match cx.lang() {
                                    Lang::Zh => format!(
                                        "尝试把 bash 的工作目录切到基准目录外的 \"{raw}\"，但宿主策略拒绝"
                                    ),
                                    Lang::En => format!(
                                        "tried to switch the bash working directory to \"{raw}\" outside the base directory, but the host policy denied it"
                                    ),
                                },
                                &match cx.lang() {
                                    Lang::Zh => format!("宿主策略禁止该操作：{reason}（批准也无法继续）"),
                                    Lang::En => format!(
                                        "the host policy forbids this operation: {reason} (approval would not help)"
                                    ),
                                },
                                pick(
                                    cx.lang(),
                                    "不要重试同一操作；改用工作目录内的目录，或告知用户该路径被策略禁止",
                                    "do not retry the same operation; use a directory inside the working directory, or tell the user the path is denied by policy",
                                ),
                            )
                            .into());
                        }
                    }
                }
            }
        };

        let mut cmd = tokio::process::Command::new("bash");
        cmd.arg("-c")
            .arg(command)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .current_dir(&run_dir);
        for (k, v) in &self.envs {
            cmd.env(k, v);
        }
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        cmd.kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            error::guide(
                cx.lang(),
                "启动 bash 执行命令时失败",
                &error::with_detail(cx.lang(), "无法启动 bash 进程", e),
                "检查系统是否提供 bash 可执行文件与执行权限后重试",
            )
        })?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // 子进程是否已退出：读取侧据此收尾，不必等管道 EOF。
        let exited = Arc::new(AtomicBool::new(false));
        // 超时置位：读取侧与等待侧看到它立即收尾，已读到的输出保留。
        let stop = Arc::new(AtomicBool::new(false));

        // 边读边计数：超过上限的字节直接丢弃，绝不把整段输出留在内存里。
        // 三条流并行推进，且都不依赖「管道 EOF」与「SIGCHLD 事件投递」这两个外部信号：
        // 读取靠短超时轮询检查退出标志，等待靠 try_wait 轮询。
        let fut = {
            let exited = exited.clone();
            let stop = stop.clone();
            async move {
                tokio::join!(
                    read_capped(stdout, &exited, &stop),
                    read_capped(stderr, &exited, &stop),
                    wait_poll(&mut child, &exited, &stop)
                )
            }
        };
        tokio::pin!(fut);
        let sleep = tokio::time::sleep(timeout);
        tokio::pin!(sleep);

        let selected = tokio::select! {
            _ = cx.cancelled() => {
                kill_group(pid).await;
                return Err(error::cancelled(cx.lang(), "bash").into());
            }
            r = &mut fut => Some(r),
            _ = &mut sleep => None,
        };

        let (stdout, stderr, status) = match selected {
            Some((out, err, status)) => {
                let status = status.map_err(|e| {
                    error::guide(
                        cx.lang(),
                        "等待 bash 进程结束时失败",
                        &error::with_detail(cx.lang(), "进程等待出错", e),
                        "重新执行命令；若持续失败，改用其他方式完成并告知用户",
                    )
                })?;
                (out, err, Some(status))
            }
            None => {
                // 超时：置位标志并击杀进程组，再给读取侧一个宽限窗口取回已产生输出。
                stop.store(true, Ordering::Relaxed);
                kill_group(pid).await;
                match tokio::time::timeout(Duration::from_millis(500), &mut fut).await {
                    Ok((out, err, _)) => (out, err, None),
                    Err(_) => ((Vec::new(), 0), (Vec::new(), 0), None),
                }
            }
        };

        let (text, _dropped) = merge_output(stdout, stderr, cx.lang());
        if status.is_none() {
            return timeout_outcome(cx.lang(), text, timeout.as_secs());
        }
        let status: ExitStatus = status.expect("非超时路径一定有退出状态");
        if status.success() {
            Ok(ToolResult::text(text))
        } else {
            // 失败时同样把输出带回模型：编译错误、权限拒绝、路径不存在的原因都在这里，
            // 只给退出码会让模型只能盲猜重试。首行 `命令退出码 <code>` 冻结。
            let code = status.code().unwrap_or(-1);
            Err(error::command_failed(cx.lang(), code, &text).into())
        }
    }
}

/// 超时收尾：已经产生的输出带回并标注不完整；一点输出都没有时给引导错误，
/// 让模型自己决定拆小命令还是调大上限。
fn timeout_outcome(lang: Lang, text: String, secs: u64) -> Result<ToolResult, BoxError> {
    if text.trim().is_empty() {
        return Err(error::command_timeout(lang, secs).into());
    }
    Ok(ToolResult::text(
        pick(
            lang,
            &format!("{text}\n[已超时：超过 {secs} 秒被终止，输出可能不完整]"),
            &format!("{text}\n[Timed out: killed after {secs} s, output may be incomplete]"),
        )
        .to_string(),
    ))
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
    stop: &AtomicBool,
) -> std::io::Result<ExitStatus> {
    let mut delay = Duration::from_millis(5);
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "命令超时被终止",
            ));
        }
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
/// 收尾条件有四个，任一满足即停：管道 EOF、读错误、`exited` 置位后超过 [`DRAIN_GRACE`]、
/// 超时置位（`stop`）——超时时已读到的部分照常返回。
async fn read_capped<R>(reader: Option<R>, exited: &AtomicBool, stop: &AtomicBool) -> (Vec<u8>, u64)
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
        if stop.load(Ordering::Relaxed) {
            break;
        }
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
fn merge_output(stdout: (Vec<u8>, u64), stderr: (Vec<u8>, u64), lang: Lang) -> (String, u64) {
    let (mut buf, out_dropped) = stdout;
    let (err_buf, err_dropped) = stderr;
    buf.extend_from_slice(&err_buf);
    let mut dropped = out_dropped + err_dropped;
    if buf.len() > BASH_OUTPUT_LIMIT {
        dropped += (buf.len() - BASH_OUTPUT_LIMIT) as u64;
        buf.truncate(BASH_OUTPUT_LIMIT);
    }
    (render_output(&buf, dropped, lang), dropped)
}

fn render_output(buf: &[u8], dropped: u64, lang: Lang) -> String {
    let kept = String::from_utf8_lossy(buf);
    if dropped == 0 {
        kept.into_owned()
    } else {
        match lang {
            Lang::Zh => format!(
                "{kept}\n[输出超过 {BASH_OUTPUT_LIMIT} 字节上限，已截断，丢弃 {dropped} 字节]"
            ),
            Lang::En => format!(
                "{kept}\n[output exceeded the {BASH_OUTPUT_LIMIT}-byte limit and was truncated; dropped {dropped} {}]",
                en_plural(dropped, "byte", "bytes")
            ),
        }
    }
}

/// 击杀整个进程组，直到组内不再有存活进程或达到重试上限。
///
/// `spawn()` 返回时子进程的 `setpgid(0, 0)` 可能尚未完成，单次 `kill(-pid, SIGKILL)`
/// 会撞上 ESRCH 竞态并漏掉之后派生的孙进程；这里用有限次补杀消除该窗口。
async fn kill_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        let pgid = -(pid as i32);
        for _ in 0..5 {
            unsafe {
                libc::kill(pgid, libc::SIGKILL);
            }
            // kill(pgid, 0) 为 0 表示进程组仍存在；ESRCH 表示已清空。
            if unsafe { libc::kill(pgid, 0) } != 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        unsafe {
            libc::kill(pgid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::context::{Cancel, Extensions};
    use crate::runtime::RunId;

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
            Lang::Zh,
        )
    }

    async fn run(bash: &Bash, command: &str) -> Result<String, String> {
        let args = json!({ "command": command });
        match bash.execute(&cx(), args).await {
            Ok(out) => {
                assert!(out.request.is_none(), "bash 不应要求外部输入");
                Ok(out.text)
            }
            Err(e) => Err(e.to_string()),
        }
    }

    #[test]
    fn metadata_matches_design() {
        let bash = Bash::new();
        assert_eq!(bash.name(), "bash");
        assert_eq!(
            bash.description(Lang::Zh),
            DESC_ZH,
            "默认 description 应与常量一致"
        );
        assert!(
            bash.description(Lang::Zh).chars().count() <= 1200,
            "description 预算 ≤1200"
        );
        let schema = bash.parameters(Lang::Zh);
        assert_eq!(schema["properties"]["command"]["type"], "string");
        for key in ["timeout", "working_dir", "justification", "prefix_rule"] {
            assert!(
                schema["properties"][key].is_object(),
                "schema 应声明 {key}: {schema}"
            );
        }
        assert_eq!(schema["required"], json!(["command"]));
        assert_eq!(DEFAULT_BASH_TIMEOUT, Duration::from_secs(120));
        assert_eq!(BASH_MAX_TIMEOUT, Duration::from_secs(300));
        assert!(!bash.supports_parallel(), "bash 有副作用，必须串行");
    }

    #[test]
    fn with_description_and_env_builders() {
        let bash = Bash::new()
            .with_description(DESC_MINIMAL_ZH)
            .with_env([("RATOM_TEST_ENV", "v1")]);
        assert_eq!(bash.description(Lang::Zh), DESC_MINIMAL_ZH);
        assert_eq!(bash.envs.len(), 1);
    }

    #[tokio::test]
    async fn env_is_injected_and_inherits_process_env() {
        let bash = Bash::new()
            .with_env([("RATOM_TEST_ENV", "v1")])
            .timeout(Duration::from_secs(15));
        let out = run(&bash, "echo \"$RATOM_TEST_ENV\"").await.unwrap();
        assert!(out.contains("v1"), "应注入环境变量: {out:?}");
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
    async fn per_call_working_dir_overrides_constructor() {
        let base = std::env::temp_dir().join(format!("ratom-bash-wd-{}", std::process::id()));
        let sub = base.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let bash = Bash::new().work_dir(&base).timeout(Duration::from_secs(15));
        let args = json!({"command": "pwd", "working_dir": "sub"});
        let out = bash.execute(&cx(), args).await.unwrap().text;
        assert_eq!(
            std::fs::canonicalize(out.trim()).unwrap(),
            std::fs::canonicalize(&sub).unwrap(),
            "per-call working_dir 应覆盖构造器"
        );
        // 越界 working_dir：无策略 → 引导错误
        let err = bash
            .execute(&cx(), json!({"command": "pwd", "working_dir": ".."}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("未注入 PermissionPolicy"), "得到 {err}");
        // 不存在的目录
        let err = bash
            .execute(&cx(), json!({"command": "pwd", "working_dir": "nope"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(error::is_guided(&err), "得到 {err}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn per_call_timeout_overrides_constructor_and_rejects_invalid() {
        let bash = Bash::new().timeout(Duration::from_secs(30));
        let start = Instant::now();
        let err = bash
            .execute(&cx(), json!({"command": "sleep 30", "timeout": 0.3}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "per-call timeout 应生效"
        );
        assert!(err.contains("超时"), "得到 {err}");
        assert!(error::is_guided(&err), "超时应给引导: {err}");

        for bad in [json!(0), json!(-1), json!(301)] {
            let err = bash
                .execute(&cx(), json!({"command": "echo hi", "timeout": bad}))
                .await
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("timeout 必须是大于 0 且不超过 300 秒"),
                "得到 {err}"
            );
            assert!(error::is_guided(&err));
        }
    }

    #[test]
    fn timeout_outcome_branches() {
        // 纯函数：超时收尾的两条分支不依赖子进程调度，断言 100% 确定。
        let ok = timeout_outcome(Lang::Zh, "partial-line\n".to_string(), 2).unwrap();
        assert_eq!(
            ok.text,
            "partial-line\n\n[已超时：超过 2 秒被终止，输出可能不完整]"
        );
        let err = timeout_outcome(Lang::Zh, "  \n\t ".to_string(), 2)
            .unwrap_err()
            .to_string();
        assert!(err.contains("超过 2 秒未完成"), "得到 {err}");
        assert!(err.contains("没有产生任何输出"), "得到 {err}");
        assert!(error::is_guided(&err), "无输出超时应给引导: {err}");
    }

    #[tokio::test]
    async fn timeout_with_partial_output_returns_done_with_marker() {
        // 端到端只校验「真实链路把已读到的输出带回来」。超时给到 2 秒：整套测试
        // 并发跑满时，进程启动 + 首次 read 可能被推迟到数百毫秒，余量吸收这段延迟，
        // 不靠它断言任何耗时上限；两条收尾分支的确定性断言在 timeout_outcome_branches。
        let bash = Bash::new().timeout(Duration::from_millis(2000));
        let out = bash
            .execute(&cx(), json!({"command": "echo before-timeout; sleep 30"}))
            .await
            .unwrap()
            .text;
        assert!(out.contains("before-timeout"), "应保留已产生输出: {out}");
        assert!(
            out.contains("[已超时：超过 2 秒被终止，输出可能不完整]"),
            "得到 {out}"
        );
    }

    #[tokio::test]
    async fn read_capped_keeps_limit_and_counts_dropped() {
        // 512 KiB（2 倍上限）：读取必须边读边丢，不能先整段进内存再截断。
        let payload = vec![b'a'; 512 * 1024];
        let stop = AtomicBool::new(false);
        let (kept, dropped) = read_capped(Some(&payload[..]), &live(), &stop).await;
        assert_eq!(kept.len(), BASH_OUTPUT_LIMIT, "保留量应恰为上限");
        assert_eq!(
            dropped,
            (512 * 1024 - BASH_OUTPUT_LIMIT) as u64,
            "丢弃量应覆盖超出上限的全部字节"
        );
        let (text, dropped) = merge_output((kept, dropped), (Vec::new(), 0), Lang::Zh);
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
        let stop = AtomicBool::new(false);
        let (kept, dropped) = read_capped::<&[u8]>(None, &live(), &stop).await;
        assert!(kept.is_empty() && dropped == 0);

        let (kept, dropped) = read_capped(Some(&b"hello"[..]), &live(), &stop).await;
        assert_eq!(kept, b"hello");
        assert_eq!(dropped, 0, "未超上限时不得计入丢弃");
    }

    #[tokio::test]
    async fn read_capped_stops_on_stop_flag_with_partial_data() {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            flag.store(true, Ordering::Relaxed);
        });
        let start = Instant::now();
        let (kept, _dropped) = read_capped(Some(NoEof { left: 100 }), &live(), &stop).await;
        assert_eq!(kept.len(), 100, "超时置位前到达的数据必须保留");
        assert!(start.elapsed() < Duration::from_secs(2), "置位后应尽快收尾");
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
        let stop = AtomicBool::new(false);
        let start = Instant::now();
        let (kept, _dropped) = read_capped(Some(NoEof { left: 100 }), &exited, &stop).await;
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
        let stop = AtomicBool::new(false);
        let start = Instant::now();
        let status = wait_poll(&mut child, &exited, &stop)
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
        assert!(err.contains("下一步我应该"), "超时应给引导，得到 {err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_process_group() {
        let start = Instant::now();
        let pid_file =
            std::env::temp_dir().join(format!("ratom-bash-kill-group-{}.pid", std::process::id()));
        let _ = std::fs::remove_file(&pid_file);
        let cmd = format!("sleep 60 & echo $! > '{}'; wait", pid_file.display());
        // 超时给到 2 秒：全套测试并发跑满时 shell 启动 + 派生后台进程可能被推迟数百毫秒，
        // 余量只用来吸收这段延迟，断言的是「超时后整组被杀」，不是耗时上限。
        let bash = Bash::new().timeout(Duration::from_millis(2000));
        let err = run(&bash, &cmd).await.unwrap_err();
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "超时应约 2s 内返回，实际 {:?}",
            start.elapsed()
        );
        assert!(err.contains("超时"), "超时命令应返回超时错误，得到 {err}");

        // 只检查本次调用派生的具体后台进程，不依赖全局 pgrep（避免其它进程的同名命令误判）。
        let raw = std::fs::read_to_string(&pid_file).unwrap_or_default();
        let _ = std::fs::remove_file(&pid_file);
        let pid: i32 = raw.trim().parse().expect("应记录后台子进程 PID");
        tokio::time::sleep(Duration::from_millis(50)).await;
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        if alive {
            // 断言失败前先清理，避免残留进程污染后续测试。
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert!(!alive, "子进程树应被整组击杀，后台进程 {pid} 仍存活");
    }

    #[tokio::test]
    async fn cancel_token_kills_running_command() {
        let cancel = Cancel::new();
        let cx = RunCx::new(
            cancel.clone(),
            Extensions::new(),
            RunId::from("rt-test"),
            Lang::Zh,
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
        assert!(
            err.contains("收到取消信号"),
            "取消应返回取消引导，得到 {err}"
        );
        assert!(err.contains("下一步我应该"), "得到 {err}");
    }

    #[tokio::test]
    async fn pre_cancelled_token_returns_cancelled_without_running() {
        let cancel = Cancel::new();
        cancel.cancel();
        let cx = RunCx::new(cancel, Extensions::new(), RunId::from("rt-test"), Lang::Zh);
        let marker =
            std::env::temp_dir().join(format!("ratom-bash-precancel-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let command = format!("touch {}", marker.display());
        let err = Bash::new()
            .execute(&cx, json!({"command": command}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with("我执行 bash 时收到取消信号，已停止。"),
            "得到 {err}"
        );
        assert!(!marker.exists(), "已取消时不得真正执行命令");
    }

    #[tokio::test]
    async fn non_zero_exit_code_is_guided_and_keeps_frozen_first_line() {
        let err = run(&Bash::new(), "exit 7").await.unwrap_err();
        assert!(err.starts_with("命令退出码 7\n"), "首行冻结，得到 {err:?}");
        assert!(err.contains("命令以非零状态退出且没有输出"), "得到 {err}");
        assert!(err.contains("下一步我应该："), "得到 {err}");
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
        assert!(
            err.contains("原因：命令以非零状态退出（退出码 3）。"),
            "得到 {err:?}"
        );
        assert!(err.contains("下一步我应该："), "得到 {err:?}");
    }

    #[tokio::test]
    async fn empty_or_missing_command_is_guided() {
        let err = run(&Bash::new(), "  ").await.unwrap_err();
        assert!(
            err.starts_with("我调用 bash 时参数 \"command\" 取值 \"\" 不在允许范围。"),
            "得到 {err}"
        );
        assert!(err.contains("command 不能为空"), "得到 {err}");
        assert!(err.contains("下一步我应该："), "得到 {err}");
        let err = match Bash::new().execute(&cx(), json!({})).await {
            Ok(_) => panic!("缺少 command 参数应报错"),
            Err(e) => e.to_string(),
        };
        assert_eq!(
            err,
            "我调用 bash 时缺少参数 \"command\"。\n下一步我应该：按工具参数说明补齐 command 后重新调用。"
        );
    }

    #[test]
    fn render_output_marks_dropped_bytes() {
        let buf = vec![b'a'; BASH_OUTPUT_LIMIT];
        let out = render_output(&buf, 10, Lang::Zh);
        assert!(out.contains("丢弃 10 字节"));
        let short = render_output(b"hello", 0, Lang::Zh);
        assert_eq!(short, "hello");
    }

    #[test]
    fn merge_output_keeps_total_within_limit() {
        let half = BASH_OUTPUT_LIMIT / 2;
        let (text, dropped) =
            merge_output((vec![b'a'; half], 0), (vec![b'b'; half + 100], 0), Lang::Zh);
        assert_eq!(dropped, 100, "合并后超出的部分应计入丢弃");
        assert!(text.len() <= BASH_OUTPUT_LIMIT + 200);
        assert!(text.contains("丢弃 100 字节"));
    }

    #[tokio::test]
    async fn accepts_six_key_styles_and_guides_unknown_param() {
        let tool = Bash::new();
        for key in ["Command", "command", "COMMAND"] {
            let out = tool
                .execute(&cx(), json!({key: "printf ok"}))
                .await
                .unwrap();
            assert!(out.text.contains("ok"), "key={key}");
        }
        let out = tool
            .execute(&cx(), json!({"Command": "printf ok", "WorkingDir": "."}))
            .await
            .unwrap();
        assert!(out.text.contains("ok"));
        let err = tool
            .execute(&cx(), json!({"Comand": "printf ok"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("command") && err.contains("下一步我应该"),
            "{err}"
        );
    }
}
