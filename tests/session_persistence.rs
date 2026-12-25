//! 会话持久化契约：`Session` 落盘、重放恢复、去重与 reasoning 剥离。
//!
//! 不依赖真实端点：用脚本化 `Llm` 驱动两轮会话，断言 JSONL 文件的内容。
//! 落盘走的是 [`Session::append`]，因此文件内容 === 已提交轮次，一个不多一个不少。

use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures::stream;
use ratom::{
    Agent, ChatRequest, Chunk, Error as RatomError, Identity, Llm, LlmError, LlmStream, Message,
    Role, RunCx, Session, SessionId,
};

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

/// 文件会话：`append` 追一行 JSON，`get` 读回全部。
struct FileSession {
    id: SessionId,
    workdir: PathBuf,
    sponsor: Identity,
    responder: Identity,
    messages: Vec<Message>,
    path: PathBuf,
}

impl FileSession {
    fn open(path: &Path) -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            id: SessionId::from_string("file-session"),
            workdir: std::env::current_dir()?,
            sponsor: Identity::Human("user".into()),
            responder: Identity::Agent("ratom".into()),
            messages: load(path)?,
            path: path.to_path_buf(),
        })
    }
}

impl Session for FileSession {
    fn id(&self) -> &SessionId {
        &self.id
    }

    fn workdir(&self) -> &Path {
        &self.workdir
    }

    fn sponsor(&self) -> &Identity {
        &self.sponsor
    }

    fn responder(&self) -> &Identity {
        &self.responder
    }

    fn append(&mut self, msg: &Message) -> Result<(), RatomError> {
        let mut stored = msg.clone();
        stored.reasoning = None;
        let line = serde_json::to_string(&stored)
            .map_err(|e| RatomError::State(format!("序列化消息失败: {e}")))?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| RatomError::State(format!("打开会话文件失败: {e}")))?;
        writeln!(file, "{line}").map_err(|e| RatomError::State(format!("写入会话失败: {e}")))?;
        file.flush()
            .map_err(|e| RatomError::State(format!("刷新会话失败: {e}")))?;
        self.messages.push(stored);
        Ok(())
    }

    fn get(&mut self) -> Result<Vec<Message>, RatomError> {
        Ok(self.messages.clone())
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

/// 与 `examples/session.rs` 相同的宿主逻辑：文件会话 + 有 system 时不再注 system。
async fn run_once(path: &Path, question: &str, reply: &'static str) -> Result<(), Box<dyn Error>> {
    let mut session = FileSession::open(path)?;
    let has_system = session
        .get()?
        .first()
        .is_some_and(|m| matches!(m.role, Role::System));

    let mut agent = Agent::ask(question).llm(Scripted {
        replies: vec![reply],
        calls: AtomicUsize::new(0),
    });
    if !has_system {
        agent = agent.system("你是一个简洁的助手。");
    }
    agent.run_with(&mut session).await?;
    Ok(())
}

#[tokio::test]
async fn session_appends_only_new_messages_across_runs() -> Result<(), Box<dyn Error>> {
    let path = std::env::temp_dir().join(format!("ratom-session-{}.jsonl", std::process::id()));
    let _ = fs::remove_file(&path);

    // ── 第一次运行：system 不入会话，落盘的是首问 + 回答 ──
    run_once(&path, "第一问", "first").await?;
    let first = load(&path)?;
    assert_eq!(first.len(), 2, "首轮应落盘 2 条: {first:?}");
    assert_eq!(first[0].role, Role::User);
    assert_eq!(first[0].text(), "第一问");
    assert_eq!(first[1].text(), "first");
    assert!(
        first[1].reasoning.is_none(),
        "落盘必须剥离 reasoning: {:?}",
        first[1].reasoning
    );

    // ── 第二次运行：历史不得重复，只追加新问题与新回答 ──
    run_once(&path, "第二问", "second").await?;
    let second = load(&path)?;
    assert_eq!(
        second.len(),
        4,
        "第二次运行应按增量落盘，实际 {} 条: {:?}",
        second.len(),
        second.iter().map(Message::text).collect::<Vec<_>>()
    );
    assert_eq!(
        second.iter().filter(|m| m.role == Role::System).count(),
        0,
        "system 由宿主每轮重建，不得入会话"
    );
    assert_eq!(second[2].text(), "第二问");
    assert_eq!(second[3].text(), "second");

    // 文件里不得出现 reasoning 字段名
    let raw = fs::read_to_string(&path)?;
    assert!(
        !raw.contains("reasoning"),
        "落盘文件不应含 reasoning: {raw}"
    );

    fs::remove_file(&path)?;
    Ok(())
}
