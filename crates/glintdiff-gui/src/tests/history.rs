//! The History tab: whose commits it lists, the commits that are its own above the ones it
//! builds on, the chosen commit beside them, and what can be done with each.

use std::io::Write as _;

use super::*;
use crate::frame_ui::WindowTab;
use crate::history_page::{COMMIT_BACK_KEY, COMMIT_BROWSE_KEY, COMMIT_OPEN_KEY, COMMIT_PANE_KEY};
use crate::history_ui::{COMMITS_SCROLL_KEY, HistoryOf};
use crate::rows::BranchRow;

const FEATURE: &str = "refs/heads/feat/session";
const OTHER: &str = "refs/heads/fix/login";

/// `main` with `below` commits and the branch that is checked out with `own` more, both a
/// minute apart and at the same time, beside a branch with two commits, a tag, a fetched pull
/// request and a linked worktree.
pub(super) fn history_fixture(below: usize, own: usize) -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "tag.gpgsign=false"])
            .args(args)
            .current_dir(&repo)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    let mut import = Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(&repo)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut to = import.stdin.take().unwrap();
        let mut commit =
            |branch: &str, from: Option<&str>, at: usize, message: &str, file: &str| {
                let at = 1_700_000_000 + at * 60;
                let from = from.map_or(String::new(), |from| format!("from {from}\n"));
                let text = format!("pub const AT: usize = {at};\n");
                write!(
                    to,
                    "commit {branch}\ncommitter Reviewer <reviewer@example.com> {at} +0000\n\
                 data {}\n{message}\n{from}M 100644 inline {file}\ndata {}\n{text}\n",
                    message.len(),
                    text.len()
                )
                .unwrap();
            };
        let main = "refs/heads/main";
        for i in 1..=below {
            commit(main, None, i, &format!("Base {i}"), "src/base.rs");
        }
        for i in 1..=own {
            let from = (i == 1).then_some(main);
            let message = format!(
                "Own {i}\n\nWhat it is for.\n\nReviewed-by: Somebody <somebody@example.com>\n"
            );
            commit(FEATURE, from, below + i, &message, "src/session.rs");
        }
        for i in 1..=2 {
            let from = (i == 1).then_some(main);
            commit(
                OTHER,
                from,
                below + i,
                &format!("Login {i}"),
                "src/login.rs",
            );
        }
    }
    assert!(import.wait().unwrap().success());
    git(&["checkout", "-q", "feat/session"]);
    git(&["tag", "v1.0.0", "main"]);
    git(&["update-ref", "refs/glintdiff/pr/origin/7/head", OTHER]);
    git(&["update-ref", "refs/glintdiff/pr/origin/7/base", "main"]);
    git(&["worktree", "add", "-q", "../linked", "fix/login"]);
    Fixture {
        _dir: dir,
        config: GuiConfig {
            repo_path: repo,
            cli_base: None,
            target: DiffTarget::BranchAndWorkingTree,
            cli_theme: Some("auto".into()),
            open_pr: None,
            view: WorkspaceView::Review,
        },
    }
}

/// A window on the History tab.
fn window(fx: &Fixture) -> Runtime<AppState> {
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    text_key(&mut rt, "4");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
    rt
}

/// The same `width` points wide.
fn window_of(fx: &Fixture, width: f32) -> Runtime<AppState> {
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = Runtime::new(state, view, (width, 700.0), Env::new(true, 2.0));
    rt.on_key = Some(handle_key);
    rt.poll = Some(crate::poll_state);
    settle(&mut rt);
    text_key(&mut rt, "4");
    settle(&mut rt);
    rt
}

fn open_commit(s: &AppState) -> String {
    let open = s.history.inspector.as_ref().expect("a commit");
    open.detail.subject.clone()
}

