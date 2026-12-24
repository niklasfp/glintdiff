//! What counts as reviewed when a part of a pull request is shown, and to which review the
//! words and the comments of Finish review belong.

use glintdiff_core::providers::ReviewVerdict;
use glintdiff_core::store::{DerivedStatus, ReviewStatus};
use glintdiff_core::worker::WorkerResp;

use super::changes::{
    Author, Host, add_comment, bar_of, choose_part, finish_window, form_bodies, git_in, press_send,
    pull_request_window, scope_note_text, select, window_of,
};
use super::*;
use crate::PUBLISH_INPUT_KEY;
use crate::changes_ui::{GO_ON_KEY, GoOn};
use crate::finish_ui::SEND_KEY;
use crate::review_bar::BarState;

const SINCE: &str = "Since your last review";

fn mark(rt: &mut Runtime<AppState>, path: &str) {
    select(rt, path);
    rt.update(|s, _| {
        assert!(s.mark_shown_file(ReviewStatus::Reviewed));
        s.reload_shown_file();
    });
    settle(rt);
}

fn reload(rt: &mut Runtime<AppState>) {
    text_key(rt, "r");
    settle(rt);
}

fn said(rt: &Runtime<AppState>) -> String {
    rt.state.status_message.clone().unwrap_or_default()
}

// ----- What counts as reviewed ------------------------------------------------------------

/// One of two files is reviewed and then changes. In what changed since, that one is all there
/// is; nothing says that the review is done.
#[test]
fn a_part_with_nothing_left_names_the_files_outside_of_it() {
    let fx = create_fixture();
    let (mut rt, author) = pull_request_window(&fx);
    mark(&mut rt, PRICING_TEST);
    author.push(PRICING_TEST, "#[test]\nfn more() {}\n", false);
    reload(&mut rt);
    choose_part(&mut rt, SINCE);
    assert_eq!(entry_paths(&rt.state), [PRICING_TEST]);
    let left = format!("Not reviewed outside of this: {PRICING}.");
    let note = scope_note_text(&rt).unwrap();
    assert!(note.ends_with(&left), "{note}");

    mark(&mut rt, PRICING_TEST);
    assert_eq!(rt.state.go_on(), GoOn::Elsewhere(left.clone()));
    assert_eq!(text_of_key(&rt, "toolbar-progress-text"), "1/2 reviewed");
    assert!(!drawn_text(&rt).contains("Every file is reviewed"));

    // Finish review warns by the whole pull request, and names it.
    text_key(&mut rt, "P");
    let (_, approve, _) = accessible(&rt, "verdict-approve");
    assert_eq!(approve, "Approve. 1 file is not reviewed.");
    let form = drawn_text(&rt);
    assert!(form.contains("1 of 2 files not reviewed"), "{form}");
    assert!(form.contains(&left), "{form}");
    press(&mut rt, Key::Escape, plain());

    // The button of the last row shows them.
    click_shown(&mut rt, GO_ON_KEY);
    assert_eq!(entry_paths(&rt.state).len(), 2);
    assert_eq!(status_of(&rt.state, PRICING), DerivedStatus::Unreviewed);
    assert_eq!(status_of(&rt.state, PRICING_TEST), DerivedStatus::Reviewed);
    mark(&mut rt, PRICING);
    assert_eq!(rt.state.go_on(), GoOn::Done);
}

