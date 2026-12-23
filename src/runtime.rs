//! 运行实例控制平面：`Registry`、`RunHandle`、`Status`、`RunId`、`TaskId`。

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

#[cfg(feature = "control")]
use std::collections::HashMap;
#[cfg(feature = "control")]
use std::future::Future;
#[cfg(feature = "control")]
use std::pin::Pin;
#[cfg(feature = "control")]
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
#[cfg(feature = "control")]
use std::task::{Context, Poll, Waker};
#[cfg(feature = "control")]
use web_time::SystemTime;

#[cfg(feature = "control")]
use crate::context::Cancel;
#[cfg(feature = "control")]
use crate::error::Error;

/// 运行实例 ID（`rt-` + 16 位十六进制）。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RunId(String);

impl RunId {
    /// 字符串视图。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for RunId {
    fn from(s: &str) -> Self {
        RunId(s.to_string())
    }
}

impl From<String> for RunId {
    fn from(s: String) -> Self {
        RunId(s)
    }
}

impl AsRef<str> for RunId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::ops::Deref for RunId {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

/// 任务归属 ID：一次任务跨多轮运行（挂起恢复、续跑）共享同一 TaskId。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TaskId(String);

impl TaskId {
    /// 字符串视图。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for TaskId {
    fn from(s: &str) -> Self {
        TaskId(s.to_string())
    }
}

impl From<String> for TaskId {
    fn from(s: String) -> Self {
        TaskId(s)
    }
}

impl AsRef<str> for TaskId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::ops::Deref for TaskId {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 生成随机运行实例 ID：`rt-` + 16 位十六进制。
pub fn new_run_id() -> RunId {
    let mut buf = [0u8; 8];
    if getrandom::fill(&mut buf).is_ok() {
        let mut s = String::with_capacity(19);
        s.push_str("rt-");
        for b in buf {
            use std::fmt::Write;
            let _ = write!(s, "{b:02x}");
        }
        RunId(s)
    } else {
        let n = FALLBACK_COUNTER.fetch_add(1, Ordering::SeqCst);
        RunId(format!("rt-{n:016x}"))
    }
}

#[cfg(feature = "control")]
/// 运行实例状态。唯一写者是内核循环（终态由内核结算），宿主只能 `cancel`。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// 已登记，循环未启动。
    Pending,
    /// 循环执行中。
    Running,
    /// 正常结束（含钩子中止与挂起返回）。
    Completed,
    /// 失败（错误 / 轮数耗尽 / 启动前失败）。
    Failed,
    /// 被取消（取消令牌或 `cancel()`）。
    Cancelled,
}

#[cfg(feature = "control")]
impl Status {
    fn is_terminal(self) -> bool {
        matches!(self, Status::Completed | Status::Failed | Status::Cancelled)
    }

    fn as_str(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Running => "running",
            Status::Completed => "completed",
            Status::Failed => "failed",
            Status::Cancelled => "cancelled",
        }
    }
}

#[cfg(feature = "control")]
struct Entry {
    id: RunId,
    task_id: OnceLock<TaskId>,
    reason: OnceLock<String>,
    result: OnceLock<String>,
    /// 等待者序号，用于 `Done` drop 时精确摘除自己的 waker。
    seq: AtomicU64,
    state: Mutex<State>,
}

#[cfg(feature = "control")]
struct State {
    status: Status,
    started_at: Option<SystemTime>,
    ended_at: Option<SystemTime>,
    cancel: Option<Cancel>,
    wakers: Vec<(u64, Waker)>,
}

