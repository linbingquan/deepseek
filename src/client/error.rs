use serde_json::Value;
use std::error::Error;
use std::fmt;

#[derive(Debug)]
pub enum AppError {
    Network(reqwest::Error),
    Http { status: u16, body: String },
    Io(std::io::Error),
    Parse(String),
    Prompt(String),
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppError::Network(e) => write!(f, "Network error: {}", e),
            AppError::Http { status, body } => write!(f, "HTTP error {}: {}", status, body),
            AppError::Io(e) => write!(f, "IO error: {}", e),
            AppError::Parse(msg) => write!(f, "Parse error: {}", msg),
            AppError::Prompt(msg) => write!(f, "Prompt error: {}", msg),
        }
    }
}

impl Error for AppError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            AppError::Network(e) => Some(e),
            AppError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<reqwest::Error> for AppError {
    fn from(e: reqwest::Error) -> Self {
        AppError::Network(e)
    }
}

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        AppError::Io(e)
    }
}

impl AppError {
    /// True when the process was writing to a pipe whose reader went away
    /// (e.g. `deepseek ... | head -n 5`). That is user intent, not a failure.
    pub fn is_broken_pipe(&self) -> bool {
        matches!(self, AppError::Io(e) if e.kind() == std::io::ErrorKind::BrokenPipe)
    }

    /// Classify this error once, returning `(exit_code, message)`.
    ///
    /// This is the only classification entry point: deriving the exit code and
    /// the message separately could classify the same HTTP error twice.
    pub fn classify(&self) -> (i32, String) {
        match self {
            AppError::Http { status, body } => classify_http_error(*status, body),
            AppError::Network(_) | AppError::Io(_) => (4, self.to_string()),
            AppError::Parse(_) => (5, self.to_string()),
            AppError::Prompt(_) => (1, self.to_string()),
        }
    }
}

// ---------- HTTP error classification ----------

/// Collect string values of `code` / `type` / `message` fields anywhere in a
/// JSON error body, so structured provider errors can be recognised even when
/// the human-readable message alone is ambiguous.
fn collect_error_fields(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            for (key, val) in map {
                if matches!(key.as_str(), "code" | "type" | "message")
                    && let Some(s) = val.as_str()
                {
                    out.push(' ');
                    out.push_str(s);
                }
                collect_error_fields(val, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_error_fields(item, out);
            }
        }
        _ => {}
    }
}

/// Lower-cased body plus any structured error fields, used for pattern matching.
///
/// The whole haystack is lower-cased *after* decoding JSON, so escaped values
/// such as `"\u0052ate limit exceeded"` match the lower-case patterns too.
fn error_haystack(body: &str) -> String {
    let mut haystack = body.to_string();
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        collect_error_fields(&value, &mut haystack);
    }
    haystack.to_ascii_lowercase()
}

fn is_rate_limit(haystack: &str) -> bool {
    [
        "rate limit",
        "rate_limit",
        "too many requests",
        "quota exceeded",
    ]
    .iter()
    .any(|pattern| haystack.contains(pattern))
}

fn is_auth_error(haystack: &str) -> bool {
    [
        "invalid api key",
        "invalid_api_key",
        "api key invalid",
        "api_key_invalid",
        "authentication error",
        "authentication_error",
        "authentication failed",
        "invalid credentials",
        "unauthorized",
        "invalid token",
    ]
    .iter()
    .any(|pattern| haystack.contains(pattern))
}

fn is_permission_error(haystack: &str) -> bool {
    [
        "permission denied",
        "insufficient permission",
        "access denied",
    ]
    .iter()
    .any(|pattern| haystack.contains(pattern))
}

/// Classify an error based on the HTTP status code and response body.
/// Returns (exit_code, message).
pub fn classify_http_error(status: u16, body: &str) -> (i32, String) {
    // Well-known status codes take precedence over body text.
    match status {
        401 => return (2, "Error: API Key invalid".to_string()),
        429 => return (3, "Error: Rate limit exceeded".to_string()),
        500..=599 => return (4, format!("Error: Server error ({status})")),
        _ => {}
    }

    let haystack = error_haystack(body);

    if status == 403 {
        return if is_rate_limit(&haystack) {
            (3, "Error: Rate limit exceeded".to_string())
        } else if is_auth_error(&haystack) {
            (
                2,
                "Error: API Key invalid or insufficient permission (403)".to_string(),
            )
        } else {
            // 403 is ambiguous: it can also mean a valid key without access
            // to the requested model.
            (
                4,
                format!("Error: HTTP 403 - permission denied or model not available: {body}"),
            )
        };
    }

    if is_rate_limit(&haystack) {
        return (3, "Error: Rate limit exceeded".to_string());
    }
    if is_auth_error(&haystack) {
        return (2, "Error: API Key invalid".to_string());
    }
    if is_permission_error(&haystack) {
        return (
            4,
            format!("Error: HTTP {status} - permission denied: {body}"),
        );
    }
    (4, format!("Error: HTTP {} - {}", status, body))
}
