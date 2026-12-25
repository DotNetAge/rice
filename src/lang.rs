//! 模型面文案的语言：工具描述、参数 schema、错误回执用哪一套文字。
//!
//! 只有两种语言：英文（默认）与简体中文。哪种模型配哪种语言属于应用端的
//! 知识，库不推断，只提供两套确定的文字与一个开关。

/// 模型面文案的语言。
///
/// 默认 `En`。宿主知道自己在跑中文模型时，构造 `Agent` 时调一次
/// [`Agent::use_zh`](crate::Agent::use_zh) 切成 [`Lang::Zh`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lang {
    /// 英文。
    #[default]
    En,
    /// 简体中文。
    Zh,
}

impl Lang {
    /// 是否为中文。
    #[must_use]
    pub fn is_zh(self) -> bool {
        matches!(self, Lang::Zh)
    }
}

/// 按语言二选一。`zh` 在前，因为它是既有文案，对照时不必换位置。
///
/// 字面量与运行期拼出的 `String`（取其引用）都可传入。
pub(crate) fn pick<'a>(lang: Lang, zh: &'a str, en: &'a str) -> &'a str {
    match lang {
        Lang::Zh => zh,
        Lang::En => en,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_english() {
        assert_eq!(Lang::default(), Lang::En);
        assert!(!Lang::default().is_zh());
    }

    #[test]
    fn pick_follows_lang() {
        assert_eq!(pick(Lang::En, "中文", "English"), "English");
        assert_eq!(pick(Lang::Zh, "中文", "English"), "中文");
    }
}
