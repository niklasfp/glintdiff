//! What the main pane of Changes and Code does when the list and the panel leave it little
//! room: the layout of the diff and the path above it.

use super::open_items::{read_at, reading};
use super::*;
use crate::changes_ui::COMMENTS_BUTTON_KEY;
use crate::preview::{DIFF_SCROLL_KEY, SOURCE_SCROLL_KEY};
use crate::views::{FILE_PATH_COLUMN_KEY, FILE_PATH_KEY};

const SPLIT: DiffLayoutMode = DiffLayoutMode::SideBySide;
const UNIFIED: DiffLayoutMode = DiffLayoutMode::Unified;

fn layout_drawn(rt: &Runtime<AppState>) -> DiffLayoutMode {
    rt.state.diff_rows().layout()
}

/// How far below the top of the pane line `line` of the new file is drawn.
fn height_of(rt: &Runtime<AppState>, line: u32) -> f32 {
    let key = crate::diff_line_element_key(layout_drawn(rt), DiffSide::New, line);
    element_rect(rt, &key)[1] - element_rect(rt, DIFF_SCROLL_KEY)[1]
}

#[test]
fn a_diff_without_room_for_two_sides_is_unified_and_keeps_its_place() {
    // Every line was changed: its old and its new text share a row in Split and have one each
    // in Unified, so the line is at another height there.
    let fx = create_fixture();
    let file = fx.config.repo_path.join(PRICING);
    let text =
        |of: &str| -> String { (0..400).map(|n| format!("let {of}_{n} = {n};\n")).collect() };
    std::fs::write(&file, text("old")).unwrap();
    super::changes::git_in(&fx.config.repo_path, &["add", "-A"]);
    super::changes::git_in(&fx.config.repo_path, &["commit", "-qm", "long"]);
    super::changes::git_in(&fx.config.repo_path, &["branch", "-f", "main"]);
    std::fs::write(&file, text("new")).unwrap();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    assert_eq!(layout_drawn(&rt), SPLIT);
    read_at(&mut rt, DIFF_SCROLL_KEY, 220);
    // The line at the top of the pane.
    let (_, line) = {
        let (key, _) = reading(&rt).2.expect("the pane has a top row");
        let (rows, focused) = (rt.state.diff_rows(), rt.state.focused.as_ref().unwrap());
        let row = (0..rows.len()).find(|&row| rows.key(row, focused) == key);
        rows.line_at(row.unwrap(), focused).expect("a line")
    };
    let height = height_of(&rt, line);
    let stays = |rt: &Runtime<AppState>| {
        let now = height_of(rt, line);
        assert!((now - height).abs() <= 1.0, "{height} became {now}");
    };

    // The comments beside the diff leave each side too little.
    click(&mut rt, COMMENTS_BUTTON_KEY);
    settle(&mut rt);
    assert!(rt.state.panel_shown());
    assert_eq!(layout_drawn(&rt), UNIFIED);
    assert_eq!(accessible(&rt, "btn-layout").1, UNIFIED.label());
    stays(&rt);
    // The key and the button say why there is no split view.
    for by_key in [true, false] {
        rt.update(|s, _| s.status_message = None);
        if by_key {
            text_key(&mut rt, "s");
        } else {
            click(&mut rt, "btn-layout");
        }
        settle(&mut rt);
        assert_eq!(layout_drawn(&rt), UNIFIED);
        let said = rt.state.status_message.clone().unwrap();
        assert!(said.contains("too narrow for the split view"), "{said}");
    }

    // With the room, the layout that was picked is back, and so is the line.
    click(&mut rt, COMMENTS_BUTTON_KEY);
    settle(&mut rt);
    assert_eq!(layout_drawn(&rt), SPLIT);
    stays(&rt);
    text_key(&mut rt, "s");
    settle(&mut rt);
    assert_eq!(layout_drawn(&rt), UNIFIED);
    stays(&rt);
}

/// Whether what is drawn right of the middle of the path's line is the end of the path.
fn end_of_path_is_drawn(rt: &Runtime<AppState>, path: &str) -> bool {
    let [x, y, w, h] = element_rect(rt, FILE_PATH_KEY);
    let from = rt
        .text_offset_at(FILE_PATH_KEY, x + w / 2.0, y + h / 2.0)
        .expect("the path has text there");
    let fonts = glintdiff_core::font_settings::ResolvedFonts::default();
    (path.len() - from) as f32 * 0.6 * fonts.mono.size <= w / 2.0 + fonts.mono.size
}

