//! What a permission card can be answered with and when: only the request it shows, only once
//! all of it was in view for a moment, by key and by button alike.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use glintdiff_core::assistant::code_mode::{
    ANOTHER_REQUEST_MESSAGE, CardClock, NOT_READY_YET, PERMISSION_ARMING, PermissionDecision,
    PermissionKind, PermissionPrompt, TOO_SOON_MESSAGE,
};
use glintdiff_core::assistant::permission_change::sample::Sample;
use glintdiff_core::assistant::{AssistantError, AssistantEvent, ChatEntry, RunnerUpdate};

use super::assistant_panel::{request, sized};
use super::*;
use crate::code_mode_ui::{
    NOT_IN_VIEW_MESSAGE, PERMISSION_ALLOW_EDITS_KEY, PERMISSION_ALLOW_ONCE_KEY,
    PERMISSION_REJECT_KEY, permission_asked_key, permission_change_key,
};
use crate::focus_ui::SIDE_PANEL_KEY;

const LARGE: (f32, f32) = (1320.0, 820.0);
/// How high the side panel of a low window is. A card with a change does not fit whole, and the
/// change and the sentence under it not at once with what is above them.
const LOW: f32 = 364.0;
/// Not even the change and that sentence fit at once.
const LOWEST: f32 = 313.0;
/// A long command shows here, and what says that it goes on does not.
const LOWEST_COMMAND: f32 = 263.0;

/// Code Mode with a turn under way, in a window whose cards count by a clock of the test.
fn window(fx: &Fixture, home: &Path, size: (f32, f32)) -> Runtime<AppState> {
    let mut rt = sized(code_mode_state(fx, home), size);
    rt.update(|s, _| {
        s.card_clock = CardClock::by_hand();
        s.enter_code_mode();
        s.code_assistant.begin_turn("Rename it.");
    });
    settle(&mut rt);
    rt
}

/// [`window`], narrow and so low that its side panel is `panel` high.
fn low_window(fx: &Fixture, home: &Path, panel: f32) -> Runtime<AppState> {
    let mut rt = window(fx, home, (760.0, 500.0));
    rt.viewport.1 += panel - rect_of_key(&rt, SIDE_PANEL_KEY)[3];
    rt.update(|_, _| {});
    settle(&mut rt);
    let is = rect_of_key(&rt, SIDE_PANEL_KEY)[3];
    assert!((is - panel).abs() < 0.5, "{is} for {panel}");
    rt
}

fn prompt(id: u64, change: Option<Sample>, session_eligible: bool) -> PermissionPrompt {
    match request(id, change, session_eligible) {
        AssistantEvent::PermissionRequested(prompt) => prompt,
        _ => unreachable!(),
    }
}

fn command(id: u64) -> PermissionPrompt {
    PermissionPrompt {
        kind: PermissionKind::Execute,
        title: "Run the tests".into(),
        targets: vec!["cargo test".into()],
        files: Vec::new(),
        ..prompt(id, None, false)
    }
}

/// Starts the conversation over in the same window: one that grows makes every frame slower.
fn anew(rt: &mut Runtime<AppState>) {
    rt.update(|s, _| {
        s.code_assistant = Default::default();
        s.code_assistant.begin_turn("Rename it.");
    });
}

fn ask(rt: &mut Runtime<AppState>, prompt: PermissionPrompt) {
    let event = AssistantEvent::PermissionRequested(prompt);
    rt.update(|s, _| s.apply_code_update(RunnerUpdate::Event(event)));
}

fn answers(rt: &Runtime<AppState>) -> Vec<(u64, Option<PermissionDecision>)> {
    let entries = rt.state.code_assistant.entries.iter();
    entries
        .filter_map(|entry| match entry {
            ChatEntry::Permission { prompt, decision } => Some((prompt.id, *decision)),
            _ => None,
        })
        .collect()
}

/// What the request `id` was answered; `None` while it waits.
fn answer_to(rt: &Runtime<AppState>, id: u64) -> Option<PermissionDecision> {
    let answer = answers(rt).into_iter().find(|(of, _)| *of == id);
    answer.expect("the request").1
}

fn waits(rt: &Runtime<AppState>) -> Option<u64> {
    let waiting = rt.state.code_assistant.waiting_permission();
    waiting.map(|prompt| prompt.id)
}

/// The card on screen shows for `time` longer.
fn passes(rt: &mut Runtime<AppState>, time: Duration) {
    // The card comes to rest at its place first.
    settle(rt);
    rt.state.card_clock.advance(time);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
}

