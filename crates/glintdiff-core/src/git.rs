//! Pure-Rust Git repository discovery, base resolution, diff targets, rename detection,
//! and bounded lazy blob loading built exclusively on `gix`.
//!
//! Strictly read-only: never mutates user files, index, refs, or commits.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use gix::bstr::ByteSlice;
use gix::object::tree::diff::{Action, Change};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::MAX_FILE_BYTES;
use crate::classify::GitAttributes;
use crate::diff::compute_diff_stats;
use crate::error::{CoreError, Result};
use crate::preview::{self, MAX_IMAGE_PREVIEW_BYTES, PreviewKind};
use crate::pull_request::PullRequestKey;
use crate::range_marks::CleanMerge;
use crate::review_scope::{RangePart, ResolvedPart};
use crate::shown_file::ShownFile;

/// Maximum number of branch commits enumerated for single-commit selection.
const MAX_BRANCH_COMMITS: usize = 200;

/// Most commits looked at to tell the ones of a branch from its base's.
const MAX_BRANCH_COMMITS_SCAN: usize = 2_000;

/// The ref namespace GlintDiff owns. Fetching a pull request writes here and nowhere else, and
/// only refs here are ever deleted.
pub const OWNED_REF_NAMESPACE: &str = "refs/glintdiff/";

/// Maximum bytes read from a single file for rename similarity heuristics.
const MAX_RENAME_SIMILARITY_BYTES: usize = 256 * 1024;

/// Which diff target range is currently active.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum DiffTarget {
    /// `merge-base(base, HEAD) -> Working Tree` (falls back to `HEAD -> Working Tree` on base branch).
    #[default]
    BranchAndWorkingTree,
    /// `merge-base(base, HEAD) -> HEAD`.
    CommittedOnly,
    /// `HEAD -> Working Tree` (staged, unstaged, and non-ignored untracked).
    UncommittedOnly,
    /// `parent(rev) -> rev`.
    SingleCommit { rev: String },
    /// Per-file interdiff against the last-reviewed blob snapshot stored in SQLite.
    SinceLastReview,
    /// `merge-base(base, head) -> head` between two revisions, read from the object database
    /// only: never `HEAD`, the index or the working tree. A pull request review uses it with
    /// the refs fetched under `refs/glintdiff/pr/` (see [`crate::pull_request`]).
    Range {
        base: String,
        head: String,
        /// The name the review goes by, when it is not the head itself: a comparison with
        /// another worktree's branch has a session of its own, never the one the branch's
        /// checked-out review uses ([`crate::refs::comparison_target`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Which of its changes are shown. Every part belongs to the same review.
        #[serde(default, skip_serializing_if = "RangePart::is_all")]
        part: RangePart,
    },
}

impl DiffTarget {
    /// The head of a [`DiffTarget::Range`]; `None` for the modes of the checked-out branch.
    ///
    /// It identifies the review: every mode of the checked-out branch belongs to that branch's
    /// review, and each range is a review of its own, with its own session. Switching between
    /// targets with different keys is switching reviews.
    pub fn range_head(&self) -> Option<&str> {
        match self {
            Self::Range { head, .. } => Some(head),
            _ => None,
        }
    }

    /// The part of a range this shows, or that this mode of the checked-out branch stands for
    /// when a range is asked for in it (`--pr 7 --mode since-last-review`).
    pub fn range_part(&self) -> RangePart {
        match self {
            Self::Range { part, .. } => part.clone(),
            Self::SinceLastReview => RangePart::SinceReview,
            Self::SingleCommit { rev } => RangePart::Commit { rev: rev.clone() },
            _ => RangePart::All,
        }
    }

    /// The same range with another part of it shown; any other target as it is.
    pub fn with_part(&self, part: RangePart) -> Self {
        match self {
            Self::Range {
                base, head, name, ..
            } => Self::Range {
                base: base.clone(),
                head: head.clone(),
                name: name.clone(),
                part,
            },
            _ => self.clone(),
        }
    }

    /// Whether the reviewed files are the ones on disk. A range is read from the object
    /// database, so the working tree holds some other version of its files, if any.
    pub fn is_checked_out(&self) -> bool {
        self.range_head().is_none()
    }

    /// Whether the new side of the changes is the files on disk.
    pub fn includes_working_tree(&self) -> bool {
        matches!(
            self,
            Self::BranchAndWorkingTree | Self::UncommittedOnly | Self::SinceLastReview
        )
    }

    /// Whether `other` reviews the same thing: the same mode and, for a range, the same head
    /// under the same review name. Two detached worktrees can compare the same commit, so the
    /// head alone does not identify a comparison's review.
    pub fn same_review(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Range { head, name, .. },
                Self::Range {
                    head: other_head,
                    name: other_name,
                    ..
                },
            ) => head == other_head && name == other_name,
            _ => self.range_head() == other.range_head(),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::BranchAndWorkingTree => "Branch + Working Tree".to_string(),
            Self::CommittedOnly => "Committed Only".to_string(),
            Self::UncommittedOnly => "Uncommitted Only".to_string(),
            Self::SingleCommit { rev } => {
                // By characters: a rev comes from the command line and need not be ASCII.
                format!("Commit {}", rev.chars().take(8).collect::<String>())
            }
            Self::SinceLastReview => "Since Last Review Pass".to_string(),
            Self::Range {
                base, head, part, ..
            } => {
                let whole = match PullRequestKey::from_head_ref(head) {
                    Some(pr) => format!("Pull Request #{}", pr.number()),
                    None => format!("{base}...{head}"),
                };
                match part {
                    RangePart::All => whole,
                    RangePart::SinceReview => format!("{whole}, since your last review"),
                    RangePart::Commit { rev } => {
                        let rev: String = rev.chars().take(8).collect();
                        format!("{whole}, commit {rev}")
                    }
                }
            }
        }
    }

    /// Cycles through the primary diff modes (for quick keyboard switching).
    pub fn next_mode(&self, latest_commit: Option<&str>) -> Self {
        match self {
            Self::BranchAndWorkingTree => Self::CommittedOnly,
            Self::CommittedOnly => Self::UncommittedOnly,
            Self::UncommittedOnly => {
                if let Some(rev) = latest_commit {
                    Self::SingleCommit {
                        rev: rev.to_string(),
                    }
                } else {
                    Self::SinceLastReview
                }
            }
            Self::SingleCommit { .. } => Self::SinceLastReview,
            Self::SinceLastReview => Self::BranchAndWorkingTree,
            // A range is not one of the modes of the checked-out branch: it stays as it is.
            Self::Range { .. } => self.clone(),
        }
    }
}

/// Summary of a single commit on the current branch (`merge-base..HEAD`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitSummary {
    pub oid: String,
    pub short_oid: String,
    pub summary: String,
    /// The message after the subject line (trailers included), cut on a word boundary at
    /// [`MAX_COMMIT_BODY_BYTES`]. Empty when the commit has a subject only.
    #[serde(default)]
    pub body: String,
    pub author: String,
    pub timestamp: i64,
}

/// Most of a commit message body kept per commit: enough for trailers and issue references,
/// bounded so a branch of long messages stays small in memory.
pub const MAX_COMMIT_BODY_BYTES: usize = 4 * 1024;

/// Resolved repository and branch context.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoContext {
    pub workdir: PathBuf,
    pub git_dir: PathBuf,
    pub git_common_dir: PathBuf,
    /// The review's name and the key of its session: the checked-out branch, `PR #123 (origin)`
    /// for a pull request, or a comparison's name (`feat/x (worktree wt-2)`).
    pub branch_name: String,
    /// The branch the review compares, when that is not `branch_name`: the head of a
    /// [`DiffTarget::Range`] that names a branch (a worktree comparison), or `HEAD@abcdef12`
    /// for a detached one. `None` for the checked-out branch and for a pull request, whose
    /// branch comes with its pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_branch: Option<String>,
    pub head_oid: Option<String>,
    pub base_ref: String,
    pub base_oid: Option<String>,
    pub merge_base_oid: Option<String>,
    pub on_base_branch: bool,
    /// The commits the base does not have, newest first. How many there are is said by
    /// [`crate::overview::commits_text`], because the list can be cut.
    pub commits: Vec<CommitSummary>,
    /// There are more commits than `commits` holds, or it is not known that there are not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub commits_cut: bool,
    /// What the part of a [`DiffTarget::Range`] that was asked for came to. Always
    /// [`ResolvedPart::All`] for the checked-out branch.
    #[serde(default, skip_serializing_if = "is_whole")]
    pub part: ResolvedPart,
}

fn is_whole(part: &ResolvedPart) -> bool {
    *part == ResolvedPart::All
}

impl RepoContext {
    /// The name of the repository: the folder of its main working tree, which its linked
    /// worktrees share. Worked out from the path as it is written, so a frame can ask for it.
    pub fn repository_name(&self) -> String {
        let mut folders = Vec::new();
        for part in self.git_common_dir.components() {
            match part {
                // A linked worktree names the shared directory from its own:
                // `…/worktrees/x/../..`.
                Component::ParentDir => {
                    folders.pop();
                }
                Component::Normal(name) => folders.push(name),
                _ => {}
            }
        }
        if folders.last().is_some_and(|name| *name == ".git") {
            folders.pop();
        }
        let name = folders.last().map_or(".".into(), |n| n.to_string_lossy());
        name.trim_end_matches(".git").to_string()
    }

    /// The two commits whose difference a range (or the committed changes) shows, old and
    /// new, in the part of it that is shown.
    pub fn compared(&self) -> (Option<&str>, Option<&str>) {
        let (base, head) = (self.merge_base_oid.as_deref(), self.head_oid.as_deref());
        match &self.part {
            ResolvedPart::Since { head: reviewed, .. } => (Some(reviewed), head),
            ResolvedPart::Commit { oid, parent, .. } => (parent.as_deref(), Some(oid)),
            _ => (base, head),
        }
    }

    /// The branch being reviewed: the compared branch of a range, else the review's name,
    /// which for the checked-out branch is its branch. A pull request's branch comes from the
    /// pull request, never from here.
    pub fn branch(&self) -> &str {
        self.head_branch.as_deref().unwrap_or(&self.branch_name)
    }
}

/// Kind of change applied to a file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FileChangeKind {
    Added,
    #[default]
    Modified,
    Deleted,
    Renamed {
        from: String,
        similarity: u8,
    },
    Copied {
        from: String,
    },
    TypeChanged,
    /// The path is a submodule on both sides, or on one side with nothing on the other, and
    /// the commit it points at was added, removed or moved: [`FileChangeStat::submodule`]
    /// says which. Such a row has no blob on either side, so nothing reads one for it: no line
    /// stats, no diff hunks, no full-file view and no preview.
    Submodule,
}

impl FileChangeKind {
    pub fn badge(&self) -> &'static str {
        match self {
            Self::Added => "A",
            Self::Modified => "M",
            Self::Deleted => "D",
            Self::Renamed { .. } => "R",
            Self::Copied { .. } => "C",
            Self::TypeChanged => "T",
            Self::Submodule => "S",
        }
    }
}

/// What happened to a submodule pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmoduleAction {
    Added,
    Removed,
    Bumped,
}

/// A change of a submodule pointer: the commit of the submodule's own repository that the
/// path named before and after.
///
/// Only the two ids are known. The submodule's repository is never read, fetched or
/// initialised, so its commits and its diff are not shown.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmoduleChange {
    /// Full hex id of the commit the path pointed at before; `None` when it was not a
    /// submodule.
    pub old_commit: Option<String>,
    /// Full hex id of the commit the path points at now; `None` when it is no longer a
    /// submodule.
    pub new_commit: Option<String>,
}

impl SubmoduleChange {
    /// Characters of a commit id shown where the full id does not fit.
    pub const SHORT_ID_LEN: usize = 7;

    /// The start of a commit id, as Git abbreviates it.
    pub fn short_id(id: &str) -> &str {
        // An id is hex, so cutting by bytes cuts between characters.
        id.get(..Self::SHORT_ID_LEN).unwrap_or(id)
    }

    pub fn action(&self) -> SubmoduleAction {
        match (&self.old_commit, &self.new_commit) {
            (Some(_), Some(_)) => SubmoduleAction::Bumped,
            (Some(_), None) => SubmoduleAction::Removed,
            (None, _) => SubmoduleAction::Added,
        }
    }

    /// One sentence for the change, with short ids: `submodule bumped abc1234..def5678`.
    pub fn summary(&self) -> String {
        let short = |id: &Option<String>| Self::short_id(id.as_deref().unwrap_or("")).to_string();
        match self.action() {
            SubmoduleAction::Added => format!("submodule added at {}", short(&self.new_commit)),
            SubmoduleAction::Removed => {
                format!("submodule removed (was {})", short(&self.old_commit))
            }
            SubmoduleAction::Bumped => format!(
                "submodule bumped {}..{}",
                short(&self.old_commit),
                short(&self.new_commit)
            ),
        }
    }

    /// The short ids alone, for a navigator row with little room: `abc1234..def5678`,
    /// `+abc1234` for an added pointer and `-abc1234` for a removed one.
    pub fn compact(&self) -> String {
        let short = |id: &Option<String>| Self::short_id(id.as_deref().unwrap_or("")).to_string();
        match self.action() {
            SubmoduleAction::Added => format!("+{}", short(&self.new_commit)),
            SubmoduleAction::Removed => format!("-{}", short(&self.old_commit)),
            SubmoduleAction::Bumped => {
                format!("{}..{}", short(&self.old_commit), short(&self.new_commit))
            }
        }
    }

    /// [`Self::compact`] where even that does not fit: a moved pointer names only where it
    /// went, `..def5678`. The row's body has both ids in full.
    pub fn compact_short(&self) -> String {
        match (self.action(), &self.new_commit) {
            (SubmoduleAction::Bumped, Some(new)) => format!("..{}", Self::short_id(new)),
            _ => self.compact(),
        }
    }

    /// The body both frontends show for the pointer: label and value, with full commit ids.
    pub fn detail_rows(&self, path: &str) -> Vec<(&'static str, String)> {
        let side = |id: &Option<String>| id.clone().unwrap_or_else(|| "not a submodule".into());
        vec![
            ("Submodule", path.to_string()),
            ("Was", side(&self.old_commit)),
            ("Now", side(&self.new_commit)),
        ]
    }

    /// Why the body stops at the two ids, one sentence per line.
    pub const SCOPE_NOTE: [&'static str; 2] = [
        "Only the pointer is shown.",
        "The submodule's commits are in its own repository, which is not read.",
    ];
}

/// Up-front summary stats for one changed file (computed without building full display hunks).
///
/// A row is identified by its path: review state, comments and the selection of both frontends
/// are keyed on it, so the list never holds two rows for one path.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChangeStat {
    pub path: String,
    pub old_path: Option<String>,
    pub kind: FileChangeKind,
    pub additions: usize,
    pub deletions: usize,
    pub is_binary: bool,
    pub is_untracked: bool,
    pub old_oid: Option<String>,
    /// The blob on the new side, in a listing read from the object database (committed
    /// changes, one commit, a range). In a listing that includes the working tree it is
    /// always `None`: the new side is then the file on disk at `path`, as it is there. That
    /// difference is how a row says where its stats and its content come from.
    pub new_oid: Option<String>,
    pub old_size: u64,
    pub new_size: u64,
    pub truncated: bool,
    pub net_diff_hash: String,
    /// The submodule pointer change at this path, if there is one.
    ///
    /// On a [`FileChangeKind::Submodule`] row it is the whole change. On a file row it is the
    /// other half of a path that changed between a file and a submodule: the row is the
    /// file's deletion (the submodule was added in its place) or its addition (it took the
    /// place of the submodule), and both halves are shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submodule: Option<SubmoduleChange>,
    /// Whether the stats of the row are still to be computed: `additions`, `deletions`, the
    /// sizes, `is_binary`, `truncated` and `net_diff_hash`. Until then they hold nothing (zero,
    /// false, the empty string), with one exception: in a listing that includes the working
    /// tree `is_binary` already says whether the file on disk starts like a binary one, so the
    /// row is in its triage group from the start. The stats add the old side to that.
    ///
    /// A frontend that loads a list again may keep in a pending row the stats the same row
    /// had before, to show while they are computed again (`stats_fill::keep_known_stats`).
    /// The row is still pending: nothing is stored against it, and its stats are replaced
    /// when they arrive. Path, kind, rename source and blob ids are final from the
    /// start, so a row never appears, disappears or changes its pairing when its stats arrive.
    ///
    /// Only [`GitRepository::list_change_rows`] returns such rows, for a caller that shows the
    /// list before the stats are in. A [`FileChangeKind::Submodule`] row never is one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stats_pending: bool,
    /// The file's row in all changes, on a row of a part of a range. What is marked reviewed
    /// is the file's whole change ([`crate::range_marks`]), so its hash is the one stored
    /// ([`Self::review_hash`]). `None` where the row is of all changes already, and for a file
    /// that is no longer among them.
    #[serde(default, skip_serializing)]
    pub whole: Option<Box<FileChangeStat>>,
    /// The file's change up to where the part starts, on a row that has a [`Self::whole`].
    #[serde(skip)]
    pub before_part: BeforePart,
    /// The modes of the two sides in their trees, in a listing read from the object database;
    /// 0 where there is no file and in every other listing.
    #[serde(skip)]
    pub old_mode: u16,
    #[serde(skip)]
    pub new_mode: u16,
    /// Which of the merges [`crate::range_marks`] asked about for this row hold.
    #[serde(skip)]
    pub clean_merges: Vec<CleanMerge>,
}

/// What the review changed in a file up to the head a part of a range starts from: what the
/// part does not show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BeforePart {
    /// Not worked out: the part does not start at a head that was reviewed.
    #[default]
    Unknown,
    /// Nothing: the part shows all there is of the file.
    Unchanged,
    /// The file's row in all changes as they were at that head.
    Changed(Box<FileChangeStat>),
}

/// Version of what [`FileStats`] holds for a [`StatsKey`]. Raise it when the same key would
/// give another result: another line diff or hash input, another load cap, another rule for
/// what is binary. Stored stats of another version are not used.
pub const STATS_VERSION: i64 = 1;

/// The part of a row that is computed from the content of its two sides.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileStats {
    pub additions: usize,
    pub deletions: usize,
    pub is_binary: bool,
    pub truncated: bool,
    pub old_size: u64,
    pub new_size: u64,
    /// The hash of the file's own change. A row that also carries a submodule pointer change
    /// stores a hash over both halves in `net_diff_hash` ([`FileChangeStat::apply_stats`]).
    pub file_hash: String,
}

/// Everything the [`FileStats`] of a row depend on, so stats stored under a key are the stats
/// of any row with that key: the path (it is part of the hash), the content of both sides as
/// Git blob ids, and which hash rule applies. The load cap and the diff itself are constants
/// of the code; a change to them is a new [`STATS_VERSION`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StatsKey {
    pub path: String,
    /// Full hex id of the old content, empty when the row has no old side.
    pub old_oid: String,
    /// Full hex id of the new content, empty when the row has no new side. For a file on disk
    /// it is the id its bytes would have as a blob, whether or not such a blob exists.
    pub new_oid: String,
    /// A rename with identical content in a listing that includes the working tree, which
    /// hashes the content where every other row with these two ids hashes the line diff.
    pub exact_rename: bool,
}

/// The stats computed for one row, and the key they may be stored under. There is no key
/// when a side is a file on disk over the load cap, whose content was not read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputedStats {
    pub stats: FileStats,
    pub key: Option<StatsKey>,
}

impl FileChangeStat {
    /// Fills in the stats of a pending row. On a file row that carries a submodule pointer
    /// change as its other half, the hash covers both halves.
    pub fn apply_stats(&mut self, stats: FileStats) {
        self.additions = stats.additions;
        self.deletions = stats.deletions;
        self.is_binary = stats.is_binary;
        self.truncated = stats.truncated;
        self.old_size = stats.old_size;
        self.new_size = stats.new_size;
        self.net_diff_hash = match &self.submodule {
            Some(change) => submodule_hash(&self.path, change, Some(&stats.file_hash)),
            None => stats.file_hash,
        };
        self.stats_pending = false;
    }

    /// The hash a mark of the file is stored with: that of its whole change
    /// in the review ([`Self::whole`]).
    pub fn review_hash(&self) -> &str {
        self.whole
            .as_ref()
            .map_or(&self.net_diff_hash, |whole| &whole.net_diff_hash)
    }

    /// Whether the row has line counts to show: its stats, or, while they are being computed
    /// again for a list that was loaded anew, the ones the row had before (see
    /// `stats_fill::keep_known_stats`). A pending row without them shows a placeholder.
    pub fn has_counts(&self) -> bool {
        !self.stats_pending || !self.net_diff_hash.is_empty()
    }

    /// Whether the row is a submodule pointer and nothing else, so no blob exists for it.
    pub fn is_submodule(&self) -> bool {
        self.kind == FileChangeKind::Submodule
    }

    /// Whether the path is a submodule on the new side: a pointer row whose pointer was not
    /// removed, or the row of a file a submodule has replaced. There is then a submodule's
    /// directory at the path in the working tree, not a file.
    pub fn is_submodule_now(&self) -> bool {
        self.submodule
            .as_ref()
            .is_some_and(|change| change.new_commit.is_some())
    }

    /// One sentence for the submodule pointer change of the row, if it has one:
    /// `submodule bumped abc1234..def5678`. For a path that changed between a file and a
    /// submodule it names both halves: `file deleted, submodule added at abc1234`.
    pub fn submodule_summary(&self) -> Option<String> {
        let change = self.submodule.as_ref()?;
        if self.is_submodule() {
            return Some(change.summary());
        }
        let file = match change.action() {
            SubmoduleAction::Added => "file deleted",
            SubmoduleAction::Removed | SubmoduleAction::Bumped => "file added",
        };
        Some(format!("{file}, {}", change.summary()))
    }

    /// [`Self::submodule_summary`] as the first line of the row's body: `Submodule bumped
    /// abc1234..def5678`.
    pub fn submodule_headline(&self) -> Option<String> {
        let summary = self.submodule_summary()?;
        let mut chars = summary.chars();
        let first = chars.next()?;
        Some(first.to_uppercase().chain(chars).collect())
    }

    /// The lines both frontends show for the row's submodule pointer change, top to bottom:
    /// the headline, the path and the two commit ids in full, and on a row that is a pointer
    /// only, why nothing else is shown. Empty for a row without one.
    pub fn submodule_body(&self) -> Vec<SubmoduleBodyLine> {
        let (Some(change), Some(headline)) = (&self.submodule, self.submodule_headline()) else {
            return Vec::new();
        };
        let mut lines = vec![SubmoduleBodyLine::Headline(headline)];
        lines.extend(
            change
                .detail_rows(&self.path)
                .into_iter()
                .map(|(label, value)| SubmoduleBodyLine::Detail { label, value }),
        );
        if self.is_submodule() {
            lines.extend(SubmoduleChange::SCOPE_NOTE.map(SubmoduleBodyLine::Note));
        }
        lines
    }
}

