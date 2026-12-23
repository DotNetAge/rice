//! rice：最小化、可嵌入的 Agent Harness 库。
//!
//! 最小用法：
//!
//! ```no_run
//! use rice::{Agent, Bash, Outcome};
//!
//! # async fn demo() -> Result<(), rice::Error> {
//! let out = Agent::ask("当前目录下有哪些文件？")
//!     .tool(Bash::new())
//!     .run()
//!     .await?;
//! match out {
//!     Outcome::Answer { text, .. } => println!("{text}"),
//!     Outcome::Suspended { request, .. } => println!("需要外部输入: {request:?}"),
//!     Outcome::Aborted { reason, .. } => println!("中止: {reason}"),
//! }
//! # Ok(())
//! # }
//! ```
//!
//! 失败时 `run()` 返回 [`Failure`]：错误与失败时刻的完整上下文绑在一起，
//! 落盘会话不需要再自己订阅事件重放。

#![warn(missing_docs)]

pub mod agent;
pub mod context;
pub mod error;
pub mod event;
pub mod hook;
pub mod llm;
pub mod message;
pub mod runtime;
#[cfg(feature = "subagent")]
pub mod subagent;
pub mod suspend;
pub mod tool;
#[cfg(not(target_arch = "wasm32"))]
pub mod tools;
#[cfg(feature = "openai")]
pub(crate) mod transport;

pub use async_trait::async_trait;

pub use agent::{
    Agent, DEFAULT_API_KEY, DEFAULT_BASE_URL, DEFAULT_MAX_ITERATIONS, DEFAULT_MODEL,
    DEFAULT_TEMPERATURE, DEFAULT_THINKING, DEFAULT_TIMEOUT, Outcome,
};
pub use context::{Cancel, Extensions, RunCx};
pub use error::{BoxError, Error, Failure, LlmError};
pub use event::{Event, StopReason};
pub use hook::{AbortReason, AfterLlm, BeforeLlm, HookResult, LoopHook};
#[cfg(feature = "openai")]
pub use llm::OpenAi;
pub use llm::{ChatRequest, Chunk, Llm, LlmStream};
pub use message::{Message, Part, Role, ToolCall, ToolCallDelta, ToolSpec, Usage};
#[cfg(feature = "control")]
pub use runtime::{Registry, RunHandle, Status};
pub use runtime::{RunId, TaskId, new_run_id};
#[cfg(feature = "subagent")]
pub use subagent::{
    SUBAGENT_TOOL_NAME, SubAgent, SubAgentDispatcher, SubAgentReceipt, SubAgentRequest,
};
pub use suspend::{ExternalInputRequest, KIND_ASK_USER, KIND_PERMISSION};
pub use tool::{Tool, ToolExecutor, ToolOutcome, Toolbox};
#[cfg(not(target_arch = "wasm32"))]
pub use tools::Bash;
