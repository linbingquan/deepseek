use serde::Deserialize;
use std::error::Error;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::consts::{
    CONFIG_DIR_NAME, CONFIG_FILE_NAME, DEFAULT_API_BASE, DEFAULT_API_KEY_VAR, DEFAULT_MODEL,
    DEFAULT_PROVIDER,
};

/// Deserialize-safe config file representation.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    #[serde(default)]
    pub default_provider: Option<String>,
    #[serde(default)]
    pub providers: Vec<Provider>,
    /// Whole replacement for the base system prompt (chat has none; -e and
    /// describe have built-in prompts). CLI `--system-prompt` wins over this.
    #[serde(default)]
    pub system_prompt: Option<String>,
    /// Text appended after the base system prompt. CLI `--append-system-prompt`
    /// segments are appended after this one.
    #[serde(default)]
    pub append_system_prompt: Option<String>,
}

/// Provider definition in config file.
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub name: String,
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub env_key: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
}

/// Fully resolved, effective configuration.
pub struct EffectiveConfig {
    pub provider: String,
    /// `None` when no API key could be resolved (dry-run mode).
    pub api_key: Option<String>,
    /// Whitespace and trailing slashes have been stripped.
    pub base_url: String,
    pub model: String,
    /// Config-file system-prompt settings, before CLI overrides are merged.
    pub prompts: PromptSources,
}

/// System-prompt inputs from config.toml (CLI flags are merged on top by
/// `SystemPromptConfig::from_sources`). Both values are trimmed; blank means
/// "not set". `system_prompt` replaces the base, `append_system_prompt` is
/// appended after it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptSources {
    pub replace: Option<String>,
    pub append: Option<String>,
}

/// The fully merged system-prompt spec used by all three scenes (chat, -e,
/// describe). `replace` overrides the scene's base prompt entirely; `appends`
/// are appended after the selected base, in order (config first, then each
/// CLI `--append-system-prompt`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemPromptConfig {
    pub replace: Option<String>,
    pub appends: Vec<String>,
}

impl SystemPromptConfig {
    /// Merge config-file sources with CLI flags. CLI replace wins over config
    /// replace; appends are ordered config-first then CLI (declaration order).
    pub fn from_sources(cfg: &PromptSources, cli_replace: Option<&str>, cli_appends: &[String]) -> Self {
        let clean = |s: Option<&str>| s.map(str::trim).filter(|t| !t.is_empty()).map(String::from);
        let replace = clean(cli_replace).or_else(|| clean(cfg.replace.as_deref()));
        let mut appends = Vec::new();
        if let Some(a) = clean(cfg.append.as_deref()) {
            appends.push(a);
        }
        appends.extend(cli_appends.iter().filter_map(|s| clean(Some(s))));
        Self { replace, appends }
    }

    /// Compose the final system prompt for a scene.
    /// `base` is the scene's built-in prompt (`None` in plain chat). A
    /// `replace` overrides `base` entirely. Every append is joined with a
    /// blank line after the selected base. Returns `None` only when nothing
    /// at all is present (chat with no system and no appends).
    pub fn compose(&self, base: Option<&str>) -> Option<String> {
        // A blank `replace` must not mask the scene's base prompt.
        let replace = self.replace.as_deref().filter(|s| !s.trim().is_empty());
        let head = replace.or_else(|| base.filter(|s| !s.trim().is_empty()));
        let mut parts: Vec<&str> = Vec::new();
        if let Some(h) = head {
            parts.push(h);
        }
        parts.extend(self.appends.iter().map(String::as_str).filter(|s| !s.trim().is_empty()));
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("\n\n"))
        }
    }
}

/// Errors raised while resolving configuration.
#[derive(Debug)]
pub enum ConfigError {
    NotFound(PathBuf),
    NotAFile(PathBuf),
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    ProviderNotFound(String),
    EmptyBaseUrl(String),
    MissingApiKey(Option<String>),
    EmptyModel,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::NotFound(path) => {
                write!(f, "config file not found: {}", path.display())
            }
            ConfigError::NotAFile(path) => {
                write!(f, "config path is not a regular file: {}", path.display())
            }
            ConfigError::Read { path, source } => {
                write!(f, "cannot read config file {}: {}", path.display(), source)
            }
            ConfigError::Parse { path, source } => {
                write!(f, "invalid config file {}: {}", path.display(), source)
            }
            ConfigError::ProviderNotFound(name) => {
                write!(f, "provider '{}' not found in configuration", name)
            }
            ConfigError::EmptyBaseUrl(name) => {
                write!(f, "base_url is empty for provider '{}'", name)
            }
            ConfigError::MissingApiKey(Some(key)) => {
                write!(f, "api_key not configured (try setting {})", key)
            }
            ConfigError::MissingApiKey(None) => write!(f, "api_key not configured"),
            ConfigError::EmptyModel => write!(f, "model name cannot be empty"),
        }
    }
}

impl Error for ConfigError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ConfigError::Read { source, .. } => Some(source),
            ConfigError::Parse { source, .. } => Some(source),
            _ => None,
        }
    }
}

