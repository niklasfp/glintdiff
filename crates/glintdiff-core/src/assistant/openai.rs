//! OpenAI-compatible backend built on the `async-openai` SDK.
//!
//! Supports `POST {base_url}/chat/completions` and `POST {base_url}/responses` with SSE
//! streaming and function tools, so it works with OpenAI, Azure OpenAI, OpenRouter, LiteLLM,
//! Ollama, vLLM, and LM Studio through a configurable base URL.

use std::collections::BTreeMap;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_openai::Client;
use async_openai::config::OpenAIConfig;
use async_openai::error::OpenAIError;
use async_openai::types::chat::{
    CreateChatCompletionRequest, CreateChatCompletionStreamResponse, FinishReason,
};
use async_openai::types::responses::{CreateResponse, OutputItem, ResponseStreamEvent};
use futures_util::StreamExt;
use reqwest::header::HeaderName;
use serde_json::{Value, json};
use tokio::runtime::Runtime;

use crate::config::{
    DEFAULT_OPENAI_API_KEY_ENV, DEFAULT_OPENAI_BASE_URL, OpenAiApi, OpenAiAssistantConfig,
    expand_env_placeholders, resolve_secret_spec,
};

use super::anthropic::INVALID_JSON_KEY;
use super::backend::{AssistantBackend, BackendEvent, TurnRequest, error_fields, preview};
use super::message::{
    AssistantError, ChatMessage, ContentPart, Role, StopReason, TurnOutput, Usage,
};

/// Streaming client for OpenAI-compatible APIs.
pub struct OpenAiBackend {
    client: Client<OpenAIConfig>,
    runtime: Runtime,
    model: String,
    api: OpenAiApi,
    max_output_tokens: Option<u32>,
}

