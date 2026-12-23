//! What a panel of the assistant shows, for a frontend that lays it out: the rows of a
//! conversation with what the assistant did folded into one line, where a suggested comment
//! stands among them, what a question is about, and what the assistant may do.
//!
//! The rows are worked out from the transcript ([`AssistantChat`]) and hold only indexes into
//! it, so a long conversation costs its number of entries and nothing is copied. A row keeps
//! its key while the conversation grows under it: a frontend that builds rows by index holds
//! the reader's place by it.

use std::collections::BTreeSet;

use crate::store::DiffSide;

use super::chat::{AssistantChat, ChatEntry, PromptContext, ToolStatus};
use super::code_mode::{AssistantMode, PermissionDecision, PermissionKind, PermissionPrompt};
use super::message::{CONTEXT_CLOSE, CONTEXT_OPEN};

/// What the assistant may do in [`AssistantMode::ReviewReadOnly`].
pub const MAY_DO_ASK: &str = "Cannot change files or post to GitHub";
/// What the agent may do in [`AssistantMode::Code`].
pub const MAY_DO_CODE: &str = "Asks before every change";
/// The same once the reviewer allowed edits until they leave the worktree. A few files are
/// asked about all the same ([`super::code_mode::kept_from_session`]).
pub const MAY_DO_EDITS_ALLOWED: &str = "Edits are allowed until you leave this worktree";

/// The panel while no assistant is set up: that nothing is sent, what it can do, and the way
/// to its settings.
pub const OFF_TITLE: &str = "The assistant is off. Nothing is sent anywhere.";
pub const OFF_TEXT: &str = "It can explain a hunk, check the changes against their issue and \
     suggest comments. Use an agent you already have, or an API key.";
pub const OFF_BUTTON: &str = "Set it up";
/// The panel while the assistant that is set up cannot answer yet; what is missing stands
/// under it ([`crate::assistant_setup::problem`]).
pub const NOT_READY_TITLE: &str = "The assistant is not ready.";
pub const NOT_READY_BUTTON: &str = "Open its settings";

/// The buttons of a suggested comment, and what marks it as one.
pub const ADD_SUGGESTION_LABEL: &str = "Add to review";
pub const EDIT_SUGGESTION_LABEL: &str = "Edit first";
pub const DISMISS_SUGGESTION_LABEL: &str = "Dismiss";
pub const SUGGESTED_BY: &str = "Suggested by the assistant";

/// What the footer of the panel says the assistant may do.
pub fn may_do(mode: AssistantMode, edits_allowed: bool) -> &'static str {
    match (mode, edits_allowed) {
        (AssistantMode::ReviewReadOnly, _) => MAY_DO_ASK,
        (AssistantMode::Code, false) => MAY_DO_CODE,
        (AssistantMode::Code, true) => MAY_DO_EDITS_ALLOWED,
    }
}

/// What a question is about: the file in the pane and the place in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subject {
    pub path: String,
    /// `the hunk at line 33`, `line 50`. `None` for the file as a whole.
    pub place: Option<String>,
}

impl Subject {
    /// What a question asked now would be about. `None` while no file is in the pane: then it
    /// is about the review as a whole.
    pub fn of(ctx: &PromptContext) -> Option<Self> {
        let path = ctx.focused_path.clone()?;
        let place = match (&ctx.hunk, ctx.cursor) {
            (Some((_, header)), _) if hunk_start(header).is_some() => {
                hunk_start(header).map(|line| format!("the hunk at line {line}"))
            }
            (_, Some((DiffSide::New, line))) => Some(format!("line {line}")),
            (_, Some((DiffSide::Old, line))) => Some(format!("line {line} of the old side")),
            (_, None) => None,
        };
        Some(Self { path, place })
    }

    /// What a stored question was about, from the context it was sent with
    /// ([`PromptContext::render`]).
    pub fn of_question(message: &str) -> Option<Self> {
        let context = message.trim_start().strip_prefix(CONTEXT_OPEN)?;
        let context = &context[..context.find(CONTEXT_CLOSE)?];
        let line_of = |name: &str| context.lines().find_map(|line| line.strip_prefix(name));
        let cursor = line_of("Cursor line: ").and_then(|cursor| {
            let (line, side) = cursor.split_once(' ')?;
            let side = match side {
                "(old side)" => DiffSide::Old,
                _ => DiffSide::New,
            };
            Some((side, line.parse().ok()?))
        });
        let hunk = line_of("Focused hunk: ").and_then(|hunk| {
            let (index, header) = hunk.split_once(" (")?;
            Some((
                index.parse().ok()?,
                header.trim_end_matches(')').to_string(),
            ))
        });
        Self::of(&PromptContext {
            focused_path: Some(line_of("Focused file: ")?.to_string()),
            cursor,
            hunk,
            ..PromptContext::default()
        })
    }

    /// The file's name without its folders.
    pub fn file_name(&self) -> &str {
        file_name(&self.path)
    }
}

