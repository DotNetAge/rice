//! 柔性异常处理：统一的错误引导文本构造器（跨平台，不随 `tools` feature 门控）。
//!
//! 工具在任何非正常路径（异常返回、超限、资源缺失、部分完成）上，不得只返回错误事实，
//! 必须返回「动作 / 原因 / 下一步」三段式引导，由内核以 `工具执行失败: <文本>` 反喂模型。
//! 所有 `Err` 文本都经这里构造，禁止各工具自拼文案。
//!
//! 每个构造器首参是 [`Lang`]：中文 pack 的文本与改造前逐字一致，英文 pack 是对应译文。
//! 运行期事实（路径、行号、退出码、底层错误文本）不翻译，只有模板与固定短语随语言切换。

use std::fmt::Display;
use std::io::ErrorKind;
use std::path::Path;

use crate::lang::{Lang, en_plural, pick};

/// `bash` per-call `timeout` 的上限（秒）。回执里的「上限 N」从它取值。
pub const BASH_MAX_TIMEOUT_SECS: u64 = 300;

/// 统一引导格式：动作 / 原因 / 下一步。
///
/// 最终模型看到的是 `工具执行失败: ` + 本函数返回值（前缀由内核添加，工具不得重复）。
pub fn guide(lang: Lang, action: &str, cause: &str, next: &str) -> String {
    match lang {
        Lang::Zh => format!(
            "我{}。\n原因：{}。\n下一步我应该：{}",
            strip_end(action),
            strip_end(cause),
            sentence(lang, next)
        ),
        Lang::En => format!(
            "I {}.\nCause: {}.\nNext I should: {}",
            strip_end(action),
            strip_end(cause),
            sentence(lang, next)
        ),
    }
}

/// 原因即错误本身（缺参、解析失败、取值非法）时省掉原因行，避免同义反复。
pub fn guide_short(lang: Lang, action: &str, next: &str) -> String {
    match lang {
        Lang::Zh => format!(
            "我{}。\n下一步我应该：{}",
            strip_end(action),
            sentence(lang, next)
        ),
        Lang::En => format!(
            "I {}.\nNext I should: {}",
            strip_end(action),
            sentence(lang, next)
        ),
    }
}

/// 是否已经是引导格式（R3：不得二次包装）。
pub fn is_guided(s: &str) -> bool {
    s.contains("下一步我应该") || s.contains("Next I should")
}

/// 把底层错误截断到 120 字符后附在原因末尾（R4：底层错误只作补充）。
pub fn with_detail(lang: Lang, cause: &str, err: impl Display) -> String {
    let detail = truncate_detail(&err.to_string(), 120);
    if detail.is_empty() {
        strip_end(cause).to_string()
    } else {
        match lang {
            Lang::Zh => format!("{}（{detail}）", strip_end(cause)),
            Lang::En => format!("{} ({detail})", strip_end(cause)),
        }
    }
}

/// 缺必填参数（原因可省）。
pub fn missing_param(lang: Lang, tool: &str, name: &str) -> String {
    guide_short(
        lang,
        &match lang {
            Lang::Zh => format!("调用 {tool} 时缺少参数 \"{name}\""),
            Lang::En => format!("called {tool} without the required parameter \"{name}\""),
        },
        &match lang {
            Lang::Zh => format!("按工具参数说明补齐 {name} 后重新调用"),
            Lang::En => format!("fill in {name} as documented by the tool and call it again"),
        },
    )
}

/// 参数解析失败（保留截断后的 serde 原因，作为模型修正参数的唯一线索）。
pub fn invalid_args(lang: Lang, tool: &str, err: impl Display) -> String {
    let raw = err.to_string();
    if is_guided(&raw) {
        return raw;
    }
    guide(
        lang,
        &match lang {
            Lang::Zh => format!("调用 {tool} 时参数无法解析"),
            Lang::En => format!("could not parse the arguments passed to {tool}"),
        },
        &truncate_detail(&raw, 120),
        pick(
            lang,
            "对照工具参数说明检查类型与字段名后重新调用",
            "check the types and field names against the tool's parameter docs and call it again",
        ),
    )
}

