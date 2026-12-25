//! Read-only discovery of a repository's linked Git worktrees, branches and tags, for the
//! Worktree Switcher and the Branches navigator of both frontends.
//!
//! Discovery only ever reads: no worktree, branch or tag is added, removed, locked, pruned,
//! moved or checked out, and no `git` program is run. The main worktree and every linked
//! worktree of the same repository (the one the app was opened in included) come from the
//! object and administrative files of the repository itself, through `gix`; branches and tags
//! come from its refs and the object database alone.
//!
//! A row is meant for a list that is drawn without opening anything: a branch or a detached
//! commit, the branch's issue keys according to the reviewer's autolink patterns, and what the
//! shared review database already holds about the branch (a [`ReviewGlance`], read-only and
//! never creating the database). Worktree branches are not opened, so a glance is the only
//! thing known about them without listing their changes.
//!
//! Ahead/behind counts are computed lazily, in batches, against the default branch the base
//! cascade resolves — never a hard-coded `main` — and every walk is bounded, so a branch a
//! hundred thousand commits behind costs the same walk as one a thousand behind ([`AHEAD_BEHIND_CAP`]).

use std::path::{Path, PathBuf};

use gix::bstr::ByteSlice;

use crate::git::GitRepository;
use crate::references::LinkResolver;
use crate::store::{ReviewGlance, ReviewStore};

/// The id the main worktree's row has. A linked worktree's id is the directory name Git gave
/// it under `.git/worktrees/`.
pub const MAIN_WORKTREE_ID: &str = "main";

/// What the Worktree Switcher shows for one worktree, and what it needs to switch to it or
/// compare with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeInfo {
    /// `main`, or the linked worktree's directory name under `.git/worktrees/`.
    pub id: String,
    /// What the list calls it: the folder name of its working tree, or the id when the
    /// working tree cannot be read.
    pub name: String,
    /// The working tree, canonical where it exists. `None` for a bare main repository, and
    /// for a linked worktree whose registration cannot be read.
    pub path: Option<PathBuf>,
    pub is_main: bool,
    /// This is the worktree the app has open.
    pub is_current: bool,
    /// The checked-out branch; `None` when `HEAD` is detached.
    pub head_branch: Option<String>,
    /// The commit `HEAD` names; `None` on an unborn branch.
    pub head_oid: Option<String>,
    /// Git refuses to prune, move or remove it while it is locked.
    pub is_locked: bool,
    /// Why it is locked, when Git recorded a reason.
    pub lock_reason: Option<String>,
    /// Its directory is gone or its registration points nowhere: Git would prune it.
    pub is_prunable: bool,
    /// Its directory is not on disk. Also said of a locked worktree, which Git would not prune:
    /// one on a drive that is not mounted, for example.
    pub is_missing: bool,
    /// What the shared review database already holds about the branch. `None` when there is
    /// no database, no review of the branch, or it cannot be read right now.
    pub glance: Option<ReviewGlance>,
    /// Issue keys the branch name names, through the reviewer's autolink patterns.
    pub issue_keys: Vec<String>,
}

impl WorktreeInfo {
    /// The row's identity, unique even when a linked worktree's folder or private directory is
    /// called `main`: `main` for the main worktree, `linked:<id>` for every other one.
    pub fn key(&self) -> String {
        if self.is_main {
            MAIN_WORKTREE_ID.to_string()
        } else {
            format!("linked:{}", self.id)
        }
    }

    /// The branch, or `detached @abcdef12`, or `unborn` before the first commit.
    pub fn head_label(&self) -> String {
        match (&self.head_branch, &self.head_oid) {
            (_, None) => "unborn".to_string(),
            (Some(branch), Some(_)) => branch.clone(),
            (None, Some(oid)) => format!("detached @{}", short_oid(oid)),
        }
    }

    /// The revision a comparison reads: the branch, or the detached commit. `None` before the
    /// first commit, which no range can name.
    pub fn compare_rev(&self) -> Option<String> {
        self.head_oid.as_ref()?;
        self.head_branch.clone().or_else(|| self.head_oid.clone())
    }

    /// Whether the switcher can open it: it has a working tree on disk, is not the one already
    /// open, and Git does not consider it prunable.
    pub fn is_switchable(&self) -> bool {
        !self.is_current && !self.is_prunable && self.path.is_some()
    }

    /// Whether the switcher can compare with it: it has a revision a range can name, and it is
    /// not the worktree already open.
    pub fn is_comparable(&self) -> bool {
        !self.is_current && self.compare_rev().is_some()
    }
}

/// The first eight characters of a commit id, for a name that has to stay short.
pub fn short_oid(oid: &str) -> &str {
    oid.get(..8).unwrap_or(oid)
}

/// The name a worktree's checked-out review goes by, which its glance is looked up by: its
/// branch, `HEAD@abcdef12` when `HEAD` is detached, or `unborn` before the first commit.
pub fn review_name(head_branch: Option<&str>, head_oid: Option<&str>) -> String {
    match (head_branch, head_oid) {
        (_, None) => "unborn".to_string(),
        (Some(branch), Some(_)) => branch.to_string(),
        (None, Some(oid)) => format!("HEAD@{}", short_oid(oid)),
    }
}

/// The name a comparison with `worktree`'s branch goes by. It is a review of its own: the
/// suffix keeps it out of the session the branch's checked-out review uses.
pub fn comparison_name(worktree: &WorktreeInfo) -> String {
    format!(
        "{} (worktree {})",
        review_name(
            worktree.head_branch.as_deref(),
            worktree.head_oid.as_deref()
        ),
        worktree.id
    )
}

/// The range that compares `worktree`'s branch with `base`, read from the object database.
/// `base` must be a revision that resolves here (a named ref of the checked-out review, or the
/// base commit a range review landed on), never a display name of somebody else's base branch.
/// `None` for a worktree that is already open or has no commit to compare.
pub fn comparison_target(base: &str, worktree: &WorktreeInfo) -> Option<crate::git::DiffTarget> {
    if worktree.is_current {
        return None;
    }
    let head = worktree.compare_rev()?;
    Some(crate::git::DiffTarget::Range {
        base: base.to_string(),
        head,
        name: Some(comparison_name(worktree)),
        part: crate::review_scope::RangePart::All,
    })
}

/// The folders of the main and every linked worktree, from their registration alone.
pub(crate) fn worktree_folders(git: &GitRepository) -> crate::Result<Vec<PathBuf>> {
    let repo = git.local_repo();
    let main = repo.main_repo().ok();
    let mut folders: Vec<PathBuf> = main
        .iter()
        .filter_map(|main| main.workdir().map(absolute))
        .collect();
    let linked = repo
        .worktrees()
        .map_err(|e| crate::error::CoreError::Git(format!("list worktrees: {e}")))?;
    folders.extend(linked.iter().filter_map(|proxy| proxy.base().ok()));
    Ok(folders)
}

/// The main worktree first, then every linked worktree by its private Git directory.
///
/// Reads the repository's administrative files, `HEAD` and the review database; opens no
/// working tree and writes nothing. A linked worktree that cannot be opened is still listed,
/// as far as its registration can be read, so a broken one is shown rather than dropped.
pub fn list_worktrees(
    git: &GitRepository,
    resolver: &LinkResolver,
) -> crate::Result<Vec<WorktreeInfo>> {
    let repo = git.local_repo();
    let db_path = ReviewStore::default_db_path(git.git_common_dir());
    let current_workdir = git.workdir();
    let current_git_dir = git.git_dir();

    let mut rows = Vec::new();

    // The main worktree, which may be bare: `git worktree list` names it too.
    if let Ok(main) = repo.main_repo() {
        let path = main.workdir().map(absolute);
        let is_current = path
            .as_deref()
            .is_some_and(|path| same_dir(path, current_workdir));
        let id = MAIN_WORKTREE_ID.to_string();
        let name = row_name(&main, path.as_deref(), &id);
        rows.push(row(
            id, name, path, true, is_current, &main, None, &db_path, resolver,
        ));
    }

    let proxies = repo
        .worktrees()
        .map_err(|e| crate::error::CoreError::Git(format!("list worktrees: {e}")))?;
    for proxy in proxies {
        let id = proxy
            .id()
            .map(|id| id.to_string())
            .unwrap_or_else(|_| "worktree".to_string());
        let path = proxy.base().ok().map(|p| absolute(&p));
        let is_current = same_dir(proxy.git_dir(), current_git_dir);
        let is_locked = proxy.is_locked();
        let lock_reason = proxy.lock_reason().map(|r| r.to_string());
        let is_prunable = proxy.is_prunable();
        let is_missing = is_missing(path.as_deref());
        let name = path
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| id.clone());
        let opened = proxy.into_repo_with_possibly_inaccessible_worktree().ok();
        let row = match opened {
            Some(repo) => row(
                id,
                name,
                path,
                false,
                is_current,
                &repo,
                Some((is_locked, lock_reason, is_prunable)),
                &db_path,
                resolver,
            ),
            None => WorktreeInfo {
                id: id.clone(),
                name,
                path,
                is_main: false,
                is_current,
                head_branch: None,
                head_oid: None,
                is_locked,
                lock_reason,
                is_prunable,
                is_missing,
                glance: None,
                issue_keys: Vec::new(),
            },
        };
        rows.push(row);
    }

    Ok(rows)
}

/// Whether the working tree at `path` is not on disk. A bare repository has none to miss.
fn is_missing(path: Option<&Path>) -> bool {
    path.is_some_and(|path| !path.is_dir())
}

/// One row, from an opened repository (the main one or a linked one that could be opened).
#[allow(clippy::too_many_arguments)]
fn row(
    id: String,
    name: String,
    path: Option<PathBuf>,
    is_main: bool,
    is_current: bool,
    repo: &gix::Repository,
    linked_state: Option<(bool, Option<String>, bool)>,
    db_path: &Path,
    resolver: &LinkResolver,
) -> WorktreeInfo {
    let head_oid = repo.head_id().ok().map(|id| id.detach().to_string());
    let head_branch = match repo.head_name() {
        Ok(Some(name)) => Some(name.shorten().to_str_lossy().into_owned()),
        _ => None,
    };
    let review_name = review_name(head_branch.as_deref(), head_oid.as_deref());
    let glance = ReviewStore::glance(db_path, &review_name);
    let mut issue_keys: Vec<String> = Vec::new();
    if let Some(branch) = &head_branch {
        for found in resolver.find_in_branch(branch) {
            if !issue_keys.contains(&found.reference.key) {
                issue_keys.push(found.reference.key);
            }
        }
    }
    let (is_locked, lock_reason, is_prunable) = match linked_state {
        Some((locked, reason, prunable)) => (locked, reason, prunable),
        // The main worktree can be neither locked nor pruned.
        None => (false, None, false),
    };
    WorktreeInfo {
        is_missing: is_missing(path.as_deref()),
        id,
        name,
        path,
        is_main,
        is_current,
        head_branch,
        head_oid,
        is_locked,
        lock_reason,
        is_prunable,
        glance,
        issue_keys,
    }
}

/// The name a row is listed under: the repository folder for the main worktree, and the
/// working tree's folder for a linked one when it differs from the id.
fn row_name(repo: &gix::Repository, path: Option<&Path>, id: &str) -> String {
    path.and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
        .or_else(|| {
            repo.workdir()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| id.to_string())
}

/// The path as it is on disk, its links resolved as far as there is something left of it: two
/// rows of the same directory compare equal however the symlinks above it are written.
fn absolute(path: &Path) -> PathBuf {
    crate::code_mode_trust::listed_key(path)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    absolute(a) == absolute(b)
}

/// The most rows a branches-and-tags listing holds. A list past it says it was cut.
pub const MAX_REF_ROWS: usize = 1000;

/// The bound of one ahead/behind count: a branch further ahead or behind says `999+`, so a
/// branch a hundred thousand commits away costs the same walk as one a thousand away.
pub const AHEAD_BEHIND_CAP: u32 = 999;

/// How many refs one ahead/behind answer counts. The frontend asks for rows in view first.
pub const AHEAD_BEHIND_BATCH: usize = 16;

/// How many commits one ahead/behind walk may pop. A walk that runs out shows a side that
/// reached the cap as `999+` and an unfinished side that did not as `n/a`.
pub const AHEAD_BEHIND_POP_BUDGET: usize = 10_000;

/// A branch whose tip is at least this many days old is marked stale.
pub const STALE_AFTER_DAYS: i64 = 90;

const DAY_SECS: i64 = 24 * 60 * 60;

/// Which namespace a row comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RefKind {
    LocalBranch,
    RemoteBranch,
    Tag,
}

impl RefKind {
    /// The section a frontend lists the row under.
    pub fn label(self) -> &'static str {
        match self {
            Self::LocalBranch => "Local Branches",
            Self::RemoteBranch => "Remote Branches",
            Self::Tag => "Tags",
        }
    }

    pub fn is_branch(self) -> bool {
        matches!(self, Self::LocalBranch | Self::RemoteBranch)
    }
}

/// How far a branch is from the default branch, both bounded at [`AHEAD_BEHIND_CAP`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AheadBehind {
    pub ahead: u32,
    pub behind: u32,
    pub ahead_capped: bool,
    pub behind_capped: bool,
    /// The walk ran out before this side was known, and its count did not reach the cap.
    pub ahead_unknown: bool,
    pub behind_unknown: bool,
}

