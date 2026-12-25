use std::path::PathBuf;

use chrono::Utc;

use super::*;
use crate::assistant::AssistantEvent;
use crate::store::{AnchorKind, CommentProposal, ProposalState};

fn step(chat: &mut AssistantChat, id: &str, failed: bool) {
    begin_step(chat, id);
    chat.apply(&AssistantEvent::ToolCallFinished {
        id: id.into(),
        is_error: failed,
    });
}

fn begin_step(chat: &mut AssistantChat, id: &str) {
    chat.apply(&AssistantEvent::ToolCallStarted {
        id: id.into(),
        name: "get_hunk".into(),
        summary: format!("get_hunk {id}"),
    });
}

fn say(chat: &mut AssistantChat, text: &str) {
    chat.apply(&AssistantEvent::TextDelta(text.into()));
}

fn prompt(id: u64, call: &str) -> PermissionPrompt {
    PermissionPrompt {
        id,
        tool_call_id: call.into(),
        kind: PermissionKind::Edit,
        title: "Edit src/client.rs".into(),
        targets: vec!["src/client.rs".into()],
        files: vec![PathBuf::from("src/client.rs")],
        session_eligible: true,
        more: Vec::new(),
        change: None,
    }
}

fn proposal(id: i64) -> CommentProposal {
    CommentProposal {
        id,
        session_id: 1,
        path: Some("src/client.rs".into()),
        anchor_kind: AnchorKind::Line,
        side: DiffSide::New,
        start_line: Some(33),
        end_line: Some(33),
        hunk_hash: None,
        label: "change".into(),
        blocking: false,
        body: "Say why.".into(),
        snippet: None,
        author_name: "assistant".into(),
        state: ProposalState::Pending,
        comment_id: None,
        created_at: Utc::now(),
    }
}

fn none_open() -> BTreeSet<usize> {
    BTreeSet::new()
}

#[test]
fn steps_fold_into_one_line_that_opens() {
    let mut chat = AssistantChat::default();
    chat.begin_turn("Is it safe?");
    step(&mut chat, "a", false);
    step(&mut chat, "b", true);
    step(&mut chat, "c", false);
    say(&mut chat, "Yes.");
    step(&mut chat, "d", false);
    chat.finish(None);

    let steps = |entry, count, failed, open| PanelRow::Steps {
        entry,
        count,
        failed,
        running: None,
        open,
    };
    assert_eq!(
        rows(&chat, &none_open()),
        [
            PanelRow::Question { entry: 0 },
            steps(1, 3, 1, false),
            PanelRow::Answer { entry: 4 },
            steps(5, 1, 0, false),
        ]
    );
    assert_eq!(
        rows(&chat, &BTreeSet::from([1])),
        [
            PanelRow::Question { entry: 0 },
            steps(1, 3, 1, true),
            PanelRow::Step { entry: 1 },
            PanelRow::Step { entry: 2 },
            PanelRow::Step { entry: 3 },
            PanelRow::Answer { entry: 4 },
            steps(5, 1, 0, false),
        ]
    );
    assert_eq!(steps_label(3, 1), "3 steps, 1 failed");
    assert_eq!(steps_label(1, 0), "1 step");
}

#[test]
fn a_line_of_steps_keeps_its_key_while_steps_are_added_to_it() {
    let mut chat = AssistantChat::default();
    chat.begin_turn("Is it safe?");
    let mut keys = Vec::new();
    for id in ["a", "b", "c"] {
        begin_step(&mut chat, id);
        let shown = rows(&chat, &none_open());
        assert_eq!(shown.len(), 2, "{shown:?}");
        let PanelRow::Steps { running, .. } = shown[1] else {
            panic!("{shown:?}");
        };
        assert_eq!(running, Some(chat.entries.len() - 1));
        keys.push(shown[1].key());
        chat.apply(&AssistantEvent::ToolCallFinished {
            id: id.into(),
            is_error: false,
        });
    }
    assert!(keys.iter().all(|key| *key == keys[0]), "{keys:?}");
}