/// The subjects that are listed, and how many of them are its own.
fn listed(s: &AppState) -> (Vec<String>, usize) {
    let rows = 0..s.history.len();
    let own = rows.clone().filter(|row| s.history.is_own(*row)).count();
    let subjects = rows.filter_map(|row| s.history.entry(row));
    (subjects.map(|entry| entry.subject.clone()).collect(), own)
}

/// Gives the list on the left the keyboard, with its cursor on `of`.
fn choose(rt: &mut Runtime<AppState>, of: HistoryOf) {
    rt.update(move |s, tx| {
        s.branch_row_pressed(of);
        s.focus_pane(FocusPane::Files, tx);
    });
    settle(rt);
}

fn pull_request() -> glintdiff_core::pull_request::PullRequestKey {
    glintdiff_core::pull_request::PullRequestKey::new("origin", 7).unwrap()
}

fn linked_worktree(s: &AppState) -> HistoryOf {
    let linked = s.worktrees.iter().find(|worktree| !worktree.is_current);
    HistoryOf::Worktree(linked.expect("the linked worktree").key())
}

#[test]
fn the_commits_of_the_review_stand_above_what_it_builds_on() {
    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    let (subjects, own) = listed(&rt.state);
    assert_eq!(subjects, ["Own 2", "Own 1", "Base 3", "Base 2", "Base 1"]);
    assert_eq!(own, 2);
    let drawn = drawn_text(&rt);
    for said in [
        "feat/session and what it builds on",
        "On this branch",
        "Before it, on main",
    ] {
        assert!(drawn.contains(said), "{said} is missing:\n{drawn}");
    }

    // The commit under the cursor shows beside the list, and follows it.
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    assert_eq!(open_commit(&rt.state), "Own 2");
    for said in ["What it is for.", "Reviewed-by", "1 file"] {
        assert!(drawn.contains(said), "{said} is missing:\n{drawn}");
    }
    text_key(&mut rt, "j");
    text_key(&mut rt, "j");
    settle(&mut rt);
    assert_eq!(open_commit(&rt.state), "Base 3");
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff, "and stays there");

    // Every branch in one list, and back.
    text_key(&mut rt, "a");
    settle(&mut rt);
    let (subjects, own) = listed(&rt.state);
    assert_eq!((subjects.len(), own), (7, 0));
    text_key(&mut rt, "a");
    settle(&mut rt);
    assert_eq!(listed(&rt.state).1, 2);
}

#[test]
fn the_first_page_of_a_long_history_shows_at_once_and_scrolling_reads_on() {
    let fx = history_fixture(900, 230);
    let mut rt = window(&fx);
    let pages = |s: &AppState| (s.history.own.as_ref().unwrap().len(), s.history.log.len());
    assert_eq!(pages(&rt.state), (200, 200), "a page of each, not all");
    let built = built_keys(&rt, "commit-").len();
    assert!(built < 90, "{built} rows are built");

    let [x, y] = rect_center(element_rect(&rt, COMMITS_SCROLL_KEY));
    let mut wheels = 0;
    while pages(&rt.state) != (230, 900) {
        rt.wheel(x, y, -4000.0);
        frames(&mut rt);
        wheels += 1;
        assert!(wheels < 60, "scrolling ends at {:?}", pages(&rt.state));
    }
    settle(&mut rt);
    let own = |s: &AppState| {
        (0..s.history.len())
            .filter(|row| s.history.is_own(*row))
            .count()
    };
    assert_eq!(own(&rt.state), 230);
    // Nothing of it moved the cursor or the commit beside the list.
    assert_eq!(rt.state.history.cursor, 0);
    assert_eq!(open_commit(&rt.state), "Own 230");
}

