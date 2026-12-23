//! 运行时上下文：类型安全值槽、取消令牌、`RunCx`。

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use crate::runtime::{RunId, TaskId};

/// 类型安全的运行时值槽：类型本身就是键。
#[derive(Default)]
pub struct Extensions {
    map: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
}

impl Extensions {
    /// 创建空值表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 写入一个值；同类型后写入覆盖先写入。
    pub fn insert<T: Send + Sync + 'static>(&mut self, value: T) {
        self.map.insert(TypeId::of::<T>(), Box::new(value));
    }

    /// 按类型取回注入值；未注入返回 `None`。
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.map
            .get(&TypeId::of::<T>())
            .and_then(|b| b.downcast_ref::<T>())
    }
}

/// 取消令牌：运行无关，可克隆共享，可被多次 await。
#[derive(Clone, Default)]
pub struct Cancel {
    inner: Arc<CancelInner>,
}

#[derive(Default)]
struct CancelInner {
    cancelled: AtomicBool,
    /// 等待者序号，用于 `Cancelled` drop 时精确摘除自己的 waker。
    seq: AtomicU64,
    wakers: Mutex<Vec<(u64, Waker)>>,
}

impl Cancel {
    /// 创建未取消的令牌。
    pub fn new() -> Self {
        Self::default()
    }

    /// 触发取消；幂等。
    pub fn cancel(&self) {
        if self.inner.cancelled.swap(true, Ordering::SeqCst) {
            return;
        }
        let wakers = {
            let mut w = self.inner.wakers.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *w)
        };
        for (_, waker) in wakers {
            waker.wake();
        }
    }

    /// 是否已取消。
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// 等待取消发生。
    pub async fn cancelled(&self) {
        let token = self.inner.seq.fetch_add(1, Ordering::Relaxed);
        Cancelled {
            cancel: self.clone(),
            token,
            registered: false,
        }
        .await
    }
}

/// 单次等待的 future。drop 时按 `token` 摘除自己的 waker，否则 `select!`
/// 这类反复创建又丢弃等待者的用法会把已失效的 waker 一直堆在令牌里。
struct Cancelled {
    cancel: Cancel,
    token: u64,
    registered: bool,
}

impl Future for Cancelled {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        if this.cancel.is_cancelled() {
            return Poll::Ready(());
        }
        {
            let mut wakers = this
                .cancel
                .inner
                .wakers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match wakers.iter_mut().find(|(t, _)| *t == this.token) {
                Some((_, slot)) => {
                    if !slot.will_wake(cx.waker()) {
                        *slot = cx.waker().clone();
                    }
                }
                None => {
                    wakers.push((this.token, cx.waker().clone()));
                    this.registered = true;
                }
            }
        }
        if this.cancel.is_cancelled() {
            return Poll::Ready(());
        }
        Poll::Pending
    }
}

impl Drop for Cancelled {
    fn drop(&mut self) {
        if !self.registered {
            return;
        }
        let mut wakers = self
            .cancel
            .inner
            .wakers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        wakers.retain(|(t, _)| *t != self.token);
    }
}

/// 本次运行的上下文：工具、钩子、自定义 Llm 通过它读取取消状态与宿主注入值。
pub struct RunCx {
    cancel: Cancel,
    values: Extensions,
    run_id: RunId,
    task_id: TaskId,
}

impl RunCx {
    pub(crate) fn new(cancel: Cancel, values: Extensions, run_id: RunId, task_id: TaskId) -> Self {
        Self {
            cancel,
            values,
            run_id,
            task_id,
        }
    }

    /// 是否已取消。
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// 等待取消发生。
    pub async fn cancelled(&self) {
        self.cancel.cancelled().await
    }

