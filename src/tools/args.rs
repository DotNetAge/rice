//! 参数名全命名法兼容：全层级归一化 + 柔性引导（跨平台，不随 `tools` feature 门控）。
//!
//! 模型输出 JSON 参数时经常在大小写与分隔符上漂移。本模块把输入对象（顶层、
//! 嵌套对象、数组内对象）的键统一到 canonical snake_case，再交给工具的常规解析；
//! 未知键不静默丢弃，而是经 [`crate::tools::error::unknown_param`] 给出最接近的
//! 合法参数名与下一步引导。归一化只作用于工具入口的解析副本，不改写上下文。

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::lang::Lang;

use super::error;

/// 把键归一化为 canonical snake_case。
///
/// 兼容 `PascalCase`、`camelCase`、`snake_case`、`kebab-case`、全小写、全大写。
/// 非 ASCII 键原样保留。
pub fn normalize_key(key: &str) -> String {
    if !key.is_ascii() {
        return key.to_string();
    }
    let chars: Vec<char> = key.chars().collect();
    let mut parts: Vec<String> = Vec::new();
    let mut start = 0usize;
    for i in 0..chars.len() {
        let cur = chars[i];
        if !cur.is_ascii_alphanumeric() {
            if i > start {
                parts.push(chars[start..i].iter().collect());
            }
            start = i + 1;
            continue;
        }
        if i > start && cur.is_ascii_uppercase() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|c| c.is_ascii_lowercase());
            if prev.is_ascii_lowercase() || prev.is_ascii_digit() {
                // file_path / filePath / FilePath 的边界
                parts.push(chars[start..i].iter().collect());
                start = i;
            } else if prev.is_ascii_uppercase() && next_lower {
                // 连续大写块后跟小写：HTTPServer → HTTP / Server（切在大写块末尾）
                parts.push(chars[start..i].iter().collect());
                start = i;
            }
        }
    }
    if start < chars.len() {
        parts.push(chars[start..].iter().collect());
    }
    parts
        .into_iter()
        .map(|p| p.to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("_")
}

/// 归一化参数键并按 schema 校验未知键与重复键。
///
/// 成功时返回键已归一化的 JSON 副本；失败时返回 [`tools::error`](super::error) 三段式引导。
pub fn normalize_args(
    tool: &str,
    lang: Lang,
    schema: &Value,
    args: &Value,
) -> Result<Value, String> {
    normalize_with(tool, lang, schema, args, &[])
}

/// 同 [`normalize_args`]，额外接受已声明的语义别名（如 `("path", "file_path")`）。
pub fn normalize_args_with_aliases(
    tool: &str,
    lang: Lang,
    schema: &Value,
    args: &Value,
    aliases: &[(&str, &str)],
) -> Result<Value, String> {
    normalize_with(tool, lang, schema, args, aliases)
}

fn normalize_with(
    tool: &str,
    lang: Lang,
    schema: &Value,
    args: &Value,
    aliases: &[(&str, &str)],
) -> Result<Value, String> {
    if !matches!(args, Value::Object(_)) {
        return Ok(args.clone());
    }
    normalize_rec(tool, lang, schema, args, aliases)
}

struct Allowed<'a> {
    /// canonical 名 -> 该属性在 schema 中的定义。
    props: Vec<(String, &'a Value)>,
    /// compact（去下划线小写）-> canonical 名；含显式别名。
    compact: HashMap<String, String>,
}

impl<'a> Allowed<'a> {
    fn new(schema: &'a Value, aliases: &[(&str, &str)]) -> Self {
        let mut props: Vec<(String, &'a Value)> = Vec::new();
        collect_properties(schema, &mut props);
        let mut compact = HashMap::new();
        for (name, _) in &props {
            compact.insert(compact_key(name), name.clone());
        }
        for (alias, canonical) in aliases {
            let canon = normalize_key(canonical);
            if !props.iter().any(|(n, _)| n == &canon) {
                continue;
            }
            compact.insert(compact_key(alias), canon);
        }
        Self { props, compact }
    }

    fn resolve(&self, orig: &str) -> Option<&str> {
        let norm = normalize_key(orig);
        if let Some((canon, _)) = self.props.iter().find(|(n, _)| n == &norm) {
            return Some(canon.as_str());
        }
        self.compact.get(&compact_key(&norm)).map(String::as_str)
    }

    fn prop_schema(&self, canonical: &str) -> Option<&'a Value> {
        self.props
            .iter()
            .find(|(n, _)| n == canonical)
            .map(|(_, s)| *s)
    }
}

fn collect_properties<'a>(schema: &'a Value, out: &mut Vec<(String, &'a Value)>) {
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        for (name, def) in props {
            let canon = normalize_key(name);
            if !out.iter().any(|(n, _)| n == &canon) {
                out.push((canon, def));
            }
        }
    }
    if let Some(branches) = schema.get("oneOf").and_then(Value::as_array) {
        for branch in branches {
            collect_properties(branch, out);
        }
    }
}

fn compact_key(s: &str) -> String {
    normalize_key(s).replace('_', "")
}

