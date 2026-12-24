//! The Outline on the Commits side: the symbols of the file as the open commit has it, beside its
//! diff, and what it leaves alone of the review.

use rune::Key;

use super::commits::{long_file_fixture, open_commit, to_commits, window_of};
use super::*;
use crate::commits_ui::ListCursor;
use crate::frame_ui::WindowTab;
use crate::preview::DIFF_SCROLL_KEY;
use crate::symbols_ui::*;

const LONG: &str = "src/long.rs";

/// The names the Outline lists.
fn names(rt: &Runtime<AppState>) -> Vec<String> {
    let list = &rt.state.symbols;
    let rows = 0..list.rows().len();
    rows.map(|row| list.item(row).unwrap().name.clone())
        .collect()
}

fn go_to_outline(rt: &mut Runtime<AppState>) {
    text_key(rt, "g");
    text_key(rt, "s");
    settle(rt);
    assert!(rt.state.outline_has_keyboard());
}

/// Presses the symbol called `name`, once the search has it on screen.
fn go_to_symbol(rt: &mut Runtime<AppState>, name: &str) {
    rt.update(|s, _| s.set_symbol_filter(name));
    settle(rt);
    let items = rt.state.symbols.items();
    let item = items.iter().position(|item| item.name == name).unwrap();
    click(rt, &symbol_row_key(item));
    settle(rt);
}

/// The window on the Commits side, with the diff of the long file in its newest commit.
fn long_file_of_a_commit(fx: &Fixture) -> Runtime<AppState> {
    let rt = window_of(fx, 1320.0);
    assert_eq!(open_commit(&rt.state), "Change the long file");
    assert_eq!(rt.state.commit_file_shown(), Some(LONG));
    rt
}

fn assert_line_in_pane(rt: &Runtime<AppState>, line: u32) {
    assert_eq!(rt.state.tab(), WindowTab::History);
    assert_eq!(open_commit(&rt.state), "Change the long file");
    assert_eq!(rt.state.commit_file_shown(), Some(LONG));
    assert_eq!(rt.state.cursor_line(), Some((DiffSide::New, line)));
    let [_, top, _, tall] = element_rect(rt, DIFF_SCROLL_KEY);
    let row = rt.state.diff_line_key(DiffSide::New, line);
    let [_, y, _, h] = element_rect(rt, &row);
    assert!(y >= top - 0.5 && y + h <= top + tall + 0.5, "line {line}");
}

#[test]
fn it_lists_what_the_commit_changed_and_leads_to_every_line_of_its_diff() {
    let fx = long_file_fixture();
    let mut rt = long_file_of_a_commit(&fx);
    assert_eq!(names(&rt), ["LINE_200", "LINE_300"], "not the 400 it adds");

    // A line the diff shows, and one between its hunks, for which it shows the whole file.
    go_to_symbol(&mut rt, "LINE_300");
    assert_line_in_pane(&rt, 300);
    assert!(!rt.state.diff_opts.expand_all_context);
    rt.update(|s, _| s.show_changed_symbols(false));
    go_to_symbol(&mut rt, "LINE_40");
    assert_line_in_pane(&rt, 40);
    assert!(rt.state.diff_opts.expand_all_context);
    assert_eq!(rt.state.symbols.query(), "LINE_40", "the search stays");

    // Each was a jump, which leads back in the same commit.
    rt.update(|s, tx| s.jump_back(Some(tx)));
    settle(&mut rt);
    assert_line_in_pane(&rt, 300);

    // Nothing of it is a mark or a comment of the review.
    assert_eq!(rt.state.summary.reviewed_files, 0);
    assert!(rt.state.all_comments.is_empty());
}

#[test]
fn the_keys_of_the_outline_and_those_of_the_commits_stay_apart() {
    let fx = long_file_fixture();
    let mut rt = long_file_of_a_commit(&fx);
    let cursor = rt.state.history.cursor.clone();

    go_to_outline(&mut rt);
    assert_eq!(
        rt.state.tab(),
        WindowTab::History,
        "it stays with the commit"
    );
    // `j` and `a` are the Outline's, and the list of commits keeps its cursor.
    text_key(&mut rt, "j");
    assert_eq!(rt.state.symbols.selected().unwrap().name, "LINE_300");
    text_key(&mut rt, "a");
    settle(&mut rt);
    assert_eq!(names(&rt).len(), 400);
    assert_eq!(rt.state.history.cursor, cursor);
    assert!(!rt.state.history.all_branches);
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_line_in_pane(&rt, 300);
    // Only the part that has the keyboard shows a cursor.
    let bordered = |rt: &Runtime<AppState>| {
        let key = rt.state.commit_cursor_key().unwrap();
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(&key) && e.border_color.is_some())
    };
    assert!(!bordered(&rt));

    // `gF` goes to the filter of the list on screen.
    text_key(&mut rt, "g");
    text_key(&mut rt, "F");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
    assert!(field_has_focus(&rt, crate::history_ui::COMMIT_FILTER_KEY));
    assert!(!rt.state.outline_has_keyboard());
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(bordered(&rt));

    // `Esc` takes the search of the Outline away first, and then leads back to the review.
    go_to_outline(&mut rt);
    rt.update(|s, _| s.set_symbol_filter("LINE_30"));
    settle(&mut rt);
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(!rt.state.symbols.is_filtered());
    assert_eq!(rt.state.tab(), WindowTab::History);
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
}

