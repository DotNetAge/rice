//! OpenAI 兼容 HTTP SSE 客户端：请求体构建、流分片解析与归一化。

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::{
    DEFAULT_API_KEY, DEFAULT_BASE_URL, DEFAULT_ECHO_REASONING, DEFAULT_MODEL, DEFAULT_THINKING,
    DEFAULT_TIMEOUT,
};
use crate::context::RunCx;
use crate::error::LlmError;
use crate::llm::sse::{SseDecoder, SseEvent};
use crate::llm::{ChatRequest, Chunk, Llm, LlmStream, ModelParams, validate_extra};
use crate::message::{Message, Part, Role, ToolCallDelta, Usage};
use crate::transport::{ByteStream, default_transport};

/// 内置 OpenAI 兼容客户端。
#[derive(Clone, Debug)]
pub struct OpenAi {
    model: String,
    base_url: String,
    api_key: String,
    timeout: Duration,
    thinking: bool,
    echo_reasoning: bool,
}

impl OpenAi {
    /// 以指定模型创建客户端，其余配置取默认值。
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            base_url: DEFAULT_BASE_URL.to_string(),
            api_key: DEFAULT_API_KEY.to_string(),
            timeout: DEFAULT_TIMEOUT,
            thinking: DEFAULT_THINKING,
            echo_reasoning: DEFAULT_ECHO_REASONING,
        }
    }

    /// 从环境变量 `RATOM_*` 读取配置创建客户端。
    pub fn from_env() -> Self {
        let model = std::env::var("RATOM_MODEL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_MODEL.to_string());
        let mut client = Self::new(model);
        if let Ok(v) = std::env::var("RATOM_BASE_URL")
            && !v.is_empty()
        {
            client.base_url = v;
        }
        if let Ok(v) = std::env::var("RATOM_API_KEY")
            && !v.is_empty()
        {
            client.api_key = v;
        }
        client
    }

    /// 设置端点基础地址（不含 `/chat/completions`）。
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into();
        self
    }

    /// 设置 API 密钥。
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = key.into();
        self
    }

    /// 设置单次请求超时。
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = d;
        self
    }

    /// 设置是否发送 `enable_thinking`。
    pub fn thinking(mut self, on: bool) -> Self {
        self.thinking = on;
        self
    }

    /// 设置是否把历史消息中的思考内容作为 `reasoning_content` 回传给模型。
    ///
    /// 默认开启。Ollama / DeepSeek / Qwen 等端点接受该字段；严格遵循 OpenAI
    /// 规范的端点会把未知消息字段判为非法请求，此时关闭。
    pub fn echo_reasoning(mut self, on: bool) -> Self {
        self.echo_reasoning = on;
        self
    }
}

#[async_trait]
impl Llm for OpenAi {
    async fn stream(&self, cx: &RunCx, req: ChatRequest) -> Result<LlmStream, LlmError> {
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let model = if req.model.is_empty() {
            self.model.as_str()
        } else {
            req.model.as_str()
        };
        let body = build_body(model, &req, self.thinking, self.echo_reasoning)?;
        let headers = vec![
            (
                "Authorization".to_string(),
                format!("Bearer {}", self.api_key),
            ),
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Accept".to_string(), "text/event-stream".to_string()),
        ];
        let transport = default_transport();
        let bytes = transport
            .post(&url, headers, body, cx.cancel_token(), self.timeout)
            .await?;
        let state = StreamState::new(bytes);
        let stream = futures::stream::unfold(state, |mut st| async move {
            loop {
                if let Some(chunk) = st.pending.pop_front() {
                    return Some((Ok(chunk), st));
                }
                if st.done {
                    return None;
                }
                match st.bytes.next().await {
                    None => {
                        if let Err(e) = st.finish_stream() {
                            st.done = true;
                            return Some((Err(e), st));
                        }
                    }
                    Some(Err(e)) => {
                        st.done = true;
                        return Some((Err(e), st));
                    }
                    Some(Ok(bytes)) => {
                        let events = match st.decoder.push(&bytes) {
                            Ok(events) => events,
                            Err(e) => {
                                st.done = true;
                                return Some((Err(e), st));
                            }
                        };
                        if let Err(e) = st.handle_events(events) {
                            st.done = true;
                            return Some((Err(e), st));
                        }
                    }
                }
            }
        });
        Ok(Box::pin(stream))
    }
}

