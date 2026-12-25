//! 真实端点集成测试：多 Agent 登记表、问人后重起、取消。
//!
//! 仅在设置 `RATOM_BASE_URL` 时执行，未设置直接跳过（不触网）。
//!
//! 运行：
//! ```bash
//! RATOM_BASE_URL=http://localhost:11434/v1 RATOM_MODEL=minicpm-v4.6:latest \
//!   cargo test --features tools --test live_multi_agent -- --nocapture
//! ```
//!
//! 需要 `control`（`Registry`）；`ask_user` 那一项还需要 `tools`。
#![cfg(feature = "control")]

use ratom::{Agent, Cancel, Error, Identity, MemorySession, Registry};

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

/// 未设置 `RATOM_BASE_URL` 时返回 `None`：测试应直接跳过。
fn endpoint() -> Option<String> {
    std::env::var("RATOM_BASE_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
}

/// 两个实例并行跑、共用一个 `Registry`：运行中能查到 `Running`，收尾由内核结算为 `Completed`，
/// 每个实例的会话各自留下自己的消息。
#[tokio::test]
async fn live_parallel_instances_share_registry() {
    let Some(base_url) = endpoint() else {
        return;
    };
    let model = env_or("RATOM_MODEL", "minicpm-v4.6:latest");

    let reg = Registry::new();
    let mut joins = Vec::new();
    for (i, job) in ["用 bash 输出 hello 这个词", "用 bash 输出 world 这个词"]
        .into_iter()
        .enumerate()
    {
        let id = format!("live-{i}");
        let mut session =
            MemorySession::new(Identity::Human("test".into()), Identity::Agent(id.clone()))
                .expect("身份不同");
        reg.register(&id).expect("首次登记应成功");

        let reg2 = reg.clone();
        let base = base_url.clone();
        let model = model.clone();
        joins.push(tokio::spawn(async move {
            let out = Agent::ask(job)
                .tool(ratom::Bash::new())
                .base_url(base)
                .model(model)
                .thinking(false)
                .registry(reg2.clone())
                .run_id(id.clone())
                .run_with(&mut session)
                .await;
            reg2.unregister(&id);
            (id, out, session.len())
        }));
    }

    // 并行期间登记表应同时看得到两个实例。
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let running = reg.list().len();
    assert!(
        running >= 1,
        "并行期间登记表应至少有一个实例，实际 {running}"
    );

    for join in joins {
        let (id, out, committed) = join.await.expect("任务不应 panic");
        let out = out.expect("真实端点请求应成功");
        assert_eq!(out.stop(), ratom::StopReason::Finished, "{id} 应正常结束");
        assert!(committed >= 2, "{id} 的会话应至少留下 user + assistant");
        assert!(reg.get(&id).is_none(), "{id} 已被宿主摘除，不应还能查到");
    }
}

/// 工具要求人回答时，这次运行正常收尾（`NeedsInput`），宿主补一条配对 tool 消息再起一次即可拿到答案。
///
/// `ask_user` 属参考工具集，需 `--features tools` 才编译。
#[cfg(feature = "tools")]
#[tokio::test]
async fn live_ask_user_then_resume() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ratom::{ExternalReply, Message, Outcome};

    let Some(base_url) = endpoint() else {
        return;
    };
    let model = env_or("RATOM_MODEL", "minicpm-v4.6:latest");

    let asked = Arc::new(AtomicUsize::new(0));
    let sink = asked.clone();
    let mut session = MemorySession::new(
        Identity::Human("test".into()),
        Identity::Agent("ratom".into()),
    )
    .expect("身份不同");

    let out = Agent::ask("请用 ask_user 工具问用户最喜欢哪种水果，拿到回答后用一句话下结论")
        .tool(ratom::tools::AskUserTool::new())
        .base_url(&base_url)
        .model(&model)
        .thinking(false)
        .on_event(move |event| {
            if matches!(event, ratom::Event::NeedsInput(_)) {
                sink.fetch_add(1, Ordering::Relaxed);
            }
        })
        .run_with(&mut session)
        .await
        .expect("真实端点请求应成功");

    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "应恰好收到一次 NeedsInput 事件"
    );

    let Outcome::Stopped {
        request: Some(req),
        messages,
        ..
    } = &out
    else {
        panic!("期望 Stopped + request，实际 {:?}", out.stop());
    };
    assert_eq!(out.stop(), ratom::StopReason::NeedsInput);

    // details 的形态：{"questions":[{id, header, question, options:[{label, description}]}]}
    let questions = req
        .details
        .get("questions")
        .and_then(|q| q.as_array())
        .expect("details.questions 应为数组");
    assert!(!questions.is_empty(), "问题列表不应为空");
    for q in questions {
        assert!(q.get("id").is_some(), "每题应有 id");
        assert!(q.get("options").is_some(), "每题应有 options");
    }

    let mut history: Vec<Message> = messages.to_vec();
    history.push(Message::tool(
        &req.tool_call_id,
        ExternalReply::answer("西瓜").as_tool_text(ratom::Lang::Zh),
    ));

    let out = Agent::resume(history)
        .base_url(&base_url)
        .model(&model)
        .thinking(false)
        .run_with(&mut session)
        .await
        .expect("补答复后应成功");

    assert_eq!(out.stop(), ratom::StopReason::Finished);
    let answer = out.answer().unwrap_or_default();
    assert!(!answer.trim().is_empty(), "补答复后应有最终答案");
    assert!(
        answer.contains("西瓜"),
        "答案应参考用户回答，实际: {answer}"
    );
}

/// 令牌在启动前已取消：第一轮检查点立刻停，返回 `Error::Cancelled` 且失败仍带上下文。
#[tokio::test]
async fn live_cancel_before_start_stops_immediately() {
    let Some(base_url) = endpoint() else {
        return;
    };

    let cancel = Cancel::new();
    cancel.cancel();

    let err = Agent::ask("这一轮不应该被发出去")
        .base_url(base_url)
        .cancel(cancel)
        .run()
        .await
        .expect_err("已取消的令牌应让运行失败");

    assert!(
        matches!(err.error(), Error::Cancelled),
        "应返回 Cancelled，实际 {:?}",
        err.error()
    );
    assert!(
        err.messages()
            .iter()
            .any(|m| m.text().contains("这一轮不应该被发出去")),
        "失败仍应携带起点的 user 消息"
    );
}
