//! Natural-language shell command execution (`deepseek -e`).
//!
//! The model is asked — via a built-in system prompt — to emit exactly one
//! shell command. The generated text is taken from `RunOutcome.answer`, never
//! from stdout, cleaned, and then either printed (non-TTY / `--dry-run`) or
//! shown in a confirmation menu (TTY) before being handed to the shell.
//!
//! stdout stays byte-clean: in execute mode a non-TTY prints only the command
//! (so `deepseek -e "..." | sh` works), and a TTY prints nothing at all —
//! the menu and the command live on stderr, and the child process inherits
//! stdout for its own output.

use crate::client::{ApiClient, AppError};
use crate::config::SystemPromptConfig;
use crate::consts::{EXPLAIN_SHELL_PROMPT, SHELL_ENV_VAR, SHELL_PROMPT_TEMPLATE};
use crate::message::Message;
use crate::record::{Record, RecordConfig, append_record, show_system_prompt};
use crate::run::{RunOptions, run_with};
use std::io::{self, BufRead, Write};
use std::process::Command;
#[cfg(feature = "interactive")]
use std::process::Stdio;

const ORANGE: &str = "\x1b[38;2;255;165;0m";
const CYAN: &str = "\x1b[36m";
const DIM: &str = "\x1b[2m";
const RESET: &str = "\x1b[0m";

