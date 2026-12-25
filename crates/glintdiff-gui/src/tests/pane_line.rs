//! The lines between the panes: what they look like, and what a drag, a double press and the
//! keys do to the panes beside them.

use std::sync::{Arc, Mutex};

use glintdiff_core::theme::Theme;
use rune::Key;

use super::changes::window_of;
use super::home::home_with_long_rows;
use super::*;
use crate::MIN_NAV_WIDTH;
use crate::focus_ui::{MAIN_PANE_KEY, NAV_PANE_KEY, SIDE_PANEL_KEY};
use crate::frame_ui::{MIN_MAIN_WIDTH, SPLITTER_WIDTH, WindowTab};
use crate::home_detail_ui::HOME_DETAIL_SCROLL_KEY;
use crate::home_ui::{HOME_LIST_KEY, HOME_ROWS_KEY};
use crate::pane_line::PaneLine;
use crate::theme::GuiTheme;

fn alt() -> Mods {
    Mods {
        alt: true,
        ..Mods::default()
    }
}

/// Drags `line` by `dx` in two moves and looks at the window before the button is let go of.
fn drag_line(rt: &mut Runtime<AppState>, line: PaneLine, dx: f32) {
    let (x, y) = rt.find(line.key()).expect("the line");
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    for part in [0.5, 1.0] {
        rt.pointer_move(x + dx * part, y);
        rt.frame(1.0 / 60.0);
    }
}

fn let_go(rt: &mut Runtime<AppState>, line: PaneLine) {
    let (x, y) = rt.find(line.key()).expect("the line");
    rt.pointer_up(x, y);
    settle(rt);
}

fn width(rt: &Runtime<AppState>, key: &str) -> f32 {
    element_rect(rt, key)[2]
}

#[test]
fn a_line_between_panes_is_seen_in_every_built_in_theme() {
    // The channels of a Rune colour are linear light already.
    let light = |c: rune::Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b + 0.05;
    let contrast = |a, b| {
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    };
    for id in glintdiff_core::theme::BUILTIN_THEME_IDS {
        let theme = GuiTheme::from_core(&Theme::builtin(id).unwrap());
        let at_rest = contrast(theme.pane_line, theme.bg);
        assert!(at_rest >= 3.0, "{}: {at_rest}", theme.id);
        assert_ne!(theme.pane_line, theme.accent, "{}", theme.id);
    }
}

/// The line is all there is between two panes: neither has an edge of its own beside it.
#[test]
fn a_pane_has_no_second_line_beside_the_one_that_resizes_it() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    let edges = |rt: &Runtime<AppState>, what: &str, keys: &[&str]| {
        for key in keys {
            let pane = rt.elements().into_iter();
            let mut pane = pane.filter(|e| !e.exiting && e.key.as_deref() == Some(*key));
            let pane = pane.next().unwrap_or_else(|| panic!("{what}: {key}"));
            assert_eq!(pane.border_color, None, "{what}: {key}");
        }
    };
    let beside = [NAV_PANE_KEY, SIDE_PANEL_KEY];
    rt.update(|s, _| {
        s.show_tab(WindowTab::Changes, None);
        s.show_inspector_tab(InspectorTab::Comments);
    });
    settle(&mut rt);
    edges(&rt, "Changes", &beside);
    rt.update(|s, _| s.open_hand_off());
    settle(&mut rt);
    edges(&rt, "Hand off", &beside);
    rt.update(|s, _| s.show_tab(WindowTab::Code, None));
    settle(&mut rt);
    edges(&rt, "Code", &beside);
    rt.update(|s, _| s.show_tab(WindowTab::History, None));
    settle(&mut rt);
    edges(&rt, "History", &[NAV_PANE_KEY]);
}

#[test]
fn a_drag_a_double_press_and_the_keys_resize_the_panes_of_a_review() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    rt.update(|s, _| s.inspector_open = true);
    settle(&mut rt);

    for (line, pane, side) in [
        (PaneLine::List, NAV_PANE_KEY, 1.0),
        (PaneLine::Panel, SIDE_PANEL_KEY, -1.0),
    ] {
        // The strip that takes the pointer is wider than a line, and lies over neither pane.
        let [x, _, w, _] = element_rect(&rt, line.key());
        assert_eq!(w, SPLITTER_WIDTH);
        let beside = element_rect(&rt, pane);
        let touches = if side > 0.0 {
            beside[0] + beside[2]
        } else {
            beside[0] - w
        };
        assert!((touches - x).abs() < 0.5, "{line:?}: {touches} and {x}");

        let before = width(&rt, pane);
        drag_line(&mut rt, line, side * 60.0);
        assert!((width(&rt, pane) - before - 60.0).abs() < 1.0, "{line:?}");
        let_go(&mut rt, line);

        let (x, y) = rt.find(line.key()).unwrap();
        for _ in 0..2 {
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        }
        settle(&mut rt);
        assert!((width(&rt, pane) - before).abs() < 1.0, "{line:?} is back");

        // The line goes where the arrow points, whichever pane is beside it.
        let focus = if side > 0.0 {
            FocusPane::Files
        } else {
            FocusPane::Inspector
        };
        rt.update(move |s, tx| s.focus_pane(focus, tx));
        settle(&mut rt);
        let at = element_rect(&rt, line.key())[0];
        window_key(&mut rt, Key::Right, alt());
        settle(&mut rt);
        assert!(element_rect(&rt, line.key())[0] > at + 10.0, "{line:?}");
        window_key(&mut rt, Key::Left, alt());
        settle(&mut rt);
        assert!((element_rect(&rt, line.key())[0] - at).abs() < 1.0);
    }

    // The arrows alone, on the line itself, for whoever reaches it another way.
    rt.update(|_, tx| tx.focus(PaneLine::List.key(), true));
    settle(&mut rt);
    let before = width(&rt, NAV_PANE_KEY);
    window_key(&mut rt, Key::Right, plain());
    settle(&mut rt);
    assert!(width(&rt, NAV_PANE_KEY) > before + 10.0);
    let (role, name, _) = accessible(&rt, PaneLine::List.key());
    assert_eq!(name, "Width of the list", "{role}");
}

