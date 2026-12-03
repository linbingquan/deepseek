pub mod cli;
pub mod client;
pub mod config;
pub mod consts;
pub mod execute;
pub mod message;
pub mod prompt;
pub mod record;
pub mod run;

pub use client::ApiClient;
pub use client::AppError;
pub use client::OutputChunk;
pub use client::error::classify_http_error;
pub use client::http::DeepSeekClient;
pub use config::EffectiveConfig;
pub use config::format_api_key_display;
pub use config::{
    ConfigError, PromptSources, SystemPromptConfig, load, mask_key,
};
pub use message::{Content, Message, Role};
pub use prompt::resolve_prompt;
pub use prompt::resolve_prompt_from_stdin;
pub use record::{Record, RecordConfig, append_record, default_record_path, show_system_prompt};
pub use run::{RunOutcome, RunOptions, run_with};
pub use execute::{
    Action, ExecuteDecision, ExecuteOptions, Shell, clean_command, describe_command, detect_shell,
    detect_shell_from, execute, extract_code_block, menu_prompt, parse_action, platform_description,
    read_action_line_mode, run_shell_command, strip_desktop_qualifier, strip_think_tags,
};
#[cfg(feature = "interactive")]
pub use execute::{copy_command, copy_via};
