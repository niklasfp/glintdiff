//! **Repositories** on Home: the list of the ones opened before, with their worktrees and what
//! is not committed in them.

use super::*;
use crate::home_ui::{HOME_KEY, HOME_PLACES_KEY, HOME_REPOSITORIES_KEY, HomePlace};
use crate::repositories_ui::{
    CLEAR_LIST_KEY, OPEN_FOLDER_KEY, QUEUE_OFF_KEY, REPOSITORIES_EMPTY_KEY, REPOSITORIES_KEY,
    REPOSITORIES_ROWS_KEY, repository_key, repository_remove_key, uncommitted_key, worktree_key,
};

#[test]
fn home_opens_the_folder_the_picker_returns() {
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

    // Home: a named group with the button that opens a folder, and no list yet.
    assert!(rt.find(HOME_KEY).is_some());
    assert_eq!(accessible(&rt, HOME_KEY).1, "Home");
    assert_eq!(
        accessible(&rt, OPEN_FOLDER_KEY),
        ("button".into(), "Open folder".into(), Vec::new())
    );
    assert_eq!(
        text_of_key(&rt, REPOSITORIES_EMPTY_KEY),
        "Repositories you open are listed here."
    );
    assert!(stored_recents(home.path()).is_empty());

    // Open folder shows the system's folder picker. Cancelling it changes nothing.
    click(&mut rt, OPEN_FOLDER_KEY);
    frames(&mut rt);
    let (kind, options) = rt.file_dialog().expect("the folder picker");
    assert_eq!(kind, rune::FileDialogKind::Folder);
    assert_eq!(options.title, "Open Repository");
    rt.resolve_file_dialog(None).unwrap();
    frames(&mut rt);
    assert!(rt.state.workspace.is_none());
    assert!(rt.find(HOME_KEY).is_some());

    // A folder that is no repository is not opened, and the status bar says why.
    let plain_folder = repos.path().join("notes");
    std::fs::create_dir_all(&plain_folder).unwrap();
    window_key(&mut rt, Key::Text("o".into()), plain());
    rt.resolve_file_dialog(Some(plain_folder.clone())).unwrap();
    frames(&mut rt);
    assert!(rt.state.workspace.is_none());
    let status = rt.state.status_message.clone().unwrap();
    assert!(status.contains("is not a Git repository"), "{status}");
    assert!(stored_recents(home.path()).is_empty(), "nothing opened");

    // The repository's folder is: the window shows its review without a restart.
    window_key(&mut rt, Key::Text("o".into()), plain());
    rt.resolve_file_dialog(Some(app.clone())).unwrap();
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    assert!(!rt.state.no_repository && rt.state.startup_error.is_none());
    assert!(rt.find(HOME_KEY).is_none());
    assert!(rt.find("diff-pane").is_some());
    assert_eq!(entry_paths(&rt.state), [APP_FILE]);
    assert_eq!(focused_path(&rt.state), Some(APP_FILE));
    assert!(
        frame_texts(&rt)
            .iter()
            .any(|t| t.starts_with("feature/proj-128-csv-export")),
        "{:?}",
        frame_texts(&rt)
    );
    // It is remembered once it has opened.
    assert_eq!(stored_recents(home.path()), std::slice::from_ref(&app));

    // A folder inside it is the same repository, which is open already.
    rt.update(|s, _| s.open_repository(app.join("src")));
    frames(&mut rt);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("example-app is already open.")
    );

    // A folder dropped on the window is opened the same way; a dropped file is not.
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "feature/proj-97-retry-webhooks",
        PLATFORM_FILE,
        None,
    );
    rt.drop_files(vec![app.join(APP_FILE)], Some((400.0, 300.0)));
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    rt.drop_files(vec![platform.clone()], Some((400.0, 300.0)));
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&platform)));
    assert_eq!(entry_paths(&rt.state), [PLATFORM_FILE]);
    assert_eq!(stored_recents(home.path()), [platform, app]);
}

