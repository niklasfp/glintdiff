//! Reviewing a pull request without checking it out, end to end and without the network:
//! a local bare repository stands in for the host and serves `refs/pull/<N>/head`, and a fake
//! provider answers the lookup.
//!
//! - fetching writes objects and refs under `refs/glintdiff/` and nothing else,
//! - the review reads every file from the pull request's head tree, never the working tree,
//! - fork, merged and force-pushed pull requests, a deleted base branch, a cancelled fetch,
//! - pruning deletes only stale refs under `refs/glintdiff/pr/`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use chrono::{Duration, Utc};
use serde_json::json;

use glintdiff_core::ReviewWorkspace;
use glintdiff_core::assistant::ReviewTools;
use glintdiff_core::diff::DiffOptions;
use glintdiff_core::error::Result;
use glintdiff_core::git::{DiffTarget, FileChangeKind, GitRepository};
use glintdiff_core::providers::{
    PublishReviewRequest, PullRequestInfo, PullRequestLookup, PullRequestProvider,
};
use glintdiff_core::pull_request::{
    OpenedPullRequest, PRUNE_AFTER_DAYS, PullRequestKey, fetch_for_review, prune_stale_refs,
    reopen_reference,
};
use glintdiff_core::store::ReviewStore;

fn git_output(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        // A status that only reads: it must not refresh the index it is used to compare.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git(dir: &Path, args: &[&str]) {
    git_output(dir, args);
}

