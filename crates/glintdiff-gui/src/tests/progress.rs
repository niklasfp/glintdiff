//! How far a review has come: Home, the strip, the switcher, the Overview and the side Changed say
//! the same of the same review, and a review that is not open is said to be marked, not reviewed.

use super::home::home_with_a_fetched_row;
use super::open_items::active;
use super::*;
use crate::home_ui::{HomePlace, home_row_key};
use crate::repositories_ui::worktree_key;
use crate::strip_ui::open_item_key;

/// The texts drawn inside the element with `key`, as one.
fn texts_in(rt: &Runtime<AppState>, key: &str) -> String {
    let [left, top, width, height] = rect_of_key(rt, key);
    let inside =
        |[x, y, _, _]: [f32; 4]| x >= left && y >= top && x < left + width && y < top + height;
    let texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && inside(e.rect))
        .filter_map(|e| e.text)
        .collect();
    texts.join(" | ")
}

/// What a window does whenever Home shows: the rows of the queue are looked up in the clone.
fn look_up_in(rt: &mut Runtime<AppState>, clone: &Path) {
    use glintdiff_core::review_queue::local::LocalScan;
    use glintdiff_core::review_queue::run::ReviewQueueRun;

    let scan = LocalScan {
        repositories: vec![clone.to_path_buf()],
        host_override: None,
    };
    rt.update(move |s, _| {
        let request = s.queue.queue.local_request().unwrap();
        let (seq, now) = (request.seq, s.clock.now());
        for event in ReviewQueueRun::start_local(request, scan, None).wait() {
            s.queue.queue.apply(seq, event, now);
        }
        s.queue_rows_changed();
    });
    settle(rt);
}

#[test]
fn a_pull_request_has_come_as_far_on_home_as_in_the_strip_and_on_changes() {
    let fx = create_fixture();
    let mut rt = home_with_a_fetched_row(&fx);
    // A row says only what it has room for, and here it has room for all of it.
    rt.viewport.0 = 1800.0;
    rt.update(|s, _| s.set_strip_for_scene(false));
    let clone = fx.config.repo_path.clone();
    look_up_in(&mut rt, &clone);
    let row = home_row_key(&rt.state.home_selected().unwrap().row.item.key);
    assert!(!texts_in(&rt, &row).contains("reviewed"), "not opened yet");

    click(&mut rt, crate::home_detail_ui::HOME_OPEN_KEY);
    await_opening(&mut rt);
    settle(&mut rt);
    text_key(&mut rt, "2");
    rt.update(|s, _| s.select_file(PRICING_TEST));
    settle(&mut rt);
    text_key(&mut rt, "v");
    settle(&mut rt);
    assert_eq!(text_of_key(&rt, "toolbar-progress-text"), "1/2 reviewed");
    let item = active(&rt.state).id;
    let tile = accessible(&rt, &open_item_key(item)).1;
    assert!(tile.contains("1 of 2 files reviewed"), "{tile}");
    text_key(&mut rt, "1");
    settle(&mut rt);
    let page = texts_in(&rt, crate::focus_ui::OVERVIEW_PANE_KEY);
    assert!(page.contains("1 of 2 files is reviewed"), "{page}");

    // On Home: its row and its details, whatever number of files the host gave for it.
    text_key(&mut rt, "Q");
    settle(&mut rt);
    assert!(rt.state.shows_home());
    look_up_in(&mut rt, &clone);
    let details = crate::home_detail_ui::HOME_DETAIL_KEY;
    for place in [row.as_str(), details] {
        let texts = texts_in(&rt, place);
        assert!(texts.contains("1 of 2 files reviewed"), "{place}: {texts}");
    }

    // Closed, only its marks are known: the same row says that.
    rt.update(move |s, _| s.close_item(item));
    settle(&mut rt);
    if !rt.state.shows_home() {
        text_key(&mut rt, "Q");
        settle(&mut rt);
    }
    let texts = texts_in(&rt, &row);
    assert!(texts.contains("1 file marked reviewed"), "{texts}");
    assert!(!texts.contains("1 of 2 files reviewed"), "{texts}");
}

#[test]
fn a_file_that_changed_since_it_was_marked_counts_nowhere_while_its_review_is_open() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        None,
    );
    let mut rt = polled_window(home_app(home.path()));
    rt.update(|s, _| s.open_repository(app.clone()));
    frames(&mut rt);
    rt.update(|s, _| s.toggle_focused_file_reviewed());
    frames(&mut rt);
    let row = worktree_key(&glintdiff_core::paths::resolved(&app).unwrap());
    let on_home = |rt: &mut Runtime<AppState>| {
        rt.update(|s, _| {
            if !s.shows_home() {
                s.toggle_home();
            }
            s.show_home_place(HomePlace::Repositories);
        });
        frames(rt);
        texts_in(rt, &row)
    };
    let total = rt.state.summary.total_files;
    let texts = on_home(&mut rt);
    let files = if total == 1 { "file" } else { "files" };
    assert!(
        texts.contains(&format!("1 of {total} {files} reviewed")),
        "{texts}"
    );

    // The agent changes it: the mark is stored still, and the review does not count it.
    rt.update(|s, _| s.close_home());
    std::fs::write(app.join(APP_FILE), "changed once more\n").unwrap();
    text_key(&mut rt, "r");
    frames(&mut rt);
    assert_eq!(rt.state.summary.reviewed_files, 0);
    let texts = on_home(&mut rt);
    assert!(
        texts.contains(&format!("0 of {total} {files} reviewed")),
        "{texts}"
    );
    let item = active(&rt.state).id;
    let tile = accessible(&rt, &open_item_key(item)).1;
    assert!(
        tile.contains(&format!("0 of {total} {files} reviewed")),
        "{tile}"
    );

    // Not open any more: what is stored, in the words for it.
    rt.update(|s, _| s.close_repository());
    frames(&mut rt);
    let texts = on_home(&mut rt);
    assert!(texts.contains("1 file marked reviewed"), "{texts}");
}

#[test]
fn the_count_of_a_detached_worktree_is_not_said_of_another_commit() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let branch = "feature/proj-128-csv-export";
    let app = scratch_repository(repos.path(), "example-app", branch, APP_FILE, None);
    let run = |args: &[&str]| {
        let out = Command::new("git").args(args).current_dir(&app).output();
        assert!(out.unwrap().status.success(), "git {args:?}");
    };
    run(&["checkout", "--detach"]);
    let mut rt = polled_window(home_app(home.path()));
    rt.update(|s, _| s.open_repository(app.clone()));
    frames(&mut rt);
    rt.update(|s, _| s.toggle_focused_file_reviewed());
    frames(&mut rt);
    let row = worktree_key(&glintdiff_core::paths::resolved(&app).unwrap());
    let on_home = |rt: &mut Runtime<AppState>| {
        rt.update(|s, _| {
            s.toggle_home();
            s.show_home_place(HomePlace::Repositories);
        });
        frames(rt);
        texts_in(rt, &row)
    };
    let count = "1 of 1 file reviewed";
    let texts = on_home(&mut rt);
    assert!(texts.contains(count), "{texts}");

    // Another commit is checked out there, and the review on screen is still of the first.
    rt.update(|s, _| s.close_home());
    frames(&mut rt);
    run(&["checkout", "main"]);
    run(&["checkout", "--detach"]);
    let texts = on_home(&mut rt);
    assert!(texts.contains("detached @"), "{texts}");
    assert!(!texts.contains(count), "{texts}");
}
