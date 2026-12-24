//! The assistant's panel as a whole: what stays in view, what scrolls and when, what it says
//! of a question, of itself and of what it may do.

use std::sync::Arc;

use glintdiff_core::assistant::code_mode::{
    PERMISSION_ARMING, PermissionArming, PermissionDecision, PermissionPrompt,
};
use glintdiff_core::assistant::permission_change::sample::{self, Sample};
use glintdiff_core::assistant::{
    AssistantError, AssistantEvent, ChatEntry, QuickAction, RunnerUpdate, panel,
};
use glintdiff_core::config::AssistantBackend;

use super::*;
use crate::assistant_panel_ui::{
    ASSISTANT_ABOUT_KEY, ASSISTANT_FOOTER_KEY, ASSISTANT_NAME_KEY, ASSISTANT_SETUP_KEY,
    WHOLE_BRANCH, conversation_key,
};
use crate::code_mode_ui::{
    FILES_CHIP_KEY, NOT_IN_VIEW_MESSAGE, PERMISSION_ALLOW_EDITS_KEY, PERMISSION_ALLOW_ONCE_KEY,
    PERMISSION_CARD_KEY, PERMISSION_REJECT_KEY, permission_asked_key, permission_change_key,
    permission_request_key,
};

pub(super) fn sized(state: AppState, size: (f32, f32)) -> Runtime<AppState> {
    let mut rt = Runtime::new(state, view, size, Env::new(true, 2.0));
    rt.on_key = Some(handle_key);
    rt.poll = Some(crate::poll_state);
    rt.window_focus(true);
    settle(&mut rt);
    rt
}

/// A window in Changes with the assistant's panel open.
fn window(fx: &Fixture, home: &std::path::Path) -> Runtime<AppState> {
    let mut rt = sized(code_mode_state(fx, home), (1320.0, 820.0));
    rt.update(|s, _| s.select_file("src/pricing.rs"));
    settle(&mut rt);
    rt
}

pub(super) fn request(id: u64, change: Option<Sample>, session_eligible: bool) -> AssistantEvent {
    let AssistantEvent::PermissionRequested(prompt) = edit_request(id, session_eligible) else {
        unreachable!()
    };
    AssistantEvent::PermissionRequested(PermissionPrompt {
        change: change.map(|change| Arc::new(sample::change(change, "src/pricing.rs"))),
        ..prompt
    })
}

fn paragraphs(count: usize) -> String {
    (1..=count)
        .map(|n| format!("Paragraph {n} of the answer.\n\n"))
        .collect()
}

/// A conversation that is longer than any window.
fn talked(s: &mut AppState, code: bool) {
    let chat = if code {
        &mut s.code_assistant
    } else {
        &mut s.assistant
    };
    for turn in 0..12 {
        chat.begin_turn(&format!("Question {turn}"));
        chat.apply(&AssistantEvent::TextDelta(paragraphs(8)));
        chat.finish(None);
    }
}

/// The visible text with exactly these words.
fn top_of(rt: &Runtime<AppState>, words: &str) -> f32 {
    rect_of_text(rt, words)[1]
}

fn waits(rt: &Runtime<AppState>) -> Option<u64> {
    let waiting = rt.state.code_assistant.waiting_permission();
    waiting.map(|prompt| prompt.id)
}

/// The card has been on screen for as long as its keys need, where it is on screen.
fn long_seen(rt: &mut Runtime<AppState>, id: u64) {
    let long_ago = std::time::Instant::now() - PERMISSION_ARMING;
    let arming = PermissionArming::shown_since(id, long_ago);
    rt.state.permission_arming.set(arming);
    rt.state.permission_on_screen.set(arming);
}

fn agent_works(s: &mut AppState) {
    s.enter_code_mode();
    talked(s, true);
    s.code_assistant.begin_turn("Rename it.");
}

