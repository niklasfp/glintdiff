//! What the reader does before an answer is there: tabs, items, Home and dialogs while a
//! repository opens, its changes are listed or a file is read. Every answer is held back until
//! the test takes it, so each run is the same.

use super::frame::commit_with_long_message;
use super::open_items::{Reading, active, long_pull_request, open_work_fixture, read_at, reading};
use super::*;
use crate::frame_ui::WindowTab;
use crate::home_ui::HOME_KEY;
use crate::preview::{DIFF_SCROLL_KEY, SOURCE_SCROLL_KEY};

/// Lets the next answer in. Returns whether there was one.
fn answer(rt: &mut Runtime<AppState>) -> bool {
    let mut any = false;
    rt.update(|s, _| any = s.release_answer());
    rest(rt);
    any
}

/// Lets every answer in, with the frames in between that a window has.
fn deliver(rt: &mut Runtime<AppState>) {
    while answer(rt) {}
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

fn focused_key(rt: &Runtime<AppState>) -> Option<String> {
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
    assert_eq!(focused_key(rt).as_deref(), Some(key), "{pane:?} {when}");
}

fn commit(s: &AppState) -> Option<String> {
    s.history.inspector.as_ref().map(|c| c.detail.oid.clone())
}

/// Opens the commit in `row` of History's list with the keyboard.
fn open_commit_row(rt: &mut Runtime<AppState>, row: usize) -> String {
    rt.update(|s, _| {
        s.history.cursor = row;
        s.history_activate();
    });
    deliver(rt);
    commit(&rt.state).expect("a commit is open")
}

/// A window on two working trees. The first one has Changes and Code at different places and a
/// commit open in History, and every answer from here on is held back.
fn two_items() -> (Fixture, Runtime<AppState>, [Reading; 2], String) {
    let (fx, linked) = open_work_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    rt.update(|s, _| s.open_worktree_repository(linked));
    settle(&mut rt);
    item_key(&mut rt, "1");
    settle(&mut rt);
    read_at(&mut rt, DIFF_SCROLL_KEY, 220);
    let changes = reading(&rt);
    text_key(&mut rt, "3");
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file(PRICING, true));
    settle(&mut rt);
    read_at(&mut rt, SOURCE_SCROLL_KEY, 90);
    let code = reading(&rt);
    text_key(&mut rt, "4");
    settle(&mut rt);
    let commit = open_commit_row(&mut rt, 1);
    rt.update(|s, _| s.hold_answers());
    (fx, rt, [changes, code], commit)
}

fn go_there_and_back(rt: &mut Runtime<AppState>) {
    item_key(rt, "2");
    deliver(rt);
    assert_eq!(active(&rt.state).title.name, "feat/linked");
    item_key(rt, "1");
}

