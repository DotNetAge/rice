//! 错误类型。

use std::fmt;
use std::sync::Arc;

use crate::message::Message;

/// 工具、钩子、子代理派发器可返回的通用错误类型。
pub type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// 一次运行失败的原因。
#[derive(Debug)]
#[non_exhaustive]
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

/// 一次运行失败：错误本身，以及失败那一刻的完整上下文。
///
/// `run()` 返回它而不是裸 [`Error`]，因为会话的价值全在上下文里：跑完 19 轮、
/// 第 20 轮请求超时，宿主仍需要那 19 轮消息才能落盘或续跑。把两者绑在一个类型里，
/// 「拿到了错误却丢了历史」这种状态不再可表示。
///
/// 只是想把错误往上抛时，`?` 会经 [`From<Failure> for Error`] 丢掉上下文；
/// 需要上下文时用 [`Failure::messages`] 或 [`Failure::into_parts`]。
#[derive(Debug)]
pub struct Failure {
    error: Error,
    messages: Arc<[Message]>,
}

impl Failure {
    /// 由错误与失败时刻的上下文构造。
    pub fn new(error: Error, messages: Arc<[Message]>) -> Self {
        Self { error, messages }
    }

    /// 失败原因。
    pub fn error(&self) -> &Error {
        &self.error
    }

    /// 失败那一刻内核已累积的全部消息（含起始 system / 历史 / 本轮已完成的往返）。
    ///
    /// 上下文在最早失败点（构建起始消息时的配置错误）为空切片。
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// 拆成错误与上下文。
    pub fn into_parts(self) -> (Error, Arc<[Message]>) {
        (self.error, self.messages)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for Failure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// 丢弃上下文，退化为普通错误。`?` 在 `Result<_, Error>` 函数里依赖它。
impl From<Failure> for Error {
    fn from(f: Failure) -> Self {
        f.error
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
    Http {
        /// HTTP 状态码。
        status: u16,
        /// 响应体前 4 KiB（已按字符边界截断）。
        body: String,
    },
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
