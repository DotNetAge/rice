//! `read`：读取文本文件（按行号显示）或图片文件（视觉附件）。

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
use super::super::path::{self, WorkDir};
use super::image::read_image;
use super::{file_state, parse_args};

const DESC_ZH: &str = "读取文本文件（按行号显示）或图片文件。\n\n文本按 `行号\\t内容` 返回，用 offset（1 起）与 limit 分页；把内容复制给 edit 的 old_string 时去掉行号与前缀制表符。图片会作为紧随其后消息里的视觉附件返回，不要因为文本只有元数据就认为没读到图。读取成功后记录文件状态，供后续 write/edit 的读前写校验使用；大文件先用 grep 定位片段。";

const DESC_EN: &str = "Read a text file (with line numbers) or an image file.\n\nText is returned as `line-number\\tcontent`; page with offset (1-based) and limit. When copying content into edit's old_string, strip the line numbers and the leading tab. Images come back as visual attachments in the message that follows; do not assume an image was not read just because the text carries only metadata. A successful read records the file state used by the read-before-write check in write/edit; for a large file use grep to locate the region first.";

fn desc(lang: Lang) -> &'static str {
    pick(lang, DESC_ZH, DESC_EN)
}

#[derive(Deserialize)]
struct ReadArgs {
    #[serde(alias = "filePath", alias = "filepath", alias = "path")]
    file_path: String,
    offset: Option<usize>,
    limit: Option<usize>,
    detail: Option<String>,
}

/// `read` 工具。
pub struct ReadTool {
    workdir: WorkDir,
    limits: FileLimits,
}

impl ReadTool {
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

    /// 开启/关闭图片读取的快捷写法（默认关闭）。
    #[must_use]
    pub fn with_image_reading(mut self, on: bool) -> Self {
        self.limits = self.limits.with_image_reading(on);
        self
    }
}

fn record_read(cx: &RunCx, path: &Path, mtime: SystemTime, bytes: &[u8]) {
    if let Some(state) = file_state(cx) {
        state.record_stale(path, mtime, fnv1a64(bytes));
    }
}

#[async_trait]
impl Tool for ReadTool {
    fn name(&self) -> &str {
        "read"
    }

    fn description(&self, lang: Lang) -> &str {
        desc(lang)
    }

