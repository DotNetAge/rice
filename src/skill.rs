//! 技能：把一段指令文本按名字放进上下文。
//!
//! 技能不是执行器。它没有运行时与状态机：`SkillRegistry` 是按名字取正文的通道，
//! `SkillTool` 是把它变成一次工具调用的薄壳。默认发现实现 [`fs::FsSkillRegistry`]
//! 在 native 下按社区约定扫描 `.agents/skills` → `~/.agents/skills`（仅解析 `SKILL.md`
//! 的少量 frontmatter 字段，不引入 YAML 依赖）；宿主可注入自己的 registry 覆盖。
//! 三级渐进披露由这三层各自负责——目录归宿主的 system prompt，正文归本工具，
//! 资源文件由模型自己用 `read` 取（读取权限由宿主的 `FileState` 决定）。

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::context::RunCx;
use crate::error::BoxError;
use crate::lang::{Lang, pick};
use crate::tool::{Tool, ToolResult, truncate_marker, truncate_middle};
use crate::tools::{args, error};

#[cfg(not(target_arch = "wasm32"))]
pub mod fs;

/// 技能工具名（模型可见，snake_case）。
pub const SKILL_TOOL_NAME: &str = "skill";

/// 技能正文字符上限；超出按头尾保留截断并标注。
pub const SKILL_MAX_CHARS: usize = 20000;

/// 一份技能的正文。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDoc {
    /// 技能名（与目录名一致）。
    pub name: String,
    /// 技能正文（Markdown），原样进上下文。
    pub instructions: String,
    /// 可用资源相对路径（相对 [`Self::location`]，如 `scripts/…`、`references/…`）。
    pub resources: Vec<String>,
    /// 允许使用的工具名；空表示不限制。
    pub allowed_tools: Vec<String>,
    /// 技能所在目录（绝对路径）；用于按基准解析 `resources`，读取权限由宿主决定。
    pub location: Option<String>,
}

/// 目录项：宿主拼 system prompt 用，不进工具。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSummary {
    /// 技能名。
    pub name: String,
    /// 一行用途。
    pub description: String,
}

/// 按名称加载技能。实例即作用域：想按会话隔离就按会话构造并注入。
pub trait SkillRegistry: Send + Sync {
    /// 取一份技能；`None` 表示没有这个名字。
    fn get(&self, name: &str) -> Result<Option<SkillDoc>, BoxError>;

    /// 全部技能的目录项。
    fn catalog(&self) -> Vec<SkillSummary>;
}

/// `skill` 工具：构造期绑定 registry，每次调用都把正文全文返回。
pub struct SkillTool {
    registry: Arc<dyn SkillRegistry>,
}

impl SkillTool {
    /// 绑定一个 registry。
    pub fn new(registry: Arc<dyn SkillRegistry>) -> Self {
        Self { registry }
    }
}

fn schema(lang: Lang) -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": {"type": "string", "description": pick(lang, "技能名（与目录名一致）", "Skill name (matches the directory name)")}
        },
        "required": ["name"]
    })
}

#[async_trait]
impl Tool for SkillTool {
    fn name(&self) -> &str {
        SKILL_TOOL_NAME
    }

    fn description(&self, lang: Lang) -> &str {
        pick(
            lang,
            "按名称加载一份技能的完整指令。目录里出现的技能名都可以加载；想知道某个任务该怎么做、要用哪些工具与资源时调用。每次调用都返回全文，加载过的内容不会留在工具里，需要就再取一次。",
            "Load the full instructions of a skill by name. Any skill listed in the directory can be loaded; call it when you want to know how a task should be done and which tools and resources to use. Every call returns the full text and nothing is kept inside the tool, so load it again when you need it.",
        )
    }

    fn parameters(&self, lang: Lang) -> Value {
        schema(lang)
    }

