//! The part of a review that is shown, chosen while something is on its way: it follows the
//! same rules as a tab, a file or an item.

use super::*;
use crate::changes_ui::{SCOPE_BUTTON_KEY, SCOPE_MENU_KEY};

const COMMIT: &str = "feat: clamp discount percentage";

/// Chooses the part `label` from the list on Changes. Nothing is waited for.
pub(super) fn ask_for_part(rt: &mut Runtime<AppState>, label: &str) -> DiffTarget {
    text_key(rt, "m");
    assert!(rt.find(SCOPE_MENU_KEY).is_some());
    let scopes = rt.state.scopes();
    let at = scopes.iter().position(|scope| scope.label == label);
    let at = at.unwrap_or_else(|| panic!("no part {label}"));
    press(rt, Key::Home, plain());
    for _ in 0..at {
        press(rt, Key::Down, plain());
    }
    press(rt, Key::Enter, plain());
    assert!(!rt.state.dialog_open());
    scopes[at].target.clone()
}

fn shown_part(rt: &Runtime<AppState>) -> String {
    accessible(rt, SCOPE_BUTTON_KEY).1
}

/// The review of `part` is on screen, and everything says so.
fn shows_part(rt: &Runtime<AppState>, label: &str, part: &DiffTarget, when: &str) {
    let resolved = &rt.state.workspace.as_ref().unwrap().target;
    assert_eq!(resolved, part, "{when}");
    assert_eq!(&rt.state.config.target, part, "{when}");
    assert_eq!(shown_part(rt), format!("Shown: {label}"), "{when}");
    assert_eq!(pane::fault_in_pane(&rt.state), None, "{when}");
}

/// Items of three kinds, each on Changes, with a part of its own to choose.
fn parts() -> (Fixture, Runtime<AppState>, Vec<Expected>) {
    let (fx, mut rt, items) = three_items();
    for number in ["1", "2", "3"] {
        item_key(&mut rt, number);
        deliver(&mut rt);
        text_key(&mut rt, "2");
        deliver(&mut rt);
    }
    (fx, rt, items)
}

/// A part of the item `number` that is not all of it.
fn a_part_of(number: &str) -> &'static str {
    // The third item is a comparison: it has no working tree.
    if number == "3" { COMMIT } else { "Committed" }
}

#[test]
fn an_item_comes_back_at_the_part_and_the_place_it_was_left_at() {
    let (_fx, mut rt, items) = parts();
    for (number, others) in [("1", ["2", "3"]), ("3", ["1", "2"])] {
        item_key(&mut rt, number);
        deliver(&mut rt);
        let label = a_part_of(number);
        let part = ask_for_part(&mut rt, label);
        deliver(&mut rt);
        shows_part(&rt, label, &part, number);
        let place = reading(&rt);
        for other in others {
            let when = format!("item {number} by way of {other}");
            item_key(&mut rt, other);
            deliver(&mut rt);
            item_key(&mut rt, number);
            deliver(&mut rt);
            shows_part(&rt, label, &part, &when);
            assert_eq!(reading(&rt), place, "{when}");
        }
    }
    assert_eq!(rt.state.open_items.items().len(), items.len());
}

#[test]
fn a_part_that_was_asked_for_is_there_when_the_item_is_back() {
    for (number, other) in [("1", "2"), ("1", "3"), ("3", "1"), ("3", "2")] {
        let (_fx, mut rt, items) = parts();
        for answers in 0..3 {
            let when = format!("item {number}, left for {other} after {answers} answers");
            item_key(&mut rt, number);
            deliver(&mut rt);
            ask_for_part(&mut rt, "All changes");
            deliver(&mut rt);
            let label = a_part_of(number);
            let part = ask_for_part(&mut rt, label);
            for _ in 0..answers {
                answer(&mut rt);
            }
            item_key(&mut rt, other);
            deliver(&mut rt);
            let at: usize = other.parse().unwrap();
            assert_eq!(active(&rt.state).id, items[at - 1].id, "{when}");
            item_key(&mut rt, number);
            deliver(&mut rt);
            shows_part(&rt, label, &part, &when);
        }
    }
}

/// While another review of the repository is resolved, the one on screen is still what the list
/// is about. A part of it is what was asked for last then, so the other review does not come.
#[test]
fn a_part_chosen_while_another_review_is_on_its_way_is_of_the_one_on_screen() {
    let (_fx, mut rt, items) = parts();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    let before = shown_part(&rt);
    let listed: Vec<_> = rt.state.scopes().into_iter().map(|s| s.label).collect();
    item_key(&mut rt, "3");
    assert!(rt.state.is_switching_review());
    assert_eq!(shown_part(&rt), before);
    let now: Vec<_> = rt.state.scopes().into_iter().map(|s| s.label).collect();
    assert_eq!(now, listed);
    let part = ask_for_part(&mut rt, "Committed");
    deliver(&mut rt);
    assert_eq!(active(&rt.state).id, items[0].id);
    shows_part(&rt, "Committed", &part, "asked for last");
    keyboard_is_in_its_pane(&rt, "after the part");
    // The other one is as it was.
    item_key(&mut rt, "3");
    deliver(&mut rt);
    assert_eq!(active(&rt.state).id, items[2].id);
    assert_eq!(rt.state.open_items.items().len(), 3);
}

