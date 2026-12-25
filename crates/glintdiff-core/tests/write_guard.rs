//! What is confirmed for a pull request reaches that pull request or nobody: the remote, the
//! pull request that was read and the one that was confirmed can each be another by the time a
//! review is sent. The hosts here are servers of this process.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use glintdiff_core::ReviewWorkspace;
use glintdiff_core::assistant::testing::{MockReply, MockServer};
use glintdiff_core::comment_labels::LabelSet;
use glintdiff_core::config::{AppConfig, GitHubBackend, McpServerConfig};
use glintdiff_core::error::{CoreError, Result};
use glintdiff_core::git::DiffTarget;
use glintdiff_core::providers::{
    PublishReviewRequest, PullRequestInfo, PullRequestLookup, PullRequestProvider, ReviewVerdict,
    build_publish_request_from_comments,
};
use glintdiff_core::pull_request::PullRequestKey;
use glintdiff_core::refs::list_refs;

const APP: &str = "https://github.com/acme/app/pull/7";
const ELSE: &str = "https://github.com/someone/else/pull/7";

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

/// A repository with `origin` at `remote`, on a branch `feat` one commit ahead of `main`.
fn repo(remote: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    git(dir.path(), &["remote", "add", "origin", remote]);
    std::fs::write(dir.path().join("a"), "1\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-qm", "one"]);
    git(dir.path(), &["checkout", "-qb", "feat"]);
    std::fs::write(dir.path().join("a"), "2\n").unwrap();
    git(dir.path(), &["commit", "-qam", "two"]);
    dir
}

fn move_remote(dir: &tempfile::TempDir, url: &str) {
    git(dir.path(), &["remote", "set-url", "origin", url]);
}

fn open(dir: &tempfile::TempDir) -> ReviewWorkspace {
    ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap()
}

/// #7 of `origin` as it was fetched: the commits of `feat`.
fn open_fetched(dir: &tempfile::TempDir) -> (ReviewWorkspace, PullRequestKey) {
    for (name, commit) in [("head", "feat"), ("base", "main")] {
        let name = format!("refs/glintdiff/pr/origin/7/{name}");
        git(dir.path(), &["update-ref", &name, commit]);
    }
    let key = PullRequestKey::new("origin", 7).unwrap();
    let ws = ReviewWorkspace::open(dir.path(), None, key.target()).unwrap();
    (ws, key)
}

fn read_from(url: &str) -> PullRequestInfo {
    PullRequestInfo {
        provider: "github".into(),
        number: 7,
        url: url.into(),
        ..Default::default()
    }
}

fn store(ws: &ReviewWorkspace, url: &str) {
    ws.store
        .upsert_pr_cache(ws.session.id, &read_from(url))
        .unwrap();
}

fn stored_url(ws: &ReviewWorkspace) -> String {
    ws.store.get_pr_cache(ws.session.id).unwrap().unwrap().url
}

/// The review as it was confirmed while the pull request at `url` was shown.
fn confirmed(url: &str) -> PublishReviewRequest {
    build_publish_request_from_comments(
        7,
        ReviewVerdict::Comment,
        "In short",
        &[],
        &LabelSet::system(),
        &Default::default(),
    )
    .confirmed_for(&read_from(url))
}

/// A host that only counts what it is asked for.
fn counting_host() -> MockServer {
    MockServer::start(vec![MockReply::json(500, serde_json::json!({})); 8])
}

fn config_for(url: String, host_setting: Option<&str>) -> AppConfig {
    let mut config = AppConfig::default();
    config.github.backend = GitHubBackend::Mcp;
    config.github.host = host_setting.map(str::to_string);
    let server = McpServerConfig::StreamableHttp {
        url,
        bearer_token_env: None,
        headers: Default::default(),
    };
    config.mcp_servers.insert("github".into(), server);
    config
}

