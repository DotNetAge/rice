//! 真实端点集成测试：仅在设置 `RATOM_BASE_URL` 时执行，未设置时直接跳过。
//!
//! 运行：`RATOM_BASE_URL=http://localhost:11434/v1 cargo test --test live -- --nocapture`
//! 可选环境变量：`RATOM_API_KEY`、`RATOM_MODEL`（默认同库默认值）。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ratom::{Agent, Event, Outcome, StopReason};

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

#[tokio::test]
async fn live_streaming_answer() {
    let Ok(base_url) = std::env::var("RATOM_BASE_URL") else {
        return;
    };
    if base_url.trim().is_empty() {
        return;
    }

    let deltas = Arc::new(AtomicUsize::new(0));
    let sink = deltas.clone();
    let out = Agent::ask("1+1等于几？只回答数字")
        .base_url(base_url)
        .api_key(env_or("RATOM_API_KEY", "ollama"))
        .model(env_or("RATOM_MODEL", "minicpm-v4.6:latest"))
        .thinking(false)
        .on_event(move |event| {
            if matches!(event, Event::ContentDelta(_)) {
                sink.fetch_add(1, Ordering::Relaxed);
            }
        })
        .run()
        .await
        .expect("真实端点请求应成功");

    assert_eq!(out.stop(), StopReason::Finished);
    assert!(
        deltas.load(Ordering::Relaxed) > 0,
        "应至少收到一个 content_delta"
    );
    match &out {
        Outcome::Answer { text, messages, .. } => {
            assert!(!text.is_empty(), "最终答案不应为空");
            assert_eq!(messages.len(), 2, "应为 user + assistant 两条消息");
            assert_eq!(messages[1].text(), *text);
        }
        other => panic!("期望 Answer，得到 {other:?}"),
    }
}
