//! The window's frame: the tabs and what each keeps, `\` between Changes and Code, and the
//! frame in a narrow window and from the keyboard.

use super::*;
use crate::frame_ui::WindowTab;
use crate::preview::{DIFF_SCROLL_KEY, SOURCE_SCROLL_KEY};
use crate::{NavFilter, NavViewMode};

const QUIET: &str = "src/quiet.rs";
const GONE: &str = "src/gone.rs";

/// A branch that takes three lines out of a long file (its lines 100 to 102), changes another
/// (the old line 200) and deletes a file, beside a long file it leaves alone.
fn crossing_fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=Reviewer"])
            .args(["-c", "user.email=reviewer@example.com"])
            .args(args)
            .current_dir(&repo)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}");
    };
    let line = |i: u32| format!("pub const LINE_{i}: u32 = {i};\n");
    let long: String = (1..=400).map(line).collect();
    let changed: String = (1..=400)
        .filter(|i| !(100..=102).contains(i))
        .map(|i| {
            if i == 200 {
                "pub const CHANGED: u32 = 0;\n".to_string()
            } else {
                line(i)
            }
        })
        .collect();
    git(&["init", "-b", "main"]);
    std::fs::write(repo.join(PRICING), &long).unwrap();
    std::fs::write(repo.join(QUIET), &long).unwrap();
    std::fs::write(repo.join(GONE), "pub fn gone() {}\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);
    git(&["checkout", "-b", "feat/crossing"]);
    std::fs::write(repo.join(PRICING), changed).unwrap();
    std::fs::remove_file(repo.join(GONE)).unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "feat: cross"]);
    Fixture {
        _dir: dir,
        config: GuiConfig {
            repo_path: repo,
            cli_base: None,
            target: DiffTarget::BranchAndWorkingTree,
            cli_theme: Some("auto".into()),
            open_pr: None,
            view: WorkspaceView::Review,
        },
    }
}

/// A window on `path` of the crossing fixture in Changes, its cursor on `line` of `side` and
/// the pane scrolled a little past where that left it.
fn changes_at(fx: &Fixture, path: &'static str, side: DiffSide, line: u32) -> Runtime<AppState> {
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    rt.update(move |s, tx| s.navigate_to_target(path.into(), line, side, false, Some(tx)));
    settle(&mut rt);
    let [x, y] = rect_center(element_rect(&rt, DIFF_SCROLL_KEY));
    rt.wheel(x, y, 23.0);
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.cursor_line(), Some((side, line)));
    rt
}

type Reading = (String, Option<(DiffSide, u32)>, Option<(String, f64)>);

fn reading(rt: &Runtime<AppState>) -> Reading {
    let place = rt.state.main_place().expect("a file is in the pane");
    (place.path.clone(), rt.state.cursor_line(), place.top)
}

/// Presses `\` and checks where it leads: the tab, the file and the line, with the line in the
/// pane.
fn cross(rt: &mut Runtime<AppState>, tab: WindowTab, path: &str, line: u32) {
    text_key(rt, "\\");
    settle(rt);
    assert_eq!(rt.state.tab(), tab);
    assert_eq!(rt.state.shown_path(), Some(path));
    assert_eq!(rt.state.cursor_line().map(|(_, line)| line), Some(line));
    let (scroll, row) = match rt.state.main_view_mode {
        MainViewMode::Source => (SOURCE_SCROLL_KEY, rt.state.source_line_key(line)),
        MainViewMode::Diff => (DIFF_SCROLL_KEY, rt.state.diff_line_key(DiffSide::New, line)),
    };
    let [_, top, _, height] = element_rect(rt, scroll);
    let [_, y, _, _] = element_rect(rt, &row);
    assert!(
        y >= top - 1.0 && y < top + height,
        "line {line} is out of view"
    );
}

#[test]
fn backslash_keeps_the_line_of_a_changed_file_and_goes_back_to_the_same_place() {
    let fx = crossing_fixture();
    // The old line 200 is line 197 now.
    let mut rt = changes_at(&fx, PRICING, DiffSide::New, 197);
    let before = reading(&rt);
    cross(&mut rt, WindowTab::Code, PRICING, 197);
    cross(&mut rt, WindowTab::Changes, PRICING, 197);
    assert_eq!(reading(&rt), before);

    // Once the reader has moved, `\` goes to where they are now, also to a line the diff had
    // left out.
    cross(&mut rt, WindowTab::Code, PRICING, 197);
    rt.update(|s, tx| s.navigate_to_target(PRICING.into(), 320, DiffSide::New, true, Some(tx)));
    settle(&mut rt);
    cross(&mut rt, WindowTab::Changes, PRICING, 320);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Diff);
}

