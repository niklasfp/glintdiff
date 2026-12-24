//! The branches, tags, worktrees and fetched pull requests of the switcher: how they are found,
//! what a row says and what can be done with one, by key, by its button and by its menu.

use super::commits::history_fixture;
use super::*;
use crate::frame_ui::WindowTab;
use crate::switcher_ui::{SWITCHER_KEY, SwitcherRow};
use glintdiff_core::pull_request::PullRequestKey;

const IDLE: &str = "refs/heads/feat/idle";
const LINKED: &str = "refs/heads/fix/login";
const TAG: &str = "refs/tags/v1.0.0";

/// `feat/session` checked out, `fix/login` in a linked worktree, `feat/idle` and `main` in
/// neither, a tag and a fetched pull request.
fn fixture() -> Fixture {
    let fx = history_fixture(3, 2);
    let out = Command::new("git")
        .args(["branch", "-q", "feat/idle", "fix/login"])
        .current_dir(&fx.config.repo_path)
        .output()
        .expect("git");
    assert!(out.status.success());
    fx
}

fn request() -> SwitcherRow {
    SwitcherRow::Fetched("refs/glintdiff/pr/origin/7/head".into())
}

fn branch(name: &str) -> SwitcherRow {
    SwitcherRow::Branch(name.into())
}

fn tag() -> SwitcherRow {
    SwitcherRow::Tag(TAG.into())
}

fn linked() -> SwitcherRow {
    SwitcherRow::Worktree("linked:linked".into())
}

fn window(fx: &Fixture) -> Runtime<AppState> {
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    rt
}

fn open(rt: &mut Runtime<AppState>) {
    press(rt, Key::Text("l".into()), command());
    settle(rt);
    assert!(rt.state.open_pr.open);
}

/// Opens the switcher and goes down to `row` with the arrow key.
fn go_to(rt: &mut Runtime<AppState>, row: &SwitcherRow) {
    open(rt);
    for _ in 0..rt.state.switcher_rows().len() {
        if rt.state.switcher_choice().as_ref() == Some(row) {
            break;
        }
        press(rt, Key::Down, plain());
    }
    settle(rt);
    assert_eq!(rt.state.switcher_choice().as_ref(), Some(row));
}

fn compared(s: &AppState) -> Option<&str> {
    match &s.config.target {
        DiffTarget::Range { head, base, .. } if head != base => Some(head),
        _ => None,
    }
}