/// Sends `request` and says why nothing went out, or `None` when the host was asked.
fn refused(
    ws: &ReviewWorkspace,
    host_setting: Option<&str>,
    request: &PublishReviewRequest,
) -> Option<String> {
    let host = counting_host();
    let sent = ws.publish_review_to_pr(&config_for(host.url(), host_setting), request);
    match sent {
        Err(CoreError::NotAsConfirmed(why)) => {
            assert!(host.requests().is_empty(), "refused after asking: {why}");
            assert!(why.starts_with("Nothing was sent"), "{why}");
            Some(why)
        }
        other => {
            assert!(!host.requests().is_empty(), "{other:?}");
            None
        }
    }
}

/// A host that answers for one pull request.
struct Host {
    url: &'static str,
    head: Option<String>,
}

impl PullRequestProvider for Host {
    fn provider_name(&self) -> &'static str {
        "github"
    }
    fn fetch_for_branch(&self, _: &str) -> Result<Option<PullRequestInfo>> {
        Ok(Some(read_from(self.url)))
    }
    fn fetch_by_number(&self, _: u64) -> Result<Option<PullRequestLookup>> {
        Ok(Some(PullRequestLookup {
            info: read_from(self.url),
            head_sha: self.head.clone(),
            base_sha: None,
            head_in_fork: false,
        }))
    }
    fn publish_review(&self, _: &PublishReviewRequest) -> Result<String> {
        unreachable!("a sync sends nothing")
    }
    fn reply_to_thread(&self, _: u64, _: &str, _: &str) -> Result<String> {
        unreachable!("a sync sends nothing")
    }
    fn set_thread_resolved(&self, _: &str, _: bool) -> Result<String> {
        unreachable!("a sync sends nothing")
    }
}

/// A sync asks the remote for the number alone. When it leads to another repository by now,
/// what that has under the number is not kept in place of the pull request under review.
#[test]
fn a_sync_does_not_put_another_repositorys_pull_request_in_place_of_the_fetched_one() {
    let dir = repo("https://github.com/acme/app.git");
    let (ws, key) = open_fetched(&dir);
    store(&ws, APP);
    move_remote(&dir, "https://github.com/someone/else.git");
    for head in [Some("f".repeat(40)), None] {
        let host = Host { url: ELSE, head };
        let why = match ws.sync_pull_request(&key, &host) {
            Err(e) => e.to_string(),
            Ok(kept) => panic!("{kept:?}"),
        };
        for part in ["github.com/acme/app", "github.com/someone/else", "again"] {
            assert!(why.contains(part), "{part}: {why}");
        }
        assert_eq!(stored_url(&ws), APP);
        assert!(refused(&ws, None, &confirmed(APP)).is_some());
        assert!(refused(&ws, None, &confirmed(ELSE)).is_some());
    }

    // The commit under review under another name is the same pull request: a rename.
    let head = ws.context.head_oid.clone();
    ws.sync_pull_request(&key, &Host { url: ELSE, head })
        .unwrap();
    assert_eq!(stored_url(&ws), ELSE);
    // New commits of the pull request itself are said as before.
    let head = Some("f".repeat(40));
    let (_, moved) = ws
        .sync_pull_request(&key, &Host { url: ELSE, head })
        .unwrap();
    assert!(moved.is_some_and(|moved| moved.contains("new commits")));
}

/// Whatever was stored between the confirmation and the send, by a sync here or by another
/// program: the review goes to the pull request the reviewer read, or nowhere.
#[test]
fn a_review_goes_only_to_the_pull_request_it_was_confirmed_for() {
    let dir = repo("https://github.com/someone/else.git");
    let ws = open(&dir);
    store(&ws, ELSE);
    let why = refused(&ws, None, &confirmed(APP)).expect("not the one that was confirmed");
    for part in ["github.com/acme/app", "github.com/someone/else"] {
        assert!(why.contains(part), "{part}: {why}");
    }
    assert_eq!(refused(&ws, None, &confirmed(ELSE)), None);
    // It is not let through for not saying what it was confirmed for.
    let unsaid = refused(&ws, None, &confirmed(""));
    assert!(unsaid.is_some());
}