/// One line of the body shown for a submodule pointer change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmoduleBodyLine {
    /// What happened, with short ids.
    Headline(String),
    /// A labelled value: the path, or a full commit id.
    Detail { label: &'static str, value: String },
    /// Why the body stops here.
    Note(&'static str),
}

/// Lazily loaded old/new file blobs for diff computation and AST analysis.
#[derive(Clone, Debug, Default)]
pub struct FileBlobs {
    pub old_bytes: Option<Vec<u8>>,
    pub new_bytes: Option<Vec<u8>>,
    pub old_text: String,
    pub new_text: String,
    pub is_binary: bool,
    pub truncated: bool,
    pub old_size: u64,
    pub new_size: u64,
}

impl FileBlobs {
    /// The blobs of two sides that were read before: each its bytes and size, where a side
    /// that has a size and no bytes was over its read cap.
    pub(crate) fn of_sides(old: (Option<Vec<u8>>, u64), new: (Option<Vec<u8>>, u64)) -> Self {
        let cut = |side: &(Option<Vec<u8>>, u64)| side.0.is_none() && side.1 > 0;
        let is_binary = [&old, &new]
            .into_iter()
            .any(|side| side.0.as_deref().is_some_and(is_binary_bytes));
        let truncated = cut(&old) || cut(&new);
        let text = |bytes: Option<&[u8]>| match bytes {
            Some(bytes) if !is_binary && !truncated => String::from_utf8_lossy(bytes).into_owned(),
            _ => String::new(),
        };
        Self {
            old_text: text(old.0.as_deref()),
            new_text: text(new.0.as_deref()),
            old_bytes: old.0,
            new_bytes: new.0,
            is_binary,
            truncated,
            old_size: old.1,
            new_size: new.1,
        }
    }

    /// The stats of `row` with these two sides as its content, computed the way the change
    /// list computes them ([`compute_row_stats`]), so a mark stored with them holds for exactly
    /// this content. The list never reads a side over the load cap, so neither does this,
    /// also when the reviewer asked for the file whole or it is a picture.
    pub(crate) fn stats_of(&self, row: &FileChangeStat) -> FileStats {
        let (old, old_cut) = side_within_load_cap(self.old_bytes.as_deref(), self.old_size);
        let (new, new_cut) = side_within_load_cap(self.new_bytes.as_deref(), self.new_size);
        let truncated = old_cut || new_cut;
        let is_binary = is_binary_bytes(old) || is_binary_bytes(new);
        let same_content = self.old_bytes.is_some() && self.old_bytes == self.new_bytes;
        let (additions, deletions, file_hash) =
            if is_exact_working_tree_rename(row, same_content) || is_binary || truncated {
                (0, 0, hash_raw_pair(&row.path, old, new))
            } else {
                compute_diff_stats(
                    &row.path,
                    &String::from_utf8_lossy(old),
                    &String::from_utf8_lossy(new),
                )
            };
        FileStats {
            additions,
            deletions,
            is_binary,
            truncated,
            old_size: self.old_size,
            new_size: self.new_size,
            file_hash,
        }
    }
}

/// The content of a side as the change list reads it, and whether it is over the load cap: a
/// side over it counts as empty.
fn side_within_load_cap(bytes: Option<&[u8]>, size: u64) -> (&[u8], bool) {
    match bytes {
        Some(bytes) if bytes.len() <= MAX_FILE_BYTES => (bytes, false),
        Some(_) => (&[], true),
        None => (&[], size > 0),
    }
}

/// Lazily loaded read-only blob for browsing any repository file (changed or unchanged).
#[derive(Clone, Debug)]
pub struct SourceFileBlob {
    pub path: String,
    pub bytes: Option<Vec<u8>>,
    pub text: String,
    pub is_binary: bool,
    pub truncated: bool,
    pub size: u64,
    /// Whether this is the file in the working tree, and not a version a commit has.
    pub from_disk: bool,
}

fn remote_url(repo: &gix::Repository, name: &str) -> Option<String> {
    let remote = repo.find_remote(name).ok()?;
    remote
        .url(gix::remote::Direction::Fetch)
        .map(|u| u.to_bstring().to_str_lossy().into_owned())
}

fn primary_remote_url(repo: &gix::Repository) -> Option<String> {
    remote_url(repo, "origin").or_else(|| {
        repo.remote_names()
            .iter()
            .find_map(|name| remote_url(repo, &name.to_str_lossy()))
    })
}

/// What a branch or tag given by its full name is shown as: `feat/x`, `origin/feat/x` or
/// `tag v1.4`, which says what it is because a branch can have the same name, and which no
/// branch is called. `None` for any other revision.
fn shown_ref_name(full: &str) -> Option<String> {
    let branch = ["refs/heads/", "refs/remotes/"]
        .iter()
        .find_map(|kind| full.strip_prefix(kind));
    match branch {
        Some(branch) => Some(branch.to_string()),
        None => Some(format!("tag {}", full.strip_prefix("refs/tags/")?)),
    }
}

/// The branch `HEAD` is on, or the name its review goes by when it is on none.
fn head_branch_name(repo: &gix::Repository, head_id: Option<gix::ObjectId>) -> String {
    match repo.head_name() {
        Ok(Some(full_name)) => full_name.shorten().to_str_lossy().into_owned(),
        _ => match head_id {
            Some(id) => format!("HEAD@{}", &id.to_string()[..8]),
            None => "unborn".to_string(),
        },
    }
}

/// Answers, in memory, whether the file system of `repo` has symbolic links, for a repository
/// `gix` does not trust because it belongs to another user. `gix` would find out by writing a
/// link into the working tree with every listing, since it does not take the repository's own
/// word there. The answer is a section of its own for the same reason: added to the `[core]` of
/// the repository it would not be taken either.
fn say_whether_links_work(repo: &mut gix::Repository) -> Result<()> {
    if repo.git_dir_trust() == gix::sec::Trust::Full {
        return Ok(());
    }
    let configured = repo.config_snapshot().boolean("core.symlinks");
    let answer = configured.unwrap_or(!cfg!(windows));
    let failed = |e: &dyn std::fmt::Display| CoreError::Git(format!("configure links: {e}"));
    let mut config = repo.config_snapshot_mut();
    config
        .append_config(
            [format!("core.symlinks={answer}")],
            gix::config::Source::Api,
        )
        .map_err(|e| failed(&e))?;
    config.commit().map_err(|e| failed(&e))?;
    Ok(())
}

/// Thread-safe handle to a discovered Git repository (`gix::ThreadSafeRepository`).
#[derive(Clone)]
pub struct GitRepository {
    repo: gix::ThreadSafeRepository,
    workdir: PathBuf,
    git_dir: PathBuf,
    git_common_dir: PathBuf,
}

impl GitRepository {
    /// Discovers the enclosing Git repository starting at `path`.
    pub fn discover(path: &Path) -> Result<Self> {
        let local = gix::discover(without_parent_parts(path)).map_err(|e| {
            CoreError::Git(format!(
                "failed to discover git repo at {}: {e}",
                path.display()
            ))
        })?;
        Self::of(local, path)
    }

    /// The repository `gix` opened for `path`.
    fn of(mut local: gix::Repository, path: &Path) -> Result<Self> {
        say_whether_links_work(&mut local)?;
        let workdir = local
            .workdir()
            .ok_or_else(|| CoreError::BareRepository(path.to_path_buf()))?
            .to_path_buf();
        let git_dir = local.git_dir().to_path_buf();
        let git_common_dir = local.common_dir().to_path_buf();
        let repo = local.into_sync();
        Ok(Self {
            repo,
            workdir,
            git_dir,
            git_common_dir,
        })
    }

    /// A handle to the repository for a read that needs `gix` itself, such as a revision
    /// walk. The handle is thread-local and starts with no pack cache of its own; a caller
    /// that reads many objects may set one on it.
    pub(crate) fn handle(&self) -> gix::Repository {
        self.repo.to_thread_local()
    }

    pub fn workdir(&self) -> &Path {
        &self.workdir
    }

    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    pub fn git_common_dir(&self) -> &Path {
        &self.git_common_dir
    }

    /// The repository opened on the calling thread, for read-only discovery of the refs and
    /// worktrees the shared modules need (`refs`, branches).
    pub(crate) fn local_repo(&self) -> gix::Repository {
        self.repo.to_thread_local()
    }

    /// Loads `.gitattributes` and `.git/info/attributes` for smart triage classification.
    pub fn load_gitattributes(&self) -> GitAttributes {
        GitAttributes::load(&self.workdir, &self.git_dir)
    }

    /// The `.gitattributes` rules for what `target` reviews: the working tree's file for the
    /// checked-out branch, and the file in the reviewed commit's tree for a range, whose files
    /// are not the ones on disk.
    pub fn load_gitattributes_for(&self, ctx: &RepoContext, target: &DiffTarget) -> GitAttributes {
        if target.is_checked_out() {
            return self.load_gitattributes();
        }
        let root = self
            .read_repo_file(ctx, target, ".gitattributes", false)
            .ok()
            .filter(|blob| blob.bytes.is_some() && !blob.is_binary && !blob.truncated)
            .map(|blob| blob.text);
        GitAttributes::with_root(root.as_deref(), &self.git_dir)
    }

    /// The fetch URL the remote `name` has now, of `"origin"` or else the first remote without
    /// a name. The handle keeps the configuration it was opened with, and a remote can be given
    /// another address while the app runs, so the configuration is read again. `None` when it
    /// cannot be read: an address that may be an old one is never handed out.
    pub(crate) fn current_remote_url(&self, name: Option<&str>) -> Option<String> {
        let mut repo = self.repo.to_thread_local();
        repo.reload().ok()?;
        match name {
            Some(name) => remote_url(&repo, name),
            None => primary_remote_url(&repo),
        }
    }

    /// Returns the URL of `"origin"`, or falls back to the first configured Git remote.
    pub fn primary_remote_url(&self) -> Option<String> {
        self.current_remote_url(None)
    }

    /// Every configured remote with a fetch URL as `(name, url)`, `origin` first and the rest
    /// by name.
    pub fn remotes(&self) -> Vec<(String, String)> {
        let repo = self.repo.to_thread_local();
        let mut remotes: Vec<(String, String)> = repo
            .remote_names()
            .into_iter()
            .filter_map(|name| {
                let remote = repo.find_remote(name.as_bstr()).ok()?;
                let url = remote.url(gix::remote::Direction::Fetch)?;
                Some((
                    name.to_str_lossy().into_owned(),
                    url.to_bstring().to_str_lossy().into_owned(),
                ))
            })
            .collect();
        remotes.sort_by(|a, b| (a.0 != "origin", &a.0).cmp(&(b.0 != "origin", &b.0)));
        remotes
    }

    /// The name a review of the checked-out branch goes by: the branch, or a name made from
    /// the commit when `HEAD` is detached. Reads `HEAD` only.
    pub fn head_branch_name(&self) -> String {
        let repo = self.repo.to_thread_local();
        let head_id = repo.head_id().ok().map(|id| id.detach());
        head_branch_name(&repo, head_id)
    }

    /// A string value from the repository's Git configuration, such as `core.sshCommand`.
    pub fn config_string(&self, key: &str) -> Option<String> {
        let repo = self.repo.to_thread_local();
        repo.config_snapshot()
            .string(key)
            .map(|value| value.to_str_lossy().into_owned())
    }

    /// The commit `rev` names, as a hex object ID, if it resolves to one.
    pub fn resolve_commit(&self, rev: &str) -> Option<String> {
        let repo = self.repo.to_thread_local();
        resolve_commit_oid(&repo, rev).ok().map(|id| id.to_string())
    }

    /// The commit `rev` of the range `ctx` is of: its full id, its first parent and its
    /// subject. `None` when there is no such commit, or it is not between the range's base and
    /// its head.
    pub fn commit_of_range(
        &self,
        ctx: &RepoContext,
        rev: &str,
    ) -> Option<(String, Option<String>, String)> {
        let repo = self.repo.to_thread_local();
        let id = resolve_commit_oid(&repo, rev).ok()?;
        let oid = id.to_string();
        let listed = ctx.commits.iter().find(|c| c.oid == oid);
        // The list of commits is cut. A commit past its end is still one of the range when
        // the head has it and the base has not.
        if listed.is_none() {
            if !ctx.commits_cut {
                return None;
            }
            let has = |tip: &str| {
                parse_opt_oid(Some(tip)).is_some_and(|tip| {
                    repo.merge_base(id, tip)
                        .is_ok_and(|base| base.is_some_and(|base| base.detach() == id))
                })
            };
            if !has(ctx.head_oid.as_deref()?) || ctx.merge_base_oid.as_deref().is_some_and(has) {
                return None;
            }
        }
        let commit = repo.find_commit(id).ok()?;
        let parent = commit.parent_ids().next().map(|id| id.to_string());
        let summary = match listed {
            Some(listed) => listed.summary.clone(),
            None => commit
                .message()
                .map(|m| m.summary().to_str_lossy().into_owned())
                .unwrap_or_default(),
        };
        Some((oid, parent, summary))
    }

    /// The repository's default base branch and its commit, from the base cascade the review
    /// uses without an explicit `--base`: `origin/HEAD`, then `main`, `master`, and their
    /// remote forms. `None` when nothing resolves (a repository without a commit).
    ///
    /// Read-only: it only resolves revisions. The Branches list counts ahead/behind against
    /// it, so no branch is compared with a hard-coded `main`.
    pub fn default_base(&self) -> Option<(String, String)> {
        let repo = self.repo.to_thread_local();
        let head = repo.head_id().ok().map(|id| id.detach());
        let (name, oid) = resolve_base_ref(&repo, None, None, None, head).ok()?;
        Some((name, oid?.to_string()))
    }

    /// The branch the local branch `name` follows, as `origin/main`, and its commit: the
    /// configured upstream, else the branch of the same name at `origin`. `None` when `name`
    /// is no local branch or follows nothing that is here. Read-only: nothing is fetched, so
    /// it is where the branch was at the last fetch.
    pub fn upstream_of(&self, name: &str) -> Option<(String, String)> {
        let repo = self.repo.to_thread_local();
        let local = repo
            .try_find_reference(&format!("refs/heads/{name}"))
            .ok()??;
        let configured = repo
            .branch_remote_tracking_ref_name(local.name(), gix::remote::Direction::Fetch)
            .and_then(std::result::Result::ok)
            .map(|name| name.as_bstr().to_str_lossy().into_owned());
        let of_same_name = format!("refs/remotes/origin/{name}");
        [configured, Some(of_same_name)]
            .into_iter()
            .flatten()
            .find_map(|full| {
                let mut reference = repo.try_find_reference(&full).ok()??;
                let oid = reference.peel_to_id().ok()?.to_string();
                let short = full.strip_prefix("refs/remotes/").unwrap_or(&full);
                Some((short.to_string(), oid))
            })
    }

    /// The full names of the refs under `prefix` (which ends in `/`).
    pub fn ref_names_under(&self, prefix: &str) -> Result<Vec<String>> {
        let repo = self.repo.to_thread_local();
        let platform = repo
            .references()
            .map_err(|e| CoreError::Git(format!("list refs: {e}")))?;
        let refs = platform
            .prefixed(prefix)
            .map_err(|e| CoreError::Git(format!("list refs under {prefix}: {e}")))?;
        Ok(refs
            .flatten()
            .map(|r| r.name().as_bstr().to_str_lossy().into_owned())
            .collect())
    }

    /// Deletes refs GlintDiff owns. Every name must be under `refs/glintdiff/`: this is the one
    /// place a ref is ever deleted, and it refuses anything else.
    pub fn delete_owned_refs(&self, names: &[String]) -> Result<()> {
        let repo = self.repo.to_thread_local();
        for name in names {
            if !name.starts_with(OWNED_REF_NAMESPACE) {
                return Err(CoreError::InvalidOperation(format!(
                    "refusing to delete '{name}': only refs under {OWNED_REF_NAMESPACE} are GlintDiff's to delete"
                )));
            }
            let Ok(Some(reference)) = repo.try_find_reference(name.as_str()) else {
                continue;
            };
            reference
                .delete()
                .map_err(|e| CoreError::Git(format!("delete ref {name}: {e}")))?;
        }
        Ok(())
    }

    /// Resolves the context of a [`DiffTarget::Range`]: `head` takes the place of `HEAD`, and
    /// nothing is read from the checked-out branch, the index or the working tree.
    ///
    /// The base is `cli_base` when given, else the range's own `base`, else the usual cascade
    /// with `base_name` (the branch the range's base was taken from) tried first. `name` is what
    /// the review is called and the key of its review session; `base_name` is also what the
    /// base is shown as when the range's own base is used.
    pub fn resolve_range_context(
        &self,
        cli_base: Option<&str>,
        base: &str,
        head: &str,
        name: &str,
        base_name: Option<&str>,
    ) -> Result<RepoContext> {
        let repo = self.repo.to_thread_local();
        let head_id = resolve_commit_oid(&repo, head)?;
        // The branch a comparison compares, when its head is one: the review's name may be a
        // name of its own. A detached head keeps the glance's `HEAD@abcdef12` label.
        let is_ref = |name: &str| repo.find_reference(name).is_ok();
        let head_branch = if is_ref(&format!("refs/heads/{head}")) {
            Some(head.to_string())
        } else if let Some(name) = shown_ref_name(head).filter(|_| is_ref(head)) {
            Some(name)
        } else if gix::ObjectId::from_hex(head.as_bytes()).is_ok() {
            Some(format!("HEAD@{}", &head[..8.min(head.len())]))
        } else {
            None
        };

        let (resolved_base, base_id) =
            resolve_base_ref(&repo, cli_base, Some(base), base_name, Some(head_id))?;
        let base_ref = match base_name {
            Some(shown) if resolved_base == base && cli_base.is_none() => shown.to_string(),
            _ => resolved_base,
        };

        let merge_base_id = match base_id {
            Some(b) if b == head_id => Some(head_id),
            Some(b) => repo
                .merge_base(b, head_id)
                .ok()
                .flatten()
                .map(|id| id.detach())
                .or(Some(b)),
            None => None,
        };
        let (commits, commits_cut) = if merge_base_id == Some(head_id) {
            (Vec::new(), false)
        } else {
            collect_branch_commits(&repo, Some(head_id), base_id)
        };

        Ok(RepoContext {
            workdir: self.workdir.clone(),
            git_dir: self.git_dir.clone(),
            git_common_dir: self.git_common_dir.clone(),
            branch_name: name.to_string(),
            head_branch,
            head_oid: Some(head_id.to_string()),
            base_ref,
            base_oid: base_id.map(|id| id.to_string()),
            merge_base_oid: merge_base_id.map(|id| id.to_string()),
            // A range is reviewed as a branch even when it has nothing ahead of its base.
            on_base_branch: false,
            commits,
            commits_cut,
            part: ResolvedPart::All,
        })
    }

    /// Resolves current branch, HEAD and the base ref through the documented cascade,
    /// merge-base, and branch commits.
    pub fn resolve_context(
        &self,
        cli_base: Option<&str>,
        saved_base: Option<&str>,
        pr_base: Option<&str>,
    ) -> Result<RepoContext> {
        let repo = self.repo.to_thread_local();

        let head_id = repo.head_id().ok().map(|id| id.detach());
        let branch_name = head_branch_name(&repo, head_id);

        let (base_ref, base_id) = resolve_base_ref(&repo, cli_base, saved_base, pr_base, head_id)?;

        let merge_base_id = match (base_id, head_id) {
            (Some(b), Some(h)) => {
                if b == h {
                    Some(h)
                } else {
                    repo.merge_base(b, h)
                        .ok()
                        .flatten()
                        .map(|id| id.detach())
                        .or(Some(b))
                }
            }
            (Some(b), None) => Some(b),
            _ => None,
        };

        let short_base = base_ref.strip_prefix("origin/").unwrap_or(&base_ref);
        let on_base_branch = branch_name == base_ref
            || branch_name == short_base
            || (merge_base_id.is_some() && merge_base_id == head_id);

        let (commits, commits_cut) = if merge_base_id == head_id {
            (Vec::new(), false)
        } else {
            collect_branch_commits(&repo, head_id, base_id)
        };

        Ok(RepoContext {
            workdir: self.workdir.clone(),
            git_dir: self.git_dir.clone(),
            git_common_dir: self.git_common_dir.clone(),
            branch_name,
            head_branch: None,
            head_oid: head_id.map(|id| id.to_string()),
            base_ref,
            base_oid: base_id.map(|id| id.to_string()),
            merge_base_oid: merge_base_id.map(|id| id.to_string()),
            on_base_branch,
            commits,
            commits_cut,
            part: ResolvedPart::All,
        })
    }

    /// Lists changed files with up-front additions/deletions/hash stats for `target`.
    ///
    /// For `DiffTarget::SinceLastReview`, pass `snapshots` mapping repo-relative paths to
    /// their last-reviewed bytes (loaded from `ReviewStore`).
    ///
    /// Every row is complete: this is [`Self::list_change_rows`] followed by
    /// [`Self::compute_stats`] for all of them.
    pub fn list_changes(
        &self,
        ctx: &RepoContext,
        target: &DiffTarget,
        snapshots: Option<&HashMap<String, Vec<u8>>>,
    ) -> Result<Vec<FileChangeStat>> {
        let mut rows = self.list_change_rows(ctx, target, snapshots)?;
        let pending: Vec<usize> = (0..rows.len()).filter(|&i| rows[i].stats_pending).collect();
        let computed = {
            let pending_rows: Vec<&FileChangeStat> = pending.iter().map(|&i| &rows[i]).collect();
            self.compute_stats(&pending_rows)
        };
        for (i, computed) in pending.into_iter().zip(computed) {
            rows[i].apply_stats(computed?.stats);
        }
        Ok(rows)
    }

    /// Computes the stats of `rows`, in their order. Each result is independent: a row that
    /// cannot be read fails alone.
    ///
    /// A row says itself where its two sides are (see [`FileChangeStat::new_oid`]), so this
    /// does not depend on which review the repository is opened for now.
    ///
    /// Runs on up to [`MAX_STATS_THREADS`] threads when there are enough rows; all of them
    /// have ended when this returns. Memory does not grow with the number of rows: each
    /// thread holds one row's two sides at a time, each at most the load cap, and its own
    /// object cache of at most `STATS_PACK_CACHE_BYTES`.
    pub fn compute_stats(&self, rows: &[&FileChangeStat]) -> Vec<Result<ComputedStats>> {
        parallel_map(&self.repo, rows, |repo, row| {
            compute_row_stats(repo, &self.workdir, row)
        })
    }

    /// The key the stats of each pending row are stored under, in the order of `rows`.
    ///
    /// Without `read_working_tree` nothing is read, and only rows that name both sides by
    /// blob id have a key: the rows of a listing read from the object database, and deleted
    /// files. With it, the file on disk of every other row is read and hashed as well (on
    /// several threads, like [`Self::compute_stats`]). A row has no key when it is not
    /// pending, when its file on disk is over the load cap, or when that file cannot be read.
    pub fn stats_keys(
        &self,
        rows: &[&FileChangeStat],
        read_working_tree: bool,
    ) -> Vec<Option<StatsKey>> {
        if !read_working_tree {
            return rows.iter().map(|row| listed_stats_key(row)).collect();
        }
        parallel_map(&self.repo, rows, |repo, row| {
            row_stats_key(repo, &self.workdir, row).ok().flatten()
        })
    }

    /// `HEAD` as it is now, and every path that differs between it and the working tree
    /// (staged, unstaged, and untracked files that are not ignored), listed the way
    /// [`DiffTarget::UncommittedOnly`] lists them: from the index, `status` and an `lstat` per
    /// path, without diffing a file. Read-only. For Code Mode's comparison of the working tree
    /// before and after a turn ([`crate::assistant::code_mode::WorkingTreeSnapshot`]).
    pub fn working_tree_status(&self) -> Result<(Option<String>, Vec<String>)> {
        let repo = self.repo.to_thread_local();
        let head_id = repo.head_id().ok().map(|id| id.detach());
        let rows = list_tree_to_workdir_changes(&self.repo, &repo, &self.workdir, head_id, false)?;
        let mut paths = Vec::with_capacity(rows.len());
        for row in rows {
            if let Some(old) = row.old_path.clone() {
                paths.push(old);
            }
            paths.push(row.path);
        }
        Ok((head_id.map(|id| id.to_string()), paths))
    }

    /// How many files differ between `HEAD` and the working tree, counted as
    /// [`DiffTarget::UncommittedOnly`] lists them: a renamed file is one. Read-only.
    pub fn uncommitted_files(&self) -> Result<usize> {
        let repo = self.repo.to_thread_local();
        let head_id = repo.head_id().ok().map(|id| id.detach());
        list_tree_to_workdir_changes(&self.repo, &repo, &self.workdir, head_id, false)
            .map(|rows| rows.len())
    }

    /// The paths whose entries differ between the trees of two commits, read from the object
    /// database only. A missing commit is the empty tree.
    pub fn paths_between_commits(
        &self,
        old: Option<&str>,
        new: Option<&str>,
    ) -> Result<Vec<String>> {
        let repo = self.repo.to_thread_local();
        let rows = list_tree_to_tree_changes(&repo, parse_opt_oid(old), parse_opt_oid(new))?;
        let mut paths = Vec::with_capacity(rows.len());
        for row in rows {
            if let Some(old) = row.old_path.clone() {
                paths.push(old);
            }
            paths.push(row.path);
        }
        Ok(paths)
    }

    /// The rows of a range as [`Self::list_change_rows`] lists them, and the files of the
    /// range that the part shown does not list. Read from the object database only.
    pub fn list_range_rows(&self, ctx: &RepoContext) -> Result<RangeRows> {
        let repo = self.repo.to_thread_local();
        let old_id = parse_opt_oid(ctx.merge_base_oid.as_deref());
        let new_id = parse_opt_oid(ctx.head_oid.as_deref());
        let whole = list_tree_to_tree_changes(&repo, old_id, new_id)?;
        if ctx.part.shows_all() {
            return Ok(RangeRows {
                shown: whole,
                outside: Vec::new(),
            });
        }
        list_part_changes(&repo, ctx, whole)
    }

    /// Lists the changed files of `target` as rows whose stats may still be pending
    /// ([`FileChangeStat::stats_pending`]). Which rows there are, their kind and their rename
    /// pairing are final; no file is diffed to produce them.
    ///
    /// For `DiffTarget::SinceLastReview`, pass `snapshots` mapping repo-relative paths to
    /// their last-reviewed bytes (loaded from `ReviewStore`). A row compared against its
    /// snapshot is complete when it is returned.
    pub fn list_change_rows(
        &self,
        ctx: &RepoContext,
        target: &DiffTarget,
        snapshots: Option<&HashMap<String, Vec<u8>>>,
    ) -> Result<Vec<FileChangeStat>> {
        let repo = self.repo.to_thread_local();
        match target {
            // A range resolves its two revisions into the context, so it is the committed
            // diff of a context whose head is not `HEAD`.
            DiffTarget::CommittedOnly | DiffTarget::Range { .. } => {
                let old_id = parse_opt_oid(ctx.merge_base_oid.as_deref());
                let new_id = parse_opt_oid(ctx.head_oid.as_deref());
                let whole = list_tree_to_tree_changes(&repo, old_id, new_id)?;
                if ctx.part.shows_all() {
                    return Ok(whole);
                }
                Ok(list_part_changes(&repo, ctx, whole)?.shown)
            }
            DiffTarget::SingleCommit { rev } => {
                let new_id = resolve_commit_oid(&repo, rev)?;
                let commit = repo
                    .find_commit(new_id)
                    .map_err(|e| CoreError::Git(format!("find commit {rev}: {e}")))?;
                let parent_id = commit.parent_ids().next().map(|id| id.detach());
                list_tree_to_tree_changes(&repo, parent_id, Some(new_id))
            }
            DiffTarget::UncommittedOnly => {
                let base_id = parse_opt_oid(ctx.head_oid.as_deref());
                list_tree_to_workdir_changes(&self.repo, &repo, &self.workdir, base_id, false)
            }
            DiffTarget::BranchAndWorkingTree => {
                let base_id = if ctx.on_base_branch {
                    parse_opt_oid(ctx.head_oid.as_deref())
                } else {
                    parse_opt_oid(ctx.merge_base_oid.as_deref())
                        .or_else(|| parse_opt_oid(ctx.head_oid.as_deref()))
                };
                let head_id = parse_opt_oid(ctx.head_oid.as_deref());
                let include_branch_commits = !ctx.on_base_branch && base_id != head_id;
                list_tree_to_workdir_changes(
                    &self.repo,
                    &repo,
                    &self.workdir,
                    base_id,
                    include_branch_commits,
                )
            }
            DiffTarget::SinceLastReview => {
                let base_id = if ctx.on_base_branch {
                    parse_opt_oid(ctx.head_oid.as_deref())
                } else {
                    parse_opt_oid(ctx.merge_base_oid.as_deref())
                        .or_else(|| parse_opt_oid(ctx.head_oid.as_deref()))
                };
                let head_id = parse_opt_oid(ctx.head_oid.as_deref());
                let include_branch_commits = !ctx.on_base_branch && base_id != head_id;
                let current_changes = list_tree_to_workdir_changes(
                    &self.repo,
                    &repo,
                    &self.workdir,
                    base_id,
                    include_branch_commits,
                )?;
                let snaps = snapshots;
                let mut out = Vec::new();
                for change in current_changes {
                    let Some(snap_bytes) = snaps.and_then(|m| m.get(&change.path)) else {
                        // Never reviewed before — include full change as-is.
                        out.push(change);
                        continue;
                    };
                    if let Some(row) = row_since_review_at_submodule_path(&change, snap_bytes) {
                        out.extend(row);
                        continue;
                    }
                    let new_disk =
                        read_workdir_bounded(&self.workdir.join(&change.path), TEXT_READ_CAP);
                    match new_disk {
                        Ok(Some((new_bytes, new_size, truncated))) => {
                            if !truncated && new_bytes == *snap_bytes {
                                // No changes since last review pass!
                                continue;
                            }
                            let is_bin = is_binary_bytes(snap_bytes) || is_binary_bytes(&new_bytes);
                            let (add, del, hash) = if is_bin || truncated {
                                (0, 0, hash_raw_pair(&change.path, snap_bytes, &new_bytes))
                            } else {
                                let old_s = String::from_utf8_lossy(snap_bytes);
                                let new_s = String::from_utf8_lossy(&new_bytes);
                                compute_diff_stats(&change.path, &old_s, &new_s)
                            };
                            out.push(FileChangeStat {
                                path: change.path,
                                old_path: None,
                                kind: FileChangeKind::Modified,
                                additions: add,
                                deletions: del,
                                is_binary: is_bin,
                                is_untracked: change.is_untracked,
                                old_oid: None,
                                new_oid: None,
                                old_size: snap_bytes.len() as u64,
                                new_size,
                                truncated,
                                net_diff_hash: hash,
                                submodule: None,
                                stats_pending: false,
                                whole: None,
                                before_part: Default::default(),
                                old_mode: 0,
                                new_mode: 0,
                                clean_merges: Vec::new(),
                            });
                        }
                        Ok(None) => {
                            let is_bin = is_binary_bytes(snap_bytes);
                            let (add, del, hash) = if is_bin {
                                (0, 0, hash_raw_pair(&change.path, snap_bytes, &[]))
                            } else {
                                let old_s = String::from_utf8_lossy(snap_bytes);
                                compute_diff_stats(&change.path, &old_s, "")
                            };
                            out.push(FileChangeStat {
                                path: change.path,
                                old_path: None,
                                kind: FileChangeKind::Deleted,
                                additions: add,
                                deletions: del,
                                is_binary: is_bin,
                                is_untracked: false,
                                old_oid: None,
                                new_oid: None,
                                old_size: snap_bytes.len() as u64,
                                new_size: 0,
                                truncated: false,
                                net_diff_hash: hash,
                                submodule: None,
                                stats_pending: false,
                                whole: None,
                                before_part: Default::default(),
                                old_mode: 0,
                                new_mode: 0,
                                clean_merges: Vec::new(),
                            });
                        }
                        Err(_) => {}
                    }
                }
                Ok(out)
            }
        }
    }

    /// Whether `merge` holds: a three-way merge of these blobs has no conflict and gives the
    /// version there is now. No for a binary file, one over the load cap and one that is not
    /// in the repository any more.
    pub(crate) fn is_clean_merge(&self, merge: &CleanMerge) -> bool {
        let repo = self.repo.to_thread_local();
        let read = |id: &str| {
            let id = parse_opt_oid(Some(id))?;
            let (bytes, _, _) = read_blob_bounded(&repo, id, TEXT_READ_CAP).ok()?;
            bytes.filter(|bytes| !is_binary_bytes(bytes))
        };
        let (Some(base), Some(reviewed), Some(base_now), Some(now)) = (
            read(&merge.base),
            read(&merge.reviewed),
            read(&merge.base_now),
            read(&merge.now),
        ) else {
            return false;
        };
        let mut merged = Vec::new();
        let resolution = gix::merge::blob::builtin_driver::text(
            &mut merged,
            &mut gix::diff::blob::InternedInput::new(&[][..], &[][..]),
            Default::default(),
            &reviewed,
            &base,
            &base_now,
            Default::default(),
        );
        resolution == gix::merge::blob::Resolution::Complete && merged == now
    }

    /// The Git blob id the bytes would have.
    pub(crate) fn blob_id(&self, bytes: &[u8]) -> Result<String> {
        blob_id_of(&self.repo.to_thread_local(), bytes).map(|id| id.to_string())
    }

    /// Lazily loads the old and new blobs for a single focused file, honoring the 2 MiB
    /// truncation cap unless `allow_large == true`. A file the preview shows as a picture is
    /// read up to `MAX_IMAGE_PREVIEW_BYTES` instead (see [`display_read_cap`]). A side over its
    /// cap has no bytes; text read whole past the load limit is still `truncated` and has no
    /// `old_text` / `new_text`.
    pub fn load_file_blobs(
        &self,
        ctx: &RepoContext,
        target: &DiffTarget,
        stat: &FileChangeStat,
        allow_large: bool,
        snapshot_override: Option<&[u8]>,
    ) -> Result<FileBlobs> {
        if stat.is_submodule() {
            // Neither side is a blob. In "Since Last Review" the snapshot of such a row is
            // the commit id it was reviewed at, not file content.
            return Ok(FileBlobs::default());
        }
        let repo = self.repo.to_thread_local();
        let old_path = stat.old_path.as_deref().unwrap_or(&stat.path);
        let old_cap = display_read_cap(old_path, allow_large);
        let new_cap = display_read_cap(&stat.path, allow_large);
        // Where the new side is read from disk, which a side too large to read is sniffed at.
        let mut new_disk = None;

        let (old_bytes, old_size, old_trunc) = match target {
            DiffTarget::SinceLastReview if snapshot_override.is_some() => {
                let s = snapshot_override.unwrap();
                (Some(s.to_vec()), s.len() as u64, false)
            }
            _ => {
                if let Some(oid_str) = stat.old_oid.as_deref() {
                    let oid = gix::ObjectId::from_hex(oid_str.as_bytes())
                        .map_err(|e| CoreError::Git(format!("bad old oid {oid_str}: {e}")))?;
                    read_blob_bounded(&repo, oid, old_cap)?
                } else {
                    let old_commit = match target {
                        DiffTarget::CommittedOnly | DiffTarget::Range { .. } => {
                            parse_opt_oid(ctx.compared().0)
                        }
                        DiffTarget::UncommittedOnly => parse_opt_oid(ctx.head_oid.as_deref()),
                        DiffTarget::SingleCommit { rev } => {
                            let cid = resolve_commit_oid(&repo, rev)?;
                            repo.find_commit(cid)
                                .ok()
                                .and_then(|c| c.parent_ids().next().map(|id| id.detach()))
                        }
                        DiffTarget::BranchAndWorkingTree | DiffTarget::SinceLastReview => {
                            if ctx.on_base_branch {
                                parse_opt_oid(ctx.head_oid.as_deref())
                            } else {
                                parse_opt_oid(ctx.merge_base_oid.as_deref())
                                    .or_else(|| parse_opt_oid(ctx.head_oid.as_deref()))
                            }
                        }
                    };
                    read_tree_path_bounded(&repo, old_commit, old_path, old_cap)?
                }
            }
        };

        let (new_bytes, new_size, new_trunc) = match target {
            DiffTarget::CommittedOnly | DiffTarget::Range { .. } => {
                if let Some(oid_str) = stat.new_oid.as_deref() {
                    let oid = gix::ObjectId::from_hex(oid_str.as_bytes())
                        .map_err(|e| CoreError::Git(format!("bad new oid {oid_str}: {e}")))?;
                    read_blob_bounded(&repo, oid, new_cap)?
                } else {
                    let head_id = parse_opt_oid(ctx.compared().1);
                    read_tree_path_bounded(&repo, head_id, &stat.path, new_cap)?
                }
            }
            DiffTarget::SingleCommit { rev } => {
                if let Some(oid_str) = stat.new_oid.as_deref() {
                    let oid = gix::ObjectId::from_hex(oid_str.as_bytes())
                        .map_err(|e| CoreError::Git(format!("bad new oid {oid_str}: {e}")))?;
                    read_blob_bounded(&repo, oid, new_cap)?
                } else {
                    let cid = resolve_commit_oid(&repo, rev)?;
                    read_tree_path_bounded(&repo, Some(cid), &stat.path, new_cap)?
                }
            }
            DiffTarget::BranchAndWorkingTree
            | DiffTarget::UncommittedOnly
            | DiffTarget::SinceLastReview => {
                let full_path = self.workdir.join(&stat.path);
                let read = read_workdir_bounded(&full_path, new_cap)?;
                new_disk = Some(full_path);
                match read {
                    // A file over its cap has a size and no bytes, like a blob over it.
                    Some((bytes, sz, tr)) => ((!tr).then_some(bytes), sz, tr),
                    None => (None, 0, false),
                }
            }
        };

        let is_binary = old_bytes.as_deref().is_some_and(is_binary_bytes)
            || new_bytes.as_deref().is_some_and(is_binary_bytes)
            || (old_trunc && unread_side_is_binary(old_path, None))
            || (new_trunc && unread_side_is_binary(&stat.path, new_disk.as_deref()));
        let truncated = old_trunc
            || new_trunc
            || (!is_binary
                && (text_over_limit(old_bytes.as_deref(), allow_large)
                    || text_over_limit(new_bytes.as_deref(), allow_large)));

        let old_text = if is_binary || truncated {
            String::new()
        } else {
            old_bytes
                .as_deref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default()
        };
        let new_text = if is_binary || truncated {
            String::new()
        } else {
            new_bytes
                .as_deref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default()
        };

        Ok(FileBlobs {
            old_bytes,
            new_bytes,
            old_text,
            new_text,
            is_binary,
            truncated,
            old_size,
            new_size,
        })
    }

    /// Lists all files present in the snapshot corresponding to `(target, side)` without reading
    /// blob contents. Uses the commit tree (`gix`) plus working-tree change overlay so `.gitignore`
    /// is respected and unchanged files carry their exact Git blob OID for caching.
    pub fn list_snapshot_files(
        &self,
        ctx: &RepoContext,
        target: &DiffTarget,
        side: crate::store::DiffSide,
        changed: &[FileChangeStat],
    ) -> Result<Vec<RepoFileEntry>> {
        let repo = self.repo.to_thread_local();
        let (base_commit, overlay_workdir) = snapshot_commit_for_side(&repo, ctx, target, side)?;
        let tree = commit_tree_or_empty(&repo, base_commit)?;

        let mut map: BTreeMap<String, RepoFileEntry> = BTreeMap::new();
        collect_tree_files(&tree, "", &mut map, 50_000)?;

        if overlay_workdir {
            for st in changed {
                match st.kind {
                    FileChangeKind::Deleted => {
                        map.remove(&st.path);
                    }
                    FileChangeKind::Renamed { .. } => {
                        if let Some(old) = &st.old_path {
                            map.remove(old);
                        }
                        map.insert(
                            st.path.clone(),
                            RepoFileEntry {
                                path: st.path.clone(),
                                blob_oid: None,
                                is_workdir: true,
                            },
                        );
                    }
                    FileChangeKind::Added
                    | FileChangeKind::Modified
                    | FileChangeKind::Copied { .. }
                    | FileChangeKind::TypeChanged => {
                        map.insert(
                            st.path.clone(),
                            RepoFileEntry {
                                path: st.path.clone(),
                                blob_oid: None,
                                is_workdir: true,
                            },
                        );
                    }
                    // A pointer is not a file: the tree walk listed none for it.
                    FileChangeKind::Submodule => {}
                }
            }
        }

        Ok(map.into_values().collect())
    }

    /// Reads a single file from the snapshot corresponding to `(target, side)`, strictly bounded
    /// by `MAX_FILE_BYTES` unless `allow_large == true`. Returns `(cache_key, bytes, truncated)`.
    pub fn read_snapshot_file(
        &self,
        ctx: &RepoContext,
        target: &DiffTarget,
        path: &str,
        side: crate::store::DiffSide,
        allow_large: bool,
    ) -> Result<Option<(String, Vec<u8>, bool)>> {
        let repo = self.repo.to_thread_local();
        let (commit_id, use_workdir) = snapshot_commit_for_side(&repo, ctx, target, side)?;

        if use_workdir {
            let full = self.workdir.join(path);
            let Some((bytes, size, trunc)) =
                read_workdir_bounded(&full, text_read_cap(allow_large))?
            else {
                return Ok(None);
            };
            let key = workdir_cache_key(&full, path, size);
            return Ok(Some((key, bytes, trunc)));
        }

        let tree = commit_tree_or_empty(&repo, commit_id)?;
        let (oid_opt, bytes_opt, _sz, trunc) =
            read_tree_entry_bounded(&repo, &tree, path, text_read_cap(allow_large))?;
        let Some(oid) = oid_opt else {
            return Ok(None);
        };
        let key = format!("oid:{oid}");
        Ok(Some((key, bytes_opt.unwrap_or_default(), trunc)))
    }
}

/// One repository file entry in a snapshot, carrying its Git blob OID when unmodified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoFileEntry {
    pub path: String,
    pub blob_oid: Option<String>,
    pub is_workdir: bool,
}

