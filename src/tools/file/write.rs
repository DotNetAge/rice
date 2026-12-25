//! `write`：写入文本文件（新建、覆盖或追加）。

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
    WriteTarget, atomic_write, authorize_write, check_stale_before_write, display_path, file_state,
    line_count, parse_args,
};

const DESC_ZH: &str = "写入文本文件（新建、覆盖或追加）。\n\n覆盖已有文件前必须先用 read 读取（宿主注入 FileState 时启用读前写校验）；追加（append=true）不要求先读。自动创建不存在的父目录，覆盖走原子写入。受保护路径（.git / .ssh / .agents / .codex / .aws / .env 等）硬拒绝；工作目录外的写入需要宿主授权。回执不内联 diff，需要时请用 read 确认。";

const DESC_EN: &str = "Write a text file (create, overwrite or append).\n\nOverwriting an existing file requires reading it first (the read-before-write check applies when the host injects FileState); appending (append=true) needs no prior read. Missing parent directories are created automatically and overwrites are atomic. Protected paths (.git / .ssh / .agents / .codex / .aws / .env etc.) are rejected outright; writes outside the working directory need host approval. The receipt does not inline a diff; use read when you need to confirm.";

fn desc(lang: Lang) -> &'static str {
    pick(lang, DESC_ZH, DESC_EN)
}

#[derive(Deserialize)]
struct WriteArgs {
    #[serde(alias = "filePath", alias = "filepath", alias = "path")]
    file_path: String,
    content: String,
    #[serde(default)]
    append: bool,
}

/// `write` 工具。
pub struct WriteTool {
    workdir: WorkDir,
    limits: FileLimits,
}

impl WriteTool {
    /// 以 `root` 为工作目录基准创建工具。
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            workdir: WorkDir::new(root),
            limits: FileLimits::default(),
        }
    }

    /// 覆盖默认上限（`write` 当前不使用字符预算，保留以统一构造方式）。
    #[must_use]
    pub fn with_limits(mut self, limits: FileLimits) -> Self {
        self.limits = limits;
        self
    }
}

#[async_trait]
impl Tool for WriteTool {
    fn name(&self) -> &str {
        "write"
    }

    fn description(&self, lang: Lang) -> &str {
        desc(lang)
    }