/// A file that was never reviewed changes: marking the change alone does not make it reviewed,
/// and the window says so and shows it half done.
#[test]
fn a_mark_on_a_part_of_a_file_covers_that_part() {
    let fx = create_fixture();
    let (mut rt, author) = pull_request_window(&fx);
    mark(&mut rt, PRICING_TEST);
    author.push(PRICING, "pub fn discount() -> i64 {\n    0\n}\n", false);
    reload(&mut rt);
    choose_part(&mut rt, SINCE);
    assert_eq!(entry_paths(&rt.state), [PRICING]);

    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    text_key(&mut rt, "v");
    settle(&mut rt);
    assert!(said(&rt).starts_with("Marked what is shown. pricing.rs is not reviewed as a whole"));
    let entry = &rt.state.entries[0];
    assert_eq!(entry.badge(), "◐");
    assert_ne!(entry.status, DerivedStatus::Reviewed);
    assert!(drawn_text(&rt).contains("◐ Reviewed here"));
    let bar = bar_of(&rt.state);
    assert_eq!(bar.files[0].state, BarState::NotReviewed);
    assert_eq!(bar.files[0].reviewed, 0.5);
    assert_eq!(text_of_key(&rt, "toolbar-progress-text"), "1/2 reviewed");
    assert_eq!(
        rt.state.go_on(),
        GoOn::Elsewhere(format!("Not reviewed outside of this: {PRICING}."))
    );

    // The same key takes it back.
    text_key(&mut rt, "v");
    settle(&mut rt);
    assert_eq!(rt.state.entries[0].badge(), " ");

    // Hunk by hunk it is the same.
    click_shown(&mut rt, "hunk-toggle-0");
    assert_eq!(rt.state.entries[0].badge(), "◐");
    choose_part(&mut rt, "All changes");
    assert_ne!(status_of(&rt.state, PRICING), DerivedStatus::Reviewed);
}

/// The author takes a file out again: what is shown of it is no change of the pull request,
/// so no line of it takes a comment, and one written before goes into the summary.
#[test]
fn a_comment_the_pull_request_has_no_file_for_goes_into_the_summary() {
    let fx = create_fixture();
    let (mut rt, author): (_, Author) = pull_request_window(&fx);
    mark(&mut rt, PRICING_TEST);
    mark(&mut rt, PRICING);
    add_comment(&rt.state, PRICING_TEST, Some(2), "comment", "Why here?");
    std::fs::remove_file(author.tree.join(PRICING_TEST)).unwrap();
    author.push(PRICING, "pub fn discount() -> i64 {\n    0\n}\n", false);
    reload(&mut rt);
    choose_part(&mut rt, SINCE);
    select(&mut rt, PRICING_TEST);
    rt.update(|s, _| s.open_composer_on(Some((DiffSide::Old, 2)), None));
    assert!(!rt.state.composer_open);
    assert!(
        said(&rt).contains("no line of it takes a comment"),
        "{}",
        said(&rt)
    );

    text_key(&mut rt, "P");
    assert_eq!(form_bodies(&rt.state), ["Why here?"]);
    let told = drawn_text(&rt);
    let place = format!("does not change the file of {PRICING_TEST}:2");
    assert!(told.contains(&place), "{told}");
    let request = rt.state.review_to_send();
    assert!(request.comments.is_empty());
    let note = format!("`{PRICING_TEST}:2`: Why here?");
    assert!(request.summary_body.contains(&note), "{request:?}");
}

/// Line 2 of the newest version is another line in an older commit: a jump to a comment there
/// says so and leaves the reader where they are.
#[test]
fn a_comment_whose_line_is_not_shown_is_not_jumped_to() {
    let fx = create_fixture();
    let (mut rt, author) = pull_request_window(&fx);
    author.push(PRICING, "// new\n// lines\npub fn discount() {}\n", false);
    reload(&mut rt);
    let id = add_comment(&rt.state, PRICING, Some(2), "comment", "Which lines?");
    choose_part(&mut rt, "feat: clamp discount percentage");
    select(&mut rt, PRICING);
    let before = rt.state.active_diff_cursor;
    rt.update(|s, tx| s.jump_to_comment(id, Some(tx)));
    settle(&mut rt);
    assert_eq!(rt.state.active_diff_cursor, before);
    let told = said(&rt);
    let place = format!("The comment on {PRICING}:2 is not on a line of what is shown.");
    assert!(told.starts_with(&place), "{told}");

    choose_part(&mut rt, "All changes");
    rt.update(|s, tx| s.jump_to_comment(id, Some(tx)));
    settle(&mut rt);
    assert_eq!(rt.state.cursor_line(), Some((DiffSide::New, 2)));
}

