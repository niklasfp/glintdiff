//! The Commits side of Code: the commits of the review above the ones they build on, the files of
//! the open one under it with the diff of one of them in the pane, and the way back.

use std::io::Write as _;

use super::*;

/// A key or a press that leads back to the review.
pub(super) type WayBack = fn(&mut Runtime<AppState>);
use crate::commits_ui::{
    BACK_TO_REVIEW_KEY, COMMIT_HEAD_KEY, COMMIT_MESSAGE_KEY, COMMIT_PANE_KEY, CommitRow, ListCursor,
};
use crate::focus_ui::NAV_SCROLL_KEY;
use crate::frame_ui::WindowTab;
use crate::panel_toggle::SidePanel;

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

/// The same with a branch that adds a file of 400 lines, and after it a commit that changes
/// line 200 and line 300 of it, adds a second file and removes the one of the first commit.
pub(super) fn long_file_fixture() -> Fixture {
    let fx = history_fixture(3, 1);
    let write = |changed: &str| {
        let lines = (1..=400).map(|at| match at {
            200 | 300 => format!("pub const LINE_{at}: usize = {at}{changed};\n"),
            _ => format!("pub const LINE_{at}: usize = {at};\n"),
        });
        std::fs::write(
            fx.config.repo_path.join("src/long.rs"),
            lines.collect::<String>(),
        )
        .unwrap();
    };
    write("");
    commit_in(&fx, &["add", "."]);
    commit_in(&fx, &["commit", "-q", "-m", "Add the long file"]);
    write(" + 0");
    std::fs::write(
        fx.config.repo_path.join("src/other.rs"),
        "pub fn other() {}\n",
    )
    .unwrap();
    commit_in(&fx, &["rm", "-q", "src/session.rs"]);
    commit_in(&fx, &["add", "."]);
    commit_in(&fx, &["commit", "-q", "-m", "Change the long file"]);
    fx
}

/// A window on the Commits side.
fn window(fx: &Fixture) -> Runtime<AppState> {
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    to_commits(&mut rt);
    rt
}

/// The same `width` points wide.
pub(super) fn window_of(fx: &Fixture, width: f32) -> Runtime<AppState> {
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = Runtime::new(state, view, (width, 700.0), Env::new(true, 2.0));
    rt.on_key = Some(handle_key);
    rt.poll = Some(crate::poll_state);
    settle(&mut rt);
    to_commits(&mut rt);
    rt
}