#[test]
fn recent_repositories_persist_show_their_review_and_can_be_removed() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        None,
    );
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "feature/proj-97-retry-webhooks",
        PLATFORM_FILE,
        None,
    );
    // Opened by another window and never reviewed: it is listed, and has no database.
    let untouched = scratch_repository(repos.path(), "docs-site", "main-2", "index.md", None);
    let list_file = scratch_home_paths(home.path())
        .recent_file()
        .unwrap()
        .to_path_buf();
    glintdiff_core::recent::RecentRepositories::record(&list_file, &untouched, chrono::Utc::now())
        .unwrap();

    // One session: a file of example-app is marked, then platform is opened, then closed.
    let mut rt = polled_window(home_app(home.path()));
    rt.update(|s, _| s.open_repository(app.clone()));
    frames(&mut rt);
    rt.update(|s, _| s.toggle_focused_file_reviewed());
    rt.update(|s, _| s.open_repository(platform.clone()));
    frames(&mut rt);
    rt.update(|s, _| s.close_repository());
    frames(&mut rt);
    assert!(rt.state.workspace.is_none() && rt.state.no_repository);
    assert_eq!(rt.state.status_message.as_deref(), Some("Closed platform."));
    assert_eq!(
        stored_recents(home.path()),
        [platform.clone(), app.clone(), untouched.clone()]
    );
    drop(rt);

    // The next start lists them, the most recent first, each with the branch it is on, what
    // its review database holds and what is not committed.
    let mut rt = polled_window(home_app(home.path()));
    let texts = frame_texts(&rt);
    for shown in [
        "platform",
        "feature/proj-97-retry-webhooks",
        "example-app",
        "feature/proj-128-csv-export",
        "1 file marked reviewed",
        "docs-site",
        "main-2",
        "clean",
    ] {
        assert!(texts.iter().any(|t| t == shown), "{shown}: {texts:?}");
    }
    assert!(rt.find(REPOSITORIES_EMPTY_KEY).is_none());
    let row = |path: &Path| worktree_key(&canonical(path));
    let (role, label, _) = accessible(&rt, &row(&app));
    assert_eq!(role, "button", "a worktree is a button");
    assert_eq!(
        label,
        "Open feature/proj-128-csv-export in example-app, clean"
    );
    // Looking at a repository created nothing in it.
    assert!(!untouched.join(".git/glintdiff.db").exists());
    assert!(!untouched.join(".git/glintdiff.db-wal").exists());

    // The keyboard: the cursor starts on the first of them and rests on the worktrees only;
    // Enter opens the one it is on.
    let on = |rt: &Runtime<AppState>| {
        let folder = rt.state.repositories.cursor_folder().unwrap();
        canonical(folder)
    };
    assert_eq!(on(&rt), canonical(&platform));
    window_key(&mut rt, Key::Text("j".into()), plain());
    window_key(&mut rt, Key::Down, plain());
    assert_eq!(on(&rt), canonical(&untouched));
    window_key(&mut rt, Key::Text("k".into()), plain());
    assert_eq!(on(&rt), canonical(&app));
    window_key(&mut rt, Key::Enter, plain());
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    assert_eq!(rt.state.summary.reviewed_files, 1);
    assert_eq!(
        stored_recents(home.path()),
        [app.clone(), platform.clone(), untouched.clone()]
    );
    drop(rt);

    // A repository whose folder is gone is shown as missing. It does not open, and it can be
    // taken out of the list with the key or its button.
    std::fs::remove_dir_all(&platform).unwrap();
    std::fs::remove_dir_all(untouched.join(".git")).unwrap();
    let mut rt = polled_window(home_app(home.path()));
    let texts = frame_texts(&rt);
    assert!(
        texts
            .iter()
            .any(|t| t == "Missing: the folder is not there any more"),
        "{texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t == "Missing: the folder is no Git repository any more"),
        "{texts:?}"
    );
    click(&mut rt, &repository_key(&platform));
    frames(&mut rt);
    assert!(rt.state.workspace.is_none());
    let status = rt.state.status_message.clone().unwrap();
    assert!(
        status.ends_with(
            "Missing: the folder is not there any more. Remove it from the list with x."
        ),
        "{status}"
    );
    assert_eq!(
        rt.state.repositories.cursor_folder(),
        Some(platform.as_path())
    );
    window_key(&mut rt, Key::Text("x".into()), plain());
    assert_eq!(
        stored_recents(home.path()),
        [app.clone(), untouched.clone()]
    );
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Removed platform from the list.")
    );
    click(&mut rt, &repository_remove_key(&untouched));
    frames(&mut rt);
    assert_eq!(stored_recents(home.path()), std::slice::from_ref(&app));

    // Clear list forgets the rest: the file is gone.
    click(&mut rt, CLEAR_LIST_KEY);
    frames(&mut rt);
    assert!(rt.state.recent_repositories().is_empty());
    assert!(!list_file.exists());
    assert_eq!(
        text_of_key(&rt, REPOSITORIES_EMPTY_KEY),
        "Repositories you open are listed here."
    );
}

