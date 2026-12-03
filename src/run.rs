use crate::client::{ApiClient, AppError, OutputChunk};
use crate::message::Message;
use futures_util::StreamExt;
use std::io::Write;

const DIM_ITALIC: &str = "\x1b[2;3m";
const RESET: &str = "\x1b[0m";

/// Write one piece of output and flush immediately, so streaming tokens are
/// not held back by a buffered writer.
fn write_and_flush<W: Write>(out: &mut W, text: &str) -> Result<(), AppError> {
    out.write_all(text.as_bytes())?;
    out.flush()?;
    Ok(())
}

/// Inputs for one completion run.
pub struct RunOptions<'a> {
    pub model: &'a str,
    /// The full message list for this run. Today the CLI builds either
    /// `[system?, user]`, but the runner is deliberately agnostic — a future
    /// multi-turn session or tool loop simply supplies a longer list. Owned so
    /// the options value stays self-contained (no borrow of a separate Vec).
    pub messages: Vec<Message>,
    /// Send `thinking: {type:"disabled"}` so the model does not think at all.
    pub disable_thinking: bool,
    pub stream: bool,
    /// Colour reasoning on stderr (only true when stderr is a terminal).
    pub color: bool,
}

/// The collected result of one run. `answer` is the exact bytes written to
/// stdout (content only, no reasoning), captured so a future session layer can
/// append the assistant turn without re-reading stdout or touching this file.
/// `reasoning` is the full thinking text received from the model (including
/// late deltas that are captured but not forwarded to stderr), collected for
/// the optional request log; it never enters the message list or stdout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutcome {
    pub answer: String,
    pub reasoning: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Think,
    Content,
}

/// Routes chunks to two output channels and owns the styling state machine.
///
/// stdout receives `Content` only — never a reasoning byte, never an ANSI code.
/// stderr receives `Reasoning` only, optionally wrapped in dim + italic.
struct Emitter<O: Write, E: Write> {
    out: O,
    err: E,
    color: bool,
    phase: Phase,
    styled: bool,
    reasoning_seen: bool,
    /// Whether the last visible byte written to stderr was a newline. ANSI
    /// colour codes do not count as visible text. Used to avoid a dangling
    /// prompt after a thinking-only response without adding blank lines.
    err_ends_with_newline: bool,
    /// Exact content bytes written to stdout, collected for a future session
    /// layer. Reasoning is never captured — it must not enter the message list.
    answer: String,
    /// Full reasoning text received, collected for the request log. Late
    /// deltas after content starts are captured here but not forwarded to
    /// stderr. Kept here (never in `answer`) so stdout stays byte-clean.
    reasoning: String,
}

impl<O: Write, E: Write> Emitter<O, E> {
    fn new(out: O, err: E, color: bool) -> Self {
        Self {
            out,
            err,
            color,
            phase: Phase::Think,
            styled: false,
            reasoning_seen: false,
            err_ends_with_newline: true,
            answer: String::new(),
            reasoning: String::new(),
        }
    }

    /// Write visible text to stderr and track whether it ended in a newline.
    fn write_err_text(&mut self, text: &str) -> Result<(), AppError> {
        write_and_flush(&mut self.err, text)?;
        self.err_ends_with_newline = text.ends_with('\n');
        Ok(())
    }

    fn emit(&mut self, chunk: OutputChunk) -> Result<(), AppError> {
        match chunk {
            OutputChunk::Reasoning(text) => {
                // Keep the complete reasoning for the optional request log,
                // regardless of whether this delta is displayed (late deltas
                // after content are dropped from stderr). It is never written
                // to stdout and never enters the message list.
                self.reasoning.push_str(&text);
                // Once the answer has started, later reasoning is dropped
                // (rare but valid) — never switch back to the Think phase.
                if self.phase == Phase::Content {
                    return Ok(());
                }
                // Leading whitespace-only deltas must not start a styled block.
                if !self.reasoning_seen && text.trim().is_empty() {
                    return Ok(());
                }
                if self.color && !self.styled {
                    write_and_flush(&mut self.err, DIM_ITALIC)?;
                    self.styled = true;
                }
                self.reasoning_seen = true;
                self.write_err_text(&text)
            }
            OutputChunk::Content(text) => {
                // Capture every content byte, including whitespace-only deltas,
                // so `answer` is byte-identical to stdout.
                self.answer.push_str(&text);
                if text.trim().is_empty() {
                    // Forward verbatim for byte parity, but don't end Think yet.
                    return write_and_flush(&mut self.out, &text);
                }
                if self.phase == Phase::Think && self.reasoning_seen {
                    if self.styled {
                        write_and_flush(&mut self.err, RESET)?;
                        self.styled = false;
                    }
                    // A blank line separates the grey thinking from the answer.
                    self.write_err_text("\n")?;
                }
                self.phase = Phase::Content;
                write_and_flush(&mut self.out, &text)
            }
        }
    }

