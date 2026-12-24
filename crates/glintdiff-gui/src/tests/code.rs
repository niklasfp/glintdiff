//! The Code tab: a file through time, the search and the uses in its list, and what an older
//! version of a file refuses.

use glintdiff_core::refs::{VERSION_EDITOR_REFUSAL, VERSION_WRITE_REFUSAL};
use glintdiff_core::search::SearchEvent;

use super::open_items::{Reading, reading};
use super::*;
use crate::file_time::{TIME_NOW_KEY, TIME_ROW_KEY, TIME_STRIP_KEY, time_commit_key};
use crate::frame_ui::WindowTab;
use crate::preview::{DIFF_SCROLL_KEY, SOURCE_SCROLL_KEY};
use crate::search_ui::{CodeList, SEARCH_CLOSE_KEY, SEARCH_STATUS_KEY};

pub(super) const PARSER: &str = "src/parser.rs";
pub(super) const SCANNER: &str = "src/scanner.rs";
pub(super) const READER: &str = "src/reader.rs";
pub(super) const USER: &str = "src/user.rs";

/// The commits of [`PARSER`], newest first: subject and the path the file has there.
const VERSIONS: [(&str, &str); 6] = [
    ("Change one constant", PARSER),
    ("Rename the scanner to the parser", PARSER),
    ("Drop five constants", SCANNER),
    ("Give the scanner a header", SCANNER),
    ("Rename the reader to the scanner", SCANNER),
    ("Add the reader", READER),
];

/// A branch whose file was renamed twice, once on `main` and once in the review, and whose
/// lines stand elsewhere in every version: `LINE_<n>` is on another line in each. The working
/// tree has three more lines at its top that are not committed.
pub(super) fn versions_fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "commit.gpgsign=false", "-c", "user.name=Reviewer"])
            .args(["-c", "user.email=reviewer@example.com"])
            .args(args)
            .current_dir(&repo)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}");
    };
    let commit = |at: usize| {
        git(&["add", "-A"]);
        git(&["commit", "-m", VERSIONS[at].0]);
    };
    let write = |path: &str, lines: &[String]| {
        std::fs::write(repo.join(path), lines.join("\n") + "\n").unwrap();
    };
    let mut lines: Vec<String> = (1..=300)
        .map(|i| format!("pub const LINE_{i}: u32 = {i};"))
        .collect();
    git(&["init", "-b", "main"]);
    write(READER, &lines);
    std::fs::write(
        repo.join(USER),
        "pub fn sum() -> u32 {\n    LINE_250 + LINE_7\n}\n",
    )
    .unwrap();
    commit(5);
    git(&["mv", READER, SCANNER]);
    commit(4);
    lines.splice(0..0, (1..=10).map(|i| format!("// Header {i}")));
    write(SCANNER, &lines);
    commit(3);
    lines.drain(109..114);
    write(SCANNER, &lines);
    commit(2);
    git(&["checkout", "-b", "feat/parser"]);
    git(&["mv", SCANNER, PARSER]);
    lines.splice(50..50, (1..=4).map(|i| format!("// Between {i}")));
    write(PARSER, &lines);
    commit(1);
    let changed = lines.iter_mut().find(|line| line.contains("LINE_200:"));
    *changed.unwrap() = "pub const LINE_200: u32 = 0;".to_string();
    write(PARSER, &lines);
    commit(0);
    lines.splice(0..0, (1..=3).map(|i| format!("// Not committed {i}")));
    write(PARSER, &lines);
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

/// The text of the line the cursor is on, whatever its number in this version.
pub(super) fn line_text(s: &AppState) -> String {
    let (side, line) = s.cursor_line().expect("a cursor");
    let text = match (s.main_view_mode, side) {
        (MainViewMode::Source, _) => &s.source_view.as_ref().unwrap().blob.text,
        (MainViewMode::Diff, DiffSide::New) => &s.focused.as_ref().unwrap().blobs.new_text,
        (MainViewMode::Diff, DiffSide::Old) => &s.focused.as_ref().unwrap().blobs.old_text,
    };
    text.lines().nth(line as usize - 1).unwrap().to_string()
}

pub(super) fn is_on(rt: &Runtime<AppState>, constant: u32, when: &str) {
    let text = line_text(&rt.state);
    assert!(
        text.starts_with(&format!("pub const LINE_{constant}:")),
        "{when}: the cursor is on {text:?}"
    );
    let key = match rt.state.main_view_mode {
        MainViewMode::Source => rt.state.source_line_key(rt.state.cursor_line().unwrap().1),
        MainViewMode::Diff => {
            let (side, line) = rt.state.cursor_line().unwrap();
            rt.state.diff_line_key(side, line)
        }
    };
    let scroll = match rt.state.main_view_mode {
        MainViewMode::Source => SOURCE_SCROLL_KEY,
        MainViewMode::Diff => DIFF_SCROLL_KEY,
    };
    assert!(row_is_visible(rt, scroll, &key), "{when}: out of view");
}

