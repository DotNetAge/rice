//! 挂起请求类型。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 挂起类别：安全授权。
pub const KIND_PERMISSION: &str = "permission";
/// 挂起类别：对话式交互（用户补充信息）。
pub const KIND_ASK_USER: &str = "ask_user";

/// 工具挂起时向宿主要求外部输入的请求。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExternalInputRequest {
    /// 发起挂起的工具名。
    pub tool_name: String,
    /// 对应的 tool_call.id，内核回填。
    pub tool_call_id: String,
    /// 本次工具调用的原始参数。
    pub arguments: Value,
    /// 挂起类别：`"permission"` / `"ask_user"`。
    pub kind: String,
    /// 宿主自定义附加信息（授权范围、问题列表等）。
    pub details: Value,
}

impl ExternalInputRequest {
    fn new(tool: &str, args: Value, details: Value, kind: &str) -> Self {
        Self {
            tool_name: tool.to_string(),
            tool_call_id: String::new(),
            arguments: args,
            kind: kind.to_string(),
            details,
        }
    }

    /// 创建 `kind="permission"` 的挂起请求。
    pub fn permission(tool: &str, args: Value, details: Value) -> Self {
        Self::new(tool, args, details, KIND_PERMISSION)
    }

    /// 创建 `kind="ask_user"` 的挂起请求。
    pub fn ask_user(tool: &str, args: Value, details: Value) -> Self {
        Self::new(tool, args, details, KIND_ASK_USER)
    }
}
