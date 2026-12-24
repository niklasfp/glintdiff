//! Headless TUI visual verification helper (`ratatui::backend::TestBackend`).
//!
//! Renders any named GlintDiff TUI scene to an SVG terminal frame and/or raw JSON cell grid
//! without launching an interactive terminal.
//!
//! Example:
//! ```bash
//! cargo run -p glintdiff-tui --locked --example snap_tui -- \
//!   --repo . --scene pr --cols 160 --rows 38 --svg /tmp/glintdiff-tui-pr.svg
//! ```
//!
//! `tools/screenshots/svg-png.sh` turns the SVG into a PNG; it is the one converter in use.
//!
//! `--head <REV>` renders a scene for a review that is not the checked-out branch, such as a
//! pull request fetched earlier with `glintdiff --pr` (`refs/glintdiff/pr/origin/123/head`).
#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::path::PathBuf;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::CellWidth;
use ratatui::style::{Color, Modifier};

use glintdiff_core::ReviewWorkspace;
use glintdiff_core::config::AppConfig;
use glintdiff_core::config_paths::{ConfigPaths, PathEnv, Platform};
use glintdiff_core::git::DiffTarget;
use glintdiff_core::pull_request::PullRequestKey;
use glintdiff_core::review_queue::sample::{
    SampleQueue, sample_clock, sample_details, sample_queue,
};
use glintdiff_core::search::{SearchEvent, SearchMatch, SearchQuery, SearchView};
use glintdiff_core::theme::Theme;
use glintdiff_tui::queue_picker::QueuePicker;
use glintdiff_tui::queue_view::{QueueMsg, QueuePanel};
use glintdiff_tui::state::{NavScope, WorkspaceView};
use glintdiff_tui::symbols_view::SymbolFilterMsg;
use glintdiff_tui::{AppModel, ColorSupport, DiffLayoutPref, InspectorTab, Msg, render, update};

#[path = "support/demo_repo.rs"]
mod demo_repo;

/// Most repository files the symbol scenes look at for one with a full outline.
const SYMBOL_SCENE_FILES: usize = 50;
/// Symbols that make an outline worth showing in a scene.
const SYMBOL_SCENE_ROWS: usize = 12;

const SCENES: &[&str] = &[
    "split",
    "unified",
    "inspector",
    "symbols",
    "symbols-filter",
    "symbols-empty",
    "comments",
    "comments-cursor",
    "pr",
    "issues",
    "pr-description",
    "pr-description-plain",
    "pr-alerts",
    "pr-threads",
    "github-threads",
    "comments-github",
    "thread-resolve-confirm",
    "thread-reply",
    "pr-discussion",
    "comments-markdown",
    "publish",
    "publish-blocking",
    "composer",
    "composer-labels",
    "comment-refused",
    "comment-edited",
    "comment-edit",
    "comment-collapsed",
    "assistant",
    "assistant-answer",
    "assistant-ask",
    "assistant-settings",
    "assistant-acp",
    "themes",
    "peek",
    "settings",
    "settings-changes",
    "settings-patterns",
    "settings-comment-labels",
    "settings-queue-views",
    "settings-home-view",
    "settings-code-mode",
    "settings-code-mode-refused",
    "fonts",
    "help",
    "about",
    "about-update",
    "about-no-stable-release",
    "about-credits",
    "about-diagnostics",
    "crash-notice",
    "crash-report",
    "preview-markdown",
    "preview-front-matter",
    "preview-alerts",
    "preview-html",
    "preview-csv",
    "preview-image",
    "preview-avif",
    "preview-jxl",
    "preview-exr",
    "binary-comments",
    "preview-comments",
    "compare-flip",
    "compare-difference",
    "open-pr",
    "open-pr-fetching",
    "open-pr-error",
    "submodule",
    "starting",
    "stats-pending",
    "queue",
    "queue-off",
    "queue-empty",
    "queue-rate-limited",
    "queue-signed-out",
    "queue-confirm",
    "queue-picker",
    "queue-save-view",
    "queue-filters",
    "queue-filter-typing",
    "queue-filter-mistake",
    "queue-local-first",
    "queue-snooze",
    "queue-snoozed",
    "queue-next",
    "queue-enriching",
    // The details of the selected pull request beside the rows; `-narrow` is drawn with
    // `--cols 100`, where they go below them.
    "queue-detail",
    "queue-detail-narrow",
    "queue-detail-loading",
    "queue-detail-uncloned",
    "activity",
    "activity-static",
    "link-card-pr",
    "link-card-issue",
    "link-card-loading",
    "link-card-offline",
    "repo-view",
    "repo-view-preview",
    "repo-code-mode",
    "repo-permission-prompt",
    "repo-permission-as-sent",
    "repo-permission-long",
    "repo-permission-no-text",
    "repo-permission-read",
    "repo-permission-command",
    "repo-permission-tool",
    "repo-permission-not-ready",
    "code-mode-request-away",
    "code-mode-file-changed",
    "repo-code-mode-trust",
    "repo-code-mode-trust-scrolled",
    "repo-code-mode-trust-codex",
    "repo-code-mode-trust-copilot",
    "repo-code-mode-trust-claude",
    "repo-code-mode-agent-note",
    "repo-code-quick-actions",
    "worktrees",
    "worktrees-confirm",
    "repo-commits",
    "repo-blame",
    "repo-branches",
    "repo-browse-ref",
    "repo-search",
    "repo-references",
    "find-in-file",
    "tree-filters",
    "overview-rail",
    "overview-rail-source",
];

