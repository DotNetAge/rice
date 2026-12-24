//! 事件与停止原因。

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::input::ExternalInputRequest;
use crate::message::{Message, ToolCallDelta, Usage};

/// 一次思考循环的停止原因。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// 思考完成，输出最终答案。
    Finished,
    /// 思考暂停，转入工具执行（每轮工具调用前都会发）。
    ToolLoop,
    /// 达到最大思考轮数。
    MaxIterations,
    /// 出错终止。
    Error,
    /// 工具要求人给一个输入，本次运行就此收尾。
    NeedsInput,
    /// 钩子主动中止。
    HookAbort,
}

/// 循环对外广播的事件。序列化形态 `{"type": "...", "data": ...}`，`type` 即变体的 snake_case 名。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Event {
    /// 模型思考增量（流式）。data：字符串。
    ThinkingDelta(String),
    /// 模型回答文本增量（流式）。data：字符串。
    ContentDelta(String),
    /// 工具调用参数增量（流式）。data：`ToolCallDelta`。
    ToolUseDelta(ToolCallDelta),
    /// 思考阶段完成。data：无。
    ThinkingDone,
    /// 每次 LLM 调用完成后发射。data：单轮 token 消耗与耗时。
    TokenUsage {
        /// 第几轮（从 0 起）。
        iteration: usize,
        /// 该轮用量；端点未返回 `usage` 时为 `None`。
        usage: Option<Usage>,
        /// 该轮请求耗时。
        duration: Duration,
    },
    /// 一轮完整 Think-Act 循环结束。data：迭代号。
    LoopEnd {
        /// 第几轮（从 0 起）。
        iteration: usize,
    },
    /// 工具开始执行。
    ToolExecStart {
        /// 工具名。
        name: String,
        /// 本次调用的 ID（与 `role=tool` 消息配对用）。
        call_id: String,
        /// 解析后的参数；参数解析失败时为 `null`。
        args: Value,
    },
    /// 工具执行完成（问人路径不发，工具没有真正执行）。
    ToolExecEnd {
        /// 工具名。
        name: String,
        /// 本次调用的 ID。
        call_id: String,
        /// 工具执行耗时。
        duration: Duration,
        /// 是否成功。
        success: bool,
        /// 成功时的完整文本结果；失败时为空串。
        result: String,
        /// 失败原因；成功时为 `None`。
        error: Option<String>,
    },
    /// 单条消息在**本次事务内**新产生。data：该 `Message`（共享同一份载荷）。
    ///
    /// 起始历史不广播——历史由 `Session` 提供，事件不是它的第二份副本。
    /// **不得**据它做持久化：逐条落盘等于逐条提交，失败轮会留下脏数据。
    MessageAppended(Arc<Message>),
    /// 工具要求人给一个输入。data：`ExternalInputRequest`。
    NeedsInput(ExternalInputRequest),
    /// 最终答案文本。
    FinalAnswer(String),
    /// 循环停止。每轮 + 终局都会发；终局为 finished / needs_input / hook_abort / error / max_iterations。
    Stop(StopReason),
    /// 对话完成（所有终止路径各一次），携带完整上下文。
    Complete(Arc<[Message]>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn event_type_names_are_stable() {
        let events = vec![
            (Event::ThinkingDelta(String::new()), "thinking_delta"),
            (Event::ContentDelta(String::new()), "content_delta"),
            (
                Event::ToolUseDelta(ToolCallDelta {
                    index: 0,
                    id: None,
                    name: None,
                    arguments: None,
                }),
                "tool_use_delta",
            ),
            (Event::ThinkingDone, "thinking_done"),
            (
                Event::TokenUsage {
                    iteration: 0,
                    usage: None,
                    duration: Duration::ZERO,
                },
                "token_usage",
            ),
            (Event::LoopEnd { iteration: 0 }, "loop_end"),
            (
                Event::ToolExecStart {
                    name: "bash".into(),
                    call_id: "c1".into(),
                    args: Value::Null,
                },
                "tool_exec_start",
            ),
            (
                Event::ToolExecEnd {
                    name: "bash".into(),
                    call_id: "c1".into(),
                    duration: Duration::ZERO,
                    success: true,
                    result: "ok".into(),
                    error: None,
                },
                "tool_exec_end",
            ),
            (
                Event::MessageAppended(Arc::new(Message::user("hi"))),
                "message_appended",
            ),
            (
                Event::NeedsInput(ExternalInputRequest::new("bash", Value::Null, Value::Null)),
                "needs_input",
            ),
            (Event::FinalAnswer("a".into()), "final_answer"),
            (Event::Stop(StopReason::Finished), "stop"),
            (Event::Complete(Arc::from(Vec::new())), "complete"),
        ];
        for (ev, want) in events {
            let v = serde_json::to_value(&ev).unwrap();
            assert_eq!(v["type"], want, "事件 {ev:?} 线格式类型名错误");
        }
    }

    #[test]
    fn stop_reason_wire_values_are_stable() {
        for (reason, want) in [
            (StopReason::Finished, "finished"),
            (StopReason::ToolLoop, "tool_loop"),
            (StopReason::MaxIterations, "max_iterations"),
            (StopReason::Error, "error"),
            (StopReason::NeedsInput, "needs_input"),
            (StopReason::HookAbort, "hook_abort"),
        ] {
            assert_eq!(serde_json::to_value(reason).unwrap(), json!(want));
        }
    }

    #[test]
    fn event_payload_shapes_and_round_trip() {
        let ev = Event::ToolExecEnd {
            name: "bash".into(),
            call_id: "c1".into(),
            duration: Duration::from_millis(3),
            success: false,
            result: String::new(),
            error: Some("boom".into()),
        };
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["type"], "tool_exec_end");
        assert_eq!(v["data"]["name"], "bash");
        assert_eq!(v["data"]["success"], false);
        assert_eq!(v["data"]["error"], "boom");

        let back: Event = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&back).unwrap(), v);

        let stop = serde_json::to_value(Event::Stop(StopReason::ToolLoop)).unwrap();
        assert_eq!(stop, json!({"type": "stop", "data": "tool_loop"}));

        let done = serde_json::to_value(Event::ThinkingDone).unwrap();
        assert_eq!(done, json!({"type": "thinking_done"}));

        let appended =
            serde_json::to_value(Event::MessageAppended(Arc::new(Message::user("hi")))).unwrap();
        let back: Event = serde_json::from_value(appended).unwrap();
        match back {
            Event::MessageAppended(msg) => {
                assert_eq!(msg.text(), "hi");
            }
            other => panic!("意外事件: {other:?}"),
        }
    }
}
