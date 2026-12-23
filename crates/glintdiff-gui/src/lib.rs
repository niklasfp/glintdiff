//! Native GPU-rendered desktop branch review app for GlintDiff built with Anomaly Rune.
//!
//! Links `glintdiff-core` in-process (no webview, no JS runtime) and shares `.git/glintdiff.db`
//! concurrently with `glintdiff` (TUI/CLI) and `glintdiff-mcp`.
#![forbid(unsafe_code)]

pub mod about_ui;
pub mod activity_ui;
pub mod answer_ui;
pub mod assistant_panel_ui;
pub mod assistant_ui;
pub mod blame_ui;
pub mod branches_ui;
pub mod cli;
pub mod code_mode_ui;
pub(crate) mod cold_trim;
pub mod comments_ui;
pub mod compare_ui;
pub mod copy_ui;
pub mod crash_ui;
pub mod description_ui;
pub mod dialog_ui;
pub mod focus_ui;
pub mod frame_ui;
pub mod front_matter_ui;
pub mod github_ui;
pub mod history_ui;
pub mod home_detail_ui;
pub mod home_ui;
pub mod link_card_ui;
pub mod links_ui;
pub mod login_env;
pub mod markdown_ui;
pub mod mermaid_ui;
pub mod on_its_way;
pub mod open_items;
pub mod overview_rail_ui;
pub mod panel_toggle;
pub mod places;
pub mod preview;
pub mod pull_request_ui;
pub mod quit_ui;
pub mod renderer;
pub mod repositories_ui;
pub mod repository_ui;
pub mod review_queue_ui;
pub mod rows;
pub mod settings;
pub mod strip_ui;
pub mod submodule_ui;
pub mod suggestion_ui;
pub mod switcher_ui;
pub mod symbols_ui;
pub mod syntax;
pub mod syntax_run;
pub mod theme;
pub mod thread_actions_ui;
pub mod updates_ui;
pub mod views;
pub mod worker;
pub mod worktree_ui;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use glintdiff_core::assistant::ChatMessage;
use glintdiff_core::assistant::code_mode::AssistantMode;
use glintdiff_core::assistant::panel::Subject;
use glintdiff_core::assistant::permission_change::sample::Sample;
use glintdiff_core::assistant::runner::AssistantRunners;
use glintdiff_core::assistant::{
    AssistantChat, PromptContext, QuickAction, RunnerUpdate, TurnLaunch, mcp_server_command,
};
use glintdiff_core::ast::{LineIdentifier, extract_line_identifiers};
use glintdiff_core::classify::TriageBucket;
use glintdiff_core::comment_labels::{LabelPick, LabelSet};
use glintdiff_core::comment_location;
use glintdiff_core::comment_time::Clock;
use glintdiff_core::config::{
    AnimationConfig, AppConfig, AssistantBackend, blocks_settings_save, renderer_startup_warning,
    review_queue_startup_warnings,
};
use glintdiff_core::config_paths::{self, ConfigPaths};
use glintdiff_core::description::Description;
use glintdiff_core::diff::DiffOptions;
use glintdiff_core::error::CoreError;
use glintdiff_core::focus::FocusPane;
use glintdiff_core::font_settings::ResolvedFonts;
use glintdiff_core::git::{DiffTarget, FlatTreeRow, GitRepository, flatten_directory_tree};
use glintdiff_core::link_preview::sample::SampleCard;
use glintdiff_core::nav::{DefinitionMatch, JumpHistory, JumpLocation, PeekSnippet};
use glintdiff_core::providers::{ExternalReviewContext, PublishDefaults, ReviewVerdict};
use glintdiff_core::pull_request::{PullRequestRef, review_title};
use glintdiff_core::references::IssuePin;
use glintdiff_core::review_threads::{CommentFilter, CommentKey, ThreadFolds};
use glintdiff_core::search::{InFileFind, SearchEvent, SearchQuery, SearchRequest, SearchView};
use glintdiff_core::store::{
    AnchorKind, CommentEdit, DerivedStatus, DiffSide, EditOutcome, NewComment, ReviewComment,
    ReviewStatus,
};
use glintdiff_core::symbol_list::SymbolList;
use glintdiff_core::theme::{Theme, ThemeAppearance, ThemeRegistry};
use glintdiff_core::watch::DirtyWatcher;
use glintdiff_core::worker::NavTarget;
pub use glintdiff_core::workspace_view::{
    InspectorTab, MainViewMode, RepoFileInfo, SourceDiffGutter, SourceGutterChange, TreeBadge,
    TreeFilters, WorkspaceView, WorkspaceViews,
};
use glintdiff_core::{
    FocusedFileView, ReviewProgressSummary, ReviewWorkspace, ReviewedFileEntry, SourceFileView,
};
use rune::{AppSpec, Cx, El, Key, KeyEvent, TextEdit, Tx};
use rune_kit::syntax::Highlight;

use crate::focus_ui::Move;
use crate::preview::{PreviewUi, ZoomStep};
use crate::pull_request_ui::{OPEN_PR_INPUT_KEY, OpenPullRequestUi};
use crate::settings::fonts::FontSettingsUi;
use crate::settings::patterns::PatternsUi;
use crate::settings::{GuiSettingsState, SETTINGS_SEARCH_INPUT_KEY};
use crate::theme::GuiTheme;
use crate::worker::{AfterReload, Background};
use glintdiff_core::preview::PreviewKind;

/// What the status bar says while a `g` waits for its second key.
const G_CHORD_HINT: &str = "g: g top, d definition, b blame, p parent, t/T tab, c commits, w switch to, v changes/code, / search, f find, r references, F filter, a ask/code, y request";

pub const DEFAULT_NAV_WIDTH: f32 = 290.0;
pub const MIN_NAV_WIDTH: f32 = 180.0;
pub const MAX_NAV_WIDTH: f32 = 560.0;
pub const DEFAULT_INSPECTOR_WIDTH: f32 = 310.0;
pub const MIN_INSPECTOR_WIDTH: f32 = 220.0;
pub const MAX_INSPECTOR_WIDTH: f32 = 560.0;

pub const PALETTE_INPUT_KEY: &str = "palette-input";
/// Element key of the repository search dialog's query field.
pub const SEARCH_INPUT_KEY: &str = "search-input";
/// Element key of the find bar's query field.
pub const FIND_INPUT_KEY: &str = "find-input";
/// Element key of the search dialog's list.
pub const SEARCH_SCROLL_KEY: &str = "search-scroll";
/// Element key of the sidebar's repository path filter field.
pub const TREE_FILTER_INPUT_KEY: &str = "tree-filter-input";
/// Element key of the scroll view around the command palette's rows.
pub const PALETTE_SCROLL_KEY: &str = "palette-scroll";
pub const COMPOSER_INPUT_KEY: &str = "composer-input";
pub const PUBLISH_INPUT_KEY: &str = "publish-input";
pub const ASSISTANT_INPUT_KEY: &str = "assistant-input";

/// Startup configuration for `glintdiff-gui`.
#[derive(Clone, Debug)]
pub struct GuiConfig {
    pub repo_path: PathBuf,
    pub cli_base: Option<String>,
    pub target: DiffTarget,
    /// Optional `--theme <NAME>` override (takes precedence over `[ui] theme` in `config.toml`).
    pub cli_theme: Option<String>,
    /// `--pr`: a pull request to fetch and switch to once the window is up. The window opens on
    /// `target` with the "Open pull request" prompt showing the fetch, which can be stopped.
    pub open_pr: Option<PullRequestRef>,
    /// `--view`: the view the window opens in.
    pub view: WorkspaceView,
}

impl Default for GuiConfig {
    fn default() -> Self {
        Self {
            repo_path: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            cli_base: None,
            target: DiffTarget::BranchAndWorkingTree,
            cli_theme: None,
            open_pr: None,
            view: WorkspaceView::Review,
        }
    }
}

/// Navigator scope (`Changed` files in diff vs `All Files` in repository).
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

/// File navigator grouping mode (parity with TUI).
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
            Self::FlatChurn => "Churn",
            Self::FlatPath => "Path",
            Self::FlatUnreviewed => "Unreviewed",
        }
    }
}

/// Navigator filter state.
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
            Self::FlaggedOrStaleOnly => "Stale/Flagged",
        }
    }
}

/// Diff layout preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiffLayoutMode {
    #[default]
    SideBySide,
    Unified,
}

impl DiffLayoutMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::SideBySide => Self::Unified,
            Self::Unified => Self::SideBySide,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::SideBySide => "Split",
            Self::Unified => "Unified",
        }
    }
}

/// What a key asks of a list of results that a text field filters.
///
/// The field keeps the keyboard, so typing always filters, and the list takes these keys from
/// it. A focused text field handles the arrow keys, `Tab`, `Enter` and `Escape` itself before
/// the window's [`handle_key`] runs, so [`handle_key`] alone only sees them while nothing has
/// focus. A dialog built this way therefore puts its key handler on its container with
/// `El::on_key_preview` as well (see [`palette_key`]): the handler then gets each key first,
/// wherever the focus is inside the dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListKey {
    /// `↓`, `Tab`, `Ctrl+N`.
    Next,
    /// `↑`, `Shift+Tab`, `Ctrl+P`.
    Previous,
    /// `Enter`.
    Accept,
    /// `Esc`.
    Dismiss,
}

impl ListKey {
    /// The list key `e` is, if any. Every other key is left to the field.
    pub fn from_event(e: &KeyEvent) -> Option<Self> {
        let mods = e.mods;
        match &e.key {
            Key::Enter => return Some(Self::Accept),
            Key::Escape => return Some(Self::Dismiss),
            _ => {}
        }
        // Off macOS `cmd` is set together with `ctrl`, so it cannot tell Ctrl+N from ⌘N; `logo`
        // (⌘ on macOS, the Windows key elsewhere) keeps ⌃⌘N and Win+Ctrl+N out.
        if mods.ctrl && !mods.logo && !mods.alt && !mods.shift {
            let letter = match &e.key {
                Key::Command(c) => Some(c.to_ascii_lowercase()),
                Key::Text(t) if t.chars().count() == 1 => {
                    t.chars().next().map(|c| c.to_ascii_lowercase())
                }
                _ => None,
            };
            return match letter {
                Some('n') => Some(Self::Next),
                Some('p') => Some(Self::Previous),
                _ => None,
            };
        }
        if mods.cmd || mods.ctrl || mods.alt {
            return None;
        }
        match &e.key {
            Key::Down if !mods.shift => Some(Self::Next),
            Key::Up if !mods.shift => Some(Self::Previous),
            Key::Tab if mods.shift => Some(Self::Previous),
            Key::Tab => Some(Self::Next),
            _ => None,
        }
    }
}

/// The row a selection at `index` moves to in a list of `len` rows: one row down for
/// [`ListKey::Next`], one up for [`ListKey::Previous`], stopping at both ends. An index past
/// the end counts as the last row, which is where such a selection is drawn.
pub fn step_selection(index: usize, len: usize, key: ListKey) -> usize {
    let last = len.saturating_sub(1);
    let index = index.min(last);
    match key {
        ListKey::Next => (index + 1).min(last),
        ListKey::Previous => index.saturating_sub(1),
        ListKey::Accept | ListKey::Dismiss => index,
    }
}

/// Element key of the command palette row at `index` of the filtered entries.
pub fn palette_row_key(index: usize) -> String {
    format!("palette-row-{index}")
}

/// Command palette entry group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteGroup {
    Files,
    /// Repo View's own commands, which come before the rest there.
    RepoView,
    Symbols,
    Commands,
}

impl PaletteGroup {
    pub fn heading(self) -> &'static str {
        match self {
            Self::Files => "FILES",
            Self::RepoView => "CODE",
            Self::Symbols => "CHANGED AST SYMBOLS",
            Self::Commands => "COMMANDS",
        }
    }
}

/// Executable command palette action.
#[derive(Clone, Debug)]
pub enum PaletteAction {
    SelectFile(String),
    JumpToSymbol {
        path: String,
        line: u32,
    },
    SetTarget(DiffTarget),
    /// Shows an item of the strip, or takes it out of the strip.
    SwitchToItem(u64),
    CloseItem(u64),
    ToggleLayout,
    ToggleWhitespace,
    TogglePreview,
    ToggleInspector,
    CycleTheme,
    OpenThemePicker,
    SelectTheme(String),
    OpenSettings,
    OpenAbout,
    /// Explicitly check GitHub Releases for a newer signed version of GlintDiff.
    CheckForUpdates,
    /// Restart into a verified staged update (chained through `QuitReason::Update` consent).
    RestartToUpdate,
    OpenCommentComposer,
    SyncExternal,
    OpenPublishModal,
    OpenPullRequest,
    OpenAssistant,
    AssistantQuickAction(QuickAction),
    Reload,
    /// Open Repository: the folder picker.
    OpenRepository,
    /// Show the Worktree Switcher: the main and linked worktrees of the repository.
    SwitchWorktree,
    ToggleAssistantMode,
    /// Go to the request of the Code Mode agent that waits (`gy`).
    ShowPermissionRequest,
    /// A repository of the recent list.
    OpenRecent(PathBuf),
    ClearRecent,
    CloseRepository,
    /// Show Home over what is open.
    ShowHome,
    /// Show Home on a view of the Review Queue.
    ShowReviewQueue,
    /// Ask the hosts for the Review Queue again.
    RefreshReviewQueue,
    /// Open the next pull request of the Review Queue (`N`).
    NextInReviewQueue,
    /// Go to Definition (`gd`) from the cursor line.
    GoToDefinition,
    /// Peek Definition (`K`) from the cursor line.
    PeekDefinition,
    /// Show one of the four tabs.
    ShowTab(frame_ui::WindowTab),
    /// The file and line on screen in Code instead of Changes, or back (`\`).
    CrossOver,
    /// Hide or show the file list.
    ToggleFileList,
    /// Show the comments beside the changes, or hide them.
    ToggleComments,
    /// Search the whole repository (`⇧⌘F`).
    SearchRepository,
    /// Find in the file the Source view shows (`⌘F`).
    FindInFile,
    /// The textual references of the symbol under the cursor (`gr`).
    FindReferences,
    /// Put the keyboard in the sidebar's repository path filter (`gF`).
    FilterFilesByPath,
    /// The next language of the repository tree.
    CycleFileLanguage,
    /// Show or hide the generated and vendored files of the tree.
    ToggleGeneratedFiles,
    /// Show the whole repository tree again.
    ClearFileFilters,
    /// Browse the selected branch or tag read-only in Repo View.
    BrowseAtRef,
    /// Compare the selected branch or tag with the review's base, in Review View.
    CompareRef,
    /// Show the commits of the selected branch or tag.
    ViewBranchCommits,
    /// Leave Browse-at-Ref and show the working tree again.
    ReturnToWorkingTree,
    /// Move keyboard focus to the diff/source overview rail (`↑`/`↓`/`j`/`k`/`n`/`p` step marks, `Esc` returns).
    FocusOverviewRail,
}

/// The commands Repo View's palette lists first, in its own group.
fn repo_view_commands() -> [(&'static str, Option<&'static str>, PaletteAction); 8] {
    [
        (
            "Search Repository…",
            Some("⇧⌘F"),
            PaletteAction::SearchRepository,
        ),
        ("Find in File…", Some("⌘F"), PaletteAction::FindInFile),
        (
            "Find Textual References",
            Some("gr"),
            PaletteAction::FindReferences,
        ),
        (
            "Filter Files by Path",
            Some("gF"),
            PaletteAction::FilterFilesByPath,
        ),
        (
            "Filter Files by Language",
            Some("chip"),
            PaletteAction::CycleFileLanguage,
        ),
        (
            "Show or Hide Generated and Vendored Files",
            Some("chip"),
            PaletteAction::ToggleGeneratedFiles,
        ),
        (
            "Show All Files Again",
            None,
            PaletteAction::ClearFileFilters,
        ),
        (
            "Show This Line in Changes",
            Some("\\"),
            PaletteAction::CrossOver,
        ),
    ]
}

/// Whether `action` is one of the commands Repo View's palette lists in its own group.
fn repo_view_palette_action(action: &PaletteAction) -> bool {
    matches!(
        action,
        PaletteAction::SearchRepository
            | PaletteAction::FindInFile
            | PaletteAction::FindReferences
            | PaletteAction::FilterFilesByPath
            | PaletteAction::CycleFileLanguage
            | PaletteAction::ToggleGeneratedFiles
            | PaletteAction::ClearFileFilters
            | PaletteAction::CrossOver
    )
}

/// Visual grouping for the theme picker popover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemePickerGroup {
    Auto,
    Dark,
    Light,
    Accessibility,
    Custom,
}

impl ThemePickerGroup {
    pub fn heading(self) -> &'static str {
        match self {
            Self::Auto => "SYSTEM",
            Self::Dark => "DARK",
            Self::Light => "LIGHT",
            Self::Accessibility => "ACCESSIBILITY",
            Self::Custom => "CUSTOM",
        }
    }
}

/// One visual item in the theme selector popover.
#[derive(Clone, Debug)]
pub struct ThemePickerEntry {
    pub group: ThemePickerGroup,
    pub spec: String,
    pub label: String,
    pub subtitle: String,
    pub preview_theme: Theme,
}

/// One row in the command palette modal.
#[derive(Clone, Debug)]
pub struct PaletteEntry {
    pub group: PaletteGroup,
    pub label: String,
    pub hint: Option<String>,
    pub action: PaletteAction,
}

/// Active disambiguation picker when `gd` / `⌘+Click` / `K` returns multiple definitions.
#[derive(Clone, Debug)]
pub struct DefinitionPickerState {
    pub query_name: String,
    pub matches: Vec<DefinitionMatch>,
    pub selected: usize,
    pub peek_only: bool,
}

/// Complete state of the GlintDiff Rune desktop application.
pub struct AppState {
    pub config: GuiConfig,
    pub app_config: AppConfig,
    /// The comment labels of `[comments] labels`, read from `app_config` when it is set.
    pub comment_labels: LabelSet,
    pub workspace: Option<ReviewWorkspace>,
    pub watcher: Option<DirtyWatcher>,
    pub startup_error: Option<String>,
    /// No repository is open and that is no failure: the window shows Home. It is
    /// what a start without `--repo` outside any repository shows (from Finder or an
    /// application menu), and what Close Repository goes back to.
    pub no_repository: bool,
    /// Home: whether it covers the review, where the reader is on it, and the details of the
    /// chosen pull request. Session-wide: it outlives the review on screen.
    pub home: home_ui::HomeUi,
    /// The repositories opened before, with what was seen of them. Session-wide, like Home.
    pub repositories: repositories_ui::RepositoriesUi,
    /// The Review Queue: its rows, the chosen view and filter, and the runs that fill it.
    /// Session-wide, like Home.
    pub queue: review_queue_ui::QueueUi,
    /// The preview card of the issue or pull request link under the pointer.
    pub link_card: link_card_ui::LinkCardUi,
    /// The notice about a crash of an earlier run, and the dialog with its report.
    pub crash: crash_ui::CrashUi,
    /// What opens, replaces and closes the repository in this window: the question asked
    /// before unsaved text is given up, and which repository a frame was last built for.
    pub(crate) repository: repository_ui::RepositoryUi,
    /// Whether something was left that is worth a trim of Rune's caches.
    pub(crate) cold_trim: cold_trim::ColdTrim,
    /// Pending quit or update-restart confirmation while unsaved drafts or active assistant tasks
    /// exist.
    pub(crate) quit_confirm: Option<quit_ui::PendingQuit>,

    pub entries: Vec<ReviewedFileEntry>,
    pub summary: ReviewProgressSummary,
    pub all_comments: Vec<ReviewComment>,
    /// The entry the cursor of the Comments tab is on: a comment of the reviewer's by its id,
    /// or a thread from GitHub by the host's id. It stays on its entry when the list is
    /// loaded again, and is dropped with the review it belongs to.
    pub comment_cursor: Option<CommentKey>,
    /// Which comments the Comments tab lists (`H`, or its chips). For as long as the app
    /// runs; never stored.
    pub comment_filter: CommentFilter,
    /// The cards of GitHub threads the reviewer folded or opened by hand, in memory only and
    /// forgotten with the review.
    pub thread_folds: ThreadFolds,
    /// The review's pull request and issues. Set through [`AppState::set_external`], which
    /// also prepares what the PR card draws from it.
    pub external: ExternalReviewContext,
    /// The pull request description, prepared when `external` was set.
    pub pr_description: Description,
    /// That description cut at its alerts, made with it.
    pub(crate) pr_description_document: markdown_ui::Document,
    /// Every comment, reply and review thread body shown, prepared and cut at its alerts once
    /// ([`AppState::refresh_comment_bodies`]).
    pub(crate) comment_bodies: description_ui::CommentBodies,

    pub selected_path: Option<String>,
    pub focused: Option<FocusedFileView>,
    pub old_highlights: syntax::FileHighlights,
    pub new_highlights: syntax::FileHighlights,
    pub old_identifiers: Vec<Vec<LineIdentifier>>,
    pub new_identifiers: Vec<Vec<LineIdentifier>>,
    /// Which workspace view is shown, and what each view remembers.
    pub views: WorkspaceViews,
    /// Repo View's `Commits` navigator, the commit inspector and the `File Info` dossier.
    pub history: history_ui::HistoryUi,
    /// Repo View's `Branches` navigator: the worktrees, local and remote branches and tags,
    /// with their filter and lazily counted ahead/behind.
    pub branches: branches_ui::BranchUi,
    pub file_dossier: history_ui::FileInfoUi,
    pub main_view_mode: MainViewMode,
    pub source_view: Option<SourceFileView>,
    /// The commit whose version of the source is in the pane, when it is not the one the
    /// review shows (blame peeled back to a parent).
    pub source_rev: Option<String>,
    pub source_highlights: syntax::FileHighlights,
    /// Incremental background syntax highlighter state for the main pane.
    pub(crate) syntax: syntax_run::SyntaxUi,
    /// Repo View's blame gutter: whether it shows, its lines and the run on its way.
    pub blame: blame_ui::BlameUi,
    /// Where the source file in the pane changed and where its new-side comments are, while
    /// Repo View shows a file of the active diff target.
    pub source_gutter: Option<SourceDiffGutter>,
    /// The File Info tab's rows for the file in the pane, built when it loads.
    pub file_info: Vec<glintdiff_core::workspace_view::FileInfoRow>,
    /// The identifiers of the source file in the pane, for `⌘+Click` and its code menu.
    pub(crate) source_identifiers: Vec<Vec<LineIdentifier>>,
    /// The navigator's first visible row to restore after a view switch.
    pub(crate) pending_nav_scroll: Option<usize>,
    /// The tabs of the window, the panes beside the main one, and where each tab was left.
    pub frame: frame_ui::FrameUi,
    /// The work the strip on the left lists.
    pub open_items: open_items::OpenItems,
    /// What was asked for that is not on screen yet.
    on_its_way: Option<on_its_way::OnItsWay>,
    /// The row at the top of the main pane, as its list last said.
    pub(crate) top_row: places::TopRow,
    /// The place in a file that is on its way back into the main pane.
    pub(crate) returning_to: Option<places::MainPlace>,
    /// The row the main pane is scrolled to next, by its key within the file, and how far
    /// into it.
    pub(crate) place_scroll: Option<(String, f64)>,
    /// A file and line to open when Repo View's file listing arrives: the handoff's target.
    pub(crate) pending_repo_handoff: Option<(String, u32)>,
    /// Rendered preview of the focused file (Markdown, images).
    pub preview: PreviewUi,
    /// Overview rail beside the Diff and Source views.
    pub overview_rail: overview_rail_ui::OverviewRailUi,

    pub nav_open: bool,
    pub nav_width: f32,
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
    /// The number of the latest listing request, and what the held listing is of: an answer
    /// to another request changes nothing.
    pub repo_files_seq: u64,
    pub repo_files_target: Option<DiffTarget>,
    /// The repository file listing stopped at its cap, so the tree is incomplete.
    pub repo_files_truncated: bool,
    /// Repo View's tree filters: path substring, one language, hide generated and vendored.
    pub tree_filters: TreeFilters,
    /// The listed files the filters show, and how many of the listing they are, worked out
    /// when the listing or a filter changed: never while a frame is drawn.
    pub repo_files_shown: Vec<String>,
    pub repo_files_summary: Option<String>,
    /// The sidebar's path filter field.
    pub tree_filter_path: TextEdit,
    /// The repository search or references list, while its dialog is open.
    pub search: Option<SearchView>,
    /// The number of the next search run.
    pub search_seq: u64,
    /// The search dialog's query field.
    pub search_input: TextEdit,
    /// Whether the search dialog is open.
    pub search_open: bool,
    /// In-file find over the Source view, while its bar is open.
    pub find: Option<InFileFind>,
    /// The find bar's query field.
    pub find_input: TextEdit,

    pub diff_layout: DiffLayoutMode,
    /// The side a selection of code in the Split layout started on, while there is one: the
    /// selection is not drawn on the code of the other side meanwhile, so it shows on the side
    /// it copies (`copy_ui`).
    pub code_selection_side: Option<DiffSide>,
    /// Where that selection starts: while it is the same place it is the same selection.
    pub(crate) code_selection_start: Option<copy_ui::SelectionStart>,
    /// Another file or view came into the main pane: a selection in the rows it replaced is
    /// cleared at the next poll (`copy_ui`), as a selection of text that is no longer shown.
    pub(crate) pending_selection_clear: bool,
    /// Which side of the Split layout the last press went down on, left or right of the line
    /// between the two: the side a selection that press drags out started on (`copy_ui`).
    pub(crate) press_side: Option<DiffSide>,
    pub diff_opts: DiffOptions,
    pub inspector_open: bool,
    pub inspector_width: f32,
    pub inspector_tab: InspectorTab,
    /// The AST Symbols tab: symbols of the focused file, the filter and the cursor (shared
    /// model with the TUI).
    pub symbols: SymbolList,
    /// The text field the filter of the AST Symbols tab is typed into.
    pub symbol_filter: TextEdit,
    /// The keyboard focus is in the AST Symbols tab: its cursor row shows.
    pub symbol_list_focused: bool,

    /// The pane that has the keyboard. Read it through [`AppState::focused_pane`]: a hidden
    /// pane cannot have it.
    pub focus: FocusPane,
    /// The heading or folder of the file navigator its cursor rests on. `None`: the cursor
    /// is on the selected file.
    pub nav_cursor: Option<focus_ui::NavHeading>,
    /// The row the `File Info` tab's cursor rests on.
    pub file_info_cursor: usize,
    /// Where the side panel's tabs are scrolled to, as their viewport last reported.
    pub(crate) side_panel_scroll: focus_ui::TrackedScroll,

    /// The line the cursor of the main pane is on: its side and number (and, on a line a
    /// jump went to, the column). A line of the file, never a row of the list.
    pub active_diff_cursor: Option<(DiffSide, u32, Option<usize>)>,
    pub highlighted_line: Option<(String, u32, DiffSide)>,
    pub pending_scroll_key: Option<String>,
    /// A row revealed right after `pending_scroll_key`: the card of the comment a jump went
    /// to, under the line the key names, so that both are in view.
    pub(crate) pending_scroll_then: Option<String>,
    /// The main pane is to start at its top: a file arrived that is not the one it showed.
    pub(crate) pending_scroll_top: bool,
    pub nav_modifier_held: bool,
    pub pending_g: bool,
    pub jump_history: JumpHistory,
    pub def_picker: Option<DefinitionPickerState>,
    pub peek_snippet: Option<PeekSnippet>,
    pub peek_highlights: Vec<Vec<Highlight>>,

    pub theme_registry: ThemeRegistry,
    /// Where the settings are kept: the file Settings names and Save writes. Resolved once at
    /// startup, after the login shell's environment was taken on; nothing is known in a state
    /// built without one (`ConfigPaths::default()`).
    pub config_paths: ConfigPaths,
    /// How this run's window draws and why, which Settings compares with `[ui] renderer`.
    /// `None` in a headless render and in tests, which make no choice.
    pub renderer: Option<renderer::RendererChoice>,
    pub theme_spec: String,
    pub theme_picker_open: bool,
    pub theme_picker_saved_spec: Option<String>,
    pub theme_picker_index: usize,
    pub about_open: bool,
    /// The About dialog's tab, and how far its opening motion has come (in seconds), which the
    /// poll advances while the dialog is open. The motion shows the still frame under reduced
    /// motion.
    pub about_tab: glintdiff_core::about::AboutTab,
    pub(crate) about_motion_seconds: f64,
    /// Signed update checker and desktop self-updater (`rune-update`).
    pub updates: updates_ui::GuiUpdater,
    /// When the motion began on the window's clock; `None` until the first poll after the
    /// dialog opened, and in a state whose motion a scene settled.
    pub(crate) about_motion_started: Option<f64>,
    /// Whether the OS appearance is dark, as the last frame's view read it: used when preparing
    /// theme-dependent preview diagrams outside a frame under `"auto"`.
    pub(crate) system_dark: std::cell::Cell<bool>,
    /// Whether the system asked for reduced motion, as the last frame's view read it: the poll
    /// has no other way to know, and it must not wake for a motion the view does not draw.
    pub(crate) system_reduced_motion: std::cell::Cell<bool>,
    /// When Copy diagnostics copied the tab, for how long its confirmation stays.
    pub(crate) about_copied_at: Option<f64>,
    pub pending_focus: Option<&'static str>,
    /// Files changed since they were listed or read. It stands until the reviewer rereads:
    /// a list that is read again after a mark or a comment says nothing about the text in the
    /// pane, which may still be the one from before ([`Self::reading`]).
    pub dirty_banner: bool,
    /// Which version of the file in the pane is shown, and who changed the file since.
    pub reading: glintdiff_core::shown_file::Reading,
    /// The view the file in the pane was loaded for last, and for which target: the version the
    /// pane holds stays with it from one view to the other ([`Self::shown_version`]).
    pub(crate) shown_as: Option<(MainViewMode, DiffTarget)>,
    /// The file in the pane is to be compared with the one on disk once the load on its way has
    /// ended, and the agent that was at work: `None` inside for none.
    pub(crate) look_after_load: Option<Option<&'static str>>,
    /// The agent of the Code Mode turn that runs or ran last. Settings can name another one
    /// while it runs.
    pub code_agent: Option<glintdiff_core::assistant::code_mode::CodeAgent>,
    pub status_message: Option<String>,

    pub palette_open: bool,
    pub palette_query: TextEdit,
    pub palette_index: usize,

    pub composer_open: bool,
    /// The label selected in the composer.
    pub composer_label: LabelPick,
    pub composer_line: Option<u32>,
    /// The side of the diff `composer_line` is a line of.
    pub composer_side: DiffSide,
    pub composer_hunk_hash: Option<String>,
    pub composer_snippet: Option<String>,
    pub composer_body: TextEdit,
    /// The stored comment the composer edits, and the file it is on; `None` writes a new one.
    pub composer_editing: Option<EditTarget>,
    /// Where the times of comments and replies are read against: the system clock, or a
    /// fixed one in tests and headless scenes.
    pub clock: Clock,

    pub publish_open: bool,
    pub publish_verdict: ReviewVerdict,
    /// The verdict the publish dialog opened with and how many of the comments it sends block.
    pub publish_defaults: PublishDefaults,
    pub publish_summary: TextEdit,

    /// Thread actions on GitHub: the one on its way and the replies kept per thread.
    pub thread_actions: glintdiff_core::thread_actions::ThreadActions,
    /// The reply dialog or the confirmation of a thread action, while it is open.
    pub thread_dialog: Option<crate::thread_actions_ui::ThreadDialog>,
    /// The text of the reply dialog.
    pub thread_reply: TextEdit,

    /// Review assistant transcript and pending draft comments (shared model with the TUI).
    pub assistant: AssistantChat,
    /// The background runners that answer the assistant without blocking the UI: one for
    /// Ask, one for Code Mode, whose turns never overlap.
    pub assistant_runners: AssistantRunners,
    pub assistant_input: TextEdit,
    /// What the assistant's panel keeps from frame to frame: its places, the steps that are
    /// open, and what of a card is in view.
    pub assistant_panel: assistant_panel_ui::AssistantPanel,
    /// Ask (read-only) or Code Mode, in the `AI` tab.
    pub assistant_mode: AssistantMode,
    /// The Code Mode conversation, kept apart from the read-only one.
    pub code_assistant: AssistantChat,
    /// The answers of both conversations as they are drawn ([`AppState::refresh_answers`]).
    pub assistant_answers: answer_ui::AnswerBodies,
    pub code_answers: answer_ui::AnswerBodies,
    /// The worktree whose trust for Code Mode is being asked about, while the question is open.
    pub code_trust: Option<PathBuf>,
    /// Whether the trust question's text opens scrolled to its end: set only by the scene that
    /// shows a short window's question at its end, since a scene cannot scroll.
    pub code_trust_opens_at_end: bool,
    /// What Code Mode needs from the disk (the worktree's directory, the trust), read on a
    /// thread of its own while it can run here ([`AppState::poll_code_disk`]).
    pub code_disk: glintdiff_core::assistant::code_mode::CodeModeDisk,
    /// The worktrees trusted for Code Mode as Settings lists them, and the thread that reads
    /// and changes them. Not part of the Settings draft.
    pub trusted: glintdiff_core::trusted_worktrees::TrustedWorktrees,
    /// The reviewer asked for Code Mode (or trusted the worktree) while the disk was still
    /// being read: the answer decides, when it comes.
    pub code_wanted: bool,
    /// The reviewer asked for Code Mode and the assistant's backend or agent has none: the
    /// `AI` tab says why and offers Settings → Assistant while that is still so
    /// ([`code_mode_ui::render_agent_note`]).
    pub code_mode_note: bool,
    /// When the card of the request that waits became visible: it can be allowed only a moment
    /// later. Kept by the frames that build it ([`code_mode_ui::card_built`]).
    pub permission_arming: std::cell::Cell<glintdiff_core::assistant::code_mode::PermissionArming>,
    /// The request whose card the frame being built shows, if any.
    pub permission_card_built: std::cell::Cell<Option<u64>>,
    /// The time that is counted by.
    pub card_clock: glintdiff_core::assistant::code_mode::CardClock,
    /// The request whose card can be allowed and shows that it can.
    permission_ready: Option<u64>,
    /// For a scene, which draws one moment: its card can be allowed.
    pub still_card_ready: bool,
    /// The press on a button of a card that began in time.
    permission_press: Option<code_mode_ui::CardPress>,
    /// Whether what a card says has more than shows without scrolling, and the request that is
    /// about.
    pub permission_asked_scrolls: Option<(u64, bool)>,
    /// The same of the change on it, as its scroll view last said.
    pub permission_change_scrolls: Option<(u64, bool)>,
    /// The same of what the request is about, above the change.
    pub permission_request_scrolls: Option<(u64, bool)>,
    /// The rows of that, kept from frame to frame.
    permission_request_rows: RefCell<Option<Rc<code_mode_ui::RequestRows>>>,
    /// Whether the window is on screen, as the window last said ([`code_mode_ui::window_visibility`]).
    /// A permission card counts as seen only while it is and the window has the keyboard.
    pub window_visible: bool,
    /// Whether the window has the keyboard, as the window last said ([`code_mode_ui::window_focus`]).
    pub window_focused: bool,

    pub settings: GuiSettingsState,
    /// Font picker inputs, installed-font list and the families applied to Rune.
    pub fonts_ui: FontSettingsUi,
    /// The repository's issue tracker patterns as Settings shows them. Not part of the
    /// Settings draft: a change is stored when it is made.
    pub patterns_ui: PatternsUi,
    /// The "Open pull request" prompt and its background fetch.
    pub open_pr: OpenPullRequestUi,
    /// The main and linked worktrees, as the worker last listed them, and the switcher over
    /// the window.
    pub worktrees: Vec<glintdiff_core::refs::WorktreeInfo>,
    pub worktrees_loading: bool,
    pub worktrees_error: Option<String>,
    pub worktrees_seq: u64,
    pub switcher: switcher_ui::SwitcherUi,
    /// The worker thread that does the repository work, and what is on its way to or from it.
    pub(crate) background: Background,
    /// The rows of the long lists (diff, Source view, navigator, palette), kept until their
    /// data changes.
    pub(crate) rows: rows::RowCache,
}

impl AppState {
    /// Initializes desktop state from `GuiConfig`, opening the repository and loading initial stats.
    pub fn from_config(config: GuiConfig, enable_watcher: bool) -> Self {
        Self::from_config_at(config, &Self::startup_paths(), enable_watcher)
    }

    /// Where a start looks for the settings and the custom themes.
    fn startup_paths() -> ConfigPaths {
        // The unit tests start from the built-in defaults: a test that read the developer's own
        // `config.toml` and themes would pass or fail depending on their settings. No paths
        // means nothing to read.
        #[cfg(test)]
        let paths = ConfigPaths::default();
        #[cfg(not(test))]
        let paths = ConfigPaths::resolve();
        paths
    }

    /// Initializes desktop state with the settings and custom themes found at `paths`, which
    /// are also what Settings shows as its file and where Save writes.
    pub fn from_config_at(config: GuiConfig, paths: &ConfigPaths, enable_watcher: bool) -> Self {
        let app_config = paths.load().unwrap_or_default();
        let theme_registry = ThemeRegistry::load_from_dirs(&app_config, &paths.theme_dirs());
        let mut state =
            Self::from_config_with_app_config(config, app_config, theme_registry, enable_watcher);
        state.config_paths = paths.clone();
        state
    }

