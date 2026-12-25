//! `edit`：在文件中替换文本（精确匹配 + 弯引号归一 + 换行容错，三层降级）。

use std::path::Path;
use std::time::SystemTime;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::context::RunCx;
use crate::error::BoxError;
use crate::lang::{Lang, en_plural, pick};
use crate::tool::{Tool, ToolResult};

use super::super::error;
use super::super::hash::fnv1a64;
use super::super::limits::FileLimits;
use super::super::path::WorkDir;
use super::{
    WriteTarget, atomic_write, authorize_write, check_stale_before_write, file_state, line_count,
    parse_args,
};

const DESC_ZH: &str = "在文件中替换文本（old_string → new_string）。\n\n同一文件的连续编辑无需重复 read；多处替换用 replace_all 或 limit（-1 全部、>0 前 N 次）。old_string 必须与文件内容完全一致（复制时去掉行号与前缀制表符）；匹配按精确 → 弯引号归一 → 末尾换行容错三层降级，多处命中且未设 replace_all/limit 会列出各行行号并拒绝。建文件用 write，删除文件用 bash。";

const DESC_EN: &str = "Replace text in a file (old_string -> new_string).\n\nConsecutive edits to the same file need no extra read; use replace_all or limit for multiple occurrences (-1 for all, >0 for the first N). old_string must match the file content exactly (strip line numbers and the leading tab when copying); matching degrades in three steps: exact, then curly-quote normalization, then trailing-newline tolerance. Multiple hits without replace_all/limit list the line numbers and are rejected. Use write to create a file and bash to delete one.";

fn desc(lang: Lang) -> &'static str {
    pick(lang, DESC_ZH, DESC_EN)
}

#[derive(Deserialize)]
struct EditArgs {
    #[serde(alias = "filePath", alias = "filepath", alias = "path")]
    file_path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
    #[serde(default)]
    limit: Option<i64>,
}

/// `edit` 工具。
pub struct EditTool {
    workdir: WorkDir,
    limits: FileLimits,
}

impl EditTool {
    /// 以 `root` 为工作目录基准创建工具。
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            workdir: WorkDir::new(root),
            limits: FileLimits::default(),
        }
    }

    /// 覆盖默认上限（含内联 diff 上限）。
    #[must_use]
    pub fn with_limits(mut self, limits: FileLimits) -> Self {
        self.limits = limits;
        self
    }
}

fn map_quote(c: char) -> char {
    match c {
        '“' | '”' | '„' | '‟' | '″' | '«' | '»' => '"',
        '‘' | '’' | '‚' | '‛' | '′' => '\'',
        other => other,
    }
}

/// 查找 `needle` 在 `haystack` 中的所有（非重叠）匹配，返回字节区间。
fn find_matches(haystack: &str, needle: &str, normalize: bool) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    let indexed: Vec<(usize, char)> = haystack.char_indices().collect();
    let hchars: Vec<char> = indexed
        .iter()
        .map(|(_, c)| if normalize { map_quote(*c) } else { *c })
        .collect();
    let nchars: Vec<char> = needle
        .chars()
        .map(|c| if normalize { map_quote(c) } else { c })
        .collect();
    if nchars.len() > hchars.len() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i + nchars.len() <= hchars.len() {
        if hchars[i..i + nchars.len()] == nchars[..] {
            let start = indexed[i].0;
            let end = if i + nchars.len() < indexed.len() {
                indexed[i + nchars.len()].0
            } else {
                haystack.len()
            };
            out.push((start, end));
            i += nchars.len();
        } else {
            i += 1;
        }
    }
    out
}