fn write(dir: &Path, rel: &str, content: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// A hosted repository with three pull requests, and a clone of it with local work in progress.
struct Fixture {
    _dir: tempfile::TempDir,
    /// The bare repository the clone's `origin` points to.
    hosted: PathBuf,
    /// Where commits for the hosted repository are made.
    author: PathBuf,
    /// The reviewer's clone.
    clone: PathBuf,
    /// Commit IDs by name.
    oid: HashMap<&'static str, String>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = glintdiff_core::paths::resolved(dir.path()).unwrap();
        let hosted = root.join("hosted.git");
        let author = root.join("author");
        let clone = root.join("clone");
        let mut oid = HashMap::new();

        std::fs::create_dir_all(&author).unwrap();
        git(&author, &["init", "-b", "main"]);
        write(&author, "README.md", "# App\n");
        write(
            &author,
            "src/lib.rs",
            "pub fn answer() -> i32 {\n    41\n}\n",
        );
        write(&author, "docs/guide.md", "# Guide\n\n![logo](logo.svg)\n");
        write(&author, ".gitignore", ".env\n");
        git(&author, &["add", "."]);
        git(&author, &["commit", "-m", "init"]);

        git(
            &root,
            &["init", "--bare", "-b", "main", hosted.to_str().unwrap()],
        );
        // GitHub serves any reachable commit by ID; the base of a pull request is fetched so.
        git(
            &hosted,
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        git(
            &author,
            &["remote", "add", "origin", hosted.to_str().unwrap()],
        );
        git(&author, &["push", "origin", "main"]);

        // The reviewer clones now: everything below is unknown to the clone.
        git(
            &root,
            &["clone", hosted.to_str().unwrap(), clone.to_str().unwrap()],
        );

        // PR 1: a branch of the repository itself. A tag points at its head.
        git(&author, &["checkout", "-b", "feature"]);
        write(
            &author,
            "src/lib.rs",
            "pub fn answer() -> i32 {\n    42\n}\n",
        );
        write(
            &author,
            "src/extra.rs",
            "pub fn extra() -> bool {\n    true\n}\n",
        );
        write(
            &author,
            "docs/logo.svg",
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"/>\n",
        );
        git(&author, &["add", "."]);
        git(&author, &["commit", "-m", "feat: the answer is 42"]);
        oid.insert("pr1", git_output(&author, &["rev-parse", "HEAD"]));
        git(&author, &["push", "origin", "feature"]);
        git(&author, &["push", "origin", "feature:refs/pull/1/head"]);
        git(&author, &["tag", "v9"]);
        git(&author, &["push", "origin", "v9"]);

        // PR 2: from a fork. Its commit is in the hosted repository only as refs/pull/2/head.
        git(&author, &["checkout", "-b", "fork-work", "main"]);
        write(&author, "README.md", "# App\n\nFrom a fork.\n");
        git(&author, &["commit", "-am", "docs: a contribution"]);
        oid.insert("pr2", git_output(&author, &["rev-parse", "HEAD"]));
        git(&author, &["push", "origin", "fork-work:refs/pull/2/head"]);

        // The base branch moves on after the clone was made.
        git(&author, &["checkout", "main"]);
        write(&author, "CHANGELOG.md", "## Unreleased\n");
        git(&author, &["add", "."]);
        git(&author, &["commit", "-m", "docs: changelog"]);
        oid.insert(
            "main_before_merge",
            git_output(&author, &["rev-parse", "HEAD"]),
        );

        // PR 3: merged with a merge commit, so its head is now part of the base branch.
        git(&author, &["checkout", "-b", "merged-work"]);
        write(&author, "src/merged.rs", "pub fn merged() {}\n");
        git(&author, &["add", "."]);
        git(&author, &["commit", "-m", "feat: merged work"]);
        oid.insert("pr3", git_output(&author, &["rev-parse", "HEAD"]));
        git(&author, &["push", "origin", "merged-work:refs/pull/3/head"]);
        git(&author, &["checkout", "main"]);
        git(
            &author,
            &["merge", "--no-ff", "-m", "Merge PR 3", "merged-work"],
        );
        git(&author, &["push", "origin", "main"]);
        oid.insert("main", git_output(&author, &["rev-parse", "HEAD"]));

        // The reviewer's own work in the clone: a branch, a staged change, an unstaged change
        // to a file the pull request also changes, an untracked file and an ignored secret.
        git(&clone, &["checkout", "-b", "local-work"]);
        write(&clone, "README.md", "# App\n\nStaged locally.\n");
        git(&clone, &["add", "README.md"]);
        write(&clone, "src/lib.rs", "pub fn answer() -> i32 {\n    7\n}\n");
        write(&clone, "notes.txt", "untracked scratch notes\n");
        write(&clone, ".env", "API_KEY=super-secret\n");

        Self {
            _dir: dir,
            hosted,
            author,
            clone,
            oid,
        }
    }

    fn oid(&self, name: &str) -> &str {
        &self.oid[name]
    }

    fn repo(&self) -> GitRepository {
        GitRepository::discover(&self.clone).unwrap()
    }

    fn store(&self) -> ReviewStore {
        let git = self.repo();
        ReviewStore::open(&ReviewStore::default_db_path(git.git_common_dir())).unwrap()
    }

    fn key(&self, number: u64) -> PullRequestKey {
        PullRequestKey::new("origin", number).unwrap()
    }

    fn fetch(&self, host: &FakeHost, number: u64) -> Result<OpenedPullRequest> {
        fetch_for_review(
            &self.repo(),
            &self.store(),
            &self.key(number),
            "acme/app",
            host,
            &AtomicBool::new(false),
        )
    }

    /// The pull requests of the fixture, as the host would describe them.
    fn host(&self) -> FakeHost {
        let mut host = FakeHost::default();
        host.add(lookup(
            1,
            "feat: the answer is 42",
            "open",
            "feature",
            "main",
            Some(self.oid("pr1")),
            Some(self.oid("main")),
            false,
        ));
        host.add(lookup(
            2,
            "docs: a contribution",
            "open",
            "patch-1",
            "main",
            Some(self.oid("pr2")),
            Some(self.oid("main")),
            true,
        ));
        host.add(lookup(
            3,
            "feat: merged work",
            "merged",
            "merged-work",
            "main",
            Some(self.oid("pr3")),
            Some(self.oid("main_before_merge")),
            false,
        ));
        host
    }

    /// Everything in the clone that a fetch must leave alone: every ref outside
    /// `refs/glintdiff/`, `HEAD`, the index, `FETCH_HEAD`, and the working tree.
    fn untouchable_state(&self) -> BTreeMap<String, String> {
        let mut state = BTreeMap::new();
        for line in git_output(
            &self.clone,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        )
        .lines()
        {
            let (name, oid) = line.split_once(' ').unwrap();
            if !name.starts_with("refs/glintdiff/") {
                state.insert(format!("ref {name}"), oid.to_string());
            }
        }
        state.insert(
            "HEAD".into(),
            format!(
                "{} {}",
                git_output(&self.clone, &["symbolic-ref", "HEAD"]),
                git_output(&self.clone, &["rev-parse", "HEAD"])
            ),
        );
        state.insert(
            "status".into(),
            git_output(
                &self.clone,
                &[
                    "status",
                    "--porcelain=v1",
                    "--untracked-files=all",
                    "--ignored",
                ],
            ),
        );
        let git_dir = self.clone.join(".git");
        for file in ["index", "FETCH_HEAD", "ORIG_HEAD", "packed-refs", "config"] {
            let content = std::fs::read(git_dir.join(file))
                .map(|bytes| format!("{} bytes, {:x?}", bytes.len(), md5ish(&bytes)))
                .unwrap_or_else(|_| "absent".to_string());
            state.insert(format!(".git/{file}"), content);
        }
        for file in [
            "README.md",
            "src/lib.rs",
            "notes.txt",
            ".env",
            "docs/guide.md",
        ] {
            state.insert(
                format!("worktree {file}"),
                std::fs::read_to_string(self.clone.join(file)).unwrap(),
            );
        }
        state.insert(
            "worktree files".into(),
            git_output(&self.clone, &["ls-files", "--others", "--cached"]),
        );
        state
    }

    fn glintdiff_refs(&self) -> BTreeMap<String, String> {
        git_output(
            &self.clone,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/glintdiff/",
            ],
        )
        .lines()
        .map(|line| {
            let (name, oid) = line.split_once(' ').unwrap();
            (name.to_string(), oid.to_string())
        })
        .collect()
    }
}

/// A content fingerprint good enough to notice a changed file.
fn md5ish(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325u64, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}

#[allow(clippy::too_many_arguments)]
fn lookup(
    number: u64,
    title: &str,
    state: &str,
    head_ref: &str,
    base_ref: &str,
    head_sha: Option<&str>,
    base_sha: Option<&str>,
    head_in_fork: bool,
) -> PullRequestLookup {
    PullRequestLookup {
        info: PullRequestInfo {
            provider: "github".into(),
            number,
            url: format!("https://github.com/acme/app/pull/{number}"),
            title: title.into(),
            body: "What this changes and why.".into(),
            base_ref: base_ref.into(),
            head_ref: head_ref.into(),
            state: state.into(),
            checks: Vec::new(),
            threads: Vec::new(),
            fetched_at: Utc::now(),
            ..Default::default()
        },
        head_sha: head_sha.map(str::to_string),
        base_sha: base_sha.map(str::to_string),
        head_in_fork,
    }
}

