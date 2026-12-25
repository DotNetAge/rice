//! `ask_user`：向用户提问（只返回请求，不做 UI）。
//!
//! 对齐 Codex `request_user_input`：一次 1–3 题、每题 2–3 个互斥选项、`header` ≤12 字符；
//! 禁止开放式提问（客户端自动为每题附加自由输入「其他」）。工具永远以
//! `ToolResult::needs_input(ExternalInputRequest::new("ask_user", args, details))` 结束本轮，
//! `details` 携带归一化后的问题列表 `[{id, header, question, options}]`。

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::context::RunCx;
use crate::error::BoxError;
use crate::input::ExternalInputRequest;
use crate::lang::{Lang, en_plural, pick};
use crate::tool::{Tool, ToolResult};

use super::error;

/// 一次最多题数（schema `maxItems` 与实际校验共用）。
const MAX_QUESTIONS: usize = 3;
/// 每题最少选项数。
const MIN_OPTIONS: usize = 2;
/// 每题最多选项数（schema `maxItems` 与实际校验共用）。
const MAX_OPTIONS: usize = 3;
/// `header` 按字符截断的上限。
const HEADER_MAX_CHARS: usize = 12;

const DESC_ZH: &str = "向用户提问，用界面选项收集偏好或决策（本轮到此结束，用户在界面上回答后，宿主带答复重起一次）。\n\n优先只问 1 题，一次调用不超过 3 题；一次运行只调用一次。每题必须给 2–3 个互斥选项，推荐选项放在第一并在 label 末尾加（推荐），不要自带「其他」选项（界面会自动附加自由输入）。同时问多件事用一次调用的多题形式。header 是界面短标签（≤12 字符），description 写清每个选项的影响与取舍。没有选项的开放式问题不允许。";

const DESC_EN: &str = "Ask the user, collecting preferences or decisions through UI options (this turn ends here; the host restarts afterwards with the answer).\n\nPrefer a single question; never more than 3 per call; call at most once per run. Every question needs 2-3 mutually exclusive options: put the recommended one first and append (Recommended) to its label, and do not add your own \"Other\" option (the UI appends free-form input). Ask several things at once by passing multiple questions in one call. header is a short UI label (<=12 chars); description explains the impact and trade-offs of each option. Open-ended questions without options are not allowed.";

fn desc(lang: Lang) -> &'static str {
    pick(lang, DESC_ZH, DESC_EN)
}

/// `ask_user` 工具。
pub struct AskUserTool;

impl AskUserTool {
    /// 创建 `ask_user` 工具（无构造参数，不做 UI）。
    pub fn new() -> Self {
        Self
    }
}

impl Default for AskUserTool {
    fn default() -> Self {
        Self::new()
    }
}

/// 归一化后的选项。
#[derive(Clone, Debug, PartialEq, Eq)]
struct AskOption {
    label: String,
    description: String,
}

/// 归一化后的问题。
#[derive(Clone, Debug, PartialEq, Eq)]
struct AskQuestion {
    id: String,
    header: String,
    question: String,
    options: Vec<AskOption>,
}

