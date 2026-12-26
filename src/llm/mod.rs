//! 模型接口与内置 OpenAI 兼容客户端。

#[cfg(feature = "openai")]
pub mod openai;
#[cfg(feature = "openai")]
mod sse;

use std::collections::BTreeMap;
use std::pin::Pin;

use async_trait::async_trait;
use futures::Stream;
use serde_json::Value;

use crate::context::RunCx;
use crate::error::LlmError;
use crate::message::{Message, ToolCallDelta, ToolSpec, Usage};

/// 请求体中已由类型化字段占用、禁止经 [`ModelParams::extra`] 覆盖或重复的顶层键。
///
/// 与 `src/llm/openai.rs` 的 `WireRequest` 字段一一对应；新增类型化 wire 字段时必须同步加入。
pub const RESERVED_WIRE_KEYS: &[&str] = &[
    "model",
    "messages",
    "tools",
    "temperature",
    "stream",
    "stream_options",
    "enable_thinking",
    "max_tokens",
    "top_p",
    "top_k",
    "seed",
    "stop",
    "presence_penalty",
    "frequency_penalty",
];

/// 校验 [`ModelParams::extra`]：键非空，且不得与类型化 wire 字段（[`RESERVED_WIRE_KEYS`]）冲突。
///
/// 只做本地校验、不发请求；冲突时返回 [`LlmError::Protocol`]，错误信息可直接给宿主阅读。
pub fn validate_extra(extra: &BTreeMap<String, Value>) -> Result<(), LlmError> {
    for key in extra.keys() {
        if key.is_empty() {
            return Err(LlmError::Protocol(
                "ModelParams.extra 不允许空字符串键".to_string(),
            ));
        }
        if RESERVED_WIRE_KEYS.contains(&key.as_str()) {
            return Err(LlmError::Protocol(format!(
                "ModelParams.extra 不能包含保留键 `{key}`：该顶层键已由类型化字段占用，\
                 请改用对应的 ModelParams 字段或 Agent builder，避免覆盖或在请求体里重复发送"
            )));
        }
    }
    Ok(())
}

#[cfg(feature = "openai")]
pub use openai::OpenAi;

/// 采样与生成参数（与 `temperature` 同级，挂在 [`ChatRequest`] 上）。
///
/// 除 `extra` 外全部字段类型化；`None`（`stop` 为空向量）表示不设置，线格式里对应键整个省略，
/// 严格 OpenAI 端点不会收到未知或空值字段。默认值等于「一个参数都没设」，
/// 此时请求体与旧版逐键等价。
///
/// 不使用 `serde_json::Value` 充当万能载荷：类型化字段的类型与线格式都在编译期固定。
/// 唯一窄口径例外是 [`ModelParams::extra`]（见该字段文档与 `AGENTS.md` §2、`DESIGN.md` 决策 17），
/// 仅用于透传端点专有、尚无类型化字段的顶层键，且受保留键黑名单约束。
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
    /// 端点专有顶层键透传通道（**窄口径 `any` 例外**，见 `AGENTS.md` §2 与 `DESIGN.md` 决策 17）。
    ///
    /// 键是请求体顶层的端点专有/未类型化键（如 Ollama `/v1` 的 `reasoning_effort`、
    /// 原生 `/api/chat` 的 `think`、`keep_alive`、`options`），值为任意 JSON；
    /// 序列化时与类型化字段**平铺在同一层级**，不会嵌套在 `extra` 对象里。
    /// 键是否被端点识别取决于端点与通道，本层只负责原样透传与保留键校验。
    ///
    /// 默认空 map：不产生任何 wire 键，请求体与旧版逐键等价（不发空对象）。
    /// 保留键（[`RESERVED_WIRE_KEYS`]）禁止出现，否则发送前本地返回 `LlmError::Protocol`。
    /// 这不是业务参数的万能载荷：只用于尚无类型化字段的端点专有协议键。
    pub extra: BTreeMap<String, Value>,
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
