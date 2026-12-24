//! The filter of Home that explains itself: the menu, the chips, what can be typed, and what is
//! wrong with what was. The rules are tested in `glintdiff_core::review_queue::filters`; here is
//! what a reader does with the mouse, with the keyboard and with a screen reader.

use super::home::{fill, item, numbers};
use super::home_views::page_window_counting;
use super::*;
use crate::filter_ui::{
    FILTER_BUTTON_KEY, FILTER_CHIPS_KEY, FILTER_CLEAR_KEY, FILTER_FIX_KEY, FILTER_LIST_KEY,
    FILTER_MENU_KEY, FILTER_RESULT_KEY, FilterField, filter_chip_key, filter_choice_key,
    filter_suggestion_key,
};
use crate::review_queue_ui::{
    QUEUE_FILTER_ERROR_KEY, QUEUE_FILTER_KEY, QUEUE_SAVE_VIEW_CARD_KEY, QUEUE_SAVE_VIEW_KEY,
};
use crate::settings::SettingsSection;
use crate::settings::views::{VIEW_QUERY_CHECK_KEY, VIEW_QUERY_INPUT_KEY};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Page {
    rt: Runtime<AppState>,
    asked: Arc<AtomicUsize>,
    _dir: tempfile::TempDir,
}

/// Home on the first view with the sample rows (#412, #1203, #398 and #77).
fn page() -> Page {
    let dir = tempfile::tempdir().unwrap();
    let (rt, asked) = page_window_counting(&dir.path().join("config.toml"));
    assert_eq!(numbers(&rt.state), [412, 1203, 398, 77]);
    Page {
        rt,
        asked,
        _dir: dir,
    }
}

impl Page {
    fn click(&mut self, key: &str) {
        click(&mut self.rt, key);
        settle(&mut self.rt);
    }

    fn key(&mut self, key: Key) {
        window_key(&mut self.rt, key, plain());
        settle(&mut self.rt);
    }

    fn letter(&mut self, letter: &str) {
        self.key(Key::Text(letter.into()));
    }

    fn text(&self) -> &str {
        &self.rt.state.queue.filter.text
    }

    fn shows(&self, key: &str) -> bool {
        self.rt.find(key).is_some()
    }

    fn says(&self, key: &str) -> String {
        text_of_key(&self.rt, key)
    }

    /// What the open list offers, as it is typed.
    fn offers(&self) -> Vec<String> {
        assert!(self.shows(FILTER_LIST_KEY), "no list for {:?}", self.text());
        let found = self.rt.state.filter_list(FilterField::Line).unwrap();
        found.items.iter().map(|item| item.insert.clone()).collect()
    }

    /// The key of the control that has the keyboard.
    fn has_keyboard(&self) -> Option<String> {
        self.rt
            .elements()
            .into_iter()
            .find(|e| e.focused && !e.exiting && e.key.is_some())
            .and_then(|e| e.key)
    }

    fn chips(&self) -> Vec<String> {
        let chips = &self.rt.state.queue.chips;
        for chip in chips {
            assert!(self.shows(&filter_chip_key(chip.index)), "{}", chip.words);
        }
        assert_eq!(self.shows(FILTER_CHIPS_KEY), !chips.is_empty());
        chips.iter().map(|chip| chip.words.clone()).collect()
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // Whatever a test did with the filter: no host was asked.
        if !std::thread::panicking() {
            assert_eq!(self.asked.load(Ordering::SeqCst), 0);
        }
    }
}

// ----- The menu ------------------------------------------------------------------------------

#[test]
fn failing_checks_of_one_repository_take_three_presses_and_no_typing() {
    let mut page = page();
    page.click(FILTER_BUTTON_KEY);
    assert_eq!(page.says(FILTER_RESULT_KEY), "4 pull requests");

    page.click(&filter_choice_key("ci:failing"));
    // One of them is a row whose checks are not read yet, which stays.
    assert_eq!(numbers(&page.rt.state), [1203, 398]);
    assert_eq!(page.says(FILTER_RESULT_KEY), "2 of 4 pull requests");
    page.click(&filter_choice_key("repo:acme/app"));
    assert_eq!(numbers(&page.rt.state), [398]);
    assert_eq!(page.says(FILTER_RESULT_KEY), "1 of 4 pull requests");
    assert_eq!(page.text(), "ci:failing repo:acme/app");
    assert_eq!(page.chips(), ["Checks failing", "In acme/app"]);

    // A press beside the menu closes it and nothing else.
    page.rt.pointer_down(700.0, 780.0);
    page.rt.pointer_up(700.0, 780.0);
    settle(&mut page.rt);
    assert!(!page.shows(FILTER_MENU_KEY));
    assert_eq!(numbers(&page.rt.state), [398]);

    // A press on a chip takes that filter out, and Clear all of them.
    page.click(&filter_chip_key(0));
    assert_eq!(page.text(), "repo:acme/app");
    assert_eq!(numbers(&page.rt.state), [412, 398]);
    page.click(FILTER_CLEAR_KEY);
    assert_eq!(page.text(), "");
    assert!(page.chips().is_empty());
    assert_eq!(numbers(&page.rt.state).len(), 4);
}

