//! Issue links in real repositories: which patterns make links in which one, and what a sync
//! does with the ones of the host. The host is a provider made here; nothing asks a real one.

use std::collections::VecDeque;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

use crate::autolinks::{Autolink, link};
use crate::comment_time::Clock;
use crate::config::{AppConfig, GitHubBackend};
use crate::error::{CoreError, Result};
use crate::git::DiffTarget;
use crate::issue_links::{
    HostPatterns, HostSide, HostedRepository, IssueLinksConfig, LinkPatterns, Standing,
};
use crate::providers::{LinkPatternProvider, ProviderError, ProviderErrorKind};
use crate::{ReviewStore, ReviewWorkspace};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", dir.join("no-global-config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Reviewer")
        .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
        .env("GIT_COMMITTER_NAME", "Reviewer")
        .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A repository on a branch that names PROJ-12, with `origin` at `remote`.
fn repository(remote: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    git(at, &["init", "-q", "-b", "main"]);
    git(at, &["commit", "-q", "--allow-empty", "-m", "First"]);
    git(at, &["remote", "add", "origin", remote]);
    git(at, &["switch", "-q", "-c", "feature/PROJ-12-links"]);
    git(at, &["commit", "-q", "--allow-empty", "-m", "Second"]);
    dir
}

fn open(repo: &tempfile::TempDir) -> ReviewWorkspace {
    ReviewWorkspace::open(repo.path(), None, DiffTarget::BranchAndWorkingTree).unwrap()
}

/// Where PROJ-12 leads in this review; `None` when it is no link.
fn leads_to(ws: &ReviewWorkspace, config: &IssueLinksConfig) -> Option<String> {
    let context = ws.load_cached_external_context(config).unwrap();
    let found = context.references.iter().find(|r| r.key == "PROJ-12")?;
    found.url.clone()
}

fn at(host: &str) -> String {
    format!("https://{host}.example/<num>")
}

const APP: &str = "git@github.com:acme/app.git";

/// A host that answers each question with the next of its answers.
struct HostAnswers(Mutex<VecDeque<Result<LinkPatterns>>>);

impl HostAnswers {
    fn new(answers: impl IntoIterator<Item = Result<LinkPatterns>>) -> Self {
        Self(Mutex::new(answers.into_iter().collect()))
    }
}

impl LinkPatternProvider for HostAnswers {
    fn host_name(&self) -> &'static str {
        "Forge"
    }

    fn repository(&self) -> String {
        "acme/app".to_string()
    }

    fn fetch_link_patterns(&self) -> Result<LinkPatterns> {
        self.0
            .lock()
            .unwrap()
            .pop_front()
            .expect("one question too many")
    }
}

fn reads(links: Vec<Autolink>) -> Result<LinkPatterns> {
    Ok(LinkPatterns::Read { links, cut: false })
}

#[test]
fn a_pattern_for_all_repositories_makes_links_in_each_and_a_stored_one_only_in_its_own() {
    let (first, second) = (
        repository(APP),
        repository("https://git.example.com/acme/tools.git"),
    );
    // What an older version stored, with settings that say nothing of issue links.
    ReviewStore::open(&first.path().join(".git/glintdiff.db"))
        .unwrap()
        .upsert_autolink(&link("PROJ-", &at("own"), false))
        .unwrap();
    let mut config = IssueLinksConfig::default();
    assert_eq!(
        leads_to(&open(&first), &config).as_deref(),
        Some("https://own.example/12")
    );
    assert_eq!(leads_to(&open(&second), &config), None);

    config.store(&link("PROJ-", &at("all"), false)).unwrap();
    assert_eq!(
        leads_to(&open(&first), &config).as_deref(),
        Some("https://own.example/12"),
        "the repository's own counts first"
    );
    assert_eq!(
        leads_to(&open(&second), &config).as_deref(),
        Some("https://all.example/12")
    );
    let ws = open(&first);
    ws.store.remove_autolink("PROJ-").unwrap();
    assert_eq!(
        leads_to(&ws, &config).as_deref(),
        Some("https://all.example/12")
    );
}