pub(super) fn to_commits(rt: &mut Runtime<AppState>) {
    text_key(rt, "3");
    settle(rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
}

/// Goes down the list with `j` until the cursor is on the commit with this subject.
fn go_to_commit(rt: &mut Runtime<AppState>, subject: &str) {
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    text_key(rt, "g");
    text_key(rt, "g");
    for _ in 0..40 {
        settle(rt);
        if on_commit(&rt.state).as_deref() == Some(subject) {
            return;
        }
        text_key(rt, "j");
    }
    panic!("{subject} is not listed");
}

/// The commit under the cursor of the list.
fn on_commit(s: &AppState) -> Option<String> {
    match &s.history.cursor {
        ListCursor::Commit(oid) => s.history.entry_of(oid).map(|entry| entry.subject.clone()),
        _ => None,
    }
}

pub(super) fn open_commit(s: &AppState) -> String {
    let open = s.history.inspector.as_ref().expect("a commit");
    open.detail.subject.clone()
}

/// The subjects that are listed, and how many of them are the review's own.
fn listed(s: &AppState) -> (Vec<String>, usize) {
    let list = s.history.list();
    let mut own = 0;
    let mut subjects = Vec::new();
    for at in 0..list.len() {
        if let Some(CommitRow::Commit { own: is_own, at }) = list.get(at) {
            own += usize::from(is_own);
            subjects.push(s.history.listed(is_own, at).unwrap().subject.clone());
        }
    }
    (subjects, own)
}

/// The files that are listed under the open commit.
fn listed_files(s: &AppState) -> Vec<String> {
    let list = s.history.list();
    let files = (0..list.len()).filter_map(|at| match list.cursor_at(at) {
        ListCursor::File(path) => Some(path),
        _ => None,
    });
    files.collect()
}

/// Where the reader is in the pane: the file, the side, the line and the row at the top.
fn place(rt: &mut Runtime<AppState>) -> crate::places::MainPlace {
    settle(rt);
    rt.state.main_place().expect("a file in the pane")
}

#[test]
fn the_commits_of_the_review_stand_above_what_it_builds_on() {
    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    // What it builds on is folded away, under the name of its branch.
    assert_eq!(listed(&rt.state), (vec!["Own 2".into(), "Own 1".into()], 2));
    // The newest one is open, with its files under it and the diff of the first in the pane.
    assert_eq!(open_commit(&rt.state), "Own 2");
    assert_eq!(listed_files(&rt.state), ["src/session.rs"]);
    assert_eq!(rt.state.commit_file_shown(), Some("src/session.rs"));
    let drawn = drawn_text(&rt);
    for said in [
        "Earlier commits on main",
        "One commit of this review",
        "Back to the review",
    ] {
        assert!(drawn.contains(said), "{said} is missing:\n{drawn}");
    }

    go_to_commit(&mut rt, "Own 1");
    text_key(&mut rt, "j");
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    let (subjects, own) = listed(&rt.state);
    assert_eq!(subjects, ["Own 2", "Own 1", "Base 3", "Base 2", "Base 1"]);
    assert_eq!(own, 2);
    assert_eq!(
        open_commit(&rt.state),
        "Own 2",
        "the cursor opens nothing by itself"
    );
    go_to_commit(&mut rt, "Base 3");
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(open_commit(&rt.state), "Base 3");
    assert_eq!(rt.state.commit_file_shown(), Some("src/base.rs"));
    assert!(drawn_text(&rt).contains("One commit, not part of this review"));

    // The list of a review has no commits of other branches.
    assert!(rt.find("hist-scope").is_none());
    text_key(&mut rt, "a");
    settle(&mut rt);
    assert_eq!(listed(&rt.state).1, 2);
}

#[test]
fn a_repository_on_its_default_branch_lists_its_history_and_every_branch() {
    let fx = history_fixture(3, 2);
    commit_in(&fx, &["checkout", "-q", "main"]);
    let mut rt = window(&fx);
    assert_eq!(
        listed(&rt.state),
        (vec!["Base 3".into(), "Base 2".into(), "Base 1".into()], 0)
    );
    assert!(!drawn_text(&rt).contains("Earlier commits"));
    for (by_key, listed_now) in [(true, 7), (false, 3)] {
        match by_key {
            true => text_key(&mut rt, "a"),
            false => click(&mut rt, "hist-scope"),
        }
        settle(&mut rt);
        assert_eq!(listed(&rt.state).0.len(), listed_now);
    }
}

#[test]
fn the_first_page_of_a_long_history_shows_at_once_and_scrolling_reads_on() {
    let fx = history_fixture(900, 230);
    let mut rt = window(&fx);
    // The list with the whole column to itself.
    rt.update(|s, _| s.hide_outline());
    settle(&mut rt);
    let pages = |s: &AppState| (s.history.own.as_ref().unwrap().len(), s.history.log.len());
    assert_eq!(pages(&rt.state), (200, 200), "a page of each, not all");
    let built = built_keys(&rt, "commit-").len();
    assert!(built < 90, "{built} rows are built");
    rt.update(|s, _| s.toggle_before());

    let [x, y] = rect_center(element_rect(&rt, NAV_SCROLL_KEY));
    let mut wheels = 0;
    while pages(&rt.state) != (230, 900) {
        rt.wheel(x, y, -4000.0);
        frames(&mut rt);
        wheels += 1;
        assert!(wheels < 60, "scrolling ends at {:?}", pages(&rt.state));
    }
    settle(&mut rt);
    let (subjects, own) = listed(&rt.state);
    assert_eq!((subjects.len(), own), (1130, 230));
    // Nothing of it moved the cursor or the commit in the pane.
    assert_eq!(on_commit(&rt.state).as_deref(), Some("Own 230"));
    assert_eq!(open_commit(&rt.state), "Own 230");
}

#[test]
fn every_way_back_leads_to_the_file_line_and_scroll_position_that_was_left() {
    let fx = long_file_fixture();
    let ways: [(&str, WayBack); 4] = [
        ("Esc", |rt| press(rt, Key::Escape, plain())),
        ("the button", |rt| click(rt, BACK_TO_REVIEW_KEY)),
        ("Changed", |rt| click(rt, WindowTab::Changes.key())),
        ("2", |rt| text_key(rt, "2")),
    ];
    for (way, go_back) in ways {
        let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
        settle(&mut rt);
        rt.update(|s, _| s.select_file("src/long.rs"));
        settle(&mut rt);
        rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
        for _ in 0..150 {
            text_key(&mut rt, "j");
        }
        let left = place(&mut rt);
        assert_eq!(
            (left.path.as_str(), left.line),
            ("src/long.rs", 151),
            "{way}"
        );

        to_commits(&mut rt);
        assert_eq!(rt.state.commit_file_shown(), Some("src/long.rs"), "{way}");
        // Another file, another commit, and somewhere else in it.
        go_to_commit(&mut rt, "Add the long file");
        press(&mut rt, Key::Enter, plain());
        settle(&mut rt);
        rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
        for _ in 0..30 {
            text_key(&mut rt, "j");
        }
        let in_commit = place(&mut rt);
        assert_eq!(in_commit.line, 31, "{way}");
        go_back(&mut rt);
        settle(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Changes, "{way}");
        assert_eq!(place(&mut rt), left, "{way}");

        // And the side is where it was left as well.
        to_commits(&mut rt);
        assert_eq!(open_commit(&rt.state), "Add the long file", "{way}");
        assert_eq!(place(&mut rt), in_commit, "{way}");
    }
}

#[test]
fn a_commit_is_read_and_nothing_of_the_review_changes() {
    let fx = long_file_fixture();
    let mut rt = window(&fx);
    let target = rt.state.config.target.clone();
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    for key in ["v", "x", "X", "c", "R"] {
        rt.update(|s, _| s.status_message = None);
        text_key(&mut rt, key);
        settle(&mut rt);
        let said = rt.state.status_message.clone().unwrap_or_default();
        assert!(said.starts_with("This is one commit"), "{key}: {said}");
        assert!(!rt.state.composer_open, "{key}");
        assert_eq!(rt.state.tab(), WindowTab::History, "{key}");
    }
    // What marks or comments is not there to press either.
    for key in ["btn-mark-reviewed", "btn-file-comment", "btn-open-editor"] {
        assert!(rt.find(key).is_none(), "{key}");
    }
    assert!(built_keys(&rt, "hunk-hdr-").len() == 2, "two hunks");
    assert!(built_keys(&rt, "hunk-toggle-").is_empty());
    assert_eq!(rt.state.summary.reviewed_files, 0);
    assert!(rt.state.all_comments.is_empty());

    // `\\` leads to the file in the review, where both work.
    text_key(&mut rt, "\\");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some("src/long.rs"));
    assert_eq!(rt.state.cursor_line().map(|(_, line)| line), Some(200));
    text_key(&mut rt, "v");
    settle(&mut rt);
    assert_eq!(rt.state.summary.reviewed_files, 1);
    assert_eq!(rt.state.config.target, target);
    assert_eq!(rt.state.open_items.items().len(), 1);
}