impl AheadBehind {
    /// `↑2 ↓1`, `same`, `↑999+`, or `↑n/a`, for a pane that has little room.
    pub fn label_compact(self) -> String {
        if self.ahead_unknown && self.behind_unknown {
            return "n/a".to_string();
        }
        if self.ahead == 0 && self.behind == 0 && !self.ahead_unknown && !self.behind_unknown {
            return "same".to_string();
        }
        let mut parts = Vec::new();
        if self.ahead_unknown {
            parts.push("↑n/a".to_string());
        } else if self.ahead > 0 {
            parts.push(format!("↑{}", count_text(self.ahead, self.ahead_capped)));
        }
        if self.behind_unknown {
            parts.push("↓n/a".to_string());
        } else if self.behind > 0 {
            parts.push(format!("↓{}", count_text(self.behind, self.behind_capped)));
        }
        parts.join(" ")
    }

    /// `2 ahead · 1 behind`, `up to date`, `999+ behind`, or `n/a`.
    pub fn label(self) -> String {
        if self.ahead_unknown && self.behind_unknown {
            return "n/a".to_string();
        }
        if self.ahead == 0 && self.behind == 0 && !self.ahead_unknown && !self.behind_unknown {
            return "up to date".to_string();
        }
        let mut parts = Vec::new();
        if self.ahead_unknown {
            parts.push("n/a ahead".to_string());
        } else if self.ahead > 0 {
            parts.push(format!(
                "{} ahead",
                count_text(self.ahead, self.ahead_capped)
            ));
        }
        if self.behind_unknown {
            parts.push("n/a behind".to_string());
        } else if self.behind > 0 {
            parts.push(format!(
                "{} behind",
                count_text(self.behind, self.behind_capped)
            ));
        }
        parts.join(" · ")
    }
}

fn count_text(count: u32, capped: bool) -> String {
    if capped {
        format!("{count}+")
    } else {
        count.to_string()
    }
}

/// One branch or tag, and what a list shows about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefEntry {
    /// The full ref name: `refs/heads/main`, `refs/remotes/origin/main`, `refs/tags/v1.0.0`.
    pub full_name: String,
    /// The name without its namespace: `main`, `origin/main`, `v1.0.0`.
    pub short_name: String,
    pub kind: RefKind,
    /// The commit the ref points at, peeled through an annotated tag. `None` on an unborn
    /// branch (a ref Git keeps without a commit).
    pub tip_oid: Option<String>,
    /// The first line of the tip commit's message.
    pub tip_subject: String,
    /// The tip commit's committer time, or an annotated tag's own tagger time. Unix seconds.
    pub tip_time: Option<i64>,
    /// The tip is at least [`STALE_AFTER_DAYS`] days old.
    pub stale: bool,
    /// A local branch that is the checked-out branch.
    pub is_head: bool,
    /// An annotated tag's message, first line. `None` for a lightweight tag.
    pub annotation: Option<String>,
    /// An annotated tag's tagger.
    pub tagger: Option<String>,
    /// The ahead/behind count, once it arrived from the worker.
    pub ahead: Option<AheadBehind>,
    /// The worker tried to count this row and could not (no default base, or a tip that could
    /// not be read). It is not pending, so no frontend asks for it again.
    pub counts_unavailable: bool,
}

impl RefEntry {
    /// The row's identity: its full ref name, which no two refs share.
    pub fn key(&self) -> &str {
        &self.full_name
    }

    /// The revision a comparison resolves at choose time: the full ref name.
    pub fn compare_rev(&self) -> &str {
        &self.full_name
    }

    /// The commit the row browses: its tip as it was when the list was read, never the name,
    /// which another program may move while Repo View browses.
    pub fn browse_commit(&self) -> Option<&str> {
        self.tip_oid.as_deref()
    }

    pub fn is_branch(&self) -> bool {
        self.kind.is_branch()
    }

    pub fn is_tag(&self) -> bool {
        self.kind == RefKind::Tag
    }

    /// `3d ago`, `2mo ago`, `1y ago`, or `today`, read at `now`.
    pub fn age_label(&self, now: i64) -> Option<String> {
        let time = self.tip_time?;
        Some(age_text(now.saturating_sub(time).max(0)))
    }

    /// What a tag row says about the commit it points at.
    pub fn target_label(&self) -> Option<String> {
        self.is_tag()
            .then(|| self.tip_oid.as_deref().map(short_oid).map(str::to_string))
            .flatten()
    }

    /// A range that compares the row's tip with `base`, read from the object database only.
    /// `None` for a row without a commit (an unborn branch).
    pub fn compare_target(&self, base: &str) -> Option<crate::git::DiffTarget> {
        self.tip_oid.as_ref()?;
        Some(crate::git::DiffTarget::Range {
            base: base.to_string(),
            head: self.compare_rev().to_string(),
            name: Some(ref_comparison_name(self)),
            part: crate::review_scope::RangePart::All,
        })
    }
}

/// The name a branch or tag comparison goes by. It is a review of its own, named the way a
/// worktree comparison is ([`comparison_name`]), with `ref` in place of `worktree`, so it
/// never shares the session the branch's checked-out review uses.
pub fn ref_comparison_name(entry: &RefEntry) -> String {
    format!("{} (ref {})", entry.short_name, entry.full_name)
}

/// What tells the review `name` from another of its repository that compares, or shows the files
/// of, something of the same name: `worktree wt-2`, `branch`, `remote branch`, `tag` or
/// `commit abcdef12`. `None` for a name that says nothing beyond that.
pub fn told_apart_by(name: &str) -> Option<String> {
    let (rest, added) = name.strip_suffix(')')?.rsplit_once(" (")?;
    if rest.is_empty() {
        return None;
    }
    if let Some(reference) = added.strip_prefix("ref ") {
        let kinds = [
            ("refs/heads/", "branch"),
            ("refs/remotes/", "remote branch"),
            ("refs/tags/", "tag"),
        ];
        let kind = kinds.iter().find(|(of, _)| reference.starts_with(of));
        return kind.map(|(_, kind)| kind.to_string());
    }
    match added.strip_prefix("files at ") {
        Some(commit) => Some(format!("commit {commit}")),
        None => added.starts_with("worktree ").then(|| added.to_string()),
    }
}

/// One branch or tag whose ahead/behind a frontend asks the worker for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AheadBehindTip {
    /// The row key: the full ref name.
    pub key: String,
    /// The tip commit.
    pub oid: String,
}

impl AheadBehindTip {
    /// The tip of `entry`, or `None` for a row without a commit or for a tag: ahead/behind is
    /// a count of branches.
    pub fn of(entry: &RefEntry) -> Option<Self> {
        if !entry.is_branch() {
            return None;
        }
        Some(Self {
            key: entry.key().to_string(),
            oid: entry.tip_oid.clone()?,
        })
    }
}

/// The branches and tags a list holds, in the order a frontend shows them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RefList {
    pub rows: Vec<RefEntry>,
    /// More refs exist than [`MAX_REF_ROWS`] holds.
    pub truncated: bool,
    /// The pull requests fetched into this repository. Their refs under `refs/glintdiff/` are
    /// never rows of the branches. [`list_refs`] leaves this empty: the worker fills it from
    /// [`crate::pull_request::fetched_pull_requests`].
    pub pull_requests: Vec<crate::pull_request::FetchedPullRequest>,
}

impl RefList {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// The rows of one section, in list order.
    pub fn of_kind(&self, kind: RefKind) -> impl Iterator<Item = &RefEntry> {
        self.rows.iter().filter(move |row| row.kind == kind)
    }

    /// The row with `key`, if it is still listed.
    pub fn find(&self, key: &str) -> Option<&RefEntry> {
        self.rows.iter().find(|row| row.key() == key)
    }

    /// Applies ahead/behind counts in place: no row moves, appears or disappears.
    pub fn apply_counts(&mut self, counts: &[(String, AheadBehind)]) {
        for (key, count) in counts {
            if let Some(row) = self.rows.iter_mut().find(|row| row.key() == *key) {
                row.ahead = Some(*count);
                row.counts_unavailable = false;
            }
            let mut requests = self.pull_requests.iter_mut();
            if let Some(request) = requests.find(|request| request.key.head_ref() == *key) {
                request.ahead = Some(*count);
                request.counts_unavailable = false;
            }
        }
    }

    /// Marks the rows a count was asked for that came back without one: no default base, a
    /// tip that could not be read, or a failed walk. They are not asked for again and a
    /// frontend says that no count is known.
    pub fn mark_counts_unavailable(&mut self, keys: &[String]) {
        for row in &mut self.rows {
            if keys.iter().any(|key| key == row.key()) {
                row.counts_unavailable = true;
            }
        }
        for request in &mut self.pull_requests {
            if keys.contains(&request.key.head_ref()) {
                request.counts_unavailable = true;
            }
        }
    }

    /// Marks every branch that still waits for a count as unavailable: there is no default
    /// base to compare with, so no later batch can find one.
    pub fn mark_all_counts_unavailable(&mut self) {
        for row in &mut self.rows {
            if row.is_branch() && row.tip_oid.is_some() && row.ahead.is_none() {
                row.counts_unavailable = true;
            }
        }
        for request in &mut self.pull_requests {
            request.counts_unavailable |= request.ahead.is_none();
        }
    }

    /// The number of branches that still wait for their count.
    pub fn pending_counts(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| {
                row.is_branch()
                    && row.tip_oid.is_some()
                    && row.ahead.is_none()
                    && !row.counts_unavailable
            })
            .count()
    }
}

/// Lists local branches, remote branches and tags, newest namespace first: local branches,
/// then remote branches, then tags, each by name with the checked-out branch first.
///
/// Reads the refs and the objects they point at; `now` is the time staleness and relative
/// ages are read against, because this module never reads a clock. Everything under
/// `refs/glintdiff/` (the fetched pull request refs) is left out, and so is every
/// `refs/remotes/*/HEAD` symref. A row whose object cannot be read is left out rather than
/// failing the whole list.
pub fn list_refs(git: &GitRepository, now: i64) -> crate::Result<RefList> {
    list_refs_capped(git, now, MAX_REF_ROWS)
}

/// [`list_refs`] with an explicit row cap, for a test of the cut list.
#[doc(hidden)]
pub fn list_refs_capped(git: &GitRepository, now: i64, max_rows: usize) -> crate::Result<RefList> {
    let mut repo = git.local_repo();
    repo.object_cache_size_if_unset(4 * 1024 * 1024);
    let head = repo
        .head_name()
        .ok()
        .flatten()
        .map(|name| name.as_bstr().to_str_lossy().into_owned());

    let mut rows = Vec::new();
    let mut truncated = false;
    for (prefix, kind) in [
        ("refs/heads/", RefKind::LocalBranch),
        ("refs/remotes/", RefKind::RemoteBranch),
        ("refs/tags/", RefKind::Tag),
    ] {
        let platform = repo
            .references()
            .map_err(|e| crate::error::CoreError::Git(format!("list refs: {e}")))?;
        let references = platform
            .prefixed(prefix)
            .map_err(|e| crate::error::CoreError::Git(format!("list refs under {prefix}: {e}")))?;
        let mut section = Vec::new();
        for reference in references {
            let Ok(reference) = reference else {
                continue;
            };
            let full_name = reference.name().as_bstr().to_str_lossy().into_owned();
            if full_name.starts_with("refs/glintdiff/") || is_remote_head(&full_name) {
                continue;
            }
            if rows.len() + section.len() >= max_rows {
                // There is one more ref than the list holds.
                truncated = true;
                break;
            }
            let is_head = head.as_deref() == Some(full_name.as_str());
            match ref_entry(&repo, &reference, kind, full_name, is_head, now) {
                Some(entry) => section.push(entry),
                None => continue,
            }
        }
        section.sort_by(|a, b| {
            (!a.is_head, a.short_name.to_lowercase())
                .cmp(&(!b.is_head, b.short_name.to_lowercase()))
        });
        rows.extend(section);
    }

    Ok(RefList {
        rows,
        truncated,
        ..RefList::default()
    })
}

/// One row from a direct ref. A symbolic ref (other than `HEAD` in a remote, which the caller
/// skipped) has no object of its own and is left out.
fn ref_entry(
    repo: &gix::Repository,
    reference: &gix::Reference<'_>,
    kind: RefKind,
    full_name: String,
    is_head: bool,
    now: i64,
) -> Option<RefEntry> {
    let short_name = match kind {
        RefKind::LocalBranch => full_name.strip_prefix("refs/heads/"),
        RefKind::RemoteBranch => full_name.strip_prefix("refs/remotes/"),
        RefKind::Tag => full_name.strip_prefix("refs/tags/"),
    }?
    .to_string();

    let object = repo.find_object(reference.try_id()?).ok()?;
    let (commit, annotation, tagger, tag_time) =
        if kind == RefKind::Tag && object.kind == gix::object::Kind::Tag {
            let tag = object.try_into_tag().ok()?;
            let annotation = tag
                .decode()
                .ok()
                .map(|decoded| first_line(decoded.message.to_str_lossy().as_ref()));
            let tagger = tag.tagger().ok().flatten().and_then(|signature| {
                let name = signature.name.to_str_lossy().trim().to_string();
                (!name.is_empty()).then_some(name)
            });
            let tag_time = tag
                .tagger()
                .ok()
                .flatten()
                .and_then(|signature| signature.time().ok())
                .map(|time| time.seconds);
            let commit = tag.target_id().ok()?.object().ok()?.peel_to_commit().ok()?;
            (commit, annotation, tagger, tag_time)
        } else {
            (object.peel_to_commit().ok()?, None, None, None)
        };
    let tip_oid = commit.id.to_string();
    let tip_time = tag_time.or_else(|| {
        commit
            .committer()
            .ok()
            .and_then(|signature| signature.time().ok())
            .map(|time| time.seconds)
    });
    let tip_subject = first_line(commit.message_raw_sloppy().to_str_lossy().as_ref());
    let stale =
        tip_time.is_some_and(|time| now.saturating_sub(time) >= STALE_AFTER_DAYS * DAY_SECS);
    Some(RefEntry {
        full_name,
        short_name,
        kind,
        tip_oid: Some(tip_oid),
        tip_subject,
        tip_time,
        stale,
        is_head,
        annotation,
        tagger,
        ahead: None,
        counts_unavailable: false,
    })
}

