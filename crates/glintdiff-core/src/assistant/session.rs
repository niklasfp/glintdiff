//! The assistant conversation loop: one reviewer question, any number of tool rounds, one
//! answer. Also owns conversation persistence in `.git/glintdiff.db`.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;

use crate::ReviewWorkspace;
use crate::config::{AssistantBackend as BackendKind, AssistantConfig};
use crate::error::Result as CoreResult;
use crate::store::ReviewStore;

use super::anthropic::INVALID_JSON_KEY;
use super::backend::{AssistantBackend, BackendEvent, TurnRequest, build_backend};
use super::code_mode::{PermissionDecision, PermissionPrompt};
use super::message::{AssistantError, ChatMessage, ContentPart, Role, StopReason, Usage};
use super::tools::{ReviewTools, describe_tool_call};
use crate::comment_labels::LabelSet;

/// Name recorded on proposals and replies written by the in-app assistant.
pub const ASSISTANT_AUTHOR: &str = "assistant";

/// Instructions sent with every request. Kept constant for the whole conversation: per-question
/// details (focused file, cursor line) travel in the user message instead, so earlier turns
/// stay byte-identical when they are replayed.
pub const SYSTEM_PROMPT: &str = "\
You are the review assistant built into GlintDiff, a Git branch code review tool. A human \
reviewer is reading the changes on the current branch and asks you questions about them.

You can inspect the review through tools: the list of changed files, diffs and single hunks, \
any tracked file in the repository, symbol outlines, existing review comments, and cached pull \
request and issue details. Fetch what you need instead of guessing; diffs are loaded on demand, \
so nothing about the change is in this conversation until you read it. Each question starts \
with a short context block naming the branch and the file, hunk, or line the reviewer is \
looking at.

Your access is read-only. You cannot edit files, run commands, resolve comments, or publish \
anything to GitHub. When you find a concrete problem worth raising, call propose_review_comment: \
it saves a draft that the reviewer can accept or dismiss. Propose only comments you would stand \
behind in a real review, and say so plainly when the code looks correct.

Refer to code as `path:line` using the line numbers from the tools, so the reviewer can jump \
to it. Answer in plain prose with short paragraphs; the answer is shown in a narrow panel.";

/// Approximate character budget for the replayed conversation (roughly 100k tokens).
const MAX_HISTORY_CHARS: usize = 400_000;

/// Most messages restored from the store when a conversation is resumed.
pub const MAX_PERSISTED_MESSAGES: usize = 200;

/// Tool results are stored truncated: they can be fetched again and would bloat the database.
const MAX_PERSISTED_TOOL_RESULT_CHARS: usize = 4_000;

/// Progress reported while a turn runs.
#[derive(Clone, Debug, PartialEq)]
pub enum AssistantEvent {
    /// A fragment of the visible answer.
    TextDelta(String),
    /// The model is reasoning before it answers.
    Thinking,
    ToolCallStarted {
        id: String,
        name: String,
        summary: String,
    },
    ToolCallFinished {
        id: String,
        is_error: bool,
    },
    /// Text streamed for the current response must be dropped (the request was declined).
    ResponseDiscarded,
    /// Something the reviewer should know that is not part of the answer.
    Notice(String),
    /// A message joined the conversation history.
    MessageAppended(ChatMessage),
    /// Code Mode: the agent asks to do something only the reviewer can allow. Answered through
    /// [`super::runner::AssistantRunners::respond_permission`] with the prompt's id.
    PermissionRequested(PermissionPrompt),
    /// Code Mode: the reviewer allowed the request `before`, but a file it is about had changed
    /// since its card was made. Nothing was allowed; `prompt` stands in its place and waits.
    PermissionRenewed {
        before: u64,
        prompt: PermissionPrompt,
    },
    /// Code Mode: the request `id` was answered, by the reviewer or because the turn ended.
    PermissionResolved {
        id: u64,
        decision: PermissionDecision,
    },
    /// Code Mode: the turn changed this many files of the working tree. Sent after the turn,
    /// also one that failed or was stopped, when any file changed.
    FilesModified(usize),
}

/// Outcome of a completed turn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnSummary {
    pub usage: Usage,
    pub tool_calls: usize,
    /// The assistant saved at least one draft comment proposal.
    pub proposals_changed: bool,
    /// The assistant replied to a comment or marked one addressed.
    pub comments_changed: bool,
    pub model: Option<String>,
    /// Code Mode: how many files of the working tree the turn changed, when that was looked at.
    pub files_modified: Option<usize>,
}