#[test]
fn the_files_of_a_commit_are_gone_through_with_the_keys() {
    let fx = long_file_fixture();
    let mut rt = window(&fx);
    let files = ["src/long.rs", "src/other.rs", "src/session.rs"];
    assert_eq!(listed_files(&rt.state), files);
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    for file in files {
        text_key(&mut rt, "j");
        settle(&mut rt);
        assert_eq!(rt.state.commit_file_shown(), Some(file));
        assert_eq!(rt.state.shown_path(), Some(file));
        assert_eq!(
            rt.state.focused_pane(),
            FocusPane::Files,
            "the keyboard stays"
        );
    }
    // `h` goes to the commit, and once more folds its files away.
    text_key(&mut rt, "h");
    assert_eq!(
        on_commit(&rt.state).as_deref(),
        Some("Change the long file")
    );
    text_key(&mut rt, "h");
    assert!(listed_files(&rt.state).is_empty());
    text_key(&mut rt, "j");
    assert_eq!(on_commit(&rt.state).as_deref(), Some("Add the long file"));

    // `]` in the diff is the next file of the commit, and ends with it.
    let open = format!("commit-{}", rt.state.history.open_oid().unwrap());
    click(&mut rt, &open);
    settle(&mut rt);
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    rt.update(|s, _| s.show_commit_file("src/long.rs"));
    settle(&mut rt);
    for file in ["src/other.rs", "src/session.rs", "src/session.rs"] {
        text_key(&mut rt, "]");
        settle(&mut rt);
        assert_eq!(rt.state.commit_file_shown(), Some(file));
    }
    // The review's own list and file stay as they were.
    text_key(&mut rt, "2");
    settle(&mut rt);
    assert_eq!(rt.state.shown_path(), Some("src/long.rs"));
}

#[test]
fn a_commit_of_many_files_leaves_the_next_one_within_reach() {
    let fx = history_fixture(2, 1);
    for at in 0..60 {
        let path = fx.config.repo_path.join(format!("src/part_{at:02}.rs"));
        std::fs::write(path, format!("pub const AT: usize = {at};\n")).unwrap();
    }
    commit_in(&fx, &["add", "."]);
    commit_in(&fx, &["commit", "-q", "-m", "Many files"]);
    let mut rt = window(&fx);
    // The list with the whole column to itself.
    rt.update(|s, _| s.hide_outline());
    settle(&mut rt);
    assert_eq!(listed_files(&rt.state).len(), 15);
    let next = rt.state.history.listed(true, 1).unwrap().oid.clone();
    assert!(
        rt.find(&format!("commit-{next}")).is_some(),
        "it is on screen"
    );

    // The rest is one press away, or comes when `]` gets there.
    click(&mut rt, "commit-more-files");
    settle(&mut rt);
    assert_eq!(listed_files(&rt.state).len(), 60);
    let open = rt.state.history.open_oid().unwrap().to_string();
    rt.update(move |s, _| s.open_commit(next, None));
    settle(&mut rt);
    rt.update(move |s, _| s.open_commit(open, None));
    settle(&mut rt);
    assert_eq!(listed_files(&rt.state).len(), 15, "anew for each commit");
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    for _ in 0..15 {
        text_key(&mut rt, "]");
        settle(&mut rt);
    }
    assert_eq!(rt.state.commit_file_shown(), Some("src/part_15.rs"));
    assert_eq!(listed_files(&rt.state).len(), 60);
    // By key from the row that stands for them, and folded away again from any file.
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    text_key(&mut rt, "h");
    text_key(&mut rt, "h");
    text_key(&mut rt, "j");
    assert_eq!(on_commit(&rt.state).as_deref(), Some("Own 1"));
}

#[test]
fn the_message_stands_beside_the_diff_and_leads_to_the_parent() {
    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    assert!(rt.find(COMMIT_PANE_KEY).is_none());
    for by_key in [true, false] {
        for shown in [true, false] {
            match by_key {
                true => text_key(&mut rt, "i"),
                false => click(&mut rt, COMMIT_MESSAGE_KEY),
            }
            settle(&mut rt);
            assert_eq!(rt.find(COMMIT_PANE_KEY).is_some(), shown);
        }
    }
    text_key(&mut rt, "i");
    settle(&mut rt);
    let drawn = drawn_text(&rt);
    for said in ["What it is for.", "Reviewed-by"] {
        assert!(drawn.contains(said), "{said} is missing:\n{drawn}");
    }
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    text_key(&mut rt, "j");
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(open_commit(&rt.state), "Own 1", "the parent");
    assert_eq!(on_commit(&rt.state).as_deref(), Some("Own 1"));
    assert_eq!(rt.state.commit_file_shown(), Some("src/session.rs"));
}

