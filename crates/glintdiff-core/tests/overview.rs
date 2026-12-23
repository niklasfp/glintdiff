//! What the page about a whole review reads from a real repository: a base that lags behind the
//! branch it follows, what is not committed, the last pass over a pull request, and how asking
//! the host ended.

#[path = "support/part_repo.rs"]
mod part_repo;

use glintdiff_core::ReviewWorkspace;
use glintdiff_core::config::AppConfig;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::overview::{HostState, LastPass, NextReason, next_up};
use glintdiff_core::providers::ProviderErrorKind;
use glintdiff_core::review_scope::RangePart;
use glintdiff_core::store::ReviewStatus;
use part_repo::{Repo, list, mark, publish, view};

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
