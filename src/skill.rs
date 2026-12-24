//! 技能：把一段指令文本按名字放进上下文。
//!
//! 技能不是执行器。它没有运行时、没有状态机、不解析 Markdown：宿主扫目录、读
//! frontmatter、拼目录，rice 只提供一个按名字取正文的通道，和把它变成一次工具调用
//! 的薄壳。三级渐进披露由这三层各自负责——目录归宿主的 system prompt，正文归本工具，
//! 资源文件由模型自己用 `read` 取。

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::context::RunCx;
use crate::error::BoxError;
use crate::tool::{TRUNCATE_MARKER, Tool, ToolResult, truncate_middle};

/// 技能工具名（模型可见，snake_case）。
pub const SKILL_TOOL_NAME: &str = "skill";

/// 技能正文字符上限；超出按头尾保留截断并标注。
pub const SKILL_MAX_CHARS: usize = 20000;

/// 一份技能的正文。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDoc {
    /// 技能名（与目录名一致）。
    pub name: String,
    /// 技能正文（Markdown），原样进上下文。
    pub instructions: String,
    /// 可用资源相对路径（`scripts/…`、`references/…`）。
    pub resources: Vec<String>,
    /// 允许使用的工具名；空表示不限制。
    pub allowed_tools: Vec<String>,
}

/// 目录项：宿主拼 system prompt 用，不进工具。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": {"type": "string", "description": "技能名（与目录名一致）"}
        },
        "required": ["name"]
    })
}

#[async_trait]
impl Tool for SkillTool {
    fn name(&self) -> &str {
        SKILL_TOOL_NAME
    }

    fn description(&self) -> &str {
        "按名称加载一份技能的完整指令。目录里出现的技能名都可以加载；想知道某个任务该怎么做、要用哪些工具与资源时调用。每次调用都返回全文，加载过的内容不会留在工具里，需要就再取一次。"
    }

    fn parameters(&self) -> Value {
        schema()
    }

    fn supports_parallel(&self) -> bool {
        true
    }

    async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let Some(name) = args.get("name").and_then(Value::as_str) else {
            return Ok(ToolResult::text("加载失败：name 必须是字符串"));
        };
        if name.is_empty() {
            return Ok(ToolResult::text("加载失败：name 不能为空"));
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
                let hint = if available.is_empty() {
                    "当前没有可用技能".to_string()
                } else {
                    format!("可用技能：{}", available.join(", "))
                };
                return Ok(ToolResult::text(format!(
                    "加载失败：没有名为 {name} 的技能。{hint}"
                )));
            }
            Err(e) => return Ok(ToolResult::text(format!("加载失败：{e}"))),
        };

        let mut text = truncate_middle(&doc.instructions, SKILL_MAX_CHARS, TRUNCATE_MARKER);
        if !doc.resources.is_empty() {
            text.push_str(&format!("\n\n[可用资源：{}]", doc.resources.join(", ")));
        }
        if !doc.allowed_tools.is_empty() {
            text.push_str(&format!("\n\n[可用工具：{}]", doc.allowed_tools.join(", ")));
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
        RunCx::new(Cancel::new(), Extensions::new(), RunId::from("rt-skill"))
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
        assert!(out.text.contains("[可用工具：read]"));
        assert!(out.request.is_none());
    }

    #[tokio::test]
    async fn missing_name_lists_catalog() {
        let out = tool(Some(doc()))
            .execute(&cx(), json!({"name": "nope"}))
            .await
            .unwrap();
        assert!(out.text.starts_with("加载失败：没有名为 nope 的技能"));
        assert!(out.text.contains("可用技能：demo"));
    }

    #[tokio::test]
    async fn empty_registry_says_so() {
        let out = tool(None)
            .execute(&cx(), json!({"name": "x"}))
            .await
            .unwrap();
        assert!(out.text.contains("当前没有可用技能"));
    }

    #[tokio::test]
    async fn bad_args_are_rejected_not_panicked() {
        let t = tool(Some(doc()));
        for args in [json!({}), json!({"name": ""}), json!({"name": 1})] {
            let out = t.execute(&cx(), args).await.unwrap();
            assert!(out.text.starts_with("加载失败："), "{}", out.text);
        }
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
        let s = schema();
        assert_eq!(s["required"], json!(["name"]));
        assert_eq!(s["properties"]["name"]["type"], "string");
    }

    #[test]
    fn tool_name_is_frozen() {
        assert_eq!(tool(None).name(), "skill");
    }
}