struct StreamState {
    bytes: ByteStream,
    decoder: SseDecoder,
    finish_reason: Option<String>,
    usage: Option<Usage>,
    pending: VecDeque<Chunk>,
    done: bool,
}

impl StreamState {
    fn new(bytes: ByteStream) -> Self {
        Self {
            bytes,
            decoder: SseDecoder::new(),
            finish_reason: None,
            usage: None,
            pending: VecDeque::new(),
            done: false,
        }
    }

    /// 字节流结束：处理解码器残留行与未分发事件，再补一次 `Done`。
    fn finish_stream(&mut self) -> Result<(), LlmError> {
        let events = self.decoder.finish()?;
        self.handle_events(events)?;
        self.push_done();
        Ok(())
    }

    fn push_done(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        self.pending.push_back(Chunk::Done {
            finish_reason: self.finish_reason.take().unwrap_or_default(),
            usage: self.usage.take(),
        });
    }

    fn handle_events(&mut self, events: Vec<SseEvent>) -> Result<(), LlmError> {
        for ev in events {
            let data = ev.data.trim();
            if data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                self.push_done();
                return Ok(());
            }
            let chunk: WireChunk = serde_json::from_str(data)
                .map_err(|e| LlmError::Protocol(format!("解析流分片失败: {e}")))?;
            if let Some(err) = chunk.error {
                return Err(LlmError::Protocol(format!(
                    "模型服务返回错误: {}",
                    err.message
                )));
            }
            if let Some(usage) = chunk.usage {
                self.usage = Some(usage);
            }
            for choice in chunk.choices {
                if let Some(fr) = choice.finish_reason
                    && !fr.is_empty()
                    && self.finish_reason.is_none()
                {
                    self.finish_reason = Some(fr);
                }
                let delta = choice.delta;
                if let Some(content) = delta.content
                    && !content.is_empty()
                {
                    self.pending.push_back(Chunk::Content(content));
                }
                if let Some(reasoning) = delta.reasoning_content
                    && !reasoning.is_empty()
                {
                    self.pending.push_back(Chunk::Thinking(reasoning));
                }
                if let Some(refusal) = delta.refusal
                    && !refusal.is_empty()
                {
                    self.pending.push_back(Chunk::Content(refusal));
                }
                for tc in delta.tool_calls {
                    let id = tc.id.filter(|s| !s.is_empty());
                    let (name, arguments) = match tc.function {
                        Some(f) => (
                            f.name.filter(|s| !s.is_empty()),
                            f.arguments.filter(|s| !s.is_empty()),
                        ),
                        None => (None, None),
                    };
                    if id.is_none() && name.is_none() && arguments.is_none() {
                        continue;
                    }
                    self.pending.push_back(Chunk::ToolCall(ToolCallDelta {
                        index: tc.index,
                        id,
                        name,
                        arguments,
                    }));
                }
            }
        }
        Ok(())
    }
}

// ── 线格式类型 ────────────────────────────────────────

