use clap::Parser;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = crate::consts::APP_NAME,
    version = concat!(
        "Version: ", env!("CARGO_PKG_VERSION"), " (", env!("DS_HASH"), " ", env!("DS_DATE"), ")\n",
        "         Debug  : ", env!("DS_DEBUG"), "\n",
        "         Triple : ", env!("DS_TARGET"), " (", env!("DS_PLATFORM"), ")\n",
        "         Rustc  : ", env!("DS_RUSTC"),
    )
)]
pub struct Cli {
    /// The prompt to send to the model. Omit to read from stdin (e.g., pipe input).
    pub prompt: Option<String>,

    /// Replace the default system prompt with inline text.
    /// In --execute mode this replaces the built-in shell-command prompt;
    /// prefer --append-system-prompt to keep the "command only" guarantee.
    #[arg(long = "system-prompt", value_name = "TEXT")]
    pub system_prompt: Option<String>,

    /// Append inline text to the system prompt. Repeatable; segments are
    /// appended in the order given, after the config-file segment.
    #[arg(long = "append-system-prompt", value_name = "TEXT")]
    pub append_system_prompt: Vec<String>,

    /// Model to use. Overrides config file and default.
    #[arg(long)]
    pub model: Option<String>,

    /// Provider to use (overrides config file)
    #[arg(long)]
    pub provider: Option<String>,

    /// Custom path to config file
    #[arg(long = "config", value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Disable streaming: wait for the whole response, then print it
    #[arg(long = "no-stream")]
    pub no_stream: bool,

    /// Disable model thinking entirely (sends thinking: {type:"disabled"}).
    /// Without it, reasoning is requested and written to stderr; stdout stays
    /// response-only either way.
    #[arg(long = "no-thinking")]
    pub no_thinking: bool,

    /// Print effective config to stderr and exit without sending a request.
    /// With `--execute`, generate the command but do not run it instead.
    #[arg(long)]
    pub dry_run: bool,

    /// Generate a shell command from the prompt and ask before running it
    #[arg(short = 'e', long)]
    pub execute: bool,

    /// Print diagnostics (config file, provider, base URL) to stderr
    #[arg(long)]
    pub verbose: bool,

    /// Print the effective system prompt to stderr, then continue as usual
    /// (in --execute mode this includes the generated shell prompt)
    #[arg(long = "show-system-prompt")]
    pub show_system_prompt: bool,

    /// Append each full turn (request + response + reasoning) to a JSONL log
    /// in the config directory. Never writes to stdout.
    #[arg(long)]
    pub record: bool,

    /// With --record: omit the reasoning text from the log entry
    #[arg(long = "no-record-reasoning")]
    pub no_record_reasoning: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_thinking_enabled_by_default() {
        let cli = Cli::parse_from(vec!["deepseek", "hello"]);
        assert!(!cli.no_thinking, "thinking must be on by default");
        assert!(!cli.no_stream, "streaming must be on by default");
    }

    #[test]
    fn test_no_stream_flag() {
        let cli = Cli::parse_from(vec!["deepseek", "--no-stream", "hello"]);
        assert!(cli.no_stream);
    }

    #[test]
    fn test_no_thinking_flag() {
        let cli = Cli::parse_from(vec!["deepseek", "--no-thinking", "hello"]);
        assert!(cli.no_thinking);
    }

    #[test]
    fn test_config_path_accepts_path() {
        let cli = Cli::parse_from(vec!["deepseek", "--config", "/tmp/x.toml", "hi"]);
        assert_eq!(
            cli.config.as_deref(),
            Some(std::path::Path::new("/tmp/x.toml"))
        );
    }

    #[test]
    fn test_execute_flag() {
        let cli = Cli::parse_from(vec!["deepseek", "-e", "list files"]);
        assert!(cli.execute);
        let cli = Cli::parse_from(vec!["deepseek", "--execute", "list files"]);
        assert!(cli.execute);
        let cli = Cli::parse_from(vec!["deepseek", "hello"]);
        assert!(!cli.execute);
    }

    #[test]
    fn test_show_system_prompt_and_record_flags() {
        let cli = Cli::parse_from(vec![
            "deepseek",
            "--show-system-prompt",
            "--record",
            "hello",
        ]);
        assert!(cli.show_system_prompt);
        assert!(cli.record);
        assert!(!cli.no_record_reasoning);

        let cli = Cli::parse_from(vec![
            "deepseek",
            "--record",
            "--no-record-reasoning",
            "hello",
        ]);
        assert!(cli.record);
        assert!(cli.no_record_reasoning);

        let cli = Cli::parse_from(vec!["deepseek", "hello"]);
        assert!(!cli.show_system_prompt);
        assert!(!cli.record);
    }

    #[test]
    fn test_system_prompt_flags() {
        let cli = Cli::parse_from(vec!["deepseek", "--system-prompt", "BASE", "hi"]);
        assert_eq!(cli.system_prompt.as_deref(), Some("BASE"));
        assert!(cli.append_system_prompt.is_empty());

        // --append-system-prompt is repeatable and order is preserved.
        let cli = Cli::parse_from(vec![
            "deepseek",
            "--append-system-prompt",
            "FIRST",
            "--append-system-prompt",
            "SECOND",
            "hi",
        ]);
        assert!(cli.system_prompt.is_none());
        assert_eq!(cli.append_system_prompt, vec!["FIRST", "SECOND"]);
    }

    #[test]
    fn test_retired_flags_are_rejected() {
        // Legacy `--stream` / `--no-reasoning` are gone in this breaking change.
        assert!(Cli::try_parse_from(vec!["deepseek", "--stream", "false", "hi"]).is_err());
        assert!(Cli::try_parse_from(vec!["deepseek", "--no-reasoning", "hi"]).is_err());
        // Renamed flags: --system -> --system-prompt, --show-system -> --show-system-prompt.
        assert!(Cli::try_parse_from(vec!["deepseek", "--system", "BASE", "hi"]).is_err());
        assert!(Cli::try_parse_from(vec!["deepseek", "--show-system", "hi"]).is_err());
    }
}