#[test]
fn a_dragged_line_stops_before_a_pane_folds_away() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    rt.update(|s, _| s.inspector_open = true);
    rt.viewport = (1100.0, 820.0);
    settle(&mut rt);
    assert!(rt.state.list_shown() && rt.state.panel_shown());
    for (line, dx) in [(PaneLine::List, 500.0), (PaneLine::Panel, -500.0)] {
        drag_line(&mut rt, line, dx);
        assert!(rt.state.list_shown() && rt.state.panel_shown(), "{line:?}");
        let main = width(&rt, MAIN_PANE_KEY);
        assert!(main >= MIN_MAIN_WIDTH - 0.5, "{line:?}: {main}");
        let_go(&mut rt, line);
    }
}

/// The window in which the list has to give way to the panel.
fn narrowed(fx: &Fixture) -> Runtime<AppState> {
    let mut rt = window_of(fx);
    rt.update(|s, _| {
        s.set_strip_for_scene(false);
        s.nav_width = 380.0;
        s.inspector_open = true;
    });
    rt.viewport = (950.0, 820.0);
    settle(&mut rt);
    let list = width(&rt, NAV_PANE_KEY);
    assert!(list > MIN_NAV_WIDTH && list < 380.0, "{list}");
    rt
}

/// The list gives the panel its room, by the line as when the panel opened: what was dragged
/// away comes back, and more, until the list has its least width.
#[test]
fn a_panel_beside_a_narrowed_list_gets_wider_again() {
    let fx = create_fixture();
    let mut rt = narrowed(&fx);
    let line = PaneLine::Panel;
    let before = width(&rt, SIDE_PANEL_KEY);
    drag_line(&mut rt, line, 30.0);
    let_go(&mut rt, line);
    assert!((width(&rt, SIDE_PANEL_KEY) - before + 30.0).abs() < 1.0);
    drag_line(&mut rt, line, -30.0);
    let_go(&mut rt, line);
    assert!((width(&rt, SIDE_PANEL_KEY) - before).abs() < 1.0);

    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    settle(&mut rt);
    window_key(&mut rt, Key::Left, alt());
    settle(&mut rt);
    assert!(width(&rt, SIDE_PANEL_KEY) > before + 10.0);

    drag_line(&mut rt, line, -500.0);
    let_go(&mut rt, line);
    assert!(rt.state.list_shown() && rt.state.panel_shown());
    assert!((width(&rt, NAV_PANE_KEY) - MIN_NAV_WIDTH).abs() < 1.0);
    assert!(width(&rt, MAIN_PANE_KEY) >= MIN_MAIN_WIDTH - 0.5);
    // Only what is shown gave way.
    assert_eq!(rt.state.nav_width, 380.0);
}

/// Neither a press on a line, nor a drag that was called off, nor a key that cannot move it
/// makes the width a narrow window left the pane the one the reader gave it.
#[test]
fn only_a_line_that_moved_changes_the_width_of_its_pane() {
    let fx = create_fixture();
    let mut rt = narrowed(&fx);
    let (list, panel) = (rt.state.nav_width, rt.state.inspector_width);
    for line in [PaneLine::List, PaneLine::Panel] {
        let (x, y) = rt.find(line.key()).expect("the line");
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        // A hand is never quite still.
        rt.pointer_move(x - 1.0, y);
        rt.frame(1.0 / 60.0);
        let_go(&mut rt, line);
        assert_eq!(
            (rt.state.nav_width, rt.state.inspector_width),
            (list, panel)
        );

        drag_line(
            &mut rt,
            line,
            if line == PaneLine::List { -40.0 } else { 20.0 },
        );
        assert_ne!(
            (rt.state.nav_width, rt.state.inspector_width),
            (list, panel)
        );
        window_key(&mut rt, Key::Escape, plain());
        let_go(&mut rt, line);
        assert_eq!(
            (rt.state.nav_width, rt.state.inspector_width),
            (list, panel)
        );
    }
    // There is no room to the right.
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    settle(&mut rt);
    window_key(&mut rt, Key::Right, alt());
    settle(&mut rt);
    assert_eq!(rt.state.nav_width, list);

    // The same with a height, which is the usual share until the reader chose one.
    rt.viewport = (1320.0, 820.0);
    rt.update(|_, _| ());
    settle(&mut rt);
    assert!((width(&rt, NAV_PANE_KEY) - 380.0).abs() < 1.0);
    let (x, y) = rt.find(PaneLine::Outline.key()).expect("the line");
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    let_go(&mut rt, PaneLine::Outline);
    assert_eq!(rt.state.outline.height, None);
}

