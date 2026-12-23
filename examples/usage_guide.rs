//! 《Rice 使用指南》配套示例：系统提示、历史、工具、事件、控制平面。
//!
//! 用法：`cargo run --example usage_guide -- "请用 bash 查看当前目录，然后简要总结"`

use rice::{Agent, Bash, Event, Message, Outcome, Registry};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let question = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let question = if question.trim().is_empty() {
        "请用 bash 查看当前目录下有哪些文件，然后简要总结".to_string()
    } else {
        question
    };

    // 显式创建控制平面：本次运行会被登记，宿主可查询状态、取消、等待结束。
    let registry = Registry::new();
    let run_id = "usage-demo-1";
    let task_id = "usage-task-1";

    // 预登记为 Pending；运行时内核接管为 Running，结束时结算为终态。
    let handle = registry.register(run_id)?;

    let out = Agent::ask(question)
        .system("你是简洁的助手；需要查看文件或执行命令时使用 bash 工具。")
        .history([Message::user(
            "上一轮对话：我们正在了解这个项目的目录结构。",
        )])
        .tool(Bash::new())
        .registry(registry.clone())
        .run_id(run_id)
        .task_id(task_id)
        .on_event(|event| match event {
            Event::ToolExecStart { name, args, .. } => {
                println!("[事件] 开始执行工具 {name}: {args}");
            }
            Event::ToolExecEnd {
                name,
                success,
                result,
                error,
                ..
            } => {
                let status = if success {
                    "成功".to_string()
                } else {
                    format!("失败: {}", error.unwrap_or_default())
                };
                println!(
                    "[事件] 工具 {name} 结束（{status}），结果 {} 字符",
                    result.len()
                );
            }
            Event::TokenUsage {
                iteration,
                usage,
                duration,
            } => {
                println!("[事件] 第 {iteration} 轮用量: {usage:?}，耗时 {duration:?}");
            }
            Event::LoopEnd { iteration } => println!("[事件] 第 {iteration} 轮循环结束"),
            _ => {}
        })
        .run()
        .await?;

    match &out {
        Outcome::Answer { text, .. } => println!("\n回答: {text}"),
        Outcome::Suspended { request, .. } => println!("\n挂起: {request:?}"),
        Outcome::Aborted { reason, .. } => println!("\n中止: {reason}"),
    }

    // 三种终局都携带完整上下文、用量与运行 ID。
    println!("停止原因: {:?}", out.stop());
    println!("运行 ID: {}", out.run_id());
    println!("累计用量: {:?}", out.usage());
    println!("消息条数: {}", out.messages().len());

    // 内核不会自动移除终态条目；宿主按需读取后清理。
    handle.done().await;
    println!("登记表状态: {:?}", handle.status());
    println!(
        "按任务 ID 查询: {:?}",
        registry.by_task(task_id).map(|h| h.id().to_string())
    );
    registry.unregister(run_id);

    Ok(())
}
