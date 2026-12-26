//! `Agent`：消费式 builder 与 ReAct 主循环。

use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::StreamExt;
use futures::future::{Either, select};
use serde_json::Value;
use web_time::Instant;

use crate::base64::base64_encode;
use crate::context::{Cancel, Extensions, RunCx};
#[cfg(test)]
use crate::error::BoxError;
use crate::error::{Error, Failure, LlmError};
use crate::event::{Event, StopReason};
use crate::hook::{AbortReason, AfterLlm, BeforeLlm, HookResult, LoopHook};
use crate::input::ExternalInputRequest;
use crate::lang::{Lang, pick};
#[cfg(feature = "openai")]
use crate::llm::OpenAi;
use crate::llm::{ChatRequest, Chunk, Llm, ModelParams};
use crate::message::{Message, Part, Role, ToolCall, ToolCallDelta, ToolSpec, Usage};
#[cfg(feature = "control")]
use crate::runtime::Registry;
use crate::runtime::{RunId, new_run_id};
use crate::session::{MemorySession, Session};
use crate::tool::{
    ImageData, TOOL_RESULT_MAX_CHARS, Tool, ToolExecutor, ToolResult, Toolbox, truncate_marker,
    truncate_middle,
};

/// 默认端点：本机 Ollama 的 OpenAI 兼容端点。
pub const DEFAULT_BASE_URL: &str = "http://localhost:11434/v1";
/// 默认模型。
pub const DEFAULT_MODEL: &str = "minicpm-v4.6:latest";
/// 默认 API 密钥（Ollama 任意占位）。
pub const DEFAULT_API_KEY: &str = "ollama";
/// 默认采样温度。
pub const DEFAULT_TEMPERATURE: f32 = 0.7;
/// 默认单次模型请求超时。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);
/// 默认最大思考轮数。
pub const DEFAULT_MAX_ITERATIONS: usize = 30;
/// 默认开启模型思考（请求体发送 `enable_thinking`）。
pub const DEFAULT_THINKING: bool = true;
/// 默认把历史里的思考内容回传给模型（`reasoning_content`）。
pub const DEFAULT_ECHO_REASONING: bool = true;

type EventFn = Arc<dyn Fn(Event) + Send + Sync>;

/// 单轮允许的工具调用数量上限。`ToolCallDelta.index` 来自模型输出，属于不可信输入：
/// 不设上界时一个异常 index 就能让累积器按它扩容到任意大小。
const MAX_TOOL_CALLS_PER_TURN: usize = 64;

/// 孤儿 `tool_call` 的补位文案（中文 pack）。模型可见，逐字固定。
const MISSING_TOOL_RESULT: &str = "工具调用未执行: 会话在结果返回前中断";

/// 孤儿 `tool_call` 的补位文案（英文 pack）。
const MISSING_TOOL_RESULT_EN: &str =
    "tool call not executed: the session was interrupted before the result arrived";

/// 一次运行的终局结果：拿到答案，或者没拿到但停下了。
///
/// 两态而不是三态是刻意的：只有 `Answer` 带 `text`，`Stopped` 必须说明原因，
/// 非法状态进不了类型。「需要人回答」不是第三种状态，而是 `Stopped` 的一个原因。
#[derive(Clone, Debug)]
pub enum Outcome {
    /// 正常答完：`text` 一定存在。
    Answer {
        /// 模型给出的最终答案文本。
        text: String,
        /// 终局时刻的完整上下文快照。
        messages: Arc<[Message]>,
        /// 本次运行累计的用量。
        usage: Usage,
        /// 本次运行的 ID。
        run_id: RunId,
    },
    /// 没拿到答案就停下了。
    Stopped {
        /// 为什么停。
        reason: StopReason,
        /// 要人回答的问题；只有 `reason == NeedsInput` 时非空。
        request: Option<ExternalInputRequest>,
        /// 钩子给出的中止说明；只有 `HookAbort` 时可能有值。
        detail: Option<String>,
        /// 停下那一刻的完整上下文快照。
        messages: Arc<[Message]>,
        /// 本次运行累计的用量。
        usage: Usage,
        /// 本次运行的 ID。
        run_id: RunId,
    },
}

impl Outcome {
    /// 最终答案文本；仅 `Answer` 有值。
    pub fn answer(&self) -> Option<&str> {
        match self {
            Outcome::Answer { text, .. } => Some(text),
            Outcome::Stopped { .. } => None,
        }
    }

    /// 完整对话上下文（任何终局都有）。
    pub fn messages(&self) -> &Arc<[Message]> {
        match self {
            Outcome::Answer { messages, .. } | Outcome::Stopped { messages, .. } => messages,
        }
    }

    /// 累计 token 消耗。
    pub fn usage(&self) -> Usage {
        match self {
            Outcome::Answer { usage, .. } | Outcome::Stopped { usage, .. } => *usage,
        }
    }

    /// 本次运行的实例 ID。
    pub fn run_id(&self) -> &RunId {
        match self {
            Outcome::Answer { run_id, .. } | Outcome::Stopped { run_id, .. } => run_id,
        }
    }

    /// 停止原因：答完是 `Finished`，否则就是 `Stopped` 里那个。
    pub fn stop(&self) -> StopReason {
        match self {
            Outcome::Answer { .. } => StopReason::Finished,
            Outcome::Stopped { reason, .. } => *reason,
        }
    }

    /// 要人回答的请求；仅 `Stopped { reason: NeedsInput }` 有值。
    pub fn request(&self) -> Option<&ExternalInputRequest> {
        match self {
            Outcome::Stopped { request, .. } => request.as_ref(),
            Outcome::Answer { .. } => None,
        }
    }

    /// 钩子给出的中止说明。
    pub fn detail(&self) -> Option<&str> {
        match self {
            Outcome::Stopped { detail, .. } => detail.as_deref(),
            Outcome::Answer { .. } => None,
        }
    }
}

/// Agent：消费式 builder，`run()` 消费实例发起一次运行。
pub struct Agent {
    system: Option<String>,
    question: Option<String>,
    history: Vec<Message>,
    images: Vec<PathBuf>,
    raw_tools: Vec<Box<dyn Tool>>,

    model: Option<String>,
    base_url: Option<String>,
    api_key: Option<String>,
    temperature: f32,
    params: ModelParams,
    timeout: Duration,
    max_iterations: usize,
    thinking: bool,
    echo_reasoning: bool,
    lang: Lang,

    llm: Option<Box<dyn Llm>>,
    executor: Option<Box<dyn ToolExecutor>>,
    hooks: Vec<Box<dyn LoopHook>>,
    on_event: Option<EventFn>,
    values: Extensions,
    #[cfg(feature = "control")]
    registry: Option<Registry>,
    run_id: Option<RunId>,
    cancel: Option<Cancel>,
}

impl Agent {
    /// 开始一次新对话，`question` 为首轮用户问题。
    #[must_use]
    pub fn ask(question: impl Into<String>) -> Self {
        let mut agent = Self::base();
        agent.question = Some(question.into());
        agent
    }

    /// 从已有上下文续跑（补答复后重起 / 多轮续跑），不追加新用户消息。
    #[must_use]
    pub fn resume(messages: impl IntoIterator<Item = Message>) -> Self {
        let mut agent = Self::base();
        agent.history = messages.into_iter().collect();
        agent
    }

    fn base() -> Self {
        Self {
            system: None,
            question: None,
            history: Vec::new(),
            images: Vec::new(),
            raw_tools: Vec::new(),
            model: None,
            base_url: None,
            api_key: None,
            temperature: DEFAULT_TEMPERATURE,
            params: ModelParams::default(),
            timeout: DEFAULT_TIMEOUT,
            max_iterations: DEFAULT_MAX_ITERATIONS,
            thinking: DEFAULT_THINKING,
            echo_reasoning: DEFAULT_ECHO_REASONING,
            lang: Lang::default(),
            llm: None,
            executor: None,
            hooks: Vec::new(),
            on_event: None,
            values: Extensions::new(),
            #[cfg(feature = "control")]
            registry: None,
            run_id: None,
            cancel: None,
        }
    }

    /// 设置系统提示词，作为第一条 `system` 消息进入上下文。
    #[must_use]
    pub fn system(mut self, system: impl Into<String>) -> Self {
        self.system = Some(system.into());
        self
    }

    /// 注册工具；可重复调用。
    #[must_use]
    pub fn tool(mut self, tool: impl Tool + 'static) -> Self {
        self.raw_tools.push(Box::new(tool));
        self
    }

    /// 附加图片输入（本地文件路径）；可重复调用，run 时读取并附到最后一条历史消息。
    #[must_use]
    pub fn image(mut self, path: impl Into<PathBuf>) -> Self {
        self.images.push(path.into());
        self
    }

    /// 注入历史消息，置于当前问题之前。
    #[must_use]
    pub fn history(mut self, messages: impl IntoIterator<Item = Message>) -> Self {
        let mut all: Vec<Message> = messages.into_iter().collect();
        all.extend(std::mem::take(&mut self.history));
        self.history = all;
        self
    }

    /// 模型面文案改用中文：工具描述、参数 schema、错误回执全部换成中文。
    ///
    /// 不调用即英文（默认）。知道自己跑中文模型就调这一次，不用传参数。
    #[must_use]
    pub fn use_zh(mut self) -> Self {
        self.lang = Lang::Zh;
        self
    }

    /// 设置模型名称。
    #[must_use]
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// 设置端点基础地址。
    #[must_use]
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }

    /// 设置 API 密钥。
    #[must_use]
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// 设置采样温度。
    #[must_use]
    pub fn temperature(mut self, temperature: f32) -> Self {
        self.temperature = temperature;
        self
    }

    /// 聚合设置采样/生成参数（`max_tokens` / `top_p` / `top_k` / `seed` / `stop` /
    /// `presence_penalty` / `frequency_penalty`）。
    ///
    /// 整体替换本次运行的参数集；未设置的字段为 `None`（`stop` 为空），线格式中省略。
    /// 默认 [`ModelParams::default`] 表示一个参数都不发送。参数随每个 `ChatRequest`
    /// 传给内置 `OpenAi` 或自定义 `Llm`。
    #[must_use]
    pub fn params(mut self, params: ModelParams) -> Self {
        self.params = params;
        self
    }

    /// 设置单次模型请求超时。
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// 设置最大思考轮数。
    #[must_use]
    pub fn max_iterations(mut self, max: usize) -> Self {
        self.max_iterations = max;
        self
    }

    /// 设置是否开启模型思考（`enable_thinking`）。
    #[must_use]
    pub fn thinking(mut self, on: bool) -> Self {
        self.thinking = on;
        self
    }

    /// 设置是否把历史中的思考内容回传给模型（`reasoning_content`）。
    ///
    /// 默认开启，兼容 Ollama / DeepSeek / Qwen 等接受该字段的端点。
    /// 严格遵循 OpenAI 规范的端点会对未知消息字段返回 400，此时关闭即可。
    #[must_use]
    pub fn echo_reasoning(mut self, on: bool) -> Self {
        self.echo_reasoning = on;
        self
    }

    /// 注入自定义模型客户端，跳过内置 OpenAI 兼容客户端。
    #[must_use]
    pub fn llm(mut self, llm: impl Llm + 'static) -> Self {
        self.llm = Some(Box::new(llm));
        self
    }

    /// 注入自定义工具执行器，跳过内置 `Toolbox`。
    #[must_use]
    pub fn executor(mut self, executor: impl ToolExecutor + 'static) -> Self {
        self.executor = Some(Box::new(executor));
        self
    }

    /// 注册循环钩子；可重复调用，按 `priority()` 稳定升序执行。
    #[must_use]
    pub fn hook(mut self, hook: impl LoopHook + 'static) -> Self {
        self.hooks.push(Box::new(hook));
        self
    }

    /// 注册事件回调：流式增量、工具执行、停下来问人、停止等全部经此发出。
    #[must_use]
    pub fn on_event(mut self, f: impl Fn(Event) + Send + Sync + 'static) -> Self {
        self.on_event = Some(Arc::new(f));
        self
    }

    /// 注入运行时上下文值（按类型为键；同类型后注入覆盖）。
    pub fn value<T: Send + Sync + 'static>(mut self, value: T) -> Self {
        self.values.insert(value);
        self
    }

    /// 注入控制平面登记表；不注入则纯本地运行、不登记。
    #[must_use]
    #[cfg(feature = "control")]
    pub fn registry(mut self, registry: Registry) -> Self {
        self.registry = Some(registry);
        self
    }

    /// 指定本次运行的实例 ID；默认自动生成 `rt-<16hex>`。
    #[must_use]
    pub fn run_id(mut self, id: impl Into<RunId>) -> Self {
        self.run_id = Some(id.into());
        self
    }

    /// 注入取消令牌。
    #[must_use]
    pub fn cancel(mut self, cancel: Cancel) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// 执行完整的多轮思考-工具循环，内置一个内存会话。
    ///
    /// 等价于 `run_with(&mut MemorySession::default())`：语义是「这次对话不存」。
    /// 失败时返回 [`Failure`]：错误与失败时刻的完整上下文绑在一起。
    pub async fn run(self) -> Result<Outcome, Failure> {
        let mut session = MemorySession::default();
        self.run_with(&mut session).await
    }

    /// 执行完整循环，历史从 `session` 读、成功的轮次写回 `session`。
    ///
    /// 唯一的执行路径由 `run()` 与它共用；换会话实现不换任何一行循环逻辑。
    /// 提交只发生在「这一轮确定成功」之后：问人、取消、出错三条路径都不提交。
    pub async fn run_with(self, session: &mut (dyn Session + Send)) -> Result<Outcome, Failure> {
        let Agent {
            system,
            question,
            history,
            images,
            raw_tools,
            model,
            base_url,
            api_key,
            temperature,
            params,
            timeout,
            max_iterations,
            thinking,
            echo_reasoning,
            lang,
            llm,
            executor,
            hooks,
            on_event,
            values,
            #[cfg(feature = "control")]
            registry,
            run_id,
            cancel,
        } = self;

        let model = model.unwrap_or_else(default_model);
        let run_id = run_id.unwrap_or_else(new_run_id);
        let cancel = cancel.unwrap_or_default();

        let llm: Box<dyn Llm> = match llm {
            Some(llm) => llm,
            None => default_llm(
                model.clone(),
                base_url,
                api_key,
                timeout,
                thinking,
                echo_reasoning,
            )
            // 配置阶段失败时上下文尚不存在，给空切片而不是伪造内容。
            .map_err(|e| Failure::new(e, Arc::from(Vec::new())))?,
        };
        let exec: Box<dyn ToolExecutor> = match executor {
            Some(exec) => exec,
            None => {
                let mut toolbox = Toolbox::new();
                for tool in raw_tools {
                    toolbox.register_boxed(tool);
                }
                Box::new(toolbox)
            }
        };

        let cx = RunCx::new(cancel.clone(), values, run_id.clone(), lang);
        #[cfg(feature = "control")]
        let entry = match &registry {
            Some(reg) => Some(
                reg.acquire(&run_id, cancel.clone())
                    .map_err(|e| Failure::new(e, Arc::from(Vec::new())))?,
            ),
            None => None,
        };

        let cfg = RunCfg {
            system,
            question,
            history,
            images,
            model,
            temperature,
            params,
            max_iterations,
            thinking,
            hooks: sort_hooks(hooks),
            on_event,
        };
        let result = exec_loop(&cfg, llm.as_ref(), exec.as_ref(), &cx, session).await;

        #[cfg(feature = "control")]
        if let Some(handle) = &entry {
            handle.settle(cx.is_cancelled(), result.is_err());
        }
        result
    }
}

struct RunCfg {
    system: Option<String>,
    question: Option<String>,
    history: Vec<Message>,
    images: Vec<PathBuf>,
    model: String,
    temperature: f32,
    params: ModelParams,
    max_iterations: usize,
    thinking: bool,
    hooks: Vec<Box<dyn LoopHook>>,
    on_event: Option<EventFn>,
}

fn emit(on_event: &Option<EventFn>, event: Event) {
    if let Some(f) = on_event {
        f(event);
    }
}

/// 与 [`emit`] 相同，但事件只在存在观察者时才构造。
///
/// 给「构造事件本身就是一次深拷贝」的位置用（消息追加、工具增量与工具结果）：
/// 不订阅事件的宿主不该为别人的观察成本付费。
fn emit_with(on_event: &Option<EventFn>, event: impl FnOnce() -> Event) {
    if let Some(f) = on_event {
        f(event());
    }
}

