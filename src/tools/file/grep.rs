//! `grep`：按正则搜索文件内容（内置遍历引擎，单一语义）。

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use globset::{GlobBuilder, GlobMatcher};
use regex::RegexBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use web_time::Instant;

use crate::context::RunCx;
use crate::error::BoxError;
use crate::lang::{Lang, en_plural, pick};
use crate::tool::{Tool, ToolResult};

use super::super::error;
use super::super::limits::FileLimits;
use super::super::path::{self, WorkDir};
use super::parse_args;

const DESC_ZH: &str = "按正则搜索文件内容。\n\n支持 include/exclude（glob 过滤文件）、output_mode（content / files_with_matches / count）、ignore_case、context（前后行）、head_limit 与 offset 分页。默认 smart-case（模式不含大写才忽略大小写）；跳过隐藏目录与重目录（.git / node_modules / target 等）以及超过 1 MiB 的单个文件。需要按文件名查找请用 glob；搜索结果不完整时会明确标注 [未搜完] 或 [跳过 N 个超大文件]。";

const DESC_EN: &str = "Search file contents by regular expression.\n\nSupports include/exclude (glob file filters), output_mode (content / files_with_matches / count), ignore_case, context (surrounding lines), and head_limit with offset for paging. Smart-case by default (case-insensitive unless the pattern has an uppercase letter); hidden and heavy directories (.git / node_modules / target etc.) and single files over 1 MiB are skipped. To find files by name use glob; incomplete results are explicitly marked [not finished] or [skipped N oversized files].";

fn desc(lang: Lang) -> &'static str {
    pick(lang, DESC_ZH, DESC_EN)
}

const MAX_LINE_CHARS: usize = 500;

#[derive(Deserialize)]
struct GrepArgs {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    include: Option<String>,
    #[serde(default)]
    exclude: Option<String>,
    #[serde(default)]
    output_mode: Option<String>,
    #[serde(default)]
    ignore_case: Option<bool>,
    #[serde(default)]
    context: Option<usize>,
    #[serde(default)]
    context_before: Option<usize>,
    #[serde(default)]
    context_after: Option<usize>,
    #[serde(default)]
    head_limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
}

/// `grep` 工具。
pub struct GrepTool {
    workdir: WorkDir,
    limits: FileLimits,
}

impl GrepTool {
    /// 以 `root` 为工作目录基准创建工具。
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            workdir: WorkDir::new(root),
            limits: FileLimits::default(),
        }
    }

    /// 覆盖默认上限。
    #[must_use]
    pub fn with_limits(mut self, limits: FileLimits) -> Self {
        self.limits = limits;
        self
    }
}

fn compile_glob(lang: Lang, tool_arg: &str, pattern: &str) -> Result<GlobMatcher, String> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| {
            error::invalid_value(
                lang,
                "grep",
                tool_arg,
                &format!("\"{pattern}\""),
                &match lang {
                    Lang::Zh => format!(
                        "{} 必须是合法 glob 模式（如 *.rs、src/**/*.rs）；解析失败：{e}",
                        tool_arg
                    ),
                    Lang::En => format!(
                        "{} must be a valid glob (e.g. *.rs, src/**/*.rs); parse failed: {e}",
                        tool_arg
                    ),
                },
            )
        })
}

/// 单行裁剪：超过 500 字符截断并标注。
fn clip_line(lang: Lang, line: &str) -> String {
    if line.chars().count() <= MAX_LINE_CHARS {
        line.to_string()
    } else {
        let mut out: String = line.chars().take(MAX_LINE_CHARS).collect();
        out.push_str(pick(lang, " [行过长已截断]", " [line truncated]"));
        out
    }
}

fn matches_file(matcher: &GlobMatcher, rel: &Path, name: &str) -> bool {
    matcher.is_match(rel) || matcher.is_match(name)
}

