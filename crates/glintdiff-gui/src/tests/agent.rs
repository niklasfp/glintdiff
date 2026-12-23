//! The Code Mode agent and the window's frame: what of the tabs, the strip and the pages it
//! goes on through, what stops it, the way to a request of its from a tab without a side
//! panel, and the file on screen it changes.

use glintdiff_core::assistant::code_mode::{AssistantMode, PERMISSION_ARMING, PermissionArming};
use glintdiff_core::assistant::permission_change::sample::Sample;
use glintdiff_core::assistant::runner::HeldAssistantTurn;
use glintdiff_core::assistant::{RunnerUpdate, TurnSummary};
use glintdiff_core::refs::BrowseRef;

use super::changes::choose_part;
use super::open_items::{active, open_work_fixture};
use super::*;
use crate::code_mode_ui::{PERMISSION_CARD_KEY, REQUEST_LINE_KEY, SCROLL_THE_CHANGE};
use crate::frame_ui::WindowTab;
use crate::strip_ui::open_item_key;

const TABS: [(&str, WindowTab); 4] = [
    ("1", WindowTab::Overview),
    ("2", WindowTab::Changes),
    ("3", WindowTab::Code),
    ("4", WindowTab::History),
];

/// The agent starts to work in the worktree on screen.
fn agent_works(rt: &mut Runtime<AppState>) -> HeldAssistantTurn {
    let mut turn = None;
    rt.update(|s, _| {
        s.enter_code_mode();
        s.code_assistant.begin_turn("Rename it.");
        s.code_agent = Some(glintdiff_core::assistant::code_mode::CodeAgent::Opencode);
        turn = Some(
            s.assistant_runners
                .runner_mut(AssistantMode::Code)
                .hold_busy_for_tests(),
        );
    });
    settle(rt);
    turn.expect("a turn")
}

/// A window over `fx` in Changes, where Code Mode is allowed.
fn window(fx: &Fixture, home: &std::path::Path) -> Runtime<AppState> {
    let mut rt = polled_window(code_mode_state(fx, home));
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    rt
}

fn goes_on(rt: &Runtime<AppState>, turn: &HeldAssistantTurn, after: &str) {
    assert!(rt.state.code_mode(), "{after}");
    assert!(!turn.is_cancelled(), "{after}");
    assert!(!rt.state.switch_awaits_answer(), "{after}");
}

#[test]
fn the_agent_goes_on_through_the_tabs_and_whatever_shows_its_worktree() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    let turn = agent_works(&mut rt);

    // Every tab, from every other one.
    for (_, from) in TABS {
        for (key, to) in TABS {
            rt.update(|s, tx| s.show_tab(from, Some(tx)));
            settle(&mut rt);
            text_key(&mut rt, key);
            settle(&mut rt);
            assert_eq!(rt.state.tab(), to);
            goes_on(&rt, &turn, &format!("{from:?} to {to:?}"));
        }
    }

    // What opens over the window and closes again.
    for key in ["l", "k", ","] {
        press(&mut rt, Key::Text(key.into()), command());
        settle(&mut rt);
        assert!(rt.state.dialog_open(), "{key}");
        goes_on(&rt, &turn, key);
        press(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        assert!(!rt.state.dialog_open(), "{key}");
        goes_on(&rt, &turn, key);
    }
    rt.update(|s, _| {
        s.app_config.review_queue.enabled = true;
        s.queue.page.open = true;
    });
    settle(&mut rt);
    goes_on(&rt, &turn, "the Review Queue page");

    // Its own item in the strip only takes the page away.
    let tile = open_item_key(active(&rt.state).id);
    click(&mut rt, &tile);
    settle(&mut rt);
    assert!(!rt.state.queue.page.open);
    goes_on(&rt, &turn, "its own item");
    press(&mut rt, Key::Text("1".into()), command());
    settle(&mut rt);
    goes_on(&rt, &turn, "the key of its own item");

    // Another part of the same work, and a commit of History opened in Changes.
    text_key(&mut rt, "2");
    settle(&mut rt);
    for (part, target) in [
        ("Committed", DiffTarget::CommittedOnly),
        ("Uncommitted", DiffTarget::UncommittedOnly),
        ("Since your last review", DiffTarget::SinceLastReview),
        ("All changes", DiffTarget::BranchAndWorkingTree),
    ] {
        choose_part(&mut rt, part);
        assert_eq!(rt.state.config.target, target);
        goes_on(&rt, &turn, part);
    }
    text_key(&mut rt, "4");
    settle(&mut rt);
    rt.update(|s, _| s.open_commit_in_review_at("HEAD".to_string(), None));
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert!(matches!(
        rt.state.config.target,
        DiffTarget::SingleCommit { .. }
    ));
    goes_on(&rt, &turn, "a commit in Changes");
}

