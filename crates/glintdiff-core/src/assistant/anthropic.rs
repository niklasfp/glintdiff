//! Anthropic Messages API backend (`POST /v1/messages`) with SSE streaming and tool use.
//!
//! Responses are replayed verbatim on later requests: reasoning blocks are only valid unchanged
//! and in the conversation that produced them, so the system prompt, tool set, and earlier
//! messages are never rewritten between requests.

use std::collections::BTreeMap;
use std::io::BufReader;
use std::sync::atomic::{AtomicBool, Ordering};

use reqwest::blocking::{Client, RequestBuilder, Response};
use serde_json::{Map, Value, json};

use crate::config::{
    AnthropicAssistantConfig, DEFAULT_ANTHROPIC_API_KEY_ENV, DEFAULT_ANTHROPIC_BASE_URL,
    resolve_secret_spec,
};

use super::backend::{
    AssistantBackend, BackendEvent, TurnRequest, api_error, build_client, error_fields, join_url,
    send_with_retry,
};
use super::message::{
    AssistantError, ChatMessage, ContentPart, NativeContent, Role, StopReason, TurnOutput, Usage,
};
use super::sse::SseReader;

/// Provider tag stored with replayable native content blocks.
pub(crate) const PROVIDER: &str = "anthropic";

const API_VERSION: &str = "2026-10-21";

/// Beta that lets the API re-run a declined request on a recommended fallback model.
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

/// Key under which unparseable tool arguments are reported back to the model.
pub(crate) const INVALID_JSON_KEY: &str = "INVALID_JSON";

/// Streaming Anthropic Messages API client.
pub struct AnthropicBackend {
    client: Client,
    url: String,
    api_key: Option<String>,
    model: String,
    max_tokens: u32,
    effort: Option<&'static str>,
    /// `true` when talking to `api.anthropic.com` rather than a gateway or proxy.
    first_party: bool,
    use_fallbacks: bool,
}

impl AnthropicBackend {
    /// Builds the backend from `[assistant.anthropic]`, resolving the API key from the
    /// configured secret spec (or `ANTHROPIC_API_KEY`).
    pub fn from_config(cfg: &AnthropicAssistantConfig) -> Result<Self, AssistantError> {
        let spec = cfg
            .api_key_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_ANTHROPIC_API_KEY_ENV);
        let api_key = resolve_secret_spec(spec);
        if api_key.is_none() && is_first_party(cfg.base_url.as_deref()) {
            return Err(AssistantError::Config(format!(
                "No Anthropic API key found in `{spec}`. Export that environment variable, or set \
                 the assistant's API key setting to an env var name or `keychain:<service>`."
            )));
        }
        Self::new(cfg, api_key)
    }

    /// Builds the backend with an already-resolved API key.
    pub fn new(
        cfg: &AnthropicAssistantConfig,
        api_key: Option<String>,
    ) -> Result<Self, AssistantError> {
        let model = cfg.model.trim();
        if model.is_empty() {
            return Err(AssistantError::Config(
                "Enter a model name for the Anthropic backend (for example claude-opus-5-5)."
                    .to_string(),
            ));
        }
        let first_party = is_first_party(cfg.base_url.as_deref());
        let base = cfg
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_ANTHROPIC_BASE_URL);
        let url = if base.trim_end_matches('/').ends_with("/v1") {
            join_url(base, "messages")
        } else {
            join_url(base, "v1/messages")
        };
        Ok(Self {
            client: build_client()?,
            url,
            api_key,
            model: model.to_string(),
            max_tokens: cfg.max_tokens,
            effort: cfg.effort.api_value(),
            first_party,
            // Server-side fallbacks exist on the first-party API only.
            use_fallbacks: cfg.refusal_fallback && first_party,
        })
    }

    fn request_builder(&self, body: &Value) -> RequestBuilder {
        let mut req = self
            .client
            .post(&self.url)
            .header("content-type", "application/json")
            .header("anthropic-version", API_VERSION)
            .json(body);
        if let Some(key) = &self.api_key {
            req = req.header("x-api-key", key);
        }
        if self.use_fallbacks {
            req = req.header("anthropic-beta", FALLBACK_BETA);
        }
        req
    }

    fn build_body(&self, request: &TurnRequest<'_>) -> Value {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                let mut def = json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.input_schema,
                });
                // Gateways in front of the API may not know this field, so it is only sent to
                // the first-party endpoint. Arguments are validated before a tool runs.
                if self.first_party {
                    def["eager_input_streaming"] = json!(true);
                }
                def
            })
            .collect();
        let messages: Vec<Value> = request
            .messages
            .iter()
            .filter_map(message_to_wire)
            .collect();

        let mut body = json!({
            "model": self.model,
            "max_tokens": self.max_tokens,
            "stream": true,
            "system": request.system,
            "messages": messages,
        });
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        if let Some(effort) = self.effort {
            body["output_config"] = json!({ "effort": effort });
        }
        if self.first_party {
            body["cache_control"] = json!({ "type": "ephemeral" });
        }
        if self.use_fallbacks {
            body["fallbacks"] = json!("default");
        }
        body
    }
}