#[async_trait]
impl Tool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }

    fn description(&self, lang: Lang) -> &str {
        desc(lang)
    }

    fn parameters(&self, lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": pick(lang, "正则表达式（rust regex 语法）", "Regular expression (Rust regex syntax)")},
                "path": {"type": "string", "description": pick(lang, "搜索目录，默认工作目录", "Directory to search; defaults to the working directory")},
                "include": {"type": "string", "description": pick(lang, "只搜索匹配该 glob 的文件，如 *.rs", "Only search files matching this glob, e.g. *.rs")},
                "exclude": {"type": "string", "description": pick(lang, "跳过匹配该 glob 的文件，如 *.min.js", "Skip files matching this glob, e.g. *.min.js")},
                "output_mode": {"type": "string", "enum": ["content", "files_with_matches", "count"], "description": pick(lang, "输出形式，默认 content", "Output form; defaults to content")},
                "ignore_case": {"type": "boolean", "description": pick(lang, "是否忽略大小写；缺省为 smart-case（模式不含大写才忽略）", "Ignore case; defaults to smart-case (ignored unless the pattern has an uppercase letter)")},
                "context": {"type": "integer", "description": pick(lang, "同时显示前后 N 行上下文", "Show N surrounding lines of context")},
                "context_before": {"type": "integer", "description": pick(lang, "显示前 N 行上下文，覆盖 context", "Show N lines of leading context, overriding context")},
                "context_after": {"type": "integer", "description": pick(lang, "显示后 N 行上下文，覆盖 context", "Show N lines of trailing context, overriding context")},
                "head_limit": {"type": "integer", "description": pick(lang, "最多返回多少条命中，默认 100", "Maximum number of matches to return; defaults to 100")},
                "offset": {"type": "integer", "description": pick(lang, "跳过前 N 条命中，与 head_limit 配合分页", "Skip the first N matches; use with head_limit for paging")}
            },
            "required": ["pattern"]
        })
    }

    fn supports_parallel(&self) -> bool {
        true
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let args: GrepArgs = parse_args(cx.lang(), "grep", &self.parameters(cx.lang()), &args)?;
        if cx.is_cancelled() {
            return Err(error::cancelled(cx.lang(), "grep").into());
        }
        if args.pattern.is_empty() {
            return Err(error::invalid_value(cx.lang(),
                "grep",
                "pattern",
                "\"\"",
                pick(
                    cx.lang(),
                    "pattern 不能为空；填入要搜索的正则或字面量后重新调用",
                    "pattern must not be empty; fill in the regex or literal to search for and call again",
                ),
            )
            .into());
        }
        let mode = args.output_mode.as_deref().unwrap_or("content");
        if !matches!(mode, "content" | "files_with_matches" | "count") {
            return Err(error::invalid_value(
                cx.lang(),
                "grep",
                "output_mode",
                &format!("\"{mode}\""),
                pick(
                    cx.lang(),
                    "output_mode 只能是 content、files_with_matches 或 count",
                    "output_mode must be content, files_with_matches or count",
                ),
            )
            .into());
        }
        let head_limit = args
            .head_limit
            .unwrap_or(self.limits.grep_default_head_limit);
        if head_limit == 0 {
            return Err(error::invalid_value(
                cx.lang(),
                "grep",
                "head_limit",
                "0",
                pick(
                    cx.lang(),
                    "head_limit 必须大于 0；需要分页请用 offset 配合 head_limit",
                    "head_limit must be greater than 0; page with offset together with head_limit",
                ),
            )
            .into());
        }
        let ignore_case = args
            .ignore_case
            .unwrap_or_else(|| !args.pattern.chars().any(char::is_uppercase));
        let re = RegexBuilder::new(&args.pattern)
            .case_insensitive(ignore_case)
            .build()
            .map_err(|e| {
                error::guide(
                    cx.lang(),
                    &match cx.lang() {
                        Lang::Zh => format!(
                            "调用 grep 时参数 \"pattern\" 不是合法正则（{}）",
                            args.pattern
                        ),
                        Lang::En => format!(
                            "passed \"pattern\" to grep, but it is not a valid regex ({})",
                            args.pattern
                        ),
                    },
                    &error::with_detail(
                        cx.lang(),
                        pick(cx.lang(), "正则解析失败", "the regex failed to parse"),
                        e,
                    ),
                    pick(
                        cx.lang(),
                        "修正 pattern 的正则语法（特殊字符如 . * + ? ( ) [ ] 需要转义，或改用字面量片段）后重新调用",
                        "fix the regex syntax in pattern (escape special characters such as . * + ? ( ) [ ], or use a literal fragment) and call again",
                    ),
                )
            })?;
        let include = match &args.include {
            Some(p) => Some(compile_glob(cx.lang(), "include", p)?),
            None => None,
        };
        let exclude = match &args.exclude {
            Some(p) => Some(compile_glob(cx.lang(), "exclude", p)?),
            None => None,
        };

        let dir = self
            .workdir
            .resolve_dir(
                cx.lang(),
                args.path.as_deref(),
                pick(cx.lang(), "搜索", "search"),
            )
            .map_err(BoxError::from)?;
        let started = Instant::now();
        let timeout = self.limits.search_timeout;
        let before = args.context_before.or(args.context).unwrap_or(0);
        let after = args.context_after.or(args.context).unwrap_or(0);
        let offset = args.offset.unwrap_or(0);
        let max_chars = self.limits.max_grep_chars;
        let max_skip = self.limits.max_skip_file_bytes;

        let mut out_lines: Vec<String> = Vec::new();
        let mut used_chars = 0usize;
        let mut truncated_chars = false;
        let mut timed_out = false;
        let mut skipped_large = 0usize;
        let mut shown = 0usize;
        let mut has_more = false;
        let mut files_shown = 0usize;
        let mut total_matches = 0usize;
        let mut match_seen = 0usize;
        let mut file_seen = 0usize;

        let push_line = |line: String, out_lines: &mut Vec<String>, used: &mut usize| -> bool {
            let cost = line.chars().count() + 1;
            if *used + cost > max_chars {
                return false;
            }
            *used += cost;
            out_lines.push(line);
            true
        };

        let mut stack: Vec<PathBuf> = vec![dir.clone()];
        'walk: while let Some(current) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&current) else {
                continue;
            };
            let mut entries: Vec<_> = rd.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                if cx.is_cancelled() {
                    return Err(error::cancelled(cx.lang(), "grep").into());
                }
                if started.elapsed() >= timeout {
                    timed_out = true;
                    break 'walk;
                }
                let Ok(ft) = entry.file_type() else { continue };
                let path = entry.path();
                if ft.is_dir() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if !path::should_skip_dir(&name) {
                        stack.push(path);
                    }
                    continue;
                }
                if !ft.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                let rel = path.strip_prefix(&dir).unwrap_or(&path).to_path_buf();
                if let Some(inc) = &include
                    && !matches_file(inc, &rel, &name)
                {
                    continue;
                }
                if let Some(exc) = &exclude
                    && matches_file(exc, &rel, &name)
                {
                    continue;
                }
                let Ok(meta) = entry.metadata() else { continue };
                if meta.len() > max_skip {
                    skipped_large += 1;
                    continue;
                }
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                if bytes[..bytes.len().min(8192)].contains(&0) {
                    continue; // 二进制文件不参与文本搜索
                }
                let text = String::from_utf8_lossy(&bytes);
                let lines: Vec<&str> = text.lines().collect();
                let hits: Vec<usize> = lines
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| re.is_match(l))
                    .map(|(i, _)| i)
                    .collect();
                if hits.is_empty() {
                    continue;
                }
                let rel_display = rel.display().to_string();

                match mode {
                    "files_with_matches" => {
                        let idx = file_seen;
                        file_seen += 1;
                        if idx < offset {
                            continue;
                        }
                        if shown >= head_limit {
                            has_more = true;
                            break 'walk;
                        }
                        if !push_line(rel_display, &mut out_lines, &mut used_chars) {
                            truncated_chars = true;
                            break 'walk;
                        }
                        shown += 1;
                    }
                    "count" => {
                        let idx = file_seen;
                        file_seen += 1;
                        if idx < offset {
                            continue;
                        }
                        if shown >= head_limit {
                            has_more = true;
                            break 'walk;
                        }
                        if !push_line(
                            format!("{rel_display}: {}", hits.len()),
                            &mut out_lines,
                            &mut used_chars,
                        ) {
                            truncated_chars = true;
                            break 'walk;
                        }
                        shown += 1;
                        total_matches += hits.len();
                    }
                    _ => {
                        let mut last_printed: Option<usize> = None;
                        let mut file_contributed = false;
                        for &hi in &hits {
                            let idx = match_seen;
                            match_seen += 1;
                            if idx < offset {
                                continue;
                            }
                            if shown >= head_limit {
                                has_more = true;
                                break 'walk;
                            }
                            let before_start = hi.saturating_sub(before);
                            let start = match last_printed {
                                Some(l) if l + 1 > before_start => l + 1,
                                _ => before_start,
                            };
                            for (li, raw) in lines.iter().enumerate().take(hi).skip(start) {
                                if hits.binary_search(&li).is_ok() {
                                    continue;
                                }
                                let line = format!(
                                    "{rel_display}-{}- {}",
                                    li + 1,
                                    clip_line(cx.lang(), raw)
                                );
                                if !push_line(line, &mut out_lines, &mut used_chars) {
                                    truncated_chars = true;
                                    break 'walk;
                                }
                            }
                            let line = format!(
                                "{rel_display}:{}: {}",
                                hi + 1,
                                clip_line(cx.lang(), lines[hi])
                            );
                            if !push_line(line, &mut out_lines, &mut used_chars) {
                                truncated_chars = true;
                                break 'walk;
                            }
                            let after_end = (hi + after).min(lines.len() - 1);
                            for (li, raw) in
                                lines.iter().enumerate().take(after_end + 1).skip(hi + 1)
                            {
                                if hits.binary_search(&li).is_ok() {
                                    continue;
                                }
                                let line = format!(
                                    "{rel_display}-{}- {}",
                                    li + 1,
                                    clip_line(cx.lang(), raw)
                                );
                                if !push_line(line, &mut out_lines, &mut used_chars) {
                                    truncated_chars = true;
                                    break 'walk;
                                }
                            }
                            last_printed = Some(after_end.max(hi));
                            shown += 1;
                            file_contributed = true;
                        }
                        if file_contributed {
                            files_shown += 1;
                        }
                    }
                }
                if has_more || truncated_chars {
                    break 'walk;
                }
            }
        }

        let mut out = out_lines.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        match mode {
            "files_with_matches" => out.push_str(&format!(
                "{}",
                pick(
                    cx.lang(),
                    &format!("[命中 {shown} 个文件]"),
                    &format!("[{shown} {} matched]", en_plural(shown, "file", "files")),
                )
            )),
            "count" => out.push_str(&format!(
                "{}",
                pick(
                    cx.lang(),
                    &format!("[命中 {shown} 个文件，共 {total_matches} 处]"),
                    &format!(
                        "[{shown} {} matched, {total_matches} {} in total]",
                        en_plural(shown, "file", "files"),
                        en_plural(total_matches, "hit", "hits")
                    ),
                )
            )),
            _ => out.push_str(&format!(
                "{}",
                pick(
                    cx.lang(),
                    &format!("[命中 {shown} 处，来自 {files_shown} 个文件]"),
                    &format!(
                        "[{shown} {} from {files_shown} {}]",
                        en_plural(shown, "hit", "hits"),
                        en_plural(files_shown, "file", "files")
                    ),
                )
            )),
        }
        if has_more {
            let unit = match (cx.lang(), mode == "content") {
                (Lang::Zh, true) => "条",
                (Lang::Zh, false) => "个文件",
                (Lang::En, true) => en_plural(shown, "hit", "hits"),
                (Lang::En, false) => en_plural(shown, "file", "files"),
            };
            out.push_str(&format!(
                "{}",
                pick(
                    cx.lang(),
                    &format!(
                        "\n[仅显示第 {}-{} {unit}；还有更多，用 offset={} 继续]",
                        offset + 1,
                        offset + shown,
                        offset + shown
                    ),
                    &format!(
                        "\n[showing {}-{} of {unit}; more remain, continue with offset={}]",
                        offset + 1,
                        offset + shown,
                        offset + shown
                    ),
                )
            ));
        }
        if truncated_chars {
            out.push_str(&format!(
                "{}",
                pick(
                    cx.lang(),
                    &format!(
                        "\n[已截断：输出超过 {max_chars} 字符上限，请用 include/exclude 或 head_limit 缩小范围]"
                    ),
                    &format!(
                        "\n[truncated: output exceeded the {max_chars}-character limit; narrow it with include/exclude or head_limit]"
                    ),
                )
            ));
        }
        if timed_out {
            out.push_str(&format!(
                "{}",
                pick(
                    cx.lang(),
                    &format!("\n[未搜完：超过 {}s，结果不完整]", timeout.as_secs()),
                    &format!(
                        "\n[search incomplete: exceeded {} s, results are partial]",
                        timeout.as_secs()
                    ),
                )
            ));
        }
        if skipped_large > 0 {
            out.push_str(&format!(
                "{}",
                pick(
                    cx.lang(),
                    &format!("\n[跳过 {skipped_large} 个超大文件]"),
                    &format!("\n[skipped {skipped_large} oversized files]"),
                )
            ));
        }
        Ok(ToolResult::text(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::error::is_guided;
    use crate::tools::test_support::{cx, temp_dir};

    fn text_of(out: ToolResult) -> String {
        out.text
    }

    fn fixture(tag: &str) -> PathBuf {
        let dir = temp_dir(tag);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules")).unwrap();
        std::fs::write(
            dir.join("src/main.rs"),
            "fn main() {\n    let answer = 42;\n    println!(\"{answer}\");\n}\n",
        )
        .unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn answer() -> i32 { 42 }\n").unwrap();
        std::fs::write(dir.join("README.md"), "The Answer is 42.\n").unwrap();
        std::fs::write(dir.join("node_modules/dep.rs"), "let answer = 42;\n").unwrap();
        dir
    }

    #[tokio::test]
    async fn content_mode_reports_path_line_and_footer() {
        let dir = fixture("grep-content");
        let tool = GrepTool::new(&dir);
        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "answer"}))
                .await
                .unwrap(),
        );
        assert!(
            out.contains("src/main.rs:2:     let answer = 42;"),
            "得到 {out}"
        );
        assert!(
            out.contains("src/lib.rs:1: pub fn answer() -> i32 { 42 }"),
            "得到 {out}"
        );
        assert!(!out.contains("node_modules"), "应跳过 node_modules: {out}");
        assert!(out.ends_with("[命中 4 处，来自 3 个文件]"), "尾注: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn smart_case_and_ignore_case() {
        let dir = fixture("grep-case");
        let tool = GrepTool::new(&dir);
        // 小写模式 → smart-case 忽略大小写，能匹配 "Answer"
        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "the answer"}))
                .await
                .unwrap(),
        );
        assert!(
            out.contains("README.md:1:"),
            "smart-case 应忽略大小写: {out}"
        );
        // 含大写 → 区分大小写，不匹配 "the answer"
        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "The Answer"}))
                .await
                .unwrap(),
        );
        assert!(out.contains("README.md:1:"), "精确大小写应匹配: {out}");
        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "THE ANSWER"}))
                .await
                .unwrap(),
        );
        assert!(out.contains("[命中 0 处"), "含大写应区分大小写: {out}");
        // 显式 ignore_case 覆盖
        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "THE ANSWER", "ignore_case": true}))
                .await
                .unwrap(),
        );
        assert!(
            out.contains("README.md:1:"),
            "ignore_case=true 应忽略大小写: {out}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn include_exclude_and_modes() {
        let dir = fixture("grep-modes");
        let tool = GrepTool::new(&dir);
        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "answer", "include": "*.rs"}))
                .await
                .unwrap(),
        );
        assert!(out.contains("src/main.rs"), "include *.rs 应匹配: {out}");
        assert!(!out.contains("README.md"), "include 应排除 md: {out}");

        let out = text_of(
            tool.execute(
                &cx(),
                json!({"pattern": "answer", "output_mode": "files_with_matches"}),
            )
            .await
            .unwrap(),
        );
        assert!(
            out.contains("README.md\nsrc/lib.rs\nsrc/main.rs"),
            "files 模式逐行路径: {out}"
        );
        assert!(out.contains("[命中 3 个文件]"), "得到 {out}");

        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "42", "output_mode": "count"}))
                .await
                .unwrap(),
        );
        assert!(
            out.contains("src/main.rs: 1"),
            "count 模式给每文件命中数: {out}"
        );
        assert!(out.contains("[命中 3 个文件，共 3 处]"), "得到 {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn context_lines_use_dash_and_skip_duplicates() {
        let dir = fixture("grep-context");
        let tool = GrepTool::new(&dir);
        let out = text_of(
            tool.execute(
                &cx(),
                json!({"pattern": "answer", "path": "src", "context": 1}),
            )
            .await
            .unwrap(),
        );
        assert!(
            out.contains("main.rs-1- fn main() {"),
            "前 1 行上下文: {out}"
        );
        assert!(
            out.contains("main.rs:2:     let answer = 42;"),
            "命中行: {out}"
        );
        assert!(
            out.contains("main.rs:3:     println!(\"{answer}\")"),
            "命中的行即使落在上下文范围也按命中行输出: {out}"
        );
        assert!(out.contains("main.rs-4- }"), "后 1 行上下文: {out}");
        assert!(
            !out.contains("main.rs-3-"),
            "命中行不得重复作为上下文输出: {out}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn head_limit_and_offset_paginate() {
        let dir = fixture("grep-page");
        let tool = GrepTool::new(&dir);
        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "answer", "head_limit": 1}))
                .await
                .unwrap(),
        );
        assert!(out.contains("[命中 1 处"), "只显示 1 处: {out}");
        assert!(out.contains("用 offset=1 继续"), "应提示下一页: {out}");

        let out = text_of(
            tool.execute(
                &cx(),
                json!({"pattern": "answer", "head_limit": 1, "offset": 1}),
            )
            .await
            .unwrap(),
        );
        assert!(
            out.contains("src/lib.rs:1:"),
            "第二页应显示第二条命中: {out}"
        );
        assert!(
            !out.contains("src/main.rs:2:"),
            "第二页不应重复第一条: {out}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn skips_large_files_and_marks_them() {
        let dir = temp_dir("grep-skip");
        std::fs::write(dir.join("big.txt"), format!("needle\n{}", "x".repeat(2048))).unwrap();
        let limits = FileLimits {
            max_skip_file_bytes: 100,
            ..Default::default()
        };
        let tool = GrepTool::new(&dir).with_limits(limits);
        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "needle"}))
                .await
                .unwrap(),
        );
        assert!(out.contains("[命中 0 处"), "超大文件应被跳过: {out}");
        assert!(out.contains("[跳过 1 个超大文件]"), "应标注跳过数量: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn truncates_long_lines_and_output_budget() {
        let dir = temp_dir("grep-trunc");
        std::fs::write(dir.join("long.txt"), format!("{}needle\n", "a".repeat(800))).unwrap();
        let tool = GrepTool::new(&dir);
        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "needle"}))
                .await
                .unwrap(),
        );
        assert!(out.contains("[行过长已截断]"), "超长行应截断并标注: {out}");

        let limits = FileLimits {
            max_grep_chars: 40,
            ..Default::default()
        };
        let tool = GrepTool::new(&dir).with_limits(limits);
        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "needle"}))
                .await
                .unwrap(),
        );
        assert!(
            out.contains("[已截断：输出超过 40 字符上限"),
            "超预算应标注: {out}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn timeout_returns_partial_results_with_marker() {
        let dir = temp_dir("grep-timeout");
        for i in 0..3 {
            std::fs::write(dir.join(format!("f{i}.txt")), "needle\n").unwrap();
        }
        let limits = FileLimits {
            search_timeout: std::time::Duration::ZERO,
            ..Default::default()
        };
        let tool = GrepTool::new(&dir).with_limits(limits);
        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "needle"}))
                .await
                .unwrap(),
        );
        assert!(
            out.contains("[未搜完：超过 0s，结果不完整]"),
            "超时应标注未搜完: {out}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn errors_are_guided() {
        let dir = fixture("grep-err");
        let tool = GrepTool::new(&dir);
        let cases = [
            json!({}),
            json!({"pattern": ""}),
            json!({"pattern": "("}),
            json!({"pattern": "x", "output_mode": "bogus"}),
            json!({"pattern": "x", "head_limit": 0}),
            json!({"pattern": "x", "include": "["}),
            json!({"pattern": "x", "path": "missing-dir"}),
        ];
        for args in cases {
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
    async fn cancelled_run_returns_cancelled_guide() {
        let dir = fixture("grep-cancel");
        let tool = GrepTool::new(&dir);
        let cancel = crate::context::Cancel::new();
        cancel.cancel();
        let cx = crate::tools::test_support::cx_cancel(cancel);
        let err = tool
            .execute(&cx, json!({"pattern": "x"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("收到取消信号"), "得到 {err}");
        assert!(err.contains("下一步我应该："), "得到 {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn schema_and_budget() {
        let tool = GrepTool::new(std::env::temp_dir());
        assert_eq!(tool.name(), "grep");
        assert!(tool.description(Lang::Zh).chars().count() <= 1200);
        assert!(tool.supports_parallel());
        assert_eq!(tool.parameters(Lang::Zh)["required"], json!(["pattern"]));
    }
}