// ---------- display helpers ----------

/// Mask the API key for display, keeping the first and last four characters.
/// Keys are ASCII (provider-issued tokens), so byte length equals character count.
pub fn mask_key(key: &str) -> String {
    let len = key.len();
    if len <= 8 {
        return "*".repeat(len.max(1));
    }
    format!("{}{}{}", &key[..4], "*".repeat(len - 8), &key[len - 4..])
}

/// Format the API key for display. Returns `"<not configured>"` when the
/// key is `None`, otherwise returns the masked key.
pub fn format_api_key_display(key: &Option<String>) -> String {
    match key {
        Some(k) => mask_key(k),
        None => "(not configured)".to_string(),
    }
}

/// Print verbose info to **stderr**, so diagnostic output never mixes with
/// the model response on stdout (which may be piped or redirected).
pub fn eprint_verbose_info(api_key: &str, api_base: &str, model: &str, system: Option<&str>) {
    eprintln!("Using API Key: {}", mask_key(api_key));
    eprintln!("Using API Base: {}", api_base);
    eprintln!("Using Model: {}", model);
    if let Some(s) = system {
        eprintln!("System: <{} chars>", s.chars().count());
    }
}

// ---------- config loading ----------

/// Load effective configuration from config file, with optional provider/model overrides.
/// `allow_missing_key` — when true (dry-run), missing api_key is a warning, not a fatal error.
pub fn load(
    config_path: Option<&Path>,
    provider: Option<&str>,
    model: Option<&str>,
    verbose: bool,
    allow_missing_key: bool,
) -> Result<EffectiveConfig, ConfigError> {
    let config_path = resolve_config_path(config_path)?;
    let config_file = read_config_file(config_path.as_deref())?;

    let provider_name = provider
        .or(config_file.default_provider.as_deref())
        .unwrap_or(DEFAULT_PROVIDER);
    let provider = find_provider(&config_file, provider_name)?;

    let base_url = validate_base_url(provider)?;
    let api_key = resolve_api_key(provider, allow_missing_key)?;
    let model = resolve_model(model, provider)?;

    if verbose {
        match config_path.as_deref() {
            Some(path) => eprintln!("ConfigFile: {}", path.display()),
            None => eprintln!("ConfigFile: (none, using built-in defaults)"),
        }
        eprintln!("Provider: {}", provider_name);
        eprintln!("BaseURL: {}", base_url);
        eprintln!(
            "EnvKey: {}",
            provider.env_key.as_deref().unwrap_or("(none)")
        );
        if let Some(s) = config_file.system_prompt.as_deref() {
            eprintln!("SystemPrompt: <{} chars>", s.trim().chars().count());
        }
        if let Some(a) = config_file.append_system_prompt.as_deref() {
            eprintln!("AppendSystemPrompt: <{} chars>", a.trim().chars().count());
        }
    }

    let prompts = PromptSources {
        replace: config_file.system_prompt.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from),
        append: config_file.append_system_prompt.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from),
    };

    Ok(EffectiveConfig {
        provider: provider_name.to_string(),
        api_key,
        base_url,
        model,
        prompts,
    })
}

/// Resolve the config file path: explicit path wins, otherwise the default
/// location is used only if it is an existing regular file.
fn resolve_config_path(explicit: Option<&Path>) -> Result<Option<PathBuf>, ConfigError> {
    if let Some(path) = explicit {
        if !path.exists() {
            return Err(ConfigError::NotFound(path.to_path_buf()));
        }
        if !path.is_file() {
            return Err(ConfigError::NotAFile(path.to_path_buf()));
        }
        return Ok(Some(path.to_path_buf()));
    }
    let default_path = dirs::config_dir().map(|d| d.join(CONFIG_DIR_NAME).join(CONFIG_FILE_NAME));
    Ok(default_path.filter(|p| p.is_file()))
}

/// Read and parse the config file, or fall back to the built-in defaults.
fn read_config_file(path: Option<&Path>) -> Result<ConfigFile, ConfigError> {
    let Some(path) = path else {
        return Ok(default_config_file());
    };
    let content = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    toml::from_str(&content).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source,
    })
}

/// Choose the provider by name (CLI > config file > built-in default).
fn find_provider<'a>(config_file: &'a ConfigFile, name: &str) -> Result<&'a Provider, ConfigError> {
    config_file
        .providers
        .iter()
        .find(|p| p.name == name)
        .ok_or_else(|| ConfigError::ProviderNotFound(name.to_string()))
}

/// Normalise the base URL once, at load time: strip whitespace and trailing
/// slashes. Reject empty or slash-only values, which would otherwise produce
/// requests to `""` or `/chat/completions`.
fn validate_base_url(provider: &Provider) -> Result<String, ConfigError> {
    let base_url = provider.base_url.trim().trim_end_matches('/');
    if base_url.is_empty() {
        return Err(ConfigError::EmptyBaseUrl(provider.name.clone()));
    }
    Ok(base_url.to_string())
}

