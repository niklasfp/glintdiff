//! The files at a commit, a branch or a tag: an item of its own in the strip, with nothing to
//! review, and the way back to the review it was opened from.

use glintdiff_core::refs::BrowseRef;

use super::code::*;
use super::commits::{WayBack, history_fixture};
use super::open_items::{Reading, active, reading};
use super::*;
use crate::code_sides::SIDE_SWITCH_KEY;
use crate::commits_ui::BACK_TO_REVIEW_KEY;
use crate::frame_ui::{CODE_TAB_KEY, PRIMARY_ACTION_KEY, WindowTab};
use crate::strip_ui::{OpenKind, open_item_key};

const WAYS_BACK: [(&str, WayBack); 4] = [
    ("Esc", |rt| press(rt, Key::Escape, plain())),
    ("the button", |rt| click(rt, BACK_TO_REVIEW_KEY)),
    ("the palette", |rt| {
        rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::BackToReview));
    }),
    ("its item", |rt| {
        press(rt, Key::Text("1".into()), command());
    }),
];

fn window(fx: &Fixture) -> Runtime<AppState> {
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    rt
}

pub(super) fn rev(fx: &Fixture, name: &str) -> String {
    let out = Command::new("git")
        .args(["rev-parse", name])
        .current_dir(&fx.config.repo_path)
        .output()
        .unwrap();
    assert!(out.status.success(), "{name}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Opens the files at `name`, as the switcher does.
fn browse(fx: &Fixture, rt: &mut Runtime<AppState>, name: &str) {
    let files = BrowseRef::new(rev(fx, name), name);
    rt.update(move |s, _| s.request_browse(files));
}

fn said(rt: &Runtime<AppState>) -> String {
    rt.state.status_message.clone().unwrap_or_default()
}

#[test]
fn they_open_at_the_line_of_the_reader_and_lead_back_to_where_the_review_was() {
    let fx = versions_fixture();
    for on_changed in [true, false] {
        for (what, way_back) in WAYS_BACK {
            let when = format!("{what}, from Changed: {on_changed}");
            let mut rt = match on_changed {
                true => changes_on(&fx, 250),
                false => code_on(&fx, 250),
            };
            let (tab, before) = (rt.state.tab(), reading(&rt));
            browse(&fx, &mut rt, "main");
            settle(&mut rt);
            assert_eq!(rt.state.tab(), WindowTab::Code, "{when}");
            assert!(rt.state.is_read_only_browse(), "{when}");
            // The review renames the file: these files have it under the name from before.
            assert_eq!(rt.state.shown_path(), Some(SCANNER), "{when}");
            is_on(&rt, 250, &when);
            assert_eq!(rt.state.open_items.items().len(), 2, "{when}");

            way_back(&mut rt);
            settle(&mut rt);
            assert!(!rt.state.is_read_only_browse(), "{when}");
            assert_eq!((rt.state.tab(), reading(&rt)), (tab, before), "{when}");
            assert_eq!(rt.state.open_items.items().len(), 2, "they stay open");
        }
    }
}

#[test]
fn they_come_back_as_they_were_left_unless_a_version_is_asked_for() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    text_key(&mut rt, "H");
    settle(&mut rt);
    for _ in 0..3 {
        text_key(&mut rt, "<");
        settle(&mut rt);
    }
    let gives_files = |rt: &mut Runtime<AppState>| {
        text_key(rt, "g");
        text_key(rt, "O");
        settle(rt);
        assert!(rt.state.is_read_only_browse());
        assert_eq!(rt.state.open_items.items().len(), 2);
    };
    gives_files(&mut rt);
    is_on(&rt, 250, "the version that was read");
    go_to(&mut rt, 40);
    let left = reading(&rt);
    let rev = rt.state.browse_ref().unwrap().rev;

    // From the switcher and by the strip they come back as they were left.
    for from_strip in [true, false] {
        press(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        is_on(&rt, 250, "the review");
        if from_strip {
            press(&mut rt, Key::Text("2".into()), command());
        } else {
            let files = BrowseRef::of_commit(&rev);
            rt.update(move |s, _| s.request_browse(files));
        }
        settle(&mut rt);
        assert_eq!(reading(&rt), left, "from the strip: {from_strip}");
    }
    // Asked for once more in the very version of the file, its line shows.
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    gives_files(&mut rt);
    is_on(&rt, 250, "the version that was read again");
}

#[test]
fn the_files_at_a_commit_have_nothing_of_a_review() {
    let fx = history_fixture(3, 2);
    for width in [1320.0, 760.0] {
        let state = AppState::from_config(fx.config.clone(), false);
        let mut rt = Runtime::new(state, view, (width, 700.0), Env::new(true, 2.0));
        rt.on_key = Some(handle_key);
        rt.poll = Some(crate::poll_state);
        settle(&mut rt);
        assert!(rt.find(PRIMARY_ACTION_KEY).is_some(), "{width}");
        assert!(rt.find("tab-overview").is_some(), "{width}");
        browse(&fx, &mut rt, "v1.0.0");
        settle(&mut rt);

        assert!(rt.find("tab-overview").is_none(), "{width}");
        assert!(rt.find(CODE_TAB_KEY).is_some(), "{width}");
        assert!(rt.find(PRIMARY_ACTION_KEY).is_none(), "{width}");
        let sides = [WindowTab::Changes, WindowTab::History, WindowTab::Code];
        let offered = sides.map(|side| rt.find(side.key()).is_some());
        assert_eq!(offered, [false, true, true], "Commits and All files");
        assert!(rt.find(SIDE_SWITCH_KEY).is_some());
        assert!(rt.find("browse-ref-banner").is_some(), "{width}");
        assert!(
            drawn_text(&rt).contains("Browsing v1.0.0 · read-only"),
            "{width}"
        );
        // Nothing is compared, and the keys the status line names are the ones that work.
        let commit = glintdiff_core::history::short_id(&rt.state.browse_ref().unwrap().rev);
        assert_eq!(
            text_of_key(&rt, "browsed-commit"),
            format!("Commit {commit}")
        );
        assert!(rt.find("review-branches").is_none(), "{width}");
        rt.update(|s, _| s.status_message = None);
        settle(&mut rt);
        assert!(drawn_text(&rt).contains("3/4 views"), "{width}");

        type Ask = fn(&mut Runtime<AppState>);
        let asks: [(&str, Ask); 8] = [
            ("1", |rt| text_key(rt, "1")),
            ("2", |rt| text_key(rt, "2")),
            ("\\", |rt| text_key(rt, "\\")),
            ("Overview", |rt| {
                rt.update(|s, tx| s.show_tab(WindowTab::Overview, Some(tx)));
            }),
            ("Comments", |rt| {
                rt.update(|s, _| s.show_panel(InspectorTab::Comments));
            }),
            ("Hand off", |rt| rt.update(|s, _| s.open_hand_off())),
            ("Finish review", |rt| {
                rt.update(|s, _| s.open_publish_modal())
            }),
            ("Sync", |rt| rt.update(|s, _| s.sync_external())),
        ];
        for tab in [WindowTab::Code, WindowTab::History] {
            text_key(&mut rt, tab.digit());
            settle(&mut rt);
            assert_eq!(rt.state.tab(), tab);
            for (what, ask) in asks {
                rt.update(|s, _| s.status_message = None);
                ask(&mut rt);
                settle(&mut rt);
                assert_eq!(rt.state.tab(), tab, "{what}");
                assert!(!rt.state.dialog_open(), "{what}");
                assert!(
                    !said(&rt).is_empty(),
                    "{what} on {tab:?} is refused in words"
                );
            }
        }
    }
}

#[test]
fn files_opened_from_files_lead_back_to_the_review() {
    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    let review = active(&rt.state).id;
    let before = reading(&rt);
    for name in ["v1.0.0", "fix/login"] {
        browse(&fx, &mut rt, name);
        settle(&mut rt);
        assert_eq!(rt.state.browse_ref().unwrap().label, name);
        assert_eq!(rt.state.review_base(), "main", "the base of the review");
    }
    assert_eq!(rt.state.open_items.items().len(), 3);
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(active(&rt.state).id, review);
    assert_eq!(reading(&rt), before);
}

#[test]
fn without_the_review_they_were_opened_from_the_way_back_is_the_working_tree() {
    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    let review = active(&rt.state).id;
    browse(&fx, &mut rt, "v1.0.0");
    settle(&mut rt);
    rt.update(move |s, _| s.close_item(review));
    settle(&mut rt);
    assert_eq!(rt.state.open_items.items().len(), 1);
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(rt.state.config.target.is_checked_out());
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some("src/session.rs"));
    assert_eq!(rt.state.open_items.items().len(), 2);
}

#[test]
fn their_item_says_what_it_is_and_a_comparison_from_it_has_the_base_of_the_review() {
    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    browse(&fx, &mut rt, "v1.0.0");
    settle(&mut rt);
    let item = active(&rt.state);
    assert_eq!(item.title.kind, OpenKind::Files);
    assert_eq!(item.title.name, "v1.0.0");
    let (_, name, _) = accessible(&rt, &open_item_key(item.id));
    assert!(name.contains("the files at v1.0.0"), "{name}");
    assert!(!name.contains("reviewed"), "{name}");

    press(&mut rt, Key::Text("l".into()), command());
    settle(&mut rt);
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("files to read"), "{drawn}");
    rt.update(|s, _| s.compare_branch("refs/heads/fix/login"));
    settle(&mut rt);
    let DiffTarget::Range { base, head, .. } = &rt.state.config.target else {
        panic!("{:?}", rt.state.config.target);
    };
    assert_eq!(
        (base.as_str(), head.as_str()),
        ("main", "refs/heads/fix/login")
    );
    let changed: Vec<&str> = (rt.state.entries.iter())
        .map(|entry| entry.stat.path.as_str())
        .collect();
    assert_eq!(changed, ["src/login.rs"]);
}

