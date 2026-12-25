//! 内置工具与工具基础设施。
//!
//! - 跨平台、无条件编译：`error`（柔性异常处理模板）、`args`（参数名全层级归一化与柔性引导）、
//!   `hash`（FNV-1a）、`path`（路径规范化与黑名单）、`state`（宿主注入契约 trait）；`bash` 仅 native。
//! - `tools` feature 开启：`limits`（硬上限）、`memory`（内存状态实现）、`file`（六个文件工具，
//!   native-only）、`toolkit`（注册 + 注入一体，native-only）。

#[cfg(not(target_arch = "wasm32"))]
mod bash;

pub mod args;
pub mod error;
pub mod hash;
pub mod path;
pub mod state;

#[cfg(feature = "tools")]
pub mod limits;
#[cfg(feature = "tools")]
pub mod memory;
#[cfg(feature = "tools")]
pub mod task;

#[cfg(all(feature = "tools", not(target_arch = "wasm32")))]
pub mod ask_user;
#[cfg(all(feature = "tools", not(target_arch = "wasm32")))]
pub mod file;
#[cfg(all(feature = "tools", not(target_arch = "wasm32")))]
pub mod toolkit;

#[cfg(all(feature = "tools", not(target_arch = "wasm32")))]
pub use ask_user::AskUserTool;
#[cfg(not(target_arch = "wasm32"))]
pub use bash::{BASH_MAX_TIMEOUT, BASH_OUTPUT_LIMIT, Bash, DEFAULT_BASH_TIMEOUT};
#[cfg(all(feature = "tools", not(target_arch = "wasm32")))]
pub use file::{EditTool, GlobTool, GrepTool, LsTool, ReadTool, WriteTool};
#[cfg(feature = "tools")]
pub use limits::FileLimits;
#[cfg(feature = "tools")]
pub use memory::MemoryFileState;
#[cfg(feature = "tools")]
pub use task::{TaskListTool, TaskWriteTool};
#[cfg(all(feature = "tools", not(target_arch = "wasm32")))]
pub use toolkit::{Preset, Toolkit};

#[cfg(all(test, feature = "tools", not(target_arch = "wasm32")))]
pub(crate) mod test_support {
    use std::path::PathBuf;

    use crate::context::{Cancel, Extensions, RunCx};
    use crate::lang::Lang;
    use crate::runtime::RunId;

    pub(crate) fn cx() -> RunCx {
        RunCx::new(
            Cancel::new(),
            Extensions::new(),
            RunId::from("rt-test"),
            Lang::Zh,
        )
    }

    /// 英文 pack 的上下文：用于断言英文侧文案（含单复数）。
    pub(crate) fn cx_en() -> RunCx {
        RunCx::new(
            Cancel::new(),
            Extensions::new(),
            RunId::from("rt-test"),
            Lang::En,
        )
    }

    pub(crate) fn cx_cancel(cancel: Cancel) -> RunCx {
        RunCx::new(cancel, Extensions::new(), RunId::from("rt-test"), Lang::Zh)
    }

    pub(crate) fn cx_with(values: Extensions) -> RunCx {
        RunCx::new(Cancel::new(), values, RunId::from("rt-test"), Lang::Zh)
    }

    /// 建一个干净的临时目录（同进程内按 tag 区分，重复调用先清空）。
    pub(crate) fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ratom-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