    /// 取回宿主通过 `.value(v)` 注入的值；未注入返回 `None`。
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.values.get::<T>()
    }

    /// 本次运行的实例 ID。
    pub fn run_id(&self) -> &RunId {
        &self.run_id
    }

    /// 本次运行的任务归属 ID。
    pub fn task_id(&self) -> &TaskId {
        &self.task_id
    }

    /// 仅供内置 OpenAI 客户端读取取消令牌。
    #[cfg(feature = "openai")]
    pub(crate) fn cancel_token(&self) -> &Cancel {
        &self.cancel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Session {
        user: String,
    }
    #[derive(Debug)]
    struct Tenant(i32);

    #[test]
    fn extensions_get_matches_type_and_mismatch_is_safe() {
        let mut ext = Extensions::new();
        ext.insert(Session {
            user: "alice".into(),
        });
        assert_eq!(ext.get::<Session>().map(|s| s.user.as_str()), Some("alice"));
        // 类型即键：其他类型取回失败而非误取或 panic
        assert!(ext.get::<Tenant>().is_none());
        assert!(ext.get::<String>().is_none());
    }

    #[test]
    fn extensions_absent_returns_none() {
        let ext = Extensions::new();
        assert!(ext.get::<Session>().is_none());
    }

    #[test]
    fn extensions_override_replaces_previous() {
        let mut ext = Extensions::new();
        ext.insert(Session {
            user: "first".into(),
        });
        ext.insert(Session {
            user: "second".into(),
        });
        assert_eq!(ext.get::<Session>().unwrap().user, "second");
    }

    #[test]
    fn run_cx_exposes_values_ids_and_cancel_state() {
        let mut values = Extensions::new();
        values.insert(Tenant(7));
        let cancel = Cancel::new();
        let cx = RunCx::new(
            cancel.clone(),
            values,
            RunId::from("rt-1"),
            TaskId::from("task-1"),
        );
        assert_eq!(cx.get::<Tenant>().map(|t| t.0), Some(7));
        assert!(cx.get::<Session>().is_none());
        assert_eq!(cx.run_id().as_str(), "rt-1");
        assert_eq!(cx.task_id().as_str(), "task-1");
        assert!(!cx.is_cancelled());
        cancel.cancel();
        assert!(cx.is_cancelled());
    }

    #[tokio::test]
    async fn cancel_is_idempotent_and_already_cancelled_returns_immediately() {
        let cancel = Cancel::new();
        assert!(!cancel.is_cancelled());
        cancel.cancel();
        cancel.cancel();
        cancel.cancel();
        assert!(cancel.is_cancelled());
        cancel.cancelled().await;
        cancel.cancelled().await;
    }

    #[test]
    fn dropped_waiter_is_unregistered() {
        let cancel = Cancel::new();
        {
            let c = cancel.clone();
            let fut = c.cancelled();
            futures::pin_mut!(fut);
            let waker = futures::task::noop_waker();
            let mut ctx = Context::from_waker(&waker);
            assert!(fut.as_mut().poll(&mut ctx).is_pending());
            let held = cancel.inner.wakers.lock().unwrap().len();
            assert_eq!(held, 1, "poll 后应登记一个等待者");
        }
        assert!(
            cancel.inner.wakers.lock().unwrap().is_empty(),
            "future 被 drop 后必须摘除自己的 waker，否则 select! 反复丢弃会持续堆积"
        );
    }

    #[tokio::test]
    async fn cancel_wakes_pending_waiter() {
        let cancel = Cancel::new();
        let waiter = {
            let c = cancel.clone();
            tokio::spawn(async move { c.cancelled().await })
        };
        tokio::task::yield_now().await;
        cancel.cancel();
        waiter.await.unwrap();
        assert!(cancel.is_cancelled());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_cancel_and_wait_are_safe() {
        for _ in 0..16 {
            let cancel = Cancel::new();
            let mut tasks = Vec::new();
            for _ in 0..4 {
                let c = cancel.clone();
                tasks.push(tokio::spawn(async move { c.cancelled().await }));
            }
            for _ in 0..4 {
                let c = cancel.clone();
                tasks.push(tokio::spawn(async move { c.cancel() }));
            }
            for t in tasks {
                t.await.unwrap();
            }
            assert!(cancel.is_cancelled());
        }
    }
}
