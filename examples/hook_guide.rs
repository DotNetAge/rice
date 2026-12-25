//! 《钩子开发指南》配套示例：优先级排序、Append、AfterLLM 审计、Abort/Fail 与 LIFO 收尾。
//!
//! 用法：
//!   cargo run --example hook_guide -- --abort   # 不访问网络：演示 BeforeLLM 中止与 LIFO 收尾
//!   cargo run --example hook_guide -- --fail    # 不访问网络：演示钩子失败与 LIFO 收尾
//!   cargo run --example hook_guide -- "用一句话介绍 Rust"

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use ratom::{
    AbortReason, AfterLlm, Agent, BeforeLlm, Error, HookResult, LoopHook, Message, Outcome, RunCx,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Abort,
    Fail,
}

/// priority = -10：最先执行 BeforeLLM；中止/失败时由它触发。
struct PolicyHook {
    mode: Mode,
}

#[async_trait]
impl LoopHook for PolicyHook {
    fn priority(&self) -> i32 {
        -10
    }

    async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
        println!(
            "[策略钩子] BeforeLLM 第 {} 轮（priority=-10，最先执行）",
            input.iteration
        );
        match self.mode {
            Mode::Abort => HookResult::Abort("策略演示：主动中止".into()),
            Mode::Fail => HookResult::Fail(std::io::Error::other("策略演示：钩子失败").into()),
            Mode::Normal => HookResult::Continue,
        }
    }

    async fn abort(&self, _cx: &RunCx, reason: AbortReason) {
        println!("[策略钩子] abort 收尾: {reason:?}");
    }
}

/// priority = 0：第 0 轮 BeforeLLM 追加一条提醒消息。
struct ReminderHook {
    appended: Arc<AtomicUsize>,
}

#[async_trait]
impl LoopHook for ReminderHook {
    fn priority(&self) -> i32 {
        0
    }

    async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
        if input.iteration == 0 {
            self.appended.fetch_add(1, Ordering::Relaxed);
            println!("[提醒钩子] 第 0 轮追加提醒消息");
            return HookResult::Append(vec![Message::user("请在回答末尾加上 [已检查]")]);
        }
        HookResult::Continue
    }

    async fn abort(&self, _cx: &RunCx, reason: AbortReason) {
        println!("[提醒钩子] abort 收尾: {reason:?}");
    }
}

/// priority = 10：最后执行 BeforeLLM，审计每轮模型输出。
struct AuditHook {
    after_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl LoopHook for AuditHook {
    fn priority(&self) -> i32 {
        10
    }

    async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
        println!(
            "[审计钩子] BeforeLLM 第 {} 轮：消息 {} 条，工具 {} 个",
            input.iteration,
            input.messages.len(),
            input.tools.len()
        );
        HookResult::Continue
    }

    async fn after_llm(&self, _cx: &RunCx, input: &AfterLlm<'_>) -> HookResult {
        self.after_calls.fetch_add(1, Ordering::Relaxed);
        println!(
            "[审计钩子] AfterLLM 第 {} 轮：正文 {} 字，思考 {} 字，finish_reason={}，工具调用 {} 个",
            input.iteration,
            input.content.chars().count(),
            input.reasoning.chars().count(),
            input.finish_reason,
            input.tool_calls.len()
        );
        HookResult::Continue
    }

    async fn abort(&self, _cx: &RunCx, reason: AbortReason) {
        println!("[审计钩子] abort 收尾: {reason:?}");
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut mode = Mode::Normal;
    let mut words = Vec::new();
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--abort" => mode = Mode::Abort,
            "--fail" => mode = Mode::Fail,
            _ => words.push(arg),
        }
    }
    let question = if words.is_empty() {
        "用一句话介绍 Rust".to_string()
    } else {
        words.join(" ")
    };

    let appended = Arc::new(AtomicUsize::new(0));
    let after_calls = Arc::new(AtomicUsize::new(0));

    let result = Agent::ask(question)
        .hook(PolicyHook { mode })
        .hook(ReminderHook {
            appended: appended.clone(),
        })
        .hook(AuditHook {
            after_calls: after_calls.clone(),
        })
        .run()
        .await;

    match result {
        Ok(out) => {
            println!("终局: {:?}", out.stop());
            match out {
                Outcome::Answer { text, .. } => println!("回答: {text}"),
                Outcome::Stopped {
                    request, detail, ..
                } => match (request, detail) {
                    (Some(req), _) => println!("需要回答: {req:?}"),
                    (None, Some(reason)) => println!("中止原因: {reason}"),
                    (None, None) => println!("已停止"),
                },
            }
        }
        Err(e) => {
            println!("运行错误: {e}");
            if let Error::HookFailed(msg) = e.error() {
                println!("钩子失败消息: {msg}");
            }
            println!("失败时携带的消息条数: {}", e.messages().len());
        }
    }

    println!(
        "Reminder 追加次数: {}，AfterLLM 调用次数: {}",
        appended.load(Ordering::Relaxed),
        after_calls.load(Ordering::Relaxed)
    );
    Ok(())
}
