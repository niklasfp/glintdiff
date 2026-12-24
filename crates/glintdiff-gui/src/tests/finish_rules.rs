//! What counts as reviewed when a part of a pull request is shown, and to which review the
//! words and the comments of Finish review belong.

use glintdiff_core::providers::ReviewVerdict;
use glintdiff_core::refs::BrowseRef;
use glintdiff_core::store::{DerivedStatus, ReviewStatus};
use glintdiff_core::worker::WorkerResp;

use super::changes::{
    Author, Host, add_comment, bar_of, choose_part, finish_window, form_bodies, git_in, press_send,
    pull_request_window, scope_note_text, select, window_of,
};
use super::*;
use crate::PUBLISH_INPUT_KEY;
use crate::changes_ui::{GO_ON_KEY, GoOn};
use crate::finish_ui::{SEND_KEY, USE_FOR_KEY};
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

/// The pull request the host has for a branch of the same name is somebody else's: there is no
/// form for it, `P` hands the comments off, and asking for the form says why there is none.
#[test]
fn a_compared_remote_branch_has_no_form_to_send() {
    let fx = create_fixture();
    let repo = &fx.config.repo_path;
    let from = "feat/safe-discount";
    git_in(repo, &["update-ref", "refs/remotes/alice/fix", from]);
    let mut rt = window_of(&fx);
    let target = {
        let ws = rt.state.workspace.as_ref().unwrap();
        let refs = glintdiff_core::refs::list_refs(&ws.git, 0).unwrap();
        let entry = refs.find("refs/remotes/alice/fix").unwrap();
        let target = entry.compare_target("main").unwrap();
        let session = ws.store.ensure_session(&entry_name(&target), None, None);
        let stored = ws
            .store
            .upsert_pr_cache(session.unwrap().id, &sample_pull_request());
        stored.unwrap();
        target
    };
    rt.update(|s, _| s.request_target_switch(target));
    settle(&mut rt);
    assert_eq!(
        rt.state.workspace.as_ref().unwrap().context.branch(),
        "alice/fix"
    );
    assert!(rt.state.external.pull_request.is_none());
    text_key(&mut rt, "P");
    settle(&mut rt);
    assert!(!rt.state.publish_open && rt.state.changes.hand_off);
    rt.update(|s, _| s.open_publish_modal());
    settle(&mut rt);
    assert!(!rt.state.publish_open);
    let said = said(&rt);
    assert!(said.contains("the remote branch `alice/fix`"), "{said}");
}