/// Build the confirmation prompt in aichat's style: full words separated by
/// ` | `, with the first letter of each option highlighted. This mirrors
/// aichat's `shell_execute` prompt construction. `copy` is only offered when
/// the `interactive` feature is compiled in.
pub fn menu_prompt(color: bool) -> String {
    let mut options = vec!["execute", "revise", "describe"];
    #[cfg(feature = "interactive")]
    options.push("copy");
    options.push("quit");

    let separator = if color {
        format!("{DIM} | {RESET}")
    } else {
        " | ".to_string()
    };
    let rendered = options
        .iter()
        .map(|word| {
            if color {
                format!("{CYAN}{}{RESET}{}", &word[..1], &word[1..])
            } else {
                (*word).to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(&separator);
    format!("{rendered}: ")
}

// ---------------------------------------------------------------------------
// Shell detection
// ---------------------------------------------------------------------------

/// The shell used to run generated commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shell {
    pub name: String,
    pub cmd: String,
    pub arg: String,
}

impl Shell {
    pub fn new(name: impl Into<String>, cmd: impl Into<String>, arg: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            cmd: cmd.into(),
            arg: arg.into(),
        }
    }
}

/// Detect the shell from the environment:
/// `DEEPSEEK_SHELL` → `$SHELL` (or PowerShell on Windows) → platform default.
pub fn detect_shell() -> Shell {
    let explicit = std::env::var(SHELL_ENV_VAR).ok();

    #[cfg(windows)]
    let inherited = {
        let module_path = std::env::var("PSModulePath").unwrap_or_default().to_lowercase();
        if module_path.contains(r"\powershell\7\") {
            Some("pwsh.exe".to_string())
        } else if module_path.contains(r"\powershell\") {
            Some("powershell.exe".to_string())
        } else {
            std::env::var("COMSPEC").ok()
        }
    };

    #[cfg(not(windows))]
    let inherited = std::env::var("SHELL").ok();

    detect_shell_from(explicit, inherited, cfg!(windows))
}

/// Pure version of [`detect_shell`] so detection can be tested on any platform.
pub fn detect_shell_from(
    explicit: Option<String>,
    inherited: Option<String>,
    windows: bool,
) -> Shell {
    // An explicitly empty env var (`DEEPSEEK_SHELL=`) means "unset" — match
    // the config layer's convention by falling back to the inherited value.
    let non_empty = |v: Option<String>| v.filter(|s| !s.is_empty());
    let cmd = non_empty(explicit).or_else(|| non_empty(inherited));
    let name = cmd
        .as_deref()
        .and_then(|path| {
            std::path::Path::new(path)
                .file_stem()
                .and_then(|stem| stem.to_str())
        })
        .map(|stem| {
            if stem == "nu" {
                "nushell".to_string()
            } else {
                stem.to_lowercase()
            }
        });

    let (cmd, name) = match (cmd, name) {
        (Some(cmd), Some(name)) if !cmd.is_empty() => (cmd, name),
        _ if windows => ("cmd.exe".to_string(), "cmd".to_string()),
        _ => ("/bin/sh".to_string(), "sh".to_string()),
    };

    let arg = match name.as_str() {
        "powershell" | "pwsh" => "-Command",
        "cmd" => "/C",
        _ => "-c",
    };

    Shell::new(name, cmd, arg)
}

// ---------------------------------------------------------------------------
// Prompt construction
// ---------------------------------------------------------------------------

/// A short platform description embedded in the shell system prompt.
/// On Linux, `/etc/os-release` provides a friendlier distro name; no external
/// crate is needed.
/// Strip a trailing desktop-environment / edition qualifier from a Linux
/// `PRETTY_NAME`, e.g. `Fedora Linux 45 (COSMIC)` -> `Fedora Linux 45`.
/// The GUI flavour is irrelevant to generating shell commands and can steer
/// the model into reasoning about desktop-specific tooling; the distro name
/// and version (which determine the package manager) are kept. Only a single
/// trailing parenthesised segment is removed, and only when the value ends
/// with `)`, so names like `Ubuntu 24.04.3 LTS` are left untouched.
pub fn strip_desktop_qualifier(pretty: &str) -> &str {
    let pretty = pretty.trim();
    if !pretty.ends_with(')') {
        return pretty;
    }
    match pretty.rfind(" (") {
        Some(pos) if pos > 0 => pretty[..pos].trim_end(),
        _ => pretty,
    }
}

pub fn platform_description() -> String {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;

    #[cfg(target_os = "linux")]
    {
        if let Ok(content) = std::fs::read_to_string("/etc/os-release")
            && let Some(line) = content.lines().find(|line| line.starts_with("PRETTY_NAME="))
        {
            let pretty = line["PRETTY_NAME=".len()..].trim().trim_matches('"');
            if !pretty.is_empty() {
                return format!("{} ({os} {arch})", strip_desktop_qualifier(pretty));
            }
        }
    }

    format!("{os} {arch}")
}

/// Fill the `{shell}` / `{os}` placeholders in the built-in prompt.
pub fn build_shell_prompt(shell: &Shell, platform: &str) -> String {
    SHELL_PROMPT_TEMPLATE
        .replace("{shell}", &shell.name)
        .replace("{os}", platform)
}

// ---------------------------------------------------------------------------
// Answer cleaning
// ---------------------------------------------------------------------------

/// Remove `<think>…</think>` blocks, including a trailing unterminated one.
/// Some models emit these even when thinking is disabled at the API level.
pub fn strip_think_tags(text: &str) -> String {
    const OPEN: &str = "<think>";
    const CLOSE: &str = "</think>";

    let mut rest = text;
    let mut out = String::with_capacity(text.len());
    loop {
        let Some(start) = rest.find(OPEN) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        rest = &rest[start + OPEN.len()..];
        match rest.find(CLOSE) {
            Some(end) => rest = &rest[end + CLOSE.len()..],
            // Unterminated block: drop everything from `<think>` onward.
            None => break,
        }
    }
    out
}

/// If the text is (or contains) a markdown fenced code block, return the
/// inner content. Otherwise return the text unchanged.
pub fn extract_code_block(text: &str) -> &str {
    let Some(open) = text.find("```") else {
        return text;
    };
    let after_open = &text[open + 3..];
    // A fence must be followed by a newline. Without one, this is either an
    // incomplete fence (` ```bash `) or the language tag itself — never treat
    // it as command content.
    let Some(newline) = after_open.find('\n') else {
        return "";
    };
    let body = &after_open[newline + 1..];
    match body.rfind("```") {
        Some(idx) => &body[..idx],
        None => body,
    }
}

/// Turn a raw model answer into a runnable command, or `None` if empty.
pub fn clean_command(raw: &str) -> Option<String> {
    let without_tags = strip_think_tags(raw);
    let unwrapped = extract_code_block(&without_tags);
    let command = unwrapped.trim();
    if command.is_empty() {
        None
    } else {
        Some(command.to_string())
    }
}

// ---------------------------------------------------------------------------
// Confirmation menu
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Execute,
    Revise,
    Describe,
    Quit,
    /// Copy the command to the system clipboard. Only available with the
    /// `interactive` feature, matching the menu entry.
    #[cfg(feature = "interactive")]
    Copy,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Execute => "e",
            Action::Revise => "r",
            Action::Describe => "d",
            Action::Quit => "q",
            #[cfg(feature = "interactive")]
            Action::Copy => "c",
        }
    }
}

