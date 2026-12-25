//! Who has the keys of the left pane, its list or the Outline below it, on every side of the Code
//! tab and by every way out of the pane and back.

use rune::Key;

use super::commits::{long_file_fixture, window_of};
use super::*;
use crate::FocusPane;
use crate::commits_ui::{COMMIT_PANE_KEY, ListCursor};
use crate::focus_ui::SIDE_PANEL_KEY;
use crate::frame_ui::WindowTab;
use crate::symbols_ui::*;

const LONG: &str = "src/long.rs";
const SIDES: [&str; 3] = ["2", "3", "4"];

/// The window on side `key`, with the long file in the pane and the keyboard in the Outline.
fn in_outline(fx: &Fixture, key: &str) -> Runtime<AppState> {
    let mut rt = window_of(fx, 1320.0);
    text_key(&mut rt, key);
    settle(&mut rt);
    if rt.state.tab() != WindowTab::History {
        rt.update(|s, _| s.select_file(LONG));
        settle(&mut rt);
    }
    go_to_outline(&mut rt);
    rt
}

fn go_to_outline(rt: &mut Runtime<AppState>) {
    text_key(rt, "g");
    text_key(rt, "s");
    settle(rt);
    assert_outline_has_it(rt, "after `gs`");
}

fn key(rt: &mut Runtime<AppState>, key: Key, mods: Mods) {
    press(rt, key, mods);
    settle(rt);
}

/// A row of the list that is no heading.
fn a_row(rt: &Runtime<AppState>) -> String {
    if rt.state.tab() == WindowTab::History {
        return rt.state.commit_cursor_key().unwrap();
    }
    let elements = rt.elements();
    let keys = elements.iter().filter(|e| !e.exiting);
    let row = keys
        .filter_map(|e| e.key.as_deref())
        .find(|k| k.ends_with("other.rs"));
    row.expect("a file of the list").to_string()
}

fn a_line(rt: &Runtime<AppState>) -> String {
    let (side, line) = rt.state.cursor_line().unwrap();
    match rt.state.main_view_mode {
        MainViewMode::Source => rt.state.source_line_key(line),
        MainViewMode::Diff => rt.state.diff_line_key(side, line),
    }
}

fn panel(rt: &Runtime<AppState>) -> &'static str {
    match rt.state.tab() {
        WindowTab::History => COMMIT_PANE_KEY,
        _ => SIDE_PANEL_KEY,
    }
}

/// Presses the top of the panel on the right, which it shows first.
fn press_panel(rt: &mut Runtime<AppState>) {
    if !rt.state.panel_shown() && !rt.state.message_shown() {
        text_key(rt, "i");
        settle(rt);
        go_to_outline(rt);
    }
    let [x, y, w, _] = element_rect(rt, panel(rt));
    rt.pointer_down(x + w / 2.0, y + 3.0);
    rt.pointer_up(x + w / 2.0, y + 3.0);
    settle(rt);
}

fn assert_outline_has_it(rt: &Runtime<AppState>, when: &str) {
    assert!(rt.state.outline_has_keyboard(), "{when}");
    assert_eq!(ringed_panes(rt), [OUTLINE_KEY], "{when}");
}

/// The list has the ring, and `j` and `k` move in it.
fn assert_list_has_it(rt: &mut Runtime<AppState>, when: &str) {
    assert!(!rt.state.outline_has_keyboard(), "{when}");
    assert_eq!(rt.state.focused_pane(), FocusPane::Files, "{when}");
    assert_eq!(ringed_panes(rt), [NAV_PANE_KEY], "{when}");
    let at = |s: &AppState| -> (ListCursor, Option<String>, bool) {
        let heading = s.nav_cursor.is_some();
        (s.history.cursor.clone(), s.selected_path.clone(), heading)
    };
    let before = at(&rt.state);
    let moved = ["k", "j", "j"].into_iter().any(|step| {
        text_key(rt, step);
        settle(rt);
        at(&rt.state) != before
    });
    assert!(moved, "{when}: {before:?}");
}

#[test]
fn a_row_of_the_list_has_the_keys_however_the_outline_was_left() {
    let fx = long_file_fixture();
    for side in SIDES {
        for way in ["a line", "l", "Tab", "the panel"] {
            let mut rt = in_outline(&fx, side);
            match way {
                "a line" => {
                    let line = a_line(&rt);
                    click(&mut rt, &line);
                    settle(&mut rt);
                }
                "l" => key(&mut rt, Key::Text("l".into()), plain()),
                "Tab" => key(&mut rt, Key::Tab, plain()),
                _ => press_panel(&mut rt),
            }
            let left_for = match way {
                "the panel" => FocusPane::Inspector,
                _ => FocusPane::Diff,
            };
            let when = format!("side {side}, left by {way}");
            assert_eq!(rt.state.focused_pane(), left_for, "{when}");
            let row = a_row(&rt);
            click(&mut rt, &row);
            settle(&mut rt);
            assert_list_has_it(&mut rt, &when);
        }
    }
}