#[derive(Serialize)]
struct WireRequest {
    model: String,
    messages: Vec<WireMessage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<WireTool>,
    temperature: f32,
    stream: bool,
    stream_options: StreamOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    enable_thinking: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_k: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<i64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    stop: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    presence_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frequency_penalty: Option<f32>,
    /// 端点专有顶层键，平铺进请求体；空 map 不产生任何键（见 [`ModelParams::extra`]）。
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Serialize)]
struct WireMessage {
    role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<WireContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<WireToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum WireContent {
    Text(String),
    Parts(Vec<WirePart>),
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WirePart {
    Text { text: String },
    ImageUrl { image_url: ImageUrl },
}

#[derive(Serialize)]
struct ImageUrl {
    url: String,
}

#[derive(Serialize)]
struct WireToolCall {
    id: String,
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireFunction,
}

#[derive(Serialize)]
struct WireFunction {
    name: String,
    arguments: String,
}

#[derive(Serialize)]
struct WireTool {
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireToolDef,
}

#[derive(Serialize)]
struct WireToolDef {
    name: String,
    description: String,
    parameters: Value,
}

fn build_body(
    model: &str,
    req: &ChatRequest,
    thinking: bool,
    echo_reasoning: bool,
) -> Result<Vec<u8>, LlmError> {
    validate_params(&req.params)?;
    let p = &req.params;
    let wire = WireRequest {
        model: model.to_string(),
        messages: req
            .messages
            .iter()
            .map(|m| to_wire_message(m, echo_reasoning))
            .collect(),
        tools: req
            .tools
            .iter()
            .map(|t| WireTool {
                kind: "function",
                function: WireToolDef {
                    name: t.name.clone(),
                    description: t.description.clone(),
                    parameters: t.parameters.clone(),
                },
            })
            .collect(),
        temperature: req.temperature,
        stream: true,
        stream_options: StreamOptions {
            include_usage: true,
        },
        enable_thinking: if thinking { Some(true) } else { None },
        max_tokens: p.max_tokens,
        top_p: p.top_p,
        top_k: p.top_k,
        seed: p.seed,
        stop: p.stop.clone(),
        presence_penalty: p.presence_penalty,
        frequency_penalty: p.frequency_penalty,
        extra: p.extra.clone(),
    };
    serde_json::to_vec(&wire).map_err(|e| LlmError::Protocol(format!("序列化请求失败: {e}")))
}

/// 发送前校验参数里的浮点值。
///
/// `NaN` / 无穷大无法编码为 JSON 数字（`serde_json` 会写成 `null`），严格端点必然 400，
/// 因此在本地直接判为协议错误，不把坏请求发出去。数值范围（如 `top_p` 区间、惩罚项区间）
/// 由各端点定义，内核不替端点裁剪，避免凭假设拒绝端点支持的取值。
fn validate_params(p: &ModelParams) -> Result<(), LlmError> {
    // 端点专有透传键先做保留键黑名单校验，冲突时不发请求。
    validate_extra(&p.extra)?;
    for (name, value) in [
        ("top_p", p.top_p),
        ("presence_penalty", p.presence_penalty),
        ("frequency_penalty", p.frequency_penalty),
    ] {
        if let Some(v) = value
            && !v.is_finite()
        {
            return Err(LlmError::Protocol(format!(
                "模型参数 `{name}` 必须是有限数，收到 {v}"
            )));
        }
    }
    Ok(())
}

fn to_wire_message(msg: &Message, echo_reasoning: bool) -> WireMessage {
    let content = match msg.content.as_slice() {
        // 只有"带工具调用、自己不说话"的 assistant 允许省略 content。
        // 其余角色必须发出 content 字段：DeepSeek 一类严格端点把它当必填，
        // 省掉整个字段会直接 400，而不是当成空内容。
        [] if msg.role == Role::Assistant && !msg.tool_calls.is_empty() => None,
        [] => Some(WireContent::Text(String::new())),
        [Part::Text { text }] => Some(WireContent::Text(text.to_string())),
        parts => {
            let mut out = Vec::with_capacity(parts.len());
            for part in parts {
                match part {
                    Part::Text { text } => out.push(WirePart::Text {
                        text: text.to_string(),
                    }),
                    Part::Image { mime, data } => out.push(WirePart::ImageUrl {
                        image_url: ImageUrl {
                            url: format!("data:{mime};base64,{data}"),
                        },
                    }),
                }
            }
            Some(WireContent::Parts(out))
        }
    };
    let tool_calls = if msg.tool_calls.is_empty() {
        None
    } else {
        Some(
            msg.tool_calls
                .iter()
                .map(|tc| WireToolCall {
                    id: tc.id.clone(),
                    kind: "function",
                    function: WireFunction {
                        name: tc.name.clone(),
                        arguments: tc.arguments.to_string(),
                    },
                })
                .collect(),
        )
    };
    WireMessage {
        role: msg.role.as_str(),
        content,
        reasoning_content: if echo_reasoning {
            msg.reasoning
                .as_ref()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        } else {
            None
        },
        tool_calls,
        tool_call_id: msg.tool_call_id.clone().filter(|s| !s.is_empty()),
    }
}

// ── 响应分片类型 ──────────────────────────────────────

#[derive(Deserialize)]
struct WireChunk {
    #[serde(default)]
    choices: Vec<WireChoice>,
    #[serde(default)]
    usage: Option<Usage>,
    #[serde(default)]
    error: Option<WireError>,
}

#[derive(Deserialize)]
struct WireChoice {
    #[serde(default)]
    delta: WireDelta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct WireDelta {
    #[serde(default)]
    content: Option<String>,
    /// DeepSeek / vLLM 用 `reasoning_content`，Ollama OpenAI 兼容端点用 `reasoning`。
    #[serde(default, alias = "reasoning")]
    reasoning_content: Option<String>,
    #[serde(default)]
    refusal: Option<String>,
    #[serde(default)]
    tool_calls: Vec<WireToolCallDelta>,
}

#[derive(Deserialize)]
struct WireToolCallDelta {
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<WireFunctionDelta>,
}

#[derive(Deserialize)]
struct WireFunctionDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Deserialize)]
struct WireError {
    #[serde(default)]
    message: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::RESERVED_WIRE_KEYS;
    use crate::message::{Role, ToolCall, ToolSpec};
    use serde_json::json;