/// Resolve the API key: config file value > `env_key` environment variable.
fn resolve_api_key(
    provider: &Provider,
    allow_missing_key: bool,
) -> Result<Option<String>, ConfigError> {
    let api_key = provider
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            provider
                .env_key
                .as_deref()
                .and_then(|k| std::env::var(k).ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });

    match api_key {
        Some(key) => Ok(Some(key)),
        None => {
            let err = ConfigError::MissingApiKey(provider.env_key.clone());
            if allow_missing_key {
                eprintln!("Warning: {} — continuing in dry-run mode", err);
                Ok(None)
            } else {
                Err(err)
            }
        }
    }
}

/// Determine the model (CLI > provider > hardcoded default).
fn resolve_model(cli_model: Option<&str>, provider: &Provider) -> Result<String, ConfigError> {
    let model = cli_model
        .map(String::from)
        .or_else(|| provider.default_model.clone())
        .unwrap_or_else(|| DEFAULT_MODEL.to_string());
    if model.trim().is_empty() {
        return Err(ConfigError::EmptyModel);
    }
    Ok(model)
}

/// Built-in fallback when no config file is found.
fn default_config_file() -> ConfigFile {
    ConfigFile {
        default_provider: Some(DEFAULT_PROVIDER.into()),
        providers: vec![Provider {
            name: DEFAULT_PROVIDER.into(),
            api_key: None,
            env_key: Some(DEFAULT_API_KEY_VAR.into()),
            base_url: DEFAULT_API_BASE.into(),
            default_model: Some(DEFAULT_MODEL.into()),
        }],
        system_prompt: None,
        append_system_prompt: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_unknown_config_field_is_rejected() {
        let result = toml::from_str::<ConfigFile>(
            r#"
default_provider = "p"

[[providers]]
name = "p"
base_ur = "https://example.com"
"#,
        );
        // Match instead of `unwrap_err()`: ConfigFile deliberately has no
        // Debug impl because it may hold API keys.
        let err = match result {
            Ok(_) => panic!("unknown field should be rejected"),
            Err(e) => e,
        };
        assert!(err.to_string().contains("base_ur"), "{err}");
    }

    #[test]
    fn test_base_url_is_normalised_at_load_time() {
        let provider = Provider {
            name: "p".into(),
            base_url: "  https://example.com//  ".into(),
            api_key: None,
            env_key: None,
            default_model: None,
        };
        assert_eq!(validate_base_url(&provider).unwrap(), "https://example.com");
    }

    #[test]
    fn test_prompt_sources_round_trip() {
        let cfg: ConfigFile = toml::from_str(
            r#"
system_prompt = "  BASE  "
append_system_prompt = "  APPEND  "

[[providers]]
name = "p"
base_url = "https://example.com"
"#,
        )
        .unwrap();
        assert_eq!(cfg.system_prompt.as_deref(), Some("  BASE  "));
        assert_eq!(cfg.append_system_prompt.as_deref(), Some("  APPEND  "));
    }

    #[test]
    fn test_from_sources_cli_wins_and_append_order() {
        let cfg = PromptSources {
            replace: Some("CFG BASE".into()),
            append: Some("CFG APPEND".into()),
        };
        // CLI replace wins over config; appends are config-first then CLI in order.
        let spc = SystemPromptConfig::from_sources(
            &cfg,
            Some("CLI BASE"),
            &["CLI A".into(), "CLI B".into()],
        );
        assert_eq!(spc.replace.as_deref(), Some("CLI BASE"));
        assert_eq!(spc.appends, vec!["CFG APPEND", "CLI A", "CLI B"]);

        // No CLI replace → config replace survives; blank CLI replace is ignored.
        let spc = SystemPromptConfig::from_sources(&cfg, Some("   "), &[]);
        assert_eq!(spc.replace.as_deref(), Some("CFG BASE"));
        assert_eq!(spc.appends, vec!["CFG APPEND"]);
    }

    #[test]
    fn test_compose_replace_base_and_appends() {
        // chat: no base, no config → None; appends alone become the system.
        let empty = SystemPromptConfig::default();
        assert_eq!(empty.compose(None), None);

        let only_append = SystemPromptConfig { replace: None, appends: vec!["A".into()] };
        assert_eq!(only_append.compose(None).as_deref(), Some("A"));

        // -e: base is kept when no replace, appends follow.
        let with_base = SystemPromptConfig { replace: None, appends: vec!["A".into(), "B".into()] };
        assert_eq!(with_base.compose(Some("BUILT-IN")).as_deref(), Some("BUILT-IN\n\nA\n\nB"));

        // replace overrides base entirely.
        let replaced = SystemPromptConfig { replace: Some("CUSTOM".into()), appends: vec!["A".into()] };
        assert_eq!(replaced.compose(Some("BUILT-IN")).as_deref(), Some("CUSTOM\n\nA"));

        // blank segments are dropped.
        let blanks = SystemPromptConfig { replace: Some("  ".into()), appends: vec!["  ".into(), "X".into()] };
        assert_eq!(blanks.compose(Some("BUILT-IN")).as_deref(), Some("BUILT-IN\n\nX"));
    }
}