/// 取值非法（原因可省，`hint` 即原因）。
pub fn invalid_value(lang: Lang, tool: &str, name: &str, got: &str, hint: &str) -> String {
    guide_short(
        lang,
        &match lang {
            Lang::Zh => format!("调用 {tool} 时参数 \"{name}\" 取值 {got} 不在允许范围"),
            Lang::En => {
                format!("passed {got} for parameter \"{name}\" of {tool}, which is not allowed")
            }
        },
        hint,
    )
}

/// 参数名归一化后仍无匹配：给出最接近的合法参数名（最多 3 个），无候选时列出合法参数名。
pub fn unknown_param(lang: Lang, tool: &str, got: &str, suggestions: &[String]) -> String {
    let action = match lang {
        Lang::Zh => format!("调用 {tool} 时参数 \"{got}\" 不在允许范围"),
        Lang::En => format!("passed \"{got}\" to {tool}, but it is not a valid parameter"),
    };
    let cause = pick(
        lang,
        "该工具没有这个参数（可能拼写有误）",
        "the tool has no such parameter (likely a typo)",
    );
    if suggestions.is_empty() {
        guide(
            lang,
            &action,
            cause,
            pick(
                lang,
                "对照工具参数说明使用合法参数名后重新调用",
                "use one of the documented parameter names and call it again",
            ),
        )
    } else {
        let names: Vec<String> = suggestions.iter().map(|s| format!("\"{s}\"")).collect();
        let joined = names.join(pick(lang, " 或 ", " or "));
        guide(
            lang,
            &action,
            cause,
            &match lang {
                Lang::Zh => format!("将 \"{got}\" 改为 {joined} 后重新调用"),
                Lang::En => format!("rename \"{got}\" to {joined} and call it again"),
            },
        )
    }
}

/// 同一对象里多个参数名归一化到同一个规范名：不静默覆盖。
pub fn duplicate_param(
    lang: Lang,
    tool: &str,
    canonical: &str,
    kept: &str,
    ignored: &str,
) -> String {
    guide(
        lang,
        &match lang {
            Lang::Zh => format!(
                "调用 {tool} 时参数 \"{kept}\" 与 \"{ignored}\" 指向同一个参数 \"{canonical}\""
            ),
            Lang::En => format!(
                "passed \"{kept}\" and \"{ignored}\" to {tool}, which both map to the same parameter \"{canonical}\""
            ),
        },
        pick(
            lang,
            "多个写法的参数名归一化后冲突，无法判断该采用哪一个",
            "the aliases collide after normalization, so there is no way to tell which one to use",
        ),
        &match lang {
            Lang::Zh => format!("只保留 \"{canonical}\" 一个参数后重新调用"),
            Lang::En => format!("keep only \"{canonical}\" and call it again"),
        },
    )
}

/// 资源不存在（`kind` 由调用点按语言给出，如「技能」/「skill」）。
pub fn not_found(lang: Lang, kind: &str, id: &str, hint: &str) -> String {
    guide(
        lang,
        &match lang {
            Lang::Zh => format!("尝试访问{kind} \"{id}\"，但它不存在"),
            Lang::En => format!("tried to access the {kind} \"{id}\", but it does not exist"),
        },
        &match lang {
            Lang::Zh => {
                format!("该{kind}在当前可访问范围内不存在（标识可能写错，或已被移除）")
            }
            Lang::En => format!(
                "no such {kind} exists in the accessible scope (the id may be misspelled or already removed)"
            ),
        },
        hint,
    )
}

