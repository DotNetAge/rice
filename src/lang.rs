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

/// 英文单复数：`n` 为 1 取 `one`，否则取 `many`。
///
/// 只给英文 pack 用——中文不区分单复数，也就没有对应问题。加它是为了让
/// `[1 entries]`、`1 occurrence(s)` 这类句子不出现在模型上下文里。
pub(crate) fn en_plural<T>(n: T, one: &'static str, many: &'static str) -> &'static str
where
    T: PartialEq + From<u8> + Copy,
{
    if n == T::from(1) { one } else { many }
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
    fn en_plural_picks_singular_for_one() {
        assert_eq!(en_plural(1usize, "entry", "entries"), "entry");
        assert_eq!(en_plural(0usize, "entry", "entries"), "entries");
        assert_eq!(en_plural(2u64, "byte", "bytes"), "bytes");
    }

    #[test]
    fn pick_follows_lang() {
        assert_eq!(pick(Lang::En, "中文", "English"), "English");
        assert_eq!(pick(Lang::Zh, "中文", "English"), "中文");
    }
}
