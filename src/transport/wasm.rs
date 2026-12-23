//! wasm 传输：`fetch` + `ReadableStream` 读字节块，`AbortController` 处理超时与取消。
//!
//! 浏览器环境单线程运行，JS 句柄（`JsValue`）本身不实现 `Send`；为保持内部 trait
//! 与 `ByteStream` 的 `Send` 边界一致，这里用 `SendPtr` / `SendFuture` 把 JS 句柄
//! 标记为可跨线程传递——在 wasm32 上不存在第二个线程，因此是安全的。

use std::future::Future;
use std::ops::Deref;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures::channel::oneshot;
use futures::future::{Either, select};
use js_sys::Uint8Array;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    AbortController, Headers, ReadableStreamDefaultReader, Request, RequestInit, Response,
};

use crate::context::Cancel;
use crate::error::LlmError;

use super::{ByteStream, Transport};

pub(crate) struct WasmTransport;

#[async_trait]
impl Transport for WasmTransport {
    async fn post(
        &self,
        url: &str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        cancel: &Cancel,
        timeout: Duration,
    ) -> Result<ByteStream, LlmError> {
        let window = SendPtr::new(
            web_sys::window().ok_or_else(|| transport_err("当前环境没有 window 对象"))?,
        );
        let abort = SendPtr::new(AbortController::new().map_err(js_err)?);

        // RequestInit / Headers 在首个 await 之前用完即弃，避免 !Send 局部跨越 await
        let req = {
            let opts = RequestInit::new();
            opts.set_method("POST");
            opts.set_body(&Uint8Array::from(body.as_slice()).into());
            opts.set_signal(Some(&abort.signal()));
            let h = Headers::new().map_err(js_err)?;
            for (k, v) in &headers {
                h.set(k, v).map_err(js_err)?;
            }
            opts.set_headers(&h);
            SendPtr::new(Request::new_with_str_and_init(url, &opts).map_err(js_err)?)
        };

        let timeout_ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        let fetch = SendFuture::new(JsFuture::from(window.fetch_with_request(&req)));
        let timer = sleep_ms(timeout_ms);
        let cancelled = cancel.cancelled();
        futures::pin_mut!(fetch, timer, cancelled);
        let resp_val = match select(select(fetch, timer), cancelled).await {
            Either::Left((Either::Left((r, _)), _)) => r.map_err(js_err)?,
            Either::Left((Either::Right(_), _)) => {
                abort.abort();
                return Err(LlmError::Timeout);
            }
            Either::Right(_) => {
                abort.abort();
                return Err(transport_err("请求已取消"));
            }
        };

        let resp = {
            let resp: Response = resp_val
                .dyn_into()
                .map_err(|_| transport_err("响应对象类型异常"))?;
            SendPtr::new(resp)
        };
        let status = resp.status();
        if !(200..300).contains(&status) {
            // 与 native 差一处：这里仍先取完整 `text()` 再截 4096 字符。
            // 浏览器自己会限制响应体规模，且 wasm 端拿不到字节流式读取的廉价路径；
            // native 侧已改为边读边丢（见 `read_error_body`）。
            let text = SendFuture::new(JsFuture::from(resp.text().map_err(js_err)?))
                .await
                .map_err(js_err)?;
            let body: String = text
                .as_string()
                .unwrap_or_default()
                .chars()
                .take(4096)
                .collect();
            return Err(LlmError::Http { status, body });
        }

        let reader: ReadableStreamDefaultReader = resp
            .body()
            .ok_or_else(|| transport_err("响应没有可读流"))?
            .get_reader()
            .dyn_into()
            .map_err(|_| transport_err("响应流读取器类型异常"))?;
        let reader = SendPtr::new(reader);
        let stream_cancel = cancel.clone();
        let stream = futures::stream::unfold(Some(reader), move |state| {
            let cancel = stream_cancel.clone();
            async move {
                let reader = state?;
                match next_chunk(&reader, &cancel).await {
                    Ok(Some(bytes)) => Some((Ok(bytes), Some(reader))),
                    Ok(None) => None,
                    Err(e) => Some((Err(e), None)),
                }
            }
        });
        Ok(Box::pin(stream))
    }
}

async fn next_chunk(
    reader: &SendPtr<ReadableStreamDefaultReader>,
    cancel: &Cancel,
) -> Result<Option<Vec<u8>>, LlmError> {
    let read = SendFuture::new(JsFuture::from(reader.read()));
    let cancelled = cancel.cancelled();
    futures::pin_mut!(read, cancelled);
    let result = match select(read, cancelled).await {
        Either::Left((r, _)) => r.map_err(|e| {
            if cancel.is_cancelled() {
                transport_err("请求已取消")
            } else {
                js_err(e)
            }
        })?,
        Either::Right(_) => return Err(transport_err("请求已取消")),
    };
    let done = js_sys::Reflect::get(&result, &JsValue::from_str("done"))
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if done {
        return Ok(None);
    }
    let value = js_sys::Reflect::get(&result, &JsValue::from_str("value"))
        .map_err(|_| transport_err("读取响应块失败"))?;
    let bytes = value
        .dyn_into::<Uint8Array>()
        .map_err(|_| transport_err("响应块类型异常"))?;
    Ok(Some(bytes.to_vec()))
}

/// 用浏览器 `setTimeout` 实现的异步等待。
fn sleep_ms(ms: i32) -> impl Future<Output = ()> {
    let (tx, rx) = oneshot::channel::<()>();
    let cb = Closure::once_into_js(move || {
        let _ = tx.send(());
    });
    if let Some(window) = web_sys::window() {
        let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
            cb.unchecked_ref::<js_sys::Function>(),
            ms,
        );
    }
    async move {
        let _ = rx.await;
    }
}

fn transport_err(msg: impl Into<String>) -> LlmError {
    LlmError::Transport(msg.into())
}

fn js_err(value: JsValue) -> LlmError {
    let message = value
        .as_string()
        .or_else(|| {
            js_sys::Reflect::get(&value, &JsValue::from_str("message"))
                .ok()
                .and_then(|v| v.as_string())
        })
        .unwrap_or_else(|| format!("{value:?}"));
    transport_err(message)
}

/// 把浏览器单线程环境下的 JS 句柄标记为 `Send + Sync`。
struct SendPtr<T>(T);

impl<T> SendPtr<T> {
    fn new(value: T) -> Self {
        Self(value)
    }
}

impl<T: Clone> Clone for SendPtr<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

// SAFETY: 仅在 wasm32（浏览器单线程）编译，不存在跨线程访问。
unsafe impl<T> Send for SendPtr<T> {}
unsafe impl<T> Sync for SendPtr<T> {}

impl<T> Deref for SendPtr<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

/// 把 `JsFuture` 等 `!Send` future 标记为 `Send`。
struct SendFuture<F>(F);

impl<F> SendFuture<F> {
    fn new(future: F) -> Self {
        Self(future)
    }
}

// SAFETY: 同上，仅 wasm32 单线程环境。
unsafe impl<F> Send for SendFuture<F> {}

impl<F: Future + Unpin> Future for SendFuture<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx)
    }
}
