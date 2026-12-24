//! Frontend-neutral view model of the assistant conversation, shared by the TUI and GUI so both
//! show the same transcript, quick actions, and citations.

use std::ops::Range;
use std::path::Path;

use crate::store::{CommentProposal, DiffSide};
use crate::workspace_view::WorkspaceView;

use super::code_mode::{AssistantMode, PermissionDecision, PermissionKind, PermissionPrompt};
use super::message::{AssistantError, ChatMessage, ContentPart, Role};
use super::panel::{PanelRow, Subject, SuggestionAnswer};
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
        /// What was on screen when it was asked.
        about: Option<Subject>,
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
    /// The ids of the calls that ended without an error, in the order they ended. (An entry
    /// stands where its call started.) Kept when the transcript is emptied: a position in it
    /// ([`Self::finished_calls`]) stays what it was.
    finished: Vec<String>,
    /// Where in the transcript each suggested comment stands, and what became of those that
    /// were answered in this run ([`Self::set_proposals`]).
    suggestions: Vec<PlacedSuggestion>,
}

/// A suggested comment in the transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PlacedSuggestion {
    id: i64,
    /// The entry it stands before: the number of entries there were when it was first seen.
    at: usize,
    location: String,
    answer: Option<SuggestionAnswer>,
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
                            about: Subject::of_question(&msg.text()),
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
        self.begin_turn_about(question, None);
    }

    /// [`Self::begin_turn`] with what the question is about.
    pub fn begin_turn_about(&mut self, question: &str, about: Option<Subject>) {
        self.entries.push(ChatEntry::User {
            text: question.trim().to_string(),
            about,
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
                if !*is_error {
                    self.finished.push(id.clone());
                }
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
            AssistantEvent::PermissionRenewed { before, prompt } => {
                self.renew_permission(*before, prompt.clone());
            }
            AssistantEvent::PermissionResolved { id, decision } => {
                self.settle_permission(*id, *decision);
            }
            AssistantEvent::FilesModified(count) => {
                self.close_streaming();
                self.entries
                    .push(ChatEntry::FilesModified { count: *count });
            }
        }
    }

    /// Records the reviewer's answer to the permission request `id`, if it still waits. What
    /// became of it is said by the turn ([`AssistantEvent::PermissionResolved`],
    /// [`AssistantEvent::PermissionRenewed`]).
    pub fn resolve_permission(&mut self, id: u64, answer: PermissionDecision) {
        if let Some((_, decision)) = self.permission_mut(id) {
            decision.get_or_insert(answer);
        }
    }

    /// The turn says how the request `id` was answered in the end.
    fn settle_permission(&mut self, id: u64, answer: PermissionDecision) {
        if let Some((_, decision)) = self.permission_mut(id) {
            *decision = Some(answer);
        }
    }

    /// `prompt` waits in the place of the request `before`, which was not allowed after all.
    fn renew_permission(&mut self, before: u64, prompt: PermissionPrompt) {
        match self.permission_mut(before) {
            Some((shown, decision)) => {
                *shown = prompt;
                *decision = None;
            }
            None => self.entries.push(ChatEntry::Permission {
                prompt,
                decision: None,
            }),
        }
    }

    fn permission_mut(
        &mut self,
        id: u64,
    ) -> Option<(&mut PermissionPrompt, &mut Option<PermissionDecision>)> {
        self.entries.iter_mut().rev().find_map(|entry| match entry {
            ChatEntry::Permission { prompt, decision } if prompt.id == id => {
                Some((prompt, decision))
            }
            _ => None,
        })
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

    /// How many calls have ended without an error so far: the point in time
    /// [`Self::wrote_file`] looks from.
    pub fn finished_calls(&self) -> usize {
        self.finished.len()
    }

    /// Code Mode: whether the agent finished a call since the reviewer's last question, and
    /// after the first `since` calls ([`Self::finished_calls`]), that they had allowed to
    /// change the file at `path`: an edit, deletion or move that named it. A
    /// command names no file, and an edit that ran without a request (edits are allowed until
    /// the reviewer leaves the worktree) is not in the transcript with its path, so neither
    /// counts: this says yes only to what is known.
    pub fn wrote_file(&self, path: &str, since: usize) -> bool {
        let finished = self.finished.get(since..).unwrap_or_default();
        let start = self
            .entries
            .iter()
            .rposition(|entry| matches!(entry, ChatEntry::User { .. }))
            .unwrap_or(0);
        let turn = &self.entries[start..];
        turn.iter().any(|entry| match entry {
            ChatEntry::Permission {
                prompt,
                decision: Some(decision),
            } => {
                decision.allows()
                    && matches!(
                        prompt.kind,
                        PermissionKind::Edit | PermissionKind::Delete | PermissionKind::Move
                    )
                    && prompt.files.iter().any(|file| file == Path::new(path))
                    && finished.contains(&prompt.tool_call_id)
            }
            _ => false,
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

    /// Takes the draft comments that wait. One that is new stands at the end of the transcript
    /// as it is now and stays there while the conversation goes on. One that is gone leaves
    /// nothing, unless it was answered here ([`Self::suggestion_answered`]).
    pub fn set_proposals(&mut self, proposals: Vec<CommentProposal>) {
        let waits = |id: i64| proposals.iter().any(|proposal| proposal.id == id);
        self.suggestions
            .retain(|placed| placed.answer.is_some() || waits(placed.id));
        for proposal in &proposals {
            if !self
                .suggestions
                .iter()
                .any(|placed| placed.id == proposal.id)
            {
                self.suggestions.push(PlacedSuggestion {
                    id: proposal.id,
                    at: self.entries.len(),
                    location: proposal.location(),
                    answer: None,
                });
            }
        }
        self.proposals = proposals;
    }

    /// The reviewer answered the suggestion `id`: a line in its place says how.
    pub fn suggestion_answered(&mut self, id: i64, answer: SuggestionAnswer) {
        if let Some(placed) = self.suggestions.iter_mut().find(|placed| placed.id == id) {
            placed.answer = Some(answer);
        }
    }

    /// What the line of an answered suggestion says.
    pub fn answered_suggestion(&self, id: i64) -> Option<String> {
        let placed = self.suggestions.iter().find(|placed| placed.id == id)?;
        Some(placed.answer?.sentence(&placed.location))
    }

    /// The rows of the suggestions, each with the entry it stands before, in that order.
    pub(super) fn suggestion_rows(&self) -> Vec<(usize, PanelRow)> {
        let end = self.entries.len();
        let placed = |id: i64| self.suggestions.iter().find(|placed| placed.id == id);
        let answered = self
            .suggestions
            .iter()
            .filter(|placed| placed.answer.is_some())
            .map(|placed| (placed.at.min(end), placed.id, true));
        let waiting = self
            .proposals
            .iter()
            .filter(|proposal| placed(proposal.id).is_none_or(|placed| placed.answer.is_none()))
            .map(|proposal| {
                let at = placed(proposal.id).map_or(end, |placed| placed.at.min(end));
                (at, proposal.id, false)
            });
        let mut rows: Vec<(usize, i64, bool)> = answered.chain(waiting).collect();
        rows.sort_unstable();
        rows.into_iter()
            .map(|(at, id, answered)| {
                let row = if answered {
                    PanelRow::Suggested { id }
                } else {
                    PanelRow::Suggestion { id }
                };
                (at, row)
            })
            .collect()
    }

    /// Empties the transcript (pending proposals are review state and stay).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.suggestions.retain(|placed| placed.answer.is_none());
        for placed in &mut self.suggestions {
            placed.at = 0;
        }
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
    for (_, citation) in citation_tokens(text) {
        if !out.contains(&citation) {
            out.push(citation);
        }
    }
    out
}

/// The references of [`extract_citations`], every one, with where each stands in `text`.
pub(crate) fn citation_tokens(text: &str) -> impl Iterator<Item = (Range<usize>, Citation)> {
    let ends_token = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '(' | ')' | '[' | ']' | ',' | ';' | '`' | '"' | '\'' | '*' | '<' | '>'
            )
    };
    let mut start = 0;
    text.split_inclusive(ends_token).filter_map(move |raw| {
        let at = start;
        start += raw.len();
        let token = raw
            .trim_end_matches(ends_token)
            .trim_end_matches(['.', ':', '!', '?']);
        let (path, line) = token
            .split_once("#L")
            .and_then(|(path, rest)| leading_number(rest).map(|line| (path, line)))
            .or_else(|| {
                let (path, rest) = token.split_once(':')?;
                leading_number(rest).map(|line| (path, line))
            })?;
        let looks_like_path = (path.contains('/') || path.contains('.'))
            && !path.starts_with("http")
            && !path.starts_with('/')
            && !path.contains("..")
            && path
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | '@'));
        (looks_like_path && line != 0).then(|| {
            let citation = Citation {
                path: path.trim_start_matches("./").to_string(),
                line,
            };
            (at..at + token.len(), citation)
        })
    })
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

    /// The same review with no file in view, for a question about the review as a whole: the
    /// file that happens to be in the pane is not what it is about.
    pub fn of_the_review(self) -> Self {
        Self {
            focused_path: None,
            cursor: None,
            hunk: None,
            ..self
        }
    }

    /// What of this goes along with `question`: nothing of the file in the pane with the
    /// question of a quick action that is about the review as a whole.
    pub fn for_question(self, question: &str) -> Self {
        let actions = [
            &QuickAction::ALL[..],
            &QuickAction::REPO_ASK,
            &QuickAction::CODE,
        ];
        let is_this = |action: &&QuickAction| action.prompt(&self).as_deref() == Some(question);
        match actions.into_iter().flatten().find(is_this) {
            Some(action) if action.is_about_review() => self.of_the_review(),
            _ => self,
        }
    }

    /// The reviewer's question wrapped with this context, ready to send.
    pub fn question(&self, question: &str) -> ChatMessage {
        let context = self.clone().for_question(question);
        ChatMessage::user_question(&context.render(), question)
    }
}

