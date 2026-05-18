use super::error::AppError;
use super::OutputChunk;
use bytes::Bytes;
use futures_util::Stream;
use serde_json::Value;
use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

// ---------- SSE line parser ----------
/// Processes incoming SSE bytes, splitting on `\n` at the byte level.
///
/// Keeps an **unparsed byte buffer**, splits only on complete `\n`-terminated
/// lines, validates each line with `from_utf8`, and carries any incomplete
/// trailing fragment forward. A 64 KiB chunk containing many lines is consumed
/// in one pass.
struct SseLineParser {
    buffer: Vec<u8>,
    /// Mirror the non-streaming path: drop reasoning even if an upstream that
    /// ignores `thinking: {type:"disabled"}` still sends it.
    disable_thinking: bool,
    /// First malformed frame seen; surfaced as `AppError::Parse` so a broken
    /// stream cannot silently produce truncated output and exit 0.
    parse_error: Option<String>,
    done: bool,
}

/// Upper bound on an unterminated SSE line, so a misbehaving server cannot
/// grow the parser's buffer without limit.
const MAX_PENDING_LINE_BYTES: usize = 64 * 1024;

impl SseLineParser {
    fn new(disable_thinking: bool) -> Self {
        Self {
            buffer: Vec::new(),
            disable_thinking,
            parse_error: None,
            done: false,
        }
    }

    fn take_parse_error(&mut self) -> Option<String> {
        self.parse_error.take()
    }

    fn fail(&mut self, message: String) {
        if self.parse_error.is_none() {
            self.parse_error = Some(message);
        }
        self.done = true;
    }

    /// Feed raw bytes into the parser and return any ready chunks.
    fn process(&mut self, bytes: &[u8], is_done: bool) -> Vec<OutputChunk> {
        let mut chunks = Vec::new();

        self.buffer.extend_from_slice(bytes);

        let mut start = 0usize;
        while let Some(offset) = self.buffer[start..].iter().position(|&b| b == b'\n') {
            let end = start + offset;
            let line = std::str::from_utf8(&self.buffer[start..end])
                .map(|s| s.strip_suffix('\r').unwrap_or(s).to_string());
            start = end + 1;
            if let Ok(line) = line {
                self.process_line(&line, &mut chunks);
            }
        }
        if start > 0 {
            self.buffer.drain(..start);
        }
        if self.buffer.len() > MAX_PENDING_LINE_BYTES {
            self.fail(format!(
                "SSE line exceeds {} bytes without a newline",
                MAX_PENDING_LINE_BYTES
            ));
            return chunks;
        }

        if is_done && !self.buffer.is_empty() {
            let rest = std::mem::take(&mut self.buffer);
            if let Ok(line) = std::str::from_utf8(&rest) {
                let line = line.strip_suffix('\r').unwrap_or(line);
                self.process_line(line, &mut chunks);
            }
        }

        chunks
    }

    fn process_line(&mut self, line: &str, chunks: &mut Vec<OutputChunk>) {
        if self.done {
            return;
        }
        let payload = match line.strip_prefix("data:") {
            Some(p) => p.strip_prefix(' ').unwrap_or(p),
            None => return,
        };
        if payload == "[DONE]" {
            self.done = true;
            return;
        }
        let val: Value = match serde_json::from_str(payload) {
            Ok(v) => v,
            Err(e) => {
                // Some providers send non-JSON keep-alives (`data: ping`);
                // ignore those, but a malformed JSON frame is a real parse
                // failure and must not leave the caller with truncated output.
                if payload.trim_start().starts_with('{') {
                    self.fail(format!("invalid SSE JSON frame: {e}"));
                }
                return;
            }
        };
        let delta = val
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|arr| arr.first())
            .and_then(|choice| choice.get("delta"));

        let Some(delta) = delta else { return; };

        let get_non_empty = |field: &str| -> Option<&str> {
            delta
                .get(field)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
        };

        // When thinking is disabled, drop reasoning even if an upstream ignores
        // the request flag — symmetric with the non-streaming `chat` path.
        if !self.disable_thinking && let Some(reasoning) = super::reasoning_field(delta) {
            chunks.push(OutputChunk::Reasoning(reasoning.to_string()));
        }

        if let Some(content) = get_non_empty("content") {
            chunks.push(OutputChunk::Content(content.to_string()));
        }
    }
}

// ---------- SSE Stream (implements `futures_util::Stream`) ----------
pub struct SseParser {
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    parser: SseLineParser,
    pending: VecDeque<OutputChunk>,
}

impl SseParser {
    pub fn new(
        inner: impl Stream<Item = Result<Bytes, reqwest::Error>> + Send + 'static,
        disable_thinking: bool,
    ) -> Self {
        Self {
            inner: Box::pin(inner),
            parser: SseLineParser::new(disable_thinking),
            pending: VecDeque::new(),
        }
    }
}