    /// For a start that opens a window: when the settings are read from where macOS kept them
    /// before, the status bar says where they live now. It comes after anything startup itself
    /// had to report (a theme that could not be loaded), so neither hides the other, and it is
    /// said once: a later change of review does not repeat it. A headless render says it on
    /// stderr instead (`main.rs`), so that its picture does not depend on where the settings of
    /// whoever renders it are kept.
    pub fn with_moved_settings_notice(mut self) -> Self {
        self.status_message = config_paths::startup_status(
            self.status_message.take(),
            self.config_paths.moved_notice(),
        );
        self
    }

    /// Initializes desktop state with explicit `AppConfig` and `ThemeRegistry` (hermetic for tests).
    ///
    /// Waits for the change list, the first file and the stats of every row, so what is drawn
    /// next is the review: this is how headless renders, scenes and tests start.
    pub fn from_config_with_app_config(
        config: GuiConfig,
        app_config: AppConfig,
        theme_registry: ThemeRegistry,
        enable_watcher: bool,
    ) -> Self {
        Self::build(config, app_config, theme_registry, enable_watcher, true)
    }

    /// The state the window starts with: the repository is opened and the worker is asked for
    /// the change list, but nothing is waited for. The first frame is drawn without the list,
    /// which arrives as an answer, followed by the first file and the stats of the rows.
    pub fn from_config_in_background(config: GuiConfig, enable_watcher: bool) -> Self {
        Self::from_config_in_background_at(config, &Self::startup_paths(), enable_watcher)
    }

    /// [`Self::from_config_in_background`] with the settings and custom themes found at
    /// `paths`.
    pub fn from_config_in_background_at(
        config: GuiConfig,
        paths: &ConfigPaths,
        enable_watcher: bool,
    ) -> Self {
        let app_config = paths.load().unwrap_or_default();
        let theme_registry = ThemeRegistry::load_from_dirs(&app_config, &paths.theme_dirs());
        let mut state = Self::from_config_with_app_config_in_background(
            config,
            app_config,
            theme_registry,
            enable_watcher,
        );
        state.config_paths = paths.clone();
        state
    }

    /// [`Self::from_config_in_background`] with explicit `AppConfig` and `ThemeRegistry`.
    pub fn from_config_with_app_config_in_background(
        config: GuiConfig,
        app_config: AppConfig,
        theme_registry: ThemeRegistry,
        enable_watcher: bool,
    ) -> Self {
        Self::build(config, app_config, theme_registry, enable_watcher, false)
    }

    fn build(
        config: GuiConfig,
        app_config: AppConfig,
        theme_registry: ThemeRegistry,
        enable_watcher: bool,
        wait_for_answers: bool,
    ) -> Self {
        let mut state = Self::shell(config, app_config, theme_registry);
        state.repository.watch = enable_watcher;
        state.background.set_wait(wait_for_answers);

        match ReviewWorkspace::open(
            &state.config.repo_path,
            state.config.cli_base.as_deref(),
            state.config.target.clone(),
        ) {
            Ok(ws) => state.attach(ws),
            Err(e) => {
                state.startup_error = Some(e.to_string());
            }
        }
        if state.view() == WorkspaceView::Repo {
            state.ensure_repo_files_loaded();
        }
        state.open_pull_request_of_config();
        state
    }

    /// The state of a window that has no repository attached yet: the settings, the theme
    /// and every per-review field as a start has it. [`Self::attach`] gives it a repository.
    ///
    /// A start and a switch to another repository both begin here, so a field that belongs
    /// to a review is as new after a switch as after a start, without a list of them.
    fn shell(config: GuiConfig, app_config: AppConfig, theme_registry: ThemeRegistry) -> Self {
        let (comment_labels, label_warnings) = app_config.comments.label_set();
        let mut collapsed_buckets = HashSet::new();
        collapsed_buckets.insert(TriageBucket::GeneratedOrBinary);

        let theme_spec = config
            .cli_theme
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| app_config.ui.theme.clone());
        let initial_res =
            theme_registry.resolve(&theme_spec, true, app_config.ui.theme_overrides.as_ref());
        let initial_status = initial_res
            .fallback_warning
            .or_else(|| theme_registry.warnings.first().cloned())
            .or_else(|| label_warnings.into_iter().next())
            .or_else(|| {
                review_queue_startup_warnings(&app_config)
                    .into_iter()
                    .next()
            })
            .or_else(|| renderer_startup_warning(&app_config));
        let opening_view = config.view;
        let views = WorkspaceViews::opening_in(opening_view);

