//! 会话持久化：把 [`Session`] 实现成 JSONL 文件，跑完即落盘、下次直接从文件恢复。
//!
//! 用法：
//!
//! ```bash
//! cargo run --example session -- /tmp/chat.jsonl 你好
//! cargo run --example session -- /tmp/chat.jsonl 接着说
//! ```
//!
//! 这个例子只演示一条规则：**落盘是 [`Session`] 的职责，不是事件的职责**。
//!
//! 内核在「这一轮确定成功」之后才调 `append`，所以文件里永远只有成功轮次；
//! 事件只做事务内的动态流（给界面看），宿主不该拿它当第二份存档——
//! 那样既会重复落盘，也会把失败轮次写进去。
//!
//! 剩下两条由实现自己注意：
//!
//! 1. 历史里已有 `system` 时不要再调 `.system(...)`，否则上下文会出现两条 system。
//! 2. `reasoning` 落盘即剥离，避免严格 OpenAI 兼容端点拒绝回传的思考内容。

use std::error::Error;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use ratom::{Agent, Bash, Error as RatomError, Identity, Message, Outcome, Session, SessionId};

/// 一个文件会话：`get` 读全量、`append` 追一行。
struct FileSession {
    id: SessionId,
    workdir: PathBuf,
    sponsor: Identity,
    responder: Identity,
    messages: Vec<Message>,
    path: PathBuf,
}

impl FileSession {
    fn open(path: impl Into<PathBuf>) -> Result<Self, Box<dyn Error>> {
        let path = path.into();
        let workdir = std::env::current_dir()?;
        Ok(Self {
            id: SessionId::from_string("file-session"),
            workdir,
            sponsor: Identity::Human("user".into()),
            responder: Identity::Agent("ratom".into()),
            messages: load(&path)?,
            path,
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
        // 思考内容不回传：落盘前剥离（在克隆上改，不动内核手里那条）。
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

    let mut session = FileSession::open(&path)?;
    let has_system = session
        .get()?
        .first()
        .is_some_and(|m| matches!(m.role, ratom::Role::System));

    let mut agent = Agent::ask(question).tool(Bash::new());
    // 历史里已有 system 就不再设，避免重复。
    if !has_system {
        agent = agent.system("你是一个简洁的助手。");
    }

    let out = agent.run_with(&mut session).await?;

    match out {
        Outcome::Answer { text, usage, .. } => {
            println!("{text}\n\n[用量] {usage:?}\n[会话] {}", path.display());
        }
        Outcome::Stopped {
            request, detail, ..
        } => match (request, detail) {
            (Some(req), _) => println!("需要回答: {req:?}"),
            (None, Some(reason)) => println!("中止: {reason}"),
            (None, None) => println!("已停止"),
        },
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