/// Puts the cursor on the line of `LINE_<constant>` in the file in the pane.
pub(super) fn go_to(rt: &mut Runtime<AppState>, constant: u32) {
    let text = match rt.state.main_view_mode {
        MainViewMode::Source => &rt.state.source_view.as_ref().unwrap().blob.text,
        MainViewMode::Diff => &rt.state.focused.as_ref().unwrap().blobs.new_text,
    };
    let name = format!("LINE_{constant}:");
    let line = text.lines().position(|l| l.contains(&name)).unwrap() as u32 + 1;
    let from = rt.state.cursor_line().map_or(1, |(_, line)| line);
    let step = if line > from { "j" } else { "k" };
    if from.abs_diff(line) <= 12 {
        for _ in 0..from.abs_diff(line) {
            text_key(rt, step);
        }
        return;
    }
    let path = rt.state.shown_path().unwrap().to_string();
    rt.update(move |s, tx| s.navigate_to_target(path, line, DiffSide::New, false, Some(tx)));
    settle(rt);
}

/// A window in Changes on `LINE_<constant>` of the parser.
pub(super) fn changes_on(fx: &Fixture, constant: u32) -> Runtime<AppState> {
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    rt.update(|s, _| s.select_file(PARSER));
    settle(&mut rt);
    go_to(&mut rt, constant);
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    rt
}

/// The same line in Code.
pub(super) fn code_on(fx: &Fixture, constant: u32) -> Runtime<AppState> {
    let mut rt = changes_on(fx, constant);
    text_key(&mut rt, "\\");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    is_on(&rt, constant, "in Code");
    let [x, y] = rect_center(element_rect(&rt, SOURCE_SCROLL_KEY));
    rt.wheel(x, y, -40.0);
    settle(&mut rt);
    rt
}

pub(super) fn oids(s: &AppState) -> Vec<String> {
    let time = s.code.time.as_ref().expect("the history is open");
    let entries = &time.history.entries;
    entries.iter().map(|entry| entry.oid.clone()).collect()
}

pub(super) fn shows(rt: &Runtime<AppState>, version: usize) {
    let (subject, path) = VERSIONS[version];
    assert_eq!(rt.state.shown_path(), Some(path), "{subject}");
    assert_eq!(
        rt.state.source_rev.as_deref(),
        Some(oids(&rt.state)[version].as_str()),
        "{subject}"
    );
    let drawn = drawn_text(rt);
    assert!(drawn.contains(subject), "the strip names {subject}");
    assert!(drawn.contains("read-only"));
}

#[test]
fn a_line_stays_the_line_through_every_version_and_back() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    let before = reading(&rt);

    text_key(&mut rt, "H");
    settle(&mut rt);
    let subjects: Vec<String> = {
        let time = rt.state.code.time.as_ref().unwrap();
        let entries = time.history.entries.iter();
        entries.map(|entry| entry.subject.clone()).collect()
    };
    assert_eq!(subjects, VERSIONS.map(|(subject, _)| subject));
    assert_eq!(reading(&rt), before, "the row of commits moves nothing");

    let mut lines = std::collections::BTreeSet::new();
    for (version, (subject, _)) in VERSIONS.iter().enumerate() {
        text_key(&mut rt, "<");
        settle(&mut rt);
        shows(&rt, version);
        is_on(&rt, 250, subject);
        lines.insert(rt.state.cursor_line().unwrap().1);
    }
    assert!(
        lines.len() >= 4,
        "the line moves between versions: {lines:?}"
    );
    text_key(&mut rt, "<");
    settle(&mut rt);
    shows(&rt, 5);
    let said = rt.state.status_message.clone().unwrap();
    assert!(said.contains("oldest version"), "{said}");

    for version in (0..VERSIONS.len() - 1).rev() {
        text_key(&mut rt, ">");
        settle(&mut rt);
        shows(&rt, version);
        is_on(&rt, 250, "on the way back");
    }
    text_key(&mut rt, ">");
    settle(&mut rt);
    assert!(rt.state.source_rev.is_none());
    assert!(rt.state.file_time_open(), "the commits stay above the file");
    assert_eq!(reading(&rt), before, "exactly where the reader left it");
}