/// Parse one line of menu input. `None` means "not a valid key".
/// An empty line (plain Enter) selects the default action, `Execute`.
pub fn parse_action(input: &str) -> Option<Action> {
    match input.trim().chars().next() {
        None | Some('e') | Some('E') => Some(Action::Execute),
        Some('r') | Some('R') => Some(Action::Revise),
        Some('d') | Some('D') => Some(Action::Describe),
        Some('q') | Some('Q') => Some(Action::Quit),
        #[cfg(feature = "interactive")]
        Some('c') | Some('C') => Some(Action::Copy),
        _ => None,
    }
}

/// Zero-dependency, line-based menu used when the `interactive` feature is off.
pub fn read_action_line_mode<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    prompt_text: &str,
) -> io::Result<Action> {
    loop {
        write!(writer, "{prompt_text}")?;
        writer.flush()?;
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            // EOF: never execute on ambiguous input.
            return Ok(Action::Quit);
        }
        if let Some(action) = parse_action(&line) {
            writeln!(writer, "{}", action.label())?;
            return Ok(action);
        }
        #[cfg(feature = "interactive")]
        writeln!(writer, "Please enter e, r, d, c, or q.")?;
        #[cfg(not(feature = "interactive"))]
        writeln!(writer, "Please enter e, r, d, or q.")?;
    }
}

/// Single-key menu via crossterm raw mode. Compiled only with the default
/// `interactive` feature.
#[cfg(feature = "interactive")]
pub fn read_action_interactive(prompt_text: &str) -> io::Result<Action> {
    use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
    use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

    let mut err = io::stderr();
    write!(err, "{prompt_text}")?;
    err.flush()?;

    enable_raw_mode()?;
    let result = loop {
        match event::read() {
            Ok(Event::Key(KeyEvent { code, modifiers, .. })) => {
                let action = match code {
                    // Ctrl-C always cancels, never triggers copy.
                    KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => {
                        Some(Action::Quit)
                    }
                    KeyCode::Char('e') | KeyCode::Char('E') => Some(Action::Execute),
                    KeyCode::Char('r') | KeyCode::Char('R') => Some(Action::Revise),
                    KeyCode::Char('d') | KeyCode::Char('D') => Some(Action::Describe),
                    KeyCode::Char('q') | KeyCode::Char('Q') => Some(Action::Quit),
                    KeyCode::Char('c') | KeyCode::Char('C') => Some(Action::Copy),
                    KeyCode::Enter => Some(Action::Execute),
                    _ => None,
                };
                if let Some(action) = action {
                    break Ok(action);
                }
            }
            // Mouse / focus / paste events are ignored.
            Ok(_) => {}
            Err(e) => {
                // Never leave the terminal in raw mode on failure.
                let _ = disable_raw_mode();
                break Err(e);
            }
        }
    };
    disable_raw_mode()?;
    if let Ok(action) = result {
        writeln!(err, "{}", action.label())?;
    }
    result
}

