//! The Outline: the symbols of the file in the pane, below the list of files.

use rune::Key;

use super::changes::{git_in, select, window_of};
use super::open_items::{active, open_work_fixture};
use super::*;
use crate::focus_ui::{NAV_PANE_KEY, NAV_SCROLL_KEY};
use crate::frame_ui::{SPLITTER_WIDTH, WindowTab};
use crate::pane_line::PaneLine;
use crate::panel_toggle::SidePanel;
use crate::preview::{DIFF_SCROLL_KEY, SOURCE_SCROLL_KEY};
use crate::symbols_ui::*;

const CART: &str = "src/cart.rs";
const CART_BASE: &str = "pub struct Cart {
    total: u32,
}

impl Cart {
    pub fn add(&mut self, price: u32) {
        self.total += price;
    }

    pub fn total(&self) -> u32 {
        self.total
    }

    pub fn legacy(&self) -> u32 {
        self.total * 2
    }
}

pub fn helper() -> u32 {
    1
}
";

/// [`create_symbols_fixture`] with a type whose method `add` the working tree changes and whose
/// method `legacy` it removes.
fn cart_fixture() -> Fixture {
    let fx = create_symbols_fixture();
    let repo = fx.config.repo_path.clone();
    git_in(&repo, &["checkout", "main"]);
    std::fs::write(repo.join(CART), CART_BASE).unwrap();
    git_in(&repo, &["add", "."]);
    git_in(&repo, &["commit", "-m", "cart"]);
    git_in(&repo, &["checkout", "feat/symbols"]);
    git_in(&repo, &["merge", "--no-edit", "main"]);
    let legacy = "    pub fn legacy(&self) -> u32 {\n        self.total * 2\n    }\n";
    let now = CART_BASE
        .replace(
            "self.total += price;",
            "self.total = self.total.max(price);",
        )
        .replace(&format!("\n{legacy}"), "");
    assert!(!now.contains("legacy"));
    std::fs::write(repo.join(CART), now).unwrap();
    fx
}

fn cart_window(fx: &Fixture) -> Runtime<AppState> {
    let mut rt = window_of(fx);
    select(&mut rt, CART);
    rt
}

/// The rows of the Outline, each under what it is in: two spaces per step, and brackets around
/// a row that is only there for what is inside it.
fn outline(rt: &Runtime<AppState>) -> Vec<String> {
    let list = &rt.state.symbols;
    list.rows()
        .iter()
        .enumerate()
        .map(|(at, row)| {
            let name = &list.items()[row.item].name;
            let name = match row.context {
                true => format!("({name})"),
                false => name.clone(),
            };
            format!("{}{name}", "  ".repeat(list.indent(at)))
        })
        .collect()
}

fn row_key(rt: &Runtime<AppState>, name: &str) -> String {
    let items = rt.state.symbols.items();
    // The last of the name: a type can have an `impl` block of its name below it.
    let at = items.iter().rposition(|item| item.name == name);
    symbol_row_key(at.unwrap_or_else(|| panic!("no symbol {name}")))
}

fn is_drawn(rt: &Runtime<AppState>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| !e.exiting && e.key.as_deref() == Some(key))
}

fn height(rt: &Runtime<AppState>) -> f32 {
    element_rect(rt, OUTLINE_KEY)[3]
}

fn go_to(rt: &mut Runtime<AppState>) {
    text_key(rt, "g");
    text_key(rt, "s");
    settle(rt);
    assert!(rt.state.outline_has_keyboard());
}