#[test]
fn backslash_from_a_deleted_line_goes_to_what_took_its_place_and_back() {
    let fx = crossing_fixture();
    let mut rt = changes_at(&fx, PRICING, DiffSide::Old, 101);
    let before = reading(&rt);
    // Lines 100 to 102 are gone: the old line 103 stands at 100.
    cross(&mut rt, WindowTab::Code, PRICING, 100);
    text_key(&mut rt, "\\");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(reading(&rt), before, "back on the deleted line");
}

#[test]
fn backslash_from_a_file_the_review_does_not_change_goes_back_to_the_review() {
    let fx = crossing_fixture();
    let mut rt = changes_at(&fx, PRICING, DiffSide::New, 197);
    let review = reading(&rt);
    text_key(&mut rt, "4");
    settle(&mut rt);
    rt.update(|s, tx| s.navigate_to_target(QUIET.into(), 250, DiffSide::New, true, Some(tx)));
    settle(&mut rt);
    let before = reading(&rt);
    // The review has nothing to show of it: it shows what it was left at, and says so.
    text_key(&mut rt, "\\");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(reading(&rt), review);
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.contains("not part of this review"), "{said}");
    text_key(&mut rt, "4");
    settle(&mut rt);
    assert_eq!(reading(&rt), before);
}

#[test]
fn backslash_on_a_deleted_file_stays_and_says_why() {
    let fx = crossing_fixture();
    let mut rt = changes_at(&fx, GONE, DiffSide::Old, 1);
    text_key(&mut rt, "\\");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some(GONE));
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.contains("was deleted"), "{said}");
}

#[test]
fn each_tab_keeps_its_own_file_line_and_scroll_position() {
    let fx = crossing_fixture();
    let mut rt = changes_at(&fx, PRICING, DiffSide::New, 197);
    let changes = reading(&rt);
    text_key(&mut rt, "4");
    settle(&mut rt);
    rt.update(|s, tx| s.navigate_to_target(QUIET.into(), 300, DiffSide::New, true, Some(tx)));
    settle(&mut rt);
    let [x, y] = rect_center(element_rect(&rt, SOURCE_SCROLL_KEY));
    rt.wheel(x, y, -41.0);
    settle(&mut rt);
    let code = reading(&rt);
    for others in [["1", "3"], ["3", "1"]] {
        for (digit, place) in [("2", &changes), ("4", &code)] {
            for other in others {
                text_key(&mut rt, other);
                settle(&mut rt);
            }
            text_key(&mut rt, digit);
            settle(&mut rt);
            assert_eq!(&reading(&rt), place, "{digit} after {others:?}");
        }
    }
}

#[test]
fn a_narrow_window_keeps_every_button_of_the_file_whole() {
    let fx = crossing_fixture();
    let mut rt = Runtime::new(
        AppState::from_config(fx.config.clone(), false),
        view,
        (760.0, 700.0),
        Env::new(true, 2.0),
    );
    rt.on_key = Some(handle_key);
    rt.frame(0.0);
    rt.update(|s, _| s.select_file(PRICING));
    settle(&mut rt);
    for (tab, header) in [("2", "diff-file-header"), ("\\", "source-file-header")] {
        text_key(&mut rt, tab);
        settle(&mut rt);
        // With the list beside the file, and with the side panel in its place.
        for panel in [false, true] {
            rt.update(|s, _| s.inspector_open = panel);
            settle(&mut rt);
            let [x, y, w, h] = element_rect(&rt, header);
            let buttons: Vec<_> = rt
                .elements()
                .into_iter()
                .filter(|e| e.role == "button" && e.key.is_some())
                .filter(|e| {
                    e.rect[1] >= y && e.rect[1] < y + h && e.rect[0] >= x && e.rect[0] < x + w
                })
                .collect();
            assert!(buttons.len() >= 2, "{header}: {}", buttons.len());
            for button in buttons {
                assert!(
                    (button.visible[2] - button.rect[2]).abs() < 0.6
                        && button.rect[0] + button.rect[2] <= x + w + 0.6,
                    "{header}, panel {panel}: {:?} is cut to {:?} of {:?}",
                    button.key,
                    button.visible,
                    button.rect
                );
            }
        }
    }
}