impl OpenAiBackend {
    /// Builds the backend from `[assistant.openai]`, resolving the API key from the configured
    /// secret spec (or `OPENAI_API_KEY`).
    pub fn from_config(cfg: &OpenAiAssistantConfig) -> Result<Self, AssistantError> {
        let spec = cfg
            .api_key_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_OPENAI_API_KEY_ENV);
        let api_key = resolve_secret_spec(spec);
        let custom_base = cfg
            .base_url
            .as_deref()
            .is_some_and(|url| !url.trim().is_empty());
        if api_key.is_none() && !custom_base {
            return Err(AssistantError::Config(format!(
                "No OpenAI API key found in `{spec}`. Export that environment variable, or set \
                 the assistant's API key setting to an env var name or `keychain:<service>`."
            )));
        }
        Self::new(cfg, api_key)
    }

    /// Builds the backend with an already-resolved API key (local servers need none).
    pub fn new(
        cfg: &OpenAiAssistantConfig,
        api_key: Option<String>,
    ) -> Result<Self, AssistantError> {
        let model = cfg.model.trim();
        if model.is_empty() {
            return Err(AssistantError::Config(
                "Enter a model name for the OpenAI-compatible backend.".to_string(),
            ));
        }
        install_tls_provider();

        let base = cfg
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_OPENAI_BASE_URL)
            .trim_end_matches('/');
        let mut config = OpenAIConfig::new()
            .with_api_base(base)
            .with_api_key(api_key.unwrap_or_default());
        for (name, value) in &cfg.headers {
            let invalid =
                |e: String| AssistantError::Config(format!("invalid request header '{name}': {e}"));
            let header = HeaderName::from_bytes(name.trim().as_bytes())
                .map_err(|e| invalid(e.to_string()))?;
            config = config
                .with_header(header, expand_env_placeholders(value))
                .map_err(|e| invalid(e.to_string()))?;
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| AssistantError::Transport(format!("start async runtime: {e}")))?;

        Ok(Self {
            client: Client::with_config(config),
            runtime,
            model: model.to_string(),
            api: cfg.api,
            max_output_tokens: cfg.max_output_tokens,
        })
    }

    async fn chat_turn(
        &self,
        request: &TurnRequest<'_>,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(BackendEvent<'_>),
    ) -> Result<TurnOutput, AssistantError> {
        let body = chat_request_body(&self.model, self.max_output_tokens, request);
        let typed: CreateChatCompletionRequest = serde_json::from_value(body)
            .map_err(|e| AssistantError::Protocol(format!("build chat request: {e}")))?;
        let chat = self.client.chat();
        let mut stream = tokio::select! {
            biased;
            () = cancelled(cancel) => return Err(AssistantError::Cancelled),
            result = chat.create_stream(typed) => result.map_err(map_sdk_error)?,
        };

        let mut acc = ChatAccumulator::default();
        loop {
            let item = tokio::select! {
                biased;
                () = cancelled(cancel) => return Err(AssistantError::Cancelled),
                item = stream.next() => item,
            };
            match item {
                None => break,
                Some(Ok(chunk)) => acc.apply(chunk, on_event),
                // Compatible servers sometimes emit frames outside the OpenAI schema; only
                // error payloads matter, anything else is skipped.
                Some(Err(OpenAIError::JSONDeserialize(_, content))) => {
                    if let Some(err) = embedded_error(&content) {
                        return Err(err);
                    }
                }
                Some(Err(e)) => return Err(map_sdk_error(e)),
            }
        }
        acc.finish()
    }

    async fn responses_turn(
        &self,
        request: &TurnRequest<'_>,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(BackendEvent<'_>),
    ) -> Result<TurnOutput, AssistantError> {
        let body = responses_request_body(&self.model, self.max_output_tokens, request);
        let typed: CreateResponse = serde_json::from_value(body)
            .map_err(|e| AssistantError::Protocol(format!("build responses request: {e}")))?;
        let responses = self.client.responses();
        let mut stream = tokio::select! {
            biased;
            () = cancelled(cancel) => return Err(AssistantError::Cancelled),
            result = responses.create_stream(typed) => result.map_err(map_sdk_error)?,
        };

        let mut acc = ResponsesAccumulator::default();
        loop {
            let item = tokio::select! {
                biased;
                () = cancelled(cancel) => return Err(AssistantError::Cancelled),
                item = stream.next() => item,
            };
            match item {
                None => break,
                Some(Ok(event)) => acc.apply(event, on_event)?,
                // Event types newer than the SDK's schema: read the few fields that matter.
                Some(Err(OpenAIError::JSONDeserialize(_, content))) => acc.apply_raw(&content)?,
                Some(Err(e)) => return Err(map_sdk_error(e)),
            }
        }
        acc.finish()
    }
}

impl AssistantBackend for OpenAiBackend {
    fn label(&self) -> String {
        format!("OpenAI-compatible · {}", self.model)
    }

    fn stream_turn(
        &mut self,
        request: &TurnRequest<'_>,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(BackendEvent<'_>),
    ) -> Result<TurnOutput, AssistantError> {
        let this = &*self;
        this.runtime.block_on(async {
            match this.api {
                OpenAiApi::ChatCompletions => this.chat_turn(request, cancel, on_event).await,
                OpenAiApi::Responses => this.responses_turn(request, cancel, on_event).await,
            }
        })
    }
}

