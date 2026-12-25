//! Concurrent WAL SQLite review state stored in `git_common_dir/.git/glintdiff.db`.
//!
//! Invariants enforced:
//! - WAL mode + `busy_timeout` so linked worktrees, TUI, GUI, and MCP share state concurrently.
//! - Never stores API tokens or secrets (assistant conversations hold message text only).
//! - Human-owned comment resolution: agents may reply and mark comments `Addressed`, never `Resolved`.
//! - Compressed `last_reviewed_snapshot` blobs (via pure-Rust `flate2` + `zlib-rs`) for
//!   `Since Last Review Pass` interdiffs.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::MAX_FILE_BYTES;
use crate::autolinks::{self, Autolink, ImportStats, Replaced, Upsert};
use crate::comment_labels::SystemLabel;
use crate::error::{CoreError, Result};
use crate::git::{FileStats, STATS_VERSION, StatsKey};
use crate::issue_links::{
    HostPatterns, HostedRepository, LinkPatterns, MAX_HOST_PATTERNS, NotRead,
};
use crate::issues::{IssueId, IssueKind, IssueState, StateCategory, TrackerKind};
use crate::providers::{IssueInfo, PullRequestInfo};
use crate::range_marks::{SideMark, Sides, WrittenWith};
use crate::references::IssuePin;
use crate::review_scope::ReviewedHead;

const SCHEMA_VERSION: &str = "7";

/// How long a statement waits for another process that holds the database's write lock.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a write to the stored diff stats waits for that lock. The stats can always be
/// computed again, so such a write is dropped where a write of review state would wait.
const DIFF_STAT_WRITE_WAIT: Duration = Duration::from_millis(50);

/// Days stored diff stats are kept after they were last used.
const DIFF_STAT_KEEP_DAYS: i64 = 30;

/// Stats that are read have their day of last use written again only when the stored day is
/// this old, so a launch that only reads does not write.
const DIFF_STAT_TOUCH_DAYS: i64 = 7;

/// `meta` key holding the day stored diff stats were last pruned.
const DIFF_STAT_PRUNED_DAY_KEY: &str = "diff_stat_cache_pruned_day";

const DIFF_STAT_FLAG_BINARY: i64 = 1;
const DIFF_STAT_FLAG_TRUNCATED: i64 = 2;

/// Stored review status for a file or individual hunk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    #[default]
    Unreviewed,
    Reviewed,
    Flagged,
    Question,
}

impl ReviewStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unreviewed => "unreviewed",
            Self::Reviewed => "reviewed",
            Self::Flagged => "flagged",
            Self::Question => "question",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "reviewed" => Self::Reviewed,
            "flagged" => Self::Flagged,
            "question" => Self::Question,
            _ => Self::Unreviewed,
        }
    }

    /// Cycles status interactively (`Unreviewed -> Reviewed -> Flagged -> Question -> Unreviewed`).
    pub fn next(self) -> Self {
        match self {
            Self::Unreviewed => Self::Reviewed,
            Self::Reviewed => Self::Flagged,
            Self::Flagged => Self::Question,
            Self::Question => Self::Unreviewed,
        }
    }
}

/// Effective display status of a file or hunk after comparing against current diff hashes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DerivedStatus {
    Unreviewed,
    Reviewed,
    Stale,
    Flagged,
    Question,
}

impl DerivedStatus {
    pub fn is_attention_needed(self) -> bool {
        matches!(self, Self::Stale | Self::Flagged | Self::Question)
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Unreviewed => " ",
            Self::Reviewed => "✓",
            Self::Stale => "↻",
            Self::Flagged => "!",
            Self::Question => "?",
        }
    }
}

/// Review session metadata stored in `review_sessions`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSession {
    pub id: i64,
    pub branch_name: String,
    pub base_ref_override: Option<String>,
    pub merge_base_oid: Option<String>,
    pub last_head_oid: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Stored per-file review record from `file_reviews`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileReviewRecord {
    pub session_id: i64,
    pub path: String,
    pub status: ReviewStatus,
    pub net_diff_hash: String,
    pub last_reviewed_blob_oid: Option<String>,
    pub has_snapshot: bool,
    pub reviewed_at: DateTime<Utc>,
}

/// What [`ReviewStore::set_range_mark`] writes into a file's record.
#[derive(Clone, Copy, Debug)]
pub struct RecordWrite<'a> {
    pub status: ReviewStatus,
    pub net_diff_hash: &'a str,
    pub blob_oid: Option<&'a str>,
    pub snapshot: Option<&'a [u8]>,
}

/// Stored per-hunk review record from `hunk_reviews`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HunkReviewRecord {
    pub session_id: i64,
    pub path: String,
    pub hunk_hash: String,
    pub status: ReviewStatus,
    pub reviewed_at: DateTime<Utc>,
}

/// Comment anchor granularity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorKind {
    Branch,
    File,
    Hunk,
    Line,
    Range,
}

impl AnchorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Branch => "branch",
            Self::File => "file",
            Self::Hunk => "hunk",
            Self::Line => "line",
            Self::Range => "range",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "branch" => Self::Branch,
            "file" => Self::File,
            "hunk" => Self::Hunk,
            "range" => Self::Range,
            _ => Self::Line,
        }
    }
}

/// Diff side for line/range anchored comments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum DiffSide {
    Old,
    #[default]
    New,
}

impl DiffSide {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Old => "old",
            Self::New => "new",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "old" => Self::Old,
            _ => Self::New,
        }
    }
}

/// Lifecycle state of a review comment (`Open -> Addressed -> Resolved`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentState {
    #[default]
    Open,
    Addressed,
    Resolved,
}

impl CommentState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Addressed => "addressed",
            Self::Resolved => "resolved",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "addressed" => Self::Addressed,
            "resolved" => Self::Resolved,
            _ => Self::Open,
        }
    }
}

/// Author type for comment replies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorKind {
    Human,
    Agent,
    Github,
}

impl AuthorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
            Self::Github => "github",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "agent" => Self::Agent,
            "github" => Self::Github,
            _ => Self::Human,
        }
    }
}

/// A new body and label for a stored comment ([`ReviewStore::edit_comment`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentEdit {
    pub label: String,
    pub blocking: bool,
    pub body: String,
}

/// A comment as a review sent it: what [`ReviewStore::mark_comments_published`] checks a
/// stored comment still says before it locks it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedComment {
    pub id: i64,
    pub label: String,
    pub blocking: bool,
    pub body: String,
}

impl From<&ReviewComment> for PublishedComment {
    fn from(c: &ReviewComment) -> Self {
        Self {
            id: c.id,
            label: c.label.clone(),
            blocking: c.blocking,
            body: c.body.clone(),
        }
    }
}

/// What [`ReviewStore::edit_comment`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditOutcome {
    /// The body or the label changed, and `edited_at` is now.
    Edited,
    /// The edit was what the comment already said; nothing was written.
    Unchanged,
}

/// Reply attached to a review comment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentReply {
    pub id: i64,
    pub comment_id: i64,
    pub author_kind: AuthorKind,
    pub author_name: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

/// Review comment anchored to a branch, file, hunk, line, or range.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewComment {
    pub id: i64,
    pub session_id: i64,
    pub path: Option<String>,
    pub anchor_kind: AnchorKind,
    pub side: DiffSide,
    pub start_line: Option<u32>,
    pub end_line: Option<u32>,
    pub hunk_hash: Option<String>,
    /// The comment's label (`nit`), without the colon. A label that is not configured is
    /// kept as written ([`crate::comment_labels`]).
    pub label: String,
    /// Whether the comment blocks: the label's default when it was written, or what its
    /// `(blocking)` / `(non-blocking)` decoration said.
    pub blocking: bool,
    pub state: CommentState,
    pub body: String,
    pub snippet: Option<String>,
    /// Set once the comment has been published to GitHub: the review it went out in. A
    /// published comment cannot be edited in GlintDiff.
    pub github_comment_id: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Moves with every change: an edit, a reply, a change of state.
    pub updated_at: DateTime<Utc>,
    /// When the body or the label was last edited; `None` for a comment never edited.
    #[serde(default)]
    pub edited_at: Option<DateTime<Utc>>,
    /// Whether its card in the diff is folded, and since when its state is what it is
    /// ([`crate::comment_fold`]). Kept out of exports and the review tools.
    #[serde(skip)]
    pub fold: CardFold,
    pub replies: Vec<CommentReply>,
}

/// What the card of a comment in the diff needs beyond the comment: whether the reviewer
/// folded or opened it by hand, and when its state last changed. Read by
/// [`crate::comment_fold`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CardFold {
    /// `Some(true)` folded by hand, `Some(false)` opened by hand, `None` as its state has it.
    /// A change of state clears it.
    pub collapsed: Option<bool>,
    /// When the comment's state last changed; `None` for one never changed (or changed
    /// before this was recorded).
    pub state_changed_at: Option<DateTime<Utc>>,
}

/// Canned comments on `path` as a whole for headless scenes and tests: an open one, and one an
/// agent answered and marked addressed. Nothing is stored, and their ids are negative, which
/// no stored comment's is, so an action on one of them changes nothing.
#[doc(hidden)]
pub fn sample_file_comments(path: &str) -> Vec<ReviewComment> {
    let at = crate::comment_time::sample_written_at();
    let comment = |id: i64, tag: SystemLabel, state: CommentState, body: &str| ReviewComment {
        id,
        session_id: 0,
        path: Some(path.to_string()),
        anchor_kind: AnchorKind::File,
        side: DiffSide::New,
        start_line: None,
        end_line: None,
        hunk_hash: None,
        label: tag.as_str().to_string(),
        blocking: tag.blocks(),
        state,
        body: body.to_string(),
        snippet: None,
        github_comment_id: None,
        created_at: at,
        updated_at: at,
        edited_at: None,
        fold: Default::default(),
        replies: Vec::new(),
    };
    let mut answered = comment(
        -2,
        SystemLabel::Change,
        CommentState::Addressed,
        "Please export this at twice the size as well.",
    );
    // Opened by hand, so the scenes that show what a card holds show its reply.
    answered.fold.collapsed = Some(false);
    answered.replies.push(CommentReply {
        id: -1,
        comment_id: answered.id,
        author_kind: AuthorKind::Agent,
        author_name: "assistant".to_string(),
        body: "Added in the next commit.".to_string(),
        created_at: at,
    });
    vec![
        comment(
            -1,
            SystemLabel::Question,
            CommentState::Open,
            "Is this the final artwork, or a placeholder?",
        ),
        answered,
    ]
}

/// Canned comments on `path` for the scenes of editing: one written two hours before
/// [`crate::comment_time::sample_clock`] and edited half an hour before it, and one that was
/// published to GitHub and cannot be edited, with a reply. Nothing is stored, and their ids
/// are negative, like [`sample_file_comments`].
#[doc(hidden)]
pub fn sample_edit_comments(path: &str) -> Vec<ReviewComment> {
    let mut comments = sample_file_comments(path);
    let edited = &mut comments[0];
    edited.label = SystemLabel::Change.as_str().to_string();
    edited.blocking = true;
    edited.body = "Export this at twice the size as well, or the icon blurs on Retina.".into();
    edited.edited_at =
        Some(crate::comment_time::sample_written_at() + chrono::Duration::minutes(90));
    let published = &mut comments[1];
    published.state = CommentState::Open;
    published.github_comment_id =
        Some("https://github.com/acme/platform/pull/7#pullrequestreview-1".into());
    comments
}

/// A canned suggestion of the assistant's for line `line` of `path`, for the scenes. Nothing is
/// stored, and its id is negative, like [`sample_file_comments`].
#[doc(hidden)]
pub fn sample_suggestion(path: &str, line: u32) -> CommentProposal {
    CommentProposal {
        id: -1,
        session_id: 0,
        path: Some(path.to_string()),
        anchor_kind: AnchorKind::Line,
        side: DiffSide::New,
        start_line: Some(line),
        end_line: Some(line),
        hunk_hash: None,
        label: SystemLabel::Question.as_str().to_string(),
        blocking: false,
        body: "Should a value over the limit be an error here? The caller cannot tell that \
               `min` was applied."
            .to_string(),
        snippet: None,
        author_name: "assistant".to_string(),
        state: ProposalState::Pending,
        comment_id: None,
        created_at: crate::comment_time::sample_written_at(),
    }
}

/// Canned comments on `path` whose bodies are Markdown, for scenes and tests of how a body is
/// drawn: a list, code, an alert and a reference in the comment, a code block in the agent's
/// reply. Nothing is stored, and their ids are negative, like [`sample_file_comments`].
#[doc(hidden)]
pub fn sample_markdown_comments(path: &str) -> Vec<ReviewComment> {
    let at = crate::comment_time::sample_written_at();
    let mut comment = ReviewComment {
        id: -3,
        session_id: 0,
        path: Some(path.to_string()),
        anchor_kind: AnchorKind::File,
        side: DiffSide::New,
        start_line: None,
        end_line: None,
        hunk_hash: None,
        label: "change".to_string(),
        blocking: false,
        state: CommentState::Addressed,
        body: SAMPLE_MARKDOWN_COMMENT.to_string(),
        snippet: None,
        github_comment_id: None,
        created_at: at,
        edited_at: None,
        fold: Default::default(),
        updated_at: at,
        replies: Vec::new(),
    };
    comment.replies.push(CommentReply {
        id: -3,
        comment_id: comment.id,
        author_kind: AuthorKind::Agent,
        author_name: "assistant".to_string(),
        body:
            "Renamed in the next commit:\n\n```rust\npub fn parse_config(text: &str) -> Config\n```"
                .to_string(),
        created_at: at,
    });
    // Opened by hand: the scenes and tests of how a body is drawn need it open.
    comment.fold.collapsed = Some(false);
    vec![comment]
}

/// Canned comments on `path` for the scenes of folded cards: an open one, one an agent marked
/// addressed with its reply, and one the reviewer resolved that an agent answered afterwards,
/// whose folded card says so. Nothing is stored, and their ids are negative, like
/// [`sample_file_comments`].
#[doc(hidden)]
pub fn sample_folded_comments(path: &str) -> Vec<ReviewComment> {
    let at = crate::comment_time::sample_written_at();
    let mut comments = sample_file_comments(path);
    let addressed = &mut comments[1];
    addressed.fold = CardFold {
        collapsed: None,
        state_changed_at: Some(at + chrono::Duration::minutes(20)),
    };
    let mut resolved = comments[0].clone();
    resolved.id = -4;
    resolved.label = SystemLabel::Nit.as_str().to_string();
    resolved.blocking = false;
    resolved.state = CommentState::Resolved;
    resolved.body = "Trailing whitespace on the last line.\nThe linter flags it.".into();
    resolved.fold.state_changed_at = Some(at + chrono::Duration::minutes(30));
    resolved.replies.push(CommentReply {
        id: -4,
        comment_id: resolved.id,
        author_kind: AuthorKind::Agent,
        author_name: "assistant".to_string(),
        body: "The formatter keeps adding it back; see the editor settings.".to_string(),
        created_at: at + chrono::Duration::minutes(45),
    });
    comments.push(resolved);
    comments
}

/// Canned comments anchored in each way a list says where a comment is: on line `line` of
/// `path`, on a range of its old side, on `path` as a whole, on the branch, and on a file
/// that is not among any review's changes. For the scenes of the Comments tab. Nothing is
/// stored, and their ids are negative, like [`sample_file_comments`].
#[doc(hidden)]
pub fn sample_located_comments(path: &str, line: u32) -> Vec<ReviewComment> {
    let at = crate::comment_time::sample_written_at();
    let comment = |id: i64,
                   path: Option<&str>,
                   (anchor_kind, side): (AnchorKind, DiffSide),
                   lines: Option<(u32, u32)>,
                   tag: SystemLabel,
                   body: &str| ReviewComment {
        id,
        session_id: 0,
        path: path.map(str::to_string),
        anchor_kind,
        side,
        start_line: lines.map(|l| l.0),
        end_line: lines.map(|l| l.1),
        hunk_hash: None,
        label: tag.as_str().to_string(),
        blocking: tag.blocks(),
        state: CommentState::Open,
        body: body.to_string(),
        snippet: None,
        github_comment_id: None,
        edited_at: None,
        fold: Default::default(),
        created_at: at,
        updated_at: at,
        replies: Vec::new(),
    };
    let new_line = (AnchorKind::Line, DiffSide::New);
    vec![
        comment(
            -21,
            Some(path),
            new_line,
            Some((line, line)),
            SystemLabel::Blocker,
            "This can overflow for large inputs.",
        ),
        comment(
            -22,
            Some(path),
            (AnchorKind::Range, DiffSide::Old),
            Some((line, line + 2)),
            SystemLabel::Question,
            "Why did these lines go?",
        ),
        comment(
            -23,
            Some(path),
            (AnchorKind::File, DiffSide::New),
            None,
            SystemLabel::Nit,
            "The module docs could say what this file is for.",
        ),
        comment(
            -24,
            Some("src/removed_since.rs"),
            new_line,
            Some((12, 12)),
            SystemLabel::Change,
            "The file this was on is not among the changes any more.",
        ),
        comment(
            -25,
            None,
            (AnchorKind::Branch, DiffSide::New),
            None,
            SystemLabel::Change,
            "Split this branch before it is merged.",
        ),
    ]
}

const SAMPLE_MARKDOWN_COMMENT: &str = "\
Rename `parse` to `parse_config`:

- it reads the file **and** checks it
- see [the guide](https://example.com/guide)

> [!WARNING]
> Plugins still call the old name; see #37.";

/// Input payload for creating a new review comment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewComment {
    pub session_id: i64,
    pub path: Option<String>,
    pub anchor_kind: AnchorKind,
    pub side: DiffSide,
    pub start_line: Option<u32>,
    pub end_line: Option<u32>,
    pub hunk_hash: Option<String>,
    /// The comment's label (`nit`), without the colon. A label that is not configured is
    /// kept as written ([`crate::comment_labels`]).
    pub label: String,
    /// Whether the comment blocks: the label's default when it was written, or what its
    /// `(blocking)` / `(non-blocking)` decoration said.
    pub blocking: bool,
    pub body: String,
    pub snippet: Option<String>,
}

/// Decision state of an agent-proposed draft comment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalState {
    /// Waiting for the reviewer to accept or dismiss it.
    #[default]
    Pending,
    /// Promoted to a local review comment by the reviewer.
    Accepted,
    /// Rejected by the reviewer.
    Dismissed,
}

impl ProposalState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Accepted => "accepted",
            Self::Dismissed => "dismissed",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "accepted" => Self::Accepted,
            "dismissed" => Self::Dismissed,
            _ => Self::Pending,
        }
    }
}

/// Draft review comment suggested by an agent. It becomes a real [`ReviewComment`] only when
/// the reviewer accepts it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentProposal {
    pub id: i64,
    pub session_id: i64,
    pub path: Option<String>,
    pub anchor_kind: AnchorKind,
    pub side: DiffSide,
    pub start_line: Option<u32>,
    pub end_line: Option<u32>,
    pub hunk_hash: Option<String>,
    /// The comment's label (`nit`), without the colon. A label that is not configured is
    /// kept as written ([`crate::comment_labels`]).
    pub label: String,
    /// Whether the comment blocks: the label's default when it was written, or what its
    /// `(blocking)` / `(non-blocking)` decoration said.
    pub blocking: bool,
    pub body: String,
    pub snippet: Option<String>,
    pub author_name: String,
    pub state: ProposalState,
    /// Review comment created when the proposal was accepted.
    pub comment_id: Option<i64>,
    pub created_at: DateTime<Utc>,
}

impl CommentProposal {
    /// `path:line` (or `path`, or `(branch)`) label for the proposal's anchor.
    pub fn location(&self) -> String {
        match (self.path.as_deref(), self.start_line) {
            (Some(path), Some(line)) => format!("{path}:{line}"),
            (Some(path), None) => path.to_string(),
            _ => "(branch)".to_string(),
        }
    }
}

/// Which of the assistant's conversations a message belongs to. Each is a table of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Conversation {
    /// The read-only assistant (`Ask`): `assistant_messages`.
    Ask,
    /// Code Mode: `assistant_code_messages`.
    Code,
}

impl Conversation {
    fn table(self) -> &'static str {
        match self {
            Self::Ask => "assistant_messages",
            Self::Code => "assistant_code_messages",
        }
    }
}

/// One persisted assistant conversation message (`content_json` holds message text and tool
/// activity, never credentials).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredAssistantMessage {
    pub id: i64,
    pub role: String,
    pub content_json: String,
    pub created_at: DateTime<Utc>,
}

/// Derived hunk-level review summary for a single file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHunkProgress {
    pub total_hunks: usize,
    pub reviewed_hunks: usize,
    pub stale_hunks: usize,
    pub flagged_hunks: usize,
    pub question_hunks: usize,
}

/// Embedded WAL SQLite store backed by `<git_common_dir>/glintdiff.db`.
pub struct ReviewStore {
    conn: Connection,
}

