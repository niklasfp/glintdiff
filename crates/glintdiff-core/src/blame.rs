//! Repo View's blame gutter: who last changed each line of the file in the pane, read live
//! from the object database.
//!
//! `gix`'s [`blame_file`](gix::Repository::blame_file) cannot be interrupted while it runs,
//! so a call is bounded before it starts: it blames the lines the reader is looking at plus a
//! margin ([`BlameRequest::range`]), it never walks history before a fixed window
//! ([`BLAME_SINCE_DAYS`]), it refuses a file over the load limit, and a frontend drops an
//! answer another one has overtaken by its sequence number. [`BlameRun`] computes on a thread
//! of its own, so the worker's queue of file loads never waits for a blame.
//!
//! The source pane shows the working tree, which `blame_file` cannot start from (it blames a
//! commit's blob). A file with uncommitted edits is therefore aligned against its `HEAD`
//! version with the same `gix-imara-diff` engine the diffs use: a line that is unchanged keeps
//! the commit that last wrote it, and a line that is new or edited is marked
//! [`BlameLine::uncommitted`]. No unchanged line moves to another author because lines above it
//! were inserted or removed.
//!
//! Every commit a line names is read through `.mailmap`, so both frontends show the same
//! names as everywhere else. The horizontal bounds are the ranges the pane needs, passed as
//! several `Options::ranges` when a deletion leaves a hole between them.

use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::thread;

use crate::error::{CoreError, Result};
use crate::git::{DiffTarget, GitRepository, RepoContext};
use crate::history::{author_of, short_id, split_subject};
use crate::worker::WorkerNotify;
use crate::{MAX_FILE_BYTES, MAX_LINE_DISPLAY_CHARS};

/// How many lines around the one the reader looks at a blame asks for: a viewport is a few
/// dozen lines, and a page either side covers one scroll before the range is widened.
pub const BLAME_MARGIN: u32 = 400;

/// The oldest history a blame walks. It is a last-resort bound for a file with decades of
/// commits; a line older than it is blamed to the oldest commit the walk kept.
pub const BLAME_SINCE_DAYS: i64 = 20 * 365;

/// How many lines a [`BlameRun`] answer carries at most: a request is clamped to this so a
/// frontend that asks for a whole file still gets an answer the pane can hold.
pub const MAX_BLAME_LINES: u32 = 20_000;

/// The age of a line's commit, for the gutter's heatmap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlameAge {
    /// Within the last day.
    Fresh,
    /// Within the last week.
    Recent,
    /// Within the last month.
    Month,
    /// Within the last year.
    Year,
    /// Older than a year.
    Older,
}

impl BlameAge {
    /// The bucket of a commit authored at `authored_at`, read at `now` (Unix seconds).
    pub fn of(authored_at: i64, now: i64) -> Self {
        const DAY: i64 = 24 * 60 * 60;
        let age = now.saturating_sub(authored_at).max(0);
        if age < DAY {
            Self::Fresh
        } else if age < 7 * DAY {
            Self::Recent
        } else if age < 30 * DAY {
            Self::Month
        } else if age < 365 * DAY {
            Self::Year
        } else {
            Self::Older
        }
    }

    /// The bucket of a line that is not committed yet.
    pub fn uncommitted() -> Self {
        Self::Fresh
    }

    pub const fn all() -> [BlameAge; 5] {
        [
            BlameAge::Fresh,
            BlameAge::Recent,
            BlameAge::Month,
            BlameAge::Year,
            BlameAge::Older,
        ]
    }
}

/// One commit a line of the file came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameCommit {
    /// The full id.
    pub oid: String,
    /// The first eight characters, as the commit surfaces elsewhere show it.
    pub short_oid: String,
    /// The author, canonicalized through `.mailmap`.
    pub author_name: String,
    pub author_email: String,
    /// When it was authored, Unix seconds.
    pub authored_at: i64,
    pub age: BlameAge,
    /// Its first line.
    pub subject: String,
    /// The commit's first parent, which "Blame parent commit" peels back to.
    pub parent: Option<String>,
    /// The line's file name where it differs from the blamed path: a rename's other name, on
    /// this commit's side (the line came from a file this commit renamed) or the parent's (the
    /// parent has the file under another name).
    pub path_at_commit: Option<String>,
    /// The parent has the file (`path_at_commit` or the current path), so there is a version
    /// to blame there.
    pub parent_has_file: bool,
}

/// One line of the file in the pane, blamed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameLine {
    /// The commit that last changed it; `None` when it is not committed yet.
    pub commit: Option<BlameCommit>,
    /// The line was added or edited in the working tree and belongs to no commit.
    pub uncommitted: bool,
}

impl BlameLine {
    /// The commit's short id, or "Not committed yet" for a line no commit has.
    pub fn short_id(&self) -> &str {
        match &self.commit {
            Some(commit) => &commit.short_oid,
            None => "Not committed yet",
        }
    }