impl AssistantBackend for AnthropicBackend {
    fn label(&self) -> String {
        format!("Anthropic · {}", self.model)
    }

    fn stream_turn(
        &mut self,
        request: &TurnRequest<'_>,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(BackendEvent<'_>),
    ) -> Result<TurnOutput, AssistantError> {
        loop {
            let body = self.build_body(request);
            match send_with_retry(|| self.request_builder(&body), cancel) {
                Ok(resp) => return read_stream(resp, cancel, on_event),
                Err(AssistantError::Api {
                    status: 400,
                    ref message,
                    ..
                }) if self.use_fallbacks && message.to_ascii_lowercase().contains("fallback") => {
                    // The selected model has no server-side fallback; ask again without it.
                    self.use_fallbacks = false;
                }
                Err(AssistantError::Api {
                    status: 400,
                    message,
                    ..
                }) if is_thinking_binding_error(&message) => {
                    return Err(AssistantError::InvalidThinkingHistory(message));
                }
                Err(e) => return Err(e),
            }
        }
    }
}

fn is_first_party(base_url: Option<&str>) -> bool {
    let Some(base) = base_url.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let host = base
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(base)
        .split(['/', ':'])
        .next()
        .unwrap_or("");
    host.eq_ignore_ascii_case("api.anthropic.com")
}

fn is_thinking_binding_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("thinking") && (lower.contains("signature") || lower.contains("bound to"))
}

/// Converts a neutral message into a Messages API `messages[]` entry.
fn message_to_wire(msg: &ChatMessage) -> Option<Value> {
    match msg.role {
        Role::Assistant => {
            if let Some(native) = &msg.native
                && native.provider == PROVIDER
                && native.blocks.as_array().is_some_and(|b| !b.is_empty())
            {
                return Some(json!({ "role": "assistant", "content": native.blocks }));
            }
            let mut blocks = Vec::new();
            for part in &msg.parts {
                match part {
                    ContentPart::Text { text } if !text.trim().is_empty() => {
                        blocks.push(json!({ "type": "text", "text": text }));
                    }
                    ContentPart::ToolCall {
                        id,
                        name,
                        arguments,
                        invalid_json,
                    } => {
                        let input = match invalid_json {
                            Some(raw) => json!({ INVALID_JSON_KEY: raw }),
                            None if arguments.is_object() => arguments.clone(),
                            None => json!({}),
                        };
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": id,
                            "name": name,
                            "input": input,
                        }));
                    }
                    _ => {}
                }
            }
            (!blocks.is_empty()).then(|| json!({ "role": "assistant", "content": blocks }))
        }
        Role::User => {
            // Tool results must lead the message, ahead of any text.
            let mut blocks = Vec::new();
            for part in &msg.parts {
                if let ContentPart::ToolResult {
                    call_id,
                    content,
                    is_error,
                    ..
                } = part
                {
                    let mut block = json!({
                        "type": "tool_result",
                        "tool_use_id": call_id,
                        "content": if content.is_empty() { "(no output)" } else { content.as_str() },
                    });
                    if *is_error {
                        block["is_error"] = json!(true);
                    }
                    blocks.push(block);
                }
            }
            for part in &msg.parts {
                if let ContentPart::Text { text } = part
                    && !text.trim().is_empty()
                {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
            }
            (!blocks.is_empty()).then(|| json!({ "role": "user", "content": blocks }))
        }
    }
}

