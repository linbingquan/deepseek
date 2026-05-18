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