#[test]
fn the_switch_and_the_way_back_stand_still() {
    let fx = long_file_fixture();
    for width in [1320.0, 760.0] {
        let mut rt = window_of(&fx, width);
        let sides = crate::code_sides::CODE_SIDES.map(|side| side.key());
        let buttons = [SidePanel::Navigator, SidePanel::Outline].map(|panel| panel.toggle_key());
        let switch = |rt: &Runtime<AppState>| {
            let head = buttons.iter().chain(&sides);
            head.map(|key| element_rect(rt, key)).collect::<Vec<_>>()
        };
        let at = switch(&rt);
        for side in ["2", "4", "3"] {
            text_key(&mut rt, side);
            settle(&mut rt);
            if rt.state.list_shown() {
                assert_eq!(switch(&rt), at, "{side} at {width}");
            }
        }
        // Something above the pane, and the list hidden: the top of the switch stays.
        text_key(&mut rt, "2");
        rt.update(|s, _| s.toggle_file_list());
        settle(&mut rt);
        for side in ["2", "3", "4"] {
            text_key(&mut rt, side);
            settle(&mut rt);
            assert!(!rt.state.list_shown());
            let places = |rt: &Runtime<AppState>| {
                let head = [buttons[0], buttons[1], crate::code_sides::SIDE_SWITCH_KEY];
                head.map(|key| element_rect(rt, key)).map(|r| (r[0], r[1]))
            };
            let without_list = places(&rt);
            rt.update(|s, _| s.toggle_file_list());
            settle(&mut rt);
            assert_eq!(places(&rt), without_list, "{side} at {width}");
            rt.update(|s, _| s.toggle_file_list());
            settle(&mut rt);
        }

        // The button is on the first line of the head, whole.
        text_key(&mut rt, "3");
        settle(&mut rt);
        for message in [false, true] {
            if message {
                text_key(&mut rt, "i");
                settle(&mut rt);
            }
            let head = element_rect(&rt, COMMIT_HEAD_KEY);
            let back = element_rect(&rt, BACK_TO_REVIEW_KEY);
            assert!(back[1] - head[1] < 12.0, "{back:?} in {head:?}");
            assert!(
                back[0] + back[2] <= head[0] + head[2],
                "{back:?} in {head:?}"
            );
        }
    }
}

/// The head of the list has room for the buttons that hide the list and the Outline, and cuts no
/// name of the switch, however many files and commits there are and however narrow the
/// list was made.
#[test]
fn the_switch_is_whole_beside_two_buttons_at_every_width_of_the_list() {
    let fx = long_file_fixture();
    let mut rt = window_of(&fx, 1320.0);
    let keys = crate::code_sides::CODE_SIDES.map(|side| side.key());
    let mut in_one_line = Vec::new();
    for (files, commits) in [(3, 2), (42, 17), (4321, 512)] {
        for list in [crate::MIN_NAV_WIDTH, 230.0, crate::DEFAULT_NAV_WIDTH, 420.0] {
            rt.update(|s, _| {
                s.nav_width = list;
                s.summary.total_files = files;
                let of = &mut s.workspace.as_mut().unwrap().context.commits;
                let one = of[0].clone();
                of.resize(commits, one);
            });
            settle(&mut rt);
            let case = format!("{files} files, {commits} commits, {list} wide");
            let switch = element_rect(&rt, crate::code_sides::SIDE_SWITCH_KEY);
            for button in [SidePanel::Navigator, SidePanel::Outline] {
                let [x, _, w, _] = element_rect(&rt, button.toggle_key());
                assert!(w > 20.0 && x + w <= switch[0], "{case}: {button:?}");
            }
            let sides = keys.map(|key| element_rect(&rt, key));
            for [x, _, w, _] in sides {
                assert!(
                    x + w <= switch[0] + switch[2] + 0.5,
                    "{case}: {sides:?} in {switch:?}"
                );
            }
            // What is written in it: whole in its side, and in one line only while both buttons
            // fit beside it as well.
            let elements = rt.elements();
            let mut written = 0.0;
            for (key, side) in keys.iter().zip(sides) {
                let path = &elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap()
                    .path;
                let texts = elements
                    .iter()
                    .filter(|e| e.path.starts_with(path) && e.text.is_some());
                for text in texts {
                    let [x, _, w, _] = text.rect;
                    assert!(
                        x >= side[0] && x + w <= side[0] + side[2] + 0.5,
                        "{case}: {text:?}"
                    );
                    written += w + 4.0;
                }
            }
            let one_line = sides.iter().all(|side| (side[1] - sides[0][1]).abs() < 1.0);
            if one_line {
                assert!(written + 10.0 + 64.0 + 16.0 <= list, "{case}: {written}");
            }
            in_one_line.push((list, one_line));
        }
    }
    assert!(
        in_one_line
            .iter()
            .all(|(list, one)| *one == (*list >= 260.0)),
        "{in_one_line:?}"
    );
}

#[test]
fn a_diff_is_drawn_the_same_way_on_both_sides() {
    let fx = long_file_fixture();
    let mut rt = window(&fx);
    let layout = rt.state.shown_layout();
    assert_eq!(layout, DiffLayoutMode::SideBySide);
    click(&mut rt, "btn-layout-unified");
    click(&mut rt, "btn-ws");
    settle(&mut rt);
    assert_ne!(rt.state.shown_layout(), layout);
    assert!(rt.state.diff_opts.ignore_whitespace);
    assert_eq!(rt.state.commit_file_shown(), Some("src/long.rs"));
    text_key(&mut rt, "2");
    settle(&mut rt);
    assert_ne!(rt.state.shown_layout(), layout);
    assert!(rt.state.diff_opts.ignore_whitespace);
}