#[test]
fn a_long_branch_and_folder_leave_the_count_and_remove_in_the_row() {
    let fx = create_fixture();
    for width in [1320.0, 760.0] {
        let mut state = AppState::from_config(fx.config.clone(), false);
        let (_, scene) = SCENES
            .iter()
            .find(|(name, _)| *name == crate::HOME_REPOSITORIES_SCENE)
            .unwrap();
        scene(&mut state);
        let mut rt = Runtime::new(state, view, (width, 820.0), Env::new(true, 2.0));
        settle(&mut rt);
        let right = |rect: [f32; 4]| rect[0] + rect[2];
        let pane = rect_of_key(&rt, REPOSITORIES_KEY);
        let listed = rt.state.repositories.listed().to_vec();
        assert_eq!(listed.len(), 3);
        let mut removes = Vec::new();
        for repository in &listed {
            let row = rect_of_key(&rt, &repository_key(&repository.path));
            let remove = rect_of_key(&rt, &repository_remove_key(&repository.path));
            assert!(row[0] >= pane[0] - 0.5 && right(row) <= right(pane) + 0.5);
            assert!(
                remove[0] > row[0] && right(remove) <= right(row) - 4.0,
                "{width}: {remove:?} in {row:?}"
            );
            removes.push(remove[2]);
            let worktrees = repository.glance.iter().flat_map(|g| g.worktrees());
            for (path, _) in worktrees {
                let row = rect_of_key(&rt, &worktree_key(path));
                let count = rect_of_key(&rt, &uncommitted_key(path));
                assert!(right(row) <= right(pane) + 0.5);
                assert!(
                    count[0] > row[0] && right(count) <= right(row) - 4.0,
                    "{width}: {count:?} in {row:?}"
                );
            }
        }
        // Remove gives nothing up for a long name.
        assert!(
            removes
                .windows(2)
                .all(|pair| (pair[0] - pair[1]).abs() < 0.5)
        );
    }
}

/// `git` with `args` in `dir`.
fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Reviewer")
        .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
        .env("GIT_COMMITTER_NAME", "Reviewer")
        .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Every file below `dir` with its size, but for what a review itself keeps.
fn files_below(dir: &Path) -> std::collections::BTreeMap<std::path::PathBuf, u64> {
    let mut files = std::collections::BTreeMap::new();
    let mut left = vec![dir.to_path_buf()];
    while let Some(dir) = left.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let metadata = entry.metadata().unwrap();
            if metadata.is_dir() {
                left.push(entry.path());
            } else {
                files.insert(entry.path(), metadata.len());
            }
        }
    }
    files
}

