//! The header of the lists of files: the field that filters them, what of them is shown, and
//! the order of the changed ones.

use super::changes::{bar_of, select, window_of};
use super::open_items::open_work_fixture;
use super::*;
use crate::changes_ui::GO_ON_KEY;
use crate::frame_ui::WindowTab;
use crate::list_header::{CLEAR_FILTER_KEY, ORDER_BUTTON_KEY, ORDER_MENU_KEY};
use crate::rows::NavRow;
use crate::{NavFilter, NavScope, NavViewMode, PaletteAction, TREE_FILTER_INPUT_KEY};

fn type_text(rt: &mut Runtime<AppState>, text: &str) {
    for letter in text.chars() {
        text_key(rt, &letter.to_string());
    }
}

/// `gF`, unless the field has the keyboard already, and then `text`.
fn filter_by(rt: &mut Runtime<AppState>, text: &str) {
    if !field_has_focus(rt, TREE_FILTER_INPUT_KEY) {
        text_key(rt, "g");
        text_key(rt, "F");
    }
    assert!(field_has_focus(rt, TREE_FILTER_INPUT_KEY));
    type_text(rt, text);
    settle(rt);
}

fn all_rows(s: &AppState) -> Vec<NavRow> {
    s.nav_rows().rows().cloned().collect()
}

/// The paths of the files in the list, in its order.
fn listed(s: &AppState) -> Vec<String> {
    let rows = s.nav_rows();
    (0..rows.len())
        .filter_map(|row| rows.file_path(row, &s.entries).map(str::to_string))
        .collect()
}

fn count_shown(rt: &Runtime<AppState>) -> String {
    text_of_key(rt, "list-count")
}

fn named(rt: &Runtime<AppState>, key: &str) -> String {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .and_then(|e| e.accessible_name)
        .unwrap_or_else(|| panic!("no name for {key}"))
}

fn is_drawn(rt: &Runtime<AppState>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| !e.exiting && e.key.as_deref() == Some(key))
}

#[test]
fn the_field_filters_the_changed_files_as_it_is_typed() {
    let fx = create_rows_fixture(224 - 4);
    let mut rt = window_of(&fx);
    assert_eq!(count_shown(&rt), "224");
    let whole = listed(&rt.state);
    let groups = rt.state.nav_rows().len() - whole.len();
    assert!(groups > 1);

    // A part of the name, in the wrong case; only the groups with a match are left.
    let below = element_rect(&rt, ORDER_BUTTON_KEY);
    filter_by(&mut rt, "FILE_001");
    assert_eq!(element_rect(&rt, ORDER_BUTTON_KEY), below, "nothing moves");
    assert_eq!(count_shown(&rt), "10 of 224");
    let found = listed(&rt.state);
    assert_eq!(found.len(), 10);
    assert!(found.iter().all(|path| path.starts_with("gen/file_001")));
    assert_eq!(rt.state.nav_rows().len(), 11, "one group");
    assert_eq!(
        rt.state.tab(),
        WindowTab::Changes,
        "typed, not a key of a tab"
    );
    assert_eq!(rt.state.summary.total_files, 224);

    // A folder.
    rt.update(|s, _| s.clear_list_search());
    settle(&mut rt);
    assert_eq!(listed(&rt.state), whole);
    filter_by(&mut rt, "src/");
    assert!(!listed(&rt.state).is_empty());
    assert!(listed(&rt.state).iter().all(|p| p.starts_with("src/")));

    // The bar is still of the whole review, with the files left out drawn as such.
    let bar = bar_of(&rt.state);
    assert_eq!(bar.files.len(), 224);
    for file in &bar.files {
        let path = &rt.state.entries[file.entry].stat.path;
        assert_eq!(file.listed, path.starts_with("src/"), "{path}");
    }
}