#[test]
fn the_list_on_the_left_has_everything_under_one_filter() {
    let fx = history_fixture(2, 1);
    let mut rt = window(&fx);
    let names = |s: &AppState| -> Vec<String> {
        let refs = &s.branches.refs;
        s.branch_rows()
            .rows()
            .iter()
            .map(|row| match row {
                BranchRow::Item => "item".to_string(),
                BranchRow::Section(name) => format!("[{name}]"),
                BranchRow::Worktree(at) => s.worktrees[*at].name.clone(),
                BranchRow::PullRequest(at) => refs.pull_requests[*at].title.clone(),
                BranchRow::Ref(at) => refs.rows[*at].short_name.clone(),
                BranchRow::Note(note) => note.clone(),
            })
            .collect()
    };
    assert_eq!(
        names(&rt.state),
        [
            "item",
            "[Worktrees]",
            "repo",
            "linked",
            "[Pull requests fetched here]",
            "Login 2",
            "[Branches]",
            "feat/session",
            "fix/login",
            "main",
            "[Tags]",
            "v1.0.0"
        ]
    );
    // The refs of a fetched pull request are no branches, and it is counted like one.
    let request = &rt.state.branches.refs.pull_requests[0];
    assert_eq!(request.ahead.map(|count| count.ahead), Some(2));
    assert!(!drawn_text(&rt).contains("refs/glintdiff"));

    text_key(&mut rt, "h");
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    text_key(&mut rt, "f");
    settle(&mut rt);
    text_key(&mut rt, "login");
    assert_eq!(
        names(&rt.state),
        [
            "[Worktrees]",
            "linked",
            "[Pull requests fetched here]",
            "Login 2",
            "[Branches]",
            "fix/login"
        ],
        "as it is typed"
    );
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    assert_eq!(rt.state.history.of, linked_worktree(&rt.state));
    assert_eq!(listed(&rt.state).0[..2], ["Login 2", "Login 1"]);
}

#[test]
fn going_through_the_list_shows_the_commits_of_each_and_asks_for_one_at_a_time() {
    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    text_key(&mut rt, "g");
    text_key(&mut rt, "c");
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    rt.update(|s, _| s.hold_answers());
    let mut most = 0;
    for _ in 0..6 {
        text_key(&mut rt, "j");
        most = most.max(rt.state.outstanding_requests());
    }
    assert!(most <= 5, "{most} requests wait at once");
    let row = rt.state.branch_selected().unwrap();
    assert_eq!(
        rt.state.history_of_row(&row),
        Some(HistoryOf::Ref("refs/heads/main".into()))
    );
    loop {
        let mut any = false;
        rt.update(|s, _| any = s.release_answer());
        rest(&mut rt);
        if !any {
            break;
        }
    }
    let (subjects, own) = listed(&rt.state);
    assert_eq!(subjects, ["Base 3", "Base 2", "Base 1"], "of the last one");
    assert_eq!(own, 0);
    assert_eq!(open_commit(&rt.state), "Base 3");
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);

    // `Enter` goes on in the commits, `h` comes back.
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    text_key(&mut rt, "h");
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    text_key(&mut rt, "g");
    text_key(&mut rt, "c");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
}

