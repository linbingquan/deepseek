//! Tests for the `--execute` (natural-language shell command) feature.

use async_trait::async_trait;
use deepseek::{
    Action, ApiClient, AppError, Content, ExecuteDecision, ExecuteOptions, Message, OutputChunk,
    Role, Shell, clean_command, describe_command, detect_shell_from, execute, extract_code_block,
    menu_prompt, parse_action, read_action_line_mode, run_shell_command, strip_desktop_qualifier,
    strip_think_tags,
};
use deepseek::config::{PromptSources, SystemPromptConfig};
use deepseek::record::RecordConfig;
#[cfg(feature = "interactive")]
use deepseek::{copy_command, copy_via};
use futures_util::stream;
use std::io::Cursor;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// Answer cleaning
// ---------------------------------------------------------------------------

#[test]
fn strip_think_removes_closed_and_unterminated_blocks() {
    assert_eq!(strip_think_tags("a<think>hmm</think>b"), "ab");
    assert_eq!(strip_think_tags("a<think>unfinished"), "a");
    assert_eq!(strip_think_tags("plain answer"), "plain answer");
    assert_eq!(strip_think_tags("<think></think>ls"), "ls");
}

#[test]
fn extract_code_block_handles_languages_and_plain_fences() {
    assert_eq!(extract_code_block("```bash\nls -la\n```"), "ls -la\n");
    assert_eq!(extract_code_block("```\necho hi\n```"), "echo hi\n");
    assert_eq!(extract_code_block("echo hi"), "echo hi");
    // An incomplete fence / bare language tag must not become a command.
    assert_eq!(extract_code_block("```bash"), "");
    assert_eq!(extract_code_block("```"), "");
    assert_eq!(clean_command("```bash"), None);
}

#[test]
fn clean_command_covers_fences_think_tags_and_whitespace() {
    assert_eq!(clean_command("```bash\nls -la\n```").unwrap(), "ls -la");
    assert_eq!(
        clean_command("<think>thinking out loud</think>echo hi").unwrap(),
        "echo hi"
    );
    assert_eq!(clean_command("  echo hi  ").unwrap(), "echo hi");
    assert_eq!(clean_command("```\n\n```"), None);
    assert_eq!(clean_command("<think>never closed"), None);
}

// ---------------------------------------------------------------------------
// Shell detection & prompt
// ---------------------------------------------------------------------------

#[test]
fn shell_detection_respects_precedence_and_argument_mapping() {
    assert_eq!(
        detect_shell_from(Some("/bin/zsh".into()), Some("/bin/bash".into()), false),
        Shell::new("zsh", "/bin/zsh", "-c")
    );
    assert_eq!(
        detect_shell_from(None, None, false),
        Shell::new("sh", "/bin/sh", "-c")
    );
    assert_eq!(
        detect_shell_from(Some("pwsh.exe".into()), None, true),
        Shell::new("pwsh", "pwsh.exe", "-Command")
    );
    assert_eq!(
        detect_shell_from(None, None, true),
        Shell::new("cmd", "cmd.exe", "/C")
    );
    // An explicitly empty DEEPSEEK_SHELL means "unset": fall back to $SHELL,
    // and only then to the platform default.
    assert_eq!(
        detect_shell_from(Some("".into()), Some("/bin/zsh".into()), false),
        Shell::new("zsh", "/bin/zsh", "-c")
    );
    assert_eq!(
        detect_shell_from(Some("".into()), Some("".into()), false),
        Shell::new("sh", "/bin/sh", "-c")
    );
}

#[test]
fn shell_prompt_interpolates_shell_and_platform() {
    let prompt = deepseek::execute::build_shell_prompt(
        &Shell::new("bash", "/bin/bash", "-c"),
        "Ubuntu 24.04 (linux x86_64)",
    );
    assert!(prompt.contains("bash commands for Ubuntu 24.04 (linux x86_64)"));
    assert!(!prompt.contains('{'), "no unresolved placeholders");
}

#[test]
fn strip_desktop_qualifier_removes_gui_edition_but_keeps_distro() {
    assert_eq!(
        strip_desktop_qualifier("Fedora Linux 45 (COSMIC)"),
        "Fedora Linux 45"
    );
    assert_eq!(
        strip_desktop_qualifier("Linux Mint 22 (Xfce Edition)"),
        "Linux Mint 22"
    );
    // No trailing ')' — leave untouched.
    assert_eq!(
        strip_desktop_qualifier("Ubuntu 24.04.3 LTS"),
        "Ubuntu 24.04.3 LTS"
    );
    // Parenthesis with no preceding space (not an edition qualifier).
    assert_eq!(strip_desktop_qualifier("generic(x86)"), "generic(x86)");
    // Leading whitespace is trimmed.
    assert_eq!(strip_desktop_qualifier("  Fedora 41 (KDE)  "), "Fedora 41");
}