#[test]
fn a_request_has_one_line_once_it_is_answered_and_none_while_the_card_shows_it() {
    let mut chat = AssistantChat::default();
    chat.begin_turn("Fix it");
    step(&mut chat, "look", false);
    begin_step(&mut chat, "edit");
    chat.apply(&AssistantEvent::PermissionRequested(prompt(1, "edit")));
    chat.apply(&AssistantEvent::PermissionRequested(prompt(2, "other")));
    let look = PanelRow::Steps {
        entry: 1,
        count: 1,
        failed: 0,
        running: None,
        open: false,
    };
    // The card shows the first; the second waits behind it and is said.
    assert_eq!(
        rows(&chat, &none_open()),
        [
            PanelRow::Question { entry: 0 },
            look,
            PanelRow::Request {
                entry: 4,
                call: None
            },
        ]
    );
    let waiting = request_line(&prompt(2, "other"), None, None);
    assert_eq!(
        waiting,
        (
            "Edit src/client.rs".to_string(),
            "Waits for your answer".to_string()
        )
    );

    chat.apply(&AssistantEvent::PermissionResolved {
        id: 1,
        decision: PermissionDecision::AllowOnce,
    });
    chat.apply(&AssistantEvent::PermissionResolved {
        id: 2,
        decision: PermissionDecision::Reject,
    });
    chat.apply(&AssistantEvent::ToolCallFinished {
        id: "edit".into(),
        is_error: false,
    });
    assert_eq!(
        rows(&chat, &none_open())[2..],
        [
            PanelRow::Request {
                entry: 3,
                call: Some(ToolStatus::Done)
            },
            PanelRow::Request {
                entry: 4,
                call: None
            },
        ]
    );
}

#[test]
fn an_answered_request_says_what_became_of_it() {
    let line = |decision, call| request_line(&prompt(1, "c"), Some(decision), call);
    let pair = |what: &str, how: &str| (what.to_string(), how.to_string());
    assert_eq!(
        line(PermissionDecision::AllowOnce, Some(ToolStatus::Done)),
        pair("Edited src/client.rs", "Allowed once")
    );
    assert_eq!(
        line(PermissionDecision::AllowOnce, Some(ToolStatus::Running)),
        pair("Edit src/client.rs", "Allowed once")
    );
    // Allowed and not done is not said to be done.
    assert_eq!(
        line(PermissionDecision::AllowOnce, Some(ToolStatus::Failed)),
        pair("Edit src/client.rs", "Allowed once, but it failed")
    );
    assert_eq!(
        line(PermissionDecision::Reject, Some(ToolStatus::Failed)),
        pair("Edit src/client.rs", "Rejected")
    );
    assert_eq!(
        line(PermissionDecision::Cancelled, None),
        pair("Edit src/client.rs", "Cancelled")
    );
    let command = PermissionPrompt {
        kind: PermissionKind::Execute,
        title: "Run tests".into(),
        targets: vec!["cargo test".into()],
        ..prompt(1, "c")
    };
    assert_eq!(
        request_line(
            &command,
            Some(PermissionDecision::AllowOnce),
            Some(ToolStatus::Done)
        )
        .0,
        "Ran cargo test"
    );
    // A turn that stops right after the approval: nothing says that the call was made.
    for (prompt, what) in [
        (&command, "Run cargo test"),
        (&prompt(1, "c"), "Edit src/client.rs"),
    ] {
        assert_eq!(
            request_line(prompt, Some(PermissionDecision::AllowOnce), None),
            pair(what, "Allowed once")
        );
    }
}