/// Stands in for the pull request host.
#[derive(Default)]
struct FakeHost {
    pull_requests: HashMap<u64, PullRequestLookup>,
    published: Mutex<Vec<PublishReviewRequest>>,
}

impl FakeHost {
    fn add(&mut self, lookup: PullRequestLookup) {
        self.pull_requests.insert(lookup.info.number, lookup);
    }
}

impl PullRequestProvider for FakeHost {
    fn provider_name(&self) -> &'static str {
        "github"
    }

    fn fetch_for_branch(&self, _branch_name: &str) -> Result<Option<PullRequestInfo>> {
        Ok(None)
    }

    fn fetch_by_number(&self, number: u64) -> Result<Option<PullRequestLookup>> {
        Ok(self.pull_requests.get(&number).cloned())
    }

    fn publish_review(&self, request: &PublishReviewRequest) -> Result<String> {
        self.published.lock().unwrap().push(request.clone());
        Ok(format!("published review on PR #{}", request.pr_number))
    }

    fn reply_to_thread(&self, _pr_number: u64, thread_id: &str, _body: &str) -> Result<String> {
        Ok(format!("replied to thread {thread_id}"))
    }

    fn set_thread_resolved(&self, thread_id: &str, resolved: bool) -> Result<String> {
        Ok(format!("thread {thread_id} resolved: {resolved}"))
    }
}

#[test]
fn fetching_writes_only_objects_and_refs_under_refs_glintdiff() {
    let fx = Fixture::new();
    let before = fx.untouchable_state();
    assert!(fx.glintdiff_refs().is_empty());
    // The clone's remote-tracking branch is behind the hosted base branch, and the tag on the
    // pull request's head is unknown to it. A plain `git fetch origin` would update both.
    assert_ne!(before["ref refs/remotes/origin/main"], fx.oid("main"));
    assert!(!before.contains_key("ref refs/tags/v9"));
    assert_eq!(before[".git/FETCH_HEAD"], "absent");

    let opened = fx.fetch(&fx.host(), 1).unwrap();

    assert_eq!(fx.untouchable_state(), before);
    assert_eq!(
        fx.glintdiff_refs(),
        BTreeMap::from([
            (
                "refs/glintdiff/pr/origin/1/base".to_string(),
                fx.oid("main").to_string()
            ),
            (
                "refs/glintdiff/pr/origin/1/head".to_string(),
                fx.oid("pr1").to_string()
            ),
        ])
    );
    assert_eq!(opened.head_oid, fx.oid("pr1"));
    assert_eq!(opened.target, fx.key(1).target());
    assert!(opened.notices.is_empty(), "{:?}", opened.notices);
    assert_eq!(
        opened.summary(),
        "Reviewing PR #1: feat: the answer is 42 [open]"
    );

    // A host that does not report the base commit: the base *branch* is fetched instead.
    // Git would normally also move refs/remotes/origin/main when asked for refs/heads/main.
    let mut by_branch = FakeHost::default();
    by_branch.add(lookup(
        2,
        "docs: a contribution",
        "open",
        "patch-1",
        "main",
        None,
        None,
        true,
    ));
    fx.fetch(&by_branch, 2).unwrap();
    assert_eq!(fx.untouchable_state(), before);
    assert_eq!(
        fx.glintdiff_refs()["refs/glintdiff/pr/origin/2/base"],
        fx.oid("main")
    );

    // Reviewing it, with everything the review does, still changes nothing else.
    let ws = ReviewWorkspace::open(&fx.clone, None, opened.target.clone()).unwrap();
    let (entries, _) = ws.load_file_entries().unwrap();
    for entry in &entries {
        ws.load_focused_file(&entry.stat, &DiffOptions::default(), false)
            .unwrap();
    }
    ws.list_repo_files().unwrap();
    assert_eq!(fx.untouchable_state(), before);
}