#[test]
fn changes_shows_the_line_that_was_read_in_an_older_version() {
    let fx = versions_fixture();
    let mut rt = changes_on(&fx, 250);
    let changes = reading(&rt);
    text_key(&mut rt, "\\");
    settle(&mut rt);
    text_key(&mut rt, "H");
    settle(&mut rt);
    for _ in 0..6 {
        text_key(&mut rt, "<");
        settle(&mut rt);
    }
    shows(&rt, 5);

    // Nothing moved: Changes is as it was left. And Code is still at that version.
    text_key(&mut rt, "\\");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(reading(&rt), changes);
    text_key(&mut rt, "\\");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    is_on(&rt, 250, "in Code again");

    // The reader goes on in the older version: Changes shows that line of the new one.
    let mut rt = code_on(&fx, 250);
    text_key(&mut rt, "H");
    settle(&mut rt);
    for _ in 0..6 {
        text_key(&mut rt, "<");
        settle(&mut rt);
    }
    go_to(&mut rt, 243);
    shows(&rt, 5);
    text_key(&mut rt, "\\");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some(PARSER));
    is_on(&rt, 243, "in Changes");
}

#[test]
fn a_tab_key_brings_the_older_version_back_at_its_line() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    text_key(&mut rt, "H");
    settle(&mut rt);
    for _ in 0..3 {
        text_key(&mut rt, "<");
        settle(&mut rt);
    }
    go_to(&mut rt, 245);
    let older = reading(&rt);
    let rev = rt.state.source_rev.clone();
    for tab in ["2", "1", "3", "2"] {
        text_key(&mut rt, tab);
        settle(&mut rt);
    }
    text_key(&mut rt, "4");
    settle(&mut rt);
    assert_eq!(reading(&rt), older);
    assert_eq!(rt.state.source_rev, rev);
    shows(&rt, 2);
}

#[test]
fn closing_the_history_returns_to_the_line() {
    let fx = versions_fixture();
    for close in ["H", "Esc", "button", "file-time-back"] {
        let mut rt = code_on(&fx, 250);
        let before = reading(&rt);
        click(&mut rt, "btn-source-history");
        settle(&mut rt);
        // A press on a commit of the row, and the reader looks around there.
        let oldest = time_commit_key(oids(&rt.state).last().unwrap());
        click_shown_in_row(&mut rt, &oldest);
        shows(&rt, 5);
        assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
        go_to(&mut rt, 30);
        is_on(&rt, 30, close);
        match close {
            "H" => text_key(&mut rt, "H"),
            "Esc" => press(&mut rt, Key::Escape, plain()),
            "button" => click(&mut rt, "btn-source-history"),
            key => click(&mut rt, key),
        }
        settle(&mut rt);
        assert!(!rt.state.file_time_open(), "{close}");
        assert!(rt.find(TIME_STRIP_KEY).is_none(), "{close}");
        assert!(rt.state.source_rev.is_none(), "{close}");
        assert_eq!(reading(&rt), before, "{close}");
    }
}

/// Brings a commit of the row into view and presses it.
pub(super) fn click_shown_in_row(rt: &mut Runtime<AppState>, key: &str) {
    let target = key.to_string();
    rt.update(move |_, tx| tx.scroll_into_view_in(TIME_ROW_KEY, target));
    settle(rt);
    click(rt, key);
    settle(rt);
}

#[test]
fn the_version_of_now_shows_the_line_the_reader_went_to() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    text_key(&mut rt, "H");
    settle(&mut rt);
    for _ in 0..4 {
        text_key(&mut rt, "<");
        settle(&mut rt);
    }
    go_to(&mut rt, 256);
    click_shown_in_row(&mut rt, TIME_NOW_KEY);
    assert!(rt.state.source_rev.is_none());
    assert_eq!(rt.state.shown_path(), Some(PARSER));
    is_on(&rt, 256, "now");
}

#[test]
fn the_lines_a_commit_changed_are_marked_in_its_version() {
    use glintdiff_core::workspace_view::SourceGutterChange;
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 200);
    text_key(&mut rt, "H");
    text_key(&mut rt, "<");
    settle(&mut rt);
    let marked = |s: &AppState| -> Vec<String> {
        let gutter = s.source_gutter.as_ref().expect("a gutter");
        let text = &s.source_view.as_ref().unwrap().blob.text;
        let lines = gutter.lines.iter().zip(text.lines());
        lines
            .filter(|(mark, _)| mark.change != SourceGutterChange::Unchanged)
            .map(|(_, line)| line.to_string())
            .collect()
    };
    assert_eq!(marked(&rt.state), ["pub const LINE_200: u32 = 0;"]);
    text_key(&mut rt, "<");
    settle(&mut rt);
    let between: Vec<String> = (1..=4).map(|i| format!("// Between {i}")).collect();
    assert_eq!(
        marked(&rt.state),
        between,
        "a rename marks only what it changed"
    );
}

