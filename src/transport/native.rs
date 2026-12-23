//! native 传输：reqwest（rustls）。

use std::sync::OnceLock;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;

use crate::context::Cancel;
use crate::error::LlmError;

use super::{ByteStream, Transport};

pub(crate) struct NativeTransport;

/// 进程级共享的连接池：每轮新建 `Client` 会让连接复用与 TLS 会话全部作废，
/// 多轮工具循环就退化成多轮 TCP + TLS 握手。`OnceLock` 承载的是不可变句柄，
/// 不构成可变全局状态。
fn shared_client() -> Result<&'static reqwest::Client, LlmError> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    match CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .build()
            .map_err(|e| e.to_string())
    }) {
        Ok(client) => Ok(client),
        Err(msg) => Err(LlmError::Transport(msg.clone())),
    }
}

#[async_trait]
impl Transport for NativeTransport {
    async fn post(
        &self,
        url: &str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        cancel: &Cancel,
        timeout: Duration,
    ) -> Result<ByteStream, LlmError> {
        let client = shared_client()?;
        let mut req = client.post(url).timeout(timeout).body(body);
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let resp = tokio::select! {
            _ = cancel.cancelled() => return Err(LlmError::Transport("cancelled".to_string())),
            r = req.send() => r.map_err(map_err)?,
        };
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(LlmError::Http {
                status: status.as_u16(),
                body: truncate(body, 4096),
            });
        }
        let stream = resp
            .bytes_stream()
            .map(|r| r.map(|b| b.to_vec()).map_err(map_err));
        Ok(Box::pin(stream))
    }
}

fn map_err(e: reqwest::Error) -> LlmError {
    if e.is_timeout() {
        LlmError::Timeout
    } else {
        LlmError::Transport(e.to_string())
    }
}

fn truncate(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push('…');
    }
    s
}
