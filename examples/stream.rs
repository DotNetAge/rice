//! 打印完整事件流：每种事件的类型与载荷（对应 DESIGN.md 3.3 的 14 种事件）。
//!
//! 用法：`cargo run --example stream -- 你好`

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rice::{Agent, Bash, Event, Outcome};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let question = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let question = if question.trim().is_empty() {
        "你好，请用一句话介绍你自己".to_string()
    } else {
        question
    };

    let seq = Arc::new(AtomicUsize::new(0));
    let seq2 = seq.clone();
    let out = Agent::ask(question)
        .tool(Bash::new())
        .on_event(move |event| {
            let n = seq2.fetch_add(1, Ordering::Relaxed) + 1;
            match event {
                Event::ThinkingDelta(d) => println!("{n:02} thinking_delta {d:?}"),
                Event::ContentDelta(d) => println!("{n:02} content_delta {d:?}"),
                Event::ToolUseDelta(d) => println!("{n:02} tool_use_delta {d:?}"),
                Event::ThinkingDone => println!("{n:02} thinking_done"),
                Event::TokenUsage {
                    iteration,
                    usage,
                    duration,
                } => println!(
                    "{n:02} token_usage iteration={iteration} usage={usage:?} duration={duration:?}"
                ),
                Event::LoopEnd { iteration } => println!("{n:02} loop_end iteration={iteration}"),
                Event::ToolExecStart {
                    name,
                    call_id,
                    args,
                } => println!("{n:02} tool_exec_start name={name} call_id={call_id} args={args}"),
                Event::ToolExecEnd {
                    name,
                    call_id,
                    success,
                    result,
                    error,
                    ..
                } => println!(
                    "{n:02} tool_exec_end name={name} call_id={call_id} success={success} result={result:?} error={error:?}"
                ),
                Event::MessageAppended(msg) => println!(
                    "{n:02} message_appended role={:?} parts={} tool_calls={}",
                    msg.role,
                    msg.content.len(),
                    msg.tool_calls.len()
                ),
                Event::MessagesSnapshot(ms) => {
                    println!("{n:02} messages_snapshot len={}", ms.len())
                }
                Event::Suspend(req) => println!(
                    "{n:02} suspend kind={} tool={} call_id={}",
                    req.kind, req.tool_name, req.tool_call_id
                ),
                Event::FinalAnswer(text) => println!("{n:02} final_answer {text:?}"),
                Event::Stop(reason) => println!("{n:02} stop {reason:?}"),
                Event::Complete(ms) => println!("{n:02} complete len={}", ms.len()),
            }
        })
        .run()
        .await?;

    match out {
        Outcome::Answer { text, usage, .. } => {
            println!("\n答案: {text}\n用量: {usage:?}");
        }
        Outcome::Suspended { request, .. } => println!("\n挂起: {request:?}"),
        Outcome::Aborted { reason, .. } => println!("\n中止: {reason}"),
    }
    Ok(())
}