impl ReviewStore {
    /// Opens (or creates) the SQLite database at `path` with WAL mode and `busy_timeout`.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::configure_and_migrate(conn)
    }

    /// Opens an in-memory SQLite store (useful for tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::configure_and_migrate(conn)
    }

    /// Standard database path inside `git_common_dir` (`.git/glintdiff.db`).
    pub fn default_db_path(git_common_dir: &Path) -> std::path::PathBuf {
        git_common_dir.join("glintdiff.db")
    }

    fn configure_and_migrate(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            ",
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;

        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS review_sessions (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                branch_name TEXT NOT NULL UNIQUE,
                base_ref_override TEXT,
                merge_base_oid TEXT,
                last_head_oid TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS file_reviews (
                session_id INTEGER NOT NULL REFERENCES review_sessions(id) ON DELETE CASCADE,
                path TEXT NOT NULL,
                status TEXT NOT NULL,
                net_diff_hash TEXT NOT NULL,
                last_reviewed_blob_oid TEXT,
                last_reviewed_snapshot BLOB,
                reviewed_at TEXT NOT NULL,
                PRIMARY KEY (session_id, path)
            );

            CREATE TABLE IF NOT EXISTS hunk_reviews (
                session_id INTEGER NOT NULL REFERENCES review_sessions(id) ON DELETE CASCADE,
                path TEXT NOT NULL,
                hunk_hash TEXT NOT NULL,
                status TEXT NOT NULL,
                reviewed_at TEXT NOT NULL,
                PRIMARY KEY (session_id, path, hunk_hash)
            );

            CREATE TABLE IF NOT EXISTS review_comments (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id INTEGER NOT NULL REFERENCES review_sessions(id) ON DELETE CASCADE,
                path TEXT,
                anchor_kind TEXT NOT NULL,
                side TEXT NOT NULL,
                start_line INTEGER,
                end_line INTEGER,
                hunk_hash TEXT,
                tag TEXT NOT NULL,
                state TEXT NOT NULL,
                body TEXT NOT NULL,
                snippet TEXT,
                github_comment_id TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_review_comments_session_path
                ON review_comments(session_id, path);

            CREATE TABLE IF NOT EXISTS comment_replies (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                comment_id INTEGER NOT NULL REFERENCES review_comments(id) ON DELETE CASCADE,
                author_kind TEXT NOT NULL,
                author_name TEXT NOT NULL,
                body TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_comment_replies_comment_id
                ON comment_replies(comment_id);

            CREATE TABLE IF NOT EXISTS pr_cache (
                session_id INTEGER PRIMARY KEY REFERENCES review_sessions(id) ON DELETE CASCADE,
                provider TEXT NOT NULL,
                pr_number INTEGER NOT NULL,
                url TEXT NOT NULL,
                title TEXT NOT NULL,
                body TEXT NOT NULL,
                base_ref TEXT NOT NULL,
                head_ref TEXT NOT NULL DEFAULT '',
                state TEXT NOT NULL,
                checks_json TEXT NOT NULL,
                threads_json TEXT NOT NULL,
                fetched_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS comment_proposals (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id INTEGER NOT NULL REFERENCES review_sessions(id) ON DELETE CASCADE,
                path TEXT,
                anchor_kind TEXT NOT NULL,
                side TEXT NOT NULL,
                start_line INTEGER,
                end_line INTEGER,
                hunk_hash TEXT,
                tag TEXT NOT NULL,
                body TEXT NOT NULL,
                snippet TEXT,
                author_name TEXT NOT NULL,
                state TEXT NOT NULL,
                comment_id INTEGER,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_comment_proposals_session_state
                ON comment_proposals(session_id, state);

            CREATE TABLE IF NOT EXISTS assistant_messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id INTEGER NOT NULL REFERENCES review_sessions(id) ON DELETE CASCADE,
                role TEXT NOT NULL,
                content_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_assistant_messages_session
                ON assistant_messages(session_id, id);

            CREATE TABLE IF NOT EXISTS issue_cache (
                issue_key TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
                url TEXT NOT NULL,
                title TEXT NOT NULL,
                status TEXT NOT NULL,
                description_md TEXT NOT NULL,
                acceptance_criteria_md TEXT,
                linked_docs_json TEXT NOT NULL,
                fetched_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS issues (
                tracker TEXT NOT NULL,
                host TEXT NOT NULL COLLATE NOCASE,
                scope TEXT NOT NULL COLLATE NOCASE,
                issue_key TEXT NOT NULL COLLATE NOCASE,
                display_key TEXT NOT NULL,
                url TEXT NOT NULL,
                title TEXT NOT NULL,
                state_category TEXT NOT NULL,
                state_name TEXT NOT NULL,
                kind TEXT NOT NULL,
                description_md TEXT NOT NULL,
                acceptance_criteria_md TEXT,
                details_json TEXT NOT NULL,
                fetched_at TEXT NOT NULL,
                PRIMARY KEY (tracker, host, scope, issue_key)
            );

            CREATE INDEX IF NOT EXISTS idx_issues_display_key
                ON issues(display_key COLLATE NOCASE);

            CREATE TABLE IF NOT EXISTS autolinks (
                key_prefix TEXT PRIMARY KEY COLLATE NOCASE,
                url_template TEXT NOT NULL,
                is_alphanumeric INTEGER NOT NULL DEFAULT 1
            );

            CREATE TABLE IF NOT EXISTS host_autolinks (
                host TEXT NOT NULL COLLATE NOCASE,
                repository TEXT NOT NULL COLLATE NOCASE,
                key_prefix TEXT NOT NULL COLLATE NOCASE,
                url_template TEXT NOT NULL,
                is_alphanumeric INTEGER NOT NULL DEFAULT 1,
                PRIMARY KEY (host, repository, key_prefix)
            );

            CREATE TABLE IF NOT EXISTS host_autolink_reads (
                host TEXT NOT NULL COLLATE NOCASE,
                repository TEXT NOT NULL COLLATE NOCASE,
                host_name TEXT NOT NULL,
                shown_as TEXT NOT NULL,
                left_out INTEGER NOT NULL DEFAULT 0,
                read_at TEXT,
                not_shown TEXT,
                cut INTEGER NOT NULL DEFAULT 0,
                not_read TEXT,
                not_read_at TEXT,
                PRIMARY KEY (host, repository)
            );

            CREATE TABLE IF NOT EXISTS session_issue_pins (
                session_id INTEGER PRIMARY KEY REFERENCES review_sessions(id) ON DELETE CASCADE,
                mode TEXT NOT NULL,
                issue_key TEXT
            );

            CREATE TABLE IF NOT EXISTS reviewed_heads (
                session_id INTEGER NOT NULL REFERENCES review_sessions(id) ON DELETE CASCADE,
                head_oid TEXT NOT NULL,
                merge_base_oid TEXT,
                started_at INTEGER NOT NULL,
                finished_at INTEGER,
                published INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (session_id, head_oid)
            );

            CREATE TABLE IF NOT EXISTS range_marks (
                session_id INTEGER NOT NULL REFERENCES review_sessions(id) ON DELETE CASCADE,
                path TEXT NOT NULL,
                mark_json TEXT NOT NULL,
                PRIMARY KEY (session_id, path)
            );

            CREATE TABLE IF NOT EXISTS diff_stat_cache (
                version INTEGER NOT NULL,
                path TEXT NOT NULL,
                old_oid BLOB NOT NULL,
                new_oid BLOB NOT NULL,
                variant INTEGER NOT NULL,
                additions INTEGER NOT NULL,
                deletions INTEGER NOT NULL,
                flags INTEGER NOT NULL,
                old_size INTEGER NOT NULL,
                new_size INTEGER NOT NULL,
                net_diff_hash BLOB NOT NULL,
                used_day INTEGER NOT NULL,
                PRIMARY KEY (version, path, old_oid, new_oid, variant)
            ) WITHOUT ROWID;
            ",
        )?;

        add_label_columns(&conn)?;
        add_edited_at_column(&conn)?;
        add_fold_columns(&conn)?;
        add_discussion_column(&conn)?;
        add_issue_pin_columns(&conn)?;
        add_merge_base_column(&conn)?;
        add_host_read_columns(&conn)?;
        copy_issue_cache(&conn)?;
        add_assistant_code_messages(&conn)?;

        conn.execute(
            "INSERT INTO meta(key, value) VALUES ('schema_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![SCHEMA_VERSION],
        )?;

        Ok(Self { conn })
    }

    /// Reads the stored stats of `keys`, in their order: `None` for no key and for a key with
    /// nothing stored.
    ///
    /// Never an error. Stats can be computed again, so whatever cannot be read (a row that
    /// is not what this version wrote, a database that is locked or damaged) reads as nothing
    /// stored.
    pub fn get_diff_stats(&self, keys: &[Option<StatsKey>]) -> Vec<Option<FileStats>> {
        self.get_diff_stats_on(keys, today())
    }

    fn get_diff_stats_on(&self, keys: &[Option<StatsKey>], today: i64) -> Vec<Option<FileStats>> {
        let mut out: Vec<Option<FileStats>> = vec![None; keys.len()];
        if keys.iter().all(Option::is_none) {
            return out;
        }
        // One read transaction for all lookups: one consistent view, and no lock taken and
        // released per key.
        let tx = self.conn.unchecked_transaction().ok();
        let mut aged: Vec<&StatsKey> = Vec::new();
        {
            let Ok(mut stmt) = self.conn.prepare_cached(
                "SELECT additions, deletions, flags, old_size, new_size, net_diff_hash, used_day
                 FROM diff_stat_cache
                 WHERE version = ?1 AND path = ?2 AND old_oid = ?3 AND new_oid = ?4 AND variant = ?5",
            ) else {
                return out;
            };
            for (slot, key) in out.iter_mut().zip(keys) {
                let Some(key) = key else {
                    continue;
                };
                let Some((old_oid, new_oid)) = diff_stat_key_ids(key) else {
                    continue;
                };
                let row = stmt
                    .query_row(
                        params![STATS_VERSION, key.path, old_oid, new_oid, key.exact_rename],
                        |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, i64>(1)?,
                                row.get::<_, i64>(2)?,
                                row.get::<_, i64>(3)?,
                                row.get::<_, i64>(4)?,
                                row.get::<_, Vec<u8>>(5)?,
                                row.get::<_, i64>(6)?,
                            ))
                        },
                    )
                    .ok();
                let Some((additions, deletions, flags, old_size, new_size, hash, used_day)) = row
                else {
                    continue;
                };
                let Some(stats) =
                    diff_stat_from_row(additions, deletions, flags, old_size, new_size, &hash)
                else {
                    continue;
                };
                *slot = Some(stats);
                if used_day < today - DIFF_STAT_TOUCH_DAYS {
                    aged.push(key);
                }
            }
        }
        drop(tx);

        if !aged.is_empty() {
            self.quick_write(|conn| {
                let mut stmt = conn.prepare_cached(
                    "UPDATE diff_stat_cache SET used_day = ?1
                     WHERE version = ?2 AND path = ?3 AND old_oid = ?4 AND new_oid = ?5 AND variant = ?6",
                )?;
                for key in aged {
                    if let Some((old_oid, new_oid)) = diff_stat_key_ids(key) {
                        stmt.execute(params![
                            today,
                            STATS_VERSION,
                            key.path,
                            old_oid,
                            new_oid,
                            key.exact_rename
                        ])?;
                    }
                }
                Ok(())
            });
        }
        out
    }

    /// Stores computed stats under their keys and returns how many were written.
    ///
    /// Best effort, never an error: when another process holds the write lock for longer than
    /// a moment, or the database cannot be written, nothing is stored and 0 is returned. The
    /// stats are then computed again next time. A stored row is a pure function of its key, so
    /// two processes storing the same key store the same row.
    ///
    /// Once a day this also deletes stats that were not used for `DIFF_STAT_KEEP_DAYS` days.
    /// It touches this one table (and the day it ran in `meta`), never review state.
    pub fn put_diff_stats(&self, entries: &[(StatsKey, FileStats)]) -> usize {
        self.put_diff_stats_on(entries, today())
    }

    fn put_diff_stats_on(&self, entries: &[(StatsKey, FileStats)], today: i64) -> usize {
        if entries.is_empty() {
            return 0;
        }
        self.quick_write(|conn| {
            let mut written = 0usize;
            {
                let mut stmt = conn.prepare_cached(
                    "INSERT OR REPLACE INTO diff_stat_cache
                        (version, path, old_oid, new_oid, variant, additions, deletions, flags,
                         old_size, new_size, net_diff_hash, used_day)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                )?;
                for (key, stats) in entries {
                    let (Some((old_oid, new_oid)), Some(row)) =
                        (diff_stat_key_ids(key), diff_stat_to_row(stats))
                    else {
                        continue;
                    };
                    let (additions, deletions, flags, old_size, new_size, hash) = row;
                    written += stmt.execute(params![
                        STATS_VERSION,
                        key.path,
                        old_oid,
                        new_oid,
                        key.exact_rename,
                        additions,
                        deletions,
                        flags,
                        old_size,
                        new_size,
                        hash,
                        today
                    ])?;
                }
            }
            let pruned_day: Option<String> = conn
                .query_row(
                    "SELECT value FROM meta WHERE key = ?1",
                    params![DIFF_STAT_PRUNED_DAY_KEY],
                    |row| row.get(0),
                )
                .optional()?;
            if pruned_day.as_deref() != Some(today.to_string().as_str()) {
                conn.execute(
                    "DELETE FROM diff_stat_cache WHERE used_day < ?1",
                    params![today - DIFF_STAT_KEEP_DAYS],
                )?;
                conn.execute(
                    "INSERT INTO meta(key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![DIFF_STAT_PRUNED_DAY_KEY, today.to_string()],
                )?;
            }
            Ok(written)
        })
        .unwrap_or(0)
    }

    /// Runs `work` in a write transaction that gives up after `DIFF_STAT_WRITE_WAIT` when
    /// another process holds the write lock, instead of waiting as long as review state does.
    /// `None` when the lock was not free or `work` failed; nothing is written then.
    fn quick_write<T>(&self, work: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Option<T> {
        let _ = self.conn.busy_timeout(DIFF_STAT_WRITE_WAIT);
        let result = self
            .conn
            .execute_batch("BEGIN IMMEDIATE")
            .and_then(|()| {
                let done = work(&self.conn).and_then(|value| {
                    self.conn.execute_batch("COMMIT")?;
                    Ok(value)
                });
                if done.is_err() {
                    let _ = self.conn.execute_batch("ROLLBACK");
                }
                done
            })
            .ok();
        let _ = self.conn.busy_timeout(BUSY_TIMEOUT);
        result
    }

    /// Gets or creates the review session for `branch_name`, updating its latest OIDs.
    pub fn ensure_session(
        &self,
        branch_name: &str,
        merge_base_oid: Option<&str>,
        head_oid: Option<&str>,
    ) -> Result<ReviewSession> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO review_sessions (branch_name, merge_base_oid, last_head_oid, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?4)
             ON CONFLICT(branch_name) DO UPDATE SET
                merge_base_oid = COALESCE(excluded.merge_base_oid, review_sessions.merge_base_oid),
                last_head_oid = COALESCE(excluded.last_head_oid, review_sessions.last_head_oid),
                updated_at = excluded.updated_at",
            params![branch_name, merge_base_oid, head_oid, now],
        )?;

        self.get_session_by_branch(branch_name)?
            .ok_or_else(|| CoreError::NotFound(format!("session for branch {branch_name}")))
    }

    /// Fetches a review session by branch name, if one exists.
    pub fn get_session_by_branch(&self, branch_name: &str) -> Result<Option<ReviewSession>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, branch_name, base_ref_override, merge_base_oid, last_head_oid, created_at, updated_at
             FROM review_sessions WHERE branch_name = ?1",
        )?;
        stmt.query_row(params![branch_name], |row| {
            Ok(ReviewSession {
                id: row.get(0)?,
                branch_name: row.get(1)?,
                base_ref_override: row.get(2)?,
                merge_base_oid: row.get(3)?,
                last_head_oid: row.get(4)?,
                created_at: parse_ts(&row.get::<_, String>(5)?),
                updated_at: parse_ts(&row.get::<_, String>(6)?),
            })
        })
        .optional()
        .map_err(Into::into)
    }

    /// Records that files of the session's review were marked reviewed at `head_oid`, which was
    /// compared with `merge_base_oid`.
    pub fn note_head_started(
        &self,
        session_id: i64,
        head_oid: &str,
        merge_base_oid: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO reviewed_heads (session_id, head_oid, merge_base_oid, started_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(session_id, head_oid) DO NOTHING",
            params![
                session_id,
                head_oid,
                merge_base_oid,
                Utc::now().timestamp_millis()
            ],
        )?;
        Ok(())
    }

    /// Records that the session's review of `head_oid` is finished: every file was marked at
    /// it or, with `published`, its review went out. A head finished before keeps its time
    /// until its review is published.
    pub fn note_head_finished(
        &self,
        session_id: i64,
        head_oid: &str,
        merge_base_oid: Option<&str>,
        published: bool,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO reviewed_heads
                (session_id, head_oid, merge_base_oid, started_at, finished_at, published)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5)
             ON CONFLICT(session_id, head_oid) DO UPDATE SET
                merge_base_oid = COALESCE(excluded.merge_base_oid, reviewed_heads.merge_base_oid),
                finished_at = CASE
                    WHEN excluded.published OR reviewed_heads.finished_at IS NULL
                    THEN excluded.finished_at ELSE reviewed_heads.finished_at END,
                published = reviewed_heads.published OR excluded.published",
            params![
                session_id,
                head_oid,
                merge_base_oid,
                Utc::now().timestamp_millis(),
                published
            ],
        )?;
        Ok(())
    }

    /// The review of `head_oid` goes on: a mark that finished it was taken back. A published
    /// review stays one.
    pub fn note_head_unfinished(&self, session_id: i64, head_oid: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE reviewed_heads SET finished_at = NULL
             WHERE session_id = ?1 AND head_oid = ?2 AND NOT published",
            params![session_id, head_oid],
        )?;
        Ok(())
    }

    /// The heads the session's review was done at ([`crate::review_scope::since_which_head`]).
    pub fn reviewed_heads(&self, session_id: i64) -> Result<Vec<ReviewedHead>> {
        let mut stmt = self.conn.prepare(
            "SELECT head_oid, merge_base_oid, started_at, finished_at, published
             FROM reviewed_heads WHERE session_id = ?1 ORDER BY rowid",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok(ReviewedHead {
                oid: row.get(0)?,
                merge_base: row.get(1)?,
                started_at: row.get(2)?,
                finished_at: row.get(3)?,
                published: row.get(4)?,
            })
        })?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    /// What is stored beside the records of a range's files, by path
    /// ([`crate::range_marks`]). A row that cannot be read counts as none. Whether one still
    /// belongs to its file's record is for the caller to check ([`SideMark::belongs_to`]).
    pub fn list_side_marks(&self, session_id: i64) -> Result<HashMap<String, SideMark>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, mark_json FROM range_marks WHERE session_id = ?1")?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok((row.get::<_, String>(0)?, side_mark_from_row(row, 1)?))
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let (path, mark) = row?;
            out.extend(mark.map(|mark| (path, mark)));
        }
        Ok(out)
    }

    /// The row of [`Self::list_side_marks`] for one file.
    pub fn side_mark(&self, session_id: i64, path: &str) -> Result<Option<SideMark>> {
        let mark = self
            .conn
            .prepare_cached(
                "SELECT mark_json FROM range_marks WHERE session_id = ?1 AND path = ?2",
            )?
            .query_row(params![session_id, path], |row| side_mark_from_row(row, 0))
            .optional()?;
        Ok(mark.flatten())
    }

    /// Runs `change` in one transaction: all it writes is stored or nothing, and nobody else
    /// writes between what it reads and what it writes.
    ///
    /// The write lock is taken first, waiting out `busy_timeout`. A transaction that starts
    /// with a read fails at once when another process writes meanwhile.
    pub(crate) fn write<T>(&self, change: impl FnOnce() -> Result<T>) -> Result<T> {
        if !self.conn.is_autocommit() {
            // Part of a change that is being written.
            return change();
        }
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let done = change()?;
        tx.commit()?;
        Ok(done)
    }

    /// Stores a mark of a file in a review of a range: its record, when there is one to write,
    /// and what is kept beside it, both or neither.
    pub fn set_range_mark(
        &self,
        session_id: i64,
        path: &str,
        record: Option<&RecordWrite<'_>>,
        side: &SideMark,
    ) -> Result<()> {
        self.write(|| {
            if let Some(record) = record {
                self.set_file_review(
                    session_id,
                    path,
                    record.status,
                    record.net_diff_hash,
                    record.blob_oid,
                    record.snapshot,
                )?;
            }
            if side.is_empty() {
                self.conn.execute(
                    "DELETE FROM range_marks WHERE session_id = ?1 AND path = ?2",
                    params![session_id, path],
                )?;
                return Ok(());
            }
            let written_with = self.file_review(session_id, path)?;
            let side = SideMark {
                written_with: written_with.as_ref().map(WrittenWith::of),
                ..side.clone()
            };
            self.conn.execute(
                "INSERT INTO range_marks (session_id, path, mark_json) VALUES (?1, ?2, ?3)
                 ON CONFLICT(session_id, path) DO UPDATE SET mark_json = excluded.mark_json",
                params![session_id, path, serde_json::to_string(&side)?],
            )?;
            Ok(())
        })
    }

    /// Saves or clears a per-branch base ref override.
    pub fn set_base_ref_override(&self, session_id: i64, base_ref: Option<&str>) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE review_sessions SET base_ref_override = ?1, updated_at = ?2 WHERE id = ?3",
            params![base_ref, now, session_id],
        )?;
        Ok(())
    }

    /// Records the review status of a whole file, optionally storing a compressed snapshot
    /// for `Since Last Review Pass` interdiffs.
    pub fn set_file_review(
        &self,
        session_id: i64,
        path: &str,
        status: ReviewStatus,
        net_diff_hash: &str,
        blob_oid: Option<&str>,
        snapshot_bytes: Option<&[u8]>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let compressed = match snapshot_bytes {
            Some(bytes) if bytes.len() <= MAX_FILE_BYTES => Some(compress_snapshot(bytes)?),
            _ => None,
        };
        self.conn.execute(
            "INSERT INTO file_reviews
                (session_id, path, status, net_diff_hash, last_reviewed_blob_oid, last_reviewed_snapshot, reviewed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(session_id, path) DO UPDATE SET
                status = excluded.status,
                net_diff_hash = excluded.net_diff_hash,
                last_reviewed_blob_oid = COALESCE(excluded.last_reviewed_blob_oid, file_reviews.last_reviewed_blob_oid),
                last_reviewed_snapshot = COALESCE(excluded.last_reviewed_snapshot, file_reviews.last_reviewed_snapshot),
                reviewed_at = excluded.reviewed_at",
            params![
                session_id,
                path,
                status.as_str(),
                net_diff_hash,
                blob_oid,
                compressed,
                now
            ],
        )?;
        Ok(())
    }

    /// Loads all `file_reviews` records for a session, keyed by path.
    pub fn list_file_reviews(&self, session_id: i64) -> Result<HashMap<String, FileReviewRecord>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {FILE_REVIEW_COLUMNS} FROM file_reviews WHERE session_id = ?1"
        ))?;
        let rows = stmt.query_map(params![session_id], file_review_from_row)?;
        let mut map = HashMap::new();
        for row in rows {
            let rec = row?;
            map.insert(rec.path.clone(), rec);
        }
        Ok(map)
    }

    /// The `file_reviews` record of one file.
    pub fn file_review(&self, session_id: i64, path: &str) -> Result<Option<FileReviewRecord>> {
        self.conn
            .prepare_cached(&format!(
                "SELECT {FILE_REVIEW_COLUMNS} FROM file_reviews
                 WHERE session_id = ?1 AND path = ?2"
            ))?
            .query_row(params![session_id, path], file_review_from_row)
            .optional()
            .map_err(Into::into)
    }

    /// Loads and decompresses the last-reviewed blob snapshot for `path`, if stored.
    pub fn load_file_snapshot(&self, session_id: i64, path: &str) -> Result<Option<Vec<u8>>> {
        let raw: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT last_reviewed_snapshot FROM file_reviews WHERE session_id = ?1 AND path = ?2",
                params![session_id, path],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        match raw {
            Some(bytes) => Ok(Some(decompress_snapshot(&bytes)?)),
            None => Ok(None),
        }
    }

    /// Sets the review status for a single hunk identified by its content hash.
    pub fn set_hunk_review(
        &self,
        session_id: i64,
        path: &str,
        hunk_hash: &str,
        status: ReviewStatus,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO hunk_reviews (session_id, path, hunk_hash, status, reviewed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(session_id, path, hunk_hash) DO UPDATE SET
                status = excluded.status,
                reviewed_at = excluded.reviewed_at",
            params![session_id, path, hunk_hash, status.as_str(), now],
        )?;
        Ok(())
    }

    /// Marks all provided hunk hashes for `path` with `status` in one transaction.
    pub fn set_all_hunks_review(
        &self,
        session_id: i64,
        path: &str,
        hunk_hashes: &[&str],
        status: ReviewStatus,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.write(|| {
            for hash in hunk_hashes {
                self.conn.execute(
                    "INSERT INTO hunk_reviews (session_id, path, hunk_hash, status, reviewed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(session_id, path, hunk_hash) DO UPDATE SET
                    status = excluded.status,
                    reviewed_at = excluded.reviewed_at",
                    params![session_id, path, hash, status.as_str(), now],
                )?;
            }
            Ok(())
        })
    }

    /// Takes the marks of every hunk of `path` with one of these hashes back, wherever in the
    /// file the edit was made: the hash does not say where, and a second one of the same edit
    /// is numbered (`<hash>#2`).
    pub fn reopen_hunks(&self, session_id: i64, path: &str, hashes: &[&str]) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.write(|| {
            for hash in hashes {
                let hash = hash.split('#').next().unwrap_or_default();
                self.conn.execute(
                    "UPDATE hunk_reviews SET status = ?4, reviewed_at = ?5
                     WHERE session_id = ?1 AND path = ?2
                       AND (hunk_hash = ?3 OR substr(hunk_hash, 1, length(?3) + 1) = ?3 || '#')",
                    params![
                        session_id,
                        path,
                        hash,
                        ReviewStatus::Unreviewed.as_str(),
                        now
                    ],
                )?;
            }
            Ok(())
        })
    }

    /// Forgets the hunks of `path` marked in a part of a range, but for those marked where
    /// exactly `keep` was shown ([`Sides::hunk_key`]).
    pub fn forget_part_hunks(
        &self,
        session_id: i64,
        path: &str,
        keep: Option<&Sides>,
    ) -> Result<()> {
        let keep = keep.map(|sides| sides.hunk_key(""));
        // No hash of a hunk has a dot in it.
        self.conn.execute(
            "DELETE FROM hunk_reviews
             WHERE session_id = ?1 AND path = ?2 AND instr(hunk_hash, '..') > 0
               AND (?3 IS NULL OR substr(hunk_hash, 1, length(?3)) <> ?3)",
            params![session_id, path, keep],
        )?;
        Ok(())
    }

    /// The files with a hunk that is or was marked reviewed, in whatever version of the file.
    pub fn paths_with_marked_hunks(&self, session_id: i64) -> Result<HashSet<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT path FROM hunk_reviews WHERE session_id = ?1 AND status = ?2",
        )?;
        let rows = stmt.query_map(
            params![session_id, ReviewStatus::Reviewed.as_str()],
            |row| row.get(0),
        )?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    /// Loads hunk review statuses for a single file, keyed by `hunk_hash`.
    pub fn list_hunk_reviews(
        &self,
        session_id: i64,
        path: &str,
    ) -> Result<HashMap<String, ReviewStatus>> {
        let mut stmt = self.conn.prepare(
            "SELECT hunk_hash, status FROM hunk_reviews WHERE session_id = ?1 AND path = ?2",
        )?;
        let rows = stmt.query_map(params![session_id, path], |row| {
            Ok((
                row.get::<_, String>(0)?,
                ReviewStatus::parse(&row.get::<_, String>(1)?),
            ))
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let (hash, status) = row?;
            out.insert(hash, status);
        }
        Ok(out)
    }

    /// Creates a new review comment and returns the persisted `ReviewComment`.
    pub fn add_comment(&self, input: &NewComment) -> Result<ReviewComment> {
        let label = stored_label(&input.label)?;
        let body = input.body.trim();
        if body.is_empty() {
            return Err(CoreError::InvalidOperation(
                "comment body cannot be empty".to_string(),
            ));
        }
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        self.conn.execute(
            "INSERT INTO review_comments
                (session_id, path, anchor_kind, side, start_line, end_line, hunk_hash, tag, state, body, snippet, created_at, updated_at, label, blocking)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open', ?9, ?10, ?11, ?11, ?12, ?13)",
            params![
                input.session_id,
                input.path,
                input.anchor_kind.as_str(),
                input.side.as_str(),
                input.start_line,
                input.end_line,
                input.hunk_hash,
                legacy_tag(&label),
                body,
                input.snippet,
                now_str,
                label,
                input.blocking
            ],
        )?;
        let id = self.conn.last_insert_rowid();
        Ok(ReviewComment {
            id,
            session_id: input.session_id,
            path: input.path.clone(),
            anchor_kind: input.anchor_kind,
            side: input.side,
            start_line: input.start_line,
            end_line: input.end_line,
            hunk_hash: input.hunk_hash.clone(),
            label,
            blocking: input.blocking,
            state: CommentState::Open,
            body: body.to_string(),
            snippet: input.snippet.clone(),
            edited_at: None,
            fold: Default::default(),
            github_comment_id: None,
            created_at: now,
            updated_at: now,
            replies: Vec::new(),
        })
    }

    /// Adds a reply to an existing review comment.
    pub fn add_reply(
        &self,
        comment_id: i64,
        author_kind: AuthorKind,
        author_name: &str,
        body: &str,
    ) -> Result<CommentReply> {
        let body = body.trim();
        if body.is_empty() {
            return Err(CoreError::InvalidOperation(
                "reply body cannot be empty".to_string(),
            ));
        }
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        self.conn.execute(
            "INSERT INTO comment_replies (comment_id, author_kind, author_name, body, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![comment_id, author_kind.as_str(), author_name, body, now_str],
        )?;
        let id = self.conn.last_insert_rowid();
        self.conn.execute(
            "UPDATE review_comments SET updated_at = ?1 WHERE id = ?2",
            params![now_str, comment_id],
        )?;
        Ok(CommentReply {
            id,
            comment_id,
            author_kind,
            author_name: author_name.to_string(),
            body: body.to_string(),
            created_at: now,
        })
    }

    /// Changes the body and the label of comment `comment_id` (**human-only**: no agent tool
    /// calls this). Its anchor, state and replies stay as they are. `edited_at` is set only
    /// when something changed; an edit that changes nothing writes nothing.
    ///
    /// A comment published to GitHub is refused: what was published there would no longer be
    /// what the review says.
    pub fn edit_comment(&self, comment_id: i64, edit: &CommentEdit) -> Result<EditOutcome> {
        let label = stored_label(&edit.label)?;
        let body = edit.body.trim();
        if body.is_empty() {
            return Err(CoreError::InvalidOperation(
                "comment body cannot be empty".to_string(),
            ));
        }
        // Immediate: the row is read and written under one write lock, so a publish or
        // another edit in between is not overwritten.
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let stored = tx
            .query_row(
                "SELECT COALESCE(label, tag), blocking, body, github_comment_id
                 FROM review_comments WHERE id = ?1",
                params![comment_id],
                |row| {
                    let label: String = row.get(0)?;
                    let blocking = stored_blocking(&label, row.get(1)?);
                    Ok((
                        label,
                        blocking,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((old_label, old_blocking, old_body, published)) = stored else {
            return Err(CoreError::NotFound(format!("comment #{comment_id}")));
        };
        if published.is_some() {
            return Err(CoreError::InvalidOperation(format!(
                "comment #{comment_id} was published to GitHub and cannot be edited"
            )));
        }
        if old_label == label && old_blocking == edit.blocking && old_body == body {
            return Ok(EditOutcome::Unchanged);
        }
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "UPDATE review_comments
             SET body = ?1, label = ?2, blocking = ?3, tag = ?4, edited_at = ?5, updated_at = ?5
             WHERE id = ?6",
            params![
                body,
                label,
                edit.blocking,
                legacy_tag(&label),
                now,
                comment_id
            ],
        )?;
        tx.commit()?;
        Ok(EditOutcome::Edited)
    }

    /// Records that `comments` went out in the GitHub review `review` (its link or its id),
    /// which locks them against edits. A comment is marked only while it still says what was
    /// sent: one edited meanwhile (in this app or another process) stays editable, because
    /// GitHub has the text from before. A comment already marked keeps the review it was first
    /// published in.
    pub fn mark_comments_published(
        &self,
        comments: &[PublishedComment],
        review: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        for c in comments {
            tx.execute(
                "UPDATE review_comments SET github_comment_id = ?1, updated_at = ?2
                 WHERE id = ?3 AND github_comment_id IS NULL
                   AND body = ?4 AND COALESCE(label, tag) = ?5
                   AND COALESCE(blocking, COALESCE(label, tag) = 'blocker') = ?6",
                params![review, now, c.id, c.body, c.label, c.blocking],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Marks a comment `Addressed` (permitted for both MCP coding agents and humans).
    pub fn mark_comment_addressed(&self, comment_id: i64) -> Result<()> {
        self.update_comment_state(comment_id, CommentState::Addressed)
    }

    /// Marks a comment `Resolved` (**human-only** — MCP agents must never call this).
    pub fn resolve_comment_by_human(&self, comment_id: i64) -> Result<()> {
        self.update_comment_state(comment_id, CommentState::Resolved)
    }

    /// Reopens a previously addressed or resolved comment.
    pub fn reopen_comment(&self, comment_id: i64) -> Result<()> {
        self.update_comment_state(comment_id, CommentState::Open)
    }

    /// Deletes a comment (human UI action).
    pub fn delete_comment(&self, comment_id: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM review_comments WHERE id = ?1",
            params![comment_id],
        )?;
        Ok(())
    }

    /// Folds (`Some(true)`) or opens (`Some(false)`) the card of comment `comment_id` in the
    /// diff, or leaves it to its state (`None`). The comment itself is not changed: not its
    /// state, and not `updated_at`.
    pub fn set_comment_collapsed(&self, comment_id: i64, collapsed: Option<bool>) -> Result<()> {
        let updated = self.conn.execute(
            "UPDATE review_comments SET collapsed = ?1 WHERE id = ?2",
            params![collapsed, comment_id],
        )?;
        if updated == 0 {
            return Err(CoreError::NotFound(format!("comment #{comment_id}")));
        }
        Ok(())
    }

    /// Sets the state. A change of state also clears a card folded or opened by hand, so the
    /// card is as its new state has it, and records when it changed; setting the state a
    /// comment already has changes neither.
    fn update_comment_state(&self, comment_id: i64, state: CommentState) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let updated = self.conn.execute(
            "UPDATE review_comments
             SET collapsed = CASE WHEN state = ?1 THEN collapsed ELSE NULL END,
                 state_changed_at = CASE WHEN state = ?1 THEN state_changed_at ELSE ?2 END,
                 state = ?1, updated_at = ?2
             WHERE id = ?3",
            params![state.as_str(), now, comment_id],
        )?;
        if updated == 0 {
            return Err(CoreError::NotFound(format!("comment #{comment_id}")));
        }
        Ok(())
    }

    /// Lists all review comments (with replies) for a session, optionally filtered by path.
    pub fn list_comments(
        &self,
        session_id: i64,
        path_filter: Option<&str>,
    ) -> Result<Vec<ReviewComment>> {
        let mut comments = Vec::new();
        let sql = if path_filter.is_some() {
            "SELECT id, session_id, path, anchor_kind, side, start_line, end_line, hunk_hash,
                    COALESCE(label, tag), state, body, snippet, github_comment_id, created_at,
                    updated_at, blocking, edited_at, collapsed, state_changed_at
             FROM review_comments
             WHERE session_id = ?1 AND path = ?2
             ORDER BY COALESCE(start_line, 0) ASC, id ASC"
        } else {
            "SELECT id, session_id, path, anchor_kind, side, start_line, end_line, hunk_hash,
                    COALESCE(label, tag), state, body, snippet, github_comment_id, created_at,
                    updated_at, blocking, edited_at, collapsed, state_changed_at
             FROM review_comments
             WHERE session_id = ?1
             ORDER BY path ASC, COALESCE(start_line, 0) ASC, id ASC"
        };

        let mut stmt = self.conn.prepare(sql)?;
        let mapper = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ReviewComment> {
            let label: String = row.get(8)?;
            let blocking = stored_blocking(&label, row.get(15)?);
            Ok(ReviewComment {
                id: row.get(0)?,
                session_id: row.get(1)?,
                path: row.get(2)?,
                anchor_kind: AnchorKind::parse(&row.get::<_, String>(3)?),
                side: DiffSide::parse(&row.get::<_, String>(4)?),
                start_line: row.get(5)?,
                end_line: row.get(6)?,
                hunk_hash: row.get(7)?,
                label,
                blocking,
                state: CommentState::parse(&row.get::<_, String>(9)?),
                body: row.get(10)?,
                snippet: row.get(11)?,
                github_comment_id: row.get(12)?,
                created_at: parse_ts(&row.get::<_, String>(13)?),
                updated_at: parse_ts(&row.get::<_, String>(14)?),
                edited_at: row.get::<_, Option<String>>(16)?.map(|t| parse_ts(&t)),
                fold: CardFold {
                    collapsed: row.get(17)?,
                    state_changed_at: row.get::<_, Option<String>>(18)?.map(|t| parse_ts(&t)),
                },
                replies: Vec::new(),
            })
        };

        if let Some(p) = path_filter {
            for row in stmt.query_map(params![session_id, p], mapper)? {
                comments.push(row?);
            }
        } else {
            for row in stmt.query_map(params![session_id], mapper)? {
                comments.push(row?);
            }
        }

        if comments.is_empty() {
            return Ok(comments);
        }

        let mut reply_stmt = self.conn.prepare(
            "SELECT id, comment_id, author_kind, author_name, body, created_at
             FROM comment_replies
             WHERE comment_id = ?1
             ORDER BY id ASC",
        )?;
        for comment in &mut comments {
            let replies = reply_stmt.query_map(params![comment.id], |row| {
                Ok(CommentReply {
                    id: row.get(0)?,
                    comment_id: row.get(1)?,
                    author_kind: AuthorKind::parse(&row.get::<_, String>(2)?),
                    author_name: row.get(3)?,
                    body: row.get(4)?,
                    created_at: parse_ts(&row.get::<_, String>(5)?),
                })
            })?;
            for r in replies {
                comment.replies.push(r?);
            }
        }

        Ok(comments)
    }

    /// Records an agent-proposed draft comment. Nothing is added to the review until the
    /// reviewer accepts it with [`Self::accept_comment_proposal`].
    pub fn add_comment_proposal(
        &self,
        input: &NewComment,
        author_name: &str,
    ) -> Result<CommentProposal> {
        let label = stored_label(&input.label)?;
        let body = input.body.trim();
        if body.is_empty() {
            return Err(CoreError::InvalidOperation(
                "proposed comment body cannot be empty".to_string(),
            ));
        }
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        self.conn.execute(
            "INSERT INTO comment_proposals
                (session_id, path, anchor_kind, side, start_line, end_line, hunk_hash, tag, body,
                 snippet, author_name, state, created_at, updated_at, label, blocking)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'pending', ?12, ?12, ?13, ?14)",
            params![
                input.session_id,
                input.path,
                input.anchor_kind.as_str(),
                input.side.as_str(),
                input.start_line,
                input.end_line,
                input.hunk_hash,
                legacy_tag(&label),
                body,
                input.snippet,
                author_name,
                now_str,
                label,
                input.blocking
            ],
        )?;
        Ok(CommentProposal {
            id: self.conn.last_insert_rowid(),
            session_id: input.session_id,
            path: input.path.clone(),
            anchor_kind: input.anchor_kind,
            side: input.side,
            start_line: input.start_line,
            end_line: input.end_line,
            hunk_hash: input.hunk_hash.clone(),
            label,
            blocking: input.blocking,
            body: body.to_string(),
            snippet: input.snippet.clone(),
            author_name: author_name.to_string(),
            state: ProposalState::Pending,
            comment_id: None,
            created_at: now,
        })
    }

    /// Lists draft comment proposals for a session, oldest first. With `pending_only`, decided
    /// proposals are left out.
    pub fn list_comment_proposals(
        &self,
        session_id: i64,
        pending_only: bool,
    ) -> Result<Vec<CommentProposal>> {
        let sql = if pending_only {
            "SELECT id, session_id, path, anchor_kind, side, start_line, end_line, hunk_hash,
                    COALESCE(label, tag), body, snippet, author_name, state, comment_id,
                    created_at, blocking
             FROM comment_proposals WHERE session_id = ?1 AND state = 'pending' ORDER BY id ASC"
        } else {
            "SELECT id, session_id, path, anchor_kind, side, start_line, end_line, hunk_hash,
                    COALESCE(label, tag), body, snippet, author_name, state, comment_id,
                    created_at, blocking
             FROM comment_proposals WHERE session_id = ?1 ORDER BY id ASC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params![session_id], map_proposal_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Promotes a pending proposal to a local review comment (**human-only**). The comment stays
    /// local; publishing to a PR host is a separate, explicitly confirmed step.
    pub fn accept_comment_proposal(&self, proposal_id: i64) -> Result<ReviewComment> {
        self.accept_proposal(proposal_id, None)
    }

    /// Promotes a pending proposal with the text and label the reviewer gave it
    /// (**human-only**). The comment and the decision are stored together or not at all.
    pub fn accept_edited_proposal(
        &self,
        proposal_id: i64,
        edit: &CommentEdit,
    ) -> Result<ReviewComment> {
        self.accept_proposal(proposal_id, Some(edit))
    }

    fn accept_proposal(
        &self,
        proposal_id: i64,
        edit: Option<&CommentEdit>,
    ) -> Result<ReviewComment> {
        let mut proposal = self
            .conn
            .query_row(
                "SELECT id, session_id, path, anchor_kind, side, start_line, end_line, hunk_hash,
                        COALESCE(label, tag), body, snippet, author_name, state, comment_id,
                        created_at, blocking
                 FROM comment_proposals WHERE id = ?1",
                params![proposal_id],
                map_proposal_row,
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("comment proposal #{proposal_id}")))?;
        if proposal.state != ProposalState::Pending {
            return Err(CoreError::InvalidOperation(format!(
                "comment proposal #{proposal_id} was already {}",
                proposal.state.as_str()
            )));
        }

        if let Some(edit) = edit {
            proposal.label = edit.label.clone();
            proposal.blocking = edit.blocking;
            proposal.body = edit.body.clone();
        }

        let tx = self.conn.unchecked_transaction()?;
        let comment = self.add_comment(&NewComment {
            session_id: proposal.session_id,
            path: proposal.path,
            anchor_kind: proposal.anchor_kind,
            side: proposal.side,
            start_line: proposal.start_line,
            end_line: proposal.end_line,
            hunk_hash: proposal.hunk_hash,
            label: proposal.label,
            blocking: proposal.blocking,
            body: proposal.body,
            snippet: proposal.snippet,
        })?;
        tx.execute(
            "UPDATE comment_proposals SET state = 'accepted', comment_id = ?1, updated_at = ?2
             WHERE id = ?3",
            params![comment.id, Utc::now().to_rfc3339(), proposal_id],
        )?;
        tx.commit()?;
        Ok(comment)
    }

    /// Dismisses a pending proposal without creating a comment (**human-only**).
    pub fn dismiss_comment_proposal(&self, proposal_id: i64) -> Result<()> {
        let updated = self.conn.execute(
            "UPDATE comment_proposals SET state = 'dismissed', updated_at = ?1
             WHERE id = ?2 AND state = 'pending'",
            params![Utc::now().to_rfc3339(), proposal_id],
        )?;
        if updated == 0 {
            return Err(CoreError::NotFound(format!(
                "pending comment proposal #{proposal_id}"
            )));
        }
        Ok(())
    }

    /// Appends one assistant conversation message for a session.
    pub fn append_assistant_message(
        &self,
        session_id: i64,
        role: &str,
        content_json: &str,
    ) -> Result<i64> {
        self.append_conversation_message(Conversation::Ask, session_id, role, content_json)
    }

    /// Loads the most recent `limit` assistant conversation messages for a session, oldest first.
    pub fn list_assistant_messages(
        &self,
        session_id: i64,
        limit: usize,
    ) -> Result<Vec<StoredAssistantMessage>> {
        self.list_conversation_messages(Conversation::Ask, session_id, limit)
    }

    /// Deletes the assistant conversation for a session.
    pub fn clear_assistant_messages(&self, session_id: i64) -> Result<()> {
        self.clear_conversation(Conversation::Ask, session_id)
    }

    /// Appends one message of the assistant's Code Mode conversation for a session.
    pub fn append_assistant_code_message(
        &self,
        session_id: i64,
        role: &str,
        content_json: &str,
    ) -> Result<i64> {
        self.append_conversation_message(Conversation::Code, session_id, role, content_json)
    }

    /// Loads the most recent `limit` messages of the Code Mode conversation, oldest first.
    pub fn list_assistant_code_messages(
        &self,
        session_id: i64,
        limit: usize,
    ) -> Result<Vec<StoredAssistantMessage>> {
        self.list_conversation_messages(Conversation::Code, session_id, limit)
    }

    /// Deletes the Code Mode conversation for a session.
    pub fn clear_assistant_code_messages(&self, session_id: i64) -> Result<()> {
        self.clear_conversation(Conversation::Code, session_id)
    }

    fn append_conversation_message(
        &self,
        conversation: Conversation,
        session_id: i64,
        role: &str,
        content_json: &str,
    ) -> Result<i64> {
        self.conn.execute(
            &format!(
                "INSERT INTO {} (session_id, role, content_json, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                conversation.table()
            ),
            params![session_id, role, content_json, Utc::now().to_rfc3339()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    fn list_conversation_messages(
        &self,
        conversation: Conversation,
        session_id: i64,
        limit: usize,
    ) -> Result<Vec<StoredAssistantMessage>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT id, role, content_json, created_at FROM {}
             WHERE session_id = ?1 ORDER BY id DESC LIMIT ?2",
            conversation.table()
        ))?;
        let rows = stmt.query_map(params![session_id, limit as i64], |row| {
            Ok(StoredAssistantMessage {
                id: row.get(0)?,
                role: row.get(1)?,
                content_json: row.get(2)?,
                created_at: parse_ts(&row.get::<_, String>(3)?),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        out.reverse();
        Ok(out)
    }

    fn clear_conversation(&self, conversation: Conversation, session_id: i64) -> Result<()> {
        self.conn.execute(
            &format!("DELETE FROM {} WHERE session_id = ?1", conversation.table()),
            params![session_id],
        )?;
        Ok(())
    }

    /// Caches normalized pull request metadata for a session.
    ///
    /// A part of the discussion the fetch could not read keeps what the row held of it
    /// ([`PullRequestInfo::keep_unread_from`]): a failed request never replaces what was read
    /// before with nothing. Returns the pull request as it is stored.
    pub fn upsert_pr_cache(
        &self,
        session_id: i64,
        pr: &PullRequestInfo,
    ) -> Result<PullRequestInfo> {
        let mut pr = pr.clone();
        if pr.has_unread_parts() {
            let cached = self.get_pr_cache(session_id).ok().flatten();
            pr.keep_unread_from(cached.as_ref());
        }
        let fetched_at = pr.fetched_at.to_rfc3339();
        pr.discussion.fetched_at = Some(fetched_at.clone());
        let checks_json = serde_json::to_string(&pr.checks)?;
        let threads_json = serde_json::to_string(&pr.threads)?;
        let discussion_json = serde_json::to_string(&pr.discussion)?;
        self.conn.execute(
            "INSERT INTO pr_cache
                (session_id, provider, pr_number, url, title, body, base_ref, head_ref, state, checks_json, threads_json, fetched_at, discussion_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(session_id) DO UPDATE SET
                provider = excluded.provider,
                pr_number = excluded.pr_number,
                url = excluded.url,
                title = excluded.title,
                body = excluded.body,
                base_ref = excluded.base_ref,
                head_ref = excluded.head_ref,
                state = excluded.state,
                checks_json = excluded.checks_json,
                threads_json = excluded.threads_json,
                fetched_at = excluded.fetched_at,
                discussion_json = excluded.discussion_json",
            params![
                session_id,
                pr.provider,
                pr.number as i64,
                pr.url,
                pr.title,
                pr.body,
                pr.base_ref,
                pr.head_ref,
                pr.state,
                checks_json,
                threads_json,
                fetched_at,
                discussion_json
            ],
        )?;
        Ok(pr)
    }

    /// Reads cached Pull Request metadata for a session, if present.
    pub fn get_pr_cache(&self, session_id: i64) -> Result<Option<PullRequestInfo>> {
        let row = self
            .conn
            .query_row(
                "SELECT provider, pr_number, url, title, body, base_ref, head_ref, state, checks_json, threads_json, fetched_at, discussion_json
                 FROM pr_cache WHERE session_id = ?1",
                params![session_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, String>(8)?,
                        row.get::<_, String>(9)?,
                        row.get::<_, String>(10)?,
                        row.get::<_, Option<String>>(11)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            provider,
            pr_number,
            url,
            title,
            body,
            base_ref,
            head_ref,
            state,
            checks_json,
            threads_json,
            fetched_at,
            discussion_json,
        )) = row
        else {
            return Ok(None);
        };
        let mut pr = PullRequestInfo {
            provider,
            number: pr_number.max(0) as u64,
            url,
            title,
            body,
            base_ref,
            head_ref,
            state,
            checks: serde_json::from_str(&checks_json)?,
            threads: serde_json::from_str(&threads_json)?,
            fetched_at: parse_ts(&fetched_at),
            // Written by a newer version that knows more, or not at all: what cannot be read
            // is a pull request without a discussion until it is fetched again. A version
            // before discussions writes the row again without touching the column: the
            // discussion it leaves there belongs to another fetch, and is not this one's.
            discussion: discussion_json
                .and_then(|json| serde_json::from_str::<crate::providers::PrDiscussion>(&json).ok())
                .filter(|d| d.fetched_at.as_deref() == Some(fetched_at.as_str()))
                .unwrap_or_default(),
        };
        // An older version did not store how the threads were read. Read over REST they carry
        // the number of a comment.
        pr.discussion.resolved_unknown |=
            pr.provider == "github" && pr.threads.iter().any(|t| t.id.parse::<u64>().is_ok());
        Ok(Some(pr))
    }

    /// Caches the details of an issue. They are written to `issues` under the issue's id,
    /// replacing a row of the same display key that was cached before its tracker, host or
    /// scope was known, and to `issue_cache` in the shape before the issue model, because an
    /// older version of GlintDiff may use the same database at the same time.
    pub fn upsert_issue_cache(&self, issue: &IssueInfo) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        upsert_issue_in(&tx, issue)?;
        tx.execute(
            "DELETE FROM issues
             WHERE display_key = ?1 COLLATE NOCASE
               AND NOT (tracker = ?2 AND host = ?3 AND scope = ?4 AND issue_key = ?5)
               AND (tracker = 'unknown' OR (tracker = ?2 AND (host = '' OR scope = '')))",
            params![
                issue.display_key,
                issue.id.tracker.as_str(),
                issue.id.host,
                issue.id.scope,
                issue.id.key
            ],
        )?;
        let docs_json = serde_json::to_string(&issue.linked_docs)?;
        tx.execute(
            "INSERT INTO issue_cache
                (issue_key, provider, url, title, status, description_md, acceptance_criteria_md, linked_docs_json, fetched_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(issue_key) DO UPDATE SET
                provider = excluded.provider,
                url = excluded.url,
                title = excluded.title,
                status = excluded.status,
                description_md = excluded.description_md,
                acceptance_criteria_md = excluded.acceptance_criteria_md,
                linked_docs_json = excluded.linked_docs_json,
                fetched_at = excluded.fetched_at",
            params![
                issue.display_key,
                issue.backend,
                issue.url,
                issue.title,
                issue.state.label(),
                issue.description_md,
                issue.acceptance_criteria_md,
                docs_json,
                issue.fetched_at.to_rfc3339()
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Reads the cached details of the issue shown as `display_key`, ignoring case: the most
    /// recently fetched of the issues that are, or the row an older version cached in
    /// `issue_cache` when that one was fetched later or is the only one.
    pub fn get_issue_cache(&self, display_key: &str) -> Result<Option<IssueInfo>> {
        cached_issue(&self.conn, display_key)
    }

    /// Every stored autolink pattern of the repository, valid or not, sorted by prefix.
    /// Matching uses only the valid ones ([`crate::references::LinkResolver::new`]).
    pub fn list_autolinks(&self) -> Result<Vec<Autolink>> {
        let mut stmt = self.conn.prepare(
            "SELECT key_prefix, url_template, is_alphanumeric FROM autolinks
             ORDER BY key_prefix COLLATE NOCASE, key_prefix",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Autolink {
                key_prefix: r.get(0)?,
                url_template: r.get(1)?,
                is_alphanumeric: r.get::<_, i64>(2)? != 0,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Stores one autolink pattern, replacing the one with the same prefix (ignoring case).
    /// A pattern that fails validation is refused.
    pub fn upsert_autolink(&self, link: &Autolink) -> Result<Upsert> {
        autolinks::check(link)?;
        upsert_autolink_in(&self.conn, link)
    }

    /// Stores `link` in place of `replaces`, the pattern an edit started from and gave another
    /// prefix. Both happen or neither does. `replaces` is removed only while it is still
    /// stored exactly as given: a pattern that someone else changed in the meantime is kept,
    /// and the result says so. Like [`Self::upsert_autolink`], storing `link` replaces a
    /// pattern that already has its prefix.
    pub fn rename_autolink(
        &self,
        replaces: &Autolink,
        link: &Autolink,
    ) -> Result<(Upsert, Replaced)> {
        autolinks::check(link)?;
        let tx = self.write_transaction()?;
        let outcome = upsert_autolink_in(&tx, link)?;
        // The same prefix in another case is one row, which the upsert has just rewritten.
        let replaced = if replaces.key_prefix.eq_ignore_ascii_case(&link.key_prefix) {
            Replaced::Removed
        } else {
            match stored_autolink_in(&tx, &replaces.key_prefix)? {
                None => Replaced::AlreadyGone,
                Some(stored) if stored == *replaces => {
                    tx.execute(
                        "DELETE FROM autolinks WHERE key_prefix = ?1",
                        params![replaces.key_prefix],
                    )?;
                    Replaced::Removed
                }
                Some(_) => Replaced::Kept,
            }
        };
        tx.commit()?;
        Ok((outcome, replaced))
    }

    /// Removes the autolink pattern with this prefix (ignoring case) and returns it as it was
    /// stored; `None` when there was none.
    pub fn take_autolink(&self, prefix: &str) -> Result<Option<Autolink>> {
        let tx = self.write_transaction()?;
        let stored = stored_autolink_in(&tx, prefix)?;
        if stored.is_some() {
            tx.execute(
                "DELETE FROM autolinks WHERE key_prefix = ?1",
                params![prefix],
            )?;
        }
        tx.commit()?;
        Ok(stored)
    }

    /// Makes the stored pattern with this prefix (ignoring case) numeric or alphanumeric and
    /// returns it as it is now; `None` when there is none. Only that one value is written, so
    /// a template changed elsewhere in the meantime is kept. A stored pattern that fails
    /// validation is refused.
    pub fn set_autolink_alphanumeric(
        &self,
        prefix: &str,
        alphanumeric: bool,
    ) -> Result<Option<(Autolink, Upsert)>> {
        let tx = self.write_transaction()?;
        let Some(mut link) = stored_autolink_in(&tx, prefix)? else {
            return Ok(None);
        };
        autolinks::check(&link)?;
        link.is_alphanumeric = alphanumeric;
        let outcome = upsert_autolink_in(&tx, &link)?;
        tx.commit()?;
        Ok(Some((link, outcome)))
    }

    /// A transaction that reads a row and then writes it. It takes the write lock at the
    /// start, so another process that is writing is waited for (`busy_timeout`) instead of
    /// making the later write fail.
    fn write_transaction(&self) -> Result<rusqlite::Transaction<'_>> {
        Ok(rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?)
    }

    /// Writes a pattern past validation, as editing the database with plain SQL would.
    #[cfg(test)]
    pub(crate) fn raw_insert_autolink_for_tests(
        &self,
        prefix: &str,
        template: &str,
        alphanumeric: bool,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO autolinks (key_prefix, url_template, is_alphanumeric)
             VALUES (?1, ?2, ?3)",
            params![prefix, template, i64::from(alphanumeric)],
        )?;
        Ok(())
    }

    /// Removes the autolink pattern with this prefix (ignoring case); false when there was none.
    pub fn remove_autolink(&self, prefix: &str) -> Result<bool> {
        let n = self.conn.execute(
            "DELETE FROM autolinks WHERE key_prefix = ?1",
            params![prefix],
        )?;
        Ok(n > 0)
    }

    /// Stores `links`, merging by prefix; with `replace` the stored set becomes exactly `links`.
    /// Nothing is written when any of them is invalid.
    pub fn import_autolinks(&self, links: &[Autolink], replace: bool) -> Result<ImportStats> {
        for link in links {
            autolinks::check(link)?;
        }
        let tx = self.conn.unchecked_transaction()?;
        let mut stats = ImportStats::default();
        for link in links {
            match upsert_autolink_in(&tx, link)? {
                Upsert::Added => stats.added += 1,
                Upsert::Updated => stats.updated += 1,
                Upsert::Unchanged => stats.unchanged += 1,
            }
        }
        if replace {
            let keep: Vec<String> = links.iter().map(|l| l.key_prefix.to_lowercase()).collect();
            let stored: Vec<String> = {
                let mut stmt = tx.prepare("SELECT key_prefix FROM autolinks")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                rows.collect::<std::result::Result<Vec<_>, _>>()?
            };
            for prefix in stored {
                if !keep.contains(&prefix.to_lowercase()) {
                    tx.execute(
                        "DELETE FROM autolinks WHERE key_prefix = ?1",
                        params![prefix],
                    )?;
                    stats.removed += 1;
                }
            }
        }
        tx.commit()?;
        Ok(stats)
    }

    /// The link patterns a sync read last from the host of the repository `of`; `None` when
    /// none has asked for them. Kept apart from the patterns made here
    /// ([`Self::list_autolinks`]) and by the repository they are of, so those of another remote
    /// never count for this one.
    pub fn host_patterns(&self, of: &HostedRepository) -> Result<Option<HostPatterns>> {
        let read = self
            .conn
            .query_row(
                "SELECT host_name, shown_as, left_out, read_at, not_shown, cut, not_read,
                        not_read_at
                 FROM host_autolink_reads WHERE host = ?1 AND repository = ?2",
                params![of.host, of.path],
                |r| {
                    let time = |at: Option<String>| {
                        let at = DateTime::parse_from_rfc3339(&at?).ok()?;
                        Some(at.with_timezone(&Utc))
                    };
                    let not_read = Option::zip(r.get(6)?, time(r.get(7)?));
                    Ok(HostPatterns {
                        host_name: r.get(0)?,
                        repository: r.get(1)?,
                        links: Vec::new(),
                        left_out: usize::try_from(r.get::<_, i64>(2)?).unwrap_or(0),
                        read_at: time(r.get(3)?),
                        not_shown: r.get(4)?,
                        cut: r.get::<_, i64>(5)? != 0,
                        not_read: not_read.map(|(why, at)| NotRead { why, at }),
                    })
                },
            )
            .optional()?;
        let Some(mut read) = read else {
            return Ok(None);
        };
        let mut stmt = self.conn.prepare(
            "SELECT key_prefix, url_template, is_alphanumeric FROM host_autolinks
             WHERE host = ?1 AND repository = ?2
             ORDER BY key_prefix COLLATE NOCASE LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![of.host, of.path, MAX_HOST_PATTERNS as i64], |r| {
            Ok(Autolink {
                key_prefix: r.get(0)?,
                url_template: r.get(1)?,
                is_alphanumeric: r.get::<_, i64>(2)? != 0,
            })
        })?;
        read.links = rows.collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(Some(read))
    }

    /// Stores what the host said about the link patterns of the repository `of`. Patterns that
    /// were read take the place of all that were there; ones that cannot be used are counted
    /// and not stored. When the host does not show them, the ones read before stay with the
    /// reason.
    pub fn store_host_patterns(
        &self,
        of: &HostedRepository,
        host_name: &str,
        shown_as: &str,
        said: &LinkPatterns,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let tx = self.write_transaction()?;
        tx.execute(
            "INSERT INTO host_autolink_reads(host, repository, host_name, shown_as)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(host, repository) DO UPDATE SET
                host_name = excluded.host_name, shown_as = excluded.shown_as,
                not_read = NULL, not_read_at = NULL",
            params![of.host, of.path, host_name, shown_as],
        )?;
        match said {
            LinkPatterns::NotShown(why) => {
                tx.execute(
                    "UPDATE host_autolink_reads SET not_shown = ?3
                     WHERE host = ?1 AND repository = ?2",
                    params![of.host, of.path, why],
                )?;
            }
            LinkPatterns::Read { links, cut } => {
                tx.execute(
                    "DELETE FROM host_autolinks WHERE host = ?1 AND repository = ?2",
                    params![of.host, of.path],
                )?;
                let (mut stored, mut unusable, mut cut) = (0, 0, *cut);
                for link in links {
                    if !autolinks::is_valid(link) {
                        unusable += 1;
                        continue;
                    }
                    if stored == MAX_HOST_PATTERNS {
                        cut = true;
                        break;
                    }
                    let added = tx.execute(
                        "INSERT OR IGNORE INTO host_autolinks
                            (host, repository, key_prefix, url_template, is_alphanumeric)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            of.host,
                            of.path,
                            link.key_prefix,
                            link.url_template,
                            i64::from(link.is_alphanumeric)
                        ],
                    )?;
                    stored += added;
                    // Another one with this prefix is there already.
                    unusable += 1 - added;
                }
                tx.execute(
                    "UPDATE host_autolink_reads
                     SET not_shown = NULL, left_out = ?3, read_at = ?4, cut = ?5
                     WHERE host = ?1 AND repository = ?2",
                    params![
                        of.host,
                        of.path,
                        i64::try_from(unusable).unwrap_or(i64::MAX),
                        now.to_rfc3339(),
                        i64::from(cut)
                    ],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Notes that a sync did not come to read the link patterns of the repository `of`, and
    /// why. What was read before stays.
    pub fn note_host_patterns_not_read(
        &self,
        of: &HostedRepository,
        host_name: &str,
        shown_as: &str,
        not_read: &NotRead,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO host_autolink_reads
                (host, repository, host_name, shown_as, not_read, not_read_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(host, repository) DO UPDATE SET
                host_name = excluded.host_name, shown_as = excluded.shown_as,
                not_read = excluded.not_read, not_read_at = excluded.not_read_at",
            params![
                of.host,
                of.path,
                host_name,
                shown_as,
                not_read.why,
                not_read.at.to_rfc3339()
            ],
        )?;
        Ok(())
    }

    /// Writes a pattern of a host past validation, as editing the database with plain SQL
    /// would.
    #[cfg(test)]
    pub(crate) fn raw_insert_host_pattern_for_tests(&self, of: &HostedRepository, link: &Autolink) {
        self.conn
            .execute(
                "INSERT INTO host_autolinks
                    (host, repository, key_prefix, url_template, is_alphanumeric)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    of.host,
                    of.path,
                    link.key_prefix,
                    link.url_template,
                    i64::from(link.is_alphanumeric)
                ],
            )
            .unwrap();
    }

    /// The Git remote host GitHub last answered on for this repository, if any. A GitHub
    /// Enterprise host is not recognisable by name; once a sync reached GitHub through it,
    /// `#123` links to it without asking the configuration again.
    pub fn github_remote_host(&self) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'github_remote_host'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    }

    /// Remembers that `host` is a GitHub host for this repository's remote.
    pub fn set_github_remote_host(&self, host: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta(key, value) VALUES ('github_remote_host', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![host.to_ascii_lowercase()],
        )?;
        Ok(())
    }

    /// The reviewer's own choice of primary issue for a session; `Auto` when none was made.
    pub fn get_issue_pin(&self, session_id: i64) -> Result<IssuePin> {
        let row: Option<(String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT mode, issue_key FROM session_issue_pins WHERE session_id = ?1",
                params![session_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(match row {
            Some((mode, Some(key))) if mode == "pinned" && !key.trim().is_empty() => {
                IssuePin::Pinned(key)
            }
            Some((mode, _)) if mode == "cleared" => IssuePin::Cleared,
            _ => IssuePin::Auto,
        })
    }

    /// The tracker, host and scope noted for the session's pinned issue, as an [`IssueId`]:
    /// only while they were noted for the key that is pinned now. An older version that pins
    /// again changes the key alone, and the note then no longer holds.
    pub fn get_issue_pin_id(&self, session_id: i64) -> Result<Option<IssueId>> {
        let noted = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Option<IssueId>> {
            let (display_key, tracker, host, scope): (String, Option<String>, _, _) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            let (Some(tracker), Some(host), Some(scope)) = (tracker, host, scope) else {
                return Ok(None);
            };
            let tracker = TrackerKind::parse(&tracker);
            let key = match tracker {
                TrackerKind::GitHub => display_key.trim_start_matches('#').to_string(),
                _ => display_key,
            };
            Ok(Some(IssueId {
                tracker,
                host,
                scope,
                key,
            }))
        };
        Ok(self
            .conn
            .query_row(
                "SELECT issue_key, tracker, host, scope FROM session_issue_pins
                 WHERE session_id = ?1 AND mode = 'pinned' AND noted_key = issue_key",
                params![session_id],
                noted,
            )
            .optional()?
            .flatten())
    }

    /// Saves the reviewer's choice of primary issue for a session. `Auto` forgets it.
    pub fn set_issue_pin(&self, session_id: i64, pin: &IssuePin) -> Result<()> {
        let (mode, key) = match pin {
            IssuePin::Auto => {
                self.conn.execute(
                    "DELETE FROM session_issue_pins WHERE session_id = ?1",
                    params![session_id],
                )?;
                return Ok(());
            }
            IssuePin::Pinned(key) => ("pinned", Some(key.trim())),
            IssuePin::Cleared => ("cleared", None),
        };
        if key.is_some_and(str::is_empty) {
            return Err(CoreError::InvalidOperation(
                "the issue key to pin is empty".to_string(),
            ));
        }
        // A key is shown in terminals as it is stored.
        if key.is_some_and(|k| k.chars().any(|c| c.is_control() || c.is_whitespace())) {
            return Err(CoreError::InvalidOperation(
                "an issue key cannot contain spaces or control characters".to_string(),
            ));
        }
        // The pin is resolved by its key, as before the issue model; the issue it names is
        // noted next to it when its details are cached, so a later version can tell two
        // trackers' keys apart.
        // Only a note: a pin is never refused because the cache cannot be read.
        let id = key.and_then(|key| self.get_issue_cache(key).ok().flatten().map(|i| i.id));
        let (tracker, host, scope) = match &id {
            Some(id) if id.tracker != TrackerKind::Unknown => (
                Some(id.tracker.as_str()),
                Some(id.host.as_str()),
                Some(id.scope.as_str()),
            ),
            _ => (None, None, None),
        };
        self.conn.execute(
            "INSERT INTO session_issue_pins
                (session_id, mode, issue_key, tracker, host, scope, noted_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(session_id) DO UPDATE SET
                mode = excluded.mode,
                issue_key = excluded.issue_key,
                tracker = excluded.tracker,
                host = excluded.host,
                scope = excluded.scope,
                noted_key = excluded.noted_key",
            params![
                session_id,
                mode,
                key,
                tracker,
                host,
                scope,
                tracker.and(key)
            ],
        )?;
        Ok(())
    }
}

/// The stored pattern with this prefix, ignoring case.
fn stored_autolink_in(conn: &Connection, prefix: &str) -> Result<Option<Autolink>> {
    Ok(conn
        .query_row(
            "SELECT key_prefix, url_template, is_alphanumeric FROM autolinks
             WHERE key_prefix = ?1",
            params![prefix],
            |r| {
                Ok(Autolink {
                    key_prefix: r.get(0)?,
                    url_template: r.get(1)?,
                    is_alphanumeric: r.get::<_, i64>(2)? != 0,
                })
            },
        )
        .optional()?)
}

fn upsert_autolink_in(conn: &Connection, link: &Autolink) -> Result<Upsert> {
    let existing = stored_autolink_in(conn, &link.key_prefix)?;
    let flag = i64::from(link.is_alphanumeric);
    match existing {
        Some(stored) if stored == *link => Ok(Upsert::Unchanged),
        Some(_) => {
            // The prefix is rewritten too: it may differ in case from the stored one.
            conn.execute(
                "UPDATE autolinks SET key_prefix = ?1, url_template = ?2, is_alphanumeric = ?3
                 WHERE key_prefix = ?1",
                params![link.key_prefix, link.url_template, flag],
            )?;
            Ok(Upsert::Updated)
        }
        None => {
            conn.execute(
                "INSERT INTO autolinks (key_prefix, url_template, is_alphanumeric)
                 VALUES (?1, ?2, ?3)",
                params![link.key_prefix, link.url_template, flag],
            )?;
            Ok(Upsert::Added)
        }
    }
}

/// Gives the two tables of comments their `label` and `blocking` columns when they do not
/// have them yet, and fills them in for the rows written before: the label is what `tag`
/// says, and a comment blocks when that is `blocker`. `tag` stays and is still written,
/// because an older version of GlintDiff may use the same database at the same time.
fn add_label_columns(conn: &Connection) -> Result<()> {
    for table in ["review_comments", "comment_proposals"] {
        let has_label = conn
            .prepare(&format!(
                "SELECT 1 FROM pragma_table_info('{table}') WHERE name = 'label'"
            ))?
            .exists([])?;
        if has_label {
            continue;
        }
        // Immediate: the write lock is taken (waiting out `busy_timeout`) before anything is
        // read, so a process that added the columns meanwhile is seen and not raced. A
        // deferred transaction that reads first fails at once when another one wrote since.
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
        // Another process may have added them between the check and the transaction.
        let raced = tx
            .prepare(&format!(
                "SELECT 1 FROM pragma_table_info('{table}') WHERE name = 'label'"
            ))?
            .exists([])?;
        if !raced {
            tx.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN label TEXT;
                 ALTER TABLE {table} ADD COLUMN blocking INTEGER;
                 UPDATE {table} SET label = tag, blocking = (tag = 'blocker') WHERE label IS NULL;"
            ))?;
        }
        tx.commit()?;
    }
    Ok(())
}

/// Gives `review_comments` its `edited_at` column when it does not have it yet. Rows written
/// before have none and read as never edited; an older version of GlintDiff on the same
/// database never writes it, so its rows stay unedited too.
fn add_edited_at_column(conn: &Connection) -> Result<()> {
    let has_column = |conn: &Connection| -> Result<bool> {
        Ok(conn
            .prepare("SELECT 1 FROM pragma_table_info('review_comments') WHERE name = 'edited_at'")?
            .exists([])?)
    };
    if has_column(conn)? {
        return Ok(());
    }
    // Immediate, and checked again inside, for the reason `add_label_columns` gives.
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if !has_column(&tx)? {
        tx.execute_batch("ALTER TABLE review_comments ADD COLUMN edited_at TEXT;")?;
    }
    tx.commit()?;
    Ok(())
}

/// Gives `review_comments` the columns of its card in the diff, `collapsed` and
/// `state_changed_at`, when it does not have them yet. Rows written before have neither:
/// their cards are as their state has them, and none has a reply newer than a change of
/// state it never recorded.
fn add_fold_columns(conn: &Connection) -> Result<()> {
    let has_column = |conn: &Connection| -> Result<bool> {
        Ok(conn
            .prepare("SELECT 1 FROM pragma_table_info('review_comments') WHERE name = 'collapsed'")?
            .exists([])?)
    };
    if has_column(conn)? {
        return Ok(());
    }
    // Immediate, and checked again inside, for the reason `add_label_columns` gives.
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if !has_column(&tx)? {
        tx.execute_batch(
            "ALTER TABLE review_comments ADD COLUMN collapsed INTEGER;
             ALTER TABLE review_comments ADD COLUMN state_changed_at TEXT;",
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Gives `pr_cache` its `discussion_json` column, the review summaries and conversation
/// comments of a pull request, when it does not have it yet. A row written before has none
/// and reads as a pull request without them until it is fetched again; an older version of
/// GlintDiff on the same database never writes the column, and its rows read the same way.
fn add_discussion_column(conn: &Connection) -> Result<()> {
    let has_column = |conn: &Connection| -> Result<bool> {
        Ok(conn
            .prepare("SELECT 1 FROM pragma_table_info('pr_cache') WHERE name = 'discussion_json'")?
            .exists([])?)
    };
    if has_column(conn)? {
        return Ok(());
    }
    // Immediate, and checked again inside, for the reason `add_label_columns` gives.
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if !has_column(&tx)? {
        tx.execute_batch("ALTER TABLE pr_cache ADD COLUMN discussion_json TEXT;")?;
    }
    tx.commit()?;
    Ok(())
}

/// Gives `reviewed_heads` its `merge_base_oid` column when it does not have it yet. A head
/// recorded before has none, and what it was compared with is worked out from the base there
/// is now.
fn add_merge_base_column(conn: &Connection) -> Result<()> {
    let has_column = |conn: &Connection| -> Result<bool> {
        Ok(conn
            .prepare(
                "SELECT 1 FROM pragma_table_info('reviewed_heads') WHERE name = 'merge_base_oid'",
            )?
            .exists([])?)
    };
    if has_column(conn)? {
        return Ok(());
    }
    // Immediate, and checked again inside, for the reason `add_label_columns` gives.
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if !has_column(&tx)? {
        tx.execute_batch("ALTER TABLE reviewed_heads ADD COLUMN merge_base_oid TEXT;")?;
    }
    tx.commit()?;
    Ok(())
}

/// Gives `host_autolink_reads` the columns that say how the last read of a host ended when it
/// does not have them yet.
fn add_host_read_columns(conn: &Connection) -> Result<()> {
    let has_columns = |conn: &Connection| -> Result<bool> {
        Ok(conn
            .prepare(
                "SELECT 1 FROM pragma_table_info('host_autolink_reads')
                 WHERE name = 'not_read_at'",
            )?
            .exists([])?)
    };
    if has_columns(conn)? {
        return Ok(());
    }
    // Immediate, and checked again inside, for the reason `add_label_columns` gives.
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if !has_columns(&tx)? {
        tx.execute_batch(
            "ALTER TABLE host_autolink_reads ADD COLUMN cut INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE host_autolink_reads ADD COLUMN not_read TEXT;
             ALTER TABLE host_autolink_reads ADD COLUMN not_read_at TEXT;",
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// The columns of `issues` [`issue_from_row`] reads, in its order.
const ISSUE_COLUMNS: &str = "tracker, host, scope, issue_key, display_key, url, title, \
    state_category, state_name, kind, description_md, acceptance_criteria_md, details_json, \
    fetched_at";

/// The columns of `issue_cache` [`legacy_issue_from_row`] reads, in its order.
const LEGACY_ISSUE_COLUMNS: &str = "issue_key, provider, url, title, status, description_md, \
    acceptance_criteria_md, linked_docs_json, fetched_at";

/// The cached details of the issue shown as `display_key` (see
/// [`ReviewStore::get_issue_cache`]), read through `conn`, which may be read-only.
fn cached_issue(conn: &Connection, display_key: &str) -> Result<Option<IssueInfo>> {
    let row = conn
        .query_row(
            &format!(
                "SELECT {ISSUE_COLUMNS} FROM issues
                 WHERE display_key = ?1 COLLATE NOCASE
                 ORDER BY fetched_at DESC LIMIT 1"
            ),
            params![display_key],
            issue_from_row,
        )
        .optional()?;
    // An older version of GlintDiff on the same database writes only `issue_cache`; what
    // it fetched after this row was written is the fresher answer.
    let github_host: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'github_remote_host'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let legacy = conn
        .query_row(
            &format!(
                "SELECT {LEGACY_ISSUE_COLUMNS} FROM issue_cache
                 WHERE issue_key = ?1 COLLATE NOCASE
                 ORDER BY fetched_at DESC LIMIT 1"
            ),
            params![display_key],
            |row| legacy_issue_from_row(row, github_host.as_deref()),
        )
        .optional()?;
    Ok(match (row, legacy) {
        (Some(issue), Some(older)) if older.fetched_at > issue.fetched_at => Some(older),
        (Some(issue), _) => Some(issue),
        (None, legacy) => legacy,
    })
}

/// Writes `issue` to `issues` under its id.
fn upsert_issue_in(conn: &Connection, issue: &IssueInfo) -> Result<()> {
    let details_json = serde_json::to_string(issue)?;
    conn.execute(
        "INSERT INTO issues
            (tracker, host, scope, issue_key, display_key, url, title, state_category,
             state_name, kind, description_md, acceptance_criteria_md, details_json, fetched_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(tracker, host, scope, issue_key) DO UPDATE SET
            host = excluded.host,
            scope = excluded.scope,
            issue_key = excluded.issue_key,
            display_key = excluded.display_key,
            url = excluded.url,
            title = excluded.title,
            state_category = excluded.state_category,
            state_name = excluded.state_name,
            kind = excluded.kind,
            description_md = excluded.description_md,
            acceptance_criteria_md = excluded.acceptance_criteria_md,
            details_json = excluded.details_json,
            fetched_at = excluded.fetched_at",
        params![
            issue.id.tracker.as_str(),
            issue.id.host,
            issue.id.scope,
            issue.id.key,
            issue.display_key,
            issue.url,
            issue.title,
            issue.state.category.as_str(),
            issue.state.name,
            issue.kind.as_str(),
            issue.description_md,
            issue.acceptance_criteria_md,
            details_json,
            issue.fetched_at.to_rfc3339()
        ],
    )?;
    Ok(())
}

/// An issue read from a row of `issues` ([`ISSUE_COLUMNS`]): its stored details, with the
/// columns taking precedence; the columns alone when the details cannot be read.
fn issue_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<IssueInfo> {
    let id = IssueId {
        tracker: TrackerKind::parse(&row.get::<_, String>(0)?),
        host: row.get(1)?,
        scope: row.get(2)?,
        key: row.get(3)?,
    };
    let details: Option<IssueInfo> = serde_json::from_str(&row.get::<_, String>(12)?).ok();
    let state = IssueState {
        category: StateCategory::parse(&row.get::<_, String>(7)?),
        name: row.get(8)?,
        reason: details.as_ref().and_then(|d| d.state.reason.clone()),
    };
    let mut issue = details
        .unwrap_or_else(|| IssueInfo::new(id.clone(), "", "", "", "", IssueState::default()));
    issue.id = id;
    issue.display_key = row.get(4)?;
    issue.url = row.get(5)?;
    issue.title = row.get(6)?;
    issue.state = state;
    issue.kind = IssueKind::parse(&row.get::<_, String>(9)?);
    issue.description_md = row.get(10)?;
    issue.acceptance_criteria_md = row.get(11)?;
    issue.fetched_at = parse_ts(&row.get::<_, String>(13)?);
    Ok(issue)
}

/// An issue read from a row of `issue_cache` ([`LEGACY_ISSUE_COLUMNS`]), as an older version
/// cached it: attributed from what the row holds, its state uncategorized.
fn legacy_issue_from_row(
    row: &rusqlite::Row<'_>,
    github_host: Option<&str>,
) -> rusqlite::Result<IssueInfo> {
    let key: String = row.get(0)?;
    let provider: String = row.get(1)?;
    let url: String = row.get(2)?;
    let id = IssueId::from_legacy(&provider, &url, &key, github_host);
    let kind = IssueKind::from_legacy(id.tracker, &url);
    let mut issue = IssueInfo::new(
        id,
        key,
        provider,
        url,
        row.get::<_, String>(3)?,
        IssueState {
            category: StateCategory::Unknown,
            name: row.get(4)?,
            reason: None,
        },
    );
    issue.kind = kind;
    issue.description_md = row.get(5)?;
    issue.acceptance_criteria_md = row.get(6)?;
    issue.linked_docs = serde_json::from_str(&row.get::<_, String>(7)?).unwrap_or_default();
    // A time that cannot be read makes the row the oldest, never the freshest.
    issue.fetched_at = DateTime::parse_from_rfc3339(&row.get::<_, String>(8)?)
        .map_or(DateTime::UNIX_EPOCH, |t| t.with_timezone(&Utc));
    Ok(issue)
}

/// Copies into `issues` every row of `issue_cache` that `issues` has nothing as fresh for:
/// on the first open after the issue model, all of them; later, those an older version of
/// GlintDiff cached meanwhile. A row is attributed from what it holds (the GitHub host for a
/// row whose address does not say is the one the repository is known to use, else
/// `github.com`); a row that cannot be attributed is kept under its display key. No issue
/// is lost: keys that differ only in case name one issue and become one row, still read by
/// either spelling. `issue_cache` is left as it is.
fn copy_issue_cache(conn: &Connection) -> Result<()> {
    let stale = |conn: &Connection| -> Result<bool> {
        Ok(conn
            .prepare(
                "SELECT 1 FROM issue_cache c WHERE NOT EXISTS (
                    SELECT 1 FROM issues i
                    WHERE i.display_key = c.issue_key COLLATE NOCASE
                      AND i.fetched_at >= c.fetched_at)",
            )?
            .exists([])?)
    };
    if !stale(conn)? {
        return Ok(());
    }
    // Immediate, and checked again inside, for the reason `add_label_columns` gives.
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let github_host: Option<String> = tx
        .query_row(
            "SELECT value FROM meta WHERE key = 'github_remote_host'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let issues: Vec<IssueInfo> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT {LEGACY_ISSUE_COLUMNS} FROM issue_cache c WHERE NOT EXISTS (
                SELECT 1 FROM issues i
                WHERE i.display_key = c.issue_key COLLATE NOCASE
                  AND i.fetched_at >= c.fetched_at)"
        ))?;
        let rows = stmt.query_map([], |row| legacy_issue_from_row(row, github_host.as_deref()))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for issue in &issues {
        upsert_issue_in(&tx, issue)?;
    }
    tx.commit()?;
    Ok(())
}

/// Gives `session_issue_pins` the columns that say which tracker's issue a pin names,
/// `tracker`, `host` and `scope`, and `noted_key`, the key they were noted for, when it does
/// not have them yet. A pin written before has none and is resolved by its key, as it always
/// was. An older version that pins again changes `issue_key` and none of the others, so the
/// three hold only while `noted_key` equals `issue_key`.
fn add_issue_pin_columns(conn: &Connection) -> Result<()> {
    const COLUMNS: [&str; 4] = ["tracker", "host", "scope", "noted_key"];
    let missing = |conn: &Connection| -> Result<Vec<&'static str>> {
        let mut missing = Vec::new();
        for column in COLUMNS {
            let present = conn
                .prepare("SELECT 1 FROM pragma_table_info('session_issue_pins') WHERE name = ?1")?
                .exists([column])?;
            if !present {
                missing.push(column);
            }
        }
        Ok(missing)
    };
    if missing(conn)?.is_empty() {
        return Ok(());
    }
    // Immediate, and checked again inside, for the reason `add_label_columns` gives.
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    for column in missing(&tx)? {
        tx.execute_batch(&format!(
            "ALTER TABLE session_issue_pins ADD COLUMN {column} TEXT;"
        ))?;
    }
    tx.commit()?;
    Ok(())
}

/// The assistant's Code Mode conversations: a table of their own, never a mode column, so a
/// build that knows only `assistant_messages` never shows a Code Mode message. One step that
/// only adds, and can run again.
fn add_assistant_code_messages(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS assistant_code_messages (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id INTEGER NOT NULL REFERENCES review_sessions(id) ON DELETE CASCADE,
            role TEXT NOT NULL,
            content_json TEXT NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_assistant_code_messages_session
            ON assistant_code_messages(session_id, id);",
    )?;
    Ok(())
}

/// The label `label` is stored as: checked to be a label, so that nothing but a label is
/// ever written.
fn stored_label(label: &str) -> Result<String> {
    match crate::comment_labels::label_name_problem(label) {
        None => Ok(label.to_string()),
        Some(problem) => Err(CoreError::InvalidOperation(format!(
            "invalid comment label '{label}': {problem}"
        ))),
    }
}

/// What the `tag` column of a row with `label` holds. Versions before labels read only that
/// column and know only `blocker`, `change`, `question` and `nit`, so any other label, `comment`
/// among them, is `change` for them.
fn legacy_tag(label: &str) -> &'static str {
    match SystemLabel::from_name(label) {
        Some(SystemLabel::Comment) | None => "change",
        Some(system) => system.as_str(),
    }
}

/// Whether a stored comment with `label` blocks. A row written by a version before labels has
/// no `blocking` value and blocks when its label is `blocker`, as it did then.
fn stored_blocking(label: &str, blocking: Option<bool>) -> bool {
    blocking.unwrap_or_else(|| SystemLabel::from_name(label).is_some_and(SystemLabel::blocks))
}

fn map_proposal_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CommentProposal> {
    Ok(CommentProposal {
        id: row.get(0)?,
        session_id: row.get(1)?,
        path: row.get(2)?,
        anchor_kind: AnchorKind::parse(&row.get::<_, String>(3)?),
        side: DiffSide::parse(&row.get::<_, String>(4)?),
        start_line: row.get(5)?,
        end_line: row.get(6)?,
        hunk_hash: row.get(7)?,
        blocking: stored_blocking(&row.get::<_, String>(8)?, row.get(15)?),
        label: row.get(8)?,
        body: row.get(9)?,
        snippet: row.get(10)?,
        author_name: row.get(11)?,
        state: ProposalState::parse(&row.get::<_, String>(12)?),
        comment_id: row.get(13)?,
        created_at: parse_ts(&row.get::<_, String>(14)?),
    })
}

/// Derives a file's effective status given its saved `FileReviewRecord` and current `net_diff_hash`.
pub fn derive_file_status(
    saved: Option<&FileReviewRecord>,
    current_net_diff_hash: &str,
) -> DerivedStatus {
    let Some(rec) = saved else {
        return DerivedStatus::Unreviewed;
    };
    match rec.status {
        ReviewStatus::Unreviewed => DerivedStatus::Unreviewed,
        ReviewStatus::Flagged => DerivedStatus::Flagged,
        ReviewStatus::Question => DerivedStatus::Question,
        ReviewStatus::Reviewed => {
            if rec.net_diff_hash == current_net_diff_hash {
                DerivedStatus::Reviewed
            } else {
                DerivedStatus::Stale
            }
        }
    }
}

/// The columns [`file_review_from_row`] reads, in its order.
const FILE_REVIEW_COLUMNS: &str = "session_id, path, status, net_diff_hash, \
    last_reviewed_blob_oid, last_reviewed_snapshot IS NOT NULL, reviewed_at";

/// The JSON in `column` as a [`SideMark`]; `None` for anything else that is in the cell.
fn side_mark_from_row(
    row: &rusqlite::Row<'_>,
    column: usize,
) -> rusqlite::Result<Option<SideMark>> {
    let json = row.get_ref(column)?.as_str().ok();
    Ok(json.and_then(|json| serde_json::from_str(json).ok()))
}

fn file_review_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FileReviewRecord> {
    Ok(FileReviewRecord {
        session_id: row.get(0)?,
        path: row.get(1)?,
        status: ReviewStatus::parse(&row.get::<_, String>(2)?),
        net_diff_hash: row.get(3)?,
        last_reviewed_blob_oid: row.get(4)?,
        has_snapshot: row.get::<_, i64>(5)? != 0,
        reviewed_at: parse_ts(&row.get::<_, String>(6)?),
    })
}

/// Derives each hunk's effective status using its content-based `hunk_hash` and the parent file's
/// saved review record.
///
/// When the file was previously marked `Reviewed` and has since changed, unchanged hunks remain
/// `Reviewed` while newly added or edited hunks flip to `Stale`. In a file that is `Reviewed` as
/// it is (`file_status`) a hunk without a mark of its own is reviewed: the mark was made while
/// the change was cut into other hunks (another part of the review, other whitespace).
pub fn derive_hunk_statuses(
    file_saved: Option<&FileReviewRecord>,
    file_status: DerivedStatus,
    saved_hunks: &HashMap<String, ReviewStatus>,
    current_hunk_hashes: &[String],
) -> (Vec<DerivedStatus>, FileHunkProgress) {
    let file_was_reviewed = file_saved.is_some_and(|r| r.status == ReviewStatus::Reviewed);
    let mut statuses = Vec::with_capacity(current_hunk_hashes.len());
    let mut progress = FileHunkProgress {
        total_hunks: current_hunk_hashes.len(),
        ..Default::default()
    };

    for hash in current_hunk_hashes {
        let derived = match saved_hunks.get(hash).copied() {
            Some(ReviewStatus::Reviewed) => {
                progress.reviewed_hunks += 1;
                DerivedStatus::Reviewed
            }
            Some(ReviewStatus::Flagged) => {
                progress.flagged_hunks += 1;
                DerivedStatus::Flagged
            }
            Some(ReviewStatus::Question) => {
                progress.question_hunks += 1;
                DerivedStatus::Question
            }
            Some(ReviewStatus::Unreviewed) => DerivedStatus::Unreviewed,
            None => {
                if file_status == DerivedStatus::Reviewed {
                    progress.reviewed_hunks += 1;
                    DerivedStatus::Reviewed
                } else if file_was_reviewed {
                    progress.stale_hunks += 1;
                    DerivedStatus::Stale
                } else {
                    DerivedStatus::Unreviewed
                }
            }
        };
        statuses.push(derived);
    }

    (statuses, progress)
}

fn compress_snapshot(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(bytes)?;
    Ok(encoder.finish()?)
}

fn decompress_snapshot(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut decoder = ZlibDecoder::new(bytes);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out)?;
    Ok(out)
}

/// Days since the Unix epoch, in UTC.
fn today() -> i64 {
    Utc::now().timestamp().div_euclid(86_400)
}

/// The two content ids of a key as stored: raw bytes, empty for an absent side. `None` for a
/// key whose ids are not hex, which is never stored or looked up.
fn diff_stat_key_ids(key: &StatsKey) -> Option<(Vec<u8>, Vec<u8>)> {
    Some((
        hex::decode(&key.old_oid).ok()?,
        hex::decode(&key.new_oid).ok()?,
    ))
}

type DiffStatRow = (i64, i64, i64, i64, i64, Vec<u8>);

/// Stats as the columns of their row, or `None` when they do not fit one (a hash that is
/// not SHA-256 as hex).
fn diff_stat_to_row(stats: &FileStats) -> Option<DiffStatRow> {
    let hash = hex::decode(&stats.file_hash).ok()?;
    if hash.len() != 32 {
        return None;
    }
    let flags = if stats.is_binary {
        DIFF_STAT_FLAG_BINARY
    } else {
        0
    } | if stats.truncated {
        DIFF_STAT_FLAG_TRUNCATED
    } else {
        0
    };
    Some((
        i64::try_from(stats.additions).ok()?,
        i64::try_from(stats.deletions).ok()?,
        flags,
        i64::try_from(stats.old_size).ok()?,
        i64::try_from(stats.new_size).ok()?,
        hash,
    ))
}

/// The stats a row holds, or `None` when the row is not one this version writes: a negative
/// count or size, an unknown flag, a hash of another length.
fn diff_stat_from_row(
    additions: i64,
    deletions: i64,
    flags: i64,
    old_size: i64,
    new_size: i64,
    hash: &[u8],
) -> Option<FileStats> {
    if hash.len() != 32 || flags & !(DIFF_STAT_FLAG_BINARY | DIFF_STAT_FLAG_TRUNCATED) != 0 {
        return None;
    }
    Some(FileStats {
        additions: usize::try_from(additions).ok()?,
        deletions: usize::try_from(deletions).ok()?,
        is_binary: flags & DIFF_STAT_FLAG_BINARY != 0,
        truncated: flags & DIFF_STAT_FLAG_TRUNCATED != 0,
        old_size: u64::try_from(old_size).ok()?,
        new_size: u64::try_from(new_size).ok()?,
        file_hash: hex::encode(hash),
    })
}

/// How many files of a review are done, as far as the place that says it can know, and the one
/// place that puts it into words. A list that shows a line about a review without opening it
/// knows only what was stored, so it says `marked`; `reviewed` is said only of a review whose
/// changes were compared with its marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilesDone {
    /// Counted in the opened review: a file that changed since it was marked is not among them.
    Reviewed { reviewed: u64, total: u64 },
    /// Stored `Reviewed` marks. A file that changed since still counts, and so does one that is
    /// no longer among the changes. `total` is how many files the host says it has.
    Marked { marked: u64, total: Option<u64> },
}

impl FilesDone {
    /// `3 of 31 files reviewed`, `3 of 31 files marked reviewed` or `3 files marked reviewed`;
    /// `None` when no file is marked, or the review has none.
    pub fn text(self) -> Option<String> {
        let files = |n: u64| if n == 1 { "file" } else { "files" };
        match self {
            Self::Reviewed { total: 0, .. } | Self::Marked { marked: 0, .. } => None,
            Self::Reviewed { reviewed, total } => {
                Some(format!("{reviewed} of {total} {} reviewed", files(total)))
            }
            // More marks than files: some are of files that are gone, so no part is claimed.
            Self::Marked {
                marked,
                total: Some(total),
            } if marked <= total => Some(format!(
                "{marked} of {total} {} marked reviewed",
                files(total)
            )),
            Self::Marked { marked, .. } => {
                Some(format!("{marked} {} marked reviewed", files(marked)))
            }
        }
    }
}

/// What a review database holds about the review of one branch, for a list of repositories
/// that shows a line about each without opening any: counts of what was stored, and the cached
/// pull request. Nothing here says how much of the branch is reviewed: that needs its change
/// list, which a glance never computes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewGlance {
    /// Files with a `Reviewed` mark. A file that changed since still counts.
    pub reviewed_files: u64,
    /// Files marked `Flagged` or `Question`.
    pub flagged_files: u64,
    pub open_comments: u64,
    /// Open comments that were never published to the host: local drafts. Always at most
    /// [`Self::open_comments`].
    pub unpublished_comments: u64,
    /// The head commit the review was last opened at (`review_sessions.last_head_oid`).
    pub last_opened_head: Option<String>,
    /// The number and the title of the pull request cached for the branch. The title is
    /// text a host wrote: [`ReviewGlance::line`] cuts it to one short line.
    pub pull_request: Option<(u64, String)>,
}

/// How long a glance waits for a database another process is writing. A glance is never worth
/// waiting for.
const GLANCE_WAIT: Duration = Duration::from_millis(50);

/// The most characters of a pull request title a glance shows.
const GLANCE_TITLE_CHARS: usize = 60;

impl ReviewGlance {
    /// Whether the database holds anything about the branch that is worth a line. The head
    /// the review was last opened at is not: every opened review has one.
    pub fn is_empty(&self) -> bool {
        Self {
            last_opened_head: None,
            ..self.clone()
        } == Self::default()
    }

    /// The glance as one line, such as `3 files marked reviewed · 2 open comments · PR #12
    /// Title`; `None` when there is nothing to say.
    pub fn line(&self) -> Option<String> {
        self.line_with(None)
    }

    /// [`Self::line`] for a review that is open in the app: `open` is how far it has come
    /// there, said in place of the stored marks so that every place says the same.
    pub fn line_with(&self, open: Option<FilesDone>) -> Option<String> {
        let marked = FilesDone::Marked {
            marked: self.reviewed_files,
            total: None,
        };
        let count = |n: u64, one: &str, many: &str| match n {
            0 => None,
            1 => Some(format!("1 {one}")),
            n => Some(format!("{n} {many}")),
        };
        let pull_request = self.pull_request.as_ref().map(|(number, title)| {
            // One line of plain text, whatever the host put in the title. Strip control
            // characters and Unicode bidi overrides so a title cannot reorder row text.
            let mut title: String = title
                .chars()
                .map(|c| {
                    if c.is_control() || crate::visible_text::is_bidi_control(c) {
                        ' '
                    } else {
                        c
                    }
                })
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if title.chars().count() > GLANCE_TITLE_CHARS {
                title = title.chars().take(GLANCE_TITLE_CHARS - 1).collect();
                title.push('…');
            }
            if title.is_empty() {
                format!("PR #{number}")
            } else {
                format!("PR #{number} {title}")
            }
        });
        let parts: Vec<String> = [
            open.and_then(FilesDone::text).or_else(|| marked.text()),
            count(self.flagged_files, "flagged", "flagged"),
            count(self.open_comments, "open comment", "open comments"),
            pull_request,
        ]
        .into_iter()
        .flatten()
        .collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

impl ReviewStore {
    /// Reads a [`ReviewGlance`] of the review of `branch_name` from the database at `db_path`
    /// without becoming one of its users: the database is opened read-only, is not created
    /// or migrated, and no file appears next to it. `None` when there is no database, when it
    /// has no review of that branch, and whenever it cannot be read right now (another
    /// process is writing, the file is damaged or of another version): a glance is never
    /// worth an error.
    pub fn glance(db_path: &Path, branch_name: &str) -> Option<ReviewGlance> {
        let conn = open_for_glance(db_path)?;
        let (session, last_opened_head): (i64, Option<String>) = conn
            .query_row(
                "SELECT id, last_head_oid FROM review_sessions WHERE branch_name = ?1",
                params![branch_name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .ok()?;
        let marked = |statuses: &[ReviewStatus]| -> Option<u64> {
            let mut total = 0u64;
            for status in statuses {
                total += conn
                    .query_row(
                        "SELECT COUNT(*) FROM file_reviews WHERE session_id = ?1 AND status = ?2",
                        params![session, status.as_str()],
                        |row| row.get::<_, i64>(0),
                    )
                    .ok()?
                    .max(0) as u64;
            }
            Some(total)
        };
        let reviewed_files = marked(&[ReviewStatus::Reviewed])?;
        let flagged_files = marked(&[ReviewStatus::Flagged, ReviewStatus::Question])?;
        let open_comments = conn
            .query_row(
                "SELECT COUNT(*) FROM review_comments WHERE session_id = ?1 AND state = ?2",
                params![session, CommentState::Open.as_str()],
                |row| row.get::<_, i64>(0),
            )
            .ok()?
            .max(0) as u64;
        let unpublished_comments = conn
            .query_row(
                "SELECT COUNT(*) FROM review_comments
                 WHERE session_id = ?1 AND state = ?2 AND github_comment_id IS NULL",
                params![session, CommentState::Open.as_str()],
                |row| row.get::<_, i64>(0),
            )
            .ok()?
            .max(0) as u64;
        let pull_request = conn
            .query_row(
                "SELECT pr_number, title FROM pr_cache WHERE session_id = ?1",
                params![session],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?.max(0) as u64,
                        row.get::<_, String>(1)?,
                    ))
                },
            )
            .optional()
            .ok()?;
        Some(ReviewGlance {
            reviewed_files,
            flagged_files,
            open_comments,
            unpublished_comments,
            last_opened_head,
            pull_request,
        })
    }
}

impl ReviewStore {
    /// The issue the review database at `db_path` keeps under `issue_key`, read the way
    /// [`ReviewStore::glance`] reads: read-only, nothing created, `None` whenever it cannot be
    /// read right now. For a preview card, off the UI thread.
    pub fn peek_issue_cache(db_path: &Path, issue_key: &str) -> Option<IssueInfo> {
        let conn = open_for_glance(db_path)?;
        cached_issue(&conn, issue_key).ok().flatten()
    }
}

/// Opens the database at `db_path` for [`ReviewStore::glance`]: read-only, and in a way that
/// creates no file.
///
/// A database in WAL mode is read through its `-wal` and `-shm` files. Where both are there,
/// another connection made them and this one joins it as a reader. Where there is no `-wal`
/// file nobody has the database open and everything is in the database file itself: it is
/// read as an immutable file, which takes no lock and needs no other file. If another process
/// begins writing right after the `-wal` check, this read may see stale counts or fail (which
/// [`ReviewStore::glance`] treats as `None`), and it never writes or creates any file. A
/// `-wal` file without its `-shm` would have to be recovered, which writes; that database is
/// not read.
fn open_for_glance(db_path: &Path) -> Option<Connection> {
    if !db_path.is_file() {
        return None;
    }
    let beside = |suffix: &str| {
        let mut name = db_path.as_os_str().to_os_string();
        name.push(suffix);
        Path::new(&name).exists()
    };
    let immutable = match (beside("-wal"), beside("-shm")) {
        (false, _) => true,
        (true, true) => false,
        (true, false) => return None,
    };
    let uri = sqlite_read_only_uri(db_path, immutable)?;
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(GLANCE_WAIT).ok()?;
    Some(conn)
}

/// `path` as an SQLite `file:` URI that opens it read-only. `None` for a path that is not
/// Unicode, which such a URI cannot name.
fn sqlite_read_only_uri(path: &Path, immutable: bool) -> Option<String> {
    let text = path.to_str()?;
    let mut uri = String::from("file:");
    // A Windows path with a drive letter is written `/C:/…` in a URI.
    let text = if cfg!(windows) {
        let forward = text.replace('\\', "/");
        if forward.as_bytes().get(1) == Some(&b':') {
            format!("/{forward}")
        } else {
            forward
        }
    } else {
        text.to_string()
    };
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                uri.push(byte as char);
            }
            other => uri.push_str(&format!("%{other:02X}")),
        }
    }
    uri.push_str("?mode=ro");
    if immutable {
        uri.push_str("&immutable=1");
    }
    Some(uri)
}

fn parse_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tables of comments as a version before labels created them.
    const V1_COMMENT_TABLES: &str = "
        CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        INSERT INTO meta VALUES ('schema_version', '1');
        CREATE TABLE review_sessions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            branch_name TEXT NOT NULL UNIQUE,
            base_ref_override TEXT,
            merge_base_oid TEXT,
            last_head_oid TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        INSERT INTO review_sessions (id, branch_name, created_at, updated_at)
            VALUES (1, 'feature/proj-1234-labels', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
        CREATE TABLE review_comments (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id INTEGER NOT NULL REFERENCES review_sessions(id) ON DELETE CASCADE,
            path TEXT, anchor_kind TEXT NOT NULL, side TEXT NOT NULL,
            start_line INTEGER, end_line INTEGER, hunk_hash TEXT,
            tag TEXT NOT NULL, state TEXT NOT NULL, body TEXT NOT NULL, snippet TEXT,
            github_comment_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
        );
        CREATE TABLE comment_proposals (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id INTEGER NOT NULL REFERENCES review_sessions(id) ON DELETE CASCADE,
            path TEXT, anchor_kind TEXT NOT NULL, side TEXT NOT NULL,
            start_line INTEGER, end_line INTEGER, hunk_hash TEXT,
            tag TEXT NOT NULL, body TEXT NOT NULL, snippet TEXT,
            author_name TEXT NOT NULL, state TEXT NOT NULL, comment_id INTEGER,
            created_at TEXT NOT NULL, updated_at TEXT NOT NULL
        );
    ";

    fn insert_v1_comment(conn: &Connection, tag: &str, body: &str) {
        conn.execute(
            "INSERT INTO review_comments
                (session_id, path, anchor_kind, side, tag, state, body, created_at, updated_at)
             VALUES (1, 'src/lib.rs', 'file', 'new', ?1, 'open', ?2,
                     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            params![tag, body],
        )
        .unwrap();
    }

    #[test]
    fn comments_stored_before_labels_read_as_labels_and_keep_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(V1_COMMENT_TABLES).unwrap();
            for tag in ["blocker", "change", "question", "nit"] {
                insert_v1_comment(&conn, tag, &format!("a {tag}"));
            }
            conn.execute(
                "INSERT INTO comment_proposals
                    (session_id, anchor_kind, side, tag, body, author_name, state, created_at,
                     updated_at)
                 VALUES (1, 'file', 'new', 'blocker', 'proposed', 'assistant', 'pending',
                         '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                [],
            )
            .unwrap();
        }

        let store = ReviewStore::open(&db_path).unwrap();
        let comments = store.list_comments(1, None).unwrap();
        let read: Vec<_> = comments
            .iter()
            .map(|c| (c.label.as_str(), c.blocking, c.body.as_str()))
            .collect();
        assert_eq!(
            read,
            [
                ("blocker", true, "a blocker"),
                ("change", false, "a change"),
                ("question", false, "a question"),
                ("nit", false, "a nit"),
            ]
        );
        let proposals = store.list_comment_proposals(1, false).unwrap();
        assert_eq!(
            (proposals[0].label.as_str(), proposals[0].blocking),
            ("blocker", true)
        );

        // A version before labels, still running on the same database, writes only `tag`:
        // its rows read with that label and the blocking it had then.
        insert_v1_comment(&store.conn, "blocker", "from an older version");
        insert_v1_comment(&store.conn, "nit", "also from an older version");
        let comments = store.list_comments(1, None).unwrap();
        let late: Vec<_> = comments[4..]
            .iter()
            .map(|c| (c.label.as_str(), c.blocking))
            .collect();
        assert_eq!(late, [("blocker", true), ("nit", false)]);

        // Opening again changes nothing.
        drop(store);
        let store = ReviewStore::open(&db_path).unwrap();
        assert_eq!(store.list_comments(1, None).unwrap(), comments);
    }

    #[test]
    fn a_custom_label_is_stored_as_written_and_older_versions_read_it_as_change() {
        let store = ReviewStore::open_in_memory().unwrap();
        let session = store
            .ensure_session("feature/proj-1234-labels", None, None)
            .unwrap();
        let comment = store
            .add_comment(&NewComment {
                session_id: session.id,
                path: Some("src/lib.rs".into()),
                anchor_kind: AnchorKind::File,
                side: DiffSide::New,
                start_line: None,
                end_line: None,
                hunk_hash: None,
                label: "praise".into(),
                blocking: true,
                body: "Nice and small.".into(),
                snippet: None,
            })
            .unwrap();
        let read = store.list_comments(session.id, None).unwrap();
        assert_eq!(read, [comment]);
        assert_eq!((read[0].label.as_str(), read[0].blocking), ("praise", true));
        let tag: String = store
            .conn
            .query_row("SELECT tag FROM review_comments", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tag, "change");

        let refused = store.add_comment(&NewComment {
            label: "Not A Label".into(),
            ..NewComment {
                session_id: session.id,
                path: None,
                anchor_kind: AnchorKind::Branch,
                side: DiffSide::New,
                start_line: None,
                end_line: None,
                hunk_hash: None,
                label: String::new(),
                blocking: false,
                body: "x".into(),
                snippet: None,
            }
        });
        assert!(refused.is_err());
    }

    #[test]
    fn a_cached_issue_is_peeked_read_only_and_a_missing_database_is_not_made() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");
        assert_eq!(ReviewStore::peek_issue_cache(&db_path, "#37"), None);
        assert!(!db_path.exists());
        let mut issue = IssueInfo::new(
            IssueId::github("github.com", "acme/app", 37),
            "#37",
            "github",
            "https://github.com/acme/app/issues/37",
            "Render images",
            crate::issues::state::github_issue_state("open", None),
        );
        issue.description_md = "Pictures.".into();
        issue.labels = vec!["ui".into()];
        {
            let store = ReviewStore::open(&db_path).unwrap();
            store.upsert_issue_cache(&issue).unwrap();
        }
        let peeked = ReviewStore::peek_issue_cache(&db_path, "#37").unwrap();
        assert_eq!(peeked.title, "Render images");
        assert_eq!(peeked.url, issue.url);
        assert_eq!(peeked.id, issue.id);
        assert_eq!(peeked.state.category, StateCategory::Open);
        assert_eq!(peeked.labels, ["ui"]);
        assert_eq!(ReviewStore::peek_issue_cache(&db_path, "#38"), None);
    }

    #[test]
    fn comments_stored_before_edits_existed_read_as_never_edited() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(V1_COMMENT_TABLES).unwrap();
            insert_v1_comment(&conn, "nit", "written long ago");
        }
        let store = ReviewStore::open(&db_path).unwrap();
        let comments = store.list_comments(1, None).unwrap();
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].edited_at, None);
        assert_eq!(
            comments[0].created_at.to_rfc3339(),
            "2026-01-01T00:00:00+00:00"
        );

        // A version without the column, on the same database, writes rows without it.
        insert_v1_comment(&store.conn, "change", "from an older version");
        drop(store);
        let store = ReviewStore::open(&db_path).unwrap();
        let comments = store.list_comments(1, None).unwrap();
        assert!(comments.iter().all(|c| c.edited_at.is_none()));
    }

    #[test]
    fn a_card_folded_by_hand_stays_folded_until_the_state_changes() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");
        let store = ReviewStore::open(&db_path).unwrap();
        let session = store
            .ensure_session("feature/proj-1234-folds", None, None)
            .unwrap();
        let comment = line_comment(&store, session.id);
        assert_eq!(comment.fold, CardFold::default());

        store.set_comment_collapsed(comment.id, Some(true)).unwrap();
        drop(store);
        // Stored with the review: another process (or a restart) reads it.
        let store = ReviewStore::open(&db_path).unwrap();
        let read = store.list_comments(session.id, None).unwrap().remove(0);
        assert_eq!(read.fold.collapsed, Some(true));
        // Folding changes nothing about the comment.
        assert_eq!(
            (read.state, read.updated_at),
            (comment.state, comment.updated_at)
        );

        // Setting the state it already has keeps the fold.
        store.reopen_comment(comment.id).unwrap();
        let read = store.list_comments(session.id, None).unwrap().remove(0);
        assert_eq!(
            read.fold,
            CardFold {
                collapsed: Some(true),
                state_changed_at: None
            }
        );

        // A change of state (an agent marking it addressed among them) puts the card back to
        // what its new state has, and records when.
        store.mark_comment_addressed(comment.id).unwrap();
        let read = store.list_comments(session.id, None).unwrap().remove(0);
        assert_eq!(read.fold.collapsed, None);
        let changed = read
            .fold
            .state_changed_at
            .expect("a change of state is recorded");
        assert_eq!(changed, read.updated_at);

        store
            .set_comment_collapsed(comment.id, Some(false))
            .unwrap();
        store.resolve_comment_by_human(comment.id).unwrap();
        let read = store.list_comments(session.id, None).unwrap().remove(0);
        assert_eq!(read.fold.collapsed, None);
        assert!(read.fold.state_changed_at.unwrap() >= changed);

        assert!(matches!(
            store.set_comment_collapsed(9999, Some(true)),
            Err(CoreError::NotFound(_))
        ));
    }

    #[test]
    fn comments_stored_before_folds_existed_are_as_their_state_has_them() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(V1_COMMENT_TABLES).unwrap();
            insert_v1_comment(&conn, "nit", "written long ago");
        }
        let store = ReviewStore::open(&db_path).unwrap();
        let comments = store.list_comments(1, None).unwrap();
        assert_eq!(comments[0].fold, CardFold::default());
    }

    #[test]
    fn a_pull_request_cached_before_its_discussion_was_read_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");
        let session_id = {
            let store = ReviewStore::open(&db_path).unwrap();
            let session = store
                .ensure_session("feature/proj-1234", None, None)
                .unwrap();
            session.id
        };
        {
            // The table and the thread JSON as the version before wrote them.
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch("ALTER TABLE pr_cache DROP COLUMN discussion_json;")
                .unwrap();
            conn.execute(
                "INSERT INTO pr_cache
                    (session_id, provider, pr_number, url, title, body, base_ref, head_ref, state,
                     checks_json, threads_json, fetched_at)
                 VALUES (?1, 'github', 7, 'https://github.com/acme/platform/pull/7', 'PROJ-1234',
                         '', 'main', 'feature/proj-1234', 'open', '[]', ?2,
                         '2026-01-01T10:00:00+00:00')",
                params![
                    session_id,
                    r#"[{"id":"t1","path":"src/a.rs","line":3,"side":"new","is_resolved":true,
                        "comments":[{"id":"c1","author":"alice","body":"Why?",
                                     "created_at":"2026-01-01T10:00:00Z"}]}]"#
                ],
            )
            .unwrap();
        }
        let store = ReviewStore::open(&db_path).unwrap();
        let pr = store.get_pr_cache(session_id).unwrap().unwrap();
        assert_eq!(pr.threads.len(), 1);
        assert_eq!(pr.threads[0].line, Some(3));
        assert!(pr.threads[0].is_resolved);
        assert!(!pr.threads[0].is_outdated);
        assert_eq!(pr.threads[0].comments[0].url, None);
        assert_eq!(pr.discussion, crate::providers::PrDiscussion::default());

        // Written again, the discussion is kept.
        let mut fetched = pr.clone();
        fetched
            .discussion
            .conversation
            .push(crate::providers::PrThreadComment {
                id: "ic1".into(),
                author: "carol".into(),
                body: "Rebased.".into(),
                ..Default::default()
            });
        fetched.discussion.cut.threads = true;
        // What the host says of the pull request as a whole is kept with it.
        fetched.discussion.facts.author = Some("carol".into());
        fetched.discussion.facts.merge = crate::providers::MergeState::Conflicts;
        let stored = store.upsert_pr_cache(session_id, &fetched).unwrap();
        let read = store.get_pr_cache(session_id).unwrap().unwrap();
        assert_eq!(read.discussion, stored.discussion);
        assert_eq!(read.discussion.facts, fetched.discussion.facts);
        assert_eq!(
            read.discussion.conversation,
            fetched.discussion.conversation
        );

        // A version before discussions syncs again: it writes the row and leaves the column,
        // whose discussion is then another fetch's.
        store
            .conn
            .execute(
                "UPDATE pr_cache SET fetched_at = '2026-02-01T10:00:00+00:00', threads_json = '[]'",
                [],
            )
            .unwrap();
        let read = store.get_pr_cache(session_id).unwrap().unwrap();
        assert_eq!(read.discussion, crate::providers::PrDiscussion::default());
    }

    #[test]
    fn a_sync_that_could_not_read_a_part_keeps_the_part_read_before() {
        let store = ReviewStore::open_in_memory().unwrap();
        let session = store
            .ensure_session("feature/proj-1234", None, None)
            .unwrap();
        let good = crate::providers::sample_discussion_context()
            .pull_request
            .unwrap();
        store.upsert_pr_cache(session.id, &good).unwrap();

        let mut failed = good.clone();
        failed.threads.clear();
        failed.discussion.conversation.clear();
        failed.discussion.unread.threads = true;
        failed.title = "Renamed".into();
        let stored = store.upsert_pr_cache(session.id, &failed).unwrap();
        let read = store.get_pr_cache(session.id).unwrap().unwrap();
        assert_eq!(read, stored);
        assert_eq!(read.title, "Renamed", "what was read is written");
        assert_eq!(
            read.threads.len(),
            good.threads.len(),
            "the threads are kept"
        );
        assert!(
            read.discussion.conversation.is_empty(),
            "an empty part that was read stays empty"
        );
        assert!(read.discussion.kept_earlier);
        assert!(read.discussion.notes()[0].contains("earlier sync"));
    }

    #[test]
    fn checks_that_could_not_be_read_are_kept_for_the_same_commit_only() {
        use crate::providers::{ChecksRead, CiCheck, PullRequestInfo};
        let store = ReviewStore::open_in_memory().unwrap();
        let session = store.ensure_session("feature/x", None, None).unwrap();
        let check = |name: &str, how: &str| CiCheck {
            name: name.into(),
            status: "completed".into(),
            conclusion: Some(how.into()),
            ..CiCheck::default()
        };
        let mut read = PullRequestInfo {
            provider: "github".into(),
            number: 7,
            checks: vec![check("build", "failure"), check("lint", "success")],
            ..PullRequestInfo::default()
        };
        read.discussion.facts.checks_read = ChecksRead::All;
        read.discussion.facts.head_sha = Some("abc".into());
        let first = store.upsert_pr_cache(session.id, &read).unwrap();
        assert_eq!(first.facts().checks_kept_from, None);

        // The request for the runs failed, the one for the statuses did not.
        let mut failed = read.clone();
        failed.checks = vec![check("lint", "failure")];
        failed.discussion.facts.checks_read = ChecksRead::Unknown;
        for _ in 0..2 {
            let kept = store.upsert_pr_cache(session.id, &failed).unwrap();
            assert_eq!(store.get_pr_cache(session.id).unwrap().unwrap(), kept);
            let named = |name: &str| kept.checks.iter().find(|c| c.name == name).unwrap();
            assert_eq!(kept.checks.len(), 2);
            let failure = Some("failure".to_string());
            assert_eq!(named("build").conclusion, failure);
            assert_eq!(named("lint").conclusion, failure);
            // Said to be from the first read, also after another one that failed.
            assert_eq!(kept.facts().checks_kept_from, Some(first.fetched_at));
        }

        // Checks of another commit say nothing about this one.
        failed.checks.clear();
        failed.discussion.facts.head_sha = Some("def".into());
        let other = store.upsert_pr_cache(session.id, &failed).unwrap();
        assert!(other.checks.is_empty());
        assert_eq!(other.facts().checks_kept_from, None);

        // A read that worked replaces what was kept.
        let again = store.upsert_pr_cache(session.id, &read).unwrap();
        assert_eq!(again.facts().checks_kept_from, None);
    }

    #[test]
    fn what_an_older_version_stored_is_not_taken_for_a_whole_read() {
        use crate::providers::{ChecksRead, PrReviewThread, PullRequestInfo};
        let store = ReviewStore::open_in_memory().unwrap();
        let session = store.ensure_session("feature/x", None, None).unwrap();
        let mut pr = PullRequestInfo {
            provider: "github".into(),
            number: 7,
            threads: vec![PrReviewThread {
                id: "PRRT_x".into(),
                ..PrReviewThread::default()
            }],
            ..PullRequestInfo::default()
        };
        pr.discussion.facts.checks_read = ChecksRead::All;
        pr.discussion.facts.author = Some("carol".into());
        store.upsert_pr_cache(session.id, &pr).unwrap();
        let read = store.get_pr_cache(session.id).unwrap().unwrap();
        assert_eq!(read.facts().checks_read, ChecksRead::All);
        assert!(!read.discussion.resolved_unknown);

        // The same row without the fields, and with one this version does not know.
        for old in ["", r#""checks_read":"newer","#] {
            let sql = "UPDATE pr_cache SET discussion_json = replace(discussion_json, \
                       '\"checks_read\":\"all\",', ?1)";
            store.upsert_pr_cache(session.id, &pr).unwrap();
            assert_eq!(store.conn.execute(sql, params![old]).unwrap(), 1);
            let read = store.get_pr_cache(session.id).unwrap().unwrap();
            assert_eq!(read.facts().author.as_deref(), Some("carol"));
            assert_eq!(read.facts().checks_read, ChecksRead::Unknown, "{old}");
        }

        // A thread read over REST has a comment's number for an id.
        pr.threads[0].id = "123456".into();
        store.upsert_pr_cache(session.id, &pr).unwrap();
        let read = store.get_pr_cache(session.id).unwrap().unwrap();
        assert!(read.discussion.resolved_unknown);
    }

    #[test]
    fn a_discussion_that_cannot_be_read_is_an_empty_one() {
        let store = ReviewStore::open_in_memory().unwrap();
        let session = store
            .ensure_session("feature/proj-1234", None, None)
            .unwrap();
        let pr = crate::providers::sample_discussion_context()
            .pull_request
            .unwrap();
        let stored = store.upsert_pr_cache(session.id, &pr).unwrap();
        assert_eq!(store.get_pr_cache(session.id).unwrap().unwrap(), stored);
        store
            .conn
            .execute("UPDATE pr_cache SET discussion_json = '{not json'", [])
            .unwrap();
        let read = store.get_pr_cache(session.id).unwrap().unwrap();
        assert_eq!(read.discussion, crate::providers::PrDiscussion::default());
        assert_eq!(read.threads.len(), pr.threads.len());
    }

    fn line_comment(store: &ReviewStore, session_id: i64) -> ReviewComment {
        store
            .add_comment(&NewComment {
                session_id,
                path: Some("src/lib.rs".into()),
                anchor_kind: AnchorKind::Line,
                side: DiffSide::Old,
                start_line: Some(12),
                end_line: Some(12),
                hunk_hash: Some("abc".into()),
                label: "nit".into(),
                blocking: false,
                body: "trailing space".into(),
                snippet: Some("let x = 1; ".into()),
            })
            .unwrap()
    }

    #[test]
    fn an_edit_changes_the_body_and_the_label_and_nothing_else() {
        let store = ReviewStore::open_in_memory().unwrap();
        let session = store
            .ensure_session("feature/proj-1234-edits", None, None)
            .unwrap();
        let comment = line_comment(&store, session.id);
        store.mark_comment_addressed(comment.id).unwrap();
        store
            .add_reply(comment.id, AuthorKind::Agent, "assistant", "Fixed.")
            .unwrap();
        let before = store.list_comments(session.id, None).unwrap().remove(0);
        // A reply and a change of state are not edits.
        assert_eq!(before.edited_at, None);

        let outcome = store
            .edit_comment(
                comment.id,
                &CommentEdit {
                    label: "blocker".into(),
                    blocking: true,
                    body: "  this breaks the build  ".into(),
                },
            )
            .unwrap();
        assert_eq!(outcome, EditOutcome::Edited);
        let after = store.list_comments(session.id, None).unwrap().remove(0);
        assert_eq!(
            (after.label.as_str(), after.blocking, after.body.as_str()),
            ("blocker", true, "this breaks the build")
        );
        let edited_at = after.edited_at.expect("an edit sets edited_at");
        assert!(edited_at >= before.created_at);
        assert_eq!(after.updated_at, edited_at);
        // What it is anchored to, its state and its replies are as they were.
        let unchanged = ReviewComment {
            label: before.label.clone(),
            blocking: before.blocking,
            body: before.body.clone(),
            updated_at: before.updated_at,
            edited_at: None,
            ..after.clone()
        };
        assert_eq!(unchanged, before);
        let tag: String = store
            .conn
            .query_row("SELECT tag FROM review_comments", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tag, "blocker");

        // An edit that says what the comment says writes nothing.
        let same = CommentEdit {
            label: "blocker".into(),
            blocking: true,
            body: "this breaks the build".into(),
        };
        assert_eq!(
            store.edit_comment(comment.id, &same).unwrap(),
            EditOutcome::Unchanged
        );
        assert_eq!(store.list_comments(session.id, None).unwrap()[0], after);

        // Only `blocking` changing is an edit too.
        let unblocked = CommentEdit {
            blocking: false,
            ..same.clone()
        };
        assert_eq!(
            store.edit_comment(comment.id, &unblocked).unwrap(),
            EditOutcome::Edited
        );
        assert!(!store.list_comments(session.id, None).unwrap()[0].blocking);

        for refused in [
            CommentEdit {
                body: "   ".into(),
                ..same.clone()
            },
            CommentEdit {
                label: "Not A Label".into(),
                ..same.clone()
            },
        ] {
            assert!(store.edit_comment(comment.id, &refused).is_err());
        }
        assert!(matches!(
            store.edit_comment(9999, &same),
            Err(CoreError::NotFound(_))
        ));
    }

    #[test]
    fn a_published_comment_cannot_be_edited() {
        let store = ReviewStore::open_in_memory().unwrap();
        let session = store
            .ensure_session("feature/proj-1234-edits", None, None)
            .unwrap();
        let published = line_comment(&store, session.id);
        let local = line_comment(&store, session.id);
        let review = "https://github.com/acme/platform/pull/7#pullrequestreview-1";
        store
            .mark_comments_published(&[(&published).into()], review)
            .unwrap();
        // Published again later, it keeps the review it first went out in.
        store
            .mark_comments_published(&[(&published).into()], "review #2")
            .unwrap();

        let read = store.list_comments(session.id, None).unwrap();
        assert_eq!(read[0].github_comment_id.as_deref(), Some(review));
        assert_eq!(read[1].github_comment_id, None);

        let edit = CommentEdit {
            label: "nit".into(),
            blocking: false,
            body: "reworded".into(),
        };
        let refused = store.edit_comment(published.id, &edit).unwrap_err();
        assert!(
            refused.to_string().contains("published to GitHub"),
            "{refused}"
        );
        assert_eq!(store.list_comments(session.id, None).unwrap()[0], read[0]);
        assert_eq!(
            store.edit_comment(local.id, &edit).unwrap(),
            EditOutcome::Edited
        );
    }

    #[test]
    fn a_comment_edited_while_its_review_was_sent_is_not_locked() {
        let store = ReviewStore::open_in_memory().unwrap();
        let session = store
            .ensure_session("feature/proj-1234-edits", None, None)
            .unwrap();
        let comment = line_comment(&store, session.id);
        let sent: PublishedComment = (&comment).into();
        // Edited after the review was built and before GitHub answered.
        for edit in [
            CommentEdit {
                label: "nit".into(),
                blocking: false,
                body: "reworded".into(),
            },
            CommentEdit {
                label: "nit".into(),
                blocking: true,
                body: comment.body.clone(),
            },
        ] {
            store.edit_comment(comment.id, &edit).unwrap();
            store
                .mark_comments_published(std::slice::from_ref(&sent), "review #1")
                .unwrap();
            let read = store.list_comments(session.id, None).unwrap();
            assert_eq!(read[0].github_comment_id, None, "{edit:?}");
        }
        // As sent again, it is locked.
        store
            .edit_comment(
                comment.id,
                &CommentEdit {
                    label: "nit".into(),
                    blocking: false,
                    body: comment.body.clone(),
                },
            )
            .unwrap();
        store.mark_comments_published(&[sent], "review #1").unwrap();
        let read = store.list_comments(session.id, None).unwrap();
        assert_eq!(read[0].github_comment_id.as_deref(), Some("review #1"));
    }

    #[test]
    fn wal_store_tracks_sessions_stale_hunks_and_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");
        let store = ReviewStore::open(&db_path).unwrap();

        let session = store
            .ensure_session("feat/ai-review", Some("abc123"), Some("def456"))
            .unwrap();
        assert_eq!(session.branch_name, "feat/ai-review");

        // Review a file with two hunks and persist a snapshot.
        store
            .set_file_review(
                session.id,
                "src/lib.rs",
                ReviewStatus::Reviewed,
                "hash_v1",
                Some("oid1"),
                Some(b"fn a() { 1 }\nfn b() { 2 }\n"),
            )
            .unwrap();
        store
            .set_all_hunks_review(
                session.id,
                "src/lib.rs",
                &["hunk_a", "hunk_b"],
                ReviewStatus::Reviewed,
            )
            .unwrap();

        // Snapshot round-trip
        let snap = store
            .load_file_snapshot(session.id, "src/lib.rs")
            .unwrap()
            .unwrap();
        assert_eq!(snap, b"fn a() { 1 }\nfn b() { 2 }\n");

        // AI edits hunk_b -> hunk_b_v2, hunk_a unchanged.
        let file_recs = store.list_file_reviews(session.id).unwrap();
        let file_rec = file_recs.get("src/lib.rs");
        assert_eq!(
            derive_file_status(file_rec, "hash_v1"),
            DerivedStatus::Reviewed
        );
        assert_eq!(
            derive_file_status(file_rec, "hash_v2"),
            DerivedStatus::Stale
        );

        let saved_hunks = store.list_hunk_reviews(session.id, "src/lib.rs").unwrap();
        let (statuses, progress) = derive_hunk_statuses(
            file_rec,
            DerivedStatus::Stale,
            &saved_hunks,
            &["hunk_a".to_string(), "hunk_b_v2".to_string()],
        );
        assert_eq!(
            statuses,
            vec![DerivedStatus::Reviewed, DerivedStatus::Stale]
        );
        assert_eq!(progress.reviewed_hunks, 1);
        assert_eq!(progress.stale_hunks, 1);
    }

    #[test]
    fn comment_proposals_stay_drafts_until_a_human_accepts_them() {
        let store = ReviewStore::open_in_memory().unwrap();
        let session = store.ensure_session("feat/assistant", None, None).unwrap();
        let draft = NewComment {
            session_id: session.id,
            path: Some("src/auth.rs".into()),
            anchor_kind: AnchorKind::Line,
            side: DiffSide::New,
            start_line: Some(42),
            end_line: Some(42),
            hunk_hash: Some("hh1".into()),
            label: "blocker".into(),
            blocking: true,
            body: "  Token expiry is never checked.  ".into(),
            snippet: Some("+let exp = token.exp;".into()),
        };

        let first = store.add_comment_proposal(&draft, "assistant").unwrap();
        let second = store.add_comment_proposal(&draft, "assistant").unwrap();
        assert_eq!(first.state, ProposalState::Pending);
        assert_eq!(first.body, "Token expiry is never checked.");
        assert_eq!(first.location(), "src/auth.rs:42");
        assert!(store.list_comments(session.id, None).unwrap().is_empty());
        assert_eq!(
            store
                .list_comment_proposals(session.id, true)
                .unwrap()
                .len(),
            2
        );

        let comment = store.accept_comment_proposal(first.id).unwrap();
        assert_eq!(comment.state, CommentState::Open);
        assert_eq!(comment.label, "blocker");
        assert_eq!(comment.start_line, Some(42));
        assert!(store.accept_comment_proposal(first.id).is_err());

        store.dismiss_comment_proposal(second.id).unwrap();
        assert!(store.dismiss_comment_proposal(second.id).is_err());
        assert!(
            store
                .list_comment_proposals(session.id, true)
                .unwrap()
                .is_empty()
        );

        let all = store.list_comment_proposals(session.id, false).unwrap();
        assert_eq!(all[0].state, ProposalState::Accepted);
        assert_eq!(all[0].comment_id, Some(comment.id));
        assert_eq!(all[1].state, ProposalState::Dismissed);
        assert_eq!(store.list_comments(session.id, None).unwrap().len(), 1);

        let mut empty = draft;
        empty.body = "   ".into();
        assert!(store.add_comment_proposal(&empty, "assistant").is_err());
    }

    #[test]
    fn a_proposal_can_be_accepted_with_another_text_and_label() {
        let store = ReviewStore::open_in_memory().unwrap();
        let session = store.ensure_session("feat/assistant", None, None).unwrap();
        let draft = NewComment {
            session_id: session.id,
            path: Some("src/auth.rs".into()),
            anchor_kind: AnchorKind::Line,
            side: DiffSide::Old,
            start_line: Some(42),
            end_line: Some(43),
            hunk_hash: Some("hh1".into()),
            label: "blocker".into(),
            blocking: true,
            body: "Token expiry is never checked.".into(),
            snippet: Some("-let exp = token.exp;".into()),
        };
        let proposal = store.add_comment_proposal(&draft, "assistant").unwrap();
        let edit = |body: &str| CommentEdit {
            label: "nit".into(),
            blocking: false,
            body: body.into(),
        };

        // A text that is no comment changes nothing: the suggestion still waits.
        assert!(
            store
                .accept_edited_proposal(proposal.id, &edit("  "))
                .is_err()
        );
        assert!(store.list_comments(session.id, None).unwrap().is_empty());
        assert_eq!(
            store
                .list_comment_proposals(session.id, true)
                .unwrap()
                .len(),
            1
        );

        let comment = store
            .accept_edited_proposal(proposal.id, &edit("Check the expiry."))
            .unwrap();
        assert_eq!(
            (
                comment.label.as_str(),
                comment.blocking,
                comment.body.as_str()
            ),
            ("nit", false, "Check the expiry.")
        );
        // It stays where the assistant put it.
        assert_eq!(comment.side, DiffSide::Old);
        assert_eq!((comment.start_line, comment.end_line), (Some(42), Some(43)));
        assert_eq!(comment.snippet, draft.snippet);
        assert!(
            store
                .accept_edited_proposal(proposal.id, &edit("Again."))
                .is_err()
        );
        assert_eq!(store.list_comments(session.id, None).unwrap().len(), 1);
    }

    #[test]
    fn assistant_messages_round_trip_per_session_and_clear() {
        let store = ReviewStore::open_in_memory().unwrap();
        let one = store.ensure_session("feat/one", None, None).unwrap();
        let two = store.ensure_session("feat/two", None, None).unwrap();

        for i in 0..5 {
            store
                .append_assistant_message(one.id, "user", &format!("{{\"n\":{i}}}"))
                .unwrap();
        }
        store
            .append_assistant_message(two.id, "assistant", "{}")
            .unwrap();

        let recent = store.list_assistant_messages(one.id, 3).unwrap();
        let bodies: Vec<&str> = recent.iter().map(|m| m.content_json.as_str()).collect();
        assert_eq!(bodies, vec!["{\"n\":2}", "{\"n\":3}", "{\"n\":4}"]);
        assert_eq!(recent[0].role, "user");

        store.clear_assistant_messages(one.id).unwrap();
        assert!(
            store
                .list_assistant_messages(one.id, 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(store.list_assistant_messages(two.id, 10).unwrap().len(), 1);
    }

    #[test]
    fn code_mode_messages_live_in_a_table_of_their_own() {
        let store = ReviewStore::open_in_memory().unwrap();
        let session = store.ensure_session("feat/one", None, None).unwrap();
        store
            .append_assistant_message(session.id, "user", "{\"ask\":1}")
            .unwrap();
        store
            .append_assistant_code_message(session.id, "user", "{\"code\":1}")
            .unwrap();

        let ask = store.list_assistant_messages(session.id, 10).unwrap();
        let code = store.list_assistant_code_messages(session.id, 10).unwrap();
        assert_eq!(ask.len(), 1);
        assert_eq!(ask[0].content_json, "{\"ask\":1}");
        assert_eq!(code.len(), 1);
        assert_eq!(code[0].content_json, "{\"code\":1}");

        // Neither table has a column that says which conversation a message is of.
        for table in ["assistant_messages", "assistant_code_messages"] {
            let columns: Vec<String> = store
                .conn
                .prepare(&format!("PRAGMA table_info({table})"))
                .unwrap()
                .query_map([], |row| row.get::<_, String>(1))
                .unwrap()
                .map(|column| column.unwrap())
                .collect();
            assert_eq!(
                columns,
                ["id", "session_id", "role", "content_json", "created_at"],
                "{table}"
            );
        }

        // Clearing one conversation leaves the other.
        store.clear_assistant_code_messages(session.id).unwrap();
        assert!(
            store
                .list_assistant_code_messages(session.id, 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store.list_assistant_messages(session.id, 10).unwrap().len(),
            1
        );
        store
            .append_assistant_code_message(session.id, "user", "{}")
            .unwrap();
        store.clear_assistant_messages(session.id).unwrap();
        assert_eq!(
            store
                .list_assistant_code_messages(session.id, 10)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn autolinks_upsert_list_remove_and_ignore_prefix_case() {
        use crate::autolinks::link;
        let store = ReviewStore::open_in_memory().unwrap();
        let jira = link("PROJ-", "https://jira.example.com/browse/PROJ-<num>", true);
        assert_eq!(store.upsert_autolink(&jira).unwrap(), Upsert::Added);
        assert_eq!(store.upsert_autolink(&jira).unwrap(), Upsert::Unchanged);
        let moved = link("proj-", "https://jira.example.com/issue/<num>", false);
        assert_eq!(store.upsert_autolink(&moved).unwrap(), Upsert::Updated);
        assert_eq!(store.list_autolinks().unwrap(), vec![moved]);
        assert!(
            store
                .upsert_autolink(&link("B", "ftp://x/<num>", true))
                .is_err()
        );
        assert!(store.remove_autolink("PROJ-").unwrap());
        assert!(!store.remove_autolink("PROJ-").unwrap());
        assert!(store.list_autolinks().unwrap().is_empty());
    }

    #[test]
    fn autolink_import_merges_by_default_and_replaces_on_request() {
        use crate::autolinks::link;
        let store = ReviewStore::open_in_memory().unwrap();
        store
            .upsert_autolink(&link("OLD-", "https://old.example.com/<num>", true))
            .unwrap();
        store
            .upsert_autolink(&link("proj-", "https://stale.example.com/<num>", true))
            .unwrap();
        let links = vec![
            link("PROJ-", "https://jira.example.com/browse/PROJ-<num>", false),
            link("TICKET-", "https://t.example.com/<num>", true),
        ];

        let merged = store.import_autolinks(&links, false).unwrap();
        assert_eq!(
            merged,
            ImportStats {
                added: 1,
                updated: 1,
                unchanged: 0,
                removed: 0
            }
        );
        let stored = store.list_autolinks().unwrap();
        let prefixes: Vec<&str> = stored.iter().map(|l| l.key_prefix.as_str()).collect();
        assert_eq!(prefixes, ["OLD-", "PROJ-", "TICKET-"]);
        assert!(!stored[1].is_alphanumeric);

        let again = store.import_autolinks(&links, true).unwrap();
        assert_eq!(
            again,
            ImportStats {
                added: 0,
                updated: 0,
                unchanged: 2,
                removed: 1
            }
        );
        assert_eq!(store.list_autolinks().unwrap(), links);
    }

    fn acme() -> HostedRepository {
        HostedRepository {
            host: "github.com".into(),
            path: "acme/app".into(),
        }
    }

    fn whole(links: Vec<Autolink>) -> LinkPatterns {
        LinkPatterns::Read { links, cut: false }
    }

    #[test]
    fn patterns_past_the_most_that_are_kept_are_cut_and_not_called_unusable() {
        use crate::autolinks::link;
        let store = ReviewStore::open_in_memory().unwrap();
        let now = DateTime::from_timestamp(1_790_000_000, 0).unwrap();
        let good = |n: usize| link(&format!("A{n}-"), "https://a.example.com/<num>", true);
        let says = |links: Vec<Autolink>| {
            store
                .store_host_patterns(&acme(), "GitHub", "acme/app", &whole(links), now)
                .unwrap();
            let read = store.host_patterns(&acme()).unwrap().unwrap();
            (read.links.len(), read.left_out, read.cut)
        };
        let bad = link("X-", "javascript:alert(<num>)", true);
        let mut links = vec![bad.clone()];
        links.extend((0..MAX_HOST_PATTERNS).map(good));
        assert_eq!(says(links.clone()), (MAX_HOST_PATTERNS, 1, false));
        links.push(good(MAX_HOST_PATTERNS));
        assert_eq!(says(links), (MAX_HOST_PATTERNS, 1, true));
        assert_eq!(says(vec![good(1)]), (1, 0, false));
    }

    #[test]
    fn a_table_of_reads_without_the_newest_columns_gets_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("glintdiff.db");
        let now = DateTime::from_timestamp(1_790_000_000, 0).unwrap();
        {
            let store = ReviewStore::open(&path).unwrap();
            store
                .store_host_patterns(&acme(), "GitHub", "acme/app", &whole(Vec::new()), now)
                .unwrap();
            for column in ["cut", "not_read", "not_read_at"] {
                store
                    .conn
                    .execute_batch(&format!(
                        "ALTER TABLE host_autolink_reads DROP COLUMN {column}"
                    ))
                    .unwrap();
            }
        }
        let store = ReviewStore::open(&path).unwrap();
        let read = store.host_patterns(&acme()).unwrap().unwrap();
        assert_eq!(
            (read.read_at, read.cut, read.not_read),
            (Some(now), false, None)
        );
    }

    #[test]
    fn a_read_of_the_host_takes_the_place_of_the_one_before() {
        use crate::autolinks::link;
        let store = ReviewStore::open_in_memory().unwrap();
        let own = link("OWN-", "https://own.example.com/<num>", false);
        store.upsert_autolink(&own).unwrap();
        assert_eq!(store.host_patterns(&acme()).unwrap(), None);

        let now = DateTime::from_timestamp(1_790_000_000, 0).unwrap();
        let says = |links: &[Autolink]| {
            store
                .store_host_patterns(&acme(), "GitHub", "acme/app", &whole(links.to_vec()), now)
                .unwrap();
            store.host_patterns(&acme()).unwrap().unwrap()
        };
        let a = link("A-", "https://a.example.com/<num>", true);
        let b = link("B-", "https://b.example.com/<num>", false);
        let read = says(&[
            b.clone(),
            a.clone(),
            link("a-", "https://twice.example.com/<num>", true),
            link("X-", "javascript:alert(<num>)", true),
        ]);
        assert_eq!(read.links, [a.clone(), b.clone()]);
        assert_eq!((read.left_out, read.read_at), (2, Some(now)));
        assert_eq!(read.not_shown, None);

        // What is gone there is gone here, and nothing of it touches the patterns made here.
        let only_b = std::slice::from_ref(&b);
        assert_eq!(says(only_b).links, only_b);
        assert_eq!(store.list_autolinks().unwrap(), [own]);

        // Not shown any more: the ones that were read stay, with the reason.
        store
            .store_host_patterns(
                &acme(),
                "GitHub",
                "acme/app",
                &LinkPatterns::NotShown("Admins only.".into()),
                now,
            )
            .unwrap();
        let read = store.host_patterns(&acme()).unwrap().unwrap();
        assert_eq!(read.links, [b]);
        assert_eq!(read.not_shown.as_deref(), Some("Admins only."));
        assert!(says(&[]).links.is_empty());
    }

    #[test]
    fn patterns_of_one_hosted_repository_are_not_those_of_another() {
        use crate::autolinks::link;
        let store = ReviewStore::open_in_memory().unwrap();
        let a = link("A-", "https://a.example.com/<num>", true);
        let now = DateTime::from_timestamp(1_790_000_000, 0).unwrap();
        let said = whole(vec![a.clone()]);
        store
            .store_host_patterns(&acme(), "GitHub", "acme/app", &said, now)
            .unwrap();
        for (host, path) in [
            ("github.com", "fork/app"),
            ("github.example.com", "acme/app"),
        ] {
            let other = HostedRepository {
                host: host.into(),
                path: path.into(),
            };
            assert_eq!(store.host_patterns(&other).unwrap(), None);
        }
        let same = HostedRepository {
            host: "GitHub.com".into(),
            path: "Acme/App".into(),
        };
        assert_eq!(store.host_patterns(&same).unwrap().unwrap().links, [a]);
    }

    #[test]
    fn an_invalid_autolink_import_writes_nothing() {
        use crate::autolinks::link;
        let store = ReviewStore::open_in_memory().unwrap();
        let jira = link("PROJ-", "https://jira.example.com/browse/PROJ-<num>", true);
        store.upsert_autolink(&jira).unwrap();
        let links = vec![
            link("OK-", "https://ok.example.com/<num>", true),
            link("BAD-", "javascript:alert(<num>)", true),
        ];
        let err = store
            .import_autolinks(&links, true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("BAD-"), "{err}");
        assert_eq!(store.list_autolinks().unwrap(), vec![jira]);
    }

    #[test]
    fn a_row_edited_with_sql_is_listed_but_never_matched() {
        let store = ReviewStore::open_in_memory().unwrap();
        store
            .conn
            .execute(
                "INSERT INTO autolinks (key_prefix, url_template, is_alphanumeric)
                 VALUES ('BAD-', 'javascript:alert(<num>)', 0)",
                [],
            )
            .unwrap();
        let stored = store.list_autolinks().unwrap();
        assert_eq!(stored.len(), 1);
        let resolver = crate::references::LinkResolver::new(stored, None);
        assert!(resolver.patterns().is_empty());
        // Without a usable pattern the key is at most a plain `PROJ-123` shaped key: no link.
        let found = resolver.find_in_text("BAD-1");
        assert!(found.iter().all(|m| m.reference.url.is_none()));
        assert_eq!(resolver.segments("BAD-1")[0].url, None);
    }

    #[test]
    fn the_issue_pin_is_kept_per_session() {
        let store = ReviewStore::open_in_memory().unwrap();
        let a = store.ensure_session("feat/a", None, None).unwrap();
        let b = store.ensure_session("feat/b", None, None).unwrap();
        assert_eq!(store.get_issue_pin(a.id).unwrap(), IssuePin::Auto);

        store
            .set_issue_pin(a.id, &IssuePin::Pinned(" PROJ-9 ".into()))
            .unwrap();
        assert_eq!(
            store.get_issue_pin(a.id).unwrap(),
            IssuePin::Pinned("PROJ-9".into())
        );
        assert_eq!(store.get_issue_pin(b.id).unwrap(), IssuePin::Auto);

        store.set_issue_pin(a.id, &IssuePin::Cleared).unwrap();
        assert_eq!(store.get_issue_pin(a.id).unwrap(), IssuePin::Cleared);
        store.set_issue_pin(a.id, &IssuePin::Auto).unwrap();
        assert_eq!(store.get_issue_pin(a.id).unwrap(), IssuePin::Auto);
        for bad in ["  ", "A B", "A-1\x1b]0;x\x07"] {
            assert!(
                store
                    .set_issue_pin(a.id, &IssuePin::Pinned(bad.into()))
                    .is_err(),
                "{bad:?}"
            );
        }

        assert_eq!(store.github_remote_host().unwrap(), None);
        store
            .set_github_remote_host("Git.Corp.Example.com")
            .unwrap();
        store
            .set_github_remote_host("git.corp.example.com")
            .unwrap();
        assert_eq!(
            store.github_remote_host().unwrap().as_deref(),
            Some("git.corp.example.com")
        );
    }

    #[test]
    fn comment_lifecycle_enforces_open_addressed_resolved() {
        let store = ReviewStore::open_in_memory().unwrap();
        let session = store.ensure_session("main", None, None).unwrap();

        let c = store
            .add_comment(&NewComment {
                session_id: session.id,
                path: Some("src/auth.rs".into()),
                anchor_kind: AnchorKind::Line,
                side: DiffSide::New,
                start_line: Some(42),
                end_line: Some(42),
                hunk_hash: Some("hh1".into()),
                label: "blocker".into(),
                blocking: true,
                body: "Missing bounds check on token expiry".into(),
                snippet: Some("+let exp = token.exp;".into()),
            })
            .unwrap();
        assert_eq!(c.state, CommentState::Open);

        store
            .add_reply(
                c.id,
                AuthorKind::Agent,
                "claude",
                "Added expiry check in commit 1234.",
            )
            .unwrap();
        store.mark_comment_addressed(c.id).unwrap();

        let list = store.list_comments(session.id, None).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].state, CommentState::Addressed);
        assert_eq!(list[0].replies.len(), 1);

        store.resolve_comment_by_human(c.id).unwrap();
        let list = store
            .list_comments(session.id, Some("src/auth.rs"))
            .unwrap();
        assert_eq!(list[0].state, CommentState::Resolved);
    }

    // ---- Stored diff stats ---------------------------------------------------------------

    fn stats_key(path: &str, old: &str, new: &str) -> StatsKey {
        StatsKey {
            path: path.into(),
            old_oid: old.into(),
            new_oid: new.into(),
            exact_rename: false,
        }
    }

    fn stats(additions: usize, deletions: usize) -> FileStats {
        FileStats {
            additions,
            deletions,
            is_binary: false,
            truncated: false,
            old_size: 120,
            new_size: 140,
            file_hash: "ab".repeat(32),
        }
    }

    const OID_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OID_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const OID_C: &str = "cccccccccccccccccccccccccccccccccccccccc";

    fn get_one(store: &ReviewStore, key: &StatsKey) -> Option<FileStats> {
        store.get_diff_stats(&[Some(key.clone())]).remove(0)
    }

    #[test]
    fn diff_stats_are_read_back_under_exactly_their_key() {
        let store = ReviewStore::open_in_memory().unwrap();
        let key = stats_key("src/a.rs", OID_A, OID_B);
        let flagged = FileStats {
            is_binary: true,
            truncated: true,
            old_size: 3_000_000,
            ..stats(0, 0)
        };
        let added = stats_key("src/new.rs", "", OID_C);
        assert_eq!(
            store.put_diff_stats(&[(key.clone(), stats(7, 3)), (added.clone(), flagged.clone())]),
            2
        );

        assert_eq!(get_one(&store, &key), Some(stats(7, 3)));
        assert_eq!(get_one(&store, &added), Some(flagged));
        // In the order asked, with nothing for no key and for a key that is not stored.
        let other_path = stats_key("src/b.rs", OID_A, OID_B);
        assert_eq!(
            store.get_diff_stats(&[
                None,
                Some(added.clone()),
                Some(other_path),
                Some(key.clone())
            ]),
            [None, get_one(&store, &added), None, Some(stats(7, 3))]
        );

        // Every part of the key counts: the path is in the hash, the sides are the content,
        // and an exact rename in the working tree hashes differently.
        for miss in [
            stats_key("src/a.rs", OID_B, OID_A),
            stats_key("src/a.rs", OID_A, OID_C),
            stats_key("src/a.rs", OID_A, ""),
            stats_key("src/a.rs", "", OID_B),
            StatsKey {
                exact_rename: true,
                ..key.clone()
            },
        ] {
            assert_eq!(get_one(&store, &miss), None, "{miss:?}");
        }

        // Storing a key again replaces its row.
        assert_eq!(store.put_diff_stats(&[(key.clone(), stats(9, 9))]), 1);
        assert_eq!(get_one(&store, &key), Some(stats(9, 9)));
        // Ids that are not hex are never a key.
        let odd = stats_key("src/a.rs", "not hex", OID_B);
        assert_eq!(store.put_diff_stats(&[(odd.clone(), stats(1, 1))]), 0);
        assert_eq!(get_one(&store, &odd), None);
    }

    /// A row this version did not write, or cannot have written, is not served: it reads as
    /// nothing stored, and the caller computes the stats.
    #[test]
    fn a_stored_row_of_another_version_or_shape_is_ignored() {
        let store = ReviewStore::open_in_memory().unwrap();
        let key = stats_key("src/a.rs", OID_A, OID_B);
        let reset = |sql: &str| {
            assert_eq!(store.put_diff_stats(&[(key.clone(), stats(7, 3))]), 1);
            assert_eq!(get_one(&store, &key), Some(stats(7, 3)));
            store.conn.execute(sql, []).unwrap();
        };
        for damage in [
            "UPDATE diff_stat_cache SET version = version + 1",
            "UPDATE diff_stat_cache SET net_diff_hash = x'abab'",
            "UPDATE diff_stat_cache SET net_diff_hash = 'not a blob at all, text of 32 bytes.'",
            "UPDATE diff_stat_cache SET additions = -1",
            "UPDATE diff_stat_cache SET deletions = 'many'",
            "UPDATE diff_stat_cache SET flags = 64",
            "UPDATE diff_stat_cache SET new_size = -5",
        ] {
            reset(damage);
            assert_eq!(get_one(&store, &key), None, "{damage}");
            store
                .conn
                .execute("DELETE FROM diff_stat_cache", [])
                .unwrap();
        }

        // Without the table at all (a database that was damaged, or is not ours).
        store
            .conn
            .execute("DROP TABLE diff_stat_cache", [])
            .unwrap();
        assert_eq!(get_one(&store, &key), None);
        assert_eq!(store.put_diff_stats(&[(key.clone(), stats(7, 3))]), 0);
    }

    #[test]
    fn a_diff_stats_write_is_dropped_when_the_database_is_locked_or_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");
        let store = ReviewStore::open(&db_path).unwrap();
        let other = ReviewStore::open(&db_path).unwrap();
        let key = stats_key("src/a.rs", OID_A, OID_B);
        assert_eq!(store.put_diff_stats(&[(key.clone(), stats(7, 3))]), 1);

        // Another process is in the middle of a write.
        other.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        let started = std::time::Instant::now();
        let later = stats_key("src/b.rs", OID_A, OID_C);
        assert_eq!(store.put_diff_stats(&[(later.clone(), stats(1, 1))]), 0);
        assert!(
            started.elapsed() < BUSY_TIMEOUT / 2,
            "the write waited {:?} for the lock",
            started.elapsed()
        );
        // Reading still works meanwhile, and review state still waits for the lock as before.
        assert_eq!(get_one(&store, &key), Some(stats(7, 3)));
        assert_eq!(get_one(&store, &later), None);
        other.conn.execute_batch("COMMIT").unwrap();
        store
            .ensure_session("feat/after-the-lock", None, None)
            .unwrap();
        assert_eq!(store.put_diff_stats(&[(later.clone(), stats(1, 1))]), 1);

        // A database that cannot be written at all.
        store.conn.execute_batch("PRAGMA query_only = ON").unwrap();
        let third = stats_key("src/c.rs", OID_B, OID_C);
        assert_eq!(store.put_diff_stats(&[(third.clone(), stats(2, 2))]), 0);
        assert_eq!(get_one(&store, &third), None);
        assert_eq!(get_one(&store, &key), Some(stats(7, 3)));
        // Stats that have aged are read all the same; their day is simply not written.
        let far_future = today() + 20;
        assert_eq!(
            store.get_diff_stats_on(&[Some(key.clone())], far_future),
            [Some(stats(7, 3))]
        );
    }

    /// Two processes that list the same change set at the same time write the same keys.
    /// Each has its own connection; neither fails, and what is stored is whole.
    #[test]
    fn two_writers_of_the_same_diff_stats_end_with_the_same_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");
        drop(ReviewStore::open(&db_path).unwrap());
        let entries: Vec<(StatsKey, FileStats)> = (0..400)
            .map(|i| {
                (
                    stats_key(&format!("src/file{i}.rs"), OID_A, OID_B),
                    stats(i, i * 2),
                )
            })
            .collect();

        let written: Vec<usize> = std::thread::scope(|scope| {
            let writers: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        let store = ReviewStore::open(&db_path).unwrap();
                        let mut written = 0;
                        // In batches, as a listing writes while another one does.
                        for batch in entries.chunks(25) {
                            written += store.put_diff_stats(batch);
                            let keys: Vec<Option<StatsKey>> =
                                batch.iter().map(|(key, _)| Some(key.clone())).collect();
                            for (found, (_, stats)) in store.get_diff_stats(&keys).iter().zip(batch)
                            {
                                // Whoever wrote it, a row that is there is the right one.
                                assert!(found.is_none() || found.as_ref() == Some(stats));
                            }
                        }
                        written
                    })
                })
                .collect();
            writers.into_iter().map(|w| w.join().unwrap()).collect()
        });
        // A batch is written whole or, when the other writer held the lock for longer than
        // the wait, not at all: a dropped write leaves nothing behind and costs a recompute.
        for count in &written {
            assert_eq!(count % 25, 0, "{written:?}");
        }

        let store = ReviewStore::open(&db_path).unwrap();
        store.put_diff_stats(&entries);
        let keys: Vec<Option<StatsKey>> =
            entries.iter().map(|(key, _)| Some(key.clone())).collect();
        let expected: Vec<Option<FileStats>> = entries
            .iter()
            .map(|(_, stats)| Some(stats.clone()))
            .collect();
        assert_eq!(store.get_diff_stats(&keys), expected);
        let rows: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM diff_stat_cache", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 400);
    }

    #[test]
    fn diff_stats_unused_for_a_month_are_deleted_and_nothing_else_is() {
        let store = ReviewStore::open_in_memory().unwrap();
        let session = store.ensure_session("feat/x", None, None).unwrap();
        store
            .set_file_review(
                session.id,
                "src/a.rs",
                ReviewStatus::Reviewed,
                "hash",
                None,
                None,
            )
            .unwrap();
        let day = 20_000;
        let old = stats_key("src/old.rs", OID_A, OID_B);
        let used = stats_key("src/used.rs", OID_A, OID_C);
        store.put_diff_stats_on(
            &[(old.clone(), stats(1, 1)), (used.clone(), stats(2, 2))],
            day,
        );
        let used_day = |key: &StatsKey| -> Option<i64> {
            store
                .conn
                .query_row(
                    "SELECT used_day FROM diff_stat_cache WHERE path = ?1",
                    params![key.path],
                    |row| row.get(0),
                )
                .optional()
                .unwrap()
        };

        // Read within a week: the day of last use is not written again.
        let read_on = |key: &StatsKey, on: i64| store.get_diff_stats_on(&[Some(key.clone())], on);
        assert_eq!(
            read_on(&used, day + DIFF_STAT_TOUCH_DAYS),
            [Some(stats(2, 2))]
        );
        assert_eq!(used_day(&used), Some(day));
        // Read later: it is.
        assert_eq!(read_on(&used, day + 20), [Some(stats(2, 2))]);
        assert_eq!(used_day(&used), Some(day + 20));
        assert_eq!(used_day(&old), Some(day));

        // A write on a later day prunes: once, and only what was unused for the whole time.
        let fresh = stats_key("src/fresh.rs", OID_B, OID_C);
        let prune_day = day + DIFF_STAT_KEEP_DAYS + 1;
        store.put_diff_stats_on(&[(fresh.clone(), stats(3, 3))], prune_day);
        assert_eq!(used_day(&old), None);
        assert_eq!(used_day(&used), Some(day + 20));
        assert_eq!(used_day(&fresh), Some(prune_day));
        // Review state is untouched.
        let reviews = store.list_file_reviews(session.id).unwrap();
        assert_eq!(reviews["src/a.rs"].status, ReviewStatus::Reviewed);

        // The same day again does not prune again: a row put back with an old day stays.
        store.put_diff_stats_on(&[(old.clone(), stats(1, 1))], prune_day);
        store
            .conn
            .execute(
                "UPDATE diff_stat_cache SET used_day = ?1 WHERE path = ?2",
                params![day, old.path],
            )
            .unwrap();
        store.put_diff_stats_on(&[(fresh.clone(), stats(3, 3))], prune_day);
        assert_eq!(used_day(&old), Some(day));
        // The next day does.
        store.put_diff_stats_on(&[(fresh, stats(3, 3))], prune_day + 1);
        assert_eq!(used_day(&old), None);
    }

    /// The names in `dir`, sorted: what a glance must leave as it found it.
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn glance_fixture(db_path: &Path) -> ReviewStore {
        let store = ReviewStore::open(db_path).unwrap();
        let session = store
            .ensure_session("feature/proj-7-export", Some("abc"), Some("def"))
            .unwrap();
        for (path, status) in [
            ("src/a.rs", ReviewStatus::Reviewed),
            ("src/b.rs", ReviewStatus::Reviewed),
            ("src/c.rs", ReviewStatus::Flagged),
            ("src/d.rs", ReviewStatus::Question),
            ("src/e.rs", ReviewStatus::Unreviewed),
        ] {
            store
                .set_file_review(session.id, path, status, "hash", None, None)
                .unwrap();
        }
        for body in ["first", "second", "third"] {
            store
                .add_comment(&NewComment {
                    session_id: session.id,
                    path: Some("src/a.rs".to_string()),
                    anchor_kind: AnchorKind::File,
                    side: DiffSide::New,
                    start_line: None,
                    end_line: None,
                    hunk_hash: None,
                    label: "change".into(),
                    blocking: false,
                    body: body.to_string(),
                    snippet: None,
                })
                .unwrap();
        }
        let comments = store.list_comments(session.id, None).unwrap();
        store.resolve_comment_by_human(comments[0].id).unwrap();
        // One of the two open comments went out to the host; the other is a local draft.
        store
            .mark_comments_published(&[PublishedComment::from(&comments[1])], "review #1")
            .unwrap();
        store
            .upsert_pr_cache(
                session.id,
                &crate::providers::PullRequestInfo {
                    provider: "github".to_string(),
                    number: 12,
                    url: "https://github.com/acme/platform/pull/12".to_string(),
                    title: "Export   reports\nas CSV".to_string(),
                    body: String::new(),
                    base_ref: "main".to_string(),
                    head_ref: "feature/proj-7-export".to_string(),
                    state: "open".to_string(),
                    checks: Vec::new(),
                    threads: Vec::new(),
                    fetched_at: Utc::now(),
                    ..Default::default()
                },
            )
            .unwrap();
        // Another branch's review is not this one's.
        let other = store.ensure_session("main", None, None).unwrap();
        store
            .set_file_review(other.id, "x.rs", ReviewStatus::Reviewed, "h", None, None)
            .unwrap();
        store
    }

    #[test]
    fn a_glance_counts_what_is_stored_about_one_branch() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");
        // The database is closed again: nobody has it open, as on Home.
        drop(glance_fixture(&db_path));

        let glance = ReviewStore::glance(&db_path, "feature/proj-7-export").unwrap();
        assert_eq!(
            glance,
            ReviewGlance {
                reviewed_files: 2,
                flagged_files: 2,
                open_comments: 2,
                unpublished_comments: 1,
                last_opened_head: Some("def".to_string()),
                pull_request: Some((12, "Export   reports\nas CSV".to_string())),
            }
        );
        // One line of plain text, also from a title that has line breaks in it.
        assert_eq!(
            glance.line().as_deref(),
            Some(
                "2 files marked reviewed · 2 flagged · 2 open comments · PR #12 Export reports \
                 as CSV"
            )
        );
        assert_eq!(
            ReviewStore::glance(&db_path, "main")
                .unwrap()
                .line()
                .as_deref(),
            Some("1 file marked reviewed")
        );
        // No review of that branch.
        assert_eq!(ReviewStore::glance(&db_path, "feature/other"), None);
    }

    #[test]
    fn a_glance_creates_no_file_and_changes_none() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");

        // No database: none is made, and nothing else either.
        assert_eq!(ReviewStore::glance(&db_path, "main"), None);
        assert!(names_in(dir.path()).is_empty());

        // A database nobody has open is its one file. It is read as it is: no `-wal`, no
        // `-shm`, no journal, and not a byte of it changes.
        drop(glance_fixture(&db_path));
        assert_eq!(names_in(dir.path()), ["glintdiff.db"]);
        let before = std::fs::read(&db_path).unwrap();
        assert!(ReviewStore::glance(&db_path, "feature/proj-7-export").is_some());
        assert_eq!(names_in(dir.path()), ["glintdiff.db"]);
        assert_eq!(std::fs::read(&db_path).unwrap(), before);

        // A database another connection has open is read next to it, through the files that
        // connection made.
        let open = ReviewStore::open(&db_path).unwrap();
        let session = open.get_session_by_branch("main").unwrap().unwrap();
        open.set_file_review(session.id, "y.rs", ReviewStatus::Reviewed, "h", None, None)
            .unwrap();
        let with_writer = names_in(dir.path());
        assert_eq!(
            ReviewStore::glance(&db_path, "main")
                .unwrap()
                .reviewed_files,
            2
        );
        assert_eq!(names_in(dir.path()), with_writer);
    }

    #[test]
    fn a_glance_at_what_is_no_review_database_is_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");
        std::fs::write(&db_path, b"not a database").unwrap();
        assert_eq!(ReviewStore::glance(&db_path, "main"), None);
        assert_eq!(names_in(dir.path()), ["glintdiff.db"]);
        assert_eq!(std::fs::read(&db_path).unwrap(), b"not a database");

        // A directory of that name, and a path with characters a URI gives a meaning to.
        // Windows allows no question mark in a name.
        let odd = dir.path().join(if cfg!(windows) {
            "50% done #1"
        } else {
            "50% done? #1"
        });
        std::fs::create_dir_all(odd.join("glintdiff.db")).unwrap();
        assert_eq!(ReviewStore::glance(&odd.join("glintdiff.db"), "main"), None);
        let odd_db = odd.join("review.db");
        drop(glance_fixture(&odd_db));
        assert!(ReviewStore::glance(&odd_db, "main").is_some());
    }

    #[test]
    fn a_glance_line_has_only_what_there_is_to_say() {
        assert_eq!(ReviewGlance::default().line(), None);
        assert!(ReviewGlance::default().is_empty());
        // The head a review was opened at is no reason for a line.
        let opened = ReviewGlance {
            last_opened_head: Some("abc".into()),
            ..ReviewGlance::default()
        };
        assert!(opened.is_empty());
        assert_eq!(opened.line(), None);
        let glance = ReviewGlance {
            open_comments: 1,
            pull_request: Some((7, "x".repeat(200))),
            ..ReviewGlance::default()
        };
        let line = glance.line().unwrap();
        assert!(line.starts_with("1 open comment · PR #7 xxx"), "{line}");
        assert!(line.ends_with('…'), "{line}");
        assert!(line.chars().count() < 100, "{line}");

        // Bidi override characters are stripped alongside control characters.
        let bidi = ReviewGlance {
            pull_request: Some((
                8,
                "Fix \u{202E}evil\u{202C}\t\n\u{2066}title\u{2069}".into(),
            )),
            ..ReviewGlance::default()
        };
        assert_eq!(bidi.line().as_deref(), Some("PR #8 Fix evil title"));
    }
    /// Turns the database at `db_path` (just created by this version) into one a version
    /// before the issue model wrote: no `issues` table, pins without their tracker columns,
    /// schema version 4, and `issue_cache` rows of every provider it knew and one it did not.
    fn make_v4_database(db_path: &Path) -> i64 {
        let store = glance_fixture(db_path);
        let session = store
            .get_session_by_branch("feature/proj-7-export")
            .unwrap()
            .unwrap();
        store
            .conn
            .execute_batch(
                "DROP TABLE issues;
                 ALTER TABLE session_issue_pins DROP COLUMN tracker;
                 ALTER TABLE session_issue_pins DROP COLUMN host;
                 ALTER TABLE session_issue_pins DROP COLUMN scope;
                 ALTER TABLE session_issue_pins DROP COLUMN noted_key;
                 DELETE FROM issue_cache;
                 UPDATE meta SET value = '4' WHERE key = 'schema_version';
                 INSERT INTO meta(key, value) VALUES ('github_remote_host', 'git.corp.example');",
            )
            .unwrap();
        let rows = [
            (
                "#37",
                "github",
                "https://github.com/acme/app/issues/37",
                "open",
            ),
            (
                "#38",
                "github",
                "https://git.corp.example/acme/app/pull/38",
                "merged",
            ),
            ("#39", "github", "", "closed"),
            (
                "PROJ-10",
                "jira-cloud-rest",
                "https://acme.atlassian.net/browse/PROJ-10",
                "In Progress",
            ),
            ("PROJ-11", "atlassian-mcp", "", "Done"),
            ("ENG-5", "linear", "https://linear.example/ENG-5", "Todo"),
        ];
        for (key, provider, url, status) in rows {
            store
                .conn
                .execute(
                    "INSERT INTO issue_cache
                        (issue_key, provider, url, title, status, description_md,
                         acceptance_criteria_md, linked_docs_json, fetched_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'desc', NULL, '[]', '2026-01-02T03:04:05+00:00')",
                    params![key, provider, url, format!("Title of {key}"), status],
                )
                .unwrap();
        }
        store
            .conn
            .execute(
                "INSERT INTO session_issue_pins (session_id, mode, issue_key)
                 VALUES (?1, 'pinned', 'PROJ-10')",
                params![session.id],
            )
            .unwrap();
        // Checkpoint and close, so the database is its one file, as nobody has it open.
        store
            .conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(store);
        session.id
    }

    fn issue_rows(store: &ReviewStore) -> i64 {
        store
            .conn
            .query_row("SELECT COUNT(*) FROM issues", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn a_v4_database_migrates_to_v5_and_every_cached_issue_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");
        let session = make_v4_database(&db_path);

        // A glance at the v4 database, as the Review Queue's local join takes one, reads it
        // and changes nothing.
        let before = std::fs::read(&db_path).unwrap();
        let v4_glance = ReviewStore::glance(&db_path, "feature/proj-7-export").unwrap();
        assert_eq!(v4_glance.reviewed_files, 2);
        assert_eq!(names_in(dir.path()), ["glintdiff.db"]);
        assert_eq!(std::fs::read(&db_path).unwrap(), before);

        let store = ReviewStore::open(&db_path).unwrap();
        let version: String = store
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(version, "7");
        assert_eq!(issue_rows(&store), 6, "no row is lost");
        let legacy: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM issue_cache", [], |r| r.get(0))
            .unwrap();
        assert_eq!(legacy, 6, "the old table is left for older versions");

        let read = |key: &str| store.get_issue_cache(key).unwrap().unwrap();
        let issue = read("#37");
        assert_eq!(issue.id, IssueId::github("github.com", "acme/app", 37));
        assert_eq!(issue.kind, IssueKind::Issue);
        assert_eq!(issue.state.category, StateCategory::Unknown);
        assert_eq!(issue.state.label(), "open");
        assert_eq!(issue.title, "Title of #37");
        let pull = read("#38");
        assert_eq!(pull.id, IssueId::github("git.corp.example", "acme/app", 38));
        assert_eq!(pull.kind, IssueKind::PullRequest);
        // No address: the host the repository is known to use.
        assert_eq!(read("#39").id.host, "git.corp.example");
        assert_eq!(read("#39").id.key, "39");
        assert_eq!(
            read("PROJ-10").id,
            IssueId::jira("acme.atlassian.net", "PROJ-10")
        );
        assert_eq!(read("proj-11").id.scope, "PROJ");
        // A tracker nobody knew is kept, readable by its key.
        let unknown = read("ENG-5");
        assert_eq!(unknown.id, IssueId::unattributed("ENG-5"));
        assert_eq!(unknown.state.label(), "Todo");
        assert_eq!(unknown.backend, "linear");

        // The old pin resolves as it did.
        assert_eq!(
            store.get_issue_pin(session).unwrap(),
            IssuePin::Pinned("PROJ-10".into())
        );
        // Opening again copies nothing twice.
        drop(store);
        let store = ReviewStore::open(&db_path).unwrap();
        assert_eq!(issue_rows(&store), 6);
        store
            .conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(store);

        // And a glance at the v5 database is as read-only as at the v4 one.
        let before = std::fs::read(&db_path).unwrap();
        assert_eq!(
            ReviewStore::glance(&db_path, "feature/proj-7-export").unwrap(),
            v4_glance
        );
        assert_eq!(names_in(dir.path()), ["glintdiff.db"]);
        assert_eq!(std::fs::read(&db_path).unwrap(), before);
    }

    fn fetched_issue(fetched_at: DateTime<Utc>) -> IssueInfo {
        IssueInfo {
            fetched_at,
            labels: vec!["bug".into()],
            ..IssueInfo::new(
                IssueId::github("github.com", "acme/app", 39),
                "#39",
                "github",
                "https://github.com/acme/app/issues/39",
                "Fetched title",
                crate::issues::state::github_issue_state("closed", Some("not_planned")),
            )
        }
    }

    #[test]
    fn a_fetched_issue_reads_back_whole_and_replaces_the_row_cached_without_its_scope() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");
        make_v4_database(&db_path);
        let store = ReviewStore::open(&db_path).unwrap();
        assert_eq!(store.get_issue_cache("#39").unwrap().unwrap().id.scope, "");

        let issue = fetched_issue(Utc::now());
        store.upsert_issue_cache(&issue).unwrap();
        let back = store.get_issue_cache("#39").unwrap().unwrap();
        assert_eq!(back.id, issue.id);
        assert_eq!(back.state, issue.state);
        assert_eq!(back.labels, ["bug"]);
        assert_eq!(back.title, "Fetched title");
        assert_eq!(issue_rows(&store), 6, "the unscoped row was replaced");
        // The same issue under another spelling of its repository is the same row.
        let mut respelled = fetched_issue(Utc::now());
        respelled.id.scope = "Acme/App".into();
        store.upsert_issue_cache(&respelled).unwrap();
        assert_eq!(issue_rows(&store), 6);
        // An older version reading `issue_cache` sees the fetch too.
        let status: String = store
            .conn
            .query_row(
                "SELECT status FROM issue_cache WHERE issue_key = '#39'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "not planned");
    }

    #[test]
    fn an_issue_an_older_version_caches_later_is_read_on_the_next_open() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");
        let store = ReviewStore::open(&db_path).unwrap();
        let fetched = Utc::now() - chrono::Duration::days(1);
        store.upsert_issue_cache(&fetched_issue(fetched)).unwrap();
        // An older version on the same database fetches it again and writes only the old table.
        store
            .conn
            .execute(
                "UPDATE issue_cache SET status = 'open', fetched_at = ?1 WHERE issue_key = '#39'",
                params![Utc::now().to_rfc3339()],
            )
            .unwrap();
        // Seen at once, before the next open copies it.
        assert_eq!(
            store.get_issue_cache("#39").unwrap().unwrap().state.label(),
            "open"
        );
        drop(store);
        let store = ReviewStore::open(&db_path).unwrap();
        let issue = store.get_issue_cache("#39").unwrap().unwrap();
        assert_eq!(issue.state.label(), "open");
        assert_eq!(issue.id, IssueId::github("github.com", "acme/app", 39));
        assert_eq!(issue_rows(&store), 1);
    }

    #[test]
    fn a_pin_table_given_only_some_of_its_columns_gets_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("glintdiff.db");
        let store = ReviewStore::open(&db_path).unwrap();
        store
            .conn
            .execute_batch("ALTER TABLE session_issue_pins DROP COLUMN noted_key;")
            .unwrap();
        drop(store);
        let store = ReviewStore::open(&db_path).unwrap();
        let session = store.ensure_session("main", None, None).unwrap();
        store
            .set_issue_pin(session.id, &IssuePin::Pinned("PROJ-1".into()))
            .unwrap();
    }

    #[test]
    fn a_pin_notes_the_tracker_of_the_issue_it_names() {
        let store = ReviewStore::open_in_memory().unwrap();
        let session = store.ensure_session("main", None, None).unwrap();
        store
            .upsert_issue_cache(&fetched_issue(Utc::now()))
            .unwrap();
        store
            .set_issue_pin(session.id, &IssuePin::Pinned("#39".into()))
            .unwrap();
        let noted: (Option<String>, Option<String>, Option<String>) = store
            .conn
            .query_row(
                "SELECT tracker, host, scope FROM session_issue_pins WHERE session_id = ?1",
                params![session.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            noted,
            (
                Some("github".into()),
                Some("github.com".into()),
                Some("acme/app".into())
            )
        );
        let noted_key = |store: &ReviewStore| -> (Option<String>, Option<String>) {
            store
                .conn
                .query_row(
                    "SELECT issue_key, noted_key FROM session_issue_pins WHERE session_id = ?1",
                    params![session.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap()
        };
        assert_eq!(noted_key(&store), (Some("#39".into()), Some("#39".into())));
        assert_eq!(
            store.get_issue_pin_id(session.id).unwrap(),
            Some(IssueId::github("github.com", "acme/app", 39))
        );
        assert_eq!(
            store.get_issue_pin(session.id).unwrap(),
            IssuePin::Pinned("#39".into())
        );
        // An older version pins another key and leaves the note: it no longer holds.
        store
            .conn
            .execute(
                "UPDATE session_issue_pins SET mode = 'pinned', issue_key = 'PROJ-10'
                 WHERE session_id = ?1",
                params![session.id],
            )
            .unwrap();
        let (key, noted) = noted_key(&store);
        assert_ne!(key, noted);
        assert_eq!(store.get_issue_pin_id(session.id).unwrap(), None);
        // A key with no cached issue is pinned without them.
        store
            .set_issue_pin(session.id, &IssuePin::Pinned("PROJ-1".into()))
            .unwrap();
        let tracker: Option<String> = store
            .conn
            .query_row(
                "SELECT tracker FROM session_issue_pins WHERE session_id = ?1",
                params![session.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tracker, None);
    }
}
