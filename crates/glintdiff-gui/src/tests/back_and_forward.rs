//! Back and forward, in the title bar beside the tabs.

use super::changes::window_of;
use super::strip::resize;
use super::*;
use crate::frame_ui::{BACK_KEY, CODE_TAB_KEY, FORWARD_KEY, NAME_BUTTON_KEY, WindowTab};

type Rt = Runtime<AppState>;
const OTHER: &str = "tests/pricing_test.rs";

/// Goes from a line of one file to another file, as a jump does.
fn jump(rt: &mut Rt) {
    rt.update(|s, _| s.select_file(PRICING));
    settle(rt);
    rt.update(|s, tx| s.navigate_to_target(OTHER.into(), 1, DiffSide::New, true, Some(tx)));
    settle(rt);
    assert_eq!(rt.state.shown_path(), Some(OTHER));
    assert!(rt.state.jump_history.can_go_back());
}

fn is_dimmed(rt: &Rt, key: &str) -> bool {
    let states = accessible(rt, key).2;
    states.iter().any(|state| state == "disabled")
}

/// Where everything in the title bar is.
fn places(rt: &Rt) -> Vec<[f32; 4]> {
    let mut keys = vec![NAME_BUTTON_KEY, BACK_KEY, FORWARD_KEY];
    keys.extend([WindowTab::Overview.key(), CODE_TAB_KEY, "btn-palette"]);
    keys.iter().map(|key| element_rect(rt, key)).collect()
}

#[test]
fn they_stand_left_of_the_tabs_and_nothing_moves_when_they_light_up() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    for (key, name, help) in [
        (BACK_KEY, "Back", "Where you were before (Ctrl+O)"),
        (FORWARD_KEY, "Forward", "Forward again (Ctrl+I)"),
    ] {
        let (role, said, _) = accessible(&rt, key);
        assert_eq!((role.as_str(), said.as_str()), ("button", name));
        assert_eq!(help_of_key(&rt, key).as_deref(), Some(help));
        assert!(is_dimmed(&rt, key));
    }
    let at = places(&rt);
    assert!(at[0][0] + at[0][2] <= at[1][0], "right of the name");
    assert!(at[1][0] + at[1][2] <= at[2][0] + 0.5 && at[2][0] + at[2][2] <= at[3][0]);
    assert!(at[3][0] - at[2][0] - at[2][2] < 12.0, "beside Overview");

    jump(&mut rt);
    assert!(!is_dimmed(&rt, BACK_KEY) && is_dimmed(&rt, FORWARD_KEY));
    assert_eq!(places(&rt), at);
    click(&mut rt, BACK_KEY);
    settle(&mut rt);
    assert_eq!(rt.state.shown_path(), Some(PRICING));
    assert!(is_dimmed(&rt, BACK_KEY) && !is_dimmed(&rt, FORWARD_KEY));
    assert_eq!(places(&rt), at);
    click(&mut rt, FORWARD_KEY);
    settle(&mut rt);
    assert_eq!(rt.state.shown_path(), Some(OTHER));
    assert_eq!(places(&rt), at);
}

#[test]
fn on_overview_they_lead_into_code() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    jump(&mut rt);
    text_key(&mut rt, "1");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Overview);
    click(&mut rt, BACK_KEY);
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some(PRICING));
}

/// They are there with room for the whole name, and never at its cost: it is as wide as it was
/// without them.
#[test]
fn they_go_before_the_name_is_cut() {
    let fx = create_fixture();
    let name = "feature/a-branch-with-quite-a-long-name-of-its-own";
    super::changes::git_in(&fx.config.repo_path, &["checkout", "-qb", name]);
    let mut rt = window_of(&fx);
    rt.update(|s, _| s.set_strip_for_scene(false));
    let whole = {
        resize(&mut rt, 1500.0);
        element_rect(&rt, NAME_BUTTON_KEY)[2]
    };
    let (mut with, mut without) = (0, 0);
    for width in (760..1100).step_by(10) {
        resize(&mut rt, width as f32);
        let now = element_rect(&rt, NAME_BUTTON_KEY);
        if rt.find(BACK_KEY).is_some() {
            with += 1;
            assert!((now[2] - whole).abs() < 1.0, "{width}: {now:?} of {whole}");
        } else {
            without += 1;
            // Not taken away without need: both and their gaps had no room beside the whole name.
            let palette = element_rect(&rt, "btn-palette")[0];
            let code = element_rect(&rt, CODE_TAB_KEY);
            let free = palette - code[0] - code[2] - (whole - now[2]);
            assert!(free < 94.0, "{width}: {free} left");
        }
    }
    assert!(with > 0 && without > 0, "{with} with, {without} without");
}

/// The palette has both for a window without the room, each only while it leads somewhere.
#[test]
fn the_palette_lists_them_while_there_is_somewhere_to_go() {
    const BACK: &str = "Back to Where You Were";
    const FORWARD: &str = "Forward Again";
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    let listed = |rt: &Rt| {
        let rows = rt.state.palette_rows();
        let has = |label: &str| rows.entries().iter().any(|entry| entry.label == label);
        (has(BACK), has(FORWARD))
    };
    let choose = |rt: &mut Rt, label: &str| {
        rt.update(|s, _| {
            let rows = s.palette_rows();
            let mut entries = rows.entries().iter();
            let entry = entries.find(|entry| entry.label == label).expect(label);
            assert!(entry.hint.is_some(), "with its key");
            s.execute_palette_action(entry.action.clone());
        });
        settle(rt);
    };
    assert_eq!(listed(&rt), (false, false));
    jump(&mut rt);
    assert_eq!(listed(&rt), (true, false));
    choose(&mut rt, BACK);
    assert_eq!(rt.state.shown_path(), Some(PRICING));
    assert_eq!(listed(&rt), (false, true));
    choose(&mut rt, FORWARD);
    assert_eq!(rt.state.shown_path(), Some(OTHER));
    assert_eq!(listed(&rt), (true, false));
}