/// Feature-dispatched menu reader. The execute flow only calls this function.
pub fn read_action(prompt_text: &str) -> io::Result<Action> {
    #[cfg(feature = "interactive")]
    {
        read_action_interactive(prompt_text)
    }
    #[cfg(not(feature = "interactive"))]
    {
        read_action_line_mode(&mut io::stdin().lock(), &mut io::stderr(), prompt_text)
    }
}

fn prompt_revision<E: Write>(err: &mut E) -> io::Result<String> {
    write!(err, "Enter your revision: ")?;
    err.flush()?;
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line)? == 0 {
        return Ok(String::new());
    }
    Ok(line.trim().to_string())
}

// ---------------------------------------------------------------------------
// Menu actions
// ---------------------------------------------------------------------------

/// Explain a generated command via a second API call using the built-in
/// explain-shell prompt. Reasoning goes to stderr; the plain-text explanation
/// is collected then written to stderr so stdout stays byte-clean.
// Arguments mirror RunOptions plus the command and optional reply language;
// grouping them into a struct would churn this public API for little gain.
#[allow(clippy::too_many_arguments)]
pub async fn describe_command<C, E>(
    client: &C,
    command: &str,
    model: &str,
    disable_thinking: bool,
    stream: bool,
    color: bool,
    system_spec: &SystemPromptConfig,
    err: &mut E,
) -> Result<(), AppError>
where
    C: ApiClient + ?Sized,
    E: Write,
{
    // `describe` honours the same replace/append spec as chat and -e. The
    // explain prompt is its built-in base; a `--system-prompt` overrides it.
    let system = system_spec
        .compose(Some(EXPLAIN_SHELL_PROMPT))
        .unwrap_or_else(|| EXPLAIN_SHELL_PROMPT.to_string());
    let messages = vec![Message::system(&system), Message::user(command)];
    let run_opts = RunOptions {
        model,
        messages,
        disable_thinking,
        stream,
        color,
    };
    let mut description = Vec::new();
    run_with(client, &run_opts, &mut description, &mut *err).await?;
    if !description.is_empty() {
        writeln!(err)?;
        err.write_all(&description)?;
        if !description.ends_with(b"\n") {
            writeln!(err)?;
        }
    }
    err.flush()?;
    Ok(())
}

/// Try one clipboard program. Returns `Ok(true)` if it accepted the text,
/// `Ok(false)` if it is unavailable or failed, `Err` only on a genuine spawn
/// error that is not "program not found".
///
/// A tool that starts but fails to attach to the display (headless SSH, no
/// `$DISPLAY`/Wayland) exits immediately; writing to its stdin then yields
/// EPIPE. That and any non-zero exit are treated as "unavailable" rather than
/// fatal, so copying degrades gracefully instead of aborting the command.
#[cfg(feature = "interactive")]
pub fn copy_via<E: Write>(program: &str, args: &[&str], text: &str, err: &mut E) -> io::Result<bool> {
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        // Any spawn failure means this candidate is unusable — a missing
        // binary, no execute permission, resource limits, etc. Copying is a
        // convenience and must never abort the whole command, so skip it and
        // let the next candidate (or the "no tool" message) take over.
        Err(_) => return Ok(false),
    };
    if let Some(mut stdin) = child.stdin.take() {
        if stdin.write_all(text.as_bytes()).is_err() {
            let _ = child.wait();
            return Ok(false);
        }
        // Dropping stdin signals EOF so the tool can finish reading.
        drop(stdin);
    }
    let status = match child.wait() {
        Ok(status) => status,
        Err(_) => return Ok(false),
    };
    if status.success() {
        writeln!(err, "✓ Copied the command.")?;
        err.flush()?;
        return Ok(true);
    }
    Ok(false)
}