/// `refs/remotes/<remote>/HEAD` only: a branch or tag whose last component happens to be
/// `HEAD` (`refs/heads/x/HEAD`, `refs/tags/x/HEAD`) is a real row.
fn is_remote_head(name: &str) -> bool {
    name.strip_prefix("refs/remotes/")
        .is_some_and(|rest| rest.ends_with("/HEAD") && rest.split('/').count() == 2)
}

/// The first non-empty line of a message, trimmed and capped.
pub(crate) fn first_line(message: &str) -> String {
    message
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(200).collect())
        .unwrap_or_default()
}

/// `3d ago`, `2mo ago`, `1y ago`, or `today`.
pub fn age_text(seconds: i64) -> String {
    let days = seconds.max(0) / DAY_SECS;
    if days < 1 {
        "today".to_string()
    } else if days < 30 {
        format!("{days}d ago")
    } else if days < 365 {
        format!("{}mo ago", days / 30)
    } else {
        format!("{}y ago", days / 365)
    }
}

/// Counts how far each tip is from `base`, ahead and behind, both bounded at
/// [`AHEAD_BEHIND_CAP`], with one two-colour walk per row that scales with the divergence, not
/// with the shared history.
pub fn ahead_behind(
    git: &GitRepository,
    base: &str,
    tips: &[AheadBehindTip],
) -> crate::Result<Vec<(String, AheadBehind)>> {
    ahead_behind_with_budget(git, base, tips, AHEAD_BEHIND_CAP, AHEAD_BEHIND_POP_BUDGET)
        .map(|(counts, _)| counts)
}

/// [`ahead_behind`] with an explicit cap, for a test of the cut count.
#[doc(hidden)]
pub fn ahead_behind_capped(
    git: &GitRepository,
    base: &str,
    tips: &[AheadBehindTip],
    cap: u32,
) -> crate::Result<Vec<(String, AheadBehind)>> {
    ahead_behind_with_budget(git, base, tips, cap, AHEAD_BEHIND_POP_BUDGET)
        .map(|(counts, _)| counts)
}

/// [`ahead_behind`] with an explicit cap and pop budget, and the pops the walk made, for the
/// tests that prove the bound.
#[doc(hidden)]
pub fn ahead_behind_with_budget(
    git: &GitRepository,
    base: &str,
    tips: &[AheadBehindTip],
    cap: u32,
    budget: usize,
) -> crate::Result<(Vec<(String, AheadBehind)>, usize)> {
    let mut repo = git.local_repo();
    repo.object_cache_size_if_unset(4 * 1024 * 1024);
    if tips.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let base_id = git
        .resolve_commit(base)
        .and_then(|oid| oid.parse::<gix::ObjectId>().ok())
        .ok_or_else(|| crate::error::CoreError::InvalidRef(base.to_string()))?;
    let WalkSetup {
        cache,
        shallow,
        use_generations,
    } = WalkSetup::of(&repo);

    let mut counts = Vec::with_capacity(tips.len());
    let mut pops = 0;
    for tip in tips {
        let Some(tip_id) = tip.oid.parse::<gix::ObjectId>().ok() else {
            continue;
        };
        let (count, made) = if tip_id == base_id {
            (AheadBehind::default(), 0)
        } else {
            two_colour_count(
                &repo,
                cache.as_ref(),
                use_generations,
                &shallow,
                tip_id,
                base_id,
                cap,
                budget,
            )
        };
        pops += made;
        counts.push((tip.key.clone(), count));
    }
    Ok((counts, pops))
}

/// What a two-colour walk needs to know of its repository.
struct WalkSetup {
    cache: Option<gix::commitgraph::Graph>,
    /// Commits whose parents are not in this repository.
    shallow: std::collections::HashSet<gix::ObjectId>,
    use_generations: bool,
}

impl WalkSetup {
    fn of(repo: &gix::Repository) -> Self {
        let cache = repo.commit_graph_if_enabled().ok().flatten();
        // A shallow repository's boundary has parents it does not have, so nothing about the
        // distance to them can be ordered by generation; a graph that cannot place a commit
        // leaves it to the sort key as well.
        let shallow: std::collections::HashSet<gix::ObjectId> = repo
            .shallow_commits()
            .ok()
            .flatten()
            .map(|commits| commits.iter().copied().collect())
            .unwrap_or_default();
        let use_generations = shallow.is_empty()
            && cache
                .as_ref()
                .is_some_and(|graph| graph.generation_numbers_available());
        Self {
            cache,
            shallow,
            use_generations,
        }
    }
}

/// The commits reachable from `tip` and not from `base`, in the order Git lists them (newest
/// first by commit time, and never a parent before its child, also not when both were made in
/// the same second), and whether the walk stopped at `budget` before it knew them all. It is
/// the walk that counts ahead and behind, but against every merge base of the two and not
/// against `base` itself: what a commit shares with either is the same, and the commits `base`
/// got since cost nothing, however many they are. So it scales with what `tip` adds, and a
/// commit is told from a shared one exactly as it is counted there.
pub(crate) fn commits_added(
    repo: &gix::Repository,
    tip: gix::ObjectId,
    base: gix::ObjectId,
    budget: usize,
) -> (Vec<gix::ObjectId>, bool) {
    if tip == base {
        return (Vec::new(), false);
    }
    let shared: Vec<gix::ObjectId> = match repo.merge_bases_many(tip, &[base]) {
        Ok(bases) => bases.iter().map(|id| id.detach()).collect(),
        // Not known, as where a parent is missing: `base` itself tells them apart as well.
        Err(_) => vec![base],
    };
    let setup = WalkSetup::of(repo);
    let (walk, _, cut) = two_colour_walk(
        repo,
        setup.cache.as_ref(),
        setup.use_generations,
        &setup.shallow,
        tip,
        &shared,
        budget,
    );
    let mut left: std::collections::HashMap<gix::ObjectId, i64> = walk
        .counted
        .iter()
        .filter(|(_, (_, colour))| *colour == LEFT)
        .map(|((key, _), (id, _))| (*id, key.time))
        .collect();
    let mut added = Vec::with_capacity(left.len());
    // A commit is queued by the child that was listed: of two at the same time the one that
    // was queued first comes first.
    let mut queue = std::collections::BinaryHeap::new();
    let mut queued = 0u64;
    let mut queue_commit = |queue: &mut std::collections::BinaryHeap<_>, id: gix::ObjectId| {
        if let Some(time) = left.remove(&id) {
            queued += 1;
            queue.push((time, std::cmp::Reverse(queued), id));
        }
    };
    queue_commit(&mut queue, tip);
    while let Some((_, _, id)) = queue.pop() {
        added.push(id);
        if let Ok(commit) = repo.find_commit(id) {
            for parent in commit.parent_ids() {
                queue_commit(&mut queue, parent.detach());
            }
        }
    }
    (added, cut)
}

/// The colours a commit carries: reachable from the tip (`LEFT`), the base (`RIGHT`), or both.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Paint {
    colours: u8,
}

const LEFT: u8 = 1 << 0;
const RIGHT: u8 = 1 << 1;

/// How far the walk looks past the done point when the order cannot be trusted: `SKEW_SLOP`
/// more pops, restarted whenever one of them un-counts a commit.
const SKEW_SLOP: usize = 64;

/// What the queue is ordered by: generation number (higher is newer), then commit time. A
/// commit the commit-graph cannot place, or one whose generation is 0, sits above every commit
/// it can, because nothing says it is older than what is queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct SortKey {
    generation: u32,
    time: i64,
}

impl SortKey {
    fn of(commit: &gix::revwalk::graph::Commit<Paint>, use_generations: bool) -> Self {
        Self {
            generation: if use_generations {
                commit
                    .generation
                    .filter(|generation| *generation > 0)
                    .unwrap_or(u32::MAX)
            } else {
                u32::MAX
            },
            time: commit.commit_time,
        }
    }
}

/// A queued commit: its sort key, and the order it was enqueued in so that equal keys pop
/// deterministically, children before parents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WalkOrder {
    key: SortKey,
    sequence: u64,
}

impl Ord for WalkOrder {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key
            .cmp(&other.key)
            .then(other.sequence.cmp(&self.sequence))
    }
}

impl PartialOrd for WalkOrder {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// One two-colour walk, like `ahead_behind` in Git's `commit-reach.c`: seed the tip LEFT and
/// the base RIGHT, paint parents with their child's colours, and count a commit popped with
/// exactly one colour for that side. A commit the other side reaches afterwards is taken back
/// out of that count and painted with both colours, and its ancestors are repainted, so the
/// common frontier is never counted. The walk ends when no single-colour commit is queued and
/// the queue cannot hold anything older than what is counted, so it scales with the divergence
/// instead of the shared history.
struct TwoColour<'a, 'cache> {
    graph: gix::revwalk::Graph<'a, 'cache, gix::revwalk::graph::Commit<Paint>>,
    queue: gix::revwalk::PriorityQueue<WalkOrder, gix::ObjectId>,
    /// The queued commits that carry exactly one colour.
    single_queued: std::collections::HashSet<gix::ObjectId>,
    /// The commits counted for one side, by their sort key and enqueue order.
    counted: std::collections::BTreeMap<(SortKey, u64), (gix::ObjectId, u8)>,
    counted_by_id: std::collections::HashMap<gix::ObjectId, (SortKey, u64)>,
    ahead: usize,
    behind: usize,
    sequence: u64,
    use_generations: bool,
    /// Commits whose parents are not in this repository (a shallow clone's boundary).
    shallow: &'a std::collections::HashSet<gix::ObjectId>,
    /// The pops the walk still looks past a done point whose order cannot be trusted.
    skew_slop: usize,
    /// An un-count restarts `skew_slop`.
    uncounted_something: bool,
}

impl<'a, 'cache> TwoColour<'a, 'cache> {
    fn new(
        graph: gix::revwalk::Graph<'a, 'cache, gix::revwalk::graph::Commit<Paint>>,
        use_generations: bool,
        shallow: &'a std::collections::HashSet<gix::ObjectId>,
    ) -> Self {
        Self {
            graph,
            queue: gix::revwalk::PriorityQueue::new(),
            single_queued: std::collections::HashSet::new(),
            counted: std::collections::BTreeMap::new(),
            counted_by_id: std::collections::HashMap::new(),
            ahead: 0,
            behind: 0,
            sequence: 0,
            use_generations,
            shallow,
            skew_slop: SKEW_SLOP,
            uncounted_something: false,
        }
    }

    fn count(&mut self, id: gix::ObjectId, key: SortKey, sequence: u64, colour: u8) {
        if self.counted_by_id.contains_key(&id) {
            return;
        }
        if colour == LEFT {
            self.ahead += 1;
        } else {
            self.behind += 1;
        }
        self.counted.insert((key, sequence), (id, colour));
        self.counted_by_id.insert(id, (key, sequence));
    }

    /// Takes a commit out of the side it was counted for. Its ancestors are repainted by the
    /// queue entry the caller adds.
    fn uncount(&mut self, id: gix::ObjectId) {
        let Some((key, sequence)) = self.counted_by_id.remove(&id) else {
            return;
        };
        let Some((_, colour)) = self.counted.remove(&(key, sequence)) else {
            return;
        };
        if colour == LEFT {
            self.ahead = self.ahead.saturating_sub(1);
        } else {
            self.behind = self.behind.saturating_sub(1);
        }
        self.skew_slop = SKEW_SLOP;
        self.uncounted_something = true;
    }

    fn lowest_counted(&self) -> Option<SortKey> {
        self.counted.first_key_value().map(|((key, _), _)| *key)
    }

    fn queue(&mut self, id: gix::ObjectId, colour: u8) {
        let old = self
            .graph
            .get(&id)
            .map(|commit| commit.data.colours)
            .unwrap_or(0);
        if old & colour == colour {
            return;
        }
        // The other colour reaches a commit that was counted: it is common after all.
        if old != 0 && old & colour != colour {
            self.uncount(id);
        }
        let Ok(Some(commit)) = self.graph.get_or_insert_full_commit(id, |commit| {
            commit.data.colours |= colour;
        }) else {
            return;
        };
        if commit.data.colours == LEFT | RIGHT {
            self.single_queued.remove(&id);
        } else {
            self.single_queued.insert(id);
        }
        let key = SortKey::of(commit, self.use_generations);
        self.sequence += 1;
        self.queue.insert(
            WalkOrder {
                key,
                sequence: self.sequence,
            },
            id,
        );
    }

    /// One pop: count, un-count, or repaint the common frontier. Returns the commit's colour
    /// before the pop.
    fn pop(&mut self, order: WalkOrder, id: gix::ObjectId) -> Option<u8> {
        let Ok(Some(commit)) = self.graph.get_or_insert_full_commit(id, |_| {}) else {
            return None;
        };
        let colours = commit.data.colours;
        // A shallow clone's boundary has no parents here, whatever the commit says.
        let parents = if self.shallow.contains(&id) {
            Vec::new()
        } else {
            commit.parents.to_vec()
        };
        if colours == LEFT | RIGHT {
            for parent in parents {
                self.queue(parent, LEFT | RIGHT);
            }
            return Some(colours);
        }
        if colours != LEFT && colours != RIGHT {
            return Some(colours);
        }
        self.single_queued.remove(&id);
        self.count(id, order.key, order.sequence, colours);
        for parent in parents {
            self.queue(parent, colours);
        }
        Some(colours)
    }