#[test]
fn a_changed_file_opens_on_what_changed_in_its_types_and_a_switch_shows_the_rest() {
    let fx = cart_fixture();
    let mut rt = cart_window(&fx);
    // Nothing of it is in the list of files, whose rows are the files alone.
    let rows = rt.state.nav_rows();
    assert_eq!(rows.files(), rt.state.entries.len());
    let changed = outline(&rt);
    assert_eq!(changed, ["Cart", "  add", "  legacy"]);
    // The marks of what happened to each, also in words.
    assert_eq!(
        accessible(&rt, &row_key(&rt, "add")).1,
        "changed method add in Cart, line 6"
    );
    let removed = accessible(&rt, &row_key(&rt, "legacy")).1;
    assert_eq!(removed, "removed method legacy in Cart, line 14");
    assert!(
        accessible(&rt, OUTLINE_CHANGED_KEY)
            .2
            .contains(&"checked".into())
    );

    click(&mut rt, OUTLINE_ALL_KEY);
    settle(&mut rt);
    let all = outline(&rt);
    assert!(all.len() > changed.len());
    for row in ["  add", "  total", "  legacy", "helper"] {
        assert!(all.iter().any(|at| at == row), "{row} in {all:?}");
    }
    assert!(
        accessible(&rt, OUTLINE_ALL_KEY)
            .2
            .contains(&"checked".into())
    );

    // It is a choice about this file, and stays with it: another one opens on what changed.
    rt.update(|s, _| s.reload_shown_file());
    settle(&mut rt);
    assert_eq!(outline(&rt), all);
    select(&mut rt, "src/shapes.rs");
    assert_eq!(outline(&rt), ["area", "diagonal_squared", "legacy_scale"]);
    select(&mut rt, CART);
    assert_eq!(outline(&rt), changed);

    // A file the review leaves as it is has all its symbols and no switch.
    rt.update(|s, _| s.show_tab(WindowTab::Code, None));
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file("src/stable.rs", true));
    settle(&mut rt);
    assert_eq!(outline(&rt), ["first", "second", "third"]);
    assert!(!is_drawn(&rt, OUTLINE_CHANGED_KEY));
}

#[test]
fn a_search_keeps_the_types_of_its_matches_and_says_what_the_whole_file_has() {
    let fx = cart_fixture();
    let mut rt = cart_window(&fx);
    go_to(&mut rt);
    text_key(&mut rt, "/");
    assert!(field_has_focus(&rt, SYMBOL_FILTER_INPUT_KEY));
    for letter in ["l", "e", "g"] {
        text_key(&mut rt, letter);
    }
    settle(&mut rt);
    assert_eq!(outline(&rt), ["(Cart)", "  legacy"]);
    assert_eq!(text_of_key(&rt, "outline-count"), "1 of 3");
    // The cursor is on the match and not on its type.
    assert_eq!(rt.state.symbols.selected().unwrap().name, "legacy");

    // Nothing that changed is called this, one symbol of the file is.
    press(&mut rt, Key::Escape, plain());
    text_key(&mut rt, "/");
    for letter in ["h", "e", "l", "p"] {
        text_key(&mut rt, letter);
    }
    settle(&mut rt);
    let said = text_of_key(&rt, "outline-empty");
    assert_eq!(
        said,
        "No changed symbol matches \"help\". 1 in the whole file does."
    );
    click(&mut rt, OUTLINE_SHOW_ALL_KEY);
    settle(&mut rt);
    assert_eq!(outline(&rt), ["helper"]);
    assert_eq!(rt.state.symbol_filter.text, "help");
    // `Enter` goes to it, from the list the button gave the keyboard to.
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    let helper = rt.state.symbols.selected().unwrap().target();
    assert_eq!(rt.state.cursor_line(), helper);

    // `Esc` takes the search away and leaves the list where it is.
    press(&mut rt, Key::Escape, plain());
    assert_eq!(rt.state.symbols.query(), "");
    assert!(rt.state.outline_has_keyboard());
}

