//! SubAgent 工具：父 Agent 派发子任务，宿主 Dispatcher 受理并在后台跑子 Agent。
//!
//! 用法：`cargo run --example subagent -- 请把“列出当前目录的文件”派发给子代理，然后告诉我已派发`

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rice::{
    Agent, Bash, BoxError, Outcome, RunCx, SubAgent, SubAgentDispatcher, SubAgentReceipt,
    SubAgentRequest, new_run_id,
};

/// 宿主受理方：登记子任务、后台起子 Agent、同步返回受理回执，并记下句柄供退出前等待。
#[derive(Clone)]
struct HostDispatcher {
    children: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl HostDispatcher {
    fn new() -> Self {
        Self {
            children: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[async_trait]
impl SubAgentDispatcher for HostDispatcher {
    async fn submit(&self, _cx: &RunCx, req: SubAgentRequest) -> Result<SubAgentReceipt, BoxError> {
        let task_id = format!("child-{}", new_run_id());
        let child = Agent::ask(req.task.clone()).tool(Bash::new());
        let id = task_id.clone();
        let title = req.task.clone();
        // 宿主编排生命周期：子任务在后台独立运行，不继承父工具调用的取消状态
        let handle = tokio::spawn(async move {
            match child.run().await {
                Ok(Outcome::Answer { text, .. }) => println!("\n[子任务 {id}] 完成: {text}"),
                Ok(other) => println!("\n[子任务 {id}] 结束: {:?}", other.stop()),
                Err(e) => println!("\n[子任务 {id}] 失败: {e}"),
            }
        });
        self.children.lock().unwrap().push(handle);
        Ok(SubAgentReceipt::accepted(&task_id, &task_id, &title))
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let question = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let question = if question.trim().is_empty() {
        "请把“列出当前目录下的文件”这个任务派发给子代理，然后直接告诉我已派发。".to_string()
    } else {
        question
    };

    let dispatcher = HostDispatcher::new();
    let out = Agent::ask(question)
        .tool(SubAgent::new(dispatcher.clone()))
        .run()
        .await?;
    println!("父 Agent 回答: {:?}", out.answer());

    // 等后台子任务跑完，展示子 Agent 的最终答案
    let handles: Vec<_> = std::mem::take(&mut *dispatcher.children.lock().unwrap());
    for handle in handles {
        let _ = handle.await;
    }
    Ok(())
}