#[test]
fn a_narrow_window_folds_the_file_list_and_b_brings_it_back() {
    let fx = crossing_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = true;
    let mut rt = Runtime::new(state, view, (760.0, 700.0), Env::new(true, 2.0));
    rt.on_key = Some(handle_key);
    rt.frame(0.0);
    settle(&mut rt);
    let shown = |rt: &Runtime<AppState>| {
        let panes = rt.state.panes();
        (panes.list.is_some(), panes.panel.is_some())
    };
    assert_eq!(shown(&rt), (false, true));
    text_key(&mut rt, "b");
    settle(&mut rt);
    assert_eq!(shown(&rt), (true, false));
    text_key(&mut rt, "b");
    settle(&mut rt);
    assert_eq!(shown(&rt), (false, true));
}

#[test]
fn a_narrow_window_wraps_the_message_of_a_commit() {
    let (_fx, mut state) = commits_inspector_state();
    let mut detail = state.history.inspector.take().expect("a commit").detail;
    detail.message = format!(
        "feat: cross\n\nshort\n{}",
        "a long line of words ".repeat(8)
    );
    state.history.inspector = Some(crate::history_ui::CommitInspector::new(detail));
    let mut rt = Runtime::new(state, view, (760.0, 700.0), Env::new(true, 2.0));
    rt.on_key = Some(handle_key);
    rt.frame(0.0);
    settle(&mut rt);
    let rows = &rt.state.history.inspector.as_ref().expect("a commit").rows;
    let height = |starts: &str| {
        let index = rows
            .iter()
            .position(|row| {
                matches!(row, crate::history_ui::InspectorRow::Text(text) if text.starts_with(starts))
            })
            .expect("a line of the message");
        element_rect(&rt, &format!("commit-line-{index}"))[3]
    };
    let (short, long) = (height("short"), height("a long line"));
    assert!(long > short * 1.8, "{long} beside {short}");
}

#[test]
fn the_tabs_and_the_strip_have_names_roles_and_a_press_from_the_keyboard() {
    let fx = crossing_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.sample_items_for_scene();
    let mut rt = window_runtime(state);
    settle(&mut rt);
    for tab in WindowTab::ALL {
        let (role, name, _) = accessible(&rt, tab.key());
        assert_eq!(role, "tab");
        assert!(name.contains(tab.label()), "{name}");
    }
    let mut keys = vec![
        "btn-home".to_string(),
        "btn-settings".to_string(),
        "titlebar-name".to_string(),
    ];
    keys.extend(
        rt.state
            .open_items
            .items()
            .iter()
            .map(|item| crate::strip_ui::open_item_key(item.id)),
    );
    for key in keys {
        let (role, name, _) = accessible(&rt, &key);
        assert_eq!(role, "button", "{key}");
        assert!(!name.trim().is_empty(), "{key} has no name");
    }

    // Each takes the keyboard, and Enter presses it.
    let code = crate::frame_ui::CODE_TAB_KEY;
    for (key, tab) in [
        (WindowTab::History.key(), WindowTab::History),
        (WindowTab::Code.key(), WindowTab::Code),
        (WindowTab::Overview.key(), WindowTab::Overview),
        // The tab opens the side it was left on.
        (code, WindowTab::Code),
        (WindowTab::Changes.key(), WindowTab::Changes),
        (WindowTab::Overview.key(), WindowTab::Overview),
        (code, WindowTab::Changes),
    ] {
        rt.update(move |_, tx| tx.focus_when_shown(key, true));
        frames(&mut rt);
        assert_eq!(focused_element_path(&rt), element_path(&rt, key), "{key}");
        window_key(&mut rt, Key::Enter, plain());
        settle(&mut rt);
        assert_eq!(rt.state.tab(), tab, "{key}");
    }
    // The arrows go through the sides.
    rt.update(|_, tx| tx.focus_when_shown(WindowTab::Changes.key(), true));
    frames(&mut rt);
    window_key(&mut rt, Key::Right, plain());
    assert_eq!(
        focused_element_path(&rt),
        element_path(&rt, WindowTab::History.key())
    );
    rt.update(|_, tx| tx.focus_when_shown("btn-home", true));
    frames(&mut rt);
    window_key(&mut rt, Key::Enter, plain());
    assert!(rt.state.home.open);
}

