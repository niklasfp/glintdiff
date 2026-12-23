//! All files beside the review: a changed file opens as its diff there, a file the review does
//! not change says so, and from both one press leads back to where the review was left.

use super::code::*;
use super::commits::WayBack;
use super::open_items::reading;
use super::*;
use crate::code_ui::REVIEW_LINE_KEY;
use crate::commits_ui::BACK_TO_REVIEW_KEY;
use crate::frame_ui::WindowTab;

/// All files after a press on the row of `path`.
fn open_in_tree(rt: &mut Runtime<AppState>, path: &'static str) {
    text_key(rt, "4");
    settle(rt);
    click(rt, &format!("tree-file-{path}"));
    settle(rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    assert_eq!(rt.state.shown_path(), Some(path));
}

/// Puts the cursor of the diff on the line the branch changed. (A jump would open the text of
/// the file: on All files it leads into that.)
fn cursor_on_changed_line(rt: &mut Runtime<AppState>) {
    let text = &rt.state.focused.as_ref().unwrap().blobs.new_text;
    let at = text.lines().position(|line| line.contains("LINE_200:"));
    let line = at.unwrap() as u32 + 1;
    rt.update(move |s, _| s.active_diff_cursor = Some((DiffSide::New, line, None)));
    settle(rt);
}

#[test]
fn a_changed_file_opens_as_its_diff_and_switches_to_its_text() {
    let fx = versions_fixture();
    let mut rt = changes_on(&fx, 200);
    open_in_tree(&mut rt, PARSER);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Diff);
    assert!(drawn_text(&rt).contains("Changed in this review"));
    // Which file is next is a question of the review's own list.
    assert!(!drawn_text(&rt).contains("Next to review"));

    click(&mut rt, "btn-view-source");
    settle(&mut rt);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Source);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    click(&mut rt, "btn-view-diff");
    settle(&mut rt);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Diff);

    // The diff is the place of its side as well.
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    cursor_on_changed_line(&mut rt);
    let left = reading(&rt);
    is_on(&rt, 200, "in the diff");
    assert_eq!(rt.state.main_view_mode, MainViewMode::Diff);
    for key in ["1", "4", "3", "4", "2", "4"] {
        text_key(&mut rt, key);
        settle(&mut rt);
    }
    assert_eq!(reading(&rt), left);

    // The commits of a file are above its text, which takes the place of the diff.
    text_key(&mut rt, "H");
    settle(&mut rt);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Source);
    assert!(rt.state.file_time_open());
    assert_eq!(rt.state.shown_path(), Some(PARSER));
    // One thing after the other: the commits, then the side.
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    assert!(!rt.state.file_time_open());
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
}

#[test]
fn the_diff_on_all_files_takes_marks_and_comments_and_the_text_takes_no_comment() {
    let fx = versions_fixture();
    let mut rt = changes_on(&fx, 200);
    open_in_tree(&mut rt, PARSER);
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    cursor_on_changed_line(&mut rt);
    text_key(&mut rt, "c");
    settle(&mut rt);
    assert!(rt.state.composer_open, "{:?}", rt.state.status_message);
    rt.update(|s, _| s.composer_body = rune::TextEdit::new("Why zero?"));
    rt.update(|s, _| s.submit_composer());
    settle(&mut rt);
    let comments = &rt.state.all_comments;
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].path.as_deref(), Some(PARSER));
    text_key(&mut rt, "v");
    settle(&mut rt);
    assert_eq!(rt.state.summary.reviewed_files, 1);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Diff);

    text_key(&mut rt, "o");
    settle(&mut rt);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Source);
    text_key(&mut rt, "c");
    settle(&mut rt);
    assert!(!rt.state.composer_open);
    assert!(rt.state.status_message.is_some());
}

