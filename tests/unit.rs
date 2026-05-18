use deepseek::{classify_http_error, format_api_key_display, load, mask_key};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn test_mask_key_long() {
    let key = "sk-1234567890abcdef1234567890abcdef";
    let masked = mask_key(key);
    assert!(masked.starts_with("sk-1"));
    assert!(masked.ends_with("cdef"));
    assert!(masked.contains('*'));
    assert_eq!(masked.len(), key.len());
    assert_eq!(&masked[..4], "sk-1");
    assert_eq!(&masked[masked.len() - 4..], "cdef");
}

#[test]
fn test_mask_key_short() {
    let key = "12345678";
    let masked = mask_key(key);
    assert_eq!(masked, "********");
}

#[test]
fn test_mask_key_empty() {
    // Defensive only: `config::load` filters empty keys out before they reach
    // `mask_key`, so this input cannot occur in normal operation. The behaviour
    // is kept pinned so a future refactor does not silently change it.
    let key = "";
    let masked = mask_key(key);
    assert_eq!(masked, "*");
}

#[test]
fn test_format_api_key_display_some() {
    let key = Some("sk-1234567890abcdef1234567890abcdef".to_string());
    assert!(format_api_key_display(&key).contains('*'));
}

#[test]
fn test_format_api_key_display_none() {
    let key: Option<String> = None;
    assert_eq!(format_api_key_display(&key), "(not configured)");
}

#[test]
fn test_base_url_with_surrounding_spaces_is_normalized() {
    // `validate_base_url` trims whitespace and stores the trimmed value, so a
    // hand-written config with padding does not leak spaces into the URL
    // (`" https://x/" + "/chat/completions"`).
    let cfg = write_config(
        "padded-base",
        r#"
[[providers]]
name = "p"
base_url = "  https://api.deepseek.com/  "
api_key = "sk-1234567890abcdef"
"#,
    );
    let cfg = load(Some(cfg.path()), Some("p"), None, false, false).expect("load padded base_url");
    assert_eq!(cfg.base_url, "https://api.deepseek.com");
    assert!(
        !cfg.base_url.contains(char::is_whitespace),
        "{}",
        cfg.base_url
    );
}

#[test]
fn test_broken_pipe_is_detected_and_not_fatal() {
    let broken = deepseek::AppError::Io(std::io::Error::new(
        std::io::ErrorKind::BrokenPipe,
        "closed",
    ));
    assert!(broken.is_broken_pipe());
    // Still classified as "output failure" (4) if it ever is reported.
    assert_eq!(broken.classify().0, 4);

    let other = deepseek::AppError::Io(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "denied",
    ));
    assert!(!other.is_broken_pipe());
}

#[test]
fn test_classify_http_error_401() {
    let (code, msg) = classify_http_error(401, "");
    assert_eq!(code, 2);
    assert!(msg.contains("API Key invalid"));
}

#[test]
fn test_classify_http_error_429() {
    let (code, msg) = classify_http_error(429, "");
    assert_eq!(code, 3);
    assert!(msg.contains("Rate limit exceeded"));
}

#[test]
fn test_classify_http_error_structured_auth_error() {
    let body = r#"{"error":{"type":"authentication_error","message":"Invalid API key provided"}}"#;
    let (code, msg) = classify_http_error(400, body);
    assert_eq!(code, 2);
    assert!(msg.contains("API Key invalid"));
}

#[test]
fn test_classify_http_error_escaped_structured_field_is_lowercased() {
    // `\u0052` decodes to `R`: the structured field must be lower-cased after
    // JSON decoding so it matches the same patterns as a plain-text body.
    let body = r#"{"error":{"code":"\u0052ate limit exceeded"}}"#;
    let (code, msg) = classify_http_error(400, body);
    assert_eq!(code, 3);
    assert!(msg.contains("Rate limit exceeded"));

    let body = r#"{"error":{"message":"\u0049nvalid API key"}}"#;
    let (code, msg) = classify_http_error(400, body);
    assert_eq!(code, 2);
    assert!(msg.contains("API Key invalid"));
}

#[test]
fn test_classify_http_error_body_contains_rate_limit() {
    let (code, msg) = classify_http_error(403, "rate limit reached");
    assert_eq!(code, 3);
    assert!(msg.contains("Rate limit exceeded"));
}

#[test]
fn test_classify_http_error_unrelated_body_is_not_misclassified() {
    // Generic "invalid" and "limit" words must not be treated as auth/rate errors.
    let (code, _) = classify_http_error(400, "invalid request: token limit too small");
    assert_eq!(code, 4);
}

#[test]
fn test_classify_http_error_5xx() {
    for status in [500, 502, 503, 504] {
        let (code, msg) = classify_http_error(status, "upstream unavailable");
        assert_eq!(code, 4);
        assert!(msg.contains("Server error"), "{msg}");
    }
}

#[test]
fn test_classify_http_error_default() {
    let (code, msg) = classify_http_error(404, "not found");
    assert_eq!(code, 4);
    assert!(msg.contains("Error: HTTP 404"));
}