// ---------------------------------------------------------------------------
// Menu input
// ---------------------------------------------------------------------------

#[test]
fn parse_action_defaults_to_execute_and_rejects_unknown() {
    assert_eq!(parse_action(""), Some(Action::Execute));
    assert_eq!(parse_action("e"), Some(Action::Execute));
    assert_eq!(parse_action("r\n"), Some(Action::Revise));
    assert_eq!(parse_action("d"), Some(Action::Describe));
    assert_eq!(parse_action("Q"), Some(Action::Quit));
    #[cfg(feature = "interactive")]
    assert_eq!(parse_action("c"), Some(Action::Copy));
    assert_eq!(parse_action("maybe"), None);
}

#[test]
fn menu_prompt_uses_full_words_and_aichat_separator() {
    let plain = menu_prompt(false);
    #[cfg(feature = "interactive")]
    assert_eq!(plain, "execute | revise | describe | copy | quit: ");
    #[cfg(not(feature = "interactive"))]
    assert_eq!(plain, "execute | revise | describe | quit: ");

    // With colour, each option's first letter is highlighted and the
    // separator is dimmed — but there are no raw ANSI codes in plain mode.
    let colored = menu_prompt(true);
    assert!(colored.contains("\x1b[36me\x1b[0mxecute"));
    assert!(colored.contains("\x1b[2m | \x1b[0m"));
}

#[test]
fn line_menu_reprompts_on_invalid_input_and_handles_eof() {
    let mut reader = Cursor::new(b"x\ne\n".to_vec());
    let mut writer = Vec::new();
    let action = read_action_line_mode(&mut reader, &mut writer, "> ").unwrap();
    assert_eq!(action, Action::Execute);
    let transcript = String::from_utf8(writer).unwrap();
    #[cfg(feature = "interactive")]
    assert!(transcript.contains("Please enter e, r, d, c, or q."));
    #[cfg(not(feature = "interactive"))]
    assert!(transcript.contains("Please enter e, r, d, or q."));

    // EOF must never select execute.
    let mut empty = Cursor::new(Vec::new());
    let mut writer = Vec::new();
    assert_eq!(
        read_action_line_mode(&mut empty, &mut writer, "> ").unwrap(),
        Action::Quit
    );
}

// ---------------------------------------------------------------------------
// Command execution
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn shell_command_propagates_exit_code() {
    let shell = Shell::new("sh", "/bin/sh", "-c");
    assert_eq!(run_shell_command(&shell, "exit 0").unwrap(), 0);
    assert_eq!(run_shell_command(&shell, "exit 7").unwrap(), 7);
}

// ---------------------------------------------------------------------------
// End-to-end execute flow with a mock client
// ---------------------------------------------------------------------------

struct RecordedCall {
    mode: &'static str,
    model: String,
    messages: Vec<Message>,
}

struct MockClient {
    reply: Vec<OutputChunk>,
    calls: Arc<Mutex<Vec<RecordedCall>>>,
}

impl MockClient {
    fn new(reply: Vec<OutputChunk>) -> Self {
        Self {
            reply,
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
        _disable_thinking: bool,
    ) -> Result<Vec<OutputChunk>, AppError> {
        self.calls.lock().unwrap().push(RecordedCall {
            mode: "chat",
            model: model.to_string(),
            messages: messages.to_vec(),
        });
        Ok(self.reply.clone())
    }

    async fn chat_stream(
        &self,
        model: &str,
        messages: &[Message],
        _disable_thinking: bool,
    ) -> Result<
        Pin<Box<dyn stream::Stream<Item = Result<OutputChunk, AppError>> + Send>>,
        AppError,
    > {
        self.calls.lock().unwrap().push(RecordedCall {
            mode: "stream",
            model: model.to_string(),
            messages: messages.to_vec(),
        });
        let chunks: Vec<Result<OutputChunk, AppError>> =
            self.reply.iter().cloned().map(Ok).collect();
        Ok(Box::pin(stream::iter(chunks)))
    }
}

fn content(text: &str) -> OutputChunk {
    OutputChunk::Content(text.to_string())
}

fn options<'a>(model: &'a str, prompt: &str) -> ExecuteOptions<'a> {
    static DEFAULT_SPEC: std::sync::OnceLock<SystemPromptConfig> = std::sync::OnceLock::new();
    ExecuteOptions {
        model,
        prompt: prompt.to_string(),
        system: DEFAULT_SPEC.get_or_init(SystemPromptConfig::default),
        disable_thinking: false,
        stream: true,
        dry_run: false,
        interactive: false,
        color: false,
        show_system_prompt: false,
        record: None,
    }
}

