//! What the page about a whole review reads from a real repository: a base that lags behind the
//! branch it follows, what is not committed, the last pass over a pull request, and how asking
//! the host ended.

#[path = "support/part_repo.rs"]
mod part_repo;

use glintdiff_core::ReviewWorkspace;
use glintdiff_core::config::{AppConfig, AtlassianBackend, GitHubBackend, McpServerConfig};
use glintdiff_core::diff::DiffOptions;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::overview::{
    HostState, LastPass, NextReason, all_commits_label, commits_text, next_up,
};
use glintdiff_core::providers::{ProviderErrorKind, PullRequestInfo};
use glintdiff_core::review_scope::RangePart;
use glintdiff_core::store::ReviewStatus;
use part_repo::{Repo, list, mark, publish, view};
use serde_json::{Value, json};

/// `feature` is made from `origin/main`, which has two commits `main` on this machine lacks.
fn behind() -> Repo {
    let repo = Repo::new();
    repo.push("theirs one", &[("t1", &[])]);
    let upstream = repo.push("theirs two", &[("t2", &[])]);
    repo.git(&["update-ref", "refs/remotes/origin/main", &upstream]);
    repo.push("mine", &[("a", &[3])]);
    repo
}

fn checked_out(repo: &Repo, base: Option<&str>) -> ReviewWorkspace {
    ReviewWorkspace::open(&repo.path, base, DiffTarget::BranchAndWorkingTree).unwrap()
}

#[test]
fn a_base_behind_its_upstream_names_the_commits_that_are_not_the_branchs_own() {
    let repo = behind();
    let found = checked_out(&repo, Some("main"))
        .overview_facts()
        .behind_upstream
        .expect("main lacks two commits");
    assert_eq!((found.behind.behind, found.already_there), (2, 2));
    assert!(found.counts_others());
    assert_eq!(
        found.sentence(),
        "2 of the commits here are in origin/main already and are not this branch's own: main \
         on this machine is 2 commits behind origin/main."
    );

    // Compared with the upstream there is nothing to say, and the changes are the branch's.
    let ws = checked_out(&repo, Some("origin/main"));
    assert_eq!(ws.overview_facts().behind_upstream, None);
    assert_eq!(list(&ws).0.len(), 1);
}

#[test]
fn a_base_that_is_only_behind_counts_nobody_elses_commits() {
    let repo = Repo::new();
    repo.push("mine", &[("a", &[3])]);
    repo.git(&["checkout", "main"]);
    let upstream = repo.push("theirs", &[("t1", &[])]);
    repo.git(&["update-ref", "refs/remotes/origin/main", &upstream]);
    repo.git(&["reset", "--hard", "HEAD~1"]);
    repo.git(&["checkout", "feature"]);
    let found = checked_out(&repo, Some("main"))
        .overview_facts()
        .behind_upstream
        .expect("main lacks a commit");
    assert_eq!((found.behind.behind, found.already_there), (1, 0));
    assert_eq!(
        found.sentence(),
        "main on this machine is 1 commit behind origin/main."
    );
}

/// The branch was merged at the host with a merge commit that was fetched since, and `main` on
/// this machine has not followed.
fn merged() -> Repo {
    let repo = Repo::new();
    repo.push("mine one", &[("a", &[3])]);
    repo.push("mine two", &[("b", &[3])]);
    repo.git(&["checkout", "main"]);
    repo.git(&["merge", "--no-ff", "-m", "Merge", "feature"]);
    let upstream = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["update-ref", "refs/remotes/origin/main", &upstream]);
    repo.git(&["reset", "--hard", "HEAD~1"]);
    repo.git(&["checkout", "feature"]);
    repo
}

#[test]
fn commits_of_a_merged_branch_are_not_said_to_be_somebody_elses() {
    let repo = merged();
    for ws in [checked_out(&repo, Some("main")), repo.open(RangePart::All)] {
        let found = ws.overview_facts().behind_upstream;
        let found = found.expect("main lacks the merge");
        assert!(found.merged && !found.counts_others());
        assert_eq!(
            found.sentence(),
            "All 2 commits here are in origin/main already: this is merged, or has no commit of \
             its own yet. main on this machine is 3 commits behind origin/main."
        );
    }
}