#[test]
fn the_buttons_of_a_card_and_the_question_box_are_in_view_in_every_window() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let samples = [
        None,
        Some(Sample::Placed),
        Some(Sample::Long),
        Some(Sample::NoText),
    ];
    for size in [
        (1320.0, 820.0),
        (1320.0, 520.0),
        (760.0, 820.0),
        (760.0, 520.0),
    ] {
        let mut rt = sized(code_mode_state(&fx, home.path()), size);
        rt.update(|s, _| agent_works(s));
        for (at, change) in samples.into_iter().enumerate() {
            let id = at as u64 + 1;
            rt.update(|s, tx| {
                s.apply_code_update(RunnerUpdate::Event(request(id, change, true)));
                s.focus_pane(FocusPane::Inspector, tx);
            });
            settle(&mut rt);
            let panel = rect_of_key(&rt, SIDE_PANEL_KEY);
            let mut below = 0.0;
            let mut keys = vec![permission_request_key(id)];
            keys.extend(change.map(|_| permission_change_key(id)));
            keys.extend(
                [
                    PERMISSION_REJECT_KEY,
                    PERMISSION_ALLOW_EDITS_KEY,
                    crate::ASSISTANT_INPUT_KEY,
                ]
                .map(str::to_string),
            );
            for key in keys {
                let [x, y, w, h] = rect_of_key(&rt, &key);
                let context = format!("{key} at {size:?} with {change:?}: {:?}", [x, y, w, h]);
                assert!(h >= 14.0 && y >= below - 0.5, "{context} below {below}");
                assert!(y + h <= panel[1] + panel[3], "{context} in {panel:?}");
                assert!(
                    x >= panel[0] && x + w <= panel[0] + panel[2] + 0.5,
                    "{context}"
                );
                below = y + h;
            }
            let once = rect_of_key(&rt, PERMISSION_ALLOW_ONCE_KEY);
            let reject = rect_of_key(&rt, PERMISSION_REJECT_KEY);
            assert_eq!(once[1], reject[1], "side by side at {size:?}");
            // Once all of it was in view its keys answer; in a low window it is scrolled to.
            rt.update(|_, tx| tx.scroll_to_instant(permission_asked_key(id), 0.0, 1000.0));
            settle(&mut rt);
            long_seen(&mut rt, id);
            window_key(&mut rt, Key::Text("n".into()), plain());
            assert_eq!(waits(&rt), None, "{size:?} with {change:?}");
        }
    }
}

#[test]
fn nothing_is_allowed_while_the_change_or_the_buttons_are_out_of_view() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    // Far too low for a card: the window can be this low only for a moment, or with large text.
    let mut rt = sized(code_mode_state(&fx, home.path()), (1320.0, 330.0));
    rt.update(|s, tx| {
        agent_works(s);
        s.apply_code_update(RunnerUpdate::Event(request(1, Some(Sample::Long), true)));
        s.focus_pane(FocusPane::Inspector, tx);
    });
    settle(&mut rt);
    for key in ["y", "Y"] {
        long_seen(&mut rt, 1);
        window_key(&mut rt, Key::Text(key.into()), plain());
        assert_eq!(waits(&rt), Some(1), "{key}");
        assert_eq!(
            rt.state.status_message.as_deref(),
            Some(NOT_IN_VIEW_MESSAGE),
            "{key}"
        );
    }
    // A press on a button is held to it too, and `Reject` never is.
    rt.update(|s, _| s.status_message = None);
    rt.update(|s, _| s.press_permission_button(1, PermissionDecision::AllowOnce, false));
    assert_eq!(waits(&rt), Some(1));
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(NOT_IN_VIEW_MESSAGE)
    );
    rt.update(|s, _| s.press_permission_button(1, PermissionDecision::Reject, false));
    assert_eq!(waits(&rt), None);

    // In a window that shows it whole the same card can be allowed, and again after another
    // tab of the panel was shown in between.
    let mut rt = sized(code_mode_state(&fx, home.path()), (1320.0, 820.0));
    rt.update(|s, tx| {
        agent_works(s);
        s.apply_code_update(RunnerUpdate::Event(request(1, Some(Sample::Long), true)));
        s.focus_pane(FocusPane::Inspector, tx);
    });
    settle(&mut rt);
    rt.update(|s, _| s.show_inspector_tab(InspectorTab::Comments));
    settle(&mut rt);
    assert!(!rt.state.permission_is_in_view(1), "it is not on screen");
    rt.update(|s, _| s.show_permission_request());
    settle(&mut rt);
    assert!(rt.state.permission_is_in_view(1));
    long_seen(&mut rt, 1);
    window_key(&mut rt, Key::Text("y".into()), plain());
    assert_eq!(waits(&rt), None);
}