#[test]
fn every_kind_of_row_can_be_opened_compared_and_browsed_by_key() {
    let fx = history_fixture(3, 2);
    let range = |rt: &Runtime<AppState>| match &rt.state.config.target {
        DiffTarget::Range { head, .. } => head.clone(),
        other => panic!("{other:?}"),
    };
    let request = HistoryOf::PullRequest(pull_request());
    let tag = HistoryOf::Ref("refs/tags/v1.0.0".into());
    let branch = HistoryOf::Ref(OTHER.into());

    // `o`: a piece of work of its own, with nothing checked out.
    for (of, head) in [
        (&request, pull_request().head_ref()),
        (&branch, OTHER.into()),
    ] {
        let mut rt = window(&fx);
        choose(&mut rt, of.clone());
        text_key(&mut rt, "o");
        settle(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Changes);
        assert_eq!(range(&rt), head);
        assert_eq!(rt.state.open_items.items().len(), 2);
        assert_eq!(rt.state.entries.len(), 1);
    }
    let mut rt = window(&fx);
    let worktree = linked_worktree(&rt.state);
    choose(&mut rt, worktree.clone());
    text_key(&mut rt, "o");
    settle(&mut rt);
    let open = open_repository_path(&rt.state).unwrap();
    assert!(open.ends_with("linked"), "{open:?}");

    // `c`: against the base of this review.
    for (of, head) in [
        (&worktree, "fix/login"),
        (&branch, OTHER),
        (&tag, "refs/tags/v1.0.0"),
    ] {
        let mut rt = window(&fx);
        choose(&mut rt, of.clone());
        text_key(&mut rt, "c");
        settle(&mut rt);
        assert_eq!(range(&rt), head, "{of:?}");
    }

    // `b`: its files in Code, read-only.
    for of in [&request, &tag, &branch, &worktree] {
        let mut rt = window(&fx);
        choose(&mut rt, of.clone());
        text_key(&mut rt, "b");
        settle(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Code, "{of:?}");
        assert!(rt.state.is_read_only_browse(), "{of:?}");
        let has_login = rt.state.repo_files.contains(&"src/login.rs".to_string());
        assert_eq!(has_login, *of != tag, "{of:?}");
        press(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        assert!(!rt.state.is_read_only_browse(), "{of:?}");
    }

    // `y` copies the path of a worktree, and a branch has none.
    let mut rt = window(&fx);
    choose(&mut rt, worktree);
    text_key(&mut rt, "y");
    let said = rt.state.status_message.clone().unwrap();
    assert!(
        said.starts_with("Copied ") && said.contains("linked"),
        "{said}"
    );
    choose(&mut rt, branch);
    for key in ["y", "e"] {
        text_key(&mut rt, key);
        let said = rt.state.status_message.clone().unwrap();
        assert_eq!(said, "Only a worktree has a folder.", "{key}");
    }
}

#[test]
fn a_commit_leads_to_its_changes_and_to_its_files() {
    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    text_key(&mut rt, "j");
    settle(&mut rt);
    let oid = rt.state.history.selected_oid().unwrap().to_string();
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    let target = DiffTarget::SingleCommit { rev: oid.clone() };
    assert_eq!(rt.state.config.target, target);

    // The buttons beside it do what the keys do.
    let mut rt = window(&fx);
    click(&mut rt, COMMIT_OPEN_KEY);
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    for by_key in [true, false] {
        let mut rt = window(&fx);
        text_key(&mut rt, "j");
        settle(&mut rt);
        match by_key {
            true => text_key(&mut rt, "b"),
            false => click(&mut rt, COMMIT_BROWSE_KEY),
        }
        settle(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Code);
        assert_eq!(
            rt.state.browse_ref().map(|b| b.rev.as_str()),
            Some(oid.as_str())
        );
        assert!(drawn_text(&rt).contains("read-only"));
    }

    // From the commit itself: a file of it, and its parent.
    let mut rt = window(&fx);
    text_key(&mut rt, "l");
    assert_eq!(rt.state.focused_pane(), FocusPane::Inspector);
    text_key(&mut rt, "j");
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(open_commit(&rt.state), "Own 1", "the parent");
    assert_eq!(rt.state.history.cursor, 0, "the list stays");
    text_key(&mut rt, "G");
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some("src/session.rs"));
}