/// 把一条消息追加进上下文，并广播 `MessageAppended`。
///
/// 上下文只允许尾部追加，因此这是内核唯一的写入入口：任何绕过它的
/// `push` 都会让宿主漏掉一条持久化记录。
fn append_message(on_event: &Option<EventFn>, messages: &mut Vec<Message>, msg: Message) {
    emit_with(on_event, || Event::MessageAppended(Arc::new(msg.clone())));
    messages.push(msg);
}

/// 追加一批消息，逐条广播。
fn append_messages(on_event: &Option<EventFn>, messages: &mut Vec<Message>, batch: Vec<Message>) {
    for msg in batch {
        append_message(on_event, messages, msg);
    }
}

fn sort_hooks(hooks: Vec<Box<dyn LoopHook>>) -> Vec<Box<dyn LoopHook>> {
    let mut hooks = hooks;
    hooks.sort_by_key(|h| h.priority());
    hooks
}

async fn exec_loop(
    cfg: &RunCfg,
    llm: &dyn Llm,
    exec: &dyn ToolExecutor,
    cx: &RunCx,
    session: &mut (dyn Session + Send),
) -> Result<Outcome, Failure> {
    // 已提交历史只从会话来；事件不兼任它的第二份副本，所以起始部分一条都不广播。
    let history = session
        .get()
        .map_err(|e| Failure::new(e, Arc::from(Vec::new())))?;
    // 显式播种的起点必须与会话里已提交的部分前缀一致，否则提交游标没有意义。
    if !cfg.history.is_empty() && !cfg.history.starts_with(&history) {
        return Err(Failure::new(
            Error::State("起点历史与会话前缀不一致".to_string()),
            Arc::from(Vec::new()),
        ));
    }
    let committed_base = cfg.system.is_some() as usize + history.len();
    let mut messages = build_messages(cfg, history, committed_base)
        .await
        .map_err(|e| Failure::new(e, Arc::from(Vec::new())))?;
    // 已提交游标：system 位（有则 1）+ 会话里已提交的部分。
    let mut committed = committed_base;
    let tools: Vec<ToolSpec> = exec.tools(cx.lang());
    let mut usage = Usage::default();
    let mut last_abort: Option<String> = None;
    let mut loop_err: Option<Error> = None;
    // 本轮工具回传的图片：全部工具结束后作为一条 user 消息追加（提前退出先 flush）。
    let mut pending_images: Vec<ImageData> = Vec::new();

    'outer: for iteration in 0..cfg.max_iterations {
        if cx.is_cancelled() {
            loop_err = Some(Error::Cancelled);
            break;
        }

        // ── BeforeLLM ──
        for hook in &cfg.hooks {
            let input = BeforeLlm {
                iteration,
                messages: &messages,
                tools: &tools,
            };
            match hook.before_llm(cx, &input).await {
                HookResult::Continue => {}
                HookResult::Append(extra) => append_messages(&cfg.on_event, &mut messages, extra),
                HookResult::Abort(reason) => {
                    last_abort = Some(reason);
                    break 'outer;
                }
                HookResult::Fail(e) => {
                    loop_err = Some(Error::HookFailed(e.to_string()));
                    break 'outer;
                }
            }
        }

        // ── 与模型交互一轮 ──
        let round_start = Instant::now();
        let (msg, finish_reason, round_usage) = match round(cfg, cx, llm, &messages, &tools).await {
            Ok(ok) => ok,
            Err(e) => {
                loop_err = Some(e);
                break;
            }
        };
        emit(
            &cfg.on_event,
            Event::TokenUsage {
                iteration,
                usage: round_usage,
                duration: round_start.elapsed(),
            },
        );
        if let Some(u) = round_usage {
            usage += u;
        }
        append_message(&cfg.on_event, &mut messages, msg.clone());

        // ── AfterLLM ──
        {
            let text = msg.text();
            let input = AfterLlm {
                iteration,
                content: &text,
                reasoning: msg.reasoning.as_deref().unwrap_or(""),
                finish_reason: &finish_reason,
                tool_calls: &msg.tool_calls,
            };
            for hook in &cfg.hooks {
                match hook.after_llm(cx, &input).await {
                    HookResult::Continue => {}
                    HookResult::Append(extra) => {
                        append_messages(&cfg.on_event, &mut messages, extra)
                    }
                    HookResult::Abort(reason) => {
                        last_abort = Some(reason);
                        break 'outer;
                    }
                    HookResult::Fail(e) => {
                        loop_err = Some(Error::HookFailed(e.to_string()));
                        break 'outer;
                    }
                }
            }
        }

        // ── 无工具调用：终局 ──
        if msg.tool_calls.is_empty() {
            // 最后一轮也是成功的一轮，本轮新消息同样要落进会话。
            if let Err(e) = commit(session, &mut committed, &messages) {
                loop_err = Some(e);
                break 'outer;
            }
            let answer = msg.text();
            // 终局上下文只转换一次，Complete 与 Outcome 共用同一份 `Arc`。
            let context: Arc<[Message]> = Arc::from(messages);
            emit(&cfg.on_event, Event::FinalAnswer(answer.clone()));
            emit(&cfg.on_event, Event::Complete(context.clone()));
            emit(&cfg.on_event, Event::Stop(StopReason::Finished));
            return Ok(Outcome::Answer {
                text: answer,
                messages: context,
                usage,
                run_id: cx.run_id().clone(),
            });
        }

        // ── 工具执行：连续只读成批并发，写类为屏障 ──
        if cx.is_cancelled() {
            loop_err = Some(Error::Cancelled);
            break 'outer;
        }
        emit(&cfg.on_event, Event::Stop(StopReason::ToolLoop));
        for batch in plan_batches(exec, &msg.tool_calls) {
            if cx.is_cancelled() {
                loop_err = Some(Error::Cancelled);
                break 'outer;
            }
            match batch {
                Batch::Parallel(indices) => {
                    let calls: Vec<&ToolCall> =
                        indices.iter().map(|&i| &msg.tool_calls[i]).collect();
                    // 事件先按调用顺序发 start（与串行一致），再并发执行，最后按序回填。
                    for call in &calls {
                        let parsed = parse_args(&call.arguments);
                        emit_with(&cfg.on_event, || Event::ToolExecStart {
                            name: call.name.clone(),
                            call_id: call.id.clone(),
                            args: parsed.as_ref().cloned().unwrap_or(Value::Null),
                        });
                    }
                    let batch_start = Instant::now();
                    let futs = calls.iter().map(|call| {
                        let parsed = parse_args(&call.arguments).map_err(|e| {
                            format!(
                                "{}: {e}",
                                crate::lang::pick(
                                    cx.lang(),
                                    "参数解析失败",
                                    "could not parse arguments"
                                )
                            )
                        });
                        async move { exec_one(exec, cx, &call.name, parsed).await }
                    });
                    let outcomes = futures::future::join_all(futs).await;
                    // 批次内任一调用被取消：整批丢弃，按取消返回。
                    if cx.is_cancelled() {
                        loop_err = Some(Error::Cancelled);
                        break 'outer;
                    }
                    for (call, outcome) in calls.iter().zip(outcomes) {
                        let applied = apply_outcome(
                            cfg,
                            cx.lang(),
                            &mut messages,
                            &mut pending_images,
                            call,
                            batch_start.elapsed(),
                            outcome,
                        );
                        if let Applied::NeedsInput(req) = applied {
                            return Ok(needs_input(cfg, req, messages, usage, cx));
                        }
                    }
                }
                Batch::Serial(index) => {
                    let call = &msg.tool_calls[index];
                    let parsed = parse_args(&call.arguments);
                    // 事件只在存在观察者时才复制参数；执行侧直接消费原值。
                    emit_with(&cfg.on_event, || Event::ToolExecStart {
                        name: call.name.clone(),
                        call_id: call.id.clone(),
                        args: parsed.as_ref().cloned().unwrap_or(Value::Null),
                    });
                    let tool_start = Instant::now();
                    let outcome = exec_one(
                        exec,
                        cx,
                        &call.name,
                        parsed.map_err(|e| {
                            format!(
                                "{}: {e}",
                                crate::lang::pick(
                                    cx.lang(),
                                    "参数解析失败",
                                    "could not parse arguments"
                                )
                            )
                        }),
                    )
                    .await;
                    if matches!(outcome, CallOutcome::Cancelled) {
                        loop_err = Some(Error::Cancelled);
                        break 'outer;
                    }
                    let applied = apply_outcome(
                        cfg,
                        cx.lang(),
                        &mut messages,
                        &mut pending_images,
                        call,
                        tool_start.elapsed(),
                        outcome,
                    );
                    if let Applied::NeedsInput(req) = applied {
                        return Ok(needs_input(cfg, req, messages, usage, cx));
                    }
                }
            }
        }
        // 本轮全部工具结束：把暂存的图片作为一条 user 消息追加进上下文。
        flush_images(&cfg.on_event, &mut messages, &mut pending_images);
        // 本轮确定成功：把 [committed..] 逐条提交，然后推进游标。
        if let Err(e) = commit(session, &mut committed, &messages) {
            loop_err = Some(e);
            break 'outer;
        }
        emit(&cfg.on_event, Event::LoopEnd { iteration });
    }

    // ── 收尾：Complete → Abort 钩子（LIFO）→ Stop ──
    // 取消/中止路径同样先把已收集的图片追加进上下文，保证快照与文本一致。
    flush_images(&cfg.on_event, &mut messages, &mut pending_images);
    // 终局上下文只转换一次：`Complete`、`Outcome::Aborted` 与 `Failure` 共用同一份 `Arc`。
    let context: Arc<[Message]> = Arc::from(messages);
    emit_with(&cfg.on_event, || Event::Complete(context.clone()));
    let (abort_reason, result) = if let Some(err) = loop_err {
        (
            AbortReason::Error(err.to_string()),
            Err(Failure::new(err, context)),
        )
    } else if let Some(reason) = last_abort {
        (
            AbortReason::HookAbort(reason.clone()),
            Ok(Outcome::Stopped {
                reason: StopReason::HookAbort,
                request: None,
                detail: Some(reason),
                messages: context,
                usage,
                run_id: cx.run_id().clone(),
            }),
        )
    } else {
        (
            AbortReason::MaxIterations,
            Err(Failure::new(Error::MaxIterations, context)),
        )
    };
    for hook in cfg.hooks.iter().rev() {
        hook.abort(cx, abort_reason.clone()).await;
    }
    let stop = match &result {
        Ok(out) => out.stop(),
        Err(f) if matches!(f.error(), Error::MaxIterations) => StopReason::MaxIterations,
        Err(_) => StopReason::Error,
    };
    emit(&cfg.on_event, Event::Stop(stop));
    result
}

/// 单次工具调用的执行结果（区分「工具失败」与「内核取消」）。
enum CallOutcome {
    Done(ToolResult),
    Failed(String),
    Cancelled,
}

/// 调度批次：连续的只读调用合成一个并发批，写类为串行屏障。
enum Batch {
    Parallel(Vec<usize>),
    Serial(usize),
}

/// 按调用顺序切批：`supports_parallel=true` 的连续调用合并为一批，
/// 其余调用各自成批并充当屏障（等前面批次完成后再串行执行）。
fn plan_batches(exec: &dyn ToolExecutor, calls: &[ToolCall]) -> Vec<Batch> {
    let mut batches: Vec<Batch> = Vec::new();
    let mut run: Vec<usize> = Vec::new();
    for (i, call) in calls.iter().enumerate() {
        if exec.supports_parallel(&call.name) {
            run.push(i);
        } else {
            if !run.is_empty() {
                batches.push(Batch::Parallel(std::mem::take(&mut run)));
            }
            batches.push(Batch::Serial(i));
        }
    }
    if !run.is_empty() {
        batches.push(Batch::Parallel(run));
    }
    batches
}

/// 执行一次工具调用：参数解析失败 → 失败；panic → 引导文本；取消 → `Cancelled`。
async fn exec_one(
    exec: &dyn ToolExecutor,
    cx: &RunCx,
    name: &str,
    parsed: Result<Value, String>,
) -> CallOutcome {
    let args = match parsed {
        Ok(args) => args,
        Err(e) => return CallOutcome::Failed(e),
    };
    // 异步 future 的 panic 只在 poll 时抛出：catch_unwind 兜住并转成引导文本，run 不中断。
    let fut = Box::pin(AssertUnwindSafe(exec.execute(cx, name, args)).catch_unwind());
    let cancel_fut = Box::pin(cx.cancelled());
    match select(fut, cancel_fut).await {
        Either::Left((Ok(Ok(outcome)), _)) => CallOutcome::Done(outcome),
        Either::Left((Ok(Err(e)), _)) => CallOutcome::Failed(e.to_string()),
        Either::Left((Err(panic), _)) => CallOutcome::Failed(panic_guide(name, &*panic)),
        Either::Right(_) => CallOutcome::Cancelled,
    }
}

/// panic payload 转引导文本（保留 panic 文本作为现场）。
fn panic_guide(tool: &str, payload: &(dyn std::any::Any + Send)) -> String {
    let detail = payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "未知 panic".to_string());
    crate::tools::error::guide_short(
        Lang::Zh,
        &format!("执行 {tool} 时发生内部错误（panic: {detail}）"),
        "不要重试同一调用；换一种方式完成，或告知用户该工具异常",
    )
}

/// 一次调用的落账结果。
enum Applied {
    Continue,
    NeedsInput(ExternalInputRequest),
}

/// 把一次调用结果写入上下文并广播事件。
///
/// 文本超过 [`TOOL_RESULT_MAX_CHARS`] 时头尾保留截断；图片暂存到 `pending_images`，
/// 由本轮结束时（或提前退出前）统一追加为一条 user 消息。
fn apply_outcome(
    cfg: &RunCfg,
    lang: Lang,
    messages: &mut Vec<Message>,
    pending_images: &mut Vec<ImageData>,
    call: &ToolCall,
    duration: Duration,
    outcome: CallOutcome,
) -> Applied {
    match outcome {
        CallOutcome::Done(mut result) if result.request.is_some() => {
            let mut req = result.request.take().expect("已判空");
            req.tool_call_id = call.id.clone();
            // 提前退出前先 flush 已收集的图片：文本已告诉模型「图像在紧随其后的消息里」。
            flush_images(&cfg.on_event, messages, pending_images);
            Applied::NeedsInput(req)
        }
        CallOutcome::Done(result) => {
            let ToolResult { text, images, .. } = result;
            let text = truncate_middle(&text, TOOL_RESULT_MAX_CHARS, truncate_marker(lang));
            emit_with(&cfg.on_event, || Event::ToolExecEnd {
                name: call.name.clone(),
                call_id: call.id.clone(),
                duration,
                success: true,
                result: text.clone(),
                error: None,
            });
            append_message(&cfg.on_event, messages, Message::tool(&call.id, text));
            pending_images.extend(images);
            Applied::Continue
        }
        CallOutcome::Failed(err_text) => {
            let event_error =
                truncate_middle(&err_text, TOOL_RESULT_MAX_CHARS, truncate_marker(lang));
            emit_with(&cfg.on_event, || Event::ToolExecEnd {
                name: call.name.clone(),
                call_id: call.id.clone(),
                duration,
                success: false,
                result: String::new(),
                error: Some(event_error),
            });
            let full = format!(
                "{}{err_text}",
                pick(lang, "工具执行失败: ", "Tool failed: ")
            );
            let capped = truncate_middle(&full, TOOL_RESULT_MAX_CHARS, truncate_marker(lang));
            append_message(&cfg.on_event, messages, Message::tool(&call.id, capped));
            Applied::Continue
        }
        // 取消由调用方统一处理（整批丢弃并退出循环），不会走到落账。
        CallOutcome::Cancelled => Applied::Continue,
    }
}

/// 把本轮暂存的工具图片作为一条 user 消息追加进上下文。
fn flush_images(
    on_event: &Option<EventFn>,
    messages: &mut Vec<Message>,
    pending: &mut Vec<ImageData>,
) {
    if pending.is_empty() {
        return;
    }
    let parts: Vec<Part> = pending
        .drain(..)
        .map(|img| Part::Image {
            mime: img.mime.into(),
            data: img.data,
        })
        .collect();
    append_message(on_event, messages, Message::images(parts));
}