#[test]
fn a_sync_brings_the_patterns_of_the_host_up_to_date() {
    let repo = repository(APP);
    let ws = open(&repo);
    let mut config = IssueLinksConfig::default();
    config.store(&link("PROJ-", &at("all"), false)).unwrap();
    let host = HostAnswers::new([
        reads(vec![
            link("PROJ-", &at("host"), false),
            link("BAD-", "javascript:alert(<num>)", false),
        ]),
        Ok(LinkPatterns::NotShown("Forge keeps them to itself.".into())),
        Err(CoreError::ProviderRequest(ProviderError {
            provider: "forge".into(),
            host: Some("forge.example".into()),
            kind: ProviderErrorKind::Unreachable,
            retry_at: None,
            message: "Forge did not answer.".into(),
        })),
        reads(Vec::new()),
    ]);
    let sync = || ws.read_host_patterns(APP, &host).unwrap();
    let from_host = Some("https://host.example/12");
    let read = || match ws.issue_links(&config, None).unwrap().host {
        HostSide::Read(read) => read,
        other => panic!("not read: {other:?}"),
    };

    assert_eq!(
        ws.issue_links(&config, None).unwrap().host,
        HostSide::NotAsked
    );
    assert_eq!(sync(), None);
    assert_eq!(leads_to(&ws, &config).as_deref(), from_host);
    assert_eq!((read().links.len(), read().left_out), (1, 1));
    let listed = ws.issue_links(&config, None).unwrap().listed();
    assert!(matches!(listed[1].standing, Standing::Unused(_)));
    // The other repository of this host has none of them.
    let other = open(&repository("git@github.com:acme/other.git"));
    assert_eq!(
        leads_to(&other, &config).as_deref(),
        Some("https://all.example/12")
    );

    // An account they are not shown to is no failure, and what was read before stays.
    assert_eq!(sync(), None);
    assert_eq!(leads_to(&ws, &config).as_deref(), from_host);
    assert_eq!(
        read().not_shown.as_deref(),
        Some("Forge keeps them to itself.")
    );

    // A host that does not answer is one, which the page says too.
    let warning = sync().unwrap();
    assert!(warning.contains("acme/app on Forge"), "{warning}");
    assert_eq!(leads_to(&ws, &config).as_deref(), from_host);
    let why = |read: HostPatterns| read.not_read.map(|not_read| not_read.why);
    assert!(why(read()).unwrap().contains("Forge did not answer."));

    // One that is gone there is gone here.
    assert_eq!(sync(), None);
    assert_eq!(
        leads_to(&ws, &config).as_deref(),
        Some("https://all.example/12")
    );
    assert_eq!((read().not_shown, read().not_read), (None, None));
}

#[test]
fn a_host_that_never_answered_was_asked_all_the_same() {
    let (repo, clock) = (repository(APP), Clock::System);
    let ws = open(&repo);
    let on = IssueLinksConfig::default();
    let status = || ws.issue_links(&on, None).unwrap().host.status(&clock);
    assert!(status().contains("has not been asked yet"));
    let host = HostAnswers::new([Err(CoreError::Provider("no route to host".into()))]);
    assert!(ws.read_host_patterns(APP, &host).unwrap().is_some());
    assert!(status().contains("could not read the patterns acme/app has on Forge"));
    assert!(status().contains("no route to host"), "{}", status());
}