/// 归一化并校验原始 `questions` 值。
fn normalize_questions(lang: Lang, raw: &Value) -> Result<Vec<AskQuestion>, String> {
    let Some(arr) = raw.as_array() else {
        return Err(error::invalid_args(
            lang,
            "ask_user",
            pick(
                lang,
                "questions 必须是数组，每项形如 {id?, header, question, options}",
                "questions must be an array of {id?, header, question, options}",
            ),
        ));
    };
    if arr.is_empty() {
        return Err(error::invalid_value(
            lang,
            "ask_user",
            "questions",
            "[]",
            pick(
                lang,
                "至少提供 1 题（一次最多 3 题）",
                "provide at least 1 question (at most 3 per call)",
            ),
        ));
    }
    if arr.len() > MAX_QUESTIONS {
        return Err(error::invalid_value(
            lang,
            "ask_user",
            "questions",
            &got_items(lang, arr.len()),
            &match lang {
                Lang::Zh => format!("一次最多问 {MAX_QUESTIONS} 题；把问题合并或拆到后续调用"),
                Lang::En => format!(
                    "ask at most {MAX_QUESTIONS} questions per call; merge them or split across calls"
                ),
            },
        ));
    }

    let mut out = Vec::with_capacity(arr.len());
    let mut seen_ids: Vec<String> = Vec::new();
    for (idx, item) in arr.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            return Err(error::invalid_value(
                lang,
                "ask_user",
                &format!("questions[{idx}]"),
                &format!("{item}"),
                pick(
                    lang,
                    "每题必须是对象，形如 {id?, header, question, options}",
                    "each question must be an object shaped {id?, header, question, options}",
                ),
            ));
        };

        let header_raw = obj
            .get("header")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let header = truncate_chars(header_raw, HEADER_MAX_CHARS);

        let question = obj
            .get("question")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if question.is_empty() {
            return Err(error::invalid_value(
                lang,
                "ask_user",
                &format!("questions[{idx}].question"),
                "\"\"",
                pick(
                    lang,
                    "题面不能为空；用一句清楚的问题描述要确认什么",
                    "the question text must not be empty; state in one clear sentence what needs confirming",
                ),
            ));
        }
        if header.is_empty() {
            return Err(error::invalid_value(
                lang,
                "ask_user",
                &format!("questions[{idx}].header"),
                "\"\"",
                pick(
                    lang,
                    "每题必须给一个非空的 UI 短标签 header（≤12 字符）",
                    "each question needs a non-empty short UI label `header` (≤12 characters)",
                ),
            ));
        }

        let Some(options_raw) = obj.get("options").and_then(Value::as_array) else {
            return Err(error::invalid_value(
                lang,
                "ask_user",
                &format!("questions[{idx}].options"),
                pick(lang, "缺失或不是数组", "missing or not an array"),
                pick(
                    lang,
                    "每题至少给 2 个互斥选项，每项为 {label, description} 或纯字符串",
                    "give at least 2 mutually exclusive options, each {label, description} or a plain string",
                ),
            ));
        };
        if options_raw.len() < MIN_OPTIONS {
            return Err(error::invalid_value(
                lang,
                "ask_user",
                &format!("questions[{idx}].options"),
                &got_items(lang, options_raw.len()),
                pick(
                    lang,
                    "不允许开放式提问，每题至少给 2 个互斥选项（界面选项下方自带其他补充）",
                    "open-ended questions are not allowed; give at least 2 mutually exclusive options (the UI offers a free-form field below)",
                ),
            ));
        }
        if options_raw.len() > MAX_OPTIONS {
            return Err(error::invalid_value(
                lang,
                "ask_user",
                &format!("questions[{idx}].options"),
                &got_items(lang, options_raw.len()),
                &match lang {
                    Lang::Zh => format!("每题最多 {MAX_OPTIONS} 个互斥选项；把相近选项合并"),
                    Lang::En => format!(
                        "at most {MAX_OPTIONS} mutually exclusive options per question; merge similar ones"
                    ),
                },
            ));
        }
        let mut options = Vec::with_capacity(options_raw.len());
        for (oi, opt) in options_raw.iter().enumerate() {
            let parsed = match opt {
                Value::String(s) => {
                    if s.trim().is_empty() {
                        return Err(error::invalid_value(
                            lang,
                            "ask_user",
                            &format!("questions[{idx}].options[{oi}]"),
                            &format!("{opt}"),
                            pick(
                                lang,
                                "选项不能为空；给出明确可选的 label",
                                "an option must not be empty; give a clear selectable label",
                            ),
                        ));
                    }
                    AskOption {
                        label: s.trim().to_string(),
                        description: String::new(),
                    }
                }
                Value::Object(o) => {
                    let label = o
                        .get("label")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    if label.is_empty() {
                        return Err(error::invalid_value(
                            lang,
                            "ask_user",
                            &format!("questions[{idx}].options[{oi}].label"),
                            "\"\"",
                            pick(
                                lang,
                                "每个选项必须有非空的 label",
                                "every option needs a non-empty label",
                            ),
                        ));
                    }
                    AskOption {
                        label,
                        description: o
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .trim()
                            .to_string(),
                    }
                }
                other => {
                    return Err(error::invalid_value(
                        lang,
                        "ask_user",
                        &format!("questions[{idx}].options[{oi}]"),
                        &format!("{other}"),
                        pick(
                            lang,
                            "选项必须是字符串或 {label, description} 对象",
                            "an option must be a string or a {label, description} object",
                        ),
                    ));
                }
            };
            options.push(parsed);
        }

        // id：缺省补 q{idx+1}，重复依次加 _2 / _3 后缀
        let base_id = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("q{}", idx + 1));
        let mut id = base_id.clone();
        let mut suffix = 1usize;
        while seen_ids.contains(&id) {
            suffix += 1;
            id = format!("{base_id}_{suffix}");
        }
        seen_ids.push(id.clone());

        out.push(AskQuestion {
            id,
            header,
            question,
            options,
        });
    }
    Ok(out)
}