#[test]
fn their_commits_are_the_history_that_leads_there() {
    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    browse(&fx, &mut rt, "fix/login");
    settle(&mut rt);
    text_key(&mut rt, "3");
    settle(&mut rt);
    let subjects = |s: &AppState| -> Vec<String> {
        let entries = s.history.log.entries.iter();
        entries.map(|entry| entry.subject.clone()).collect()
    };
    let history = ["Login 2", "Login 1", "Base 3", "Base 2", "Base 1"];
    assert_eq!(subjects(&rt.state), history);
    assert!(rt.find("hist-scope").is_none(), "no other branch is of it");
    // The key for all branches is not one here.
    text_key(&mut rt, "a");
    settle(&mut rt);
    assert_eq!(subjects(&rt.state), history);

    // A commit is read there as anywhere, and one step leads to the review.
    assert!(rt.state.reads_commit());
    assert_eq!(rt.state.commit_file_shown(), Some("src/login.rs"));
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some("src/session.rs"));
}

#[test]
fn the_same_files_are_not_opened_twice() {
    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    browse(&fx, &mut rt, "v1.0.0");
    settle(&mut rt);
    text_key(&mut rt, "3");
    settle(&mut rt);
    browse(&fx, &mut rt, "v1.0.0");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    assert_eq!(said(&rt), "These are the files of that commit.");
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    browse(&fx, &mut rt, "v1.0.0");
    settle(&mut rt);
    assert_eq!(rt.state.open_items.items().len(), 2);
}