/// 「停下来问人」的收尾：事件序列与 `Outcome` 构造（`Complete` 与 `Outcome` 共用同一份 `Arc`）。
///
/// 不提交、不发 `ToolExecEnd`：缺口留给宿主补答复后重起一次运行时由
/// `normalize_tool_pairs` 补齐。
fn needs_input(
    cfg: &RunCfg,
    req: ExternalInputRequest,
    messages: Vec<Message>,
    usage: Usage,
    cx: &RunCx,
) -> Outcome {
    let context: Arc<[Message]> = Arc::from(messages);
    emit_with(&cfg.on_event, || Event::NeedsInput(req.clone()));
    emit(&cfg.on_event, Event::Complete(context.clone()));
    emit(&cfg.on_event, Event::Stop(StopReason::NeedsInput));
    Outcome::Stopped {
        reason: StopReason::NeedsInput,
        request: Some(req),
        detail: None,
        messages: context,
        usage,
        run_id: cx.run_id().clone(),
    }
}

/// 提交：把 `messages[committed..]` 里除 system 之外的消息逐条写进会话，然后推进游标。
///
/// 只在「这一轮确定成功」之后调用。失败、取消、问人三条路径都不调用，
/// 所以失败的一轮不会在会话里留下脏数据，重试仍是「原样」。
fn commit(
    session: &mut (dyn Session + Send),
    committed: &mut usize,
    messages: &[Message],
) -> Result<(), Error> {
    for msg in &messages[*committed..] {
        if msg.role == Role::System {
            continue; // system 由宿主每轮重建，不入会话，否则会重复
        }
        session.append(msg)?;
    }
    *committed = messages.len();
    Ok(())
}

/// 请求前规范化 tool 调用配对。
///
/// OpenAI 兼容端点里 DeepSeek 这一类对配对是硬校验：assistant 声明的每个
/// `tool_call` 都必须有同 id 的 `role=tool` 回应，`tool` 消息也不许没有出处，
/// 且必须紧跟在对应的 assistant 之后。少一条或错位就整轮 400，会话就此作废。
/// 而错位和孤儿是内核自己会制造的：在第 k 个工具上停下来问人、工具循环中途
/// 取消，后面的调用就没有结果；钩子在工具执行前 `Append` 一条消息，也会把它
/// 插到 assistant 与工具结果之间。
///
/// 所以这里按"assistant 拥有它的工具结果"重排：每个 assistant 后面紧跟其
/// `tool_call` 对应的结果（缺的补一条说明性消息），其余消息保持相对顺序，
/// 无出处的 `tool` 消息丢弃。只作用于请求副本，不改内核 `messages`。
fn normalize_tool_pairs(messages: &[Message], lang: crate::lang::Lang) -> Vec<Message> {
    use std::collections::HashMap;

    let mut results: HashMap<&str, &Message> = HashMap::new();
    for msg in messages {
        if msg.role == Role::Tool
            && let Some(id) = &msg.tool_call_id
        {
            results.entry(id.as_str()).or_insert(msg);
        }
    }

    let mut out: Vec<Message> = Vec::with_capacity(messages.len());
    for msg in messages {
        if msg.role == Role::Tool {
            // 结果统一由所属 assistant 输出，避免落在 assistant 之前或被打断。
            continue;
        }
        out.push(msg.clone());
        if msg.role == Role::Assistant {
            for call in &msg.tool_calls {
                match results.get(call.id.as_str()) {
                    Some(result) => out.push((*result).clone()),
                    None => out.push(Message::tool(
                        &call.id,
                        crate::lang::pick(lang, MISSING_TOOL_RESULT, MISSING_TOOL_RESULT_EN),
                    )),
                }
            }
        }
    }
    out
}

/// 单轮请求的重试上限（额外重发次数，不含首发）。
const MAX_LLM_RETRIES: usize = 2;

/// 一次失败该怎么处置：内核只分三档，不猜业务。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RetryClass {
    /// 网络抖动 / 限流 / 服务端临时故障：原样重发。
    Transient,
    /// 请求本身有问题（欠费、鉴权、模型名错）：交给人决定，不自动重发。
    NeedsUser,
    /// 内核无法理解或不该重试：直接失败。
    Fatal,
}

/// 按错误码语义分档。
///
/// 只认「确定可重试」的一组：408 超时、425 过早、429 限流、5xx 服务端故障，
/// 以及传输层错误与超时。`Protocol`（响应结构不合预期）先给一次机会，因为多半
/// 是流被截断；真正畸形时重试上限会把它变成失败。其余 4xx 一律交给人。
fn retry_class(err: &LlmError) -> RetryClass {
    match err {
        LlmError::Http { status, .. } => match *status {
            408 | 425 | 429 | 500..=599 => RetryClass::Transient,
            400..=499 => RetryClass::NeedsUser,
            _ => RetryClass::Fatal,
        },
        LlmError::Transport(_) | LlmError::Timeout => RetryClass::Transient,
        LlmError::Protocol(_) => RetryClass::Transient,
    }
}

/// 跑一轮：`Transient` 失败原样重发至多 [`MAX_LLM_RETRIES`] 次。
///
/// 重发是立即执行，不在内核里等：退避是宿主的 `Llm` 装饰器的事，内核不睡眠。
async fn round(
    cfg: &RunCfg,
    cx: &RunCx,
    llm: &dyn Llm,
    messages: &[Message],
    tools: &[ToolSpec],
) -> Result<(Message, String, Option<Usage>), Error> {
    let mut attempt = 0usize;
    loop {
        match round_once(cfg, cx, llm, messages, tools).await {
            Ok(ok) => return Ok(ok),
            Err(Error::Llm(e)) => {
                let retry = retry_class(&e) == RetryClass::Transient && attempt < MAX_LLM_RETRIES;
                if !retry {
                    return Err(Error::Llm(e));
                }
                attempt += 1;
                if cx.is_cancelled() {
                    return Err(Error::Cancelled);
                }
            }
            Err(other) => return Err(other),
        }
    }
}

async fn round_once(
    cfg: &RunCfg,
    cx: &RunCx,
    llm: &dyn Llm,
    messages: &[Message],
    tools: &[ToolSpec],
) -> Result<(Message, String, Option<Usage>), Error> {
    let req = ChatRequest {
        model: cfg.model.clone(),
        messages: normalize_tool_pairs(messages, cx.lang()),
        tools: tools.to_vec(),
        temperature: cfg.temperature,
        thinking: cfg.thinking,
        params: cfg.params.clone(),
    };
    let stream_fut = llm.stream(cx, req);
    let mut stream = match select(stream_fut, Box::pin(cx.cancelled())).await {
        Either::Left((res, _)) => res.map_err(|e| {
            if cx.is_cancelled() {
                Error::Cancelled
            } else {
                Error::Llm(e)
            }
        })?,
        Either::Right(_) => return Err(Error::Cancelled),
    };

    let mut acc = MessageAcc::default();
    let mut finish_reason = String::new();
    let mut usage: Option<Usage> = None;
    loop {
        let next = stream.next();
        futures::pin_mut!(next);
        let item = match select(next, Box::pin(cx.cancelled())).await {
            Either::Left((item, _)) => item,
            Either::Right(_) => return Err(Error::Cancelled),
        };
        let Some(chunk) = item else {
            break;
        };
        let chunk = chunk.map_err(|e| {
            if cx.is_cancelled() {
                Error::Cancelled
            } else {
                Error::Llm(e)
            }
        })?;
        match chunk {
            Chunk::Content(s) => {
                acc.push_content(&s);
                emit(&cfg.on_event, Event::ContentDelta(s));
            }
            Chunk::Thinking(s) => {
                acc.push_reasoning(&s);
                emit(&cfg.on_event, Event::ThinkingDelta(s));
            }
            Chunk::ToolCall(delta) => {
                emit_with(&cfg.on_event, || Event::ToolUseDelta(delta.clone()));
                acc.merge_tool_delta(delta);
            }
            Chunk::Done {
                finish_reason: fr,
                usage: u,
            } => {
                finish_reason = fr;
                usage = u;
            }
        }
    }
    if acc.overflow {
        return Err(Error::Llm(LlmError::Protocol(format!(
            "工具调用数量超出单轮上限 {MAX_TOOL_CALLS_PER_TURN}（模型返回了异常的工具索引）"
        ))));
    }
    emit(&cfg.on_event, Event::ThinkingDone);
    Ok((acc.finish(), finish_reason, usage))
}

#[derive(Default)]
struct MessageAcc {
    content: String,
    reasoning: String,
    tool_calls: Vec<Option<ToolCallAcc>>,
    /// 出现越界 index：交由 `round()` 转成协议错误，不静默丢弃。
    overflow: bool,
}

#[derive(Default)]
struct ToolCallAcc {
    id: String,
    name: String,
    arguments: String,
}

impl MessageAcc {
    fn push_content(&mut self, s: &str) {
        self.content.push_str(s);
    }

    fn push_reasoning(&mut self, s: &str) {
        self.reasoning.push_str(s);
    }

    fn merge_tool_delta(&mut self, delta: ToolCallDelta) {
        if delta.index >= MAX_TOOL_CALLS_PER_TURN {
            self.overflow = true;
            return;
        }
        if self.tool_calls.len() <= delta.index {
            self.tool_calls.resize_with(delta.index + 1, || None);
        }
        let slot = self.tool_calls[delta.index].get_or_insert_with(ToolCallAcc::default);
        if let Some(id) = delta.id
            && !id.is_empty()
        {
            slot.id = id;
        }
        if let Some(name) = delta.name
            && !name.is_empty()
        {
            slot.name = name;
        }
        if let Some(arguments) = delta.arguments
            && !arguments.is_empty()
        {
            slot.arguments.push_str(&arguments);
        }
    }

    fn finish(self) -> Message {
        let tool_calls = self
            .tool_calls
            .into_iter()
            .flatten()
            .map(|t| crate::message::ToolCall {
                id: t.id,
                name: t.name,
                arguments: t.arguments.into(),
            })
            .collect();
        Message {
            role: crate::message::Role::Assistant,
            content: if self.content.is_empty() {
                Vec::new()
            } else {
                vec![Part::Text {
                    text: self.content.into(),
                }]
            },
            reasoning: if self.reasoning.is_empty() {
                None
            } else {
                Some(self.reasoning.into())
            },
            tool_calls,
            tool_call_id: None,
        }
    }
}

/// 拼起始消息序列：`system?` + 会话历史 + 首问 + 图片。
///
/// `committed_base` 是「已经算提交」的长度（system 位 + 会话历史）。图片只能并入
/// 未提交区域的末尾 user 消息：一旦那条消息已在会话里，就另起一条，绝不改写已提交消息。
async fn build_messages(
    cfg: &RunCfg,
    history: Vec<Message>,
    committed_base: usize,
) -> Result<Vec<Message>, Error> {
    let mut messages = Vec::new();
    if let Some(system) = &cfg.system
        && !system.is_empty()
    {
        messages.push(Message::system(system.clone()));
    }
    // 显式播种（`history` / `resume`）优先；否则以会话已提交历史为起点，再追加首问。
    if cfg.history.is_empty() {
        messages.extend(history);
    } else {
        messages.extend(cfg.history.iter().cloned());
    }
    if let Some(question) = &cfg.question {
        messages.push(Message::user(question.clone()));
    }
    if !cfg.images.is_empty() {
        let mut parts = Vec::with_capacity(cfg.images.len());
        for path in &cfg.images {
            parts.push(read_image_part(path).await?);
        }
        // 图片是用户输入：末尾正好是未提交的 user 消息就并入，否则另起一条。
        // 不能挂到 assistant / tool 消息上——那会把图片归给错误的一方。
        let last_idx = messages.len().checked_sub(1);
        match last_idx {
            Some(i) if messages[i].role == Role::User && i >= committed_base => {
                messages[i].content.extend(parts);
            }
            _ => messages.push(Message::images(parts)),
        }
    }
    Ok(messages)
}

/// 读取并编码图片。native 下走阻塞线程池：图片可达数兆，在 async 线程上做
/// 文件 IO 会阻塞执行器（CLI 用的就是单线程运行时）。
async fn read_image_part(path: &std::path::Path) -> Result<Part, Error> {
    let mime = mime_by_ext(path);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let owned = path.to_path_buf();
        let display = path.display().to_string();
        let data = tokio::task::spawn_blocking(move || {
            std::fs::read(&owned).map(|bytes| base64_encode(&bytes))
        })
        .await
        .map_err(|e| Error::Config(format!("读取图片 {display} 失败: {e}")))?
        .map_err(|e| Error::Config(format!("读取图片 {display} 失败: {e}")))?;
        Ok(Part::Image {
            mime: mime.into(),
            data: data.into(),
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        let data = std::fs::read(path)
            .map_err(|e| Error::Config(format!("读取图片 {} 失败: {e}", path.display())))?;
        Ok(Part::Image {
            mime: mime.into(),
            data: base64_encode(&data).into(),
        })
    }
}

fn parse_args(raw: &str) -> Result<Value, serde_json::Error> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    serde_json::from_str(trimmed)
}

fn mime_by_ext(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("bmp") => "image/bmp",
        _ => "image/jpeg",
    }
}

/// 未注入 `Llm` 时构建内置客户端；关闭 `openai` feature 时该路径不可用。
#[cfg(feature = "openai")]
fn default_llm(
    model: String,
    base_url: Option<String>,
    api_key: Option<String>,
    timeout: Duration,
    thinking: bool,
    echo_reasoning: bool,
) -> Result<Box<dyn Llm>, Error> {
    let base = base_url.unwrap_or_else(|| env_or("RATOM_BASE_URL", DEFAULT_BASE_URL));
    let key = api_key.unwrap_or_else(|| env_or("RATOM_API_KEY", DEFAULT_API_KEY));
    Ok(Box::new(
        OpenAi::new(model)
            .base_url(base)
            .api_key(key)
            .timeout(timeout)
            .thinking(thinking)
            .echo_reasoning(echo_reasoning),
    ))
}