#[test]
fn the_symbol_the_reader_is_in_is_marked_and_kept_in_view() {
    let fx = create_symbols_fixture();
    let mut rt = window_of(&fx);
    rt.update(|s, _| s.show_tab(WindowTab::Code, None));
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file("src/many.rs", true));
    settle(&mut rt);
    let selected = |rt: &Runtime<AppState>, key: &str| {
        is_drawn(rt, key) && accessible(rt, key).2.contains(&"selected".to_string())
    };
    let in_view = |rt: &Runtime<AppState>, key: &str| {
        let [_, top, _, tall] = element_rect(rt, SYMBOL_LIST_KEY);
        is_drawn(rt, key) && {
            let [_, y, _, h] = element_rect(rt, key);
            y >= top - 0.5 && y + h <= top + tall + 0.5
        }
    };
    let row = |n: usize| symbol_row_key(n);
    assert!(selected(&rt, &row(0)));

    // The rows of four hundred symbols are built for what is in view only.
    let built = |rt: &Runtime<AppState>| {
        let is_row = |key: &str| key.starts_with("outline-row-");
        let elements = rt.elements();
        elements
            .iter()
            .filter(|e| e.key.as_deref().is_some_and(is_row))
            .count()
    };
    assert!(built(&rt) < 80, "{}", built(&rt));

    // Far down the file, the list comes along. Every function has four lines.
    let read = |rt: &mut Runtime<AppState>, line: u32| {
        rt.update(move |s, tx| {
            s.navigate_to_target("src/many.rs".into(), line, DiffSide::New, true, Some(tx));
        });
        settle(rt);
        rest(rt);
    };
    read(&mut rt, 1202);
    assert!(selected(&rt, &row(300)) && in_view(&rt, &row(300)));
    assert!(built(&rt) < 80, "{}", built(&rt));
    // A line on, in the same symbol, moves nothing.
    let at = element_rect(&rt, &row(300));
    read(&mut rt, 1203);
    assert_eq!(element_rect(&rt, &row(300)), at);
    read(&mut rt, 41);
    assert!(selected(&rt, &row(10)) && in_view(&rt, &row(10)));

    // While the reader is in the list it stays where they are; what is marked is still true.
    go_to(&mut rt);
    assert_eq!(rt.state.symbols.cursor(), 10);
    text_key(&mut rt, "G");
    rest(&mut rt);
    assert!(in_view(&rt, &row(399)));
    read(&mut rt, 81);
    assert!(in_view(&rt, &row(399)));
    assert_eq!(rt.state.cursor_line(), Some((DiffSide::New, 81)));
}

#[test]
fn a_press_and_enter_go_to_a_symbol_and_a_removed_one_shows_in_changes() {
    let fx = cart_fixture();
    let mut rt = cart_window(&fx);
    let add = row_key(&rt, "add");
    click(&mut rt, &add);
    settle(&mut rt);
    assert_eq!(rt.state.cursor_line(), Some((DiffSide::New, 6)));

    // The same section on All files, where the file has no line for what was removed.
    text_key(&mut rt, "4");
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file(CART, true));
    settle(&mut rt);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    go_to(&mut rt);
    text_key(&mut rt, "G");
    assert_eq!(rt.state.symbols.selected().unwrap().name, "legacy");
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Diff);
    assert_eq!(rt.state.cursor_line(), Some((DiffSide::Old, 14)));
    rt.update(|s, tx| s.jump_back(Some(tx)));
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
}

/// The line is on screen after a press, not only the cursor on it: in the diff and in the text.
#[test]
fn a_press_brings_the_line_of_a_symbol_far_away_into_the_pane() {
    let fx = create_symbols_fixture();
    let mut rt = window_of(&fx);
    select(&mut rt, "src/many.rs");
    for tab in [WindowTab::Changes, WindowTab::Code] {
        rt.update(|s, _| s.show_tab(tab, None));
        settle(&mut rt);
        if tab == WindowTab::Code {
            rt.update(|s, _| s.open_repo_file("src/many.rs", true));
            settle(&mut rt);
        }
        go_to(&mut rt);
        for (key, symbol) in [("G", 399), ("g", 0)] {
            text_key(&mut rt, key);
            if key == "g" {
                text_key(&mut rt, key);
            }
            rest(&mut rt);
            click(&mut rt, &symbol_row_key(symbol));
            settle(&mut rt);
            rest(&mut rt);
            let (side, line) = rt.state.cursor_line().unwrap();
            assert_eq!(rt.state.symbols.selected().unwrap().new_line, Some(line));
            let (pane, row) = match rt.state.main_view_mode {
                crate::MainViewMode::Diff => (DIFF_SCROLL_KEY, rt.state.diff_line_key(side, line)),
                crate::MainViewMode::Source => (SOURCE_SCROLL_KEY, rt.state.source_line_key(line)),
            };
            assert!(is_drawn(&rt, &row), "{tab:?}: line {line}");
            let [_, top, _, tall] = element_rect(&rt, pane);
            let [_, y, _, h] = element_rect(&rt, &row);
            assert!(
                y >= top - 0.5 && y + h <= top + tall + 0.5,
                "{tab:?}: line {line}"
            );
        }
    }
}