/// Answers one reviewer question with whichever backend `[assistant]` selects.
///
/// Model API backends run [`run_turn`] with the review tools executed in-process. Agent clients
/// (Claude Code, ACP agents) run their own loop and reach the same tools through the MCP server started by
/// `mcp_command`; `agent_session` carries their session id between questions. An agent client is
/// started in a private directory of its own, never in the repository: `mcp_command`, which
/// names the repository by an absolute path, is the only way it gets there. The backends get the
/// repository's path for one thing, to refuse a temporary directory that lies inside it.
#[allow(clippy::too_many_arguments)]
pub fn run_configured_turn(
    config: &AssistantConfig,
    labels: &LabelSet,
    ws: &ReviewWorkspace,
    mcp_command: &[String],
    agent_session: &mut Option<String>,
    history: &mut Vec<ChatMessage>,
    user_message: ChatMessage,
    cancel: &AtomicBool,
    on_event: &mut dyn FnMut(AssistantEvent),
) -> Result<TurnSummary, AssistantError> {
    match config.backend {
        BackendKind::ClaudeCode => super::claude_code::run_turn(
            &config.claude_code,
            &ws.context.workdir,
            mcp_command,
            agent_session,
            history,
            user_message,
            cancel,
            on_event,
        ),
        BackendKind::Acp => super::acp::run_turn(
            &config.acp,
            &ws.context.workdir,
            mcp_command,
            agent_session,
            history,
            user_message,
            cancel,
            on_event,
        ),
        BackendKind::Off | BackendKind::Anthropic | BackendKind::OpenAi => {
            let mut backend = build_backend(config)?;
            let tools = ReviewTools::new(ws, ASSISTANT_AUTHOR).with_labels(labels.clone());
            run_turn(
                backend.as_mut(),
                &tools,
                history,
                user_message,
                config.max_tool_rounds,
                cancel,
                on_event,
            )
        }
    }
}