#[test]
fn a_file_outside_the_review_says_so_and_one_press_leads_back() {
    let fx = versions_fixture();
    let ways: [(&str, WayBack); 4] = [
        ("Esc", |rt| press(rt, Key::Escape, plain())),
        ("the button", |rt| click(rt, BACK_TO_REVIEW_KEY)),
        ("2", |rt| text_key(rt, "2")),
        ("\\", |rt| text_key(rt, "\\")),
    ];
    let mut rt = changes_on(&fx, 200);
    let [x, y] = rect_center(element_rect(&rt, crate::preview::DIFF_SCROLL_KEY));
    rt.wheel(x, y, -30.0);
    settle(&mut rt);
    let left = reading(&rt);
    let target = rt.state.config.target.clone();
    for (way, go_back) in ways {
        // As a definition, a use or a link leads there.
        rt.update(|s, tx| {
            s.navigate_to_target(USER.to_string(), 2, DiffSide::New, true, Some(tx));
        });
        settle(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Code, "{way}");
        assert_eq!(rt.state.shown_path(), Some(USER), "{way}");
        assert_eq!(rt.state.cursor_line(), Some((DiffSide::New, 2)), "{way}");
        assert_eq!(rt.state.focused_pane(), FocusPane::Diff, "{way}");
        let drawn = drawn_text(&rt);
        assert!(drawn.contains("Not part of this review"), "{way}: {drawn}");
        go_back(&mut rt);
        settle(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Changes, "{way}");
        assert_eq!(reading(&rt), left, "{way}");
        assert_eq!(rt.state.config.target, target, "{way}");
    }
    // The jump history leads to the line as well.
    rt.update(|s, _| s.open_repo_file(USER, false));
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    press(&mut rt, Key::Text("o".into()), ctrl());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    is_on(&rt, 200, "back by the jump history");
}

#[test]
fn a_repository_without_changes_names_no_review_over_its_files() {
    let fx = versions_fixture();
    let git = |args: &[&str]| {
        let done = Command::new("git")
            .args(args)
            .current_dir(&fx.config.repo_path)
            .output()
            .unwrap();
        assert!(done.status.success(), "git {args:?}");
    };
    git(&["checkout", "-q", "-f", "main"]);
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    assert!(rt.state.entries.is_empty());
    open_in_tree(&mut rt, USER);
    assert!(rt.find(REVIEW_LINE_KEY).is_none());
    assert!(rt.find(BACK_TO_REVIEW_KEY).is_none());
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
}

#[test]
fn a_line_of_a_commit_leads_to_that_line_of_the_review() {
    let fx = versions_fixture();
    let mut rt = changes_on(&fx, 250);
    // Under the name and with the lines the file had then.
    text_key(&mut rt, "3");
    settle(&mut rt);
    let commits = rt.state.workspace.as_ref().unwrap().context.commits.clone();
    let renames = commits
        .iter()
        .find(|commit| commit.summary.starts_with("Rename the scanner"))
        .expect("a commit of the review");
    let oid = renames.oid.clone();
    rt.update(move |s, _| s.show_commit(oid, None));
    settle(&mut rt);
    assert_eq!(rt.state.commit_file_shown(), Some(PARSER));
    let text = rt.state.focused.as_ref().unwrap().blobs.new_text.clone();
    let line = text.lines().position(|l| l == "// Between 3").unwrap() as u32 + 1;
    rt.update(move |s, _| s.active_diff_cursor = Some((DiffSide::New, line, None)));
    settle(&mut rt);
    text_key(&mut rt, "\\");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Diff);
    assert_eq!(line_text(&rt.state), "// Between 3");
    assert_ne!(
        rt.state.cursor_line().unwrap().1,
        line,
        "it stands elsewhere now"
    );
    press(&mut rt, Key::Text("o".into()), ctrl());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
    assert_eq!(rt.state.cursor_line().unwrap().1, line);
}

#[test]
fn a_definition_leads_out_of_a_commit_and_out_of_the_review_and_back() {
    let fx = versions_fixture();
    let mut rt = changes_on(&fx, 250);
    // The oldest commit has both files under the names they had then.
    let oldest = std::process::Command::new("git")
        .args(["rev-list", "--max-parents=0", "HEAD"])
        .current_dir(&fx.config.repo_path)
        .output()
        .unwrap();
    let oldest = String::from_utf8(oldest.stdout).unwrap().trim().to_string();
    rt.update(move |s, _| s.show_commit(oldest, Some(USER.to_string())));
    settle(&mut rt);
    assert_eq!(rt.state.commit_file_shown(), Some(USER));
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::New, 2, Some(5))));
    rt.update(|s, tx| s.trigger_code_nav(2, Some(5), DiffSide::New, false, Some(tx)));
    settle(&mut rt);
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert_eq!(rt.state.tab(), WindowTab::Code, "{said}");
    assert_eq!(rt.state.shown_path(), Some(PARSER));
    is_on(&rt, 250, "the definition as it is now");
    press(&mut rt, Key::Text("o".into()), ctrl());
    settle(&mut rt);
    assert_eq!(rt.state.commit_file_shown(), Some(USER));
    assert_eq!(rt.state.cursor_line(), Some((DiffSide::New, 2)));
}
