//! 工具协议与默认执行器。

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::context::RunCx;
use crate::error::BoxError;
use crate::input::ExternalInputRequest;
use crate::lang::Lang;
use crate::message::ToolSpec;

/// 单条工具结果文本的硬上限（字符）。
///
/// 超过后由内核做头尾保留截断（[`truncate_middle`]），`images` 不受影响。
/// 内置工具的字符预算（20000）必须低于它，保证工具自己的分页/截断指引先触发。
pub const TOOL_RESULT_MAX_CHARS: usize = 25000;

/// 头尾截断标记模板（中文 pack）；`{n}` 替换为被省略的字符数。
pub const TRUNCATE_MARKER: &str = "…已截断 {n} 字符；请缩小范围后重试…";

/// 头尾截断标记模板（英文 pack）。
pub const TRUNCATE_MARKER_EN: &str = "…truncated {n} characters; narrow the range and retry…";

/// 按语言取截断标记模板。
#[must_use]
pub fn truncate_marker(lang: Lang) -> &'static str {
    if lang.is_zh() {
        TRUNCATE_MARKER
    } else {
        TRUNCATE_MARKER_EN
    }
}

/// 工具的一次产出：回传模型的文本、可选的图片附件、可选的「要问人」请求。
///
/// **没有第二个「要不要停」的枚举**：三个出口是同一件事的三种配料；
/// 要不要停不是工具的决定，是内核看到 `request` 之后的处理（见 `DESIGN.md` §5.1）。
#[derive(Debug, Clone, Default)]
pub struct ToolResult {
    /// 回传给模型的文本（内核会按 [`TOOL_RESULT_MAX_CHARS`] 做头尾截断）。
    pub text: String,
    /// 图片附件；内核在本轮工具全部结束后作为一条 user 消息追加进上下文。
    pub images: Vec<ImageData>,
    /// 非空表示这次调用要求人给一个输入，内核就此收尾本次运行。
    pub request: Option<ExternalInputRequest>,
}

impl ToolResult {
    /// 只含文本的结果。
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            images: Vec::new(),
            request: None,
        }
    }

    /// 要求外部输入的结果。`text` 置空——模型还没资格看到结论。
    pub fn needs_input(request: ExternalInputRequest) -> Self {
        Self {
            text: String::new(),
            images: Vec::new(),
            request: Some(request),
        }
    }

    /// 是否在等人回答。
    pub fn needs_input_pending(&self) -> bool {
        self.request.is_some()
    }

    /// 追加大段结果前先看这里：是否已经有内容。
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.images.is_empty() && self.request.is_none()
    }
}

/// 一张待回传的图片（base64 编码，与 `Part::Image` 同构，零拷贝转 `Part`）。
#[derive(Debug, Clone)]
pub struct ImageData {
    /// MIME 类型，如 `image/png`。
    pub mime: String,
    /// base64 编码的图片数据。
    pub data: Arc<str>,
}

/// 头尾保留截断：字符数超过 `max_chars` 时保留头尾、省略中间，插入 `marker`。
///
/// `marker` 里的 `{n}` 会替换为被省略的字符数（不含标记本身）；不含占位符时原样插入。
/// 按字符边界切分，不会切断 UTF-8。结果字符数不超过 `max_chars`（除非 `max_chars` 小于
/// 标记本身，此时退化为只保留头部）。
pub fn truncate_middle(s: &str, max_chars: usize, marker: &str) -> String {
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_string();
    }
    // 先按「被截断数最多 total 位」估计标记长度，保证最终结果不超上限。
    let marker_upper = marker.replace("{n}", &"9".repeat(total.to_string().len()));
    let marker_upper_len = marker_upper.chars().count();
    if marker_upper_len >= max_chars {
        return s.chars().take(max_chars).collect();
    }
    let keep = max_chars - marker_upper_len;
    let head = keep.div_ceil(2);
    let tail = keep - head;
    let removed = total - keep;
    let marker = marker.replace("{n}", &removed.to_string());
    let head_str: String = s.chars().take(head).collect();
    let tail_str: String = s.chars().skip(total - tail).collect();
    format!("{head_str}{marker}{tail_str}")
}

/// 工具接口：声明元信息（与 OpenAI NativeTool 协议对齐）并执行。
#[async_trait]
pub trait Tool: Send + Sync {
    /// 工具名称（模型调用时的标识）。
    fn name(&self) -> &str;
    /// 工具用途说明，按 `lang` 取对应语言的文案。
    fn description(&self, lang: Lang) -> &str;
    /// JSON Schema 形式的参数定义，其中 `description` 字段按 `lang` 取文案。
    fn parameters(&self, lang: Lang) -> Value;
    /// 执行工具调用，`args` 为模型生成的参数。
    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError>;

    /// 是否可与同轮其它只读工具并发执行。
    ///
    /// 默认 `false`（保守）；无副作用的工具才返回 `true`。
    fn supports_parallel(&self) -> bool {
        false
    }
}

