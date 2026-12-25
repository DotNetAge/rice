//! 柔性异常处理：统一的错误引导文本构造器（跨平台，不随 `tools` feature 门控）。
//!
//! 工具在任何非正常路径（异常返回、超限、资源缺失、部分完成）上，不得只返回错误事实，
//! 必须返回「动作 / 原因 / 下一步」三段式引导，由内核以 `工具执行失败: <文本>` 反喂模型。
//! 所有 `Err` 文本都经这里构造，禁止各工具自拼文案。

use std::fmt::Display;
use std::io::ErrorKind;
use std::path::Path;

/// `bash` per-call `timeout` 的上限（秒）。回执里的「上限 N」从它取值。
pub const BASH_MAX_TIMEOUT_SECS: u64 = 300;

/// 统一引导格式：动作 / 原因 / 下一步。
///
/// 最终模型看到的是 `工具执行失败: ` + 本函数返回值（前缀由内核添加，工具不得重复）。
pub fn guide(action: &str, cause: &str, next: &str) -> String {
    format!(
        "我{}。\n原因：{}。\n下一步我应该：{}",
        strip_end(action),
        strip_end(cause),
        sentence(next)
    )
}

/// 原因即错误本身（缺参、解析失败、取值非法）时省掉原因行，避免同义反复。
pub fn guide_short(action: &str, next: &str) -> String {
    format!(
        "我{}。\n下一步我应该：{}",
        strip_end(action),
        sentence(next)
    )
}

/// 是否已经是引导格式（R3：不得二次包装）。
pub fn is_guided(s: &str) -> bool {
    s.contains("下一步我应该")
}

/// 把底层错误截断到 120 字符后附在原因末尾（R4：底层错误只作补充）。
pub fn with_detail(cause: &str, err: impl Display) -> String {
    let detail = truncate_detail(&err.to_string(), 120);
    if detail.is_empty() {
        strip_end(cause).to_string()
    } else {
        format!("{}（{detail}）", strip_end(cause))
    }
}

/// 缺必填参数（原因可省）。
pub fn missing_param(tool: &str, name: &str) -> String {
    guide_short(
        &format!("调用 {tool} 时缺少参数 \"{name}\""),
        &format!("按工具参数说明补齐 {name} 后重新调用"),
    )
}

/// 参数解析失败（保留截断后的 serde 原因，作为模型修正参数的唯一线索）。
pub fn invalid_args(tool: &str, err: impl Display) -> String {
    let raw = err.to_string();
    if is_guided(&raw) {
        return raw;
    }
    guide(
        &format!("调用 {tool} 时参数无法解析"),
        &truncate_detail(&raw, 120),
        "对照工具参数说明检查类型与字段名后重新调用",
    )
}

/// 取值非法（原因可省，`hint` 即原因）。
pub fn invalid_value(tool: &str, name: &str, got: &str, hint: &str) -> String {
    guide_short(
        &format!("调用 {tool} 时参数 \"{name}\" 取值 {got} 不在允许范围"),
        hint,
    )
}

/// 参数名归一化后仍无匹配：给出最接近的合法参数名（最多 3 个），无候选时列出合法参数名。
pub fn unknown_param(tool: &str, got: &str, suggestions: &[String]) -> String {
    if suggestions.is_empty() {
        guide(
            &format!("调用 {tool} 时参数 \"{got}\" 不在允许范围"),
            "该工具没有这个参数（可能拼写有误）",
            "对照工具参数说明使用合法参数名后重新调用",
        )
    } else {
        let names: Vec<String> = suggestions.iter().map(|s| format!("\"{s}\"")).collect();
        guide(
            &format!("调用 {tool} 时参数 \"{got}\" 不在允许范围"),
            "该工具没有这个参数（可能拼写有误）",
            &format!("将 \"{got}\" 改为 {} 后重新调用", names.join(" 或 ")),
        )
    }
}

/// 同一对象里多个参数名归一化到同一个规范名：不静默覆盖。
pub fn duplicate_param(tool: &str, canonical: &str, kept: &str, ignored: &str) -> String {
    guide(
        &format!("调用 {tool} 时参数 \"{kept}\" 与 \"{ignored}\" 指向同一个参数 \"{canonical}\""),
        "多个写法的参数名归一化后冲突，无法判断该采用哪一个",
        &format!("只保留 \"{canonical}\" 一个参数后重新调用"),
    )
}

