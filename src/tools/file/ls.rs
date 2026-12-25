//! `ls`：列出目录内容（类型、大小、修改时间、名称）。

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
use super::super::limits::FileLimits;
use super::super::path::WorkDir;
use super::{format_time, parse_args};

const DESC_ZH: &str = "列出目录内容（类型、大小、修改时间、名称）。\n\n用于了解目录结构；需要按内容查找请用 grep，按文件名模式查找请用 glob。默认不递归、不显示隐藏文件；recursive=true 时递归 2 层。不跟随符号链接目录。";

const DESC_EN: &str = "List directory contents (type, size, modified time, name).\n\nUse it to understand the directory layout; use grep to search by content and glob to find by filename pattern. Not recursive and hides dotfiles by default; recursive=true walks 2 levels. Symlinked directories are not followed.";

fn desc(lang: Lang) -> &'static str {
    pick(lang, DESC_ZH, DESC_EN)
}

#[derive(Deserialize)]
struct LsArgs {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    recursive: bool,
    #[serde(default)]
    show_hidden: bool,
}

/// `ls` 工具。
pub struct LsTool {
    workdir: WorkDir,
    limits: FileLimits,
}

impl LsTool {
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

struct Entry {
    is_dir: bool,
    is_link: bool,
    size: u64,
    mtime: SystemTime,
    name: String,
}

impl Entry {
    fn render(&self) -> String {
        let kind = if self.is_link {
            "l"
        } else if self.is_dir {
            "d"
        } else {
            "-"
        };
        format!(
            "{kind} {} {} {}",
            self.size,
            format_time(self.mtime),
            self.name
        )
    }
}

/// 收集一层目录项，目录在前、同类按名排序。
fn collect_entries(dir: &Path, show_hidden: bool) -> Result<Vec<Entry>, std::io::Error> {
    let mut entries = Vec::new();
    for item in std::fs::read_dir(dir)? {
        let item = item?;
        let name = item.file_name().to_string_lossy().to_string();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let Ok(meta) = item.metadata() else { continue };
        let file_type = meta.file_type();
        entries.push(Entry {
            is_dir: file_type.is_dir(),
            is_link: file_type.is_symlink(),
            size: if file_type.is_dir() { 0 } else { meta.len() },
            mtime: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            name,
        });
    }
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
    Ok(entries)
}

#[async_trait]
impl Tool for LsTool {
    fn name(&self) -> &str {
        "ls"
    }

    fn description(&self, lang: Lang) -> &str {
        desc(lang)
    }

