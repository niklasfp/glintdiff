//! Frontend-neutral view model of the assistant conversation, shared by the TUI and GUI so both
//! show the same transcript, quick actions, and citations.

use crate::store::{CommentProposal, DiffSide};

use super::code_mode::{PermissionDecision, PermissionPrompt};
use super::message::{AssistantError, ChatMessage, ContentPart, Role};
use super::session::AssistantEvent;
use super::tools::describe_tool_call;

/// Progress of one tool call shown as a pill in the transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Done,
    Failed,
}

impl ToolStatus {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Running => "…",
            Self::Done => "✓",
            Self::Failed => "✗",
        }
    }
}

/// One row of the assistant transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatEntry {
    User {
        text: String,
    },
    Assistant {
        text: String,
        /// The answer is still being written.
        streaming: bool,
    },
    Tool {
        id: String,
        summary: String,
        status: ToolStatus,
    },
    Notice {
        text: String,
    },
    Error {
        text: String,
    },
    /// Code Mode: a request of the agent's for the reviewer to allow or reject, answered once
    /// `decision` is set.
    Permission {
        prompt: PermissionPrompt,
        decision: Option<PermissionDecision>,
    },
    /// Code Mode: the turn changed files of the working tree
    /// ([`super::code_mode::files_modified_chip`]).
    FilesModified {
        count: usize,
    },
}

/// A `path:line` reference found in an answer that the reviewer can jump to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Citation {
    pub path: String,
    pub line: u32,
}

impl Citation {
    pub fn label(&self) -> String {
        format!("{}:{}", self.path, self.line)
    }
}

/// Transcript, activity state, and pending draft comments of the assistant panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AssistantChat {
    pub entries: Vec<ChatEntry>,
    /// A question is being answered.
    pub busy: bool,
    /// The model is reasoning and has not produced visible output yet.
    pub thinking: bool,
    /// Draft comments waiting for the reviewer to accept or dismiss.
    pub proposals: Vec<CommentProposal>,
}

