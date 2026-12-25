//! 任务类工具：`task_write`（全量替换清单）+ `task_list`（快照）。
//!
//! 全量替换语义：传入的就是当前完整清单，无 id、无状态机、无依赖图（`DESIGN-TOOLS.md` §7）。
//! 任务清单存储由宿主经 `Arc<dyn TaskStore>` 类型键注入；不注入时两个工具都返回
//! `missing_context` 引导错误（配置缺失，不产生请求）。

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::context::RunCx;
use crate::error::BoxError;
use crate::lang::{Lang, en_plural, pick};
use crate::tool::{Tool, ToolResult};

use super::error;
use super::state::{TaskItem, TaskStatus, TaskStore};

const TASK_WRITE_DESC_ZH: &str = "全量替换任务清单（待办清单）。\n\n每次调用传入当前完整清单，未出现的旧任务即被删除，不要只传改动项；空数组表示清空。步骤没有 id，按数组顺序引用。status 取 pending（待办）/ in_progress（进行中）/ completed（已完成），缺省 pending。建议同一时刻只保留一个 in_progress（不强制）；active_form 可选，是进行时描述（如「正在写测试」），供宿主界面显示。回执只给摘要，不回显整表；模型需要核对清单时用 task_list。";

const TASK_WRITE_DESC_EN: &str = "Replace the whole task list.\n\nEvery call passes the complete current list; tasks that are absent get deleted, so do not pass only the changed items; an empty array clears the list. Steps have no id and are referenced by array order. status is pending / in_progress / completed, defaulting to pending. Keep at most one in_progress at a time (recommended, not enforced). active_form is optional and holds the present-continuous wording (e.g. \"writing tests\") for the host UI. The receipt only summarises; use task_list when you need to re-check the list.";
const TASK_LIST_DESC_ZH: &str = "查看当前任务清单的完整快照（每行 [状态] 内容 + 汇总）。\n\n模型需要核对、或上下文里找不到上次清单时调用；无参数。清单由 task_write 全量替换。";

const TASK_LIST_DESC_EN: &str = "Show a full snapshot of the current task list (one [status] content line each, plus a summary).\n\nCall it when you need to verify the list or cannot find the previous one in context; takes no arguments. The list is replaced wholesale by task_write.";

/// 任务状态在回执里的显示文案。
fn status_label(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Pending => "pending",
        TaskStatus::InProgress => "in_progress",
        TaskStatus::Completed => "completed",
    }
}

/// 解析 `task_write` 的输入项：`status` 缺省 `pending`，`content` 与 `active_form` 按需。
#[derive(Deserialize)]
struct RawTask {
    content: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    active_form: Option<String>,
}

/// 把 `status` 字符串映射为三态。
fn parse_status(value: &str) -> Option<TaskStatus> {
    match value {
        "pending" => Some(TaskStatus::Pending),
        "in_progress" => Some(TaskStatus::InProgress),
        "completed" => Some(TaskStatus::Completed),
        _ => None,
    }
}

/// 清单摘要：`共 N 条（pending X，in_progress Y，completed Z）`。
fn summary(lang: Lang, items: &[TaskItem]) -> String {
    let mut pending = 0usize;
    let mut in_progress = 0usize;
    let mut completed = 0usize;
    for item in items {
        match item.status {
            TaskStatus::Pending => pending += 1,
            TaskStatus::InProgress => in_progress += 1,
            TaskStatus::Completed => completed += 1,
        }
    }
    match lang {
        Lang::Zh => format!(
            "共 {} 条（pending {pending}，in_progress {in_progress}，completed {completed}）",
            items.len()
        ),
        Lang::En => format!(
            "{} {} (pending {pending}, in_progress {in_progress}, completed {completed})",
            items.len(),
            en_plural(items.len(), "task", "tasks")
        ),
    }
}

/// 从当前运行上下文取任务清单存储；未注入按缺省降级表返回 `missing_context`。
fn task_store(cx: &RunCx, tool: &str) -> Result<std::sync::Arc<dyn TaskStore>, String> {
    cx.get::<std::sync::Arc<dyn TaskStore>>()
        .cloned()
        .ok_or_else(|| error::missing_context(cx.lang(), tool, "TaskStore"))
}

/// `task_write` 工具：全量替换任务清单。
pub struct TaskWriteTool;

impl TaskWriteTool {
    /// 创建 `task_write` 工具（无构造参数，依赖经上下文注入）。
    pub fn new() -> Self {
        Self
    }
}

impl Default for TaskWriteTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for TaskWriteTool {
    fn name(&self) -> &str {
        "task_write"
    }

    fn description(&self, lang: Lang) -> &str {
        pick(lang, TASK_WRITE_DESC_ZH, TASK_WRITE_DESC_EN)
    }

