//! Core Git diffing, AST symbol analysis, file classification, persistent review state,
//! structured export, debounced repository watching, and external provider interfaces
//! for GlintDiff.
#![forbid(unsafe_code)]

pub mod about;
pub mod activity;
pub mod assistant;
pub mod assistant_setup;
pub mod ast;
pub mod autolink_settings;
pub mod autolinks;
pub mod blame;
pub mod classify;
#[cfg(feature = "cli")]
pub mod cli_args;
pub mod code_mode_trust;
pub mod comment_fold;
pub mod comment_label_settings;
pub mod comment_labels;
pub mod comment_location;
pub mod comment_time;
pub mod config;
mod config_edit;
pub mod config_paths;
pub mod config_unsaved;
pub mod config_write;
pub mod crash;
pub mod description;
pub mod diff;
mod emoji;
pub mod error;
pub mod export;
pub mod file_versions;
pub mod focus;
pub mod font_settings;
pub mod front_matter;
pub mod git;
pub mod history;
pub mod image_diff;
pub mod issue_links;
#[cfg(test)]
mod issue_links_tests;
pub mod issues;
pub mod link_preview;
pub mod markdown;
pub mod mcp_client;
pub mod nav;
pub mod overview;
pub mod overview_rail;
pub mod paths;
pub mod preview;
mod preview_codecs;
pub mod preview_html;
pub mod preview_markdown;
pub mod preview_table;
pub mod provider_setup;
pub mod providers;
pub mod pull_request;
pub mod range_marks;
pub mod recent;
pub mod references;
pub mod refs;
pub mod review_queue;
pub mod review_scope;
pub mod review_threads;
pub mod search;
pub mod settings_changes;
pub mod shown_file;
pub mod stats_fill;
pub mod store;
pub mod symbol_list;
mod symbol_tree;
#[cfg(all(test, unix))]
mod test_support;
pub mod theme;
pub mod thread_actions;
pub mod trusted_worktrees;
pub mod updates;
pub mod visible_text;
pub mod watch;
pub mod whole_files;
pub mod window_layout;
pub mod worker;
pub mod workspace_view;

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

use crate::ast::{AstSymbol, ChangedSymbol, changed_symbols_against, extract_symbols};
use crate::autolinks::{Autolink, template_host};
use crate::classify::{GitAttributes, TriageBucket, classify_change};
use crate::config::AppConfig;
use crate::diff::{DiffOptions, FileDiff, compute_file_diff, compute_interdiff};
use crate::error::{CoreError, Result};
use crate::git::{
    BeforePart, DiffTarget, FileBlobs, FileChangeStat, GitRepository, RepoContext, SourceFileBlob,
    is_submodule_snapshot, submodule_snapshot,
};
use crate::issue_links::{HostSide, IssueLinks, IssueLinksConfig, NotRead};
use crate::nav::{
    DefinitionMatch, NavSource, PeekSnippet, RepoSymbolCache, SymbolNavigator, SymbolQuery,
    TreeSitterNavigator,
};
use crate::overview::{HostState, SyncFailure};
use crate::preview::{BlobPreview, DiffPreview, inspect_blob};
use crate::providers::github::{GitHubRepoRef, parse_github_remote};
use crate::providers::{
    ExternalReviewContext, IssueTrackerProvider, LinkPatternProvider, PublishReviewRequest,
    PullRequestInfo, PullRequestProvider, SyncReport, build_atlassian_provider,
    build_github_issue_provider, build_github_provider, fetch_github_autolinks,
};
use crate::pull_request::{PRUNE_AFTER_DAYS, PullRequestKey, review_branch, without_pull_request};
use crate::range_marks::{FileMarks, KnownMerges, SideMark, Sides, Standing};
use crate::references::{
    IssuePin, IssueReference, IssueRoute, LinkResolver, collect_references, is_github_host,
};
use crate::review_scope::{Elsewhere, MarkOutcome, RangePart, ResolvedPart, since_which_head};
use crate::shown_file::{ShownChange, ShownFile};
use crate::store::{
    AnchorKind, CommentState, DerivedStatus, FileHunkProgress, FileReviewRecord, RecordWrite,
    ReviewComment, ReviewSession, ReviewStatus, ReviewStore, derive_file_status,
    derive_hunk_statuses,
};

/// Application version reported by CLI, GUI, MCP, and HTTP User-Agent headers.
///
/// Release builds set `GLINTDIFF_VERSION` from the Git tag (e.g. `0.1.0-alpha.1`) so prerelease
/// binaries report their exact tag version without requiring a `Cargo.toml` bump per prerelease;
/// local and `cargo install` builds fall back to `CARGO_PKG_VERSION`.
pub const APP_VERSION: &str = match option_env!("GLINTDIFF_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};

/// Short Git commit SHA embedded at compile time (falls back to `"dev"`).
pub const APP_GIT_SHA: &str = match option_env!("GLINTDIFF_GIT_SHA") {
    Some(v) if !v.is_empty() => v,
    _ => "dev",
};

/// Repository URL for About dialogs and CLI metadata.
pub const APP_REPO_URL: &str = "https://github.com/niklasfp/glintdiff";

/// Formatted version string including short Git SHA, e.g. `"0.1.0 (abc1234)"`.
pub fn app_version_with_sha() -> String {
    format!("{APP_VERSION} ({APP_GIT_SHA})")
}

/// Maximum file size eligible for syntax highlighting & AST parsing (256 KiB per `AGENTS.md`).
pub const MAX_SYNTAX_HIGHLIGHT_BYTES: usize = 256 * 1024;

/// Maximum file size loaded automatically without an explicit "Load anyway" override (2 MiB).
pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;

/// The most of one line a frontend lays out as text, in characters: what follows is replaced
/// by a note that says how much there is of it and whether it holds changes
/// ([`diff::cut_long_line`]). A line of a megabyte (minified code) is nothing a reader reads
/// to its end, and laying it out costs hundreds of megabytes each time it comes into view.
pub const MAX_LINE_DISPLAY_CHARS: usize = 10_000;

/// Most issue references whose details one sync fetches. Further references stay links.
pub const MAX_SYNCED_ISSUES: usize = 20;

/// Most files that are not reviewed but have marked hunks whose hunks are counted for a list.
/// Each takes a diff.
const MAX_FILES_WITH_COUNTED_HUNKS: usize = 50;
/// Most ways of grouping the changes of such a file into hunks that are tried.
const MAX_HUNK_GROUPINGS: usize = 12;

/// Enriched file entry combining Git stats, triage bucket, review status, and comment counts.
#[derive(Clone, Debug)]
pub struct ReviewedFileEntry {
    pub stat: FileChangeStat,
    pub base_bucket: TriageBucket,
    pub effective_bucket: TriageBucket,
    pub status: DerivedStatus,
    pub open_comments: usize,
    pub addressed_comments: usize,
    pub has_snapshot: bool,
    /// In a part of a range: what is shown of the file is marked, and the file is not
    /// reviewed, because there is more of it that never was.
    pub shown_reviewed: bool,
    /// How many hunks the file has now are marked reviewed one by one: more than none is a file
    /// somebody started on. Counted for a file that is not reviewed at all, else 0.
    pub marked_hunks: usize,
}

impl ReviewedFileEntry {
    /// Whether what is shown of the file is marked, so that going on through the list does not
    /// stop at it. The file counts as reviewed only by its `status`.
    pub fn is_read(&self) -> bool {
        self.shown_reviewed || self.status == DerivedStatus::Reviewed
    }

    /// The mark of the row in a list of files: half a one where what is shown is marked and
    /// the file is not reviewed.
    pub fn badge(&self) -> &'static str {
        if self.shown_reviewed {
            "◐"
        } else {
            self.status.badge()
        }
    }

    /// Whether what is shown of the file has to be looked at again.
    pub fn needs_attention(&self) -> bool {
        self.addressed_comments > 0
            || (self.status.is_attention_needed()
                && !(self.shown_reviewed && self.status == DerivedStatus::Stale))
    }

    /// The entry as `glintdiff summary --json` and the review tools list it. A row with a
    /// submodule pointer change also carries the two commit ids and the sentence for it.
    pub fn summary_json(&self) -> serde_json::Value {
        let mut value = serde_json::json!({
            "path": self.stat.path,
            "kind": self.stat.kind.badge(),
            "bucket": self.effective_bucket.label(),
            "status": self.status,
            "additions": self.stat.additions,
            "deletions": self.stat.deletions,
            "open_comments": self.open_comments,
            "addressed_comments": self.addressed_comments,
        });
        if let (Some(change), Some(summary)) = (&self.stat.submodule, self.stat.submodule_summary())
        {
            value["submodule"] = serde_json::json!({
                "old_commit": change.old_commit,
                "new_commit": change.new_commit,
                "summary": summary,
            });
        }
        value
    }
}

/// Complete lazily-computed view data for one focused file.
#[derive(Clone, Debug)]
pub struct FocusedFileView {
    pub stat: FileChangeStat,
    /// Shared with [`ShownFile`](shown_file::ShownFile), which keeps this version on screen.
    pub blobs: Arc<FileBlobs>,
    pub diff: FileDiff,
    pub hunk_statuses: Vec<DerivedStatus>,
    pub hunk_progress: FileHunkProgress,
    /// The outline of the new version, as [`SourceFileView::symbols`].
    pub symbols: Vec<AstSymbol>,
    pub changed_symbols: Vec<ChangedSymbol>,
    pub file_status: DerivedStatus,
    /// As [`ReviewedFileEntry::shown_reviewed`].
    pub shown_reviewed: bool,
    pub comments: Vec<ReviewComment>,
    /// What each side of the file can be previewed as (an image, rendered Markdown), if anything.
    pub preview: DiffPreview,
}

impl FocusedFileView {
    /// What a mark of the file is stored for while its diff is on screen.
    pub fn change(&self) -> ShownChange<'_> {
        ShownChange {
            stat: &self.stat,
            diff: &self.diff,
            content: self.blobs.new_bytes.as_deref(),
            status: self.file_status,
            shown_reviewed: self.shown_reviewed,
        }
    }

    /// Whether the row has no lines to show: a binary file, a file over the size cap that was
    /// not loaded whole, or a submodule pointer. A frontend shows a notice in place of the
    /// lines and every comment of the row under it, whatever the comment is anchored to, and
    /// a comment written there is about the file as a whole.
    pub fn has_no_lines(&self) -> bool {
        self.stat.is_submodule() || self.diff.is_binary || self.diff.truncated
    }

    /// How many comments the row has, for a view that shows the file without them (the
    /// preview of an image): `2 comments on this file, 1 resolved`. `None` without comments.
    pub fn comments_note(&self) -> Option<String> {
        let total = self.comments.len();
        if total == 0 {
            return None;
        }
        let resolved = self
            .comments
            .iter()
            .filter(|c| c.state == CommentState::Resolved)
            .count();
        let noun = if total == 1 { "comment" } else { "comments" };
        Some(if resolved == 0 {
            format!("{total} {noun} on this file")
        } else {
            format!("{total} {noun} on this file, {resolved} resolved")
        })
    }
}

/// The two sides of a changed file as a view is made from them.
struct ReadFile {
    stat: FileChangeStat,
    blobs: Arc<FileBlobs>,
    /// The old side is what was last reviewed.
    since_snapshot: bool,
    /// The sides are the ones on screen, and the file has others by now.
    behind: bool,
}

/// Read-only view data for browsing any repository file (changed or unchanged).
#[derive(Clone, Debug)]
pub struct SourceFileView {
    pub path: String,
    pub blob: Arc<SourceFileBlob>,
    pub symbols: Vec<AstSymbol>,
    pub comments: Vec<ReviewComment>,
    /// What the file can be previewed as (an image, rendered Markdown), if anything.
    pub preview: Option<BlobPreview>,
    /// What the review changes in the file, computed from the text of `blob`
    /// ([`ReviewWorkspace::compare_source`]). `None` for a file the review does not change,
    /// for the version of another commit, and when it could not be computed.
    pub change: Option<Box<SourceChange>>,
}