    /// The walk is done when no single-colour commit is queued and nothing queued can be older
    /// than the oldest counted commit. The comparison is strict: a commit whose key equals a
    /// counted one may still be common.
    fn done(&self) -> bool {
        if !self.single_queued.is_empty() {
            return false;
        }
        let Some((top, _)) = self.queue.peek() else {
            return true;
        };
        match self.lowest_counted() {
            Some(lowest) => top.key < lowest,
            None => true,
        }
    }

    /// Whether a done point is trustworthy: a queued commit with no generation may be newer
    /// than it looks, so the walk looks `SKEW_SLOP` pops further before believing the count.
    fn may_stop(&mut self) -> bool {
        let unknown_order = self
            .queue
            .peek()
            .is_some_and(|(order, _)| order.key.generation == u32::MAX);
        if !unknown_order {
            return true;
        }
        if self.uncounted_something {
            self.uncounted_something = false;
            self.skew_slop = SKEW_SLOP;
        }
        if self.skew_slop == 0 {
            return true;
        }
        self.skew_slop -= 1;
        false
    }
}

#[allow(clippy::too_many_arguments)]
fn two_colour_count(
    repo: &gix::Repository,
    cache: Option<&gix::commitgraph::Graph>,
    use_generations: bool,
    shallow: &std::collections::HashSet<gix::ObjectId>,
    tip: gix::ObjectId,
    base: gix::ObjectId,
    cap: u32,
    budget: usize,
) -> (AheadBehind, usize) {
    let (walk, pops, budget_hit) =
        two_colour_walk(repo, cache, use_generations, shallow, tip, &[base], budget);
    let cap = cap as usize;
    let mut count = AheadBehind {
        ahead: walk.ahead.min(cap) as u32,
        behind: walk.behind.min(cap) as u32,
        ahead_capped: walk.ahead >= cap,
        behind_capped: walk.behind >= cap,
        ahead_unknown: false,
        behind_unknown: false,
    };
    if budget_hit {
        // The walk stopped before it knew: a side that reached the cap is still `999+`, any
        // other side is `n/a`.
        count.ahead_unknown = !count.ahead_capped;
        count.behind_unknown = !count.behind_capped;
    }
    (count, pops)
}

/// Walks until the colours of what is counted are known, or `budget` commits were read: the
/// walk, how many it read and whether the budget ended it.
fn two_colour_walk<'a, 'cache>(
    repo: &'a gix::Repository,
    cache: Option<&'cache gix::commitgraph::Graph>,
    use_generations: bool,
    shallow: &'a std::collections::HashSet<gix::ObjectId>,
    tip: gix::ObjectId,
    bases: &[gix::ObjectId],
    budget: usize,
) -> (TwoColour<'a, 'cache>, usize, bool) {
    let mut walk = TwoColour::new(
        repo.revision_graph::<gix::revwalk::graph::Commit<Paint>>(cache),
        use_generations,
        shallow,
    );
    walk.queue(tip, LEFT);
    for base in bases {
        walk.queue(*base, RIGHT);
    }

    let mut pops = 0usize;
    let mut budget_hit = false;
    while !walk.queue.is_empty() || !walk.single_queued.is_empty() {
        // A walk that finished exactly at its budget is finished, not cut.
        if walk.done() && walk.may_stop() {
            break;
        }
        if pops >= budget {
            budget_hit = true;
            break;
        }
        let Some((order, id)) = walk.queue.pop() else {
            break;
        };
        pops += 1;
        walk.pop(order, id);
    }
    (walk, pops, budget_hit)
}

/// A ref the repository is browsed at, in Repo View: a branch, tag or commit read from the
/// object database, never checked out and never the working tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowseRef {
    /// The revision a [`crate::git::DiffTarget::SingleCommit`] reads.
    pub rev: String,
    /// What the banner and the list call it: a branch, tag or short commit.
    pub label: String,
}

impl BrowseRef {
    pub fn new(rev: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            rev: rev.into(),
            label: label.into(),
        }
    }

    /// Browses `entry`'s tip commit. The name stays the banner's, so a ref that moves while
    /// the reader browses does not change what the tree and the Source view read.
    pub fn of_entry(entry: &RefEntry) -> Option<Self> {
        Some(Self::new(
            entry.browse_commit()?.to_string(),
            entry.short_name.clone(),
        ))
    }

    /// Browses a commit by its full id.
    pub fn of_commit(oid: &str) -> Self {
        Self::new(oid, short_oid(oid).to_string())
    }

    /// The read-only target the tree, Source view and symbols are read at.
    pub fn target(&self) -> crate::git::DiffTarget {
        crate::git::DiffTarget::SingleCommit {
            rev: self.rev.clone(),
        }
    }

    /// The files at this commit as a piece of work of their own, for a frontend that keeps
    /// them beside the review: a review that ends where it begins, so it has every file of the
    /// repository and no change. Read from the object database only, under a name no other
    /// review has.
    pub fn review_target(&self) -> crate::git::DiffTarget {
        crate::git::DiffTarget::Range {
            base: self.rev.clone(),
            head: self.rev.clone(),
            name: Some(format!(
                "{}{BROWSE_REVIEW}{})",
                self.label,
                short_oid(&self.rev)
            )),
            part: crate::review_scope::RangePart::All,
        }
    }

    /// The ref whose files `target` shows, when it is a [`Self::review_target`].
    pub fn of_target(target: &crate::git::DiffTarget) -> Option<Self> {
        let (rev, label) = Self::parts_of(target)?;
        Some(Self::new(rev, label))
    }

    /// Whether `target` is a [`Self::review_target`].
    pub fn is_target(target: &crate::git::DiffTarget) -> bool {
        Self::parts_of(target).is_some()
    }

    fn parts_of(target: &crate::git::DiffTarget) -> Option<(&str, &str)> {
        let crate::git::DiffTarget::Range {
            base,
            head,
            name: Some(name),
            ..
        } = target
        else {
            return None;
        };
        let label = name.rfind(BROWSE_REVIEW).filter(|_| base == head)?;
        Some((head, &name[..label]))
    }

    /// `Browsing <ref> · read-only`, the banner both frontends show.
    pub fn banner(&self) -> String {
        format!("Browsing {} · read-only", self.label)
    }
}

/// What stands between the label and the commit in the name of [`BrowseRef::review_target`].
const BROWSE_REVIEW: &str = " (files at ";

/// What the banner says after the ref: one step back to the working tree.
pub const BROWSE_RETURN_HINT: &str = "Esc returns to the working tree";

/// The AI tab says this while Repo View browses a ref: the assistant reads the review, not the
/// browsed commit.
pub const BROWSE_AI_NOTE: &str = "The assistant reads the review, not the browsed ref.";

/// The same while one file is read as an older commit has it.
pub const VERSION_AI_NOTE: &str =
    "The assistant reads the file as the review has it, not the older version shown here.";

/// What a search dialog says while Repo View browses a ref: whose files its matches come
/// from, so a match is never taken for the working tree's.
pub fn browse_search_note(browse: Option<&BrowseRef>) -> Option<String> {
    browse.map(|browse| format!("Searches {}, not the working tree", browse.label))
}

/// Whether Repo View is at a ref that is not the checked-out working tree, so features that
/// would write into the tree can refuse it. Code Mode is refused by this same predicate
/// ([`crate::assistant::code_mode::code_mode_refusal`]); nothing here starts or stops an agent.
pub fn is_read_only_browse(browse: Option<&BrowseRef>) -> bool {
    browse.is_some()
}

/// The refusal of `e` while browsing a ref: the file is not the one on disk.
pub const BROWSE_EDITOR_REFUSAL: &str = "Browsing another ref is read-only, so the editor opens files of the working tree only. Return to the working tree first.";

/// The refusal of any change to the review (a comment, a mark, a draft) while browsing a ref.
pub const BROWSE_WRITE_REFUSAL: &str =
    "Browsing another ref is read-only; return to the working tree to change the review.";

/// The refusals of `e`, and of any change to the review, while one file is read as a commit has
/// it. The text in the pane is then not the file of the working tree or of the review, just as
/// while the whole repository is browsed at that commit.
pub const VERSION_EDITOR_REFUSAL: &str = "The file is shown as it was at an older commit, which is read-only. Go back to the current version to edit it.";
pub const VERSION_WRITE_REFUSAL: &str = "The file is shown as it was at an older commit, which is read-only. Go back to the current version to comment on it or mark it.";