#[test]
fn files_that_were_passed_over_do_not_come() {
    let fx = history_fixture(3, 2);
    for early in 0..2 {
        let mut rt = window(&fx);
        rt.update(|s, _| s.hold_answers());
        browse(&fx, &mut rt, "v1.0.0");
        for _ in 0..early {
            answer(&mut rt);
        }
        browse(&fx, &mut rt, "fix/login");
        deliver(&mut rt);
        assert_eq!(rt.state.browse_ref().unwrap().label, "fix/login", "{early}");
        assert!(rt.state.repo_files.contains(&"src/login.rs".to_string()));
        press(&mut rt, Key::Escape, plain());
        deliver(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Changes, "{early}");
    }
}

#[test]
fn a_commit_that_is_gone_is_said_and_the_review_stays() {
    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    let before = reading(&rt);
    let gone = BrowseRef::new("0123456789abcdef0123456789abcdef01234567", "v0.9.0");
    rt.update(move |s, _| s.request_browse(gone));
    settle(&mut rt);
    assert!(!rt.state.is_read_only_browse());
    assert!(!said(&rt).is_empty());
    assert_eq!(reading(&rt), before);
    assert_eq!(rt.state.open_items.items().len(), 1);
    // What was asked for with it does not turn up later.
    browse(&fx, &mut rt, "v1.0.0");
    settle(&mut rt);
    assert_eq!(rt.state.browse_ref().unwrap().label, "v1.0.0");
}

