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
#[derive(Clone, Debug)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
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
        finish_reason: String,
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
