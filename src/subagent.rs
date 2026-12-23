//! SubAgent 协议与工具（Harness 通用概念，内核零感知）。

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::RunCx;
use crate::error::BoxError;
use crate::tool::{Tool, ToolOutcome};

/// SubAgent 工具的注册名（对外保持稳定）。
pub const SUBAGENT_TOOL_NAME: &str = "subagent";

/// 父 Agent 派发子任务时发出的请求。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubAgentRequest {
    /// 目标 Agent 配置名。
    pub agent_name: String,
    /// 任务描述。
    pub task: String,
    /// 可选：显式复用子会话。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// 受理回执：`submit` 同步返回，模型依赖它获得跟踪句柄或立即纠错。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubAgentReceipt {
    /// 是否受理。
    pub accepted: bool,
    /// 受理后的任务跟踪句柄（轮内临时）。
    pub task_id: String,
    /// 受理落定的子代理会话 ID（长期锚点）。
    pub session_id: String,
    /// 受理即时的会话标题。
    pub title: String,
    /// 拒绝原因（`accepted=false` 时）。
    pub reason: String,
}

impl SubAgentReceipt {
    /// 受理成功回执。
    pub fn accepted(task_id: &str, session_id: &str, title: &str) -> Self {
        Self {
            accepted: true,
            task_id: task_id.to_string(),
            session_id: session_id.to_string(),
            title: title.to_string(),
            reason: String::new(),
        }
    }

    /// 拒绝回执。
    pub fn rejected(reason: &str) -> Self {
        Self {
            accepted: false,
            task_id: String::new(),
            session_id: String::new(),
            title: String::new(),
            reason: reason.to_string(),
        }
    }
}

/// 宿主实现并注入 SubAgent 工具的派发器；创建权归宿主。
#[async_trait]
pub trait SubAgentDispatcher: Send + Sync {
    /// 受理派发请求并同步返回回执。
    async fn submit(&self, cx: &RunCx, req: SubAgentRequest) -> Result<SubAgentReceipt, BoxError>;
}

/// SubAgent 原语的工具形态：解析参数 → submit → 同步回执 → 返回文本。
pub struct SubAgent {
    dispatcher: Arc<dyn SubAgentDispatcher>,
}

impl SubAgent {
    /// 创建绑定到指定派发器的 SubAgent 工具。
    pub fn new(dispatcher: impl SubAgentDispatcher + 'static) -> Self {
        Self {
            dispatcher: Arc::new(dispatcher),
        }
    }
}

const SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "agent_name": {"type": "string", "description": "目标 Agent 配置名"},
        "task": {"type": "string", "description": "要委托给子 Agent 的任务描述，需自包含（子 Agent 看不到本对话的上下文）"},
        "session_id": {"type": "string", "description": "可选：显式复用某个已存在的子会话以延续其上下文；留空则由系统按复用策略决定"}
    },
    "required": ["agent_name", "task"]
}"#;

/// 解析一次并缓存。这是编译期常量，解析失败属于代码错误，
/// 必须立即暴露，不能静默退化成空 schema 让模型猜参数。
fn schema() -> &'static Value {
    static SCHEMA_VALUE: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    SCHEMA_VALUE
        .get_or_init(|| serde_json::from_str(SCHEMA).expect("SUBAGENT schema 常量必须是合法 JSON"))
}

#[async_trait]
impl Tool for SubAgent {
    fn name(&self) -> &str {
        SUBAGENT_TOOL_NAME
    }

    fn description(&self) -> &str {
        "派发子任务给另一个 Agent 异步执行。调用后立即同步返回受理回执（含跟踪句柄），子任务在后台独立运行；之后用收集工具按跟踪句柄等待并汇总结果。"
    }