#[test]
fn a_repository_lists_its_worktrees_with_what_is_uncommitted_and_creates_nothing_in_them() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        None,
    );
    let linked = repos.path().join("example-app-fix");
    git(
        &app,
        &[
            "worktree",
            "add",
            "-b",
            "fix/totals",
            linked.to_str().unwrap(),
        ],
    );
    let gone = repos.path().join("example-app-spike");
    git(
        &app,
        &[
            "worktree",
            "add",
            "-b",
            "spike/queues",
            gone.to_str().unwrap(),
        ],
    );
    std::fs::remove_dir_all(&gone).unwrap();
    std::fs::write(linked.join(APP_FILE), "pub fn total() {}\n").unwrap();
    std::fs::write(linked.join("notes.txt"), "not tracked\n").unwrap();
    let list_file = scratch_home_paths(home.path())
        .recent_file()
        .unwrap()
        .to_path_buf();
    // Opened at both of its worktrees: one repository all the same.
    for path in [&app, &linked] {
        glintdiff_core::recent::RecentRepositories::record(&list_file, path, chrono::Utc::now())
            .unwrap();
    }
    let before = files_below(repos.path());

    let mut rt = polled_window(home_app(home.path()));
    assert_eq!(rt.state.repositories.listed().len(), 1);
    let says = |rt: &Runtime<AppState>, path: &Path| text_of_key(rt, &uncommitted_key(path));
    assert_eq!(says(&rt, &canonical(&app)), "clean");
    assert_eq!(says(&rt, &canonical(&linked)), "2 files uncommitted");
    let texts = frame_texts(&rt);
    for shown in ["fix/totals", "in example-app-fix", "the folder is gone"] {
        assert!(texts.iter().any(|t| t == shown), "{shown}: {texts:?}");
    }
    assert_eq!(
        files_below(repos.path()),
        before,
        "looking changed something"
    );

    // `r` looks again: what was committed since is not uncommitted any more.
    git(&linked, &["add", "."]);
    git(&linked, &["commit", "-m", "fix: totals"]);
    window_key(&mut rt, Key::Text("r".into()), plain());
    frames(&mut rt);
    assert_eq!(says(&rt, &canonical(&linked)), "clean");

    // A press opens the worktree it is on, as an item of its own.
    click(&mut rt, &worktree_key(&canonical(&linked)));
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&linked)));
    assert!(!rt.state.shows_home());
    assert_eq!(rt.state.open_items.items().len(), 1);

    // Pressed again from Home it is the same item: nothing is opened twice. The heading says
    // that the repository is open.
    window_key(&mut rt, Key::Text("Q".into()), shift());
    frames(&mut rt);
    assert!(frame_texts(&rt).iter().any(|t| t == "open now"));
    click(&mut rt, &worktree_key(&canonical(&linked)));
    frames(&mut rt);
    assert!(!rt.state.shows_home());
    assert_eq!(rt.state.open_items.items().len(), 1);

    // The other worktree is another item.
    window_key(&mut rt, Key::Text("Q".into()), shift());
    frames(&mut rt);
    click(&mut rt, &worktree_key(&canonical(&app)));
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    assert_eq!(rt.state.open_items.items().len(), 2);
}