/// The SDK's HTTP stack is built without a bundled TLS crypto backend; register the `ring`
/// provider the rest of the application already links.
fn install_tls_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        // An error only means another provider was installed first, which is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Resolves once the reviewer cancels the request.
async fn cancelled(cancel: &AtomicBool) {
    while !cancel.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn map_sdk_error(err: OpenAIError) -> AssistantError {
    match err {
        OpenAIError::ApiError(resp) => AssistantError::Api {
            status: resp.status_code.as_u16(),
            kind: resp.api_error.r#type.or(resp.api_error.code),
            message: resp.api_error.message,
        },
        OpenAIError::Reqwest(e) => AssistantError::Transport(e.without_url().to_string()),
        OpenAIError::JSONDeserialize(e, content) => embedded_error(&content).unwrap_or_else(|| {
            AssistantError::Protocol(format!("{e}: {}", preview(content.trim(), 200)))
        }),
        OpenAIError::StreamError(e) => AssistantError::Transport(e.to_string()),
        other => AssistantError::Protocol(other.to_string()),
    }
}

/// Recognizes an error object delivered in place of a regular payload.
fn embedded_error(content: &str) -> Option<AssistantError> {
    let value: Value = serde_json::from_str(content).ok()?;
    let is_error = value.get("error").is_some_and(|e| !e.is_null())
        || value.get("type").and_then(Value::as_str) == Some("error");
    if !is_error {
        return None;
    }
    let (kind, message) = error_fields(&value);
    Some(AssistantError::Api {
        status: 500,
        kind,
        message: message.unwrap_or_else(|| preview(content.trim(), 200)),
    })
}

fn joined_text(msg: &ChatMessage) -> String {
    msg.text()
}

fn arguments_string(arguments: &Value, invalid_json: &Option<String>) -> String {
    match invalid_json {
        Some(raw) => raw.clone(),
        None if arguments.is_object() => arguments.to_string(),
        None => "{}".to_string(),
    }
}

fn tool_output(content: &str) -> &str {
    if content.is_empty() {
        "(no output)"
    } else {
        content
    }
}

fn chat_request_body(model: &str, max_tokens: Option<u32>, request: &TurnRequest<'_>) -> Value {
    let mut messages = vec![json!({ "role": "system", "content": request.system })];
    for msg in request.messages {
        match msg.role {
            Role::User => {
                for part in &msg.parts {
                    if let ContentPart::ToolResult {
                        call_id, content, ..
                    } = part
                    {
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": call_id,
                            "content": tool_output(content),
                        }));
                    }
                }
                let text = joined_text(msg);
                if !text.trim().is_empty() {
                    messages.push(json!({ "role": "user", "content": text }));
                }
            }
            Role::Assistant => {
                let text = joined_text(msg);
                let tool_calls: Vec<Value> = msg
                    .parts
                    .iter()
                    .filter_map(|part| match part {
                        ContentPart::ToolCall {
                            id,
                            name,
                            arguments,
                            invalid_json,
                        } => Some(json!({
                            "id": id,
                            "type": "function",
                            "function": {
                                "name": name,
                                "arguments": arguments_string(arguments, invalid_json),
                            },
                        })),
                        _ => None,
                    })
                    .collect();
                if text.trim().is_empty() && tool_calls.is_empty() {
                    continue;
                }
                let mut entry = json!({ "role": "assistant" });
                if !text.trim().is_empty() {
                    entry["content"] = json!(text);
                }
                if !tool_calls.is_empty() {
                    entry["tool_calls"] = Value::Array(tool_calls);
                }
                messages.push(entry);
            }
        }
    }

    let mut body = json!({ "model": model, "messages": messages });
    if !request.tools.is_empty() {
        body["tools"] = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.input_schema,
                    },
                })
            })
            .collect();
    }
    if let Some(max) = max_tokens {
        body["max_completion_tokens"] = json!(max);
    }
    body
}

fn responses_request_body(
    model: &str,
    max_tokens: Option<u32>,
    request: &TurnRequest<'_>,
) -> Value {
    let mut input = Vec::new();
    for msg in request.messages {
        match msg.role {
            Role::User => {
                for part in &msg.parts {
                    if let ContentPart::ToolResult {
                        call_id, content, ..
                    } = part
                    {
                        input.push(json!({
                            "type": "function_call_output",
                            "call_id": call_id,
                            "output": tool_output(content),
                        }));
                    }
                }
                let text = joined_text(msg);
                if !text.trim().is_empty() {
                    input.push(json!({ "type": "message", "role": "user", "content": text }));
                }
            }
            Role::Assistant => {
                let text = joined_text(msg);
                if !text.trim().is_empty() {
                    input.push(json!({ "type": "message", "role": "assistant", "content": text }));
                }
                for part in &msg.parts {
                    if let ContentPart::ToolCall {
                        id,
                        name,
                        arguments,
                        invalid_json,
                    } = part
                    {
                        input.push(json!({
                            "type": "function_call",
                            "call_id": id,
                            "name": name,
                            "arguments": arguments_string(arguments, invalid_json),
                        }));
                    }
                }
            }
        }
    }

    let mut body = json!({
        "model": model,
        "instructions": request.system,
        "input": input,
        // The conversation is replayed on every request, so nothing needs to be kept server-side.
        "store": false,
    });
    if !request.tools.is_empty() {
        body["tools"] = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.input_schema,
                    "strict": false,
                })
            })
            .collect();
    }
    if let Some(max) = max_tokens {
        body["max_output_tokens"] = json!(max);
    }
    body
}