#[test]
fn in_a_narrow_window_the_message_takes_the_place_of_the_list() {
    let fx = history_fixture(3, 2);
    let mut rt = window_of(&fx, 760.0);
    assert!(rt.state.list_shown());
    text_key(&mut rt, "i");
    settle(&mut rt);
    assert!(rt.find(COMMIT_PANE_KEY).is_some());
    assert!(!rt.state.list_shown());
    // The list comes back in its place, and gives it back.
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
fn the_whole_file_of_a_commit_is_one_key_away_and_the_way_back_leads_into_it() {
    let fx = long_file_fixture();
    let mut rt = window(&fx);
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    for _ in 0..4 {
        text_key(&mut rt, "j");
    }
    let left = place(&mut rt);
    let rev = rt.state.history.open_oid().unwrap().to_string();
    text_key(&mut rt, "o");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    assert_eq!(rt.state.version_shown(), Some(rev.as_str()));
    assert_eq!(rt.state.shown_path(), Some("src/long.rs"));
    press(&mut rt, Key::Text("o".into()), ctrl());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
    let back = place(&mut rt);
    assert_eq!(
        (&back.path, back.side, back.line),
        (&left.path, left.side, left.line)
    );
    assert_eq!(open_commit(&rt.state), "Change the long file");

    // A file that it removes has no text to read.
    rt.update(|s, _| s.show_commit_file("src/session.rs"));
    settle(&mut rt);
    text_key(&mut rt, "o");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
    let said = rt.state.status_message.clone().unwrap();
    assert_eq!(said, "src/session.rs was deleted by this commit.");
}

#[test]
fn a_commit_that_comes_late_moves_nobody() {
    let fx = long_file_fixture();
    let mut rt = window(&fx);
    text_key(&mut rt, "2");
    settle(&mut rt);
    let left = place(&mut rt);
    to_commits(&mut rt);
    let first = rt.state.history.listed(true, 1).unwrap().oid.clone();
    rt.update(|s, _| s.hold_answers());
    // Asked for, and the reader goes back before it is there.
    rt.update(move |s, _| s.open_commit(first, None));
    press(&mut rt, Key::Escape, plain());
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    while answer(&mut rt) {
        assert_eq!(rt.state.tab(), WindowTab::Changes);
        assert!(rt.state.focused_rev.is_none(), "the pane is the review's");
    }
    assert_eq!(place(&mut rt), left);
    // It is there when the side shows again.
    to_commits(&mut rt);
    assert_eq!(open_commit(&rt.state), "Add the long file");
    assert_eq!(rt.state.commit_file_shown(), Some("src/long.rs"));

    // The last one that was asked for is the one that shows.
    let oids: Vec<_> = (0..3)
        .map(|at| rt.state.history.listed(true, at).unwrap().oid.clone())
        .collect();
    rt.update(|s, _| s.hold_answers());
    for oid in [&oids[0], &oids[2], &oids[1], &oids[2]] {
        let oid = oid.clone();
        rt.update(move |s, _| s.press_commit(&oid));
    }
    deliver(&mut rt);
    assert_eq!(open_commit(&rt.state), "Own 1");
    assert_eq!(rt.state.commit_file_shown(), Some("src/session.rs"));
    assert_eq!(rt.state.focused_rev.as_deref(), rt.state.history.open_oid());
}

#[test]
fn new_commits_come_in_with_a_reload_and_the_reader_stays_where_they_are() {
    let fx = long_file_fixture();
    let mut rt = window(&fx);
    go_to_commit(&mut rt, "Own 1");
    let before = place(&mut rt);
    commit_in(&fx, &["commit", "-q", "--allow-empty", "-m", "Newest"]);
    text_key(&mut rt, "r");
    settle(&mut rt);
    let (subjects, own) = listed(&rt.state);
    assert_eq!((subjects[0].as_str(), own), ("Newest", 4));
    assert_eq!(on_commit(&rt.state).as_deref(), Some("Own 1"));
    assert_eq!(open_commit(&rt.state), "Change the long file");
    assert_eq!(rt.state.tab(), WindowTab::History);
    assert_eq!(place(&mut rt), before);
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

    let mut rt = window(&fx);
    rt.update(|s, _| s.toggle_before());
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
            rt.update(|s, tx| {
                s.toggle_before();
                s.focus_pane(FocusPane::Files, tx);
            });
            settle(&mut rt);
            commit_in(&fx, &["commit", "-q", "--allow-empty", "-m", "Newest"]);
            rt.update(|s, _| s.hold_answers());
            if !page_first {
                text_key(&mut rt, "r");
            }
            rt.update(|s, _| {
                let end = s.history.list().len();
                s.commits_in_view(0..end);
            });
            assert!(rt.state.history.is_loading(), "{when}");
            if page_first {
                text_key(&mut rt, "r");
            }
            // The reader goes on meanwhile, and stays on the commit they reach.
            text_key(&mut rt, "j");
            let on = rt.state.history.cursor.clone();
            deliver(&mut rt);
            assert_eq!(listed(&rt.state).0[0], "Newest", "{when}");
            assert_eq!(rt.state.history.cursor, on, "{when}");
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
        let end = s.history.list().len();
        s.commits_in_view(0..end);
        s.history.filter = rune::TextEdit::new("Own");
        s.apply_commit_filter();
        s.toggle_merges();
    });
    assert!(rt.state.history.is_loading());
    while answer(&mut rt) {
        let (subjects, _) = listed(&rt.state);
        assert!(
            subjects.iter().all(|subject| subject.starts_with("Own")),
            "{} commits that were not asked for",
            subjects.len()
        );
    }
    settle(&mut rt);
    assert_eq!(listed(&rt.state).0, ["Own 2", "Own 1"]);
}

#[test]
fn the_commits_the_cursor_only_passes_are_not_read() {
    let fx = history_fixture(20, 2);
    let mut rt = window(&fx);
    rt.update(|s, tx| {
        s.toggle_before();
        s.focus_pane(FocusPane::Files, tx);
    });
    settle(&mut rt);
    rt.update(|s, _| s.hold_answers());
    let asked = rt.state.history.inspector_seq;
    for _ in 0..12 {
        text_key(&mut rt, "j");
        assert!(rt.state.outstanding_requests() <= 1);
    }
    deliver(&mut rt);
    assert_eq!(rt.state.history.inspector_seq, asked);
    assert_eq!(on_commit(&rt.state).as_deref(), Some("Base 12"));
    assert_eq!(open_commit(&rt.state), "Own 2");
}

