//! The question about unsaved text: it shows the text and where it was written.

use super::open_items::long_pull_request;
use super::*;
use crate::quit_ui::{QUIT_DIALOG_KEY, QUIT_DISCARD_KEY, QUIT_DRAFTS_KEY, QUIT_KEEP_KEY};
use crate::repository_ui::SWITCH_DRAFTS_KEY;

/// The texts of the element `key` and of what is in it.
fn texts_in(rt: &Runtime<AppState>, key: &str) -> Vec<String> {
    let inside = format!("{key}/");
    let elements = rt.elements().into_iter().filter(|e| !e.exiting);
    elements
        .filter(|e| e.path.contains(&inside))
        .filter_map(|e| e.text)
        .collect()
}

fn ask_to_quit(rt: &mut Runtime<AppState>) {
    let answer = rt.request_quit(rune::QuitReason::User);
    assert_eq!(answer, rune::QuitResponse::Defer);
    frames(rt);
}

#[test]
fn the_question_shows_each_text_and_where_it_was_written() {
    let fx = create_fixture();
    let key = long_pull_request(&fx);
    let mut config = fx.config.clone();
    config.target = key.target();
    let mut rt = quit_window_runtime(AppState::from_config(config, false));
    settle(&mut rt);
    rt.update(|s, _| {
        s.open_composer(Some(2), None);
        s.composer_body = rune::TextEdit::new("Half a thought about the clamp");
        s.open_publish_modal();
        s.publish_summary = rune::TextEdit::new("Looks good.\n\nOne question below.");
        s.open_thread_reply("PRRT_1");
        s.thread_reply = rune::TextEdit::new("Because callers pass 120.");
        s.assistant_input = rune::TextEdit::new("Who calls this?");
        // Kept for a thread the pull request does not have any more.
        s.thread_actions
            .keep_reply("PRRT_9", "Done in the next push.");
        // What is typed in Settings can be a secret.
        type_a_raw_key(s);
    });
    frames(&mut rt);
    let composer = rt.state.composer_place();
    let pull_request = rt.state.summary_is_for().expect("the form is for one");
    ask_to_quit(&mut rt);
    assert_eq!(
        texts_in(&rt, QUIT_DRAFTS_KEY),
        [
            "The comment you are writing",
            &composer,
            "Half a thought about the clamp",
            "The review summary you are writing",
            &pull_request,
            "Looks good. One question below.",
            "The reply to a GitHub thread you are writing",
            "src/pricing.rs:2",
            "Because callers pass 120.",
            "The reply you kept for a GitHub thread that is not in the pull request any more",
            "Done in the next push.",
            "The question to the assistant you have not sent",
            "Who calls this?",
            "What you typed in Settings and is not applied",
        ]
    );
    assert!(composer.ends_with(":2"), "{composer}");
}

#[test]
fn a_reply_that_is_open_again_is_asked_about_once() {
    let fx = create_fixture();
    let key = long_pull_request(&fx);
    let mut config = fx.config.clone();
    config.target = key.target();
    let mut state = AppState::from_config(config, false);
    state.thread_actions.keep_reply("PRRT_1", "Because");
    state.open_thread_reply("PRRT_1");
    state.thread_reply.insert(" callers pass 120.");
    let drafts = state.unsaved_drafts();
    assert_eq!(drafts.len(), 1, "{drafts:?}");
    assert_eq!(drafts[0].text.as_deref(), Some("Because callers pass 120."));
    assert_eq!(drafts[0].place.as_deref(), Some("src/pricing.rs:2"));
}

#[test]
fn many_texts_scroll_and_the_buttons_stay_in_a_low_window() {
    let fx = create_fixture();
    let mut rt = quit_window_runtime(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    rt.viewport = (900.0, 420.0);
    rt.update(|s, _| {
        for thread in 0..9 {
            let id = format!("PRRT_{thread}");
            s.thread_actions
                .keep_reply(&id, &"A long reply. ".repeat(60));
        }
    });
    frames(&mut rt);
    ask_to_quit(&mut rt);
    for key in [QUIT_DIALOG_KEY, QUIT_DISCARD_KEY, QUIT_KEEP_KEY] {
        let [_, y, _, h] = rect_of_key(&rt, key);
        assert!(y >= 0.0 && y + h <= 420.0, "{key}: {y} {h}");
    }
    let at = |rt: &Runtime<AppState>| rt.scroll_offset_f64(QUIT_DRAFTS_KEY).unwrap().1;
    assert_eq!(at(&rt), 0.0);
    window_key(&mut rt, Key::Down, plain());
    rest(&mut rt);
    let down = at(&rt);
    assert!(down > 0.0);
    window_key(&mut rt, Key::End, plain());
    rest(&mut rt);
    assert!(at(&rt) > down);
    window_key(&mut rt, Key::Home, plain());
    rest(&mut rt);
    assert_eq!(at(&rt), 0.0);
    // Scrolling answers nothing, and `Enter` still keeps everything.
    assert!(rt.state.quit_awaits_answer());
    window_key(&mut rt, Key::Enter, plain());
    assert!(!rt.state.quit_awaits_answer() && !rt.quitted());
    assert_eq!(rt.state.unsaved_drafts().len(), 9);
}

#[test]
fn another_review_asks_with_the_same_list() {
    let fx = create_fixture();
    let key = long_pull_request(&fx);
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    rt.update(|s, _| {
        s.open_composer(None, None);
        s.composer_body = rune::TextEdit::new("Half a thought");
        s.request_target_switch(key.target());
    });
    settle(&mut rt);
    assert!(rt.state.switch_awaits_answer());
    let texts = texts_in(&rt, SWITCH_DRAFTS_KEY);
    assert!(texts.contains(&"Half a thought".to_string()), "{texts:?}");
    assert!(texts.contains(&rt.state.composer_place()), "{texts:?}");
}