#[test]
fn failing_checks_of_one_repository_are_reached_with_the_keyboard_alone() {
    let mut page = page();
    page.letter("F");
    assert_eq!(
        page.has_keyboard(),
        Some(filter_choice_key("ci:failing")),
        "the first filter has the keyboard"
    );
    page.key(Key::Text(" ".into()));
    assert_eq!(page.text(), "ci:failing");
    // The arrows go to the column beside it, `j` and `k` down and up.
    page.key(Key::Right);
    assert_eq!(
        page.has_keyboard(),
        Some(filter_choice_key("repo:acme/app"))
    );
    page.letter("j");
    page.letter("k");
    assert_eq!(
        page.has_keyboard(),
        Some(filter_choice_key("repo:acme/app"))
    );
    page.key(Key::Enter);
    assert_eq!(page.text(), "ci:failing repo:acme/app");
    assert_eq!(numbers(&page.rt.state), [398]);

    // `Esc` closes the menu before anything else, and the keyboard is where it was.
    page.key(Key::Escape);
    assert!(!page.shows(FILTER_MENU_KEY));
    assert!(page.rt.state.home.open);
    assert_eq!(page.text(), "ci:failing repo:acme/app");

    // It opens on what is picked; `c` clears, and `F` closes it as it opened it.
    page.letter("F");
    assert_eq!(page.has_keyboard(), Some(filter_choice_key("ci:failing")));
    page.letter("c");
    assert_eq!(page.text(), "");
    assert_eq!(page.says(FILTER_RESULT_KEY), "4 pull requests");
    page.letter("F");
    assert!(!page.shows(FILTER_MENU_KEY));
}

/// A second pick takes the place of the first where a pull request has one of them, and both
/// hold where it can have both: the mark, the number and the chips say the same.
#[test]
fn what_two_picks_in_one_group_mean_is_seen_before_and_after() {
    let mut page = page();
    page.click(FILTER_BUTTON_KEY);
    let role = |page: &Page, term: &str| {
        let key = filter_choice_key(term);
        let elements = page.rt.elements();
        let found = elements.iter().find(|e| e.key.as_deref() == Some(&key));
        found.unwrap().role
    };
    assert_eq!(role(&page, "ci:passing"), "radio");
    assert_eq!(role(&page, "author:jon"), "radio");
    assert_eq!(role(&page, "label:bug"), "checkbox");
    assert_eq!(role(&page, "why:me"), "checkbox");

    page.click(&filter_choice_key("ci:failing"));
    page.click(&filter_choice_key("ci:passing"));
    assert_eq!(page.text(), "ci:passing");
    assert_eq!(page.chips(), ["Checks passing"]);
    page.click(&filter_choice_key("ci:passing"));
    assert_eq!(page.text(), "", "a second press takes it out");

    page.click(&filter_choice_key("label:bug"));
    page.click(&filter_choice_key("label:\"needs review\""));
    assert_eq!(page.text(), "label:bug label:\"needs review\"");
    assert_eq!(numbers(&page.rt.state), [1203]);
    assert_eq!(page.says(FILTER_RESULT_KEY), "1 of 4 pull requests");
}

/// Typed by hand, two states of the checks leave no row: neither is shown as what is picked,
/// and a press on one settles it.
#[test]
fn two_values_typed_into_one_group_are_not_two_picks() {
    let mut page = page();
    page.rt
        .update(|s, _| s.set_review_queue_filter("ci:passing ci:pending"));
    settle(&mut page.rt);
    page.click(FILTER_BUTTON_KEY);
    let menu = page.rt.state.queue.menu.clone().unwrap();
    let checks = &menu.groups[0];
    assert!(checks.clash && checks.choices.iter().all(|choice| !choice.picked));
    let elements = page.rt.elements();
    let group = elements.iter().find(|e| {
        e.role == "radiogroup" && e.label.as_deref() == Some("Checks, more than one is set")
    });
    assert!(group.is_some());
    page.click(&filter_choice_key("ci:passing"));
    assert_eq!(page.text(), "ci:passing");
    assert_eq!(page.chips(), ["Checks passing"]);
}

