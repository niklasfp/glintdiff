//! What the main pane of Changes and Code does when the list and the panel leave it little
//! room: the layout of the diff and the path above it.

use super::open_items::{read_at, reading};
use super::*;
use crate::changes_ui::COMMENTS_BUTTON_KEY;
use crate::preview::DIFF_SCROLL_KEY;
use crate::views::FILE_PATH_KEY;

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
