//! A file that could not be read: the pane is that file's, and the one before it is found again
//! where it was left.

use super::*;
use crate::unread_file::{EDITOR_KEY, PATH_KEY, TRY_AGAIN_KEY};
use crate::worker::WorkerResp;
use glintdiff_core::worker::WorkerTask;

const WHY: &str = "Permission denied (os error 13)";

/// The file that was asked for could not be read, says the answer.
fn fail(rt: &mut Runtime<AppState>, task: WorkerTask) {
    rt.update(|s, _| {
        let seq = loop {
            assert!(s.outstanding_requests() > 0, "no file is on its way");
            match s.next_answer().expect("an answer") {
                WorkerResp::FileLoaded { seq, .. } | WorkerResp::SourceLoaded { seq, .. } => {
                    break seq;
                }
                other => s.apply_worker_resp(other),
            }
        };
        s.apply_worker_resp(WorkerResp::Error {
            seq,
            task,
            message: WHY.to_string(),
        });
    });
    frames(rt);
}

/// A window whose answers come only when a test takes them.
fn window(fx: &Fixture) -> Runtime<AppState> {
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    rt.update(|s, _| s.hold_answers());
    rt
}

#[test]
fn the_pane_is_of_the_file_that_could_not_be_read() {
    let fx = create_fixture();
    let mut rt = window(&fx);
    assert!(!rt.state.symbols.rows().is_empty());
    rt.update(|s, _| s.select_file(PRICING_TEST));
    frames(&mut rt);
    // While it loads the pane keeps what it shows.
    assert_eq!(rt.state.shown_path(), Some(PRICING));

    fail(&mut rt, WorkerTask::File);
    assert_eq!(text_of_key(&rt, PATH_KEY), PRICING_TEST);
    let drawn = drawn_text(&rt);
    assert!(
        drawn.contains(&format!("This file could not be read: {WHY}.")),
        "{drawn}"
    );
    assert_eq!(drawn.matches(WHY).count(), 1, "said once: {drawn}");
    assert!(!drawn.contains("saturating_sub"), "{drawn}");
    assert!(!drawn.contains("Mark Reviewed"), "{drawn}");
    // Nothing else is about the file that went either.
    assert_eq!(rt.state.shown_path(), None);
    assert!(rt.state.symbols.rows().is_empty());
    let reviewed = |s: &AppState| s.entries.iter().filter(|e| e.is_read()).count();
    let before = reviewed(&rt.state);
    window_key(&mut rt, Key::Text("v".into()), rune::Mods::default());
    assert_eq!(reviewed(&rt.state), before);
    assert!(rt.find(EDITOR_KEY).is_some());

    // Try again reads it.
    click_then_frame(&mut rt, TRY_AGAIN_KEY);
    rt.update(|s, _| s.settle());
    frames(&mut rt);
    assert_eq!(rt.state.shown_path(), Some(PRICING_TEST));
    assert!(rt.find(TRY_AGAIN_KEY).is_none());
}

#[test]
fn the_file_from_before_is_found_again_where_it_was_left() {
    let fx = create_long_diff_fixture();
    let mut rt = window(&fx);
    rt.update(|s, tx| {
        s.active_diff_cursor = Some((DiffSide::New, 60, None));
        tx.scroll_to_instant(crate::preview::DIFF_SCROLL_KEY, 0.0, 900.0);
    });
    settle(&mut rt);
    let place = rt.state.main_place().expect("a file is in the pane");
    assert!(place.top.is_some() && place.line == 60, "{place:?}");

    rt.update(|s, _| s.select_file(PRICING_TEST));
    fail(&mut rt, WorkerTask::File);
    // It fails once more: what was left is still the file from before.
    click_then_frame(&mut rt, TRY_AGAIN_KEY);
    fail(&mut rt, WorkerTask::File);
    assert_eq!(text_of_key(&rt, PATH_KEY), PRICING_TEST);

    rt.update(|s, _| s.select_file(PRICING));
    rt.update(|s, _| s.settle());
    settle(&mut rt);
    let back = rt.state.main_place().expect("a file is in the pane");
    let ((row, into), (row_before, into_before)) = (back.top.unwrap(), place.top.unwrap());
    assert_eq!((back.path, back.line, row), (place.path, 60, row_before));
    assert!(
        (into - into_before).abs() < 0.1,
        "{into} and not {into_before}"
    );
}

