//! A press on Split makes the room it needs.

use super::commits::{long_file_fixture, to_commits};
use super::*;
use crate::changes_ui::{ASK_BUTTON_KEY, COMMENTS_BUTTON_KEY};
use DiffLayoutMode::{SideBySide, Unified};
use glintdiff_core::workspace_view::InspectorTab;

const SPLIT: &str = "btn-layout-split";

type Rt = Runtime<AppState>;

fn window_of(fx: &Fixture, width: f32) -> Rt {
    let mut rt = Runtime::new(
        font_app(fx, Default::default()),
        view,
        (width, 820.0),
        Env::new(true, 2.0),
    );
    rt.on_key = Some(handle_key);
    rt.poll = Some(crate::poll_state);
    settle(&mut rt);
    rt
}

fn is_off(rt: &Rt) -> bool {
    let states = accessible(rt, SPLIT).2;
    states.iter().any(|state| state == "disabled")
}

fn said(rt: &Rt) -> String {
    rt.state.status_message.clone().unwrap_or_default()
}

/// The window of who found it: 1320 points, the strip folded, the list of files and an empty
/// Comments panel open.
#[test]
fn a_press_on_split_closes_the_comments_where_that_is_enough() {
    let fx = create_fixture();
    for by_key in [false, true] {
        let mut rt = window_of(&fx, 1320.0);
        rt.update(|s, _| {
            s.set_strip_for_scene(false);
            s.nav_open = true;
        });
        click(&mut rt, COMMENTS_BUTTON_KEY);
        settle(&mut rt);
        assert_eq!(rt.state.shown_layout(), Unified);
        assert!(!is_off(&rt), "a press can make the room");
        assert_eq!(
            help_of_key(&rt, SPLIT).as_deref(),
            Some("Split (s): closes Comments to make room")
        );
        if by_key {
            text_key(&mut rt, "s");
        } else {
            click(&mut rt, SPLIT);
        }
        settle(&mut rt);
        assert_eq!(rt.state.diff_rows().layout(), SideBySide);
        assert!(!rt.state.panel_shown() && rt.state.list_shown());
        assert_eq!(said(&rt), "Closed Comments to make room for Split.");
        assert_eq!(help_of_key(&rt, SPLIT).as_deref(), Some("Split (s)"));

        // Opened again it takes the room, and the pick stays.
        click(&mut rt, COMMENTS_BUTTON_KEY);
        settle(&mut rt);
        assert!(rt.state.panel_shown());
        assert_eq!(rt.state.shown_layout(), Unified);
        click(&mut rt, COMMENTS_BUTTON_KEY);
        settle(&mut rt);
        assert_eq!(rt.state.shown_layout(), SideBySide);
    }
}

/// What stands beside the diff: the names of the strip, the panel and the list.
type Beside = [bool; 3];

fn set_beside(s: &mut AppState, [names, panel, list]: Beside) {
    s.set_strip_for_scene(names);
    s.inspector_open = panel;
    s.nav_open = list;
    s.frame.list_brought_out = false;
}

fn beside(s: &AppState) -> Beside {
    [s.strip_expanded(), s.inspector_open, s.nav_open]
}

/// At every width and with whatever is open, the press puts away the first of these that is
/// enough, and nothing where none is.
#[test]
fn the_press_puts_away_the_least_that_is_enough() {
    // Names, panel, list.
    let steps: [Beside; 7] = [
        [true, false, false],
        [false, true, false],
        [true, true, false],
        [false, false, true],
        [true, false, true],
        [false, true, true],
        [true, true, true],
    ];
    let fx = create_fixture();
    let (mut made, mut none) = (0, 0);
    for width in [760, 800, 860, 900, 960, 1040, 1100, 1180, 1240, 1320] {
        let mut rt = window_of(&fx, width as f32);
        for open in (0..8).map(|n| [n & 1 != 0, n & 2 != 0, n & 4 != 0]) {
            let case = format!("{width}, names, panel, list: {open:?}");
            let mut fits_with = |open: Beside| {
                rt.update(move |s, _| {
                    s.diff_layout = SideBySide;
                    set_beside(s, open);
                });
                rt.state.shown_layout() == SideBySide
            };
            let without = |away: Beside| [0, 1, 2].map(|i| open[i] && !away[i]);
            let expected = if fits_with(open) {
                Some(open)
            } else {
                steps
                    .into_iter()
                    .filter(|away| [0, 1, 2].iter().all(|&i| open[i] || !away[i]))
                    .map(without)
                    .find(|left| fits_with(*left))
            };
            rt.update(move |s, _| {
                s.diff_layout = Unified;
                s.status_message = None;
                set_beside(s, open);
            });
            settle(&mut rt);
            assert_eq!(is_off(&rt), expected.is_none(), "{case}");
            click(&mut rt, SPLIT);
            settle(&mut rt);
            match expected {
                Some(left) => {
                    made += usize::from(left != open);
                    assert_eq!(beside(&rt.state), left, "{case}");
                    assert_eq!(rt.state.diff_rows().layout(), SideBySide, "{case}");
                    let expected = if left == open {
                        ""
                    } else {
                        "to make room for Split."
                    };
                    assert!(said(&rt).ends_with(expected), "{case}: {}", said(&rt));
                    assert_eq!(said(&rt).is_empty(), left == open, "{case}");
                }
                None => {
                    none += 1;
                    assert_eq!(beside(&rt.state), open, "{case}: nothing changes");
                    assert_eq!(rt.state.diff_layout, Unified, "{case}");
                    assert_eq!(said(&rt), "The window is too narrow for Split.", "{case}");
                }
            }
        }
    }
    assert!(made > 10 && none > 0, "{made} made, {none} without room");
}