/// The most repository files a listing hands to a frontend. A larger repository lists the
/// first paths in sorted order and says that the list is incomplete; nothing is read for the
/// files past the cap.
pub const MAX_REPO_FILES: usize = 20_000;

/// What [`GitRepository::list_repo_files_bounded`] found: the paths, and whether the cap cut
/// the list short.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoFileListing {
    pub paths: Vec<String>,
    pub truncated: bool,
}

impl GitRepository {
    /// Enumerates all repository file paths visible under `target` in deterministic sorted order,
    /// respecting `.gitignore` and never mutating the repository or working tree.
    ///
    /// - For `CommittedOnly` and `SingleCommit`, enumerates blobs directly from the target commit tree.
    /// - For working-tree targets (`BranchAndWorkingTree`, `UncommittedOnly`, `SinceLastReview`),
    ///   combines tracked index entries present on disk with non-ignored untracked files via `gix::status`.
    pub fn list_repo_files(&self, ctx: &RepoContext, target: &DiffTarget) -> Result<Vec<String>> {
        self.list_repo_files_paths(ctx, target)
    }

    /// [`Self::list_repo_files`] with the cap [`MAX_REPO_FILES`] applied and whether it was:
    /// a repository past the cap lists its first paths in sorted order, and a frontend says
    /// that the tree is incomplete.
    pub fn list_repo_files_bounded(
        &self,
        ctx: &RepoContext,
        target: &DiffTarget,
    ) -> Result<RepoFileListing> {
        let mut paths = self.list_repo_files_paths(ctx, target)?;
        let truncated = paths.len() > MAX_REPO_FILES;
        if truncated {
            paths.truncate(MAX_REPO_FILES);
        }
        Ok(RepoFileListing { paths, truncated })
    }