fn status(rt: &Runtime<AppState>) -> &str {
    rt.state.status_message.as_deref().unwrap_or_default()
}

fn press_at(rt: &mut Runtime<AppState>, (x, y): (f32, f32)) {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

const ONCE: Option<PermissionDecision> = Some(PermissionDecision::AllowOnce);
const EDITS: Option<PermissionDecision> = Some(PermissionDecision::AllowEditsInRepo);
const REJECT: Option<PermissionDecision> = Some(PermissionDecision::Reject);

#[test]
fn a_double_click_allows_no_card_that_was_made_again() {
    the_second_press_answers_nothing("renewed");
}

#[test]
fn a_double_click_on_a_command_allows_no_edit_after_it() {
    the_second_press_answers_nothing("a command, then an edit");
}

#[test]
fn a_double_click_allows_only_the_first_of_two_that_wait() {
    the_second_press_answers_nothing("both wait");
}

fn the_second_press_answers_nothing(what: &str) {
    let placed = |id| prompt(id, Some(Sample::Placed), true);
    // On the button that was pressed, and on each that allows where it is then.
    let places = [
        None,
        Some(PERMISSION_ALLOW_ONCE_KEY),
        Some(PERMISSION_ALLOW_EDITS_KEY),
    ];
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path(), LARGE);
    let mut id = 0;
    for on in places {
        for between in [1, 6, 20] {
            let context = format!("{what}, {between} frames, on {on:?}");
            let (first, second) = (id + 1, id + 2);
            id += 2;
            anew(&mut rt);
            ask(
                &mut rt,
                match what {
                    "a command, then an edit" => command(first),
                    _ => placed(first),
                },
            );
            if what == "both wait" {
                ask(&mut rt, placed(second));
            }
            passes(&mut rt, PERMISSION_ARMING);
            let button = rt.find(PERMISSION_ALLOW_ONCE_KEY).expect("the button");
            press_at(&mut rt, button);
            assert_eq!(answer_to(&rt, first), ONCE, "{context}");
            match what {
                "renewed" => {
                    let event = AssistantEvent::PermissionRenewed {
                        before: first,
                        prompt: prompt(second, Some(Sample::AsSent), true).renewed(),
                    };
                    rt.update(|s, _| s.apply_code_update(RunnerUpdate::Event(event)));
                }
                "a command, then an edit" => ask(&mut rt, placed(second)),
                _ => {}
            }
            for _ in 0..between {
                rt.frame(1.0 / 60.0);
            }
            rt.state
                .card_clock
                .advance(PERMISSION_ARMING - Duration::from_millis(1));
            let at = on.map_or(button, |key| rt.find(key).expect(key));
            press_at(&mut rt, at);
            assert_eq!(waits(&rt), Some(second), "{context}");
            rt.update(|s, _| s.answer_permission(PermissionDecision::Reject));
        }
    }
}

#[test]
fn a_button_that_allows_waits_as_the_keys_do_and_reject_does_not() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    for (key, decision) in [
        (PERMISSION_ALLOW_ONCE_KEY, ONCE),
        (PERMISSION_ALLOW_EDITS_KEY, EDITS),
    ] {
        let mut rt = window(&fx, home.path(), LARGE);
        ask(&mut rt, prompt(1, Some(Sample::Placed), true));
        passes(&mut rt, PERMISSION_ARMING - Duration::from_millis(1));
        let at = rt.find(key).expect(key);
        press_at(&mut rt, at);
        assert_eq!(answers(&rt), [(1, None)], "{key}");
        assert_eq!(status(&rt), TOO_SOON_MESSAGE, "{key}");
        passes(&mut rt, Duration::from_millis(1));
        press_at(&mut rt, at);
        assert_eq!(answers(&rt), [(1, decision)], "{key}");
    }
    let mut rt = window(&fx, home.path(), LARGE);
    ask(&mut rt, prompt(1, Some(Sample::Placed), true));
    settle(&mut rt);
    click(&mut rt, PERMISSION_REJECT_KEY);
    rt.frame(1.0 / 60.0);
    assert_eq!(answers(&rt), [(1, REJECT)]);

    // By assistive technology and by a finger it is no other.
    for by_touch in [false, true] {
        let mut rt = window(&fx, home.path(), LARGE);
        ask(&mut rt, prompt(1, Some(Sample::Placed), true));
        settle(&mut rt);
        let (x, y) = rt.find(PERMISSION_ALLOW_ONCE_KEY).expect("the button");
        let press = |rt: &mut Runtime<AppState>, time| {
            if by_touch {
                rt.touch(1, rune::TouchPhase::Started, x, y, time);
                rt.frame(1.0 / 60.0);
                rt.touch(1, rune::TouchPhase::Ended, x, y, time + 0.05);
                rt.frame(1.0 / 60.0);
            } else {
                let once = PermissionDecision::AllowOnce;
                rt.update(|s, _| s.press_permission_button(1, once, false));
            }
        };
        press(&mut rt, 0.0);
        assert_eq!(answers(&rt), [(1, None)], "by touch: {by_touch}");
        assert_eq!(status(&rt), TOO_SOON_MESSAGE, "by touch: {by_touch}");
        passes(&mut rt, PERMISSION_ARMING);
        press(&mut rt, 2.0);
        assert_eq!(answers(&rt), [(1, ONCE)], "by touch: {by_touch}");
    }
}

