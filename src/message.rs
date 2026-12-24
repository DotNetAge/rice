//! 唯一标准消息结构及其配套类型。

use std::ops::AddAssign;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 消息角色。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// 系统提示。
    System,
    /// 开发者指令（部分端点支持）。
    Developer,
    /// 用户输入。
    User,
    /// 模型输出。
    Assistant,
    /// 工具结果。
    Tool,
}

impl Role {
    /// 线格式角色字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            Role::System => "system",
            Role::Developer => "developer",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }
}

/// 消息内容片段。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    /// 纯文本片段。
    Text {
        /// 文本内容。
        ///
        /// 用 `Arc<str>` 而非 `String`：上下文每轮都要整体复制给模型与快照，
        /// 共享底层缓冲让复制只搬指针。
        text: Arc<str>,
    },
    /// 图片片段（多模态输入）。
    Image {
        /// MIME 类型，如 `image/png`。
        mime: Arc<str>,
        /// base64 编码的图片数据。
        ///
        /// 用 `Arc<str>` 而非 `String`：图片是上下文里唯一体积可达兆级的字段，
        /// 内核每轮都要把完整历史复制给模型与快照，共享底层缓冲可让复制只搬指针。
        data: Arc<str>,
    },
}

/// 模型发起的一次工具调用。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCall {
    /// 调用 ID，`role=tool` 的结果消息用它配对。
    pub id: String,
    /// 工具名。
    pub name: String,
    /// 原始 JSON 文本，按模型输出原样保留。
    pub arguments: Arc<str>,
}

/// 流式工具调用增量。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCallDelta {
    /// 本次增量属于第几个调用（同一轮内从 0 起）。
    pub index: usize,
    /// 调用 ID，仅在首个增量里出现。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// 工具名，仅在首个增量里出现。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// JSON 参数片段，需要按到达顺序拼接。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
}

/// 工具声明（名称、描述、JSON Schema）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolSpec {
    /// 工具名。
    pub name: String,
    /// 用途说明，模型据此决定是否调用。
    pub description: String,
    /// JSON Schema 形式的参数定义。
    pub parameters: Value,
}

/// token 消耗。
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Usage {
    /// 输入 token 数。
    #[serde(default)]
    pub prompt_tokens: u32,
    /// 输出 token 数。
    #[serde(default)]
    pub completion_tokens: u32,
    /// 总 token 数。
    #[serde(default)]
    pub total_tokens: u32,
}

impl AddAssign for Usage {
    fn add_assign(&mut self, rhs: Usage) {
        self.prompt_tokens += rhs.prompt_tokens;
        self.completion_tokens += rhs.completion_tokens;
        self.total_tokens += rhs.total_tokens;
    }
}

/// 对话消息。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Message {
    /// 说话方。
    pub role: Role,
    /// 内容片段（文本 / 图片），可为空：只带工具调用的 assistant 消息没有内容。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<Part>,
    /// 模型输出的思考内容，独立于 `content`；是否回传由 `.echo_reasoning` 控制。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Arc<str>>,
    /// 本条 assistant 消息发起的工具调用。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// `role == Tool` 时指向它回应的那次调用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    /// 构造 system 消息。
    pub fn system(text: impl Into<Arc<str>>) -> Self {
        Self {
            role: Role::System,
            content: vec![Part::Text { text: text.into() }],
            reasoning: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// 构造 user 消息。
    pub fn user(text: impl Into<Arc<str>>) -> Self {
        Self {
            role: Role::User,
            content: vec![Part::Text { text: text.into() }],
            reasoning: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// 构造一条纯文本 assistant 消息。
    ///
    /// 内核自己产出的 assistant 消息由流式累积器构造（可能同时带 `tool_calls`），
    /// 这个构造器是给宿主用的：注入历史、伪造示例对话、写测试。
    pub fn assistant(text: impl Into<Arc<str>>) -> Self {
        Self {
            role: Role::Assistant,
            content: vec![Part::Text { text: text.into() }],
            reasoning: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// 构造与某个工具调用配对的 tool 结果消息。
    pub fn tool(call_id: &str, text: impl Into<Arc<str>>) -> Self {
        Self {
            role: Role::Tool,
            content: vec![Part::Text { text: text.into() }],
            reasoning: None,
            tool_calls: Vec::new(),
            tool_call_id: Some(call_id.to_string()),
        }
    }

    /// 构造一条只含图片片段的 user 消息。
    ///
    /// 工具回传的图片附件（`ToolResult.images`）与 `.image()` 附加的用户图片都走它：
    /// OpenAI 兼容端点的 `role=tool` 消息只接受文本，图片必须作为独立的 user 消息追加。
    pub fn images(parts: Vec<Part>) -> Self {
        Self {
            role: Role::User,
            content: parts,
            reasoning: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// 拼接全部文本片段。
    #[must_use]
    pub fn text(&self) -> String {
        let mut out = String::new();
        for part in &self.content {
            if let Part::Text { text } = part {
                out.push_str(text);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_part_roundtrips_through_json() {
        let msg = Message {
            role: Role::User,
            content: vec![
                Part::Text {
                    text: "看图".into(),
                },
                Part::Image {
                    mime: "image/png".into(),
                    data: "QUJD".into(),
                },
            ],
            reasoning: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(
            json.contains("\"data\":\"QUJD\""),
            "图片数据应扁平序列化: {json}"
        );
        let back: Message = serde_json::from_str(&json).unwrap();
        assert_eq!(back, msg);
        assert_eq!(back.text(), "看图");
    }

    #[test]
    fn cloned_image_part_shares_payload() {
        let original = Part::Image {
            mime: "image/png".into(),
            data: "QUJD".into(),
        };
        let cloned = original.clone();
        match (&original, &cloned) {
            (Part::Image { data: a, .. }, Part::Image { data: b, .. }) => assert!(
                std::sync::Arc::ptr_eq(a, b),
                "图片载荷应共享底层缓冲，而不是复制"
            ),
            _ => panic!("类型不应改变"),
        }
    }
}