/// 未注入 `Llm` 且未启用内置客户端：明确报错，而不是静默降级。
#[cfg(not(feature = "openai"))]
fn default_llm(
    _model: String,
    _base_url: Option<String>,
    _api_key: Option<String>,
    _timeout: Duration,
    _thinking: bool,
    _echo_reasoning: bool,
) -> Result<Box<dyn Llm>, Error> {
    Err(Error::Config(
        "未启用内置 OpenAI 客户端（feature \"openai\" 已关闭），请用 .llm(...) 注入自定义实现"
            .to_string(),
    ))
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn default_model() -> String {
    env_or("RATOM_MODEL", DEFAULT_MODEL)
}

#[cfg(test)]
mod tests {
    // 测试辅助（GateLlm、MockLlm::on_call 等）被不同 feature 组合下的测试使用：
    // 关掉 control 时它们确实没人调用，但删掉会让默认组合编译不过。
    #![allow(dead_code)]

    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    #[cfg(feature = "control")]
    use std::sync::atomic::{AtomicBool, Ordering};

    use async_trait::async_trait;
    use serde_json::json;

    use crate::context::Cancel;
    use crate::error::LlmError;
    use crate::hook::{AbortReason, AfterLlm, BeforeLlm, HookResult, LoopHook};
    use crate::llm::LlmStream;
    use crate::message::{Role, ToolCallDelta};
    #[cfg(feature = "control")]
    use crate::runtime::{RunHandle, Status};
    use crate::tools::Bash;

    // ── mock 基础设施 ──

    type Callback = Arc<dyn Fn(usize, &ChatRequest) + Send + Sync>;

    struct MockInner {
        rounds: VecDeque<Vec<Result<Chunk, LlmError>>>,
        requests: Vec<ChatRequest>,
        on_call: Option<Callback>,
    }

    #[derive(Clone)]
    struct MockLlm {
        inner: Arc<Mutex<MockInner>>,
    }

    impl MockLlm {
        fn new(rounds: Vec<Vec<Chunk>>) -> Self {
            Self::from_results(
                rounds
                    .into_iter()
                    .map(|r| r.into_iter().map(Ok).collect())
                    .collect(),
            )
        }

        fn from_results(rounds: Vec<Vec<Result<Chunk, LlmError>>>) -> Self {
            Self {
                inner: Arc::new(Mutex::new(MockInner {
                    rounds: rounds.into(),
                    requests: Vec::new(),
                    on_call: None,
                })),
            }
        }

        fn on_call(self, f: impl Fn(usize, &ChatRequest) + Send + Sync + 'static) -> Self {
            self.inner.lock().unwrap().on_call = Some(Arc::new(f));
            self
        }

        fn requests(&self) -> Vec<ChatRequest> {
            self.inner.lock().unwrap().requests.clone()
        }

        fn call_count(&self) -> usize {
            self.inner.lock().unwrap().requests.len()
        }
    }

    #[async_trait]
    impl Llm for MockLlm {
        async fn stream(&self, _cx: &RunCx, req: ChatRequest) -> Result<LlmStream, LlmError> {
            let (round, idx, cb) = {
                let mut st = self.inner.lock().unwrap();
                let idx = st.requests.len();
                st.requests.push(req.clone());
                let round = st.rounds.pop_front();
                let cb = st.on_call.clone();
                (round, idx, cb)
            };
            if let Some(f) = cb {
                f(idx, &req);
            }
            match round {
                Some(round) => Ok(Box::pin(futures::stream::iter(round))),
                None => Err(LlmError::Protocol("mock 脚本已耗尽".into())),
            }
        }
    }

    /// 发起请求后流永不产出（模拟长时间等待模型）。
    #[derive(Clone)]
    struct PendingLlm {
        started: Arc<tokio::sync::Notify>,
        calls: Arc<Mutex<usize>>,
    }

    impl PendingLlm {
        fn new() -> Self {
            Self {
                started: Arc::new(tokio::sync::Notify::new()),
                calls: Arc::new(Mutex::new(0)),
            }
        }
    }

    #[async_trait]
    impl Llm for PendingLlm {
        async fn stream(&self, _cx: &RunCx, _req: ChatRequest) -> Result<LlmStream, LlmError> {
            *self.calls.lock().unwrap() += 1;
            self.started.notify_one();
            Ok(Box::pin(futures::stream::pending()))
        }
    }

    /// 请求进入后等待闸门放行，再返回固定答案（用于观察运行中状态）。
    #[derive(Clone)]
    struct GateLlm {
        gate: Arc<tokio::sync::Semaphore>,
        started: Arc<tokio::sync::Notify>,
        text: &'static str,
    }

    #[async_trait]
    impl Llm for GateLlm {
        async fn stream(&self, _cx: &RunCx, _req: ChatRequest) -> Result<LlmStream, LlmError> {
            self.started.notify_one();
            let _permit = self
                .gate
                .acquire()
                .await
                .map_err(|e| LlmError::Transport(e.to_string()))?;
            Ok(Box::pin(futures::stream::iter(
                content_chunks(self.text).into_iter().map(Ok),
            )))
        }
    }

    fn content_chunks(text: &str) -> Vec<Chunk> {
        vec![
            Chunk::Content(text.to_string()),
            Chunk::Done {
                finish_reason: "stop".into(),
                usage: None,
            },
        ]
    }

    fn tool_chunks(id: &str, name: &str, args: &str) -> Vec<Chunk> {
        vec![
            Chunk::ToolCall(ToolCallDelta {
                index: 0,
                id: Some(id.into()),
                name: Some(name.into()),
                arguments: Some(args.into()),
            }),
            Chunk::Done {
                finish_reason: "tool_calls".into(),
                usage: None,
            },
        ]
    }

    fn ev_kind(ev: &Event) -> &'static str {
        match ev {
            Event::ThinkingDelta(_) => "thinking_delta",
            Event::ContentDelta(_) => "content_delta",
            Event::ToolUseDelta(_) => "tool_use_delta",
            Event::ThinkingDone => "thinking_done",
            Event::TokenUsage { .. } => "token_usage",
            Event::LoopEnd { .. } => "loop_end",
            Event::ToolExecStart { .. } => "tool_exec_start",
            Event::ToolExecEnd { .. } => "tool_exec_end",
            Event::MessageAppended(_) => "message_appended",
            Event::NeedsInput(_) => "needs_input",
            Event::FinalAnswer(_) => "final_answer",
            Event::Stop(_) => "stop",
            Event::Complete(_) => "complete",
        }
    }

    fn ev_kinds(events: &[Event]) -> Vec<&'static str> {
        events.iter().map(ev_kind).collect()
    }

    type EventSink = Arc<Mutex<Vec<Event>>>;

    fn recorder() -> (EventSink, impl Fn(Event) + Send + Sync + 'static) {
        let events: EventSink = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        (events, move |ev| sink.lock().unwrap().push(ev))
    }

    struct EchoTool {
        called: Arc<Mutex<Option<String>>>,
    }

    impl EchoTool {
        fn new() -> (Self, Arc<Mutex<Option<String>>>) {
            let called = Arc::new(Mutex::new(None));
            (
                Self {
                    called: called.clone(),
                },
                called,
            )
        }
    }

    #[async_trait]
    impl Tool for EchoTool {
        fn name(&self) -> &str {
            "echo"
        }
        fn description(&self, _lang: Lang) -> &str {
            "回显文本"
        }
        fn parameters(&self, _lang: Lang) -> Value {
            json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"]
            })
        }
        async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            *self.called.lock().unwrap() = Some(text.clone());
            Ok(ToolResult::text(text))
        }
    }

    struct FailTool;

    #[async_trait]
    impl Tool for FailTool {
        fn name(&self) -> &str {
            "fail"
        }
        fn description(&self, _lang: Lang) -> &str {
            "总是失败"
        }
        fn parameters(&self, _lang: Lang) -> Value {
            json!({"type": "object"})
        }
        async fn execute(&self, _cx: &RunCx, _args: Value) -> Result<ToolResult, BoxError> {
            Err("命令退出码 3".into())
        }
    }

    struct PermissionTool;

    #[async_trait]
    impl Tool for PermissionTool {
        fn name(&self) -> &str {
            "ask_permission"
        }
        fn description(&self, _lang: Lang) -> &str {
            "请求安全授权（停下来等宿主决定）"
        }
        fn parameters(&self, _lang: Lang) -> Value {
            json!({"type": "object", "properties": {"action": {"type": "string"}}})
        }
        async fn execute(&self, _cx: &RunCx, args: Value) -> Result<ToolResult, BoxError> {
            Ok(ToolResult::needs_input(ExternalInputRequest::new(
                "ask_permission",
                args,
                json!({"scope": "sandbox"}),
            )))
        }
    }

    type BeforeFn = Arc<dyn for<'a> Fn(usize, &BeforeLlm<'a>) -> HookResult + Send + Sync>;
    type AfterFn = Arc<dyn for<'a> Fn(usize, &AfterLlm<'a>) -> HookResult + Send + Sync>;
    type AbortFn = Arc<dyn Fn(&RunCx, AbortReason) + Send + Sync>;

    struct FnHook {
        tag: &'static str,
        prio: i32,
        log: Arc<Mutex<Vec<String>>>,
        before_f: Option<BeforeFn>,
        after_f: Option<AfterFn>,
        abort_f: Option<AbortFn>,
    }

    impl FnHook {
        fn new(tag: &'static str, prio: i32, log: Arc<Mutex<Vec<String>>>) -> Self {
            Self {
                tag,
                prio,
                log,
                before_f: None,
                after_f: None,
                abort_f: None,
            }
        }

        fn before(
            mut self,
            f: impl for<'a> Fn(usize, &BeforeLlm<'a>) -> HookResult + Send + Sync + 'static,
        ) -> Self {
            self.before_f = Some(Arc::new(f));
            self
        }

        fn after(
            mut self,
            f: impl for<'a> Fn(usize, &AfterLlm<'a>) -> HookResult + Send + Sync + 'static,
        ) -> Self {
            self.after_f = Some(Arc::new(f));
            self
        }

        fn on_abort(mut self, f: impl Fn(&RunCx, AbortReason) + Send + Sync + 'static) -> Self {
            self.abort_f = Some(Arc::new(f));
            self
        }
    }

    #[async_trait]
    impl LoopHook for FnHook {
        fn priority(&self) -> i32 {
            self.prio
        }

        async fn before_llm(&self, _cx: &RunCx, input: &BeforeLlm<'_>) -> HookResult {
            self.log
                .lock()
                .unwrap()
                .push(format!("before:{}:{}", self.tag, input.iteration));
            match &self.before_f {
                Some(f) => f(input.iteration, input),
                None => HookResult::Continue,
            }
        }

        async fn after_llm(&self, _cx: &RunCx, input: &AfterLlm<'_>) -> HookResult {
            self.log
                .lock()
                .unwrap()
                .push(format!("after:{}:{}", self.tag, input.iteration));
            match &self.after_f {
                Some(f) => f(input.iteration, input),
                None => HookResult::Continue,
            }
        }

        async fn abort(&self, cx: &RunCx, reason: AbortReason) {
            self.log.lock().unwrap().push(format!("abort:{}", self.tag));
            if let Some(f) = &self.abort_f {
                f(cx, reason);
            }
        }
    }

    #[cfg(feature = "control")]
    async fn wait_status(handle: &RunHandle, want: Status) {
        for _ in 0..500 {
            if handle.status() == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        panic!("等待状态 {want:?} 超时，当前 {:?}", handle.status());
    }

    fn full_texts(msgs: &[Message]) -> Vec<(Role, String)> {
        msgs.iter().map(|m| (m.role, m.text())).collect()
    }

    // ── 事件序列基线（DESIGN.md 5.3）──

    #[tokio::test]
    async fn message_appended_stream_rebuilds_exact_context() {
        let (echo, _called) = EchoTool::new();
        let mock = MockLlm::new(vec![
            tool_chunks("call_1", "echo", r#"{"text":"hi"}"#),
            content_chunks("done"),
        ]);
        let (events, sink) = recorder();
        let mut session = MemorySession::default();
        let out = Agent::ask("hello")
            .system("sys")
            .tool(echo)
            .llm(mock.clone())
            .on_event(sink)
            .run_with(&mut session)
            .await
            .unwrap();

        // 事件只播事务内新增的条目：起始的 system 与首问不在其中。
        let events = events.lock().unwrap();
        let appended: Vec<Message> = events
            .iter()
            .filter_map(|e| match e {
                Event::MessageAppended(m) => Some(m.as_ref().clone()),
                _ => None,
            })
            .collect();
        assert!(
            appended.iter().all(|m| m.role != Role::System),
            "system 不入会话也不广播"
        );
        assert_eq!(appended.last().unwrap().text(), "done");
        assert_eq!(appended.iter().filter(|m| m.role == Role::Tool).count(), 1);

        // 会话里是已提交的全部对话（除 system）；再加上 system 就是终局上下文。
        let committed = session.get().unwrap();
        assert_eq!(committed.len(), out.messages().len() - 1);
        assert_eq!(committed[0].role, Role::User);
        assert_eq!(committed[0].text(), "hello");
        assert_eq!(&out.messages()[1..], committed.as_slice());
    }

    #[tokio::test]
    async fn golden_tool_loop_event_sequence() {
        let (echo, called) = EchoTool::new();
        let mock = MockLlm::new(vec![
            tool_chunks("call_1", "echo", r#"{"text":"hi"}"#),
            content_chunks("done"),
        ]);
        let (events, sink) = recorder();
        let out = Agent::ask("hello")
            .system("sys")
            .tool(echo)
            .llm(mock.clone())
            .max_iterations(3)
            .on_event(sink)
            .run()
            .await
            .unwrap();

        assert_eq!(out.answer(), Some("done"));
        assert_eq!(out.stop(), StopReason::Finished);
        assert!(out.request().is_none());
        assert_eq!(*called.lock().unwrap(), Some("hi".to_string()));
        assert_eq!(mock.call_count(), 2);

        let events = events.lock().unwrap();
        assert_eq!(
            ev_kinds(&events),
            vec![
                "tool_use_delta",
                "thinking_done",
                "token_usage",
                "message_appended",
                "stop",
                "tool_exec_start",
                "tool_exec_end",
                "message_appended",
                "loop_end",
                "content_delta",
                "thinking_done",
                "token_usage",
                "message_appended",
                "final_answer",
                "complete",
                "stop",
            ]
        );
        assert!(matches!(events[4], Event::Stop(StopReason::ToolLoop)));
        assert!(matches!(&events[13], Event::FinalAnswer(t) if t == "done"));
        assert!(matches!(events[15], Event::Stop(StopReason::Finished)));
        match &events[5] {
            Event::ToolExecStart {
                name,
                call_id,
                args,
            } => {
                assert_eq!(name, "echo");
                assert_eq!(call_id, "call_1");
                assert_eq!(args, &json!({"text": "hi"}));
            }
            other => panic!("意外事件: {other:?}"),
        }
        match &events[6] {
            Event::ToolExecEnd {
                name,
                call_id,
                success,
                result,
                error,
                ..
            } => {
                assert_eq!(name, "echo");
                assert_eq!(call_id, "call_1");
                assert!(*success);
                assert_eq!(result, "hi");
                assert!(error.is_none());
            }
            other => panic!("意外事件: {other:?}"),
        }
        // 工具结束后上下文只经 MessageAppended 逐条增长，不再有全量快照事件。
        match &events[7] {
            Event::MessageAppended(m) => {
                assert_eq!(m.role, Role::Tool);
                assert_eq!(m.text(), "hi");
            }
            other => panic!("意外事件: {other:?}"),
        }
        match &events[14] {
            Event::Complete(ms) => {
                assert_eq!(ms.len(), 5);
                assert_eq!(ms, out.messages());
            }
            other => panic!("意外事件: {other:?}"),
        }

        // 请求内容：第 1 轮带工具定义；第 2 轮带 assistant 工具调用与配对 tool 结果
        let reqs = mock.requests();
        assert_eq!(reqs[0].messages.len(), 2);
        assert_eq!(
            full_texts(&reqs[0].messages),
            vec![
                (Role::System, "sys".to_string()),
                (Role::User, "hello".to_string()),
            ]
        );
        assert_eq!(reqs[0].tools.len(), 1);
        assert_eq!(reqs[0].tools[0].name, "echo");
        assert_eq!(reqs[1].messages.len(), 4);
        assert_eq!(reqs[1].messages[2].role, Role::Assistant);
        assert_eq!(reqs[1].messages[2].tool_calls.len(), 1);
        assert_eq!(reqs[1].messages[2].tool_calls[0].id, "call_1");
        assert_eq!(reqs[1].messages[2].tool_calls[0].name, "echo");
        assert_eq!(
            reqs[1].messages[2].tool_calls[0].arguments.as_ref(),
            r#"{"text":"hi"}"#
        );
        assert_eq!(reqs[1].messages[3].role, Role::Tool);
        assert_eq!(reqs[1].messages[3].tool_call_id.as_deref(), Some("call_1"));
        assert_eq!(reqs[1].messages[3].text(), "hi");
    }

    #[tokio::test]
    async fn golden_baseline_matches_design_5_3() {
        let (echo, _) = EchoTool::new();
        let mock = MockLlm::new(vec![
            tool_chunks("call_1", "echo", r#"{"text":"hi"}"#),
            content_chunks("done"),
        ]);
        let (events, sink) = recorder();
        Agent::ask("hello")
            .tool(echo)
            .llm(mock)
            .on_event(sink)
            .run()
            .await
            .unwrap();
        let events = events.lock().unwrap();
        // 剔除流式增量与 thinking_done，剩余序列与 DESIGN.md 5.3 基线逐项一致
        let baseline: Vec<&str> = ev_kinds(&events)
            .into_iter()
            .filter(|k| {
                !matches!(
                    *k,
                    "thinking_done" | "thinking_delta" | "content_delta" | "tool_use_delta"
                )
            })
            .collect();
        assert_eq!(
            baseline,
            vec![
                "token_usage",
                "message_appended",
                "stop",
                "tool_exec_start",
                "tool_exec_end",
                "message_appended",
                "loop_end",
                "token_usage",
                "message_appended",
                "final_answer",
                "complete",
                "stop",
            ]
        );
    }

    #[tokio::test]
    async fn golden_streaming_tail_and_accumulation() {
        let usage = Usage {
            prompt_tokens: 10,
            completion_tokens: 2,
            total_tokens: 12,
        };
        let mock = MockLlm::new(vec![vec![
            Chunk::Content("hel".into()),
            Chunk::Thinking("think".into()),
            Chunk::Content("lo".into()),
            Chunk::Done {
                finish_reason: "stop".into(),
                usage: Some(usage),
            },
        ]]);
        let (events, sink) = recorder();
        let out = Agent::ask("hi")
            .llm(mock)
            .on_event(sink)
            .run()
            .await
            .unwrap();

        assert_eq!(out.answer(), Some("hello"));
        assert_eq!(out.usage(), usage);
        let events = events.lock().unwrap();
        assert_eq!(
            ev_kinds(&events),
            vec![
                "content_delta",
                "thinking_delta",
                "content_delta",
                "thinking_done",
                "token_usage",
                "message_appended",
                "final_answer",
                "complete",
                "stop",
            ]
        );
        match &events[1] {
            Event::ThinkingDelta(t) => assert_eq!(t, "think"),
            other => panic!("意外事件: {other:?}"),
        }
        match &events[4] {
            Event::TokenUsage {
                iteration,
                usage: u,
                ..
            } => {
                assert_eq!(*iteration, 0);
                assert_eq!(*u, Some(usage));
            }
            other => panic!("意外事件: {other:?}"),
        }
        let msgs = out.messages();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[1].role, Role::Assistant);
        assert_eq!(msgs[1].text(), "hello");
        assert_eq!(msgs[1].reasoning.as_deref(), Some("think"));
    }

    #[tokio::test]
    async fn tool_call_deltas_merge_by_index() {
        let mock = MockLlm::new(vec![
            vec![
                Chunk::ToolCall(ToolCallDelta {
                    index: 0,
                    id: Some("call_a".into()),
                    name: Some("echo".into()),
                    arguments: Some(r#"{"text":"#.into()),
                }),
                Chunk::ToolCall(ToolCallDelta {
                    index: 0,
                    id: None,
                    name: None,
                    arguments: Some(r#""a"}"#.into()),
                }),
                Chunk::ToolCall(ToolCallDelta {
                    index: 1,
                    id: Some("call_b".into()),
                    name: Some("echo".into()),
                    arguments: Some(r#"{"text":"b"}"#.into()),
                }),
                Chunk::Done {
                    finish_reason: "tool_calls".into(),
                    usage: None,
                },
            ],
            content_chunks("done"),
        ]);
        let (echo, called) = EchoTool::new();
        let (events, sink) = recorder();
        let out = Agent::ask("hi")
            .tool(echo)
            .llm(mock.clone())
            .on_event(sink)
            .run()
            .await
            .unwrap();
        assert_eq!(out.answer(), Some("done"));
        assert_eq!(*called.lock().unwrap(), Some("b".to_string()));

        let reqs = mock.requests();
        let calls = &reqs[1].messages[1].tool_calls;
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id, "call_a");
        assert_eq!(calls[0].arguments.as_ref(), r#"{"text":"a"}"#);
        assert_eq!(calls[1].id, "call_b");
        assert_eq!(calls[1].arguments.as_ref(), r#"{"text":"b"}"#);
        assert_eq!(reqs[1].messages[2].tool_call_id.as_deref(), Some("call_a"));
        assert_eq!(reqs[1].messages[2].text(), "a");
        assert_eq!(reqs[1].messages[3].tool_call_id.as_deref(), Some("call_b"));
        assert_eq!(reqs[1].messages[3].text(), "b");

        let events = events.lock().unwrap();
        let deltas = ev_kinds(&events)
            .into_iter()
            .filter(|k| *k == "tool_use_delta")
            .count();
        assert_eq!(deltas, 3);
    }

    // ── 输入构造：system / images / history / resume ──

    #[tokio::test]
    async fn system_images_and_tool_specs() {
        let img = std::env::temp_dir().join(format!("ratom-test-{}.png", new_run_id()));
        let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0, 0];
        std::fs::write(&img, &png).unwrap();

        let mock = MockLlm::new(vec![content_chunks("ok")]);
        let out = Agent::ask("看图说话")
            .use_zh()
            .system("你是测试助手")
            .tool(Bash::new())
            .image(img.clone())
            .llm(mock.clone())
            .model("m")
            .temperature(0.2)
            .thinking(false)
            .run()
            .await
            .unwrap();
        let _ = std::fs::remove_file(&img);

        assert_eq!(out.answer(), Some("ok"));
        let reqs = mock.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].model, "m");
        assert_eq!(reqs[0].temperature, 0.2);
        assert!(!reqs[0].thinking);

        let msgs = &reqs[0].messages;
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, Role::System);
        // 系统提示词只含用户自定义内容，工具清单走 tools 协议字段
        assert_eq!(msgs[0].text(), "你是测试助手");
        assert_eq!(msgs[1].role, Role::User);
        assert_eq!(msgs[1].content.len(), 2);
        match &msgs[1].content[1] {
            Part::Image { mime, data } => {
                assert_eq!(mime.as_ref(), "image/png");
                assert_eq!(data.as_ref(), base64_encode(&png));
            }
            other => panic!("意外内容片段: {other:?}"),
        }
        let tools = &reqs[0].tools;
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "bash");
        assert!(
            tools[0]
                .description
                .starts_with("在 shell 中执行命令，返回标准输出与标准错误"),
            "bash 描述首行应说明这是什么: {}",
            tools[0].description
        );
    }

    #[tokio::test]
    async fn model_params_reach_each_chat_request() {
        let mock = MockLlm::new(vec![content_chunks("ok")]);
        let params = ModelParams {
            max_tokens: Some(32),
            top_p: Some(0.9),
            top_k: Some(20),
            seed: Some(7),
            stop: vec!["\n".to_string()],
            presence_penalty: Some(0.1),
            frequency_penalty: Some(-0.2),
        };
        Agent::ask("hi")
            .params(params.clone())
            .llm(mock.clone())
            .run()
            .await
            .unwrap();

        let reqs = mock.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].params, params);

        // 未调用 `.params(..)` 时是全缺省，不影响既有请求构造。
        let mock2 = MockLlm::new(vec![content_chunks("ok")]);
        Agent::ask("hi")
            .llm(mock2.clone())
            .run()
            .await
            .unwrap();
        assert_eq!(mock2.requests()[0].params, ModelParams::default());
    }

    #[tokio::test]
    async fn missing_image_file_is_config_error() {
        let mock = MockLlm::new(vec![content_chunks("never")]);
        let err = Agent::ask("hi")
            .image("/nonexistent/ratom/not-here.png")
            .llm(mock.clone())
            .run()
            .await
            .unwrap_err();
        assert!(matches!(err.error(), Error::Config(_)));
        assert_eq!(mock.call_count(), 0);
    }

    #[tokio::test]
    async fn history_is_prepended_before_question() {
        let mock = MockLlm::new(vec![content_chunks("ok")]);
        let history = vec![
            Message::user("上一轮问题"),
            Message {
                role: Role::Assistant,
                content: vec![Part::Text {
                    text: "上一轮回答".into(),
                }],
                reasoning: None,
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
        ];
        Agent::ask("当前问题")
            .history(history)
            .llm(mock.clone())
            .run()
            .await
            .unwrap();
        let reqs = mock.requests();
        assert_eq!(
            full_texts(&reqs[0].messages),
            vec![
                (Role::User, "上一轮问题".to_string()),
                (Role::Assistant, "上一轮回答".to_string()),
                (Role::User, "当前问题".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn resume_uses_given_messages_without_question() {
        let mock = MockLlm::new(vec![content_chunks("继续完成")]);
        let history = vec![
            Message::user("hi"),
            assistant_with_calls(&["call_1"]),
            Message::tool("call_1", "已授权"),
        ];
        let out = Agent::resume(history.clone())
            .llm(mock.clone())
            .run()
            .await
            .unwrap();
        assert_eq!(out.answer(), Some("继续完成"));
        assert_eq!(mock.requests()[0].messages, history);
        assert_eq!(out.messages().len(), 4);
    }

    #[tokio::test]
    async fn resume_with_image_appends_user_message_instead_of_patching_assistant() {
        let path =
            std::env::temp_dir().join(format!("ratom-resume-img-{}.png", std::process::id()));
        std::fs::write(&path, b"\x89PNG\r\n").unwrap();
        let mock = MockLlm::new(vec![content_chunks("ok")]);
        let history = vec![
            Message::user("看图"),
            Message {
                role: Role::Assistant,
                content: vec![Part::Text {
                    text: "要我做什么".into(),
                }],
                reasoning: None,
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
        ];
        Agent::resume(history)
            .image(path.clone())
            .llm(mock.clone())
            .run()
            .await
            .unwrap();
        let msgs = &mock.requests()[0].messages;
        assert_eq!(msgs[1].role, Role::Assistant);
        assert!(
            msgs[1]
                .content
                .iter()
                .all(|p| matches!(p, Part::Text { .. })),
            "assistant 消息不得被塞进图片: {:?}",
            msgs[1].content
        );
        let last = msgs.last().unwrap();
        assert_eq!(last.role, Role::User, "图片应落在新增的 user 消息上");
        assert!(last.content.iter().any(|p| matches!(p, Part::Image { .. })));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn tool_index_beyond_limit_is_protocol_error() {
        let mock = MockLlm::new(vec![vec![
            Chunk::ToolCall(ToolCallDelta {
                index: 9999,
                id: Some("call_x".into()),
                name: Some("bash".into()),
                arguments: Some("{}".into()),
            }),
            Chunk::Done {
                finish_reason: "tool_calls".into(),
                usage: None,
            },
        ]]);
        let err = Agent::ask("跑一下")
            .llm(mock.clone())
            .run()
            .await
            .unwrap_err();
        assert!(
            matches!(err.error(), Error::Llm(LlmError::Protocol(_))),
            "越界工具索引应转为协议错误，得到 {err:?}"
        );
        // 协议错误按设计先重试（多为流被截断），用尽 MAX_LLM_RETRIES 才判死；
        // 全程没有进入第二轮循环，只重发了同一个请求。
        assert_eq!(mock.call_count(), MAX_LLM_RETRIES + 1, "只应重发首轮请求");
    }

    fn assistant_with_calls(ids: &[&str]) -> Message {
        Message {
            role: Role::Assistant,
            content: Vec::new(),
            reasoning: None,
            tool_calls: ids
                .iter()
                .map(|id| crate::message::ToolCall {
                    id: (*id).to_string(),
                    name: "bash".to_string(),
                    arguments: "{}".into(),
                })
                .collect(),
            tool_call_id: None,
        }
    }

    #[test]
    fn normalize_backfills_orphan_calls_and_drops_orphan_results() {
        let msgs = vec![
            Message::user("开始"),
            // call_a 有结果，call_b 没有 → 必须补
            assistant_with_calls(&["call_a", "call_b"]),
            Message::tool("call_a", "结果"),
            // 无出处的结果 → 必须丢，否则端点拒绝整轮
            Message::tool("ghost", "凭空出现"),
            Message::user("继续"),
        ];
        let out = normalize_tool_pairs(&msgs, crate::lang::Lang::Zh);
        let roles: Vec<Role> = out.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![
                Role::User,
                Role::Assistant,
                Role::Tool,
                Role::Tool,
                Role::User
            ],
            "补齐应紧跟 assistant 与已有结果之后，无出处的结果应消失: {out:?}"
        );
        assert_eq!(out[2].tool_call_id.as_deref(), Some("call_a"));
        assert_eq!(out[3].tool_call_id.as_deref(), Some("call_b"));
        assert_eq!(out[3].text(), MISSING_TOOL_RESULT);
    }

    #[test]
    fn normalize_leaves_paired_history_untouched() {
        let msgs = vec![
            Message::user("开始"),
            assistant_with_calls(&["c1"]),
            Message::tool("c1", "输出"),
            Message::user("继续"),
        ];
        assert_eq!(normalize_tool_pairs(&msgs, crate::lang::Lang::Zh), msgs);
    }

    #[tokio::test]
    async fn orphan_tool_call_is_backfilled_in_actual_request() {
        let mock = MockLlm::new(vec![content_chunks("ok")]);
        let history = vec![
            Message::user("跑两个命令"),
            assistant_with_calls(&["call_1", "call_2"]),
            Message::tool("call_1", "第一个的结果"),
        ];
        Agent::resume(history)
            .llm(mock.clone())
            .run()
            .await
            .unwrap();
        let sent = &mock.requests()[0].messages;
        assert_eq!(sent.len(), 4, "缺结果的调用必须补一条: {sent:?}");
        assert_eq!(sent[3].role, Role::Tool);
        assert_eq!(sent[3].tool_call_id.as_deref(), Some("call_2"));
        assert!(!sent[3].text().is_empty());
    }

    #[test]
    fn base64_encode_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(
            base64_encode(&[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n']),
            "iVBORw0KGgo="
        );
    }

    #[test]
    fn parse_args_handles_empty_invalid_and_valid() {
        assert_eq!(parse_args("").unwrap(), json!({}));
        assert_eq!(parse_args("   ").unwrap(), json!({}));
        assert_eq!(
            parse_args(r#"{"text":"hi"}"#).unwrap(),
            json!({"text": "hi"})
        );
        assert!(parse_args("{bad").is_err());
    }

    #[test]
    fn mime_by_ext_maps_known_and_falls_back_to_jpeg() {
        use std::path::Path;
        assert_eq!(mime_by_ext(Path::new("a.png")), "image/png");
        assert_eq!(mime_by_ext(Path::new("a.PNG")), "image/png");
        assert_eq!(mime_by_ext(Path::new("a.webp")), "image/webp");
        assert_eq!(mime_by_ext(Path::new("a.gif")), "image/gif");
        assert_eq!(mime_by_ext(Path::new("a.bmp")), "image/bmp");
        assert_eq!(mime_by_ext(Path::new("a.jpg")), "image/jpeg");
        assert_eq!(mime_by_ext(Path::new("a")), "image/jpeg");
    }

    // ── 工具错误回传 ──

    #[tokio::test]
    async fn unknown_tool_error_returned_to_model_without_system_prompt() {
        let (echo, _) = EchoTool::new();
        let mock = MockLlm::new(vec![
            tool_chunks("call_1", "ghost", r#"{"text":"hi"}"#),
            content_chunks("done"),
        ]);
        let (events, sink) = recorder();
        let out = Agent::ask("hi")
            .use_zh()
            .tool(echo)
            .llm(mock.clone())
            .max_iterations(3)
            .on_event(sink)
            .run()
            .await
            .unwrap();
        assert_eq!(out.answer(), Some("done"));

        let reqs = mock.requests();
        assert_eq!(reqs[0].messages.len(), 1);
        assert_eq!(reqs[0].messages[0].role, Role::User);
        let tool_msg = reqs[1]
            .messages
            .iter()
            .find(|m| m.role == Role::Tool)
            .expect("应存在 role=tool 的消息");
        assert!(tool_msg.text().contains("未注册工具"));
        assert_eq!(
            tool_msg.text(),
            r#"工具执行失败: ratom: 未注册工具 "ghost""#
        );
        assert_eq!(tool_msg.tool_call_id.as_deref(), Some("call_1"));

        let events = events.lock().unwrap();
        let idx = events
            .iter()
            .position(|e| matches!(e, Event::ToolExecEnd { .. }))
            .expect("应存在 tool_exec_end 事件");
        match &events[idx] {
            Event::ToolExecEnd {
                success,
                result,
                error,
                ..
            } => {
                assert!(!*success);
                assert!(result.is_empty());
                assert_eq!(error.as_deref(), Some(r#"ratom: 未注册工具 "ghost""#));
            }
            other => panic!("意外事件: {other:?}"),
        }
    }

    #[tokio::test]
    async fn invalid_tool_arguments_are_reported_without_calling_tool() {
        let (echo, called) = EchoTool::new();
        let mock = MockLlm::new(vec![
            tool_chunks("call_1", "echo", "{bad"),
            content_chunks("done"),
        ]);
        let (events, sink) = recorder();
        let out = Agent::ask("hi")
            .use_zh()
            .tool(echo)
            .llm(mock.clone())
            .on_event(sink)
            .run()
            .await
            .unwrap();
        assert_eq!(out.answer(), Some("done"));
        assert!(called.lock().unwrap().is_none());

        let tool_msg = &mock.requests()[1].messages[2];
        assert_eq!(tool_msg.role, Role::Tool);
        assert!(tool_msg.text().starts_with("工具执行失败: 参数解析失败: "));

        let events = events.lock().unwrap();
        let start = events
            .iter()
            .position(|e| matches!(e, Event::ToolExecStart { .. }))
            .expect("应存在 tool_exec_start 事件");
        match &events[start] {
            Event::ToolExecStart { args, .. } => assert_eq!(args, &Value::Null),
            other => panic!("意外事件: {other:?}"),
        }
        let idx = events
            .iter()
            .position(|e| matches!(e, Event::ToolExecEnd { .. }))
            .expect("应存在 tool_exec_end 事件");
        match &events[idx] {
            Event::ToolExecEnd { success, error, .. } => {
                assert!(!*success);
                assert!(error.as_deref().unwrap().starts_with("参数解析失败: "));
            }
            other => panic!("意外事件: {other:?}"),
        }
    }

    #[tokio::test]
    async fn empty_tool_arguments_parse_as_empty_object() {
        let (echo, called) = EchoTool::new();
        let mock = MockLlm::new(vec![
            tool_chunks("call_1", "echo", ""),
            content_chunks("done"),
        ]);
        let out = Agent::ask("hi")
            .tool(echo)
            .llm(mock.clone())
            .run()
            .await
            .unwrap();
        assert_eq!(out.answer(), Some("done"));
        assert_eq!(*called.lock().unwrap(), Some(String::new()));
        assert_eq!(mock.requests()[1].messages[2].text(), "");
    }

    #[tokio::test]
    async fn failing_tool_is_reported_as_tool_message() {
        let mock = MockLlm::new(vec![
            tool_chunks("call_1", "fail", "{}"),
            content_chunks("done"),
        ]);
        let (events, sink) = recorder();
        let out = Agent::ask("hi")
            .use_zh()
            .tool(FailTool)
            .llm(mock.clone())
            .on_event(sink)
            .run()
            .await
            .unwrap();
        assert_eq!(out.answer(), Some("done"));
        let tool_msg = &mock.requests()[1].messages[2];
        assert_eq!(tool_msg.role, Role::Tool);
        assert_eq!(tool_msg.tool_call_id.as_deref(), Some("call_1"));
        assert_eq!(tool_msg.text(), "工具执行失败: 命令退出码 3");

        let events = events.lock().unwrap();
        let idx = events
            .iter()
            .position(|e| matches!(e, Event::ToolExecEnd { .. }))
            .expect("应存在 tool_exec_end 事件");
        match &events[idx] {
            Event::ToolExecEnd {
                success,
                result,
                error,
                ..
            } => {
                assert!(!*success);
                assert!(result.is_empty());
                assert_eq!(error.as_deref(), Some("命令退出码 3"));
            }
            other => panic!("意外事件: {other:?}"),
        }
    }

    #[tokio::test]
    async fn tool_specs_are_sorted_by_name() {
        let (echo, _) = EchoTool::new();
        let mock = MockLlm::new(vec![content_chunks("ok")]);
        Agent::ask("hi")
            .tool(echo)
            .tool(Bash::new())
            .llm(mock.clone())
            .run()
            .await
            .unwrap();
        let names: Vec<String> = mock.requests()[0]
            .tools
            .iter()
            .map(|t| t.name.clone())
            .collect();
        assert_eq!(names, vec!["bash", "echo"]);
    }

    #[tokio::test]
    async fn usage_accumulates_across_rounds() {
        let u1 = Usage {
            prompt_tokens: 5,
            completion_tokens: 1,
            total_tokens: 6,
        };
        let u2 = Usage {
            prompt_tokens: 7,
            completion_tokens: 2,
            total_tokens: 9,
        };
        let (echo, _) = EchoTool::new();
        let mock = MockLlm::new(vec![
            vec![
                Chunk::ToolCall(ToolCallDelta {
                    index: 0,
                    id: Some("c1".into()),
                    name: Some("echo".into()),
                    arguments: Some(r#"{"text":"x"}"#.into()),
                }),
                Chunk::Done {
                    finish_reason: "tool_calls".into(),
                    usage: Some(u1),
                },
            ],
            vec![
                Chunk::Content("ok".into()),
                Chunk::Done {
                    finish_reason: "stop".into(),
                    usage: Some(u2),
                },
            ],
        ]);
        let (events, sink) = recorder();
        let out = Agent::ask("hi")
            .tool(echo)
            .llm(mock)
            .on_event(sink)
            .run()
            .await
            .unwrap();
        assert_eq!(
            out.usage(),
            Usage {
                prompt_tokens: 12,
                completion_tokens: 3,
                total_tokens: 15
            }
        );
        let events = events.lock().unwrap();
        let mut iter_usages = Vec::new();
        for ev in events.iter() {
            if let Event::TokenUsage {
                iteration, usage, ..
            } = ev
            {
                iter_usages.push((*iteration, *usage));
            }
        }
        assert_eq!(iter_usages, vec![(0, Some(u1)), (1, Some(u2))]);
    }

    // ── 钩子 ──

    #[tokio::test]
    async fn hooks_run_by_priority_and_abort_returns_aborted() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let reasons: Arc<Mutex<Vec<AbortReason>>> = Arc::new(Mutex::new(Vec::new()));
        let r2 = reasons.clone();
        let hook_a =
            FnHook::new("A", 10, log.clone()).after(|_, _| HookResult::Abort("用户中止".into()));
        let hook_b = FnHook::new("B", 5, log.clone());
        let hook_c = FnHook::new("C", 100, log.clone())
            .on_abort(move |_, reason| r2.lock().unwrap().push(reason));
        let mock = MockLlm::new(vec![content_chunks("好的")]);
        let (events, sink) = recorder();
        let out = Agent::ask("hi")
            .llm(mock.clone())
            .hook(hook_a)
            .hook(hook_b)
            .hook(hook_c)
            .on_event(sink)
            .run()
            .await
            .unwrap();

        assert!(matches!(&out, Outcome::Stopped { detail: Some(d), .. } if d == "用户中止"));
        assert_eq!(out.stop(), StopReason::HookAbort);
        assert!(out.answer().is_none());
        assert_eq!(
            full_texts(out.messages()),
            vec![
                (Role::User, "hi".to_string()),
                (Role::Assistant, "好的".to_string()),
            ]
        );

        let log = log.lock().unwrap();
        let before: Vec<&String> = log.iter().filter(|s| s.starts_with("before:")).collect();
        assert_eq!(
            before.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
            vec!["before:B:0", "before:A:0", "before:C:0"]
        );
        // AfterLLM 按同优先级顺序执行，A 中止后 C 不再执行
        let after: Vec<&String> = log.iter().filter(|s| s.starts_with("after:")).collect();
        assert_eq!(
            after.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
            vec!["after:B:0", "after:A:0"]
        );
        // Abort 钩子 LIFO：C(100) → A(10) → B(5)
        let aborts: Vec<&String> = log.iter().filter(|s| s.starts_with("abort:")).collect();
        assert_eq!(
            aborts.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
            vec!["abort:C", "abort:A", "abort:B"]
        );
        assert_eq!(
            *reasons.lock().unwrap(),
            vec![AbortReason::HookAbort("用户中止".into())]
        );

        let events = events.lock().unwrap();
        assert_eq!(
            ev_kinds(&events),
            vec![
                "content_delta",
                "thinking_done",
                "token_usage",
                "message_appended",
                "complete",
                "stop",
            ]
        );
        assert!(matches!(events[5], Event::Stop(StopReason::HookAbort)));
    }

    #[tokio::test]
    async fn hook_abort_before_llm_skips_model_call() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let hook = FnHook::new("H", 0, log).before(|_, _| HookResult::Abort("前置中止".into()));
        let mock = MockLlm::new(vec![content_chunks("never")]);
        let (events, sink) = recorder();
        let out = Agent::ask("hi")
            .llm(mock.clone())
            .hook(hook)
            .on_event(sink)
            .run()
            .await
            .unwrap();
        assert!(matches!(&out, Outcome::Stopped { detail: Some(d), .. } if d == "前置中止"));
        assert_eq!(mock.call_count(), 0);
        assert_eq!(out.messages().len(), 1);
        let events = events.lock().unwrap();
        assert_eq!(ev_kinds(&events), vec!["complete", "stop",]);
        assert!(matches!(events[1], Event::Stop(StopReason::HookAbort)));
    }

    #[tokio::test]
    async fn hook_append_messages_are_visible_to_round_and_tools() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let before_hook = FnHook::new("B", 0, log.clone()).before(|iter, _| {
            if iter == 0 {
                HookResult::Append(vec![Message::user("附加提示")])
            } else {
                HookResult::Continue
            }
        });
        let after_hook = FnHook::new("A", 0, log.clone()).after(|iter, _| {
            if iter == 0 {
                HookResult::Append(vec![Message::user("轮后附加")])
            } else {
                HookResult::Continue
            }
        });
        let (echo, _) = EchoTool::new();
        let mock = MockLlm::new(vec![
            tool_chunks("call_1", "echo", r#"{"text":"hi"}"#),
            content_chunks("done"),
        ]);
        let out = Agent::ask("hi")
            .tool(echo)
            .hook(before_hook)
            .hook(after_hook)
            .llm(mock.clone())
            .run()
            .await
            .unwrap();
        assert_eq!(out.answer(), Some("done"));

        let reqs = mock.requests();
        assert_eq!(
            full_texts(&reqs[0].messages),
            vec![
                (Role::User, "hi".to_string()),
                (Role::User, "附加提示".to_string()),
            ]
        );
        let roles: Vec<Role> = reqs[1].messages.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![
                Role::User,
                Role::User,
                Role::Assistant,
                Role::Tool,
                Role::User
            ]
        );
        assert_eq!(reqs[1].messages[3].text(), "hi");
        assert_eq!(reqs[1].messages[4].text(), "轮后附加");
        assert_eq!(out.messages().len(), 6);

        // 同优先级稳定排序：注册顺序 B 先于 A
        let log = log.lock().unwrap();
        assert_eq!(log[0], "before:B:0");
        assert_eq!(log[1], "before:A:0");
    }

    #[tokio::test]
    async fn hook_fail_terminates_with_hook_failed() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let reasons: Arc<Mutex<Vec<AbortReason>>> = Arc::new(Mutex::new(Vec::new()));
        let r2 = reasons.clone();
        let failing =
            FnHook::new("F", 0, log.clone()).before(|_, _| HookResult::Fail("钩子炸了".into()));
        let observer = FnHook::new("O", 1, log.clone())
            .on_abort(move |_, reason| r2.lock().unwrap().push(reason));
        let mock = MockLlm::new(vec![content_chunks("never")]);
        let (events, sink) = recorder();
        let err = Agent::ask("hi")
            .llm(mock.clone())
            .hook(failing)
            .hook(observer)
            .on_event(sink)
            .run()
            .await
            .unwrap_err();

        assert!(matches!(err.error(), Error::HookFailed(msg) if msg == "钩子炸了"));
        assert_eq!(err.to_string(), "钩子执行失败: 钩子炸了");
        assert_eq!(mock.call_count(), 0);
        {
            let reasons = reasons.lock().unwrap();
            assert_eq!(reasons.len(), 1);
            assert!(
                matches!(&reasons[0], AbortReason::Error(msg) if msg == "钩子执行失败: 钩子炸了")
            );
        }
        let events = events.lock().unwrap();
        assert_eq!(ev_kinds(&events), vec!["complete", "stop"]);
        assert!(matches!(events[1], Event::Stop(StopReason::Error)));
        let log = log.lock().unwrap();
        assert_eq!(
            *log,
            vec![
                "before:F:0".to_string(),
                "abort:O".to_string(),
                "abort:F".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn hook_after_llm_sees_content_reasoning_and_tool_calls() {
        struct Probe(Arc<Mutex<Vec<String>>>);
        #[async_trait]
        impl LoopHook for Probe {
            async fn after_llm(&self, _cx: &RunCx, input: &AfterLlm<'_>) -> HookResult {
                self.0.lock().unwrap().push(format!(
                    "{}|{}|{}|{}",
                    input.iteration, input.content, input.reasoning, input.finish_reason
                ));
                if input.iteration == 0 {
                    assert_eq!(input.tool_calls.len(), 1);
                    assert_eq!(input.tool_calls[0].name, "echo");
                } else {
                    assert!(input.tool_calls.is_empty());
                }
                HookResult::Continue
            }
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (echo, _) = EchoTool::new();
        let mock = MockLlm::new(vec![
            vec![
                Chunk::Thinking("想".into()),
                Chunk::ToolCall(ToolCallDelta {
                    index: 0,
                    id: Some("c1".into()),
                    name: Some("echo".into()),
                    arguments: Some(r#"{"text":"hi"}"#.into()),
                }),
                Chunk::Done {
                    finish_reason: "tool_calls".into(),
                    usage: None,
                },
            ],
            content_chunks("done"),
        ]);
        Agent::ask("hi")
            .tool(echo)
            .hook(Probe(seen.clone()))
            .llm(mock)
            .run()
            .await
            .unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0], "0||想|tool_calls");
        assert_eq!(seen[1], "1|done||stop");
    }

    // ── 停下来问人与重起 ──

    #[tokio::test]
    async fn needs_input_sequence_then_restart() {
        let mock = MockLlm::new(vec![tool_chunks(
            "call-123",
            "ask_permission",
            r#"{"action":"run"}"#,
        )]);
        let (events, sink) = recorder();
        let out = Agent::ask("允许这个命令吗？")
            .tool(PermissionTool)
            .llm(mock.clone())
            .on_event(sink)
            .run()
            .await
            .unwrap();

        assert_eq!(out.answer(), None);
        assert_eq!(out.stop(), StopReason::NeedsInput);
        let req = out.request().expect("应携带问人请求");
        assert_eq!(req.tool_name, "ask_permission");
        assert_eq!(req.tool_call_id, "call-123");
        assert_eq!(req.arguments, json!({"action": "run"}));
        assert_eq!(req.details, json!({"scope": "sandbox"}));
        assert_eq!(mock.call_count(), 1);
        assert_eq!(out.messages().len(), 2);

        {
            let events = events.lock().unwrap();
            assert_eq!(
                ev_kinds(&events),
                vec![
                    "tool_use_delta",
                    "thinking_done",
                    "token_usage",
                    "message_appended",
                    "stop",
                    "tool_exec_start",
                    "needs_input",
                    "complete",
                    "stop",
                ]
            );
            assert!(matches!(events[4], Event::Stop(StopReason::ToolLoop)));
            assert!(matches!(events[8], Event::Stop(StopReason::NeedsInput)));
            match &events[6] {
                Event::NeedsInput(r) => assert_eq!(r.tool_call_id, "call-123"),
                other => panic!("意外事件: {other:?}"),
            }
        }

        // 恢复：补入 tool 消息后以 resume 续跑
        let mut history: Vec<Message> = out.messages().to_vec();
        history.push(Message::tool("call-123", "已授权"));
        let mock2 = MockLlm::new(vec![content_chunks("done")]);
        let out2 = Agent::resume(history)
            .llm(mock2.clone())
            .run()
            .await
            .unwrap();
        assert_eq!(out2.answer(), Some("done"));
        let msgs = &mock2.requests()[0].messages;
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[2].role, Role::Tool);
        assert_eq!(msgs[2].tool_call_id.as_deref(), Some("call-123"));
        assert_eq!(msgs[2].text(), "已授权");
    }

    // ── 终局：轮数耗尽 / 取消 / 模型错误 ──

    #[tokio::test]
    async fn max_iterations_exhausted() {
        let (echo, _) = EchoTool::new();
        let reasons: Arc<Mutex<Vec<AbortReason>>> = Arc::new(Mutex::new(Vec::new()));
        let r2 = reasons.clone();
        let hook = FnHook::new("H", 0, Arc::new(Mutex::new(Vec::new())))
            .on_abort(move |_, reason| r2.lock().unwrap().push(reason));
        let mock = MockLlm::new(vec![
            tool_chunks("c1", "echo", r#"{"text":"a"}"#),
            tool_chunks("c2", "echo", r#"{"text":"b"}"#),
            content_chunks("never"),
        ]);
        let (events, sink) = recorder();
        let err = Agent::ask("hi")
            .tool(echo)
            .hook(hook)
            .llm(mock.clone())
            .max_iterations(2)
            .on_event(sink)
            .run()
            .await
            .unwrap_err();

        assert!(matches!(err.error(), Error::MaxIterations));
        assert_eq!(err.to_string(), "达到最大思考轮数，仍未得到最终答案");
        assert_eq!(mock.call_count(), 2);
        assert_eq!(*reasons.lock().unwrap(), vec![AbortReason::MaxIterations]);
        let events = events.lock().unwrap();
        let kinds = ev_kinds(&events);
        assert_eq!(kinds[kinds.len() - 2..], ["complete", "stop"]);
        assert!(matches!(
            events[events.len() - 1],
            Event::Stop(StopReason::MaxIterations)
        ));
        assert!(!kinds.contains(&"final_answer"));
        // 失败必须带上上下文：system + user + assistant + tool，宿主不用重放事件。
        let roles: Vec<Role> = err.messages().iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![
                Role::User,
                Role::Assistant,
                Role::Tool,
                Role::Assistant,
                Role::Tool
            ]
        );
        assert_eq!(err.messages().last().unwrap().text(), "b");
    }

    #[tokio::test]
    async fn failure_carries_system_and_history_end_to_end() {
        let (echo, _) = EchoTool::new();
        let mock = MockLlm::new(vec![tool_chunks("c1", "echo", r#"{"text":"hi"}"#)]);
        let err = Agent::ask("问题")
            .system("你是 ratom")
            .tool(echo)
            .llm(mock)
            .max_iterations(1)
            .run()
            .await
            .unwrap_err();

        let (error, messages) = err.into_parts();
        assert!(matches!(error, Error::MaxIterations));
        let roles: Vec<Role> = messages.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![Role::System, Role::User, Role::Assistant, Role::Tool]
        );
        assert_eq!(messages[3].text(), "hi");
    }

    #[tokio::test]
    async fn cancel_before_run_returns_cancelled_without_calling_llm() {
        let mock = MockLlm::new(vec![content_chunks("never")]);
        let cancel = Cancel::new();
        cancel.cancel();
        let (events, sink) = recorder();
        let err = Agent::ask("hi")
            .llm(mock.clone())
            .cancel(cancel)
            .on_event(sink)
            .run()
            .await
            .unwrap_err();
        assert!(matches!(err.error(), Error::Cancelled));
        assert_eq!(err.to_string(), "运行已取消");
        assert_eq!(mock.call_count(), 0);
        let events = events.lock().unwrap();
        assert_eq!(ev_kinds(&events), vec!["complete", "stop"]);
        assert!(matches!(events[1], Event::Stop(StopReason::Error)));
    }

    #[tokio::test]
    async fn cancel_during_stream_returns_cancelled() {
        let llm = PendingLlm::new();
        let started = llm.started.clone();
        let cancel = Cancel::new();
        let c2 = cancel.clone();
        let reasons: Arc<Mutex<Vec<AbortReason>>> = Arc::new(Mutex::new(Vec::new()));
        let r2 = reasons.clone();
        let hook = FnHook::new("H", 0, Arc::new(Mutex::new(Vec::new())))
            .on_abort(move |_, reason| r2.lock().unwrap().push(reason));
        let task =
            tokio::spawn(
                async move { Agent::ask("hi").llm(llm).cancel(c2).hook(hook).run().await },
            );
        started.notified().await;
        cancel.cancel();
        let err = task.await.unwrap().unwrap_err();
        assert!(matches!(err.error(), Error::Cancelled));
        let reasons = reasons.lock().unwrap();
        assert_eq!(reasons.len(), 1);
        assert!(matches!(&reasons[0], AbortReason::Error(_)));
    }

    #[tokio::test]
    async fn llm_stream_item_error_is_propagated() {
        let fail = || vec![Err(LlmError::Protocol("流内错误".into()))];
        // 协议错误先给一次机会（可能只是流被截断），连输三次才判死。
        let mock = MockLlm::from_results(vec![fail(), fail(), fail()]);
        let (events, sink) = recorder();
        let err = Agent::ask("hi")
            .llm(mock)
            .on_event(sink)
            .run()
            .await
            .unwrap_err();
        assert!(matches!(err.error(), Error::Llm(LlmError::Protocol(msg)) if msg == "流内错误"));
        let events = events.lock().unwrap();
        assert_eq!(ev_kinds(&events), vec!["complete", "stop"]);
        assert!(matches!(events[1], Event::Stop(StopReason::Error)));
    }

    #[tokio::test]
    async fn llm_stream_creation_error_is_propagated() {
        // 脚本耗尽 → MockLlm::stream 直接返回错误
        let mock = MockLlm::new(vec![]);
        let err = Agent::ask("hi").llm(mock).run().await.unwrap_err();
        assert!(matches!(err.error(), Error::Llm(LlmError::Protocol(_))));
    }

    // ── 控制平面（Registry）──

    #[cfg(feature = "control")]
    #[tokio::test]
    async fn registry_needs_input_then_restart_full_transition() {
        let reg = Registry::new();
        let mock1 = MockLlm::new(vec![tool_chunks(
            "call-1",
            "ask_permission",
            r#"{"action":"run"}"#,
        )]);
        let out = Agent::ask("允许这个命令吗？")
            .tool(PermissionTool)
            .llm(mock1)
            .registry(reg.clone())
            .run_id("rt-full-1")
            .run()
            .await
            .unwrap();
        assert!(matches!(&out, Outcome::Stopped { .. }));
        assert_eq!(out.stop(), StopReason::NeedsInput);

        let h1 = reg.get("rt-full-1").expect("实例应已登记");
        assert_eq!(h1.status(), Status::Completed);
        assert!(h1.started_at().is_some());
        assert!(h1.ended_at().is_some());
        h1.done().await;

        let mut history: Vec<Message> = out.messages().to_vec();
        assert_eq!(history.len(), 2);
        history.push(Message::tool("call-1", "已授权"));

        let reg2 = reg.clone();
        let mock2 = MockLlm::new(vec![content_chunks("done")]).on_call(move |_, _| {
            let status = reg2.get("rt-full-2").map(|h| h.status());
            assert_eq!(status, Some(Status::Running));
        });
        let out2 = Agent::resume(history)
            .llm(mock2.clone())
            .registry(reg.clone())
            .run_id("rt-full-2")
            .run()
            .await
            .unwrap();
        assert_eq!(out2.answer(), Some("done"));
        let msgs = &mock2.requests()[0].messages;
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[2].role, Role::Tool);
        assert_eq!(msgs[2].tool_call_id.as_deref(), Some("call-1"));
        assert_eq!(msgs[2].text(), "已授权");

        let h2 = reg.get("rt-full-2").expect("恢复运行应生成新实例");
        assert_eq!(h2.status(), Status::Completed);
        h2.done().await;
    }

    #[cfg(feature = "control")]
    #[tokio::test]
    async fn registry_cancel_mid_run() {
        let reg = Registry::new();
        let handle = reg.register("rt-cancel").unwrap();
        assert_eq!(handle.status(), Status::Pending);

        let llm = PendingLlm::new();
        let started = llm.started.clone();
        let (events, sink) = recorder();
        let task = tokio::spawn({
            let reg = reg.clone();
            async move {
                Agent::ask("hi")
                    .llm(llm)
                    .registry(reg)
                    .run_id("rt-cancel")
                    .on_event(sink)
                    .run()
                    .await
            }
        });
        wait_status(&handle, Status::Running).await;
        started.notified().await;
        handle.cancel();

        let err = task.await.unwrap().unwrap_err();
        assert!(matches!(err.error(), Error::Cancelled));
        assert_eq!(handle.status(), Status::Cancelled);
        assert!(handle.ended_at().is_some());
        handle.done().await;
        // 重复取消幂等
        handle.cancel();
        handle.cancel();
        assert_eq!(handle.status(), Status::Cancelled);
        let events = events.lock().unwrap();
        assert!(matches!(
            events.last(),
            Some(Event::Stop(StopReason::Error))
        ));
    }

    #[cfg(feature = "control")]
    #[tokio::test]
    async fn registry_pending_takeover_and_fail() {
        let reg = Registry::new();
        let h = reg.register("rt-pending").unwrap();
        assert_eq!(h.status(), Status::Pending);
        reg.fail("rt-pending", "构造子 Agent 失败");
        assert_eq!(h.status(), Status::Failed);
        assert!(h.ended_at().is_some());
        assert_eq!(h.reason(), Some("构造子 Agent 失败"));
        h.done().await;

        // fail 仅对 Pending 生效
        let h2 = reg.register("rt-done").unwrap();
        let mock = MockLlm::new(vec![content_chunks("done")]);
        Agent::ask("hi")
            .llm(mock)
            .registry(reg.clone())
            .run_id("rt-done")
            .run()
            .await
            .unwrap();
        assert_eq!(h2.status(), Status::Completed);
        reg.fail("rt-done", "迟到的失败");
        assert_eq!(h2.status(), Status::Completed);
        assert_eq!(h2.reason(), None);

        // complete 仅对 Pending 生效并写入结果
        let h3 = reg.register("rt-complete").unwrap();
        reg.complete("rt-complete", "宿主直结结果");
        assert_eq!(h3.status(), Status::Completed);
        assert_eq!(h3.result(), Some("宿主直结结果"));
        reg.complete("rt-complete", "二次覆盖无效");
        assert_eq!(h3.result(), Some("宿主直结结果"));
        h3.done().await;

        // 宿主已结算的实例，内核接管报错
        let h4 = reg.register("rt-pre-failed").unwrap();
        reg.fail("rt-pre-failed", "启动前失败");
        let mock = MockLlm::new(vec![content_chunks("never")]);
        let err = Agent::ask("hi")
            .llm(mock)
            .registry(reg.clone())
            .run_id("rt-pre-failed")
            .run()
            .await
            .unwrap_err();
        assert!(matches!(err.error(), Error::State(_)));
        assert_eq!(h4.status(), Status::Failed);
    }

    #[cfg(feature = "control")]
    #[tokio::test]
    async fn registry_auto_create_and_reregister() {
        let reg = Registry::new();
        let mock = MockLlm::new(vec![content_chunks("done")]);
        let out = Agent::ask("hi")
            .llm(mock)
            .registry(reg.clone())
            .run_id("rt-auto")
            .run()
            .await
            .unwrap();
        assert_eq!(out.run_id().as_str(), "rt-auto");
        let h = reg.get("rt-auto").expect("未预登记应被内核自动新建");
        assert_eq!(h.status(), Status::Completed);
        assert!(matches!(reg.register("rt-auto"), Err(Error::State(_))));

        // 同 ID 运行中并发接管报错
        let h_busy = reg.register("rt-busy").unwrap();
        let llm = PendingLlm::new();
        let task = tokio::spawn({
            let reg = reg.clone();
            async move {
                Agent::ask("hi")
                    .llm(llm)
                    .registry(reg)
                    .run_id("rt-busy")
                    .run()
                    .await
            }
        });
        wait_status(&h_busy, Status::Running).await;
        let mock2 = MockLlm::new(vec![content_chunks("never")]);
        let err = Agent::ask("hi")
            .llm(mock2)
            .registry(reg.clone())
            .run_id("rt-busy")
            .run()
            .await
            .unwrap_err();
        assert!(matches!(err.error(), Error::State(_)));
        h_busy.cancel();
        let err = task.await.unwrap().unwrap_err();
        assert!(matches!(err.error(), Error::Cancelled));
    }

    #[cfg(feature = "control")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn registry_concurrent_access_is_safe() {
        let reg = Registry::new();
        let stop = Arc::new(AtomicBool::new(false));
        let mut readers = Vec::new();
        for _ in 0..4 {
            let reg = reg.clone();
            let stop = stop.clone();
            readers.push(tokio::spawn(async move {
                while !stop.load(Ordering::Relaxed) {
                    let _ = reg.list();
                    if let Some(h) = reg.get("rt-race-0") {
                        let _ = h.status();
                        let _ = h.started_at();
                        let _ = h.ended_at();
                    }
                    tokio::task::yield_now().await;
                }
            }));
        }
        for i in 0..3 {
            let mock = MockLlm::new(vec![content_chunks("done")]);
            Agent::ask("hi")
                .llm(mock)
                .registry(reg.clone())
                .run_id(format!("rt-race-{i}"))
                .run()
                .await
                .unwrap();
        }
        stop.store(true, Ordering::Relaxed);
        for reader in readers {
            reader.await.unwrap();
        }
    }

    #[cfg(feature = "control")]
    #[tokio::test]
    async fn registry_retains_terminal_and_unregister_removes() {
        let reg = Registry::new();
        let mock = MockLlm::new(vec![content_chunks("done")]);
        Agent::ask("hi")
            .llm(mock)
            .registry(reg.clone())
            .run_id("rt-retain")
            .run()
            .await
            .unwrap();
        let h = reg.get("rt-retain").expect("终态条目应保留");
        assert_eq!(h.status(), Status::Completed);
        assert_eq!(reg.list().len(), 1);
        reg.unregister("rt-retain");
        assert!(reg.get("rt-retain").is_none());
        assert!(reg.list().is_empty());
    }

    #[cfg(feature = "control")]
    #[tokio::test]
    async fn external_cancel_token_settles_cancelled() {
        let reg = Registry::new();
        let handle = reg.register("rt-external").unwrap();
        let cancel = Cancel::new();
        let llm = PendingLlm::new();
        let started = llm.started.clone();
        let task = tokio::spawn({
            let reg = reg.clone();
            let cancel = cancel.clone();
            async move {
                Agent::ask("hi")
                    .llm(llm)
                    .cancel(cancel)
                    .registry(reg)
                    .run_id("rt-external")
                    .run()
                    .await
            }
        });
        wait_status(&handle, Status::Running).await;
        started.notified().await;
        cancel.cancel();
        let err = task.await.unwrap().unwrap_err();
        assert!(matches!(err.error(), Error::Cancelled));
        assert_eq!(handle.status(), Status::Cancelled);
    }

    #[tokio::test]
    #[cfg(feature = "control")]
    async fn fail_reason_visible_and_pending_cancel_maps_to_failed() {
        let reg = Registry::new();
        reg.register("rt-fail-r").unwrap();
        reg.fail("rt-fail-r", "构造子 Agent 失败");
        let h = reg.get("rt-fail-r").unwrap();
        assert_eq!(h.status(), Status::Failed);
        assert_eq!(h.reason(), Some("构造子 Agent 失败"));

        let hc = reg.register("rt-cancel-r").unwrap();
        hc.cancel();
        let h2 = reg.get("rt-cancel-r").unwrap();
        assert_eq!(h2.status(), Status::Failed);
        assert_eq!(h2.reason(), Some("cancelled"));

        let mock = MockLlm::new(vec![content_chunks("done")]);
        Agent::ask("hi")
            .llm(mock)
            .registry(reg.clone())
            .run_id("rt-no-reason")
            .run()
            .await
            .unwrap();
        let h3 = reg.get("rt-no-reason").unwrap();
        assert_eq!(h3.reason(), None);
        assert_eq!(h3.result(), None);
    }

    #[tokio::test]
    #[cfg(feature = "control")]
    async fn run_id_explicit_and_auto_generated() {
        let reg = Registry::new();
        let mock = MockLlm::new(vec![content_chunks("done")]);
        let out = Agent::ask("hi")
            .llm(mock)
            .registry(reg.clone())
            .run_id("rt-accessor-1")
            .run()
            .await
            .unwrap();
        assert_eq!(out.run_id().as_str(), "rt-accessor-1");
        assert!(reg.get("rt-accessor-1").is_some());

        let mock = MockLlm::new(vec![content_chunks("done")]);
        let out = Agent::ask("hi")
            .llm(mock)
            .registry(reg.clone())
            .run()
            .await
            .unwrap();
        let id = out.run_id().as_str();
        assert_eq!(id.len(), 19);
        assert!(id.starts_with("rt-"));
        assert!(id[3..].chars().all(|c| c.is_ascii_hexdigit()));
        assert!(reg.get(id).is_some());
    }

    #[tokio::test]
    async fn cancel_between_tools_stops_before_next_tool() {
        struct CancelTool {
            cancel: Cancel,
        }
        #[async_trait]
        impl Tool for CancelTool {
            fn name(&self) -> &str {
                "cancel_me"
            }
            fn description(&self, _lang: Lang) -> &str {
                "取消本次运行"
            }
            fn parameters(&self, _lang: Lang) -> Value {
                json!({"type": "object"})
            }
            async fn execute(&self, _cx: &RunCx, _args: Value) -> Result<ToolResult, BoxError> {
                self.cancel.cancel();
                Ok(ToolResult::text("cancelled"))
            }
        }

        struct CountTool {
            calls: Arc<Mutex<usize>>,
        }
        #[async_trait]
        impl Tool for CountTool {
            fn name(&self) -> &str {
                "count"
            }
            fn description(&self, _lang: Lang) -> &str {
                "记录调用次数"
            }
            fn parameters(&self, _lang: Lang) -> Value {
                json!({"type": "object"})
            }
            async fn execute(&self, _cx: &RunCx, _args: Value) -> Result<ToolResult, BoxError> {
                *self.calls.lock().unwrap() += 1;
                Ok(ToolResult::text("counted"))
            }
        }

        let cancel = Cancel::new();
        let calls = Arc::new(Mutex::new(0));
        let chunks = vec![
            Chunk::ToolCall(ToolCallDelta {
                index: 0,
                id: Some("c1".into()),
                name: Some("cancel_me".into()),
                arguments: Some("{}".into()),
            }),
            Chunk::ToolCall(ToolCallDelta {
                index: 1,
                id: Some("c2".into()),
                name: Some("count".into()),
                arguments: Some("{}".into()),
            }),
            Chunk::Done {
                finish_reason: "tool_calls".into(),
                usage: None,
            },
        ];
        let err = Agent::ask("hi")
            .tool(CancelTool {
                cancel: cancel.clone(),
            })
            .tool(CountTool {
                calls: calls.clone(),
            })
            .llm(MockLlm::new(vec![chunks]))
            .cancel(cancel)
            .run()
            .await
            .unwrap_err();
        assert!(matches!(err.error(), Error::Cancelled));
        assert_eq!(*calls.lock().unwrap(), 0, "取消后不得再执行后续工具");
    }
    // ── 内核扩展（阶段 A）：图片通道 / 结果截断 / panic 恢复 / 只读并发 ──

    struct PicTool;

    #[async_trait]
    impl Tool for PicTool {
        fn name(&self) -> &str {
            "pic"
        }
        fn description(&self, _lang: Lang) -> &str {
            "返回一张图片附件"
        }
        fn parameters(&self, _lang: Lang) -> Value {
            json!({"type": "object"})
        }
        async fn execute(&self, _cx: &RunCx, _args: Value) -> Result<ToolResult, BoxError> {
            Ok(ToolResult {
                text: "图像在紧随其后的消息里".into(),
                images: vec![ImageData {
                    mime: "image/png".into(),
                    data: Arc::from("QUJD"),
                }],
                request: None,
            })
        }
    }

    fn multi_call_chunks(calls: &[(&str, &str, &str)]) -> Vec<Chunk> {
        let mut chunks = Vec::new();
        for (i, (id, name, args)) in calls.iter().enumerate() {
            chunks.push(Chunk::ToolCall(ToolCallDelta {
                index: i,
                id: Some((*id).into()),
                name: Some((*name).into()),
                arguments: Some((*args).into()),
            }));
        }
        chunks.push(Chunk::Done {
            finish_reason: "tool_calls".into(),
            usage: None,
        });
        chunks
    }

    #[tokio::test]
    async fn tool_images_become_user_message_after_tool_results() {
        let mock = MockLlm::new(vec![
            multi_call_chunks(&[("c1", "pic", "{}")]),
            content_chunks("看到了"),
        ]);
        let (events, sink) = recorder();
        let out = Agent::ask("看图")
            .tool(PicTool)
            .llm(mock.clone())
            .on_event(sink)
            .run()
            .await
            .unwrap();
        let messages = out.messages();
        let assistant_pos = messages
            .iter()
            .position(|m| m.role == Role::Assistant && !m.tool_calls.is_empty())
            .expect("应存在带工具调用的 assistant 消息");
        assert_eq!(messages[assistant_pos + 1].role, Role::Tool);
        assert_eq!(
            messages[assistant_pos + 1].tool_call_id.as_deref(),
            Some("c1")
        );
        let img_msg = &messages[assistant_pos + 2];
        assert_eq!(img_msg.role, Role::User, "图片应作为独立 user 消息追加");
        assert_eq!(img_msg.content.len(), 1);
        match &img_msg.content[0] {
            Part::Image { mime, data } => {
                assert_eq!(mime.as_ref(), "image/png");
                assert_eq!(data.as_ref(), "QUJD");
            }
            other => panic!("应为图片片段: {other:?}"),
        }
        // ToolExecEnd 只含文本
        let ended: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::ToolExecEnd { result, .. } => Some(result.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(ended, vec!["图像在紧随其后的消息里".to_string()]);
        // 图片消息经 MessageAppended 广播
        let appended: Vec<Message> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::MessageAppended(m) => Some(m.as_ref().clone()),
                _ => None,
            })
            .collect();
        assert!(
            appended.iter().any(|m| {
                m.role == Role::User && m.content.iter().any(|p| matches!(p, Part::Image { .. }))
            }),
            "图片消息必须经 MessageAppended 广播"
        );
        // 下一轮请求已带上图片消息（在 tool 结果之后）
        let reqs = mock.requests();
        let second = &reqs[1].messages;
        let tool_pos = second
            .iter()
            .position(|m| m.role == Role::Tool)
            .expect("第二轮应带 tool 结果");
        assert!(
            second[tool_pos + 1..].iter().any(|m| {
                m.role == Role::User && matches!(m.content.first(), Some(Part::Image { .. }))
            }),
            "图片消息应排在 tool 结果之后"
        );
        // resume 保留图片消息
        let resumed = MockLlm::new(vec![content_chunks("继续")]);
        let _ = Agent::resume(out.messages().to_vec())
            .llm(resumed.clone())
            .run()
            .await
            .unwrap();
        assert!(
            resumed.requests()[0]
                .messages
                .iter()
                .any(|m| { m.content.iter().any(|p| matches!(p, Part::Image { .. })) }),
            "resume 应保留图片消息"
        );
    }

    #[tokio::test]
    async fn needs_input_after_image_tool_flushes_images_first() {
        let mock = MockLlm::new(vec![multi_call_chunks(&[
            ("c1", "pic", "{}"),
            ("c2", "ask_permission", "{\"action\":\"x\"}"),
        ])]);
        let out = Agent::ask("看图并授权")
            .tool(PicTool)
            .tool(PermissionTool)
            .llm(mock)
            .run()
            .await
            .unwrap();
        assert!(matches!(out, Outcome::Stopped { .. }), "应停下来问人");
        let last = out.messages().last().expect("上下文非空");
        assert_eq!(last.role, Role::User, "问人收尾前必须已 flush 图片消息");
        assert!(
            matches!(last.content.first(), Some(Part::Image { .. })),
            "最后一条应是图片消息: {last:?}"
        );
    }

    #[tokio::test]
    async fn cancel_after_image_tool_flushes_images_into_failure_context() {
        struct CancelNow {
            cancel: Cancel,
        }
        #[async_trait]
        impl Tool for CancelNow {
            fn name(&self) -> &str {
                "cancel_now"
            }
            fn description(&self, _lang: Lang) -> &str {
                "触发取消"
            }
            fn parameters(&self, _lang: Lang) -> Value {
                json!({"type": "object"})
            }
            async fn execute(&self, _cx: &RunCx, _args: Value) -> Result<ToolResult, BoxError> {
                self.cancel.cancel();
                Ok(ToolResult::text("已触发取消"))
            }
        }
        let cancel = Cancel::new();
        let mock = MockLlm::new(vec![multi_call_chunks(&[
            ("c1", "pic", "{}"),
            ("c2", "cancel_now", "{}"),
        ])]);
        let err = Agent::ask("看图")
            .tool(PicTool)
            .tool(CancelNow {
                cancel: cancel.clone(),
            })
            .llm(mock)
            .cancel(cancel)
            .run()
            .await
            .unwrap_err();
        assert!(matches!(err.error(), Error::Cancelled));
        assert!(
            err.messages().iter().any(|m| {
                m.role == Role::User && matches!(m.content.first(), Some(Part::Image { .. }))
            }),
            "取消收尾前必须先 flush 已收集的图片: {:?}",
            err.messages()
        );
    }

    struct BigTool;

    #[async_trait]
    impl Tool for BigTool {
        fn name(&self) -> &str {
            "big"
        }
        fn description(&self, _lang: Lang) -> &str {
            "返回超长文本"
        }
        fn parameters(&self, _lang: Lang) -> Value {
            json!({"type": "object"})
        }
        async fn execute(&self, _cx: &RunCx, _args: Value) -> Result<ToolResult, BoxError> {
            Ok(ToolResult::text(format!(
                "HEAD{}TAIL",
                "x".repeat(TOOL_RESULT_MAX_CHARS + 5000)
            )))
        }
    }

    #[tokio::test]
    async fn oversized_tool_result_is_truncated_head_and_tail() {
        let mock = MockLlm::new(vec![
            multi_call_chunks(&[("c1", "big", "{}")]),
            content_chunks("好"),
        ]);
        let (events, sink) = recorder();
        let out = Agent::ask("hi")
            .tool(BigTool)
            .llm(mock.clone())
            .on_event(sink)
            .run()
            .await
            .unwrap();
        let tool_msg = out
            .messages()
            .iter()
            .find(|m| m.role == Role::Tool)
            .expect("应有 tool 消息");
        let text = tool_msg.text();
        assert!(
            text.chars().count() <= TOOL_RESULT_MAX_CHARS,
            "工具结果应被截到硬上限内，实际 {} 字符",
            text.chars().count()
        );
        assert!(
            text.starts_with("HEAD"),
            "应保留头部: {}",
            &text[..20.min(text.len())]
        );
        assert!(
            text.ends_with("TAIL"),
            "应保留尾部: {}",
            &text[text.len().saturating_sub(20)..]
        );
        assert!(
            text.contains("…truncated"),
            "应带截断标记: {}",
            &text[..60.min(text.len())]
        );
        assert!(
            text.contains("narrow the range and retry"),
            "标记应带下一步指引"
        );
        // ToolExecEnd.result 同步截断
        let ended: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::ToolExecEnd { result, .. } => Some(result.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(ended[0].chars().count(), text.chars().count());
        // 下一轮请求里的 tool 消息同样是截断后的文本
        let reqs = mock.requests();
        let tool_in_req = reqs[1]
            .messages
            .iter()
            .find(|m| m.role == Role::Tool)
            .unwrap();
        assert!(tool_in_req.text().chars().count() <= TOOL_RESULT_MAX_CHARS);
    }

    struct PanicTool;

    #[async_trait]
    impl Tool for PanicTool {
        fn name(&self) -> &str {
            "panic_tool"
        }
        fn description(&self, _lang: Lang) -> &str {
            "panic 测试"
        }
        fn parameters(&self, _lang: Lang) -> Value {
            json!({"type": "object"})
        }
        async fn execute(&self, _cx: &RunCx, _args: Value) -> Result<ToolResult, BoxError> {
            panic!("boom");
        }
    }

    #[tokio::test]
    async fn panicking_tool_becomes_guided_error_and_run_continues() {
        let mock = MockLlm::new(vec![
            multi_call_chunks(&[("c1", "panic_tool", "{}")]),
            content_chunks("我恢复了"),
        ]);
        let (events, sink) = recorder();
        let out = Agent::ask("hi")
            .use_zh()
            .tool(PanicTool)
            .llm(mock)
            .on_event(sink)
            .run()
            .await
            .unwrap();
        assert_eq!(out.answer(), Some("我恢复了"), "panic 不应中断 run");
        let tool_msg = out
            .messages()
            .iter()
            .find(|m| m.role == Role::Tool)
            .expect("应有 tool 消息");
        let text = tool_msg.text();
        assert!(
            text.starts_with("工具执行失败: 我执行 panic_tool 时发生内部错误（panic: boom）。"),
            "应转成引导文本: {text}"
        );
        assert!(
            text.contains("下一步我应该：不要重试同一调用"),
            "应带下一步: {text}"
        );
        let failed = events.lock().unwrap().iter().any(|e| {
            matches!(
                e,
                Event::ToolExecEnd {
                    success: false,
                    error: Some(_),
                    ..
                }
            )
        });
        assert!(failed, "ToolExecEnd 应标记失败");
    }

    struct BarrierTool {
        name: &'static str,
        barrier: Arc<tokio::sync::Barrier>,
        delay_ms: u64,
        finished: Arc<Mutex<Vec<&'static str>>>,
        entries: Arc<Mutex<Vec<&'static str>>>,
        parallel: bool,
    }

    #[async_trait]
    impl Tool for BarrierTool {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self, _lang: Lang) -> &str {
            "并发测试工具"
        }
        fn parameters(&self, _lang: Lang) -> Value {
            json!({"type": "object"})
        }
        fn supports_parallel(&self) -> bool {
            self.parallel
        }
        async fn execute(&self, _cx: &RunCx, _args: Value) -> Result<ToolResult, BoxError> {
            self.entries.lock().unwrap().push(self.name);
            tokio::time::timeout(std::time::Duration::from_secs(2), self.barrier.wait())
                .await
                .map_err(|_| format!("{} 未能与同批工具并发到达屏障", self.name))?;
            if self.delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
            }
            self.finished.lock().unwrap().push(self.name);
            Ok(ToolResult::text(format!("res-{}", self.name)))
        }
    }

    struct SerialAfterBarrier {
        finished: Arc<Mutex<Vec<&'static str>>>,
    }

    #[async_trait]
    impl Tool for SerialAfterBarrier {
        fn name(&self) -> &str {
            "ser"
        }
        fn description(&self, _lang: Lang) -> &str {
            "串行屏障工具"
        }
        fn parameters(&self, _lang: Lang) -> Value {
            json!({"type": "object"})
        }
        async fn execute(&self, _cx: &RunCx, _args: Value) -> Result<ToolResult, BoxError> {
            let done = self.finished.lock().unwrap().clone();
            assert_eq!(
                done.len(),
                2,
                "写类工具必须等并发批次全部完成后再执行，实际已完成: {done:?}"
            );
            Ok(ToolResult::text("res-ser"))
        }
    }

    #[tokio::test]
    async fn parallel_batch_runs_concurrently_and_results_follow_call_order() {
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let entries = Arc::new(Mutex::new(Vec::new()));
        let finished = Arc::new(Mutex::new(Vec::new()));
        let mock = MockLlm::new(vec![
            multi_call_chunks(&[("c1", "a", "{}"), ("c2", "b", "{}"), ("c3", "ser", "{}")]),
            content_chunks("done"),
        ]);
        let (events, sink) = recorder();
        let out = Agent::ask("hi")
            .tool(BarrierTool {
                name: "a",
                barrier: barrier.clone(),
                delay_ms: 40,
                finished: finished.clone(),
                entries: entries.clone(),
                parallel: true,
            })
            .tool(BarrierTool {
                name: "b",
                barrier: barrier.clone(),
                delay_ms: 0,
                finished: finished.clone(),
                entries: entries.clone(),
                parallel: true,
            })
            .tool(SerialAfterBarrier {
                finished: finished.clone(),
            })
            .llm(mock)
            .on_event(sink)
            .run()
            .await
            .unwrap();
        // 结果按原始调用顺序回填
        let tool_msgs: Vec<String> = out
            .messages()
            .iter()
            .filter(|m| m.role == Role::Tool)
            .map(|m| format!("{}={}", m.tool_call_id.clone().unwrap(), m.text()))
            .collect();
        assert_eq!(tool_msgs, vec!["c1=res-a", "c2=res-b", "c3=res-ser"]);
        // ToolExecEnd 事件也按原始调用顺序
        let ends: Vec<(String, String)> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::ToolExecEnd {
                    call_id, result, ..
                } => Some((call_id.clone(), result.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            ends,
            vec![
                ("c1".to_string(), "res-a".to_string()),
                ("c2".to_string(), "res-b".to_string()),
                ("c3".to_string(), "res-ser".to_string()),
            ]
        );
        // 并发证据：入口顺序 a→b，完成顺序 b→a（b 无延迟，a 延迟 40ms）
        assert_eq!(&entries.lock().unwrap()[..], &["a", "b"]);
        assert_eq!(&finished.lock().unwrap()[..], &["b", "a"]);
    }

    #[test]
    fn normalize_keeps_tool_results_then_image_message() {
        let msgs = vec![
            Message {
                role: Role::Assistant,
                content: vec![],
                reasoning: None,
                tool_calls: vec![crate::message::ToolCall {
                    id: "c1".into(),
                    name: "pic".into(),
                    arguments: "{}".into(),
                }],
                tool_call_id: None,
            },
            Message::tool("c1", "文本"),
            Message::images(vec![Part::Image {
                mime: "image/png".into(),
                data: "QUJD".into(),
            }]),
        ];
        assert_eq!(
            normalize_tool_pairs(&msgs, crate::lang::Lang::Zh),
            msgs,
            "assistant(tool_calls) → tool → user(images) 重排后顺序不变"
        );
    }
}