#[test]
fn a_row_says_the_day_and_the_time_of_its_commit() {
    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    // Four minutes after the first commit, when a time could be said as minutes ago.
    let newest = 1_700_000_000 + 5 * 60;
    let now = chrono::DateTime::from_timestamp(newest + 30, 0).unwrap();
    rt.update(move |s, _| {
        s.clock = glintdiff_core::comment_time::Clock::fixed(now);
        s.toggle_before();
    });
    settle(&mut rt);
    let drawn = drawn_text(&rt);
    for time in ["Nov 14, 22:16", "Nov 14, 22:17", "Nov 14, 22:18"] {
        assert!(drawn.contains(time), "{time} is missing:\n{drawn}");
    }
}

#[test]
fn a_commit_past_the_cut_of_the_review_is_not_called_foreign() {
    let fx = history_fixture(3, 205);
    let mut rt = window_of(&fx, 1320.0);
    assert!(rt.state.workspace.as_ref().unwrap().context.commits_cut);
    let head_of = |rt: &mut Runtime<AppState>, name: &str| {
        let oid = super::files_at_commit::rev(&fx, name);
        rt.update(move |s, _| s.show_commit(oid, None));
        settle(rt);
        assert_eq!(
            rt.state.history.open_oid(),
            Some(super::files_at_commit::rev(&fx, name).as_str())
        );
        let drawn = drawn_text(rt);
        let said = drawn.lines().find(|line| line.contains("One commit"));
        said.expect("the head over the diff").to_string()
    };
    let (own_2, login) = ("feat/session~203", "fix/login");
    let of_review = "One commit of this review";
    assert!(head_of(&mut rt, "feat/session").contains(of_review));
    // Whether these are among the commits that were not read is not known.
    for name in [own_2, login] {
        let head = head_of(&mut rt, name);
        assert!(!head.contains("this review"), "{name}: {head}");
    }
    while rt.state.history.log_of(true).can_load_more() {
        rt.update(|s, _| s.load_more_commits(true));
        settle(&mut rt);
    }
    let head = head_of(&mut rt, own_2);
    assert!(head.contains(of_review), "{head}");
    // One that is in neither can still be one that was not read.
    assert!(!head_of(&mut rt, login).contains("this review"));
}

/// A file of a commit says how it changed as the same file does in Changed.
#[test]
fn a_submodule_among_the_files_of_a_commit_shows_its_commits_and_no_counts() {
    let fx = create_submodule_fixture();
    let mut rt = window(&fx);
    let head = super::files_at_commit::rev(&fx, "HEAD");
    rt.update(move |s, _| s.show_commit(head, None));
    settle(&mut rt);
    let drawn = drawn_text(&rt);
    let said: Vec<&str> = drawn.lines().collect();
    // A row is its badge, its name, its folder and what changed.
    let of = |name: &str| {
        let at = said.windows(2).position(|two| two == ["S", name]);
        said[at.expect(name) + 3]
    };
    let (old, new) = (&POINTER_1[..7], &POINTER_2[..7]);
    assert_eq!(of("dep"), format!("{old}..{new}"));
    assert_eq!(of("new"), format!("+{new}"));
    assert_eq!(of("gone"), format!("-{old}"));
}

// ----- The order of the files ---------------------------------------------------------------

/// A review whose newest commit changes files of several groups and folders.
fn folders_fixture() -> Fixture {
    let fx = history_fixture(2, 1);
    for (path, lines) in [
        ("crates/app/src/main.rs", 3),
        ("crates/app/src/view/list.rs", 9),
        ("crates/app/src/view/row.rs", 1),
        ("crates/app/tests/list.rs", 5),
        ("docs/guide.md", 2),
        ("Cargo.lock", 7),
        ("build.rs", 4),
    ] {
        let path = fx.config.repo_path.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "a line\n".repeat(lines)).unwrap();
    }
    commit_in(&fx, &["add", "."]);
    commit_in(&fx, &["commit", "-q", "-m", "Many places"]);
    fx
}

/// The rows of the open commit, below it: a file by its path, a heading as it is drawn.
fn rows_of_commit(rt: &Runtime<AppState>) -> Vec<String> {
    let list = rt.state.history.list();
    let rows = (0..list.len()).filter_map(|at| match list.cursor_at(at) {
        ListCursor::File(path) => Some(path),
        ListCursor::Folder(path) => Some(format!("{path}/")),
        ListCursor::Group(group) => Some(format!("[{}]", group.label())),
        ListCursor::MoreFiles => Some("more".to_string()),
        _ => None,
    });
    rows.collect()
}

fn order_of_commit(rt: &mut Runtime<AppState>, order: crate::NavViewMode) {
    rt.update(move |s, _| s.set_list_order(order));
    settle(rt);
}

