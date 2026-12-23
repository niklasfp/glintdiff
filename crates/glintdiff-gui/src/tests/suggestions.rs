//! A comment the assistant suggests, in the diff and in its panel: one draft with two cards.

use glintdiff_core::assistant::{AssistantEvent, panel};

use super::*;
use crate::rows::DiffRow;
use crate::suggestion_ui::diff_card_key;

const FILE: &str = "src/pricing.rs";

/// A window in Changes with `src/pricing.rs` in the pane and the assistant's panel open.
fn window(fx: &Fixture, home: &std::path::Path) -> Runtime<AppState> {
    let mut rt = polled_window(code_mode_state(fx, home));
    rt.update(|s, _| s.select_file(FILE));
    settle(&mut rt);
    rt
}

fn draft(body: &str) -> NewComment {
    NewComment {
        session_id: 0,
        path: Some(FILE.into()),
        anchor_kind: AnchorKind::Line,
        side: DiffSide::New,
        start_line: Some(2),
        end_line: Some(2),
        hunk_hash: None,
        label: "question".into(),
        blocking: false,
        body: body.into(),
        snippet: None,
    }
}

/// The assistant suggests `drafts` in its answer. Their ids.
fn suggest(rt: &mut Runtime<AppState>, drafts: &[NewComment]) -> Vec<i64> {
    let ws = rt.state.workspace.as_ref().unwrap();
    let ids = drafts
        .iter()
        .map(|draft| {
            let draft = NewComment {
                session_id: ws.session.id,
                ..draft.clone()
            };
            let stored = ws.store.add_comment_proposal(&draft, "assistant");
            stored.unwrap().id
        })
        .collect();
    rt.update(|s, _| {
        s.assistant.begin_turn("What is wrong?");
        s.assistant
            .apply(&AssistantEvent::TextDelta("See my suggestion.".into()));
        s.assistant.finish(None);
        s.refresh_entries();
    });
    settle(rt);
    ids
}

fn in_panel(id: i64) -> String {
    format!("assistant-proposal-card-{id}")
}

fn both(rt: &Runtime<AppState>, id: i64) -> (bool, bool) {
    (
        rt.find(&diff_card_key(id)).is_some(),
        rt.find(&in_panel(id)).is_some(),
    )
}

/// The rows of the diff that are cards, in order: what is under which line.
fn cards(rt: &Runtime<AppState>) -> Vec<(DiffRow, Option<i64>)> {
    let rows = rt.state.diff_rows();
    rows.rows()
        .iter()
        .filter(|row| row.is_card())
        .map(|row| (*row, rows.suggestion_of_row(*row)))
        .collect()
}

#[test]
fn a_suggestion_added_in_the_diff_is_answered_in_the_panel_too() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    let id = suggest(&mut rt, &[draft("Should this **saturate**?")])[0];
    assert_eq!(both(&rt, id), (true, true));
    assert!(rt.state.all_comments.is_empty(), "it is no comment yet");
    // Its text is Markdown in both, and it says whose it is.
    let drawn = drawn_text(&rt);
    assert_eq!(drawn.matches(panel::SUGGESTED_BY).count(), 2, "{drawn}");
    assert!(!drawn.contains("**saturate**"), "{drawn}");
    // It stands under the line it is about.
    let line = rt.state.diff_rows().row_of_line(DiffSide::New, 2).unwrap();
    let below = rt.state.diff_rows().get(line + 1).unwrap();
    assert_eq!(rt.state.diff_rows().suggestion_of_row(below), Some(id));

    click(&mut rt, &format!("diff-suggestion-accept-{id}"));
    settle(&mut rt);
    assert_eq!(both(&rt, id), (false, false));
    let comment = &rt.state.all_comments[0];
    assert_eq!(comment.body, "Should this **saturate**?");
    assert_eq!(
        (comment.start_line, comment.label.as_str()),
        (Some(2), "question")
    );
    assert!(rt.find(&format!("inline-comment-{}", comment.id)).is_some());
    let drawn = drawn_text(&rt);
    assert!(
        drawn.contains("Added to your comments: src/pricing.rs:2"),
        "{drawn}"
    );
}