#[test]
fn a_version_leads_to_its_commit_and_to_the_whole_repository_at_it() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    text_key(&mut rt, "g");
    text_key(&mut rt, "o");
    let said = rt.state.status_message.clone().unwrap();
    assert!(said.contains("as it is now"), "{said}");

    text_key(&mut rt, "H");
    settle(&mut rt);
    for _ in 0..3 {
        text_key(&mut rt, "<");
        settle(&mut rt);
    }
    let oid = oids(&rt.state)[2].clone();
    text_key(&mut rt, "g");
    text_key(&mut rt, "o");
    settle(&mut rt);
    let open = rt.state.history.inspector.as_ref().expect("the commit");
    assert_eq!(open.detail.oid, oid);
    assert_eq!(rt.state.tab(), WindowTab::History);
    let file = rt.state.commit_file_shown();
    assert_eq!(file, Some(SCANNER), "what it changed in the file");
    press(&mut rt, Key::Text("o".into()), ctrl());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    shows(&rt, 2);
    is_on(&rt, 250, "back from the commit");

    text_key(&mut rt, "g");
    text_key(&mut rt, "O");
    settle(&mut rt);
    let browsed = rt.state.browse_ref().expect("a commit is browsed");
    assert_eq!(browsed.rev, oid);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    assert_eq!(rt.state.shown_path(), Some(SCANNER));
    assert!(rt.state.source_rev.is_none(), "the tree is that commit's");
    is_on(&rt, 250, "browsing");
    assert!(!rt.state.repo_files.contains(&PARSER.to_string()));

    // One step back is the review as it was left: at that version of the file, on the same line.
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(rt.state.browse_ref().is_none());
    shows(&rt, 2);
    is_on(&rt, 250, "back in the review");
    // And the work itself has the line under the new name.
    text_key(&mut rt, "H");
    settle(&mut rt);
    assert_eq!(rt.state.shown_path(), Some(PARSER));
    is_on(&rt, 250, "back at the working tree");
}

#[test]
fn an_older_version_is_read_only_and_says_why() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    text_key(&mut rt, "H");
    text_key(&mut rt, "<");
    settle(&mut rt);
    shows(&rt, 0);
    assert!(rt.find("btn-source-editor").is_none());
    for key in ["c", "v", "x", "X", "e"] {
        rt.update(|s, _| s.status_message = None);
        text_key(&mut rt, key);
        settle(&mut rt);
        let said = rt.state.status_message.clone().unwrap_or_default();
        let expected = match key {
            "e" => VERSION_EDITOR_REFUSAL,
            _ => VERSION_WRITE_REFUSAL,
        };
        assert_eq!(said, expected, "{key}");
        assert!(!rt.state.composer_open, "{key}");
        assert!(rt.state.all_comments.is_empty(), "{key}");
        assert_eq!(rt.state.summary.reviewed_files, 0, "{key}");
    }
}

#[test]
fn the_older_version_and_the_search_come_back_with_their_item() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    let first = rt.state.open_items.items()[0].id;
    text_key(&mut rt, "H");
    for _ in 0..4 {
        text_key(&mut rt, "<");
        settle(&mut rt);
    }
    go_to(&mut rt, 246);
    let older = reading(&rt);
    search(&mut rt, "LINE_250");
    press(&mut rt, Key::Down, plain());
    press(&mut rt, Key::Down, plain());
    settle(&mut rt);
    let shown = reading(&rt);
    assert_eq!(shown.0, USER);

    // Back through the places: the older version, where it was read, and on to the match again.
    press(&mut rt, Key::Text("o".into()), ctrl());
    settle(&mut rt);
    assert_eq!(rt.state.shown_path(), Some(older.0.as_str()));
    assert!(rt.state.reads_old_version());
    is_on(&rt, 246, "after Ctrl-o");
    press(&mut rt, Key::Text("i".into()), ctrl());
    settle(&mut rt);
    assert_eq!(rt.state.shown_path(), Some(USER));

    // Another item, and back: the search is there with its matches, at the same one.
    rt.update(|s, _| {
        s.request_target_switch(DiffTarget::Range {
            base: "main".into(),
            head: "main".into(),
            name: None,
            part: Default::default(),
        })
    });
    settle(&mut rt);
    assert_ne!(active_id(&rt.state), first);
    assert!(rt.state.search.is_none(), "another review, another search");
    rt.update(|s, _| s.switch_to_item(first));
    settle(&mut rt);
    wait_until_found(&mut rt);
    assert_eq!(active_id(&rt.state), first);
    assert!(rt.state.search_list_shown());
    let search = rt.state.search.as_ref().unwrap();
    assert_eq!(search.selected_match().unwrap().path, USER);
    assert_eq!(reading(&rt), shown);
}

fn active_id(s: &AppState) -> u64 {
    super::open_items::active(s).id
}