    fn parameters(&self, lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": pick(lang, "要列出的目录，默认工作目录", "Directory to list; defaults to the working directory")},
                "recursive": {"type": "boolean", "description": pick(lang, "是否递归 2 层，默认 false", "Walk 2 levels recursively; defaults to false")},
                "show_hidden": {"type": "boolean", "description": pick(lang, "是否显示隐藏文件，默认 false", "Show hidden files; defaults to false")}
            }
        })
    }

    fn supports_parallel(&self) -> bool {
        true
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let args: LsArgs = parse_args(cx.lang(), "ls", &self.parameters(cx.lang()), &args)?;
        if cx.is_cancelled() {
            return Err(error::cancelled(cx.lang(), "ls").into());
        }
        let dir = self
            .workdir
            .resolve_dir(
                cx.lang(),
                args.path.as_deref(),
                pick(cx.lang(), "列出目录", "list the directory"),
            )
            .map_err(BoxError::from)?;

        let max_chars = self.limits.max_list_chars;
        let mut lines: Vec<String> = Vec::new();
        let mut total = 0usize;
        let mut truncated = false;
        let mut used = 0usize;

        // 递归 2 层：先本层，再子目录（每层缩进由相对路径体现）。
        let mut pending: Vec<(std::path::PathBuf, usize)> = vec![(dir.clone(), 0)];
        while let Some((current, depth)) = pending.pop() {
            if cx.is_cancelled() {
                return Err(error::cancelled(cx.lang(), "ls").into());
            }
            let entries = collect_entries(&current, args.show_hidden).map_err(|e| {
                error::file_error(
                    cx.lang(),
                    pick(cx.lang(), "列出目录", "list the directory"),
                    &current,
                    &e,
                )
            })?;
            let mut subdirs: Vec<std::path::PathBuf> = Vec::new();
            for entry in entries {
                let child = current.join(&entry.name);
                total += 1;
                let display = if depth == 0 {
                    entry.name.clone()
                } else {
                    child
                        .strip_prefix(&dir)
                        .unwrap_or(&child)
                        .display()
                        .to_string()
                };
                let line = Entry {
                    name: display,
                    ..entry
                }
                .render();
                let cost = line.chars().count() + 1;
                if used + cost > max_chars {
                    truncated = true;
                    break;
                }
                used += cost;
                lines.push(line);
                if args.recursive && depth + 1 < 2 && child.is_dir() && !child.is_symlink() {
                    subdirs.push(child);
                }
            }
            // 逆序入栈，保证子目录按名序展开
            for child in subdirs.into_iter().rev() {
                pending.push((child, depth + 1));
            }
            if truncated {
                break;
            }
        }

        let mut out = lines.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        if truncated {
            out.push_str(&format!(
                "{}",
                pick(
                    cx.lang(),
                    &format!(
                        "[已截断：输出超过 {max_chars} 字符上限，请缩小范围（指定子目录或关闭 recursive）]\n"
                    ),
                    &format!(
                        "[truncated: output exceeded the {max_chars}-character limit; narrow it (pick a subdirectory or turn off recursive)]\n"
                    ),
                )
            ));
        }
        out.push_str(&format!(
            "{}",
            pick(
                cx.lang(),
                &format!("[共 {total} 项]"),
                &format!("[{total} {}]", en_plural(total, "entry", "entries")),
            )
        ));
        Ok(ToolResult::text(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::error::is_guided;
    use crate::tools::test_support::{cx, cx_en, temp_dir};

    #[tokio::test]
    async fn english_marker_uses_singular_for_one_entry() {
        let dir = temp_dir("ls-en-one");
        std::fs::write(dir.join("only.txt"), "x").unwrap();
        let out = LsTool::new(&dir)
            .execute(&cx_en(), json!({}))
            .await
            .unwrap()
            .text;
        assert!(out.ends_with("[1 entry]"), "英文 pack 单数应正确: {out}");
    }

    #[tokio::test]
    async fn lists_dirs_first_then_files_sorted() {
        let dir = temp_dir("ls-basic");
        std::fs::create_dir_all(dir.join("bdir")).unwrap();
        std::fs::create_dir_all(dir.join("adir")).unwrap();
        std::fs::write(dir.join("z.txt"), "12345").unwrap();
        std::fs::write(dir.join(".hidden"), "x").unwrap();
        let tool = LsTool::new(&dir);
        let out = tool.execute(&cx(), json!({})).await.unwrap().text;
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines[0].starts_with("d 0 "), "目录在前: {out}");
        assert!(lines[0].ends_with(" adir"), "同类按名排序: {out}");
        assert!(lines[1].ends_with(" bdir"));
        assert!(lines[2].starts_with("- 5 "), "文件带大小: {out}");
        assert!(lines[2].ends_with(" z.txt"));
        assert!(!out.contains(".hidden"), "默认不显示隐藏文件: {out}");
        assert!(out.ends_with("[共 3 项]"), "末尾应统计项数: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn shows_hidden_and_recurses_two_levels() {
        let dir = temp_dir("ls-recursive");
        std::fs::create_dir_all(dir.join("a/b/c")).unwrap();
        std::fs::write(dir.join("a/b/c/deep.txt"), "x").unwrap();
        std::fs::write(dir.join("a/top.txt"), "x").unwrap();
        std::fs::write(dir.join(".env"), "x").unwrap();
        let tool = LsTool::new(&dir);
        let out = tool
            .execute(&cx(), json!({"recursive": true, "show_hidden": true}))
            .await
            .unwrap()
            .text;
        assert!(out.contains("a/top.txt"), "应递归到第 2 层: {out}");
        assert!(
            !out.contains("a/b/c/deep.txt"),
            "最多 2 层，第 3 层不展开: {out}"
        );
        assert!(out.contains(".env"), "show_hidden 应显示隐藏文件: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn truncates_at_max_list_chars() {
        let dir = temp_dir("ls-trunc");
        for i in 0..200 {
            std::fs::write(dir.join(format!("file-{i:03}.txt")), "x").unwrap();
        }
        let limits = FileLimits {
            max_list_chars: 300,
            ..Default::default()
        };
        let tool = LsTool::new(&dir).with_limits(limits);
        let out = tool.execute(&cx(), json!({})).await.unwrap().text;
        assert!(out.contains("[已截断"), "应标注截断: {out}");
        assert!(out.ends_with(']'), "统计仍在末尾: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn errors_are_guided() {
        let dir = temp_dir("ls-err");
        let tool = LsTool::new(&dir);
        let err = tool
            .execute(&cx(), json!({"path": "nope"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(is_guided(&err), "目录不存在应给引导: {err}");
        let err = tool
            .execute(&cx(), json!({"path": "../.."}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("不在工作目录"), "越界应被拒: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn schema_and_description_within_budget() {
        let tool = LsTool::new(std::env::temp_dir());
        assert_eq!(tool.name(), "ls");
        assert!(
            tool.description(Lang::Zh).chars().count() <= 1200,
            "description 预算 ≤1200"
        );
        let schema = tool.parameters(Lang::Zh);
        assert_eq!(schema["type"], "object");
        assert!(schema["properties"]["path"].is_object());
        assert!(tool.supports_parallel(), "ls 是只读工具，应可并发");
    }
}