#[test]
fn a_side_that_comes_back_asks_for_the_file_once_more() {
    use crate::frame_ui::WindowTab;

    let fx = create_fixture();
    let mut rt = window(&fx);
    rt.update(|s, _| s.select_file(PRICING_TEST));
    fail(&mut rt, WorkerTask::File);
    rt.update(|s, _| s.show_tab(WindowTab::Code, None));
    rt.update(|s, _| s.settle());
    rt.update(|s, _| s.show_tab(WindowTab::Changes, None));
    rt.update(|s, _| s.settle());
    frames(&mut rt);
    assert_eq!(rt.state.shown_path(), Some(PRICING_TEST));
    assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING_TEST));
}

#[test]
fn a_file_on_all_files_that_could_not_be_read_says_so_too() {
    use crate::frame_ui::WindowTab;

    let fx = create_fixture();
    let mut rt = window(&fx);
    rt.update(|s, _| s.show_tab(WindowTab::Code, None));
    rt.update(|s, _| s.settle());
    rt.update(|s, _| s.open_repo_file(PRICING, true));
    rt.update(|s, _| s.settle());
    rt.update(|s, _| s.open_repo_file(PRICING_TEST, true));
    fail(&mut rt, WorkerTask::Source);
    assert_eq!(text_of_key(&rt, PATH_KEY), PRICING_TEST);
    click_then_frame(&mut rt, TRY_AGAIN_KEY);
    rt.update(|s, _| s.settle());
    frames(&mut rt);
    assert_eq!(rt.state.shown_path(), Some(PRICING_TEST));
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
}

#[test]
fn the_file_that_is_read_already_stays_when_it_cannot_be_read_again() {
    let fx = create_fixture();
    let mut rt = window(&fx);
    rt.update(|s, _| s.select_file(PRICING));
    fail(&mut rt, WorkerTask::File);
    assert_eq!(rt.state.shown_path(), Some(PRICING));
    assert!(rt.state.status_is_failure());
}

#[test]
fn loading_the_files_again_asks_for_it_once_more() {
    let fx = create_fixture();
    let mut rt = window(&fx);
    rt.update(|s, _| s.select_file(PRICING_TEST));
    fail(&mut rt, WorkerTask::File);
    window_key(&mut rt, Key::Text("r".into()), plain());
    rt.update(|s, _| s.settle());
    frames(&mut rt);
    assert_eq!(rt.state.shown_path(), Some(PRICING_TEST));
}

#[test]
fn a_file_of_a_commit_that_could_not_be_read_says_so_below_the_commit() {
    let fx = commits::history_fixture(2, 2);
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    commits::to_commits(&mut rt);
    let path = rt.state.shown_path().expect("a commit's file").to_string();
    rt.update(|s, _| s.hold_answers());
    rt.update(|s, _| s.clear_pane());
    let named = path.clone();
    rt.update(move |s, _| s.show_commit_file(&named));
    fail(&mut rt, WorkerTask::File);
    assert_eq!(text_of_key(&rt, PATH_KEY), path);
    assert!(rt.find(crate::commits_ui::BACK_TO_REVIEW_KEY).is_some());
    // The editor has the file as it is now, which is another one.
    assert!(rt.find(EDITOR_KEY).is_none());
    click_then_frame(&mut rt, TRY_AGAIN_KEY);
    rt.update(|s, _| s.settle());
    frames(&mut rt);
    assert_eq!(rt.state.shown_path(), Some(path.as_str()));
}

/// An editor that is not there: the status says which file it was to open at which line.
fn with_an_editor(rt: &mut Runtime<AppState>) {
    rt.update(|s, _| s.app_config.editor.command = Some("no-editor-{line}-{path}".into()));
}

#[test]
fn e_does_what_the_editor_button_does() {
    let fx = create_fixture();
    let mut rt = window(&fx);
    with_an_editor(&mut rt);
    rt.update(|s, _| s.select_file(PRICING_TEST));
    fail(&mut rt, WorkerTask::File);
    click_then_frame(&mut rt, EDITOR_KEY);
    let by_button = rt.state.status_message.take().expect("the editor is asked");
    assert!(by_button.contains("no-editor-1-"), "{by_button}");
    assert!(by_button.contains(PRICING_TEST), "{by_button}");
    text_key(&mut rt, "e");
    assert_eq!(rt.state.status_message, Some(by_button));
}