#[test]
fn the_outline_has_keys_of_its_own_and_a_ring() {
    let fx = cart_fixture();
    let mut rt = cart_window(&fx);
    text_key(&mut rt, "2");
    assert_eq!(ringed_panes(&rt), [NAV_PANE_KEY]);
    go_to(&mut rt);
    assert_eq!(ringed_panes(&rt), [OUTLINE_KEY]);
    assert_eq!(rune_focus(&rt).as_deref(), Some(SYMBOL_LIST_KEY));
    let (role, name, _) = accessible(&rt, SYMBOL_LIST_KEY);
    assert_eq!(
        (role.as_str(), name.as_str()),
        ("list-box", "Symbols of the file")
    );

    // `a` for all symbols and back, `h` to the type a method is in, `j` on.
    let path = rt.state.selected_path.clone();
    text_key(&mut rt, "a");
    assert!(outline(&rt).iter().any(|row| row == "helper"));
    text_key(&mut rt, "a");
    assert_eq!(outline(&rt), ["Cart", "  add", "  legacy"]);
    text_key(&mut rt, "G");
    assert_eq!(rt.state.symbols.selected().unwrap().name, "legacy");
    text_key(&mut rt, "h");
    assert_eq!(rt.state.symbols.selected().unwrap().name, "Cart");
    text_key(&mut rt, "j");
    assert_eq!(rt.state.symbols.selected().unwrap().name, "add");
    assert_eq!(rt.state.selected_path, path, "the list of files stays");
    text_key(&mut rt, "l");
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);

    // A press in the files gives them the keys back.
    go_to(&mut rt);
    let [x, y, w, h] = element_rect(&rt, NAV_SCROLL_KEY);
    rt.pointer_down(x + w / 2.0, y + h - 4.0);
    rt.pointer_up(x + w / 2.0, y + h - 4.0);
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    settle(&mut rt);
    assert_eq!(ringed_panes(&rt), [NAV_PANE_KEY]);
    assert!(!rt.state.outline_has_keyboard());

    // From a tab without it, and with the list hidden, the key brings it out.
    text_key(&mut rt, "1");
    settle(&mut rt);
    go_to(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    text_key(&mut rt, "b");
    settle(&mut rt);
    assert!(!rt.state.list_shown());
    go_to(&mut rt);
    assert!(rt.state.list_shown());

    // The palette has it, and what it can do.
    let entries = rt.state.filtered_palette_entries();
    let commands = [
        "Go to Outline",
        "Show or Hide Outline",
        "Outline: Changed or All Symbols",
    ];
    for command in commands {
        let entry = entries.iter().find(|entry| entry.label == command);
        assert!(entry.is_some(), "{command}");
    }
}

