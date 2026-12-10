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
    })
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
                glance: None,
                issue_keys: Vec::new(),
            },
        };
        rows.push(row);
    }

    Ok(rows)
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

/// The path as it is on disk, canonical where that is possible: two rows of the same directory
/// compare equal however the symlinks above it are written.
fn absolute(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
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
}

impl AheadBehind {
    /// `↑2 ↓1`, `same`, or `↑999+`, for a pane that has little room.
    pub fn label_compact(self) -> String {
        if self.ahead == 0 && self.behind == 0 {
            return "same".to_string();
        }
        let mut parts = Vec::new();
        if self.ahead > 0 {
            parts.push(format!("↑{}", count_text(self.ahead, self.ahead_capped)));
        }
        if self.behind > 0 {
            parts.push(format!("↓{}", count_text(self.behind, self.behind_capped)));
        }
        parts.join(" ")
    }

    /// `2 ahead · 1 behind`, `up to date`, or `999+ behind` for a walk that hit the cap.
    pub fn label(self) -> String {
        if self.ahead == 0 && self.behind == 0 {
            return "up to date".to_string();
        }
        let mut parts = Vec::new();
        if self.ahead > 0 {
            parts.push(format!(
                "{} ahead",
                count_text(self.ahead, self.ahead_capped)
            ));
        }
        if self.behind > 0 {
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
}

impl RefEntry {
    /// The row's identity: its full ref name, which no two refs share.
    pub fn key(&self) -> &str {
        &self.full_name
    }

    /// The revision the row browses: the full ref name, which resolves to the commit a
    /// `SingleCommit` target reads.
    pub fn browse_rev(&self) -> &str {
        &self.full_name
    }

    /// The commit the row browses as, when it has one.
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
            head: self.browse_rev().to_string(),
            name: Some(ref_comparison_name(self)),
        })
    }
}

/// The name a branch or tag comparison goes by. It is a review of its own, named the way a
/// worktree comparison is ([`comparison_name`]), with `ref` in place of `worktree`, so it
/// never shares the session the branch's checked-out review uses.
pub fn ref_comparison_name(entry: &RefEntry) -> String {
    format!(
        "{} (ref {})",
        entry.short_name,
        entry.short_name.trim_start_matches("refs/")
    )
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
            }
        }
    }

    /// The number of branches that still wait for their count.
    pub fn pending_counts(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| row.is_branch() && row.tip_oid.is_some() && row.ahead.is_none())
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
            if full_name.starts_with("refs/glintdiff/") || full_name.ends_with("/HEAD") {
                continue;
            }
            if rows.len() + section.len() >= MAX_REF_ROWS {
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

    Ok(RefList { rows, truncated })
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
    })
}

