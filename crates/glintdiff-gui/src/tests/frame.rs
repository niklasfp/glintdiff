//! The window's frame: the tabs and what each keeps, `\` between Changes and Code, and the
//! frame in a narrow window and from the keyboard.

use super::*;
use crate::frame_ui::WindowTab;
use crate::preview::{DIFF_SCROLL_KEY, SOURCE_SCROLL_KEY};

const QUIET: &str = "src/quiet.rs";
const GONE: &str = "src/gone.rs";

/// A branch that takes three lines out of a long file (its lines 100 to 102), changes another
/// (the old line 200) and deletes a file, beside a long file it leaves alone.
fn crossing_fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=Reviewer"])
            .args(["-c", "user.email=reviewer@example.com"])
            .args(args)
            .current_dir(&repo)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}");
    };
    let line = |i: u32| format!("pub const LINE_{i}: u32 = {i};\n");
    let long: String = (1..=400).map(line).collect();
    let changed: String = (1..=400)
        .filter(|i| !(100..=102).contains(i))
        .map(|i| {
            if i == 200 {
                "pub const CHANGED: u32 = 0;\n".to_string()
            } else {
                line(i)
            }
        })
        .collect();
    git(&["init", "-b", "main"]);
    std::fs::write(repo.join(PRICING), &long).unwrap();
    std::fs::write(repo.join(QUIET), &long).unwrap();
    std::fs::write(repo.join(GONE), "pub fn gone() {}\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);
    git(&["checkout", "-b", "feat/crossing"]);
    std::fs::write(repo.join(PRICING), changed).unwrap();
    std::fs::remove_file(repo.join(GONE)).unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "feat: cross"]);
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

/// A window on `path` of the crossing fixture in Changes, its cursor on `line` of `side` and
/// the pane scrolled a little past where that left it.
fn changes_at(fx: &Fixture, path: &'static str, side: DiffSide, line: u32) -> Runtime<AppState> {
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    rt.update(move |s, tx| s.navigate_to_target(path.into(), line, side, false, Some(tx)));
    settle(&mut rt);
    let [x, y] = rect_center(element_rect(&rt, DIFF_SCROLL_KEY));
    rt.wheel(x, y, 23.0);
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.cursor_line(), Some((side, line)));
    rt
}

type Reading = (String, Option<(DiffSide, u32)>, Option<(String, f64)>);

fn reading(rt: &Runtime<AppState>) -> Reading {
    let place = rt.state.main_place().expect("a file is in the pane");
    (place.path.clone(), rt.state.cursor_line(), place.top)
}

/// Presses `\` and checks where it leads: the tab, the file and the line, with the line in the
/// pane.
fn cross(rt: &mut Runtime<AppState>, tab: WindowTab, path: &str, line: u32) {
    text_key(rt, "\\");
    settle(rt);
    assert_eq!(rt.state.tab(), tab);
    assert_eq!(rt.state.shown_path(), Some(path));
    assert_eq!(rt.state.cursor_line().map(|(_, line)| line), Some(line));
    let (scroll, row) = match rt.state.main_view_mode {
        MainViewMode::Source => (SOURCE_SCROLL_KEY, rt.state.source_line_key(line)),
        MainViewMode::Diff => (DIFF_SCROLL_KEY, rt.state.diff_line_key(DiffSide::New, line)),
    };
    let [_, top, _, height] = element_rect(rt, scroll);
    let [_, y, _, _] = element_rect(rt, &row);
    assert!(
        y >= top - 1.0 && y < top + height,
        "line {line} is out of view"
    );
}

#[test]
fn backslash_keeps_the_line_of_a_changed_file_and_goes_back_to_the_same_place() {
    let fx = crossing_fixture();
    // The old line 200 is line 197 now.
    let mut rt = changes_at(&fx, PRICING, DiffSide::New, 197);
    let before = reading(&rt);
    cross(&mut rt, WindowTab::Code, PRICING, 197);
    cross(&mut rt, WindowTab::Changes, PRICING, 197);
    assert_eq!(reading(&rt), before);

    // Once the reader has moved, `\` goes to where they are now, also to a line the diff had
    // left out.
    cross(&mut rt, WindowTab::Code, PRICING, 197);
    rt.update(|s, tx| s.navigate_to_target(PRICING.into(), 320, DiffSide::New, true, Some(tx)));
    settle(&mut rt);
    cross(&mut rt, WindowTab::Changes, PRICING, 320);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Diff);
}