#[test]
fn a_press_that_began_too_early_or_on_another_card_answers_nothing() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    for key in [PERMISSION_ALLOW_ONCE_KEY, PERMISSION_ALLOW_EDITS_KEY] {
        // It begins while the card is new and ends when that could be allowed.
        let mut rt = window(&fx, home.path(), LARGE);
        ask(&mut rt, prompt(1, Some(Sample::Placed), true));
        settle(&mut rt);
        let (x, y) = rt.find(key).expect(key);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        passes(&mut rt, PERMISSION_ARMING);
        rt.pointer_up(x, y);
        settle(&mut rt);
        assert_eq!(answers(&rt), [(1, None)], "{key}");
        assert_eq!(status(&rt), TOO_SOON_MESSAGE, "{key}");
        // The next press is one of its own.
        press_at(&mut rt, (x, y));
        assert_eq!(answers(&rt).len(), 1);
        assert!(answers(&rt)[0].1.is_some(), "{key}");
    }
    for key in [
        PERMISSION_ALLOW_ONCE_KEY,
        PERMISSION_ALLOW_EDITS_KEY,
        PERMISSION_REJECT_KEY,
    ] {
        // Another request takes its place while the button is down.
        let mut rt = window(&fx, home.path(), LARGE);
        ask(&mut rt, prompt(1, Some(Sample::Placed), true));
        passes(&mut rt, PERMISSION_ARMING);
        let (x, y) = rt.find(key).expect(key);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            s.code_assistant
                .resolve_permission(1, PermissionDecision::Cancelled);
        });
        ask(&mut rt, prompt(2, Some(Sample::Placed), true));
        passes(&mut rt, PERMISSION_ARMING);
        assert_eq!(rt.find(key), Some((x, y)), "the same place");
        rt.pointer_up(x, y);
        settle(&mut rt);
        assert_eq!(answers(&rt)[1], (2, None), "{key}");
    }
}

#[test]
fn a_button_answers_the_request_it_was_drawn_for_and_no_other() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path(), LARGE);
    ask(&mut rt, prompt(2, Some(Sample::Placed), true));
    passes(&mut rt, PERMISSION_ARMING);
    for decision in [ONCE, EDITS, REJECT] {
        rt.update(|s, _| {
            s.status_message = None;
            s.press_permission_button(1, decision.unwrap(), false);
        });
        assert_eq!(answers(&rt), [(2, None)], "{decision:?}");
        assert_eq!(status(&rt), ANOTHER_REQUEST_MESSAGE, "{decision:?}");
    }
}

#[test]
fn the_second_of_two_requests_can_be_allowed_after_a_press_on_the_first() {
    allows_the_second_of_two("press");
}

#[test]
fn the_second_of_two_requests_can_be_allowed_after_a_key_for_the_first() {
    allows_the_second_of_two("key");
}

/// Two requests wait. The first is answered in each way there is by press or by key, and then
/// the second allowed in each way there is.
fn allows_the_second_of_two(first_by: &str) {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let ways = [
        ("press", PERMISSION_ALLOW_ONCE_KEY, ONCE),
        ("press", PERMISSION_ALLOW_EDITS_KEY, EDITS),
        ("press", PERMISSION_REJECT_KEY, REJECT),
        ("key", "y", ONCE),
        ("key", "Y", EDITS),
        ("key", "n", REJECT),
    ];
    let answer = |rt: &mut Runtime<AppState>, (how, key, _): (&str, &str, _)| {
        if how == "key" {
            rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
            window_key(rt, Key::Text(key.into()), plain());
        } else {
            let at = rt.find(key).expect(key);
            press_at(rt, at);
        }
    };
    let mut rt = window(&fx, home.path(), LARGE);
    let mut id = 0;
    for first in ways.into_iter().filter(|way| way.0 == first_by) {
        for second in ways.into_iter().filter(|way| way.2 != REJECT) {
            for change in [None, Some(Sample::Placed)] {
                let context = format!("{first:?}, then {second:?}, with {change:?}");
                anew(&mut rt);
                ask(&mut rt, prompt(id + 1, change, true));
                ask(&mut rt, prompt(id + 2, change, true));
                passes(&mut rt, PERMISSION_ARMING);
                answer(&mut rt, first);
                assert_eq!(answer_to(&rt, id + 1), first.2, "{context}");
                assert_eq!(waits(&rt), Some(id + 2), "{context}");
                passes(&mut rt, PERMISSION_ARMING);
                answer(&mut rt, second);
                let said = status(&rt).to_string();
                assert_eq!(answer_to(&rt, id + 2), second.2, "{context}: {said}");
                id += 2;
            }
        }
    }
}