/// Turns accumulated raw argument text into a tool-call part, flagging anything that is not a
/// JSON object so the model can be told its arguments were unusable.
fn tool_call_part(id: String, name: String, raw_arguments: &str) -> ContentPart {
    let raw = raw_arguments.trim();
    if raw.is_empty() {
        return ContentPart::ToolCall {
            id,
            name,
            arguments: json!({}),
            invalid_json: None,
        };
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(parsed @ Value::Object(_)) => ContentPart::ToolCall {
            id,
            name,
            arguments: parsed,
            invalid_json: None,
        },
        _ => ContentPart::ToolCall {
            id,
            name,
            arguments: json!({ INVALID_JSON_KEY: raw }),
            invalid_json: Some(raw.to_string()),
        },
    }
}

fn assemble(
    text: String,
    calls: Vec<ContentPart>,
    stop_reason: StopReason,
    usage: Usage,
    model: Option<String>,
) -> TurnOutput {
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(ContentPart::Text { text });
    }
    parts.extend(calls);
    TurnOutput {
        message: ChatMessage::assistant(parts),
        stop_reason,
        usage,
        model: model.filter(|m| !m.is_empty()),
        refusal_category: None,
    }
}

#[derive(Default)]
struct PendingCall {
    id: String,
    name: String,
    arguments: String,
}

/// Collects a Chat Completions stream into one response.
#[derive(Default)]
struct ChatAccumulator {
    text: String,
    calls: BTreeMap<u32, PendingCall>,
    finish: Option<FinishReason>,
    usage: Usage,
    model: Option<String>,
    saw_chunk: bool,
}