/// The clock the blame scene's ages are read against, so a render does not change with the
/// day it was made.
const REPO_BLAME_NOW: i64 = 1_796_600_000;
/// The search list the search scenes show: sample matches of a query, as a finished run of
/// `files` files would have found them. The scenes are drawn from this rather than from a scan of
/// the repository the screenshot is taken in, so the picture does not depend on it.
fn finished_search(mut search: SearchView, files: usize) -> SearchView {
    let matches = [
        (
            "crates/glintdiff-core/src/workspace_view.rs",
            303u32,
            5usize,
            16usize,
            "impl SourceDiffGutter {",
            false,
        ),
        (
            "crates/glintdiff-gui/src/lib.rs",
            498u32,
            30usize,
            16usize,
            "    pub source_gutter: Option<SourceDiffGutter>,",
            false,
        ),
        (
            "crates/glintdiff-tui/src/state.rs",
            676u32,
            30usize,
            16usize,
            "    pub source_gutter: Option<SourceDiffGutter>,",
            false,
        ),
        (
            "crates/glintdiff-core/src/worker.rs",
            211u32,
            50usize,
            16usize,
            "        gutter: Option<Box<crate::workspace_view::SourceDiffGutter>>,",
            false,
        ),
    ]
    .into_iter()
    .map(
        |(path, line, column, length, line_text, is_definition)| SearchMatch {
            path: path.to_string(),
            line,
            column,
            length,
            line_text: line_text.to_string(),
            is_definition,
        },
    )
    .collect();
    let seq = search.seq;
    let _ = search.apply(
        seq,
        SearchEvent::Batch {
            matches,
            scanned: files,
            total: files,
        },
    );
    let _ = search.apply(
        seq,
        SearchEvent::Finished {
            scanned: files,
            total: files,
            capped: false,
            files_cut: false,
            listing_capped: false,
            limited: false,
            elapsed_ms: 42,
        },
    );
    search
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut repo = PathBuf::from(".");
    let mut scene = "split".to_string();
    let mut theme_spec: Option<String> = None;
    let mut color_support = ColorSupport::TrueColor;
    let mut cols: u16 = 160;
    let mut rows: u16 = 38;
    let mut svg_out: Option<PathBuf> = None;
    let mut cells_out: Option<PathBuf> = None;
    let mut list_scenes = false;
    // The head of a review that is not the checked-out branch: a fetched pull request's
    // `refs/glintdiff/pr/<remote>/<number>/head`. Any scene can be rendered for it.
    let mut head: Option<String> = None;
    // Where to build the demo repository the documentation screenshots are rendered from. Given
    // this, nothing is rendered.
    let mut demo_repo_dir: Option<PathBuf> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--repo" => {
                if let Some(v) = args.next() {
                    repo = PathBuf::from(v);
                }
            }
            "--scene" => {
                if let Some(v) = args.next() {
                    scene = v;
                }
            }
            "--theme" => {
                if let Some(v) = args.next() {
                    theme_spec = Some(v);
                }
            }
            "--color-support" => {
                if let Some(v) = args.next() {
                    color_support = ColorSupport::parse(&v)
                        .ok_or_else(|| format!("unknown --color-support '{v}'"))?;
                }
            }
            "--cols" => {
                if let Some(v) = args.next() {
                    cols = v.parse()?;
                }
            }
            "--rows" => {
                if let Some(v) = args.next() {
                    rows = v.parse()?;
                }
            }
            "--svg" => {
                if let Some(v) = args.next() {
                    svg_out = Some(PathBuf::from(v));
                }
            }
            "--cells" => {
                if let Some(v) = args.next() {
                    cells_out = Some(PathBuf::from(v));
                }
            }
            "--head" => head = args.next(),
            "--demo-repo" => demo_repo_dir = args.next().map(PathBuf::from),
            "--list-scenes" => list_scenes = true,
            _ => {}
        }
    }

    if list_scenes {
        for s in SCENES {
            println!("{s}");
        }
        return Ok(());
    }

    if let Some(dir) = demo_repo_dir {
        demo_repo::create(&dir)?;
        println!("wrote demo repository: {}", dir.display());
        return Ok(());
    }

    let target = match head {
        Some(head) => DiffTarget::Range {
            base: PullRequestKey::from_head_ref(&head)
                .map(|pr| pr.base_ref())
                .unwrap_or_default(),
            head,
            name: None,
            part: glintdiff_core::review_scope::RangePart::All,
        },
        None => DiffTarget::BranchAndWorkingTree,
    };
    let ws = ReviewWorkspace::open(&repo, None, target)?;
    let scene_paths = scene_config_paths();
    // The two scenes of a start: the first frame, drawn before anything is listed, and the
    // change list before the line counts of its files have arrived.
    let starting = matches!(scene.as_str(), "starting" | "stats-pending");
    let mut model = if starting {
        AppModel::starting(
            &ws,
            AppConfig::default(),
            None,
            theme_spec,
            true,
            color_support,
            &scene_paths,
        )?
    } else {
        AppModel::from_workspace_with_theme(
            &ws,
            AppConfig::default(),
            None,
            theme_spec,
            true,
            color_support,
            &scene_paths,
        )?
    };

    // Times of comments read against a fixed clock, so a picture does not depend on when or
    // where it is drawn.
    model.clock = glintdiff_core::comment_time::sample_clock();
    // The `glintdiff queue` picker, drawn in place of the review.
    let mut picker: Option<QueuePicker> = None;

    match scene.as_str() {
        "split" => {
            model.diff_layout = DiffLayoutPref::SideBySide;
            model.inspector_open = false;
        }
        "unified" => {
            model.diff_layout = DiffLayoutPref::Unified;
            model.inspector_open = false;
        }
        "comment-refused" => {
            // A file the review does not change, read in its Source view: `c` is refused and
            // the status line says why.
            let unchanged = ws
                .list_repo_files()?
                .into_iter()
                .find(|p| !model.entries.iter().any(|e| &e.stat.path == p));
            if let Some(path) = unchanged {
                model.load_source_sync(&ws, &path, false)?;
            }
            model.inspector_open = false;
            model.focus = glintdiff_tui::FocusPane::Diff;
            let _ = update(&mut model, Msg::OpenCommentComposer);
        }
        "inspector" => {
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::AstSymbols;
        }
        "repo-commits" => {
            use glintdiff_core::history::{CommitLogQuery, CommitScope};
            model.enter_workspace_view(WorkspaceView::Repo);
            model.nav_scope = NavScope::AllFiles;
            model.repo_files = ws.list_repo_files()?;
            model.repo_files_loaded = true;
            model.rebuild_nav_rows();
            if let Some(path) = model
                .repo_files
                .iter()
                .find(|path| path.ends_with(".rs"))
                .cloned()
            {
                model.load_source_sync(&ws, &path, false)?;
            }
            model.history.sub_view = glintdiff_tui::NavSubView::Commits;
            let links = model.external.links.clone();
            let page = ws.commit_log(&CommitLogQuery::first(CommitScope::Head), None, &links)?;
            model.history.log.replace(page);
            // The second newest commit is usually a change with files worth showing.
            let index = model.history.log.len().saturating_sub(2);
            model.history.cursor = index;
            if let Some(oid) = model.history.log.get(index).map(|entry| entry.oid.clone()) {
                let detail = ws.commit_detail(&oid, &links)?;
                model.history.inspector =
                    Some(glintdiff_tui::history_view::CommitInspector::new(detail));
            }
            // The side panel shows the dossier of the file the pane last showed.
            if let Some(path) = model.shown_path().map(str::to_string) {
                let dossier = ws.file_dossier(&path, None, &links)?;
                model.file_dossier.path = Some(path);
                model.file_dossier.dossier = Some(dossier);
                glintdiff_tui::history_view::rebuild_file_info(&mut model);
            }
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::FileInfo;
            model.focus = glintdiff_tui::FocusPane::Diff;
            model.status_message = None;
        }
        "repo-branches" | "repo-browse-ref" => {
            model.enter_workspace_view(WorkspaceView::Repo);
            model.nav_scope = NavScope::AllFiles;
            model.focus = glintdiff_tui::FocusPane::Files;
            if scene == "repo-branches" {
                model.repo_files = ws.list_repo_files()?;
                model.repo_files_loaded = true;
                model.rebuild_nav_rows();
                if let Some(path) = model
                    .repo_files
                    .iter()
                    .find(|path| path.ends_with(".rs"))
                    .cloned()
                {
                    model.load_source_sync(&ws, &path, false)?;
                }
                model.worktrees = glintdiff_core::refs::sample_worktrees();
                model.worktrees_loading = false;
                model.branches = glintdiff_tui::branches_view::sample_pane();
                model.branches.rebuild(&model.worktrees);
                if let Some(position) = model.branches.rows.iter().position(|row| {
                    matches!(
                        row,
                        glintdiff_tui::branches_view::BranchRow::Ref(index)
                            if model
                                .branches
                                .refs
                                .rows
                                .get(*index)
                                .is_some_and(|entry| entry.short_name == "feat/repo-view")
                    )
                }) {
                    model.branches.cursor = position;
                }
                model.history.sub_view = glintdiff_tui::NavSubView::Branches;
            } else {
                // Browse a ref that is not the checked-out head: the tree and the Source view
                // then come from the object database, as they do for a reader who browses.
                let refs = glintdiff_core::refs::list_refs(&ws.git, REPO_BLAME_NOW)?;
                let browse = refs
                    .rows
                    .iter()
                    .find(|row| row.is_branch() && !row.is_head)
                    .or_else(|| refs.rows.iter().find(|row| row.is_tag()))
                    .and_then(glintdiff_core::refs::BrowseRef::of_entry)
                    .unwrap_or_else(|| {
                        glintdiff_core::refs::BrowseRef::new(
                            model.context.head_oid.clone().unwrap_or_default(),
                            "HEAD",
                        )
                    });
                model.views.memory_mut().browse_ref = Some(browse);
                let target = model.repo_target();
                model.repo_files = ws.git.list_repo_files(&ws.context, &target)?;
                model.repo_files_loaded = true;
                model.rebuild_nav_rows();
                if let Some(path) = model
                    .repo_files
                    .iter()
                    .find(|path| path.ends_with(".rs"))
                    .cloned()
                {
                    model.load_source_sync(&ws, &path, false)?;
                }
                // Browsing reads Repo View's Files sub-view, with the banner.
                model.history.sub_view = glintdiff_tui::NavSubView::Files;
            }
            model.status_message = None;
        }
        "repo-blame" => {
            model.enter_workspace_view(WorkspaceView::Repo);
            model.nav_scope = NavScope::AllFiles;
            model.repo_files = ws.list_repo_files()?;
            model.repo_files_loaded = true;
            model.rebuild_nav_rows();
            // The longest changed Rust file: enough lines for runs of one commit and the
            // working tree's own lines to both be in view.
            let path = model
                .entries
                .iter()
                .filter(|entry| {
                    entry.stat.path.ends_with(".rs")
                        && entry.stat.kind == glintdiff_core::git::FileChangeKind::Modified
                })
                .max_by_key(|entry| entry.stat.additions + entry.stat.deletions)
                .map(|entry| entry.stat.path.clone())
                .or_else(|| {
                    model
                        .repo_files
                        .iter()
                        .find(|path| path.ends_with(".rs"))
                        .cloned()
                });
            if let Some(path) = path {
                model.blame.shown = true;
                model.load_source_sync(&ws, &path, false)?;
                glintdiff_tui::blame_view::load_sync_at(&mut model, &ws, REPO_BLAME_NOW);
                let line = model
                    .blame
                    .file
                    .as_ref()
                    .map(|file| (file.first_line + 14).min(file.last_line()))
                    .unwrap_or(1);
                model.diff_cursor = line.saturating_sub(1) as usize;
                model.diff_scroll = line.saturating_sub(6) as usize;
                if let Some(pos) = model.nav_rows.iter().position(|row| {
                    matches!(row, glintdiff_tui::NavRow::RepoFile { path: p, .. } if p == &path)
                }) {
                    model.nav_cursor = pos;
                }
                let links = model.external.links.clone();
                if let Ok(dossier) = ws.file_dossier(&path, None, &links) {
                    model.file_dossier.path = Some(path.clone());
                    model.file_dossier.dossier = Some(dossier);
                    glintdiff_tui::history_view::rebuild_file_info(&mut model);
                }
            }
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::FileInfo;
            model.focus = glintdiff_tui::FocusPane::Diff;
            model.status_message = None;
        }
        "repo-view" | "repo-view-preview" | "repo-search" | "repo-references" | "find-in-file"
        | "tree-filters" => {
            model.enter_workspace_view(WorkspaceView::Repo);
            model.nav_scope = NavScope::AllFiles;
            let listed = ws.list_repo_files()?;
            model.repo_file_info =
                glintdiff_core::workspace_view::RepoFileInfo::classify(listed.clone(), &ws.attrs);
            model.repo_files = listed;
            model.repo_files_loaded = true;
            model.rebuild_nav_rows();
            // A changed source file shows the gutter; the preview scene shows a Markdown file
            // rendered in place of its text.
            let path = if scene == "repo-view-preview" {
                model
                    .repo_files
                    .iter()
                    .find(|path| path.ends_with(".md"))
                    .cloned()
                    .or_else(|| model.repo_files.first().cloned())
            } else {
                model
                    .entries
                    .iter()
                    .map(|entry| entry.stat.path.clone())
                    .find(|path| path.ends_with(".rs"))
                    .or_else(|| model.repo_files.first().cloned())
            };
            if let Some(path) = path {
                model.load_source_sync(&ws, &path, false)?;
                model.rebuild_nav_rows();
                if let Some(pos) = model.nav_rows.iter().position(|row| {
                    matches!(row, glintdiff_tui::NavRow::RepoFile { path: p, .. } if p == &path)
                }) {
                    model.nav_cursor = pos;
                }
                // Start on the first line the gutter marks, so the scene shows it.
                if let Some(first) = model
                    .source_gutter
                    .as_ref()
                    .and_then(|gutter| gutter.lines.iter().position(|line| line.is_marked()))
                {
                    model.diff_cursor = first;
                    model.diff_scroll = first.saturating_sub(4);
                }
            }
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::AstSymbols;
            model.focus = glintdiff_tui::FocusPane::Diff;
            if scene == "repo-view-preview" {
                let _ = update(&mut model, Msg::TogglePreview);
            }
            if matches!(
                scene.as_str(),
                "repo-search" | "repo-references" | "find-in-file" | "tree-filters"
            ) {
                model.status_message = None;
            }
            if scene == "repo-search" {
                model.open_repo_search();
                model.search = Some(finished_search(
                    SearchView::text(1, SearchQuery::new("SourceDiffGutter")),
                    312,
                ));
            }
            if scene == "repo-references" {
                model.overlay = glintdiff_tui::state::Overlay::References;
                model.search = Some(finished_search(
                    SearchView::references(
                        1,
                        "SourceDiffGutter",
                        Some(glintdiff_core::ast::AstLanguage::Rust),
                    ),
                    312,
                ));
            }
            if scene == "find-in-file" {
                let _ = update(&mut model, Msg::OpenFindInFile);
                if let Some(find) = &mut model.find {
                    find.query.text = "resolve".to_string();
                }
                model.recompute_find(true);
            }
            if scene == "tree-filters" {
                model.tree_filters.path = "workspace".to_string();
                model.tree_filters.language = Some("Rust".to_string());
                model.tree_filter_row = glintdiff_tui::state::TreeFilterRow::Language;
                model.rebuild_nav_rows();
                model.overlay = glintdiff_tui::state::Overlay::TreeFilters;
            }
            model.status_message = None;
        }
        "repo-code-mode-trust"
        | "repo-code-mode-trust-scrolled"
        | "repo-code-mode-trust-codex"
        | "repo-code-mode-trust-copilot"
        | "repo-code-mode-trust-claude" => {
            model.config.assistant.backend = glintdiff_core::config::AssistantBackend::Acp;
            // The question names the agent the command starts and what holds for it.
            model.config.assistant.acp.command = match scene.as_str() {
                "repo-code-mode-trust-codex" => "codex-acp",
                "repo-code-mode-trust-copilot" => "copilot --acp --stdio",
                "repo-code-mode-trust-claude" => "claude-agent-acp",
                _ => "opencode acp",
            }
            .to_string();
            model.config.assistant.allow_code_mode = true;
            model.enter_workspace_view(WorkspaceView::Repo);
            model.nav_scope = NavScope::AllFiles;
            model.repo_files = ws.list_repo_files()?;
            model.repo_files_loaded = true;
            model.rebuild_nav_rows();
            model.inspector_tab = glintdiff_core::workspace_view::InspectorTab::Assistant;
            model.overlay = glintdiff_tui::state::Overlay::CodeModeTrust {
                workdir: "/work/demo".into(),
                // Scrolled to the end: at a small terminal, the rest of the text and the
                // marker that there is more above.
                scroll: if scene == "repo-code-mode-trust-scrolled" {
                    usize::MAX
                } else {
                    0
                },
            };
        }
        "repo-code-mode-agent-note" => {
            // Code Mode asked for with headless Claude Code as the assistant: the AI tab says
            // what to pick instead and how to get to Settings.
            use glintdiff_core::assistant::code_mode::CodeModeRefusal;
            model.config.assistant.backend = glintdiff_core::config::AssistantBackend::ClaudeCode;
            model.config.assistant.allow_code_mode = true;
            model.enter_workspace_view(WorkspaceView::Repo);
            model.nav_scope = NavScope::AllFiles;
            model.repo_files = ws.list_repo_files()?;
            model.repo_files_loaded = true;
            model.rebuild_nav_rows();
            let _ = update(
                &mut model,
                Msg::CodeModeChecked(Some(CodeModeRefusal::Backend)),
            );
            model.status_message = None;
        }
        "repo-code-quick-actions" => {
            // Code Mode's question box with its quick actions, the first one selected.
            model.config.assistant.backend = glintdiff_core::config::AssistantBackend::Acp;
            model.config.assistant.acp.command = "claude-agent-acp".to_string();
            model.config.assistant.allow_code_mode = true;
            model.enter_workspace_view(WorkspaceView::Repo);
            model.nav_scope = NavScope::AllFiles;
            model.repo_files = ws.list_repo_files()?;
            model.repo_files_loaded = true;
            model.rebuild_nav_rows();
            let path = model
                .entries
                .iter()
                .map(|entry| entry.stat.path.clone())
                .find(|path| path.ends_with(".rs"))
                .or_else(|| model.repo_files.first().cloned())
                .unwrap_or_default();
            if !path.is_empty() {
                model.load_source_sync(&ws, &path, false)?;
                model.rebuild_nav_rows();
            }
            let _ = update(&mut model, Msg::CodeModeChecked(None));
            let _ = update(&mut model, Msg::OpenAssistantPrompt);
            let _ = update(&mut model, Msg::OverlayTab);
            model.status_message = None;
        }
        "repo-code-mode"
        | "repo-permission-prompt"
        | "repo-permission-as-sent"
        | "repo-permission-long"
        | "repo-permission-no-text"
        | "repo-permission-read"
        | "repo-permission-command"
        | "repo-permission-tool"
        | "repo-permission-not-ready" => {
            // Code Mode in Repo View's AI tab with a canned turn: nothing is started, no
            // trust is recorded, and no agent is asked.
            use glintdiff_core::assistant::code_mode::{PermissionKind, PermissionPrompt};
            use glintdiff_core::assistant::permission_change::sample::{Sample, change};
            use glintdiff_core::assistant::permission_request::sample::{command, tool};
            use glintdiff_core::assistant::{AssistantEvent, TurnSummary};
            model.config.assistant.backend = glintdiff_core::config::AssistantBackend::Acp;
            model.config.assistant.acp.command = "opencode acp".to_string();
            model.config.assistant.allow_code_mode = true;
            model.enter_workspace_view(WorkspaceView::Repo);
            model.nav_scope = NavScope::AllFiles;
            model.repo_files = ws.list_repo_files()?;
            model.repo_files_loaded = true;
            model.rebuild_nav_rows();
            let path = model
                .entries
                .iter()
                .map(|entry| entry.stat.path.clone())
                .find(|path| path.ends_with(".rs"))
                .or_else(|| model.repo_files.first().cloned())
                .unwrap_or_default();
            if !path.is_empty() {
                model.load_source_sync(&ws, &path, false)?;
                model.rebuild_nav_rows();
            }
            let _ = update(&mut model, Msg::CodeModeChecked(None));
            model.focus = glintdiff_tui::FocusPane::Inspector;
            model
                .code_assistant
                .begin_turn("Return an error instead of saturating.");
            let sample = match scene.as_str() {
                "repo-permission-as-sent" => Sample::AsSent,
                "repo-permission-long" => Sample::Long,
                "repo-permission-no-text" => Sample::NoText,
                _ => Sample::Placed,
            };
            let edit = |id: u64, title: String, targets: Vec<String>| PermissionPrompt {
                more: Vec::new(),
                change: Some(std::sync::Arc::new(change(sample, &path))),
                id,
                tool_call_id: format!("call-{id}"),
                kind: PermissionKind::Edit,
                title,
                files: targets.iter().map(std::path::PathBuf::from).collect(),
                targets,
                session_eligible: true,
            };
            // The file an agent asks before opening.
            let open = PermissionPrompt {
                kind: PermissionKind::Read,
                session_eligible: false,
                more: Vec::new(),
                change: None,
                ..edit(1, "read".to_string(), vec![".env.local".to_string()])
            };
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
                    "I will change `add` in {path} to return a `Result`."
                )),
                AssistantEvent::PermissionRequested(match scene.as_str() {
                    "repo-permission-read" => open,
                    "repo-permission-command" => command(1),
                    "repo-permission-tool" => tool(1),
                    _ => edit(1, format!("Edit {path}"), vec![path.clone()]),
                }),
            ];
            if scene == "repo-code-mode" {
                events.push(AssistantEvent::PermissionResolved {
                    id: 1,
                    decision: glintdiff_core::assistant::code_mode::PermissionDecision::AllowOnce,
                });
                events.push(AssistantEvent::TextDelta(
                    " Done: `add` now returns an error on overflow.".to_string(),
                ));
                events.push(AssistantEvent::FilesModified(1));
            }
            for event in events {
                let _ = update(&mut model, Msg::CodeEvent(event));
            }
            // The card has shown for long enough to be allowed.
            if scene != "repo-permission-not-ready" {
                use glintdiff_core::assistant::code_mode::{PERMISSION_ARMING, PermissionArming};
                let since = model.card_clock.now() - PERMISSION_ARMING;
                model.permission_arming = PermissionArming::shown_since(1, since);
            }
            if scene == "repo-code-mode" {
                let _ = update(
                    &mut model,
                    Msg::CodeFinished(Ok(TurnSummary {
                        files_modified: Some(1),
                        ..TurnSummary::default()
                    })),
                );
            }
        }
        "code-mode-request-away" | "code-mode-file-changed" => {
            // The agent goes on in Review View of its worktree: its request while the side
            // panel shows another tab, and the file on screen it changed. Nothing is started.
            use glintdiff_core::assistant::AssistantEvent;
            use glintdiff_core::assistant::code_mode::{
                CodeAgent, PermissionDecision, PermissionKind, PermissionPrompt,
            };
            use glintdiff_core::workspace_view::InspectorTab;
            model.config.assistant.backend = glintdiff_core::config::AssistantBackend::Acp;
            model.config.assistant.acp.command = "opencode acp".to_string();
            model.config.assistant.allow_code_mode = true;
            let _ = update(&mut model, Msg::CodeModeChecked(None));
            model.code_agent = Some(CodeAgent::Opencode);
            model
                .code_assistant
                .begin_turn("Return an error instead of saturating.");
            model.inspector_open = true;
            model.focus = glintdiff_tui::FocusPane::Diff;
            let path = model.shown_path().unwrap_or("src/lib.rs").to_string();
            let request = AssistantEvent::PermissionRequested(PermissionPrompt {
                id: 1,
                tool_call_id: "call-1".to_string(),
                kind: PermissionKind::Edit,
                title: format!("Edit {path}"),
                targets: vec![path.clone()],
                files: vec![path.clone().into()],
                session_eligible: true,
                more: Vec::new(),
                change: None,
            });
            if scene == "code-mode-request-away" {
                model.inspector_tab = InspectorTab::Comments;
                let _ = update(&mut model, Msg::CodeEvent(request));
            } else {
                model.inspector_tab = InspectorTab::Assistant;
                for event in [
                    AssistantEvent::ToolCallStarted {
                        id: "call-1".into(),
                        name: "edit".into(),
                        summary: format!("edit {path}"),
                    },
                    request,
                    AssistantEvent::PermissionResolved {
                        id: 1,
                        decision: PermissionDecision::AllowOnce,
                    },
                    AssistantEvent::ToolCallFinished {
                        id: "call-1".into(),
                        is_error: false,
                    },
                ] {
                    let _ = update(&mut model, Msg::CodeEvent(event));
                }
                model
                    .reading
                    .compared(&path, true, Some("opencode"), &model.code_assistant);
                model.dirty_banner = true;
            }
            model.status_message = None;
        }
        "symbols" | "symbols-filter" | "symbols-empty" => {
            // The outline of a whole file in Source view: the first file with enough symbols
            // to fill the list, or failing that the one with the most.
            let mut candidates: Vec<String> = model.focused_path.clone().into_iter().collect();
            candidates.extend(ws.list_repo_files()?.into_iter().take(SYMBOL_SCENE_FILES));
            let mut best: Option<(usize, &String)> = None;
            for path in &candidates {
                if model.load_source_sync(&ws, path, false).is_err() {
                    continue;
                }
                let count = model.source_symbols().len();
                if best.is_none_or(|(most, _)| count > most) {
                    best = Some((count, path));
                }
                if count >= SYMBOL_SCENE_ROWS {
                    break;
                }
            }
            if let Some((_, path)) = best {
                model.load_source_sync(&ws, path, false)?;
            }
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::AstSymbols;
            model.focus = glintdiff_tui::FocusPane::Inspector;
            // Jump to the third symbol, so the list marks where the reader is, then put the
            // keyboard back on the list.
            let _ = update(&mut model, Msg::MoveDown);
            let _ = update(&mut model, Msg::MoveDown);
            let name = model
                .symbols
                .selected()
                .map(|symbol| symbol.name.clone())
                .unwrap_or_default();
            let _ = update(&mut model, Msg::SelectOrActivate);
            model.focus = glintdiff_tui::FocusPane::Inspector;
            model.status_message = None;
            let query: String = match scene.as_str() {
                "symbols-filter" => name.chars().take(3).collect::<String>().to_lowercase(),
                "symbols-empty" => "no-such-symbol".to_string(),
                _ => String::new(),
            };
            if !query.is_empty() {
                let _ = update(&mut model, Msg::SymbolFilter(SymbolFilterMsg::Focus));
                for ch in query.chars() {
                    let _ = update(&mut model, Msg::SymbolFilter(SymbolFilterMsg::Char(ch)));
                }
            }
        }
        "comments" => {
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::Comments;
        }
        "comments-cursor" => {
            // Canned comments anchored in each way a heading can say, one of them on a file
            // that is not among the changes, with the cursor on the second.
            if let Some(focused) = &model.focused {
                let line = focused
                    .diff
                    .hunks
                    .first()
                    .and_then(|h| {
                        h.lines
                            .iter()
                            .filter(|l| l.kind != glintdiff_core::diff::DiffLineKind::Context)
                            .find_map(|l| l.new_line)
                    })
                    .unwrap_or(1);
                let comments =
                    glintdiff_core::store::sample_located_comments(&focused.stat.path, line);
                model.all_comments.splice(0..0, comments);
                model.refresh_comment_bodies();
            }
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::Comments;
            model.focus = glintdiff_tui::FocusPane::Inspector;
            model.inspector_cursor = 1;
        }
        "pr" => {
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::PrAndIssues;
        }
        // A sync of the pull request and its issues on its way, with a thread being resolved
        // on GitHub: the footer names the first and counts the other. `activity-static` is
        // the same with `[ui.animations] mode = "off"`, where the spinner stands still.
        "activity" | "activity-static" => {
            model.set_external(glintdiff_core::providers::sample_review_context());
            if scene == "activity-static" {
                model.config.ui.animations.mode = glintdiff_core::config::AnimationMode::Off;
                model.spin.animate = false;
            }
            let _ = update(&mut model, Msg::SyncExternal);
            model
                .thread_actions
                .start(glintdiff_core::thread_actions::PendingThreadAction {
                    thread_id: "PRRT_sample".to_string(),
                    action: glintdiff_core::thread_actions::ThreadAction::Resolve,
                });
        }
        "worktrees" | "worktrees-confirm" => {
            model.worktrees = glintdiff_core::refs::sample_worktrees();
            model.worktrees_loading = false;
            model.overlay = glintdiff_tui::Overlay::WorktreeSwitcher { selected: 1 };
            if scene == "worktrees-confirm" {
                // The question as the app reaches it: a switch while the assistant is still
                // answering.
                model.assistant.busy = true;
                let _ = update(&mut model, glintdiff_tui::Msg::MoveDown);
                let _ = update(&mut model, glintdiff_tui::Msg::OverlayConfirm);
            }
        }
        "issues" => {
            // A canned pull request and issue references, so the links can be inspected
            // without a synced repository: the primary issue under the cursor.
            model.set_external(glintdiff_core::providers::sample_review_context());
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::PrAndIssues;
            model.focus = glintdiff_tui::FocusPane::Inspector;
            model.inspector_cursor = 1;
        }
        "pr-description" | "pr-description-plain" => {
            // A canned pull request whose description is Markdown; the plain scene shows
            // what a description too large to format falls back to.
            let mut context = glintdiff_core::providers::sample_description_context();
            if scene == "pr-description-plain"
                && let Some(pr) = &mut context.pull_request
            {
                let filler = "A line of a description that is far too long to format.\n";
                let lines = glintdiff_core::description::MAX_DESCRIPTION_BYTES / filler.len();
                pr.body.push_str(&filler.repeat(lines + 1));
            }
            model.set_external(context);
            model.links.enabled = true;
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::PrAndIssues;
            model.focus = glintdiff_tui::FocusPane::Inspector;
        }
        "pr-alerts" => {
            // A canned pull request whose description holds the five kinds of alert.
            model.set_external(glintdiff_core::providers::sample_alerts_context());
            model.links.enabled = true;
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::PrAndIssues;
            model.focus = glintdiff_tui::FocusPane::Inspector;
        }
        "pr-threads" => {
            // A canned pull request with review threads whose bodies are Markdown.
            model.set_external(glintdiff_core::providers::sample_threads_context());
            model.links.enabled = true;
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::PrAndIssues;
            model.focus = glintdiff_tui::FocusPane::Inspector;
            model.inspector_cursor = 1;
        }
        "github-threads"
        | "comments-github"
        | "pr-discussion"
        | "thread-resolve-confirm"
        | "thread-reply" => {
            // The canned discussion of a pull request, its threads moved onto the file in the
            // pane: one on a changed line, a resolved one folded on the next, one on the file
            // as a whole and an outdated one, which has no line in the diff.
            let context = github_scene_context(&model);
            if let Some(pr) = &context.pull_request {
                model.clock = glintdiff_core::comment_time::Clock::fixed(pr.fetched_at);
            }
            model.set_external(context);
            model.links.enabled = true;
            match scene.as_str() {
                "github-threads" | "thread-resolve-confirm" | "thread-reply" => {
                    model.inspector_open = false;
                    model.focus = glintdiff_tui::FocusPane::Diff;
                    // The cursor on the first thread's card.
                    if let Some(at) = model.diff_rows.iter().position(|row| {
                        matches!(
                            row,
                            glintdiff_tui::state::DiffVisualRow::ThreadHeading { .. }
                        )
                    }) {
                        model.diff_cursor = at;
                        model.diff_scroll = at.saturating_sub(6);
                    }
                    // `R` on that card asks to resolve it; `c` writes a reply to it.
                    if scene == "thread-resolve-confirm" {
                        let _ = glintdiff_tui::state::update(
                            &mut model,
                            glintdiff_tui::state::Msg::ResolveSelectedComment,
                        );
                    } else if scene == "thread-reply" {
                        let _ = glintdiff_tui::state::update(
                            &mut model,
                            glintdiff_tui::state::Msg::OpenCommentComposer,
                        );
                        for ch in "Renamed it in the next commit, thanks!".chars() {
                            let _ = glintdiff_tui::state::update(
                                &mut model,
                                glintdiff_tui::state::Msg::OverlayChar(ch),
                            );
                        }
                    }
                }
                "comments-github" => {
                    model.inspector_open = true;
                    model.inspector_tab = InspectorTab::Comments;
                    model.focus = glintdiff_tui::FocusPane::Inspector;
                    // The cursor on the first thread from GitHub.
                    model.inspector_cursor = model.all_comments.len();
                }
                _ => {
                    model.inspector_open = true;
                    model.inspector_tab = InspectorTab::PrAndIssues;
                    model.focus = glintdiff_tui::FocusPane::Inspector;
                    // The cursor on the first entry of the discussion, which scrolls it in.
                    model.inspector_cursor = model
                        .pr_tab_items()
                        .iter()
                        .position(|item| {
                            matches!(item, glintdiff_tui::state::PrTabItem::Discussion(_))
                        })
                        .unwrap_or(1);
                }
            }
        }
        "overview-rail" => {
            // Multi-hunk diff showing overview rail marks beside the blue scroll thumb:
            // added, deleted (reviewed), changed (reviewed + unreviewed), comment, and GitHub
            // thread.
            let sample = glintdiff_core::overview_rail::sample::overview_rail_scene();
            let old_syn = glintdiff_core::ast::tokenize_lines(
                &sample.focused.stat.path,
                &sample.focused.blobs.old_text,
            );
            let new_syn = glintdiff_core::ast::tokenize_lines(
                &sample.focused.stat.path,
                &sample.focused.blobs.new_text,
            );
            model.diff_layout = DiffLayoutPref::SideBySide;
            model.inspector_open = false;
            model.focus = glintdiff_tui::FocusPane::Diff;
            model.all_comments = sample.focused.comments.clone();
            model.apply_loaded_file(sample.focused, old_syn, new_syn, false);
            model.set_external(sample.external);
            // Scroll to the middle hunk where our comment and GitHub thread sit.
            if let Some(at) = model.diff_rows.iter().position(|r| {
                matches!(
                    r,
                    glintdiff_tui::state::DiffVisualRow::HunkHeader { hunk_index, .. }
                        if *hunk_index == sample.focus_hunk
                )
            }) {
                model.diff_cursor = at;
                model.diff_scroll = at.saturating_sub(4);
            }
            model.status_message = None;
        }
        "overview-rail-source" => {
            // Source view of the same file with the real in-file find bar open so amber find
            // matches appear alongside diff hunks, reviewer comment, and GitHub thread marks.
            let sample = glintdiff_core::overview_rail::sample::overview_rail_scene();
            let path = sample.focused.stat.path.clone();
            let new_text = sample.focused.blobs.new_text.clone();
            let comments = sample.focused.comments.clone();
            let old_syn =
                glintdiff_core::ast::tokenize_lines(&path, &sample.focused.blobs.old_text);
            let new_syn = glintdiff_core::ast::tokenize_lines(&path, &new_text);
            model.inspector_open = false;
            model.focus = glintdiff_tui::FocusPane::Diff;
            model.all_comments = comments.clone();
            model.apply_loaded_file(sample.focused, old_syn, new_syn.clone(), false);
            model.set_external(sample.external);
            model.apply_loaded_source(
                glintdiff_core::SourceFileView {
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
                },
                new_syn,
            );
            let _ = update(&mut model, Msg::OpenFindInFile);
            if let Some(find) = &mut model.find {
                find.query.text = "saturating_mul".to_string();
            }
            model.recompute_find(true);
            model.diff_cursor = sample.comment_line.saturating_sub(1) as usize;
            model.diff_scroll = model.diff_cursor.saturating_sub(8);
            model.status_message = None;
        }
        "comments-markdown" => {
            // Canned comments whose bodies are Markdown, on the file in the pane: as a card
            // at the top of its diff and in the Comments tab.
            model.links.enabled = true;
            if let Some(focused) = &mut model.focused {
                let comments = glintdiff_core::store::sample_markdown_comments(&focused.stat.path);
                focused.comments.splice(0..0, comments.iter().cloned());
                model.all_comments.splice(0..0, comments);
            }
            model.rebuild_diff_rows();
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::Comments;
            model.focus = glintdiff_tui::FocusPane::Inspector;
            model.inspector_cursor = 0;
        }
        "publish" => {
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::PrAndIssues;
            let _ = update(&mut model, Msg::OpenPublishReview);
            let _ = update(&mut model, Msg::OverlayTab);
            for ch in "Looks great — tighten the clock skew check before merging.".chars() {
                let _ = update(&mut model, Msg::OverlayChar(ch));
            }
        }
        "publish-blocking" => {
            // The dialog as it opens on a review with a blocking comment among those it sends.
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::PrAndIssues;
            model.set_external(glintdiff_core::providers::sample_review_context());
            // One blocking comment (`blocker`) among the open ones.
            if let Some(path) = model.focused_path.clone() {
                let comments = glintdiff_core::store::sample_located_comments(&path, 1);
                model.all_comments.splice(0..0, comments);
            }
            let _ = update(&mut model, Msg::OpenPublishReview);
        }
        "composer-labels" => {
            // Two labels from the settings after the system labels, and one of them, which
            // blocks, picked by typing its prefix.
            use glintdiff_core::comment_labels::{CustomLabel, LabelIcon, LabelSet};
            model.comment_labels = LabelSet::with_custom([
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
            model.focus = glintdiff_tui::FocusPane::Diff;
            let _ = update(&mut model, Msg::MoveDown);
            let _ = update(&mut model, Msg::OpenCommentComposer);
            for ch in "security: The token is logged before it is checked.".chars() {
                let _ = update(&mut model, Msg::OverlayChar(ch));
            }
        }
        "comment-collapsed" => {
            // An open card, an addressed one folded as its state has it, and a resolved one
            // folded with a reply that came after it was resolved.
            if let Some(focused) = &mut model.focused {
                let comments = glintdiff_core::store::sample_folded_comments(&focused.stat.path);
                focused.comments.splice(0..0, comments.iter().cloned());
                model.all_comments.splice(0..0, comments);
            }
            model.refresh_comment_bodies();
            model.rebuild_diff_rows();
            model.inspector_open = false;
            model.focus = glintdiff_tui::FocusPane::Diff;
        }
        "comment-edited" | "comment-edit" => {
            // An edited comment and a published one on the file in the pane, as cards in its
            // diff and in the Comments tab; `comment-edit` opens the first in the composer.
            if let Some(focused) = &mut model.focused {
                let comments = glintdiff_core::store::sample_edit_comments(&focused.stat.path);
                focused.comments.splice(0..0, comments.iter().cloned());
                model.all_comments.splice(0..0, comments);
            }
            model.refresh_comment_bodies();
            model.rebuild_diff_rows();
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::Comments;
            model.focus = glintdiff_tui::FocusPane::Inspector;
            model.inspector_cursor = 0;
            if scene == "comment-edit" {
                let _ = update(&mut model, Msg::EditSelectedComment);
                for _ in 0.."on Retina.".len() {
                    let _ = update(&mut model, Msg::OverlayBackspace);
                }
                for ch in "on high-density screens.".chars() {
                    let _ = update(&mut model, Msg::OverlayChar(ch));
                }
            }
        }
        "composer" => {
            // The comment composer on the cursor line with the `Question` tag selected.
            model.focus = glintdiff_tui::FocusPane::Diff;
            let _ = update(&mut model, Msg::MoveDown);
            let _ = update(&mut model, Msg::OpenCommentComposer);
            let _ = update(&mut model, Msg::OverlayTab);
            for ch in "Why saturate instead of returning an error?".chars() {
                let _ = update(&mut model, Msg::OverlayChar(ch));
            }
        }
        "assistant" => {
            // A canned exchange so the tab can be inspected without calling a model.
            use glintdiff_core::assistant::AssistantEvent;
            model.config.assistant.backend = glintdiff_core::config::AssistantBackend::ClaudeCode;
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::Assistant;
            let path = model.focused_path.clone().unwrap_or_default();
            model.assistant.begin_turn("Is this change safe?");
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
                let _ = update(&mut model, Msg::AssistantEvent(event));
            }
            model.assistant.finish(None);
        }
        "assistant-answer" => {
            // An answer with one of each kind of Markdown a model writes.
            use glintdiff_core::assistant::{AssistantEvent, answer};
            model.config.assistant.backend = glintdiff_core::config::AssistantBackend::ClaudeCode;
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::Assistant;
            let path = model.focused_path.clone().unwrap_or_default();
            model.assistant.begin_turn("Is this change safe?");
            let event = AssistantEvent::TextDelta(answer::sample(&path));
            let _ = update(&mut model, Msg::AssistantEvent(event));
            let _ = update(&mut model, Msg::AssistantFinished(Ok(Default::default())));
        }
        "assistant-ask" => {
            // The question box with a quick action selected.
            model.config.assistant.backend = glintdiff_core::config::AssistantBackend::ClaudeCode;
            let _ = update(&mut model, Msg::OpenAssistantPrompt);
            let _ = update(&mut model, Msg::OverlayTab);
        }
        "assistant-settings" => {
            // Settings → Assistant with a backend that shows the full set of rows.
            let _ = update(&mut model, Msg::OpenSettings);
            let _ = update(&mut model, Msg::OverlayBackTab);
            let _ = update(&mut model, Msg::MoveRight);
            let _ = update(&mut model, Msg::MoveRight);
        }
        "assistant-acp" => {
            // Settings → Assistant with the ACP backend and the opencode preset picked.
            let _ = update(&mut model, Msg::OpenSettings);
            let _ = update(&mut model, Msg::OverlayBackTab);
            for _ in 0..4 {
                let _ = update(&mut model, Msg::MoveRight);
            }
            let _ = update(&mut model, Msg::MoveDown);
            let _ = update(&mut model, Msg::MoveRight);
            let _ = update(&mut model, Msg::MoveRight);
        }
        "themes" => {
            let _ = update(&mut model, Msg::OpenThemePicker);
        }
        "peek" => {
            if let Some(focused) = model.focused.clone() {
                let stats: Vec<_> = model.entries.iter().map(|e| e.stat.clone()).collect();
                let (side, line_opt) = model.current_cursor_line();
                if let Ok((_, matches)) = ws.resolve_definitions(
                    glintdiff_core::nav::NavSource::Focused(&focused),
                    &stats,
                    line_opt.unwrap_or(1),
                    None,
                    side,
                ) && let Some(first) = matches.first()
                    && let Ok(snippet) = ws.load_peek_snippet(
                        glintdiff_core::nav::NavSource::Focused(&focused),
                        first,
                        5,
                        14,
                    )
                {
                    model.overlay = glintdiff_tui::Overlay::DefinitionPeek {
                        snippet: Box::new(snippet),
                        scroll: 0,
                    };
                } else if let Some(sym) = focused.changed_symbols.first() {
                    let target = glintdiff_core::nav::DefinitionMatch {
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
                        side: glintdiff_core::store::DiffSide::New,
                        score: 800,
                    };
                    if let Ok(snippet) = ws.load_peek_snippet(
                        glintdiff_core::nav::NavSource::Focused(&focused),
                        &target,
                        5,
                        14,
                    ) {
                        model.overlay = glintdiff_tui::Overlay::DefinitionPeek {
                            snippet: Box::new(snippet),
                            scroll: 0,
                        };
                    }
                }
            }
        }
        "settings" => {
            let _ = update(&mut model, Msg::OpenSettings);
        }
        "settings-changes" => {
            // Saved customisations (Modified) plus edits made in the dialog (Unsaved).
            model.config.ui.fonts.code.family = "JetBrains Mono".to_string();
            model.config.ui.fonts.interface.size = 13.5;
            model.config.diff.side_by_side_min_cols = 140;
            let _ = update(&mut model, Msg::OpenSettings);
            // Appearance: past the 2 Theme & Window rows and Code font to Code size.
            let _ = update(&mut model, Msg::OverlayTab);
            for _ in 0..3 {
                let _ = update(&mut model, Msg::MoveDown);
            }
            for _ in 0..4 {
                let _ = update(&mut model, Msg::MoveRight);
            }
            let _ = update(&mut model, Msg::MoveDown);
            let _ = update(&mut model, Msg::MoveRight);
            for _ in 0..4 {
                let _ = update(&mut model, Msg::MoveDown);
            }
            let _ = update(&mut model, Msg::SettingsResetField);
        }
        "settings-code-mode" | "settings-code-mode-refused" => {
            // Settings → Review Assistant: the Code Mode switch and the trusted worktrees. The
            // rows are set here, so no trust file is read. "refused" has an assistant without
            // Code Mode, and no worktree trusted.
            let refused = scene == "settings-code-mode-refused";
            model.config.assistant.backend = if refused {
                glintdiff_core::config::AssistantBackend::ClaudeCode
            } else {
                glintdiff_core::config::AssistantBackend::Acp
            };
            model.config.assistant.acp.command = "opencode acp".to_string();
            model.config.assistant.allow_code_mode = !refused;
            let _ = update(&mut model, Msg::OpenAssistantSettings);
            if let glintdiff_tui::Overlay::Settings(settings) = &mut model.overlay {
                settings.set_trusted(if refused {
                    glintdiff_core::trusted_worktrees::TrustedList::none()
                } else {
                    glintdiff_core::trusted_worktrees::TrustedList::sample()
                });
            }
            // The cursor: on the switch, or on the first trusted worktree.
            for _ in 0..if refused { 4 } else { 6 } {
                let _ = update(&mut model, Msg::MoveDown);
            }
        }
        "settings-patterns" => {
            // Settings → Issue Tracker Patterns. The rows are set here instead of being read
            // from the repository, so the scene shows the same patterns anywhere and never
            // writes to the review database.
            use glintdiff_core::autolink_settings::{
                NoticeKind, PatternForm, PatternNotice, PatternScope,
            };
            use glintdiff_core::autolinks::Autolink;
            let pattern = |prefix: &str, template: &str, alphanumeric| Autolink {
                key_prefix: prefix.to_string(),
                url_template: template.to_string(),
                is_alphanumeric: alphanumeric,
            };
            let _ = update(&mut model, Msg::OpenSettings);
            let _ = update(&mut model, Msg::OverlayBackTab);
            let _ = update(&mut model, Msg::OverlayBackTab);
            if let glintdiff_tui::Overlay::Settings(settings) = &mut model.overlay {
                settings.patterns = PatternForm::new(vec![
                    pattern("PROJ-", "https://jira.example.com/browse/PROJ-<num>", false),
                    pattern("DOC-", "ftp://docs.example.com/<num>", true),
                    pattern("TICKET-", "https://tickets.example.com/t/<num>", true),
                ]);
                settings.patterns.scope = PatternScope {
                    repository: "acme/widgets".to_string(),
                    github: Some("acme/widgets".to_string()),
                };
                settings.patterns.notice = Some(PatternNotice {
                    text: "Imported 2 patterns from acme/widgets on GitHub: 1 added, 1 updated, \
                           0 unchanged."
                        .to_string(),
                    kind: NoticeKind::Changed,
                });
            }
        }
        "settings-comment-labels" => {
            // Settings → Comment Labels: praise is saved, security is being added (with the
            // flag icon, blocking), so the list shows as an unsaved change.
            use glintdiff_core::comment_labels::{CustomLabel, LabelIcon, LabelSet};
            model.config.comments.labels = LabelSet::with_custom([CustomLabel {
                name: "praise".to_string(),
                icon: LabelIcon::Star,
                blocking: false,
            }])
            .to_config();
            model.comment_labels = model.config.comments.labels();
            let _ = update(&mut model, Msg::OpenSettings);
            for _ in 0..2 {
                let _ = update(&mut model, Msg::OverlayTab);
            }
            for _ in 0..6 {
                let _ = update(&mut model, Msg::MoveDown);
            }
            let _ = update(&mut model, Msg::OverlayConfirm);
            for ch in "security".chars() {
                let _ = update(&mut model, Msg::OverlayChar(ch));
            }
            let _ = update(&mut model, Msg::OverlayConfirm);
            let _ = update(&mut model, Msg::MoveLeft);
            let _ = update(&mut model, Msg::SettingsToggleBlocking);
        }
        "settings-queue-views" => {
            // Settings → Review Queue: the built-in views, and a view being added whose
            // query names a qualifier that does not exist, marked in the prompt.
            let _ = update(&mut model, Msg::OpenSettings);
            while !matches!(
                &model.overlay,
                glintdiff_tui::state::Overlay::Settings(st)
                    if st.section == glintdiff_tui::SettingsSection::QueueViews
            ) {
                let _ = update(&mut model, Msg::OverlayTab);
            }
            // Past the queue's switch and refresh age.
            for _ in 0..7 {
                let _ = update(&mut model, Msg::MoveDown);
            }
            let _ = update(&mut model, Msg::OverlayConfirm);
            for ch in "Security".chars() {
                let _ = update(&mut model, Msg::OverlayChar(ch));
            }
            let _ = update(&mut model, Msg::OverlayConfirm);
            for ch in "org:acme milestone:q4 label:security".chars() {
                let _ = update(&mut model, Msg::OverlayChar(ch));
            }
        }
        "settings-home-view" => {
            // Settings → Review Queue, at the view Home opens on, changed to Re-review.
            let _ = update(&mut model, Msg::OpenSettings);
            while !matches!(
                &model.overlay,
                glintdiff_tui::state::Overlay::Settings(st)
                    if st.section == glintdiff_tui::SettingsSection::QueueViews
            ) {
                let _ = update(&mut model, Msg::OverlayTab);
            }
            // The queue's switch and refresh age, six built-in views, Add and Restore, then
            // the view.
            for _ in 0..10 {
                let _ = update(&mut model, Msg::MoveDown);
            }
            let _ = update(&mut model, Msg::MoveRight);
            let _ = update(&mut model, Msg::MoveRight);
        }
        "fonts" => {
            let _ = update(&mut model, Msg::OpenSettings);
            // Focus the first row of the Fonts subsection under Appearance.
            let _ = update(&mut model, Msg::OverlayTab);
            for _ in 0..2 {
                let _ = update(&mut model, Msg::MoveDown);
            }
        }
        "help" => {
            let _ = update(&mut model, Msg::ToggleHelp);
        }
        "about"
        | "about-update"
        | "about-no-stable-release"
        | "about-credits"
        | "about-diagnostics" => {
            // A terminal a reviewer would see this in, so the diagnostics name real
            // capabilities; the picture itself never reads the environment.
            model.terminal_term = Some("xterm-ghostty".to_string());
            model.preview.graphics = Some(glintdiff_tui::graphics::GraphicsProtocol::Kitty);
            if scene == "about-update" {
                model.update_status = glintdiff_core::updates::sample::available_status(
                    glintdiff_core::updates::UpdateProduct::Cli,
                );
            }
            if scene == "about-no-stable-release" {
                model.update_status = glintdiff_core::updates::sample::no_stable_release_status();
            }
            let _ = update(&mut model, Msg::OpenAbout);
            model.about.settle();
            model.about.tab = match scene.as_str() {
                "about-credits" => glintdiff_core::about::AboutTab::Credits,
                "about-diagnostics" => glintdiff_core::about::AboutTab::Diagnostics,
                _ => glintdiff_core::about::AboutTab::About,
            };
        }
        "crash-notice" | "crash-report" => {
            model.crash = Some(glintdiff_core::crash::scene_notice(
                glintdiff_tui::CRASH_APP,
            ));
            if scene == "crash-report" {
                let _ = update(&mut model, Msg::OpenCrashReport);
            }
        }
        "starting" => {}
        "stats-pending" => {
            // The list arrives without stats and the first file is loaded; the answer with
            // the stats is left out.
            let (entries, summary) = ws.load_change_list()?;
            model.reload_seq += 1;
            let seq = model.reload_seq;
            let effects = update(
                &mut model,
                Msg::WorkerReloaded {
                    seq,
                    context: Box::new(ws.context.clone()),
                    session_id: ws.session.id,
                    entries,
                    summary,
                    all_comments: ws.store.list_comments(ws.session.id, None)?,
                    external: Box::new(ws.load_cached_external_context().unwrap_or_default()),
                },
            );
            for effect in effects {
                if let glintdiff_tui::Effect::RequestLoadFile { stat, allow_large } = effect {
                    let focused = ws.load_focused_file(&stat, &model.diff_opts, allow_large)?;
                    let old_syntax = glintdiff_core::ast::tokenize_lines(
                        &focused.stat.path,
                        &focused.blobs.old_text,
                    );
                    let new_syntax = glintdiff_core::ast::tokenize_lines(
                        &focused.stat.path,
                        &focused.blobs.new_text,
                    );
                    let seq = model.file_seq;
                    let _ = update(
                        &mut model,
                        Msg::WorkerFileLoaded {
                            seq,
                            focused: Box::new(focused),
                            old_syntax,
                            new_syntax,
                            behind: false,
                        },
                    );
                }
            }
        }
        "preview-markdown" => {
            // The repository's README (or its first Markdown file), rendered.
            let files = ws.list_repo_files()?;
            let is_markdown = |p: &&String| {
                glintdiff_core::preview::classify(p, None)
                    == Some(glintdiff_core::preview::PreviewKind::Markdown)
            };
            let target = files
                .iter()
                .find(|p| p.eq_ignore_ascii_case("README.md"))
                .or_else(|| files.iter().find(is_markdown));
            if let Some(path) = target {
                model.load_source_sync(&ws, path, false)?;
                let _ = update(&mut model, Msg::TogglePreview);
            }
        }
        "preview-front-matter" => {
            // A Markdown file that opens with front matter, rendered: one named for it
            // (`front-matter.md` in a scratch repository), else an agent skill.
            let files = ws.list_repo_files()?;
            let is_markdown = |p: &&String| {
                glintdiff_core::preview::classify(p, None)
                    == Some(glintdiff_core::preview::PreviewKind::Markdown)
            };
            let target = files
                .iter()
                .filter(is_markdown)
                .find(|p| p.contains("front-matter"))
                .or_else(|| files.iter().find(|p| p.ends_with("SKILL.md")));
            if let Some(path) = target {
                model.load_source_sync(&ws, path, false)?;
                let _ = update(&mut model, Msg::TogglePreview);
            }
        }
        "preview-alerts" => {
            // A Markdown file with the five kinds of alert, rendered: one named for them
            // (the sample document of the core tests, in this repository).
            let files = ws.list_repo_files()?;
            let target = files.iter().find(|p| {
                p.contains("alerts")
                    && glintdiff_core::preview::classify(p, None)
                        == Some(glintdiff_core::preview::PreviewKind::Markdown)
            });
            if let Some(path) = target {
                model.load_source_sync(&ws, path, false)?;
                let _ = update(&mut model, Msg::TogglePreview);
            }
        }
        "preview-html" => {
            // An inert HTML document rendered in Preview mode using the built-in neutral sample
            // so headings, lists, links, image alt text, quotes, tables and code blocks are all
            // visible regardless of what minimal `.html` assets exist in the repository.
            model.inspector_open = false;
            model.focus = glintdiff_tui::state::FocusPane::Diff;
            let sample = glintdiff_core::preview_html::SAMPLE_HTML_PREVIEW;
            let bytes = sample.as_bytes().to_vec();
            let preview = glintdiff_core::preview::inspect_blob(
                "docs/release-report.html",
                Some(&bytes),
                bytes.len() as u64,
                false,
            );
            model.apply_loaded_source(
                glintdiff_core::SourceFileView {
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
                },
                Vec::new(),
            );
            if !model.preview.active {
                let _ = update(&mut model, Msg::TogglePreview);
            }
        }
        "preview-csv" => {
            // A wide CSV dataset rendered as an aligned table in Preview mode.
            model.inspector_open = false;
            model.focus = glintdiff_tui::state::FocusPane::Diff;
            let sample = glintdiff_core::preview_table::SAMPLE_CSV_PREVIEW;
            let bytes = sample.as_bytes().to_vec();
            let preview = glintdiff_core::preview::inspect_blob(
                "data/service-metrics.csv",
                Some(&bytes),
                bytes.len() as u64,
                false,
            );
            model.apply_loaded_source(
                glintdiff_core::SourceFileView {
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
                },
                Vec::new(),
            );
            if !model.preview.active {
                let _ = update(&mut model, Msg::TogglePreview);
            }
        }
        "preview-image" => {
            // A headless frame has no graphics protocol: this is the placeholder a terminal
            // without one shows, with the image's format, pixel size and byte size.
            let files = ws.list_repo_files()?;
            let is_image = |p: &&String| {
                matches!(
                    glintdiff_core::preview::classify(p, None),
                    Some(glintdiff_core::preview::PreviewKind::Image(_))
                )
            };
            if let Some(path) = files.iter().find(is_image) {
                model.load_source_sync(&ws, path, false)?;
            }
        }
        "preview-avif" | "preview-jxl" | "preview-exr" => {
            use glintdiff_core::FocusedFileView;
            use glintdiff_core::diff::FileDiff;
            use glintdiff_core::git::{FileBlobs, FileChangeKind, FileChangeStat};
            use glintdiff_core::preview::{DiffPreview, inspect_blob, sample};
            use glintdiff_core::store::{DerivedStatus, FileHunkProgress};
            use glintdiff_tui::graphics::GraphicsProtocol;
            use glintdiff_tui::preview::{CompareMode, ImageKey, image_source, prepare};

            model.inspector_open = false;
            model.preview.graphics = Some(GraphicsProtocol::Kitty);
            let (path, old_bytes, new_bytes) = match scene.as_str() {
                "preview-avif" => (
                    "assets/banner.avif",
                    sample::AVIF_OLD.to_vec(),
                    sample::AVIF_NEW.to_vec(),
                ),
                "preview-jxl" => (
                    "assets/palette.jxl",
                    sample::JXL_RGB_3X2.to_vec(),
                    sample::JXL_SPLIT_8X8.to_vec(),
                ),
                _ => {
                    let (old, new) = sample::exr_pair();
                    ("assets/lighting.exr", old, new)
                }
            };
            let old_size = old_bytes.len() as u64;
            let new_size = new_bytes.len() as u64;
            let preview = DiffPreview {
                old: inspect_blob(path, Some(&old_bytes), old_size, false),
                new: inspect_blob(path, Some(&new_bytes), new_size, false),
            };
            let focused = FocusedFileView {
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
                    whole: None,
                    before_part: Default::default(),
                    old_mode: 0,
                    new_mode: 0,
                    clean_merges: Vec::new(),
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
                symbols: Vec::new(),
                changed_symbols: Vec::new(),
                file_status: DerivedStatus::Unreviewed,
                shown_reviewed: false,
                comments: Vec::new(),
                preview,
            };
            model.preview.compare = CompareMode::Difference;
            model.apply_loaded_file(focused, Vec::new(), Vec::new(), false);
            model.focus = glintdiff_tui::FocusPane::Diff;

            // Warm one layout pass and prepare the real pixel-difference image synchronously so
            // the headless frame shows the computed pixel-diff stats (for JXL and EXR).
            if model.preview.active {
                let mut probe = Terminal::new(TestBackend::new(cols, rows))?;
                probe.draw(|f| render(&mut model, f))?;
                let generation = model.preview.generation;
                for slot in model.preview.image_slots.clone() {
                    if let Some(source) = image_source(&model, slot.picture) {
                        let key = ImageKey {
                            generation,
                            picture: slot.picture,
                            columns: slot.area.width,
                            rows: slot.area.height,
                        };
                        let prepared = prepare(
                            source,
                            slot.area.width,
                            slot.area.height,
                            None,
                            GraphicsProtocol::Kitty,
                            [0, 0, 0],
                        );
                        model.preview.prepared.insert(key, prepared);
                    }
                }
            }
        }
        "binary-comments" | "preview-comments" => {
            // A changed binary file with its comments under the notice, and a changed image
            // in Preview mode, which shows the picture only and says that the file has
            // comments. A file with stored comments when there is one, else the first, with
            // canned comments so they can be inspected without writing any.
            let preview = scene == "preview-comments";
            model.inspector_open = false;
            if preview {
                // A headless frame draws no picture: the areas kept for them say so.
                model.preview.graphics = Some(glintdiff_tui::graphics::GraphicsProtocol::Kitty);
            }
            let is_image = |p: &str| {
                matches!(
                    glintdiff_core::preview::classify(p, None),
                    Some(glintdiff_core::preview::PreviewKind::Image(_))
                )
            };
            let mut candidates: Vec<_> = model
                .entries
                .iter()
                .filter(|e| e.stat.is_binary && (!preview || is_image(&e.stat.path)))
                .map(|e| (e.open_comments + e.addressed_comments == 0, e.stat.clone()))
                .collect();
            candidates.sort_by(|a, b| (a.0, &a.1.path).cmp(&(b.0, &b.1.path)));
            for (_, stat) in candidates {
                let mut focused = ws.load_focused_file(&stat, &model.diff_opts, false)?;
                if focused.comments.is_empty() {
                    focused.comments = glintdiff_core::store::sample_file_comments(&stat.path);
                }
                model.apply_loaded_file(focused, Vec::new(), Vec::new(), false);
                if !preview {
                    model.preview.active = false;
                }
                // An image that cannot be drawn has no preview: the next one may have.
                if model.preview.active == preview {
                    break;
                }
            }
            model.focus = glintdiff_tui::FocusPane::Diff;
        }
        "compare-flip" | "compare-difference" => {
            // A changed image with an old and a new picture, compared in one of the ways a
            // terminal has: the two in the same cells one at a time, or the pixels that
            // differ. A headless frame draws no picture; the frame shows what is around it.
            use glintdiff_tui::preview::CompareMode;
            model.inspector_open = false;
            model.preview.graphics = Some(glintdiff_tui::graphics::GraphicsProtocol::Kitty);
            model.preview.compare = if scene == "compare-flip" {
                CompareMode::Flip
            } else {
                CompareMode::Difference
            };
            let binaries: Vec<_> = model
                .entries
                .iter()
                .filter(|e| e.stat.is_binary)
                .map(|e| e.stat.clone())
                .collect();
            for stat in binaries {
                let focused = ws.load_focused_file(&stat, &model.diff_opts, false)?;
                if focused.preview.is_comparable() {
                    model.apply_loaded_file(focused, Vec::new(), Vec::new(), false);
                    break;
                }
            }
            model.focus = glintdiff_tui::FocusPane::Diff;
        }
        "submodule" => {
            // The first row with a submodule pointer change, in a review that has one: a
            // scratch repository with a staged pointer (`git update-index --add --cacheinfo
            // 160000,<commit>,<path>`) is enough, no submodule needs cloning.
            model.inspector_open = false;
            let row_of = |pointer_only: bool| {
                model.nav_rows.iter().position(|row| match row {
                    glintdiff_tui::NavRow::File { entry_idx, .. } => {
                        let stat = &model.entries[*entry_idx].stat;
                        stat.submodule.is_some() && (stat.is_submodule() || !pointer_only)
                    }
                    _ => false,
                })
            };
            let row = row_of(true).or_else(|| row_of(false));
            if let Some(row) = row {
                model.nav_cursor = row;
                if let Some(entry) = model.selected_entry().cloned() {
                    let focused = ws.load_focused_file(&entry.stat, &model.diff_opts, false)?;
                    model.apply_loaded_file(focused, Vec::new(), Vec::new(), false);
                }
            }
        }
        "open-pr" | "open-pr-fetching" | "open-pr-error" => {
            let _ = update(&mut model, Msg::OpenPullRequestPrompt);
            for ch in "acme/app#128".chars() {
                let _ = update(&mut model, Msg::OverlayChar(ch));
            }
            if scene != "open-pr" {
                // The fetch itself is the runtime's: a headless frame only shows its states.
                let _ = update(&mut model, Msg::OverlayConfirm);
            }
            if scene == "open-pr-error" {
                let message = "Pull request acme/app#128 belongs to acme/app, but this \
                               repository is github.com/niklasfp/glintdiff (remote 'origin'). \
                               Open it from a clone of acme/app, or add that repository as a \
                               Git remote here.";
                let _ = update(
                    &mut model,
                    Msg::PullRequestOpened(Box::new(Err(message.to_string()))),
                );
            }
        }
        "queue"
        | "queue-off"
        | "queue-empty"
        | "queue-rate-limited"
        | "queue-signed-out"
        | "queue-confirm"
        | "queue-picker"
        | "queue-save-view"
        | "queue-filters"
        | "queue-filter-typing"
        | "queue-filter-mistake"
        | "queue-local-first"
        | "queue-snooze"
        | "queue-snoozed"
        | "queue-next"
        | "queue-enriching"
        | "queue-detail"
        | "queue-detail-narrow"
        | "queue-detail-loading"
        | "queue-detail-uncloned" => {
            // The sample queue both apps draw: the rows a run would have listed, never a
            // request. Opening the overlay asks for runs that a headless frame does not start.
            let state = match scene.as_str() {
                "queue-empty" => SampleQueue::Empty,
                "queue-rate-limited" => SampleQueue::RateLimited,
                "queue-signed-out" => SampleQueue::SignedOut,
                "queue-enriching" => SampleQueue::Enriching,
                "queue-local-first" | "queue-snooze" | "queue-snoozed" | "queue-next" => {
                    SampleQueue::LocalFirst
                }
                _ => SampleQueue::Rows,
            };
            model.config.review_queue.enabled = scene != "queue-off";
            let mut panel = QueuePanel::new(sample_queue(state), &model.config.review_queue);
            panel.clock = sample_clock();
            // The details of the rows as their host would have answered, or still on their
            // way: never a request.
            let rows: Vec<_> = panel.rows().iter().map(|shown| shown.row.clone()).collect();
            panel.details = sample_details(rows.iter(), scene == "queue-detail-loading");
            if scene == "queue-picker" {
                picker = Some(QueuePicker::new(
                    panel,
                    model.config.clone(),
                    model.tui_theme.clone(),
                ));
            } else {
                model.queue = panel;
                let _ = update(&mut model, Msg::OpenReviewQueue);
            }
            match scene.as_str() {
                // The filter narrows Needs review to what passes CI, and S asks for the name
                // of the view that keeps it.
                "queue-save-view" => {
                    for ch in "ci:passing".chars() {
                        let _ = update(&mut model, Msg::Queue(QueueMsg::FilterChar(ch)));
                    }
                    let _ = update(&mut model, Msg::Queue(QueueMsg::FilterDone));
                    let _ = update(&mut model, Msg::Queue(QueueMsg::SaveViewStart));
                    for ch in "Passing CI".chars() {
                        let _ = update(&mut model, Msg::Queue(QueueMsg::SaveViewChar(ch)));
                    }
                }
                // `?`: every filter there is. Then a value that is typed, and one that is none.
                "queue-filters" => {
                    let _ = update(&mut model, Msg::Queue(QueueMsg::FilterList));
                }
                "queue-filter-typing" | "queue-filter-mistake" => {
                    let _ = update(&mut model, Msg::Queue(QueueMsg::FilterFocus));
                    let text = match scene.as_str() {
                        "queue-filter-typing" => "ci:failing repo:",
                        _ => "repo:acme/app ci:failed ",
                    };
                    for ch in text.chars() {
                        let _ = update(&mut model, Msg::Queue(QueueMsg::FilterChar(ch)));
                    }
                }
                // A pull request of a repository with no clone here.
                "queue-detail-uncloned" => {
                    let at = model
                        .queue
                        .rows()
                        .iter()
                        .position(|shown| shown.row.item.key.label() == "acme/infra #77");
                    if let Some(at) = at {
                        let _ = update(&mut model, Msg::Queue(QueueMsg::ClickRow(at)));
                    }
                }
                // `z` on the first row: the question how long.
                "queue-snooze" => {
                    let _ = update(&mut model, Msg::Queue(QueueMsg::Snooze));
                }
                // The Snoozed view, the last of the built-in views.
                "queue-snoozed" => {
                    let last = model.queue.views.len().saturating_sub(1);
                    let _ = update(&mut model, Msg::Queue(QueueMsg::SelectView(last)));
                }
                // A review of `acme/app #412`, opened from Needs review, was published; `N`
                // goes on to the next row that has a clone.
                "queue-next" => {
                    let _ = update(&mut model, Msg::Queue(QueueMsg::Close));
                    let first = model
                        .queue
                        .rows()
                        .first()
                        .map(|row| row.row.item.key.clone());
                    if let Some(key) = first
                        && let Some(review) = PullRequestKey::from_target(&model.target)
                    {
                        model
                            .queue
                            .opened(key, review, model.context.workdir.clone());
                    }
                    let _ = update(&mut model, Msg::NextInReviewQueue);
                }
                _ => {}
            }
            if scene == "queue-confirm" {
                // A row of another repository, opened while the assistant still writes.
                model.assistant.busy = true;
                let _ = update(&mut model, Msg::Queue(QueueMsg::Activate));
                if let Some(key) = model.queue.looking_up.clone() {
                    let clone = Some(PathBuf::from("/work/acme-app"));
                    let _ = update(
                        &mut model,
                        Msg::Queue(QueueMsg::Found {
                            key,
                            clone,
                            recent: true,
                        }),
                    );
                }
            }
        }
        "link-card-pr" | "link-card-issue" | "link-card-loading" | "link-card-offline" => {
            // The PR & Jira tab of the canned review; the card goes on after the first frame,
            // under the link it is for.
            model.set_external(glintdiff_core::providers::sample_review_context());
            model.inspector_open = true;
            model.inspector_tab = InspectorTab::PrAndIssues;
            model.focus = glintdiff_tui::FocusPane::Inspector;
        }
        other => {
            return Err(format!("unknown scene '{other}' (use --list-scenes)").into());
        }
    }

    let backend = TestBackend::new(cols, rows);
    let mut terminal = Terminal::new(backend)?;
    match &picker {
        Some(picker) => {
            terminal.draw(|frame| glintdiff_tui::queue_picker::render(picker, frame))?;
        }
        None => {
            terminal.draw(|frame| render(&mut model, frame))?;
        }
    }
    if let Some(which) = scene.strip_prefix("link-card-") {
        use glintdiff_core::link_preview::sample::{SampleCard, previews};
        let which = match which {
            "pr" => SampleCard::PullRequest,
            "issue" => SampleCard::Issue,
            "loading" => SampleCard::Loading,
            _ => SampleCard::Offline,
        };
        let (previews, _) = previews(which);
        let url = previews
            .hovered()
            .map(|t| t.url.clone())
            .unwrap_or_default();
        model.link_card.at = model
            .links
            .frame
            .iter()
            .find(|link| link.url == url)
            .map(|link| (link.x, link.y));
        model.link_card.previews = previews;
        terminal.draw(|frame| render(&mut model, frame))?;
    }
    if scene.starts_with("compare-") {
        // The worker's answers for the pictures that frame asked for: what comparing them
        // found is part of the next frame.
        use glintdiff_tui::preview::{ImageKey, image_source, prepare};
        for slot in model.preview.image_slots.clone() {
            let key = ImageKey {
                generation: model.preview.generation,
                picture: slot.picture,
                columns: slot.area.width,
                rows: slot.area.height,
            };
            if let Some(source) = image_source(&model, slot.picture) {
                let protocol = glintdiff_tui::graphics::GraphicsProtocol::Kitty;
                let result = prepare(source, key.columns, key.rows, None, protocol, [0, 0, 0]);
                let _ = update(&mut model, Msg::WorkerImagePrepared { key, result });
            }
        }
        terminal.draw(|frame| render(&mut model, frame))?;
    }
    let buf = terminal.backend().buffer();

    let title = format!(
        "glintdiff — {} ({scene} · {})",
        model.context.branch_name, model.theme.label
    );

    if let Some(path) = svg_out {
        let svg = render_buffer_svg(buf, cols, rows, &title, &model.theme);
        std::fs::write(&path, svg)?;
        println!("wrote SVG: {}", path.display());
    }

    if let Some(path) = cells_out {
        let json = render_buffer_json(buf, cols, rows, &title, &model.theme);
        std::fs::write(&path, json)?;
        println!("wrote cells JSON: {}", path.display());
    }

    Ok(())
}