    fn list_repo_files_paths(&self, ctx: &RepoContext, target: &DiffTarget) -> Result<Vec<String>> {
        let repo = self.repo.to_thread_local();
        let mut paths = BTreeSet::new();

        match target {
            DiffTarget::CommittedOnly | DiffTarget::Range { .. } => {
                let head = parse_opt_oid(ctx.compared().1);
                let tree = commit_tree_or_empty(&repo, head)?;
                collect_tree_paths(&repo, &tree, "", &mut paths)?;
            }
            DiffTarget::SingleCommit { rev } => {
                let oid = resolve_commit_oid(&repo, rev)?;
                let tree = commit_tree_or_empty(&repo, Some(oid))?;
                collect_tree_paths(&repo, &tree, "", &mut paths)?;
            }
            DiffTarget::BranchAndWorkingTree
            | DiffTarget::UncommittedOnly
            | DiffTarget::SinceLastReview => {
                if let Ok(index) = repo.index() {
                    for entry in index.entries() {
                        let rel = entry.path(&index).to_str_lossy().into_owned();
                        if self.workdir.join(&rel).is_file() {
                            paths.insert(rel);
                        }
                    }
                } else {
                    // Fallback if index is absent (e.g. fresh unborn repo): walk HEAD tree if any.
                    let head = parse_opt_oid(ctx.head_oid.as_deref());
                    let tree = commit_tree_or_empty(&repo, head)?;
                    collect_tree_paths(&repo, &tree, "", &mut paths)?;
                }

                // Include non-ignored untracked files via `gix::status`.
                if let Ok(platform) = repo.status(gix::progress::Discard) {
                    let platform = platform
                        .untracked_files(gix::status::UntrackedFiles::Files)
                        .index_worktree_submodules(SUBMODULES_NOT_OPENED);
                    if let Ok(iter) = platform.into_iter(Vec::new()) {
                        for item in iter.flatten() {
                            if let gix::status::Item::IndexWorktree(iw) = item {
                                use gix::status::index_worktree::iter::Summary;
                                if let Some(Summary::Added | Summary::IntentToAdd) = iw.summary() {
                                    let rel = iw.rela_path().to_str_lossy().into_owned();
                                    if self.workdir.join(&rel).is_file() {
                                        paths.insert(rel);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok(paths.into_iter().collect())
    }

    /// Lazily reads a single repository file for the read-only Source viewer, honoring
    /// `MAX_FILE_BYTES` (2 MiB) unless `allow_large` is explicitly set. A file the preview shows
    /// as a picture is read up to `MAX_IMAGE_PREVIEW_BYTES` instead, as in `load_file_blobs`; a
    /// file over its cap has no bytes.
    pub fn read_repo_file(
        &self,
        ctx: &RepoContext,
        target: &DiffTarget,
        path: &str,
        allow_large: bool,
    ) -> Result<SourceFileBlob> {
        self.read_repo_file_capped(
            ctx,
            target,
            path,
            display_read_cap(path, allow_large),
            allow_large,
        )
    }

    /// [`Self::read_repo_file`] for `path` as it is at `rev`, never the working tree: the
    /// Source view of an older commit's version of a file (blame peeled back to a parent).
    pub fn read_repo_file_at_rev(
        &self,
        path: &str,
        rev: &str,
        allow_large: bool,
    ) -> Result<SourceFileBlob> {
        let repo = self.repo.to_thread_local();
        let oid = resolve_commit_oid(&repo, rev)?;
        let cap = display_read_cap(path, allow_large);
        let (bytes, size, cut) = read_tree_path_bounded(&repo, Some(oid), path, cap)?;
        if bytes.is_none() && !cut {
            // The path is not in that commit (an empty file reads as `Some(vec![])`).
            return Err(CoreError::Git(format!("`{path}` is not in {rev}.")));
        }
        Ok(source_blob_from_read(
            path,
            bytes,
            size,
            cut,
            allow_large,
            None,
            false,
        ))
    }

    /// [`Self::read_repo_file`] reading at most `max_bytes`: a file over that, or over what
    /// `read_repo_file` would read, has no bytes and was not read. For reads that share a
    /// budget, such as the images a Markdown preview links to.
    pub fn read_repo_file_within(
        &self,
        ctx: &RepoContext,
        target: &DiffTarget,
        path: &str,
        max_bytes: usize,
    ) -> Result<SourceFileBlob> {
        let cap = display_read_cap(path, false).map(|cap| cap.min(max_bytes));
        self.read_repo_file_capped(ctx, target, path, cap, false)
    }

    /// Whether the file `shown` is of has another content now. Only a review that includes the
    /// working tree is compared, and only as much is read as is shown: a file of another size
    /// is another content. A file that cannot be read is not said to have changed.
    pub fn shown_file_changed(
        &self,
        ctx: &RepoContext,
        target: &DiffTarget,
        shown: &ShownFile,
    ) -> bool {
        if !target.includes_working_tree() {
            return false;
        }
        let cap = Some(shown.content().map_or(0, <[u8]>::len));
        match shown {
            ShownFile::Diff { stat, .. } => {
                match read_workdir_bounded(&self.workdir.join(&stat.path), cap) {
                    Ok(Some((bytes, _, cut))) => cut || shown.content() != Some(&bytes[..]),
                    Ok(None) => shown.content().is_some(),
                    Err(_) => false,
                }
            }
            ShownFile::Source(blob) => self
                .read_repo_file_capped(ctx, target, &blob.path, cap, true)
                .is_ok_and(|now| shown.is_behind_source(&now, target)),
        }
    }

    fn read_repo_file_capped(
        &self,
        ctx: &RepoContext,
        target: &DiffTarget,
        path: &str,
        cap: ReadCap,
        allow_large: bool,
    ) -> Result<SourceFileBlob> {
        let repo = self.repo.to_thread_local();
        let mut disk = None;
        let (bytes, size, cut) = match target {
            DiffTarget::CommittedOnly | DiffTarget::Range { .. } => {
                let head = parse_opt_oid(ctx.compared().1);
                read_tree_path_bounded(&repo, head, path, cap)?
            }
            DiffTarget::SingleCommit { rev } => {
                let oid = resolve_commit_oid(&repo, rev)?;
                read_tree_path_bounded(&repo, Some(oid), path, cap)?
            }
            DiffTarget::BranchAndWorkingTree
            | DiffTarget::UncommittedOnly
            | DiffTarget::SinceLastReview => {
                let abs = self.workdir.join(path);
                match read_workdir_bounded(&abs, cap)? {
                    Some((b, sz, tr)) => {
                        disk = Some(abs);
                        ((!tr).then_some(b), sz, tr)
                    }
                    None => {
                        // Fall back to HEAD tree (e.g. viewing a deleted file's previous source).
                        let head = parse_opt_oid(ctx.head_oid.as_deref());
                        read_tree_path_bounded(&repo, head, path, cap)?
                    }
                }
            }
        };

        let is_binary = bytes.as_deref().is_some_and(is_binary_bytes)
            || (cut && unread_side_is_binary(path, disk.as_deref()));
        Ok(source_blob_from_read(
            path,
            bytes,
            size,
            cut,
            allow_large,
            Some(is_binary),
            disk.is_some(),
        ))
    }
}

impl SourceFileBlob {
    /// The blob of a file whose whole content is at hand, whatever its size.
    pub(crate) fn of_content(path: &str, bytes: Vec<u8>, from_disk: bool) -> Self {
        let size = bytes.len() as u64;
        source_blob_from_read(path, Some(bytes), size, false, true, None, from_disk)
    }
}

/// The [`SourceFileBlob`] of what a read found: its bytes, size and whether it was cut,
/// decoded when it is text. `binary` is what only the reader of the file knows (a header, a
/// sniff of a file it did not read whole); `None` asks for the bytes alone to decide.
fn source_blob_from_read(
    path: &str,
    bytes: Option<Vec<u8>>,
    size: u64,
    cut: bool,
    allow_large: bool,
    binary: Option<bool>,
    from_disk: bool,
) -> SourceFileBlob {
    let is_binary = binary.unwrap_or_else(|| bytes.as_deref().is_some_and(is_binary_bytes));
    let truncated = cut || (!is_binary && text_over_limit(bytes.as_deref(), allow_large));
    let text = if is_binary || truncated {
        String::new()
    } else {
        bytes
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default()
    };

    SourceFileBlob {
        path: path.to_string(),
        bytes,
        text,
        is_binary,
        truncated,
        size,
        from_disk,
    }
}

fn snapshot_commit_for_side(
    repo: &gix::Repository,
    ctx: &RepoContext,
    target: &DiffTarget,
    side: crate::store::DiffSide,
) -> Result<(Option<gix::ObjectId>, bool)> {
    match side {
        crate::store::DiffSide::Old => {
            let commit_id = match target {
                DiffTarget::CommittedOnly | DiffTarget::Range { .. } => {
                    parse_opt_oid(ctx.compared().0)
                }
                DiffTarget::UncommittedOnly => parse_opt_oid(ctx.head_oid.as_deref()),
                DiffTarget::SingleCommit { rev } => {
                    let cid = resolve_commit_oid(repo, rev)?;
                    repo.find_commit(cid)
                        .ok()
                        .and_then(|c| c.parent_ids().next().map(|id| id.detach()))
                }
                DiffTarget::BranchAndWorkingTree | DiffTarget::SinceLastReview => {
                    if ctx.on_base_branch {
                        parse_opt_oid(ctx.head_oid.as_deref())
                    } else {
                        parse_opt_oid(ctx.merge_base_oid.as_deref())
                            .or_else(|| parse_opt_oid(ctx.head_oid.as_deref()))
                    }
                }
            };
            Ok((commit_id, false))
        }
        crate::store::DiffSide::New => match target {
            DiffTarget::CommittedOnly | DiffTarget::Range { .. } => {
                Ok((parse_opt_oid(ctx.compared().1), false))
            }
            DiffTarget::SingleCommit { rev } => Ok((Some(resolve_commit_oid(repo, rev)?), false)),
            DiffTarget::BranchAndWorkingTree
            | DiffTarget::UncommittedOnly
            | DiffTarget::SinceLastReview => Ok((parse_opt_oid(ctx.head_oid.as_deref()), true)),
        },
    }
}

fn collect_tree_files(
    tree: &gix::Tree<'_>,
    prefix: &str,
    out: &mut BTreeMap<String, RepoFileEntry>,
    limit: usize,
) -> Result<()> {
    if out.len() >= limit {
        return Ok(());
    }
    for entry_res in tree.iter() {
        if out.len() >= limit {
            break;
        }
        let Ok(entry) = entry_res else {
            continue;
        };
        let name = entry.filename().to_str_lossy();
        let full_path = if prefix.is_empty() {
            name.into_owned()
        } else {
            format!("{prefix}/{name}")
        };
        if entry.mode().is_tree() {
            if let Ok(obj) = entry.object()
                && let Ok(sub) = obj.try_into_tree()
            {
                collect_tree_files(&sub, &full_path, out, limit)?;
            }
        } else if entry.mode().is_blob() {
            let oid = entry.object_id().to_string();
            out.insert(
                full_path.clone(),
                RepoFileEntry {
                    path: full_path,
                    blob_oid: Some(oid),
                    is_workdir: false,
                },
            );
        }
    }
    Ok(())
}

fn workdir_cache_key(full_path: &Path, rel_path: &str, size: u64) -> String {
    let mtime_ns = std::fs::symlink_metadata(full_path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("wt:{rel_path}:{size}:{mtime_ns}")
}

fn collect_tree_paths(
    repo: &gix::Repository,
    tree: &gix::Tree<'_>,
    prefix: &str,
    out: &mut BTreeSet<String>,
) -> Result<()> {
    for entry in tree.iter() {
        let entry = entry.map_err(|e| CoreError::Git(format!("tree iter error: {e}")))?;
        let name = entry.filename().to_str_lossy();
        let full = if prefix.is_empty() {
            name.into_owned()
        } else {
            format!("{prefix}/{name}")
        };
        if entry.mode().is_tree() {
            let sub = repo
                .find_tree(entry.oid())
                .map_err(|e| CoreError::Git(format!("find_tree {full}: {e}")))?;
            collect_tree_paths(repo, &sub, &full, out)?;
        } else if entry.mode().is_blob() {
            out.insert(full);
        }
    }
    Ok(())
}

fn resolve_base_ref(
    repo: &gix::Repository,
    cli_base: Option<&str>,
    saved_base: Option<&str>,
    pr_base: Option<&str>,
    head_id: Option<gix::ObjectId>,
) -> Result<(String, Option<gix::ObjectId>)> {
    // Explicit CLI --base must resolve or fail loudly.
    if let Some(explicit) = cli_base.map(str::trim).filter(|s| !s.is_empty()) {
        let oid = resolve_commit_oid(repo, explicit)?;
        return Ok((explicit.to_string(), Some(oid)));
    }

    // Cascade: saved override -> PR base -> origin/HEAD -> main / master / origin/main / origin/master
    let mut candidates: Vec<String> = Vec::new();
    if let Some(saved) = saved_base.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(saved.to_string());
    }
    if let Some(pr) = pr_base.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(pr.to_string());
        candidates.push(format!("origin/{pr}"));
    }

    // Check origin/HEAD symbolic ref
    if let Ok(Some(origin_head)) = repo.try_find_reference("refs/remotes/origin/HEAD")
        && let gix::refs::TargetRef::Symbolic(target) = origin_head.target()
    {
        let short = target.shorten().to_str_lossy().into_owned();
        if let Some(branch_only) = short.strip_prefix("origin/") {
            candidates.push(branch_only.to_string());
        }
        candidates.push(short);
    }

    for fallback in ["main", "master", "origin/main", "origin/master"] {
        candidates.push(fallback.to_string());
    }

    for cand in candidates {
        if let Ok(oid) = resolve_commit_oid(repo, &cand) {
            return Ok((cand, Some(oid)));
        }
    }

    Ok(("HEAD".to_string(), head_id))
}

fn resolve_commit_oid(repo: &gix::Repository, rev: &str) -> Result<gix::ObjectId> {
    let spec = repo
        .rev_parse_single(rev)
        .map_err(|_| CoreError::InvalidRef(rev.to_string()))?;
    let obj = spec
        .object()
        .map_err(|_| CoreError::InvalidRef(rev.to_string()))?;
    let commit = obj
        .peel_to_commit()
        .map_err(|_| CoreError::InvalidRef(rev.to_string()))?;
    Ok(commit.id)
}

/// The commits `head` has and `base` does not, newest first and at most
/// [`MAX_BRANCH_COMMITS`], and whether there can be more. Told apart as the count of commits
/// ahead does it, so a branch that merged its base has its own commits here and all of them.
fn collect_branch_commits(
    repo: &gix::Repository,
    head: Option<gix::ObjectId>,
    base: Option<gix::ObjectId>,
) -> (Vec<CommitSummary>, bool) {
    let Some(head) = head else {
        return (Vec::new(), false);
    };
    let (ids, cut) = match base {
        Some(base) => crate::refs::commits_added(repo, head, base, MAX_BRANCH_COMMITS_SCAN),
        None => {
            let walk = repo.rev_walk([head]).all().into_iter().flatten();
            let ids = walk.map_while(|info| info.ok().map(|info| info.id));
            (ids.take(MAX_BRANCH_COMMITS + 1).collect(), false)
        }
    };
    let cut = cut || ids.len() > MAX_BRANCH_COMMITS;
    let read = |id: gix::ObjectId| {
        let commit = repo.find_commit(id).ok()?;
        let oid = id.to_string();
        let short_oid = oid[..oid.len().min(8)].to_string();
        let message = commit.message_raw_sloppy().to_str_lossy();
        let (subject, rest) = message.split_once('\n').unwrap_or((&message, ""));
        let summary = subject.trim().to_string();
        // Cut on a word boundary: half an issue key would name another issue.
        let body = crate::references::clip_at_word(rest.trim(), MAX_COMMIT_BODY_BYTES).to_string();
        let author = commit
            .author()
            .map(|a| a.name.to_str_lossy().into_owned())
            .unwrap_or_default();
        let timestamp = commit.time().map(|t| t.seconds).unwrap_or(0);
        Some(CommitSummary {
            oid,
            short_oid,
            summary,
            body,
            author,
            timestamp,
        })
    };
    let listed = ids.into_iter().take(MAX_BRANCH_COMMITS);
    (listed.filter_map(read).collect(), cut)
}

/// Whether a tree entry is a file to read: a blob or a symbolic link. Directories are not
/// (their files are listed instead), and neither are submodule pointers, which name a commit
/// of another repository and have no blob here.
fn is_file_entry(mode: gix::object::tree::EntryMode) -> bool {
    !mode.is_tree() && !mode.is_commit()
}

/// Most threads that compute stats at once. The work is reading and diffing blobs, which
/// scales with cores up to here; beyond it the gain is small and each thread holds a pair of
/// blobs of up to the load cap.
pub const MAX_STATS_THREADS: usize = 8;

/// Rows per thread below which another thread is not worth starting.
const STATS_ROWS_PER_THREAD: usize = 8;

/// Memory each stats thread may keep in its cache of unpacked objects (the bases that
/// packed blobs are stored as differences to). Every repository handle has such a cache of
/// its own, and by default it may grow to 96 MiB; one per thread at that size would be most
/// of a gigabyte.
const STATS_PACK_CACHE_BYTES: usize = 16 * 1024 * 1024;

/// How many threads compute the stats of `rows` rows, the calling one included.
fn stats_threads(rows: usize) -> usize {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    cores
        .min(MAX_STATS_THREADS)
        .min(rows / STATS_ROWS_PER_THREAD)
        .max(1)
}

/// A handle to the repository for one stats thread.
fn stats_handle(repo: &gix::ThreadSafeRepository) -> gix::Repository {
    let mut local = repo.to_thread_local();
    local.objects.set_pack_cache(|| {
        Box::new(gix::odb::pack::cache::lru::StaticLinkedList::<64>::new(
            STATS_PACK_CACHE_BYTES,
        ))
    });
    local
}

/// Runs `work` for every item, on several threads when there are enough items, and returns
/// the results in the order of `items` whatever order the threads finished in. Every thread
/// has its own handle to the repository and has ended when this returns.
fn parallel_map<T, R>(
    repo: &gix::ThreadSafeRepository,
    items: &[T],
    work: impl Fn(&gix::Repository, &T) -> R + Sync,
) -> Vec<R>
where
    T: Sync,
    R: Send,
{
    let next = AtomicUsize::new(0);
    // Takes items until none are left. Which thread takes which item is up to the
    // scheduler; the index kept with each result is what orders them afterwards.
    let run = || {
        let repo = stats_handle(repo);
        let mut done = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(index) else {
                break;
            };
            done.push((index, work(&repo, item)));
        }
        done
    };

    let helpers = stats_threads(items.len()).saturating_sub(1);
    let mut done = std::thread::scope(|scope| {
        // A thread that cannot be started is left out; the calling thread works too, so the
        // items are done either way.
        let handles: Vec<_> = (0..helpers)
            .filter_map(|_| {
                std::thread::Builder::new()
                    .name("glintdiff-stats".to_string())
                    .spawn_scoped(scope, run)
                    .ok()
            })
            .collect();
        let mut done = run();
        for handle in handles {
            match handle.join() {
                Ok(part) => done.extend(part),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        done
    });
    done.sort_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, result)| result).collect()
}

// ---- Submodule pointers ------------------------------------------------------------------
//
// A submodule is a tree or index entry of mode 160000 (a "gitlink") whose id is a commit of
// the submodule's repository. Both listings collect the pointer changes they find beside the
// file rows and hand them to `attach_submodule_changes`. Nothing here reads an object: the two
// ids are all there is, so a pointer change costs no blob read and no line diff.

/// How a status of the working tree treats submodules: it leaves them alone. A checked-out
/// submodule is a repository of its own, and by default a status opens each one to compare
/// its `HEAD` and its files. Nothing here uses that, and a submodule's repository is not ours
/// to read.
const SUBMODULES_NOT_OPENED: Option<gix::status::Submodule> = None;

/// The pointer changes of one listing: path and change.
type SubmoduleChanges = Vec<(String, SubmoduleChange)>;

/// The change between two pointers at one path, or `None` when the path is a submodule on
/// neither side or points at the same commit on both.
fn submodule_change(
    old: Option<gix::ObjectId>,
    new: Option<gix::ObjectId>,
) -> Option<SubmoduleChange> {
    (old != new).then(|| SubmoduleChange {
        old_commit: old.map(|id| id.to_string()),
        new_commit: new.map(|id| id.to_string()),
    })
}

/// The commit a submodule pointer names, when the tree entry is one.
fn gitlink_id(mode: gix::object::tree::EntryMode, id: gix::ObjectId) -> Option<gix::ObjectId> {
    mode.is_commit().then_some(id)
}

/// The submodule pointer at `path` in the index, if the entry there is one. This is what the
/// superproject records (staged or committed); the commit a checked-out submodule is at is
/// in its own repository, which is not read.
///
/// While a merge is unresolved the path has no merged entry, only the three sides: the
/// pointer is then the one of the checked-out side, which is where the submodule stays until
/// the conflict is settled.
fn index_gitlink(index: &gix::index::State, path: &str) -> Option<gix::ObjectId> {
    use gix::index::entry::{Mode, Stage};
    let entry = [Stage::Unconflicted, Stage::Ours]
        .into_iter()
        .find_map(|stage| index.entry_by_path_and_stage(path.into(), stage))?;
    (entry.mode == Mode::COMMIT).then_some(entry.id)
}

/// The `net_diff_hash` of a row with a submodule pointer change.
///
/// SHA-256 over `"\0glintdiff:submodule\0" path "\0" old "\0" new`, the ids as full hex and an
/// absent side as the empty string. A file row that carries the pointer as its other half
/// appends `"\0"` and the file's own hash, so it goes stale when either half changes.
///
/// The hash keys reviewed and stale state in every review database, so the input must stay
/// as it is. It cannot be the input of a file's hash: that starts with the path, which is
/// never empty and holds no NUL byte, and this starts with one.
fn submodule_hash(path: &str, change: &SubmoduleChange, file_hash: Option<&str>) -> String {
    let mut h = Sha256::new();
    h.update(b"\0glintdiff:submodule\0");
    h.update(path.as_bytes());
    h.update(b"\0");
    h.update(change.old_commit.as_deref().unwrap_or("").as_bytes());
    h.update(b"\0");
    h.update(change.new_commit.as_deref().unwrap_or("").as_bytes());
    if let Some(file_hash) = file_hash {
        h.update(b"\0");
        h.update(file_hash.as_bytes());
    }
    hex::encode(h.finalize())
}

/// What starts the snapshot of a reviewed submodule row, so it is never taken for the content
/// of a file that was reviewed at the same path: no text file starts with a NUL byte.
const SUBMODULE_SNAPSHOT_MARK: &[u8] = b"\0glintdiff:submodule\0";

/// What a reviewed submodule row stores as its snapshot for "Since Last Review": the mark and
/// the commit id it pointed at, as hex. A removed pointer stores the mark alone.
pub fn submodule_snapshot(change: &SubmoduleChange) -> Vec<u8> {
    let mut snapshot = SUBMODULE_SNAPSHOT_MARK.to_vec();
    snapshot.extend_from_slice(change.new_commit.as_deref().unwrap_or("").as_bytes());
    snapshot
}

/// Whether a stored snapshot is the pointer of a submodule row and not file content.
pub fn is_submodule_snapshot(snapshot: &[u8]) -> bool {
    snapshot.starts_with(SUBMODULE_SNAPSHOT_MARK)
}

/// The pointer a [`submodule_snapshot`] holds, or `None` when the bytes are not one.
fn submodule_snapshot_pointer(snapshot: &[u8]) -> Option<Option<gix::ObjectId>> {
    let id = snapshot.strip_prefix(SUBMODULE_SNAPSHOT_MARK)?;
    if id.is_empty() {
        return Some(None);
    }
    gix::ObjectId::from_hex(id).ok().map(Some)
}

/// What "Since Last Review" lists for a row whose path is or was a submodule, given the
/// snapshot taken when the path was last reviewed. `None` leaves the row to the comparison
/// of file content.
///
/// - A pointer reviewed as a pointer: nothing when it is where it was, the move since then
///   when it is not.
/// - A path that was one thing at the review and is another now (a pointer then and a file
///   now, or the reverse), and a file a submodule has replaced: the row as it is, because the
///   snapshot is of something else and the pointer half must stay visible.
fn row_since_review_at_submodule_path(
    row: &FileChangeStat,
    snapshot: &[u8],
) -> Option<Option<FileChangeStat>> {
    let reviewed_pointer = submodule_snapshot_pointer(snapshot);
    if row.is_submodule() {
        let Some(reviewed_at) = reviewed_pointer else {
            return Some(Some(row.clone()));
        };
        let now = parse_opt_oid(row.submodule.as_ref()?.new_commit.as_deref());
        let change = submodule_change(reviewed_at, now);
        return Some(change.map(|change| submodule_row(row.path.clone(), change)));
    }
    (row.is_submodule_now() || is_submodule_snapshot(snapshot)).then(|| Some(row.clone()))
}

/// The row of a path that is a submodule pointer and nothing else.
fn submodule_row(path: String, change: SubmoduleChange) -> FileChangeStat {
    FileChangeStat {
        net_diff_hash: submodule_hash(&path, &change, None),
        path,
        kind: FileChangeKind::Submodule,
        submodule: Some(change),
        ..Default::default()
    }
}

/// Adds the pointer changes to the rows of a listing, keeping one row per path.
///
/// A pointer change at a path with no row becomes a [`FileChangeKind::Submodule`] row. Where
/// the path has a file row (a file was replaced by a submodule, or the reverse), that row
/// carries the pointer change as its other half and its hash covers both.
fn attach_submodule_changes(rows: &mut Vec<FileChangeStat>, changes: SubmoduleChanges) {
    for (path, change) in changes {
        match rows.iter_mut().find(|row| row.path == path) {
            Some(row) if row.submodule.is_none() => {
                // A row whose stats are still to come gets its hash over both halves when
                // they arrive (`FileChangeStat::apply_stats`).
                if !row.stats_pending {
                    row.net_diff_hash = submodule_hash(&path, &change, Some(&row.net_diff_hash));
                }
                row.submodule = Some(change);
            }
            Some(_) => {}
            None => rows.push(submodule_row(path, change)),
        }
    }
}

// ---- Change rows and their stats -----------------------------------------------------------
//
// A listing decides which rows there are from tree entries and the status of the working tree:
// path, kind, rename pairing and the blob ids of the sides that are blobs. It reads no file
// content beyond
// what rename detection and the "is it back to what the base has" check need. Line counts,
// sizes, the binary and truncated flags and the hash of a row depend on the content of its two
// sides; `compute_row_stats` works them out afterwards, for one row or for many on several
// threads, and a row says with `stats_pending` that this has not happened yet.

/// A file row whose stats are still to be computed.
fn pending_row(
    path: String,
    old_path: Option<String>,
    kind: FileChangeKind,
    old_oid: Option<gix::ObjectId>,
    new_oid: Option<gix::ObjectId>,
) -> FileChangeStat {
    FileChangeStat {
        path,
        old_path,
        kind,
        old_oid: old_oid.map(|id| id.to_string()),
        new_oid: new_oid.map(|id| id.to_string()),
        stats_pending: true,
        ..Default::default()
    }
}

/// The change list of a range ([`GitRepository::list_range_rows`]).
#[derive(Clone, Debug, Default)]
pub struct RangeRows {
    /// The rows of the part that is shown.
    pub shown: Vec<FileChangeStat>,
    /// The rows of all changes whose files are not among `shown`, by path.
    pub outside: Vec<FileChangeStat>,
}

/// The rows of the part of a range that `ctx` shows, each with the row of its file in `whole`,
/// the changes of the whole range, and what is left of those.
///
/// What is new since the last review is the difference of two heads. When the branch was put
/// on a newer base in between, that difference also holds everything the base brought along,
/// so it is limited to the files the range changes now or changed then.
fn list_part_changes(
    repo: &gix::Repository,
    ctx: &RepoContext,
    whole: Vec<FileChangeStat>,
) -> Result<RangeRows> {
    let (old, new) = ctx.compared();
    let mut rows = list_tree_to_tree_changes(repo, parse_opt_oid(old), parse_opt_oid(new))?;
    let mut whole: HashMap<String, FileChangeStat> = whole
        .into_iter()
        .map(|row| (row.path.clone(), row))
        .collect();
    let mut before = None;
    if let ResolvedPart::Since { head, merge_base } = &ctx.part {
        let reviewed = parse_opt_oid(Some(head));
        let base = parse_opt_oid(ctx.base_oid.as_deref());
        let recorded =
            parse_opt_oid(merge_base.as_deref()).filter(|&id| repo.find_commit(id).is_ok());
        let fork = match (base, reviewed) {
            _ if recorded.is_some() => recorded,
            (Some(base), Some(reviewed)) => repo
                .merge_base(base, reviewed)
                .ok()
                .flatten()
                .map(|id| id.detach())
                .or(Some(base)),
            _ => None,
        };
        let then = list_tree_to_tree_changes(repo, fork, reviewed)?;
        let changed_then: BTreeSet<&str> = then
            .iter()
            .flat_map(|row| {
                row.old_path
                    .as_deref()
                    .into_iter()
                    .chain([row.path.as_str()])
            })
            .collect();
        let of_the_range = |path: &str| whole.contains_key(path) || changed_then.contains(path);
        rows.retain(|row| {
            of_the_range(&row.path) || row.old_path.as_deref().is_some_and(of_the_range)
        });
        let by_path: HashMap<String, FileChangeStat> = then
            .into_iter()
            .map(|row| (row.path.clone(), row))
            .collect();
        before = Some(by_path);
    }
    for row in &mut rows {
        row.whole = whole.remove(&row.path).map(Box::new);
        if let (Some(before), Some(_)) = (&mut before, &row.whole) {
            // A file that was renamed since had its old name then.
            let name_then = row.old_path.as_deref().unwrap_or(&row.path);
            row.before_part = before
                .get(name_then)
                .cloned()
                .map_or(BeforePart::Unchanged, |row| {
                    BeforePart::Changed(Box::new(row))
                });
        }
    }
    let mut outside: Vec<FileChangeStat> = whole.into_values().collect();
    outside.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(RangeRows {
        shown: rows,
        outside,
    })
}

/// `row` with the modes its sides have in their trees.
fn with_modes(
    row: FileChangeStat,
    old: Option<gix::object::tree::EntryMode>,
    new: Option<gix::object::tree::EntryMode>,
) -> FileChangeStat {
    let mode = |side: Option<gix::object::tree::EntryMode>| side.map_or(0, |m| m.kind() as u16);
    FileChangeStat {
        old_mode: mode(old),
        new_mode: mode(new),
        ..row
    }
}

fn list_tree_to_tree_changes(
    repo: &gix::Repository,
    old_commit: Option<gix::ObjectId>,
    new_commit: Option<gix::ObjectId>,
) -> Result<Vec<FileChangeStat>> {
    let old_tree = commit_tree_or_empty(repo, old_commit)?;
    let new_tree = commit_tree_or_empty(repo, new_commit)?;

    let mut out = Vec::new();
    let mut pointers = SubmoduleChanges::new();
    let mut changes = old_tree
        .changes()
        .map_err(|e| CoreError::Git(format!("tree changes platform: {e}")))?;
    changes.options(|opts| {
        opts.track_path()
            .track_rewrites(Some(gix::diff::Rewrites::default()));
    });

    changes
        .for_each_to_obtain_tree(
            &new_tree,
            |change| -> std::result::Result<Action, gix::Error> {
                match change {
                    Change::Addition {
                        location,
                        entry_mode,
                        id,
                        ..
                    } => {
                        let path = location.to_str_lossy().into_owned();
                        let pointer = gitlink_id(entry_mode, id.detach());
                        if let Some(change) = submodule_change(None, pointer) {
                            pointers.push((path, change));
                        } else if is_file_entry(entry_mode) {
                            let row = added_file_row(path, id.detach());
                            out.push(with_modes(row, None, Some(entry_mode)));
                        }
                    }
                    Change::Deletion {
                        location,
                        entry_mode,
                        id,
                        ..
                    } => {
                        let path = location.to_str_lossy().into_owned();
                        let pointer = gitlink_id(entry_mode, id.detach());
                        if let Some(change) = submodule_change(pointer, None) {
                            pointers.push((path, change));
                        } else if is_file_entry(entry_mode) {
                            let row = deleted_file_row(path, id.detach());
                            out.push(with_modes(row, Some(entry_mode), None));
                        }
                    }
                    Change::Modification {
                        location,
                        previous_entry_mode,
                        previous_id,
                        entry_mode,
                        id,
                    } => {
                        let path = location.to_str_lossy().into_owned();
                        let old_oid = previous_id.detach();
                        let new_oid = id.detach();
                        let old_pointer = gitlink_id(previous_entry_mode, old_oid);
                        let new_pointer = gitlink_id(entry_mode, new_oid);
                        if old_pointer.is_some() || new_pointer.is_some() {
                            // The pointer moved, or the path changed between a submodule and
                            // a file. The file, if there is one, is listed as deleted or
                            // added and gets the pointer change as its other half.
                            if is_file_entry(previous_entry_mode) {
                                let row = deleted_file_row(path.clone(), old_oid);
                                out.push(with_modes(row, Some(previous_entry_mode), None));
                            } else if is_file_entry(entry_mode) {
                                let row = added_file_row(path.clone(), new_oid);
                                out.push(with_modes(row, None, Some(entry_mode)));
                            }
                            if let Some(change) = submodule_change(old_pointer, new_pointer) {
                                pointers.push((path, change));
                            }
                            return Ok(Action::Continue(()));
                        }
                        if !is_file_entry(entry_mode) || !is_file_entry(previous_entry_mode) {
                            return Ok(Action::Continue(()));
                        }
                        let kind = if previous_entry_mode.kind() != entry_mode.kind() {
                            FileChangeKind::TypeChanged
                        } else {
                            FileChangeKind::Modified
                        };
                        let row = pending_row(path, None, kind, Some(old_oid), Some(new_oid));
                        out.push(with_modes(row, Some(previous_entry_mode), Some(entry_mode)));
                    }
                    Change::Rewrite {
                        source_location,
                        source_entry_mode,
                        source_id,
                        entry_mode,
                        location,
                        id,
                        copy,
                        ..
                    } => {
                        let path = location.to_str_lossy().into_owned();
                        let src = source_location.to_str_lossy().into_owned();
                        let old_oid = source_id.detach();
                        let new_oid = id.detach();
                        let old_pointer = gitlink_id(source_entry_mode, old_oid);
                        let new_pointer = gitlink_id(entry_mode, new_oid);
                        if old_pointer.is_some() || new_pointer.is_some() {
                            // A submodule that moved to another path is a pointer removed
                            // there and added here: a pointer has no content to call a rename.
                            if !copy {
                                if let Some(change) = submodule_change(old_pointer, None) {
                                    pointers.push((src, change));
                                } else if is_file_entry(source_entry_mode) {
                                    let row = deleted_file_row(src, old_oid);
                                    out.push(with_modes(row, Some(source_entry_mode), None));
                                }
                            }
                            if let Some(change) = submodule_change(None, new_pointer) {
                                pointers.push((path, change));
                            } else if is_file_entry(entry_mode) {
                                let row = added_file_row(path, new_oid);
                                out.push(with_modes(row, None, Some(entry_mode)));
                            }
                            return Ok(Action::Continue(()));
                        }
                        if !is_file_entry(entry_mode) || !is_file_entry(source_entry_mode) {
                            return Ok(Action::Continue(()));
                        }
                        let kind = if copy {
                            FileChangeKind::Copied { from: src.clone() }
                        } else {
                            let sim = if old_oid == new_oid { 100 } else { 80 };
                            FileChangeKind::Renamed {
                                from: src.clone(),
                                similarity: sim,
                            }
                        };
                        let row = pending_row(path, Some(src), kind, Some(old_oid), Some(new_oid));
                        out.push(with_modes(row, Some(source_entry_mode), Some(entry_mode)));
                    }
                }
                Ok(Action::Continue(()))
            },
        )
        .map_err(|e| CoreError::Git(format!("tree diff traversal failed: {e}")))?;

    attach_submodule_changes(&mut out, pointers);
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// The entry of a path in a tree: its mode and id. `None` when the tree has no file, link or
/// submodule pointer there.
type TreeSide = Option<(gix::object::tree::EntryMode, gix::ObjectId)>;

/// Every path whose entry differs between the trees of two commits, with the entry on each
/// side. Reads trees only: no blob, and no rename tracking, so a renamed file is the entry
/// that went away at one path and the entry that appeared at another.
fn changed_tree_entries(
    repo: &gix::Repository,
    old_commit: Option<gix::ObjectId>,
    new_commit: Option<gix::ObjectId>,
) -> Result<HashMap<String, (TreeSide, TreeSide)>> {
    let old_tree = commit_tree_or_empty(repo, old_commit)?;
    let new_tree = commit_tree_or_empty(repo, new_commit)?;

    let mut out: HashMap<String, (TreeSide, TreeSide)> = HashMap::new();
    let mut changes = old_tree
        .changes()
        .map_err(|e| CoreError::Git(format!("tree changes platform: {e}")))?;
    changes.options(|opts| {
        opts.track_path().track_rewrites(None);
    });
    // A directory is not an entry of its own here: its files are.
    let side = |mode: gix::object::tree::EntryMode, id: gix::ObjectId| -> TreeSide {
        (!mode.is_tree()).then_some((mode, id))
    };
    changes
        .for_each_to_obtain_tree(
            &new_tree,
            |change| -> std::result::Result<Action, gix::Error> {
                let (old_path, old, new_path, new) = match change {
                    Change::Addition {
                        location,
                        entry_mode,
                        id,
                        ..
                    } => (None, None, Some(location), side(entry_mode, id.detach())),
                    Change::Deletion {
                        location,
                        entry_mode,
                        id,
                        ..
                    } => (Some(location), side(entry_mode, id.detach()), None, None),
                    Change::Modification {
                        location,
                        previous_entry_mode,
                        previous_id,
                        entry_mode,
                        id,
                    } => (
                        Some(location),
                        side(previous_entry_mode, previous_id.detach()),
                        Some(location),
                        side(entry_mode, id.detach()),
                    ),
                    // Not reported while rename tracking is off; read as what it stands for.
                    Change::Rewrite {
                        source_location,
                        source_entry_mode,
                        source_id,
                        entry_mode,
                        location,
                        id,
                        copy,
                        ..
                    } => (
                        (!copy).then_some(source_location),
                        side(source_entry_mode, source_id.detach()),
                        Some(location),
                        side(entry_mode, id.detach()),
                    ),
                };
                // A path that is not valid UTF-8 has no name here that finds it again, in
                // the base tree or on disk, so the working tree listing has never had a row
                // for it. It stays out.
                if let (Some(Ok(path)), Some(_)) = (old_path.map(|p| p.to_str()), old) {
                    out.entry(path.to_owned()).or_default().0 = old;
                }
                if let (Some(Ok(path)), Some(_)) = (new_path.map(|p| p.to_str()), new) {
                    out.entry(path.to_owned()).or_default().1 = new;
                }
                Ok(Action::Continue(()))
            },
        )
        .map_err(|e| CoreError::Git(format!("tree diff traversal failed: {e}")))?;
    Ok(out)
}

/// A file that is in the base and gone from the working tree.
struct RemovedFile {
    path: String,
    oid: gix::ObjectId,
}

/// A file that is in the working tree and not in the base.
struct ArrivedFile {
    path: String,
    size: u64,
    truncated: bool,
    /// See [`DiskProbe::binary`].
    binary: bool,
    is_untracked: bool,
}

/// A path a listing that includes the working tree looks at, with its entry in the base.
struct Candidate {
    path: String,
    base: TreeSide,
}

impl Candidate {
    /// The blob the base has at the path, when its entry is a file.
    fn base_file(&self) -> Option<gix::ObjectId> {
        self.base
            .filter(|(mode, _)| is_file_entry(*mode))
            .map(|(_, id)| id)
    }
}

/// What is on disk at a candidate's path.
struct DiskProbe {
    /// Size and "over the load cap" of the file there, if there is one.
    file: Option<(u64, bool)>,
    /// The file has the content of the base's blob, as it is or as Git would store it (see
    /// [`is_base_with_crlf`]): no net change (edited, then reverted).
    same_as_base: bool,
    /// The file starts like a binary one (see [`sniff_binary`]). A row has this before its
    /// stats, so that it is in the triage group of binary files from the start.
    binary: bool,
}

/// Looks at a candidate's path on disk. The file is read whole only when it has the size of
/// the base's blob, which is the only way it can have its content; of any other file at most
/// the first `BINARY_SNIFF_BYTES` are read, to see whether it is binary, unless those say that
/// it could be the base's with other line endings.
fn probe_candidate(
    repo: &gix::Repository,
    workdir: &Path,
    candidate: &Candidate,
) -> Result<DiskProbe> {
    let disk_path = workdir.join(&candidate.path);
    let file = disk_file(&disk_path)?;
    // What the whole read below says about the file being binary, when there is one.
    let mut read_binary = None;
    let mut same_as_base = match (candidate.base_file(), file) {
        // A file over the load cap is not compared and stays listed.
        (Some(base), Some((size, false))) if blob_size(repo, base)? == size => {
            match read_workdir_bounded(&disk_path, TEXT_READ_CAP)? {
                Some((bytes, _, false)) => {
                    read_binary = Some(is_binary_bytes(&bytes));
                    blob_id_of(repo, &bytes)? == base
                }
                _ => false,
            }
        }
        _ => false,
    };
    let binary = match file {
        Some((size, false)) if size > 0 && !same_as_base => match read_binary {
            Some(binary) => binary,
            None => {
                let head = read_head(&disk_path);
                let binary = is_binary_bytes(&head);
                if !binary && has_crlf(&head) {
                    same_as_base = is_base_with_crlf(repo, &disk_path, candidate, size)?;
                }
                binary
            }
        },
        _ => false,
    };
    Ok(DiskProbe {
        file,
        same_as_base,
        binary,
    })
}

/// The first `BINARY_SNIFF_BYTES` (8 KiB) of the file at `path`, for the test
/// [`is_binary_bytes`] makes on them. Reads only what `lstat` says is a regular file: not a
/// symbolic link (whose content is its target), a directory, a pipe or a device. Like every
/// read of the working tree here it looks first and opens second, so a path that is swapped in
/// between is opened as what it has become. Empty for a file that cannot be read; reading it
/// for its stats reports why.
fn read_head(path: &Path) -> Vec<u8> {
    let is_regular = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file());
    let mut head = Vec::with_capacity(BINARY_SNIFF_BYTES);
    let read = is_regular
        && File::open(path).is_ok_and(|file| {
            file.take(BINARY_SNIFF_BYTES as u64)
                .read_to_end(&mut head)
                .is_ok()
        });
    if !read {
        head.clear();
    }
    head
}

/// Whether the file at `path` starts like a binary one. A file that cannot be read is not.
fn sniff_binary(path: &Path) -> bool {
    is_binary_bytes(&read_head(path))
}

/// Whether the attributes of `path` name no filter driver (`filter=lfs`), a program that
/// converting the file would start. `status` starts one too, but not for a file whose size is
/// another than the index has, so it may be that nothing has started it for this file.
fn has_no_filter_driver(repo: &gix::Repository, path: &str) -> bool {
    use gix::worktree::stack::state::attributes::Source;

    let Ok(index) = repo.index_or_empty() else {
        return false;
    };
    let Ok(mut stack) = repo.attributes_only(&index, Source::WorktreeThenIdMapping) else {
        return false;
    };
    let mut found = stack.selected_attribute_matches(["filter"]);
    let Ok(platform) = stack.at_path(Path::new(path), None) else {
        return false;
    };
    platform.matching_attributes(&mut found);
    let names_driver = |state| matches!(state, gix::attrs::StateRef::Value(_));
    !found
        .iter_selected()
        .any(|attribute| names_driver(attribute.assignment.state))
}

fn has_crlf(bytes: &[u8]) -> bool {
    bytes.windows(2).any(|pair| pair == b"\r\n")
}

/// Whether nothing but the `\r\n` of the file at `path` on disk differs from the base: neither
/// line endings nor the mode of what is in the index, which is where a committed or a staged
/// change shows, nor the executable bit on disk. When it cannot be told, something does: there
/// is no single entry for the path, Git was told not to look at the file on disk, or the blob
/// cannot be read or is over the load cap.
///
/// Other content in the index is no reason to list the file: a listing that includes the
/// working tree compares the file on disk, and one that was put back is no change.
fn only_disk_has_crlf(repo: &gix::Repository, path: &Path, candidate: &Candidate) -> Result<bool> {
    use gix::index::entry::{Flags, Stage};

    // A symbolic link that is a file on disk is another kind of entry.
    let Some((base_mode, base_id)) = candidate.base.filter(|(mode, _)| !mode.is_link()) else {
        return Ok(false);
    };
    let index = repo
        .index_or_empty()
        .map_err(|e| CoreError::Git(format!("read index: {e}")))?;
    let name = candidate.path.as_str();
    let Some(entry) = index.entry_by_path_and_stage(name.into(), Stage::Unconflicted) else {
        return Ok(false);
    };
    let not_looked_at = Flags::ASSUME_VALID | Flags::SKIP_WORKTREE | Flags::INTENT_TO_ADD;
    if entry.flags.intersects(not_looked_at) || entry.mode.to_tree_entry_mode() != Some(base_mode) {
        return Ok(false);
    }
    if !mode_on_disk_is(repo, path, base_mode) {
        return Ok(false);
    }
    // The base's own blob has none: the caller compared it with the file without them.
    if entry.id == base_id {
        return Ok(true);
    }
    let stored = read_blob_bounded(repo, entry.id, TEXT_READ_CAP);
    Ok(stored.is_ok_and(|(bytes, _, _)| bytes.is_some_and(|bytes| !has_crlf(&bytes))))
}

/// Whether the executable bit of the file at `path` is the one of `mode`, or says nothing: on a
/// system without one, or where Git was told not to look at it. `false` when it cannot be told.
///
/// `core.fileMode` is read alone: `gix` gives it with everything else the file system can do,
/// and in a repository of another user it finds that out with a file in the working tree.
fn mode_on_disk_is(repo: &gix::Repository, path: &Path, mode: gix::objs::tree::EntryMode) -> bool {
    if !cfg!(unix) {
        return true;
    }
    match repo.config_snapshot().try_boolean("core.fileMode") {
        Ok(Some(false)) => true,
        Ok(Some(true) | None) => gix::index::fs::Metadata::from_path_no_follow(path)
            .is_ok_and(|meta| meta.is_executable() == mode.is_executable()),
        Err(_) => false,
    }
}

/// Whether the file at `path`, `size` bytes long, is the base's blob but for the `\r\n` its
/// lines end with, and Git takes those out when it stores the file, as Git for Windows does
/// unless it is told otherwise. To Git such a file is not changed, unless line endings or a
/// mode were committed or staged (see [`only_disk_has_crlf`]). The file is read whole only
/// when its size allows for it, and Git's configuration only when the content is the base's. No
/// program is started for it: a file with a filter driver stays listed.
fn is_base_with_crlf(
    repo: &gix::Repository,
    path: &Path,
    candidate: &Candidate,
    size: u64,
) -> Result<bool> {
    let Some(base) = candidate.base_file() else {
        return Ok(false);
    };
    let base_size = blob_size(repo, base)?;
    if size <= base_size || size > base_size * 2 {
        return Ok(false);
    }
    let Some((bytes, _, false)) = read_workdir_bounded(path, TEXT_READ_CAP)? else {
        return Ok(false);
    };
    let mut stored = Vec::with_capacity(bytes.len());
    for (at, &byte) in bytes.iter().enumerate() {
        if byte != b'\r' || bytes.get(at + 1) != Some(&b'\n') {
            stored.push(byte);
        }
    }
    if stored.len() as u64 != base_size || blob_id_of(repo, &stored)? != base {
        return Ok(false);
    }
    if !only_disk_has_crlf(repo, path, candidate)? || !has_no_filter_driver(repo, &candidate.path) {
        return Ok(false);
    }
    // A configuration Git itself would refuse says nothing about the file: it stays listed.
    let Ok((mut pipeline, index)) = repo.filter_pipeline(None) else {
        return Ok(false);
    };
    let mut as_git = Vec::with_capacity(stored.len());
    let converted = pipeline
        .convert_to_git(&bytes[..], Path::new(&candidate.path), &index)
        .is_ok_and(|mut outcome| outcome.read_to_end(&mut as_git).is_ok());
    Ok(converted && as_git == stored)
}

fn blob_size(repo: &gix::Repository, oid: gix::ObjectId) -> Result<u64> {
    repo.find_header(oid)
        .map(|header| header.size())
        .map_err(|e| CoreError::Git(format!("find header {oid}: {e}")))
}

/// The Git blob id the bytes would have. Two contents are the same exactly when their ids are.
fn blob_id_of(repo: &gix::Repository, bytes: &[u8]) -> Result<gix::ObjectId> {
    gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Blob, bytes)
        .map_err(|e| CoreError::Git(format!("hash file content: {e}")))
}

/// Whether an error from looking at a path means there is no file there: nothing has that
/// name, or a directory on the way to it is a file now (`src` was a directory when `src/a.rs`
/// was committed and is a file in the working tree).
fn is_no_file_error(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// Whether there is a file at `path` on disk, and its size: what [`read_workdir_bounded`]
/// reports, without reading the content. A directory is no file.
fn disk_file(path: &Path) -> Result<Option<(u64, bool)>> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if is_no_file_error(&e) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if meta.is_dir() {
        return Ok(None);
    }
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path)?;
        return Ok(Some((target.to_string_lossy().len() as u64, false)));
    }
    let size = meta.len();
    Ok(Some((size, size as usize > MAX_FILE_BYTES)))
}

/// The blob id of the file on disk at `path`, or `None` when there is no file or it is over
/// the load cap and therefore not read.
fn disk_blob_id(repo: &gix::Repository, path: &Path) -> Result<Option<gix::ObjectId>> {
    match read_workdir_bounded(path, TEXT_READ_CAP)? {
        Some((bytes, _, false)) => blob_id_of(repo, &bytes).map(Some),
        _ => Ok(None),
    }
}

/// Whether content can take part in the line similarity of rename detection.
fn similarity_eligible(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes.len() <= MAX_RENAME_SIMILARITY_BYTES && !is_binary_bytes(bytes)
}

/// A blob's bytes for the line similarity of rename detection, or `None` when it takes no
/// part: empty, larger than `MAX_RENAME_SIMILARITY_BYTES` (decided from its header, so a large
/// blob is not read to find out) or binary.
fn similarity_blob(repo: &gix::Repository, oid: gix::ObjectId) -> Result<Option<Vec<u8>>> {
    let size = blob_size(repo, oid)?;
    if size == 0 || size as usize > MAX_RENAME_SIMILARITY_BYTES {
        return Ok(None);
    }
    let (bytes, _, _) = read_blob_bounded(repo, oid, TEXT_READ_CAP)?;
    Ok(bytes.filter(|bytes| similarity_eligible(bytes)))
}

fn list_tree_to_workdir_changes(
    sync: &gix::ThreadSafeRepository,
    repo: &gix::Repository,
    workdir: &Path,
    base_commit: Option<gix::ObjectId>,
    include_branch_commits: bool,
) -> Result<Vec<FileChangeStat>> {
    // 1. What the branch's commits changed: every path whose entry differs between the base
    //    and HEAD, with both entries. No blob is read and nothing is diffed here.
    let committed = if include_branch_commits {
        let head_id = repo.head_id().ok().map(|id| id.detach());
        changed_tree_entries(repo, base_commit, head_id)?
    } else {
        HashMap::new()
    };

    // 2. What `status` reports: staged, unstaged and non-ignored untracked paths.
    let mut status_paths: HashSet<String> = HashSet::new();
    let mut untracked_paths: HashSet<String> = HashSet::new();

    let status_platform = repo
        .status(gix::progress::Discard)
        .map_err(|e| CoreError::Git(format!("git status init failed: {e}")))?
        .untracked_files(gix::status::UntrackedFiles::Files)
        .index_worktree_submodules(SUBMODULES_NOT_OPENED);

    let iter = status_platform
        .into_iter(Vec::new())
        .map_err(|e| CoreError::Git(format!("git status iter failed: {e}")))?;

    for item in iter {
        let item = item.map_err(|e| CoreError::Git(format!("git status item: {e}")))?;
        match item {
            gix::status::Item::TreeIndex(change) => {
                use gix::diff::index::ChangeRef;
                match change {
                    ChangeRef::Addition { location, .. }
                    | ChangeRef::Deletion { location, .. }
                    | ChangeRef::Modification { location, .. } => {
                        status_paths.insert(location.to_str_lossy().into_owned());
                    }
                    ChangeRef::Rewrite {
                        source_location,
                        location,
                        ..
                    } => {
                        status_paths.insert(source_location.to_str_lossy().into_owned());
                        status_paths.insert(location.to_str_lossy().into_owned());
                    }
                }
            }
            gix::status::Item::IndexWorktree(iw) => {
                use gix::status::index_worktree::iter::Summary;
                let Some(summary) = iw.summary() else {
                    continue;
                };
                let path = iw.rela_path().to_str_lossy().into_owned();
                if matches!(summary, Summary::Added | Summary::IntentToAdd) {
                    untracked_paths.insert(path.clone());
                }
                status_paths.insert(path);
            }
        }
    }

    // Candidates are the paths of both sources, in path order.
    let candidate_paths: BTreeSet<&String> = committed.keys().chain(status_paths.iter()).collect();
    if candidate_paths.is_empty() {
        return Ok(Vec::new());
    }

    let base_tree = commit_tree_or_empty(repo, base_commit)?;
    // The base entry serves the pointer and the file at a path. The commits' tree diff has it
    // for the paths they touched; a path they did not touch is looked up.
    let candidates: Vec<Candidate> = candidate_paths
        .into_iter()
        .map(|path| Candidate {
            base: match committed.get(path) {
                Some((old, _)) => *old,
                None => base_tree
                    .lookup_entry_by_path(path)
                    .ok()
                    .flatten()
                    .map(|entry| (entry.mode(), entry.object_id())),
            },
            path: path.clone(),
        })
        .collect();
    // 3. What is on disk at each of them. The new side of every row is the file on disk, as
    //    it is there: not the index and not `HEAD`. This is one `lstat` per path, the first
    //    8 KiB of the file (is it binary?), and the whole file only where it has the size of
    //    the base's blob.
    let probes = parallel_map(sync, &candidates, |repo, candidate| {
        probe_candidate(repo, workdir, candidate)
    });

    // The pointer a submodule is at now is the one in the index: staged or committed.
    let index = repo
        .index_or_empty()
        .map_err(|e| CoreError::Git(format!("read index: {e}")))?;
    let mut pointers = SubmoduleChanges::new();

    let mut deleted: Vec<RemovedFile> = Vec::new();
    let mut added: Vec<ArrivedFile> = Vec::new();
    // Files at a path with a pointer change: kept out of rename detection (see the loop).
    let mut deleted_at_pointer: Vec<RemovedFile> = Vec::new();
    let mut added_at_pointer: Vec<ArrivedFile> = Vec::new();
    let mut rows: Vec<FileChangeStat> = Vec::new();

    for (candidate, probe) in candidates.into_iter().zip(probes) {
        let probe = probe?;
        let old_oid = candidate.base_file();
        let on_disk = probe.file.is_some();

        // A file on disk at the path means it is no submodule any more, staged or not.
        // Otherwise the pointer is the one in the index.
        let old_pointer = candidate.base.and_then(|(mode, id)| gitlink_id(mode, id));
        let new_pointer = if on_disk {
            None
        } else {
            index_gitlink(&index, &candidate.path)
        };
        let pointer = submodule_change(old_pointer, new_pointer);
        // A file that shares its path with a pointer change is listed as deleted or added
        // there, never as one end of a rename: the tree diff does not pair it either, and
        // both listings must give a path the same row.
        let at_pointer = pointer.is_some();
        if let Some(change) = pointer {
            pointers.push((candidate.path.clone(), change));
        }
        let path = candidate.path;

        match (old_oid, probe.file) {
            (None, None) => continue,
            (Some(old_oid), Some(_)) => {
                if probe.same_as_base {
                    // Net change back to base is empty (e.g. edited then reverted).
                    continue;
                }
                rows.push(FileChangeStat {
                    is_binary: probe.binary,
                    ..pending_row(path, None, FileChangeKind::Modified, Some(old_oid), None)
                });
            }
            (Some(oid), None) => {
                let entry = RemovedFile { path, oid };
                if at_pointer {
                    deleted_at_pointer.push(entry);
                } else {
                    deleted.push(entry);
                }
            }
            (None, Some((size, truncated))) => {
                let entry = ArrivedFile {
                    is_untracked: untracked_paths.contains(&path),
                    path,
                    size,
                    truncated,
                    binary: probe.binary,
                };
                if at_pointer {
                    added_at_pointer.push(entry);
                } else {
                    added.push(entry);
                }
            }
        }
    }

    // Rename detection between `deleted` and `added` (exact match first, then line Jaccard >= 50%).
    let mut matched_del = vec![false; deleted.len()];
    let mut matched_add = vec![false; added.len()];
    let renamed_row = |d: &RemovedFile, a: &ArrivedFile, similarity: u8| FileChangeStat {
        is_untracked: a.is_untracked,
        is_binary: a.binary,
        ..pending_row(
            a.path.clone(),
            Some(d.path.clone()),
            FileChangeKind::Renamed {
                from: d.path.clone(),
                similarity,
            },
            Some(d.oid),
            None,
        )
    };

    // Pass 1: exact content matches. Content is the same exactly when its blob id is, so a
    // deleted file is matched by the id it has, without being read; an added file is read
    // and hashed only when a deleted file has its size.
    let mut del_by_oid: HashMap<gix::ObjectId, Vec<usize>> = HashMap::new();
    let mut deleted_sizes: HashSet<u64> = HashSet::new();
    // An empty file and a file over the load cap are never one end of a rename. Matching
    // content has the same size, so checking the added side covers the deleted one.
    let can_match = |a: &ArrivedFile| !a.truncated && a.size > 0;
    if added.iter().any(can_match) {
        for (di, d) in deleted.iter().enumerate() {
            del_by_oid.entry(d.oid).or_default().push(di);
            deleted_sizes.insert(blob_size(repo, d.oid)?);
        }
    }
    for (ai, a) in added.iter().enumerate() {
        if del_by_oid.is_empty() {
            break;
        }
        if !can_match(a) || !deleted_sizes.contains(&a.size) {
            continue;
        }
        let Some(content_id) = disk_blob_id(repo, &workdir.join(&a.path))? else {
            continue;
        };
        if let Some(list) = del_by_oid.get_mut(&content_id)
            && let Some(di) = list.pop()
            && !matched_del[di]
        {
            matched_del[di] = true;
            matched_add[ai] = true;
            rows.push(renamed_row(&deleted[di], a, 100));
        }
    }

    // Pass 2: line-set similarity >= 50% for modified renames (bounded to avoid O(N^2) blowups).
    // Only here is content read whole, and only of files small enough to take part.
    if deleted.len() <= 200
        && added.len() <= 200
        && matched_del.contains(&false)
        && matched_add.contains(&false)
    {
        let mut del_bytes: Vec<Option<Vec<u8>>> = Vec::with_capacity(deleted.len());
        for (di, d) in deleted.iter().enumerate() {
            del_bytes.push(if matched_del[di] {
                None
            } else {
                similarity_blob(repo, d.oid)?
            });
        }
        let del_sets: Vec<Option<HashSet<&[u8]>>> = del_bytes
            .iter()
            .map(|bytes| bytes.as_deref().map(line_set))
            .collect();

        for (ai, a) in added.iter().enumerate() {
            if matched_add[ai]
                || a.truncated
                || a.size == 0
                || a.size as usize > MAX_RENAME_SIMILARITY_BYTES
            {
                continue;
            }
            let Some((new_bytes, _, false)) =
                read_workdir_bounded(&workdir.join(&a.path), TEXT_READ_CAP)?
            else {
                continue;
            };
            if !similarity_eligible(&new_bytes) {
                continue;
            }
            let new_set = line_set(&new_bytes);
            if new_set.is_empty() {
                continue;
            }

            let mut best: Option<(usize, u8)> = None;
            for (di, d_set_opt) in del_sets.iter().enumerate() {
                if matched_del[di] {
                    continue;
                }
                let Some(old_set) = d_set_opt else {
                    continue;
                };
                let sim = jaccard_percent(old_set, &new_set);
                if sim >= 50 && best.is_none_or(|(_, best_sim)| sim > best_sim) {
                    best = Some((di, sim));
                }
            }

            if let Some((di, sim)) = best {
                matched_del[di] = true;
                matched_add[ai] = true;
                rows.push(renamed_row(&deleted[di], a, sim));
            }
        }
    }

    // The files at a path with a pointer change join the unmatched ones.
    deleted.extend(deleted_at_pointer);
    added.extend(added_at_pointer);
    matched_del.resize(deleted.len(), false);
    matched_add.resize(added.len(), false);

    for (di, d) in deleted.into_iter().enumerate() {
        if !matched_del[di] {
            rows.push(deleted_file_row(d.path, d.oid));
        }
    }
    for (ai, a) in added.into_iter().enumerate() {
        if !matched_add[ai] {
            rows.push(FileChangeStat {
                is_untracked: a.is_untracked,
                is_binary: a.binary,
                ..pending_row(a.path, None, FileChangeKind::Added, None, None)
            });
        }
    }

    attach_submodule_changes(&mut rows, pointers);
    rows.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(rows)
}

/// One side of a row, as far as its stats need it.
#[derive(Default)]
struct StatSide {
    /// Whether there is a file on this side at all.
    present: bool,
    /// The content, unless the file is over the load cap.
    bytes: Option<Vec<u8>>,
    size: u64,
    truncated: bool,
    /// The blob id of the content. Unknown only for a file on disk that is over the load cap.
    oid: Option<gix::ObjectId>,
}

impl StatSide {
    fn blob(repo: &gix::Repository, oid: gix::ObjectId) -> Result<Self> {
        let (bytes, size, truncated) = read_blob_bounded(repo, oid, TEXT_READ_CAP)?;
        Ok(Self {
            present: true,
            bytes,
            size,
            truncated,
            oid: Some(oid),
        })
    }

    fn disk(repo: &gix::Repository, path: &Path) -> Result<Self> {
        let Some((bytes, size, truncated)) = read_workdir_bounded(path, TEXT_READ_CAP)? else {
            return Ok(Self::default());
        };
        let oid = if truncated {
            None
        } else {
            Some(blob_id_of(repo, &bytes)?)
        };
        Ok(Self {
            present: true,
            // The size of what was read, which is what the id is of. (A file over the load
            // cap is not read; its size is the one its metadata gave.)
            size: if truncated { size } else { bytes.len() as u64 },
            bytes: Some(bytes),
            truncated,
            oid,
        })
    }

    fn content(&self) -> &[u8] {
        self.bytes.as_deref().unwrap_or(&[])
    }

    /// The id for a [`StatsKey`]: empty for no file, `None` when the content has no known id.
    fn key_id(&self) -> Option<String> {
        match (self.present, self.oid) {
            (false, _) => Some(String::new()),
            (true, Some(oid)) => Some(oid.to_string()),
            (true, None) => None,
        }
    }
}

/// Whether the new side of `row` is the file on disk. A row says so itself: a listing that
/// includes the working tree names no blob for the new side, and a listing read from the
/// object database always does. (A deleted file has no new side in either.)
fn new_side_is_on_disk(row: &FileChangeStat) -> bool {
    row.new_oid.is_none() && row.kind != FileChangeKind::Deleted
}

/// Whether `row` is a rename whose two sides have the same content, in a listing that
/// includes the working tree. Such a row hashes the content itself (see `compute_row_stats`).
fn is_exact_working_tree_rename(row: &FileChangeStat, same_content: bool) -> bool {
    row.new_oid.is_none() && matches!(row.kind, FileChangeKind::Renamed { .. }) && same_content
}

/// Computes what a row's two sides say about it: line counts, sizes, flags and the hash of
/// the file's change. Reads both sides, each bounded by the load cap.
///
/// `net_diff_hash` keys stored review state, so for the same path and contents this must
/// return what it always returned:
/// - text on both sides: the hash of the line diff ([`compute_diff_stats`]);
/// - a binary side, or one over the load cap: SHA-256 over path and both contents, a side
///   over the cap counting as empty ([`hash_raw_pair`]);
/// - a rename with identical content found by a listing that includes the working tree: the
///   same raw hash, also for text. The tree diff of a committed listing hashes the (empty)
///   line diff of such a rename instead; both are kept as they were.
fn compute_row_stats(
    repo: &gix::Repository,
    workdir: &Path,
    row: &FileChangeStat,
) -> Result<ComputedStats> {
    let old = match parse_opt_oid(row.old_oid.as_deref()) {
        Some(oid) => StatSide::blob(repo, oid)?,
        None => StatSide::default(),
    };
    let new = match parse_opt_oid(row.new_oid.as_deref()) {
        Some(oid) => StatSide::blob(repo, oid)?,
        None if new_side_is_on_disk(row) => StatSide::disk(repo, &workdir.join(&row.path))?,
        None => StatSide::default(),
    };

    let truncated = old.truncated || new.truncated;
    let is_binary = is_binary_bytes(old.content()) || is_binary_bytes(new.content());
    // The same blob id is the same content. (A file on disk over the load cap has no id; it
    // is never one end of a rename.)
    let same_content = old.oid.is_some() && old.oid == new.oid;
    let exact_rename = is_exact_working_tree_rename(row, same_content);

    let (additions, deletions, file_hash) = if exact_rename || is_binary || truncated {
        (0, 0, hash_raw_pair(&row.path, old.content(), new.content()))
    } else {
        let old_text = String::from_utf8_lossy(old.content());
        let new_text = String::from_utf8_lossy(new.content());
        compute_diff_stats(&row.path, &old_text, &new_text)
    };

    let key = match (old.key_id(), new.key_id()) {
        (Some(old_oid), Some(new_oid)) => Some(StatsKey {
            path: row.path.clone(),
            old_oid,
            new_oid,
            exact_rename,
        }),
        _ => None,
    };
    Ok(ComputedStats {
        stats: FileStats {
            additions,
            deletions,
            is_binary,
            truncated,
            old_size: old.size,
            new_size: new.size,
            file_hash,
        },
        key,
    })
}

/// The [`StatsKey`] of a pending row, when the row itself names both sides: every row of a
/// listing read from the object database, and a deleted file. Reads nothing.
fn listed_stats_key(row: &FileChangeStat) -> Option<StatsKey> {
    if !row.stats_pending || new_side_is_on_disk(row) {
        return None;
    }
    Some(StatsKey {
        path: row.path.clone(),
        old_oid: row.old_oid.clone().unwrap_or_default(),
        new_oid: row.new_oid.clone().unwrap_or_default(),
        // Never one: such a rename has its new side on disk.
        exact_rename: false,
    })
}

/// The [`StatsKey`] of a pending row, reading and hashing the file on disk where the new side
/// is one. `None` when that file is over the load cap: its content has no id.
fn row_stats_key(
    repo: &gix::Repository,
    workdir: &Path,
    row: &FileChangeStat,
) -> Result<Option<StatsKey>> {
    if !row.stats_pending {
        return Ok(None);
    }
    if !new_side_is_on_disk(row) {
        return Ok(listed_stats_key(row));
    }
    let new = StatSide::disk(repo, &workdir.join(&row.path))?;
    let Some(new_oid) = new.key_id() else {
        return Ok(None);
    };
    let old_oid = row.old_oid.clone().unwrap_or_default();
    let same_content = new.present && !old_oid.is_empty() && old_oid == new_oid;
    Ok(Some(StatsKey {
        path: row.path.clone(),
        exact_rename: is_exact_working_tree_rename(row, same_content),
        old_oid,
        new_oid,
    }))
}

/// The row of a file that exists on the new side only.
fn added_file_row(path: String, new_oid: gix::ObjectId) -> FileChangeStat {
    pending_row(path, None, FileChangeKind::Added, None, Some(new_oid))
}

/// The row of a file that exists on the old side only.
fn deleted_file_row(path: String, old_oid: gix::ObjectId) -> FileChangeStat {
    pending_row(path, None, FileChangeKind::Deleted, Some(old_oid), None)
}

fn commit_tree_or_empty<'a>(
    repo: &'a gix::Repository,
    commit_id: Option<gix::ObjectId>,
) -> Result<gix::Tree<'a>> {
    match commit_id {
        Some(id) => {
            let commit = repo
                .find_commit(id)
                .map_err(|e| CoreError::Git(format!("find commit {id}: {e}")))?;
            commit
                .tree()
                .map_err(|e| CoreError::Git(format!("commit tree {id}: {e}")))
        }
        None => Ok(repo.empty_tree()),
    }
}

fn read_tree_path_bounded(
    repo: &gix::Repository,
    commit_id: Option<gix::ObjectId>,
    path: &str,
    cap: ReadCap,
) -> Result<(Option<Vec<u8>>, u64, bool)> {
    let tree = commit_tree_or_empty(repo, commit_id)?;
    let (_, bytes, sz, trunc) = read_tree_entry_bounded(repo, &tree, path, cap)?;
    Ok((bytes, sz, trunc))
}

type BoundedTreeEntry = (Option<gix::ObjectId>, Option<Vec<u8>>, u64, bool);

fn read_tree_entry_bounded(
    repo: &gix::Repository,
    tree: &gix::Tree<'_>,
    path: &str,
    cap: ReadCap,
) -> Result<BoundedTreeEntry> {
    let entry = tree.lookup_entry_by_path(path).ok().flatten();
    read_entry_bounded(repo, entry.as_ref(), cap)
}

/// Reads the blob of a tree entry that was already looked up. An entry that is no file (a
/// directory or a submodule pointer) reads as absent, like a path with no entry.
fn read_entry_bounded(
    repo: &gix::Repository,
    entry: Option<&gix::object::tree::Entry<'_>>,
    cap: ReadCap,
) -> Result<BoundedTreeEntry> {
    let Some(entry) = entry.filter(|entry| is_file_entry(entry.mode())) else {
        return Ok((None, None, 0, false));
    };
    let oid = entry.object_id();
    let (bytes, sz, trunc) = read_blob_bounded(repo, oid, cap)?;
    Ok((Some(oid), bytes, sz, trunc))
}

/// How much of a file one read may take: `None` reads it whole.
type ReadCap = Option<usize>;

/// The cap of a read that is about a file's text and nothing else: its stats, the symbols of
/// a snapshot, a file the assistant reads.
const TEXT_READ_CAP: ReadCap = Some(MAX_FILE_BYTES);

fn text_read_cap(allow_large: bool) -> ReadCap {
    (!allow_large).then_some(MAX_FILE_BYTES)
}

/// The cap of a read for the main pane. A file the preview shows as a picture (a raster image
/// or an SVG, by its path) is read up to the largest image a preview decodes, so that it is
/// shown without "Load anyway"; any other file up to the load limit. Stats are never read this
/// way: what a row hashes to must not depend on it.
fn display_read_cap(path: &str, allow_large: bool) -> ReadCap {
    if allow_large {
        return None;
    }
    let picture = preview::classify(path, None).is_some_and(PreviewKind::is_picture);
    Some(if picture {
        MAX_IMAGE_PREVIEW_BYTES
    } else {
        MAX_FILE_BYTES
    })
}

/// Whether a side that was too large to read is binary, as far as can be told without reading
/// it: a raster image by its path, or a file on disk whose first bytes are binary. A blob over
/// the cap is not read at all, so of any other one this cannot be told.
fn unread_side_is_binary(path: &str, disk: Option<&Path>) -> bool {
    matches!(preview::classify(path, None), Some(PreviewKind::Image(_)))
        || disk.is_some_and(sniff_binary)
}

/// Whether text that was read whole is over the load limit: read past it for a preview, it
/// is still not diffed or highlighted without "Load anyway".
fn text_over_limit(bytes: Option<&[u8]>, allow_large: bool) -> bool {
    !allow_large && bytes.is_some_and(|b| b.len() > MAX_FILE_BYTES)
}

fn read_blob_bounded(
    repo: &gix::Repository,
    oid: gix::ObjectId,
    cap: ReadCap,
) -> Result<(Option<Vec<u8>>, u64, bool)> {
    let header = repo
        .find_header(oid)
        .map_err(|e| CoreError::Git(format!("find header {oid}: {e}")))?;
    let size = header.size();
    if cap.is_some_and(|cap| size as usize > cap) {
        return Ok((None, size, true));
    }
    let mut blob = repo
        .find_blob(oid)
        .map_err(|e| CoreError::Git(format!("find blob {oid}: {e}")))?;
    Ok((Some(blob.take_data()), size, false))
}

pub(crate) fn read_workdir_bounded(
    path: &Path,
    cap: ReadCap,
) -> Result<Option<(Vec<u8>, u64, bool)>> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if is_no_file_error(&e) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if meta.is_dir() {
        return Ok(None);
    }
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path)?;
        let bytes = target.to_string_lossy().into_owned().into_bytes();
        let sz = bytes.len() as u64;
        return Ok(Some((bytes, sz, false)));
    }
    let size = meta.len();
    if cap.is_some_and(|cap| size as usize > cap) {
        return Ok(Some((Vec::new(), size, true)));
    }
    let mut file = File::open(path)?;
    let mut buf = Vec::with_capacity((size as usize).min(cap.unwrap_or(MAX_FILE_BYTES)));
    file.read_to_end(&mut buf)?;
    Ok(Some((buf, size, false)))
}