/// 文件 IO 分类（权限 / 不存在 / 已存在 / 非法）；不存在时附同目录相似路径建议（R7）。
pub fn file_error(lang: Lang, verb: &str, path: &Path, err: &std::io::Error) -> String {
    let display = path.display();
    let next: String;
    let cause: String;
    match err.kind() {
        ErrorKind::NotFound => {
            cause = with_detail(
                lang,
                pick(
                    lang,
                    "目标路径在文件系统中不存在（ENOENT），可能是路径拼写或相对基准有误",
                    "the target path does not exist (ENOENT); the path spelling or the relative base may be wrong",
                ),
                err,
            );
            next = match lang {
                Lang::Zh => format!("使用 glob 或 ls 工具定位正确路径后再{verb}"),
                Lang::En => format!("locate the correct path with glob or ls, then {verb} again"),
            };
        }
        ErrorKind::PermissionDenied => {
            cause = with_detail(
                lang,
                pick(
                    lang,
                    "没有访问该路径的权限（EACCES/EPERM）",
                    "no permission to access this path (EACCES/EPERM)",
                ),
                err,
            );
            next = pick(
                lang,
                "检查文件权限或换用可访问的路径；若为宿主策略限制，请告知用户",
                "check file permissions or use an accessible path; if a host policy blocks it, tell the user",
            )
            .to_string();
        }
        ErrorKind::AlreadyExists => {
            cause = with_detail(
                lang,
                pick(lang, "目标路径已存在", "the target path already exists"),
                err,
            );
            next = pick(
                lang,
                "换一个路径，或先 read 已有文件再用 edit/write 覆盖",
                "pick another path, or read the existing file and overwrite it with edit/write",
            )
            .to_string();
        }
        ErrorKind::InvalidInput | ErrorKind::InvalidData => {
            cause = with_detail(
                lang,
                pick(
                    lang,
                    "路径或内容不合法",
                    "the path or the content is invalid",
                ),
                err,
            );
            next = pick(
                lang,
                "检查路径拼写与字符（空路径、非法片段）后重新调用",
                "check the path spelling and characters (empty path, illegal segments) and call it again",
            )
            .to_string();
        }
        _ => {
            cause = with_detail(
                lang,
                pick(
                    lang,
                    "文件系统返回了未预期的错误",
                    "the file system returned an unexpected error",
                ),
                err,
            );
            next = pick(
                lang,
                "检查路径是否可访问后重试；若持续失败，把错误信息告知用户",
                "check that the path is accessible and retry; if it keeps failing, show the error to the user",
            )
            .to_string();
        }
    }
    let mut out = guide(
        lang,
        &match lang {
            Lang::Zh => format!("{verb} \"{display}\" 时遇到文件系统错误"),
            Lang::En => format!("hit a file system error while handling \"{display}\" to {verb}"),
        },
        &cause,
        &next,
    );
    if err.kind() == ErrorKind::NotFound {
        let suggestions = similar_paths(path);
        if !suggestions.is_empty() {
            out.push_str(&match lang {
                Lang::Zh => {
                    format!("\n您是不是要找以下其中一个? {}", suggestions.join(", "))
                }
                Lang::En => format!("\nDid you mean one of these? {}", suggestions.join(", ")),
            });
        }
    }
    out
}

/// 文件超预读上限。
pub fn too_large(lang: Lang, path: &Path, size: u64, limit: usize) -> String {
    guide(
        lang,
        &match lang {
            Lang::Zh => format!(
                "尝试读取 \"{}\"，但文件大小 {size} 字节超过上限 {limit} 字节",
                path.display()
            ),
            Lang::En => format!(
                "tried to read \"{}\", but its size of {size} {} exceeds the {limit}-byte limit",
                path.display(),
                en_plural(size, "byte", "bytes")
            ),
        },
        pick(
            lang,
            "单文件超过预读上限，无法整体读入",
            "the single file exceeds the pre-read limit and cannot be loaded whole",
        ),
        pick(
            lang,
            "用 grep 定位需要的片段，或用 bash（如 head/sed）查看局部；也可以由宿主调高 with_limits 的 max_read_bytes",
            "use grep to locate the region you need, or inspect a slice with bash (head/sed); the host can also raise max_read_bytes in with_limits",
        ),
    )
}

/// 输出超单次预算。
pub fn output_budget(lang: Lang, range: &str, chars: usize, max: usize, total: usize) -> String {
    guide(
        lang,
        &match lang {
            Lang::Zh => format!(
                "读取的范围 {range} 输出 {chars} 字符，超过单次上限 {max} 字符（该范围共 {total} 行）"
            ),
            Lang::En => format!(
                "reading {range} produced {chars} {}, above the {max}-character per-call limit (that range holds {total} {})",
                en_plural(chars, "character", "characters"),
                en_plural(total, "line", "lines")
            ),
        },
        pick(
            lang,
            "输出超过单次返回预算",
            "the output exceeds the per-call budget",
        ),
        pick(
            lang,
            "用 offset/limit 缩小范围（如 offset=1 limit=200）后重试",
            "narrow the range with offset/limit (e.g. offset=1 limit=200) and retry",
        ),
    )
}