#[test]
fn a_new_card_comes_into_view_and_moves_neither_the_text_nor_the_keyboard() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    for reads_back in [false, true] {
        let mut rt = window(&fx, home.path());
        rt.update(|s, _| {
            agent_works(s);
            s.assistant_input = rune::TextEdit::new("and then");
            s.pending_focus = Some(crate::ASSISTANT_INPUT_KEY);
        });
        settle(&mut rt);
        let list = conversation_key(true);
        if reads_back {
            rt.update(move |_, tx| tx.scroll_to_y(list, 300.0));
            settle(&mut rt);
        }
        let view = rect_of_key(&rt, list);
        // What stands in the upper half of the conversation is what is read.
        let read = rt
            .elements()
            .into_iter()
            .find(|e| {
                e.text
                    .as_deref()
                    .is_some_and(|t| t.starts_with("Paragraph"))
                    && e.rect[1] > view[1]
            })
            .map(|e| (e.key.clone(), e.rect))
            .expect("a paragraph");
        rt.update(|s, _| {
            s.apply_code_update(RunnerUpdate::Event(request(1, Some(Sample::Long), true)));
        });
        settle(&mut rt);
        assert!(rt.find(PERMISSION_CARD_KEY).is_some());
        assert!(
            rt.state.permission_is_in_view(1),
            "reads back: {reads_back}"
        );
        assert!(
            rt.elements().into_iter().any(|e| e.rect == read.1),
            "the text moved, reads back: {reads_back}"
        );
        // The keyboard is where it was: what is typed is text.
        window_key(&mut rt, Key::Text("y".into()), plain());
        frames(&mut rt);
        assert_eq!(rt.state.assistant_input.text, "and theny");
        assert_eq!(waits(&rt), Some(1));
    }
}

#[test]
fn an_answer_is_followed_until_its_question_is_at_the_top_and_then_holds_still() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    rt.update(|s, _| talked(s, false));
    settle(&mut rt);
    let list = conversation_key(false);
    // Reading far above when the next question is asked.
    rt.update(move |_, tx| tx.scroll_to_y(list, 0.0));
    settle(&mut rt);
    rt.update(|s, _| {
        s.assistant.begin_turn("The newest question");
        s.follow_answer();
    });
    settle(&mut rt);
    let view = rect_of_key(&rt, list);
    let end = view[1] + view[3];
    assert!(top_of(&rt, "The newest question") < end, "it is in view");
    let mut written = String::new();
    let mut tops = Vec::new();
    for n in 1..=60 {
        let text = format!("Line {n} of the long answer.\n\n");
        written.push_str(&text);
        rt.update(|s, _| s.assistant.apply(&AssistantEvent::TextDelta(text)));
        frames(&mut rt);
        tops.push(top_of(&rt, "The newest question"));
    }
    assert!(tops.windows(2).all(|t| t[1] <= t[0] + 0.5), "{tops:?}");
    let last = *tops.last().unwrap();
    assert!(
        last >= view[1] - 0.5 && last < view[1] + 60.0,
        "the question stays at the top: {last} in {view:?}"
    );
    assert!(
        tops[30..].iter().all(|top| (top - last).abs() < 0.5),
        "{tops:?}"
    );
}