        Self {
            inspector_open: app_config.ui.inspector_open,
            diff_opts: DiffOptions {
                context_lines: app_config.diff.context_lines,
                ignore_whitespace: app_config.diff.ignore_whitespace,
                expand_all_context: false,
                expanded_gaps: BTreeMap::new(),
            },
            preview: PreviewUi::new(app_config.diff.preview),
            overview_rail: overview_rail_ui::OverviewRailUi::new(),
            config,
            app_config,
            comment_labels,
            workspace: None,
            watcher: None,
            startup_error: None,
            no_repository: false,
            home: home_ui::HomeUi::default(),
            repositories: repositories_ui::RepositoriesUi::default(),
            queue: review_queue_ui::QueueUi::default(),
            link_card: Default::default(),
            crash: crash_ui::CrashUi::default(),
            repository: repository_ui::RepositoryUi::default(),
            cold_trim: cold_trim::ColdTrim::default(),
            quit_confirm: None,
            entries: Vec::new(),
            summary: ReviewProgressSummary::default(),
            all_comments: Vec::new(),
            comment_cursor: None,
            comment_filter: CommentFilter::default(),
            thread_folds: ThreadFolds::default(),
            external: ExternalReviewContext::default(),
            pr_description: Description::Empty,
            pr_description_document: markdown_ui::Document::default(),
            comment_bodies: Default::default(),
            selected_path: None,
            focused: None,
            old_highlights: syntax::FileHighlights::default(),
            new_highlights: syntax::FileHighlights::default(),
            old_identifiers: Vec::new(),
            new_identifiers: Vec::new(),
            main_view_mode: if opening_view == WorkspaceView::Repo {
                MainViewMode::Source
            } else {
                MainViewMode::Diff
            },
            views,
            history: history_ui::HistoryUi::new(),
            branches: branches_ui::BranchUi::new(),
            file_dossier: history_ui::FileInfoUi::default(),
            source_view: None,
            source_rev: None,
            blame: blame_ui::BlameUi::default(),
            source_highlights: syntax::FileHighlights::default(),
            syntax: syntax_run::SyntaxUi::default(),
            source_gutter: None,
            file_info: Vec::new(),
            source_identifiers: Vec::new(),
            pending_nav_scroll: None,
            frame: frame_ui::FrameUi::default(),
            open_items: open_items::OpenItems::default(),
            on_its_way: None,
            top_row: places::TopRow::default(),
            returning_to: None,
            place_scroll: None,
            pending_repo_handoff: None,
            nav_open: true,
            nav_width: DEFAULT_NAV_WIDTH,
            nav_scope: if opening_view == WorkspaceView::Repo {
                NavScope::AllFiles
            } else {
                NavScope::Changed
            },
            nav_mode: NavViewMode::TriageGroups,
            nav_filter: NavFilter::All,
            collapsed_buckets,
            collapsed_dirs: HashSet::new(),
            repo_files: Vec::new(),
            repo_file_info: Vec::new(),
            repo_files_loaded: false,
            repo_files_seq: 0,
            repo_files_target: None,
            repo_files_truncated: false,
            tree_filters: TreeFilters::default(),
            repo_files_shown: Vec::new(),
            repo_files_summary: None,
            tree_filter_path: TextEdit::default(),
            search: None,
            search_seq: 0,
            search_input: TextEdit::default(),
            search_open: false,
            find: None,
            find_input: TextEdit::default(),
            diff_layout: DiffLayoutMode::SideBySide,
            code_selection_side: None,
            code_selection_start: None,
            pending_selection_clear: false,
            press_side: None,
            inspector_width: DEFAULT_INSPECTOR_WIDTH,
            inspector_tab: InspectorTab::default_for(opening_view),
            symbols: SymbolList::default(),
            symbol_filter: TextEdit::default(),
            symbol_list_focused: false,
            focus: FocusPane::default(),
            nav_cursor: None,
            file_info_cursor: 0,
            side_panel_scroll: focus_ui::TrackedScroll::default(),
            active_diff_cursor: None,
            highlighted_line: None,
            pending_scroll_key: None,
            pending_scroll_then: None,
            pending_scroll_top: false,
            nav_modifier_held: false,
            pending_g: false,
            jump_history: JumpHistory::default(),
            def_picker: None,
            peek_snippet: None,
            peek_highlights: Vec::new(),
            theme_registry,
            config_paths: ConfigPaths::default(),
            renderer: None,
            theme_spec: initial_res.requested,
            theme_picker_open: false,
            theme_picker_saved_spec: None,
            theme_picker_index: 0,
            about_open: false,
            about_tab: glintdiff_core::about::AboutTab::About,
            about_motion_seconds: glintdiff_core::about::MOTION_SECONDS,
            updates: updates_ui::GuiUpdater::default(),
            about_motion_started: None,
            system_dark: std::cell::Cell::new(true),
            system_reduced_motion: std::cell::Cell::new(false),
            about_copied_at: None,
            pending_focus: None,
            dirty_banner: false,
            reading: Default::default(),
            shown_as: None,
            look_after_load: None,
            code_agent: None,
            status_message: initial_status,
            palette_open: false,
            palette_query: TextEdit::default(),
            palette_index: 0,
            composer_open: false,
            composer_label: LabelPick::default(),
            composer_editing: None,
            clock: Clock::default(),
            composer_line: None,
            composer_side: DiffSide::New,
            composer_hunk_hash: None,
            composer_snippet: None,
            composer_body: TextEdit::default(),
            publish_open: false,
            publish_verdict: ReviewVerdict::Comment,
            publish_defaults: PublishDefaults::for_comments(&[]),
            publish_summary: TextEdit::default(),
            thread_actions: Default::default(),
            thread_dialog: None,
            thread_reply: TextEdit::default(),
            assistant: AssistantChat::default(),
            assistant_runners: AssistantRunners::default(),
            assistant_input: TextEdit::default(),
            assistant_panel: Default::default(),
            assistant_mode: AssistantMode::default(),
            code_assistant: AssistantChat::default(),
            assistant_answers: Default::default(),
            code_answers: Default::default(),
            code_trust: None,
            code_trust_opens_at_end: false,
            code_disk: Default::default(),
            trusted: Default::default(),
            code_wanted: false,
            code_mode_note: false,
            permission_arming: Default::default(),
            permission_card_built: Default::default(),
            card_clock: Default::default(),
            permission_ready: None,
            still_card_ready: false,
            permission_press: None,
            permission_asked_scrolls: None,
            permission_change_scrolls: None,
            permission_request_scrolls: None,
            permission_request_rows: RefCell::new(None),
            window_visible: true,
            window_focused: true,
            settings: GuiSettingsState::default(),
            fonts_ui: FontSettingsUi::default(),
            patterns_ui: PatternsUi::default(),
            open_pr: OpenPullRequestUi::default(),
            worktrees: Vec::new(),
            worktrees_loading: false,
            worktrees_error: None,
            worktrees_seq: 0,
            switcher: switcher_ui::SwitcherUi::default(),
            background: Background::default(),
            rows: rows::RowCache::default(),
        }
    }

    /// Gives the window the repository `ws` was opened on: its watcher, its assistant
    /// conversation and its worker, which is asked for the change list. A headless start
    /// waits for the list, the first diff and the stats of the rows, so its first frame shows
    /// the review; a window does not, and draws its next frame before them.
    fn attach(&mut self, ws: ReviewWorkspace) {
        if self.repository.watch {
            self.watcher = DirtyWatcher::start(
                ws.git.workdir(),
                ws.git.git_dir(),
                Duration::from_millis(300),
            )
            .ok();
        }
        // Restore the persisted assistant conversation (shared with the TUI via SQLite).
        self.load_assistant_runners(AssistantRunners::load(&ws, &self.app_config.assistant));
        self.workspace = Some(ws);
        self.startup_error = None;
        self.no_repository = false;
        self.follow_review();
        self.start_worker();
        self.list_changes_at_start();
        if self.view() == WorkspaceView::Repo {
            self.ensure_repo_files_loaded();
        }
        self.remember_open_repository();
    }

    /// Attaches a repository that was already opened (along with its watcher, assistant
    /// history, and updated recent list) on a background thread, without blocking the UI
    /// thread.
    pub(crate) fn attach_opened(&mut self, opened: repository_ui::OpenedRepository) {
        self.watcher = opened.watcher;
        self.load_assistant_runners(opened.assistant_runners);
        self.workspace = Some(opened.workspace);
        self.startup_error = None;
        self.no_repository = false;
        self.follow_review();
        self.start_worker();
        self.show_arriving_item();
        self.list_changes_at_start();
        if self.view() == WorkspaceView::Repo {
            self.ensure_repo_files_loaded();
        }
        if let Some(result) = opened.recent {
            self.apply_recent_record(result);
        }
    }

    /// `--pr`, or a pull request handed along with the repository to open it in: the prompt
    /// opens with it and the fetch starts. Without a repository nothing is fetched.
    fn open_pull_request_of_config(&mut self) {
        let Some(reference) = self.config.open_pr.take() else {
            return;
        };
        if self.workspace.is_some() {
            self.item_is_passing();
            self.fetch_pull_request_here(reference);
        } else {
            // No repository to fetch it into yet: the prompt has it typed, and Enter settles
            // where it is opened.
            self.open_pull_request_prompt();
            self.open_pr.input = TextEdit::new(reference.to_string());
        }
    }

    /// Puts `notice` in the status bar, ahead of anything startup itself had to say there: it
    /// is about the whole session (the login shell's environment could not be read), where a
    /// startup status is about one setting. It also takes the place of the notice about moved
    /// settings ([`Self::with_moved_settings_notice`]): without the shell's environment an
    /// `XDG_CONFIG_HOME` from the shell's startup files is missing, so the paths that notice
    /// names may not be the ones a start with it would use.
    pub fn with_startup_notice(mut self, notice: Option<String>) -> Self {
        if notice.is_some() {
            self.status_message = notice;
        }
        self
    }

    /// For a window: how it was opened to draw, so Settings can say when the setting is not
    /// what this run draws with.
    pub fn with_renderer(mut self, choice: renderer::RendererChoice) -> Self {
        self.renderer = Some(choice);
        self
    }

    /// For a start without `--repo`. When there is simply no repository at the working directory,
    /// that is not a failure to report: the app shows how to open one. Every other startup error,
    /// and a path named with `--repo`, keeps the error.
    pub fn without_repo_argument(mut self) -> Self {
        self.no_repository = self.startup_error.is_some()
            && matches!(
                GitRepository::discover(&self.config.repo_path),
                Err(CoreError::Git(_))
            );
        self
    }

    /// The quick actions of the `AI` tab: those of this view and of the assistant's mode.
    pub fn quick_actions(&self) -> &'static [QuickAction] {
        QuickAction::offered(self.view(), self.assistant_mode)
    }

    /// What the reviewer is looking at, sent along with an assistant question.
    pub fn assistant_context(&self) -> PromptContext {
        // The cursor is in the file the pane shows, and a hunk is only what a diff has: the
        // diff that was loaded last stays behind a source, also of another file.
        let cursor = self
            .active_diff_cursor
            .filter(|_| self.shows_selected_file())
            .map(|(side, line, _)| (side, line));
        let diff = self
            .focused
            .as_ref()
            .filter(|_| self.main_view_mode == MainViewMode::Diff);
        let hunk = cursor.and_then(|(side, line)| {
            diff.and_then(|f| {
                f.diff
                    .hunks
                    .iter()
                    .find(|h| {
                        h.lines.iter().any(|l| match side {
                            DiffSide::New => l.new_line == Some(line),
                            DiffSide::Old => l.old_line == Some(line),
                        })
                    })
                    .map(|h| (h.index, h.header.clone()))
            })
        });
        let (branch, base_ref, target_label) = match &self.workspace {
            Some(ws) => (
                review_title(&ws.context, self.external.pull_request.as_ref()).to_string(),
                ws.context.base_ref.clone(),
                ws.target.label(),
            ),
            None => Default::default(),
        };
        PromptContext {
            branch,
            base_ref,
            target_label,
            files_on_disk_differ: !self.config.target.is_checked_out(),
            focused_path: self.selected_path.clone(),
            cursor,
            hunk,
            issue_keys: self.external.issue_keys.clone(),
            primary_issue: self.external.primary_issue_line(),
        }
    }

    /// Ends a `g` chord: the next key means what it means on its own, and the hint the `g`
    /// put in the status bar goes with it.
    pub fn end_g_chord(&mut self) {
        if self.pending_g && self.status_message.as_deref() == Some(G_CHORD_HINT) {
            self.status_message = None;
        }
        self.pending_g = false;
    }

    /// The view the workspace shows.
    pub fn view(&self) -> WorkspaceView {
        self.views.active()
    }

    /// The navigator cursor as a key the view's memory can hold.
    fn nav_cursor_key(&self) -> Option<String> {
        match &self.nav_cursor {
            Some(focus_ui::NavHeading::Bucket(bucket)) => {
                Some(format!("bucket:{}", bucket.label()))
            }
            Some(focus_ui::NavHeading::Dir(dir)) => Some(format!("dir:{dir}")),
            None => self.selected_path.clone(),
        }
    }

    /// Puts the navigator cursor back where `key` says it was.
    fn restore_nav_cursor(&mut self, key: Option<&str>) {
        let Some(key) = key else { return };
        if let Some(path) = key.strip_prefix("dir:") {
            self.nav_cursor = Some(focus_ui::NavHeading::Dir(path.to_string()));
        } else if let Some(label) = key.strip_prefix("bucket:") {
            self.nav_cursor = TriageBucket::ALL
                .into_iter()
                .find(|bucket| bucket.label() == label)
                .map(focus_ui::NavHeading::Bucket);
        } else {
            self.nav_cursor = None;
        }
    }

    pub(crate) fn remember_view_state(&mut self) {
        let tab = self.inspector_tab;
        self.keep_keyboard();
        let place = self.main_place();
        if !self.changes_are_listed() && place.is_none() {
            // Nothing of the view is on screen yet: what is remembered of it still holds.
            self.views.memory_mut().inspector_tab = Some(tab);
            return;
        }
        let cursor = self.nav_cursor_key();
        let collapsed: std::collections::BTreeSet<String> =
            self.collapsed_dirs.iter().cloned().collect();
        let last_path = self
            .shown_path()
            .map(str::to_string)
            .or_else(|| self.selected_path.clone());
        let last_line = self
            .active_diff_cursor
            .map(|(_, line, _)| line)
            .unwrap_or(1);
        let mode = self.main_view_mode;
        let nav_scroll = self.nav_top_row();
        let memory = self.views.memory_mut();
        memory.inspector_tab = Some(tab);
        memory.nav_cursor = cursor;
        if let Some(row) = nav_scroll {
            memory.nav_scroll = row;
        }
        memory.collapsed_dirs = collapsed;
        memory.last_path = last_path;
        memory.last_line = last_line;
        memory.main_view_mode = mode;
        if self.tab_shows_file() && place.is_some() {
            match self.view() {
                WorkspaceView::Review => self.frame.changes_place = place,
                WorkspaceView::Repo => self.frame.code_place = place,
            }
            // A file on its way is in that place: the tab asks for it again when it is back.
            self.drop_load();
        }
    }

    /// The row at the top of the file list, or `None` while the list does not show it: another
    /// tab is on screen, the list is hidden, or it has not been brought back to its row yet.
    fn nav_top_row(&self) -> Option<usize> {
        let in_view = self.nav_rows_in_view();
        let shows = self.tab_shows_file() && self.pending_nav_scroll.is_none();
        (shows && !in_view.is_empty()).then_some(in_view.start)
    }

    /// Brings the file list back to the row it had at its top, once the list is on screen and
    /// has its files. Until then the row stays asked for.
    fn apply_nav_scroll(&mut self, tx: &mut Tx) -> bool {
        let Some(row) = self.pending_nav_scroll else {
            return false;
        };
        let listed = match self.tab() {
            frame_ui::WindowTab::Changes => self.changes_are_listed(),
            frame_ui::WindowTab::Code => self.repo_files_loaded,
            frame_ui::WindowTab::Overview | frame_ui::WindowTab::History => false,
        };
        if !listed || self.covers_review() || self.panes().list.is_none() {
            return false;
        }
        self.pending_nav_scroll = None;
        let rows = self.nav_rows();
        let Some(last) = rows.len().checked_sub(1) else {
            return false;
        };
        let key = rows.key(row.min(last), &self.entries);
        tx.scroll_to_anchor(rune::ScrollAnchor::new(key, 0.0));
        true
    }

    pub(crate) fn restore_view_state(&mut self) {
        let view = self.view();
        let tabs = match view {
            WorkspaceView::Review => frame_ui::WindowTab::Changes,
            WorkspaceView::Repo => frame_ui::WindowTab::Code,
        }
        .panel_tabs();
        self.inspector_tab = self
            .views
            .memory()
            .inspector_tab
            .filter(|tab| tabs.contains(tab))
            .unwrap_or(tabs[0]);
        self.collapsed_dirs = self.views.memory().collapsed_dirs.iter().cloned().collect();
        let cursor = self.views.memory().nav_cursor.clone();
        self.restore_nav_cursor(cursor.as_deref());
        self.pending_nav_scroll = Some(self.views.memory().nav_scroll);
    }

    /// Makes `view` the one that shows, with its list, folders and side panel as they were.
    /// What the view left behind is remembered. No file is opened: the caller says which.
    pub(crate) fn enter_view(&mut self, view: WorkspaceView) {
        if self.view() == view {
            return;
        }
        self.remember_view_state();
        self.leave_history();
        // A commit read over the source belongs to Repo View; another view closes it.
        self.history.close_commit();
        self.views.set_active(view);
        // Another tab of the worktree leaves Code Mode as it is, but a ref Repo View remembers is
        // not the worktree: the agent is stopped before anything of it shows.
        if self.is_read_only_browse() {
            self.leave_code_mode();
        }
        self.restore_view_state();
        self.frame.overview = false;
        self.pending_repo_handoff = None;
        self.nav_scope = frame_ui::nav_scope_of(view);
        self.nav_rows_changed();
    }

    /// Switches to the files of `view`, keeping what the view left behind and handing the file
    /// and line in the main pane over to the other view.
    pub fn switch_workspace_view(&mut self, view: WorkspaceView, tx: Option<&mut Tx>) {
        if self.view() == view {
            self.show_file_tab();
            return;
        }
        let path = self
            .shown_path()
            .map(str::to_string)
            .or_else(|| self.selected_path.clone())
            .or_else(|| self.views.memory().last_path.clone());
        let line = self
            .active_diff_cursor
            .map(|(_, line, _)| line)
            .unwrap_or(1);
        self.enter_view(view);
        self.keyboard_to_kept_pane();
        match view {
            WorkspaceView::Repo => {
                // Repo View shows one text and never a diff. The file opens when the listing
                // is there, which may be the answer to the request made here.
                self.main_view_mode = MainViewMode::Source;
                self.pending_repo_handoff = path.map(|path| (path, line));
                // The held listing may be of another target (the review's, or a ref another
                // walk remembered): the handoff waits for the answer when it is.
                self.ensure_repo_files_loaded();
                if self.repo_files_loaded
                    && self.repo_files_target.as_ref() == Some(&self.repo_target())
                {
                    self.resolve_repo_handoff(tx);
                }
            }
            WorkspaceView::Review => {
                let memory = self.views.memory();
                // The file Repo View showed when the review changes it, at the line the
                // reviewer read there; otherwise the last changed file Review View showed,
                // at its own remembered line.
                let target = path
                    .filter(|path| self.entries.iter().any(|entry| &entry.stat.path == path))
                    .map(|path| (path, line))
                    .or_else(|| {
                        let path = memory.last_path.clone()?;
                        self.entries
                            .iter()
                            .any(|entry| entry.stat.path == path)
                            .then_some((path, memory.last_line.max(1)))
                    });
                if let Some((path, line)) = target {
                    self.navigate_to_diff_target(path, line, DiffSide::New, false, true, tx);
                } else {
                    self.status_message = Some(crate::frame_ui::tab_words(
                        glintdiff_core::workspace_view::NO_CHANGED_FILE_MESSAGE,
                    ));
                }
            }
        }
        self.request_dossier_if_wanted();
    }

    /// Opens the file a switch from Review View left to hand over, once the repository listing
    /// is there. A path the listing does not hold leaves Repo View with no file and says why.
    pub(crate) fn resolve_repo_handoff(&mut self, tx: Option<&mut Tx>) {
        // History shows no file: the handover waits for Code.
        if self.tab() != frame_ui::WindowTab::Code {
            return;
        }
        let Some((path, line)) = self.pending_repo_handoff.take() else {
            return;
        };
        if self.repo_files.iter().any(|listed| listed == &path) {
            self.expand_parents_of(&path);
            self.navigate_to_target(path, line, DiffSide::New, false, tx);
            return;
        }
        if self
            .entries
            .iter()
            .any(|entry| entry.stat.path == path && entry.stat.is_submodule())
        {
            self.status_message = Some(format!(
                "{path} is a submodule pointer: Code has no file to show."
            ));
        } else if self.repo_files_truncated {
            self.status_message = Some(format!(
                "{path} is past the first {} files Code lists.",
                glintdiff_core::git::MAX_REPO_FILES
            ));
        }
        self.source_view = None;
        self.clear_syntax();
        self.source_gutter = None;
        self.file_info.clear();
    }

    /// The listed repository files the tree filters show, in path order, as worked out when
    /// the listing or a filter changed. Without a classified listing (an older answer, a test)
    /// only the path filter applies.
    pub fn repo_files_shown(&self) -> &[String] {
        &self.repo_files_shown
    }

    /// How many files the filters show, while they show fewer than all of them.
    pub fn tree_filter_summary(&self) -> Option<&str> {
        self.repo_files_summary.as_deref()
    }

    /// Works out what the tree shows and how many files that is. Called when the listing or a
    /// filter changes, never while a frame is drawn.
    pub(crate) fn refresh_repo_files_shown(&mut self) {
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

    /// The languages the tree holds, for the language chip.
    pub fn tree_languages(&self) -> Vec<String> {
        TreeFilters::languages(&self.repo_file_info)
    }

    /// Applies the path typed into the sidebar's filter field.
    pub fn sync_tree_filter_path(&mut self) {
        let typed = self.tree_filter_path.text.clone();
        if self.tree_filters.path == typed {
            return;
        }
        self.tree_filters.path = typed;
        self.nav_rows_changed();
    }

    /// Moves the language filter to the next language of the tree, or to all of them.
    pub fn cycle_tree_language(&mut self) {
        let languages = self.tree_languages();
        let current = self
            .tree_filters
            .language
            .as_ref()
            .and_then(|language| languages.iter().position(|known| known == language));
        let next = match current {
            None if !languages.is_empty() => Some(0),
            Some(index) if index + 1 < languages.len() => Some(index + 1),
            _ => None,
        };
        self.tree_filters.language = next.map(|index| languages[index].clone());
        self.nav_rows_changed();
    }

    /// Shows or hides the generated and vendored files of the tree.
    pub fn toggle_hide_generated(&mut self) {
        self.tree_filters.hide_generated = !self.tree_filters.hide_generated;
        self.nav_rows_changed();
    }

    /// Puts the keyboard in Repo View's path filter field (`gF`).
    pub fn focus_tree_filter(&mut self) {
        self.switch_workspace_view(WorkspaceView::Repo, None);
        if !self.list_shown() {
            self.toggle_file_list();
        }
        self.focus = FocusPane::Files;
        self.pending_focus = Some(TREE_FILTER_INPUT_KEY);
    }

    /// Moves keyboard focus to the diff or source overview rail so arrow / `j`/`k`/`n`/`p` keys
    /// step through marks and announce them. `Esc` returns focus to the main pane.
    pub fn focus_overview_rail(&mut self) {
        if !self.overview_rail_enabled() {
            self.status_message = Some("Overview rail is disabled in Settings.".to_string());
            return;
        }
        if self.preview.active || self.main_pane_is_empty() {
            self.status_message =
                Some("Open a diff or source file to use the overview rail.".to_string());
            return;
        }
        self.focus = FocusPane::Diff;
        self.pending_focus = Some(crate::overview_rail_ui::OVERVIEW_RAIL_KEY);
    }

    /// Shows the whole repository tree again.
    pub fn clear_tree_filters(&mut self) {
        self.tree_filters = TreeFilters::default();
        self.tree_filter_path = TextEdit::default();
        self.nav_rows_changed();
    }

    /// The identifier under the cursor in the file the main pane shows, for `gr`.
    fn identifier_at_cursor(
        &mut self,
    ) -> Option<(String, Option<glintdiff_core::ast::AstLanguage>)> {
        let (side, line, col) = self.active_diff_cursor?;
        let pick = |identifiers: &[LineIdentifier], col: Option<usize>| {
            if let Some(col) = col
                && let Some(found) = identifiers
                    .iter()
                    .find(|id| id.start_byte <= col && col < id.end_byte)
            {
                return Some(found.name.clone());
            }
            identifiers
                .iter()
                .find(|id| !id.is_definition && (id.is_call || id.is_member_access))
                .or_else(|| identifiers.iter().find(|id| id.is_definition))
                .or_else(|| identifiers.iter().find(|id| !id.is_definition))
                .or_else(|| identifiers.first())
                .map(|id| id.name.clone())
        };
        let (path, name) = if self.main_view_mode == MainViewMode::Source {
            let source = self.source_view.as_ref()?;
            if self.source_identifiers.is_empty()
                && !source.blob.is_binary
                && !source.blob.truncated
            {
                self.source_identifiers = extract_line_identifiers(&source.path, &source.blob.text);
            }
            let identifiers = self
                .source_identifiers
                .get(line.saturating_sub(1) as usize)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            (source.path.clone(), pick(identifiers, col)?)
        } else {
            self.ensure_focused_identifiers();
            let focused = self.focused.as_ref()?;
            let identifiers = match side {
                DiffSide::Old => self.old_identifiers.get(line.saturating_sub(1) as usize),
                DiffSide::New => self.new_identifiers.get(line.saturating_sub(1) as usize),
            }
            .map(Vec::as_slice)
            .unwrap_or(&[]);
            (focused.stat.path.clone(), pick(identifiers, col)?)
        };
        Some((name, glintdiff_core::ast::AstLanguage::from_path(&path)))
    }

    /// Opens the repository-wide search (`⇧⌘F`). Nothing is scanned until `Enter`.
    pub fn open_repo_search(&mut self) {
        if self.search_open {
            return;
        }
        self.search_seq += 1;
        self.search = Some(SearchView::text(self.search_seq, SearchQuery::default()));
        self.search_input = TextEdit::default();
        self.search_open = true;
        self.pending_focus = Some(crate::SEARCH_INPUT_KEY);
        self.palette_open = false;
    }

    /// Opens `gr`: the textual references of the symbol under the cursor, scanned at once.
    pub fn open_references(&mut self, tx: Option<&mut Tx>) {
        if !self.acts_on_tab_file() {
            return;
        }
        let Some((name, language)) = self.identifier_at_cursor() else {
            self.status_message =
                Some("No symbol under the cursor to find references of.".to_string());
            return;
        };
        self.search_seq += 1;
        let search = SearchView::references(self.search_seq, name, language);
        let (seq, request) = (search.seq, search.request.clone());
        self.search = Some(search);
        self.search_input = TextEdit::default();
        self.search_open = true;
        self.palette_open = false;
        self.start_search(seq, request, tx);
    }

    /// Closes the search or references list and stops its run.
    pub fn close_search(&mut self) {
        let was_running = self.search.as_ref().is_some_and(|search| search.running);
        self.search = None;
        self.search_open = false;
        if was_running {
            self.background.cancel_search();
        }
    }

    /// Keeps the dialog's query in step with its field. A changed query drops the old rows:
    /// they answer a question that is no longer asked.
    pub fn sync_search_input(&mut self) {
        let typed = self.search_input.text.clone();
        let Some(search) = &mut self.search else {
            return;
        };
        if search.query().is_some_and(|query| query.text == typed) {
            return;
        }
        let mut query = search.query().cloned().unwrap_or_default();
        query.text = typed;
        search.set_query(query);
        self.background.cancel_search();
    }

    /// Starts the query of the search dialog, as run `seq`.
    pub fn start_search(&mut self, seq: u64, request: SearchRequest, _tx: Option<&mut Tx>) {
        if request.is_empty() {
            self.status_message = Some("Type what to search for first.".to_string());
            return;
        }
        if self.search.as_ref().is_none_or(|search| search.seq != seq) {
            return;
        }
        if let Some(search) = &mut self.search {
            search.restart(seq);
        }
        let (repo, context) = match &self.workspace {
            Some(ws) => (ws.git.clone(), ws.context.clone()),
            None => return,
        };
        // On the search's own threads, also in a test or a headless render: the dialog fills
        // in as its answers arrive.
        self.background.start_search(
            repo,
            context,
            self.repo_target(),
            DiffSide::New,
            request,
            seq,
        );
    }

    /// Starts the dialog's query again as a new run.
    pub fn restart_search(&mut self, tx: Option<&mut Tx>) {
        let Some(search) = &self.search else {
            return;
        };
        let request = search.request.clone();
        self.search_seq += 1;
        let seq = self.search_seq;
        if let Some(search) = &mut self.search {
            search.restart(seq);
        }
        self.start_search(seq, request, tx);
    }

    /// One event of a search run.
    pub fn apply_search_event(&mut self, seq: u64, event: SearchEvent) {
        if !self.search_open {
            return;
        }
        if let Some(search) = &mut self.search {
            search.apply(seq, event);
        }
    }

    /// Selects the result of `path:line:column` and opens it: what a press on a result row
    /// does. The row names the match, not its place in the list.
    pub fn select_search_result(&mut self, path: &str, line: u32, column: usize) {
        let Some(search) = &mut self.search else {
            return;
        };
        let Some(index) = search
            .results
            .iter()
            .position(|found| found.path == path && found.line == line && found.column == column)
        else {
            return;
        };
        search.selected = index;
        self.jump_to_search_match(None);
    }

    /// Opens the match the search list's cursor is on in Repo View's Source view, through the
    /// jump history.
    pub fn jump_to_search_match(&mut self, tx: Option<&mut Tx>) {
        let Some(found) = self
            .search
            .as_ref()
            .and_then(SearchView::selected_match)
            .cloned()
        else {
            return;
        };
        // Where the reviewer was is recorded before the switch, so `Ctrl-o` goes back to the
        // review and not to the Repo View that is opening.
        let record = self.view() == WorkspaceView::Repo;
        if !record {
            if let Some(current) = self.current_jump_location() {
                self.jump_history.push(current);
            }
            // A ref remembered in Repo View would show its version of the file, not the one
            // the review was searched.
            self.forget_browse_ref();
            self.switch_workspace_view(WorkspaceView::Repo, None);
            self.pending_repo_handoff = None;
        }
        self.close_search();
        self.expand_parents_of(&found.path);
        // The jump, not the load, puts the cursor on the line: a file that still has to be
        // read finishes through `continue_jump_after_load`, as a symbol's jump does. A match
        // is an exact line, so this is the exact jump (`nearest: false`), never the nearest
        // line the Review <-> Repo handoff takes, and its column is kept.
        let status_before = self.status_message.clone();
        self.navigate_to_target_at(
            found.path.clone(),
            found.line,
            Some(found.column),
            DiffSide::New,
            record,
            tx,
        );
        // The jump says why it could not land ("line not there", "the review is being
        // reloaded"); the match's place is only for a jump that did not.
        if self.status_message == status_before {
            self.status_message = Some(format!("{}:{}", found.path, found.line));
        }
    }

    /// Opens in-file find (`⌘F` / `Ctrl-f`) over the Source view.
    pub fn open_find_in_file(&mut self) {
        if !self.acts_on_tab_file() {
            return;
        }
        if self.main_view_mode != MainViewMode::Source || self.source_view.is_none() {
            self.status_message =
                Some("In-file find works in Source view: press O to show it.".to_string());
            return;
        }
        self.find = Some(InFileFind::default());
        self.find_input = TextEdit::default();
        self.overview_rail.invalidate();
        self.palette_open = false;
        // The bar is in the main pane: its field takes the keyboard there.
        self.focus = FocusPane::Diff;
        self.pending_focus = Some(crate::FIND_INPUT_KEY);
    }

    /// Closes the find bar and forgets its matches.
    pub fn close_find(&mut self) {
        self.find = None;
        self.find_input = TextEdit::default();
        self.overview_rail.invalidate();
    }

    /// Finds the query of the bar in the Source view again, after a key typed into it.
    pub fn recompute_find(&mut self) {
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
        self.overview_rail.invalidate();
        self.reveal_find_match();
    }

    /// Keeps the bar's query in step with its field.
    pub fn sync_find_input(&mut self) {
        let typed = self.find_input.text.clone();
        let Some(find) = &mut self.find else {
            return;
        };
        if find.query.text == typed {
            return;
        }
        find.query.text = typed;
        self.recompute_find();
    }

    /// Shows the line of the match the bar is on, and scrolls it into view.
    pub fn reveal_find_match(&mut self) {
        let Some(found) = self.find.as_ref().and_then(InFileFind::current_match) else {
            return;
        };
        self.active_diff_cursor = Some((DiffSide::New, found.line, Some(found.column)));
        self.pending_scroll_key = Some(self.source_line_key(found.line));
        self.highlighted_line = self
            .source_view
            .as_ref()
            .map(|source| (source.path.clone(), found.line, DiffSide::New));
    }

    /// Keys of the search and references dialog: `Esc` closes, `Enter` searches or opens,
    /// `↑` / `↓`, `Tab` / `Shift-Tab` move the selection, and `Alt-r` / `Alt-c` switch the
    /// regular expression and matching case. The query field keeps its own keys.
    pub fn search_key(&mut self, e: &KeyEvent, tx: &mut Tx) -> bool {
        if let Some(regex) = search_setting_key(e) {
            toggle_search_option(self, regex);
            return true;
        }
        let Some(key) = ListKey::from_event(e) else {
            return false;
        };
        match key {
            ListKey::Dismiss => self.close_search(),
            ListKey::Next | ListKey::Previous => {
                let delta = if key == ListKey::Next { 1 } else { -1 };
                let mut revealed = None;
                if let Some(search) = &mut self.search {
                    search.move_selection(delta);
                    revealed = search.selected_match().map(crate::rows::search_result_key);
                }
                if let Some(key) = revealed {
                    tx.scroll_into_view_in(crate::SEARCH_SCROLL_KEY, key);
                }
            }
            ListKey::Accept => {
                let has_match = self
                    .search
                    .as_ref()
                    .is_some_and(|search| search.selected_match().is_some());
                if has_match {
                    self.jump_to_search_match(Some(tx));
                } else {
                    self.restart_search(Some(tx));
                }
            }
        }
        true
    }

    /// Keys of the find bar: `Esc` closes, `Enter` / `Tab` go to the next match and
    /// `Shift-Tab` to the previous one, and `Alt-r` / `Alt-c` switch the regular expression and
    /// matching case.
    pub fn find_key(&mut self, e: &KeyEvent, tx: &mut Tx) -> bool {
        if let Some(regex) = search_setting_key(e) {
            toggle_find_option(self, regex);
            return true;
        }
        match e.key {
            Key::Escape => self.close_find(),
            Key::Enter => {
                if let Some(find) = &mut self.find {
                    find.next_match();
                }
                self.reveal_find_match();
                self.apply_pending_scroll(tx);
            }
            Key::Tab if e.mods.shift => {
                if let Some(find) = &mut self.find {
                    find.previous_match();
                }
                self.reveal_find_match();
                self.apply_pending_scroll(tx);
            }
            Key::Tab => {
                if let Some(find) = &mut self.find {
                    find.next_match();
                }
                self.reveal_find_match();
                self.apply_pending_scroll(tx);
            }
            _ => return false,
        }
        true
    }

    /// Shows `view` with what it remembered, without opening a file: a jump restores its own
    /// location next.
    pub fn restore_workspace_view(&mut self, view: WorkspaceView) {
        self.enter_view(view);
        self.show_file_tab();
    }

    /// `D` in Repo View: open the file and line in Review View.
    pub fn jump_to_review_from_repo(&mut self, tx: Option<&mut Tx>) {
        if self.view() != WorkspaceView::Repo {
            return;
        }
        let path = self.shown_path().map(str::to_string);
        let in_review = path
            .as_deref()
            .is_some_and(|path| self.entries.iter().any(|e| e.stat.path == path));
        if !in_review {
            self.status_message =
                Some("This file is not part of the review: there is no line to open.".to_string());
            return;
        }
        self.see_in_changes(tx);
    }

    /// A press on a source line's gutter: Review View opens that line.
    pub fn jump_to_review_at(&mut self, line: u32, tx: Option<&mut Tx>) {
        self.active_diff_cursor = Some((DiffSide::New, line, None));
        self.jump_to_review_from_repo(tx);
    }

    /// Opens every folder above `path` in the navigator's tree.
    fn expand_parents_of(&mut self, path: &str) {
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

    /// Shows `tab` in the side panel and opens the panel when it is hidden (`gt`, `gT`). The
    /// keyboard stays with the pane that has it. The pull request is no tab of the panel: it is
    /// the Overview.
    pub fn show_inspector_tab(&mut self, tab: InspectorTab) {
        self.show_panel(tab);
        self.request_dossier_if_wanted();
    }

    /// Opens the side panel on the Assistant tab with the keyboard in the question box, or on
    /// the button that sets the assistant up.
    pub fn open_assistant(&mut self) {
        self.show_panel(InspectorTab::Assistant);
        self.pending_focus = Some(if self.assistant_box_shown() {
            ASSISTANT_INPUT_KEY
        } else {
            assistant_panel_ui::ASSISTANT_SETUP_KEY
        });
    }

    /// Sends the text in the question box to the assistant.
    pub fn submit_assistant_input(&mut self) {
        let question = self.assistant_input.text.trim().to_string();
        if question.is_empty() {
            return;
        }
        if self.ask_assistant(&question) {
            self.assistant_input = TextEdit::default();
        }
    }

    /// Starts answering `question` in the background. Returns whether a turn was started.
    pub fn ask_assistant(&mut self, question: &str) -> bool {
        self.show_panel(InspectorTab::Assistant);
        if !self.app_config.assistant.is_enabled() {
            self.status_message = Some(
                "The assistant is off. Open Settings → Review Assistant and choose a backend."
                    .to_string(),
            );
            return false;
        }
        if self.code_mode() {
            return self.ask_code(question);
        }
        if self.assistant_runners.busy_mode().is_some() {
            self.status_message =
                Some("The assistant is still answering the previous question.".to_string());
            return false;
        }
        let Some(ws) = &self.workspace else {
            return false;
        };
        let context = self.assistant_context();
        let launch = self.turn_launch(ws, context.question(question));
        self.assistant
            .begin_turn_about(question, Subject::of(&context));
        self.follow_answer();
        if let Err(e) = self
            .assistant_runners
            .start(AssistantMode::ReviewReadOnly, launch, None)
        {
            self.assistant.finish(Some(&e));
            return false;
        }
        true
    }

    /// Asks one of the quick-action questions about what is currently focused.
    pub fn run_assistant_quick_action(&mut self, action: QuickAction) {
        if !self.quick_actions().contains(&action) {
            self.show_panel(InspectorTab::Assistant);
            self.status_message = Some(format!("\"{}\" is not available here.", action.label()));
            return;
        }
        match action.prompt(&self.assistant_context()) {
            Some(prompt) => {
                self.ask_assistant(&prompt);
            }
            None => {
                self.show_panel(InspectorTab::Assistant);
                self.status_message =
                    Some(format!("\"{}\" is not available here.", action.label()));
            }
        }
    }

    pub fn cancel_assistant(&mut self) {
        self.assistant_runners.cancel();
    }

    /// What a turn of the assistant is started with, in either mode.
    pub(crate) fn turn_launch(&self, ws: &ReviewWorkspace, message: ChatMessage) -> TurnLaunch {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("glintdiff-gui"));
        TurnLaunch {
            repo_path: ws.context.workdir.clone(),
            cli_base: self.config.cli_base.clone(),
            target: ws.target.clone(),
            config: self.app_config.assistant.clone(),
            labels: self.app_config.comments.labels(),
            mcp_command: mcp_server_command(
                &exe,
                &ws.context.workdir,
                self.config.cli_base.as_deref(),
                &ws.target,
                "--mcp",
            ),
            user_message: message,
        }
    }

    /// Takes the runners of a review that was opened: both conversations, and Ask again.
    pub(crate) fn load_assistant_runners(&mut self, runners: AssistantRunners) {
        self.assistant_runners = runners;
        self.assistant = AssistantChat::from_history(self.assistant_runners.ask.history());
        self.code_assistant = AssistantChat::from_history(self.assistant_runners.code.history());
        self.assistant_mode = AssistantMode::ReviewReadOnly;
        self.code_trust = None;
        self.assistant_panel.forget(false);
        self.assistant_panel.forget(true);
        self.refresh_answers();
    }

    /// Forgets the assistant conversation, including the persisted copy.
    pub fn clear_assistant(&mut self) {
        let code = self.code_mode();
        if let Some(ws) = &self.workspace
            && self
                .assistant_runners
                .runner_mut(self.assistant_mode)
                .clear(&ws.store, ws.session.id)
        {
            self.assistant_panel.forget(code);
            if code {
                self.code_assistant.clear();
                self.status_message = Some("Cleared the Code Mode conversation.".to_string());
            } else {
                self.assistant.clear();
                self.status_message = Some("Cleared the assistant conversation.".to_string());
            }
        }
    }

    /// Applies streamed assistant progress. Returns whether anything changed.
    pub fn poll_assistant(&mut self) -> bool {
        let updates = self.assistant_runners.poll();
        if updates.is_empty() {
            return false;
        }
        for (mode, update) in updates {
            if mode == AssistantMode::Code {
                self.apply_code_update(update);
                continue;
            }
            match update {
                RunnerUpdate::Event(event) => self.assistant.apply(&event),
                RunnerUpdate::Finished(result) => {
                    self.assistant.finish(result.as_ref().err());
                    // Pick up draft comments and replies the assistant wrote.
                    self.refresh_entries();
                    if let Ok(summary) = &result
                        && summary.proposals_changed
                    {
                        self.status_message = Some(
                            "The assistant suggested a comment. Add it to the review or dismiss it."
                                .to_string(),
                        );
                    }
                }
            }
        }
        true
    }

    /// Takes the review's pull request and issues, and prepares the pull request description
    /// for the PR card. Every change of the context goes through here, so the description is
    /// prepared when it changes and never while a frame is built.
    pub fn set_external(&mut self, external: ExternalReviewContext) {
        fn body(context: &ExternalReviewContext) -> Option<&str> {
            context.pull_request.as_ref().map(|pr| pr.body.as_str())
        }
        // A refresh hands over the same text most of the time: it is prepared only when the
        // text, or what its references link to, is different.
        if body(&external) != body(&self.external) || external.links != self.external.links {
            self.pr_description = match &external.pull_request {
                Some(pr) => Description::prepare(&pr.body, &external.links),
                None => Description::Empty,
            };
            self.pr_description_document = description_ui::document_of(&self.pr_description);
        }
        let threads_changed = self.external.pull_request.as_ref().map(|pr| &pr.threads)
            != external.pull_request.as_ref().map(|pr| &pr.threads);
        self.external = external;
        // A sync can answer links that had no details before.
        self.link_card.previews.clear_cache();
        self.refresh_comment_bodies();
        // A dialog about a thread that is no longer there closes; its reply is kept.
        self.thread_dialog_follows_context();
        // The threads are rows of the diff in the pane.
        if threads_changed {
            self.main_rows_changed();
        }
        // A pull request's title is the name of its item.
        self.follow_review();
    }

    /// Prepares the comment, reply and review thread bodies that are shown and not prepared
    /// yet, and forgets those no longer shown. Called whenever comments or the review's
    /// context are replaced (with the file in the pane, by `main_rows_changed` and
    /// `main_file_changed`), never while a frame is built: a body is prepared once.
    pub fn refresh_comment_bodies(&mut self) {
        let comments = self
            .all_comments
            .iter()
            .chain(self.focused.iter().flat_map(|f| f.comments.iter()));
        let bodies = comments
            .flat_map(|c| {
                std::iter::once(c.body.as_str()).chain(c.replies.iter().map(|r| r.body.as_str()))
            })
            .chain(self.external.pull_request.iter().flat_map(|pr| {
                pr.threads
                    .iter()
                    .flat_map(|thread| thread.comments.iter().map(|c| c.body.as_str()))
                    .chain(pr.discussion_entries().into_iter().map(|e| e.body()))
            }))
            .chain(self.assistant.proposals.iter().map(|p| p.body.as_str()));
        self.comment_bodies.refresh(
            &self.external.links,
            bodies,
            description_ui::CommentBody::new,
        );
        // A tab builds the cards of all of them at once.
        markdown_ui::share_address_search(
            self.comment_bodies
                .values_mut()
                .map(|body| &mut body.document),
        );
    }

    /// Opens an issue or pull request link in the system browser. Only web addresses are
    /// opened.
    pub fn open_link(&mut self, url: &str, tx: &mut Tx) {
        if !glintdiff_core::references::is_http_url(url) {
            self.status_message = Some(format!("Not opening {url}: not a web address"));
        } else if tx.open_url(url).is_err() {
            // One the text holds as it is written, with a character no address has.
            self.status_message = Some(format!("Not opening {url}: not a valid web address"));
        }
    }

    /// Pins the review's primary issue, clears it, or goes back to deducing it. The choice
    /// is stored for this review and survives a restart.
    pub fn set_issue_pin(&mut self, pin: IssuePin) {
        if self.browsing_is_read_only() {
            return;
        }
        if !self.acts_on_drawn_repository() {
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        let saved = ws
            .set_issue_pin(&pin)
            .and_then(|()| ws.load_cached_external_context());
        match saved {
            Ok(external) => {
                self.set_external(external);
                self.status_message = Some(match &pin {
                    IssuePin::Pinned(key) => format!("Pinned {key} as the primary issue."),
                    IssuePin::Cleared => "This review has no primary issue now.".to_string(),
                    IssuePin::Auto => "Primary issue is deduced again.".to_string(),
                });
            }
            Err(e) => self.status_message = Some(format!("Could not save the issue: {e}")),
        }
    }

    /// Opens the explicit human-confirmation modal for publishing a GitHub PR review.
    pub fn open_publish_modal(&mut self) {
        if self.browsing_is_read_only() {
            return;
        }
        if self.is_publishing() {
            // One review at a time: the one on its way is answered first.
            self.status_message = Some("A review is already being published.".to_string());
            return;
        }
        if self.is_reloading() {
            // The dialog would be for the review that is on its way out, and the answer of a
            // switch closes it with what was typed.
            self.status_message =
                Some("The review is being reloaded. Publish when it is done.".to_string());
            return;
        }
        if self.external.pull_request.is_some() {
            self.palette_open = false;
            self.composer_open = false;
            self.theme_picker_open = false;
            self.about_open = false;
            self.publish_open = true;
            self.publish_defaults = PublishDefaults::for_comments(&self.all_comments);
            self.publish_verdict = self.publish_defaults.verdict;
            self.publish_summary = TextEdit::default();
            self.pending_focus = Some(PUBLISH_INPUT_KEY);
        } else {
            self.status_message =
                Some("No cached PR for this branch — press S to sync GitHub PR first.".to_string());
        }
    }

    /// Opens the command palette and schedules auto-focus on its search input.
    pub fn open_palette(&mut self) {
        if self.composer_open && !self.composer_body.text.trim().is_empty() {
            self.status_message = Some(
                "Finish or cancel the comment you are writing before opening the palette."
                    .to_string(),
            );
            return;
        }
        if self.publish_open && !self.publish_summary.text.trim().is_empty() {
            self.status_message = Some(
                "Finish or cancel the review summary you are writing before opening the palette."
                    .to_string(),
            );
            return;
        }
        self.ensure_repo_files_loaded();
        self.composer_open = false;
        self.publish_open = false;
        self.theme_picker_open = false;
        self.about_open = false;
        self.palette_open = true;
        self.palette_index = 0;
        self.palette_query = TextEdit::default();
        self.pending_focus = Some(PALETTE_INPUT_KEY);
    }

    /// Switches navigator scope between `Changed` and `All Files`.
    pub fn set_nav_scope(&mut self, scope: NavScope) {
        self.nav_scope = scope;
        if scope == NavScope::AllFiles {
            self.ensure_repo_files_loaded();
        }
    }

    /// Toggles collapsed state of a directory in the file tree (preserved across reloads).
    pub fn toggle_dir_collapsed(&mut self, dir_path: &str) {
        if !self.collapsed_dirs.remove(dir_path) {
            self.collapsed_dirs.insert(dir_path.to_string());
        }
        self.nav_rows_changed();
    }

    /// Toggles between `Diff` and read-only `Source` view for the currently selected file.
    pub fn toggle_diff_source_mode(&mut self) {
        if self.refuse_source_of_submodule() {
            return;
        }
        let Some(path) = self.selected_path.clone() else {
            return;
        };
        // The same for a pointer row that is selected and still on its way into the pane.
        let selected_pointer = |e: &ReviewedFileEntry| e.stat.path == path && e.stat.is_submodule();
        if self.entries.iter().any(selected_pointer) {
            self.status_message =
                Some("A submodule has no file to show: only its pointer changed.".to_string());
            return;
        }
        let is_changed = self.entries.iter().any(|e| e.stat.path == path);
        // The view the selected file is in, or is on its way into: a second press before the
        // first one is answered goes back.
        let view = self
            .pending_load()
            .filter(|load| load.path == path)
            .map_or(self.main_view_mode, |load| load.view);
        match view {
            MainViewMode::Diff => self.open_repo_file(&path, true),
            MainViewMode::Source if is_changed => self.open_repo_file(&path, false),
            MainViewMode::Source => {
                self.status_message = Some("File is unchanged in active diff target.".to_string());
            }
        }
    }

    /// Returns flattened collapsible tree rows for the active navigator scope/mode.
    pub fn visible_tree_rows(&self) -> Vec<FlatTreeRow> {
        let changed_set: HashSet<&str> =
            self.entries.iter().map(|e| e.stat.path.as_str()).collect();
        match self.nav_scope {
            NavScope::AllFiles => {
                let paths: Vec<&str> = self.repo_files.iter().map(String::as_str).collect();
                flatten_directory_tree(&paths, &self.collapsed_dirs, &changed_set, true)
            }
            NavScope::Changed => {
                let filtered = self.filtered_entries();
                let paths: Vec<&str> = filtered.iter().map(|e| e.stat.path.as_str()).collect();
                flatten_directory_tree(&paths, &self.collapsed_dirs, &changed_set, true)
            }
        }
    }

    /// Opens the About GlintDiff dialog, on its About tab and with its motion at the start.
    pub fn open_about_modal(&mut self) {
        self.palette_open = false;
        self.composer_open = false;
        self.publish_open = false;
        self.theme_picker_open = false;
        self.about_open = true;
        self.about_tab = glintdiff_core::about::AboutTab::About;
        self.about_motion_seconds = 0.0;
        self.about_motion_started = None;
        self.about_copied_at = None;
    }

    /// Closes the About dialog. The next open starts on About.
    pub fn close_about_modal(&mut self) {
        self.about_open = false;
        self.about_tab = glintdiff_core::about::AboutTab::About;
        self.about_motion_seconds = glintdiff_core::about::MOTION_SECONDS;
        self.about_motion_started = None;
        self.about_copied_at = None;
    }

    /// The frame of the About dialog's opening motion, at the still frame once it is over or
    /// when the app reduces motion.
    pub(crate) fn about_frame(
        &self,
        system_reduced_motion: bool,
    ) -> glintdiff_core::about::MotionFrame {
        let reduced = self
            .effective_animations()
            .is_reduced_motion(system_reduced_motion);
        if reduced {
            glintdiff_core::about::still_frame()
        } else {
            glintdiff_core::about::motion(self.about_motion_seconds)
        }
    }

    /// Shows the last frame of the About motion at once, as a scene or a test that draws a
    /// settled dialog does.
    pub fn settle_about_motion(&mut self) {
        self.about_motion_seconds = glintdiff_core::about::MOTION_SECONDS;
        self.about_motion_started = Some(f64::NEG_INFINITY);
    }

    /// Builds grouped visual entries for the theme selector popover.
    pub fn theme_picker_entries(&self, system_dark: bool) -> Vec<ThemePickerEntry> {
        let mut auto = Vec::new();
        let mut dark = Vec::new();
        let mut light = Vec::new();
        let mut a11y = Vec::new();
        let mut custom = Vec::new();

        let auto_preview = self
            .theme_registry
            .resolve(
                "auto",
                system_dark,
                self.app_config.ui.theme_overrides.as_ref(),
            )
            .theme;
        auto.push(ThemePickerEntry {
            group: ThemePickerGroup::Auto,
            spec: "auto".to_string(),
            label: "Auto (System)".to_string(),
            subtitle: format!("Follows OS ({})", auto_preview.appearance.label()),
            preview_theme: auto_preview,
        });

        for t in self.theme_registry.list() {
            let group = if t.id.starts_with("high-contrast-") || t.id.starts_with("colorblind-") {
                ThemePickerGroup::Accessibility
            } else if !is_builtin_theme_id(&t.id) {
                ThemePickerGroup::Custom
            } else if t.appearance == ThemeAppearance::Dark {
                ThemePickerGroup::Dark
            } else {
                ThemePickerGroup::Light
            };
            let entry = ThemePickerEntry {
                group,
                spec: t.id.clone(),
                label: t.label.clone(),
                subtitle: t.appearance.label().to_string(),
                preview_theme: t.clone(),
            };
            match group {
                ThemePickerGroup::Auto => auto.push(entry),
                ThemePickerGroup::Dark => dark.push(entry),
                ThemePickerGroup::Light => light.push(entry),
                ThemePickerGroup::Accessibility => a11y.push(entry),
                ThemePickerGroup::Custom => custom.push(entry),
            }
        }

        let mut out = Vec::new();
        out.extend(auto);
        out.extend(dark);
        out.extend(light);
        out.extend(a11y);
        out.extend(custom);
        out
    }

    /// Opens the visual theme selector popover, saving the current theme for Esc rollback.
    pub fn open_theme_picker(&mut self, system_dark: bool) {
        self.palette_open = false;
        self.composer_open = false;
        self.publish_open = false;
        self.about_open = false;
        self.theme_picker_saved_spec = Some(self.theme_spec.clone());
        let entries = self.theme_picker_entries(system_dark);
        self.theme_picker_index = entries
            .iter()
            .position(|e| e.spec.eq_ignore_ascii_case(&self.theme_spec))
            .unwrap_or(0);
        self.theme_picker_open = true;
    }

    /// Previews a theme while the theme picker is open without overwriting the rollback spec.
    pub fn preview_theme_spec(&mut self, spec: &str, system_dark: bool) {
        let res = self.theme_registry.resolve(
            spec,
            system_dark,
            self.app_config.ui.theme_overrides.as_ref(),
        );
        self.theme_spec = res.requested;
        self.refresh_mermaid_theme(system_dark);
    }

    /// Moves the theme picker selection and live-previews the newly highlighted theme.
    pub fn move_theme_picker(&mut self, delta: isize, system_dark: bool) {
        let entries = self.theme_picker_entries(system_dark);
        if entries.is_empty() {
            return;
        }
        let next = (self.theme_picker_index as isize + delta).clamp(0, (entries.len() - 1) as isize)
            as usize;
        self.theme_picker_index = next;
        let spec = entries[next].spec.clone();
        self.preview_theme_spec(&spec, system_dark);
    }

    /// Commits a theme choice and closes the theme picker popover.
    pub fn commit_theme_picker(&mut self, spec: String, system_dark: bool) {
        self.theme_picker_saved_spec = None;
        self.theme_picker_open = false;
        self.set_theme(spec, system_dark);
    }

    /// Cancels the theme picker and rolls back any live-previewed theme.
    pub fn cancel_theme_picker(&mut self) {
        if let Some(saved) = self.theme_picker_saved_spec.take() {
            self.theme_spec = saved;
            self.refresh_mermaid_theme(self.system_dark.get());
        }
        self.theme_picker_open = false;
    }

    /// Reloads Git refs, working tree status, and focused file (clears dirty banner).
    pub fn reload_repo(&mut self) {
        self.request_reload(AfterReload::Reloaded);
    }

    /// Switches the active `DiffTarget` and reloads entries. The switch happens when the worker
    /// has resolved the target; when it does not resolve, the review stays as it was and the
    /// status bar says why.
    ///
    /// A target that is not the same review ([`DiffTarget::same_review`]: a range is compared
    /// by head and name) is another review (a fetched pull request, a comparison, or the
    /// checked-out branch again) with its own session: everything that belongs to the review
    /// left behind is dropped.
    pub fn set_target(&mut self, target: DiffTarget) {
        self.ask_for_target(&target);
        self.switch_target(target, AfterReload::Switched);
    }

    pub(crate) fn switch_target(&mut self, target: DiffTarget, then: AfterReload) {
        // Another review is not the worktree Code Mode works in: its agent is stopped first.
        let another = !target.same_review(&self.config.target);
        if another {
            self.leave_code_mode();
        }
        // What was asked for from Home is what shows, not Home. One that was opened since stays.
        if !self.covered_since_asked() {
            self.close_home();
        }
        self.config.target = target;
        self.request_reload(then);
    }

    /// Whether Repo View is reading a ref that is not the checked-out tree, refusing a write
    /// with the sentence in core. The one answer both the keys and the assistant drafts use.
    pub(crate) fn browsing_is_read_only(&mut self) -> bool {
        if !self.is_read_only_browse() {
            return false;
        }
        self.status_message = Some(glintdiff_core::refs::BROWSE_WRITE_REFUSAL.to_string());
        true
    }

    /// Why the focused file cannot be opened in an editor, when it cannot: a pull request is
    /// read from Git, and the files on disk are the checked-out branch.
    fn editor_unavailable(&mut self) -> bool {
        if self.is_read_only_browse() {
            self.status_message = Some(glintdiff_core::refs::BROWSE_EDITOR_REFUSAL.to_string());
            return true;
        }
        if self.config.target.is_checked_out() {
            return false;
        }
        let noun = glintdiff_core::pull_request::review_noun(&self.config.target);
        self.status_message = Some(format!(
            "No editor in a {noun} review: the files on disk are the checked-out branch, not \
             the reviewed commit."
        ));
        true
    }

    /// Selects the next or previous visible file in the navigator.
    pub fn select_adjacent_file(&mut self, delta: isize) {
        let paths = self.ordered_visible_paths();
        if paths.is_empty() {
            return;
        }
        let cur = self
            .selected_path
            .as_deref()
            .and_then(|p| paths.iter().position(|x| x == p))
            .unwrap_or(0);
        let next = (cur as isize + delta).clamp(0, (paths.len() - 1) as isize) as usize;
        let next_path = paths[next].clone();
        self.diff_opts.expanded_gaps.clear();
        self.diff_opts.expand_all_context = false;
        self.open_repo_file(&next_path, false);
    }

    /// Marks the file in the pane Reviewed (or toggles back to Unreviewed), for the version on
    /// screen, in the diff and in the Source view alike.
    pub fn toggle_focused_file_reviewed(&mut self) {
        if self.browsing_is_read_only() {
            return;
        }
        if self.shown_path().is_none() || !self.acts_on_shown_file() {
            return;
        }
        let Some(path) = self.selected_path.clone() else {
            return;
        };
        let stored = match (self.shown_change(), &self.workspace) {
            (Some(change), Some(ws)) => {
                let next = match change.status {
                    DerivedStatus::Reviewed => ReviewStatus::Unreviewed,
                    _ => ReviewStatus::Reviewed,
                };
                ws.mark_shown_file(&change, next)
                    .map_err(|e| format!("Save failed: {e}"))
            }
            (None, _) => Err(glintdiff_core::shown_file::mark_refusal(
                &path,
                self.source_rev.is_some(),
                self.entries.iter().any(|entry| entry.stat.path == path),
            )),
            (Some(_), None) => return,
        };
        if let Err(sentence) = stored {
            self.status_message = Some(sentence);
            return;
        }
        self.refresh_entries();
        self.load_again(&path);
    }

    /// Marks a single hunk Reviewed (or toggles back to Unreviewed).
    pub fn toggle_hunk_reviewed(&mut self, hunk_index: usize) {
        if self.browsing_is_read_only() {
            return;
        }
        if self.focused.is_none() || !self.acts_on_focused_diff() {
            return;
        }
        let Some(focused) = self.focused.clone() else {
            return;
        };
        let cur = focused
            .hunk_statuses
            .get(hunk_index)
            .copied()
            .unwrap_or(DerivedStatus::Unreviewed);
        let next = if cur == DerivedStatus::Reviewed {
            ReviewStatus::Unreviewed
        } else {
            ReviewStatus::Reviewed
        };
        if let Some(ws) = &self.workspace {
            let _ = ws.mark_shown_hunk(&focused.change(), hunk_index, next);
        }
        self.refresh_entries();
        let path = focused.stat.path;
        self.select_file(&path);
    }

    /// Expands `+20` lines of context around a hidden gap in the focused file. Repo View
    /// shows one text and has no gaps; it says so.
    pub fn expand_gap(&mut self, gap_index: usize) {
        if self.view() == WorkspaceView::Repo {
            self.status_message = Some(crate::frame_ui::tab_words(
                glintdiff_core::workspace_view::CONTEXT_IN_REPO_VIEW_MESSAGE,
            ));
            return;
        }
        // The gap is one of the diff in the pane, not of a file that is on its way.
        if !self.acts_on_shown_file() {
            return;
        }
        *self.diff_opts.expanded_gaps.entry(gap_index).or_insert(0) += 20;
        if let Some(path) = self.selected_path.clone() {
            self.select_file(&path);
        }
    }

    /// Toggles full-file context expansion on the focused file. Repo View shows one text and
    /// has no context; it says so.
    pub fn toggle_full_context(&mut self) {
        if self.view() == WorkspaceView::Repo {
            self.status_message = Some(crate::frame_ui::tab_words(
                glintdiff_core::workspace_view::CONTEXT_IN_REPO_VIEW_MESSAGE,
            ));
            return;
        }
        self.diff_opts.expand_all_context = !self.diff_opts.expand_all_context;
        if let Some(path) = self.selected_path.clone() {
            self.select_file(&path);
        }
    }

    /// Toggles whitespace-ignore diffing. Repo View reads its source again, so its gutter
    /// marks the lines the options now call changed.
    pub fn toggle_whitespace(&mut self) {
        self.diff_opts.ignore_whitespace = !self.diff_opts.ignore_whitespace;
        if self.view() == WorkspaceView::Repo {
            if let Some(path) = self.source_view.as_ref().map(|view| view.path.clone()) {
                self.open_repo_file(&path, true);
            }
        } else if let Some(path) = self.selected_path.clone() {
            self.select_file(&path);
        }
    }

    /// Opens the inline comment composer anchored to a specific line of the new side, or to
    /// the first line the hunk (the first hunk, when none is given) shows. The `c` key
    /// anchors at the cursor instead ([`Self::open_composer_at_cursor`]).
    pub fn open_composer(&mut self, line: Option<u32>, hunk_index: Option<usize>) {
        // A preview shows neither lines nor hunks: the comment is on the file.
        if self.preview.active && line.is_none() && hunk_index.is_none() {
            return self.open_composer_on(None, None);
        }
        if self.main_view_mode == MainViewMode::Source {
            // `focused` is the diff that was loaded last, which may be another file's or an
            // older version's: the comment is on the line of the text the cursor is on.
            let line = line.or_else(|| self.cursor_line().map(|(_, line)| line));
            let count = self.source_lines().len() as u32;
            let line = line.filter(|_| count > 0).map(|line| line.clamp(1, count));
            return self.open_composer_on(line.map(|line| (DiffSide::New, line)), None);
        }
        let h_idx = hunk_index.unwrap_or(0);
        // Without a line, the first one the hunk shows: on the old side in a deleted file.
        let anchor = line.map(|line| (DiffSide::New, line)).or_else(|| {
            self.focused
                .as_ref()
                .and_then(|f| f.diff.hunks.get(h_idx))
                .map(|h| h.first_line())
        });
        self.open_composer_on(anchor, Some(h_idx));
    }

    /// Opens the comment composer on exactly what is given: a line of one side of the file in
    /// the pane and the hunk it is in, either of which there may be none of. Without both the
    /// comment is on the file (on the branch, when no file is selected).
    pub fn open_composer_on(&mut self, anchor: Option<(DiffSide, u32)>, hunk: Option<usize>) {
        if self.refuses_comment_in_repo_view() {
            return;
        }
        // The line and the hunk are of the file in the pane: while another one is on its way
        // they would anchor the comment in the wrong file.
        if self.selected_path.is_some() && !self.acts_on_shown_file() {
            return;
        }
        if self.refuses_new_comment() {
            return;
        }
        let hunk_hash = self
            .focused
            .as_ref()
            .zip(hunk)
            .and_then(|(f, h)| f.diff.hunks.get(h))
            .map(|h| h.hunk_hash.clone());
        let snippet = self
            .focused
            .as_ref()
            .zip(hunk)
            .and_then(|(f, h)| f.diff.snippet_for_hunk(h, 6));
        let default_line = anchor.map(|(_, line)| line);
        self.composer_side = anchor.map_or(DiffSide::New, |(side, _)| side);

        self.palette_open = false;
        self.publish_open = false;
        self.theme_picker_open = false;
        self.about_open = false;
        self.composer_open = true;
        self.composer_editing = None;
        self.composer_label = LabelPick::default();
        self.composer_line = default_line;
        self.composer_hunk_hash = hunk_hash;
        self.composer_snippet = snippet;
        self.composer_body = TextEdit::default();
        self.pending_focus = Some(COMPOSER_INPUT_KEY);
    }

    /// Whether a new comment is refused because Repo View writes no comments, changed file or
    /// not, and says why. It comes before the review's own rule for a file it does not change.
    pub(crate) fn refuses_comment_in_repo_view(&mut self) -> bool {
        if self.view() != WorkspaceView::Repo {
            return false;
        }
        self.status_message = Some(crate::frame_ui::tab_words(
            if glintdiff_core::refs::is_read_only_browse(self.browse_ref()) {
                glintdiff_core::refs::BROWSE_WRITE_REFUSAL
            } else {
                glintdiff_core::workspace_view::REPO_VIEW_COMMENT_REFUSAL
            },
        ));
        true
    }

    /// Why no new comment can be written on `path` (`None`: on the branch), if it cannot.
    pub(crate) fn new_comment_refusal(&self, path: Option<&str>) -> Option<String> {
        comment_location::new_comment_refusal(
            path,
            |p| self.entries.iter().any(|e| e.stat.path == p),
            |p| {
                self.main_view_mode == MainViewMode::Diff
                    && self.focused.as_ref().is_some_and(|f| f.stat.path == p)
            },
        )
    }

    /// Whether a new comment on the selected file is refused because the review does not
    /// change it (a file browsed in All Files, any file of a review with no changes); the
    /// status bar says why. Reading, copying and code navigation on that file stay as they are.
    pub(crate) fn refuses_new_comment(&mut self) -> bool {
        match self.new_comment_refusal(self.selected_path.as_deref()) {
            Some(sentence) => {
                self.status_message = Some(sentence);
                true
            }
            None => false,
        }
    }

    /// Opens comment `comment_id` in the composer, on its stored label and body. A comment
    /// published to GitHub is not opened: the status bar says why.
    pub fn open_comment_editor(&mut self, comment_id: i64) {
        if self.browsing_is_read_only() {
            return;
        }
        if !self.acts_on_drawn_repository() {
            return;
        }
        let Some(comment) = self.all_comments.iter().find(|c| c.id == comment_id) else {
            return;
        };
        if comment.github_comment_id.is_some() {
            self.status_message = Some(PUBLISHED_LOCK_STATUS.to_string());
            return;
        }
        if self.is_reloading() {
            // The answer of a switch to another review drops the composer with its text.
            self.status_message =
                Some("The review is being reloaded. Edit the comment when it is done.".to_string());
            return;
        }
        let label = LabelPick::for_edit(&comment.label, comment.blocking, &self.comment_labels);
        let editing = EditTarget {
            id: comment.id,
            path: comment.path.clone(),
            suggestion: false,
        };
        self.composer_line = comment.start_line;
        self.composer_side = comment.side;
        self.composer_hunk_hash = comment.hunk_hash.clone();
        self.composer_snippet = comment.snippet.clone();
        self.composer_body = TextEdit::new(comment.body.clone());
        self.composer_label = label;
        self.composer_editing = Some(editing);
        self.palette_open = false;
        self.publish_open = false;
        self.theme_picker_open = false;
        self.about_open = false;
        self.composer_open = true;
        self.pending_focus = Some(COMPOSER_INPUT_KEY);
    }

    /// Stores the edit in the composer. Nothing about the comment changes but its body and
    /// its label: not what it is anchored to, its state or its replies.
    fn submit_edit(&mut self, target: &EditTarget, body: String) {
        if !self.acts_on_drawn_repository() {
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        let edit = CommentEdit {
            label: self.composer_label.label().to_string(),
            blocking: self.composer_label.blocks(&self.comment_labels),
            body,
        };
        if target.suggestion {
            self.submit_edited_suggestion(target.id, &edit);
            return;
        }
        let outcome = ws.store.edit_comment(target.id, &edit);
        // A refused edit (the comment was published meanwhile) leaves the composer open with
        // its text.
        if outcome.is_ok() {
            self.composer_open = false;
            self.composer_editing = None;
            self.composer_body = TextEdit::default();
        }
        self.status_message = Some(match outcome {
            Ok(EditOutcome::Edited) => "Saved the edited comment.".to_string(),
            Ok(EditOutcome::Unchanged) => "Comment unchanged.".to_string(),
            Err(e) => format!("Edit failed: {e}"),
        });
        self.refresh_entries();
        if let Some(path) = self.selected_path.clone() {
            self.select_file(&path);
        }
    }

    /// Persists the comment from the composer modal into `.git/glintdiff.db`.
    pub fn submit_composer(&mut self) {
        if self.browsing_is_read_only() {
            return;
        }
        let body = self.composer_body.text.trim().to_string();
        if body.is_empty() {
            return;
        }
        if let Some(target) = self.composer_editing.clone() {
            self.submit_edit(&target, body);
            return;
        }
        // Nothing changes the selection while the composer is open; if it did, the draft
        // stays in the composer and is not stored against another file.
        if self.selected_path.is_some() && !self.acts_on_shown_file() {
            return;
        }
        // The change list can have dropped the file while the composer was open; the draft
        // stays in the composer.
        if self.refuses_new_comment() {
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        let path = self.selected_path.clone();
        let anchor_kind = if path.is_none() {
            AnchorKind::Branch
        } else if self.composer_line.is_some() {
            AnchorKind::Line
        } else if self.composer_hunk_hash.is_some() {
            AnchorKind::Hunk
        } else {
            AnchorKind::File
        };

        let _ = ws.store.add_comment(&NewComment {
            session_id: ws.session.id,
            path: path.clone(),
            anchor_kind,
            side: self.composer_side,
            start_line: self.composer_line,
            end_line: self.composer_line,
            hunk_hash: self.composer_hunk_hash.clone(),
            label: self.composer_label.label().to_string(),
            blocking: self.composer_label.blocks(&self.comment_labels),
            body,
            snippet: self.composer_snippet.clone(),
        });

        self.composer_open = false;
        self.composer_body = TextEdit::default();
        self.refresh_entries();
        if let Some(p) = path {
            self.select_file(&p);
        }
        self.status_message = Some("Saved review comment.".to_string());
    }

    /// Resolves a review comment (human-owned action).
    pub fn resolve_comment(&mut self, comment_id: i64) {
        if self.browsing_is_read_only() {
            return;
        }
        if !self.acts_on_drawn_repository() {
            return;
        }
        if let Some(ws) = &self.workspace {
            let _ = ws.store.resolve_comment_by_human(comment_id);
        }
        // Offered for the thread on screen, before the reload replaces what is shown.
        self.follow_published_comment(
            comment_id,
            glintdiff_core::thread_actions::ThreadAction::Resolve,
        );
        self.refresh_entries();
        if let Some(path) = self.selected_path.clone() {
            self.select_file(&path);
        }
    }

    /// Reopens a review comment.
    pub fn reopen_comment(&mut self, comment_id: i64) {
        if self.browsing_is_read_only() {
            return;
        }
        if !self.acts_on_drawn_repository() {
            return;
        }
        if let Some(ws) = &self.workspace {
            let _ = ws.store.reopen_comment(comment_id);
        }
        // Offered for the thread on screen, before the reload replaces what is shown.
        self.follow_published_comment(
            comment_id,
            glintdiff_core::thread_actions::ThreadAction::Reopen,
        );
        self.refresh_entries();
        if let Some(path) = self.selected_path.clone() {
            self.select_file(&path);
        }
    }

    /// Opens the focused file at `line` in a desktop-aware external editor (detached, null stdio).
    pub fn open_in_editor(&mut self, line: u32) {
        // `line` is a line of the file in the pane.
        if self.source_rev.is_some() {
            self.status_message = Some(
                "This is another commit's version of the file: the editor opens only the file \
                 on disk. Ctrl-o returns to it."
                    .to_string(),
            );
            return;
        }
        if self.editor_unavailable()
            || !self.acts_on_shown_file()
            || self.refuse_editor_at_submodule()
        {
            return;
        }
        let (Some(ws), Some(rel)) = (&self.workspace, &self.selected_path) else {
            return;
        };
        let abs = ws.context.workdir.join(rel);
        let (cmd, args) = self.app_config.gui_editor_command(&abs, line);
        match Command::new(&cmd)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_) => {
                self.status_message = Some(format!("Opened {rel}:{line} in {cmd}"));
            }
            Err(e) => {
                self.status_message = Some(format!("Failed to launch {cmd}: {e}"));
            }
        }
    }

    /// Lazily populates `old_identifiers` and `new_identifiers` for the focused file once on demand
    /// (when `⌘`/`Ctrl` is held), avoiding extra `tree-sitter` parses
    /// during rapid `j`/`k` file navigation.
    pub fn ensure_focused_identifiers(&mut self) {
        if !self.old_identifiers.is_empty() || !self.new_identifiers.is_empty() {
            return;
        }
        let Some(focused) = &self.focused else {
            return;
        };
        if focused.blobs.is_binary || focused.blobs.truncated {
            return;
        }
        self.old_identifiers =
            extract_line_identifiers(&focused.stat.path, &focused.blobs.old_text);
        self.new_identifiers =
            extract_line_identifiers(&focused.stat.path, &focused.blobs.new_text);
    }

    /// Updates live `⌘` (macOS) / `Ctrl` modifier state and lazily prepares interactive
    /// identifier spans.
    pub fn set_nav_modifier_held(&mut self, held: bool) {
        if self.nav_modifier_held == held {
            return;
        }
        self.nav_modifier_held = held;
        if held {
            if self.view() == WorkspaceView::Repo {
                self.ensure_source_identifiers();
            } else {
                self.ensure_focused_identifiers();
            }
        }
    }

    /// Lazily populates `source_identifiers` for the Source view of Repo View once on demand,
    /// as [`Self::ensure_focused_identifiers`] does for the diff.
    pub fn ensure_source_identifiers(&mut self) {
        if !self.source_identifiers.is_empty() {
            return;
        }
        let Some(source) = &self.source_view else {
            return;
        };
        if source.blob.is_binary || source.blob.truncated {
            return;
        }
        self.source_identifiers =
            glintdiff_core::ast::extract_line_identifiers(&source.path, &source.blob.text);
    }

    /// Opens an arbitrary repo-relative `rel_path:line` in `$VISUAL` / `$EDITOR` (used by peek
    /// popups and unchanged-file navigation).
    pub fn open_path_in_editor(&mut self, rel_path: &str, line: u32) {
        if self.editor_unavailable() {
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        let abs = ws.context.workdir.join(rel_path);
        let (cmd, args) = self.app_config.editor_command(&abs, line.max(1));
        match Command::new(&cmd).args(&args).spawn() {
            Ok(_) => {
                self.status_message = Some(format!("Opened {rel_path}:{line} in {cmd}"));
            }
            Err(e) => {
                self.status_message = Some(format!("Failed to launch {cmd}: {e}"));
            }
        }
    }

    /// The key of the diff row that shows line `line` of `side`, for `Tx::scroll_into_view`:
    /// Rune finds a row by its key whether or not the row is built. A line the diff does not
    /// show has no row; its key then names nothing, and revealing it does nothing.
    pub fn diff_line_key(&self, side: DiffSide, line: u32) -> String {
        let rows = self.diff_rows();
        match (rows.row_of_line(side, line), &self.focused) {
            (Some(row), Some(focused)) => self.main_row_key(&rows.key(row, focused)),
            _ => diff_line_element_key(self.diff_layout, side, line),
        }
    }

    /// The key of the diff row that shows the card of comment `id`, for
    /// `Tx::scroll_into_view`; the first one, for a comment on a hunk that repeats. `None`
    /// when the diff in the pane does not show the comment.
    pub fn diff_comment_key(&self, id: i64) -> Option<String> {
        let focused = self.focused.as_ref()?;
        let rows = self.diff_rows();
        let row = (0..rows.len()).find(|&row| {
            rows.get(row)
                .and_then(|r| rows::comment_of_row(r, focused))
                .is_some_and(|c| c.id == id)
        })?;
        Some(self.main_row_key(&rows.key(row, focused)))
    }

    /// The key of the row of the card of pull request thread `id` in the diff in the pane.
    pub fn diff_thread_key(&self, id: &str) -> Option<String> {
        let focused = self.focused.as_ref()?;
        let rows = self.diff_rows();
        let row = (0..rows.len())
            .find(|&row| rows.get(row).and_then(|r| rows.thread_id_of_row(r)) == Some(id))?;
        Some(self.main_row_key(&rows.key(row, focused)))
    }

    /// The key of the Source view row that shows line `line`, for `Tx::scroll_into_view`.
    pub fn source_line_key(&self, line: u32) -> String {
        self.main_row_key(&source_line_element_key(line))
    }

    /// The key of the scroll view of the main pane's body, as it shows now.
    pub(crate) fn main_scroll_key(&self) -> &'static str {
        if self.preview.active {
            return crate::preview::PREVIEW_SCROLL_KEY;
        }
        match self.main_view_mode {
            MainViewMode::Diff => crate::preview::DIFF_SCROLL_KEY,
            MainViewMode::Source => crate::preview::SOURCE_SCROLL_KEY,
        }
    }

    /// Moves the main pane to where the last load or jump left it: to the row a jump ended
    /// on, or else to the top for a file it did not show before. Returns whether it asked for
    /// either.
    pub(crate) fn apply_pending_scroll(&mut self, tx: &mut Tx) -> bool {
        if self.apply_place_scroll(tx) {
            self.main_pane_was_moved();
            return true;
        }
        let top = std::mem::take(&mut self.pending_scroll_top);
        let then = self.pending_scroll_then.take();
        match self.pending_scroll_key.take() {
            // A jump says where the pane goes, also in a file that just arrived: its line,
            // then the card of the comment under it.
            Some(key) => {
                tx.scroll_into_view(key);
                if let Some(then) = then {
                    tx.scroll_into_view(then);
                }
            }
            None if top => tx.scroll_to_instant(self.main_scroll_key(), 0.0, 0.0),
            None => return false,
        }
        self.main_pane_was_moved();
        true
    }

    /// Captures the current reading position for the `Ctrl-o` / `Ctrl-i` jump stack.
    pub fn current_jump_location(&self) -> Option<JumpLocation> {
        // The position is in the file the pane shows, which is the selected one unless
        // another is on its way.
        let path = self
            .shown_path()
            .map(str::to_string)
            .or_else(|| self.selected_path.clone())?;
        let (side, line) = self
            .active_diff_cursor
            .map(|(s, l, _)| (s, l))
            .unwrap_or((DiffSide::New, 1));
        Some(JumpLocation {
            path,
            line,
            scroll_offset: 0,
            side,
            view: self.view(),
            main_view_mode: self.main_view_mode,
            rev: self.config.target.range_head().map(str::to_string),
            source_rev: self.source_rev.clone(),
        })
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

    /// Whether the main pane shows the Source view of `path`.
    fn source_view_shows(&self, path: &str) -> bool {
        self.main_view_mode == MainViewMode::Source
            && self.pane_holds(MainViewMode::Source)
            && self.selected_path.as_deref() == Some(path)
            && self.source_view.as_ref().is_some_and(|sv| sv.path == path)
    }

    /// Runs `tree-sitter` go-to-definition (`peek_only == false`) or peek (`peek_only == true`)
    /// at the currently active diff cursor line.
    pub fn trigger_code_nav_at_cursor(&mut self, peek_only: bool, tx: Option<&mut Tx>) {
        let Some((side, line, col)) = self
            .active_diff_cursor
            .or_else(|| self.focused.as_ref().and_then(first_changed_line_cursor))
        else {
            self.status_message = Some("No focused diff line for code navigation".to_string());
            return;
        };
        self.trigger_code_nav(line, col, side, peek_only, tx);
    }

    /// Confirms the currently highlighted item in the disambiguation picker.
    pub fn confirm_def_picker(&mut self, tx: Option<&mut Tx>) {
        let Some(picker) = self.def_picker.take() else {
            return;
        };
        if let Some(chosen) = picker.matches.get(picker.selected).cloned() {
            if picker.peek_only || !chosen.is_changed_file {
                self.open_peek_snippet(&chosen);
            } else {
                self.navigate_to_target(chosen.path, chosen.line, chosen.side, true, tx);
            }
        }
    }

    /// Jumps backward in `jump_history` (`Ctrl-o`).
    pub fn jump_back(&mut self, tx: Option<&mut Tx>) {
        let Some(cur) = self.current_jump_location() else {
            return;
        };
        if let Some(prev) = self.jump_history.go_back(cur) {
            if prev.rev.as_deref() != self.config.target.range_head() {
                self.status_message =
                    Some("The review changed since that position was saved.".to_string());
                return;
            }
            self.restore_workspace_view(prev.view);
            if prev.main_view_mode == MainViewMode::Source {
                match prev.source_rev.clone() {
                    Some(rev) => self.open_repo_file_at_rev(&prev.path, &rev, prev.line),
                    // Repo View reads one text: the jump's own machinery keeps the line when
                    // the file still has to be loaded, as it does for a symbol. A pane on
                    // another commit's version reads the file on disk again below.
                    None if self.view() == WorkspaceView::Repo && self.source_rev.is_none() => {
                        self.navigate_to_target(prev.path, prev.line, prev.side, false, tx);
                    }
                    None => {
                        self.open_repo_file(&prev.path, true);
                        self.active_diff_cursor = Some((prev.side, prev.line, None));
                        self.pending_scroll_key = Some(self.source_line_key(prev.line));
                    }
                }
            } else {
                self.navigate_to_diff_target(prev.path, prev.line, prev.side, false, false, tx);
            }
        } else {
            self.status_message = Some("Jump history: at oldest location".to_string());
        }
    }

    /// Jumps forward in `jump_history` (`Ctrl-i`).
    pub fn jump_forward(&mut self, tx: Option<&mut Tx>) {
        let Some(cur) = self.current_jump_location() else {
            return;
        };
        if let Some(next) = self.jump_history.go_forward(cur) {
            if next.rev.as_deref() != self.config.target.range_head() {
                self.status_message =
                    Some("The review changed since that position was saved.".to_string());
                return;
            }
            self.restore_workspace_view(next.view);
            if next.main_view_mode == MainViewMode::Source {
                match next.source_rev.clone() {
                    Some(rev) => self.open_repo_file_at_rev(&next.path, &rev, next.line),
                    // Repo View reads one text: the jump's own machinery keeps the line when
                    // the file still has to be loaded, as it does for a symbol. A pane on
                    // another commit's version reads the file on disk again below.
                    None if self.view() == WorkspaceView::Repo && self.source_rev.is_none() => {
                        self.navigate_to_target(next.path, next.line, next.side, false, tx);
                    }
                    None => {
                        self.open_repo_file(&next.path, true);
                        self.active_diff_cursor = Some((next.side, next.line, None));
                        self.pending_scroll_key = Some(self.source_line_key(next.line));
                    }
                }
            } else {
                self.navigate_to_diff_target(next.path, next.line, next.side, false, false, tx);
            }
        } else {
            self.status_message = Some("Jump history: at newest location".to_string());
        }
    }

    /// Returns filtered entries honoring `nav_filter`.
    pub fn filtered_entries(&self) -> Vec<&ReviewedFileEntry> {
        self.entries
            .iter()
            .filter(|e| self.nav_filter.admits(e))
            .collect()
    }

    /// Returns ordered repo-relative paths currently visible in the navigator: the files of
    /// its rows, top to bottom.
    pub fn ordered_visible_paths(&self) -> Vec<String> {
        let rows = self.nav_rows();
        (0..rows.len())
            .filter_map(|row| rows.file_path(row, &self.entries))
            .map(str::to_string)
            .collect()
    }

    fn first_visible_path(&self) -> Option<String> {
        self.ordered_visible_paths()
            .into_iter()
            .next()
            .or_else(|| self.entries.first().map(|e| e.stat.path.clone()))
    }

    /// Builds filtered entries for the `⌘K` / `Ctrl+K` command palette.
    pub fn filtered_palette_entries(&self) -> Vec<PaletteEntry> {
        let q = self.palette_query.text.trim().to_ascii_lowercase();
        let mut out = Vec::new();
        // Repo View jumps through the repository first, and its own commands come before
        // both: the reviewer there is browsing files, not reviewing changes.
        let repo_view = self.view() == WorkspaceView::Repo;
        if repo_view {
            // The same caps as the terminal's fuzzy list: 100 files before anything is typed,
            // 4,000 for a query, so the palette never builds a row for a whole monorepo.
            let mut added = 0usize;
            let repo_cap = if q.is_empty() { 100 } else { 4_000 };
            for path in &self.repo_files_shown {
                if q.is_empty() || path.to_ascii_lowercase().contains(&q) {
                    out.push(PaletteEntry {
                        group: PaletteGroup::Files,
                        label: path.clone(),
                        hint: Some("source".to_string()),
                        action: PaletteAction::SelectFile(path.clone()),
                    });
                    added += 1;
                    if added >= repo_cap {
                        break;
                    }
                }
            }
            for (label, hint, action) in repo_view_commands() {
                if q.is_empty() || label.to_ascii_lowercase().contains(&q) {
                    out.push(PaletteEntry {
                        group: PaletteGroup::RepoView,
                        label: label.to_string(),
                        hint: hint.map(ToString::to_string),
                        action,
                    });
                }
            }
        }

        let mut seen_paths = HashSet::new();
        if !repo_view {
            for e in &self.entries {
                seen_paths.insert(e.stat.path.as_str());
                if q.is_empty() || e.stat.path.to_ascii_lowercase().contains(&q) {
                    out.push(PaletteEntry {
                        group: PaletteGroup::Files,
                        label: e.stat.path.clone(),
                        hint: Some(if !e.stat.has_counts() {
                            // The line counts have not arrived yet.
                            format!("{} …", e.stat.kind.badge())
                        } else {
                            format!(
                                "{} +{} -{}",
                                e.stat.kind.badge(),
                                e.stat.additions,
                                e.stat.deletions
                            )
                        }),
                        action: PaletteAction::SelectFile(e.stat.path.clone()),
                    });
                }
            }
        }

        // Also allow fuzzy quick-open across unchanged repository files (capped when query is empty).
        let mut repo_added = 0usize;
        let repo_cap = if q.is_empty() { 20 } else { 80 };
        for path in if repo_view {
            &[][..]
        } else {
            self.repo_files.as_slice()
        } {
            if seen_paths.contains(path.as_str()) {
                continue;
            }
            if q.is_empty() || path.to_ascii_lowercase().contains(&q) {
                out.push(PaletteEntry {
                    group: PaletteGroup::Files,
                    label: path.clone(),
                    hint: Some("source".to_string()),
                    action: PaletteAction::SelectFile(path.clone()),
                });
                repo_added += 1;
                if repo_added >= repo_cap {
                    break;
                }
            }
        }

        if repo_view {
            if let Some(source) = &self.source_view {
                for sym in &source.symbols {
                    let label = format!("{} ({})", sym.name, sym.kind.short_label());
                    if q.is_empty() || label.to_ascii_lowercase().contains(&q) {
                        out.push(PaletteEntry {
                            group: PaletteGroup::Symbols,
                            label,
                            hint: Some(format!("L{}", sym.start_line)),
                            action: PaletteAction::JumpToSymbol {
                                path: source.path.clone(),
                                line: sym.start_line,
                            },
                        });
                    }
                }
            }
        } else if let Some(focused) = &self.focused {
            for sym in &focused.changed_symbols {
                let label = format!(
                    "{} {} ({})",
                    sym.change.badge(),
                    sym.name,
                    sym.kind.short_label()
                );
                if q.is_empty() || label.to_ascii_lowercase().contains(&q) {
                    out.push(PaletteEntry {
                        group: PaletteGroup::Symbols,
                        label,
                        hint: sym.new_line.or(sym.old_line).map(|l| format!("L{l}")),
                        action: PaletteAction::JumpToSymbol {
                            path: focused.stat.path.clone(),
                            line: sym.new_line.or(sym.old_line).unwrap_or(1),
                        },
                    });
                }
            }
        }

        let has_repo = self.workspace.is_some();
        let mut commands: Vec<(&str, Option<&str>, PaletteAction)> = Vec::new();
        if has_repo {
            commands.extend([
                (
                    "Mode: Branch + Working Tree",
                    Some("default"),
                    PaletteAction::SetTarget(DiffTarget::BranchAndWorkingTree),
                ),
                (
                    "Mode: Committed Only (merge-base..HEAD)",
                    None,
                    PaletteAction::SetTarget(DiffTarget::CommittedOnly),
                ),
                (
                    "Mode: Uncommitted Only (HEAD -> WT)",
                    None,
                    PaletteAction::SetTarget(DiffTarget::UncommittedOnly),
                ),
                (
                    "Mode: Since Last Review Pass (interdiff)",
                    None,
                    PaletteAction::SetTarget(DiffTarget::SinceLastReview),
                ),
                (
                    "Toggle Split / Unified Diff Layout",
                    Some("s"),
                    PaletteAction::ToggleLayout,
                ),
                (
                    "Toggle Ignore Whitespace",
                    Some("w"),
                    PaletteAction::ToggleWhitespace,
                ),
                (
                    "Show Overview",
                    Some("1"),
                    PaletteAction::ShowTab(frame_ui::WindowTab::Overview),
                ),
                (
                    "Show Changes",
                    Some("2"),
                    PaletteAction::ShowTab(frame_ui::WindowTab::Changes),
                ),
                (
                    "Show Code",
                    Some("3"),
                    PaletteAction::ShowTab(frame_ui::WindowTab::Code),
                ),
                (
                    "Show History",
                    Some("4"),
                    PaletteAction::ShowTab(frame_ui::WindowTab::History),
                ),
                ("Toggle File List", Some("b"), PaletteAction::ToggleFileList),
                ("Toggle Comments", Some("i"), PaletteAction::ToggleComments),
                ("Toggle Side Panel", None, PaletteAction::ToggleInspector),
                ("Browse at Ref", Some("Enter"), PaletteAction::BrowseAtRef),
                (
                    "Compare Ref with Base",
                    Some("c"),
                    PaletteAction::CompareRef,
                ),
                (
                    "View Branch Commits",
                    Some("v"),
                    PaletteAction::ViewBranchCommits,
                ),
                (
                    "Return to Working Tree",
                    Some("Esc"),
                    PaletteAction::ReturnToWorkingTree,
                ),
                (
                    "Show This Line in Code",
                    Some("\\"),
                    PaletteAction::CrossOver,
                ),
                (
                    "Switch Worktree or Branch…",
                    Some("gw"),
                    PaletteAction::SwitchWorktree,
                ),
                (
                    "Search Repository…",
                    Some("⇧⌘F"),
                    PaletteAction::SearchRepository,
                ),
                ("Find in File…", Some("⌘F"), PaletteAction::FindInFile),
                (
                    "Find Textual References",
                    Some("gr"),
                    PaletteAction::FindReferences,
                ),
                (
                    "Filter Files by Path",
                    Some("gF"),
                    PaletteAction::FilterFilesByPath,
                ),
                (
                    "Filter Files by Language",
                    Some("chip"),
                    PaletteAction::CycleFileLanguage,
                ),
                (
                    "Show or Hide Generated and Vendored Files",
                    Some("chip"),
                    PaletteAction::ToggleGeneratedFiles,
                ),
                (
                    "Show All Files Again",
                    None,
                    PaletteAction::ClearFileFilters,
                ),
            ]);
            // Code Mode is offered only where it can be.
            if self.code_mode_offered() {
                commands.push((
                    if self.code_mode() {
                        "Assistant: Back to Ask (read-only)"
                    } else {
                        "Assistant: Code Mode"
                    },
                    Some("ga"),
                    PaletteAction::ToggleAssistantMode,
                ));
            }
            if self.code_mode() && self.code_assistant.waiting_permission().is_some() {
                commands.push((
                    "Go to the Agent's Request",
                    Some(code_mode_ui::SHOW_REQUEST_KEYS),
                    PaletteAction::ShowPermissionRequest,
                ));
            }
        }
        commands.extend([
            (
                "Choose Color Theme…",
                Some("picker"),
                PaletteAction::OpenThemePicker,
            ),
            ("Cycle Color Theme", Some("T"), PaletteAction::CycleTheme),
            (
                "Open Settings",
                Some(repository_ui::SETTINGS_KEY_LABEL),
                PaletteAction::OpenSettings,
            ),
            ("About GlintDiff", None, PaletteAction::OpenAbout),
            ("Check for Updates", None, PaletteAction::CheckForUpdates),
        ]);
        if matches!(
            self.updates.status,
            glintdiff_core::updates::UpdateStatus::ReadyToRestart { .. }
        ) {
            commands.push(("Restart to Update", None, PaletteAction::RestartToUpdate));
        }
        if has_repo {
            commands.extend([
                (
                    "Go to Definition",
                    Some("gd"),
                    PaletteAction::GoToDefinition,
                ),
                ("Peek Definition", Some("K"), PaletteAction::PeekDefinition),
                (
                    "Add Inline Review Comment",
                    Some("c"),
                    PaletteAction::OpenCommentComposer,
                ),
                (
                    "Sync GitHub PR & Atlassian Jira",
                    Some("S"),
                    PaletteAction::SyncExternal,
                ),
                (
                    "Finish Review… (Publish to the Pull Request)",
                    Some("P"),
                    PaletteAction::OpenPublishModal,
                ),
                (
                    "Ask Review Assistant",
                    Some("A"),
                    PaletteAction::OpenAssistant,
                ),
                (
                    "Assistant: Ask About Focused Hunk",
                    None,
                    PaletteAction::AssistantQuickAction(QuickAction::AskAboutHunk),
                ),
                (
                    "Assistant: Review Focused File",
                    None,
                    PaletteAction::AssistantQuickAction(QuickAction::ReviewFile),
                ),
                (
                    "Assistant: Check Against Jira Spec",
                    None,
                    PaletteAction::AssistantQuickAction(QuickAction::CheckAgainstSpec),
                ),
                (
                    "Assistant: Summarize Branch",
                    None,
                    PaletteAction::AssistantQuickAction(QuickAction::SummarizeBranch),
                ),
                (
                    "Toggle Preview (Markdown, Images)",
                    Some("M"),
                    PaletteAction::TogglePreview,
                ),
                ("Reload Repository", Some("r"), PaletteAction::Reload),
            ]);
            if self.overview_rail_enabled() && !self.preview.active {
                commands.push((
                    "Focus Overview Rail",
                    None,
                    PaletteAction::FocusOverviewRail,
                ));
            }
        }
        commands.push((
            "Open Pull Request… (number or URL, no checkout)",
            Some("#"),
            PaletteAction::OpenPullRequest,
        ));

        for (label, hint, action) in self.item_palette_entries() {
            if q.is_empty() || label.to_lowercase().contains(&q) {
                out.push(PaletteEntry {
                    group: PaletteGroup::Commands,
                    label,
                    hint,
                    action,
                });
            }
        }

        for (label, hint, action) in commands {
            if repo_view && repo_view_palette_action(&action) {
                continue;
            }
            if q.is_empty() || label.to_ascii_lowercase().contains(&q) {
                out.push(PaletteEntry {
                    group: PaletteGroup::Commands,
                    label: label.to_string(),
                    hint: hint.map(ToString::to_string),
                    action,
                });
            }
        }

        // The File menu: a command that cannot act now is not listed.
        let mut file = vec![(
            "Open Repository…".to_string(),
            Some(repository_ui::OPEN_REPOSITORY_KEY_LABEL.to_string()),
            PaletteAction::OpenRepository,
        )];
        for recent in self.recent_repositories() {
            file.push((
                format!("Open Recent: {}", recent.name()),
                Some(self.config_paths.display(&recent.path)),
                PaletteAction::OpenRecent(recent.path.clone()),
            ));
        }
        if !self.recent_repositories().is_empty() {
            file.push((
                "Clear Recent Repositories".to_string(),
                None,
                PaletteAction::ClearRecent,
            ));
        }
        if self.can_close_repository() {
            file.push((
                "Close Repository".to_string(),
                Some("Home".to_string()),
                PaletteAction::CloseRepository,
            ));
        }
        if self.workspace.is_some() {
            file.push((
                "Show Home".to_string(),
                Some(home_ui::HOME_KEY_LABEL.to_string()),
                PaletteAction::ShowHome,
            ));
        }
        file.push((
            "Review Queue".to_string(),
            Some(home_ui::HOME_KEY_LABEL.to_string()),
            PaletteAction::ShowReviewQueue,
        ));
        if self.review_queue_enabled() {
            file.push((
                "Refresh Review Queue".to_string(),
                // In a review the key reloads.
                Some("r on Home".to_string()),
                PaletteAction::RefreshReviewQueue,
            ));
            file.push((
                "Next in Review Queue".to_string(),
                Some("N".to_string()),
                PaletteAction::NextInReviewQueue,
            ));
        }
        for (label, hint, action) in file {
            let matches = |text: &str| text.to_ascii_lowercase().contains(&q);
            // Home is where the app starts, and is looked for by that word too.
            let also = matches!(action, PaletteAction::ShowHome) && matches("start page");
            if q.is_empty() || also || matches(&label) || hint.as_deref().is_some_and(matches) {
                out.push(PaletteEntry {
                    group: PaletteGroup::Commands,
                    label,
                    hint,
                    action,
                });
            }
        }

        // Individual theme selection commands (auto + built-ins + user themes).
        let auto_label = "Theme: Auto (System Appearance)";
        if q.is_empty() || auto_label.to_ascii_lowercase().contains(&q) {
            let active = self.theme_spec.eq_ignore_ascii_case("auto");
            out.push(PaletteEntry {
                group: PaletteGroup::Commands,
                label: auto_label.to_string(),
                hint: Some(if active { "active" } else { "auto" }.to_string()),
                action: PaletteAction::SelectTheme("auto".to_string()),
            });
        }
        for t in self.theme_registry.list() {
            let label = format!("Theme: {}", t.label);
            let search =
                format!("{} {} {}", label, t.id, t.appearance.label()).to_ascii_lowercase();
            if q.is_empty() || search.contains(&q) {
                let active = self.theme_spec.eq_ignore_ascii_case(&t.id);
                out.push(PaletteEntry {
                    group: PaletteGroup::Commands,
                    label,
                    hint: Some(if active {
                        "active".to_string()
                    } else {
                        t.id.clone()
                    }),
                    action: PaletteAction::SelectTheme(t.id.clone()),
                });
            }
        }

        out
    }

    /// Resolves the currently active core `Theme` using `system_dark` when `theme_spec == "auto"`.
    pub fn resolved_theme(&self, system_dark: bool) -> Theme {
        self.theme_registry
            .resolve(
                &self.theme_spec,
                system_dark,
                self.app_config.ui.theme_overrides.as_ref(),
            )
            .theme
    }

    /// Selects a theme by name (`"auto"`, preset id, or custom theme name) without altering
    /// viewport scroll position or in-progress comment drafts.
    pub fn set_theme(&mut self, spec: impl Into<String>, system_dark: bool) {
        let spec = spec.into();
        let res = self.theme_registry.resolve(
            &spec,
            system_dark,
            self.app_config.ui.theme_overrides.as_ref(),
        );
        self.theme_spec = res.requested;
        self.refresh_mermaid_theme(system_dark);
        self.status_message = Some(
            res.fallback_warning
                .unwrap_or_else(|| format!("Theme: {}", res.theme.label)),
        );
    }

    /// Cycles live to the next available built-in or user theme in `theme_registry`.
    pub fn cycle_theme(&mut self, system_dark: bool) {
        let current = self.resolved_theme(system_dark);
        let next_id = self.theme_registry.next_theme_id(&current.id);
        self.set_theme(next_id, system_dark);
    }

    /// Executes the currently selected command palette action.
    pub fn execute_palette_action(&mut self, action: PaletteAction) {
        self.palette_open = false;
        self.palette_query = TextEdit::default();
        self.palette_index = 0;

        // A command that acts on the review takes Home away first; the ones that
        // belong to the page, or open a dialog over it, leave it in place.
        let stays_on_page = matches!(
            &action,
            PaletteAction::OpenRepository
                | PaletteAction::OpenRecent(_)
                | PaletteAction::ClearRecent
                | PaletteAction::OpenPullRequest
                | PaletteAction::OpenSettings
                | PaletteAction::OpenAbout
                | PaletteAction::CheckForUpdates
                | PaletteAction::RestartToUpdate
                | PaletteAction::CycleTheme
                | PaletteAction::OpenThemePicker
                | PaletteAction::SelectTheme(_)
                | PaletteAction::CloseRepository
                | PaletteAction::ShowHome
                | PaletteAction::ShowReviewQueue
                | PaletteAction::RefreshReviewQueue
        );
        if !stays_on_page {
            self.close_home();
        }

        // What acts on the file in the pane needs a tab that shows one.
        let acts_on_file = matches!(
            &action,
            PaletteAction::ToggleLayout
                | PaletteAction::ToggleWhitespace
                | PaletteAction::TogglePreview
                | PaletteAction::OpenCommentComposer
                | PaletteAction::GoToDefinition
                | PaletteAction::PeekDefinition
                | PaletteAction::FindInFile
                | PaletteAction::FindReferences
                | PaletteAction::FocusOverviewRail
        );
        if acts_on_file && !self.acts_on_tab_file() {
            return;
        }

        match action {
            PaletteAction::SelectFile(path) => {
                self.show_file_tab();
                self.open_repo_file(&path, false);
            }
            PaletteAction::JumpToSymbol { path, line } => {
                self.navigate_to_target(path, line, DiffSide::New, true, None);
            }
            PaletteAction::SwitchToItem(id) => self.switch_to_item(id),
            PaletteAction::CloseItem(id) => self.close_item(id),
            PaletteAction::SetTarget(target) => self.request_target_switch(target),
            PaletteAction::OpenPullRequest => self.open_pull_request_prompt(),
            PaletteAction::ToggleLayout => self.diff_layout = self.diff_layout.toggle(),
            PaletteAction::ToggleWhitespace => self.toggle_whitespace(),
            PaletteAction::TogglePreview => self.toggle_preview(),
            PaletteAction::ToggleInspector => self.toggle_side_panel(),
            PaletteAction::ToggleComments => self.toggle_comments(),
            PaletteAction::ToggleFileList => self.toggle_file_list(),
            PaletteAction::ShowTab(tab) => self.show_tab(tab, None),
            PaletteAction::CrossOver => self.cross_over(None),
            PaletteAction::CycleTheme => self.cycle_theme(true),
            PaletteAction::OpenThemePicker => self.open_theme_picker(true),
            PaletteAction::SelectTheme(spec) => self.set_theme(spec, true),
            PaletteAction::OpenSettings => self.open_settings(),
            PaletteAction::OpenAbout => self.open_about_modal(),
            PaletteAction::CheckForUpdates => self.check_for_updates(),
            PaletteAction::RestartToUpdate => self.restart_to_update(),
            PaletteAction::OpenCommentComposer => self.open_composer(None, None),
            PaletteAction::SyncExternal => self.sync_external(),
            PaletteAction::OpenPublishModal => self.open_publish_modal(),
            PaletteAction::OpenAssistant => self.open_assistant(),
            PaletteAction::AssistantQuickAction(action) => {
                self.run_assistant_quick_action(action);
            }
            PaletteAction::Reload => self.reload_repo(),
            PaletteAction::OpenRepository => self.choose_repository(),
            PaletteAction::SwitchWorktree => self.open_switcher(),
            PaletteAction::BrowseAtRef => {
                if self.branches_shown() {
                    self.branch_activate();
                } else {
                    self.status_message =
                        Some("Open the Branches navigator to browse a ref.".to_string());
                }
            }
            PaletteAction::CompareRef => {
                if self.branches_shown() {
                    self.branch_compare();
                } else {
                    self.status_message =
                        Some("Open the Branches navigator to compare a ref.".to_string());
                }
            }
            PaletteAction::ViewBranchCommits => {
                if self.branches_shown() {
                    self.branch_view_commits();
                } else {
                    self.status_message =
                        Some("Open the Branches navigator to show a branch's commits.".to_string());
                }
            }
            PaletteAction::ReturnToWorkingTree => {
                if self.is_read_only_browse() {
                    self.return_to_working_tree();
                } else {
                    self.status_message = Some("The working tree is already shown.".to_string());
                }
            }
            PaletteAction::ToggleAssistantMode => self.toggle_assistant_mode(),
            PaletteAction::ShowPermissionRequest => self.show_permission_request(),
            PaletteAction::OpenRecent(path) => self.open_recent(&path),
            PaletteAction::ClearRecent => self.clear_recents(),
            PaletteAction::CloseRepository => self.close_repository(),
            PaletteAction::ShowHome => {
                if !self.home.open {
                    self.toggle_home();
                }
            }
            PaletteAction::ShowReviewQueue => self.show_review_queue(),
            PaletteAction::RefreshReviewQueue => self.refresh_review_queue_on_home(),
            PaletteAction::NextInReviewQueue => self.next_in_review_queue(),
            PaletteAction::GoToDefinition => {
                if self.acts_on_drawn_rows() {
                    self.trigger_code_nav_at_cursor(false, None);
                }
            }
            PaletteAction::PeekDefinition => {
                if self.acts_on_drawn_rows() {
                    self.trigger_code_nav_at_cursor(true, None);
                }
            }
            PaletteAction::SearchRepository => self.open_repo_search(),
            PaletteAction::FindInFile => self.open_find_in_file(),
            PaletteAction::FindReferences => self.open_references(None),
            PaletteAction::FilterFilesByPath => self.focus_tree_filter(),
            PaletteAction::CycleFileLanguage => self.cycle_tree_language(),
            PaletteAction::ToggleGeneratedFiles => self.toggle_hide_generated(),
            PaletteAction::ClearFileFilters => self.clear_tree_filters(),
            PaletteAction::FocusOverviewRail => self.focus_overview_rail(),
        }
    }

    pub fn execute_selected_palette_entry(&mut self) {
        let rows = self.palette_rows();
        let entries = rows.entries();
        let idx = self.palette_index.min(entries.len().saturating_sub(1));
        if let Some(entry) = entries.get(idx) {
            self.execute_palette_action(entry.action.clone());
        }
    }

    pub fn poll_watcher(&mut self) -> bool {
        if let Some(w) = &self.watcher
            && w.is_dirty()
            && !self.dirty_banner
        {
            if glintdiff_core::pull_request::PullRequestKey::from_target(&self.config.target)
                .is_some()
            {
                // The working tree and the branches are not what a pull request review shows:
                // their changes are nothing to reload for. A comparison with another
                // worktree's branch is watched like any range read from the object database.
                w.clear();
                return false;
            }
            self.dirty_banner = true;
            self.look_at_shown_file(self.agent_at_work());
            return true;
        }
        false
    }

    /// Returns the active animation configuration (live draft while Settings is open).
    pub fn effective_animations(&self) -> &AnimationConfig {
        if self.settings.open {
            &self.settings.draft.ui.animations
        } else {
            &self.app_config.ui.animations
        }
    }

    /// Opens the interactive Settings dialog, preserving current reading viewport and drafts.
    pub fn open_settings(&mut self) {
        self.palette_open = false;
        self.composer_open = false;
        self.publish_open = false;
        self.theme_picker_open = false;
        self.about_open = false;

        let mut draft = self.app_config.clone();
        draft.ui.theme = self.theme_spec.clone();
        draft.ui.inspector_open = self.inspector_open;
        draft.diff.context_lines = self.diff_opts.context_lines;
        draft.diff.ignore_whitespace = self.diff_opts.ignore_whitespace;

        // The draft carries session state (a `--theme` flag, view toggles), so rows where it
        // differs from the saved config start out as session overrides.
        self.settings.tracker =
            glintdiff_core::settings_changes::ChangeTracker::new(&self.app_config, &draft);
        self.settings.modified_only = false;
        // Settings opens at General, as the terminal app's does; a caller that wants another
        // section picks it after this.
        self.settings.section = crate::settings::SettingsSection::General;
        self.settings.draft = draft;
        self.settings.original = self.app_config.clone();
        self.settings.original_theme_spec = self.theme_spec.clone();
        self.settings.original_diff_opts = self.diff_opts.clone();
        self.settings.original_inspector_open = self.inspector_open;
        self.settings.search_query = TextEdit::default();
        self.settings.sync_text_edits_from_draft();
        let fonts = self.settings.draft.ui.fonts.clone();
        self.fonts_ui.sync_from(&fonts);
        self.open_patterns();
        self.open_trusted();
        self.open_comment_labels();
        self.open_queue_views();
        self.settings.open = true;
        self.revalidate_settings();
    }

    /// Re-validates the Settings draft against available themes and secrets invariants.
    pub fn revalidate_settings(&mut self) {
        let theme_ids: Vec<&str> = self
            .theme_registry
            .list()
            .into_iter()
            .map(|t| t.id.as_str())
            .collect();
        self.settings.validation_errors = self.settings.draft.validate(Some(&theme_ids));
    }

    /// Applies live-previewable Settings options (theme, inspector, diff options) without
    /// discarding drafts or shifting the focused file.
    pub fn apply_settings_live_preview(&mut self, system_dark: bool) {
        self.revalidate_settings();
        if self.theme_spec != self.settings.draft.ui.theme {
            let spec = self.settings.draft.ui.theme.clone();
            self.preview_theme_spec(&spec, system_dark);
        }
        self.inspector_open = self.settings.draft.ui.inspector_open;
        self.refresh_mermaid_theme(system_dark);

        let diff_changed = self.diff_opts.context_lines != self.settings.draft.diff.context_lines
            || self.diff_opts.ignore_whitespace != self.settings.draft.diff.ignore_whitespace;
        if diff_changed {
            self.diff_opts.context_lines = self.settings.draft.diff.context_lines;
            self.diff_opts.ignore_whitespace = self.settings.draft.diff.ignore_whitespace;
            if let Some(path) = self.selected_path.clone()
                && self.main_view_mode == MainViewMode::Diff
            {
                self.select_file(&path);
            }
        }
    }

    /// Cancels Settings and reverts all unsaved live previews.
    pub fn cancel_settings(&mut self) {
        if !self.settings.open {
            return;
        }
        self.settings.open = false;
        // A check of the draft's channel is not about the channel that stays.
        self.updates.sync_config(&self.app_config);
        self.theme_spec = self.settings.original_theme_spec.clone();
        self.refresh_mermaid_theme(self.system_dark.get());
        self.inspector_open = self.settings.original_inspector_open;
        let diff_changed = self.diff_opts != self.settings.original_diff_opts;
        self.diff_opts = self.settings.original_diff_opts.clone();
        if diff_changed
            && let Some(path) = self.selected_path.clone()
            && self.main_view_mode == MainViewMode::Diff
        {
            self.select_file(&path);
        }
        // Patterns and trust are stored when they are changed: Cancel leaves them.
        let mut said = "Settings canceled (changes reverted).".to_string();
        for (changed, note) in [
            (
                self.patterns_ui.form.changed,
                glintdiff_core::autolink_settings::CANCEL_NOTE,
            ),
            (
                self.trusted.list().changed(),
                glintdiff_core::trusted_worktrees::CANCEL_NOTE,
            ),
        ] {
            if changed {
                said.push(' ');
                said.push_str(note);
            }
        }
        self.status_message = Some(said);
    }

    /// Resets the Settings draft to `AppConfig::default()` with live preview.
    pub fn reset_settings_to_defaults(&mut self, system_dark: bool) {
        let settings = &mut self.settings;
        settings
            .tracker
            .reset_all(&mut settings.draft, &mut settings.providers);
        self.settings.sync_text_edits_from_forms();
        let fonts = self.settings.draft.ui.fonts.clone();
        self.fonts_ui.sync_from(&fonts);
        self.apply_settings_live_preview(system_dark);
        self.status_message = Some("Draft reset to defaults (click Save to persist).".to_string());
    }

    /// Shows the draft in every Settings input after it changed from outside the inputs, then
    /// applies the live preview.
    fn settings_draft_restored(&mut self, system_dark: bool) {
        self.settings.sync_text_edits_from_forms();
        let fonts = self.settings.draft.ui.fonts.clone();
        self.fonts_ui.sync_from(&fonts);
        self.apply_settings_live_preview(system_dark);
    }

    /// Resets one setting of the Settings draft to its default, with live preview.
    pub fn reset_setting(
        &mut self,
        id: glintdiff_core::settings_changes::SettingId,
        system_dark: bool,
    ) {
        self.settings.sync_draft_from_text_edits();
        let settings = &mut self.settings;
        settings
            .tracker
            .reset_to_default(&mut settings.draft, &mut settings.providers, id);
        self.settings_draft_restored(system_dark);
        self.status_message = Some(format!(
            "Reset {id} to its default (click Save to persist)."
        ));
    }

    /// Reverts one setting of the Settings draft to its saved value, with live preview.
    pub fn revert_setting(
        &mut self,
        id: glintdiff_core::settings_changes::SettingId,
        system_dark: bool,
    ) {
        self.settings.sync_draft_from_text_edits();
        let settings = &mut self.settings;
        settings
            .tracker
            .revert_to_saved(&mut settings.draft, &mut settings.providers, id);
        self.settings_draft_restored(system_dark);
        self.status_message = Some(format!("Reverted {id} to its saved value."));
    }

    /// Removes one config table entry from the Settings draft.
    pub fn reset_settings_entry(
        &mut self,
        table: glintdiff_core::settings_changes::EntryTable,
        name: &str,
        system_dark: bool,
    ) {
        let settings = &mut self.settings;
        settings
            .tracker
            .reset_entry(&mut settings.draft, table, name);
        self.settings_draft_restored(system_dark);
        self.status_message =
            Some("Entry will be removed from config.toml (click Save to persist).".to_string());
    }

    /// Restores one config table entry of the Settings draft to what is saved.
    pub fn revert_settings_entry(
        &mut self,
        table: glintdiff_core::settings_changes::EntryTable,
        name: &str,
        system_dark: bool,
    ) {
        let settings = &mut self.settings;
        settings
            .tracker
            .revert_entry(&mut settings.draft, table, name);
        self.settings_draft_restored(system_dark);
        self.status_message = Some("Entry restored to its saved value.".to_string());
    }

    /// Resets every setting of one Settings section to its default, with live preview.
    pub fn reset_settings_section(
        &mut self,
        section: settings::SettingsSection,
        system_dark: bool,
    ) {
        if !section.changes_section().tracks_changes() {
            self.status_message = Some(glintdiff_core::autolink_settings::RESET_NOTE.to_string());
            return;
        }
        self.settings.sync_draft_from_text_edits();
        let settings = &mut self.settings;
        settings.tracker.reset_section(
            &mut settings.draft,
            &mut settings.providers,
            section.changes_section(),
        );
        self.settings_draft_restored(system_dark);
        self.status_message = Some(format!(
            "{} reset to defaults (click Save to persist).",
            section.label()
        ));
    }

    /// Validates and atomically persists Settings to `config.toml` (or test override path).
    pub fn save_settings(&mut self, system_dark: bool) -> bool {
        self.settings.sync_draft_from_text_edits();
        self.revalidate_settings();
        if let Some(first) = self
            .settings
            .validation_errors
            .iter()
            .find(|issue| blocks_settings_save(issue))
        {
            self.status_message = Some(format!(
                "Cannot save settings ({}): {}",
                first.field, first.message
            ));
            return false;
        }

        let to_save = self.settings.draft.clone();
        let save_res = match &self.settings.config_path_override {
            Some(path) => ConfigPaths::for_file(path).save(&to_save),
            None => self.config_paths.save(&to_save),
        };

        match save_res {
            Ok(saved) => {
                // A saved default replaces what the session remembered.
                if self.app_config.diff.preview != to_save.diff.preview {
                    self.preview.modes = to_save.diff.preview;
                }
                let remembers = self.app_config.ui.remember_recent_repositories;
                let remembers_changed = remembers != to_save.ui.remember_recent_repositories;
                let github_changed = self.app_config.github != to_save.github;
                let queue_was = self.app_config.review_queue.clone();
                let queue_changed = queue_was != to_save.review_queue;
                self.app_config = to_save;
                // Code Mode turned off stops its agent before anything else.
                self.keep_code_mode_valid();
                self.updates.sync_config(&self.app_config);
                self.comment_labels = self.app_config.comments.labels();
                // A sign-in or another backend can answer what could not be fetched.
                self.link_card.previews.clear_cache();
                self.apply_settings_live_preview(system_dark);
                self.settings.open = false;
                self.status_message = Some(saved.message());
                if remembers_changed {
                    // Turned off, the list is deleted with the save that says so.
                    self.recent_setting_saved();
                }
                if queue_changed {
                    if github_changed && self.review_queue_enabled() {
                        self.queue.queue.reset_freshness();
                        self.queue_details_reset();
                    }
                    // Turned off, the queue's saved list is deleted too.
                    self.review_queue_setting_saved(queue_was.enabled);
                } else if github_changed {
                    self.review_queue_github_setting_saved();
                }
                true
            }
            Err(e) => {
                self.status_message = Some(format!("Failed to save settings: {e}"));
                false
            }
        }
    }
}

fn is_builtin_theme_id(id: &str) -> bool {
    glintdiff_core::theme::Theme::builtin(id).is_some()
}

/// Top-level Rune view function.
pub fn view(s: &AppState, cx: &mut Cx<AppState>) -> El {
    let system_dark = cx.system_dark();
    s.system_dark.set(system_dark);
    let system_reduced_motion = cx.system_reduced_motion();
    s.system_reduced_motion.set(system_reduced_motion);
    let anim = s.effective_animations();
    let reduced_motion = anim.is_reduced_motion(system_reduced_motion);
    cx.reduced_motion(reduced_motion);
    let speed = anim.effective_speed_scale(system_reduced_motion);
    if speed > 0.0 {
        cx.time_scale(speed);
    }

    let core_theme = s.resolved_theme(system_dark);
    let theme = GuiTheme::from_core(&core_theme)
        .with_fonts(ResolvedFonts::from_config(s.effective_fonts()));
    let kit = theme.kit();
    s.frame.window_width.set(cx.window_width());
    s.home.set_width(cx.window_width() - strip_ui::STRIP_WIDTH);
    let mut insets = cx.chrome_insets();
    insets.leading = insets.leading.max(cx.titlebar_inset());
    views::render_app(s, &theme, &kit, insets, system_dark, system_reduced_motion)
}

/// Keys of the open command palette: the list keys ([`ListKey`]) move the selection, run the
/// selected row or close the palette; everything else is typing and goes to the search field.
///
/// [`handle_key`] calls it while nothing has focus, and the palette dialog installs it as its
/// key preview, so it also gets these keys before the focused search field does.
/// `Alt-r` asks for `Some(true)` (regular expression), `Alt-c` for `Some(false)` (matching
/// case); any other key is `None`. Shared by the search dialog and the find bar.
pub fn search_setting_key(e: &KeyEvent) -> Option<bool> {
    if !e.mods.alt || e.mods.cmd || e.mods.ctrl {
        return None;
    }
    let letter = match &e.key {
        Key::Text(text) if text.chars().count() == 1 => {
            text.chars().next().map(|c| c.to_ascii_lowercase())
        }
        Key::Command(c) => Some(c.to_ascii_lowercase()),
        _ => None,
    };
    match letter? {
        'r' => Some(true),
        'c' => Some(false),
        _ => None,
    }
}

/// Flips one setting of the search dialog's query (`regex` or case) and stops the run its old
/// rows came from.
pub fn toggle_search_option(s: &mut AppState, regex: bool) {
    let Some(search) = &mut s.search else {
        return;
    };
    let Some(mut query) = search.query().cloned() else {
        return;
    };
    if regex {
        query.options.regex = !query.options.regex;
    } else {
        query.options.case_sensitive = !query.options.case_sensitive;
    }
    search.set_query(query);
    s.background.cancel_search();
}

/// Flips one setting of the find bar's query and finds its matches again.
pub fn toggle_find_option(s: &mut AppState, regex: bool) {
    let Some(find) = &mut s.find else {
        return;
    };
    if regex {
        find.query.options.regex = !find.query.options.regex;
    } else {
        find.query.options.case_sensitive = !find.query.options.case_sensitive;
    }
    s.recompute_find();
}

/// The keys of the repository search and references dialog, for its `on_key_preview` and for
/// [`handle_key`], exactly as [`palette_key`] is.
pub fn search_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    s.search_key(e, tx)
}

/// The keys of the find bar, for its `on_key_preview` and for [`handle_key`].
pub fn find_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    s.find_key(e, tx)
}