#[test]
fn a_pull_request_is_reviewed_from_its_head_tree_not_the_working_tree() {
    let fx = Fixture::new();
    let opened = fx.fetch(&fx.host(), 1).unwrap();
    let ws = ReviewWorkspace::open(&fx.clone, None, opened.target.clone()).unwrap();

    // The review is the pull request's, not the checked-out branch's.
    assert_eq!(ws.context.branch_name, "PR #1 (origin)");
    assert_eq!(ws.context.base_ref, "main");
    assert_eq!(ws.context.head_oid.as_deref(), Some(fx.oid("pr1")));
    assert_eq!(ws.target.label(), "Pull Request #1");
    assert_eq!(ws.pull_request_key(), Some(fx.key(1)));
    assert_eq!(ws.context.commits.len(), 1);
    assert_eq!(ws.context.commits[0].summary, "feat: the answer is 42");

    // The diff is merge-base(base, head) -> head: the pull request's three files, and neither
    // the base branch's later CHANGELOG.md nor the reviewer's local README.md edit.
    let (entries, summary) = ws.load_file_entries().unwrap();
    let changed: Vec<(&str, &FileChangeKind)> = entries
        .iter()
        .map(|e| (e.stat.path.as_str(), &e.stat.kind))
        .collect();
    assert_eq!(
        changed,
        [
            ("docs/logo.svg", &FileChangeKind::Added),
            ("src/extra.rs", &FileChangeKind::Added),
            ("src/lib.rs", &FileChangeKind::Modified),
        ]
    );
    assert_eq!(summary.total_files, 3);
    assert!(entries.iter().all(|e| !e.stat.is_untracked));

    // The working tree has `7` in src/lib.rs; the pull request says 41 -> 42.
    let lib = entries
        .iter()
        .find(|e| e.stat.path == "src/lib.rs")
        .unwrap();
    let focused = ws
        .load_focused_file(&lib.stat, &DiffOptions::default(), false)
        .unwrap();
    assert!(focused.blobs.old_text.contains("41"));
    assert!(focused.blobs.new_text.contains("42"));
    assert!(!focused.blobs.new_text.contains('7'));

    // Full-file view reads the head tree too: a changed file, an unchanged file, and a file
    // that exists only in the pull request.
    assert!(
        ws.load_source_file("src/lib.rs", false)
            .unwrap()
            .blob
            .text
            .contains("42")
    );
    assert_eq!(
        ws.load_source_file("README.md", false).unwrap().blob.text,
        "# App\n"
    );
    let logo = ws.load_source_file("docs/logo.svg", false).unwrap();
    assert!(logo.blob.text.starts_with("<svg"));
    assert!(
        logo.preview.is_some(),
        "an image added by the PR is previewable"
    );

    // The file list is the head tree: no untracked or ignored local file, no file of the
    // newer base branch.
    let files = ws.list_repo_files().unwrap();
    assert_eq!(
        files,
        [
            ".gitignore",
            "README.md",
            "docs/guide.md",
            "docs/logo.svg",
            "src/extra.rs",
            "src/lib.rs"
        ]
    );

    // The pull request is cached for the session, so the PR tab and publishing have it.
    let external = ws
        .load_cached_external_context(&Default::default())
        .unwrap();
    let pr = external.pull_request.expect("cached pull request");
    assert_eq!(
        (pr.number, pr.title.as_str()),
        (1, "feat: the answer is 42")
    );

    // The checked-out branch keeps its own review session.
    let branch = ReviewWorkspace::open(&fx.clone, None, DiffTarget::BranchAndWorkingTree).unwrap();
    assert_eq!(branch.context.branch_name, "local-work");
    assert_ne!(branch.session.id, ws.session.id);
    assert!(
        branch
            .load_cached_external_context(&Default::default())
            .unwrap()
            .pull_request
            .is_none()
    );
}

#[test]
fn the_assistant_tools_read_the_pull_request_not_the_working_tree() {
    let fx = Fixture::new();
    let opened = fx.fetch(&fx.host(), 1).unwrap();
    let ws = ReviewWorkspace::open(&fx.clone, None, opened.target).unwrap();
    let tools = ReviewTools::new(&ws, "test-agent");

    let summary = tools.call("get_review_summary", &json!({})).unwrap();
    assert!(summary.contains("\"branch\": \"feature\""), "{summary}");
    assert!(
        summary.contains("\"target\": \"Pull Request #1\""),
        "{summary}"
    );

    for source in ["working_tree", "head"] {
        let text = tools
            .call(
                "read_repo_file",
                &json!({"path": "src/lib.rs", "source": source}),
            )
            .unwrap();
        assert!(
            text.contains("42") && !text.contains('7'),
            "{source}: {text}"
        );
    }
    let base = tools
        .call(
            "read_repo_file",
            &json!({"path": "src/lib.rs", "source": "base"}),
        )
        .unwrap();
    assert!(base.contains("41"), "{base}");

    // A file only the pull request has is readable; local files it does not have are not,
    // whether untracked or ignored.
    assert!(
        tools
            .call("read_repo_file", &json!({"path": "src/extra.rs"}))
            .unwrap()
            .contains("pub fn extra")
    );
    for local_only in ["notes.txt", ".env"] {
        let err = tools
            .call("read_repo_file", &json!({"path": local_only}))
            .unwrap_err();
        assert!(
            err.contains("not a tracked or non-ignored file"),
            "{local_only}: {err}"
        );
        assert!(!err.contains("super-secret"));
    }

    let diff = tools
        .call("get_file_diff", &json!({"path": "src/lib.rs"}))
        .unwrap();
    assert!(diff.contains("42") && diff.contains("41"), "{diff}");
}

#[test]
fn issues_are_deduced_from_the_pull_request_never_from_the_review_name() {
    use glintdiff_core::autolinks::Autolink;
    use glintdiff_core::references::ReferenceSource;

    let fx = Fixture::new();
    let mut host = FakeHost::default();
    host.add(lookup(
        1,
        "feat: the answer is 42",
        "open",
        "feat/PROJ-9-the-answer",
        "main",
        Some(fx.oid("pr1")),
        Some(fx.oid("main")),
        false,
    ));
    let opened = fx.fetch(&host, 1).unwrap();
    let ws = ReviewWorkspace::open(&fx.clone, None, opened.target).unwrap();
    for prefix in ["PROJ-", "PR-"] {
        ws.store
            .upsert_autolink(&Autolink {
                key_prefix: prefix.into(),
                url_template: format!("https://jira.example.com/browse/{prefix}<num>"),
                is_alphanumeric: false,
            })
            .unwrap();
    }

    // The branch that names the issue is the pull request's head branch. "PR #1 (origin)" is
    // the review's name: nothing in it is a reference.
    let external = ws
        .load_cached_external_context(&Default::default())
        .unwrap();
    let keys: Vec<&str> = external.references.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, ["PROJ-9"]);
    assert_eq!(external.references[0].sources, [ReferenceSource::Branch]);
    assert_eq!(
        external
            .primary_issue
            .as_ref()
            .map(|issue| issue.key.as_str()),
        Some("PROJ-9")
    );
    // The review's own pull request is the pull request, with its link.
    let pr = external.pull_request.expect("the reviewed pull request");
    assert_eq!(pr.url, "https://github.com/acme/app/pull/1");
}

