//! 会话持久化契约：追加落盘、重放恢复、去重与 reasoning 剥离。
//!
//! 不依赖真实端点：用脚本化 `Llm` 驱动两轮会话，断言 JSONL 文件的内容。

use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::stream;
use rice::{Agent, ChatRequest, Chunk, Event, Llm, LlmError, LlmStream, Message, Role, RunCx};

/// 按调用顺序返回预设回答，每次都带一段思考内容用于验证剥离。
struct Scripted {
    replies: Vec<&'static str>,
    calls: AtomicUsize,
}

#[async_trait]
impl Llm for Scripted {
    async fn stream(&self, _cx: &RunCx, _req: ChatRequest) -> Result<LlmStream, LlmError> {
        let i = self.calls.fetch_add(1, Ordering::Relaxed);
        let text = self.replies.get(i).copied().unwrap_or("done");
        let chunks = vec![
            Chunk::Thinking("内部推理".into()),
            Chunk::Content(text.into()),
            Chunk::Done {
                finish_reason: "stop".into(),
                usage: None,
            },
        ];
        Ok(Box::pin(stream::iter(
            chunks.into_iter().map(Ok::<_, LlmError>),
        )))
    }
}

fn load(path: &Path) -> Result<Vec<Message>, Box<dyn Error>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for line in BufReader::new(fs::File::open(path)?).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        out.push(serde_json::from_str(&line)?);
    }
    Ok(out)
}

/// 与 `examples/session.rs` 相同的宿主逻辑：恢复历史 + 跳过已持久化条数 + 剥离 reasoning。
async fn run_once(path: &Path, question: &str, reply: &'static str) -> Result<(), Box<dyn Error>> {
    let history = load(path)?;
    let has_system = history
        .first()
        .is_some_and(|m| matches!(m.role, Role::System));

    let file = Arc::new(Mutex::new(
        OpenOptions::new().create(true).append(true).open(path)?,
    ));
    let skip = Arc::new(AtomicUsize::new(history.len()));

    let mut agent = Agent::ask(question)
        .llm(Scripted {
            replies: vec![reply],
            calls: AtomicUsize::new(0),
        })
        .on_event({
            let file = Arc::clone(&file);
            let skip = Arc::clone(&skip);
            move |event| {
                let Event::MessageAppended(mut msg) = event else {
                    return;
                };
                if skip
                    .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
                    .is_ok()
                {
                    return;
                }
                msg.reasoning = None;
                let Ok(line) = serde_json::to_string(&msg) else {
                    return;
                };
                if let Ok(mut f) = file.lock() {
                    let _ = writeln!(f, "{line}");
                }
            }
        });
    if !has_system {
        agent = agent.system("你是一个简洁的助手。");
    }
    agent = agent.history(history);
    agent.run().await?;
    if let Ok(mut f) = file.lock() {
        f.flush()?;
    }
    Ok(())
}

#[tokio::test]
async fn session_appends_only_new_messages_across_runs() -> Result<(), Box<dyn Error>> {
    let path = std::env::temp_dir().join(format!("rice-session-{}.jsonl", std::process::id()));
    let _ = fs::remove_file(&path);

    // ── 第一次运行：system + 首问 + 回答 ──
    run_once(&path, "第一问", "first").await?;
    let first = load(&path)?;
    assert_eq!(first.len(), 3, "首轮应落盘 3 条: {first:?}");
    assert_eq!(first[0].role, Role::System);
    assert_eq!(first[1].text(), "第一问");
    assert_eq!(first[2].text(), "first");
    assert!(
        first[2].reasoning.is_none(),
        "落盘必须剥离 reasoning: {:?}",
        first[2].reasoning
    );

    // ── 第二次运行：历史不得重复，只追加新问题与新回答 ──
    run_once(&path, "第二问", "second").await?;
    let second = load(&path)?;
    assert_eq!(
        second.len(),
        5,
        "第二次运行应按增量落盘，实际 {} 条: {:?}",
        second.len(),
        second.iter().map(Message::text).collect::<Vec<_>>()
    );
    assert_eq!(
        second.iter().filter(|m| m.role == Role::System).count(),
        1,
        "system 不得重复"
    );
    assert_eq!(second[3].text(), "第二问");
    assert_eq!(second[4].text(), "second");

    // 文件里不得出现 reasoning 字段名
    let raw = fs::read_to_string(&path)?;
    assert!(
        !raw.contains("reasoning"),
        "落盘文件不应含 reasoning: {raw}"
    );

    fs::remove_file(&path)?;
    Ok(())
}