#[test]
fn an_item_left_at_an_older_version_comes_back_to_it() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    let first = active_id(&rt.state);
    let now = reading(&rt);
    text_key(&mut rt, "H");
    for _ in 0..4 {
        text_key(&mut rt, "<");
        settle(&mut rt);
    }
    let older = reading(&rt);
    rt.update(|s, _| {
        s.request_target_switch(DiffTarget::Range {
            base: "main".into(),
            head: "main".into(),
            name: None,
            part: Default::default(),
        })
    });
    settle(&mut rt);
    assert_ne!(active_id(&rt.state), first);
    assert!(rt.state.code.time.is_none());
    rt.update(|s, _| s.switch_to_item(first));
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    assert_eq!(reading(&rt), older);
    shows(&rt, 3);
    text_key(&mut rt, "H");
    settle(&mut rt);
    assert_eq!(reading(&rt), now, "and from there back to the line");
}

#[test]
fn a_file_without_commits_says_so_and_another_file_takes_the_row_away() {
    let fx = versions_fixture();
    std::fs::write(fx.config.repo_path.join("src/new.rs"), "pub fn new() {}\n").unwrap();
    let mut rt = code_on(&fx, 250);
    rt.update(|s, _| s.open_repo_file("src/new.rs", true));
    settle(&mut rt);
    text_key(&mut rt, "H");
    settle(&mut rt);
    assert!(drawn_text(&rt).contains("No commit has this file yet."));
    rt.update(|s, _| s.open_repo_file(USER, true));
    settle(&mut rt);
    assert!(!rt.state.file_time_open(), "the row was of the other file");
}

/// A file that a hundred and thirty commits changed.
fn long_history_fixture() -> Fixture {
    use std::io::Write as _;
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git").args(args).current_dir(&repo).output();
        assert!(out.unwrap().status.success(), "git {args:?}");
    };
    git(&["init", "-b", "main"]);
    let mut import = Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(&repo)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut to = import.stdin.take().unwrap();
        for i in 1..=130 {
            let at = 1_700_000_000 + i * 3600;
            let text = format!("pub const VERSION: u32 = {i};\n");
            write!(
                to,
                "commit refs/heads/main\ncommitter Reviewer <reviewer@example.com> {at} +0000\n\
                 data <<END\nVersion {i}\nEND\nM 100644 inline src/version.rs\ndata {}\n{text}\n",
                text.len()
            )
            .unwrap();
        }
    }
    assert!(import.wait().unwrap().success());
    git(&["reset", "--hard", "main"]);
    Fixture {
        _dir: dir,
        config: GuiConfig {
            repo_path: repo,
            cli_base: None,
            target: DiffTarget::BranchAndWorkingTree,
            cli_theme: Some("auto".into()),
            open_pr: None,
            view: WorkspaceView::Repo,
        },
    }
}

#[test]
fn a_long_history_is_read_in_pages_by_pointer_and_by_key() {
    let fx = long_history_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    text_key(&mut rt, "4");
    rt.update(|s, _| s.open_repo_file("src/version.rs", true));
    settle(&mut rt);
    text_key(&mut rt, "H");
    settle(&mut rt);
    assert_eq!(oids(&rt.state).len(), 50, "a page, not all of it");
    let built = built_keys(&rt, "file-time-").len();
    assert!(built < 40, "{built} commits are built, of 50");

    // `<` at the oldest one that is known goes on into the next page.
    let fiftieth = oids(&rt.state)[49].clone();
    rt.update(move |s, _| s.choose_version(&fiftieth));
    settle(&mut rt);
    text_key(&mut rt, "<");
    settle(&mut rt);
    assert_eq!(oids(&rt.state).len(), 100);
    assert_eq!(rt.state.source_rev, Some(oids(&rt.state)[50].clone()));
    let key = time_commit_key(&oids(&rt.state)[50]);
    assert!(row_is_visible_sideways(&rt, &key), "the commit is in view");

    // The button at the old end of the row reads the rest.
    click_shown_in_row(&mut rt, "file-time-older");
    assert_eq!(oids(&rt.state).len(), 130);
    assert!(rt.find("file-time-older").is_none());
    assert_eq!(rt.state.source_rev, Some(oids(&rt.state)[50].clone()));
}

fn row_is_visible_sideways(rt: &Runtime<AppState>, key: &str) -> bool {
    let (Some((view, _)), Some((row, _))) = (rt.presented(TIME_ROW_KEY), rt.presented(key)) else {
        return false;
    };
    row[0] >= view[0] - 0.5 && row[0] + row[2] <= view[0] + view[2] + 0.5
}

// ----- Search and uses --------------------------------------------------------------------

