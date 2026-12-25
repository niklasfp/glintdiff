//! What the main pane of Changes and Code does when the list and the panel leave it little
//! room: the layout of the diff and the path above it.

use super::open_items::{read_at, reading};
use super::*;
use crate::changes_ui::COMMENTS_BUTTON_KEY;
use crate::file_head::{COUNTS_KEY, FileAct, MORE_KEY, SECOND_LINE_KEY};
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
    assert_eq!(
        accessible(&rt, "btn-layout-unified").2,
        ["selected"],
        "the one that shows is marked"
    );
    stays(&rt);
    // The key and the button make the room, and the line stays where it is.
    for by_key in [true, false] {
        if by_key {
            text_key(&mut rt, "s");
        } else {
            click(&mut rt, "btn-layout-split");
        }
        settle(&mut rt);
        assert!(!rt.state.panel_shown());
        assert_eq!(layout_drawn(&rt), SPLIT);
        stays(&rt);
        click(&mut rt, COMMENTS_BUTTON_KEY);
        settle(&mut rt);
        assert_eq!(layout_drawn(&rt), UNIFIED);
        stays(&rt);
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
    for tab in ["2", "4"] {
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

const DIFF_ACTS: &[FileAct] = &[
    FileAct::Comment,
    FileAct::Source,
    FileAct::FullFile,
    FileAct::Editor,
];
const SOURCE_ACTS: &[FileAct] = &[
    FileAct::Diff,
    FileAct::Blame,
    FileAct::History,
    FileAct::SourceEditor,
];

/// The head of a file has one line or two. Each of `acts` is a button in it, whole and over no
/// other, or in the menu, whose button is there for it. No button is alone on a line.
pub(super) fn two_lines_at_most(
    rt: &Runtime<AppState>,
    header: &str,
    acts: &[FileAct],
    case: &str,
) {
    let [left, top, width, height] = element_rect(rt, header);
    let hidden = rt.state.file_head_hidden();
    // What is cut has a tooltip with the whole of it.
    if rt.find(COUNTS_KEY).is_some() {
        assert_eq!(
            help_of_key(rt, COUNTS_KEY),
            None,
            "{case}: the counts are cut"
        );
    }
    let mut buttons: Vec<(&str, [f32; 4])> = Vec::new();
    for act in acts {
        let drawn = rt.find(act.key()).is_some();
        assert_ne!(drawn, hidden.contains(act), "{case}: {act:?}");
        if drawn {
            buttons.push((act.key(), element_rect(rt, act.key())));
        }
    }
    assert!(hidden.iter().all(|act| acts.contains(act)), "{hidden:?}");
    assert_eq!(rt.find(MORE_KEY).is_some(), !hidden.is_empty(), "{case}");
    for key in [MORE_KEY, "btn-mark-reviewed"] {
        if rt.find(key).is_some() {
            buttons.push((key, element_rect(rt, key)));
        }
    }
    let end = |[x, _, w, _]: [f32; 4]| x + w;
    let middle = |[_, y, _, h]: [f32; 4]| y + h / 2.0;
    let mut lines: Vec<f32> = vec![middle(element_rect(rt, FILE_PATH_KEY))];
    for (key, rect) in &buttons {
        assert!(
            rect[0] >= left && end(*rect) <= left + width,
            "{case}: {key}"
        );
        assert!(rect[2] >= 20.0, "{case}: {key} is squeezed: {rect:?}");
        if !lines.iter().any(|line| (line - middle(*rect)).abs() < 4.0) {
            lines.push(middle(*rect));
        }
        let covered = buttons.iter().any(|(other, at)| {
            other != key
                && (middle(*at) - middle(*rect)).abs() < 4.0
                && at[0] < end(*rect)
                && rect[0] < end(*at)
        });
        assert!(!covered, "{case}: {key} is over another");
    }
    assert!(lines.len() <= 2, "{case}: {lines:?}");
    let button_height = buttons[0].1[3];
    let most = lines.len() as f32 * (button_height + 8.0) + 12.0;
    assert!(height <= most, "{case}: {height} for {lines:?} from {top}");
    if let Some(second) = lines.get(1) {
        let on_it = buttons
            .iter()
            .filter(|(_, rect)| (middle(*rect) - second).abs() < 4.0);
        assert!(on_it.count() >= 2, "{case}: a button is alone");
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
        for (list, panel, tab) in [(true, true, "2"), (true, false, "2"), (true, true, "4")] {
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
            let (header, acts, last) = match tab {
                "2" => ("diff-file-header", DIFF_ACTS, "btn-mark-reviewed"),
                _ => ("source-file-header", SOURCE_ACTS, "btn-source-history"),
            };
            two_lines_at_most(&rt, header, acts, &case);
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

/// A header whose buttons take another line pushes the code down once. Nothing of the two slides
/// or fades to its place: the button that marks the file is under the pointer that aims at it.
#[test]
fn the_code_does_not_slide_when_the_file_header_takes_another_line() {
    let fx = create_fixture();
    // The second line is new, and the button on the first one moves with the width.
    let on_changed: &[&str] = &["btn-mark-reviewed", SECOND_LINE_KEY];
    for (tab, scroll, parts) in [
        ("2", DIFF_SCROLL_KEY, on_changed),
        ("4", SOURCE_SCROLL_KEY, &[SECOND_LINE_KEY]),
    ] {
        let mut state = AppState::from_config(fx.config.clone(), false);
        state.select_file(PRICING);
        let mut rt = Runtime::new(state, view, (760.0, 820.0), Env::new(true, 2.0));
        rt.on_key = Some(handle_key);
        rt.poll = Some(crate::poll_state);
        settle(&mut rt);
        text_key(&mut rt, tab);
        rt.update(|s, _| {
            s.nav_open = false;
            s.inspector_open = false;
        });
        settle(&mut rt);
        // Where the code is drawn, not where it is going.
        let top = |rt: &Runtime<AppState>| rt.presented(scroll).expect("the code").0[1];
        let before = top(&rt);
        rt.update(|s, _| s.inspector_open = true);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let landed = top(&rt);
        let head = |rt: &Runtime<AppState>| -> Vec<([f32; 4], f32)> {
            let drawn = parts.iter().map(|key| rt.presented(key));
            drawn
                .map(|part| part.expect("a part of the header"))
                .collect()
        };
        let head_landed = head(&rt);
        settle(&mut rt);
        assert!(landed > before + 10.0, "tab {tab}: {before} to {landed}");
        assert_eq!(top(&rt), landed, "tab {tab}");
        for (now, landed) in head(&rt).into_iter().zip(head_landed) {
            // The side panel that opens moves its neighbours by parts of a point.
            let moved = (now.0[0] - landed.0[0]).abs() + (now.0[1] - landed.0[1]).abs();
            assert!(moved < 1.0, "tab {tab}: {landed:?} to {now:?}");
            assert_eq!(landed.1, 1.0, "tab {tab}: it fades in");
        }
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

/// Nothing is drawn past what holds it, on any scene: no sentence, no button and no commit id.
/// The code of a diff is cut at its column by design.
fn no_scene_runs_out_of_its_place(width: f32, font_size: f32) {
    let fx = create_fixture();
    let mut config = glintdiff_core::config::AppConfig::default();
    config.ui.fonts.interface.size = font_size;
    let mut found = Vec::new();
    for (name, scene) in workspace_scenes() {
        let mut state = font_app(&fx, config.clone());
        scene(&mut state);
        let mut rt = Runtime::new(state, view, (width, 820.0), Env::new(true, 2.0));
        frames(&mut rt);
        for warning in rt.overflow_warnings() {
            if !warning.path.ends_with("/code-new") && !warning.path.ends_with("/code-old") {
                found.push(format!("{name}: {}", warning.message));
            }
        }
    }
    assert!(found.is_empty(), "{}", found.join("\n"));
}

const USUAL_SIZE: f32 = glintdiff_core::config::DEFAULT_INTERFACE_FONT_SIZE;

#[test]
fn no_scene_runs_out_of_its_place_in_the_narrowest_window() {
    no_scene_runs_out_of_its_place(760.0, USUAL_SIZE);
}

#[test]
fn no_scene_runs_out_of_its_place_at_950() {
    no_scene_runs_out_of_its_place(950.0, USUAL_SIZE);
}

#[test]
fn no_scene_runs_out_of_its_place_with_large_text() {
    no_scene_runs_out_of_its_place(1320.0, 20.0);
}

/// What is on its way is named in words that can be read or, where a head has no room for them
/// at all, not named there: never a stub of a label, nothing over the edge, and no button moves.
#[test]
fn the_file_on_its_way_is_named_in_words_that_can_be_read() {
    let fx = create_fixture();
    // The diff of the review, the text of a file, and what one commit changed.
    let heads: [(&str, &str, &[FileAct]); 3] = [
        ("2", "diff-file-header", DIFF_ACTS),
        ("4", "source-file-header", SOURCE_ACTS),
        ("3", "diff-file-header", &[FileAct::Source]),
    ];
    for (tab, header, acts) in heads {
        let (mut beside_path, mut for_counts) = (0, 0);
        for size in [12.0, USUAL_SIZE, 16.0, 20.0] {
            let mut config = glintdiff_core::config::AppConfig::default();
            config.ui.fonts.interface.size = size;
            let mut rt = polled_window(font_app(&fx, config));
            rt.on_key = Some(handle_key);
            settle(&mut rt);
            text_key(&mut rt, tab);
            rt.update(|s, _| s.inspector_open = false);
            settle(&mut rt);
            // What is on its way stays so: nothing is asked for and nothing arrives.
            rt.poll = None;
            let selected = rt.state.selected_path.clone();
            for width in (760..1400).step_by(20) {
                rt.viewport = (width as f32, 820.0);
                rt.update(|s, _| {
                    s.drop_load();
                    s.selected_path.clone_from(&selected);
                });
                // The panes slide to their new widths.
                for _ in 0..10 {
                    rt.frame(0.1);
                }
                let case = format!("tab {tab}, {width} wide, font size {size}");
                let buttons = |rt: &Runtime<AppState>| -> Vec<Option<(f32, f32)>> {
                    acts.iter().map(|act| rt.find(act.key())).collect()
                };
                let before = buttons(&rt);
                rt.update(|s, _| s.hold_pending_load(PRICING_TEST));
                frames(&mut rt);

                assert!(rt.find(header).is_some(), "{case}");
                for (before, now) in before.iter().zip(buttons(&rt)) {
                    let stays = match (before, now) {
                        (Some(a), Some(b)) => (a.0 - b.0).abs() <= 1.0 && (a.1 - b.1).abs() <= 1.0,
                        (a, b) => a.is_none() && b.is_none(),
                    };
                    assert!(stays, "{case}: a button went from {before:?} to {now:?}");
                }
                let over: Vec<String> = (rt.overflow_warnings().iter())
                    .filter(|warning| warning.path.contains(header))
                    .map(|warning| warning.message.clone())
                    .collect();
                assert!(over.is_empty(), "{case}: {over:?}");
                if rt.find(crate::views::LOADING_LABEL_KEY).is_none() {
                    assert!(size > USUAL_SIZE, "{case}: not named");
                    continue;
                }
                let [left, _, wide, _] = element_rect(&rt, crate::views::LOADING_LABEL_KEY);
                // "Loading..." is ten characters, on average wider than a third of their size.
                assert!(wide >= 3.4 * size, "{case}: {wide} wide");
                let path = element_rect(&rt, FILE_PATH_KEY);
                assert!(path[0] + path[2] <= left, "{case}: {path:?} at {left}");
                let column = element_rect(&rt, FILE_PATH_COLUMN_KEY);
                match left < column[0] + column[2] {
                    true => beside_path += 1,
                    false => for_counts += 1,
                }
            }
        }
        assert!(beside_path > 0 && for_counts > 0, "tab {tab}: both places");
    }
}