/// From a review: Home, with the menu and the keyboard in it.
#[test]
fn the_palette_opens_the_menu_of_filters() {
    let mut page = page();
    let entries = page.rt.state.filtered_palette_entries();
    let entry = entries
        .iter()
        .find(|entry| entry.label == "Filter Pull Requests…")
        .unwrap();
    assert_eq!(entry.hint.as_deref(), Some("F on Home"));
    let action = entry.action.clone();
    page.key(Key::Command('k'));
    page.rt.update(|s, _| s.execute_palette_action(action));
    settle(&mut page.rt);
    assert!(page.shows(FILTER_MENU_KEY));
    assert_eq!(page.has_keyboard(), Some(filter_choice_key("ci:failing")));

    // There is nothing to filter while the queue is off.
    page.rt
        .update(|s, _| s.app_config.review_queue.enabled = false);
    let entries = page.rt.state.filtered_palette_entries();
    assert!(!entries.iter().any(|e| e.label == "Filter Pull Requests…"));
}

#[test]
fn a_repository_that_is_not_among_the_picks_is_typed_from_there() {
    let mut page = page();
    page.rt.update(|s, _| {
        let now = s.clock.now();
        s.review_queue_scene(true, |queue| {
            let rows = (1..=9)
                .map(|n| item(&format!("acme/part-{n}"), n, "Change"))
                .collect();
            fill(queue, rows, now);
        });
    });
    settle(&mut page.rt);
    page.click(FILTER_BUTTON_KEY);
    page.click("filter-more-repo");
    assert!(!page.shows(FILTER_MENU_KEY));
    assert_eq!(page.text(), "repo:");
    assert!(field_has_focus(&page.rt, QUEUE_FILTER_KEY));
    assert_eq!(page.offers().len(), 9);
    page.letter("7");
    assert_eq!(page.offers(), ["repo:acme/part-7"]);
    page.key(Key::Tab);
    assert_eq!(numbers(&page.rt.state), [7]);
}

/// The numbers are of the rows as they are: they follow them while the menu is open.
#[test]
fn the_open_menu_counts_again_when_the_rows_change() {
    let mut page = page();
    page.click(FILTER_BUTTON_KEY);
    page.rt.update(|s, _| {
        // The first row stays, so that no details are asked for either.
        let first = s.queue.rows()[0].row.item.clone();
        let now = s.clock.now();
        fill(&mut s.queue.queue, vec![first], now);
        s.queue_rows_changed();
    });
    settle(&mut page.rt);
    assert_eq!(page.says(FILTER_RESULT_KEY), "1 pull request");
}

// ----- Typing --------------------------------------------------------------------------------

#[test]
fn the_empty_line_lists_what_can_be_typed_and_typing_completes_names_and_values() {
    let mut page = page();
    assert!(!page.shows(FILTER_LIST_KEY));
    page.letter("f");
    assert!(field_has_focus(&page.rt, QUEUE_FILTER_KEY));
    assert_eq!(
        page.offers()[..5],
        ["ci:", "threads:", "why:", "author:", "repo:"]
    );
    // What it is stands before what is typed for it.
    let first = page.rt.elements();
    let first = first
        .iter()
        .find(|e| e.key == Some(filter_suggestion_key(0)))
        .unwrap();
    assert_eq!(first.label.as_deref(), Some("What the checks came to, ci:"));

    page.key(Key::Down);
    page.key(Key::Enter);
    assert_eq!(page.text(), "ci:");
    assert_eq!(
        page.offers(),
        ["ci:passing", "ci:failing", "ci:pending", "ci:none"]
    );
    page.letter("f");
    assert_eq!(page.offers(), ["ci:failing"]);
    page.key(Key::Tab);
    assert_eq!(page.text(), "ci:failing ");
    assert!(field_has_focus(&page.rt, QUEUE_FILTER_KEY));
    // Set: the list is out of the way of the rows until it is asked for.
    assert!(!page.shows(FILTER_LIST_KEY));
    page.key(Key::Down);
    assert_eq!(page.offers()[0], "ci:");

    type_keys(&mut page.rt, "repo:");
    settle(&mut page.rt);
    assert_eq!(
        page.offers(),
        ["repo:acme/app", "repo:acme/infra", "repo:acme/web"]
    );
    page.key(Key::Down);
    page.key(Key::Down);
    page.key(Key::Up);
    page.key(Key::Enter);
    assert_eq!(page.text(), "ci:failing repo:acme/app ");
    assert_eq!(numbers(&page.rt.state), [398]);

    // Nothing chosen: `Enter` gives the keyboard to the rows, as ever.
    page.key(Key::Enter);
    assert!(!field_has_focus(&page.rt, QUEUE_FILTER_KEY));
    assert!(!page.shows(FILTER_LIST_KEY));
}

