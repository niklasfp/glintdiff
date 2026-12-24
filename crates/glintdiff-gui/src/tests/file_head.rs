//! The head of the file in the main pane: one line or two, and the menu of what has no room.

use super::changes::window_of;
use super::narrow_panes::two_lines_at_most;
use super::strip::resize;
use super::*;
use crate::file_head::{FileAct, MORE_KEY, MORE_MENU_KEY, SECOND_LINE_KEY};
use crate::frame_ui::WindowTab;
use crate::strip_ui::STRIP_SWITCH_KEY;
use crate::views::FILE_PATH_KEY;

const OF_DIFF: &[FileAct] = &[
    FileAct::Comment,
    FileAct::Source,
    FileAct::FullFile,
    FileAct::Back,
    FileAct::Forward,
    FileAct::Editor,
];
const OF_COMMIT: &[FileAct] = &[
    FileAct::Source,
    FileAct::FullFile,
    FileAct::Back,
    FileAct::Forward,
];
const OF_SOURCE: &[FileAct] = &[
    FileAct::Diff,
    FileAct::Blame,
    FileAct::History,
    FileAct::SourceEditor,
];

/// A window with the comments beside the diff, where the editor and the arrows have no room.
fn narrow(fx: &Fixture) -> Runtime<AppState> {
    let mut rt = window_of(fx);
    resize(&mut rt, 760.0);
    rt.update(|s, _| {
        s.inspector_open = true;
        s.select_file(PRICING);
    });
    settle(&mut rt);
    let hidden = rt.state.file_head_hidden();
    assert!(hidden.contains(&FileAct::Editor), "{hidden:?}");
    rt
}

fn open(rt: &mut Runtime<AppState>) {
    click(rt, MORE_KEY);
    settle(rt);
    assert!(rt.find(MORE_MENU_KEY).is_some());
}

fn is_open(rt: &Runtime<AppState>) -> bool {
    assert_eq!(rt.find(MORE_MENU_KEY).is_some(), rt.state.dialog_open());
    rt.state.dialog_open()
}

#[test]
fn the_head_never_has_a_third_line_or_a_button_alone_on_one() {
    // A file that is only on this branch has all the buttons on every side.
    let fx = create_fixture();
    for expanded in [false, true] {
        let mut rt = window_of(&fx);
        rt.update(|s, _| s.select_file(PRICING));
        settle(&mut rt);
        for (tab, header, acts) in [
            (WindowTab::Changes, "diff-file-header", OF_DIFF),
            (WindowTab::History, "diff-file-header", OF_COMMIT),
            (WindowTab::Code, "source-file-header", OF_SOURCE),
        ] {
            resize(&mut rt, 1320.0);
            rt.update(|s, tx| s.show_tab(tab, Some(tx)));
            settle(&mut rt);
            if tab == WindowTab::History {
                let first = rt.state.commit_cursor_key();
                if rt.state.focused.is_none() || !rt.state.reads_commit() {
                    click(&mut rt, &first.expect("a commit"));
                    settle(&mut rt);
                }
            }
            for width in (760..1560).step_by(80) {
                resize(&mut rt, width as f32);
                for panel in [false, true] {
                    rt.update(move |s, _| {
                        s.inspector_open = panel;
                        if s.strip_expanded() != expanded {
                            s.toggle_strip();
                        }
                    });
                    settle(&mut rt);
                    assert_eq!(rt.state.strip_expanded(), expanded);
                    let case = format!("{tab:?}, {width} wide, names {expanded}, panel {panel}");
                    two_lines_at_most(&rt, header, acts, &case);
                    // What has to stay in sight.
                    let first = element_rect(&rt, FILE_PATH_KEY);
                    assert!(first[2] > 60.0, "{case}: {first:?}");
                }
            }
        }
    }
}

/// With room for the counts, the buttons in sight and `⋯` beside the path there is one line.
#[test]
fn a_wide_pane_has_one_line_with_every_button_in_it() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    resize(&mut rt, 1500.0);
    assert_eq!(rt.state.file_head_hidden(), []);
    assert!(rt.find(SECOND_LINE_KEY).is_none() && rt.find(MORE_KEY).is_none());
}

#[test]
fn the_menu_says_the_names_and_keys_of_what_has_no_room() {
    let fx = create_fixture();
    let mut rt = narrow(&fx);
    let (role, name, _) = accessible(&rt, MORE_KEY);
    assert_eq!(
        (role.as_str(), name.as_str()),
        ("button", "More for this file")
    );
    open(&mut rt);
    let hidden = rt.state.file_head_hidden();
    let mut heights = Vec::new();
    for act in &hidden {
        let (role, name, _) = accessible(&rt, &act.row_key());
        assert_eq!(role, "list-box-option");
        let key = match act {
            FileAct::Editor => "e",
            FileAct::Back => "Ctrl+O",
            FileAct::Forward => "Ctrl+I",
            FileAct::FullFile => "F",
            other => panic!("{other:?} has room here"),
        };
        assert_eq!(name, format!("{}, {key}", act.name()));
        heights.push(element_rect(&rt, &act.row_key())[1]);
    }
    assert!(heights.windows(2).all(|pair| pair[0] < pair[1]));
    // Whole in the window, and `Esc` leaves it with the keyboard where it was.
    let [x, _, w, _] = element_rect(&rt, MORE_MENU_KEY);
    assert!(x >= 0.0 && x + w <= 760.0);
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(!is_open(&rt));
    assert!(focused_element_path(&rt).is_some());
}