    /// The author, or an empty string for a line that is not committed yet.
    pub fn author(&self) -> &str {
        self.commit
            .as_ref()
            .map(|commit| commit.author_name.as_str())
            .unwrap_or("")
    }

    /// The age bucket the gutter's heatmap bar draws.
    pub fn age(&self) -> BlameAge {
        match &self.commit {
            Some(commit) => commit.age,
            None => BlameAge::uncommitted(),
        }
    }
}

/// What a blame answers: the lines it covers and the commit of each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameFile {
    /// The path the pane shows.
    pub path: String,
    /// The path blamed at `rev`, when a rename makes the two differ.
    pub blame_path: String,
    /// The commit the file was blamed at, full id.
    pub rev: String,
    /// The commit's first eight characters.
    pub short_rev: String,
    /// The working tree was compared against `rev`, so uncommitted lines are marked.
    pub working_tree: bool,
    /// The first line `lines` covers, 1-based.
    pub first_line: u32,
    /// One entry per line from `first_line` on, in order.
    pub lines: Vec<BlameLine>,
    /// When the age buckets were computed (Unix seconds), so a frame reads no clock.
    pub now: i64,
    /// The file has more lines than the request asked for; nothing is wrong, the pane asks
    /// for more as the reader scrolls.
    pub partial: bool,
}

impl BlameFile {
    /// The blame of `line`, when this answer covers it.
    pub fn at(&self, line: u32) -> Option<&BlameLine> {
        let index = line.checked_sub(self.first_line)? as usize;
        self.lines.get(index)
    }

    /// The last line `lines` covers.
    pub fn last_line(&self) -> u32 {
        self.first_line
            .saturating_add(self.lines.len().saturating_sub(1) as u32)
    }

    /// Whether this answer covers `line`.
    pub fn covers(&self, line: u32) -> bool {
        line >= self.first_line && line <= self.last_line() && !self.lines.is_empty()
    }

    /// Whether `line` begins a run of lines from one commit: the first line shown, or a line
    /// whose commit differs from the one above it. A run is where the gutter writes the
    /// commit's id, author and age, and the lines below it only carry the age bar.
    pub fn starts_run(&self, line: u32) -> bool {
        let Some(current) = self.at(line) else {
            return false;
        };
        if line == self.first_line || line == 1 {
            return true;
        }
        match self.at(line - 1) {
            None => true,
            Some(above) => {
                above.uncommitted != current.uncommitted
                    || above.commit.as_ref().map(|commit| commit.oid.as_str())
                        != current.commit.as_ref().map(|commit| commit.oid.as_str())
            }
        }
    }

    /// Whether any line came from `commit`.
    pub fn has_commit(&self, oid: &str) -> bool {
        self.lines
            .iter()
            .any(|line| line.commit.as_ref().is_some_and(|c| c.oid == oid))
    }

    /// How a commit's age reads: "today", "3 days ago", "2 months ago", "4 years ago".
    pub fn age_text(&self, authored_at: i64) -> String {
        const DAY: i64 = 24 * 60 * 60;
        let seconds = self.now.saturating_sub(authored_at).max(0);
        let days = seconds / DAY;
        match days {
            0 => "today".to_string(),
            1 => "yesterday".to_string(),
            2..=30 => format!("{days} days ago"),
            _ => {
                let months = (days / 30).max(1);
                if months < 12 {
                    format!("{months} months ago")
                } else {
                    let years = months / 12;
                    if years == 1 {
                        "a year ago".to_string()
                    } else {
                        format!("{years} years ago")
                    }
                }
            }
        }
    }

    /// A commit's age in the fewest characters: "today", "1d", "3w", "4mo", "2y". The
    /// gutter's details have one column for it; the strip writes the age out.
    pub fn short_age_text(&self, authored_at: i64) -> String {
        const DAY: i64 = 24 * 60 * 60;
        let days = self.now.saturating_sub(authored_at).max(0) / DAY;
        match days {
            0 => "today".to_string(),
            1 => "1d".to_string(),
            2..=13 => format!("{days}d"),
            14..=59 => format!("{}w", days / 7),
            60..=729 => format!("{}mo", days / 30),
            _ => format!("{}y", days / 365),
        }
    }

    /// The line of the cursor's commit as both frontends show it in the strip: the short id,
    /// the author, the age and the subject, which the frontends link through the resolver.
    /// `None` for a line that is not committed yet, which the strip says in its own words.
    pub fn cursor_summary(&self, line: u32) -> Option<String> {
        let blamed = self.at(line)?;
        let commit = blamed.commit.as_ref()?;
        Some(format!(
            "{} · {} · {} · {}",
            commit.short_oid,
            commit.author_name,
            self.age_text(commit.authored_at),
            commit.subject
        ))
    }