/// Runs one reviewer question to completion: streams the answer, executes requested tools, and
/// feeds their results back until the model stops calling tools or `max_tool_rounds` is spent.
///
/// `history` is extended in place and always left in a state a backend accepts (every tool call
/// is followed by its result), including when the turn fails or is cancelled.
pub fn run_turn(
    backend: &mut dyn AssistantBackend,
    tools: &ReviewTools<'_>,
    history: &mut Vec<ChatMessage>,
    user_message: ChatMessage,
    max_tool_rounds: u32,
    cancel: &AtomicBool,
    on_event: &mut dyn FnMut(AssistantEvent),
) -> Result<TurnSummary, AssistantError> {
    let specs = tools.specs();
    let mut summary = TurnSummary::default();
    let mut retried_without_thinking = false;
    let mut round = 0u32;

    history.push(user_message.clone());
    on_event(AssistantEvent::MessageAppended(user_message));

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(AssistantError::Cancelled);
        }
        if trim_history(history) {
            on_event(AssistantEvent::Notice(
                "Older parts of this conversation were dropped to stay within the context budget."
                    .to_string(),
            ));
        }

        let request = TurnRequest {
            system: SYSTEM_PROMPT,
            messages: history,
            tools: &specs,
        };
        let output = backend.stream_turn(&request, cancel, &mut |event| match event {
            BackendEvent::TextDelta(text) => on_event(AssistantEvent::TextDelta(text.to_string())),
            BackendEvent::Thinking => on_event(AssistantEvent::Thinking),
        });
        let output = match output {
            Ok(output) => output,
            Err(AssistantError::InvalidThinkingHistory(_)) if !retried_without_thinking => {
                // Replayed reasoning blocks no longer match this conversation; answer once
                // more without them.
                retried_without_thinking = true;
                for msg in history.iter_mut() {
                    msg.native = None;
                }
                continue;
            }
            Err(e) => return Err(e),
        };

        summary.usage.add(output.usage);
        if output.model.is_some() {
            summary.model = output.model.clone();
        }
        let mut message = output.message;

        match output.stop_reason {
            StopReason::Refusal => {
                on_event(AssistantEvent::ResponseDiscarded);
                let detail = output
                    .refusal_category
                    .map(|c| format!(" (category: {c})"))
                    .unwrap_or_default();
                on_event(AssistantEvent::Notice(format!(
                    "The model declined this request{detail}. Try rephrasing the question."
                )));
                return Ok(summary);
            }
            StopReason::ToolUse if message.has_tool_calls() && round <= max_tool_rounds => {
                let budget_spent = round == max_tool_rounds;
                history.push(message.clone());
                on_event(AssistantEvent::MessageAppended(message.clone()));

                let mut results = Vec::new();
                let mut cancelled = false;
                for part in &message.parts {
                    let ContentPart::ToolCall {
                        id,
                        name,
                        arguments,
                        invalid_json,
                    } = part
                    else {
                        continue;
                    };
                    cancelled = cancelled || cancel.load(Ordering::Relaxed);
                    on_event(AssistantEvent::ToolCallStarted {
                        id: id.clone(),
                        name: name.clone(),
                        summary: describe_tool_call(name, arguments),
                    });
                    let outcome = if cancelled {
                        Err("The reviewer stopped this request before the tool ran.".to_string())
                    } else if budget_spent {
                        Err(
                            "The tool-call budget for this question is used up. Answer with the \
                             information you already have."
                                .to_string(),
                        )
                    } else if let Some(raw) = invalid_json {
                        Err(json!({ INVALID_JSON_KEY: raw }).to_string())
                    } else {
                        summary.tool_calls += 1;
                        let outcome = tools.call(name, arguments);
                        if outcome.is_ok() {
                            match name.as_str() {
                                "propose_review_comment" => summary.proposals_changed = true,
                                "reply_to_comment" | "mark_comment_addressed" => {
                                    summary.comments_changed = true;
                                }
                                _ => {}
                            }
                        }
                        outcome
                    };
                    let (content, is_error) = match outcome {
                        Ok(content) => (content, false),
                        Err(content) => (content, true),
                    };
                    on_event(AssistantEvent::ToolCallFinished {
                        id: id.clone(),
                        is_error,
                    });
                    results.push(ContentPart::ToolResult {
                        call_id: id.clone(),
                        name: name.clone(),
                        content,
                        is_error,
                    });
                }

                let results = ChatMessage::tool_results(results);
                history.push(results.clone());
                on_event(AssistantEvent::MessageAppended(results));
                if cancelled {
                    return Err(AssistantError::Cancelled);
                }
                round += 1;
            }
            reason => {
                // The model stopped (or was cut off). Tool calls that will not be answered are
                // removed so the stored history stays replayable.
                let had_pending_calls = message.has_tool_calls();
                if had_pending_calls {
                    message
                        .parts
                        .retain(|p| !matches!(p, ContentPart::ToolCall { .. }));
                    message.native = None;
                }
                if !message.parts.is_empty() {
                    history.push(message.clone());
                    on_event(AssistantEvent::MessageAppended(message));
                }
                match reason {
                    StopReason::MaxTokens => on_event(AssistantEvent::Notice(
                        "The answer was cut off at the output token limit. Raise the limit in \
                         Settings → Assistant or ask a narrower question."
                            .to_string(),
                    )),
                    StopReason::ToolUse if had_pending_calls => {
                        on_event(AssistantEvent::Notice(format!(
                            "Stopped after {max_tool_rounds} tool rounds without a final answer."
                        )));
                    }
                    _ => {}
                }
                return Ok(summary);
            }
        }
    }
}

/// Keeps the replayed conversation within [`MAX_HISTORY_CHARS`] by dropping whole turns from
/// the front. Returns `true` when anything was dropped.
///
/// Dropping earlier turns invalidates reasoning blocks recorded later in the conversation, so
/// provider-native content is cleared and the remaining turns are replayed as plain text and
/// tool calls.
fn trim_history(history: &mut Vec<ChatMessage>) -> bool {
    let total: usize = history.iter().map(ChatMessage::approx_chars).sum();
    if total <= MAX_HISTORY_CHARS {
        return false;
    }
    let turn_starts: Vec<usize> = history
        .iter()
        .enumerate()
        .filter(|(_, m)| m.starts_turn())
        .map(|(i, _)| i)
        .collect();
    let mut remaining = total;
    let mut cut = 0;
    // Never drop the turn in progress (the last one).
    for window in turn_starts.windows(2) {
        if remaining <= MAX_HISTORY_CHARS {
            break;
        }
        remaining -= history[window[0]..window[1]]
            .iter()
            .map(ChatMessage::approx_chars)
            .sum::<usize>();
        cut = window[1];
    }
    if cut == 0 {
        return false;
    }
    history.drain(..cut);
    for msg in history.iter_mut() {
        msg.native = None;
    }
    true
}