#[test]
fn a_fetched_pull_request_is_not_compared_with_a_branch_of_this_machine() {
    let repo = Repo::new();
    let fetched_base = repo.git(&["rev-parse", "main"]);
    repo.push("mine", &[("a", &[3])]);
    repo.git(&["update-ref", "refs/glintdiff/pr/origin/7/head", "HEAD"]);
    repo.git(&[
        "update-ref",
        "refs/glintdiff/pr/origin/7/base",
        &fetched_base,
    ]);
    repo.git(&["checkout", "main"]);
    let upstream = repo.push("theirs", &[("c", &[9])]);
    repo.git(&["update-ref", "refs/remotes/origin/main", &upstream]);
    let target = DiffTarget::Range {
        base: "refs/glintdiff/pr/origin/7/base".into(),
        head: "refs/glintdiff/pr/origin/7/head".into(),
        name: None,
        part: RangePart::All,
    };
    let open = || ReviewWorkspace::open(&repo.path, None, target.clone()).unwrap();
    let ws = open();
    let info = PullRequestInfo {
        provider: "github".into(),
        number: 7,
        base_ref: "main".into(),
        ..PullRequestInfo::default()
    };
    ws.store.upsert_pr_cache(ws.session.id, &info).unwrap();
    assert_eq!(open().overview_facts().behind_upstream, None);
}

#[test]
fn a_base_level_with_its_upstream_or_without_one_says_nothing() {
    let repo = Repo::new();
    repo.push("mine", &[("a", &[3])]);
    let facts = checked_out(&repo, Some("main")).overview_facts();
    assert_eq!(facts.behind_upstream, None);
    let main = repo.git(&["rev-parse", "main"]);
    repo.git(&["update-ref", "refs/remotes/origin/main", &main]);
    let facts = checked_out(&repo, Some("main")).overview_facts();
    assert_eq!(facts.behind_upstream, None);
}

#[test]
fn a_base_the_reviewer_chose_is_known_to_be_one() {
    let repo = behind();
    let ws = checked_out(&repo, None);
    assert!(!ws.overview_facts().base_chosen);
    ws.store
        .set_base_ref_override(ws.session.id, Some("origin/main"))
        .unwrap();
    let ws = checked_out(&repo, None);
    assert_eq!(ws.context.base_ref, "origin/main");
    assert!(ws.overview_facts().base_chosen);
}

#[test]
fn what_is_not_committed_is_listed_for_the_checked_out_branch_only() {
    let repo = Repo::new();
    repo.push("mine", &[("a", &[3])]);
    let facts = checked_out(&repo, Some("main")).overview_facts();
    assert_eq!((facts.uncommitted_total, facts.uncommitted.len()), (0, 0));

    repo.put("b.txt", "one line\n");
    repo.put("new.txt", "one\ntwo\n");
    let facts = checked_out(&repo, Some("main")).overview_facts();
    let rows: Vec<_> = facts
        .uncommitted
        .iter()
        .map(|row| (row.path.as_str(), row.additions, row.stats_pending))
        .collect();
    assert_eq!(rows, [("b.txt", 1, false), ("new.txt", 2, false)]);
    assert_eq!(facts.uncommitted_total, 2);

    let facts = repo.open(RangePart::All).overview_facts();
    assert_eq!(facts.uncommitted_total, 0);
}

#[test]
fn the_last_pass_counts_what_landed_since_and_says_when_the_branch_was_rewritten() {
    let repo = Repo::new();
    repo.push("one", &[("a", &[3]), ("b", &[3])]);
    let ws = repo.open(RangePart::All);
    assert_eq!(ws.overview_facts().last_pass, None);
    mark(&ws, "a.txt", ReviewStatus::Reviewed);
    mark(&ws, "b.txt", ReviewStatus::Reviewed);
    publish(&ws);
    let landed = |ws: &ReviewWorkspace| match ws.overview_facts().last_pass {
        Some(LastPass { landed, .. }) => landed,
        None => panic!("there was a pass"),
    };
    assert_eq!(landed(&ws), Some(0));

    repo.push("two", &[("a", &[3, 9])]);
    repo.push("three", &[("c", &[1])]);
    let ws = repo.open(RangePart::All);
    assert_eq!(landed(&ws), Some(2));
    // The file that changed since comes first, before the one never looked at.
    let (entries, _) = list(&ws);
    let next = next_up(&entries).unwrap();
    assert_eq!(entries[next.at].stat.path, "a.txt");
    assert_eq!(next.reason, NextReason::Changed);

    repo.git(&["reset", "--hard", "main"]);
    repo.push("again", &[("a", &[5])]);
    assert_eq!(landed(&repo.open(RangePart::All)), None);
}