    /// Restore the terminal and close the thinking block on stderr.
    fn finish(&mut self) -> Result<(), AppError> {
        if self.styled {
            write_and_flush(&mut self.err, RESET)?;
            self.styled = false;
        }
        // A thinking-only response (or a stream truncated in Think) would
        // otherwise leave the shell prompt dangling after the grey text. Add
        // one newline only when needed, so reasoning that already ends in a
        // newline does not gain a blank line.
        if self.phase == Phase::Think && self.reasoning_seen && !self.err_ends_with_newline {
            self.write_err_text("\n")?;
        }
        Ok(())
    }
}

/// Execute one conversational turn: content to `out`, reasoning to `err`.
///
/// This is the single control-flow seam of the program. Today a turn is one
/// API call. Adding tools later means looping here — call the client, inspect
/// for tool calls, execute them, append their results as messages, and call
/// again — without changing the CLI, config, output routing or session layer.
///
/// Lives in the library so it can be tested with a mock [`ApiClient`] and
/// captured writers; `main` only resolves CLI, config and prompt.
pub async fn run_with<C, O, E>(
    client: &C,
    opts: &RunOptions<'_>,
    out: O,
    err: E,
) -> Result<RunOutcome, AppError>
where
    C: ApiClient + ?Sized,
    O: Write,
    E: Write,
{
    let mut emitter = Emitter::new(out, err, opts.color);
    // `run_turn` returns early on `?`, but `finish` must always run so a
    // mid-stream error cannot leave the terminal stuck in dim + italic.
    let result = run_turn(client, opts, &mut emitter).await;
    let finish = emitter.finish();
    result.and(finish).map(|()| RunOutcome {
        answer: emitter.answer,
        reasoning: emitter.reasoning,
    })
}

