//! Background worker thread shared by the frontends: Git reloads, the change list, lazy
//! diff/AST computation, syntax highlighting, code navigation and provider calls run here so
//! the UI thread never waits for them.
//!
//! The worker owns its own [`ReviewWorkspace`] (a second connection to the review database)
//! and answers every request with exactly one [`WorkerResp`], in the order the requests were
//! sent. Requests that can be overtaken by a newer one carry a sequence number the frontend
//! chooses; the answer carries it back, and the frontend drops an answer whose number is no
//! longer the newest. The worker itself never skips work.
//!
//! What differs between the frontends is named by [`WorkerFrontend`]: the form syntax
//! highlighting takes, and one kind of extra job.

use std::cell::RefCell;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use crate::config::AppConfig;
use crate::diff::DiffOptions;
use crate::file_versions::{FileVersion, LineIn};
use crate::git::{DiffTarget, FileChangeStat, RepoContext};
use crate::history::{
    CommitDetail, CommitLogPage, CommitLogQuery, FileDossier, FileHistoryPage, HistoryCursor,
};
use crate::issue_links::IssueLinksConfig;
use crate::nav::{DefinitionMatch, NavSource, PeekSnippet};
use crate::providers::{ExternalReviewContext, PublishReviewRequest, SyncReport};
use crate::pull_request::{OpenedPullRequest, PullRequestOpening, PullRequestRef};
use crate::references::LinkResolver;
use crate::search::{SearchEvent, SearchRequest, SearchRun};
use crate::shown_file::ShownFile;
use crate::store::{DiffSide, ReviewComment, ReviewSession};
use crate::thread_actions::{ThreadAction, ThreadOutcome};
use crate::{
    FocusedFileView, ReviewProgressSummary, ReviewWorkspace, ReviewedFileEntry, SourceFileView,
};

/// What a frontend adds to the worker. A marker type implements it; nothing of it is ever
/// constructed.
pub trait WorkerFrontend: fmt::Debug + 'static {
    /// The highlighted lines of one document, in the form the frontend draws.
    type Syntax: Default + Send + fmt::Debug + 'static;
    /// Work only this frontend has, run on the worker thread between the shared requests.
    type Job: Send + fmt::Debug + 'static;
    /// The result of a [`Self::Job`].
    type JobDone: Send + fmt::Debug + 'static;

    /// Name of the worker thread.
    const THREAD_NAME: &'static str;
    /// Lines of context a peek shows before and after the definition.
    const PEEK_CONTEXT: (u32, u32);

    /// Highlights the whole text of the file at `path`. Called on the worker thread, and only
    /// for text that was loaded whole (not binary, not cut off at the load limit).
    fn highlight(path: &str, text: &str) -> Self::Syntax;

    /// Runs a frontend job on the worker thread.
    fn run(job: Self::Job) -> Self::JobDone;
}

/// The document a code navigation request starts from: the diff of the focused file, or a
/// read-only source file of Repo View.
#[derive(Debug)]
pub enum NavTarget {
    Focused(Box<FocusedFileView>),
    Source(Box<SourceFileView>),
}

impl NavTarget {
    pub fn as_source(&self) -> NavSource<'_> {
        match self {
            Self::Focused(view) => NavSource::Focused(view),
            Self::Source(view) => NavSource::Source(view),
        }
    }
}

