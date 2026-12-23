//! 纯同步 SSE 解码器：不依赖 IO 与运行时，可在宿主上直接单测。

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
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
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
        out
    }

    /// 流结束：处理残留的最后一行并分发未完成事件。
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut out = Vec::new();
        if !self.buf.is_empty() {
            let mut line = std::mem::take(&mut self.buf);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line).into_owned();
            self.process_line(&line, &mut out);
        }
        self.dispatch(&mut out);
        out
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
        let out = d.push(b"data: {\"a\":1}\n\ndata: [DONE]\n\n");
        assert_eq!(datas(out), vec!["{\"a\":1}", "[DONE]"]);
    }

    #[test]
    fn handles_chunk_boundaries_and_crlf() {
        let mut d = SseDecoder::new();
        let mut out = Vec::new();
        out.extend(d.push(b"data: hel"));
        out.extend(d.push(b"lo\r"));
        out.extend(d.push(b"\n\r\ndata: wor"));
        out.extend(d.push(b"ld\n\n"));
        assert_eq!(datas(out), vec!["hello", "world"]);
    }

    #[test]
    fn handles_multibyte_split_across_chunks() {
        let mut d = SseDecoder::new();
        let bytes = "data: 中文\n\n".as_bytes();
        let mut out = Vec::new();
        // 在 UTF-8 多字节字符中间切分
        for b in bytes {
            out.extend(d.push(&[*b]));
        }
        assert_eq!(datas(out), vec!["中文"]);
    }

    #[test]
    fn ignores_comments_and_joins_multiline_data() {
        let mut d = SseDecoder::new();
        let out = d.push(b": keep-alive\nevent: message\ndata: line1\ndata: line2\n\n");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].event.as_deref(), Some("message"));
        assert_eq!(out[0].data, "line1\nline2");
    }

    #[test]
    fn finish_flushes_trailing_data_without_blank_line() {
        let mut d = SseDecoder::new();
        assert!(d.push(b"data: tail").is_empty());
        let out = d.finish();
        assert_eq!(datas(out), vec!["tail"]);
    }
}