#[test]
fn a_suggestion_dismissed_in_the_panel_is_gone_from_the_diff() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    let ids = suggest(&mut rt, &[draft("Rename?"), draft("Test it?")]);
    click(&mut rt, &format!("assistant-proposal-dismiss-{}", ids[0]));
    settle(&mut rt);
    assert_eq!(both(&rt, ids[0]), (false, false));
    assert_eq!(both(&rt, ids[1]), (true, true), "the other one waits");
    assert!(rt.state.all_comments.is_empty());
    let drawn = drawn_text(&rt);
    assert!(
        drawn.contains("Suggestion dismissed: src/pricing.rs:2"),
        "{drawn}"
    );
    // Code Mode's conversation holds the same drafts.
    rt.update(|s, _| s.enter_code_mode());
    settle(&mut rt);
    assert_eq!(both(&rt, ids[0]), (false, false));
    assert_eq!(both(&rt, ids[1]), (true, true));
}

/// The reload that follows an answer can take a while. No card waits for it.
#[test]
fn an_answered_suggestion_is_gone_from_both_places_before_anything_is_loaded_again() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    let ids = suggest(&mut rt, &[draft("Rename?"), draft("Test it?")]);
    rt.update(|s, _| s.hold_answers());
    click(&mut rt, &format!("diff-suggestion-accept-{}", ids[0]));
    frames(&mut rt);
    assert_eq!(both(&rt, ids[0]), (false, false));
    assert_eq!(both(&rt, ids[1]), (true, true));
    click(&mut rt, &format!("assistant-proposal-dismiss-{}", ids[1]));
    frames(&mut rt);
    assert_eq!(both(&rt, ids[1]), (false, false));
}

#[test]
fn a_suggestion_edited_first_is_added_as_it_was_edited_or_stays() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    let id = suggest(&mut rt, &[draft("Should this saturate?")])[0];
    for keys in ["diff-suggestion", "assistant-proposal"] {
        click(&mut rt, &format!("{keys}-edit-{id}"));
        settle(&mut rt);
        assert!(rt.state.composer_open);
        assert_eq!(rt.state.composer_body.text, "Should this saturate?");
        assert_eq!(rt.state.composer_label.label(), "question");
        assert_eq!(
            text_of_key(&rt, "composer-title"),
            "Edit suggestion on src/pricing.rs:2"
        );
        // Put aside, it is a suggestion as before.
        window_key(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        assert!(!rt.state.composer_open);
        assert_eq!(both(&rt, id), (true, true));
        assert!(rt.state.all_comments.is_empty());
    }
    click(&mut rt, &format!("diff-suggestion-edit-{id}"));
    settle(&mut rt);
    window_key(&mut rt, Key::Text(" Yes.".into()), plain());
    rt.update(|s, _| s.composer_label.select("nit"));
    click(&mut rt, "composer-save");
    settle(&mut rt);
    assert!(!rt.state.composer_open);
    assert_eq!(both(&rt, id), (false, false));
    let comment = &rt.state.all_comments[0];
    assert_eq!(comment.body, "Should this saturate? Yes.");
    assert_eq!(
        (comment.start_line, comment.label.as_str()),
        (Some(2), "nit")
    );

    // An edit of a comment is an edit of that comment, also when a suggestion has its number.
    let own = comment.id;
    rt.update(|s, _| s.open_comment_editor(own));
    settle(&mut rt);
    assert_eq!(
        text_of_key(&rt, "composer-title"),
        "Edit comment on src/pricing.rs:2"
    );
}