#[cfg(feature = "control")]
impl Entry {
    fn new(id: RunId) -> Self {
        Self {
            id,
            task_id: OnceLock::new(),
            reason: OnceLock::new(),
            result: OnceLock::new(),
            seq: AtomicU64::new(0),
            state: Mutex::new(State {
                status: Status::Pending,
                started_at: None,
                ended_at: None,
                cancel: None,
                wakers: Vec::new(),
            }),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(feature = "control")]
fn mark_terminal(state: &mut State, status: Status) -> Vec<(u64, Waker)> {
    if state.status.is_terminal() {
        return Vec::new();
    }
    state.status = status;
    state.ended_at = Some(SystemTime::now());
    state.cancel = None;
    std::mem::take(&mut state.wakers)
}

#[cfg(feature = "control")]
fn wake_all(wakers: Vec<(u64, Waker)>) {
    for (_, waker) in wakers {
        waker.wake();
    }
}

#[cfg(feature = "control")]
/// 运行实例的控制视图：任何人可读，`cancel` 是唯一写操作。克隆即共享同一实例。
#[derive(Clone)]
pub struct RunHandle {
    entry: Arc<Entry>,
}

#[cfg(feature = "control")]
impl RunHandle {
    /// 运行实例 ID。
    pub fn id(&self) -> &str {
        self.entry.id.as_str()
    }

    /// 任务归属 ID；未显式指定时等于 `id()`。
    pub fn task_id(&self) -> &str {
        self.entry
            .task_id
            .get()
            .map(|t| t.as_str())
            .unwrap_or(self.entry.id.as_str())
    }

    /// 当前状态。
    pub fn status(&self) -> Status {
        self.entry.lock_state().status
    }

    /// 首次进入 Running 的时间；未启动时为 `None`。
    pub fn started_at(&self) -> Option<SystemTime> {
        self.entry.lock_state().started_at
    }

    /// 进入终态的时间；未到终态时为 `None`。
    pub fn ended_at(&self) -> Option<SystemTime> {
        self.entry.lock_state().ended_at
    }

    /// 等待进入终态；可多次 await。
    pub fn done(&self) -> impl Future<Output = ()> + '_ {
        let token = self.entry.seq.fetch_add(1, Ordering::Relaxed);
        Done {
            entry: self.entry.clone(),
            token,
            registered: false,
        }
    }

    /// `fail` 置入的失败原因（`cancel` 置入 `"cancelled"`）；其余终态路径为 `None`。
    pub fn reason(&self) -> Option<&str> {
        self.entry.reason.get().map(|s| s.as_str())
    }

    /// `complete` 置入的结果；仅宿主直结的 Pending 实例有值。
    pub fn result(&self) -> Option<&str> {
        self.entry.result.get().map(|s| s.as_str())
    }

    /// 取消实例：Pending 等价 `fail(id, "cancelled")`；Running 取消循环；终态 no-op。幂等。
    pub fn cancel(&self) {
        let token = {
            let mut state = self.entry.lock_state();
            match state.status {
                Status::Pending => {
                    let _ = self.entry.reason.set("cancelled".to_string());
                    let wakers = mark_terminal(&mut state, Status::Failed);
                    drop(state);
                    wake_all(wakers);
                    return;
                }
                Status::Running => state.cancel.clone(),
                _ => return,
            }
        };
        if let Some(token) = token {
            token.cancel();
        }
    }

    /// 内核终态结算：取消优先于错误判定；已终态（宿主抢先结算）保留原结果。
    pub(crate) fn settle(&self, cancelled: bool, failed: bool) {
        let wakers = {
            let mut state = self.entry.lock_state();
            let status = if cancelled {
                Status::Cancelled
            } else if failed {
                Status::Failed
            } else {
                Status::Completed
            };
            mark_terminal(&mut state, status)
        };
        wake_all(wakers);
    }
}

#[cfg(feature = "control")]
/// 单次等待的 future。drop 时按 `token` 摘除自己的 waker，否则反复丢弃
/// 等待者（如 `select!`）会把已失效的 waker 一直堆在条目里。
struct Done {
    entry: Arc<Entry>,
    token: u64,
    registered: bool,
}

#[cfg(feature = "control")]
impl Future for Done {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        let mut state = this.entry.lock_state();
        if state.status.is_terminal() {
            return Poll::Ready(());
        }
        match state.wakers.iter_mut().find(|(t, _)| *t == this.token) {
            Some((_, slot)) => {
                if !slot.will_wake(cx.waker()) {
                    *slot = cx.waker().clone();
                }
            }
            None => {
                state.wakers.push((this.token, cx.waker().clone()));
                this.registered = true;
            }
        }
        if state.status.is_terminal() {
            return Poll::Ready(());
        }
        Poll::Pending
    }
}

#[cfg(feature = "control")]
impl Drop for Done {
    fn drop(&mut self) {
        if !self.registered {
            return;
        }
        let mut state = self.entry.lock_state();
        state.wakers.retain(|(t, _)| *t != self.token);
    }
}