#[test]
fn the_line_above_the_outline_sizes_it_for_every_review_of_the_window() {
    let (fx, linked) = open_work_fixture();
    let mut rt = window_of(&fx);
    let line = PaneLine::Outline;
    let before = height(&rt);
    let [_, top, _, _] = element_rect(&rt, OUTLINE_KEY);
    let [_, y, _, h] = element_rect(&rt, line.key());
    assert_eq!(h, SPLITTER_WIDTH);
    assert!((y + h - top).abs() < 0.5, "over neither part");
    let (role, name, _) = accessible(&rt, line.key());
    assert_eq!(
        (role.as_str(), name.as_str()),
        ("splitter", "Height of the outline")
    );

    let drag = |rt: &mut Runtime<AppState>, dy: f32| {
        let (x, y) = rt.find(line.key()).unwrap();
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        for part in [0.5, 1.0] {
            rt.pointer_move(x, y + dy * part);
            rt.frame(1.0 / 60.0);
        }
        rt.pointer_up(x, y + dy);
        settle(rt);
    };
    drag(&mut rt, 60.0);
    assert!((height(&rt) - before + 60.0).abs() < 1.0);
    let alt = Mods {
        alt: true,
        ..Mods::default()
    };
    let dragged = height(&rt);
    press(&mut rt, Key::Up, alt);
    settle(&mut rt);
    assert!(height(&rt) > dragged + 10.0);
    // On the line itself the arrows alone.
    rt.update(|_, tx| tx.focus(PaneLine::Outline.key(), true));
    settle(&mut rt);
    let stepped = height(&rt);
    press(&mut rt, Key::Down, plain());
    settle(&mut rt);
    assert!(height(&rt) < stepped - 10.0);

    // However far it goes, the files and the outline keep their least.
    drag(&mut rt, -900.0);
    let (least, most) = rt.state.outline_range().unwrap();
    assert!((height(&rt) - most).abs() < 1.0);
    assert!(element_rect(&rt, FILES_PART_KEY)[3] >= 250.0);
    drag(&mut rt, 900.0);
    assert!((height(&rt) - least).abs() < 1.0);
    drag(&mut rt, -40.0);
    let chosen = height(&rt);

    // Another repository in the window has the same height, and so has the Outline when it
    // comes back.
    rt.update(|s, _| s.open_worktree_repository(linked.clone()));
    settle(&mut rt);
    assert_eq!(active(&rt.state).title.name, "feat/linked");
    assert!((height(&rt) - chosen).abs() < 1.0);
    for _ in 0..2 {
        rt.update(|s, _| s.toggle_outline());
        settle(&mut rt);
    }
    assert!((height(&rt) - chosen).abs() < 1.0);

    rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::ResetPaneSizes));
    settle(&mut rt);
    assert!((height(&rt) - before).abs() < 1.0);
}

#[test]
fn the_outline_can_be_put_away_and_nothing_of_it_is_left() {
    let fx = cart_fixture();
    let mut rt = cart_window(&fx);
    let toggle = SidePanel::Outline.toggle_key();
    let list = SidePanel::Navigator.toggle_key();
    let pane = element_rect(&rt, NAV_PANE_KEY);

    // Its icon is right beside the one of the list, and as large.
    let [x, y, w, h] = element_rect(&rt, list);
    let beside = element_rect(&rt, toggle);
    assert!(beside[0] > x + w && beside[0] - (x + w) < 12.0);
    assert_eq!([beside[1], beside[2], beside[3]], [y, w, h]);
    assert_eq!(
        accessible(&rt, toggle),
        ("button".into(), "Outline".into(), vec!["checked".into()])
    );
    assert_eq!(help_of_key(&rt, toggle).as_deref(), Some("Hide outline"));

    // By the icon: the files have the whole pane, and there is nothing to work out.
    click(&mut rt, toggle);
    settle(&mut rt);
    let gone = |rt: &Runtime<AppState>| {
        assert!(!is_drawn(rt, OUTLINE_KEY) && !is_drawn(rt, PaneLine::Outline.key()));
        assert!((element_rect(rt, FILES_PART_KEY)[3] - pane[3]).abs() < 1.0);
        assert!(rt.state.symbols.items().is_empty());
        assert_eq!(accessible(rt, toggle).2, ["unchecked"]);
    };
    gone(&rt);
    assert_eq!(
        help_of_key(&rt, toggle).as_deref(),
        Some("Show outline (gs)")
    );

    // It is one choice for every side and every file, and stays with a reload.
    text_key(&mut rt, "3");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
    gone(&rt);
    text_key(&mut rt, "4");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    gone(&rt);
    text_key(&mut rt, "r");
    settle(&mut rt);
    gone(&rt);
    text_key(&mut rt, "2");
    settle(&mut rt);
    gone(&rt);

    // The key brings it and has the keyboard there, with the symbols of the file.
    go_to(&mut rt);
    assert!(rt.state.outline_has_keyboard());
    assert_eq!(outline(&rt), ["Cart", "  add", "  legacy"]);

    // By its own button: the files have the keyboard it had.
    let (role, name, _) = accessible(&rt, OUTLINE_CLOSE_KEY);
    assert_eq!(
        (role.as_str(), name.as_str()),
        ("button", "Close the outline")
    );
    click(&mut rt, OUTLINE_CLOSE_KEY);
    settle(&mut rt);
    gone(&rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    assert_eq!(ringed_panes(&rt), [NAV_PANE_KEY]);
    assert!(!rt.state.outline_has_keyboard());
    // So they have it when the caret was in its search.
    go_to(&mut rt);
    text_key(&mut rt, "/");
    settle(&mut rt);
    rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::ToggleOutline));
    settle(&mut rt);
    gone(&rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    text_key(&mut rt, "b");
    settle(&mut rt);
    assert!(!rt.state.list_shown(), "the keys go to the window");

    // With the list hidden the icon shows the list with it.
    assert_eq!(accessible(&rt, toggle).2, ["unchecked"]);
    click(&mut rt, toggle);
    settle(&mut rt);
    assert!(rt.state.list_shown() && is_drawn(&rt, SYMBOL_LIST_KEY));
    // Hiding the list does not put it away.
    text_key(&mut rt, "b");
    settle(&mut rt);
    assert_eq!(accessible(&rt, toggle).2, ["unchecked"]);
    text_key(&mut rt, "b");
    settle(&mut rt);
    assert!(is_drawn(&rt, SYMBOL_LIST_KEY));

    // The Overview has no file and no icon for it. The sides of Code have both.
    text_key(&mut rt, "1");
    settle(&mut rt);
    assert!(rt.find(toggle).is_none());
    for side in ["3", "4"] {
        text_key(&mut rt, side);
        settle(&mut rt);
        assert_eq!(accessible(&rt, toggle).2, ["checked"], "side {side}");
        assert!(is_drawn(&rt, SYMBOL_LIST_KEY), "side {side}");
    }
}