/// `path` without `..`, which would stay in every path that is made from it and shown: the
/// folder of `--repo ../..` is the one it leads to. Any other path is taken as it is written.
fn without_parent_parts(path: &Path) -> Cow<'_, Path> {
    let is_up = |part| part == std::path::Component::ParentDir;
    if !path.components().any(is_up) {
        return Cow::Borrowed(path);
    }
    // Windows takes `..` out by the text alone, and its canonical paths are not ones to show.
    let plain = match cfg!(windows) {
        true => std::path::absolute(path),
        false => path.canonicalize(),
    };
    plain.map_or(Cow::Borrowed(path), Cow::Owned)
}

/// How much of a file decides whether it is binary.
const BINARY_SNIFF_BYTES: usize = 8192;

/// Returns `true` if `bytes` contains a NUL byte within its first 8 KiB (standard Git heuristic).
pub fn is_binary_bytes(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(BINARY_SNIFF_BYTES)];
    sample.contains(&0)
}

fn parse_opt_oid(oid: Option<&str>) -> Option<gix::ObjectId> {
    oid.and_then(|s| gix::ObjectId::from_hex(s.as_bytes()).ok())
}

fn hash_raw_pair(path: &str, old: &[u8], new: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(path.as_bytes());
    h.update(b"\0");
    h.update(old);
    h.update(b"\0");
    h.update(new);
    hex::encode(h.finalize())
}