#[test]
fn test_classify_http_error_403_permission_denied() {
    // 403 without an auth-ish body is a permission problem, not a bad key.
    let (code, msg) = classify_http_error(403, "forbidden");
    assert_eq!(code, 4);
    assert!(msg.contains("403"));
    assert!(msg.contains("permission"));
    assert!(!msg.contains("API Key invalid"));
}

#[test]
fn test_classify_http_error_403_auth_hint_mentions_permission() {
    let (code, msg) = classify_http_error(403, "invalid api key");
    assert_eq!(code, 2);
    assert!(msg.contains("API Key invalid"));
    assert!(msg.contains("permission"));
}

// ---- config::load ----

/// `load` failing; `EffectiveConfig` intentionally does not implement `Debug`
/// (it holds an API key), so `unwrap_err()` is not available.
fn load_err(path: &std::path::Path, provider: Option<&str>, model: Option<&str>) -> String {
    match load(Some(path), provider, model, false, false) {
        Ok(_) => panic!("expected config load to fail"),
        Err(e) => e.to_string(),
    }
}

/// Write a temporary config file and return its path.
/// Temp config file that removes its directory when dropped, so repeated test
/// runs do not accumulate `deepseek-test-<pid>-*` folders in the temp dir.
struct TempConfig {
    dir: PathBuf,
    path: PathBuf,
}

impl TempConfig {
    /// The guard owns `dir` from the moment it exists, so a later panic (even
    /// one from `fs::write`) still removes the directory.
    fn new(dir: PathBuf) -> Self {
        let path = dir.join("config.toml");
        Self { dir, path }
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TempConfig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Each call gets its own directory (process id + monotonically increasing
/// counter), so call sites may reuse `name` — including across loop iterations
/// or for guards kept alive simultaneously — without colliding.
fn write_config(name: &str, contents: &str) -> TempConfig {
    static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
    let unique = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "deepseek-test-{}-{}-{}",
        std::process::id(),
        name,
        unique
    ));
    let guard = TempConfig::new(dir);
    std::fs::create_dir_all(&guard.dir).expect("create temp dir");
    std::fs::write(&guard.path, contents).expect("write config");
    guard
}

#[test]
fn test_load_missing_config_file() {
    let missing = PathBuf::from("/nonexistent/deepseek/config.toml");
    let err = load_err(&missing, None, None);
    assert!(err.contains("config file not found"), "{err}");
    // The caller adds the "Config error: " prefix, so it must not be here.
    assert!(!err.starts_with("error:"), "{err}");
}

#[test]
fn test_load_config_path_is_directory() {
    let dir = std::env::temp_dir();
    let err = load_err(&dir, None, None);
    assert!(err.contains("not a regular file"), "{err}");
}

#[test]
fn test_load_provider_not_found() {
    let cfg = write_config(
        "provider",
        r#"
[[providers]]
name = "other"
base_url = "https://example.com"
api_key = "sk-1234567890abcdef"
"#,
    );
    let err = load_err(cfg.path(), Some("nope"), None);
    assert!(err.contains("provider 'nope' not found"), "{err}");
}

#[test]
fn test_load_empty_model_rejected() {
    let cfg = write_config(
        "empty-model",
        r#"
[[providers]]
name = "p"
base_url = "https://example.com"
api_key = "sk-1234567890abcdef"
"#,
    );
    let err = load_err(cfg.path(), Some("p"), Some("  "));
    assert!(err.contains("model name cannot be empty"), "{err}");
}

#[test]
fn test_load_empty_base_url_rejected() {
    for base_url in ["/", "//", "   ", "  /  "] {
        let cfg = write_config(
            "empty-base",
            &format!(
                r#"
[[providers]]
name = "p"
base_url = "{base_url}"
api_key = "sk-1234567890abcdef"
"#
            ),
        );
        let err = load_err(cfg.path(), Some("p"), None);
        assert!(err.contains("base_url is empty"), "{base_url:?} -> {err}");
    }
}

#[test]
fn test_load_missing_api_key_is_fatal_unless_dry_run() {
    let cfg = write_config(
        "no-key",
        r#"
[[providers]]
name = "p"
base_url = "https://example.com"
"#,
    );
    let err = load_err(cfg.path(), Some("p"), None);
    assert!(err.contains("api_key not configured"), "{err}");

    let cfg = load(Some(cfg.path()), Some("p"), None, false, true).expect("dry-run allows no key");
    assert!(cfg.api_key.is_none());
}

#[test]
fn test_load_model_precedence() {
    let cfg = write_config(
        "precedence",
        r#"
default_provider = "p"
default_model = "cfg-model"

[[providers]]
name = "p"
base_url = "https://example.com/"
api_key = "sk-1234567890abcdef"
default_model = "provider-model"
"#,
    );

    let cli_wins = load(Some(cfg.path()), None, Some("cli-model"), false, false).unwrap();
    assert_eq!(cli_wins.model, "cli-model");

    let provider_wins = load(Some(cfg.path()), None, None, false, false).unwrap();
    assert_eq!(provider_wins.model, "provider-model");
    // Provider selection falls back to `default_provider`.
    assert_eq!(provider_wins.provider, "p");
    assert_eq!(provider_wins.base_url, "https://example.com");
    assert!(provider_wins.api_key.is_some());
}