#[tokio::test]
async fn non_tty_prints_only_the_cleaned_command_to_stdout() {
    let client = MockClient::new(vec![content("```bash\necho generated\n```")]);
    let mut out = Vec::new();
    let mut err = Vec::new();

    let decision = execute(&client, options("m", "echo something"), &mut out, &mut err)
        .await
        .unwrap();

    assert_eq!(decision, ExecuteDecision::Printed);
    assert_eq!(decision.exit_code(), 0);
    assert_eq!(String::from_utf8(out).unwrap(), "echo generated\n");
    assert!(err.is_empty());
}

#[tokio::test]
async fn streams_by_default_and_honours_no_stream() {
    // Default: execute uses chat_stream so reasoning reaches stderr as it is
    // produced instead of only after the whole reply completes.
    let client = MockClient::new(vec![content("echo ok")]);
    execute(&client, options("m", "p"), &mut Vec::new(), &mut Vec::new())
        .await
        .unwrap();
    assert_eq!(client.calls.lock().unwrap()[0].mode, "stream");

    // --no-stream: falls back to the one-shot chat endpoint.
    let client = MockClient::new(vec![content("echo ok")]);
    let mut opts = options("m", "p");
    opts.stream = false;
    execute(&client, opts, &mut Vec::new(), &mut Vec::new())
        .await
        .unwrap();
    assert_eq!(client.calls.lock().unwrap()[0].mode, "chat");
}

#[tokio::test]
async fn reasoning_goes_to_stderr_never_stdout() {
    let client = MockClient::new(vec![
        OutputChunk::Reasoning("let me think".to_string()),
        content("echo ok"),
    ]);
    let mut out = Vec::new();
    let mut err = Vec::new();

    execute(&client, options("m", "p"), &mut out, &mut err)
        .await
        .unwrap();

    assert_eq!(String::from_utf8(out).unwrap(), "echo ok\n");
    assert!(String::from_utf8(err).unwrap().contains("let me think"));
}

#[tokio::test]
async fn builtin_shell_prompt_is_injected_as_system_message() {
    let client = MockClient::new(vec![content("echo ok")]);
    let mut out = Vec::new();
    let mut err = Vec::new();

    execute(&client, options("model-x", "p"), &mut out, &mut err)
        .await
        .unwrap();

    let calls = client.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].model, "model-x");
    assert_eq!(calls[0].messages.len(), 2);
    assert_eq!(calls[0].messages[0].role, Role::System);
    assert_eq!(calls[0].messages[1].role, Role::User);
    assert!(matches!(
        &calls[0].messages[0].content,
        Content::Text(s) if s.contains("Provide only") && s.contains("commands for")
    ));
}

#[tokio::test]
async fn explicit_system_overrides_the_builtin_prompt() {
    let client = MockClient::new(vec![content("echo ok")]);
    let spec = SystemPromptConfig::from_sources(
        &PromptSources::default(),
        Some("MY CUSTOM SYSTEM"),
        &[],
    );
    let mut opts = options("m", "p");
    opts.system = &spec;
    let mut out = Vec::new();
    let mut err = Vec::new();

    execute(&client, opts, &mut out, &mut err)
        .await
        .unwrap();

    let calls = client.calls.lock().unwrap();
    assert!(matches!(
        &calls[0].messages[0].content,
        Content::Text(s) if s == "MY CUSTOM SYSTEM"
    ));
}

#[tokio::test]
async fn dry_run_shows_command_on_stderr_and_never_touches_stdout() {
    let client = MockClient::new(vec![content("echo generated")]);
    let mut opts = options("m", "p");
    opts.dry_run = true;
    let mut out = Vec::new();
    let mut err = Vec::new();

    let decision = execute(&client, opts, &mut out, &mut err)
        .await
        .unwrap();

    assert_eq!(decision, ExecuteDecision::DryRun);
    assert!(out.is_empty());
    let err_text = String::from_utf8(err).unwrap();
    assert!(err_text.contains("echo generated"));
    assert!(err_text.contains("not executed"));
}

#[tokio::test]
async fn empty_command_is_a_prompt_error() {
    let client = MockClient::new(vec![content("```\n   \n```")]);
    let mut out = Vec::new();
    let mut err = Vec::new();

    let failure = execute(&client, options("m", "p"), &mut out, &mut err)
        .await
        .unwrap_err();

    assert_eq!(failure.classify().0, 1);
}