#[test]
fn a_choice_in_the_menu_does_what_the_button_does() {
    let fx = create_fixture();
    let mut rt = narrow(&fx);
    // Large text leaves room for less: the whole file is asked for in the menu.
    rt.update(|s, _| s.app_config.ui.fonts.interface.size = 18.0);
    settle(&mut rt);
    let hidden = rt.state.file_head_hidden();
    let at = hidden.iter().position(|act| *act == FileAct::FullFile);
    let at = at.unwrap_or_else(|| panic!("{hidden:?}"));

    open(&mut rt);
    click(&mut rt, &FileAct::FullFile.row_key());
    settle(&mut rt);
    assert!(rt.state.diff_opts.expand_all_context && !is_open(&rt));
    // The menu says that it is on.
    open(&mut rt);
    let (_, _, states) = accessible(&rt, &FileAct::FullFile.row_key());
    assert!(states.iter().any(|state| state == "selected"), "{states:?}");
    // By the keys: up over the first row stays there.
    press(&mut rt, Key::Up, plain());
    for _ in 0..at {
        press(&mut rt, Key::Down, plain());
    }
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(!rt.state.diff_opts.expand_all_context && !is_open(&rt));
}

/// The cursor of the open menu stays on what it is on, and the menu goes with its last row.
#[test]
fn a_menu_whose_buttons_have_room_again_is_closed() {
    let fx = create_fixture();
    let mut rt = narrow(&fx);
    open(&mut rt);
    press(&mut rt, Key::End, plain());
    assert_eq!(rt.state.file_head.menu, Some(FileAct::Editor));
    resize(&mut rt, 800.0);
    assert_eq!(rt.state.file_head.menu, Some(FileAct::Editor));
    resize(&mut rt, 1700.0);
    assert_eq!(rt.state.file_head_hidden(), []);
    assert!(!is_open(&rt));
    // And it is not back with the narrow window.
    resize(&mut rt, 760.0);
    assert!(!is_open(&rt));
}

/// The names in the strip take room from the pane, and what has none goes into the menu.
#[test]
fn the_names_in_the_strip_cost_the_head_no_third_line() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    rt.update(|s, _| s.inspector_open = true);
    settle(&mut rt);
    let height = |rt: &Runtime<AppState>| element_rect(rt, "diff-file-header")[3];
    let one = {
        resize(&mut rt, 1700.0);
        height(&rt)
    };
    for width in [1320.0, 760.0] {
        resize(&mut rt, width);
        click(&mut rt, STRIP_SWITCH_KEY);
        settle(&mut rt);
        assert!(height(&rt) < 2.0 * one, "{width} wide: {}", height(&rt));
        rt.update(|s, _| {
            if s.strip_expanded() {
                s.toggle_strip();
            }
        });
    }
}

/// A file that is gone has its commits still, and nothing else to do with it.
#[test]
fn the_only_button_of_a_file_that_is_gone_stays_beside_its_path() {
    let fx = create_fixture();
    let repo = &fx.config.repo_path;
    let path = format!("src/{}.rs", "a_name_that_goes_on_".repeat(4));
    std::fs::write(repo.join(&path), "pub fn gone() {}\n").unwrap();
    let mut rt = window_of(&fx);
    let file = path.clone();
    rt.update(move |s, tx| {
        s.show_tab(WindowTab::Code, Some(tx));
        s.open_repo_file(&file, true);
        s.inspector_open = true;
    });
    settle(&mut rt);
    std::fs::remove_file(repo.join(&path)).unwrap();
    text_key(&mut rt, "r");
    settle(&mut rt);
    for width in [760.0, 900.0, 1320.0] {
        resize(&mut rt, width);
        assert_eq!(rt.state.shown_path(), Some(path.as_str()));
        let [left, _, wide, _] = element_rect(&rt, "source-file-header");
        let button = element_rect(&rt, FileAct::History.key());
        let name = element_rect(&rt, FILE_PATH_KEY);
        assert!(rt.find(FileAct::Diff.key()).is_none(), "it is unchanged");
        assert!(rt.find(SECOND_LINE_KEY).is_none(), "{width} wide");
        assert!(name[0] + name[2] <= button[0], "{width} wide");
        assert!(button[0] + button[2] <= left + wide, "{width} wide");
    }
}