// ----- To which review the words belong ---------------------------------------------------

/// Sends "First." with a verdict that was picked; no answer is taken yet. The repository has
/// no remote, so nothing leaves the machine and the answer is a failure.
fn window_with_a_review_on_its_way(fx: &Fixture) -> (Runtime<AppState>, DiffTarget) {
    let other = fetch_pull_request_locally(fx).target();
    git_in(&fx.config.repo_path, &["checkout", "--", "."]);
    git_in(&fx.config.repo_path, &["checkout", "feat/safe-discount"]);
    let mut rt = window_of(fx);
    let ws = rt.state.workspace.as_ref().unwrap();
    ws.store
        .upsert_pr_cache(ws.session.id, &sample_pull_request())
        .unwrap();
    reload(&mut rt);
    rt.update(|s, _| s.hold_answers());
    text_key(&mut rt, "P");
    press(&mut rt, Key::Text("First.".into()), plain());
    click(&mut rt, "verdict-approve");
    settle(&mut rt);
    click(&mut rt, SEND_KEY);
    settle(&mut rt);
    assert!(rt.state.is_publishing());
    (rt, other)
}

fn answer(rt: &mut Runtime<AppState>) {
    rt.update(|s, _| assert!(s.release_answer()));
    settle(rt);
}

fn all_answers(rt: &mut Runtime<AppState>) {
    while rt.state.outstanding_requests() > 0 {
        answer(rt);
    }
}

#[test]
fn a_review_that_was_not_sent_gives_its_words_back_to_its_own_review() {
    let fx = create_fixture();
    let (mut rt, other) = window_with_a_review_on_its_way(&fx);
    let drafts = rt.state.unsaved_drafts();
    assert_eq!(
        drafts,
        ["The summary of the review that is still being sent"]
    );

    // Another review of the repository: asked first, and the send goes on.
    let to = other.clone();
    rt.update(move |s, _| s.request_target_switch(to));
    settle(&mut rt);
    assert!(rt.state.switch_awaits_answer());
    rt.update(|s, _| s.confirm_switch());
    all_answers(&mut rt);
    assert_eq!(rt.state.config.target, other);
    let told = said(&rt);
    assert!(told.contains("Publish failed"), "{told}");
    assert!(told.contains("kept with its pull request"), "{told}");

    // The form of this one is empty.
    text_key(&mut rt, "P");
    assert!(rt.state.publish_open);
    assert_eq!(rt.state.publish_summary.text, "");
    assert_ne!(rt.state.publish_verdict(), ReviewVerdict::Approve);
    press(&mut rt, Key::Escape, plain());
    // Going back loses nothing, so nothing is asked; quitting would.
    assert_eq!(
        rt.state.unsaved_drafts(),
        ["The summary of a review that was not sent"]
    );
    rt.update(|s, _| s.request_target_switch(DiffTarget::BranchAndWorkingTree));
    settle(&mut rt);
    assert!(!rt.state.switch_awaits_answer());
    all_answers(&mut rt);
    text_key(&mut rt, "P");
    assert_eq!(rt.state.publish_summary.text, "First.");
    assert_eq!(rt.state.publish_verdict(), ReviewVerdict::Approve);
    assert_eq!(
        rt.state.unsaved_drafts(),
        ["The review summary you are writing"]
    );
}

#[test]
fn a_review_that_was_not_sent_is_in_its_form_as_it_was() {
    let fx = create_fixture();
    let (mut rt, _) = window_with_a_review_on_its_way(&fx);
    all_answers(&mut rt);
    assert!(
        said(&rt).ends_with("Your summary is kept (P)."),
        "{}",
        said(&rt)
    );
    assert!(!rt.state.unsaved_drafts().is_empty());
    text_key(&mut rt, "P");
    assert!(field_has_focus(&rt, PUBLISH_INPUT_KEY));
    assert_eq!(rt.state.publish_summary.text, "First.");
    assert_eq!(rt.state.publish_verdict(), ReviewVerdict::Approve);
}