    /// Where "Blame parent commit" goes from `line`: the first parent of the line's commit,
    /// at the path the file had there. `None` for a root commit, a line without a commit, or
    /// one whose parent is not known.
    pub fn parent_target(&self, line: u32) -> Option<BlameTarget> {
        let commit = self.at(line)?.commit.as_ref()?;
        let parent = commit.parent.clone()?;
        if !commit.parent_has_file {
            return None;
        }
        Some(BlameTarget {
            path: commit
                .path_at_commit
                .clone()
                .unwrap_or_else(|| self.blame_path.clone()),
            rev: parent,
            line,
        })
    }
}

/// A file and commit to blame, and the line the reader is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameRequest {
    /// The path the pane shows. A request for another commit blames the path the file had
    /// there, which [`BlameFile::parent_target`] gives.
    pub path: String,
    /// The commit to blame; `None` blames the review's head commit.
    pub rev: Option<String>,
    /// The lines to blame, 1-based and inclusive, in the file the pane shows.
    pub range: RangeInclusive<u32>,
}

impl BlameRequest {
    /// The lines around `line` a first request asks for.
    pub fn around(path: impl Into<String>, line: u32) -> Self {
        Self {
            path: path.into(),
            rev: None,
            range: viewport_range(line),
        }
    }

    /// A request for the file at another commit, starting at `line`.
    pub fn at_rev(path: impl Into<String>, rev: impl Into<String>, line: u32) -> Self {
        Self {
            rev: Some(rev.into()),
            ..Self::around(path, line)
        }
    }

    /// The same request for a wider range, which a reader who scrolled asks for.
    pub fn widened(&self, range: RangeInclusive<u32>) -> Self {
        Self {
            path: self.path.clone(),
            rev: self.rev.clone(),
            range,
        }
    }
}

/// The lines a reader at `line` is shown first: the line plus [`BLAME_MARGIN`] either side,
/// never more than [`MAX_BLAME_LINES`] and never starting before line 1. Both frontends ask
/// for this first and widen from there.
pub fn viewport_range(line: u32) -> RangeInclusive<u32> {
    let start = line.saturating_sub(BLAME_MARGIN).max(1);
    let end = line
        .saturating_add(BLAME_MARGIN)
        .min(start.saturating_add(MAX_BLAME_LINES).saturating_sub(1));
    start..=end
}

/// Where "Blame parent commit" takes the pane: a path, a commit and the line to keep.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameTarget {
    pub path: String,
    pub rev: String,
    pub line: u32,
}