/// The states and the description of the element `key` as assistive technology is told them.
fn told(rt: &Runtime<AppState>, key: &str) -> (bool, String) {
    fn find<'a>(node: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
        if node["key"].as_str() == Some(key) {
            return Some(node);
        }
        let mut children = node["children"].as_array()?.iter();
        children.find_map(|child| find(child, key))
    }
    let tree = accessibility_tree(rt);
    let node = find(&tree, key).expect(key);
    let states = accessible(rt, key).2;
    (
        states.iter().any(|state| state == "disabled"),
        node["description"].as_str().unwrap_or_default().to_string(),
    )
}

#[test]
fn a_button_that_allows_says_when_it_does_not_yet_and_stays_where_it_is() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path(), LARGE);
    ask(&mut rt, prompt(1, Some(Sample::Placed), true));
    passes(&mut rt, PERMISSION_ARMING - Duration::from_millis(1));
    let allowing = [PERMISSION_ALLOW_ONCE_KEY, PERMISSION_ALLOW_EDITS_KEY];
    let buttons = [allowing[0], allowing[1], PERMISSION_REJECT_KEY];
    let places = |rt: &Runtime<AppState>| buttons.map(|key| rect_of_key(rt, key));
    let before = places(&rt);
    for key in allowing {
        assert_eq!(told(&rt, key), (true, NOT_READY_YET.to_string()), "{key}");
    }
    let reject = told(&rt, PERMISSION_REJECT_KEY);
    assert_eq!(reject, (false, String::new()));
    // Nobody touches the window: the card asks for the frame that shows it ready.
    passes(&mut rt, Duration::from_millis(1));
    for key in buttons {
        assert_eq!(told(&rt, key), (false, String::new()), "{key}");
    }
    assert_eq!(places(&rt), before);
    // Covered it is not seen, and counts anew once it is.
    rt.update(|s, _| s.open_about_modal());
    settle(&mut rt);
    rt.update(|s, _| s.about_open = false);
    settle(&mut rt);
    assert!(told(&rt, PERMISSION_ALLOW_ONCE_KEY).0);
    passes(&mut rt, PERMISSION_ARMING);
    assert!(!told(&rt, PERMISSION_ALLOW_ONCE_KEY).0);
}

fn asked() -> String {
    permission_asked_key(1)
}

/// Scrolls all that the request says to `y`.
fn scroll(rt: &mut Runtime<AppState>, y: f32) {
    rt.update(|_, tx| tx.scroll_to_instant(asked(), 0.0, y));
    settle(rt);
}

fn scroll_by(rt: &mut Runtime<AppState>, by: f32) {
    let at = rt.scroll_offset_f64(&asked()).expect("the scroll view").1 as f32;
    scroll(rt, at + by);
}

/// Whether the element `key` is whole in the part of the request that shows.
fn shows(rt: &Runtime<AppState>, key: &str) -> bool {
    let view = rect_of_key(rt, &asked());
    let part = rect_of_key(rt, key);
    part[1] >= view[1] - 0.5 && part[1] + part[3] <= view[1] + view[3] + 0.5
}

/// A card with a long change in a low window, with nothing of it seen but what is at the top.
fn low_card(fx: &Fixture, home: &Path, panel: f32) -> Runtime<AppState> {
    let mut rt = low_window(fx, home, panel);
    ask(&mut rt, prompt(1, Some(Sample::Long), true));
    settle(&mut rt);
    rt
}

fn allowed_first(rt: &mut Runtime<AppState>) {
    passes(rt, PERMISSION_ARMING);
    let at = rt.find(PERMISSION_ALLOW_ONCE_KEY).expect("the button");
    press_at(rt, at);
    assert_eq!(answer_to(rt, 1), ONCE, "{}", status(rt));
}

