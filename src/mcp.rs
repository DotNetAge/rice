//! MCP 配置的发现与解析，以及供生态包接入的扩展点。
//!
//! 内核只读 `mcpServers` 清单（`.agents/mcp.json` → `~/.agents/mcp.json`，项目覆盖用户），
//! 不启动子进程、不发起网络请求、不保存凭据。真正的 stdio / HTTP 传输、鉴权与远端工具
//! 映射由生态包实现 [`McpToolProvider`]，产出 `ToolExecutor` 后注入 `Agent::executor(...)`。

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::error::BoxError;
use crate::tool::ToolExecutor;

/// 一份 MCP 服务器配置（原样保留字段，不解析密钥占位符）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct McpServerConfig {
    /// 服务器名（`mcpServers` 的键，由 [`McpConfig::parse`] 填入）。
    #[serde(skip)]
    pub name: String,
    /// 是否启用；缺省为 `true`。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 传输类型（`stdio` / `http` / `sse` 等，可选）。
    #[serde(rename = "type", default)]
    pub transport: Option<String>,
    /// stdio 启动命令。
    #[serde(default)]
    pub command: Option<String>,
    /// stdio 启动参数。
    #[serde(default)]
    pub args: Vec<String>,
    /// 远程服务地址。
    #[serde(default)]
    pub url: Option<String>,
    /// 环境变量（原样保留）。
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// 请求头（原样保留）。
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

fn default_true() -> bool {
    true
}

/// 解析后的 MCP 服务器清单。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpConfig {
    servers: BTreeMap<String, McpServerConfig>,
}

impl McpConfig {
    /// 解析 `mcpServers` 形状的 JSON；`version` / `updated_at` 等元数据忽略。
    pub fn parse(text: &str) -> Result<Self, BoxError> {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(rename = "mcpServers", default)]
            servers: BTreeMap<String, McpServerConfig>,
        }
        let raw: Raw = serde_json::from_str(text).map_err(|e| {
            format!("解析 MCP 配置失败：{e}；请检查 mcpServers 是否为合法 JSON 对象")
        })?;
        let mut servers = BTreeMap::new();
        for (name, mut cfg) in raw.servers {
            cfg.name = name.clone();
            servers.insert(name, cfg);
        }
        Ok(Self { servers })
    }

    /// 按名称取服务器配置。
    pub fn get(&self, name: &str) -> Option<&McpServerConfig> {
        self.servers.get(name)
    }

    /// 全部服务器（含未启用）。
    pub fn servers(&self) -> impl Iterator<Item = &McpServerConfig> {
        self.servers.values()
    }

    /// 已启用的服务器（生态包只应接入这些）。
    pub fn enabled_servers(&self) -> impl Iterator<Item = &McpServerConfig> {
        self.servers.values().filter(|s| s.enabled)
    }

    /// 服务器数量。
    pub fn len(&self) -> usize {
        self.servers.len()
    }

    /// 清单是否为空。
    pub fn is_empty(&self) -> bool {
        self.servers.is_empty()
    }

    /// 合并另一份清单；同名服务器由后者覆盖（用于项目覆盖用户）。
    pub fn extend(&mut self, other: McpConfig) {
        self.servers.extend(other.servers);
    }
}

/// 把 [`McpConfig`] 转成可执行工具集的扩展点（由生态包实现）。
///
/// 返回的 `ToolExecutor` 通过 `Agent::executor(...)` 注入内核；`build` 只应接入
/// [`McpConfig::enabled_servers`]，且不得把密钥写入回执或日志。
pub trait McpToolProvider: Send + Sync {
    /// 按配置构建工具执行器。
    fn build(&self, config: &McpConfig) -> Result<Box<dyn ToolExecutor>, BoxError>;
}

#[cfg(not(target_arch = "wasm32"))]
mod fs {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::McpConfig;
    use crate::error::BoxError;

    /// 默认配置文件顺序：项目级 `.agents/mcp.json` → 用户级 `~/.agents/mcp.json`。
    pub fn default_files(workdir: impl AsRef<Path>) -> Vec<PathBuf> {
        let mut files = vec![workdir.as_ref().join(".agents").join("mcp.json")];
        if let Some(home) = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
        {
            files.push(home.join(".agents").join("mcp.json"));
        }
        files
    }

    /// 按默认顺序发现并合并 MCP 配置；缺失文件跳过，项目级同名覆盖用户级。
    pub fn discover(workdir: impl AsRef<Path>) -> Result<McpConfig, BoxError> {
        merge_files(default_files(workdir))
    }

    /// 按给定顺序发现并合并 MCP 配置（后者覆盖前者）。
    pub fn merge_files(files: impl IntoIterator<Item = PathBuf>) -> Result<McpConfig, BoxError> {
        let mut merged = McpConfig::default();
        for path in files {
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            merged.extend(McpConfig::parse(&text)?);
        }
        Ok(merged)
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use fs::{default_files, discover, merge_files};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stdio_and_http_servers_and_enabled_flag() {
        let text = r#"{
            "version": 1,
            "mcpServers": {
                "stdio": {"type": "stdio", "command": "npx", "args": ["-y", "pkg"], "env": {"K": "v"}},
                "remote": {"type": "http", "url": "https://example.com/mcp", "headers": {"X-Key": "v"}, "enabled": false}
            }
        }"#;
        let cfg = McpConfig::parse(text).unwrap();
        assert_eq!(cfg.len(), 2);
        let stdio = cfg.get("stdio").unwrap();
        assert_eq!(stdio.name, "stdio");
        assert!(stdio.enabled);
        assert_eq!(stdio.transport.as_deref(), Some("stdio"));
        assert_eq!(stdio.command.as_deref(), Some("npx"));
        assert_eq!(stdio.args, vec!["-y", "pkg"]);
        assert_eq!(stdio.env.get("K").map(String::as_str), Some("v"));
        assert_eq!(cfg.enabled_servers().count(), 1);
        assert_eq!(cfg.enabled_servers().next().unwrap().name, "stdio");
        assert_eq!(
            cfg.get("remote").unwrap().url.as_deref(),
            Some("https://example.com/mcp")
        );
    }

    #[test]
    fn bad_json_is_reported_with_next_step() {
        let err = McpConfig::parse("{ mcpServers: ").unwrap_err().to_string();
        assert!(err.contains("mcpServers"), "{err}");
        assert!(err.contains("JSON"), "{err}");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn discover_prefers_project_over_user() {
        let dir = std::env::temp_dir().join(format!("ratom-mcp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::create_dir_all(dir.join("b")).unwrap();
        let user = dir.join("a/mcp.json");
        let project = dir.join("b/mcp.json");
        std::fs::write(
            &user,
            r#"{"mcpServers":{"shared":{"command":"user"},"only-user":{"command":"u"}}}"#,
        )
        .unwrap();
        std::fs::write(
            &project,
            r#"{"mcpServers":{"shared":{"command":"project"},"only-project":{"command":"p"}}}"#,
        )
        .unwrap();
        let cfg = merge_files([user, project]).unwrap();
        assert_eq!(cfg.len(), 3);
        assert_eq!(
            cfg.get("shared").unwrap().command.as_deref(),
            Some("project")
        );
        assert!(cfg.get("only-user").is_some());
        assert!(cfg.get("only-project").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