#[test]
fn a_long_path_loses_its_first_folders_and_never_the_name_of_its_file() {
    let fx = create_fixture();
    let folder = "services/billing/regional/adapters/european/settlement/internal/rules";
    let path = format!("{folder}/pricing_rounding.rs");
    std::fs::create_dir_all(fx.config.repo_path.join(folder)).unwrap();
    std::fs::write(fx.config.repo_path.join(&path), "pub fn round() {}\n").unwrap();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    for tab in ["2", "3"] {
        text_key(&mut rt, tab);
        let file = path.clone();
        rt.update(move |s, _| {
            if tab == "2" {
                s.select_file(&file);
            } else {
                s.open_repo_file(&file, true);
            }
            s.inspector_open = true;
        });
        settle(&mut rt);
        assert_eq!(rt.state.shown_path(), Some(path.as_str()));
        assert_eq!(text_of_key(&rt, FILE_PATH_KEY), path);
        assert!(
            element_rect(&rt, FILE_PATH_KEY)[2] < 500.0,
            "it does not fit"
        );
        assert!(end_of_path_is_drawn(&rt, &path), "tab {tab}");
    }
}

/// The name of the file is whole and no button is cut off, whatever is open beside the pane.
#[test]
fn a_file_header_has_room_for_the_name_of_the_file_at_every_width() {
    let fx = create_fixture();
    let name = PRICING.rsplit('/').next().unwrap();
    let char_width = 0.6
        * glintdiff_core::font_settings::ResolvedFonts::default()
            .mono
            .size;
    for width in (760..1500).step_by(60) {
        for (list, panel, tab) in [(true, true, "2"), (true, false, "2"), (true, true, "3")] {
            let mut state = AppState::from_config(fx.config.clone(), false);
            state.select_file(PRICING);
            state.nav_open = list;
            let mut rt = Runtime::new(state, view, (width as f32, 820.0), Env::new(true, 2.0));
            rt.on_key = Some(handle_key);
            rt.poll = Some(crate::poll_state);
            settle(&mut rt);
            text_key(&mut rt, tab);
            rt.update(|s, _| s.inspector_open = panel);
            settle(&mut rt);
            let case = format!("{width} wide, tab {tab}, panel {panel}");
            let path = element_rect(&rt, FILE_PATH_KEY);
            assert!(
                path[2] >= name.len() as f32 * char_width,
                "{case}: {path:?}"
            );
            let (header, last) = match tab {
                "2" => ("diff-file-header", "btn-mark-reviewed"),
                _ => ("source-file-header", "btn-source-editor"),
            };
            let ([left, _, wide, _], button) = (element_rect(&rt, header), element_rect(&rt, last));
            // What is beyond the column is cut off.
            let column = element_rect(&rt, FILE_PATH_COLUMN_KEY);
            assert!(
                path[0] + path[2] <= column[0] + column[2] + 0.5,
                "{case}: {path:?} in {column:?}"
            );
            assert!(button[0] + button[2] <= left + wide, "{case}: {button:?}");
            // What matters most stays on the first line, whatever the others need.
            if tab == "2" {
                let middle = path[1] + path[3] / 2.0;
                assert!(
                    button[1] <= middle && middle <= button[1] + button[3],
                    "{case}: {button:?} beside {path:?}"
                );
                for other in ["btn-file-comment", "btn-jump-back", "btn-open-editor"] {
                    let [x, _, w, _] = element_rect(&rt, other);
                    assert!(x + w <= button[0], "{case}: {other}");
                }
            }
        }
    }
}

/// A name that is longer than a line goes on in the next one.
#[test]
fn a_name_longer_than_its_line_is_drawn_whole() {
    let fx = create_fixture();
    let name = "a_name_without_a_place_to_break_it_".repeat(5);
    std::fs::write(fx.config.repo_path.join(PRICING), format!("{name}\n")).unwrap();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    let height = |rt: &Runtime<AppState>, line: u32| {
        let key = crate::diff_line_element_key(layout_drawn(rt), DiffSide::New, line);
        element_rect(rt, &key)[3]
    };
    assert_eq!(layout_drawn(&rt), SPLIT);
    assert!(height(&rt, 1) > 50.0, "{}", height(&rt, 1));
}