pub fn palette_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    // While an input method composes, the keys that walk its candidates are its own.
    if s.palette_query.preedit().is_some() {
        return false;
    }
    let Some(key) = ListKey::from_event(e) else {
        return false;
    };
    match key {
        ListKey::Dismiss => s.palette_open = false,
        ListKey::Next | ListKey::Previous => {
            let len = s.palette_rows().entries().len();
            s.palette_index = step_selection(s.palette_index, len, key);
            if s.palette_index == 0 {
                // All the way up, so the heading above the first row shows too.
                tx.scroll_to_y(PALETTE_SCROLL_KEY, 0.0);
            } else {
                tx.scroll_into_view_in(PALETTE_SCROLL_KEY, palette_row_key(s.palette_index));
            }
        }
        ListKey::Accept => {
            s.execute_selected_palette_entry();
            s.apply_pending_scroll(tx);
            if let Some(key) = s.pending_focus.take() {
                tx.focus_when_shown(key, false);
            }
        }
    }
    true
}

/// What the composer edits: a stored comment, or one the assistant suggests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditTarget {
    pub id: i64,
    /// The file the comment is on (`None`: the branch), which the dialog names.
    pub path: Option<String>,
    /// `id` is a suggestion's, which becomes a comment when it is saved.
    pub suggestion: bool,
}