/// Lets the running search end, with the frames that take its answers.
pub(super) fn wait_until_found(rt: &mut Runtime<AppState>) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while rt.state.search.as_ref().is_some_and(|s| s.running) {
        assert!(Instant::now() < deadline, "the search does not end");
        std::thread::sleep(Duration::from_millis(2));
        rt.frame(1.0 / 60.0);
    }
    settle(rt);
}

/// Searches for `query` from the keyboard and waits for the matches.
pub(super) fn search(rt: &mut Runtime<AppState>, query: &str) {
    text_key(rt, "g");
    text_key(rt, "/");
    settle(rt);
    assert!(field_has_focus(rt, crate::SEARCH_INPUT_KEY));
    text_key(rt, query);
    press(rt, Key::Enter, plain());
    wait_until_found(rt);
}

pub(super) fn selected(s: &AppState) -> (String, u32) {
    let found = s.search.as_ref().and_then(|s| s.selected_match());
    let found = found.expect("a match");
    (found.path.clone(), found.line)
}

#[test]
fn the_uses_of_a_symbol_stay_in_the_list_while_the_reader_goes_through_them() {
    let fx = versions_fixture();
    let mut rt = changes_on(&fx, 250);
    let changes = reading(&rt);
    text_key(&mut rt, "g");
    text_key(&mut rt, "r");
    settle(&mut rt);
    wait_until_found(&mut rt);

    assert_eq!(rt.state.tab(), WindowTab::Code);
    assert!(rt.state.search_list_shown());
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    is_on(&rt, 250, "the symbol is still there");
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("Uses of LINE_250"), "{drawn}");
    assert!(
        drawn.contains("Textual references"),
        "it says how it was found"
    );
    assert!(drawn.contains("Defined in"));

    // The definition first, then the use; the pane follows and the keyboard stays.
    text_key(&mut rt, "j");
    settle(&mut rt);
    assert_eq!(selected(&rt.state).0, PARSER);
    is_on(&rt, 250, "the definition");
    text_key(&mut rt, "j");
    settle(&mut rt);
    assert_eq!(selected(&rt.state), (USER.to_string(), 2));
    assert_eq!(rt.state.shown_path(), Some(USER));
    assert_eq!(rt.state.cursor_line().map(|(_, line)| line), Some(2));
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    assert!(rt.state.search_list_shown());
    text_key(&mut rt, "k");
    settle(&mut rt);
    assert_eq!(rt.state.shown_path(), Some(PARSER));

    // One step back is where the reader asked, whatever was looked at since.
    press(&mut rt, Key::Text("o".into()), ctrl());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(reading(&rt), changes);

    // The list is still there, and `Esc` in it brings the files back.
    text_key(&mut rt, "4");
    settle(&mut rt);
    assert!(rt.state.search_list_shown());
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    settle(&mut rt);
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(rt.state.search.is_none());
    assert_eq!(rt.state.code.list, CodeList::Files);
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
}

#[test]
fn a_new_search_stops_the_one_before_it() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    text_key(&mut rt, "g");
    text_key(&mut rt, "/");
    text_key(&mut rt, "LINE_1");
    press_only(&mut rt, Key::Enter);
    let first = rt.state.search.as_ref().unwrap().seq;
    press_only(&mut rt, Key::Text("0".into()));
    let search = rt.state.search.as_ref().unwrap();
    assert!(!search.running, "the changed query stopped its run");
    assert!(search.results.is_empty());
    press_only(&mut rt, Key::Enter);
    assert!(rt.state.search.as_ref().unwrap().seq > first);
    wait_until_found(&mut rt);
    let results = &rt.state.search.as_ref().unwrap().results;
    assert!(!results.is_empty());
    assert!(results.iter().all(|m| m.line_text.contains("LINE_10")));
    let count = results.len();

    // An answer of the first run that was on its way changes nothing.
    rt.update(move |s, _| {
        s.apply_search_event(first, found_in(vec![USER], false));
        s.apply_search_event(first, finished(true));
    });
    let search = rt.state.search.as_ref().unwrap();
    assert_eq!(search.results.len(), count);
    assert!(!search.capped);

    // The uses of a symbol take the place of the search in the same way.
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    settle(&mut rt);
    text_key(&mut rt, "g");
    text_key(&mut rt, "r");
    wait_until_found(&mut rt);
    assert!(!rt.state.search.as_ref().unwrap().is_text());
}

pub(super) fn press_only(rt: &mut Runtime<AppState>, key: Key) {
    rt.key(KeyEvent { key, mods: plain() });
    rt.frame(1.0 / 60.0);
}

pub(super) fn found_in(paths: Vec<&str>, definition: bool) -> SearchEvent {
    SearchEvent::Batch {
        matches: paths
            .into_iter()
            .map(|path| glintdiff_core::search::SearchMatch {
                path: path.to_string(),
                line: 2,
                column: 4,
                length: 8,
                line_text: "    LINE_250 + LINE_7".to_string(),
                is_definition: definition,
            })
            .collect(),
        scanned: 1,
        total: 2,
    }
}

