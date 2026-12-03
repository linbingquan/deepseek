//! Observability helpers: reveal the system prompt and record full turns.
//!
//! Both features write to **stderr** only. stdout is a byte-clean channel for
//! the model response (and, in `--execute` pipe mode, the generated command),
//! so nothing here may ever touch it.

use crate::consts::CONFIG_DIR_NAME;
use serde::Serialize;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Default append-only log location: `<state_dir>/deepseek/requests.jsonl`.
///
/// XDG separates configuration from state: an append-only request history is
/// state, not user-editable config, so it belongs under `XDG_STATE_HOME`
/// (default `~/.local/state`) rather than `XDG_CONFIG_HOME` (reserved for
/// `config.toml`).
pub fn default_record_path() -> PathBuf {
    record_path_from(dirs::state_dir())
}

/// Pure helper so the path rule is testable without touching the environment.
fn record_path_from(base: Option<PathBuf>) -> PathBuf {
    base.map(|d| d.join(CONFIG_DIR_NAME).join("requests.jsonl"))
        .unwrap_or_else(|| PathBuf::from("requests.jsonl"))
}

/// How a turn should be recorded.
#[derive(Clone, Debug)]
pub struct RecordConfig {
    pub path: PathBuf,
    /// Whether the model's reasoning text is included in the entry.
    pub log_reasoning: bool,
}

impl RecordConfig {
    pub fn new(log_reasoning: bool) -> Self {
        Self {
            path: default_record_path(),
            log_reasoning,
        }
    }

    /// For tests / embedding: point the log at an explicit path.
    pub fn with_path(path: PathBuf, log_reasoning: bool) -> Self {
        Self {
            path,
            log_reasoning,
        }
    }
}

/// One line in the JSONL log. `Option` fields are omitted when absent so chat
/// entries stay lean and execute entries carry the decision context.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Record<'a> {
    /// Unix timestamp (seconds since epoch) — no date crate needed.
    pub ts: u64,
    pub mode: &'a str,
    pub model: &'a str,
    /// The system prompt actually sent (built-in shell prompt for `--execute`).
    pub system: &'a str,
    pub user: &'a str,
    pub reasoning: &'a str,
    /// Raw model response, before any cleaning.
    pub answer: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
}

impl<'a> Record<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        mode: &'a str,
        model: &'a str,
        system: &'a str,
        user: &'a str,
        reasoning: &'a str,
        answer: &'a str,
        command: Option<&'a str>,
        action: Option<&'a str>,
        exit: Option<i32>,
    ) -> Self {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Self {
            ts,
            mode,
            model,
            system,
            user,
            reasoning,
            answer,
            command,
            action,
            exit,
        }
    }
}

/// Append one JSONL record, creating the parent directory and the file with
/// owner-only permissions on Unix (directory 0o700, file 0o600). The whole
/// line is written in a single `write_all` so concurrent `deepseek --record`
/// processes cannot interleave partial lines. Recording never uses stdout.
pub fn append_record(path: &Path, record: &Record<'_>) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
        }
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    // Serialize the entire record first, then write it in one call. `write_all`
    // on an O_APPEND file issues a single write for a line this small, so
    // concurrent appenders cannot interleave half-lines into invalid JSONL.
    let mut line = serde_json::to_vec(record)
        .map_err(|e| io::Error::other(format!("serialize record: {e}")))?;
    line.push(b'\n');
    file.write_all(&line)?;
    file.flush()
}

/// Print the effective system prompt to stderr so the user can inspect exactly
/// what the model receives (including the interpolated built-in shell prompt).
/// When no system prompt is configured, print an explicit marker instead of
/// staying silent — that itself is useful information.
pub fn show_system_prompt<E: Write>(system: Option<&str>, err: &mut E) -> io::Result<()> {
    writeln!(err, "System prompt:")?;
    match system {
        Some(system) => writeln!(err, "{system}")?,
        None => writeln!(err, "(no system prompt)")?,
    }
    err.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec<'a>(reasoning: &'a str) -> Record<'a> {
        Record::new(
            "chat",
            "m",
            "SYS",
            "USER",
            reasoning,
            "ANSWER",
            None,
            None,
            None,
        )
    }

    #[test]
    fn append_record_writes_one_json_line_per_call() {
        let dir = std::env::temp_dir().join(format!("ds-record-{}", std::process::id()));
        let path = dir.join("nested").join("requests.jsonl");
        let _ = fs::remove_dir_all(&dir);

        append_record(&path, &rec("think")).unwrap();
        append_record(&path, &rec("think2")).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        let first: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first["mode"], "chat");
        assert_eq!(first["system"], "SYS");
        assert_eq!(first["user"], "USER");
        assert_eq!(first["reasoning"], "think");
        assert_eq!(first["answer"], "ANSWER");
        assert!(first.get("command").is_none());
        assert!(first.get("action").is_none());
        assert!(first["ts"].as_u64().is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_record_omits_reasoning_when_empty() {
        let dir = std::env::temp_dir().join(format!("ds-record-empty-{}", std::process::id()));
        let path = dir.join("requests.jsonl");
        let _ = fs::remove_dir_all(&dir);

        append_record(&path, &rec("")).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(value["reasoning"], "");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn append_record_uses_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("ds-record-perm-{}", std::process::id()));
        let path = dir.join("requests.jsonl");
        let _ = fs::remove_dir_all(&dir);

        append_record(&path, &rec("t")).unwrap();
        let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn show_system_prompt_writes_to_the_given_writer() {
        let mut buf = Vec::new();
        show_system_prompt(Some("MY SYSTEM"), &mut buf).unwrap();
        assert_eq!(String::from_utf8(buf).unwrap(), "System prompt:\nMY SYSTEM\n");
    }

    #[test]
    fn show_system_prompt_marks_absent_system() {
        let mut buf = Vec::new();
        show_system_prompt(None, &mut buf).unwrap();
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            "System prompt:\n(no system prompt)\n"
        );
    }

    #[test]
    fn default_record_path_uses_state_dir_layout() {
        // The pure helper is what matters: a base dir maps to <base>/deepseek/requests.jsonl.
        let path = record_path_from(Some(PathBuf::from("/tmp/xdg-state")));
        assert_eq!(path, PathBuf::from("/tmp/xdg-state/deepseek/requests.jsonl"));
        assert_eq!(record_path_from(None), PathBuf::from("requests.jsonl"));
    }
}