/// The change of the file a [`SourceFileView`] shows.
#[derive(Clone, Debug)]
pub struct SourceChange {
    pub stat: FileChangeStat,
    pub diff: FileDiff,
    pub file_status: DerivedStatus,
    /// As [`ReviewedFileEntry::shown_reviewed`].
    pub shown_reviewed: bool,
    /// The symbols of the text that changed and those that were removed. `None` for the last
    /// text of a deleted file and one without symbols, a binary or cut off one.
    pub changed_symbols: Option<Vec<ChangedSymbol>>,
    /// The change has no new content: the text shown is the last one of a deleted file.
    deleted: bool,
}

impl SourceFileView {
    /// What a mark of the file is stored for while its text is on screen.
    pub fn change(&self) -> Option<ShownChange<'_>> {
        self.change.as_deref().map(|change| ShownChange {
            stat: &change.stat,
            diff: &change.diff,
            content: self.blob.bytes.as_deref().filter(|_| !change.deleted),
            status: change.file_status,
            shown_reviewed: change.shown_reviewed,
        })
    }
}

/// High-level summary counters displayed in the navigator header and `glintdiff summary`.
///
/// How far a review has come is counted over all of it. While a part of a pull request or a
/// comparison is shown, the files are those of the whole, and `elsewhere` names what is left
/// to review that the part does not show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewProgressSummary {
    /// Rows of the list.
    pub shown_files: usize,
    /// What is left to review outside the part of a range that is shown.
    pub elsewhere: Elsewhere,
    /// Paths with comments to publish on their lines that the committed changes of the review
    /// do not have, so a pull request has no such line
    /// ([`build_publish_request_from_comments`](providers::build_publish_request_from_comments)).
    pub commented_outside: BTreeSet<String>,
    pub total_files: usize,
    pub reviewed_files: usize,
    pub stale_files: usize,
    pub flagged_files: usize,
    pub question_files: usize,
    pub open_comments: usize,
    pub addressed_comments: usize,
    pub total_additions: usize,
    pub total_deletions: usize,
    /// Rows whose stats are still to be computed. Their lines are not in the two totals yet.
    /// Always 0 from [`ReviewWorkspace::load_file_entries`].
    pub pending_stats: usize,
}

impl ReviewProgressSummary {
    /// Counts one file of the review.
    fn count(&mut self, status: DerivedStatus) {
        self.total_files += 1;
        match status {
            DerivedStatus::Reviewed => self.reviewed_files += 1,
            DerivedStatus::Stale => self.stale_files += 1,
            DerivedStatus::Flagged => self.flagged_files += 1,
            DerivedStatus::Question => self.question_files += 1,
            DerivedStatus::Unreviewed => {}
        }
    }

    /// Files of the review that are not reviewed.
    pub fn files_left(&self) -> usize {
        self.total_files - self.reviewed_files
    }
}

/// Which rows of a change list get their stats before the list is returned.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StatsWanted {
    /// Every row.
    All,
    /// The rows whose review status depends on them: those with a saved `Reviewed` record,
    /// which is `Reviewed` or `Stale` by the row's hash.
    ForReviewStatus,
}

/// The stored marks of a review's files ([`ReviewWorkspace::stored_marks`]).
#[derive(Default)]
struct StoredMarks {
    records: HashMap<String, FileReviewRecord>,
    sides: HashMap<String, SideMark>,
}

impl StoredMarks {
    fn of(&self, row: &FileChangeStat) -> FileMarks<'_> {
        let side = |path: &str| {
            let side = self.sides.get(path);
            side.filter(|side| side.belongs_to(self.records.get(path)))
        };
        let old_path = row.old_path.as_deref();
        FileMarks {
            record: self.records.get(&row.path),
            side: side(&row.path),
            old_record: old_path.and_then(|path| self.records.get(path)),
            old_side: old_path.and_then(side),
            base_record: base_name(row).and_then(|path| self.records.get(path)),
        }
    }
}

/// The name the file of `row` has in the base, when that is another.
fn base_name(row: &FileChangeStat) -> Option<&String> {
    let whole = row.whole.as_deref().unwrap_or(row);
    whole.old_path.as_ref()
}

/// The version of a text that is on screen but was not read whole: no version of any file.
const NOT_READ: &str = "not read";

/// The hashes of the hunks of `diff`, which say nothing of where a hunk is: the second and
/// later hunks that make the same edit are numbered, so that a mark is of one of them.
fn hunk_hashes(diff: &FileDiff) -> Vec<String> {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    diff.hunks
        .iter()
        .map(|hunk| {
            let times = seen.entry(&hunk.hunk_hash).or_default();
            *times += 1;
            match *times {
                1 => hunk.hunk_hash.clone(),
                n => format!("{}#{n}", hunk.hunk_hash),
            }
        })
        .collect()
}

/// Resolves what `target` reviews and the review session that goes with it.
///
/// The modes of the checked-out branch are keyed on the branch name. A range is keyed on its
/// head: a fetched pull request on its review name, which no branch can have.
fn resolve_review(
    git: &GitRepository,
    store: &ReviewStore,
    cli_base: Option<&str>,
    target: &DiffTarget,
) -> Result<(RepoContext, ReviewSession)> {
    let mut context = match target {
        DiffTarget::Range {
            base, head, name, ..
        } => {
            let key = PullRequestKey::from_head_ref(head);
            let name = name.clone().unwrap_or_else(|| {
                key.as_ref()
                    .map_or_else(|| head.clone(), PullRequestKey::review_name)
            });
            let existing = store.get_session_by_branch(&name)?;
            // The name of the base branch comes from the cached pull request, and only a pull
            // request's head has one: a comparison session shows its own base.
            let base_name = if key.is_some() {
                match existing.as_ref() {
                    Some(s) => store.get_pr_cache(s.id)?.map(|pr| pr.base_ref),
                    None => None,
                }
            } else {
                None
            };
            // The files at a commit are compared with nothing, whatever the app was started with.
            let cli_base = cli_base.filter(|_| !refs::BrowseRef::is_target(target));
            git.resolve_range_context(cli_base, base, head, &name, base_name.as_deref())
                .map_err(|e| match (&e, &key) {
                    (CoreError::InvalidRef(rev), Some(key)) if rev == head => {
                        CoreError::PullRequest(format!(
                            "PR #{number} is not fetched in this repository (fetched pull \
                             requests are removed {PRUNE_AFTER_DAYS} days after they were last \
                             opened). Open it again to fetch it: # in the app, or --pr {number}.",
                            number = key.number()
                        ))
                    }
                    _ => e,
                })?
        }
        _ => {
            // First probe the branch name with no overrides, to look up its saved base
            // override and cached pull request.
            let initial_ctx = git.resolve_context(cli_base, None, None)?;
            let existing_session = store.get_session_by_branch(&initial_ctx.branch_name)?;
            let saved_base = existing_session
                .as_ref()
                .and_then(|s| s.base_ref_override.as_deref());
            let pr_base = match existing_session.as_ref() {
                Some(s) => store.get_pr_cache(s.id)?.map(|pr| pr.base_ref),
                None => None,
            };
            if cli_base.is_none() && (saved_base.is_some() || pr_base.is_some()) {
                git.resolve_context(None, saved_base, pr_base.as_deref())?
            } else {
                initial_ctx
            }
        }
    };

    let session = store.ensure_session(
        &context.branch_name,
        context.merge_base_oid.as_deref(),
        context.head_oid.as_deref(),
    )?;
    if let DiffTarget::Range { part, .. } = target {
        context.part = resolve_part(git, store, &session, &context, part)?;
    }
    Ok((context, session))
}

/// What the asked for `part` of the range in `context` comes to now.
fn resolve_part(
    git: &GitRepository,
    store: &ReviewStore,
    session: &ReviewSession,
    context: &RepoContext,
    part: &RangePart,
) -> Result<ResolvedPart> {
    Ok(match part {
        RangePart::All => ResolvedPart::All,
        RangePart::SinceReview => {
            let heads = store.reviewed_heads(session.id)?;
            let current = context.head_oid.as_deref().unwrap_or_default();
            match since_which_head(&heads, current) {
                None => ResolvedPart::SinceNothing,
                Some(head) if git.resolve_commit(&head.oid).is_some() => ResolvedPart::Since {
                    head: head.oid.clone(),
                    merge_base: head.merge_base.clone(),
                },
                Some(head) => ResolvedPart::SinceGone {
                    head: head.oid.clone(),
                },
            }
        }
        RangePart::Commit { rev } => match git.commit_of_range(context, rev) {
            Some((oid, parent, summary)) => ResolvedPart::Commit {
                oid,
                parent,
                summary,
            },
            None => ResolvedPart::CommitGone { rev: rev.clone() },
        },
    })
}

/// High-level facade coordinating `GitRepository`, `ReviewStore`, `GitAttributes`, and diffing.
pub struct ReviewWorkspace {
    pub git: GitRepository,
    pub store: ReviewStore,
    pub attrs: GitAttributes,
    pub context: RepoContext,
    pub session: ReviewSession,
    pub target: DiffTarget,
    pub symbol_cache: RepoSymbolCache,
    /// The refs that point at commits, once the history asked for them.
    pub ref_names: history::KeptRefNames,
    pub merges: KnownMerges,
}

impl ReviewWorkspace {
    /// Opens a repository and its shared WAL SQLite review store (`.git/glintdiff.db` in
    /// `git_common_dir`), resolves the base ref cascade, and ensures a review session exists.
    ///
    /// A [`DiffTarget::Range`] opens a review that is not the checked-out branch, such as a
    /// pull request fetched by [`pull_request::open_pull_request`]. Nothing here uses the
    /// network.
    pub fn open(path: &Path, cli_base: Option<&str>, target: DiffTarget) -> Result<Self> {
        let git = GitRepository::discover(path)?;
        // A crash report written from now on names this repository `<repo>`, never by path.
        crash::note_repository(git.workdir());
        crash::note_repository(git.git_common_dir());
        let db_path = ReviewStore::default_db_path(git.git_common_dir());
        let store = ReviewStore::open(&db_path)?;
        let (context, session) = resolve_review(&git, &store, cli_base, &target)?;
        let attrs = git.load_gitattributes_for(&context, &target);

        Ok(Self {
            git,
            store,
            attrs,
            context,
            session,
            target,
            symbol_cache: RepoSymbolCache::new(),
            ref_names: Default::default(),
            merges: KnownMerges::default(),
        })
    }

    /// Re-reads Git refs, `.gitattributes`, and session metadata (called on explicit `r` reload).
    pub fn reload(&mut self, cli_base: Option<&str>) -> Result<()> {
        self.symbol_cache.clear();
        self.forget_ref_names();
        let (context, session) = resolve_review(&self.git, &self.store, cli_base, &self.target)?;
        self.attrs = self.git.load_gitattributes_for(&context, &self.target);
        self.context = context;
        self.session = session;
        Ok(())
    }

    /// Takes over a review that another workspace of the same repository resolved (the
    /// background worker's, see [`worker`]), instead of resolving `target` a second time and
    /// possibly ending at other commits when a ref moved in between.
    pub fn adopt(&mut self, context: RepoContext, session: ReviewSession, target: DiffTarget) {
        self.symbol_cache.clear();
        self.forget_ref_names();
        self.attrs = self.git.load_gitattributes_for(&context, &target);
        self.context = context;
        self.session = session;
        self.target = target;
    }

    /// Lists all changed files for the current `target`, enriched with triage buckets,
    /// derived stale/reviewed status, and comment counts.
    ///
    /// Every row has its stats. Stats stored in the review database by an earlier listing are
    /// read back; the rest are computed (on several threads) and stored.
    pub fn load_file_entries(&self) -> Result<(Vec<ReviewedFileEntry>, ReviewProgressSummary)> {
        self.list_entries(StatsWanted::All)
    }

    /// The change list without waiting for the stats of every file: for a caller that shows
    /// the list first and fills the numbers in afterwards with [`Self::complete_stats`].
    ///
    /// Rows, their kinds, triage groups and review status are those of
    /// [`Self::load_file_entries`]. A row may have [`FileChangeStat::stats_pending`] set;
    /// [`ReviewProgressSummary::pending_stats`] counts them. What does not wait:
    ///
    /// - Review status is exact. A file with a saved `Reviewed` record gets its stats here,
    ///   because its hash decides between `Reviewed` and `Stale`; no other status depends on
    ///   stats. So no row changes status or moves to the stale group when stats arrive.
    /// - Stats stored by an earlier listing are filled in for the rows that name both sides
    ///   by blob id: every row of a listing read from the object database, and deleted files
    ///   (one read of the review database). A row whose new side is a file on disk stays
    ///   pending: its stored stats are found by the content of that file, which
    ///   [`Self::complete_stats`] reads.
    ///
    /// One thing is decided from the path alone while a row is pending: its triage group.
    /// A binary file whose path does not say so is in the binary group only where its row
    /// has its stats when the list is built.
    pub fn load_change_list(&self) -> Result<(Vec<ReviewedFileEntry>, ReviewProgressSummary)> {
        self.list_entries(StatsWanted::ForReviewStatus)
    }

