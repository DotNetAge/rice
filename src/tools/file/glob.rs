//! `glob`：按文件名模式查找文件（修改时间降序）。

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use async_trait::async_trait;
use globset::{GlobBuilder, GlobMatcher};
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

const DESC_ZH: &str = "按文件名模式查找文件，按修改时间降序返回绝对路径。\n\n模式不含 / 时按文件名在任意深度匹配（如 *.rs）；含 / 时按相对路径匹配，** 匹配零或多层（如 src/**/*.rs）。跳过隐藏目录与重目录（.git / node_modules / target 等）。按内容查找请用 grep。";

const DESC_EN: &str = "Find files by filename pattern, returning absolute paths sorted by modified time descending.\n\nA pattern without / matches the filename at any depth (e.g. *.rs); with / it matches the relative path, where ** matches zero or more levels (e.g. src/**/*.rs). Hidden and heavy directories (.git / node_modules / target etc.) are skipped. To search by content use grep.";

fn desc(lang: Lang) -> &'static str {
    pick(lang, DESC_ZH, DESC_EN)
}

#[derive(Deserialize)]
struct GlobArgs {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    head_limit: Option<usize>,
}

/// `glob` 工具。
pub struct GlobTool {
    workdir: WorkDir,
    limits: FileLimits,
}

impl GlobTool {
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

fn compile_matcher(lang: Lang, pattern: &str) -> Result<GlobMatcher, String> {
    let full = if pattern.contains('/') {
        pattern.to_string()
    } else {
        format!("**/{pattern}")
    };
    GlobBuilder::new(&full)
        .literal_separator(true)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| {
            error::invalid_value(
                lang,
                "glob",
                "pattern",
                &format!("\"{pattern}\""),
                &match lang {
                    Lang::Zh => format!(
                        "pattern 必须是合法 glob 模式（如 *.rs、src/**/*.rs）；解析失败：{e}"
                    ),
                    Lang::En => format!(
                        "pattern must be a valid glob (e.g. *.rs, src/**/*.rs); parse failed: {e}"
                    ),
                },
            )
        })
}

#[async_trait]
impl Tool for GlobTool {
    fn name(&self) -> &str {
        "glob"
    }

    fn description(&self, lang: Lang) -> &str {
        desc(lang)
    }