#[test]
fn a_file_with_a_hunk_marked_is_one_that_was_started() {
    let repo = Repo::new();
    repo.push("one", &[("a", &[3]), ("b", &[3, 30])]);
    let ws = repo.open(RangePart::All);
    let shown = view(&ws, "b.txt");
    ws.mark_shown_hunk(&shown.change(), 0, ReviewStatus::Reviewed)
        .unwrap();
    let (entries, _) = list(&ws);
    let marked: Vec<_> = entries
        .iter()
        .map(|e| (e.stat.path.as_str(), e.marked_hunks))
        .collect();
    assert_eq!(marked, [("a.txt", 0), ("b.txt", 1)]);
    let next = next_up(&entries).unwrap();
    assert_eq!((next.at, next.reason), (1, NextReason::Started));
}

#[test]
fn hunks_marked_in_an_earlier_version_do_not_make_a_file_a_started_one() {
    for range in [false, true] {
        let repo = Repo::new();
        repo.push("one", &[("a", &[3]), ("b", &[3, 30])]);
        let open = || match range {
            false => checked_out(&repo, Some("main")),
            true => repo.open(RangePart::All),
        };
        let marked = |ws: &ReviewWorkspace| -> Vec<usize> {
            list(ws).0.iter().map(|e| e.marked_hunks).collect()
        };
        let ws = open();
        ws.mark_shown_hunk(&view(&ws, "b.txt").change(), 0, ReviewStatus::Reviewed)
            .unwrap();
        assert_eq!(marked(&ws), [0, 1]);

        // The hunk that was marked is another one now; the one that was not is as it was.
        repo.push("two", &[("b", &[5, 30])]);
        let ws = open();
        assert_eq!(marked(&ws), [0, 0]);
        let (entries, _) = list(&ws);
        let next = next_up(&entries).unwrap();
        assert_eq!((next.at, next.reason), (0, NextReason::Next));

        // It is back.
        repo.push("three", &[("b", &[3, 30])]);
        assert_eq!(marked(&open()), [0, 1]);
    }
}

#[test]
fn a_hunk_marked_while_whitespace_is_ignored_makes_a_file_a_started_one() {
    for context_lines in [3, 8] {
        let repo = Repo::new();
        // Line 5 is only indented: with whitespace ignored it is no part of the hunk.
        let text = repo.git(&["show", "main:b.txt"]);
        let text = text.replace("b 3: as it was", "b 3: changed");
        let text = text.replace("b 5: as it was", "    b 5: as it was");
        let text = text.replace("b 20: as it was", "b 20: changed");
        let text = text.replace("b 38: as it was", "b 38: changed");
        repo.put("b.txt", &format!("{text}\n"));
        repo.push("one", &[("a", &[3])]);
        for ws in [checked_out(&repo, Some("main")), repo.open(RangePart::All)] {
            let options = DiffOptions {
                ignore_whitespace: true,
                context_lines,
                ..DiffOptions::default()
            };
            let (entries, _) = list(&ws);
            let shown = ws
                .load_focused_file(&entries[1].stat, &options, false)
                .unwrap();
            ws.mark_shown_hunk(&shown.change(), 0, ReviewStatus::Reviewed)
                .unwrap();
            let (entries, _) = list(&ws);
            let marked: Vec<_> = entries.iter().map(|e| e.marked_hunks).collect();
            assert_eq!(marked, [0, 1], "{context_lines} lines of context");
            assert_eq!(next_up(&entries).unwrap().at, 1);
            // Taken back, so that the other review of the branch starts without it.
            ws.mark_shown_hunk(&shown.change(), 0, ReviewStatus::Unreviewed)
                .unwrap();
        }
    }
}