/// The name of the review a comparison is.
fn entry_name(target: &DiffTarget) -> String {
    match target {
        DiffTarget::Range { name, .. } => name.clone().unwrap(),
        _ => unreachable!("not a comparison"),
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

/// The Git remote leads to someone/else by now, and another program stored what has the number
/// of the pull request there. The window has not read it. Gives back both addresses.
fn number_is_of_another_repository(rt: &Runtime<AppState>, fx: &Fixture) -> (String, String) {
    let there = "https://github.com/someone/else.git";
    git_in(
        &fx.config.repo_path,
        &["remote", "set-url", "origin", there],
    );
    let own = rt.state.external.pull_request.clone().unwrap();
    let mut other = own.clone();
    other.url = format!("https://github.com/someone/else/pull/{}", own.number);
    let ws = rt.state.workspace.as_ref().unwrap();
    ws.store.upsert_pr_cache(ws.session.id, &other).unwrap();
    (own.url, other.url)
}

/// What the form says while it is of another pull request than the one there is: both by name,
/// a button that takes the new one, and a **Send** that is off.
fn assert_waits_for_the_reader(rt: &Runtime<AppState>) {
    let told = text_of_key(rt, "finish-another");
    for name in ["PR #55 of acme/repo", "PR #55 of someone/else"] {
        assert!(told.contains(name), "{name}: {told}");
    }
    let (role, name, _) = accessible(rt, USE_FOR_KEY);
    assert_eq!(role, "button");
    assert_eq!(name, "Use for PR #55 of someone/else");
    assert!(send_is_off(rt));
    // The line beside the button goes on naming the one the words are for.
    let goes = text_of_key(rt, "finish-host");
    assert!(goes.contains("PR #55 of acme/repo"), "{goes}");
}

fn send_is_off(rt: &Runtime<AppState>) -> bool {
    accessible(rt, SEND_KEY)
        .2
        .iter()
        .any(|state| state == "disabled")
}

/// A form with words for acme/repo#55 whose number is of someone/else since a sync.
fn form_of_another(fx: &Fixture, host: &Host) -> (Runtime<AppState>, String, String) {
    let mut rt = finish_window(fx, Some(host));
    text_key(&mut rt, "P");
    let goes = text_of_key(&rt, "finish-host");
    assert!(goes.contains("PR #55 of acme/repo"), "{goes}");
    press(&mut rt, Key::Text("Fir".into()), plain());
    let (own, other) = number_is_of_another_repository(&rt, fx);
    synced(&mut rt, &other);
    // The form stays with the keyboard: somebody may be typing.
    assert!(field_has_focus(&rt, PUBLISH_INPUT_KEY));
    press(&mut rt, Key::Text("st.".into()), plain());
    assert_eq!(rt.state.publish_summary.text, "First.");
    assert_waits_for_the_reader(&rt);
    (rt, own, other)
}

fn assert_nothing_went_out(rt: &Runtime<AppState>, host: &Host) {
    assert!(host.reviews().is_empty(), "{:?}", host.reviews());
    assert!(!rt.state.is_publishing());
    assert!(rt.state.publish_open);
    assert_eq!(rt.state.publish_summary.text, "First.");
    assert_waits_for_the_reader(rt);
}

/// Neither a button that was drawn before, nor the one there is, nor a second press, nor a
/// held Return sends to a pull request that took the place of the form's own.
#[test]
fn the_form_sends_nothing_when_its_number_is_of_another_repository_by_now() {
    let fx = create_fixture();
    let host = Host::start();
    let mut rt = finish_window(&fx, Some(&host));
    text_key(&mut rt, "P");
    let own = rt.state.external.pull_request.clone().unwrap().url;
    synced(&mut rt, &own);
    assert!(rt.find("finish-another").is_none(), "the same one again");
    assert!(!send_is_off(&rt));
    press(&mut rt, Key::Text("First.".into()), plain());
    let drawn = rt.state.review_to_send();
    let (_, other) = number_is_of_another_repository(&rt, &fx);
    synced(&mut rt, &other);
    rt.update(move |s, _| s.send_review(&drawn));
    settle(&mut rt);
    assert!(said(&rt).starts_with("Nothing was sent"), "{}", said(&rt));
    assert_nothing_went_out(&rt, &host);

    // A double click, and a third press.
    for _ in 0..3 {
        press_send(&mut rt);
        assert!(said(&rt).starts_with("Nothing was sent"), "{}", said(&rt));
        assert_nothing_went_out(&rt, &host);
    }

    rt.update(|_, tx| tx.focus(SEND_KEY, true));
    settle(&mut rt);
    let enter = || KeyEvent {
        key: Key::Enter,
        mods: plain(),
    };
    rt.key(enter());
    rt.frame(1.0 / 60.0);
    for _ in 0..10 {
        rt.repeat_key(enter());
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);
    rt.update(|s, _| s.settle());
    settle(&mut rt);
    assert_nothing_went_out(&rt, &host);
    assert!(field_has_focus(&rt, SEND_KEY), "the keyboard stays");
}

/// The words, or a verdict that was picked, stay with the pull request they are for, whatever
/// hides the form and whatever is read meanwhile. A form with neither is for the one there is.
#[test]
fn a_form_that_was_put_away_is_still_for_its_own_pull_request() {
    type Hide = fn(&mut Runtime<AppState>);
    let ways: [(&str, Hide); 4] = [
        ("Esc", |rt| press(rt, Key::Escape, plain())),
        ("Hand off", |rt| rt.update(|s, _| s.open_hand_off())),
        ("another tab", |rt| {
            rt.update(|s, _| {
                s.close_side_form();
                s.show_tab(crate::frame_ui::WindowTab::Code, None);
            })
        }),
        ("the side panel", |rt| {
            rt.update(|s, _| s.toggle_side_panel())
        }),
    ];
    for (way, hide) in ways {
        for words in [true, false] {
            let fx = create_fixture();
            let host = Host::start();
            let mut rt = finish_window(&fx, Some(&host));
            text_key(&mut rt, "P");
            if words {
                press(&mut rt, Key::Text("First.".into()), plain());
            } else {
                click(&mut rt, "verdict-approve");
            }
            settle(&mut rt);
            hide(&mut rt);
            settle(&mut rt);
            assert_ne!(
                rt.state.side_form(),
                Some(crate::finish_ui::SideForm::Finish)
            );
            let (_, other) = number_is_of_another_repository(&rt, &fx);
            synced(&mut rt, &other);
            rt.update(|s, _| s.open_publish_modal());
            settle(&mut rt);
            assert!(rt.state.publish_open, "{way}");
            assert_waits_for_the_reader(&rt);
            press_send(&mut rt);
            assert!(host.reviews().is_empty(), "{way}, words: {words}");
            assert_waits_for_the_reader(&rt);
        }
    }

    let fx = create_fixture();
    let host = Host::start();
    let mut rt = finish_window(&fx, Some(&host));
    text_key(&mut rt, "P");
    press(&mut rt, Key::Escape, plain());
    let (_, other) = number_is_of_another_repository(&rt, &fx);
    synced(&mut rt, &other);
    text_key(&mut rt, "P");
    assert!(rt.find("finish-another").is_none(), "nothing was begun");
    let goes = text_of_key(&rt, "finish-host");
    assert!(goes.contains("PR #55 of someone/else"), "{goes}");
    assert!(!send_is_off(&rt));
}

/// The other two sides of Code and the diff of a commit hide the form and leave it open. It is
/// for its own pull request when Changed is back, by whichever way, also when another one was
/// read while a commit was on screen.
#[test]
fn a_form_under_the_other_sides_of_code_is_still_for_its_own_pull_request() {
    type Step = fn(&mut Runtime<AppState>);
    let ways: [(&str, Step, Step); 5] = [
        ("Commits", |rt| text_key(rt, "3"), |rt| text_key(rt, "2")),
        (
            "a commit, and Esc",
            |rt| {
                text_key(rt, "3");
                settle(rt);
                press(rt, Key::Enter, plain());
                settle(rt);
                assert!(rt.state.history.inspector.is_some(), "a commit is open");
            },
            |rt| press(rt, Key::Escape, plain()),
        ),
        ("All files", |rt| text_key(rt, "4"), |rt| text_key(rt, "2")),
        ("P", |rt| text_key(rt, "3"), |rt| text_key(rt, "P")),
        (
            "the button in the title bar",
            |rt| text_key(rt, "3"),
            |rt| click(rt, crate::frame_ui::PRIMARY_ACTION_KEY),
        ),
    ];
    for (way, there, back) in ways {
        let fx = create_fixture();
        let host = Host::start();
        let mut rt = finish_window(&fx, Some(&host));
        text_key(&mut rt, "P");
        press(&mut rt, Key::Text("First.".into()), plain());
        // The keys of the sides are letters of the summary while it has the keyboard.
        rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
        settle(&mut rt);
        there(&mut rt);
        settle(&mut rt);
        assert_ne!(rt.state.tab(), crate::frame_ui::WindowTab::Changes, "{way}");
        assert!(rt.find(SEND_KEY).is_none(), "{way}");
        let (_, other) = number_is_of_another_repository(&rt, &fx);
        synced(&mut rt, &other);

        back(&mut rt);
        settle(&mut rt);
        assert_eq!(rt.state.tab(), crate::frame_ui::WindowTab::Changes, "{way}");
        assert_waits_for_the_reader(&rt);
        press_send(&mut rt);
        assert_nothing_went_out(&rt, &host);
    }
}

/// A review that was still being sent when the files at a commit were opened, and was refused
/// there, has its words back in its form after the way back, for its own pull request.
#[test]
fn the_files_at_a_commit_leave_the_words_to_their_pull_request() {
    let fx = create_fixture();
    let host = Host::start();
    let mut rt = finish_window(&fx, Some(&host));
    text_key(&mut rt, "P");
    press(&mut rt, Key::Text("First.".into()), plain());
    number_is_of_another_repository(&rt, &fx);
    rt.update(|s, _| s.hold_answers());
    click(&mut rt, SEND_KEY);
    settle(&mut rt);
    assert!(rt.state.is_publishing());
    let files = BrowseRef::new(super::files_at_commit::rev(&fx, "main"), "main");
    rt.update(move |s, _| {
        s.request_browse(files);
        s.confirm_switch();
    });
    all_answers(&mut rt);
    assert!(rt.state.is_read_only_browse());
    text_key(&mut rt, "P");
    settle(&mut rt);
    assert!(!rt.state.publish_open, "there is nothing to finish here");

    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(!rt.state.switch_awaits_answer(), "nothing is lost");
    all_answers(&mut rt);
    assert!(!rt.state.is_read_only_browse());
    text_key(&mut rt, "P");
    assert_waits_for_the_reader(&rt);
    press_send(&mut rt);
    assert_nothing_went_out(&rt, &host);
}

/// The one button that takes the other pull request sends nothing itself, also not when it is
/// pressed twice. What is sent afterwards reaches that one.
#[test]
fn the_words_go_to_another_pull_request_once_the_reader_said_so() {
    let fx = create_fixture();
    let host = Host::start();
    let (mut rt, _, _) = form_of_another(&fx, &host);
    let [x, y, w, h] = element_rect(&rt, USE_FOR_KEY);
    let send = element_rect(&rt, SEND_KEY);
    assert!(y + h < send[1], "it is away from the button that sends");
    for _ in 0..2 {
        rt.pointer_down(x + w / 2.0, y + h / 2.0);
        rt.pointer_up(x + w / 2.0, y + h / 2.0);
        settle(&mut rt);
    }
    rt.update(|s, _| s.settle());
    settle(&mut rt);
    assert!(host.reviews().is_empty(), "it only takes it");
    assert!(rt.find("finish-another").is_none());
    assert_eq!(rt.state.publish_summary.text, "First.");
    assert!(
        rt.state.changes.finish.picked.is_none(),
        "no verdict either"
    );
    assert!(field_has_focus(&rt, PUBLISH_INPUT_KEY));
    let goes = text_of_key(&rt, "finish-host");
    assert!(goes.contains("PR #55 of someone/else"), "{goes}");
    assert!(!send_is_off(&rt));

    press_send(&mut rt);
    let reviews = host.reviews();
    assert_eq!(reviews.len(), 1, "{}", said(&rt));
    let sent = &reviews[0]["arguments"];
    assert_eq!(
        (&sent["owner"], &sent["repo"]),
        (&"someone".into(), &"else".into())
    );
    assert!(sent["body"].as_str().unwrap().starts_with("First."));
}

/// The button is for the pull request it names, not for one that was read after it was drawn.
#[test]
fn only_the_pull_request_the_button_names_is_taken() {
    let fx = create_fixture();
    let host = Host::start();
    let (mut rt, _, _) = form_of_another(&fx, &host);
    let [x, y, w, h] = element_rect(&rt, USE_FOR_KEY);
    let mut context = rt.state.external.clone();
    context.pull_request.as_mut().unwrap().url = "https://github.com/a/third/pull/55".into();
    // An answer that is applied before the next frame is built.
    rt.state.set_external(context);
    rt.pointer_down(x + w / 2.0, y + h / 2.0);
    rt.pointer_up(x + w / 2.0, y + h / 2.0);
    settle(&mut rt);
    let told = text_of_key(&rt, "finish-another");
    assert!(told.contains("PR #55 of a/third"), "{told}");
    assert!(send_is_off(&rt));
}

/// The remote is put right and the first pull request is read again: the form is simply valid.
#[test]
fn a_form_goes_on_when_its_own_pull_request_is_back() {
    let fx = create_fixture();
    let host = Host::start();
    let (mut rt, own, _) = form_of_another(&fx, &host);
    let there = "https://github.com/acme/repo.git";
    git_in(
        &fx.config.repo_path,
        &["remote", "set-url", "origin", there],
    );
    let ws = rt.state.workspace.as_ref().unwrap();
    let mut back = rt.state.external.pull_request.clone().unwrap();
    back.url = own.clone();
    ws.store.upsert_pr_cache(ws.session.id, &back).unwrap();
    synced(&mut rt, &own);
    assert!(rt.find("finish-another").is_none());
    assert!(!send_is_off(&rt));
    press_send(&mut rt);
    let reviews = host.reviews();
    assert_eq!(reviews.len(), 1, "{}", said(&rt));
    let sent = &reviews[0]["arguments"];
    assert_eq!(
        (&sent["owner"], &sent["repo"]),
        (&"acme".into(), &"repo".into())
    );
}

/// The Tab key gets to the button of the warning, and Return on it does what a press does.
#[test]
fn the_other_pull_request_is_taken_without_the_mouse() {
    let fx = create_fixture();
    let host = Host::start();
    let (mut rt, _, _) = form_of_another(&fx, &host);
    press(&mut rt, Key::Tab, shift());
    assert!(field_has_focus(&rt, USE_FOR_KEY));
    press(&mut rt, Key::Tab, plain());
    assert!(field_has_focus(&rt, PUBLISH_INPUT_KEY));
    press(&mut rt, Key::Tab, shift());
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(rt.find("finish-another").is_none());
    assert!(field_has_focus(&rt, PUBLISH_INPUT_KEY));
    assert!(host.reviews().is_empty());
}

/// Another program stored the pull request of another repository, to which the remote leads:
/// only the pull request the review was confirmed for says that it is not this one. The form
/// that is back is still for its own, and no second press sends it to the other.
#[test]
fn a_form_that_is_back_after_a_refusal_is_still_for_its_own_pull_request() {
    for words in [true, false] {
        let fx = create_fixture();
        let host = Host::start();
        let mut rt = finish_window(&fx, Some(&host));
        text_key(&mut rt, "P");
        if words {
            press(&mut rt, Key::Text("First.".into()), plain());
        }
        let (_, other) = number_is_of_another_repository(&rt, &fx);
        assert!(rt.find("finish-another").is_none(), "it is not known here");
        press_send(&mut rt);
        assert!(host.reviews().is_empty());
        assert!(
            said(&rt).contains("github.com/someone/else"),
            "{}",
            said(&rt)
        );
        let shown = rt.state.external.pull_request.as_ref().unwrap();
        assert_eq!(shown.url, other);
        for _ in 0..2 {
            press_send(&mut rt);
            assert!(host.reviews().is_empty(), "words: {words}");
            assert!(rt.state.publish_open);
            assert_eq!(rt.state.publish_summary.text.is_empty(), !words);
            assert_waits_for_the_reader(&rt);
        }
    }
}

/// Words typed while another review of the repository is on its way are not that one's.
#[test]
fn words_typed_while_another_review_arrives_are_not_for_its_pull_request() {
    let fx = create_fixture();
    let mut rt = finish_window(&fx, None);
    text_key(&mut rt, "P");
    press(&mut rt, Key::Text("First.".into()), plain());
    // As the switch leaves the form: put away, with the words still there.
    rt.update(|s, _| {
        s.publish_open = false;
        s.changes.for_another_review();
        let mut context = s.external.clone();
        let pr = context.pull_request.as_mut().unwrap();
        pr.number = 56;
        pr.url = "https://github.com/acme/repo/pull/56".into();
        s.set_external(context);
        s.open_publish_modal();
    });
    settle(&mut rt);
    assert_eq!(rt.state.publish_summary.text, "First.");
    let told = text_of_key(&rt, "finish-another");
    for name in ["PR #55 of acme/repo", "PR #56 of acme/repo"] {
        assert!(told.contains(name), "{name}: {told}");
    }
    assert!(send_is_off(&rt));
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
