//! 自定义工具 + 挂起授权 + 恢复：由宿主决定是否放行高风险操作。
//!
//! 工具返回 `ToolOutcome::Suspend` 后循环挂起并交回完整上下文；
//! 宿主补一条 `role=tool` 的裁决消息，再以 `Agent::resume` 续跑。

use async_trait::async_trait;
use rice::{Agent, BoxError, ExternalInputRequest, Message, Outcome, RunCx, Tool, ToolOutcome};
use serde_json::{Value, json};

/// 需要人工授权的工具：每次调用都先挂起，等宿主放行。
struct TransferMoney;

#[async_trait]
impl Tool for TransferMoney {
    fn name(&self) -> &str {
        "transfer_money"
    }

    fn description(&self) -> &str {
        "向指定账户转账（高风险操作，需要人工授权）"
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "to": {"type": "string", "description": "收款账户"},
                "amount": {"type": "number", "description": "金额"}
            },
            "required": ["to", "amount"]
        })
    }

    async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolOutcome, BoxError> {
        Ok(ToolOutcome::Suspend(ExternalInputRequest::permission(
            "transfer_money",
            args,
            json!({"reason": "转账属于高风险操作，需要用户确认"}),
        )))
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let question = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let question = if question.trim().is_empty() {
        "请帮我给 alice 转账 100 元".to_string()
    } else {
        question
    };

    let mut pending_question = Some(question);
    let mut history: Vec<Message> = Vec::new();

    loop {
        let out = match pending_question.take() {
            Some(q) => Agent::ask(q).tool(TransferMoney).run().await?,
            None => {
                Agent::resume(history.clone())
                    .tool(TransferMoney)
                    .run()
                    .await?
            }
        };

        match out {
            Outcome::Answer { text, .. } => {
                println!("回答: {text}");
                break;
            }
            Outcome::Suspended {
                request, messages, ..
            } => {
                println!(
                    "挂起请求: kind={} 工具={} 参数={} 详情={}",
                    request.kind, request.tool_name, request.arguments, request.details
                );
                // 演示：自动批准；真实宿主可在此读标准输入或弹授权窗
                let decision = "已授权：转账已执行完成";
                println!("宿主裁决: {decision}");
                history = messages.to_vec();
                history.push(Message::tool(&request.tool_call_id, decision));
            }
            Outcome::Aborted { reason, .. } => {
                println!("中止: {reason}");
                break;
            }
        }
    }
    Ok(())
}