#[cfg(feature = "control")]
/// 运行实例登记表。显式创建、克隆共享；内核永不自动移除条目。
#[derive(Clone, Default)]
pub struct Registry {
    inner: Arc<RegistryInner>,
}

#[derive(Default)]
#[cfg(feature = "control")]
struct RegistryInner {
    entries: Mutex<HashMap<String, Arc<Entry>>>,
}

#[cfg(feature = "control")]
impl Registry {
    /// 创建空登记表。
    pub fn new() -> Self {
        Self::default()
    }

    fn entries(&self) -> MutexGuard<'_, HashMap<String, Arc<Entry>>> {
        self.inner.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 预登记实例（Pending 态）。同 ID 非终态幂等返回既有视图；终态返回错误。
    pub fn register(&self, id: impl AsRef<str>) -> Result<RunHandle, Error> {
        let id_str = id.as_ref();
        let mut entries = self.entries();
        if let Some(entry) = entries.get(id_str) {
            let state = entry.lock_state();
            if state.status.is_terminal() {
                return Err(Error::State(format!(
                    "rice: runtime {id_str:?} 生命周期已结束（{}），不能重复登记",
                    state.status.as_str()
                )));
            }
            return Ok(RunHandle {
                entry: entry.clone(),
            });
        }
        let entry = Arc::new(Entry::new(RunId::from(id_str)));
        entries.insert(id_str.to_string(), entry.clone());
        Ok(RunHandle { entry })
    }

    /// 按 ID 查询实例。
    pub fn get(&self, id: &str) -> Option<RunHandle> {
        self.entries().get(id).map(|entry| RunHandle {
            entry: entry.clone(),
        })
    }

    /// 按任务 ID 定位实例：进行中优先，同类取最新（启动 / 结束时间）。
    pub fn by_task(&self, task_id: &str) -> Option<RunHandle> {
        let entries = self.entries();
        let mut best: Option<&Arc<Entry>> = None;
        for entry in entries.values() {
            let effective = entry
                .task_id
                .get()
                .map(|t| t.as_str())
                .unwrap_or(entry.id.as_str());
            if effective != task_id {
                continue;
            }
            best = Some(match best {
                None => entry,
                Some(current) => {
                    let cur_status = current.lock_state().status;
                    let new_status = entry.lock_state().status;
                    match (cur_status.is_terminal(), new_status.is_terminal()) {
                        (true, false) => entry,
                        (false, true) => current,
                        (true, true) => {
                            if entry.lock_state().ended_at > current.lock_state().ended_at {
                                entry
                            } else {
                                current
                            }
                        }
                        (false, false) => {
                            if entry.lock_state().started_at > current.lock_state().started_at {
                                entry
                            } else {
                                current
                            }
                        }
                    }
                }
            });
        }
        best.map(|entry| RunHandle {
            entry: entry.clone(),
        })
    }

    /// 全部实例快照。
    pub fn list(&self) -> Vec<RunHandle> {
        self.entries()
            .values()
            .map(|entry| RunHandle {
                entry: entry.clone(),
            })
            .collect()
    }

    /// 将 Pending 实例置为 Failed 并写入原因；仅对 Pending 生效。
    pub fn fail(&self, id: &str, reason: &str) {
        let entry = { self.entries().get(id).cloned() };
        let Some(entry) = entry else {
            return;
        };
        let wakers = {
            let mut state = entry.lock_state();
            if state.status != Status::Pending {
                return;
            }
            let _ = entry.reason.set(reason.to_string());
            mark_terminal(&mut state, Status::Failed)
        };
        wake_all(wakers);
    }

    /// 将 Pending 实例结算为 Completed 并写入结果；仅对 Pending 生效。
    pub fn complete(&self, id: &str, result: &str) {
        let entry = { self.entries().get(id).cloned() };
        let Some(entry) = entry else {
            return;
        };
        let wakers = {
            let mut state = entry.lock_state();
            if state.status != Status::Pending {
                return;
            }
            let _ = entry.result.set(result.to_string());
            mark_terminal(&mut state, Status::Completed)
        };
        wake_all(wakers);
    }

    /// 移除实例（宿主清理职责）。
    pub fn unregister(&self, id: &str) {
        self.entries().remove(id);
    }

