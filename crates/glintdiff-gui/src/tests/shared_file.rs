//! The file on screen, which Changes and Code share: an older version in Code beside the part of
//! the review that is chosen on Changes, and what may be written for which version.

use glintdiff_core::refs::VERSION_WRITE_REFUSAL;
use glintdiff_core::store::ReviewStatus;

use super::changes::{Author, choose_part, finish_window, git_in, pull_request_window};
use super::code::*;
use super::*;
use crate::frame_ui::{PRIMARY_ACTION_KEY, WindowTab};
use crate::preview::DIFF_SCROLL_KEY;

const RENAMED: &str = "Rename the scanner to the parser";
const NEWEST: &str = "Change one constant";

/// The history above the file, `steps` versions back.
fn versions_back(rt: &mut Runtime<AppState>, steps: usize) {
    text_key(rt, "H");
    settle(rt);
    for _ in 0..steps {
        text_key(rt, "<");
        settle(rt);
    }
    assert!(rt.state.reads_old_version());
}

fn said(rt: &Runtime<AppState>) -> String {
    rt.state.status_message.clone().unwrap_or_default()
}

/// The newest commit of the row above the file, and the newest one among the facts about it.
fn newest_known(rt: &Runtime<AppState>) -> (String, String) {
    let time = rt.state.code.time.as_ref().expect("the history is open");
    let facts = rt.state.file_dossier.dossier.as_ref().expect("the facts");
    (
        time.history.entries[0].subject.clone(),
        facts.commits[0].subject.clone(),
    )
}

/// Nothing is stored for the review: no mark, no comment, no form over it.
fn nothing_was_written(rt: &Runtime<AppState>, when: &str) {
    let ws = rt.state.workspace.as_ref().unwrap();
    let (entries, _) = ws.load_change_list().unwrap();
    for entry in &entries {
        let path = &entry.stat.path;
        assert!(!entry.is_read(), "{when}: {path}");
        let hunks = ws.store.list_hunk_reviews(ws.session.id, path).unwrap();
        assert!(hunks.is_empty(), "{when}: {path}");
    }
    let comments = ws.store.list_comments(ws.session.id, None).unwrap();
    assert!(comments.is_empty(), "{when}");
    assert!(!rt.state.composer_open, "{when}");
    assert!(rt.state.side_form().is_none(), "{when}");
}

#[test]
fn nothing_of_the_review_is_written_from_an_older_version() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    versions_back(&mut rt, 2);
    for key in ["v", "x", "X", "c"] {
        rt.update(|s, _| s.status_message = None);
        text_key(&mut rt, key);
        settle(&mut rt);
        assert_eq!(said(&rt), VERSION_WRITE_REFUSAL, "{key}");
        nothing_was_written(&rt, key);
    }

    // On the way back to Changes the older version is still in the pane: a mark then is
    // refused, and the one after it is of the version that shows.
    rt.update(|s, _| s.hold_answers());
    text_key(&mut rt, "2");
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    for key in ["v", "x", "c"] {
        text_key(&mut rt, key);
        nothing_was_written(&rt, &format!("{key} before the diff is there"));
    }
    deliver(&mut rt);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Diff);
    is_on(&rt, 250, "back in the diff");
    rt.update(|s, _| assert!(s.mark_shown_file(ReviewStatus::Reviewed)));
    settle(&mut rt);
    let ws = rt.state.workspace.as_ref().unwrap();
    let (entries, _) = ws.load_change_list().unwrap();
    let parser = entries.iter().find(|e| e.stat.path == PARSER).unwrap();
    assert!(parser.is_read(), "the version of now is");
}

#[test]
fn finish_review_is_not_opened_over_an_older_version() {
    let fx = create_fixture();
    let mut rt = finish_window(&fx, None);
    rt.update(|s, _| s.open_repo_file(PRICING, true));
    text_key(&mut rt, "3");
    settle(&mut rt);
    versions_back(&mut rt, 1);
    text_key(&mut rt, "P");
    assert_eq!(said(&rt), VERSION_WRITE_REFUSAL);
    rt.update(|s, _| s.status_message = None);
    click(&mut rt, PRIMARY_ACTION_KEY);
    settle(&mut rt);
    assert_eq!(said(&rt), VERSION_WRITE_REFUSAL);
    assert!(rt.state.side_form().is_none());
    // One press back, and it opens.
    text_key(&mut rt, "2");
    settle(&mut rt);
    text_key(&mut rt, "P");
    settle(&mut rt);
    assert!(rt.state.side_form().is_some(), "{}", said(&rt));
}