/// 资源不存在（`kind` 如「技能」「子任务」）。
pub fn not_found(kind: &str, id: &str, hint: &str) -> String {
    guide(
        &format!("尝试访问{kind} \"{id}\"，但它不存在"),
        &format!("该{kind}在当前可访问范围内不存在（标识可能写错，或已被移除）"),
        hint,
    )
}

/// 文件 IO 分类（权限 / 不存在 / 已存在 / 非法）；不存在时附同目录相似路径建议（R7）。
pub fn file_error(verb: &str, path: &Path, err: &std::io::Error) -> String {
    let display = path.display();
    let next: String;
    let cause: String;
    match err.kind() {
        ErrorKind::NotFound => {
            cause = with_detail(
                "目标路径在文件系统中不存在（ENOENT），可能是路径拼写或相对基准有误",
                err,
            );
            next = format!("使用 glob 或 ls 工具定位正确路径后再{verb}");
        }
        ErrorKind::PermissionDenied => {
            cause = with_detail("没有访问该路径的权限（EACCES/EPERM）", err);
            next = "检查文件权限或换用可访问的路径；若为宿主策略限制，请告知用户".to_string();
        }
        ErrorKind::AlreadyExists => {
            cause = with_detail("目标路径已存在", err);
            next = "换一个路径，或先 read 已有文件再用 edit/write 覆盖".to_string();
        }
        ErrorKind::InvalidInput | ErrorKind::InvalidData => {
            cause = with_detail("路径或内容不合法", err);
            next = "检查路径拼写与字符（空路径、非法片段）后重新调用".to_string();
        }
        _ => {
            cause = with_detail("文件系统返回了未预期的错误", err);
            next = "检查路径是否可访问后重试；若持续失败，把错误信息告知用户".to_string();
        }
    }
    let mut out = guide(
        &format!("{verb} \"{display}\" 时遇到文件系统错误"),
        &cause,
        &next,
    );
    if err.kind() == ErrorKind::NotFound {
        let suggestions = similar_paths(path);
        if !suggestions.is_empty() {
            out.push_str(&format!(
                "\n您是不是要找以下其中一个? {}",
                suggestions.join(", ")
            ));
        }
    }
    out
}

/// 文件超预读上限。
pub fn too_large(path: &Path, size: u64, limit: usize) -> String {
    guide(
        &format!(
            "尝试读取 \"{}\"，但文件大小 {size} 字节超过上限 {limit} 字节",
            path.display()
        ),
        "单文件超过预读上限，无法整体读入",
        "用 grep 定位需要的片段，或用 bash（如 head/sed）查看局部；也可以由宿主调高 with_limits 的 max_read_bytes",
    )
}

/// 输出超单次预算。
pub fn output_budget(range: &str, chars: usize, max: usize, total: usize) -> String {
    guide(
        &format!(
            "读取的范围 {range} 输出 {chars} 字符，超过单次上限 {max} 字符（该范围共 {total} 行）"
        ),
        "输出超过单次返回预算",
        "用 offset/limit 缩小范围（如 offset=1 limit=200）后重试",
    )
}

/// 宿主未注入必需依赖。
pub fn missing_context(tool: &str, what: &str) -> String {
    guide(
        &format!("调用 {tool} 时缺少宿主注入的 {what}"),
        "这是宿主装配问题，工具本身无法继续",
        &format!("不要重试；告知用户检查宿主装配（注入 {what}）"),
    )
}

/// 运行被取消。
pub fn cancelled(tool: &str) -> String {
    guide(
        &format!("执行 {tool} 时收到取消信号，已停止"),
        "运行被取消",
        "不要重试；等待用户下一步指示",
    )
}