/// Stores one conversation message for `session_id`. Tool results are truncated; credentials
/// are never part of a message.
pub fn persist_message(
    store: &ReviewStore,
    session_id: i64,
    message: &ChatMessage,
) -> CoreResult<()> {
    let encoded = serde_json::to_string(&stored_form(message))?;
    store.append_assistant_message(session_id, message.role.as_str(), &encoded)?;
    Ok(())
}

/// A message as it is stored: tool results cut to [`MAX_PERSISTED_TOOL_RESULT_CHARS`].
fn stored_form(message: &ChatMessage) -> ChatMessage {
    let mut stored = message.clone();
    for part in &mut stored.parts {
        if let ContentPart::ToolResult { content, .. } = part
            && content.len() > MAX_PERSISTED_TOOL_RESULT_CHARS
        {
            let mut cut = MAX_PERSISTED_TOOL_RESULT_CHARS;
            while !content.is_char_boundary(cut) {
                cut -= 1;
            }
            content.truncate(cut);
            content
                .push_str("\n[stored result truncated; call the tool again for the full output]");
        }
    }
    stored
}

/// [`persist_message`] for the Code Mode conversation, which is kept apart
/// (`assistant_code_messages`).
pub fn persist_code_message(
    store: &ReviewStore,
    session_id: i64,
    message: &ChatMessage,
) -> CoreResult<()> {
    let encoded = serde_json::to_string(&stored_form(message))?;
    store.append_assistant_code_message(session_id, message.role.as_str(), &encoded)?;
    Ok(())
}

/// [`load_history`] for the Code Mode conversation.
pub fn load_code_history(store: &ReviewStore, session_id: i64) -> CoreResult<Vec<ChatMessage>> {
    let stored = store.list_assistant_code_messages(session_id, MAX_PERSISTED_MESSAGES)?;
    let messages: Vec<ChatMessage> = stored
        .iter()
        .filter_map(|m| serde_json::from_str(&m.content_json).ok())
        .collect();
    Ok(sanitize_history(messages))
}

/// Restores the persisted conversation for `session_id`, repaired so that it starts at a
/// reviewer question and every tool call has its result.
pub fn load_history(store: &ReviewStore, session_id: i64) -> CoreResult<Vec<ChatMessage>> {
    let stored = store.list_assistant_messages(session_id, MAX_PERSISTED_MESSAGES)?;
    let messages: Vec<ChatMessage> = stored
        .iter()
        .filter_map(|m| serde_json::from_str(&m.content_json).ok())
        .collect();
    Ok(sanitize_history(messages))
}

