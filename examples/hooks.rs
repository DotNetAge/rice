//! 循环钩子：BeforeLLM 追加提醒、AfterLLM 审计、Abort 收尾日志。
//!
//! 用法：`cargo run --example hooks -- 你好，用一句话介绍 Rust`

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use ratom::{
    AbortReason, AfterLlm, Agent, BeforeLlm, Event, HookResult, LoopHook, Message, Outcome, RunCx,
};

struct AuditHook {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl LoopHook for AuditHook {
    fn priority(&self) -> i32 {
        10
    }

    async fn before_llm(&self, cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
        println!(
            "[钩子] BeforeLLM 第 {} 轮：{} 条消息，{} 个工具（run={}）",
            input.iteration,
            input.messages.len(),
            input.tools.len(),
            cx.run_id()
        );
        if input.iteration == 0 {
            // 追加一条提醒，立即进入本轮请求与后续快照
            return HookResult::Append(vec![Message::user("回答请保持简短")]);
        }
        HookResult::Continue
    }

    async fn after_llm(&self, _cx: &RunCx, input: &AfterLlm<'_>) -> HookResult {
        self.calls.fetch_add(1, Ordering::Relaxed);
        println!(
            "[钩子] AfterLLM 第 {} 轮：content={}字 reasoning={}字 finish_reason={} tool_calls={}",
            input.iteration,
            input.content.chars().count(),
            input.reasoning.chars().count(),
            input.finish_reason,
            input.tool_calls.len()
        );
        HookResult::Continue
    }

    async fn abort(&self, _cx: &RunCx, reason: AbortReason) {
        println!("[钩子] Abort: {reason:?}");
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let question = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let question = if question.trim().is_empty() {
        "你好，用一句话介绍 Rust".to_string()
    } else {
        question
    };

    let calls = Arc::new(AtomicUsize::new(0));
    let out = Agent::ask(question)
        .hook(AuditHook {
            calls: calls.clone(),
        })
        .on_event(|event| {
            if let Event::FinalAnswer(text) = event {
                println!("\n最终答案: {text}");
            }
        })
        .run()
        .await?;

    println!("AfterLLM 调用次数: {}", calls.load(Ordering::Relaxed));
    if let Outcome::Stopped {
        detail: Some(reason),
        ..
    } = out
    {
        println!("已中止: {reason}");
    }
    Ok(())
}