impl ChatAccumulator {
    fn apply(
        &mut self,
        chunk: CreateChatCompletionStreamResponse,
        on_event: &mut dyn FnMut(BackendEvent<'_>),
    ) {
        self.saw_chunk = true;
        if !chunk.model.is_empty() {
            self.model = Some(chunk.model);
        }
        if let Some(usage) = chunk.usage {
            self.usage = Usage {
                input_tokens: u64::from(usage.prompt_tokens),
                output_tokens: u64::from(usage.completion_tokens),
            };
        }
        for choice in chunk.choices {
            let delta = choice.delta;
            for fragment in [delta.content, delta.refusal].into_iter().flatten() {
                if !fragment.is_empty() {
                    on_event(BackendEvent::TextDelta(&fragment));
                    self.text.push_str(&fragment);
                }
            }
            for call in delta.tool_calls.into_iter().flatten() {
                let pending = self.calls.entry(call.index).or_default();
                if let Some(id) = call.id.filter(|id| !id.is_empty()) {
                    pending.id = id;
                }
                if let Some(function) = call.function {
                    if let Some(name) = function.name {
                        pending.name.push_str(&name);
                    }
                    if let Some(arguments) = function.arguments {
                        pending.arguments.push_str(&arguments);
                    }
                }
            }
            if let Some(reason) = choice.finish_reason {
                self.finish = Some(reason);
            }
        }
    }

    fn finish(self) -> Result<TurnOutput, AssistantError> {
        if !self.saw_chunk {
            return Err(AssistantError::Protocol(
                "the response stream ended without any content".to_string(),
            ));
        }
        let calls: Vec<ContentPart> = self
            .calls
            .into_iter()
            .filter(|(_, call)| !call.name.is_empty())
            .map(|(index, call)| {
                let id = if call.id.is_empty() {
                    format!("call_{index}")
                } else {
                    call.id
                };
                tool_call_part(id, call.name, &call.arguments)
            })
            .collect();
        let stop_reason = match self.finish {
            Some(FinishReason::Length) => StopReason::MaxTokens,
            Some(FinishReason::ContentFilter) => StopReason::Refusal,
            _ if !calls.is_empty() => StopReason::ToolUse,
            _ => StopReason::EndTurn,
        };
        Ok(assemble(
            self.text,
            calls,
            stop_reason,
            self.usage,
            self.model,
        ))
    }
}

/// Collects a Responses API stream into one response.
#[derive(Default)]
struct ResponsesAccumulator {
    text: String,
    calls: Vec<ContentPart>,
    usage: Usage,
    model: Option<String>,
    incomplete_reason: Option<String>,
    saw_event: bool,
}

impl ResponsesAccumulator {
    fn apply(
        &mut self,
        event: ResponseStreamEvent,
        on_event: &mut dyn FnMut(BackendEvent<'_>),
    ) -> Result<(), AssistantError> {
        self.saw_event = true;
        match event {
            ResponseStreamEvent::ResponseOutputTextDelta(delta) => {
                on_event(BackendEvent::TextDelta(&delta.delta));
                self.text.push_str(&delta.delta);
            }
            ResponseStreamEvent::ResponseRefusalDelta(delta) => {
                on_event(BackendEvent::TextDelta(&delta.delta));
                self.text.push_str(&delta.delta);
            }
            ResponseStreamEvent::ResponseOutputItemAdded(added) => {
                if matches!(added.item, OutputItem::Reasoning(_)) {
                    on_event(BackendEvent::Thinking);
                }
            }
            ResponseStreamEvent::ResponseOutputItemDone(done) => {
                if let OutputItem::FunctionCall(call) = done.item {
                    self.calls
                        .push(tool_call_part(call.call_id, call.name, &call.arguments));
                }
            }
            ResponseStreamEvent::ResponseCompleted(done) => {
                self.model = Some(done.response.model);
                if let Some(usage) = done.response.usage {
                    self.usage = Usage {
                        input_tokens: u64::from(usage.input_tokens),
                        output_tokens: u64::from(usage.output_tokens),
                    };
                }
            }
            ResponseStreamEvent::ResponseIncomplete(incomplete) => {
                self.incomplete_reason = Some(
                    incomplete
                        .response
                        .incomplete_details
                        .map(|d| d.reason)
                        .unwrap_or_default(),
                );
            }
            ResponseStreamEvent::ResponseFailed(failed) => {
                return Err(AssistantError::Api {
                    status: 500,
                    kind: None,
                    message: failed
                        .response
                        .error
                        .map(|e| e.message)
                        .unwrap_or_else(|| "the response failed".to_string()),
                });
            }
            ResponseStreamEvent::ResponseError(err) => {
                return Err(AssistantError::Api {
                    status: 500,
                    kind: err.code,
                    message: err.message,
                });
            }
            _ => {}
        }
        Ok(())
    }

    /// Handles a frame the SDK could not decode, reading only the fields this backend needs.
    fn apply_raw(&mut self, content: &str) -> Result<(), AssistantError> {
        if let Some(err) = embedded_error(content) {
            return Err(err);
        }
        let Ok(value) = serde_json::from_str::<Value>(content) else {
            return Ok(());
        };
        self.saw_event = true;
        let response = &value["response"];
        match value.get("type").and_then(Value::as_str).unwrap_or("") {
            "response.completed" => {
                if let Some(model) = response.get("model").and_then(Value::as_str) {
                    self.model = Some(model.to_string());
                }
                let tokens = |key: &str| {
                    response
                        .get("usage")
                        .and_then(|u| u.get(key))
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                };
                self.usage = Usage {
                    input_tokens: tokens("input_tokens"),
                    output_tokens: tokens("output_tokens"),
                };
            }
            "response.incomplete" => {
                self.incomplete_reason = Some(
                    response
                        .get("incomplete_details")
                        .and_then(|d| d.get("reason"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                );
            }
            "response.failed" => {
                let (kind, message) = error_fields(response);
                return Err(AssistantError::Api {
                    status: 500,
                    kind,
                    message: message.unwrap_or_else(|| "the response failed".to_string()),
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(self) -> Result<TurnOutput, AssistantError> {
        if !self.saw_event {
            return Err(AssistantError::Protocol(
                "the response stream ended without any content".to_string(),
            ));
        }
        let stop_reason = match self.incomplete_reason.as_deref() {
            Some("content_filter") => StopReason::Refusal,
            Some(_) => StopReason::MaxTokens,
            None if !self.calls.is_empty() => StopReason::ToolUse,
            None => StopReason::EndTurn,
        };
        Ok(assemble(
            self.text,
            self.calls,
            stop_reason,
            self.usage,
            self.model,
        ))
    }
}

#[cfg(test)]
mod tests {
    use crate::assistant::testing::{MockReply, MockServer, sse_body, sse_chat_body};
    use crate::assistant::tools::ToolSpec;

    use super::*;

    fn backend(server: &MockServer, api: OpenAiApi) -> OpenAiBackend {
        let mut headers = BTreeMap::new();
        headers.insert("X-Title".to_string(), "glintdiff".to_string());
        let cfg = OpenAiAssistantConfig {
            api,
            model: "gpt-test".into(),
            base_url: Some(format!("{}/v1/", server.url())),
            max_output_tokens: Some(2048),
            headers,
            ..OpenAiAssistantConfig::default()
        };
        OpenAiBackend::new(&cfg, Some("test-key".into())).unwrap()
    }

    fn tool() -> ToolSpec {
        ToolSpec {
            name: "get_file_diff",
            description: "Reads a diff.",
            input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        }
    }

    fn run(
        backend: &mut OpenAiBackend,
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

    fn chat_chunk(delta: Value, finish: Option<&str>) -> Value {
        json!({
            "id": "chatcmpl-1",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": "gpt-test",
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
        })
    }

    fn tool_history(first: ChatMessage) -> Vec<ChatMessage> {
        vec![
            ChatMessage::user_text("Review src/lib.rs"),
            first,
            ChatMessage::tool_results(vec![ContentPart::ToolResult {
                call_id: "call_1".into(),
                name: "get_file_diff".into(),
                content: "@@ -1 +1 @@".into(),
                is_error: false,
            }]),
        ]
    }

    #[test]
    fn chat_completions_stream_text_tool_calls_and_replay_history() {
        let server = MockServer::start(vec![
            MockReply::sse(sse_chat_body(&[
                chat_chunk(json!({"role": "assistant", "content": "Let me "}), None),
                chat_chunk(json!({"content": "look."}), None),
                chat_chunk(
                    json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "get_file_diff", "arguments": "{\"path\":"}}]}),
                    None,
                ),
                chat_chunk(
                    json!({"tool_calls": [{"index": 0, "function": {"arguments": " \"src/lib.rs\"}"}}]}),
                    None,
                ),
                chat_chunk(json!({}), Some("tool_calls")),
            ])),
            MockReply::sse(sse_chat_body(&[
                chat_chunk(json!({"content": "Looks fine."}), None),
                chat_chunk(json!({}), Some("stop")),
            ])),
        ]);
        let mut backend = backend(&server, OpenAiApi::ChatCompletions);
        assert_eq!(backend.label(), "OpenAI-compatible · gpt-test");

        let (first, text, _) = run(&mut backend, &[ChatMessage::user_text("Review src/lib.rs")]);
        let first = first.unwrap();
        assert_eq!(text, "Let me look.");
        assert_eq!(first.stop_reason, StopReason::ToolUse);
        assert_eq!(first.model.as_deref(), Some("gpt-test"));
        assert_eq!(
            first.message.parts,
            vec![
                ContentPart::Text {
                    text: "Let me look.".into()
                },
                ContentPart::ToolCall {
                    id: "call_1".into(),
                    name: "get_file_diff".into(),
                    arguments: json!({"path": "src/lib.rs"}),
                    invalid_json: None,
                },
            ]
        );

        let history = tool_history(first.message);
        let (second, text, _) = run(&mut backend, &history);
        assert_eq!(second.unwrap().stop_reason, StopReason::EndTurn);
        assert_eq!(text, "Looks fine.");

        let requests = server.requests();
        assert_eq!(requests[0].path, "/v1/chat/completions");
        assert_eq!(requests[0].header("authorization"), Some("Bearer test-key"));
        assert_eq!(requests[0].header("x-title"), Some("glintdiff"));
        let body = requests[0].json();
        assert_eq!(body["model"], "gpt-test");
        assert_eq!(body["stream"], true);
        assert_eq!(body["max_completion_tokens"], 2048);
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][0]["content"], "You review code.");
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["function"]["name"], "get_file_diff");

        let replay = requests[1].json();
        let assistant = &replay["messages"][2];
        assert_eq!(assistant["role"], "assistant");
        assert_eq!(assistant["content"], "Let me look.");
        assert_eq!(assistant["tool_calls"][0]["id"], "call_1");
        assert_eq!(
            assistant["tool_calls"][0]["function"]["arguments"],
            "{\"path\":\"src/lib.rs\"}"
        );
        let tool_msg = &replay["messages"][3];
        assert_eq!(tool_msg["role"], "tool");
        assert_eq!(tool_msg["tool_call_id"], "call_1");
        assert_eq!(tool_msg["content"], "@@ -1 +1 @@");
    }

    #[test]
    fn chat_completions_report_truncation_bad_arguments_and_api_errors() {
        let server = MockServer::start(vec![
            MockReply::sse(sse_chat_body(&[
                chat_chunk(
                    json!({"tool_calls": [{"index": 0, "type": "function", "function": {"name": "get_file_diff", "arguments": "{\"path\": \"src"}}]}),
                    None,
                ),
                chat_chunk(json!({}), Some("length")),
            ])),
            MockReply::sse(sse_chat_body(&[
                json!({"error": {"message": "upstream provider failed", "code": "bad_gateway"}}),
            ])),
            MockReply::json(
                401,
                json!({"error": {"message": "Incorrect API key provided", "type": "invalid_request_error", "code": "invalid_api_key"}}),
            ),
        ]);
        let mut backend = backend(&server, OpenAiApi::ChatCompletions);
        let history = [ChatMessage::user_text("hi")];

        let truncated = run(&mut backend, &history).0.unwrap();
        assert_eq!(truncated.stop_reason, StopReason::MaxTokens);
        match &truncated.message.parts[0] {
            ContentPart::ToolCall {
                id,
                invalid_json: Some(raw),
                ..
            } => {
                assert_eq!(id, "call_0");
                assert_eq!(raw, "{\"path\": \"src");
            }
            other => panic!("expected invalid tool call, got {other:?}"),
        }

        let stream_err = run(&mut backend, &history).0.unwrap_err();
        assert_eq!(
            stream_err,
            AssistantError::Api {
                status: 500,
                kind: Some("bad_gateway".into()),
                message: "upstream provider failed".into()
            }
        );

        let auth = run(&mut backend, &history).0.unwrap_err();
        assert_eq!(
            auth,
            AssistantError::Api {
                status: 401,
                kind: Some("invalid_request_error".into()),
                message: "Incorrect API key provided".into()
            }
        );
    }

    #[test]
    fn responses_api_streams_text_reasoning_and_function_calls() {
        let server = MockServer::start(vec![
            MockReply::sse(sse_body(&[
                json!({"type": "response.output_item.added", "sequence_number": 1, "output_index": 0, "item": {"type": "reasoning", "id": "rs_1", "summary": []}}),
                json!({"type": "response.output_text.delta", "sequence_number": 2, "item_id": "msg_1", "output_index": 1, "content_index": 0, "delta": "Checking "}),
                json!({"type": "response.output_text.delta", "sequence_number": 3, "item_id": "msg_1", "output_index": 1, "content_index": 0, "delta": "the diff."}),
                json!({"type": "response.some_future_event", "sequence_number": 4}),
                json!({"type": "response.output_item.done", "sequence_number": 5, "output_index": 2, "item": {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "get_file_diff", "arguments": "{\"path\":\"src/lib.rs\"}", "status": "completed"}}),
                json!({"type": "response.completed", "sequence_number": 6, "response": {"model": "gpt-test", "usage": {"input_tokens": 11, "output_tokens": 4}}}),
            ])),
            MockReply::sse(sse_body(&[
                json!({"type": "response.output_text.delta", "sequence_number": 1, "item_id": "msg_2", "output_index": 0, "content_index": 0, "delta": "Looks fine."}),
                json!({"type": "response.incomplete", "sequence_number": 2, "response": {"incomplete_details": {"reason": "max_output_tokens"}}}),
            ])),
            MockReply::sse(sse_body(&[
                json!({"type": "error", "sequence_number": 1, "code": "server_error", "message": "boom", "param": null}),
            ])),
        ]);
        let mut backend = backend(&server, OpenAiApi::Responses);

        let (first, text, thinking) =
            run(&mut backend, &[ChatMessage::user_text("Review src/lib.rs")]);
        let first = first.unwrap();
        assert_eq!(text, "Checking the diff.");
        assert_eq!(thinking, 1);
        assert_eq!(first.stop_reason, StopReason::ToolUse);
        assert_eq!(first.usage.input_tokens, 11);
        assert_eq!(first.usage.output_tokens, 4);
        assert_eq!(
            first.message.parts[1],
            ContentPart::ToolCall {
                id: "call_1".into(),
                name: "get_file_diff".into(),
                arguments: json!({"path": "src/lib.rs"}),
                invalid_json: None,
            }
        );

        let history = tool_history(first.message);
        let (second, text, _) = run(&mut backend, &history);
        assert_eq!(second.unwrap().stop_reason, StopReason::MaxTokens);
        assert_eq!(text, "Looks fine.");

        let failed = run(&mut backend, &history).0.unwrap_err();
        assert_eq!(
            failed,
            AssistantError::Api {
                status: 500,
                kind: Some("server_error".into()),
                message: "boom".into()
            }
        );

        let requests = server.requests();
        assert_eq!(requests[0].path, "/v1/responses");
        let body = requests[0].json();
        assert_eq!(body["instructions"], "You review code.");
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(body["max_output_tokens"], 2048);
        assert_eq!(body["tools"][0]["name"], "get_file_diff");
        assert_eq!(body["input"][0]["role"], "user");

        let replay = requests[1].json();
        let input = replay["input"].as_array().unwrap();
        assert_eq!(input[1]["role"], "assistant");
        assert_eq!(input[2]["type"], "function_call");
        assert_eq!(input[2]["call_id"], "call_1");
        assert_eq!(input[3]["type"], "function_call_output");
        assert_eq!(input[3]["output"], "@@ -1 +1 @@");
    }

    #[test]
    fn configuration_errors_are_reported_before_any_request() {
        let missing_model = OpenAiAssistantConfig::default();
        assert!(matches!(
            OpenAiBackend::new(&missing_model, None).err().unwrap(),
            AssistantError::Config(_)
        ));

        let missing_key = OpenAiAssistantConfig {
            model: "gpt-test".into(),
            api_key_env: Some("GLINTDIFF_TEST_UNSET_OPENAI_KEY".into()),
            ..OpenAiAssistantConfig::default()
        };
        let err = OpenAiBackend::from_config(&missing_key).err().unwrap();
        assert!(err.to_string().contains("GLINTDIFF_TEST_UNSET_OPENAI_KEY"));

        // Local servers such as Ollama need no key when a base URL is configured.
        let local = OpenAiAssistantConfig {
            base_url: Some("http://localhost:11434/v1".into()),
            ..missing_key
        };
        assert!(OpenAiBackend::from_config(&local).is_ok());
    }
}