#[test]
fn the_outline_is_as_it_was_left_in_the_next_review_and_at_the_next_start() {
    use glintdiff_core::config_paths::{ConfigPaths, PathEnv};
    use glintdiff_core::window_layout::WindowLayout;

    let (fx, linked) = open_work_fixture();
    let home = tempfile::tempdir().unwrap();
    let paths = ConfigPaths::from_env(&PathEnv {
        home: Some(home.path().to_path_buf()),
        system_state_dir: Some(home.path().to_path_buf()),
        ..PathEnv::default()
    });
    let file = paths.window_layout_file().unwrap().to_path_buf();
    let start = || {
        let mut state = AppState::from_config(fx.config.clone(), false);
        state.config_paths = paths.clone();
        let mut state = state.with_window_layout();
        state.show_tab(WindowTab::Changes, None);
        let mut rt = polled_window(state);
        settle(&mut rt);
        rt
    };

    // On by default, and nothing is written before something is chosen.
    let mut rt = start();
    assert!(rt.state.outline_shown());
    rt.state.finish_window_layout();
    assert!(!file.exists());

    let mut rt = start();
    rt.update(|s, _| s.set_pane_line(PaneLine::Outline, 200.0));
    click(&mut rt, SidePanel::Outline.toggle_key());
    settle(&mut rt);
    rt.update(|s, _| s.open_worktree_repository(linked.clone()));
    settle(&mut rt);
    assert_eq!(active(&rt.state).title.name, "feat/linked");
    assert!(!rt.state.outline_shown());
    rt.state.finish_window_layout();
    let left = WindowLayout::load(&file);
    assert_eq!(
        (left.outline_shown, left.outline_height),
        (false, Some(200.0))
    );

    let mut rt = start();
    assert!(!rt.state.outline_shown() && !is_drawn(&rt, OUTLINE_KEY));
    assert!(rt.state.symbols.items().is_empty());
    click(&mut rt, SidePanel::Outline.toggle_key());
    settle(&mut rt);
    assert!((height(&rt) - 200.0).abs() < 1.0);

    // A height is kept once the line is let go of, not on its way.
    let (x, y) = rt.find(PaneLine::Outline.key()).unwrap();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x, y - 40.0);
    rt.frame(1.0 / 60.0);
    settle(&mut rt);
    let dragged = height(&rt);
    assert!(dragged > 220.0);
    assert!(rt.state.pane_lines.held);
    rt.pointer_up(x, y - 40.0);
    settle(&mut rt);
    assert!(!rt.state.pane_lines.held);
    rt.state.finish_window_layout();
    assert_eq!(WindowLayout::load(&file).outline_height, Some(dragged));
}