/// Requests dispatched from a frontend to the background worker.
#[derive(Debug)]
pub enum WorkerReq<F: WorkerFrontend> {
    /// Resolve `target` again (refs, base, session) and list its changes.
    Reload {
        seq: u64,
        cli_base: Option<String>,
        target: DiffTarget,
    },
    /// List the changes of the review as it is resolved now, without looking at the refs
    /// again: what a frontend needs after it stored a review state or a comment. Answered
    /// with [`WorkerResp::Reloaded`].
    RefreshEntries {
        seq: u64,
        target: DiffTarget,
    },
    /// Compute the stats of rows the change list was sent without
    /// ([`FileChangeStat::stats_pending`]). The frontend chooses the rows and how many: those
    /// on screen first, then the rest in batches, so a file it asks for meanwhile is loaded
    /// between two of them. A row says itself what it is a change of, so no target is named.
    /// Answered with [`WorkerResp::StatsCompleted`].
    CompleteStats {
        seq: u64,
        stats: Vec<FileChangeStat>,
    },
    ListRepoFiles {
        seq: u64,
        target: DiffTarget,
    },
    LoadFile {
        seq: u64,
        stat: Box<FileChangeStat>,
        target: DiffTarget,
        diff_opts: DiffOptions,
        allow_large: bool,
        /// The version of the file on screen, which the answer keeps to when the file has
        /// changed since ([`crate::shown_file`]); `None` shows the file as it is now.
        shown: Option<ShownFile>,
    },
    LoadSource {
        seq: u64,
        path: String,
        target: DiffTarget,
        allow_large: bool,
        /// The commit whose version of the file to read, for a blame peeled back to a parent;
        /// `None` reads the file the target shows.
        rev: Option<String>,
        /// The changed row of `path`, when the review changes it: the source is then loaded
        /// with its [`change`](crate::SourceFileView::change), which a mark is stored for.
        changed: Option<Box<FileChangeStat>>,
        /// Whether the answer brings the
        /// [`SourceDiffGutter`](crate::workspace_view::SourceDiffGutter) of that change.
        gutter: bool,
        /// The diff options the review shows, so the gutter marks the same lines as the diff.
        diff_opts: DiffOptions,
        /// As for [`WorkerReq::LoadFile`]; ignored for a file read at `rev`.
        shown: Option<ShownFile>,
    },
    /// Load the source of a file as the commit `rev` has it, with the lines that commit changed
    /// as its gutter. Answered with [`WorkerResp::SourceLoaded`].
    LoadFileVersion {
        seq: u64,
        path: String,
        rev: String,
        /// The changes the review is of, for the requests after this one.
        target: DiffTarget,
        allow_large: bool,
    },
    /// Load what the commit `rev` changed in the file at `path`, for reading: without the marks
    /// and comments of the review, which stays the one it is. Answered with
    /// [`WorkerResp::FileLoaded`].
    LoadCommitFile {
        seq: u64,
        path: String,
        rev: String,
        /// The file's row among the changes of the commit, when the frontend has it.
        row: Option<Box<FileChangeStat>>,
        diff_opts: DiffOptions,
        allow_large: bool,
    },
    /// Find the line of `to` that line `line` of `from` is ([`crate::file_versions`]).
    /// Answered with [`WorkerResp::LineFound`].
    FindLine {
        seq: u64,
        from: Box<LineIn>,
        line: u32,
        to: Box<FileVersion>,
        /// What the file can be called there instead. Only where there is none of the name in
        /// `to`.
        other_name: Option<String>,
        /// The reader has the file loaded whole, also over the load limit.
        allow_large: bool,
    },
    /// Look whether the file on screen has another content by now. Reads the file and
    /// computes nothing. Answered with [`WorkerResp::ShownCompared`].
    CompareShown {
        /// The load the version came from, so an answer about a version that has been
        /// replaced is dropped.
        seq: u64,
        target: DiffTarget,
        shown: ShownFile,
        /// The agent at work, given back with the answer; `None` for the look before one
        /// starts.
        agent: Option<&'static str>,
    },
    SyncExternal {
        config: Box<AppConfig>,
    },
    /// Read what the page about the whole review needs besides the change list
    /// ([`crate::overview::OverviewFacts`]). Answered by [`WorkerResp::OverviewLoaded`].
    LoadOverview {
        seq: u64,
    },
    PublishReview {
        config: Box<AppConfig>,
        request: Box<PublishReviewRequest>,
    },
    /// Reply to, resolve or reopen a review thread of the review's pull request on GitHub,
    /// which the reviewer confirmed, then sync. Answered by [`WorkerResp::ThreadActed`].
    ThreadAction {
        config: Box<AppConfig>,
        thread_id: String,
        action: ThreadAction,
    },
    /// The settings say something else about issue links, or the repository's own patterns
    /// changed: every answer from here on goes by `config`. Asks no host. Answered by
    /// [`WorkerResp::LinksLoaded`].
    UseIssueLinks {
        config: Box<IssueLinksConfig>,
    },
    /// List the main and linked worktrees of the repository the worker has open. Read-only
    /// discovery, answered by [`WorkerResp::WorktreesLoaded`].
    ListWorktrees {
        seq: u64,
    },
    /// Write an export to the file the reviewer chose, which is never in the repository
    /// ([`crate::export::save_outside_repository`]). Answered by [`WorkerResp::ExportSaved`].
    SaveExport {
        path: std::path::PathBuf,
        words: String,
    },
    /// List local branches, remote branches and tags, read-only from the refs and the object
    /// database. Answered by [`WorkerResp::RefsLoaded`].
    ListRefs {
        seq: u64,
    },
    /// Count how far each tip is from the default branch the base cascade resolves. Bounded
    /// and lazy: the frontend asks for the rows in view first. Answered by
    /// [`WorkerResp::AheadBehindLoaded`].
    AheadBehind {
        seq: u64,
        tips: Vec<crate::refs::AheadBehindTip>,
    },
    ResolveDefinition {
        seq: u64,
        document: NavTarget,
        changed_stats: Vec<FileChangeStat>,
        target: DiffTarget,
        line: u32,
        col: Option<usize>,
        side: DiffSide,
        peek_only: bool,
    },
    LoadPeekSnippet {
        seq: u64,
        document: NavTarget,
        target_mode: DiffTarget,
        definition: Box<DefinitionMatch>,
    },
    /// A page of the commit history for the navigator's `Commits` view.
    LoadCommitLog {
        seq: u64,
        query: Box<CommitLogQuery>,
        /// The page goes below the ones shown rather than replacing them.
        append: bool,
        /// The revision the log is of; `None` is the review's head.
        rev: Option<String>,
        links: Box<LinkResolver>,
    },
    /// One commit in full, for the commit inspector.
    LoadCommitDetail {
        seq: u64,
        rev: String,
        links: Box<LinkResolver>,
    },
    /// A page of the commits that touched a file.
    LoadFileHistory {
        seq: u64,
        path: String,
        cursor: Option<HistoryCursor>,
        /// The page goes below the ones shown rather than replacing them.
        append: bool,
        /// The revision the history is of; `None` is the review's head.
        rev: Option<String>,
        links: Box<LinkResolver>,
    },
    /// What a file is and who wrote it, for the `File Info` tab.
    LoadFileDossier {
        seq: u64,
        path: String,
        /// The revision the history in the dossier is of; `None` is the review's head.
        rev: Option<String>,
        links: Box<LinkResolver>,
    },
    /// Work of the frontend's own (see [`WorkerFrontend::Job`]).
    Job(F::Job),
    Shutdown,
}