#[test]
fn the_keys_of_the_field_lead_into_the_list_and_out_of_the_filter() {
    let fx = create_rows_fixture(20);
    let mut rt = window_of(&fx);

    // Enter opens the first match and hands over the keyboard.
    filter_by(&mut rt, "file_0007");
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some("gen/file_0007.txt"));
    assert_eq!(rt.state.focus, FocusPane::Files);
    assert!(!field_has_focus(&rt, TREE_FILTER_INPUT_KEY));
    // The text is still there, and the keys are the list's again.
    assert_eq!(rt.state.tree_filters.path, "file_0007");

    // The field keeps the keyboard while its text comes and goes.
    rt.update(|s, _| s.clear_list_search());
    filter_by(&mut rt, "f");
    press(&mut rt, Key::Backspace, plain());
    assert!(!rt.state.list_is_searched());
    assert!(field_has_focus(&rt, TREE_FILTER_INPUT_KEY));
    type_text(&mut rt, "file");

    // Esc clears, and gives the keyboard back only the second time.
    press(&mut rt, Key::Escape, plain());
    assert_eq!(rt.state.tree_filters.path, "");
    assert_eq!(rt.state.tree_filter_path.text, "");
    assert!(field_has_focus(&rt, TREE_FILTER_INPUT_KEY));
    press(&mut rt, Key::Escape, plain());
    assert!(!field_has_focus(&rt, TREE_FILTER_INPUT_KEY));
    assert_eq!(rt.state.focus, FocusPane::Files);
    text_key(&mut rt, "4");
    assert_eq!(rt.state.tab(), WindowTab::Code, "the list has the keyboard");
    text_key(&mut rt, "2");

    // Down goes into the list, where the next one moves the cursor.
    filter_by(&mut rt, "file_00");
    press(&mut rt, Key::Down, plain());
    assert!(!field_has_focus(&rt, TREE_FILTER_INPUT_KEY));
    let rows = rt.state.nav_rows();
    let before = rt.state.nav_cursor_row(&rows);
    press(&mut rt, Key::Down, plain());
    settle(&mut rt);
    let rows = rt.state.nav_rows();
    assert_ne!(rt.state.nav_cursor_row(&rows), before);
    assert!(before.is_some());

    // The button in the field clears it too.
    let clear = rt
        .elements()
        .into_iter()
        .find(|e| e.accessible_name.as_deref() == Some("Clear the filter (Esc)"))
        .expect("a clear button");
    let [x, y] = rect_center(clear.rect);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(&mut rt);
    assert!(!rt.state.list_is_searched());
}

#[test]
fn closed_groups_and_folders_open_for_a_search_and_are_closed_again_after_it() {
    let fx = create_rows_fixture(8);
    let mut rt = window_of(&fx);
    for order in [NavViewMode::TriageGroups, NavViewMode::DirectoryTree] {
        rt.update(move |s, _| {
            s.set_list_order(order);
            s.collapsed_buckets = glintdiff_core::classify::TriageBucket::ALL
                .into_iter()
                .collect();
            s.collapsed_dirs = ["gen".to_string(), "src".to_string()].into();
            s.nav_rows_changed();
        });
        settle(&mut rt);
        let closed = all_rows(&rt.state);
        assert!(!listed(&rt.state).contains(&"gen/file_0003.txt".to_string()));

        filter_by(&mut rt, "file_000");
        assert_eq!(listed(&rt.state).len(), 8, "{order:?}");
        // The folder or group they are in stays in sight.
        let rows = rt.state.nav_rows();
        assert!(
            rows.file_path(0, &rt.state.entries).is_none() && rows.len() == 9,
            "{order:?}: {:?}",
            rows.get(0)
        );

        // One closed meanwhile is closed for this text only.
        press(&mut rt, Key::Down, plain());
        rt.update(|s, tx| {
            let rows = s.nav_rows();
            s.set_nav_cursor(0, &rows, tx);
        });
        text_key(&mut rt, " ");
        settle(&mut rt);
        assert_eq!(listed(&rt.state).len(), 0, "{order:?}");
        filter_by(&mut rt, "3");
        assert_eq!(listed(&rt.state), ["gen/file_0003.txt"], "{order:?}");

        rt.update(|s, _| s.clear_list_search());
        settle(&mut rt);
        assert_eq!(all_rows(&rt.state), closed, "{order:?}");
    }
}