/// The longest piece of code a question names in its own words. A longer one is named by its
/// lines alone: the assistant reads them with its tools.
const MAX_NAMED_CODE_CHARS: usize = 60;

/// The text of the question box once the reviewer pointed at code to ask about: `place` is
/// where it is ([`crate::comment_location::lines_label`]) and `code` what they picked within
/// one line, when it is not the whole line. A question that is already in the box (`draft`)
/// is kept and the place put after it, so one question can name several.
pub fn question_about(draft: &str, place: &str, code: Option<&str>) -> String {
    let code = code.map(str::trim).filter(|code| {
        !code.is_empty()
            && code.chars().count() <= MAX_NAMED_CODE_CHARS
            && !code.contains(|c: char| c == '`' || c.is_control())
    });
    let what = match code {
        Some(code) => format!("`{code}` at {place}"),
        None => place.to_string(),
    };
    match draft.trim_end() {
        "" => format!("About {what}: "),
        draft => format!("{draft} ({what}) "),
    }
}

/// One-step prompts offered next to the question box. Which ones are offered depends on the
/// view and the assistant's mode ([`QuickAction::offered`]): the review questions in Review
/// View, questions about the code in Repo View's Ask, and changes to make in Code Mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickAction {
    AskAboutHunk,
    ReviewFile,
    CheckAgainstSpec,
    SummarizeBranch,
    /// Repo View, Ask: what the focused file does.
    ExplainFile,
    /// Repo View, Ask: what the symbol at the cursor does.
    ExplainSymbol,
    /// Repo View, Ask: the open review comments, summarised.
    SummarizeComments,
    /// Code Mode: the changes the open review comments ask for.
    AddressComments,
    /// Code Mode: a refactoring of the symbol at the cursor.
    RefactorSymbol,
    /// Code Mode: tests for the focused file.
    WriteTests,
}