/// After a rename the advice of the refusal works in the program that runs: the address of the
/// remote is the one it has now, not the one it had when the repository was opened.
#[test]
fn a_new_address_of_the_remote_counts_at_once() {
    let new = "https://github.com/acme/new-name/pull/7";
    let dir = repo("https://github.com/acme/app.git");
    let ws = open(&dir);
    // The host follows the old name and answers with the new one.
    store(&ws, new);
    let why = refused(&ws, None, &confirmed(new)).expect("the remote has the old name");
    for part in [
        "github.com/acme/new-name",
        "github.com/acme/app",
        "renamed",
        "git remote set-url",
    ] {
        assert!(why.contains(part), "{part}: {why}");
    }
    move_remote(&dir, "https://github.com/acme/new-name.git");
    assert_eq!(refused(&ws, None, &confirmed(new)), None);

    // It is no way round the other rules: a review that was confirmed is refused where the
    // remote leads by now, also once a sync has read the pull request there.
    move_remote(&dir, "https://github.com/someone/else.git");
    assert!(refused(&ws, None, &confirmed(new)).is_some());
    store(&ws, ELSE);
    assert!(refused(&ws, None, &confirmed(new)).is_some());

    // A linked worktree reads the same configuration.
    let linked = tempfile::tempdir().unwrap();
    let at = linked.path().join("wt");
    let path = at.to_str().unwrap();
    git(dir.path(), &["worktree", "add", "-q", "-b", "other", path]);
    let ws = ReviewWorkspace::open(&at, None, DiffTarget::BranchAndWorkingTree).unwrap();
    move_remote(&dir, "https://github.com/acme/app.git");
    assert_eq!(
        ws.review_remote_url().as_deref(),
        Some("https://github.com/acme/app.git")
    );
}

/// The remote a pull request was fetched through can be renamed or removed. A write and a sync
/// name it, and say what to do about it.
#[test]
fn a_fetched_pull_request_names_the_remote_that_is_gone() {
    let dir = repo("https://github.com/acme/app.git");
    let (ws, _) = open_fetched(&dir);
    store(&ws, APP);
    git(dir.path(), &["remote", "rename", "origin", "upstream"]);
    let host = counting_host();
    let config = config_for(host.url(), None);
    let says = |why: &str| {
        for part in [
            "PR #7",
            "remote origin",
            "git remote",
            "open the pull request again",
        ] {
            assert!(why.contains(part), "{part}: {why}");
        }
    };
    says(&refused(&ws, None, &confirmed(APP)).expect("there is no such remote"));
    let report = ws.sync_external_context(&config).unwrap();
    assert!(
        !report.warnings.is_empty(),
        "a sync that asked nobody says so"
    );
    says(&report.warnings[0]);
    let glintdiff_core::overview::HostState::Failed(failure) = &report.host else {
        panic!("{:?}", report.host);
    };
    says(&failure.message);
    assert!(host.requests().is_empty());
    assert_eq!(stored_url(&ws), APP, "nothing is lost");

    // With its name back everything goes on.
    git(dir.path(), &["remote", "rename", "upstream", "origin"]);
    assert_eq!(refused(&ws, None, &confirmed(APP)), None);
}

/// The host of an SSH remote can be a name of the user's SSH configuration. The advice for that
/// is the setting: another address would take the remote away from its key.
#[test]
fn an_ssh_name_of_the_host_is_answered_with_the_setting() {
    let dir = repo("git@github.com-work:acme/app.git");
    let ws = open(&dir);
    store(&ws, APP);
    let why = refused(&ws, None, &confirmed(APP)).expect("github.com-work is not github.com");
    for part in [
        "github.com-work",
        "SSH",
        "[github]",
        "host = \"github.com\"",
    ] {
        assert!(why.contains(part), "{part}: {why}");
    }
    assert!(!why.contains("set-url"), "{why}");
    assert_eq!(refused(&ws, Some("github.com"), &confirmed(APP)), None);

    // It is no advice for a web address, nor where only the repository is another.
    for remote in [
        "https://git.example.com/acme/app.git",
        "git@github.com:acme/old-name.git",
    ] {
        move_remote(&dir, remote);
        let why = refused(&ws, None, &confirmed(APP)).unwrap();
        assert!(why.contains("set-url") && !why.contains("SSH"), "{why}");
    }
}