/// What the status bar says when an edit of a comment published to GitHub is asked for.
pub const PUBLISHED_LOCK_STATUS: &str =
    "This comment was published to GitHub and cannot be edited here.";

/// Keys of the comment composer: `Esc` closes it and `Tab` cycles the label. The composer
/// installs it as its key preview too, so both work from the focused comment field, where
/// `Esc` would otherwise only take the focus away and `Tab` would move it.
pub fn composer_key(s: &mut AppState, e: &KeyEvent) -> bool {
    match e.key {
        Key::Escape => {
            s.composer_open = false;
            s.composer_body = TextEdit::default();
        }
        // While an input method composes, `Tab` is its own.
        Key::Tab if s.composer_body.preedit().is_none() => {
            s.composer_label.cycle(&s.comment_labels);
        }
        // `Ctrl-B` (or `⌘B`) makes the comment block, or stop blocking.
        Key::Command('b' | 'B') => s.composer_label.toggle_blocking(&s.comment_labels),
        Key::Text(ref t) if (e.mods.ctrl || e.mods.cmd) && t.eq_ignore_ascii_case("b") => {
            s.composer_label.toggle_blocking(&s.comment_labels);
        }
        _ => return false,
    }
    true
}

/// Keys of the Publish Review confirmation: `Esc` closes it and `Tab` cycles the verdict, from
/// the focused summary field as well, as in [`composer_key`].
pub fn publish_key(s: &mut AppState, e: &KeyEvent) -> bool {
    match e.key {
        Key::Escape => {
            s.publish_open = false;
            s.publish_summary = TextEdit::default();
        }
        Key::Tab if s.publish_summary.preedit().is_none() => {
            s.publish_verdict = s.publish_verdict.next();
        }
        _ => return false,
    }
    true
}

/// `Esc` on a typed Settings search clears it; with nothing typed the key is not taken. The
/// search row installs it as its key preview too, so the first `Esc` clears the search from the
/// focused field, which would otherwise only lose the focus.
pub fn settings_search_key(s: &mut AppState, e: &KeyEvent) -> bool {
    if e.key != Key::Escape || s.settings.search_query.text.is_empty() {
        return false;
    }
    // Cleared in place: a new `TextEdit` would be another field to Rune and drop the focus.
    s.settings.search_query.clear();
    true
}

/// Global keyboard handler for Vim-native shortcuts, `⌘K`/`Ctrl+K` palette, `⌘,`/`Ctrl+,` settings,
/// code navigation (`gd`, `Ctrl-]`, `K`, `Ctrl-o`, `Ctrl-i`), and modals.
pub fn handle_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    // `Esc` takes a link's preview card down before it does anything else.
    if e.key == Key::Escape && s.dismiss_link_card() {
        return true;
    }
    // A pane that was hidden since the last key no longer has the keyboard.
    s.settle_focus();
    let held = s.pane_focus_held();
    let handled = key_action(s, e, tx);
    s.keep_pane_focus(held, tx);
    handled
}

/// The keys that act on the file in the main pane, on the lines and hunks of it, or on how the
/// changed files are listed and drawn. Overview and History have neither.
const FILE_KEYS: [&str; 27] = [
    "n", "p", "K", "v", "x", "X", "E", "F", "c", "z", "e", "o", "M", "B", "D", "s", "w", "t", "a",
    "I", "<", ">", "+", "=", "-", "0", "*",
];

/// What [`handle_key`] does with a key.
fn key_action(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    let cmd = e.mods.cmd || e.mods.ctrl;

    let chord_char: Option<char> = match &e.key {
        Key::Command(ch) => Some(ch.to_ascii_lowercase()),
        Key::Text(t) if cmd && t.chars().count() == 1 => {
            t.chars().next().map(|c| c.to_ascii_lowercase())
        }
        _ => None,
    };

    // The question about unsaved text is answered before any other key does anything.
    if s.quit_awaits_answer() {
        s.pending_g = false;
        return quit_ui::quit_confirm_key(s, e, tx);
    }
    if s.switch_awaits_answer() {
        s.pending_g = false;
        return repository_ui::switch_confirm_key(s, e);
    }

    // Open Repository: `⌘O` on macOS, and `Ctrl+Shift+O` (`⌘⇧O`) everywhere. `Ctrl-o`
    // alone stays "jump back", on macOS too, where `⌘` is not Ctrl. The window's chords do
    // nothing behind an open dialog, as nothing behind it takes a key; `⌘K` and `⌘,` still
    // close their own dialog.
    if chord_char == Some('o') && (e.mods.shift || (e.mods.logo && !e.mods.ctrl)) {
        s.pending_g = false;
        if !s.dialog_open() {
            s.choose_repository();
        }
        return true;
    }

    if chord_char == Some('k') {
        s.pending_g = false;
        if s.search_open {
            s.close_search();
        } else if s.palette_open {
            s.palette_open = false;
        } else if !s.dialog_open() {
            s.open_palette();
            tx.focus_when_shown(PALETTE_INPUT_KEY, false);
        }
        return true;
    }

    // The switcher, which `⌘L` closes as well.
    if chord_char == Some('l') && !e.mods.shift && !e.mods.alt {
        s.pending_g = false;
        if s.open_pr.open || !s.dialog_open() {
            s.toggle_switcher();
            if s.open_pr.open {
                tx.focus_when_shown(OPEN_PR_INPUT_KEY, false);
                s.pending_focus = None;
            }
        }
        return true;
    }

    // `⌘A` / `Ctrl+A` while the file navigator has the keyboard, or while Home
    // covers the review: there is no text of the review to select, and Rune would otherwise
    // select the only text there is, the covered diff's.
    if chord_char == Some('a')
        && (s.focused_pane() == FocusPane::Files || s.covers_review())
        && tx.text_selection().is_none()
    {
        return true;
    }

    // `⌘C` / `Ctrl+C`: a selection of code is copied as code, and with nothing selected the
    // cursor's line; any other selection is Rune's to copy. Not while a dialog covers the diff.
    if chord_char == Some('c')
        && !s.dialog_open()
        && !s.covers_review()
        && copy_ui::copy_key(s, e, tx)
    {
        s.pending_g = false;
        return true;
    }

    // A dialog takes the keys from here on, so a `g` pressed before it opened, or before
    // `⌘,`, does not change what a key means after it closes.
    if chord_char == Some(',')
        || s.settings.open
        || s.crash_report_open()
        || s.about_open
        || s.theme_picker_open
    {
        s.end_g_chord();
    }

    if chord_char == Some(',') {
        if s.settings.open {
            s.cancel_settings();
        } else if !s.dialog_open() {
            s.open_settings();
        }
        return true;
    }

    // `⌘+` / `⌘-` / `⌘0` (or Ctrl): code font size, as in editors and terminals. Not behind a
    // dialog, whose own keys come next.
    if !s.dialog_open() {
        let zoom = match chord_char {
            Some('=' | '+') => Some(Some(2)),
            Some('-') => Some(Some(-2)),
            Some('0') => Some(None),
            _ => None,
        };
        if let Some(steps) = zoom {
            s.pending_g = false;
            s.zoom_code_font(steps);
            return true;
        }
    }

    // `⌘1`–`⌘9`: the items of the strip, also from Home.
    if let Some(place) = chord_char.and_then(|c| c.to_digit(10)).filter(|n| *n > 0)
        && !s.dialog_open()
    {
        s.pending_g = false;
        s.switch_to_item_at(place as usize);
        return true;
    }

    // `⌘B` / `Ctrl+B`: the file list. Home has its own list on the left, and
    // a text field its own meaning for the key.
    if chord_char == Some('b') && !s.dialog_open() && !s.covers_review() {
        s.pending_g = false;
        s.toggle_file_list();
        return true;
    }

    if s.settings.open {
        if chord_char == Some('f') {
            tx.focus_when_shown(SETTINGS_SEARCH_INPUT_KEY, false);
            return true;
        }
        return match e.key {
            Key::Escape => {
                if !settings_search_key(s, e) {
                    s.cancel_settings();
                }
                true
            }
            _ => false,
        };
    }

    if s.crash_report_open() {
        return match e.key {
            Key::Escape => {
                s.close_crash_report();
                true
            }
            _ => false,
        };
    }

    if s.about_open {
        return match e.key {
            Key::Escape | Key::Enter => {
                s.close_about_modal();
                true
            }
            Key::Left | Key::Right => {
                let step = if e.key == Key::Left { -1 } else { 1 };
                s.about_tab = s.about_tab.step(step);
                s.about_copied_at = None;
                if tx.focus_within("about-tabs") {
                    tx.focus(about_ui::tab_key(s.about_tab), true);
                }
                true
            }
            _ => false,
        };
    }

    if s.theme_picker_open {
        return match e.key {
            Key::Escape => {
                s.cancel_theme_picker();
                true
            }
            Key::Down => {
                s.move_theme_picker(1, true);
                true
            }
            Key::Up => {
                s.move_theme_picker(-1, true);
                true
            }
            Key::Enter => {
                let entries = s.theme_picker_entries(true);
                if let Some(entry) = entries.get(s.theme_picker_index) {
                    s.commit_theme_picker(entry.spec.clone(), true);
                } else {
                    s.theme_picker_open = false;
                }
                true
            }
            _ => false,
        };
    }

    if s.search_open {
        s.pending_g = false;
        return s.search_key(e, tx);
    }

    if s.palette_open {
        s.pending_g = false;
        return palette_key(s, e, tx);
    }

    if s.def_picker.is_some() {
        s.pending_g = false;
        return match &e.key {
            Key::Escape => {
                s.def_picker = None;
                true
            }
            Key::Down => {
                if let Some(picker) = &mut s.def_picker
                    && picker.selected + 1 < picker.matches.len()
                {
                    picker.selected += 1;
                }
                true
            }
            Key::Up => {
                if let Some(picker) = &mut s.def_picker {
                    picker.selected = picker.selected.saturating_sub(1);
                }
                true
            }
            Key::Enter => {
                s.confirm_def_picker(Some(tx));
                true
            }
            Key::Text(t) if !cmd => match t.as_str() {
                "j" => {
                    if let Some(picker) = &mut s.def_picker
                        && picker.selected + 1 < picker.matches.len()
                    {
                        picker.selected += 1;
                    }
                    true
                }
                "k" => {
                    if let Some(picker) = &mut s.def_picker {
                        picker.selected = picker.selected.saturating_sub(1);
                    }
                    true
                }
                "e" => {
                    if let Some(chosen) = s
                        .def_picker
                        .as_ref()
                        .and_then(|p| p.matches.get(p.selected))
                        .cloned()
                    {
                        s.def_picker = None;
                        s.open_path_in_editor(&chosen.path, chosen.line);
                    }
                    true
                }
                "q" => {
                    s.def_picker = None;
                    true
                }
                _ => false,
            },
            _ => false,
        };
    }

    if s.peek_snippet.is_some() {
        s.pending_g = false;
        return match &e.key {
            Key::Escape => {
                s.peek_snippet = None;
                true
            }
            Key::Enter => {
                if let Some(snip) = s.peek_snippet.take() {
                    if snip.symbol.is_changed_file {
                        s.navigate_to_target(
                            snip.symbol.path,
                            snip.symbol.line,
                            snip.symbol.side,
                            true,
                            Some(tx),
                        );
                    } else {
                        s.open_path_in_editor(&snip.path, snip.target_line);
                    }
                }
                true
            }
            Key::Text(t) if !cmd => match t.as_str() {
                "e" => {
                    if let Some(snip) = s.peek_snippet.take() {
                        s.open_path_in_editor(&snip.path, snip.target_line);
                    }
                    true
                }
                "q" | "K" => {
                    s.peek_snippet = None;
                    true
                }
                _ => false,
            },
            _ => false,
        };
    }

    if s.composer_open {
        s.pending_g = false;
        return composer_key(s, e);
    }

    if s.publish_open {
        s.pending_g = false;
        return publish_key(s, e);
    }

    if s.thread_dialog.is_some() {
        s.pending_g = false;
        return thread_actions_ui::thread_dialog_key(s, e);
    }

    if s.open_pr.open {
        s.pending_g = false;
        return switcher_ui::switcher_key(s, e, tx);
    }

    if s.code_trust.is_some() {
        s.pending_g = false;
        return code_mode_ui::trust_window_key(s, e, tx);
    }

    // While Home shows, over a review or alone, the keys are its own.
    if s.shows_home() {
        s.pending_g = false;
        return home_ui::home_key(s, e, tx);
    }

    // `Tab` / `Shift-Tab`: the keyboard goes to the next or the previous pane. In a dialog
    // (the branches above) and in a text field, `Tab` keeps the meaning it has there.
    if e.key == Key::Tab && !cmd && !e.mods.alt {
        s.pending_g = false;
        s.cycle_focus(e.mods.shift, tx);
        return true;
    }

    // `⌘F` / `Ctrl-F` finds in the file the Source view shows; with Shift it searches the
    // whole repository. A dialog that holds text of its own keeps the key.
    let dialog_holds_text = s.palette_open
        || s.composer_open
        || s.publish_open
        || s.theme_picker_open
        || s.about_open
        || s.search_open;
    if chord_char == Some('f') && !dialog_holds_text {
        s.pending_g = false;
        if e.mods.shift {
            s.open_repo_search();
            tx.focus_when_shown(crate::SEARCH_INPUT_KEY, false);
        } else if s.find.is_some() {
            // The bar is open and its field lost the keyboard: the key asks for it back.
            s.pending_focus = Some(crate::FIND_INPUT_KEY);
            tx.focus_when_shown(crate::FIND_INPUT_KEY, false);
        } else {
            s.open_find_in_file();
            if s.find.is_some() {
                tx.focus_when_shown(crate::FIND_INPUT_KEY, false);
            }
        }
        return true;
    }

    // Ctrl-] (go to definition), Ctrl-o (jump back), Ctrl-i (jump forward).
    if chord_char == Some(']') {
        s.pending_g = false;
        s.code_nav_at_cursor_key(false, tx);
        return true;
    }
    if chord_char == Some('o') {
        s.pending_g = false;
        s.jump_back(Some(tx));
        return true;
    }
    if chord_char == Some('i') {
        s.pending_g = false;
        s.jump_forward(Some(tx));
        return true;
    }

    // Two-key `g` chord (`gd` -> go to definition, `gg` -> the top of the focused pane,
    // `gt` / `gT` -> the next / previous side panel tab, `gw` -> the Worktree Switcher).
    if let Key::Text(t) = &e.key
        && !cmd
    {
        if t == "g" {
            if s.pending_g {
                s.end_g_chord();
                s.move_in_focused_pane(Move::Top, tx);
                return true;
            }
            s.pending_g = true;
            s.status_message = Some(G_CHORD_HINT.to_string());
            return true;
        }
        if t == "d" && s.pending_g {
            s.end_g_chord();
            s.code_nav_at_cursor_key(false, tx);
            return true;
        }
        if t == "w" && s.pending_g {
            s.end_g_chord();
            s.open_switcher();
            return true;
        }
        // `gb` and `gp` are the blame keys in Repo View's Source view; elsewhere `b` and `p`
        // keep the meaning they have on `main`.
        if (t == "b" || t == "p") && s.pending_g && s.blame_keys_act() {
            s.end_g_chord();
            if t == "b" {
                s.blame_open_commit();
            } else {
                s.blame_parent();
            }
            return true;
        }
        if t == "a" && s.pending_g {
            s.end_g_chord();
            s.toggle_assistant_mode();
            return true;
        }
        if t == "y" && s.pending_g {
            s.end_g_chord();
            s.show_permission_request();
            return true;
        }
        if (t == "t" || t == "T") && s.pending_g {
            s.end_g_chord();
            s.step_panel_tab(t == "T");
            return true;
        }
        if t == "v" && s.pending_g {
            s.end_g_chord();
            s.cross_over(Some(tx));
            return true;
        }
        if t == "c" && s.pending_g {
            s.end_g_chord();
            s.toggle_history_subview();
            return true;
        }
        if t == "r" && s.pending_g {
            s.end_g_chord();
            s.open_references(Some(tx));
            return true;
        }
        if t == "/" && s.pending_g {
            s.end_g_chord();
            s.open_repo_search();
            tx.focus_when_shown(crate::SEARCH_INPUT_KEY, false);
            return true;
        }
        if t == "f" && s.pending_g {
            s.end_g_chord();
            s.open_find_in_file();
            if s.find.is_some() {
                tx.focus_when_shown(crate::FIND_INPUT_KEY, false);
            }
            return true;
        }
        if t == "F" && s.pending_g {
            s.end_g_chord();
            s.focus_tree_filter();
            tx.focus_when_shown(TREE_FILTER_INPUT_KEY, false);
            return true;
        }
        if t == "\\" {
            s.end_g_chord();
            s.cross_over(Some(tx));
            return true;
        }
        if let Some(tab) = frame_ui::WindowTab::from_digit(t) {
            s.end_g_chord();
            s.show_tab(tab, Some(tx));
            return true;
        }
    }
    s.end_g_chord();

    // Repo View's history surfaces have keys of their own while they are shown.
    // The commit inspector owns its keys while it is open and the main pane has the
    // keyboard, whatever the navigator shows. `Esc` closes it before it leaves a browsed ref.
    if s.history.inspector.is_some()
        && e.key == Key::Escape
        && s.focused_pane() != FocusPane::Inspector
    {
        s.history.close_commit();
        s.keyboard_to(FocusPane::Files);
        s.status_message = Some("Back to the commit list.".to_string());
        return true;
    }
    // `Esc` is the one step back from Browse-at-Ref the banner promises.
    if e.key == Key::Escape && s.is_read_only_browse() && s.focused_pane() != FocusPane::Inspector {
        s.return_to_working_tree();
        return true;
    }
    if s.history_is_commits()
        && s.focused_pane() == FocusPane::Files
        && let Key::Text(t) = &e.key
        && !cmd
    {
        match t.as_str() {
            "f" => {
                crate::history_ui::focus_filter(tx);
                return true;
            }
            "a" => {
                s.history_cycle_scope();
                return true;
            }
            "m" => {
                s.history_toggle_merges();
                return true;
            }
            "H" => {
                s.history_toggle_file();
                return true;
            }
            _ => {}
        }
    }
    // `y`, `Y` and `n` answer the request of the Code Mode agent while the side panel's `AI`
    // tab has the keyboard.
    if code_mode_ui::permission_key(s, e, tx.key_repeat()) {
        return true;
    }

    // The Branches navigator's own keys: filter, compare and branch commits.
    if crate::branches_ui::branch_key(s, e, tx) {
        return true;
    }

    // The keys that move a cursor go to the pane that has the keyboard: `j` / `k` and the
    // arrows, `h` / `l`, `G`, `Home` / `End`, `Ctrl-d` / `Ctrl-u`, the page keys, `Enter` and
    // `Space`.
    if let Some(step) = Move::from_event(e) {
        return s.move_in_focused_pane(step, tx);
    }

    // `H` cycles which comments the Comments tab lists, while the tab is shown.
    if let Key::Text(t) = &e.key
        && !cmd
        && t == "H"
        && s.panel_shown()
        && s.inspector_tab == InspectorTab::Comments
    {
        s.cycle_comment_filter();
        return true;
    }

    // `R` / `o` resolve and reopen the comment under the cursor of the Comments tab while the
    // side panel has the keyboard; elsewhere `o` switches between diff and source.
    if let Key::Text(t) = &e.key
        && !cmd
        && s.focused_pane() == FocusPane::Inspector
        && s.inspector_tab == InspectorTab::Comments
    {
        match t.as_str() {
            "R" => {
                s.resolve_cursor_comment();
                return true;
            }
            "o" => {
                s.reopen_cursor_comment();
                return true;
            }
            "z" => {
                s.fold_cursor_comment();
                return true;
            }
            "c" if s.cursor_replies_on_github() => {
                s.reply_to_cursor_thread();
                if s.thread_dialog.is_some() {
                    tx.focus_when_shown(thread_actions_ui::THREAD_REPLY_INPUT_KEY, false);
                    s.pending_focus = None;
                }
                return true;
            }
            "U" => {
                s.edit_cursor_comment();
                if s.composer_open {
                    tx.focus_when_shown(COMPOSER_INPUT_KEY, false);
                }
                return true;
            }
            _ => {}
        }
    }

    // The keys that act on the file in the pane, or on how it is listed and drawn, do nothing
    // on a tab that shows none.
    if let Key::Text(t) = &e.key
        && !cmd
        && !s.tab_shows_file()
        && FILE_KEYS.contains(&t.as_str())
    {
        s.acts_on_tab_file();
        return true;
    }

    match &e.key {
        Key::Text(t) if !cmd => match t.as_str() {
            "n" => {
                s.move_to_hunk(true, tx);
                true
            }
            "Q" => {
                s.toggle_home();
                true
            }
            "N" => {
                s.next_in_review_queue();
                if s.open_pr.open {
                    tx.focus_when_shown(OPEN_PR_INPUT_KEY, false);
                    s.pending_focus = None;
                }
                true
            }
            "p" => {
                s.move_to_hunk(false, tx);
                true
            }
            "K" => {
                s.code_nav_at_cursor_key(true, tx);
                true
            }
            "v" => {
                s.toggle_focused_file_reviewed();
                true
            }
            "x" => {
                s.toggle_cursor_hunk_reviewed(tx);
                true
            }
            "X" => {
                s.flag_cursor_hunk(tx);
                true
            }
            "E" => {
                s.expand_context_at_cursor(tx);
                true
            }
            "F" => {
                s.toggle_full_context();
                true
            }
            "s" => {
                s.diff_layout = s.diff_layout.toggle();
                true
            }
            "w" => {
                s.toggle_whitespace();
                true
            }
            "i" => {
                s.toggle_comments();
                true
            }
            "]" => {
                s.open_next_file(tx);
                true
            }
            "S" => {
                s.sync_external();
                true
            }
            "A" => {
                s.open_assistant();
                tx.focus_when_shown(ASSISTANT_INPUT_KEY, false);
                s.pending_focus = None;
                true
            }
            "P" => {
                s.open_publish_modal();
                if s.publish_open {
                    tx.focus_when_shown(PUBLISH_INPUT_KEY, false);
                }
                true
            }
            "#" => {
                s.open_pull_request_prompt();
                if s.open_pr.open {
                    tx.focus_when_shown(OPEN_PR_INPUT_KEY, false);
                    s.pending_focus = None;
                }
                true
            }
            "b" => {
                s.toggle_file_list();
                true
            }
            "B" => {
                s.toggle_blame();
                true
            }
            "t" => {
                s.nav_mode = s.nav_mode.next();
                true
            }
            "a" => {
                if s.view() == WorkspaceView::Review {
                    let next = s.nav_scope.toggle();
                    s.set_nav_scope(next);
                }
                true
            }
            "o" => {
                s.toggle_diff_source_mode();
                true
            }
            "M" => {
                s.toggle_preview();
                true
            }
            // Zoom keys belong to the image preview while it shows, and to a Mermaid
            // diagram while the pointer is on its card or the diagram has focus.
            "+" | "=" if s.picture_preview_showing() => {
                s.zoom_preview(ZoomStep::In, tx);
                true
            }
            "+" | "="
                if s.preview
                    .zoom_mermaid_at_pointer(mermaid_ui::DiagramZoom::In, tx) =>
            {
                true
            }
            "-" if s.picture_preview_showing() => {
                s.zoom_preview(ZoomStep::Out, tx);
                true
            }
            "-" if s
                .preview
                .zoom_mermaid_at_pointer(mermaid_ui::DiagramZoom::Out, tx) =>
            {
                true
            }
            "0" if s.picture_preview_showing() => {
                s.zoom_preview(ZoomStep::Fit, tx);
                true
            }
            "0" if s
                .preview
                .zoom_mermaid_at_pointer(mermaid_ui::DiagramZoom::Fit, tx) =>
            {
                true
            }
            "*" if s.picture_preview_showing() => {
                s.zoom_preview(ZoomStep::ActualSize, tx);
                true
            }
            // The comparison keys belong to a changed image while its two pictures show.
            "I" if s.comparison_showing() => {
                s.cycle_compare_mode();
                true
            }
            // A divider is where it was put at once, like a cursor.
            "<" if s.comparison_showing() => {
                tx.instant();
                s.step_comparison(-1.0)
            }
            ">" if s.comparison_showing() => {
                tx.instant();
                s.step_comparison(1.0)
            }
            "T" => {
                s.cycle_theme(true);
                true
            }
            "z" => {
                if s.acts_on_cursor_row() {
                    s.fold_comments_at_cursor();
                }
                true
            }
            "D" => {
                s.jump_to_review_from_repo(Some(tx));
                true
            }
            "c" => {
                s.open_composer_at_cursor(tx);
                if s.composer_open {
                    tx.focus_when_shown(COMPOSER_INPUT_KEY, false);
                }
                true
            }
            "r" => {
                s.reload_repo();
                true
            }
            "e" => {
                s.open_editor_at_cursor();
                true
            }
            "/" => {
                s.open_palette();
                tx.focus_when_shown(PALETTE_INPUT_KEY, false);
                true
            }
            _ => false,
        },
        _ => false,
    }
}