/// 宿主未注入必需依赖。
pub fn missing_context(lang: Lang, tool: &str, what: &str) -> String {
    guide(
        lang,
        &match lang {
            Lang::Zh => format!("调用 {tool} 时缺少宿主注入的 {what}"),
            Lang::En => format!("{tool} needs the host-injected {what}, which is missing"),
        },
        pick(
            lang,
            "这是宿主装配问题，工具本身无法继续",
            "this is a host wiring problem; the tool itself cannot continue",
        ),
        &match lang {
            Lang::Zh => format!("不要重试；告知用户检查宿主装配（注入 {what}）"),
            Lang::En => {
                format!("do not retry; tell the user to check the host wiring (inject {what})")
            }
        },
    )
}

/// 运行被取消。
pub fn cancelled(lang: Lang, tool: &str) -> String {
    guide(
        lang,
        &match lang {
            Lang::Zh => format!("执行 {tool} 时收到取消信号，已停止"),
            Lang::En => format!("was running {tool} when a cancellation arrived, so it stopped"),
        },
        pick(lang, "运行被取消", "the run was cancelled"),
        pick(
            lang,
            "不要重试；等待用户下一步指示",
            "do not retry; wait for the user's next instruction",
        ),
    )
}

/// `bash` 非零退出：首行冻结，其后保留完整输出（R8），再接原因与下一步。
pub fn command_failed(lang: Lang, code: i32, output: &str) -> String {
    let output = output.trim_end();
    let next = pick(
        lang,
        "根据上面的输出定位并修正问题后再执行；如果输出显示缺少依赖或权限，先补齐依赖或调整权限",
        "use the output above to locate and fix the problem, then run it again; if the output shows missing dependencies or permissions, resolve those first",
    );
    match (lang, output.is_empty()) {
        (Lang::Zh, true) => format!(
            "命令退出码 {code}\n原因：命令以非零状态退出且没有输出（退出码 {code}）。\n下一步我应该：{next}。"
        ),
        (Lang::Zh, false) => format!(
            "命令退出码 {code}\n{output}\n原因：命令以非零状态退出（退出码 {code}）。\n下一步我应该：{next}。"
        ),
        (Lang::En, true) => format!(
            "Command exited with code {code}\nCause: the command exited non-zero and produced no output (exit code {code}).\nNext I should: {next}."
        ),
        (Lang::En, false) => format!(
            "Command exited with code {code}\n{output}\nCause: the command exited non-zero (exit code {code}).\nNext I should: {next}."
        ),
    }
}

