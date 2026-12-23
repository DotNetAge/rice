//! 内置工具（仅 native 目标）。

#[cfg(not(target_arch = "wasm32"))]
mod bash;

#[cfg(not(target_arch = "wasm32"))]
pub use bash::{BASH_OUTPUT_LIMIT, Bash, DEFAULT_BASH_TIMEOUT};