#[test]
fn publishing_from_a_pull_request_review_targets_that_pull_request_and_the_commit_read() {
    use glintdiff_core::providers::{ReviewVerdict, build_publish_request_from_comments};

    let fx = Fixture::new();
    // The pull request belongs to a second remote, not to `origin`.
    git(
        &fx.clone,
        &["remote", "add", "upstream", fx.hosted.to_str().unwrap()],
    );
    git(
        &fx.clone,
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/me/fork.git",
        ],
    );
    let key = PullRequestKey::new("upstream", 1).unwrap();
    let opened = fetch_for_review(
        &fx.repo(),
        &fx.store(),
        &key,
        "acme/app",
        &fx.host(),
        &AtomicBool::new(false),
    )
    .unwrap();
    let ws = ReviewWorkspace::open(&fx.clone, None, opened.target).unwrap();

    // Sync, publish and replies go to the remote the pull request was fetched from.
    assert_eq!(
        ws.review_remote_url().as_deref(),
        Some(fx.hosted.to_str().unwrap())
    );
    // The request is for the cached pull request's number, pinned to the commit that was
    // read: the author may have pushed since.
    let pr = ws
        .load_cached_external_context(&Default::default())
        .unwrap()
        .pull_request
        .unwrap();
    let request = build_publish_request_from_comments(
        pr.number,
        ReviewVerdict::Comment,
        "",
        &[],
        &glintdiff_core::comment_labels::LabelSet::system(),
        &Default::default(),
    )
    .confirmed_for(&pr);
    assert_eq!(request.commit_id, None);
    let sent = ws.pinned_publish_request(&request);
    assert_eq!(sent.pr_number, 1);
    assert_eq!(sent.commit_id.as_deref(), Some(fx.oid("pr1")));

    // It is sent to no other pull request.
    let mut other = request.clone();
    other.pr_number = 2;
    let refused = ws.publish_review_to_pr(&Default::default(), &other);
    let Err(glintdiff_core::error::CoreError::NotAsConfirmed(why)) = refused else {
        panic!("{refused:?}");
    };
    assert!(why.contains("this is the review of PR #1 now"), "{why}");

    // Nor to #1 of another repository, once the remote it was fetched from leads there. That
    // `origin` is the right one by then does not help: it is not where the review is sent.
    for (remote, url) in [
        ("origin", "https://github.com/acme/app.git"),
        ("upstream", "https://github.com/someone/else.git"),
    ] {
        git(&fx.clone, &["remote", "set-url", remote, url]);
    }
    let moved = ReviewWorkspace::open(&fx.clone, None, ws.target.clone()).unwrap();
    // No GitHub login is looked for and no host is asked: the MCP server it names is not there.
    let mut nowhere = glintdiff_core::config::AppConfig::default();
    nowhere.github.backend = glintdiff_core::config::GitHubBackend::Mcp;
    let refused = moved.publish_review_to_pr(&nowhere, &request);
    let Err(glintdiff_core::error::CoreError::NotAsConfirmed(why)) = refused else {
        panic!("{refused:?}");
    };
    assert!(
        why.contains("github.com/acme/app") && why.contains("github.com/someone/else"),
        "{why}"
    );
    git(
        &fx.clone,
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/me/fork.git",
        ],
    );

    // A branch review leaves the commit to the host: its local head need not be pushed.
    let branch = ReviewWorkspace::open(&fx.clone, None, DiffTarget::BranchAndWorkingTree).unwrap();
    assert_eq!(branch.pinned_publish_request(&request).commit_id, None);
    assert_eq!(
        branch.review_remote_url().as_deref(),
        Some("https://example.invalid/me/fork.git")
    );
}

#[test]
fn triage_rules_come_from_the_pull_request_not_the_working_tree() {
    use glintdiff_core::classify::TriageBucket;

    let fx = Fixture::new();
    // The pull request marks its new file as generated; the checked-out branch says the
    // opposite about another file.
    git(&fx.author, &["checkout", "feature"]);
    write(
        &fx.author,
        ".gitattributes",
        "src/extra.rs linguist-generated\n",
    );
    git(&fx.author, &["add", "."]);
    git(&fx.author, &["commit", "-m", "chore: mark generated"]);
    let head = git_output(&fx.author, &["rev-parse", "HEAD"]);
    git(&fx.author, &["push", "origin", "feature:refs/pull/1/head"]);
    write(
        &fx.clone,
        ".gitattributes",
        "src/lib.rs linguist-generated\n",
    );

    let mut host = fx.host();
    host.pull_requests.get_mut(&1).unwrap().head_sha = Some(head);
    let opened = fx.fetch(&host, 1).unwrap();
    let ws = ReviewWorkspace::open(&fx.clone, None, opened.target).unwrap();
    let (entries, _) = ws.load_file_entries().unwrap();
    let bucket = |path: &str| {
        entries
            .iter()
            .find(|e| e.stat.path == path)
            .unwrap_or_else(|| panic!("{path} is changed"))
            .base_bucket
    };
    assert_eq!(bucket("src/extra.rs"), TriageBucket::GeneratedOrBinary);
    assert_eq!(bucket("src/lib.rs"), TriageBucket::Source);
}

