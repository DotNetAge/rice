//! 路径规范化、黑名单与受保护路径。
//!
//! 所有文件工具以 `WorkDir` 为根解析路径：解析后必须仍在根内；符号链接先 `canonicalize`
//! 再校验，防 `..` 与链接双重逃逸。根与目标都 `canonicalize` 后再比较（macOS 的
//! `/var` → `/private/var`、`/tmp` → `/private/tmp` 否则会误判逃逸）。

use crate::lang::{Lang, pick};
use std::path::{Component, Path, PathBuf};

use super::error;

/// 设备文件黑名单（零 I/O 字符串比对）。
const DEVICE_PATHS: &[&str] = &[
    "/dev/zero",
    "/dev/random",
    "/dev/urandom",
    "/dev/null",
    "/dev/tty",
    "/dev/stdin",
    "/dev/stdout",
    "/dev/stderr",
    "/dev/fd/0",
    "/dev/fd/1",
    "/dev/fd/2",
    "/proc/self/fd/0",
    "/proc/self/fd/1",
    "/proc/self/fd/2",
];

/// 二进制扩展名黑名单。
const BINARY_EXTS: &[&str] = &[
    "exe", "dll", "so", "dylib", "bin", "dat", "o", "a", "class", "pyc", "pyo", "pyd", "deb",
    "rpm", "dmg", "iso", "img", "zip", "gz", "bz2", "xz", "tar", "7z", "rar",
];

/// 富文档扩展名（不支持读取，引导宿主注册专用工具）。
const RICH_DOC_EXTS: &[&str] = &["pdf", "docx", "xlsx", "epub", "doc", "xls", "pptx", "ppt"];

/// 受保护目录名（小写比较）。
const PROTECTED_DIRS: &[&str] = &[".git", ".agents", ".codex", ".aws", ".ssh"];

/// 工作目录：所有文件工具的路径基准与边界。
#[derive(Clone, Debug)]
pub struct WorkDir {
    root: PathBuf,
}

impl WorkDir {
    /// 创建基准目录：优先 `canonicalize`，不存在时退化为绝对路径的词典规范化。
    ///
    /// 构造不会失败；目录不可用的错误在真正解析路径时以引导文本返回。
    pub fn new(root: impl AsRef<Path>) -> Self {
        let raw = root.as_ref();
        let absolute = std::path::absolute(raw)
            .map(|p| normalize(&p))
            .unwrap_or_else(|_| normalize(raw));
        let root = std::fs::canonicalize(&absolute).unwrap_or(absolute);
        Self { root }
    }

    /// 基准目录的绝对路径。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 把用户传入的路径解析为绝对路径（相对路径以基准目录解析），仅做词典规范化。
    pub fn absolute(&self, input: &str) -> PathBuf {
        let p = Path::new(input);
        if p.is_absolute() {
            normalize(p)
        } else {
            normalize(&self.root.join(p))
        }
    }

    /// 解析一个必须已存在的路径：词法越界先拒（不做任何 I/O），
    /// 再 `canonicalize` 后校验仍在基准目录内（防符号链接逃逸）。
    pub fn resolve_existing(&self, lang: Lang, input: &str, verb: &str) -> Result<PathBuf, String> {
        let candidate = self.absolute(input);
        if !candidate.starts_with(&self.root) {
            self.ensure_inside(lang, &candidate, input)?;
        }
        let canonical = std::fs::canonicalize(&candidate)
            .map_err(|e| error::file_error(lang, verb, &candidate, &e))?;
        self.ensure_inside(lang, &canonical, input)?;
        Ok(canonical)
    }

    /// 解析一个目录路径（`None` / 空串表示基准目录本身）。
    pub fn resolve_dir(
        &self,
        lang: Lang,
        input: Option<&str>,
        verb: &str,
    ) -> Result<PathBuf, String> {
        let raw = input
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(".");
        let path = self.resolve_existing(lang, raw, verb)?;
        if !path.is_dir() {
            return Err(error::guide(
                lang,
                &match lang {
                    Lang::Zh => format!("访问 \"{raw}\" 时发现它不是目录"),
                    Lang::En => format!("tried to use \"{raw}\" as a directory, but it is not one"),
                },
                pick(
                    lang,
                    "该路径存在但不是目录，无法按目录处理",
                    "the path exists but is not a directory, so it cannot be used as one",
                ),
                pick(
                    lang,
                    "确认要访问的目录路径（或用 ls 查看父目录）后重新调用",
                    "confirm the directory path (or list the parent with ls) and call again",
                ),
            ));
        }
        Ok(path)
    }