/// `count` commits without a change on top of what is checked out, made in one go.
fn many_commits(repo: &Repo, branch: &str, count: usize) {
    use std::io::Write;
    let mut child = std::process::Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(&repo.path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut script = String::new();
    for n in 1..=count {
        let from = match n {
            1 => format!("from refs/heads/{branch}^0\n"),
            _ => String::new(),
        };
        let at = 1_900_000_000 + n;
        script.push_str(&format!(
            "commit refs/heads/{branch}\ncommitter Tester <tester@example.com> {at} +0000\n\
             data 4\nwork\n{from}\n"
        ));
    }
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(script.as_bytes()).unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn a_list_of_commits_that_was_cut_names_no_number_as_the_number_there_is() {
    let said = |ws: &ReviewWorkspace| {
        let context = &ws.context;
        (commits_text(context), all_commits_label(context))
    };
    for (count, commits, all) in [
        (12, "12 commits", "Show all 12 commits"),
        (200, "200 commits", "Show all 200 commits"),
        (201, "more than 200 commits", "Show all commits"),
        (2_300, "more than 200 commits", "Show all commits"),
    ] {
        let repo = Repo::new();
        many_commits(&repo, "feature", count);
        for ws in [checked_out(&repo, Some("main")), repo.open(RangePart::All)] {
            assert_eq!(said(&ws), (commits.to_string(), all.to_string()), "{count}");
            assert_eq!(ws.context.commits.len(), count.min(200));
        }
    }
}

#[test]
fn a_branch_that_merged_its_base_has_all_of_its_own_commits_and_only_those() {
    let repo = Repo::new();
    repo.push("mine one", &[("a", &[3])]);
    repo.push("mine two", &[("a", &[3, 4])]);
    repo.git(&["checkout", "main"]);
    repo.push("theirs", &[("t1", &[])]);
    repo.git(&["checkout", "feature"]);
    repo.git(&["merge", "--no-ff", "-m", "Merge main", "main"]);
    repo.push("mine three", &[("a", &[3, 4, 5])]);
    for ws in [checked_out(&repo, Some("main")), repo.open(RangePart::All)] {
        let mut subjects: Vec<_> = (ws.context.commits.iter())
            .map(|c| c.summary.as_str())
            .collect();
        subjects.sort_unstable();
        assert_eq!(
            subjects,
            ["Merge main", "mine one", "mine three", "mine two"]
        );
        assert_eq!(commits_text(&ws.context), "4 commits");
    }
}

#[test]
fn uncommitted_files_that_cannot_be_read_are_unknown_and_not_none() {
    let repo = Repo::new();
    repo.push("mine", &[("a", &[3])]);
    let ws = checked_out(&repo, Some("main"));
    assert!(!ws.overview_facts().uncommitted_unknown);
    repo.put("b.txt", "one line\n");
    std::fs::write(repo.path.join(".git/index"), "no index").unwrap();
    let facts = checked_out(&repo, Some("main")).overview_facts();
    assert!(facts.uncommitted_unknown);
    assert_eq!(facts.uncommitted_total, 0);
    // Nothing is claimed of a review that has no working tree.
    assert!(
        !repo
            .open(RangePart::All)
            .overview_facts()
            .uncommitted_unknown
    );
}

#[test]
fn an_issue_tracker_that_cannot_be_set_up_is_named_at_the_issue() {
    let repo = Repo::new();
    repo.push("PROJ-12: mine", &[("a", &[3])]);
    let mut config = AppConfig::default();
    config.atlassian.backend = AtlassianBackend::Rest;
    config.atlassian.base_url = Some(" ".into());
    let report = checked_out(&repo, Some("main"))
        .sync_external_context(&config)
        .unwrap();
    let primary = report.context.primary_issue.expect("the subject names it");
    assert_eq!(primary.key, "PROJ-12");
    let [failure] = report.failures.as_slice() else {
        panic!("{:?}", report.failures);
    };
    assert_eq!(failure.issue.as_deref(), Some("PROJ-12"));
    assert!(
        failure.message.contains("atlassian.base_url"),
        "{failure:?}"
    );
}

/// A GitHub MCP server that lists no pull request, because it lists open ones only, and
/// answers for number 7 with `state`, or that there is none.
fn mcp_that_lists_nothing(state: Option<&'static str>) -> AppConfig {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 16384];
            let n = stream.read(&mut buf).unwrap_or(0);
            let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = raw.split("\r\n\r\n").nth(1).unwrap_or("");
            let request: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let params = &request["params"];
            let text = |text: String, failed: bool| json!({ "isError": failed, "content": [{ "type": "text", "text": text }] });
            let result = match request["method"].as_str().unwrap_or("") {
                "initialize" => json!({ "protocolVersion": "2025-03-26" }),
                "tools/list" => json!({
                    "tools": [{ "name": "list_pull_requests" }, { "name": "pull_request_read" }]
                }),
                _ if params["name"] == "list_pull_requests" => text("[]".into(), false),
                _ => match (params["arguments"]["method"].as_str(), state) {
                    (Some("get"), Some(state)) => {
                        let pull = json!({
                            "number": 7, "title": "Mine", "state": "closed",
                            "merged": state == "merged",
                            "html_url": "https://github.com/acme/app/pull/7",
                            "base": { "ref": "main" }, "head": { "ref": "feature", "sha": "abc" }
                        });
                        text(pull.to_string(), false)
                    }
                    _ => text("failed to get pull request: 404 Not Found".into(), true),
                },
            };
            let answer = match request.get("id") {
                Some(id) => json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string(),
                None => String::new(),
            };
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: \
                     {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                )
                .as_bytes(),
            );
        }
    });
    let mut config = AppConfig::default();
    config.github.backend = GitHubBackend::Mcp;
    let server = McpServerConfig::StreamableHttp {
        url,
        bearer_token_env: None,
        headers: Default::default(),
    };
    config.mcp_servers.insert("github".into(), server);
    config
}

