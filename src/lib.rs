pub mod cli;
pub mod client;
pub mod config;
pub mod consts;
pub mod prompt;
pub mod run;

pub use client::ApiClient;
pub use client::AppError;
pub use client::OutputChunk;
pub use client::error::classify_http_error;
pub use client::http::DeepSeekClient;
pub use config::EffectiveConfig;
pub use config::format_api_key_display;
pub use config::{ConfigError, load, mask_key};
pub use prompt::resolve_prompt;
pub use prompt::resolve_prompt_from_stdin;
pub use run::{RunOptions, run_with};