    fn parameters(&self, lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "tasks": {
                    "type": "array",
                    "description": pick(lang, "当前完整任务清单；未出现的旧任务会被删除；空数组表示清空", "The complete current task list; tasks that are absent get deleted; an empty array clears it"),
                    "items": {
                        "type": "object",
                        "properties": {
                            "content": {"type": "string", "description": pick(lang, "任务内容（一句话）", "Task content, one line")},
                            "status": {
                                "type": "string",
                                "enum": ["pending", "in_progress", "completed"],
                                "description": pick(lang, "任务状态，缺省 pending", "Task status; defaults to pending")
                            },
                            "active_form": {"type": "string", "description": pick(lang, "进行时描述（可选），供宿主界面显示", "Present-continuous wording (optional) for the host UI")}
                        },
                        "required": ["content"]
                    }
                }
            },
            "required": ["tasks"]
        })
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let args = super::args::normalize_args(
            "task_write",
            cx.lang(),
            &self.parameters(cx.lang()),
            &args,
        )?;
        let store = task_store(cx, "task_write").map_err(BoxError::from)?;
        let tasks_value = match args.get("tasks") {
            Some(v) => v,
            None => return Err(error::missing_param(cx.lang(), "task_write", "tasks").into()),
        };
        let raw: Vec<RawTask> = serde_json::from_value(tasks_value.clone())
            .map_err(|e| error::invalid_args(cx.lang(), "task_write", e))?;

        let mut items = Vec::with_capacity(raw.len());
        for (idx, task) in raw.into_iter().enumerate() {
            let content = task.content.unwrap_or_default();
            if content.trim().is_empty() {
                return Err(error::invalid_value(
                    cx.lang(),
                    "task_write",
                    &format!("tasks[{idx}].content"),
                    &format!("\"{content}\""),
                    pick(
                        cx.lang(),
                        "每一项的 content 不能为空；给每项写一句话作为任务内容",
                        "each item needs a non-empty content; give every task a one-line description",
                    ),
                )
                .into());
            }
            let status = match task.status.as_deref() {
                None => TaskStatus::Pending,
                Some(s) => match parse_status(s) {
                    Some(status) => status,
                    None => {
                        return Err(error::invalid_value(
                            cx.lang(),
                            "task_write",
                            &format!("tasks[{idx}].status"),
                            &format!("\"{s}\""),
                            pick(
                                cx.lang(),
                                "status 只能是 pending / in_progress / completed 三态之一（缺省 pending）",
                                "status must be one of pending / in_progress / completed (defaults to pending)",
                            ),
                        )
                        .into());
                    }
                },
            };
            let active_form = task.active_form.filter(|s| !s.trim().is_empty());
            items.push(TaskItem {
                content,
                status,
                active_form,
            });
        }

        let saved = store.replace(items).map_err(|e| {
            error::guide(
                cx.lang(),
                pick(
                    cx.lang(),
                    "更新任务清单时存储层返回了错误",
                    "the storage layer returned an error while updating the task list",
                ),
                &error::with_detail(
                    cx.lang(),
                    pick(
                        cx.lang(),
                        "任务清单存储（TaskStore::replace）失败",
                        "task list storage (TaskStore::replace) failed",
                    ),
                    e,
                ),
                pick(
                    cx.lang(),
                    "不要重试同一调用；把存储错误告知用户",
                    "do not retry the same call; show the storage error to the user",
                ),
            )
        })?;

        let lang = cx.lang();
        let mut out = if saved.is_empty() {
            pick(lang, "已清空任务清单", "Task list cleared").to_string()
        } else {
            match lang {
                Lang::Zh => format!("已更新任务清单：{}", summary(lang, &saved)),
                Lang::En => format!("Task list updated: {}", summary(lang, &saved)),
            }
        };
        let in_progress: Vec<&TaskItem> = saved
            .iter()
            .filter(|t| t.status == TaskStatus::InProgress)
            .collect();
        if !in_progress.is_empty() {
            out.push_str(pick(lang, "\n进行中：", "\nIn progress: "));
            out.push_str(
                &in_progress
                    .iter()
                    .map(|t| t.content.as_str())
                    .collect::<Vec<_>>()
                    .join(pick(lang, "；", "; ")),
            );
            if in_progress.len() > 1 {
                out.push_str(pick(
                    lang,
                    "\n提示：同时有多个进行中任务，建议只保留一个 in_progress",
                    "\nNote: several tasks are in progress; keep only one in_progress",
                ));
            }
        }
        Ok(ToolResult::text(out))
    }
}

/// `task_list` 工具：返回当前完整清单快照。
pub struct TaskListTool;

