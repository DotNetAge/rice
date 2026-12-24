//! 宿主注入契约：状态与授权 trait（实例即作用域，不引入 Session / Scope）。
//!
//! 这些 trait 的实例经 `Agent::value(...)` 注入（类型即键，统一用 `Arc<dyn Trait>`），
//! 工具在 `execute` 时用 `cx.get::<Arc<dyn T>>()` 取；取不到按缺省降级表处理。

use std::path::Path;
use std::time::SystemTime;

use serde_json::Value;

/// 读前写 / 过期检测的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaleCheck {
    /// 记录存在且内容未变（mtime 相同，或 mtime 不同但内容哈希相同）。
    Fresh,
    /// 读取后文件已被修改（mtime 与内容哈希都变了）。
    Stale,
    /// 当前实例没有该路径的读取记录。
    NotRead,
}

/// 读前写状态存储（仅 3 个方法）。不注入 = 不做校验，`write`/`edit` 直接写。
///
/// `FileState` 是纯状态存储、零文件 I/O：当前 mtime 与内容哈希由工具算好传入。
/// 实例即作用域：宿主按会话构造实例即按会话隔离。
pub trait FileState: Send + Sync {
    /// 判定当前文件状态相对上次读取记录是否过期。
    fn check_stale(&self, path: &Path, mtime: SystemTime, content_hash: u64) -> StaleCheck;
    /// 记录一次读取/写入后的 mtime 与内容哈希。
    fn record_stale(&self, path: &Path, mtime: SystemTime, content_hash: u64);
    /// 清除某路径的记录。
    fn clear_stale(&self, path: &Path);
}

/// 授权决策（三态，对齐 Codex execpolicy 的 allow/prompt/forbidden）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// 直接执行。
    Allow,
    /// 可覆盖：工具返回 `Suspend`，由宿主询问用户。
    Prompt,
    /// 硬拒绝：理由进 Guided Err 回执，不发请求。
    Forbid(String),
}

/// 授权策略：工具只读调用 `decide`；宿主策略对象负责登记批准（一次性 / 会话级 / 前缀）。
pub trait PermissionPolicy: Send + Sync {
    /// 对一次工具调用给出决策。
    fn decide(&self, tool: &str, args: &Value) -> ApprovalDecision;
}

/// 任务清单项（全量替换语义：位置即标识，无 id）。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct TaskItem {
    /// 任务内容（一句话）。
    pub content: String,
    /// 状态：`pending` / `in_progress` / `completed`。
    pub status: TaskStatus,
    /// 进行时描述，供宿主 UI 显示（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_form: Option<String>,
}

/// 任务状态三态。
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// 待办。
    Pending,
    /// 进行中。
    InProgress,
    /// 已完成。
    Completed,
}

/// 任务清单存储：全量读取 / 全量替换（实例即作用域）。
pub trait TaskStore: Send + Sync {
    /// 读取当前完整清单。
    fn load(&self) -> Result<Vec<TaskItem>, crate::error::BoxError>;
    /// 用新清单全量替换并返回替换后的清单。
    fn replace(&self, items: Vec<TaskItem>) -> Result<Vec<TaskItem>, crate::error::BoxError>;
}
