//! The switch Split | Unified in the bar, wherever a diff is drawn.

use super::commits::{long_file_fixture, to_commits};
use super::*;
use crate::file_head::FileAct;
use crate::frame_ui::{PAGE_BAR_KEY, WindowTab};

const SWITCH: &str = "layout-switch";
const SPLIT: &str = "btn-layout-split";
const UNIFIED: &str = "btn-layout-unified";

/// A window on the changes of `fx`, `width` points wide.
fn window_of(fx: &Fixture, width: f32, config: glintdiff_core::config::AppConfig) -> Rt {
    let mut rt = Runtime::new(
        font_app(fx, config),
        view,
        (width, 820.0),
        Env::new(true, 2.0),
    );
    rt.on_key = Some(handle_key);
    rt.poll = Some(crate::poll_state);
    settle(&mut rt);
    rt
}

type Rt = Runtime<AppState>;

/// Exactly the one of the two that is drawn is marked, also for assistive technology.
fn marked(rt: &Rt, layout: DiffLayoutMode) {
    let drawn = rt.state.diff_rows().layout();
    assert_eq!(drawn, layout);
    let of = |key, name: &str, of: DiffLayoutMode| {
        let (role, said, states) = accessible(rt, key);
        assert_eq!((role.as_str(), said.as_str()), ("tab", name));
        let selected = states.iter().any(|state| state == "selected");
        assert_eq!(selected, of == layout, "{key}: {states:?}");
    };
    of(SPLIT, "Split", DiffLayoutMode::SideBySide);
    of(UNIFIED, "Unified", DiffLayoutMode::Unified);
}

fn is_off(rt: &Rt, key: &str) -> bool {
    let states = accessible(rt, key).2;
    states.iter().any(|state| state == "disabled")
}

#[test]
fn a_press_picks_the_layout_it_names_and_the_one_that_shows_is_marked() {
    use DiffLayoutMode::{SideBySide, Unified};
    let fx = create_fixture();
    let mut rt = window_of(&fx, 1320.0, Default::default());
    marked(&rt, SideBySide);
    let at = [SPLIT, UNIFIED].map(|key| element_rect(&rt, key));
    for (key, layout) in [
        (UNIFIED, Unified),
        // The one that shows stays.
        (UNIFIED, Unified),
        (SPLIT, SideBySide),
        (SPLIT, SideBySide),
    ] {
        click(&mut rt, key);
        settle(&mut rt);
        marked(&rt, layout);
        // Neither moves under the pointer.
        assert_eq!([SPLIT, UNIFIED].map(|key| element_rect(&rt, key)), at);
    }
    text_key(&mut rt, "s");
    settle(&mut rt);
    marked(&rt, Unified);
    text_key(&mut rt, "s");
    settle(&mut rt);
    marked(&rt, SideBySide);
    assert_eq!(help_of_key(&rt, UNIFIED).as_deref(), Some("Unified (s)"));

    // The keyboard: the arrows go through it, as through the sides, and Enter picks.
    rt.update(|_, tx| tx.focus_when_shown(SPLIT, true));
    settle(&mut rt);
    window_key(&mut rt, Key::Right, plain());
    assert_eq!(focused_element_path(&rt), element_path(&rt, UNIFIED));
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    marked(&rt, Unified);
}

/// Where nothing beside the diff can give Split its room it is off and says why, and what was
/// picked before stays. Unified can always be picked, also while it shows for want of room.
#[test]
fn without_room_split_is_off_and_says_why_and_the_pick_stays() {
    use DiffLayoutMode::{SideBySide, Unified};
    let fx = create_fixture();
    for pick in [SideBySide, Unified] {
        // A form is not put away for Split.
        let mut rt = window_of(&fx, 1000.0, Default::default());
        rt.update(move |s, _| {
            s.diff_layout = pick;
            s.nav_open = false;
        });
        settle(&mut rt);
        assert!(!is_off(&rt, SPLIT));
        rt.update(|s, _| s.open_hand_off());
        settle(&mut rt);
        marked(&rt, Unified);
        assert!(is_off(&rt, SPLIT) && !is_off(&rt, UNIFIED));
        let why = help_of_key(&rt, SPLIT).expect("it says why");
        assert_eq!(
            why,
            "Split has no room beside Hand off. Close it or widen the window."
        );
        click(&mut rt, SPLIT);
        settle(&mut rt);
        marked(&rt, Unified);
        assert_eq!(rt.state.status_message.as_deref(), Some(why.as_str()));
        assert_eq!(rt.state.diff_layout, pick);
        rt.update(|s, _| s.close_side_form());
        settle(&mut rt);
        marked(&rt, pick);

        rt.update(|s, _| s.open_hand_off());
        settle(&mut rt);
        click(&mut rt, UNIFIED);
        rt.update(|s, _| s.close_side_form());
        settle(&mut rt);
        marked(&rt, Unified);
    }
}