/// `[github] host` may be written with a port or a slash at its end. A port counts only
/// against another port: most addresses do not say one.
#[test]
fn a_port_or_a_slash_in_the_host_setting_does_not_block_what_is_written() {
    const PLAIN: &str = "https://git.example.com/acme/app/pull/7";
    const PORT: &str = "https://git.example.com:8443/acme/app/pull/7";
    const REMOTE: &str = "https://git.example.com/acme/app.git";
    const SSH: &str = "ssh://git@git.example.com:2222/acme/app.git";
    // The pull request, the remote, the setting, and whether it is sent.
    let cases = [
        (
            PORT,
            "https://git.example.com:8443/acme/app.git",
            Some("git.example.com:8443"),
            true,
        ),
        (PORT, SSH, Some("git.example.com:8443"), true),
        (PLAIN, SSH, Some("git.example.com:8443"), true),
        (PORT, REMOTE, Some("git.example.com"), true),
        (PLAIN, REMOTE, Some("git.example.com/"), true),
        (PLAIN, REMOTE, Some(" GIT.example.com:443/ "), true),
        (PLAIN, SSH, None, true),
        (
            PORT,
            "https://git.example.com:8443/acme/app.git",
            None,
            true,
        ),
        // Two servers of one machine.
        (PORT, REMOTE, Some("git.example.com:9443"), false),
        (
            PORT,
            "https://git.example.com:9443/acme/app.git",
            None,
            false,
        ),
        (
            PORT,
            "https://git.example.com:9443/acme/app.git",
            Some("git.example.com"),
            false,
        ),
        (PLAIN, REMOTE, Some("other.example.com/"), false),
    ];
    for (url, remote, setting, sent) in cases {
        let dir = repo(remote);
        let ws = open(&dir);
        store(&ws, url);
        let why = refused(&ws, setting, &confirmed(url));
        assert_eq!(
            why.is_none(),
            sent,
            "{url} -> {remote} ({setting:?}): {why:?}"
        );
    }
    // Nor is one of the two confirmed for the other.
    let dir = repo(REMOTE);
    let ws = open(&dir);
    store(&ws, "https://git.example.com:9443/acme/app/pull/7");
    assert!(refused(&ws, None, &confirmed(PORT)).is_some());
}

/// A review that was confirmed while a sync was on its way: the sync is answered first, and
/// stores the pull request the remote has under that number now.
#[test]
fn a_review_confirmed_while_a_sync_is_on_its_way_is_not_sent_somewhere_else() {
    use glintdiff_core::worker::{WorkerFrontend, WorkerHandle, WorkerReq, WorkerResp};

    #[derive(Debug)]
    struct Front;
    impl WorkerFrontend for Front {
        type Syntax = ();
        type Job = ();
        type JobDone = ();
        const THREAD_NAME: &'static str = "write-guard-worker";
        const PEEK_CONTEXT: (u32, u32) = (1, 2);
        fn highlight(_: &str, _: &str) {}
        fn run((): ()) {}
    }

    let dir = repo("https://github.com/someone/else.git");
    store(&open(&dir), APP);
    let host = ReviewHost::start(ELSE, "feat");
    let config = config_for(host.url.clone(), None);
    let worker: WorkerHandle<Front> = WorkerHandle::spawn(
        dir.path().to_path_buf(),
        None,
        DiffTarget::BranchAndWorkingTree,
        Default::default(),
    );
    worker.send(WorkerReq::SyncExternal {
        config: Box::new(config.clone()),
    });
    worker.send(WorkerReq::PublishReview {
        config: Box::new(config),
        request: Box::new(confirmed(APP)),
    });
    let mut synced = None;
    let why = loop {
        match worker.recv_timeout(Duration::from_secs(60)).unwrap() {
            WorkerResp::ExternalSynced { report } => {
                synced = report.context.pull_request.map(|pr| pr.url);
            }
            WorkerResp::PublishRefused { why } => break why,
            WorkerResp::ReviewPublished { message } => panic!("published: {message}"),
            _ => {}
        }
    };
    assert_eq!(synced.as_deref(), Some(ELSE), "the branch has that one now");
    assert!(why.contains("github.com/acme/app"), "{why}");
    assert_eq!(host.reviews(), 0);
}

