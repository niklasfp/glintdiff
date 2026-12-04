//! Backend boundary for the review assistant plus HTTP plumbing shared by the API backends.

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use reqwest::blocking::{Client, RequestBuilder, Response};
use serde_json::Value;

use crate::config::{AssistantBackend as BackendKind, AssistantConfig};

use super::anthropic::AnthropicBackend;
use super::message::{AssistantError, ChatMessage, TurnOutput};
use super::openai::OpenAiBackend;
use super::tools::ToolSpec;

/// Time allowed to establish a connection to the API.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// Safety net for one streamed response; long agentic answers stay well below it.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Retries after the first attempt for rate limits, overloads, and dropped connections.
const MAX_RETRIES: u32 = 2;

/// Longest wait honored from a `retry-after` header.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(20);

/// Everything a backend needs to produce one model response.
pub struct TurnRequest<'a> {
    pub system: &'a str,
    pub messages: &'a [ChatMessage],
    pub tools: &'a [ToolSpec],
}

/// Incremental output surfaced while a response streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendEvent<'a> {
    /// A fragment of the visible answer.
    TextDelta(&'a str),
    /// The model started reasoning before answering.
    Thinking,
}

/// A model endpoint that can answer one turn of the review conversation.
pub trait AssistantBackend: Send {
    /// Human-readable backend and model, e.g. `"Anthropic · claude-opus-5-5"`.
    fn label(&self) -> String;

    /// Streams one response. Implementations check `cancel` between stream events.
    fn stream_turn(
        &mut self,
        request: &TurnRequest<'_>,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(BackendEvent<'_>),
    ) -> Result<TurnOutput, AssistantError>;
}

/// Builds the model API backend selected by `[assistant] backend`, resolving its API key from
/// the environment or macOS Keychain.
pub fn build_backend(
    config: &AssistantConfig,
) -> Result<Box<dyn AssistantBackend>, AssistantError> {
    match config.backend {
        BackendKind::Off => Err(AssistantError::Config(
            "The review assistant is off. Choose a backend under Settings → Assistant, or set \
             `backend = \"anthropic\"` or `backend = \"openai\"` in the `[assistant]` section of \
             config.toml."
                .to_string(),
        )),
        BackendKind::ClaudeCode | BackendKind::Acp => Err(AssistantError::Config(
            "Agent clients run their own agent loop and are not a model API backend.".to_string(),
        )),
        BackendKind::Anthropic => Ok(Box::new(AnthropicBackend::from_config(&config.anthropic)?)),
        BackendKind::OpenAi => Ok(Box::new(OpenAiBackend::from_config(&config.openai)?)),
    }
}

pub(crate) fn build_client() -> Result<Client, AssistantError> {
    Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(RESPONSE_TIMEOUT)
        .user_agent(format!("glintdiff/{}", crate::APP_VERSION))
        .build()
        .map_err(|e| AssistantError::Transport(format!("build HTTP client: {e}")))
}

/// Sends a request, retrying rate limits, overloads, and connection failures with backoff.
/// A non-success status is returned as [`AssistantError::Api`].
pub(crate) fn send_with_retry(
    build: impl Fn() -> RequestBuilder,
    cancel: &AtomicBool,
) -> Result<Response, AssistantError> {
    let mut attempt = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(AssistantError::Cancelled);
        }
        match build().send() {
            Ok(resp) if resp.status().is_success() => return Ok(resp),
            Ok(resp) => {
                let status = resp.status().as_u16();
                let retryable = matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 529)
                    && header_str(&resp, "x-should-retry") != Some("false");
                if retryable && attempt < MAX_RETRIES {
                    let wait = header_str(&resp, "retry-after")
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .map(Duration::from_secs)
                        .unwrap_or_else(|| backoff(attempt))
                        .min(MAX_RETRY_WAIT);
                    sleep_unless_cancelled(wait, cancel)?;
                    attempt += 1;
                    continue;
                }
                return Err(api_error(status, &resp.text().unwrap_or_default()));
            }
            Err(e) => {
                if (e.is_connect() || e.is_timeout()) && attempt < MAX_RETRIES {
                    sleep_unless_cancelled(backoff(attempt), cancel)?;
                    attempt += 1;
                    continue;
                }
                return Err(AssistantError::Transport(e.without_url().to_string()));
            }
        }
    }
}

fn header_str<'a>(resp: &'a Response, name: &str) -> Option<&'a str> {
    resp.headers().get(name).and_then(|v| v.to_str().ok())
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(800 * (1 << attempt.min(4)))
}

fn sleep_unless_cancelled(total: Duration, cancel: &AtomicBool) -> Result<(), AssistantError> {
    let step = Duration::from_millis(50);
    let mut waited = Duration::ZERO;
    while waited < total {
        if cancel.load(Ordering::Relaxed) {
            return Err(AssistantError::Cancelled);
        }
        thread::sleep(step);
        waited += step;
    }
    Ok(())
}

/// Builds an [`AssistantError::Api`] from an error response body in either the Anthropic
/// (`{"type":"error","error":{..}}`) or OpenAI (`{"error":{..}}`) shape.
pub(crate) fn api_error(status: u16, body: &str) -> AssistantError {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let (kind, message) = parsed.as_ref().map(error_fields).unwrap_or((None, None));
    let message = message.unwrap_or_else(|| {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            "no error details returned".to_string()
        } else {
            preview(trimmed, 300)
        }
    });
    AssistantError::Api {
        status,
        kind,
        message,
    }
}

/// Extracts `(type, message)` from an API error payload.
pub(crate) fn error_fields(value: &Value) -> (Option<String>, Option<String>) {
    let err = value.get("error").unwrap_or(value);
    if let Some(text) = err.as_str() {
        return (None, Some(text.to_string()));
    }
    let kind = ["type", "code"]
        .iter()
        .find_map(|key| err.get(*key).and_then(Value::as_str))
        .map(ToString::to_string);
    let message = err
        .get("message")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    (kind, message)
}

pub(crate) fn preview(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// Joins an API base URL and an endpoint path without doubling slashes.
pub(crate) fn join_url(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim().trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_error_reads_anthropic_and_openai_shapes() {
        let anthropic = api_error(
            400,
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"bad"}}"#,
        );
        assert_eq!(
            anthropic,
            AssistantError::Api {
                status: 400,
                kind: Some("invalid_request_error".into()),
                message: "bad".into()
            }
        );

        let openai = api_error(
            401,
            r#"{"error":{"message":"Incorrect API key","type":null,"code":"invalid_api_key"}}"#,
        );
        assert_eq!(
            openai,
            AssistantError::Api {
                status: 401,
                kind: Some("invalid_api_key".into()),
                message: "Incorrect API key".into()
            }
        );

        let plain = api_error(502, "upstream exploded");
        assert_eq!(
            plain.to_string(),
            "API error 502: upstream exploded".to_string()
        );
        assert_eq!(
            api_error(500, "").to_string(),
            "API error 500: no error details returned"
        );
    }

    #[test]
    fn join_url_normalizes_slashes_and_off_backend_explains_setup() {
        assert_eq!(
            join_url("https://api.openai.com/v1/", "/chat/completions"),
            "https://api.openai.com/v1/chat/completions"
        );
        let err = build_backend(&AssistantConfig::default()).err().unwrap();
        assert!(err.to_string().contains("Settings → Assistant"));
    }
}