#[test]
fn a_window_reads_and_writes_the_list_and_looks_at_folders_on_threads_of_their_own() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(repos.path(), "example-app", "fix/app", APP_FILE, None);
    let platform = scratch_repository(repos.path(), "platform", "fix/p", PLATFORM_FILE, None);
    let list_file = scratch_home_paths(home.path())
        .recent_file()
        .unwrap()
        .to_path_buf();
    let record = |path: &Path| {
        glintdiff_core::recent::RecentRepositories::record(&list_file, path, chrono::Utc::now())
            .unwrap();
    };
    record(&app);
    let nowhere = home.path().join("not-a-repository");
    std::fs::create_dir_all(&nowhere).unwrap();
    let state = AppState::from_config_at(
        repo_config(&nowhere),
        &scratch_home_paths(home.path()),
        false,
    )
    .without_repo_argument()
    .load_in_background()
    .with_recent_repositories();
    // The list shows before a folder was looked at.
    assert_eq!(state.repositories.listed().len(), 1);
    assert!(state.repositories.listed()[0].glance.is_none());
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    frames(&mut rt);
    let listed = rt.state.repositories.listed()[0].path.clone();
    assert!(rt.find(&repository_key(&listed)).is_some());

    let until = |rt: &mut Runtime<AppState>, what: &str, done: &dyn Fn(&AppState) -> bool| {
        let started = std::time::Instant::now();
        while !done(&rt.state) {
            assert!(started.elapsed().as_secs() < 20, "waited for {what}");
            std::thread::sleep(std::time::Duration::from_millis(5));
            rt.frame(1.0 / 60.0);
        }
        rt.frame(1.0 / 60.0);
    };
    let tree = canonical(&app);
    until(&mut rt, "the count", &|s| {
        s.repositories.uncommitted(&tree) == Some(Some(0))
    });
    until(&mut rt, "the end", &|s| !s.repositories.is_looking());
    assert_eq!(text_of_key(&rt, &uncommitted_key(&tree)), "clean");

    // Another window opened one: `r` reads the list again. The cursor stays on its worktree,
    // and what is known about the first stays while the second is looked at.
    record(&platform);
    window_key(&mut rt, Key::Text("r".into()), plain());
    until(&mut rt, "the list", &|s| s.repositories.listed().len() == 2);
    assert_eq!(rt.state.repositories.cursor_folder(), Some(tree.as_path()));
    assert_eq!(text_of_key(&rt, &uncommitted_key(&tree)), "clean");
    let other = canonical(&platform);
    until(&mut rt, "the other count", &|s| {
        s.repositories.uncommitted(&other) == Some(Some(0))
    });

    // Forgetting goes the same way: gone from the list, then from the screen.
    window_key(&mut rt, Key::Text("x".into()), plain());
    until(&mut rt, "the list", &|s| s.repositories.listed().len() == 1);
    assert_eq!(stored_recents(home.path()), std::slice::from_ref(&platform));
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Removed example-app from the list.")
    );
}

#[test]
fn with_the_queue_off_home_is_repositories_with_the_card_that_turns_it_on() {
    let home = tempfile::tempdir().unwrap();
    let mut rt = polled_window(home_app(home.path()));
    assert_eq!(rt.state.home_place(), HomePlace::Repositories);
    assert!(rt.find(QUEUE_OFF_KEY).is_some());
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("See what waits for you"), "{drawn}");
    // One place, so the keys that change it have nowhere to go, and there is no badge.
    assert!(rt.find(HOME_PLACES_KEY).is_some());
    assert!(rt.find(HOME_REPOSITORIES_KEY).is_some());
    window_key(&mut rt, Key::Text("]".into()), plain());
    assert_eq!(rt.state.home_place(), HomePlace::Repositories);
    assert!(
        rt.find(REPOSITORIES_ROWS_KEY).is_none(),
        "nothing is listed"
    );
}