#[test]
fn the_outline_of_the_review_is_as_it_was_after_a_look_at_a_commit() {
    let fx = long_file_fixture();
    let mut rt = window_of(&fx, 1320.0);
    text_key(&mut rt, "2");
    rt.update(|s, _| s.select_file(LONG));
    settle(&mut rt);
    go_to_outline(&mut rt);
    text_key(&mut rt, "a");
    rt.update(|s, _| s.set_symbol_filter("LINE_2"));
    for _ in 0..7 {
        text_key(&mut rt, "j");
    }
    let left = (
        names(&rt),
        rt.state.symbols.changed_only(),
        rt.state.symbols.cursor(),
    );
    assert!(left.2 >= 7, "{}", left.2);

    // The commit has the same file with symbols of its own, and a keyboard of its own.
    to_commits(&mut rt);
    assert_eq!(rt.state.commit_file_shown(), Some(LONG));
    assert_eq!(names(&rt), ["LINE_200", "LINE_300"]);
    assert_eq!(rt.state.symbol_filter.text, "");
    assert!(!rt.state.outline_has_keyboard());
    go_to_symbol(&mut rt, "LINE_200");

    text_key(&mut rt, "2");
    settle(&mut rt);
    let back = (
        names(&rt),
        rt.state.symbols.changed_only(),
        rt.state.symbols.cursor(),
    );
    assert_eq!(back, left);
    assert_eq!(rt.state.symbol_filter.text, "LINE_2");
    assert!(rt.state.outline_has_keyboard());
}

/// A symbol of the file that is still in the pane goes nowhere while another one is on its way.
#[test]
fn a_symbol_of_a_file_that_is_being_left_moves_nothing() {
    let fx = long_file_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false).load_in_background();
    drain_all_answers(&mut state);
    state.show_tab(WindowTab::History, None);
    drain_all_answers(&mut state);
    assert_eq!(state.commit_file_shown(), Some(LONG));
    let before = state.cursor_line();
    state.show_commit_file("src/other.rs");
    let row = state.symbols.rows().last().unwrap().item;
    state.activate_symbol(row, None);
    assert_eq!(state.cursor_line(), before);
    assert_eq!(state.commit_file_shown(), Some("src/other.rs"));
    drain_all_answers(&mut state);
    assert_eq!(state.shown_path(), Some("src/other.rs"));
    assert_eq!(state.tab(), WindowTab::History);
}

/// A symbol that was pressed while another commit was on its way is of the commit that was left,
/// also when the other one opens with a file of the same path.
#[test]
fn a_symbol_of_a_commit_that_is_being_left_moves_nothing_in_the_next_one() {
    let fx = long_file_fixture();
    let opened = |press_symbol: bool| {
        let mut state = AppState::from_config(fx.config.clone(), false).load_in_background();
        drain_all_answers(&mut state);
        state.show_tab(WindowTab::History, None);
        drain_all_answers(&mut state);
        assert_eq!(state.commit_file_shown(), Some(LONG));
        state.show_changed_symbols(false);
        let own = &state.history.own.as_ref().unwrap().entries;
        let added = own.iter().find(|e| e.subject == "Add the long file");
        let added = added.unwrap().oid.clone();
        state.open_commit(added, None);
        if press_symbol {
            // Its line is between the hunks: the diff is asked for once more to show it.
            let items = state.symbols.items();
            let item = items.iter().position(|item| item.name == "LINE_40");
            state.activate_symbol(item.unwrap(), None);
        }
        drain_all_answers(&mut state);
        assert_eq!(open_commit(&state), "Add the long file");
        assert_eq!(state.commit_file_shown(), Some(LONG));
        state.cursor_line()
    };
    assert_eq!(opened(true), opened(false));
}

#[test]
fn a_file_of_a_commit_has_its_name_before_its_folder_as_in_every_list() {
    let fx = long_file_fixture();
    for width in [1320.0, 760.0] {
        let rt = window_of(&fx, width);
        let ListCursor::Commit(_) = &rt.state.history.cursor else {
            panic!("{:?}", rt.state.history.cursor);
        };
        let elements = rt.elements();
        let row = elements
            .iter()
            .find(|e| e.key.as_deref() == Some(&format!("commit-file-{LONG}")))
            .unwrap();
        let part = |part: &str| {
            let path = format!("{}/path/{part}", row.path);
            elements.iter().find(|e| e.path == path).unwrap()
        };
        let (name, folder) = (part("name"), part("folder"));
        assert_eq!(name.text.as_deref(), Some("long.rs"));
        assert!(!name.text_cut, "{width}");
        assert_eq!(folder.text.as_deref(), Some("src"));
        assert!(folder.rect[0] >= name.rect[0] + name.rect[2], "{width}");
        let said = row.accessible_name.as_deref().unwrap();
        assert_eq!(said.matches(LONG).count(), 1, "{said}");
    }
}