/// Blames `request` and returns the lines it covers.
///
/// `now` is the clock the age buckets are computed against; a caller that draws reads it from
/// the answer, never from a clock of its own.
pub fn blame_file(
    git: &GitRepository,
    context: &RepoContext,
    target: &DiffTarget,
    request: &BlameRequest,
    now: i64,
) -> Result<BlameFile> {
    let repo = git.handle();
    let rev =
        match &request.rev {
            Some(rev) => rev.clone(),
            // Exactly the commit whose content the Source view reads (see `read_repo_file_capped`).
            None => match target {
                DiffTarget::SingleCommit { rev } => rev.clone(),
                _ => context.compared().1.map(str::to_string).ok_or_else(|| {
                    CoreError::Git("This repository has no commit to blame.".into())
                })?,
            },
        };
    let rev_oid = resolve_commit(&repo, &rev)?;
    let rev_id: gix::ObjectId = rev_oid
        .parse()
        .map_err(|_| CoreError::InvalidRef(rev_oid.clone()))?;
    let blame_path = request.path.clone();

    // The working tree is what the pane shows in the modes of the checked-out branch. A
    // commit asked for by hand (a parent) always shows that commit's own content.
    let working_tree = request.rev.is_none()
        && matches!(
            target,
            DiffTarget::BranchAndWorkingTree
                | DiffTarget::UncommittedOnly
                | DiffTarget::SinceLastReview
        );

    // The version blame starts from: the commit's blob.
    let head_text = match read_tree_blob(&repo, rev_id, &blame_path)? {
        Some(text) => text,
        None => {
            if working_tree {
                // A file that is not in the commit at all is entirely the reader's own work.
                let Some(disk) = read_worktree_text(git, &blame_path)? else {
                    return Err(CoreError::Git(format!(
                        "`{blame_path}` is not in this commit."
                    )));
                };
                let text = disk;
                let total = text.lines().count() as u32;
                let Some(requested) = line_range(request.range.clone(), total) else {
                    return Ok(empty_blame(request, &blame_path, &rev, now));
                };
                let lines = requested
                    .clone()
                    .into_iter()
                    .map(|_| BlameLine {
                        commit: None,
                        uncommitted: true,
                    })
                    .collect();
                return Ok(BlameFile {
                    path: request.path.clone(),
                    blame_path,
                    rev,
                    short_rev: short_id(&rev_oid),
                    working_tree: true,
                    first_line: (*requested.start()).min(total.max(1)),
                    lines,
                    now,
                    partial: *requested.end() < total,
                });
            }
            return Err(CoreError::Git(format!(
                "`{blame_path}` is not in this commit."
            )));
        }
    };

    let disk_text = if working_tree {
        read_worktree_text(git, &blame_path)?
    } else {
        None
    };

    if head_text.is_empty() && disk_text.is_none() {
        return Ok(empty_blame(request, &blame_path, &rev, now));
    }

    let shown_lines = disk_text
        .as_deref()
        .map(|text| text.lines().count() as u32)
        .unwrap_or_else(|| head_text.lines().count() as u32);
    let Some(requested) = line_range(request.range.clone(), shown_lines) else {
        return Ok(empty_blame(request, &blame_path, &rev, now));
    };

    // Uncommitted edits are aligned against the commit's version: every shown line either
    // comes from a line of the commit (and keeps its blame) or is the reader's own.
    let origin: Vec<Option<u32>> = match &disk_text {
        Some(disk) if *disk != head_text => {
            align_to_head(&blame_path, &head_text, disk, shown_lines)
        }
        _ => (1..=shown_lines).map(Some).collect(),
    };

    // The lines of the commit version the shown lines need. A deletion that leaves a hole
    // between them is passed as separate ranges, so the blame neither reads nor reports the
    // lines the pane does not show.
    let ranges = needed_head_ranges(&origin, &requested);
    let mut commit_by_line: HashMap<u32, BlameLine> = HashMap::new();
    if !ranges.is_empty() {
        let outcome = blame_commit_range(&repo, rev_id, &blame_path, &ranges, now)?;
        let mailmap = repo.open_mailmap();
        let mut cache = CommitCache::default();
        for entry in &outcome.entries {
            let start = entry.start_in_blamed_file;
            let end = start.saturating_add(entry.len.get());
            let Some(commit) = blamed_commit(
                &repo,
                git,
                context,
                &mailmap,
                &mut cache,
                entry,
                now,
                &blame_path,
            )?
            else {
                continue;
            };
            for line in start..end {
                commit_by_line.insert(
                    line + 1,
                    BlameLine {
                        commit: Some(commit.clone()),
                        uncommitted: false,
                    },
                );
            }
        }
    }

    let mut lines = Vec::with_capacity(requested.clone().count());
    for line in requested.clone() {
        let blamed = match origin.get(line.saturating_sub(1) as usize) {
            Some(Some(source)) => commit_by_line.get(source).cloned(),
            // The line is new or edited in the working tree.
            _ => None,
        }
        .unwrap_or(BlameLine {
            commit: None,
            uncommitted: true,
        });
        lines.push(blamed);
    }

    Ok(BlameFile {
        path: request.path.clone(),
        blame_path,
        rev,
        short_rev: short_id(&rev_oid),
        working_tree,
        first_line: *requested.start(),
        lines,
        now,
        partial: *requested.end() < shown_lines,
    })
}

/// The lines of `range` clamped to a file of `total` lines, 1-based; `None` when the range
/// begins past the file or the file is empty.
fn line_range(range: RangeInclusive<u32>, total: u32) -> Option<RangeInclusive<u32>> {
    if total == 0 || *range.start() > total {
        return None;
    }
    let start = (*range.start()).clamp(1, total);
    let end = (*range.end())
        .clamp(start, total)
        .min(start.saturating_add(MAX_BLAME_LINES.saturating_sub(1)));
    Some(start..=end)
}

fn empty_blame(request: &BlameRequest, path: &str, rev: &str, now: i64) -> BlameFile {
    BlameFile {
        path: request.path.clone(),
        blame_path: path.to_string(),
        rev: rev.to_string(),
        short_rev: short_id(rev),
        working_tree: false,
        first_line: 1,
        lines: Vec::new(),
        now,
        partial: false,
    }
}

fn too_large(path: &str) -> String {
    format!(
        "Blame is not available for `{path}`: it is larger than {} MiB.",
        MAX_FILE_BYTES / (1024 * 1024)
    )
}

/// The sentence for a path that is a symbolic link: the pane shows the link, which has no
/// lines to blame, and the read never follows it outside the repository.
fn symbolic_link(path: &str) -> String {
    format!("Blame is not available for `{path}`: it is a symbolic link.")
}

/// Resolves a revision to a commit id, or explains which one could not be read.
fn resolve_commit(repo: &gix::Repository, rev: &str) -> Result<String> {
    let spec = repo
        .rev_parse_single(rev)
        .map_err(|_| CoreError::InvalidRef(rev.to_string()))?;
    let commit = spec
        .object()
        .map_err(|_| CoreError::InvalidRef(rev.to_string()))?
        .peel_to_commit()
        .map_err(|_| CoreError::InvalidRef(rev.to_string()))?;
    Ok(commit.id.to_string())
}