#[test]
fn a_fork_pull_request_is_fetched_from_the_base_repository() {
    let fx = Fixture::new();
    // The fork's branch does not exist in the hosted repository: only refs/pull/2/head does.
    let heads = git_output(&fx.hosted, &["for-each-ref", "--format=%(refname)"]);
    assert!(
        !heads.contains("patch-1") && !heads.contains("fork-work"),
        "{heads}"
    );

    let opened = fx.fetch(&fx.host(), 2).unwrap();
    assert!(opened.head_in_fork);
    assert_eq!(opened.head_oid, fx.oid("pr2"));
    assert_eq!(
        opened.summary(),
        "Reviewing PR #2 from a fork: docs: a contribution [open]"
    );

    let ws = ReviewWorkspace::open(&fx.clone, None, opened.target).unwrap();
    let (entries, _) = ws.load_file_entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].stat.path, "README.md");
    let focused = ws
        .load_focused_file(&entries[0].stat, &DiffOptions::default(), false)
        .unwrap();
    assert!(focused.blobs.new_text.contains("From a fork."));
    assert!(!focused.blobs.new_text.contains("Staged locally."));
}

#[test]
fn a_merged_pull_request_still_shows_what_it_changed() {
    let fx = Fixture::new();
    let opened = fx.fetch(&fx.host(), 3).unwrap();
    assert_eq!(opened.notices, ["already merged"]);
    assert_eq!(
        opened.summary(),
        "Reviewing PR #3: feat: merged work [merged] · already merged"
    );

    // Its head is part of the base branch now; the base it is compared with is the one from
    // before the merge.
    let ws = ReviewWorkspace::open(&fx.clone, None, opened.target).unwrap();
    assert_eq!(
        ws.context.merge_base_oid.as_deref(),
        Some(fx.oid("main_before_merge"))
    );
    let (entries, _) = ws.load_file_entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].stat.path, "src/merged.rs");
}

#[test]
fn an_explicit_base_overrides_the_pull_request_base() {
    let fx = Fixture::new();
    let opened = fx.fetch(&fx.host(), 1).unwrap();
    // Against the pull request's own head there is nothing to review.
    let ws = ReviewWorkspace::open(&fx.clone, Some(fx.oid("pr1")), opened.target.clone()).unwrap();
    assert_eq!(ws.context.base_ref, fx.oid("pr1"));
    assert!(ws.load_file_entries().unwrap().0.is_empty());

    let err = ReviewWorkspace::open(&fx.clone, Some("no-such-ref"), opened.target)
        .err()
        .expect("an unknown --base fails")
        .to_string();
    assert!(err.contains("no-such-ref"), "{err}");
}

#[test]
fn a_base_branch_that_is_gone_does_not_stop_the_review() {
    let fx = Fixture::new();
    let mut host = FakeHost::default();
    host.add(lookup(
        1,
        "feat: the answer is 42",
        "closed",
        "feature",
        "release/gone",
        Some(fx.oid("pr1")),
        None,
        false,
    ));

    let opened = fx.fetch(&host, 1).unwrap();
    assert_eq!(opened.head_oid, fx.oid("pr1"));
    assert_eq!(
        opened.notices,
        [
            "closed without being merged",
            "its base 'release/gone' could not be fetched, so it is compared with the closest \
             local base branch (choose one with --base)"
        ]
    );
    assert_eq!(
        fx.glintdiff_refs().keys().collect::<Vec<_>>(),
        ["refs/glintdiff/pr/origin/1/head"]
    );

    // The usual base cascade takes over: here the default branch as the clone knows it.
    let ws = ReviewWorkspace::open(&fx.clone, None, opened.target).unwrap();
    assert_eq!(ws.context.base_ref, "main");
    let (entries, _) = ws.load_file_entries().unwrap();
    assert_eq!(entries.len(), 3);
}

#[test]
fn a_force_pushed_head_is_followed_and_applied_only_on_reload() {
    let fx = Fixture::new();
    let host = fx.host();
    let opened = fx.fetch(&host, 1).unwrap();
    let mut ws = ReviewWorkspace::open(&fx.clone, None, opened.target.clone()).unwrap();
    assert_eq!(ws.load_file_entries().unwrap().0.len(), 3);

    // The author rewrites the branch: the new head is not a descendant of the old one.
    git(&fx.author, &["checkout", "-B", "feature", fx.oid("main")]);
    write(&fx.author, "src/rewritten.rs", "pub fn rewritten() {}\n");
    git(&fx.author, &["add", "."]);
    git(&fx.author, &["commit", "-m", "feat: rewritten"]);
    let rewritten = git_output(&fx.author, &["rev-parse", "HEAD"]);
    git(
        &fx.author,
        &["push", "--force", "origin", "feature:refs/pull/1/head"],
    );

    let refreshed = fx.fetch(&host, 1).unwrap();
    assert_eq!(refreshed.head_oid, rewritten);
    assert_eq!(
        fx.glintdiff_refs()["refs/glintdiff/pr/origin/1/head"],
        rewritten
    );

    // The open review keeps showing what it was opened at until it is reloaded.
    assert_eq!(ws.context.head_oid.as_deref(), Some(fx.oid("pr1")));
    assert_eq!(ws.load_file_entries().unwrap().0.len(), 3);
    ws.reload(None).unwrap();
    assert_eq!(ws.context.head_oid.as_deref(), Some(rewritten.as_str()));
    let (entries, _) = ws.load_file_entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].stat.path, "src/rewritten.rs");
}

