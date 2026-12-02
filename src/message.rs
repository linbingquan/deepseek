//! Wire-level conversation types.
//!
//! A request to the chat-completions API is a list of messages, not a single
//! prompt. Modelling that shape now — even though the CLI currently sends
//! exactly one user message (plus an optional system message) — means the
//! client, request builder and runner never need to change when multi-turn,
//! tools or skills are added later. Adding a new content kind is additive.

use serde::{Serialize, Serializer};

/// Who produced a message. Serialized as lowercase to match the API's
/// `role` field (`system`, `user`, `assistant`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

/// The payload of a message.
///
/// Only `Text` exists today. Keeping it as an enum means multimodal or
/// tool-result content can be added later without touching `Message`, the
/// client trait, or the runner — they all operate on `Message` values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Text(String),
}

// Serialize `Content::Text("hi")` as the plain string `"hi"`, not as an
// externally-tagged enum object like `{"Text":"hi"}`. This keeps the wire
// shape exactly `{"role":"user","content":"hi"}`.
impl Serialize for Content {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Content::Text(text) => serializer.serialize_str(text),
        }
    }
}

/// One message in a conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Message {
    pub role: Role,
    pub content: Content,
}

impl Message {
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: Content::Text(text.into()),
        }
    }

    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: Content::Text(text.into()),
        }
    }

    pub fn assistant(text: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: Content::Text(text.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_role_serializes_lowercase() {
        assert_eq!(serde_json::to_value(Role::System).unwrap(), "system");
        assert_eq!(serde_json::to_value(Role::User).unwrap(), "user");
        assert_eq!(serde_json::to_value(Role::Assistant).unwrap(), "assistant");
    }

    #[test]
    fn test_message_wire_shape() {
        let msg = Message::user("hello");
        let value = serde_json::to_value(&msg).unwrap();
        assert_eq!(value["role"], "user");
        assert_eq!(value["content"], "hello");
        assert_eq!(value.as_object().unwrap().len(), 2);
    }

    #[test]
    fn test_constructors_set_the_right_role() {
        assert_eq!(Message::system("s").role, Role::System);
        assert_eq!(Message::user("u").role, Role::User);
        assert_eq!(Message::assistant("a").role, Role::Assistant);
    }
}