#[test]
fn an_edit_that_cannot_be_stored_keeps_its_text() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    let id = suggest(&mut rt, &[draft("Rename?")])[0];
    rt.update(|s, _| s.open_suggestion_editor(id));
    // Another window dismissed it meanwhile.
    let store = &rt.state.workspace.as_ref().unwrap().store;
    store.dismiss_comment_proposal(id).unwrap();
    rt.update(|s, _| {
        s.composer_body = rune::TextEdit::new("My own words");
        s.submit_composer();
    });
    settle(&mut rt);
    assert!(rt.state.composer_open);
    assert_eq!(rt.state.composer_body.text, "My own words");
    assert!(rt.state.all_comments.is_empty());
}

#[test]
fn a_suggestion_shows_where_its_anchor_is_and_once() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    let hash = rt.state.focused.as_ref().unwrap().diff.hunks[0]
        .hunk_hash
        .clone();
    let base = draft("x");
    let on = |anchor_kind, side, start_line, hunk_hash| NewComment {
        anchor_kind,
        side,
        start_line,
        end_line: start_line,
        hunk_hash,
        ..base.clone()
    };
    let drafts = [
        on(AnchorKind::File, DiffSide::New, None, None),
        on(AnchorKind::Hunk, DiffSide::New, None, Some(hash)),
        on(AnchorKind::Line, DiffSide::Old, Some(2), None),
        // Neither is in the diff: the panel alone has them.
        on(AnchorKind::Line, DiffSide::New, Some(400), None),
        NewComment {
            path: None,
            ..on(AnchorKind::Branch, DiffSide::New, None, None)
        },
    ];
    let ids = suggest(&mut rt, &drafts);
    for layout in [DiffLayoutMode::Unified, DiffLayoutMode::SideBySide] {
        rt.update(|s, _| {
            s.diff_layout = layout;
        });
        settle(&mut rt);
        let shown = cards(&rt);
        let at: Vec<_> = shown.iter().map(|(_, id)| *id).collect();
        assert_eq!(at, [Some(ids[0]), Some(ids[1]), Some(ids[2])], "{layout:?}");
        assert!(matches!(shown[0].0, DiffRow::FileSuggestion { .. }));
        let rows = rt.state.diff_rows();
        let row = |id: i64| {
            (0..rows.len())
                .find(|&at| rows.suggestion_of_row(rows.get(at).unwrap()) == Some(id))
                .unwrap()
        };
        assert_eq!(Some(row(ids[1])), rows.hunk_header_row(0).map(|at| at + 1));
        let old = rows.row_of_line(DiffSide::Old, 2).map(|at| at + 1);
        assert_eq!(Some(row(ids[2])), old);
        // The cursor steps over the cards.
        assert!(
            rows.line_at(
                rows.step_lines(row(ids[1]) - 1, 1),
                rt.state.focused.as_ref().unwrap()
            )
            .is_some()
        );
    }
    let waiting = &rt.state.assistant.proposals;
    assert_eq!(waiting.len(), 5);
    assert!(rt.find(&in_panel(ids[4])).is_some());
}

#[test]
fn a_new_suggestion_moves_neither_the_code_that_is_read_nor_the_keyboard() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    rt.update(|s, tx| {
        s.focus_pane(FocusPane::Diff, tx);
        s.active_diff_cursor = Some((DiffSide::New, 3, None));
    });
    settle(&mut rt);
    let line = "diff-row-u-new-2";
    let split = "diff-row-s-2-2";
    let key = if rt.find(line).is_some() { line } else { split };
    let before = rt.find(key).map(|_| rect_of_key(&rt, key));
    let id = suggest(&mut rt, &[draft("Rename?")])[0];
    assert_eq!(both(&rt, id), (true, true));
    assert_eq!(before, rt.find(key).map(|_| rect_of_key(&rt, key)));
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    assert_eq!(
        rt.state
            .active_diff_cursor
            .map(|(side, line, _)| (side, line)),
        Some((DiffSide::New, 3))
    );
    // An answer in the diff leaves the keyboard with the diff.
    click(&mut rt, &format!("diff-suggestion-dismiss-{id}"));
    settle(&mut rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    window_key(&mut rt, Key::Text("k".into()), plain());
    settle(&mut rt);
    assert_ne!(
        rt.state
            .active_diff_cursor
            .map(|(side, line, _)| (side, line)),
        Some((DiffSide::New, 3)),
        "the diff's keys work"
    );
}

