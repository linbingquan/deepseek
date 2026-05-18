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
    pub default_model: Option<String>,
    #[serde(default)]
    pub providers: Vec<Provider>,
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
    let model = resolve_model(model, provider, &config_file)?;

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
    }

    Ok(EffectiveConfig {
        provider: provider_name.to_string(),
        api_key,
        base_url,
        model,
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

/// Determine the model (CLI > provider > config file > hardcoded default).
fn resolve_model(
    cli_model: Option<&str>,
    provider: &Provider,
    config_file: &ConfigFile,
) -> Result<String, ConfigError> {
    let model = cli_model
        .map(String::from)
        .or_else(|| provider.default_model.clone())
        .or_else(|| config_file.default_model.clone())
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
        default_model: Some(DEFAULT_MODEL.into()),
        providers: vec![Provider {
            name: DEFAULT_PROVIDER.into(),
            api_key: None,
            env_key: Some(DEFAULT_API_KEY_VAR.into()),
            base_url: DEFAULT_API_BASE.into(),
            default_model: Some(DEFAULT_MODEL.into()),
        }],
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
}
