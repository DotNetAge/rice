//! 纯同步 SSE 解码器：不依赖 IO 与运行时，可在宿主上直接单测。

use crate::error::LlmError;

/// 单行 / 单事件缓冲上限。
///
/// 一个正常 `data:` 行的体积是几十字节到几 KB（一个 delta 的 JSON）。缓冲只增不减
/// 的唯一可能是端点持续输出不含换行的字节：没有上限的话，一个坏端点就能让解码器
/// 吃到 OOM。超限转协议错误，把故障挡在内存之外。
const MAX_BUFFER: usize = 1024 * 1024;

/// 一个已分发的 SSE 事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseEvent {
    /// `event:` 字段（OpenAI 不使用，保留透传）。
    pub event: Option<String>,
    /// 同一事件多行 `data:` 以 `\n` 连接后的内容。
    pub data: String,
}

/// 增量 SSE 解码器：喂入任意切分的字节块，吐出完整事件。
#[derive(Default)]
pub struct SseDecoder {
    buf: Vec<u8>,
    data: Vec<String>,
    event: Option<String>,
}

impl SseDecoder {
    /// 创建解码器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂入字节块，返回本块内已完整的事件。
    ///
    /// 残留行（尚无 `\n`）超过 [`MAX_BUFFER`] 时返回 `LlmError::Protocol`，
    /// 解码器状态不再可用。
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>, LlmError> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        let mut start = 0;
        while let Some(pos) = self.buf[start..].iter().position(|&b| b == b'\n') {
            let line_end = start + pos;
            let mut line = &self.buf[start..line_end];
            if line.last() == Some(&b'\r') {
                line = &line[..line.len() - 1];
            }
            let line = String::from_utf8_lossy(line).into_owned();
            self.process_line(&line, &mut out);
            start = line_end + 1;
        }
        self.buf.drain(..start);
        if self.buf.len() > MAX_BUFFER {
            return Err(LlmError::Protocol(format!(
                "SSE 单行超过 {MAX_BUFFER} 字节上限，解码器已中止"
            )));
        }
        Ok(out)
    }

    /// 流结束：处理残留的最后一行并分发未完成事件。
    pub fn finish(&mut self) -> Result<Vec<SseEvent>, LlmError> {
        let mut out = Vec::new();
        if !self.buf.is_empty() {
            if self.buf.len() > MAX_BUFFER {
                return Err(LlmError::Protocol(format!(
                    "SSE 单行超过 {MAX_BUFFER} 字节上限，解码器已中止"
                )));
            }
            let mut line = std::mem::take(&mut self.buf);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line).into_owned();
            self.process_line(&line, &mut out);
        }
        self.dispatch(&mut out);
        Ok(out)
    }

    fn process_line(&mut self, line: &str, out: &mut Vec<SseEvent>) {
        if line.is_empty() {
            self.dispatch(out);
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.find(':') {
            Some(i) => {
                let (field, rest) = line.split_at(i);
                let value = &rest[1..];
                (field, value.strip_prefix(' ').unwrap_or(value))
            }
            None => (line, ""),
        };
        match field {
            "data" => self.data.push(value.to_string()),
            "event" => self.event = Some(value.to_string()),
            _ => {}
        }
    }

    fn dispatch(&mut self, out: &mut Vec<SseEvent>) {
        if self.data.is_empty() && self.event.is_none() {
            return;
        }
        let data = self.data.join("\n");
        let event = self.event.take();
        self.data.clear();
        out.push(SseEvent { event, data });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn datas(events: Vec<SseEvent>) -> Vec<String> {
        events.into_iter().map(|e| e.data).collect()
    }

    #[test]
    fn decodes_basic_events() {
        let mut d = SseDecoder::new();
        let out = d.push(b"data: {\"a\":1}\n\ndata: [DONE]\n\n").unwrap();
        assert_eq!(datas(out), vec!["{\"a\":1}", "[DONE]"]);
    }

    #[test]
    fn handles_chunk_boundaries_and_crlf() {
        let mut d = SseDecoder::new();
        let mut out = Vec::new();
        out.extend(d.push(b"data: hel").unwrap());
        out.extend(d.push(b"lo\r").unwrap());
        out.extend(d.push(b"\n\r\ndata: wor").unwrap());
        out.extend(d.push(b"ld\n\n").unwrap());
        assert_eq!(datas(out), vec!["hello", "world"]);
    }

    #[test]
    fn handles_multibyte_split_across_chunks() {
        let mut d = SseDecoder::new();
        let bytes = "data: 中文\n\n".as_bytes();
        let mut out = Vec::new();
        // 在 UTF-8 多字节字符中间切分
        for b in bytes {
            out.extend(d.push(&[*b]).unwrap());
        }
        assert_eq!(datas(out), vec!["中文"]);
    }

    #[test]
    fn ignores_comments_and_joins_multiline_data() {
        let mut d = SseDecoder::new();
        let out = d
            .push(b": keep-alive\nevent: message\ndata: line1\ndata: line2\n\n")
            .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].event.as_deref(), Some("message"));
        assert_eq!(out[0].data, "line1\nline2");
    }

    #[test]
    fn finish_flushes_trailing_data_without_blank_line() {
        let mut d = SseDecoder::new();
        assert!(d.push(b"data: tail").unwrap().is_empty());
        let out = d.finish().unwrap();
        assert_eq!(datas(out), vec!["tail"]);
    }

    #[test]
    fn rejects_line_beyond_buffer_cap() {
        let mut d = SseDecoder::new();
        // 一次塞进超过上限且不含换行的数据：必须报协议错误而不是继续吃内存。
        let huge = vec![b'a'; MAX_BUFFER + 1];
        let err = d.push(&huge).unwrap_err();
        assert!(matches!(err, LlmError::Protocol(msg) if msg.contains("上限")));
    }

    #[test]
    fn long_line_within_cap_still_decodes() {
        let mut d = SseDecoder::new();
        let mut payload = b"data: ".to_vec();
        payload.extend(std::iter::repeat_n(b'x', MAX_BUFFER / 2));
        payload.extend_from_slice(b"\n\n");
        let out = d.push(&payload).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].data.len(), MAX_BUFFER / 2);
    }
}