/// Drops leading messages before the first reviewer question and any tool call left without a
/// result (for example when the app quit mid-turn).
pub fn sanitize_history(messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
    let mut out: Vec<ChatMessage> = Vec::with_capacity(messages.len());
    let mut iter = messages
        .into_iter()
        .skip_while(|m| !m.starts_turn())
        .peekable();
    while let Some(mut msg) = iter.next() {
        if msg.role == Role::Assistant && msg.has_tool_calls() {
            let answered = iter.peek().is_some_and(ChatMessage::is_tool_results_only);
            if !answered {
                msg.parts
                    .retain(|p| !matches!(p, ContentPart::ToolCall { .. }));
                if msg.parts.is_empty() {
                    continue;
                }
            }
        } else if msg.is_tool_results_only()
            && !out
                .last()
                .is_some_and(|prev| prev.role == Role::Assistant && prev.has_tool_calls())
        {
            continue;
        }
        out.push(msg);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::Path;
    use std::process::Command;

    use serde_json::Value;

    use crate::ReviewWorkspace;
    use crate::assistant::message::TurnOutput;
    use crate::git::DiffTarget;

    use super::*;

    /// Backend that replays scripted responses and records the requests it received.
    struct ScriptedBackend {
        script: VecDeque<Result<TurnOutput, AssistantError>>,
        seen: Vec<Vec<ChatMessage>>,
    }

    impl ScriptedBackend {
        fn new(script: Vec<Result<TurnOutput, AssistantError>>) -> Self {
            Self {
                script: script.into(),
                seen: Vec::new(),
            }
        }
    }

    impl AssistantBackend for ScriptedBackend {
        fn label(&self) -> String {
            "scripted".to_string()
        }

        fn stream_turn(
            &mut self,
            request: &TurnRequest<'_>,
            _cancel: &AtomicBool,
            on_event: &mut dyn FnMut(BackendEvent<'_>),
        ) -> Result<TurnOutput, AssistantError> {
            assert_eq!(request.system, SYSTEM_PROMPT);
            assert_eq!(
                request.tools.len(),
                crate::assistant::review_tool_specs().len()
            );
            self.seen.push(request.messages.to_vec());
            let next = self.script.pop_front().expect("unexpected backend call")?;
            let text = next.message.text();
            if !text.is_empty() {
                on_event(BackendEvent::TextDelta(&text));
            }
            Ok(next)
        }
    }

    fn output(
        parts: Vec<ContentPart>,
        stop_reason: StopReason,
    ) -> Result<TurnOutput, AssistantError> {
        Ok(TurnOutput {
            message: ChatMessage::assistant(parts),
            stop_reason,
            usage: Usage {
                input_tokens: 10,
                output_tokens: 5,
            },
            model: Some("scripted-1".into()),
            refusal_category: None,
        })
    }

    fn text(t: &str) -> ContentPart {
        ContentPart::Text { text: t.into() }
    }

    fn call(id: &str, name: &str, arguments: Value) -> ContentPart {
        ContentPart::ToolCall {
            id: id.into(),
            name: name.into(),
            arguments,
            invalid_json: None,
        }
    }

    fn fixture() -> (tempfile::TempDir, ReviewWorkspace) {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .env("GIT_AUTHOR_NAME", "T")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "T")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .output()
                .unwrap();
            assert!(out.status.success());
        };
        git(&["init", "-b", "main"]);
        std::fs::write(Path::new(dir.path()).join("a.rs"), "fn a() -> i32 { 1 }\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "init"]);
        git(&["checkout", "-b", "feat/loop"]);
        std::fs::write(Path::new(dir.path()).join("a.rs"), "fn a() -> i32 { 2 }\n").unwrap();
        let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
        (dir, ws)
    }

    fn run(
        backend: &mut ScriptedBackend,
        ws: &ReviewWorkspace,
        history: &mut Vec<ChatMessage>,
        max_rounds: u32,
    ) -> (Result<TurnSummary, AssistantError>, Vec<AssistantEvent>) {
        let tools = ReviewTools::new(ws, ASSISTANT_AUTHOR);
        let cancel = AtomicBool::new(false);
        let mut events = Vec::new();
        let result = run_turn(
            backend,
            &tools,
            history,
            ChatMessage::user_question("Branch: feat/loop", "Is a.rs fine?"),
            max_rounds,
            &cancel,
            &mut |e| events.push(e),
        );
        (result, events)
    }

    #[test]
    fn tool_loop_executes_calls_feeds_results_back_and_records_drafts() {
        let (_dir, ws) = fixture();
        let mut backend = ScriptedBackend::new(vec![
            output(
                vec![
                    text("Reading the diff."),
                    call("c1", "get_file_diff", json!({"path": "a.rs"})),
                    call("c2", "get_file_diff", json!({"path": "missing.rs"})),
                ],
                StopReason::ToolUse,
            ),
            output(
                vec![call(
                    "c3",
                    "propose_review_comment",
                    json!({"path": "a.rs", "line": 1, "body": "Why 2?"}),
                )],
                StopReason::ToolUse,
            ),
            output(vec![text("See a.rs:1.")], StopReason::EndTurn),
        ]);
        let mut history = Vec::new();
        let (result, events) = run(&mut backend, &ws, &mut history, 8);
        let summary = result.unwrap();

        assert_eq!(summary.tool_calls, 3);
        assert!(summary.proposals_changed);
        assert!(!summary.comments_changed);
        assert_eq!(summary.usage.input_tokens, 30);
        assert_eq!(summary.model.as_deref(), Some("scripted-1"));

        // user, assistant(2 calls), results, assistant(1 call), results, assistant(answer)
        assert_eq!(history.len(), 6);
        match &history[2].parts[..] {
            [
                ContentPart::ToolResult {
                    call_id: first,
                    content,
                    is_error: false,
                    ..
                },
                ContentPart::ToolResult {
                    call_id: second,
                    is_error: true,
                    ..
                },
            ] => {
                assert_eq!((first.as_str(), second.as_str()), ("c1", "c2"));
                assert!(content.contains("a.rs [M]"));
            }
            other => panic!("unexpected tool results: {other:?}"),
        }
        assert_eq!(history[5].text(), "See a.rs:1.");
        // The second request already carried both tool results.
        assert_eq!(backend.seen[1].len(), 3);

        assert_eq!(
            ws.store
                .list_comment_proposals(ws.session.id, true)
                .unwrap()
                .len(),
            1
        );
        assert!(
            ws.store
                .list_comments(ws.session.id, None)
                .unwrap()
                .is_empty()
        );

        let started: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                AssistantEvent::ToolCallStarted { summary, .. } => Some(summary.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            started,
            vec![
                "get_file_diff a.rs",
                "get_file_diff missing.rs",
                "propose_review_comment a.rs:1"
            ]
        );
        assert!(events.contains(&AssistantEvent::ToolCallFinished {
            id: "c2".into(),
            is_error: true
        }));
        let appended = events
            .iter()
            .filter(|e| matches!(e, AssistantEvent::MessageAppended(_)))
            .count();
        assert_eq!(appended, 6);
    }

    #[test]
    fn tool_budget_refusals_truncation_and_bad_arguments_keep_history_replayable() {
        let (_dir, ws) = fixture();

        // Budget of one round: the second round's calls are answered with a budget notice, and
        // a third attempt to call tools ends the turn.
        let looping = || {
            output(
                vec![call("c", "get_review_summary", json!({}))],
                StopReason::ToolUse,
            )
        };
        let mut backend = ScriptedBackend::new(vec![looping(), looping(), looping()]);
        let mut history = Vec::new();
        let (result, events) = run(&mut backend, &ws, &mut history, 1);
        assert_eq!(result.unwrap().tool_calls, 1);
        assert!(matches!(
            &history[4].parts[0],
            ContentPart::ToolResult { is_error: true, content, .. } if content.contains("budget")
        ));
        assert_eq!(history.len(), 5, "the unanswered third call is not stored");
        assert!(events.iter().any(
            |e| matches!(e, AssistantEvent::Notice(n) if n.contains("Stopped after 1 tool rounds"))
        ));

        // A refusal discards streamed text and stores nothing but the question.
        let mut backend = ScriptedBackend::new(vec![Ok(TurnOutput {
            message: ChatMessage::assistant(vec![text("partial")]),
            stop_reason: StopReason::Refusal,
            usage: Usage::default(),
            model: None,
            refusal_category: Some("cyber".into()),
        })]);
        let mut history = Vec::new();
        let (result, events) = run(&mut backend, &ws, &mut history, 4);
        assert!(result.is_ok());
        assert_eq!(history.len(), 1);
        assert!(events.contains(&AssistantEvent::ResponseDiscarded));
        assert!(events.iter().any(
            |e| matches!(e, AssistantEvent::Notice(n) if n.contains("declined") && n.contains("cyber"))
        ));

        // Truncated output never runs its (possibly incomplete) tool call.
        let mut backend = ScriptedBackend::new(vec![output(
            vec![
                text("Half an answer"),
                call("c", "propose_review_comment", json!({"path": "a.rs"})),
            ],
            StopReason::MaxTokens,
        )]);
        let mut history = Vec::new();
        let (result, events) = run(&mut backend, &ws, &mut history, 4);
        assert_eq!(result.unwrap().tool_calls, 0);
        assert_eq!(history.len(), 2);
        assert!(!history[1].has_tool_calls());
        assert!(
            events.iter().any(
                |e| matches!(e, AssistantEvent::Notice(n) if n.contains("output token limit"))
            )
        );

        // Unparseable arguments are reported back to the model instead of being executed.
        let mut backend = ScriptedBackend::new(vec![
            output(
                vec![ContentPart::ToolCall {
                    id: "c".into(),
                    name: "get_file_diff".into(),
                    arguments: json!({}),
                    invalid_json: Some("{\"path\": ".into()),
                }],
                StopReason::ToolUse,
            ),
            output(vec![text("Sorry.")], StopReason::EndTurn),
        ]);
        let mut history = Vec::new();
        let (result, _) = run(&mut backend, &ws, &mut history, 4);
        assert_eq!(result.unwrap().tool_calls, 0);
        assert!(matches!(
            &history[2].parts[0],
            ContentPart::ToolResult { is_error: true, content, .. } if content.contains("INVALID_JSON")
        ));
    }

    #[test]
    fn rejected_thinking_history_is_retried_once_without_native_blocks() {
        let (_dir, ws) = fixture();
        let mut backend = ScriptedBackend::new(vec![
            Err(AssistantError::InvalidThinkingHistory(
                "bound elsewhere".into(),
            )),
            output(vec![text("Fine.")], StopReason::EndTurn),
        ]);
        let mut prior = ChatMessage::assistant(vec![text("Earlier answer")]);
        prior.native = Some(crate::assistant::message::NativeContent {
            provider: "anthropic",
            blocks: json!([{"type": "thinking", "thinking": "", "signature": "s"}]),
        });
        let mut history = vec![ChatMessage::user_text("Earlier question"), prior];
        let (result, _) = run(&mut backend, &ws, &mut history, 4);
        assert!(result.is_ok());
        assert!(backend.seen[0][1].native.is_some());
        assert!(backend.seen[1].iter().all(|m| m.native.is_none()));

        // A second rejection is surfaced instead of looping.
        let mut backend = ScriptedBackend::new(vec![
            Err(AssistantError::InvalidThinkingHistory("a".into())),
            Err(AssistantError::InvalidThinkingHistory("b".into())),
        ]);
        let (result, _) = run(&mut backend, &ws, &mut Vec::new(), 4);
        assert!(matches!(
            result,
            Err(AssistantError::InvalidThinkingHistory(_))
        ));
    }

    #[test]
    fn oversized_history_drops_whole_leading_turns() {
        let big = "x".repeat(MAX_HISTORY_CHARS / 2 + 10);
        let mut history = vec![
            ChatMessage::user_text("first"),
            ChatMessage::assistant(vec![text(&big)]),
            ChatMessage::user_text("second"),
            ChatMessage::assistant(vec![text(&big)]),
            ChatMessage::user_text("third"),
        ];
        assert!(trim_history(&mut history));
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].text(), "second");

        // A single oversized turn is kept: there is nothing older to drop.
        let mut single = vec![
            ChatMessage::user_text("only"),
            ChatMessage::assistant(vec![text(&"y".repeat(MAX_HISTORY_CHARS + 1))]),
        ];
        assert!(!trim_history(&mut single));
        assert_eq!(single.len(), 2);
    }

    #[test]
    fn persisted_history_round_trips_truncated_and_repaired() {
        let (_dir, ws) = fixture();
        let store = &ws.store;
        let sid = ws.session.id;

        let dangling = ChatMessage::tool_results(vec![ContentPart::ToolResult {
            call_id: "old".into(),
            name: "get_hunk".into(),
            content: "orphan".into(),
            is_error: false,
        }]);
        let question = ChatMessage::user_question("Branch: feat/loop", "Is it fine?");
        let assistant = ChatMessage::assistant(vec![
            text("Reading."),
            call("c1", "get_file_diff", json!({"path": "a.rs"})),
        ]);
        let results = ChatMessage::tool_results(vec![ContentPart::ToolResult {
            call_id: "c1".into(),
            name: "get_file_diff".into(),
            content: "z".repeat(MAX_PERSISTED_TOOL_RESULT_CHARS + 500),
            is_error: false,
        }]);
        let unanswered = ChatMessage::assistant(vec![call("c2", "get_hunk", json!({}))]);
        for msg in [&dangling, &question, &assistant, &results, &unanswered] {
            persist_message(store, sid, msg).unwrap();
        }

        let restored = load_history(store, sid).unwrap();
        assert_eq!(
            restored.len(),
            3,
            "orphan result and unanswered call are dropped"
        );
        assert_eq!(restored[0].display_text(), "Is it fine?");
        assert!(restored[1].has_tool_calls());
        match &restored[2].parts[0] {
            ContentPart::ToolResult { content, .. } => {
                assert!(content.len() < MAX_PERSISTED_TOOL_RESULT_CHARS + 100);
                assert!(content.ends_with("for the full output]"));
            }
            other => panic!("unexpected part {other:?}"),
        }

        store.clear_assistant_messages(sid).unwrap();
        assert!(load_history(store, sid).unwrap().is_empty());
    }
}