pub(super) fn finished(capped: bool) -> SearchEvent {
    SearchEvent::Finished {
        scanned: 2,
        total: 2,
        capped,
        files_cut: false,
        listing_capped: false,
        limited: false,
        elapsed_ms: 1,
    }
}

#[test]
fn a_search_that_was_cut_says_so_in_the_list() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    search(&mut rt, "LINE_250");
    let whole = rt.find(SEARCH_STATUS_KEY).map(|_| status_text(&rt));
    rt.update(|s, _| {
        let seq = s.search.as_ref().unwrap().seq;
        s.apply_search_event(seq, finished(true));
    });
    settle(&mut rt);
    let cut = status_text(&rt);
    assert_ne!(whole.as_deref(), Some(cut.as_str()));
    assert!(
        cut.contains("first") || cut.contains("cut") || cut.contains("cap"),
        "{cut}"
    );
}

pub(super) fn status_text(rt: &Runtime<AppState>) -> String {
    let elements = rt.elements().into_iter();
    let status = elements
        .filter(|e| e.path.contains(SEARCH_STATUS_KEY))
        .find_map(|e| e.text);
    status.expect("a status line")
}

#[test]
fn matches_that_arrive_move_neither_the_file_nor_the_cursor_of_the_list() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    let before = reading(&rt);
    search(&mut rt, "LINE_25");
    assert_eq!(reading(&rt), before, "a search shows nothing by itself");
    press(&mut rt, Key::Down, plain());
    press(&mut rt, Key::Down, plain());
    settle(&mut rt);
    let (at, shown) = (selected(&rt.state), reading(&rt));
    rt.update(|s, _| {
        let search = s.search.as_mut().unwrap();
        search.running = true;
        let seq = search.seq;
        s.apply_search_event(seq, found_in(vec!["src/a.rs"], true));
        s.apply_search_event(seq, finished(false));
    });
    settle(&mut rt);
    assert_eq!(selected(&rt.state), at);
    assert_eq!(reading(&rt), shown);
    assert!(field_has_focus(&rt, crate::SEARCH_INPUT_KEY));
}

#[test]
fn the_two_sides_of_the_list_keep_their_places() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    search(&mut rt, "LINE_250");
    click(&mut rt, "code-list-files");
    settle(&mut rt);
    assert!(rt.find("search-rows").is_none());
    assert!(rt.find("file-row-src/user.rs").is_some() || !built_keys(&rt, "tree-").is_empty());
    click(&mut rt, "code-list-search");
    settle(&mut rt);
    assert_eq!(rt.state.search_input.text, "LINE_250");
    assert!(!rt.state.search.as_ref().unwrap().results.is_empty());
    click(&mut rt, SEARCH_CLOSE_KEY);
    settle(&mut rt);
    assert_eq!(rt.state.code.list, CodeList::Files);
    assert!(rt.state.search.is_none());
}

// ----- Answers that come late -------------------------------------------------------------

/// Takes one answer that was held back. Returns whether there was one.
pub(super) fn answer(rt: &mut Runtime<AppState>) -> bool {
    let mut any = false;
    rt.update(|s, _| any = s.release_answer());
    rest(rt);
    any
}

pub(super) fn deliver(rt: &mut Runtime<AppState>) {
    while answer(rt) {}
    settle(rt);
}

/// A window on `LINE_250` in Code with the commits above it, whose answers are held back.
pub(super) fn held(fx: &Fixture) -> (Runtime<AppState>, Reading) {
    let mut rt = code_on(fx, 250);
    let now = reading(&rt);
    text_key(&mut rt, "H");
    settle(&mut rt);
    rt.update(|s, _| s.hold_answers());
    (rt, now)
}

#[test]
fn steps_through_the_versions_before_any_is_there_end_on_the_last_one() {
    let fx = versions_fixture();
    let (mut rt, now) = held(&fx);
    for _ in 0..5 {
        text_key(&mut rt, "<");
        assert_eq!(rt.state.shown_path(), Some(PARSER), "the pane waits");
    }
    text_key(&mut rt, ">");
    deliver(&mut rt);
    shows(&rt, 3);
    is_on(&rt, 250, "after six keys and no answer");
    // Asked for and called off before it is there.
    text_key(&mut rt, "<");
    text_key(&mut rt, "H");
    deliver(&mut rt);
    assert!(!rt.state.file_time_open());
    assert!(rt.state.source_rev.is_none());
    assert_eq!(reading(&rt), now);
}