impl AssistantChat {
    /// Rebuilds the transcript from a stored conversation.
    pub fn from_history(history: &[ChatMessage]) -> Self {
        let mut chat = Self::default();
        for (idx, msg) in history.iter().enumerate() {
            match msg.role {
                Role::User => {
                    if msg.starts_turn() {
                        chat.entries.push(ChatEntry::User {
                            text: msg.display_text(),
                        });
                    }
                }
                Role::Assistant => {
                    for part in &msg.parts {
                        match part {
                            ContentPart::Text { text } if !text.trim().is_empty() => {
                                chat.entries.push(ChatEntry::Assistant {
                                    text: text.clone(),
                                    streaming: false,
                                });
                            }
                            ContentPart::ToolCall {
                                id,
                                name,
                                arguments,
                                ..
                            } => {
                                let failed = history.get(idx + 1).is_some_and(|next| {
                                    next.parts.iter().any(|p| {
                                        matches!(p, ContentPart::ToolResult { call_id, is_error: true, .. } if call_id == id)
                                    })
                                });
                                chat.entries.push(ChatEntry::Tool {
                                    id: id.clone(),
                                    summary: describe_tool_call(name, arguments),
                                    status: if failed {
                                        ToolStatus::Failed
                                    } else {
                                        ToolStatus::Done
                                    },
                                });
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        chat
    }

    /// Records the reviewer's question and marks the assistant busy.
    pub fn begin_turn(&mut self, question: &str) {
        self.entries.push(ChatEntry::User {
            text: question.trim().to_string(),
        });
        self.busy = true;
        self.thinking = false;
    }

    /// Applies one progress event from a running turn.
    pub fn apply(&mut self, event: &AssistantEvent) {
        match event {
            AssistantEvent::TextDelta(text) => {
                self.thinking = false;
                match self.entries.last_mut() {
                    Some(ChatEntry::Assistant {
                        text: existing,
                        streaming: true,
                    }) => existing.push_str(text),
                    _ => self.entries.push(ChatEntry::Assistant {
                        text: text.trim_start_matches('\n').to_string(),
                        streaming: true,
                    }),
                }
            }
            AssistantEvent::Thinking => self.thinking = true,
            AssistantEvent::ToolCallStarted { id, summary, .. } => {
                self.thinking = false;
                self.close_streaming();
                self.entries.push(ChatEntry::Tool {
                    id: id.clone(),
                    summary: summary.clone(),
                    status: ToolStatus::Running,
                });
            }
            AssistantEvent::ToolCallFinished { id, is_error } => {
                for entry in self.entries.iter_mut().rev() {
                    if let ChatEntry::Tool {
                        id: entry_id,
                        status,
                        ..
                    } = entry
                        && entry_id == id
                    {
                        *status = if *is_error {
                            ToolStatus::Failed
                        } else {
                            ToolStatus::Done
                        };
                        break;
                    }
                }
            }
            AssistantEvent::ResponseDiscarded => {
                if matches!(
                    self.entries.last(),
                    Some(ChatEntry::Assistant {
                        streaming: true,
                        ..
                    })
                ) {
                    self.entries.pop();
                }
            }
            AssistantEvent::Notice(text) => {
                self.close_streaming();
                self.entries.push(ChatEntry::Notice { text: text.clone() });
            }
            AssistantEvent::MessageAppended(message) => {
                if message.role == Role::Assistant {
                    self.close_streaming();
                }
            }
            AssistantEvent::PermissionRequested(prompt) => {
                self.thinking = false;
                self.close_streaming();
                self.entries.push(ChatEntry::Permission {
                    prompt: prompt.clone(),
                    decision: None,
                });
            }
            AssistantEvent::PermissionResolved { id, decision } => {
                self.resolve_permission(*id, *decision);
            }
            AssistantEvent::FilesModified(count) => {
                self.close_streaming();
                self.entries
                    .push(ChatEntry::FilesModified { count: *count });
            }
        }
    }

    /// Records the answer to the permission request `id`, if it still waits.
    pub fn resolve_permission(&mut self, id: u64, answer: PermissionDecision) {
        for entry in self.entries.iter_mut().rev() {
            if let ChatEntry::Permission { prompt, decision } = entry
                && prompt.id == id
            {
                decision.get_or_insert(answer);
                return;
            }
        }
    }

    /// The oldest permission request that still waits for the reviewer.
    pub fn waiting_permission(&self) -> Option<&PermissionPrompt> {
        self.entries.iter().find_map(|entry| match entry {
            ChatEntry::Permission {
                prompt,
                decision: None,
            } => Some(prompt),
            _ => None,
        })
    }

    /// The count of the last files-modified chip, when it is the newest thing in the transcript
    /// after the reviewer's last question.
    pub fn files_modified(&self) -> Option<usize> {
        self.entries.iter().rev().find_map(|entry| match entry {
            ChatEntry::FilesModified { count } => Some(Some(*count)),
            ChatEntry::User { .. } => Some(None),
            _ => None,
        })?
    }

    /// Marks the turn finished, recording a failure or cancellation in the transcript.
    pub fn finish(&mut self, error: Option<&AssistantError>) {
        self.busy = false;
        self.thinking = false;
        self.close_streaming();
        for entry in &mut self.entries {
            match entry {
                ChatEntry::Tool { status, .. } if *status == ToolStatus::Running => {
                    *status = ToolStatus::Failed;
                }
                // Nobody can answer a request of a turn that has ended.
                ChatEntry::Permission { decision, .. } if decision.is_none() => {
                    *decision = Some(PermissionDecision::Cancelled);
                }
                _ => {}
            }
        }
        match error {
            None => {}
            Some(AssistantError::Cancelled) => self.entries.push(ChatEntry::Notice {
                text: "Stopped.".to_string(),
            }),
            Some(err) => self.entries.push(ChatEntry::Error {
                text: err.to_string(),
            }),
        }
    }

    /// Empties the transcript (pending proposals are review state and stay).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.busy = false;
        self.thinking = false;
    }

    fn close_streaming(&mut self) {
        if let Some(ChatEntry::Assistant { text, streaming }) = self.entries.last_mut() {
            *streaming = false;
            if text.trim().is_empty() {
                self.entries.pop();
            }
        }
    }

    /// Short activity label for a status line, or `None` when idle.
    pub fn activity(&self) -> Option<&'static str> {
        if !self.busy {
            return None;
        }
        if self.waiting_permission().is_some() {
            return Some("Waiting for your answer…");
        }
        let running_tool = self.entries.iter().rev().any(|e| {
            matches!(
                e,
                ChatEntry::Tool {
                    status: ToolStatus::Running,
                    ..
                }
            )
        });
        Some(if running_tool {
            "Using review tools…"
        } else if self.thinking {
            "Thinking…"
        } else {
            "Answering…"
        })
    }

    /// Text of the most recent assistant answer.
    pub fn last_answer(&self) -> Option<&str> {
        self.entries.iter().rev().find_map(|e| match e {
            ChatEntry::Assistant { text, .. } => Some(text.as_str()),
            _ => None,
        })
    }

    /// Jumpable `path:line` references in the most recent answers (newest answer first),
    /// limited to paths accepted by `is_known_path`.
    pub fn citations(&self, is_known_path: impl Fn(&str) -> bool) -> Vec<Citation> {
        let mut out: Vec<Citation> = Vec::new();
        for entry in self.entries.iter().rev() {
            match entry {
                ChatEntry::User { .. } => break,
                ChatEntry::Assistant { text, .. } => {
                    for citation in extract_citations(text) {
                        if is_known_path(&citation.path) && !out.contains(&citation) {
                            out.push(citation);
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }
}

/// Finds `path:line`, `path:line-line`, `path:line:col`, and `path#L12` references in `text`.
pub fn extract_citations(text: &str) -> Vec<Citation> {
    let mut out: Vec<Citation> = Vec::new();
    for raw in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '(' | ')' | '[' | ']' | ',' | ';' | '`' | '"' | '\'' | '*' | '<' | '>'
            )
    }) {
        let token = raw.trim_end_matches(['.', ':', '!', '?']);
        let parsed = token
            .split_once("#L")
            .and_then(|(path, rest)| leading_number(rest).map(|line| (path, line)))
            .or_else(|| {
                let (path, rest) = token.split_once(':')?;
                leading_number(rest).map(|line| (path, line))
            });
        let Some((path, line)) = parsed else {
            continue;
        };
        let looks_like_path = (path.contains('/') || path.contains('.'))
            && !path.starts_with("http")
            && !path.starts_with('/')
            && !path.contains("..")
            && path
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | '@'));
        if !looks_like_path || line == 0 {
            continue;
        }
        let citation = Citation {
            path: path.trim_start_matches("./").to_string(),
            line,
        };
        if !out.contains(&citation) {
            out.push(citation);
        }
    }
    out
}

fn leading_number(text: &str) -> Option<u32> {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// What the reviewer is looking at when a question is asked. Rendered into the context block
/// that precedes each question.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptContext {
    pub branch: String,
    pub base_ref: String,
    pub target_label: String,
    pub focused_path: Option<String>,
    /// Cursor line in the focused file.
    pub cursor: Option<(DiffSide, u32)>,
    /// Index and header of the hunk under the cursor.
    pub hunk: Option<(usize, String)>,
    pub issue_keys: Vec<String>,
    /// The issue the review belongs to, as one line: its key, where it came from and its link
    /// ([`crate::providers::ExternalReviewContext::primary_issue_line`]).
    pub primary_issue: Option<String>,
    /// The review is read from Git, not from the files on disk (a pull request that is not
    /// checked out): an agent with file tools of its own must not take the working tree for
    /// the reviewed code.
    pub files_on_disk_differ: bool,
}

impl PromptContext {
    /// Context block text placed ahead of the question.
    pub fn render(&self) -> String {
        let mut out = format!(
            "Branch: {} (base {})\nDiff mode: {}",
            self.branch, self.base_ref, self.target_label
        );
        if self.files_on_disk_differ {
            out.push_str(
                "\nThe reviewed commit is not checked out: the files on disk are another \
                 version. Read files only through the review tools.",
            );
        }
        if let Some(path) = &self.focused_path {
            out.push_str(&format!("\nFocused file: {path}"));
            if let Some((index, header)) = &self.hunk {
                out.push_str(&format!("\nFocused hunk: {index} ({header})"));
            }
            if let Some((side, line)) = self.cursor {
                let side = match side {
                    DiffSide::New => "new",
                    DiffSide::Old => "old",
                };
                out.push_str(&format!("\nCursor line: {line} ({side} side)"));
            }
        }
        if let Some(primary) = &self.primary_issue {
            out.push_str(&format!("\nPrimary issue: {primary}"));
        }
        if !self.issue_keys.is_empty() {
            out.push_str(&format!("\nLinked issues: {}", self.issue_keys.join(", ")));
        }
        out
    }

    /// The reviewer's question wrapped with this context, ready to send.
    pub fn question(&self, question: &str) -> ChatMessage {
        ChatMessage::user_question(&self.render(), question)
    }
}

/// One-step prompts offered next to the question box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickAction {
    AskAboutHunk,
    ReviewFile,
    CheckAgainstSpec,
    SummarizeBranch,
}

impl QuickAction {
    pub const ALL: [Self; 4] = [
        Self::AskAboutHunk,
        Self::ReviewFile,
        Self::CheckAgainstSpec,
        Self::SummarizeBranch,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::AskAboutHunk => "Ask about focused hunk",
            Self::ReviewFile => "Review focused file",
            Self::CheckAgainstSpec => "Check against Jira spec",
            Self::SummarizeBranch => "Summarize branch",
        }
    }

    /// Stable identifier for element keys.
    pub fn key(self) -> &'static str {
        match self {
            Self::AskAboutHunk => "hunk",
            Self::ReviewFile => "file",
            Self::CheckAgainstSpec => "spec",
            Self::SummarizeBranch => "branch",
        }
    }

    /// The question this action asks, or `None` when it does not apply to `ctx`.
    pub fn prompt(self, ctx: &PromptContext) -> Option<String> {
        match self {
            Self::AskAboutHunk => {
                let path = ctx.focused_path.as_deref()?;
                let (index, _) = ctx.hunk.as_ref()?;
                Some(format!(
                    "Explain hunk {index} of {path}: what it changes, why it is written this \
                     way, and anything about it that looks risky."
                ))
            }
            Self::ReviewFile => {
                let path = ctx.focused_path.as_deref()?;
                Some(format!(
                    "Review the changes in {path}. Look for bugs, missed edge cases, and error \
                     handling or concurrency problems, and propose comments for what you find."
                ))
            }
            Self::CheckAgainstSpec => {
                if ctx.issue_keys.is_empty() {
                    return None;
                }
                Some(format!(
                    "Check this branch against the acceptance criteria of {}. Say which criteria \
                     the changes satisfy, which they miss, and what you could not verify.",
                    ctx.issue_keys.join(", ")
                ))
            }
            Self::SummarizeBranch => Some(
                "Summarize what this branch changes, grouped by area, and point out the files \
                 that deserve the closest review."
                    .to_string(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn started(id: &str, summary: &str) -> AssistantEvent {
        AssistantEvent::ToolCallStarted {
            id: id.into(),
            name: "get_file_diff".into(),
            summary: summary.into(),
        }
    }

    #[test]
    fn events_build_a_streaming_transcript_with_tool_pills() {
        let mut chat = AssistantChat::default();
        chat.begin_turn("  Is it fine?  ");
        assert_eq!(chat.activity(), Some("Answering…"));

        chat.apply(&AssistantEvent::Thinking);
        assert_eq!(chat.activity(), Some("Thinking…"));
        chat.apply(&AssistantEvent::TextDelta("Let me ".into()));
        chat.apply(&AssistantEvent::TextDelta("look.".into()));
        chat.apply(&started("c1", "get_file_diff a.rs"));
        assert_eq!(chat.activity(), Some("Using review tools…"));
        chat.apply(&AssistantEvent::ToolCallFinished {
            id: "c1".into(),
            is_error: false,
        });
        chat.apply(&started("c2", "get_hunk a.rs hunk 9"));
        chat.apply(&AssistantEvent::ToolCallFinished {
            id: "c2".into(),
            is_error: true,
        });
        chat.apply(&AssistantEvent::TextDelta("\n\nSee a.rs:3.".into()));
        chat.apply(&AssistantEvent::Notice("Heads up.".into()));
        chat.finish(None);

        assert!(!chat.busy);
        assert_eq!(chat.activity(), None);
        assert_eq!(
            chat.entries,
            vec![
                ChatEntry::User {
                    text: "Is it fine?".into()
                },
                ChatEntry::Assistant {
                    text: "Let me look.".into(),
                    streaming: false
                },
                ChatEntry::Tool {
                    id: "c1".into(),
                    summary: "get_file_diff a.rs".into(),
                    status: ToolStatus::Done
                },
                ChatEntry::Tool {
                    id: "c2".into(),
                    summary: "get_hunk a.rs hunk 9".into(),
                    status: ToolStatus::Failed
                },
                ChatEntry::Assistant {
                    text: "See a.rs:3.".into(),
                    streaming: false
                },
                ChatEntry::Notice {
                    text: "Heads up.".into()
                },
            ]
        );
        assert_eq!(chat.last_answer(), Some("See a.rs:3."));
    }

    #[test]
    fn discarded_responses_errors_and_cancellation_are_reflected() {
        let mut chat = AssistantChat::default();
        chat.begin_turn("q");
        chat.apply(&AssistantEvent::TextDelta("partial".into()));
        chat.apply(&AssistantEvent::ResponseDiscarded);
        chat.apply(&started("c1", "get_review_summary"));
        chat.finish(Some(&AssistantError::Cancelled));
        assert_eq!(
            chat.entries[1..],
            [
                ChatEntry::Tool {
                    id: "c1".into(),
                    summary: "get_review_summary".into(),
                    status: ToolStatus::Failed
                },
                ChatEntry::Notice {
                    text: "Stopped.".into()
                }
            ]
        );

        chat.begin_turn("again");
        chat.finish(Some(&AssistantError::Api {
            status: 401,
            kind: None,
            message: "bad key".into(),
        }));
        assert_eq!(
            chat.entries.last(),
            Some(&ChatEntry::Error {
                text: "API error 401: bad key".into()
            })
        );

        chat.clear();
        assert!(chat.entries.is_empty());
    }

    #[test]
    fn transcript_is_rebuilt_from_stored_history() {
        let history = vec![
            ChatMessage::user_question("Branch: x", "What changed?"),
            ChatMessage::assistant(vec![
                ContentPart::Text {
                    text: "Reading.".into(),
                },
                ContentPart::ToolCall {
                    id: "c1".into(),
                    name: "get_file_diff".into(),
                    arguments: json!({"path": "a.rs"}),
                    invalid_json: None,
                },
            ]),
            ChatMessage::tool_results(vec![ContentPart::ToolResult {
                call_id: "c1".into(),
                name: "get_file_diff".into(),
                content: "nope".into(),
                is_error: true,
            }]),
            ChatMessage::assistant(vec![ContentPart::Text {
                text: "Done.".into(),
            }]),
        ];
        let chat = AssistantChat::from_history(&history);
        assert_eq!(
            chat.entries,
            vec![
                ChatEntry::User {
                    text: "What changed?".into()
                },
                ChatEntry::Assistant {
                    text: "Reading.".into(),
                    streaming: false
                },
                ChatEntry::Tool {
                    id: "c1".into(),
                    summary: "get_file_diff a.rs".into(),
                    status: ToolStatus::Failed
                },
                ChatEntry::Assistant {
                    text: "Done.".into(),
                    streaming: false
                },
            ]
        );
        assert!(!chat.busy);
    }

    #[test]
    fn citations_are_extracted_deduplicated_and_filtered_to_known_paths() {
        let text = "See `src/lib.rs:42` and (src/lib.rs:42-50), also ./crates/a/b.rs:7:3, \
                    README.md#L12. Not https://example.com:443/x, 12:30, v1.2:3x, or ../etc/passwd:1.";
        let found = extract_citations(text);
        let labels: Vec<String> = found.iter().map(Citation::label).collect();
        assert_eq!(
            labels,
            vec!["src/lib.rs:42", "crates/a/b.rs:7", "README.md:12", "v1.2:3"]
        );

        let mut chat = AssistantChat::default();
        chat.begin_turn("old question");
        chat.apply(&AssistantEvent::TextDelta("old.rs:1".into()));
        chat.finish(None);
        chat.begin_turn("new question");
        chat.apply(&AssistantEvent::TextDelta(text.into()));
        chat.finish(None);
        let known = chat.citations(|p| p == "src/lib.rs" || p == "old.rs");
        assert_eq!(
            known,
            vec![Citation {
                path: "src/lib.rs".into(),
                line: 42
            }]
        );
    }

    #[test]
    fn prompt_context_and_quick_actions_adapt_to_what_is_focused() {
        let mut ctx = PromptContext {
            branch: "feat/x".into(),
            base_ref: "main".into(),
            target_label: "Branch + Working Tree".into(),
            ..PromptContext::default()
        };
        assert_eq!(
            ctx.render(),
            "Branch: feat/x (base main)\nDiff mode: Branch + Working Tree"
        );
        // A pull request that is not checked out says so, for agents with their own file tools.
        let pull_request = PromptContext {
            target_label: "Pull Request #7".into(),
            files_on_disk_differ: true,
            ..ctx.clone()
        };
        assert_eq!(
            pull_request.render(),
            "Branch: feat/x (base main)\nDiff mode: Pull Request #7\nThe reviewed commit is \
             not checked out: the files on disk are another version. Read files only through \
             the review tools."
        );
        assert_eq!(QuickAction::AskAboutHunk.prompt(&ctx), None);
        assert_eq!(QuickAction::ReviewFile.prompt(&ctx), None);
        assert_eq!(QuickAction::CheckAgainstSpec.prompt(&ctx), None);
        assert!(QuickAction::SummarizeBranch.prompt(&ctx).is_some());

        ctx.focused_path = Some("src/lib.rs".into());
        ctx.hunk = Some((2, "@@ -1,3 +1,4 @@".into()));
        ctx.cursor = Some((DiffSide::New, 42));
        ctx.issue_keys = vec!["PROJ-1".into(), "PROJ-2".into()];
        ctx.primary_issue =
            Some("PROJ-1 (from the branch name) https://jira.example.com/browse/PROJ-1".into());
        let rendered = ctx.render();
        assert!(rendered.contains(
            "Primary issue: PROJ-1 (from the branch name) https://jira.example.com/browse/PROJ-1"
        ));
        assert!(rendered.contains("Focused file: src/lib.rs"));
        assert!(rendered.contains("Focused hunk: 2 (@@ -1,3 +1,4 @@)"));
        assert!(rendered.contains("Cursor line: 42 (new side)"));
        assert!(rendered.contains("Linked issues: PROJ-1, PROJ-2"));
        assert!(
            QuickAction::AskAboutHunk
                .prompt(&ctx)
                .unwrap()
                .contains("hunk 2 of src/lib.rs")
        );
        assert!(
            QuickAction::CheckAgainstSpec
                .prompt(&ctx)
                .unwrap()
                .contains("PROJ-1, PROJ-2")
        );

        let message = ctx.question("Why?");
        assert_eq!(message.display_text(), "Why?");
        assert!(message.text().contains("Focused file: src/lib.rs"));
        assert_eq!(QuickAction::ALL.len(), 4);
        assert_eq!(QuickAction::ReviewFile.key(), "file");
    }
}