fn edit_distance(a: &str, b: &str) -> usize {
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

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

/// 最近似的一行（用于未命中时保留现场）。
fn nearest_line(content: &str, needle: &str) -> Option<(usize, String)> {
    let first = needle.lines().next().unwrap_or("").trim();
    if first.is_empty() {
        return None;
    }
    let mut best: Option<(usize, usize, String)> = None;
    for (i, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        let dist = if trimmed.contains(first) {
            0
        } else {
            edit_distance(trimmed, first)
        };
        if best.as_ref().is_none_or(|(bd, _, _)| dist < *bd) {
            best = Some((dist, i + 1, line.to_string()));
        }
    }
    best.map(|(_, n, text)| (n, clip(text.trim(), 120)))
}

/// 生成替换处的 hunk（带前后 3 行上下文）与增删行数。
fn render_diff(
    lang: Lang,
    content: &str,
    matches: &[(usize, usize)],
    count: usize,
    new_string: &str,
) -> (String, usize, usize) {
    const CONTEXT: usize = 3;
    let old_lines: Vec<&str> = content.lines().collect();
    let mut diff = String::new();
    let mut added_total = 0usize;
    let mut removed_total = 0usize;
    for (start, end) in matches.iter().take(count).take(5) {
        let start_line = content[..*start].matches('\n').count(); // 0-based
        let removed: Vec<&str> = content[*start..*end].lines().collect();
        let added: Vec<&str> = if new_string.is_empty() {
            Vec::new()
        } else {
            new_string.lines().collect()
        };
        removed_total += removed.len();
        added_total += added.len();
        diff.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            start_line + 1,
            removed.len(),
            start_line + 1,
            added.len()
        ));
        let ctx_start = start_line.saturating_sub(CONTEXT);
        for line in old_lines.iter().take(start_line).skip(ctx_start) {
            diff.push_str(&format!(" {line}\n"));
        }
        for line in &removed {
            diff.push_str(&format!("-{line}\n"));
        }
        for line in &added {
            diff.push_str(&format!("+{line}\n"));
        }
        let ctx_end = (start_line + removed.len() + CONTEXT).min(old_lines.len());
        for line in old_lines
            .iter()
            .take(ctx_end)
            .skip(start_line + removed.len())
        {
            diff.push_str(&format!(" {line}\n"));
        }
        if diff.chars().count() > 4000 {
            diff.push_str(pick(
                lang,
                "…（diff 过长已省略剩余部分）\n",
                "… (diff too long, remaining part omitted)\n",
            ));
            break;
        }
    }
    (diff, added_total, removed_total)
}

#[async_trait]
impl Tool for EditTool {
    fn name(&self) -> &str {
        "edit"
    }

    fn description(&self, lang: Lang) -> &str {
        desc(lang)
    }