#[test]
fn esc_closes_the_list_then_leaves_the_line_and_then_home() {
    let mut page = page();
    page.letter("f");
    assert!(page.shows(FILTER_LIST_KEY));
    page.key(Key::Escape);
    assert!(!page.shows(FILTER_LIST_KEY));
    assert!(field_has_focus(&page.rt, QUEUE_FILTER_KEY));
    // Typing brings it back.
    page.letter("c");
    assert!(page.offers().contains(&"ci:".to_string()));
    page.key(Key::Escape);
    page.key(Key::Escape);
    assert!(!field_has_focus(&page.rt, QUEUE_FILTER_KEY));
    assert!(page.rt.state.home.open);
    assert_eq!(page.text(), "c");
}

#[test]
fn a_press_on_a_line_of_the_list_writes_it_and_typing_goes_on() {
    let mut page = page();
    page.click(QUEUE_FILTER_KEY);
    page.click(&filter_suggestion_key(1));
    assert_eq!(page.text(), "threads:");
    assert!(field_has_focus(&page.rt, QUEUE_FILTER_KEY));
    assert_eq!(page.offers(), ["threads:resolved", "threads:unresolved"]);
    page.click(&filter_suggestion_key(1));
    assert_eq!(page.text(), "threads:unresolved ");
    // Undone like typing.
    window_key(&mut page.rt, Key::Command('z'), command());
    settle(&mut page.rt);
    assert_eq!(page.text(), "threads:");
}

/// What is written after the caret stays, although an open quote runs over it as the text is
/// read.
#[test]
fn a_label_typed_before_other_filters_leaves_them_as_they_are() {
    let mut page = page();
    page.letter("f");
    type_keys(&mut page.rt, "ci:failing refresh");
    settle(&mut page.rt);
    page.rt.update(|s, _| s.queue.filter.set_selection(0, 0));
    type_keys(&mut page.rt, "label:\"nee");
    settle(&mut page.rt);
    assert_eq!(page.text(), "label:\"neeci:failing refresh");
    assert!(!page.shows(QUEUE_FILTER_ERROR_KEY), "it is being typed");
    assert_eq!(page.offers(), ["label:\"needs review\""]);
    page.key(Key::Tab);
    assert_eq!(page.text(), "label:\"needs review\" ci:failing refresh");
}

#[test]
fn the_list_is_about_the_place_of_the_caret() {
    let mut page = page();
    page.letter("f");
    type_keys(&mut page.rt, "ci:p fix");
    settle(&mut page.rt);
    assert!(!page.shows(FILTER_LIST_KEY), "\"fix\" is a word");
    for _ in 0..4 {
        page.key(Key::Left);
    }
    assert_eq!(page.offers(), ["ci:passing", "ci:pending"]);
    page.key(Key::Tab);
    assert_eq!(page.text(), "ci:passing fix");
}

// ----- A mistake -----------------------------------------------------------------------------

#[test]
fn a_mistake_is_said_once_it_is_one_and_put_right_with_a_press() {
    let mut page = page();
    page.letter("f");
    type_keys(&mut page.rt, "repo:acme/app ci:fail");
    settle(&mut page.rt);
    assert!(!page.shows(QUEUE_FILTER_ERROR_KEY), "it is being typed");
    type_keys(&mut page.rt, "ed");
    settle(&mut page.rt);
    assert_eq!(page.offers(), ["ci:failing"], "what it leads to");
    assert!(!page.shows(QUEUE_FILTER_ERROR_KEY));
    page.key(Key::Text(" ".into()));
    assert!(!page.shows(FILTER_LIST_KEY));
    assert_eq!(
        page.says(QUEUE_FILTER_ERROR_KEY),
        "\"failed\" is not something ci: knows. It knows passing, failing, pending and none."
    );
    // The rows and the chips are the ones of what can be read.
    assert_eq!(numbers(&page.rt.state), [412, 398]);
    assert_eq!(page.chips(), ["In acme/app"]);
    assert!(!page.shows(QUEUE_SAVE_VIEW_KEY));

    page.click(FILTER_FIX_KEY);
    assert_eq!(page.text(), "repo:acme/app ci:failing ");
    assert!(!page.shows(QUEUE_FILTER_ERROR_KEY));
    assert_eq!(numbers(&page.rt.state), [398]);
    assert!(field_has_focus(&page.rt, QUEUE_FILTER_KEY));

    // A name that is no filter never becomes one by typing on.
    page.rt.update(|s, _| s.clear_filter());
    type_keys(&mut page.rt, "checks:fail");
    settle(&mut page.rt);
    assert!(!page.shows(FILTER_LIST_KEY));
    page.click(FILTER_FIX_KEY);
    assert_eq!(page.text(), "ci:failing");
}

