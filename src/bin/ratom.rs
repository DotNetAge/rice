//! 默认 CLI：流式对话，将思考流与工具执行过程打印到屏幕。
//!
//! 用法：`ratom [选项] [问题...]`，或 `echo "问题" | ratom`。
//! 安装：`cargo install --path .`。
//!
//! 最小选项解析只识别 `-i/--image <path>`（可重复）与 `-f/--file <path>`（可重复）；
//! 无法识别的参数仍按旧规则用单个空格拼成问题文本。`--` 之后的所有参数一律是问题文本。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ratom::{
    Agent, Bash, Event, ModelParams, Outcome, TOOL_RESULT_MAX_CHARS, TRUNCATE_MARKER,
    TRUNCATE_MARKER_EN, truncate_middle,
};
use serde_json::Value;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let zh = wants_zh(std::env::var("RATOM_LANG").ok().as_deref());

    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli = match parse_args(&args) {
        Ok(cli) => cli,
        Err(message) => {
            eprintln!("{}", parse_error_text(zh, &message));
            return ExitCode::from(1);
        }
    };

    let mut question = match render_question(&cli.pieces, zh) {
        Ok(question) => question,
        Err(err) => {
            eprintln!("{}", file_input_error_text(zh, &err));
            return ExitCode::from(1);
        }
    };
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
                "用法: ratom [-i <图片路径>]... [-f <文本文件路径>]... [问题...]，或通过标准输入传入问题",
                "Usage: ratom [-i <image path>]... [-f <text file path>]... [question...], or pipe a question via stdin"
            )
        );
        return ExitCode::from(1);
    }

    println!("{}{question}", pick(zh, "问题: ", "Question: "));
    print!("{}", pick(zh, "思考: ", "Thinking: "));
    let _ = std::io::stdout().flush();

    // RATOM_THINKING：只有显式的 0/false/off 关闭；未设置、空串或其它取值都保持默认开启。
    let thinking_on = thinking_from_env(std::env::var("RATOM_THINKING").ok().as_deref());
    // RATOM_MAX_TOKENS：正整数才生效；空、0、负数、小数、溢出等非法值视为未设置。
    let max_tokens = max_tokens_from_env(std::env::var("RATOM_MAX_TOKENS").ok().as_deref());

    let mut params = ModelParams::default();
    if let Some(max_tokens) = max_tokens {
        params.max_tokens = Some(max_tokens);
    }

    let mut agent = Agent::ask(question)
        .tool(Bash::new())
        .params(params)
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
    if !thinking_on {
        agent = agent.thinking(false);
    }
    for image in cli.images {
        agent = agent.image(image);
    }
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

/// 解析后的命令行输入：问题片段（保持 argv 顺序）与图片路径。
#[derive(Debug, Default, PartialEq, Eq)]
struct CliArgs {
    pieces: Vec<InputPiece>,
    images: Vec<PathBuf>,
}

/// 问题文本的一个片段：普通位置参数，或一个待内联的文本文件。
#[derive(Debug, PartialEq, Eq)]
enum InputPiece {
    Text(String),
    File(PathBuf),
}

/// 最小选项解析。
///
/// - `-i` / `--image <path>`：可重复，收集为图片路径（run 时由 `Agent::image` 读取）。
/// - `-f` / `--file <path>`：可重复，收集为文件片段，渲染问题时读取并内联。
/// - `--`：之后的所有参数（含形如选项的 token）一律作为问题文本。
/// - 其它任何参数（包括 `-h`、`--help`、`--version`、未知的 `--model`）都按旧规则
///   作为普通问题片段，不报错、不解析。
///
/// 仅支持空格分隔的 `-i <path>` 形式；`-i=path`、`-ipath` 连写不识别，会按问题文本处理。
fn parse_args(args: &[String]) -> Result<CliArgs, String> {
    let mut cli = CliArgs::default();
    let mut options_done = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if options_done {
            cli.pieces.push(InputPiece::Text(arg.clone()));
            continue;
        }
        match arg.as_str() {
            "--" => options_done = true,
            "-i" | "--image" => {
                let path = iter
                    .next()
                    .ok_or_else(|| "选项 -i/--image 后缺少图片路径".to_string())?;
                cli.images.push(PathBuf::from(path));
            }
            "-f" | "--file" => {
                let path = iter
                    .next()
                    .ok_or_else(|| "选项 -f/--file 后缺少文本文件路径".to_string())?;
                cli.pieces.push(InputPiece::File(PathBuf::from(path)));
            }
            _ => cli.pieces.push(InputPiece::Text(arg.clone())),
        }
    }
    Ok(cli)
}