#[test]
fn remembering_repositories_can_be_turned_off() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        None,
    );
    let paths = scratch_home_paths(home.path());
    let list_file = paths.recent_file().unwrap().to_path_buf();

    let mut rt = polled_window(window_app(home.path(), &app));
    assert_eq!(stored_recents(home.path()), std::slice::from_ref(&app));

    // Saved turned off, the list is deleted and nothing is recorded from then on.
    rt.update(|s, _| {
        s.open_settings();
        assert!(s.change_setting(
            glintdiff_core::settings_changes::SettingId::RememberRecent,
            |c| {
                c.ui.remember_recent_repositories = false;
            }
        ));
    });
    frames(&mut rt);
    assert!(!list_file.exists());
    assert!(rt.state.recent_repositories().is_empty());
    assert!(!rt.state.file_menu().has_recent());
    rt.update(|s, _| s.close_repository());
    frames(&mut rt);
    assert_eq!(
        text_of_key(&rt, REPOSITORIES_EMPTY_KEY),
        "Recent repositories are turned off in Settings."
    );
    rt.update(|s, _| s.open_repository(app.clone()));
    frames(&mut rt);
    assert!(rt.state.workspace.is_some());
    assert!(!list_file.exists());
    drop(rt);

    // A start with the setting off reads nothing and deletes any leftover list file.
    glintdiff_core::recent::RecentRepositories::record(&list_file, &app, chrono::Utc::now())
        .unwrap();
    let state = home_app(home.path());
    assert!(!state.app_config.ui.remember_recent_repositories);
    assert!(state.recent_repositories().is_empty());
    assert!(!list_file.exists());

    // Turned on again, the repository that is open is the first to be remembered.
    let mut state = window_app(home.path(), &app);
    assert!(!list_file.exists());
    state.open_settings();
    assert!(state.change_setting(
        glintdiff_core::settings_changes::SettingId::RememberRecent,
        |c| {
            c.ui.remember_recent_repositories = true;
        }
    ));
    assert_eq!(stored_recents(home.path()), [app]);

    // A state that was not asked to keep a list (a headless render) keeps none.
    let quiet_home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let state = AppState::from_config_at(
        fx.config.clone(),
        &scratch_home_paths(quiet_home.path()),
        false,
    );
    assert!(state.workspace.is_some());
    assert!(!state.remembers_repositories());
    assert!(
        !scratch_home_paths(quiet_home.path())
            .recent_file()
            .unwrap()
            .exists()
    );
}

/// `count` worktrees of `repository` beside it, each on a branch of its own.
fn worktrees_beside(repository: &Path, count: usize) -> Vec<std::path::PathBuf> {
    (1..=count)
        .map(|n| {
            let name = repository.file_name().unwrap().to_string_lossy();
            let path = repository.with_file_name(format!("{name}-wt{n}"));
            let branch = format!("fix/part-{n}");
            let args = ["worktree", "add", "-b", &branch, path.to_str().unwrap()];
            git(repository, &args);
            canonical(&path)
        })
        .collect()
}

/// Puts `paths` in the list of the window whose home directory is `home`, the last one first.
fn record_opened(home: &Path, paths: &[&Path]) {
    let file = scratch_home_paths(home)
        .recent_file()
        .unwrap()
        .to_path_buf();
    for path in paths {
        glintdiff_core::recent::RecentRepositories::record(&file, path, chrono::Utc::now())
            .unwrap();
    }
}

#[test]
fn a_repository_is_listed_once_while_its_folders_are_being_looked_at() {
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(repos.path(), "example-app", "fix/app", APP_FILE, None);
    let linked = worktrees_beside(&app, 1).remove(0);
    let app = canonical(&app);
    for order in [[&linked, &app], [&app, &linked]] {
        for first_seen in [&linked, &app] {
            let mut state = AppState::from_config(create_fixture().config, false);
            state.no_repository_scene();
            let opened_at = state.clock.now();
            state.list_repositories(order.map(|path| glintdiff_core::recent::RecentRepository {
                path: path.clone(),
                opened_at,
            }));
            let mut rt = window_runtime(state);
            settle(&mut rt);
            assert_eq!(rt.state.repositories.listed().len(), 2);
            for seen in [first_seen, order[0], order[1]] {
                let glance = glintdiff_core::recent::glance(seen);
                rt.update(|s, _| s.repository_glanced(seen.clone(), glance));
                settle(&mut rt);
                assert!(rt.duplicate_keys().is_empty(), "{:?}", rt.duplicate_keys());
                let listed = rt.state.repositories.listed();
                assert_eq!(listed.len(), 1);
                assert_eq!(listed[0].path, app);
                assert_eq!(listed[0].entries, order.map(Clone::clone));
            }
        }
    }
}