/// The words name what goes, all of it, on every side of the tab.
#[test]
fn it_says_what_it_puts_away() {
    let fx = long_file_fixture();
    let mut rt = window_of(&fx, 1320.0);
    let press = |rt: &mut Rt| {
        let help = help_of_key(rt, SPLIT).unwrap();
        click(rt, SPLIT);
        settle(rt);
        assert_eq!(rt.state.shown_layout(), SideBySide, "{help}");
        (help, said(rt))
    };
    rt.update(|s, _| {
        set_beside(s, [true, true, true]);
        s.nav_width = 420.0;
        s.inspector_tab = InspectorTab::Assistant;
    });
    settle(&mut rt);
    assert_eq!(
        press(&mut rt),
        (
            "Split (s): folds the names on the left and closes the assistant to make room".into(),
            "Folded the names on the left and closed the assistant to make room for Split.".into(),
        )
    );
    to_commits(&mut rt);
    rt.update(|s, _| s.show_commit("HEAD".into(), None));
    settle(&mut rt);
    rt.update(|s, _| {
        s.nav_width = 290.0;
        s.history.message_open = true;
    });
    settle(&mut rt);
    assert_eq!(
        press(&mut rt).1,
        "Closed the commit message to make room for Split."
    );
    rt.update(|s, _| s.nav_width = 700.0);
    settle(&mut rt);
    assert_eq!(
        press(&mut rt).1,
        "Hid the list of commits to make room for Split."
    );
}

/// With something of the reader's in the panel it is the list that goes, or nothing.
#[test]
fn a_panel_in_use_stays() {
    let fx = create_fixture();
    let mut rt = window_of(&fx, 1320.0);
    rt.update(|s, _| {
        set_beside(s, [false, true, true]);
        s.inspector_tab = InspectorTab::Assistant;
        s.assistant_input = rune::TextEdit::new("Why?".to_string());
    });
    settle(&mut rt);
    click(&mut rt, SPLIT);
    settle(&mut rt);
    assert_eq!(said(&rt), "Hid the file list to make room for Split.");
    assert_eq!(beside(&rt.state), [false, true, false]);
    assert_eq!(rt.state.assistant_input.text, "Why?");

    let mut rt = window_of(&fx, 1000.0);
    rt.update(|s, _| set_beside(s, [false; 3]));
    settle(&mut rt);
    click(&mut rt, ASK_BUTTON_KEY);
    settle(&mut rt);
    assert!(!is_off(&rt));
    let stays = |rt: &mut Rt, what: &str| {
        settle(rt);
        assert!(is_off(rt), "{what}");
        click(rt, SPLIT);
        settle(rt);
        assert!(rt.state.panel_shown(), "{what}");
        assert_eq!(
            said(rt),
            "Split has no room beside the assistant. Close it or widen the window.",
            "{what}"
        );
    };
    rt.update(|s, _| s.assistant_input = rune::TextEdit::new("Why?".to_string()));
    stays(&mut rt, "a question");
    // It is the assistant's, and Comments can go.
    click(&mut rt, COMMENTS_BUTTON_KEY);
    settle(&mut rt);
    assert!(!is_off(&rt));
    click(&mut rt, ASK_BUTTON_KEY);
    rt.update(|s, _| s.assistant_input = Default::default());
    settle(&mut rt);
    assert!(!is_off(&rt));
    let mut turn = None;
    rt.update(|s, _| turn = Some(s.assistant_runners.ask.hold_busy_for_tests()));
    stays(&mut rt, "an answer");
    drop(turn);
}

/// Where the press can do nothing, the reason is at the button at once. It goes with the next
/// key, with the pointer, and after a while.
#[test]
fn why_there_is_no_room_shows_at_the_button_at_once() {
    use crate::split_room::SPLIT_NOTE_KEY;
    let fx = create_fixture();
    let mut rt = window_of(&fx, 760.0);
    rt.update(|s, _| set_beside(s, [false; 3]));
    settle(&mut rt);
    assert!(is_off(&rt) && rt.find(SPLIT_NOTE_KEY).is_none());
    let shows = |rt: &mut Rt| {
        click(rt, SPLIT);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (role, said, _) = accessible(rt, SPLIT_NOTE_KEY);
        assert_eq!(
            (role.as_str(), said.as_str()),
            ("tooltip", "The window is too narrow for Split.")
        );
        let (note, button) = (element_rect(rt, SPLIT_NOTE_KEY), element_rect(rt, SPLIT));
        let below = note[1] - button[1] - button[3];
        assert!((0.0..=12.0).contains(&below), "{note:?} {button:?}");
        assert!(note[0] >= 0.0 && note[0] + note[2] <= 760.0, "{note:?}");
    };
    let gone = |rt: &mut Rt| {
        settle(rt);
        assert!(rt.find(SPLIT_NOTE_KEY).is_none());
    };
    shows(&mut rt);
    text_key(&mut rt, "j");
    gone(&mut rt);
    shows(&mut rt);
    rt.pointer_move(400.0, 500.0);
    gone(&mut rt);
    shows(&mut rt);
    rt.frame(2.0);
    assert!(rt.find(SPLIT_NOTE_KEY).is_some());
    rt.frame(4.0);
    gone(&mut rt);
    // The key says it at the same place.
    text_key(&mut rt, "s");
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.find(SPLIT_NOTE_KEY).is_some());
}
