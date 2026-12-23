//! 循环钩子。

use async_trait::async_trait;

use crate::context::RunCx;
use crate::error::BoxError;
use crate::message::{Message, ToolCall, ToolSpec};

/// `BeforeLLM` 钩子入参：即将发送给模型的完整消息序列与工具定义。
pub struct BeforeLlm<'a> {
    pub iteration: usize,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
}

/// `AfterLLM` 钩子入参：本轮模型响应摘要。
pub struct AfterLlm<'a> {
    pub iteration: usize,
    pub content: &'a str,
    pub reasoning: &'a str,
    pub finish_reason: &'a str,
    pub tool_calls: &'a [ToolCall],
}

/// 钩子返回值。四态互斥。
pub enum HookResult {
    /// 继续循环。
    Continue,
    /// 向对话尾部追加消息后继续（立即进入本轮请求与后续快照）。
    Append(Vec<Message>),
    /// 立即中止循环，视为正常结束（`Outcome::Aborted`）。
    Abort(String),
    /// 以错误终止循环。
    Fail(BoxError),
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