/// 把问题片段按 argv 顺序渲染成最终问题文本；文本片段之间用单个空格连接（与旧版 `join(" ")` 一致）。
fn render_question(pieces: &[InputPiece], zh: bool) -> Result<String, FileInputError> {
    let mut rendered = Vec::with_capacity(pieces.len());
    for piece in pieces {
        match piece {
            InputPiece::Text(text) => rendered.push(text.clone()),
            InputPiece::File(path) => rendered.push(inline_file(path, zh)?),
        }
    }
    Ok(rendered.join(" "))
}

/// 文件内联失败：读取 IO 错误或非 UTF-8 文本。
#[derive(Debug)]
enum FileInputError {
    Read { path: PathBuf, source: std::io::Error },
    NotUtf8 { path: PathBuf, source: std::string::FromUtf8Error },
}

/// 读取 UTF-8 文本文件并包上清晰的文件边界标记；超长内容头尾保留截断。
fn inline_file(path: &Path, zh: bool) -> Result<String, FileInputError> {
    let bytes = std::fs::read(path).map_err(|source| FileInputError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    let text = String::from_utf8(bytes).map_err(|source| FileInputError::NotUtf8 {
        path: path.to_path_buf(),
        source,
    })?;
    let content = cap_file_content(&text, zh);
    Ok(format!(
        "[file: {}]\n{content}\n[/file]",
        path.display()
    ))
}

/// 把文件正文限制在 [`TOOL_RESULT_MAX_CHARS`]（25000 字符）以内，超出走内核统一的头尾截断标记。
///
/// 上限按字符（`char`）计数而不是字节；截断标记本身计入上限，保证返回值不越界。
fn cap_file_content(text: &str, zh: bool) -> String {
    let marker = if zh {
        TRUNCATE_MARKER
    } else {
        TRUNCATE_MARKER_EN
    };
    truncate_middle(text, TOOL_RESULT_MAX_CHARS, marker)
}

/// `RATOM_THINKING` 解析：仅 `0` / `false` / `off`（忽略首尾空白与大小写）关闭思考；
/// 未设置、空串或其它任何取值都保持默认开启。
fn thinking_from_env(raw: Option<&str>) -> bool {
    let Some(raw) = raw else {
        return true;
    };
    !matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "off"
    )
}

/// `RATOM_MAX_TOKENS` 解析：仅正整数生效；未设置、空串、`0`、负数、小数、溢出等非法值返回 `None`。
fn max_tokens_from_env(raw: Option<&str>) -> Option<u32> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    raw.parse::<u32>().ok().filter(|n| *n > 0)
}

/// 终端文案按语言二选一；与模型面文案共用 `RATOM_LANG` 开关。
fn pick(zh: bool, zh_text: &'static str, en_text: &'static str) -> &'static str {
    if zh { zh_text } else { en_text }
}

/// 选项解析错误的双语终端提示。
fn parse_error_text(zh: bool, message: &str) -> String {
    if zh {
        format!("错误: {message}\n用法: ratom [-i <图片路径>]... [-f <文本文件路径>]... [问题...]")
    } else {
        format!("Error: {message}\nUsage: ratom [-i <image path>]... [-f <text file path>]... [question...]")
    }
}