    fn parameters(&self, lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": pick(lang, "要编辑的文件路径（相对工作目录或绝对路径）；别名 filePath / filepath / path", "File to edit (relative to the working directory, or absolute); aliases: filePath / filepath / path")},
                "old_string": {"type": "string", "description": pick(lang, "要替换的原文（必须非空且与文件内容完全一致）", "Exact text to replace (must be non-empty and match the file content exactly)")},
                "new_string": {"type": "string", "description": pick(lang, "替换后的文本，可为空字符串（删除原文）", "Replacement text; may be empty (deletes the original)")},
                "replace_all": {"type": "boolean", "description": pick(lang, "是否替换全部出现，默认 false", "Replace every occurrence; defaults to false")},
                "limit": {"type": "integer", "description": pick(lang, "只替换前 N 次（-1 表示全部）；设置时覆盖 replace_all；0 或小于 -1 非法", "Replace only the first N occurrences (-1 means all); overrides replace_all when set; 0 or anything below -1 is invalid")}
            },
            "required": ["file_path", "old_string", "new_string"]
        })
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let raw_args = args.clone();
        let args: EditArgs = parse_args(cx.lang(), "edit", &self.parameters(cx.lang()), &args)?;
        if cx.is_cancelled() {
            return Err(error::cancelled(cx.lang(), "edit").into());
        }
        if args.old_string.is_empty() {
            return Err(error::invalid_value(cx.lang(),
                "edit",
                "old_string",
                "\"\"",
                pick(
                    cx.lang(),
                    "old_string 不能为空；新建文件请用 write，编辑请提供要替换的原文",
                    "old_string must not be empty; use write to create a file, or pass the text to be replaced",
                ),
            )
            .into());
        }
        if let Some(limit) = args.limit
            && (limit == 0 || limit < -1)
        {
            return Err(error::invalid_value(cx.lang(),
                "edit",
                "limit",
                &limit.to_string(),
                pick(
                    cx.lang(),
                    "limit 取值只能是 -1（全部替换）或大于 0 的整数（前 N 次）；不设置时按 replace_all 决定",
                    "limit must be -1 (replace all) or a positive integer (replace the first N); when omitted, replace_all decides",
                ),
            )
            .into());
        }
        let display = args.file_path.clone();
        let path = match authorize_write(
            cx,
            &self.workdir,
            &args.file_path,
            "编辑",
            "edit",
            &raw_args,
        )? {
            WriteTarget::Ready(p) => p,
            WriteTarget::Prompt(req) => return Ok(ToolResult::needs_input(req)),
        };
        if !path.exists() {
            let not_found =
                std::io::Error::new(std::io::ErrorKind::NotFound, "No such file or directory");
            return Err(error::file_error(
                cx.lang(),
                pick(cx.lang(), "编辑", "edit"),
                &path,
                &not_found,
            )
            .into());
        }
        if path.is_dir() {
            let lang = cx.lang();
            return Err(error::guide(
                lang,
                &match lang {
                    Lang::Zh => format!("尝试编辑 \"{display}\"，但目标是一个目录"),
                    Lang::En => {
                        format!("tried to edit \"{display}\", but the target is a directory")
                    }
                },
                pick(
                    lang,
                    "目标路径是目录，无法按文件编辑",
                    "the target path is a directory and cannot be edited as a file",
                ),
                pick(
                    lang,
                    "用 ls 查看目录内容并指定具体文件后重新调用",
                    "list the directory with ls, pick a specific file, and call again",
                ),
            )
            .into());
        }
        check_stale_before_write(cx, &path, &display, pick(cx.lang(), "编辑", "edit"))?;

        let bytes = std::fs::read(&path).map_err(|e| {
            error::file_error(cx.lang(), pick(cx.lang(), "编辑", "edit"), &path, &e)
        })?;
        let content = String::from_utf8(bytes).map_err(|_| {
            error::guide(
                cx.lang(),
                &format!("尝试编辑 \"{display}\"，但文件不是合法 UTF-8 文本"),
                "文件含非法 UTF-8 字节序列，无法按文本替换",
                "用 write 覆盖，或告知用户该文件不是 UTF-8 文本",
            )
        })?;

        // 三层降级匹配：精确 → 弯引号归一 → 末尾换行容错
        let matches = {
            let exact = find_matches(&content, &args.old_string, false);
            if !exact.is_empty() {
                exact
            } else {
                let normalized = find_matches(&content, &args.old_string, true);
                if !normalized.is_empty() {
                    normalized
                } else {
                    let alt = if args.old_string.ends_with('\n') {
                        args.old_string.trim_end_matches('\n').to_string()
                    } else {
                        format!("{}\n", args.old_string)
                    };
                    find_matches(&content, &alt, false)
                }
            }
        };

        if matches.is_empty() {
            let total = line_count(&content);
            let cause = match nearest_line(&content, &args.old_string) {
                Some((line_no, text)) => match cx.lang() {
                    Lang::Zh => {
                        format!("文件当前共 {total} 行；最接近的一行是第 {line_no} 行：{text}")
                    }
                    Lang::En => format!(
                        "the file has {total} lines; the closest line is line {line_no}: {text}"
                    ),
                },
                None => match cx.lang() {
                    Lang::Zh => format!("文件当前共 {total} 行，没有任何一行与 old_string 接近"),
                    Lang::En => {
                        format!("the file has {total} lines and none is close to old_string")
                    }
                },
            };
            return Err(error::guide(cx.lang(),
                &match cx.lang() {
                    Lang::Zh => format!("尝试编辑 \"{display}\"，但没有找到要替换的 old_string"),
                    Lang::En => format!(
                        "tried to edit \"{display}\", but old_string was not found"
                    ),
                },
                &cause,
                pick(
                    cx.lang(),
                    "先用 read 查看文件当前内容（复制时去掉行号与前缀制表符），再用与文件完全一致的 old_string 重新调用",
                    "read the file first (strip the line numbers and the leading tab when copying), then call again with an old_string that matches the file exactly",
                ),
            )
            .into());
        }

        if matches.len() > 1 && !args.replace_all && args.limit.is_none() {
            let lines: Vec<String> = matches
                .iter()
                .map(|(start, _)| (content[..*start].matches('\n').count() + 1).to_string())
                .collect();
            return Err(error::guide(cx.lang(),
                &match cx.lang() {
                    Lang::Zh => format!(
                        "尝试编辑 \"{display}\"，但 old_string 出现了 {} 次（不唯一）",
                        matches.len()
                    ),
                    Lang::En => format!(
                        "tried to edit \"{display}\", but old_string occurs {} time(s) and is not unique",
                        matches.len()
                    ),
                },
                &match cx.lang() {
                    Lang::Zh => format!("出现位置：第 {} 行", lines.join("、")),
                    Lang::En => format!("occurrences at line(s) {}", lines.join(", ")),
                },
                pick(
                    cx.lang(),
                    "扩大 old_string 的上下文使其唯一，或用 replace_all 替换全部，或用 limit 只替换前 N 次",
                    "widen the old_string context so it is unique, or use replace_all to replace every occurrence, or use limit to replace only the first N",
                ),
            )
            .into());
        }

        let count = match args.limit {
            Some(-1) => matches.len(),
            Some(k) => (k as usize).min(matches.len()),
            None => {
                if args.replace_all {
                    matches.len()
                } else {
                    1
                }
            }
        };
        let all_label = pick(cx.lang(), "全部", "all");
        let exact_label = pick(cx.lang(), "精确", "exact");
        let mode_label = match args.limit {
            Some(-1) => all_label.to_string(),
            Some(k) => format!("limit={k}"),
            None => {
                if args.replace_all || matches.len() > 1 {
                    all_label.to_string()
                } else {
                    exact_label.to_string()
                }
            }
        };

        let mut new_content = String::with_capacity(content.len());
        let mut cursor = 0usize;
        for (start, end) in matches.iter().take(count) {
            new_content.push_str(&content[cursor..*start]);
            new_content.push_str(&args.new_string);
            cursor = *end;
        }
        new_content.push_str(&content[cursor..]);

        atomic_write(&path, new_content.as_bytes()).map_err(|e| {
            error::file_error(cx.lang(), pick(cx.lang(), "编辑", "edit"), &path, &e)
        })?;
        if let Some(state) = file_state(cx) {
            let mtime = std::fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            state.record_stale(&path, mtime, fnv1a64(new_content.as_bytes()));
        }

        let new_total = line_count(&new_content);
        let mut out = match cx.lang() {
            Lang::Zh => format!("已替换 {count} 处（模式：{mode_label}），文件共 {new_total} 行"),
            Lang::En => format!(
                "Replaced {count} {} (mode: {mode_label}); the file now has {new_total} {}",
                en_plural(count, "occurrence", "occurrences"),
                en_plural(new_total, "line", "lines")
            ),
        };
        let inline_ok = content.len() <= self.limits.diff_inline_max
            && new_content.len() <= self.limits.diff_inline_max;
        if inline_ok {
            let (diff, added, removed) =
                render_diff(cx.lang(), &content, &matches, count, &args.new_string);
            out.push_str(&match cx.lang() {
                Lang::Zh => format!("\n[变更 +{added} -{removed} 行]\n{diff}"),
                Lang::En => format!("\n[changed: +{added} -{removed} lines]\n{diff}"),
            });
        } else {
            out.push_str(pick(
                cx.lang(),
                "\n[变更：文件超过内联 diff 上限，diff 已省略；需要确认时用 read 查看]",
                "\n[changed: the file exceeds the inline diff limit, so the diff was omitted; use read to confirm]",
            ));
        }
        Ok(ToolResult::text(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::Extensions;
    use crate::tools::error::is_guided;
    use crate::tools::file::ReadTool;
    use crate::tools::memory::MemoryFileState;
    use crate::tools::state::FileState;
    use crate::tools::test_support::{cx, cx_with, temp_dir};
    use std::sync::Arc;

    fn text_of(out: ToolResult) -> String {
        out.text
    }

    fn with_state(state: Arc<dyn FileState>) -> RunCx {
        let mut ext = Extensions::new();
        ext.insert(state);
        cx_with(ext)
    }

    #[tokio::test]
    async fn replaces_unique_match_and_reports_diff() {
        let dir = temp_dir("edit-basic");
        std::fs::write(dir.join("a.txt"), "fn main() {\n    let x = 1;\n}\n").unwrap();
        let tool = EditTool::new(&dir);
        let out = text_of(
            tool.execute(
                &cx(),
                json!({"file_path": "a.txt", "old_string": "let x = 1;", "new_string": "let x = 2;"}),
            )
            .await
            .unwrap(),
        );
        assert!(
            out.starts_with("已替换 1 处（模式：精确），文件共 3 行"),
            "得到 {out}"
        );
        assert!(out.contains("[变更 +1 -1 行]"), "得到 {out}");
        assert!(out.contains("-let x = 1;"), "应附 diff: {out}");
        assert!(out.contains("+let x = 2;"), "应附 diff: {out}");
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "fn main() {\n    let x = 2;\n}\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn duplicate_match_is_rejected_with_line_numbers() {
        let dir = temp_dir("edit-dup");
        std::fs::write(dir.join("a.txt"), "x\nfoo\nx\nfoo\n").unwrap();
        let tool = EditTool::new(&dir);
        let err = tool
            .execute(
                &cx(),
                json!({"file_path": "a.txt", "old_string": "foo", "new_string": "bar"}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("出现了 2 次"), "得到 {err}");
        assert!(err.contains("第 2、4 行"), "应列出各出现行号: {err}");
        assert!(err.contains("replace_all"), "应给出下一步: {err}");

        // replace_all 全部替换
        let out = text_of(
            tool.execute(
                &cx(),
                json!({"file_path": "a.txt", "old_string": "foo", "new_string": "bar", "replace_all": true}),
            )
            .await
            .unwrap(),
        );
        assert!(out.starts_with("已替换 2 处（模式：全部）"), "得到 {out}");
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "x\nbar\nx\nbar\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn limit_controls_replacement_count_and_overrides_replace_all() {
        let dir = temp_dir("edit-limit");
        std::fs::write(dir.join("a.txt"), "a\na\na\n").unwrap();
        let tool = EditTool::new(&dir);
        let out = text_of(
            tool.execute(
                &cx(),
                json!({"file_path": "a.txt", "old_string": "a", "new_string": "b", "limit": 2, "replace_all": true}),
            )
            .await
            .unwrap(),
        );
        assert!(
            out.starts_with("已替换 2 处（模式：limit=2）"),
            "得到 {out}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "b\nb\na\n"
        );

        let err = tool
            .execute(
                &cx(),
                json!({"file_path": "a.txt", "old_string": "a", "new_string": "b", "limit": 0}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("limit 取值只能是 -1"), "得到 {err}");
        let err = tool
            .execute(
                &cx(),
                json!({"file_path": "a.txt", "old_string": "a", "new_string": "b", "limit": -2}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("limit 取值只能是 -1"), "得到 {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn quote_normalization_and_trailing_newline_tolerance() {
        let dir = temp_dir("edit-fallback");
        std::fs::write(dir.join("a.txt"), "他说“你好”，然后走了。\nend\n").unwrap();
        let tool = EditTool::new(&dir);
        // 用直引号写 old_string，应通过弯引号归一定位到原文的弯引号片段
        let out = text_of(
            tool.execute(
                &cx(),
                json!({"file_path": "a.txt", "old_string": "他说\"你好\"", "new_string": "他说\"再见\""}),
            )
            .await
            .unwrap(),
        );
        assert!(out.contains("已替换 1 处"), "得到 {out}");
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "他说\"再见\"，然后走了。\nend\n"
        );

        // 末尾换行容错：old_string 多带了一个换行
        let out = text_of(
            tool.execute(
                &cx(),
                json!({"file_path": "a.txt", "old_string": "end\n", "new_string": "finish"}),
            )
            .await
            .unwrap(),
        );
        assert!(out.contains("已替换 1 处"), "得到 {out}");
        assert!(
            std::fs::read_to_string(dir.join("a.txt"))
                .unwrap()
                .contains("finish")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn missing_match_is_guided_with_nearest_line() {
        let dir = temp_dir("edit-miss");
        std::fs::write(dir.join("a.txt"), "alpha\nbeta\ngamma\n").unwrap();
        let tool = EditTool::new(&dir);
        let err = tool
            .execute(
                &cx(),
                json!({"file_path": "a.txt", "old_string": "gama", "new_string": "x"}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("没有找到要替换的 old_string"), "得到 {err}");
        assert!(err.contains("文件当前共 3 行"), "应带文件行数: {err}");
        assert!(err.contains("最接近的一行是第 3 行"), "应带最近似行: {err}");
        assert!(err.contains("先用 read"), "应引导先 read: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_before_write_and_protected_paths() {
        let dir = temp_dir("edit-stale");
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        let state: Arc<dyn FileState> = Arc::new(MemoryFileState::new());
        let cx_s = with_state(state);
        let read = ReadTool::new(&dir);
        let edit = EditTool::new(&dir);
        let err = edit
            .execute(
                &cx_s,
                json!({"file_path": "a.txt", "old_string": "one", "new_string": "two"}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("没有它的读取记录"), "得到 {err}");
        read.execute(&cx_s, json!({"file_path": "a.txt"}))
            .await
            .unwrap();
        edit.execute(
            &cx_s,
            json!({"file_path": "a.txt", "old_string": "one", "new_string": "two"}),
        )
        .await
        .unwrap();
        // 连续编辑无需重新 read（成功后刷新记录）
        let out = text_of(
            edit.execute(
                &cx_s,
                json!({"file_path": "a.txt", "old_string": "two", "new_string": "three"}),
            )
            .await
            .unwrap(),
        );
        assert!(out.contains("已替换 1 处"), "得到 {out}");

        std::fs::write(dir.join(".env"), "SECRET=1\n").unwrap();
        let err = edit
            .execute(
                &cx(),
                json!({"file_path": ".env", "old_string": "1", "new_string": "2"}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("批准也无法继续"), "受保护路径应硬拒绝: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn errors_are_guided() {
        let dir = temp_dir("edit-err");
        let tool = EditTool::new(&dir);
        for args in [
            json!({"file_path": "missing.txt", "old_string": "a", "new_string": "b"}),
            json!({"file_path": "a.txt", "old_string": "", "new_string": "b"}),
            json!({"file_path": "a.txt", "old_string": "a"}),
            json!({}),
        ] {
            let err = tool
                .execute(&cx(), args.clone())
                .await
                .unwrap_err()
                .to_string();
            assert!(is_guided(&err), "args={args} 应是引导错误: {err}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn large_file_omits_inline_diff() {
        let dir = temp_dir("edit-bigdiff");
        let content = format!("needle\n{}", "x".repeat(2000));
        std::fs::write(dir.join("a.txt"), &content).unwrap();
        let limits = FileLimits {
            diff_inline_max: 100,
            ..Default::default()
        };
        let tool = EditTool::new(&dir).with_limits(limits);
        let out = text_of(
            tool.execute(
                &cx(),
                json!({"file_path": "a.txt", "old_string": "needle", "new_string": "n"}),
            )
            .await
            .unwrap(),
        );
        assert!(out.contains("diff 已省略"), "得到 {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn schema_and_budget() {
        let tool = EditTool::new(std::env::temp_dir());
        assert_eq!(tool.name(), "edit");
        assert!(tool.description(Lang::Zh).chars().count() <= 1200);
        assert!(!tool.supports_parallel(), "写类工具必须串行");
        assert_eq!(
            tool.parameters(Lang::Zh)["required"],
            json!(["file_path", "old_string", "new_string"])
        );
    }
}
