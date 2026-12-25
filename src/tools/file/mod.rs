//! 文件类工具（`ls` `read` `grep` `glob` `write` `edit`）的共同底座。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::context::RunCx;
use crate::error::BoxError;
use crate::input::ExternalInputRequest;

use super::error;
use super::path::{self, WorkDir};
use super::state::{ApprovalDecision, FileState, PermissionPolicy};
use crate::lang::{Lang, pick};

mod edit;
mod glob;
mod grep;
mod image;
mod ls;
mod read;
mod write;

pub use edit::EditTool;
pub use glob::GlobTool;
pub use grep::GrepTool;
pub use ls::LsTool;
pub use read::ReadTool;
pub use write::WriteTool;

/// 解析工具参数：先按 schema 做全层级命名法归一化与未知键引导，再反序列化；
/// 缺必填字段给 `missing_param`，其余给 `invalid_args`（含截断后的 serde 原因）。
pub(super) fn parse_args<T: DeserializeOwned>(
    lang: Lang,
    tool: &str,
    schema: &Value,
    args: &Value,
) -> Result<T, String> {
    let aliases: &[(&str, &str)] = match tool {
        "read" | "write" | "edit" => &[("path", "file_path")],
        _ => &[],
    };
    let args = super::args::normalize_args_with_aliases(tool, lang, schema, args, aliases)?;
    match serde_json::from_value::<T>(args) {
        Ok(v) => Ok(v),
        Err(e) => {
            let msg = e.to_string();
            if let Some(field) = msg
                .strip_prefix("missing field `")
                .and_then(|rest| rest.split('`').next())
            {
                return Err(error::missing_param(lang, tool, field));
            }
            Err(error::invalid_args(lang, tool, msg))
        }
    }
}

/// 取宿主注入的读前写状态；未注入返回 `None`（不做校验，直接写）。
pub(super) fn file_state(cx: &RunCx) -> Option<Arc<dyn FileState>> {
    cx.get::<Arc<dyn FileState>>().cloned()
}

/// 取宿主注入的授权策略；未注入返回 `None`。
pub(super) fn permission_policy(cx: &RunCx) -> Option<Arc<dyn PermissionPolicy>> {
    cx.get::<Arc<dyn PermissionPolicy>>().cloned()
}

/// 写类工具解析并授权目标路径的结果。
pub(super) enum WriteTarget {
    /// 可以继续执行（工作目录内，或工作目录外但策略放行）。
    Ready(PathBuf),
    /// 工作目录外且策略要求询问用户：把请求交给内核收尾问人。
    Prompt(ExternalInputRequest),
}

/// 解析写入目标并完成硬拒绝与授权判定（`write` / `edit` 共用）。
pub(super) fn authorize_write(
    cx: &RunCx,
    workdir: &WorkDir,
    input: &str,
    verb: &str,
    tool: &str,
    args: &Value,
) -> Result<WriteTarget, BoxError> {
    let (path, inside) = workdir.resolve_write_target(cx.lang(), input, verb)?;
    if let Some(reason) = path::protected_reason(cx.lang(), workdir.root(), &path) {
        let lang = cx.lang();
        return Err(error::guide(
            lang,
            &match lang {
                Lang::Zh => format!("尝试写入 \"{input}\"，但目标受保护"),
                Lang::En => format!("tried to write \"{input}\", but the target is protected"),
            },
            &match lang {
                Lang::Zh => format!("目标是{reason}，属于硬拒绝范围，批准也无法继续"),
                Lang::En => format!(
                    "the target is a {reason}, which is hard-denied — approval would not help"
                ),
            },
            pick(
                lang,
                "批准也无法继续；请换一个普通文件路径，或告知用户该文件受保护",
                "approval would not help; pick an ordinary file path, or tell the user this file is protected",
            ),
        )
        .into());
    }
    if inside {
        return Ok(WriteTarget::Ready(path));
    }
    let Some(policy) = permission_policy(cx) else {
        let lang = cx.lang();
        return Err(error::guide(
            lang,
            &match lang {
                Lang::Zh => format!(
                    "尝试写入工作目录外的 \"{input}\"，但宿主未注入 PermissionPolicy"
                ),
                Lang::En => format!(
                    "tried to write \"{input}\" outside the working directory, but the host injected no PermissionPolicy"
                ),
            },
            pick(
                lang,
                "越界写入需要宿主策略放行，当前没有可用的授权策略",
                "writing outside needs a host policy, and none is available",
            ),
            pick(
                lang,
                "只写工作目录内的路径；或由宿主注入 PermissionPolicy 后重试",
                "write only inside the working directory, or retry after the host injects a PermissionPolicy",
            ),
        )
        .into());
    };
    match policy.decide(tool, args) {
        ApprovalDecision::Allow => Ok(WriteTarget::Ready(path)),
        ApprovalDecision::Prompt => Ok(WriteTarget::Prompt(ExternalInputRequest::new(
            tool,
            args.clone(),
            json!({
                "path": path.display().to_string(),
                "reason": pick(cx.lang(), "目标在工作目录之外", "the target is outside the working directory"),
                "recoverable": true,
            }),
        ))),
        ApprovalDecision::Forbid(reason) => {
            let lang = cx.lang();
            Err(error::guide(
                lang,
                &match lang {
                    Lang::Zh => format!("尝试写入工作目录外的 \"{input}\"，但宿主策略拒绝"),
                    Lang::En => format!(
                        "tried to write \"{input}\" outside the working directory, but the host policy refused"
                    ),
                },
                &match lang {
                    Lang::Zh => format!("宿主策略禁止该操作：{reason}（批准也无法继续）"),
                    Lang::En => format!(
                        "the host policy forbids this operation: {reason} (approval would not help)"
                    ),
                },
                pick(
                    lang,
                    "不要重试同一操作；改用工作目录内的路径，或告知用户该路径被策略禁止",
                    "do not retry the same operation; use a path inside the working directory, or tell the user this path is forbidden by policy",
                ),
            )
            .into())
        }
    }
}

