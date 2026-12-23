//! 会话持久化：每条消息 append 进 JSONL，下次运行从文件重放恢复上下文。
//!
//! 用法：
//!
//! ```bash
//! cargo run --example session -- /tmp/chat.jsonl 你好
//! cargo run --example session -- /tmp/chat.jsonl 接着说
//! ```
//!
//! 两条必须遵守的规则，都由这个例子演示：
//!
//! 1. 落盘只订阅 `Event::MessageAppended`，不要每轮重写全量快照。
//! 2. 起始上下文也会广播一次，所以恢复时要跳过文件里已有的条数，否则历史会重复。
//! 3. 历史里已有 `system` 时不要再调 `.system(...)`，否则上下文会出现两条 system；
//!    `reasoning` 落盘即剥离，避免严格 OpenAI 兼容端点拒绝回传的思考内容。

use std::error::Error;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rice::{Agent, Bash, Event, Message, Outcome};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let path = PathBuf::from(args.next().ok_or("用法: session <会话文件> [问题]")?);
    let question: String = {
        let rest: Vec<String> = args.collect();
        if rest.is_empty() {
            "你好，请用一句话介绍你自己".to_string()
        } else {
            rest.join(" ")
        }
    };

    // ── 恢复：逐行读回消息 ──
    let history = load(&path)?;
    let has_system = history
        .first()
        .is_some_and(|m| matches!(m.role, rice::Role::System));

    // ── 落盘：append 模式，事件来了就追加一行 ──
    let file = Arc::new(Mutex::new(
        OpenOptions::new().create(true).append(true).open(&path)?,
    ));
    // 起始上下文会重新广播已持久化的历史，按条数跳过，只落新增部分。
    let skip = Arc::new(AtomicUsize::new(history.len()));

    let mut agent = Agent::ask(question).tool(Bash::new()).on_event({
        let file = Arc::clone(&file);
        let skip = Arc::clone(&skip);
        move |event| {
            let Event::MessageAppended(mut msg) = event else {
                return;
            };
            // 已持久化的历史跳过；新问题与后续消息照常落盘。
            if skip
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
                .is_ok()
            {
                return;
            }
            // 思考内容不回传：落盘时剥离。
            msg.reasoning = None;
            let Ok(line) = serde_json::to_string(&msg) else {
                return;
            };
            if let Ok(mut f) = file.lock() {
                let _ = writeln!(f, "{line}");
            }
        }
    });

    // 历史里已有 system 就不再设，避免重复。
    if !has_system {
        agent = agent.system("你是一个简洁的助手。");
    }
    agent = agent.history(history);

    let out = agent.run().await?;
    let _ = file.lock().map(|mut f| f.flush());

    match out {
        Outcome::Answer { text, usage, .. } => {
            println!("{text}\n\n[用量] {usage:?}\n[会话] {}", path.display());
        }
        Outcome::Suspended { request, .. } => println!("挂起: {request:?}"),
        Outcome::Aborted { reason, .. } => println!("中止: {reason}"),
    }
    Ok(())
}

/// 逐行读取会话文件；文件不存在视为空会话。
fn load(path: &Path) -> Result<Vec<Message>, Box<dyn Error>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut messages = Vec::new();
    for line in BufReader::new(std::fs::File::open(path)?).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        messages.push(serde_json::from_str(&line)?);
    }
    Ok(messages)
}