// ---------------------------------------------------------------------------
// describe action
// ---------------------------------------------------------------------------

#[tokio::test]
async fn describe_uses_explain_prompt_and_writes_only_to_stderr() {
    let client = MockClient::new(vec![
        OutputChunk::Reasoning("how to explain".to_string()),
        content("Lists files in the current directory."),
    ]);
    let mut err = Vec::new();

    let spec = SystemPromptConfig::default();
    describe_command(&client, "ls -la", "model-y", false, true, false, &spec, &mut err)
        .await
        .unwrap();

    // A second, dedicated API call with [system(explain), user(command)].
    let calls = client.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].model, "model-y");
    assert_eq!(calls[0].messages.len(), 2);
    assert_eq!(calls[0].messages[0].role, Role::System);
    assert_eq!(calls[0].messages[1].role, Role::User);
    assert!(matches!(
        &calls[0].messages[0].content,
        Content::Text(s) if s.contains("terse") && s.contains("description")
    ));
    assert!(matches!(
        &calls[0].messages[1].content,
        Content::Text(s) if s == "ls -la"
    ));
    drop(calls);

    // Reasoning + explanation land on stderr; there is no stdout in this
    // helper at all, so stdout stays byte-clean by construction.
    let err_text = String::from_utf8(err).unwrap();
    assert!(err_text.contains("how to explain"));
    assert!(err_text.contains("Lists files in the current directory."));
}

// ---------------------------------------------------------------------------
// copy action (platform command)
// ---------------------------------------------------------------------------

#[cfg(feature = "interactive")]
#[test]
fn copy_command_never_panics_without_a_clipboard_tool() {
    // Whether a clipboard tool exists is environment-dependent. The contract
    // is: no panic, Ok(bool), and no stdout output — messages go to stderr.
    let mut err = Vec::new();
    let result = copy_command("echo hi", &mut err);
    assert!(result.is_ok(), "missing tools must not be an error: {result:?}");
    // Only a success writes the confirmation line.
    let text = String::from_utf8(err).unwrap();
    assert!(result.unwrap() == text.contains("Copied"));
}

#[cfg(all(feature = "interactive", unix))]
#[test]
fn copy_via_treats_failing_tool_as_unavailable_not_fatal() {
    // A tool that exists but fails (e.g. xclip with no $DISPLAY) must be
    // treated as "unavailable": Ok(false), never a propagated io::Error that
    // would abort the whole command.
    let mut err = Vec::new();
    let result = copy_via("/bin/sh", &["-c", "exit 1"], "echo hi", &mut err);
    assert!(result.is_ok(), "a failing tool must not error: {result:?}");
    assert!(!result.unwrap());
    assert!(!String::from_utf8(err).unwrap().contains("Copied"));

    // A genuinely missing program is also Ok(false), not an error.
    let mut err = Vec::new();
    assert!(!copy_via("definitely-not-a-real-clipboard-tool", &[], "x", &mut err).unwrap());
}

#[cfg(all(feature = "interactive", unix))]
#[test]
fn copy_via_treats_permission_denied_as_unavailable_not_fatal() {
    // Spawning a directory yields PermissionDenied (EACCES) on Unix. This is
    // the "same-name but non-executable" case from review: it must be skipped
    // as Ok(false), never propagated as a fatal io::Error that aborts the
    // whole command.
    let mut err = Vec::new();
    let result = copy_via("/tmp", &[], "echo hi", &mut err);
    assert!(
        result.is_ok(),
        "PermissionDenied must not be fatal: {result:?}"
    );
    assert!(!result.unwrap());
    assert!(!String::from_utf8(err).unwrap().contains("Copied"));
}

#[cfg(all(feature = "interactive", unix))]
#[test]
fn copy_via_reports_success_and_writes_only_confirmation_to_err() {
    // `cat >/dev/null` reads stdin and exits 0 — a successful copy.
    let mut err = Vec::new();
    assert!(copy_via("/bin/sh", &["-c", "cat >/dev/null"], "echo hi", &mut err).unwrap());
    assert_eq!(String::from_utf8(err).unwrap(), "✓ Copied the command.\n");
}

// ---------------------------------------------------------------------------
// --show-system-prompt / --record observability
// ---------------------------------------------------------------------------