/// The request a [`WorkerResp::Error`] answers, for a frontend that reports or undoes each
/// kind differently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerTask {
    /// Opening the repository when the worker started. The worker has stopped.
    Open,
    Reload,
    RepoFiles,
    File,
    Source,
    Sync,
    Publish,
    Definition,
    Peek,
    CommitLog,
    CommitDetail,
    FileHistory,
    FileDossier,
}

/// Completed work sent back from the background worker.
#[derive(Debug)]
pub enum WorkerResp<F: WorkerFrontend> {
    Reloaded {
        seq: u64,
        context: Box<RepoContext>,
        session: Box<ReviewSession>,
        entries: Vec<ReviewedFileEntry>,
        summary: ReviewProgressSummary,
        all_comments: Vec<ReviewComment>,
        external: Box<ExternalReviewContext>,
    },
    FileLoaded {
        seq: u64,
        focused: Box<FocusedFileView>,
        old_syntax: F::Syntax,
        new_syntax: F::Syntax,
        /// The view is of the version that was on screen, and the file has changed since.
        behind: bool,
    },
    /// The rows of a [`WorkerReq::CompleteStats`], in its order, with their stats. A row
    /// that could not be read is still pending, and `error` says why for the first of them.
    StatsCompleted {
        seq: u64,
        stats: Vec<FileChangeStat>,
        error: Option<String>,
    },
    RepoFilesLoaded {
        /// The request this answers.
        seq: u64,
        /// Every listed file with what Repo View's tree filters need: its language and
        /// whether it is generated or vendored, worked out once here.
        files: Vec<crate::workspace_view::RepoFileInfo>,
        /// The listing stopped at the repository's file-count cap.
        truncated: bool,
    },
    SourceLoaded {
        seq: u64,
        source: Box<SourceFileView>,
        syntax: F::Syntax,
        /// Where the source file changed and where its new-side comments are, when it is a
        /// file of the active diff target.
        gutter: Option<Box<crate::workspace_view::SourceDiffGutter>>,
        /// As for [`WorkerResp::FileLoaded`].
        behind: bool,
    },
    /// The line a [`WorkerReq::FindLine`] asked for, in the file of that name there; `None` when
    /// that version could not be read.
    LineFound {
        seq: u64,
        path: String,
        line: Option<u32>,
    },
    ShownCompared {
        seq: u64,
        path: String,
        changed: bool,
        agent: Option<&'static str>,
    },
    ExternalSynced {
        report: Box<SyncReport>,
    },
    OverviewLoaded {
        seq: u64,
        facts: Box<crate::overview::OverviewFacts>,
    },
    ReviewPublished {
        message: String,
    },
    /// The review was not sent: its comments are other ones than those that were confirmed.
    /// The frontend loads them again and shows them for another confirmation.
    PublishRefused {
        why: String,
    },
    /// Where a [`WorkerReq::SaveExport`] was saved, or why it was not.
    ExportSaved {
        message: String,
    },
    /// How a [`WorkerReq::ThreadAction`] ended.
    ThreadActed {
        thread_id: String,
        action: ThreadAction,
        outcome: ThreadOutcome,
    },
    /// What is known of the review's pull request and issues, read again with the links of a
    /// [`WorkerReq::UseIssueLinks`].
    LinksLoaded {
        external: Box<ExternalReviewContext>,
    },
    /// The worktrees of the repository, main first. `error` says why the list is empty or
    /// shorter than the worktrees Git knows, when it is.
    WorktreesLoaded {
        seq: u64,
        worktrees: Vec<crate::refs::WorktreeInfo>,
        error: Option<String>,
    },
    /// The repository's local branches, remote branches and tags. `error` says why the list is
    /// empty or shorter than the refs Git holds, when it is.
    RefsLoaded {
        seq: u64,
        refs: crate::refs::RefList,
        error: Option<String>,
    },
    /// Ahead/behind counts of the tips a frontend named, against the default branch the base
    /// cascade resolved (`base`, its name). `error` says why none could be counted.
    AheadBehindLoaded {
        seq: u64,
        base: Option<String>,
        counts: Vec<(String, crate::refs::AheadBehind)>,
        error: Option<String>,
    },
    DefinitionResolved {
        seq: u64,
        query_name: String,
        matches: Vec<DefinitionMatch>,
        peek_only: bool,
        initial_snippet: Option<Box<PeekSnippet>>,
    },
    PeekSnippetLoaded {
        seq: u64,
        snippet: Box<PeekSnippet>,
    },
    CommitLogLoaded {
        seq: u64,
        append: bool,
        /// The query the page answers, so a frontend drops a page for another filter.
        query: Box<CommitLogQuery>,
        page: Box<CommitLogPage>,
    },
    CommitDetailLoaded {
        seq: u64,
        detail: Box<CommitDetail>,
    },
    FileHistoryLoaded {
        seq: u64,
        path: String,
        append: bool,
        page: Box<FileHistoryPage>,
    },
    FileDossierLoaded {
        seq: u64,
        path: String,
        dossier: Box<FileDossier>,
    },
    /// The result of a [`WorkerReq::Job`].
    JobDone(F::JobDone),
    Error {
        /// The sequence number of the request that failed; 0 for requests without one.
        seq: u64,
        task: WorkerTask,
        message: String,
    },
}