/// Adds a commit whose message has 120 lines to the branch that is checked out.
pub(super) fn commit_with_long_message(repo: &Path) {
    let message: String = (1..=120).map(|i| format!("Line {i} of it.\n")).collect();
    let out = Command::new("git")
        .args(["-c", "user.name=Reviewer"])
        .args(["-c", "user.email=reviewer@example.com"])
        .args([
            "commit",
            "--allow-empty",
            "-m",
            "docs: explain",
            "-m",
            &message,
        ])
        .current_dir(repo)
        .output()
        .expect("git");
    assert!(out.status.success());
}

/// How far down the Overview is.
pub(super) fn overview_offset(rt: &Runtime<AppState>) -> f32 {
    rt.state.frame.overview_scroll.get().offset[1]
}

/// The open commit: the row of its cursor, and where that row is drawn.
pub(super) fn commit_reading(rt: &Runtime<AppState>) -> (usize, f32) {
    let cursor = rt
        .state
        .history
        .inspector
        .as_ref()
        .expect("a commit")
        .cursor;
    let key = format!("commit-line-{cursor}");
    assert!(rt.find(&key).is_some(), "row {cursor} is not in the pane");
    (cursor, element_rect(rt, &key)[1])
}

/// Reads the message of the newest commit down to its row 80, scrolled a little past.
pub(super) fn read_long_commit(rt: &mut Runtime<AppState>) -> (usize, f32) {
    text_key(rt, "3");
    settle(rt);
    text_key(rt, "i");
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    for _ in 0..80 {
        text_key(rt, "j");
    }
    settle(rt);
    let pane = element_rect(rt, crate::history_ui::COMMIT_SCROLL_KEY);
    let [x, y] = rect_center(pane);
    rt.wheel(x, y, -37.0);
    settle(rt);
    let reading = commit_reading(rt);
    assert_eq!(reading.0, 80);
    reading
}

#[test]
fn the_overview_and_an_open_commit_keep_their_scroll_position() {
    let fx = crossing_fixture();
    commit_with_long_message(&fx.config.repo_path);
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    // Only icons in the strip: the Overview has room to show the description whole.
    rt.update(|s, _| s.set_strip_for_scene(false));
    settle(&mut rt);
    let commit = read_long_commit(&mut rt);
    let mut context = rt.state.external.clone();
    context.pull_request = Some(glintdiff_core::providers::PullRequestInfo {
        number: 7,
        body: (1..=200).map(|i| format!("Paragraph {i}.\n\n")).collect(),
        ..Default::default()
    });
    rt.update(|s, _| s.set_external(context));
    text_key(&mut rt, "1");
    settle(&mut rt);
    let [x, y] = rect_center(element_rect(&rt, crate::focus_ui::OVERVIEW_SCROLL_KEY));
    rt.wheel(x, y, -900.0);
    settle(&mut rt);
    let overview = overview_offset(&rt);
    assert!(overview > 800.0, "{overview}");
    for others in ["2", "4", "Q"] {
        for (digit, tab) in [("1", WindowTab::Overview), ("3", WindowTab::History)] {
            text_key(&mut rt, digit);
            settle(&mut rt);
            // Home covers the tab, and `Esc` goes back to it.
            text_key(&mut rt, others);
            settle(&mut rt);
            if others == "Q" {
                press(&mut rt, Key::Escape, plain());
            } else {
                text_key(&mut rt, digit);
            }
            settle(&mut rt);
            assert_eq!(rt.state.tab(), tab);
            match tab {
                WindowTab::Overview => assert_eq!(overview_offset(&rt), overview, "{others}"),
                _ => assert_eq!(commit_reading(&rt), commit, "{others}"),
            }
        }
    }
    // Another commit starts at its top.
    let parent = rt.state.history.inspector.as_ref().unwrap();
    let parent = parent.detail.parents[0].clone();
    rt.update(|s, _| s.press_commit(&parent));
    settle(&mut rt);
    assert!(rt.find("commit-line-0").is_some());
    assert_eq!(rt.state.history.inspector.as_ref().unwrap().cursor, 0);
}