/// The name a path ends with.
pub fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The line of the new file a hunk starts at, from its header (`@@ -30,6 +33,9 @@`).
fn hunk_start(header: &str) -> Option<u32> {
    let new = header
        .split_whitespace()
        .find_map(|w| w.strip_prefix('+'))?;
    new.split(',').next()?.parse().ok()
}

/// What the reviewer did with a suggested comment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuggestionAnswer {
    /// It is a comment of the review now.
    Added,
    Dismissed,
}

impl SuggestionAnswer {
    /// The line that stays where the suggestion was.
    pub fn sentence(self, location: &str) -> String {
        match self {
            Self::Added => format!("Added to your comments: {location}"),
            Self::Dismissed => format!("Suggestion dismissed: {location}"),
        }
    }
}

/// A row of the panel. `entry` indexes [`AssistantChat::entries`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelRow {
    Question {
        entry: usize,
    },
    Answer {
        entry: usize,
    },
    /// What the assistant did between two texts, as one line. `entry` is its first step; the
    /// steps follow as [`Self::Step`] while it is open.
    Steps {
        entry: usize,
        count: usize,
        failed: usize,
        /// The step that runs now.
        running: Option<usize>,
        open: bool,
    },
    Step {
        entry: usize,
    },
    Notice {
        entry: usize,
    },
    Error {
        entry: usize,
    },
    /// A request of the agent's that was answered, or one that waits behind the one on the
    /// card. `call` is how the call went that it was for.
    Request {
        entry: usize,
        call: Option<ToolStatus>,
    },
    /// The turn changed files. `newest` says that nothing was asked since, so the row leads to
    /// the change.
    FilesChanged {
        entry: usize,
        count: usize,
        newest: bool,
    },
    /// The suggested comment with this id, which waits for an answer.
    Suggestion {
        id: i64,
    },
    /// What became of a suggestion that was answered in this run.
    Suggested {
        id: i64,
    },
}

impl PanelRow {
    /// The key of the row in its conversation: what it is, not where it stands.
    pub fn key(self) -> String {
        match self {
            Self::Question { entry } => format!("assistant-user-{entry}"),
            Self::Answer { entry } => format!("assistant-answer-row-{entry}"),
            Self::Steps { entry, .. } => format!("assistant-steps-{entry}"),
            Self::Step { entry } => format!("assistant-tool-{entry}"),
            Self::Notice { entry } => format!("assistant-notice-{entry}"),
            Self::Error { entry } => format!("assistant-error-{entry}"),
            Self::Request { entry, .. } => format!("code-permission-entry-{entry}"),
            Self::FilesChanged { entry, .. } => format!("code-files-entry-{entry}"),
            Self::Suggestion { id } => format!("assistant-proposal-{id}"),
            Self::Suggested { id } => format!("assistant-suggested-{id}"),
        }
    }
}

/// The rows of a conversation. `open` holds the first step of each group of steps the reader
/// opened. The request on the card ([`AssistantChat::waiting_permission`]) has no row.
pub fn rows(chat: &AssistantChat, open: &BTreeSet<usize>) -> Vec<PanelRow> {
    let entries = &chat.entries;
    let mut out = Vec::with_capacity(entries.len() + chat.proposals.len());
    let mut suggestions = chat.suggestion_rows().into_iter().peekable();
    let on_card = chat.waiting_permission().map(|prompt| prompt.id);
    let newest_change = newest_change(entries);
    let mut steps: Vec<usize> = Vec::new();
    for (turn_start, turn) in turns(entries) {
        // The calls the reviewer was asked about say so in a line of their own.
        let asked: BTreeSet<&str> = turn
            .iter()
            .filter_map(|entry| match entry {
                ChatEntry::Permission { prompt, .. } => Some(prompt.tool_call_id.as_str()),
                _ => None,
            })
            .collect();
        for (offset, entry) in turn.iter().enumerate() {
            let index = turn_start + offset;
            if suggestions.peek().is_some_and(|(at, _)| *at <= index) {
                close_steps(&mut out, entries, &mut steps, open);
                while let Some((_, row)) = suggestions.next_if(|(at, _)| *at <= index) {
                    out.push(row);
                }
            }
            let row = match entry {
                ChatEntry::Tool { id, .. } => {
                    if !asked.contains(id.as_str()) {
                        steps.push(index);
                    }
                    continue;
                }
                ChatEntry::Permission {
                    prompt,
                    decision: None,
                } if on_card == Some(prompt.id) => continue,
                ChatEntry::User { .. } => PanelRow::Question { entry: index },
                ChatEntry::Assistant { .. } => PanelRow::Answer { entry: index },
                ChatEntry::Notice { .. } => PanelRow::Notice { entry: index },
                ChatEntry::Error { .. } => PanelRow::Error { entry: index },
                ChatEntry::Permission { prompt, .. } => PanelRow::Request {
                    entry: index,
                    call: turn.iter().find_map(|entry| match entry {
                        ChatEntry::Tool { id, status, .. } if *id == prompt.tool_call_id => {
                            Some(*status)
                        }
                        _ => None,
                    }),
                },
                ChatEntry::FilesModified { count } => PanelRow::FilesChanged {
                    entry: index,
                    count: *count,
                    newest: newest_change == Some(index),
                },
            };
            close_steps(&mut out, entries, &mut steps, open);
            out.push(row);
        }
        close_steps(&mut out, entries, &mut steps, open);
    }
    out.extend(suggestions.map(|(_, row)| row));
    out
}