#[test]
fn what_the_assistant_did_is_one_line_that_opens_on_a_press() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    let call = |id: &str, summary: &str| AssistantEvent::ToolCallStarted {
        id: id.into(),
        name: "get_file_diff".into(),
        summary: summary.into(),
    };
    let ended = |id: &str, is_error| AssistantEvent::ToolCallFinished {
        id: id.into(),
        is_error,
    };
    rt.update(|s, _| {
        s.assistant.begin_turn("Is it safe?");
        s.assistant
            .apply(&call("a", "get_file_diff src/pricing.rs"));
        s.assistant.apply(&ended("a", false));
        s.assistant.apply(&call("b", "read_file src/lib.rs"));
    });
    settle(&mut rt);
    let drawn = drawn_text(&rt);
    // While it works the line says what runs.
    assert!(drawn.contains("2 steps"), "{drawn}");
    assert!(drawn.contains("read_file src/lib.rs"), "{drawn}");
    assert!(!drawn.contains("get_file_diff"), "{drawn}");
    assert!(rt.find("assistant-stop").is_some());
    rt.update(|s, _| {
        s.assistant.apply(&ended("b", true));
        s.assistant
            .apply(&AssistantEvent::TextDelta("It is.".into()));
        s.assistant.finish(None);
    });
    settle(&mut rt);
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("2 steps, 1 failed"), "{drawn}");
    assert!(!drawn.contains("read_file"), "{drawn}");
    assert!(rt.find("assistant-stop").is_none());
    let line = rect_of_key(&rt, "assistant-steps-1");
    let (role, _, states) = accessible(&rt, "assistant-steps-line-1");
    assert_eq!(role, "button");
    assert!(states.iter().any(|s| s == "collapsed"), "{states:?}");
    click(&mut rt, "assistant-steps-line-1");
    settle(&mut rt);
    assert_eq!(rect_of_key(&rt, "assistant-steps-1"), line, "it stays put");
    assert!(rt.find("assistant-tool-1").is_some());
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("read_file src/lib.rs"), "{drawn}");
    click(&mut rt, "assistant-steps-line-1");
    settle(&mut rt);
    assert!(rt.find("assistant-tool-1").is_none());
}

#[test]
fn the_panel_says_what_a_question_is_about_what_it_may_do_and_who_answers() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::New, 2, None)));
    frames(&mut rt);
    let words = |rt: &Runtime<AppState>, key: &str| accessible(rt, key).1;
    let about = words(&rt, ASSISTANT_ABOUT_KEY);
    assert!(about.contains("src/pricing.rs"), "{about}");
    assert!(about.contains("the hunk at line 1"), "{about}");
    let footer = |rt: &Runtime<AppState>| words(rt, ASSISTANT_FOOTER_KEY);
    assert!(footer(&rt).contains(panel::MAY_DO_ASK), "{}", footer(&rt));
    assert!(drawn_text(&rt).contains(panel::MAY_DO_ASK));

    // Code Mode asks first, until edits are allowed.
    rt.update(|s, _| s.enter_code_mode());
    frames(&mut rt);
    assert!(footer(&rt).contains(panel::MAY_DO_CODE));

    // Who answers leads to the settings of the assistant.
    click(&mut rt, ASSISTANT_NAME_KEY);
    frames(&mut rt);
    assert!(rt.state.settings.open);
    assert_eq!(
        rt.state.settings.section,
        crate::settings::SettingsSection::Assistant
    );
}

/// The diff that was loaded last stays in memory while a source shows, also of another file.
#[test]
fn a_question_is_about_what_the_pane_shows_and_never_about_a_hunk_of_the_diff_behind_it() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    let hunk_of = |s: &AppState| s.assistant_context().hunk.map(|(index, _)| index);
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::New, 2, None)));
    assert_eq!(hunk_of(&rt.state), Some(0));

    rt.update(|s, _| {
        s.open_repo_file("src/pricing.rs", true);
        s.active_diff_cursor = Some((DiffSide::New, 2, None));
    });
    settle(&mut rt);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    assert_eq!(hunk_of(&rt.state), None);
    let about = accessible(&rt, ASSISTANT_ABOUT_KEY).1;
    assert!(about.contains("src/pricing.rs, line 2"), "{about}");

    // A file that is on its way has no line yet: the cursor is still in the one before it.
    rt.update(|s, _| s.selected_path = Some("src/other.rs".into()));
    let context = rt.state.assistant_context();
    assert_eq!(context.focused_path.as_deref(), Some("src/other.rs"));
    assert_eq!((context.cursor, context.hunk), (None, None));
}

#[test]
fn a_question_keeps_the_file_it_was_about() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    // No agent is started: the program does not exist, and the question stands all the same.
    rt.update(|s, _| {
        s.app_config.assistant.acp.command = "/nowhere/opencode acp".into();
        s.active_diff_cursor = Some((DiffSide::New, 2, None));
        s.ask_assistant("Is it safe?");
        s.cancel_assistant();
    });
    settle(&mut rt);
    let row = rect_of_key(&rt, "assistant-user-0");
    let name = rt
        .elements()
        .into_iter()
        // It is in the lists on the left too.
        .filter(|e| e.rect[0] >= row[0])
        .find(|e| e.text.as_deref() == Some("pricing.rs") && e.rect[1] >= row[1] - 0.5)
        .expect("the file's name on the question");
    assert!(name.rect[1] <= row[1] + row[3]);
}