/// Key of the element of a diff line inside its row: the line in the Unified layout, its cell
/// in the Split layout. A row is named for scrolling by [`AppState::diff_line_key`].
pub fn diff_line_element_key(layout: DiffLayoutMode, side: DiffSide, line: u32) -> String {
    let l = match layout {
        DiffLayoutMode::Unified => 'u',
        DiffLayoutMode::SideBySide => 's',
    };
    let s = match side {
        DiffSide::Old => "old",
        DiffSide::New => "new",
    };
    format!("diff-line-{l}-{s}-{line}")
}

/// Key of the element of a line of the Source view inside its row. A row is named for
/// scrolling by [`AppState::source_line_key`].
pub fn source_line_element_key(line: u32) -> String {
    format!("source-line-{line}")
}

/// Key of the line number drawn in the row of [`source_line_element_key`]: every line number
/// starts at the same x, marked or not.
pub fn source_line_number_key(line: u32) -> String {
    format!("source-number-{line}")
}

fn diff_contains_line(diff: &glintdiff_core::diff::FileDiff, side: DiffSide, target: u32) -> bool {
    diff.hunks.iter().any(|h| {
        h.lines.iter().any(|l| match side {
            DiffSide::New => l.new_line == Some(target),
            DiffSide::Old => l.old_line == Some(target),
        })
    })
}

/// Where the cursor starts in a diff: in the first hunk that has a change, on its first added
/// line, or on its first changed line when it adds nothing.
fn first_changed_line_cursor(focused: &FocusedFileView) -> Option<(DiffSide, u32, Option<usize>)> {
    use glintdiff_core::diff::DiffLineKind;
    for h in &focused.diff.hunks {
        for l in &h.lines {
            if l.kind == DiffLineKind::Added
                && let Some(n) = l.new_line
            {
                return Some((DiffSide::New, n, None));
            }
        }
        for l in &h.lines {
            if l.kind != DiffLineKind::Context {
                if let Some(n) = l.new_line {
                    return Some((DiffSide::New, n, None));
                }
                if let Some(o) = l.old_line {
                    return Some((DiffSide::Old, o, None));
                }
            }
        }
    }
    focused
        .diff
        .hunks
        .first()
        .map(|h| (DiffSide::New, h.new_start.max(1), None))
}

/// Named headless scene descriptor for Rune `--scene` / `--snap` verification.
pub type SceneDef = (&'static str, fn(&mut AppState));

/// The scene of a first start outside any repository: Home with nothing opened before and the
/// card that says what the Review Queue does. Unlike the scenes of a review it cannot be left
/// again.
pub const NO_REPOSITORY_SCENE: &str = "home-start";

/// The scene of Home over a review that stays open: the first view of the Review Queue, with
/// the details of its first row.
pub const HOME_SCENE: &str = "home";
/// Home while the first row's details are on their way.
pub const HOME_LOADING_SCENE: &str = "home-details-loading";
/// Home with a pull request chosen that has no clone here.
pub const HOME_UNCLONED_SCENE: &str = "home-uncloned";
/// Home with the places folded away by hand.
pub const HOME_FOLDED_SCENE: &str = "home-folded";
/// Home in a narrow window. Rendered as wide as it is laid out for (`--size 760x820`).
pub const HOME_NARROW_SCENE: &str = "home-narrow";
/// Home in a narrow window, with the details in place of the rows (`--size 760x820`).
pub const HOME_NARROW_DETAIL_SCENE: &str = "home-narrow-details";
/// Home with a refresh on its way that counts the rows it has read threads and checks of.
pub const HOME_REFRESHING_SCENE: &str = "home-refreshing";
/// Home when nothing waits.
pub const HOME_EMPTY_SCENE: &str = "home-empty";
/// Home with the rows of an earlier refresh and the request limit the last one ran into.
pub const HOME_RATE_LIMITED_SCENE: &str = "home-rate-limited";
/// Home without a login.
pub const HOME_SIGNED_OUT_SCENE: &str = "home-signed-out";
/// Home with the rows of an earlier refresh and no network.
pub const HOME_OFFLINE_SCENE: &str = "home-offline";
/// Home with what only this machine knows: a pull request that changed since its review was
/// opened here, and two snoozed ones out of the view.
pub const HOME_LOCAL_SCENE: &str = "home-changed";
/// The question how long to snooze a row.
pub const HOME_SNOOZE_SCENE: &str = "home-snooze";
/// Home on the Snoozed view.
pub const HOME_SNOOZED_SCENE: &str = "home-snoozed";
/// Home asking for the name of the view Save as view keeps.
pub const HOME_SAVE_VIEW_SCENE: &str = "home-save-view";
/// The repositories on Home, with the Review Queue on.
pub const HOME_REPOSITORIES_SCENE: &str = "home-repositories";
/// The repositories on Home while the Review Queue is off.
pub const HOME_QUEUE_OFF_SCENE: &str = "home-queue-off";

/// Home over the review with the sample queue of `scene` and the row `selected` chosen, against
/// the scenes' fixed clock.
fn home_scene(
    s: &mut AppState,
    scene: review_queue_ui::QueueScene,
    selected: usize,
    loading: bool,
) {
    s.clock = glintdiff_core::review_queue::sample::sample_clock();
    s.palette_open = false;
    s.composer_open = false;
    s.publish_open = false;
    s.theme_picker_open = false;
    s.about_open = false;
    s.peek_snippet = None;
    s.def_picker = None;
    s.status_message = None;
    s.home_queue_scene(scene, selected, loading);
}

/// The sample rows on Home, with their details read.
fn home_rows_scene(s: &mut AppState) {
    home_scene(s, review_queue_ui::QueueScene::Rows, 0, false);
}

/// The scene of a review opened from the Review Queue just after it was published: the status
/// line names the key that opens the next pull request.
pub const REVIEW_QUEUE_NEXT_SCENE: &str = "review-queue-next";

/// The scene of a review with a sync of its pull request and a thread action on GitHub on
/// their way: the status bar names the first and counts the other.
pub const ACTIVITY_SCENE: &str = "activity";

/// [`ACTIVITY_SCENE`] with `[ui.animations] mode = "off"`: the loader stands still.
pub const ACTIVITY_STATIC_SCENE: &str = "activity-static";

/// A review with a sync and a thread action on their way, and animations off when `still`.
fn activity_scene(s: &mut AppState, still: bool) {
    s.show_inspector_tab(InspectorTab::PrAndIssues);
    s.palette_open = false;
    s.composer_open = false;
    s.publish_open = false;
    s.theme_picker_open = false;
    s.about_open = false;
    s.peek_snippet = None;
    s.open_pr.open = false;
    s.open_pr.fetching = None;
    if still {
        s.app_config.ui.animations.mode = glintdiff_core::config::AnimationMode::Off;
    }
    s.status_message = None;
    s.mark_external_work_for_scene(true, false);
    s.thread_actions
        .start(glintdiff_core::thread_actions::PendingThreadAction {
            thread_id: "PRRT_sample".to_string(),
            action: glintdiff_core::thread_actions::ThreadAction::Resolve,
        });
}

/// The scene of a review with the notice about a crash of an earlier run.
pub const CRASH_NOTICE_SCENE: &str = "crash-notice";

/// The scene of the dialog with the report of a crash of an earlier run.
pub const CRASH_REPORT_SCENE: &str = "crash-report";

/// The scene of the first frame of a start, before the change list has arrived: no file is
/// open in it, so it has no diff pane.
pub const STARTING_SCENE: &str = "starting";

/// The diff of the selected file in `layout` with the keyboard in the main pane and the
/// cursor three lines below the first change, for the scenes that show the cursor row.
fn cursor_scene(s: &mut AppState, layout: DiffLayoutMode) {
    s.diff_layout = layout;
    s.inspector_open = false;
    s.palette_open = false;
    s.composer_open = false;
    s.publish_open = false;
    s.theme_picker_open = false;
    s.about_open = false;
    s.peek_snippet = None;
    s.def_picker = None;
    s.focus = FocusPane::Diff;
    let rows = s.diff_rows();
    let below = s
        .cursor_row()
        .map(|row| rows.step_lines(row, 3))
        .zip(s.focused.as_ref())
        .and_then(|(row, focused)| rows.line_at(row, focused));
    if let Some((side, line)) = below {
        s.active_diff_cursor = Some((side, line, None));
    }
}

/// Opens the side panel on the PR tab with every overlay closed, for the scenes that show it.
/// The canned pull request discussion with its threads moved onto the file in the pane, for
/// the scenes of GitHub threads: the first open on the file's first changed line, the second
/// resolved on the file as a whole, the third outdated, written on a line that reads
/// otherwise now.
fn github_scene_context(s: &AppState) -> ExternalReviewContext {
    let mut context = glintdiff_core::providers::sample_discussion_context();
    let (Some(focused), Some(pr)) = (&s.focused, &mut context.pull_request) else {
        return context;
    };
    let line = first_changed_line_cursor(focused).map_or(1, |(_, line, _)| line);
    for thread in &mut pr.threads {
        thread.path = focused.stat.path.clone();
    }
    if let Some(open) = pr.threads.get_mut(0) {
        open.line = Some(line);
        open.side = DiffSide::New;
        open.diff_hunk = None;
    }
    if let Some(on_file) = pr.threads.get_mut(1) {
        on_file.line = None;
        on_file.original_line = None;
    }
    context
}

/// The id of the published comment of the `comment-published` scene, made in memory only.
const SCENE_PUBLISHED_COMMENT_ID: i64 = -2;

/// A comment published to GitHub on the first changed line of the file in the pane, made in
/// memory (a scene never writes to the store of the repository it renders), and the thread a
/// sync read its copy into; the Comments tab has the keyboard and its cursor on the comment.
fn published_comment_scene(s: &mut AppState) {
    let mut context = github_scene_context(s);
    s.clock = discussion_clock(&context);
    let Some(focused) = &s.focused else {
        s.set_external(context);
        return;
    };
    let (side, line) = first_changed_line_cursor(focused)
        .map_or((DiffSide::New, 1), |(side, line, _)| (side, line));
    let path = focused.stat.path.clone();
    let at = context
        .pull_request
        .as_ref()
        .map(|pr| pr.fetched_at)
        .unwrap_or_default();
    let comment = ReviewComment {
        id: SCENE_PUBLISHED_COMMENT_ID,
        session_id: 0,
        path: Some(path.clone()),
        anchor_kind: AnchorKind::Line,
        side,
        start_line: Some(line),
        end_line: Some(line),
        hunk_hash: None,
        label: "question".into(),
        blocking: false,
        state: glintdiff_core::store::CommentState::Open,
        body: "Should this be configurable?".to_string(),
        snippet: None,
        github_comment_id: Some(
            "https://github.com/acme/platform/pull/7#pullrequestreview-55".to_string(),
        ),
        created_at: at,
        updated_at: at,
        edited_at: None,
        fold: Default::default(),
        replies: Vec::new(),
    };
    if let Some(pr) = &mut context.pull_request {
        pr.threads.push(glintdiff_core::providers::PrReviewThread {
            id: "t-published".into(),
            path,
            line: Some(line),
            original_line: Some(line),
            side,
            viewer_can_resolve: true,
            comments: vec![glintdiff_core::providers::PrThreadComment {
                id: "t-published-1".into(),
                author: "reviewer".into(),
                body: s
                    .comment_labels
                    .written(&comment.label, comment.blocking, &comment.body),
                created_at: at,
                url: Some("https://github.com/acme/platform/pull/7#discussion_r55".into()),
                review_id: Some(55),
            }],
            ..Default::default()
        });
    }
    // The Comments tab lists the review's comments, the diff those of the file in the pane.
    if let Some(focused) = &mut s.focused
        && !focused.comments.iter().any(|c| c.id == comment.id)
    {
        focused.comments.push(comment.clone());
    }
    if !s.all_comments.iter().any(|c| c.id == comment.id) {
        s.all_comments.insert(0, comment);
    }
    s.main_rows_changed();
    s.set_external(context);
    s.comment_filter = glintdiff_core::review_threads::CommentFilter::Mine;
    s.comment_cursor = Some(CommentKey::Local(SCENE_PUBLISHED_COMMENT_ID));
    s.inspector_open = true;
    s.inspector_tab = InspectorTab::Comments;
    s.focus = FocusPane::Inspector;
    s.palette_open = false;
    s.composer_open = false;
    s.publish_open = false;
    s.theme_picker_open = false;
    s.about_open = false;
    s.peek_snippet = None;
    s.def_picker = None;
}

/// A clock that stands at the time the canned discussion was read, so its times read the
/// same in every render.
fn discussion_clock(context: &ExternalReviewContext) -> glintdiff_core::comment_time::Clock {
    match &context.pull_request {
        Some(pr) => glintdiff_core::comment_time::Clock::fixed(pr.fetched_at),
        None => glintdiff_core::comment_time::sample_clock(),
    }
}

/// The `PR & Jira` tab of the canned review with the preview card of one of its links: the
/// pointer is taken to rest on the link's line box where the tab draws it at 1320 × 820.
fn link_card_scene(s: &mut AppState, which: SampleCard) {
    s.set_external(glintdiff_core::providers::sample_review_context());
    show_pr_tab(s);
    s.clock = glintdiff_core::comment_time::sample_clock();
    let (previews, _) = glintdiff_core::link_preview::sample::previews(which);
    let rect = match which {
        SampleCard::Issue => [1026.0, 492.0, 22.0, 17.0],
        SampleCard::Offline => [1026.0, 635.0, 66.0, 17.0],
        SampleCard::PullRequest | SampleCard::Loading => [1026.0, 573.0, 110.0, 17.0],
    };
    s.link_card.previews = previews;
    s.link_card.rect = Some(rect);
}

fn show_pr_tab(s: &mut AppState) {
    s.show_inspector_tab(InspectorTab::PrAndIssues);
    s.palette_open = false;
    s.composer_open = false;
    s.publish_open = false;
    s.theme_picker_open = false;
    s.about_open = false;
    s.peek_snippet = None;
    s.def_picker = None;
}

/// Loads a synthetic changed-image pair into the main pane for deterministic raster-format
/// scenes (`preview-avif`, `preview-jxl`, `preview-exr`) without relying on committed image
/// changes in the repository under inspection.
fn sample_raster_scene(
    s: &mut AppState,
    path: &str,
    old_bytes: Vec<u8>,
    new_bytes: Vec<u8>,
    mode: compare_ui::CompareMode,
) {
    use glintdiff_core::FocusedFileView;
    use glintdiff_core::diff::FileDiff;
    use glintdiff_core::git::{FileBlobs, FileChangeKind, FileChangeStat};
    use glintdiff_core::preview::{DiffPreview, inspect_blob};
    use glintdiff_core::store::FileHunkProgress;

    s.palette_open = false;
    s.composer_open = false;
    s.publish_open = false;
    s.theme_picker_open = false;
    s.about_open = false;
    s.peek_snippet = None;
    s.def_picker = None;
    s.inspector_open = false;

    let old_size = old_bytes.len() as u64;
    let new_size = new_bytes.len() as u64;
    let preview = DiffPreview {
        old: inspect_blob(path, Some(&old_bytes), old_size, false),
        new: inspect_blob(path, Some(&new_bytes), new_size, false),
    };
    s.main_view_mode = MainViewMode::Diff;
    s.selected_path = Some(path.to_string());
    s.focused = Some(FocusedFileView {
        stat: FileChangeStat {
            path: path.to_string(),
            old_path: None,
            kind: FileChangeKind::Modified,
            additions: 0,
            deletions: 0,
            is_binary: true,
            is_untracked: false,
            old_oid: Some("0000000000000000000000000000000000000001".to_string()),
            new_oid: Some("0000000000000000000000000000000000000002".to_string()),
            old_size,
            new_size,
            truncated: false,
            net_diff_hash: String::new(),
            submodule: None,
            stats_pending: false,
        },
        blobs: FileBlobs {
            old_bytes: Some(old_bytes),
            new_bytes: Some(new_bytes),
            old_text: String::new(),
            new_text: String::new(),
            is_binary: true,
            truncated: false,
            old_size,
            new_size,
        }
        .into(),
        diff: FileDiff {
            path: path.to_string(),
            old_path: None,
            is_binary: true,
            truncated: false,
            total_old_lines: 0,
            total_new_lines: 0,
            additions: 0,
            deletions: 0,
            hunks: Vec::new(),
            hidden_after: 0,
        },
        hunk_statuses: Vec::new(),
        hunk_progress: FileHunkProgress::default(),
        changed_symbols: Vec::new(),
        file_status: DerivedStatus::Unreviewed,
        comments: Vec::new(),
        preview,
    });
    s.main_file_changed();
    s.sync_preview_after_load(false);
    if !s.preview.active {
        s.toggle_preview();
    }
    s.set_compare_mode(mode);
    s.preview.wait_for_images();
}

/// A changed image with an old and a new picture, compared in `mode`: the one with the most
/// bytes, where a comparison has most to show, or with `sizes_differ` the first whose two
/// pictures have different pixel sizes. Without such a file the scene shows what the review
/// has.
fn compare_scene(s: &mut AppState, mode: compare_ui::CompareMode, sizes_differ: bool) {
    s.palette_open = false;
    s.composer_open = false;
    s.publish_open = false;
    s.theme_picker_open = false;
    s.about_open = false;
    s.peek_snippet = None;
    s.def_picker = None;
    s.inspector_open = false;
    let is_picture =
        |p: &str| glintdiff_core::preview::classify(p, None).is_some_and(|k| k.is_picture());
    let mut candidates: Vec<(u64, String)> = s
        .entries
        .iter()
        .filter(|e| is_picture(&e.stat.path))
        .map(|e| (e.stat.new_size, e.stat.path.clone()))
        .collect();
    // Largest first, and by path among equals, so the scene is the same on every run.
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_, path) in candidates {
        s.select_file(&path);
        if !s.preview.active {
            s.toggle_preview();
        }
        let sizes = s.focused.as_ref().map(|f| {
            let size = |side: &Option<glintdiff_core::preview::BlobPreview>| {
                side.as_ref()
                    .and_then(|p| p.image)
                    .map(|i| (i.width, i.height))
            };
            (size(&f.preview.old), size(&f.preview.new))
        });
        let differ = sizes.is_some_and(|(old, new)| old.is_some() && new.is_some() && old != new);
        if s.comparison_showing() && (!sizes_differ || differ) {
            break;
        }
    }
    s.set_compare_mode(mode);
    s.preview.wait_for_images();
}

/// Opens a changed binary file that has comments: one with stored comments when there is
/// one, else the first, with canned comments so the cards can be inspected without writing
/// any. `preview` picks an image and leaves its preview showing; without it the pane shows
/// the placeholder.
fn commented_binary_scene(s: &mut AppState, preview: bool) {
    s.clock = glintdiff_core::comment_time::sample_clock();
    s.palette_open = false;
    s.composer_open = false;
    s.publish_open = false;
    s.theme_picker_open = false;
    s.about_open = false;
    s.peek_snippet = None;
    s.def_picker = None;
    s.inspector_open = false;
    // The picture is shown as it opens, whatever a scene before this one compared it in.
    s.set_compare_mode(compare_ui::CompareMode::TwoUp);
    let is_picture =
        |p: &str| glintdiff_core::preview::classify(p, None).is_some_and(|k| k.is_picture());
    // Files with stored comments come first.
    let mut candidates: Vec<(bool, String)> = s
        .entries
        .iter()
        .filter(|e| e.stat.is_binary && (!preview || is_picture(&e.stat.path)))
        .map(|e| {
            let commented = e.open_comments + e.addressed_comments > 0;
            (!commented, e.stat.path.clone())
        })
        .collect();
    candidates.sort();
    let mut shown = None;
    for (_, path) in candidates {
        s.select_file(&path);
        if !preview {
            s.preview.active = false;
        } else if !s.preview.active {
            s.toggle_preview();
        }
        // An image that cannot be drawn has no preview: the next one may have.
        if s.preview.active == preview {
            shown = Some(path);
            break;
        }
    }
    let Some(path) = shown else {
        return;
    };
    if preview {
        s.preview.wait_for_images();
    }
    if let Some(focused) = &mut s.focused
        && focused.stat.path == path
        && focused.comments.is_empty()
    {
        focused.comments = glintdiff_core::store::sample_file_comments(&path);
        s.main_rows_changed();
    }
}

/// The About dialog with its opening motion over: the frame both apps draw on a still render.
pub const ABOUT_SCENE: &str = "about";

/// The About dialog on its Credits tab.
pub const ABOUT_CREDITS_SCENE: &str = "about-credits";

/// The About dialog on its Diagnostics tab.
pub const ABOUT_DIAGNOSTICS_SCENE: &str = "about-diagnostics";

/// The quit-confirmation modal listing unsaved drafts and an active assistant task.
pub const QUIT_CONFIRM_SCENE: &str = "quit-confirm";
/// The quit-confirmation modal for `QuitReason::Update` ("Discard and restart").
pub const QUIT_CONFIRM_UPDATE_SCENE: &str = "quit-confirm-update";

/// Opens the quit-confirmation modal with realistic unsaved drafts and an active assistant task
/// for deterministic headless scenes.
fn quit_confirm_scene(s: &mut AppState, reason: rune::QuitReason) {
    s.switch_workspace_view(WorkspaceView::Review, None);
    s.diff_layout = DiffLayoutMode::SideBySide;
    s.inspector_open = false;
    s.palette_open = false;
    s.search_open = false;
    s.composer_open = false;
    s.publish_open = false;
    s.thread_dialog = None;
    s.open_pr = OpenPullRequestUi::default();
    s.code_trust = None;
    s.def_picker = None;
    s.peek_snippet = None;
    s.theme_picker_open = false;
    s.settings.open = false;
    s.about_open = false;
    s.close_crash_report();
    s.repository.confirm = None;
    s.home.open = false;
    s.open_quit_confirm_scene(
        reason,
        vec![
            "The comment you are writing",
            "The question to the assistant you have not sent",
            "The answer the assistant is still writing",
        ],
    );
}

/// Opens the About dialog on `tab`, with the motion at its last frame so a scene is
/// deterministic.
fn about_scene(s: &mut AppState, tab: glintdiff_core::about::AboutTab) {
    s.peek_snippet = None;
    s.def_picker = None;
    s.open_about_modal();
    s.settle_about_motion();
    s.about_tab = tab;
    // A headless render makes no renderer choice; the scene shows what a window started with
    // the default setting would say.
    s.renderer = Some(renderer::RendererChoice::resolve(
        None,
        None,
        glintdiff_core::config::Renderer::Auto,
    ));
}

/// The built-in Markdown sample the Mermaid scenes draw when the repository has no file of
/// its own. The first fence is segment 0, block 0.
fn open_sample_mermaid_preview(s: &mut AppState) {
    const SAMPLE_MERMAID_DOC: &str = "# Review Pipeline\n\n\
A Markdown document with fenced Mermaid diagrams, rendered natively with the active theme.\n\n\
```mermaid\n\
flowchart LR\n\
    A[Working Tree] --> B{Classify}\n\
    B -->|Markdown| C[Preview]\n\
    B -->|Code| D[Diff View]\n\
    C --> E[Mermaid Diagram]\n\
```\n\n\
```mermaid\n\
sequenceDiagram\n\
    participant R as Reviewer\n\
    participant A as App\n\
    participant W as Worker\n\
    R->>A: Open file\n\
    A->>W: Read blob\n\
    W-->>A: Source + preview\n\
    A-->>R: Render diagram\n\
```\n\n\
```mermaid\n\
kanban\n\
    Todo\n\
        Draft review notes\n\
```\n";
    let bytes = SAMPLE_MERMAID_DOC.as_bytes().to_vec();
    let preview = glintdiff_core::preview::inspect_blob(
        "docs/pipeline.md",
        Some(&bytes),
        bytes.len() as u64,
        false,
    );
    s.main_view_mode = MainViewMode::Source;
    s.selected_path = Some("docs/pipeline.md".to_string());
    s.source_view = Some(glintdiff_core::SourceFileView {
        change: None,
        path: "docs/pipeline.md".to_string(),
        blob: glintdiff_core::git::SourceFileBlob {
            from_disk: true,
            path: "docs/pipeline.md".to_string(),
            bytes: Some(bytes),
            text: SAMPLE_MERMAID_DOC.to_string(),
            is_binary: false,
            truncated: false,
            size: SAMPLE_MERMAID_DOC.len() as u64,
        }
        .into(),
        symbols: Vec::new(),
        comments: Vec::new(),
        preview,
    });
    s.main_file_changed();
    s.sync_preview_after_load(false);
    if !s.preview.active {
        s.toggle_preview();
    }
}

/// The scene of the strip with several items.
pub const OPEN_ITEMS_SCENE: &str = "open-items";
/// The scene of the switcher over what is open, the worktrees and the branches.
pub const SWITCHER_SCENE: &str = "switcher";