fn refused(rt: &mut Runtime<AppState>, what: &str) {
    passes(rt, PERMISSION_ARMING);
    let at = rt.find(PERMISSION_ALLOW_ONCE_KEY).expect("the button");
    press_at(rt, at);
    assert_eq!(answers(rt), [(1, None)], "{what}");
    assert_eq!(status(rt), NOT_IN_VIEW_MESSAGE, "{what}");
}

fn allowed(rt: &mut Runtime<AppState>, what: &str) {
    passes(rt, PERMISSION_ARMING);
    let at = rt.find(PERMISSION_ALLOW_ONCE_KEY).expect("the button");
    press_at(rt, at);
    assert_eq!(answers(rt), [(1, ONCE)], "{what}: {}", status(rt));
}

// One test for each part of the rule, `permission_is_in_view`: only that part is missing in it.

/// The keys of the request, the change and the sentence under it on the card of request 1.
fn parts() -> [String; 3] {
    let [request, note] = ["request", "note"].map(|part| format!("code-permission-{part}-1"));
    [request, permission_change_key(1), note]
}

#[test]
fn the_sentence_under_the_change_has_to_be_seen() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let [request, change, note] = parts();
    let mut rt = low_card(&fx, home.path(), LOW);
    assert!(shows(&rt, &request) && shows(&rt, &change) && !shows(&rt, &note));
    refused(&mut rt, "only the end of the request shows it");
    scroll(&mut rt, 1000.0);
    assert!(shows(&rt, &note));
    allowed(&mut rt, "it was seen");
}

#[test]
fn the_change_has_to_be_seen() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let [request, change, note] = parts();
    // From the top to the end without a stop between.
    let mut rt = low_card(&fx, home.path(), LOWEST);
    assert!(shows(&rt, &request) && !shows(&rt, &change));
    scroll(&mut rt, 1000.0);
    assert!(shows(&rt, &note) && !shows(&rt, &change));
    refused(&mut rt, "the change was passed over");
    let (at, view) = (rect_of_key(&rt, &change), rect_of_key(&rt, &asked()));
    scroll_by(&mut rt, at[1] - view[1]);
    assert!(shows(&rt, &change));
    allowed(&mut rt, "it was seen");
}

#[test]
fn what_the_agent_asks_for_has_to_be_seen() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let [request, change, note] = parts();
    // What shows under a dialog is not seen, and it was scrolled away meanwhile.
    let mut rt = low_card(&fx, home.path(), LOW);
    rt.update(|s, _| s.open_about_modal());
    settle(&mut rt);
    scroll(&mut rt, 1000.0);
    rt.update(|s, _| s.about_open = false);
    settle(&mut rt);
    assert!(!shows(&rt, &request) && shows(&rt, &change) && shows(&rt, &note));
    refused(&mut rt, "the request came up under a dialog");
    scroll(&mut rt, 0.0);
    assert!(shows(&rt, &request));
    allowed(&mut rt, "it was seen");
}

#[test]
fn the_answers_have_to_be_in_view() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    // All the rest was seen before the window got so low that they do not fit.
    let mut rt = window(&fx, home.path(), LARGE);
    ask(&mut rt, prompt(1, Some(Sample::Long), true));
    settle(&mut rt);
    rt.viewport = (LARGE.0, 200.0);
    settle(&mut rt);
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    passes(&mut rt, PERMISSION_ARMING);
    window_key(&mut rt, Key::Text("y".into()), plain());
    assert_eq!(answers(&rt), [(1, None)]);
    assert_eq!(status(&rt), NOT_IN_VIEW_MESSAGE);
    rt.viewport = LARGE;
    allowed(&mut rt, "they show again");
}

#[test]
fn the_time_a_card_has_to_show_starts_when_all_of_it_was_seen() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = low_card(&fx, home.path(), LOW);
    passes(&mut rt, PERMISSION_ARMING * 4);
    assert!(told(&rt, PERMISSION_ALLOW_ONCE_KEY).0);
    scroll(&mut rt, 1000.0);
    let at = rt.find(PERMISSION_ALLOW_ONCE_KEY).expect("the button");
    press_at(&mut rt, at);
    assert_eq!(answers(&rt), [(1, None)]);
    assert_eq!(status(&rt), TOO_SOON_MESSAGE);
    allowed(&mut rt, "after the time");
}