/// The text of `path` at `commit`, refused when it is binary or over the load limit.
fn read_tree_blob(
    repo: &gix::Repository,
    commit: gix::ObjectId,
    path: &str,
) -> Result<Option<String>> {
    let commit = repo
        .find_commit(commit)
        .map_err(|e| CoreError::Git(format!("read commit: {e}")))?;
    let tree = commit
        .tree()
        .map_err(|e| CoreError::Git(format!("read tree: {e}")))?;
    let Some(entry) = tree
        .lookup_entry_by_path(path)
        .map_err(|e| CoreError::Git(format!("read `{path}`: {e}")))?
    else {
        return Ok(None);
    };
    if entry.mode().is_link() {
        return Err(CoreError::Git(symbolic_link(path)));
    }
    if !entry.mode().is_blob() {
        return Ok(None);
    }
    let mut blob = repo
        .find_blob(entry.object_id())
        .map_err(|e| CoreError::Git(format!("read `{path}`: {e}")))?;
    if blob.data.len() > MAX_FILE_BYTES {
        return Err(CoreError::Git(too_large(path)));
    }
    if blob.data.contains(&0) {
        return Err(CoreError::Git(format!(
            "Blame is not available for `{path}`: it is binary."
        )));
    }
    Ok(Some(
        String::from_utf8_lossy(&blob.take_data()).into_owned(),
    ))
}