    fn parameters(&self, lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": pick(lang, "要读取的文件路径（相对工作目录或绝对路径）；别名 filePath / filepath / path", "File to read (relative to the working directory, or absolute); aliases: filePath / filepath / path")},
                "offset": {"type": "integer", "description": pick(lang, "起始行号（从 1 开始），默认 1", "First line number (1-based); defaults to 1")},
                "limit": {"type": "integer", "description": pick(lang, "最多读取的行数，默认 500", "Maximum lines to read; defaults to 500")},
                "detail": {"type": "string", "enum": ["high", "original"], "description": pick(lang, "图片细节：high 压缩到长边 512（缺省），original 原样回传；仅图片生效", "Image detail: high downsizes the long side to 512 (default), original returns it as-is; images only")}
            },
            "required": ["file_path"]
        })
    }

    fn supports_parallel(&self) -> bool {
        true
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let args: ReadArgs = parse_args(cx.lang(), "read", &self.parameters(cx.lang()), &args)?;
        if cx.is_cancelled() {
            return Err(error::cancelled(cx.lang(), "read").into());
        }
        let display = args.file_path.clone();
        let path = self
            .workdir
            .resolve_existing(cx.lang(), &args.file_path, pick(cx.lang(), "读取", "read"))
            .map_err(BoxError::from)?;
        let meta = std::fs::metadata(&path).map_err(|e| {
            error::file_error(cx.lang(), pick(cx.lang(), "读取", "read"), &path, &e)
        })?;
        if meta.is_dir() {
            let lang = cx.lang();
            return Err(error::guide(
                lang,
                &match lang {
                    Lang::Zh => format!("尝试读取 \"{display}\"，但它是目录"),
                    Lang::En => {
                        format!("tried to read \"{display}\", but it is a directory")
                    }
                },
                pick(
                    lang,
                    "目标路径是目录，不能按文件读取",
                    "the target path is a directory and cannot be read as a file",
                ),
                pick(
                    lang,
                    "用 ls 列出目录内容，或改读目录里的具体文件",
                    "list the directory with ls, or read a specific file inside it",
                ),
            )
            .into());
        }
        if path::is_device_path(&path) {
            let lang = cx.lang();
            return Err(error::guide(
                lang,
                &match lang {
                    Lang::Zh => format!("尝试读取 \"{display}\"，但它是设备文件"),
                    Lang::En => {
                        format!("tried to read \"{display}\", but it is a device file")
                    }
                },
                pick(
                    lang,
                    "设备文件（/dev/*、/proc/self/fd/*）没有可读的固定内容，属于硬拒绝范围",
                    "device files (/dev/*, /proc/self/fd/*) have no fixed readable content and are hard-denied",
                ),
                pick(
                    lang,
                    "告知用户该路径是设备文件；需要运行命令请用 bash",
                    "tell the user this path is a device file; use bash if a command must run",
                ),
            )
            .into());
        }

        // ── 图片分支 ──
        if path::is_image_ext(&path) {
            if !self.limits.image_reading {
                let lang = cx.lang();
                return Err(error::guide(
                    lang,
                    &match lang {
                        Lang::Zh => {
                            format!("尝试读取图片 \"{display}\"，但当前宿主未开启图片读取")
                        }
                        Lang::En => format!(
                            "tried to read the image \"{display}\", but the host did not enable image reading"
                        ),
                    },
                    pick(
                        lang,
                        "图片无法按文本读取",
                        "an image cannot be read as text",
                    ),
                    pick(
                        lang,
                        "告知用户该文件是图片，或由宿主用 .image() 附带 / 开启 image_reading",
                        "tell the user this file is an image, or let the host attach it with .image() / enable image_reading",
                    ),
                )
                .into());
            }
            let size = meta.len();
            if size > self.limits.max_image_bytes as u64 {
                return Err(
                    error::too_large(cx.lang(), &path, size, self.limits.max_image_bytes).into(),
                );
            }
            let detail = args.detail.as_deref().unwrap_or("high");
            if detail != "high" && detail != "original" {
                return Err(error::invalid_value(cx.lang(),
                    "read",
                    "detail",
                    &format!("\"{detail}\""),
                    pick(
                        cx.lang(),
                        "detail 只能是 \"high\"（压缩到长边 512，缺省）或 \"original\"（原样回传）",
                        "detail must be \"high\" (compressed to 512 px on the long edge, the default) or \"original\" (returned as-is)",
                    ),
                )
                .into());
            }
            let bytes = std::fs::read(&path).map_err(|e| {
                error::file_error(
                    cx.lang(),
                    pick(cx.lang(), "读取图片", "read the image"),
                    &path,
                    &e,
                )
            })?;
            let mime = path::image_mime(&path).unwrap_or("application/octet-stream");
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| display.clone());
            let out = read_image(cx.lang(), &name, mime, &bytes, detail);
            return Ok(ToolResult {
                text: out.text,
                images: vec![out.image],
                request: None,
            });
        }

        // ── 文本分支 ──
        if path::is_binary_ext(&path) {
            return Err(error::guide(cx.lang(),
                &match cx.lang() {
                    Lang::Zh => format!("尝试读取 \"{display}\"，但它是二进制文件"),
                    Lang::En => format!("tried to read \"{display}\", but it is a binary file"),
                },
                pick(
                    cx.lang(),
                    "二进制扩展名不在文本读取范围内，按文本读只会得到乱码",
                    "this binary extension is outside the text reading range; reading it as text only yields garbage",
                ),
                pick(
                    cx.lang(),
                    "用 bash（如 file/strings）检查该文件，或告知用户该文件类型",
                    "inspect the file with bash (e.g. file/strings), or tell the user its type",
                ),
            )
            .into());
        }
        if path::is_rich_doc_ext(&path) {
            return Err(error::guide(
                cx.lang(),
                &format!("尝试读取 \"{display}\"，但富文档不在本工具支持范围"),
                "本工具只读文本与图片；富文档（PDF/DOCX/XLSX/EPUB）需要专用解析器",
                "由宿主注册专用工具解析，或告知用户该文件是富文档",
            )
            .into());
        }
        let size = meta.len();
        if size > self.limits.max_read_bytes as u64 {
            return Err(
                error::too_large(cx.lang(), &path, size, self.limits.max_read_bytes).into(),
            );
        }
        let bytes = std::fs::read(&path).map_err(|e| {
            error::file_error(cx.lang(), pick(cx.lang(), "读取", "read"), &path, &e)
        })?;
        let probe = &bytes[..bytes.len().min(8192)];
        if probe.contains(&0) {
            return Err(error::guide(
                cx.lang(),
                &match cx.lang() {
                    Lang::Zh => format!("尝试读取 \"{display}\"，但文件含二进制内容"),
                    Lang::En => {
                        format!("tried to read \"{display}\", but the file contains binary content")
                    }
                },
                pick(
                    cx.lang(),
                    "文件包含 NUL 字节，不是可读文本",
                    "the file contains NUL bytes and is not readable text",
                ),
                pick(
                    cx.lang(),
                    "用 bash 工具（如 file/strings）检查，或告知用户该文件类型",
                    "inspect it with the bash tool (e.g. file/strings), or tell the user its type",
                ),
            )
            .into());
        }
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let content = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = content.lines().collect();
        let total = lines.len();
        if total == 0 {
            record_read(cx, &path, mtime, &bytes);
            return Ok(ToolResult::text(match cx.lang() {
                Lang::Zh => {
                    format!("[文件为空] 文件 \"{display}\" 为空（0 字节）；请确认路径是否正确。")
                }
                Lang::En => format!(
                    "[empty file] \"{display}\" is empty (0 bytes); check that the path is correct."
                ),
            }));
        }
        let offset = args.offset.unwrap_or(1);
        if offset == 0 {
            return Err(error::invalid_value(
                cx.lang(),
                "read",
                "offset",
                "0",
                pick(
                    cx.lang(),
                    "offset 从 1 开始计数；从第 1 行开始请用 offset=1 或省略",
                    "offset is 1-based; to start at the first line use offset=1 or omit it",
                ),
            )
            .into());
        }
        if args.limit == Some(0) {
            return Err(error::invalid_value(
                cx.lang(),
                "read",
                "limit",
                "0",
                pick(
                    cx.lang(),
                    "limit 必须是大于 0 的整数；需要更多行请用 offset 分页",
                    "limit must be a positive integer; page with offset to read more lines",
                ),
            )
            .into());
        }
        if offset > total {
            return Ok(ToolResult::text(match cx.lang() {
                Lang::Zh => format!(
                    "[offset {offset} 超出总行数 {total}；共 {total} 行，请用 1..={total} 的 offset 重新读取]"
                ),
                Lang::En => format!(
                    "[offset {offset} is beyond the {total} {} of this file; re-read with an offset in 1..={total}]",
                    en_plural(total, "line", "lines")
                ),
            }));
        }
        let default_limit = if self.limits.dynamic_default_lines {
            self.limits.default_read_lines.min(total / 20 + 50).max(1)
        } else {
            self.limits.default_read_lines
        };
        let limit = args.limit.unwrap_or(default_limit).max(1);
        let start = offset - 1;
        let end = (start + limit).min(total);
        let mut out = String::new();
        for (i, line) in lines[start..end].iter().enumerate() {
            out.push_str(&format!("{}\t{line}\n", start + i + 1));
        }
        let chars = out.chars().count();
        if chars > self.limits.max_read_chars {
            let range = format!("{offset}-{end}");
            return Err(error::output_budget(
                cx.lang(),
                &range,
                chars,
                self.limits.max_read_chars,
                end - start,
            )
            .into());
        }
        if end >= total {
            out.push_str(&match cx.lang() {
                Lang::Zh => format!("[共 {total} 行]"),
                Lang::En => format!("[{total} {} total]", en_plural(total, "line", "lines")),
            });
        } else {
            out.push_str(&match cx.lang() {
                Lang::Zh => format!(
                    "[已读 {offset}-{end} 行，共 {total} 行；还有 {} 行未读，用 offset={} 继续]",
                    total - end,
                    end + 1
                ),
                Lang::En => format!(
                    "[read lines {offset}-{end} of {total}; {} {} remaining, continue with offset={}]",
                    total - end,
                    en_plural(total - end, "line", "lines"),
                    end + 1
                ),
            });
        }
        record_read(cx, &path, mtime, &bytes);
        Ok(ToolResult::text(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::error::is_guided;
    use crate::tools::memory::MemoryFileState;
    use crate::tools::state::{FileState, StaleCheck};
    use crate::tools::test_support::{cx, cx_with, temp_dir};
    use std::sync::Arc;

    fn text_of(out: ToolResult) -> String {
        out.text
    }

    #[tokio::test]
    async fn reads_numbered_lines_with_footer() {
        let dir = temp_dir("read-basic");
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let tool = ReadTool::new(&dir);
        let out = text_of(
            tool.execute(&cx(), json!({"file_path": "a.txt"}))
                .await
                .unwrap(),
        );
        assert_eq!(out, "1\tone\n2\ttwo\n3\tthree\n[共 3 行]");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn accepts_aliases_for_file_path() {
        let dir = temp_dir("read-alias");
        std::fs::write(dir.join("a.txt"), "x\n").unwrap();
        let tool = ReadTool::new(&dir);
        for key in ["filePath", "filepath", "path"] {
            let out = text_of(
                tool.execute(&cx(), json!({key: "a.txt"}))
                    .await
                    .unwrap_or_else(|e| panic!("别名 {key} 应可解析: {e}")),
            );
            assert!(out.starts_with("1\tx"), "别名 {key} 得到 {out}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn offset_and_limit_paginate_with_next_hint() {
        let dir = temp_dir("read-page");
        let content: String = (1..=10).map(|i| format!("L{i}\n")).collect();
        std::fs::write(dir.join("a.txt"), content).unwrap();
        let tool = ReadTool::new(&dir);
        let out = text_of(
            tool.execute(
                &cx(),
                json!({"file_path": "a.txt", "offset": 3, "limit": 2}),
            )
            .await
            .unwrap(),
        );
        assert!(out.starts_with("3\tL3\n4\tL4\n"), "得到 {out}");
        assert!(
            out.contains("[已读 3-4 行，共 10 行；还有 6 行未读，用 offset=5 继续]"),
            "分页尾注应给出下一步: {out}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn empty_file_returns_marker() {
        let dir = temp_dir("read-empty");
        std::fs::write(dir.join("empty.txt"), "").unwrap();
        let tool = ReadTool::new(&dir);
        let out = text_of(
            tool.execute(&cx(), json!({"file_path": "empty.txt"}))
                .await
                .unwrap(),
        );
        assert!(out.starts_with("[文件为空]"), "得到 {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn errors_are_guided_for_missing_binary_rich_doc_dir_and_outside() {
        let dir = temp_dir("read-err");
        std::fs::write(dir.join("bin.dll"), "MZ").unwrap();
        std::fs::write(dir.join("paper.pdf"), "%PDF").unwrap();
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        let tool = ReadTool::new(&dir);
        let cases = [
            json!({"file_path": "nope.txt"}),
            json!({"file_path": "bin.dll"}),
            json!({"file_path": "paper.pdf"}),
            json!({"file_path": "sub"}),
            json!({"file_path": "../../etc/hosts"}),
            json!({}),
        ];
        for args in cases {
            let err = tool
                .execute(&cx(), args.clone())
                .await
                .unwrap_err()
                .to_string();
            assert!(is_guided(&err), "args={args} 应是引导错误: {err}");
        }
        let err = tool
            .execute(&cx(), json!({"file_path": "notez.txt"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("您是不是要找以下其中一个?"),
            "不存在应给相似路径建议: {err}"
        );
        assert!(err.contains("notes.txt"), "建议里应包含相似文件: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rejects_oversized_file_and_over_budget_range() {
        let dir = temp_dir("read-limits");
        let big = "x".repeat(2000);
        std::fs::write(dir.join("big.txt"), &big).unwrap();
        let limits = FileLimits {
            max_read_bytes: 100,
            ..Default::default()
        };
        let tool = ReadTool::new(&dir).with_limits(limits);
        let err = tool
            .execute(&cx(), json!({"file_path": "big.txt"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("超过上限 100 字节"), "得到 {err}");
        assert!(err.contains("下一步我应该："), "得到 {err}");

        let limits = FileLimits {
            max_read_bytes: 10000,
            max_read_chars: 50,
            ..Default::default()
        };
        let tool = ReadTool::new(&dir).with_limits(limits);
        let err = tool
            .execute(&cx(), json!({"file_path": "big.txt"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("超过单次上限 50 字符"), "得到 {err}");
        assert!(err.contains("用 offset/limit 缩小范围"), "得到 {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn invalid_offset_and_limit_are_guided() {
        let dir = temp_dir("read-invalid");
        std::fs::write(dir.join("a.txt"), "x\n").unwrap();
        let tool = ReadTool::new(&dir);
        let err = tool
            .execute(&cx(), json!({"file_path": "a.txt", "offset": 0}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("offset 从 1 开始计数"), "得到 {err}");
        let err = tool
            .execute(&cx(), json!({"file_path": "a.txt", "limit": 0}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("limit 必须是大于 0 的整数"), "得到 {err}");
        let out = text_of(
            tool.execute(&cx(), json!({"file_path": "a.txt", "offset": 99}))
                .await
                .unwrap(),
        );
        assert!(
            out.contains("超出总行数 1"),
            "越界 offset 应给下一步: {out}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn records_stale_state_after_text_read() {
        let dir = temp_dir("read-state");
        std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
        let state = Arc::new(MemoryFileState::new());
        let cx = cx_with({
            let mut ext = crate::context::Extensions::new();
            ext.insert(state.clone() as Arc<dyn FileState>);
            ext
        });
        let tool = ReadTool::new(&dir);
        tool.execute(&cx, json!({"file_path": "a.txt"}))
            .await
            .unwrap();
        let path = std::fs::canonicalize(dir.join("a.txt")).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        let mtime = meta.modified().unwrap();
        assert_eq!(
            state.check_stale(&path, mtime, fnv1a64(b"hello\n")),
            StaleCheck::Fresh,
            "文本读取成功后应记录状态"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn image_without_flag_is_guided_and_with_flag_returns_attachment() {
        let dir = temp_dir("read-image");
        let img = image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3]));
        img.save(dir.join("pic.png")).unwrap();
        let tool = ReadTool::new(&dir);
        let err = tool
            .execute(&cx(), json!({"file_path": "pic.png"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(is_guided(&err), "未开启图片读取应给引导: {err}");
        assert!(err.contains("未开启图片读取"), "得到 {err}");

        let tool = ReadTool::new(&dir).with_image_reading(true);
        let r = tool
            .execute(&cx(), json!({"file_path": "pic.png"}))
            .await
            .unwrap();
        assert_eq!(r.images.len(), 1, "应携带一张图片");
        assert_eq!(r.images[0].mime, "image/jpeg");
        assert!(
            r.text.contains("图片已读取并压缩：pic.png"),
            "得到 {}",
            r.text
        );
        assert!(r.text.contains("紧随其后"), "文本应提示图在后续消息里");
        // detail=original 原样回传
        let r = tool
            .execute(&cx(), json!({"file_path": "pic.png", "detail": "original"}))
            .await
            .unwrap();
        assert_eq!(r.images[0].mime, "image/png");
        // 非法 detail
        let err = tool
            .execute(&cx(), json!({"file_path": "pic.png", "detail": "low"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("detail 只能是"), "得到 {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn image_read_does_not_record_stale_state() {
        let dir = temp_dir("read-image-state");
        let img = image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3]));
        img.save(dir.join("pic.png")).unwrap();
        let state = Arc::new(MemoryFileState::new());
        let cx = cx_with({
            let mut ext = crate::context::Extensions::new();
            ext.insert(state.clone() as Arc<dyn FileState>);
            ext
        });
        let tool = ReadTool::new(&dir).with_image_reading(true);
        tool.execute(&cx, json!({"file_path": "pic.png"}))
            .await
            .unwrap();
        let path = std::fs::canonicalize(dir.join("pic.png")).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(
            state.check_stale(&path, meta.modified().unwrap(), 0),
            StaleCheck::NotRead,
            "图片不写 FileState"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn schema_matches_struct_and_budget() {
        let tool = ReadTool::new(std::env::temp_dir());
        assert_eq!(tool.name(), "read");
        assert!(tool.description(Lang::Zh).chars().count() <= 1200);
        assert!(tool.supports_parallel());
        let schema = tool.parameters(Lang::Zh);
        assert_eq!(schema["required"], json!(["file_path"]));
        // schema 必填字段必须能被 struct 解析出来（模型给了值不能被静默忽略）
        assert!(schema["properties"]["file_path"].is_object());
    }

    #[tokio::test]
    async fn accepts_six_key_styles_and_guides_unknown_param() {
        let dir = temp_dir("read-keynorm");
        std::fs::write(dir.join("a.txt"), "hello").unwrap();
        let tool = ReadTool::new(&dir);
        for key in [
            "FilePath",
            "filePath",
            "file_path",
            "file-path",
            "filepath",
            "FILEPATH",
            "path",
        ] {
            let out = tool.execute(&cx(), json!({key: "a.txt"})).await.unwrap();
            assert!(out.text.contains("hello"), "key={key}");
        }
        let err = tool
            .execute(&cx(), json!({"FilePat": "a.txt"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("file_path") && err.contains("下一步我应该"),
            "{err}"
        );
    }
}
