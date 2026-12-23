//! The commits a branch adds and the ones it shares with its base, against what Git itself
//! lists, and the pull requests that were fetched into a repository.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use glintdiff_core::ReviewWorkspace;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::history::{CommitLog, CommitLogQuery, CommitScope, commit_log_capped};
use glintdiff_core::pull_request::fetched_pull_requests;
use glintdiff_core::references::LinkResolver;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Makes the commits `script` describes, one a line: `<branch> <message> [^<merged branch>]`,
/// each a minute after the one before it. `^:3` merges the third commit of the script.
fn commits<'a>(dir: &Path, script: impl IntoIterator<Item = &'a str>) {
    commits_every(dir, 60, script);
}

/// The same with `seconds` from one to the next.
fn commits_every<'a>(dir: &Path, seconds: usize, script: impl IntoIterator<Item = &'a str>) {
    let at = |i: usize| 1_700_000_000 + i * seconds;
    commits_at(
        dir,
        script
            .into_iter()
            .enumerate()
            .map(|(i, line)| (at(i), line)),
    );
}

/// The same, each made at the time that is given with it.
fn commits_at<'a>(dir: &Path, script: impl IntoIterator<Item = (usize, &'a str)>) {
    git(dir, &["init", "-q", "-b", "main"]);
    let mut import = Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(dir)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut to = import.stdin.take().unwrap();
    let mut known = BTreeSet::new();
    for (i, (at, line)) in script.into_iter().enumerate() {
        let mut words = line.split(' ');
        let (branch, message) = (words.next().unwrap(), words.next().unwrap());
        let text = format!("{i}\n");
        writeln!(
            to,
            "commit refs/heads/{branch}\nmark :{}\ncommitter Tester <tester@example.com> {at} +0000\ndata {}\n{message}",
            i + 1,
            message.len()
        )
        .unwrap();
        // A branch starts at `main` as it is then.
        if known.insert(branch.to_string()) && branch != "main" {
            writeln!(to, "from refs/heads/main").unwrap();
        }
        if let Some(merged) = words.next() {
            let merged = merged.trim_start_matches('^');
            let of = if merged.starts_with(':') {
                ""
            } else {
                "refs/heads/"
            };
            writeln!(to, "merge {of}{merged}").unwrap();
        }
        write!(
            to,
            "M 100644 inline {branch}.txt\ndata {}\n{text}\n",
            text.len()
        )
        .unwrap();
    }
    drop(to);
    assert!(import.wait().unwrap().success());
    git(dir, &["reset", "-q", "--hard", "main"]);
}

fn open(dir: &Path) -> ReviewWorkspace {
    ReviewWorkspace::open(dir, None, DiffTarget::BranchAndWorkingTree).unwrap()
}

/// Every row of `scope`, page after page, and how many pages it took.
fn all(ws: &ReviewWorkspace, query: CommitLogQuery) -> (Vec<String>, usize) {
    let links = LinkResolver::default();
    let mut log = CommitLog::new(query.scope.clone());
    log.query = query;
    log.replace(ws.commit_log(&log.request(), None, &links).unwrap());
    let mut pages = 1;
    while let Some(more) = log.more() {
        log.append(ws.commit_log(&more, None, &links).unwrap());
        pages += 1;
    }
    (log.entries.iter().map(|e| e.oid.clone()).collect(), pages)
}

fn added(head: &str, base: &str) -> CommitScope {
    CommitScope::Added {
        head: head.into(),
        base: base.into(),
    }
}

fn shared(head: &str, base: &str) -> CommitScope {
    CommitScope::Shared {
        head: head.into(),
        base: base.into(),
    }
}

fn listed(dir: &Path, args: &[&str]) -> Vec<String> {
    let mut all = vec!["rev-list"];
    all.extend(args);
    git(dir, &all).lines().map(str::to_string).collect()
}