#[test]
fn a_version_that_arrives_after_the_reader_left_code_moves_nothing() {
    let fx = versions_fixture();
    for later in 0..3 {
        let (mut rt, _) = held(&fx);
        text_key(&mut rt, "<");
        text_key(&mut rt, "<");
        text_key(&mut rt, "<");
        for _ in 0..later {
            answer(&mut rt);
        }
        text_key(&mut rt, "2");
        deliver(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Changes, "{later}");
        assert_eq!(rt.state.main_view_mode, MainViewMode::Diff, "{later}");
        assert_eq!(rt.state.shown_path(), Some(PARSER), "{later}");
        is_on(&rt, 250, "Changes is where it was");
        text_key(&mut rt, "4");
        deliver(&mut rt);
        shows(&rt, 2);
        is_on(
            &rt,
            250,
            &format!("and Code shows what was asked for, {later}"),
        );
    }
}

#[test]
fn another_file_opened_while_a_version_is_read_is_the_one_that_shows() {
    let fx = versions_fixture();
    let (mut rt, _) = held(&fx);
    text_key(&mut rt, "<");
    rt.update(|s, _| s.open_repo_file(USER, true));
    deliver(&mut rt);
    assert_eq!(rt.state.shown_path(), Some(USER));
    assert!(rt.state.source_rev.is_none());
    assert!(!rt.state.file_time_open());
}

#[test]
fn a_line_found_for_changes_late_does_not_take_the_reader_there() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    text_key(&mut rt, "H");
    text_key(&mut rt, "<");
    text_key(&mut rt, "<");
    settle(&mut rt);
    go_to(&mut rt, 246);
    rt.update(|s, _| s.hold_answers());
    // The line is asked for, and then the reader goes to History.
    text_key(&mut rt, "\\");
    text_key(&mut rt, "3");
    deliver(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
    // Asked for and waited for, it is Changes at that line.
    text_key(&mut rt, "4");
    deliver(&mut rt);
    is_on(&rt, 246, "in Code");
    text_key(&mut rt, "\\");
    deliver(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    is_on(&rt, 246, "in Changes");
}

/// A window with `count` definitions of one name to choose from.
fn definitions(fx: &Fixture, count: u32) -> Runtime<AppState> {
    use glintdiff_core::nav::{DefinitionMatch, MatchOrigin};

    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    rt.update(|s, _| {
        let found = |line| DefinitionMatch {
            path: "src/pricing_test.rs".to_string(),
            line,
            end_line: line,
            name: "open".to_string(),
            kind: glintdiff_core::ast::SymbolKind::Function,
            container: None,
            signature: Some(format!("pub fn open(at: u{line})")),
            doc_comment: None,
            origin: MatchOrigin::ChangedFile,
            is_changed_file: false,
            side: DiffSide::New,
            score: 1,
        };
        s.def_picker = Some(crate::DefinitionPickerState {
            query_name: "open".to_string(),
            matches: (1..=count).map(found).collect(),
            selected: 0,
            peek_only: false,
        });
    });
    settle(&mut rt);
    rt
}

#[test]
fn every_definition_can_be_reached_with_the_keys_and_shows() {
    use crate::definition_picker::{DEF_PICKER_KEY, DEF_PICKER_SCROLL_KEY, match_key};

    let fx = create_fixture();
    let mut rt = definitions(&fx, 30);
    assert_eq!(accessible(&rt, DEF_PICKER_KEY).1, "30 definitions of open");
    for (key, at) in [
        (Key::Down, 1),
        (Key::End, 29),
        (Key::Up, 28),
        (Key::Home, 0),
    ] {
        press(&mut rt, key, plain());
        settle(&mut rt);
        assert_eq!(rt.state.def_picker.as_ref().unwrap().selected, at);
        let [_, top, _, height] = rect_of_key(&rt, DEF_PICKER_SCROLL_KEY);
        let [_, y, _, h] = rect_of_key(&rt, &match_key(at));
        assert!(
            y >= top - 0.5 && y + h <= top + height + 0.5,
            "{at}: {y} {h} in {top} {height}"
        );
    }
}

#[test]
fn a_press_on_a_definition_does_what_enter_does() {
    use crate::definition_picker::match_key;

    let fx = create_fixture();
    let place = |s: &AppState| (s.tab(), s.shown_path().map(str::to_string));
    let mut by_key = definitions(&fx, 2);
    press(&mut by_key, Key::Enter, plain());
    settle(&mut by_key);
    let mut by_press = definitions(&fx, 2);
    click(&mut by_press, &match_key(0));
    settle(&mut by_press);
    assert!(by_press.state.def_picker.is_none());
    assert!(by_press.state.peek_snippet.is_none());
    assert_eq!(place(&by_press.state), place(&by_key.state));
    let opened = by_press.state.shown_path();
    assert_eq!(opened, Some("src/pricing_test.rs"));
}