#[test]
fn a_stored_pull_request_that_is_not_listed_any_more_is_not_shown_as_open() {
    let repo = Repo::new();
    repo.push("mine", &[("a", &[3])]);
    repo.git(&["remote", "add", "origin", "https://github.com/acme/app.git"]);
    let sync = |state| {
        let ws = checked_out(&repo, Some("main"));
        let stored = PullRequestInfo {
            provider: "github-mcp".into(),
            number: 7,
            url: "https://github.com/acme/app/pull/7".into(),
            state: "open".into(),
            ..PullRequestInfo::default()
        };
        ws.store.upsert_pr_cache(ws.session.id, &stored).unwrap();
        let config = mcp_that_lists_nothing(state);
        ws.sync_external_context(&config).unwrap()
    };
    // The host is asked for its number, and says that it is merged.
    let report = sync(Some("merged"));
    assert_eq!(report.context.pull_request.unwrap().state, "merged");
    assert!(matches!(
        report.host,
        HostState::Answered { moved: None, .. }
    ));

    // It has nothing of that number either: what is shown is said to be old.
    let report = sync(None);
    assert_eq!(report.context.pull_request.unwrap().number, 7);
    let HostState::Answered { moved, .. } = report.host else {
        panic!("{:?}", report.host);
    };
    let said = "GitHub lists no pull request of this branch any more, so what is shown of PR #7 \
                is old";
    assert_eq!(moved.as_deref(), Some(said));
}

#[test]
fn a_pull_request_of_that_number_in_another_repository_is_not_this_branchs() {
    let repo = Repo::new();
    repo.push("mine", &[("a", &[3])]);
    // The branch was pushed to a fork before; the remote is the repository it came from now.
    repo.git(&["remote", "add", "origin", "https://github.com/acme/app.git"]);
    let ws = checked_out(&repo, Some("main"));
    for (url, taken) in [
        ("https://github.com/me/app/pull/7", false),
        ("https://git.example.com/acme/app/pull/7", false),
        ("", false),
        // The same one, as somebody typed it into the remote.
        ("https://GitHub.com/Acme/App/pull/7", true),
    ] {
        let stored = PullRequestInfo {
            provider: "github-mcp".into(),
            number: 7,
            url: url.into(),
            title: "What was stored".into(),
            state: "open".into(),
            ..PullRequestInfo::default()
        };
        ws.store.upsert_pr_cache(ws.session.id, &stored).unwrap();
        let config = mcp_that_lists_nothing(Some("merged"));
        let report = ws.sync_external_context(&config).unwrap();
        let shown = report.context.pull_request.unwrap();
        let HostState::Answered { moved, .. } = report.host else {
            panic!("{:?}", report.host);
        };
        if taken {
            assert_eq!((shown.title.as_str(), moved), ("Mine", None));
            continue;
        }
        assert_eq!(
            (shown.title.as_str(), shown.url.as_str()),
            ("What was stored", url)
        );
        assert!(
            moved.is_some_and(|said| said.ends_with("PR #7 is old")),
            "{url}"
        );
        // It is not in the store either, for the next start.
        let kept = ws.store.get_pr_cache(ws.session.id).unwrap().unwrap();
        assert_eq!(kept.title, "What was stored");
    }
}

#[test]
fn a_sync_says_how_asking_the_host_ended() {
    let repo = Repo::new();
    repo.push("mine", &[("a", &[3])]);
    let mut config = AppConfig::default();
    let sync = |config: &AppConfig| {
        checked_out(&repo, Some("main"))
            .sync_external_context(config)
            .unwrap()
    };
    // No remote: nobody was asked.
    assert_eq!(sync(&config).host, HostState::NotAsked);
    assert!(!checked_out(&repo, None).overview_facts().has_host);

    // Nothing listens there.
    repo.git(&["remote", "add", "origin", "https://127.0.0.1/acme/app.git"]);
    assert!(checked_out(&repo, None).overview_facts().has_host);
    config.github.host = Some("127.0.0.1".into());
    let HostState::Failed(failure) = sync(&config).host else {
        panic!("nobody can have answered");
    };
    assert_eq!(failure.kind, ProviderErrorKind::Unreachable);
    assert_eq!(failure.issue, None);
}