/// The first non-empty line of a message, trimmed and capped.
fn first_line(message: &str) -> String {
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
/// [`AHEAD_BEHIND_CAP`]. The counts are exact below the cap: the walk stops at the merge
/// bases, so only the commits on one side are ever counted.
pub fn ahead_behind(
    git: &GitRepository,
    base: &str,
    tips: &[AheadBehindTip],
) -> crate::Result<Vec<(String, AheadBehind)>> {
    let mut repo = git.local_repo();
    repo.object_cache_size_if_unset(4 * 1024 * 1024);
    if tips.is_empty() {
        return Ok(Vec::new());
    }
    let base_id = git
        .resolve_commit(base)
        .and_then(|oid| oid.parse::<gix::ObjectId>().ok())
        .ok_or_else(|| crate::error::CoreError::InvalidRef(base.to_string()))?;

    let mut counts = Vec::with_capacity(tips.len());
    for tip in tips {
        let Some(tip_id) = tip.oid.parse::<gix::ObjectId>().ok() else {
            continue;
        };
        let count = if tip_id == base_id {
            AheadBehind::default()
        } else {
            let bases: Vec<gix::ObjectId> = repo
                .merge_bases_many(tip_id, &[base_id])
                .unwrap_or_default()
                .into_iter()
                .map(|id| id.detach())
                .collect();
            let (ahead, ahead_capped) = count_unique(&repo, tip_id, &bases, AHEAD_BEHIND_CAP);
            let (behind, behind_capped) = count_unique(&repo, base_id, &bases, AHEAD_BEHIND_CAP);
            AheadBehind {
                ahead,
                behind,
                ahead_capped,
                behind_capped,
            }
        };
        counts.push((tip.key.clone(), count));
    }
    Ok(counts)
}

/// Commits reachable from `start` and from none of `stops`, up to `cap`.
fn count_unique(
    repo: &gix::Repository,
    start: gix::ObjectId,
    stops: &[gix::ObjectId],
    cap: u32,
) -> (u32, bool) {
    let mut seen = std::collections::HashSet::new();
    let mut stack = vec![start];
    let mut count = 0u32;
    while let Some(id) = stack.pop() {
        if stops.contains(&id) {
            // A merge base and everything it reaches are on both sides.
            continue;
        }
        if !seen.insert(id) {
            continue;
        }
        count += 1;
        if count > cap {
            return (cap, true);
        }
        let Ok(commit) = repo.find_commit(id) else {
            continue;
        };
        for parent in commit.parent_ids() {
            stack.push(parent.detach());
        }
    }
    (count, false)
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

    /// Browses `entry`'s tip.
    pub fn of_entry(entry: &RefEntry) -> Option<Self> {
        entry.tip_oid.as_ref()?;
        Some(Self::new(entry.browse_rev(), entry.short_name.clone()))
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

    /// `Browsing <ref> · read-only`, the banner both frontends show.
    pub fn banner(&self) -> String {
        format!("Browsing {} · read-only", self.label)
    }
}

/// What the banner says after the ref: one step back to the working tree.
pub const BROWSE_RETURN_HINT: &str = "Esc returns to the working tree";

/// The one place that says a Repo View at a ref is not the checked-out working tree, so the
/// features that would write into it (Code Mode, the editor, comments) can refuse it.
pub fn is_read_only_browse(browse: Option<&BrowseRef>) -> bool {
    browse.is_some()
}

/// The refusal of `e` while browsing a ref: the file is not the one on disk.
pub const BROWSE_EDITOR_REFUSAL: &str = "Browsing another ref is read-only, so the editor opens files of the working tree only. Return to the working tree first.";

/// The refusal of any change to the review (a comment, a mark, a draft) while browsing a ref.
pub const BROWSE_WRITE_REFUSAL: &str =
    "Browsing another ref is read-only; return to the working tree to change the review.";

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
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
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
        };
        let ws = ReviewWorkspace::open(&repo_dir, None, target).unwrap();
        assert_eq!(
            ws.context.branch_name, "PROJ-9-old (worktree PROJ-8-old)",
            "the session keeps its own name"
        );
        assert_eq!(ws.context.branch(), "PROJ-9-old");
        let keys = ws.extract_branch_issue_keys(None);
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

    #[test]
    fn a_walk_stops_at_its_cap_and_says_so() {
        let (root, _other) = scratch_repo();
        let repo_dir = root.path().join("repo");
        for n in 1..=3 {
            std::fs::write(repo_dir.join("cap.txt"), format!("{n}\n")).unwrap();
            run_git(&repo_dir, &["add", "."]);
            run_git(&repo_dir, &["commit", "-m", &format!("cap {n}")]);
        }
        let git = GitRepository::discover(&repo_dir).unwrap();
        let repo = git.local_repo();
        let tip = repo.head_id().unwrap().detach();
        assert_eq!(count_unique(&repo, tip, &[], 2), (2, true));
        assert_eq!(count_unique(&repo, tip, &[], 10), (4, false));
        let count = AheadBehind {
            ahead: AHEAD_BEHIND_CAP,
            behind: 0,
            ahead_capped: true,
            behind_capped: false,
        };
        assert_eq!(count.label(), "999+ ahead");
    }

    #[test]
    fn a_browse_ref_reads_its_revision_and_says_it_is_read_only() {
        let entry = &sample_refs().rows[1];
        let browse = BrowseRef::of_entry(entry).unwrap();
        assert_eq!(browse.rev, "refs/heads/feat/repo-view");
        assert_eq!(browse.label, "feat/repo-view");
        assert_eq!(browse.banner(), "Browsing feat/repo-view · read-only");
        assert_eq!(
            browse.target(),
            crate::git::DiffTarget::SingleCommit {
                rev: "refs/heads/feat/repo-view".to_string()
            }
        );
        assert!(is_read_only_browse(Some(&browse)));
        assert!(!is_read_only_browse(None));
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
                name: Some("feat/repo-view (ref feat/repo-view)".to_string()),
            }
        );
        assert_eq!(
            ref_comparison_name(entry),
            "feat/repo-view (ref feat/repo-view)"
        );
    }
}