/// Where Settings says the configuration lives in a scene: this platform's paths for a home
/// directory that does not exist, so a scene shows the real file name, reads nobody's themes
/// and renders the same on every machine.
fn scene_config_paths() -> ConfigPaths {
    let home = PathBuf::from("/glintdiff-scene-home");
    ConfigPaths::from_env(&PathEnv {
        platform: Platform::current(),
        system_config_dir: Some(home.join("AppData").join("Roaming")),
        home: Some(home),
        ..PathEnv::default()
    })
}

fn color_rgb(c: Color, is_bg: bool, theme: &Theme) -> (u8, u8, u8) {
    match c {
        Color::Reset => {
            if is_bg {
                (theme.chrome.bg.r, theme.chrome.bg.g, theme.chrome.bg.b)
            } else {
                (theme.chrome.ink.r, theme.chrome.ink.g, theme.chrome.ink.b)
            }
        }
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Black => (20, 24, 34),
        Color::Red => (240, 102, 114),
        Color::Green => (116, 209, 134),
        Color::Yellow => (235, 198, 102),
        Color::Blue => (108, 168, 246),
        Color::Magenta => (199, 146, 234),
        Color::Cyan => (98, 208, 224),
        Color::Gray => (166, 176, 196),
        Color::DarkGray => (106, 116, 136),
        Color::LightRed => (255, 134, 144),
        Color::LightGreen => (148, 232, 164),
        Color::LightYellow => (250, 220, 138),
        Color::LightBlue => (142, 192, 255),
        Color::LightMagenta => (220, 174, 248),
        Color::LightCyan => (140, 230, 242),
        Color::White => (236, 240, 248),
        Color::Indexed(idx) => xterm256_to_rgb(idx),
    }
}