#[test]
fn the_details_on_home_are_resized_and_stay_so() {
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_with_long_rows(home.path(), &fx, &calls);
    window_key(&mut rt, Key::Text("Q".into()), shift());
    settle(&mut rt);
    let line = PaneLine::HomeDetails;
    let start = width(&rt, HOME_DETAIL_SCROLL_KEY);

    // Both scroll views are somewhere in the middle, and stay there.
    rt.update(|s, tx| {
        let at = s.queue.rows().len() / 2;
        s.select_home_row(at);
        tx.scroll_to_y(HOME_ROWS_KEY, 400.0);
    });
    settle(&mut rt);
    let rows_at = rt
        .scroll_offset_f64(HOME_ROWS_KEY)
        .expect("the rows scroll");
    drag_line(&mut rt, line, -80.0);
    assert!((width(&rt, HOME_DETAIL_SCROLL_KEY) - start - 80.0).abs() < 1.0);
    assert_eq!(rt.scroll_offset_f64(HOME_ROWS_KEY), Some(rows_at));
    let_go(&mut rt, line);
    assert_eq!(rt.scroll_offset_f64(HOME_ROWS_KEY), Some(rows_at));

    // It is kept while Home is away.
    window_key(&mut rt, Key::Text("Q".into()), shift());
    settle(&mut rt);
    window_key(&mut rt, Key::Text("Q".into()), shift());
    settle(&mut rt);
    assert!((width(&rt, HOME_DETAIL_SCROLL_KEY) - start - 80.0).abs() < 1.0);

    // Neither side gets too narrow to be read.
    for dx in [-2000.0, 2000.0] {
        drag_line(&mut rt, line, dx);
        for pane in [HOME_LIST_KEY, HOME_DETAIL_SCROLL_KEY] {
            assert!(width(&rt, pane) >= 295.0, "{pane}: {}", width(&rt, pane));
        }
        let_go(&mut rt, line);
    }

    // The keys, which do not go to the review underneath.
    let before = width(&rt, HOME_DETAIL_SCROLL_KEY);
    let list = rt.state.nav_width;
    window_key(&mut rt, Key::Left, alt());
    settle(&mut rt);
    assert!(width(&rt, HOME_DETAIL_SCROLL_KEY) > before + 10.0);
    assert_eq!(rt.state.nav_width, list);

    // In a narrow window the rows and the details take turns: there is no line.
    rt.viewport = (760.0, 820.0);
    settle(&mut rt);
    assert!(rt.find(line.key()).is_none());
}

/// A message that was narrowed until the list came out beside it gets its width back, by the
/// line and by the keys, and the list goes away again as it was.
#[test]
fn a_message_narrowed_until_the_list_appears_gets_its_width_back() {
    use crate::commits_ui::COMMIT_WIDTH;

    let fx = create_fixture();
    let mut rt = commits::window_of(&fx, 950.0);
    rt.update(|s, _| {
        s.set_strip_for_scene(false);
        s.toggle_commit_message();
    });
    settle(&mut rt);
    let line = PaneLine::Commit;
    let shown = |rt: &Runtime<AppState>| {
        // The pointer is not on a whole point.
        (
            rt.state.list_shown(),
            rt.state.pane_line_width(line).round(),
        )
    };
    assert_eq!(shown(&rt), (false, COMMIT_WIDTH));

    // In one drag, there and back.
    let (x, y) = rt.find(line.key()).expect("the line");
    drag_line(&mut rt, line, 60.0);
    assert!(rt.state.list_shown());
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    let_go(&mut rt, line);
    assert_eq!(shown(&rt), (false, COMMIT_WIDTH));

    // In two.
    drag_line(&mut rt, line, 60.0);
    let_go(&mut rt, line);
    assert!(rt.state.list_shown());
    drag_line(&mut rt, line, -60.0);
    let_go(&mut rt, line);
    assert_eq!(shown(&rt), (false, COMMIT_WIDTH));

    // And with the keys.
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    for (key, list) in [(Key::Right, true), (Key::Left, false)] {
        for _ in 0..2 {
            window_key(&mut rt, key.clone(), alt());
        }
        settle(&mut rt);
        assert_eq!(rt.state.list_shown(), list, "{key:?}");
    }
    assert_eq!(shown(&rt), (false, COMMIT_WIDTH));
}