#[test]
fn the_end_of_a_turn_leaves_the_reader_on_the_tab_they_went_to() {
    let fx = create_fixture();
    for (key, tab) in TABS {
        let home = tempfile::tempdir().unwrap();
        let mut rt = window(&fx, home.path());
        let _turn = agent_works(&mut rt);
        text_key(&mut rt, key);
        settle(&mut rt);
        let shown = rt.state.shown_path().map(str::to_string);
        rt.update(|s, _| {
            s.apply_code_update(RunnerUpdate::Finished(Ok(TurnSummary {
                files_modified: Some(1),
                comments_changed: true,
                ..TurnSummary::default()
            })));
        });
        settle(&mut rt);
        assert_eq!(rt.state.tab(), tab);
        assert_eq!(rt.state.shown_path().map(str::to_string), shown, "{tab:?}");
        assert!(rt.state.code_mode(), "{tab:?}");

        // What it changed is one press away from each of them.
        rt.update(|s, tx| s.review_code_changes(Some(tx)));
        settle(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Changes);
        assert_eq!(rt.state.config.target, DiffTarget::UncommittedOnly);
        assert!(rt.state.code_mode(), "{tab:?}");
    }
}

#[test]
fn what_shows_something_else_than_the_worktree_stops_its_agent() {
    fn remembers_a_ref(s: &mut AppState) {
        let view = s.view();
        s.views.set_active(WorkspaceView::Repo);
        s.views.memory_mut().browse_ref = Some(BrowseRef::new("0".repeat(40), "v1.0.0"));
        s.views.set_active(view);
    }
    let fx = create_fixture();
    // Home, by its key and by the strip's button.
    for by_key in [true, false] {
        for (key, tab) in TABS {
            let home = tempfile::tempdir().unwrap();
            let mut rt = window(&fx, home.path());
            let turn = agent_works(&mut rt);
            text_key(&mut rt, key);
            settle(&mut rt);
            if by_key {
                text_key(&mut rt, "Q");
            } else {
                click(&mut rt, "btn-start-page");
            }
            settle(&mut rt);
            assert!(rt.state.start_page_open);
            assert!(turn.is_cancelled(), "Home from {tab:?}");
            press(&mut rt, Key::Escape, plain());
            settle(&mut rt);
            assert_eq!(rt.state.tab(), tab);
            assert!(!rt.state.code_mode(), "coming back does not turn it on");
        }
    }
    // Code and History while Code remembers a ref that is not checked out.
    for from in ["1", "2"] {
        for to in [WindowTab::Code, WindowTab::History] {
            let home = tempfile::tempdir().unwrap();
            let mut rt = window(&fx, home.path());
            let turn = agent_works(&mut rt);
            text_key(&mut rt, from);
            settle(&mut rt);
            rt.update(|s, _| remembers_a_ref(s));
            settle(&mut rt);
            goes_on(&rt, &turn, "the ref is only remembered");
            // Before a frame can show anything of the ref.
            rt.update(|s, tx| {
                s.show_tab(to, Some(tx));
                assert!(!s.code_mode(), "{from} to {to:?}");
            });
            assert!(turn.is_cancelled(), "{from} to {to:?}");
            settle(&mut rt);
            text_key(&mut rt, from);
            settle(&mut rt);
            assert!(!rt.state.code_mode(), "{from} to {to:?} and back");
        }
    }
}