/// The groups of the list, each with the elements of its rows.
fn groups(s: &AppState) -> Vec<(&'static str, Vec<SwitcherRow>)> {
    let mut groups: Vec<(&'static str, Vec<SwitcherRow>)> = Vec::new();
    for row in s.switcher_rows().iter() {
        match row {
            SwitcherRow::Heading(title) => groups.push((title, Vec::new())),
            row => groups.last_mut().unwrap().1.push(row.clone()),
        }
    }
    groups
}

/// The switcher over the sample of a repository that has everything, with nothing on its way.
fn over_the_sample(rt: &mut Runtime<AppState>) {
    rt.update(|s, _| {
        switcher_over(s, glintdiff_core::refs::sample_worktrees());
        let version = s.branches.version + 1;
        s.branches = crate::branches_ui::sample_ui();
        s.branches.version = version;
    });
    settle(rt);
}

#[test]
fn everything_of_the_repository_is_under_one_filter() {
    let fx = fixture();
    let mut rt = window(&fx);
    open(&mut rt);
    let of = groups(&rt.state);
    assert_eq!(of[0].0, "OPEN");
    assert_eq!(
        of[1..],
        [
            (
                "WORKTREES",
                vec![SwitcherRow::Worktree("main".into()), linked()]
            ),
            ("PULL REQUESTS FETCHED HERE", vec![request()]),
            // The branches of the two worktrees are the worktrees' rows.
            ("BRANCHES", vec![branch(IDLE), branch("refs/heads/main")]),
            ("TAGS", vec![tag()]),
        ]
    );

    for (typed, left) in [
        // The branch of a worktree, the subject of a commit and a pull request's title.
        ("login", vec![linked(), request(), branch(IDLE)]),
        ("#7", vec![request()]),
        ("V1.0", vec![tag()]),
        ("idle", vec![branch(IDLE)]),
    ] {
        rt.update(|s, _| s.open_pr.input = rune::TextEdit::default());
        type_keys(&mut rt, typed);
        settle(&mut rt);
        let rows = rt.state.switcher_rows();
        let rows: Vec<_> = (rows.iter())
            .filter(|row| row.opens() && !matches!(row, SwitcherRow::Typed(_)))
            .cloned()
            .collect();
        assert_eq!(rows, left, "{typed}");
    }

    // A press after the list changed is for the row it is on.
    click(&mut rt, &branch(IDLE).key());
    settle(&mut rt);
    assert_eq!(compared(&rt.state), Some(IDLE));
}

#[test]
fn a_row_says_what_is_known_of_it() {
    let fx = create_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    over_the_sample(&mut rt);
    let mut said = String::new();
    for typed in ["", "proj-1234", "feat/repo-view", "v1.0.0", "renew"] {
        rt.update(|s, _| s.open_pr.input = rune::TextEdit::new(typed));
        settle(&mut rt);
        said.push_str(&drawn_text(&rt));
    }
    for words in [
        // A branch: how far it is, how old, that nobody touched it for long.
        "↑3 ↓1",
        "today",
        "↓12",
        "4mo ago · stale · 3 files marked reviewed",
        // A tag: what it points at, what it says and who set it.
        "6mo ago · → 01234567 · Release 1.0.0 · Mara Vogel",
        // A pull request that is here.
        "Renew sessions before they expire",
        "#142 · into main · 1d ago",
        // The worktrees: in use, held, gone.
        "current",
        "locked",
        "missing",
        "prunable",
    ] {
        assert!(said.contains(words), "{words:?} in\n{said}");
    }

    // What the arrows mean is said in words, and so is what a press does.
    let name = |rt: &mut Runtime<AppState>, typed: &str, row: SwitcherRow| {
        rt.update(|s, _| s.open_pr.input = rune::TextEdit::new(typed));
        settle(rt);
        accessible(rt, &row.key()).1
    };
    let row = name(
        &mut rt,
        "feat/repo-view",
        branch("refs/heads/feat/repo-view"),
    );
    assert!(
        row.starts_with("Compare feat/repo-view with the base, today"),
        "{row}"
    );
    assert!(
        row.ends_with("3 ahead · 1 behind, compared with main"),
        "{row}"
    );
    let row = name(&mut rt, "v1.0.0", tag());
    assert!(row.starts_with("Browse the files of v1.0.0, "), "{row}");

    // A count that is on its way and one that cannot be made look different.
    for (unavailable, mark) in [(false, "…"), (true, "n/a")] {
        rt.update(|s, _| {
            s.open_pr.input = rune::TextEdit::new("PROJ-1234-fix");
            for row in &mut s.branches.refs.rows {
                (row.ahead, row.counts_unavailable) = (None, unavailable);
            }
            s.branches.counts_in_flight = !unavailable;
            s.branches.version += 1;
        });
        settle(&mut rt);
        let drawn = drawn_text(&rt);
        assert!(
            drawn.lines().any(|line| line.trim() == mark),
            "{mark} in\n{drawn}"
        );
    }
}

#[test]
fn every_kind_of_row_is_opened_compared_and_read_by_key() {
    let fx = fixture();
    let pull = PullRequestKey::new("origin", 7).unwrap();

    // `Enter`: a piece of work of its own, with nothing checked out.
    for (row, head) in [
        (request(), pull.head_ref()),
        (branch(IDLE), IDLE.to_string()),
    ] {
        let mut rt = window(&fx);
        go_to(&mut rt, &row);
        press(&mut rt, Key::Enter, plain());
        settle(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Changes, "{row:?}");
        assert_eq!(compared(&rt.state), Some(head.as_str()));
        assert_eq!(rt.state.open_items.items().len(), 2);
        assert_eq!(rt.state.entries.len(), 1, "what it changes is listed");
    }

    // `⌘Enter` compares a worktree and a tag with the base of this review.
    for (row, head) in [(linked(), "fix/login"), (tag(), TAG)] {
        let mut rt = window(&fx);
        go_to(&mut rt, &row);
        press(&mut rt, Key::Enter, command());
        settle(&mut rt);
        assert_eq!(compared(&rt.state), Some(head), "{row:?}");
    }

    // The files are read with `Enter` on a tag, with `⌘Enter` on a branch and a pull request,
    // and with `⌘B` on a worktree, whose two first keys do something else.
    for (row, key, mods) in [
        (tag(), Key::Enter, plain()),
        (branch(IDLE), Key::Enter, command()),
        (request(), Key::Enter, command()),
        (linked(), Key::Text("b".into()), command()),
    ] {
        let mut rt = window(&fx);
        go_to(&mut rt, &row);
        press(&mut rt, key, mods);
        settle(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Code, "{row:?}");
        assert!(rt.state.is_read_only_browse(), "{row:?}");
        let has_login = rt.state.repo_files.contains(&"src/login.rs".to_string());
        assert_eq!(has_login, row != tag(), "{row:?}");
    }
}

#[test]
fn a_rows_button_and_its_menu_do_what_its_keys_do() {
    let fx = fixture();
    let files = format!("switcher-files-{}", branch(IDLE).key());
    let compare = format!("switcher-compare-{}", tag().key());
    let mut rt = window(&fx);
    open(&mut rt);
    assert_eq!(accessible(&rt, &files).1, "Browse the files of feat/idle");
    click(&mut rt, &files);
    settle(&mut rt);
    assert!(rt.state.is_read_only_browse());
    let mut rt = window(&fx);
    open(&mut rt);
    click(&mut rt, &compare);
    settle(&mut rt);
    assert_eq!(compared(&rt.state), Some(TAG));

    let clipboard = rune::clipboard::memory();
    for (row, items) in [
        (branch(IDLE), "compare, files, copy-name"),
        (tag(), "files, compare, copy-name"),
        (request(), "open, files"),
        (linked(), "open, compare, copy-path, editor, files"),
    ] {
        for item in items.split(", ") {
            if item == "editor" {
                continue;
            }
            let mut rt = window(&fx);
            rt.use_clipboard(&clipboard);
            open(&mut rt);
            let [x, y] = rect_center(element_rect(&rt, &row.key()));
            secondary_click_at(&mut rt, (x, y));
            let menu = rt.popup_menu().expect("the row's menu");
            for id in [
                "open",
                "compare",
                "files",
                "copy-path",
                "copy-name",
                "editor",
            ] {
                let offered = items.split(", ").any(|item| item == id);
                assert_eq!(menu.find(id).is_some(), offered, "{id} of {row:?}");
            }
            rt.resolve_popup(Some(item)).unwrap();
            settle(&mut rt);
            let copied = clipboard.text().map(|text| text.to_string());
            match item {
                "compare" => assert!(compared(&rt.state).is_some(), "{row:?}"),
                "files" => assert!(rt.state.is_read_only_browse(), "{row:?}"),
                "open" => assert_eq!(rt.state.open_items.items().len(), 2, "{row:?}"),
                "copy-path" => {
                    let copied = copied.expect("the path is copied");
                    assert!(
                        std::path::Path::new(&copied).ends_with("linked"),
                        "{copied}"
                    );
                }
                _ => assert_eq!(
                    copied,
                    rt.state
                        .branches
                        .refs
                        .find(match &row {
                            SwitcherRow::Branch(name) | SwitcherRow::Tag(name) => name,
                            other => panic!("{other:?}"),
                        })
                        .map(|entry| entry.short_name.clone())
                ),
            }
        }
    }
}

#[test]
fn the_keys_of_a_row_leave_the_other_chords_alone() {
    let fx = fixture();
    let clipboard = rune::clipboard::memory();
    let mut rt = window(&fx);
    rt.use_clipboard(&clipboard);
    go_to(&mut rt, &branch(IDLE));
    let before = rt.state.config.target.clone();
    // `⌘C` with nothing selected copies nothing here, and neither it nor `⌘F` compares.
    for letter in ["c", "f", "e"] {
        press(&mut rt, Key::Text(letter.into()), command());
        settle(&mut rt);
        assert_eq!(rt.state.config.target, before, "{letter}");
        assert!(rt.state.open_pr.open, "{letter}");
        assert_eq!(rt.state.switcher_choice(), Some(branch(IDLE)), "{letter}");
        assert_eq!(rt.state.open_pr.input.text, "", "{letter}");
    }
    assert_eq!(clipboard.text(), None);
    press(
        &mut rt,
        Key::Text("c".into()),
        Mods {
            shift: true,
            ..command()
        },
    );
    settle(&mut rt);
    let copied = clipboard.text().map(|text| text.to_string());
    assert_eq!(copied.as_deref(), Some("feat/idle"));
    // The footer says which keys the chosen row has.
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("Enter compare · "), "{drawn}");
    assert!(drawn.contains(" copy name"), "{drawn}");
}

