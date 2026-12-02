pub mod error;
pub mod http;
pub mod sse;

use async_trait::async_trait;
use futures_util::Stream;
use serde_json::Value;
use std::pin::Pin;

use crate::message::Message;

pub use error::AppError;

/// Extract reasoning from a delta/message object: native `reasoning_content`
/// first, `reasoning` fallback when empty or null. Never invent a field name.
/// Shared by the streaming and non-streaming paths so they cannot drift.
pub(crate) fn reasoning_field(obj: &Value) -> Option<&str> {
    let non_empty = |key: &str| {
        obj.get(key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
    };
    non_empty("reasoning_content").or_else(|| non_empty("reasoning"))
}

/// A piece of model output, tagged with its destination channel.
///
/// `Content` is written only to stdout; `Reasoning` is written only to stderr.
/// Keeping the two channels distinct at the type level makes "stdout contains
/// only the model response" a structural guarantee.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputChunk {
    Content(String),
    Reasoning(String),
}

/// Abstract API client that can be swapped for testing or different backends.
///
/// Both methods take a message slice rather than a bare `prompt` + `system`.
/// That is the single most important seam in the codebase: the wire format of
/// chat-completions is already a message list, so multi-turn, tool results and
/// skills all flow through the same path without touching the client again.
#[async_trait]
pub trait ApiClient {
    /// Perform a non-streaming chat completion, yielding all output chunks.
    async fn chat(
        &self,
        model: &str,
        messages: &[Message],
        disable_thinking: bool,
    ) -> Result<Vec<OutputChunk>, AppError>;

    /// Perform a streaming chat completion, yielding chunks as they arrive.
    async fn chat_stream(
        &self,
        model: &str,
        messages: &[Message],
        disable_thinking: bool,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<OutputChunk, AppError>> + Send>>, AppError>;
}