/// Called on the worker thread after each answer is queued, so a frontend that sleeps until
/// something happens can wake up and take it.
pub type WorkerNotify = Arc<dyn Fn() + Send + Sync>;

/// Handle to the background worker thread.
pub struct WorkerHandle<F: WorkerFrontend> {
    tx: Sender<WorkerReq<F>>,
    rx: Receiver<WorkerResp<F>>,
    join: Option<thread::JoinHandle<()>>,
    notify: Arc<OnceLock<WorkerNotify>>,
    /// A pull request being looked up and fetched. It runs on its own thread, not the worker's,
    /// so file loads are not held up by the network.
    opening: RefCell<Option<PullRequestOpening>>,
    /// The repository search on its way. It runs on threads of its own, never on the worker's,
    /// so no file load waits behind a scan of the repository.
    search: RefCell<Option<SearchRun>>,
}

/// Lists the changes of the review `ws` is resolved to, with what a frontend shows next to
/// them.
fn list_review<F: WorkerFrontend>(
    ws: &ReviewWorkspace,
    links: &IssueLinksConfig,
    seq: u64,
) -> crate::error::Result<WorkerResp<F>> {
    // The rows without waiting for the stats of every file: review status is exact, and the
    // frontend asks for the stats afterwards (`WorkerReq::CompleteStats`).
    let (entries, summary) = ws.load_change_list()?;
    let all_comments = ws.store.list_comments(ws.session.id, None)?;
    let external = ws.load_cached_external_context(links).unwrap_or_default();
    Ok(WorkerResp::Reloaded {
        seq,
        context: Box::new(ws.context.clone()),
        session: Box::new(ws.session.clone()),
        entries,
        summary,
        all_comments,
        external: Box::new(external),
    })
}

/// The diff of a file with the syntax of both its sides.
fn file_loaded<F: WorkerFrontend>(
    seq: u64,
    focused: FocusedFileView,
    behind: bool,
) -> WorkerResp<F> {
    let (path, blobs) = (&focused.stat.path, &focused.blobs);
    let (old_syntax, new_syntax) = if blobs.is_binary || blobs.truncated {
        (F::Syntax::default(), F::Syntax::default())
    } else {
        (
            F::highlight(path, &blobs.old_text),
            F::highlight(path, &blobs.new_text),
        )
    };
    WorkerResp::FileLoaded {
        seq,
        focused: Box::new(focused),
        old_syntax,
        new_syntax,
        behind,
    }
}