/// The items beside the worktree: a pull request of its repository, and another worktree.
#[test]
fn another_item_of_the_strip_stops_the_agent_after_the_question() {
    type Open = fn(&mut Runtime<AppState>, &Fixture, &std::path::Path);
    let cases: [(&str, Open); 2] = [
        ("a pull request of the same repository", |rt, fx, _| {
            let key = fetch_pull_request_locally(fx);
            rt.update(|s, _| s.request_target_switch(key.target()));
        }),
        ("another worktree", |rt, _, linked| {
            let linked = linked.to_path_buf();
            rt.update(|s, _| s.open_worktree_repository(linked));
        }),
    ];
    for (what, open) in cases {
        let (fx, linked) = if what == "another worktree" {
            open_work_fixture()
        } else {
            (create_fixture(), std::path::PathBuf::new())
        };
        let home = tempfile::tempdir().unwrap();
        let mut rt = window(&fx, home.path());
        let first = active(&rt.state).id;
        open(&mut rt, &fx, &linked);
        settle(&mut rt);
        let other = active(&rt.state).id;
        assert_ne!(first, other, "{what}");
        press(&mut rt, Key::Text("1".into()), command());
        settle(&mut rt);
        assert_eq!(active(&rt.state).id, first, "{what}");

        // While it works the reader is asked, and staying leaves it alone.
        let turn = agent_works(&mut rt);
        click(&mut rt, &open_item_key(other));
        settle(&mut rt);
        assert!(rt.state.switch_awaits_answer(), "{what}");
        assert!(!turn.is_cancelled(), "{what}");
        press(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        assert_eq!(active(&rt.state).id, first, "{what}");
        goes_on(&rt, &turn, what);

        press(&mut rt, Key::Text("2".into()), command());
        settle(&mut rt);
        rt.update(|s, _| s.confirm_switch());
        settle(&mut rt);
        assert_eq!(active(&rt.state).id, other, "{what}");
        assert!(turn.is_cancelled(), "{what}");
        assert!(!rt.state.code_mode(), "{what}");
        let item = rt.state.open_items.get(first).unwrap();
        assert!(!rt.state.item_status(item).waiting, "{what}");

        // Back in the worktree Code Mode is off, also when no answer was being written.
        press(&mut rt, Key::Text("1".into()), command());
        settle(&mut rt);
        assert_eq!(active(&rt.state).id, first, "{what}");
        assert!(!rt.state.code_mode(), "{what}");
        rt.update(|s, _| s.enter_code_mode());
        settle(&mut rt);
        assert!(rt.state.code_mode(), "{what}");
        press(&mut rt, Key::Text("2".into()), command());
        settle(&mut rt);
        assert!(!rt.state.switch_awaits_answer(), "{what}: nothing is lost");
        assert_eq!(active(&rt.state).id, other, "{what}");
        assert!(!rt.state.code_mode(), "{what}");

        // Taking the worktree out of the strip stops the agent there too.
        press(&mut rt, Key::Text("1".into()), command());
        settle(&mut rt);
        let turn = agent_works(&mut rt);
        rt.update(|s, _| s.close_item(first));
        settle(&mut rt);
        assert!(!turn.is_cancelled(), "{what}: asked first");
        rt.update(|s, _| s.confirm_switch());
        settle(&mut rt);
        assert!(turn.is_cancelled(), "{what}");
        assert_eq!(active(&rt.state).id, other, "{what}");
        assert!(rt.state.open_items.get(first).is_none(), "{what}");
    }
}

#[test]
fn a_request_is_named_on_every_tab_and_leads_to_the_card_without_an_answer() {
    const ASKS: &str = "opencode asks to edit pricing.rs";
    let fx = create_fixture();
    for width in [1320.0, 760.0] {
        for by_key in [true, false] {
            for (from, card_in) in [
                ("1", WindowTab::Changes),
                ("2", WindowTab::Changes),
                ("3", WindowTab::Code),
                ("4", WindowTab::Code),
            ] {
                let what = format!("tab {from}, {width} wide, by key: {by_key}");
                let home = tempfile::tempdir().unwrap();
                let state = code_mode_state(&fx, home.path());
                let mut rt = Runtime::new(state, view, (width, 820.0), Env::new(true, 2.0));
                rt.on_key = Some(handle_key);
                rt.poll = Some(crate::poll_state);
                settle(&mut rt);
                let turn = agent_works(&mut rt);
                rt.update(|s, _| {
                    s.inspector_open = false;
                    s.apply_code_update(RunnerUpdate::Event(edit_request(1, true)));
                });
                text_key(&mut rt, from);
                settle(&mut rt);
                assert!(rt.find(PERMISSION_CARD_KEY).is_none(), "{what}");
                let (role, name, _) = accessible(&rt, REQUEST_LINE_KEY);
                assert_eq!(role, "button", "{what}");
                assert!(name.starts_with(ASKS), "{what}: {name}");
                // The keys of a card that is not there answer nothing.
                for key in ["y", "Y"] {
                    text_key(&mut rt, key);
                }
                assert!(request_waits(&rt.state), "{what}");

                if by_key {
                    text_key(&mut rt, "g");
                    text_key(&mut rt, "y");
                } else {
                    click(&mut rt, REQUEST_LINE_KEY);
                }
                settle(&mut rt);
                assert_eq!(rt.state.tab(), card_in, "{what}");
                assert!(rt.find(PERMISSION_CARD_KEY).is_some(), "{what}");
                assert!(rt.find(REQUEST_LINE_KEY).is_none(), "{what}");
                assert_eq!(rt.state.focused_pane(), FocusPane::Inspector, "{what}");
                assert!(request_waits(&rt.state), "{what}");
                goes_on(&rt, &turn, &what);
            }
        }
    }
}

/// The form beside the diff takes the place of the panel, and with it of the card.
#[test]
fn a_request_is_named_while_hand_off_shows_and_leads_to_the_card() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    let turn = agent_works(&mut rt);
    rt.update(|s, _| {
        s.show_inspector_tab(InspectorTab::Assistant);
        s.open_hand_off();
        s.apply_code_update(RunnerUpdate::Event(edit_request(1, true)));
    });
    settle(&mut rt);
    assert!(rt.find(PERMISSION_CARD_KEY).is_none());
    assert!(rt.find(REQUEST_LINE_KEY).is_some());
    text_key(&mut rt, "y");
    assert!(request_waits(&rt.state));

    click(&mut rt, REQUEST_LINE_KEY);
    settle(&mut rt);
    assert!(rt.state.side_form().is_none());
    assert!(rt.find(PERMISSION_CARD_KEY).is_some());
    assert!(rt.find(REQUEST_LINE_KEY).is_none());
    assert!(request_waits(&rt.state));
    goes_on(&rt, &turn, "Hand off");
}