/// Other changes of the review on screen overtake no repository that is on its way.
#[test]
fn a_repository_waits_for_the_list_of_parts_and_comes_after_the_choice() {
    let (_fx, mut rt, items) = parts();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    item_key(&mut rt, "2");
    text_key(&mut rt, "m");
    assert!(rt.find(SCOPE_MENU_KEY).is_some());
    while answer(&mut rt) {
        assert!(rt.find(SCOPE_MENU_KEY).is_some(), "the list is still there");
    }
    assert_eq!(active(&rt.state).id, items[0].id);
    press(&mut rt, Key::Escape, plain());
    let part = ask_for_part(&mut rt, "Committed");
    deliver(&mut rt);
    assert_eq!(active(&rt.state).id, items[1].id);
    keyboard_is_in_its_pane(&rt, "in the other item");
    item_key(&mut rt, "1");
    deliver(&mut rt);
    shows_part(&rt, "Committed", &part, "back in the first item");
}

#[test]
fn what_is_opened_after_a_part_was_asked_for_stays() {
    let (_fx, mut rt, _) = parts();
    for (at, label) in ["Committed", "All changes"].into_iter().enumerate() {
        item_key(&mut rt, "1");
        deliver(&mut rt);
        // Home, a dialog, and the field of a pane with what is typed there.
        let part = ask_for_part(&mut rt, label);
        text_key(&mut rt, "Q");
        deliver(&mut rt);
        assert!(rt.state.home.open, "{label}");
        press(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        shows_part(&rt, label, &part, "after Home");
        keyboard_is_in_its_pane(&rt, "after Home");

        let other = ["All changes", "Committed"][at];
        ask_for_part(&mut rt, other);
        press(&mut rt, Key::Text("k".into()), command());
        deliver(&mut rt);
        assert!(rt.state.palette_open, "{label}");
        press(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        keyboard_is_in_its_pane(&rt, "after the palette");

        rt.update(|s, _| s.show_inspector_tab(InspectorTab::Assistant));
        rest(&mut rt);
        let part = ask_for_part(&mut rt, label);
        type_into(&mut rt, crate::ASSISTANT_INPUT_KEY);
        text_key(&mut rt, "a");
        deliver(&mut rt);
        assert!(field_has_focus(&rt, crate::ASSISTANT_INPUT_KEY), "{label}");
        text_key(&mut rt, "4");
        assert_eq!(rt.state.assistant_input.text, "a4", "{label}");
        shows_part(&rt, label, &part, "while a question is typed");
        rt.update(|s, tx| {
            s.assistant_input.clear();
            s.focus_pane(FocusPane::Diff, tx);
        });
        settle(&mut rt);
    }
}

/// A pull request that is open already is one item: from its row on Home it comes back at the
/// part it was left at, as it does from the strip.
#[test]
fn a_row_of_home_brings_its_review_back_at_the_part_it_was_left_at() {
    let fx = create_fixture();
    let mut rt = super::super::home::home_with_a_fetched_row(&fx);
    let open = |rt: &mut Runtime<AppState>| {
        rt.update(|s, _| s.open_pr.starter = super::super::home::local_opening);
        press(rt, Key::Enter, plain());
        await_opening(rt);
        settle(rt);
        assert!(!rt.state.home.open, "{:?}", rt.state.open_pr.error);
    };
    open(&mut rt);
    text_key(&mut rt, "2");
    settle(&mut rt);
    let part = ask_for_part(&mut rt, COMMIT);
    settle(&mut rt);
    shows_part(&rt, COMMIT, &part, "chosen");

    // From over the review itself, and by way of the branch.
    for by_way_of_the_branch in [false, true] {
        let when = format!("by way of the branch: {by_way_of_the_branch}");
        if by_way_of_the_branch {
            item_key(&mut rt, "1");
            settle(&mut rt);
            assert_ne!(rt.state.config.target, part, "{when}");
        }
        text_key(&mut rt, "Q");
        settle(&mut rt);
        open(&mut rt);
        shows_part(&rt, COMMIT, &part, &when);
        assert_eq!(rt.state.tab(), WindowTab::Changes, "{when}");
    }
}

/// The words of Finish review are typed in a pane: whatever arrives, they stay text, and a
/// dialog over them gives the keyboard back.
#[test]
fn the_field_of_finish_review_keeps_the_keyboard_while_a_part_arrives() {
    let (_fx, mut rt, _) = parts();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    rt.update(|s, _| {
        s.external = glintdiff_core::providers::sample_discussion_context();
        s.open_publish_modal();
    });
    settle(&mut rt);
    let field = crate::PUBLISH_INPUT_KEY;
    assert!(field_has_focus(&rt, field));
    rt.update(|s, _| {
        let part = s.scopes().into_iter().find(|p| p.label == "Committed");
        s.request_target_switch(part.unwrap().target);
    });
    rest(&mut rt);
    assert!(rt.state.is_reloading());
    text_key(&mut rt, "a");
    while answer(&mut rt) {
        assert!(field_has_focus(&rt, field));
    }
    text_key(&mut rt, "4");
    press(&mut rt, Key::Text("k".into()), command());
    assert!(rt.state.palette_open);
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(field_has_focus(&rt, field), "after the palette");
    text_key(&mut rt, "1");
    assert_eq!(rt.state.publish_summary.text, "a41");
    assert_eq!(rt.state.tab(), WindowTab::Changes);
}

/// The assistant opens beside Code or in another item, so that the diff has room for one column
/// only when it comes back, and closes there again.
#[test]
fn a_place_in_two_columns_comes_back_in_one_and_the_other_way() {
    let (_fx, mut rt, items) = parts();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    let (path, cursor, top) = reading(&rt);
    let (key, into) = top.expect("the row at the top");
    assert_eq!(key, "diff-row-s--177");
    assert_eq!(rt.state.shown_layout(), DiffLayoutMode::SideBySide);
    let in_layout = |layout: DiffLayoutMode| match layout {
        DiffLayoutMode::Unified => "diff-row-u-new-177".to_string(),
        DiffLayoutMode::SideBySide => key.clone(),
    };
    let by_tab = |rt: &mut Runtime<AppState>, open: bool| {
        text_key(rt, "4");
        deliver(rt);
        rt.update(move |s, _| s.inspector_open = open);
        rest(rt);
        text_key(rt, "2");
        deliver(rt);
    };
    let by_item = |rt: &mut Runtime<AppState>, open: bool| {
        item_key(rt, "2");
        deliver(rt);
        rt.update(move |s, _| s.inspector_open = open);
        rest(rt);
        item_key(rt, "1");
        deliver(rt);
    };
    for (way, go) in [
        ("a tab", &by_tab as &dyn Fn(&mut _, bool)),
        ("an item", &by_item),
    ] {
        for (open, layout) in [
            (true, DiffLayoutMode::Unified),
            (false, DiffLayoutMode::SideBySide),
        ] {
            let when = format!("by way of {way}, panel open: {open}");
            go(&mut rt, open);
            assert_eq!(rt.state.shown_layout(), layout, "{when}");
            let now = reading(&rt);
            assert_eq!((&now.0, now.1), (&path, cursor), "{when}");
            let (now, at) = now.2.expect("the row at the top");
            assert_eq!(now, in_layout(layout), "{when}");
            assert!((at - into).abs() < 1.0, "{when}: {at} for {into}");
        }
    }
    assert_eq!(rt.state.open_items.items().len(), items.len());
}

impl Play {
    /// Chooses a part of the review on screen, whatever is on its way. It is asked for last then:
    /// another review of the repository does not come. A repository that is opening does.
    pub(super) fn choose_part(&mut self, dice: &mut Dice) {
        let s = &self.rt.state;
        let id = active(s).id;
        let at = self.items.iter().position(|item| item.id == id).unwrap();
        // The second item has nothing that is committed.
        let labels = ["All changes", COMMIT, "Committed"];
        let labels = [&labels[..], &[], &labels[..2], &[]][at];
        let covered = self.home || self.settings;
        let free = !covered && !s.dialog_open() && s.tab() == WindowTab::Changes;
        if !free || labels.is_empty() {
            return;
        }
        let label = labels[dice.roll(labels.len() as u64) as usize];
        self.steps.push(format!("m:{label}"));
        let resolved = s.workspace.as_ref().unwrap().target.clone();
        let of_another = !s.config.target.same_review(&resolved);
        let shown = if of_another {
            &resolved
        } else {
            &s.config.target
        }
        .clone();
        let part = ask_for_part(&mut self.rt, label);
        if part != shown {
            if of_another {
                self.wanted = at;
                self.reload_of = at;
                self.home_until_open = false;
            }
            self.items[at].part_arrives = true;
        }
        self.items[at].part = Some(part);
        rest(&mut self.rt);
        self.check();
    }
}

#[test]
fn random_parts_keys_and_late_answers_lose_no_place() {
    play_on(0x5eed_0001, 90, true);
}

#[test]
fn other_random_parts_keys_and_late_answers_lose_no_place() {
    play_on(0x5eed_0002, 90, true);
}
