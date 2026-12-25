//! 自定义工具 + 请求授权 + 补答复重起：由宿主决定是否放行高风险操作。
//!
//! 工具返回 `ToolResult::needs_input` 后本次运行收尾并交回完整上下文；
//! 宿主补一条 `role=tool` 的裁决消息，再以 `Agent::resume` 续跑。

use async_trait::async_trait;
use ratom::{
    Agent, BoxError, ExternalInputRequest, Lang, Message, Outcome, RunCx, Tool, ToolResult,
};
use serde_json::{Value, json};

/// 需要人工授权的工具：每次调用都返回授权请求，本轮到此结束，等宿主补答复重起。
struct TransferMoney;

#[async_trait]
impl Tool for TransferMoney {
    fn name(&self) -> &str {
        "transfer_money"
    }

    fn description(&self, _lang: Lang) -> &str {
        "向指定账户转账（高风险操作，需要人工授权）"
    }

    fn parameters(&self, _lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "to": {"type": "string", "description": "收款账户"},
                "amount": {"type": "number", "description": "金额"}
            },
            "required": ["to", "amount"]
        })
    }

    async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        Ok(ToolResult::needs_input(ExternalInputRequest::new(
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
            Outcome::Stopped {
                request: Some(request),
                messages,
                ..
            } => {
                println!(
                    "需要人决定: 工具={} 参数={} 详情={}",
                    request.tool_name, request.arguments, request.details
                );
                // 演示：自动批准；真实宿主可在此读标准输入或弹授权窗。
                // 拒绝或取消同样是「一次回答」，区别只是 approved=false。
                let decision = "已授权：转账已执行完成";
                println!("宿主裁决: {decision}");
                history = messages.to_vec();
                history.push(Message::tool(&request.tool_call_id, decision));
            }
            Outcome::Stopped { detail, .. } => {
                println!("中止: {}", detail.unwrap_or_default());
                break;
            }
        }
    }
    Ok(())
}