    fn parameters(&self, lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": pick(lang, "目标文件路径（相对工作目录或绝对路径）；别名 filePath / filepath / path", "Target file (relative to the working directory, or absolute); aliases: filePath / filepath / path")},
                "content": {"type": "string", "description": pick(lang, "要写入的完整内容", "Full content to write")},
                "append": {"type": "boolean", "description": pick(lang, "是否追加到文件末尾，默认 false（覆盖/新建）", "Append to the end of the file; defaults to false (overwrite or create)")}
            },
            "required": ["file_path", "content"]
        })
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let raw_args = args.clone();
        let args: WriteArgs = parse_args(cx.lang(), "write", &self.parameters(cx.lang()), &args)?;
        if cx.is_cancelled() {
            return Err(error::cancelled(cx.lang(), "write").into());
        }
        let display = args.file_path.clone();
        let path = match authorize_write(
            cx,
            &self.workdir,
            &args.file_path,
            "写入",
            "write",
            &raw_args,
        )? {
            WriteTarget::Ready(p) => p,
            WriteTarget::Prompt(req) => return Ok(ToolResult::needs_input(req)),
        };
        let exists = path.exists();
        if exists && path.is_dir() {
            let lang = cx.lang();
            return Err(error::guide(
                lang,
                &match lang {
                    Lang::Zh => format!("尝试写入 \"{display}\"，但目标是一个目录"),
                    Lang::En => {
                        format!("tried to write \"{display}\", but the target is a directory")
                    }
                },
                pick(
                    lang,
                    "目标路径是目录，无法按文件写入",
                    "the target path is a directory and cannot be written as a file",
                ),
                &match lang {
                    Lang::Zh => {
                        format!("换一个文件路径（如 \"{display}/index.md\"），或先用 ls 查看该目录")
                    }
                    Lang::En => format!(
                        "use another file path (e.g. \"{display}/index.md\"), or list the directory with ls first"
                    ),
                },
            )
            .into());
        }
        if exists && !args.append {
            check_stale_before_write(cx, &path, &display, pick(cx.lang(), "写入", "write"))?;
        }

        let (kind_label, final_bytes, old_lines) = if args.append {
            let mut bytes = if exists {
                std::fs::read(&path).map_err(|e| {
                    error::file_error(cx.lang(), pick(cx.lang(), "写入", "write"), &path, &e)
                })?
            } else {
                Vec::new()
            };
            if !bytes.is_empty() && !bytes.ends_with(b"\n") {
                bytes.push(b'\n');
            }
            bytes.extend_from_slice(args.content.as_bytes());
            (pick(cx.lang(), "追加", "appended"), bytes, None)
        } else if exists {
            let old = std::fs::read(&path).unwrap_or_default();
            let old_lines = line_count(&String::from_utf8_lossy(&old));
            (
                pick(cx.lang(), "覆盖", "overwritten"),
                args.content.clone().into_bytes(),
                Some(old_lines),
            )
        } else {
            (
                pick(cx.lang(), "新建", "created"),
                args.content.clone().into_bytes(),
                None,
            )
        };

        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                error::file_error(cx.lang(), pick(cx.lang(), "写入", "write"), parent, &e)
            })?;
        }
        atomic_write(&path, &final_bytes).map_err(|e| {
            error::file_error(cx.lang(), pick(cx.lang(), "写入", "write"), &path, &e)
        })?;

        if let Some(state) = file_state(cx) {
            let mtime = std::fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            state.record_stale(&path, mtime, fnv1a64(&final_bytes));
        }

        let shown = display_path(self.workdir.root(), &path);
        let bytes = final_bytes.len();
        let mut out = match cx.lang() {
            Lang::Zh => format!("已写入 {shown}（{bytes} 字节，{kind_label}）"),
            Lang::En => format!(
                "Wrote {shown} ({bytes} {}, {kind_label})",
                en_plural(bytes, "byte", "bytes")
            ),
        };
        if let Some(old) = old_lines {
            let new = line_count(&String::from_utf8_lossy(&final_bytes));
            out.push_str(&match cx.lang() {
                Lang::Zh => format!("\n[覆盖前共 {old} 行，现 {new} 行]"),
                Lang::En => format!(
                    "\n[{old} {} before, {new} {} now]",
                    en_plural(old, "line", "lines"),
                    en_plural(new, "line", "lines")
                ),
            });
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
    use crate::tools::state::{ApprovalDecision, FileState, PermissionPolicy};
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
    async fn creates_file_and_parent_dirs() {
        let dir = temp_dir("write-new");
        let tool = WriteTool::new(&dir);
        let out = text_of(
            tool.execute(
                &cx(),
                json!({"file_path": "a/b/new.txt", "content": "hi\n"}),
            )
            .await
            .unwrap(),
        );
        assert!(
            out.starts_with("已写入 a/b/new.txt（3 字节，新建）"),
            "得到 {out}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("a/b/new.txt")).unwrap(),
            "hi\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn overwrite_requires_read_first_then_reports_line_delta() {
        let dir = temp_dir("write-stale");
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        let state: Arc<dyn FileState> = Arc::new(MemoryFileState::new());
        let cx = with_state(state.clone());
        let read = ReadTool::new(&dir);
        let write = WriteTool::new(&dir);

        // 未读先写 → NotRead
        let err = write
            .execute(&cx, json!({"file_path": "a.txt", "content": "new\n"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("没有它的读取记录"), "得到 {err}");
        assert!(is_guided(&err));
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "one\ntwo\n",
            "不得写入"
        );

        // 读后写 → Fresh，放行
        read.execute(&cx, json!({"file_path": "a.txt"}))
            .await
            .unwrap();
        let out = text_of(
            write
                .execute(&cx, json!({"file_path": "a.txt", "content": "new\n"}))
                .await
                .unwrap(),
        );
        assert!(
            out.starts_with("已写入 a.txt（4 字节，覆盖）"),
            "得到 {out}"
        );
        assert!(out.contains("[覆盖前共 2 行，现 1 行]"), "得到 {out}");

        // 外部改动 → Stale
        read.execute(&cx, json!({"file_path": "a.txt"}))
            .await
            .unwrap();
        std::fs::write(dir.join("a.txt"), "changed\n").unwrap();
        let err = write
            .execute(&cx, json!({"file_path": "a.txt", "content": "again\n"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("文件在读取后已被修改"), "得到 {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn append_does_not_require_read_and_inserts_newline() {
        let dir = temp_dir("write-append");
        std::fs::write(dir.join("a.txt"), "one").unwrap();
        let state: Arc<dyn FileState> = Arc::new(MemoryFileState::new());
        let cx = with_state(state);
        let tool = WriteTool::new(&dir);
        let out = text_of(
            tool.execute(
                &cx,
                json!({"file_path": "a.txt", "content": "two", "append": true}),
            )
            .await
            .unwrap(),
        );
        assert!(out.contains("追加"), "得到 {out}");
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "one\ntwo"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn protected_targets_are_hard_rejected() {
        let dir = temp_dir("write-protected");
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        let tool = WriteTool::new(&dir);
        for (path, needle) in [
            (".git/config", "批准也无法继续"),
            (".env", "批准也无法继续"),
            (".ssh/id_rsa", "批准也无法继续"),
            ("a.exe", "批准也无法继续"),
        ] {
            let err = tool
                .execute(&cx(), json!({"file_path": path, "content": "x"}))
                .await
                .unwrap_err()
                .to_string();
            assert!(is_guided(&err), "路径 {path} 应给引导: {err}");
            assert!(
                err.contains(needle),
                "路径 {path} 应写明批准也无法继续: {err}"
            );
        }
        assert!(!dir.join(".git/config").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn outside_write_requires_policy_and_honours_three_states() {
        let dir = temp_dir("write-outside");
        let outside = dir
            .parent()
            .unwrap()
            .join(format!("ratom-outside-target-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&outside);
        let rel = format!("../{}", outside.file_name().unwrap().to_string_lossy());

        // 无策略 → 配置缺失引导，不产生请求
        let tool = WriteTool::new(&dir);
        let err = tool
            .execute(&cx(), json!({"file_path": rel, "content": "x"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("未注入 PermissionPolicy"), "得到 {err}");
        assert!(!outside.exists());

        // Forbid → 硬拒绝
        struct Policy(ApprovalDecision);
        impl PermissionPolicy for Policy {
            fn decide(&self, _tool: &str, _args: &Value) -> ApprovalDecision {
                self.0.clone()
            }
        }
        let forbid = cx_with({
            let mut ext = Extensions::new();
            ext.insert(
                Arc::new(Policy(ApprovalDecision::Forbid("测试策略".into())))
                    as Arc<dyn PermissionPolicy>,
            );
            ext
        });
        let err = tool
            .execute(&forbid, json!({"file_path": rel, "content": "x"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("宿主策略禁止该操作：测试策略"), "得到 {err}");
        assert!(err.contains("批准也无法继续"), "得到 {err}");

        // Prompt → 返回授权请求，携带 details
        let prompt = cx_with({
            let mut ext = Extensions::new();
            ext.insert(Arc::new(Policy(ApprovalDecision::Prompt)) as Arc<dyn PermissionPolicy>);
            ext
        });
        let req = tool
            .execute(&prompt, json!({"file_path": rel, "content": "x"}))
            .await
            .unwrap()
            .request
            .expect("Prompt 应要求外部输入");
        assert_eq!(req.tool_name, "write");
        assert_eq!(req.details["recoverable"], true);
        assert!(req.details["path"].as_str().is_some());
        assert!(!outside.exists(), "返回请求不得产生副作用");

        // Allow → 直接写
        let allow = cx_with({
            let mut ext = Extensions::new();
            ext.insert(Arc::new(Policy(ApprovalDecision::Allow)) as Arc<dyn PermissionPolicy>);
            ext
        });
        tool.execute(&allow, json!({"file_path": rel, "content": "x"}))
            .await
            .unwrap();
        assert!(outside.exists(), "Allow 应写入");
        let _ = std::fs::remove_file(&outside);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn aliases_and_schema() {
        let dir = temp_dir("write-alias");
        let tool = WriteTool::new(&dir);
        assert_eq!(
            tool.parameters(Lang::Zh)["required"],
            json!(["file_path", "content"])
        );
        for key in ["filePath", "filepath", "path"] {
            tool.execute(&cx(), json!({key: format!("{key}.txt"), "content": "x"}))
                .await
                .unwrap_or_else(|e| panic!("别名 {key} 应可解析: {e}"));
        }
        let err = tool
            .execute(&cx(), json!({"file_path": "a.txt"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("缺少参数 \"content\""), "得到 {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
