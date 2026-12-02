use super::ApiClient;
use super::error::AppError;
use super::sse::SseParser;
use super::OutputChunk;
use crate::message::Message;
use async_trait::async_trait;
use futures_util::Stream;
use serde_json::Value;
use std::pin::Pin;

/// Build the JSON body for a chat completion request.
///
/// The message list is passed through verbatim: whatever the caller assembled
/// (today: optional system + one user) becomes the API's `messages` array.
/// `Message` is `Serialize`, so no per-role hand-building is needed here.
///
/// `disable_thinking` adds `thinking: {"type":"disabled"}` — the documented
/// DeepSeek switch for turning thinking off at the request level. This is a
/// CLI flag only; it is never written to any config file.
pub fn build_request(model: &str, messages: &[Message], disable_thinking: bool) -> Value {
    let mut body = serde_json::json!({ "model": model, "messages": messages });
    if disable_thinking {
        body["thinking"] = serde_json::json!({ "type": "disabled" });
    }
    body
}

/// Extract the reasoning text from a non-streaming `message` object.
/// Delegates to the shared field resolver used by the streaming path.
pub fn message_reasoning(msg: &Value) -> Option<&str> {
    super::reasoning_field(msg)
}

// ---------- DeepSeek HTTP client ----------
pub struct DeepSeekClient {
    api_base: String,
    api_key: String,
    client: reqwest::Client,
}

/// Trim all trailing slashes from a URL base, normalising
/// `https://api.deepseek.com//` → `https://api.deepseek.com`.
pub fn trim_trailing_slash(url: &str) -> &str {
    url.trim_end_matches('/')
}

/// Build the chat-completions endpoint from a base URL.
pub fn completions_url(base: &str) -> String {
    let base = trim_trailing_slash(base);
    if base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{base}/chat/completions")
    }
}

impl DeepSeekClient {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Result<Self, AppError> {
        let url = base_url.into();
        let base_url = trim_trailing_slash(&url);
        let client = reqwest::Client::builder()
            .connect_timeout(crate::consts::HTTP_CONNECT_TIMEOUT)
            .read_timeout(crate::consts::HTTP_READ_TIMEOUT)
            .build()?;
        Ok(Self {
            api_base: base_url.to_string(),
            api_key: api_key.into(),
            client,
        })
    }

    /// POST a chat-completion body and return the response, turning non-2xx
    /// statuses into [`AppError::Http`]. Shared by both code paths.
    async fn send(&self, body: Value) -> Result<reqwest::Response, AppError> {
        let resp = self
            .client
            .post(completions_url(&self.api_base))
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Http { status, body });
        }
        Ok(resp)
    }
}

#[async_trait]
impl ApiClient for DeepSeekClient {
    async fn chat(
        &self,
        model: &str,
        messages: &[Message],
        disable_thinking: bool,
    ) -> Result<Vec<OutputChunk>, AppError> {
        let mut body = build_request(model, messages, disable_thinking);
        body["stream"] = Value::Bool(false);

        let resp = self.send(body).await?;
        let json: Value = resp
            .json()
            .await
            .map_err(|e| AppError::Parse(e.to_string()))?;

        let message = &json["choices"][0]["message"];
        let content = message["content"].as_str().unwrap_or("");

        let mut chunks = Vec::new();
        if !disable_thinking
            && let Some(reasoning) = message_reasoning(message)
        {
            chunks.push(OutputChunk::Reasoning(reasoning.to_string()));
        }
        if !content.is_empty() {
            chunks.push(OutputChunk::Content(content.to_string()));
        }
        Ok(chunks)
    }

    async fn chat_stream(
        &self,
        model: &str,
        messages: &[Message],
        disable_thinking: bool,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<OutputChunk, AppError>> + Send>>, AppError> {
        let mut body = build_request(model, messages, disable_thinking);
        body["stream"] = Value::Bool(true);

        let resp = self.send(body).await?;
        let byte_stream = resp.bytes_stream();
        Ok(Box::pin(SseParser::new(byte_stream, disable_thinking)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_trim_trailing_slash() {
        assert_eq!(trim_trailing_slash("https://x//"), "https://x");
    }

    #[test]
    fn test_base_url_joining() {
        assert_eq!(
            completions_url("https://api.deepseek.com/"),
            "https://api.deepseek.com/chat/completions"
        );
        assert_eq!(
            completions_url("https://openrouter.ai/api/v1/chat/completions"),
            "https://openrouter.ai/api/v1/chat/completions"
        );
    }

    #[test]
    fn test_build_request_messages_and_model() {
        let msgs = vec![Message::system("be nice"), Message::user("the prompt")];
        let body = build_request("model-x", &msgs, false);
        assert_eq!(body["model"], "model-x");
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "be nice");
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[1]["content"], "the prompt");
        assert!(body.get("thinking").is_none());
    }

    #[test]
    fn test_build_request_passes_through_many_messages() {
        // Proves the seam: a multi-turn history is forwarded verbatim, no
        // code change needed when the CLI later produces more than one turn.
        let msgs = vec![
            Message::system("sys"),
            Message::user("q1"),
            Message::assistant("a1"),
            Message::user("q2"),
        ];
        let body = build_request("m", &msgs, false);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[2]["role"], "assistant");
        assert_eq!(messages[2]["content"], "a1");
    }

    #[test]
    fn test_disable_thinking_adds_request_field() {
        let msgs = vec![Message::user("hi")];
        let body = build_request("m", &msgs, true);
        assert_eq!(body["thinking"]["type"], "disabled");
    }

    #[test]
    fn test_message_reasoning_accepts_both_field_names() {
        let deepseek = serde_json::json!({ "reasoning_content": "think ds" });
        let openrouter = serde_json::json!({ "reasoning": "think or" });
        assert_eq!(message_reasoning(&deepseek), Some("think ds"));
        assert_eq!(message_reasoning(&openrouter), Some("think or"));
    }

    #[test]
    fn test_message_reasoning_prefers_native_field() {
        let msg = serde_json::json!({
            "reasoning_content": "native",
            "reasoning": "normalized"
        });
        assert_eq!(message_reasoning(&msg), Some("native"));
    }

    #[test]
    fn test_message_reasoning_falls_back_on_empty_or_null() {
        for empty in [serde_json::json!(""), serde_json::Value::Null] {
            let msg = serde_json::json!({
                "reasoning_content": empty,
                "reasoning": "fallback"
            });
            assert_eq!(message_reasoning(&msg), Some("fallback"));
        }
    }
}