/// A Review Queue row of `acme/app #1` whose host lists `head`, joined with a local session
/// last opened at `opened`.
fn queue_row(head: &str, opened: Option<String>) -> glintdiff_core::review_queue::QueueRow {
    use glintdiff_core::review_queue::{
        Involvement, Known, LocalFacts, QueueAuthor, QueueItem, QueueItemKey, QueueRow,
    };
    let at = Utc::now();
    QueueRow {
        item: QueueItem {
            key: QueueItemKey {
                host: "github.com".to_string(),
                repo_path: "acme/app".to_string(),
                number: 1,
            },
            node_id: "PR_1".to_string(),
            url: "https://github.com/acme/app/pull/1".to_string(),
            title: "The answer".to_string(),
            author: QueueAuthor {
                login: "maria".to_string(),
                is_bot: false,
            },
            is_draft: false,
            created_at: at,
            updated_at: at,
            base_ref: "main".to_string(),
            head_oid: head.to_string(),
            labels: Vec::new(),
            assignees: Vec::new(),
            size: None,
            review_decision: None,
            requested: Vec::new(),
            involvement: Involvement {
                review_requested: true,
                reviewed: false,
            },
            my_review: None,
            threads: Known::Unknown,
            ci: Known::Unknown,
        },
        local: Known::Known(LocalFacts {
            clone: Some(PathBuf::from("/repos/app")),
            remote: Some("origin".to_string()),
            repository: None,
            reviewed_files: 0,
            flagged_files: 0,
            open_comments: 0,
            unpublished_comments: 0,
            last_opened_head: opened,
        }),
    }
}

#[test]
fn opening_a_pull_request_records_the_head_the_review_queue_compares_with() {
    use glintdiff_core::review_queue::changed_since_opened;

    let fx = Fixture::new();
    let host = fx.host();
    let opened = fx.fetch(&host, 1).unwrap();
    let ws = ReviewWorkspace::open(&fx.clone, None, opened.target.clone()).unwrap();
    let db = ws.git.git_common_dir().join("glintdiff.db");
    drop(ws);

    // The review session was opened at the pull request's head, and a glance reads it back.
    let glance = ReviewStore::glance(&db, "PR #1 (origin)").unwrap();
    assert_eq!(glance.last_opened_head.as_deref(), Some(fx.oid("pr1")));

    // The host still lists that head: not changed. A new head on the host: changed.
    let row = queue_row(fx.oid("pr1"), glance.last_opened_head.clone());
    assert_eq!(changed_since_opened(&row), Some(false));
    let row = queue_row("0123abcd", glance.last_opened_head);
    assert_eq!(changed_since_opened(&row), Some(true));
}

#[test]
fn a_sync_refreshes_the_cached_pull_request_and_reports_new_commits_without_fetching() {
    let fx = Fixture::new();
    let mut host = fx.host();
    let opened = fx.fetch(&host, 1).unwrap();
    let ws = ReviewWorkspace::open(&fx.clone, None, opened.target).unwrap();
    let refs_before = fx.glintdiff_refs();

    // Nothing moved: the metadata is refreshed and there is nothing to report.
    host.pull_requests.get_mut(&1).unwrap().info.title = "feat: the answer is 42 (v2)".into();
    let (pr, moved) = ws.sync_pull_request(&fx.key(1), &host).unwrap();
    assert_eq!(pr.title, "feat: the answer is 42 (v2)");
    assert_eq!(moved, None);
    let cached = ws
        .load_cached_external_context(&Default::default())
        .unwrap()
        .pull_request
        .unwrap();
    assert_eq!(cached.title, "feat: the answer is 42 (v2)");

    // The author pushed: the host reports another head. The sync says so and fetches nothing.
    host.pull_requests.get_mut(&1).unwrap().head_sha =
        Some("feedfacefeedfacefeedfacefeedfacefeedface".into());
    let (_, moved) = ws.sync_pull_request(&fx.key(1), &host).unwrap();
    assert_eq!(
        moved.as_deref(),
        Some("PR #1 has new commits (feedface): open it again to fetch them")
    );
    assert_eq!(fx.glintdiff_refs(), refs_before);

    // The URL the host gave is what reopens it.
    assert_eq!(
        reopen_reference(Some(&cached)).as_deref(),
        Some("https://github.com/acme/app/pull/1")
    );
    assert_eq!(reopen_reference(None), None);
}

#[test]
fn an_unknown_pull_request_and_a_missing_head_say_what_is_wrong() {
    let fx = Fixture::new();
    let before = fx.untouchable_state();
    let host = fx.host();

    let err = fx.fetch(&host, 77).unwrap_err().to_string();
    assert_eq!(
        err,
        "PR #77 was not found in acme/app. Check the number. If the repository is private, sign \
         in first: run `gh auth login`, or set GITHUB_TOKEN to a token that can read it."
    );

    // The host knows the pull request, but the remote does not publish its head.
    let mut host = FakeHost::default();
    host.add(lookup(
        88, "ghost", "open", "ghost", "main", None, None, false,
    ));
    let err = fx.fetch(&host, 88).unwrap_err().to_string();
    assert!(
        err.starts_with(
            "The remote 'origin' does not publish PR #88 as refs/pull/88/head, so it cannot be \
             fetched. Git said: "
        ),
        "{err}"
    );

    assert!(fx.glintdiff_refs().is_empty());
    assert_eq!(fx.untouchable_state(), before);
}