/// Whether the card shows the long change of [`card_window`] from its top, and says what no
/// scrolling shows of it.
fn shows_long_change(rt: &Runtime<AppState>) -> bool {
    let drawn = drawn_text(rt);
    let more = format!("{SCROLL_THE_CHANGE} 60 more lines are left out (+60 −0).");
    rt.find(PERMISSION_CARD_KEY).is_some()
        && drawn.contains("pub const STEP_1: u32 = 1;")
        && drawn.contains(&more)
}

fn shown_since(rt: &Runtime<AppState>, since: std::time::Instant) {
    let arming = PermissionArming::shown_since(1, since);
    rt.state.permission_arming.set(arming);
}

/// The agent goes on wherever its worktree shows, and so does what its card shows: from every
/// tab, page and dialog the same card comes back with its change, and its keys count anew.
#[test]
fn a_card_left_for_another_tab_comes_back_with_its_change_and_counts_anew() {
    type Step = fn(&mut Runtime<AppState>);
    let key =
        |rt: &mut Runtime<AppState>, key: &str| window_key(rt, Key::Text(key.into()), plain());
    let ways: [(&str, Step, Step); 7] = [
        ("Overview", |rt| text_key(rt, "1"), |rt| text_key(rt, "3")),
        ("History", |rt| text_key(rt, "4"), |rt| text_key(rt, "3")),
        (
            "Overview and History",
            |rt| {
                text_key(rt, "1");
                text_key(rt, "4");
            },
            |rt| text_key(rt, "3"),
        ),
        (
            "Changes with its comments",
            |rt| {
                text_key(rt, "2");
                rt.update(|s, _| s.show_inspector_tab(InspectorTab::Comments));
            },
            |rt| text_key(rt, "3"),
        ),
        (
            "another tab of the side panel",
            |rt| rt.update(|s, _| s.show_inspector_tab(InspectorTab::AstSymbols)),
            |rt| rt.update(|s, _| s.show_inspector_tab(InspectorTab::Assistant)),
        ),
        (
            "the Review Queue page, and back by its own item in the strip",
            |rt| {
                rt.update(|s, _| {
                    s.app_config.review_queue.enabled = true;
                    s.open_review_queue_page();
                });
            },
            |rt| {
                let tile = open_item_key(active(&rt.state).id);
                click(rt, &tile);
            },
        ),
        (
            "the switcher",
            |rt| press(rt, Key::Text("l".into()), command()),
            |rt| press(rt, Key::Escape, plain()),
        ),
    ];
    let fx = create_fixture();
    for (what, away, back) in ways {
        // Back the way the reader went, and by the line that names the request.
        for by_line in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let mut rt = card_window(&fx, home.path(), Sample::Long);
            let what = format!("{what}, by the line: {by_line}");
            rt.state.code_agent = Some(glintdiff_core::assistant::code_mode::CodeAgent::Opencode);
            assert!(shows_long_change(&rt), "{what}: {}", drawn_text(&rt));
            shown_since(&rt, std::time::Instant::now() - PERMISSION_ARMING);

            away(&mut rt);
            frames(&mut rt);
            settle(&mut rt);
            let later = std::time::Instant::now() + PERMISSION_ARMING;
            assert!(!rt.state.permission_arming.get().armed(1, later), "{what}");
            assert!(rt.state.code_mode() && request_waits(&rt.state), "{what}");
            let covered = rt.state.dialog_open();
            if !covered {
                // The page lies over the panel, which stays as it is under it.
                let under = rt.state.covers_review();
                assert_eq!(rt.find(PERMISSION_CARD_KEY).is_some(), under, "{what}");
                let (_, name, _) = accessible(&rt, REQUEST_LINE_KEY);
                assert!(
                    name.starts_with("opencode asks to edit pricing.rs"),
                    "{what}: {name}"
                );
            }

            if by_line && !covered {
                click(&mut rt, REQUEST_LINE_KEY);
            } else {
                back(&mut rt);
                rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
            }
            frames(&mut rt);
            settle(&mut rt);
            assert!(shows_long_change(&rt), "{what}: {}", drawn_text(&rt));
            assert_eq!(rt.state.focused_pane(), FocusPane::Inspector, "{what}");
            // As if the card had come up this moment, however long the frames took.
            shown_since(&rt, std::time::Instant::now() + PERMISSION_ARMING);
            key(&mut rt, "y");
            assert!(request_waits(&rt.state), "{what}");
            shown_since(&rt, std::time::Instant::now() - PERMISSION_ARMING);
            key(&mut rt, "y");
            assert!(!request_waits(&rt.state), "{what}");
        }
    }
}