/// A question of a button that is about the branch says so, and takes nothing of the file that
/// happens to be in the pane with it, in the panel and in what is sent.
#[test]
fn a_question_about_the_branch_is_not_about_the_file_in_the_pane() {
    let fx = create_fixture();
    for code in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let mut rt = window(&fx, home.path());
        rt.update(move |s, _| {
            s.app_config.assistant.acp.command = "/nowhere/opencode acp".into();
            s.active_diff_cursor = Some((DiffSide::New, 2, None));
            let context = s.assistant_context();
            assert!(context.focused_path.is_some());
            let asked = QuickAction::SummarizeBranch.prompt(&context).unwrap();
            match code {
                true => {
                    s.enter_code_mode();
                    s.ask_code(&asked);
                }
                false => {
                    s.run_assistant_quick_action(QuickAction::SummarizeBranch);
                }
            }
            s.cancel_assistant();
        });
        settle(&mut rt);
        let asked = |s: &AppState| {
            let chat = match code {
                true => &s.code_assistant,
                false => &s.assistant,
            };
            chat.entries.iter().find_map(|entry| match entry {
                ChatEntry::User { about, .. } => Some(about.clone()),
                _ => None,
            })
        };
        assert_eq!(asked(&rt.state), Some(None), "code: {code}");
        let row = rect_of_key(&rt, "assistant-user-0");
        let words: Vec<String> = (rt.elements().into_iter())
            .filter(|e| e.rect[0] >= row[0] && e.rect[1] >= row[1] - 0.5)
            .filter(|e| e.rect[1] + e.rect[3] <= row[1] + row[3] + 0.5)
            .filter_map(|e| e.text)
            .collect();
        assert!(words.iter().any(|w| w == WHOLE_BRANCH), "{words:?}");
        assert!(!words.iter().any(|w| w.contains("pricing.rs")), "{words:?}");
    }
}

#[test]
fn with_no_assistant_the_panel_says_what_it_can_do_and_leads_to_its_settings() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut state = code_mode_state(&fx, home.path());
    state.app_config.assistant.backend = AssistantBackend::Off;
    let mut rt = sized(state, (1320.0, 820.0));
    let drawn = drawn_text(&rt);
    assert!(drawn.contains(panel::OFF_TITLE), "{drawn}");
    assert!(drawn.contains(panel::OFF_TEXT), "{drawn}");
    assert!(rt.find(crate::ASSISTANT_INPUT_KEY).is_none());
    // `A` gives the keyboard to the button, which `Enter` presses.
    rt.update(|s, _| s.open_assistant());
    settle(&mut rt);
    assert_eq!(focused_element(&rt).as_deref(), Some(ASSISTANT_SETUP_KEY));
    window_key(&mut rt, Key::Enter, plain());
    assert!(rt.state.settings.open);
    assert_eq!(
        rt.state.settings.section,
        crate::settings::SettingsSection::Assistant
    );
    window_key(&mut rt, Key::Escape, plain());
    // What was typed before it was turned off is not lost.
    rt.update(|s, _| s.assistant_input = rune::TextEdit::new("half a question"));
    settle(&mut rt);
    assert!(rt.find(crate::ASSISTANT_INPUT_KEY).is_some());

    // One that is set up and lacks something says what.
    rt.update(|s, _| {
        s.assistant_input = rune::TextEdit::default();
        s.app_config.assistant.backend = AssistantBackend::Acp;
        s.app_config.assistant.acp.command = String::new();
    });
    settle(&mut rt);
    let drawn = drawn_text(&rt);
    assert!(drawn.contains(panel::NOT_READY_TITLE), "{drawn}");
    assert!(drawn.contains("Pick an agent"), "{drawn}");
    assert!(rt.find(ASSISTANT_SETUP_KEY).is_some());
}