    fn body_json(req: &ChatRequest, thinking: bool) -> Value {
        body_json_opts(req, thinking, true)
    }

    fn body_json_opts(req: &ChatRequest, thinking: bool, echo_reasoning: bool) -> Value {
        let body = build_body("test-model", req, thinking, echo_reasoning).unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    #[test]
    fn empty_content_is_emitted_for_strict_roles() {
        let bare_tool = Message {
            role: Role::Tool,
            content: Vec::new(),
            reasoning: None,
            tool_calls: Vec::new(),
            tool_call_id: Some("call_1".into()),
        };
        let bare_user = Message {
            role: Role::User,
            content: Vec::new(),
            reasoning: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
        };
        let silent_assistant = Message {
            role: Role::Assistant,
            content: Vec::new(),
            reasoning: None,
            tool_calls: vec![ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                arguments: "{}".into(),
            }],
            tool_call_id: None,
        };
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![bare_user, bare_tool, silent_assistant],
            tools: Vec::new(),
            temperature: 0.0,
            thinking: false,
            params: ModelParams::default(),
        };
        let v = body_json(&req, false);
        let msgs = v["messages"].as_array().unwrap();
        assert_eq!(
            msgs[0]["content"],
            json!(""),
            "空 content 的 user 消息必须发出 content 字段，不能整个省略"
        );
        assert_eq!(
            msgs[1]["content"],
            json!(""),
            "tool 消息的 content 在严格端点是必填，省略即 400"
        );
        assert_eq!(msgs[1]["tool_call_id"], json!("call_1"));
        assert!(
            msgs[2].get("content").is_none(),
            "带 tool_calls 的 assistant 允许省略 content"
        );
    }

    #[test]
    fn builds_wire_request() {
        let req = ChatRequest {
            model: "test-model".into(),
            messages: vec![
                Message::system("sys"),
                Message::user("hi"),
                Message {
                    role: Role::Assistant,
                    content: vec![],
                    reasoning: Some("think".into()),
                    tool_calls: vec![ToolCall {
                        id: "call_1".into(),
                        name: "echo".into(),
                        arguments: "{\"text\":\"hi\"}".into(),
                    }],
                    tool_call_id: None,
                },
                Message::tool("call_1", "ok"),
            ],
            tools: vec![ToolSpec {
                name: "echo".into(),
                description: "回声".into(),
                parameters: json!({"type": "object"}),
            }],
            temperature: 0.7,
            thinking: true,
            params: ModelParams::default(),
        };
        let v = body_json(&req, true);
        assert_eq!(v["model"], "test-model");
        assert_eq!(v["stream"], true);
        assert_eq!(v["stream_options"]["include_usage"], true);
        assert_eq!(v["enable_thinking"], true);
        assert_eq!(v["temperature"], 0.7);
        assert_eq!(v["messages"][0]["role"], "system");
        assert_eq!(v["messages"][0]["content"], "sys");
        assert_eq!(v["messages"][2]["reasoning_content"], "think");
        assert_eq!(v["messages"][2]["tool_calls"][0]["id"], "call_1");
        assert_eq!(v["messages"][2]["tool_calls"][0]["type"], "function");
        assert_eq!(
            v["messages"][2]["tool_calls"][0]["function"]["name"],
            "echo"
        );
        assert_eq!(
            v["messages"][2]["tool_calls"][0]["function"]["arguments"],
            "{\"text\":\"hi\"}"
        );
        assert_eq!(v["messages"][3]["role"], "tool");
        assert_eq!(v["messages"][3]["tool_call_id"], "call_1");
        assert_eq!(v["tools"][0]["type"], "function");
        assert_eq!(v["tools"][0]["function"]["name"], "echo");
        // thinking=false 时不发 enable_thinking
        let v2 = body_json(&req, false);
        assert!(v2.get("enable_thinking").is_none());
    }

