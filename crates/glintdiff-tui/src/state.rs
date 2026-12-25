//! MVU application model, messages, effects, and pure state transitions for `glintdiff-tui`.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use chrono::{DateTime, Utc};
use glintdiff_core::activity::Activity;
use glintdiff_core::assistant::code_mode::{AssistantMode, CodeModeRefusal, PermissionDecision};
use glintdiff_core::assistant::{
    AssistantChat, AssistantError, AssistantEvent, ChatMessage, Citation, PromptContext,
    QuickAction, TurnSummary,
};
use glintdiff_core::assistant_setup::AGENT_CHANGED_MESSAGE;
use glintdiff_core::ast::{
    AstLanguage, AstSymbol, ChangedSymbol, SyntaxSpan, extract_identifier_at, tokenize_lines,
};
use glintdiff_core::autolink_settings::{self, ImportReport, PatternChange, PatternScope};
use glintdiff_core::classify::TriageBucket;
use glintdiff_core::comment_fold;
use glintdiff_core::comment_labels::{LabelPick, LabelSet};
use glintdiff_core::comment_location::{self, Anchor, AnchorState};
use glintdiff_core::comment_time::Clock;
use glintdiff_core::config::{
    AppConfig, DEFAULT_SIDE_BY_SIDE_MIN_COLS, blocks_settings_save, review_queue_startup_warnings,
};
use glintdiff_core::config_paths::ConfigPaths;
use glintdiff_core::config_write::ConfigChanges;
use glintdiff_core::description::Description;
use glintdiff_core::diff::{DiffLine, DiffLineKind, DiffOptions, SideBySideRow};
use glintdiff_core::git::{
    DiffTarget, FileChangeStat, FlatTreeRow, RepoContext, SubmoduleBodyLine, flatten_directory_tree,
};
use glintdiff_core::nav::{DefinitionMatch, JumpHistory, JumpLocation, PeekSnippet};
use glintdiff_core::overview_rail::{
    HunkMarkKind, OverviewBuckets, OverviewMarks, OverviewMarksBuilder, TickKind,
    source_line_changes,
};
use glintdiff_core::providers::{
    ExternalReviewContext, PrReviewThread, PublishDefaults, PublishReviewRequest, REVIEW_NOT_SENT,
    REVIEW_ON_ITS_WAY, ReviewVerdict, SyncReport, belongs_to_another,
    build_publish_request_from_comments, changed_since_shown, outside_sentence,
};
use glintdiff_core::pull_request::{
    OpenedPullRequest, PullRequestKey, PullRequestRef, reopen_reference, review_noun, review_title,
    without_pull_request,
};
use glintdiff_core::references::IssuePin;
use glintdiff_core::refs::WorktreeInfo;
use glintdiff_core::review_queue::QueueItemKey;
use glintdiff_core::review_queue::filters::Listed;
use glintdiff_core::review_queue::run::{LocalRequest, QueueRequest};
use glintdiff_core::review_scope::{MarkOutcome, RangePart, scope_note};
use glintdiff_core::review_threads::{
    self, CommentFilter, CommentItem, CommentKey, PlacedThread, ShownThread, ThreadFolds,
    ThreadPlace,
};
use glintdiff_core::search::{InFileFind, SearchMatch, SearchQuery, SearchRequest, SearchView};
use glintdiff_core::shown_file::{Reading, ShownChange, ShownFile, mark_refusal};
use glintdiff_core::stats_fill::{
    FIRST_STATS_BATCH, StatsProgress, all_counts_known, keep_known_stats, later_batch_size,
};
use glintdiff_core::store::{
    AnchorKind, CommentEdit, CommentProposal, CommentState, DerivedStatus, DiffSide, NewComment,
    ReviewComment, ReviewStatus, ReviewStore,
};
use glintdiff_core::symbol_list::SymbolList;
use glintdiff_core::theme::{Theme, ThemeRegistry};
use glintdiff_core::thread_actions::{
    PendingThreadAction, PublishedFollow, RUNNING_MESSAGE, ThreadAction, ThreadActions,
    ThreadOutcome,
};
use glintdiff_core::trusted_worktrees;
use glintdiff_core::whole_files::WholeFiles;
use glintdiff_core::worker::{NavTarget, WorkerTask};
use glintdiff_core::workspace_view::{RepoFileInfo, SourceDiffGutter, TreeFilters, WorkspaceViews};
use glintdiff_core::{
    FocusedFileView, ReviewProgressSummary, ReviewWorkspace, ReviewedFileEntry, SourceFileView,
};

use crate::activity_view::Spin;
use crate::config_save::{WriteJob, Written};
pub use crate::history_view::NavSubView;
use crate::links::LinkState;
use crate::preview::{ImageKey, PictureSide, PreparedImage, PreviewState};
use crate::queue_view::{QueueEffect, QueueMsg, QueuePanel};
use crate::settings::{LabelCursor, PatternRequest, SettingsOverlayState, SettingsSection};
use crate::symbols_view::SymbolFilterMsg;
use crate::theme::{ColorSupport, TuiTheme};
use glintdiff_core::review_queue::view_settings::{SavedViews, ViewForm};
pub use glintdiff_core::workspace_view::{InspectorTab, MainViewMode, WorkspaceView};

/// Which primary pane currently owns keyboard focus (shared with the desktop app).
pub use glintdiff_core::focus::FocusPane;

/// File navigator grouping / sort mode (cycled with `t`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NavViewMode {
    #[default]
    TriageGroups,
    DirectoryTree,
    FlatChurn,
    FlatPath,
    FlatUnreviewed,
}

impl NavViewMode {
    pub fn next(self) -> Self {
        match self {
            Self::TriageGroups => Self::DirectoryTree,
            Self::DirectoryTree => Self::FlatChurn,
            Self::FlatChurn => Self::FlatPath,
            Self::FlatPath => Self::FlatUnreviewed,
            Self::FlatUnreviewed => Self::TriageGroups,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::TriageGroups => "Triage",
            Self::DirectoryTree => "Tree",
            Self::FlatChurn => "Flat:Churn",
            Self::FlatPath => "Flat:Path",
            Self::FlatUnreviewed => "Flat:Unreviewed",
        }
    }
}

/// Active filter applied to the file navigator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NavFilter {
    #[default]
    All,
    UnreviewedOnly,
    FlaggedOrStaleOnly,
}

impl NavFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::UnreviewedOnly => "Unreviewed",
            Self::FlaggedOrStaleOnly => "Flagged/Stale",
        }
    }
}

/// Diff layout preference (`Auto` = side-by-side at >= 120 cols, unified below).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiffLayoutPref {
    #[default]
    Auto,
    SideBySide,
    Unified,
}

impl DiffLayoutPref {
    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::SideBySide,
            Self::SideBySide => Self::Unified,
            Self::Unified => Self::Auto,
        }
    }

    pub fn effective_side_by_side(self, diff_pane_width: u16) -> bool {
        self.effective_side_by_side_with_min(diff_pane_width, DEFAULT_SIDE_BY_SIDE_MIN_COLS)
    }

    pub fn effective_side_by_side_with_min(self, diff_pane_width: u16, min_cols: u16) -> bool {
        match self {
            Self::Auto => diff_pane_width >= min_cols,
            Self::SideBySide => true,
            Self::Unified => false,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::SideBySide => "Split",
            Self::Unified => "Unified",
        }
    }
}

/// File navigator scope (`Changed` diff files vs `All Files` repository tree).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NavScope {
    #[default]
    Changed,
    AllFiles,
}

impl NavScope {
    pub fn toggle(self) -> Self {
        match self {
            Self::Changed => Self::AllFiles,
            Self::AllFiles => Self::Changed,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Changed => "Changed",
            Self::AllFiles => "All Files",
        }
    }
}

/// The row of Repo View's tree filter dialog that has the keyboard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TreeFilterRow {
    /// The path substring, typed in place.
    #[default]
    Path,
    /// One language, cycled with the left and right keys.
    Language,
    /// Whether generated and vendored files are hidden.
    Generated,
}

impl TreeFilterRow {
    /// The row `j` / `k` goes to.
    pub fn next(self, forward: bool) -> Self {
        match (self, forward) {
            (Self::Path, true) => Self::Language,
            (Self::Language, true) => Self::Generated,
            (Self::Generated, true) => Self::Path,
            (Self::Path, false) => Self::Generated,
            (Self::Language, false) => Self::Path,
            (Self::Generated, false) => Self::Language,
        }
    }
}

/// Visible row in the file navigator list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavRow {
    GroupHeader {
        bucket: TriageBucket,
        count: usize,
        collapsed: bool,
    },
    DirHeader {
        dir_path: String,
        label: String,
        depth: usize,
        collapsed: bool,
        has_changes: bool,
        file_count: usize,
        parent_dir: Option<String>,
    },
    File {
        entry_idx: usize,
        depth: usize,
    },
    RepoFile {
        path: String,
        name: String,
        entry_idx: Option<usize>,
        depth: usize,
        parent_dir: Option<String>,
        /// The change badge of the active diff target (the `?` of an untracked file).
        badge: Option<glintdiff_core::workspace_view::TreeBadge>,
    },
}

/// Flattened visual row in the diff pane for $O(\text{viewport})$ rendering.
#[derive(Clone, Debug)]
pub enum DiffVisualRow {
    ExpandGap {
        gap_index: usize,
        hidden_lines: usize,
    },
    HunkHeader {
        hunk_index: usize,
        header: String,
        status: DerivedStatus,
    },
    UnifiedLine {
        hunk_index: usize,
        line: DiffLine,
    },
    SplitRow {
        hunk_index: usize,
        row: SideBySideRow,
    },
    SourceLine {
        line_no: u32,
        content: String,
    },
    /// The heading of a comment card: its tag and state. The body and the replies follow as
    /// rows of their own.
    InlineComment {
        comment: ReviewComment,
    },
    /// One laid-out line of the body of a comment, or of a reply when `reply` is set: line
    /// `line` of `body` as `crate::comment_view` lays it out for the diff pane.
    CommentText {
        body: Rc<str>,
        line: usize,
        reply: bool,
    },
    /// The line that names who wrote a reply, and when.
    CommentReply {
        author: String,
        kind: &'static str,
        created_at: DateTime<Utc>,
    },
    /// The bottom edge of a comment card's outline.
    CommentEnd,
    /// The heading of the card of a pull request thread from GitHub: `thread` indexes the
    /// pull request's threads, and `copy_of` is the reviewer's comment the thread's first
    /// comment is the published copy of (the card then shows the replies only).
    ThreadHeading {
        thread: usize,
        copy_of: Option<i64>,
    },
    /// One line of why a thread card is not under a line of the diff, wrapped to the pane.
    ThreadNote {
        text: String,
    },
    /// Who wrote a later comment of a thread, and when.
    ThreadAuthor {
        author: String,
        created_at: DateTime<Utc>,
    },
    /// One laid-out line of the body of a comment of a thread; `reply` for a comment after the
    /// first, indented as a reply.
    ThreadText {
        body: Rc<str>,
        line: usize,
        reply: bool,
    },
    /// The bottom edge of a thread card's outline.
    ThreadEnd,
    Notice {
        text: String,
    },
    /// A labelled value that is information, not a warning: the path and the commit ids of a
    /// submodule pointer.
    Detail {
        label: &'static str,
        value: String,
    },
    /// A sentence of explanation under such values.
    Hint {
        text: &'static str,
    },
}

impl DiffVisualRow {
    /// Whether the row is part of a comment card: its heading, its text, a reply or its
    /// bottom edge.
    pub fn is_comment(&self) -> bool {
        matches!(
            self,
            Self::InlineComment { .. }
                | Self::CommentText { .. }
                | Self::CommentReply { .. }
                | Self::CommentEnd
                | Self::ThreadHeading { .. }
                | Self::ThreadNote { .. }
                | Self::ThreadAuthor { .. }
                | Self::ThreadText { .. }
                | Self::ThreadEnd
        )
    }

    /// Whether the row is the heading of a card: of a comment of the reviewer's or of a thread
    /// from GitHub. The other rows of a card stand for it.
    pub fn is_card_heading(&self) -> bool {
        matches!(
            self,
            Self::InlineComment { .. } | Self::ThreadHeading { .. }
        )
    }
}

/// Cells a comment's body is indented by under its heading, and a reply's under its author.
pub const COMMENT_BODY_INDENT: usize = 4;
pub const REPLY_BODY_INDENT: usize = 6;

/// The indent of the body of a comment of a thread in the diff: a reply's as a local reply's.
pub fn thread_body_indent(reply: bool) -> usize {
    if reply {
        REPLY_BODY_INDENT
    } else {
        COMMENT_BODY_INDENT
    }
}

/// The rows of the diff pane for the submodule pointer change of a row, if it has one: the
/// lines `glintdiff-core` gives, labels in one column.
fn submodule_rows(stat: &FileChangeStat) -> Vec<DiffVisualRow> {
    stat.submodule_body()
        .into_iter()
        .map(|line| match line {
            SubmoduleBodyLine::Headline(text) => DiffVisualRow::Notice { text },
            SubmoduleBodyLine::Detail { label, value } => DiffVisualRow::Detail { label, value },
            SubmoduleBodyLine::Note(text) => DiffVisualRow::Hint { text },
        })
        .collect()
}

/// Active interactive modal / overlay.
#[derive(Clone, Debug, PartialEq)]
pub enum Overlay {
    None,
    /// About GlintDiff: its tabs and motion live in [`AppModel::about`].
    About,
    Help {
        /// The first key row shown.
        scroll: usize,
    },
    ModeSwitcher {
        selected: usize,
        options: Vec<(String, DiffTarget)>,
    },
    FuzzyJump {
        query: String,
        selected: usize,
        items: Vec<FuzzyItem>,
    },
    CommentComposer {
        path: Option<String>,
        anchor_kind: AnchorKind,
        side: DiffSide,
        start_line: Option<u32>,
        hunk_hash: Option<String>,
        snippet: Option<String>,
        /// The selected label, and what a typed prefix said about blocking.
        label: LabelPick,
        body: String,
        /// The stored comment this composer edits; `None` writes a new one. An edit keeps
        /// the comment's anchor: the fields above are only shown.
        editing: Option<i64>,
    },
    /// The reply to a review thread from GitHub being written (`c` on the thread). `Enter`
    /// goes on to its confirmation; nothing is sent from here.
    ThreadReply {
        thread_id: String,
        body: String,
    },
    /// Explicit human confirmation before a reply, resolve or reopen is sent to GitHub.
    ThreadActionConfirm {
        pending: PendingThreadAction,
        /// What the action will do, from [`ThreadAction::confirm_sentence`].
        sentence: String,
    },
    /// Explicit human confirmation modal before publishing a PR review to GitHub.
    PublishReview {
        pr_number: u64,
        pr_title: String,
        verdict: ReviewVerdict,
        summary_body: String,
        /// What the dialog shows, without the summary's words and with the verdict `Comment`:
        /// only that is sent.
        shown: Box<PublishReviewRequest>,
        /// Which comments go into the summary because the pull request has no line for them.
        outside: Option<String>,
        /// The verdict the dialog opened with and how many of the comments block.
        defaults: PublishDefaults,
    },
    /// Interactive theme picker with live preview and Esc rollback.
    ThemePicker {
        selected: usize,
        previous_spec: String,
        options: Vec<(String, String)>,
    },
    /// Disambiguation picker when `gd` / `Ctrl-]` / `K` resolves multiple candidate definitions.
    DefinitionPicker {
        query_name: String,
        matches: Vec<DefinitionMatch>,
        selected: usize,
        peek_only: bool,
    },
    /// Read-only syntax-highlighted definition peek popup (`K`, or `gd` into unchanged repo file).
    DefinitionPeek {
        snippet: Box<PeekSnippet>,
        scroll: usize,
    },
    /// Interactive Settings modal with live preview, validation, and atomic save.
    Settings(Box<SettingsOverlayState>),
    /// Question box for the review assistant. `quick` is the selected quick action, if any.
    AssistantPrompt {
        input: String,
        quick: Option<usize>,
    },
    /// The question before Code Mode first starts in a worktree: what the agent may do there.
    /// `Enter` / `y` trusts the worktree, `Esc` / `n` leaves it untrusted. `scroll` is the
    /// first row of its text on screen: the text scrolls under the keys, which stay in view.
    CodeModeTrust {
        workdir: PathBuf,
        scroll: usize,
    },
    /// Prompt for a pull request to review without checking it out (`#`).
    OpenPullRequest {
        /// The number, `owner/repo#123` or URL typed so far.
        input: String,
        /// Why the last attempt opened nothing.
        error: Option<String>,
        /// The pull request being fetched. The prompt waits for it and `Esc` cancels.
        fetching: Option<String>,
        /// The other repository the pull request is fetched in, when it was opened from the
        /// Review Queue: the review that opens is of that repository.
        repository: Option<PathBuf>,
        /// The reviewer already agreed to give up unsaved text before the Review Queue
        /// opened this row: the answer is not asked twice when the fetch finishes.
        confirmed: bool,
    },
    /// The Review Queue (`Q`). Its state is [`AppModel::queue`], which outlives the overlay.
    ReviewQueue,
    /// The Worktree Switcher: the main and linked worktrees of the repository, and the row
    /// the cursor rests on in [`AppModel::worktrees`].
    WorktreeSwitcher {
        selected: usize,
    },
    /// A switch to another review would lose text typed and not sent: the question comes
    /// before it, as the Review Queue's does before another repository is opened.
    SwitchReviewConfirm {
        target: DiffTarget,
        repository: Option<PathBuf>,
        notice: Option<String>,
        drafts: Vec<&'static str>,
        /// The button `Enter` presses; it starts on the one that loses nothing.
        discard_selected: bool,
        /// The dialog that was open when the switch was asked for, if any: "Keep editing" goes
        /// back to it, so the text it holds is never lost by the question itself.
        previous: Option<Box<Overlay>>,
        /// The Review Queue row this switch finishes opening, when it came from there: the row
        /// is remembered as opened only once the review is actually shown.
        queue_open: Option<PullRequestKey>,
        /// The view the review opens in, when it is not the one that asked (a comparison
        /// asked from Repo View opens in Review View).
        switch_to_view: Option<WorkspaceView>,
    },
    /// The report of a crash of an earlier run (`!`), scrolled by `scroll` lines.
    CrashReport {
        scroll: usize,
    },
    /// Repository-wide search (`g/`): the query and its results are in [`AppModel::search`].
    RepositorySearch,
    /// The textual references of the symbol under the cursor (`gr`).
    References,
    /// In-file find over the Source view (`gf`): the query and matches are in
    /// [`AppModel::find`].
    FindInFile,
    /// Repo View's file tree filters (`gF`).
    TreeFilters,
}

/// A Repo View command the `/` fuzzy jump offers beside files and symbols.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FuzzyCommand {
    /// `g/`: search the whole repository.
    RepoSearch,
    /// `gf`: find in the file the Source view shows.
    FindInFile,
    /// `gr`: the textual references of the symbol under the cursor.
    References,
    /// `gF`: Repo View's file tree filters.
    TreeFilters,
    /// `\\` / `gv`: the other view.
    SwitchView,
}

/// Searchable entry inside the `/` fuzzy jump modal (files, changed AST symbols and, in Repo
/// View, its commands).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuzzyItem {
    pub label: String,
    pub detail: String,
    pub path: String,
    pub line: Option<u32>,
    /// The Repo View command this row is, when it is not a file or a symbol.
    pub command: Option<FuzzyCommand>,
}

/// Side-effect returned by `update()` for the runtime (or test harness) to execute.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    RequestReload,
    RequestRepoFiles {
        seq: u64,
        target: DiffTarget,
    },
    RequestLoadFile {
        stat: FileChangeStat,
        allow_large: bool,
    },
    RequestLoadSource {
        path: String,
        allow_large: bool,
        /// The commit whose version to read, for a blame peeled back to a parent.
        rev: Option<String>,
    },
    /// Compare the file in the pane with the version it shows. `agent` is the one at
    /// work.
    CompareShown {
        agent: Option<&'static str>,
    },
    /// Ask for the blame of the lines around the cursor of the file in the pane. The review's
    /// context and target travel with the request: the worker's copy is the one of the review
    /// the runtime opened, not the one the reloads and view switches leave on the screen.
    RequestBlame {
        seq: u64,
        request: glintdiff_core::blame::BlameRequest,
        context: Box<RepoContext>,
        target: DiffTarget,
    },
    /// Ask for a page of the commit log.
    RequestCommitLog {
        seq: u64,
        query: glintdiff_core::history::CommitLogQuery,
        append: bool,
    },
    /// Ask for one commit in full.
    RequestCommitDetail {
        seq: u64,
        rev: String,
    },
    /// Ask for a page of a file's history.
    RequestFileHistory {
        seq: u64,
        path: String,
        cursor: Option<glintdiff_core::history::HistoryCursor>,
        append: bool,
    },
    /// Ask for the dossier of a file.
    RequestFileDossier {
        seq: u64,
        path: String,
    },
    /// Ask the worker for the stats of rows the change list arrived without.
    RequestStats {
        seq: u64,
        stats: Vec<FileChangeStat>,
    },
    PersistFileStatus {
        stat: FileChangeStat,
        status: ReviewStatus,
    },
    PersistHunkStatus {
        stat: FileChangeStat,
        hunk_index: usize,
        status: ReviewStatus,
    },
    PersistNewComment {
        comment: NewComment,
    },
    PersistCommentEdit {
        comment_id: i64,
        edit: CommentEdit,
    },
    ResolveComment {
        comment_id: i64,
    },
    /// Stores how the card of a comment was folded or opened by hand (`None`: as its state
    /// has it). The rows already show it.
    StoreCommentFold {
        comment_id: i64,
        collapsed: Option<bool>,
    },
    ReopenComment {
        comment_id: i64,
    },
    OpenInEditor {
        path: PathBuf,
        line: u32,
    },
    SyncExternal,
    PublishPrReview {
        request: PublishReviewRequest,
    },
    /// Send a confirmed thread action to GitHub on the worker.
    ActOnThread {
        thread_id: String,
        action: ThreadAction,
    },
    ResolveDefinition {
        seq: u64,
        line: u32,
        col: Option<usize>,
        side: DiffSide,
        peek_only: bool,
    },
    LoadPeekSnippet {
        seq: u64,
        target: Box<DefinitionMatch>,
    },
    /// Write the settings file; the outcome comes back as [`Msg::ConfigSaved`], and only then
    /// do the settings hold.
    SaveConfig(Box<AppConfig>),
    /// Open a link in the system browser.
    OpenUrl(String),
    /// Fetch the details of a link's preview card on a thread of its own.
    FetchLinkCard(glintdiff_core::link_preview::LinkTarget),
    /// Put text on the system clipboard, through the terminal.
    CopyText(String),
    /// Puts the crash report on the clipboard (OSC 52). Unlike `CopyText`, the status line
    /// does not repeat the text.
    CopyCrashReport(String),
    /// Puts the About dialog's Diagnostics tab on the clipboard (OSC 52). The dialog shows
    /// its own confirmation, so the status line stays quiet.
    CopyAboutDiagnostics(String),
    /// Opens a new GitHub issue with the crash report in the browser.
    OpenCrashIssue(String),
    /// Marks these crash reports read, so the next start does not offer them.
    MarkCrashReportsRead(Vec<std::path::PathBuf>),
    /// Store the reviewer's choice of primary issue for this review.
    SetIssuePin(IssuePin),
    /// Read the repository's issue tracker patterns into the open Settings dialog. Reads the
    /// review database only.
    LoadPatterns,
    /// Read the worktrees trusted for Code Mode into the open Settings dialog, on a thread of
    /// their own ([`Msg::TrustedAnswered`]). `opening` when the dialog has just opened.
    LoadTrusted {
        opening: bool,
    },
    /// "Stop trusting": take the worktree listed as `path` off the list, at once, on that
    /// thread. Code Mode has been left before, when it is the open worktree.
    StopTrusting {
        path: PathBuf,
    },
    /// Write a change to the stored issue tracker patterns, then reload the review's links.
    ApplyPatternChange(PatternChange),
    /// Copy the GitHub repository's autolink references into the stored patterns, on the
    /// worker thread. Emitted only when the import row is activated.
    ImportPatterns,
    /// Check GitHub Releases for a newer Ed25519-signed release on a background thread.
    CheckForUpdates {
        seq: u64,
        channel: glintdiff_core::config::UpdateChannel,
    },
    /// Start answering a reviewer question in the background.
    AssistantSend {
        message: Box<ChatMessage>,
    },
    AssistantCancel,
    AssistantClear,
    /// Code Mode: start answering in the working tree, every edit, command and fetch asked
    /// for first.
    CodeSend {
        message: Box<ChatMessage>,
    },
    /// Code Mode: forget the conversation, including its stored copy.
    CodeClear,
    /// Code Mode: work out whether it may start here from what was read of the disk
    /// (`code_mode_view::check_now`), and answer with [`Msg::CodeModeChecked`] once that is
    /// known.
    CheckCodeMode,
    /// Code Mode: record that the reviewer trusted the worktree, on a thread of its own, then
    /// check again ([`Msg::CodeModeDiskAnswered`]).
    TrustWorktree {
        workdir: PathBuf,
    },
    /// Code Mode is left: waiting requests are answered `Cancelled`, a running turn and its
    /// agent are stopped, and the session's allowance for edits is forgotten.
    LeaveCodeMode,
    /// Code Mode: the reviewer's answer to the permission request `id`.
    RespondPermission {
        id: u64,
        decision: PermissionDecision,
    },
    /// Promote an agent's draft comment to a local review comment (human decision).
    AcceptProposal {
        id: i64,
    },
    DismissProposal {
        id: i64,
    },
    /// Look a pull request up and fetch it in the background, in `repository` when it is
    /// another repository than the one open.
    OpenPullRequest {
        reference: PullRequestRef,
        repository: Option<PathBuf>,
    },
    /// Stop the fetch started by [`Effect::OpenPullRequest`].
    CancelOpenPullRequest,
    /// Start (or restart) the repository search `seq` with `request`, on the search's own
    /// threads: the worker is not held up by it.
    StartSearch {
        seq: u64,
        request: SearchRequest,
    },
    /// Stop the search on its way, if any.
    CancelSearch,
    /// Leave this review for another one: a fetched pull request, or back to the checked-out
    /// branch. `notice` is shown in the status line of the review that opens. With
    /// `repository`, the review that opens is of that repository.
    SwitchReview {
        target: DiffTarget,
        notice: Option<String>,
        repository: Option<PathBuf>,
        /// The file and line to open in the review that starts.
        file: Option<(String, u32)>,
    },
    /// Start a Review Queue run that asks the hosts, dropping the one on its way.
    StartQueueRun(QueueRequest),
    /// Start the local join of the rows the Review Queue holds: no network.
    StartQueueLocal(LocalRequest),
    /// Keep the Review Queue's listings in its snapshot file.
    SaveQueueSnapshot,
    /// Keep the Review Queue's snoozes in their file.
    SaveQueueSnoozes,
    /// Look for the clone of a queue row's repository among the known repositories.
    FindQueueRepository(QueueItemKey),
    /// Drop the Review Queue's runs and the reading of details: the overlay was left.
    StopQueueRuns,
    /// Read a queue row's pull request details from its host, on a thread of its own.
    ReadQueueDetail(glintdiff_core::review_queue::detail::DetailRequest),
    /// Turn the Review Queue on in the settings file, read again first; the outcome comes
    /// back as [`Msg::QueueTurnedOn`].
    TurnQueueOn,
    /// Add the draft of the Review Queue's Save as view to the views of the settings file,
    /// read again first; the outcome comes back as [`Msg::QueueViewSaved`].
    SaveQueueView(Box<ViewForm>),
    /// Ask the worker for the main and linked worktrees; the answer is [`Msg::WorkerWorktrees`].
    ListWorktrees {
        seq: u64,
    },
    /// Read the repository's branches and tags.
    ListRefs {
        seq: u64,
    },
    /// Count how far these refs are from the default branch.
    AheadBehind {
        seq: u64,
        tips: Vec<glintdiff_core::refs::AheadBehindTip>,
    },
    Quit,
}

/// Pure MVU state for the GlintDiff TUI.
pub struct AppModel {
    pub config: AppConfig,
    /// The comment labels of `[comments] labels`, read from `config` whenever it is set.
    pub comment_labels: LabelSet,
    /// Where the times of comments and replies are read against: the system clock, or a
    /// fixed one in tests and headless scenes.
    pub clock: Clock,
    pub cli_base: Option<String>,
    pub context: RepoContext,
    pub session_id: i64,
    pub target: DiffTarget,

    pub entries: Vec<ReviewedFileEntry>,
    pub summary: ReviewProgressSummary,
    pub all_comments: Vec<ReviewComment>,
    /// The review's pull request and issues. Set through [`AppModel::set_external`], which
    /// also prepares what the PR tab draws from it.
    pub external: ExternalReviewContext,
    /// The PR tab's prepared description, its layout and its scroll position.
    pub pr_tab: crate::pr_view::PrTabState,
    /// Where the Comments tab is scrolled to.
    pub comments_tab: crate::comment_view::CommentsTabState,
    /// Which comments the Comments tab lists (`H`). Lasts as long as the app runs.
    pub comment_filter: CommentFilter,
    /// The cards of pull request threads folded or opened by hand, in memory only.
    pub thread_folds: ThreadFolds,
    /// The thread action on its way to GitHub, and the replies GitHub did not take.
    pub thread_actions: ThreadActions,
    /// Every comment, reply and review thread body shown, prepared and parsed once
    /// ([`AppModel::refresh_comment_bodies`]).
    pub comment_bodies: crate::comment_view::CommentBodies,
    pub syncing_external: bool,

    pub focus: FocusPane,
    pub nav_open: bool,
    pub nav_scope: NavScope,
    pub nav_mode: NavViewMode,
    pub nav_filter: NavFilter,
    pub collapsed_buckets: HashSet<TriageBucket>,
    pub collapsed_dirs: HashSet<String>,
    pub repo_files: Vec<String>,
    /// What the tree knows about each listed file: its language, and whether it is generated
    /// or vendored. Read on the worker thread once per listing.
    pub repo_file_info: Vec<RepoFileInfo>,
    pub repo_files_loaded: bool,
    /// The number of the latest listing request, and what it is of: an answer to another one
    /// changes nothing.
    pub repo_files_seq: u64,
    /// The target the held listing is of, and the one a request on its way is for.
    pub repo_files_target: Option<DiffTarget>,
    pub repo_files_pending_target: Option<DiffTarget>,
    /// The repository file listing stopped at its cap, so the tree is incomplete.
    pub repo_files_truncated: bool,
    /// Repo View's tree filters: path substring, one language, hide generated and vendored.
    pub tree_filters: TreeFilters,
    /// The listed files the filters show, and how many of the listing they are, worked out
    /// when the listing or a filter changed: never while a frame is drawn.
    pub repo_files_shown: Vec<String>,
    pub repo_files_summary: Option<String>,
    /// The row of the tree filter dialog that has the keyboard.
    pub tree_filter_row: TreeFilterRow,
    /// The repository search or references list, while its dialog is open.
    pub search: Option<SearchView>,
    /// The number of the next search run.
    pub search_seq: u64,
    /// In-file find over the Source view, while its dialog is open.
    pub find: Option<InFileFind>,
    pub nav_rows: Vec<NavRow>,
    pub nav_cursor: usize,
    pub nav_scroll: usize,
    /// The navigator's cursor when the wheel last scrolled its view: while the cursor is
    /// still there, the view stays where the wheel left it instead of following the cursor.
    pub nav_wheel_anchor: Option<usize>,
    /// Rows of the navigator's list in the last frame.
    pub nav_viewport: usize,
    /// How far the help overlay can scroll at the size it was last drawn at.
    pub help_scroll_max: usize,
    /// How far the text of the Code Mode trust question can scroll, and how many of its rows
    /// show, at the size it was last drawn at.
    pub trust_scroll_max: usize,
    pub trust_page: usize,

    pub focused_path: Option<String>,
    pub focused: Option<FocusedFileView>,
    pub old_syntax: Vec<Vec<SyntaxSpan>>,
    pub new_syntax: Vec<Vec<SyntaxSpan>>,
    /// Which workspace view is shown, and what each view remembers.
    pub views: WorkspaceViews,
    /// Repo View's `Commits` navigator and the commit inspector, and the `File Info` tab's
    /// dossier.
    pub history: crate::history_view::HistoryPane,
    /// Repo View's `Branches` navigator: the worktrees, local and remote branches and tags,
    /// with their filter and lazily counted ahead/behind.
    pub branches: crate::branches_view::BranchPane,
    /// A commit's review is being resolved: the marks still belong to the review on screen.
    pub switching_review: bool,
    pub file_dossier: crate::history_view::FileInfoPane,
    pub main_view_mode: MainViewMode,
    pub source_view: Option<SourceFileView>,
    /// The commit whose version of the source is in the pane, when it is not the one the
    /// review shows (blame peeled back to a parent). Set when the answer is applied.
    pub source_rev: Option<String>,
    /// The version the source on its way will be: path and commit, dropped with its answer.
    pub source_rev_pending: Option<(String, Option<String>)>,
    pub source_syntax: Vec<Vec<SyntaxSpan>>,
    /// Repo View's blame gutter: whether it shows, its lines and the run on its way.
    pub blame: crate::blame_view::BlamePane,
    /// Where the source file in the pane changed and where its new-side comments are, while
    /// Repo View shows a file of the active diff target.
    pub source_gutter: Option<SourceDiffGutter>,
    /// The File Info tab's rows for the file in the pane, built when it loads.
    pub file_info: Vec<glintdiff_core::workspace_view::FileInfoRow>,
    /// A file and line to open when Repo View's file listing arrives: the handoff's target.
    pub pending_repo_handoff: Option<(String, u32)>,
    /// The files the reviewer asked to see whole (`L`). Every request for a file asks it:
    /// [`Self::load_file_effect`] and [`Self::load_source_effect`] build them all.
    pub whole_files: WholeFiles,
    pub diff_opts: DiffOptions,
    pub diff_layout: DiffLayoutPref,
    pub soft_wrap: bool,
    pub last_diff_width: u16,
    pub diff_rows: Vec<DiffVisualRow>,
    /// Precomputed overview rail marks for the rows in the main pane, rebuilt when the file,
    /// layout, review status, comments, threads, or find matches change — never in a frame.
    pub overview_marks: OverviewMarks,
    pub overview_marks_rev: u64,
    overview_buckets_cache: RefCell<(u64, usize, OverviewBuckets)>,
    /// Cell of the overview rail currently hovered by the pointer, if any.
    pub overview_hover_cell: Option<usize>,
    overview_hover_status: Option<String>,
    /// Prior `status_message` saved while hovering over the overview rail so errors survive.
    overview_hover_saved_status: Option<Option<String>>,
    pub diff_cursor: usize,
    pub diff_scroll: usize,
    /// Rows of the main pane's list that fit in the last frame (fewer under soft wrap).
    pub diff_viewport: usize,
    pub loading_file: bool,

    pub inspector_open: bool,
    pub inspector_tab: InspectorTab,
    pub inspector_cursor: usize,
    /// The AST Symbols tab: symbols of the focused file, the filter typed above them, and the
    /// cursor (this tab keeps its own; the other tabs use `inspector_cursor`).
    pub symbols: SymbolList,
    /// The filter field of the AST Symbols tab has the keyboard: keys are typed into it.
    pub symbol_filter_focused: bool,

    /// Review assistant transcript and pending draft comments.
    pub assistant: AssistantChat,
    /// Lines the assistant transcript is scrolled up from its end (0 follows new output).
    pub assistant_scroll: usize,
    /// Ask or Code in the `AI` tab. Code only on the checked-out working tree, while
    /// `[assistant] allow_code_mode` is on, and only after the checks of Code Mode found nothing
    /// to refuse.
    pub assistant_mode: AssistantMode,
    /// The Code Mode conversation, apart from the read-only assistant's.
    pub code_assistant: AssistantChat,
    /// The answers of both conversations as they are drawn ([`AppModel::refresh_answers`]).
    pub assistant_answers: crate::assistant_view::AnswerBodies,
    pub code_answers: crate::assistant_view::AnswerBodies,
    /// What Code Mode needs from the disk (the worktree's directory, the trust), read on a
    /// thread of its own while it can run here (`code_mode_view::keep_disk`).
    pub code_disk: glintdiff_core::assistant::code_mode::CodeModeDisk,
    /// The worktrees trusted for Code Mode as Settings lists them, and the thread that reads
    /// and changes them.
    pub trusted: glintdiff_core::trusted_worktrees::TrustedWorktrees,
    /// The reviewer asked for Code Mode (or trusted the worktree) while the disk was still
    /// being read: the answer decides, when it comes.
    pub code_wanted: bool,
    /// The reviewer asked for Code Mode and the assistant's backend or agent has none: the
    /// `AI` tab says why and offers Settings → Assistant while that is still so
    /// ([`crate::code_mode_view::agent_note`]).
    pub code_mode_note: bool,
    /// When the card of the request that waits became visible: its keys count only a moment
    /// later. Kept by the frames that draw it ([`crate::code_mode_view::card_drawn`]).
    pub permission_arming: glintdiff_core::assistant::code_mode::PermissionArming,
    /// The time that is counted by.
    pub card_clock: glintdiff_core::assistant::code_mode::CardClock,
    /// The request whose card the frame being drawn shows, if any.
    pub permission_card_drawn: std::cell::Cell<Option<u64>>,
    /// That request, when its card has no room to show what it is about: it can be rejected only.
    pub permission_no_room: std::cell::Cell<Option<u64>>,
    /// The same in the frame before.
    pub permission_had_no_room: Option<u64>,
    /// How far the change on that card is scrolled, for the request it was scrolled for.
    pub permission_scroll: (u64, usize),
    /// How far it can be scrolled in the frame drawn last: 0 when all of it shows.
    pub permission_scroll_max: std::cell::Cell<usize>,
    /// How many rows of it show at a time.
    pub permission_scroll_page: std::cell::Cell<usize>,
    /// What that card says of its request laid out as rows, kept from frame to frame.
    pub permission_layout:
        std::cell::RefCell<Option<std::rc::Rc<crate::code_mode_view::CardLayout>>>,
    /// When the last key of a permission card came, answered or not: a key that comes before
    /// [`glintdiff_core::assistant::code_mode::HELD_KEY_GAP`] has passed is a held key's
    /// repeat and answers nothing.
    pub permission_key_at: Option<std::time::Instant>,
    /// Whether the terminal has the keyboard, as it last said (focus reporting): a permission
    /// card counts as seen only while it does. A terminal that does not report focus never
    /// says otherwise.
    pub terminal_focused: bool,

    pub overlay: Overlay,
    /// The About dialog's tab, motion and copy confirmation. It outlives the overlay so its
    /// keys and state are found in one place.
    pub about: crate::about_view::AboutState,
    /// The terminal's `$TERM`, read when the app starts. `None` in a test or a headless
    /// render, whose diagnostics then say so.
    pub terminal_term: Option<String>,
    /// Files changed since they were listed or read. It stands until the reviewer rereads:
    /// a reload for a mark or a comment lists the changes again, but the text in the pane may
    /// still be the one from before ([`Self::reading`]).
    pub dirty_banner: bool,
    /// Which version of the file in the pane is shown, and who changed the file since.
    pub reading: Reading,
    /// Whether the Source view was the last to be loaded, and for which target: the version the
    /// pane holds stays with it from one view to the other ([`Self::shown_version`]).
    shown_as: Option<(MainViewMode, DiffTarget)>,
    /// The file in the pane is to be compared with the one on disk once the load on its way has
    /// ended, and the agent that was at work: `None` inside for none.
    pub(crate) look_after_load: Option<Option<&'static str>>,
    /// The agent of the Code Mode turn that runs or ran last. Settings can name another one
    /// while it runs.
    pub code_agent: Option<glintdiff_core::assistant::code_mode::CodeAgent>,
    /// The notice about a crash of an earlier run, while it stands (`crash_view`).
    pub crash: Option<glintdiff_core::crash::CrashNotice>,
    pub status_message: Option<String>,
    /// Where the settings are kept: what Settings shows as its file and themes directory, and
    /// where a save goes. Resolved once at startup; nothing is known in a model built without
    /// one (`ConfigPaths::default()`).
    pub config_paths: ConfigPaths,
    pub reload_seq: u64,
    /// The change list has not arrived yet: the model was started without it, and the first
    /// frame is drawn before the worker has listed anything.
    pub changes_loading: bool,
    /// Which change list the stats being asked for belong to, and the rows of it whose
    /// stats could not be computed.
    pub stats: StatsProgress,
    /// Some row has no line counts to show yet: the totals in the header are of the others.
    pub counts_missing: bool,
    /// Whether an import of issue tracker patterns is with the worker. Kept here, not in the
    /// Settings dialog, so that closing and reopening Settings neither hides a running import
    /// nor lets a second one start.
    pub pattern_import_running: bool,
    /// Current state of signed release update checks (shared wording from `glintdiff-core`).
    pub update_status: glintdiff_core::updates::UpdateStatus,
    /// The channel `update_status` is about, once a check was asked for.
    pub update_channel: Option<glintdiff_core::config::UpdateChannel>,
    /// Monotonic sequence number for in-flight background update checks.
    pub update_check_seq: u64,
    /// In-flight background update check thread handle (never runs unless requested or opt-in auto).
    pub update_run: Option<glintdiff_core::updates::UpdateCheckRun>,
    /// The pull request a review is being published to, while the worker publishes it.
    pub publishing_review: Option<u64>,
    /// The words of that review.
    review_on_its_way: Option<UnsentReview>,
    /// The words of reviews that did not get there, until `P` in their review shows them again.
    reviews_not_sent: Vec<UnsentReview>,
    /// The publish dialog was refused and counts the comments again with the next list.
    publish_dialog_is_behind: bool,
    /// What the pull request being opened is doing, as the event loop last read it from the
    /// worker. `None` when none is being opened, and in a model no event loop runs.
    pub opening_activity: Option<Activity>,
    /// Which frame of the activity spinner to draw, set by the event loop before each frame.
    pub spin: Spin,
    pub file_seq: u64,
    pub nav_seq: u64,

    pub jump_history: JumpHistory,
    pub highlighted_line: Option<(String, u32, DiffSide)>,
    pub pending_jump: Option<(String, u32, DiffSide, Option<usize>)>,
    /// A jump to the comment on a hunk (its path and id) that waits for the diff of its file:
    /// the hunk is found by its hash once the diff is in.
    pub pending_comment: Option<(String, i64)>,
    /// A jump to a pull request thread (the path of its file and the host's id of the
    /// thread) that waits for the diff of its file: it is placed once the diff is in.
    pub pending_thread: Option<(String, String)>,
    /// The pending jump is the view handoff: when its line is outside the diff, go to the
    /// nearest changed line instead of expanding the whole file.
    pub pending_jump_nearest: bool,
    pub pending_g: bool,

    pub theme_registry: ThemeRegistry,
    pub theme_spec: String,
    /// What `--theme` said, when it was given: it decides the theme of this run and is never
    /// written to the settings file.
    pub command_line_theme: Option<String>,
    pub theme: Theme,
    pub tui_theme: TuiTheme,
    pub color_support: ColorSupport,
    pub terminal_dark: bool,

    /// Rendered preview of the focused file (Markdown, images).
    pub preview: PreviewState,

    /// Issue and pull request links of the frame, and what the terminal was told of them.
    pub links: LinkState,
    /// What the last frame drew where, for the mouse.
    pub hits: crate::mouse::HitMap,
    /// The Review Queue: its listings, the view and filter shown, and what is looked up. It
    /// is carried over when the app switches to another review or repository.
    pub queue: QueuePanel,
    /// The preview card of the issue or pull request link under the pointer, or the one `K`
    /// asked for in the `PR & Jira` tab.
    pub link_card: crate::link_card::LinkCardState,
    /// The repository's main and linked worktrees, as the worker last listed them. Empty
    /// until the first answer, and in a repository with a single worktree.
    pub worktrees: Vec<WorktreeInfo>,
    /// A worktree listing is with the worker.
    pub worktrees_loading: bool,
    /// Why the last listing failed or came back short.
    pub worktrees_error: Option<String>,
    /// Sequence number of the listing last asked for.
    pub worktrees_seq: u64,
}

/// A row of the PR & Jira tab the cursor can rest on, in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrTabItem {
    /// The review's pull request.
    PullRequest,
    /// A review thread of the pull request, by index.
    Thread(usize),
    /// An entry of the pull request's discussion (a review's summary or a conversation
    /// comment), by index into `PullRequestInfo::discussion_entries`.
    Discussion(usize),
    /// An issue of the review, by index into `ExternalReviewContext::issue_rows`.
    Issue(usize),
}

impl AppModel {
    /// Takes over the update check of the review that is left: it is about the app.
    pub fn keep_updates_of(&mut self, left: &mut AppModel) {
        self.update_channel = left.update_channel;
        self.update_check_seq = left.update_check_seq;
        self.update_status = std::mem::take(&mut left.update_status);
        self.update_run = left.update_run.take();
    }

    /// Drops what a check said, or will say, about another channel than the one in the settings.
    fn follow_update_channel(&mut self) {
        if self
            .update_channel
            .is_some_and(|channel| channel != self.config.updates.channel)
        {
            self.update_channel = None;
            self.update_check_seq += 1;
            self.update_run = None;
            self.update_status = glintdiff_core::updates::UpdateStatus::Idle;
        }
    }

    /// Starts looking for a release on `channel`, or nothing while a check is on its way.
    pub(crate) fn begin_update_check(
        &mut self,
        channel: glintdiff_core::config::UpdateChannel,
    ) -> Option<Effect> {
        if self.update_status.is_busy() {
            return None;
        }
        self.update_channel = Some(channel);
        self.update_check_seq += 1;
        self.update_status = glintdiff_core::updates::UpdateStatus::Checking;
        Some(Effect::CheckForUpdates {
            seq: self.update_check_seq,
            channel,
        })
    }

    /// The external work on its way, the one that started first first: the Review Queue's
    /// run, a pull request being opened, a sync, a publish, a thread action and an import of
    /// issue tracker patterns. Worked out from the state that says each is on its way, so an
    /// activity is gone as soon as its answer, failure or cancellation is in.
    pub fn activities(&self) -> Vec<Activity> {
        let mut out = Vec::new();
        if let Some(activity) = self.queue.queue.activity() {
            out.push(activity);
        }
        if self.overlay == Overlay::ReviewQueue
            && let Some(activity) = self.queue.detail_activity()
        {
            out.push(activity);
        }
        if let Overlay::OpenPullRequest {
            fetching: Some(reference),
            ..
        } = &self.overlay
        {
            out.push(
                self.opening_activity
                    .clone()
                    .unwrap_or_else(|| glintdiff_core::pull_request::fetch_activity(reference)),
            );
        }
        if self.syncing_external {
            out.push(Activity::syncing_context());
        }
        if let Some(number) = self.publishing_review {
            out.push(Activity::publishing_review(Some(number)));
        }
        if let Some(pending) = self.thread_actions.running() {
            out.push(Activity::thread_action(&pending.action));
        }
        if self.pattern_import_running {
            out.push(Activity::importing_patterns());
        }
        if matches!(
            self.update_status,
            glintdiff_core::updates::UpdateStatus::Checking
        ) {
            out.push(Activity::checking_updates());
        }
        out
    }

    /// The rows of the PR & Jira tab the cursor moves over: the pull request, its review
    /// threads, then the review's issues (primary first).
    pub fn pr_tab_items(&self) -> Vec<PrTabItem> {
        let mut items = Vec::new();
        if let Some(pr) = &self.external.pull_request {
            items.push(PrTabItem::PullRequest);
            items.extend((0..pr.threads.len()).map(PrTabItem::Thread));
            items.extend((0..pr.discussion_entries().len()).map(PrTabItem::Discussion));
        }
        items.extend((0..self.external.issue_rows().len()).map(PrTabItem::Issue));
        items
    }

    /// Takes the review's pull request and issues, and prepares the pull request description
    /// for the PR tab. Every change of the context goes through here, so the description is
    /// parsed when it changes and never while a frame is drawn.
    pub fn set_external(&mut self, external: ExternalReviewContext) {
        fn threads_of(context: &ExternalReviewContext) -> &[PrReviewThread] {
            context
                .pull_request
                .as_ref()
                .map_or(&[], |pr| pr.threads.as_slice())
        }
        fn body(context: &ExternalReviewContext) -> Option<&str> {
            context.pull_request.as_ref().map(|pr| pr.body.as_str())
        }
        // A reload hands over the same text most of the time: it is prepared only when the
        // text, or what its references link to, is different.
        let links_changed = external.links != self.external.links;
        if body(&external) != body(&self.external) || links_changed {
            self.pr_tab.set_description(match &external.pull_request {
                Some(pr) => Description::prepare(&pr.body, &external.links),
                None => Description::Empty,
            });
        }
        let threads_changed = threads_of(&external) != threads_of(&self.external);
        let cursor = self.comment_tab_cursor_key();
        self.external = external;
        // A sync can answer links that had no details before.
        self.link_card.previews.clear_cache();
        self.clamp_pr_tab_cursor();
        self.keep_comment_cursor(cursor);
        if (links_changed || threads_changed)
            && self.focused.is_some()
            && self.main_view_mode == MainViewMode::Diff
        {
            // What a reference links to is part of how a comment is laid out.
            self.rebuild_diff_rows_keeping_place();
        } else {
            self.refresh_comment_bodies();
            if threads_changed && self.main_view_mode == MainViewMode::Source {
                self.rebuild_overview_rail();
            }
        }
    }

    /// Prepares the comment, reply and review thread bodies that are shown and not prepared
    /// yet, and forgets those no longer shown. Called whenever comments or the review's
    /// context are loaded, never while a frame is drawn: a body is parsed once.
    pub fn refresh_comment_bodies(&mut self) {
        let comments = self
            .all_comments
            .iter()
            .chain(self.focused.iter().flat_map(|f| f.comments.iter()));
        let bodies = comments
            .flat_map(|c| {
                std::iter::once(c.body.as_str()).chain(c.replies.iter().map(|r| r.body.as_str()))
            })
            .chain(
                self.external
                    .pull_request
                    .iter()
                    .flat_map(|pr| pr.threads.iter())
                    .flat_map(|thread| thread.comments.iter())
                    .map(|c| c.body.as_str()),
            )
            .chain(self.external.pull_request.iter().flat_map(|pr| {
                pr.discussion
                    .reviews
                    .iter()
                    .map(|r| r.body.as_str())
                    .chain(pr.discussion.conversation.iter().map(|c| c.body.as_str()))
            }));
        self.comment_bodies.refresh(
            &self.external.links,
            bodies,
            crate::comment_view::CommentBody::new,
        );
    }

    /// Prepares what is new in the assistant's answers. Called after every message, never while
    /// a frame is drawn; what was prepared before is kept.
    pub fn refresh_answers(&mut self) {
        // The citations under an answer lead to its places here, so none is made a link.
        let no_places = |_: &str| None;
        for (chat, answers) in [
            (&self.assistant, &mut self.assistant_answers),
            (&self.code_assistant, &mut self.code_answers),
        ] {
            answers.refresh(
                &chat.entries,
                &self.external.links,
                &no_places,
                &mut crate::comment_view::CommentBody::new,
            );
        }
    }

    /// How a comment body is laid out in the diff pane, `indent` cells in.
    pub fn diff_comment_layout(&self, indent: usize) -> crate::comment_view::BodyLayout<'_> {
        crate::comment_view::BodyLayout {
            width: self
                .last_diff_width
                .saturating_sub(indent as u16 + 1)
                .max(1),
            links: crate::comment_view::link_display(self.links.enabled),
            surface: crate::markdown_view::MdSurface::Main,
            theme: &self.tui_theme,
            known: &self.external.links,
        }
    }

    /// Adds the card of `comment` to `rows`: its heading, the lines of its body, and each
    /// reply with the lines of its body.
    fn push_comment_rows(&self, rows: &mut Vec<DiffVisualRow>, comment: &ReviewComment) {
        rows.push(DiffVisualRow::InlineComment {
            comment: comment.clone(),
        });
        // A folded card is its heading alone, which says what is folded away.
        if comment_fold::is_folded(comment) {
            rows.push(DiffVisualRow::CommentEnd);
            return;
        }
        let text = |rows: &mut Vec<DiffVisualRow>, body: &str, reply: bool| {
            let indent = if reply {
                REPLY_BODY_INDENT
            } else {
                COMMENT_BODY_INDENT
            };
            let count = crate::comment_view::body_lines(
                &self.comment_bodies,
                body,
                self.diff_comment_layout(indent),
            )
            .len();
            let shared: Rc<str> = body.into();
            rows.extend((0..count).map(|line| DiffVisualRow::CommentText {
                body: Rc::clone(&shared),
                line,
                reply,
            }));
        };
        text(rows, &comment.body, false);
        for reply in &comment.replies {
            rows.push(DiffVisualRow::CommentReply {
                author: reply.author_name.clone(),
                kind: reply.author_kind.as_str(),
                created_at: reply.created_at,
            });
            text(rows, &reply.body, true);
        }
        rows.push(DiffVisualRow::CommentEnd);
    }

    /// Adds the card of the pull request thread `placed` to `rows`: its heading, why it is not
    /// on a line when it is not, and unless it is folded each comment it shows with the lines
    /// of its body. The heading names the first comment's author.
    fn push_thread_rows(&self, rows: &mut Vec<DiffVisualRow>, placed: PlacedThread) {
        let Some(thread) = self.pr_threads().get(placed.index) else {
            return;
        };
        let shown = ShownThread {
            thread,
            copy_of: placed.copy_of,
        };
        rows.push(DiffVisualRow::ThreadHeading {
            thread: placed.index,
            copy_of: placed.copy_of,
        });
        if let ThreadPlace::Unplaced(why) = placed.place {
            // Wrapped like a body, so a narrow pane does not cut the reason off.
            let width = self.diff_comment_layout(COMMENT_BODY_INDENT).width;
            rows.extend(
                crate::view::wrap_words(why.sentence(), usize::from(width))
                    .into_iter()
                    .map(|text| DiffVisualRow::ThreadNote { text }),
            );
        }
        if self.thread_folds.is_folded(thread) {
            rows.push(DiffVisualRow::ThreadEnd);
            return;
        }
        for (index, comment) in shown.comments().iter().enumerate() {
            let reply = index > 0;
            if reply {
                rows.push(DiffVisualRow::ThreadAuthor {
                    author: comment.author.clone(),
                    created_at: comment.created_at,
                });
            }
            let count = crate::comment_view::body_lines(
                &self.comment_bodies,
                &comment.body,
                self.diff_comment_layout(thread_body_indent(reply)),
            )
            .len();
            let shared: Rc<str> = comment.body.as_str().into();
            rows.extend((0..count).map(|line| DiffVisualRow::ThreadText {
                body: Rc::clone(&shared),
                line,
                reply,
            }));
        }
        rows.push(DiffVisualRow::ThreadEnd);
    }

    /// The GitHub thread that holds the published copy of comment `id`, once a sync read it.
    pub fn published_thread(&self, id: i64) -> Option<&PrReviewThread> {
        review_threads::thread_of_published(
            self.pr_threads(),
            &self.all_comments,
            &self.comment_labels,
            id,
        )
    }

    /// The comment published to GitHub under the cursor: the Comments tab's, or the card the
    /// diff cursor is in.
    pub fn selected_published_comment(&self) -> Option<&ReviewComment> {
        self.comment_to_edit()
            .filter(|c| c.github_comment_id.is_some())
    }

    /// The review threads of the review's pull request.
    pub fn pr_threads(&self) -> &[PrReviewThread] {
        self.external
            .pull_request
            .as_ref()
            .map_or(&[], |pr| pr.threads.as_slice())
    }

    /// The entries of the Comments tab under the filter: the reviewer's comments, then the
    /// threads from GitHub.
    pub fn comment_tab_items(&self) -> Vec<CommentItem<'_>> {
        self.comment_list().items
    }

    /// The Comments tab's list: its entries, how many threads from GitHub there are, and the
    /// filter that applies (everything while there are none).
    pub fn comment_list(&self) -> review_threads::CommentList<'_> {
        review_threads::comment_list(
            &self.all_comments,
            self.pr_threads(),
            &self.comment_labels,
            self.comment_filter,
        )
    }

    /// How many threads from GitHub the Comments tab can list.
    pub fn github_thread_count(&self) -> usize {
        review_threads::shown_threads(self.pr_threads(), &self.all_comments, &self.comment_labels)
            .len()
    }

    /// What the cursor of the Comments tab is on, while that tab is shown.
    pub fn comment_tab_cursor_key(&self) -> Option<CommentKey> {
        if self.inspector_tab != InspectorTab::Comments {
            return None;
        }
        self.comment_tab_items()
            .get(self.inspector_cursor)?
            .key(&self.all_comments)
    }

    /// Puts the cursor of the Comments tab back on `key` after its entries changed (a reload,
    /// a sync, another filter); on the first entry when `key` is not among them any more.
    fn keep_comment_cursor(&mut self, key: Option<CommentKey>) {
        if self.inspector_tab != InspectorTab::Comments {
            return;
        }
        let items = self.comment_tab_items();
        let found = key.and_then(|key| {
            items
                .iter()
                .position(|item| item.key(&self.all_comments).as_ref() == Some(&key))
        });
        let len = items.len();
        self.inspector_cursor = match found {
            Some(at) => at,
            None => self.inspector_cursor.min(len.saturating_sub(1)),
        };
    }

    /// The reviewer's comment under the cursor of the Comments tab.
    pub fn selected_tab_comment(&self) -> Option<&ReviewComment> {
        match self.comment_tab_items().get(self.inspector_cursor)? {
            CommentItem::Local(index) => self.all_comments.get(*index),
            CommentItem::GitHub(_) => None,
        }
    }

    /// The thread from GitHub the cursor is on: under the cursor of the Comments tab while
    /// the side panel has the keyboard, or the card the diff cursor is in while the main pane
    /// has it. Its index in the pull request's threads.
    pub fn selected_thread(&self) -> Option<usize> {
        match self.focus {
            FocusPane::Inspector if self.inspector_tab == InspectorTab::Comments => {
                match self.comment_tab_items().get(self.inspector_cursor)? {
                    CommentItem::GitHub(shown) => self
                        .pr_threads()
                        .iter()
                        .position(|t| t.id == shown.thread.id),
                    CommentItem::Local(_) => None,
                }
            }
            // A rendered preview hides the cards of the diff: none of them is selected.
            FocusPane::Diff if !self.preview.active => {
                let rows = &self.diff_rows;
                let cursor = self.diff_cursor;
                rows.get(cursor).filter(|row| row.is_comment())?;
                match rows[..=cursor]
                    .iter()
                    .rev()
                    .find(|row| row.is_card_heading())?
                {
                    DiffVisualRow::ThreadHeading { thread, .. } => Some(*thread),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Keeps the cursor on a row after the tab's rows changed (a sync, a pinned issue).
    fn clamp_pr_tab_cursor(&mut self) {
        if self.inspector_tab == InspectorTab::PrAndIssues {
            let len = self.pr_tab_items().len();
            self.inspector_cursor = self.inspector_cursor.min(len.saturating_sub(1));
        }
    }

    /// The row of the PR & Jira tab under the cursor, when that tab has the focus.
    pub fn focused_pr_tab_item(&self) -> Option<PrTabItem> {
        (self.focus == FocusPane::Inspector && self.inspector_tab == InspectorTab::PrAndIssues)
            .then(|| self.pr_tab_items().get(self.inspector_cursor).copied())
            .flatten()
    }

    /// Display text and URL of the reference under the cursor: the pull request or an issue.
    /// `None` when the cursor is elsewhere; a reference without a link has `None` as its URL.
    pub fn focused_reference(&self) -> Option<(String, Option<String>)> {
        match self.focused_pr_tab_item()? {
            PrTabItem::PullRequest => {
                let pr = self.external.pull_request.as_ref()?;
                Some((format!("PR #{}", pr.number), Some(pr.url.clone())))
            }
            PrTabItem::Issue(idx) => {
                let rows = self.external.issue_rows();
                let row = rows.get(idx)?;
                Some((row.key.to_string(), row.url.map(str::to_string)))
            }
            PrTabItem::Discussion(idx) => {
                let pr = self.external.pull_request.as_ref()?;
                let entries = pr.discussion_entries();
                let entry = entries.get(idx)?;
                Some((
                    format!("@{} {}", entry.author(), entry.phrase()),
                    entry.url().map(str::to_string),
                ))
            }
            PrTabItem::Thread(_) => None,
        }
    }

    /// The write [`Effect::SaveConfig`] asks for: what makes the settings this app runs with
    /// into `draft`, and nothing else of the file.
    pub(crate) fn settings_write(&self, draft: Box<AppConfig>) -> WriteJob {
        WriteJob::Settings {
            changes: ConfigChanges::between(&self.config, &draft),
            draft,
        }
    }

    /// Makes the write of [`Effect::SaveConfig`] and applies its outcome
    /// ([`Msg::ConfigSaved`]) at once, where the event loop hands it to the writer's thread:
    /// written, the settings hold and the status line says where they were saved (and, for the
    /// save that moves the settings out of the old macOS file, that the old file was left in
    /// place). Not written, it says why and nothing else changes. Returns what is left to do.
    pub fn save_config(&mut self, draft: &AppConfig) -> Vec<Effect> {
        let job = self.settings_write(Box::new(draft.clone()));
        match job.run(&self.config_paths) {
            Written::Settings(draft, outcome) => update(self, Msg::ConfigSaved(draft, outcome)),
            Written::TurnedOn(_) | Written::View(..) => Vec::new(),
        }
    }

    /// Initializes an `AppModel` synchronously from a `ReviewWorkspace` with deterministic
    /// dark TrueColor defaults (used for `TestBackend` tests and headless snapshots).
    pub fn from_workspace(
        ws: &ReviewWorkspace,
        config: AppConfig,
        cli_base: Option<String>,
    ) -> glintdiff_core::error::Result<Self> {
        Self::from_workspace_with_theme(
            ws,
            config,
            cli_base,
            None,
            true,
            ColorSupport::TrueColor,
            &ConfigPaths::default(),
        )
    }

    /// Initializes an `AppModel` with explicit theme override, terminal appearance polarity,
    /// terminal color depth, and where the configuration lives: custom themes are loaded from
    /// the theme directories of `paths`.
    pub fn from_workspace_with_theme(
        ws: &ReviewWorkspace,
        config: AppConfig,
        cli_base: Option<String>,
        cli_theme: Option<String>,
        terminal_dark: bool,
        color_support: ColorSupport,
        paths: &ConfigPaths,
    ) -> glintdiff_core::error::Result<Self> {
        let listed = ws.load_file_entries()?;
        Self::build(
            ws,
            config,
            cli_base,
            cli_theme,
            terminal_dark,
            color_support,
            paths,
            Some(listed),
        )
    }

    /// Initializes an `AppModel` without the change list, for a start that draws its first
    /// frame at once: nothing is listed, diffed or highlighted here. The list arrives from the
    /// worker as [`Msg::WorkerReloaded`], which also opens the first file, and the stats of
    /// its rows after it. Until then [`Self::changes_loading`] is set.
    pub fn starting(
        ws: &ReviewWorkspace,
        config: AppConfig,
        cli_base: Option<String>,
        cli_theme: Option<String>,
        terminal_dark: bool,
        color_support: ColorSupport,
        paths: &ConfigPaths,
    ) -> glintdiff_core::error::Result<Self> {
        Self::build(
            ws,
            config,
            cli_base,
            cli_theme,
            terminal_dark,
            color_support,
            paths,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        ws: &ReviewWorkspace,
        config: AppConfig,
        cli_base: Option<String>,
        cli_theme: Option<String>,
        terminal_dark: bool,
        color_support: ColorSupport,
        paths: &ConfigPaths,
        listed: Option<(Vec<ReviewedFileEntry>, ReviewProgressSummary)>,
    ) -> glintdiff_core::error::Result<Self> {
        let listed_now = listed.is_none();
        let (entries, summary) = listed.unwrap_or_default();
        let all_comments = ws.store.list_comments(ws.session.id, None)?;
        let external = ws.load_cached_external_context().unwrap_or_default();
        let mut assistant = AssistantChat::default();
        assistant.proposals = ws
            .store
            .list_comment_proposals(ws.session.id, true)
            .unwrap_or_default();

        let mut collapsed_buckets = HashSet::new();
        collapsed_buckets.insert(TriageBucket::GeneratedOrBinary);

        let theme_registry = ThemeRegistry::load_from_dirs(&config, &paths.theme_dirs());
        let theme_spec = cli_theme
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| config.ui.theme.clone());
        let resolution = theme_registry.resolve(
            &theme_spec,
            terminal_dark,
            config.ui.theme_overrides.as_ref(),
        );
        let tui_theme = TuiTheme::from_core(&resolution.theme, color_support);
        let (comment_labels, label_warnings) = config.comments.label_set();
        let initial_status = resolution
            .fallback_warning
            .or_else(|| theme_registry.warnings.first().cloned())
            .or_else(|| label_warnings.into_iter().next())
            .or_else(|| review_queue_startup_warnings(&config).into_iter().next());

        let config_review_queue = config.review_queue.clone();
        let animate = Spin::animates(&config.ui.animations);
        let mut model = Self {
            inspector_open: config.ui.inspector_open,
            diff_opts: DiffOptions {
                context_lines: config.diff.context_lines,
                ignore_whitespace: config.diff.ignore_whitespace,
                expand_all_context: false,
                expanded_gaps: BTreeMap::new(),
            },
            soft_wrap: config.diff.soft_wrap,
            preview: PreviewState::new(config.diff.preview),
            config,
            comment_labels,
            clock: Clock::default(),
            cli_base,
            context: ws.context.clone(),
            session_id: ws.session.id,
            target: ws.target.clone(),
            entries,
            summary,
            all_comments,
            external: ExternalReviewContext::default(),
            pr_tab: crate::pr_view::PrTabState::default(),
            comments_tab: Default::default(),
            comment_filter: CommentFilter::default(),
            thread_folds: ThreadFolds::default(),
            thread_actions: ThreadActions::default(),
            comment_bodies: Default::default(),
            syncing_external: false,
            focus: FocusPane::Files,
            nav_open: true,
            nav_scope: NavScope::Changed,
            nav_mode: NavViewMode::TriageGroups,
            nav_filter: NavFilter::All,
            collapsed_buckets,
            collapsed_dirs: HashSet::new(),
            repo_files: Vec::new(),
            repo_file_info: Vec::new(),
            repo_files_loaded: false,
            repo_files_seq: 0,
            repo_files_target: None,
            repo_files_pending_target: None,
            repo_files_truncated: false,
            tree_filters: TreeFilters::default(),
            repo_files_shown: Vec::new(),
            repo_files_summary: None,
            tree_filter_row: TreeFilterRow::default(),
            search: None,
            search_seq: 0,
            find: None,
            nav_rows: Vec::new(),
            nav_cursor: 0,
            nav_scroll: 0,
            focused_path: None,
            focused: None,
            old_syntax: Vec::new(),
            new_syntax: Vec::new(),
            main_view_mode: MainViewMode::Diff,
            views: WorkspaceViews::new(),
            history: crate::history_view::HistoryPane::new(),
            branches: crate::branches_view::BranchPane::new(),
            switching_review: false,
            file_dossier: crate::history_view::FileInfoPane::default(),
            source_gutter: None,
            source_rev: None,
            source_rev_pending: None,
            blame: crate::blame_view::BlamePane::default(),
            file_info: Vec::new(),
            pending_repo_handoff: None,
            source_view: None,
            source_syntax: Vec::new(),
            whole_files: WholeFiles::default(),
            diff_layout: DiffLayoutPref::Auto,
            last_diff_width: 120,
            diff_rows: Vec::new(),
            overview_marks: OverviewMarks::default(),
            overview_marks_rev: 0,
            overview_buckets_cache: RefCell::new((u64::MAX, 0, OverviewBuckets::default())),
            overview_hover_cell: None,
            overview_hover_status: None,
            overview_hover_saved_status: None,
            diff_cursor: 0,
            diff_scroll: 0,
            loading_file: false,
            inspector_tab: InspectorTab::Comments,
            inspector_cursor: 0,
            symbols: SymbolList::default(),
            symbol_filter_focused: false,
            assistant,
            assistant_scroll: 0,
            assistant_mode: AssistantMode::default(),
            code_assistant: AssistantChat::default(),
            assistant_answers: Default::default(),
            code_answers: Default::default(),
            code_disk: Default::default(),
            trusted: Default::default(),
            code_wanted: false,
            code_mode_note: false,
            permission_arming: Default::default(),
            card_clock: Default::default(),
            permission_card_drawn: Default::default(),
            permission_no_room: Default::default(),
            permission_had_no_room: None,
            permission_scroll: (0, 0),
            permission_scroll_max: Default::default(),
            permission_scroll_page: Default::default(),
            permission_layout: Default::default(),
            permission_key_at: None,
            terminal_focused: true,
            overlay: Overlay::None,
            about: crate::about_view::AboutState::default(),
            terminal_term: None,
            dirty_banner: false,
            reading: Reading::default(),
            shown_as: None,
            look_after_load: None,
            code_agent: None,
            crash: None,
            status_message: initial_status,
            config_paths: paths.clone(),
            reload_seq: 0,
            changes_loading: listed_now,
            stats: StatsProgress::default(),
            counts_missing: false,
            pattern_import_running: false,
            update_status: glintdiff_core::updates::UpdateStatus::Idle,
            update_channel: None,
            update_check_seq: 0,
            update_run: None,
            publishing_review: None,
            review_on_its_way: None,
            reviews_not_sent: Vec::new(),
            publish_dialog_is_behind: false,
            opening_activity: None,
            spin: Spin { millis: 0, animate },
            file_seq: 0,
            nav_seq: 0,
            jump_history: JumpHistory::default(),
            highlighted_line: None,
            pending_jump: None,
            pending_comment: None,
            pending_thread: None,
            pending_jump_nearest: false,
            pending_g: false,
            theme_registry,
            theme_spec: resolution.requested,
            command_line_theme: None,
            theme: resolution.theme,
            tui_theme,
            color_support,
            terminal_dark,
            links: LinkState::default(),
            hits: crate::mouse::HitMap::default(),
            queue: QueuePanel::new(Default::default(), &config_review_queue),
            link_card: Default::default(),
            worktrees: Vec::new(),
            worktrees_loading: false,
            worktrees_error: None,
            worktrees_seq: 0,
            nav_wheel_anchor: None,
            nav_viewport: 0,
            help_scroll_max: 0,
            trust_scroll_max: 0,
            trust_page: 0,
            diff_viewport: 0,
        };

        model.rebuild_nav_rows();
        if model.select_first_file_row()
            && let Some(entry) = model.selected_entry().cloned()
        {
            model.focused_path = Some(entry.stat.path.clone());
            if let Ok(focused) = ws.load_focused_file(&entry.stat, &model.diff_opts, false) {
                let old_syn = tokenize_lines(&focused.stat.path, &focused.blobs.old_text);
                let new_syn = tokenize_lines(&focused.stat.path, &focused.blobs.new_text);
                model.apply_loaded_file(focused, old_syn, new_syn, false);
            }
        }
        model.set_external(external);
        Ok(model)
    }

    /// Resolves and applies a theme selector (`"auto"`, preset name, or custom theme name)
    /// without altering viewport scroll position or in-progress drafts.
    pub fn apply_theme_spec(&mut self, spec: &str) {
        let resolution = self.theme_registry.resolve(
            spec,
            self.terminal_dark,
            self.config.ui.theme_overrides.as_ref(),
        );
        self.theme_spec = resolution.requested;
        self.tui_theme = TuiTheme::from_core(&resolution.theme, self.color_support);
        self.theme = resolution.theme;
        if let Some(warn) = resolution.fallback_warning {
            self.status_message = Some(warn);
        }
    }

    /// Updates terminal color capability tier and recomputes the active `TuiTheme`.
    pub fn set_color_support(&mut self, support: ColorSupport) {
        self.color_support = support;
        self.tui_theme = TuiTheme::from_core(&self.theme, support);
    }

    /// Puts the navigator cursor on the first file row. Returns whether there is one.
    fn select_first_file_row(&mut self) -> bool {
        let first = self
            .nav_rows
            .iter()
            .position(|r| matches!(r, NavRow::File { .. }));
        if let Some(first) = first {
            self.nav_cursor = first;
        }
        first.is_some()
    }

    /// The request for the stats the list is still missing: at most `limit` rows, those in
    /// and below the navigator's window first. `None` when every row has its stats.
    fn request_stats(&self, limit: usize) -> Option<Effect> {
        if self.summary.pending_stats == 0 {
            return None;
        }
        let in_view: Vec<&str> = self
            .nav_rows
            .iter()
            .skip(self.nav_scroll)
            .take(FIRST_STATS_BATCH)
            .filter_map(|row| match row {
                NavRow::File { entry_idx, .. } => self.entries.get(*entry_idx),
                NavRow::RepoFile { entry_idx, .. } => {
                    entry_idx.and_then(|idx| self.entries.get(idx))
                }
                _ => None,
            })
            .map(|entry| entry.stat.path.as_str())
            .collect();
        let stats = self.stats.next_batch(&self.entries, &in_view, limit);
        (!stats.is_empty()).then_some(Effect::RequestStats {
            seq: self.stats.seq(),
            stats,
        })
    }

    /// What a mark of the file under the cursor is stored for, or what to tell the reviewer
    /// instead: a mark is for the version on screen, so the file must be the one in the pane.
    /// `None` when there is no file to mark.
    fn change_to_mark(&self) -> Option<Result<ShownChange<'_>, String>> {
        let listed = self.selected_entry().map(|entry| entry.stat.path.as_str());
        let path = listed.or(self.focused_path.as_deref())?;
        let row = self.entries.iter().find(|entry| entry.stat.path == path);
        let shown = self.shown_path() == Some(path);
        if shown && let Some(change) = self.shown_change() {
            return Some(Ok(change));
        }
        Some(Err(if shown && !self.loading_file {
            mark_refusal(path, self.source_rev.is_some(), row.is_some())
        } else if row.is_some_and(|row| row.stat.stats_pending) {
            format!("Still counting the changes of {path}. Try again in a moment.")
        } else if self.loading_file {
            format!("Still loading {path}.")
        } else {
            format!("{path} is not loaded.")
        }))
    }

    /// Says what a stored mark came to where that is less than the file: in what changed since
    /// the last review, a mark covers what is shown.
    pub fn say_mark_outcome(&mut self, path: &str, status: ReviewStatus, outcome: MarkOutcome) {
        if status == ReviewStatus::Reviewed
            && let Some(rest) = outcome.sentence(path)
        {
            self.status_message = Some(rest);
        }
    }

    /// Marks the file on screen with what `next` makes of its status, or says why not.
    fn mark_shown_file(
        &mut self,
        next: impl Fn(DerivedStatus) -> ReviewStatus,
        effects: &mut Vec<Effect>,
    ) {
        if self.switching_review {
            self.status_message = Some("Switching to the commit…".to_string());
            return;
        }
        let refusal = match self.change_to_mark() {
            None => return,
            Some(Ok(change)) => {
                // In a part of a range the mark can be one of what is shown alone.
                let status = if change.is_read() {
                    DerivedStatus::Reviewed
                } else {
                    change.status
                };
                effects.push(Effect::PersistFileStatus {
                    stat: change.stat.clone(),
                    status: next(status),
                });
                return;
            }
            Some(Err(refusal)) => refusal,
        };
        self.status_message = Some(refusal);
    }

    /// The view the workspace shows.
    pub fn view(&self) -> WorkspaceView {
        self.views.active()
    }

    /// Sets the active view without handing anything over (what `--view` asks at start).
    pub fn enter_workspace_view(&mut self, view: WorkspaceView) {
        self.views.set_active(view);
        self.inspector_tab = InspectorTab::default_for(view);
        if view == WorkspaceView::Repo {
            self.main_view_mode = MainViewMode::Source;
            self.nav_scope = NavScope::AllFiles;
            self.diff_rows.clear();
        }
    }

    /// Shows `view` with what it remembered, without opening a file: a jump restores its own
    /// location next.
    pub fn restore_workspace_view(&mut self, view: WorkspaceView) {
        if self.view() == view {
            return;
        }
        self.remember_view_state();
        self.views.set_active(view);
        self.restore_view_state();
        self.nav_scope = match view {
            WorkspaceView::Repo => NavScope::AllFiles,
            WorkspaceView::Review => NavScope::Changed,
        };
    }

    /// The listed files the tree filters show, in path order, as worked out when the listing
    /// or a filter last changed. Without a classified listing (an older answer, a test) only
    /// the path filter applies.
    pub fn repo_files_shown(&self) -> &[String] {
        &self.repo_files_shown
    }

    /// The sentence that says how many files the filters show, while they show fewer.
    pub fn tree_filter_summary(&self) -> Option<&str> {
        self.repo_files_summary.as_deref()
    }

    /// Works out what the tree shows and how many files that is. Called when the listing or a
    /// filter changes, never while a frame is drawn.
    fn refresh_repo_files_shown(&mut self) {
        let shown: Vec<String> = if self.repo_file_info.is_empty() {
            self.repo_files
                .iter()
                .filter(|path| {
                    self.tree_filters.path.is_empty()
                        || path
                            .to_lowercase()
                            .contains(&self.tree_filters.path.to_lowercase())
                })
                .cloned()
                .collect()
        } else {
            self.tree_filters
                .matching(&self.repo_file_info)
                .map(|info| info.path.clone())
                .collect()
        };
        let total = if self.repo_file_info.is_empty() {
            self.repo_files.len()
        } else {
            self.repo_file_info.len()
        };
        self.repo_files_summary = self
            .tree_filters
            .summary(shown.len(), total)
            .map(|summary| summary.to_string());
        self.repo_files_shown = shown;
    }

    /// The languages the tree holds, for the language row of [`Overlay::TreeFilters`].
    pub fn tree_languages(&self) -> Vec<String> {
        TreeFilters::languages(&self.repo_file_info)
    }

    /// The file and language the identifier under the cursor belongs to, for `gr`.
    pub fn identifier_at_cursor(&self) -> Option<(String, Option<AstLanguage>)> {
        let (side, line) = self.current_cursor_line();
        let line = line?;
        match self.nav_target()? {
            NavTarget::Focused(view) => {
                let text = match side {
                    DiffSide::Old => &view.blobs.old_text,
                    DiffSide::New => &view.blobs.new_text,
                };
                let identifier = extract_identifier_at(&view.stat.path, text, line, None)?;
                Some((identifier.name, AstLanguage::from_path(&view.stat.path)))
            }
            NavTarget::Source(view) => {
                let identifier = extract_identifier_at(&view.path, &view.blob.text, line, None)?;
                Some((identifier.name, AstLanguage::from_path(&view.path)))
            }
        }
    }

    /// Opens the repository-wide search (`g/`). Nothing is scanned until `Enter`: the query is
    /// typed first.
    pub fn open_repo_search(&mut self) {
        if self.overlay != Overlay::None {
            return;
        }
        self.search_seq += 1;
        self.search = Some(SearchView::text(self.search_seq, SearchQuery::default()));
        self.overlay = Overlay::RepositorySearch;
    }

    /// Starts the repository search's query again as a new run.
    pub fn start_search_run(&mut self, effects: &mut Vec<Effect>) {
        let Some(search) = &mut self.search else {
            return;
        };
        if search.request.is_empty() {
            self.status_message = Some("Type what to search for first.".to_string());
            return;
        }
        self.search_seq += 1;
        let seq = self.search_seq;
        search.restart(seq);
        effects.push(Effect::StartSearch {
            seq,
            request: search.request.clone(),
        });
    }

    /// Opens `gr`: the textual references of the symbol under the cursor, scanned at once.
    pub fn open_references(&mut self, effects: &mut Vec<Effect>) {
        if self.overlay != Overlay::None {
            return;
        }
        let Some((name, language)) = self.identifier_at_cursor() else {
            self.status_message =
                Some("No symbol under the cursor to find references of.".to_string());
            return;
        };
        self.search_seq += 1;
        let search = SearchView::references(self.search_seq, name, language);
        effects.push(Effect::StartSearch {
            seq: search.seq,
            request: search.request.clone(),
        });
        self.search = Some(search);
        self.overlay = Overlay::References;
    }

    /// Closes the search or references list and stops its run.
    pub fn close_search(&mut self, effects: &mut Vec<Effect>) {
        let was_running = self.search.as_ref().is_some_and(|search| search.running);
        self.search = None;
        self.overlay = Overlay::None;
        if was_running {
            effects.push(Effect::CancelSearch);
        }
    }

    /// Opens in Repo View's Source view the match the list's cursor is on, through the jump
    /// history.
    pub fn jump_to_search_match(&mut self, effects: &mut Vec<Effect>) {
        let Some(found) = self
            .search
            .as_ref()
            .and_then(SearchView::selected_match)
            .cloned()
        else {
            return;
        };
        self.close_search(effects);
        self.jump_to_repo_location(&found, effects);
    }

    /// Shows `found` in Repo View's Source view, switching to Repo View first when the review
    /// is what is shown. Where the reviewer was is recorded before the switch, so `Ctrl-o`
    /// goes back to the review and not to the Repo View that is opening.
    fn jump_to_repo_location(&mut self, found: &SearchMatch, effects: &mut Vec<Effect>) {
        let record = self.view() == WorkspaceView::Repo;
        if !record {
            if let Some(current) = self.current_jump_location() {
                self.jump_history.push(current);
            }
            // A ref remembered in Repo View would show its version of the file, not the one
            // the review was searched.
            self.views.memory_of_mut(WorkspaceView::Repo).browse_ref = None;
            self.switch_workspace_view(WorkspaceView::Repo, effects);
            // The switch hands the review's file over; the jump names the file it opens.
            self.pending_repo_handoff = None;
        }
        self.open_parents_of(&found.path);
        navigate_to_location(
            self,
            found.path.clone(),
            found.line,
            DiffSide::New,
            None,
            record,
            effects,
        );
    }

    /// Opens in-file find (`gf`) over the Source view. It finds nothing until something is
    /// typed.
    pub fn open_find_in_file(&mut self) {
        if self.overlay != Overlay::None {
            return;
        }
        if self.main_view_mode != MainViewMode::Source || self.source_view.is_none() {
            self.status_message =
                Some("In-file find works in Source view: press O to show it.".to_string());
            return;
        }
        self.find = Some(InFileFind::default());
        self.overlay = Overlay::FindInFile;
    }

    /// Finds the query of [`AppModel::find`] in the Source view again, after a key typed into
    /// it or a setting flipped.
    pub fn recompute_find(&mut self, reveal: bool) {
        let query = self.find.as_ref().map(|find| find.query.clone());
        let Some(query) = query else {
            return;
        };
        let Some(source) = &self.source_view else {
            self.find = None;
            return;
        };
        // The text is borrowed, not cloned: a key typed into the bar reads the file again.
        let mut find = std::mem::take(&mut self.find).unwrap_or_default();
        find.query = query;
        find.refind(&source.blob.text);
        self.find = Some(find);
        self.rebuild_overview_rail();
        if reveal {
            self.reveal_find_match();
        }
    }

    /// Shows the line of the match in-file find is on.
    pub fn reveal_find_match(&mut self) {
        let Some(line) = self.find.as_ref().and_then(InFileFind::current_match) else {
            return;
        };
        if self.jump_to_line_on_side(line.line, DiffSide::New, None) {
            self.focus = FocusPane::Diff;
        } else {
            self.status_message = Some(format!("Line {} is not shown.", line.line));
        }
    }

    /// The query of the find bar, for its field.
    pub fn find_query(&self) -> Option<&SearchQuery> {
        self.find.as_ref().map(|find| &find.query)
    }

    /// The navigation cursor's row, by the file path or folder the row stands for.
    fn nav_cursor_key(&self) -> Option<String> {
        match self.nav_rows.get(self.nav_cursor) {
            Some(NavRow::File { .. } | NavRow::RepoFile { .. }) => {
                self.selected_path().map(str::to_string)
            }
            Some(NavRow::DirHeader { dir_path, .. }) => Some(format!("dir:{dir_path}")),
            Some(NavRow::GroupHeader { bucket, .. }) => Some(format!("bucket:{}", bucket.label())),
            None => None,
        }
    }

    /// Puts the navigator cursor back on the row `key` names, when the rows of the view have
    /// one.
    fn restore_nav_cursor(&mut self, key: Option<&str>) {
        let Some(key) = key else { return };
        let position = self.nav_rows.iter().position(|row| match (row, key) {
            (NavRow::DirHeader { dir_path, .. }, _) => key == format!("dir:{dir_path}"),
            (NavRow::GroupHeader { bucket, .. }, _) => key == format!("bucket:{}", bucket.label()),
            (NavRow::File { entry_idx, .. }, _) => self
                .entries
                .get(*entry_idx)
                .is_some_and(|entry| entry.stat.path == key),
            (NavRow::RepoFile { path, .. }, _) => path == key,
        });
        if let Some(position) = position {
            self.nav_cursor = position;
        }
    }

    /// Copies the live per-view fields into the active view's memory.
    fn remember_view_state(&mut self) {
        let tab = self.inspector_tab;
        let cursor = self.nav_cursor_key();
        let scroll = self.nav_scroll;
        let collapsed: std::collections::BTreeSet<String> =
            self.collapsed_dirs.iter().cloned().collect();
        let last_path = self
            .shown_path()
            .map(str::to_string)
            .or_else(|| self.selected_path().map(str::to_string));
        let last_line = self.current_cursor_line().1.unwrap_or(1);
        let mode = self.main_view_mode;
        let memory = self.views.memory_mut();
        memory.inspector_tab = Some(tab);
        memory.nav_cursor = cursor;
        memory.nav_scroll = scroll;
        memory.collapsed_dirs = collapsed;
        memory.last_path = last_path;
        memory.last_line = last_line;
        memory.main_view_mode = mode;
    }

    /// Reads the active view's memory back into the live fields.
    fn restore_view_state(&mut self) {
        let view = self.view();
        self.inspector_tab = self
            .views
            .memory()
            .inspector_tab
            .unwrap_or_else(|| InspectorTab::default_for(view))
            .or_default_for(view);
        self.nav_scroll = self.views.memory().nav_scroll;
        self.collapsed_dirs = self.views.memory().collapsed_dirs.iter().cloned().collect();
        self.rebuild_nav_rows();
        let cursor = self.views.memory().nav_cursor.clone();
        self.restore_nav_cursor(cursor.as_deref());
    }

    /// Switches to `view`, keeping what the view left behind and handing the file and line in
    /// the main pane over to the other view.
    pub fn switch_workspace_view(&mut self, view: WorkspaceView, effects: &mut Vec<Effect>) {
        if self.view() == view {
            return;
        }
        // The commit inspector belongs to Repo View; another view closes it.
        self.history.inspector = None;
        self.history.inspector_seq += 1;
        self.remember_view_state();
        let path = self
            .shown_path()
            .map(str::to_string)
            .or_else(|| self.selected_path().map(str::to_string))
            .or_else(|| self.views.memory().last_path.clone());
        let line = self.current_cursor_line().1.unwrap_or(1);
        self.views.set_active(view);
        self.restore_view_state();
        match view {
            WorkspaceView::Repo => {
                // Repo View shows one text and never a diff. The file is opened when the
                // repository listing is there, so the first switch does not need it yet.
                self.main_view_mode = MainViewMode::Source;
                self.nav_scope = NavScope::AllFiles;
                self.pending_repo_handoff = path.map(|path| (path, line));
                // The held listing belongs to the working tree's target: another view keeps
                // Repo View's own ref in its memory, and a listing of that ref is not this.
                self.ensure_repo_files(effects);
                if self.repo_files_loaded {
                    self.resolve_repo_handoff(effects);
                }
                self.rebuild_nav_rows();
            }
            WorkspaceView::Review => {
                self.pending_repo_handoff = None;
                self.nav_scope = NavScope::Changed;
                let changed = |path: &str| self.entries.iter().any(|entry| entry.stat.path == path);
                // The file Repo View showed when the review changes it, at the line the
                // reviewer read there; otherwise the last changed file Review View showed,
                // at its own remembered line.
                let target = path
                    .filter(|path| changed(path))
                    .map(|path| (path, line))
                    .or_else(|| {
                        let memory = self.views.memory();
                        memory
                            .last_path
                            .clone()
                            .filter(|path| changed(path))
                            .map(|path| (path, memory.last_line.max(1)))
                    });
                match target {
                    Some((path, line)) => {
                        navigate(
                            self,
                            path,
                            (line, DiffSide::New),
                            None,
                            false,
                            true,
                            effects,
                        );
                        self.pending_jump_nearest = true;
                    }
                    None => {
                        self.status_message = Some(
                            glintdiff_core::workspace_view::NO_CHANGED_FILE_MESSAGE.to_string(),
                        );
                    }
                }
                self.rebuild_nav_rows();
            }
        }
    }

    /// Whether Repo View is reading a ref that is not the checked-out working tree. The one
    /// answer both the keys and the assistant drafts use to refuse a write.
    pub fn is_read_only_browse(&self) -> bool {
        self.view() == WorkspaceView::Repo
            && glintdiff_core::refs::is_read_only_browse(self.browse_ref())
    }

    /// Whether the `Branches` navigator is the one shown.
    pub fn branches_shown(&self) -> bool {
        self.view() == WorkspaceView::Repo && self.history.sub_view == NavSubView::Branches
    }

    /// The ref Repo View browses, when it is not the working tree.
    pub fn browse_ref(&self) -> Option<&glintdiff_core::refs::BrowseRef> {
        self.views.memory().browse_ref.as_ref()
    }

    /// The target Repo View's tree, Source view, symbols, previews and blame read: the
    /// reviewed target, or the branch, tag or commit being browsed.
    pub fn repo_target(&self) -> DiffTarget {
        if self.view() != WorkspaceView::Repo {
            return self.target.clone();
        }
        match self.browse_ref() {
            Some(browse) => browse.target(),
            None => self.target.clone(),
        }
    }

    /// The base a comparison can resolve: the ref of a checked-out review, else the commit the
    /// app's cascade landed on (a pull request's display base branch may not exist here).
    pub fn review_base(&self) -> String {
        if self.target.is_checked_out() {
            self.context.base_ref.clone()
        } else {
            self.context
                .base_oid
                .clone()
                .unwrap_or_else(|| self.context.base_ref.clone())
        }
    }

    /// Asks for the repository listing when the held one is of another target. A request
    /// already on its way for that target is left alone.
    fn ensure_repo_files(&mut self, effects: &mut Vec<Effect>) {
        let target = self.repo_target();
        if self.repo_files_loaded && self.repo_files_target.as_ref() == Some(&target) {
            return;
        }
        if self.repo_files_pending_target.as_ref() == Some(&target) {
            return;
        }
        self.request_repo_files(effects);
    }

    /// Asks for the repository listing again, whatever is on its way. A browse change makes
    /// the held listing, and any answer to it, belong to another target.
    fn request_repo_files(&mut self, effects: &mut Vec<Effect>) {
        self.repo_files_seq += 1;
        self.repo_files_loaded = false;
        self.repo_files_target = None;
        let target = self.repo_target();
        self.repo_files_pending_target = Some(target.clone());
        effects.push(Effect::RequestRepoFiles {
            seq: self.repo_files_seq,
            target,
        });
    }

    /// Browses `browse` in Repo View, or returns to the working tree with `None`: the tree,
    /// Source view, symbols, previews and blame read that revision, and everything that would
    /// write into the working tree is refused. The file the reader was in is kept when it
    /// exists there; another file is opened when it does not.
    pub fn set_browse_ref(
        &mut self,
        browse: Option<glintdiff_core::refs::BrowseRef>,
        effects: &mut Vec<Effect>,
    ) {
        // Code Mode works on the working tree only: its agent is stopped before anything of
        // the ref is asked for, and going back does not start it again.
        if browse.is_some() {
            crate::code_mode_view::leave(self, effects);
        }
        // The file the reader asked for last, also while it is still on its way.
        let keep = self
            .shown_path()
            .map(str::to_string)
            .or_else(|| self.focused_path.clone());
        let browsing = browse.is_some();
        self.views.memory_mut().browse_ref = browse;
        // Nothing in the pane belongs to the revision any more.
        self.source_view = None;
        self.source_syntax.clear();
        self.source_rev = None;
        self.source_rev_pending = None;
        self.source_gutter = None;
        self.blame.ready();
        self.file_dossier.requested = None;
        self.file_dossier.dossier = None;
        self.file_info.clear();
        self.repo_files.clear();
        // The classified listing belongs to the tree the app just left, and the filters are
        // applied to it: a stale one would show the working tree's files while browsing.
        self.repo_file_info.clear();
        self.repo_files_loaded = false;
        self.repo_files_truncated = false;
        self.pending_jump = None;
        self.pending_comment = None;
        self.pending_thread = None;
        // Whatever was asked of the tree that is being left is dropped: its answer would be
        // another target's file, symbols, definition or dossier.
        self.file_seq += 1;
        self.loading_file = false;
        self.nav_seq += 1;
        self.file_dossier.seq += 1;
        self.pending_repo_handoff = keep.map(|path| (path, 1));
        if browsing {
            self.history.sub_view = NavSubView::Files;
            self.main_view_mode = MainViewMode::Source;
            self.focus = FocusPane::Files;
            self.nav_scope = NavScope::AllFiles;
        }
        self.rebuild_nav_rows();
        if self.view() == WorkspaceView::Repo {
            // Always asked again: an answer for the tree that was shown may be on its way.
            self.request_repo_files(effects);
        }
    }

    /// Opens the file a switch from Review View left to hand over, once the repository listing
    /// is there. A path the listing does not hold (a file beyond the cap, or one deleted in the
    /// review) leaves Repo View with no file and says why.
    fn resolve_repo_handoff(&mut self, effects: &mut Vec<Effect>) {
        if self.view() != WorkspaceView::Repo {
            return;
        }
        let Some((path, line)) = self.pending_repo_handoff.take() else {
            return;
        };
        let in_tree = self.repo_files.iter().any(|listed| listed == &path);
        if !in_tree {
            if self
                .entries
                .iter()
                .any(|entry| entry.stat.path == path && entry.stat.is_submodule())
            {
                self.status_message = Some(format!(
                    "{} is a submodule pointer: Repo View has no file to show.",
                    path
                ));
            } else if self.repo_files_truncated {
                self.status_message = Some(format!(
                    "{path} is past the first {} files Repo View lists.",
                    glintdiff_core::git::MAX_REPO_FILES
                ));
            }
            self.diff_rows.clear();
            self.source_view = None;
            self.source_syntax.clear();
            self.blame.ready();
            self.loading_file = false;
            return;
        }
        // The folders above the file are opened so its row is not hidden in a collapsed one.
        self.open_parents_of(&path);
        self.focused_path = Some(path.clone());
        self.file_seq += 1;
        self.loading_file = true;
        self.pending_jump = Some((path.clone(), line, DiffSide::New, None));
        effects.push(self.load_source_effect(path));
    }

    /// Whether code navigation has a document to read: the diff of the focused file, or the
    /// source in Repo View.
    pub fn has_nav_target(&self) -> bool {
        match self.view() {
            WorkspaceView::Repo => self.source_view.is_some(),
            WorkspaceView::Review => self.focused.is_some(),
        }
    }

    /// Opens every folder above `path` in the navigator's tree.
    fn open_parents_of(&mut self, path: &str) {
        let mut parent = std::path::Path::new(path)
            .parent()
            .map(std::path::Path::to_path_buf);
        while let Some(dir) = parent {
            let dir = dir.to_string_lossy().replace('\\', "/");
            self.collapsed_dirs.remove(&dir);
            parent = std::path::Path::new(&dir)
                .parent()
                .map(std::path::Path::to_path_buf);
        }
    }

    /// The document code navigation works on: the focused diff, or the source file in Repo
    /// View.
    pub fn nav_target(&self) -> Option<NavTarget> {
        match self.view() {
            WorkspaceView::Repo => self
                .source_view
                .clone()
                .map(|view| NavTarget::Source(Box::new(view))),
            WorkspaceView::Review => self
                .focused
                .clone()
                .map(|view| NavTarget::Focused(Box::new(view))),
        }
    }

    /// Rebuilds the visible `nav_rows` from `entries`, `nav_mode`, `nav_filter`, and collapsed
    /// state.
    pub fn rebuild_nav_rows(&mut self) {
        self.refresh_repo_files_shown();
        let prev_selected_path = self.selected_path().map(ToString::to_string);
        let prev_selected_dir = match self.nav_rows.get(self.nav_cursor) {
            Some(NavRow::DirHeader { dir_path, .. }) => Some(dir_path.clone()),
            _ => None,
        };

        let mut rows = Vec::new();
        if self.nav_scope == NavScope::AllFiles {
            // A slice, not a copy: a rebuild of the navigator does not clone the listing.
            let listed: &[String] = if self.view() == WorkspaceView::Repo {
                &self.repo_files_shown
            } else {
                &self.repo_files
            };
            let tree = (self.view() == WorkspaceView::Repo)
                .then(|| glintdiff_core::workspace_view::RepoTree::build(listed, &self.entries));
            let path_refs: Vec<&str> = match &tree {
                Some(tree) => tree.paths.iter().map(String::as_str).collect(),
                None => listed.iter().map(String::as_str).collect(),
            };
            let changed_map: std::collections::HashMap<&str, usize> = self
                .entries
                .iter()
                .enumerate()
                .map(|(i, e)| (e.stat.path.as_str(), i))
                .collect();
            let changed_set: HashSet<&str> = changed_map.keys().copied().collect();
            for tr in flatten_directory_tree(&path_refs, &self.collapsed_dirs, &changed_set, true) {
                match tr {
                    FlatTreeRow::Dir {
                        dir_path,
                        display_name,
                        depth,
                        is_collapsed,
                        has_changes,
                        file_count,
                        parent_dir,
                    } => rows.push(NavRow::DirHeader {
                        dir_path,
                        label: format!("{display_name}/"),
                        depth,
                        collapsed: is_collapsed,
                        has_changes,
                        file_count,
                        parent_dir,
                    }),
                    FlatTreeRow::File {
                        path,
                        name,
                        depth,
                        parent_dir,
                        ..
                    } => {
                        let entry_idx = changed_map.get(path.as_str()).copied();
                        let badge = match &tree {
                            Some(tree) => tree.badge(&path),
                            None => entry_idx.map(|index| {
                                glintdiff_core::workspace_view::TreeBadge::of_review(
                                    &self.entries[index].stat,
                                )
                            }),
                        };
                        rows.push(NavRow::RepoFile {
                            path,
                            name,
                            entry_idx,
                            depth,
                            parent_dir,
                            badge,
                        });
                    }
                }
            }
        } else {
            let filtered_indices: Vec<usize> = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| match self.nav_filter {
                    NavFilter::All => true,
                    NavFilter::UnreviewedOnly => !e.is_read(),
                    NavFilter::FlaggedOrStaleOnly => e.needs_attention(),
                })
                .map(|(i, _)| i)
                .collect();

            match self.nav_mode {
                NavViewMode::TriageGroups => {
                    for bucket in TriageBucket::ALL {
                        let mut group: Vec<usize> = filtered_indices
                            .iter()
                            .copied()
                            .filter(|&i| self.entries[i].effective_bucket == bucket)
                            .collect();
                        if group.is_empty() {
                            continue;
                        }
                        group.sort_by(|&a, &b| {
                            self.entries[a].stat.path.cmp(&self.entries[b].stat.path)
                        });
                        let collapsed = self.collapsed_buckets.contains(&bucket);
                        rows.push(NavRow::GroupHeader {
                            bucket,
                            count: group.len(),
                            collapsed,
                        });
                        if !collapsed {
                            for idx in group {
                                rows.push(NavRow::File {
                                    entry_idx: idx,
                                    depth: 1,
                                });
                            }
                        }
                    }
                }
                NavViewMode::DirectoryTree => {
                    let path_refs: Vec<&str> = filtered_indices
                        .iter()
                        .map(|&i| self.entries[i].stat.path.as_str())
                        .collect();
                    let changed_set: HashSet<&str> = path_refs.iter().copied().collect();
                    for tr in
                        flatten_directory_tree(&path_refs, &self.collapsed_dirs, &changed_set, true)
                    {
                        match tr {
                            FlatTreeRow::Dir {
                                dir_path,
                                display_name,
                                depth,
                                is_collapsed,
                                has_changes,
                                file_count,
                                parent_dir,
                            } => rows.push(NavRow::DirHeader {
                                dir_path,
                                label: format!("{display_name}/"),
                                depth,
                                collapsed: is_collapsed,
                                has_changes,
                                file_count,
                                parent_dir,
                            }),
                            FlatTreeRow::File {
                                path,
                                name,
                                file_index,
                                depth,
                                parent_dir,
                            } => {
                                let entry_idx = filtered_indices.get(file_index).copied();
                                let badge = entry_idx.map(|index| {
                                    glintdiff_core::workspace_view::TreeBadge::of(
                                        &self.entries[index].stat,
                                    )
                                });
                                rows.push(NavRow::RepoFile {
                                    path,
                                    name,
                                    entry_idx,
                                    depth,
                                    parent_dir,
                                    badge,
                                });
                            }
                        }
                    }
                }
                NavViewMode::FlatChurn => {
                    // The order by size of change is settled once, when every row has line
                    // counts. Until then the rows are in path order, so that none moves when
                    // the list is rebuilt while stats are still arriving.
                    let known = self.stats.counts_settled(&self.entries);
                    let churn = |idx: usize| {
                        let stat = &self.entries[idx].stat;
                        if known {
                            stat.additions + stat.deletions
                        } else {
                            0
                        }
                    };
                    let mut sorted = filtered_indices;
                    sorted.sort_by(|&a, &b| {
                        let (ca, cb) = (churn(a), churn(b));
                        cb.cmp(&ca)
                            .then_with(|| self.entries[a].stat.path.cmp(&self.entries[b].stat.path))
                    });
                    for idx in sorted {
                        rows.push(NavRow::File {
                            entry_idx: idx,
                            depth: 0,
                        });
                    }
                }
                NavViewMode::FlatPath => {
                    let mut sorted = filtered_indices;
                    sorted.sort_by(|&a, &b| {
                        self.entries[a].stat.path.cmp(&self.entries[b].stat.path)
                    });
                    for idx in sorted {
                        rows.push(NavRow::File {
                            entry_idx: idx,
                            depth: 0,
                        });
                    }
                }
                NavViewMode::FlatUnreviewed => {
                    let mut sorted = filtered_indices;
                    sorted.sort_by(|&a, &b| {
                        let rank = |e: &ReviewedFileEntry| match e.status {
                            _ if e.is_read() => 4,
                            DerivedStatus::Stale => 0,
                            DerivedStatus::Flagged => 1,
                            DerivedStatus::Question => 2,
                            DerivedStatus::Unreviewed => 3,
                            DerivedStatus::Reviewed => 4,
                        };
                        rank(&self.entries[a])
                            .cmp(&rank(&self.entries[b]))
                            .then_with(|| self.entries[a].stat.path.cmp(&self.entries[b].stat.path))
                    });
                    for idx in sorted {
                        rows.push(NavRow::File {
                            entry_idx: idx,
                            depth: 0,
                        });
                    }
                }
            }
        }

        self.nav_rows = rows;
        if let Some(prev) = prev_selected_path
            && let Some(pos) = self.nav_rows.iter().position(|r| match r {
                NavRow::File { entry_idx, .. } => self.entries[*entry_idx].stat.path == prev,
                NavRow::RepoFile { path, .. } => *path == prev,
                _ => false,
            })
        {
            self.nav_cursor = pos;
        } else if let Some(prev_dir) = prev_selected_dir
            && let Some(pos) = self.nav_rows.iter().position(|r| match r {
                NavRow::DirHeader { dir_path, .. } => *dir_path == prev_dir,
                _ => false,
            })
        {
            self.nav_cursor = pos;
        } else if self.nav_cursor >= self.nav_rows.len() {
            self.nav_cursor = self.nav_rows.len().saturating_sub(1);
        }
    }

    /// Returns the repo-relative path of the currently highlighted file row, if any.
    pub fn selected_path(&self) -> Option<&str> {
        match self.nav_rows.get(self.nav_cursor) {
            Some(NavRow::File { entry_idx, .. }) => {
                self.entries.get(*entry_idx).map(|e| e.stat.path.as_str())
            }
            Some(NavRow::RepoFile { path, .. }) => Some(path.as_str()),
            _ => None,
        }
    }

    /// Returns the currently highlighted `ReviewedFileEntry` in the navigator, if any.
    pub fn selected_entry(&self) -> Option<&ReviewedFileEntry> {
        match self.nav_rows.get(self.nav_cursor) {
            Some(NavRow::File { entry_idx, .. }) => self.entries.get(*entry_idx),
            Some(NavRow::RepoFile {
                entry_idx: Some(idx),
                ..
            }) => self.entries.get(*idx),
            _ => None,
        }
    }

    /// The request for the diff of the row `stat`. This and [`Self::load_source_effect`] are
    /// the only places that say whether a file is read past the load limit: only one the
    /// reviewer asked for whole, whatever the load is for.
    pub fn load_file_effect(&self, stat: FileChangeStat) -> Effect {
        Effect::RequestLoadFile {
            allow_large: self.whole_files.allows(&stat.path),
            stat,
        }
    }

    /// Why no new comment can be written on `path` (`None`: on the branch), if it cannot.
    pub fn new_comment_refusal(&self, path: Option<&str>) -> Option<String> {
        comment_location::new_comment_refusal(
            path,
            |p| self.entries.iter().any(|e| e.stat.path == p),
            |p| self.shows_diff_of(p),
        )
    }

    /// The version of the file the pane holds, as it was loaded last: `None` for another
    /// commit's version, and while another ref or set of changes is shown than it was read for.
    pub fn shown_version(&self) -> Option<ShownFile> {
        let (view, target) = self.shown_as.as_ref()?;
        if self.source_rev.is_some() || *target != self.repo_target() {
            return None;
        }
        match view {
            MainViewMode::Diff => self.focused.as_ref().and_then(ShownFile::of_diff),
            MainViewMode::Source => self.source_view.as_ref().and_then(ShownFile::of_source),
        }
    }

    /// The version to send with a load of the file at `path`, so that the text in the pane does
    /// not change under the reader.
    pub fn version_to_keep(&self, path: &str) -> Option<ShownFile> {
        let other_commit = matches!(&self.source_rev_pending, Some((_, Some(_))));
        self.reading
            .hold(path, self.shown_version().filter(|_| !other_commit))
    }

    /// What the banner says when the agent changed the file in the pane.
    pub fn changed_file_notice(&self) -> Option<String> {
        self.reading.notice(self.shown_path()?)
    }

    /// Takes note of what a load of the file at `path` said about its version.
    fn file_version_loaded(&mut self, path: &str, behind: bool) {
        let agent = crate::code_mode_view::agent_at_work(self);
        self.reading
            .loaded(self.file_seq, path, behind, agent, &self.code_assistant);
        self.dirty_banner |= behind;
    }

    /// The row of the file at `path`, when the review changes it and its files are what is
    /// browsed: what its Source view is compared by.
    pub fn changed_row(&self, path: &str) -> Option<FileChangeStat> {
        let row = self.entries.iter().find(|entry| entry.stat.path == path);
        row.filter(|_| !self.is_read_only_browse())
            .map(|entry| entry.stat.clone())
    }

    /// The change of the file in the pane, of the version on screen: what a mark of it is
    /// stored for. `None` when what is shown is no change of the review.
    pub fn shown_change(&self) -> Option<ShownChange<'_>> {
        match self.main_view_mode {
            MainViewMode::Diff => self.focused.as_ref().map(FocusedFileView::change),
            MainViewMode::Source => self.source_view.as_ref()?.change(),
        }
    }

    /// The request for the Source view of the file at `path`.
    pub fn load_source_effect(&mut self, path: String) -> Effect {
        self.source_rev_pending = Some((path.clone(), None));
        Effect::RequestLoadSource {
            allow_large: self.whole_files.allows(&path),
            path,
            rev: None,
        }
    }

    /// The request for the source of `path` as it is at `rev`, for a blame peeled back to a
    /// parent commit.
    pub fn load_source_at_rev_effect(&mut self, path: String, rev: String) -> Effect {
        self.source_rev_pending = Some((path.clone(), Some(rev.clone())));
        Effect::RequestLoadSource {
            allow_large: self.whole_files.allows(&path),
            path,
            rev: Some(rev),
        }
    }

    /// Synchronously loads a read-only source file (used by headless tests & `snap_tui`).
    pub fn load_source_sync(
        &mut self,
        ws: &ReviewWorkspace,
        path: &str,
        allow_large: bool,
    ) -> glintdiff_core::error::Result<()> {
        self.source_rev = None;
        self.source_rev_pending = None;
        let mut sv = match self.repo_target() {
            DiffTarget::SingleCommit { rev } => {
                ws.load_source_file_at_rev(path, &rev, allow_large)?
            }
            _ => ws.load_source_file(path, allow_large)?,
        };
        let syntax = if sv.blob.is_binary || sv.blob.truncated {
            Vec::new()
        } else {
            tokenize_lines(&sv.path, &sv.blob.text)
        };
        let gutter = self.changed_row(path).and_then(|stat| {
            ws.compare_source(&mut sv, &stat, &self.diff_opts, allow_large)
                .ok()
        });
        self.apply_loaded_source(sv, syntax);
        self.source_gutter = gutter;
        self.rebuild_overview_rail();
        crate::blame_view::load_sync(self, ws);
        Ok(())
    }

    /// Applies freshly loaded read-only source file data into the main viewer pane.
    pub fn apply_loaded_source(&mut self, source: SourceFileView, syntax: Vec<Vec<SyntaxSpan>>) {
        // Find's matches are lines of the file that was in the pane: another file closes the
        // bar rather than let `Enter` walk lines that no longer mean what they did.
        let find_is_of_another_file = self
            .source_view
            .as_ref()
            .is_some_and(|old| old.path != source.path);
        if self.find.is_some() && find_is_of_another_file {
            self.find = None;
            if self.overlay == Overlay::FindInFile {
                self.overlay = Overlay::None;
            }
        }
        self.source_gutter = None;
        self.blame.ready();
        if self.file_dossier.path.as_deref() != Some(source.path.as_str()) {
            self.file_dossier.dossier = None;
            self.file_dossier.path = None;
        }
        // The Source view of the file it shows, read again (a reload): the reader's row
        // stays. Another file, or the source of the file whose diff was shown, starts at its
        // top.
        let read_again = self.main_view_mode == MainViewMode::Source
            && self
                .source_view
                .as_ref()
                .is_some_and(|shown| shown.path == source.path);
        let preview_kept = self.preview.active && read_again;
        self.focused_path = Some(source.path.clone());
        self.main_view_mode = MainViewMode::Source;
        self.source_syntax = syntax;
        self.loading_file = false;
        if !read_again {
            self.diff_cursor = 0;
            self.diff_scroll = 0;
        }
        self.diff_rows = if source.blob.is_binary {
            vec![DiffVisualRow::Notice {
                text: format!("Binary file ({} bytes)", source.blob.size),
            }]
        } else if source.blob.truncated {
            vec![DiffVisualRow::Notice {
                text: format!(
                    "Large file not loaded (> 2 MiB: {} bytes). Press L to load anyway.",
                    source.blob.size
                ),
            }]
        } else {
            source
                .blob
                .text
                .lines()
                .enumerate()
                .map(|(i, line)| DiffVisualRow::SourceLine {
                    line_no: (i + 1) as u32,
                    content: line.to_string(),
                })
                .collect()
        };
        let is_binary = source.blob.is_binary;
        self.source_view = Some(source);
        self.shown_as = Some((MainViewMode::Source, self.repo_target()));
        crate::history_view::rebuild_file_info(self);
        if is_binary {
            self.diff_rows.extend(crate::preview::notice_rows(self));
        }
        self.clamp_diff_cursor();
        self.rebuild_overview_rail();
        self.sync_symbol_list();
        crate::preview::on_file_loaded(self, preview_kept);
    }

    /// Returns full-file AST symbols when viewing a read-only source file.
    pub fn source_symbols(&self) -> &[AstSymbol] {
        self.source_view
            .as_ref()
            .map(|s| s.symbols.as_slice())
            .unwrap_or(&[])
    }

    /// Applies freshly loaded file data, preserving scroll position when `preserve_scroll` is true.
    pub fn apply_loaded_file(
        &mut self,
        focused: FocusedFileView,
        old_syntax: Vec<Vec<SyntaxSpan>>,
        new_syntax: Vec<Vec<SyntaxSpan>>,
        preserve_scroll: bool,
    ) {
        self.source_rev = None;
        self.source_rev_pending = None;
        self.blame.ready();
        self.blame.seq += 1;
        self.blame.loading = false;
        let preview_kept = self.preview.active && self.shows_diff_of(&focused.stat.path);
        self.focused_path = Some(focused.stat.path.clone());
        self.focused = Some(focused);
        self.shown_as = Some((MainViewMode::Diff, self.target.clone()));
        self.source_gutter = None;
        self.old_syntax = old_syntax;
        self.new_syntax = new_syntax;
        self.main_view_mode = MainViewMode::Diff;
        self.loading_file = false;
        if preserve_scroll {
            // The rows the pane shows are of this file still: the reader stays on the row
            // they were on, also when comments or replies above it came or went.
            self.rebuild_diff_rows_keeping_place();
        } else {
            self.rebuild_diff_rows();
            self.diff_cursor = 0;
            self.diff_scroll = 0;
        }
        self.sync_symbol_list();
        crate::preview::on_file_loaded(self, preview_kept);
    }

    /// The path of the file whose rows the main pane shows. The selection moves at once and
    /// the pane follows when the worker has answered, so this is not always the selected path.
    pub fn shown_path(&self) -> Option<&str> {
        match self.main_view_mode {
            MainViewMode::Diff => self.focused.as_ref().map(|f| f.stat.path.as_str()),
            MainViewMode::Source => self.source_view.as_ref().map(|s| s.path.as_str()),
        }
    }

    /// Whether the main pane shows the diff of the file at `path`: a diff loaded for it is the
    /// same rows read again, and the reader's row holds. Anything else in the pane (another
    /// file, the Source view of this one) has other rows, and a diff loaded over it starts at
    /// its top.
    pub fn shows_diff_of(&self, path: &str) -> bool {
        self.main_view_mode == MainViewMode::Diff
            && self.focused.as_ref().is_some_and(|f| f.stat.path == path)
    }

    /// Whether the main pane shows a submodule pointer: a row with no file behind it, so
    /// there is no source to switch to, nothing to open in an editor and no line to anchor to.
    pub fn shows_submodule_pointer(&self) -> bool {
        self.main_view_mode == MainViewMode::Diff
            && self.focused.as_ref().is_some_and(|f| f.stat.is_submodule())
    }

    /// Whether the path of the row in the main pane is a submodule now: a pointer row, or the
    /// row of a file a submodule has replaced. What is on disk there is the submodule's
    /// directory, so there is nothing to open in an editor.
    pub fn shows_submodule_path(&self) -> bool {
        self.main_view_mode == MainViewMode::Diff
            && self
                .focused
                .as_ref()
                .is_some_and(|f| f.stat.is_submodule() || f.stat.is_submodule_now())
    }

    /// Rebuilds the flattened `diff_rows` (including inline comments anchored beneath their
    /// corresponding lines/hunks) for the current layout width.
    pub fn rebuild_diff_rows(&mut self) {
        self.refresh_comment_bodies();
        let Some(focused) = &self.focused else {
            self.diff_rows.clear();
            self.rebuild_overview_rail();
            return;
        };

        // A submodule pointer change comes first, whatever the file half of the row is: what
        // moved, with both commit ids in full.
        let mut rows = submodule_rows(&focused.stat);
        if focused.diff.is_binary {
            rows.push(DiffVisualRow::Notice {
                text: format!(
                    "Binary file ({} -> {} bytes)",
                    focused.blobs.old_size, focused.blobs.new_size
                ),
            });
            rows.extend(crate::preview::notice_rows(self));
        } else if focused.diff.truncated {
            rows.push(DiffVisualRow::Notice {
                text: format!(
                    "Large file not loaded (> 2 MiB: {} / {} bytes). Press 'L' to load anyway.",
                    focused.blobs.old_size, focused.blobs.new_size
                ),
            });
        }

        // A binary file, a file over the size cap and a row that is a pointer only end
        // there, with every comment of the row, whatever it is anchored to: there is no
        // line to show one under.
        // The pull request's threads on this file, each where it goes: under its line, or at
        // the top of the file (on the file as a whole, or with the reason it has no line).
        let placed = review_threads::placed_in_file(
            self.pr_threads(),
            &focused.comments,
            &self.comment_labels,
            &focused.stat.path,
            &focused.diff,
        );
        let on_line = |side: DiffSide, line: Option<u32>| {
            placed.iter().copied().filter(move |p| {
                line.is_some()
                    && p.place
                        == ThreadPlace::Line {
                            side,
                            line: line.unwrap_or_default(),
                        }
            })
        };

        if focused.has_no_lines() {
            for c in &focused.comments {
                self.push_comment_rows(&mut rows, c);
            }
            for p in &placed {
                self.push_thread_rows(&mut rows, *p);
            }
            self.diff_rows = rows;
            self.clamp_diff_cursor();
            self.rebuild_overview_rail();
            return;
        }

        // File-level comments appear at the top of the diff pane.
        for c in focused
            .comments
            .iter()
            .filter(|c| c.anchor_kind == AnchorKind::File)
        {
            self.push_comment_rows(&mut rows, c);
        }
        for p in placed
            .iter()
            .filter(|p| !matches!(p.place, ThreadPlace::Line { .. }))
        {
            self.push_thread_rows(&mut rows, *p);
        }

        if focused.diff.hunks.is_empty() {
            rows.push(DiffVisualRow::Notice {
                text: if self.diff_opts.ignore_whitespace {
                    "No non-whitespace changes in this file.".to_string()
                } else {
                    "No textual diff hunks (metadata or rename-only change).".to_string()
                },
            });
            self.diff_rows = rows;
            self.clamp_diff_cursor();
            self.rebuild_overview_rail();
            return;
        }

        let side_by_side = self.diff_layout.effective_side_by_side_with_min(
            self.last_diff_width,
            self.config.diff.side_by_side_min_cols,
        );

        for (h_idx, hunk) in focused.diff.hunks.iter().enumerate() {
            if hunk.hidden_before > 0 {
                rows.push(DiffVisualRow::ExpandGap {
                    gap_index: h_idx,
                    hidden_lines: hunk.hidden_before,
                });
            }
            let status = focused
                .hunk_statuses
                .get(h_idx)
                .copied()
                .unwrap_or(DerivedStatus::Unreviewed);
            rows.push(DiffVisualRow::HunkHeader {
                hunk_index: h_idx,
                header: hunk.header.clone(),
                status,
            });

            // Hunk-anchored comments
            for c in focused.comments.iter().filter(|c| {
                c.anchor_kind == AnchorKind::Hunk
                    && c.hunk_hash.as_deref() == Some(hunk.hunk_hash.as_str())
            }) {
                self.push_comment_rows(&mut rows, c);
            }

            if side_by_side {
                for sbs in &hunk.side_by_side {
                    rows.push(DiffVisualRow::SplitRow {
                        hunk_index: h_idx,
                        row: sbs.clone(),
                    });
                    // Attach line/range comments anchored to left or right line number.
                    for c in &focused.comments {
                        if matches!(c.anchor_kind, AnchorKind::Line | AnchorKind::Range) {
                            let matches_right = c.side == DiffSide::New
                                && sbs
                                    .right
                                    .as_ref()
                                    .and_then(|l| l.new_line)
                                    .is_some_and(|ln| Some(ln) == c.start_line);
                            let matches_left = c.side == DiffSide::Old
                                && sbs
                                    .left
                                    .as_ref()
                                    .and_then(|l| l.old_line)
                                    .is_some_and(|ln| Some(ln) == c.start_line);
                            if matches_right || matches_left {
                                self.push_comment_rows(&mut rows, c);
                            }
                        }
                    }
                    let left = sbs.left.as_ref().and_then(|l| l.old_line);
                    let right = sbs.right.as_ref().and_then(|l| l.new_line);
                    for p in on_line(DiffSide::Old, left).chain(on_line(DiffSide::New, right)) {
                        self.push_thread_rows(&mut rows, p);
                    }
                }
            } else {
                for line in &hunk.lines {
                    rows.push(DiffVisualRow::UnifiedLine {
                        hunk_index: h_idx,
                        line: line.clone(),
                    });
                    for c in &focused.comments {
                        if matches!(c.anchor_kind, AnchorKind::Line | AnchorKind::Range) {
                            let matched = match c.side {
                                DiffSide::New => {
                                    line.new_line == c.start_line && c.start_line.is_some()
                                }
                                DiffSide::Old => {
                                    line.old_line == c.start_line && c.start_line.is_some()
                                }
                            };
                            if matched {
                                self.push_comment_rows(&mut rows, c);
                            }
                        }
                    }
                    for p in on_line(DiffSide::Old, line.old_line)
                        .chain(on_line(DiffSide::New, line.new_line))
                    {
                        self.push_thread_rows(&mut rows, p);
                    }
                }
            }
        }

        if focused.diff.hidden_after > 0 {
            rows.push(DiffVisualRow::ExpandGap {
                gap_index: focused.diff.hunks.len(),
                hidden_lines: focused.diff.hidden_after,
            });
        }

        self.diff_rows = rows;
        self.clamp_diff_cursor();
        self.rebuild_overview_rail();
    }

    /// Recomputes [`Self::overview_marks`] from the current main-pane rows, review statuses,
    /// comments, GitHub threads, and (while the find bar is open in Source view) in-file find
    /// matches.
    pub fn rebuild_overview_rail(&mut self) {
        let mut builder = OverviewMarksBuilder::with_capacity(self.diff_rows.len(), false);
        match self.main_view_mode {
            MainViewMode::Diff => {
                let hunk_statuses = self
                    .focused
                    .as_ref()
                    .map(|f| f.hunk_statuses.as_slice())
                    .unwrap_or(&[]);
                let threads = self.pr_threads();
                for row in &self.diff_rows {
                    match row {
                        DiffVisualRow::UnifiedLine { hunk_index, line } => {
                            let reviewed = hunk_statuses
                                .get(*hunk_index)
                                .is_some_and(|s| *s == DerivedStatus::Reviewed);
                            let change = match line.kind {
                                DiffLineKind::Added => Some((HunkMarkKind::Added, reviewed)),
                                DiffLineKind::Deleted => Some((HunkMarkKind::Deleted, reviewed)),
                                DiffLineKind::Context => None,
                            };
                            let line_no = line.new_line.or(line.old_line);
                            builder.push_row(1, change, line_no);
                        }
                        DiffVisualRow::SplitRow { hunk_index, row } => {
                            let reviewed = hunk_statuses
                                .get(*hunk_index)
                                .is_some_and(|s| *s == DerivedStatus::Reviewed);
                            let left_del = row
                                .left
                                .as_ref()
                                .is_some_and(|l| l.kind == DiffLineKind::Deleted);
                            let right_add = row
                                .right
                                .as_ref()
                                .is_some_and(|l| l.kind == DiffLineKind::Added);
                            let change = match (left_del, right_add) {
                                (true, true) => Some((HunkMarkKind::Changed, reviewed)),
                                (true, false) => Some((HunkMarkKind::Deleted, reviewed)),
                                (false, true) => Some((HunkMarkKind::Added, reviewed)),
                                (false, false) => None,
                            };
                            let line_no = row
                                .right
                                .as_ref()
                                .and_then(|l| l.new_line)
                                .or_else(|| row.left.as_ref().and_then(|l| l.old_line));
                            builder.push_row(1, change, line_no);
                        }
                        DiffVisualRow::InlineComment { comment } => {
                            let idx = builder.push_row(1, None, comment.start_line);
                            builder.push_tick(idx, TickKind::Comment, comment.start_line);
                        }
                        DiffVisualRow::ThreadHeading { thread, .. } => {
                            let line_no = threads
                                .get(*thread)
                                .and_then(|t| t.line.or(t.original_line));
                            let idx = builder.push_row(1, None, line_no);
                            builder.push_tick(idx, TickKind::GitHubThread, line_no);
                        }
                        _ => {
                            builder.push_row(1, None, None);
                        }
                    }
                }
            }
            MainViewMode::Source => {
                let find_open = self.overlay == Overlay::FindInFile;
                let find_lines: HashSet<u32> = if find_open {
                    self.find
                        .as_ref()
                        .map(|f| f.matches.iter().map(|m| m.line).collect())
                        .unwrap_or_default()
                } else {
                    HashSet::new()
                };
                let source_path = self.source_view.as_ref().map(|sv| sv.path.as_str());
                let line_count = self
                    .diff_rows
                    .iter()
                    .filter_map(|r| match r {
                        DiffVisualRow::SourceLine { line_no, .. } => Some(*line_no as usize),
                        _ => None,
                    })
                    .max()
                    .unwrap_or(0);
                // Only overlay the review's diff, comments, and PR threads when Source view shows
                // the review's head revision — never on a blame parent or browsed ref.
                let matches_review_head = self.source_rev.is_none() && !self.is_read_only_browse();
                let focused_match = if matches_review_head {
                    self.focused
                        .as_ref()
                        .filter(|f| source_path.is_some_and(|path| path == f.stat.path))
                } else {
                    None
                };
                let changes = if matches_review_head {
                    source_line_changes(
                        focused_match.map(|f| (&f.diff, f.hunk_statuses.as_slice())),
                        self.source_gutter.as_ref(),
                        line_count,
                    )
                } else {
                    Vec::new()
                };
                let mut comment_lines: HashSet<u32> = HashSet::new();
                if matches_review_head {
                    if let Some(sv) = &self.source_view {
                        for c in &sv.comments {
                            if c.side == DiffSide::New
                                && let Some(n) = c.start_line
                            {
                                comment_lines.insert(n);
                            }
                        }
                    }
                    if let Some(gutter) = &self.source_gutter {
                        for (i, line) in gutter.lines.iter().enumerate() {
                            if line.comments > 0 {
                                comment_lines.insert((i + 1) as u32);
                            }
                        }
                    }
                }
                let mut thread_lines: HashSet<u32> = HashSet::new();
                if let Some(focused) = focused_match {
                    let placed = review_threads::placed_in_file(
                        self.pr_threads(),
                        &focused.comments,
                        &self.comment_labels,
                        &focused.stat.path,
                        &focused.diff,
                    );
                    for p in placed {
                        if let ThreadPlace::Line {
                            side: DiffSide::New,
                            line,
                        } = p.place
                        {
                            thread_lines.insert(line);
                        }
                    }
                }
                for row in &self.diff_rows {
                    match row {
                        DiffVisualRow::SourceLine { line_no, .. } => {
                            let change = changes
                                .get(line_no.saturating_sub(1) as usize)
                                .copied()
                                .flatten();
                            let idx = builder.push_row(1, change, Some(*line_no));
                            if comment_lines.contains(line_no) {
                                builder.push_tick(idx, TickKind::Comment, Some(*line_no));
                            }
                            if thread_lines.contains(line_no) {
                                builder.push_tick(idx, TickKind::GitHubThread, Some(*line_no));
                            }
                            if find_lines.contains(line_no) {
                                builder.push_tick(idx, TickKind::FindMatch, Some(*line_no));
                            }
                        }
                        _ => {
                            builder.push_row(1, None, None);
                        }
                    }
                }
            }
        }

        self.overview_marks = builder.finish();
        self.overview_marks_rev = self.overview_marks_rev.wrapping_add(1);
    }

    /// Returns projected overview rail buckets for `height` terminal rows, cached across frames.
    pub fn overview_buckets(&self, height: usize) -> std::cell::Ref<'_, OverviewBuckets> {
        {
            let mut cache = self.overview_buckets_cache.borrow_mut();
            if cache.0 != self.overview_marks_rev || cache.1 != height {
                cache.2 = self.overview_marks.project(height);
                cache.0 = self.overview_marks_rev;
                cache.1 = height;
            }
        }
        std::cell::Ref::map(self.overview_buckets_cache.borrow(), |cache| &cache.2)
    }

    /// Jumps the main pane to the clicked overview rail cell and reports its marks on the status
    /// line.
    pub fn overview_rail_jump(&mut self, bucket_idx: usize, height: usize) {
        if self.diff_rows.is_empty() || height == 0 {
            return;
        }
        let (target_row, status) = {
            let buckets = self.overview_buckets(height);
            let row = buckets.jump_row(bucket_idx, &self.overview_marks);
            let status = buckets.get(bucket_idx).and_then(|b| b.terminal_status());
            (row, status)
        };
        let last = self.diff_rows.len().saturating_sub(1);
        self.diff_cursor = target_row.min(last);
        let viewport = self.diff_viewport.max(1);
        let max_scroll = self.diff_rows.len().saturating_sub(viewport);
        self.diff_scroll = self
            .diff_cursor
            .saturating_sub(viewport / 2)
            .min(max_scroll);
        self.overview_hover_status = None;
        if let Some(msg) = status {
            self.overview_hover_saved_status = None;
            self.status_message = Some(msg);
        } else if let Some(saved) = self.overview_hover_saved_status.take() {
            self.status_message = saved;
        }
    }

    /// Updates status-line feedback while the pointer moves over or leaves the overview rail,
    /// preserving any prior status or error message when hover ends.
    pub fn overview_rail_hover(&mut self, cell: Option<(usize, usize)>) {
        let restore_saved = |this: &mut Self| {
            if this.overview_hover_status.is_some() {
                if this.status_message == this.overview_hover_status {
                    this.status_message = this.overview_hover_saved_status.take().flatten();
                } else {
                    this.overview_hover_saved_status = None;
                }
                this.overview_hover_status = None;
            }
        };
        match cell {
            Some((bucket_idx, height)) => {
                self.overview_hover_cell = Some(bucket_idx);
                let status = self
                    .overview_buckets(height)
                    .get(bucket_idx)
                    .and_then(|b| b.terminal_status());
                if let Some(msg) = status {
                    if self.overview_hover_status.is_none()
                        || self.status_message != self.overview_hover_status
                    {
                        self.overview_hover_saved_status = Some(self.status_message.clone());
                    }
                    self.overview_hover_status = Some(msg.clone());
                    self.status_message = Some(msg);
                } else {
                    restore_saved(self);
                }
            }
            None => {
                self.overview_hover_cell = None;
                restore_saved(self);
            }
        }
    }

    /// Updates `last_diff_width` and rebuilds diff rows if responsive Side-by-Side/Unified mode flipped.
    pub fn sync_diff_width(&mut self, width: u16) {
        let min_cols = self.config.diff.side_by_side_min_cols;
        let was_sbs = self
            .diff_layout
            .effective_side_by_side_with_min(self.last_diff_width, min_cols);
        let now_sbs = self
            .diff_layout
            .effective_side_by_side_with_min(width, min_cols);
        // Comments and GitHub's threads are laid out to the width of the pane: another width
        // is other rows.
        let rewrap = width != self.last_diff_width
            && self.focused.as_ref().is_some_and(|f| {
                !f.comments.is_empty() || self.pr_threads().iter().any(|t| t.path == f.stat.path)
            });
        self.last_diff_width = width;
        // Only the diff has a layout to switch: the Source view's rows are not the diff's.
        if self.focused.is_none() || self.main_view_mode != MainViewMode::Diff {
            return;
        }
        if was_sbs != now_sbs {
            self.rebuild_diff_rows();
        } else if rewrap {
            self.rebuild_diff_rows_keeping_place();
        }
    }

    /// [`Self::rebuild_diff_rows`] for rows that differ only in how many lines the bodies of
    /// comments take (another width, a card folded or opened): the cursor stays on the row it
    /// is on, at the same height in the pane, whatever the comments above it now take. A row
    /// of a comment card stands for the card's heading, which keeps its height, so the rows
    /// above a card the cursor is in stay where they are when it folds.
    pub fn rebuild_diff_rows_keeping_place(&mut self) {
        let Some(at) = self.diff_rows.get(self.diff_cursor) else {
            self.rebuild_diff_rows();
            self.clamp_diff_cursor();
            return;
        };
        let on_comment = at.is_comment();
        // Which row of its kind the cursor is on: the n-th row that is no comment, or the
        // heading of the n-th card.
        let of_kind = |row: &DiffVisualRow| {
            if on_comment {
                row.is_card_heading()
            } else {
                !row.is_comment()
            }
        };
        let nth = self.diff_rows[..=self.diff_cursor]
            .iter()
            .filter(|row| of_kind(row))
            .count();
        // The row that keeps its height in the pane: the cursor's, or for a cursor in a card
        // the card's heading, so that what is above a card that folds stays where it is.
        let kept = if on_comment {
            self.diff_rows[..=self.diff_cursor]
                .iter()
                .rposition(|row| row.is_card_heading())
                .unwrap_or(self.diff_cursor)
        } else {
            self.diff_cursor
        };
        let offset = kept as isize - self.diff_scroll as isize;
        self.rebuild_diff_rows();
        let found = self
            .diff_rows
            .iter()
            .enumerate()
            .filter(|(_, row)| of_kind(row))
            .nth(nth.saturating_sub(1))
            .map(|(index, _)| index);
        if let Some(row) = found {
            self.diff_cursor = row;
            self.diff_scroll = (row as isize - offset).max(0) as usize;
        }
        self.clamp_diff_cursor();
    }

    /// Applies live previewable settings from `draft` without shifting scroll position.
    pub fn apply_settings_preview(&mut self, draft: &AppConfig, effects: &mut Vec<Effect>) {
        if self.theme_spec != draft.ui.theme {
            self.apply_theme_spec(&draft.ui.theme);
        }
        self.inspector_open = draft.ui.inspector_open;
        self.soft_wrap = draft.diff.soft_wrap;
        let min_cols_changed =
            self.config.diff.side_by_side_min_cols != draft.diff.side_by_side_min_cols;
        self.config.diff.side_by_side_min_cols = draft.diff.side_by_side_min_cols;
        self.config.diff.overview_rail = draft.diff.overview_rail;

        let diff_opts_changed = self.diff_opts.context_lines != draft.diff.context_lines
            || self.diff_opts.ignore_whitespace != draft.diff.ignore_whitespace;
        if diff_opts_changed {
            self.diff_opts.context_lines = draft.diff.context_lines;
            self.diff_opts.ignore_whitespace = draft.diff.ignore_whitespace;
            if let Some(focused) = &self.focused {
                self.file_seq += 1;
                effects.push(self.load_file_effect(focused.stat.clone()));
            }
        } else if min_cols_changed && self.focused.is_some() {
            self.rebuild_diff_rows();
        }
    }

    fn clamp_diff_cursor(&mut self) {
        if self.diff_rows.is_empty() {
            self.diff_cursor = 0;
            self.diff_scroll = 0;
        } else {
            if self.diff_cursor >= self.diff_rows.len() {
                self.diff_cursor = self.diff_rows.len() - 1;
            }
            if self.diff_scroll > self.diff_cursor {
                self.diff_scroll = self.diff_cursor;
            }
        }
    }

    /// Returns the hunk index currently under `diff_cursor`, if any.
    pub fn current_hunk_index(&self) -> Option<usize> {
        match self.diff_rows.get(self.diff_cursor) {
            Some(
                DiffVisualRow::HunkHeader { hunk_index, .. }
                | DiffVisualRow::UnifiedLine { hunk_index, .. }
                | DiffVisualRow::SplitRow { hunk_index, .. },
            ) => Some(*hunk_index),
            _ => None,
        }
    }

    /// Returns `(side, 1-based line_number)` under `diff_cursor` for comment anchoring & `$EDITOR`.
    pub fn current_cursor_line(&self) -> (DiffSide, Option<u32>) {
        match self.diff_rows.get(self.diff_cursor) {
            Some(DiffVisualRow::UnifiedLine { line, .. }) => {
                if let Some(n) = line.new_line {
                    (DiffSide::New, Some(n))
                } else {
                    (DiffSide::Old, line.old_line)
                }
            }
            Some(DiffVisualRow::SplitRow { row, .. }) => {
                if let Some(n) = row.right.as_ref().and_then(|l| l.new_line) {
                    (DiffSide::New, Some(n))
                } else {
                    (DiffSide::Old, row.left.as_ref().and_then(|l| l.old_line))
                }
            }
            Some(DiffVisualRow::HunkHeader { hunk_index, .. }) => {
                let start = self
                    .focused
                    .as_ref()
                    .and_then(|f| f.diff.hunks.get(*hunk_index))
                    .map(|h| h.new_start.max(1));
                (DiffSide::New, start)
            }
            Some(DiffVisualRow::SourceLine { line_no, .. }) => (DiffSide::New, Some(*line_no)),
            // A row of a comment card stands for the line the comment is shown under.
            Some(row) if row.is_comment() => match self.comment_anchor() {
                (side, Some(line), _) => (side, Some(line)),
                (_, None, _) => (DiffSide::New, Some(1)),
            },
            _ => (DiffSide::New, Some(1)),
        }
    }

    /// Where a comment written now is anchored: the side and the line, and the hunk that
    /// line is part of. No line means the comment is about the file as a whole.
    ///
    /// The line is the one under the cursor. A row that is not a line stands for the line it
    /// belongs to: a comment for the line (or the hunk header) it is shown under, and the row
    /// that expands hidden lines for the nearest line, the one below it first. Where there is
    /// no such line (a file comment at the top, a notice, a file without lines) the comment
    /// is about the file: it is never put on a line the reviewer is not looking at.
    pub fn comment_anchor(&self) -> (DiffSide, Option<u32>, Option<usize>) {
        let of_row = |row: &DiffVisualRow| match row {
            DiffVisualRow::UnifiedLine { line, hunk_index } => {
                let (side, number) = match line.new_line {
                    Some(n) => (DiffSide::New, Some(n)),
                    None => (DiffSide::Old, line.old_line),
                };
                number.map(|n| (side, Some(n), Some(*hunk_index)))
            }
            DiffVisualRow::SplitRow { row, hunk_index } => {
                let new = row.right.as_ref().and_then(|l| l.new_line);
                let old = row.left.as_ref().and_then(|l| l.old_line);
                new.map(|n| (DiffSide::New, n))
                    .or(old.map(|n| (DiffSide::Old, n)))
                    .map(|(side, n)| (side, Some(n), Some(*hunk_index)))
            }
            DiffVisualRow::HunkHeader { hunk_index, .. } => self
                .focused
                .as_ref()
                .and_then(|f| f.diff.hunks.get(*hunk_index))
                .map(|h| {
                    let (side, line) = h.first_line();
                    (side, Some(line), Some(*hunk_index))
                }),
            DiffVisualRow::SourceLine { line_no, .. } => {
                Some((DiffSide::New, Some(*line_no), None))
            }
            _ => None,
        };
        let is_line = |row: &&DiffVisualRow| {
            matches!(
                row,
                DiffVisualRow::UnifiedLine { .. } | DiffVisualRow::SplitRow { .. }
            )
        };
        let rows = &self.diff_rows;
        let cursor = self.diff_cursor.min(rows.len());
        // A row of a comment card stands for the comment whose heading starts the card.
        let heading = rows
            .get(cursor)
            .filter(|row| row.is_comment())
            .and_then(|_| {
                rows[..=cursor]
                    .iter()
                    .rposition(|row| row.is_card_heading())
            });
        let cursor = heading.unwrap_or(cursor);
        let found = match rows.get(cursor) {
            Some(DiffVisualRow::InlineComment { comment }) => {
                // Comments follow the row they are about; several can follow one row.
                let about = rows[..cursor]
                    .iter()
                    .rev()
                    .find(|row| !row.is_comment())
                    .and_then(of_row);
                match (about, comment.start_line) {
                    // The line the comment is on: in the Split layout a row has two.
                    (Some((_, _, hunk)), Some(line))
                        if matches!(comment.anchor_kind, AnchorKind::Line | AnchorKind::Range) =>
                    {
                        Some((comment.side, Some(line), hunk))
                    }
                    (about, _) => about,
                }
            }
            // A thread's card stands for the line it is shown under; one at the top of the
            // file for the file.
            Some(DiffVisualRow::ThreadHeading { .. }) => rows[..cursor]
                .iter()
                .rev()
                .find(|row| !row.is_comment())
                .and_then(of_row),
            Some(DiffVisualRow::ExpandGap { .. }) => rows[cursor + 1..]
                .iter()
                .find(is_line)
                .or_else(|| rows[..cursor].iter().rev().find(is_line))
                .and_then(of_row),
            Some(row) => of_row(row),
            None => None,
        };
        found.unwrap_or((DiffSide::New, None, None))
    }

    /// What switching to another review would lose: text typed and not sent, and an answer
    /// still being written. Only what lives outside an overlay is here: a switch is asked for
    /// while a prompt or the Review Queue is open, and a dialog that holds text is never
    /// replaced by the question (the prompt is put aside and comes back). One line each, in
    /// the words of the desktop app's question.
    pub fn unsaved_drafts(&self) -> Vec<&'static str> {
        let pull_request = self.external.pull_request.as_ref();
        let threads = pull_request.map_or(&[][..], |pr| pr.threads.as_slice());
        let mut drafts = self.thread_actions.kept_reply_drafts(threads);
        let typed = |review: &UnsentReview| !review.words.trim().is_empty();
        if self.review_on_its_way.as_ref().is_some_and(typed) {
            drafts.push(REVIEW_ON_ITS_WAY);
        }
        if self.reviews_not_sent.iter().any(typed) {
            drafts.push(REVIEW_NOT_SENT);
        }
        if self.assistant.busy {
            drafts.push("The answer the assistant is still writing");
        }
        if self.code_assistant.busy {
            drafts.push("The change the Code Mode agent is still making");
        }
        drafts
    }

    /// Whether the `AI` tab shows Code Mode.
    pub fn code_mode(&self) -> bool {
        self.assistant_mode == AssistantMode::Code
    }

    /// The conversation the `AI` tab shows: Code Mode's while it is on, else the read-only
    /// assistant's.
    pub fn shown_assistant(&self) -> &AssistantChat {
        if self.code_mode() {
            &self.code_assistant
        } else {
            &self.assistant
        }
    }

    /// Whether the `[Ask | Code]` toggle is offered: while `[assistant] allow_code_mode` is on
    /// and the review is of the checked-out worktree, in either view.
    pub fn code_mode_offered(&self) -> bool {
        self.config.assistant.allow_code_mode && self.target.is_checked_out()
    }

    /// The answers of the conversation the `AI` tab shows ([`Self::shown_assistant`]).
    pub fn shown_answers(&self) -> &crate::assistant_view::AnswerBodies {
        if self.code_mode() {
            &self.code_answers
        } else {
            &self.assistant_answers
        }
    }

    /// Whether the files-modified chip is a row of the `AI` tab, before the drafts.
    pub fn files_chip(&self) -> Option<usize> {
        if self.code_mode() {
            self.code_assistant.files_modified()
        } else {
            None
        }
    }

    /// The worktree the app has open, once the worker has listed them.
    pub fn current_worktree(&self) -> Option<&WorktreeInfo> {
        self.worktrees.iter().find(|worktree| worktree.is_current)
    }

    /// The worktree the switcher's cursor rests on.
    pub fn selected_worktree(&self) -> Option<&WorktreeInfo> {
        let Overlay::WorktreeSwitcher { selected } = &self.overlay else {
            return None;
        };
        self.worktrees.get(*selected)
    }

    /// The header's badge, shown when the repository has linked worktrees besides the one
    /// open: `wt:<name of this worktree>`.
    pub fn worktree_badge(&self) -> Option<String> {
        if self.worktrees.len() < 2 {
            return None;
        }
        let current = self.current_worktree()?;
        Some(format!("wt:{}", current.name))
    }

    /// Leaves this review for `target`, unless text would be lost: then the question comes
    /// first and the switch is what "Discard and switch" pushes. Every switch of review goes
    /// through here, so no path drops a draft without asking. `queue_open` names the Review
    /// Queue row the switch finishes opening, when it came from there.
    pub fn request_review_switch(
        &mut self,
        target: DiffTarget,
        repository: Option<PathBuf>,
        notice: Option<String>,
        queue_open: Option<PullRequestKey>,
        effects: &mut Vec<Effect>,
    ) {
        self.request_review_switch_with(target, None, repository, notice, queue_open, effects);
    }

    /// [`Self::request_review_switch`] that also shows `view` once the review starts: a
    /// comparison opens in Review View, whichever view asked for it.
    pub fn request_review_switch_in_view(
        &mut self,
        target: DiffTarget,
        view: WorkspaceView,
        repository: Option<PathBuf>,
        notice: Option<String>,
        queue_open: Option<PullRequestKey>,
        effects: &mut Vec<Effect>,
    ) {
        self.request_review_switch_with(
            target,
            Some(view),
            repository,
            notice,
            queue_open,
            effects,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn request_review_switch_with(
        &mut self,
        target: DiffTarget,
        switch_to_view: Option<WorkspaceView>,
        repository: Option<PathBuf>,
        notice: Option<String>,
        queue_open: Option<PullRequestKey>,
        effects: &mut Vec<Effect>,
    ) {
        let drafts = self.unsaved_drafts();
        if drafts.is_empty() {
            if let Some(key) = &queue_open {
                self.queue.finish_open(key);
            }
            if let Some(view) = switch_to_view {
                self.views.set_active(view);
            }
            self.overlay = Overlay::None;
            effects.push(Effect::SwitchReview {
                target,
                notice,
                repository,
                file: None,
            });
        } else {
            // The dialog the switch came from is put aside, not closed: "Keep editing" goes
            // back to it with the text it holds.
            let previous = match std::mem::replace(&mut self.overlay, Overlay::None) {
                Overlay::None => None,
                other => Some(Box::new(other)),
            };
            self.overlay = Overlay::SwitchReviewConfirm {
                target,
                repository,
                notice,
                drafts,
                discard_selected: false,
                previous,
                queue_open,
                switch_to_view,
            };
        }
    }

    /// Closes the composer once the edit of `comment_id` has been stored. The composer stays
    /// open while the edit is on its way, so one that is refused keeps its text.
    pub fn close_comment_editor(&mut self, comment_id: i64) {
        if matches!(
            self.overlay,
            Overlay::CommentComposer { editing: Some(id), .. } if id == comment_id
        ) {
            self.overlay = Overlay::None;
        }
    }

    /// Shows the card of comment `comment_id` folded or opened as `collapsed` says, at once:
    /// the store is written by an effect. The reader keeps their place: the row they are on
    /// stays where it is in the pane, and a cursor inside a card that folds rests on its
    /// heading.
    pub fn set_comment_fold(&mut self, comment_id: i64, collapsed: Option<bool>) {
        if self.is_read_only_browse() {
            self.status_message = Some(glintdiff_core::refs::BROWSE_WRITE_REFUSAL.to_string());
            return;
        }
        let comments = self
            .all_comments
            .iter_mut()
            .chain(self.focused.iter_mut().flat_map(|f| f.comments.iter_mut()));
        for c in comments.filter(|c| c.id == comment_id) {
            c.fold.collapsed = collapsed;
        }
        if self.focused.is_some() && self.main_view_mode == MainViewMode::Diff {
            self.rebuild_diff_rows_keeping_place();
        }
    }

    /// The comment `U` edits: the one under the cursor of the Comments tab while the side
    /// panel has the keyboard, or the card the cursor of the diff rests on while the main pane
    /// has it.
    pub fn comment_to_edit(&self) -> Option<&ReviewComment> {
        match self.focus {
            FocusPane::Inspector if self.inspector_tab == InspectorTab::Comments => {
                self.selected_tab_comment()
            }
            // A rendered preview hides the cards of the diff: none of them is selected.
            FocusPane::Diff if !self.preview.active => {
                let rows = &self.diff_rows;
                let cursor = self.diff_cursor;
                rows.get(cursor).filter(|row| row.is_comment())?;
                // A row of a card stands for the comment whose heading starts it.
                match rows[..=cursor]
                    .iter()
                    .rev()
                    .find(|row| row.is_card_heading())?
                {
                    DiffVisualRow::InlineComment { comment } => Some(comment),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Finds the visual diff row index matching `target_line` on `side` (falling back to either
    /// side if no exact side match exists).
    pub fn find_diff_row_for_line(&self, target_line: u32, side: DiffSide) -> Option<usize> {
        self.diff_rows
            .iter()
            .position(|row| match (row, side) {
                (DiffVisualRow::UnifiedLine { line, .. }, DiffSide::New) => {
                    line.new_line == Some(target_line)
                }
                (DiffVisualRow::UnifiedLine { line, .. }, DiffSide::Old) => {
                    line.old_line == Some(target_line)
                }
                (DiffVisualRow::SplitRow { row, .. }, DiffSide::New) => {
                    row.right.as_ref().and_then(|l| l.new_line) == Some(target_line)
                }
                (DiffVisualRow::SplitRow { row, .. }, DiffSide::Old) => {
                    row.left.as_ref().and_then(|l| l.old_line) == Some(target_line)
                }
                _ => false,
            })
            .or_else(|| {
                self.diff_rows.iter().position(|row| match row {
                    DiffVisualRow::UnifiedLine { line, .. } => {
                        line.new_line == Some(target_line) || line.old_line == Some(target_line)
                    }
                    DiffVisualRow::SplitRow { row, .. } => {
                        row.right.as_ref().and_then(|l| l.new_line) == Some(target_line)
                            || row.left.as_ref().and_then(|l| l.old_line) == Some(target_line)
                    }
                    _ => false,
                })
            })
    }

    /// Jumps `diff_cursor` to the first visual row matching `target_line` (1-based new or old line).
    pub fn jump_to_line(&mut self, target_line: u32) -> bool {
        self.jump_to_line_on_side(target_line, DiffSide::New, None)
    }

    /// Jumps `diff_cursor` to `target_line` on `side`, optionally restoring an exact scroll offset,
    /// and highlights the landing line. Returns `true` if the line was visible in `diff_rows`.
    pub fn jump_to_line_on_side(
        &mut self,
        target_line: u32,
        side: DiffSide,
        scroll_override: Option<usize>,
    ) -> bool {
        let pos_opt = self.find_diff_row_for_line(target_line, side).or_else(|| {
            self.diff_rows.iter().position(|row| {
                matches!(row, DiffVisualRow::SourceLine { line_no, .. } if *line_no == target_line)
            })
        });
        if let Some(pos) = pos_opt {
            self.diff_cursor = pos;
            self.diff_scroll = scroll_override.unwrap_or_else(|| pos.saturating_sub(4));
            if let Some(path) = self.focused_path.clone() {
                self.highlighted_line = Some((path, target_line, side));
            }
            true
        } else {
            false
        }
    }

    /// Moves the cursor to the changed line nearest to `target_line` on the new side, for the
    /// Review ↔ Repo handoff. It never changes how much context the diff shows.
    pub fn jump_to_nearest_new_line(&mut self, target_line: u32) -> bool {
        let nearest = self
            .diff_rows
            .iter()
            .enumerate()
            .filter_map(|(row, visual)| {
                let line = match visual {
                    DiffVisualRow::UnifiedLine { line, .. } => line.new_line,
                    DiffVisualRow::SplitRow { row, .. } => [row.left.as_ref(), row.right.as_ref()]
                        .into_iter()
                        .flatten()
                        .filter_map(|line| line.new_line)
                        .next(),
                    DiffVisualRow::SourceLine { line_no, .. } => Some(*line_no),
                    _ => None,
                }?;
                Some((row, line))
            })
            .min_by_key(|(_, line)| line.abs_diff(target_line));
        let Some((row, line)) = nearest else {
            return false;
        };
        self.diff_cursor = row;
        self.diff_scroll = row.saturating_sub(4);
        if let Some(path) = self.focused_path.clone() {
            self.highlighted_line = Some((path, line, DiffSide::New));
        }
        true
    }

    /// Captures the user's current reading position for the `Ctrl-o` / `Ctrl-i` jump stack.
    pub fn current_jump_location(&self) -> Option<JumpLocation> {
        let path = self.focused_path.clone()?;
        let (side, line) = self.current_cursor_line();
        Some(JumpLocation {
            path,
            line: line.unwrap_or(1),
            scroll_offset: self.diff_scroll,
            side,
            view: self.view(),
            main_view_mode: self.main_view_mode,
            rev: self.target.range_head().map(str::to_string),
            source_rev: self.source_rev.clone(),
            tree: None,
        })
    }

    /// Applies resolved definitions from `TreeSitterNavigator` (single jump, unchanged-file peek,
    /// or disambiguation picker when multiple matches exist).
    pub fn apply_resolved_definitions(
        &mut self,
        query_name: String,
        matches: Vec<DefinitionMatch>,
        peek_only: bool,
        initial_snippet: Option<PeekSnippet>,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        if matches.is_empty() {
            self.status_message = Some(if query_name.is_empty() {
                "No navigable identifier on this line".to_string()
            } else {
                format!("No definition found for `{query_name}`")
            });
            return effects;
        }

        if matches.len() == 1 {
            let target = matches.into_iter().next().unwrap();
            if peek_only || (self.view() != WorkspaceView::Repo && !target.is_changed_file) {
                if let Some(snippet) = initial_snippet {
                    self.overlay = Overlay::DefinitionPeek {
                        snippet: Box::new(snippet),
                        scroll: 0,
                    };
                } else {
                    self.nav_seq += 1;
                    effects.push(Effect::LoadPeekSnippet {
                        seq: self.nav_seq,
                        target: Box::new(target),
                    });
                }
            } else {
                navigate_to_location(
                    self,
                    target.path,
                    target.line,
                    target.side,
                    None,
                    true,
                    &mut effects,
                );
            }
            return effects;
        }

        // Multiple matches: open the compact disambiguation picker.
        self.overlay = Overlay::DefinitionPicker {
            query_name,
            matches,
            selected: 0,
            peek_only,
        };
        effects
    }

    /// Builds the fuzzy jump item list across all changed files and focused file's AST symbols.
    pub fn build_fuzzy_items(&self, query: &str) -> Vec<FuzzyItem> {
        let q = query.trim().to_ascii_lowercase();
        let mut items = Vec::new();

        // Repo View jumps through the repository first, and its own commands come before
        // both: the reviewer there is browsing files, not reviewing changes.
        let repo_view = self.view() == WorkspaceView::Repo;
        let commands = |items: &mut Vec<FuzzyItem>| {
            for (label, detail, command) in [
                ("Search Repository…", "g/", FuzzyCommand::RepoSearch),
                ("Find in File…", "gf", FuzzyCommand::FindInFile),
                ("Find Textual References", "gr", FuzzyCommand::References),
                ("Filter Files…", "gF", FuzzyCommand::TreeFilters),
                ("Switch to Review View", "\\ / gv", FuzzyCommand::SwitchView),
            ] {
                let haystack = format!("{label} {detail}").to_ascii_lowercase();
                if q.is_empty() || fuzzy_match(&haystack, &q) {
                    items.push(FuzzyItem {
                        label: label.to_string(),
                        detail: detail.to_string(),
                        path: String::new(),
                        line: None,
                        command: Some(command),
                    });
                }
            }
        };

        let mut seen = HashSet::new();
        let changed = |items: &mut Vec<FuzzyItem>, seen: &mut HashSet<String>| {
            for e in &self.entries {
                seen.insert(e.stat.path.clone());
                if q.is_empty() || fuzzy_match(&e.stat.path.to_ascii_lowercase(), &q) {
                    items.push(FuzzyItem {
                        label: e.stat.path.clone(),
                        detail: format!(
                            "{} {}",
                            e.stat.kind.badge(),
                            glintdiff_core::preview::changed_text(&e.stat)
                        ),
                        path: e.stat.path.clone(),
                        line: None,
                        command: None,
                    });
                }
            }
        };
        let repo_files: &[String] = if repo_view {
            self.repo_files_shown()
        } else {
            &self.repo_files
        };
        let repository = |items: &mut Vec<FuzzyItem>, seen: &mut HashSet<String>| {
            let mut repo_added = 0usize;
            let repo_cap = if q.is_empty() {
                if repo_view { 100 } else { 25 }
            } else if repo_view {
                4_000
            } else {
                100
            };
            for p in repo_files {
                if seen.contains(p) {
                    continue;
                }
                // A listed path is in the repository's rows: the changed-file rows below do
                // not repeat it.
                seen.insert(p.clone());
                if q.is_empty() || fuzzy_match(&p.to_ascii_lowercase(), &q) {
                    items.push(FuzzyItem {
                        label: p.clone(),
                        detail: "source".to_string(),
                        path: p.clone(),
                        line: None,
                        command: None,
                    });
                    repo_added += 1;
                    if repo_added >= repo_cap {
                        break;
                    }
                }
            }
        };

        if repo_view {
            commands(&mut items);
            repository(&mut items, &mut seen);
            changed(&mut items, &mut seen);
        } else {
            changed(&mut items, &mut seen);
            repository(&mut items, &mut seen);
        }

        if repo_view {
            // Repo View has the whole outline of the file in the pane, not only what the
            // review changes.
            if let Some(source) = &self.source_view {
                for symbol in &source.symbols {
                    let haystack = format!("{} {}", symbol.name, source.path).to_ascii_lowercase();
                    if q.is_empty() || fuzzy_match(&haystack, &q) {
                        items.push(FuzzyItem {
                            label: format!("{} ({})", symbol.name, symbol.kind.short_label()),
                            detail: source.path.clone(),
                            path: source.path.clone(),
                            line: Some(symbol.start_line),
                            command: None,
                        });
                    }
                }
            }
        } else if let Some(focused) = &self.focused {
            for sym in &focused.changed_symbols {
                let haystack = format!("{} {}", sym.name, focused.stat.path).to_ascii_lowercase();
                if q.is_empty() || fuzzy_match(&haystack, &q) {
                    items.push(FuzzyItem {
                        label: format!(
                            "{} {} ({})",
                            sym.change.badge(),
                            sym.name,
                            sym.kind.short_label()
                        ),
                        detail: focused.stat.path.clone(),
                        path: focused.stat.path.clone(),
                        line: sym.new_line.or(sym.old_line),
                        command: None,
                    });
                }
            }
        }

        items
    }

    /// The quick actions of the question box: those of this view and of the assistant's mode.
    pub fn quick_actions(&self) -> &'static [QuickAction] {
        QuickAction::offered(self.view(), self.assistant_mode)
    }

    /// Convenience accessor for focused file's changed AST symbols.
    /// What the reviewer is looking at, sent along with an assistant question.
    pub fn assistant_context(&self) -> PromptContext {
        let (side, line) = self.current_cursor_line();
        let hunk = self.current_hunk_index().and_then(|idx| {
            self.focused
                .as_ref()
                .and_then(|f| f.diff.hunks.get(idx))
                .map(|h| (idx, h.header.clone()))
        });
        PromptContext {
            branch: review_title(&self.context, self.external.pull_request.as_ref()).to_string(),
            base_ref: self.context.base_ref.clone(),
            target_label: self.target.label(),
            files_on_disk_differ: !self.target.is_checked_out(),
            focused_path: self.focused_path.clone(),
            cursor: line.map(|l| (side, l)),
            hunk,
            issue_keys: self.external.issue_keys.clone(),
            primary_issue: self.external.primary_issue_line(),
        }
    }

    /// `path:line` references in the latest assistant answer that point at changed files.
    pub fn assistant_citations(&self) -> Vec<Citation> {
        self.assistant
            .citations(|path| self.entries.iter().any(|e| e.stat.path == path))
    }

    /// Reads the repository's issue tracker patterns into the open Settings dialog: when it
    /// opens, when its patterns section is entered, and after an import. Reads the review
    /// database and the repository's Git configuration only.
    pub fn load_patterns(&mut self, workspace: &ReviewWorkspace) {
        let scope = PatternScope::of(workspace, &self.config);
        if let Overlay::Settings(st) = &mut self.overlay {
            // With no patterns listed before, the cursor was on "Add pattern" only because
            // that was the first row: it stays on the first row.
            let on_first_row = st.patterns.rows().is_empty() && st.field_index == 0;
            st.update_patterns(|patterns| {
                patterns.scope = scope;
                patterns.reload(&workspace.store);
            });
            if on_first_row {
                st.field_index = 0;
            }
        }
    }

    /// Writes a change to the stored issue tracker patterns and shows what happened in the
    /// Settings section, or on the status line when Settings is no longer open. Returns
    /// whether the stored patterns changed, so that the review's links are read again.
    pub fn commit_pattern_change(&mut self, store: &ReviewStore, change: &PatternChange) -> bool {
        if let Overlay::Settings(st) = &mut self.overlay {
            return st.update_patterns(|patterns| patterns.commit(store, change));
        }
        match change.apply(store) {
            Ok(message) => {
                self.status_message = Some(message);
                true
            }
            Err(e) => {
                self.status_message = Some(format!("Nothing was changed: {e}"));
                false
            }
        }
    }

    /// Replaces the pending draft comments shown in the assistant tab.
    pub fn set_assistant_proposals(&mut self, proposals: Vec<CommentProposal>) {
        self.assistant.proposals = proposals;
        if self.inspector_tab == InspectorTab::Assistant {
            let len = inspector_len(self);
            self.inspector_cursor = self.inspector_cursor.min(len.saturating_sub(1));
        }
    }

    pub fn focused_symbols(&self) -> &[ChangedSymbol] {
        self.focused
            .as_ref()
            .map(|f| f.changed_symbols.as_slice())
            .unwrap_or(&[])
    }
}

/// High-level input/system messages processed by `update()`.
#[derive(Clone, Debug)]
pub enum Msg {
    MoveDown,
    MoveUp,
    MoveLeft,
    MoveRight,
    JumpTop,
    JumpBottom,
    /// `g` was pressed: the next key is the second half of a chord.
    PressG,
    PressD,
    GoToDefinition,
    PeekDefinition,
    JumpBack,
    JumpForward,
    HalfPageDown(usize),
    HalfPageUp(usize),
    NextHunk,
    PrevHunk,
    NextPane,
    PrevPane,
    SelectOrActivate,
    ToggleFileReviewed,
    CycleFileStatus,
    ToggleHunkReviewed,
    FlagHunk,
    CycleDiffLayout,
    ToggleIgnoreWhitespace,
    ToggleSoftWrap,
    ExpandContext20,
    ToggleFullFileContext,
    ForceLoadLargeFile,
    CycleNavMode,
    ToggleNavScope,
    ToggleDiffSource,
    /// Switch the focused file between its source and its rendered preview.
    TogglePreview,
    /// Compare the previewed changed image in the next way: side by side, flip, difference.
    CycleImageCompare,
    /// Show this picture of the previewed changed image while the two are flipped between.
    ShowImageSide(PictureSide),
    ToggleFilterUnreviewed,
    ToggleFilterFlagged,
    ToggleNavPane,
    ToggleInspector,
    ToggleInspectorTab,
    /// `\` or `gv`: switch between Review View and Repo View.
    ToggleWorkspaceView,
    /// `D` in Repo View: show this file and line in Review View.
    OpenReviewAtLine,
    /// Show `view` (the header switcher and the command palette).
    SetWorkspaceView(WorkspaceView),
    /// Show this side panel tab, opening the side panel when it is hidden (`1`–`4`).
    ShowInspectorTab(InspectorTab),
    /// Show the next / previous side panel tab, opening the side panel when it is hidden
    /// (`gt` / `gT`).
    StepInspectorTab {
        forward: bool,
    },
    OpenCommentComposer,
    /// `U`: edit the selected comment in the composer.
    EditSelectedComment,
    /// `z`: fold the card of the selected comment in the diff to its heading, or open it.
    ToggleCommentFold,
    /// `H` in the Comments tab: the next of its filters (All, Mine, GitHub).
    CycleCommentFilter,
    /// A click on a filter of the Comments tab.
    SetCommentFilter(CommentFilter),
    /// `Ctrl-B` in the composer: make the comment block, or stop it blocking.
    ComposerToggleBlocking,
    OpenModeSwitcher,
    OpenFuzzyJump,
    /// The filter field of the AST Symbols tab: focus it, type into it, clear it, confirm it.
    SymbolFilter(SymbolFilterMsg),
    /// The `Branches` navigator: moving its cursor, its filter and what a row opens.
    Branch(crate::branches_view::BranchMsg),
    /// Leave Browse-at-Ref and show the working tree again.
    ReturnToWorkingTree,
    OpenThemePicker,
    OpenSettings,
    /// Settings, opened at the Assistant section: what the `AI` tab's note about Code Mode's
    /// agent offers.
    OpenAssistantSettings,
    ToggleHelp,
    /// `g?`: shows About GlintDiff.
    OpenAbout,
    /// `1` / `2` / `3` or `Tab` in the About dialog: show one of its tabs.
    AboutTab(glintdiff_core::about::AboutTab),
    /// `y` in the About dialog: copies its Diagnostics tab.
    CopyAboutDiagnostics,
    /// `o` in the About dialog: opens the repository in the browser.
    OpenAboutRepository,
    /// Explicitly check GitHub Releases for a newer Ed25519-signed GlintDiff release.
    CheckForUpdates,
    /// Background update check finished.
    UpdateCheckFinished {
        seq: u64,
        result: Result<
            glintdiff_core::updates::UpdateCheckOutcome,
            glintdiff_core::updates::UpdateError,
        >,
    },
    /// `!`: shows the report of a crash of an earlier run.
    OpenCrashReport,
    /// `y` in the crash report.
    CopyCrashReport,
    /// `o` in the crash report.
    ReportCrashOnGitHub,
    /// `d` in the crash report: the notice goes.
    DismissCrashNotice,
    OpenInEditor,
    RequestReload,
    SyncExternal,
    OpenPublishReview,
    WatcherDirty,
    ResolveSelectedComment,
    ReopenSelectedComment,
    /// Copy the URL of the reference under the cursor in the PR & Jira tab.
    CopyLink,
    /// Make the issue under the cursor the review's primary issue (again: deduce it).
    PinIssue,
    /// Say the review has no primary issue (again: deduce it).
    ClearIssue,
    OverlayChar(char),
    OverlayBackspace,
    OverlayTab,
    OverlayBackTab,
    OverlayConfirm,
    OverlayCancel,
    SettingsSave,
    SettingsResetDefaults,
    /// Reset the setting under the cursor to its default.
    SettingsResetField,
    /// Revert the setting under the cursor to its saved value.
    SettingsRevertField,
    /// Reset every setting of the active section to its default.
    SettingsResetSection,
    /// Move the entry under the cursor up (`K`) or down (`J`) in its list: a comment label.
    SettingsMoveItemUp,
    SettingsMoveItemDown,
    /// Switch whether the comment label under the cursor blocks (`b`).
    SettingsToggleBlocking,
    SettingsStartSearch,
    OpenAssistantPrompt,
    /// Ask for a pull request to review (`#`).
    OpenPullRequestPrompt,
    /// Show the Review Queue (`Q`).
    OpenReviewQueue,
    /// Show the Worktree Switcher (`gw`), listing the repository's worktrees.
    OpenWorktreeSwitcher,
    /// Compare with the branch of the worktree under the switcher's cursor (`c`): a range
    /// review read from the object database, without checking it out.
    CompareWorktree,
    /// Copy the path of the worktree under the switcher's cursor (`y`).
    CopyWorktreePath,
    /// "Discard and switch": the question about unsaved text is answered by giving it up.
    DiscardReviewSwitch,
    /// Open the next pull request of the Review Queue (`N`): the row after the one last
    /// opened from it, in the view it was opened from.
    NextInReviewQueue,
    /// A key, a click or an answer for Repo View's history surfaces.
    History(crate::history_view::HistoryMsg),
    /// A history request failed; the task says which surface was waiting for it.
    WorkerHistoryError {
        seq: u64,
        task: glintdiff_core::worker::WorkerTask,
        message: String,
    },
    /// The blame gutter's messages.
    Blame(crate::blame_view::BlameMsg),
    /// A key, a click or a run's event for the Review Queue.
    Queue(QueueMsg),
    /// The settings file was asked to turn the Review Queue on: the sentence the save
    /// reports, or why the queue stays off (the file could not be read or written).
    QueueTurnedOn(Result<String, String>),
    /// The settings of [`Effect::SaveConfig`] were written, with the sentence the save reports,
    /// or were not, with why.
    ConfigSaved(Box<AppConfig>, Result<String, String>),
    /// The settings file was asked to add the view of Save as view: the form after the
    /// change, and what was saved or why nothing was.
    QueueViewSaved(Box<ViewForm>, Result<Option<SavedViews>, String>),
    PullRequestOpened(Box<Result<OpenedPullRequest, String>>),
    /// The worker listed the main and linked worktrees.
    WorkerWorktrees {
        seq: u64,
        worktrees: Vec<WorktreeInfo>,
        error: Option<String>,
    },
    AssistantCancel,
    AssistantClear,
    AssistantEvent(AssistantEvent),
    AssistantFinished(Result<TurnSummary, AssistantError>),
    /// `g/`: search the whole repository.
    OpenRepoSearch,
    /// `gr`: the textual references of the symbol under the cursor.
    OpenReferences,
    /// `gf`: find in the file the Source view shows.
    OpenFindInFile,
    /// `gF`: the filters of Repo View's file tree.
    OpenTreeFilters,
    /// One event of the search run `seq`.
    SearchEvent {
        seq: u64,
        event: glintdiff_core::search::SearchEvent,
    },
    /// The case setting of the search or find query flipped (`Alt-c`).
    ToggleSearchCase,
    /// The regular-expression setting of the search or find query flipped (`Alt-r`).
    ToggleSearchRegex,
    /// Switch the `AI` tab between Ask and Code Mode (`ga`, or the toggle).
    ToggleAssistantMode,
    /// Go to the request of the Code Mode agent that waits (`gy`, or the footer's line).
    ShowPermissionRequest,
    /// What the runtime found about starting Code Mode here: `None` when nothing refuses it.
    CodeModeChecked(Option<CodeModeRefusal>),
    /// The disk was read for Code Mode (and the trust recorded, when asked).
    CodeModeDiskAnswered(glintdiff_core::assistant::code_mode::DiskAnswer),
    /// The trusted worktrees were read, or one was taken off the list.
    TrustedAnswered(glintdiff_core::trusted_worktrees::TrustAnswer),
    /// Answer the Code Mode permission request that waits (a button).
    AnswerPermission {
        id: u64,
        decision: PermissionDecision,
    },
    /// `y`, `Y` or `n` on the card of the request that waits: answers it once the card has
    /// shown for a moment ([`glintdiff_core::assistant::code_mode::PERMISSION_ARMING`]).
    PermissionKey(PermissionDecision),
    /// A Code Mode turn's progress.
    CodeEvent(AssistantEvent),
    CodeFinished(Result<TurnSummary, AssistantError>),
    /// "Review changes →": the files a Code Mode turn changed, in Review View.
    ReviewCodeChanges,
    Quit,
    /// A press of the left mouse button on the cell at `column`, `row`.
    Click {
        column: u16,
        row: u16,
    },
    /// The terminal got (`true`) or lost the keyboard.
    TerminalFocus(bool),
    /// The pointer moved to the cell at `column`, `row` and so onto another link, or off one.
    PointerMoved {
        column: u16,
        row: u16,
    },
    /// `K` in the `PR & Jira` tab: the card of the pull request or issue under the cursor.
    PeekLinkCard,
    /// `Esc` while a link's card is up.
    DismissLinkCard,
    /// The details of a link were fetched, or could not be.
    LinkCardFetched {
        url: String,
        outcome: glintdiff_core::link_preview::FetchOutcome,
    },
    /// A notch of the mouse wheel over the cell at `column`, `row`.
    Wheel {
        column: u16,
        row: u16,
        down: bool,
    },
    WorkerReloaded {
        seq: u64,
        context: Box<RepoContext>,
        session_id: i64,
        entries: Vec<ReviewedFileEntry>,
        summary: ReviewProgressSummary,
        all_comments: Vec<ReviewComment>,
        external: Box<ExternalReviewContext>,
    },
    /// The stats of rows of the change list, computed after it was shown.
    WorkerStatsCompleted {
        seq: u64,
        stats: Vec<FileChangeStat>,
        error: Option<String>,
    },
    WorkerFileLoaded {
        seq: u64,
        focused: Box<FocusedFileView>,
        old_syntax: Vec<Vec<SyntaxSpan>>,
        new_syntax: Vec<Vec<SyntaxSpan>>,
        /// The view is of the version that was on screen; the file has another one.
        behind: bool,
    },
    /// The answer to [`Effect::CompareShown`].
    WorkerShownCompared {
        seq: u64,
        path: String,
        changed: bool,
        agent: Option<&'static str>,
    },
    WorkerRepoFilesLoaded {
        seq: u64,
        files: Vec<RepoFileInfo>,
        truncated: bool,
    },
    WorkerSourceLoaded {
        seq: u64,
        source: Box<SourceFileView>,
        syntax: Vec<Vec<SyntaxSpan>>,
        gutter: Option<Box<SourceDiffGutter>>,
        behind: bool,
    },
    WorkerExternalSynced {
        report: Box<SyncReport>,
    },
    WorkerReviewPublished {
        message: String,
    },
    /// The review was not sent: its comments are other ones than the dialog showed.
    WorkerPublishRefused {
        why: String,
    },
    /// How a thread action ended.
    WorkerThreadActed {
        thread_id: String,
        action: ThreadAction,
        outcome: ThreadOutcome,
    },
    WorkerDefinitionResolved {
        seq: u64,
        query_name: String,
        matches: Vec<DefinitionMatch>,
        peek_only: bool,
        initial_snippet: Option<Box<PeekSnippet>>,
    },
    WorkerPeekSnippetLoaded {
        seq: u64,
        snippet: Box<PeekSnippet>,
    },
    /// An image was decoded and encoded for the terminal's graphics protocol, or could not be.
    WorkerImagePrepared {
        key: ImageKey,
        result: Result<PreparedImage, String>,
    },
    /// The import of issue tracker patterns ended: what it did, or why nothing was imported.
    WorkerPatternsImported {
        outcome: Result<ImportReport, String>,
    },
    WorkerError {
        seq: u64,
        task: WorkerTask,
        message: String,
    },
}

/// Whether a message is a request to write into the review, the working tree or a host. The
/// reducer refuses these before they change state while a ref is browsed.
fn is_write_intent(msg: &Msg) -> bool {
    matches!(
        msg,
        Msg::ToggleFileReviewed
            | Msg::CycleFileStatus
            | Msg::ToggleHunkReviewed
            | Msg::FlagHunk
            | Msg::OpenCommentComposer
            | Msg::EditSelectedComment
            | Msg::ResolveSelectedComment
            | Msg::ReopenSelectedComment
            | Msg::ToggleCommentFold
            | Msg::OpenPublishReview
            | Msg::PinIssue
            | Msg::ClearIssue
    )
}

/// Whether an effect writes into the review, the working tree or a host: the effects a
/// read-only browse refuses. The intent of every one is refused before its state changes;
/// this stays as the backstop and a debug build fails when it has to strip one.
fn is_write_effect(effect: &Effect) -> bool {
    matches!(
        effect,
        Effect::PersistFileStatus { .. }
            | Effect::PersistHunkStatus { .. }
            | Effect::PersistNewComment { .. }
            | Effect::PersistCommentEdit { .. }
            | Effect::ResolveComment { .. }
            | Effect::StoreCommentFold { .. }
            | Effect::ReopenComment { .. }
            | Effect::PublishPrReview { .. }
            | Effect::ActOnThread { .. }
            | Effect::AcceptProposal { .. }
            | Effect::DismissProposal { .. }
            | Effect::SetIssuePin(_)
    )
}

/// Pure MVU state reducer returning side-effects for the runtime to execute.
pub fn update(model: &mut AppModel, msg: Msg) -> Vec<Effect> {
    let effects = apply(model, msg);
    model.refresh_answers();
    effects
}

fn apply(model: &mut AppModel, msg: Msg) -> Vec<Effect> {
    let mut effects = reduce(model, msg);

    // A version from another commit is not the file on disk: `e` would open another file.
    if model.source_rev.is_some()
        && effects
            .iter()
            .any(|effect| matches!(effect, Effect::OpenInEditor { .. }))
    {
        effects.retain(|effect| !matches!(effect, Effect::OpenInEditor { .. }));
        model.status_message = Some(
            "This is another commit's version of the file: e opens only the file on disk. \
             Ctrl-o returns to it."
                .to_string(),
        );
    }
    // Browse-at-Ref shows another revision: `e` would open a file of the working tree under the
    // name of a file of the revision.
    if model.is_read_only_browse() {
        if effects
            .iter()
            .any(|effect| matches!(effect, Effect::OpenInEditor { .. }))
        {
            effects.retain(|effect| !matches!(effect, Effect::OpenInEditor { .. }));
            model.status_message = Some(glintdiff_core::refs::BROWSE_EDITOR_REFUSAL.to_string());
        }
        let before = effects.len();
        effects.retain(|effect| !is_write_effect(effect));
        if effects.len() != before {
            // Every kind of write is refused at its intent, so one reaching here is a gap a
            // test should find, not one the backstop is meant to hide.
            debug_assert!(
                false,
                "a write reached the effect backstop while browsing a ref"
            );
            model.status_message = Some(glintdiff_core::refs::BROWSE_WRITE_REFUSAL.to_string());
        }
    }
    // Code Mode exists only on the checked-out working tree, while it is allowed: whatever took
    // the workspace elsewhere leaves it, and so does a switch to another review (another
    // worktree, a pull request, a comparison). Its agent is stopped first, so before the
    // session is replaced. Another view, or other changes of the same review, are the same
    // worktree: the agent goes on.
    if (model.code_mode() || model.code_wanted)
        && (model.is_read_only_browse()
            || !model.target.is_checked_out()
            || !model.config.assistant.allow_code_mode
            || effects
                .iter()
                .any(|effect| matches!(effect, Effect::SwitchReview { .. })))
    {
        let mut leave = Vec::new();
        crate::code_mode_view::leave(model, &mut leave);
        effects.splice(0..0, leave);
    }

    // A look at the file in the pane that waited for a load is taken once no load is on its way
    // any more, also when the load failed or was dropped: it is of whatever the pane shows then.
    if !model.loading_file
        && let Some(agent) = model.look_after_load.take()
    {
        crate::code_mode_view::look_at_shown_file(model, agent, &mut effects);
    }

    // A pull request is read from Git, not from the files on disk: the working tree holds the
    // checked-out branch. Opening "the file" in an editor would show and edit the wrong one.
    if !model.target.is_checked_out() {
        let before = effects.len();
        effects.retain(|effect| !matches!(effect, Effect::OpenInEditor { .. }));
        if effects.len() != before {
            model.status_message = Some(format!(
                "No editor in a {} review: the files on disk are the checked-out branch, not \
                 the reviewed commit.",
                review_noun(&model.target)
            ));
        }
    }
    // A scroll can take the cursor out of the lines the gutter holds: the range widens.
    effects.extend(crate::blame_view::after_update(model));
    effects
}

/// The settings file was written with `saved`: Settings closes and the settings hold from now on.
fn settings_saved(model: &mut AppModel, saved: AppConfig, message: String) -> Vec<Effect> {
    let mut effects = Vec::new();
    if matches!(model.overlay, Overlay::Settings(_)) {
        model.overlay = Overlay::None;
    }
    // A saved default replaces what the session remembered.
    if model.config.diff.preview != saved.diff.preview {
        model.preview.modes = saved.diff.preview;
    }
    let queue_was_on = model.config.review_queue.enabled;
    let github_changed = model.config.github != saved.github;
    let agent_changed = model.config.assistant.agent() != saved.assistant.agent();
    model.config = saved.clone();
    model.follow_update_channel();
    model.comment_labels = model.config.comments.labels();
    // A sign-in or another backend can answer what could not be fetched.
    model.link_card.previews.clear_cache();
    if queue_was_on && !model.config.review_queue.enabled {
        // Turned off: the runs stop and the listings go; saving deleted the snapshot.
        effects.push(Effect::StopQueueRuns);
        let clock = model.queue.clock;
        model.queue = QueuePanel::new(Default::default(), &model.config.review_queue);
        model.queue.clock = clock;
    } else {
        if github_changed {
            model.queue.queue.reset_freshness();
            // Another sign-in can answer what could not be read.
            model.queue.details.forget_failures();
        }
        model.queue.configure(&model.config.review_queue);
        // A view that went took its listing along: the snapshot follows.
        if std::mem::take(&mut model.queue.snapshot_dirty) {
            effects.push(Effect::SaveQueueSnapshot);
        }
    }
    let mut shown = saved;
    if model.command_line_theme.as_ref() == Some(&model.theme_spec) {
        shown.ui.theme.clone_from(&model.theme_spec);
    }
    model.apply_settings_preview(&shown, &mut effects);
    model.status_message = Some(message);
    if agent_changed {
        assistant_agent_changed(model, &mut effects);
    }
    effects
}

/// Another assistant, or another program for it: one that is answering is stopped, before
/// anything else that saving the settings asks for.
fn assistant_agent_changed(model: &mut AppModel, effects: &mut Vec<Effect>) {
    let busy = model.assistant.busy || model.code_assistant.busy;
    let code = model.code_mode();
    let mut stop = Vec::new();
    crate::code_mode_view::leave(model, &mut stop);
    if busy {
        stop.push(Effect::AssistantCancel);
    }
    effects.splice(0..0, stop);
    if busy || code {
        let saved = model.status_message.take().unwrap_or_default();
        model.status_message = Some(format!("{saved} {AGENT_CHANGED_MESSAGE}"));
    }
}

/// Why no comment can be written on a line of `side` in the part of the review that is shown;
/// `None` when it can, and for a comment that is not on a line.
fn line_refusal(model: &AppModel, path: Option<&str>, side: Option<DiffSide>) -> Option<String> {
    line_refusal_in(&model.context, &model.entries, path, side)
}

/// [`line_refusal`], where the overlay is borrowed from the model.
fn line_refusal_in(
    context: &RepoContext,
    entries: &[ReviewedFileEntry],
    path: Option<&str>,
    side: Option<DiffSide>,
) -> Option<String> {
    let row = entries
        .iter()
        .map(|e| &e.stat)
        .find(|stat| path == Some(stat.path.as_str()));
    let head = context.head_oid.as_deref();
    context
        .part
        .new_line_comment_refusal(side?, head, row)
        .map(str::to_string)
}

/// The effect that carries out what an action in the Settings patterns section asked for.
fn pattern_effect(request: PatternRequest) -> Effect {
    match request {
        PatternRequest::Apply(change) => Effect::ApplyPatternChange(change),
        PatternRequest::Import => Effect::ImportPatterns,
    }
}

/// The view "Next in Review Queue" goes on in, when the review on screen is the pull request
/// last opened from the queue: in its clone, with its pull request key.
fn next_in_queue_view(model: &AppModel) -> Option<&str> {
    let opened = model.queue.opened.as_ref()?;
    let review = PullRequestKey::from_target(&model.target)?;
    let same_clone =
        std::path::absolute(&opened.clone).ok() == std::path::absolute(&model.context.workdir).ok();
    (model.config.review_queue.enabled && same_clone && review == opened.review)
        .then(|| model.queue.opened_view_name())
        .flatten()
}

/// The choices of the mode switcher (`m`).
///
/// For the checked-out branch: its diff modes and its commits. In a pull request review: the
/// pull request, what is new in it since the last review, and the modes of the checked-out
/// branch, which leave the pull request.
fn mode_switcher_options(model: &AppModel) -> Vec<(String, DiffTarget)> {
    let branch_modes = [
        (
            "Branch + Working Tree (default)",
            DiffTarget::BranchAndWorkingTree,
        ),
        (
            "Committed Only (merge-base..HEAD)",
            DiffTarget::CommittedOnly,
        ),
        ("Uncommitted Only (HEAD -> WT)", DiffTarget::UncommittedOnly),
        (
            "Since Last Review Pass (interdiff)",
            DiffTarget::SinceLastReview,
        ),
    ];
    if model.target.is_checked_out() {
        let mut options: Vec<(String, DiffTarget)> = branch_modes
            .into_iter()
            .map(|(label, target)| (label.to_string(), target))
            .collect();
        for c in model.context.commits.iter().take(12) {
            options.push((
                format!("Commit {} — {}", c.short_oid, c.summary),
                DiffTarget::SingleCommit { rev: c.oid.clone() },
            ));
        }
        return options;
    }
    let whole = model.target.with_part(RangePart::All);
    let mut options = vec![(format!("{} (this review)", whole.label()), whole)];
    let since = model.target.with_part(RangePart::SinceReview);
    options.push((format!("{} (this review)", since.label()), since));
    // One of its commits, when the app was started on it.
    if !options.iter().any(|(_, target)| *target == model.target) {
        options.push((model.target.label(), model.target.clone()));
    }
    options.extend(
        branch_modes
            .into_iter()
            .map(|(label, target)| (format!("Checked-out branch: {label}"), target)),
    );
    options
}

fn reduce(model: &mut AppModel, msg: Msg) -> Vec<Effect> {
    let mut effects = Vec::new();

    if matches!(msg, Msg::NextPane | Msg::PrevPane) {
        model.history.filter_focused = false;
    }
    // `ga` is the assistant's mode also while the commits list has the keyboard, where `a`
    // alone is its scope.
    if model.pending_g
        && matches!(
            msg,
            Msg::History(crate::history_view::HistoryMsg::CycleScope)
        )
    {
        model.pending_g = false;
        return reduce(model, Msg::ToggleAssistantMode);
    }
    // Repo View's history surfaces own the keys that move their lists while they are shown.
    if let Msg::History(history_msg) = msg {
        return crate::history_view::update(model, history_msg);
    }
    if let Some(history_msg) = crate::history_view::from_nav_msg(model, &msg) {
        return crate::history_view::update(model, history_msg);
    }
    // The Branches navigator takes the movement keys while it has the keyboard.
    if let Some(branch_msg) = crate::branches_view::from_nav_msg(model, &msg) {
        return crate::branches_view::update(model, branch_msg);
    }
    // Background worker messages and watcher dirty signals are always processed cleanly
    // without disrupting active modals or scroll position!
    match msg {
        Msg::WatcherDirty => {
            model.dirty_banner = true;
            let agent = crate::code_mode_view::agent_at_work(model);
            crate::code_mode_view::look_at_shown_file(model, agent, &mut effects);
            return effects;
        }
        Msg::WorkerShownCompared {
            seq,
            path,
            changed,
            agent,
        } => {
            // The file on its way since then says itself which version it is.
            if seq == model.file_seq && !model.loading_file && model.shown_path() == Some(&path) {
                model
                    .reading
                    .compared(&path, changed, agent, &model.code_assistant);
                model.dirty_banner |= changed;
            }
            return effects;
        }
        Msg::TerminalFocus(focused) => {
            crate::code_mode_view::terminal_focus(model, focused);
            return effects;
        }
        Msg::PointerMoved { column, row } => {
            crate::link_card::hover(model, column, row, std::time::Instant::now());
            crate::mouse::hover_overview_rail(model, column, row);
            return effects;
        }
        Msg::PeekLinkCard => {
            if let Err(sentence) = crate::link_card::peek(model, std::time::Instant::now()) {
                model.status_message = Some(sentence);
            }
            return effects;
        }
        Msg::DismissLinkCard => {
            crate::link_card::dismiss(model);
            return effects;
        }
        Msg::LinkCardFetched { url, outcome } => {
            model
                .link_card
                .previews
                .answer(&url, outcome, std::time::Instant::now());
            share_host_holds(model);
            return effects;
        }
        Msg::Click { column, row } => {
            crate::link_card::dismiss(model);
            return crate::mouse::click(model, column, row);
        }
        Msg::Wheel { column, row, down } => {
            crate::link_card::dismiss(model);
            return crate::mouse::wheel(model, column, row, down);
        }
        Msg::Queue(queue_msg) => return queue_update(model, queue_msg),
        // A settings file that could not be read is not overwritten, and the queue stays off.
        Msg::ConfigSaved(saved, Ok(message)) => {
            return settings_saved(model, *saved, message);
        }
        Msg::ConfigSaved(_, Err(why)) => {
            if let Overlay::Settings(settings) = &mut model.overlay {
                settings.saving = false;
            }
            model.status_message = Some(format!("Failed to save settings: {why}"));
            return effects;
        }
        Msg::QueueTurnedOn(Err(sentence)) => {
            model.queue.notice = Some(sentence);
            return effects;
        }
        Msg::QueueViewSaved(form, outcome) => {
            if let Ok(Some(saved)) = &outcome {
                // Only the views changed in the file: what this session changed without
                // saving stays as it is.
                model.config.review_queue.views = saved.views.clone();
                model.status_message = Some(saved.message.clone());
            }
            let queue_effects = model
                .queue
                .view_saved(*form, outcome, &model.config.review_queue);
            for effect in queue_effects {
                apply_queue_effect(model, effect, &mut effects);
            }
            return effects;
        }
        Msg::QueueTurnedOn(Ok(saved)) => {
            model.status_message = Some(saved);
            model.config.review_queue.enabled = true;
            model.queue.configure(&model.config.review_queue);
            if model.overlay == Overlay::ReviewQueue {
                let shown = model.queue.shown(&model.config.review_queue);
                for effect in shown {
                    apply_queue_effect(model, effect, &mut effects);
                }
            }
            return effects;
        }
        Msg::PullRequestOpened(outcome) => {
            match *outcome {
                Ok(opened) => {
                    // Only a fetch the prompt still waits for switches the review. One that
                    // was stopped after it had finished its network part has no say any more.
                    let Overlay::OpenPullRequest {
                        fetching: Some(_),
                        repository,
                        confirmed,
                        ..
                    } = &model.overlay
                    else {
                        return effects;
                    };
                    let repository = repository.clone();
                    let confirmed = *confirmed;
                    let notice = opened.summary();
                    // A prompt that is kept returns ready for another try, not stuck on a
                    // fetch that has already finished.
                    if let Overlay::OpenPullRequest { fetching, .. } = &mut model.overlay {
                        *fetching = None;
                    }
                    if confirmed {
                        // The queue asked before its fetch; the answer stands.
                        model.queue.finish_open(&opened.key);
                        model.overlay = Overlay::None;
                        effects.push(Effect::SwitchReview {
                            target: opened.target,
                            notice: Some(notice),
                            repository,
                            file: None,
                        });
                    } else {
                        // The fetched pull request replaces the review: the reviewer is asked
                        // first when text would be lost, as before another repository is
                        // opened. The queue row is marked opened once the review is shown.
                        model.request_review_switch(
                            opened.target,
                            repository,
                            Some(notice),
                            Some(opened.key),
                            &mut effects,
                        );
                    }
                }
                Err(message) => {
                    model.queue.cancel_open();
                    match &mut model.overlay {
                        // The prompt stays open with what went wrong, ready for another try.
                        Overlay::OpenPullRequest {
                            error, fetching, ..
                        } => {
                            *error = Some(message);
                            *fetching = None;
                        }
                        _ => model.status_message = Some(message),
                    }
                }
            }
            return effects;
        }
        Msg::WorkerReloaded {
            seq,
            context,
            session_id,
            entries,
            summary,
            all_comments,
            external,
        } => {
            if seq < model.reload_seq {
                return effects;
            }
            let part_before = std::mem::replace(&mut model.context, *context).part;
            // What the reviewer asked to see whole holds for a file while it is a change of
            // this review. (Another branch checked out under the app is another review.)
            let session_before = model.session_id;
            if session_id != session_before {
                model.whole_files.review_changed();
                model.thread_folds.clear();
                model.thread_actions.review_changed();
                // A reply being written, or a confirmation, was about a thread of the review
                // left behind.
                if matches!(
                    model.overlay,
                    Overlay::ThreadReply { .. } | Overlay::ThreadActionConfirm { .. }
                ) {
                    model.overlay = Overlay::None;
                }
                // What another review's list was filtered to says nothing about this one.
                model.comment_filter = CommentFilter::All;
            }
            let comment_cursor = model.comment_tab_cursor_key();
            model
                .whole_files
                .change_list_replaced(&model.entries, &entries);
            model.session_id = session_id;
            // Rows that are the same change as before keep showing their line counts while
            // the stats are computed again; they do not blink to a placeholder and back.
            let (mut entries, mut summary) = (entries, summary);
            keep_known_stats(&model.entries, &mut entries, &mut summary);
            model.entries = entries;
            model.summary = summary;
            // From here on answers to requests for the list before are dropped.
            model.stats.new_list();
            model.counts_missing = !all_counts_known(&model.entries);
            model.all_comments = all_comments;
            model.set_external(*external);
            if std::mem::take(&mut model.publish_dialog_is_behind) {
                let _ = update_publish_dialog(model);
            }
            model.keep_comment_cursor(comment_cursor);
            // The text in the pane is read again only when the reviewer asked for it, or for
            // other changes; until then the banner stands.
            let rereads = model.reading.list_arrived(model.file_seq + 1);
            if rereads {
                model.dirty_banner = false;
            }
            model.rebuild_nav_rows();
            // Another part of the review is shown than before, or the whole because there is
            // no such part any more: say which.
            if model.context.part != part_before
                && !model.target.is_checked_out()
                && let Some(note) = scope_note(&model.target, &model.context, &model.summary)
            {
                model.status_message = Some(note);
            }
            if let Some(why) = close_publish_dialog_of_another(model, session_before) {
                model.status_message = Some(why);
            }
            // The first list of a start that did not wait for it: the cursor goes where a
            // start that waited puts it, on the first file.
            if std::mem::take(&mut model.changes_loading) && model.view() == WorkspaceView::Review {
                model.select_first_file_row();
            }

            // A review opened from a commit's file (or its File Info row) brings that file:
            // it is chosen before the reload decides what to load, so the file it asked for
            // is the one that arrives, with the cursor on its row.
            if let Some((path, line)) = model.history.pending_commit_file.take() {
                if let Some(pos) = model.nav_rows.iter().position(|row| match row {
                    NavRow::File { entry_idx, .. } => model
                        .entries
                        .get(*entry_idx)
                        .is_some_and(|entry| entry.stat.path == *path),
                    NavRow::RepoFile { path: row_path, .. } => *row_path == *path,
                    _ => false,
                }) {
                    model.nav_cursor = pos;
                }
                model.focused_path = Some(path.clone());
                model.pending_jump = Some((path, line, glintdiff_core::store::DiffSide::New, None));
            }
            // The Source view is read again and stays the Source view, on the reader's row:
            // also of a file that is not a change, which has no diff to fall back to. Only
            // the file the pane shows: while another file is on its way, the view the pane is
            // in says nothing about the one that was asked for.
            if model.main_view_mode == MainViewMode::Source
                && let Some(path) = model.focused_path.clone()
                && model
                    .source_view
                    .as_ref()
                    .is_some_and(|shown| shown.path == path)
            {
                model.file_seq += 1;
                model.loading_file = true;
                effects.push(model.load_source_effect(path));
            // Reload currently focused file if still present, preserving scroll position.
            } else if let Some(ref cur_path) = model.focused_path
                && let Some(entry) = model.entries.iter().find(|e| &e.stat.path == cur_path)
            {
                model.file_seq += 1;
                model.loading_file = true;
                effects.push(model.load_file_effect(entry.stat.clone()));
            // The file is no change any more, but its text is still being read.
            } else if !rereads
                && model.dirty_banner
                && model.main_view_mode == MainViewMode::Diff
                && let Some(focused) = &model.focused
                && model.focused_path.as_deref() == Some(focused.stat.path.as_str())
                && model.shown_version().is_some()
            {
                let stat = focused.stat.clone();
                model.file_seq += 1;
                model.loading_file = true;
                effects.push(model.load_file_effect(stat));
            } else if let Some(entry) = model.selected_entry().cloned() {
                model.file_seq += 1;
                model.loading_file = true;
                effects.push(model.load_file_effect(entry.stat));
            } else {
                model.focused = None;
                model.diff_rows.clear();
                model.sync_symbol_list();
            }
            // The stats the list came without, after the file: the rows in view first.
            effects.extend(model.request_stats(FIRST_STATS_BATCH));
            model.switching_review = false;
            // `r` reads the history again only when the review's head moved; otherwise the
            // pages that are loaded are still the ones the reader was in.
            if model.view() == WorkspaceView::Repo
                && model.history.is_commits()
                && !model.history.log.is_empty()
                && model.history.log_head != model.context.head_oid
            {
                model.history.log_seq += 1;
                let query = model.history.log.request();
                let seq = model.history.log_seq;
                model.history.log.loading = true;
                model.history.log_head = model.context.head_oid.clone();
                effects.push(Effect::RequestCommitLog {
                    seq,
                    query,
                    append: false,
                });
            }
            if model.view() == WorkspaceView::Repo
                && model.history.file_head != model.context.head_oid
                && let Some(file) = &model.history.file
            {
                let path = file.path.clone();
                model.history.file_seq += 1;
                model.history.file_head = model.context.head_oid.clone();
                if let Some(history) = &mut model.history.file {
                    history.loading = true;
                }
                effects.push(Effect::RequestFileHistory {
                    seq: model.history.file_seq,
                    path,
                    cursor: None,
                    append: false,
                });
            }
            model.file_dossier.requested = None;
            model.file_dossier.dossier = None;
            crate::history_view::request_dossier_if_wanted(model, &mut effects);
            crate::history_view::rebuild_file_info(model);
            // The worktrees are local, but they come after the first file and its stats: the
            // badge does not delay the diff. A later reload keeps the list it has.
            if model.worktrees_seq == 0 {
                model.worktrees_seq = 1;
                model.worktrees_loading = true;
                effects.push(Effect::ListWorktrees { seq: 1 });
            }
            return effects;
        }
        Msg::WorkerStatsCompleted { seq, stats, error } => {
            // In place, and only when the answer is for the list on screen.
            let Some(applied) =
                model
                    .stats
                    .apply(seq, &mut model.entries, &mut model.summary, stats)
            else {
                return effects;
            };
            model.counts_missing = !all_counts_known(&model.entries);
            crate::history_view::rebuild_file_info(model);
            if let Some(error) = error {
                // The rows that could not be read keep their placeholder and are not asked
                // for again; the rows after them still are.
                model.status_message = Some(format!(
                    "Could not count the changes of every file: {error}"
                ));
            }
            let next = applied
                .ask_again
                .then(|| model.request_stats(later_batch_size(model.summary.pending_stats)))
                .flatten();
            match next {
                Some(request) => effects.push(request),
                // Nothing is left to ask for. Only the order by size of change depends on
                // the stats: it is settled now, once, with the cursor's file kept on its line.
                None if model.nav_mode == NavViewMode::FlatChurn => {
                    let line = model.nav_cursor.saturating_sub(model.nav_scroll);
                    model.rebuild_nav_rows();
                    model.nav_scroll = model.nav_cursor.saturating_sub(line);
                }
                None => {}
            }
            return effects;
        }
        Msg::WorkerFileLoaded {
            seq,
            focused,
            old_syntax,
            new_syntax,
            behind,
        } => {
            if seq < model.file_seq {
                return effects;
            }
            let loaded_path = focused.stat.path.clone();
            // The diff the pane shows, read again (a reload, another context width): the
            // reader's row stays. `focused_path` cannot say so: it is the file that was asked
            // for, so it names this file also when the pane shows another one.
            let read_again = model.shows_diff_of(&loaded_path);
            model.apply_loaded_file(*focused, old_syntax, new_syntax, read_again);
            model.file_version_loaded(&loaded_path, behind);

            if let Some((target_path, target_line, target_side, scroll_override)) =
                model.pending_jump.clone()
                && target_path == loaded_path
            {
                if model.jump_to_line_on_side(target_line, target_side, scroll_override) {
                    model.pending_jump = None;
                    model.pending_jump_nearest = false;
                    model.focus = FocusPane::Diff;
                } else if model.pending_jump_nearest {
                    model.pending_jump = None;
                    model.pending_jump_nearest = false;
                    if model.jump_to_nearest_new_line(target_line) {
                        model.focus = FocusPane::Diff;
                        let landed = model.current_cursor_line().1.unwrap_or(target_line);
                        model.status_message = Some(format!("Jumped to {target_path}:{landed}"));
                    } else {
                        model.status_message = Some(comment_location::missing_line_message(
                            &target_path,
                            target_side,
                            target_line,
                        ));
                    }
                } else if !model.diff_opts.expand_all_context
                    && let Some(stat) = model.focused.as_ref().map(|f| f.stat.clone())
                {
                    // Expand full-file context once so the definition line outside the hunk
                    // becomes visible and can be jumped to cleanly.
                    model.diff_opts.expand_all_context = true;
                    model.file_seq += 1;
                    model.loading_file = true;
                    effects.push(model.load_file_effect(stat));
                } else {
                    // The whole file is shown and the line is not in it: it is shorter now.
                    model.pending_jump = None;
                    model.status_message = Some(comment_location::missing_line_message(
                        &target_path,
                        target_side,
                        target_line,
                    ));
                }
            }
            if let Some((path, id)) = model.pending_comment.take()
                && path == loaded_path
            {
                finish_hunk_comment_jump(model, id, &mut effects);
            }
            if let Some((path, id)) = model.pending_thread.take()
                && path == loaded_path
            {
                finish_thread_jump(model, &id, &mut effects);
            }
            return effects;
        }
        Msg::WorkerDefinitionResolved {
            seq,
            query_name,
            matches,
            peek_only,
            initial_snippet,
        } => {
            if seq < model.nav_seq {
                return effects;
            }
            return model.apply_resolved_definitions(
                query_name,
                matches,
                peek_only,
                initial_snippet.map(|s| *s),
            );
        }
        Msg::WorkerPeekSnippetLoaded { seq, snippet } => {
            if seq < model.nav_seq {
                return effects;
            }
            model.overlay = Overlay::DefinitionPeek { snippet, scroll: 0 };
            return effects;
        }
        Msg::WorkerExternalSynced { report } => {
            model.syncing_external = false;
            let pr_part = match &report.context.pull_request {
                Some(pr) => format!("PR #{} ({} checks)", pr.number, pr.checks.len()),
                None => "no PR".to_string(),
            };
            let issue_part = format!("{} issue(s)", report.context.issues.len());
            let warn_suffix = if report.warnings.is_empty() {
                String::new()
            } else {
                format!(" · {}", report.warnings[0])
            };
            model.set_external(report.context);
            let closed = close_publish_dialog_of_another(model, model.session_id);
            model.status_message =
                closed.or_else(|| Some(format!("Synced {pr_part}, {issue_part}{warn_suffix}")));
            return effects;
        }
        Msg::WorkerThreadActed {
            thread_id,
            action,
            outcome,
        } => {
            // Only the status line and the threads change: an open dialog or a draft stays.
            let finished = model.thread_actions.finish(&thread_id, action, outcome);
            if let Some(report) = finished.report {
                model.set_external(report.context);
            }
            model.status_message = Some(finished.message);
            return effects;
        }
        Msg::WorkerPublishRefused { why } => {
            model.publishing_review = None;
            model.status_message = Some(why);
            // Back to the dialog and what was typed there, unless the reviewer went on to
            // something else: then `P` shows it. It counts the comments again when they are
            // loaded.
            let refused = model.review_on_its_way.as_ref();
            let on_screen = refused.is_some_and(|review| review.is_of(model));
            review_not_sent(model);
            if on_screen && model.overlay == Overlay::None {
                model.publish_dialog_is_behind = open_publish_dialog(model);
            }
            model.reload_seq += 1;
            effects.push(Effect::RequestReload);
            return effects;
        }
        Msg::WorkerReviewPublished { message } => {
            model.publishing_review = None;
            model.review_on_its_way = None;
            let mut said = format!("Published PR review: {message}");
            // A pull request opened from the queue: the key that goes on is named, and
            // nothing opens until it is pressed.
            if let Some(view) = next_in_queue_view(model) {
                said.push_str(" · ");
                said.push_str(&glintdiff_core::review_queue::text::published_next_hint(
                    view,
                ));
            }
            model.status_message = Some(said);
            // The comments that went out are locked now: read them again, so their cards say
            // so and `U` refuses them.
            model.reload_seq += 1;
            effects.push(Effect::RequestReload);
            return effects;
        }
        Msg::WorkerImagePrepared { key, result } => {
            model.preview.requested.remove(&key);
            model.preview.in_flight = model.preview.in_flight.saturating_sub(1);
            // An answer for a file that has since been replaced is of no use.
            if key.generation == model.preview.generation {
                model.preview.remember_prepared(key, result);
            }
            return effects;
        }
        Msg::WorkerPatternsImported { outcome } => {
            model.pattern_import_running = false;
            let changed = if let Overlay::Settings(st) = &mut model.overlay {
                let changed = st.patterns.finish_import(outcome);
                effects.push(Effect::LoadPatterns);
                changed
            } else {
                // Settings was closed while the import ran: say it where it is seen.
                let (message, changed) = match outcome {
                    Ok(report) => (report.message, report.changed),
                    Err(message) => (message, false),
                };
                model.status_message = Some(message);
                changed
            };
            // The links and the primary issue come from the stored patterns.
            if changed {
                effects.push(Effect::RequestReload);
            }
            return effects;
        }
        Msg::UpdateCheckFinished { seq, result } => {
            if seq != model.update_check_seq {
                return effects;
            }
            match result {
                Ok(outcome) => {
                    let status = glintdiff_core::updates::UpdateStatus::from_outcome(outcome);
                    model.status_message = Some(status.status_line());
                    model.update_status = status;
                }
                Err(err) => {
                    let status = glintdiff_core::updates::UpdateStatus::Error {
                        message: err.message,
                    };
                    model.status_message = Some(status.status_line());
                    model.update_status = status;
                }
            }
            return effects;
        }
        Msg::WorkerHistoryError { seq, task, message } => {
            match task {
                glintdiff_core::worker::WorkerTask::CommitLog if seq == model.history.log_seq => {
                    model.history.log.loading = false;
                    model.status_message = Some(format!("Commits: {message}"));
                }
                glintdiff_core::worker::WorkerTask::CommitDetail
                    if seq == model.history.inspector_seq =>
                {
                    model.history.inspector = None;
                    model.status_message = Some(format!("Commit: {message}"));
                }
                glintdiff_core::worker::WorkerTask::FileHistory
                    if seq == model.history.file_seq =>
                {
                    if let Some(history) = &mut model.history.file {
                        history.loading = false;
                    }
                    model.status_message = Some(format!("File history: {message}"));
                }
                glintdiff_core::worker::WorkerTask::FileDossier
                    if seq == model.file_dossier.seq =>
                {
                    model.file_dossier.loading = false;
                    model.file_dossier.error = Some(message);
                }
                _ => {}
            }
            return effects;
        }
        Msg::WorkerWorktrees {
            seq,
            worktrees,
            error,
        } => {
            if seq < model.worktrees_seq {
                return effects;
            }
            // The cursor stays on the worktree it was on, by its row key: a listing that
            // arrives after the reviewer moved it does not snap it back to the current one.
            let keep = match &model.overlay {
                Overlay::WorktreeSwitcher { selected } => model
                    .worktrees
                    .get(*selected)
                    .map(|worktree| worktree.key()),
                _ => None,
            };
            model.worktrees_loading = false;
            model.worktrees = worktrees;
            model.worktrees_error = error;
            model.branches.rebuild(&model.worktrees);
            if let Overlay::WorktreeSwitcher { selected } = &mut model.overlay {
                *selected = keep
                    .and_then(|key| {
                        model
                            .worktrees
                            .iter()
                            .position(|worktree| worktree.key() == key)
                    })
                    .or_else(|| {
                        model
                            .worktrees
                            .iter()
                            .position(|worktree| worktree.is_current)
                    })
                    .unwrap_or(0);
            }
            return effects;
        }
        Msg::WorkerError {
            seq,
            task,
            message: err,
        } => {
            // A listing that was replaced while on its way does not report, and does not clear
            // the request that replaced it.
            if task == WorkerTask::RepoFiles {
                if seq != model.repo_files_seq {
                    return effects;
                }
                model.repo_files_pending_target = None;
            }
            // The pane goes on with the text it shows, and the banner with what it said of it.
            if matches!(task, WorkerTask::Reload | WorkerTask::Open) {
                model.reading.reread_failed();
                let behind = |path| model.reading.is_behind(path);
                model.dirty_banner |= model.shown_path().is_some_and(behind);
            }
            // Each indicator ends with its own task's failure, or with the worker's.
            if matches!(task, WorkerTask::Publish | WorkerTask::Open) {
                model.publishing_review = None;
                review_not_sent(model);
            }
            // If it was the change list that failed, it is not on its way any more.
            model.switching_review = false;
            model.changes_loading = false;
            model.loading_file = false;
            // A version that could not be read leaves the pane on the one it shows, so `e`
            // still opens the file on disk.
            model.source_rev_pending = None;
            // A jump waiting for a file that could not be read goes nowhere.
            model.pending_jump = None;
            model.pending_jump_nearest = false;
            model.pending_comment = None;
            model.pending_thread = None;
            if task == WorkerTask::Open {
                // The worker has stopped: nothing it was asked for will be answered.
                model.thread_actions.stopped();
                model.pattern_import_running = false;
            }
            if matches!(task, WorkerTask::Sync | WorkerTask::Open) {
                model.syncing_external = false;
            }
            model.status_message = Some(format!("Error: {err}"));
            return effects;
        }
        Msg::WorkerRepoFilesLoaded {
            seq,
            files,
            truncated,
        } => {
            if seq != model.repo_files_seq {
                // Another listing was asked for while this one was on its way.
                return effects;
            }
            model.repo_files_target = model.repo_files_pending_target.take();
            // Browse-at-Ref opens a file of the revision when the one the reader was in is not
            // there, so the Source view shows the ref rather than the file it replaced.
            let handoff_missing = model
                .pending_repo_handoff
                .as_ref()
                .is_some_and(|(path, _)| !files.iter().any(|listed| &listed.path == path));
            model.repo_files = files.iter().map(|info| info.path.clone()).collect();
            model.repo_file_info = files;
            let first_browse_file = (model.is_read_only_browse()
                && (model.pending_repo_handoff.is_none() || handoff_missing)
                && model.source_view.is_none())
            .then(|| model.repo_files.first().cloned())
            .flatten();
            model.repo_files_loaded = true;
            model.repo_files_truncated = truncated;
            if let Some(path) = first_browse_file {
                model.pending_repo_handoff = Some((path, 1));
            }
            if let Some(notice) = glintdiff_core::workspace_view::repo_files_notice(
                truncated,
                glintdiff_core::git::MAX_REPO_FILES,
            ) {
                model.status_message = Some(notice);
            }
            model.resolve_repo_handoff(&mut effects);
            model.rebuild_nav_rows();
            return effects;
        }
        Msg::WorkerSourceLoaded {
            seq,
            source,
            syntax,
            gutter,
            behind,
        } => {
            if seq >= model.file_seq {
                let loaded_path = source.path.clone();
                if let Some((pending_path, rev)) = model.source_rev_pending.take()
                    && pending_path == loaded_path
                {
                    model.source_rev = rev;
                }
                model.apply_loaded_source(*source, syntax);
                model.file_version_loaded(&loaded_path, behind);
                model.source_gutter = gutter.map(|gutter| *gutter);
                model.rebuild_overview_rail();
                // A comment on a hunk and a thread are shown in the diff only: their jumps
                // end here.
                model.pending_comment = None;
                model.pending_thread = None;
                // A jump into a file that is not in the diff waited for its source.
                if let Some((target_path, line, side, scroll_override)) = model.pending_jump.clone()
                    && target_path == loaded_path
                {
                    model.pending_jump = None;
                    if model.jump_to_line_on_side(line, side, scroll_override) {
                        model.focus = FocusPane::Diff;
                    } else {
                        model.status_message = Some(comment_location::missing_line_message(
                            &target_path,
                            side,
                            line,
                        ));
                    }
                }
                crate::history_view::request_dossier_if_wanted(model, &mut effects);
                effects.extend(crate::blame_view::after_source_loaded(model));
                // The commits list asked for the file: it keeps the keyboard while it is
                // shown, so the next `j` moves its cursor.
                if model.history.is_commits() {
                    model.focus = FocusPane::Files;
                }
            }
            return effects;
        }
        // Assistant progress streams in the background and never moves the diff viewport.
        Msg::AssistantEvent(event) => {
            model.assistant.apply(&event);
            return effects;
        }
        Msg::CodeEvent(event) => {
            if let AssistantEvent::PermissionRequested(prompt) = &event
                && let Some(status) = crate::code_mode_view::waiting_status(model, prompt)
            {
                model.status_message = Some(status);
            }
            if let AssistantEvent::PermissionRenewed { .. } = &event {
                model.status_message =
                    Some(glintdiff_core::assistant::code_mode::CARD_RENEWED_MESSAGE.to_string());
            }
            model.code_assistant.apply(&event);
            // What the agent did may have changed the file in the pane.
            if matches!(
                event,
                AssistantEvent::ToolCallFinished { .. } | AssistantEvent::FilesModified(_)
            ) {
                let agent = crate::code_mode_view::agent_name(model);
                crate::code_mode_view::look_at_shown_file(model, Some(agent), &mut effects);
            }
            return effects;
        }
        Msg::CodeFinished(result) => {
            model.code_assistant.finish(result.as_ref().err());
            if result.is_err() {
                model.code_disk.forget();
            }
            model.status_message = Some(match &result {
                Ok(summary) => match summary.files_modified.filter(|n| *n > 0) {
                    Some(count) => format!(
                        "Code Mode answered. {}",
                        glintdiff_core::assistant::code_mode::files_modified_chip(count)
                    ),
                    None => "Code Mode answered.".to_string(),
                },
                Err(AssistantError::Cancelled) => "Code Mode stopped.".to_string(),
                Err(e) => format!("Code Mode: {e}"),
            });
            let agent = crate::code_mode_view::agent_name(model);
            crate::code_mode_view::look_at_shown_file(model, Some(agent), &mut effects);
            if result.is_ok_and(|summary| summary.comments_changed) {
                model.reload_seq += 1;
                effects.push(Effect::RequestReload);
            }
            return effects;
        }
        Msg::CodeModeChecked(refusal) => {
            crate::code_mode_view::checked(model, refusal);
            return effects;
        }
        Msg::CodeModeDiskAnswered(answer) => {
            crate::code_mode_view::disk_answered(model, answer);
            return effects;
        }
        Msg::TrustedAnswered(answer) => {
            crate::code_mode_view::trusted_answered(model, answer, &mut effects);
            return effects;
        }
        Msg::AssistantFinished(result) => {
            model.assistant.finish(result.as_ref().err());
            match result {
                Ok(summary) => {
                    model.status_message = Some(if summary.proposals_changed {
                        "Assistant answered and proposed draft comments (Enter: accept · x: dismiss)."
                            .to_string()
                    } else {
                        "Assistant answered.".to_string()
                    });
                    if summary.comments_changed {
                        model.reload_seq += 1;
                        effects.push(Effect::RequestReload);
                    }
                }
                Err(AssistantError::Cancelled) => {
                    model.status_message = Some("Assistant stopped.".to_string());
                }
                Err(e) => model.status_message = Some(format!("Assistant: {e}")),
            }
            return effects;
        }
        _ => {}
    }

    // Handle active modal overlays first.
    if model.overlay != Overlay::None {
        model.pending_g = false;
        return handle_overlay_msg(model, msg);
    }

    // Handle `g` two-key Vim chord (`gg` -> top, `gd` -> go to definition, `gt` / `gT` ->
    // next / previous side panel tab).
    let msg = match msg {
        Msg::PressG => {
            if model.pending_g {
                model.pending_g = false;
                Msg::JumpTop
            } else {
                model.pending_g = true;
                model.status_message = Some(G_CHORD_HINT.to_string());
                return effects;
            }
        }
        Msg::PressD => {
            if model.pending_g {
                model.pending_g = false;
                Msg::GoToDefinition
            } else {
                return effects;
            }
        }
        // `gb` opens the commit of the cursor line, `gp` blames its parent. Alone, `b` and
        // `p` keep their meaning (the navigator and the previous hunk).
        Msg::ToggleNavPane if model.pending_g && blame_keys_act(model) => {
            model.pending_g = false;
            Msg::Blame(crate::blame_view::BlameMsg::OpenCommit)
        }
        Msg::PrevHunk if model.pending_g && blame_keys_act(model) => {
            model.pending_g = false;
            Msg::Blame(crate::blame_view::BlameMsg::Parent)
        }
        Msg::ToggleIgnoreWhitespace if model.pending_g => {
            model.pending_g = false;
            Msg::OpenWorktreeSwitcher
        }
        Msg::CycleNavMode if model.pending_g => {
            model.pending_g = false;
            Msg::StepInspectorTab { forward: true }
        }
        Msg::OpenThemePicker if model.pending_g => {
            model.pending_g = false;
            Msg::StepInspectorTab { forward: false }
        }
        Msg::ToggleFileReviewed if model.pending_g => {
            model.pending_g = false;
            Msg::ToggleWorkspaceView
        }
        Msg::OpenCommentComposer if model.pending_g => {
            model.pending_g = false;
            Msg::History(crate::history_view::HistoryMsg::ToggleSubView)
        }
        // `ga` is the assistant's mode; `a` alone is the scope of the navigator.
        Msg::ToggleNavScope if model.pending_g => {
            model.pending_g = false;
            Msg::ToggleAssistantMode
        }
        other => {
            model.pending_g = false;
            other
        }
    };
    // A write is refused at the point of intent, before it changes anything. The `g` chord
    // is translated first: `gc` and `gv` are reads of the repository, not the keys they
    // start from.
    if model.is_read_only_browse() && is_write_intent(&msg) {
        model.status_message = Some(glintdiff_core::refs::BROWSE_WRITE_REFUSAL.to_string());
        return effects;
    }
    // A chord that became a movement (`gg`) belongs to the inspector or the commits list
    // when one of them has the keyboard.
    if let Some(history_msg) = crate::history_view::from_nav_msg(model, &msg) {
        return crate::history_view::update(model, history_msg);
    }
    // The Branches navigator takes the movement keys while it has the keyboard.
    if let Some(branch_msg) = crate::branches_view::from_nav_msg(model, &msg) {
        return crate::branches_view::update(model, branch_msg);
    }

    // A showing preview scrolls instead of the text cursor, and owns its own toggle.
    if crate::preview::intercept(model, &msg) {
        return effects;
    }
    // The PR tab scrolls by rows as well as moving its cursor.
    if crate::pr_view::intercept(model, &msg) {
        return effects;
    }
    // So does the Comments tab, inside a card taller than the panel.
    if crate::comment_view::intercept(model, &msg) {
        return effects;
    }

    match msg {
        Msg::History(history_msg) => return crate::history_view::update(model, history_msg),
        Msg::Blame(blame_msg) => return crate::blame_view::update(model, blame_msg),
        Msg::Branch(branch_msg) => return crate::branches_view::update(model, branch_msg),
        Msg::ReturnToWorkingTree => {
            model.set_browse_ref(None, &mut effects);
            model.status_message = Some("Back to the working tree.".to_string());
            return effects;
        }
        Msg::Quit => effects.push(Effect::Quit),
        Msg::OpenAbout => {
            model.about.open();
            model.overlay = Overlay::About;
        }
        Msg::CheckForUpdates => {
            effects.extend(model.begin_update_check(model.config.updates.channel));
        }
        Msg::ToggleHelp => model.overlay = Overlay::Help { scroll: 0 },
        Msg::OpenCrashReport => effects.extend(crate::crash_view::open(model)),
        Msg::ToggleNavPane => {
            model.nav_open = !model.nav_open;
            model.focus = model.focus.or_shown(model.nav_open, model.inspector_open);
        }
        Msg::ToggleInspector => {
            model.inspector_open = !model.inspector_open;
            model.focus = model.focus.or_shown(model.nav_open, model.inspector_open);
            crate::history_view::request_dossier_if_wanted(model, &mut effects);
        }
        Msg::ToggleInspectorTab => {
            model.inspector_tab = model.inspector_tab.next(model.view());
            model.inspector_cursor = 0;
            crate::history_view::request_dossier_if_wanted(model, &mut effects);
        }
        Msg::ShowInspectorTab(tab) => {
            show_inspector_tab(model, tab);
            crate::history_view::request_dossier_if_wanted(model, &mut effects);
        }
        Msg::StepInspectorTab { forward } => {
            let tab = if forward {
                model.inspector_tab.next(model.view())
            } else {
                model.inspector_tab.previous(model.view())
            };
            show_inspector_tab(model, tab);
            crate::history_view::request_dossier_if_wanted(model, &mut effects);
        }
        Msg::ToggleWorkspaceView => {
            let next = model.view().toggled();
            model.switch_workspace_view(next, &mut effects);
        }
        Msg::OpenReviewAtLine => {
            if model.view() == WorkspaceView::Repo {
                let path = model.shown_path().map(str::to_string);
                let in_review = path
                    .as_deref()
                    .is_some_and(|path| model.entries.iter().any(|e| e.stat.path == path));
                if in_review {
                    model.switch_workspace_view(WorkspaceView::Review, &mut effects);
                } else {
                    model.status_message = Some(
                        "This file is not part of the review: there is no line to open."
                            .to_string(),
                    );
                }
            }
        }
        Msg::SetWorkspaceView(view) => {
            if view != model.view() {
                model.switch_workspace_view(view, &mut effects);
            }
        }
        Msg::OpenAssistantPrompt => {
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::Assistant;
            model.inspector_cursor = 0;
            if !model.config.assistant.is_enabled() {
                model.status_message = Some(
                    "The assistant is off. Press , and choose a backend under Assistant."
                        .to_string(),
                );
            } else if model.assistant.busy || model.code_assistant.busy {
                let mode = if model.code_assistant.busy {
                    AssistantMode::Code
                } else {
                    AssistantMode::ReviewReadOnly
                };
                model.status_message = Some(format!(
                    "The assistant is still answering in {} mode. Press Esc to stop it.",
                    mode.label()
                ));
            } else {
                model.overlay = Overlay::AssistantPrompt {
                    input: String::new(),
                    quick: None,
                };
            }
        }
        Msg::AssistantCancel => {
            if model.assistant.busy || model.code_assistant.busy {
                model.status_message = Some("Stopping the assistant...".to_string());
                effects.push(Effect::AssistantCancel);
            }
        }
        Msg::AssistantClear => {
            if model.focus == FocusPane::Inspector
                && model.inspector_tab == InspectorTab::Assistant
                && !model.shown_assistant().busy
            {
                model.assistant_scroll = 0;
                if model.code_mode() {
                    let proposals = std::mem::take(&mut model.code_assistant.proposals);
                    model.code_assistant.clear();
                    model.code_assistant.proposals = proposals;
                    model.status_message = Some("Cleared the Code Mode conversation.".to_string());
                    effects.push(Effect::CodeClear);
                } else {
                    model.assistant.clear();
                    model.status_message = Some("Cleared the assistant conversation.".to_string());
                    effects.push(Effect::AssistantClear);
                }
            }
        }
        Msg::ToggleAssistantMode => crate::code_mode_view::toggle(model, &mut effects),
        Msg::ShowPermissionRequest => crate::code_mode_view::show_request(model),
        Msg::AnswerPermission { id, decision } => {
            crate::code_mode_view::press_answer(model, id, decision, &mut effects);
        }
        Msg::PermissionKey(decision) => {
            let now = model.card_clock.now();
            crate::code_mode_view::key_answer(model, decision, now, &mut effects);
        }
        Msg::ReviewCodeChanges => crate::code_mode_view::review_changes(model, &mut effects),
        Msg::NextPane => {
            model.focus = model.focus.next(model.nav_open, model.inspector_open);
        }
        Msg::PrevPane => {
            model.focus = model.focus.prev(model.nav_open, model.inspector_open);
        }
        Msg::MoveDown => match model.focus {
            FocusPane::Files => {
                if !model.nav_rows.is_empty() && model.nav_cursor + 1 < model.nav_rows.len() {
                    model.nav_cursor += 1;
                    maybe_request_selected_file(model, &mut effects);
                }
            }
            FocusPane::Diff => {
                if !model.diff_rows.is_empty() && model.diff_cursor + 1 < model.diff_rows.len() {
                    model.diff_cursor += 1;
                }
            }
            FocusPane::Inspector if model.inspector_tab == InspectorTab::AstSymbols => {
                model.symbols.move_cursor(1);
            }
            FocusPane::Inspector => {
                let len = inspector_len(model);
                if len > 0 && model.inspector_cursor + 1 < len {
                    model.inspector_cursor += 1;
                }
            }
        },
        Msg::MoveUp => match model.focus {
            FocusPane::Files => {
                if model.nav_cursor > 0 {
                    model.nav_cursor -= 1;
                    maybe_request_selected_file(model, &mut effects);
                }
            }
            FocusPane::Diff => {
                model.diff_cursor = model.diff_cursor.saturating_sub(1);
            }
            FocusPane::Inspector if model.inspector_tab == InspectorTab::AstSymbols => {
                model.symbols.move_cursor(-1);
            }
            FocusPane::Inspector => {
                model.inspector_cursor = model.inspector_cursor.saturating_sub(1);
            }
        },
        Msg::MoveLeft => match model.focus {
            FocusPane::Files => match model.nav_rows.get(model.nav_cursor).cloned() {
                Some(NavRow::GroupHeader {
                    bucket, collapsed, ..
                }) if !collapsed => {
                    model.collapsed_buckets.insert(bucket);
                    model.rebuild_nav_rows();
                }
                Some(NavRow::DirHeader {
                    dir_path,
                    collapsed,
                    parent_dir,
                    ..
                }) => if !collapsed {
                    model.collapsed_dirs.insert(dir_path);
                    model.rebuild_nav_rows();
                } else if let Some(parent) = parent_dir
                    && let Some(pos) = model.nav_rows.iter().position(
                        |r| matches!(r, NavRow::DirHeader { dir_path: dp, .. } if *dp == parent),
                    )
                {
                    model.nav_cursor = pos;
                },
                Some(NavRow::RepoFile {
                    parent_dir: Some(parent),
                    ..
                }) => {
                    if let Some(pos) = model.nav_rows.iter().position(
                        |r| matches!(r, NavRow::DirHeader { dir_path: dp, .. } if *dp == parent),
                    ) {
                        model.nav_cursor = pos;
                    }
                }
                _ => {}
            },
            FocusPane::Diff => {
                if model.nav_open {
                    model.focus = FocusPane::Files;
                }
            }
            FocusPane::Inspector => {
                model.focus = FocusPane::Diff;
            }
        },
        Msg::MoveRight => match model.focus {
            FocusPane::Files => match model.nav_rows.get(model.nav_cursor).cloned() {
                Some(NavRow::GroupHeader {
                    bucket, collapsed, ..
                }) if collapsed => {
                    model.collapsed_buckets.remove(&bucket);
                    model.rebuild_nav_rows();
                }
                Some(NavRow::DirHeader {
                    dir_path,
                    collapsed,
                    ..
                }) => {
                    if collapsed {
                        model.collapsed_dirs.remove(&dir_path);
                        model.rebuild_nav_rows();
                    } else if model.nav_cursor + 1 < model.nav_rows.len() {
                        model.nav_cursor += 1;
                        maybe_request_selected_file(model, &mut effects);
                    }
                }
                _ => {
                    maybe_request_selected_file(model, &mut effects);
                    model.focus = FocusPane::Diff;
                }
            },
            FocusPane::Diff => {
                if model.inspector_open {
                    model.focus = FocusPane::Inspector;
                }
            }
            FocusPane::Inspector => {}
        },
        Msg::JumpTop => match model.focus {
            FocusPane::Files => {
                model.nav_cursor = 0;
                maybe_request_selected_file(model, &mut effects);
            }
            FocusPane::Diff => {
                model.diff_cursor = 0;
                model.diff_scroll = 0;
            }
            FocusPane::Inspector if model.inspector_tab == InspectorTab::AstSymbols => {
                model.symbols.set_cursor(0);
            }
            FocusPane::Inspector => {
                model.inspector_cursor = 0;
            }
        },
        Msg::JumpBottom => match model.focus {
            FocusPane::Files => {
                if !model.nav_rows.is_empty() {
                    model.nav_cursor = model.nav_rows.len() - 1;
                    maybe_request_selected_file(model, &mut effects);
                }
            }
            FocusPane::Diff => {
                if !model.diff_rows.is_empty() {
                    model.diff_cursor = model.diff_rows.len() - 1;
                }
            }
            FocusPane::Inspector if model.inspector_tab == InspectorTab::AstSymbols => {
                model.symbols.set_cursor(usize::MAX);
            }
            FocusPane::Inspector => {
                let len = inspector_len(model);
                if len > 0 {
                    model.inspector_cursor = len - 1;
                }
            }
        },
        Msg::HalfPageDown(step) => {
            let step = step.max(1);
            match model.focus {
                FocusPane::Files => {
                    if !model.nav_rows.is_empty() {
                        model.nav_cursor = (model.nav_cursor + step).min(model.nav_rows.len() - 1);
                        maybe_request_selected_file(model, &mut effects);
                    }
                }
                FocusPane::Diff => {
                    if !model.diff_rows.is_empty() {
                        model.diff_cursor =
                            (model.diff_cursor + step).min(model.diff_rows.len() - 1);
                    }
                }
                FocusPane::Inspector if model.inspector_tab == InspectorTab::Assistant => {
                    if !crate::code_mode_view::scroll_request(model, step, true) {
                        model.assistant_scroll = model.assistant_scroll.saturating_sub(step);
                    }
                }
                FocusPane::Inspector if model.inspector_tab == InspectorTab::AstSymbols => {
                    model
                        .symbols
                        .move_cursor(step.min(isize::MAX as usize) as isize);
                }
                FocusPane::Inspector => {
                    let len = inspector_len(model);
                    if len > 0 {
                        model.inspector_cursor = (model.inspector_cursor + step).min(len - 1);
                    }
                }
            }
        }
        Msg::HalfPageUp(step) => {
            let step = step.max(1);
            match model.focus {
                FocusPane::Files => {
                    model.nav_cursor = model.nav_cursor.saturating_sub(step);
                    maybe_request_selected_file(model, &mut effects);
                }
                FocusPane::Diff => {
                    model.diff_cursor = model.diff_cursor.saturating_sub(step);
                }
                FocusPane::Inspector if model.inspector_tab == InspectorTab::Assistant => {
                    if !crate::code_mode_view::scroll_request(model, step, false) {
                        model.assistant_scroll = model.assistant_scroll.saturating_add(step);
                    }
                }
                FocusPane::Inspector if model.inspector_tab == InspectorTab::AstSymbols => {
                    model
                        .symbols
                        .move_cursor(-(step.min(isize::MAX as usize) as isize));
                }
                FocusPane::Inspector => {
                    model.inspector_cursor = model.inspector_cursor.saturating_sub(step);
                }
            }
        }
        Msg::NextHunk => {
            if let Some(next) = model
                .diff_rows
                .iter()
                .enumerate()
                .skip(model.diff_cursor + 1)
                .find_map(|(i, r)| matches!(r, DiffVisualRow::HunkHeader { .. }).then_some(i))
            {
                model.diff_cursor = next;
                model.diff_scroll = next.saturating_sub(2);
            }
        }
        Msg::PrevHunk => {
            if let Some(prev) = model
                .diff_rows
                .iter()
                .enumerate()
                .take(model.diff_cursor)
                .rev()
                .find_map(|(i, r)| matches!(r, DiffVisualRow::HunkHeader { .. }).then_some(i))
            {
                model.diff_cursor = prev;
                model.diff_scroll = prev.saturating_sub(2);
            }
        }
        Msg::GoToDefinition => {
            if model.has_nav_target() {
                let (side, line_opt) = model.current_cursor_line();
                let line = line_opt.unwrap_or(1);
                model.nav_seq += 1;
                effects.push(Effect::ResolveDefinition {
                    seq: model.nav_seq,
                    line,
                    col: None,
                    side,
                    peek_only: false,
                });
            }
        }
        Msg::PeekDefinition => {
            if model.has_nav_target() {
                let (side, line_opt) = model.current_cursor_line();
                let line = line_opt.unwrap_or(1);
                model.nav_seq += 1;
                effects.push(Effect::ResolveDefinition {
                    seq: model.nav_seq,
                    line,
                    col: None,
                    side,
                    peek_only: true,
                });
            }
        }
        Msg::JumpBack => {
            if let Some(current) = model.current_jump_location() {
                if let Some(prev) = model.jump_history.go_back(current) {
                    if prev.rev.as_deref() != model.target.range_head() {
                        model.status_message =
                            Some("The review changed since that position was saved.".to_string());
                        return effects;
                    }
                    model.restore_workspace_view(prev.view);
                    if prev.main_view_mode == MainViewMode::Source {
                        model.focused_path = Some(prev.path.clone());
                        model.file_seq += 1;
                        model.loading_file = true;
                        model.pending_jump = Some((
                            prev.path.clone(),
                            prev.line,
                            prev.side,
                            Some(prev.scroll_offset),
                        ));
                        let effect = match prev.source_rev.clone() {
                            Some(rev) => model.load_source_at_rev_effect(prev.path, rev),
                            None => model.load_source_effect(prev.path),
                        };
                        effects.push(effect);
                    } else {
                        navigate(
                            model,
                            prev.path,
                            (prev.line, prev.side),
                            Some(prev.scroll_offset),
                            false,
                            true,
                            &mut effects,
                        );
                    }
                } else {
                    model.status_message = Some("Jump history: at oldest location".to_string());
                }
            }
        }
        Msg::JumpForward => {
            if let Some(current) = model.current_jump_location() {
                if let Some(next) = model.jump_history.go_forward(current) {
                    if next.rev.as_deref() != model.target.range_head() {
                        model.status_message =
                            Some("The review changed since that position was saved.".to_string());
                        return effects;
                    }
                    model.restore_workspace_view(next.view);
                    if next.main_view_mode == MainViewMode::Source {
                        model.focused_path = Some(next.path.clone());
                        model.file_seq += 1;
                        model.loading_file = true;
                        model.pending_jump = Some((
                            next.path.clone(),
                            next.line,
                            next.side,
                            Some(next.scroll_offset),
                        ));
                        let effect = match next.source_rev.clone() {
                            Some(rev) => model.load_source_at_rev_effect(next.path, rev),
                            None => model.load_source_effect(next.path),
                        };
                        effects.push(effect);
                    } else {
                        navigate(
                            model,
                            next.path,
                            (next.line, next.side),
                            Some(next.scroll_offset),
                            false,
                            true,
                            &mut effects,
                        );
                    }
                } else {
                    model.status_message = Some("Jump history: at newest location".to_string());
                }
            }
        }
        Msg::SelectOrActivate => match model.focus {
            FocusPane::Files => match model.nav_rows.get(model.nav_cursor).cloned() {
                Some(NavRow::GroupHeader {
                    bucket, collapsed, ..
                }) => {
                    if collapsed {
                        model.collapsed_buckets.remove(&bucket);
                    } else {
                        model.collapsed_buckets.insert(bucket);
                    }
                    model.rebuild_nav_rows();
                }
                Some(NavRow::DirHeader {
                    dir_path,
                    collapsed,
                    ..
                }) => {
                    if collapsed {
                        model.collapsed_dirs.remove(&dir_path);
                    } else {
                        model.collapsed_dirs.insert(dir_path);
                    }
                    model.rebuild_nav_rows();
                }
                Some(NavRow::File { .. } | NavRow::RepoFile { .. }) => {
                    maybe_request_selected_file(model, &mut effects);
                    model.focus = FocusPane::Diff;
                }
                None => {}
            },
            FocusPane::Diff => {
                // With the blame gutter showing, `Enter` on a blamed line opens its commit.
                let line = model.current_cursor_line().1.unwrap_or(1);
                if model.view() == WorkspaceView::Repo
                    && model.main_view_mode == MainViewMode::Source
                    && model.history.inspector.is_none()
                    && model.blame.shown
                    && model
                        .blame
                        .file
                        .as_ref()
                        .and_then(|file| file.at(line))
                        .is_some_and(|blamed| blamed.commit.is_some())
                {
                    return crate::blame_view::update(
                        model,
                        crate::blame_view::BlameMsg::OpenCommit,
                    );
                }
                if let Some(DiffVisualRow::ExpandGap { gap_index, .. }) =
                    model.diff_rows.get(model.diff_cursor).cloned()
                {
                    *model.diff_opts.expanded_gaps.entry(gap_index).or_insert(0) += 20;
                    if let Some(focused) = &model.focused {
                        model.file_seq += 1;
                        effects.push(model.load_file_effect(focused.stat.clone()));
                    }
                }
            }
            FocusPane::Inspector => match model.inspector_tab {
                InspectorTab::AstSymbols => {
                    crate::symbols_view::activate(model, &mut effects);
                }
                InspectorTab::Comments => {
                    if let Some(comment) = model.selected_tab_comment().cloned() {
                        jump_to_comment(model, &comment, &mut effects);
                    } else if let Some(id) = model
                        .selected_thread()
                        .and_then(|index| model.pr_threads().get(index))
                        .map(|t| t.id.clone())
                    {
                        jump_to_thread(model, &id, &mut effects);
                    }
                }
                InspectorTab::Assistant => {
                    let mut cursor = model.inspector_cursor;
                    if model.files_chip().is_some() {
                        if cursor == 0 {
                            crate::code_mode_view::review_changes(model, &mut effects);
                            return effects;
                        }
                        cursor -= 1;
                    }
                    if model.changes_loading && cursor < model.shown_assistant().proposals.len() {
                        // Whether the draft's file is a change is not known yet.
                        model.status_message = Some(
                            "The changes are still being listed. Accept the draft when they are."
                                .to_string(),
                        );
                    } else if model.is_read_only_browse() {
                        model.status_message =
                            Some(glintdiff_core::refs::BROWSE_WRITE_REFUSAL.to_string());
                    } else if let Some(proposal) = model.shown_assistant().proposals.get(cursor) {
                        // A draft whose file the review no longer changes becomes no comment.
                        let line = proposal.start_line.map(|_| proposal.side);
                        let refusal = model
                            .new_comment_refusal(proposal.path.as_deref())
                            .or_else(|| line_refusal(model, proposal.path.as_deref(), line));
                        match refusal {
                            Some(refusal) => model.status_message = Some(refusal),
                            None => effects.push(Effect::AcceptProposal { id: proposal.id }),
                        }
                    } else if let Some(citation) = model
                        .assistant_citations()
                        .into_iter()
                        .nth(cursor - model.shown_assistant().proposals.len())
                    {
                        navigate_to_location(
                            model,
                            citation.path,
                            citation.line,
                            DiffSide::New,
                            None,
                            true,
                            &mut effects,
                        );
                    }
                }
                InspectorTab::PrAndIssues => {
                    let item = model.focused_pr_tab_item();
                    if let Some((label, url)) = model.focused_reference() {
                        match url {
                            Some(url) => effects.push(Effect::OpenUrl(url)),
                            None if matches!(item, Some(PrTabItem::Discussion(_))) => {
                                model.status_message =
                                    Some(format!("{label}: GitHub gave no link to it."));
                            }
                            None => {
                                model.status_message = Some(format!(
                                    "{label} has no link. Add a pattern for its prefix with \
                                     `glintdiff autolink add`."
                                ));
                            }
                        }
                    } else if let Some(PrTabItem::Thread(thread_idx)) = item
                        && let Some(thread) = model
                            .external
                            .pull_request
                            .as_ref()
                            .and_then(|pr| pr.threads.get(thread_idx))
                            .map(|t| t.id.clone())
                    {
                        jump_to_thread(model, &thread, &mut effects);
                    }
                }
                InspectorTab::FileInfo => {
                    crate::history_view::dossier_activate(model, &mut effects)
                }
            },
        },
        Msg::ToggleFileReviewed => model.mark_shown_file(
            |status| match status {
                DerivedStatus::Reviewed => ReviewStatus::Unreviewed,
                _ => ReviewStatus::Reviewed,
            },
            &mut effects,
        ),
        Msg::CycleFileStatus => model.mark_shown_file(
            |status| {
                match status {
                    DerivedStatus::Unreviewed | DerivedStatus::Stale => ReviewStatus::Unreviewed,
                    DerivedStatus::Reviewed => ReviewStatus::Reviewed,
                    DerivedStatus::Flagged => ReviewStatus::Flagged,
                    DerivedStatus::Question => ReviewStatus::Question,
                }
                .next()
            },
            &mut effects,
        ),
        Msg::ToggleHunkReviewed
            if model.focus == FocusPane::Inspector
                && model.inspector_tab == InspectorTab::Assistant =>
        {
            // In the assistant tab, `x` dismisses the selected draft comment.
            if let Some(proposal) = model.assistant.proposals.get(model.inspector_cursor) {
                effects.push(Effect::DismissProposal { id: proposal.id });
            }
        }
        Msg::ToggleHunkReviewed => {
            if model.switching_review {
                model.status_message = Some("Switching to the commit…".to_string());
                return effects;
            }
            if let (Some(focused), Some(h_idx)) = (&model.focused, model.current_hunk_index()) {
                let cur = focused
                    .hunk_statuses
                    .get(h_idx)
                    .copied()
                    .unwrap_or(DerivedStatus::Unreviewed);
                let next = if cur == DerivedStatus::Reviewed {
                    ReviewStatus::Unreviewed
                } else {
                    ReviewStatus::Reviewed
                };
                effects.push(Effect::PersistHunkStatus {
                    stat: focused.stat.clone(),
                    hunk_index: h_idx,
                    status: next,
                });
            }
        }
        Msg::FlagHunk => {
            if let (Some(focused), Some(h_idx)) = (&model.focused, model.current_hunk_index()) {
                effects.push(Effect::PersistHunkStatus {
                    stat: focused.stat.clone(),
                    hunk_index: h_idx,
                    status: ReviewStatus::Flagged,
                });
            }
        }
        Msg::CycleDiffLayout => {
            model.diff_layout = model.diff_layout.next();
            model.rebuild_diff_rows();
        }
        Msg::ToggleIgnoreWhitespace => {
            model.diff_opts.ignore_whitespace = !model.diff_opts.ignore_whitespace;
            if model.view() == WorkspaceView::Repo {
                // Repo View reads one text: the source is read again, so its gutter marks
                // the lines the options now call changed.
                if let Some(source) = &model.source_view {
                    model.file_seq += 1;
                    model.loading_file = true;
                    effects.push(model.load_source_effect(source.path.clone()));
                }
            } else if let Some(focused) = &model.focused {
                model.file_seq += 1;
                effects.push(model.load_file_effect(focused.stat.clone()));
            }
        }
        Msg::ToggleSoftWrap => {
            model.soft_wrap = !model.soft_wrap;
        }
        Msg::ExpandContext20 => {
            if model.view() == WorkspaceView::Repo {
                model.status_message =
                    Some(glintdiff_core::workspace_view::CONTEXT_IN_REPO_VIEW_MESSAGE.to_string());
                return effects;
            }
            let gap_idx = match model.diff_rows.get(model.diff_cursor) {
                Some(DiffVisualRow::ExpandGap { gap_index, .. }) => *gap_index,
                _ => model.current_hunk_index().unwrap_or(0),
            };
            *model.diff_opts.expanded_gaps.entry(gap_idx).or_insert(0) += 20;
            if let Some(focused) = &model.focused {
                model.file_seq += 1;
                effects.push(model.load_file_effect(focused.stat.clone()));
            }
        }
        Msg::ToggleFullFileContext => {
            if model.view() == WorkspaceView::Repo {
                model.status_message =
                    Some(glintdiff_core::workspace_view::CONTEXT_IN_REPO_VIEW_MESSAGE.to_string());
                return effects;
            }
            model.diff_opts.expand_all_context = !model.diff_opts.expand_all_context;
            if let Some(focused) = &model.focused {
                model.file_seq += 1;
                effects.push(model.load_file_effect(focused.stat.clone()));
            }
        }
        Msg::ForceLoadLargeFile => {
            // A binary file has no text to load: reading it whole would show nothing more.
            let binary = if model.main_view_mode == MainViewMode::Source {
                model
                    .source_view
                    .as_ref()
                    .is_some_and(|sv| sv.blob.is_binary)
            } else {
                model.focused.as_ref().is_some_and(|f| f.diff.is_binary)
            };
            if binary {
                model.status_message = Some("Binary file: there is no text to load.".to_string());
            } else if model.main_view_mode == MainViewMode::Source {
                if let Some(sv) = &model.source_view
                    && sv.blob.truncated
                {
                    // For this file from here on, not for this one load.
                    model.whole_files.ask(&sv.path);
                    model.file_seq += 1;
                    model.loading_file = true;
                    effects.push(model.load_source_effect(sv.path.clone()));
                }
            } else if let Some(focused) = &model.focused
                && focused.diff.truncated
            {
                model.whole_files.ask(&focused.stat.path);
                model.file_seq += 1;
                model.loading_file = true;
                effects.push(model.load_file_effect(focused.stat.clone()));
            }
        }
        Msg::CycleNavMode => {
            model.nav_mode = model.nav_mode.next();
            model.rebuild_nav_rows();
        }
        Msg::ToggleNavScope => {
            if model.view() == WorkspaceView::Repo {
                return effects;
            }
            model.nav_scope = model.nav_scope.toggle();
            if model.nav_scope == NavScope::AllFiles {
                model.ensure_repo_files(&mut effects);
            }
            model.rebuild_nav_rows();
        }
        Msg::ToggleDiffSource if model.shows_submodule_pointer() => {
            model.status_message =
                Some("A submodule has no file to show: only its pointer changed.".to_string());
        }
        Msg::ToggleDiffSource => {
            if let Some(path) = model.focused_path.clone() {
                match model.main_view_mode {
                    MainViewMode::Diff => {
                        model.file_seq += 1;
                        model.loading_file = true;
                        effects.push(model.load_source_effect(path));
                    }
                    MainViewMode::Source => {
                        if let Some(entry) =
                            model.entries.iter().find(|e| e.stat.path == path).cloned()
                        {
                            model.file_seq += 1;
                            model.loading_file = true;
                            effects.push(model.load_file_effect(entry.stat));
                        } else {
                            model.status_message =
                                Some("File is unchanged in active diff target.".to_string());
                        }
                    }
                }
            }
        }
        Msg::ToggleFilterUnreviewed => {
            model.nav_filter = if model.nav_filter == NavFilter::UnreviewedOnly {
                NavFilter::All
            } else {
                NavFilter::UnreviewedOnly
            };
            model.rebuild_nav_rows();
        }
        Msg::ToggleFilterFlagged => {
            model.nav_filter = if model.nav_filter == NavFilter::FlaggedOrStaleOnly {
                NavFilter::All
            } else {
                NavFilter::FlaggedOrStaleOnly
            };
            model.rebuild_nav_rows();
        }
        Msg::OpenCommentComposer
            if model.selected_thread().is_some() && model.thread_actions.running().is_some() =>
        {
            model.status_message = Some(RUNNING_MESSAGE.to_string());
        }
        Msg::OpenCommentComposer if model.selected_thread().is_some() => {
            if let Some(thread) = model
                .selected_thread()
                .and_then(|index| model.pr_threads().get(index))
            {
                let thread_id = thread.id.clone();
                let body = model
                    .thread_actions
                    .kept_reply(&thread_id)
                    .unwrap_or_default()
                    .to_string();
                model.overlay = Overlay::ThreadReply { thread_id, body };
            }
        }
        // A comment published to GitHub is replied to in its thread there.
        Msg::OpenCommentComposer if model.selected_published_comment().is_some() => {
            let id = model.selected_published_comment().map(|c| c.id);
            match id
                .and_then(|id| model.published_thread(id))
                .map(|t| t.id.clone())
            {
                None => {
                    let pr = model.external.pull_request.as_ref();
                    let reviews = pr.map_or(&[][..], |pr| &pr.discussion.reviews);
                    let comment = model.selected_published_comment();
                    model.status_message = comment.map(|comment| {
                        review_threads::no_thread_message(comment, reviews).to_string()
                    });
                }
                Some(_) if model.thread_actions.running().is_some() => {
                    model.status_message = Some(RUNNING_MESSAGE.to_string());
                }
                Some(thread_id) => {
                    let body = model
                        .thread_actions
                        .kept_reply(&thread_id)
                        .unwrap_or_default()
                        .to_string();
                    model.overlay = Overlay::ThreadReply { thread_id, body };
                }
            }
        }
        Msg::OpenCommentComposer => {
            if model.view() == WorkspaceView::Repo {
                model.status_message = Some(
                    if model.is_read_only_browse() {
                        glintdiff_core::refs::BROWSE_WRITE_REFUSAL
                    } else {
                        glintdiff_core::workspace_view::REPO_VIEW_COMMENT_REFUSAL
                    }
                    .to_string(),
                );
                return effects;
            }
            let path = model.focused_path.clone();
            // The line and the hunk are of the file in the pane. While the selected file is
            // another one, they would anchor the comment in a file the rows are not of. Nor are
            // they the review's while the pane still shows the version of another commit or of
            // a ref that was browsed.
            let read_for = model.shown_as.as_ref().map(|(_, target)| target);
            let other_commit = model.main_view_mode == MainViewMode::Source
                && (model.source_rev.is_some() || read_for.is_some_and(|t| *t != model.target));
            if let Some(selected) = &path
                && (other_commit || model.shown_path() != Some(selected.as_str()))
            {
                model.status_message = Some(if model.loading_file {
                    format!("Still loading {selected}.")
                } else {
                    format!("{selected} is not loaded.")
                });
                return effects;
            }
            // Only a file the review changes takes a new comment; browsing the rest of the
            // repository (All files) stays read-only.
            if let Some(refusal) = model.new_comment_refusal(path.as_deref()) {
                model.status_message = Some(refusal);
                return effects;
            }
            let (side, start_line, hunk_idx) = model.comment_anchor();
            if let Some(refusal) = line_refusal(model, path.as_deref(), start_line.map(|_| side)) {
                model.status_message = Some(refusal);
                return effects;
            }
            let hunk_hash = hunk_idx.and_then(|idx| {
                model
                    .focused
                    .as_ref()
                    .and_then(|f| f.diff.hunks.get(idx))
                    .map(|h| h.hunk_hash.clone())
            });
            let snippet = hunk_idx.and_then(|idx| {
                model
                    .focused
                    .as_ref()
                    .and_then(|f| f.diff.snippet_for_hunk(idx, 6))
            });
            let anchor_kind = if path.is_none() {
                AnchorKind::Branch
            } else if start_line.is_some() {
                AnchorKind::Line
            } else if hunk_hash.is_some() {
                AnchorKind::Hunk
            } else {
                AnchorKind::File
            };
            model.overlay = Overlay::CommentComposer {
                path,
                anchor_kind,
                side,
                start_line,
                hunk_hash,
                snippet,
                label: LabelPick::default(),
                body: String::new(),
                editing: None,
            };
        }
        Msg::EditSelectedComment if model.selected_thread().is_some() => {
            model.status_message = Some(review_threads::ON_GITHUB_MESSAGE.to_string());
        }
        Msg::ToggleCommentFold if model.selected_thread().is_some() => {
            if let Some(thread) = model
                .selected_thread()
                .and_then(|index| model.pr_threads().get(index))
                .cloned()
            {
                model.thread_folds.toggle(&thread);
                if model.focused.is_some() && model.main_view_mode == MainViewMode::Diff {
                    model.rebuild_diff_rows_keeping_place();
                }
            }
        }
        // Without threads from GitHub there is nothing to pick between, and no chip that
        // shows what was picked: `H` does nothing.
        Msg::CycleCommentFilter if model.github_thread_count() == 0 => {}
        Msg::CycleCommentFilter => {
            let next = model.comment_list().filter.next();
            set_comment_filter(model, next);
        }
        Msg::SetCommentFilter(filter) => set_comment_filter(model, filter),
        Msg::EditSelectedComment => match model.comment_to_edit() {
            Some(comment) if comment.github_comment_id.is_some() => {
                model.status_message = Some(PUBLISHED_LOCK_STATUS.to_string());
            }
            Some(comment) => {
                let label =
                    LabelPick::for_edit(&comment.label, comment.blocking, &model.comment_labels);
                model.overlay = Overlay::CommentComposer {
                    path: comment.path.clone(),
                    anchor_kind: comment.anchor_kind,
                    side: comment.side,
                    start_line: comment.start_line,
                    hunk_hash: comment.hunk_hash.clone(),
                    snippet: comment.snippet.clone(),
                    label,
                    body: comment.body.clone(),
                    editing: Some(comment.id),
                };
            }
            None => model.status_message = Some(EDIT_KEY_HINT.to_string()),
        },
        Msg::ToggleCommentFold => match model
            .comment_to_edit()
            .map(|c| (c.id, comment_fold::toggled(c)))
        {
            Some((comment_id, collapsed)) => {
                model.set_comment_fold(comment_id, collapsed);
                effects.push(Effect::StoreCommentFold {
                    comment_id,
                    collapsed,
                });
            }
            None => model.status_message = Some(FOLD_KEY_HINT.to_string()),
        },
        Msg::OpenModeSwitcher => {
            let options = mode_switcher_options(model);
            let selected = options
                .iter()
                .position(|(_, t)| t == &model.target)
                .unwrap_or(0);
            model.overlay = Overlay::ModeSwitcher { selected, options };
        }
        Msg::OpenPullRequestPrompt => {
            // In a pull request review the prompt starts with that pull request, so opening
            // it again (which fetches its new commits) is `#` and Enter.
            let input = if model.target.is_checked_out() {
                String::new()
            } else {
                reopen_reference(model.external.pull_request.as_ref()).unwrap_or_default()
            };
            model.queue.cancel_open();
            model.overlay = Overlay::OpenPullRequest {
                input,
                error: None,
                fetching: None,
                repository: None,
                confirmed: false,
            };
        }
        Msg::OpenReviewQueue => {
            model.overlay = Overlay::ReviewQueue;
            let shown = model.queue.shown(&model.config.review_queue);
            for effect in shown {
                apply_queue_effect(model, effect, &mut effects);
            }
        }
        Msg::OpenWorktreeSwitcher => {
            // The list is local and cheap to read again: a worktree added since the last one
            // is in it, and one removed is gone.
            model.worktrees_seq += 1;
            model.worktrees_loading = true;
            model.worktrees_error = None;
            effects.push(Effect::ListWorktrees {
                seq: model.worktrees_seq,
            });
            let selected = model
                .worktrees
                .iter()
                .position(|worktree| worktree.is_current)
                .unwrap_or(0);
            model.overlay = Overlay::WorktreeSwitcher { selected };
        }
        // The queue shows the row it goes to, so the lookup, the question about unsaved text
        // and what went wrong are seen where they are with `Enter`. Nothing is fetched to
        // show it: no host is asked.
        Msg::NextInReviewQueue => match model.queue.next_in_queue(&model.config.review_queue) {
            Ok((queue_effects, sentence)) => {
                model.overlay = Overlay::ReviewQueue;
                model.status_message = Some(sentence);
                for effect in queue_effects {
                    apply_queue_effect(model, effect, &mut effects);
                }
            }
            Err(sentence) => model.status_message = Some(sentence),
        },
        // On the list of the AST Symbols tab `/` filters that list instead.
        Msg::OpenFuzzyJump if model.symbol_list_focused() => {
            crate::symbols_view::update_filter(model, SymbolFilterMsg::Focus, &mut effects);
        }
        Msg::SymbolFilter(filter_msg) => {
            crate::symbols_view::update_filter(model, filter_msg, &mut effects);
        }
        Msg::OpenFuzzyJump => {
            let items = model.build_fuzzy_items("");
            model.overlay = Overlay::FuzzyJump {
                query: String::new(),
                selected: 0,
                items,
            };
        }
        Msg::OpenRepoSearch => model.open_repo_search(),
        Msg::OpenReferences => model.open_references(&mut effects),
        Msg::OpenFindInFile => model.open_find_in_file(),
        Msg::OpenTreeFilters => {
            if model.view() == WorkspaceView::Repo {
                model.tree_filter_row = TreeFilterRow::default();
                model.overlay = Overlay::TreeFilters;
            } else {
                model.status_message = Some(
                    "Repo View's file filters are there: press \\ or gv to show it.".to_string(),
                );
            }
        }
        Msg::SearchEvent { seq, event } => {
            let open = matches!(
                model.overlay,
                Overlay::RepositorySearch | Overlay::References
            );
            if open && let Some(search) = &mut model.search {
                search.apply(seq, event);
            }
        }
        Msg::ToggleSearchCase => {
            if model.overlay == Overlay::FindInFile {
                if let Some(find) = &mut model.find {
                    find.query.options.case_sensitive = !find.query.options.case_sensitive;
                }
                model.recompute_find(false);
            } else if let Some(search) = &mut model.search
                && let Some(mut query) = search.query().cloned()
            {
                query.options.case_sensitive = !query.options.case_sensitive;
                search.set_query(query);
                effects.push(Effect::CancelSearch);
            }
        }
        Msg::ToggleSearchRegex => {
            if model.overlay == Overlay::FindInFile {
                if let Some(find) = &mut model.find {
                    find.query.options.regex = !find.query.options.regex;
                }
                model.recompute_find(false);
            } else if let Some(search) = &mut model.search
                && let Some(mut query) = search.query().cloned()
            {
                query.options.regex = !query.options.regex;
                search.set_query(query);
                effects.push(Effect::CancelSearch);
            }
        }
        Msg::OpenThemePicker => {
            let auto_target = if model.terminal_dark { "dark" } else { "light" };
            let mut options = vec![(
                "auto".to_string(),
                format!("Auto (Terminal -> {auto_target})"),
            )];
            for t in model.theme_registry.list() {
                options.push((
                    t.id.clone(),
                    format!("{} [{}]", t.label, t.appearance.label()),
                ));
            }
            let current_norm = model.theme_spec.trim().to_ascii_lowercase();
            let selected = options
                .iter()
                .position(|(id, _)| id == &current_norm || id == &model.theme.id)
                .unwrap_or(0);
            model.overlay = Overlay::ThemePicker {
                selected,
                previous_spec: model.theme_spec.clone(),
                options,
            };
        }
        Msg::OpenSettings => {
            let mut st = SettingsOverlayState::from_model(model);
            // The `AI` tab says Code Mode needs another agent: Settings opens where that is set.
            if crate::code_mode_view::agent_note(model).is_some() {
                st.section = SettingsSection::Assistant;
            }
            model.overlay = Overlay::Settings(Box::new(st));
            effects.push(Effect::LoadPatterns);
            effects.push(Effect::LoadTrusted { opening: true });
        }
        Msg::OpenAssistantSettings => {
            let mut st = SettingsOverlayState::from_model(model);
            st.section = SettingsSection::Assistant;
            model.overlay = Overlay::Settings(Box::new(st));
            effects.push(Effect::LoadPatterns);
            effects.push(Effect::LoadTrusted { opening: true });
        }
        Msg::OpenInEditor if model.shows_submodule_path() => {
            model.status_message =
                Some("A submodule has no file to open in an editor.".to_string());
        }
        Msg::OpenInEditor => {
            if let Some(ref rel) = model.focused_path {
                let (_, line) = model.current_cursor_line();
                effects.push(Effect::OpenInEditor {
                    path: model.context.workdir.join(rel),
                    line: line.unwrap_or(1),
                });
            }
        }
        Msg::RequestReload => {
            model.reload_seq += 1;
            model.reading.ask_to_reread();
            model.dirty_banner = false;
            model.status_message = Some("Reloading repository...".to_string());
            effects.push(Effect::RequestReload);
            // A ref can be moved by another program while the review is open.
            if model.branches_shown() || !model.branches.refs.is_empty() {
                effects.push(model.branches.request_refs());
            }
        }
        Msg::SyncExternal => {
            model.syncing_external = true;
            if model.view() == WorkspaceView::Review {
                show_inspector_tab(model, InspectorTab::PrAndIssues);
            }
            // The footer says the sync is on its way for as long as it is.
            model.status_message = None;
            effects.push(Effect::SyncExternal);
        }
        Msg::OpenPublishReview => {
            if model.is_read_only_browse() {
                model.status_message = Some(glintdiff_core::refs::BROWSE_WRITE_REFUSAL.to_string());
                return effects;
            }
            if model.publishing_review.is_some() {
                model.status_message = Some("A review is already being published.".to_string());
            } else if !open_publish_dialog(model) {
                let none = without_pull_request(&model.context, &model.target);
                model.status_message = none.or_else(|| {
                    Some("No cached PR for this branch — press S to sync GitHub PR first.".into())
                });
            }
        }
        Msg::ResolveSelectedComment | Msg::ReopenSelectedComment
            if model.selected_thread().is_some() =>
        {
            let action = if matches!(msg, Msg::ResolveSelectedComment) {
                ThreadAction::Resolve
            } else {
                ThreadAction::Reopen
            };
            if let Some(thread) = model
                .selected_thread()
                .and_then(|index| model.pr_threads().get(index))
                .cloned()
            {
                ask_thread_action(model, &thread, action);
            }
        }
        Msg::ResolveSelectedComment | Msg::ReopenSelectedComment => {
            let resolve = matches!(msg, Msg::ResolveSelectedComment);
            // Any comment under the Comments tab's cursor; in the diff, the card of a comment
            // published to GitHub, whose thread there the key also acts on.
            let target = if model.focus == FocusPane::Inspector
                && model.inspector_tab == InspectorTab::Comments
            {
                model.selected_tab_comment()
            } else {
                model.selected_published_comment()
            };
            if let Some(c) = target {
                let comment_id = c.id;
                // Already so here (resolved before its thread on GitHub was read): only
                // GitHub is left to follow.
                if resolve && c.state != CommentState::Resolved {
                    effects.push(Effect::ResolveComment { comment_id });
                } else if !resolve && c.state != CommentState::Open {
                    effects.push(Effect::ReopenComment { comment_id });
                }
                let action = if resolve {
                    ThreadAction::Resolve
                } else {
                    ThreadAction::Reopen
                };
                follow_published(model, comment_id, action);
            }
        }
        Msg::CopyLink
            if model.focused_reference().is_none()
                && model.selected_published_comment().is_some() =>
        {
            let link = model
                .selected_published_comment()
                .and_then(|c| review_threads::published_link(c, model.published_thread(c.id)));
            match link {
                Some(url) => effects.push(Effect::CopyText(url)),
                None => {
                    model.status_message = Some("GitHub gave no link to this comment.".to_string());
                }
            }
        }
        Msg::CopyLink => match model.focused_reference() {
            Some((_, Some(url))) => effects.push(Effect::CopyText(url)),
            Some((label, None)) => {
                model.status_message = Some(format!("{label} has no link to copy."));
            }
            None => model.status_message = Some(REFERENCE_KEY_HINT.to_string()),
        },
        Msg::PinIssue => match model.focused_pr_tab_item() {
            Some(PrTabItem::Issue(idx)) => {
                let rows = model.external.issue_rows();
                if let Some(row) = rows.get(idx) {
                    let pin = if row.pinned {
                        IssuePin::Auto
                    } else {
                        IssuePin::Pinned(row.key.to_string())
                    };
                    model.status_message = Some(match &pin {
                        IssuePin::Pinned(key) => format!("Pinned {key} as the primary issue."),
                        _ => "Primary issue is deduced again.".to_string(),
                    });
                    effects.push(Effect::SetIssuePin(pin));
                }
            }
            _ => model.status_message = Some(REFERENCE_KEY_HINT.to_string()),
        },
        Msg::ClearIssue => {
            if model.focus == FocusPane::Inspector
                && model.inspector_tab == InspectorTab::PrAndIssues
            {
                let pin = if model.external.issue_pin == IssuePin::Cleared {
                    IssuePin::Auto
                } else {
                    IssuePin::Cleared
                };
                model.status_message = Some(match pin {
                    IssuePin::Cleared => "This review has no primary issue now.".to_string(),
                    _ => "Primary issue is deduced again.".to_string(),
                });
                effects.push(Effect::SetIssuePin(pin));
            } else {
                model.status_message = Some(REFERENCE_KEY_HINT.to_string());
            }
        }
        _ => {}
    }

    effects
}

/// Shows `tab` in the side panel and opens the panel when it is hidden. The keyboard stays
/// with the pane that has it, as it does for `]`.
fn show_inspector_tab(model: &mut AppModel, tab: InspectorTab) {
    let tab = tab.or_default_for(model.view());
    model.inspector_open = true;
    if model.inspector_tab != tab {
        model.inspector_tab = tab;
        model.inspector_cursor = 0;
    }
}

/// Answers a message of the Review Queue. Its events and the clone it looked up arrive also
/// while the overlay is closed: they change only the queue's state.
fn queue_update(model: &mut AppModel, msg: QueueMsg) -> Vec<Effect> {
    let mut effects = Vec::new();
    let shown = model.overlay == Overlay::ReviewQueue;
    // Keys and clicks mean something only while the queue is shown.
    if !shown
        && !matches!(
            msg,
            QueueMsg::Event { .. } | QueueMsg::Found { .. } | QueueMsg::Detail(_)
        )
    {
        return effects;
    }
    let detail = matches!(msg, QueueMsg::Detail(_));
    let queue_effects = model.queue.handle(msg, &model.config.review_queue);
    for effect in queue_effects {
        apply_queue_effect(model, effect, &mut effects);
    }
    // A queue that is not on screen (left by this message, or closed before an answer came)
    // reads no details: what it asked for is dropped and asked again when it is shown.
    if model.overlay != Overlay::ReviewQueue {
        let before = effects.len();
        effects.retain(|effect| !matches!(effect, Effect::ReadQueueDetail(_)));
        if effects.len() != before {
            model.queue.details.cancel_loading();
        }
    }
    if detail {
        share_host_holds(model);
    }
    effects
}

/// Tells the link cards about a host the queue's details found out of reach, and the details
/// about one the link cards found signed out or out of reach
/// ([`glintdiff_core::link_preview::HostHold`]).
fn share_host_holds(model: &mut AppModel) {
    let to_details = model.link_card.previews.take_holds();
    let wall = model.queue.clock.now();
    for hold in &to_details {
        model.queue.details.hold(hold, wall);
    }
    let now = std::time::Instant::now();
    for hold in model.queue.details.take_holds() {
        model.link_card.previews.hold(&hold, now);
    }
}

/// Carries out what the queue asked for: the runs, the snapshot and the lookup become effects
/// for the runtime, opening a row goes through the open-pull-request path.
fn apply_queue_effect(model: &mut AppModel, effect: QueueEffect, effects: &mut Vec<Effect>) {
    match effect {
        QueueEffect::StartRun(request) => effects.push(Effect::StartQueueRun(request)),
        QueueEffect::StartLocal(request) => effects.push(Effect::StartQueueLocal(request)),
        QueueEffect::SaveSnapshot => effects.push(Effect::SaveQueueSnapshot),
        QueueEffect::SaveSnoozes => effects.push(Effect::SaveQueueSnoozes),
        QueueEffect::FindRepository(key) => effects.push(Effect::FindQueueRepository(key)),
        // On only once the settings file says so: see `Msg::QueueTurnedOn`.
        QueueEffect::TurnOn => effects.push(Effect::TurnQueueOn),
        QueueEffect::SaveView(form) => effects.push(Effect::SaveQueueView(Box::new(form))),
        // The views are a setting: Settings opens on them, and the queue is left.
        QueueEffect::EditViews => {
            leave_queue(model, effects);
            let mut st = SettingsOverlayState::from_model(model);
            st.show_queue_views();
            model.overlay = Overlay::Settings(Box::new(st));
            effects.push(Effect::LoadPatterns);
            effects.push(Effect::LoadTrusted { opening: true });
        }
        QueueEffect::ReadDetail(request) => effects.push(Effect::ReadQueueDetail(request)),
        QueueEffect::Close => {
            model.overlay = Overlay::None;
            leave_queue(model, effects);
        }
        QueueEffect::Open {
            key,
            clone,
            confirmed,
        } => open_queue_row(model, key, clone, confirmed, effects),
    }
}

/// The queue is no longer shown: its runs stop, and what they listed is kept.
fn leave_queue(model: &mut AppModel, effects: &mut Vec<Effect>) {
    model.queue.looking_up = None;
    model.queue.confirm = None;
    model.queue.snooze = None;
    model.queue.detail_focus = false;
    model.queue.queue.cancel_refresh();
    // The reading of details stops with the runs: what was on its way is asked again.
    model.queue.details.cancel_loading();
    effects.push(Effect::StopQueueRuns);
    if std::mem::take(&mut model.queue.snapshot_dirty) {
        effects.push(Effect::SaveQueueSnapshot);
    }
}

/// Opens the pull request of a queue row found in `clone`. In the repository open, that is the
/// "Open pull request" prompt's path; in another repository the pull request is fetched there
/// and the app switches to it, after asking when text of this review would be lost.
fn open_queue_row(
    model: &mut AppModel,
    key: QueueItemKey,
    clone: PathBuf,
    confirmed: bool,
    effects: &mut Vec<Effect>,
) {
    let elsewhere = clone != model.context.workdir;
    if elsewhere && !confirmed {
        let drafts = model.unsaved_drafts();
        if !drafts.is_empty() {
            model.queue.ask_before_open(key, clone, drafts);
            return;
        }
    }
    leave_queue(model, effects);
    let reference = key.reference();
    model.queue.begin_open(key, clone.clone());
    let repository = elsewhere.then_some(clone);
    model.overlay = Overlay::OpenPullRequest {
        input: reference.to_string(),
        error: None,
        fetching: Some(reference.to_string()),
        repository: repository.clone(),
        confirmed: confirmed && elsewhere,
    };
    effects.push(Effect::OpenPullRequest {
        reference,
        repository,
    });
}

/// The help overlay's keys: the list scrolls, and nothing else reacts.
fn handle_help_overlay(model: &mut AppModel, msg: Msg) -> Vec<Effect> {
    let max = model.help_scroll_max;
    let Overlay::Help { scroll } = &mut model.overlay else {
        return Vec::new();
    };
    // A key acts on the offset that is on screen: a terminal that grew since the last frame
    // leaves the stored offset past what the list can show.
    *scroll = (*scroll).min(max);
    match msg {
        Msg::OverlayCancel | Msg::ToggleHelp | Msg::Quit | Msg::OverlayConfirm => {
            model.overlay = Overlay::None;
        }
        Msg::MoveDown => *scroll = (*scroll + 1).min(max),
        Msg::MoveUp => *scroll = scroll.saturating_sub(1),
        Msg::HalfPageDown(step) => *scroll = (*scroll + step).min(max),
        Msg::HalfPageUp(step) => *scroll = scroll.saturating_sub(step),
        Msg::JumpTop => *scroll = 0,
        Msg::JumpBottom => *scroll = max,
        _ => {}
    }
    Vec::new()
}

/// The keys of the search, references, find and tree filter dialogs. Their state lives in the
/// model (`search`, `find`, `tree_filters`), so the dialogs themselves hold no fields.
fn handle_search_overlay(model: &mut AppModel, msg: Msg) -> Vec<Effect> {
    let mut effects = Vec::new();
    // The run's events and the two query settings are the dialog's own state, whichever of the
    // four dialogs is open.
    match msg {
        Msg::SearchEvent { seq, event } => {
            if let Some(search) = &mut model.search {
                search.apply(seq, event);
            }
            return effects;
        }
        Msg::ToggleSearchCase | Msg::ToggleSearchRegex => {
            let case = matches!(msg, Msg::ToggleSearchCase);
            if model.overlay == Overlay::FindInFile {
                if let Some(find) = &mut model.find {
                    if case {
                        find.query.options.case_sensitive = !find.query.options.case_sensitive;
                    } else {
                        find.query.options.regex = !find.query.options.regex;
                    }
                }
                model.recompute_find(false);
            } else if let Some(search) = &mut model.search
                && let Some(mut query) = search.query().cloned()
            {
                if case {
                    query.options.case_sensitive = !query.options.case_sensitive;
                } else {
                    query.options.regex = !query.options.regex;
                }
                search.set_query(query);
                effects.push(Effect::CancelSearch);
            }
            return effects;
        }
        _ => {}
    }
    match model.overlay {
        Overlay::RepositorySearch => match msg {
            Msg::OverlayCancel | Msg::Quit => model.close_search(&mut effects),
            Msg::OverlayConfirm | Msg::SelectOrActivate => {
                let has_match = model
                    .search
                    .as_ref()
                    .is_some_and(|search| search.selected_match().is_some());
                if has_match {
                    model.jump_to_search_match(&mut effects);
                } else {
                    model.start_search_run(&mut effects);
                }
            }
            Msg::MoveDown => {
                if let Some(search) = &mut model.search {
                    search.move_selection(1);
                }
            }
            Msg::MoveUp => {
                if let Some(search) = &mut model.search {
                    search.move_selection(-1);
                }
            }
            Msg::OverlayTab => {
                if let Some(search) = &mut model.search {
                    search.move_selection(1);
                }
            }
            Msg::OverlayBackTab => {
                if let Some(search) = &mut model.search {
                    search.move_selection(-1);
                }
            }
            Msg::OverlayChar(c) => {
                if let Some(search) = &mut model.search
                    && let Some(mut query) = search.query().cloned()
                {
                    query.text.push(c);
                    search.set_query(query);
                    effects.push(Effect::CancelSearch);
                }
            }
            Msg::OverlayBackspace => {
                if let Some(search) = &mut model.search
                    && let Some(mut query) = search.query().cloned()
                {
                    query.text.pop();
                    search.set_query(query);
                    effects.push(Effect::CancelSearch);
                }
            }
            _ => {}
        },
        Overlay::References => match msg {
            Msg::OverlayCancel | Msg::Quit => model.close_search(&mut effects),
            Msg::OverlayConfirm | Msg::SelectOrActivate => model.jump_to_search_match(&mut effects),
            Msg::MoveDown => {
                if let Some(search) = &mut model.search {
                    search.move_selection(1);
                }
            }
            Msg::MoveUp => {
                if let Some(search) = &mut model.search {
                    search.move_selection(-1);
                }
            }
            _ => {}
        },
        Overlay::FindInFile => match msg {
            Msg::OverlayCancel | Msg::Quit => {
                model.find = None;
                model.overlay = Overlay::None;
                model.rebuild_overview_rail();
            }
            Msg::OverlayConfirm | Msg::OverlayTab | Msg::MoveDown => {
                if let Some(find) = &mut model.find {
                    find.next_match();
                }
                model.reveal_find_match();
            }
            Msg::OverlayBackTab | Msg::MoveUp => {
                if let Some(find) = &mut model.find {
                    find.previous_match();
                }
                model.reveal_find_match();
            }
            Msg::OverlayChar(c) => {
                if let Some(find) = &mut model.find {
                    find.query.text.push(c);
                }
                model.recompute_find(true);
            }
            Msg::OverlayBackspace => {
                if let Some(find) = &mut model.find {
                    find.query.text.pop();
                }
                model.recompute_find(true);
            }
            _ => {}
        },
        Overlay::TreeFilters => match msg {
            Msg::OverlayCancel | Msg::OverlayConfirm | Msg::Quit => {
                model.overlay = Overlay::None;
                model.rebuild_nav_rows();
            }
            Msg::MoveDown | Msg::OverlayTab => {
                model.tree_filter_row = model.tree_filter_row.next(true);
            }
            Msg::MoveUp | Msg::OverlayBackTab => {
                model.tree_filter_row = model.tree_filter_row.next(false);
            }
            Msg::MoveLeft => cycle_tree_language(model, false),
            Msg::MoveRight => cycle_tree_language(model, true),
            Msg::OverlayChar(c) => match model.tree_filter_row {
                TreeFilterRow::Path => {
                    model.tree_filters.path.push(c);
                    model.rebuild_nav_rows();
                }
                TreeFilterRow::Language => cycle_tree_language(model, true),
                TreeFilterRow::Generated if c == ' ' => {
                    model.tree_filters.hide_generated = !model.tree_filters.hide_generated;
                    model.rebuild_nav_rows();
                }
                TreeFilterRow::Generated => {}
            },
            Msg::OverlayBackspace if model.tree_filter_row == TreeFilterRow::Path => {
                model.tree_filters.path.pop();
                model.rebuild_nav_rows();
            }
            _ => {}
        },
        _ => {}
    }
    effects
}

/// Moves the language filter to the next language of the tree, or to all of them: `None` first,
/// then the languages in order.
fn cycle_tree_language(model: &mut AppModel, forward: bool) {
    let languages = model.tree_languages();
    let current = model
        .tree_filters
        .language
        .as_ref()
        .and_then(|language| languages.iter().position(|known| known == language));
    let next = match (current, forward) {
        (None, true) if !languages.is_empty() => Some(0),
        (None, false) if !languages.is_empty() => Some(languages.len() - 1),
        (None, _) => None,
        (Some(index), true) if index + 1 < languages.len() => Some(index + 1),
        (Some(_), true) => None,
        (Some(0), false) => None,
        (Some(index), false) => Some(index - 1),
    };
    model.tree_filters.language = next.map(|index| languages[index].clone());
    model.rebuild_nav_rows();
}

fn handle_overlay_msg(model: &mut AppModel, msg: Msg) -> Vec<Effect> {
    let mut effects = Vec::new();
    if matches!(model.overlay, Overlay::Help { .. }) {
        return handle_help_overlay(model, msg);
    }
    if matches!(
        model.overlay,
        Overlay::RepositorySearch
            | Overlay::References
            | Overlay::FindInFile
            | Overlay::TreeFilters
    ) {
        return handle_search_overlay(model, msg);
    }
    let browsing = model.is_read_only_browse();
    if matches!(model.overlay, Overlay::CrashReport { .. }) {
        return crate::crash_view::handle(model, msg);
    }
    match &mut model.overlay {
        Overlay::None
        | Overlay::CrashReport { .. }
        | Overlay::RepositorySearch
        | Overlay::References
        | Overlay::FindInFile
        | Overlay::TreeFilters => {}
        Overlay::About => match msg {
            Msg::OverlayCancel | Msg::Quit | Msg::OverlayConfirm => {
                model.about.close();
                model.overlay = Overlay::None;
            }
            Msg::AboutTab(tab) => {
                model.about.tab = tab;
                model.about.copied = false;
            }
            Msg::CopyAboutDiagnostics => {
                model.about.copied = true;
                effects.push(Effect::CopyAboutDiagnostics(
                    model.about_diagnostics_markdown(),
                ));
            }
            Msg::OpenAboutRepository => {
                let url = model
                    .update_status
                    .release_url()
                    .unwrap_or(glintdiff_core::APP_REPO_URL)
                    .to_string();
                effects.push(Effect::OpenUrl(url));
            }
            Msg::CheckForUpdates => {
                effects.extend(model.begin_update_check(model.config.updates.channel));
            }
            _ => {}
        },
        // Its keys arrive as `Msg::Queue`; these are the generic ones of a dialog: the wheel,
        // and the text of the footer a click presses.
        Overlay::ReviewQueue => {
            let queue_msg = match msg {
                Msg::MoveDown => QueueMsg::MoveDown,
                Msg::MoveUp => QueueMsg::MoveUp,
                Msg::OverlayConfirm | Msg::SelectOrActivate => QueueMsg::Activate,
                Msg::OverlayCancel | Msg::Quit => QueueMsg::Close,
                Msg::OverlayTab => QueueMsg::NextView,
                Msg::OverlayBackTab => QueueMsg::PrevView,
                _ => return effects,
            };
            return queue_update(model, queue_msg);
        }
        Overlay::Help { .. } => {}
        Overlay::ModeSwitcher { selected, options } => match msg {
            Msg::OverlayCancel | Msg::Quit => model.overlay = Overlay::None,
            Msg::MoveDown => {
                if *selected + 1 < options.len() {
                    *selected += 1;
                }
            }
            Msg::MoveUp => {
                *selected = selected.saturating_sub(1);
            }
            Msg::OverlayConfirm | Msg::SelectOrActivate => {
                if let Some((_, target)) = options.get(*selected).cloned() {
                    model.overlay = Overlay::None;
                    if !target.same_review(&model.target) {
                        // Another review, with its own session, comments and conversation.
                        model.request_review_switch(target, None, None, None, &mut effects);
                    } else {
                        model.target = target;
                        model.reload_seq += 1;
                        model.reading.ask_to_reread();
                        effects.push(Effect::RequestReload);
                    }
                }
            }
            _ => {}
        },
        Overlay::WorktreeSwitcher { selected } => match msg {
            Msg::OverlayCancel | Msg::Quit => model.overlay = Overlay::None,
            Msg::MoveDown => {
                if *selected + 1 < model.worktrees.len() {
                    *selected += 1;
                }
            }
            Msg::MoveUp => *selected = selected.saturating_sub(1),
            Msg::OverlayConfirm | Msg::SelectOrActivate => {
                let switch = model
                    .worktrees
                    .get(*selected)
                    .filter(|worktree| worktree.is_switchable())
                    .cloned();
                match switch {
                    Some(worktree) => {
                        let Some(path) = worktree.path.clone() else {
                            return effects;
                        };
                        model.request_review_switch(
                            DiffTarget::BranchAndWorkingTree,
                            Some(path),
                            Some(format!("Switched to worktree {}.", worktree.name)),
                            None,
                            &mut effects,
                        );
                    }
                    None => {
                        model.status_message = Some(match model.worktrees.get(*selected) {
                            Some(worktree) if worktree.is_current => {
                                format!("This is the worktree already open ({}).", worktree.name)
                            }
                            Some(worktree) if worktree.is_prunable => format!(
                                "{} is gone or its registration points nowhere: Git would prune \
                                 it, so it cannot be opened.",
                                worktree.name
                            ),
                            Some(worktree) => {
                                format!("{} has no working tree to open.", worktree.name)
                            }
                            None => "No worktree is listed yet.".to_string(),
                        });
                    }
                }
            }
            Msg::CompareWorktree => {
                // The base a range can resolve: the ref of a checked-out review, else the
                // commit the app's cascade landed on (a pull request's display base branch may
                // not exist here).
                let base = if model.target.is_checked_out() {
                    model.context.base_ref.clone()
                } else {
                    model
                        .context
                        .base_oid
                        .clone()
                        .unwrap_or_else(|| model.context.base_ref.clone())
                };
                let target = model
                    .worktrees
                    .get(*selected)
                    .filter(|worktree| worktree.is_comparable())
                    .and_then(|worktree| {
                        let target = glintdiff_core::refs::comparison_target(&base, worktree)?;
                        Some((worktree.clone(), target))
                    });
                match target {
                    Some((worktree, target)) => model.request_review_switch(
                        target,
                        None,
                        Some(format!(
                            "Comparing {} with {}.",
                            worktree.head_label(),
                            base
                        )),
                        None,
                        &mut effects,
                    ),
                    None => {
                        model.status_message = Some(
                            "Only another worktree's branch or commit can be compared.".to_string(),
                        )
                    }
                }
            }
            Msg::CopyWorktreePath => match model.worktrees.get(*selected) {
                Some(worktree) => match &worktree.path {
                    Some(path) => effects.push(Effect::CopyText(path.display().to_string())),
                    None => {
                        model.status_message = Some(format!(
                            "{} has no working tree path to copy.",
                            worktree.name
                        ))
                    }
                },
                None => model.status_message = Some("No worktree is listed yet.".to_string()),
            },
            _ => {}
        },
        Overlay::SwitchReviewConfirm {
            target,
            repository,
            notice,
            discard_selected,
            previous,
            queue_open,
            switch_to_view,
            ..
        } => match msg {
            Msg::OverlayCancel | Msg::Quit => {
                // Back to the dialog the question interrupted, with its text. A Review Queue
                // row that was not opened stays waiting, not recorded as opened.
                model.queue.cancel_open();
                model.overlay = previous.take().map_or(Overlay::None, |dialog| *dialog);
            }
            Msg::OverlayTab | Msg::MoveLeft | Msg::MoveRight => {
                *discard_selected = !*discard_selected;
            }
            Msg::OverlayChar(_) => {}
            Msg::DiscardReviewSwitch => {
                let target = target.clone();
                let repository = repository.clone();
                let notice = notice.clone();
                if let Some(key) = queue_open.take() {
                    model.queue.finish_open(&key);
                }
                previous.take();
                if let Some(view) = *switch_to_view {
                    model.views.set_active(view);
                }
                model.overlay = Overlay::None;
                effects.push(Effect::SwitchReview {
                    target,
                    notice,
                    repository,
                    file: None,
                });
            }
            Msg::OverlayConfirm | Msg::SelectOrActivate => {
                let target = target.clone();
                let repository = repository.clone();
                let notice = notice.clone();
                if *discard_selected {
                    if let Some(key) = queue_open.take() {
                        model.queue.finish_open(&key);
                    }
                    previous.take();
                    if let Some(view) = *switch_to_view {
                        model.views.set_active(view);
                    }
                    model.overlay = Overlay::None;
                    effects.push(Effect::SwitchReview {
                        target,
                        notice,
                        repository,
                        file: None,
                    });
                } else {
                    model.queue.cancel_open();
                    model.overlay = previous.take().map_or(Overlay::None, |dialog| *dialog);
                    model.status_message = Some(
                        "The switch was not made: what you were writing is still here.".to_string(),
                    );
                }
            }
            _ => {}
        },
        Overlay::FuzzyJump {
            query,
            selected,
            items,
        } => match msg {
            Msg::OverlayCancel => model.overlay = Overlay::None,
            // `Tab` / `Shift+Tab` are the next and the previous result, like the arrows: the
            // query line is the only field, so there is nowhere else for them to go.
            Msg::MoveDown | Msg::OverlayTab => {
                if *selected + 1 < items.len() {
                    *selected += 1;
                }
            }
            Msg::MoveUp | Msg::OverlayBackTab => {
                *selected = selected.saturating_sub(1);
            }
            Msg::OverlayChar(ch) => {
                query.push(ch);
                let q = query.clone();
                let new_items = model.build_fuzzy_items(&q);
                if let Overlay::FuzzyJump {
                    selected, items, ..
                } = &mut model.overlay
                {
                    *items = new_items;
                    *selected = 0;
                }
            }
            Msg::OverlayBackspace => {
                query.pop();
                let q = query.clone();
                let new_items = model.build_fuzzy_items(&q);
                if let Overlay::FuzzyJump {
                    selected, items, ..
                } = &mut model.overlay
                {
                    *items = new_items;
                    *selected = 0;
                }
            }
            Msg::OverlayConfirm | Msg::SelectOrActivate => {
                if let Some(chosen) = items.get(*selected).cloned() {
                    model.overlay = Overlay::None;
                    if let Some(command) = chosen.command {
                        match command {
                            FuzzyCommand::RepoSearch => model.open_repo_search(),
                            FuzzyCommand::FindInFile => model.open_find_in_file(),
                            FuzzyCommand::References => model.open_references(&mut effects),
                            FuzzyCommand::TreeFilters => {
                                model.tree_filter_row = TreeFilterRow::default();
                                model.overlay = Overlay::TreeFilters;
                            }
                            FuzzyCommand::SwitchView => {
                                let view = model.view().toggled();
                                model.switch_workspace_view(view, &mut effects);
                            }
                        }
                        return effects;
                    }
                    if let Some(pos) = model.nav_rows.iter().position(|r| match r {
                        NavRow::File { entry_idx, .. } => {
                            model.entries[*entry_idx].stat.path == chosen.path
                        }
                        NavRow::RepoFile { path, .. } => *path == chosen.path,
                        _ => false,
                    }) {
                        model.nav_cursor = pos;
                    }
                    if model.focused_path.as_deref() != Some(chosen.path.as_str()) {
                        if let Some(entry) = model
                            .entries
                            .iter()
                            .find(|e| e.stat.path == chosen.path)
                            .cloned()
                        {
                            model.focused_path = Some(chosen.path);
                            model.diff_opts.expanded_gaps.clear();
                            model.file_seq += 1;
                            model.loading_file = true;
                            effects.push(model.load_file_effect(entry.stat));
                        } else {
                            model.focused_path = Some(chosen.path.clone());
                            model.file_seq += 1;
                            model.loading_file = true;
                            effects.push(model.load_source_effect(chosen.path));
                        }
                    } else if let Some(ln) = chosen.line {
                        model.jump_to_line(ln);
                    }
                    model.focus = FocusPane::Diff;
                }
            }
            _ => {}
        },
        Overlay::CommentComposer {
            path,
            anchor_kind,
            side,
            start_line,
            hunk_hash,
            snippet,
            label,
            body,
            editing,
        } => match msg {
            Msg::OverlayCancel => model.overlay = Overlay::None,
            Msg::OverlayTab => label.cycle(&model.comment_labels),
            Msg::ComposerToggleBlocking => label.toggle_blocking(&model.comment_labels),
            Msg::OverlayChar(ch) => {
                body.push(ch);
                if label.edited(body, &model.comment_labels) {
                    body.clear();
                }
            }
            Msg::OverlayBackspace => {
                body.pop();
                label.edited(body, &model.comment_labels);
            }
            Msg::OverlayConfirm => {
                if browsing {
                    model.status_message =
                        Some(glintdiff_core::refs::BROWSE_WRITE_REFUSAL.to_string());
                    return effects;
                }
                let trimmed = body.trim().to_string();
                if let (Some(comment_id), false) = (*editing, trimmed.is_empty()) {
                    let edit = CommentEdit {
                        label: label.label().to_string(),
                        blocking: label.blocks(&model.comment_labels),
                        body: trimmed,
                    };
                    // The composer stays open until the edit is stored, so a refused edit
                    // (the comment was published meanwhile) keeps its text.
                    effects.push(Effect::PersistCommentEdit { comment_id, edit });
                } else if let Some(refusal) = editing
                    .is_none()
                    .then(|| {
                        comment_location::new_comment_refusal(
                            path.as_deref(),
                            |p| model.entries.iter().any(|e| e.stat.path == p),
                            |p| {
                                model.main_view_mode == MainViewMode::Diff
                                    && model.focused.as_ref().is_some_and(|f| f.stat.path == p)
                            },
                        )
                        .or_else(|| {
                            line_refusal_in(
                                &model.context,
                                &model.entries,
                                path.as_deref(),
                                start_line.map(|_| *side),
                            )
                        })
                    })
                    .flatten()
                {
                    // The change list dropped the file while the composer was open: the
                    // draft stays in the composer.
                    model.status_message = Some(refusal);
                } else if !trimmed.is_empty() {
                    let new_comment = NewComment {
                        session_id: model.session_id,
                        path: path.clone(),
                        anchor_kind: *anchor_kind,
                        side: *side,
                        start_line: *start_line,
                        end_line: *start_line,
                        hunk_hash: hunk_hash.clone(),
                        blocking: label.blocks(&model.comment_labels),
                        label: label.label().to_string(),
                        body: trimmed,
                        snippet: snippet.clone(),
                    };
                    model.overlay = Overlay::None;
                    effects.push(Effect::PersistNewComment {
                        comment: new_comment,
                    });
                }
            }
            _ => {}
        },
        Overlay::ThreadReply { thread_id, body } => match msg {
            Msg::OverlayCancel => {
                // Closed unsent: the text waits for the next reply to this thread.
                model.thread_actions.keep_reply(thread_id, body);
                model.overlay = Overlay::None;
            }
            Msg::OverlayChar(ch) => body.push(ch),
            Msg::OverlayBackspace => {
                body.pop();
            }
            Msg::OverlayConfirm => {
                if browsing {
                    model.status_message =
                        Some(glintdiff_core::refs::BROWSE_WRITE_REFUSAL.to_string());
                    return effects;
                }
                let action = ThreadAction::Reply(body.trim().to_string());
                let thread_id = thread_id.clone();
                match model
                    .pr_threads()
                    .iter()
                    .find(|t| t.id == thread_id)
                    .cloned()
                {
                    Some(thread) => ask_thread_action(model, &thread, action),
                    None => {
                        model.status_message =
                            Some("The thread is no longer on the pull request.".to_string());
                    }
                }
            }
            _ => {}
        },
        Overlay::ThreadActionConfirm { pending, .. } => match msg {
            Msg::OverlayCancel => {
                // Back to the reply's text, or out of the dialog: nothing was sent.
                model.overlay = match &pending.action {
                    ThreadAction::Reply(body) => Overlay::ThreadReply {
                        thread_id: pending.thread_id.clone(),
                        body: body.clone(),
                    },
                    _ => Overlay::None,
                };
            }
            Msg::OverlayConfirm if model.thread_actions.running().is_some() => {
                // Nothing is sent twice: the confirmation stays until the one on its way is in.
                model.status_message = Some(RUNNING_MESSAGE.to_string());
            }
            Msg::OverlayConfirm => {
                if browsing {
                    model.status_message =
                        Some(glintdiff_core::refs::BROWSE_WRITE_REFUSAL.to_string());
                    return effects;
                }
                let pending = pending.clone();
                model.overlay = Overlay::None;
                // The footer says the action is on its way until GitHub answers.
                model.status_message = None;
                effects.push(Effect::ActOnThread {
                    thread_id: pending.thread_id.clone(),
                    action: pending.action.clone(),
                });
                model.thread_actions.start(pending);
            }
            _ => {}
        },
        Overlay::PublishReview {
            verdict,
            summary_body,
            ..
        } => match msg {
            Msg::OverlayCancel => model.overlay = Overlay::None,
            Msg::OverlayTab => *verdict = verdict.next(),
            Msg::OverlayChar(ch) => summary_body.push(ch),
            Msg::OverlayBackspace => {
                summary_body.pop();
            }
            Msg::OverlayConfirm => {
                if browsing {
                    model.status_message =
                        Some(glintdiff_core::refs::BROWSE_WRITE_REFUSAL.to_string());
                    return effects;
                }
                // The comments can have been loaded again since the dialog opened, and another
                // program can have changed them since: the worker reads them once more.
                if let Some(why) = update_publish_dialog(model) {
                    model.status_message = Some(why);
                    return effects;
                }
                let Overlay::PublishReview {
                    pr_number,
                    verdict,
                    summary_body,
                    shown,
                    ..
                } = &model.overlay
                else {
                    return effects;
                };
                let mut request = build_publish_request_from_comments(
                    *pr_number,
                    *verdict,
                    summary_body,
                    &model.all_comments,
                    &model.comment_labels,
                    &model.summary.commented_outside,
                );
                request.repository.clone_from(&shown.repository);
                model.review_on_its_way = take_publish_dialog(model, model.session_id);
                // The footer says the review is being published until the worker answers.
                model.publishing_review = Some(request.pr_number);
                model.status_message = None;
                effects.push(Effect::PublishPrReview { request });
            }
            _ => {}
        },
        Overlay::ThemePicker {
            selected,
            previous_spec,
            options,
        } => match msg {
            Msg::OverlayCancel | Msg::Quit => {
                let prev = previous_spec.clone();
                model.overlay = Overlay::None;
                model.apply_theme_spec(&prev);
            }
            Msg::MoveDown => {
                if *selected + 1 < options.len() {
                    *selected += 1;
                    let spec = options[*selected].0.clone();
                    model.apply_theme_spec(&spec);
                }
            }
            Msg::MoveUp => {
                if *selected > 0 {
                    *selected -= 1;
                    let spec = options[*selected].0.clone();
                    model.apply_theme_spec(&spec);
                }
            }
            Msg::OverlayConfirm | Msg::SelectOrActivate => {
                if let Some((spec, _)) = options.get(*selected).cloned() {
                    model.overlay = Overlay::None;
                    model.apply_theme_spec(&spec);
                    model.status_message = Some(format!("Theme: {}", model.theme.label));
                }
            }
            _ => {}
        },
        Overlay::DefinitionPicker {
            matches,
            selected,
            peek_only,
            ..
        } => match msg {
            Msg::OverlayCancel | Msg::Quit => model.overlay = Overlay::None,
            Msg::MoveDown => {
                if *selected + 1 < matches.len() {
                    *selected += 1;
                }
            }
            Msg::MoveUp => {
                *selected = selected.saturating_sub(1);
            }
            Msg::OpenInEditor => {
                if browsing {
                    model.status_message =
                        Some(glintdiff_core::refs::BROWSE_EDITOR_REFUSAL.to_string());
                    return effects;
                }
                if let Some(chosen) = matches.get(*selected).cloned() {
                    let full_path = model.context.workdir.join(&chosen.path);
                    model.overlay = Overlay::None;
                    effects.push(Effect::OpenInEditor {
                        path: full_path,
                        line: chosen.line.max(1),
                    });
                }
            }
            Msg::OverlayConfirm | Msg::SelectOrActivate => {
                let peek = *peek_only;
                if let Some(chosen) = matches.get(*selected).cloned() {
                    model.overlay = Overlay::None;
                    if peek || !chosen.is_changed_file {
                        model.nav_seq += 1;
                        effects.push(Effect::LoadPeekSnippet {
                            seq: model.nav_seq,
                            target: Box::new(chosen),
                        });
                    } else {
                        navigate_to_location(
                            model,
                            chosen.path,
                            chosen.line,
                            chosen.side,
                            None,
                            true,
                            &mut effects,
                        );
                    }
                }
            }
            _ => {}
        },
        Overlay::DefinitionPeek { snippet, scroll } => match msg {
            Msg::OverlayCancel | Msg::Quit | Msg::PeekDefinition => {
                model.overlay = Overlay::None;
            }
            Msg::MoveDown => {
                if *scroll + 1 < snippet.lines.len() {
                    *scroll += 1;
                }
            }
            Msg::MoveUp => {
                *scroll = scroll.saturating_sub(1);
            }
            Msg::OpenInEditor => {
                if browsing {
                    model.status_message =
                        Some(glintdiff_core::refs::BROWSE_EDITOR_REFUSAL.to_string());
                    return effects;
                }
                let full_path = model.context.workdir.join(&snippet.path);
                let line = snippet.target_line.max(1);
                model.overlay = Overlay::None;
                effects.push(Effect::OpenInEditor {
                    path: full_path,
                    line,
                });
            }
            Msg::OverlayConfirm | Msg::SelectOrActivate | Msg::GoToDefinition => {
                let sym = snippet.symbol.clone();
                if sym.is_changed_file {
                    model.overlay = Overlay::None;
                    navigate_to_location(
                        model,
                        sym.path,
                        sym.line,
                        sym.side,
                        None,
                        true,
                        &mut effects,
                    );
                } else {
                    let full_path = model.context.workdir.join(&sym.path);
                    model.overlay = Overlay::None;
                    effects.push(Effect::OpenInEditor {
                        path: full_path,
                        line: sym.line.max(1),
                    });
                }
            }
            _ => {}
        },
        Overlay::Settings(_) => {
            let Overlay::Settings(mut st) = std::mem::replace(&mut model.overlay, Overlay::None)
            else {
                return effects;
            };
            if st.saving {
                // The answer closes Settings, or gives the draft back with the reason.
                model.overlay = Overlay::Settings(st);
                return effects;
            }

            if st.searching {
                match msg {
                    Msg::OverlayCancel => {
                        st.searching = false;
                        st.search_query.clear();
                    }
                    Msg::OverlayConfirm => {
                        st.searching = false;
                    }
                    Msg::OverlayChar(ch) => {
                        st.search_query.push(ch);
                    }
                    Msg::OverlayBackspace => {
                        st.search_query.pop();
                    }
                    _ => {}
                }
                model.overlay = Overlay::Settings(st);
                return effects;
            }

            if st.confirm_remove.is_some() {
                // Only Enter removes; Esc keeps the pattern and every other key waits.
                match msg {
                    Msg::OverlayConfirm => {
                        effects.extend(st.confirm_remove_pattern().map(pattern_effect));
                    }
                    Msg::OverlayCancel | Msg::Quit => st.confirm_remove = None,
                    _ => {}
                }
                model.overlay = Overlay::Settings(st);
                return effects;
            }

            if st.editing.is_some() {
                match msg {
                    _ if st.query_help_key(&msg) => {}
                    Msg::OverlayCancel => {
                        st.cancel_text_edit();
                    }
                    Msg::OverlayChar(ch) => {
                        if let Some(ref mut edit) = st.editing {
                            edit.buffer.push(ch);
                        }
                    }
                    Msg::OverlayBackspace => {
                        if let Some(ref mut edit) = st.editing {
                            edit.buffer.pop();
                        }
                    }
                    Msg::OverlayConfirm => {
                        if let Some(change) = st.commit_text_edit(model) {
                            effects.push(Effect::ApplyPatternChange(change));
                        }
                        model.apply_settings_preview(&st.draft, &mut effects);
                    }
                    _ => {}
                }
                let listed = st
                    .types_view_query()
                    .then(|| Listed::of(model.queue.queue.all_rows()));
                st.follow_view_query(listed.as_ref());
                model.overlay = Overlay::Settings(st);
                return effects;
            }

            match msg {
                Msg::SettingsStartSearch => {
                    st.searching = true;
                }
                Msg::OverlayCancel | Msg::Quit => {
                    if !st.search_query.is_empty() {
                        st.search_query.clear();
                        model.overlay = Overlay::Settings(st);
                        return effects;
                    }
                    // Revert all live previews without shifting viewport scroll.
                    model.config = st.original;
                    model.follow_update_channel();
                    model.comment_labels = model.config.comments.labels();
                    model.apply_theme_spec(&st.original_theme_spec);
                    model.inspector_open = st.original_inspector_open;
                    model.soft_wrap = st.original_soft_wrap;
                    let diff_changed = model.diff_opts != st.original_diff_opts;
                    model.diff_opts = st.original_diff_opts;
                    if diff_changed && let Some(focused) = &model.focused {
                        model.file_seq += 1;
                        effects.push(model.load_file_effect(focused.stat.clone()));
                    } else if model.focused.is_some() {
                        model.rebuild_diff_rows();
                    }
                    // Patterns and trust are stored when they are changed: Cancel leaves them.
                    let mut said = "Settings canceled (changes reverted).".to_string();
                    for (changed, note) in [
                        (st.patterns.changed, autolink_settings::CANCEL_NOTE),
                        (st.trusted.changed(), trusted_worktrees::CANCEL_NOTE),
                    ] {
                        if changed {
                            said.push(' ');
                            said.push_str(note);
                        }
                    }
                    model.status_message = Some(said);
                    return effects;
                }
                Msg::OverlayTab | Msg::OverlayBackTab => {
                    st.section = if matches!(msg, Msg::OverlayTab) {
                        st.section.next()
                    } else {
                        st.section.prev()
                    };
                    st.field_index = 0;
                    // Another process may have changed the patterns since they were read.
                    if st.section == SettingsSection::Patterns {
                        effects.push(Effect::LoadPatterns);
                    }
                    // Or the trusted worktrees.
                    if st.section == SettingsSection::Assistant {
                        effects.push(Effect::LoadTrusted { opening: false });
                    }
                }
                // A trusted worktree is no setting: "Stop trusting" is written at once.
                Msg::OverlayConfirm | Msg::SelectOrActivate | Msg::SettingsResetField
                    if st.selected_trusted().is_some() =>
                {
                    if let Some(row) = st.selected_trusted().filter(|_| !st.trusted.is_stopping()) {
                        // The agent of the open worktree is stopped before anything else.
                        if row.open {
                            crate::code_mode_view::leave(model, &mut effects);
                        }
                        effects.push(Effect::StopTrusting {
                            path: row.path.clone(),
                        });
                    }
                }
                Msg::SettingsRevertField if st.selected_trusted().is_some() => {
                    model.status_message = Some(trusted_worktrees::RESET_NOTE.to_string());
                }
                // The patterns section is outside the draft: its keys write to the
                // repository, or say why the draft's own actions do nothing here.
                Msg::MoveLeft | Msg::MoveRight if st.section == SettingsSection::Patterns => {
                    effects.extend(st.toggle_pattern_reference().map(pattern_effect));
                }
                Msg::OverlayConfirm | Msg::SelectOrActivate
                    if st.section == SettingsSection::Patterns =>
                {
                    let request = st.activate_pattern();
                    if request == Some(PatternRequest::Import) {
                        model.pattern_import_running = true;
                    }
                    effects.extend(request.map(pattern_effect));
                }
                Msg::SettingsResetField if st.section == SettingsSection::Patterns => {
                    if !st.ask_remove_pattern() {
                        model.status_message =
                            Some("Move to a pattern to remove it with d.".to_string());
                    }
                }
                Msg::SettingsRevertField if st.section == SettingsSection::Patterns => {
                    model.status_message = Some(autolink_settings::REVERT_NOTE.to_string());
                }
                Msg::SettingsResetSection if st.section == SettingsSection::Patterns => {
                    model.status_message = Some(autolink_settings::RESET_NOTE.to_string());
                }
                // The comment labels are one setting of the draft; these keys change the
                // label under the cursor. A refusal (a built-in label) is said in the section.
                Msg::MoveLeft | Msg::MoveRight if st.section == SettingsSection::Comments => {
                    let delta = if matches!(msg, Msg::MoveLeft) { -1 } else { 1 };
                    if st.step_label_icon(delta) {
                        st.revalidate(model);
                    }
                }
                Msg::SettingsToggleBlocking => {
                    if st.toggle_label_blocking() {
                        st.revalidate(model);
                    }
                }
                Msg::SettingsMoveItemUp | Msg::SettingsMoveItemDown => {
                    let delta = if matches!(msg, Msg::SettingsMoveItemUp) {
                        -1
                    } else {
                        1
                    };
                    if st.move_label(delta) || st.move_view(delta) {
                        st.revalidate(model);
                    }
                }
                Msg::SettingsResetField
                    if st.section == SettingsSection::Comments
                        && st.label_cursor() != Some(LabelCursor::Add) =>
                {
                    if st.remove_label() == Some(true) {
                        st.revalidate(model);
                    }
                }
                // `d` removes a view; on the queue's switch and refresh rows and the row of the
                // view Home opens on it resets that row.
                Msg::SettingsResetField
                    if st.section == SettingsSection::QueueViews
                        && st
                            .view_cursor()
                            .and_then(crate::settings::ViewCursor::row_setting)
                            .is_none() =>
                {
                    if st.remove_view() == Some(true) {
                        st.revalidate(model);
                    }
                }
                Msg::MoveDown => {
                    let count = st.field_count();
                    if count > 0 && st.field_index + 1 < count {
                        st.field_index += 1;
                    }
                }
                Msg::MoveUp => {
                    st.field_index = st.field_index.saturating_sub(1);
                }
                Msg::MoveLeft => {
                    st.step_field(model, -1);
                    model.apply_settings_preview(&st.draft, &mut effects);
                }
                Msg::MoveRight => {
                    st.step_field(model, 1);
                    model.apply_settings_preview(&st.draft, &mut effects);
                }
                Msg::OverlayConfirm | Msg::SelectOrActivate => {
                    if st.section == SettingsSection::General
                        && st.field_index == crate::settings::UPDATES_CHECK_NOW_ROW
                    {
                        let channel = st.draft.updates.channel;
                        effects.extend(model.begin_update_check(channel));
                    } else {
                        st.activate_field(model);
                        model.apply_settings_preview(&st.draft, &mut effects);
                    }
                }
                Msg::SettingsResetField => {
                    if let Some(id) = st.restore_selected_setting(model, false) {
                        model.apply_settings_preview(&st.draft, &mut effects);
                        model.status_message =
                            Some(format!("Reset {id} to its default (press s to save)."));
                    }
                }
                Msg::SettingsRevertField => {
                    if let Some(id) = st.restore_selected_setting(model, true) {
                        model.apply_settings_preview(&st.draft, &mut effects);
                        model.status_message = Some(format!("Reverted {id} to its saved value."));
                    }
                }
                Msg::SettingsResetSection => {
                    st.reset_section(model);
                    model.apply_settings_preview(&st.draft, &mut effects);
                    model.status_message = Some(format!(
                        "{} reset to defaults (press s to save).",
                        st.section.label()
                    ));
                }
                Msg::SettingsResetDefaults => {
                    st.reset_to_defaults(model);
                    model.apply_settings_preview(&st.draft, &mut effects);
                    model.status_message =
                        Some("Draft reset to defaults (press s to save).".to_string());
                }
                Msg::SettingsSave => {
                    st.revalidate(model);
                    if let Some(first_err) = st
                        .validation_errors
                        .iter()
                        .find(|issue| blocks_settings_save(issue))
                    {
                        model.status_message = Some(format!(
                            "Cannot save ({}): {}",
                            first_err.field, first_err.message
                        ));
                    } else {
                        // Nothing changes before it is written: a save that fails leaves
                        // Settings open on its draft, and a running agent as it is.
                        st.saving = true;
                        effects.push(Effect::SaveConfig(Box::new(st.tracker.to_save(&st.draft))));
                    }
                }
                _ => {}
            }
            model.overlay = Overlay::Settings(st);
        }
        Overlay::OpenPullRequest {
            input,
            error,
            fetching,
            repository,
            ..
        } => {
            if fetching.is_some() {
                // Nothing to type while it is being fetched; Esc stops it.
                if matches!(msg, Msg::OverlayCancel | Msg::Quit) {
                    model.queue.cancel_open();
                    model.overlay = Overlay::None;
                    model.status_message = Some("Stopped fetching the pull request.".to_string());
                    effects.push(Effect::CancelOpenPullRequest);
                }
                return effects;
            }
            match msg {
                Msg::OverlayCancel => {
                    model.queue.cancel_open();
                    model.overlay = Overlay::None;
                }
                // What is typed is a pull request of the repository open, not the one the
                // queue had found.
                Msg::OverlayChar(ch) => {
                    input.push(ch);
                    *error = None;
                    *repository = None;
                    model.queue.cancel_open();
                }
                Msg::OverlayBackspace => {
                    input.pop();
                    *error = None;
                    *repository = None;
                    model.queue.cancel_open();
                }
                Msg::OverlayConfirm => match input.parse::<PullRequestRef>() {
                    Ok(reference) => {
                        *error = None;
                        *fetching = Some(reference.to_string());
                        effects.push(Effect::OpenPullRequest {
                            reference,
                            repository: repository.clone(),
                        });
                    }
                    Err(e) => *error = Some(e.to_string()),
                },
                _ => {}
            }
        }
        Overlay::CodeModeTrust { workdir, scroll } => match msg {
            // The text scrolls under the keys; a key acts on the offset that is on screen.
            Msg::MoveDown
            | Msg::MoveUp
            | Msg::HalfPageDown(_)
            | Msg::HalfPageUp(_)
            | Msg::JumpTop
            | Msg::JumpBottom => {
                let max = model.trust_scroll_max;
                let page = model.trust_page.saturating_sub(1).max(1);
                let at = (*scroll).min(max);
                *scroll = match msg {
                    Msg::MoveDown => (at + 1).min(max),
                    Msg::MoveUp => at.saturating_sub(1),
                    Msg::HalfPageDown(_) => (at + page).min(max),
                    Msg::HalfPageUp(_) => at.saturating_sub(page),
                    Msg::JumpTop => 0,
                    _ => max,
                };
            }
            Msg::OverlayCancel | Msg::Quit => {
                model.overlay = Overlay::None;
                model.status_message =
                    Some("Code Mode stays off: this worktree is not trusted for it.".to_string());
            }
            Msg::OverlayConfirm | Msg::SelectOrActivate => {
                let workdir = workdir.clone();
                model.overlay = Overlay::None;
                effects.push(Effect::TrustWorktree { workdir });
            }
            _ => {}
        },
        Overlay::AssistantPrompt { input, quick } => match msg {
            Msg::OverlayCancel => model.overlay = Overlay::None,
            Msg::OverlayChar(ch) => input.push(ch),
            Msg::OverlayBackspace => {
                input.pop();
            }
            Msg::OverlayTab | Msg::MoveDown | Msg::OverlayBackTab | Msg::MoveUp => {
                // Step through the quick actions of this view and mode that apply to what is
                // focused, filling the question box with the selected one.
                let backwards = matches!(msg, Msg::OverlayBackTab | Msg::MoveUp);
                let current = *quick;
                let ctx = model.assistant_context();
                let available: Vec<(usize, String)> = model
                    .quick_actions()
                    .iter()
                    .enumerate()
                    .filter_map(|(i, action)| action.prompt(&ctx).map(|p| (i, p)))
                    .collect();
                if !available.is_empty() {
                    let pos = current.and_then(|c| available.iter().position(|(i, _)| *i == c));
                    let next = match (pos, backwards) {
                        (None, false) => 0,
                        (None, true) => available.len() - 1,
                        (Some(p), false) => (p + 1) % available.len(),
                        (Some(p), true) => (p + available.len() - 1) % available.len(),
                    };
                    let (index, prompt) = available[next].clone();
                    model.overlay = Overlay::AssistantPrompt {
                        input: prompt,
                        quick: Some(index),
                    };
                }
            }
            Msg::OverlayConfirm if model.assistant_mode == AssistantMode::Code => {
                let question = input.trim().to_string();
                if !question.is_empty() {
                    let message = model.assistant_context().question(&question);
                    model.overlay = Overlay::None;
                    model.code_assistant.begin_turn(&question);
                    model.assistant_scroll = 0;
                    model.status_message = Some("Asking the Code Mode agent...".to_string());
                    model.code_agent = glintdiff_core::assistant::code_mode::code_mode_agent(
                        &model.config.assistant,
                    )
                    .ok();
                    // What changed before the agent started is not its doing.
                    crate::code_mode_view::look_at_shown_file(model, None, &mut effects);
                    effects.push(Effect::CodeSend {
                        message: Box::new(message),
                    });
                }
            }
            Msg::OverlayConfirm => {
                let question = input.trim().to_string();
                if !question.is_empty() {
                    let message = model.assistant_context().question(&question);
                    model.overlay = Overlay::None;
                    model.assistant.begin_turn(&question);
                    model.assistant_scroll = 0;
                    model.status_message = Some("Asking the assistant...".to_string());
                    effects.push(Effect::AssistantSend {
                        message: Box::new(message),
                    });
                }
            }
            _ => {}
        },
    }
    effects
}

pub(crate) fn navigate_to_location(
    model: &mut AppModel,
    path: String,
    line: u32,
    side: DiffSide,
    scroll_override: Option<usize>,
    record_history: bool,
    effects: &mut Vec<Effect>,
) {
    navigate(
        model,
        path,
        (line, side),
        scroll_override,
        record_history,
        false,
        effects,
    );
}

/// [`navigate_to_location`]; with `in_diff`, a changed file is shown as its diff also when it
/// is open in Source view, as a comment is: the Source view does not show comments.
fn navigate(
    model: &mut AppModel,
    path: String,
    (line, side): (u32, DiffSide),
    scroll_override: Option<usize>,
    record_history: bool,
    in_diff: bool,
    effects: &mut Vec<Effect>,
) {
    model.pending_jump_nearest = false;
    if record_history && let Some(cur) = model.current_jump_location() {
        model.jump_history.push(cur);
    }

    // Repo View reads one text: a definition opens its file there, at the line, changed or
    // not. Nothing switches to a diff.
    if model.view() == WorkspaceView::Repo {
        if model
            .source_view
            .as_ref()
            .is_some_and(|source| source.path == path)
            && model.main_view_mode == MainViewMode::Source
        {
            if model.jump_to_line_on_side(line, side, scroll_override) {
                model.focus = FocusPane::Diff;
                model.status_message = Some(format!("Jumped to {path}:{line}"));
            } else {
                model.status_message =
                    Some(comment_location::missing_line_message(&path, side, line));
            }
            return;
        }
        model.focused_path = Some(path.clone());
        model.pending_jump = Some((path.clone(), line, side, scroll_override));
        model.file_seq += 1;
        model.loading_file = true;
        model.focus = FocusPane::Diff;
        effects.push(model.load_source_effect(path.clone()));
        model.status_message = Some(format!("Jumped to {path}:{line}"));
        return;
    }

    let changed = model.entries.iter().find(|e| e.stat.path == path).cloned();
    // The Source view shows the new version only: a line of the old side is a line of the diff.
    let needs_diff = model.main_view_mode == MainViewMode::Source
        && (side == DiffSide::Old || in_diff)
        && changed.is_some();

    if model.focused_path.as_deref() == Some(path.as_str()) && !needs_diff {
        if model.jump_to_line_on_side(line, side, scroll_override) {
            model.focus = FocusPane::Diff;
            model.status_message = Some(format!("Jumped to {path}:{line}"));
        } else if model.main_view_mode == MainViewMode::Diff
            && let Some(stat) = model
                .focused
                .as_ref()
                .filter(|f| f.stat.path == path)
                .map(|f| f.stat.clone())
        {
            model.diff_opts.expand_all_context = true;
            model.pending_jump = Some((path.clone(), line, side, scroll_override));
            model.file_seq += 1;
            model.loading_file = true;
            model.focus = FocusPane::Diff;
            effects.push(model.load_file_effect(stat));
            model.status_message = Some(format!("Expanding context for {path}:{line}…"));
        } else if model.main_view_mode == MainViewMode::Source
            && !model.source_view.as_ref().is_some_and(|s| s.blob.truncated)
        {
            // The Source view has every line of the file: this one is not in it.
            model.status_message = Some(comment_location::missing_line_message(&path, side, line));
        }
        return;
    }

    if let Some(pos) = model.nav_rows.iter().position(|r| match r {
        NavRow::File { entry_idx, .. } => model.entries[*entry_idx].stat.path == path,
        _ => false,
    }) {
        model.nav_cursor = pos;
    }

    if let Some(entry) = changed {
        model.focused_path = Some(path.clone());
        model.diff_opts.expanded_gaps.clear();
        model.diff_opts.expand_all_context = false;
        model.pending_jump = Some((path.clone(), line, side, scroll_override));
        model.file_seq += 1;
        model.loading_file = true;
        model.focus = FocusPane::Diff;
        effects.push(model.load_file_effect(entry.stat));
        model.status_message = Some(format!("Jumped to {path}:{line}"));
    } else {
        // A file that is not in the diff is read in Source view: its symbols and the jump
        // history lead here.
        model.focused_path = Some(path.clone());
        model.pending_jump = Some((path.clone(), line, side, scroll_override));
        model.file_seq += 1;
        model.loading_file = true;
        model.focus = FocusPane::Diff;
        effects.push(model.load_source_effect(path.clone()));
        model.status_message = Some(format!("Jumped to {path}:{line}"));
    }
}

/// Gives the diff pane the diff of the changed file `stat`, when it does not show it already.
fn show_changed_file(model: &mut AppModel, stat: FileChangeStat, effects: &mut Vec<Effect>) {
    let shown = model.focused_path.as_deref() == Some(stat.path.as_str())
        && model.main_view_mode == MainViewMode::Diff;
    if !shown {
        model.focused_path = Some(stat.path.clone());
        model.diff_opts.expanded_gaps.clear();
        model.diff_opts.expand_all_context = false;
        model.file_seq += 1;
        model.loading_file = true;
        effects.push(model.load_file_effect(stat));
    }
    model.focus = FocusPane::Diff;
}

/// `Enter` in the Comments tab: goes to the comment's line in the diff of its file through
/// the jump the symbols use (`Ctrl-o` goes back), or says why it cannot: a comment on the
/// branch, a file that is not among the changes, a
/// line the file does not have, or a hunk that has changed since.
fn jump_to_comment(model: &mut AppModel, comment: &ReviewComment, effects: &mut Vec<Effect>) {
    let anchor = Anchor::of(comment);
    let Some(path) = anchor.path().map(str::to_string) else {
        model.status_message = Some(comment_location::BRANCH_COMMENT_MESSAGE.to_string());
        return;
    };
    let in_changes = |p: &str| model.entries.iter().any(|e| e.stat.path == p);
    if comment_location::anchor_state(comment, in_changes) == AnchorState::NotInChanges {
        model.status_message = Some(comment_location::not_in_changes_message(&path));
        return;
    }
    let Some(stat) = model
        .entries
        .iter()
        .find(|e| e.stat.path == path)
        .map(|e| e.stat.clone())
    else {
        return;
    };
    match anchor {
        Anchor::Lines { start, .. }
            if model
                .context
                .part
                .has_no_line_of(comment, model.context.head_oid.as_deref()) =>
        {
            let said = comment_location::line_not_shown_message(&path, start);
            model.status_message = Some(said);
        }
        Anchor::Lines { side, start, .. } => {
            navigate(model, path, (start, side), None, true, true, effects);
        }
        Anchor::File { .. } | Anchor::Hunk { .. } => {
            if let Some(cur) = model.current_jump_location() {
                model.jump_history.push(cur);
            }
            let shown = model.focused_path.as_deref() == Some(path.as_str())
                && model.main_view_mode == MainViewMode::Diff
                && model.focused.as_ref().is_some_and(|f| f.stat.path == path);
            if matches!(anchor, Anchor::Hunk { .. }) {
                if shown {
                    finish_hunk_comment_jump(model, comment.id, effects);
                } else {
                    model.pending_comment = Some((path.clone(), comment.id));
                    show_changed_file(model, stat, effects);
                }
                return;
            }
            // Its card is the first thing in the diff.
            if shown {
                model.diff_cursor = 0;
                model.diff_scroll = 0;
            } else {
                show_changed_file(model, stat, effects);
            }
            model.focus = FocusPane::Diff;
            model.status_message = Some(format!("The comment on {path} as a whole."));
        }
        Anchor::Branch => {}
    }
}

/// The diff of the file of the comment on a hunk is in the pane: the cursor goes to the
/// hunk's first changed line, or the status line says the hunk is not there any more.
fn finish_hunk_comment_jump(model: &mut AppModel, id: i64, effects: &mut Vec<Effect>) {
    let Some(comment) = model.all_comments.iter().find(|c| c.id == id).cloned() else {
        return;
    };
    let Some(focused) = model.focused.as_ref() else {
        return;
    };
    let path = focused.stat.path.clone();
    let stat = focused.stat.clone();
    let found = comment_location::line_in_diff(&comment, &focused.diff);
    match found {
        Some((side, line)) if model.jump_to_line_on_side(line, side, None) => {
            // The card of a hunk comment is above the hunk's lines: it comes into view too.
            let card = model.diff_rows.iter().position(
                |row| matches!(row, DiffVisualRow::InlineComment { comment } if comment.id == id),
            );
            if let Some(card) = card {
                model.diff_scroll = model.diff_scroll.min(card);
            }
            model.focus = FocusPane::Diff;
            model.status_message = Some(format!("The comment on {path}:{line}"));
        }
        // With the whole file as one hunk, the hunk is looked for in the usual diff.
        _ if model.diff_opts.expand_all_context => {
            model.diff_opts.expand_all_context = false;
            model.diff_opts.expanded_gaps.clear();
            model.pending_comment = Some((path, id));
            model.file_seq += 1;
            model.loading_file = true;
            effects.push(model.load_file_effect(stat));
        }
        _ => model.status_message = Some(comment_location::missing_hunk_message(&path)),
    }
}

/// Shows the Comments tab under `filter`, the cursor kept on its entry while it is listed.
fn set_comment_filter(model: &mut AppModel, filter: CommentFilter) {
    let cursor = model.comment_tab_cursor_key();
    model.comment_filter = filter;
    model.keep_comment_cursor(cursor);
    model.status_message = Some(match filter {
        CommentFilter::All => "Comments: all of them.".to_string(),
        CommentFilter::Mine => "Comments: yours only.".to_string(),
        CommentFilter::GitHub => "Comments: GitHub threads only.".to_string(),
    });
}

/// `Enter` on a pull request thread (in the Comments tab or the PR & Jira tab): the diff of
/// its file, with the cursor on the thread's line where the diff has that line as the thread
/// saw it, else on the thread's card at the top of the file with the reason in the status
/// line. A thread's place is never guessed (`review_threads::place_in_diff`).
fn jump_to_thread(model: &mut AppModel, id: &str, effects: &mut Vec<Effect>) {
    let Some(thread) = model.pr_threads().iter().find(|t| t.id == id).cloned() else {
        return;
    };
    let Some(stat) = model
        .entries
        .iter()
        .find(|e| e.stat.path == thread.path)
        .map(|e| e.stat.clone())
    else {
        model.status_message = Some(comment_location::not_in_changes_message(&thread.path));
        return;
    };
    if let Some(cur) = model.current_jump_location() {
        model.jump_history.push(cur);
    }
    let shown = model.focused_path.as_deref() == Some(thread.path.as_str())
        && model.main_view_mode == MainViewMode::Diff
        && model
            .focused
            .as_ref()
            .is_some_and(|f| f.stat.path == thread.path);
    if shown {
        finish_thread_jump(model, id, effects);
    } else {
        // Another file comes: a jump still waiting for the file before it is not this one.
        model.pending_jump = None;
        model.pending_comment = None;
        model.pending_thread = Some((thread.path.clone(), id.to_string()));
        show_changed_file(model, stat, effects);
    }
}

/// The diff of the file of thread `id` is in the pane: the cursor goes to the thread's line,
/// or to its card where it has none. A line that may be in collapsed context is looked for
/// once more with the whole file.
fn finish_thread_jump(model: &mut AppModel, id: &str, effects: &mut Vec<Effect>) {
    let Some(thread) = model.pr_threads().iter().find(|t| t.id == id).cloned() else {
        return;
    };
    let Some(focused) = model.focused.as_ref() else {
        return;
    };
    let path = focused.stat.path.clone();
    let stat = focused.stat.clone();
    let place = review_threads::place_in_diff(&thread, &focused.diff);
    model.focus = FocusPane::Diff;
    match place {
        ThreadPlace::Line { side, line } if model.jump_to_line_on_side(line, side, None) => {
            model.status_message = Some(format!("The GitHub thread on {path}:{line}"));
        }
        ThreadPlace::Line { .. }
        | ThreadPlace::Unplaced(review_threads::Unplaced::LineNotInDiff)
            if !model.diff_opts.expand_all_context =>
        {
            model.diff_opts.expand_all_context = true;
            model.pending_thread = Some((path, id.to_string()));
            model.file_seq += 1;
            model.loading_file = true;
            effects.push(model.load_file_effect(stat));
        }
        other => {
            // Its card is at the top of the file: the cursor goes onto its heading.
            if let Some(card) = model.diff_rows.iter().position(|row| {
                matches!(row, DiffVisualRow::ThreadHeading { thread: index, .. }
                    if model.pr_threads().get(*index).is_some_and(|t| t.id == id))
            }) {
                model.diff_cursor = card;
                model.diff_scroll = card;
            }
            model.status_message = Some(match other {
                // The whole file is shown and the line is not in it: it is shorter now.
                ThreadPlace::Unplaced(review_threads::Unplaced::LineNotInDiff)
                    if thread.line.is_some() =>
                {
                    comment_location::missing_line_message(
                        &path,
                        thread.side,
                        thread.line.unwrap_or_default(),
                    )
                }
                ThreadPlace::Unplaced(why) => why.sentence().to_string(),
                ThreadPlace::Line { side, line } => {
                    comment_location::missing_line_message(&path, side, line)
                }
                ThreadPlace::File => comment_location::thread_without_line_message(&path),
            });
        }
    }
}

pub(crate) fn maybe_request_selected_file(model: &mut AppModel, effects: &mut Vec<Effect>) {
    // Repo View always shows the one text of the file, changed or not.
    if model.view() == WorkspaceView::Repo {
        if let Some(entry) = model.selected_entry().cloned()
            && entry.stat.kind == glintdiff_core::git::FileChangeKind::Deleted
        {
            model.status_message = Some(format!(
                "{} was deleted in this review: open it in Review View to see the change.",
                entry.stat.path
            ));
            return;
        }
        if let Some(path) = model.selected_path().map(ToString::to_string) {
            // Another file is selected: the commit inspector is about the one before it.
            model.history.inspector = None;
            model.history.inspector_seq += 1;
            if let Some(entry) = model
                .entries
                .iter()
                .find(|entry| entry.stat.old_path.as_deref() == Some(path.as_str()))
            {
                model.status_message = Some(format!(
                    "{path} was renamed in this review: {} is the file now.",
                    entry.stat.path
                ));
                return;
            }
            if model.focused_path.as_deref() == Some(path.as_str())
                && model.main_view_mode == MainViewMode::Source
            {
                return;
            }
            model.focused_path = Some(path.clone());
            model.file_seq += 1;
            model.loading_file = true;
            effects.push(model.load_source_effect(path));
        }
        return;
    }
    if let Some(entry) = model.selected_entry().cloned() {
        if model.focused_path.as_deref() == Some(entry.stat.path.as_str())
            && model.main_view_mode == MainViewMode::Diff
        {
            return;
        }
        model.focused_path = Some(entry.stat.path.clone());
        model.diff_opts.expanded_gaps.clear();
        model.diff_opts.expand_all_context = false;
        model.file_seq += 1;
        model.loading_file = true;
        effects.push(model.load_file_effect(entry.stat));
    } else if let Some(path) = model.selected_path().map(ToString::to_string) {
        if model.focused_path.as_deref() == Some(path.as_str())
            && model.main_view_mode == MainViewMode::Source
        {
            return;
        }
        model.focused_path = Some(path.clone());
        model.file_seq += 1;
        model.loading_file = true;
        effects.push(model.load_source_effect(path));
    }
}

fn inspector_len(model: &AppModel) -> usize {
    match model.inspector_tab {
        InspectorTab::AstSymbols => model.symbols.rows().len(),
        InspectorTab::Comments => model.comment_tab_items().len(),
        InspectorTab::PrAndIssues => model.pr_tab_items().len(),
        InspectorTab::FileInfo => model.file_info.len(),
        InspectorTab::Assistant => {
            usize::from(model.files_chip().is_some())
                + model.shown_assistant().proposals.len()
                + model.assistant_citations().len()
        }
    }
}

/// Whether `gb` and `gp` are the blame keys here: Repo View's Source view, where the gutter
/// is. Everywhere else they keep the meaning they have on `main` (`g` `b` toggles the
/// navigator, `g` `p` goes to the previous hunk).
fn blame_keys_act(model: &AppModel) -> bool {
    model.view() == WorkspaceView::Repo && model.main_view_mode == MainViewMode::Source
}

/// What the footer says while a `g` waits for its second key: every key there is, in a line
/// that fits a terminal of 156 columns.
const G_CHORD_HINT: &str = "g: g top, d definition, b blame, p parent, t/T tab, c commits, w worktree, v view, / search, f find, r references, F filter, a ask/code, y request, ? About";

/// What the status line says when `U` finds no comment to edit.
pub const EDIT_KEY_HINT: &str = "U edits a comment: the one under the cursor in the Comments tab, or the card the diff cursor is on.";

/// What `z` says when the cursor is on no comment.
pub const FOLD_KEY_HINT: &str =
    "z folds a comment card: move the cursor onto one in the diff or in the Comments tab.";

/// What the status line says when `U` is pressed on a comment published to GitHub.
pub const PUBLISHED_LOCK_STATUS: &str =
    "This comment was published to GitHub and cannot be edited here.";

/// Shown when a reference key is pressed while no reference has the cursor.
const REFERENCE_KEY_HINT: &str =
    "Move to a pull request or issue in the PR & Jira tab first (i, then ] and Tab).";

/// The matcher of the `/` fuzzy jump, shared with the filter of the AST Symbols tab.
fn fuzzy_match(haystack: &str, needle: &str) -> bool {
    glintdiff_core::symbol_list::fuzzy_matches(haystack, needle)
}

/// What was typed and picked for a review GitHub has not taken. It belongs to that review and
/// never shows in the dialog of another.
#[derive(Clone, Debug, PartialEq, Eq)]
struct UnsentReview {
    session: i64,
    pull_request: u64,
    words: String,
    /// The verdict, when it is not the one the dialog opened with.
    picked: Option<ReviewVerdict>,
}

impl UnsentReview {
    /// Whether it is of the review on screen, and of the pull request that has now.
    fn is_of(&self, model: &AppModel) -> bool {
        let number = model.external.pull_request.as_ref().map(|pr| pr.number);
        self.session == model.session_id && number == Some(self.pull_request)
    }
}

/// Opens the publish dialog for the review on screen, with what was typed for it before and not
/// sent. `false` when it has no pull request.
fn open_publish_dialog(model: &mut AppModel) -> bool {
    let unsent = model.reviews_not_sent.iter().position(|r| r.is_of(model));
    let unsent = unsent.map(|at| model.reviews_not_sent.remove(at));
    let Some(pr) = &model.external.pull_request else {
        return false;
    };
    let (words, picked) = unsent.map_or_else(Default::default, |r| (r.words, r.picked));
    let defaults = PublishDefaults::for_comments(&model.all_comments);
    let outside = &model.summary.commented_outside;
    model.overlay = Overlay::PublishReview {
        pr_number: pr.number,
        pr_title: pr.title.clone(),
        verdict: picked.unwrap_or(defaults.verdict),
        defaults,
        summary_body: words,
        shown: Box::new(
            publish_request(
                pr.number,
                &model.all_comments,
                &model.comment_labels,
                outside,
            )
            .confirmed_for(pr),
        ),
        outside: outside_sentence(&model.all_comments, outside),
    };
    true
}

/// Closes the publish dialog, which was opened in `session`, and hands over what was typed and
/// picked there. `None` when it is not open.
fn take_publish_dialog(model: &mut AppModel, session: i64) -> Option<UnsentReview> {
    let Overlay::PublishReview {
        pr_number,
        verdict,
        summary_body,
        defaults,
        ..
    } = &mut model.overlay
    else {
        return None;
    };
    let review = UnsentReview {
        session,
        pull_request: *pr_number,
        words: std::mem::take(summary_body),
        picked: (*verdict != defaults.verdict).then_some(*verdict),
    };
    model.overlay = Overlay::None;
    Some(review)
}

/// The review on its way did not get there: `P` in its review shows its words again.
fn review_not_sent(model: &mut AppModel) {
    model
        .reviews_not_sent
        .extend(model.review_on_its_way.take());
}

/// Closes the publish dialog, which was opened in `session`, when the review on screen is
/// another one by now or belongs to another pull request, and says so: what it would send are
/// the comments of the review on screen. The words are kept for the review they were typed for.
fn close_publish_dialog_of_another(model: &mut AppModel, session: i64) -> Option<String> {
    let Overlay::PublishReview {
        pr_number, shown, ..
    } = &model.overlay
    else {
        return None;
    };
    let number = *pr_number;
    let why = if session != model.session_id {
        "another review is on screen now".to_string()
    } else {
        let now = model.external.pull_request.as_ref();
        belongs_to_another(number, shown.repository.as_ref(), now)?
    };
    let review = take_publish_dialog(model, session)?;
    let kept = if review.words.trim().is_empty() {
        ""
    } else {
        " The summary you typed is kept for it."
    };
    model.reviews_not_sent.push(review);
    Some(format!("Nothing was sent to PR #{number}: {why}.{kept}"))
}

/// Has the publish dialog show the comments there are now. Says what changed since it showed
/// them last, when something did.
fn update_publish_dialog(model: &mut AppModel) -> Option<String> {
    let Overlay::PublishReview {
        pr_number,
        verdict,
        shown,
        defaults,
        outside,
        ..
    } = &mut model.overlay
    else {
        return None;
    };
    let mut now = publish_request(
        *pr_number,
        &model.all_comments,
        &model.comment_labels,
        &model.summary.commented_outside,
    );
    // The dialog stays that of the pull request it was opened for.
    now.repository.clone_from(&shown.repository);
    let why = changed_since_shown(shown, &now)?;
    **shown = now;
    let new = PublishDefaults::for_comments(&model.all_comments);
    // A verdict that was picked stays; the one it opened on follows.
    if *verdict == defaults.verdict {
        *verdict = new.verdict;
    }
    *defaults = new;
    *outside = outside_sentence(&model.all_comments, &model.summary.commented_outside);
    Some(why)
}

/// The comments a review of pull request `number` would send now, without words or a verdict.
fn publish_request(
    number: u64,
    comments: &[ReviewComment],
    labels: &LabelSet,
    outside: &std::collections::BTreeSet<String>,
) -> PublishReviewRequest {
    build_publish_request_from_comments(
        number,
        ReviewVerdict::Comment,
        "",
        comments,
        labels,
        outside,
    )
}

/// Comment `id` was resolved or reopened here (`action`): when it is published to GitHub, the
/// same is offered for its thread there, behind the usual confirmation.
fn follow_published(model: &mut AppModel, id: i64, action: ThreadAction) {
    if !model
        .all_comments
        .iter()
        .any(|c| c.id == id && c.github_comment_id.is_some())
    {
        return;
    }
    let thread = model.published_thread(id).cloned();
    match model
        .thread_actions
        .follow_published(thread.as_ref(), action)
    {
        PublishedFollow::Ask(pending) => {
            let sentence = thread
                .as_ref()
                .map(|t| pending.action.confirm_sentence(t))
                .unwrap_or_default();
            model.overlay = Overlay::ThreadActionConfirm { pending, sentence };
        }
        PublishedFollow::Say(said) => model.status_message = Some(said),
        PublishedFollow::Nothing => {}
    }
}

/// Asks for `action` on `thread`: its confirmation, or the status line says why it cannot be
/// done (another action is on its way, the thread is resolved already, …).
fn ask_thread_action(model: &mut AppModel, thread: &PrReviewThread, action: ThreadAction) {
    match model.thread_actions.ask(thread, action) {
        Ok(pending) => {
            let sentence = pending.action.confirm_sentence(thread);
            model.overlay = Overlay::ThreadActionConfirm { pending, sentence };
        }
        Err(why) => model.status_message = Some(why.to_string()),
    }
}
