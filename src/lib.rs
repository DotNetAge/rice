//! ratom：最小化、可嵌入的 Agent Harness 库。
//!
//! 最小用法：
//!
//! ```no_run
//! use ratom::{Agent, Bash, Outcome};
//!
//! # async fn demo() -> Result<(), ratom::Error> {
//! let out = Agent::ask("当前目录下有哪些文件？")
//!     .tool(Bash::new())
//!     .run()
//!     .await?;
//! match out {
//!     Outcome::Answer { text, .. } => println!("{text}"),
//!     Outcome::Stopped { request, detail, .. } => match (request, detail) {
//!         (Some(req), _) => println!("需要人回答: {req:?}"),
//!         (None, Some(reason)) => println!("中止: {reason}"),
//!         (None, None) => println!("已停止"),
//!     },
//! }
//! # Ok(())
//! # }
//! ```
//!
//! 失败时 `run()` 返回 [`Failure`]：错误与失败时刻的完整上下文绑在一起，
//! 宿主不需要再自己订阅事件重放。
//!
//! 要让对话留下来，实现 [`Session`] 并用 `run_with(&mut session)`：内核在
//! 「这一轮确定成功」之后才 `append`，事件只做事务内的动态流，不兼任存档。
//!
//! 模型面文案默认英文；中文模型调一次 [`Agent::use_zh()`] 即整套转中文。

#![warn(missing_docs)]

pub mod agent;
mod base64;
pub mod context;
pub mod error;
pub mod event;
pub mod hook;
pub mod input;
mod lang;
pub mod llm;
pub mod mcp;
pub mod message;
pub mod runtime;
pub mod session;
pub mod skill;
pub mod tool;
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
pub use input::{ExternalInputRequest, ExternalReply};
pub use lang::Lang;
#[cfg(feature = "openai")]
pub use llm::OpenAi;
pub use llm::{
    ChatRequest, Chunk, Llm, LlmStream, ModelParams, RESERVED_WIRE_KEYS, validate_extra,
};
pub use mcp::{McpConfig, McpServerConfig, McpToolProvider};
pub use message::{Message, Part, Role, ToolCall, ToolCallDelta, ToolSpec, Usage};
#[cfg(feature = "control")]
pub use runtime::{Registry, RunHandle, Status};
pub use runtime::{RunId, new_run_id};
pub use session::{Identity, MemorySession, Session, SessionId};
#[cfg(not(target_arch = "wasm32"))]
pub use skill::fs::FsSkillRegistry;
pub use skill::{
    SKILL_MAX_CHARS, SKILL_TOOL_NAME, SkillDoc, SkillRegistry, SkillSummary, SkillTool,
};
pub use tool::{
    ImageData, TOOL_RESULT_MAX_CHARS, TRUNCATE_MARKER, TRUNCATE_MARKER_EN, Tool, ToolExecutor,
    ToolResult, Toolbox, truncate_middle,
};
#[cfg(not(target_arch = "wasm32"))]
pub use tools::Bash;