/// Home stops the agent, so the request it waited with is gone when the review is back.
#[test]
fn home_takes_the_waiting_card_with_its_change_away() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = card_window(&fx, home.path(), Sample::Long);
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    text_key(&mut rt, "Q");
    settle(&mut rt);
    assert!(rt.state.start_page_open && !rt.state.code_mode());
    let own = Key::Text("1".into());
    press(&mut rt, own, command());
    settle(&mut rt);
    assert!(!rt.state.start_page_open);
    assert!(rt.find(PERMISSION_CARD_KEY).is_none());
    assert!(rt.find(REQUEST_LINE_KEY).is_none());
    assert!(!rt.state.takes_permission_keys());
}

/// An answer given while the change on the card has the keyboard leaves it in the side panel,
/// not in a field where the next key would be text.
#[test]
fn the_answer_from_inside_the_change_leaves_the_keyboard_in_the_side_panel() {
    let fx = create_fixture();
    for area in ["code-permission-change-1", PERMISSION_CARD_KEY] {
        let home = tempfile::tempdir().unwrap();
        let mut rt = card_window(&fx, home.path(), Sample::Long);
        rt.update(move |_, tx| tx.focus_when_shown(area, false));
        frames(&mut rt);
        assert_eq!(focused_element(&rt).as_deref(), Some(area));
        shown_since(&rt, std::time::Instant::now() - PERMISSION_ARMING);
        window_key(&mut rt, Key::Text("n".into()), plain());
        settle(&mut rt);
        assert!(!request_waits(&rt.state), "{area}");
        assert_eq!(rt.state.focused_pane(), FocusPane::Inspector, "{area}");
        let drawer = rt.state.pane_element_key(FocusPane::Inspector);
        assert_eq!(focused_element(&rt).as_deref(), Some(drawer), "{area}");
        text_key(&mut rt, "1");
        assert_eq!(rt.state.tab(), WindowTab::Overview, "{area}");
        assert_eq!(rt.state.assistant_input.text, "", "{area}");
    }
}

