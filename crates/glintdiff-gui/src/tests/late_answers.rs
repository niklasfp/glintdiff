//! What the reader does before an answer is there: tabs, items, Home and dialogs while a
//! repository opens, its changes are listed or a file is read. Every answer is held back until
//! the test takes it, so each run is the same.

use super::frame::commit_with_long_message;
use super::open_items::{Reading, active, long_pull_request, open_work_fixture, read_at, reading};
use super::*;
use crate::frame_ui::WindowTab;
use crate::home_ui::HOME_KEY;
use crate::preview::{DIFF_SCROLL_KEY, SOURCE_SCROLL_KEY};
use crate::settings::SETTINGS_PAGE_KEY;

mod asked_since;
mod lines;
mod pane;
mod parts;

/// Lets the next answer in. Returns whether there was one.
fn answer(rt: &mut Runtime<AppState>) -> bool {
    let mut any = false;
    rt.update(|s, _| any = s.release_answer());
    rest(rt);
    assert!(!rt.state.takes_answer(), "an answer that nothing takes");
    any
}

/// Lets every answer in, with the frames in between that a window has.
fn deliver(rt: &mut Runtime<AppState>) {
    let answers = (0..500).take_while(|_| answer(rt)).count();
    assert!(answers < 500, "the answers do not end");
    settle(rt);
}

/// Lets the answer in that opens a repository, and no other one.
fn open_only(rt: &mut Runtime<AppState>) {
    while rt.state.is_opening_repository() {
        assert!(answer(rt));
    }
    assert!(rt.state.entries.is_empty(), "nothing is listed yet");
}

fn item_key(rt: &mut Runtime<AppState>, number: &str) {
    press(rt, Key::Text(number.into()), command());
}

pub(super) fn focused_key(rt: &Runtime<AppState>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

/// The keyboard is in the pane the app says has it, which shows.
fn keyboard_is_in_its_pane(rt: &Runtime<AppState>, when: &str) {
    let pane = rt.state.focused_pane();
    let key = rt.state.pane_element_key(pane);
    assert!(rt.find(key).is_some(), "{key} does not show {when}");
    // `Tab` goes through the buttons of the Overview, which is one pane.
    if rt.state.tab() == WindowTab::Overview {
        let within = |e: &rune::ElementInfo| e.focused && !e.exiting && e.path.contains(key);
        let inside = rt.elements().iter().any(within);
        return assert!(inside, "{:?} has the keyboard {when}", focused_key(rt));
    }
    assert_eq!(focused_key(rt).as_deref(), Some(key), "{pane:?} {when}");
}

fn commit(s: &AppState) -> Option<String> {
    s.history.inspector.as_ref().map(|c| c.detail.oid.clone())
}

/// The commits that are listed, the newest one first.
fn listed_commits(s: &AppState) -> Vec<String> {
    let own = s.history.own.iter().flat_map(|own| &own.entries);
    let listed = own.chain(&s.history.log.entries);
    listed.map(|entry| entry.oid.clone()).collect()
}

/// Opens the commit that is `row`th in the list, with the diff of its first file.
fn open_commit_row(rt: &mut Runtime<AppState>, row: usize) -> String {
    let oid = listed_commits(&rt.state)[row].clone();
    let open = oid.clone();
    rt.update(|s, _| s.open_commit(open, None));
    deliver(rt);
    assert_eq!(commit(&rt.state).as_ref(), Some(&oid));
    oid
}

/// The cursor of the list is on this commit.
fn on_commit(oid: &str) -> crate::commits_ui::ListCursor {
    crate::commits_ui::ListCursor::Commit(oid.to_string())
}

/// The first file `oid` changes.
fn first_file(s: &AppState, oid: &str) -> Option<String> {
    let ws = s.workspace.as_ref()?;
    let detail = ws.commit_detail(oid, &s.external.links).expect("a commit");
    detail.files.first().map(|file| file.path.clone())
}

/// A window on two working trees. The first one has Changed, All files and Commits at different
/// places, the last one in the diff of a commit, and every answer from here on is held back.
fn two_items() -> (Fixture, Runtime<AppState>, [Reading; 3], String) {
    let (fx, linked) = open_work_fixture();
    let mut rt = polled_window(with_an_assistant(fx.config.clone()));
    // The scroll positions are compared to the last bit, in panes as wide as beside icons.
    rt.update(|s, _| s.set_strip_for_scene(false));
    settle(&mut rt);
    rt.update(|s, _| s.open_worktree_repository(linked));
    settle(&mut rt);
    item_key(&mut rt, "1");
    settle(&mut rt);
    read_at(&mut rt, DIFF_SCROLL_KEY, 220);
    let changes = reading(&rt);
    text_key(&mut rt, "4");
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file(PRICING, true));
    settle(&mut rt);
    read_at(&mut rt, SOURCE_SCROLL_KEY, 90);
    let code = reading(&rt);
    text_key(&mut rt, "3");
    settle(&mut rt);
    let commit = open_commit_row(&mut rt, 1);
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    for _ in 0..3 {
        text_key(&mut rt, "j");
    }
    settle(&mut rt);
    let read = reading(&rt);
    rt.update(|s, _| s.hold_answers());
    (fx, rt, [changes, code, read], commit)
}

fn go_there_and_back(rt: &mut Runtime<AppState>) {
    item_key(rt, "2");
    deliver(rt);
    assert_eq!(active(&rt.state).title.name, "feat/linked");
    item_key(rt, "1");
}

/// The item on screen has every place of the first one.
fn has_every_place(rt: &mut Runtime<AppState>, places: &[Reading; 3], open: &str, when: &str) {
    let first = rt.state.tab();
    let mut order = vec![first];
    order.extend(WindowTab::ALL.into_iter().filter(|tab| *tab != first));
    for tab in order {
        text_key(rt, tab.digit());
        deliver(rt);
        assert_eq!(rt.state.tab(), tab, "{when}");
        match tab {
            WindowTab::Overview => {}
            WindowTab::Changes => {
                assert_eq!(rt.state.main_view_mode, MainViewMode::Diff, "{when}");
                assert_eq!(reading(rt), places[0], "Changes {when}");
            }
            WindowTab::Code => {
                assert_eq!(rt.state.main_view_mode, MainViewMode::Source, "{when}");
                assert_eq!(reading(rt), places[1], "Code {when}");
            }
            WindowTab::History => {
                assert_eq!(rt.state.main_view_mode, MainViewMode::Diff, "{when}");
                assert_eq!(commit(&rt.state).as_deref(), Some(open), "{when}");
                assert_eq!(rt.state.history.cursor, on_commit(open), "{when}");
                assert_eq!(reading(rt), places[2], "Commits {when}");
            }
        }
        keyboard_is_in_its_pane(rt, &format!("on {tab:?} {when}"));
    }
}

/// Leaves an item on `left`, comes back to it and presses each tab before its changes are listed.
fn every_tab_key_on_the_way_back_to(left: WindowTab) {
    let (_fx, mut rt, places, open) = two_items();
    for pressed in WindowTab::ALL {
        let when = format!("after {pressed:?} from {left:?}");
        text_key(&mut rt, left.digit());
        deliver(&mut rt);
        go_there_and_back(&mut rt);
        open_only(&mut rt);
        assert_eq!(rt.state.tab(), left, "the tab it was left on");
        text_key(&mut rt, pressed.digit());
        assert_eq!(rt.state.tab(), pressed, "{when}");
        deliver(&mut rt);
        assert_eq!(rt.state.tab(), pressed, "{when}");
        has_every_place(&mut rt, &places, &open, &when);
    }
}

#[test]
fn a_tab_key_on_the_way_back_to_overview_loses_no_place() {
    every_tab_key_on_the_way_back_to(WindowTab::Overview);
}

#[test]
fn a_tab_key_on_the_way_back_to_changes_loses_no_place() {
    every_tab_key_on_the_way_back_to(WindowTab::Changes);
}

#[test]
fn a_tab_key_on_the_way_back_to_code_loses_no_place() {
    every_tab_key_on_the_way_back_to(WindowTab::Code);
}

#[test]
fn a_tab_key_on_the_way_back_to_history_loses_no_place() {
    every_tab_key_on_the_way_back_to(WindowTab::History);
}

#[test]
fn an_item_left_again_after_a_tab_key_and_before_its_changes_keeps_every_place() {
    let (_fx, mut rt, places, open) = two_items();
    for pressed in WindowTab::ALL {
        let when = format!("after {pressed:?}");
        go_there_and_back(&mut rt);
        open_only(&mut rt);
        text_key(&mut rt, pressed.digit());
        go_there_and_back(&mut rt);
        deliver(&mut rt);
        assert_eq!(rt.state.tab(), pressed, "{when}");
        has_every_place(&mut rt, &places, &open, &when);
    }
}

