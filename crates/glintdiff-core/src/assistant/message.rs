//! Provider-neutral conversation model shared by every assistant backend.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Opening tag of the review-context preamble attached to user questions.
pub(super) const CONTEXT_OPEN: &str = "<review_context>";
/// Closing tag of the review-context preamble attached to user questions.
pub(super) const CONTEXT_CLOSE: &str = "</review_context>";

/// Who authored a conversation message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

/// One piece of a conversation message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text {
        text: String,
    },
    /// A tool invocation requested by the model.
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
        /// Raw argument text when the model produced arguments that are not a JSON object.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        invalid_json: Option<String>,
    },
    /// The outcome of a tool invocation, sent back to the model.
    ToolResult {
        call_id: String,
        name: String,
        content: String,
        #[serde(default)]
        is_error: bool,
    },
}

/// Provider-native content blocks kept so a backend can replay its own response verbatim
/// (for example reasoning blocks that are only valid unchanged). Never persisted.
#[derive(Clone, Debug, PartialEq)]
pub struct NativeContent {
    pub provider: &'static str,
    pub blocks: Value,
}

/// One message in the assistant conversation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    pub parts: Vec<ContentPart>,
    #[serde(skip)]
    pub native: Option<NativeContent>,
}

impl ChatMessage {
    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            parts: vec![ContentPart::Text { text: text.into() }],
            native: None,
        }
    }

    /// Builds a user question prefixed with a review-context preamble the model can read but
    /// the transcript hides.
    pub fn user_question(context: &str, question: &str) -> Self {
        let context = context.trim();
        let text = if context.is_empty() {
            question.trim().to_string()
        } else {
            format!(
                "{CONTEXT_OPEN}\n{context}\n{CONTEXT_CLOSE}\n\n{}",
                question.trim()
            )
        };
        Self::user_text(text)
    }

    pub fn assistant(parts: Vec<ContentPart>) -> Self {
        Self {
            role: Role::Assistant,
            parts,
            native: None,
        }
    }

    pub fn tool_results(parts: Vec<ContentPart>) -> Self {
        Self {
            role: Role::User,
            parts,
            native: None,
        }
    }

    /// All text parts joined with blank lines.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for part in &self.parts {
            if let ContentPart::Text { text } = part
                && !text.is_empty()
            {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(text);
            }
        }
        out
    }

    /// Text to show in a transcript: the message text without the review-context preamble.
    pub fn display_text(&self) -> String {
        strip_context_preamble(&self.text()).to_string()
    }

    pub fn tool_calls(&self) -> impl Iterator<Item = &ContentPart> {
        self.parts
            .iter()
            .filter(|p| matches!(p, ContentPart::ToolCall { .. }))
    }

    pub fn has_tool_calls(&self) -> bool {
        self.tool_calls().next().is_some()
    }

    /// `true` when the message carries only tool results (no question text).
    pub fn is_tool_results_only(&self) -> bool {
        !self.parts.is_empty()
            && self
                .parts
                .iter()
                .all(|p| matches!(p, ContentPart::ToolResult { .. }))
    }

    /// `true` when this message starts a new question from the reviewer.
    pub fn starts_turn(&self) -> bool {
        self.role == Role::User && !self.is_tool_results_only()
    }

    /// Approximate size in characters, used to keep the conversation within a context budget.
    pub fn approx_chars(&self) -> usize {
        self.parts
            .iter()
            .map(|part| match part {
                ContentPart::Text { text } => text.len(),
                ContentPart::ToolCall {
                    name, arguments, ..
                } => name.len() + arguments.to_string().len(),
                ContentPart::ToolResult { content, .. } => content.len(),
            })
            .sum()
    }
}

/// Removes a leading review-context preamble from `text`.
pub fn strip_context_preamble(text: &str) -> &str {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix(CONTEXT_OPEN)
        && let Some(end) = rest.find(CONTEXT_CLOSE)
    {
        return rest[end + CONTEXT_CLOSE.len()..].trim_start();
    }
    text
}