#[test]
fn a_file_that_is_not_on_disk_has_no_editor() {
    let fx = create_fixture();
    let mut rt = window(&fx);
    with_an_editor(&mut rt);
    rt.update(|s, _| s.select_file(PRICING_TEST));
    std::fs::remove_file(fx.config.repo_path.join(PRICING_TEST)).unwrap();
    fail(&mut rt, WorkerTask::File);
    assert!(rt.find(TRY_AGAIN_KEY).is_some());
    assert!(rt.find(EDITOR_KEY).is_none());
    text_key(&mut rt, "e");
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert_eq!(said, format!("There is no file {PRICING_TEST} on disk."));
}

/// File `at` of the two of a commit, which could not be read.
fn unread_file_of_a_commit(at: usize) -> (Fixture, Runtime<AppState>, [String; 2]) {
    let fx = create_fixture();
    let head = files_at_commit::rev(&fx, "HEAD");
    let mut rt = polled_window(state_of(&fx));
    settle(&mut rt);
    rt.update(move |s, _| s.show_commit(head, None));
    settle(&mut rt);
    let commit = rt.state.history.inspector.as_ref().expect("a commit");
    let mut files = commit.detail.files.iter().map(|file| file.path.clone());
    let files = [files.next().unwrap(), files.next().expect("two files")];
    assert_eq!(rt.state.commit_file_shown(), Some(files[0].as_str()));
    let named = files[at].clone();
    rt.update(move |s, _| {
        s.hold_answers();
        s.clear_pane();
        s.show_commit_file(&named);
    });
    fail(&mut rt, WorkerTask::File);
    assert_eq!(text_of_key(&rt, PATH_KEY), files[at]);
    (fx, rt, files)
}

fn state_of(fx: &Fixture) -> AppState {
    AppState::from_config(fx.config.clone(), false)
}

#[test]
fn the_next_file_of_a_commit_is_after_the_one_that_could_not_be_read() {
    let (_fx, mut rt, files) = unread_file_of_a_commit(0);
    // Its row is the one that shows.
    assert_eq!(rt.state.commit_file_shown(), Some(files[0].as_str()));
    text_key(&mut rt, "]");
    rt.update(|s, _| s.settle());
    frames(&mut rt);
    assert_eq!(rt.state.shown_path(), Some(files[1].as_str()));
    assert_eq!(rt.state.commit_file_shown(), Some(files[1].as_str()));
}

#[test]
fn the_other_side_shows_the_file_of_a_commit_that_could_not_be_read() {
    let (_fx, mut rt, files) = unread_file_of_a_commit(1);
    text_key(&mut rt, "\\");
    rt.update(|s, _| s.settle());
    frames(&mut rt);
    assert_eq!(rt.state.tab(), crate::frame_ui::WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some(files[1].as_str()));
}

#[test]
fn e_says_why_the_editor_does_not_open_what_could_not_be_read() {
    // The file of a commit can be on disk as well, in another version.
    let (_fx, mut rt, _files) = unread_file_of_a_commit(0);
    with_an_editor(&mut rt);
    text_key(&mut rt, "e");
    let said = rt.state.status_message.clone();
    assert_eq!(
        said.as_deref(),
        Some(glintdiff_core::refs::VERSION_EDITOR_REFUSAL)
    );

    // A submodule, one that took the place of a file, and one that was removed.
    for path in ["vendor/dep", "tool", "vendor/gone"] {
        let fx = create_submodule_fixture();
        let mut rt = window(&fx);
        with_an_editor(&mut rt);
        rt.update(move |s, _| s.select_file(path));
        fail(&mut rt, WorkerTask::File);
        assert!(rt.find(EDITOR_KEY).is_none(), "{path}");
        text_key(&mut rt, "e");
        let said = rt.state.status_message.clone().unwrap_or_default();
        assert_eq!(said, crate::submodule_ui::NO_EDITOR_FOR_SUBMODULE, "{path}");
    }
}