fn xterm256_to_rgb(idx: u8) -> (u8, u8, u8) {
    const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match idx {
        16..=231 => {
            let n = idx - 16;
            (
                CUBE[(n / 36) as usize],
                CUBE[((n / 6) % 6) as usize],
                CUBE[(n % 6) as usize],
            )
        }
        232..=255 => {
            let v = 8 + (idx - 232) * 10;
            (v, v, v)
        }
        _ => (180, 188, 204),
    }
}

fn hex((r, g, b): (u8, u8, u8)) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// Pixels per cell unit. The frame is written at twice its nominal size, so a converter draws it
/// sharp without scaling, and every edge is on a whole pixel: a light line is two pixels thick
/// and stands in the middle of its cell.
const SVG_SCALE: i32 = 2;

/// The font of the frame. macOS's SVG renderer (`sips`) reads only the first family, and draws a
/// proportional font when that one is not installed, so the first is one every Mac has. DejaVu
/// Sans Mono is the same design where there is no Menlo.
const SVG_FONT: &str = "Menlo, 'DejaVu Sans Mono', Consolas, monospace";

fn render_buffer_svg(
    buf: &ratatui::buffer::Buffer,
    cols: u16,
    rows: u16,
    title: &str,
    theme: &Theme,
) -> String {
    let s = SVG_SCALE;
    let (cell_w, cell_h) = (8 * s, 18 * s);
    let (pad_x, header_h, pad_b) = (16 * s, 36 * s, 14 * s);
    let width = i32::from(cols) * cell_w + pad_x * 2;
    let height = i32::from(rows) * cell_h + header_h + pad_b;

    let frame_bg = theme.chrome.bg.to_hex_string();
    let frame_border = theme.chrome.border.to_hex_string();
    let title_color = theme.chrome.muted.to_hex_string();

    let mut svg = String::with_capacity(64 * 1024);
    let _ = writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" font-family="{SVG_FONT}">"#
    );
    let _ = writeln!(
        svg,
        r#"<rect x="{}" y="{}" width="{}" height="{}" rx="{}" fill="{frame_bg}" stroke="{frame_border}" stroke-width="{s}"/>"#,
        s / 2,
        s / 2,
        width - s,
        height - s,
        10 * s
    );
    for (cx, color) in [(20, "#ff5f56"), (40, "#ffbd2e"), (60, "#27c93f")] {
        let _ = write!(
            svg,
            r#"<circle cx="{}" cy="{}" r="{}" fill="{color}"/>"#,
            cx * s,
            18 * s,
            6 * s
        );
    }
    let _ = writeln!(
        svg,
        r#"<text x="{}" y="{}" font-size="{}" fill="{title_color}">{}</text>"#,
        82 * s,
        22 * s,
        12 * s,
        xml_escape(title)
    );

    // The cells. Every rectangle is on whole pixels; `crispEdges` keeps a renderer from
    // smoothing them anyway.
    let _ = writeln!(
        svg,
        r#"<g shape-rendering="crispEdges" font-size="{}">"#,
        13.25 * s as f32
    );
    let default_bg = color_rgb(Color::Reset, true, theme);
    for y in 0..rows {
        let py = header_h + i32::from(y) * cell_h;
        let baseline = py + 27 * s / 2;
        // One rectangle per run of cells with the same background, so there is no edge between
        // two cells of one colour. The symbols follow their row's backgrounds.
        let mut run: Option<(i32, i32, (u8, u8, u8))> = None;
        let mut symbols = String::new();
        let mut x = 0;
        while x < cols {
            let cell = &buf[(x, y)];
            let sym = cell.symbol();
            // A wide character owns the cell after it, which ratatui leaves blank. The width
            // is ratatui's own, so the frame skips exactly the cells ratatui skipped.
            let span = cell.cell_width().clamp(1, cols - x);
            let px = pad_x + i32::from(x) * cell_w;
            let cell_end = px + i32::from(span) * cell_w;
            x += span;

            let bg = color_rgb(cell.bg, true, theme);
            match &mut run {
                Some((_, end, color)) if *color == bg => *end = cell_end,
                _ => {
                    svg_background(&mut svg, run, py, cell_h, default_bg);
                    run = Some((px, cell_end, bg));
                }
            }

            let fg = hex(color_rgb(cell.fg, false, theme));
            // Links are underlined; draw the line so a snapshot shows them.
            if cell.modifier.contains(Modifier::UNDERLINED) {
                let _ = writeln!(
                    symbols,
                    r#"<rect x="{px}" y="{}" width="{}" height="{s}" fill="{fg}"/>"#,
                    baseline + 2 * s,
                    cell_end - px
                );
            }
            let mut chars = sym.chars();
            let shape = match (chars.next(), chars.next()) {
                (Some(ch), None) => cell_shape(ch, cell_w, cell_h, s),
                _ => None,
            };
            if let Some(rects) = shape {
                for (rx, ry, rw, rh, opacity) in rects {
                    let _ = writeln!(
                        symbols,
                        r#"<rect x="{}" y="{}" width="{rw}" height="{rh}" fill="{fg}" fill-opacity="{opacity}"/>"#,
                        px + rx,
                        py + ry
                    );
                }
            } else if !sym.trim().is_empty() {
                let weight = if cell.modifier.contains(Modifier::BOLD) {
                    r#" font-weight="bold""#
                } else {
                    ""
                };
                let _ = writeln!(
                    symbols,
                    r#"<text x="{px}" y="{baseline}" fill="{fg}"{weight}>{}</text>"#,
                    xml_escape(sym)
                );
            }
        }
        svg_background(&mut svg, run, py, cell_h, default_bg);
        svg.push_str(&symbols);
    }

    svg.push_str("</g>\n</svg>\n");
    svg
}