/// `repo` with a second remote, `alice`, whose branch `fix` is one commit ahead of `main` and
/// was fetched, and with the tag `v1.4` on that commit.
fn repo_with_a_fork() -> tempfile::TempDir {
    let dir = repo("https://github.com/acme/app.git");
    let fork = "https://github.com/alice/app.git";
    git(dir.path(), &["remote", "add", "alice", fork]);
    git(
        dir.path(),
        &["update-ref", "refs/remotes/alice/fix", "feat"],
    );
    git(dir.path(), &["tag", "v1.4", "feat"]);
    dir
}

/// The comparison of the ref `full_name`, as both apps ask for it from their list of refs.
fn compare(dir: &tempfile::TempDir, full_name: &str) -> ReviewWorkspace {
    let refs = list_refs(&open(dir).git, 0).unwrap();
    let mut listed = refs.rows.iter();
    let entry = listed.find(|entry| entry.full_name == full_name).unwrap();
    let target = entry.compare_target("main").unwrap();
    ReviewWorkspace::open(dir.path(), None, target).unwrap()
}

/// `alice/fix` is what a branch of a fork is shown as, and the name of a branch of `origin`
/// too, whose pull request is somebody else's. No pull request is looked for, and one that was
/// stored for the comparison by an earlier version is not shown and gets nothing.
#[test]
fn a_compared_remote_branch_or_tag_has_no_pull_request() {
    use glintdiff_core::thread_actions::{ThreadAction, ThreadOutcome};

    let dir = repo_with_a_fork();
    for (full_name, shown, own_name) in [
        (
            "refs/remotes/alice/fix",
            "the remote branch `alice/fix`",
            "alice/fix",
        ),
        ("refs/tags/v1.4", "the tag `v1.4`", "tag v1.4"),
    ] {
        let ws = compare(&dir, full_name);
        let host = ReviewHost::start(APP, own_name);
        let config = config_for(host.url.clone(), None);
        for stored in [false, true] {
            if stored {
                store(&ws, APP);
            }
            let report = ws.sync_external_context(&config).unwrap();
            assert_eq!(report.context.pull_request, None, "{full_name}");
            assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
            assert!(report.warnings[0].contains(shown), "{:?}", report.warnings);
            let context = ws
                .load_cached_external_context(&Default::default())
                .unwrap();
            assert_eq!(context.pull_request, None, "{full_name}");

            let sent = ws.publish_review_to_pr(&config, &confirmed(APP));
            match sent {
                Err(CoreError::NotAsConfirmed(why)) => {
                    assert!(why.starts_with("Nothing was sent"), "{why}");
                    assert!(why.contains(shown), "{why}");
                }
                other => panic!("{full_name}: {other:?}"),
            }
            match ws.act_on_pr_thread(&config, "thread", &ThreadAction::Resolve) {
                ThreadOutcome::Failed(why) => assert!(why.contains(shown), "{why}"),
                other => panic!("{full_name}: {other:?}"),
            }
        }
        assert_eq!(host.asked(), 0, "{full_name}: the host was asked");
        assert_eq!(host.reviews(), 0);
    }
}