#[test]
fn an_item_of_another_working_tree_comes_back_with_the_keyboard_in_its_pane() {
    let (_fx, mut rt, _, _) = two_items();
    for tab in WindowTab::ALL {
        for pane in [FocusPane::Files, FocusPane::Diff, FocusPane::Inspector] {
            text_key(&mut rt, tab.digit());
            deliver(&mut rt);
            rt.update(|s, tx| s.focus_pane(pane, tx));
            settle(&mut rt);
            let pane = rt.state.focused_pane();
            let when = format!("back on {tab:?} in {pane:?}");
            go_there_and_back(&mut rt);
            deliver(&mut rt);
            assert_eq!(rt.state.focused_pane(), pane, "{when}");
            keyboard_is_in_its_pane(&rt, &when);
            // So the next key is a key of the window, not text.
            let next = if tab == WindowTab::Changes { "4" } else { "2" };
            text_key(&mut rt, next);
            deliver(&mut rt);
            assert_eq!(rt.state.tab().digit(), next, "{when}");
            assert!(rt.state.tree_filters.path.is_empty(), "{when}");
        }
    }
}

#[test]
fn a_dialog_opened_while_an_item_opens_keeps_the_keyboard() {
    let (_fx, mut rt, _, _) = two_items();
    text_key(&mut rt, "2");
    deliver(&mut rt);
    go_there_and_back(&mut rt);
    open_only(&mut rt);
    press(&mut rt, Key::Text("k".into()), command());
    assert!(rt.state.palette_open);
    let field = focused_key(&rt);
    deliver(&mut rt);
    assert!(rt.state.palette_open, "an answer closes no dialog");
    assert_eq!(focused_key(&rt), field);
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    keyboard_is_in_its_pane(&rt, "after the palette");
}