#[test]
fn a_sync_that_fails_at_the_pull_request_says_that_it_did_not_ask_for_the_patterns() {
    let (repo, clock) = (repository(APP), Clock::System);
    let ws = open(&repo);
    // A server that is not there: the request fails without the network.
    let mut config = AppConfig::default();
    config.github.backend = GitHubBackend::Mcp;
    config.issue_links.from_host = false;
    let report = ws.sync_external_context(&config).unwrap();
    assert!(!report.warnings.is_empty());
    let host = || {
        ws.issue_links(&IssueLinksConfig::default(), None)
            .unwrap()
            .host
    };
    assert_eq!(host(), HostSide::NotAsked, "switched off, nothing was due");

    config.issue_links.from_host = true;
    ws.sync_external_context(&config).unwrap();
    let status = host().status(&clock);
    assert!(status.contains("acme/app has on GitHub"), "{status}");
    assert!(
        status.contains("asked for the pull request first"),
        "{status}"
    );

    // The patterns read before stay and count.
    let read = HostAnswers::new([reads(vec![link("PROJ-", &at("host"), false)])]);
    ws.read_host_patterns(APP, &read).unwrap();
    assert!(!host().status(&clock).contains("could not read"));
    ws.sync_external_context(&config).unwrap();
    let status = host().status(&clock);
    assert!(
        status.contains("The ones here were read just now."),
        "{status}"
    );
    assert!(leads_to(&ws, &config.issue_links).is_some());
}

#[test]
fn switched_off_a_sync_asks_for_no_patterns_and_the_ones_read_before_do_not_count() {
    let repo = repository(APP);
    let ws = open(&repo);
    // This way of asking GitHub cannot read them, which it says without a request.
    let mut config = AppConfig::default();
    config.github.backend = GitHubBackend::Mcp;
    config.issue_links.from_host = false;
    assert_eq!(ws.sync_host_patterns(&config, APP).unwrap(), None);
    let on = IssueLinksConfig::default();
    assert_eq!(ws.issue_links(&on, None).unwrap().host, HostSide::NotAsked);

    let host = HostAnswers::new([reads(vec![link("PROJ-", &at("host"), false)])]);
    ws.read_host_patterns(APP, &host).unwrap();
    assert!(leads_to(&ws, &on).is_some());
    assert_eq!(leads_to(&ws, &config.issue_links), None);
    assert_eq!(
        ws.issue_links(&config.issue_links, None).unwrap().host,
        HostSide::Off
    );

    // Settings that could not be read may have it switched off: the same, and it says why.
    config.issue_links.from_host = true;
    config.issue_links.unread = true;
    assert_eq!(ws.sync_host_patterns(&config, APP).unwrap(), None);
    assert_eq!(leads_to(&ws, &config.issue_links), None);
    let host = ws.issue_links(&config.issue_links, None).unwrap().host;
    let said = host.status(&Clock::System);
    assert!(said.contains("settings could not be read"), "{said}");
    assert!(!said.contains("switched off"), "{said}");

    config.issue_links.unread = false;
    assert_eq!(ws.sync_host_patterns(&config, APP).unwrap(), None);
    let HostSide::Read(read) = ws.issue_links(&on, None).unwrap().host else {
        panic!("asked and not kept");
    };
    assert!(read.not_shown.is_some() && read.links.len() == 1);

    // A host GlintDiff reads no patterns from is never asked, and that is no failure either.
    let elsewhere = "https://git.example.com/acme/app.git";
    assert_eq!(ws.sync_host_patterns(&config, elsewhere).unwrap(), None);
}

#[test]
fn a_pattern_of_the_host_is_checked_again_when_it_is_read() {
    let repo = repository(APP);
    let ws = open(&repo);
    let host = HostAnswers::new([reads(vec![link("DOC-", &at("host"), false)])]);
    ws.read_host_patterns(APP, &host).unwrap();
    let of = HostedRepository {
        host: "github.com".into(),
        path: "acme/app".into(),
    };
    ws.store
        .raw_insert_host_pattern_for_tests(&of, &link("PROJ-", "javascript:alert(<num>)", false));

    let mut config = IssueLinksConfig::default();
    assert_eq!(leads_to(&ws, &config), None);
    config.store(&link("PROJ-", &at("all"), false)).unwrap();
    assert_eq!(
        leads_to(&ws, &config).as_deref(),
        Some("https://all.example/12"),
        "and one that is not valid hides no other"
    );
}