#[test]
fn a_locked_worktree_whose_folder_is_gone_says_so() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(repos.path(), "example-app", "fix/app", APP_FILE, None);
    let gone = worktrees_beside(&app, 1).remove(0);
    let folder = gone.to_str().unwrap();
    git(
        &app,
        &["worktree", "lock", "--reason", "external disk", folder],
    );
    std::fs::remove_dir_all(&gone).unwrap();
    record_opened(home.path(), &[&app]);
    let rt = polled_window(home_app(home.path()));
    let texts = frame_texts(&rt);
    assert!(texts.iter().any(|t| t == "the folder is gone"), "{texts:?}");
    assert!(!texts.iter().any(|t| t == "cannot be read"), "{texts:?}");
    assert_eq!(
        rt.state.repositories.uncommitted(&gone),
        None,
        "nothing is counted in it"
    );
}

#[test]
fn a_bare_repository_is_listed_opened_and_removed_through_its_worktree() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(repos.path(), "example-app", "fix/app", APP_FILE, None);
    let bare = repos.path().join("platform.git");
    let (from, to) = (app.to_str().unwrap(), bare.to_str().unwrap());
    git(repos.path(), &["clone", "--bare", from, to]);
    let linked = worktrees_beside(&bare, 1).remove(0);
    record_opened(home.path(), &[&linked]);

    let mut rt = polled_window(home_app(home.path()));
    let listed = rt.state.repositories.listed();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "platform");
    assert!(rt.find(&worktree_key(&linked)).is_some());
    assert_eq!(text_of_key(&rt, &uncommitted_key(&linked)), "clean");

    // The cursor is on the one worktree there is to open.
    window_key(&mut rt, Key::Enter, plain());
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(linked.clone()));
    window_key(&mut rt, Key::Text("Q".into()), shift());
    frames(&mut rt);
    window_key(&mut rt, Key::Text("x".into()), plain());
    frames(&mut rt);
    assert!(rt.state.repositories.listed().is_empty());
    assert!(stored_recents(home.path()).is_empty());
    assert!(linked.is_dir() && bare.is_dir());
}

#[test]
fn x_takes_a_repository_out_with_every_worktree_it_was_opened_at() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(repos.path(), "example-app", "fix/app", APP_FILE, None);
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "fix/platform",
        PLATFORM_FILE,
        None,
    );
    let linked = worktrees_beside(&app, 2);
    record_opened(home.path(), &[&app, &platform, &linked[0], &linked[1]]);

    let mut rt = polled_window(home_app(home.path()));
    assert_eq!(rt.state.repositories.listed().len(), 2);
    assert_eq!(rt.state.repositories.listed()[0].entries.len(), 3);
    // Whichever of its worktrees the cursor is on: it starts on the one opened last.
    window_key(&mut rt, Key::Text("k".into()), plain());
    let on = rt.state.repositories.cursor_folder().map(Path::to_path_buf);
    assert_eq!(on, Some(linked[0].clone()));
    window_key(&mut rt, Key::Text("x".into()), plain());
    frames(&mut rt);
    let listed = rt.state.repositories.listed();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "platform");
    assert_eq!(stored_recents(home.path()), [platform]);
    assert!(app.is_dir() && linked.iter().all(|path| path.is_dir()));
}

#[test]
fn a_folder_dropped_on_home_opens_and_home_closes() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(repos.path(), "example-app", "fix/app", APP_FILE, None);
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "fix/platform",
        PLATFORM_FILE,
        None,
    );
    let mut rt = polled_window(window_app(home.path(), &app));
    window_key(&mut rt, Key::Text("Q".into()), shift());
    frames(&mut rt);
    assert!(rt.state.shows_home());
    let [x, y, w, h] = rect_of_key(&rt, HOME_KEY);
    rt.drop_files(vec![platform.clone()], Some((x + w / 2.0, y + h / 2.0)));
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&platform)));
    assert!(!rt.state.shows_home());
    assert!(rt.find(HOME_KEY).is_none());
}
