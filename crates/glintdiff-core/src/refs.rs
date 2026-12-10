//! Read-only discovery of a repository's linked Git worktrees, for the Worktree Switcher of
//! both frontends.
//!
//! Discovery only ever reads: no worktree is added, removed, locked, pruned or moved, and no
//! `git` program is run. The main worktree and every linked worktree of the same repository
//! (the one the app was opened in included) come from the object and administrative files of
//! the repository itself, through `gix`.
//!
//! A row is meant for a list that is drawn without opening anything: a branch or a detached
//! commit, the branch's issue keys according to the reviewer's autolink patterns, and what the
//! shared review database already holds about the branch (a [`ReviewGlance`], read-only and
//! never creating the database). Worktree branches are not opened, so a glance is the only
//! thing known about them without listing their changes.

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
}
