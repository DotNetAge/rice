//! 工具协议与默认执行器。

use std::collections::HashMap;

use async_trait::async_trait;
use serde_json::Value;

use crate::context::RunCx;
use crate::error::BoxError;
use crate::message::ToolSpec;
use crate::suspend::ExternalInputRequest;

/// 工具执行结果：正常完成，或需要外部输入而挂起。
#[derive(Debug)]
pub enum ToolOutcome {
    /// 执行完成，携带回传给模型的文本结果。
    Done(String),
    /// 需要外部输入，循环就此挂起。
    Suspend(ExternalInputRequest),
}

/// 工具接口：声明元信息（与 OpenAI NativeTool 协议对齐）并执行。
#[async_trait]
pub trait Tool: Send + Sync {
    /// 工具名称（模型调用时的标识）。
    fn name(&self) -> &str;
    /// 工具用途说明。
    fn description(&self) -> &str;
    /// JSON Schema 形式的参数定义。
    fn parameters(&self) -> Value;
    /// 执行工具调用，`args` 为模型生成的参数。
    async fn execute(&self, cx: &RunCx, args: Value) -> Result<ToolOutcome, BoxError>;
}

/// 工具执行器：按名称查找并执行工具。
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    /// 按名称执行工具。未注册工具返回明确错误，由内核转为工具结果回传模型。
    async fn execute(&self, cx: &RunCx, name: &str, args: Value) -> Result<ToolOutcome, BoxError>;

    /// 本轮可发给模型的工具定义；默认空（使用 `.tool()` 注册的工具时由内置 `Toolbox` 提供）。
    fn tools(&self) -> Vec<ToolSpec> {
        Vec::new()
    }
}

/// 默认工具执行器：内部维护按名称索引的工具表。
#[derive(Default)]
pub struct Toolbox {
    tools: HashMap<String, Box<dyn Tool>>,
}

impl Toolbox {
    /// 创建空工具表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册一个工具；重名覆盖。
    pub fn register(&mut self, tool: impl Tool + 'static) -> &mut Self {
        self.register_boxed(Box::new(tool))
    }

    pub(crate) fn register_boxed(&mut self, tool: Box<dyn Tool>) -> &mut Self {
        self.tools.insert(tool.name().to_string(), tool);
        self
    }

    /// 按名称查找工具。
    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.tools.get(name).map(|t| t.as_ref())
    }

    /// 全部工具定义，按名称排序保证稳定。
    #[must_use]
    pub fn specs(&self) -> Vec<ToolSpec> {
        let mut specs: Vec<ToolSpec> = self
            .tools
            .values()
            .map(|t| ToolSpec {
                name: t.name().to_string(),
                description: t.description().to_string(),
                parameters: t.parameters(),
            })
            .collect();
        specs.sort_by(|a, b| a.name.cmp(&b.name));
        specs
    }
}

#[async_trait]
impl ToolExecutor for Toolbox {
    async fn execute(&self, cx: &RunCx, name: &str, args: Value) -> Result<ToolOutcome, BoxError> {
        match self.tools.get(name) {
            Some(tool) => tool.execute(cx, args).await,
            None => Err(format!("rice: 未注册工具 {name:?}").into()),
        }
    }

    fn tools(&self) -> Vec<ToolSpec> {
        self.specs()
    }
}
