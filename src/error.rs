//! 错误类型。

use std::fmt;

/// 工具、钩子、子代理派发器可返回的通用错误类型。
pub type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// 一次运行失败的原因。
#[derive(Debug)]
pub enum Error {
    /// 达到最大思考轮数，仍未得到最终答案。
    MaxIterations,
    /// 运行被取消。
    Cancelled,
    /// 钩子返回 `HookResult::Fail`。
    HookFailed(String),
    /// 模型调用失败（传输 / 协议 / HTTP）。
    Llm(LlmError),
    /// 配置或输入错误（如图片读取失败）。
    Config(String),
    /// 控制平面状态错误（ID 冲突、终态复用等）。
    State(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::MaxIterations => write!(f, "达到最大思考轮数，仍未得到最终答案"),
            Error::Cancelled => write!(f, "运行已取消"),
            Error::HookFailed(reason) => write!(f, "钩子执行失败: {reason}"),
            Error::Llm(e) => write!(f, "{e}"),
            Error::Config(msg) => write!(f, "{msg}"),
            Error::State(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Llm(e) => Some(e),
            _ => None,
        }
    }
}

impl From<LlmError> for Error {
    fn from(e: LlmError) -> Self {
        Error::Llm(e)
    }
}

/// 模型调用（OpenAI 兼容 HTTP SSE）失败的原因。
#[derive(Debug)]
pub enum LlmError {
    /// 服务端返回非 2xx。
    Http { status: u16, body: String },
    /// 网络或传输层错误。
    Transport(String),
    /// SSE / JSON 解析失败，或流内 error 帧。
    Protocol(String),
    /// 请求超时。
    Timeout,
}

impl fmt::Display for LlmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LlmError::Http { status, body } => write!(f, "模型服务返回错误 HTTP {status}: {body}"),
            LlmError::Transport(msg) => write!(f, "模型请求传输失败: {msg}"),
            LlmError::Protocol(msg) => write!(f, "模型响应协议错误: {msg}"),
            LlmError::Timeout => write!(f, "模型请求超时"),
        }
    }
}

impl std::error::Error for LlmError {}