#[test]
fn each_tab_keeps_the_pane_that_had_the_keyboard() {
    let fx = crossing_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    let show = |rt: &mut Runtime<AppState>, digit: &str| {
        text_key(rt, digit);
        settle(rt);
        rt.state.focused_pane()
    };
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    settle(&mut rt);
    for digit in ["1", "3", "4"] {
        show(&mut rt, digit);
        assert_eq!(show(&mut rt, "2"), FocusPane::Files, "after {digit}");
    }
    show(&mut rt, "4");
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    settle(&mut rt);
    assert_eq!(show(&mut rt, "2"), FocusPane::Files);
    assert_eq!(show(&mut rt, "4"), FocusPane::Diff);
    assert_eq!(
        show(&mut rt, "3"),
        FocusPane::Files,
        "Commits starts at the list"
    );
}

#[test]
fn a_field_left_with_its_tab_does_not_take_the_keyboard_from_another_one() {
    let fx = crossing_fixture();
    let mut rt = polled_window(with_an_assistant(fx.config.clone()));
    settle(&mut rt);
    // Code is left in its file list, with the assistant beside it.
    text_key(&mut rt, "4");
    rt.update(|s, tx| {
        s.show_inspector_tab(InspectorTab::Assistant);
        s.focus_pane(FocusPane::Files, tx);
    });
    settle(&mut rt);
    text_key(&mut rt, "2");
    rt.update(|s, tx| {
        s.show_inspector_tab(InspectorTab::Assistant);
        tx.focus_when_shown(crate::ASSISTANT_INPUT_KEY, false);
    });
    settle(&mut rt);
    text_key(&mut rt, "4");
    assert_eq!(rt.state.assistant_input.text, "4");
    // The pointer goes to a tab without a side panel, and the question box is gone.
    rt.update(|s, tx| s.show_tab(WindowTab::History, Some(tx)));
    settle(&mut rt);
    text_key(&mut rt, "4");
    settle(&mut rt);
    assert!(rt.find(crate::ASSISTANT_INPUT_KEY).is_some());
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    text_key(&mut rt, "1");
    assert_eq!(rt.state.tab(), WindowTab::Overview);
    assert_eq!(rt.state.assistant_input.text, "4");
}

/// A window on the changed file `path` of a branch that changes `src/a.rs` to `src/e.rs`.
fn five_files() -> (Fixture, Runtime<AppState>) {
    let fx = crossing_fixture();
    let repo = &fx.config.repo_path;
    for name in ["a", "b", "c", "d", "e"] {
        std::fs::write(repo.join(format!("src/{name}.rs")), "pub fn new() {}\n").unwrap();
    }
    for changed in [PRICING, GONE] {
        let out = Command::new("git")
            .args(["checkout", "main", "--", changed])
            .current_dir(repo)
            .output()
            .expect("git");
        assert!(out.status.success());
    }
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    (fx, rt)
}

