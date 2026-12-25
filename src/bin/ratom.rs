//! 默认 CLI：流式对话，将思考流与工具执行过程打印到屏幕。
//!
//! 用法：`ratom <问题>`，或 `echo "问题" | ratom`。
//! 安装：`cargo install --path .`。

use std::io::{Read, Write};
use std::path::Path;
use std::process::ExitCode;

use ratom::{Agent, Bash, Event, Outcome};
use serde_json::Value;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let zh = wants_zh(std::env::var("RATOM_LANG").ok().as_deref());

    let mut question = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    if question.trim().is_empty() {
        let mut buf = String::new();
        let _ = std::io::stdin().read_to_string(&mut buf);
        question = buf.trim().to_string();
    }
    if question.is_empty() {
        eprintln!(
            "{}",
            pick(
                zh,
                "用法: ratom <问题>，或通过标准输入传入问题",
                "Usage: ratom <question>, or pipe a question via stdin"
            )
        );
        return ExitCode::from(1);
    }

    println!("{}{question}", pick(zh, "问题: ", "Question: "));
    print!("{}", pick(zh, "思考: ", "Thinking: "));
    let _ = std::io::stdout().flush();

    let mut agent = Agent::ask(question)
        .tool(Bash::new())
        .on_event(move |event| match event {
            Event::ThinkingDelta(delta) | Event::ContentDelta(delta) => {
                print!("{delta}");
                let _ = std::io::stdout().flush();
            }
            Event::ToolExecStart { name, args, .. } => {
                println!(
                    "\n{}{name}, {}",
                    pick(zh, "正在执行", "Running"),
                    format_args(&args)
                );
            }
            Event::ToolExecEnd {
                name,
                success,
                result,
                error,
                ..
            } => {
                let status = match (success, error) {
                    (true, _) => pick(zh, "成功", "ok").to_string(),
                    (false, Some(e)) => format!("{}: {e}", pick(zh, "失败", "failed")),
                    (false, None) => pick(zh, "失败", "failed").to_string(),
                };
                println!(
                    "{} {name} ({status})",
                    pick(zh, "[工具] 执行结束:", "[tool] finished:")
                );
                let trimmed = result.trim().replace('\n', " ");
                if !trimmed.is_empty() {
                    let total = trimmed.chars().count();
                    let shown: String = trimmed.chars().take(120).collect();
                    let suffix = if total > 120 { "..." } else { "" };
                    println!("      {}: {shown}{suffix}", pick(zh, "结果", "result"));
                }
            }
            _ => {}
        });
    if zh {
        agent = agent.use_zh();
    }
    if let Some(system) = load_agents_md() {
        agent = agent.system(system);
    }
    let result = agent.run().await;

    match result {
        Ok(Outcome::Answer { text, .. }) => {
            println!("\n\n{}: {text}", pick(zh, "回答", "Answer"))
        }
        Ok(Outcome::Stopped {
            request, detail, ..
        }) => match (request, detail) {
            (Some(req), _) => println!(
                "\n\n{}: {req:?}",
                pick(zh, "需要你回答", "Needs your input")
            ),
            (None, Some(reason)) => println!("\n\n{}: {reason}", pick(zh, "中止", "Stopped")),
            (None, None) => println!("\n\n{}", pick(zh, "已停止", "Stopped")),
        },
        Err(e) => {
            eprintln!("\n{}: {e}", pick(zh, "错误", "Error"));
            return ExitCode::from(1);
        }
    }
    ExitCode::SUCCESS
}

/// 终端文案按语言二选一；与模型面文案共用 `RATOM_LANG` 开关。
fn pick(zh: bool, zh_text: &'static str, en_text: &'static str) -> &'static str {
    if zh { zh_text } else { en_text }
}

/// `RATOM_LANG` 是否要求中文模型面文案。
///
/// 只接受显式声明：`zh` / `zh-cn` / `zh_cn` / `cn` / `chinese`（大小写不敏感，忽略首尾空白）。
/// 未设置、空串、或其它取值都按英文——与 `RATOM_BASE_URL` 一类变量的「空串视为未设置」一致，
/// 也避免从 `LANG` / 界面语言推断（`DESIGN-LANG.md` §8）。
fn wants_zh(raw: Option<&str>) -> bool {
    let Some(raw) = raw else {
        return false;
    };
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "zh" | "zh-cn" | "zh_cn" | "cn" | "chinese"
    )
}

/// 读取当前工作目录下的 `AGENTS.md` 作为系统提示；不存在或为空时返回 `None`。
fn load_agents_md() -> Option<String> {
    let path = std::env::current_dir().ok()?.join("AGENTS.md");
    read_agents_md(&path)
}

fn read_agents_md(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 将工具参数 JSON 转为 `key=value` 列表，按 key 排序后用 ", " 连接成一行。
fn format_args(args: &Value) -> String {
    match args.as_object() {
        Some(map) if !map.is_empty() => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            keys.iter()
                .map(|k| format!("{k}={}", map[k.as_str()]))
                .collect::<Vec<_>>()
                .join(", ")
        }
        _ => args.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("ratom-cli-{}-{name}", std::process::id()))
    }

    #[test]
    fn lang_env_only_accepts_explicit_chinese() {
        assert!(wants_zh(Some("zh")));
        assert!(wants_zh(Some(" ZH-CN ")));
        assert!(wants_zh(Some("Chinese")));
        assert!(wants_zh(Some("cn")));
        assert!(!wants_zh(None));
        assert!(!wants_zh(Some("")));
        assert!(!wants_zh(Some("   ")));
        assert!(!wants_zh(Some("en")));
        assert!(!wants_zh(Some("zh-TW")));
    }

    #[test]
    fn missing_agents_md_returns_none() {
        let path = temp_path("missing").join("AGENTS.md");
        assert_eq!(read_agents_md(&path), None);
    }

    #[test]
    fn empty_agents_md_returns_none() {
        let path = temp_path("empty.md");
        fs::write(&path, "  \n\t\n").unwrap();
        assert_eq!(read_agents_md(&path), None);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn agents_md_content_is_trimmed() {
        let path = temp_path("content.md");
        fs::write(&path, "\n# 规则\n\n用中文回答。\n\n").unwrap();
        assert_eq!(
            read_agents_md(&path).as_deref(),
            Some("# 规则\n\n用中文回答。")
        );
        let _ = fs::remove_file(&path);
    }
}