/// One content block being assembled from stream events.
struct StreamBlock {
    value: Value,
    partial_json: String,
    invalid_json: Option<String>,
    finished: bool,
}

impl StreamBlock {
    fn kind(&self) -> &str {
        self.value.get("type").and_then(Value::as_str).unwrap_or("")
    }

    fn append_str(&mut self, field: &str, fragment: &str) {
        match self.value.get_mut(field) {
            Some(Value::String(existing)) => existing.push_str(fragment),
            _ => {
                if let Some(obj) = self.value.as_object_mut() {
                    obj.insert(field.to_string(), Value::String(fragment.to_string()));
                }
            }
        }
    }

    /// Parses the accumulated tool arguments strictly; anything but a JSON object is kept as
    /// raw text so the model can be told its arguments were unusable.
    fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if self.kind() != "tool_use" {
            return;
        }
        let raw = std::mem::take(&mut self.partial_json);
        if raw.trim().is_empty() {
            if !self.value.get("input").is_some_and(Value::is_object) {
                self.value["input"] = json!({});
            }
            return;
        }
        match serde_json::from_str::<Value>(&raw) {
            Ok(parsed @ Value::Object(_)) => self.value["input"] = parsed,
            _ => {
                self.value["input"] = json!({ INVALID_JSON_KEY: raw });
                self.invalid_json = Some(raw);
            }
        }
    }
}