#[test]
fn a_file_the_agent_changes_stays_as_it_was_read_through_the_tabs() {
    const BEFORE: &str = "let clamped";
    let original =
        "pub fn discount(price: i64, pct: i64) -> i64 {\n    price - (price * pct / 100)\n}\n";
    for (what, text) in [
        ("changed", "// the agent's line\npub fn reduce() {}\n"),
        ("put back", original),
    ] {
        let fx = create_fixture();
        let home = tempfile::tempdir().unwrap();
        let (mut rt, _turn) = reading_while_the_agent_works(&fx, home.path());
        agent_edits_pricing(&mut rt, &fx, text);
        rt.update(|s, _| s.refresh_entries());
        settle(&mut rt);
        let as_read = |rt: &Runtime<AppState>, after: &str| {
            assert_eq!(rt.state.shown_path(), Some(PRICING), "{what}, {after}");
            let drawn = drawn_text(rt);
            assert!(drawn.contains(BEFORE), "{what}, {after}: {drawn}");
            assert!(
                drawn.contains("opencode changed pricing.rs"),
                "{what}, {after}: {drawn}"
            );
        };
        as_read(&rt, "at first");
        // Away and back, by way of the tabs that show no file and of Code.
        for way in [&["1"][..], &["4"], &["3"], &["1", "4"], &["3", "4"]] {
            for key in way {
                text_key(&mut rt, key);
                settle(&mut rt);
                match rt.state.tab() {
                    WindowTab::Code => as_read(&rt, "in Code"),
                    tab => {
                        let drawn = drawn_text(&rt);
                        assert!(drawn.contains("Changes detected"), "{tab:?}: {drawn}");
                        assert!(!drawn.contains("still reading"), "{tab:?}: {drawn}");
                    }
                }
            }
            text_key(&mut rt, "2");
            settle(&mut rt);
            assert_eq!(rt.state.main_view_mode, MainViewMode::Diff);
            as_read(&rt, &format!("{way:?}"));
        }
        text_key(&mut rt, "r");
        settle(&mut rt);
        assert!(!rt.state.dirty_banner, "{what}");
        assert!(!drawn_text(&rt).contains(BEFORE), "{what}");
    }
}