/// Answers one request. `None` for [`WorkerReq::Shutdown`], which has no answer.
/// `links` is what the settings say about issue links.
fn answer<F: WorkerFrontend>(
    ws: &mut ReviewWorkspace,
    links: &mut IssueLinksConfig,
    req: WorkerReq<F>,
) -> Option<WorkerResp<F>> {
    let failed = |seq: u64, task: WorkerTask, e: crate::error::CoreError| WorkerResp::Error {
        seq,
        task,
        message: e.to_string(),
    };
    Some(match req {
        WorkerReq::Shutdown => return None,
        WorkerReq::Job(job) => WorkerResp::JobDone(F::run(job)),
        WorkerReq::Reload {
            seq,
            cli_base,
            target,
        } => {
            let previous = std::mem::replace(&mut ws.target, target);
            match ws.reload(cli_base.as_deref()) {
                Ok(()) => list_review(ws, links, seq)
                    .unwrap_or_else(|e| failed(seq, WorkerTask::Reload, e)),
                Err(e) => {
                    // The workspace keeps reviewing what it did. Syncing and
                    // publishing name no target: they work on the one that is left here.
                    ws.target = previous;
                    failed(seq, WorkerTask::Reload, e)
                }
            }
        }
        WorkerReq::RefreshEntries { seq, target } => {
            ws.target = target;
            list_review(ws, links, seq).unwrap_or_else(|e| failed(seq, WorkerTask::Reload, e))
        }
        WorkerReq::SyncExternal { config } => match ws.sync_external_context(&config) {
            Ok(report) => WorkerResp::ExternalSynced {
                report: Box::new(report),
            },
            Err(e) => failed(0, WorkerTask::Sync, e),
        },
        WorkerReq::LoadOverview { seq } => WorkerResp::OverviewLoaded {
            seq,
            facts: Box::new(ws.overview_facts()),
        },
        WorkerReq::ThreadAction {
            config,
            thread_id,
            action,
        } => {
            let outcome = ws.act_on_pr_thread(&config, &thread_id, &action);
            WorkerResp::ThreadActed {
                thread_id,
                action,
                outcome,
            }
        }
        WorkerReq::PublishReview { config, request } => {
            match ws.publish_review_to_pr(&config, &request) {
                Ok(message) => WorkerResp::ReviewPublished { message },
                Err(crate::CoreError::NotAsConfirmed(why)) => WorkerResp::PublishRefused { why },
                Err(e) => failed(0, WorkerTask::Publish, e),
            }
        }
        WorkerReq::UseIssueLinks { config } => {
            *links = *config;
            WorkerResp::LinksLoaded {
                external: Box::new(ws.load_cached_external_context(links).unwrap_or_default()),
            }
        }
        WorkerReq::ListWorktrees { seq } => {
            let resolver = ws.link_resolver(links, None, None).unwrap_or_default();
            match crate::refs::list_worktrees(&ws.git, &resolver) {
                Ok(worktrees) => WorkerResp::WorktreesLoaded {
                    seq,
                    worktrees,
                    error: None,
                },
                Err(e) => WorkerResp::WorktreesLoaded {
                    seq,
                    worktrees: Vec::new(),
                    error: Some(e.to_string()),
                },
            }
        }
        WorkerReq::SaveExport { path, words } => WorkerResp::ExportSaved {
            message: crate::export::save_outside_repository(&ws.git, &path, &words),
        },
        WorkerReq::ListRefs { seq } => {
            let now = chrono::Utc::now().timestamp();
            // The commits of a branch that is new in this list are named after it.
            ws.forget_ref_names();
            match crate::refs::list_refs(&ws.git, now) {
                Ok(mut refs) => {
                    // The branches are worth showing without them.
                    refs.pull_requests =
                        crate::pull_request::fetched_pull_requests(&ws.git, Some(&ws.store))
                            .unwrap_or_default();
                    WorkerResp::RefsLoaded {
                        seq,
                        refs,
                        error: None,
                    }
                }
                Err(e) => WorkerResp::RefsLoaded {
                    seq,
                    refs: crate::refs::RefList::default(),
                    error: Some(e.to_string()),
                },
            }
        }
        WorkerReq::AheadBehind { seq, tips } => match ws.git.default_base() {
            Some((base, _oid)) => match crate::refs::ahead_behind(&ws.git, &base, &tips) {
                Ok(counts) => WorkerResp::AheadBehindLoaded {
                    seq,
                    base: Some(base),
                    counts,
                    error: None,
                },
                Err(e) => WorkerResp::AheadBehindLoaded {
                    seq,
                    base: Some(base),
                    counts: Vec::new(),
                    error: Some(e.to_string()),
                },
            },
            None => WorkerResp::AheadBehindLoaded {
                seq,
                base: None,
                counts: Vec::new(),
                error: None,
            },
        },
        WorkerReq::CompleteStats { seq, mut stats } => {
            let error = ws.complete_stats(&mut stats).err().map(|e| e.to_string());
            WorkerResp::StatsCompleted { seq, stats, error }
        }
        WorkerReq::ListRepoFiles { seq, target } => {
            ws.target = target;
            match ws.list_repo_files_bounded() {
                Ok(listing) => WorkerResp::RepoFilesLoaded {
                    seq,
                    files: crate::workspace_view::RepoFileInfo::classify(listing.paths, &ws.attrs),
                    truncated: listing.truncated,
                },
                Err(e) => failed(seq, WorkerTask::RepoFiles, e),
            }
        }
        WorkerReq::LoadSource {
            seq,
            path,
            target,
            allow_large,
            rev,
            changed,
            gutter,
            diff_opts,
            shown,
        } => {
            ws.target = target;
            let loaded = match &rev {
                Some(rev) => ws
                    .load_source_file_at_rev(&path, rev, allow_large)
                    .map(|source| (source, false)),
                None => ws.load_shown_source(&path, allow_large, shown.as_ref()),
            };
            match loaded {
                Ok((mut source, behind)) => {
                    let syntax = if source.blob.is_binary || source.blob.truncated {
                        F::Syntax::default()
                    } else {
                        F::highlight(&source.path, &source.blob.text)
                    };
                    // The change is worked out here, on the worker thread: a frontend never
                    // diffs a file while it draws. A version of another commit is not a
                    // changed file of the review.
                    let gutter = changed
                        .filter(|_| rev.is_none())
                        .and_then(|stat| {
                            ws.compare_source(&mut source, &stat, &diff_opts, allow_large)
                                .ok()
                        })
                        .filter(|_| gutter)
                        .map(Box::new);
                    WorkerResp::SourceLoaded {
                        seq,
                        source: Box::new(source),
                        syntax,
                        gutter,
                        behind,
                    }
                }
                Err(e) => failed(seq, WorkerTask::Source, e),
            }
        }
        WorkerReq::LoadFileVersion {
            seq,
            path,
            rev,
            target,
            allow_large,
        } => {
            ws.target = target;
            match ws.load_file_version(&path, &rev, allow_large) {
                Ok((source, gutter)) => WorkerResp::SourceLoaded {
                    seq,
                    syntax: if source.blob.is_binary || source.blob.truncated {
                        F::Syntax::default()
                    } else {
                        F::highlight(&source.path, &source.blob.text)
                    },
                    source: Box::new(source),
                    gutter: Some(Box::new(gutter)),
                    behind: false,
                },
                Err(e) => failed(seq, WorkerTask::Source, e),
            }
        }
        WorkerReq::FindLine {
            seq,
            from,
            line,
            to,
            other_name,
            allow_large,
        } => {
            let other_name = other_name.as_deref();
            let (path, line) = ws.line_under_either_name(&from, line, &to, other_name, allow_large);
            WorkerResp::LineFound {
                seq,
                path,
                line: line.ok(),
            }
        }
        WorkerReq::LoadFile {
            seq,
            stat,
            target,
            diff_opts,
            allow_large,
            shown,
        } => {
            ws.target = target;
            match ws.load_shown_file(&stat, &diff_opts, allow_large, shown.as_ref()) {
                Ok((focused, behind)) => file_loaded::<F>(seq, focused, behind),
                Err(e) => failed(seq, WorkerTask::File, e),
            }
        }
        WorkerReq::LoadCommitFile {
            seq,
            path,
            rev,
            row,
            diff_opts,
            allow_large,
        } => match ws.load_commit_file(&rev, &path, row.as_deref(), &diff_opts, allow_large) {
            Ok(focused) => file_loaded::<F>(seq, focused, false),
            Err(e) => failed(seq, WorkerTask::File, e),
        },
        WorkerReq::CompareShown {
            seq,
            target,
            shown,
            agent,
        } => {
            ws.target = target;
            WorkerResp::ShownCompared {
                seq,
                path: shown.path().to_string(),
                changed: ws.shown_file_changed(&shown),
                agent,
            }
        }
        WorkerReq::ResolveDefinition {
            seq,
            document,
            changed_stats,
            target,
            line,
            col,
            side,
            peek_only,
        } => {
            ws.target = target;
            match ws.resolve_definitions(document.as_source(), &changed_stats, line, col, side) {
                Ok((query_opt, matches)) => {
                    let query_name = query_opt.map(|q| q.identifier.name).unwrap_or_default();
                    let (before, after) = F::PEEK_CONTEXT;
                    let initial_snippet =
                        if matches.len() == 1 && (peek_only || !matches[0].is_changed_file) {
                            ws.load_peek_snippet(document.as_source(), &matches[0], before, after)
                                .ok()
                                .map(Box::new)
                        } else {
                            None
                        };
                    WorkerResp::DefinitionResolved {
                        seq,
                        query_name,
                        matches,
                        peek_only,
                        initial_snippet,
                    }
                }
                Err(e) => failed(seq, WorkerTask::Definition, e),
            }
        }
        WorkerReq::LoadPeekSnippet {
            seq,
            document,
            target_mode,
            definition,
        } => {
            ws.target = target_mode;
            let (before, after) = F::PEEK_CONTEXT;
            match ws.load_peek_snippet(document.as_source(), &definition, before, after) {
                Ok(snippet) => WorkerResp::PeekSnippetLoaded {
                    seq,
                    snippet: Box::new(snippet),
                },
                Err(e) => failed(seq, WorkerTask::Peek, e),
            }
        }
        WorkerReq::LoadCommitLog {
            seq,
            query,
            append,
            rev,
            links,
        } => match ws.commit_log(&query, rev.as_deref(), &links) {
            Ok(page) => WorkerResp::CommitLogLoaded {
                seq,
                append,
                query,
                page: Box::new(page),
            },
            Err(e) => failed(seq, WorkerTask::CommitLog, e),
        },
        WorkerReq::LoadCommitDetail { seq, rev, links } => match ws.commit_detail(&rev, &links) {
            Ok(detail) => WorkerResp::CommitDetailLoaded {
                seq,
                detail: Box::new(detail),
            },
            Err(e) => failed(seq, WorkerTask::CommitDetail, e),
        },
        WorkerReq::LoadFileHistory {
            seq,
            path,
            cursor,
            append,
            rev,
            links,
        } => match ws.file_history(&path, cursor, rev.as_deref(), &links) {
            Ok(page) => WorkerResp::FileHistoryLoaded {
                seq,
                path,
                append,
                page: Box::new(page),
            },
            Err(e) => failed(seq, WorkerTask::FileHistory, e),
        },
        WorkerReq::LoadFileDossier {
            seq,
            path,
            rev,
            links,
        } => match ws.file_dossier(&path, rev.as_deref(), &links) {
            Ok(dossier) => WorkerResp::FileDossierLoaded {
                seq,
                path,
                dossier: Box::new(dossier),
            },
            Err(e) => failed(seq, WorkerTask::FileDossier, e),
        },
    })
}

