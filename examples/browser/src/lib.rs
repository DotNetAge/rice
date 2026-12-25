//! 浏览器端最小示例：点击按钮，用 `ratom` 流式请求 OpenAI 兼容端点并把增量写进页面。
//!
//! 构建：`cargo build --target wasm32-unknown-unknown --release --lib` 后
//! `wasm-bindgen --target web --out-dir pkg --out-name ratom_browser_demo target/wasm32-unknown-unknown/release/ratom_browser_demo.wasm`
//! （或等价的 `wasm-pack build --target web --out-dir pkg`）
//! 然后在 `ratom/examples/browser` 下起静态服务器打开 `index.html`
//! （模型端点需允许跨域：Ollama 设置 `OLLAMA_ORIGINS='*'`）。

use std::sync::Arc;

use ratom::{Agent, Event, Outcome};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use web_sys::{Document, Element};

/// 浏览器单线程下把 DOM 句柄标为 `Send + Sync`，供 `on_event` 闭包捕获。
struct SendElement(Element);

// SAFETY: wasm32 浏览器只有单线程，不存在跨线程访问 DOM 的可能。
unsafe impl Send for SendElement {}
unsafe impl Sync for SendElement {}

impl SendElement {
    fn append(&self, text: &str) {
        let current = self.0.text_content().unwrap_or_default();
        let _ = self.0.set_text_content(Some(&format!("{current}{text}")));
    }
}

fn input_value(doc: &Document, id: &str) -> String {
    doc.get_element_by_id(id)
        .and_then(|el| {
            el.dyn_ref::<web_sys::HtmlInputElement>()
                .map(|e| e.value())
        })
        .unwrap_or_default()
        .trim()
        .to_string()
}

#[wasm_bindgen(start)]
pub fn start() -> Result<(), JsValue> {
    let window = web_sys::window().ok_or("没有 window 对象")?;
    let document = window.document().ok_or("没有 document 对象")?;
    let button = document
        .get_element_by_id("ask")
        .ok_or("缺少 #ask 按钮")?;
    let output = SendElement(
        document
            .get_element_by_id("output")
            .ok_or("缺少 #output 节点")?,
    );
    let output = Arc::new(output);

    let doc = document.clone();
    let handler = Closure::<dyn FnMut()>::new(move || {
        let doc = doc.clone();
        let output = output.clone();
        spawn_local(async move {
            output.append("…\n");
            let base_url = input_value(&doc, "base-url");
            let api_key = input_value(&doc, "api-key");
            let model = input_value(&doc, "model");

            let mut agent = Agent::ask("用三句话介绍 Rust").thinking(false);
            if !base_url.is_empty() {
                agent = agent.base_url(base_url);
            }
            if !api_key.is_empty() {
                agent = agent.api_key(api_key);
            }
            if !model.is_empty() {
                agent = agent.model(model);
            }

            let sink = output.clone();
            let result = agent
                .on_event(move |event| match event {
                    Event::ContentDelta(delta) => sink.append(&delta),
                    Event::ThinkingDelta(delta) => sink.append(&format!("[思考]{delta}")),
                    Event::ToolExecStart { name, .. } => {
                        sink.append(&format!("\n[调用工具] {name}\n"));
                    }
                    Event::ToolExecEnd {
                        name,
                        success,
                        error,
                        ..
                    } => {
                        let status = if success {
                            "成功".to_string()
                        } else {
                            format!("失败: {}", error.unwrap_or_default())
                        };
                        sink.append(&format!("\n[工具结束] {name} ({status})\n"));
                    }
                    _ => {}
                })
                .run()
                .await;

            match result {
                Ok(Outcome::Answer { text, usage, .. }) => output.append(&format!(
                    "\n\n[完成] {text}\n[用量] {} tokens",
                    usage.total_tokens
                )),
                Ok(Outcome::Stopped { request, detail, .. }) => match (request, detail) {
                    (Some(req), _) => output.append(&format!("\n\n[需要回答] {req:?}")),
                    (None, Some(reason)) => output.append(&format!("\n\n[中止] {reason}")),
                    (None, None) => output.append("\n\n[已停止]"),
                },
                Err(e) => output.append(&format!("\n\n[错误] {e}")),
            }
        });
    });

    button.add_event_listener_with_callback("click", handler.as_ref().unchecked_ref())?;
    handler.forget();
    Ok(())
}