/// The background of a run of cells, `start..end` in pixels, unless it is the frame's own.
fn svg_background(
    svg: &mut String,
    run: Option<(i32, i32, (u8, u8, u8))>,
    py: i32,
    cell_h: i32,
    default_bg: (u8, u8, u8),
) {
    if let Some((start, end, bg)) = run.filter(|(_, _, bg)| *bg != default_bg) {
        let _ = writeln!(
            svg,
            r#"<rect x="{start}" y="{py}" width="{}" height="{cell_h}" fill="{}"/>"#,
            end - start,
            hex(bg)
        );
    }
}

/// The lines of a box drawing character towards the top, the right, the bottom and the left of
/// its cell: 0 none, 1 light, 2 heavy.
fn box_arms(ch: char) -> Option<[u8; 4]> {
    Some(match ch {
        '─' => [0, 1, 0, 1],
        '│' => [1, 0, 1, 0],
        '┌' => [0, 1, 1, 0],
        '┐' => [0, 0, 1, 1],
        '└' => [1, 1, 0, 0],
        '┘' => [1, 0, 0, 1],
        '├' => [1, 1, 1, 0],
        '┤' => [1, 0, 1, 1],
        '┬' => [0, 1, 1, 1],
        '┴' => [1, 1, 0, 1],
        '┼' => [1, 1, 1, 1],
        '━' => [0, 2, 0, 2],
        '┃' => [2, 0, 2, 0],
        '┏' => [0, 2, 2, 0],
        '┓' => [0, 0, 2, 2],
        '┗' => [2, 2, 0, 0],
        '┛' => [2, 0, 0, 2],
        '┣' => [2, 2, 2, 0],
        '┫' => [2, 0, 2, 2],
        '┳' => [0, 2, 2, 2],
        '┻' => [2, 2, 0, 2],
        '╋' => [2, 2, 2, 2],
        _ => return None,
    })
}