/// Feed chunks into `emitter`. Kept separate from [`run_with`] so that a `?`
/// here never skips the terminal reset in `finish`.
async fn run_turn<C, O, E>(
    client: &C,
    opts: &RunOptions<'_>,
    emitter: &mut Emitter<O, E>,
) -> Result<(), AppError>
where
    C: ApiClient + ?Sized,
    O: Write,
    E: Write,
{
    if opts.stream {
        let mut stream = client
            .chat_stream(opts.model, &opts.messages, opts.disable_thinking)
            .await?;
        while let Some(chunk) = stream.next().await {
            emitter.emit(chunk?)?;
        }
    } else {
        let chunks = client
            .chat(opts.model, &opts.messages, opts.disable_thinking)
            .await?;
        for chunk in chunks {
            emitter.emit(chunk)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::Role;
    use async_trait::async_trait;
    use futures_util::stream;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    struct MockClient {
        chunks: Mutex<Vec<Result<OutputChunk, AppError>>>,
        reply: Mutex<Vec<OutputChunk>>,
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl MockClient {
        fn new(chunks: Vec<Result<OutputChunk, AppError>>, reply: Vec<OutputChunk>) -> Self {
            Self {
                chunks: Mutex::new(chunks),
                reply: Mutex::new(reply),
                calls: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    #[async_trait]
    impl ApiClient for MockClient {
        async fn chat(
            &self,
            model: &str,
            messages: &[Message],
            disable_thinking: bool,
        ) -> Result<Vec<OutputChunk>, AppError> {
            let roles: Vec<&str> = messages.iter().map(|m| role_name(&m.role)).collect();
            self.calls.lock().unwrap().push(format!(
                "chat model={model} roles={roles:?} disable_thinking={disable_thinking}"
            ));
            Ok(self.reply.lock().unwrap().clone())
        }

        async fn chat_stream(
            &self,
            model: &str,
            messages: &[Message],
            disable_thinking: bool,
        ) -> Result<
            Pin<Box<dyn futures_util::Stream<Item = Result<OutputChunk, AppError>> + Send>>,
            AppError,
        > {
            let roles: Vec<&str> = messages.iter().map(|m| role_name(&m.role)).collect();
            self.calls.lock().unwrap().push(format!(
                "stream model={model} roles={roles:?} disable_thinking={disable_thinking}"
            ));
            let chunks = std::mem::take(&mut *self.chunks.lock().unwrap());
            Ok(Box::pin(stream::iter(chunks)))
        }
    }

    fn role_name(role: &Role) -> &'static str {
        match role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
        }
    }

    /// Build a RunOptions with a standard `[system?, user]` message list.
    fn options<'a>(
        model: &'a str,
        prompt: &'a str,
        system: Option<&'a str>,
        disable_thinking: bool,
        stream: bool,
        color: bool,
    ) -> RunOptions<'a> {
        let mut messages = Vec::new();
        if let Some(sys) = system {
            messages.push(Message::system(sys));
        }
        messages.push(Message::user(prompt));
        RunOptions {
            model,
            messages,
            disable_thinking,
            stream,
            color,
        }
    }

    #[derive(Default)]
    struct RecordingWriter {
        data: Vec<u8>,
        events: Vec<String>,
    }

    impl Write for RecordingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.data.extend_from_slice(buf);
            self.events
                .push(format!("write:{}", String::from_utf8_lossy(buf)));
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.events.push("flush".to_string());
            Ok(())
        }
    }

    fn reasoning(s: &str) -> OutputChunk {
        OutputChunk::Reasoning(s.to_string())
    }
    fn content(s: &str) -> OutputChunk {
        OutputChunk::Content(s.to_string())
    }

    #[tokio::test]
    async fn test_streaming_routes_channels_and_flushes() {
        let client = MockClient::new(
            vec![
                Ok(reasoning("Let me think")),
                Ok(reasoning(" harder")),
                Ok(content("Hel")),
                Ok(content("lo")),
            ],
            vec![],
        );
        let mut out = RecordingWriter::default();
        let mut err = RecordingWriter::default();
        run_with(
            &client,
            &options("m", "hi", None, false, true, false),
            &mut out,
            &mut err,
        )
        .await
        .unwrap();

        assert_eq!(String::from_utf8(out.data).unwrap(), "Hello");
        assert_eq!(String::from_utf8(err.data).unwrap(), "Let me think harder\n");
        // every chunk is flushed
        assert_eq!(out.events.iter().filter(|e| *e == "flush").count(), 2);
        assert_eq!(err.events.iter().filter(|e| *e == "flush").count(), 3);
    }

    #[tokio::test]
    async fn test_reasoning_only_response_has_empty_stdout() {
        let client = MockClient::new(
            vec![Ok(reasoning("only thinking")), Ok(reasoning("\n"))],
            vec![],
        );
        let mut out = RecordingWriter::default();
        let mut err = RecordingWriter::default();
        run_with(
            &client,
            &options("m", "hi", None, false, true, false),
            &mut out,
            &mut err,
        )
        .await
        .unwrap();

        assert!(out.data.is_empty(), "reasoning must never reach stdout");
        assert_eq!(String::from_utf8(err.data).unwrap(), "only thinking\n");
    }

    #[tokio::test]
    async fn test_content_only_response_has_empty_stderr() {
        let client = MockClient::new(vec![Ok(content("plain answer"))], vec![]);
        let mut out = RecordingWriter::default();
        let mut err = RecordingWriter::default();
        run_with(
            &client,
            &options("m", "hi", None, false, true, false),
            &mut out,
            &mut err,
        )
        .await
        .unwrap();

        assert_eq!(String::from_utf8(out.data).unwrap(), "plain answer");
        assert!(err.data.is_empty());
    }

    #[tokio::test]
    async fn test_markdown_in_reasoning_never_pollutes_stdout() {
        let tricky = "# heading\n* bullet\n```rust\nfn main() {}\n```";
        let client = MockClient::new(
            vec![Ok(reasoning(tricky)), Ok(content("clean body"))],
            vec![],
        );
        let mut out = RecordingWriter::default();
        let mut err = RecordingWriter::default();
        run_with(
            &client,
            &options("m", "hi", None, false, true, false),
            &mut out,
            &mut err,
        )
        .await
        .unwrap();

        let stdout = String::from_utf8(out.data).unwrap();
        assert_eq!(stdout, "clean body");
        assert!(!stdout.contains('#'));
        assert!(!stdout.contains('*'));
        assert!(!stdout.contains("```"));
    }

    #[tokio::test]
    async fn test_styling_starts_and_resets_and_never_touches_stdout() {
        let client = MockClient::new(
            vec![Ok(reasoning("thinking")), Ok(content("body"))],
            vec![],
        );
        let mut out = RecordingWriter::default();
        let mut err = RecordingWriter::default();
        run_with(
            &client,
            &options("m", "hi", None, false, true, true),
            &mut out,
            &mut err,
        )
        .await
        .unwrap();

        assert!(!out.data.windows(2).any(|w| w == [0x1b, b'[']));
        assert_eq!(String::from_utf8(out.data).unwrap(), "body");
        assert_eq!(
            String::from_utf8(err.data).unwrap(),
            "\x1b[2;3mthinking\x1b[0m\n"
        );
    }

    #[tokio::test]
    async fn test_styling_resets_when_stream_ends_in_think() {
        let client = MockClient::new(vec![Ok(reasoning("unfinished"))], vec![]);
        let mut out = RecordingWriter::default();
        let mut err = RecordingWriter::default();
        run_with(
            &client,
            &options("m", "hi", None, false, true, true),
            &mut out,
            &mut err,
        )
        .await
        .unwrap();

        assert_eq!(
            String::from_utf8(err.data).unwrap(),
            "\x1b[2;3munfinished\x1b[0m\n"
        );
    }

    #[tokio::test]
    async fn test_thinking_ending_in_newline_gets_no_extra_blank_line() {
        let client = MockClient::new(vec![Ok(reasoning("done\n"))], vec![]);
        let mut out = RecordingWriter::default();
        let mut err = RecordingWriter::default();
        run_with(
            &client,
            &options("m", "hi", None, false, true, true),
            &mut out,
            &mut err,
        )
        .await
        .unwrap();

        assert_eq!(
            String::from_utf8(err.data).unwrap(),
            "\x1b[2;3mdone\n\x1b[0m"
        );
    }

    #[tokio::test]
    async fn test_late_reasoning_after_content_is_dropped() {
        let client = MockClient::new(
            vec![
                Ok(reasoning("first")),
                Ok(content("body")),
                Ok(reasoning("late")),
            ],
            vec![],
        );
        let mut out = RecordingWriter::default();
        let mut err = RecordingWriter::default();
        run_with(
            &client,
            &options("m", "hi", None, false, true, false),
            &mut out,
            &mut err,
        )
        .await
        .unwrap();

        assert_eq!(String::from_utf8(out.data).unwrap(), "body");
        assert!(!String::from_utf8(err.data).unwrap().contains("late"));
    }

    #[tokio::test]
    async fn test_streaming_and_non_streaming_stdout_byte_identical() {
        let chunks = vec![
            Ok(reasoning("think")),
            Ok(content("Hello ")),
            Ok(content("world")),
        ];
        let reply = vec![reasoning("think"), content("Hello world")];
        let client = MockClient::new(chunks, reply);

        let mut out_s = RecordingWriter::default();
        let mut err_s = RecordingWriter::default();
        run_with(
            &client,
            &options("m", "hi", None, false, true, false),
            &mut out_s,
            &mut err_s,
        )
        .await
        .unwrap();

        let mut out_n = RecordingWriter::default();
        let mut err_n = RecordingWriter::default();
        run_with(
            &client,
            &options("m", "hi", None, false, false, false),
            &mut out_n,
            &mut err_n,
        )
        .await
        .unwrap();

        assert_eq!(out_s.data, out_n.data, "stdout must be byte-identical");
        // stderr is diagnostic output: byte parity is not promised because the
        // upstream may split reasoning deltas differently across modes. Only
        // assert that reasoning reached stderr on both paths.
        assert!(String::from_utf8_lossy(&err_s.data).contains("think"));
        assert!(String::from_utf8_lossy(&err_n.data).contains("think"));
    }

    #[tokio::test]
    async fn test_outcome_answer_is_byte_identical_to_stdout() {
        // The captured answer is what a future session layer will append as
        // the assistant turn. It must match stdout exactly — including a
        // whitespace-only delta — but never contain reasoning.
        let client = MockClient::new(
            vec![
                Ok(reasoning("think")),
                Ok(content("Hello ")),
                Ok(content("  ")),
                Ok(content("world")),
            ],
            vec![],
        );
        let mut out = RecordingWriter::default();
        let mut err = RecordingWriter::default();
        let outcome = run_with(
            &client,
            &options("m", "hi", None, false, true, false),
            &mut out,
            &mut err,
        )
        .await
        .unwrap();

        assert_eq!(outcome.answer, String::from_utf8(out.data).unwrap());
        assert_eq!(outcome.answer, "Hello   world");
        assert!(!outcome.answer.contains("think"));
    }

    #[tokio::test]
    async fn test_non_streaming_writes_each_channel_once() {
        let client = MockClient::new(
            vec![],
            vec![reasoning("think"), content("answer")],
        );
        let mut out = RecordingWriter::default();
        let mut err = RecordingWriter::default();
        run_with(
            &client,
            &options("m", "hi", None, false, false, false),
            &mut out,
            &mut err,
        )
        .await
        .unwrap();

        assert_eq!(out.events, vec!["write:answer", "flush"]);
        assert_eq!(err.events, vec!["write:think", "flush", "write:\n", "flush"]);
    }

    #[tokio::test]
    async fn test_disable_thinking_flag_is_forwarded() {
        let client = MockClient::new(vec![Ok(content("x"))], vec![content("y")]);
        let mut out = RecordingWriter::default();
        let mut err = RecordingWriter::default();
        run_with(
            &client,
            &options("model-x", "the prompt", Some("sys"), true, true, false),
            &mut out,
            &mut err,
        )
        .await
        .unwrap();

        assert_eq!(
            client.calls.lock().unwrap()[0],
            "stream model=model-x roles=[\"system\", \"user\"] disable_thinking=true"
        );
    }

    #[tokio::test]
    async fn test_stream_error_is_propagated_after_written_chunks() {
        let client = MockClient::new(
            vec![Ok(content("partial")), Err(AppError::Parse("boom".into()))],
            vec![],
        );
        let mut out = RecordingWriter::default();
        let mut err = RecordingWriter::default();
        let err_result = run_with(
            &client,
            &options("m", "hi", None, false, true, false),
            &mut out,
            &mut err,
        )
        .await
        .unwrap_err();

        assert_eq!(err_result.classify(), (5, "Parse error: boom".to_string()));
        assert_eq!(String::from_utf8(out.data).unwrap(), "partial");
    }

    #[tokio::test]
    async fn test_styling_resets_after_mid_stream_error() {
        let client = MockClient::new(
            vec![
                Ok(reasoning("thinking")),
                Err(AppError::Parse("boom".into())),
            ],
            vec![],
        );
        let mut out = RecordingWriter::default();
        let mut err = RecordingWriter::default();
        let err_result = run_with(
            &client,
            &options("m", "hi", None, false, true, true),
            &mut out,
            &mut err,
        )
        .await
        .unwrap_err();

        // The original error is preserved and the terminal is reset.
        assert_eq!(err_result.classify(), (5, "Parse error: boom".to_string()));
        assert_eq!(
            String::from_utf8(err.data).unwrap(),
            "\x1b[2;3mthinking\x1b[0m\n"
        );
        assert!(out.data.is_empty());
    }

    #[tokio::test]
    async fn test_io_error_is_reported_as_exit_code_4() {
        struct FailingWriter;
        impl Write for FailingWriter {
            fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "closed",
                ))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let client = MockClient::new(vec![Ok(content("x"))], vec![]);
        let err = run_with(
            &client,
            &options("m", "hi", None, false, true, false),
            FailingWriter,
            RecordingWriter::default(),
        )
        .await
        .unwrap_err();
        let (code, message) = err.classify();
        assert_eq!(code, 4);
        assert!(message.contains("IO error"));
    }
}
