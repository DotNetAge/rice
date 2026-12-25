//! 社区约定的技能目录发现（native-only）。
//!
//! 默认顺序为「当前目录 `.agents/skills` → 用户目录 `~/.agents/skills`」，
//! 同名技能按此顺序由前者覆盖后者。只解析 `SKILL.md`（兼容小写 `skill.md`）
//! 的少量 frontmatter 字段，不引入 YAML 依赖；宿主可通过 [`FsSkillRegistry::with_roots`]
//! 追加自己的发现目录，或直接注入自定义 [`SkillRegistry`]。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::BoxError;
use crate::skill::{SkillDoc, SkillRegistry, SkillSummary};

/// 默认发现顺序：项目级 → 用户级，均为 `.agents/skills`。
pub fn default_roots(workdir: impl AsRef<Path>) -> Vec<PathBuf> {
    let mut roots = vec![workdir.as_ref().join(".agents").join("skills")];
    if let Some(home) = home_dir() {
        roots.push(home.join(".agents").join("skills"));
    }
    roots
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

/// 按文件系统动态发现技能。
///
/// 发现发生在 `get` / `catalog` 调用时（不缓存），运行期间新增或删除技能即时生效。
pub struct FsSkillRegistry {
    roots: Vec<PathBuf>,
}

impl FsSkillRegistry {
    /// 按默认顺序（项目 → 用户）构造。
    pub fn new(workdir: impl AsRef<Path>) -> Self {
        Self {
            roots: default_roots(workdir),
        }
    }

    /// 自定义发现顺序；宿主可在此追加其它技能目录。
    pub fn with_roots(roots: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            roots: roots.into_iter().collect(),
        }
    }

    /// 当前发现目录（按优先级排列）。
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    fn find_skill(&self, name: &str) -> Option<(PathBuf, PathBuf)> {
        if !valid_name(name) {
            return None;
        }
        for root in &self.roots {
            let dir = root.join(name);
            for file in ["SKILL.md", "skill.md"] {
                let path = dir.join(file);
                if path.is_file() {
                    return Some((dir, path));
                }
            }
        }
        None
    }
}

impl SkillRegistry for FsSkillRegistry {
    fn get(&self, name: &str) -> Result<Option<SkillDoc>, BoxError> {
        let Some((dir, file)) = self.find_skill(name) else {
            return Ok(None);
        };
        Ok(load_doc(name, &dir, &file))
    }