#[test]
fn only_the_change_of_the_last_turn_leads_to_the_changes() {
    let mut chat = AssistantChat::default();
    for question in ["one", "two"] {
        chat.begin_turn(question);
        chat.apply(&AssistantEvent::FilesModified(1));
        chat.finish(None);
    }
    let newest = |chat: &AssistantChat| {
        rows(chat, &none_open())
            .into_iter()
            .filter_map(|row| match row {
                PanelRow::FilesChanged { newest, .. } => Some(newest),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(newest(&chat), [false, true]);
    chat.begin_turn("three");
    assert_eq!(newest(&chat), [false, false]);
    assert_eq!(
        files_changed_by(1, "opencode"),
        "1 file changed by opencode"
    );
    assert_eq!(
        files_changed_by(3, super::super::code_mode::UNNAMED_AGENT),
        "3 files changed by the agent"
    );
}

#[test]
fn a_suggestion_stays_where_it_was_made_while_the_conversation_goes_on() {
    let mut chat = AssistantChat::default();
    chat.set_proposals(vec![proposal(1)]);
    chat.begin_turn("Review it");
    say(&mut chat, "One thing.");
    chat.finish(None);
    chat.set_proposals(vec![proposal(1), proposal(2)]);
    chat.begin_turn("And now?");
    say(&mut chat, "Fine.");

    let suggestion = |id| PanelRow::Suggestion { id };
    let expected = |second| {
        [
            // It was there before anything was asked.
            suggestion(1),
            PanelRow::Question { entry: 0 },
            PanelRow::Answer { entry: 1 },
            second,
            PanelRow::Question { entry: 2 },
            PanelRow::Answer { entry: 3 },
        ]
    };
    assert_eq!(rows(&chat, &none_open()), expected(suggestion(2)));

    // An answer leaves a line in its place, wherever it was given.
    chat.suggestion_answered(2, SuggestionAnswer::Added);
    chat.set_proposals(vec![proposal(1)]);
    assert_eq!(
        rows(&chat, &none_open()),
        expected(PanelRow::Suggested { id: 2 })
    );
    assert_eq!(
        chat.answered_suggestion(2).as_deref(),
        Some("Added to your comments: src/client.rs:33")
    );
    // One that another program answered is gone without a line.
    chat.set_proposals(Vec::new());
    assert!(!rows(&chat, &none_open()).contains(&suggestion(1)));
    assert_eq!(chat.answered_suggestion(1), None);
}

#[test]
fn a_cleared_conversation_keeps_the_suggestions_that_wait_and_nothing_else() {
    let mut chat = AssistantChat::default();
    chat.begin_turn("Review it");
    say(&mut chat, "Two things.");
    chat.finish(None);
    chat.set_proposals(vec![proposal(1), proposal(2)]);
    chat.suggestion_answered(1, SuggestionAnswer::Dismissed);
    chat.set_proposals(vec![proposal(2)]);
    chat.clear();
    assert_eq!(rows(&chat, &none_open()), [PanelRow::Suggestion { id: 2 }]);
    chat.begin_turn("Again");
    assert_eq!(
        rows(&chat, &none_open()),
        [
            PanelRow::Suggestion { id: 2 },
            PanelRow::Question { entry: 0 }
        ]
    );
}

#[test]
fn a_question_says_what_it_is_about_and_so_does_a_stored_one() {
    let ctx = |hunk: Option<&str>, cursor| PromptContext {
        focused_path: Some("src/http/session.rs".into()),
        hunk: hunk.map(|header| (2, header.to_string())),
        cursor,
        ..PromptContext::default()
    };
    let cases = [
        (
            ctx(
                Some("@@ -30,6 +33,9 @@ fn open()"),
                Some((DiffSide::New, 36)),
            ),
            Some("the hunk at line 33"),
        ),
        (ctx(None, Some((DiffSide::New, 50))), Some("line 50")),
        (
            ctx(None, Some((DiffSide::Old, 7))),
            Some("line 7 of the old side"),
        ),
        (ctx(None, None), None),
    ];
    for (ctx, place) in cases {
        let subject = Subject::of(&ctx).unwrap();
        assert_eq!(subject.path, "src/http/session.rs");
        assert_eq!(subject.file_name(), "session.rs");
        assert_eq!(subject.place.as_deref(), place);
        let stored = ctx.question("Why?");
        assert_eq!(Subject::of_question(&stored.text()), Some(subject.clone()));
        let chat = AssistantChat::from_history(&[stored]);
        let ChatEntry::User { about, .. } = &chat.entries[0] else {
            panic!("{chat:?}");
        };
        assert_eq!(about.as_ref(), Some(&subject));

        // One about the review as a whole names no file, and neither does what is sent.
        let whole = ctx.of_the_review();
        assert_eq!(Subject::of(&whole), None);
        assert_eq!(Subject::of_question(&whole.question("Why?").text()), None);
    }
    assert_eq!(Subject::of(&PromptContext::default()), None);
    assert_eq!(Subject::of_question("Focused file: a.rs"), None);
}

#[test]
fn the_footer_says_what_the_assistant_may_do() {
    assert_eq!(may_do(AssistantMode::ReviewReadOnly, true), MAY_DO_ASK);
    assert_eq!(may_do(AssistantMode::Code, false), MAY_DO_CODE);
    assert_eq!(may_do(AssistantMode::Code, true), MAY_DO_EDITS_ALLOWED);
}
