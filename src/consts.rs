// ============================================================
// Global constants — all defaults are centralized here
// to avoid scattering them across the codebase.
// ============================================================
use std::time::Duration;

// ---- Application identifier ----
pub const APP_NAME: &str = "deepseek";

// ---- Default provider ----
pub const DEFAULT_PROVIDER: &str = "deepseek";
pub const DEFAULT_API_KEY_VAR: &str = "DEEPSEEK_API_KEY";
pub const DEFAULT_API_BASE: &str = "https://api.deepseek.com";

// ---- Default model ----
pub const DEFAULT_MODEL: &str = "deepseek-flash";

// ---- Config file ----
pub const CONFIG_DIR_NAME: &str = "deepseek";
pub const CONFIG_FILE_NAME: &str = "config.toml";

// ---- HTTP timeouts ----
// `connect_timeout` limits the TCP connection handshake.
// `read_timeout` limits the time between consecutive read operations,
// which is appropriate for streaming: it won't kill a long generation
// as long as tokens keep arriving faster than the interval.
pub const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(90);

// ---- `--execute` (natural-language shell commands) ----
/// Env var that overrides shell detection, e.g. `DEEPSEEK_SHELL=/bin/zsh`.
pub const SHELL_ENV_VAR: &str = "DEEPSEEK_SHELL";

/// System prompt used when `--execute` is set and the user did not pass
/// `--system-prompt`. Placeholders `{shell}` and `{os}` are filled at runtime.
///
/// Kept deliberately minimal and strict: the model must emit exactly one
/// runnable command and nothing else, so the answer can be handed to the
/// shell after cleaning without any parsing heuristics beyond fence stripping.
pub const SHELL_PROMPT_TEMPLATE: &str = "\
Provide only {shell} commands for {os} without any description.
Ensure the output is a valid {shell} command.
If there is a lack of details, provide most logical solution.
If multiple steps are required, try to combine them using '&&' (For PowerShell, use ';' instead).
Output only plain text without any markdown formatting.";

/// System prompt for the menu's `describe` action. Mirrors aichat's
/// `%explain-shell%` role: a terse explanation of the generated command,
/// written to stderr (stdout stays byte-clean).
pub const EXPLAIN_SHELL_PROMPT: &str = "\
Provide a terse, single sentence description of the given shell command.
Describe each argument and option of the command.
Keep the response short, about 80 words.
Output only plain text without any markdown formatting.";
