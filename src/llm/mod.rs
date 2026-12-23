//! 模型接口与内置 OpenAI 兼容客户端。

#[cfg(feature = "openai")]
pub mod openai;
#[cfg(feature = "openai")]
mod sse;

use std::pin::Pin;

use async_trait::async_trait;
use futures::Stream;

use crate::context::RunCx;
use crate::error::LlmError;
use crate::message::{Message, ToolCallDelta, ToolSpec, Usage};

#[cfg(feature = "openai")]
pub use openai::OpenAi;

/// 一轮模型请求。
///
/// `messages` 已由内核做过工具配对规范化（`tool_call` 与 `role=tool` 结果成对且相邻），
/// 自定义 `Llm` 实现可以直接按收到的顺序发出去。
#[derive(Clone, Debug)]
pub struct ChatRequest {
    /// 模型名。
    pub model: String,
    /// 完整上下文（请求副本，内核自己的历史不受影响）。
    pub messages: Vec<Message>,
    /// 本轮可用工具定义。
    pub tools: Vec<ToolSpec>,
    /// 采样温度。
    pub temperature: f32,
    /// 是否开启模型思考（`enable_thinking`）。
    pub thinking: bool,
}

/// 归一化后的流式分片。
#[derive(Clone, Debug)]
pub enum Chunk {
    /// 回答文本增量。
    Content(String),
    /// 思考增量。
    Thinking(String),
    /// 工具调用增量。
    ToolCall(ToolCallDelta),
    /// 流尾：`finish_reason` 与 `usage` 归一化后恰好出现一次。
    Done {
        /// 端点给的结束原因；缺失时为空串。
        finish_reason: String,
        /// 端点返回的用量；不支持时 `None`。
        usage: Option<Usage>,
    },
}

/// 模型流。
pub type LlmStream = Pin<Box<dyn Stream<Item = Result<Chunk, LlmError>> + Send>>;

/// 模型客户端接口：内核只走流式一条路径。
#[async_trait]
pub trait Llm: Send + Sync {
    /// 发起一轮流式调用。
    async fn stream(&self, cx: &RunCx, req: ChatRequest) -> Result<LlmStream, LlmError>;
}
