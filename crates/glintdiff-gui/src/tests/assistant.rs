//! The assistant's panel: its answers drawn as Markdown, and what a reader can do with them.

use glintdiff_core::assistant::AssistantEvent;

use super::*;
use crate::frame_ui::WindowTab;

const ANSWER: &str = "## Yes\n\nIt **saturates**, see `src/pricing.rs:2` and \
[the notes](https://example.com/notes).\n\n- first\n- second\n\n\
| Case | Result |\n| --- | --- |\n| 101 | 100 |\n\n\
<script>gone</script>![shot](https://example.com/a.png)\n";

/// A window in Changes with the assistant's panel open.
fn window(fx: &Fixture, home: &std::path::Path) -> Runtime<AppState> {
    let mut rt = polled_window(code_mode_state(fx, home));
    settle(&mut rt);
    rt
}

fn say(rt: &mut Runtime<AppState>, text: &str) {
    rt.update(|s, _| s.assistant.apply(&AssistantEvent::TextDelta(text.into())));
    frames(rt);
}

/// Every text on screen.
fn shown(rt: &Runtime<AppState>) -> String {
    let texts = rt.elements().into_iter().filter(|e| !e.exiting);
    texts.filter_map(|e| e.text).collect::<Vec<_>>().join("\n")
}

#[test]
fn an_answer_is_drawn_as_markdown_while_it_is_written_and_afterwards() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    rt.update(|s, _| s.assistant.begin_turn("Is **this** safe?"));
    say(&mut rt, "It **saturates at a hun");
    let writing = shown(&rt);
    assert!(writing.contains("It saturates at a"), "{writing}");
    assert!(!writing.contains("**saturates"), "{writing}");
    rt.update(|s, _| {
        s.assistant.apply(&AssistantEvent::ResponseDiscarded);
        s.assistant
            .apply(&AssistantEvent::TextDelta(ANSWER.to_string()));
        s.assistant.finish(None);
    });
    settle(&mut rt);
    let done = shown(&rt);
    for text in [
        "Yes",
        "It saturates, see",
        "pricing.rs:2",
        "first",
        "Case",
        "[image: shot]",
    ] {
        assert!(done.contains(text), "{text:?} in {done}");
    }
    for text in ["## Yes", "**saturates", "---", "<script>", "saturates at a"] {
        assert!(!done.contains(text), "{text:?} in {done}");
    }
    // What the reviewer asked stays as they typed it.
    assert!(done.contains("Is **this** safe?"), "{done}");
}

#[test]
fn a_place_in_an_answer_goes_to_its_line_and_a_link_opens_in_the_browser() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    rt.update(|s, _| s.assistant.begin_turn("Where?"));
    say(
        &mut rt,
        "See [the notes](https://example.com/notes).\n\nIt is `src/pricing.rs:2` \n\n",
    );
    let notes = "https://example.com/notes";
    assert_eq!(click_for_urls(&mut rt, notes), [notes]);
    assert!(click_for_urls(&mut rt, "#place:src/pricing.rs:2:4").is_empty());
    settle(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/pricing.rs"));
    let at = rt
        .state
        .active_diff_cursor
        .map(|(side, line, _)| (side, line));
    assert_eq!(at, Some((DiffSide::New, 2)));
}

#[test]
fn an_answer_is_selected_and_copied_across_its_pieces() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    // High enough to show the whole answer.
    let mut rt = assistant_panel::sized(code_mode_state(&fx, home.path()), (1320.0, 1400.0));
    let long = "A sentence of the answer. ".repeat(42);
    rt.update(|s, _| {
        s.assistant.begin_turn("Why?");
        s.assistant.apply(&AssistantEvent::TextDelta(format!(
            "First words.\n\n{long}\n\nLast words.\n"
        )));
        s.assistant.finish(None);
    });
    settle(&mut rt);
    let answer = rt.state.assistant_answers.get(1).expect("prepared");
    assert!(answer.pieces().len() > 1);
    let (from, to) = (
        rect_of_text(&rt, "First words."),
        rect_of_text(&rt, "Last words."),
    );
    drag_select(
        &mut rt,
        (from[0] + 1.0, from[1] + from[3] / 2.0),
        (to[0] + to[2] - 1.0, to[1] + to[3] / 2.0),
    );
    let copied = rt.selected_text().unwrap_or_default();
    assert!(copied.starts_with("First"), "{copied}");
    assert!(copied.trim_end().ends_with("words."), "{copied}");
}