/// The item on screen has every place of the first one.
fn has_every_place(rt: &mut Runtime<AppState>, places: &[Reading; 2], open: &str, when: &str) {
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
                assert_eq!(commit(&rt.state).as_deref(), Some(open), "{when}");
                assert_eq!(rt.state.history.cursor, 1, "{when}");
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
            let next = if tab == WindowTab::Changes { "3" } else { "2" };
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
    text_key(&mut rt, "3");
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
    text_key(&mut rt, "3");
    deliver(&mut rt);
    text_key(&mut rt, "4");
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
fn the_commit_whose_changes_are_shown_stays_open_in_history() {
    let (_fx, mut rt, _, open) = two_items();
    rt.update(|s, _| s.commit_open_in_review());
    deliver(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(
        rt.state.config.target,
        DiffTarget::SingleCommit { rev: open.clone() }
    );
    text_key(&mut rt, "4");
    deliver(&mut rt);
    assert_eq!(commit(&rt.state).as_deref(), Some(open.as_str()));
}

#[test]
fn home_opened_while_something_else_is_on_its_way_stays() {
    let fx = create_fixture();
    let key = long_pull_request(&fx);
    commit_with_long_message(&fx.config.repo_path);
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    let target = key.target();
    rt.update(move |s, _| s.request_target_switch(target));
    settle(&mut rt);
    text_key(&mut rt, "4");
    settle(&mut rt);
    let open = open_commit_row(&mut rt, 0);
    rt.update(|s, _| s.hold_answers());

    // The commit is another review than the pull request.
    rt.update(|s, _| s.commit_open_in_review());
    text_key(&mut rt, "Q");
    assert!(rt.state.home.open);
    let keyboard = focused_key(&rt);
    deliver(&mut rt);
    assert!(rt.state.home.open, "Home was asked for after it");
    assert_eq!(focused_key(&rt), keyboard);
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(
        rt.state.config.target,
        DiffTarget::SingleCommit { rev: open }
    );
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

/// Lets the answers in that open a repository or switch the review, up to the first after which
/// Home is gone.
fn until_home_is_gone(rt: &mut Runtime<AppState>) {
    while rt.state.home.open {
        assert!(answer(rt), "Home never gave way");
    }
}

#[test]
fn a_row_opened_from_home_shows_its_overview_when_it_is_there_and_not_before() {
    let fx = create_fixture();
    let mut rt = super::home::home_with_a_fetched_row(&fx);
    text_key(&mut rt, "Q");
    settle(&mut rt);
    text_key(&mut rt, "3");
    settle(&mut rt);
    text_key(&mut rt, "Q");
    settle(&mut rt);
    let review = |rt: &Runtime<AppState>| rt.state.workspace.as_ref().unwrap().target.clone();
    let before = review(&rt);
    rt.update(|s, _| s.hold_answers());
    press(&mut rt, Key::Enter, plain());
    until_fetched(&mut rt);
    // Fetched, and its changes not resolved yet: Home and the review under it are as they were.
    assert!(rt.state.home.open);
    assert_eq!(review(&rt), before);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    until_home_is_gone(&mut rt);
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
    // Back to the review, and to Home again: that was asked for after the row.
    rt.update(|s, _| s.toggle_home());
    settle(&mut rt);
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
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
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
    visit(&mut rt, "3");
    scroll(&mut rt, -1900.0);
    let code = list_top(&rt);
    assert_ne!(changes, code);

    for keys in [["3", "2"], ["1", "2"], ["4", "2"], ["3", "2"]] {
        for key in keys {
            visit(&mut rt, key);
        }
        assert_eq!(list_top(&rt), changes, "after {keys:?}");
    }
    visit(&mut rt, "3");
    for keys in [["1", "3"], ["4", "3"], ["2", "3"], ["4", "3"]] {
        for key in keys {
            visit(&mut rt, key);
        }
        assert_eq!(list_top(&rt), code, "after {keys:?}");
    }
}

#[test]
fn a_reload_in_history_keeps_the_open_commit_and_the_keyboard() {
    let (_fx, mut rt, _, _) = two_items();
    text_key(&mut rt, "4");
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

/// What an item has to come back with: the file and line of Changes and of Code, and the commit
/// that is open in History.
#[derive(Clone, Debug, PartialEq)]
struct Kept {
    changes: Option<(String, u32)>,
    code: Option<(String, u32)>,
    commit: Option<String>,
}

/// The same of the review on screen, wherever it is kept at the moment.
fn kept(s: &mut AppState) -> Kept {
    let place = s.place_for_test();
    let line = |place: Option<crate::places::MainPlace>| place.map(|p| (p.path, p.line));
    Kept {
        changes: line(place.changes),
        code: line(place.code),
        commit: place.history.commit.map(|commit| commit.oid),
    }
}

struct Expected {
    id: u64,
    tab: WindowTab,
    kept: Kept,
}

/// A window on two working trees and a comparison, each with a place in every tab.
fn three_items() -> (Fixture, Runtime<AppState>, Vec<Expected>) {
    let (fx, linked) = open_work_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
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
        text_key(&mut rt, "3");
        settle(&mut rt);
        rt.update(|s, _| s.open_repo_file(PRICING_TEST, true));
        settle(&mut rt);
        text_key(&mut rt, "4");
        settle(&mut rt);
        open_commit_row(&mut rt, at % 2);
        let mut now = None;
        rt.update(|s, _| now = Some(kept(s)));
        let kept = now.unwrap();
        assert!(kept.changes.is_some() && kept.code.is_some() && kept.commit.is_some());
        expected.push(Expected {
            id: active(&rt.state).id,
            tab: WindowTab::History,
            kept,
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

/// The last steps, for the message of a check that fails.
fn last(steps: &[String]) -> String {
    let from = steps.len().saturating_sub(12);
    format!("step {}: {}", steps.len(), steps[from..].join(" "))
}

/// The window is what `items` say, after every single step.
fn as_expected(rt: &mut Runtime<AppState>, items: &[Expected], home: bool, steps: &[String]) {
    let id = active(&rt.state).id;
    let item = items.iter().find(|item| item.id == id).unwrap();
    assert_eq!(
        rt.state.open_items.items().len(),
        items.len(),
        "{}",
        last(steps)
    );
    assert_eq!(rt.state.tab(), item.tab, "item {id}, {}", last(steps));
    let mut now = None;
    rt.update(|s, _| now = Some(kept(s)));
    assert_eq!(now.as_ref(), Some(&item.kept), "item {id}, {}", last(steps));
    assert_eq!(rt.state.home.open, home, "Home, {}", last(steps));
    if covered(&rt.state) {
        return;
    }
    if home {
        let focused = focused_key(rt);
        assert_eq!(focused.as_deref(), Some(HOME_KEY), "{}", last(steps));
    } else {
        keyboard_is_in_its_pane(rt, &format!("item {id}, {}", last(steps)));
    }
}

/// A dialog or Settings has the keyboard, over whatever the window shows.
fn covered(s: &AppState) -> bool {
    s.dialog_open() || s.settings.open
}

/// Another line of the file in the pane, or another commit.
fn read_on(rt: &mut Runtime<AppState>, line: u32) {
    match rt.state.tab() {
        WindowTab::Overview => {}
        WindowTab::Changes | WindowTab::Code => {
            let path = rt.state.shown_path().expect("a file").to_string();
            rt.update(|s, tx| s.navigate_to_target(path, line, DiffSide::New, true, Some(tx)));
            settle(rt);
        }
        WindowTab::History => {
            open_commit_row(rt, line as usize % 2);
        }
    }
}

fn play(seed: u64, count: usize) {
    let (_fx, mut rt, mut items) = three_items();
    let mut dice = Dice(seed);
    let mut steps: Vec<String> = Vec::new();
    // Where Home is, and the row it chose: only its own keys change them.
    let at_home = |s: &AppState| (s.home_place(), s.queue.view_index(), s.home_anchor());
    // The item that was asked for last, and whether Home shows.
    let (mut wanted, mut home) = (2, false);
    for _ in 0..count {
        let dialog = covered(&rt.state);
        let waits = rt.state.is_loading() || rt.state.is_opening_repository();
        let step = match dice.roll(24) {
            0..=6 => "answer".to_string(),
            7 => "all answers".to_string(),
            _ if dialog => "Esc".to_string(),
            8..=10 if home => ["j", "k", "]", "["][dice.roll(4) as usize].to_string(),
            11 | 12 if home => "⌘b".to_string(),
            8..=12 if !home => WindowTab::ALL[dice.roll(4) as usize].digit().to_string(),
            13..=15 => format!("⌘{}", dice.roll(3) + 1),
            16 => if home { "Esc" } else { "Q" }.to_string(),
            17 if !home => "Tab".to_string(),
            18 => "⌘k".to_string(),
            20 if !home => "r".to_string(),
            21.. if !home && !waits => "move".to_string(),
            19 => "⌘,".to_string(),
            _ => "⌘l".to_string(),
        };
        steps.push(step.clone());
        let id = active(&rt.state).id;
        let home_before = at_home(&rt.state);
        let walks_home = home && matches!(step.as_str(), "j" | "k" | "[" | "]");
        match step.as_str() {
            "j" | "k" | "[" | "]" => text_key(&mut rt, &step),
            "⌘b" => press(&mut rt, Key::Text("b".into()), command()),
            "answer" => {
                answer(&mut rt);
            }
            "all answers" => {
                deliver(&mut rt);
                assert_eq!(active(&rt.state).id, items[wanted].id, "{}", last(&steps));
                if rt.state.tab_shows_file() {
                    let changes = rt.state.tab() == WindowTab::Changes;
                    let mode = if changes {
                        MainViewMode::Diff
                    } else {
                        MainViewMode::Source
                    };
                    assert_eq!(rt.state.main_view_mode, mode, "{}", last(&steps));
                    assert!(rt.state.shown_file_is_current(), "{}", last(&steps));
                }
            }
            "Esc" => {
                press(&mut rt, Key::Escape, plain());
                home &= dialog;
            }
            "Q" => {
                text_key(&mut rt, "Q");
                home = true;
            }
            "Tab" => press(&mut rt, Key::Tab, plain()),
            "r" => text_key(&mut rt, "r"),
            "move" => {
                read_on(&mut rt, dice.roll(100) as u32 + 1);
                let mut now = None;
                rt.update(|s, _| now = Some(kept(s)));
                items.iter_mut().find(|item| item.id == id).unwrap().kept = now.unwrap();
            }
            digit @ ("1" | "2" | "3" | "4") => {
                text_key(&mut rt, digit);
                let item = items.iter_mut().find(|item| item.id == id).unwrap();
                item.tab = WindowTab::from_digit(digit).unwrap();
            }
            command_key => {
                let key = command_key.trim_start_matches('⌘').to_string();
                press(&mut rt, Key::Text(key.as_str().into()), command());
                if let Ok(number) = key.parse::<usize>() {
                    wanted = number - 1;
                    // What was asked for from Home takes its place once it is there.
                    home = rt.state.home.open;
                    if active(&rt.state).id == items[wanted].id
                        && !rt.state.is_opening_repository()
                        && !rt.state.is_switching_review()
                    {
                        assert!(!home, "{}", last(&steps));
                    }
                }
            }
        }
        if step.contains("answer") && home {
            // Home gives way only to what was asked for from there.
            home = rt.state.home.open;
            let left = active(&rt.state).id != id;
            assert!(home || left, "an answer closed Home, {}", last(&steps));
        }
        if !walks_home {
            assert_eq!(at_home(&rt.state), home_before, "{}", last(&steps));
        }
        as_expected(&mut rt, &items, home, &steps);
    }
    while covered(&rt.state) {
        press(&mut rt, Key::Escape, plain());
    }
    deliver(&mut rt);
    assert_eq!(active(&rt.state).id, items[wanted].id, "{}", last(&steps));
    let home = rt.state.home.open;
    as_expected(&mut rt, &items, home, &steps);
}

#[test]
fn random_keys_and_late_answers_lose_no_place() {
    play(0x9e37_79b9, 70);
}

#[test]
fn other_random_keys_and_late_answers_lose_no_place() {
    play(0x1234_5678, 70);
}

#[test]
fn more_random_keys_and_late_answers_lose_no_place() {
    play(0xdead_beef, 70);
}
