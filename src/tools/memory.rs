//! 内置内存状态实现（随 `tools` feature 提供，需宿主显式注入才生效）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use super::limits::STALE_STATE_MAX;
use super::state::{FileState, StaleCheck, TaskItem, TaskStore};

#[derive(Clone, Copy, Debug)]
struct Entry {
    mtime: SystemTime,
    hash: u64,
}

/// 内存版读前写状态（会话内不落盘）。注入实例即作用域。
#[derive(Default)]
pub struct MemoryFileState {
    inner: Mutex<HashMap<PathBuf, Entry>>,
}

impl MemoryFileState {
    /// 创建空的读前写状态表。
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Entry>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl FileState for MemoryFileState {
    fn check_stale(&self, path: &Path, mtime: SystemTime, content_hash: u64) -> StaleCheck {
        let map = self.lock();
        match map.get(path) {
            None => StaleCheck::NotRead,
            Some(entry) => {
                if entry.mtime == mtime || entry.hash == content_hash {
                    StaleCheck::Fresh
                } else {
                    StaleCheck::Stale
                }
            }
        }
    }

    fn record_stale(&self, path: &Path, mtime: SystemTime, content_hash: u64) {
        let mut map = self.lock();
        // 条目上限：超限整表清空（失败方向安全：下次写报「尚未读取」引导重读）。
        if map.len() >= STALE_STATE_MAX && !map.contains_key(path) {
            map.clear();
        }
        map.insert(
            path.to_path_buf(),
            Entry {
                mtime,
                hash: content_hash,
            },
        );
    }

    fn clear_stale(&self, path: &Path) {
        self.lock().remove(path);
    }
}

/// 内存版任务清单存储（会话内不落盘）。注入实例即作用域。
#[derive(Default)]
pub struct MemoryTaskStore {
    inner: Mutex<Vec<TaskItem>>,
}

impl MemoryTaskStore {
    /// 创建空的任务清单存储。
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<TaskItem>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl TaskStore for MemoryTaskStore {
    fn load(&self) -> Result<Vec<TaskItem>, crate::error::BoxError> {
        Ok(self.lock().clone())
    }

    fn replace(&self, items: Vec<TaskItem>) -> Result<Vec<TaskItem>, crate::error::BoxError> {
        let mut guard = self.lock();
        *guard = items;
        Ok(guard.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::state::TaskStatus;
    use std::time::Duration;

    #[test]
    fn check_stale_reports_not_read_fresh_stale() {
        let state = MemoryFileState::new();
        let path = Path::new("/tmp/ratom-a.txt");
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        assert_eq!(state.check_stale(path, t0, 1), StaleCheck::NotRead);

        state.record_stale(path, t0, 1);
        assert_eq!(
            state.check_stale(path, t0, 1),
            StaleCheck::Fresh,
            "mtime 相同即 Fresh"
        );

        let t1 = t0 + Duration::from_secs(5);
        assert_eq!(
            state.check_stale(path, t1, 1),
            StaleCheck::Fresh,
            "mtime 不同但哈希相同仍 Fresh"
        );
        assert_eq!(
            state.check_stale(path, t1, 2),
            StaleCheck::Stale,
            "mtime 与哈希都变才是 Stale"
        );

        state.clear_stale(path);
        assert_eq!(state.check_stale(path, t0, 1), StaleCheck::NotRead);
    }

    #[test]
    fn table_clears_when_over_capacity() {
        let state = MemoryFileState::new();
        for i in 0..STALE_STATE_MAX {
            state.record_stale(
                Path::new(&format!("/tmp/ratom-{i}.txt")),
                SystemTime::UNIX_EPOCH,
                i as u64,
            );
        }
        assert_eq!(
            state.check_stale(Path::new("/tmp/ratom-0.txt"), SystemTime::UNIX_EPOCH, 0),
            StaleCheck::Fresh
        );
        state.record_stale(Path::new("/tmp/ratom-new.txt"), SystemTime::UNIX_EPOCH, 999);
        assert_eq!(
            state.check_stale(Path::new("/tmp/ratom-0.txt"), SystemTime::UNIX_EPOCH, 0),
            StaleCheck::NotRead,
            "超限应整表清空"
        );
    }

    #[test]
    fn memory_task_store_replaces_whole_list() {
        let store = MemoryTaskStore::new();
        assert!(store.load().unwrap().is_empty());
        let items = vec![
            TaskItem {
                content: "写设计".into(),
                status: TaskStatus::Completed,
                active_form: None,
            },
            TaskItem {
                content: "落代码".into(),
                status: TaskStatus::InProgress,
                active_form: Some("正在落代码".into()),
            },
        ];
        let saved = store.replace(items.clone()).unwrap();
        assert_eq!(saved, items);
        assert_eq!(store.load().unwrap(), items);

        let cleared = store.replace(Vec::new()).unwrap();
        assert!(cleared.is_empty());
        assert!(store.load().unwrap().is_empty(), "空清单表示清空");
    }
}