impl<F: WorkerFrontend> WorkerHandle<F> {
    /// Spawns a dedicated background worker owning its own `ReviewWorkspace` connection.
    ///
    /// `links` is what the settings say about issue links
    /// ([`WorkerReq::UseIssueLinks`] changes it).
    pub fn spawn(
        repo_path: PathBuf,
        cli_base: Option<String>,
        initial_target: DiffTarget,
        mut links: IssueLinksConfig,
    ) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<WorkerReq<F>>();
        let (resp_tx, resp_rx) = mpsc::channel::<WorkerResp<F>>();
        let notify: Arc<OnceLock<WorkerNotify>> = Arc::new(OnceLock::new());
        let notify_worker = Arc::clone(&notify);

        let join = thread::Builder::new()
            .name(F::THREAD_NAME.to_string())
            .spawn(move || {
                let send = |resp: WorkerResp<F>| {
                    let _ = resp_tx.send(resp);
                    if let Some(notify) = notify_worker.get() {
                        notify();
                    }
                };
                let mut ws =
                    match ReviewWorkspace::open(&repo_path, cli_base.as_deref(), initial_target) {
                        Ok(ws) => ws,
                        Err(e) => {
                            send(WorkerResp::Error {
                                seq: 0,
                                task: WorkerTask::Open,
                                message: e.to_string(),
                            });
                            return;
                        }
                    };

                while let Ok(req) = req_rx.recv() {
                    match answer(&mut ws, &mut links, req) {
                        Some(resp) => send(resp),
                        None => break,
                    }
                }
            })
            .expect("spawn the background worker");