    /// Fills in the stats of the pending rows among `stats`, leaving the others as they are.
    /// Stored stats are read back; the rest are computed on several threads and stored.
    ///
    /// A row says itself where its two sides are, so rows listed for another target than the
    /// workspace has now (a mode switch that overtook the request) are still completed as
    /// what they are. Since the files on disk are read at this moment, not when the rows
    /// were listed, the stats are those of the working tree as it is now.
    ///
    /// On an error (a file that cannot be read) the rows that could be completed are, and
    /// the first error is returned.
    pub fn complete_stats(&self, stats: &mut [FileChangeStat]) -> Result<()> {
        let pending: Vec<usize> = (0..stats.len())
            .filter(|&i| stats[i].stats_pending)
            .collect();
        self.complete_rows(stats, &pending, false)
    }

    /// Refuses a row whose stats are pending where review state is about to be written.
    ///
    /// Its hash would have to be computed here, from the file as it is at this moment, which
    /// may no longer be what the reviewer looked at: the file would then count as reviewed in
    /// a state nobody saw. The row of the loaded file ([`FocusedFileView::stat`]) has its
    /// stats from when the file was loaded, and [`Self::complete_stats`] fills in any other.
    fn require_stats(stat: &FileChangeStat) -> Result<()> {
        if Self::has_pending(stat) {
            return Err(CoreError::InvalidOperation(format!(
                "the change stats of {} are not computed yet, so its review status cannot be \
                 saved",
                stat.path
            )));
        }
        Ok(())
    }

    /// Whether the row, or one of the rows a mark of it is decided by, has no stats yet.
    fn has_pending(stat: &FileChangeStat) -> bool {
        let before = matches!(&stat.before_part, BeforePart::Changed(b) if b.stats_pending);
        stat.stats_pending || before || stat.whole.as_ref().is_some_and(|w| w.stats_pending)
    }