    /// 内核接管入口：Pending → Running，或自动新建并直接进入 Running。
    pub(crate) fn acquire(
        &self,
        id: &RunId,
        task_id: &TaskId,
        cancel: Cancel,
    ) -> Result<RunHandle, Error> {
        let mut entries = self.entries();
        if let Some(entry) = entries.get(id.as_str()) {
            let mut state = entry.lock_state();
            match state.status {
                Status::Pending => {
                    state.status = Status::Running;
                    state.started_at = Some(SystemTime::now());
                    state.cancel = Some(cancel);
                    let _ = entry.task_id.set(task_id.clone());
                    return Ok(RunHandle {
                        entry: entry.clone(),
                    });
                }
                Status::Running => {
                    return Err(Error::State(format!(
                        "rice: runtime {:?} 已在运行中，不支持并发运行",
                        id.as_str()
                    )));
                }
                other => {
                    return Err(Error::State(format!(
                        "rice: runtime {:?} 生命周期已结束（{}），不能复用，宿主应生成新 ID",
                        id.as_str(),
                        other.as_str()
                    )));
                }
            }
        }
        let entry = Arc::new(Entry::new(id.clone()));
        {
            let mut state = entry.lock_state();
            state.status = Status::Running;
            state.started_at = Some(SystemTime::now());
            state.cancel = Some(cancel);
        }
        let _ = entry.task_id.set(task_id.clone());
        entries.insert(id.as_str().to_string(), entry.clone());
        Ok(RunHandle { entry })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "control")]
    use std::time::Duration;

    #[cfg(feature = "control")]
    fn acquire(reg: &Registry, id: &str, task: &str) -> RunHandle {
        reg.acquire(&RunId::from(id), &TaskId::from(task), Cancel::new())
            .unwrap()
    }

    #[test]
    fn new_run_id_has_expected_format_and_is_unique() {
        let a = new_run_id();
        let b = new_run_id();
        assert_eq!(a.as_str().len(), 19);
        assert!(a.as_str().starts_with("rt-"));
        assert!(a.as_str()[3..].chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[cfg(feature = "control")]
    #[test]
    fn status_and_ids_serialize_as_expected() {
        use serde_json::json;
        for (status, want) in [
            (Status::Pending, "pending"),
            (Status::Running, "running"),
            (Status::Completed, "completed"),
            (Status::Failed, "failed"),
            (Status::Cancelled, "cancelled"),
        ] {
            assert_eq!(serde_json::to_value(status).unwrap(), json!(want));
        }
        assert_eq!(
            serde_json::to_value(RunId::from("rt-1")).unwrap(),
            json!("rt-1")
        );
        assert_eq!(
            serde_json::to_value(TaskId::from("task-1")).unwrap(),
            json!("task-1")
        );
        assert_eq!(RunId::from("rt-1").to_string(), "rt-1");
        assert_eq!(TaskId::from("task-1").to_string(), "task-1");
    }

    #[cfg(feature = "control")]
    #[test]
    fn register_get_list_unregister() {
        let reg = Registry::new();
        let h = reg.register("rt-1").unwrap();
        assert_eq!(h.id(), "rt-1");
        assert_eq!(h.task_id(), "rt-1");
        assert_eq!(h.status(), Status::Pending);
        assert!(h.started_at().is_none());
        assert!(h.ended_at().is_none());
        assert!(reg.get("rt-1").is_some());
        assert!(reg.get("rt-missing").is_none());
        assert_eq!(reg.list().len(), 1);
        reg.unregister("rt-1");
        assert!(reg.get("rt-1").is_none());
        assert!(reg.list().is_empty());
        // 移除后同 ID 可重新登记
        reg.register("rt-1").unwrap();
    }

    #[cfg(feature = "control")]
    #[test]
    fn register_same_id_idempotent_until_terminal() {
        let reg = Registry::new();
        let h1 = reg.register("rt-1").unwrap();
        let h2 = reg.register("rt-1").unwrap();
        assert_eq!(h1.status(), Status::Pending);
        assert_eq!(h2.status(), Status::Pending);
        assert_eq!(reg.list().len(), 1);

        reg.fail("rt-1", "失败");
        assert!(matches!(reg.register("rt-1"), Err(Error::State(_))));
    }

    #[cfg(feature = "control")]
    #[test]
    fn fail_and_complete_only_apply_to_pending() {
        let reg = Registry::new();
        reg.register("rt-c").unwrap();
        reg.complete("rt-c", "结果");
        let h = reg.get("rt-c").unwrap();
        assert_eq!(h.status(), Status::Completed);
        assert_eq!(h.result(), Some("结果"));
        assert_eq!(h.reason(), None);
        // 非 Pending 时 fail/complete 均无效
        reg.fail("rt-c", "迟到失败");
        reg.complete("rt-c", "迟到结果");
        assert_eq!(h.status(), Status::Completed);
        assert_eq!(h.reason(), None);
        assert_eq!(h.result(), Some("结果"));

        reg.register("rt-f").unwrap();
        reg.fail("rt-f", "原因");
        let h2 = reg.get("rt-f").unwrap();
        assert_eq!(h2.status(), Status::Failed);
        assert_eq!(h2.reason(), Some("原因"));
        reg.complete("rt-f", "无效");
        assert_eq!(h2.status(), Status::Failed);
        assert_eq!(h2.result(), None);
        // 不存在的 ID 为静默空操作
        reg.fail("rt-ghost", "x");
        reg.complete("rt-ghost", "x");
    }

    #[cfg(feature = "control")]
    #[test]
    fn pending_cancel_maps_to_failed_with_reason_cancelled() {
        let reg = Registry::new();
        let h = reg.register("rt-c").unwrap();
        h.cancel();
        assert_eq!(h.status(), Status::Failed);
        assert_eq!(h.reason(), Some("cancelled"));
        assert!(h.ended_at().is_some());
        // 幂等：再次取消不改变状态
        h.cancel();
        assert_eq!(h.status(), Status::Failed);
        assert_eq!(h.reason(), Some("cancelled"));
    }

    #[cfg(feature = "control")]
    #[test]
    fn acquire_moves_pending_to_running_and_rejects_conflicts() {
        let reg = Registry::new();
        reg.register("rt-1").unwrap();
        let h = acquire(&reg, "rt-1", "task-1");
        assert_eq!(h.status(), Status::Running);
        assert!(h.started_at().is_some());
        assert_eq!(h.task_id(), "task-1");

        // 运行中再次接管报错
        let err = reg
            .acquire(&RunId::from("rt-1"), &TaskId::from("task-1"), Cancel::new())
            .err()
            .expect("运行中再次接管应报错");
        assert!(matches!(err, Error::State(_)));

        // 终态后不可复用
        h.settle(false, false);
        let err = reg
            .acquire(&RunId::from("rt-1"), &TaskId::from("task-1"), Cancel::new())
            .err()
            .expect("终态后不可复用");
        assert!(matches!(err, Error::State(_)));
        assert!(err.to_string().contains("生命周期已结束"));
    }

    #[cfg(feature = "control")]
    #[test]
    fn auto_created_entry_is_running() {
        let reg = Registry::new();
        let h = acquire(&reg, "rt-auto", "task-auto");
        assert_eq!(h.status(), Status::Running);
        assert!(h.started_at().is_some());
        assert_eq!(h.task_id(), "task-auto");
        assert_eq!(reg.list().len(), 1);
    }

    #[cfg(feature = "control")]
    #[test]
    fn settle_priority_and_terminal_retention() {
        let reg = Registry::new();
        let h = acquire(&reg, "rt-s1", "t");
        h.settle(true, true);
        assert_eq!(h.status(), Status::Cancelled);

        let h = acquire(&reg, "rt-s2", "t");
        h.settle(false, true);
        assert_eq!(h.status(), Status::Failed);

        let h = acquire(&reg, "rt-s3", "t");
        h.settle(false, false);
        assert_eq!(h.status(), Status::Completed);
        // 已终态再结算不覆盖
        h.settle(false, true);
        h.settle(true, false);
        assert_eq!(h.status(), Status::Completed);
        assert!(h.ended_at().is_some());
        assert!(h.started_at().is_some());
    }

    #[cfg(feature = "control")]
    #[test]
    fn cancel_on_running_triggers_token_and_terminal_is_noop() {
        let reg = Registry::new();
        let cancel = Cancel::new();
        let h = reg
            .acquire(&RunId::from("rt-run"), &TaskId::from("t"), cancel.clone())
            .unwrap();
        h.cancel();
        assert!(cancel.is_cancelled());
        assert_eq!(h.status(), Status::Running);
        h.settle(true, true);
        assert_eq!(h.status(), Status::Cancelled);
        // 终态后 cancel 为 no-op
        h.cancel();
        assert_eq!(h.status(), Status::Cancelled);
    }

    #[cfg(feature = "control")]
    #[test]
    fn by_task_prefers_active_then_latest_ended() {
        let reg = Registry::new();
        let h1 = acquire(&reg, "rt-a-1", "task-a");
        h1.settle(false, false);

        let h2 = acquire(&reg, "rt-a-2", "task-a");
        assert_eq!(reg.by_task("task-a").unwrap().id(), "rt-a-2");

        std::thread::sleep(Duration::from_millis(2));
        let h3 = acquire(&reg, "rt-a-3", "task-a");
        assert_eq!(reg.by_task("task-a").unwrap().id(), "rt-a-3");

        // 全部终态时返回最近结束的一轮
        h3.settle(false, false);
        std::thread::sleep(Duration::from_millis(2));
        h2.settle(false, false);
        assert_eq!(reg.by_task("task-a").unwrap().id(), "rt-a-2");

        // 进行中优先于终态
        std::thread::sleep(Duration::from_millis(2));
        let _h4 = acquire(&reg, "rt-a-4", "task-a");
        assert_eq!(reg.by_task("task-a").unwrap().id(), "rt-a-4");

        assert!(reg.by_task("task-b").is_none());
        reg.unregister("rt-a-4");
        assert_eq!(reg.by_task("task-a").unwrap().id(), "rt-a-2");
    }

    #[cfg(feature = "control")]
    #[test]
    fn dropped_done_is_unregistered() {
        let reg = Registry::new();
        let h = reg.register("rt-w2").unwrap();
        {
            let fut = h.done();
            futures::pin_mut!(fut);
            let waker = futures::task::noop_waker();
            let mut ctx = std::task::Context::from_waker(&waker);
            assert!(fut.as_mut().poll(&mut ctx).is_pending());
            assert_eq!(
                h.entry.lock_state().wakers.len(),
                1,
                "poll 后应登记一个等待者"
            );
        }
        assert!(
            h.entry.lock_state().wakers.is_empty(),
            "Done 被 drop 后必须摘除自己的 waker"
        );
    }

    #[cfg(feature = "control")]
    #[test]
    fn done_resolves_immediately_when_terminal() {
        let reg = Registry::new();
        let h = reg.register("rt-d").unwrap();
        h.settle(false, false);
        futures::executor::block_on(h.done());
        // 可多次 await
        futures::executor::block_on(h.done());
    }

    #[cfg(feature = "control")]
    #[test]
    fn done_wakes_blocked_waiter_on_fail() {
        let reg = Registry::new();
        let h = reg.register("rt-w").unwrap();
        let waiter = {
            let h = h.clone();
            std::thread::spawn(move || futures::executor::block_on(h.done()))
        };
        std::thread::sleep(Duration::from_millis(10));
        reg.fail("rt-w", "启动前失败");
        waiter.join().unwrap();
        assert_eq!(h.status(), Status::Failed);
    }

    #[cfg(feature = "control")]
    #[test]
    fn registry_clones_share_state() {
        let reg = Registry::new();
        let clone = reg.clone();
        let h = reg.register("rt-shared").unwrap();
        assert_eq!(clone.get("rt-shared").unwrap().status(), Status::Pending);
        clone.fail("rt-shared", "失败");
        assert_eq!(h.status(), Status::Failed);
    }

    #[cfg(feature = "control")]
    #[test]
    fn concurrent_access_is_safe() {
        let reg = Registry::new();
        let mut threads = Vec::new();
        for _ in 0..4 {
            let reg = reg.clone();
            threads.push(std::thread::spawn(move || {
                for _ in 0..200 {
                    let _ = reg.list();
                    if let Some(h) = reg.get("rt-race") {
                        let _ = h.status();
                        let _ = h.started_at();
                        let _ = h.ended_at();
                        let _ = h.task_id();
                    }
                }
            }));
        }
        for i in 0..50 {
            let id = format!("rt-race-{i}");
            reg.register(&id).unwrap();
            let h = acquire(&reg, &id, "race-task");
            h.settle(false, i % 2 == 0);
            if i == 0 {
                reg.register("rt-race").ok();
            }
        }
        for t in threads {
            t.join().unwrap();
        }
    }
}