#[test]
fn the_files_of_a_commit_have_the_orders_of_the_changed_files() {
    use crate::NavViewMode::*;
    use crate::list_header::{ORDER_BUTTON_KEY, ORDER_MENU_KEY};
    let fx = folders_fixture();
    let mut rt = window(&fx);
    let by_path = [
        "Cargo.lock",
        "build.rs",
        "crates/app/src/main.rs",
        "crates/app/src/view/list.rs",
        "crates/app/src/view/row.rs",
        "crates/app/tests/list.rs",
        "docs/guide.md",
    ];
    assert_eq!(rows_of_commit(&rt), by_path);

    // The menu is the one of the changed files, without the order that goes by reviews.
    click(&mut rt, ORDER_BUTTON_KEY);
    settle(&mut rt);
    assert!(rt.find(ORDER_MENU_KEY).is_some());
    let offered: Vec<_> = (0..5)
        .filter_map(|at| {
            let key = format!("list-order-{at}");
            let row = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_ref() == Some(&key));
            row.and_then(|row| row.accessible_name)
        })
        .collect();
    let names = [TriageGroups, DirectoryTree, FlatChurn, FlatPath].map(|order| order.label());
    assert_eq!(offered, names);
    click(&mut rt, "list-order-1");
    settle(&mut rt);
    assert!(rt.find(ORDER_MENU_KEY).is_none());
    // Folders come first, and a folder with nothing else in it shares the line of the next.
    let folders = [
        "crates/app/",
        "crates/app/src/",
        "crates/app/src/view/",
        "crates/app/src/view/list.rs",
        "crates/app/src/view/row.rs",
        "crates/app/src/main.rs",
        "crates/app/tests/",
        "crates/app/tests/list.rs",
        "docs/",
        "docs/guide.md",
        "Cargo.lock",
        "build.rs",
    ];
    assert_eq!(rows_of_commit(&rt), folders);

    // `t` goes on from there, round to the first one, and says it.
    for (order, first) in [
        (FlatChurn, "crates/app/src/view/list.rs"),
        (FlatPath, "Cargo.lock"),
        (TriageGroups, "[Source]"),
    ] {
        text_key(&mut rt, "t");
        settle(&mut rt);
        assert_eq!(rt.state.list_order(), order);
        let said = format!("Order: {}", order.label());
        assert_eq!(rt.state.status_message.as_deref(), Some(said.as_str()));
        assert_eq!(rows_of_commit(&rt)[0], first);
    }
    // The file in the pane is a lock file: its group, closed at first, is open for it.
    assert_eq!(rt.state.commit_file_shown(), Some("Cargo.lock"));
    let groups = [
        "[Source]",
        "build.rs",
        "crates/app/src/main.rs",
        "crates/app/src/view/list.rs",
        "crates/app/src/view/row.rs",
        "[Tests]",
        "crates/app/tests/list.rs",
        "[Docs]",
        "docs/guide.md",
        "[Generated / Lockfiles / Binary]",
        "Cargo.lock",
    ];
    assert_eq!(rows_of_commit(&rt), groups);
    // The palette offers the same orders.
    let offered = rt.state.filtered_palette_entries();
    let offered = offered.iter().filter_map(|entry| match entry.action {
        crate::PaletteAction::SetListOrder(order) => Some(order),
        _ => None,
    });
    assert_eq!(offered.collect::<Vec<_>>(), crate::NavViewMode::OF_COMMIT);
}

#[test]
fn the_order_is_one_for_all_commits_and_apart_from_the_one_of_the_changes() {
    use crate::NavViewMode::*;
    let fx = folders_fixture();
    let mut rt = window(&fx);
    order_of_commit(&mut rt, FlatChurn);
    assert_eq!(rt.state.nav_mode, TriageGroups, "the changes keep theirs");
    let next = rt.state.history.listed(true, 1).unwrap().oid.clone();
    rt.update(move |s, _| s.open_commit(next, None));
    settle(&mut rt);
    assert_eq!(rt.state.list_order(), FlatChurn);
    text_key(&mut rt, "2");
    settle(&mut rt);
    assert_eq!(rt.state.list_order(), TriageGroups);
    text_key(&mut rt, "t");
    settle(&mut rt);
    to_commits(&mut rt);
    assert_eq!(rt.state.list_order(), FlatChurn, "and the commits theirs");
    // Another part of the same repository keeps it.
    rt.update(|s, _| s.forget_history());
    assert_eq!(rt.state.history.order, FlatChurn);
}

