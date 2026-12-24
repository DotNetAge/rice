//! 硬上限集中定义：所有数字常量与 `FileLimits` 默认值。
//!
//! 回执里的「上限 N」一律从配置取值，不写死字面量；内置工具字符预算统一低于内核
//! `TOOL_RESULT_MAX_CHARS`（25000），保证工具自己的分页/截断指引先于内核截断触发。

use std::time::Duration;

/// `read` 文本预读上限（字节）。
pub const MAX_READ_BYTES: usize = 256 * 1024;
/// `read` 图片预读上限（字节），独立于文本上限。
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// `read` 单次输出字符上限。
pub const MAX_READ_CHARS: usize = 20000;
/// `read` 默认行数上限。
pub const DEFAULT_READ_LINES: usize = 500;
/// 读图压缩后的最长边（像素）。
pub const IMAGE_MAX_EDGE: u32 = 512;
/// `grep` 单次输出字符上限。
pub const MAX_GREP_CHARS: usize = 20000;
/// `ls` / `glob` 单次输出字符上限。
pub const MAX_LIST_CHARS: usize = 20000;
/// `grep` 单文件跳过阈值（字节）。
pub const MAX_SKIP_FILE_BYTES: u64 = 1024 * 1024;
/// `grep` / `glob` 搜索超时。
pub const SEARCH_TIMEOUT: Duration = Duration::from_secs(30);
/// `grep` 默认 `head_limit`。
pub const GREP_DEFAULT_HEAD_LIMIT: usize = 100;
/// `glob` 默认 `head_limit`。
pub const GLOB_DEFAULT_HEAD_LIMIT: usize = 200;
/// 读前写状态表条目上限；超限整表清空。
pub const STALE_STATE_MAX: usize = 256;
/// `edit` 回执内联 diff 的字节上限。
pub const DIFF_INLINE_MAX: usize = 64 * 1024;

/// 读图 JPEG 质量分档：按原文件大小（<1 MiB / 1–5 MiB / >5 MiB）。
pub fn image_jpeg_quality(original_bytes: u64) -> u8 {
    if original_bytes < 1024 * 1024 {
        90
    } else if original_bytes <= 5 * 1024 * 1024 {
        85
    } else {
        70
    }
}

/// 文件类工具的可配置上限；每个工具可 `with_limits` 覆盖，缺省取上表常量。
#[derive(Clone, Debug)]
pub struct FileLimits {
    /// `read` 文本预读上限（字节）。
    pub max_read_bytes: usize,
    /// `read` 图片预读上限（字节）。
    pub max_image_bytes: usize,
    /// `read` 单次输出字符上限。
    pub max_read_chars: usize,
    /// `read` 默认行数上限。
    pub default_read_lines: usize,
    /// `limit` 缺省时是否按文件总行数动态取默认行数（`min(500, total/20 + 50)`）。
    pub dynamic_default_lines: bool,
    /// 是否开启图片读取（默认 false）。
    pub image_reading: bool,
    /// `grep` 单次输出字符上限。
    pub max_grep_chars: usize,
    /// `ls` / `glob` 单次输出字符上限。
    pub max_list_chars: usize,
    /// `grep` 单文件跳过阈值（字节）。
    pub max_skip_file_bytes: u64,
    /// `grep` / `glob` 搜索超时。
    pub search_timeout: Duration,
    /// `grep` 默认 `head_limit`。
    pub grep_default_head_limit: usize,
    /// `glob` 默认 `head_limit`。
    pub glob_default_head_limit: usize,
    /// `edit` 回执内联 diff 的字节上限。
    pub diff_inline_max: usize,
}

impl Default for FileLimits {
    fn default() -> Self {
        Self {
            max_read_bytes: MAX_READ_BYTES,
            max_image_bytes: MAX_IMAGE_BYTES,
            max_read_chars: MAX_READ_CHARS,
            default_read_lines: DEFAULT_READ_LINES,
            dynamic_default_lines: false,
            image_reading: false,
            max_grep_chars: MAX_GREP_CHARS,
            max_list_chars: MAX_LIST_CHARS,
            max_skip_file_bytes: MAX_SKIP_FILE_BYTES,
            search_timeout: SEARCH_TIMEOUT,
            grep_default_head_limit: GREP_DEFAULT_HEAD_LIMIT,
            glob_default_head_limit: GLOB_DEFAULT_HEAD_LIMIT,
            diff_inline_max: DIFF_INLINE_MAX,
        }
    }
}

impl FileLimits {
    /// 开启/关闭图片读取的快捷写法。
    #[must_use]
    pub fn with_image_reading(mut self, on: bool) -> Self {
        self.image_reading = on;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::TOOL_RESULT_MAX_CHARS;

    #[test]
    fn builtin_char_budgets_stay_below_kernel_cap() {
        for (name, budget) in [
            ("MAX_READ_CHARS", MAX_READ_CHARS),
            ("MAX_GREP_CHARS", MAX_GREP_CHARS),
            ("MAX_LIST_CHARS", MAX_LIST_CHARS),
        ] {
            assert!(
                budget < TOOL_RESULT_MAX_CHARS,
                "{name}={budget} 必须低于内核硬上限 {TOOL_RESULT_MAX_CHARS}"
            );
        }
        let limits = FileLimits::default();
        assert!(limits.max_read_chars < TOOL_RESULT_MAX_CHARS);
        assert!(limits.max_grep_chars < TOOL_RESULT_MAX_CHARS);
        assert!(limits.max_list_chars < TOOL_RESULT_MAX_CHARS);
    }

    #[test]
    fn jpeg_quality_tiers() {
        assert_eq!(image_jpeg_quality(100), 90);
        assert_eq!(image_jpeg_quality(1024 * 1024), 85);
        assert_eq!(image_jpeg_quality(3 * 1024 * 1024), 85);
        assert_eq!(image_jpeg_quality(6 * 1024 * 1024), 70);
    }
}
