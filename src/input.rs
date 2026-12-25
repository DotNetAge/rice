//! 「停下来问人」的两张单据：请求与回答。
//!
//! 工具需要人给一个输入（授权、选择）时，把请求放进自己的结果里返回，内核看到就
//! 把这次运行正常收尾——**这不是等待**，运行已经结束，宿主补答复后再起一次。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::lang::Lang;

/// 工具向宿主要求外部输入的请求。
///
/// 只描述「要问什么」，不描述「问到哪一步」——内核不持有任何与它相关的状态。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ExternalInputRequest {
    /// 发起请求的工具名。
    pub tool_name: String,
    /// 对应的 `tool_call.id`。工具可留空，由内核回填。
    pub tool_call_id: String,
    /// 本次工具调用的原始参数。
    pub arguments: Value,
    /// 宿主自定义的附加信息（授权范围、问题列表等），必须可序列化——
    /// 请求要跨进程、跨语言边界（GUI / TUI / WebSocket）。
    pub details: Value,
}

impl ExternalInputRequest {
    /// 构造请求。`tool_call_id` 留空，由内核在收尾前回填。
    pub fn new(tool: &str, args: Value, details: Value) -> Self {
        Self {
            tool_name: tool.to_string(),
            tool_call_id: String::new(),
            arguments: args,
            details,
        }
    }

    /// 指定调用 ID（宿主重建请求、写测试时用）。
    #[must_use]
    pub fn with_call_id(mut self, call_id: impl Into<String>) -> Self {
        self.tool_call_id = call_id.into();
        self
    }
}

/// 人对一次 [`ExternalInputRequest`] 的回答。
///
/// 只有两个字段，覆盖提问与授权两种场景：**取消不是暂停，是一次回答**——
/// 它归入「不配合」，`approved = false`。「人」这个输入源因此必定返回。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExternalReply {
    /// 配不配合。
    pub approved: bool,
    /// 回答内容或拒绝理由，可空。
    pub answer: Option<String>,
}

impl ExternalReply {
    /// 配合，不带内容（授权通过）。
    pub fn approve() -> Self {
        Self {
            approved: true,
            answer: None,
        }
    }

    /// 配合，附内容（回答提问）。
    pub fn answer(text: impl Into<String>) -> Self {
        Self {
            approved: true,
            answer: Some(text.into()),
        }
    }

    /// 不配合（拒绝授权 / 用户取消），可带理由。
    pub fn deny(reason: impl Into<String>) -> Self {
        Self {
            approved: false,
            answer: Some(reason.into()),
        }
    }

    /// 不配合，不给理由（用户取消）。
    pub fn cancel() -> Self {
        Self {
            approved: false,
            answer: None,
        }
    }

    /// 转成回灌给模型的文本。宿主持有 `ExternalReply` 时用它造配对的那条 `role=tool` 消息。
    pub fn as_tool_text(&self, lang: Lang) -> String {
        match (self.approved, self.answer.as_deref(), lang) {
            (true, Some(a), Lang::Zh) => format!("用户已授权：{a}"),
            (true, Some(a), Lang::En) => format!("The user approved: {a}"),
            (true, None, Lang::Zh) => "用户已授权".to_string(),
            (true, None, Lang::En) => "The user approved.".to_string(),
            (false, Some(r), Lang::Zh) => format!("用户未授权：{r}"),
            (false, Some(r), Lang::En) => format!("The user denied: {r}"),
            (false, None, Lang::Zh) => "用户未授权".to_string(),
            (false, None, Lang::En) => "The user denied.".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_starts_without_call_id() {
        let req = ExternalInputRequest::new("bash", json!({"command": "ls"}), json!({}));
        assert!(req.tool_call_id.is_empty());
        assert_eq!(req.tool_name, "bash");
        assert_eq!(req.with_call_id("call_1").tool_call_id, "call_1");
    }

    #[test]
    fn request_roundtrips_through_json() {
        let req = ExternalInputRequest::new(
            "bash",
            json!({"command": "ls"}),
            json!({"scope": "sandbox"}),
        )
        .with_call_id("call_9");
        let json = serde_json::to_string(&req).unwrap();
        let back: ExternalInputRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);
    }

    #[test]
    fn reply_has_exactly_two_shapes_per_field() {
        assert!(ExternalReply::approve().approved);
        assert!(!ExternalReply::cancel().approved);
        assert_eq!(
            ExternalReply::answer("用 Redis").as_tool_text(Lang::Zh),
            "用户已授权：用 Redis"
        );
        assert_eq!(
            ExternalReply::deny("不许写系统目录").as_tool_text(Lang::Zh),
            "用户未授权：不许写系统目录"
        );
        assert_eq!(ExternalReply::cancel().as_tool_text(Lang::Zh), "用户未授权");
    }

    #[test]
    fn reply_roundtrips_through_json() {
        let reply = ExternalReply::answer("ok");
        let json = serde_json::to_string(&reply).unwrap();
        let back: ExternalReply = serde_json::from_str(&json).unwrap();
        assert_eq!(back, reply);
    }
}