/// The part of the review is Changes' to choose. Code stays at the version it was left at.
#[test]
fn a_part_chosen_on_changes_leaves_the_older_version_in_code() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    versions_back(&mut rt, 3);
    shows(&rt, 2);
    let line = line_text(&rt.state);
    let mut on_changes: Option<String> = None;
    for part in ["Committed", "All changes"] {
        text_key(&mut rt, "2");
        settle(&mut rt);
        if let Some(left) = &on_changes {
            assert_eq!(&line_text(&rt.state), left, "{part}");
        }
        choose_part(&mut rt, part);
        assert_eq!(rt.state.main_view_mode, MainViewMode::Diff, "{part}");
        assert!(rt.find(DIFF_SCROLL_KEY).is_some(), "{part}");
        on_changes = Some(line_text(&rt.state));
        text_key(&mut rt, "3");
        settle(&mut rt);
        shows(&rt, 2);
        assert_eq!(line_text(&rt.state), line, "{part}");
    }
    text_key(&mut rt, "H");
    settle(&mut rt);
    assert!(!rt.state.reads_old_version());
    is_on(&rt, 250, "now");
}

/// While one commit of the review is shown, Code has the files of that commit: the history and
/// the facts end there, and the words name it.
fn code_is_of_the_commit(rt: &mut Runtime<AppState>, subject: &str) {
    let ws = rt.state.workspace.as_ref().unwrap();
    let head = ws.context.head_oid.clone().unwrap();
    let commit = rt.state.commit_of_code().expect("one commit");
    assert_ne!(commit.rev, head);
    let known = newest_known(rt);
    assert_eq!(known, (subject.to_string(), subject.to_string()));
    let drawn = drawn_text(rt);
    let words = format!("The file as {} has it", commit.label);
    assert!(drawn.contains(&words), "{words}: {drawn}");
    assert!(!drawn.contains("as it is now"), "{drawn}");
}

#[test]
fn code_reads_the_history_and_the_facts_of_the_one_commit_that_is_shown() {
    let fx = versions_fixture();
    let mut rt = changes_on(&fx, 250);
    choose_part(&mut rt, RENAMED);
    text_key(&mut rt, "3");
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file(PARSER, true));
    rt.update(|s, _| s.show_inspector_tab(InspectorTab::FileInfo));
    text_key(&mut rt, "H");
    settle(&mut rt);
    code_is_of_the_commit(&mut rt, RENAMED);

    // Another part, and the row that is open is of the review's newest commit again.
    text_key(&mut rt, "2");
    settle(&mut rt);
    choose_part(&mut rt, "All changes");
    text_key(&mut rt, "3");
    settle(&mut rt);
    let known = newest_known(&rt);
    assert_eq!(known, (NEWEST.to_string(), NEWEST.to_string()));
    assert!(drawn_text(&rt).contains("The file as it is now"));
}

#[test]
fn one_commit_of_a_pull_request_shows_its_own_files_and_history_in_code() {
    let fx = create_fixture();
    let (mut rt, author) = pull_request_window(&fx);
    let Author { tree, .. } = &author;
    let text = std::fs::read_to_string(tree.join(PRICING)).unwrap();
    author.push(PRICING, &format!("{text}// Pushed later.\n"), false);
    let pushed = git_in(tree, &["log", "-1", "--format=%s"]);
    text_key(&mut rt, "r");
    settle(&mut rt);
    let first = "feat: clamp discount percentage";
    choose_part(&mut rt, first);
    text_key(&mut rt, "3");
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file(PRICING, true));
    rt.update(|s, _| s.show_inspector_tab(InspectorTab::FileInfo));
    text_key(&mut rt, "H");
    settle(&mut rt);
    let shown = &rt.state.source_view.as_ref().unwrap().blob.text;
    assert!(!shown.contains("Pushed later."));
    code_is_of_the_commit(&mut rt, first);

    text_key(&mut rt, "2");
    settle(&mut rt);
    choose_part(&mut rt, "All changes");
    text_key(&mut rt, "3");
    settle(&mut rt);
    let shown = &rt.state.source_view.as_ref().unwrap().blob.text;
    assert!(shown.contains("Pushed later."));
    assert_eq!(newest_known(&rt), (pushed.clone(), pushed));
}