    /// 解析一个用于写入的路径：已存在则 `canonicalize` 后校验；
    /// 不存在的尾段做词法校验，拼到最近已存在祖先的规范路径上。
    ///
    /// 返回 `(规范路径, 是否在基准目录内)`：越界不在这里拒绝，由写类工具按
    /// 授权策略处理（Allow / Prompt 发请求 / Forbid 硬拒绝，§2.5）。
    pub fn resolve_write_target(
        &self,
        lang: Lang,
        input: &str,
        verb: &str,
    ) -> Result<(PathBuf, bool), String> {
        let candidate = self.absolute(input);
        if let Ok(canonical) = std::fs::canonicalize(&candidate) {
            let inside = canonical.starts_with(&self.root);
            return Ok((canonical, inside));
        }
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        let mut cur = candidate.as_path();
        loop {
            if cur.exists() {
                let base = std::fs::canonicalize(cur)
                    .map_err(|e| error::file_error(lang, verb, cur, &e))?;
                let mut full = base;
                for name in tail.iter().rev() {
                    full.push(name);
                }
                let inside = full.starts_with(&self.root);
                return Ok((full, inside));
            }
            match cur.file_name() {
                Some(name) => tail.push(name.to_os_string()),
                None => break,
            }
            match cur.parent() {
                Some(parent) => cur = parent,
                None => break,
            }
        }
        Err(error::guide(
            lang,
            &match lang {
                Lang::Zh => format!("解析写入路径 \"{input}\" 时失败"),
                Lang::En => format!("could not resolve the write path \"{input}\""),
            },
            pick(
                lang,
                "找不到任何已存在的祖先目录",
                "no existing ancestor directory could be found",
            ),
            pick(
                lang,
                "确认基准工作目录存在且路径拼写正确后重新调用",
                "confirm the base working directory exists and the path is spelled correctly, then call again",
            ),
        ))
    }

    /// 校验规范路径仍在基准目录内。
    fn ensure_inside(&self, lang: Lang, path: &Path, raw: &str) -> Result<(), String> {
        if path.starts_with(&self.root) {
            return Ok(());
        }
        Err(error::guide(
            lang,
            &match lang {
                Lang::Zh => format!("访问路径 \"{raw}\" 时被拒绝"),
                Lang::En => format!("was denied access to path \"{raw}\""),
            },
            &match lang {
                Lang::Zh => format!(
                    "解析后的路径 {} 不在工作目录 {} 内",
                    path.display(),
                    self.root.display()
                ),
                Lang::En => format!(
                    "the resolved path {} is outside the working directory {}",
                    path.display(),
                    self.root.display()
                ),
            },
            pick(
                lang,
                "只访问工作目录内的路径；如果确实需要访问外部路径，请告知用户调整工作目录或由宿主处理",
                "only access paths inside the working directory; if an outside path is really needed, ask the user to change the working directory or let the host handle it",
            ),
        ))
    }
}

/// 词典规范化：去掉 `.`，折叠 `..`（不访问文件系统）。
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                let popped = out.pop();
                if !popped && !out.has_root() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// 是否设备文件（零 I/O 字符串比对）。
pub fn is_device_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    DEVICE_PATHS.iter().any(|p| *p == s)
}

/// 扩展名（小写）。
pub fn ext_lower(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
}

/// 是否二进制扩展名。
pub fn is_binary_ext(path: &Path) -> bool {
    ext_lower(path).is_some_and(|e| BINARY_EXTS.contains(&e.as_str()))
}

/// 是否富文档（PDF / DOCX / XLSX / EPUB 等）。
pub fn is_rich_doc_ext(path: &Path) -> bool {
    ext_lower(path).is_some_and(|e| RICH_DOC_EXTS.contains(&e.as_str()))
}

/// 是否受支持的图片扩展名（大小写不敏感）。
pub fn is_image_ext(path: &Path) -> bool {
    matches!(
        ext_lower(path).as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "svg")
    )
}

/// 按扩展名取图片 MIME。
pub fn image_mime(path: &Path) -> Option<&'static str> {
    match ext_lower(path).as_deref() {
        Some("png") => Some("image/png"),
        Some("jpg" | "jpeg") => Some("image/jpeg"),
        Some("gif") => Some("image/gif"),
        Some("bmp") => Some("image/bmp"),
        Some("webp") => Some("image/webp"),
        Some("svg") => Some("image/svg+xml"),
        _ => None,
    }
}