    fn catalog(&self) -> Vec<SkillSummary> {
        let mut found: BTreeMap<String, SkillSummary> = BTreeMap::new();
        for root in &self.roots {
            let Ok(entries) = fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                let name = entry.file_name();
                let Some(name) = name.to_str().filter(|n| valid_name(n)) else {
                    continue;
                };
                if found.contains_key(name) {
                    continue;
                }
                let dir = entry.path();
                let Some(file) = skill_file(&dir) else {
                    continue;
                };
                let Ok(text) = fs::read_to_string(&file) else {
                    continue;
                };
                let (fields, _) = parse_frontmatter(&text);
                let description = fields.get("description").cloned().unwrap_or_default();
                found.insert(
                    name.to_string(),
                    SkillSummary {
                        name: name.to_string(),
                        description,
                    },
                );
            }
        }
        found.into_values().collect()
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

fn skill_file(dir: &Path) -> Option<PathBuf> {
    for file in ["SKILL.md", "skill.md"] {
        let path = dir.join(file);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn load_doc(name: &str, dir: &Path, file: &Path) -> Option<SkillDoc> {
    let text = fs::read_to_string(file).ok()?;
    let (fields, body) = parse_frontmatter(&text);
    let name = fields
        .get("name")
        .filter(|n| valid_name(n))
        .cloned()
        .unwrap_or_else(|| name.to_string());
    let location = fs::canonicalize(dir)
        .unwrap_or_else(|_| dir.to_path_buf())
        .to_string_lossy()
        .into_owned();
    Some(SkillDoc {
        name,
        instructions: body.trim().to_string(),
        resources: collect_resources(dir),
        allowed_tools: parse_allowed_tools(fields.get("allowed-tools")),
        location: Some(location),
    })
}

/// 只解析 `name` / `description` / `allowed-tools` 等简单 `key: value` 字段；
/// 未闭合的 frontmatter 视为无正文，避免把 YAML 原文塞进上下文。
fn parse_frontmatter(text: &str) -> (BTreeMap<String, String>, &str) {
    let mut fields = BTreeMap::new();
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return (fields, text);
    };
    if first.trim() != "---" {
        return (fields, text);
    }
    let mut offset = first.len();
    for line in lines.by_ref() {
        offset += line.len();
        if line.trim() == "---" {
            let body = text.get(offset..).unwrap_or("");
            return (fields, body);
        }
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim().trim_matches('"').trim_matches('\'').trim();
            if !key.is_empty() && !value.is_empty() {
                fields.insert(key, value.to_string());
            }
        }
    }
    (fields, "")
}

fn parse_allowed_tools(raw: Option<&String>) -> Vec<String> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    raw.trim_matches(['[', ']'])
        .split(',')
        .map(|s| s.trim().trim_matches('"').trim_matches('\'').trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn collect_resources(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    walk_resources(dir, "", 0, &mut out);
    out.sort();
    out
}

fn walk_resources(dir: &Path, rel: &str, depth: usize, out: &mut Vec<String>) {
    if depth > 3 || out.len() >= 100 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || name == "SKILL.md" || name == "skill.md" {
            continue;
        }
        let child = if rel.is_empty() {
            name.to_string()
        } else {
            format!("{rel}/{name}")
        };
        if kind.is_dir() {
            walk_resources(&entry.path(), &child, depth + 1, out);
        } else if kind.is_file() {
            out.push(child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ratom-skill-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_skill(root: &Path, name: &str, file: &str, body: &str) {
        let dir = root.join(name);
        fs::create_dir_all(dir.join("references")).unwrap();
        fs::write(dir.join(file), body).unwrap();
        fs::write(dir.join("references/guide.md"), "# guide").unwrap();
    }

    #[test]
    fn default_roots_are_project_then_user() {
        let roots = default_roots("/work/project");
        assert_eq!(roots.len(), if home_dir().is_some() { 2 } else { 1 });
        assert_eq!(roots[0], PathBuf::from("/work/project/.agents/skills"));
        assert_eq!(roots[1].file_name().unwrap(), "skills");
        assert!(roots[1].ends_with(".agents/skills"));
    }

    #[test]
    fn discovers_frontmatter_body_resources_and_location() {
        let root = temp_dir("frontmatter");
        write_skill(
            &root,
            "demo",
            "SKILL.md",
            "---\nname: demo\ndescription: 演示技能\nallowed-tools: [read, grep]\n---\n\n# 正文\n\n步骤一。\n",
        );
        let reg = FsSkillRegistry::with_roots([root.clone()]);
        let doc = reg.get("demo").unwrap().unwrap();
        assert_eq!(doc.name, "demo");
        assert_eq!(doc.instructions, "# 正文\n\n步骤一。");
        assert_eq!(doc.resources, vec!["references/guide.md"]);
        assert_eq!(doc.allowed_tools, vec!["read", "grep"]);
        let expected = fs::canonicalize(root.join("demo")).unwrap();
        assert_eq!(doc.location.as_deref(), Some(expected.to_str().unwrap()));
        let cat = reg.catalog();
        assert_eq!(cat.len(), 1);
        assert_eq!(cat[0].description, "演示技能");
    }

    #[test]
    fn project_overrides_user_and_accepts_lowercase_filename() {
        let project = temp_dir("project");
        let user = temp_dir("user");
        write_skill(&project, "shared", "skill.md", "---\n---\n项目版");
        write_skill(&user, "shared", "SKILL.md", "---\n---\n用户版");
        write_skill(&user, "only-user", "SKILL.md", "---\n---\n仅用户");
        let reg = FsSkillRegistry::with_roots([project, user]);
        assert_eq!(reg.get("shared").unwrap().unwrap().instructions, "项目版");
        assert_eq!(
            reg.get("only-user").unwrap().unwrap().instructions,
            "仅用户"
        );
        let names: Vec<String> = reg.catalog().into_iter().map(|s| s.name).collect();
        assert_eq!(names, vec!["only-user", "shared"]);
    }

    #[test]
    fn rejects_traversal_and_hidden_names() {
        let root = temp_dir("traversal");
        fs::create_dir_all(root.join(".hidden")).unwrap();
        fs::write(root.join(".hidden/SKILL.md"), "hidden").unwrap();
        let reg = FsSkillRegistry::with_roots([root]);
        for name in ["../escape", "a/b", ".hidden", ""] {
            assert!(reg.get(name).unwrap().is_none(), "name={name}");
        }
        assert!(reg.catalog().is_empty());
    }

    #[test]
    fn unclosed_frontmatter_does_not_leak_yaml_into_context() {
        let root = temp_dir("unclosed");
        write_skill(&root, "broken", "SKILL.md", "---\nname: broken\n# 正文");
        let reg = FsSkillRegistry::with_roots([root]);
        assert_eq!(reg.get("broken").unwrap().unwrap().instructions, "");
    }
}