/// Copy text to the system clipboard using a native platform command.
/// Returns `true` if a clipboard tool was found and accepted the text.
///
/// Candidates are tried in order; a missing or failing tool is skipped rather
/// than treated as an error, so a machine without a working clipboard utility
/// simply reports "no clipboard tool" instead of failing the whole command.
#[cfg(feature = "interactive")]
pub fn copy_command<E: Write>(text: &str, err: &mut E) -> io::Result<bool> {
    #[cfg(target_os = "macos")]
    let candidates: &[(&str, &[&str])] = &[("pbcopy", &[])];
    #[cfg(target_os = "windows")]
    let candidates: &[(&str, &[&str])] = &[("clip", &[])];
    #[cfg(target_os = "linux")]
    let candidates: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let candidates: &[(&str, &[&str])] = &[];

    for (program, args) in candidates {
        if copy_via(program, args, text, err)? {
            return Ok(true);
        }
    }
    Ok(false)
}

// ---------------------------------------------------------------------------
// Command execution
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn status_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1))
}

#[cfg(not(unix))]
fn status_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

/// Run one command through the detected shell, inheriting stdio.
/// The child's exit code is returned verbatim.
pub fn run_shell_command(shell: &Shell, command: &str) -> io::Result<i32> {
    let status = Command::new(&shell.cmd)
        .arg(&shell.arg)
        .arg(command)
        .status()?;
    Ok(status_code(status))
}

/// What the execute flow decided to do. `main` turns this into a process exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecuteDecision {
    /// Non-TTY: command printed to stdout, not executed.
    Printed,
    /// `--dry-run`: command shown on stderr, not executed.
    DryRun,
    /// User confirmed: command ran with this exit code.
    Executed(i32),
    /// User copied the command and exited the menu.
    Copied,
    /// User chose quit (or sent Ctrl-C / EOF).
    Quit,
}

impl ExecuteDecision {
    pub fn exit_code(self) -> i32 {
        match self {
            ExecuteDecision::Printed
            | ExecuteDecision::DryRun
            | ExecuteDecision::Copied
            | ExecuteDecision::Quit => 0,
            ExecuteDecision::Executed(code) => code,
        }
    }
}

pub struct ExecuteOptions<'a> {
    pub model: &'a str,
    pub prompt: String,
    /// Merged system-prompt spec: `replace` overrides the built-in shell
    /// prompt, `appends` are added after it (also used by describe).
    pub system: &'a SystemPromptConfig,
    pub disable_thinking: bool,
    /// Stream the generation so reasoning reaches stderr token-by-token
    /// instead of only after the whole reply finishes. The command text is
    /// still captured from the answer and never written to stdout.
    pub stream: bool,
    /// With `--execute`: generate the command but do not run it.
    pub dry_run: bool,
    /// True only when stdin, stdout and stderr are all terminals (the command
    /// text and menu are written to stderr, so it must be visible too).
    pub interactive: bool,
    /// ANSI colour on stderr (TTY only).
    pub color: bool,
    /// Print the effective (built-in or custom) system prompt to stderr.
    pub show_system_prompt: bool,
    /// Optional request-log configuration. `None` disables recording.
    pub record: Option<RecordConfig>,
}