/// 文件读取错误的双语终端提示；非 UTF-8 时给出 `-i` 与 `bash cat` 两条替代路径。
fn file_input_error_text(zh: bool, err: &FileInputError) -> String {
    match err {
        FileInputError::Read { path, source } => {
            if zh {
                format!("错误: 无法读取文件 \"{}\"：{source}", path.display())
            } else {
                format!("Error: cannot read file \"{}\": {source}", path.display())
            }
        }
        FileInputError::NotUtf8 { path, source } => {
            if zh {
                format!(
                    "错误: 文件 \"{}\" 不是有效的 UTF-8 文本（{source}）。\n\
                     -f/--file 只接受 UTF-8 文本；图片请改用 -i/--image 传入，\n\
                     其它二进制内容可用 bash cat 查看后把文本粘贴进问题。",
                    path.display()
                )
            } else {
                format!(
                    "Error: \"{}\" is not valid UTF-8 text ({source}).\n\
                     -f/--file accepts UTF-8 text only; use -i/--image for images,\n\
                     or inspect other binary content with bash cat and paste the text into the question.",
                    path.display()
                )
            }
        }
    }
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

    #[test]
    fn parse_legacy_positionals_keep_space_join_order() {
        let args = ["列出", "当前", "目录"].map(String::from);
        let cli = parse_args(&args).unwrap();
        assert_eq!(
            cli.pieces,
            vec![
                InputPiece::Text("列出".into()),
                InputPiece::Text("当前".into()),
                InputPiece::Text("目录".into()),
            ]
        );
        assert!(cli.images.is_empty());
    }

    #[test]
    fn parse_image_and_file_options_are_repeatable_and_ordered() {
        let args = [
            "-i", "a.png", "-f", "b.md", "问一句", "--image", "c.jpg",
        ]
        .map(String::from);
        let cli = parse_args(&args).unwrap();
        assert_eq!(
            cli.images,
            vec![PathBuf::from("a.png"), PathBuf::from("c.jpg")]
        );
        assert_eq!(
            cli.pieces,
            vec![
                InputPiece::File(PathBuf::from("b.md")),
                InputPiece::Text("问一句".into()),
            ]
        );
    }

    #[test]
    fn parse_long_options_accepted() {
        let args = ["--image", "x.png", "--file", "y.txt"].map(String::from);
        let cli = parse_args(&args).unwrap();
        assert_eq!(cli.images, vec![PathBuf::from("x.png")]);
        assert_eq!(cli.pieces, vec![InputPiece::File(PathBuf::from("y.txt"))]);
    }

    #[test]
    fn parse_double_dash_makes_everything_positional() {
        let args = ["--", "-i", "x.png", "--file", "y.txt", "-h"].map(String::from);
        let cli = parse_args(&args).unwrap();
        assert!(cli.images.is_empty());
        assert_eq!(
            cli.pieces,
            vec![
                InputPiece::Text("-i".into()),
                InputPiece::Text("x.png".into()),
                InputPiece::Text("--file".into()),
                InputPiece::Text("y.txt".into()),
                InputPiece::Text("-h".into()),
            ]
        );
    }

    #[test]
    fn parse_unknown_flags_remain_question_text() {
        // 向后兼容：--help / -h / --version / 未知 --model 都不解析。
        let args = ["--help", "-h", "--version", "--model", "qwen"].map(String::from);
        let cli = parse_args(&args).unwrap();
        assert_eq!(
            cli.pieces,
            vec![
                InputPiece::Text("--help".into()),
                InputPiece::Text("-h".into()),
                InputPiece::Text("--version".into()),
                InputPiece::Text("--model".into()),
                InputPiece::Text("qwen".into()),
            ]
        );
    }

    #[test]
    fn parse_missing_option_value_is_error() {
        assert!(parse_args(&["-i".to_string()]).is_err());
        assert!(parse_args(&["--image".to_string()]).is_err());
        assert!(parse_args(&["-f".to_string()]).is_err());
        assert!(parse_args(&["--file".to_string()]).is_err());
    }

    #[test]
    fn thinking_env_only_explicit_false_turns_off() {
        assert!(!thinking_from_env(Some("0")));
        assert!(!thinking_from_env(Some(" false ")));
        assert!(!thinking_from_env(Some("OFF")));
        // 未设置、空串、其它取值全部保持默认开启。
        assert!(thinking_from_env(None));
        assert!(thinking_from_env(Some("")));
        assert!(thinking_from_env(Some("   ")));
        assert!(thinking_from_env(Some("1")));
        assert!(thinking_from_env(Some("true")));
        assert!(thinking_from_env(Some("on")));
        assert!(thinking_from_env(Some("yes")));
        assert!(thinking_from_env(Some("garbage")));
    }

    #[test]
    fn max_tokens_env_accepts_only_positive_integers() {
        assert_eq!(max_tokens_from_env(Some("32")), Some(32));
        assert_eq!(max_tokens_from_env(Some(" 1024 ")), Some(1024));
        assert_eq!(max_tokens_from_env(None), None);
        assert_eq!(max_tokens_from_env(Some("")), None);
        assert_eq!(max_tokens_from_env(Some("   ")), None);
        // 0、负数、小数、溢出、非数字都视为未设置。
        assert_eq!(max_tokens_from_env(Some("0")), None);
        assert_eq!(max_tokens_from_env(Some("-1")), None);
        assert_eq!(max_tokens_from_env(Some("3.0")), None);
        assert_eq!(max_tokens_from_env(Some("abc")), None);
        assert_eq!(
            max_tokens_from_env(Some("99999999999999999999999")),
            None
        );
    }

    #[test]
    fn inline_utf8_file_is_wrapped_with_path() {
        let path = temp_path("inline-ok.md");
        fs::write(&path, "# 标题\n正文").unwrap();
        let block = inline_file(&path, false).unwrap();
        assert!(block.contains("[file:"));
        assert!(block.contains(path.to_string_lossy().as_ref()));
        assert!(block.contains("# 标题\n正文"));
        assert!(block.trim_end().ends_with("[/file]"));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn inline_non_utf8_file_reports_not_utf8() {
        let path = temp_path("inline-bad.bin");
        fs::write(&path, [0xff, 0xfe, 0x00, 0x80]).unwrap();
        let err = inline_file(&path, false).unwrap_err();
        assert!(matches!(err, FileInputError::NotUtf8 { .. }));
        let text = file_input_error_text(false, &err);
        assert!(text.contains("not valid UTF-8"));
        assert!(text.contains("-i/--image"));
        let zh_text = file_input_error_text(true, &err);
        assert!(zh_text.contains("不是有效的 UTF-8"));
        assert!(zh_text.contains("bash cat"));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn inline_missing_file_reports_read_error() {
        let path = temp_path("inline-missing.md");
        let err = inline_file(&path, false).unwrap_err();
        assert!(matches!(err, FileInputError::Read { .. }));
    }

    #[test]
    fn cap_file_content_enforces_25000_char_bound() {
        let long = "abcdefghij".repeat(4000); // 40000 字符
        assert_eq!(long.chars().count(), 40000);
        let capped = cap_file_content(&long, false);
        assert!(
            capped.chars().count() <= TOOL_RESULT_MAX_CHARS,
            "截断后不得超过 {TOOL_RESULT_MAX_CHARS} 字符，实际 {}",
            capped.chars().count()
        );
        assert!(capped.contains("truncated"), "应带英文截断标记: {capped}");

        let zh = cap_file_content(&long, true);
        assert!(zh.contains("已截断"), "应带中文截断标记: {zh}");

        // 未超限原样返回。
        let short = "短文本";
        assert_eq!(cap_file_content(short, false), short);
    }

    #[test]
    fn render_question_joins_text_and_files_in_order() {
        let path = temp_path("render.md");
        fs::write(&path, "文件内容").unwrap();
        let pieces = vec![
            InputPiece::Text("先看".into()),
            InputPiece::File(path.clone()),
            InputPiece::Text("然后总结".into()),
        ];
        let question = render_question(&pieces, false).unwrap();
        assert!(question.starts_with("先看 [file:"));
        assert!(question.contains("文件内容"));
        assert!(question.ends_with("[/file] 然后总结"));
        let _ = fs::remove_file(&path);
    }
}
