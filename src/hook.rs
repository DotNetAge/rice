//! 循环钩子。

use std::fmt;

use async_trait::async_trait;

use crate::context::RunCx;
use crate::error::BoxError;
use crate::message::{Message, ToolCall, ToolSpec};

/// `BeforeLLM` 钩子入参：即将发送给模型的完整消息序列与工具定义。
#[derive(Debug)]
pub struct BeforeLlm<'a> {
    /// 第几轮（从 0 起）。
    pub iteration: usize,
    /// 即将发送的完整消息序列（含此前钩子追加的消息）。
    pub messages: &'a [Message],
    /// 本轮可用的工具定义。
    pub tools: &'a [ToolSpec],
}

/// `AfterLLM` 钩子入参：本轮模型响应摘要。
#[derive(Debug)]
pub struct AfterLlm<'a> {
    /// 第几轮（从 0 起）。
    pub iteration: usize,
    /// 本轮回答文本。
    pub content: &'a str,
    /// 本轮思考内容；模型未返回时为空串。
    pub reasoning: &'a str,
    /// 端点给的 `finish_reason`。
    pub finish_reason: &'a str,
    /// 本轮模型发起的工具调用。
    pub tool_calls: &'a [ToolCall],
}

/// 钩子返回值。四态互斥。
pub enum HookResult {
    /// 继续循环。
    Continue,
    /// 向对话尾部追加消息后继续（立即进入本轮请求与后续快照）。
    Append(Vec<Message>),
    /// 立即中止循环，视为正常结束（`Outcome::Stopped { reason: HookAbort }`）。
    Abort(String),
    /// 以错误终止循环。
    Fail(BoxError),
}

impl fmt::Debug for HookResult {
    /// 手写而非 derive：`BoxError` 不是 `Debug`，但它承载的信息恰恰是钩子作者
    /// 调试时最想看的那部分，这里退化为它的 `Display`。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HookResult::Continue => f.write_str("Continue"),
            HookResult::Append(msgs) => f.debug_tuple("Append").field(msgs).finish(),
            HookResult::Abort(reason) => f.debug_tuple("Abort").field(reason).finish(),
            HookResult::Fail(e) => f.debug_tuple("Fail").field(&e.to_string()).finish(),
        }
    }
}

/// 循环收尾时传给 `abort` 的原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AbortReason {
    /// 循环因错误终止（含取消）。
    Error(String),
    /// 钩子中止。
    HookAbort(String),
    /// 达到最大思考轮数。
    MaxIterations,
}

/// 循环钩子：在 LLM 调用前后插入自定义逻辑。所有方法有默认实现。
#[async_trait]
pub trait LoopHook: Send + Sync {
    /// 执行优先级，数值越小越先执行；同优先级保持注册顺序。
    fn priority(&self) -> i32 {
        0
    }

    /// LLM 调用前运行。
    async fn before_llm(&self, _cx: &RunCx, _input: &BeforeLlm<'_>) -> HookResult {
        HookResult::Continue
    }

    /// LLM 返回后运行。
    async fn after_llm(&self, _cx: &RunCx, _input: &AfterLlm<'_>) -> HookResult {
        HookResult::Continue
    }

    /// 循环因错误 / 钩子中止 / 轮数耗尽收尾时调用，按与 priority 相反的顺序（LIFO）执行。
    async fn abort(&self, _cx: &RunCx, _reason: AbortReason) {}
}