/// A rectangle in a cell: x, y, width, height from the cell's corner, and opacity.
type CellRect = (i32, i32, i32, i32, f32);

/// A box drawing or block character as rectangles in its `w` by `h` cell, with light lines `t`
/// thick. As glyphs they are smaller than the cell in most
/// fonts, which leaves a gap between two cells of one line. `None` for every other character,
/// which is drawn as text.
fn cell_shape(ch: char, w: i32, h: i32, t: i32) -> Option<Vec<CellRect>> {
    let (cx, cy) = (w / 2, h / 2);
    let solid = |x, y, w, h| (x, y, w, h, 1.0);
    if let Some([up, right, down, left]) = box_arms(ch) {
        // Half the thickness of a line. An arm ends on the far side of the line it meets, so a
        // corner is filled.
        let half = |arm: u8| i32::from(arm) * t / 2;
        let reach_x = half(up).max(half(down));
        let reach_y = half(left).max(half(right));
        let mut rects = Vec::new();
        if up > 0 {
            rects.push(solid(cx - half(up), 0, 2 * half(up), cy + reach_y));
        }
        if down > 0 {
            rects.push(solid(
                cx - half(down),
                cy - reach_y,
                2 * half(down),
                h - cy + reach_y,
            ));
        }
        if left > 0 {
            rects.push(solid(0, cy - half(left), cx + reach_x, 2 * half(left)));
        }
        if right > 0 {
            rects.push(solid(
                cx - reach_x,
                cy - half(right),
                w - cx + reach_x,
                2 * half(right),
            ));
        }
        return Some(rects);
    }
    let eighths = |length: i32, n: u32| length * n as i32 / 8;
    let n = ch as u32;
    Some(match ch {
        '═' => vec![solid(0, cy - 3 * t / 2, w, t), solid(0, cy + t / 2, w, t)],
        '║' => vec![solid(cx - 3 * t / 2, 0, t, h), solid(cx + t / 2, 0, t, h)],
        '▀' => vec![solid(0, 0, w, h / 2)],
        // Lower one eighth to full block, then left seven eighths to one eighth.
        '▁'..='█' => {
            let part = eighths(h, n - 0x2580);
            vec![solid(0, h - part, w, part)]
        }
        '▉'..='▏' => vec![solid(0, 0, eighths(w, 0x2590 - n), h)],
        '▐' => vec![solid(w / 2, 0, w - w / 2, h)],
        '░' => vec![(0, 0, w, h, 0.25)],
        '▒' => vec![(0, 0, w, h, 0.5)],
        '▓' => vec![(0, 0, w, h, 0.75)],
        _ => return None,
    })
}