#[test]
fn the_next_card_starts_at_its_top_and_is_seen_anew() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = low_card(&fx, home.path(), LOW);
    ask(&mut rt, prompt(2, Some(Sample::Long), true));
    scroll(&mut rt, 1000.0);
    allowed_first(&mut rt);
    passes(&mut rt, PERMISSION_ARMING);
    let offset = rt.scroll_offset_f64(&permission_asked_key(2));
    assert_eq!(offset.map(|at| at.1), Some(0.0));
    let at = rt.find(PERMISSION_ALLOW_ONCE_KEY).expect("the button");
    press_at(&mut rt, at);
    assert_eq!(waits(&rt), Some(2));
    assert_eq!(status(&rt), NOT_IN_VIEW_MESSAGE);
}

/// A command of many lines in a window so low that only the start of it shows.
fn low_command(fx: &Fixture, home: &Path) -> Runtime<AppState> {
    let mut rt = low_window(fx, home, LOWEST_COMMAND);
    let lines: Vec<String> = (1..=41).map(|n| format!("echo {n}")).collect();
    ask(
        &mut rt,
        PermissionPrompt {
            targets: vec![lines.join("\n")],
            ..command(1)
        },
    );
    settle(&mut rt);
    rt
}

#[test]
fn the_sentence_under_the_request_has_to_be_seen() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let [request, _, _] = parts();
    let note = "code-permission-request-note-1";
    let mut rt = low_command(&fx, home.path());
    assert!(shows(&rt, &request) && !shows(&rt, note));
    refused(&mut rt, "nothing says that the request goes on");
    scroll(&mut rt, 1000.0);
    assert!(shows(&rt, note));
    allowed(&mut rt, "it was seen");
}

fn press_key(rt: &mut Runtime<AppState>, key: &str) {
    window_key(rt, Key::Text(key.into()), plain());
}

#[test]
fn n_rejects_a_request_that_was_not_seen_whole() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = low_card(&fx, home.path(), LOW);
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    // Not as the card comes up: that key was meant for something else.
    press_key(&mut rt, "n");
    assert_eq!(answers(&rt), [(1, None)]);
    assert_eq!(status(&rt), TOO_SOON_MESSAGE);
    passes(&mut rt, PERMISSION_ARMING);
    for key in ["y", "Y"] {
        press_key(&mut rt, key);
        assert_eq!(answers(&rt), [(1, None)], "{key}");
        assert_eq!(status(&rt), NOT_IN_VIEW_MESSAGE, "{key}");
    }
    press_key(&mut rt, "n");
    assert_eq!(answers(&rt), [(1, REJECT)]);
}

#[test]
fn a_held_n_rejects_only_the_request_it_was_pressed_for() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = low_card(&fx, home.path(), LOW);
    ask(&mut rt, prompt(2, Some(Sample::Long), true));
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    passes(&mut rt, PERMISSION_ARMING);
    press_key(&mut rt, "n");
    assert_eq!(answers(&rt), [(1, REJECT), (2, None)]);
    // The second press of two that belong together finds the next card too new.
    press_key(&mut rt, "n");
    assert_eq!(waits(&rt), Some(2));
    assert_eq!(status(&rt), TOO_SOON_MESSAGE);
    for _ in 0..4 {
        passes(&mut rt, PERMISSION_ARMING);
        rt.repeat_key(KeyEvent {
            key: Key::Text("n".into()),
            mods: plain(),
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(waits(&rt), Some(2));
    }
    press_key(&mut rt, "n");
    assert_eq!(answers(&rt), [(1, REJECT), (2, REJECT)]);
}

#[test]
fn n_rejects_nothing_from_a_text_field_or_through_what_covers_the_card() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = low_card(&fx, home.path(), LOW);
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    passes(&mut rt, PERMISSION_ARMING);
    rt.update(|s, _| s.pending_focus = Some(crate::ASSISTANT_INPUT_KEY));
    settle(&mut rt);
    press_key(&mut rt, "n");
    assert_eq!(rt.state.assistant_input.text, "n");
    assert_eq!(answers(&rt), [(1, None)], "typed");
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    settle(&mut rt);

    type Step = fn(&mut AppState);
    let covers: [(&str, Step, Step); 3] = [
        (
            "a dialog",
            |s| s.open_about_modal(),
            |s| s.about_open = false,
        ),
        ("Settings", |s| s.open_settings(), |s| s.close_settings()),
        // Not over the card, but the reader is somewhere else.
        (
            "another application",
            |s| s.window_focused = false,
            |s| s.window_focused = true,
        ),
    ];
    for (what, cover, uncover) in covers {
        passes(&mut rt, PERMISSION_ARMING);
        rt.update(|s, _| cover(s));
        if what != "another application" {
            // Before a frame has shown it, and after.
            rt.update(|s, tx| {
                handle_key(s, &text_key("n"), tx);
            });
            assert_eq!(answers(&rt), [(1, None)], "{what}");
        }
        passes(&mut rt, PERMISSION_ARMING);
        press_key(&mut rt, "n");
        assert_eq!(answers(&rt), [(1, None)], "{what}");
        rt.update(|s, _| uncover(s));
        settle(&mut rt);
        // It counts anew once it shows again.
        press_key(&mut rt, "n");
        assert_eq!(answers(&rt), [(1, None)], "after {what}");
    }
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    passes(&mut rt, PERMISSION_ARMING);
    press_key(&mut rt, "n");
    assert_eq!(answers(&rt), [(1, REJECT)]);
}