impl Stream for SseParser {
    type Item = Result<OutputChunk, AppError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if let Some(chunk) = self.pending.pop_front() {
                return Poll::Ready(Some(Ok(chunk)));
            }
            if let Some(error) = self.parser.take_parse_error() {
                return Poll::Ready(Some(Err(AppError::Parse(error))));
            }
            if self.parser.done {
                return Poll::Ready(None);
            }

            match self.inner.as_mut().poll_next(cx) {
                Poll::Ready(Some(Ok(bytes))) => {
                    let new_chunks = self.parser.process(&bytes, false);
                    self.pending.extend(new_chunks);
                }
                Poll::Ready(Some(Err(e))) => {
                    return Poll::Ready(Some(Err(AppError::Network(e))));
                }
                Poll::Ready(None) => {
                    let final_chunks = self.parser.process(&[], true);
                    self.pending.extend(final_chunks);
                    // EOF is terminal even without a `[DONE]` frame.
                    self.parser.done = true;
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reasoning(s: &str) -> OutputChunk {
        OutputChunk::Reasoning(s.to_string())
    }
    fn content(s: &str) -> OutputChunk {
        OutputChunk::Content(s.to_string())
    }

    fn simulate_with(disable_thinking: bool, payloads: &[&str]) -> Vec<OutputChunk> {
        let mut p = SseLineParser::new(disable_thinking);
        let mut out = Vec::new();
        for payload in payloads {
            out.extend(p.process(format!("data: {payload}\n").as_bytes(), false));
        }
        out.extend(p.process(&[], true));
        out
    }

    fn simulate(payloads: &[&str]) -> Vec<OutputChunk> {
        simulate_with(false, payloads)
    }

    #[test]
    fn test_empty_choices() {
        let mut p = SseLineParser::new(false);
        let chunks = p.process(b"data: {\"choices\":[]}", false);
        assert!(chunks.is_empty());
    }

    #[test]
    fn test_utf8_split_across_chunks() {
        let mut p = SseLineParser::new(false);
        let chunk1 = "\u{E4}\u{BD}\u{A0}\u{E5}\u{A5}".as_bytes();
        assert!(p.process(chunk1, false).is_empty());
        let chunk2: Vec<u8> = vec![0xBD, b'\n'];
        assert!(p.process(&chunk2, false).is_empty());
    }

    #[test]
    fn test_multiple_json_lines() {
        let mut p = SseLineParser::new(false);
        let data = b"data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\ndata: {\"choices\":[{\"delta\":{\"content\":\" World\"}}]}\n";
        assert_eq!(p.process(data, false), vec![content("Hello"), content(" World")]);
    }

    #[test]
    fn test_incomplete_line_accumulates() {
        let mut p = SseLineParser::new(false);
        let data = b"data: {\"choices\":[{\"delta\":{\"content\":\"Hel";
        assert!(p.process(data, false).is_empty());
        assert!(!p.buffer.is_empty());
        let data2 = b"lo\"}}]}\n";
        assert_eq!(p.process(data2, false), vec![content("Hello")]);
    }

    #[test]
    fn test_done_frame_stops_output() {
        let chunks = simulate(&[
            "{\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}",
            "[DONE]",
            "{\"choices\":[{\"delta\":{\"content\":\"World\"}}]}",
        ]);
        assert_eq!(chunks, vec![content("Hello")]);
    }

    #[test]
    fn test_done_flag_set() {
        let mut p = SseLineParser::new(false);
        p.process(b"data: [DONE]\n", false);
        assert!(p.done);
    }

    #[test]
    fn test_done_flushes_buffer() {
        let mut p = SseLineParser::new(false);
        let data = b"data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}";
        assert!(p.process(data, false).is_empty());
        assert_eq!(p.process(&[], true), vec![content("partial")]);
    }

    #[test]
    fn test_data_prefix_variants() {
        let chunks = simulate(&["{\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}"]);
        assert_eq!(chunks, vec![content("Hi")]);
    }

    #[test]
    fn test_reasoning_and_content_become_distinct_chunks() {
        let chunks = simulate(&[
            "{\"choices\":[{\"delta\":{\"reasoning_content\":\"Thinking\"}}]}",
            "{\"choices\":[{\"delta\":{\"reasoning_content\":\" more\"}}]}",
            "{\"choices\":[{\"delta\":{\"content\":\"Response\"}}]}",
        ]);
        assert_eq!(
            chunks,
            vec![reasoning("Thinking"), reasoning(" more"), content("Response")]
        );
    }

    #[test]
    fn test_reasoning_only_stream() {
        let chunks = simulate(&[
            "{\"choices\":[{\"delta\":{\"reasoning_content\":\"only reasoning\"}}]}",
        ]);
        assert_eq!(chunks, vec![reasoning("only reasoning")]);
    }

    #[test]
    fn test_disable_thinking_drops_reasoning_from_stream() {
        // An upstream that ignores `thinking: {type:"disabled"}` may still send
        // reasoning. Treat it exactly like the non-streaming `chat` path does:
        // keep content, drop reasoning.
        let chunks = simulate_with(
            true,
            &[
                "{\"choices\":[{\"delta\":{\"reasoning_content\":\"secret\"}}]}",
                "{\"choices\":[{\"delta\":{\"reasoning\":\"also secret\"}}]}",
                "{\"choices\":[{\"delta\":{\"content\":\"answer\"}}]}",
            ],
        );
        assert_eq!(chunks, vec![content("answer")]);
        assert!(!chunks.iter().any(|c| matches!(c, OutputChunk::Reasoning(_))));
    }

    #[tokio::test]
    async fn test_disable_thinking_on_sse_parser_stream() {
        use bytes::Bytes;
        use futures_util::StreamExt;
        let inner = futures_util::stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"secret\"}}]}\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"answer\"}}]}\n",
        ))]);
        let sse = SseParser::new(inner, true);
        let seen: Vec<OutputChunk> = sse.map(|r| r.unwrap()).collect().await;
        assert_eq!(seen, vec![content("answer")]);
    }

    #[test]
    fn test_openrouter_reasoning_field() {
        let chunks = simulate(&[
            "{\"choices\":[{\"delta\":{\"reasoning\":\"Let me think\"}}]}",
            "{\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}",
        ]);
        assert_eq!(chunks, vec![reasoning("Let me think"), content("Hello")]);
    }

    #[test]
    fn test_same_delta_prefers_reasoning_content() {
        let chunks = simulate(&[
            "{\"choices\":[{\"delta\":{\"reasoning_content\":\"native\",\"reasoning\":\"normalized\"}}]}",
        ]);
        assert_eq!(chunks, vec![reasoning("native")]);
    }

    #[test]
    fn test_empty_native_reasoning_falls_back() {
        let chunks = simulate(&[
            "{\"choices\":[{\"delta\":{\"reasoning_content\":\"\",\"reasoning\":\"fallback\"}}]}",
        ]);
        assert_eq!(chunks, vec![reasoning("fallback")]);
    }

    #[test]
    fn test_whitespace_reasoning_preserved_as_chunk() {
        // Emitter, not parser, decides whether whitespace starts a styled block.
        let chunks = simulate(&["{\"choices\":[{\"delta\":{\"reasoning_content\":\"\\n\"}}]}"]);
        assert_eq!(chunks, vec![reasoning("\n")]);
    }

    #[test]
    fn test_non_json_keepalive_is_ignored() {
        let mut p = SseLineParser::new(false);
        let chunks = p.process(
            b"data: ping\ndata: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n",
            false,
        );
        assert_eq!(chunks, vec![content("Hi")]);
        assert!(p.take_parse_error().is_none());
    }

    #[test]
    fn test_unterminated_line_is_bounded() {
        let mut p = SseLineParser::new(false);
        let huge = vec![b'x'; MAX_PENDING_LINE_BYTES + 1];
        p.process(&huge, false);
        assert!(p.take_parse_error().is_some());
        assert!(p.done);
    }

    #[tokio::test]
    async fn test_malformed_json_frame_is_reported_as_parse_error() {
        use bytes::Bytes;
        use futures_util::{StreamExt, stream};
        let inner = stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\ndata: {not json}\n",
        ))]);
        let mut sse = SseParser::new(inner, false);

        let mut seen = Vec::new();
        let mut errors = 0;
        while let Some(item) = sse.next().await {
            match item {
                Ok(chunk) => seen.push(chunk),
                Err(AppError::Parse(_)) => errors += 1,
                Err(e) => panic!("unexpected error: {e}"),
            }
        }
        assert_eq!(seen, vec![content("Hello")]);
        assert_eq!(errors, 1);
    }

    #[tokio::test]
    async fn test_poll_next_ends_on_done_with_open_stream() {
        use bytes::Bytes;
        use futures_util::{StreamExt, stream};
        use std::time::Duration;
        use tokio::time;
        let inner = stream::iter(vec![Ok::<_, reqwest::Error>(Bytes::from(
            "data:{\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\ndata: [DONE]\n",
        ))])
        .chain(stream::pending());
        let sse = SseParser::new(inner, false);
        let result = time::timeout(Duration::from_secs(2), async {
            sse.map(|r| r.unwrap()).collect::<Vec<_>>().await
        })
        .await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), vec![content("Hello")]);
    }
}