fn line_set(bytes: &[u8]) -> HashSet<&[u8]> {
    bytes
        .split(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
        .filter(|l| !l.is_empty())
        .collect()
}

fn jaccard_percent(a: &HashSet<&[u8]>, b: &HashSet<&[u8]>) -> u8 {
    let inter = a.intersection(b).count();
    let union = a.len() + b.len() - inter;
    if union == 0 {
        return 0;
    }
    ((inter * 100) / union).min(100) as u8
}

/// Directory-tree node for optional tree view mode (`Triage Groups <-> Directory Tree <-> Flat`).
#[derive(Clone, Debug, Default)]
pub struct DirTreeNode {
    pub name: String,
    pub children: BTreeMap<String, DirTreeNode>,
    pub file_indices: Vec<usize>,
}

/// Builds a hierarchical directory tree from a slice of file paths.
pub fn build_directory_tree(paths: &[&str]) -> DirTreeNode {
    let mut root = DirTreeNode::default();
    for (idx, path) in paths.iter().enumerate() {
        let parts: Vec<&str> = path.split('/').collect();
        let mut node = &mut root;
        for dir in &parts[..parts.len().saturating_sub(1)] {
            node = node
                .children
                .entry((*dir).to_string())
                .or_insert_with(|| DirTreeNode {
                    name: (*dir).to_string(),
                    ..Default::default()
                });
        }
        node.file_indices.push(idx);
    }
    root
}

/// One flattened row produced from a hierarchical collapsible directory tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlatTreeRow {
    Dir {
        /// Canonical repo-relative directory path (e.g. `"crates/glintdiff-core/src"`).
        dir_path: String,
        /// Display label (compacted when single-child directory compaction is enabled).
        display_name: String,
        /// Nesting depth (0 for top-level entries).
        depth: usize,
        /// Whether this folder is currently collapsed.
        is_collapsed: bool,
        /// Whether any descendant file is changed in the active diff target.
        has_changes: bool,
        /// Total descendant file count under this directory.
        file_count: usize,
        /// Immediate parent directory path (if nested), for Vim `h` jump-to-parent.
        parent_dir: Option<String>,
    },
    File {
        /// Canonical repo-relative file path.
        path: String,
        /// Basename displayed in the tree row.
        name: String,
        /// Original index into the input `paths` slice.
        file_index: usize,
        /// Nesting depth (0 for root-level files).
        depth: usize,
        /// Immediate parent directory path (if nested), for Vim `h` jump-to-parent.
        parent_dir: Option<String>,
    },
}

/// Flattens a slice of repo-relative paths into a folders-first, deterministic, collapsible
/// explorer tree with optional single-child directory compaction and dirty-folder propagation.
pub fn flatten_directory_tree(
    paths: &[&str],
    collapsed_dirs: &HashSet<String>,
    changed_paths: &HashSet<&str>,
    compact_single_child: bool,
) -> Vec<FlatTreeRow> {
    let root = build_directory_tree(paths);
    let mut out = Vec::new();
    emit_tree_children(
        &root,
        paths,
        None,
        0,
        collapsed_dirs,
        changed_paths,
        compact_single_child,
        &mut out,
    );
    out
}

#[allow(clippy::too_many_arguments)]
fn emit_tree_children(
    node: &DirTreeNode,
    paths: &[&str],
    parent_dir: Option<&str>,
    depth: usize,
    collapsed_dirs: &HashSet<String>,
    changed_paths: &HashSet<&str>,
    compact_single_child: bool,
    out: &mut Vec<FlatTreeRow>,
) {
    // 1. Folders first (BTreeMap guarantees deterministic alphabetical order).
    for child in node.children.values() {
        let mut cur = child;
        let mut display_parts = vec![cur.name.as_str()];
        let mut dir_path = match parent_dir {
            Some(p) => format!("{p}/{}", cur.name),
            None => cur.name.clone(),
        };

        if compact_single_child {
            while cur.file_indices.is_empty() && cur.children.len() == 1 {
                let next = cur.children.values().next().expect("single child");
                display_parts.push(next.name.as_str());
                dir_path = format!("{dir_path}/{}", next.name);
                cur = next;
            }
        }

        let (file_count, has_changes) = dir_subtree_stats(cur, paths, changed_paths);
        let is_collapsed = collapsed_dirs.contains(&dir_path);

        out.push(FlatTreeRow::Dir {
            dir_path: dir_path.clone(),
            display_name: display_parts.join("/"),
            depth,
            is_collapsed,
            has_changes,
            file_count,
            parent_dir: parent_dir.map(ToString::to_string),
        });

        if !is_collapsed {
            emit_tree_children(
                cur,
                paths,
                Some(&dir_path),
                depth + 1,
                collapsed_dirs,
                changed_paths,
                compact_single_child,
                out,
            );
        }
    }

    // 2. Files sorted deterministically by basename.
    let mut files: Vec<(usize, &str, &str)> = node
        .file_indices
        .iter()
        .copied()
        .map(|idx| {
            let full = paths[idx];
            let name = full.rsplit('/').next().unwrap_or(full);
            (idx, full, name)
        })
        .collect();
    files.sort_by(|a, b| a.2.cmp(b.2).then_with(|| a.1.cmp(b.1)));

    for (file_index, full, name) in files {
        out.push(FlatTreeRow::File {
            path: full.to_string(),
            name: name.to_string(),
            file_index,
            depth,
            parent_dir: parent_dir.map(ToString::to_string),
        });
    }
}