fn render_buffer_json(
    buf: &ratatui::buffer::Buffer,
    cols: u16,
    rows: u16,
    title: &str,
    theme: &Theme,
) -> String {
    let mut out = String::with_capacity(64 * 1024);
    let _ = write!(
        out,
        "{{\"title\":\"{}\",\"cols\":{cols},\"rows\":{rows},\"cells\":[",
        json_escape(title)
    );
    for y in 0..rows {
        if y > 0 {
            out.push(',');
        }
        out.push('[');
        for x in 0..cols {
            if x > 0 {
                out.push(',');
            }
            let cell = &buf[(x, y)];
            let (fr, fg, fb) = color_rgb(cell.fg, false, theme);
            let (br, bg, bb) = color_rgb(cell.bg, true, theme);
            let bold = if cell.modifier.contains(Modifier::BOLD) {
                1
            } else {
                0
            };
            let _ = write!(
                out,
                "[\"{}\",[{fr},{fg},{fb}],[{br},{bg},{bb}],{bold}]",
                json_escape(cell.symbol())
            );
        }
        out.push(']');
    }
    out.push_str("]}\n");
    out
}

/// [`glintdiff_core::providers::sample_discussion_context`] with its threads on the file in
/// the pane: the first two on its first changed lines, the outdated one where it was, and one
/// more on the file as a whole. The conversation could not be read this time, so the PR tab
/// says so.
fn github_scene_context(model: &AppModel) -> glintdiff_core::providers::ExternalReviewContext {
    let mut context = glintdiff_core::providers::sample_discussion_context();
    let Some(focused) = &model.focused else {
        return context;
    };
    let path = focused.stat.path.clone();
    let changed: Vec<u32> = focused
        .diff
        .hunks
        .iter()
        .flat_map(|h| &h.lines)
        .filter(|l| l.kind == glintdiff_core::diff::DiffLineKind::Added)
        .filter_map(|l| l.new_line)
        .collect();
    if let Some(pr) = &mut context.pull_request {
        for (index, thread) in pr.threads.iter_mut().enumerate() {
            thread.path = path.clone();
            if !thread.is_outdated {
                thread.line = changed.get(index * 3).or(changed.first()).copied();
            }
        }
        let mut file_thread = pr.threads[0].clone();
        file_thread.id = "t4".into();
        file_thread.line = None;
        file_thread.is_resolved = false;
        file_thread.comments.truncate(1);
        if let Some(first) = file_thread.comments.first_mut() {
            first.id = "t4-1".into();
            first.author = "maintainer".into();
            first.body = "Worth a note in the changelog.".into();
        }
        pr.threads.push(file_thread);
        pr.discussion.unread.conversation = true;
        pr.discussion.kept_earlier = true;
    }
    context
}