/// The working-tree text of `path`: the bytes the Source view reads, never following a link
/// or reading a directory, and bounded by [`MAX_FILE_BYTES`] before the size is used. A link
/// is refused with its own sentence; `None` when there is no regular file there (the commit's
/// version is what the pane shows).
fn read_worktree_text(git: &GitRepository, path: &str) -> Result<Option<String>> {
    let abs = git.workdir().join(path);
    match std::fs::symlink_metadata(&abs) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(CoreError::Git(symbolic_link(path)));
        }
        Ok(meta) if meta.is_dir() => return Ok(None),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let Some((bytes, _, cut)) = crate::git::read_workdir_bounded(&abs, Some(MAX_FILE_BYTES))?
    else {
        return Ok(None);
    };
    if cut {
        return Err(CoreError::Git(too_large(path)));
    }
    if bytes.contains(&0) {
        return Err(CoreError::Git(format!(
            "Blame is not available for `{path}`: it is binary."
        )));
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// The ranges of the commit's version the shown lines come from, with a hole where a
/// deletion sits between them: `Options::ranges` takes several, and a viewport over a large
/// deletion must not make the blame read every line of the hole.
fn needed_head_ranges(
    origin: &[Option<u32>],
    requested: &RangeInclusive<u32>,
) -> Vec<RangeInclusive<u32>> {
    let mut ranges = Vec::new();
    let mut run: Option<(u32, u32)> = None;
    for line in requested.clone() {
        let Some(Some(source)) = origin.get(line.saturating_sub(1) as usize).copied() else {
            continue;
        };
        match run {
            Some((start, end)) if source == end.saturating_add(1) => run = Some((start, source)),
            Some((start, end)) => {
                ranges.push(start..=end);
                run = Some((source, source));
            }
            None => run = Some((source, source)),
        }
    }
    if let Some((start, end)) = run {
        ranges.push(start..=end);
    }
    ranges
}

/// Blames the ranges of the commit's version of the file the pane needs.
fn blame_commit_range(
    repo: &gix::Repository,
    commit: gix::ObjectId,
    path: &str,
    ranges: &[RangeInclusive<u32>],
    now: i64,
) -> Result<gix::blame::Outcome> {
    let options = gix::repository::blame_file::Options {
        rewrites: Some(gix::diff::Rewrites::default()),
        ranges: gix::blame::BlameRanges::from_one_based_inclusive_ranges(ranges.to_vec())
            .map_err(|e| CoreError::Git(format!("blame `{path}`: {e}")))?,
        since: Some(gix::date::Time {
            seconds: now.saturating_sub(BLAME_SINCE_DAYS * 24 * 60 * 60),
            offset: 0,
        }),
        ..Default::default()
    };
    repo.blame_file(path.into(), commit, options)
        .map_err(|e| CoreError::Git(format!("blame `{path}`: {e}")))
}

/// What a commit says about itself, read once for all its entries.
#[derive(Clone, Debug)]
struct CachedCommit {
    author_name: String,
    author_email: String,
    authored_at: i64,
    subject: String,
    parent: Option<gix::ObjectId>,
    /// The parent's name for the blamed path: the same path, or the name a rename gave it.
    parent_path: Option<String>,
    /// The parent has the file (as `parent_path` or `blame_path`), so there is a version to
    /// blame there.
    parent_has_file: bool,
}

/// One blame's reads: a commit is read once, and the parent lookups of the paths its entries
/// name are kept too.
#[derive(Default)]
struct CommitCache {
    commits: HashMap<gix::ObjectId, CachedCommit>,
    /// `(commit, path)`: the parent's name for `path`, and whether it has it.
    paths: HashMap<(gix::ObjectId, String), (Option<String>, bool)>,
}

/// The commit one blame entry names, with its author, subject and parent. The commit and its
/// parent lookups are cached, so an answer of many entries reads each commit once.
#[allow(clippy::too_many_arguments)]
fn blamed_commit(
    repo: &gix::Repository,
    git: &GitRepository,
    context: &RepoContext,
    mailmap: &gix::mailmap::Snapshot,
    cache: &mut CommitCache,
    entry: &gix::blame::BlameEntry,
    now: i64,
    blame_path: &str,
) -> Result<Option<BlameCommit>> {
    let oid = entry.commit_id;
    if let std::collections::hash_map::Entry::Vacant(slot) = cache.commits.entry(oid) {
        let Ok(commit) = repo.find_commit(oid) else {
            return Ok(None);
        };
        let message = commit.message_raw_sloppy().to_string();
        let (subject, _) = split_subject(&message);
        let (author_name, author_email, authored_at) = author_of(&commit, mailmap);
        let parent = commit.parent_ids().next().map(|id| id.detach());
        let (parent_path, parent_has_file) = match parent {
            None => (None, false),
            Some(id) => {
                if parent_has_blob(repo, id, blame_path) {
                    (None, true)
                } else {
                    match renamed_from(git, context, oid, id, blame_path) {
                        Some(old) => (Some(old), true),
                        None => (None, false),
                    }
                }
            }
        };
        slot.insert(CachedCommit {
            author_name,
            author_email,
            authored_at,
            subject,
            parent,
            parent_path,
            parent_has_file,
        });
    }
    let cached = cache.commits.get(&oid).expect("inserted above");
    // The path the line has in this commit, and whether the parent has the file there: a
    // line from before a rename names the old path, and a line the rename itself introduced
    // has the parent's old name found here. A file this commit created has no parent version.
    let (path_at_commit, parent_has_file) = match entry.source_file_name.as_ref() {
        Some(source) if source != blame_path.as_bytes() => {
            let old = source.to_string();
            let parent = cached.parent;
            let (found, has) = cache
                .paths
                .entry((oid, old.clone()))
                .or_insert_with(|| match parent {
                    Some(id) if parent_has_blob(repo, id, &old) => (Some(old.clone()), true),
                    Some(id) => match renamed_from(git, context, oid, id, &old) {
                        Some(parent_old) => (Some(parent_old), true),
                        None => (Some(old.clone()), false),
                    },
                    None => (Some(old.clone()), false),
                })
                .clone();
            (found, has)
        }
        _ => (cached.parent_path.clone(), cached.parent_has_file),
    };
    Ok(Some(BlameCommit {
        short_oid: short_id(&oid.to_string()),
        oid: oid.to_string(),
        author_name: cached.author_name.clone(),
        author_email: cached.author_email.clone(),
        authored_at: cached.authored_at,
        age: BlameAge::of(cached.authored_at, now),
        subject: cached.subject.clone(),
        parent: cached.parent.map(|id| id.to_string()),
        path_at_commit,
        parent_has_file,
    }))
}

/// Whether `commit` has a file (not a directory, not a submodule pointer) at `path`.
fn parent_has_blob(repo: &gix::Repository, commit: gix::ObjectId, path: &str) -> bool {
    repo.find_commit(commit)
        .ok()
        .and_then(|commit| commit.tree().ok())
        .and_then(|tree| tree.lookup_entry_by_path(path).ok().flatten())
        .is_some_and(|entry| entry.mode().is_blob())
}

/// The path `path` had in `parent`, when `commit` renamed it. Read from the commit's own
/// change rows, the one walk that knows a rename, and only asked for when the parent does not
/// have the current name.
fn renamed_from(
    git: &GitRepository,
    context: &RepoContext,
    commit: gix::ObjectId,
    parent: gix::ObjectId,
    path: &str,
) -> Option<String> {
    let mut ctx = context.clone();
    ctx.merge_base_oid = Some(parent.to_string());
    ctx.head_oid = Some(commit.to_string());
    // The part of the review that is shown says nothing about this commit.
    ctx.part = crate::review_scope::ResolvedPart::All;
    let rows = git
        .list_change_rows(&ctx, &DiffTarget::CommittedOnly, None)
        .ok()?;
    rows.into_iter()
        .find(|row| row.path == path && row.old_path.is_some())
        .and_then(|row| row.old_path)
}

/// Which line of the commit's version each line of the working-tree file comes from. `None`
/// marks a line that is new or edited there.
fn align_to_head(path: &str, head: &str, disk: &str, shown_lines: u32) -> Vec<Option<u32>> {
    let mut origin = vec![None; shown_lines as usize];
    let diff = crate::diff::compute_file_diff(
        path,
        None,
        head,
        disk,
        &crate::diff::DiffOptions {
            // Every line is in the one hunk, so each line of the working tree finds the line
            // of the commit it comes from, however far it sits from a change.
            expand_all_context: true,
            ..crate::diff::DiffOptions::default()
        },
    );
    for hunk in &diff.hunks {
        for line in &hunk.lines {
            match line.kind {
                crate::diff::DiffLineKind::Context => {
                    if let (Some(new_line), Some(old_line)) = (line.new_line, line.old_line)
                        && let Some(slot) = origin.get_mut(new_line.saturating_sub(1) as usize)
                    {
                        *slot = Some(old_line);
                    }
                }
                crate::diff::DiffLineKind::Added => {
                    // A replaced line is an added line: it belongs to no commit.
                }
                crate::diff::DiffLineKind::Deleted => {}
            }
        }
    }
    if diff.hunks.is_empty() {
        // The two versions read the same to the diff (line endings and a final newline are
        // not content): every line comes from the line with the same number.
        return (1..=shown_lines).map(Some).collect();
    }
    origin
}

/// One blame to read: everything the thread needs, so a request can outlive the call that
/// made it.
pub struct BlameJob {
    /// The sequence number the caller wants back with the answer.
    pub seq: u64,
    pub git: GitRepository,
    pub context: RepoContext,
    pub target: DiffTarget,
    pub request: BlameRequest,
    /// The clock the age buckets are read against.
    pub now: i64,
}

/// A blame's answer.
#[derive(Debug)]
pub struct BlameAnswer {
    /// The sequence number the request carried.
    pub seq: u64,
    pub result: Result<BlameFile>,
}

/// The one blame thread of a frontend.
///
/// A blame cannot be interrupted, but the thread can be kept: it takes the newest request
/// when it is free, so at most one blame runs and one waits, whatever the reader does while
/// the first is on its way. The frontend drops an answer whose sequence number is no longer
/// the newest. Dropping the run stops the thread after the blame it is in.
pub struct BlameRun {
    /// `None` once the run has been stopped: the thread ends after the job it is in.
    jobs: Option<Sender<BlameJob>>,
    answers: Receiver<BlameAnswer>,
    last_seq: Arc<AtomicU64>,
    /// The thread has ended; its failure is reported once and then `poll` is quiet.
    dead: AtomicBool,
    notify: Arc<OnceLock<WorkerNotify>>,
}

impl std::fmt::Debug for BlameRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlameRun").finish_non_exhaustive()
    }
}