/// The fetched pull requests of [`sample_refs`].
#[doc(hidden)]
pub fn sample_pull_requests() -> Vec<crate::pull_request::FetchedPullRequest> {
    let of = |number, title: &str, oid: char, days: i64, ahead| {
        let key = crate::pull_request::PullRequestKey::new("origin", number).ok()?;
        Some(crate::pull_request::FetchedPullRequest {
            key,
            head_oid: oid.to_string().repeat(40),
            title: title.to_string(),
            base_branch: Some("main".to_string()),
            tip_time: Some(SAMPLE_NOW - days * DAY_SECS),
            ahead: Some(AheadBehind {
                ahead,
                ..AheadBehind::default()
            }),
            counts_unavailable: false,
        })
    };
    [
        of(142, "Renew sessions before they expire", 'a', 1, 4),
        of(137, "Read the settings once per request", 'b', 6, 2),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Rows for the headless scenes and snapshots of both frontends, as a repository with local
/// branches, remote branches and both kinds of tag would list them.
#[doc(hidden)]
pub fn sample_refs() -> RefList {
    let entry = |full_name: &str,
                 short_name: &str,
                 kind: RefKind,
                 tip: &str,
                 subject: &str,
                 days: i64,
                 is_head: bool,
                 annotation: Option<&str>,
                 tagger: Option<&str>| RefEntry {
        full_name: full_name.to_string(),
        short_name: short_name.to_string(),
        kind,
        tip_oid: Some(tip.to_string()),
        tip_subject: subject.to_string(),
        tip_time: Some(SAMPLE_NOW - days * DAY_SECS),
        stale: days >= STALE_AFTER_DAYS,
        is_head,
        annotation: annotation.map(str::to_string),
        tagger: tagger.map(str::to_string),
        ahead: None,
        counts_unavailable: false,
    };
    let mut rows = vec![
        entry(
            "refs/heads/main",
            "main",
            RefKind::LocalBranch,
            "9f2c1ab4d5e60718293a4b5c6d7e8f9012345678",
            "PROJ-1180: keep the review queue in step with the host",
            1,
            true,
            None,
            None,
        ),
        entry(
            "refs/heads/feat/repo-view",
            "feat/repo-view",
            RefKind::LocalBranch,
            "4d81f0c2a4b6d8e0f13579bdf02468ace13579bd",
            "feat(repo-view): browse branches and tags without a checkout",
            0,
            false,
            None,
            None,
        ),
        entry(
            "refs/heads/PROJ-1234-fix",
            "PROJ-1234-fix",
            RefKind::LocalBranch,
            "c0ffee1234567890abcdef1234567890abcdef12",
            "PROJ-1234: fix the drift in the blame gutter",
            120,
            false,
            None,
            None,
        ),
        entry(
            "refs/heads/release/1.4",
            "release/1.4",
            RefKind::LocalBranch,
            "ab12cd34ef567890ab12cd34ef567890abcd1234",
            "release: 1.4.2",
            12,
            false,
            None,
            None,
        ),
        entry(
            "refs/remotes/origin/main",
            "origin/main",
            RefKind::RemoteBranch,
            "9f2c1ab4d5e60718293a4b5c6d7e8f9012345678",
            "PROJ-1180: keep the review queue in step with the host",
            1,
            false,
            None,
            None,
        ),
        entry(
            "refs/remotes/origin/feat/repo-view",
            "origin/feat/repo-view",
            RefKind::RemoteBranch,
            "4d81f0c2a4b6d8e0f13579bdf02468ace13579bd",
            "feat(repo-view): browse branches and tags without a checkout",
            0,
            false,
            None,
            None,
        ),
        entry(
            "refs/remotes/upstream/trunk",
            "upstream/trunk",
            RefKind::RemoteBranch,
            "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
            "Merge pull request #482 from acme/platform",
            4,
            false,
            None,
            None,
        ),
        entry(
            "refs/tags/v1.0.0",
            "v1.0.0",
            RefKind::Tag,
            "0123456789abcdef0123456789abcdef01234567",
            "Release 1.0.0",
            200,
            false,
            Some("Release 1.0.0"),
            Some("Mara Vogel"),
        ),
        entry(
            "refs/tags/v0.9.0",
            "v0.9.0",
            RefKind::Tag,
            "89abcdef0123456789abcdef0123456789abcdef",
            "Release 0.9.0",
            300,
            false,
            None,
            None,
        ),
    ];
    rows[0].ahead = Some(AheadBehind::default());
    rows[1].ahead = Some(AheadBehind {
        ahead: 3,
        behind: 1,
        ..AheadBehind::default()
    });
    rows[2].ahead = Some(AheadBehind {
        ahead: 0,
        behind: 12,
        ..AheadBehind::default()
    });
    rows[3].ahead = Some(AheadBehind {
        ahead: 1,
        behind: 4,
        ..AheadBehind::default()
    });
    rows[4].ahead = Some(AheadBehind::default());
    rows[5].ahead = Some(AheadBehind {
        ahead: 3,
        behind: 1,
        ..AheadBehind::default()
    });
    rows[6].ahead = Some(AheadBehind {
        ahead: 0,
        behind: 2,
        ..AheadBehind::default()
    });
    RefList {
        rows,
        truncated: false,
        pull_requests: sample_pull_requests(),
    }
}

/// The clock [`sample_refs`] is read against.
#[doc(hidden)]
pub const SAMPLE_NOW: i64 = 1_796_600_000;

/// Rows for the headless scenes and snapshots of both frontends, as a repository with a main
/// worktree and four linked ones would list them: one current, one locked, one gone, and one
/// with an issue key in its branch.
#[doc(hidden)]
pub fn sample_worktrees() -> Vec<WorktreeInfo> {
    let glance = |reviewed: u64, comments: u64| ReviewGlance {
        reviewed_files: reviewed,
        open_comments: comments,
        ..ReviewGlance::default()
    };
    vec![
        WorktreeInfo {
            id: MAIN_WORKTREE_ID.to_string(),
            name: "acme-platform".to_string(),
            path: Some(PathBuf::from("/repos/acme-platform")),
            is_main: true,
            is_current: true,
            head_branch: Some("main".to_string()),
            head_oid: Some("9f2c1ab4d5e60718293a4b5c6d7e8f9012345678".to_string()),
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            is_missing: false,
            glance: None,
            issue_keys: Vec::new(),
        },
        WorktreeInfo {
            id: "review-queue".to_string(),
            name: "review-queue".to_string(),
            path: Some(PathBuf::from("/repos/review-queue")),
            is_main: false,
            is_current: false,
            head_branch: Some("feat/review-queue".to_string()),
            head_oid: Some("4d81f0c2a4b6d8e0f13579bdf02468ace13579bd".to_string()),
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            is_missing: false,
            glance: Some(glance(12, 2)),
            issue_keys: Vec::new(),
        },
        WorktreeInfo {
            id: "PROJ-1234".to_string(),
            name: "PROJ-1234-fix".to_string(),
            path: Some(PathBuf::from("/repos/PROJ-1234-fix")),
            is_main: false,
            is_current: false,
            head_branch: Some("PROJ-1234-fix".to_string()),
            head_oid: Some("c0ffee1234567890abcdef1234567890abcdef12".to_string()),
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            is_missing: false,
            glance: Some(glance(3, 1)),
            issue_keys: vec!["PROJ-1234".to_string()],
        },
        WorktreeInfo {
            id: "external-disk".to_string(),
            name: "external-disk".to_string(),
            path: Some(PathBuf::from("/Volumes/work/acme-platform")),
            is_main: false,
            is_current: false,
            head_branch: Some("feat/offline".to_string()),
            head_oid: Some("ab12cd34ef567890ab12cd34ef567890abcd1234".to_string()),
            is_locked: true,
            lock_reason: Some("external disk".to_string()),
            is_prunable: false,
            is_missing: false,
            glance: None,
            issue_keys: Vec::new(),
        },
        WorktreeInfo {
            id: "old-experiment".to_string(),
            name: "old-experiment".to_string(),
            path: Some(PathBuf::from("/repos/old-experiment")),
            is_main: false,
            is_current: false,
            head_branch: None,
            head_oid: Some("deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".to_string()),
            is_locked: false,
            lock_reason: None,
            is_prunable: true,
            is_missing: true,
            glance: None,
            issue_keys: Vec::new(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use super::*;
    use crate::git::GitRepository;
    use crate::providers::PullRequestInfo;
    use crate::{DiffTarget, ReviewWorkspace};

    fn run_git(dir: &Path, args: &[&str]) {
        // Distinct, increasing dates: without a commit-graph the count orders by committer
        // time, and equal seconds are the clock skew Git's own walk cannot see through.
        static NEXT_DATE: std::sync::atomic::AtomicI64 =
            std::sync::atomic::AtomicI64::new(1_700_000_000);
        let date = NEXT_DATE.fetch_add(60, std::sync::atomic::Ordering::Relaxed);
        let out = Command::new("git")
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .env("GIT_AUTHOR_DATE", format!("{date} +0000"))
            .env("GIT_COMMITTER_DATE", format!("{date} +0000"))
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A repository with one commit on `main`, in a temporary directory that outlives it.
    fn scratch_repo() -> (tempfile::TempDir, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let repo_dir = root.path().join("repo");
        std::fs::create_dir(&repo_dir).unwrap();
        run_git(&repo_dir, &["init", "-b", "main"]);
        std::fs::write(repo_dir.join("lib.rs"), "pub fn one() {}\n").unwrap();
        run_git(&repo_dir, &["add", "lib.rs"]);
        run_git(&repo_dir, &["commit", "-m", "init"]);
        (root, tempfile::tempdir().unwrap())
    }

    fn resolver() -> LinkResolver {
        LinkResolver::new(Vec::new(), None)
    }

    fn list(repo_dir: &Path) -> Vec<WorktreeInfo> {
        let git = GitRepository::discover(repo_dir).unwrap();
        list_worktrees(&git, &resolver()).unwrap()
    }

    #[test]
    fn a_main_worktree_alone_is_one_row_and_is_current() {
        let (root, _other) = scratch_repo();
        let rows = list(&root.path().join("repo"));
        assert_eq!(rows.len(), 1);
        let main = &rows[0];
        assert!(main.is_main);
        assert!(main.is_current);
        assert_eq!(main.head_branch.as_deref(), Some("main"));
        assert!(main.head_oid.is_some());
        assert!(!main.is_locked);
        assert!(!main.is_prunable);
        assert!(!main.is_switchable());
        assert!(main.compare_rev().is_some());
        assert!(main.path.as_deref().is_some_and(Path::is_dir));
    }

    #[test]
    fn linked_worktrees_are_listed_with_their_branches_and_the_current_one_is_marked() {
        let (root, other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        let linked = other.path().join("linked");
        run_git(
            &repo_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/linked",
                linked.to_str().unwrap(),
            ],
        );
        let rows = list(&repo_dir);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].is_main && rows[0].is_current);
        // Shown, copied and opened: as one writes a path, not the `\\?\C:\…` of Windows.
        for row in &rows {
            let path = row.path.as_ref().unwrap().display().to_string();
            assert!(!path.contains('?'), "{path}");
        }
        let linked_row = rows.iter().find(|r| !r.is_main).unwrap();
        assert_eq!(linked_row.head_branch.as_deref(), Some("feat/linked"));
        assert!(!linked_row.is_current);
        assert!(linked_row.is_switchable());
        assert!(linked_row.is_comparable());
        // Opened inside the linked worktree, that one is current and the main one is not.
        let rows = list(&linked);
        assert!(rows[0].is_main && !rows[0].is_current);
        assert!(rows.iter().any(|r| !r.is_main && r.is_current));
    }

    #[test]
    fn a_locked_worktree_reports_its_reason() {
        let (root, other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        let linked = other.path().join("locked");
        run_git(
            &repo_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/locked",
                linked.to_str().unwrap(),
            ],
        );
        run_git(
            &repo_dir,
            &[
                "worktree",
                "lock",
                "--reason",
                "external disk",
                linked.to_str().unwrap(),
            ],
        );
        let rows = list(&repo_dir);
        let locked = rows.iter().find(|r| !r.is_main).unwrap();
        assert!(locked.is_locked);
        assert_eq!(locked.lock_reason.as_deref(), Some("external disk"));
        assert!(!locked.is_prunable);
        assert!(!locked.is_missing);

        // Git keeps it when its folder is gone, and it is still said to be gone.
        std::fs::remove_dir_all(&linked).unwrap();
        let rows = list(&repo_dir);
        let locked = rows.iter().find(|r| !r.is_main).unwrap();
        assert!(!locked.is_prunable);
        assert!(locked.is_missing);
        assert!(!rows.iter().find(|r| r.is_main).unwrap().is_missing);
    }

    /// Git wrote where the worktree is before a folder above it moved behind a link.
    #[cfg(unix)]
    #[test]
    fn a_worktree_keeps_its_path_in_the_list_when_its_folder_is_gone() {
        let (root, other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        let (trees, disk) = (other.path().join("trees"), other.path().join("disk"));
        std::fs::create_dir(&trees).unwrap();
        let linked = trees.join("linked");
        run_git(
            &repo_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/linked",
                linked.to_str().unwrap(),
            ],
        );
        std::fs::rename(&trees, &disk).unwrap();
        std::os::unix::fs::symlink(&disk, &trees).unwrap();
        let listed = || {
            let rows = list(&repo_dir);
            let row = rows.into_iter().find(|r| !r.is_main).unwrap();
            (row.path.unwrap(), row.is_missing)
        };
        let there = disk.canonicalize().unwrap().join("linked");
        assert_eq!(listed(), (there.clone(), false));
        std::fs::remove_dir_all(disk.join("linked")).unwrap();
        assert_eq!(listed(), (there, true));
    }

    #[test]
    fn a_missing_worktree_directory_is_prunable_and_not_switchable() {
        let (root, other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        let linked = other.path().join("gone");
        run_git(
            &repo_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/gone",
                linked.to_str().unwrap(),
            ],
        );
        std::fs::remove_dir_all(&linked).unwrap();
        let rows = list(&repo_dir);
        let gone = rows.iter().find(|r| !r.is_main).unwrap();
        assert!(gone.is_prunable);
        assert!(!gone.is_switchable());
    }

    #[test]
    fn an_unborn_worktree_is_named_and_has_nothing_to_compare() {
        let worktree = WorktreeInfo {
            id: "fresh".to_string(),
            name: "fresh".to_string(),
            path: Some(PathBuf::from("/repos/fresh")),
            is_main: false,
            is_current: false,
            head_branch: Some("feat/fresh".to_string()),
            head_oid: None,
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            is_missing: false,
            glance: None,
            issue_keys: Vec::new(),
        };
        assert_eq!(worktree.head_label(), "unborn");
        assert_eq!(worktree.compare_rev(), None);
        assert!(!worktree.is_comparable());
        assert!(comparison_target("main", &worktree).is_none());
    }

    #[test]
    fn a_comparison_has_a_review_name_of_its_own() {
        let rows = sample_worktrees();
        let attached = &rows[1];
        assert_eq!(
            comparison_name(attached),
            "feat/review-queue (worktree review-queue)"
        );
        let target = comparison_target("main", attached).unwrap();
        assert_eq!(
            target,
            crate::git::DiffTarget::Range {
                base: "main".to_string(),
                head: "feat/review-queue".to_string(),
                name: Some("feat/review-queue (worktree review-queue)".to_string()),
                part: crate::review_scope::RangePart::All,
            }
        );
        // Detached names its commit the way the glance looks it up.
        let detached = &rows[4];
        assert_eq!(
            comparison_name(detached),
            "HEAD@deadbeef (worktree old-experiment)"
        );
        // The worktree already open is no comparison.
        assert!(comparison_target("main", &rows[0]).is_none());
    }

    #[test]
    fn a_linked_worktree_named_main_has_its_own_row_key() {
        let mut linked = sample_worktrees()[1].clone();
        linked.id = MAIN_WORKTREE_ID.to_string();
        linked.name = MAIN_WORKTREE_ID.to_string();
        let main = sample_worktrees().remove(0);
        assert_eq!(main.key(), "main");
        assert_eq!(linked.key(), "linked:main");
        assert_ne!(main.key(), linked.key());
    }

    #[test]
    fn a_comparisons_references_come_from_its_branch_not_its_name() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        run_git(&repo_dir, &["branch", "PROJ-9-old"]);
        let target = DiffTarget::Range {
            base: "main".to_string(),
            head: "PROJ-9-old".to_string(),
            name: Some("PROJ-9-old (worktree PROJ-8-old)".to_string()),
            part: crate::review_scope::RangePart::All,
        };
        let ws = ReviewWorkspace::open(&repo_dir, None, target).unwrap();
        assert_eq!(
            ws.context.branch_name, "PROJ-9-old (worktree PROJ-8-old)",
            "the session keeps its own name"
        );
        assert_eq!(ws.context.branch(), "PROJ-9-old");
        let keys = ws.extract_branch_issue_keys(&Default::default(), None);
        assert!(keys.iter().any(|key| key == "PROJ-9"), "{keys:?}");
        assert!(!keys.iter().any(|key| key == "PROJ-8"), "{keys:?}");
    }

    #[test]
    fn a_comparison_keeps_its_own_base_when_its_session_has_a_cached_pull_request() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        run_git(&repo_dir, &["branch", "PROJ-9-old"]);
        let target = DiffTarget::Range {
            base: "main".to_string(),
            head: "PROJ-9-old".to_string(),
            name: Some("PROJ-9-old (worktree wt-2)".to_string()),
            part: crate::review_scope::RangePart::All,
        };
        {
            let ws = ReviewWorkspace::open(&repo_dir, None, target.clone()).unwrap();
            let mut cached = PullRequestInfo {
                base_ref: "upstream/trunk".to_string(),
                head_ref: "PROJ-9-old".to_string(),
                number: 7,
                ..PullRequestInfo::default()
            };
            cached.provider = "github".to_string();
            ws.store.upsert_pr_cache(ws.session.id, &cached).unwrap();
        }
        // A cached pull request on the comparison's session does not move its base to the
        // pull request's display branch.
        let reopened = ReviewWorkspace::open(&repo_dir, None, target).unwrap();
        assert_eq!(reopened.context.base_ref, "main");
        assert_eq!(
            reopened.context.base_oid,
            reopened.git.resolve_commit("main")
        );
    }

    #[test]
    fn a_detached_head_has_an_oid_and_no_branch() {
        let (root, other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        let linked = other.path().join("detached");
        run_git(
            &repo_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/detached",
                linked.to_str().unwrap(),
            ],
        );
        run_git(&linked, &["checkout", "--detach"]);
        let rows = list(&repo_dir);
        let detached = rows.iter().find(|r| !r.is_main).unwrap();
        assert!(detached.head_branch.is_none());
        assert!(detached.head_oid.is_some());
        assert!(detached.head_label().starts_with("detached @"));
        assert!(detached.compare_rev().is_some());
    }

    #[test]
    fn a_bare_main_repository_lists_its_linked_worktree() {
        let root = tempfile::tempdir().unwrap();
        let repo_dir = root.path().join("bare.git");
        std::fs::create_dir(&repo_dir).unwrap();
        run_git(&repo_dir, &["init", "--bare", "-b", "main"]);
        // A bare repository has nothing to check out, so the branch is made by a worktree.
        let seed = root.path().join("seed");
        run_git(
            root.path(),
            &["clone", repo_dir.to_str().unwrap(), seed.to_str().unwrap()],
        );
        std::fs::write(seed.join("lib.rs"), "pub fn one() {}\n").unwrap();
        run_git(&seed, &["add", "lib.rs"]);
        run_git(&seed, &["commit", "-m", "init"]);
        run_git(&seed, &["push", "origin", "main"]);
        let linked = root.path().join("linked");
        run_git(
            &repo_dir,
            &["worktree", "add", linked.to_str().unwrap(), "main"],
        );

        // Discovery starts from the linked worktree; the main row is the bare repository.
        let rows = list(&linked);
        assert_eq!(rows.len(), 2);
        let main = rows.iter().find(|r| r.is_main).unwrap();
        assert!(main.path.is_none());
        assert!(!main.is_current);
        assert!(!main.is_switchable());
        assert!(main.head_branch.is_some());
        let linked_row = rows.iter().find(|r| !r.is_main).unwrap();
        assert!(linked_row.is_current);
    }

    #[test]
    fn branch_issue_keys_come_from_the_stored_patterns() {
        let (root, other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        let linked = other.path().join("PROJ-42-fix");
        run_git(
            &repo_dir,
            &[
                "worktree",
                "add",
                "-b",
                "PROJ-42-fix",
                linked.to_str().unwrap(),
            ],
        );
        let git = GitRepository::discover(&repo_dir).unwrap();
        let resolver = LinkResolver::new(
            vec![crate::autolinks::Autolink {
                key_prefix: "PROJ-".to_string(),
                url_template: "https://tracker.example.com/browse/<num>".to_string(),
                is_alphanumeric: true,
            }],
            None,
        );
        let rows = list_worktrees(&git, &resolver).unwrap();
        let linked_row = rows.iter().find(|r| !r.is_main).unwrap();
        assert_eq!(linked_row.issue_keys, vec!["PROJ-42".to_string()]);
    }

    fn git_out(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?} failed");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn refs_list_local_branches_remote_branches_and_tags() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        run_git(&repo_dir, &["checkout", "-b", "feat/one"]);
        std::fs::write(repo_dir.join("one.txt"), "one\n").unwrap();
        run_git(&repo_dir, &["add", "."]);
        run_git(&repo_dir, &["commit", "-m", "PROJ-9: add one"]);
        let feat_oid = git_out(&repo_dir, &["rev-parse", "HEAD"]);
        run_git(&repo_dir, &["checkout", "main"]);
        run_git(
            &repo_dir,
            &["update-ref", "refs/remotes/origin/feat/one", &feat_oid],
        );
        run_git(
            &repo_dir,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        run_git(&repo_dir, &["tag", "v0.9.0"]);
        run_git(&repo_dir, &["tag", "-a", "v1.0.0", "-m", "Release 1.0.0"]);
        run_git(
            &repo_dir,
            &["update-ref", "refs/glintdiff/pr/origin/7/head", &feat_oid],
        );

        let git = GitRepository::discover(&repo_dir).unwrap();
        let now = git_out(&repo_dir, &["log", "-1", "--format=%ct"])
            .parse::<i64>()
            .unwrap();
        let list = list_refs(&git, now).unwrap();

        let local: Vec<_> = list.of_kind(RefKind::LocalBranch).collect();
        assert_eq!(
            local
                .iter()
                .map(|row| row.short_name.as_str())
                .collect::<Vec<_>>(),
            ["main", "feat/one"],
            "the checked-out branch is first"
        );
        assert!(local[0].is_head);
        assert!(!local[1].is_head);
        assert_eq!(local[1].tip_subject, "PROJ-9: add one");

        let remote: Vec<_> = list.of_kind(RefKind::RemoteBranch).collect();
        assert_eq!(
            remote
                .iter()
                .map(|row| row.short_name.as_str())
                .collect::<Vec<_>>(),
            ["origin/feat/one"],
            "a remote HEAD symref is not a branch"
        );

        let tags: Vec<_> = list.of_kind(RefKind::Tag).collect();
        assert_eq!(
            tags.iter()
                .map(|row| row.short_name.as_str())
                .collect::<Vec<_>>(),
            ["v0.9.0", "v1.0.0"]
        );
        let annotated = tags.iter().find(|row| row.short_name == "v1.0.0").unwrap();
        assert_eq!(annotated.annotation.as_deref(), Some("Release 1.0.0"));
        assert_eq!(annotated.tagger.as_deref(), Some("Tester"));
        assert!(annotated.tip_oid.is_some());
        let lightweight = tags.iter().find(|row| row.short_name == "v0.9.0").unwrap();
        assert!(lightweight.annotation.is_none());

        assert!(
            list.rows
                .iter()
                .all(|row| !row.full_name.contains("refs/glintdiff/")),
            "fetched pull request refs are not listed"
        );
    }

    #[test]
    fn stale_rows_are_marked_after_the_window() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        let git = GitRepository::discover(&repo_dir).unwrap();
        let committed = git_out(&repo_dir, &["log", "-1", "--format=%ct"])
            .parse::<i64>()
            .unwrap();
        let fresh = list_refs(&git, committed).unwrap();
        assert!(!fresh.rows[0].stale);
        assert_eq!(fresh.rows[0].age_label(committed).as_deref(), Some("today"));
        let later = committed + (STALE_AFTER_DAYS + 1) * DAY_SECS;
        let stale = list_refs(&git, later).unwrap();
        assert!(stale.rows[0].stale);
        assert_eq!(stale.rows[0].age_label(later).as_deref(), Some("3mo ago"));
    }

    #[test]
    fn ahead_and_behind_are_counted_against_the_base() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        run_git(&repo_dir, &["checkout", "-b", "feat/ahead"]);
        for n in 1..=2 {
            std::fs::write(repo_dir.join("ahead.txt"), format!("{n}\n")).unwrap();
            run_git(&repo_dir, &["add", "."]);
            run_git(&repo_dir, &["commit", "-m", &format!("ahead {n}")]);
        }
        let ahead_oid = git_out(&repo_dir, &["rev-parse", "HEAD"]);
        run_git(&repo_dir, &["checkout", "main"]);
        std::fs::write(repo_dir.join("main.txt"), "main\n").unwrap();
        run_git(&repo_dir, &["add", "."]);
        run_git(&repo_dir, &["commit", "-m", "main moves"]);

        let git = GitRepository::discover(&repo_dir).unwrap();
        assert_eq!(
            git.default_base().map(|(name, _)| name),
            Some("main".into())
        );
        let counts = ahead_behind(
            &git,
            "main",
            &[AheadBehindTip {
                key: "refs/heads/feat/ahead".to_string(),
                oid: ahead_oid,
            }],
        )
        .unwrap();
        assert_eq!(
            counts,
            vec![(
                "refs/heads/feat/ahead".to_string(),
                AheadBehind {
                    ahead: 2,
                    behind: 1,
                    ..AheadBehind::default()
                }
            )]
        );
        assert_eq!(counts[0].1.label(), "2 ahead · 1 behind");
    }

    fn commit_file(dir: &Path, file: &str, text: &str, message: &str) {
        std::fs::write(dir.join(file), text).unwrap();
        run_git(dir, &["add", "."]);
        run_git(dir, &["commit", "-m", message]);
    }

    /// `git rev-list --left-right --count <left>...<right>`: what only `left` has, what only
    /// `right` has.
    fn rev_list_counts(dir: &Path, left: &str, right: &str) -> (u32, u32) {
        let spec = format!("{left}...{right}");
        let out = git_out(dir, &["rev-list", "--left-right", "--count", &spec]);
        let mut parts = out.split_whitespace();
        let left = parts.next().unwrap().parse().unwrap();
        let right = parts.next().unwrap().parse().unwrap();
        (left, right)
    }

    /// Commits `file` with a fixed committer date, for the clock cases.
    fn commit_file_at(dir: &Path, file: &str, text: &str, message: &str, date: i64) {
        std::fs::write(dir.join(file), text).unwrap();
        run_git(dir, &["add", "."]);
        let out = Command::new("git")
            .args(["-c", "commit.gpgsign=false", "commit", "-m", message])
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .env("GIT_AUTHOR_DATE", format!("{date} +0000"))
            .env("GIT_COMMITTER_DATE", format!("{date} +0000"))
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git commit failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A random DAG with merges, built with fast-import: four branch refs, each commit on one
    /// of them, sometimes merging another branch's tip. Returns `(base, tip)` refs.
    fn random_graph(dir: &Path, seed: u64, commits: usize, same_time: bool) -> (String, String) {
        run_git(dir, &["init", "--quiet", "-b", "main"]);
        let mut rng = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407)
            | 1;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let mut script = String::new();
        let mut time = 1_700_000_000i64;
        script.push_str(&format!(
            "commit refs/heads/b0\nmark :1\ncommitter T <t@e> {time} +0000\ndata 2\nr\n\n"
        ));
        let mut tips = [1usize; 4];
        for i in 2..=commits {
            let branch = (next() % 4) as usize;
            if !same_time {
                time += 1;
            }
            let parent = tips[branch];
            let merge = (i > 3 && next() % 3 == 0)
                .then(|| (next() as usize % (i - 1)) + 1)
                .filter(|merge| *merge != parent);
            let message = format!("c{i}\n");
            script.push_str(&format!(
                "commit refs/heads/b{branch}\nmark :{i}\ncommitter T <t@e> {time} +0000\ndata {}\n{message}from :{parent}\n",
                message.len()
            ));
            if let Some(merge) = merge {
                script.push_str(&format!("merge :{merge}\n"));
            }
            script.push('\n');
            tips[branch] = i;
        }
        script.push_str("done\n");
        fast_import(dir, &script);
        (
            git_out(dir, &["rev-parse", "refs/heads/b0"]),
            git_out(dir, &["rev-parse", "refs/heads/b1"]),
        )
    }

    /// The walk's count of a small graph, checked to be exact and to equal Git's.
    fn assert_counts_like_git(dir: &Path, base: &str, tip: &str, label: &str) {
        let git = GitRepository::discover(dir).unwrap();
        let expected = rev_list_counts(dir, tip, base);
        let counts = ahead_behind(
            &git,
            base,
            &[AheadBehindTip {
                key: "tip".to_string(),
                oid: tip.to_string(),
            }],
        )
        .unwrap();
        let count = counts[0].1;
        assert!(
            !count.ahead_unknown && !count.behind_unknown,
            "{label}: a small graph is counted, not given up on: {count:?}"
        );
        assert_eq!(
            (count.ahead, count.behind),
            expected,
            "{label}: {}",
            count.label()
        );
    }

    #[test]
    fn a_partial_commit_graph_still_counts_only_what_is_unique() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        for n in 1..=19 {
            commit_file(
                &repo_dir,
                "history.txt",
                &format!("{n}\n"),
                &format!("history {n}"),
            );
        }
        // Twenty commits in the graph, then one new commit on each side of them.
        run_git(&repo_dir, &["commit-graph", "write", "--reachable"]);
        run_git(&repo_dir, &["checkout", "-b", "feat"]);
        commit_file(&repo_dir, "feat.txt", "1\n", "feat 1");
        let tip = git_out(&repo_dir, &["rev-parse", "HEAD"]);
        run_git(&repo_dir, &["checkout", "main"]);
        commit_file(&repo_dir, "main.txt", "1\n", "main 1");
        assert_eq!(rev_list_counts(&repo_dir, "feat", "main"), (1, 1));
        assert_counts_like_git(&repo_dir, "main", &tip, "one commit each after the graph");
    }

    #[test]
    fn a_base_commit_dated_before_its_parent_is_not_counted_twice() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        for n in 1..=19 {
            commit_file(
                &repo_dir,
                "history.txt",
                &format!("{n}\n"),
                &format!("history {n}"),
            );
        }
        run_git(&repo_dir, &["checkout", "-b", "feat"]);
        commit_file(&repo_dir, "feat.txt", "1\n", "feat 1");
        let tip = git_out(&repo_dir, &["rev-parse", "HEAD"]);
        run_git(&repo_dir, &["checkout", "main"]);
        // The base's newest commit says it is older than its parent.
        commit_file_at(&repo_dir, "main.txt", "1\n", "main 1", 1_500_000_000);
        assert_eq!(rev_list_counts(&repo_dir, "feat", "main"), (1, 1));
        assert_counts_like_git(&repo_dir, "main", &tip, "a backdated base commit");
    }

    #[test]
    fn commits_in_the_same_second_are_counted_exactly() {
        let root = tempfile::tempdir().unwrap();
        let repo_dir = root.path().join("repo");
        std::fs::create_dir(&repo_dir).unwrap();
        run_git(&repo_dir, &["init", "--quiet", "-b", "main"]);
        let same = 1_700_500_000;
        commit_file_at(&repo_dir, "root.txt", "root\n", "root", same);
        run_git(&repo_dir, &["checkout", "-b", "feat"]);
        commit_file_at(&repo_dir, "feat.txt", "1\n", "feat 1", same);
        commit_file_at(&repo_dir, "feat.txt", "2\n", "feat 2", same);
        let tip = git_out(&repo_dir, &["rev-parse", "HEAD"]);
        run_git(&repo_dir, &["checkout", "main"]);
        for n in 1..=3 {
            commit_file_at(
                &repo_dir,
                "main.txt",
                &format!("{n}\n"),
                &format!("main {n}"),
                same,
            );
        }
        assert_eq!(rev_list_counts(&repo_dir, "feat", "main"), (2, 3));
        assert_counts_like_git(&repo_dir, "main", &tip, "equal commit times");
    }

    #[test]
    fn randomised_graphs_match_git_in_every_ordering_mode() {
        for seed in 0..5u64 {
            let root = tempfile::tempdir().unwrap();
            let repo = root.path().join("repo");
            std::fs::create_dir(&repo).unwrap();
            let (base, tip) = random_graph(&repo, seed, 13 + seed as usize, false);
            assert_counts_like_git(&repo, &base, &tip, "no commit-graph");
            run_git(&repo, &["commit-graph", "write", "--reachable"]);
            assert_counts_like_git(&repo, &base, &tip, "full commit-graph");

            // One new commit on each side after the graph was written.
            run_git(&repo, &["checkout", "-b", "late-feat", &tip]);
            commit_file(&repo, "late-feat.txt", "1\n", "late feat");
            let late_tip = git_out(&repo, &["rev-parse", "HEAD"]);
            run_git(&repo, &["checkout", "b0"]);
            commit_file(&repo, "late-main.txt", "1\n", "late main");
            let late_base = git_out(&repo, &["rev-parse", "HEAD"]);
            assert_counts_like_git(&repo, &late_base, &late_tip, "partial commit-graph");
        }

        // Equal seconds and a full graph.
        for seed in 0..3u64 {
            let root = tempfile::tempdir().unwrap();
            let repo = root.path().join("repo");
            std::fs::create_dir(&repo).unwrap();
            let (base, tip) = random_graph(&repo, seed, 12, true);
            assert_counts_like_git(&repo, &base, &tip, "equal times, no graph");
            run_git(&repo, &["commit-graph", "write", "--reachable"]);
            assert_counts_like_git(&repo, &base, &tip, "equal times, full graph");
        }

        // Two unrelated roots.
        {
            let root = tempfile::tempdir().unwrap();
            let repo = root.path().join("repo");
            std::fs::create_dir(&repo).unwrap();
            run_git(&repo, &["init", "--quiet", "-b", "main"]);
            let mut script = String::new();
            for (mark, name) in [(1, "left"), (2, "right")] {
                script.push_str(&format!(
                    "commit refs/heads/{name}\nmark :{mark}\ncommitter T <t@e> {} +0000\ndata 6\nroot\n\n",
                    1_700_000_000 + mark
                ));
            }
            for mark in 3..=6 {
                let name = if mark % 2 == 0 { "left" } else { "right" };
                let from = if name == "left" { 1 } else { 2 };
                let message = format!("c{mark}\n");
                script.push_str(&format!(
                    "commit refs/heads/{name}\nmark :{mark}\ncommitter T <t@e> {} +0000\ndata {}\n{message}from :{from}\n\n",
                    1_700_000_000 + mark,
                    message.len()
                ));
            }
            script.push_str("done\n");
            fast_import(&repo, &script);
            assert_counts_like_git(
                &repo,
                "right",
                &git_out(&repo, &["rev-parse", "left"]),
                "unrelated histories",
            );
        }

        // One commit dated before its parent, on a small graph.
        {
            let (root, _other) = scratch_repo();
            let repo_dir = root.path().join("repo");
            run_git(&repo_dir, &["checkout", "-b", "skewed"]);
            for n in 1..=3 {
                commit_file(&repo_dir, "s.txt", &format!("{n}\n"), &format!("s{n}"));
            }
            commit_file_at(&repo_dir, "s.txt", "4\n", "s4", 1_400_000_000);
            let tip = git_out(&repo_dir, &["rev-parse", "HEAD"]);
            assert_counts_like_git(&repo_dir, "main", &tip, "one skewed commit");
        }
    }

    #[test]
    fn a_shallow_clone_counts_to_its_boundary_like_git() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        for n in 1..=4 {
            commit_file(&repo_dir, "h.txt", &format!("{n}\n"), &format!("h{n}"));
        }
        run_git(&repo_dir, &["checkout", "-b", "feat"]);
        commit_file(&repo_dir, "f.txt", "1\n", "f1");
        run_git(&repo_dir, &["checkout", "main"]);
        commit_file(&repo_dir, "m.txt", "1\n", "m1");

        let clone = root.path().join("shallow");
        run_git(
            root.path(),
            &[
                "clone",
                "--quiet",
                "--depth",
                "2",
                "--no-single-branch",
                &format!("file://{}", repo_dir.display()),
                clone.to_str().unwrap(),
            ],
        );
        assert!(clone.join(".git/shallow").is_file(), "the clone is shallow");
        let tip = git_out(&clone, &["rev-parse", "origin/feat"]);
        assert_counts_like_git(&clone, "origin/main", &tip, "a shallow clone");
    }

    #[test]
    fn ahead_and_behind_match_git_on_merges_and_criss_cross_histories() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        // A branch that merged the base in.
        run_git(&repo_dir, &["checkout", "-b", "feat"]);
        commit_file(&repo_dir, "work.txt", "1\n", "feat 1");
        commit_file(&repo_dir, "work.txt", "2\n", "feat 2");
        run_git(&repo_dir, &["checkout", "main"]);
        commit_file(&repo_dir, "main.txt", "1\n", "main 1");
        commit_file(&repo_dir, "main.txt", "2\n", "main 2");
        run_git(&repo_dir, &["checkout", "feat"]);
        run_git(&repo_dir, &["merge", "--no-edit", "main"]);
        let merged = git_out(&repo_dir, &["rev-parse", "HEAD"]);
        run_git(&repo_dir, &["checkout", "main"]);
        commit_file(&repo_dir, "main.txt", "3\n", "main 3");

        let git = GitRepository::discover(&repo_dir).unwrap();
        let expected = rev_list_counts(&repo_dir, "feat", "main");
        let counts = ahead_behind(
            &git,
            "main",
            &[AheadBehindTip {
                key: "refs/heads/feat".to_string(),
                oid: merged,
            }],
        )
        .unwrap();
        assert_eq!(
            (counts[0].1.ahead, counts[0].1.behind),
            expected,
            "a branch that merged the base in"
        );

        // A branch the base merged: the base has the branch's commit and then moves on.
        run_git(&repo_dir, &["checkout", "-b", "base-merge", "main"]);
        commit_file(&repo_dir, "base-merge.txt", "1\n", "branch work");
        run_git(&repo_dir, &["checkout", "main"]);
        run_git(&repo_dir, &["merge", "--no-edit", "base-merge"]);
        commit_file(&repo_dir, "main.txt", "4\n", "main after the merge");
        let base_merge = git_out(&repo_dir, &["rev-parse", "base-merge"]);
        let expected = rev_list_counts(&repo_dir, "base-merge", "main");
        let counts = ahead_behind(
            &git,
            "main",
            &[AheadBehindTip {
                key: "refs/heads/base-merge".to_string(),
                oid: base_merge,
            }],
        )
        .unwrap();
        assert_eq!(
            (counts[0].1.ahead, counts[0].1.behind),
            expected,
            "a branch the base merged"
        );

        // Criss-cross: each of two branches merges the other's pre-merge tip.
        run_git(&repo_dir, &["checkout", "-b", "cross/a", "main"]);
        commit_file(&repo_dir, "a.txt", "1\n", "a1");
        let a1 = git_out(&repo_dir, &["rev-parse", "HEAD"]);
        run_git(&repo_dir, &["checkout", "-b", "cross/b", "main"]);
        commit_file(&repo_dir, "b.txt", "1\n", "b1");
        run_git(&repo_dir, &["checkout", "cross/a"]);
        run_git(&repo_dir, &["merge", "--no-edit", "cross/b"]);
        let ma = git_out(&repo_dir, &["rev-parse", "HEAD"]);
        run_git(&repo_dir, &["checkout", "cross/b"]);
        run_git(&repo_dir, &["merge", "--no-edit", &a1]);
        let mb = git_out(&repo_dir, &["rev-parse", "HEAD"]);

        let expected = rev_list_counts(&repo_dir, &ma, &mb);
        let counts = ahead_behind(
            &git,
            &mb,
            &[AheadBehindTip {
                key: "MA".to_string(),
                oid: ma,
            }],
        )
        .unwrap();
        assert_eq!(
            (counts[0].1.ahead, counts[0].1.behind),
            expected,
            "criss-cross merges"
        );
    }

    #[test]
    fn a_walk_stops_at_its_cap_and_says_so() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        run_git(&repo_dir, &["checkout", "-b", "cap"]);
        for n in 1..=4 {
            commit_file(&repo_dir, "cap.txt", &format!("{n}\n"), &format!("cap {n}"));
        }
        let tip = git_out(&repo_dir, &["rev-parse", "HEAD"]);
        let git = GitRepository::discover(&repo_dir).unwrap();
        assert_eq!(rev_list_counts(&repo_dir, "cap", "main").0, 4);
        let capped = ahead_behind_capped(
            &git,
            "main",
            &[AheadBehindTip {
                key: "refs/heads/cap".to_string(),
                oid: tip.clone(),
            }],
            2,
        )
        .unwrap();
        assert_eq!(
            capped[0].1,
            AheadBehind {
                ahead: 2,
                behind: 0,
                ahead_capped: true,
                behind_capped: false,
                ..AheadBehind::default()
            }
        );
        let full = ahead_behind(
            &git,
            "main",
            &[AheadBehindTip {
                key: "refs/heads/cap".to_string(),
                oid: tip,
            }],
        )
        .unwrap();
        assert_eq!((full[0].1.ahead, full[0].1.ahead_capped), (4, false));
        let count = AheadBehind {
            ahead: AHEAD_BEHIND_CAP,
            behind: 0,
            ahead_capped: true,
            behind_capped: false,
            ..AheadBehind::default()
        };
        assert_eq!(count.label(), "999+ ahead");
    }

    fn fast_import(dir: &Path, script: &str) {
        use std::io::Write;
        let mut child = Command::new("git")
            .args(["fast-import"])
            .current_dir(dir)
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("git fast-import");
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "git fast-import failed: {}\nscript tail: {}",
            String::from_utf8_lossy(&out.stderr),
            &script[script.len().saturating_sub(600)..]
        );
    }

    /// A main branch with `shared` commits, a branch 5 ahead and 5 behind that merged main,
    /// and an `old` branch 3 behind. All by fast-import, so 50,000 commits stay quick.
    fn large_history_repo(shared: usize) -> (tempfile::TempDir, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        run_git(&repo, &["init", "--quiet", "-b", "main"]);
        let mut script = String::new();
        let mark = |n: usize| n;
        let base_time = 1_600_000_000i64;
        for i in 1..=shared {
            script.push_str(&format!(
                "commit refs/heads/main\nmark :{}\ncommitter Tester <tester@example.com> {} +0000\ndata {}\nmain {}\n\n",
                mark(i),
                base_time + i as i64,
                format!("main {i}\n").len(),
                i
            ));
        }
        let fork = shared.saturating_sub(10);
        let merge_at = shared.saturating_sub(5);
        // Four branch commits and the merge: five ahead of `main` at `merge_at`.
        let mut next = shared + 1;
        for n in 0..4 {
            let from = if n == 0 {
                format!("from :{fork}\n")
            } else {
                String::new()
            };
            script.push_str(&format!(
                "commit refs/heads/merged\nmark :{}\ncommitter Tester <tester@example.com> {} +0000\ndata {}\nmerged {n}\n{from}\n",
                mark(next),
                base_time + shared as i64 + n as i64 + 1,
                format!("merged {n}\n").len(),
            ));
            next += 1;
        }
        script.push_str(&format!(
            "reset refs/heads/merge-point\nfrom :{}\n\ncommit refs/heads/merged\nmark :{}\ncommitter Tester <tester@example.com> {} +0000\ndata {}\nmerge main\nfrom :{}\nmerge refs/heads/merge-point\n\nreset refs/heads/merge-point\n\n",
            merge_at,
            mark(next),
            base_time + shared as i64 + 10,
            "merge main\n".len(),
            next - 1,
        ));
        script.push_str(&format!(
            "reset refs/heads/old\nfrom :{}\n\n",
            shared.saturating_sub(3)
        ));
        script.push_str("done\n");
        fast_import(&repo, &script);
        (root, repo)
    }

    #[test]
    fn a_budget_that_runs_out_marks_only_what_it_knows() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        run_git(&repo_dir, &["checkout", "-b", "budget"]);
        for n in 0..4 {
            commit_file(&repo_dir, "budget.txt", &format!("{n}\n"), "budget");
        }
        let tip = git_out(&repo_dir, &["rev-parse", "HEAD"]);
        let git = GitRepository::discover(&repo_dir).unwrap();
        let (counts, pops) = ahead_behind_with_budget(
            &git,
            "main",
            &[AheadBehindTip {
                key: "refs/heads/budget".to_string(),
                oid: tip,
            }],
            2,
            2,
        )
        .unwrap();
        assert_eq!(pops, 2, "the budget is taken");
        let count = counts[0].1;
        assert!(count.ahead_capped && count.ahead == 2, "{count:?}");
        assert!(count.behind_unknown, "{count:?}");
        assert!(count.label().contains("2+ ahead"), "{}", count.label());

        let (counts, _) = ahead_behind_with_budget(
            &git,
            "main",
            &[AheadBehindTip {
                key: "refs/heads/budget".to_string(),
                oid: git_out(&repo_dir, &["rev-parse", "HEAD"]),
            }],
            999,
            0,
        )
        .unwrap();
        assert!(counts[0].1.ahead_unknown && counts[0].1.behind_unknown);
        assert_eq!(counts[0].1.label(), "n/a");
    }

    #[test]
    fn large_histories_count_exactly_with_and_without_a_commit_graph_within_the_budget() {
        let (_root, repo_dir) = large_history_repo(50_000);
        let git = GitRepository::discover(&repo_dir).unwrap();
        for with_graph in [true, false] {
            if with_graph {
                run_git(&repo_dir, &["commit-graph", "write", "--reachable"]);
            } else {
                let _ = std::fs::remove_file(repo_dir.join(".git/objects/info/commit-graph"));
            }
            for (name, expected) in [("merged", (5u32, 5u32)), ("old", (0, 3))] {
                let tip = git_out(&repo_dir, &["rev-parse", name]);
                let (counts, pops) = ahead_behind_with_budget(
                    &git,
                    "main",
                    &[AheadBehindTip {
                        key: format!("refs/heads/{name}"),
                        oid: tip,
                    }],
                    AHEAD_BEHIND_CAP,
                    AHEAD_BEHIND_POP_BUDGET,
                )
                .unwrap();
                assert_eq!(
                    (counts[0].1.ahead, counts[0].1.behind),
                    expected,
                    "{name} with commit-graph={with_graph}"
                );
                let expected = rev_list_counts(&repo_dir, name, "main");
                assert_eq!(
                    (counts[0].1.ahead, counts[0].1.behind),
                    expected,
                    "{name} matches git with commit-graph={with_graph}"
                );
                assert!(
                    pops <= AHEAD_BEHIND_POP_BUDGET,
                    "{name} made {pops} pops, more than the budget"
                );
            }
        }
    }

    #[test]
    fn skewed_timestamps_terminate_within_the_budget_without_a_commit_graph() {
        let root = tempfile::tempdir().unwrap();
        let repo_dir = root.path().join("repo");
        std::fs::create_dir(&repo_dir).unwrap();
        run_git(&repo_dir, &["init", "--quiet", "-b", "main"]);
        let mut script = String::new();
        for i in 1..=10 {
            script.push_str(&format!(
                "commit refs/heads/main\nmark :{}\ncommitter Tester <tester@example.com> {} +0000\ndata {}\nmain {}\n\n",
                i,
                1_600_000_000 + i,
                format!("main {i}\n").len(),
                i
            ));
        }
        // A branch whose commit times fall as it gets newer: parent newer than child.
        for n in 0..6 {
            let from = if n == 0 { "from :5\n" } else { "" };
            script.push_str(&format!(
                "commit refs/heads/skewed\nmark :{}\ncommitter Tester <tester@example.com> {} +0000\ndata {}\nskewed {n}\n{from}\n",
                11 + n,
                1_500_000_000 - n as i64,
                format!("skewed {n}\n").len(),
            ));
        }
        script.push_str("done\n");
        fast_import(&repo_dir, &script);
        let tip = git_out(&repo_dir, &["rev-parse", "skewed"]);
        let git = GitRepository::discover(&repo_dir).unwrap();
        let (counts, pops) = ahead_behind_with_budget(
            &git,
            "main",
            &[AheadBehindTip {
                key: "refs/heads/skewed".to_string(),
                oid: tip,
            }],
            AHEAD_BEHIND_CAP,
            AHEAD_BEHIND_POP_BUDGET,
        )
        .unwrap();
        assert!(pops <= AHEAD_BEHIND_POP_BUDGET);
        assert_eq!(counts.len(), 1, "the walk answers");
    }

    #[test]
    #[ignore = "timing report, run in release by hand"]
    fn timings_for_large_histories() {
        for shared in [15_000usize, 50_000] {
            let (_root, repo_dir) = large_history_repo(shared);
            let git = GitRepository::discover(&repo_dir).unwrap();
            let tip = git_out(&repo_dir, &["rev-parse", "merged"]);
            let tip = AheadBehindTip {
                key: "refs/heads/merged".to_string(),
                oid: tip,
            };
            run_git(&repo_dir, &["commit-graph", "write", "--reachable"]);
            let with_graph = std::time::Instant::now();
            for _ in 0..20 {
                let _ = ahead_behind(&git, "main", std::slice::from_ref(&tip)).unwrap();
            }
            let with_graph = with_graph.elapsed() / 20;
            let _ = std::fs::remove_file(repo_dir.join(".git/objects/info/commit-graph"));
            let without = std::time::Instant::now();
            for _ in 0..20 {
                let _ = ahead_behind(&git, "main", std::slice::from_ref(&tip)).unwrap();
            }
            let without = without.elapsed() / 20;
            println!(
                "ahead_behind {shared} shared commits: with graph {:?}, without {:?}",
                with_graph, without
            );
        }
    }

    #[test]
    fn the_ref_list_is_capped_and_says_when_it_was_cut() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        let oid = git_out(&repo_dir, &["rev-parse", "HEAD"]);
        for n in 0..4 {
            run_git(
                &repo_dir,
                &["update-ref", &format!("refs/heads/extra/{n}"), &oid],
            );
        }
        let git = GitRepository::discover(&repo_dir).unwrap();
        let now = 1_796_600_000;
        let cut = list_refs_capped(&git, now, 3).unwrap();
        assert_eq!(cut.rows.len(), 3);
        assert!(cut.truncated, "the cut is said, not silent");
        let whole = list_refs_capped(&git, now, 5).unwrap();
        assert_eq!(whole.rows.len(), 5);
        assert!(!whole.truncated, "a list that fits is not a cut one");
    }

    #[test]
    fn tags_that_point_at_trees_or_blobs_are_skipped_without_a_panic() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        run_git(&repo_dir, &["tag", "blobtag", "main:lib.rs"]);
        run_git(&repo_dir, &["tag", "treetag", "main^{tree}"]);
        let git = GitRepository::discover(&repo_dir).unwrap();
        let list = list_refs(&git, 1_796_600_000).unwrap();
        assert!(
            list.of_kind(RefKind::Tag).next().is_none(),
            "a tag that names no commit has no row"
        );
        assert!(
            list.of_kind(RefKind::LocalBranch)
                .any(|row| row.short_name == "main")
        );
    }

    #[test]
    fn only_a_remote_head_symref_is_excluded_not_a_branch_or_tag_named_head() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        let oid = git_out(&repo_dir, &["rev-parse", "HEAD"]);
        run_git(&repo_dir, &["update-ref", "refs/heads/x/HEAD", &oid]);
        run_git(&repo_dir, &["update-ref", "refs/tags/x/HEAD", &oid]);
        run_git(
            &repo_dir,
            &["update-ref", "refs/remotes/origin/x/HEAD", &oid],
        );
        run_git(
            &repo_dir,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        let git = GitRepository::discover(&repo_dir).unwrap();
        let list = list_refs(&git, 1_796_600_000).unwrap();
        let names: Vec<&str> = list.rows.iter().map(|row| row.full_name.as_str()).collect();
        assert!(names.contains(&"refs/heads/x/HEAD"));
        assert!(names.contains(&"refs/tags/x/HEAD"));
        assert!(names.contains(&"refs/remotes/origin/x/HEAD"));
        assert!(
            !names.contains(&"refs/remotes/origin/HEAD"),
            "only the remote HEAD symref is not a branch"
        );
    }

    #[test]
    fn a_browse_ref_keeps_the_commit_it_started_at_when_the_ref_moves() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        run_git(&repo_dir, &["checkout", "-b", "moved"]);
        let old_commit = git_out(&repo_dir, &["rev-parse", "HEAD"]);
        let git = GitRepository::discover(&repo_dir).unwrap();
        let list = list_refs(&git, 1_796_600_000).unwrap();
        let entry = list
            .of_kind(RefKind::LocalBranch)
            .find(|row| row.short_name == "moved")
            .unwrap();
        let browse = BrowseRef::of_entry(entry).unwrap();
        assert_eq!(browse.rev, old_commit);

        commit_file(&repo_dir, "moved.txt", "1\n", "move the branch");
        let new_commit = git_out(&repo_dir, &["rev-parse", "HEAD"]);
        assert_ne!(old_commit, new_commit);
        assert_eq!(git.resolve_commit(&browse.rev), Some(old_commit));
        assert_eq!(
            browse.target(),
            crate::git::DiffTarget::SingleCommit {
                rev: browse.rev.clone()
            }
        );
    }

    #[test]
    fn a_browse_ref_reads_its_revision_and_says_it_is_read_only() {
        let entry = &sample_refs().rows[1];
        let browse = BrowseRef::of_entry(entry).unwrap();
        assert_eq!(browse.rev, entry.tip_oid.clone().unwrap());
        assert_eq!(browse.label, "feat/repo-view");
        assert_eq!(browse.banner(), "Browsing feat/repo-view · read-only");
        assert_eq!(
            browse.target(),
            crate::git::DiffTarget::SingleCommit {
                rev: entry.tip_oid.clone().unwrap()
            }
        );
        assert!(is_read_only_browse(Some(&browse)));
        assert!(!is_read_only_browse(None));
    }

    #[test]
    fn the_files_at_a_ref_are_a_review_that_ends_where_it_begins() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        run_git(&repo_dir, &["checkout", "-b", "feat/other"]);
        commit_file(&repo_dir, "other.txt", "1\n", "add a file");
        let tip = git_out(&repo_dir, &["rev-parse", "HEAD"]);
        commit_file(&repo_dir, "later.txt", "1\n", "add a later file");

        let browse = BrowseRef::new(tip.clone(), "feat/other (old)");
        let target = browse.review_target();
        assert_eq!(BrowseRef::of_target(&target), Some(browse));
        assert!(!target.is_checked_out());
        assert!(!target.includes_working_tree());
        // The same commit under another name is another piece of work.
        assert!(!target.same_review(&BrowseRef::of_commit(&tip).review_target()));

        // Also when the app was started with a base to compare with.
        for base in [None, Some("main")] {
            let ws = crate::ReviewWorkspace::open(&repo_dir, base, target.clone()).unwrap();
            assert!(ws.context.commits.is_empty());
            assert_eq!(ws.context.head_oid.as_deref(), Some(tip.as_str()));
            assert_eq!(ws.context.merge_base_oid, ws.context.head_oid);
            assert!(
                ws.git
                    .list_changes(&ws.context, &target, None)
                    .unwrap()
                    .is_empty()
            );
            let files = ws.list_repo_files_bounded().unwrap().paths;
            assert!(files.iter().any(|path| path == "other.txt"));
            assert!(!files.iter().any(|path| path == "later.txt"));
        }

        // A comparison whose two ends are one commit is no such piece of work, nor is any
        // other review.
        let entry = &sample_refs().rows[1];
        let compared = entry.compare_target(entry.compare_rev()).unwrap();
        for other in [compared, crate::git::DiffTarget::default()] {
            assert_eq!(BrowseRef::of_target(&other), None);
        }
    }

    #[test]
    fn a_ref_comparison_has_a_name_of_its_own() {
        let entry = &sample_refs().rows[1];
        let target = entry.compare_target("main").unwrap();
        assert_eq!(
            target,
            crate::git::DiffTarget::Range {
                base: "main".to_string(),
                head: "refs/heads/feat/repo-view".to_string(),
                name: Some("feat/repo-view (ref refs/heads/feat/repo-view)".to_string()),
                part: crate::review_scope::RangePart::All,
            }
        );
        assert_eq!(
            ref_comparison_name(entry),
            "feat/repo-view (ref refs/heads/feat/repo-view)"
        );

        // A local branch named `origin/x` and a remote branch `origin/x` have the same short
        // name and must not share a comparison session.
        let mut local = entry.clone();
        local.short_name = "origin/x".to_string();
        local.full_name = "refs/heads/origin/x".to_string();
        let mut remote = entry.clone();
        remote.short_name = "origin/x".to_string();
        remote.full_name = "refs/remotes/origin/x".to_string();
        assert_ne!(ref_comparison_name(&local), ref_comparison_name(&remote));

        // Which is also what is said of them when both are open.
        let told = |name: &str| told_apart_by(name).unwrap_or_default();
        assert_eq!(told(&ref_comparison_name(&local)), "branch");
        assert_eq!(told(&ref_comparison_name(&remote)), "remote branch");
        assert_eq!(told("v1 (ref refs/tags/v1)"), "tag");
        assert_eq!(told("feat/x (worktree wt-2)"), "worktree wt-2");
        let files = BrowseRef::new("0123456789abcdef", "main").review_target();
        let crate::git::DiffTarget::Range { name, .. } = files else {
            panic!("the files at a commit are a range: {files:?}");
        };
        assert_eq!(told(&name.unwrap()), "commit 01234567");
        for name in ["feat/x", "PR #7 (origin)", "feat/x (ref HEAD)"] {
            assert_eq!(told_apart_by(name), None, "{name}");
        }
    }
}