/// A header whose buttons take another line pushes the code down once, and it does not slide.
#[test]
fn the_code_does_not_slide_when_the_file_header_takes_another_line() {
    let fx = create_fixture();
    for (tab, scroll) in [("2", DIFF_SCROLL_KEY), ("3", SOURCE_SCROLL_KEY)] {
        let mut state = AppState::from_config(fx.config.clone(), false);
        state.select_file(PRICING);
        let mut rt = Runtime::new(state, view, (900.0, 820.0), Env::new(true, 2.0));
        rt.on_key = Some(handle_key);
        rt.poll = Some(crate::poll_state);
        settle(&mut rt);
        text_key(&mut rt, tab);
        rt.update(|s, _| {
            s.nav_open = false;
            s.inspector_open = false;
        });
        settle(&mut rt);
        let top = |rt: &Runtime<AppState>| element_rect(rt, scroll)[1];
        let before = top(&rt);
        rt.update(|s, _| s.inspector_open = true);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let landed = top(&rt);
        settle(&mut rt);
        assert!(landed > before + 10.0, "tab {tab}: {before} to {landed}");
        assert_eq!(top(&rt), landed, "tab {tab}");
    }
}

/// The rows of the other layout are other rows: a selection does not outlive them, and a copy
/// must not quietly take the line of the cursor instead.
#[test]
fn a_selection_of_code_that_a_change_of_layout_ends_is_said() {
    let fx = create_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    text_key(&mut rt, "s");
    settle(&mut rt);
    assert_eq!(rt.state.status_message, None, "nothing was selected");
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    settle(&mut rt);
    rt.key(KeyEvent {
        key: Key::Command('a'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    settle(&mut rt);
    assert!(rt.selected_text().is_some());
    text_key(&mut rt, "s");
    settle(&mut rt);
    assert!(rt.selected_text().is_none());
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.contains("nothing is selected any more"), "{said}");
}

/// Going to another file changes the Outline and no row of the list.
#[test]
fn the_list_is_not_built_again_for_another_file_in_the_pane() {
    let fx = create_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    let listed = |rt: &Runtime<AppState>| rt.state.nav_rows_versioned().1;
    let (before, mut seen) = (listed(&rt), Vec::new());
    for _ in 0..rt.state.entries.len() {
        seen.push(rt.state.symbols.path().map(str::to_string));
        text_key(&mut rt, "]");
        settle(&mut rt);
    }
    assert!(seen.windows(2).any(|w| w[0] != w[1]), "{seen:?}");
    assert_eq!(listed(&rt), before);
}

/// Under the last hunk the path of the next file gives way, never the words before it.
#[test]
fn the_row_after_the_last_hunk_draws_no_path_over_its_words() {
    let fx = create_fixture();
    let folder = "services/billing/regional/adapters";
    std::fs::create_dir_all(fx.config.repo_path.join(folder)).unwrap();
    for name in ["a_first.rs", "a_second.rs"] {
        let path = fx.config.repo_path.join(folder).join(name);
        std::fs::write(path, "pub fn round() {}\n").unwrap();
    }
    let mut lead = None;
    for width in [1320.0, 760.0] {
        let mut state = AppState::from_config(fx.config.clone(), false);
        state.select_file(&format!("{folder}/a_first.rs"));
        let mut rt = Runtime::new(state, view, (width, 820.0), Env::new(true, 2.0));
        rt.poll = Some(crate::poll_state);
        settle(&mut rt);
        assert_eq!(
            text_of_key(&rt, "next-file-path"),
            format!("{folder}/a_second.rs")
        );
        let words = element_rect(&rt, "next-file-lead");
        let path = element_rect(&rt, "next-file-path");
        let whole = *lead.get_or_insert(words[2]);
        assert!((words[2] - whole).abs() < 0.5, "{width} wide: {words:?}");
        assert!(words[0] + words[2] <= path[0], "{words:?} and {path:?}");
        assert!(path[2] > 40.0, "{width} wide: {path:?}");
    }
}