#[test]
fn history_goes_on_with_the_commit_that_was_opened_last() {
    let (_fx, mut rt, _, first) = two_items();
    text_key(&mut rt, "4");
    deliver(&mut rt);
    go_there_and_back(&mut rt);
    deliver(&mut rt);
    // `gc` from Code shows History as it was left, and another commit is opened there.
    text_key(&mut rt, "g");
    text_key(&mut rt, "c");
    deliver(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
    assert_eq!(commit(&rt.state).as_deref(), Some(first.as_str()));
    let second = open_commit_row(&mut rt, 0);
    assert_ne!(second, first);
    text_key(&mut rt, "4");
    deliver(&mut rt);
    text_key(&mut rt, "3");
    deliver(&mut rt);
    assert_eq!(commit(&rt.state).as_deref(), Some(second.as_str()));
    go_there_and_back(&mut rt);
    deliver(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
    assert_eq!(commit(&rt.state).as_deref(), Some(second.as_str()));
}

#[test]
fn history_left_before_its_list_is_there_keeps_its_row() {
    let (_fx, mut rt, places, open) = two_items();
    go_there_and_back(&mut rt);
    open_only(&mut rt);
    // Only the changes are in: the commits are still being read.
    assert!(answer(&mut rt));
    text_key(&mut rt, "2");
    has_every_place(&mut rt, &places, &open, "after a short look at History");
}

#[test]
fn home_opened_while_something_else_is_on_its_way_stays() {
    let fx = create_fixture();
    let key = long_pull_request(&fx);
    commit_with_long_message(&fx.config.repo_path);
    let mut rt = polled_window(with_an_assistant(fx.config.clone()));
    settle(&mut rt);
    let target = key.target();
    rt.update(move |s, _| s.request_target_switch(target));
    settle(&mut rt);
    rt.update(|s, _| s.hold_answers());

    // One commit is a part of the work that is checked out: another review.
    let one = DiffTarget::SingleCommit { rev: "HEAD".into() };
    let asked = one.clone();
    rt.update(|s, _| s.request_target_switch(asked));
    text_key(&mut rt, "Q");
    assert!(rt.state.home.open);
    let keyboard = focused_key(&rt);
    deliver(&mut rt);
    assert!(rt.state.home.open, "Home was asked for after it");
    assert_eq!(focused_key(&rt), keyboard);
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(rt.state.config.target, one);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    keyboard_is_in_its_pane(&rt, "after Home");
}

#[test]
fn home_opened_while_another_repository_opens_stays() {
    let (_fx, mut rt, _, _) = two_items();
    item_key(&mut rt, "2");
    text_key(&mut rt, "Q");
    assert!(rt.state.home.open);
    deliver(&mut rt);
    assert_eq!(active(&rt.state).title.name, "feat/linked");
    assert!(rt.state.home.open, "Home was asked for after it");
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    keyboard_is_in_its_pane(&rt, "after Home");

    // From Home it is what the reader asked to see.
    text_key(&mut rt, "Q");
    item_key(&mut rt, "1");
    deliver(&mut rt);
    assert_eq!(active(&rt.state).title.name, "feat/safe-discount");
    assert!(!rt.state.home.open);
    keyboard_is_in_its_pane(&rt, "from Home");
}

/// Lets the pull request of a row be found and fetched, and none of the answers after it: the
/// other review is asked for and not resolved.
fn until_fetched(rt: &mut Runtime<AppState>) {
    let started = std::time::Instant::now();
    while !rt.state.is_switching_review() {
        assert!(
            started.elapsed().as_secs() < 20,
            "the pull request never came"
        );
        if rt.state.is_opening_repository() {
            assert!(answer(rt));
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        rt.frame(1.0 / 60.0);
    }
    settle(rt);
}

#[test]
fn a_row_opened_from_home_shows_its_overview_when_it_is_there_and_not_before() {
    let fx = create_fixture();
    let mut rt = super::home::home_with_a_fetched_row(&fx);
    text_key(&mut rt, "Q");
    settle(&mut rt);
    text_key(&mut rt, "4");
    settle(&mut rt);
    text_key(&mut rt, "Q");
    settle(&mut rt);
    let review = |rt: &Runtime<AppState>| rt.state.workspace.as_ref().unwrap().target.clone();
    let before = review(&rt);
    rt.update(|s, _| s.hold_answers());
    press(&mut rt, Key::Enter, plain());
    until_fetched(&mut rt);
    // Fetched, and its changes not resolved yet: Home has made room for it, and the review that
    // was under it is as it was.
    assert!(!rt.state.home.open);
    assert_eq!(review(&rt), before);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    while review(&rt) == before {
        assert!(answer(&mut rt), "the pull request never showed");
    }
    assert_eq!(rt.state.tab(), WindowTab::Overview);
    // A tab key before the rest of it is there is the reader's choice.
    text_key(&mut rt, "2");
    deliver(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    keyboard_is_in_its_pane(&rt, "after the row was opened");
}

#[test]
fn home_opened_again_while_a_row_of_it_opens_stays() {
    let fx = create_fixture();
    let mut rt = super::home::home_with_a_fetched_row(&fx);
    rt.update(|s, _| s.hold_answers());
    press(&mut rt, Key::Enter, plain());
    until_fetched(&mut rt);
    let before = rt.state.open_items.items().len();
    // Home again: that was asked for after the row.
    assert!(!rt.state.home.open);
    rt.update(|s, _| s.toggle_home());
    assert!(rt.state.home.open);
    let chosen = rt.state.home_anchor();
    deliver(&mut rt);
    assert!(rt.state.home.open, "Home was asked for after it");
    assert_eq!(rt.state.home_anchor(), chosen);
    assert_eq!(rt.state.open_items.items().len(), before + 1);
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Overview);
    keyboard_is_in_its_pane(&rt, "after Home");
}

#[test]
fn a_worktree_opened_from_home_comes_back_where_it_was_left() {
    use crate::home_ui::HomePlace;

    let (fx, mut rt, places, open) = two_items();
    let second = rt.state.open_items.items()[1].id;
    text_key(&mut rt, "2");
    deliver(&mut rt);
    item_key(&mut rt, "2");
    deliver(&mut rt);
    // Home, and from there the first working tree again.
    text_key(&mut rt, "Q");
    rt.update(|s, _| s.show_home_place(HomePlace::Repositories));
    let first = canonical(&fx.config.repo_path);
    rt.update(move |s, _| s.open_worktree_from_home(&first));
    assert_eq!(rt.state.open_items.active(), Some(second), "not there yet");
    assert!(rt.state.home.open);
    deliver(&mut rt);
    assert!(!rt.state.home.open);
    has_every_place(&mut rt, &places, &open, "from Repositories");
}

// ----- What was asked for and does not come, or comes to something else ----------------------

/// Types `text` into the field keyed `field` as a person does, one key after another.
fn type_into(rt: &mut Runtime<AppState>, field: &'static str) {
    rt.update(move |_, tx| tx.focus_when_shown(field, false));
    rest(rt);
    assert!(field_has_focus(rt, field), "{field}");
}

/// Opens `path` at `line`, as a search match does.
fn open_match(rt: &mut Runtime<AppState>, path: &'static str, line: u32) {
    rt.update(move |s, tx| s.navigate_to_target(path.into(), line, DiffSide::New, true, Some(tx)));
    rest(rt);
}

#[test]
fn a_file_opened_before_the_changes_are_listed_is_the_place_of_its_own_tab() {
    let (_fx, mut rt, places, _) = two_items();
    for (at, on_the_way) in [&[][..], &["1"], &["3"], &["1", "3"]].iter().enumerate() {
        let when = format!("by way of {on_the_way:?}");
        text_key(&mut rt, "4");
        deliver(&mut rt);
        go_there_and_back(&mut rt);
        open_only(&mut rt);
        let line = 1 + at as u32;
        open_match(&mut rt, PRICING_TEST, line);
        for key in *on_the_way {
            text_key(&mut rt, key);
        }
        text_key(&mut rt, "2");
        deliver(&mut rt);
        assert_eq!(rt.state.main_view_mode, MainViewMode::Diff, "{when}");
        assert_eq!(reading(&rt), places[0], "{when}");
        text_key(&mut rt, "4");
        deliver(&mut rt);
        let code = reading(&rt);
        assert_eq!(code.0, PRICING_TEST, "{when}");
        assert_eq!(code.1, Some((DiffSide::New, line)), "{when}");
        text_key(&mut rt, "2");
        deliver(&mut rt);
        assert_eq!(reading(&rt), places[0], "again {when}");
    }
}

#[test]
fn a_file_opened_before_the_changes_are_listed_shows_what_changed_in_it() {
    let (_fx, mut rt, ..) = two_items();
    text_key(&mut rt, "4");
    deliver(&mut rt);
    go_there_and_back(&mut rt);
    open_only(&mut rt);
    open_match(&mut rt, PRICING_TEST, 1);
    deliver(&mut rt);
    let source = rt.state.source_view.as_ref().expect("the file");
    assert_eq!(source.path, PRICING_TEST);
    assert!(source.change.is_some());
}

#[test]
fn a_reload_before_the_changes_are_listed_leaves_every_tab_working() {
    let (_fx, mut rt, places, open) = two_items();
    for tab in WindowTab::ALL {
        let when = format!("reloaded on {tab:?}");
        text_key(&mut rt, tab.digit());
        deliver(&mut rt);
        go_there_and_back(&mut rt);
        open_only(&mut rt);
        text_key(&mut rt, "r");
        deliver(&mut rt);
        has_every_place(&mut rt, &places, &open, &when);
    }
    // With a file on its way as well.
    text_key(&mut rt, "4");
    deliver(&mut rt);
    go_there_and_back(&mut rt);
    open_only(&mut rt);
    open_match(&mut rt, PRICING_TEST, 3);
    text_key(&mut rt, "r");
    deliver(&mut rt);
    assert_eq!(reading(&rt).0, PRICING_TEST);
    text_key(&mut rt, "2");
    deliver(&mut rt);
    assert_eq!(reading(&rt), places[0]);
    text_key(&mut rt, "3");
    deliver(&mut rt);
    assert_eq!(commit(&rt.state).as_deref(), Some(open.as_str()));
    assert!(!rt.state.history.list().is_empty());
}

#[test]
fn changes_that_cannot_be_listed_keep_every_place() {
    let (fx, mut rt, places, open) = two_items();
    let index = fx.config.repo_path.join(".git/index");
    let whole = std::fs::read(&index).unwrap();
    for tab in WindowTab::ALL {
        let when = format!("back on {tab:?}");
        text_key(&mut rt, tab.digit());
        deliver(&mut rt);
        item_key(&mut rt, "2");
        deliver(&mut rt);
        std::fs::write(&index, b"no index").unwrap();
        item_key(&mut rt, "1");
        deliver(&mut rt);
        assert_eq!(active(&rt.state).title.name, "feat/safe-discount");
        assert!(rt.state.entries.is_empty(), "{when}");
        // Code does not need the list. History does not either, but this damage keeps it from
        // reading the commit.
        text_key(&mut rt, "4");
        deliver(&mut rt);
        assert_eq!(reading(&rt), places[1], "{when}");
        text_key(&mut rt, "3");
        deliver(&mut rt);
        assert!(!rt.state.history.list().is_empty(), "{when}");
        text_key(&mut rt, "2");
        deliver(&mut rt);
        assert!(rt.state.shown_path().is_none(), "{when}");
        std::fs::write(&index, &whole).unwrap();
        text_key(&mut rt, "r");
        deliver(&mut rt);
        has_every_place(&mut rt, &places, &open, &when);
    }
}

#[test]
fn a_commit_that_could_not_be_read_is_back_where_it_was_after_a_reload() {
    let (fx, mut rt, places, open) = two_items();
    let index = fx.config.repo_path.join(".git/index");
    let whole = std::fs::read(&index).unwrap();
    item_key(&mut rt, "2");
    deliver(&mut rt);
    std::fs::write(&index, b"no index").unwrap();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
    assert!(rt.state.history.inspector.is_none());
    std::fs::write(&index, &whole).unwrap();
    text_key(&mut rt, "r");
    deliver(&mut rt);
    has_every_place(&mut rt, &places, &open, "after `r` on Commits");
}

#[test]
fn a_commit_that_arrives_leaves_the_keyboard_in_the_filter() {
    use crate::history_ui::COMMIT_FILTER_KEY;
    let (_fx, mut rt, _, _) = two_items();
    let newest = listed_commits(&rt.state)[0].clone();
    rt.update(|s, _| s.press_commit(&newest));
    type_into(&mut rt, COMMIT_FILTER_KEY);
    text_key(&mut rt, "a");
    text_key(&mut rt, "b");
    press(&mut rt, Key::Left, plain());
    deliver(&mut rt);
    assert!(field_has_focus(&rt, COMMIT_FILTER_KEY));
    text_key(&mut rt, "4");
    assert_eq!(rt.state.tab(), WindowTab::History);
    assert_eq!(rt.state.history.filter.text, "a4b", "the caret stays too");
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
}

#[test]
fn a_review_that_arrives_leaves_the_keyboard_in_the_question_box() {
    let (_fx, mut rt, items) = three_items();
    for number in ["1", "3"] {
        item_key(&mut rt, number);
        deliver(&mut rt);
        text_key(&mut rt, "2");
        rt.update(|s, _| s.show_inspector_tab(InspectorTab::Assistant));
        deliver(&mut rt);
    }
    item_key(&mut rt, "1");
    type_into(&mut rt, crate::ASSISTANT_INPUT_KEY);
    text_key(&mut rt, "a");
    deliver(&mut rt);
    assert_eq!(active(&rt.state).id, items[0].id);
    assert!(field_has_focus(&rt, crate::ASSISTANT_INPUT_KEY));
    text_key(&mut rt, "4");
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.assistant_input.text, "a4");
}

#[test]
fn a_repository_that_arrives_leaves_the_keyboard_in_the_field_it_shows_too() {
    let (_fx, mut rt, _, _) = two_items();
    for number in ["2", "1"] {
        item_key(&mut rt, number);
        deliver(&mut rt);
        text_key(&mut rt, "4");
        deliver(&mut rt);
    }
    item_key(&mut rt, "2");
    type_into(&mut rt, crate::TREE_FILTER_INPUT_KEY);
    text_key(&mut rt, "s");
    deliver(&mut rt);
    assert_eq!(active(&rt.state).title.name, "feat/linked");
    text_key(&mut rt, "2");
    assert_eq!(rt.state.tab(), WindowTab::Code, "typed, not a tab key");
    // A field that is gone gives the keyboard to the pane.
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    text_key(&mut rt, "1");
    deliver(&mut rt);
    item_key(&mut rt, "1");
    deliver(&mut rt);
    item_key(&mut rt, "2");
    type_into(&mut rt, crate::TREE_FILTER_INPUT_KEY);
    text_key(&mut rt, "s");
    deliver(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Overview);
    keyboard_is_in_its_pane(&rt, "after the field is gone");
}

/// Home is over the first item while another working tree opens, and that opening ends with
/// no switch. What is asked for from Home then shows.
fn home_gives_way_after(end: impl Fn(&Fixture, &mut Runtime<AppState>)) {
    let (fx, mut rt, items) = three_items();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    end(&fx, &mut rt);
    assert!(!rt.state.dialog_open());
    assert_eq!(active(&rt.state).id, items[0].id);
    assert!(rt.state.home.open, "nothing came: Home stays");
    item_key(&mut rt, "3");
    deliver(&mut rt);
    assert_eq!(active(&rt.state).id, items[2].id);
    assert!(!rt.state.home.open, "it was asked for from Home");
}

#[test]
fn home_gives_way_after_an_opening_that_failed() {
    home_gives_way_after(|fx, rt| {
        let linked = fx._dir.path().join("linked");
        std::fs::rename(&linked, fx._dir.path().join("away")).unwrap();
        item_key(rt, "2");
        text_key(rt, "Q");
        deliver(rt);
    });
}

#[test]
fn home_gives_way_after_an_opening_that_was_called_off() {
    home_gives_way_after(|_, rt| {
        rt.update(|s, _| s.assistant_input = rune::TextEdit::new("Why?".to_string()));
        item_key(rt, "2");
        text_key(rt, "Q");
        deliver(rt);
        assert!(rt.state.switch_awaits_answer());
        press(rt, Key::Escape, plain());
        rt.update(|s, _| s.assistant_input = rune::TextEdit::default());
    });
}

#[test]
fn home_gives_way_after_a_folder_that_was_open_already() {
    home_gives_way_after(|fx, rt| {
        let open = fx.config.repo_path.clone();
        rt.update(move |s, _| s.open_recent(&open));
        text_key(rt, "Q");
        deliver(rt);
    });
}

#[test]
fn home_gives_way_when_the_review_under_it_is_asked_for() {
    let (_fx, mut rt, items) = three_items();
    // The first item is under Home while the comparison is resolved, or the other working tree
    // is opened. Then the first one is asked for again, before or after an answer or two.
    for other in ["3", "2"] {
        for answers in 0..3 {
            let when = format!("{other} was on its way, {answers} answers");
            item_key(&mut rt, "1");
            deliver(&mut rt);
            item_key(&mut rt, other);
            text_key(&mut rt, "Q");
            assert!(rt.state.home.open, "{when}");
            for _ in 0..answers {
                answer(&mut rt);
            }
            assert!(rt.state.home.open, "it was opened since, {when}");
            item_key(&mut rt, "1");
            deliver(&mut rt);
            assert_eq!(active(&rt.state).id, items[0].id, "{when}");
            assert!(!rt.state.home.open, "{when}");
            keyboard_is_in_its_pane(&rt, &when);
        }
    }
}

#[test]
fn an_item_that_was_not_closed_after_all_is_left_as_any_other() {
    let (fx, mut rt, items) = three_items();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    let linked = fx._dir.path().join("linked");
    std::fs::rename(&linked, fx._dir.path().join("away")).unwrap();
    let id = items[0].id;
    rt.update(move |s, _| s.close_item(id));
    deliver(&mut rt);
    assert_eq!(active(&rt.state).id, id, "the one beside it is gone");
    item_key(&mut rt, "3");
    deliver(&mut rt);
    assert_eq!(rt.state.open_items.items().len(), 3);
}

#[test]
fn home_opened_while_the_repository_of_a_pull_request_opens_stays() {
    let fx = create_fixture();
    fetch_pull_request_locally(&fx);
    let other = create_fixture();
    let mut rt = polled_window(with_an_assistant(other.config.clone()));
    settle(&mut rt);
    let repository = fx.config.repo_path.clone();
    rt.update(|s, _| {
        s.hold_answers();
        s.open_pr.starter = offline_opening;
        s.open_repository_for(repository, "7".parse().unwrap());
    });
    text_key(&mut rt, "Q");
    assert!(rt.state.home.open);
    open_only(&mut rt);
    let repository = fx.config.repo_path.canonicalize().unwrap();
    assert_eq!(
        rt.state.config.repo_path.canonicalize().unwrap(),
        repository
    );
    assert!(rt.state.open_pr.open, "the pull request is fetched now");
    assert!(rt.state.home.open, "Home was asked for after it");
    assert!(field_has_focus(
        &rt,
        crate::pull_request_ui::OPEN_PR_INPUT_KEY
    ));
}

#[test]
fn the_history_of_a_file_asked_for_before_the_changes_are_listed_shows() {
    let (_fx, mut rt, places, _) = two_items();
    text_key(&mut rt, "4");
    deliver(&mut rt);
    go_there_and_back(&mut rt);
    open_only(&mut rt);
    open_match(&mut rt, PRICING_TEST, 3);
    text_key(&mut rt, "H");
    assert!(rt.state.file_time_open());
    deliver(&mut rt);
    let time = rt.state.code.time.as_ref().expect("the file's history");
    assert_eq!(time.history.path, PRICING_TEST);
    assert!(!time.history.is_empty());
    assert_eq!(rt.state.shown_path(), Some(PRICING_TEST));
    text_key(&mut rt, "2");
    deliver(&mut rt);
    assert_eq!(reading(&rt), places[0]);
}

#[test]
fn a_commit_asked_for_before_the_changes_are_listed_shows() {
    for tab in WindowTab::ALL {
        let (_fx, mut rt, places, open) = two_items();
        text_key(&mut rt, tab.digit());
        deliver(&mut rt);
        let newest = listed_commits(&rt.state)[0].clone();
        assert_ne!(newest, open);
        go_there_and_back(&mut rt);
        open_only(&mut rt);
        // As a link of the Overview or a line of the blame does.
        let (rev, file) = (newest.clone(), PRICING.to_string());
        rt.update(|s, _| s.show_commit(rev, Some(file)));
        rest(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::History, "{tab:?}");
        deliver(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::History, "{tab:?}");
        assert_eq!(commit(&rt.state), Some(newest), "{tab:?}");
        assert_eq!(rt.state.shown_path(), Some(PRICING), "{tab:?}");
        assert_eq!(pane::fault_in_pane(&rt.state), None, "{tab:?}");
        for (key, place) in [("2", &places[0]), ("4", &places[1])] {
            text_key(&mut rt, key);
            deliver(&mut rt);
            assert_eq!(reading(&rt), *place, "{tab:?}");
        }
    }
}

// ----- Random sequences ----------------------------------------------------------------------

/// The key of the row at the top of the file list.
fn list_top(rt: &Runtime<AppState>) -> String {
    let top = element_rect(rt, crate::focus_ui::NAV_SCROLL_KEY)[1];
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting && e.rect[1] + e.rect[3] > top + 0.5)
        .filter_map(|e| Some((e.rect[1], e.key?)))
        .filter(|(_, key)| key.starts_with("file-row-") || key.starts_with("tree-"))
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .expect("a row")
        .1
}

#[test]
fn the_file_list_stays_at_its_row_however_often_the_tabs_are_visited() {
    let fx = create_fixture();
    for i in 0..150 {
        let file = fx.config.repo_path.join(format!("notes/n{i:03}.txt"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "a note\n").unwrap();
    }
    let pricing = fx.config.repo_path.join("src/pricing.rs");
    let mut code = std::fs::read_to_string(&pricing).unwrap();
    code.extend((0..6).map(|n| format!("\npub fn added_{n}() -> u32 {{\n    {n}\n}}\n")));
    std::fs::write(&pricing, code).unwrap();
    let mut rt = polled_window(with_an_assistant(fx.config.clone()));
    settle(&mut rt);
    let scroll = |rt: &mut Runtime<AppState>, by: f32| {
        let [x, y] = rect_center(element_rect(rt, crate::focus_ui::NAV_SCROLL_KEY));
        rt.wheel(x, y, by);
        settle(rt);
    };
    let visit = |rt: &mut Runtime<AppState>, key: &str| {
        text_key(rt, key);
        settle(rt);
    };
    scroll(&mut rt, -2600.0);
    let changes = list_top(&rt);
    assert!(changes.contains("notes/n0"), "{changes}");
    // The Outline below the list has symbols on every side that has a file.
    assert!(rt.state.symbols.rows().len() > 5);
    visit(&mut rt, "4");
    scroll(&mut rt, -1900.0);
    let code = list_top(&rt);
    assert_ne!(changes, code);

    for keys in [["4", "2"], ["1", "2"], ["3", "2"], ["4", "2"]] {
        for key in keys {
            visit(&mut rt, key);
        }
        assert_eq!(list_top(&rt), changes, "after {keys:?}");
    }
    visit(&mut rt, "4");
    for keys in [["1", "4"], ["3", "4"], ["2", "4"], ["3", "4"]] {
        for key in keys {
            visit(&mut rt, key);
        }
        assert_eq!(list_top(&rt), code, "after {keys:?}");
    }
}

#[test]
fn a_reload_in_history_keeps_the_open_commit_and_the_keyboard() {
    let (_fx, mut rt, _, _) = two_items();
    text_key(&mut rt, "3");
    deliver(&mut rt);
    let open = open_commit_row(&mut rt, 1);
    let pane = rt.state.focused_pane();
    text_key(&mut rt, "r");
    deliver(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
    assert_eq!(commit(&rt.state).as_deref(), Some(open.as_str()));
    assert_eq!(rt.state.focused_pane(), pane);
    keyboard_is_in_its_pane(&rt, "after the reload");
}

/// Numbers that are the same on every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % sides
    }
}

/// Where the reader is in a file. What is `None` is not known until the file has been shown.
#[derive(Clone, Debug)]
struct Spot {
    path: String,
    line: Option<u32>,
    top: Option<(String, f64)>,
    /// The commit whose version of the file it is.
    rev: Option<String>,
    view: Option<MainViewMode>,
}

impl Spot {
    fn of(place: crate::places::MainPlace) -> Self {
        Self {
            path: place.path,
            // `0` stands for a line that is still being worked out.
            line: Some(place.line).filter(|line| *line > 0),
            top: place.top,
            rev: place.rev,
            view: Some(place.view),
        }
    }

    /// `path` at a line and a scroll position that are known when it is there.
    fn somewhere(path: &str, rev: Option<String>) -> Self {
        Self {
            path: path.to_string(),
            line: None,
            top: None,
            rev,
            view: None,
        }
    }

    /// Whether `now` is where this says, as far as it is known.
    fn is(&self, now: &Self) -> bool {
        let top = |a: &(String, f64), b: &(String, f64)| {
            row_shows(&a.0) == row_shows(&b.0) && (a.1 - b.1).abs() < 1.0
        };
        self.path == now.path
            && self.rev == now.rev
            && (self.view.is_none() || self.view == now.view)
            && (self.line.is_none() || self.line == now.line)
            && self
                .top
                .as_ref()
                .is_none_or(|want| now.top.as_ref().is_some_and(|now| top(want, now)))
    }
}

/// What the row `key` shows, whichever layout the diff is drawn in: a line of the new file as
/// `+177`, of the old one as `-5`. The assistant beside the diff leaves room for one column.
fn row_shows(key: &str) -> String {
    let unified = key
        .strip_prefix("diff-row-u-")
        .map(|row| row.replacen("new-", "+", 1).replacen("old-", "-", 1));
    let split = key.strip_prefix("diff-row-s-").and_then(|row| {
        let (old, new) = row.split_once('-')?;
        Some(if new.is_empty() {
            format!("-{old}")
        } else {
            format!("+{new}")
        })
    });
    unified.or(split).unwrap_or_else(|| key.to_string())
}

/// What an item has to come back with: the file, line and scroll position of each side, and the
/// commit that is open on Commits.
#[derive(Clone, Debug)]
struct Kept {
    changes: Option<Spot>,
    code: Option<Spot>,
    /// The commit that is open on Commits; `None` while it is not known which one follows.
    commit: Option<String>,
    /// Where in which of its files; `None` while the commit is on its way, whose first file
    /// shows with it.
    commits: Option<Option<Spot>>,
    /// The row of the list the cursor is on; `None` while it is not known.
    cursor: Option<crate::commits_ui::ListCursor>,
    /// The commits of the file are above it in Code.
    time: bool,
    /// What the search in Code's list is for, and whether it is the side that shows.
    search: Option<(String, bool)>,
}

impl Kept {
    fn is(&self, now: &Self) -> bool {
        let spot = |want: &Option<Spot>, now: &Option<Spot>| match (want, now) {
            (Some(want), Some(now)) => want.is(now),
            (want, now) => want.is_none() && now.is_none(),
        };
        spot(&self.changes, &now.changes)
            && spot(&self.code, &now.code)
            && (self.commit.is_none() || self.commit == now.commit)
            && (self.commits.as_ref().zip(now.commits.as_ref()))
                .is_none_or(|(want, now)| spot(want, now))
            && (self.cursor.is_none() || self.cursor == now.cursor)
            && self.time == now.time
            && self.search == now.search
    }
}

/// The same of the review on screen, wherever it is kept at the moment. Only reads.
fn kept(s: &AppState) -> Kept {
    let (changes, code, commits, history) = s.places_now();
    Kept {
        changes: changes.map(Spot::of),
        code: code.map(Spot::of),
        commit: history.commit.map(|commit| commit.oid),
        commits: Some(commits.map(Spot::of)),
        cursor: Some(history.cursor),
        time: s.code.time.is_some() || s.code.time_again.is_some(),
        search: s
            .search
            .as_ref()
            .and_then(|search| search.query())
            .map(|query| {
                let shows = s.code.list == crate::search_ui::CodeList::Search;
                (query.text.clone(), shows)
            }),
    }
}

struct Expected {
    id: u64,
    tab: WindowTab,
    kept: Kept,
    /// Where Code was in the version of now when an older one was asked for.
    now: Option<Spot>,
    /// The part of the review that was asked for last ([`parts`]). Which file of it Changes
    /// shows is not known until it is there.
    part: Option<DiffTarget>,
    part_arrives: bool,
}

impl Expected {
    /// The commit `oid` was asked for: it comes with its first file.
    fn opens_commit(&mut self, oid: &str) {
        self.kept.cursor = Some(on_commit(oid));
        if self.kept.commit.as_deref() != Some(oid) || self.kept.commits.is_none() {
            self.kept.commits = None;
        }
        self.kept.commit = Some(oid.to_string());
    }

    /// `path` comes into the pane of Code as the item has it.
    fn code_shows(&mut self, spot: Spot) {
        let before = self.kept.code.as_ref().map(|code| code.path.clone());
        self.kept.time &= before.as_deref() == Some(spot.path.as_str());
        self.kept.code = Some(spot);
        self.now = None;
    }
}

/// Scrolls the main pane a little past where it is.
fn scroll_on(rt: &mut Runtime<AppState>, by: f32) {
    let pane = match rt.state.main_view_mode {
        MainViewMode::Diff => DIFF_SCROLL_KEY,
        MainViewMode::Source => SOURCE_SCROLL_KEY,
    };
    let [x, y] = rect_center(element_rect(rt, pane));
    rt.wheel(x, y, by);
    settle(rt);
}

/// Where the files at a commit are among the [`items`] that are played on.
const FILES: usize = 3;

/// [`three_items`], and the files at the first commit, which have no tab of a review.
fn items() -> (Fixture, Runtime<AppState>, Vec<Expected>) {
    let (fx, mut rt, mut expected) = three_items();
    let first = Command::new("git")
        .args(["rev-list", "--max-parents=0", "HEAD"])
        .current_dir(&fx.config.repo_path)
        .output()
        .unwrap();
    let first = String::from_utf8(first.stdout).unwrap().trim().to_string();
    let browse = glintdiff_core::refs::BrowseRef::of_commit(&first);
    // Opened from the first item, which is the one it leads back to.
    item_key(&mut rt, "1");
    deliver(&mut rt);
    rt.update(move |s, _| s.request_browse(browse));
    deliver(&mut rt);
    rt.update(|s, _| s.open_repo_file(PRICING, true));
    deliver(&mut rt);
    assert!(rt.state.is_read_only_browse());
    text_key(&mut rt, "3");
    deliver(&mut rt);
    open_commit_row(&mut rt, 0);
    deliver(&mut rt);
    text_key(&mut rt, "4");
    deliver(&mut rt);
    scroll_on(&mut rt, -30.0);
    expected.push(Expected {
        id: active(&rt.state).id,
        tab: WindowTab::Code,
        kept: kept(&rt.state),
        now: None,
        part: None,
        part_arrives: false,
    });
    assert_eq!(rt.state.open_items.items().len(), 4);
    (fx, rt, expected)
}

/// A window on two working trees and a comparison, each with a place in every tab.
fn three_items() -> (Fixture, Runtime<AppState>, Vec<Expected>) {
    let (fx, linked) = open_work_fixture();
    let mut rt = polled_window(with_an_assistant(fx.config.clone()));
    // The scroll positions are compared to the last bit, in panes as wide as beside icons.
    rt.update(|s, _| s.set_strip_for_scene(false));
    settle(&mut rt);
    rt.update(|s, _| s.open_worktree_repository(linked));
    settle(&mut rt);
    item_key(&mut rt, "1");
    settle(&mut rt);
    let linked = rt.state.worktrees.iter().find(|w| !w.is_current);
    let linked = linked.expect("the linked worktree").key();
    rt.update(move |s, _| s.compare_worktree(&linked));
    settle(&mut rt);
    let mut expected = Vec::new();
    for (at, line) in [(1, 210), (2, 150), (3, 2)] {
        item_key(&mut rt, &at.to_string());
        settle(&mut rt);
        text_key(&mut rt, "2");
        settle(&mut rt);
        rt.update(|s, tx| {
            let path = s.entries[0].stat.path.clone();
            s.navigate_to_target(path, line, DiffSide::New, true, Some(tx));
        });
        settle(&mut rt);
        scroll_on(&mut rt, -40.0);
        text_key(&mut rt, "4");
        settle(&mut rt);
        rt.update(|s, _| s.open_repo_file(if at == 3 { PRICING_TEST } else { PRICING }, true));
        settle(&mut rt);
        rt.update(|s, tx| {
            let path = s.shown_path().unwrap().to_string();
            s.navigate_to_target(path, 60 * at as u32, DiffSide::New, true, Some(tx));
        });
        settle(&mut rt);
        scroll_on(&mut rt, -30.0);
        text_key(&mut rt, "3");
        settle(&mut rt);
        open_commit_row(&mut rt, at % 2);
        rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
        text_key(&mut rt, "j");
        settle(&mut rt);
        let kept = kept(&rt.state);
        let known = |spot: &Option<Spot>| spot.as_ref().is_some_and(|s| s.top.is_some());
        assert!(known(&kept.changes) && known(&kept.code) && kept.commit.is_some());
        assert!(kept.commits.as_ref().is_some_and(known));
        expected.push(Expected {
            id: active(&rt.state).id,
            tab: WindowTab::History,
            kept,
            now: None,
            part: None,
            part_arrives: false,
        });
    }
    rt.update(|s, _| {
        // Home has rows to walk. No host is asked: there is no provider.
        use glintdiff_core::review_queue::sample::{SampleQueue, sample_queue};
        s.fill_review_queue(sample_queue(SampleQueue::LocalFirst));
        s.hold_answers();
    });
    (fx, rt, expected)
}

/// The steps of a tab of its own, as often as each is here.
const CODE_STEPS: [&str; 12] = [
    "time",
    "time",
    "<",
    "<",
    "o",
    ">",
    "search",
    "search",
    "match",
    "match",
    "end search",
    "back",
];
const COMMITS_STEPS: [&str; 12] = [
    "commit j",
    "commit j",
    "commit j",
    "commit j",
    "commit k",
    "commit k",
    "commit Enter",
    "commit Enter",
    "commit move",
    "commit move",
    "message",
    "back",
];

/// A window that is played on, and what it has to show after every single step.
struct Play {
    rt: Runtime<AppState>,
    items: Vec<Expected>,
    steps: Vec<String>,
    /// The item that was asked for last, and the one the review on its way is of.
    wanted: usize,
    reload_of: usize,
    /// Home shows. It is opened by `Q` and closed by `Esc`. What is asked for from it closes
    /// it too, also the review it covers and whatever was asked for before Home was opened: a
    /// review of the open repository at once, another repository when it is there, unless Home
    /// was opened again since. Nothing else closes it, and nothing opens it.
    home: bool,
    home_until_open: bool,
    /// Settings show, over the review or over Home. What closes Home closes them, by the same
    /// rule: they stay when they were opened after what arrives was asked for, also when the
    /// Home below them does not.
    settings: bool,
    settings_until_open: bool,
    /// Where Home is and the row it chose. Only its own keys change them.
    at_home: AtHome,
}

type AtHome = (
    crate::home_ui::HomePlace,
    usize,
    Option<glintdiff_core::review_queue::QueueItemKey>,
);

fn at_home(s: &AppState) -> AtHome {
    (s.home_place(), s.queue.view_index(), s.home_anchor())
}

impl Play {
    /// The last steps, for the message of a check that fails.
    fn last(&self) -> String {
        let from = self.steps.len().saturating_sub(12);
        format!(
            "step {}: {}",
            self.steps.len(),
            self.steps[from..].join(" ")
        )
    }

    fn item(&mut self) -> &mut Expected {
        let id = active(&self.rt.state).id;
        self.items.iter_mut().find(|item| item.id == id).unwrap()
    }

    fn waits(&self) -> bool {
        self.rt.state.is_loading() || self.rt.state.is_opening_repository()
    }

    fn check(&mut self) {
        let last = self.last();
        let now = kept(&self.rt.state);
        assert_eq!(self.rt.state.home.open, self.home, "Home, {last}");
        assert_eq!(
            self.rt.state.settings.open, self.settings,
            "Settings, {last}"
        );
        assert_eq!(at_home(&self.rt.state), self.at_home, "{last}");
        assert_eq!(self.rt.state.open_items.items().len(), 4, "{last}");
        let tab = self.rt.state.tab();
        let settled = !self.waits() && self.rt.state.shown_file_is_current();
        let resolved = self.rt.state.workspace.as_ref().unwrap().target.clone();
        // Code shows the file as it is in the part, which can be shorter than the line it was at.
        let lines = self.rt.state.source_lines().len() as u32;
        let code_shows = tab == WindowTab::Code && self.rt.state.pending_load().is_none();
        let item = self.item();
        let too_short = |code: &Spot| code.line.is_some_and(|line| line > lines);
        if code_shows
            && lines > 0
            && item.part.is_some()
            && item.kept.code.as_ref().is_some_and(too_short)
        {
            item.kept.code.clone_from(&now.code);
        }
        if item.part_arrives {
            item.kept.changes.clone_from(&now.changes);
            item.part_arrives = !(settled && tab == WindowTab::Changes);
        }
        if settled && let Some(part) = &item.part {
            assert_eq!(&resolved, part, "the part of item {}, {last}", item.id);
        }
        assert_eq!(tab, item.tab, "item {}, {last}", item.id);
        assert!(
            item.kept.is(&now),
            "item {} has {now:#?}\nnot {:#?}\n{last}",
            item.id,
            item.kept
        );
        if settled && tab == WindowTab::History && item.kept.commits.is_none() {
            // The commit is there: so is the first of its files.
            item.kept.commits.clone_from(&now.commits);
            let oid = now.commit.clone().expect("a commit is open");
            let shows = now.commits.clone().flatten();
            let first = first_file(&self.rt.state, &oid);
            assert_eq!(
                shows.map(|spot| (spot.path, spot.rev)),
                first.map(|path| (path, Some(oid))),
                "{last}"
            );
        }
        let item = self.item();
        if settled {
            // What a file that was just opened starts at is known now.
            let mut unknown = None;
            let of_commit = item.kept.commits.as_mut().unwrap_or(&mut unknown);
            for (on, want, now) in [
                (WindowTab::Changes, &mut item.kept.changes, now.changes),
                (WindowTab::Code, &mut item.kept.code, now.code),
                (WindowTab::History, of_commit, now.commits.flatten()),
            ] {
                if on == tab
                    && want
                        .as_ref()
                        .is_some_and(|w| w.top.is_none() || w.line.is_none() || w.view.is_none())
                {
                    *want = now;
                }
            }
        }
        if self.rt.state.dialog_open() {
            return;
        }
        if self.settings {
            let focused = focused_key(&self.rt);
            assert_eq!(focused.as_deref(), Some(SETTINGS_PAGE_KEY), "{last}");
        } else if self.home {
            assert_eq!(focused_key(&self.rt).as_deref(), Some(HOME_KEY), "{last}");
        } else {
            keyboard_is_in_its_pane(&self.rt, &last);
        }
    }

    /// One answer, or none, arrived.
    fn answered(&mut self) {
        let last = self.last();
        assert!(
            !self.rt.state.switch_awaits_answer(),
            "nothing is unsaved, {last}"
        );
        if !self.rt.state.is_opening_repository() {
            self.home &= !std::mem::take(&mut self.home_until_open);
            self.settings &= !std::mem::take(&mut self.settings_until_open);
        }
    }

    fn all_answers(&mut self) {
        deliver(&mut self.rt);
        self.answered();
        deliver(&mut self.rt);
        let last = self.last();
        let s = &self.rt.state;
        if s.repository_waits_for_dialog() {
            return;
        }
        assert_eq!(active(s).id, self.items[self.wanted].id, "{last}");
        match s.tab() {
            WindowTab::Changes => assert_eq!(s.main_view_mode, MainViewMode::Diff, "{last}"),
            WindowTab::History => assert_eq!(s.main_view_mode, MainViewMode::Diff, "{last}"),
            WindowTab::Code => {}
            WindowTab::Overview => return,
        }
        assert!(
            s.shown_path().is_some(),
            "{:?} shows no file, commit {:?} (on its way: {}), selected {:?}, {last}",
            s.tab(),
            s.history.open_oid(),
            s.history.opening.is_some(),
            s.selected_path,
        );
        assert!(s.shown_file_is_current(), "{last}");
        assert_eq!(pane::fault_in_pane(s), None, "{last}");
    }

    /// The repository on its way does not come: the review stays, or the one that is resolved.
    fn does_not_come(&mut self) {
        self.home_until_open = false;
        self.settings_until_open = false;
        self.wanted = if self.rt.state.is_switching_review() {
            self.reload_of
        } else {
            let id = active(&self.rt.state).id;
            self.items.iter().position(|item| item.id == id).unwrap()
        };
    }

    fn item_key(&mut self, at: usize) {
        item_key(&mut self.rt, &(at + 1).to_string());
        self.wanted = at;
        if self.rt.state.switch_awaits_answer() {
            return;
        }
        self.home_until_open = self.home && self.rt.state.is_opening_repository();
        self.home &= self.home_until_open;
        self.settings_until_open = self.settings && self.rt.state.is_opening_repository();
        self.settings &= self.settings_until_open;
        if self.rt.state.is_switching_review() && !self.rt.state.is_opening_repository() {
            self.reload_of = at;
        }
    }

    /// Home on top of whatever shows. From Settings over Home it is only the way back.
    fn go_home(&mut self) {
        text_key(&mut self.rt, "Q");
        self.leave_settings();
        if !self.home {
            self.home = true;
            self.home_until_open = false;
        }
    }

    fn leave_settings(&mut self) {
        self.settings = false;
        self.settings_until_open = false;
    }

    /// Another line of the file in the pane, or another commit.
    fn read_on(&mut self, dice: &mut Dice) {
        match self.rt.state.tab() {
            WindowTab::Overview => {}
            WindowTab::Changes | WindowTab::Code => {
                let path = self.rt.state.shown_path().expect("a file").to_string();
                let line = dice.roll(100) as u32 + 1;
                let at = path.clone();
                self.rt.update(|s, tx| {
                    s.navigate_to_target(at, line, DiffSide::New, true, Some(tx));
                });
                settle(&mut self.rt);
                if self.waits() {
                    // The file is read again to show that line, which it may not have.
                    let rev = self.rt.state.main_place().and_then(|place| place.rev);
                    let spot = Some(Spot::somewhere(&path, rev));
                    match self.rt.state.tab() {
                        WindowTab::Changes => self.item().kept.changes = spot,
                        _ => self.item().kept.code = spot,
                    }
                    return;
                }
                scroll_on(&mut self.rt, -(dice.roll(60) as f32));
            }
            WindowTab::History => {
                let commits = listed_commits(&self.rt.state).len().min(2) as u64;
                if commits == 0 {
                    return;
                }
                open_commit_row(&mut self.rt, dice.roll(commits) as usize);
            }
        }
        let now = kept(&self.rt.state);
        self.item().kept = now;
    }

    /// Opens a file, whatever is on its way.
    fn open_file(&mut self, dice: &mut Dice) {
        // The first commit has a short text.
        let line = dice.roll(if self.on_files() { 3 } else { 4 }) as u32 + 1;
        match self.rt.state.tab() {
            WindowTab::Code => {
                // Nor does it have the test.
                let count = if self.on_files() { 1 } else { 2 };
                let path = [PRICING, PRICING_TEST][dice.roll(count) as usize];
                self.rt.update(move |s, tx| {
                    s.navigate_to_line_now(path.into(), line, None, true, Some(tx));
                });
                rest(&mut self.rt);
                let spot = Spot {
                    line: Some(line),
                    ..Spot::somewhere(path, None)
                };
                self.item().code_shows(spot);
            }
            WindowTab::Changes if !self.rt.state.entries.is_empty() => {
                let at = dice.roll(self.rt.state.entries.len() as u64) as usize;
                let path = self.rt.state.entries[at].stat.path.clone();
                let same = kept(&self.rt.state).changes.is_some_and(|c| c.path == path);
                let file = path.clone();
                self.rt.update(move |s, _| s.select_file(&file));
                rest(&mut self.rt);
                if !same {
                    self.item().kept.changes = Some(Spot::somewhere(&path, None));
                }
            }
            _ => {}
        }
    }

    /// The newest commit of the review, as a link to it shows it from wherever the reader is.
    fn show_newest(&mut self) {
        let context = self.rt.state.workspace.as_ref().map(|ws| &ws.context);
        let head = context.and_then(|context| context.head_oid.clone());
        let Some(oid) = head.filter(|_| self.rt.state.has_worker()) else {
            return;
        };
        let rev = oid.clone();
        self.rt.update(|s, _| s.show_commit(rev, None));
        rest(&mut self.rt);
        let item = self.item();
        item.tab = WindowTab::History;
        item.opens_commit(&oid);
        // Also of a commit that was open it is the first file that shows.
        item.kept.commits = None;
    }

    /// `o` on Code: a changed file as its diff, or its text again.
    fn other_view(&mut self) {
        let waits = self.waits();
        let s = &self.rt.state;
        let Some(place) = s.main_place().filter(|_| !waits) else {
            return;
        };
        let changed = s.is_change(&place.path) && place.rev.is_none();
        if !changed || s.is_read_only_browse() || !s.shown_file_is_current() {
            return;
        }
        text_key(&mut self.rt, "o");
        let view = match place.view {
            MainViewMode::Diff => MainViewMode::Source,
            MainViewMode::Source => MainViewMode::Diff,
        };
        let spot = Spot::somewhere(&place.path, None);
        self.item().code_shows(Spot {
            view: Some(view),
            ..spot
        });
    }

    /// `H` on Code: the commits of the file above it, or away again with the older version.
    fn time(&mut self) {
        let shown = self.rt.state.main_place().is_some();
        text_key(&mut self.rt, "H");
        let item = self.item();
        if !item.kept.time {
            item.kept.time = shown;
            if let Some(code) = &mut item.kept.code
                && code.view == Some(MainViewMode::Diff)
            {
                // The commits are above the text of the file, which takes the place of its diff.
                *code = Spot {
                    view: Some(MainViewMode::Source),
                    ..Spot::somewhere(&code.path, None)
                };
            }
            return;
        }
        item.kept.time = false;
        if item
            .kept
            .code
            .as_ref()
            .is_some_and(|code| code.rev.is_some())
        {
            item.kept.code = item.now.take();
        }
    }

    /// `<` or `>` on Code, with the commits above the file.
    fn version(&mut self, older: bool) {
        let commits: Vec<(String, String)> = {
            let time = self.rt.state.code.time.as_ref();
            let entries = time.map(|time| time.history.entries.iter());
            let entries = entries.into_iter().flatten();
            entries.map(|e| (e.oid.clone(), e.path.clone())).collect()
        };
        text_key(&mut self.rt, if older { "<" } else { ">" });
        let item = self.item();
        let Some(code) = item.kept.code.clone().filter(|_| item.kept.time) else {
            return;
        };
        let at = (code.rev.as_ref()).map(|rev| commits.iter().position(|(oid, _)| oid == rev));
        let to = match (at, older) {
            (None, true) => Some(0),
            (Some(Some(at)), true) => Some(at + 1),
            (Some(Some(at)), false) if at > 0 => Some(at - 1),
            // Of a version whose commit is not read yet the version of now is the one after.
            (Some(_), false) => {
                item.kept.code = item.now.take().map(|now| Spot::somewhere(&now.path, None));
                return;
            }
            (Some(None), true) => Some(0),
            (None, false) => None,
        };
        let Some((oid, path)) = to.and_then(|to| commits.get(to).cloned()) else {
            return;
        };
        if code.rev.is_none() {
            item.now = Some(code);
        }
        if item.kept.code.as_ref().and_then(|code| code.rev.as_ref()) != Some(&oid) {
            item.kept.code = Some(Spot::somewhere(&path, Some(oid)));
        }
    }

    /// `j` or `k` in the list of Commits: a file shows as the cursor gets to it, a commit waits
    /// for `Enter`.
    fn commit_step(&mut self, down: bool) {
        self.rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
        let open = self.rt.state.history.open_oid().map(str::to_string);
        text_key(&mut self.rt, if down { "j" } else { "k" });
        let cursor = self.rt.state.history.cursor.clone();
        let item = self.item();
        if item.kept.cursor.as_ref() == Some(&cursor) {
            return;
        }
        if let crate::commits_ui::ListCursor::File(path) = &cursor {
            let shown = item.kept.commits.clone().flatten();
            let rev = open.expect("a file is listed under its commit");
            // The commit that is on its way comes with its own file later.
            let opening = item.kept.commit.as_ref() != Some(&rev);
            if !opening && !shown.is_some_and(|spot| spot.path == *path) {
                item.kept.commits = Some(Some(Spot::somewhere(path, Some(rev))));
            }
        }
        item.kept.cursor = Some(cursor);
    }

    /// `Enter` on a commit of the list opens it, or folds its files away when it is open.
    fn commit_enter(&mut self) {
        self.rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
        rest(&mut self.rt);
        let crate::commits_ui::ListCursor::Commit(oid) = self.rt.state.history.cursor.clone()
        else {
            return;
        };
        let history = &self.rt.state.history;
        let opens = history.open_oid() != Some(oid.as_str()) || history.opening.is_some();
        let list = history.list();
        let listed = list.position(&history.cursor).is_some();
        press(&mut self.rt, Key::Enter, plain());
        if !listed {
            // Its row is still to come: the key puts the cursor on one that is there.
            let cursor = self.rt.state.history.cursor.clone();
            self.item().kept.cursor = Some(cursor);
        } else if opens {
            self.item().opens_commit(&oid);
            self.item().kept.commits = None;
        }
    }

    /// Another line of the diff of the commit.
    fn commit_move(&mut self, dice: &mut Dice) {
        let opening = self.rt.state.history.opening.is_some();
        if self.waits() || opening || !self.rt.state.shown_file_is_current() {
            return;
        }
        self.rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
        for _ in 0..=dice.roll(6) {
            text_key(&mut self.rt, if dice.roll(3) == 0 { "k" } else { "j" });
        }
        settle(&mut self.rt);
        let now = kept(&self.rt.state);
        self.item().kept.commits = now.commits;
    }

    /// Searches the repository from the keyboard, and gives the list the keyboard.
    fn search(&mut self, dice: &mut Dice) {
        // It can be the one that was asked last.
        let query = ["price", "discount"][dice.roll(2) as usize];
        let before = self.rt.state.search.as_ref().map(|search| search.seq);
        text_key(&mut self.rt, "g");
        text_key(&mut self.rt, "/");
        if !field_has_focus(&self.rt, crate::SEARCH_INPUT_KEY) {
            settle(&mut self.rt);
        }
        press(&mut self.rt, Key::Text("a".into()), command());
        text_key(&mut self.rt, query);
        press(&mut self.rt, Key::Enter, plain());
        let asked = self.rt.state.search.as_ref().map(|search| search.seq);
        assert_ne!(asked, before, "{query} was asked");
        self.rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
        rest(&mut self.rt);
        self.item().kept.search = Some((query.to_string(), true));
    }

    /// The next match of the search, once it has any.
    fn next_match(&mut self) {
        // The answers of the search are held back like the worker's.
        if self.rt.state.search.as_ref().is_some_and(|s| s.running) {
            wait_for_search(&mut self.rt);
            rest(&mut self.rt);
        }
        let any = |s: &AppState| s.search.as_ref().is_some_and(|s| !s.results.is_empty());
        if !self.rt.state.search_list_shown() || !any(&self.rt.state) {
            return;
        }
        self.rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
        text_key(&mut self.rt, "j");
        let found = self.rt.state.search.as_ref().unwrap();
        let found = found.selected_match().unwrap();
        let spot = Spot {
            line: Some(found.line),
            ..Spot::somewhere(&found.path.clone(), None)
        };
        self.item().code_shows(spot);
    }

    fn close_search(&mut self) {
        if self.rt.state.search_list_shown() {
            self.rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
            press(&mut self.rt, Key::Escape, plain());
            self.item().kept.search = None;
        }
    }

    /// Browses the repository at the commit whose version of the file shows, or goes back to
    /// the work itself.
    /// `Esc` on Code: from a commit to the changes, and from the files at one to the item they
    /// were opened from. From All files it is a step back to the changes as well, unless
    /// something of Code is open that it closes first.
    fn back_to_review(&mut self) {
        let s = &self.rt.state;
        let code = s.tab() == WindowTab::Code;
        let closes = s.code.time.is_some() || s.search_list_shown();
        if code && closes {
            return;
        }
        let files = self.on_files();
        self.rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
        press(&mut self.rt, Key::Escape, plain());
        if files {
            self.wanted = 0;
            self.reload_of = 0;
        } else {
            self.item().tab = WindowTab::Changes;
        }
    }

    /// The files at a commit are on screen: nothing there is under review.
    fn on_files(&self) -> bool {
        active(&self.rt.state).id == self.items[FILES].id
    }

    /// Types into a field of the tab while an answer arrives. What is typed is text, also in the
    /// field of the review that arrives, for as long as the field is on screen.
    fn type_text(&mut self, dice: &mut Dice) {
        let field = match self.rt.state.tab() {
            WindowTab::Overview => return,
            WindowTab::History => crate::history_ui::COMMIT_FILTER_KEY,
            WindowTab::Code if dice.roll(2) == 0 && !self.rt.state.search_list_shown() => {
                crate::TREE_FILTER_INPUT_KEY
            }
            // A question that is not sent keeps a repository from coming: see `call_off`.
            _ if self.rt.state.is_opening_repository() => return,
            WindowTab::Changes | WindowTab::Code => {
                self.rt
                    .update(|s, _| s.show_inspector_tab(InspectorTab::Assistant));
                rest(&mut self.rt);
                crate::ASSISTANT_INPUT_KEY
            }
        };
        type_into(&mut self.rt, field);
        text_key(&mut self.rt, "a");
        for _ in 0..=dice.roll(3) {
            answer(&mut self.rt);
            self.answered();
            if self.rt.state.dialog_open() || self.rt.find(field).is_none() {
                break;
            }
            let last = self.last();
            assert!(field_has_focus(&self.rt, field), "{field}, {last}");
            let tab = self.rt.state.tab();
            text_key(&mut self.rt, "4");
            assert_eq!(
                self.rt.state.tab(),
                tab,
                "a letter ran as a command, {last}"
            );
        }
        self.rt.update(|s, tx| {
            s.tree_filter_path.clear();
            s.sync_tree_filter_path();
            s.history.filter.clear();
            s.assistant_input.clear();
            let pane = s.focused_pane();
            s.focus_pane(pane, tx);
        });
        rest(&mut self.rt);
    }

    /// Asks for another item with text that is not sent, and keeps the text.
    fn call_off(&mut self, dice: &mut Dice) {
        self.rt
            .update(|s, _| s.assistant_input = rune::TextEdit::new("Why?".to_string()));
        let at = (self.wanted + 1 + dice.roll(3) as usize) % 4;
        self.item_key(at);
        if !self.home && !self.rt.state.dialog_open() && dice.roll(2) == 0 {
            self.go_home();
        }
        while !self.rt.state.switch_awaits_answer() {
            assert!(answer(&mut self.rt), "{}", self.last());
        }
        press(&mut self.rt, Key::Escape, plain());
        self.does_not_come();
        self.rt
            .update(|s, _| s.assistant_input = rune::TextEdit::default());
        rest(&mut self.rt);
    }

    fn step(&mut self, dice: &mut Dice) {
        let dialog = self.rt.state.dialog_open();
        let (home, waits) = (self.home || self.settings, self.waits());
        let on_code = !home && self.rt.state.tab() == WindowTab::Code;
        let on_commits = !home && self.rt.state.tab() == WindowTab::History;
        let step = match dice.roll(46) {
            0..=7 => "answer",
            8 => "all",
            _ if dialog => "Esc",
            9..=13 if self.settings => "Esc",
            9..=13 if !home => WindowTab::ALL[dice.roll(4) as usize].digit(),
            9..=11 => ["j", "k", "]", "["][dice.roll(4) as usize],
            12..=13 => "⌘b",
            14..=16 => ["⌘1", "⌘2", "⌘3", "⌘4"][dice.roll(4) as usize],
            17 if home => "Esc",
            17 => "Q",
            18 if !home => "Tab",
            19 => "⌘k",
            20 => "⌘,",
            21..=22 if !home => "r",
            23..=24 if !home => "open",
            25 if !home => "newest",
            26..=28 if !home => "type",
            29 => "gone",
            30 if !waits => "call off",
            at @ 34..=45 if on_code => CODE_STEPS[at as usize - 34],
            at @ 34..=45 if on_commits => COMMITS_STEPS[at as usize - 34],
            34..=45 if !home => ["3", "4"][dice.roll(2) as usize],
            31.. if !home && !waits => "move",
            _ => "⌘l",
        };
        self.steps.push(step.to_string());
        match step {
            "answer" => {
                answer(&mut self.rt);
                self.answered();
            }
            "all" => self.all_answers(),
            "Esc" => {
                press(&mut self.rt, Key::Escape, plain());
                if self.settings && !dialog {
                    self.leave_settings();
                } else {
                    self.home &= dialog;
                    self.home_until_open &= self.home;
                }
            }
            "Q" => self.go_home(),
            "⌘," => {
                press(&mut self.rt, Key::Text(",".into()), command());
                let opens = !self.settings;
                self.leave_settings();
                self.settings = opens;
            }
            "j" | "k" | "]" | "[" => {
                text_key(&mut self.rt, step);
                self.at_home = at_home(&self.rt.state);
            }
            "Tab" => press(&mut self.rt, Key::Tab, plain()),
            "r" => text_key(&mut self.rt, "r"),
            "open" => self.open_file(dice),
            "newest" => self.show_newest(),
            "type" => self.type_text(dice),
            "commit j" | "commit k" => self.commit_step(step == "commit j"),
            "commit Enter" => self.commit_enter(),
            "commit move" => self.commit_move(dice),
            "message" => text_key(&mut self.rt, "i"),
            "back" => self.back_to_review(),
            "time" => self.time(),
            "o" => self.other_view(),
            "<" | ">" => self.version(step == "<"),
            "search" => self.search(dice),
            "match" => self.next_match(),
            "end search" => self.close_search(),
            "gone" => {
                self.rt
                    .update(|s, _| s.open_recent(Path::new("/nowhere/at/all")));
                rest(&mut self.rt);
                self.does_not_come();
            }
            "call off" => self.call_off(dice),
            "move" => self.read_on(dice),
            digit @ ("1" | "2" | "4" | "3") => {
                let tab = WindowTab::from_digit(digit).unwrap();
                text_key(&mut self.rt, digit);
                if !(self.on_files() && tab.is_of_review()) {
                    self.item().tab = tab;
                }
            }
            chord => {
                let key = chord.trim_start_matches('⌘');
                match key.parse::<usize>() {
                    Ok(number) => self.item_key(number - 1),
                    Err(_) => press(&mut self.rt, Key::Text(key.into()), command()),
                }
            }
        }
        self.check();
    }
}

fn play(seed: u64, count: usize) {
    play_on(seed, count, false);
}

/// With `parts`, another part of the review is chosen now and then.
fn play_on(seed: u64, count: usize, parts: bool) {
    let (_fx, rt, items) = items();
    let mut dice = Dice(seed);
    let mut play = Play {
        at_home: at_home(&rt.state),
        rt,
        items,
        steps: Vec::new(),
        wanted: FILES,
        reload_of: FILES,
        home: false,
        home_until_open: false,
        settings: false,
        settings_until_open: false,
    };
    for _ in 0..count {
        if parts && dice.roll(4) == 0 {
            play.choose_part(&mut dice);
        }
        play.step(&mut dice);
    }
    while play.rt.state.dialog_open() {
        press(&mut play.rt, Key::Escape, plain());
    }
    play.all_answers();
    play.check();
}

#[test]
fn random_keys_and_late_answers_lose_no_place() {
    play(0x9e37_79b9, 90);
}

#[test]
fn other_random_keys_and_late_answers_lose_no_place() {
    play(0x1234_5678, 90);
}

#[test]
fn more_random_keys_and_late_answers_lose_no_place() {
    play(0xdead_beef, 90);
}

#[test]
fn a_file_on_its_way_loses_no_place() {
    // A commit is asked for while a file is still on its way into the pane.
    play(900_010, 90);
}

#[test]
fn still_more_random_keys_and_late_answers_lose_no_place() {
    play(0x0bad_cafe, 90);
}