/// 「N 项」计数短语。
fn got_items(lang: Lang, n: usize) -> String {
    match lang {
        Lang::Zh => format!("{n} 项"),
        Lang::En => format!("{n} {}", en_plural(n, "item", "items")),
    }
}

/// 按字符（非字节）截断，UTF-8 边界安全；超长不报错。
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

fn questions_to_json(questions: &[AskQuestion]) -> Value {
    Value::Array(
        questions
            .iter()
            .map(|q| {
                json!({
                    "id": q.id,
                    "header": q.header,
                    "question": q.question,
                    "options": q.options.iter().map(|o| json!({
                        "label": o.label,
                        "description": o.description,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

#[async_trait]
impl Tool for AskUserTool {
    fn name(&self) -> &str {
        "ask_user"
    }

    fn description(&self, lang: Lang) -> &str {
        desc(lang)
    }

    fn parameters(&self, lang: Lang) -> Value {
        json!({
            "type": "object",
            "properties": {
                "questions": {
                    "type": "array",
                    "description": pick(lang, "要问用户的问题列表（1–3 题）", "Questions to ask the user (1-3)"),
                    "minItems": 1,
                    "maxItems": MAX_QUESTIONS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": {"type": "string", "description": pick(lang, "snake_case 稳定标识（可选，缺省自动补 q1…）", "Stable snake_case id (optional; defaults to q1, q2, ...)"),},
                            "header": {"type": "string", "description": pick(lang, "界面短标签（≤12 字符）", "Short UI label (<=12 chars)"),},
                            "question": {"type": "string", "description": pick(lang, "单句问题", "The question, one sentence"),},
                            "options": {
                                "type": "array",
                                "description": pick(lang, "2–3 个互斥选项；每项为 {label, description} 或字符串", "2-3 mutually exclusive options; each is {label, description} or a string"),
                                "minItems": MIN_OPTIONS,
                                "maxItems": MAX_OPTIONS,
                                "items": {
                                    "oneOf": [
                                        {
                                            "type": "object",
                                            "properties": {
                                                "label": {"type": "string"},
                                                "description": {"type": "string"}
                                            },
                                            "required": ["label"]
                                        },
                                        {"type": "string"}
                                    ]
                                }
                            }
                        },
                        "required": ["header", "question", "options"]
                    }
                }
            },
            "required": ["questions"]
        })
    }

    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
        if cx.is_cancelled() {
            return Err(error::cancelled(cx.lang(), "ask_user").into());
        }
        let args =
            super::args::normalize_args("ask_user", cx.lang(), &self.parameters(cx.lang()), &args)?;
        let raw_questions = match args.get("questions") {
            Some(v) => v,
            None => return Err(error::missing_param(cx.lang(), "ask_user", "questions").into()),
        };
        let questions = normalize_questions(cx.lang(), raw_questions)?;
        let details = json!({
            "questions": questions_to_json(&questions),
        });
        Ok(ToolResult::needs_input(ExternalInputRequest::new(
            "ask_user", args, details,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::error::is_guided;
    use crate::tools::test_support::{cx, cx_cancel};

    fn suspended_details(out: ToolResult) -> (ExternalInputRequest, Value) {
        let req = out.request.expect("ask_user 必须要求外部输入");
        assert_eq!(req.tool_name, "ask_user");
        let details = req.details.clone();
        (req, details)
    }

    #[test]
    fn schema_limits_share_constants() {
        let tool = AskUserTool::new();
        assert_eq!(tool.name(), "ask_user");
        assert!(tool.description(Lang::Zh).chars().count() <= 1200);
        let schema = tool.parameters(Lang::Zh);
        assert_eq!(schema["required"][0], "questions");
        assert_eq!(schema["properties"]["questions"]["maxItems"], MAX_QUESTIONS);
        let opt = &schema["properties"]["questions"]["items"]["properties"]["options"];
        assert_eq!(opt["minItems"], MIN_OPTIONS);
        assert_eq!(opt["maxItems"], MAX_OPTIONS);
        assert!(!tool.supports_parallel(), "ask_user 会结束本轮，必须串行");
    }

    #[tokio::test]
    async fn normalizes_ids_headers_and_string_options() {
        let out = AskUserTool::new()
            .execute(
                &cx(),
                json!({
                    "questions": [
                        {"header": "方案选择", "question": "选哪个？", "options": ["方案 A", "方案 B"]},
                        {"id": "q1", "header": "这是一段特别长的中文标签超过十二个字", "question": "再问？",
                         "options": [{"label": "是", "description": "继续"}, {"label": "否"}]},
                        {"id": "q1", "header": "重复", "question": "第三题", "options": ["x", "y"]}
                    ]
                }),
            )
            .await
            .unwrap();
        let (req, details) = suspended_details(out);
        // 原始参数原样带回
        assert_eq!(req.arguments["questions"][0]["question"], "选哪个？");
        let qs = details["questions"].as_array().unwrap();
        assert_eq!(qs.len(), 3);

        // 缺省 id 补 q1；选项字符串归一化为 {label, description:""}
        assert_eq!(qs[0]["id"], "q1");
        assert_eq!(qs[0]["header"], "方案选择");
        assert_eq!(qs[0]["options"][0]["label"], "方案 A");
        assert_eq!(qs[0]["options"][0]["description"], "");
        assert_eq!(qs[0]["options"][1]["label"], "方案 B");

        // 重复 id 加 _2；header 按字符截断到 12（含多字节中文）
        assert_eq!(qs[1]["id"], "q1_2");
        assert_eq!(qs[1]["header"].as_str().unwrap().chars().count(), 12);
        assert_eq!(qs[1]["header"], "这是一段特别长的中文标签");
        assert_eq!(qs[1]["options"][0]["description"], "继续");
        assert_eq!(qs[1]["options"][1]["description"], "");

        // 第三个重复再加 _3
        assert_eq!(qs[2]["id"], "q1_3");
    }

    #[tokio::test]
    async fn rejects_open_ended_and_out_of_range() {
        let tool = AskUserTool::new();
        let cases = [
            (json!({}), "缺少参数 \"questions\""),
            (json!({"questions": []}), "至少提供 1 题"),
            (
                json!({"questions": [
                    {"header": "a", "question": "q", "options": ["x", "y"]},
                    {"header": "a", "question": "q", "options": ["x", "y"]},
                    {"header": "a", "question": "q", "options": ["x", "y"]},
                    {"header": "a", "question": "q", "options": ["x", "y"]}
                ]}),
                "最多问 3 题",
            ),
            (
                json!({"questions": [{"header": "a", "question": "q", "options": ["x"]}]}),
                "不允许开放式提问",
            ),
            (
                json!({"questions": [{"header": "a", "question": "q", "options": ["x", "y", "z", "w"]}]}),
                "最多 3 个互斥选项",
            ),
            (
                json!({"questions": [{"header": "a", "question": "", "options": ["x", "y"]}]}),
                "题面不能为空",
            ),
            (
                json!({"questions": [{"header": "", "question": "q", "options": ["x", "y"]}]}),
                "非空的 UI 短标签 header",
            ),
            (
                json!({"questions": [{"header": "a", "question": "q", "options": [{"label": ""}, "y"]}]}),
                "非空的 label",
            ),
            (json!({"questions": "nope"}), "questions 必须是数组"),
        ];
        for (args, expected) in cases {
            let err = tool.execute(&cx(), args).await.unwrap_err().to_string();
            assert!(err.contains(expected), "期望含「{expected}」，得到 {err}");
            assert!(is_guided(&err), "必须带下一步: {err}");
        }
    }

    #[tokio::test]
    async fn cancelled_returns_guided_cancelled() {
        let cancel = crate::context::Cancel::new();
        cancel.cancel();
        let err = AskUserTool::new()
            .execute(
                &cx_cancel(cancel),
                json!({"questions": [{"header": "a", "question": "q", "options": ["x", "y"]}]}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("取消信号"), "得到 {err}");
    }

    #[tokio::test]
    async fn accepts_six_key_styles_in_nested_objects_and_guides_unknown_param() {
        let tool = AskUserTool::new();
        let out = tool
            .execute(
                &cx(),
                json!({"Questions": [{
                    "Header": "选择",
                    "Question": "走哪条？",
                    "Options": [{"Label": "A", "Description": "d"}, "B"]
                }]}),
            )
            .await
            .unwrap();
        let details = out.request.unwrap().details;
        assert_eq!(details["questions"][0]["header"], "选择");
        assert_eq!(details["questions"][0]["options"][0]["label"], "A");
        assert_eq!(details["questions"][0]["options"][1]["label"], "B");

        let err = tool
            .execute(&cx(), json!({"Questons": []}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("questions") && err.contains("下一步我应该"),
            "{err}"
        );
    }
}
