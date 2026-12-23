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
            return Err(LlmError::Http {
                status: status.as_u16(),
                body: read_error_body(resp).await,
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

/// 错误体只读前 [`ERROR_BODY_LIMIT`] 字节。
///
/// 旧实现 `resp.text()` 先把整个 body 读进内存再截断——上限作用在读取之后，
/// 一个返回 GB 级错误体的网关照样能把进程撑爆。这里改成边读边丢。
const ERROR_BODY_LIMIT: usize = 4096;

async fn read_error_body(resp: reqwest::Response) -> String {
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::with_capacity(ERROR_BODY_LIMIT);
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else { break };
        let room = ERROR_BODY_LIMIT.saturating_sub(buf.len());
        if chunk.len() >= room {
            buf.extend_from_slice(&chunk[..room]);
            break;
        }
        buf.extend_from_slice(&chunk);
        if buf.len() == ERROR_BODY_LIMIT {
            break;
        }
    }
    truncate(String::from_utf8_lossy(&buf).into_owned(), ERROR_BODY_LIMIT)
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