/// 受保护路径的拒绝理由（硬拒绝，不发请求）。
///
/// 覆盖：设备文件、二进制目标、`.git/` 内部（含 `.git` 指针文件指向的真实 gitdir）、
/// `.agents/`、`.codex/`、`.aws/`、`.ssh/`、`.env` 类凭据文件。路径比对按小写做，
/// 避免 macOS 大小写不敏感文件系统绕过。
pub fn protected_reason(lang: Lang, root: &Path, path: &Path) -> Option<&'static str> {
    if is_device_path(path) {
        return Some(pick(lang, "设备文件", "device file"));
    }
    if is_binary_ext(path) {
        return Some(pick(lang, "二进制目标", "binary artifact"));
    }
    let lower = path.to_string_lossy().to_ascii_lowercase();
    let components: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    if components
        .iter()
        .any(|c| PROTECTED_DIRS.contains(&c.as_str()))
    {
        return Some(pick(
            lang,
            "受保护目录（.git / .agents / .codex / .aws / .ssh）",
            "protected directory (.git / .agents / .codex / .aws / .ssh)",
        ));
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let name = name.to_ascii_lowercase();
        if name == ".env" || name.starts_with(".env.") {
            return Some(pick(lang, "凭据文件（.env）", "credential file (.env)"));
        }
    }
    // `.git` 是指针文件时，其 `gitdir:` 指向的真实目录同样受保护。
    if let Some(gitdir) = git_dir_target(root) {
        let gitdir_lower = gitdir.to_string_lossy().to_ascii_lowercase();
        if lower == gitdir_lower || lower.starts_with(&format!("{gitdir_lower}/")) {
            return Some(pick(
                lang,
                ".git 元数据目录（gitdir）",
                ".git metadata directory (gitdir)",
            ));
        }
    }
    None
}

/// 若 `<root>/.git` 是指针文件（`gitdir: <path>`），返回其指向目录的规范路径。
fn git_dir_target(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    let meta = std::fs::metadata(&dot_git).ok()?;
    if !meta.is_file() {
        return None;
    }
    let content = std::fs::read_to_string(&dot_git).ok()?;
    let target = content.lines().find_map(|line| {
        line.trim()
            .strip_prefix("gitdir:")
            .map(|rest| rest.trim().to_string())
    })?;
    let target_path = PathBuf::from(target);
    let joined = if target_path.is_absolute() {
        target_path
    } else {
        root.join(target_path)
    };
    Some(std::fs::canonicalize(&joined).unwrap_or_else(|_| normalize(&joined)))
}

/// 目录遍历时要跳过的重目录与隐藏目录名。
pub const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "dist",
    "build",
    "target",
    "vendor",
    "__pycache__",
    ".venv",
];