/// Named headless `--scene` presets for `--snap` visual regression verification.
pub const SCENES: &[SceneDef] = &[
    ("diff", |s| {
        s.diff_layout = DiffLayoutMode::SideBySide;
        s.inspector_open = false;
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
    }),
    ("unified", |s| {
        s.diff_layout = DiffLayoutMode::Unified;
        s.inspector_open = false;
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
    }),
    ("inspector", |s| {
        s.diff_layout = DiffLayoutMode::SideBySide;
        s.inspector_open = true;
        s.inspector_tab = InspectorTab::AstSymbols;
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
    }),
    ("symbols", |s| symbols_scene(s, SymbolsScene::Outline)),
    ("symbols-filter", |s| {
        symbols_scene(s, SymbolsScene::Filtered)
    }),
    ("symbols-empty", |s| symbols_scene(s, SymbolsScene::NoMatch)),
    ("comments", |s| {
        s.inspector_open = true;
        s.inspector_tab = InspectorTab::Comments;
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
    }),
    ("comments-cursor", |s| {
        s.clock = glintdiff_core::comment_time::sample_clock();
        // Canned comments anchored in each way a card can say, one of them on a file that is
        // not among the changes, with the side panel's keyboard and the cursor on the second.
        if let Some(focused) = &s.focused {
            let line = first_changed_line_cursor(focused).map_or(1, |(_, line, _)| line);
            let comments = glintdiff_core::store::sample_located_comments(&focused.stat.path, line);
            s.all_comments.splice(0..0, comments);
            s.refresh_comment_bodies();
        }
        s.comment_cursor = s.all_comments.get(1).map(|c| CommentKey::Local(c.id));
        s.inspector_open = true;
        s.inspector_tab = InspectorTab::Comments;
        s.focus = FocusPane::Inspector;
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
    }),
    ("hunk-comment", |s| {
        hunk_comment_scene(s, DiffLayoutMode::SideBySide)
    }),
    ("hunk-comment-unified", |s| {
        hunk_comment_scene(s, DiffLayoutMode::Unified)
    }),
    ("palette", |s| {
        s.peek_snippet = None;
        s.def_picker = None;
        s.open_palette();
    }),
    ("palette-definition", |s| {
        // The palette with the code navigation commands filtered to, the caret after the
        // typed query and the first of the two commands picked.
        s.peek_snippet = None;
        s.def_picker = None;
        s.open_palette();
        s.palette_query = rune::TextEdit::new("definition");
        s.palette_index = 0;
    }),
    ("composer", |s| {
        s.peek_snippet = None;
        s.def_picker = None;
        s.open_composer(None, None);
        s.composer_label.select("question");
        s.composer_body.text = "Why saturate instead of returning an error?".to_string();
    }),
    ("pr", |s| {
        s.show_inspector_tab(InspectorTab::PrAndIssues);
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
    }),
    ("issues", |s| {
        // A canned pull request and issue references, so the links can be inspected without
        // a synced repository.
        s.set_external(glintdiff_core::providers::sample_review_context());
        show_pr_tab(s);
    }),
    ("link-card-pr", |s| {
        link_card_scene(s, SampleCard::PullRequest)
    }),
    ("link-card-issue", |s| link_card_scene(s, SampleCard::Issue)),
    ("link-card-loading", |s| {
        link_card_scene(s, SampleCard::Loading)
    }),
    ("link-card-offline", |s| {
        link_card_scene(s, SampleCard::Offline)
    }),
    ("pr-description", |s| {
        // A canned pull request whose description is Markdown.
        s.set_external(glintdiff_core::providers::sample_description_context());
        show_pr_tab(s);
    }),
    ("pr-alerts", |s| {
        // A canned pull request whose description holds one alert of each kind, and a quote
        // that is not one.
        s.set_external(glintdiff_core::providers::sample_alerts_context());
        show_pr_tab(s);
    }),
    ("pr-threads", |s| {
        // A canned pull request with review threads whose bodies are Markdown.
        s.set_external(glintdiff_core::providers::sample_threads_context());
        show_pr_tab(s);
    }),
    ("github-threads", |s| {
        // The canned discussion with its threads moved onto the file in the pane: one open
        // under its line, one resolved on the file as a whole, one outdated that has no line
        // here any more. The last two start folded.
        s.diff_layout = DiffLayoutMode::SideBySide;
        let context = github_scene_context(s);
        s.clock = discussion_clock(&context);
        s.set_external(context);
        s.inspector_open = false;
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
    }),
    ("comments-github", |s| {
        // The Comments tab of the same review: the filter chips, the reviewer's comments and
        // the threads from GitHub, with the side panel's keyboard and the cursor on a thread.
        let context = github_scene_context(s);
        s.clock = discussion_clock(&context);
        s.set_external(context);
        s.comment_cursor = Some(CommentKey::GitHub("t1".to_string()));
        s.inspector_open = true;
        s.inspector_tab = InspectorTab::Comments;
        s.focus = FocusPane::Inspector;
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
    }),
    ("thread-resolve-confirm", |s| {
        // The confirmation `R` opens on the thread under the Comments tab's cursor.
        let context = github_scene_context(s);
        s.clock = discussion_clock(&context);
        s.set_external(context);
        s.comment_cursor = Some(CommentKey::GitHub("t1".to_string()));
        s.inspector_open = true;
        s.inspector_tab = InspectorTab::Comments;
        s.focus = FocusPane::Inspector;
        let resolved = s.pr_thread("t1").is_some_and(|t| t.is_resolved);
        s.ask_thread_action(
            "t1",
            if resolved {
                glintdiff_core::thread_actions::ThreadAction::Reopen
            } else {
                glintdiff_core::thread_actions::ThreadAction::Resolve
            },
        );
    }),
    ("thread-reply", |s| {
        // The reply dialog `c` opens on the same thread, with a reply written.
        let context = github_scene_context(s);
        s.clock = discussion_clock(&context);
        s.set_external(context);
        s.comment_cursor = Some(CommentKey::GitHub("t1".to_string()));
        s.inspector_open = true;
        s.inspector_tab = InspectorTab::Comments;
        s.focus = FocusPane::Inspector;
        s.open_thread_reply("t1");
        s.thread_reply
            .insert("Fixed in the next commit: the token now expires after 15 minutes.");
        s.pending_focus = None;
    }),
    ("comment-published", |s| {
        // A comment published to GitHub, whose copy a sync read into a thread there: its card
        // in the Comments tab links to it and replies in that thread.
        published_comment_scene(s);
    }),
    ("pr-discussion", |s| {
        // A canned pull request with review summaries, a conversation comment and threads, of
        // which GitHub sent only the first page.
        let mut context = glintdiff_core::providers::sample_discussion_context();
        if let Some(pr) = &mut context.pull_request {
            pr.discussion.cut.threads = true;
        }
        s.clock = discussion_clock(&context);
        s.set_external(context);
        show_pr_tab(s);
    }),
    ("comments-markdown", |s| {
        s.clock = glintdiff_core::comment_time::sample_clock();
        // Canned comments whose bodies are Markdown, on the file in the pane: as a card at
        // the top of its diff and in the Comments tab.
        if let Some(focused) = &mut s.focused {
            let comments = glintdiff_core::store::sample_markdown_comments(&focused.stat.path);
            focused.comments.splice(0..0, comments.iter().cloned());
            s.all_comments.splice(0..0, comments);
            s.main_rows_changed();
        }
        s.inspector_open = true;
        s.inspector_tab = InspectorTab::Comments;
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
    }),
    ("pr-description-plain", |s| {
        // What a description too large to format falls back to.
        let mut context = glintdiff_core::providers::sample_description_context();
        if let Some(pr) = &mut context.pull_request {
            let filler = "A line of a description that is far too long to format.\n";
            let lines = glintdiff_core::description::MAX_DESCRIPTION_BYTES / filler.len();
            pr.body.push_str(&filler.repeat(lines + 1));
        }
        s.set_external(context);
        show_pr_tab(s);
    }),
    ("publish", |s| {
        s.show_inspector_tab(InspectorTab::PrAndIssues);
        s.palette_open = false;
        s.composer_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
        if s.external.pull_request.is_some() {
            s.open_publish_modal();
        }
    }),
    ("publish-blocking", |s| {
        s.clock = glintdiff_core::comment_time::sample_clock();
        // The dialog as it opens on a review with a blocking comment (`blocker`) among the
        // open ones it sends.
        s.show_inspector_tab(InspectorTab::PrAndIssues);
        s.palette_open = false;
        s.composer_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
        s.set_external(glintdiff_core::providers::sample_review_context());
        if let Some(path) = s.focused.as_ref().map(|f| f.stat.path.clone()) {
            let comments = glintdiff_core::store::sample_located_comments(&path, 1);
            s.all_comments.splice(0..0, comments);
        }
        s.open_publish_modal();
    }),
    ("comment-edited", |s| comment_edit_scene(s, false)),
    ("comment-edit", |s| comment_edit_scene(s, true)),
    ("comment-collapsed", |s| {
        // An open card, an addressed one folded as its state has it, and a resolved one
        // folded with a reply that came after it was resolved.
        s.clock = glintdiff_core::comment_time::sample_clock();
        if let Some(focused) = &mut s.focused {
            let comments = glintdiff_core::store::sample_folded_comments(&focused.stat.path);
            focused.comments.splice(0..0, comments.iter().cloned());
            s.all_comments.splice(0..0, comments);
            s.main_rows_changed();
            s.refresh_comment_bodies();
        }
        s.inspector_open = false;
        s.focus = FocusPane::Diff;
        s.palette_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
    }),
    ("composer-labels", |s| {
        // Two labels from the settings after the system labels, and one of them, which
        // blocks, picked by its prefix.
        use glintdiff_core::comment_labels::{CustomLabel, LabelIcon};
        s.peek_snippet = None;
        s.def_picker = None;
        s.comment_labels = LabelSet::with_custom([
            CustomLabel {
                name: "praise".to_string(),
                icon: LabelIcon::Star,
                blocking: false,
            },
            CustomLabel {
                name: "security".to_string(),
                icon: LabelIcon::Flag,
                blocking: true,
            },
        ]);
        s.open_composer(None, None);
        s.composer_label.select("security");
        s.composer_body.text = "The token is logged before it is checked.".to_string();
    }),
    ("peek", |s| {
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.def_picker = None;
        s.trigger_code_nav_at_cursor(true, None);
        if s.peek_snippet.is_none()
            && let Some(focused) = s.focused.clone()
            && let Some(sym) = focused.changed_symbols.first()
        {
            let target = DefinitionMatch {
                path: focused.stat.path.clone(),
                line: sym.new_line.or(sym.old_line).unwrap_or(1),
                end_line: sym.new_line.or(sym.old_line).unwrap_or(1),
                name: sym.name.clone(),
                kind: sym.kind,
                container: None,
                signature: sym.signature.clone(),
                doc_comment: None,
                origin: glintdiff_core::nav::MatchOrigin::SameFile,
                is_changed_file: true,
                side: DiffSide::New,
                score: 800,
            };
            s.open_peek_snippet(&target);
        }
    }),
    ("themes", |s| {
        s.peek_snippet = None;
        s.def_picker = None;
        s.open_theme_picker(true);
    }),
    ("fonts", |s| {
        s.open_settings();
        s.settings.section = settings::SettingsSection::Appearance;
        // Snapshots show the curated suggestions rather than this machine's fonts.
        s.fonts_ui.catalog = settings::fonts::FontCatalog::Ready(Default::default());
        s.pending_scroll_key = Some("settings-font-code-preview".to_string());
    }),
    ("settings-animations", |s| {
        s.open_settings();
        s.settings.section = settings::SettingsSection::Appearance;
        s.fonts_ui.catalog = settings::fonts::FontCatalog::Ready(Default::default());
        s.pending_scroll_key = Some("settings-anim-landing".to_string());
    }),
    ("settings-changes", |s| {
        // Saved customisations (Modified) plus edits made in the dialog (Unsaved).
        s.app_config.ui.fonts.code.family = "JetBrains Mono".to_string();
        s.app_config.ui.fonts.interface.size = 13.5;
        s.app_config.diff.side_by_side_min_cols = 140;
        s.open_settings();
        s.settings.section = settings::SettingsSection::Appearance;
        s.fonts_ui.catalog = settings::fonts::FontCatalog::Ready(Default::default());
        let code = glintdiff_core::font_settings::FontRole::Code;
        s.step_font_setting(
            code,
            glintdiff_core::font_settings::FontField::Size,
            4,
            true,
        );
        s.step_font_setting(
            code,
            glintdiff_core::font_settings::FontField::LineHeight,
            1,
            true,
        );
        s.pending_scroll_key = Some("settings-font-code-preview".to_string());
    }),
    // Settings → Assistant, down at the Code Mode switch and the trusted worktrees. The list
    // is set here, so no trust file is read.
    ("settings-code-mode", |s| {
        allow_code_mode(s);
        s.open_assistant_settings();
        s.trusted
            .set_for_scene(glintdiff_core::trusted_worktrees::TrustedList::sample());
        s.pending_scroll_key = Some(settings::trusted::stop_key(2));
    }),
    // The same with an assistant that has no Code Mode, and no worktree trusted.
    ("settings-code-mode-refused", |s| {
        allow_code_mode(s);
        s.app_config.assistant.backend = AssistantBackend::ClaudeCode;
        s.app_config.assistant.allow_code_mode = false;
        s.open_assistant_settings();
        s.trusted
            .set_for_scene(glintdiff_core::trusted_worktrees::TrustedList::none());
        s.pending_scroll_key = Some(settings::trusted::TRUSTED_EMPTY_KEY.to_string());
    }),
    ("settings-patterns", |s| {
        // Settings → Issue Tracker Patterns. The rows are set here instead of being read
        // from the repository, so the scene shows the same patterns anywhere and never
        // writes to the review database.
        use glintdiff_core::autolink_settings::{PatternForm, PatternNotice};
        use glintdiff_core::autolinks::Autolink;
        let pattern = |prefix: &str, template: &str, alphanumeric| Autolink {
            key_prefix: prefix.to_string(),
            url_template: template.to_string(),
            is_alphanumeric: alphanumeric,
        };
        s.open_settings();
        s.settings.section = settings::SettingsSection::Patterns;
        s.patterns_ui.form = PatternForm::new(vec![
            pattern("PROJ-", "https://jira.example.com/browse/PROJ-<num>", false),
            pattern("DOC-", "ftp://docs.example.com/<num>", true),
            pattern("TICKET-", "https://tickets.example.com/t/<num>", true),
        ]);
        s.patterns_ui.form.notice = Some(PatternNotice {
            text: "Imported 2 patterns from acme/widgets on GitHub: 1 added, 1 updated, \
                   0 unchanged."
                .to_string(),
            is_error: false,
        });
    }),
    ("settings-comment-labels", |s| {
        // Settings → Comment Labels: praise is saved, security is added in the dialog (flag,
        // blocking), so the list is an unsaved change, and an edit of praise is open.
        use glintdiff_core::comment_label_settings::{LabelDraft, LabelRowId};
        use glintdiff_core::comment_labels::{CustomLabel, LabelIcon};
        s.app_config.comments.labels = LabelSet::with_custom([CustomLabel {
            name: "praise".to_string(),
            icon: LabelIcon::Star,
            blocking: false,
        }])
        .to_config();
        s.comment_labels = s.app_config.comments.labels();
        s.open_settings();
        s.settings.section = settings::SettingsSection::Comments;
        s.settings.labels.draft = LabelDraft {
            name: "security".to_string(),
            icon: LabelIcon::Flag,
            blocking: true,
            editing: None,
        };
        s.settings.label_name = TextEdit::new("security");
        s.submit_comment_label();
        s.edit_comment_label(LabelRowId::Entry(0));
    }),
    ("settings-queue-views", |s| {
        // Settings → Review Queue: the built-in views are kept with Security added in
        // the dialog, so the list is an unsaved change, and a new view's query has a term the
        // queue cannot read, marked.
        s.app_config.review_queue = Default::default();
        s.open_settings();
        s.settings.section = settings::SettingsSection::QueueViews;
        s.settings.view_name = TextEdit::new("Security");
        s.settings.view_query = TextEdit::new("review-requested:@me label:security");
        s.submit_queue_view();
        s.settings.view_name = TextEdit::new("Milestone");
        s.settings.view_query = TextEdit::new("org:acme milestone:q4 label:security");
        s.queue_view_draft_changed();
        s.pending_scroll_key = Some("settings-view-actions".to_string());
    }),
    ("settings-home-view", |s| {
        // Settings → Review Queue with another view for Home to open on, unsaved.
        s.app_config.review_queue = Default::default();
        s.open_settings();
        s.settings.section = settings::SettingsSection::QueueViews;
        s.step_home_view(true);
        s.step_home_view(true);
    }),
    (ABOUT_SCENE, |s| {
        about_scene(s, glintdiff_core::about::AboutTab::About)
    }),
    ("about-update", |s| {
        s.updates.status = glintdiff_core::updates::sample::available_status(
            glintdiff_core::updates::UpdateProduct::Gui,
        );
        about_scene(s, glintdiff_core::about::AboutTab::About);
    }),
    ("about-no-stable-release", |s| {
        s.updates.status = glintdiff_core::updates::sample::no_stable_release_status();
        about_scene(s, glintdiff_core::about::AboutTab::About);
    }),
    ("about-update-ready", |s| {
        s.updates.status = glintdiff_core::updates::sample::ready_to_restart_status();
        about_scene(s, glintdiff_core::about::AboutTab::About);
    }),
    (ABOUT_CREDITS_SCENE, |s| {
        about_scene(s, glintdiff_core::about::AboutTab::Credits)
    }),
    (ABOUT_DIAGNOSTICS_SCENE, |s| {
        about_scene(s, glintdiff_core::about::AboutTab::Diagnostics)
    }),
    ("settings-updates", |s| {
        s.updates.status = glintdiff_core::updates::sample::available_status(
            glintdiff_core::updates::UpdateProduct::Gui,
        );
        s.open_settings();
        s.fonts_ui.catalog = settings::fonts::FontCatalog::Ready(Default::default());
        s.pending_scroll_key = Some("settings-updates-now".to_string());
    }),
    ("settings", |s| {
        s.open_settings();
        s.fonts_ui.catalog = settings::fonts::FontCatalog::Ready(Default::default());
    }),
    ("settings-renderer", |s| {
        // Settings → Appearance at the Renderer row: CPU picked and not yet saved, in a run
        // started with `--renderer gpu`, which comes before the setting.
        s.open_settings();
        s.settings.section = settings::SettingsSection::Appearance;
        s.fonts_ui.catalog = settings::fonts::FontCatalog::Ready(Default::default());
        s.renderer = Some(renderer::RendererChoice::resolve(
            None,
            Some(glintdiff_core::config::Renderer::Gpu),
            glintdiff_core::config::Renderer::Auto,
        ));
        s.settings.draft.ui.renderer = glintdiff_core::config::Renderer::Cpu.key().to_string();
        s.pending_scroll_key = Some("settings-renderer".to_string());
    }),
    // Nothing set up: what the assistant can do and the way to its settings.
    ("assistant-off", |s| {
        s.assistant_input = TextEdit::default();
        assistant_scene(s, AssistantBackend::Off);
    }),
    ("assistant", |s| {
        // A canned exchange so the tab can be inspected without calling a model.
        use glintdiff_core::assistant::AssistantEvent;
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
        s.inspector_open = true;
        s.inspector_tab = InspectorTab::Assistant;
        s.app_config.assistant.backend = AssistantBackend::ClaudeCode;
        if s.assistant.entries.is_empty() {
            let path = s.selected_path.clone().unwrap_or_default();
            s.assistant.begin_turn("Is this change safe?");
            for event in [
                AssistantEvent::ToolCallStarted {
                    id: "t1".into(),
                    name: "get_file_diff".into(),
                    summary: format!("get_file_diff {path}"),
                },
                AssistantEvent::ToolCallFinished {
                    id: "t1".into(),
                    is_error: false,
                },
                AssistantEvent::TextDelta(format!(
                    "The change looks correct. One edge case is worth a second look at {path}:2."
                )),
            ] {
                s.assistant.apply(&event);
            }
            s.assistant.finish(None);
        }
    }),
    // It works on an answer: a step that runs, and Stop in the question box.
    ("assistant-answering", |s| {
        let path = assistant_scene(s, AssistantBackend::ClaudeCode);
        s.assistant
            .begin_turn_about("Is this change safe?", scene_subject(&path));
        for event in scene_steps(&path, false) {
            s.assistant.apply(&event);
        }
    }),
    ("assistant-stopped", |s| {
        let path = assistant_scene(s, AssistantBackend::ClaudeCode);
        s.assistant
            .begin_turn_about("Is this change safe?", scene_subject(&path));
        for event in scene_steps(&path, true) {
            s.assistant.apply(&event);
        }
        s.assistant
            .apply(&glintdiff_core::assistant::AssistantEvent::TextDelta(
                "The bound is checked before".to_string(),
            ));
        s.assistant
            .finish(Some(&glintdiff_core::assistant::AssistantError::Cancelled));
    }),
    ("assistant-failed", |s| {
        let path = assistant_scene(s, AssistantBackend::ClaudeCode);
        s.assistant
            .begin_turn_about("Is this change safe?", scene_subject(&path));
        s.assistant
            .finish(Some(&glintdiff_core::assistant::AssistantError::Agent(
                "Claude Code is not signed in. Run `claude` once in a terminal and sign in."
                    .to_string(),
            )));
    }),
    // A comment it suggests, under its line and in the panel, with the steps before it open.
    ("assistant-suggestion", |s| {
        let path = assistant_scene(s, AssistantBackend::ClaudeCode);
        s.assistant
            .begin_turn_about("What should I ask about?", scene_subject(&path));
        for event in scene_steps(&path, true) {
            s.assistant.apply(&event);
        }
        let line = s
            .focused
            .as_ref()
            .and_then(|f| f.diff.hunks.first())
            .map_or(1, |hunk| hunk.new_start + 1);
        s.assistant
            .apply(&glintdiff_core::assistant::AssistantEvent::TextDelta(
                format!("The limit at `{path}:{line}` is the one open question.\n"),
            ));
        s.assistant.finish(None);
        s.assistant_panel.open_steps(1);
        s.set_suggestions(vec![glintdiff_core::store::sample_suggestion(&path, line)]);
    }),
    ("assistant-answer", |s| {
        // An answer with one of each kind of Markdown a model writes.
        use glintdiff_core::assistant::{AssistantEvent, answer};
        s.inspector_open = true;
        s.inspector_tab = InspectorTab::Assistant;
        s.assistant.clear();
        let path = s.selected_path.clone().unwrap_or_default();
        s.assistant.begin_turn("Is this change safe?");
        s.assistant
            .apply(&AssistantEvent::TextDelta(answer::sample(&path)));
        s.assistant.finish(None);
    }),
    ("assistant-settings", |s| {
        use glintdiff_core::assistant_setup::{self, AssistantField};
        s.open_settings();
        s.settings.section = settings::SettingsSection::Assistant;
        // Show a backend with the full set of rows, including the API key reference.
        assistant_setup::set_choice_index(
            &mut s.settings.draft.assistant,
            AssistantField::Backend,
            2,
        );
        s.settings.sync_text_edits_from_draft();
        s.revalidate_settings();
    }),
    ("assistant-acp", |s| {
        use glintdiff_core::assistant_setup::{self, AssistantField};
        s.open_settings();
        s.settings.section = settings::SettingsSection::Assistant;
        let draft = &mut s.settings.draft.assistant;
        assistant_setup::set_choice_index(draft, AssistantField::Backend, 4);
        assistant_setup::set_choice_index(draft, AssistantField::AcpAgent, 1);
        s.settings.sync_text_edits_from_draft();
        s.revalidate_settings();
    }),
    ("providers", |s| {
        s.open_settings();
        s.settings.section = settings::SettingsSection::Providers;
        let kind = glintdiff_core::provider_setup::ProviderKind::Atlassian;
        s.settings.set_provider_method(kind, 1);
        if let Some(edit) = s
            .settings
            .provider_edits
            .get_mut(&(kind, glintdiff_core::provider_setup::SetupField::McpServer))
        {
            edit.text = "https://mcp.atlassian.com/v1/mcp".to_string();
        }
        s.settings.sync_draft_from_text_edits();
    }),
    (REVIEW_QUEUE_NEXT_SCENE, |s| {
        // The status line a publish leaves while the review on screen is the pull request
        // last opened from the queue (`AppState::next_in_queue_view`): the scenes review a
        // branch, not a fetched pull request, so the line is written as that answer writes it.
        s.clock = glintdiff_core::review_queue::sample::sample_clock();
        s.review_queue_scene(true, |queue| {
            *queue = glintdiff_core::review_queue::sample::sample_queue(
                glintdiff_core::review_queue::sample::SampleQueue::LocalFirst,
            );
        });
        s.status_message = Some(format!(
            "Published PR review: 2 comments · {}",
            glintdiff_core::review_queue::text::published_next_hint("Needs review")
        ));
    }),
    (HOME_SCENE, home_rows_scene),
    (HOME_LOADING_SCENE, |s| {
        home_scene(s, review_queue_ui::QueueScene::Rows, 0, true)
    }),
    (HOME_FOLDED_SCENE, |s| {
        home_rows_scene(s);
        s.toggle_home_places();
    }),
    (HOME_NARROW_SCENE, |s| {
        home_rows_scene(s);
    }),
    (HOME_NARROW_DETAIL_SCENE, |s| {
        home_rows_scene(s);
        // Before the first frame, which is the one that is drawn.
        s.home.set_width(700.0);
        s.show_home_detail();
    }),
    (HOME_UNCLONED_SCENE, |s| {
        home_rows_scene(s);
        if let Some(at) = s
            .queue
            .rows()
            .iter()
            .position(|shown| shown.row.item.key.label() == "acme/infra #77")
        {
            s.select_home_row(at);
        }
    }),
    (HOME_REFRESHING_SCENE, |s| {
        home_scene(s, review_queue_ui::QueueScene::Enriching, 0, false);
    }),
    (HOME_EMPTY_SCENE, |s| {
        home_scene(s, review_queue_ui::QueueScene::Empty, 0, false);
    }),
    (HOME_RATE_LIMITED_SCENE, |s| {
        home_scene(s, review_queue_ui::QueueScene::RateLimited, 0, false);
    }),
    (HOME_SIGNED_OUT_SCENE, |s| {
        home_scene(s, review_queue_ui::QueueScene::SignedOut, 0, false);
    }),
    (HOME_OFFLINE_SCENE, |s| {
        home_scene(s, review_queue_ui::QueueScene::Offline, 0, false);
    }),
    (HOME_LOCAL_SCENE, |s| {
        home_scene(s, review_queue_ui::QueueScene::LocalFirst, 0, false);
    }),
    (HOME_SNOOZE_SCENE, |s| {
        home_scene(s, review_queue_ui::QueueScene::LocalFirst, 0, false);
        if let Some(key) = s.home_anchor() {
            s.ask_snooze_review_queue_row(&key);
        }
    }),
    (HOME_SNOOZED_SCENE, |s| {
        home_scene(s, review_queue_ui::QueueScene::LocalFirst, 0, false);
        let snoozed = s
            .queue
            .views()
            .iter()
            .position(|(_, query)| query.shows_snoozed());
        if let Some(at) = snoozed {
            s.select_review_queue_view(at);
        }
    }),
    (HOME_SAVE_VIEW_SCENE, |s| {
        home_rows_scene(s);
        s.set_review_queue_filter("ci:passing");
        s.begin_save_queue_view();
        s.queue.save_view_name = TextEdit::new("Passing CI");
        s.save_view_name_changed();
    }),
    (HOME_REPOSITORIES_SCENE, |s| {
        home_rows_scene(s);
        s.show_home_place(home_ui::HomePlace::Repositories);
    }),
    (HOME_QUEUE_OFF_SCENE, |s| {
        home_rows_scene(s);
        s.review_queue_scene(false, |_| {});
    }),
    (CRASH_NOTICE_SCENE, |s| s.crash_scene(false)),
    (CRASH_REPORT_SCENE, |s| s.crash_scene(true)),
    // What a start from Finder or an application menu shows. It closes the review, so no other
    // scene can follow it in the same run.
    (NO_REPOSITORY_SCENE, |s| s.no_repository_scene()),
    ("worktrees", |s| {
        // The main and linked worktrees as a repository with four linked ones lists them:
        // one current, one locked, one gone.
        s.worktrees = glintdiff_core::refs::sample_worktrees();
        s.worktrees_loading = false;
        s.open_switcher();
        // The listing the switcher asked for would replace the sample.
        s.worktrees_seq += 1;
        s.worktrees = glintdiff_core::refs::sample_worktrees();
        s.switcher.picked = Some(switcher_ui::SwitcherRow::Worktree(s.worktrees[1].key()));
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
    }),
    ("tree", |s| {
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.set_nav_scope(NavScope::AllFiles);
    }),
    ("source", |s| {
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.set_nav_scope(NavScope::AllFiles);
        s.inspector_open = true;
        s.inspector_tab = InspectorTab::AstSymbols;
        let target = s
            .repo_files
            .iter()
            .find(|p| p.ends_with(".rs") && !s.entries.iter().any(|e| &e.stat.path == *p))
            .or_else(|| s.repo_files.first())
            .cloned();
        if let Some(p) = target {
            s.open_repo_file(&p, true);
        }
    }),
    ("syntax-cap", |s| {
        // A source file with a known language shown plain because it exceeds the 8 MiB
        // syntax highlighting limit, with its status sentence in the pane and status bar.
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.set_nav_scope(NavScope::AllFiles);
        s.inspector_open = false;
        let target = s
            .repo_files
            .iter()
            .find(|p| p.ends_with(".rs"))
            .or_else(|| s.repo_files.first())
            .cloned();
        if let Some(p) = target {
            s.open_repo_file(&p, true);
        }
        s.clear_syntax();
        s.syntax.cap_notice = Some(syntax::CAP_FALLBACK_SENTENCE.to_string());
        s.status_message = Some(syntax::CAP_FALLBACK_SENTENCE.to_string());
    }),
    ("comment-refused", |s| {
        // A file the review does not change, read in its Source view: a new comment is
        // refused and the status bar says why.
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.set_nav_scope(NavScope::AllFiles);
        let target = s
            .repo_files
            .iter()
            .find(|p| !s.entries.iter().any(|e| &e.stat.path == *p))
            .cloned();
        if let Some(p) = target {
            s.open_repo_file(&p, true);
        }
        s.open_composer(None, None);
    }),
    ("preview-markdown", |s| {
        // The repository's README (or its first Markdown file), rendered.
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.inspector_open = false;
        s.set_nav_scope(NavScope::AllFiles);
        let is_markdown =
            |p: &&String| glintdiff_core::preview::classify(p, None) == Some(PreviewKind::Markdown);
        let target = s
            .repo_files
            .iter()
            .find(|p| p.eq_ignore_ascii_case("README.md"))
            .or_else(|| s.repo_files.iter().find(is_markdown))
            .cloned();
        if let Some(p) = target {
            s.open_repo_file(&p, true);
            if !s.preview.active {
                s.toggle_preview();
            }
            s.preview.wait_for_images();
        }
    }),
    ("preview-failed", |s| {
        // What the pane says when drawing the preview of a file panicked. The panic is a real
        // one, so its message is on stderr.
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.inspector_open = false;
        s.set_nav_scope(NavScope::AllFiles);
        let target = s
            .repo_files
            .iter()
            .find(|p| glintdiff_core::preview::classify(p, None) == Some(PreviewKind::Markdown))
            .cloned();
        if let Some(p) = target {
            s.open_repo_file(&p, true);
            if !s.preview.active {
                s.toggle_preview();
            }
            s.preview.panics_when_drawn = true;
        }
    }),
    ("preview-front-matter", |s| {
        // A Markdown file that opens with front matter, rendered: one named for it
        // (`front-matter.md` in a scratch repository), else an agent skill.
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.inspector_open = false;
        s.set_nav_scope(NavScope::AllFiles);
        let is_markdown =
            |p: &&String| glintdiff_core::preview::classify(p, None) == Some(PreviewKind::Markdown);
        let target = s
            .repo_files
            .iter()
            .filter(is_markdown)
            .find(|p| p.contains("front-matter"))
            .or_else(|| s.repo_files.iter().find(|p| p.ends_with("SKILL.md")))
            .cloned();
        if let Some(p) = target {
            s.open_repo_file(&p, true);
            if !s.preview.active {
                s.toggle_preview();
            }
            s.preview.wait_for_images();
        }
    }),
    ("preview-alerts", |s| {
        // A Markdown file with one alert of each kind, rendered: the one named for them.
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.inspector_open = false;
        s.set_nav_scope(NavScope::AllFiles);
        let is_markdown =
            |p: &&String| glintdiff_core::preview::classify(p, None) == Some(PreviewKind::Markdown);
        let target = s
            .repo_files
            .iter()
            .filter(is_markdown)
            .find(|p| p.contains("alerts"))
            .cloned();
        if let Some(p) = target {
            s.open_repo_file(&p, true);
            if !s.preview.active {
                s.toggle_preview();
            }
            s.preview.wait_for_images();
        }
    }),
    ("preview-mermaid", |s| {
        // A Markdown file with Mermaid diagrams (flowchart, sequence, and an invalid diagram
        // showing source + parser error), rendered. Uses a file named `*mermaid*` in the
        // repository if present, else a built-in sample document.
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.inspector_open = false;
        s.set_nav_scope(NavScope::AllFiles);
        let is_markdown =
            |p: &&String| glintdiff_core::preview::classify(p, None) == Some(PreviewKind::Markdown);
        let target = s
            .repo_files
            .iter()
            .filter(is_markdown)
            .find(|p| p.to_ascii_lowercase().contains("mermaid"))
            .cloned();
        if let Some(p) = target {
            s.open_repo_file(&p, true);
            if !s.preview.active {
                s.toggle_preview();
            }
            s.preview.wait_for_images();
        } else {
            open_sample_mermaid_preview(s);
        }
    }),
    ("preview-mermaid-zoomed", |s| {
        // The sample flowchart zoomed in from its fitted size, still centred.
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.inspector_open = false;
        s.set_nav_scope(NavScope::AllFiles);
        open_sample_mermaid_preview(s);
        s.preview
            .seed_mermaid_zoom(mermaid_ui::DiagramId::Fence(0, 0), 2.5, [0.0, 0.0]);
    }),
    ("preview-mermaid-panned", |s| {
        // The same zoom, panned so a node that sat at the edge of the card is in view.
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.inspector_open = false;
        s.set_nav_scope(NavScope::AllFiles);
        open_sample_mermaid_preview(s);
        s.preview
            .seed_mermaid_zoom(mermaid_ui::DiagramId::Fence(0, 0), 2.5, [160.0, -30.0]);
    }),
    ("preview-mermaid-file", |s| {
        // A standalone `.mmd` diagram file in Preview mode.
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.inspector_open = false;
        s.set_nav_scope(NavScope::AllFiles);
        let is_mermaid =
            |p: &&String| glintdiff_core::preview::classify(p, None) == Some(PreviewKind::Mermaid);
        let target = s.repo_files.iter().find(is_mermaid).cloned();
        if let Some(p) = target {
            s.open_repo_file(&p, true);
            if !s.preview.active {
                s.toggle_preview();
            }
        } else {
            const SAMPLE_MMD: &str = "stateDiagram-v2\n\
    [*] --> Unreviewed\n\
    Unreviewed --> Reviewed : mark\n\
    Reviewed --> Stale : diff changes\n\
    Stale --> Reviewed : re-check\n\
    Reviewed --> [*]\n";
            let bytes = SAMPLE_MMD.as_bytes().to_vec();
            let preview = glintdiff_core::preview::inspect_blob(
                "docs/review-state.mmd",
                Some(&bytes),
                bytes.len() as u64,
                false,
            );
            s.main_view_mode = MainViewMode::Source;
            s.selected_path = Some("docs/review-state.mmd".to_string());
            s.source_view = Some(glintdiff_core::SourceFileView {
                change: None,
                path: "docs/review-state.mmd".to_string(),
                blob: glintdiff_core::git::SourceFileBlob {
                    from_disk: true,
                    path: "docs/review-state.mmd".to_string(),
                    bytes: Some(bytes),
                    text: SAMPLE_MMD.to_string(),
                    is_binary: false,
                    truncated: false,
                    size: SAMPLE_MMD.len() as u64,
                }
                .into(),
                symbols: Vec::new(),
                comments: Vec::new(),
                preview,
            });
            s.main_file_changed();
            s.sync_preview_after_load(false);
            if !s.preview.active {
                s.toggle_preview();
            }
        }
    }),
    ("preview-html", |s| {
        // An inert HTML document rendered in Preview mode using the built-in neutral sample so
        // headings, lists, links, image alt text, quotes, tables and code blocks are all shown.
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.inspector_open = false;
        s.set_nav_scope(NavScope::AllFiles);
        let sample = glintdiff_core::preview_html::SAMPLE_HTML_PREVIEW;
        let bytes = sample.as_bytes().to_vec();
        let preview = glintdiff_core::preview::inspect_blob(
            "docs/release-report.html",
            Some(&bytes),
            bytes.len() as u64,
            false,
        );
        s.main_view_mode = MainViewMode::Source;
        s.selected_path = Some("docs/release-report.html".to_string());
        s.source_view = Some(glintdiff_core::SourceFileView {
            change: None,
            path: "docs/release-report.html".to_string(),
            blob: glintdiff_core::git::SourceFileBlob {
                from_disk: true,
                path: "docs/release-report.html".to_string(),
                bytes: Some(bytes),
                text: sample.to_string(),
                is_binary: false,
                truncated: false,
                size: sample.len() as u64,
            }
            .into(),
            symbols: Vec::new(),
            comments: Vec::new(),
            preview,
        });
        s.main_file_changed();
        s.sync_preview_after_load(false);
        if !s.preview.active {
            s.toggle_preview();
        }
    }),
    ("preview-csv", |s| {
        // A wide CSV dataset rendered as a virtualized table with horizontal scroll in Preview
        // mode.
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.inspector_open = false;
        s.set_nav_scope(NavScope::AllFiles);
        let sample = glintdiff_core::preview_table::SAMPLE_CSV_PREVIEW;
        let bytes = sample.as_bytes().to_vec();
        let preview = glintdiff_core::preview::inspect_blob(
            "data/service-metrics.csv",
            Some(&bytes),
            bytes.len() as u64,
            false,
        );
        s.main_view_mode = MainViewMode::Source;
        s.selected_path = Some("data/service-metrics.csv".to_string());
        s.source_view = Some(glintdiff_core::SourceFileView {
            change: None,
            path: "data/service-metrics.csv".to_string(),
            blob: glintdiff_core::git::SourceFileBlob {
                from_disk: true,
                path: "data/service-metrics.csv".to_string(),
                bytes: Some(bytes),
                text: sample.to_string(),
                is_binary: false,
                truncated: false,
                size: sample.len() as u64,
            }
            .into(),
            symbols: Vec::new(),
            comments: Vec::new(),
            preview,
        });
        s.main_file_changed();
        s.sync_preview_after_load(false);
        if !s.preview.active {
            s.toggle_preview();
        }
    }),
    ("preview-image", |s| {
        // A changed image shows old and new side by side; otherwise the first image file
        // of the repository in the Source view.
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.inspector_open = false;
        s.set_compare_mode(compare_ui::CompareMode::TwoUp);
        let is_picture =
            |p: &str| glintdiff_core::preview::classify(p, None).is_some_and(|k| k.is_picture());
        let changed = s
            .entries
            .iter()
            .map(|e| e.stat.path.clone())
            .find(|p| is_picture(p));
        if let Some(p) = changed {
            s.select_file(&p);
        } else {
            s.set_nav_scope(NavScope::AllFiles);
            if let Some(p) = s.repo_files.iter().find(|p| is_picture(p)).cloned() {
                s.open_repo_file(&p, true);
            }
        }
        s.preview.wait_for_images();
    }),
    ("preview-avif", |s| {
        use glintdiff_core::preview::sample;
        sample_raster_scene(
            s,
            "assets/banner.avif",
            sample::AVIF_OLD.to_vec(),
            sample::AVIF_NEW.to_vec(),
            compare_ui::CompareMode::TwoUp,
        );
    }),
    ("preview-jxl", |s| {
        use glintdiff_core::preview::sample;
        sample_raster_scene(
            s,
            "assets/palette.jxl",
            sample::JXL_RGB_3X2.to_vec(),
            sample::JXL_SPLIT_8X8.to_vec(),
            compare_ui::CompareMode::Difference,
        );
    }),
    ("preview-exr", |s| {
        use glintdiff_core::preview::sample;
        let (old, new) = sample::exr_pair();
        sample_raster_scene(
            s,
            "assets/lighting.exr",
            old,
            new,
            compare_ui::CompareMode::Difference,
        );
    }),
    // A changed image in each comparison mode.
    ("compare-2up", |s| {
        compare_scene(s, compare_ui::CompareMode::TwoUp, false);
    }),
    ("compare-swipe", |s| {
        compare_scene(s, compare_ui::CompareMode::Swipe, false);
    }),
    ("compare-onion", |s| {
        compare_scene(s, compare_ui::CompareMode::OnionSkin, false);
    }),
    ("compare-difference", |s| {
        compare_scene(s, compare_ui::CompareMode::Difference, false);
    }),
    ("compare-sizes", |s| {
        // Two pictures of different pixel sizes, each framed in its colour.
        compare_scene(s, compare_ui::CompareMode::OnionSkin, true);
    }),
    ("binary-comments", |s| {
        // A changed binary file with its comments under the notice.
        commented_binary_scene(s, false);
    }),
    ("preview-comments", |s| {
        // A changed image in Preview mode, which shows the picture only and says that the
        // file has comments.
        commented_binary_scene(s, true);
    }),
    ("submodule", |s| {
        // The first row with a submodule pointer change, in a review that has one: a scratch
        // repository with a staged pointer (`git update-index --add --cacheinfo
        // 160000,<commit>,<path>`) is enough, no submodule needs cloning.
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.inspector_open = false;
        let pointer = s
            .entries
            .iter()
            .find(|e| e.stat.is_submodule())
            .or_else(|| s.entries.iter().find(|e| e.stat.submodule.is_some()))
            .map(|e| e.stat.path.clone());
        if let Some(path) = pointer {
            s.select_file(&path);
        }
    }),
    (ACTIVITY_SCENE, |s| activity_scene(s, false)),
    (ACTIVITY_STATIC_SCENE, |s| activity_scene(s, true)),
    // The strip with open work of every kind, and the switcher over it.
    (OPEN_ITEMS_SCENE, |s| {
        s.diff_layout = DiffLayoutMode::SideBySide;
        s.sample_items_for_scene();
    }),
    (SWITCHER_SCENE, |s| {
        s.sample_items_for_scene();
        s.open_switcher();
        s.worktrees_seq += 1;
        s.worktrees = glintdiff_core::refs::sample_worktrees();
    }),
    // The switcher with a pull request: typed, fetching, and with the reason a fetch failed.
    ("open-pr", |s| {
        s.open_pull_request_prompt();
        s.open_pr.input = TextEdit::new("acme/app#128");
        s.open_pr.error = None;
        s.open_pr.fetching = None;
    }),
    ("open-pr-fetching", |s| {
        s.open_pull_request_prompt();
        s.open_pr.input = TextEdit::new("acme/app#128");
        s.open_pr.error = None;
        // The fetch itself needs a host: a scene only shows the state the prompt is in.
        s.open_pr.fetching = Some("acme/app#128".to_string());
    }),
    ("open-pr-error", |s| {
        s.open_pull_request_prompt();
        s.open_pr.input = TextEdit::new("acme/app#128");
        s.open_pr.fetching = None;
        s.open_pr.error = Some(
            "Pull request acme/app#128 belongs to acme/app, but this repository is \
             github.com/niklasfp/glintdiff (remote 'origin'). Open it from a clone of acme/app, \
             or add that repository as a Git remote here."
                .to_string(),
        );
    }),
    // Both side panels hidden: the diff has the window, and the two title bar icons show
    // their panels as closed. After the scenes that need the file navigator: none of them
    // opens it again.
    ("panels-hidden", |s| {
        s.diff_layout = DiffLayoutMode::SideBySide;
        s.nav_open = false;
        s.inspector_open = false;
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
    }),
    // The main pane has the keyboard: the focus ring is around it, and the cursor is on a
    // line a few rows into the first hunk.
    ("cursor", |s| cursor_scene(s, DiffLayoutMode::SideBySide)),
    ("cursor-unified", |s| {
        cursor_scene(s, DiffLayoutMode::Unified)
    }),
    ("cursor-source", |s| {
        cursor_scene(s, DiffLayoutMode::SideBySide);
        if let Some(path) = s.selected_path.clone() {
            s.open_repo_file(&path, true);
        }
        let lines = s.source_lines().len() as u32;
        if lines > 0 {
            s.active_diff_cursor = Some((DiffSide::New, lines.min(6), None));
        }
    }),
    ("repo-view", |s| repo_view_scene(s, false)),
    ("repo-view-preview", |s| repo_view_scene(s, true)),
    ("repo-commits", |s| repo_commits_scene(s)),
    ("repo-blame", |s| repo_blame_scene(s)),
    ("repo-search", |s| {
        repo_view_scene(s, false);
        s.status_message = None;
        s.open_repo_search();
        s.search_input = TextEdit::new("SourceDiffGutter");
        s.search = Some(finished_search(SearchView::text(
            1,
            SearchQuery::new("SourceDiffGutter"),
        )));
    }),
    ("repo-references", |s| {
        repo_view_scene(s, false);
        s.status_message = None;
        s.search = Some(finished_search(SearchView::references(
            1,
            "SourceDiffGutter",
            Some(glintdiff_core::ast::AstLanguage::Rust),
        )));
        s.search_open = true;
    }),
    ("find-in-file", |s| {
        repo_view_scene(s, false);
        s.status_message = None;
        s.open_find_in_file();
        s.find_input = TextEdit::new("resolve");
        if let Some(find) = &mut s.find {
            find.query.text = "resolve".to_string();
        }
        s.recompute_find();
    }),
    ("overview-rail", |s| {
        let sample = glintdiff_core::overview_rail::sample::overview_rail_scene();
        let path = sample.focused.stat.path.clone();
        s.diff_layout = DiffLayoutMode::Unified;
        s.main_view_mode = MainViewMode::Diff;
        s.inspector_open = false;
        s.nav_open = false;
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
        s.find = None;
        s.focus = FocusPane::Diff;
        s.selected_path = Some(path.clone());
        s.all_comments = sample.focused.comments.clone();
        s.focused = Some(sample.focused);
        s.set_external(sample.external);
        s.main_file_changed();
        s.pending_scroll_top = false;
        // Scroll slightly past the comment & GitHub thread cards so both cards sit cleanly in view
        // while the viewport band frames their ticks on the rail.
        s.pending_scroll_key = Some(s.diff_line_key(DiffSide::New, sample.comment_line + 20));
        // Resolve the comment tick's rail fraction directly from the weighted marks (theme-free).
        let marks = s.build_diff_overview_marks(120);
        let hover_fraction = marks
            .ticks
            .iter()
            .find(|t| t.kind == glintdiff_core::overview_rail::TickKind::Comment)
            .map(|t| t.pos as f32 / marks.total_units.max(1) as f32)
            .unwrap_or(0.5);
        s.overview_rail.set_hover_for_scene_fraction(
            hover_fraction,
            format!(
                "Comment, line {}",
                glintdiff_core::overview_rail::format_line(sample.comment_line)
            ),
        );
        s.status_message = None;
    }),
    ("overview-rail-source", |s| {
        let sample = glintdiff_core::overview_rail::sample::overview_rail_scene();
        let path = sample.focused.stat.path.clone();
        let new_text = sample.focused.blobs.new_text.clone();
        let comments = sample.focused.comments.clone();
        s.inspector_open = false;
        s.nav_open = false;
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
        s.focus = FocusPane::Diff;
        s.selected_path = Some(path.clone());
        s.all_comments = comments.clone();
        s.focused = Some(sample.focused);
        s.set_external(sample.external);
        s.source_rev = None;
        s.source_view = Some(glintdiff_core::SourceFileView {
            change: None,
            path: path.clone(),
            blob: glintdiff_core::git::SourceFileBlob {
                from_disk: true,
                path,
                bytes: Some(new_text.as_bytes().to_vec()),
                size: new_text.len() as u64,
                text: new_text,
                is_binary: false,
                truncated: false,
            }
            .into(),
            symbols: Vec::new(),
            comments,
            preview: None,
        });
        s.main_view_mode = MainViewMode::Source;
        s.main_file_changed();
        s.start_syntax_for_source(false);
        s.settle_syntax();
        s.open_find_in_file();
        s.find_input = TextEdit::new("saturating_mul");
        if let Some(find) = &mut s.find {
            find.query.text = "saturating_mul".to_string();
        }
        s.recompute_find();
        s.pending_scroll_top = false;
        s.pending_scroll_key = Some(s.source_line_key(sample.comment_line + 15));
        s.status_message = None;
    }),
    ("repo-tree-filters", |s| {
        repo_view_scene(s, false);
        s.status_message = None;
        s.tree_filter_path = TextEdit::new("workspace");
        s.tree_filters.path = "workspace".to_string();
        s.tree_filters.language = Some("Rust".to_string());
        s.tree_filters.hide_generated = true;
        s.nav_rows_changed();
    }),
    ("repo-branches", |s| repo_branches_scene(s, false)),
    ("repo-browse-ref", |s| repo_branches_scene(s, true)),
    ("repo-code-mode", |s| {
        code_mode_scene(s, false, Some(Sample::Placed))
    }),
    ("repo-permission-prompt", |s| {
        code_mode_scene(s, true, Some(Sample::Placed))
    }),
    // The change as the agent sent it, one with more lines than a card holds, and none.
    ("repo-permission-as-sent", |s| {
        code_mode_scene(s, true, Some(Sample::AsSent))
    }),
    ("repo-permission-long", |s| {
        code_mode_scene(s, true, Some(Sample::Long))
    }),
    ("repo-permission-no-text", |s| {
        code_mode_scene(s, true, Some(Sample::NoText))
    }),
    ("repo-permission-read", |s| code_mode_scene(s, true, None)),
    // A command that is longer than the card shows at once, and runs in another folder.
    ("repo-permission-command", |s| {
        use glintdiff_core::assistant::permission_request::sample;
        code_request_scene(s, sample::command(2));
        s.permission_request_scrolls = Some((2, true));
    }),
    // A tool that is no edit of a file here, with all it was given.
    ("repo-permission-tool", |s| {
        use glintdiff_core::assistant::permission_request::sample;
        code_request_scene(s, sample::tool(2));
        s.permission_request_scrolls = Some((2, true));
    }),
    // The agent goes on in Review View of its worktree: its request while the side panel shows
    // another tab, and the file on screen it changed.
    ("code-mode-request-away", |s| {
        code_mode_scene(s, true, Some(Sample::Placed));
        s.switch_workspace_view(WorkspaceView::Review, None);
        s.show_inspector_tab(InspectorTab::Comments);
        s.status_message = None;
    }),
    // The card just came up: it cannot be allowed yet.
    ("code-mode-not-ready", |s| {
        code_mode_scene(s, true, Some(Sample::Placed));
        s.switch_workspace_view(WorkspaceView::Review, None);
        s.show_inspector_tab(InspectorTab::Assistant);
        s.still_card_ready = false;
        s.status_message = None;
    }),
    // The agent waits for an answer, and the turn after it was allowed, with the change one
    // press away.
    ("code-mode-waiting", |s| {
        code_mode_scene(s, true, Some(Sample::Placed));
        s.switch_workspace_view(WorkspaceView::Review, None);
        s.show_inspector_tab(InspectorTab::Assistant);
        s.status_message = None;
    }),
    ("code-mode-done", |s| {
        code_mode_scene(s, false, Some(Sample::Placed));
        s.switch_workspace_view(WorkspaceView::Review, None);
        s.show_inspector_tab(InspectorTab::Assistant);
        s.status_message = None;
    }),
    ("code-mode-file-changed", |s| {
        code_mode_scene(s, false, Some(Sample::Placed));
        s.switch_workspace_view(WorkspaceView::Review, None);
        s.show_inspector_tab(InspectorTab::Assistant);
        if let Some(path) = s.shown_path().map(str::to_string) {
            let by = glintdiff_core::shown_file::ChangedBy::Agent(s.code_agent_name());
            s.reading.note_change(&path, by);
        }
        s.dirty_banner = true;
        s.status_message = None;
    }),
    ("repo-code-mode-trust", |s| {
        code_trust_scene(s, "opencode acp")
    }),
    // The question scrolled to its end, as it is in a window too short for all of it
    // (`--size 1320x480`): the buttons stay below the text.
    ("repo-code-mode-trust-scrolled", |s| {
        code_trust_scene(s, "opencode acp");
        s.code_trust_opens_at_end = true;
    }),
    // The same question for each other agent: it names the agent and what holds for it.
    ("repo-code-mode-trust-codex", |s| {
        code_trust_scene(s, "codex-acp")
    }),
    ("repo-code-mode-trust-copilot", |s| {
        code_trust_scene(s, "copilot --acp --stdio")
    }),
    ("repo-code-mode-trust-claude", |s| {
        code_trust_scene(s, "claude-agent-acp")
    }),
    // Code Mode asked for with headless Claude Code, which has none: the `AI` tab says why
    // and offers Settings → Assistant.
    ("repo-code-mode-agent-note", |s| {
        repo_view_scene(s, false);
        allow_code_mode(s);
        s.app_config.assistant.backend = AssistantBackend::ClaudeCode;
        s.code_mode_note = true;
        s.status_message = None;
    }),
    // Code Mode with Claude Code's ACP adapter, before a question: its quick actions.
    ("repo-code-quick-actions", |s| {
        repo_view_scene(s, false);
        allow_code_mode(s);
        s.app_config.assistant.acp.command = "claude-agent-acp".to_string();
        s.enter_code_mode();
        s.code_assistant = AssistantChat::default();
        s.status_message = None;
    }),
    // Quit-confirmation modals over the review workspace: normal quit and update restart.
    (QUIT_CONFIRM_SCENE, |s| {
        quit_confirm_scene(s, rune::QuitReason::User);
    }),
    (QUIT_CONFIRM_UPDATE_SCENE, |s| {
        quit_confirm_scene(s, rune::QuitReason::Update);
    }),
    // A file on its way from the worker: the selection has moved to it, and the pane keeps
    // the file it shows and names the one it waits for. Last, because the state is held: the
    // scenes above expect a pane that shows the selected file.
    ("loading", |s| {
        s.quit_confirm = None;
        s.palette_open = false;
        s.composer_open = false;
        s.publish_open = false;
        s.theme_picker_open = false;
        s.about_open = false;
        s.peek_snippet = None;
        s.def_picker = None;
        s.open_pr = OpenPullRequestUi::default();
        s.nav_open = true;
        s.inspector_open = false;
        let shown = s.shown_path().map(str::to_string);
        let next = s
            .ordered_visible_paths()
            .into_iter()
            .find(|path| Some(path) != shown.as_ref());
        if let Some(next) = next {
            s.hold_pending_load(&next);
        }
    }),
    // A start, after the scenes that expect a loaded review. The change list before the
    // line counts of its files have arrived:
    ("stats-pending", |s| {
        s.inspector_open = false;
        s.show_stats_as_pending();
    }),
    // and the first frame, drawn before the list itself has arrived. The very last scene,
    // because nothing of the review is left in it.
    (STARTING_SCENE, |s| {
        s.inspector_open = false;
        s.show_as_starting();
    }),
];