/// A compared branch of this machine is asked for by its own name, whatever the review is
/// called, and a review of it is sent to its pull request.
#[test]
fn a_compared_local_branch_is_asked_for_by_its_name() {
    let dir = repo_with_a_fork();
    git(dir.path(), &["branch", "alice/fix", "feat"]);
    git(dir.path(), &["checkout", "-q", "main"]);
    for branch in ["feat", "alice/fix"] {
        let ws = compare(&dir, &format!("refs/heads/{branch}"));
        let host = ReviewHost::start(APP, branch);
        let config = config_for(host.url.clone(), None);
        let report = ws.sync_external_context(&config).unwrap();
        assert_eq!(report.warnings, Vec::<String>::new());
        let found = report.context.pull_request.map(|pr| pr.url);
        assert_eq!(found.as_deref(), Some(APP), "{branch}");
        ws.publish_review_to_pr(&config, &confirmed(APP)).unwrap();
        assert_eq!(host.reviews(), 1);
    }
}

/// An MCP server for the pull requests of one repository.
struct ReviewHost {
    url: String,
    /// The requests it got, and how many of them made a review.
    counts: std::sync::Arc<std::sync::Mutex<(usize, usize)>>,
}

impl ReviewHost {
    fn asked(&self) -> usize {
        self.counts.lock().unwrap().0
    }

    fn reviews(&self) -> usize {
        self.counts.lock().unwrap().1
    }

    /// One that has a #7 of its own branch `branch` at the address `pull_request`.
    fn start(pull_request: &'static str, branch: &str) -> Self {
        let (url, counts) = review_host(pull_request, branch.to_string());
        Self { url, counts }
    }
}

fn review_host(
    pull_request: &'static str,
    branch: String,
) -> (String, std::sync::Arc<std::sync::Mutex<(usize, usize)>>) {
    use serde_json::{Value, json};
    use std::io::{Read, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let counts = std::sync::Arc::new(std::sync::Mutex::new((0, 0)));
    let counted = counts.clone();
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let mut raw = Vec::new();
            let mut buffer = [0u8; 4096];
            let body = loop {
                let n = stream.read(&mut buffer).unwrap_or(0);
                raw.extend_from_slice(&buffer[..n]);
                let text = String::from_utf8_lossy(&raw);
                let body = text.split_once("\r\n\r\n").map_or("", |(_, body)| body);
                match serde_json::from_str::<Value>(body) {
                    Ok(body) => break body,
                    Err(_) if n == 0 => break Value::Null,
                    Err(_) => {}
                }
            };
            counted.lock().unwrap().0 += 1;
            let text = |text: String| json!({"content": [{"type": "text", "text": text}]});
            let result = match body["method"].as_str().unwrap_or("") {
                "initialize" => json!({"protocolVersion": "2025-03-26"}),
                "tools/list" => json!({"tools": [
                    {"name": "list_pull_requests"}, {"name": "pull_request_read"},
                    {"name": "create_pull_request_review"}]}),
                _ => match body["params"]["name"].as_str().unwrap_or("") {
                    "list_pull_requests" => {
                        let asked = body["params"]["arguments"]["head"].as_str().unwrap_or("");
                        let own = asked
                            .split_once(':')
                            .is_some_and(|(_, name)| name == branch);
                        let all = json!([{
                            "number": 7, "title": "Of someone else", "state": "open",
                            "merged": false, "html_url": pull_request,
                            "base": {"ref": "main"}, "head": {"ref": branch, "sha": "abc"}
                        }]);
                        text(if own { all.to_string() } else { "[]".into() })
                    }
                    "create_pull_request_review" => {
                        counted.lock().unwrap().1 += 1;
                        text("{}".into())
                    }
                    _ => text("[]".into()),
                },
            };
            let answer = match body.get("id") {
                Some(id) => json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
                None => String::new(),
            };
            let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close";
            let _ = write!(
                stream,
                "{head}\r\nContent-Length: {}\r\n\r\n{answer}",
                answer.len()
            );
        }
    });
    (url, counts)
}