/// 工具执行器：按名称查找并执行工具。
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    /// 按名称执行工具。未注册工具返回明确错误，由内核转为工具结果回传模型。
    async fn execute(&self, cx: &RunCx, name: &str, args: Value) -> Result<ToolResult, BoxError>;

    /// 本轮可发给模型的工具定义；默认空（使用 `.tool()` 注册的工具时由内置 `Toolbox` 提供）。
    fn tools(&self, _lang: Lang) -> Vec<ToolSpec> {
        Vec::new()
    }

    /// 按工具名声明并发能力。内核只持有 `ToolExecutor`，拿不到 `Tool` 实例，
    /// 所以必须在这一层暴露；默认 `false`（自定义执行器不声明即串行）。
    fn supports_parallel(&self, _name: &str) -> bool {
        false
    }
}

/// 默认工具执行器：内部维护按名称索引的工具表。
#[derive(Default)]
pub struct Toolbox {
    tools: HashMap<String, Box<dyn Tool>>,
}

impl Toolbox {
    /// 创建空工具表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册一个工具；重名覆盖。
    pub fn register(&mut self, tool: impl Tool + 'static) -> &mut Self {
        self.register_boxed(Box::new(tool))
    }

    pub(crate) fn register_boxed(&mut self, tool: Box<dyn Tool>) -> &mut Self {
        self.tools.insert(tool.name().to_string(), tool);
        self
    }

    /// 按名称查找工具。
    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.tools.get(name).map(|t| t.as_ref())
    }

    /// 全部工具定义，按名称排序保证稳定。
    #[must_use]
    pub fn specs(&self, lang: Lang) -> Vec<ToolSpec> {
        let mut specs: Vec<ToolSpec> = self
            .tools
            .values()
            .map(|t| ToolSpec {
                name: t.name().to_string(),
                description: t.description(lang).to_string(),
                parameters: t.parameters(lang),
            })
            .collect();
        specs.sort_by(|a, b| a.name.cmp(&b.name));
        specs
    }
}

#[async_trait]
impl ToolExecutor for Toolbox {
    async fn execute(&self, cx: &RunCx, name: &str, args: Value) -> Result<ToolResult, BoxError> {
        match self.tools.get(name) {
            Some(tool) => tool.execute(cx, args).await,
            None => Err(format!(
                "ratom: {} {name:?}",
                if cx.lang().is_zh() {
                    "未注册工具"
                } else {
                    "tool is not registered"
                }
            )
            .into()),
        }
    }

    fn tools(&self, lang: Lang) -> Vec<ToolSpec> {
        self.specs(lang)
    }

    fn supports_parallel(&self, name: &str) -> bool {
        self.tools
            .get(name)
            .is_some_and(|tool| tool.supports_parallel())
    }
}

#[async_trait]
impl ToolExecutor for Box<dyn ToolExecutor> {
    async fn execute(&self, cx: &RunCx, name: &str, args: Value) -> Result<ToolResult, BoxError> {
        (**self).execute(cx, name, args).await
    }

    fn tools(&self, lang: Lang) -> Vec<ToolSpec> {
        (**self).tools(lang)
    }

    fn supports_parallel(&self, name: &str) -> bool {
        (**self).supports_parallel(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_middle_keeps_head_and_tail_with_marker() {
        let s: String = (0..100)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect();
        let out = truncate_middle(&s, 40, TRUNCATE_MARKER);
        assert!(out.chars().count() <= 40, "结果不得超上限: {out:?}");
        assert!(out.contains("已截断"), "应带截断标记: {out:?}");
        assert!(out.starts_with("abcd"), "应保留头部: {out:?}");
        assert!(out.ends_with(&s[s.len() - 5..]), "应保留尾部: {out:?}");
        // 标记里的 N 应等于被省略的字符数
        let n: usize = out
            .split("已截断 ")
            .nth(1)
            .and_then(|r| r.split(' ').next())
            .and_then(|d| d.parse().ok())
            .expect("标记应含数字");
        let kept = out.chars().count()
            - format!("…已截断 {n} 字符；请缩小范围后重试…")
                .chars()
                .count();
        assert_eq!(n + kept, 100, "保留字符数 + 截断字符数应等于原文总长");
    }

    #[test]
    fn truncate_middle_is_noop_within_budget() {
        assert_eq!(truncate_middle("hello", 5, TRUNCATE_MARKER), "hello");
        assert_eq!(truncate_middle("hello", 10, TRUNCATE_MARKER), "hello");
    }

    #[test]
    fn truncate_middle_respects_char_boundaries() {
        let s = "中文测试内容".repeat(50);
        let out = truncate_middle(&s, 60, TRUNCATE_MARKER);
        assert!(out.chars().count() <= 60);
        assert!(out.contains("已截断"));
        // 结果必须是合法 UTF-8（String 本身保证），且头尾仍是原文的字符
        assert!(out.starts_with("中文"));
        assert!(out.ends_with("内容"));
    }

    #[test]
    fn truncate_middle_marker_without_placeholder() {
        let s = "x".repeat(100);
        let out = truncate_middle(&s, 20, "[...]");
        assert_eq!(out.chars().count(), 20);
        assert!(out.contains("[...]"));
    }

    #[test]
    fn truncate_middle_tiny_budget_falls_back_to_head() {
        let s = "x".repeat(100);
        let out = truncate_middle(&s, 3, TRUNCATE_MARKER);
        assert_eq!(out, "xxx");
    }

    #[test]
    fn tool_result_text_has_no_images() {
        let r = ToolResult::text("ok");
        assert_eq!(r.text, "ok");
        assert!(r.images.is_empty());
    }
}