#[test]
fn the_filter_works_together_with_what_is_not_reviewed() {
    let fx = create_rows_fixture(12);
    let mut rt = window_of(&fx);
    filter_by(&mut rt, "file_000");
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    let first = rt.state.selected_path.clone().unwrap();
    text_key(&mut rt, "x");
    settle(&mut rt);
    assert_eq!(rt.state.summary.reviewed_files, 1);
    rt.update(|s, _| s.nav_filter = NavFilter::UnreviewedOnly);
    settle(&mut rt);
    assert_eq!(count_shown(&rt), "9 of 16");
    assert!(!listed(&rt.state).contains(&first));

    // On from file to file, never to one the list does not show, and then it says so.
    for left in (0..9).rev() {
        text_key(&mut rt, "]");
        settle(&mut rt);
        let here = rt.state.selected_path.clone().unwrap();
        assert!(here.contains("file_000"), "{here}");
        text_key(&mut rt, "x");
        settle(&mut rt);
        assert_eq!(rt.state.summary.reviewed_files, 10 - left);
    }
    assert_eq!(rt.state.summary.total_files, 16);
    assert_eq!(
        text_of_key(&rt, "next-file-lead"),
        "6 files the list does not show are not reviewed yet."
    );
    click_shown(&mut rt, GO_ON_KEY);
    assert!(!rt.state.list_is_searched());
    assert_eq!(rt.state.tree_filter_path.text, "");
    assert_eq!(listed(&rt.state).len(), 16);
}

#[test]
fn the_last_file_of_a_filtered_list_says_that_others_are_left() {
    let fx = create_rows_fixture(3);
    let mut rt = window_of(&fx);
    filter_by(&mut rt, "file_0001");
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(
        text_of_key(&rt, "next-file-lead"),
        "The last file of the list. 6 more it does not show are left."
    );
}

#[test]
fn a_filter_without_a_match_says_so_and_offers_to_go() {
    let fx = create_rows_fixture(6);
    let mut rt = window_of(&fx);
    for scope in [NavScope::Changed, NavScope::AllFiles] {
        rt.update(move |s, _| {
            s.nav_scope = scope;
            s.ensure_repo_files_loaded();
        });
        settle(&mut rt);
        let whole = listed(&rt.state);
        filter_by(&mut rt, "nothing_like_it");
        assert!(listed(&rt.state).is_empty());
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.text.as_deref() == Some("No file matches “nothing_like_it”.")),
            "{scope:?}"
        );
        click(&mut rt, CLEAR_FILTER_KEY);
        settle(&mut rt);
        assert_eq!(listed(&rt.state), whole);
        assert!(!is_drawn(&rt, CLEAR_FILTER_KEY));
        assert_eq!(rt.state.focus, FocusPane::Files);
    }
}

#[test]
fn all_files_have_the_same_field_and_the_filters_of_code() {
    let fx = create_rows_fixture(6);
    let mut rt = window_of(&fx);
    let (changed, all_files) = (WindowTab::Changes.key(), WindowTab::Code.key());
    let field = element_rect(&rt, TREE_FILTER_INPUT_KEY);
    assert!(!is_drawn(&rt, "chip-language"));
    click(&mut rt, all_files);
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    // Below the choice between the files and a search, and else the same.
    let [x, _, w, h] = element_rect(&rt, TREE_FILTER_INPUT_KEY);
    assert_eq!([x, w, h], [field[0], field[2], field[3]]);
    assert!(is_drawn(&rt, "chip-language") && is_drawn(&rt, "chip-generated"));
    assert!(!is_drawn(&rt, ORDER_BUTTON_KEY));
    let all = rt.state.repo_files.len();
    assert_eq!(count_shown(&rt), all.to_string());

    filter_by(&mut rt, "file_0002");
    assert_eq!(listed(&rt.state), ["gen/file_0002.txt"]);
    assert_eq!(count_shown(&rt), format!("1 of {all}"));
    assert_eq!(rt.state.tab(), WindowTab::Code, "gF stays here");
    // The same text filters the other list.
    click(&mut rt, changed);
    settle(&mut rt);
    assert_eq!(listed(&rt.state), ["gen/file_0002.txt"]);
    text_key(&mut rt, "g");
    text_key(&mut rt, "F");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes, "gF stays here");
    assert!(field_has_focus(&rt, TREE_FILTER_INPUT_KEY));

    rt.update(|s, _| s.clear_list_search());
    click(&mut rt, all_files);
    settle(&mut rt);
    click(&mut rt, "chip-language");
    settle(&mut rt);
    let language = rt.state.tree_filters.language.clone();
    assert!(language.is_some());
    assert!(listed(&rt.state).len() < all);
    // A language is of all files only.
    click(&mut rt, changed);
    settle(&mut rt);
    assert_eq!(listed(&rt.state).len(), rt.state.entries.len());
}