/// Why the model stopped generating.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// The model finished its answer.
    EndTurn,
    /// The model is waiting for tool results.
    ToolUse,
    /// The output token ceiling cut the response short.
    MaxTokens,
    /// The model or a safety filter declined the request.
    Refusal,
    Other(String),
}

/// Token accounting reported by a backend for one response.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

impl Usage {
    pub fn add(&mut self, other: Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
    }
}

/// One complete model response.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnOutput {
    pub message: ChatMessage,
    pub stop_reason: StopReason,
    pub usage: Usage,
    /// Model that produced the response, when the backend reports it.
    pub model: Option<String>,
    /// Policy category attached to a refusal, when the backend reports one.
    pub refusal_category: Option<String>,
}

/// Failure while talking to an assistant backend or running a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssistantError {
    /// The assistant is disabled or missing required settings.
    Config(String),
    /// The reviewer cancelled the request.
    Cancelled,
    /// The backend rejected replayed reasoning blocks; retrying without them is safe.
    InvalidThinkingHistory(String),
    /// The backend answered with an error status.
    Api {
        status: u16,
        kind: Option<String>,
        message: String,
    },
    /// The request never reached the backend or the connection dropped.
    Transport(String),
    /// The backend sent a response that could not be understood.
    Protocol(String),
    /// An external agent client (such as Claude Code) reported a failure.
    Agent(String),
}

impl fmt::Display for AssistantError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(msg) => write!(f, "{msg}"),
            Self::Cancelled => write!(f, "cancelled"),
            Self::InvalidThinkingHistory(msg) => {
                write!(f, "the API rejected the conversation history: {msg}")
            }
            Self::Api {
                status,
                kind,
                message,
            } => match kind {
                Some(kind) => write!(f, "API error {status} ({kind}): {message}"),
                None => write!(f, "API error {status}: {message}"),
            },
            Self::Transport(msg) => write!(f, "connection failed: {msg}"),
            Self::Protocol(msg) => write!(f, "unexpected API response: {msg}"),
            Self::Agent(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for AssistantError {}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn user_question_hides_context_preamble_in_display_text() {
        let msg = ChatMessage::user_question("Branch: feat/x\nFocused file: a.rs", "  Why?  ");
        assert!(msg.text().starts_with("<review_context>\nBranch: feat/x"));
        assert_eq!(msg.display_text(), "Why?");
        assert!(msg.starts_turn());

        let plain = ChatMessage::user_question("  ", "Hello");
        assert_eq!(plain.text(), "Hello");
        assert_eq!(strip_context_preamble("no preamble"), "no preamble");
    }

    #[test]
    fn serialization_keeps_neutral_parts_and_drops_native_blocks() {
        let mut msg = ChatMessage::assistant(vec![
            ContentPart::Text {
                text: "Looking.".into(),
            },
            ContentPart::ToolCall {
                id: "call_1".into(),
                name: "get_file_diff".into(),
                arguments: json!({"path": "a.rs"}),
                invalid_json: None,
            },
        ]);
        msg.native = Some(NativeContent {
            provider: "anthropic",
            blocks: json!([{"type": "thinking", "thinking": "", "signature": "sig"}]),
        });

        let encoded = serde_json::to_string(&msg).unwrap();
        assert!(!encoded.contains("signature"));
        assert!(!encoded.contains("invalid_json"));

        let decoded: ChatMessage = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.parts, msg.parts);
        assert!(decoded.native.is_none());
        assert!(decoded.has_tool_calls());
        assert!(!decoded.starts_turn());

        let results = ChatMessage::tool_results(vec![ContentPart::ToolResult {
            call_id: "call_1".into(),
            name: "get_file_diff".into(),
            content: "diff".into(),
            is_error: false,
        }]);
        assert!(results.is_tool_results_only());
        assert!(!results.starts_turn());
        assert_eq!(results.approx_chars(), 4);
    }
}