#[test]
fn a_copied_answer_keeps_the_whole_path_of_a_place() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    rt.update(|s, _| {
        s.assistant.begin_turn("Where?");
        s.assistant.apply(&AssistantEvent::TextDelta(
            "Begin at src/pricing.rs:2 and `src/pricing.rs:3` here.\n\n\
             ```rust\nlet a = 1; // src/pricing.rs:2\n```\n\nStop there.\n"
                .into(),
        ));
        s.assistant.finish(None);
    });
    settle(&mut rt);
    let (from, to) = (
        rect_of_text_starting(&rt, "Begin at"),
        rect_of_text(&rt, "Stop there."),
    );
    drag_select(
        &mut rt,
        (from[0] + 1.0, from[1] + 4.0),
        (to[0] + to[2] - 1.0, to[1] + to[3] / 2.0),
    );
    let copied = rt.selected_text().unwrap_or_default();
    let copied = copied.replace('\u{a0}', " ");
    assert!(
        copied.contains("Begin at src/pricing.rs:2 and src/pricing.rs:3 here."),
        "{copied:?}"
    );
    assert!(copied.contains("// src/pricing.rs:2"), "{copied:?}");
}

#[test]
fn a_place_shows_as_much_of_its_path_as_tells_its_file_from_the_others() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    rt.update(|s, _| s.assistant.begin_turn("Where?"));
    say(&mut rt, "It is src/pricing.rs:2 there.\n\n");
    let width = |rt: &Runtime<AppState>, key: &str| rect_of_key(rt, key)[2];
    let alone = width(&rt, "#place:src/pricing.rs:2:4");
    // Another file of that name is listed: the folder shows, or both would read the same.
    rt.update(|s, _| {
        s.repo_files.push("shop/pricing.rs".into());
        s.answer_places_changed();
    });
    settle(&mut rt);
    let told_apart = width(&rt, "#place:src/pricing.rs:2:0");
    assert!(told_apart > alone + 10.0, "{told_apart} and {alone}");
}

#[test]
fn filtering_the_files_prepares_no_answer_again() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    rt.update(|s, _| s.assistant.begin_turn("Where?"));
    say(&mut rt, "It is shop/basket.rs:2 there.\n\n");
    let answers = |s: &AppState| s.assistant_answers.get(1).map(|a| a.pieces().len());
    let prepared = answers(&rt.state);
    assert!(prepared.is_some_and(|pieces| pieces > 0));
    // The poll that prepares does not run in between: what is there was never dropped.
    rt.state.nav_rows_changed();
    rt.state.nav_values_changed();
    assert_eq!(answers(&rt.state), prepared);
    let key = "#place:shop/basket.rs:2:5";
    assert!(rt.find(key).is_none(), "no file of the repository");
    // A listing that arrives has the file: now the answer has its place.
    let shop = fx.config.repo_path.join("shop");
    std::fs::create_dir_all(&shop).unwrap();
    std::fs::write(shop.join("basket.rs"), "pub fn a() {}\npub fn b() {}\n").unwrap();
    for tab in [WindowTab::Code, WindowTab::Changes] {
        rt.update(|s, tx| s.show_tab(tab, Some(tx)));
        settle(&mut rt);
    }
    assert!(
        rt.state
            .repo_files
            .iter()
            .any(|path| path == "shop/basket.rs")
    );
    assert!(rt.find(key).is_some(), "the place is a link now");
}

#[test]
fn a_card_that_was_not_true_any_more_waits_again_and_its_keys_start_over() {
    use glintdiff_core::assistant::RunnerUpdate;
    use glintdiff_core::assistant::code_mode::{
        CARD_RENEWED_MESSAGE, PERMISSION_ARMING, PermissionArming, PermissionDecision,
    };
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    rt.on_key = Some(handle_key);
    rt.window_focus(true);
    rt.update(|s, _| {
        s.enter_code_mode();
        s.code_assistant.begin_turn("Rename it.");
        s.apply_code_update(RunnerUpdate::Event(edit_request(1, true)));
        s.answer_permission(PermissionDecision::AllowOnce);
    });
    frames(&mut rt);
    let AssistantEvent::PermissionRequested(prompt) = edit_request(2, true) else {
        unreachable!()
    };
    rt.update(|s, tx| {
        s.apply_code_update(RunnerUpdate::Event(AssistantEvent::PermissionRenewed {
            before: 1,
            prompt: prompt.renewed(),
        }));
        s.focus_pane(FocusPane::Inspector, tx);
    });
    frames(&mut rt);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(CARD_RENEWED_MESSAGE)
    );
    assert!(shown(&rt).contains(CARD_RENEWED_MESSAGE));
    let waits = |rt: &Runtime<AppState>| {
        let waiting = rt.state.code_assistant.waiting_permission();
        waiting.map(|prompt| prompt.id)
    };
    // The key that answered the card before does not answer this one.
    window_key(&mut rt, Key::Text("y".into()), plain());
    assert_eq!(waits(&rt), Some(2));
    rt.update(|s, _| {
        let long_ago = std::time::Instant::now() - PERMISSION_ARMING;
        s.permission_arming
            .set(PermissionArming::shown_since(2, long_ago));
    });
    window_key(&mut rt, Key::Text("y".into()), plain());
    assert_eq!(waits(&rt), None);
}