    #[test]
    fn model_params_are_omitted_when_default() {
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![Message::user("hi")],
            tools: vec![],
            temperature: 0.7,
            thinking: true,
            params: ModelParams::default(),
        };
        let v = body_json(&req, true);
        for key in [
            "max_tokens",
            "top_p",
            "top_k",
            "seed",
            "stop",
            "presence_penalty",
            "frequency_penalty",
        ] {
            assert!(v.get(key).is_none(), "默认参数不得发送 {key}: {v}");
        }
        // 与旧版等价：既有七个键仍在（tools 为空时本就省略）。
        // model 由 build_body 首参（客户端配置）决定，测试 helper 固定为 test-model。
        assert_eq!(v["model"], "test-model");
        assert_eq!(v["temperature"], 0.7);
        assert_eq!(v["stream"], true);
        assert_eq!(v["stream_options"]["include_usage"], true);
        assert_eq!(v["enable_thinking"], true);
    }

    #[test]
    fn model_params_serialize_when_set() {
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![Message::user("hi")],
            tools: vec![],
            temperature: 0.7,
            thinking: false,
            params: ModelParams {
                max_tokens: Some(32),
                top_p: Some(0.9),
                top_k: Some(20),
                seed: Some(42),
                stop: vec!["\n".to_string(), "END".to_string()],
                presence_penalty: Some(0.0),
                frequency_penalty: Some(-0.5),
                extra: Default::default(),
            },
        };
        let v = body_json(&req, false);
        assert_eq!(v["max_tokens"], 32);
        assert_eq!(v["top_p"], 0.9);
        assert_eq!(v["top_k"], 20);
        assert_eq!(v["seed"], 42);
        assert_eq!(v["stop"], json!(["\n", "END"]));
        assert_eq!(v["presence_penalty"], 0.0);
        assert_eq!(v["frequency_penalty"], -0.5);
        // thinking=false 且未设参数时，enable_thinking 仍按旧规则省略。
        assert!(v.get("enable_thinking").is_none());
    }

    #[test]
    fn empty_stop_vec_is_omitted_even_when_other_params_set() {
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![Message::user("hi")],
            tools: vec![],
            temperature: 0.7,
            thinking: false,
            params: ModelParams {
                max_tokens: Some(8),
                ..ModelParams::default()
            },
        };
        let v = body_json(&req, false);
        assert_eq!(v["max_tokens"], 8);
        assert!(v.get("stop").is_none());
        assert!(v.get("top_p").is_none());
    }

    #[test]
    fn non_finite_float_params_are_rejected_before_send() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let req = ChatRequest {
                model: "m".into(),
                messages: vec![Message::user("hi")],
                tools: vec![],
                temperature: 0.7,
                thinking: false,
                params: ModelParams {
                    top_p: Some(bad),
                    ..ModelParams::default()
                },
            };
            let err = build_body("m", &req, false, true).unwrap_err();
            assert!(
                matches!(&err, LlmError::Protocol(msg) if msg.contains("top_p")),
                "非有限 top_p 应在本地报错，实际: {err:?}"
            );
        }
    }

    #[test]
    fn extra_keys_are_flattened_to_top_level() {
        let mut extra = BTreeMap::new();
        extra.insert("think".to_string(), json!(false));
        extra.insert("keep_alive".to_string(), json!("5m"));
        extra.insert("options".to_string(), json!({ "num_ctx": 2048 }));
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![Message::user("hi")],
            tools: vec![],
            temperature: 0.7,
            thinking: false,
            params: ModelParams {
                extra,
                ..ModelParams::default()
            },
        };
        let v = body_json(&req, false);
        // 平铺在请求体顶层，而不是嵌在 extra 对象里。
        assert_eq!(v["think"], false);
        assert_eq!(v["keep_alive"], "5m");
        assert_eq!(v["options"]["num_ctx"], 2048);
        assert!(v.get("extra").is_none(), "不得出现嵌套 extra 键: {v}");
        // 既有固定键仍在。
        assert_eq!(v["model"], "test-model");
        assert_eq!(v["stream"], true);
    }

    #[test]
    fn empty_extra_emits_no_key_and_keeps_legacy_key_set() {
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![Message::user("hi")],
            tools: vec![],
            temperature: 0.7,
            thinking: true,
            params: ModelParams::default(),
        };
        let v = body_json(&req, true);
        assert!(v.get("extra").is_none(), "空 extra 不得产生 extra 键: {v}");
        // tools 为空被省略；thinking=true 发 enable_thinking；七个参数键全省略。
        let keys: std::collections::BTreeSet<&str> =
            v.as_object().unwrap().keys().map(String::as_str).collect();
        let expected: std::collections::BTreeSet<&str> = [
            "model",
            "messages",
            "temperature",
            "stream",
            "stream_options",
            "enable_thinking",
        ]
        .into_iter()
        .collect();
        assert_eq!(keys, expected, "默认参数下键集合必须与旧版逐键等价: {v}");
    }

    #[test]
    fn reserved_extra_keys_are_rejected_before_send() {
        for reserved in RESERVED_WIRE_KEYS {
            let mut extra = BTreeMap::new();
            extra.insert((*reserved).to_string(), json!("override"));
            let req = ChatRequest {
                model: "m".into(),
                messages: vec![Message::user("hi")],
                tools: vec![],
                temperature: 0.7,
                thinking: false,
                params: ModelParams {
                    extra,
                    ..ModelParams::default()
                },
            };
            let err = build_body("m", &req, false, true).unwrap_err();
            assert!(
                matches!(&err, LlmError::Protocol(msg) if msg.contains(reserved)),
                "保留键 `{reserved}` 必须在发送前本地拒绝，实际: {err:?}"
            );
        }
    }

    #[test]
    fn empty_extra_key_is_rejected() {
        let mut extra = BTreeMap::new();
        extra.insert(String::new(), json!(1));
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![Message::user("hi")],
            tools: vec![],
            temperature: 0.7,
            thinking: false,
            params: ModelParams {
                extra,
                ..ModelParams::default()
            },
        };
        let err = build_body("m", &req, false, true).unwrap_err();
        assert!(
            matches!(err, LlmError::Protocol(_)),
            "空字符串键必须报 Protocol 错误"
        );
    }

    #[test]
    fn echo_reasoning_switch_controls_reasoning_content() {
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![Message {
                role: Role::Assistant,
                content: vec![Part::Text { text: "答".into() }],
                reasoning: Some("想".into()),
                tool_calls: vec![],
                tool_call_id: None,
            }],
            tools: vec![],
            temperature: 0.0,
            thinking: false,
            params: ModelParams::default(),
        };
        let on = body_json_opts(&req, false, true);
        assert_eq!(on["messages"][0]["reasoning_content"], "想");
        let off = body_json_opts(&req, false, false);
        assert!(
            off["messages"][0].get("reasoning_content").is_none(),
            "关闭后不得发送 reasoning_content: {off}"
        );
    }

    #[test]
    fn builds_multimodal_content_parts() {
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![Message {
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
                tool_calls: vec![],
                tool_call_id: None,
            }],
            tools: vec![],
            temperature: 0.0,
            thinking: false,
            params: ModelParams::default(),
        };
        let v = body_json(&req, false);
        assert_eq!(v["messages"][0]["content"][0]["type"], "text");
        assert_eq!(v["messages"][0]["content"][1]["type"], "image_url");
        assert_eq!(
            v["messages"][0]["content"][1]["image_url"]["url"],
            "data:image/png;base64,QUJD"
        );
    }

    #[test]
    fn stream_state_accumulates_and_normalizes() {
        let mut st = StreamState::new(Box::pin(futures::stream::empty()));
        let events = vec![
            SseEvent { event: None, data: "{\"choices\":[{\"delta\":{\"reasoning_content\":\"想\"}}]}".into() },
            SseEvent { event: None, data: "{\"choices\":[{\"delta\":{\"content\":\"你\"}}]}".into() },
            SseEvent { event: None, data: "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"echo\",\"arguments\":\"{\\\"a\\\":\"}}]}}]}".into() },
            SseEvent { event: None, data: "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]},\"finish_reason\":\"tool_calls\"}]}".into() },
            // usage 尾帧：choices 为空，不能清空 finish_reason
            SseEvent { event: None, data: "{\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":2,\"total_tokens\":3}}".into() },
            SseEvent { event: None, data: "[DONE]".into() },
        ];
        st.handle_events(events).unwrap();
        let chunks: Vec<Chunk> = st.pending.drain(..).collect();
        assert!(matches!(&chunks[0], Chunk::Thinking(s) if s == "想"));
        assert!(matches!(&chunks[1], Chunk::Content(s) if s == "你"));
        assert!(
            matches!(&chunks[2], Chunk::ToolCall(d) if d.index == 0 && d.id.as_deref() == Some("call_1") && d.name.as_deref() == Some("echo") && d.arguments.as_deref() == Some("{\"a\":"))
        );
        assert!(
            matches!(&chunks[3], Chunk::ToolCall(d) if d.index == 0 && d.id.is_none() && d.name.is_none() && d.arguments.as_deref() == Some("1}"))
        );
        match chunks.last().unwrap() {
            Chunk::Done {
                finish_reason,
                usage,
            } => {
                assert_eq!(finish_reason, "tool_calls");
                let u = usage.unwrap();
                assert_eq!(u.total_tokens, 3);
            }
            other => panic!("expected Done, got {other:?}"),
        }
        assert!(st.done);
    }

    #[test]
    fn stream_state_maps_error_frame_and_refusal() {
        let mut st = StreamState::new(Box::pin(futures::stream::empty()));
        let events = vec![SseEvent {
            event: None,
            data: "{\"choices\":[{\"delta\":{\"refusal\":\"无法回答\"}}]}".into(),
        }];
        st.handle_events(events).unwrap();
        assert!(matches!(st.pending.pop_front(), Some(Chunk::Content(s)) if s == "无法回答"));

        let mut st2 = StreamState::new(Box::pin(futures::stream::empty()));
        let err = st2
            .handle_events(vec![SseEvent {
                event: None,
                data: "{\"error\":{\"message\":\"boom\"}}".into(),
            }])
            .unwrap_err();
        assert!(matches!(err, LlmError::Protocol(msg) if msg.contains("boom")));
    }

    #[test]
    fn stream_state_accepts_ollama_reasoning_field() {
        // Ollama OpenAI 兼容端点把思考增量放在 delta.reasoning，而非 reasoning_content
        let mut st = StreamState::new(Box::pin(futures::stream::empty()));
        st.handle_events(vec![
            SseEvent {
                event: None,
                data: "{\"choices\":[{\"delta\":{\"content\":\"\",\"reasoning\":\"Thinking\"}}]}"
                    .into(),
            },
            SseEvent {
                event: None,
                data: "{\"choices\":[{\"delta\":{\"content\":\"答\",\"reasoning\":\"\"}}]}".into(),
            },
            SseEvent {
                event: None,
                data: "{\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}".into(),
            },
            SseEvent {
                event: None,
                data: "[DONE]".into(),
            },
        ])
        .unwrap();
        let chunks: Vec<Chunk> = st.pending.drain(..).collect();
        assert!(matches!(&chunks[0], Chunk::Thinking(s) if s == "Thinking"));
        assert!(matches!(&chunks[1], Chunk::Content(s) if s == "答"));
        assert!(matches!(&chunks[2], Chunk::Done { finish_reason, .. } if finish_reason == "stop"));
    }

    #[test]
    fn finish_stream_flushes_trailing_event_without_newline() {
        let mut st = StreamState::new(Box::pin(futures::stream::empty()));
        st.decoder
            .push(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"tail\"},\"finish_reason\":\"stop\"}]}",
            )
            .unwrap();
        st.finish_stream().unwrap();
        let chunks: Vec<Chunk> = st.pending.drain(..).collect();
        assert!(matches!(&chunks[0], Chunk::Content(s) if s == "tail"));
        assert!(matches!(&chunks[1], Chunk::Done { finish_reason, .. } if finish_reason == "stop"));
    }
}