impl BlameRun {
    /// Starts the thread. `notify`, when given, is called on it after every answer, so a
    /// caller that sleeps until something happens can take it.
    pub fn start(notify: Option<WorkerNotify>) -> Self {
        let (jobs, job_rx) = mpsc::channel::<BlameJob>();
        let (answer_tx, answers) = mpsc::channel::<BlameAnswer>();
        let slot = Arc::new(OnceLock::new());
        if let Some(notify) = notify {
            let _ = slot.set(notify);
        }
        let thread_notify = Arc::clone(&slot);
        let _ = thread::Builder::new()
            .name("glintdiff-blame".to_string())
            .spawn(move || {
                while let Ok(mut job) = job_rx.recv() {
                    // Latest wins: a reader who scrolled while the last blame ran has asked
                    // for lines this one does not answer.
                    while let Ok(newer) = job_rx.try_recv() {
                        job = newer;
                    }
                    let result =
                        blame_file(&job.git, &job.context, &job.target, &job.request, job.now);
                    if answer_tx
                        .send(BlameAnswer {
                            seq: job.seq,
                            result,
                        })
                        .is_err()
                    {
                        break;
                    }
                    if let Some(notify) = thread_notify.get() {
                        notify();
                    }
                }
            });
        Self {
            jobs: Some(jobs),
            answers,
            last_seq: Arc::new(AtomicU64::new(0)),
            dead: AtomicBool::new(false),
            notify: slot,
        }
    }

    /// Has `notify` called on the blame thread after every answer from now on.
    pub fn set_notify(&self, notify: WorkerNotify) {
        let _ = self.notify.set(notify);
    }

    /// Asks for `job`. A request sent while another runs waits its turn; only the newest
    /// waiting request is read.
    pub fn request(&self, job: BlameJob) {
        self.last_seq.store(job.seq, Ordering::SeqCst);
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(job);
        }
    }

    /// Stops the run: the thread ends after the job it is in, and `poll` reports once that it
    /// has gone. A caller that gets that failure drops the run and starts a new one.
    pub fn stop(&mut self) {
        self.jobs = None;
    }

    /// The next answer. `None` while none is there. A stopped thread is reported once, then
    /// nothing more is said, so a caller that polls every frame is not woken forever.
    pub fn poll(&self) -> Option<BlameAnswer> {
        match self.answers.try_recv() {
            Ok(answer) => Some(answer),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                if self.dead.swap(true, Ordering::SeqCst) {
                    None
                } else {
                    Some(BlameAnswer {
                        seq: self.last_seq.load(Ordering::SeqCst),
                        result: Err(CoreError::Git("The blame thread stopped.".into())),
                    })
                }
            }
        }
    }

    /// Waits for the next answer: for a headless render or a test that shows the result and
    /// not the wait.
    pub fn wait(&self) -> BlameAnswer {
        match self.answers.recv() {
            Ok(answer) => answer,
            Err(_) => {
                self.dead.store(true, Ordering::SeqCst);
                BlameAnswer {
                    seq: self.last_seq.load(Ordering::SeqCst),
                    result: Err(CoreError::Git("The blame thread stopped.".into())),
                }
            }
        }
    }
}