/// Home was opened while the review is on its way: the answer changes nothing of it, and the
/// words are in the form of their review afterwards.
#[test]
fn home_stays_when_a_review_is_not_sent_and_its_words_are_kept_under_it() {
    for refused in [false, true] {
        let fx = create_fixture();
        let (mut rt, _) = window_with_a_review_on_its_way(&fx);
        press(&mut rt, Key::Escape, plain());
        text_key(&mut rt, "Q");
        settle(&mut rt);
        assert!(rt.state.shows_home());
        if refused {
            // The answer of a worker that found other comments than the ones confirmed.
            rt.update(|s, _| s.review_refused("The comments changed."));
            settle(&mut rt);
        } else {
            all_answers(&mut rt);
        }
        assert!(rt.state.shows_home(), "refused: {refused}");
        assert!(!rt.state.publish_open, "nothing opens under Home");
        assert!(
            said(&rt).contains("Your summary is kept (P)."),
            "{}",
            said(&rt)
        );

        all_answers(&mut rt);

        // `P` is a key of the review: it does nothing on Home.
        text_key(&mut rt, "P");
        assert!(rt.state.shows_home());
        text_key(&mut rt, "Q");
        settle(&mut rt);
        text_key(&mut rt, "P");
        settle(&mut rt);
        assert_eq!(rt.state.publish_summary.text, "First.");
        assert_eq!(rt.state.publish_verdict(), ReviewVerdict::Approve);
        assert!(field_has_focus(&rt, PUBLISH_INPUT_KEY));
    }
}

/// Reads the stored pull request again as a sync that was on its way does, at `url`.
fn synced(rt: &mut Runtime<AppState>, url: &str) {
    let url = url.to_string();
    rt.update(move |s, _| {
        let mut context = s.external.clone();
        context.pull_request.as_mut().unwrap().url = url;
        let report = glintdiff_core::providers::SyncReport {
            context,
            ..Default::default()
        };
        s.apply_worker_resp(WorkerResp::ExternalSynced {
            report: Box::new(report),
        });
    });
    settle(rt);
}

/// The remote leads to another repository by now, and a sync read the pull request that has
/// the same number there: the form says so, and its button sends nothing before that was read.
#[test]
fn the_form_sends_nothing_when_its_number_is_of_another_repository_by_now() {
    let fx = create_fixture();
    let host = Host::start();
    let mut rt = finish_window(&fx, Some(&host));
    let pr = rt.state.external.pull_request.clone().unwrap();
    let other = format!("https://github.com/someone/else/pull/{}", pr.number);
    text_key(&mut rt, "P");
    press(&mut rt, Key::Text("Fir".into()), plain());
    synced(&mut rt, &pr.url);
    assert!(rt.find("finish-another").is_none(), "the same one again");

    let drawn = rt.state.review_to_send();
    synced(&mut rt, &other);
    // The form stays with the keyboard: somebody may be typing.
    assert!(field_has_focus(&rt, PUBLISH_INPUT_KEY));
    press(&mut rt, Key::Text("st.".into()), plain());
    assert_eq!(rt.state.publish_summary.text, "First.");
    let told = text_of_key(&rt, "finish-another");
    assert!(told.contains("#55 of github.com/someone/else"), "{told}");
    // Neither a button that was drawn before, nor the first press of the one drawn since.
    rt.update(move |s, _| s.send_review(&drawn));
    settle(&mut rt);
    assert!(said(&rt).starts_with("Nothing was sent"), "{}", said(&rt));
    press_send(&mut rt);
    assert!(said(&rt).starts_with("Nothing was sent"), "{}", said(&rt));
    assert!(!rt.state.is_publishing() && host.reviews().is_empty());
    assert!(rt.state.publish_open);
    assert_eq!(rt.state.publish_summary.text, "First.");
    assert!(rt.find("finish-another").is_none(), "it was read");
    // What is confirmed now is that one, which is not the one that is stored here.
    press_send(&mut rt);
    assert!(
        said(&rt).contains("of github.com/acme/repo now"),
        "{}",
        said(&rt)
    );
    assert!(host.reviews().is_empty());
}