#[test]
fn a_turn_that_was_stopped_failed_or_changed_files_says_so_in_the_conversation() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    rt.update(|s, _| {
        s.assistant.begin_turn("One");
        s.assistant.finish(Some(&AssistantError::Cancelled));
        s.assistant.begin_turn("Two");
        s.assistant
            .finish(Some(&AssistantError::Agent("the model is gone".into())));
    });
    settle(&mut rt);
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("Stopped."), "{drawn}");
    assert!(drawn.contains("the model is gone"), "{drawn}");

    rt.update(|s, _| {
        s.enter_code_mode();
        s.code_agent = Some(glintdiff_core::assistant::code_mode::CodeAgent::Opencode);
        s.code_assistant.begin_turn("Rename it.");
        s.apply_code_update(RunnerUpdate::Event(request(1, None, false)));
        let AssistantEvent::PermissionRequested(prompt) = request(1, None, false) else {
            unreachable!()
        };
        s.answer_permission(PermissionDecision::AllowOnce);
        for event in [
            AssistantEvent::ToolCallStarted {
                id: prompt.tool_call_id.clone(),
                name: "edit".into(),
                summary: prompt.title,
            },
            AssistantEvent::ToolCallFinished {
                id: prompt.tool_call_id,
                is_error: false,
            },
            AssistantEvent::FilesModified(1),
        ] {
            s.code_assistant.apply(&event);
        }
        s.code_assistant.finish(None);
    });
    settle(&mut rt);
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("Edited src/pricing.rs"), "{drawn}");
    assert!(drawn.contains("Allowed once"), "{drawn}");
    let (role, name, _) = accessible(&rt, FILES_CHIP_KEY);
    assert_eq!(role, "button");
    assert!(name.contains("1 file changed by opencode"), "{name}");
    // It leads to the changed files, and Code Mode stays on.
    rt.update(|s, tx| s.switch_workspace_view(WorkspaceView::Repo, Some(tx)));
    rt.update(|s, _| s.inspector_tab = InspectorTab::Assistant);
    settle(&mut rt);
    click(&mut rt, FILES_CHIP_KEY);
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Review);
    assert!(rt.state.code_mode());
}

#[test]
fn a_long_conversation_builds_the_rows_in_view_and_keeps_the_place_that_is_read() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    rt.update(|s, _| (0..12).for_each(|_| talked(s, false)));
    settle(&mut rt);
    let questions = |rt: &Runtime<AppState>| {
        let keys = rt.elements().into_iter().filter_map(|e| e.key);
        keys.filter(|key| key.starts_with("assistant-user-"))
            .count()
    };
    assert!((1..30).contains(&questions(&rt)), "{}", questions(&rt));
    let list = conversation_key(false);
    let offset = |rt: &Runtime<AppState>| rt.scroll_offset_f64(list).unwrap().1;
    let end = offset(&rt);
    assert!(end > 1000.0, "it opens at its end: {end}");
    rt.update(move |_, tx| tx.scroll_to_instant(list, 0.0, 900.0));
    settle(&mut rt);
    let read = offset(&rt);
    // Another tab of the panel and back.
    rt.update(|s, _| s.show_inspector_tab(InspectorTab::Comments));
    settle(&mut rt);
    rt.update(|s, _| s.show_inspector_tab(InspectorTab::Assistant));
    settle(&mut rt);
    assert!((offset(&rt) - read).abs() < 1.0, "{} / {read}", offset(&rt));
    // The keys of the panel scroll the conversation.
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    settle(&mut rt);
    window_key(&mut rt, Key::Text("j".into()), plain());
    settle(&mut rt);
    assert!(offset(&rt) > read + 1.0);
}

#[test]
fn the_empty_code_mode_panel_says_which_files_the_agent_reads_without_asking() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    rt.update(|s, _| s.enter_code_mode());
    for (command, late) in [
        ("opencode acp", false),
        ("codex-acp", false),
        ("copilot --acp --stdio", true),
        ("claude-agent-acp", true),
    ] {
        rt.update(|s, _| s.app_config.assistant.acp.command = command.to_string());
        settle(&mut rt);
        assert!(rt.find("assistant-empty").is_some());
        let drawn = drawn_text(&rt);
        assert!(drawn.contains("It asks you before every edit"), "{drawn}");
        assert_eq!(
            drawn.contains("GlintDiff stops it only after it has read one"),
            late,
            "{command}: {drawn}"
        );
    }
}
