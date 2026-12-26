//! 《Ratom 使用指南》配套示例：用聚合的 [`ModelParams`] 控制生成长度与采样参数。
//!
//! 用法：`cargo run --example model_params -- "用一句话介绍你自己"`
//!
//! 未设置的字段（`None` 或空 `stop`）不会出现在请求体中，因此严格 OpenAI 端点
//! 不会因未知字段返回 400。`top_k` 是厂商扩展，官方 OpenAI 线协议没有该字段，
//! 只在确认端点支持时设置。

use std::collections::BTreeMap;
use std::time::Instant;

use ratom::{Agent, ModelParams, Outcome};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let question = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let question = if question.trim().is_empty() {
        "用一句话介绍你自己。".to_string()
    } else {
        question
    };

    // 只显式设置需要的字段；其余字段保持 Default（None / 空向量），wire 体中省略。
    // `extra` 是端点专有/未类型化顶层键的窄口径透传通道：下面的 `reasoning_effort:"none"`
    // 是 Ollama 0.40.25 的 /v1/chat/completions 实测有效的关思考键（原生 /api/chat 才用 think:false）；
    // 键是否生效由端点决定，保留键不能放进 extra。
    let params = ModelParams {
        max_tokens: Some(128),
        top_p: Some(0.9),
        seed: Some(42),
        extra: BTreeMap::from([
            ("reasoning_effort".to_string(), json!("none")),
            ("keep_alive".to_string(), json!("5m")),
        ]),
        ..ModelParams::default()
    };

    let start = Instant::now();
    let out = Agent::ask(question).params(params).run().await?;
    let elapsed = start.elapsed();

    match &out {
        Outcome::Answer { text, .. } => println!("回答: {text}"),
        Outcome::Stopped { .. } => println!("终局: {:?}", out.stop()),
    }
    println!("耗时: {elapsed:.2?}");
    println!("累计用量: {:?}", out.usage());

    Ok(())
}