impl QuickAction {
    /// The quick actions of Review View.
    pub const ALL: [Self; 4] = [
        Self::AskAboutHunk,
        Self::ReviewFile,
        Self::CheckAgainstSpec,
        Self::SummarizeBranch,
    ];

    /// The quick actions of Repo View's Ask.
    pub const REPO_ASK: [Self; 3] = [
        Self::ExplainFile,
        Self::ExplainSymbol,
        Self::SummarizeComments,
    ];

    /// The quick actions of Code Mode.
    pub const CODE: [Self; 3] = [
        Self::AddressComments,
        Self::RefactorSymbol,
        Self::WriteTests,
    ];

    /// The quick actions offered in `view` with the assistant in `mode`, in the order they are
    /// shown. Code Mode has its own, the same in both views.
    pub fn offered(view: WorkspaceView, mode: AssistantMode) -> &'static [Self] {
        match (mode, view) {
            (AssistantMode::Code, _) => &Self::CODE,
            (AssistantMode::ReviewReadOnly, WorkspaceView::Repo) => &Self::REPO_ASK,
            (AssistantMode::ReviewReadOnly, WorkspaceView::Review) => &Self::ALL,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::AskAboutHunk => "Ask about focused hunk",
            Self::ReviewFile => "Review focused file",
            Self::CheckAgainstSpec => "Check against Jira spec",
            Self::SummarizeBranch => "Summarize branch",
            Self::ExplainFile => "Explain focused file",
            Self::ExplainSymbol => "Explain symbol at cursor",
            Self::SummarizeComments => "Summarize open review comments",
            Self::AddressComments => "Address open review comments",
            Self::RefactorSymbol => "Refactor focused symbol",
            Self::WriteTests => "Write tests for focused file",
        }
    }

    /// Stable identifier for element keys.
    pub fn key(self) -> &'static str {
        match self {
            Self::AskAboutHunk => "hunk",
            Self::ReviewFile => "file",
            Self::CheckAgainstSpec => "spec",
            Self::SummarizeBranch => "branch",
            Self::ExplainFile => "explain-file",
            Self::ExplainSymbol => "explain-symbol",
            Self::SummarizeComments => "summarize-comments",
            Self::AddressComments => "address-comments",
            Self::RefactorSymbol => "refactor-symbol",
            Self::WriteTests => "write-tests",
        }
    }

    /// Whether it asks about the review as a whole and not about the file in the pane.
    pub fn is_about_review(self) -> bool {
        match self {
            Self::CheckAgainstSpec
            | Self::SummarizeBranch
            | Self::SummarizeComments
            | Self::AddressComments => true,
            Self::AskAboutHunk
            | Self::ReviewFile
            | Self::ExplainFile
            | Self::ExplainSymbol
            | Self::RefactorSymbol
            | Self::WriteTests => false,
        }
    }

    /// The question this action asks, or `None` when it does not apply to `ctx`.
    pub fn prompt(self, ctx: &PromptContext) -> Option<String> {
        // The symbol at the cursor, as the question names it: the line it is on, in the file.
        let at_cursor = || {
            let path = ctx.focused_path.as_deref()?;
            let (_, line) = ctx.cursor?;
            Some(format!(
                "the symbol at line {line} of {path} (the function, type or item the cursor is in)"
            ))
        };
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
            Self::ExplainFile => {
                let path = ctx.focused_path.as_deref()?;
                Some(format!(
                    "Explain {path}: what it is for, its main parts and how they fit together, \
                     and where the rest of the code uses it."
                ))
            }
            Self::ExplainSymbol => Some(format!(
                "Explain {}: what it does, how it is used, and anything about it that is easy \
                 to get wrong.",
                at_cursor()?
            )),
            Self::SummarizeComments => Some(
                "Summarize the open review comments (list_open_comments): group them by file, \
                 say what each one asks for, and point out the ones that block."
                    .to_string(),
            ),
            Self::AddressComments => Some(
                "Address the open review comments. List them with list_open_comments, make the \
                 change each one asks for, then reply to it with reply_to_comment saying what you \
                 changed and mark it addressed with mark_comment_addressed. Leave a comment you \
                 do not agree with or cannot address unchanged and reply saying why. Never \
                 resolve a comment: the reviewer does that."
                    .to_string(),
            ),
            Self::RefactorSymbol => Some(format!(
                "Refactor {} to make it clearer and simpler without changing what it does. Keep \
                 the change focused, update its callers if its signature changes, and say what \
                 you changed.",
                at_cursor()?
            )),
            Self::WriteTests => {
                let path = ctx.focused_path.as_deref()?;
                Some(format!(
                    "Write tests for {path}, next to the existing tests and in their style, that \
                     cover its main behaviour and edge cases. Say how to run them."
                ))
            }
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
                    text: "Is it fine?".into(),
                    about: None,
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
    fn a_request_asked_about_again_waits_in_the_place_of_the_one_that_was_allowed() {
        let prompt = |id: u64, title: &str| PermissionPrompt {
            id,
            tool_call_id: "c1".into(),
            kind: PermissionKind::Edit,
            title: title.into(),
            targets: vec!["src/a.rs".into()],
            files: vec!["src/a.rs".into()],
            session_eligible: true,
            more: Vec::new(),
            change: None,
        };
        let mut chat = AssistantChat::default();
        chat.begin_turn("Fix it");
        chat.apply(&AssistantEvent::PermissionRequested(prompt(1, "before")));
        chat.resolve_permission(1, PermissionDecision::AllowOnce);
        assert!(chat.waiting_permission().is_none());
        let entries = chat.entries.len();
        chat.apply(&AssistantEvent::PermissionRenewed {
            before: 1,
            prompt: prompt(2, "now"),
        });
        assert_eq!(chat.entries.len(), entries);
        assert_eq!(chat.waiting_permission(), Some(&prompt(2, "now")));
        // An answer to the card that is gone answers nothing.
        chat.resolve_permission(1, PermissionDecision::AllowOnce);
        assert!(chat.waiting_permission().is_some());
        // What the turn says became of a request stands over what was pressed.
        chat.resolve_permission(2, PermissionDecision::AllowOnce);
        chat.apply(&AssistantEvent::PermissionResolved {
            id: 2,
            decision: PermissionDecision::Cancelled,
        });
        assert!(matches!(
            chat.entries.last(),
            Some(ChatEntry::Permission {
                decision: Some(PermissionDecision::Cancelled),
                ..
            })
        ));
    }

    #[test]
    fn a_file_counts_as_written_only_by_an_allowed_edit_that_finished_in_this_turn() {
        use PermissionDecision as D;
        use PermissionKind as K;
        // One request for `src/a.rs`, its answer, and how its call ended (`None`: still running).
        let after = |kind: K, decision: D, ended: Option<bool>| {
            let mut chat = AssistantChat::default();
            chat.begin_turn("Fix it");
            chat.apply(&started("c1", "edit"));
            chat.apply(&AssistantEvent::PermissionRequested(PermissionPrompt {
                id: 1,
                tool_call_id: "c1".into(),
                kind,
                title: "edit".into(),
                targets: vec!["src/a.rs".into()],
                files: vec!["src/a.rs".into()],
                session_eligible: true,
                more: Vec::new(),
                change: None,
            }));
            assert!(!chat.wrote_file("src/a.rs", 0));
            chat.resolve_permission(1, decision);
            if let Some(is_error) = ended {
                chat.apply(&AssistantEvent::ToolCallFinished {
                    id: "c1".into(),
                    is_error,
                });
            }
            chat
        };
        for (kind, decision, ended, wrote) in [
            (K::Edit, D::AllowOnce, Some(false), true),
            (K::Edit, D::AllowEditsInRepo, Some(false), true),
            (K::Delete, D::AllowOnce, Some(false), true),
            (K::Move, D::AllowOnce, Some(false), true),
            (K::Edit, D::AllowOnce, None, false),
            (K::Edit, D::AllowOnce, Some(true), false),
            (K::Edit, D::Reject, Some(false), false),
            (K::Edit, D::Cancelled, Some(false), false),
            (K::Read, D::AllowOnce, Some(false), false),
            (K::Execute, D::AllowOnce, Some(false), false),
        ] {
            let chat = after(kind, decision, ended);
            assert_eq!(
                chat.wrote_file("src/a.rs", 0),
                wrote,
                "{kind:?} {decision:?} {ended:?}"
            );
            assert!(!chat.wrote_file("a.rs", 0));
        }

        // An edit of an earlier turn says nothing about a change during this one.
        let mut chat = after(K::Edit, D::AllowOnce, Some(false));
        chat.finish(None);
        assert!(chat.wrote_file("src/a.rs", 0));
        chat.begin_turn("And now?");
        assert!(!chat.wrote_file("src/a.rs", 0));
    }

    #[test]
    fn a_call_counts_from_when_it_ended_and_not_from_when_it_started() {
        let mut chat = AssistantChat::default();
        chat.begin_turn("Fix it");
        // The edit starts first and ends last.
        for (id, name) in [("c1", "edit"), ("c2", "read")] {
            chat.apply(&started(id, name));
        }
        chat.apply(&AssistantEvent::PermissionRequested(PermissionPrompt {
            id: 1,
            tool_call_id: "c1".into(),
            kind: PermissionKind::Edit,
            title: "edit".into(),
            targets: vec!["src/a.rs".into()],
            files: vec!["src/a.rs".into()],
            session_eligible: true,
            more: Vec::new(),
            change: None,
        }));
        chat.resolve_permission(1, PermissionDecision::AllowOnce);
        let end = |chat: &mut AssistantChat, id: &str| {
            chat.apply(&AssistantEvent::ToolCallFinished {
                id: id.into(),
                is_error: false,
            });
        };
        end(&mut chat, "c2");
        let read = chat.finished_calls();
        assert!(!chat.wrote_file("src/a.rs", read));
        end(&mut chat, "c1");
        assert!(chat.wrote_file("src/a.rs", read));
        assert!(!chat.wrote_file("src/a.rs", chat.finished_calls()));
        // An emptied transcript does not make a later call an earlier one.
        let read = chat.finished_calls();
        chat.clear();
        assert_eq!(chat.finished_calls(), read);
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
                    text: "What changed?".into(),
                    about: None,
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

        // Of a question about the branch the file in the pane is no part, whichever app asks.
        for action in [QuickAction::SummarizeBranch, QuickAction::CheckAgainstSpec] {
            let asked = action.prompt(&ctx).unwrap();
            let sent = ctx.question(&asked).text();
            assert!(!sent.contains("src/lib.rs"), "{sent}");
            assert!(
                !sent.contains("Cursor line") && !sent.contains("hunk:"),
                "{sent}"
            );
            assert!(sent.contains("Branch: feat/x (base main)") && sent.contains("PROJ-1"));
            assert_eq!(super::super::panel::Subject::of_question(&sent), None);
        }
        let asked = QuickAction::ReviewFile.prompt(&ctx).unwrap();
        let sent = ctx.question(&asked).text();
        assert!(sent.contains("Focused file: src/lib.rs"), "{sent}");
        // The reviewer's own words keep it, also when they started from such a question.
        let own = QuickAction::SummarizeBranch.prompt(&ctx).unwrap() + " Start with this file.";
        assert!(ctx.question(&own).text().contains("Focused file"));
        assert_eq!(QuickAction::ReviewFile.key(), "file");
    }

    #[test]
    fn each_view_and_mode_offers_its_own_quick_actions() {
        use QuickAction as Q;
        assert_eq!(
            Q::offered(WorkspaceView::Review, AssistantMode::ReviewReadOnly),
            &Q::ALL
        );
        assert_eq!(
            Q::offered(WorkspaceView::Repo, AssistantMode::ReviewReadOnly),
            &[Q::ExplainFile, Q::ExplainSymbol, Q::SummarizeComments]
        );
        assert_eq!(
            Q::offered(WorkspaceView::Repo, AssistantMode::Code),
            &[Q::AddressComments, Q::RefactorSymbol, Q::WriteTests]
        );
        let labels: Vec<&str> = Q::REPO_ASK
            .iter()
            .chain(&Q::CODE)
            .map(|q| q.label())
            .collect();
        assert_eq!(
            labels,
            [
                "Explain focused file",
                "Explain symbol at cursor",
                "Summarize open review comments",
                "Address open review comments",
                "Refactor focused symbol",
                "Write tests for focused file",
            ]
        );
        let mut keys: Vec<&str> = Q::ALL
            .iter()
            .chain(&Q::REPO_ASK)
            .chain(&Q::CODE)
            .map(|q| q.key())
            .collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), 10, "every key is its own");

        // Without a file or a cursor only the comment actions apply.
        let mut ctx = PromptContext::default();
        let applies = |ctx: &PromptContext| -> Vec<Q> {
            Q::REPO_ASK
                .iter()
                .chain(&Q::CODE)
                .copied()
                .filter(|q| q.prompt(ctx).is_some())
                .collect()
        };
        assert_eq!(applies(&ctx), [Q::SummarizeComments, Q::AddressComments]);
        ctx.focused_path = Some("src/lib.rs".into());
        assert_eq!(
            applies(&ctx),
            [
                Q::ExplainFile,
                Q::SummarizeComments,
                Q::AddressComments,
                Q::WriteTests
            ]
        );
        ctx.cursor = Some((DiffSide::New, 12));
        assert_eq!(applies(&ctx).len(), 6);
        assert!(
            Q::RefactorSymbol
                .prompt(&ctx)
                .unwrap()
                .contains("the symbol at line 12 of src/lib.rs")
        );

        // Addressing comments goes through the review tools, and never resolves one.
        let address = Q::AddressComments.prompt(&ctx).unwrap();
        for tool in [
            "list_open_comments",
            "reply_to_comment",
            "mark_comment_addressed",
        ] {
            assert!(address.contains(tool), "{tool}: {address}");
        }
        assert!(!address.contains("resolve_comment"), "{address}");
        assert!(address.contains("Never resolve a comment"), "{address}");
    }

    #[test]
    fn a_question_about_code_names_its_place_and_keeps_what_was_typed() {
        assert_eq!(
            question_about("", "src/app.rs:5–7 (old)", None),
            "About src/app.rs:5–7 (old): "
        );
        assert_eq!(
            question_about("", "src/app.rs:5", Some(" add_tax ")),
            "About `add_tax` at src/app.rs:5: "
        );
        assert_eq!(
            question_about("Is this safe? ", "src/app.rs:5", Some("add_tax")),
            "Is this safe? (`add_tax` at src/app.rs:5) "
        );
        // Code the box cannot show in one piece is named by its line alone.
        for code in ["", "  ", "a `b` c", "a\tb", &"x".repeat(61)] {
            assert_eq!(
                question_about("", "src/app.rs:5", Some(code)),
                "About src/app.rs:5: ",
                "{code:?}"
            );
        }
    }
}