#[test]
fn a_branch_is_split_into_what_it_adds_and_what_it_builds_on() {
    let dir = tempfile::tempdir().unwrap();
    // Work on both sides at the same time, `main` merged in once, and `main` ahead again.
    commits(
        dir.path(),
        [
            "main one",
            "main two",
            "feature three",
            "main four",
            "feature five",
            "feature six ^main",
            "main seven",
            "feature eight",
            "main nine",
        ],
    );
    let ws = open(dir.path());
    let (own, _) = all(&ws, CommitLogQuery::first(added("feature", "main")));
    assert_eq!(own, listed(dir.path(), &["main..feature"]));
    assert_eq!(own.len(), 4);
    let (below, _) = all(&ws, CommitLogQuery::first(shared("feature", "main")));
    let base = git(dir.path(), &["merge-base", "main", "feature"]);
    assert_eq!(below, listed(dir.path(), &[base.trim()]));

    // Together they are the whole history of the branch, and no commit is in both.
    let whole: BTreeSet<String> = listed(dir.path(), &["feature"]).into_iter().collect();
    let parts: BTreeSet<String> = own.iter().chain(&below).cloned().collect();
    assert_eq!(parts, whole);
    assert_eq!(parts.len(), own.len() + below.len());

    // The filters of the log hold for both.
    let mut query = CommitLogQuery::first(added("feature", "main"));
    query.hide_merges = true;
    assert_eq!(all(&ws, query.clone()).0.len(), 3);
    query.text = "EIGHT".into();
    assert_eq!(all(&ws, query).0, own[..1]);

    // A branch that has nothing of its own, and one compared with itself.
    assert!(
        all(&ws, CommitLogQuery::first(added("main~2", "main")))
            .0
            .is_empty()
    );
    assert!(
        all(&ws, CommitLogQuery::first(added("main", "main")))
            .0
            .is_empty()
    );
    let (main, _) = all(&ws, CommitLogQuery::first(shared("main", "main")));
    assert_eq!(main, listed(dir.path(), &["main"]));
}

/// Two branches that each merged the other have two merge bases, and what they share is what is
/// below either.
#[test]
fn branches_that_merged_each_other_share_what_is_below_every_merge_base() {
    let dir = tempfile::tempdir().unwrap();
    let script = [
        "main one",
        "feature two",
        "feature three",
        "main four",
        "main five",
        "feature six ^main",
        "main seven ^:3",
        "feature eight",
    ];
    commits(dir.path(), script);
    let bases = listed(dir.path(), &["--no-walk", "main~1", "feature~2"]);
    let of_git = git(dir.path(), &["merge-base", "--all", "main", "feature"]);
    let of_git: BTreeSet<String> = of_git.lines().map(str::to_string).collect();
    assert_eq!(of_git, bases.iter().cloned().collect(), "two merge bases");

    let ws = open(dir.path());
    let (own, _) = all(&ws, CommitLogQuery::first(added("feature", "main")));
    assert_eq!(own, listed(dir.path(), &["main..feature"]));
    let (below, _) = all(&ws, CommitLogQuery::first(shared("feature", "main")));
    let bases: Vec<&str> = bases.iter().map(String::as_str).collect();
    assert_eq!(below, listed(dir.path(), &bases));
    assert_eq!(below.len(), 5);
}