/// `bash` 非零退出：首行 `命令退出码 <code>` 冻结，其后保留完整输出（R8），再接原因与下一步。
pub fn command_failed(code: i32, output: &str) -> String {
    let output = output.trim_end();
    let next =
        "根据上面的输出定位并修正问题后再执行；如果输出显示缺少依赖或权限，先补齐依赖或调整权限";
    if output.is_empty() {
        format!(
            "命令退出码 {code}\n原因：命令以非零状态退出且没有输出（退出码 {code}）。\n下一步我应该：{next}。"
        )
    } else {
        format!(
            "命令退出码 {code}\n{output}\n原因：命令以非零状态退出（退出码 {code}）。\n下一步我应该：{next}。"
        )
    }
}

/// `bash` 超时且无任何输出（有部分输出时走 `Done` + 标记，见 `bash.rs`）。
pub fn command_timeout(seconds: u64) -> String {
    guide(
        &format!("执行 bash 命令时超时，超过 {seconds} 秒未完成，已终止进程组"),
        "命令在超时上限内没有产生任何输出",
        &format!("把命令拆成更小的步骤，或调大 timeout（上限 {BASH_MAX_TIMEOUT_SECS} 秒）后重试"),
    )
}

/// 把文本截断到 `max` 字符（超出时末尾用 `…` 占位），不切断 UTF-8。
fn truncate_detail(s: &str, max: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn strip_end(s: &str) -> &str {
    s.trim_end()
        .trim_end_matches(['。', '.', '；', ';', '，', ','])
        .trim_end()
}

fn sentence(s: &str) -> String {
    let t = s.trim_end();
    if t.is_empty() || t.ends_with(['。', '？', '！', '.', '?', '!']) {
        t.to_string()
    } else {
        format!("{t}。")
    }
}

/// 同目录相似路径建议（最多 3 个，按编辑距离升序）。
fn similar_paths(path: &Path) -> Vec<String> {
    let Some(target) = path.file_name().and_then(|n| n.to_str()) else {
        return Vec::new();
    };
    let parent = path.parent().unwrap_or(Path::new(""));
    let dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let lower_target = target.to_lowercase();
    let threshold = (target.chars().count() / 3).clamp(1, 3);
    let mut scored: Vec<(usize, String)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name == target {
            continue;
        }
        let lower_name = name.to_lowercase();
        let dist = edit_distance(&lower_target, &lower_name);
        let similar = lower_name.contains(&lower_target)
            || lower_target.contains(&lower_name)
            || dist <= threshold;
        if similar {
            scored.push((dist, entry.path().display().to_string()));
        }
    }
    scored.sort();
    scored.truncate(3);
    scored.into_iter().map(|(_, p)| p).collect()
}