#[test]
fn backslash_from_a_deleted_line_goes_to_what_took_its_place_and_back() {
    let fx = crossing_fixture();
    let mut rt = changes_at(&fx, PRICING, DiffSide::Old, 101);
    let before = reading(&rt);
    // Lines 100 to 102 are gone: the old line 103 stands at 100.
    cross(&mut rt, WindowTab::Code, PRICING, 100);
    text_key(&mut rt, "\\");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(reading(&rt), before, "back on the deleted line");
}

#[test]
fn backslash_keeps_the_line_of_a_file_the_review_does_not_change() {
    let fx = crossing_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    text_key(&mut rt, "3");
    settle(&mut rt);
    rt.update(|s, tx| s.navigate_to_target(QUIET.into(), 250, DiffSide::New, true, Some(tx)));
    settle(&mut rt);
    let before = reading(&rt);
    cross(&mut rt, WindowTab::Changes, QUIET, 250);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Source);
    cross(&mut rt, WindowTab::Code, QUIET, 250);
    assert_eq!(reading(&rt), before);
}

#[test]
fn backslash_on_a_deleted_file_stays_and_says_why() {
    let fx = crossing_fixture();
    let mut rt = changes_at(&fx, GONE, DiffSide::Old, 1);
    text_key(&mut rt, "\\");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some(GONE));
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.contains("was deleted"), "{said}");
}

#[test]
fn each_tab_keeps_its_own_file_line_and_scroll_position() {
    let fx = crossing_fixture();
    let mut rt = changes_at(&fx, PRICING, DiffSide::New, 197);
    let changes = reading(&rt);
    text_key(&mut rt, "3");
    settle(&mut rt);
    rt.update(|s, tx| s.navigate_to_target(QUIET.into(), 300, DiffSide::New, true, Some(tx)));
    settle(&mut rt);
    let [x, y] = rect_center(element_rect(&rt, SOURCE_SCROLL_KEY));
    rt.wheel(x, y, -41.0);
    settle(&mut rt);
    let code = reading(&rt);
    for others in [["1", "4"], ["4", "1"]] {
        for (digit, place) in [("2", &changes), ("3", &code)] {
            for other in others {
                text_key(&mut rt, other);
                settle(&mut rt);
            }
            text_key(&mut rt, digit);
            settle(&mut rt);
            assert_eq!(&reading(&rt), place, "{digit} after {others:?}");
        }
    }
}

#[test]
fn a_narrow_window_keeps_every_button_of_the_file_whole() {
    let fx = crossing_fixture();
    let mut rt = Runtime::new(
        AppState::from_config(fx.config.clone(), false),
        view,
        (760.0, 700.0),
        Env::new(true, 2.0),
    );
    rt.on_key = Some(handle_key);
    rt.frame(0.0);
    rt.update(|s, _| s.select_file(PRICING));
    settle(&mut rt);
    for (tab, header) in [("2", "diff-file-header"), ("\\", "source-file-header")] {
        text_key(&mut rt, tab);
        settle(&mut rt);
        // With the list beside the file, and with the side panel in its place.
        for panel in [false, true] {
            rt.update(|s, _| s.inspector_open = panel);
            settle(&mut rt);
            let [x, y, w, h] = element_rect(&rt, header);
            let buttons: Vec<_> = rt
                .elements()
                .into_iter()
                .filter(|e| e.role == "button" && e.key.is_some())
                .filter(|e| {
                    e.rect[1] >= y && e.rect[1] < y + h && e.rect[0] >= x && e.rect[0] < x + w
                })
                .collect();
            assert!(buttons.len() >= 2, "{header}: {}", buttons.len());
            for button in buttons {
                assert!(
                    (button.visible[2] - button.rect[2]).abs() < 0.6
                        && button.rect[0] + button.rect[2] <= x + w + 0.6,
                    "{header}, panel {panel}: {:?} is cut to {:?} of {:?}",
                    button.key,
                    button.visible,
                    button.rect
                );
            }
        }
    }
}