/// Every pair of commits of histories with many merges, against the parents Git lists: what
/// the first adds is exactly what it reaches and the second does not, and what it shares is
/// exactly what both reach. Also when the clocks of the authors were wrong.
#[test]
fn both_parts_are_exact_for_any_two_commits() {
    let mut seed = 7u64;
    let mut random = move |below: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) as usize % below
    };
    for wrong_clocks in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let branches = ["main", "left", "right"];
        let script: Vec<(usize, String)> = (0..30)
            .map(|i| {
                let branch = if i == 0 { "main" } else { branches[random(3)] };
                let merges = (i > 6 && random(3) == 0).then(|| format!(" ^:{}", i - random(5)));
                let late = if wrong_clocks { random(4000) } else { 0 };
                let at = 1_700_000_000 + i * 60 - late;
                (at, format!("{branch} work{}", merges.unwrap_or_default()))
            })
            .collect();
        commits_at(
            dir.path(),
            script.iter().map(|(at, line)| (*at, line.as_str())),
        );
        let mut reaches: std::collections::BTreeMap<String, BTreeSet<String>> = Default::default();
        for line in listed(
            dir.path(),
            &["--all", "--parents", "--topo-order", "--reverse"],
        ) {
            let mut ids = line.split(' ').map(str::to_string);
            let id = ids.next().unwrap();
            let mut all: BTreeSet<String> =
                ids.flat_map(|parent| reaches[&parent].clone()).collect();
            all.insert(id.clone());
            reaches.insert(id, all);
        }
        let ws = open(dir.path());
        for (head, of_head) in &reaches {
            for (base, of_base) in &reaches {
                let set = |scope| -> BTreeSet<String> {
                    all(&ws, CommitLogQuery::first(scope))
                        .0
                        .into_iter()
                        .collect()
                };
                let pair = format!("{head} and {base}, wrong clocks: {wrong_clocks}");
                assert_eq!(set(added(head, base)), of_head - of_base, "added: {pair}");
                assert_eq!(set(shared(head, base)), of_head & of_base, "shared: {pair}");
            }
        }
    }
}

#[test]
fn a_list_of_added_commits_that_was_cut_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let feature = (0..40).map(|_| "feature work");
    commits(dir.path(), ["main one"].into_iter().chain(feature));
    let ws = open(dir.path());
    let links = LinkResolver::default();
    let query = CommitLogQuery::first(added("feature", "main"));
    let page = commit_log_capped(&ws.git, None, &query, &links, 10).unwrap();
    assert!(page.truncated && page.next.is_none());
    assert!(page.entries.len() < 40);
    let page = commit_log_capped(&ws.git, None, &query, &links, 1000).unwrap();
    assert!(!page.truncated);
    assert_eq!(page.entries.len(), 40);
}

/// The commits the base got since the branch left it are not what is read for the branch's own
/// ones: an old branch lists them whole, however far its base has moved on past the limit.
#[test]
fn an_old_branch_lists_its_commits_whatever_its_base_got_since() {
    let dir = tempfile::tempdir().unwrap();
    let old = ["main one", "feature two", "feature three", "main four"];
    // Merged once, and left behind again.
    let merged = ["feature five ^main", "feature six"];
    let since = (0..300).map(|_| "main since");
    commits(dir.path(), old.into_iter().chain(merged).chain(since));
    let ws = open(dir.path());
    let links = LinkResolver::default();
    let query = CommitLogQuery::first(added("feature", "main"));
    let page = commit_log_capped(&ws.git, None, &query, &links, 100).unwrap();
    let own: Vec<String> = page.entries.iter().map(|e| e.oid.clone()).collect();
    assert_eq!(own, listed(dir.path(), &["main..feature"]));
    assert_eq!(own.len(), 4);
    assert!(!page.truncated && page.next.is_none(), "all are listed");
}

#[test]
fn commits_of_the_same_second_are_listed_after_their_children() {
    let dir = tempfile::tempdir().unwrap();
    let script = ["main one", "feature two", "side three", "feature four"];
    let more = (0..30).map(|_| "feature five");
    let merge = ["feature six ^side", "feature seven"];
    commits_every(dir.path(), 0, script.into_iter().chain(more).chain(merge));
    let ws = open(dir.path());
    let (own, _) = all(&ws, CommitLogQuery::first(added("feature", "main")));
    assert_eq!(own.len(), 35);
    assert_eq!(own, listed(dir.path(), &["main..feature"]));
}