pub(crate) fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn guide_has_three_parts() {
        let s = guide("尝试读取文件 \"/x\"", "路径不存在", "用 ls 定位");
        assert_eq!(
            s,
            "我尝试读取文件 \"/x\"。\n原因：路径不存在。\n下一步我应该：用 ls 定位。"
        );
        assert!(is_guided(&s));
    }

    #[test]
    fn guide_does_not_double_periods() {
        let s = guide("做了某事。", "因为某原因。", "下一步做某事。");
        assert_eq!(
            s,
            "我做了某事。\n原因：因为某原因。\n下一步我应该：下一步做某事。"
        );
    }

    #[test]
    fn guide_short_omits_cause() {
        let s = missing_param("read", "file_path");
        assert_eq!(
            s,
            "我调用 read 时缺少参数 \"file_path\"。\n下一步我应该：按工具参数说明补齐 file_path 后重新调用。"
        );
    }

    #[test]
    fn with_detail_truncates_to_120_chars() {
        let long = "x".repeat(500);
        let s = with_detail("底层失败", &long);
        let detail = s.split('（').nth(1).unwrap().trim_end_matches('）');
        assert!(detail.chars().count() <= 120, "底层错误应截断到 120 字符");
        assert!(detail.ends_with('…'));
        assert!(s.starts_with("底层失败（"));
    }

    #[test]
    fn invalid_args_keeps_reason_and_does_not_rewrap_guided() {
        let s = invalid_args("read", "missing field `file_path`");
        assert!(s.contains("我调用 read 时参数无法解析。"));
        assert!(s.contains("原因：missing field `file_path`。"));
        assert!(s.contains("下一步我应该：对照工具参数说明检查类型与字段名后重新调用。"));
        // R3：已是引导格式不二次包装
        let already = cancelled("read");
        assert_eq!(invalid_args("read", already.clone()), already);
    }

    #[test]
    fn invalid_value_uses_short_form() {
        let s = invalid_value("bash", "timeout", "0", "timeout 必须大于 0 且不超过 300 秒");
        assert_eq!(
            s,
            "我调用 bash 时参数 \"timeout\" 取值 0 不在允许范围。\n下一步我应该：timeout 必须大于 0 且不超过 300 秒。"
        );
        assert!(!s.contains("原因："));
    }

    #[test]
    fn file_error_classifies_kinds() {
        let path = PathBuf::from("/nonexistent-ratom-path-xyz/file.txt");
        let not_found = std::io::Error::new(ErrorKind::NotFound, "No such file or directory");
        let s = file_error("读取", &path, &not_found);
        assert!(s.contains("我读取 \"/nonexistent-ratom-path-xyz/file.txt\" 时遇到文件系统错误。"));
        assert!(s.contains("目标路径在文件系统中不存在（ENOENT）"));
        assert!(s.contains("下一步我应该：使用 glob 或 ls 工具定位正确路径后再读取。"));

        let denied = std::io::Error::new(ErrorKind::PermissionDenied, "denied");
        let s = file_error("写入", &path, &denied);
        assert!(s.contains("没有访问该路径的权限（EACCES/EPERM）"));
        assert!(s.contains("下一步我应该："));

        let exists = std::io::Error::new(ErrorKind::AlreadyExists, "exists");
        let s = file_error("写入", &path, &exists);
        assert!(s.contains("目标路径已存在"));
        assert!(s.contains("下一步我应该："));

        let invalid = std::io::Error::new(ErrorKind::InvalidInput, "bad");
        let s = file_error("读取", &path, &invalid);
        assert!(s.contains("路径或内容不合法"));
        assert!(s.contains("下一步我应该："));

        let other = std::io::Error::other("boom");
        let s = file_error("读取", &path, &other);
        assert!(s.contains("文件系统返回了未预期的错误（boom）"));
        assert!(s.contains("下一步我应该："));
    }

    #[test]
    fn file_error_suggests_similar_paths() {
        let dir = std::env::temp_dir().join(format!("ratom-error-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("config.toml");
        std::fs::write(&real, "x").unwrap();
        let missing = dir.join("confg.toml");
        let err = std::io::Error::new(ErrorKind::NotFound, "No such file or directory");
        let s = file_error("读取", &missing, &err);
        assert!(
            s.contains("您是不是要找以下其中一个?"),
            "不存在时应给出相似路径建议: {s}"
        );
        assert!(s.contains("config.toml"), "建议里应包含真实文件: {s}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remaining_templates_are_guided() {
        for s in [
            too_large(Path::new("/a/b"), 1024, 256),
            output_budget("1-500", 30000, 20000, 500),
            missing_context("task_write", "TaskStore"),
            cancelled("grep"),
            command_failed(2, "boom"),
            command_failed(2, ""),
            command_timeout(30),
            not_found("技能", "foo", "查看可用技能列表"),
            unknown_param("read", "file_Path", &["file_path".to_string()]),
            unknown_param("read", "xyz", &[]),
            duplicate_param("read", "file_path", "file_path", "filePath"),
        ] {
            assert!(is_guided(&s), "每个模板都必须带下一步指引: {s}");
        }
    }

    #[test]
    fn command_failed_keeps_frozen_first_line_and_output() {
        let s = command_failed(3, "boom\nbang\n");
        assert!(s.starts_with("命令退出码 3\nboom\nbang\n"), "得到 {s:?}");
        assert!(s.contains("原因：命令以非零状态退出（退出码 3）。"));
        assert!(s.contains("下一步我应该："));

        let empty = command_failed(7, "");
        assert!(empty.starts_with("命令退出码 7\n"), "得到 {empty:?}");
        assert!(empty.contains("命令以非零状态退出且没有输出"));
        assert!(empty.contains("下一步我应该："));
    }

    #[test]
    fn command_timeout_mentions_limit() {
        let s = command_timeout(30);
        assert!(s.contains("超过 30 秒未完成"));
        assert!(s.contains(&format!("上限 {BASH_MAX_TIMEOUT_SECS} 秒")));
    }
}