// ----- Beside the rest of the page -----------------------------------------------------------

#[test]
fn save_as_view_keeps_the_filter_that_shows_also_when_it_changes_under_the_card() {
    let mut page = page();
    page.rt
        .update(|s, _| s.set_review_queue_filter("ci:failing repo:acme/app"));
    settle(&mut page.rt);
    page.click(QUEUE_SAVE_VIEW_KEY);
    page.click(&filter_chip_key(0));
    assert_eq!(
        page.says("queue-save-view-query"),
        "review-requested:@me repo:acme/app"
    );
    page.click(FILTER_CLEAR_KEY);
    assert!(!page.shows(QUEUE_SAVE_VIEW_CARD_KEY), "nothing to save");
}

#[test]
fn another_view_closes_the_menu_and_the_list_is_gone_with_home() {
    let mut page = page();
    page.letter("F");
    page.rt.update(|s, _| s.leave_home_questions());
    settle(&mut page.rt);
    assert!(!page.shows(FILTER_MENU_KEY));
    page.letter("f");
    assert!(page.shows(FILTER_LIST_KEY));
    page.rt.update(|s, _| s.toggle_home());
    settle(&mut page.rt);
    assert!(!page.shows(FILTER_LIST_KEY));
}

/// The query of a view in Settings is the same text, with the same help.
#[test]
fn a_view_is_written_with_the_same_help_in_settings() {
    let mut page = page();
    page.rt.update(|s, _| {
        s.open_settings_at(SettingsSection::QueueViews);
    });
    settle(&mut page.rt);
    click_shown(&mut page.rt, "settings-view-add");
    click_shown(&mut page.rt, VIEW_QUERY_INPUT_KEY);
    let query = |page: &Page| page.rt.state.settings.view_query.text.clone();
    assert!(page.shows(FILTER_LIST_KEY), "the empty query");
    type_keys(&mut page.rt, "review");
    settle(&mut page.rt);
    page.key(Key::Tab);
    assert_eq!(query(&page), "review-requested:@me ");
    type_keys(&mut page.rt, "ci:broken");
    settle(&mut page.rt);
    assert!(page.shows(FILTER_LIST_KEY), "it leads to failing");
    page.key(Key::Escape);
    assert!(page.rt.state.settings.open, "Esc closed the list alone");
    assert_eq!(
        page.says(VIEW_QUERY_CHECK_KEY),
        "\"broken\" is not something ci: knows. It knows passing, failing, pending and none."
    );
    click_shown(&mut page.rt, FILTER_FIX_KEY);
    settle(&mut page.rt);
    assert_eq!(query(&page), "review-requested:@me ci:failing");
}

/// The scenes in the two high-contrast themes and at both widths: nothing is cut off, and every
/// control has a name and a role.
#[test]
fn the_filter_fits_in_high_contrast_and_in_a_narrow_window() {
    let options = rune::A11yAuditOptions::new().disable(rune::A11yAuditRule::SmallTarget);
    let fx = create_fixture();
    for scene in [
        crate::HOME_FILTER_MENU_SCENE,
        crate::HOME_FILTER_CHIPS_SCENE,
        crate::HOME_FILTER_EMPTY_SCENE,
        crate::HOME_FILTER_TYPING_SCENE,
        crate::HOME_FILTER_MISTAKE_SCENE,
    ] {
        for theme in ["high-contrast-dark", "high-contrast-light"] {
            for width in [1320.0, 760.0] {
                let mut state = AppState::from_config(fx.config.clone(), false);
                state.set_theme(theme, true);
                scene_named(scene)(&mut state);
                assert_eq!(state.resolved_theme(true).id, theme);
                let mut rt = Runtime::new(state, view, (width, 820.0), Env::new(true, 2.0));
                settle(&mut rt);
                let at = format!("{scene} {theme} {width}");
                let cut = rt.overflow_warnings();
                assert!(cut.is_empty(), "{at}: {cut:?}");
                let findings: Vec<_> = rt
                    .a11y_audit_with(&options)
                    .into_iter()
                    .filter(|issue| !audit_finding_is_meant(issue))
                    .collect();
                assert!(findings.is_empty(), "{at}: {findings:?}");
            }
        }
    }
}