    fn parameters(&self) -> Value {
        schema().clone()
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolOutcome, BoxError> {
        let req: SubAgentRequest = match serde_json::from_value(args) {
            Ok(req) => req,
            Err(e) => {
                return Ok(ToolOutcome::Done(format!(
                    "派发被拒绝：参数解析失败（{e}）"
                )));
            }
        };
        if req.agent_name.is_empty() {
            return Ok(ToolOutcome::Done(
                "派发被拒绝：agent_name 不能为空".to_string(),
            ));
        }
        if req.task.is_empty() {
            return Ok(ToolOutcome::Done("派发被拒绝：task 不能为空".to_string()));
        }
        let receipt = match self.dispatcher.submit(cx, req).await {
            Ok(receipt) => receipt,
            Err(e) => return Ok(ToolOutcome::Done(format!("派发失败：{e}"))),
        };
        if !receipt.accepted {
            return Ok(ToolOutcome::Done(format!("派发被拒绝：{}", receipt.reason)));
        }
        Ok(ToolOutcome::Done(format!(
            "子任务已受理并开始运行。跟踪句柄：{}。请用收集工具等待该句柄的结果，不要重复派发。",
            receipt.task_id
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};

    use crate::context::{Cancel, Extensions};
    use crate::runtime::{RunId, TaskId};

    type RespondFn =
        Arc<dyn Fn(SubAgentRequest, usize) -> Result<SubAgentReceipt, BoxError> + Send + Sync>;

    #[derive(Clone)]
    struct FakeDispatcher {
        respond: Option<RespondFn>,
        reqs: Arc<Mutex<Vec<SubAgentRequest>>>,
    }

    impl FakeDispatcher {
        fn new() -> Self {
            Self {
                respond: None,
                reqs: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn respond(
            mut self,
            f: impl Fn(SubAgentRequest, usize) -> Result<SubAgentReceipt, BoxError>
            + Send
            + Sync
            + 'static,
        ) -> Self {
            self.respond = Some(Arc::new(f));
            self
        }

        fn req_count(&self) -> usize {
            self.reqs.lock().unwrap().len()
        }
    }

    #[async_trait]
    impl SubAgentDispatcher for FakeDispatcher {
        async fn submit(
            &self,
            _cx: &RunCx,
            req: SubAgentRequest,
        ) -> Result<SubAgentReceipt, BoxError> {
            let n = {
                let mut reqs = self.reqs.lock().unwrap();
                let n = reqs.len();
                reqs.push(req.clone());
                n
            };
            match &self.respond {
                Some(f) => f(req, n),
                None => Ok(SubAgentReceipt::accepted(&format!("task-{n}"), "", "")),
            }
        }
    }

    fn cx() -> RunCx {
        RunCx::new(
            Cancel::new(),
            Extensions::new(),
            RunId::from("rt-test"),
            TaskId::from("rt-test"),
        )
    }

    fn args(agent_name: &str, task: &str) -> Value {
        serde_json::to_value(SubAgentRequest {
            agent_name: agent_name.into(),
            task: task.into(),
            session_id: None,
        })
        .unwrap()
    }

    fn handle_of(out: &str) -> String {
        out.split_once("跟踪句柄：")
            .map(|(_, rest)| rest.split('。').next().unwrap_or(rest).to_string())
            .unwrap_or_default()
    }

    async fn run_tool(tool: &SubAgent, args: Value) -> String {
        match tool.execute(&cx(), args).await.unwrap() {
            ToolOutcome::Done(text) => text,
            ToolOutcome::Suspend(_) => panic!("subagent 不应挂起"),
        }
    }

    #[test]
    fn tool_metadata_matches_goagent() {
        let tool = SubAgent::new(FakeDispatcher::new());
        assert_eq!(tool.name(), SUBAGENT_TOOL_NAME);
        assert_eq!(tool.name(), "subagent");
        assert_eq!(
            tool.description(),
            "派发子任务给另一个 Agent 异步执行。调用后立即同步返回受理回执（含跟踪句柄），子任务在后台独立运行；之后用收集工具按跟踪句柄等待并汇总结果。"
        );
        let schema = tool.parameters();
        let required: Vec<&str> = schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(required, vec!["agent_name", "task"]);
        for key in ["agent_name", "task", "session_id"] {
            assert_eq!(schema["properties"][key]["type"], "string");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn parallel_submit_does_not_collapse() {
        let seq = Arc::new(AtomicU32::new(0));
        let seq2 = seq.clone();
        let dispatcher = FakeDispatcher::new().respond(move |_, _| {
            Ok(SubAgentReceipt::accepted(
                &format!("t-{}", seq2.fetch_add(1, Ordering::SeqCst)),
                "",
                "",
            ))
        });
        let tool = Arc::new(SubAgent::new(dispatcher.clone()));
        let mut tasks = Vec::new();
        for i in 0..50 {
            let tool = tool.clone();
            tasks.push(tokio::spawn(async move {
                let out = run_tool(&tool, args("worker", &format!("task-{i}"))).await;
                (i, out)
            }));
        }
        let mut handles = std::collections::HashSet::new();
        for t in tasks {
            let (i, out) = t.await.unwrap();
            assert!(
                out.contains("跟踪句柄："),
                "回执文本应携带跟踪句柄，得到 {out:?}"
            );
            assert!(out.starts_with("子任务已受理并开始运行。"));
            handles.insert(handle_of(&out));
            let _ = i;
        }
        assert_eq!(handles.len(), 50, "并行派发应产生 50 个唯一句柄（不坍缩）");
        assert_eq!(
            dispatcher.req_count(),
            50,
            "Dispatcher 应收到 50 个请求（无丢失）"
        );
    }

    #[tokio::test]
    async fn duplicate_submit_returns_independent_receipts() {
        let seq = Arc::new(AtomicU32::new(0));
        let seq2 = seq.clone();
        let dispatcher = FakeDispatcher::new().respond(move |_, _| {
            Ok(SubAgentReceipt::accepted(
                &format!("t-{}", seq2.fetch_add(1, Ordering::SeqCst)),
                "",
                "",
            ))
        });
        let tool = SubAgent::new(dispatcher.clone());
        let a = args("worker", "same-task");
        let out1 = run_tool(&tool, a.clone()).await;
        let out2 = run_tool(&tool, a).await;
        assert_ne!(out1, out2, "重复派发应返回独立回执");
        assert_eq!(dispatcher.req_count(), 2);
    }

    #[tokio::test]
    async fn rejected_receipt_is_relayed_to_model() {
        let dispatcher =
            FakeDispatcher::new().respond(|_, _| Ok(SubAgentReceipt::rejected("并发上限已满")));
        let tool = SubAgent::new(dispatcher);
        let out = run_tool(&tool, args("worker", "task")).await;
        assert_eq!(out, "派发被拒绝：并发上限已满");
    }

    #[tokio::test]
    async fn submit_error_is_relayed_to_model() {
        let dispatcher = FakeDispatcher::new().respond(|_, _| Err("派发通道已关闭".into()));
        let tool = SubAgent::new(dispatcher);
        let out = run_tool(&tool, args("worker", "task")).await;
        assert_eq!(out, "派发失败：派发通道已关闭");
    }

    #[tokio::test]
    async fn param_validation_rejects_without_touching_dispatcher() {
        let dispatcher = FakeDispatcher::new();
        let tool = SubAgent::new(dispatcher.clone());

        let out = run_tool(&tool, serde_json::json!({"task": "x"})).await;
        assert_eq!(
            out,
            "派发被拒绝：参数解析失败（missing field `agent_name`）"
        );

        let out = run_tool(&tool, serde_json::json!({"agent_name": "w"})).await;
        assert_eq!(out, "派发被拒绝：参数解析失败（missing field `task`）");

        let out = run_tool(&tool, serde_json::json!({"agent_name": "", "task": "x"})).await;
        assert_eq!(out, "派发被拒绝：agent_name 不能为空");

        let out = run_tool(&tool, serde_json::json!({"agent_name": "w", "task": ""})).await;
        assert_eq!(out, "派发被拒绝：task 不能为空");

        assert_eq!(dispatcher.req_count(), 0, "校验失败不应到达 Dispatcher");
    }

    #[tokio::test]
    async fn accepted_receipt_text_is_verbatim() {
        let dispatcher = FakeDispatcher::new();
        let tool = SubAgent::new(dispatcher);
        let out = run_tool(&tool, args("worker", "task")).await;
        assert_eq!(
            out,
            "子任务已受理并开始运行。跟踪句柄：task-0。请用收集工具等待该句柄的结果，不要重复派发。"
        );
    }

    #[test]
    fn receipt_constructors() {
        let ok = SubAgentReceipt::accepted("t1", "s1", "标题");
        assert!(ok.accepted);
        assert_eq!(ok.task_id, "t1");
        assert_eq!(ok.session_id, "s1");
        assert_eq!(ok.title, "标题");
        assert_eq!(ok.reason, "");

        let no = SubAgentReceipt::rejected("满了");
        assert!(!no.accepted);
        assert_eq!(no.task_id, "");
        assert_eq!(no.reason, "满了");
    }

    #[test]
    fn request_session_id_is_optional() {
        let req: SubAgentRequest = serde_json::from_value(serde_json::json!({
            "agent_name": "w", "task": "t"
        }))
        .unwrap();
        assert_eq!(req.session_id, None);
        let v = serde_json::to_value(&req).unwrap();
        assert!(v.get("session_id").is_none());
        let req2: SubAgentRequest = serde_json::from_value(serde_json::json!({
            "agent_name": "w", "task": "t", "session_id": "s-9"
        }))
        .unwrap();
        assert_eq!(req2.session_id.as_deref(), Some("s-9"));
    }
}