#[test]
fn comparing_and_reading_ask_first_when_there_is_unsent_text() {
    let fx = fixture();
    for (row, mods, reads) in [
        (branch(IDLE), plain(), false),
        (branch(IDLE), command(), true),
        (request(), plain(), false),
        (tag(), plain(), true),
    ] {
        let mut rt = window(&fx);
        rt.update(|s, _| s.assistant_input = rune::TextEdit::new("Why?"));
        go_to(&mut rt, &row);
        press(&mut rt, Key::Enter, mods);
        settle(&mut rt);
        assert!(rt.state.switch_awaits_answer(), "{row:?}");
        assert!(rt.state.config.target.is_checked_out(), "{row:?}");
        assert!(rt.state.browse_ref().is_none(), "{row:?}");
        press(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        assert_eq!(rt.state.assistant_input.text, "Why?", "{row:?}");
        assert!(rt.state.config.target.is_checked_out(), "{row:?}");
        assert!(rt.state.browse_ref().is_none(), "{row:?}");

        go_to(&mut rt, &row);
        press(&mut rt, Key::Enter, mods);
        settle(&mut rt);
        rt.update(|s, _| s.confirm_switch());
        settle(&mut rt);
        assert!(rt.state.assistant_input.text.is_empty(), "{row:?}");
        assert_eq!(rt.state.is_read_only_browse(), reads, "{row:?}");
        assert_eq!(compared(&rt.state).is_some(), !reads, "{row:?}");
    }
}

#[test]
fn a_folder_that_is_not_there_is_not_opened_and_can_be_compared() {
    let fx = fixture();
    let folder = fx._dir.path().join("linked");
    let out = Command::new("git")
        .args(["worktree", "lock", folder.to_str().unwrap()])
        .current_dir(&fx.config.repo_path)
        .output()
        .expect("git");
    assert!(out.status.success());
    std::fs::rename(&folder, fx._dir.path().join("elsewhere")).unwrap();
    let mut rt = window(&fx);
    open(&mut rt);
    let row = SwitcherRow::Worktree(
        (rt.state.worktrees.iter())
            .find(|worktree| worktree.is_missing)
            .expect("the worktree is missing")
            .key(),
    );
    assert!(drawn_text(&rt).contains("locked · missing"));
    click(&mut rt, &row.key());
    settle(&mut rt);
    assert!(rt.find(SWITCHER_KEY).is_some());
    let error = text_of_key(&rt, "open-pr-error");
    assert!(
        error.contains("The folder of linked is not there"),
        "{error}"
    );
}

#[test]
fn only_the_rows_on_screen_are_counted() {
    let fx = fixture();
    let mut rt = window(&fx);
    over_the_sample(&mut rt);
    rt.update(|s, _| {
        s.background.set_wait(false);
        for row in &mut s.branches.refs.rows {
            (row.ahead, row.counts_unavailable) = (None, false);
        }
        for request in &mut s.branches.refs.pull_requests {
            (request.ahead, request.counts_unavailable) = (None, false);
        }
        let rows = s.switcher_rows();
        let of = |row: SwitcherRow| rows.iter().position(|at| *at == row).unwrap();
        let worktrees = rows
            .iter()
            .position(|row| matches!(row, SwitcherRow::Worktree(_)));
        let request = SwitcherRow::Fetched("refs/glintdiff/pr/origin/142/head".into());
        s.switcher.in_view = worktrees.unwrap()..of(request) + 1;
        s.request_branch_counts();
    });
    let asked = &rt.state.branches.pending_keys;
    // The branch of a worktree too, and a pull request.
    for key in ["refs/heads/main", "refs/glintdiff/pr/origin/142/head"] {
        assert!(asked.iter().any(|asked| asked == key), "{key} in {asked:?}");
    }
    // Nothing below them.
    for below in ["refs/heads/feat/repo-view", "refs/remotes/upstream/trunk"] {
        assert!(!asked.iter().any(|asked| asked == below), "{asked:?}");
    }
}

#[test]
fn counts_fill_the_rows_that_are_there() {
    let fx = fixture();
    let mut rt = window(&fx);
    rt.update(|s, _| s.hold_answers());
    press(&mut rt, Key::Text("l".into()), command());
    while !rt.state.branches.counts_in_flight {
        assert!(super::code::answer(&mut rt), "nothing is counted");
    }
    let rows = rt.state.switcher_rows();
    super::code::deliver(&mut rt);
    assert_eq!(rt.state.switcher_rows(), rows, "no row moves");
    let count = |key: &str| {
        let entry = rt.state.branches.refs.find(key).unwrap();
        entry.ahead.map(|count| count.label_compact())
    };
    for (key, label) in [(IDLE, "↑2"), (LINKED, "↑2"), ("refs/heads/main", "same")] {
        assert_eq!(count(key).as_deref(), Some(label), "{key}");
    }
    let drawn = drawn_text(&rt);
    assert_eq!(drawn.matches("↑2").count(), 4, "{drawn}");
    assert!(drawn.contains("same"), "{drawn}");
}

#[test]
fn a_listing_and_counts_that_were_overtaken_change_nothing() {
    use glintdiff_core::refs::{AheadBehind, RefList};

    let fx = fixture();
    let mut rt = window(&fx);
    open(&mut rt);
    let before = rt.state.branches.refs.clone();
    let base = rt.state.branches.base.clone();
    let rows = rt.state.switcher_rows();
    assert!(before.find(IDLE).is_some_and(|entry| entry.ahead.is_some()));
    rt.update(|s, _| {
        let late = AheadBehind {
            ahead: 99,
            ..Default::default()
        };
        let (list, counts) = (s.branches.seq - 1, s.branches.counts_seq - 1);
        s.apply_branches_loaded(list, RefList::default(), Some("It is late.".into()));
        s.apply_branch_counts(
            counts,
            Some("another".into()),
            vec![(IDLE.into(), late)],
            Some("They are late.".into()),
        );
    });
    settle(&mut rt);
    assert_eq!(rt.state.branches.refs, before);
    assert_eq!(rt.state.branches.base, base);
    assert_eq!(rt.state.switcher_rows(), rows);
    assert_eq!(rt.state.branches.error, None);
    assert_eq!(rt.state.branches.counts_error, None);
}

#[test]
fn what_could_not_be_read_is_said_in_the_list() {
    let fx = fixture();
    let mut rt = window(&fx);
    open(&mut rt);
    rt.update(|s, _| {
        s.branches.counts_error = Some("a commit is missing.".into());
        s.branches.refs.truncated = true;
        s.branches.version += 1;
    });
    settle(&mut rt);
    let notes = |s: &AppState| -> Vec<String> {
        let rows = s.switcher_rows();
        rows.iter()
            .filter_map(|row| match row {
                SwitcherRow::Note(note) => Some(note.clone()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        notes(&rt.state),
        [
            "How far they are ahead and behind could not be counted: a commit is missing.",
            "There are more branches and tags than are listed here.",
        ]
    );
    rt.update(|s, _| {
        let seq = s.branches.seq;
        let nothing = glintdiff_core::refs::RefList::default();
        s.apply_branches_loaded(seq, nothing, Some("The refs cannot be read.".into()));
    });
    settle(&mut rt);
    assert_eq!(notes(&rt.state), ["The refs cannot be read."]);
}

#[test]
fn the_footer_names_every_key_of_a_worktree() {
    let fx = fixture();
    let mut rt = window(&fx);
    go_to(&mut rt, &linked());
    let drawn = drawn_text(&rt);
    let footer = if cfg!(target_os = "macos") {
        "Enter open · ⌘Enter compare · ⌘B its files · ⇧⌘C copy path · ⌘E editor"
    } else {
        "Enter open · Ctrl+Enter compare · Ctrl+B its files · Ctrl+Shift+C copy path · Ctrl+E editor"
    };
    assert!(drawn.contains(footer), "{drawn}");
}

/// `count` more branches than the fixture has, all of the commit that is checked out.
fn with_branches(count: usize) -> Fixture {
    let fx = fixture();
    let names: Vec<String> = (1..=count).map(|n| format!("topic/{n:03}")).collect();
    for name in names {
        let out = Command::new("git")
            .args(["branch", "-q", &name])
            .current_dir(&fx.config.repo_path)
            .output()
            .expect("git");
        assert!(out.status.success(), "{name}");
    }
    fx
}

fn counted(s: &AppState, name: &str) -> bool {
    let entry = s.branches.refs.find(&format!("refs/heads/{name}"));
    entry.expect(name).ahead.is_some()
}

#[test]
fn a_branch_is_counted_once_it_is_on_screen() {
    let fx = with_branches(60);
    let mut rt = window(&fx);
    open(&mut rt);
    let all = |s: &AppState| {
        let rows = s.branches.refs.rows.iter();
        rows.filter(|row| row.ahead.is_some()).count()
    };
    let first = all(&rt.state);
    assert!((1..30).contains(&first), "{first} counted");
    assert!(!counted(&rt.state, "topic/060"));

    // The rows a filter leaves, also when they take the place of as many others.
    for (typed, last) in [("topic/03", "topic/035"), ("topic/04", "topic/045")] {
        rt.update(|s, _| s.open_pr.input = rune::TextEdit::new(typed));
        settle(&mut rt);
        assert!(counted(&rt.state, &format!("{typed}0")), "{typed}");
        assert!(counted(&rt.state, last), "{typed}");
    }
    assert!(!counted(&rt.state, "topic/060"));

    // What the wheel brings.
    rt.update(|s, _| s.open_pr.input = rune::TextEdit::default());
    settle(&mut rt);
    let [x, y] = rect_center(element_rect(&rt, crate::switcher_ui::SWITCHER_SCROLL_KEY));
    rt.wheel(x, y, -100_000.0);
    settle(&mut rt);
    assert!(counted(&rt.state, "topic/060"));
    let middle = rt.state.branches.refs.rows.iter();
    let left = middle.filter(|row| row.is_branch() && row.ahead.is_none());
    assert!(left.count() > 10, "what was passed over is not counted");

    // And what the arrow keys bring, row by row.
    let mut rt = window(&fx);
    go_to(&mut rt, &branch("refs/heads/topic/025"));
    assert!(counted(&rt.state, "topic/025"));
    let drawn = drawn_text(&rt);
    let row = drawn.split("topic/025").nth(1).expect("the row is drawn");
    let row = row.split("topic/026").next().unwrap();
    assert!(row.contains("↑2"), "{row}");
}