/// An edited comment and a published one on the file in the pane, as cards in its diff and in
/// the Comments tab, read against the scenes' fixed clock; with `composer`, the first open in
/// the composer with its body changed.
fn comment_edit_scene(s: &mut AppState, composer: bool) {
    s.clock = glintdiff_core::comment_time::sample_clock();
    if let Some(focused) = &mut s.focused {
        let comments = glintdiff_core::store::sample_edit_comments(&focused.stat.path);
        focused.comments.splice(0..0, comments.iter().cloned());
        s.all_comments.splice(0..0, comments);
        s.main_rows_changed();
        s.refresh_comment_bodies();
    }
    s.comment_cursor = s.all_comments.first().map(|c| CommentKey::Local(c.id));
    s.inspector_open = true;
    s.inspector_tab = InspectorTab::Comments;
    s.focus = FocusPane::Inspector;
    s.palette_open = false;
    s.composer_open = false;
    s.publish_open = false;
    s.theme_picker_open = false;
    s.about_open = false;
    s.peek_snippet = None;
    s.def_picker = None;
    if composer && let Some(CommentKey::Local(id)) = s.comment_cursor {
        // A scene sets the state up before its first frame: the repository is the one drawn.
        s.repository_drawn();
        s.open_comment_editor(id);
        let body = s
            .composer_body
            .text
            .replace("on Retina.", "on high-density screens.");
        s.composer_body = TextEdit::new(body);
    }
}

/// Which state of the AST Symbols tab a scene shows.
enum SymbolsScene {
    Outline,
    Filtered,
    NoMatch,
}

/// Most repository files the symbol scenes look at for one with a full outline.
const SYMBOL_SCENE_FILES: usize = 50;
/// Symbols that make an outline worth showing in a scene.
const SYMBOL_SCENE_ROWS: usize = 12;

/// The id of the comment the hunk comment scenes show: not one the review database gives out.
const SCENE_HUNK_COMMENT_ID: i64 = -72;

/// The diff with a comment on the first hunk of the file in the pane (a comment on the hunk
/// as a whole, not on one of its lines), answered by an agent. The comment is set here instead
/// of being read from the repository, so the scene shows it anywhere and never writes to the
/// review database.
fn hunk_comment_scene(s: &mut AppState, layout: DiffLayoutMode) {
    use glintdiff_core::store::{AuthorKind, CommentReply, CommentState};

    s.diff_layout = layout;
    s.inspector_open = false;
    s.palette_open = false;
    s.composer_open = false;
    s.publish_open = false;
    s.theme_picker_open = false;
    s.about_open = false;
    s.peek_snippet = None;
    s.def_picker = None;

    let Some(focused) = &mut s.focused else {
        return;
    };
    let Some(hunk) = focused.diff.hunks.first() else {
        return;
    };
    if focused
        .comments
        .iter()
        .any(|c| c.id == SCENE_HUNK_COMMENT_ID)
    {
        return;
    }
    focused.comments.push(ReviewComment {
        id: SCENE_HUNK_COMMENT_ID,
        session_id: 0,
        path: Some(focused.stat.path.clone()),
        anchor_kind: AnchorKind::Hunk,
        side: DiffSide::New,
        start_line: None,
        end_line: None,
        hunk_hash: Some(hunk.hunk_hash.clone()),
        label: "question".into(),
        blocking: false,
        state: CommentState::Addressed,
        body: "Does this hunk need a test of its own?".to_string(),
        snippet: None,
        github_comment_id: None,
        created_at: Default::default(),
        updated_at: Default::default(),
        edited_at: None,
        fold: Default::default(),
        replies: vec![CommentReply {
            id: SCENE_HUNK_COMMENT_ID,
            comment_id: SCENE_HUNK_COMMENT_ID,
            author_kind: AuthorKind::Agent,
            author_name: "claude".to_string(),
            body: "Added one next to the existing tests.".to_string(),
            created_at: Default::default(),
        }],
    });
    s.main_rows_changed();
}

/// The outline of a whole file in Source view, after a jump to its third symbol: the first
/// file with enough symbols to fill the list, or failing that the one with the most.
fn symbols_scene(s: &mut AppState, scene: SymbolsScene) {
    s.palette_open = false;
    s.composer_open = false;
    s.publish_open = false;
    s.theme_picker_open = false;
    s.about_open = false;
    s.peek_snippet = None;
    s.def_picker = None;
    s.inspector_open = true;
    s.inspector_tab = InspectorTab::AstSymbols;

    s.ensure_repo_files_loaded();
    let mut candidates: Vec<String> = s.selected_path.clone().into_iter().collect();
    candidates.extend(s.repo_files.iter().take(SYMBOL_SCENE_FILES).cloned());
    let mut best: Option<(usize, String)> = None;
    for path in candidates {
        s.open_repo_file(&path, true);
        let count = s.symbols.items().len();
        if s.symbols.path() == Some(path.as_str())
            && best.as_ref().is_none_or(|(most, _)| count > *most)
        {
            best = Some((count, path));
        }
        if count >= SYMBOL_SCENE_ROWS {
            break;
        }
    }
    if let Some((_, path)) = best {
        s.open_repo_file(&path, true);
    }

    s.set_symbol_filter("");
    s.symbols.set_cursor(2);
    let name = s
        .symbols
        .selected()
        .map(|symbol| symbol.name.clone())
        .unwrap_or_default();
    s.activate_selected_symbol(None);
    // The keyboard is in the tab, so its cursor row shows.
    s.symbol_list_focused = true;
    s.focus = FocusPane::Inspector;
    match scene {
        SymbolsScene::Outline => {}
        SymbolsScene::Filtered => {
            let query: String = name.chars().take(3).collect::<String>().to_lowercase();
            s.set_symbol_filter(&query);
        }
        SymbolsScene::NoMatch => s.set_symbol_filter("no-such-symbol"),
    }
}

/// A scene of Repo View: the repository tree beside a source file, with the side panel on AST
/// Symbols. The preview scene shows a Markdown file rendered in place of its text.
fn repo_view_scene(s: &mut AppState, preview: bool) {
    s.switch_workspace_view(WorkspaceView::Repo, None);
    s.ensure_repo_files_loaded();
    let path = if preview {
        s.repo_files
            .iter()
            .find(|path| path.ends_with(".md"))
            .cloned()
            .or_else(|| s.repo_files.first().cloned())
    } else {
        s.entries
            .iter()
            .map(|entry| entry.stat.path.clone())
            .find(|path| path.ends_with(".rs"))
            .or_else(|| s.repo_files.first().cloned())
    };
    if let Some(path) = path {
        s.open_repo_file(&path, true);
        // Start on the first line the gutter marks, so the scene shows it.
        if let Some(first) = s
            .source_gutter
            .as_ref()
            .and_then(|gutter| gutter.lines.iter().position(|line| line.is_marked()))
        {
            s.active_diff_cursor = Some((DiffSide::New, first as u32 + 1, None));
            s.pending_scroll_key = Some(s.source_line_key(first as u32 + 1));
        }
    }
    s.inspector_open = true;
    s.inspector_tab = InspectorTab::AstSymbols;
    s.focus = FocusPane::Diff;
    if preview {
        s.toggle_preview();
    }
}

/// The commits navigator, the commit inspector and the file dossier, filled synchronously
/// from the workspace so the scene shows them in one frame.
fn repo_commits_scene(s: &mut AppState) {
    use glintdiff_core::history::{CommitLogQuery, CommitScope};
    s.switch_workspace_view(WorkspaceView::Repo, None);
    s.ensure_repo_files_loaded();
    if let Some(path) = s
        .repo_files
        .iter()
        .find(|path| path.ends_with(".rs"))
        .cloned()
    {
        s.open_repo_file(&path, true);
    }
    let (page, detail, dossier) = {
        let Some(ws) = s.workspace.as_ref() else {
            return;
        };
        let links = s.external.links.clone();
        let Ok(page) = ws.commit_log(&CommitLogQuery::first(CommitScope::Head), None, &links)
        else {
            return;
        };
        let index = page.entries.len().saturating_sub(2);
        let detail = page
            .entries
            .get(index)
            .and_then(|entry| ws.commit_detail(&entry.oid, &links).ok());
        let dossier = s
            .shown_path()
            .and_then(|path| ws.file_dossier(path, None, &links).ok());
        (page, detail, dossier)
    };
    s.history.sub_view = glintdiff_core::history::HistorySubView::Commits;
    s.history.log.replace(page);
    s.history.cursor = s.history.log.len().saturating_sub(2);
    s.history.inspector = detail.map(crate::history_ui::CommitInspector::new);
    s.file_dossier.path = dossier.as_ref().map(|dossier| dossier.path.clone());
    s.file_dossier.dossier = dossier;
    s.rebuild_file_info();
    s.inspector_open = true;
    s.inspector_tab = InspectorTab::FileInfo;
    s.focus = FocusPane::Diff;
    s.status_message = None;
}

/// The Branches navigator, filled synchronously from the samples so the scene shows the
/// sections, the filter and the counts in one frame; with `browse`, the banner and tree of a
/// read-only ref.
fn repo_branches_scene(s: &mut AppState, browse: bool) {
    s.switch_workspace_view(WorkspaceView::Repo, None);
    if browse {
        // Browse a ref that is not the checked-out head, with Repo View's Files sub-view and
        // the banner a reader reaches: the tree and the Source view come from that commit.
        let Some(ws) = s.workspace.as_ref() else {
            return;
        };
        let refs = glintdiff_core::refs::list_refs(&ws.git, 1_796_600_000).unwrap_or_default();
        let browse = refs
            .rows
            .iter()
            .find(|row| row.is_branch() && !row.is_head)
            .or_else(|| refs.rows.iter().find(|row| row.is_tag()))
            .and_then(glintdiff_core::refs::BrowseRef::of_entry)
            .unwrap_or_else(|| {
                glintdiff_core::refs::BrowseRef::new(
                    ws.context.head_oid.clone().unwrap_or_default(),
                    "HEAD",
                )
            });
        s.set_browse_ref(Some(browse));
        if s.source_view.is_none()
            && let Some(path) = s
                .repo_files
                .iter()
                .find(|path| path.ends_with(".rs"))
                .cloned()
        {
            s.open_repo_file(&path, true);
        }
        s.history.sub_view = glintdiff_core::history::HistorySubView::Files;
        s.inspector_open = false;
        s.focus = FocusPane::Files;
        s.status_message = None;
        return;
    }

    s.ensure_repo_files_loaded();
    if let Some(path) = s
        .repo_files
        .iter()
        .find(|path| path.ends_with(".rs"))
        .cloned()
    {
        s.open_repo_file(&path, true);
    }
    s.history.sub_view = glintdiff_core::history::HistorySubView::Branches;
    s.worktrees = glintdiff_core::refs::sample_worktrees();
    s.branches = crate::branches_ui::sample_ui();
    s.branch_rows_changed();
    let rows = s.branch_rows();
    if let Some(position) = (0..rows.len()).find(|index| {
        matches!(
            rows.get(*index),
            Some(crate::rows::BranchRow::Ref(at))
                if s.branches.refs.rows.get(*at).is_some_and(|entry| entry.short_name == "feat/repo-view")
        )
    }) {
        s.branches.cursor = position;
    }
    s.inspector_open = false;
    s.focus = FocusPane::Files;
    s.status_message = None;
}

/// The Source view of a changed file with the blame gutter on, read synchronously against a
/// fixed clock, and the dossier of the file in the side panel.
fn repo_blame_scene(s: &mut AppState) {
    s.switch_workspace_view(WorkspaceView::Repo, None);
    s.ensure_repo_files_loaded();
    s.history.sub_view = glintdiff_core::history::HistorySubView::Files;
    s.history.inspector = None;
    let path = s
        .entries
        .iter()
        .filter(|entry| {
            entry.stat.path.ends_with(".rs")
                && entry.stat.kind == glintdiff_core::git::FileChangeKind::Modified
        })
        .max_by_key(|entry| entry.stat.additions + entry.stat.deletions)
        .map(|entry| entry.stat.path.clone())
        .or_else(|| {
            s.repo_files
                .iter()
                .find(|path| path.ends_with(".rs"))
                .cloned()
        });
    s.inspector_open = true;
    s.inspector_tab = InspectorTab::FileInfo;
    if let Some(path) = path {
        s.open_repo_file(&path, true);
    }
    s.blame.now = Some(1_796_600_000);
    s.toggle_blame();
    if let Some(first) = s.blame.file.as_ref() {
        let line = (first.first_line + 14).min(first.last_line()).max(1);
        s.active_diff_cursor = Some((DiffSide::New, line, None));
        s.pending_scroll_key = Some(s.source_line_key(line));
    }
    s.focus = FocusPane::Diff;
    s.status_message = None;
    s.main_rows_changed();
}

/// The search list the search scene shows: sample matches of a query, as a finished run of
/// `files` files would have found them. Drawn from this rather than from a scan of the
/// repository the screenshot is taken in, so the picture does not depend on it.
fn finished_search(mut search: SearchView) -> SearchView {
    let found = |path: &str, line: u32, column: usize, line_text: &str| {
        glintdiff_core::search::SearchMatch {
            path: path.to_string(),
            line,
            column,
            length: 16,
            line_text: line_text.to_string(),
            is_definition: false,
        }
    };
    let seq = search.seq;
    let _ = search.apply(
        seq,
        SearchEvent::Batch {
            matches: vec![
                found(
                    "crates/glintdiff-core/src/workspace_view.rs",
                    303,
                    5,
                    "impl SourceDiffGutter {",
                ),
                found(
                    "crates/glintdiff-gui/src/lib.rs",
                    498,
                    30,
                    "    pub source_gutter: Option<SourceDiffGutter>,",
                ),
                found(
                    "crates/glintdiff-tui/src/state.rs",
                    676,
                    30,
                    "    pub source_gutter: Option<SourceDiffGutter>,",
                ),
                found(
                    "crates/glintdiff-core/src/worker.rs",
                    211,
                    50,
                    "        gutter: Option<Box<crate::workspace_view::SourceDiffGutter>>,",
                ),
            ],
            scanned: 312,
            total: 312,
        },
    );
    let _ = search.apply(
        seq,
        SearchEvent::Finished {
            scanned: 312,
            total: 312,
            capped: false,
            files_cut: false,
            listing_capped: false,
            limited: false,
            elapsed_ms: 42,
        },
    );
    search
}

/// The settings Code Mode is offered with, and the `AI` tab, for a scene.
fn allow_code_mode(s: &mut AppState) {
    s.app_config.assistant.backend = AssistantBackend::Acp;
    s.app_config.assistant.acp.command = "opencode acp".to_string();
    s.app_config.assistant.allow_code_mode = true;
    s.focus = FocusPane::Inspector;
    s.inspector_tab = InspectorTab::Assistant;
}

/// The question before Code Mode first starts in a worktree, with the agent `command` starts.
fn code_trust_scene(s: &mut AppState, command: &str) {
    repo_view_scene(s, false);
    allow_code_mode(s);
    s.app_config.assistant.acp.command = command.to_string();
    s.code_trust = Some(PathBuf::from("/work/demo"));
    s.status_message = None;
}

/// Code Mode with `prompt` waiting on its card.
fn code_request_scene(
    s: &mut AppState,
    prompt: glintdiff_core::assistant::code_mode::PermissionPrompt,
) {
    use glintdiff_core::assistant::AssistantEvent;
    use glintdiff_core::assistant::code_mode::PermissionDecision;

    code_mode_scene(s, true, None);
    for event in [
        AssistantEvent::PermissionResolved {
            id: 1,
            decision: PermissionDecision::Reject,
        },
        AssistantEvent::PermissionRequested(prompt),
    ] {
        s.code_assistant.apply(&event);
    }
}

/// Review View with the assistant's panel, an assistant that is set up and nothing asked. The
/// path of the file in the pane.
fn assistant_scene(s: &mut AppState, backend: AssistantBackend) -> String {
    s.app_config.assistant.backend = backend;
    s.inspector_open = true;
    s.inspector_tab = InspectorTab::Assistant;
    s.assistant_mode = AssistantMode::ReviewReadOnly;
    s.assistant.clear();
    s.set_suggestions(Vec::new());
    s.selected_path.clone().unwrap_or_default()
}

/// What a question about the first hunk of `path` is about.
fn scene_subject(path: &str) -> Option<Subject> {
    Some(Subject {
        path: path.to_string(),
        place: Some("the hunk at line 1".to_string()),
    })
}

/// Three steps the assistant took, the last of which still runs unless `ended`.
fn scene_steps(path: &str, ended: bool) -> Vec<glintdiff_core::assistant::AssistantEvent> {
    use glintdiff_core::assistant::AssistantEvent;
    let steps = [
        ("get_review_summary", String::new()),
        ("get_file_diff", format!(" {path}")),
        ("read_file", format!(" {path}")),
    ];
    let mut events = Vec::new();
    for (at, (name, of)) in steps.into_iter().enumerate() {
        let id = format!("step-{at}");
        events.push(AssistantEvent::ToolCallStarted {
            id: id.clone(),
            name: name.to_string(),
            summary: format!("{name}{of}"),
        });
        if ended || at < 2 {
            events.push(AssistantEvent::ToolCallFinished {
                id,
                is_error: false,
            });
        }
    }
    events
}

/// Code Mode in Repo View's `AI` tab with a canned turn: nothing is started, no trust is read
/// or recorded, and no agent is asked. `waiting` leaves the agent's request on screen, which is
/// an edit with the change `edit`, or without one to open a file the agent asks about.
fn code_mode_scene(s: &mut AppState, waiting: bool, edit: Option<Sample>) {
    use glintdiff_core::assistant::AssistantEvent;
    use glintdiff_core::assistant::code_mode::{
        PermissionDecision, PermissionKind, PermissionPrompt,
    };
    let read = edit.is_none();
    repo_view_scene(s, false);
    s.still_card_ready = true;
    // A still frame has no earlier layout to know from that not all of the change shows.
    if matches!(edit, Some(Sample::Placed | Sample::Long)) {
        s.permission_change_scrolls = Some((1, true));
    }
    allow_code_mode(s);
    s.enter_code_mode();
    s.code_agent = Some(glintdiff_core::assistant::code_mode::CodeAgent::Opencode);
    s.status_message = None;
    s.code_assistant = AssistantChat::default();
    let path = s.selected_path.clone().unwrap_or_default();
    s.code_assistant
        .begin_turn("Return an error instead of saturating.");
    let mut events = vec![
        AssistantEvent::ToolCallStarted {
            id: "r1".into(),
            name: "read".into(),
            summary: format!("read {path}"),
        },
        AssistantEvent::ToolCallFinished {
            id: "r1".into(),
            is_error: false,
        },
        AssistantEvent::TextDelta(format!(
            "I will change the function in {path} to return a `Result`."
        )),
        AssistantEvent::PermissionRequested(PermissionPrompt {
            id: 1,
            tool_call_id: "call-1".into(),
            kind: if read {
                PermissionKind::Read
            } else {
                PermissionKind::Edit
            },
            title: if read {
                "read".to_string()
            } else {
                format!("Edit {path}")
            },
            targets: vec![if read {
                ".env.local".to_string()
            } else {
                path.clone()
            }],
            files: vec![if read {
                ".env.local".into()
            } else {
                path.clone().into()
            }],
            session_eligible: !read,
            more: Vec::new(),
            change: edit.map(|sample| {
                Arc::new(
                    glintdiff_core::assistant::permission_change::sample::change(sample, &path),
                )
            }),
        }),
    ];
    if !waiting {
        events.push(AssistantEvent::PermissionResolved {
            id: 1,
            decision: PermissionDecision::AllowOnce,
        });
        events.push(AssistantEvent::TextDelta(
            " Done: it now returns an error on overflow.".to_string(),
        ));
        events.push(AssistantEvent::FilesModified(1));
    }
    for event in events {
        s.code_assistant.apply(&event);
    }
    if !waiting {
        s.code_assistant.finish(None);
    }
}

impl AppState {
    /// Advances the About dialog's opening motion on the window's clock and clears the copy
    /// confirmation after a moment. Asks for the next frame only while one of them is on its
    /// way, so the dialog costs nothing once its picture stands still.
    fn poll_about(&mut self, now: f64, tx: &mut Tx) -> bool {
        if !self.about_open {
            return false;
        }
        let mut changed = false;
        if self.about_motion_seconds < glintdiff_core::about::MOTION_SECONDS {
            if self
                .effective_animations()
                .is_reduced_motion(self.system_reduced_motion.get())
            {
                self.about_motion_seconds = glintdiff_core::about::MOTION_SECONDS;
                changed = true;
            } else {
                let started = *self.about_motion_started.get_or_insert_with(|| {
                    changed = true;
                    now
                });
                let elapsed = (now - started).max(0.0);
                if elapsed > self.about_motion_seconds {
                    self.about_motion_seconds = elapsed.min(glintdiff_core::about::MOTION_SECONDS);
                    changed = true;
                }
                if self.about_motion_seconds < glintdiff_core::about::MOTION_SECONDS {
                    tx.wake_after(std::time::Duration::from_millis(16));
                }
            }
        }
        if let Some(at) = self.about_copied_at {
            if now - at >= glintdiff_core::about::COPIED_SECONDS {
                self.about_copied_at = None;
                changed = true;
            } else {
                tx.wake_after(std::time::Duration::from_millis(100));
            }
        }
        changed
    }
}

/// The application's `poll` hook: takes what background threads have finished since the last
/// frame. Rune runs it at the start of a frame and again after the handlers of that frame.
pub fn poll_state(s: &mut AppState, now: f64, tx: &mut Tx) -> bool {
    // What was built by now is what the frame before showed.
    s.frame_begins();
    s.track_top_row(tx);
    s.track_list_place();
    let mut changed = s.poll_watcher();
    // A pane that was hidden no longer has the keyboard.
    s.settle_focus();
    let held = s.pane_focus_held();
    // Answers of the worker: the change list, a file for the main pane, a definition.
    changed |= s.poll_worker();
    // Incremental syntax highlight chunks from the dedicated background syntax thread.
    changed |= s.poll_syntax();
    // A blame of the Source view read on a thread of its own.
    changed |= s.poll_blame();
    changed |= s.poll_fonts(tx);
    // Streamed assistant output arrives from a background thread and never blocks the UI.
    changed |= s.poll_assistant();
    s.refresh_answers();
    changed |= s.keep_code_mode_valid();
    // What Code Mode needs from the disk is read on a thread of its own.
    changed |= s.poll_code_disk();
    // So are the trusted worktrees Settings lists.
    changed |= s.poll_trusted();
    // A pull request being fetched for review reports back from its own thread.
    changed |= s.poll_open_pull_request();
    // An import of issue tracker patterns asked GitHub from its own thread.
    changed |= s.poll_pattern_import();
    // The repositories opened before are read, looked at and counted on threads of their own.
    changed |= s.poll_repositories();
    // The Review Queue is read, fetched and joined with the clones on threads of its own.
    changed |= s.poll_review_queue();
    // Reports of an earlier crash are looked for on a thread of their own.
    changed |= s.poll_crash_check();
    // A link's preview card: its details are fetched on threads of their own.
    changed |= s.poll_link_cards(tx);
    // The About dialog's opening motion, and how long its copy confirmation stays.
    changed |= s.poll_about(now, tx);
    // Background signed release checks and `rune-update` staging / restart handoff.
    changed |= s.poll_updates();
    // A host either of them found signed out or out of reach holds the other back too.
    changed |= s.share_host_holds();
    // Open Repository was asked for: the folder picker is shown from here.
    changed |= s.poll_repository(tx);
    // The File menu follows what can act now and the list of recent repositories.
    s.sync_menu();
    // Images decode on Rune's decoder threads; a finished one is drawn by the next view.
    changed |= s.preview.poll();
    changed |= s.poll_comparison_reload();
    changed |= s.refresh_mermaid_theme(s.system_dark.get());
    changed |= s.preview.apply_pending_scroll(tx);
    changed |= s.apply_pending_scroll(tx);
    changed |= s.apply_home_scroll(tx);
    changed |= s.keep_tab_scroll(tx);
    changed |= s.poll_assistant_panel(tx);
    changed |= s.poll_permission_card(tx);
    changed |= s.clear_left_selection(tx);
    changed |= s.apply_nav_scroll(tx);
    s.settle_on_its_way();
    s.give_owed_keyboard(now, tx);
    if let Some(key) = s.pending_focus.take() {
        tx.focus_when_shown(key, false);
        changed = true;
    }
    // A scroll or cursor jump can move the visible window for syntax highlighting and blame.
    s.sync_syntax_viewport();
    s.blame_ensure_visible();
    // Everything that can replace what the window shows has run.
    s.trim_what_was_left(tx);
    // An answer can make the main pane another element (its first file arrived).
    s.keep_pane_focus(held, tx);
    changed
}

/// The application id the window reports to the desktop (Wayland `app_id`, X11 `WM_CLASS`). A
/// Linux desktop finds the app's icon by matching it to the desktop entry of the same name,
/// `packaging/linux/glintdiff-gui.desktop`.
pub const APP_ID: &str = "glintdiff-gui";

/// Icon resource the build script embeds in `glintdiff-gui.exe`
/// (`ICON_RESOURCE_ID` in `packaging/windows/resources.rs`).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const WINDOWS_ICON_RESOURCE: u16 = 1;

/// Tells the desktop which app the windows belong to, so they get the GlintDiff icon. Rune reads
/// both when it opens a window, and neither does anything in a headless run.
fn register_desktop_identity() {
    rune::set_app_id(APP_ID);
    // Rune does not load the executable's icon by itself: without this the window, its taskbar
    // button and Alt+Tab show the default window icon.
    #[cfg(target_os = "windows")]
    rune::set_app_icon_resource(WINDOWS_ICON_RESOURCE);
}

/// The window's `App::on_modifiers` hook: identifiers can be clicked to go to their
/// definition while the platform's primary modifier is held, `⌘` on macOS and `Ctrl`
/// elsewhere. On macOS a Control-click is a secondary click, so `Control` takes the links
/// away, also while `⌘` is held: a click on one of them would open the context menu, not
/// navigate.
pub fn nav_modifiers(s: &mut AppState, mods: rune::Mods, _: &mut Tx) {
    let held = mods.primary() && !(cfg!(target_os = "macos") && mods.ctrl);
    s.set_nav_modifier_held(held);
}

/// Whether a drag that starts on selected text drags the text itself. Off: such a drag starts a
/// new selection, which is what a drag over code has always done here.
pub const TEXT_DRAG: bool = false;

/// How long the window has to stay minimized before it gives back the GPU device and what is on
/// it. Restoring the window makes them again, so a window that is only put away for a moment
/// keeps them.
pub const RELEASE_GPU_AFTER: std::time::Duration = std::time::Duration::from_secs(30);

/// Builds the `rune::AppSpec` for `glintdiff-gui` and registers the app's desktop identity, which
/// has to happen before the app runs.
pub fn app_spec(init: fn() -> AppState) -> AppSpec<AppState> {
    register_desktop_identity();
    AppSpec {
        min_size: Some((760.0, 520.0)),
        scenes: SCENES,
        poll: Some(poll_state),
        setup: Some(|s, waker| {
            s.set_worker_waker(waker.clone());
            s.preview.set_waker(waker.clone());
            s.set_updater_waker(waker);
        }),
        on_key: Some(handle_key),
        ..AppSpec::new("glintdiff-gui", (1320.0, 820.0), init, view)
    }
}
