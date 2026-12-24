//! 会话协议与默认的内存实现。
//!
//! 会话是内核里唯一有状态的东西，也是唯一被 `&mut` 借用的东西。它只做两件事：
//! 保存已提交的消息、把它们交回去。裁剪、压缩、检索都不在这一层。

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::message::Message;

/// 会话标识。
///
/// 格式：`<毫秒时间戳 base36>-<8 位随机 base36>`。时间前缀让同目录下的会话
/// 按创建顺序即可排序，随机后缀保证同毫秒内不撞。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(String);

impl SessionId {
    /// 生成一个新标识。
    pub fn new() -> Self {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Self(format!("{}-{}", to_base36(ts), random_base36()))
    }

    /// 由既有字符串还原（读取落盘会话时用）。
    pub fn from_string(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// 借用内部字符串。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 会话中的一方。
///
/// `Human` 与 `Agent` 各带一个名字，`System` 是无名的一方（自动化任务、定时器）。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub enum Identity {
    /// 人。
    Human(String),
    /// 某个 Agent。
    Agent(String),
    /// 系统自身。
    System,
}

impl fmt::Display for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Identity::Human(name) => write!(f, "human:{name}"),
            Identity::Agent(name) => write!(f, "agent:{name}"),
            Identity::System => f.write_str("system"),
        }
    }
}

/// 一次对话的载体。
///
/// 六个成员：四个读元信息（这是哪个会话、在哪个目录、谁问的、谁答的），
/// 两个是数据面（追加一条、取出全部）。**接口上不做批量追加、按区间读取、回滚**——
/// 一旦有了这些，实现就得支持部分提交，而事务语义正是要避免部分提交。
///
/// `get` 与 `append` 要 `&mut self`：取历史可能需要打开文件、定位、反序列化，
/// 用 `&self` 会迫使实现内部塞 `RefCell` 或 `Mutex`，那是把实现的难处转嫁给协议。
pub trait Session {
    /// 会话标识。
    fn id(&self) -> &SessionId;

    /// 会话所属工作目录（多工作区的实现按它分区）。
    fn workdir(&self) -> &Path;

    /// 发起者。
    fn sponsor(&self) -> &Identity;

    /// 应答者。构造期不变量：与 [`Session::sponsor`] 不同。
    fn responder(&self) -> &Identity;

    /// 追加一条消息。内核只在「这一轮确定成功」之后调用。
    fn append(&mut self, msg: &Message) -> Result<(), Error>;

    /// 取出已提交的全部消息，顺序即追加顺序。
    fn get(&mut self) -> Result<Vec<Message>, Error>;
}

/// 进程内的会话：跑完即弃，语义是「这次对话不存」。
///
/// 它既是 [`crate::Agent::run`] 的默认载体，也是所有测试的基线。落盘、远程、
/// 加密都是同一个 [`Session`] 接口的别的实现，内核不知道差别。
#[derive(Clone, Debug)]
pub struct MemorySession {
    id: SessionId,
    workdir: PathBuf,
    sponsor: Identity,
    responder: Identity,
    messages: Vec<Message>,
}

impl MemorySession {
    /// 以指定的发起者 / 应答者构造。两者相同则返回 [`Error::State`]。
    pub fn new(sponsor: Identity, responder: Identity) -> Result<Self, Error> {
        if sponsor == responder {
            return Err(Error::State(format!(
                "会话发起者与应答者不能相同: {sponsor}"
            )));
        }
        let workdir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Ok(Self {
            id: SessionId::new(),
            workdir,
            sponsor,
            responder,
            messages: Vec::new(),
        })
    }

    /// 指定会话标识（测试与恢复场景）。
    #[must_use]
    pub fn with_id(mut self, id: SessionId) -> Self {
        self.id = id;
        self
    }

    /// 指定工作目录。
    #[must_use]
    pub fn with_workdir(mut self, workdir: impl Into<PathBuf>) -> Self {
        self.workdir = workdir.into();
        self
    }

    /// 已提交消息条数。
    pub fn len(&self) -> usize {
        self.messages.len()
    }

    /// 是否还没有任何已提交消息。
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }
}

impl Default for MemorySession {
    /// 单 Agent 场景的默认身份：人问、Agent 答。
    fn default() -> Self {
        Self::new(
            Identity::Human("user".to_string()),
            Identity::Agent("assistant".to_string()),
        )
        .expect("默认身份必然不同")
    }
}

impl Session for MemorySession {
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

    fn append(&mut self, msg: &Message) -> Result<(), Error> {
        self.messages.push(msg.clone());
        Ok(())
    }

    fn get(&mut self) -> Result<Vec<Message>, Error> {
        Ok(self.messages.clone())
    }
}

fn to_base36(mut value: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".to_string();
    }
    let mut buf = Vec::with_capacity(13);
    while value > 0 {
        buf.push(DIGITS[(value % 36) as usize]);
        value /= 36;
    }
    buf.reverse();
    String::from_utf8(buf).unwrap_or_default()
}

fn random_base36() -> String {
    static FALLBACK: AtomicU64 = AtomicU64::new(0);
    let mut buf = [0u8; 8];
    let value = if getrandom::fill(&mut buf).is_ok() {
        u64::from_le_bytes(buf)
    } else {
        FALLBACK.fetch_add(1, Ordering::SeqCst)
    };
    let s = to_base36(value);
    if s.len() >= 8 {
        s[s.len() - 8..].to_string()
    } else {
        format!("{s:0>8}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> MemorySession {
        MemorySession::default()
    }

    #[test]
    fn default_identity_invariant_holds() {
        let s = session();
        assert_ne!(s.sponsor(), s.responder());
        assert_eq!(s.sponsor(), &Identity::Human("user".to_string()));
    }

    #[test]
    fn same_identity_is_rejected() {
        let err = MemorySession::new(Identity::System, Identity::System).unwrap_err();
        assert!(matches!(err, Error::State(_)), "应报 State 错误: {err}");
    }

    #[test]
    fn append_then_get_returns_same_order() {
        let mut s = session();
        assert!(s.is_empty());
        s.append(&Message::user("第一句")).unwrap();
        s.append(&Message::assistant("第二句")).unwrap();
        let msgs = s.get().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].text(), "第一句");
        assert_eq!(msgs[1].text(), "第二句");
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn get_is_repeatable_and_does_not_drain() {
        let mut s = session();
        s.append(&Message::user("唯一一条")).unwrap();
        assert_eq!(s.get().unwrap().len(), 1);
        assert_eq!(s.get().unwrap().len(), 1);
    }

    #[test]
    fn session_id_format_is_stable() {
        let a = SessionId::new();
        let b = SessionId::new();
        assert_ne!(a, b);
        let (ts, suffix) = a.as_str().split_once('-').expect("应含分隔符");
        assert!(!ts.is_empty() && ts.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_eq!(suffix.len(), 8);
        assert!(suffix.chars().all(|c| c.is_ascii_alphanumeric()));
    }

    #[test]
    fn identity_roundtrips_through_json() {
        for id in [
            Identity::Human("ray".into()),
            Identity::Agent("planner".into()),
            Identity::System,
        ] {
            let json = serde_json::to_string(&id).unwrap();
            let back: Identity = serde_json::from_str(&json).unwrap();
            assert_eq!(back, id);
        }
    }
}