fn text_key(text: &str) -> KeyEvent {
    KeyEvent {
        key: Key::Text(text.into()),
        mods: plain(),
    }
}

/// Draws the frames a window nobody touches asks for, until it rests. How long it is then until
/// it asks for one more; `None` when it never does.
fn rests(rt: &mut Runtime<AppState>, woken: &AtomicBool) -> Option<Duration> {
    // The one that what was just done to it asks for.
    rt.frame(1.0 / 60.0);
    for _ in 0..200 {
        let wake = rt.next_wake();
        let now = woken.swap(false, Ordering::Relaxed) || wake == Some(Duration::ZERO);
        if !now && !rt.animating() {
            return wake;
        }
        rt.frame(1.0 / 60.0);
    }
    panic!("the window never rests");
}

/// The card gets ready in a window nobody touches.
fn gets_ready(rt: &mut Runtime<AppState>, woken: &AtomicBool, what: &str) {
    let left = rests(rt, woken).unwrap_or_else(|| panic!("{what}: its time never starts"));
    assert!(left <= PERMISSION_ARMING, "{what}: {left:?}");
    assert!(told(rt, PERMISSION_ALLOW_ONCE_KEY).0, "{what}");
    rt.state.card_clock.advance(PERMISSION_ARMING);
    rt.frame(left.as_secs_f64());
    assert_eq!(rests(rt, woken), None, "{what}: it is ready");
    assert!(!told(rt, PERMISSION_ALLOW_ONCE_KEY).0, "{what}");
}

/// Whether the window was woken since [`rests`] last asked.
fn wakes(rt: &mut Runtime<AppState>) -> Arc<AtomicBool> {
    let woken = Arc::new(AtomicBool::new(false));
    let wake = woken.clone();
    rt.update(|s, _| {
        s.set_worker_waker(Arc::new(move || wake.store(true, Ordering::Relaxed)));
    });
    woken
}

#[test]
fn a_card_asks_for_a_frame_only_while_its_time_runs() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = low_card(&fx, home.path(), LOW);
    let woken = wakes(&mut rt);
    assert_eq!(rests(&mut rt, &woken), None, "not all of it was seen");
    rt.update(|_, tx| tx.scroll_to_instant(asked(), 0.0, 1000.0));
    gets_ready(&mut rt, &woken, "scrolled to its end");

    let mut rt = window(&fx, home.path(), LARGE);
    let woken = wakes(&mut rt);
    ask(&mut rt, prompt(1, Some(Sample::Placed), true));
    gets_ready(&mut rt, &woken, "a new card");
    type Step = fn(&mut AppState, &mut rune::Tx);
    let ways: [(&str, Step, Step); 4] = [
        (
            "without the keyboard",
            |s, tx| crate::code_mode_ui::window_focus(s, false, tx),
            |s, tx| crate::code_mode_ui::window_focus(s, true, tx),
        ),
        (
            "off screen",
            |s, tx| crate::code_mode_ui::window_visibility(s, false, tx),
            |s, tx| crate::code_mode_ui::window_visibility(s, true, tx),
        ),
        (
            "under a page",
            |s, _| s.open_settings(),
            |s, _| s.close_settings(),
        ),
        (
            "behind another tab of the panel",
            |s, _| s.inspector_tab = InspectorTab::Comments,
            |s, _| s.inspector_tab = InspectorTab::Assistant,
        ),
    ];
    for (what, away, back) in ways {
        rt.update(away);
        assert_eq!(rests(&mut rt, &woken), None, "{what}");
        rt.update(back);
        gets_ready(&mut rt, &woken, what);
    }
}