#[test]
fn every_item_keeps_its_text_and_a_new_review_starts_without() {
    let (fx, linked) = open_work_fixture();
    let mut rt = window_of(&fx);
    filter_by(&mut rt, "pric");
    press(&mut rt, Key::Enter, plain());
    rt.update(move |s, _| s.open_worktree_repository(linked));
    settle(&mut rt);
    assert_eq!(rt.state.open_items.items().len(), 2);
    assert_eq!(rt.state.tree_filter_path.text, "");
    assert!(!rt.state.list_is_searched());
    filter_by(&mut rt, "src");
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    for (number, text) in [("1", "pric"), ("2", "src"), ("1", "pric")] {
        press(&mut rt, Key::Text(number.into()), command());
        settle(&mut rt);
        assert_eq!(rt.state.tree_filter_path.text, text);
        assert_eq!(rt.state.tree_filters.path, text);
        assert!(listed(&rt.state).iter().all(|path| path.contains(text)));
    }
    // Reading the changes again is no other review.
    text_key(&mut rt, "r");
    settle(&mut rt);
    assert_eq!(rt.state.tree_filters.path, "pric");
}

// ----- The order ----------------------------------------------------------------------------

#[test]
fn the_menu_chooses_the_order_with_the_pointer_and_with_the_keys() {
    let fx = create_rows_fixture(6);
    let mut rt = window_of(&fx);
    assert_eq!(named(&rt, ORDER_BUTTON_KEY), "Order: Groups");
    for (at, order) in NavViewMode::ALL.into_iter().enumerate().rev() {
        click(&mut rt, ORDER_BUTTON_KEY);
        settle(&mut rt);
        // Whole in the window, under its button.
        let [left, top, width, height] = element_rect(&rt, ORDER_MENU_KEY);
        let button = element_rect(&rt, ORDER_BUTTON_KEY);
        assert!(top >= button[1] + button[3] && top < button[1] + button[3] + 12.0);
        assert!(left >= 0.0 && left <= button[0] && left + width > button[0]);
        assert!(height > 5.0 * 15.0);
        let mut keys = rt.elements().into_iter().filter_map(|e| e.key);
        assert!(keys.all(|key| !key.contains("scrim")), "nothing is dimmed");
        // The one in use has the tick, and only that one.
        let in_use = rt.state.nav_mode;
        for (row, shown) in NavViewMode::ALL.into_iter().enumerate() {
            let prefix = format!("list-order-{row}");
            let ticked = rt
                .elements()
                .iter()
                .any(|e| e.path.contains(&prefix) && e.text.as_deref() == Some("✓"));
            assert_eq!(ticked, shown == in_use, "{shown:?}");
        }
        click(&mut rt, &format!("list-order-{at}"));
        settle(&mut rt);
        assert!(!is_drawn(&rt, ORDER_MENU_KEY));
        assert_eq!(rt.state.nav_mode, order);
        let said = format!("Order: {}", order.label());
        assert_eq!(named(&rt, ORDER_BUTTON_KEY), said);
        assert_eq!(rt.state.status_message.as_deref(), Some(said.as_str()));
    }
    // Down twice from the first, and Enter; then Esc changes nothing.
    click(&mut rt, ORDER_BUTTON_KEY);
    settle(&mut rt);
    press(&mut rt, Key::Down, plain());
    press(&mut rt, Key::Down, plain());
    press(&mut rt, Key::Enter, plain());
    assert_eq!(rt.state.nav_mode, NavViewMode::FlatChurn);
    click(&mut rt, ORDER_BUTTON_KEY);
    settle(&mut rt);
    press(&mut rt, Key::Down, plain());
    press(&mut rt, Key::Escape, plain());
    assert!(!is_drawn(&rt, ORDER_MENU_KEY));
    assert_eq!(rt.state.nav_mode, NavViewMode::FlatChurn);
}