#[test]
fn browsing_and_comparing_ask_first_when_there_is_unsent_text() {
    let fx = history_fixture(3, 2);
    for key in ["b", "c", "o"] {
        let mut rt = window(&fx);
        choose(&mut rt, HistoryOf::Ref(OTHER.into()));
        rt.update(|s, _| s.assistant_input = rune::TextEdit::new("Why?"));
        text_key(&mut rt, key);
        settle(&mut rt);
        assert!(rt.state.switch_awaits_answer(), "{key}");
        assert_eq!(rt.state.tab(), WindowTab::History, "{key}");
        press(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        assert_eq!(rt.state.assistant_input.text, "Why?", "{key}");
        assert_eq!(rt.state.tab(), WindowTab::History, "{key}");
        assert!(rt.state.browse_ref().is_none(), "{key}");
        assert!(rt.state.config.target.is_checked_out(), "{key}");

        text_key(&mut rt, key);
        settle(&mut rt);
        rt.update(|s, _| s.confirm_switch());
        settle(&mut rt);
        assert!(rt.state.assistant_input.text.is_empty(), "{key}");
        assert_ne!(rt.state.tab(), WindowTab::History, "{key}");
        assert_eq!(rt.state.is_read_only_browse(), key == "b", "{key}");
    }
    // A commit asks in the same way.
    let mut rt = window(&fx);
    rt.update(|s, _| s.assistant_input = rune::TextEdit::new("Why?"));
    for key in [Key::Text("b".into()), Key::Enter] {
        press(&mut rt, key.clone(), plain());
        settle(&mut rt);
        // The changes of a commit of this branch are the same review: nothing is lost.
        assert_eq!(rt.state.switch_awaits_answer(), key != Key::Enter);
        press(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        assert_eq!(rt.state.assistant_input.text, "Why?");
    }
}

#[test]
fn in_a_narrow_window_the_commit_takes_the_place_of_the_list() {
    let fx = history_fixture(3, 2);
    let mut rt = window_of(&fx, 760.0);
    assert!(rt.state.list_shown(), "the branches are beside the commits");
    assert!(rt.find(COMMIT_PANE_KEY).is_none());
    text_key(&mut rt, "j");
    text_key(&mut rt, "j");
    settle(&mut rt);
    for back in ["Esc", COMMIT_BACK_KEY] {
        press(&mut rt, Key::Enter, plain());
        settle(&mut rt);
        assert_eq!(open_commit(&rt.state), "Base 3");
        assert!(
            rt.find(COMMITS_SCROLL_KEY).is_none(),
            "in place of the list"
        );
        assert!(rt.find("commit-header").is_some());
        assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
        match back {
            "Esc" => press(&mut rt, Key::Escape, plain()),
            key => click(&mut rt, key),
        }
        settle(&mut rt);
        assert!(rt.find("commit-header").is_none(), "{back}");
        assert!(rt.find(COMMITS_SCROLL_KEY).is_some(), "{back}");
        assert_eq!(rt.state.history.cursor, 2, "{back}");
        assert_eq!(rt.state.focused_pane(), FocusPane::Diff, "{back}");
    }
    // `Enter` once more goes on to its changes, and History comes back to the commit.
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    text_key(&mut rt, "4");
    settle(&mut rt);
    assert_eq!(open_commit(&rt.state), "Base 3");
    assert!(rt.find("commit-header").is_some());

    // In a middling one the branches fold away first, and `⌘B` brings them in its place.
    let mut rt = window_of(&fx, 1000.0);
    assert!(!rt.state.list_shown());
    assert!(rt.find(COMMIT_PANE_KEY).is_some());
    press(&mut rt, Key::Text("b".into()), command());
    settle(&mut rt);
    assert!(rt.state.list_shown());
    assert!(rt.find(COMMIT_PANE_KEY).is_none());
    press(&mut rt, Key::Text("b".into()), command());
    settle(&mut rt);
    assert!(!rt.state.list_shown());
    assert!(rt.find(COMMIT_PANE_KEY).is_some());
}

#[test]
fn a_file_has_its_own_commits_in_the_list_and_escape_leaves_them() {
    let fx = history_fixture(3, 2);
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    assert_eq!(rt.state.shown_path(), Some("src/session.rs"));
    text_key(&mut rt, "4");
    settle(&mut rt);
    text_key(&mut rt, "H");
    settle(&mut rt);
    let file = rt.state.history.file.as_ref().expect("the file's commits");
    assert_eq!((file.path.as_str(), file.len()), ("src/session.rs", 2));
    assert!(drawn_text(&rt).contains("Commits of src/session.rs"));
    assert_eq!(open_commit(&rt.state), "Own 2");
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(rt.state.history.file.is_none());
    assert_eq!(listed(&rt.state).1, 2);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
}

#[test]
fn new_commits_come_in_with_a_reload_and_the_cursor_stays_on_its_commit() {
    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    text_key(&mut rt, "j");
    text_key(&mut rt, "j");
    settle(&mut rt);
    let before = rt.state.history.selected_oid().map(str::to_string);
    let out = Command::new("git")
        .args(["-c", "commit.gpgsign=false", "-c", "user.name=Reviewer"])
        .args(["-c", "user.email=reviewer@example.com"])
        .args(["commit", "-q", "--allow-empty", "-m", "Own 3"])
        .current_dir(&fx.config.repo_path)
        .output()
        .unwrap();
    assert!(out.status.success());
    text_key(&mut rt, "r");
    settle(&mut rt);
    assert_eq!(listed(&rt.state).0[0], "Own 3");
    assert_eq!(listed(&rt.state).1, 3);
    assert_eq!(rt.state.history.selected_oid().map(str::to_string), before);
    assert_eq!(open_commit(&rt.state), "Base 3");
}

fn commit_in(fx: &Fixture, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "commit.gpgsign=false", "-c", "user.name=Reviewer"])
        .args(["-c", "user.email=reviewer@example.com"])
        .args(args)
        .current_dir(&fx.config.repo_path)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

#[test]
fn a_branch_merged_both_ways_has_only_its_own_commits_above() {
    let fx = history_fixture(2, 1);
    let commit = |message: &str| commit_in(&fx, &["commit", "-q", "--allow-empty", "-m", message]);
    // Each branch takes in the tip the other one had: they share two newest commits.
    commit_in(&fx, &["checkout", "-q", "main"]);
    commit("Base 3");
    commit_in(&fx, &["branch", "before"]);
    commit_in(
        &fx,
        &["merge", "-q", "--no-ff", "-m", "Into main", "feat/session"],
    );
    commit_in(&fx, &["checkout", "-q", "feat/session"]);
    commit_in(
        &fx,
        &["merge", "-q", "--no-ff", "-m", "Into session", "before"],
    );
    commit("Own 2");
    commit_in(&fx, &["branch", "-q", "-D", "before"]);

    let rt = window(&fx);
    let (subjects, own) = listed(&rt.state);
    assert_eq!(subjects[..own], ["Own 2", "Into session"]);
    let mut below = subjects[own..].to_vec();
    below.sort();
    assert_eq!(below, ["Base 1", "Base 2", "Base 3", "Own 1"]);
}

/// Takes one answer that was held back.
fn answer(rt: &mut Runtime<AppState>) -> bool {
    let mut any = false;
    rt.update(|s, _| any = s.release_answer());
    rest(rt);
    any
}

fn deliver(rt: &mut Runtime<AppState>) {
    while answer(rt) {}
    settle(rt);
}

#[test]
fn a_reload_while_more_commits_are_read_still_brings_the_new_ones() {
    // More of the ones below, and more of its own.
    for (below, own) in [(450, 2), (3, 230)] {
        let fx = history_fixture(below, own);
        for page_first in [true, false] {
            let when = format!("{below} below, {own} own, page first: {page_first}");
            let mut rt = window(&fx);
            for _ in 0..2 {
                text_key(&mut rt, "j");
            }
            settle(&mut rt);
            commit_in(&fx, &["commit", "-q", "--allow-empty", "-m", "Newest"]);
            rt.update(|s, _| s.hold_answers());
            if !page_first {
                text_key(&mut rt, "r");
            }
            rt.update(|s, _| {
                let end = s.history.drawn_len();
                s.commits_in_view(0..end);
            });
            assert!(rt.state.history.is_loading(), "{when}");
            if page_first {
                text_key(&mut rt, "r");
            }
            // The reader goes on meanwhile, and stays on the commit they reach.
            text_key(&mut rt, "j");
            let on = rt.state.history.selected_oid().map(str::to_string);
            deliver(&mut rt);
            assert_eq!(listed(&rt.state).0[0], "Newest", "{when}");
            assert_eq!(rt.state.history.selected_oid().map(str::to_string), on);
            assert!(!rt.state.history.is_loading(), "{when}");
            commit_in(&fx, &["reset", "-q", "--soft", "HEAD~1"]);
        }
    }
}

#[test]
fn a_page_of_commits_that_was_asked_for_before_the_filter_does_not_come_in() {
    let fx = history_fixture(450, 2);
    let mut rt = window(&fx);
    rt.update(|s, _| {
        s.hold_answers();
        let end = s.history.drawn_len();
        s.commits_in_view(0..end);
        s.history.filter = rune::TextEdit::new("Login");
        s.apply_commit_filter();
        s.history_cycle_scope();
    });
    assert!(rt.state.history.is_loading());
    while answer(&mut rt) {
        let (subjects, _) = listed(&rt.state);
        assert!(
            subjects.iter().all(|subject| subject.starts_with("Login")),
            "{} commits that were not asked for",
            subjects.len()
        );
    }
    settle(&mut rt);
    assert_eq!(listed(&rt.state).0, ["Login 2", "Login 1"]);
}

#[test]
fn the_commits_the_cursor_only_passes_are_not_read() {
    let fx = history_fixture(20, 2);
    let mut rt = window(&fx);
    rt.update(|s, _| s.hold_answers());
    let asked = rt.state.history.inspector_seq;
    for _ in 0..12 {
        text_key(&mut rt, "j");
        assert!(rt.state.outstanding_requests() <= 1);
    }
    deliver(&mut rt);
    assert_eq!(rt.state.history.inspector_seq, asked + 2, "first and last");
    assert_eq!(open_commit(&rt.state), "Base 10");
}

#[test]
fn a_list_of_branches_and_counts_that_come_late_change_nothing() {
    use glintdiff_core::refs::{AheadBehind, RefList};

    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    let ahead = |s: &AppState| -> Vec<(String, Option<u32>)> {
        let rows = s.branches.refs.rows.iter();
        rows.map(|row| (row.full_name.clone(), row.ahead.map(|count| count.ahead)))
            .collect()
    };
    let before = ahead(&rt.state);
    assert!(before.contains(&(OTHER.into(), Some(2))), "{before:?}");
    let base = rt.state.branches.base.clone();
    let late = AheadBehind {
        ahead: 99,
        ..Default::default()
    };
    rt.update(move |s, _| {
        let (list, counts) = (s.branches.seq - 1, s.branches.counts_seq - 1);
        s.apply_branches_loaded(list, RefList::default(), Some("It is late.".into()));
        s.apply_branch_counts(
            counts,
            Some("another".into()),
            vec![(OTHER.into(), late)],
            Some("They are late.".into()),
        );
    });
    settle(&mut rt);
    assert_eq!(ahead(&rt.state), before);
    assert_eq!(rt.state.branches.base, base);
    assert_eq!(rt.state.branches.error, None);
    assert_eq!(rt.state.branches.counts_error, None);
}

#[test]
fn a_row_says_the_day_and_the_time_of_its_commit() {
    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    // Four minutes after the first commit, when a time could be said as minutes ago.
    let newest = 1_700_000_000 + 5 * 60;
    let now = chrono::DateTime::from_timestamp(newest + 30, 0).unwrap();
    rt.update(move |s, _| s.clock = glintdiff_core::comment_time::Clock::fixed(now));
    settle(&mut rt);
    let drawn = drawn_text(&rt);
    for time in ["Nov 14, 22:14", "Nov 14, 22:17", "Nov 14, 22:18"] {
        assert!(drawn.contains(time), "{time} is missing:\n{drawn}");
    }
}