/// The entries of each turn with the index of its first: a turn starts with a question.
fn turns(entries: &[ChatEntry]) -> impl Iterator<Item = (usize, &[ChatEntry])> {
    let mut start = 0;
    entries
        .chunk_by(|_, next| !matches!(next, ChatEntry::User { .. }))
        .map(move |turn| {
            let at = start;
            start += turn.len();
            (at, turn)
        })
}

/// The last change of files, when no question was asked since.
fn newest_change(entries: &[ChatEntry]) -> Option<usize> {
    entries
        .iter()
        .enumerate()
        .rev()
        .take_while(|(_, entry)| !matches!(entry, ChatEntry::User { .. }))
        .find(|(_, entry)| matches!(entry, ChatEntry::FilesModified { .. }))
        .map(|(index, _)| index)
}

/// Puts the steps gathered so far into one line, with the steps under it when it is open.
fn close_steps(
    out: &mut Vec<PanelRow>,
    entries: &[ChatEntry],
    steps: &mut Vec<usize>,
    open: &BTreeSet<usize>,
) {
    let Some(&first) = steps.first() else {
        return;
    };
    let status = |index: &usize| match entries.get(*index) {
        Some(ChatEntry::Tool { status, .. }) => Some(*status),
        _ => None,
    };
    let is_open = open.contains(&first);
    out.push(PanelRow::Steps {
        entry: first,
        count: steps.len(),
        failed: steps
            .iter()
            .filter(|step| status(step) == Some(ToolStatus::Failed))
            .count(),
        running: steps
            .iter()
            .rev()
            .copied()
            .find(|step| status(step) == Some(ToolStatus::Running)),
        open: is_open,
    });
    if is_open {
        out.extend(steps.iter().map(|&entry| PanelRow::Step { entry }));
    }
    steps.clear();
}

/// The line a group of steps folds into: `3 steps`, `3 steps, 1 failed`.
pub fn steps_label(count: usize, failed: usize) -> String {
    let steps = match count {
        1 => "1 step".to_string(),
        count => format!("{count} steps"),
    };
    match failed {
        0 => steps,
        failed => format!("{steps}, {failed} failed"),
    }
}

/// What an answered request says: what was asked for (`Edited client.rs`, `Edit client.rs`
/// where it was not done) and how it was answered.
pub fn request_line(
    prompt: &PermissionPrompt,
    decision: Option<PermissionDecision>,
    call: Option<ToolStatus>,
) -> (String, String) {
    let done = decision.is_some_and(PermissionDecision::allows) && call != Some(ToolStatus::Failed);
    let (did, asked) = match prompt.kind {
        PermissionKind::Edit => ("Edited", "Edit"),
        PermissionKind::Delete => ("Deleted", "Delete"),
        PermissionKind::Move => ("Moved", "Move"),
        PermissionKind::Read => ("Opened", "Open"),
        PermissionKind::Execute => ("Ran", "Run"),
        PermissionKind::Fetch => ("Fetched", "Fetch"),
        PermissionKind::Search => ("Searched", "Search"),
        PermissionKind::Other => ("Used", "Use"),
    };
    // While the call runs it is neither done nor given up.
    let word = match call {
        Some(ToolStatus::Running) => asked,
        _ if done => did,
        _ => asked,
    };
    let what = match (prompt.kind, prompt.targets.as_slice()) {
        (PermissionKind::Other, _) | (_, []) => prompt.title.clone(),
        (_, targets) => targets.join(", "),
    };
    let outcome = match (decision, call) {
        (None, _) => "Waits for your answer".to_string(),
        (Some(decision), Some(ToolStatus::Failed)) if decision.allows() => {
            format!("{}, but it failed", decision.outcome_label())
        }
        (Some(decision), _) => decision.outcome_label().to_string(),
    };
    (format!("{word} {what}"), outcome)
}

/// What a turn that changed files leaves: `1 file changed by opencode`. `agent` is its name in
/// a sentence ([`super::code_mode::agent_in_sentence`]).
pub fn files_changed_by(count: usize, agent: &str) -> String {
    let files = match count {
        1 => "1 file".to_string(),
        count => format!("{count} files"),
    };
    let agent = match agent {
        super::code_mode::UNNAMED_AGENT => "the agent",
        agent => agent,
    };
    format!("{files} changed by {agent}")
}

#[cfg(test)]
mod tests;