#[test]
fn in_a_low_window_the_files_keep_their_room() {
    let fx = cart_fixture();
    let mut rt = cart_window(&fx);
    go_to(&mut rt);
    rt.viewport = (1100.0, 420.0);
    rt.update(|_, _| {});
    settle(&mut rt);
    rest(&mut rt);
    // It is not there, and why is said.
    assert!(!is_drawn(&rt, OUTLINE_KEY) && !is_drawn(&rt, PaneLine::Outline.key()));
    assert!(element_rect(&rt, FILES_PART_KEY)[3] > 200.0);
    assert!(!rt.state.outline_has_keyboard());
    assert_eq!(ringed_panes(&rt), [NAV_PANE_KEY]);
    // Its icon puts it away and brings it back here too, though there is nothing to see of it.
    let icon = SidePanel::Outline.toggle_key();
    assert!(SidePanel::Outline.is_open(&rt.state));
    click(&mut rt, icon);
    settle(&mut rt);
    assert!(!SidePanel::Outline.is_open(&rt.state));
    assert_eq!(rt.state.status_message, None);
    click(&mut rt, icon);
    settle(&mut rt);
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.contains("too low"), "{said}");
    assert!(SidePanel::Outline.is_open(&rt.state));
    rt.viewport = (1100.0, 820.0);
    rt.update(|_, _| {});
    settle(&mut rt);
    rest(&mut rt);
    assert!(rt.state.outline_height().is_some());
    assert!(is_drawn(&rt, SYMBOL_LIST_KEY));
}

#[test]
fn the_panel_beside_code_has_no_tab_for_the_symbols() {
    use crate::InspectorTab;
    let tabs = [WindowTab::Changes, WindowTab::Code];
    for tab in tabs {
        assert!(!tab.panel_tabs().contains(&InspectorTab::AstSymbols));
    }
    // What an older version kept as the tab shows the facts about the file.
    let fx = cart_fixture();
    let mut rt = cart_window(&fx);
    rt.update(|s, _| {
        s.show_tab(WindowTab::Code, None);
        s.inspector_tab = InspectorTab::AstSymbols;
        s.inspector_open = true;
    });
    settle(&mut rt);
    assert_eq!(rt.state.panel_tab(), Some(InspectorTab::FileInfo));
    assert!(rt.find("file-info").is_some() || !rt.state.file_info.is_empty());
}

#[test]
fn the_outline_scenes_show_what_they_are_named_for() {
    let fx = cart_fixture();
    for (name, tab_shows) in [
        ("outline", OUTLINE_CHANGED_KEY),
        ("outline-all", OUTLINE_ALL_KEY),
        ("outline-elsewhere", OUTLINE_SHOW_ALL_KEY),
        ("outline-off", FILES_PART_KEY),
    ] {
        let mut state = AppState::from_config(fx.config.clone(), false);
        scene_named(name)(&mut state);
        let rt = runtime(state, true);
        assert_eq!(rt.state.tab(), WindowTab::Changes, "{name}");
        assert!(is_drawn(&rt, tab_shows), "{name}");
        assert_eq!(
            is_drawn(&rt, SYMBOL_LIST_KEY),
            name != "outline-off",
            "{name}"
        );
    }
}

/// A scene that puts a file of its own in the pane shows the Outline of that file.
#[test]
fn the_outline_of_every_scene_is_of_the_file_in_its_pane() {
    let fx = create_fixture();
    for (name, scene) in workspace_scenes() {
        let mut state = AppState::from_config(fx.config.clone(), false);
        scene(&mut state);
        let in_pane = match state.main_view_mode {
            MainViewMode::Source => state.source_view.as_ref().map(|view| view.path.as_str()),
            MainViewMode::Diff => state.focused.as_ref().map(|file| file.stat.path.as_str()),
        };
        if state.outline_shown() {
            assert_eq!(state.symbols.path(), in_pane, "{name}");
        }
    }
}