/// Generate, clean, confirm and optionally run a shell command.
///
/// Command generation streams by default so reasoning reaches stderr as it is
/// produced; the full command is captured from the answer before it is cleaned
/// and shown to the user.
pub async fn execute<C, O, E>(
    client: &C,
    mut opts: ExecuteOptions<'_>,
    out: &mut O,
    err: &mut E,
) -> Result<ExecuteDecision, AppError>
where
    C: ApiClient + ?Sized,
    O: Write,
    E: Write,
{
    let shell = detect_shell();
    let built_in = build_shell_prompt(&shell, &platform_description());
    // `replace` overrides the built-in command-only prompt; `appends` follow.
    // The composed value is what is sent, shown and logged, so all three agree.
    let system = opts
        .system
        .compose(Some(&built_in))
        .unwrap_or_else(|| built_in.clone());
    if opts.show_system_prompt {
        show_system_prompt(Some(&system), err)?;
    }

    // Outer loop: only `revise` regenerates the command.
    loop {
        let messages = vec![
            Message::system(&system),
            Message::user(&opts.prompt),
        ];
        let run_opts = RunOptions {
            model: opts.model,
            messages,
            disable_thinking: opts.disable_thinking,
            // Stream by default so reasoning reaches stderr as it is produced
            // rather than appearing all at once after a long generation.
            // Safe here because `out` is a sink: content is captured in the
            // answer and never written to stdout before confirmation.
            stream: opts.stream,
            color: opts.color,
        };

        // Capture the answer instead of writing it to stdout: nothing reaches
        // stdout until the user has confirmed (or we are in pipe mode).
        let outcome = run_with(client, &run_opts, io::sink(), &mut *err).await?;
        let Some(command) = clean_command(&outcome.answer) else {
            return Err(AppError::Prompt("no command generated".to_string()));
        };

        // Record one entry per generated command. `action`/`exit` are filled
        // in at the point a decision is made (see `finish` below).
        let finish = |action: &str, exit: Option<i32>, err: &mut E| -> io::Result<()> {
            if let Some(cfg) = &opts.record {
                let reasoning = if cfg.log_reasoning {
                    outcome.reasoning.as_str()
                } else {
                    ""
                };
                let record = Record::new(
                    "execute",
                    opts.model,
                    &system,
                    &opts.prompt,
                    reasoning,
                    &outcome.answer,
                    Some(&command),
                    Some(action),
                    exit,
                );
                if let Err(e) = append_record(&cfg.path, &record) {
                    writeln!(err, "Warning: could not write record: {e}")?;
                }
            }
            Ok(())
        };

        if opts.dry_run {
            writeln!(err, "Command (dry run, not executed):")?;
            writeln!(err, "{command}")?;
            err.flush()?;
            finish("dry-run", None, err)?;
            return Ok(ExecuteDecision::DryRun);
        }

        if !opts.interactive {
            // stdout carries only the generated command, so this composes:
            //   deepseek -e "list txt files" | sh
            writeln!(out, "{command}")?;
            out.flush()?;
            finish("printed", None, err)?;
            return Ok(ExecuteDecision::Printed);
        }

        let prompt_text = menu_prompt(opts.color);
        // Inner loop: describe/copy keep the same command on screen.
        loop {
            if opts.color {
                writeln!(err, "{ORANGE}{command}{RESET}")?;
            } else {
                writeln!(err, "{command}")?;
            }
            err.flush()?;

            match read_action(&prompt_text)? {
                Action::Execute => {
                    let code = run_shell_command(&shell, &command)?;
                    finish("execute", Some(code), err)?;
                    return Ok(ExecuteDecision::Executed(code));
                }
                Action::Revise => {
                    let revision = prompt_revision(err)?;
                    if revision.is_empty() {
                        continue;
                    }
                    opts.prompt = format!("{}\n{revision}", opts.prompt);
                    break; // regenerate
                }
                Action::Describe => {
                    describe_command(
                        client,
                        &command,
                        opts.model,
                        opts.disable_thinking,
                        opts.stream,
                        opts.color,
                        opts.system,
                        err,
                    )
                    .await?;
                    // Back to the menu with the same command.
                    continue;
                }
                #[cfg(feature = "interactive")]
                Action::Copy => {
                    let copied = copy_command(&command, err)?;
                    if !copied {
                        writeln!(
                            err,
                            "No working clipboard tool found on this platform."
                        )?;
                        err.flush()?;
                    }
                    finish("copy", None, err)?;
                    return Ok(ExecuteDecision::Copied);
                }
                Action::Quit => {
                    finish("quit", None, err)?;
                    return Ok(ExecuteDecision::Quit);
                }
            }
        }
    }
}