/// 展示用路径：工作目录内显示相对路径，否则显示绝对路径。
pub(super) fn display_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.display().to_string())
}

/// 把 `SystemTime` 格式化为 UTC 的 `YYYY-MM-DD HH:MM`（不引入时间库）。
pub(super) fn format_time(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60
    )
}

/// 天数（1970-01-01 起）转公历日期（Howard Hinnant 算法）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

/// 文件行数（空文件 0 行；`a\nb\n` 记 2 行）。
pub(super) fn line_count(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.lines().count()
    }
}

/// 同目录临时文件 + `rename` 原子写入，避免写一半留半截文件。
pub(super) fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(".{name}.ratom-tmp-{}-{nanos}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// 文件的 `(mtime, 内容哈希)`；读不到内容时返回 `None`。
pub(super) fn file_fingerprint(path: &Path) -> Option<(SystemTime, u64, Vec<u8>)> {
    let bytes = std::fs::read(path).ok()?;
    let mtime = std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .unwrap_or(UNIX_EPOCH);
    let hash = super::hash::fnv1a64(&bytes);
    Some((mtime, hash, bytes))
}

/// 读前写校验：返回 `Ok(())` 可继续写入；`NotRead` / `Stale` 返回引导错误。
///
/// `Fresh` 时先刷新 mtime 记录（哈希相同说明只是 touched，内容未变）。
pub(super) fn check_stale_before_write(
    cx: &RunCx,
    path: &Path,
    display: &str,
    tool: &str,
) -> Result<(), BoxError> {
    let Some(state) = file_state(cx) else {
        return Ok(());
    };
    let Some((mtime, hash, _)) = file_fingerprint(path) else {
        return Ok(());
    };
    match state.check_stale(path, mtime, hash) {
        super::state::StaleCheck::Fresh => {
            state.record_stale(path, mtime, hash);
            Ok(())
        }
        super::state::StaleCheck::NotRead => {
            let lang = cx.lang();
            Err(error::guide(
                lang,
                &match lang {
                    Lang::Zh => format!("尝试{tool} \"{display}\"，但当前会话没有它的读取记录"),
                    Lang::En => format!(
                        "tried to {tool} \"{display}\", but this session has no read record for it"
                    ),
                },
                pick(
                    lang,
                    "读前写校验未通过：注入的 FileState 中没有该路径的 read 记录",
                    "the read-before-write check failed: the injected FileState holds no read record for this path",
                ),
                pick(
                    lang,
                    "先用 read 读取该文件确认内容后再写入（新建文件请换一个不存在的路径）",
                    "read the file first to confirm its content, then write (for a new file use a path that does not exist)",
                ),
            )
            .into())
        }
        super::state::StaleCheck::Stale => {
            let lang = cx.lang();
            Err(error::guide(
                lang,
                &match lang {
                    Lang::Zh => format!("尝试{tool} \"{display}\"，但文件在读取后已被修改"),
                    Lang::En => format!(
                        "tried to {tool} \"{display}\", but the file changed after it was read"
                    ),
                },
                pick(
                    lang,
                    "文件当前的 mtime 与内容哈希都和 read 时不同，说明内容已变化",
                    "both the mtime and the content hash differ from the read, so the content changed",
                ),
                pick(
                    lang,
                    "重新 read 该文件确认最新内容后再写入",
                    "read the file again to confirm the latest content, then write",
                ),
            )
            .into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn format_time_formats_utc() {
        let t = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        // 2023-11-14 22:13:20 UTC
        assert_eq!(format_time(t), "2023-11-14 22:13");
        assert_eq!(format_time(UNIX_EPOCH), "1970-01-01 00:00");
    }

    #[test]
    fn line_count_handles_trailing_newline_and_empty() {
        assert_eq!(line_count(""), 0);
        assert_eq!(line_count("a"), 1);
        assert_eq!(line_count("a\nb"), 2);
        assert_eq!(line_count("a\nb\n"), 2);
    }

    #[test]
    fn parse_args_reports_missing_field_as_missing_param() {
        #[derive(Debug, serde::Deserialize)]
        struct Args {
            #[allow(dead_code)]
            file_path: String,
        }
        let schema = json!({"type": "object", "properties": {"file_path": {"type": "string"}}});
        let err = parse_args::<Args>(Lang::Zh, "read", &schema, &json!({})).unwrap_err();
        assert!(
            err.starts_with("我调用 read 时缺少参数 \"file_path\"。"),
            "得到 {err}"
        );
        assert!(err.contains("下一步我应该："));
    }

    #[test]
    fn parse_args_reports_type_error_as_invalid_args() {
        #[derive(Debug, serde::Deserialize)]
        struct Args {
            #[allow(dead_code)]
            file_path: String,
        }
        let schema = json!({"type": "object", "properties": {"file_path": {"type": "string"}}});
        let err =
            parse_args::<Args>(Lang::Zh, "read", &schema, &json!({"file_path": 42})).unwrap_err();
        assert!(err.contains("我调用 read 时参数无法解析。"), "得到 {err}");
        assert!(err.contains("原因："));
        assert!(err.contains("下一步我应该："));
    }

    #[test]
    fn atomic_write_replaces_content() {
        let dir = std::env::temp_dir().join(format!("ratom-atomic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, "old").unwrap();
        atomic_write(&file, b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