fn read_stream(
    resp: Response,
    cancel: &AtomicBool,
    on_event: &mut dyn FnMut(BackendEvent<'_>),
) -> Result<TurnOutput, AssistantError> {
    let mut reader = SseReader::new(BufReader::new(resp));
    let mut blocks: BTreeMap<u64, StreamBlock> = BTreeMap::new();
    let mut stop_reason: Option<String> = None;
    let mut refusal_category: Option<String> = None;
    let mut usage = Usage::default();
    let mut model: Option<String> = None;
    let mut completed = false;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(AssistantError::Cancelled);
        }
        let event = reader
            .next_event()
            .map_err(|e| AssistantError::Transport(format!("reading response stream: {e}")))?;
        let Some(event) = event else {
            break;
        };
        let Ok(data) = serde_json::from_str::<Value>(&event.data) else {
            continue;
        };
        let kind = data
            .get("type")
            .and_then(Value::as_str)
            .or(event.event.as_deref())
            .unwrap_or("");

        match kind {
            "message_start" => {
                let message = &data["message"];
                model = message
                    .get("model")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let u = &message["usage"];
                usage.input_tokens = [
                    "input_tokens",
                    "cache_creation_input_tokens",
                    "cache_read_input_tokens",
                ]
                .iter()
                .filter_map(|key| u.get(*key).and_then(Value::as_u64))
                .sum();
            }
            "content_block_start" => {
                let index = data.get("index").and_then(Value::as_u64).unwrap_or(0);
                let block = StreamBlock {
                    value: data.get("content_block").cloned().unwrap_or(Value::Null),
                    partial_json: String::new(),
                    invalid_json: None,
                    finished: false,
                };
                if matches!(block.kind(), "thinking" | "redacted_thinking") {
                    on_event(BackendEvent::Thinking);
                }
                blocks.insert(index, block);
            }
            "content_block_delta" => {
                let index = data.get("index").and_then(Value::as_u64).unwrap_or(0);
                let Some(block) = blocks.get_mut(&index) else {
                    continue;
                };
                let delta = &data["delta"];
                match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text_delta" => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            block.append_str("text", text);
                            on_event(BackendEvent::TextDelta(text));
                        }
                    }
                    "input_json_delta" => {
                        if let Some(part) = delta.get("partial_json").and_then(Value::as_str) {
                            block.partial_json.push_str(part);
                        }
                    }
                    "thinking_delta" => {
                        if let Some(text) = delta.get("thinking").and_then(Value::as_str) {
                            block.append_str("thinking", text);
                        }
                    }
                    "signature_delta" => {
                        if let Some(sig) = delta.get("signature").and_then(Value::as_str) {
                            block.value["signature"] = json!(sig);
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let index = data.get("index").and_then(Value::as_u64).unwrap_or(0);
                if let Some(block) = blocks.get_mut(&index) {
                    block.finish();
                }
            }
            "message_delta" => {
                let delta = &data["delta"];
                if let Some(reason) = delta.get("stop_reason").and_then(Value::as_str) {
                    stop_reason = Some(reason.to_string());
                }
                if let Some(category) = delta
                    .get("stop_details")
                    .and_then(|d| d.get("category"))
                    .and_then(Value::as_str)
                {
                    refusal_category = Some(category.to_string());
                }
                if let Some(out) = data
                    .get("usage")
                    .and_then(|u| u.get("output_tokens"))
                    .and_then(Value::as_u64)
                {
                    usage.output_tokens = out;
                }
            }
            "message_stop" => {
                completed = true;
                break;
            }
            "error" => {
                let (kind, message) = error_fields(&data);
                let status = match kind.as_deref() {
                    Some("overloaded_error") => 529,
                    Some("rate_limit_error") => 429,
                    _ => 500,
                };
                return Err(match message {
                    Some(message) => AssistantError::Api {
                        status,
                        kind,
                        message,
                    },
                    None => api_error(status, &event.data),
                });
            }
            _ => {}
        }
    }

    if !completed && stop_reason.is_none() {
        return Err(AssistantError::Protocol(
            "the response stream ended before the answer completed".to_string(),
        ));
    }

    let mut ordered: Vec<StreamBlock> = blocks.into_values().collect();
    for block in &mut ordered {
        block.finish();
    }

    // After a server-side fallback, reasoning and tool calls from the declined attempt (before
    // the last `fallback` block) must not be replayed or executed; its text stays.
    let boundary = ordered.iter().rposition(|b| b.kind() == "fallback");
    let mut native = Vec::new();
    let mut parts: Vec<ContentPart> = Vec::new();
    for (idx, block) in ordered.into_iter().enumerate() {
        let before_boundary = boundary.is_some_and(|b| idx < b);
        let kind = block.kind().to_string();
        if before_boundary && !matches!(kind.as_str(), "text" | "fallback") {
            continue;
        }
        match kind.as_str() {
            "text" => {
                let text = block
                    .value
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if text.is_empty() {
                    continue;
                }
                match parts.last_mut() {
                    Some(ContentPart::Text { text: existing }) => existing.push_str(&text),
                    _ => parts.push(ContentPart::Text { text }),
                }
            }
            "tool_use" => {
                let field = |name: &str| {
                    block
                        .value
                        .get(name)
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                };
                parts.push(ContentPart::ToolCall {
                    id: field("id"),
                    name: field("name"),
                    arguments: block
                        .value
                        .get("input")
                        .cloned()
                        .unwrap_or_else(|| Value::Object(Map::new())),
                    invalid_json: block.invalid_json.clone(),
                });
            }
            _ => {}
        }
        native.push(block.value);
    }

    let has_tool_calls = parts
        .iter()
        .any(|p| matches!(p, ContentPart::ToolCall { .. }));
    let stop_reason = match stop_reason.as_deref() {
        Some("tool_use") if has_tool_calls => StopReason::ToolUse,
        Some("end_turn" | "stop_sequence" | "tool_use") | None => StopReason::EndTurn,
        Some("max_tokens" | "model_context_window_exceeded") => StopReason::MaxTokens,
        Some("refusal") => StopReason::Refusal,
        Some(other) => StopReason::Other(other.to_string()),
    };

    Ok(TurnOutput {
        message: ChatMessage {
            role: Role::Assistant,
            parts,
            native: Some(NativeContent {
                provider: PROVIDER,
                blocks: Value::Array(native),
            }),
        },
        stop_reason,
        usage,
        model,
        refusal_category,
    })
}

#[cfg(test)]
mod tests {
    use crate::assistant::testing::{MockReply, MockServer, sse_body};
    use crate::assistant::tools::ToolSpec;

    use super::*;

    fn backend(server: &MockServer, cfg: AnthropicAssistantConfig) -> AnthropicBackend {
        let cfg = AnthropicAssistantConfig {
            base_url: Some(server.url()),
            ..cfg
        };
        AnthropicBackend::new(&cfg, Some("test-key".into())).unwrap()
    }