#[tokio::test]
async fn show_system_prompt_prints_effective_prompt_and_record_writes_execute_entry() {
    let client = MockClient::new(vec![
        OutputChunk::Reasoning("thinking hard".to_string()),
        content("```bash\necho logged\n```"),
    ]);
    let dir = std::env::temp_dir().join(format!("ds-exec-record-{}", std::process::id()));
    let log = dir.join("requests.jsonl");
    let _ = std::fs::remove_dir_all(&dir);

    let spec = SystemPromptConfig::from_sources(
        &PromptSources::default(),
        Some("CUSTOM SYSTEM"),
        &[],
    );
    let mut opts = options("m", "list files");
    opts.system = &spec;
    opts.show_system_prompt = true;
    opts.record = Some(RecordConfig::with_path(log.clone(), true));

    let mut out = Vec::new();
    let mut err = Vec::new();
    let decision = execute(&client, opts, &mut out, &mut err).await.unwrap();
    assert_eq!(decision, ExecuteDecision::Printed);

    // show-system-prompt reached stderr, never stdout.
    let err_text = String::from_utf8(err).unwrap();
    assert!(err_text.contains("System prompt:\nCUSTOM SYSTEM"));
    let out_text = String::from_utf8(out).unwrap();
    assert!(!out_text.contains("System prompt"));
    assert_eq!(out_text.trim(), "echo logged");

    // one JSONL line with the execute decision context.
    let text = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1);
    let value: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(value["mode"], "execute");
    assert_eq!(value["system"], "CUSTOM SYSTEM");
    assert_eq!(value["user"], "list files");
    assert_eq!(value["reasoning"], "thinking hard");
    assert_eq!(value["command"], "echo logged");
    assert_eq!(value["action"], "printed");
    assert!(value.get("exit").is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn record_omits_reasoning_when_disabled() {
    let client = MockClient::new(vec![
        OutputChunk::Reasoning("secret reasoning".to_string()),
        content("echo hi"),
    ]);
    let dir = std::env::temp_dir().join(format!("ds-exec-noreason-{}", std::process::id()));
    let log = dir.join("requests.jsonl");
    let _ = std::fs::remove_dir_all(&dir);

    let mut opts = options("m", "p");
    opts.record = Some(RecordConfig::with_path(log.clone(), false));

    let mut out = Vec::new();
    let mut err = Vec::new();
    execute(&client, opts, &mut out, &mut err).await.unwrap();

    let text = std::fs::read_to_string(&log).unwrap();
    let value: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
    assert_eq!(value["reasoning"], "");
    // reasoning still reached stderr for the user — only the log omits it.
    assert!(String::from_utf8(err).unwrap().contains("secret reasoning"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn appended_segments_reach_execute_system_and_record() {
    let client = MockClient::new(vec![content("```bash\necho lang\n```")]);
    let dir = std::env::temp_dir().join(format!("ds-exec-append-{}", std::process::id()));
    let log = dir.join("requests.jsonl");
    let _ = std::fs::remove_dir_all(&dir);

    // Config append + two CLI appends, merged config-first in order.
    let cfg = PromptSources {
        replace: None,
        append: Some("CFG APPEND".into()),
    };
    let spec = SystemPromptConfig::from_sources(
        &cfg,
        None,
        &["CLI A".into(), "CLI B".into()],
    );
    let mut opts = options("m", "list files");
    opts.system = &spec;
    opts.show_system_prompt = true;
    opts.record = Some(RecordConfig::with_path(log.clone(), true));

    let mut out = Vec::new();
    let mut err = Vec::new();
    execute(&client, opts, &mut out, &mut err).await.unwrap();

    let err_text = String::from_utf8(err).unwrap();
    assert!(err_text.contains("System prompt:"));
    assert!(err_text.contains("CFG APPEND"));
    assert!(err_text.contains("CLI A"));
    assert!(err_text.contains("CLI B"));
    // stdout stays a clean command.
    let out_text = String::from_utf8(out).unwrap();
    assert_eq!(out_text.trim(), "echo lang");

    let calls = client.calls.lock().unwrap();
    let Content::Text(sent) = &calls[0].messages[0].content;
    let sent = sent.clone();
    assert!(sent.contains("commands"), "built-in shell prompt kept");
    let cfg_pos = sent.find("CFG APPEND").unwrap();
    let a_pos = sent.find("CLI A").unwrap();
    let b_pos = sent.find("CLI B").unwrap();
    assert!(cfg_pos < a_pos && a_pos < b_pos, "append order preserved");

    let text = std::fs::read_to_string(&log).unwrap();
    let value: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
    let logged_system = value["system"].as_str().unwrap();
    assert!(logged_system.contains("CFG APPEND"), "appends in logged system");
    assert!(logged_system.contains("commands"), "built-in shell prompt kept");

    let _ = std::fs::remove_dir_all(&dir);
}