#[test]
fn the_filter_of_the_list_takes_the_keys_from_the_outline() {
    let fx = long_file_fixture();
    for side in SIDES {
        for from_panel in [false, true] {
            let when = format!("side {side}, from the panel: {from_panel}");
            let mut rt = in_outline(&fx, side);
            match from_panel {
                true => press_panel(&mut rt),
                false => key(&mut rt, Key::Text("l".into()), plain()),
            }
            text_key(&mut rt, "g");
            text_key(&mut rt, "F");
            settle(&mut rt);
            assert!(!rt.state.outline_has_keyboard(), "{when}");
            assert_eq!(ringed_panes(&rt), [NAV_PANE_KEY], "{when}");
            key(&mut rt, Key::Escape, plain());
            assert_list_has_it(&mut rt, &when);
        }
    }
}

#[test]
fn the_keys_that_walk_the_panes_find_the_list_and_the_outline_apart() {
    let fx = long_file_fixture();
    for side in SIDES {
        // `h` from the diff goes to the list.
        let mut rt = in_outline(&fx, side);
        key(&mut rt, Key::Text("l".into()), plain());
        key(&mut rt, Key::Text("h".into()), plain());
        assert_list_has_it(&mut rt, &format!("side {side}, `h`"));

        // `Tab` stops at each, forward and back.
        let mut rt = in_outline(&fx, side);
        press_panel(&mut rt);
        key(&mut rt, Key::Tab, plain());
        assert!(!rt.state.outline_has_keyboard(), "side {side}");
        assert_eq!(ringed_panes(&rt), [NAV_PANE_KEY], "side {side}");
        key(&mut rt, Key::Tab, plain());
        assert_outline_has_it(&rt, &format!("side {side}, `Tab`"));
        key(&mut rt, Key::Tab, plain());
        assert_eq!(rt.state.focused_pane(), FocusPane::Diff, "side {side}");
        key(&mut rt, Key::Tab, shift());
        assert_outline_has_it(&rt, &format!("side {side}, `Shift-Tab`"));
        key(&mut rt, Key::Tab, shift());
        assert_list_has_it(&mut rt, &format!("side {side}, `Shift-Tab` twice"));
    }
}

#[test]
fn a_list_that_was_hidden_from_the_outline_has_the_keys_when_it_is_pressed() {
    let fx = long_file_fixture();
    for side in SIDES {
        let mut rt = in_outline(&fx, side);
        key(&mut rt, Key::Text("b".into()), command());
        assert_eq!(rt.state.focused_pane(), FocusPane::Diff, "side {side}");
        key(&mut rt, Key::Text("b".into()), command());
        let row = a_row(&rt);
        click(&mut rt, &row);
        settle(&mut rt);
        assert_list_has_it(&mut rt, &format!("side {side}"));
    }
}

/// Another tab and what lies over the window are no way out: the Outline has the keys again.
#[test]
fn the_outline_has_the_keys_again_after_another_tab_or_a_dialog() {
    let fx = long_file_fixture();
    for side in SIDES {
        for other in ["1", "2", "3", "4"].into_iter().filter(|tab| *tab != side) {
            let mut rt = window_of(&fx, 1320.0);
            text_key(&mut rt, other);
            settle(&mut rt);
            if other != "1" {
                // The pane it is left in goes away with its tab.
                press_panel_of(&mut rt);
            }
            text_key(&mut rt, side);
            settle(&mut rt);
            go_to_outline(&mut rt);
            text_key(&mut rt, other);
            settle(&mut rt);
            assert!(!rt.state.outline_has_keyboard(), "{side} to {other}");
            text_key(&mut rt, side);
            settle(&mut rt);
            assert_outline_has_it(&rt, &format!("{side}, {other} and back"));
        }
        let mut rt = in_outline(&fx, side);
        key(&mut rt, Key::Text("k".into()), command());
        assert!(rt.state.dialog_open());
        key(&mut rt, Key::Escape, plain());
        assert!(!rt.state.dialog_open());
        assert_outline_has_it(&rt, &format!("{side}, the palette and back"));
    }
}

/// Puts the keyboard in the panel on the right of the side on screen.
fn press_panel_of(rt: &mut Runtime<AppState>) {
    press_panel(rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Inspector);
}