    fn parameters(&self, lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": pick(lang, "glob 模式；不含 / 按文件名任意深度匹配，含 / 按相对路径匹配，** 匹配零或多层", "Glob pattern; without / it matches the filename at any depth, with / it matches the relative path, and ** matches zero or more levels")},
                "path": {"type": "string", "description": pick(lang, "搜索起始目录，默认工作目录", "Directory to start from; defaults to the working directory")},
                "head_limit": {"type": "integer", "description": pick(lang, "最多返回多少个匹配，默认 200", "Maximum number of matches to return; defaults to 200")}
            },
            "required": ["pattern"]
        })
    }

    fn supports_parallel(&self) -> bool {
        true
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let args: GlobArgs = parse_args(cx.lang(), "glob", &self.parameters(cx.lang()), &args)?;
        if cx.is_cancelled() {
            return Err(error::cancelled(cx.lang(), "glob").into());
        }
        if args.pattern.is_empty() {
            return Err(error::invalid_value(cx.lang(),
                "glob",
                "pattern",
                "\"\"",
                pick(
                    cx.lang(),
                    "pattern 不能为空；填入文件名模式（如 *.rs 或 src/**/*.rs）后重新调用",
                    "pattern must not be empty; pass a file name pattern such as *.rs or src/**/*.rs, then call again",
                ),
            )
            .into());
        }
        let head_limit = args
            .head_limit
            .unwrap_or(self.limits.glob_default_head_limit);
        if head_limit == 0 {
            return Err(error::invalid_value(cx.lang(),
                "glob",
                "head_limit",
                "0",
                pick(
                    cx.lang(),
                    "head_limit 必须大于 0；需要更多结果请调大 head_limit 或缩小搜索范围",
                    "head_limit must be greater than 0; raise head_limit or narrow the search scope for more results",
                ),
            )
            .into());
        }
        let matcher = compile_matcher(cx.lang(), &args.pattern)?;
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

        let mut matched: Vec<(SystemTime, PathBuf)> = Vec::new();
        let mut timed_out = false;
        let mut stack: Vec<PathBuf> = vec![dir.clone()];
        while let Some(current) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&current) else {
                continue;
            };
            let mut entries: Vec<_> = rd.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                if cx.is_cancelled() {
                    return Err(error::cancelled(cx.lang(), "glob").into());
                }
                if started.elapsed() >= timeout {
                    timed_out = true;
                    break;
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
                let rel = path.strip_prefix(&dir).unwrap_or(&path);
                if matcher.is_match(rel) {
                    let mtime = entry
                        .metadata()
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .unwrap_or(SystemTime::UNIX_EPOCH);
                    matched.push((mtime, path));
                }
            }
            if timed_out {
                break;
            }
        }

        // 修改时间降序；同一时间按路径升序保证稳定。
        matched.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let total = matched.len();
        let max_chars = self.limits.max_list_chars;
        let mut out = String::new();
        let mut shown = 0usize;
        let mut truncated = false;
        let mut used = 0usize;
        for (_, path) in matched.iter().take(head_limit) {
            let line = path.display().to_string();
            let cost = line.chars().count() + 1;
            if used + cost > max_chars {
                truncated = true;
                break;
            }
            used += cost;
            out.push_str(&line);
            out.push('\n');
            shown += 1;
        }
        out.push_str(&format!(
            "{}",
            pick(
                cx.lang(),
                &format!("[共 {total} 个匹配，显示前 {shown} 个]"),
                &format!(
                    "[{total} {}, showing the first {shown}]",
                    en_plural(total, "match", "matches")
                ),
            )
        ));
        if truncated {
            out.push_str(&format!(
                "{}",
                pick(
                    cx.lang(),
                    &format!(
                        "\n[已截断：输出超过 {max_chars} 字符上限，请缩小搜索目录或调小 head_limit]"
                    ),
                    &format!(
                        "\n[truncated: output exceeded the {max_chars}-character limit; narrow the search directory or lower head_limit]"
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
        std::fs::create_dir_all(dir.join("src/nested")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "x").unwrap();
        std::fs::write(dir.join("src/nested/lib.rs"), "x").unwrap();
        std::fs::write(dir.join("src/readme.md"), "x").unwrap();
        std::fs::write(dir.join("node_modules/dep.rs"), "x").unwrap();
        dir
    }

    #[tokio::test]
    async fn filename_pattern_matches_any_depth_and_skips_heavy_dirs() {
        let dir = fixture("glob-basic");
        let tool = GlobTool::new(&dir);
        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "*.rs"}))
                .await
                .unwrap(),
        );
        assert!(out.contains("src/main.rs"), "任意深度匹配: {out}");
        assert!(out.contains("src/nested/lib.rs"), "任意深度匹配: {out}");
        assert!(!out.contains("node_modules"), "应跳过重目录: {out}");
        assert!(!out.contains("readme.md"), "不匹配 *.rs: {out}");
        assert!(out.contains("[共 2 个匹配，显示前 2 个]"), "尾注: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn path_pattern_with_globstar() {
        let dir = fixture("glob-star");
        let tool = GlobTool::new(&dir);
        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "src/**/*.rs"}))
                .await
                .unwrap(),
        );
        assert!(out.contains("src/main.rs"), "** 应匹配零层: {out}");
        assert!(out.contains("src/nested/lib.rs"), "** 应匹配多层: {out}");
        assert!(!out.contains("readme.md"), "得到 {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sorted_by_mtime_desc_and_limited() {
        let dir = temp_dir("glob-sort");
        std::fs::write(dir.join("old.txt"), "x").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("new.txt"), "x").unwrap();
        let tool = GlobTool::new(&dir);
        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "*.txt", "head_limit": 1}))
                .await
                .unwrap(),
        );
        assert!(
            out.lines().next().unwrap().ends_with("new.txt"),
            "最近的在前: {out}"
        );
        assert!(out.contains("[共 2 个匹配，显示前 1 个]"), "得到 {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn timeout_marks_partial_results() {
        let dir = fixture("glob-timeout");
        let limits = FileLimits {
            search_timeout: std::time::Duration::ZERO,
            ..Default::default()
        };
        let tool = GlobTool::new(&dir).with_limits(limits);
        let out = text_of(
            tool.execute(&cx(), json!({"pattern": "*.rs"}))
                .await
                .unwrap(),
        );
        assert!(out.contains("[未搜完：超过 0s，结果不完整]"), "得到 {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn errors_are_guided() {
        let dir = fixture("glob-err");
        let tool = GlobTool::new(&dir);
        for args in [
            json!({}),
            json!({"pattern": ""}),
            json!({"pattern": "["}),
            json!({"pattern": "*.rs", "head_limit": 0}),
            json!({"pattern": "*.rs", "path": "missing"}),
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
    async fn schema_and_budget() {
        let tool = GlobTool::new(std::env::temp_dir());
        assert_eq!(tool.name(), "glob");
        assert!(tool.description(Lang::Zh).chars().count() <= 1200);
        assert!(tool.supports_parallel());
        assert_eq!(tool.parameters(Lang::Zh)["required"], json!(["pattern"]));
    }
}