/// 是否是遍历时应跳过的目录名（重目录或隐藏目录）。
pub fn should_skip_dir(name: &str) -> bool {
    SKIP_DIRS.contains(&name) || name.starts_with('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_workdir(tag: &str) -> (WorkDir, PathBuf) {
        let dir = std::env::temp_dir().join(format!("ratom-path-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wd = WorkDir::new(&dir);
        let root = wd.root().to_path_buf();
        (wd, root)
    }

    #[test]
    fn normalize_folds_dot_and_parent() {
        assert_eq!(
            normalize(Path::new("/a/b/../c/./d")),
            PathBuf::from("/a/c/d")
        );
        assert_eq!(normalize(Path::new("a/../../b")), PathBuf::from("../b"));
    }

    #[test]
    fn resolve_existing_accepts_inside_and_rejects_outside() {
        let (wd, root) = temp_workdir("resolve");
        std::fs::write(root.join("a.txt"), "x").unwrap();
        let p = wd.resolve_existing(Lang::Zh, "a.txt", "读取").unwrap();
        assert_eq!(p, root.join("a.txt"));

        let err = wd
            .resolve_existing(Lang::Zh, "../escape.txt", "读取")
            .unwrap_err();
        assert!(err.contains("下一步我应该"), "越界应是引导错误: {err}");
        assert!(err.contains("不在工作目录"), "应说明越界: {err}");

        let err = wd
            .resolve_existing(Lang::Zh, "/etc/hosts", "读取")
            .unwrap_err();
        assert!(err.contains("不在工作目录"), "绝对路径越界: {err}");

        let err = wd
            .resolve_existing(Lang::Zh, "missing.txt", "读取")
            .unwrap_err();
        assert!(err.contains("下一步我应该"), "不存在应是引导错误: {err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_write_target_handles_new_nested_path_and_flags_outside() {
        let (wd, root) = temp_workdir("write");
        let (p, inside) = wd
            .resolve_write_target(Lang::Zh, "sub/dir/new.txt", "写入")
            .unwrap();
        assert_eq!(p, root.join("sub/dir/new.txt"));
        assert!(inside, "工作目录内应为 inside");
        let (p, inside) = wd
            .resolve_write_target(Lang::Zh, "../out.txt", "写入")
            .unwrap();
        assert_eq!(p, root.parent().unwrap().join("out.txt"));
        assert!(!inside, "越界写入应标记为 outside，由授权策略处理");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_dir_defaults_to_root_and_checks_is_dir() {
        let (wd, root) = temp_workdir("dir");
        std::fs::write(root.join("f.txt"), "x").unwrap();
        assert_eq!(wd.resolve_dir(Lang::Zh, None, "列出目录").unwrap(), root);
        assert_eq!(
            wd.resolve_dir(Lang::Zh, Some(""), "列出目录").unwrap(),
            root
        );
        let err = wd
            .resolve_dir(Lang::Zh, Some("f.txt"), "列出目录")
            .unwrap_err();
        assert!(err.contains("不是目录"), "得到 {err}");
        assert!(err.contains("下一步我应该"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_is_rejected() {
        use std::os::unix::fs::symlink;
        let (wd, root) = temp_workdir("link");
        let outside = std::env::temp_dir().join(format!("ratom-outside-{}", std::process::id()));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "x").unwrap();
        symlink(&outside, root.join("link")).unwrap();
        let err = wd
            .resolve_existing(Lang::Zh, "link/secret.txt", "读取")
            .unwrap_err();
        assert!(err.contains("不在工作目录"), "符号链接逃逸应被拒: {err}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn blacklists_cover_device_binary_and_rich_docs() {
        assert!(is_device_path(Path::new("/dev/zero")));
        assert!(is_device_path(Path::new("/proc/self/fd/0")));
        assert!(!is_device_path(Path::new("/dev/sda")));
        assert!(is_binary_ext(Path::new("a/b/foo.DLL")));
        assert!(!is_binary_ext(Path::new("a/b/foo.rs")));
        assert!(is_rich_doc_ext(Path::new("a/b/论文.PDF")));
        assert!(!is_rich_doc_ext(Path::new("a/b/a.md")));
        assert!(is_image_ext(Path::new("a/b/图片.PNG")));
        assert_eq!(image_mime(Path::new("a.svg")), Some("image/svg+xml"));
        assert_eq!(image_mime(Path::new("a.rs")), None);
    }

    #[test]
    fn protected_reason_blocks_sensitive_targets() {
        let root = Path::new("/work/proj");
        for (p, reason) in [
            ("/dev/zero", "设备文件"),
            ("/work/proj/a.exe", "二进制目标"),
            (
                "/work/proj/.git/config",
                "受保护目录（.git / .agents / .codex / .aws / .ssh）",
            ),
            (
                "/work/proj/.ssh/id_rsa",
                "受保护目录（.git / .agents / .codex / .aws / .ssh）",
            ),
            (
                "/work/proj/.agents/skills/x.md",
                "受保护目录（.git / .agents / .codex / .aws / .ssh）",
            ),
            (
                "/work/proj/.codex/config.toml",
                "受保护目录（.git / .agents / .codex / .aws / .ssh）",
            ),
            (
                "/work/proj/.aws/credentials",
                "受保护目录（.git / .agents / .codex / .aws / .ssh）",
            ),
            ("/work/proj/.env", "凭据文件（.env）"),
            ("/work/proj/.env.local", "凭据文件（.env）"),
            ("/work/proj/sub/.ENV", "凭据文件（.env）"),
        ] {
            assert_eq!(
                protected_reason(Lang::Zh, root, Path::new(p)),
                Some(reason),
                "路径 {p} 应被保护"
            );
        }
        assert_eq!(
            protected_reason(Lang::Zh, root, Path::new("/work/proj/src/main.rs")),
            None
        );
        assert_eq!(
            protected_reason(Lang::Zh, root, Path::new("/work/proj/environment.txt")),
            None
        );
    }

    #[test]
    fn skip_dirs_covers_heavy_and_hidden() {
        for name in [".git", "node_modules", "target", ".venv", ".hidden"] {
            assert!(should_skip_dir(name), "{name} 应跳过");
        }
        assert!(!should_skip_dir("src"));
        assert!(!should_skip_dir("docs"));
    }
}