/// `bash` 超时且无任何输出（有部分输出时走 `Done` + 标记，见 `bash.rs`）。
pub fn command_timeout(lang: Lang, seconds: u64) -> String {
    guide(
        lang,
        &match lang {
            Lang::Zh => format!("执行 bash 命令时超时，超过 {seconds} 秒未完成，已终止进程组"),
            Lang::En => format!(
                "the bash command exceeded {seconds} seconds without finishing, so the process group was killed"
            ),
        },
        pick(
            lang,
            "命令在超时上限内没有产生任何输出",
            "the command produced no output within the timeout",
        ),
        &match lang {
            Lang::Zh => {
                format!(
                    "把命令拆成更小的步骤，或调大 timeout（上限 {BASH_MAX_TIMEOUT_SECS} 秒）后重试"
                )
            }
            Lang::En => format!(
                "split the command into smaller steps, or raise timeout (max {BASH_MAX_TIMEOUT_SECS} s) and retry"
            ),
        },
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

fn sentence(lang: Lang, s: &str) -> String {
    let t = s.trim_end();
    if t.is_empty() || t.ends_with(['。', '？', '！', '.', '?', '!']) {
        t.to_string()
    } else {
        match lang {
            Lang::Zh => format!("{t}。"),
            Lang::En => format!("{t}."),
        }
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

    const ZH: Lang = Lang::Zh;
    const EN: Lang = Lang::En;

    #[test]
    fn guide_has_three_parts() {
        let s = guide(ZH, "尝试读取文件 \"/x\"", "路径不存在", "用 ls 定位");
        assert_eq!(
            s,
            "我尝试读取文件 \"/x\"。\n原因：路径不存在。\n下一步我应该：用 ls 定位。"
        );
        assert!(is_guided(&s));
    }

    #[test]
    fn guide_english_has_three_parts() {
        let s = guide(
            EN,
            "tried to read \"/x\"",
            "the path does not exist",
            "locate it with ls",
        );
        assert_eq!(
            s,
            "I tried to read \"/x\".\nCause: the path does not exist.\nNext I should: locate it with ls."
        );
        assert!(is_guided(&s));
        assert!(!s.contains('。'));
    }

    #[test]
    fn guide_does_not_double_periods() {
        let s = guide(ZH, "做了某事。", "因为某原因。", "下一步做某事。");
        assert_eq!(
            s,
            "我做了某事。\n原因：因为某原因。\n下一步我应该：下一步做某事。"
        );
    }

    #[test]
    fn guide_short_omits_cause() {
        let s = missing_param(ZH, "read", "file_path");
        assert_eq!(
            s,
            "我调用 read 时缺少参数 \"file_path\"。\n下一步我应该：按工具参数说明补齐 file_path 后重新调用。"
        );
        let e = missing_param(EN, "read", "file_path");
        assert!(e.starts_with("I called read without the required parameter \"file_path\"."));
    }

    #[test]
    fn with_detail_truncates_to_120_chars() {
        let long = "x".repeat(500);
        let s = with_detail(ZH, "底层失败", &long);
        let detail = s.split('（').nth(1).unwrap().trim_end_matches('）');
        assert!(detail.chars().count() <= 120, "底层错误应截断到 120 字符");
        assert!(detail.ends_with('…'));
        assert!(s.starts_with("底层失败（"));
    }

    #[test]
    fn invalid_args_keeps_reason_and_does_not_rewrap_guided() {
        let s = invalid_args(ZH, "read", "missing field `file_path`");
        assert!(s.contains("我调用 read 时参数无法解析。"));
        assert!(s.contains("原因：missing field `file_path`。"));
        assert!(s.contains("下一步我应该：对照工具参数说明检查类型与字段名后重新调用。"));
        // R3：已是引导格式不二次包装
        let already = cancelled(ZH, "read");
        assert_eq!(invalid_args(ZH, "read", already.clone()), already);
        let already_en = cancelled(EN, "read");
        assert_eq!(invalid_args(EN, "read", already_en.clone()), already_en);
    }

    #[test]
    fn invalid_value_uses_short_form() {
        let s = invalid_value(
            ZH,
            "bash",
            "timeout",
            "0",
            "timeout 必须大于 0 且不超过 300 秒",
        );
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
        let s = file_error(ZH, "读取", &path, &not_found);
        assert!(s.contains("我读取 \"/nonexistent-ratom-path-xyz/file.txt\" 时遇到文件系统错误。"));
        assert!(s.contains("目标路径在文件系统中不存在（ENOENT）"));
        assert!(s.contains("下一步我应该：使用 glob 或 ls 工具定位正确路径后再读取。"));

        let denied = std::io::Error::new(ErrorKind::PermissionDenied, "denied");
        let s = file_error(ZH, "写入", &path, &denied);
        assert!(s.contains("没有访问该路径的权限（EACCES/EPERM）"));
        assert!(s.contains("下一步我应该："));

        let exists = std::io::Error::new(ErrorKind::AlreadyExists, "exists");
        let s = file_error(ZH, "写入", &path, &exists);
        assert!(s.contains("目标路径已存在"));
        assert!(s.contains("下一步我应该："));

        let invalid = std::io::Error::new(ErrorKind::InvalidInput, "bad");
        let s = file_error(ZH, "读取", &path, &invalid);
        assert!(s.contains("路径或内容不合法"));
        assert!(s.contains("下一步我应该："));

        let other = std::io::Error::other("boom");
        let s = file_error(ZH, "读取", &path, &other);
        assert!(s.contains("文件系统返回了未预期的错误（boom）"));
        assert!(s.contains("下一步我应该："));
    }

    #[test]
    fn file_error_english_has_no_cjk() {
        let path = PathBuf::from("/nonexistent-ratom-path-xyz/file.txt");
        let err = std::io::Error::new(ErrorKind::NotFound, "No such file or directory");
        let s = file_error(EN, "read", &path, &err);
        assert!(s.starts_with("I hit a file system error"), "得到 {s}");
        assert!(!s.contains('我'), "英文 pack 不得含中文: {s}");
        assert!(
            s.contains("Next I should: locate the correct path with glob or ls"),
            "得到 {s}"
        );
    }

    #[test]
    fn file_error_suggests_similar_paths() {
        let dir = std::env::temp_dir().join(format!("ratom-error-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("config.toml");
        std::fs::write(&real, "x").unwrap();
        let missing = dir.join("confg.toml");
        let err = std::io::Error::new(ErrorKind::NotFound, "No such file or directory");
        let s = file_error(ZH, "读取", &missing, &err);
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
            too_large(ZH, Path::new("/a/b"), 1024, 256),
            output_budget(ZH, "1-500", 30000, 20000, 500),
            missing_context(ZH, "task_write", "TaskStore"),
            cancelled(ZH, "grep"),
            command_failed(ZH, 2, "boom"),
            command_failed(ZH, 2, ""),
            command_timeout(ZH, 30),
            not_found(ZH, "技能", "foo", "查看可用技能列表"),
            unknown_param(ZH, "read", "file_Path", &["file_path".to_string()]),
            unknown_param(ZH, "read", "xyz", &[]),
            duplicate_param(ZH, "read", "file_path", "file_path", "filePath"),
        ] {
            assert!(is_guided(&s), "每个模板都必须带下一步指引: {s}");
        }
    }

    #[test]
    fn english_templates_are_guided_and_cjk_free() {
        for s in [
            too_large(EN, Path::new("/a/b"), 1024, 256),
            output_budget(EN, "1-500", 30000, 20000, 500),
            missing_context(EN, "task_write", "TaskStore"),
            cancelled(EN, "grep"),
            command_failed(EN, 2, "boom"),
            command_failed(EN, 2, ""),
            command_timeout(EN, 30),
            not_found(EN, "skill", "foo", "list the available skills"),
            unknown_param(EN, "read", "file_Path", &["file_path".to_string()]),
            unknown_param(EN, "read", "xyz", &[]),
            duplicate_param(EN, "read", "file_path", "file_path", "filePath"),
        ] {
            assert!(is_guided(&s), "英文模板也必须带下一步指引: {s}");
            assert!(
                !s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                "英文模板不得含中文: {s}"
            );
        }
    }

    #[test]
    fn command_failed_keeps_frozen_first_line_and_output() {
        let s = command_failed(ZH, 3, "boom\nbang\n");
        assert!(s.starts_with("命令退出码 3\nboom\nbang\n"), "得到 {s:?}");
        assert!(s.contains("原因：命令以非零状态退出（退出码 3）。"));
        assert!(s.contains("下一步我应该："));

        let empty = command_failed(ZH, 7, "");
        assert!(empty.starts_with("命令退出码 7\n"), "得到 {empty:?}");
        assert!(empty.contains("命令以非零状态退出且没有输出"));
        assert!(empty.contains("下一步我应该："));

        let en = command_failed(EN, 3, "boom\n");
        assert!(
            en.starts_with("Command exited with code 3\nboom\n"),
            "得到 {en:?}"
        );
    }

    #[test]
    fn command_timeout_mentions_limit() {
        let s = command_timeout(ZH, 30);
        assert!(s.contains("超过 30 秒未完成"));
        assert!(s.contains(&format!("上限 {BASH_MAX_TIMEOUT_SECS} 秒")));
    }
}
