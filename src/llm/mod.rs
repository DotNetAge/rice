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

/// 采样与生成参数（与 `temperature` 同级，挂在 [`ChatRequest`] 上）。
///
/// 全部字段类型化；`None`（`stop` 为空向量）表示不设置，线格式里对应键整个省略，
/// 严格 OpenAI 端点不会收到未知或空值字段。默认值等于「一个参数都没设」，
/// 此时请求体与旧版逐键等价。
///
/// 不使用 `serde_json::Value` 充当万能载荷：每个字段的类型与线格式都在编译期固定。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelParams {
    /// 生成 token 数上限；`None` 时不发 `max_tokens`。
    pub max_tokens: Option<u32>,
    /// nucleus sampling 概率；`None` 时不发 `top_p`。
    pub top_p: Option<f32>,
    /// 候选词数（厂商扩展，Ollama / vLLM 等支持；官方 OpenAI 线协议无此字段）；`None` 时不发 `top_k`。
    pub top_k: Option<u32>,
    /// 随机种子（有符号整数）；`None` 时不发 `seed`。
    pub seed: Option<i64>,
    /// 停止序列；空向量时不发 `stop`（线格式为字符串数组）。
    pub stop: Vec<String>,
    /// 存在惩罚；`None` 时不发 `presence_penalty`。
    pub presence_penalty: Option<f32>,
    /// 频率惩罚；`None` 时不发 `frequency_penalty`。
    pub frequency_penalty: Option<f32>,
}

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
    /// 采样/生成参数聚合；缺省字段在线格式中省略。
    pub params: ModelParams,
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