#[test]
fn another_assistant_takes_a_waiting_card_away_and_leaves_code_mode() {
    use glintdiff_core::assistant::code_mode::AssistantMode;
    use glintdiff_core::assistant_setup::AssistantField;
    use glintdiff_core::config::{AppConfig, AssistantBackend};
    use glintdiff_core::settings_changes::SettingId;

    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    type Change = fn(&mut AppConfig);
    let changes: [(AssistantField, Change, bool); 3] = [
        (
            AssistantField::Backend,
            |c| c.assistant.backend = AssistantBackend::ClaudeCode,
            true,
        ),
        (
            AssistantField::AcpCommand,
            |c| c.assistant.acp.command = "opencode2 acp".into(),
            true,
        ),
        // The same agent goes on.
        (
            AssistantField::AcpModel,
            |c| c.assistant.acp.model = Some("small".into()),
            false,
        ),
    ];
    for (field, change, leaves) in changes {
        let mut rt = window(&fx, home.path(), LARGE);
        let mut held = None;
        rt.update(|s, _| {
            let runner = s.assistant_runners.runner_mut(AssistantMode::Code);
            held = Some(runner.hold_busy_for_tests());
        });
        let held = held.expect("a turn");
        ask(&mut rt, prompt(1, Some(Sample::Placed), true));
        passes(&mut rt, PERMISSION_ARMING);
        assert!(rt.find(PERMISSION_ALLOW_ONCE_KEY).is_some());
        open_assistant_settings(&mut rt);
        assert!(rt.state.code_mode() && !held.is_cancelled(), "{field:?}");
        rt.update(|s, _| assert!(s.change_setting(SettingId::Assistant(field), change)));
        let context = format!("{field:?}");
        assert_eq!(held.is_cancelled(), leaves, "{context}");
        assert_eq!(rt.state.code_mode(), !leaves, "{context}");
        if leaves {
            let stopped = RunnerUpdate::Finished(Err(AssistantError::Cancelled));
            rt.update(|s, _| s.apply_code_update(stopped));
            let cancelled = Some(PermissionDecision::Cancelled);
            assert_eq!(answers(&rt), [(1, cancelled)], "{context}");
        }
        rt.update(|s, _| s.close_settings());
        settle(&mut rt);
        assert_eq!(waits(&rt), (!leaves).then_some(1), "{context}");
        let shows = rt.find(PERMISSION_ALLOW_ONCE_KEY).is_some();
        assert_eq!(shows, !leaves, "{context}");
    }
}

/// Finish review and Hand off take the panel's place on Changes. A request that waits is named
/// in the status bar meanwhile, no key answers it, and `gy` leads back to its card.
#[test]
fn a_form_in_the_place_of_the_panel_hides_the_card_and_no_key_answers_it() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path(), LARGE);
    type Open = fn(&mut AppState);
    let forms: [(&str, Open); 2] = [
        ("Finish review", |s| {
            s.set_external(glintdiff_core::providers::sample_review_context());
            s.open_publish_modal();
        }),
        ("Hand off", AppState::open_hand_off),
    ];
    for (id, (what, open)) in (1..).zip(forms) {
        ask(&mut rt, prompt(id, Some(Sample::Placed), true));
        passes(&mut rt, PERMISSION_ARMING);
        assert!(rt.find(PERMISSION_ALLOW_ONCE_KEY).is_some(), "{what}");
        rt.update(|s, _| open(s));
        passes(&mut rt, PERMISSION_ARMING);
        assert!(rt.state.side_form().is_some(), "{what}");
        assert!(rt.find(PERMISSION_ALLOW_ONCE_KEY).is_none(), "{what}");
        assert!(rt.find(crate::code_mode_ui::REQUEST_LINE_KEY).is_some());
        assert!(!rt.state.assistant_shown(), "{what}");
        for key in ["y", "Y", "n"] {
            // Whatever has the keyboard in the form or the diff.
            press_key(&mut rt, key);
            rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
            press_key(&mut rt, key);
            rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
        }
        assert_eq!(answer_to(&rt, id), None, "{what}");
        assert!(rt.state.code_mode() && rt.state.code_assistant.busy);

        rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
        press_key(&mut rt, "g");
        press_key(&mut rt, "y");
        assert_eq!(rt.state.side_form(), None, "{what}");
        assert!(rt.find(PERMISSION_ALLOW_ONCE_KEY).is_some(), "{what}");
        // The card came on screen again: its time starts over.
        press_key(&mut rt, "y");
        assert_eq!(answer_to(&rt, id), None, "{what}");
        passes(&mut rt, PERMISSION_ARMING);
        press_key(&mut rt, "y");
        assert_eq!(answer_to(&rt, id), ONCE, "{what}");
    }
}
