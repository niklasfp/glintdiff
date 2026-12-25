//! What went wrong is said in the error colour of the status bar, and nothing else is.

use super::*;
use crate::frame_ui::WindowTab;
use crate::worker::WorkerResp;
use glintdiff_core::providers::SyncReport;
use glintdiff_core::thread_actions::{ThreadAction, ThreadOutcome};
use glintdiff_core::worker::WorkerTask;
use std::path::PathBuf;

fn state(fx: &Fixture) -> AppState {
    AppState::from_config(fx.config.clone(), false)
}

#[track_caller]
fn failed(s: &AppState, said: &str) {
    let status = s.status_message.as_deref().unwrap_or_default();
    assert!(status.contains(said), "{status:?} does not say {said:?}");
    assert!(s.status_is_failure(), "{status:?} is drawn as a hint");
}

#[test]
fn what_the_worker_could_not_do_is_a_failure() {
    let fx = create_fixture();
    let mut s = state(&fx);
    s.apply_worker_error(0, WorkerTask::Publish, "no answer".into());
    failed(&s, "Publish failed: no answer");
    s.apply_worker_resp(WorkerResp::PublishRefused {
        why: "The comments have changed.".into(),
    });
    failed(&s, "The comments have changed.");

    s.show_tab(WindowTab::History, None);
    let seq = s.history.log_seq.max(s.history.own_seq);
    s.apply_worker_error(seq, WorkerTask::CommitLog, "no such object".into());
    failed(&s, "Commits: no such object");
    let seq = s.history.inspector_seq;
    s.apply_worker_error(seq, WorkerTask::CommitDetail, "no such commit".into());
    failed(&s, "Commit: no such commit");
}

#[test]
fn a_change_to_a_github_thread_that_went_wrong_is_a_failure() {
    let fx = create_fixture();
    let mut s = state(&fx);
    let mut ended = |outcome| {
        s.apply_worker_resp(WorkerResp::ThreadActed {
            thread_id: "PRRT_1".into(),
            action: ThreadAction::Resolve,
            outcome,
        });
        s.status_is_failure()
    };
    assert!(ended(ThreadOutcome::Failed("refused".into())));
    assert!(ended(ThreadOutcome::FailedUnknown("no answer".into())));
    assert!(ended(ThreadOutcome::DoneNotRead("no answer".into())));
    assert!(!ended(ThreadOutcome::Done(Box::default())));
}

#[test]
fn a_sync_that_read_only_a_part_is_a_failure() {
    use glintdiff_core::overview::{HostState, SyncFailure};

    let fx = create_fixture();
    let mut s = state(&fx);
    let why = glintdiff_core::error::CoreError::PullRequest("no answer".into());
    let mut synced = |host, failures: Vec<SyncFailure>| {
        let report = Box::new(SyncReport {
            host,
            failures,
            ..Default::default()
        });
        s.apply_worker_resp(WorkerResp::ExternalSynced { report });
        s.status_is_failure()
    };
    let failure = |issue| SyncFailure::of(issue, &why);
    assert!(synced(HostState::Failed(failure(None)), Vec::new()));
    assert!(synced(HostState::NotAsked, vec![failure(Some("PROJ-1"))]));
    assert!(!synced(HostState::NotAsked, Vec::new()));
}

#[test]
fn what_could_not_be_opened_or_written_is_a_failure() {
    let fx = create_fixture();
    let mut s = state(&fx);
    s.finish_open_pull_request(Err("PR #7 was not found.".into()));
    failed(&s, "PR #7 was not found.");
    s.set_theme("no-such-theme", true);
    failed(&s, "no-such-theme");
    s.set_theme("dark", true);
    assert!(!s.status_is_failure(), "{:?}", s.status_message);
}

#[test]
fn a_start_says_what_it_could_not_use_as_a_failure() {
    let fx = create_fixture();
    assert!(!state(&fx).status_is_failure());
    let config = GuiConfig {
        cli_theme: Some("no-such-theme".to_string()),
        ..fx.config.clone()
    };
    let s = AppState::from_config(config, false);
    failed(&s, "no-such-theme");
    failed(&s.with_moved_settings_notice(), "no-such-theme");
    let notice = Some("The shell did not answer.".to_string());
    failed(&state(&fx).with_startup_notice(notice), "The shell");
}

/// A sentence that names a failure goes through [`AppState::say_failed`]: one that is written
/// into the status itself reads as a hint.
#[test]
fn no_failure_is_written_into_the_status_as_a_hint() {
    fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() && !path.ends_with("tests") {
                sources(&path, found);
            } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("tests.rs") {
                found.push(path);
            }
        }
    }
    let mut files = Vec::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let mut hints = Vec::new();
    let mut statements = 0;
    for file in files {
        let source = std::fs::read_to_string(&file).unwrap();
        for written in source.split("status_message = ").skip(1) {
            // The value: up to where its statement, or the arm of a `match` it is, ends.
            let mut depth = 0;
            let written = written.split(|c| {
                depth += i32::from("([{".contains(c)) - i32::from(")]}".contains(c));
                depth < 0 || depth == 0 && ";,".contains(c)
            });
            let written = written.take(1).collect::<String>();
            statements += 1;
            let names_failure = ["Err(", "ould not", "ailed", "ot saved:", "{e}", "{error}"];
            if names_failure.iter().any(|said| written.contains(said)) {
                hints.push(format!("{}: {written}", file.display()));
            }
        }
    }
    assert!(statements > 100, "only {statements} statements were found");
    assert!(hints.is_empty(), "{}", hints.join("\n"));
}