fn dir_subtree_stats(
    node: &DirTreeNode,
    paths: &[&str],
    changed_paths: &HashSet<&str>,
) -> (usize, bool) {
    let mut count = node.file_indices.len();
    let mut dirty = node
        .file_indices
        .iter()
        .any(|&idx| changed_paths.contains(paths[idx]));
    for child in node.children.values() {
        let (c, d) = dir_subtree_stats(child, paths, changed_paths);
        count += c;
        dirty |= d;
    }
    (count, dirty)
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    #[test]
    fn single_commit_label_shortens_a_rev_to_eight_characters() {
        let label = |rev: &str| DiffTarget::SingleCommit { rev: rev.into() }.label();
        assert_eq!(label("0123456789abcdef"), "Commit 01234567");
        assert_eq!(label("HEAD~1"), "Commit HEAD~1");
        // The eighth byte falls inside `é`: the cut is by character, never mid-character.
        assert_eq!(label("abcdefgé-tag"), "Commit abcdefgé");
        assert_eq!(label("ブランチ/機能/長い名前"), "Commit ブランチ/機能/");
    }

    #[test]
    fn two_comparisons_of_one_commit_are_different_reviews_when_their_names_differ() {
        let range = |name: Option<&str>| DiffTarget::Range {
            base: "main".into(),
            head: "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".into(),
            name: name.map(str::to_string),
            part: crate::review_scope::RangePart::All,
        };
        assert!(
            range(Some("HEAD@deadbeef (worktree a)"))
                .same_review(&range(Some("HEAD@deadbeef (worktree a)")))
        );
        assert!(
            !range(Some("HEAD@deadbeef (worktree a)"))
                .same_review(&range(Some("HEAD@deadbeef (worktree b)")))
        );
        assert!(!range(None).same_review(&range(Some("named"))));
        assert!(DiffTarget::BranchAndWorkingTree.same_review(&DiffTarget::CommittedOnly));
        assert!(
            !DiffTarget::BranchAndWorkingTree.same_review(&range(None)),
            "a checked-out mode and a range are different reviews"
        );
    }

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

    /// Gives the folder `dir` a time of long ago, and says whether anything was made or removed
    /// in it since. A time taken from the clock could be the very one a write gives it.
    fn folder_watch(dir: &Path) -> impl Fn() -> bool {
        let long_ago = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let mut options = std::fs::OpenOptions::new();
        #[cfg(unix)]
        options.read(true);
        #[cfg(windows)]
        {
            // FILE_FLAG_BACKUP_SEMANTICS, without which Windows opens no folder.
            std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x0200_0000);
            options.write(true);
        }
        options.open(dir).unwrap().set_modified(long_ago).unwrap();
        let dir = dir.to_path_buf();
        move || std::fs::metadata(&dir).unwrap().modified().unwrap() != long_ago
    }

    /// The two tests below rely on that: what `gix` writes is gone again when it has its answer.
    #[test]
    fn a_folder_watch_sees_a_file_that_was_removed_again() {
        let dir = tempfile::tempdir().unwrap();
        let written = folder_watch(dir.path());
        assert!(!written());
        std::fs::write(dir.path().join("probe"), "").unwrap();
        std::fs::remove_file(dir.path().join("probe")).unwrap();
        assert!(written());
    }

    /// Nothing is written to the working tree to learn what its file system can do, which is
    /// what `gix` does in a repository of another user.
    #[test]
    fn line_endings_are_looked_at_without_a_write_in_a_repository_of_another_user() {
        let dir = tempfile::tempdir().unwrap();
        run_git(dir.path(), &["init", "-b", "main"]);
        std::fs::write(dir.path().join("a.sh"), "one\ntwo\n").unwrap();
        run_git(dir.path(), &["add", "a.sh"]);
        run_git(dir.path(), &["commit", "-m", "init"]);
        std::fs::write(dir.path().join("a.sh"), "one\r\ntwo\r\n").unwrap();

        let not_ours = gix::open::Options::default().with_enforced_trust(gix::sec::Trust::Reduced);
        let repo = gix::open_opts(dir.path(), not_ours).unwrap();
        let tree = repo.head_tree().unwrap();
        let entry = tree.lookup_entry_by_path("a.sh").unwrap().unwrap();
        let candidate = Candidate {
            path: "a.sh".to_string(),
            base: Some((entry.mode(), entry.object_id())),
        };
        let written = folder_watch(dir.path());
        assert!(only_disk_has_crlf(&repo, &dir.path().join("a.sh"), &candidate).unwrap());
        assert!(!written(), "something was written next to the file");
    }

    /// Nor are the changes listed with one, whatever the repository says about links and whether
    /// or not the reader's own configuration or environment (`GIT_EDITOR`) has a `[core]` too.
    #[test]
    fn changes_are_listed_without_a_write_in_a_repository_of_another_user() {
        for links in [None, Some("true"), Some("false")] {
            let dir = tempfile::tempdir().unwrap();
            run_git(dir.path(), &["init", "-b", "main"]);
            std::fs::write(dir.path().join("a.rs"), "one\n").unwrap();
            run_git(dir.path(), &["add", "a.rs"]);
            run_git(dir.path(), &["commit", "-m", "init"]);
            std::fs::write(dir.path().join("a.rs"), "two\n").unwrap();
            std::fs::write(dir.path().join("b.rs"), "new\n").unwrap();
            if let Some(links) = links {
                run_git(dir.path(), &["config", "core.symlinks", links]);
            }

            for own_core in [None, Some("core.editor=true")] {
                let case = format!("core.symlinks {links:?}, a [core] of the reader {own_core:?}");
                // Isolated: nothing of the machine the test runs on is read.
                let not_ours = gix::open::Options::isolated()
                    .with_enforced_trust(gix::sec::Trust::Reduced)
                    .config_overrides(own_core);
                let repo = gix::open_opts(dir.path(), not_ours).unwrap();
                let git = GitRepository::of(repo, dir.path()).unwrap();
                let target = DiffTarget::UncommittedOnly;
                let written = folder_watch(dir.path());
                let ctx = git.resolve_context(None, None, None).unwrap();
                let rows = git.list_changes(&ctx, &target, None).unwrap();
                let paths: Vec<&str> = rows.iter().map(|row| row.path.as_str()).collect();
                assert_eq!(paths, ["a.rs", "b.rs"], "{case}");
                git.list_repo_files(&ctx, &target).unwrap();
                assert!(!written(), "{case}: something was written");

                // What the repository says of itself is still what is gone by.
                let links_work = git.repo.to_thread_local().filesystem_options().unwrap();
                let expected = links.map_or(!cfg!(windows), |links| links == "true");
                assert_eq!(links_work.symlink, expected, "{case}");
            }
        }
    }

    /// Submodule pointers are index entries of mode 160000 naming a commit of another
    /// repository. These two ids exist nowhere, as for a submodule that is not checked out:
    /// a listing that tried to read one would fail.
    const FIRST_POINTER: &str = "1111111111111111111111111111111111111111";
    const SECOND_POINTER: &str = "2222222222222222222222222222222222222222";

    fn gitlink(repo_dir: &Path, path: &str, id: &str) {
        let info = format!("160000,{id},{path}");
        run_git(repo_dir, &["update-index", "--add", "--cacheinfo", &info]);
    }

    fn pointer(old: Option<&str>, new: Option<&str>) -> SubmoduleChange {
        SubmoduleChange {
            old_commit: old.map(str::to_string),
            new_commit: new.map(str::to_string),
        }
    }

    /// Path, badge and pointer sentence of every row.
    fn described(rows: &[FileChangeStat]) -> Vec<(&str, &str, Option<String>)> {
        rows.iter()
            .map(|c| (c.path.as_str(), c.kind.badge(), c.submodule_summary()))
            .collect()
    }

    #[test]
    fn lists_changes_when_submodule_pointers_are_added_bumped_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path();

        run_git(repo_dir, &["init", "-b", "main"]);
        std::fs::write(repo_dir.join("lib.rs"), "pub fn one() -> u8 {\n    1\n}\n").unwrap();
        run_git(repo_dir, &["add", "lib.rs"]);
        gitlink(repo_dir, "vendor/bumped", FIRST_POINTER);
        gitlink(repo_dir, "vendor/removed", FIRST_POINTER);
        run_git(repo_dir, &["commit", "-m", "init"]);

        run_git(repo_dir, &["checkout", "-b", "feat/submodules"]);
        std::fs::write(repo_dir.join("lib.rs"), "pub fn one() -> u8 {\n    2\n}\n").unwrap();
        run_git(repo_dir, &["add", "lib.rs"]);
        gitlink(repo_dir, "vendor/bumped", SECOND_POINTER);
        gitlink(repo_dir, "vendor/added", FIRST_POINTER);
        run_git(
            repo_dir,
            &["update-index", "--force-remove", "vendor/removed"],
        );
        run_git(repo_dir, &["commit", "-m", "bump submodules"]);

        let git_repo = GitRepository::discover(repo_dir).unwrap();
        let ctx = git_repo.resolve_context(None, None, None).unwrap();

        // One row per submodule beside the file change, each with its two commit ids.
        let expected = vec![
            ("lib.rs", "M", None),
            (
                "vendor/added",
                "S",
                Some("submodule added at 1111111".to_string()),
            ),
            (
                "vendor/bumped",
                "S",
                Some("submodule bumped 1111111..2222222".to_string()),
            ),
            (
                "vendor/removed",
                "S",
                Some("submodule removed (was 1111111)".to_string()),
            ),
        ];
        let committed = git_repo
            .list_changes(&ctx, &DiffTarget::CommittedOnly, None)
            .unwrap();
        assert_eq!(described(&committed), expected);
        assert_eq!((committed[0].additions, committed[0].deletions), (1, 1));
        let row = |path: &str| committed.iter().find(|c| c.path == path).unwrap();
        assert_eq!(
            row("vendor/added").submodule,
            Some(pointer(None, Some(FIRST_POINTER)))
        );
        assert_eq!(
            row("vendor/bumped").submodule,
            Some(pointer(Some(FIRST_POINTER), Some(SECOND_POINTER)))
        );
        assert_eq!(
            row("vendor/removed").submodule,
            Some(pointer(Some(FIRST_POINTER), None))
        );
        // A pointer row is the two ids and nothing else: no blob, no size, no line stats.
        let bumped = row("vendor/bumped");
        assert_eq!(
            bumped,
            &FileChangeStat {
                path: "vendor/bumped".to_string(),
                kind: FileChangeKind::Submodule,
                net_diff_hash: bumped.net_diff_hash.clone(),
                submodule: bumped.submodule.clone(),
                ..Default::default()
            }
        );

        let head = ctx.head_oid.clone().unwrap();
        let single = git_repo
            .list_changes(&ctx, &DiffTarget::SingleCommit { rev: head }, None)
            .unwrap();
        assert_eq!(single, committed);

        // A range between two revisions (a pull request opened by number) is listed the same
        // way, from a context whose head is not `HEAD`.
        run_git(repo_dir, &["checkout", "main"]);
        let range_ctx = git_repo
            .resolve_range_context(None, "main", "feat/submodules", "range", None)
            .unwrap();
        let range = DiffTarget::Range {
            base: "main".to_string(),
            head: "feat/submodules".to_string(),
            name: None,
            part: crate::review_scope::RangePart::All,
        };
        let ranged = git_repo.list_changes(&range_ctx, &range, None).unwrap();
        assert_eq!(ranged, committed);
        run_git(repo_dir, &["checkout", "feat/submodules"]);

        // The default mode compares the base with the index for pointers: the same rows.
        let with_tree = git_repo
            .list_changes(&ctx, &DiffTarget::BranchAndWorkingTree, None)
            .unwrap();
        assert_eq!(described(&with_tree), expected);
        assert_eq!(
            with_tree
                .iter()
                .map(|c| &c.net_diff_hash)
                .collect::<Vec<_>>(),
            committed
                .iter()
                .map(|c| &c.net_diff_hash)
                .collect::<Vec<_>>(),
            "a row keeps its review state between the committed and the default mode"
        );
        // Nothing is uncommitted.
        let uncommitted = git_repo
            .list_changes(&ctx, &DiffTarget::UncommittedOnly, None)
            .unwrap();
        assert_eq!(described(&uncommitted), []);

        // Focusing a pointer row reads no blob, in any mode: both sides come back empty.
        for target in [DiffTarget::CommittedOnly, DiffTarget::BranchAndWorkingTree] {
            let blobs = git_repo
                .load_file_blobs(&ctx, &target, bumped, false, None)
                .unwrap();
            assert!(blobs.old_bytes.is_none() && blobs.new_bytes.is_none());
            assert_eq!((blobs.old_size, blobs.new_size), (0, 0));
            assert!(!blobs.is_binary && !blobs.truncated);
        }
        // A pointer is not a file of either side of the review.
        let files = git_repo
            .list_snapshot_files(
                &ctx,
                &DiffTarget::BranchAndWorkingTree,
                crate::store::DiffSide::New,
                &with_tree,
            )
            .unwrap();
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["lib.rs"]);
    }

    /// The hash keys reviewed and stale state in every review database: these digests must
    /// never change. Each is SHA-256 of the documented input, computed independently.
    #[test]
    fn submodule_hashes_are_stable_and_file_hashes_are_untouched() {
        let hash = |path: &str, old: Option<&str>, new: Option<&str>| {
            submodule_row(path.to_string(), pointer(old, new)).net_diff_hash
        };
        assert_eq!(
            hash("vendor/bumped", Some(FIRST_POINTER), Some(SECOND_POINTER)),
            "aeb82b9772326353ae88b9ccc33cda17fe908083ee205a76009b8f496daf87e1"
        );
        assert_eq!(
            hash("vendor/added", None, Some(FIRST_POINTER)),
            "207932b93a9fd8daffb465f04d74ba70b11638c1ba6f9d1a16981804f56a2618"
        );
        assert_eq!(
            hash("vendor/removed", Some(FIRST_POINTER), None),
            "3b672ec18178fd6b5bce351d3c31c0e31e4cce8966bd855591a23da74c5e78e0"
        );

        // A file row hashes as it always did: the path, then its removed and added lines.
        let (_, _, file_hash) = compute_diff_stats(
            "lib.rs",
            "pub fn one() -> u8 {\n    1\n}\n",
            "pub fn one() -> u8 {\n    2\n}\n",
        );
        assert_eq!(
            file_hash,
            "78e1b14785cacab664b49d8cd37ed99e804fe575e8b7733593ea24a1ef28bc81"
        );
        // With no pointer change to attach, a listing leaves its rows as they are.
        let file_row = FileChangeStat {
            path: "lib.rs".to_string(),
            net_diff_hash: file_hash,
            ..Default::default()
        };
        let mut rows = vec![file_row.clone()];
        attach_submodule_changes(&mut rows, SubmoduleChanges::new());
        assert_eq!(rows, [file_row]);

        // A file row that shares its path with a pointer hashes both halves.
        let (_, _, deleted_hash) = compute_diff_stats("tool", "#!/bin/sh\n", "");
        assert_eq!(
            deleted_hash,
            "492042f6a23cc0cd7f9d11bda20a21f0387f62f983fea3d86825a584c0bcbefd"
        );
        let mut rows = vec![FileChangeStat {
            path: "tool".to_string(),
            kind: FileChangeKind::Deleted,
            net_diff_hash: deleted_hash,
            ..Default::default()
        }];
        let change = pointer(None, Some(FIRST_POINTER));
        attach_submodule_changes(&mut rows, vec![("tool".to_string(), change.clone())]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, FileChangeKind::Deleted);
        assert_eq!(rows[0].submodule, Some(change));
        assert_eq!(
            rows[0].net_diff_hash,
            "bf7bff1de75a7383f8106407c1d63b615187f4225bfb7b468ab4279dd36023a8"
        );
    }

    #[test]
    fn submodule_change_sentences_name_what_happened_with_short_ids() {
        let bumped = pointer(Some(FIRST_POINTER), Some(SECOND_POINTER));
        assert_eq!(bumped.action(), SubmoduleAction::Bumped);
        assert_eq!(bumped.summary(), "submodule bumped 1111111..2222222");
        assert_eq!(bumped.compact(), "1111111..2222222");
        assert_eq!(bumped.compact_short(), "..2222222");
        assert_eq!(
            bumped.detail_rows("vendor/dep"),
            [
                ("Submodule", "vendor/dep".to_string()),
                ("Was", FIRST_POINTER.to_string()),
                ("Now", SECOND_POINTER.to_string()),
            ]
        );

        let added = pointer(None, Some(FIRST_POINTER));
        assert_eq!(added.action(), SubmoduleAction::Added);
        assert_eq!(added.summary(), "submodule added at 1111111");
        assert_eq!(added.compact(), "+1111111");
        assert_eq!(added.compact_short(), "+1111111");
        assert_eq!(added.detail_rows("dep")[1].1, "not a submodule");

        let removed = pointer(Some(SECOND_POINTER), None);
        assert_eq!(removed.action(), SubmoduleAction::Removed);
        assert_eq!(removed.summary(), "submodule removed (was 2222222)");
        assert_eq!(removed.compact(), "-2222222");
        assert_eq!(removed.detail_rows("dep")[2].1, "not a submodule");

        // An id shorter than the abbreviation is shown whole.
        assert_eq!(SubmoduleChange::short_id("abc"), "abc");
    }

    /// A path is one row. When it changes between a file and a submodule, the row is the
    /// file's (deleted or added, with its lines) and carries the pointer as its other half.
    #[test]
    fn a_path_that_changes_between_a_file_and_a_submodule_is_one_row_with_both_halves() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path();

        run_git(repo_dir, &["init", "-b", "main"]);
        std::fs::write(repo_dir.join("tool"), "#!/bin/sh\n").unwrap();
        run_git(repo_dir, &["add", "tool"]);
        gitlink(repo_dir, "vendor/was", FIRST_POINTER);
        run_git(repo_dir, &["commit", "-m", "init"]);

        run_git(repo_dir, &["checkout", "-b", "feat/swap"]);
        // The file becomes a submodule.
        std::fs::remove_file(repo_dir.join("tool")).unwrap();
        run_git(repo_dir, &["update-index", "--force-remove", "tool"]);
        gitlink(repo_dir, "tool", FIRST_POINTER);
        // The submodule becomes a file.
        run_git(repo_dir, &["update-index", "--force-remove", "vendor/was"]);
        std::fs::create_dir_all(repo_dir.join("vendor")).unwrap();
        std::fs::write(repo_dir.join("vendor/was"), "now a file\nof two lines\n").unwrap();
        run_git(repo_dir, &["add", "vendor/was"]);
        run_git(repo_dir, &["commit", "-m", "swap"]);

        let git_repo = GitRepository::discover(repo_dir).unwrap();
        let ctx = git_repo.resolve_context(None, None, None).unwrap();
        let expected = vec![
            (
                "tool",
                "D",
                Some("file deleted, submodule added at 1111111".to_string()),
            ),
            (
                "vendor/was",
                "A",
                Some("file added, submodule removed (was 1111111)".to_string()),
            ),
        ];

        let committed = git_repo
            .list_changes(&ctx, &DiffTarget::CommittedOnly, None)
            .unwrap();
        assert_eq!(described(&committed), expected);
        let (tool, was) = (&committed[0], &committed[1]);
        // The file half is a file row like any other: its lines are counted and readable.
        assert_eq!((tool.additions, tool.deletions), (0, 1));
        assert_eq!((was.additions, was.deletions), (2, 0));
        assert!(!tool.is_submodule() && !was.is_submodule());
        assert_eq!(tool.submodule, Some(pointer(None, Some(FIRST_POINTER))));
        assert_eq!(was.submodule, Some(pointer(Some(FIRST_POINTER), None)));
        // The hash of the row covers both halves: it is not the hash the deleted file has by
        // itself, which would leave the row reviewed when the pointer moves.
        let (_, _, file_half) = compute_diff_stats("tool", "#!/bin/sh\n", "");
        assert_ne!(tool.net_diff_hash, file_half);
        assert_eq!(
            tool.net_diff_hash,
            submodule_hash("tool", tool.submodule.as_ref().unwrap(), Some(&file_half))
        );
        assert_eq!(
            tool.net_diff_hash,
            "bf7bff1de75a7383f8106407c1d63b615187f4225bfb7b468ab4279dd36023a8"
        );
        let blobs = git_repo
            .load_file_blobs(&ctx, &DiffTarget::CommittedOnly, tool, false, None)
            .unwrap();
        assert_eq!(blobs.old_text, "#!/bin/sh\n");
        assert!(blobs.new_bytes.is_none());
        let blobs = git_repo
            .load_file_blobs(&ctx, &DiffTarget::CommittedOnly, was, false, None)
            .unwrap();
        assert!(blobs.old_bytes.is_none());
        assert_eq!(blobs.new_text, "now a file\nof two lines\n");

        // The default mode lists the same two rows, with the same review state.
        let with_tree = git_repo
            .list_changes(&ctx, &DiffTarget::BranchAndWorkingTree, None)
            .unwrap();
        assert_eq!(described(&with_tree), expected);
        for (a, b) in with_tree.iter().zip(&committed) {
            assert_eq!(a.net_diff_hash, b.net_diff_hash, "{}", a.path);
            assert_eq!((a.additions, a.deletions), (b.additions, b.deletions));
        }
        let blobs = git_repo
            .load_file_blobs(
                &ctx,
                &DiffTarget::BranchAndWorkingTree,
                &with_tree[1],
                false,
                None,
            )
            .unwrap();
        assert_eq!(blobs.new_text, "now a file\nof two lines\n");

        // When the pointer that replaced the file moves again, the row's hash moves with it.
        gitlink(repo_dir, "tool", SECOND_POINTER);
        let moved = git_repo
            .list_changes(&ctx, &DiffTarget::BranchAndWorkingTree, None)
            .unwrap();
        assert_eq!(
            moved[0].submodule_summary().as_deref(),
            Some("file deleted, submodule added at 2222222")
        );
        assert_ne!(moved[0].net_diff_hash, tool.net_diff_hash);
        assert_eq!(moved[1].net_diff_hash, was.net_diff_hash);
    }

    /// In the working-tree modes the pointer a submodule is at is the one in the index, so a
    /// staged move shows before it is committed.
    #[test]
    fn a_staged_submodule_pointer_is_listed_from_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path();

        run_git(repo_dir, &["init", "-b", "main"]);
        std::fs::write(repo_dir.join("lib.rs"), "pub fn one() {}\n").unwrap();
        run_git(repo_dir, &["add", "lib.rs"]);
        gitlink(repo_dir, "vendor/dep", FIRST_POINTER);
        gitlink(repo_dir, "vendor/gone", FIRST_POINTER);
        run_git(repo_dir, &["commit", "-m", "init"]);

        gitlink(repo_dir, "vendor/dep", SECOND_POINTER);
        gitlink(repo_dir, "vendor/new", SECOND_POINTER);
        run_git(repo_dir, &["update-index", "--force-remove", "vendor/gone"]);

        let git_repo = GitRepository::discover(repo_dir).unwrap();
        let ctx = git_repo.resolve_context(None, None, None).unwrap();
        assert!(ctx.on_base_branch);
        let expected = vec![
            (
                "vendor/dep",
                "S",
                Some("submodule bumped 1111111..2222222".to_string()),
            ),
            (
                "vendor/gone",
                "S",
                Some("submodule removed (was 1111111)".to_string()),
            ),
            (
                "vendor/new",
                "S",
                Some("submodule added at 2222222".to_string()),
            ),
        ];
        for target in [
            DiffTarget::UncommittedOnly,
            DiffTarget::BranchAndWorkingTree,
            DiffTarget::SinceLastReview,
        ] {
            let rows = git_repo.list_changes(&ctx, &target, None).unwrap();
            assert_eq!(described(&rows), expected, "{}", target.label());
        }
        // Nothing is committed on top of the base.
        let committed = git_repo
            .list_changes(&ctx, &DiffTarget::CommittedOnly, None)
            .unwrap();
        assert_eq!(described(&committed), []);

        // Staging the pointer back where it was leaves no change to list.
        gitlink(repo_dir, "vendor/dep", FIRST_POINTER);
        let rows = git_repo
            .list_changes(&ctx, &DiffTarget::UncommittedOnly, None)
            .unwrap();
        let paths: Vec<&str> = rows.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["vendor/gone", "vendor/new"]);
    }

    /// A file that moves away while a submodule takes its path is listed the same way from
    /// the commits and from the working tree, so its rows keep their review state between
    /// the modes: the tree diff cannot pair the old path with the new one, and neither does
    /// the working-tree listing.
    #[test]
    fn a_file_whose_path_a_submodule_takes_is_listed_alike_in_every_mode() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path();

        run_git(repo_dir, &["init", "-b", "main"]);
        std::fs::write(repo_dir.join("tool"), "#!/bin/sh\necho one\necho two\n").unwrap();
        run_git(repo_dir, &["add", "tool"]);
        run_git(repo_dir, &["commit", "-m", "init"]);

        run_git(repo_dir, &["checkout", "-b", "feat/move"]);
        std::fs::create_dir_all(repo_dir.join("bin")).unwrap();
        run_git(repo_dir, &["mv", "tool", "bin/tool"]);
        gitlink(repo_dir, "tool", FIRST_POINTER);
        run_git(repo_dir, &["commit", "-m", "move the tool, vendor it"]);

        let git_repo = GitRepository::discover(repo_dir).unwrap();
        let ctx = git_repo.resolve_context(None, None, None).unwrap();
        let committed = git_repo
            .list_changes(&ctx, &DiffTarget::CommittedOnly, None)
            .unwrap();
        assert_eq!(
            described(&committed),
            [
                ("bin/tool", "A", None),
                (
                    "tool",
                    "D",
                    Some("file deleted, submodule added at 1111111".to_string())
                ),
            ]
        );
        let with_tree = git_repo
            .list_changes(&ctx, &DiffTarget::BranchAndWorkingTree, None)
            .unwrap();
        assert_eq!(described(&with_tree), described(&committed));
        for (a, b) in with_tree.iter().zip(&committed) {
            assert_eq!(a.net_diff_hash, b.net_diff_hash, "{}", a.path);
            assert_eq!((a.additions, a.deletions), (b.additions, b.deletions));
        }
    }

    /// A submodule that moves to another path is a pointer removed there and added here.
    #[test]
    fn a_moved_submodule_is_removed_at_the_old_path_and_added_at_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path();

        run_git(repo_dir, &["init", "-b", "main"]);
        std::fs::write(repo_dir.join("lib.rs"), "pub fn one() {}\n").unwrap();
        run_git(repo_dir, &["add", "lib.rs"]);
        gitlink(repo_dir, "old/dep", FIRST_POINTER);
        run_git(repo_dir, &["commit", "-m", "init"]);

        run_git(repo_dir, &["checkout", "-b", "feat/move"]);
        run_git(repo_dir, &["update-index", "--force-remove", "old/dep"]);
        gitlink(repo_dir, "new/dep", FIRST_POINTER);
        run_git(repo_dir, &["commit", "-m", "move the submodule"]);

        let git_repo = GitRepository::discover(repo_dir).unwrap();
        let ctx = git_repo.resolve_context(None, None, None).unwrap();
        let expected = vec![
            (
                "new/dep",
                "S",
                Some("submodule added at 1111111".to_string()),
            ),
            (
                "old/dep",
                "S",
                Some("submodule removed (was 1111111)".to_string()),
            ),
        ];
        for target in [DiffTarget::CommittedOnly, DiffTarget::BranchAndWorkingTree] {
            let rows = git_repo.list_changes(&ctx, &target, None).unwrap();
            assert_eq!(described(&rows), expected, "{}", target.label());
        }
    }

    /// While a merge of two branches that both moved a submodule is unresolved, the index
    /// has the three sides of the pointer and no merged entry. The row names the pointer of
    /// the checked-out side; it must not say the submodule was removed.
    #[test]
    fn a_conflicted_submodule_pointer_is_the_one_of_the_checked_out_side() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path();
        let third = "3333333333333333333333333333333333333333";

        run_git(repo_dir, &["init", "-b", "main"]);
        std::fs::write(repo_dir.join("lib.rs"), "pub fn one() {}\n").unwrap();
        run_git(repo_dir, &["add", "lib.rs"]);
        gitlink(repo_dir, "vendor/dep", FIRST_POINTER);
        run_git(repo_dir, &["commit", "-m", "init"]);
        run_git(repo_dir, &["checkout", "-b", "feat/bump"]);
        gitlink(repo_dir, "vendor/dep", SECOND_POINTER);
        run_git(repo_dir, &["commit", "-m", "bump"]);

        // The index as an unresolved merge leaves it: base, ours and theirs, no stage 0.
        run_git(repo_dir, &["update-index", "--force-remove", "vendor/dep"]);
        let stages = format!(
            "160000 {FIRST_POINTER} 1\tvendor/dep\n160000 {SECOND_POINTER} 2\tvendor/dep\n\
             160000 {third} 3\tvendor/dep\n"
        );
        let mut child = Command::new("git")
            .args(["update-index", "--index-info"])
            .current_dir(repo_dir)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("git");
        {
            use std::io::Write;
            let stdin = child.stdin.as_mut().unwrap();
            stdin.write_all(stages.as_bytes()).unwrap();
        }
        assert!(child.wait().unwrap().success());

        let git_repo = GitRepository::discover(repo_dir).unwrap();
        let ctx = git_repo.resolve_context(None, None, None).unwrap();
        let with_tree = git_repo
            .list_changes(&ctx, &DiffTarget::BranchAndWorkingTree, None)
            .unwrap();
        assert_eq!(
            described(&with_tree),
            [(
                "vendor/dep",
                "S",
                Some("submodule bumped 1111111..2222222".to_string())
            )]
        );
        // Against HEAD, which is the checked-out side, the pointer has not moved.
        let uncommitted = git_repo
            .list_changes(&ctx, &DiffTarget::UncommittedOnly, None)
            .unwrap();
        assert_eq!(described(&uncommitted), []);
    }

    /// A file on disk where the index still has the submodule: the path is a file now, staged
    /// or not, so the row is the file's and names the pointer it took the place of.
    #[test]
    fn a_file_on_disk_in_place_of_a_submodule_is_listed_before_it_is_staged() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path();

        run_git(repo_dir, &["init", "-b", "main"]);
        std::fs::write(repo_dir.join("lib.rs"), "pub fn one() {}\n").unwrap();
        run_git(repo_dir, &["add", "lib.rs"]);
        gitlink(repo_dir, "dep", FIRST_POINTER);
        run_git(repo_dir, &["commit", "-m", "init"]);
        std::fs::write(repo_dir.join("dep"), "now a file\n").unwrap();

        let git_repo = GitRepository::discover(repo_dir).unwrap();
        let ctx = git_repo.resolve_context(None, None, None).unwrap();
        for target in [
            DiffTarget::UncommittedOnly,
            DiffTarget::BranchAndWorkingTree,
        ] {
            let rows = git_repo.list_changes(&ctx, &target, None).unwrap();
            assert_eq!(
                described(&rows),
                [(
                    "dep",
                    "A",
                    Some("file added, submodule removed (was 1111111)".to_string())
                )],
                "{}",
                target.label()
            );
            assert_eq!((rows[0].additions, rows[0].deletions), (1, 0));
        }
    }

    /// A submodule's own repository is never opened. This one cannot be: its `.git` file
    /// points nowhere. The listing still works, and reports the pointer from the index.
    #[test]
    fn a_submodule_whose_repository_cannot_be_opened_does_not_fail_the_listing() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path();

        run_git(repo_dir, &["init", "-b", "main"]);
        std::fs::write(
            repo_dir.join(".gitmodules"),
            "[submodule \"vendor/sub\"]\n\tpath = vendor/sub\n\turl = https://example.invalid/sub.git\n",
        )
        .unwrap();
        std::fs::write(repo_dir.join("lib.rs"), "pub fn one() {}\n").unwrap();
        run_git(repo_dir, &["add", ".gitmodules", "lib.rs"]);
        gitlink(repo_dir, "vendor/sub", FIRST_POINTER);
        run_git(repo_dir, &["commit", "-m", "init"]);
        // A checkout whose repository is gone, as after a moved or half-deleted clone.
        std::fs::create_dir_all(repo_dir.join("vendor/sub")).unwrap();
        std::fs::write(
            repo_dir.join("vendor/sub/.git"),
            "gitdir: ../../.git/modules/does-not-exist\n",
        )
        .unwrap();
        std::fs::write(repo_dir.join("vendor/sub/dep.rs"), "pub fn dep() {}\n").unwrap();
        std::fs::write(repo_dir.join("lib.rs"), "pub fn two() {}\n").unwrap();
        gitlink(repo_dir, "vendor/sub", SECOND_POINTER);

        let git_repo = GitRepository::discover(repo_dir).unwrap();
        let ctx = git_repo.resolve_context(None, None, None).unwrap();
        for target in [
            DiffTarget::UncommittedOnly,
            DiffTarget::BranchAndWorkingTree,
        ] {
            let rows = git_repo.list_changes(&ctx, &target, None).unwrap();
            assert_eq!(
                described(&rows),
                [
                    ("lib.rs", "M", None),
                    (
                        "vendor/sub",
                        "S",
                        Some("submodule bumped 1111111..2222222".to_string())
                    ),
                ],
                "{}",
                target.label()
            );
        }
        let files = git_repo
            .list_repo_files(&ctx, &DiffTarget::BranchAndWorkingTree)
            .unwrap();
        assert_eq!(files, [".gitmodules", "lib.rs"]);
    }

    /// A submodule replaced by a directory of files (or the reverse) is several paths, so
    /// every one has its own row.
    #[test]
    fn a_submodule_replaced_by_a_directory_lists_the_pointer_and_every_file() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path();

        run_git(repo_dir, &["init", "-b", "main"]);
        gitlink(repo_dir, "vendor/inlined", FIRST_POINTER);
        std::fs::create_dir_all(repo_dir.join("vendor/extracted")).unwrap();
        std::fs::write(repo_dir.join("vendor/extracted/a.rs"), "// a\n").unwrap();
        run_git(repo_dir, &["add", "vendor/extracted"]);
        run_git(repo_dir, &["commit", "-m", "init"]);

        run_git(repo_dir, &["checkout", "-b", "feat/vendor"]);
        run_git(
            repo_dir,
            &["update-index", "--force-remove", "vendor/inlined"],
        );
        std::fs::create_dir_all(repo_dir.join("vendor/inlined")).unwrap();
        std::fs::write(repo_dir.join("vendor/inlined/b.rs"), "// b\n").unwrap();
        run_git(repo_dir, &["add", "vendor/inlined"]);
        run_git(repo_dir, &["rm", "-q", "-r", "vendor/extracted"]);
        gitlink(repo_dir, "vendor/extracted", SECOND_POINTER);
        run_git(repo_dir, &["commit", "-m", "swap"]);

        let git_repo = GitRepository::discover(repo_dir).unwrap();
        let ctx = git_repo.resolve_context(None, None, None).unwrap();
        let expected = vec![
            (
                "vendor/extracted",
                "S",
                Some("submodule added at 2222222".to_string()),
            ),
            ("vendor/extracted/a.rs", "D", None),
            (
                "vendor/inlined",
                "S",
                Some("submodule removed (was 1111111)".to_string()),
            ),
            ("vendor/inlined/b.rs", "A", None),
        ];
        for target in [DiffTarget::CommittedOnly, DiffTarget::BranchAndWorkingTree] {
            let rows = git_repo.list_changes(&ctx, &target, None).unwrap();
            assert_eq!(described(&rows), expected, "{}", target.label());
        }
    }

    /// A checked-out submodule is a repository of its own inside the working tree. Its own
    /// state (a `HEAD` that moved, edited and untracked files) is never part of the listing:
    /// only the pointer the superproject records is.
    #[test]
    fn a_checked_out_submodule_with_local_changes_adds_nothing_to_the_listing() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path();
        let sub_dir = repo_dir.join("vendor/sub");
        let sub_head = || {
            let out = Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(&sub_dir)
                .output()
                .expect("git");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };

        run_git(repo_dir, &["init", "-b", "main"]);
        std::fs::create_dir_all(&sub_dir).unwrap();
        run_git(&sub_dir, &["init", "-b", "main"]);
        std::fs::write(sub_dir.join("dep.rs"), "pub fn dep() {}\n").unwrap();
        run_git(&sub_dir, &["add", "."]);
        run_git(&sub_dir, &["commit", "-m", "dependency"]);
        let recorded = sub_head();

        std::fs::write(
            repo_dir.join(".gitmodules"),
            "[submodule \"vendor/sub\"]\n\tpath = vendor/sub\n\turl = ./vendor/sub\n",
        )
        .unwrap();
        std::fs::write(repo_dir.join("lib.rs"), "pub fn one() -> u8 {\n    1\n}\n").unwrap();
        run_git(repo_dir, &["add", ".gitmodules", "lib.rs"]);
        let info = format!("160000,{recorded},vendor/sub");
        run_git(repo_dir, &["update-index", "--add", "--cacheinfo", &info]);
        run_git(repo_dir, &["commit", "-m", "init"]);

        run_git(repo_dir, &["checkout", "-b", "feat/work"]);
        std::fs::write(repo_dir.join("lib.rs"), "pub fn one() -> u8 {\n    2\n}\n").unwrap();
        run_git(repo_dir, &["add", "lib.rs"]);
        run_git(repo_dir, &["commit", "-m", "edit"]);

        // The submodule moves on by itself: a new commit, an edited file and an untracked one.
        // None of it is staged in the superproject.
        std::fs::write(sub_dir.join("dep.rs"), "pub fn dep() -> u8 {\n    1\n}\n").unwrap();
        run_git(&sub_dir, &["commit", "-am", "local commit"]);
        assert_ne!(sub_head(), recorded);
        std::fs::write(sub_dir.join("dep.rs"), "pub fn dep() -> u8 {\n    2\n}\n").unwrap();
        std::fs::write(sub_dir.join("scratch.rs"), "// untracked\n").unwrap();
        // The superproject has an unstaged edit and an untracked file of its own.
        std::fs::write(repo_dir.join("lib.rs"), "pub fn one() -> u8 {\n    3\n}\n").unwrap();
        std::fs::write(repo_dir.join("notes.txt"), "todo\n").unwrap();

        let git_repo = GitRepository::discover(repo_dir).unwrap();
        let ctx = git_repo.resolve_context(None, None, None).unwrap();
        let listed = |target: DiffTarget| -> Vec<(String, String)> {
            git_repo
                .list_changes(&ctx, &target, None)
                .unwrap()
                .into_iter()
                .map(|c| (c.path, c.kind.badge().to_string()))
                .collect()
        };
        let rows = |rows: &[(&str, &str)]| -> Vec<(String, String)> {
            rows.iter()
                .map(|(path, badge)| (path.to_string(), badge.to_string()))
                .collect()
        };

        let expected = rows(&[("lib.rs", "M"), ("notes.txt", "A")]);
        assert_eq!(listed(DiffTarget::BranchAndWorkingTree), expected);
        assert_eq!(listed(DiffTarget::UncommittedOnly), expected);
        assert_eq!(listed(DiffTarget::SinceLastReview), expected);
        assert_eq!(listed(DiffTarget::CommittedOnly), rows(&[("lib.rs", "M")]));

        // The file tree lists the superproject's files only: nothing from inside the submodule.
        let files = git_repo
            .list_repo_files(&ctx, &DiffTarget::BranchAndWorkingTree)
            .unwrap();
        assert_eq!(files, [".gitmodules", "lib.rs", "notes.txt"]);
    }

    #[test]
    fn a_folder_named_by_way_of_its_parent_is_opened_under_its_plain_path() {
        let dir = tempfile::tempdir().unwrap();
        run_git(dir.path(), &["init", "-b", "main"]);
        std::fs::create_dir_all(dir.path().join("crates/app")).unwrap();
        let up = GitRepository::discover(&dir.path().join("crates/app/../..")).unwrap();
        let plain = GitRepository::discover(&dir.path().canonicalize().unwrap()).unwrap();
        for (up, plain) in [
            (up.workdir(), plain.workdir()),
            (up.git_dir(), plain.git_dir()),
            (up.git_common_dir(), plain.git_common_dir()),
        ] {
            assert!(
                !up.components()
                    .any(|part| part == std::path::Component::ParentDir),
                "{}",
                up.display()
            );
            assert_eq!(up.canonicalize().unwrap(), plain.canonicalize().unwrap());
        }
        // The crate's own folder is in this repository.
        let relative = GitRepository::discover(Path::new("..")).unwrap();
        assert!(relative.workdir().is_absolute());
        let up = |part| part == std::path::Component::ParentDir;
        assert!(!relative.workdir().components().any(up));
    }

    #[test]
    fn discovers_branch_base_renames_and_all_diff_targets() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path();

        run_git(repo_dir, &["init", "-b", "main"]);
        std::fs::create_dir_all(repo_dir.join("src")).unwrap();
        std::fs::write(
            repo_dir.join("src/old_name.rs"),
            "pub fn alpha() -> i32 {\n    1\n}\npub fn beta() -> i32 {\n    2\n}\n",
        )
        .unwrap();
        std::fs::write(repo_dir.join("README.md"), "# Demo\n").unwrap();
        run_git(repo_dir, &["add", "."]);
        run_git(repo_dir, &["commit", "-m", "init"]);

        // Feature branch with a committed rename + edit, plus an uncommitted edit + untracked file.
        run_git(repo_dir, &["checkout", "-b", "feat/PROJ-42-refactor"]);
        std::fs::remove_file(repo_dir.join("src/old_name.rs")).unwrap();
        std::fs::write(
            repo_dir.join("src/new_name.rs"),
            "pub fn alpha() -> i32 {\n    1\n}\npub fn beta() -> i32 {\n    3\n}\n",
        )
        .unwrap();
        run_git(repo_dir, &["add", "."]);
        run_git(repo_dir, &["commit", "-m", "refactor: rename module"]);

        // Working-tree modification + untracked file
        std::fs::write(repo_dir.join("README.md"), "# Demo\nUpdated docs.\n").unwrap();
        std::fs::write(repo_dir.join("src/extra.rs"), "pub fn extra() {}\n").unwrap();

        let git_repo = GitRepository::discover(repo_dir).unwrap();
        let ctx = git_repo.resolve_context(None, None, None).unwrap();
        assert_eq!(ctx.branch_name, "feat/PROJ-42-refactor");
        assert_eq!(ctx.base_ref, "main");
        assert!(!ctx.on_base_branch);
        assert_eq!(ctx.commits.len(), 1);

        // 1. Branch + Working Tree includes rename, modified README, and untracked extra.rs
        let all_changes = git_repo
            .list_changes(&ctx, &DiffTarget::BranchAndWorkingTree, None)
            .unwrap();
        assert_eq!(all_changes.len(), 3);
        let renamed = all_changes
            .iter()
            .find(|c| c.path == "src/new_name.rs")
            .expect("renamed file");
        assert!(matches!(renamed.kind, FileChangeKind::Renamed { .. }));
        assert_eq!(renamed.old_path.as_deref(), Some("src/old_name.rs"));

        let untracked = all_changes
            .iter()
            .find(|c| c.path == "src/extra.rs")
            .expect("untracked file");
        assert!(untracked.is_untracked);

        // 2. Committed only sees only the renamed file
        let committed = git_repo
            .list_changes(&ctx, &DiffTarget::CommittedOnly, None)
            .unwrap();
        assert_eq!(committed.len(), 1);
        assert_eq!(committed[0].path, "src/new_name.rs");

        // 3. Uncommitted only sees README.md and src/extra.rs
        let uncommitted = git_repo
            .list_changes(&ctx, &DiffTarget::UncommittedOnly, None)
            .unwrap();
        assert_eq!(uncommitted.len(), 2);

        // 4. Single commit sees commit's rename
        let single = git_repo
            .list_changes(
                &ctx,
                &DiffTarget::SingleCommit {
                    rev: ctx.commits[0].oid.clone(),
                },
                None,
            )
            .unwrap();
        assert_eq!(single.len(), 1);

        // 5. Lazy blob loading works for the renamed file
        let blobs = git_repo
            .load_file_blobs(
                &ctx,
                &DiffTarget::BranchAndWorkingTree,
                renamed,
                false,
                None,
            )
            .unwrap();
        assert!(blobs.old_text.contains("2"));
        assert!(blobs.new_text.contains("3"));
    }

    #[test]
    fn enforces_2mib_truncation_cap_unless_explicitly_loaded() {
        let dir = tempfile::tempdir().unwrap();
        run_git(dir.path(), &["init", "-b", "main"]);
        std::fs::write(dir.path().join("small.txt"), "hi\n").unwrap();
        run_git(dir.path(), &["add", "."]);
        run_git(dir.path(), &["commit", "-m", "init"]);

        let giant = vec![b'a'; MAX_FILE_BYTES + 1024];
        std::fs::write(dir.path().join("giant.txt"), &giant).unwrap();

        let repo = GitRepository::discover(dir.path()).unwrap();
        let ctx = repo.resolve_context(None, None, None).unwrap();
        let changes = repo
            .list_changes(&ctx, &DiffTarget::BranchAndWorkingTree, None)
            .unwrap();
        assert_eq!(changes.len(), 1);
        assert!(changes[0].truncated);

        let blobs_capped = repo
            .load_file_blobs(
                &ctx,
                &DiffTarget::BranchAndWorkingTree,
                &changes[0],
                false,
                None,
            )
            .unwrap();
        assert!(blobs_capped.truncated);
        assert!(blobs_capped.new_text.is_empty());

        let blobs_forced = repo
            .load_file_blobs(
                &ctx,
                &DiffTarget::BranchAndWorkingTree,
                &changes[0],
                true,
                None,
            )
            .unwrap();
        assert!(!blobs_forced.truncated);
        assert_eq!(blobs_forced.new_text.len(), giant.len());
    }

    #[test]
    fn enumerates_repo_files_respecting_gitignore_and_snapshot_modes() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(repo_dir.join("src/nested")).unwrap();
        std::fs::create_dir_all(repo_dir.join("ignored_dir")).unwrap();

        run_git(&repo_dir, &["init", "-b", "main"]);
        std::fs::write(repo_dir.join(".gitignore"), "ignored_dir/\n*.log\n").unwrap();
        std::fs::write(repo_dir.join("README.md"), "# Demo\n").unwrap();
        std::fs::write(repo_dir.join("src/nested/mod.rs"), "pub fn hi() {}\n").unwrap();
        run_git(&repo_dir, &["add", "."]);
        run_git(&repo_dir, &["commit", "-m", "initial"]);

        // Add an untracked non-ignored file and an ignored file in the working tree.
        std::fs::write(repo_dir.join("src/untracked.rs"), "pub fn new_fn() {}\n").unwrap();
        std::fs::write(repo_dir.join("ignored_dir/secret.txt"), "nope\n").unwrap();
        std::fs::write(repo_dir.join("debug.log"), "noisy\n").unwrap();

        let repo = GitRepository::discover(&repo_dir).unwrap();
        let ctx = repo.resolve_context(None, None, None).unwrap();

        // Working tree enumeration includes tracked + non-ignored untracked, excludes ignored.
        let wt_files = repo
            .list_repo_files(&ctx, &DiffTarget::BranchAndWorkingTree)
            .unwrap();
        assert!(wt_files.contains(&"README.md".to_string()));
        assert!(wt_files.contains(&"src/nested/mod.rs".to_string()));
        assert!(wt_files.contains(&"src/untracked.rs".to_string()));
        assert!(!wt_files.contains(&"ignored_dir/secret.txt".to_string()));
        assert!(!wt_files.contains(&"debug.log".to_string()));

        // CommittedOnly snapshot excludes the untracked file.
        let committed_files = repo
            .list_repo_files(&ctx, &DiffTarget::CommittedOnly)
            .unwrap();
        assert!(committed_files.contains(&"src/nested/mod.rs".to_string()));
        assert!(!committed_files.contains(&"src/untracked.rs".to_string()));

        // Read an unchanged source file cleanly.
        let src = repo
            .read_repo_file(&ctx, &DiffTarget::BranchAndWorkingTree, "README.md", false)
            .unwrap();
        assert_eq!(src.text, "# Demo\n");
        assert!(!src.is_binary);
        assert!(!src.truncated);
    }

    #[test]
    fn flattens_collapsible_tree_with_compaction_and_dirty_folder_markers() {
        let paths = [
            "README.md",
            "crates/core/src/lib.rs",
            "crates/core/src/git.rs",
            "docs/guide.md",
        ];
        let changed: HashSet<&str> = ["crates/core/src/git.rs"].into_iter().collect();

        // Compact single-child dirs: `crates/core/src` compacts into one row, folders precede files.
        let expanded = flatten_directory_tree(&paths, &HashSet::new(), &changed, true);
        assert!(matches!(
            &expanded[0],
            FlatTreeRow::Dir {
                dir_path,
                display_name,
                depth: 0,
                is_collapsed: false,
                has_changes: true,
                file_count: 2,
                parent_dir: None,
            } if dir_path == "crates/core/src" && display_name == "crates/core/src"
        ));
        assert!(matches!(
            &expanded[1],
            FlatTreeRow::File {
                path,
                name,
                depth: 1,
                parent_dir: Some(p),
                ..
            } if path == "crates/core/src/git.rs" && name == "git.rs" && p == "crates/core/src"
        ));
        assert!(matches!(
            expanded.last().unwrap(),
            FlatTreeRow::File {
                path,
                depth: 0,
                parent_dir: None,
                ..
            } if path == "README.md"
        ));

        // Collapsing `crates/core/src` hides its children while preserving file_count & has_changes.
        let collapsed_set: HashSet<String> = ["crates/core/src".to_string()].into_iter().collect();
        let collapsed = flatten_directory_tree(&paths, &collapsed_set, &changed, true);
        assert!(
            !collapsed.iter().any(
                |r| matches!(r, FlatTreeRow::File { path, .. } if path.starts_with("crates/"))
            )
        );
        assert!(matches!(
            &collapsed[0],
            FlatTreeRow::Dir {
                dir_path,
                is_collapsed: true,
                has_changes: true,
                file_count: 2,
                ..
            } if dir_path == "crates/core/src"
        ));
    }

    // ---- Stats computed after the listing ---------------------------------------------------

    #[test]
    fn stats_threads_are_capped_and_not_started_for_a_few_rows() {
        assert_eq!(stats_threads(0), 1);
        assert_eq!(stats_threads(STATS_ROWS_PER_THREAD * 2 - 1), 1);
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        assert_eq!(stats_threads(STATS_ROWS_PER_THREAD * 2), cores.min(2));
        assert_eq!(stats_threads(1_000_000), cores.min(MAX_STATS_THREADS));
    }

    /// Stats computed on several threads are the stats computed one after the other, in the
    /// order of the rows, however the threads were scheduled.
    #[test]
    fn stats_computed_on_several_threads_are_in_row_order() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path();
        run_git(repo_dir, &["init", "-b", "main"]);
        let file = |i: usize| repo_dir.join(format!("src/file{i:03}.rs"));
        std::fs::create_dir_all(repo_dir.join("src")).unwrap();
        for i in 0..240 {
            std::fs::write(file(i), format!("fn f{i}() {{}}\n").repeat(i % 7 + 1)).unwrap();
        }
        run_git(repo_dir, &["add", "."]);
        run_git(repo_dir, &["commit", "-m", "init"]);
        run_git(repo_dir, &["checkout", "-b", "feat/many"]);
        for i in 0..240 {
            // Every file gets its own number of added lines, so a result in the wrong place
            // shows. Some are committed, some left on disk.
            let lines = format!("fn f{i}() {{}}\n").repeat(i % 7 + 1) + &"// more\n".repeat(i + 1);
            std::fs::write(file(i), lines).unwrap();
        }
        run_git(repo_dir, &["add", "src/file0*", "src/file1*"]);
        run_git(repo_dir, &["commit", "-m", "work"]);

        let git_repo = GitRepository::discover(repo_dir).unwrap();
        let ctx = git_repo.resolve_context(None, None, None).unwrap();
        for target in [DiffTarget::BranchAndWorkingTree, DiffTarget::CommittedOnly] {
            let rows = git_repo.list_change_rows(&ctx, &target, None).unwrap();
            let refs: Vec<&FileChangeStat> = rows.iter().collect();
            assert!(stats_threads(refs.len()) > 1 || MAX_STATS_THREADS == 1 || cores() == 1);

            let repo = git_repo.repo.to_thread_local();
            let serial: Vec<ComputedStats> = rows
                .iter()
                .map(|row| compute_row_stats(&repo, repo_dir, row).unwrap())
                .collect();
            for _ in 0..5 {
                let parallel: Vec<ComputedStats> = git_repo
                    .compute_stats(&refs)
                    .into_iter()
                    .map(Result::unwrap)
                    .collect();
                assert_eq!(parallel, serial);
            }
            for (i, (row, computed)) in rows.iter().zip(&serial).enumerate() {
                if target == DiffTarget::BranchAndWorkingTree {
                    assert_eq!(row.path, format!("src/file{i:03}.rs"));
                    assert_eq!(computed.stats.additions, i + 1, "{}", row.path);
                }
                // The key a row is looked up under before it is computed is the key its
                // stats are stored under afterwards.
                assert!(computed.key.is_some());
                assert_eq!(row_stats_key(&repo, repo_dir, row).unwrap(), computed.key);
            }
            // The keys that need no reading are those of the rows not on disk.
            let listed = git_repo.stats_keys(&refs, false);
            let read = git_repo.stats_keys(&refs, true);
            for ((row, listed), (read, computed)) in
                rows.iter().zip(listed).zip(read.iter().zip(&serial))
            {
                assert_eq!(read, &computed.key);
                assert_eq!(listed.is_some(), row.new_oid.is_some(), "{}", row.path);
                if listed.is_some() {
                    assert_eq!(listed, computed.key);
                }
            }
        }
    }

    fn cores() -> usize {
        std::thread::available_parallelism().map_or(1, usize::from)
    }

    /// A row that cannot be read fails alone, and the rows around it are still computed.
    #[test]
    fn a_row_that_cannot_be_read_fails_without_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path();
        run_git(repo_dir, &["init", "-b", "main"]);
        std::fs::write(repo_dir.join("a.rs"), "one\n").unwrap();
        run_git(repo_dir, &["add", "."]);
        run_git(repo_dir, &["commit", "-m", "init"]);
        run_git(repo_dir, &["checkout", "-b", "feat/x"]);
        std::fs::write(repo_dir.join("a.rs"), "one\ntwo\n").unwrap();
        run_git(repo_dir, &["commit", "-am", "work"]);

        let git_repo = GitRepository::discover(repo_dir).unwrap();
        let ctx = git_repo.resolve_context(None, None, None).unwrap();
        let rows = git_repo
            .list_change_rows(&ctx, &DiffTarget::CommittedOnly, None)
            .unwrap();
        let missing = FileChangeStat {
            new_oid: Some("3".repeat(40)),
            ..rows[0].clone()
        };
        let results = git_repo.compute_stats(&[&rows[0], &missing, &rows[0]]);
        assert_eq!(results[0].as_ref().unwrap().stats.additions, 1);
        assert!(results[1].is_err());
        assert_eq!(results[2].as_ref().unwrap().stats.additions, 1);
    }

    /// The hash of a file row that carries a submodule pointer covers both halves, also when
    /// the file's stats arrive after the listing or are read back from the review database:
    /// what is computed and stored is the file's own hash, and the row wraps it.
    #[test]
    fn a_file_row_with_a_submodule_half_hashes_both_halves_however_its_stats_arrive() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path();
        run_git(repo_dir, &["init", "-b", "main"]);
        std::fs::write(repo_dir.join("tool"), "#!/bin/sh\n").unwrap();
        run_git(repo_dir, &["add", "tool"]);
        run_git(repo_dir, &["commit", "-m", "init"]);
        run_git(repo_dir, &["checkout", "-b", "feat/swap"]);
        std::fs::remove_file(repo_dir.join("tool")).unwrap();
        run_git(repo_dir, &["update-index", "--force-remove", "tool"]);
        gitlink(repo_dir, "tool", FIRST_POINTER);
        run_git(repo_dir, &["commit", "-m", "swap"]);

        // The hash `a_path_that_changes_between_a_file_and_a_submodule_is_one_row_with_both_halves`
        // pins for this row.
        const BOTH_HALVES: &str =
            "bf7bff1de75a7383f8106407c1d63b615187f4225bfb7b468ab4279dd36023a8";
        let (_, _, file_half) = compute_diff_stats("tool", "#!/bin/sh\n", "");

        for target in [DiffTarget::CommittedOnly, DiffTarget::BranchAndWorkingTree] {
            let ws = crate::ReviewWorkspace::open(repo_dir, None, target.clone()).unwrap();
            // Listed without stats: the pointer half is there, the hash is not yet.
            let rows = ws
                .git
                .list_change_rows(&ws.context, &ws.target, None)
                .unwrap();
            let tool = rows.iter().find(|r| r.path == "tool").unwrap();
            assert!(tool.stats_pending && tool.submodule.is_some());
            assert_eq!(tool.net_diff_hash, "");

            // Computed: the stats hold the file's own hash, the row the hash of both.
            let computed = ws.git.compute_stats(&[tool]).remove(0).unwrap();
            assert_eq!(computed.stats.file_hash, file_half);
            let mut row = tool.clone();
            row.apply_stats(computed.stats);
            assert_eq!(row.net_diff_hash, BOTH_HALVES, "{target:?}");

            // Through the workspace, computed (first) and read back from the database (second).
            for round in ["computed", "stored"] {
                let (entries, _) = ws.load_file_entries().unwrap();
                let tool = entries.iter().find(|e| e.stat.path == "tool").unwrap();
                assert_eq!(tool.stat.net_diff_hash, BOTH_HALVES, "{target:?} {round}");
                assert_eq!((tool.stat.additions, tool.stat.deletions), (0, 1));
            }
            let (entries, _) = ws.load_change_list().unwrap();
            let tool = entries.iter().find(|e| e.stat.path == "tool").unwrap();
            assert!(!tool.stat.stats_pending, "stored by the listings before");
            assert_eq!(tool.stat.net_diff_hash, BOTH_HALVES);
        }
    }

    /// The look at how a file on disk starts reads a bounded piece of a regular file and
    /// nothing else: not what a symbolic link points at, not a directory, not a missing file.
    #[test]
    fn the_binary_sniff_reads_only_the_start_of_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::write(at("text.rs"), "fn main() {}\n").unwrap();
        std::fs::write(at("data.bin"), [1u8, 0, 2, 3]).unwrap();
        // A NUL byte after the part that is looked at does not make a file binary, as in
        // the stats.
        let mut late = vec![b'a'; BINARY_SNIFF_BYTES];
        late.push(0);
        std::fs::write(at("late.txt"), &late).unwrap();
        std::fs::create_dir(at("folder")).unwrap();

        assert!(!sniff_binary(&at("text.rs")));
        assert!(sniff_binary(&at("data.bin")));
        assert!(!sniff_binary(&at("late.txt")));
        assert_eq!(is_binary_bytes(&late), sniff_binary(&at("late.txt")));
        assert!(!sniff_binary(&at("folder")));
        assert!(!sniff_binary(&at("missing")));

        #[cfg(unix)]
        {
            // A link to a binary file is a link: its content is the path it names.
            std::os::unix::fs::symlink(at("data.bin"), at("link")).unwrap();
            assert!(!sniff_binary(&at("link")));
            // A file that cannot be opened is not binary here; reading it for its stats
            // says why.
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(at("data.bin"), std::fs::Permissions::from_mode(0o000))
                .unwrap();
            if File::open(at("data.bin")).is_err() {
                assert!(!sniff_binary(&at("data.bin")));
            }
        }
    }

    /// A listing that includes the working tree knows before the stats which files on disk
    /// are binary, and a listing read from the object database does not look at any file.
    #[test]
    fn a_pending_row_of_a_file_on_disk_already_says_whether_it_is_binary() {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path();
        run_git(repo_dir, &["init", "-b", "main"]);
        std::fs::write(repo_dir.join("a.rs"), "one\n").unwrap();
        run_git(repo_dir, &["add", "."]);
        run_git(repo_dir, &["commit", "-m", "init"]);
        run_git(repo_dir, &["checkout", "-b", "feat/x"]);
        std::fs::write(repo_dir.join("a.rs"), "one\ntwo\n").unwrap();
        std::fs::write(repo_dir.join("blob.dat"), [7u8, 0, 7, 0]).unwrap();
        run_git(repo_dir, &["add", "."]);
        run_git(repo_dir, &["commit", "-m", "work"]);
        std::fs::write(repo_dir.join("loose.dat"), [0u8, 1, 2]).unwrap();

        let git_repo = GitRepository::discover(repo_dir).unwrap();
        let ctx = git_repo.resolve_context(None, None, None).unwrap();
        let binary = |target: DiffTarget| -> Vec<(String, bool, bool)> {
            git_repo
                .list_change_rows(&ctx, &target, None)
                .unwrap()
                .into_iter()
                .map(|row| (row.path, row.stats_pending, row.is_binary))
                .collect()
        };
        assert_eq!(
            binary(DiffTarget::BranchAndWorkingTree),
            [
                ("a.rs".to_string(), true, false),
                ("blob.dat".to_string(), true, true),
                ("loose.dat".to_string(), true, true),
            ]
        );
        assert_eq!(
            binary(DiffTarget::CommittedOnly),
            [
                ("a.rs".to_string(), true, false),
                ("blob.dat".to_string(), true, false),
            ]
        );
    }
}