#[test]
fn it_is_there_wherever_a_diff_is_drawn() {
    let fx = long_file_fixture();
    let mut rt = window_of(&fx, 1320.0, Default::default());
    assert!(rt.find(SWITCH).is_some());
    to_commits(&mut rt);
    click(&mut rt, UNIFIED);
    settle(&mut rt);
    marked(&rt, DiffLayoutMode::Unified);
    // All files draws the text of a file, and its diff when that is asked for.
    text_key(&mut rt, "4");
    rt.update(|s, _| s.open_repo_file("src/long.rs", true));
    settle(&mut rt);
    assert!(rt.find(SWITCH).is_none(), "there is no diff");
    click(&mut rt, FileAct::Diff.key());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    marked(&rt, DiffLayoutMode::Unified);
    click(&mut rt, SPLIT);
    settle(&mut rt);
    marked(&rt, DiffLayoutMode::SideBySide);
}

/// The bar has room for the switch in every window, whatever shows beside the diff: both parts
/// are whole and in one line, and no control of the bar is alone on a line.
#[test]
fn the_bar_has_room_for_it_at_every_width() {
    bar_has_room(Default::default(), "usual");
}

#[test]
fn the_bar_has_room_for_it_with_large_text() {
    let mut large = glintdiff_core::config::AppConfig::default();
    large.ui.fonts.interface.size = 20.0;
    bar_has_room(large, "large");
}

fn bar_has_room(config: glintdiff_core::config::AppConfig, size: &str) {
    let fx = long_file_fixture();
    for width in [760, 860, 960, 1100, 1320] {
        let mut rt = window_of(&fx, width as f32, config.clone());
        for (names, list, panel) in [false, true]
            .into_iter()
            .flat_map(|names| [false, true].map(|list| (names, list)))
            .flat_map(|(names, list)| [false, true].map(|panel| (names, list, panel)))
        {
            for side in ["2", "3", "4"] {
                text_key(&mut rt, side);
                rt.update(|s, _| {
                    s.set_strip_for_scene(names);
                    s.nav_open = list;
                    s.inspector_open = panel;
                    if side == "4" {
                        s.open_repo_file("src/long.rs", false);
                    }
                });
                settle(&mut rt);
                let case =
                    format!("{size}, {width}, names {names}, list {list}, panel {panel}, {side}");
                check_bar(&rt, &case);
            }
        }
    }
}

fn check_bar(rt: &Rt, case: &str) {
    let bar = element_rect(rt, PAGE_BAR_KEY);
    let [split, unified] = [SPLIT, UNIFIED].map(|key| element_rect(rt, key));
    assert!((split[1] - unified[1]).abs() < 0.5, "{case}: on two lines");
    assert!(
        split[2] >= 30.0 && unified[2] >= split[2],
        "{case}: squeezed"
    );
    let controls: Vec<rune::ElementInfo> = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && matches!(e.role, "button" | "tab" | "link" | "slider"))
        .filter(|e| {
            let [x, y, _, _] = e.rect;
            x >= bar[0] && y >= bar[1] && x < bar[0] + bar[2] && y < bar[1] + bar[3]
        })
        .collect();
    let middle = |e: &rune::ElementInfo| e.rect[1] + e.rect[3] / 2.0;
    for one in &controls {
        let [x, _, w, _] = one.rect;
        assert!(
            x + w <= bar[0] + bar[2] + 0.5 && (one.visible[2] - w).abs() < 0.6,
            "{case}: {:?} is cut off",
            one.key
        );
        for other in &controls {
            let apart = other.rect[0] >= x + w - 0.5 || x >= other.rect[0] + other.rect[2] - 0.5;
            let same = one.key == other.key;
            let on_line = (middle(one) - middle(other)).abs() < 8.0;
            assert!(
                same || apart || !on_line,
                "{case}: {:?} is over {:?}",
                one.key,
                other.key
            );
        }
    }
    // At the usual size the bar has two lines at most.
    let mut lines: Vec<f32> = controls.iter().map(middle).collect();
    lines.sort_by(f32::total_cmp);
    lines.dedup_by(|a, b| (*a - *b).abs() < 8.0);
    assert!(
        lines.len() <= 2 || case.starts_with("large"),
        "{case}: {lines:?}"
    );
    // The switch has the whitespace button beside it.
    let beside = element_rect(rt, "btn-ws");
    assert!(
        (beside[1] + beside[3] / 2.0 - split[1] - split[3] / 2.0).abs() < 4.0,
        "{case}: one of them is alone"
    );
}

/// The button says what it does and is lit while it does it, wherever a diff is drawn.
#[test]
fn hide_whitespace_says_what_it_does_and_is_lit_while_it_does() {
    let fx = create_fixture();
    let mut rt = window_of(&fx, 1320.0, Default::default());
    for hides in [false, true, false] {
        assert_eq!(rt.state.diff_opts.ignore_whitespace, hides);
        let (role, name, states) = accessible(&rt, "btn-ws");
        assert_eq!(
            (role.as_str(), name.as_str()),
            ("button", "Hide whitespace")
        );
        let lit = states.iter().any(|state| state == "checked");
        assert_eq!(lit, hides, "{states:?}");
        assert_eq!(
            help_of_key(&rt, "btn-ws").as_deref(),
            Some("Hide changes that are only whitespace (w)")
        );
        click(&mut rt, "btn-ws");
        settle(&mut rt);
    }
}