    fn supports_parallel(&self) -> bool {
        true
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let args = args::normalize_args(SKILL_TOOL_NAME, cx.lang(), &schema(cx.lang()), &args)?;
        let lang = cx.lang();
        let Some(name_val) = args.get("name") else {
            return Err(error::missing_param(lang, SKILL_TOOL_NAME, "name").into());
        };
        let Some(name) = name_val.as_str() else {
            return Err(error::invalid_value(
                lang,
                SKILL_TOOL_NAME,
                "name",
                &name_val.to_string(),
                pick(
                    lang,
                    "name 必须是技能目录中的字符串名字",
                    "name must be the string name from the skill catalog",
                ),
            )
            .into());
        };
        if name.trim().is_empty() {
            return Err(error::invalid_value(
                lang,
                SKILL_TOOL_NAME,
                "name",
                "\"\"",
                pick(
                    lang,
                    "name 不能为空，按技能目录中的名字填写",
                    "name must not be empty; use a name from the skill catalog",
                ),
            )
            .into());
        }
        let doc = match self.registry.get(name) {
            Ok(Some(doc)) => doc,
            Ok(None) => {
                let available: Vec<String> = self
                    .registry
                    .catalog()
                    .into_iter()
                    .map(|s| s.name)
                    .collect();
                let hint = match (lang, available.is_empty()) {
                    (Lang::Zh, true) => "当前没有可用技能；先告知用户或检查宿主装配".to_string(),
                    (Lang::En, true) => {
                        "no skill is available right now; tell the user or check the host wiring"
                            .to_string()
                    }
                    (Lang::Zh, false) => format!("改用已注册的技能：{}", available.join(", ")),
                    (Lang::En, false) => {
                        format!("use one of the registered skills: {}", available.join(", "))
                    }
                };
                let kind = pick(lang, "技能", "skill");
                return Err(error::not_found(lang, kind, name, &hint).into());
            }
            Err(e) => {
                return Err(error::guide(
                    lang,
                    pick(
                        lang,
                        "调用 skill 时技能注册表读取失败",
                        "could not read the skill registry while handling skill",
                    ),
                    &error::with_detail(
                        lang,
                        pick(
                            lang,
                            "宿主注入的技能注册表返回错误",
                            "the host-injected skill registry returned an error",
                        ),
                        e,
                    ),
                    pick(
                        lang,
                        "检查技能注册表的实现，或把错误信息告知用户",
                        "check the skill registry implementation, or show the error to the user",
                    ),
                )
                .into());
            }
        };

        let mut text = truncate_middle(&doc.instructions, SKILL_MAX_CHARS, truncate_marker(lang));
        if !doc.resources.is_empty() {
            text.push_str(pick(
                lang,
                &format!("\n\n[可用资源：{}]", doc.resources.join(", ")),
                &format!("\n\n[Available resources: {}]", doc.resources.join(", ")),
            ));
            if let Some(dir) = &doc.location {
                text.push_str(pick(
                    lang,
                    &format!("\n[资源基准：{dir}]"),
                    &format!("\n[Resource base: {dir}]"),
                ));
            }
        }
        if !doc.allowed_tools.is_empty() {
            text.push_str(pick(
                lang,
                &format!("\n\n[可用工具：{}]", doc.allowed_tools.join(", ")),
                &format!("\n\n[Available tools: {}]", doc.allowed_tools.join(", ")),
            ));
        }
        Ok(ToolResult::text(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{Cancel, Extensions, RunCx};
    use crate::runtime::RunId;

    struct Fake(Option<SkillDoc>);

    impl SkillRegistry for Fake {
        fn get(&self, name: &str) -> Result<Option<SkillDoc>, BoxError> {
            Ok(self.0.clone().filter(|d| d.name == name))
        }

        fn catalog(&self) -> Vec<SkillSummary> {
            self.0
                .iter()
                .map(|d| SkillSummary {
                    name: d.name.clone(),
                    description: "d".to_string(),
                })
                .collect()
        }
    }

    fn cx() -> RunCx {
        RunCx::new(
            Cancel::new(),
            Extensions::new(),
            RunId::from("rt-skill"),
            Lang::Zh,
        )
    }

    fn tool(doc: Option<SkillDoc>) -> SkillTool {
        SkillTool::new(Arc::new(Fake(doc)))
    }

    fn doc() -> SkillDoc {
        SkillDoc {
            name: "demo".to_string(),
            instructions: "# 正文".to_string(),
            resources: vec!["references/a.md".to_string()],
            allowed_tools: vec!["read".to_string()],
            location: Some("/skills/demo".to_string()),
        }
    }

    #[tokio::test]
    async fn returns_full_text_with_resources_and_tools() {
        let out = tool(Some(doc()))
            .execute(&cx(), json!({"name": "demo"}))
            .await
            .unwrap();
        assert!(out.text.starts_with("# 正文"));
        assert!(out.text.contains("[可用资源：references/a.md]"));
        assert!(out.text.contains("[资源基准：/skills/demo]"));
        assert!(out.text.contains("[可用工具：read]"));
        assert!(out.request.is_none());
    }

    #[tokio::test]
    async fn missing_name_lists_catalog() {
        let err = tool(Some(doc()))
            .execute(&cx(), json!({"name": "nope"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("技能 \"nope\""), "{err}");
        assert!(err.contains("demo"), "{err}");
        assert!(err.contains("下一步我应该"), "{err}");
    }

    #[tokio::test]
    async fn empty_registry_says_so() {
        let err = tool(None)
            .execute(&cx(), json!({"name": "x"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("当前没有可用技能"), "{err}");
        assert!(err.contains("下一步我应该"), "{err}");
    }

    #[tokio::test]
    async fn bad_args_are_rejected_not_panicked() {
        let t = tool(Some(doc()));
        for args in [json!({}), json!({"name": ""}), json!({"name": 1})] {
            let err = t.execute(&cx(), args).await.unwrap_err().to_string();
            assert!(err.contains("下一步我应该"), "{}", err);
        }
    }

    #[tokio::test]
    async fn accepts_six_key_styles_and_guides_unknown_param() {
        let t = tool(Some(doc()));
        for key in ["Name", "name", "NAME"] {
            let out = t.execute(&cx(), json!({key: "demo"})).await.unwrap();
            assert!(out.text.starts_with("# 正文"), "key={key}");
        }
        let err = t
            .execute(&cx(), json!({"Nam": "demo"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("name") && err.contains("下一步我应该"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn long_instructions_are_truncated_with_marker() {
        let mut d = doc();
        d.instructions = "字".repeat(SKILL_MAX_CHARS + 500);
        let out = tool(Some(d))
            .execute(&cx(), json!({"name": "demo"}))
            .await
            .unwrap();
        assert!(out.text.contains("已截断"));
        assert!(out.text.chars().count() < SKILL_MAX_CHARS + 500);
    }

    #[test]
    fn schema_is_valid_and_requires_name() {
        let s = schema(Lang::Zh);
        assert_eq!(s["required"], json!(["name"]));
        assert_eq!(s["properties"]["name"]["type"], "string");
    }

    #[test]
    fn tool_name_is_frozen() {
        assert_eq!(tool(None).name(), "skill");
    }
}