/// What the strip under the pane says about the cursor's line, at most
/// [`MAX_LINE_DISPLAY_CHARS`] so a long subject costs no more than a line of code.
pub fn strip_text(blame: &BlameFile, line: u32) -> Option<String> {
    let summary = blame.cursor_summary(line)?;
    Some(if summary.chars().count() > MAX_LINE_DISPLAY_CHARS {
        summary.chars().take(MAX_LINE_DISPLAY_CHARS).collect()
    } else {
        summary
    })
}

/// What both apps say when a blame cannot be shown for a file.
pub const BLAME_UNAVAILABLE: &str =
    "Blame is not available here: it needs a committed text file in Repo View's Source view.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn age_buckets_use_whole_days() {
        let now = 1_000_000_000;
        let day = 24 * 60 * 60;
        assert_eq!(BlameAge::of(now, now), BlameAge::Fresh);
        assert_eq!(BlameAge::of(now - 2 * day, now), BlameAge::Recent);
        assert_eq!(BlameAge::of(now - 10 * day, now), BlameAge::Month);
        assert_eq!(BlameAge::of(now - 100 * day, now), BlameAge::Year);
        assert_eq!(BlameAge::of(now - 500 * day, now), BlameAge::Older);
    }

    #[test]
    fn a_line_range_is_clamped_to_the_file_and_empty_past_its_end() {
        assert_eq!(line_range(1..=10, 4), Some(1..=4));
        assert_eq!(line_range(3..=5, 10), Some(3..=5));
        assert_eq!(line_range(11..=20, 10), None);
        assert_eq!(line_range(1..=10, 0), None);
    }

    #[test]
    fn a_deletion_splits_the_ranges_the_blame_reads() {
        let origin = [Some(1), Some(2), None, None, Some(5), Some(6)];
        assert_eq!(needed_head_ranges(&origin, &(1..=6)), vec![1..=2, 5..=6]);
        assert!(needed_head_ranges(&origin, &(3..=4)).is_empty());
        assert_eq!(needed_head_ranges(&origin, &(2..=2)), vec![2..=2]);
    }

    #[test]
    fn a_line_without_a_commit_says_not_committed_yet() {
        let line = BlameLine {
            commit: None,
            uncommitted: true,
        };
        assert_eq!(line.short_id(), "Not committed yet");
        assert_eq!(line.age(), BlameAge::uncommitted());
    }

    #[test]
    fn a_stopped_run_reports_its_failure_once_and_stays_quiet() {
        let mut run = BlameRun::start(None);
        run.stop();
        let first = run.wait();
        assert!(first.result.is_err());
        assert!(
            run.poll().is_none(),
            "a caller that polls every frame is not woken again"
        );
    }

    #[test]
    fn the_strip_names_the_commit_the_author_the_age_and_the_subject() {
        let commit = BlameCommit {
            oid: "0123456789abcdef".into(),
            short_oid: "01234567".into(),
            author_name: "Ada".into(),
            author_email: "ada@example.com".into(),
            authored_at: 1_000_000_000,
            age: BlameAge::Recent,
            subject: "Fix the thing".into(),
            parent: Some("fedcba98".into()),
            path_at_commit: None,
            parent_has_file: true,
        };
        let blame = BlameFile {
            path: "src/lib.rs".into(),
            blame_path: "src/lib.rs".into(),
            rev: "0123456789abcdef".into(),
            short_rev: "01234567".into(),
            working_tree: true,
            first_line: 1,
            lines: vec![BlameLine {
                commit: Some(commit),
                uncommitted: false,
            }],
            now: 1_000_000_000 + 2 * 24 * 60 * 60,
            partial: false,
        };
        assert_eq!(
            blame.cursor_summary(1).as_deref(),
            Some("01234567 · Ada · 2 days ago · Fix the thing")
        );
        assert_eq!(
            blame.parent_target(1).map(|target| target.rev),
            Some("fedcba98".to_string())
        );
        let day = 24 * 60 * 60;
        assert_eq!(blame.short_age_text(blame.now), "today");
        assert_eq!(blame.short_age_text(blame.now - 3 * day), "3d");
        assert_eq!(blame.short_age_text(blame.now - 30 * day), "4w");
        assert_eq!(blame.short_age_text(blame.now - 100 * day), "3mo");
        assert_eq!(blame.short_age_text(blame.now - 800 * day), "2y");
    }
}
