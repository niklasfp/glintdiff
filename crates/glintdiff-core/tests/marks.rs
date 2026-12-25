//! What a mark is of. A reviewer marks the text in front of them, which need not be the file's
//! any more: every way to load a file gives a row whose hash and content are those of the bytes
//! it shows, so that the mark holds for exactly that version in the next change list.

use std::path::Path;

use glintdiff_core::ReviewWorkspace;
use glintdiff_core::diff::DiffOptions;
use glintdiff_core::git::{DiffTarget, FileChangeStat};
use glintdiff_core::review_scope::RangePart;
use glintdiff_core::shown_file::{ShownChange, ShownFile};
use glintdiff_core::store::{DerivedStatus, ReviewStatus};

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

const BASE: &str = "fn a() {}\nfn b() {}\nfn c() {}\n";
/// The version the review starts with.
const FIRST: &str = "fn a() {}\nfn b() { first() }\nfn c() {}\n";
const SECOND: &str = "fn a() { second() }\nfn b() {}\nfn c() {}\nfn d() {}\n";
/// What was reviewed before `FIRST`, for "Since Last Review".
const EARLIER: &str = "fn a() {}\nfn b() { earlier() }\nfn c() {}\n";

#[derive(Clone, Copy, Debug, PartialEq)]
enum View {
    Diff,
    Source,
}

/// When the version that is marked was loaded, and with which row.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Loaded {
    /// Before the file moved on.
    Before,
    /// After it did, with the row and the workspace of before.
    AfterWithOldRow,
    /// Before it did, and once more with the row of a new list: the version on screen is kept.
    KeptWithNewRow,
}

const CASES: [(View, Loaded, &str); 6] = [
    (View::Diff, Loaded::Before, "diff_before.rs"),
    (View::Diff, Loaded::AfterWithOldRow, "diff_after.rs"),
    (View::Diff, Loaded::KeptWithNewRow, "diff_kept.rs"),
    (View::Source, Loaded::Before, "source_before.rs"),
    (View::Source, Loaded::AfterWithOldRow, "source_after.rs"),
    (View::Source, Loaded::KeptWithNewRow, "source_kept.rs"),
];

/// Writes `content` to every file, or deletes them, and commits that.
fn put(repo: &Path, content: Option<&str>, commit: bool) {
    for (_, _, path) in CASES {
        let file = repo.join(path);
        match content {
            Some(content) => std::fs::write(file, content).unwrap(),
            None if file.exists() => std::fs::remove_file(file).unwrap(),
            None => {}
        }
    }
    if commit {
        git(repo, &["add", "-A"]);
        git(
            repo,
            &["commit", "--quiet", "--allow-empty", "-m", "change"],
        );
    }
}

/// The version in the pane.
#[derive(Clone)]
struct Pane {
    shown: Option<ShownFile>,
    /// What a mark is stored for: the old side's blob, and the text shown (`None`: deleted).
    old_oid: Option<String>,
    text: Option<Vec<u8>>,
    view: Loadable,
}

#[derive(Clone)]
enum Loadable {
    Diff(Box<glintdiff_core::FocusedFileView>),
    Source(Box<glintdiff_core::SourceFileView>),
}

impl Pane {
    /// `None` when the version cannot be marked. `gone`: the file did not exist when the text
    /// was read, so a text in the Source view is the last one it had.
    fn load(
        ws: &ReviewWorkspace,
        view: View,
        row: &FileChangeStat,
        shown: Option<&ShownFile>,
        gone: bool,
    ) -> Option<Self> {
        let opts = DiffOptions::default();
        match view {
            View::Diff => {
                let (view, _) = ws.load_shown_file(row, &opts, false, shown).unwrap();
                Some(Self {
                    shown: ShownFile::of_diff(&view),
                    old_oid: view.stat.old_oid.clone(),
                    text: view.blobs.new_bytes.clone(),
                    view: Loadable::Diff(Box::new(view)),
                })
            }
            View::Source => {
                let (mut view, _) = ws.load_shown_source(&row.path, false, shown).unwrap();
                ws.compare_source(&mut view, row, &opts, false).unwrap();
                let change = view.change()?;
                let deleted = gone && change.content.is_none();
                Some(Self {
                    shown: ShownFile::of_source(&view),
                    old_oid: change.stat.old_oid.clone(),
                    text: view.blob.bytes.clone().filter(|_| !deleted),
                    view: Loadable::Source(Box::new(view)),
                })
            }
        }
    }