#[test]
fn a_narrow_window_folds_the_file_list_and_b_brings_it_back() {
    let fx = crossing_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = true;
    let mut rt = Runtime::new(state, view, (760.0, 700.0), Env::new(true, 2.0));
    rt.on_key = Some(handle_key);
    rt.frame(0.0);
    settle(&mut rt);
    let shown = |rt: &Runtime<AppState>| {
        let panes = rt.state.panes();
        (panes.list.is_some(), panes.panel.is_some())
    };
    assert_eq!(shown(&rt), (false, true));
    text_key(&mut rt, "b");
    settle(&mut rt);
    assert_eq!(shown(&rt), (true, false));
    text_key(&mut rt, "b");
    settle(&mut rt);
    assert_eq!(shown(&rt), (false, true));
}

#[test]
fn a_narrow_window_wraps_the_message_of_a_commit() {
    let (_fx, mut state) = commits_inspector_state();
    let mut detail = state.history.inspector.take().expect("a commit").detail;
    detail.message = format!(
        "feat: cross\n\nshort\n{}",
        "a long line of words ".repeat(8)
    );
    state.history.inspector = Some(crate::history_ui::CommitInspector::new(detail));
    let mut rt = Runtime::new(state, view, (760.0, 700.0), Env::new(true, 2.0));
    rt.on_key = Some(handle_key);
    rt.frame(0.0);
    settle(&mut rt);
    let rows = &rt.state.history.inspector.as_ref().expect("a commit").rows;
    let height = |starts: &str| {
        let index = rows
            .iter()
            .position(|row| {
                matches!(row, crate::history_ui::InspectorRow::Text(text) if text.starts_with(starts))
            })
            .expect("a line of the message");
        element_rect(&rt, &format!("commit-line-{index}"))[3]
    };
    let (short, long) = (height("short"), height("a long line"));
    assert!(long > short * 1.8, "{long} beside {short}");
}

#[test]
fn the_tabs_and_the_strip_have_names_roles_and_a_press_from_the_keyboard() {
    let fx = crossing_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.sample_items_for_scene();
    let mut rt = window_runtime(state);
    settle(&mut rt);
    for tab in WindowTab::ALL {
        let (role, name, _) = accessible(&rt, tab.key());
        assert_eq!(role, "tab");
        assert!(name.contains(tab.label()), "{name}");
    }
    let mut keys = vec![
        "btn-start-page".to_string(),
        "btn-settings".to_string(),
        "titlebar-name".to_string(),
    ];
    keys.extend(
        rt.state
            .open_items
            .items()
            .iter()
            .map(|item| crate::strip_ui::open_item_key(item.id)),
    );
    for key in keys {
        let (role, name, _) = accessible(&rt, &key);
        assert_eq!(role, "button", "{key}");
        assert!(!name.trim().is_empty(), "{key} has no name");
    }

    // Each takes the keyboard, and Enter presses it.
    for tab in [WindowTab::Code, WindowTab::Overview, WindowTab::Changes] {
        rt.update(move |_, tx| tx.focus_when_shown(tab.key(), true));
        frames(&mut rt);
        assert_eq!(
            focused_element_path(&rt),
            element_path(&rt, tab.key()),
            "{tab:?}"
        );
        window_key(&mut rt, Key::Enter, plain());
        settle(&mut rt);
        assert_eq!(rt.state.tab(), tab);
    }
    rt.update(|_, tx| tx.focus_when_shown("btn-start-page", true));
    frames(&mut rt);
    window_key(&mut rt, Key::Enter, plain());
    assert!(rt.state.start_page_open);
}
