//! 《工具开发指南》配套示例：自定义 Tool、错误处理、配置注入、请求授权与 ToolExecutor。
//!
//! 用法：
//!   cargo run --example tool_guide -- --check   # 离线：脚本化模型依次调用三个工具，不访问网络
//!   cargo run --example tool_guide -- "问题"      # 真实模型（默认本机 Ollama）

use std::collections::VecDeque;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::stream;
use ratom::{
    Agent, BoxError, ChatRequest, Lang, Chunk, Event, ExternalInputRequest, Llm, LlmError, LlmStream,
    Message, Outcome, RunCx, Tool, ToolCallDelta, ToolResult, Toolbox, Usage,
};
use serde_json::{Value, json};

/// 宿主通过 `.value(AppConfig { .. })` 注入的配置，工具用 `cx.get::<AppConfig>()` 读取。
struct AppConfig {
    allowed_dir: PathBuf,
}

// ── 工具一：正常返回 ──

struct WordCount;

#[async_trait]
impl Tool for WordCount {
    fn name(&self) -> &str {
        "word_count"
    }

    fn description(&self, _lang: Lang) -> &str {
        "统计一段文本的字符数与词数"
    }

    fn parameters(&self, _lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "要统计的文本"}
            },
            "required": ["text"]
        })
    }

    async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let Some(text) = args.get("text").and_then(Value::as_str) else {
            return Err("缺少 text 参数（必须是字符串）".into());
        };
        let chars = text.chars().count();
        let words = text.split_whitespace().count();
        Ok(ToolResult::text(format!("字符数: {chars}, 词数: {words}")))
    }
}

// ── 工具二：读取注入配置 + 返回错误 ──

struct ReadFile;

#[async_trait]
impl Tool for ReadFile {
    fn name(&self) -> &str {
        "read_file"
    }

    fn description(&self, _lang: Lang) -> &str {
        "读取允许目录内的文本文件（最多返回 2000 个字符）"
    }

    fn parameters(&self, _lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "相对于允许目录的文件路径"}
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        let Some(rel) = args.get("path").and_then(Value::as_str) else {
            return Err("缺少 path 参数（必须是字符串）".into());
        };
        let Some(cfg) = cx.get::<AppConfig>() else {
            return Err("宿主未注入 AppConfig".into());
        };
        let rel_path = Path::new(rel);
        if rel_path.is_absolute()
            || rel_path
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return Err("路径越界：只允许读取允许目录内的相对路径".into());
        }
        let target = cfg.allowed_dir.join(rel_path);
        let content = std::fs::read_to_string(&target)
            .map_err(|e| format!("读取 {} 失败: {e}", target.display()))?;
        let total = content.chars().count();
        let shown: String = content.chars().take(2000).collect();
        let suffix = if total > 2000 {
            "\n[内容过长，已截断]"
        } else {
            ""
        };
        Ok(ToolResult::text(format!("{shown}{suffix}")))
    }
}

// ── 工具三：返回授权请求、停下来等宿主决定 ──

struct DeleteFile;

#[async_trait]
impl Tool for DeleteFile {
    fn name(&self) -> &str {
        "delete_file"
    }

    fn description(&self, _lang: Lang) -> &str {
        "删除指定文件（高风险操作，需要用户授权）"
    }

    fn parameters(&self, _lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "要删除的文件路径"}
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        Ok(ToolResult::needs_input(ExternalInputRequest::new(
            "delete_file",
            args,
            json!({"reason": "删除文件不可恢复，需要用户确认"}),
        )))
    }
}

/// 每次运行重新构造工具表（Toolbox 不实现 Clone，恢复运行需要新的执行器）。
fn toolbox() -> Toolbox {
    let mut tb = Toolbox::new();
    tb.register(WordCount)
        .register(ReadFile)
        .register(DeleteFile);
    tb
}

// ── 离线校验用的脚本化模型 ──

#[derive(Clone)]
struct ScriptedLlm {
    rounds: Arc<Mutex<VecDeque<Vec<Chunk>>>>,
}