#[test]
fn the_key_and_the_palette_choose_the_order_and_say_it() {
    let fx = create_rows_fixture(6);
    let mut rt = window_of(&fx);
    for order in NavViewMode::ALL.into_iter().cycle().skip(1).take(5) {
        text_key(&mut rt, "t");
        assert_eq!(rt.state.nav_mode, order);
        let said = format!("Order: {}", order.label());
        assert_eq!(rt.state.status_message, Some(said.clone()));
        let offered = rt.state.filtered_palette_entries();
        let offered = offered
            .iter()
            .find(|entry| matches!(entry.action, PaletteAction::SetListOrder(o) if o == order))
            .expect("a command for the order");
        assert_eq!(offered.label.to_lowercase(), said.to_lowercase());
        rt.update(|s, _| s.nav_mode = NavViewMode::TriageGroups);
        rt.update(move |s, _| s.execute_palette_action(PaletteAction::SetListOrder(order)));
        assert_eq!(rt.state.nav_mode, order);
    }
    // All files have no order to choose.
    rt.update(|s, _| s.nav_scope = NavScope::AllFiles);
    settle(&mut rt);
    let order = rt.state.nav_mode;
    text_key(&mut rt, "t");
    assert_eq!(rt.state.nav_mode, order);
    assert!(
        rt.state
            .status_message
            .as_deref()
            .unwrap()
            .contains("by folder")
    );
}

/// Nothing of the header is cut off or lies over something else, in the narrowest list and in a
/// wide one, whatever the order is called.
#[test]
fn the_header_has_room_for_everything_in_a_narrow_list() {
    let fx = create_rows_fixture(224 - 4);
    let mut rt = window_of(&fx);
    let mut forms = std::collections::HashSet::new();
    for width in [220.0, 260.0, 290.0, 420.0] {
        for order in NavViewMode::ALL {
            rt.update(move |s, _| {
                s.nav_width = width;
                s.nav_mode = order;
            });
            settle(&mut rt);
            let case = format!("{width} {order:?}");
            assert_eq!(rt.state.list_width(), width, "{case}");
            let list = element_rect(&rt, TREE_FILTER_INPUT_KEY);
            let mut end = 0.0;
            for key in ["flt-all", "flt-unrev", "flt-stale", ORDER_BUTTON_KEY] {
                let [x, y, w, _] = element_rect(&rt, key);
                assert!(x >= end, "{case}: {key} lies over the one before it");
                assert!(y > list[1] + list[3], "{case}");
                end = x + w;
                let cut = rt
                    .elements()
                    .into_iter()
                    .find(|e| e.path.contains(key) && e.text_cut);
                assert!(cut.is_none(), "{case}: {cut:?}");
            }
            assert!(end <= list[0] + list[2] + 0.5, "{case}: {end} {list:?}");
            let words = format!("Order: {}", order.label());
            assert_eq!(named(&rt, ORDER_BUTTON_KEY), words);
            let written = rt
                .elements()
                .iter()
                .any(|e| e.path.contains(ORDER_BUTTON_KEY) && e.text.as_ref() == Some(&words));
            forms.insert(written);
            // In the width the list starts with, the order it starts with is written out.
            if order == NavViewMode::TriageGroups && width == 290.0 {
                assert!(written);
            }
        }
    }
    assert_eq!(
        forms.len(),
        2,
        "written out, and an icon where it does not fit"
    );
}

#[test]
fn a_file_opened_from_elsewhere_leaves_the_filter_alone() {
    let fx = create_rows_fixture(6);
    let mut rt = window_of(&fx);
    filter_by(&mut rt, "file_0001");
    select(&mut rt, LONG);
    assert_eq!(rt.state.selected_path.as_deref(), Some(LONG));
    assert_eq!(rt.state.tree_filters.path, "file_0001");
    assert_eq!(listed(&rt.state), ["gen/file_0001.txt"]);
}