impl TaskListTool {
    /// 创建 `task_list` 工具（无参数）。
    pub fn new() -> Self {
        Self
    }
}

impl Default for TaskListTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for TaskListTool {
    fn name(&self) -> &str {
        "task_list"
    }

    fn description(&self, lang: Lang) -> &str {
        pick(lang, TASK_LIST_DESC_ZH, TASK_LIST_DESC_EN)
    }

    fn parameters(&self, _lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {}
        })
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        super::args::normalize_args("task_list", cx.lang(), &self.parameters(cx.lang()), &args)?;
        let store = task_store(cx, "task_list").map_err(BoxError::from)?;
        let items = store.load().map_err(|e| {
            error::guide(
                cx.lang(),
                pick(
                    cx.lang(),
                    "读取任务清单时存储层返回了错误",
                    "the storage layer returned an error while reading the task list",
                ),
                &error::with_detail(
                    cx.lang(),
                    pick(
                        cx.lang(),
                        "任务清单存储（TaskStore::load）失败",
                        "task list storage (TaskStore::load) failed",
                    ),
                    e,
                ),
                pick(
                    cx.lang(),
                    "不要重试同一调用；把存储错误告知用户",
                    "do not retry the same call; show the storage error to the user",
                ),
            )
        })?;

        let mut out = String::new();
        if items.is_empty() {
            out.push_str(pick(cx.lang(), "任务清单为空", "The task list is empty"));
        } else {
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push('\n');
                }
                out.push_str(&format!("[{}] {}", status_label(item.status), item.content));
                if let Some(active) = &item.active_form
                    && item.status == TaskStatus::InProgress
                {
                    out.push_str(&pick(
                        cx.lang(),
                        &format!("（{active}）"),
                        &format!(" ({active})"),
                    ));
                }
            }
            out.push('\n');
            out.push_str(&summary(cx.lang(), &items));
        }
        Ok(ToolResult::text(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::Extensions;
    use crate::tools::error::is_guided;
    use crate::tools::memory::MemoryTaskStore;
    use crate::tools::test_support::{cx, cx_with};
    use std::sync::Arc;

    fn with_store(store: Arc<dyn TaskStore>) -> RunCx {
        let mut ext = Extensions::new();
        ext.insert(store);
        cx_with(ext)
    }

    fn text_of(out: ToolResult) -> String {
        out.text
    }

    #[test]
    fn schema_and_description_are_stable() {
        let write = TaskWriteTool::new();
        assert_eq!(write.name(), "task_write");
        assert!(write.description(Lang::Zh).chars().count() <= 1200);
        assert!(write.description(Lang::Zh).contains("全量替换"));
        assert!(write.description(Lang::Zh).contains("不要只传改动项"));
        assert!(
            write
                .description(Lang::Zh)
                .contains("只保留一个 in_progress")
        );
        assert!(write.description(Lang::Zh).contains("没有 id"));

        let list = TaskListTool::new();
        assert_eq!(list.name(), "task_list");
        assert!(list.description(Lang::Zh).chars().count() <= 1200);
        let schema = write.parameters(Lang::Zh);
        assert_eq!(schema["required"][0], "tasks");
        assert_eq!(
            schema["properties"]["tasks"]["items"]["properties"]["status"]["enum"],
            json!(["pending", "in_progress", "completed"])
        );
        assert!(!write.supports_parallel(), "task_write 有副作用必须串行");
        assert!(!list.supports_parallel(), "task_list 默认串行");
    }

    #[tokio::test]
    async fn missing_store_is_guided_missing_context() {
        let write = TaskWriteTool::new();
        let err = write
            .execute(&cx(), json!({"tasks": []}))
            .await
            .unwrap_err()
            .to_string();
        assert!(is_guided(&err), "得到 {err}");
        assert!(err.contains("TaskStore"), "得到 {err}");
        assert!(err.contains("缺少宿主注入"), "得到 {err}");

        let list = TaskListTool::new();
        let err = list
            .execute(&cx(), json!({}))
            .await
            .unwrap_err()
            .to_string();
        assert!(is_guided(&err), "得到 {err}");
        assert!(err.contains("TaskStore"), "得到 {err}");
    }

    #[tokio::test]
    async fn write_replaces_whole_list_and_list_returns_snapshot() {
        let store: Arc<dyn TaskStore> = Arc::new(MemoryTaskStore::new());
        let cx = with_store(store.clone());
        let write = TaskWriteTool::new();
        let list = TaskListTool::new();

        // 空存储快照
        let out = text_of(list.execute(&cx, json!({})).await.unwrap());
        assert_eq!(out, "任务清单为空");

        // 首次写入：摘要回执、不回显整表
        let out = text_of(
            write
                .execute(
                    &cx,
                    json!({"tasks": [
                        {"content": "读设计", "status": "completed"},
                        {"content": "写代码", "status": "in_progress", "active_form": "正在写代码"},
                        {"content": "跑测试"}
                    ]}),
                )
                .await
                .unwrap(),
        );
        assert_eq!(
            out,
            "已更新任务清单：共 3 条（pending 1，in_progress 1，completed 1）\n进行中：写代码"
        );
        assert!(!out.contains("读设计"), "回执不得回显整表");
        assert!(!out.contains("跑测试"), "回执不得回显整表");

        // 快照
        let snap = text_of(list.execute(&cx, json!({})).await.unwrap());
        assert_eq!(
            snap,
            "[completed] 读设计\n[in_progress] 写代码（正在写代码）\n[pending] 跑测试\n共 3 条（pending 1，in_progress 1，completed 1）"
        );

        // 全量替换：未出现的旧任务被删除
        let out = text_of(
            write
                .execute(&cx, json!({"tasks": [{"content": "只剩这一条"}]}))
                .await
                .unwrap(),
        );
        assert_eq!(
            out,
            "已更新任务清单：共 1 条（pending 1，in_progress 0，completed 0）"
        );
        assert_eq!(store.load().unwrap().len(), 1);

        // 空数组 = 清空
        let out = text_of(write.execute(&cx, json!({"tasks": []})).await.unwrap());
        assert_eq!(out, "已清空任务清单");
        assert!(store.load().unwrap().is_empty());
        assert_eq!(
            text_of(list.execute(&cx, json!({})).await.unwrap()),
            "任务清单为空"
        );
    }

    #[tokio::test]
    async fn multiple_in_progress_lists_all_and_hints() {
        let store: Arc<dyn TaskStore> = Arc::new(MemoryTaskStore::new());
        let cx = with_store(store);
        let out = text_of(
            TaskWriteTool::new()
                .execute(
                    &cx,
                    json!({"tasks": [
                        {"content": "A", "status": "in_progress"},
                        {"content": "B", "status": "in_progress"}
                    ]}),
                )
                .await
                .unwrap(),
        );
        assert!(
            out.starts_with("已更新任务清单：共 2 条（pending 0，in_progress 2，completed 0）")
        );
        assert!(out.contains("进行中：A；B"), "得到 {out}");
        assert!(out.contains("建议只保留一个 in_progress"), "得到 {out}");
    }

    #[tokio::test]
    async fn validation_errors_are_guided_with_next_step() {
        let store: Arc<dyn TaskStore> = Arc::new(MemoryTaskStore::new());
        let cx = with_store(store.clone());
        let write = TaskWriteTool::new();

        // 缺 tasks
        let err = write.execute(&cx, json!({})).await.unwrap_err().to_string();
        assert!(err.contains("缺少参数 \"tasks\""), "得到 {err}");
        assert!(is_guided(&err));

        // content 为空
        let err = write
            .execute(&cx, json!({"tasks": [{"content": "  "}]}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("tasks[0].content"), "得到 {err}");
        assert!(is_guided(&err));

        // status 非法
        let err = write
            .execute(&cx, json!({"tasks": [{"content": "x", "status": "done"}]}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("tasks[0].status"), "得到 {err}");
        assert!(
            err.contains("pending / in_progress / completed"),
            "得到 {err}"
        );
        assert!(is_guided(&err));

        // 类型错误
        let err = write
            .execute(&cx, json!({"tasks": "not-an-array"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(is_guided(&err), "得到 {err}");

        // 任何非法调用都不得写入
        assert!(store.load().unwrap().is_empty());
    }

    #[tokio::test]
    async fn accepts_six_key_styles_in_nested_objects_and_guides_unknown_param() {
        let store: Arc<dyn TaskStore> = Arc::new(MemoryTaskStore::new());
        let cx = with_store(store.clone());
        let write = TaskWriteTool::new();
        let out = write
            .execute(
                &cx,
                json!({"Tasks": [{
                    "Content": "step 1",
                    "ActiveForm": "doing",
                    "Status": "in_progress"
                }]}),
            )
            .await
            .unwrap();
        assert!(text_of(out).contains("in_progress 1"));
        let list = TaskListTool::new().execute(&cx, json!({})).await.unwrap();
        assert!(text_of(list).contains("[in_progress] step 1（doing）"));

        let err = write
            .execute(
                &cx,
                json!({"Tasks": [{"Content": "x", "Statu": "pending"}]}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(is_guided(&err) && err.contains("status"), "{err}");
        let err = TaskListTool::new()
            .execute(&cx, json!({"unnecessary": 1}))
            .await
            .unwrap_err()
            .to_string();
        assert!(is_guided(&err), "{err}");
    }
}