        Self {
            tx: req_tx,
            rx: resp_rx,
            join: Some(join),
            notify,
            opening: RefCell::new(None),
            search: RefCell::new(None),
        }
    }

    /// Has `notify` called on the worker thread after every answer from now on. Takes effect
    /// once: a second call is ignored.
    pub fn set_notify(&self, notify: WorkerNotify) {
        let _ = self.notify.set(notify);
    }

    /// Starts opening a pull request in the background, replacing (and cancelling) one that is
    /// still being opened.
    pub fn open_pull_request(
        &self,
        repo_path: &Path,
        reference: PullRequestRef,
        config: &AppConfig,
    ) {
        *self.opening.borrow_mut() = Some(PullRequestOpening::start(repo_path, reference, config));
    }

    /// Stops the pull request fetch in progress, if any, and forgets it: no outcome arrives
    /// for a fetch that was stopped.
    pub fn cancel_pull_request(&self) {
        // Dropping the opening cancels it.
        self.opening.borrow_mut().take();
    }

    /// What the pull request being opened is doing now, for the indicator; `None` when none
    /// is being opened.
    pub fn pull_request_activity(&self) -> Option<crate::activity::Activity> {
        self.opening
            .borrow()
            .as_ref()
            .map(PullRequestOpening::activity)
    }

    /// The outcome of the pull request being opened, once: `None` while it is still running or
    /// when none was started.
    pub fn poll_pull_request(&self) -> Option<crate::error::Result<OpenedPullRequest>> {
        let outcome = self.opening.borrow().as_ref()?.poll()?;
        *self.opening.borrow_mut() = None;
        Some(outcome)
    }

    /// Starts a repository search in the background as run `seq`, replacing (and stopping) one
    /// still on its way. The search reads `repo`'s files of `(target, side)` on threads of its
    /// own: it never occupies the worker, so a file load asked for meanwhile is answered while
    /// it runs.
    pub fn start_search(
        &self,
        repo: crate::git::GitRepository,
        context: crate::git::RepoContext,
        target: DiffTarget,
        side: DiffSide,
        request: SearchRequest,
        seq: u64,
    ) {
        *self.search.borrow_mut() = None;
        let notify = self.notify.get().cloned();
        *self.search.borrow_mut() = Some(SearchRun::start(
            repo, context, target, side, request, seq, notify,
        ));
    }

    /// Every event of the search on its way, with the sequence number of its run: empty when no
    /// search runs or nothing arrived since the last call. A caller that polls late gets all of
    /// them, `Finished` included, and not only the first.
    pub fn poll_search(&self) -> Vec<(u64, SearchEvent)> {
        let mut search = self.search.borrow_mut();
        let Some(run) = search.as_ref() else {
            return Vec::new();
        };
        let seq = run.seq();
        let events = run.poll();
        if events.last().is_some_and(SearchEvent::is_finished) {
            // The run is over: its threads have ended, and no event follows.
            search.take();
        }
        events.into_iter().map(|event| (seq, event)).collect()
    }

    /// Stops the search on its way, if any, and lets go of it: its remaining events,
    /// `Finished` included, are dropped with it.
    pub fn cancel_search(&self) {
        self.search.borrow_mut().take();
    }

    /// Whether a search is still on its way.
    pub fn searching(&self) -> bool {
        self.search.borrow().is_some()
    }

    /// Whether the search on its way has sent its last event. Its events are still there to
    /// poll; a caller that waits for this before polling takes the whole run at once.
    pub fn search_finished(&self) -> bool {
        self.search
            .borrow()
            .as_ref()
            .is_some_and(SearchRun::is_finished)
    }

    pub fn send(&self, req: WorkerReq<F>) {
        let _ = self.tx.send(req);
    }

    pub fn try_recv(&self) -> Option<WorkerResp<F>> {
        self.rx.try_recv().ok()
    }

    /// Waits up to `timeout` for the next answer.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<WorkerResp<F>, WorkerRecvError> {
        self.rx.recv_timeout(timeout).map_err(|e| match e {
            RecvTimeoutError::Timeout => WorkerRecvError::Timeout,
            RecvTimeoutError::Disconnected => WorkerRecvError::Stopped,
        })
    }

    /// Waits for the next answer. `None` when the worker has stopped and will send none.
    pub fn recv(&self) -> Option<WorkerResp<F>> {
        self.rx.recv().ok()
    }

    /// Whether the worker thread has ended: it could not open the repository, or it panicked.
    /// Answers it sent before are still there to take; none will follow.
    pub fn has_stopped(&self) -> bool {
        self.join.as_ref().is_none_or(|join| join.is_finished())
    }

    /// Lets go of the worker without waiting for the request it is working on: it stops after
    /// that one, or with the process. Dropping the handle instead waits for it.
    pub fn detach(mut self) {
        let _ = self.tx.send(WorkerReq::Shutdown);
        self.join.take();
    }
}

/// Why [`WorkerHandle::recv_timeout`] returned no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerRecvError {
    /// Nothing arrived in time.
    Timeout,
    /// The worker has stopped and will send nothing more.
    Stopped,
}

impl<F: WorkerFrontend> Drop for WorkerHandle<F> {
    fn drop(&mut self) {
        let _ = self.tx.send(WorkerReq::Shutdown);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}