    /// `stat` with its stats, computed now if they are pending.
    fn completed_stat<'a>(&self, stat: &'a FileChangeStat) -> Result<Cow<'a, FileChangeStat>> {
        if !Self::has_pending(stat) {
            return Ok(Cow::Borrowed(stat));
        }
        let mut row = [stat.clone()];
        self.complete_stats(&mut row)?;
        self.complete_whole_rows(&mut row, &[0])?;
        self.complete_rows_before(&mut row, &[0])?;
        let [row] = row;
        Ok(Cow::Owned(row))
    }

    /// Completes the rows at `indices`. `listed_keys_tried` says the caller already looked
    /// up the stored stats of the rows that name both of their sides, so only the rows with a
    /// file on disk are looked up here (after reading and hashing that file).
    fn complete_rows(
        &self,
        stats: &mut [FileChangeStat],
        indices: &[usize],
        listed_keys_tried: bool,
    ) -> Result<()> {
        let indices: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| stats[i].stats_pending)
            .collect();
        if indices.is_empty() {
            return Ok(());
        }

        let found = {
            let rows: Vec<&FileChangeStat> = indices.iter().map(|&i| &stats[i]).collect();
            let mut keys = self.git.stats_keys(&rows, true);
            if listed_keys_tried {
                let listed = self.git.stats_keys(&rows, false);
                for (key, listed) in keys.iter_mut().zip(listed) {
                    if listed.is_some() {
                        *key = None;
                    }
                }
            }
            self.store.get_diff_stats(&keys)
        };
        let mut missing = Vec::new();
        for (&i, found) in indices.iter().zip(found) {
            match found {
                Some(found) => stats[i].apply_stats(found),
                None => missing.push(i),
            }
        }

        let computed = {
            let rows: Vec<&FileChangeStat> = missing.iter().map(|&i| &stats[i]).collect();
            self.git.compute_stats(&rows)
        };
        let mut to_store = Vec::new();
        let mut first_error = None;
        for (i, computed) in missing.into_iter().zip(computed) {
            match computed {
                Ok(computed) => {
                    if let Some(key) = computed.key {
                        to_store.push((key, computed.stats.clone()));
                    }
                    stats[i].apply_stats(computed.stats);
                }
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        // Best effort: stats that could not be stored are computed again next time.
        self.store.put_diff_stats(&to_store);
        first_error.map_or(Ok(()), Err)
    }

    /// Completes the rows of all changes ([`FileChangeStat::whole`]) that the rows at
    /// `indices` carry.
    fn complete_whole_rows(&self, stats: &mut [FileChangeStat], indices: &[usize]) -> Result<()> {
        let (at, mut whole): (Vec<usize>, Vec<FileChangeStat>) = indices
            .iter()
            .filter_map(|&i| Some((i, *stats[i].whole.take()?)))
            .unzip();
        let done = self.complete_stats(&mut whole);
        for (i, row) in at.into_iter().zip(whole) {
            stats[i].whole = Some(Box::new(row));
        }
        done
    }

    /// Completes the rows of the version a part starts from ([`BeforePart::Changed`]) that the
    /// rows at `indices` carry.
    fn complete_rows_before(&self, stats: &mut [FileChangeStat], indices: &[usize]) -> Result<()> {
        let mut at = Vec::new();
        let mut rows = Vec::new();
        for &i in indices {
            if let BeforePart::Changed(row) = &stats[i].before_part {
                at.push(i);
                rows.push((**row).clone());
            }
        }
        let done = self.complete_stats(&mut rows);
        for (i, row) in at.into_iter().zip(rows) {
            stats[i].before_part = BeforePart::Changed(Box::new(row));
        }
        done
    }

    /// Whether only a part of a range is shown.
    fn in_part(&self) -> bool {
        !self.context.part.shows_all()
    }

    /// What is stored of the marks of a review's files, all of them or of the file `of` a row.
    fn stored_marks(&self, of: Option<&FileChangeStat>) -> Result<StoredMarks> {
        let session = self.session.id;
        let range = !self.target.is_checked_out();
        let mut marks = StoredMarks::default();
        match of {
            None => {
                marks.records = self.store.list_file_reviews(session)?;
                if range {
                    marks.sides = self.store.list_side_marks(session)?;
                }
            }
            Some(row) => {
                for path in [Some(&row.path), row.old_path.as_ref(), base_name(row)]
                    .into_iter()
                    .flatten()
                {
                    if let Some(record) = self.store.file_review(session, path)? {
                        marks.records.insert(path.clone(), record);
                    }
                    if range && let Some(side) = self.store.side_mark(session, path)? {
                        marks.sides.insert(path.clone(), side);
                    }
                }
            }
        }
        Ok(marks)
    }

    /// What the file of `row` counts as in this review. The one answer for the list, its
    /// counts, the file on screen and what can be marked.
    fn standing(&self, row: &FileChangeStat, marks: &StoredMarks) -> Standing {
        self.standing_in(row, marks, self.in_part())
    }

    fn standing_in(&self, row: &FileChangeStat, marks: &StoredMarks, in_part: bool) -> Standing {
        if self.target.is_checked_out() {
            return Standing {
                status: derive_file_status(marks.records.get(&row.path), &row.net_diff_hash),
                shown_reviewed: false,
                rest_reviewed: true,
            };
        }
        range_marks::standing(row, in_part, &marks.of(row))
    }

    /// Works out what the review status of `rows`, all of one list, depends on: hashes, and
    /// whether the version of a file is the reviewed one merged with the base's.
    fn prepare_for_standing(
        &self,
        rows: &mut [FileChangeStat],
        marks: &StoredMarks,
        in_part: bool,
    ) -> Result<()> {
        let (mut whole, mut start) = (Vec::new(), Vec::new());
        for (i, row) in rows.iter().enumerate() {
            let needed = range_marks::needed_hashes(row, in_part, &marks.of(row));
            if needed.0 {
                whole.push(i);
            }
            if needed.1 {
                start.push(i);
            }
        }
        if in_part {
            self.complete_whole_rows(rows, &whole)?;
        } else {
            whole.retain(|&i| rows[i].stats_pending);
            self.complete_rows(rows, &whole, false)?;
        }
        self.complete_rows_before(rows, &start)?;
        for row in rows {
            let merges = range_marks::merges_to_check(row, in_part, &marks.of(row));
            row.clean_merges = merges
                .into_iter()
                .filter(|merge| self.merges.holds(merge, || self.git.is_clean_merge(merge)))
                .collect();
        }
        Ok(())
    }

    /// The row of a loaded file with what its status depends on, and the marks of the file.
    fn ready_for_standing(&self, stat: FileChangeStat) -> Result<(FileChangeStat, StoredMarks)> {
        let marks = self.stored_marks(Some(&stat))?;
        let mut row = [stat];
        if !self.target.is_checked_out() {
            self.prepare_for_standing(&mut row, &marks, self.in_part())?;
        }
        let [stat] = row;
        Ok((stat, marks))
    }

    fn list_entries(
        &self,
        wanted: StatsWanted,
    ) -> Result<(Vec<ReviewedFileEntry>, ReviewProgressSummary)> {
        let marks = self.stored_marks(None)?;
        let file_reviews = &marks.records;
        let all_comments = self.store.list_comments(self.session.id, None)?;

        let snapshots = if self.target == DiffTarget::SinceLastReview {
            let mut map = HashMap::new();
            for (path, rec) in file_reviews {
                if rec.has_snapshot
                    && let Ok(Some(bytes)) = self.store.load_file_snapshot(self.session.id, path)
                {
                    map.insert(path.clone(), bytes);
                }
            }
            Some(map)
        } else {
            None
        };

        let (mut stats, mut outside) = if self.target.is_checked_out() {
            let rows =
                self.git
                    .list_change_rows(&self.context, &self.target, snapshots.as_ref())?;
            (rows, Vec::new())
        } else {
            let rows = self.git.list_range_rows(&self.context)?;
            (rows.shown, rows.outside)
        };
        let range = !self.target.is_checked_out();

        // Stored stats of the rows that name both of their sides: one read of the review
        // database and no file read.
        let pending: Vec<usize> = (0..stats.len())
            .filter(|&i| stats[i].stats_pending)
            .collect();
        let stored = {
            let rows: Vec<&FileChangeStat> = pending.iter().map(|&i| &stats[i]).collect();
            let keys = self.git.stats_keys(&rows, false);
            self.store.get_diff_stats(&keys)
        };
        for (&i, stored) in pending.iter().zip(stored) {
            if let Some(stored) = stored {
                stats[i].apply_stats(stored);
            }
        }

        let needed: Vec<usize> = pending
            .into_iter()
            .filter(|&i| match wanted {
                StatsWanted::All => true,
                // In a range the versions of a file say most of it.
                StatsWanted::ForReviewStatus => {
                    !range
                        && file_reviews
                            .get(&stats[i].path)
                            .is_some_and(|saved| saved.status == ReviewStatus::Reviewed)
                }
            })
            .collect();
        self.complete_rows(&mut stats, &needed, true)?;
        if range {
            self.prepare_for_standing(&mut stats, &marks, self.in_part())?;
            self.prepare_for_standing(&mut outside, &marks, false)?;
        }

        let mut open_by_path: HashMap<&str, usize> = HashMap::new();
        let mut addressed_by_path: HashMap<&str, usize> = HashMap::new();
        let mut total_open = 0usize;
        let mut total_addressed = 0usize;

        for c in &all_comments {
            match c.state {
                CommentState::Open => {
                    total_open += 1;
                    if let Some(p) = c.path.as_deref() {
                        *open_by_path.entry(p).or_default() += 1;
                    }
                }
                CommentState::Addressed => {
                    total_addressed += 1;
                    if let Some(p) = c.path.as_deref() {
                        *addressed_by_path.entry(p).or_default() += 1;
                    }
                }
                CommentState::Resolved => {}
            }
        }

        let mut summary = ReviewProgressSummary {
            shown_files: stats.len(),
            open_comments: total_open,
            addressed_comments: total_addressed,
            ..Default::default()
        };

        let mut marked_paths = self.store.paths_with_marked_hunks(self.session.id)?;
        let mut hunks_left_to_look_at = MAX_FILES_WITH_COUNTED_HUNKS;
        let mut entries = Vec::with_capacity(stats.len());
        for stat in stats {
            let saved = file_reviews.get(&stat.path);
            let Standing {
                status,
                shown_reviewed,
                rest_reviewed,
            } = self.standing(&stat, &marks);
            let base_bucket = classify_change(&stat, &self.attrs);
            let open_comments = open_by_path.get(stat.path.as_str()).copied().unwrap_or(0);
            let addressed_comments = addressed_by_path
                .get(stat.path.as_str())
                .copied()
                .unwrap_or(0);

            summary.total_additions += stat.additions;
            summary.total_deletions += stat.deletions;
            summary.pending_stats += usize::from(stat.stats_pending);
            // A file that is not among all changes any more is nothing that is left to review.
            if self.context.part.shows_all() || stat.whole.is_some() {
                summary.count(status);
                if status != DerivedStatus::Reviewed && !rest_reviewed {
                    summary.elsewhere.add(&stat.path);
                }
            }
            let started = status == DerivedStatus::Unreviewed
                && hunks_left_to_look_at > 0
                && marked_paths.remove(&stat.path);
            let marked_hunks = if started {
                hunks_left_to_look_at -= 1;
                // A file that cannot be read now has no hunk to show as reviewed.
                self.count_marked_hunks(&stat).unwrap_or(0)
            } else {
                0
            };
            let mut entry = ReviewedFileEntry {
                marked_hunks,
                has_snapshot: saved.is_some_and(|r| r.has_snapshot),
                stat,
                base_bucket,
                effective_bucket: base_bucket,
                status,
                open_comments,
                addressed_comments,
                shown_reviewed,
            };
            if entry.needs_attention() {
                entry.effective_bucket = TriageBucket::StaleOrFlagged;
            }
            entries.push(entry);
        }
        for stat in &outside {
            let status = self.standing_in(stat, &marks, false).status;
            summary.count(status);
            if status != DerivedStatus::Reviewed {
                summary.elsewhere.add(&stat.path);
            }
        }
        summary.commented_outside = self.commented_outside(&all_comments, &entries, &outside)?;
        self.note_whether_head_is_finished(&summary)?;

        Ok((entries, summary))
    }

    /// How many of the hunks the file of `stat` has now are marked reviewed. The marks of a file
    /// are kept by what a hunk changes and outlive the version they were made in, so only a
    /// diff says which of them are of a hunk that is still there. How much context the reader
    /// had, and whether changes of whitespace alone were shown, decides which changes were one
    /// hunk, so the other groupings are tried until one has a mark.
    fn count_marked_hunks(&self, stat: &FileChangeStat) -> Result<usize> {
        let saved = self.store.list_hunk_reviews(self.session.id, &stat.path)?;
        let read = self.read_changed_file(stat, false)?;
        let count = |opts: &DiffOptions| {
            let diff = Self::diff_of(&read, opts);
            let keys = self.hunk_keys(&read.stat, &diff);
            let marked = |key: &&String| saved.get(*key) == Some(&ReviewStatus::Reviewed);
            keys.iter().filter(marked).count()
        };
        let mut before = Vec::new();
        for ignore_whitespace in [false, true] {
            let options = DiffOptions {
                ignore_whitespace,
                ..DiffOptions::default()
            };
            let usual = count(&options);
            if usual > 0 {
                return Ok(usual);
            }
            let with_context = |context_lines| DiffOptions {
                context_lines,
                ..options.clone()
            };
            let apart = Self::diff_of(&read, &with_context(0));
            // Without a change of whitespace alone these are the same hunks once more.
            let places: Vec<_> = (apart.hunks.iter())
                .map(|h| (h.old_start, h.old_count, h.new_start, h.new_count))
                .collect();
            if ignore_whitespace && places == before {
                break;
            }
            before = places;
            let mut others: Vec<usize> = apart
                .hunks
                .windows(2)
                .map(|pair| {
                    let gap =
                        |a: u32, n: u32, b: u32| b.saturating_sub(a.saturating_add(n)) as usize;
                    let old = gap(pair[0].old_start, pair[0].old_count, pair[1].old_start);
                    let new = gap(pair[0].new_start, pair[0].new_count, pair[1].new_start);
                    // The least context that makes one hunk of the two.
                    old.max(new).div_ceil(2)
                })
                .filter(|&lines| lines <= config::MAX_CONTEXT_LINES)
                .chain([0])
                .collect();
            others.sort_unstable();
            others.dedup();
            others.truncate(MAX_HUNK_GROUPINGS);
            let whole = DiffOptions {
                expand_all_context: true,
                ..options.clone()
            };
            let marked = others
                .into_iter()
                .map(with_context)
                .chain([whole])
                .map(|opts| count(&opts))
                .find(|&marked| marked > 0);
            if let Some(marked) = marked {
                return Ok(marked);
            }
        }
        Ok(0)
    }

    /// The files with line comments to publish that are not among the committed changes of the
    /// review. `entries` and `outside` are all rows of a range.
    fn commented_outside(
        &self,
        comments: &[ReviewComment],
        entries: &[ReviewedFileEntry],
        outside: &[FileChangeStat],
    ) -> Result<BTreeSet<String>> {
        let mut paths: BTreeSet<String> = comments
            .iter()
            .filter(|c| {
                providers::publish_sends(c)
                    && matches!(c.anchor_kind, AnchorKind::Line | AnchorKind::Range)
            })
            .filter_map(|c| c.path.clone())
            .collect();
        if paths.is_empty() {
            return Ok(paths);
        }
        if !self.target.is_checked_out() {
            let all = self.context.part.shows_all();
            for entry in entries.iter().filter(|e| all || e.stat.whole.is_some()) {
                paths.remove(&entry.stat.path);
            }
            for row in outside {
                paths.remove(&row.path);
            }
        } else if self.context.on_base_branch || self.context.merge_base_oid.is_none() {
            // There is nothing to say what a pull request of this branch would change.
            paths.clear();
        } else {
            let committed =
                self.git
                    .list_change_rows(&self.context, &DiffTarget::CommittedOnly, None)?;
            for row in committed {
                paths.remove(&row.path);
            }
        }
        Ok(paths)
    }

    /// A head of a range counts as reviewed once every file of the whole range is, whatever
    /// part of it is shown. Only a mark that is taken back changes that again
    /// ([`Self::store_file_mark`]), never a listing: another window can still be at a head
    /// that was reviewed before. Written only when it is new.
    fn note_whether_head_is_finished(&self, summary: &ReviewProgressSummary) -> Result<()> {
        let Some(head) = self.context.head_oid.as_deref() else {
            return Ok(());
        };
        let finished = summary.total_files > 0 && summary.reviewed_files == summary.total_files;
        if self.target.is_checked_out() || !finished {
            return Ok(());
        }
        let session = self.session.id;
        let heads = self.store.reviewed_heads(session)?;
        if heads
            .iter()
            .any(|h| h.oid == head && h.finished_at.is_some())
        {
            return Ok(());
        }
        let merge_base = self.context.merge_base_oid.as_deref();
        self.store
            .note_head_finished(session, head, merge_base, false)
    }

    /// Lazily loads blobs, computes diff hunks, extracts AST changed symbols, and merges
    /// persisted hunk review states & inline comments for one focused file.
    pub fn load_focused_file(
        &self,
        stat: &FileChangeStat,
        diff_opts: &DiffOptions,
        allow_large: bool,
    ) -> Result<FocusedFileView> {
        self.load_shown_file(stat, diff_opts, allow_large, None)
            .map(|(view, _)| view)
    }

    /// The content of a changed row as it is now, for its diff.
    fn read_changed_file(&self, stat: &FileChangeStat, allow_large: bool) -> Result<ReadFile> {
        // A row with a submodule pointer is listed whole in "Since Last Review" (see
        // `GitRepository::list_changes`), so its body is not an interdiff either.
        let snapshot_bytes =
            if self.target == DiffTarget::SinceLastReview && stat.submodule.is_none() {
                self.store
                    .load_file_snapshot(self.session.id, &stat.path)?
                    // The path was a submodule when it was reviewed: that is no file content.
                    .filter(|snapshot| !is_submodule_snapshot(snapshot))
            } else {
                None
            };
        // The row may be of another version than the one read below: its stats come from what
        // was read. Only a submodule pointer has no content, and its stats are its own. In a
        // part of a range the file's row in all changes is completed too, because a mark is
        // stored with that one; both are of commits, so nothing can have moved on.
        let mut stat = if stat.is_submodule() || stat.whole.is_some() {
            self.completed_stat(stat)?.into_owned()
        } else {
            stat.clone()
        };

        // A submodule row comes back with empty blobs, read from nowhere: its diff has no
        // hunks, no symbols and no preview.
        let blobs = self.git.load_file_blobs(
            &self.context,
            &self.target,
            &stat,
            allow_large,
            snapshot_bytes.as_deref(),
        )?;
        self.apply_content_stats(&mut stat, &blobs, snapshot_bytes.is_some())?;
        Ok(ReadFile {
            stat,
            blobs: Arc::new(blobs),
            since_snapshot: snapshot_bytes.is_some(),
            behind: false,
        })
    }

    /// Whether the text of `blob` is the last one a deleted file had. Only a review that
    /// includes the working tree shows that: in the others such a file has no text.
    fn is_last_text(&self, blob: &SourceFileBlob) -> bool {
        self.target.includes_working_tree() && !blob.from_disk
    }

    /// Gives `stat` the stats of `blobs`, the two sides that are shown, so that a mark is
    /// stored for what the reviewer has in front of them, whatever row the file was asked for
    /// with. Every load goes through here, in every mode: the file on disk moves on without
    /// its row, and a branch or `HEAD` moves on without the text on screen. `since_snapshot`:
    /// the old side is what was last reviewed.
    fn apply_content_stats(
        &self,
        stat: &mut FileChangeStat,
        blobs: &FileBlobs,
        since_snapshot: bool,
    ) -> Result<()> {
        if stat.is_submodule() {
            return Ok(());
        }
        stat.apply_stats(blobs.stats_of(stat));
        // Nothing has changed since the review: this is the version that was reviewed, whose
        // mark is stored against what the file was compared with then.
        if since_snapshot
            && blobs.old_bytes == blobs.new_bytes
            && let Some(saved) = self
                .store
                .list_file_reviews(self.session.id)?
                .remove(&stat.path)
            && saved.status == ReviewStatus::Reviewed
        {
            stat.net_diff_hash = saved.net_diff_hash;
        }
        Ok(())
    }

    /// Gives `whole`, the row of a file in all changes of a range, the stats it has with the
    /// text of `shown` as its new side. A mark made in a part of the range is stored with that
    /// row, and `shown` is not the version the row names.
    fn apply_text_to_whole_row(
        &self,
        whole: &mut FileChangeStat,
        shown: &SourceFileBlob,
    ) -> Result<()> {
        let old = if whole.old_oid.is_some() {
            let read = self
                .git
                .load_file_blobs(&self.context, &self.target, whole, false, None)?;
            (read.old_bytes, read.old_size)
        } else {
            (None, 0)
        };
        let blobs = FileBlobs::of_sides(old, (shown.bytes.clone(), shown.size));
        whole.apply_stats(blobs.stats_of(whole));
        Ok(())
    }

    /// [`Self::read_changed_file`], but with the content of `shown` where the file has another
    /// one by now ([`shown_file`]). Either way the row is the one of the content.
    fn read_or_keep(
        &self,
        stat: &FileChangeStat,
        allow_large: bool,
        shown: Option<&ShownFile>,
    ) -> Result<ReadFile> {
        let read = self.read_changed_file(stat, allow_large);
        let Some(shown) = shown.filter(|shown| shown.path() == stat.path) else {
            return read;
        };
        let read = match (read, shown) {
            (Ok(read), _) => read,
            // The file cannot be read any more; what is on screen still can.
            (Err(_), ShownFile::Diff { stat, blobs }) => {
                return Ok(ReadFile {
                    stat: (**stat).clone(),
                    blobs: Arc::clone(blobs),
                    since_snapshot: false,
                    behind: true,
                });
            }
            (Err(e), ShownFile::Source(_)) => return Err(e),
        };
        let same_new = read.blobs.new_bytes.as_deref() == shown.content();
        Ok(match shown {
            // What was last reviewed is the reviewer's own doing: only the file's side is kept.
            ShownFile::Diff { stat, blobs } if read.since_snapshot && !same_new => {
                let blobs = FileBlobs::of_sides(
                    (read.blobs.old_bytes.clone(), read.blobs.old_size),
                    (blobs.new_bytes.clone(), blobs.new_size),
                );
                let mut stat = (**stat).clone();
                self.apply_content_stats(&mut stat, &blobs, true)?;
                ReadFile {
                    stat,
                    blobs: Arc::new(blobs),
                    since_snapshot: true,
                    behind: true,
                }
            }
            ShownFile::Diff { stat, blobs }
                if !read.since_snapshot
                    && !(same_new && read.blobs.old_bytes == blobs.old_bytes) =>
            {
                ReadFile {
                    stat: (**stat).clone(),
                    blobs: Arc::clone(blobs),
                    since_snapshot: false,
                    behind: true,
                }
            }
            // The Source view of a file that was deleted before it was opened shows its last
            // version, which is not what the file has become.
            ShownFile::Source(blob)
                if !same_new
                    && !(read.stat.kind == git::FileChangeKind::Deleted
                        && self.is_last_text(blob)) =>
            {
                let blobs = FileBlobs::of_sides(
                    (read.blobs.old_bytes.clone(), read.blobs.old_size),
                    (blob.bytes.clone(), blob.size),
                );
                let mut stat = read.stat;
                if stat.kind == git::FileChangeKind::Deleted {
                    // Deleted since: the version shown is still there.
                    stat.kind = git::FileChangeKind::Modified;
                }
                self.apply_content_stats(&mut stat, &blobs, read.since_snapshot)?;
                // The blob the row names is what the file has become, not the text shown. The
                // marks of a range go by the version they were made for, so there it is named.
                stat.new_oid = match blob.bytes.as_deref() {
                    _ if self.target.is_checked_out() => None,
                    Some(bytes) => Some(self.git.blob_id(bytes)?),
                    None => Some(NOT_READ.to_string()),
                };
                if let Some(whole) = stat.whole.as_deref_mut() {
                    self.apply_text_to_whole_row(whole, blob)?;
                    whole.new_oid.clone_from(&stat.new_oid);
                }
                ReadFile {
                    stat,
                    blobs: Arc::new(blobs),
                    since_snapshot: read.since_snapshot,
                    behind: true,
                }
            }
            _ => read,
        })
    }

    /// The hunks of what was read.
    fn diff_of(read: &ReadFile, diff_opts: &DiffOptions) -> FileDiff {
        let (stat, blobs) = (&read.stat, &read.blobs);
        let mut diff = if blobs.is_binary || blobs.truncated {
            FileDiff {
                path: stat.path.clone(),
                old_path: stat.old_path.clone(),
                is_binary: blobs.is_binary,
                truncated: blobs.truncated,
                total_old_lines: 0,
                total_new_lines: 0,
                additions: 0,
                deletions: 0,
                hunks: Vec::new(),
                hidden_after: 0,
            }
        } else if read.since_snapshot {
            compute_interdiff(&stat.path, &blobs.old_text, &blobs.new_text, diff_opts)
        } else {
            compute_file_diff(
                &stat.path,
                stat.old_path.as_deref(),
                &blobs.old_text,
                &blobs.new_text,
                diff_opts,
            )
        };
        diff.is_binary = blobs.is_binary;
        diff.truncated = blobs.truncated;
        diff
    }

    /// [`Self::load_focused_file`] of a file that is on screen as `shown`: when its content is
    /// another one by now, the view is of the version shown, with the review state and comments
    /// stored since. The second value says whether it is behind the file.
    pub fn load_shown_file(
        &self,
        stat: &FileChangeStat,
        diff_opts: &DiffOptions,
        allow_large: bool,
        shown: Option<&ShownFile>,
    ) -> Result<(FocusedFileView, bool)> {
        let read = self.read_or_keep(stat, allow_large, shown)?;
        let file_diff = Self::diff_of(&read, diff_opts);
        let ReadFile {
            stat,
            blobs,
            behind,
            ..
        } = read;

        let (stat, marks) = self.ready_for_standing(stat)?;
        let file_saved: Option<&FileReviewRecord> = marks.records.get(&stat.path);
        let saved_hunks = self.store.list_hunk_reviews(self.session.id, &stat.path)?;
        let hunk_keys = self.hunk_keys(&stat, &file_diff);
        let Standing {
            status: file_status,
            shown_reviewed,
            ..
        } = self.standing(&stat, &marks);
        let (hunk_statuses, hunk_progress) =
            derive_hunk_statuses(file_saved, file_status, &saved_hunks, &hunk_keys);

        let (symbols, changed_symbols) = Self::symbols_of(&stat, &blobs, &file_diff);
        let comments = self.comments_of_part(&stat.path)?;
        let preview = Self::preview_of(&stat, &blobs);

        let view = FocusedFileView {
            preview,
            stat,
            blobs,
            diff: file_diff,
            hunk_statuses,
            hunk_progress,
            symbols,
            changed_symbols,
            file_status,
            shown_reviewed,
            comments,
        };
        Ok((view, behind))
    }

    /// The outline of the new version of a changed file, and what `diff` changed in it.
    fn symbols_of(
        stat: &FileChangeStat,
        blobs: &FileBlobs,
        diff: &FileDiff,
    ) -> (Vec<AstSymbol>, Vec<ChangedSymbol>) {
        if blobs.is_binary || blobs.truncated {
            return (Vec::new(), Vec::new());
        }
        let symbols = extract_symbols(&stat.path, &blobs.new_text);
        let (old, new) = (&blobs.old_text, &blobs.new_text);
        let changed = Self::changed_symbols_in(&stat.path, diff, old, new, &symbols);
        (symbols, changed)
    }

    /// What the two sides of a changed file can be previewed as.
    fn preview_of(stat: &FileChangeStat, blobs: &FileBlobs) -> DiffPreview {
        // A side exists when its blob does: an added file has no old side to preview. A blob
        // over its read cap has a size but no bytes, and still names what it is. Only such a
        // side counts as cut off: bytes that were read are whole, also past the load limit.
        let exists = |bytes: Option<&[u8]>, size: u64| bytes.is_some() || size > 0;
        let side = |path: &str, bytes: Option<&[u8]>, size: u64| {
            exists(bytes, size)
                .then(|| inspect_blob(path, bytes, size, bytes.is_none()))
                .flatten()
        };
        let mut preview = DiffPreview {
            old: side(
                stat.old_path.as_deref().unwrap_or(&stat.path),
                blobs.old_bytes.as_deref(),
                blobs.old_size,
            ),
            new: side(&stat.path, blobs.new_bytes.as_deref(), blobs.new_size),
        };
        // The preview is of the file as it is now. When that is not previewable (renamed to
        // another type, replaced by something else), what it used to be is not offered.
        if preview.new.is_none() && exists(blobs.new_bytes.as_deref(), blobs.new_size) {
            preview.old = None;
        }
        preview
    }

    /// What `diff` changed among `symbols`, those of the new text, and what it removed.
    fn changed_symbols_in(
        path: &str,
        diff: &FileDiff,
        old_text: &str,
        new_text: &str,
        symbols: &[AstSymbol],
    ) -> Vec<ChangedSymbol> {
        let (old_lines, new_lines) = diff.changed_line_sets();
        changed_symbols_against(path, old_text, (new_text, symbols), &old_lines, &new_lines)
    }

    /// The comments on `path` for a view of its changes in the part of the review that is
    /// shown. A comment on a line of a side that is another version there is left out: the
    /// line of that number is not the one it was written on.
    fn comments_of_part(&self, path: &str) -> Result<Vec<ReviewComment>> {
        let mut comments = self.store.list_comments(self.session.id, Some(path))?;
        let head = self.context.head_oid.as_deref();
        comments.retain(|c| !self.context.part.has_no_line_of(c, head));
        Ok(comments)
    }

    /// Lists all repository file paths visible under the active `DiffTarget`, respecting `.gitignore`.
    pub fn list_repo_files(&self) -> Result<Vec<String>> {
        self.git.list_repo_files(&self.context, &self.target)
    }

    /// [`Self::list_repo_files`] with the file-count cap, for Repo View's tree: `truncated`
    /// says that the list is incomplete.
    pub fn list_repo_files_bounded(&self) -> Result<crate::git::RepoFileListing> {
        self.git
            .list_repo_files_bounded(&self.context, &self.target)
    }

    /// Works out what the review changes in the file whose text `source` shows: its
    /// [`change`](SourceFileView::change), which a mark is stored for, and the gutter
    /// [`WorkspaceView::Repo`](crate::workspace_view::WorkspaceView) draws beside the text.
    /// Both are of that very text, also when the file has another one by now. `stat` is the
    /// changed row of the file, and `allow_large` what `source` was read with. No hunk review
    /// state is computed.
    pub fn compare_source(
        &self,
        source: &mut SourceFileView,
        stat: &FileChangeStat,
        diff_opts: &DiffOptions,
        allow_large: bool,
    ) -> Result<crate::workspace_view::SourceDiffGutter> {
        let shown = ShownFile::of_source(source).filter(|_| !stat.is_submodule());
        let read = self.read_or_keep(stat, allow_large, shown.as_ref())?;
        let diff = Self::diff_of(&read, diff_opts);
        let gutter = crate::workspace_view::SourceDiffGutter::compute(
            &read.stat.path,
            &diff,
            &source.comments,
        );
        // A text that is shown cut off is no version to compare with, so the file was read once
        // more: it is marked only if that gave the same.
        let blob = &source.blob;
        let same = match (read.blobs.new_bytes.as_deref(), blob.bytes.as_deref()) {
            (Some(read), Some(shown)) => read == shown,
            (None, None) => read.blobs.new_size == blob.size,
            (None, Some(_)) => {
                read.stat.kind == git::FileChangeKind::Deleted && self.is_last_text(blob)
            }
            (Some(_), None) => false,
        };
        source.change = if same {
            let deleted = read.blobs.new_bytes.is_none();
            // The text of a deleted file is all that was removed, so nothing in it stands out.
            let changed_symbols = (!deleted && !read.blobs.is_binary && !read.blobs.truncated)
                .then(|| {
                    Self::changed_symbols_in(
                        &read.stat.path,
                        &diff,
                        &read.blobs.old_text,
                        &read.blobs.new_text,
                        &source.symbols,
                    )
                });
            let (stat, marks) = self.ready_for_standing(read.stat)?;
            let Standing {
                status: file_status,
                shown_reviewed,
                ..
            } = self.standing(&stat, &marks);
            Some(Box::new(SourceChange {
                shown_reviewed,
                deleted,
                changed_symbols,
                stat,
                diff,
                file_status,
            }))
        } else {
            None
        };
        Ok(gutter)
    }

    /// Blames `request` for the file in the pane: which commit last changed each line of the
    /// range, with the working tree's uncommitted edits overlaid. `now` is the clock the age
    /// buckets are judged by, so a frame reads none.
    pub fn blame_file(
        &self,
        request: &crate::blame::BlameRequest,
        now: i64,
    ) -> Result<crate::blame::BlameFile> {
        crate::blame::blame_file(&self.git, &self.context, &self.target, request, now)
    }

    /// Reads a read-only source file as it is at `rev`, never the working tree: the Source
    /// view of an older version, which "Blame parent commit" shows. Comments belong to the
    /// file in the review, so this view has none.
    pub fn load_source_file_at_rev(
        &self,
        path: &str,
        rev: &str,
        allow_large: bool,
    ) -> Result<SourceFileView> {
        let blob = self.git.read_repo_file_at_rev(path, rev, allow_large)?;
        let symbols = if blob.is_binary || blob.truncated {
            Vec::new()
        } else {
            extract_symbols(path, &blob.text)
        };
        let cut = blob.truncated && blob.bytes.is_none();
        let preview = inspect_blob(path, blob.bytes.as_deref(), blob.size, cut);
        Ok(SourceFileView {
            preview,
            path: path.to_string(),
            blob: Arc::new(blob),
            symbols,
            comments: Vec::new(),
            change: None,
        })
    }

    /// Lazily loads a read-only source file view (full text, full-file AST symbol outline, and
    /// any comments anchored to `path`), respecting `MAX_SYNTAX_HIGHLIGHT_BYTES` and `MAX_FILE_BYTES`.
    pub fn load_source_file(&self, path: &str, allow_large: bool) -> Result<SourceFileView> {
        self.load_shown_source(path, allow_large, None)
            .map(|(view, _)| view)
    }

    /// [`Self::load_source_file`] of a file that is on screen as `shown`, as
    /// [`Self::load_shown_file`] keeps it.
    pub fn load_shown_source(
        &self,
        path: &str,
        allow_large: bool,
        shown: Option<&ShownFile>,
    ) -> Result<(SourceFileView, bool)> {
        let read = self
            .git
            .read_repo_file(&self.context, &self.target, path, allow_large);
        let kept = shown
            .filter(|shown| shown.path() == path)
            .filter(|shown| {
                read.as_ref()
                    .map_or(true, |now| shown.is_behind_source(now, &self.target))
            })
            .and_then(|shown| Some((shown.content()?, shown.is_from_disk(&self.target))));
        let behind = kept.is_some();
        let blob = match kept {
            Some((content, from_disk)) => {
                SourceFileBlob::of_content(path, content.to_vec(), from_disk)
            }
            None => read?,
        };
        let symbols = if blob.is_binary || blob.truncated {
            Vec::new()
        } else {
            extract_symbols(path, &blob.text)
        };
        let comments = self.comments_of_part(path)?;
        // Bytes that were read are whole: only a file with none was cut off.
        let cut = blob.truncated && blob.bytes.is_none();
        let preview = inspect_blob(path, blob.bytes.as_deref(), blob.size, cut);
        let view = SourceFileView {
            preview,
            path: path.to_string(),
            blob: Arc::new(blob),
            symbols,
            comments,
            change: None,
        };
        Ok((view, behind))
    }

    /// Whether the file on screen as `shown` has another content by now
    /// ([`GitRepository::shown_file_changed`]).
    pub fn shown_file_changed(&self, shown: &ShownFile) -> bool {
        self.git
            .shown_file_changed(&self.context, &self.target, shown)
    }

    /// Marks the file in a pane with `status`, for the version `change` shows of it
    /// ([`FocusedFileView::change`], [`SourceFileView::change`]), persisting all its hunk hashes
    /// and, when marking `Reviewed`, a compressed snapshot for `Since Last Review Pass`.
    ///
    /// The hash stored is the one of the content shown: the file is reviewed as long as its
    /// change hashes to that. A loaded file is the only thing that can be marked, never a row
    /// of the change list, which need not be of the version on screen; a view whose row was
    /// replaced by one without stats is refused with an error and nothing is stored.
    ///
    /// In a part of a range the mark covers what the part shows. It completes the file only
    /// when the rest of it was reviewed before ([`crate::review_scope`]); the outcome says so.
    pub fn mark_shown_file(
        &self,
        change: &ShownChange<'_>,
        status: ReviewStatus,
    ) -> Result<MarkOutcome> {
        let stat = change.stat;
        self.start_marking(stat, status)?;
        self.store.write(|| {
            let outcome = self.store_file_mark(change, status)?;
            self.set_hunks(stat, &self.hunk_keys(stat, change.diff), status)?;
            // Marked in a part, a hunk is one of all changes only as far as the file is.
            if outcome == MarkOutcome::Complete && self.in_part() {
                self.set_hunks(stat, &hunk_hashes(change.diff), status)?;
            }
            Ok(outcome)
        })
    }

    /// Stores `status` for the hunks of `stat` under `keys`. In a range a hunk that is not
    /// reviewed any more takes the marks of the same edit elsewhere in the file with it.
    fn set_hunks(
        &self,
        stat: &FileChangeStat,
        keys: &[String],
        status: ReviewStatus,
    ) -> Result<()> {
        let session = self.session.id;
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        if status != ReviewStatus::Reviewed && !self.target.is_checked_out() {
            self.store.reopen_hunks(session, &stat.path, &keys)?;
        }
        self.store
            .set_all_hunks_review(session, &stat.path, &keys, status)
    }

    /// The keys the hunks of `diff`, the change of `stat`, are marked under. Where a part of a
    /// range is shown they name that change, because the hash of a hunk is also that of the
    /// same edit anywhere else in the file.
    fn hunk_keys(&self, stat: &FileChangeStat, diff: &FileDiff) -> Vec<String> {
        if self.target.is_checked_out() {
            return diff.hunks.iter().map(|h| h.hunk_hash.clone()).collect();
        }
        let hashes = hunk_hashes(diff);
        if !self.in_part() {
            return hashes;
        }
        let sides = Sides::of(stat);
        hashes.iter().map(|hash| sides.hunk_key(hash)).collect()
    }

    /// Stores a mark of the change shown for its file, or for what is shown alone.
    fn store_file_mark(
        &self,
        change: &ShownChange<'_>,
        status: ReviewStatus,
    ) -> Result<MarkOutcome> {
        let stat = change.stat;
        let (session, path) = (self.session.id, stat.path.as_str());
        // A submodule row has no file content: what is kept for "Since Last Review" is the
        // commit it pointed at.
        let pointer = stat.submodule.as_ref().filter(|_| stat.is_submodule());
        let pointer_snapshot = pointer.map(submodule_snapshot);
        let write = |status: ReviewStatus| RecordWrite {
            status,
            net_diff_hash: stat.review_hash(),
            blob_oid: stat.new_oid.as_deref(),
            snapshot: (status == ReviewStatus::Reviewed)
                .then(|| pointer_snapshot.as_deref().or(change.content))
                .flatten(),
        };
        if self.target.is_checked_out() {
            let record = write(status);
            self.store.set_file_review(
                session,
                path,
                record.status,
                record.net_diff_hash,
                record.blob_oid,
                record.snapshot,
            )?;
            return Ok(MarkOutcome::Complete);
        }

        let marks = self.stored_marks(Some(stat))?;
        let plan = range_marks::plan(stat, self.in_part(), &marks.of(stat), status);
        let record = plan.record.map(write);
        self.store
            .set_range_mark(session, path, record.as_ref(), &plan.side)?;
        let shown = Sides::of(stat);
        self.store
            .forget_part_hunks(session, path, self.in_part().then_some(&shown))?;
        if status != ReviewStatus::Reviewed
            && plan.outcome == MarkOutcome::Complete
            && let Some(head) = self.context.head_oid.as_deref()
        {
            self.store.note_head_unfinished(session, head)?;
        }
        Ok(plan.outcome)
    }

    /// Refuses a mark that cannot be stored: of a row without stats, or in a part of the review
    /// that has none ([`ResolvedPart::mark_refusal`]). Remembers that this head of a range is
    /// being reviewed.
    fn start_marking(&self, stat: &FileChangeStat, status: ReviewStatus) -> Result<()> {
        Self::require_stats(stat)?;
        if let Some(refusal) = self.context.part.mark_refusal() {
            return Err(CoreError::InvalidOperation(refusal.to_string()));
        }
        if status == ReviewStatus::Reviewed
            && !self.target.is_checked_out()
            && let Some(head) = self.context.head_oid.as_deref()
        {
            let merge_base = self.context.merge_base_oid.as_deref();
            self.store
                .note_head_started(self.session.id, head, merge_base)?;
        }
        Ok(())
    }

    /// Marks a single hunk of the change shown with `status`. When all its hunks are now
    /// `Reviewed` that is a mark of the file, and when one is taken back the file is not
    /// reviewed any more. What can be marked is as for [`Self::mark_shown_file`].
    pub fn mark_shown_hunk(
        &self,
        change: &ShownChange<'_>,
        hunk_index: usize,
        status: ReviewStatus,
    ) -> Result<MarkOutcome> {
        let (stat, diff) = (change.stat, change.diff);
        if hunk_index >= diff.hunks.len() {
            return Ok(MarkOutcome::Complete);
        }
        self.start_marking(stat, status)?;
        self.store
            .write(|| self.store_hunk_mark(change, hunk_index, status))
    }

    fn store_hunk_mark(
        &self,
        change: &ShownChange<'_>,
        hunk_index: usize,
        status: ReviewStatus,
    ) -> Result<MarkOutcome> {
        let (stat, diff) = (change.stat, change.diff);
        let session = self.session.id;
        let keys = self.hunk_keys(stat, diff);
        let key = &keys[hunk_index];
        let marks = self.stored_marks(Some(stat))?;
        let standing = self.standing(stat, &marks);
        let saved = self.store.list_hunk_reviews(session, &stat.path)?;
        let takes_back = matches!(status, ReviewStatus::Unreviewed | ReviewStatus::Question);
        let was_read = standing.status == DerivedStatus::Reviewed || standing.shown_reviewed;
        if takes_back && was_read {
            // The other hunks were marked with the file, not each: they stay marked.
            let others: Vec<&str> = keys
                .iter()
                .map(String::as_str)
                .filter(|key| !saved.contains_key(*key))
                .collect();
            self.store.set_all_hunks_review(
                session,
                &stat.path,
                &others,
                ReviewStatus::Reviewed,
            )?;
            self.store_file_mark(change, ReviewStatus::Unreviewed)?;
        } else if takes_back
            && standing.status == DerivedStatus::Stale
            && !self.target.is_checked_out()
            && !self.in_part()
            && saved.get(key) == Some(&ReviewStatus::Reviewed)
        {
            // It was read with an earlier version of the file, which is not read whole now.
            self.store_file_mark(change, ReviewStatus::Unreviewed)?;
        }
        self.set_hunks(stat, std::slice::from_ref(key), status)?;
        let hashes = hunk_hashes(diff);
        if self.in_part() && status != ReviewStatus::Reviewed {
            self.set_hunks(stat, &hashes[hunk_index..=hunk_index], status)?;
        }

        // Check whether every hunk in the file is now Reviewed.
        let saved_hunks = self.store.list_hunk_reviews(session, &stat.path)?;
        let all_reviewed = keys
            .iter()
            .all(|key| saved_hunks.get(key) == Some(&ReviewStatus::Reviewed));
        if all_reviewed {
            let outcome = self.store_file_mark(change, ReviewStatus::Reviewed)?;
            if outcome == MarkOutcome::Complete && self.in_part() {
                self.set_hunks(stat, &hashes, ReviewStatus::Reviewed)?;
            }
            Ok(outcome)
        } else if status == ReviewStatus::Flagged {
            self.store_file_mark(change, ReviewStatus::Flagged)
        } else {
            Ok(MarkOutcome::Complete)
        }
    }

    /// The GitHub repository `#123` refers to: the primary remote, when it is on GitHub. A
    /// remote on another host name (GitHub Enterprise) counts when it is the host configured
    /// as `[github] host`, and from then on once a sync reached GitHub through it: the store
    /// remembers the host, so the links do not depend on who passes the configuration.
    fn github_repo(
        &self,
        pr: Option<&PullRequestInfo>,
        configured_host: Option<&str>,
    ) -> Option<GitHubRepoRef> {
        let repo = parse_github_remote(&self.review_remote_url()?)?;
        let remembered = || {
            self.store
                .github_remote_host()
                .ok()
                .flatten()
                .is_some_and(|host| host.eq_ignore_ascii_case(&repo.host))
        };
        (is_github_host(&repo.host, configured_host)
            || pr.is_some_and(|p| p.provider.starts_with("github"))
            || remembered())
        .then_some(repo)
    }

    /// The repository the link patterns are of, as Settings names it: `acme/app` where it is on
    /// a host GlintDiff reads patterns from, else the name of its folder.
    pub fn pattern_repository_name(&self, configured_host: Option<&str>) -> String {
        self.github_repo(None, configured_host).map_or_else(
            || self.context.repository_name(),
            |repo| format!("{}/{}", repo.owner, repo.repo),
        )
    }

    /// Every link pattern there is for this repository: its own, the ones a sync read from its
    /// host, and `config`'s for all repositories ([`issue_links`]). Reads no network.
    pub fn issue_links(
        &self,
        config: &IssueLinksConfig,
        configured_host: Option<&str>,
    ) -> Result<IssueLinks> {
        Ok(IssueLinks {
            repository: self.store.list_autolinks()?,
            host: self.host_patterns(config, configured_host)?,
            all: config.clone(),
        })
    }

    /// Where the patterns of the repository's host stand, as the last sync left them.
    fn host_patterns(
        &self,
        config: &IssueLinksConfig,
        configured_host: Option<&str>,
    ) -> Result<HostSide> {
        if let Some(why) = config.host_left_out() {
            return Ok(why);
        }
        let Some(remote_url) = self.review_remote_url() else {
            return Ok(HostSide::NoHost);
        };
        let Some(of) = providers::hosted_repository(&remote_url) else {
            return Ok(HostSide::NotOffered {
                host: "the place its remote is at".to_string(),
            });
        };
        Ok(match self.store.host_patterns(&of)? {
            Some(read) => HostSide::Read(read),
            None if self.github_repo(None, configured_host).is_some() => HostSide::NotAsked,
            None => HostSide::NotOffered { host: of.host },
        })
    }

    /// The resolver that recognises and links issue references in this repository: the
    /// patterns that count here ([`IssueLinks::listed`]), plus the GitHub remote. Reads no
    /// network.
    pub fn link_resolver(
        &self,
        config: &IssueLinksConfig,
        pr: Option<&PullRequestInfo>,
        configured_host: Option<&str>,
    ) -> Result<LinkResolver> {
        Ok(LinkResolver::of(
            &self.issue_links(config, configured_host)?,
            self.github_repo(pr, configured_host),
        ))
    }

    /// Every issue reference of the review, highest-priority source first: branch name, PR
    /// title, PR description, commit subjects, commit bodies and trailers. PR sources are used
    /// only when `pr` is given (cached or just synced).
    pub fn review_references(
        &self,
        resolver: &LinkResolver,
        pr: Option<&PullRequestInfo>,
    ) -> Vec<IssueReference> {
        // Commits are listed newest first; the first commit of a branch usually names its issue.
        let commits: Vec<(&str, &str)> = self
            .context
            .commits
            .iter()
            .rev()
            .map(|c| (c.summary.as_str(), c.body.as_str()))
            .collect();
        // A pull request review is named after the pull request, not after a branch: the
        // branch that names its issues is the pull request's head branch, and its own number
        // is known even before the host has been asked.
        let key = self.pull_request_key();
        // A comparison's session name may hold text the branch does not (its worktree id), and a
        // pull request's branch comes with the pull request: references are read from the
        // branch the review compares.
        let branch = review_branch(&self.context, pr);
        collect_references(
            resolver,
            branch,
            pr.map(|p| p.title.as_str()),
            pr.map(|p| p.body.as_str()),
            &commits,
            pr.map(|p| p.number).or(key.map(|k| k.number())),
        )
    }

    /// The keys of [`Self::review_references`], with the patterns that count here and no
    /// GitHub host override.
    pub fn extract_branch_issue_keys(
        &self,
        config: &IssueLinksConfig,
        pr: Option<&PullRequestInfo>,
    ) -> Vec<String> {
        let resolver = self.link_resolver(config, pr, None).unwrap_or_default();
        self.review_references(&resolver, pr)
            .into_iter()
            .map(|r| r.key)
            .collect()
    }

    /// Builds the review's external context from what is stored: references, their cached
    /// details, the primary issue and the resolver that links them.
    fn external_context(
        &self,
        config: &IssueLinksConfig,
        pull_request: Option<PullRequestInfo>,
        configured_host: Option<&str>,
    ) -> Result<ExternalReviewContext> {
        let links = self.link_resolver(config, pull_request.as_ref(), configured_host)?;
        let references = self.review_references(&links, pull_request.as_ref());
        let issue_pin = self.store.get_issue_pin(self.session.id)?;
        let mut failed = None;
        let context =
            ExternalReviewContext::assemble(links, pull_request, references, issue_pin, |key| {
                match self.store.get_issue_cache(key) {
                    Ok(issue) => issue,
                    Err(e) => {
                        failed.get_or_insert(e);
                        None
                    }
                }
            });
        match failed {
            Some(e) => Err(e),
            None => Ok(context),
        }
    }

    /// Reads cached PR metadata, the review's issue references and their cached details from
    /// `.git/glintdiff.db` without performing any network calls. `config` has the link patterns
    /// for all repositories.
    pub fn load_cached_external_context(
        &self,
        config: &IssueLinksConfig,
    ) -> Result<ExternalReviewContext> {
        self.external_context(config, self.stored_pull_request()?, None)
    }

    /// The pull request of this review as it was read last. One that was stored for a review
    /// that has none ([`without_pull_request`]) is somebody else's and is left out, so nothing
    /// shows it and nothing is sent to it.
    fn stored_pull_request(&self) -> Result<Option<PullRequestInfo>> {
        match without_pull_request(&self.context, &self.target) {
            Some(_) => Ok(None),
            None => self.store.get_pr_cache(self.session.id),
        }
    }

    /// Pins the review's primary issue, clears it, or goes back to deducing it. The choice is
    /// stored for this review session.
    pub fn set_issue_pin(&self, pin: &IssuePin) -> Result<()> {
        self.store.set_issue_pin(self.session.id, pin)
    }

    /// The URL of the remote an autolink import reads from, or why there is nothing to import
    /// from. Reads no network.
    pub fn autolink_import_remote(&self) -> Result<String> {
        self.git
            .primary_remote_url()
            .ok_or_else(|| CoreError::AutolinkImport {
                reason: "this repository has no Git remote to import autolinks from".into(),
                cli_hint: "add them with `glintdiff autolink add` instead".into(),
            })
    }

    /// Reads the autolink references of the repository's GitHub remote, for an import that was
    /// asked for by hand. Stores nothing.
    pub fn fetch_github_autolinks(
        &self,
        config: &AppConfig,
    ) -> Result<(GitHubRepoRef, Vec<Autolink>)> {
        fetch_github_autolinks(&self.autolink_import_remote()?, config)
    }

    /// Fetches fresh Pull Request metadata (GitHub) and the details of the review's issue
    /// references using the providers configured in `config`, updating `.git/glintdiff.db`
    /// cache tables. A GitHub number is read through the GitHub provider, a key whose pattern
    /// points at the configured Jira site through the Atlassian provider; a reference of any
    /// other pattern is a link only.
    pub fn sync_external_context(&self, config: &AppConfig) -> Result<SyncReport> {
        let mut warnings = Vec::new();
        let mut host = HostState::NotAsked;
        let mut failures = Vec::new();
        let mut pull_request = self.stored_pull_request()?;
        let no_pull_request = without_pull_request(&self.context, &self.target);
        // The remote that hosts what is reviewed: a pull request's own remote, else the primary.
        let remote_url = self.review_remote_url();
        let configured_host = config.github.host.as_deref();

        // 1. Sync GitHub Pull Request metadata if a remote URL is present. A pull request
        //    review is looked up by its number; a branch review asks for the branch's pull
        //    request; a review of anything else asks for none.
        if let Some(remote_url) = remote_url.as_deref() {
            let mut github_answered = false;
            let mut newer = None;
            let provider = no_pull_request
                .is_none()
                .then(|| build_github_provider(remote_url, config, self.git.workdir()));
            match provider {
                None => {}
                Some(Ok(provider)) => {
                    let synced = match self.pull_request_key() {
                        Some(key) => {
                            self.sync_pull_request(&key, provider.as_ref())
                                .map(|(pr, moved)| {
                                    newer.clone_from(&moved);
                                    warnings.extend(moved);
                                    Some(pr)
                                })
                        }
                        None => self
                            .sync_pull_request_of_branch(pull_request.as_ref(), provider.as_ref())
                            .map(|(pr, gone)| {
                                newer.clone_from(&gone);
                                warnings.extend(gone);
                                pr
                            }),
                    };
                    match synced {
                        Ok(found) => {
                            pull_request = found.or(pull_request);
                            github_answered = true;
                            host = HostState::Answered {
                                at: chrono::Utc::now(),
                                moved: newer,
                            };
                        }
                        Err(e) => {
                            host = HostState::Failed(SyncFailure::of(None, &e));
                            warnings.push(format!("GitHub sync: {e}"));
                        }
                    }
                }
                Some(Err(e)) => {
                    host = HostState::Failed(SyncFailure::of(None, &e));
                    warnings.push(format!("GitHub provider: {e}"));
                }
            }
            // Remember a GitHub host that its name does not give away, so `#123` stays a
            // link when the context is read back without the configuration.
            if let Some(repo) = parse_github_remote(remote_url)
                && (github_answered || is_github_host(&repo.host, configured_host))
                && !is_github_host(&repo.host, None)
            {
                self.store.set_github_remote_host(&repo.host)?;
            }
        } else if let Some(key) = self.pull_request_key() {
            // Nobody can be asked, which is not the same as nothing new.
            let gone =
                CoreError::PullRequest(providers::remote_is_gone(key.number(), key.remote()));
            host = HostState::Failed(SyncFailure::of(None, &gone));
            warnings.push(format!("GitHub sync: {gone}"));
        }

        // 2. Read the link patterns of the host, which the references are found with.
        let unread_patterns = match (&remote_url, &host) {
            (None, _) => None,
            // A host that has just failed to answer is not asked again.
            (Some(remote_url), HostState::Failed(failure)) => {
                let why = format!(
                    "it asked for the pull request first, and that failed. {}",
                    failure.message
                );
                self.host_patterns_not_asked_for(config, remote_url, &why)?;
                None
            }
            (Some(remote_url), _) => self.sync_host_patterns(config, remote_url)?,
        };

        // 3. Find the references across branch name, commits, and (newly fetched) PR text.
        let found =
            self.external_context(&config.issue_links, pull_request.clone(), configured_host)?;
        // 4. Fetch their details from the provider each one belongs to: the primary issue
        //    first, and only references some provider can answer for.
        let jira_host = config.atlassian.base_url.as_deref().and_then(template_host);
        let to_fetch = found.fetch_plan(jira_host.as_deref(), MAX_SYNCED_ISSUES);
        let for_github = |route: IssueRoute| route == IssueRoute::GitHub;
        let for_atlassian = |route: IssueRoute| route == IssueRoute::Atlassian;

        let fetch = |provider: &dyn IssueTrackerProvider,
                     label: &str,
                     key: &str,
                     warnings: &mut Vec<String>,
                     failures: &mut Vec<SyncFailure>| {
            match provider.fetch_issue(key) {
                Ok(Some(issue)) => self.store.upsert_issue_cache(&issue),
                Ok(None) => Ok(()),
                Err(e) => {
                    failures.push(SyncFailure::of(Some(key), &e));
                    warnings.push(format!("{label} sync ({key}): {e}"));
                    Ok(())
                }
            }
        };

        if to_fetch.iter().any(|(_, route)| for_github(*route))
            && let Some(remote_url) = remote_url.as_deref()
        {
            match build_github_issue_provider(remote_url, config) {
                Ok(Some(provider)) => {
                    for (key, _) in to_fetch.iter().filter(|(_, route)| for_github(*route)) {
                        fetch(
                            provider.as_ref(),
                            "GitHub",
                            key,
                            &mut warnings,
                            &mut failures,
                        )?;
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    let keys = to_fetch.iter().filter(|(_, route)| for_github(*route));
                    failures.extend(keys.map(|(key, _)| SyncFailure::of(Some(key), &e)));
                    warnings.push(format!("GitHub provider: {e}"));
                }
            }
        }
        if to_fetch.iter().any(|(_, route)| for_atlassian(*route)) {
            match build_atlassian_provider(config, self.git.workdir()) {
                Ok(Some(provider)) => {
                    for (key, _) in to_fetch.iter().filter(|(_, route)| for_atlassian(*route)) {
                        fetch(
                            provider.as_ref(),
                            "Atlassian",
                            key,
                            &mut warnings,
                            &mut failures,
                        )?;
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    let keys = to_fetch.iter().filter(|(_, route)| for_atlassian(*route));
                    failures.extend(keys.map(|(key, _)| SyncFailure::of(Some(key), &e)));
                    warnings.push(format!("Atlassian provider: {e}"));
                }
            }
        }

        // Last, because the apps show the first one, and what failed matters more.
        warnings.extend(unread_patterns);
        warnings.extend(no_pull_request);

        // 5. Read everything back from the cache, so a failed fetch falls back to what was
        //    stored before.
        let context = self.external_context(&config.issue_links, pull_request, configured_host)?;
        Ok(SyncReport {
            context,
            warnings,
            host,
            failures,
        })
    }

    /// Reads the link patterns the repository at `remote_url` has on its host, when the setting
    /// is on and it is a host GlintDiff reads them from. Gives a warning back when they could
    /// not be read; what was read before stays then. A host that does not show them to this
    /// account is no failure: only the settings page says so.
    fn sync_host_patterns(&self, config: &AppConfig, remote_url: &str) -> Result<Option<String>> {
        if config.issue_links.host_left_out().is_some() {
            return Ok(None);
        }
        let is_github = self.remote_is_github(config)?;
        match providers::build_link_pattern_provider(remote_url, config, is_github) {
            Ok(Some(provider)) => self.read_host_patterns(remote_url, provider.as_ref()),
            Ok(None) => Ok(None),
            Err(e) => {
                self.host_patterns_not_asked_for(config, remote_url, &e.to_string())?;
                Ok(Some(format!("Link patterns: {e}")))
            }
        }
    }

    fn read_host_patterns(
        &self,
        remote_url: &str,
        provider: &dyn LinkPatternProvider,
    ) -> Result<Option<String>> {
        let Some(of) = providers::hosted_repository(remote_url) else {
            return Ok(None);
        };
        let (host_name, repository) = (provider.host_name(), provider.repository());
        let now = chrono::Utc::now();
        match provider.fetch_link_patterns() {
            Ok(said) => {
                self.store
                    .store_host_patterns(&of, host_name, &repository, &said, now)?;
                Ok(None)
            }
            Err(e) => {
                let not_read = NotRead::new(&e.to_string(), now);
                self.store
                    .note_host_patterns_not_read(&of, host_name, &repository, &not_read)?;
                Ok(Some(format!(
                    "Link patterns of {repository} on {host_name}: {e}"
                )))
            }
        }
    }

    /// Notes for the settings page that this sync did not come to ask for the patterns of the
    /// host, and why. The ones read before stay. Nothing is noted for a host that is not asked
    /// anyway.
    fn host_patterns_not_asked_for(
        &self,
        config: &AppConfig,
        remote_url: &str,
        why: &str,
    ) -> Result<()> {
        if config.issue_links.host_left_out().is_some() {
            return Ok(());
        }
        let is_github = self.remote_is_github(config)?;
        let (Some(of), Some((host_name, repository))) = (
            providers::hosted_repository(remote_url),
            providers::link_pattern_host(remote_url, config, is_github),
        ) else {
            return Ok(());
        };
        let not_read = NotRead::new(why, chrono::Utc::now());
        self.store
            .note_host_patterns_not_read(&of, host_name, &repository, &not_read)
    }

    /// Whether the remote is on GitHub, which its name alone may not say.
    fn remote_is_github(&self, config: &AppConfig) -> Result<bool> {
        let pull_request = self.stored_pull_request()?;
        let configured_host = config.github.host.as_deref();
        Ok(self
            .github_repo(pull_request.as_ref(), configured_host)
            .is_some())
    }

    /// Asks the host for the pull request of the branch and stores it. A provider can list open
    /// ones only: when it names none, the one that was stored is asked for by its number, so
    /// that it is not shown as open once it is merged. The second value says so when the host
    /// has nothing of that number in the same repository either.
    fn sync_pull_request_of_branch(
        &self,
        stored: Option<&PullRequestInfo>,
        provider: &dyn PullRequestProvider,
    ) -> Result<(Option<PullRequestInfo>, Option<String>)> {
        let mut found = provider.fetch_for_branch(self.context.branch())?;
        let mut gone = None;
        if let (None, Some(stored)) = (&found, stored) {
            let number = stored.number;
            // The remote can be another repository by now, whose pull request of that number
            // is somebody else's.
            found = provider
                .fetch_by_number(number)?
                .map(|lookup| lookup.info)
                .filter(|info| info.is_of_repository_of(stored));
            if found.is_none() {
                gone = Some(format!(
                    "{} lists no pull request of this branch any more, so what is shown of \
                     PR #{number} is old",
                    stored.host_name()
                ));
            }
        }
        let stored = found
            .map(|pr| self.store.upsert_pr_cache(self.session.id, &pr))
            .transpose()?;
        Ok((stored, gone))
    }

    /// Publishes an explicitly human-confirmed review to the configured Pull Request host. What
    /// goes out is what was confirmed, or nothing ([`CoreError::NotAsConfirmed`]): the pull
    /// request has to be that of the review that is open now, since another branch can have
    /// been checked out, of the repository it was confirmed for, since a sync can have read
    /// another one of that number, and of the repository the remote leads to, and the comments
    /// are read from the store once more.
    pub fn publish_review_to_pr(
        &self,
        config: &AppConfig,
        request: &PublishReviewRequest,
    ) -> Result<String> {
        if let Some(why) = without_pull_request(&self.context, &self.target) {
            return Err(CoreError::NotAsConfirmed(format!(
                "Nothing was sent. {why}"
            )));
        }
        let read = self.store.get_pr_cache(self.session.id)?;
        let own = match self.pull_request_key() {
            Some(key) => Some(key.number()),
            None => read.as_ref().map(|pr| pr.number),
        };
        if let Some(why) = providers::not_of_this_review(request, own, read.as_ref()) {
            return Err(CoreError::NotAsConfirmed(why));
        }
        let provider =
            self.provider_to_write_with(config, request.pr_number, read.as_ref(), "publishing")?;
        let stored = self.store.list_comments(self.session.id, None)?;
        if let Some(why) = providers::changed_since_confirmed(request, &stored) {
            return Err(CoreError::NotAsConfirmed(why));
        }
        let published = provider.publish_review(&self.pinned_publish_request(request))?;
        // The review is at the host now whatever happens here: a failure to record that is
        // said, never turned into a failed publish.
        let comments = self
            .store
            .mark_comments_published(&request.published, &published);
        let head = match self.context.head_oid.as_deref() {
            // What is new is counted from here on.
            Some(head) if !self.target.is_checked_out() => {
                let merge_base = self.context.merge_base_oid.as_deref();
                self.store
                    .note_head_finished(self.session.id, head, merge_base, true)
            }
            _ => Ok(()),
        };
        Ok(match comments.and(head) {
            Ok(()) => published,
            Err(e) => format!("{published} (not recorded as published here: {e})"),
        })
    }

    /// The request as it is sent: in a review of a fetched pull request, pinned to the commit
    /// that was read. The author may have pushed since it was fetched, and line comments
    /// belong to the lines the reviewer saw. A branch review is left to the host, because its
    /// local head need not be pushed.
    pub fn pinned_publish_request(&self, request: &PublishReviewRequest) -> PublishReviewRequest {
        let mut request = request.clone();
        if request.commit_id.is_none() && self.pull_request_key().is_some() {
            request.commit_id = self.context.head_oid.clone();
        }
        request
    }

    /// The provider everything that is written to pull request `number` goes through. There is
    /// none ([`CoreError::NotAsConfirmed`]) unless the remote leads to the host and repository
    /// `stored`, the pull request as it was read last, is of. The address of the remote is read
    /// once, for that comparison and for the provider.
    fn provider_to_write_with(
        &self,
        config: &AppConfig,
        number: u64,
        stored: Option<&PullRequestInfo>,
        purpose: &str,
    ) -> Result<Box<dyn PullRequestProvider>> {
        let remote_url = self
            .review_remote_url()
            .ok_or_else(|| match self.pull_request_key() {
                Some(key) => CoreError::NotAsConfirmed(format!(
                    "Nothing was sent: {}",
                    providers::remote_is_gone(key.number(), key.remote())
                )),
                None => CoreError::Config(format!(
                    "repository has no Git remote configured for PR {purpose}"
                )),
            })?;
        let asked = providers::github_repo_asked(&remote_url, config)?;
        let sent_to = providers::RepositoryAddress::asked(&asked, &remote_url);
        let setting = config.github.host.as_deref();
        let ssh_host = providers::host_of_ssh_only(&sent_to, &remote_url, setting);
        if let Some(why) = providers::not_where_it_was_read(number, stored, &sent_to, ssh_host) {
            return Err(CoreError::NotAsConfirmed(why));
        }
        build_github_provider(&remote_url, config, self.git.workdir())
    }

    /// Does `action` to the review thread `thread_id` of the review's pull request on GitHub,
    /// after explicit human confirmation, and reads the pull request again so the threads show
    /// what it did. The thread is looked up in what was last synced and the action refused
    /// there for the same reasons the apps refuse it, so a request that went stale (the thread
    /// was resolved meanwhile, the pull request is another one, the remote leads to another
    /// repository) changes nothing.
    pub fn act_on_pr_thread(
        &self,
        config: &AppConfig,
        thread_id: &str,
        action: &thread_actions::ThreadAction,
    ) -> thread_actions::ThreadOutcome {
        use thread_actions::{ThreadAction, ThreadOutcome};
        let sent = (|| -> Result<String> {
            if let Some(why) = without_pull_request(&self.context, &self.target) {
                return Err(CoreError::Provider(why));
            }
            let cached = self.store.get_pr_cache(self.session.id)?;
            let pr = cached.ok_or_else(|| {
                CoreError::Provider("this review has no pull request".to_string())
            })?;
            let thread = pr
                .threads
                .iter()
                .find(|t| t.id == thread_id)
                .ok_or_else(|| {
                    CoreError::Provider("the thread is no longer on the pull request".to_string())
                })?;
            if let Some(why) = action.refusal(thread) {
                return Err(CoreError::Provider(why.to_string()));
            }
            let provider = self.provider_to_write_with(config, pr.number, Some(&pr), "writes")?;
            match action {
                ThreadAction::Reply(body) => provider.reply_to_thread(pr.number, thread_id, body),
                ThreadAction::Resolve => provider.set_thread_resolved(thread_id, true),
                ThreadAction::Reopen => provider.set_thread_resolved(thread_id, false),
            }
        })();
        match sent {
            Err(e) => {
                if e.provider_error()
                    .is_some_and(|error| error.write_outcome_unknown())
                {
                    ThreadOutcome::FailedUnknown(e.to_string())
                } else {
                    ThreadOutcome::Failed(e.to_string())
                }
            }
            Ok(_) => ThreadOutcome::after_sync(
                self.sync_external_context(config)
                    .map_err(|e| e.to_string()),
            ),
        }
    }

    /// Resolves candidate symbol definitions at 1-based `line` (and optional 0-based byte `col`)
    /// inside the document `source` on the requested `side`, using the lazy `tree-sitter`
    /// `SymbolNavigator`. A [`NavSource::Source`] resolves against the one text it shows for
    /// both sides.
    pub fn resolve_definitions(
        &self,
        source: NavSource<'_>,
        changed_entries: &[FileChangeStat],
        line: u32,
        col: Option<usize>,
        side: crate::store::DiffSide,
    ) -> Result<(Option<SymbolQuery>, Vec<DefinitionMatch>)> {
        let nav = TreeSitterNavigator::new(
            &self.git,
            &self.context,
            &self.target,
            &self.symbol_cache,
            source.path(),
            source.old_text(),
            source.new_text(),
            changed_entries,
        );
        let Some(query) = nav.build_query(line, col, side) else {
            return Ok((None, Vec::new()));
        };
        let defs = nav.definitions(&query)?;
        Ok((Some(query), defs))
    }

    /// Resolves candidate definitions by raw symbol name across the active review snapshot.
    pub fn resolve_definitions_by_name(
        &self,
        source: NavSource<'_>,
        changed_entries: &[FileChangeStat],
        name: &str,
        side: crate::store::DiffSide,
    ) -> Result<Vec<DefinitionMatch>> {
        let nav = TreeSitterNavigator::new(
            &self.git,
            &self.context,
            &self.target,
            &self.symbol_cache,
            source.path(),
            source.old_text(),
            source.new_text(),
            changed_entries,
        );
        nav.definitions_by_name(name, side)
    }

    /// Loads a syntax-highlighted read-only context snippet around a resolved definition match.
    pub fn load_peek_snippet(
        &self,
        source: NavSource<'_>,
        def: &DefinitionMatch,
        context_before: u32,
        context_after: u32,
    ) -> Result<PeekSnippet> {
        let nav = TreeSitterNavigator::new(
            &self.git,
            &self.context,
            &self.target,
            &self.symbol_cache,
            source.path(),
            source.old_text(),
            source.new_text(),
            &[],
        );
        nav.load_peek_snippet(def, context_before, context_after)
    }
}