impl ScriptedLlm {
    fn check() -> Self {
        let mut rounds = VecDeque::new();
        rounds.push_back(vec![
            tool_delta(0, "call-1", "word_count", r#"{"text":"hello rust world"}"#),
            tool_delta(1, "call-2", "read_file", r#"{"path":"../etc/passwd"}"#),
            tool_delta(2, "call-3", "delete_file", r#"{"path":"/tmp/demo.txt"}"#),
            Chunk::Done {
                finish_reason: "tool_calls".into(),
                usage: Some(Usage {
                    prompt_tokens: 10,
                    completion_tokens: 5,
                    total_tokens: 15,
                }),
            },
        ]);
        rounds.push_back(vec![
            Chunk::Content("全部处理完成".into()),
            Chunk::Done {
                finish_reason: "stop".into(),
                usage: Some(Usage {
                    prompt_tokens: 20,
                    completion_tokens: 4,
                    total_tokens: 24,
                }),
            },
        ]);
        Self {
            rounds: Arc::new(Mutex::new(rounds)),
        }
    }
}

fn tool_delta(index: usize, id: &str, name: &str, args: &str) -> Chunk {
    Chunk::ToolCall(ToolCallDelta {
        index,
        id: Some(id.into()),
        name: Some(name.into()),
        arguments: Some(args.into()),
    })
}

#[async_trait]
impl Llm for ScriptedLlm {
    async fn stream(&self, _cx: &RunCx, _req: ChatRequest) -> Result<LlmStream, LlmError> {
        let chunks = self.rounds.lock().unwrap().pop_front().unwrap_or_default();
        Ok(Box::pin(stream::iter(chunks.into_iter().map(Ok))))
    }
}

fn print_messages(messages: &[Message]) {
    for (i, msg) in messages.iter().enumerate() {
        let text = msg.text().replace('\n', " ");
        let preview: String = text.chars().take(80).collect();
        println!(
            "  消息[{i}] role={:?} tool_call_id={:?} text={preview:?} tool_calls={}",
            msg.role,
            msg.tool_call_id,
            msg.tool_calls.len()
        );
    }
}

async fn run_check() -> Result<(), Box<dyn std::error::Error>> {
    let llm = ScriptedLlm::check();
    let out = Agent::ask("请统计文本、读取 Cargo.toml 并删除 /tmp/demo.txt")
        .llm(llm.clone())
        .executor(toolbox())
        .value(AppConfig {
            allowed_dir: std::env::current_dir()?,
        })
        .run()
        .await?;

    let Outcome::Stopped {
        request: Some(request),
        messages,
        ..
    } = out
    else {
        return Err("预期第三个工具要求人决定".into());
    };
    println!(
        "需要人决定: 工具={} 参数={}",
        request.tool_name, request.arguments
    );
    println!("收尾前的上下文:");
    print_messages(&messages);

    let mut history = messages.to_vec();
    history.push(Message::tool(
        &request.tool_call_id,
        "已授权：删除操作已模拟完成",
    ));

    let done = Agent::resume(history)
        .llm(llm)
        .executor(toolbox())
        .value(AppConfig {
            allowed_dir: std::env::current_dir()?,
        })
        .run()
        .await?;
    println!("恢复后回答: {:?}", done.answer());
    Ok(())
}

fn print_event(event: Event) {
    match event {
        Event::ToolExecStart { name, args, .. } => println!("\n[事件] 调用工具 {name}: {args}"),
        Event::ToolExecEnd {
            name,
            success,
            error,
            ..
        } => println!(
            "[事件] 工具 {name} 结束: {}",
            if success {
                "成功".to_string()
            } else {
                format!("失败: {}", error.unwrap_or_default())
            }
        ),
        _ => {}
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--check") {
        return run_check().await;
    }

    let question = if args.is_empty() {
        "请用 word_count 统计文本 hello rust world，用 read_file 读取 Cargo.toml 的前几行，再用 delete_file 删除 /tmp/demo.txt。".to_string()
    } else {
        args.join(" ")
    };

    let mut pending = Some(question);
    let mut history: Vec<Message> = Vec::new();
    let mut approvals = 0;

    loop {
        let out = match pending.take() {
            Some(q) => {
                Agent::ask(q)
                    .tool(WordCount)
                    .tool(ReadFile)
                    .tool(DeleteFile)
                    .value(AppConfig {
                        allowed_dir: std::env::current_dir()?,
                    })
                    .on_event(print_event)
                    .run()
                    .await?
            }
            None => {
                Agent::resume(history.clone())
                    .tool(WordCount)
                    .tool(ReadFile)
                    .tool(DeleteFile)
                    .value(AppConfig {
                        allowed_dir: std::env::current_dir()?,
                    })
                    .on_event(print_event)
                    .run()
                    .await?
            }
        };

        match out {
            Outcome::Answer { text, .. } => {
                println!("\n回答: {text}");
                break;
            }
            Outcome::Stopped {
                request: Some(request),
                messages,
                ..
            } => {
                approvals += 1;
                if approvals > 3 {
                    println!("问人次数过多，停止");
                    break;
                }
                println!(
                    "\n需要人决定: 工具={} 参数={} 详情={}",
                    request.tool_name, request.arguments, request.details
                );
                let decision = "已授权：删除操作已模拟完成";
                println!("宿主裁决: {decision}");
                history = messages.to_vec();
                history.push(Message::tool(&request.tool_call_id, decision));
            }
            Outcome::Stopped { detail, .. } => {
                println!("\n中止: {}", detail.unwrap_or_default());
                break;
            }
        }
    }
    Ok(())
}