#[test]
fn the_place_of_a_suggestion_leads_to_its_line() {
    let fx = create_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = window(&fx, home.path());
    let id = suggest(&mut rt, &[draft("Rename?")])[0];
    rt.update(|s, _| s.select_file("tests/pricing_test.rs"));
    settle(&mut rt);
    assert_eq!(both(&rt, id), (false, true));
    click(&mut rt, &format!("assistant-proposal-place-{id}"));
    settle(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some(FILE));
    assert_eq!(
        rt.state
            .active_diff_cursor
            .map(|(side, line, _)| (side, line)),
        Some((DiffSide::New, 2))
    );
    assert!(rt.find(&diff_card_key(id)).is_some());
}

/// In a part of a pull request the lines on the left are not the base's: the one of a
/// suggestion's number is another line.
#[test]
fn a_suggestion_on_a_line_that_is_not_shown_is_in_no_diff_and_becomes_no_comment() {
    const TESTS: &str = "tests/pricing_test.rs";
    let fx = create_fixture();
    let (mut rt, author) = super::changes::pull_request_window(&fx);
    for path in [FILE, TESTS] {
        super::changes::select(&mut rt, path);
        rt.update(|s, _| assert!(s.mark_shown_file(glintdiff_core::store::ReviewStatus::Reviewed)));
        settle(&mut rt);
    }
    author.push(FILE, "pub fn discount() -> i64 {\n    0\n}\n", false);
    window_key(&mut rt, Key::Text("r".into()), plain());
    settle(&mut rt);
    let deleted = NewComment {
        side: DiffSide::Old,
        ..draft("Why is it gone?")
    };
    let ids = suggest(&mut rt, &[draft("Zero?"), deleted]);

    super::changes::choose_part(&mut rt, "Since your last review");
    super::changes::select(&mut rt, FILE);
    rt.update(|s, _| s.show_inspector_tab(InspectorTab::Assistant));
    settle(&mut rt);
    assert_eq!(both(&rt, ids[0]), (true, true));
    assert_eq!(both(&rt, ids[1]), (false, true));
    type Answer = fn(&mut AppState, i64);
    let answers: [(&str, Answer); 2] = [
        ("add", AppState::accept_proposal),
        ("edit", AppState::open_suggestion_editor),
    ];
    for (what, answer) in answers {
        rt.update(|s, _| {
            s.status_message = None;
            answer(s, ids[1]);
        });
        settle(&mut rt);
        let said = rt.state.status_message.clone().unwrap_or_default();
        assert!(
            said.contains("Show all changes to comment"),
            "{what}: {said}"
        );
        assert!(!rt.state.composer_open, "{what}");
        assert!(rt.state.all_comments.is_empty(), "{what}");
        assert_eq!(both(&rt, ids[1]), (false, true), "{what}");
    }
    let cursor = rt.state.active_diff_cursor;
    click(&mut rt, &format!("assistant-proposal-place-{}", ids[1]));
    settle(&mut rt);
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.contains("not on a line of what is shown"), "{said}");
    assert_eq!(rt.state.active_diff_cursor, cursor);

    // In all changes the line is there.
    super::changes::choose_part(&mut rt, "All changes");
    super::changes::select(&mut rt, FILE);
    assert_eq!(both(&rt, ids[1]), (true, true));
    rt.update(|s, _| s.accept_proposal(ids[1]));
    settle(&mut rt);
    assert_eq!(rt.state.all_comments.len(), 1);
}