    fn tool() -> ToolSpec {
        ToolSpec {
            name: "get_file_diff",
            description: "Reads a diff.",
            input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        }
    }

    fn run(
        backend: &mut AnthropicBackend,
        messages: &[ChatMessage],
    ) -> (Result<TurnOutput, AssistantError>, String, usize) {
        let tools = [tool()];
        let request = TurnRequest {
            system: "You review code.",
            messages,
            tools: &tools,
        };
        let mut text = String::new();
        let mut thinking = 0;
        let cancel = AtomicBool::new(false);
        let result = backend.stream_turn(&request, &cancel, &mut |event| match event {
            BackendEvent::TextDelta(t) => text.push_str(t),
            BackendEvent::Thinking => thinking += 1,
        });
        (result, text, thinking)
    }

    fn tool_use_stream() -> String {
        sse_body(&[
            json!({"type":"message_start","message":{"model":"claude-opus-5-5","usage":{"input_tokens":20,"cache_read_input_tokens":5}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig-abc"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"ping"}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Let me "}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"look."}}),
            json!({"type":"content_block_stop","index":1}),
            json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_1","name":"get_file_diff","input":{}}}),
            json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"path\": \"src/"}}),
            json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"lib.rs\"}"}}),
            json!({"type":"content_block_stop","index":2}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":42}}),
            json!({"type":"message_stop"}),
        ])
    }

    #[test]
    fn streams_text_and_tool_calls_and_replays_native_blocks_verbatim() {
        let server = MockServer::start(vec![
            MockReply::sse(tool_use_stream()),
            MockReply::sse(sse_body(&[
                json!({"type":"message_start","message":{"model":"claude-opus-5-5","usage":{"input_tokens":30}}}),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Looks fine."}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":7}}),
                json!({"type":"message_stop"}),
            ])),
        ]);
        let mut backend = backend(&server, AnthropicAssistantConfig::default());
        assert_eq!(backend.label(), "Anthropic · claude-opus-5-5");

        let mut history = vec![ChatMessage::user_text("Review src/lib.rs")];
        let (first, text, thinking) = run(&mut backend, &history);
        let first = first.unwrap();
        assert_eq!(text, "Let me look.");
        assert_eq!(thinking, 1);
        assert_eq!(first.stop_reason, StopReason::ToolUse);
        assert_eq!(first.usage.input_tokens, 25);
        assert_eq!(first.usage.output_tokens, 42);
        assert_eq!(first.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(
            first.message.parts,
            vec![
                ContentPart::Text {
                    text: "Let me look.".into()
                },
                ContentPart::ToolCall {
                    id: "toolu_1".into(),
                    name: "get_file_diff".into(),
                    arguments: json!({"path": "src/lib.rs"}),
                    invalid_json: None,
                },
            ]
        );

        history.push(first.message);
        history.push(ChatMessage::tool_results(vec![ContentPart::ToolResult {
            call_id: "toolu_1".into(),
            name: "get_file_diff".into(),
            content: "@@ -1 +1 @@".into(),
            is_error: false,
        }]));
        let (second, text, _) = run(&mut backend, &history);
        assert_eq!(second.unwrap().stop_reason, StopReason::EndTurn);
        assert_eq!(text, "Looks fine.");

        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        let first_req = &requests[0];
        assert_eq!(first_req.path, "/v1/messages");
        assert_eq!(first_req.header("x-api-key"), Some("test-key"));
        assert_eq!(first_req.header("anthropic-version"), Some(API_VERSION));
        // A custom base URL is treated as a gateway: no beta header or first-party-only fields.
        assert_eq!(first_req.header("anthropic-beta"), None);
        let body = first_req.json();
        assert_eq!(body["model"], "claude-opus-5-5");
        assert_eq!(body["stream"], true);
        assert_eq!(body["system"], "You review code.");
        assert_eq!(body["output_config"]["effort"], "high");
        assert!(body.get("fallbacks").is_none());
        assert!(body.get("cache_control").is_none());
        assert!(body.get("thinking").is_none());
        assert!(body["tools"][0].get("eager_input_streaming").is_none());
        assert_eq!(body["tools"][0]["name"], "get_file_diff");

        // The second request replays the assistant turn exactly as received, signature included.
        let replay = requests[1].json();
        let assistant = &replay["messages"][1];
        assert_eq!(assistant["role"], "assistant");
        assert_eq!(assistant["content"][0]["type"], "thinking");
        assert_eq!(assistant["content"][0]["signature"], "sig-abc");
        assert_eq!(assistant["content"][2]["input"]["path"], "src/lib.rs");
        let result = &replay["messages"][2]["content"][0];
        assert_eq!(result["type"], "tool_result");
        assert_eq!(result["tool_use_id"], "toolu_1");
        assert!(result.get("is_error").is_none());
    }

    #[test]
    fn first_party_requests_opt_into_fallbacks_and_drop_them_when_rejected() {
        let server = MockServer::start(vec![
            MockReply::json(
                400,
                json!({"type":"error","error":{"type":"invalid_request_error","message":"fallbacks: not supported for this model"}}),
            ),
            MockReply::sse(sse_body(&[
                json!({"type":"message_start","message":{"model":"claude-haiku-4-5","usage":{"input_tokens":3}}}),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
                json!({"type":"message_stop"}),
            ])),
        ]);
        let mut backend = backend(&server, AnthropicAssistantConfig::default());
        // Simulate the first-party endpoint while still talking to the mock server.
        backend.first_party = true;
        backend.use_fallbacks = true;

        let (out, text, _) = run(&mut backend, &[ChatMessage::user_text("hi")]);
        assert_eq!(out.unwrap().stop_reason, StopReason::EndTurn);
        assert_eq!(text, "ok");
        assert!(!backend.use_fallbacks);

        let requests = server.requests();
        assert_eq!(requests[0].header("anthropic-beta"), Some(FALLBACK_BETA));
        let first = requests[0].json();
        assert_eq!(first["fallbacks"], "default");
        assert_eq!(first["cache_control"]["type"], "ephemeral");
        assert_eq!(first["tools"][0]["eager_input_streaming"], true);
        assert_eq!(requests[1].header("anthropic-beta"), None);
        assert!(requests[1].json().get("fallbacks").is_none());
    }

    #[test]
    fn fallback_boundary_drops_declined_reasoning_and_tool_calls() {
        let server = MockServer::start(vec![MockReply::sse(sse_body(&[
            json!({"type":"message_start","message":{"model":"claude-opus-4-8","usage":{"input_tokens":3}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":"old"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":"Partial. "}}),
            json!({"type":"content_block_stop","index":1}),
            json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_old","name":"get_file_diff","input":{}}}),
            json!({"type":"content_block_stop","index":2}),
            json!({"type":"content_block_start","index":3,"content_block":{"type":"fallback","from":{"model":"claude-opus-5-5"},"to":{"model":"claude-opus-4-8"}}}),
            json!({"type":"content_block_stop","index":3}),
            json!({"type":"content_block_start","index":4,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":4,"delta":{"type":"text_delta","text":"Continued."}}),
            json!({"type":"content_block_stop","index":4}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":9}}),
            json!({"type":"message_stop"}),
        ]))]);
        let mut backend = backend(&server, AnthropicAssistantConfig::default());
        let (out, _, _) = run(&mut backend, &[ChatMessage::user_text("hi")]);
        let out = out.unwrap();
        assert_eq!(out.stop_reason, StopReason::EndTurn);
        assert!(!out.message.has_tool_calls());
        assert_eq!(out.message.text(), "Partial. Continued.");

        let native = out.message.native.unwrap().blocks;
        let kinds: Vec<&str> = native
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["type"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, vec!["text", "fallback", "text"]);
    }

    #[test]
    fn invalid_tool_arguments_refusals_and_errors_are_reported() {
        let server = MockServer::start(vec![
            MockReply::sse(sse_body(&[
                json!({"type":"message_start","message":{"model":"m","usage":{"input_tokens":1}}}),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_9","name":"get_file_diff","input":{}}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\": \"src"}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":5}}),
                json!({"type":"message_stop"}),
            ])),
            MockReply::sse(sse_body(&[
                json!({"type":"message_start","message":{"model":"m","usage":{"input_tokens":1}}}),
                json!({"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"type":"refusal","category":"cyber"}},"usage":{"output_tokens":0}}),
                json!({"type":"message_stop"}),
            ])),
            MockReply::sse(sse_body(&[
                json!({"type":"message_start","message":{"model":"m","usage":{"input_tokens":1}}}),
                json!({"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}),
            ])),
            MockReply::json(
                400,
                json!({"type":"error","error":{"type":"invalid_request_error","message":"messages.1.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation."}}),
            ),
            MockReply::json(
                401,
                json!({"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}),
            ),
        ]);
        let mut backend = backend(&server, AnthropicAssistantConfig::default());
        let history = [ChatMessage::user_text("hi")];

        let truncated = run(&mut backend, &history).0.unwrap();
        assert_eq!(truncated.stop_reason, StopReason::MaxTokens);
        match &truncated.message.parts[0] {
            ContentPart::ToolCall {
                invalid_json: Some(raw),
                ..
            } => assert_eq!(raw, "{\"path\": \"src"),
            other => panic!("expected invalid tool call, got {other:?}"),
        }

        let refusal = run(&mut backend, &history).0.unwrap();
        assert_eq!(refusal.stop_reason, StopReason::Refusal);
        assert_eq!(refusal.refusal_category.as_deref(), Some("cyber"));
        assert!(refusal.message.parts.is_empty());

        assert_eq!(
            run(&mut backend, &history).0.unwrap_err(),
            AssistantError::Api {
                status: 529,
                kind: Some("overloaded_error".into()),
                message: "Overloaded".into()
            }
        );
        assert!(matches!(
            run(&mut backend, &history).0.unwrap_err(),
            AssistantError::InvalidThinkingHistory(_)
        ));
        let auth = run(&mut backend, &history).0.unwrap_err();
        assert_eq!(
            auth.to_string(),
            "API error 401 (authentication_error): invalid x-api-key"
        );
    }

    #[test]
    fn neutral_history_from_other_backends_maps_to_anthropic_blocks() {
        let assistant = ChatMessage::assistant(vec![
            ContentPart::Text { text: " ".into() },
            ContentPart::ToolCall {
                id: "call_1".into(),
                name: "get_hunk".into(),
                arguments: json!("not an object"),
                invalid_json: Some("{oops".into()),
            },
        ]);
        let wire = message_to_wire(&assistant).unwrap();
        assert_eq!(wire["content"].as_array().unwrap().len(), 1);
        assert_eq!(wire["content"][0]["input"][INVALID_JSON_KEY], "{oops");

        let user = ChatMessage {
            role: Role::User,
            parts: vec![
                ContentPart::Text {
                    text: "and also".into(),
                },
                ContentPart::ToolResult {
                    call_id: "call_1".into(),
                    name: "get_hunk".into(),
                    content: String::new(),
                    is_error: true,
                },
            ],
            native: None,
        };
        let wire = message_to_wire(&user).unwrap();
        assert_eq!(wire["content"][0]["type"], "tool_result");
        assert_eq!(wire["content"][0]["content"], "(no output)");
        assert_eq!(wire["content"][0]["is_error"], true);
        assert_eq!(wire["content"][1]["text"], "and also");

        assert!(message_to_wire(&ChatMessage::assistant(Vec::new())).is_none());
        assert!(is_first_party(None));
        assert!(is_first_party(Some("https://api.anthropic.com/")));
        assert!(!is_first_party(Some("http://localhost:4000")));
    }

    #[test]
    fn missing_api_key_for_first_party_endpoint_is_a_config_error() {
        let cfg = AnthropicAssistantConfig {
            api_key_env: Some("GLINTDIFF_TEST_UNSET_ANTHROPIC_KEY".into()),
            ..AnthropicAssistantConfig::default()
        };
        let err = AnthropicBackend::from_config(&cfg).err().unwrap();
        assert!(matches!(err, AssistantError::Config(_)));
        assert!(
            err.to_string()
                .contains("GLINTDIFF_TEST_UNSET_ANTHROPIC_KEY")
        );

        let blank = AnthropicAssistantConfig {
            model: "  ".into(),
            ..AnthropicAssistantConfig::default()
        };
        assert!(AnthropicBackend::new(&blank, Some("k".into())).is_err());
    }
}
