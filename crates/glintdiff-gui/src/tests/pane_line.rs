//! The lines between the panes: what they look like, and what a drag, a double press and the
//! keys do to the panes beside them.

use std::sync::{Arc, Mutex};

use glintdiff_core::theme::Theme;
use rune::Key;

use super::changes::window_of;
use super::home::home_with_long_rows;
use super::*;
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