    fn change(&self) -> ShownChange<'_> {
        match &self.view {
            Loadable::Diff(view) => view.change(),
            Loadable::Source(view) => view.change().unwrap(),
        }
    }
}

fn row_of(rows: &[glintdiff_core::ReviewedFileEntry], path: &str) -> Option<FileChangeStat> {
    let row = rows.iter().find(|entry| entry.stat.path == path);
    row.map(|entry| entry.stat.clone())
}

/// After a mark and a new change list, a file is `Reviewed` exactly when the version that was
/// marked is the one the list has: in every mode and view, whatever happened to the file since,
/// and whichever row it was loaded with.
#[test]
fn a_file_is_reviewed_exactly_when_the_version_shown_is_the_one_listed() {
    let head = || "HEAD".to_string();
    let modes = [
        DiffTarget::BranchAndWorkingTree,
        DiffTarget::UncommittedOnly,
        DiffTarget::CommittedOnly,
        // A name that moves on with every commit, and in `run` a commit that never does.
        DiffTarget::SingleCommit { rev: head() },
        DiffTarget::SingleCommit { rev: String::new() },
        DiffTarget::SinceLastReview,
        DiffTarget::Range {
            base: "main".to_string(),
            head: "feat".to_string(),
            name: None,
            part: RangePart::All,
        },
        DiffTarget::Range {
            base: "main".to_string(),
            head: "feat".to_string(),
            name: None,
            part: RangePart::SinceReview,
        },
    ];
    let steps: [(&str, &[Option<&str>]); 5] = [
        ("nothing", &[]),
        ("changed", &[Some(SECOND)]),
        ("deleted", &[None]),
        ("changed and changed back", &[Some(SECOND), Some(FIRST)]),
        ("undone", &[Some(BASE)]),
    ];
    let failures: Vec<String> = std::thread::scope(|scope| {
        let runs: Vec<_> = modes
            .iter()
            .map(|target| {
                scope.spawn(move || {
                    let mut failures = Vec::new();
                    for start in [Some(FIRST), None] {
                        for (name, steps) in steps {
                            for commit in [false, true] {
                                let what = format!(
                                    "{target:?}, starts {}, {name}, committed: {commit}",
                                    start.map_or("deleted", |_| "changed"),
                                );
                                run(target, start, steps, commit, &what, &mut failures);
                            }
                        }
                    }
                    failures
                })
            })
            .collect();
        runs.into_iter()
            .flat_map(|run| run.join().unwrap())
            .collect()
    });
    assert!(
        failures.is_empty(),
        "{} wrong:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

fn run(
    target: &DiffTarget,
    start: Option<&str>,
    steps: &[Option<&str>],
    commit: bool,
    what: &str,
    failures: &mut Vec<String>,
) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "--quiet", "-b", "main"]);
    git(repo, &["config", "core.autocrlf", "false"]);
    put(repo, Some(BASE), true);
    git(repo, &["checkout", "--quiet", "-b", "feat"]);
    let mut target = target.clone();
    let since_head = matches!(
        target,
        DiffTarget::Range {
            part: RangePart::SinceReview,
            ..
        }
    );
    let since = since_head || target == DiffTarget::SinceLastReview;
    if since {
        put(repo, Some(EARLIER), since_head);
        let ws = ReviewWorkspace::open(repo, Some("main"), target.clone()).unwrap();
        let (rows, _) = ws.load_file_entries().unwrap();
        for (_, _, path) in CASES {
            let row = row_of(&rows, path).unwrap();
            let pane = Pane::load(&ws, View::Diff, &row, None, false).unwrap();
            ws.mark_shown_file(&pane.change(), ReviewStatus::Reviewed)
                .unwrap();
        }
        // The list says that every file of this head is reviewed.
        ws.load_file_entries().unwrap();
    }
    put(repo, start, target != DiffTarget::UncommittedOnly);
    if let DiffTarget::SingleCommit { rev } = &mut target
        && rev.is_empty()
    {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo)
            .output()
            .unwrap();
        *rev = String::from_utf8(out.stdout).unwrap().trim().to_string();
    }

    let open = || ReviewWorkspace::open(repo, Some("main"), target.clone()).unwrap();
    let old_ws = open();
    let (old_rows, _) = old_ws.load_file_entries().unwrap();
    let mut panes: Vec<Option<Pane>> = CASES
        .iter()
        .map(|(view, loaded, path)| {
            let row = row_of(&old_rows, path).unwrap_or_else(|| panic!("{what}: {path}"));
            (*loaded != Loaded::AfterWithOldRow)
                .then(|| Pane::load(&old_ws, *view, &row, None, start.is_none()))
                .flatten()
        })
        .collect();
    for step in steps {
        put(repo, *step, commit);
    }

    let new_ws = open();
    let (new_rows, _) = new_ws.load_file_entries().unwrap();
    for ((view, loaded, path), pane) in CASES.iter().zip(&mut panes) {
        let now = steps.last().copied().unwrap_or(start);
        // A row that names the content of a file whose Source view has none by now: there is
        // no text on screen to mark.
        let no_text = *view == View::Source && *loaded == Loaded::AfterWithOldRow && now.is_none();
        let mut cannot = || {
            if !no_text {
                failures.push(format!("{what}, {view:?} {loaded:?}: cannot be marked"));
            }
        };
        let row = match loaded {
            Loaded::Before => {
                if pane.is_none() {
                    cannot();
                }
                continue;
            }
            Loaded::AfterWithOldRow => row_of(&old_rows, path),
            Loaded::KeptWithNewRow => row_of(&new_rows, path),
        };
        let shown = pane.take().and_then(|pane| pane.shown);
        let ws = match loaded {
            Loaded::AfterWithOldRow => &old_ws,
            _ => &new_ws,
        };
        // A file that is no change any more is not marked.
        let read = match loaded {
            Loaded::AfterWithOldRow => now,
            _ => start,
        };
        if let Some(row) = row {
            *pane = Pane::load(ws, *view, &row, shown.as_ref(), read.is_none());
            if pane.is_none() {
                cannot();
            }
        }
    }
    for pane in panes.iter().flatten() {
        new_ws
            .mark_shown_file(&pane.change(), ReviewStatus::Reviewed)
            .unwrap();
    }

    let ws = open();
    let (rows, _) = ws.load_file_entries().unwrap();
    for ((view, loaded, path), pane) in CASES.iter().zip(&panes) {
        let Some(pane) = pane else { continue };
        let mut fail = |why: String| failures.push(format!("{what}, {view:?} {loaded:?}: {why}"));
        let snapshot = ws.store.load_file_snapshot(ws.session.id, path).unwrap();
        // A deletion has no content to keep; an earlier review's stays. Nor has a file that all
        // changes leave as it was: only what the part shows of it is marked.
        let only_in_part = since_head && pane.change().stat.whole.is_none();
        if pane.text.is_some() && snapshot != pane.text && !only_in_part {
            fail(format!(
                "kept {:?}, shown {:?}",
                snapshot.as_deref().map(String::from_utf8_lossy),
                pane.text.as_deref().map(String::from_utf8_lossy),
            ));
        }
        let Some(entry) = rows.iter().find(|entry| entry.stat.path == *path) else {
            // Not listed: no change, or nothing new since the review.
            continue;
        };
        let listed = ws
            .load_focused_file(&entry.stat, &DiffOptions::default(), false)
            .unwrap();
        let same = listed.blobs.new_bytes == pane.text && entry.stat.old_oid == pane.old_oid;
        if same != (entry.status == DerivedStatus::Reviewed) {
            fail(format!(
                "listed as {:?}, same version: {same}",
                entry.status
            ));
        }
    }
}