/// Another program stored the pull request of another repository: the worker refuses, and the
/// form that is back is for that one, so that the next press is not refused for the same.
#[test]
fn a_form_that_is_back_after_a_refusal_is_for_the_stored_pull_request() {
    let fx = create_fixture();
    let host = Host::start();
    let mut rt = finish_window(&fx, Some(&host));
    text_key(&mut rt, "P");
    press(&mut rt, Key::Text("First.".into()), plain());
    let mut other = rt.state.external.pull_request.clone().unwrap();
    other.url = format!("https://github.com/someone/else/pull/{}", other.number);
    let ws = rt.state.workspace.as_ref().unwrap();
    ws.store.upsert_pr_cache(ws.session.id, &other).unwrap();
    press_send(&mut rt);
    assert!(host.reviews().is_empty());
    assert!(
        said(&rt).contains("github.com/someone/else"),
        "{}",
        said(&rt)
    );
    assert!(rt.state.publish_open);
    assert_eq!(rt.state.publish_summary.text, "First.");
    let shown = rt.state.external.pull_request.as_ref().unwrap();
    assert_eq!(shown.url, other.url);
}

#[test]
fn quitting_asks_about_a_review_that_is_on_its_way() {
    let fx = create_fixture();
    let (mut rt, _) = window_with_a_review_on_its_way(&fx);
    let quit = |rt: &mut Runtime<AppState>| {
        let mut answer = None;
        rt.update(|s, tx| {
            answer = Some(s.handle_quit_request(rune::QuitReason::User, tx));
        });
        answer.unwrap()
    };
    assert!(matches!(quit(&mut rt), rune::QuitResponse::Defer));
    assert!(rt.state.quit_awaits_answer());
    rt.update(|s, tx| s.confirm_quit(tx));
    assert!(rt.state.unsaved_drafts().is_empty());
}

// ----- What was drawn is what is sent -----------------------------------------------------

/// The list is replaced after the frame and before the press: the button is of the list that
/// was on screen.
#[test]
fn the_button_sends_only_the_list_it_was_drawn_with() {
    let fx = create_fixture();
    let host = Host::start();
    let mut rt = finish_window(&fx, Some(&host));
    text_key(&mut rt, "P");
    let at = rt.find(SEND_KEY).unwrap();
    let id = add_comment(&rt.state, PRICING, Some(4), "comment", "Not seen yet.");
    // An answer of the worker, applied before the next frame is built.
    rt.state.refresh_entries();
    rt.state.settle();
    assert!(rt.state.all_comments.iter().any(|c| c.id == id));
    rt.pointer_down(at.0, at.1);
    rt.pointer_up(at.0, at.1);
    settle(&mut rt);
    rt.state.settle();
    assert!(host.reviews().is_empty(), "sent what was never on screen");
    let told = said(&rt);
    assert!(
        told.starts_with("Nothing was sent: the comments have changed"),
        "{told}"
    );
    settle(&mut rt);
    press_send(&mut rt);
    assert_eq!(host.reviews().len(), 1);
}

/// Settings covers the form as Home does: it is there with its words when Settings closes.
#[test]
fn settings_over_the_form_leave_it_as_it_was() {
    let fx = create_fixture();
    let mut rt = finish_window(&fx, None);
    text_key(&mut rt, "P");
    rt.update(|s, _| s.publish_summary = rune::TextEdit::new("Looks good."));
    rt.update(|s, _| s.open_settings());
    settle(&mut rt);
    assert!(rt.state.covers_review());
    rt.update(|s, _| s.close_settings());
    settle(&mut rt);
    assert!(rt.state.publish_open);
    assert_eq!(rt.state.publish_summary.text, "Looks good.");
}