#[test]
fn the_next_file_is_the_one_after_the_one_on_screen() {
    let (_fx, mut rt) = five_files();
    let open = |rt: &mut Runtime<AppState>, path: &'static str| {
        rt.update(move |s, _| s.select_file(path));
        settle(rt);
    };
    let next = |rt: &mut Runtime<AppState>| {
        text_key(rt, "]");
        settle(rt);
        rt.state.shown_path().unwrap_or_default().to_string()
    };
    open(&mut rt, "src/a.rs");
    assert_eq!(next(&mut rt), "src/b.rs");
    assert_eq!(next(&mut rt), "src/c.rs");

    // A file that is reviewed leaves the list: it goes on from the place it had there, in
    // every order of the list.
    for mode in [
        NavViewMode::TriageGroups,
        NavViewMode::DirectoryTree,
        NavViewMode::FlatChurn,
        NavViewMode::FlatPath,
        NavViewMode::FlatUnreviewed,
    ] {
        rt.update(move |s, _| {
            s.nav_mode = mode;
            s.nav_filter = NavFilter::UnreviewedOnly;
            s.nav_rows_changed();
        });
        open(&mut rt, "src/c.rs");
        text_key(&mut rt, "v");
        settle(&mut rt);
        assert_eq!(rt.state.shown_path(), Some("src/c.rs"));
        let rows = rt.state.nav_rows();
        assert!(
            (0..rows.len()).all(|i| rows.file_path(i, &rt.state.entries) != Some("src/c.rs")),
            "{mode:?}"
        );
        assert_eq!(next(&mut rt), "src/d.rs", "{mode:?}");
        open(&mut rt, "src/c.rs");
        text_key(&mut rt, "v");
        settle(&mut rt);
    }
    // From the last one it goes round to the first that is not reviewed. With nothing left it
    // says so.
    open(&mut rt, "src/e.rs");
    text_key(&mut rt, "v");
    settle(&mut rt);
    for path in ["src/a.rs", "src/b.rs", "src/c.rs", "src/d.rs"] {
        assert_eq!(next(&mut rt), path);
        text_key(&mut rt, "v");
        settle(&mut rt);
    }
    assert_eq!(next(&mut rt), "src/d.rs");
    let said = |rt: &Runtime<AppState>| rt.state.status_message.clone().unwrap_or_default();
    assert_eq!(said(&rt), "That was the last file of the list.");

    // Overview goes on with the changes, and Commits with the files of the open commit.
    text_key(&mut rt, "1");
    settle(&mut rt);
    text_key(&mut rt, "]");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    text_key(&mut rt, "3");
    settle(&mut rt);
    text_key(&mut rt, "]");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
    let files = &rt.state.history.inspector.as_ref().unwrap().detail.files;
    let second = files.get(1).map(|file| file.path.clone());
    assert!(second.is_some());
    assert_eq!(rt.state.shown_path().map(str::to_string), second);
    text_key(&mut rt, "]");
    settle(&mut rt);
    assert_eq!(said(&rt), "This is the last file of the commit.");
}

#[test]
fn a_file_of_code_that_is_gone_says_so() {
    let fx = crossing_fixture();
    let note = "src/note.txt";
    let on_disk = fx.config.repo_path.join(note);
    std::fs::write(&on_disk, "one\ntwo\n").unwrap();
    std::fs::write(fx.config.repo_path.join("src/empty.txt"), "").unwrap();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    text_key(&mut rt, "4");
    settle(&mut rt);
    rt.update(move |s, _| s.open_repo_file(note, true));
    settle(&mut rt);
    assert!(rt.find(crate::views::GONE_FILE_KEY).is_none());
    text_key(&mut rt, "2");
    settle(&mut rt);
    std::fs::remove_file(&on_disk).unwrap();
    rt.update(|s, _| s.reload_repo());
    settle(&mut rt);
    text_key(&mut rt, "4");
    settle(&mut rt);
    assert_eq!(rt.state.shown_path(), Some(note));
    let said = accessible(&rt, crate::views::GONE_FILE_KEY).1;
    assert!(said.contains(note) && said.contains("no longer"), "{said}");
    let shown: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(
        !shown.iter().any(|text| text.contains("0 lines")),
        "{shown:?}"
    );

    // A file with nothing in it is still a file, and one the review deletes is not.
    rt.update(|s, _| s.open_repo_file("src/empty.txt", true));
    settle(&mut rt);
    assert!(rt.find(crate::views::GONE_FILE_KEY).is_none());
    rt.update(|s, _| s.open_repo_file(QUIET, true));
    settle(&mut rt);
    text_key(&mut rt, "2");
    settle(&mut rt);
    std::fs::remove_file(fx.config.repo_path.join(QUIET)).unwrap();
    rt.update(|s, _| s.reload_repo());
    settle(&mut rt);
    text_key(&mut rt, "4");
    settle(&mut rt);
    let said = accessible(&rt, crate::views::GONE_FILE_KEY).1;
    assert!(said.contains(QUIET) && said.contains("no longer"), "{said}");
}

#[test]
fn the_symbol_scenes_show_the_symbols_beside_a_file_in_code() {
    let fx = create_fixture();
    for name in ["inspector", "symbols", "symbols-filter", "symbols-empty"] {
        let mut state = AppState::from_config(fx.config.clone(), false);
        scene_named(name)(&mut state);
        let rt = runtime(state, true);
        assert_eq!(rt.state.tab(), WindowTab::Code, "{name}");
        assert!(rt.state.outline_height().is_some(), "{name}");
        assert!(
            rt.find(crate::symbols_ui::SYMBOL_FILTER_INPUT_KEY)
                .is_some(),
            "{name}"
        );
    }
}