#[test]
fn a_long_branch_on_a_long_history_is_read_in_pages() {
    let dir = tempfile::tempdir().unwrap();
    let main = (0..450).map(|_| "main base");
    let feature = (0..430).map(|_| "feature work");
    commits(dir.path(), main.chain(feature));
    let ws = open(dir.path());
    let (own, pages) = all(&ws, CommitLogQuery::first(added("feature", "main")));
    assert_eq!(own, listed(dir.path(), &["main..feature"]));
    assert_eq!(pages, 3);
    let (below, pages) = all(&ws, CommitLogQuery::first(shared("feature", "main")));
    assert_eq!(below, listed(dir.path(), &["main"]));
    assert_eq!(pages, 3);
}

#[test]
fn a_history_with_nothing_in_common_shares_nothing() {
    let dir = tempfile::tempdir().unwrap();
    commits(dir.path(), ["main one", "main two"]);
    git(dir.path(), &["checkout", "-q", "--orphan", "other"]);
    let identity = [
        "-c",
        "user.name=Tester",
        "-c",
        "user.email=tester@example.com",
    ];
    let commit = [&identity[..], &["commit", "-q", "-m", "alone"]].concat();
    git(dir.path(), &commit);
    let ws = open(dir.path());
    let (own, _) = all(&ws, CommitLogQuery::first(added("other", "main")));
    assert_eq!(own.len(), 1);
    assert!(
        all(&ws, CommitLogQuery::first(shared("other", "main")))
            .0
            .is_empty()
    );
}

#[test]
fn a_revision_that_is_gone_is_an_error_and_not_an_empty_list() {
    let dir = tempfile::tempdir().unwrap();
    commits(dir.path(), ["main one"]);
    let ws = open(dir.path());
    for scope in [added("gone", "main"), shared("main", "gone")] {
        let query = CommitLogQuery::first(scope);
        assert!(
            ws.commit_log(&query, None, &LinkResolver::default())
                .is_err()
        );
    }
}

#[test]
fn fetched_pull_requests_are_listed_apart_from_the_branches() {
    let dir = tempfile::tempdir().unwrap();
    commits(dir.path(), ["main one", "feature two", "feature three"]);
    for (name, rev) in [
        ("refs/glintdiff/pr/origin/7/head", "feature"),
        ("refs/glintdiff/pr/origin/7/base", "main"),
        ("refs/glintdiff/pr/origin/12/head", "feature~1"),
        ("refs/glintdiff/pr/fork/3/head", "main"),
        ("refs/glintdiff/other", "main"),
    ] {
        git(dir.path(), &["update-ref", name, rev]);
    }
    let ws = open(dir.path());
    let requests = fetched_pull_requests(&ws.git, Some(&ws.store)).unwrap();
    let listed: Vec<(&str, u64, &str)> = requests
        .iter()
        .map(|pr| (pr.key.remote(), pr.key.number(), pr.title.as_str()))
        .collect();
    // The newest of each remote first; without a review of it, the subject of its last commit.
    assert_eq!(
        listed,
        [
            ("fork", 3, "one"),
            ("origin", 12, "two"),
            ("origin", 7, "three")
        ]
    );
    assert!(requests.iter().all(|pr| pr.base_branch.is_none()));
    let refs = glintdiff_core::refs::list_refs(&ws.git, 0).unwrap();
    assert!(
        refs.rows
            .iter()
            .all(|row| !row.full_name.contains("glintdiff"))
    );
}

#[test]
fn a_message_is_shown_without_its_subject_and_its_trailers() {
    use glintdiff_core::history::message_body;
    let message = "\nSubject\n\nWhy.\n\n- one\n- two\n\nFixes: #7\nReviewed-by: Tester\n\n";
    assert_eq!(message_body(message), ["Why.", "", "- one", "- two"]);
    assert_eq!(message_body("Subject\n\nFixes: #7\n"), Vec::<&str>::new());
    // A last paragraph that only looks like one is text.
    assert_eq!(
        message_body("Subject\n\nNote: this\nis prose.\n"),
        ["Note: this", "is prose."]
    );
    assert_eq!(message_body("Subject"), Vec::<&str>::new());
    assert_eq!(message_body(""), Vec::<&str>::new());
}