#[test]
fn folders_and_groups_of_a_commit_fold_with_the_keys_and_the_pointer() {
    use crate::NavViewMode::*;
    let fx = folders_fixture();
    let mut rt = window(&fx);
    order_of_commit(&mut rt, DirectoryTree);
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    let list = ListCursor::File("crates/app/src/view/list.rs".into());
    rt.update(|s, _| s.show_commit_file("crates/app/src/view/list.rs"));
    let at = list.clone();
    rt.update(move |s, _| s.history.set_cursor(at));
    settle(&mut rt);
    let folder = |path: &str| ListCursor::Folder(path.to_string());
    // From a file to its folder, which closes, then to the one that is in, and up to the commit.
    text_key(&mut rt, "h");
    assert_eq!(rt.state.history.cursor, folder("crates/app/src/view"));
    text_key(&mut rt, "h");
    assert!(!rows_of_commit(&rt).contains(&"crates/app/src/view/list.rs".to_string()));
    assert_eq!(rt.state.history.cursor, folder("crates/app/src/view"));
    assert_eq!(
        rt.state.commit_file_shown(),
        Some("crates/app/src/view/list.rs"),
        "the pane keeps its file"
    );
    text_key(&mut rt, "h");
    assert_eq!(rt.state.history.cursor, folder("crates/app/src"));
    // Enter closes and opens; `l` goes in, and into an open one.
    press(&mut rt, Key::Enter, plain());
    let closed = rows_of_commit(&rt);
    assert!(!closed.contains(&"crates/app/src/view/".to_string()));
    text_key(&mut rt, "l");
    text_key(&mut rt, "l");
    assert_eq!(rt.state.history.cursor, folder("crates/app/src/view"));
    // The pointer does the same.
    click(&mut rt, "commit-folder-crates/app/src/view");
    settle(&mut rt);
    assert!(rows_of_commit(&rt).contains(&"crates/app/src/view/list.rs".to_string()));

    // `]` goes through the files in the order that is listed, into a closed folder too.
    click(&mut rt, "commit-folder-crates/app/tests");
    settle(&mut rt);
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    for file in [
        "crates/app/src/view/row.rs",
        "crates/app/src/main.rs",
        "crates/app/tests/list.rs",
        "docs/guide.md",
    ] {
        text_key(&mut rt, "]");
        settle(&mut rt);
        assert_eq!(rt.state.commit_file_shown(), Some(file));
        assert_eq!(rt.state.history.cursor, ListCursor::File(file.to_string()));
        assert!(rows_of_commit(&rt).contains(&file.to_string()), "{file}");
    }

    // A group too, and its files belong to it.
    order_of_commit(&mut rt, TriageGroups);
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    let docs = glintdiff_core::classify::TriageBucket::Docs;
    text_key(&mut rt, "h");
    assert_eq!(rt.state.history.cursor, ListCursor::Group(docs));
    text_key(&mut rt, "h");
    assert!(!rows_of_commit(&rt).contains(&"docs/guide.md".to_string()));
    // Another order has no such row: the cursor goes to the file in the pane.
    text_key(&mut rt, "t");
    settle(&mut rt);
    let guide = ListCursor::File("docs/guide.md".to_string());
    assert_eq!(rt.state.history.cursor, guide);
    // `h` from a file that is in no folder leads to the commit.
    order_of_commit(&mut rt, FlatPath);
    text_key(&mut rt, "h");
    assert_eq!(on_commit(&rt.state).as_deref(), Some("Many places"));
}

#[test]
fn a_commit_opens_on_the_first_file_of_the_order_and_a_side_comes_back_as_it_was() {
    use crate::NavViewMode::*;
    let fx = folders_fixture();
    let mut rt = window(&fx);
    order_of_commit(&mut rt, FlatChurn);
    let [many, next] = [0, 1].map(|at| rt.state.history.listed(true, at).unwrap().oid.clone());
    rt.update(move |s, _| s.open_commit(next, None));
    settle(&mut rt);
    let again = many.clone();
    rt.update(move |s, _| s.open_commit(again, None));
    settle(&mut rt);
    assert_eq!(
        rt.state.commit_file_shown(),
        Some("crates/app/src/view/list.rs"),
        "the largest change"
    );
    order_of_commit(&mut rt, DirectoryTree);
    click(&mut rt, "commit-folder-docs");
    settle(&mut rt);
    let before = (rows_of_commit(&rt), place(&mut rt));
    text_key(&mut rt, "2");
    settle(&mut rt);
    to_commits(&mut rt);
    assert_eq!((rows_of_commit(&rt), place(&mut rt)), before);
    // The folders are closed for that commit alone.
    let next = rt.state.history.listed(true, 1).unwrap().oid.clone();
    rt.update(move |s, _| s.open_commit(next, None));
    settle(&mut rt);
    rt.update(move |s, _| s.open_commit(many, None));
    settle(&mut rt);
    assert!(rows_of_commit(&rt).contains(&"docs/guide.md".to_string()));
}

/// The largest commit that is listed whole: the rows in view are built and no others, and the
/// next commit stays near until the reader asks for the rest.
#[test]
fn a_commit_of_two_thousand_files_builds_the_rows_in_view() {
    use crate::NavViewMode::*;
    let fx = history_fixture(2, 1);
    for at in 0..2_000 {
        let folder = fx.config.repo_path.join(format!("src/part_{:02}", at / 40));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(format!("file_{at:04}.rs")), "fn a() {}\n").unwrap();
    }
    commit_in(&fx, &["add", "."]);
    commit_in(&fx, &["commit", "-q", "-m", "Two thousand"]);
    let mut rt = window(&fx);
    for order in crate::NavViewMode::OF_COMMIT {
        rt.update(|s, _| s.history.every_file = false);
        order_of_commit(&mut rt, order);
        let rows = rows_of_commit(&rt);
        assert_eq!(rows.last().map(String::as_str), Some("more"), "{order:?}");
        assert!(rows.len() <= 16, "{order:?}: {}", rows.len());
        let list = rt.state.history.list();
        let left = (0..list.len()).find_map(|at| match list.get(at) {
            Some(CommitRow::MoreFiles(left)) => Some(left),
            _ => None,
        });
        let files = listed_files(&rt.state).len();
        assert_eq!(left, Some(2_000 - files), "{order:?}");
        rt.update(|s, _| s.list_every_file());
        settle(&mut rt);
        assert_eq!(listed_files(&rt.state).len(), 2_000, "{order:?}");
        let built = built_keys(&rt, "commit-file-").len();
        assert!(
            (1..80).contains(&built),
            "{order:?}: {built} rows are built"
        );
    }
    // The last file, from the first, brings its row into view.
    order_of_commit(&mut rt, DirectoryTree);
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    let last = "src/part_49/file_1999.rs";
    rt.update(move |s, _| {
        s.history.set_cursor(ListCursor::File(last.into()));
        s.show_commit_file(last);
    });
    settle(&mut rt);
    order_of_commit(&mut rt, FlatPath);
    settle(&mut rt);
    let row = element_rect(&rt, &format!("commit-file-{last}"));
    let list = element_rect(&rt, NAV_SCROLL_KEY);
    assert!(row[1] >= list[1] && row[1] + row[3] <= list[1] + list[3] + 0.5);
}