/// The files of a version, left at another line than the one the version is read at, and asked
/// for again with the version in the pane. Returns where they were left.
fn left_and_asked_again(rt: &mut Runtime<AppState>) -> Reading {
    text_key(rt, "H");
    settle(rt);
    for _ in 0..3 {
        text_key(rt, "<");
        settle(rt);
    }
    text_key(rt, "g");
    text_key(rt, "O");
    settle(rt);
    assert!(rt.state.is_read_only_browse());
    go_to(rt, 40);
    let left = reading(rt);
    press(rt, Key::Escape, plain());
    settle(rt);
    assert!(!rt.state.is_read_only_browse());
    left
}

#[test]
fn files_that_were_not_opened_after_all_leave_their_item_where_it_was() {
    let fx = versions_fixture();
    let ways: [(&str, WayBack); 3] = [
        ("the text is kept", |rt| {
            rt.update(|s, _| s.assistant_input = rune::TextEdit::new("Why?"));
            text_key(rt, "g");
            text_key(rt, "O");
            settle(rt);
            assert!(rt.state.switch_awaits_answer());
            press(rt, Key::Escape, plain());
            settle(rt);
            rt.update(|s, _| s.assistant_input = rune::TextEdit::default());
        }),
        ("they are called off", |rt| {
            rt.update(|s, _| s.hold_answers());
            text_key(rt, "g");
            text_key(rt, "O");
            assert!(rt.state.is_switching_review());
            rt.update(|s, _| s.call_off_review_switch());
            deliver(rt);
        }),
        ("the review is asked for instead", |rt| {
            rt.update(|s, _| s.hold_answers());
            text_key(rt, "g");
            text_key(rt, "O");
            press(rt, Key::Text("1".into()), command());
            deliver(rt);
        }),
    ];
    for (way, not_opened) in ways {
        let mut rt = code_on(&fx, 250);
        let left = left_and_asked_again(&mut rt);
        not_opened(&mut rt);
        assert!(!rt.state.is_read_only_browse(), "{way}");
        press(&mut rt, Key::Text("2".into()), command());
        deliver(&mut rt);
        settle(&mut rt);
        assert!(rt.state.is_read_only_browse(), "{way}");
        assert_eq!(reading(&rt), left, "{way}");
    }
}

#[test]
fn files_opened_after_the_question_show_the_version_that_was_asked_for() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    let left = left_and_asked_again(&mut rt);
    rt.update(|s, _| s.assistant_input = rune::TextEdit::new("Why?"));
    text_key(&mut rt, "g");
    text_key(&mut rt, "O");
    settle(&mut rt);
    rt.update(|s, _| s.confirm_switch());
    settle(&mut rt);
    assert!(rt.state.is_read_only_browse());
    assert_ne!(reading(&rt), left);
    is_on(&rt, 250, "opened at the line of the version");
}

#[test]
fn nothing_leads_over_to_a_review_where_there_is_none() {
    let fx = history_fixture(3, 2);
    let mut rt = window(&fx);
    text_key(&mut rt, "4");
    rt.update(|s, _| s.status_message = None);
    settle(&mut rt);
    let hint = "\\ this line in the review";
    assert!(drawn_text(&rt).contains(hint));
    browse(&fx, &mut rt, "v1.0.0");
    settle(&mut rt);
    rt.update(|s, _| s.status_message = None);
    settle(&mut rt);
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("3/4 views"), "{drawn}");
    assert!(drawn.contains("Esc back to the review"), "{drawn}");
    assert!(!drawn.contains(hint), "{drawn}");
}