fn normalize_rec(
    tool: &str,
    lang: Lang,
    schema: &Value,
    val: &Value,
    aliases: &[(&str, &str)],
) -> Result<Value, String> {
    match val {
        Value::Object(map) => {
            let allowed = Allowed::new(schema, aliases);
            let mut matched: Vec<(String, String, &Value)> = Vec::new();
            for (orig, v) in map {
                match allowed.resolve(orig) {
                    Some(canon) => matched.push((canon.to_string(), orig.clone(), v)),
                    None => {
                        let suggestions = suggestions(orig, &allowed.props);
                        return Err(error::unknown_param(lang, tool, orig, &suggestions));
                    }
                }
            }
            let mut out = Map::new();
            for (canon, _orig, v) in &matched {
                let siblings: Vec<&String> = matched
                    .iter()
                    .filter(|(c, _, _)| c == canon)
                    .map(|(_, o, _)| o)
                    .collect();
                if siblings.len() > 1 {
                    // 精确等于 canonical 名的键优先；否则保留输入顺序第一个。
                    let kept = siblings
                        .iter()
                        .find(|o| o.as_str() == canon.as_str())
                        .unwrap_or(&siblings[0]);
                    let ignored = siblings.iter().find(|o| *o != kept).unwrap();
                    return Err(error::duplicate_param(lang, tool, canon, kept, ignored));
                }
                let prop_schema = allowed.prop_schema(canon).unwrap_or(&Value::Null);
                let normalized = normalize_rec(tool, lang, prop_schema, v, &[])?;
                out.insert(canon.clone(), normalized);
            }
            Ok(Value::Object(out))
        }
        Value::Array(items) => {
            let item_schema = schema.get("items").unwrap_or(&Value::Null);
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(normalize_rec(tool, lang, item_schema, item, &[])?);
            }
            Ok(Value::Array(out))
        }
        _ => Ok(val.clone()),
    }
}

fn suggestions(orig: &str, props: &[(String, &Value)]) -> Vec<String> {
    let needle = compact_key(orig);
    let mut scored: Vec<(usize, &str)> = Vec::new();
    for (canon, _) in props {
        let hay = compact_key(canon);
        let dist = error::edit_distance(&needle, &hay);
        let threshold = (needle.chars().count() / 3).max(2);
        let similar = dist <= threshold
            || (!needle.is_empty() && (hay.contains(&needle) || needle.contains(&hay)));
        if similar {
            scored.push((dist, canon.as_str()));
        }
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(b.1)));
    let mut out: Vec<String> = scored
        .into_iter()
        .take(3)
        .map(|(_, s)| s.to_string())
        .collect();
    if out.is_empty() {
        out = props.iter().take(8).map(|(n, _)| n.clone()).collect();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {"type": "string"},
                "context_before": {"type": "integer"},
                "tasks": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "active_form": {"type": "string"},
                            "content": {"type": "string"}
                        }
                    }
                }
            }
        })
    }

    #[test]
    fn normalizes_six_styles() {
        for key in [
            "FilePath",
            "filePath",
            "file_path",
            "file-path",
            "filepath",
            "FILEPATH",
            "FILE_PATH",
        ] {
            assert_eq!(
                normalize_args("read", Lang::Zh, &schema(), &json!({key: "a.txt"})).unwrap(),
                json!({"file_path": "a.txt"}),
                "key={key}"
            );
        }
        assert_eq!(normalize_key("HTTPServer"), "http_server");
        assert_eq!(normalize_key("contextBefore"), "context_before");
        assert_eq!(normalize_key("中文键"), "中文键");
    }

    #[test]
    fn normalizes_nested_objects_and_arrays() {
        let input = json!({
            "Tasks": [{
                "ActiveForm": "doing",
                "Content": "step 1"
            }]
        });
        let out = normalize_args("task_write", Lang::Zh, &schema(), &input).unwrap();
        assert_eq!(out["tasks"][0]["active_form"], "doing");
        assert_eq!(out["tasks"][0]["content"], "step 1");
    }

    #[test]
    fn nested_unknown_key_is_guided() {
        let err = normalize_args(
            "task_write",
            Lang::Zh,
            &schema(),
            &json!({"tasks": [{"Content": "x", "ActiveFormm": "y"}]}),
        )
        .unwrap_err();
        assert!(err.contains("下一步我应该"), "{err}");
        assert!(err.contains("active_form"), "{err}");
    }

    #[test]
    fn unknown_key_suggests_closest_and_lists_all_when_far() {
        let err =
            normalize_args("read", Lang::Zh, &schema(), &json!({"file_pat": "a.txt"})).unwrap_err();
        assert!(err.contains("file_path"), "{err}");
        assert!(err.contains("下一步我应该"), "{err}");
        let far = normalize_args("read", Lang::Zh, &schema(), &json!({"zzzz": 1})).unwrap_err();
        assert!(far.contains("file_path"), "{far}");
        assert!(far.contains("下一步我应该"), "{far}");
    }

    #[test]
    fn exact_match_wins_over_normalized_and_duplicate_is_guided() {
        let err = normalize_args(
            "read",
            Lang::Zh,
            &schema(),
            &json!({"filePath": "alias.txt", "file_path": "exact.txt"}),
        )
        .unwrap_err();
        assert!(err.contains("下一步我应该"), "{err}");
        assert!(err.contains("file_path"), "{err}");
    }

    #[test]
    fn aliases_are_accepted_when_declared() {
        let out = normalize_args_with_aliases(
            "read",
            Lang::Zh,
            &schema(),
            &json!({"path": "a.txt"}),
            &[("path", "file_path")],
        )
        .unwrap();
        assert_eq!(out, json!({"file_path": "a.txt"}));
    }

    #[test]
    fn one_of_properties_are_allowed() {
        let s = json!({
            "type": "object",
            "properties": {
                "options": {
                    "type": "array",
                    "items": {
                        "oneOf": [
                            {"type": "string"},
                            {"type": "object", "properties": {"LABEL": {"type": "string"}}}
                        ]
                    }
                }
            }
        });
        let out = normalize_args(
            "ask_user",
            Lang::Zh,
            &s,
            &json!({"Options": [{"Label": "A"}, "B"]}),
        )
        .unwrap();
        assert_eq!(out, json!({"options": [{"label": "A"}, "B"]}));
    }
}