#[test]
fn a_cancelled_fetch_stops_and_leaves_nothing_behind() {
    let fx = Fixture::new();
    let cancelled = AtomicBool::new(true);
    let err = fetch_for_review(
        &fx.repo(),
        &fx.store(),
        &fx.key(1),
        "acme/app",
        &fx.host(),
        &cancelled,
    )
    .unwrap_err()
    .to_string();
    assert_eq!(err, "Fetching PR #1 was cancelled.");
    assert!(fx.glintdiff_refs().is_empty());
}

#[test]
fn a_pull_request_that_was_pruned_says_how_to_get_it_back() {
    let fx = Fixture::new();
    let opened = fx.fetch(&fx.host(), 1).unwrap();
    // Reopening needs no host: the refs and the review database are enough.
    ReviewWorkspace::open(&fx.clone, None, opened.target.clone()).unwrap();

    fx.repo()
        .delete_owned_refs(&[fx.key(1).head_ref(), fx.key(1).base_ref()])
        .unwrap();
    let err = ReviewWorkspace::open(&fx.clone, None, opened.target)
        .err()
        .expect("the head is gone")
        .to_string();
    assert_eq!(
        err,
        "PR #1 is not fetched in this repository (fetched pull requests are removed 30 days after \
         they were last opened). Open it again to fetch it: # in the app, or --pr 1."
    );
}

#[test]
fn pruning_deletes_only_stale_refs_under_refs_glintdiff_pr() {
    let fx = Fixture::new();
    let host = fx.host();
    for number in [1, 2, 3] {
        let opened = fx.fetch(&host, number).unwrap();
        ReviewWorkspace::open(&fx.clone, None, opened.target).unwrap();
    }
    // Refs GlintDiff did not make, inside and outside its namespace, and a pull request ref
    // with no review session.
    let head = git_output(&fx.clone, &["rev-parse", "HEAD"]);
    for name in [
        "refs/glintdiff/other/keep",
        "refs/glintdiff/pr/not-a-pull-request",
        "refs/glintdiff/pr/origin/9/head",
        "refs/heads/old-branch",
        "refs/tags/old-tag",
        "refs/remotes/origin/old",
    ] {
        git(&fx.clone, &["update-ref", name, &head]);
    }
    let before = fx.untouchable_state();
    let git_repo = fx.repo();
    let store = fx.store();

    // Nothing is stale yet, except the ref no review ever used.
    let pruned = prune_stale_refs(&git_repo, &store, &fx.key(1), Utc::now()).unwrap();
    assert_eq!(pruned, ["refs/glintdiff/pr/origin/9/head"]);

    // A month later every pull request is stale except the one being opened.
    let later = Utc::now() + Duration::days(PRUNE_AFTER_DAYS + 1);
    let mut pruned = prune_stale_refs(&git_repo, &store, &fx.key(2), later).unwrap();
    pruned.sort();
    assert_eq!(
        pruned,
        [
            "refs/glintdiff/pr/origin/1/base",
            "refs/glintdiff/pr/origin/1/head",
            "refs/glintdiff/pr/origin/3/base",
            "refs/glintdiff/pr/origin/3/head",
        ]
    );
    assert!(
        pruned
            .iter()
            .all(|name| name.starts_with("refs/glintdiff/pr/"))
    );
    assert_eq!(
        fx.glintdiff_refs().keys().collect::<Vec<_>>(),
        [
            "refs/glintdiff/other/keep",
            "refs/glintdiff/pr/not-a-pull-request",
            "refs/glintdiff/pr/origin/2/base",
            "refs/glintdiff/pr/origin/2/head",
        ]
    );
    // Every ref outside the namespace, HEAD, the index and the working tree are as they were.
    assert_eq!(fx.untouchable_state(), before);

    // The review state of a pruned pull request is kept, and it can be fetched again.
    let key = fx.key(1);
    assert!(
        store
            .get_session_by_branch(&key.review_name())
            .unwrap()
            .is_some()
    );
    fx.fetch(&host, 1).unwrap();
    assert!(fx.glintdiff_refs().contains_key(&key.head_ref()));

    // Deleting is refused outside the namespace, whatever asks for it.
    let err = git_repo
        .delete_owned_refs(&["refs/heads/old-branch".to_string()])
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("refusing to delete 'refs/heads/old-branch'"),
        "{err}"
    );
    assert_eq!(fx.untouchable_state(), before);
}

#[test]
fn opening_a_pull_request_prunes_stale_ones() {
    let fx = Fixture::new();
    let host = fx.host();
    // A pull request ref left behind with no review session is removed by the next open.
    let head = git_output(&fx.clone, &["rev-parse", "HEAD"]);
    git(
        &fx.clone,
        &["update-ref", "refs/glintdiff/pr/origin/9/head", &head],
    );
    fx.fetch(&host, 1).unwrap();
    assert_eq!(
        fx.glintdiff_refs().keys().collect::<Vec<_>>(),
        [
            "refs/glintdiff/pr/origin/1/base",
            "refs/glintdiff/pr/origin/1/head"
        ]
    );
}
