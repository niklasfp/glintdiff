//! The Overview: what it says about each kind of review, what it does when the host does not
//! answer, which file it goes on with, and that nothing on it is cut off or built in vain.

use glintdiff_core::classify::TriageBucket;
use glintdiff_core::config::AssistantBackend;
use glintdiff_core::overview;
use glintdiff_core::overview::sample::SamplePage;
use glintdiff_core::providers::{ChecksRead, LinkedDocument, PullRequestInfo};
use glintdiff_core::store::{DerivedStatus, ReviewStatus};

use super::changes::{git_in, window_of};
use super::frame::overview_offset;
use super::open_items::{Reading, reading};
use super::*;
use crate::ASSISTANT_INPUT_KEY;
use crate::commits_ui::ListCursor;
use crate::focus_ui::{OVERVIEW_PANE_KEY, OVERVIEW_SCROLL_KEY};
use crate::frame_ui::WindowTab;
use crate::overview_files::{file_key, folder_key, group_key, more_key};
use crate::overview_ui::{More, Said, SampleHost, overview_scene};

/// A window of `width` on a canned review.
fn page_at(width: f32, page: SamplePage, host: SampleHost) -> (Fixture, Runtime<AppState>) {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = Runtime::new(state, view, (width, 820.0), Env::new(true, 2.0));
    rt.on_key = Some(handle_key);
    rt.poll = Some(crate::poll_state);
    rt.update(move |s, _| overview_scene(s, page, host));
    settle(&mut rt);
    (fx, rt)
}

fn page_of(page: SamplePage, host: SampleHost) -> (Fixture, Runtime<AppState>) {
    page_at(1320.0, page, host)
}

/// A window on a repository, with its Overview.
fn overview_of(fx: &Fixture) -> Runtime<AppState> {
    let mut rt = window_of(fx);
    text_key(&mut rt, "1");
    settle(&mut rt);
    rt
}

fn shows(rt: &Runtime<AppState>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|e| !e.exiting && e.key.as_deref() == Some(key))
}

/// The element that has the keyboard.
fn focused_key(rt: &Runtime<AppState>) -> Option<String> {
    let focused = rt.elements().into_iter().find(|e| e.focused && !e.exiting);
    focused.and_then(|e| e.key)
}

fn said(rt: &Runtime<AppState>) -> String {
    drawn_text(rt).replace('\n', " ")
}

#[test]
fn the_top_of_the_page_says_in_words_which_of_the_three_it_is() {
    let (_fx, rt) = page_of(SamplePage::PullRequest, SampleHost::Answered);
    assert_eq!(text_of_key(&rt, "overview-kind-words"), "Pull request");
    assert_eq!(text_of_key(&rt, "pr-title"), "Fix token refresh race");
    for key in [
        "pr-link",
        "pr-state",
        "pr-author",
        "pr-branches",
        "overview-size",
        "pr-times",
        "overview-description",
        "overview-threads",
        "overview-conversation",
        "overview-merge",
        "overview-checks",
        "overview-reviewers",
        "overview-issues",
        "overview-questions",
    ] {
        assert!(shows(&rt, key), "a pull request shows {key}");
    }
    let page = said(&rt);
    for words in [
        "No conflicts with main",
        "Priya Nair requested changes",
        "1 check still running",
        "2m 14s",
    ] {
        assert!(page.contains(words), "{words:?} in {page}");
    }

    let (_fx, rt) = page_of(SamplePage::Branch, SampleHost::Answered);
    assert_eq!(
        text_of_key(&rt, "overview-kind-words"),
        "Branch on this machine"
    );
    assert_eq!(
        text_of_key(&rt, "overview-name"),
        "feature/proj-1301-retry-jitter"
    );
    for key in [
        "overview-ahead",
        "overview-uncommitted",
        "overview-commits",
        "overview-comments",
        "overview-issues",
        "overview-worktree",
        "overview-folder",
        "overview-open-editor",
    ] {
        assert!(shows(&rt, key), "a branch shows {key}");
    }
    let note = text_of_key(&rt, "overview-host-note");
    assert!(note.starts_with("There is no pull request for this branch."));
    assert!(note.contains("Comments stay on this machine"), "{note}");
    assert!(!shows(&rt, "overview-merge") && !shows(&rt, "overview-checks"));

    let (_fx, rt) = page_of(SamplePage::Comparison, SampleHost::NotAsked);
    assert_eq!(text_of_key(&rt, "overview-kind-words"), "Comparison");
    assert_eq!(text_of_key(&rt, "overview-name"), "feature/batch-writes");
    assert!(said(&rt).contains("compared with release/2.4"));
    for key in ["overview-commits", "overview-files", "overview-base"] {
        assert!(shows(&rt, key), "a comparison shows {key}");
    }
    assert!(!shows(&rt, "overview-folder"), "nothing is checked out");
}

#[test]
fn a_pull_request_that_was_not_read_says_so_and_offers_to_read_it() {
    let (_fx, mut rt) = page_of(SamplePage::Unsynced, SampleHost::NotAsked);
    assert_eq!(text_of_key(&rt, "overview-kind-words"), "Pull request");
    assert_eq!(text_of_key(&rt, "overview-name"), "Pull request #412");
    assert!(said(&rt).contains("have not been read from GitHub yet"));
    // What the repository knows is there all the same.
    assert!(shows(&rt, "overview-files") && shows(&rt, "overview-commits"));
    assert!(!shows(&rt, "overview-merge"), "nothing is claimed");

    let label = activity_label(&rt, "btn-sync-external");
    assert_eq!(label.as_deref(), Some("Read the pull request"));
    rt.update(|s, _| s.mark_external_work_for_scene(true, false));
    settle(&mut rt);
    assert!(shows(&rt, "pr-sync-activity"));
    assert!(!shows(&rt, "btn-sync-external"), "it was asked already");
}

#[test]
fn a_host_that_does_not_answer_is_named_above_what_is_stored() {
    for (host, words) in [
        (SampleHost::Offline, "GitHub could not be reached"),
        (SampleHost::SignedOut, "You are not signed in to GitHub"),
        (
            SampleHost::RateLimited,
            "GitHub takes no more requests until",
        ),
    ] {
        let (_fx, rt) = page_of(SamplePage::PullRequest, host);
        let page = said(&rt);
        assert!(page.contains(words), "{host:?}: {page}");
        assert!(page.contains("What is shown was read 4 minutes ago."));
        let label = activity_label(&rt, "btn-sync-external");
        assert_eq!(label.as_deref(), Some("Try again"), "{host:?}");
        for key in ["overview-description", "overview-checks", "pr-thread-0"] {
            assert!(shows(&rt, key), "{host:?} keeps {key}");
        }

        // Without anything stored it says what is missing.
        let (_fx, rt) = page_of(SamplePage::Unsynced, host);
        let page = said(&rt);
        assert!(page.contains(words), "{host:?}: {page}");
        assert!(page.contains("are missing; the files are all here"));
    }
}

/// A branch with four changed files of one group.
fn four_files() -> Fixture {
    let fx = create_fixture();
    let repo = &fx.config.repo_path;
    git_in(repo, &["checkout", "main"]);
    git_in(repo, &["checkout", "-b", "feat/four"]);
    for name in ["a", "b", "c", "d"] {
        let text: String = (0..60)
            .map(|n| format!("pub fn {name}{n}() {{}}\n"))
            .collect();
        std::fs::write(repo.join(format!("src/{name}.rs")), text).unwrap();
    }
    git_in(repo, &["add", "."]);
    git_in(repo, &["commit", "-m", "Add four files"]);
    for name in ["a", "b", "c", "d"] {
        let path = repo.join(format!("src/{name}.rs"));
        let text = std::fs::read_to_string(&path).unwrap();
        let text = text
            .replace("0() {}", "0() { todo!() }")
            .replace("59() {}", "59() { todo!() }");
        std::fs::write(path, text).unwrap();
    }
    git_in(repo, &["checkout", "-b", "feat/second"]);
    git_in(repo, &["commit", "-am", "Change four files"]);
    Fixture {
        config: GuiConfig {
            cli_base: Some("feat/four".into()),
            ..fx.config.clone()
        },
        ..fx
    }
}

fn enter_opens(rt: &mut Runtime<AppState>, path: &str) {
    text_key(rt, "1");
    settle(rt);
    let name = path.rsplit('/').next().unwrap();
    let label = activity_label(rt, "overview-continue").unwrap_or_default();
    assert!(label.ends_with(&format!("with {name}")), "{label}");
    press(rt, Key::Enter, plain());
    settle(rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some(path));
}

#[test]
fn enter_goes_on_with_what_changed_then_with_what_was_started_then_with_the_next() {
    let fx = four_files();
    let mut rt = window_of(&fx);
    assert_eq!(rt.state.entries.len(), 4);
    enter_opens(&mut rt, "src/a.rs");
    rt.update(|s, _| assert!(s.mark_shown_file(ReviewStatus::Reviewed)));
    settle(&mut rt);
    enter_opens(&mut rt, "src/b.rs");

    // One hunk of a later file is reviewed: that file was started.
    rt.update(|s, _| s.select_file("src/d.rs"));
    settle(&mut rt);
    rt.update(|s, _| s.toggle_hunk_reviewed(0));
    settle(&mut rt);
    enter_opens(&mut rt, "src/d.rs");

    // A reviewed file changes: it comes before what was started.
    let path = fx.config.repo_path.join("src/a.rs");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{text}pub fn late() {{}}\n")).unwrap();
    text_key(&mut rt, "1");
    text_key(&mut rt, "r");
    settle(&mut rt);
    let a = rt.state.entries.iter().find(|e| e.stat.path == "src/a.rs");
    assert_eq!(a.unwrap().status, DerivedStatus::Stale);
    assert!(said(&rt).contains("1 file has changed since you reviewed it."));
    enter_opens(&mut rt, "src/a.rs");

    // A press on the row of a file opens it.
    text_key(&mut rt, "1");
    settle(&mut rt);
    click(&mut rt, &file_key("src/c.rs"));
    settle(&mut rt);
    assert_eq!(rt.state.shown_path(), Some("src/c.rs"));
}

#[test]
fn enter_with_nothing_left_shows_the_changes() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    for path in [PRICING, PRICING_TEST] {
        rt.update(|s, _| s.select_file(path));
        settle(&mut rt);
        rt.update(|s, _| assert!(s.mark_shown_file(ReviewStatus::Reviewed)));
        settle(&mut rt);
    }
    text_key(&mut rt, "1");
    settle(&mut rt);
    assert!(said(&rt).contains("All 2 files are reviewed."));
    let label = activity_label(&rt, "overview-continue");
    assert_eq!(label.as_deref(), Some("Look through the changes"));
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
}

#[test]
fn a_very_long_description_and_a_thousand_comments_build_only_what_shows() {
    // Four hundred paragraphs, seven hundred comments and three hundred threads.
    const MOST: usize = 1200;
    let (_fx, mut rt) = page_of(SamplePage::Long, SampleHost::Answered);
    let long = rt.elements().len();
    assert!(long < MOST, "{long} elements");

    // Everything is reachable: the last word of the conversation shows at the end of the page.
    let last = rt.state.overview_page().talk.len() - 1;
    let key = format!("pr-discussion-{last}");
    assert!(!shows(&rt, &key));
    rt.update(|_, tx| tx.scroll_into_view(key));
    settle(&mut rt);
    assert!(said(&rt).contains("Pushed the test, and the wait is bounded"));
    let there = rt.elements().len();
    assert!(there < MOST, "{there} elements at the end");

    // The threads after the first ones are one press away.
    assert!(rt.state.overview_page().open_threads.len() > 300);
    rt.update(|_, tx| tx.scroll_into_view("overview-threads-all"));
    settle(&mut rt);
    click(&mut rt, "overview-threads-all");
    settle(&mut rt);
    // The reader goes on where the list had ended.
    let next = rt.state.overview_page().open_threads[21];
    let (_, y) = rt.find(&format!("pr-thread-{next}")).expect("it is built");
    assert!((0.0..820.0).contains(&y), "{y}");
    let every = rt.elements().len();
    assert!(every < MOST, "{every} elements with every thread listed");
}

#[test]
fn the_page_fills_a_wide_window_and_stacks_in_a_narrow_one() {
    let parts = [
        "overview-files",
        "overview-description",
        "overview-threads",
        "overview-conversation",
        "overview-merge",
        "overview-checks",
        "overview-reviewers",
        "overview-issues",
    ];
    for width in [760.0, 1000.0, 1320.0, 2000.0] {
        let (_fx, mut rt) = page_at(width, SamplePage::PullRequest, SampleHost::Answered);
        let [left, _, across, _] = element_rect(&rt, OVERVIEW_SCROLL_KEY);
        let [x, _, w, _] = element_rect(&rt, "overview-body");
        assert!(w > across - 80.0, "{width}: the body is {w} of {across}");
        assert!(x >= left);
        let text = element_rect(&rt, "overview-description");
        let facts = element_rect(&rt, "overview-merge");
        assert_eq!(
            facts[0] > text[0] + text[2],
            width >= 1000.0,
            "{width}: the facts stand beside the text where there is room"
        );
        for part in parts {
            rt.update(move |_, tx| tx.scroll_into_view(part));
            settle(&mut rt);
            let [x, _, w, _] = element_rect(&rt, part);
            assert!(
                x >= left && x + w <= width + 0.5,
                "{width}: {part} is cut off"
            );
        }
    }
}

#[test]
fn no_button_of_the_page_is_cut_off_in_a_narrow_window() {
    for (page, host) in [
        (SamplePage::PullRequest, SampleHost::SignedOut),
        (SamplePage::Unsynced, SampleHost::NotAsked),
        (SamplePage::BehindUpstream, SampleHost::Answered),
        (SamplePage::Comparison, SampleHost::NotAsked),
    ] {
        let (_fx, rt) = page_at(760.0, page, host);
        assert!(rt.overflow_warnings().is_empty(), "{page:?}");
        let [left, _, across, _] = element_rect(&rt, OVERVIEW_SCROLL_KEY);
        let buttons: Vec<_> = rt
            .elements()
            .into_iter()
            .filter(|e| !e.exiting && e.role == "button" && e.rect[0] >= left)
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("overview-")))
            .collect();
        assert!(buttons.len() > 4, "{page:?}: {}", buttons.len());
        for button in buttons {
            let [x, _, w, _] = button.rect;
            assert!(x + w <= left + across, "{page:?}: {:?}", button.key);
        }
    }
}

const SOURCE: TriageBucket = TriageBucket::Source;

fn row_label(rt: &Runtime<AppState>, key: &str) -> String {
    let name = element(rt, key).accessible_name;
    name.unwrap_or_else(|| panic!("{key} has no name"))
}

fn element(rt: &Runtime<AppState>, key: &str) -> rune::ElementInfo {
    let shown = |e: &rune::ElementInfo| !e.exiting && e.key.as_deref() == Some(key);
    let found = rt.elements().into_iter().find(shown);
    found.unwrap_or_else(|| panic!("{key} is not on the page"))
}

/// The width of the bar of the row `key` and of the part of it that is reviewed.
fn bar_of(rt: &Runtime<AppState>, key: &str) -> (f32, f32) {
    let [_, y, _, h] = element_rect(rt, key);
    let of_row = |part: &str| {
        let elements = rt.elements();
        let found = elements.iter().find(|e| {
            let middle = e.rect[1] + e.rect[3] / 2.0;
            !e.exiting && e.key.as_deref() == Some(part) && middle > y && middle < y + h
        });
        found.unwrap_or_else(|| panic!("{key} has no {part}")).rect[2]
    };
    (of_row("bar"), of_row("done"))
}

#[test]
fn a_small_review_names_every_file_with_its_lines_and_how_it_stands() {
    // At 900 one below the other, so that each row is the only one at its height.
    let (_fx, mut rt) = page_at(900.0, SamplePage::PullRequest, SampleHost::Answered);
    for (path, said) in [
        (
            "src/auth/refresh.rs",
            "Look again, src/auth/refresh.rs, 48 lines added, 0 removed, Changed since",
        ),
        (
            "src/auth/client.rs",
            "src/auth/client.rs, 10 lines added, 4 removed",
        ),
        (
            "src/auth/mod.rs",
            "src/auth/mod.rs, 2 lines added, 1 removed, Reviewed",
        ),
        (
            "src/auth/session.rs",
            "src/auth/session.rs, 6 lines added, 5 removed, 1 hunk done, 1 comment",
        ),
        (
            "Cargo.toml",
            "Config & Build, Cargo.toml, 1 line added, 0 removed, Reviewed",
        ),
        (
            "docs/refresh-latency.png",
            "docs/refresh-latency.png, Image",
        ),
    ] {
        assert_eq!(row_label(&rt, &file_key(path)), said);
    }
    assert_eq!(
        row_label(&rt, &group_key(SOURCE)),
        "Source, 3 files, 18 lines added, 10 removed, 1 reviewed"
    );
    // A group of one file has no row of its own, and nothing is folded away.
    for group in [TriageBucket::StaleOrFlagged, TriageBucket::Tests] {
        assert!(!shows(&rt, &group_key(group)));
    }
    assert!(!shows(&rt, &more_key(SOURCE)));

    let (source, done) = bar_of(&rt, &group_key(SOURCE));
    let (first, _) = bar_of(&rt, &file_key("src/auth/refresh.rs"));
    assert!(
        (source / first - 28.0 / 48.0).abs() < 0.01,
        "{source} of {first}"
    );
    assert!(
        (done / source - 3.0 / 28.0).abs() < 0.01,
        "{done} of {source}"
    );
    let (all, done) = bar_of(&rt, &file_key("src/auth/mod.rs"));
    assert_eq!(all, done);
    // One file has a comment, and one mark says so.
    let marks = rt.elements().into_iter();
    let marks = marks.filter(|e| !e.exiting && e.key.as_deref() == Some("comments"));
    assert_eq!(marks.count(), 1);

    rt.update(|s, _| s.close_home());
    settle(&mut rt);
    tab_to(&mut rt, &file_key("src/auth/client.rs"));
    press(&mut rt, Key::Enter, plain());
    assert_eq!(rt.state.tab(), WindowTab::Changes);
}

#[test]
fn a_large_review_shows_folders_and_opens_the_rest_of_them_in_place() {
    let (_fx, mut rt) = page_of(SamplePage::ManyFiles, SampleHost::Answered);
    let gateway = folder_key(SOURCE, "crates/gateway/src");
    let last = folder_key(SOURCE, "crates/gateway/src/metrics");
    assert_eq!(
        row_label(&rt, &gateway),
        "crates/gateway/src, 14 files, 1,953 lines added, 390 removed, 5 reviewed"
    );
    assert!(!shows(&rt, &file_key("crates/gateway/src/part_01.rs")));
    // What is to be looked at again is by name all the same.
    assert!(shows(&rt, &file_key("crates/client/src/session.rs")));
    assert!(shows(&rt, &group_key(TriageBucket::Docs)));
    assert!(!shows(&rt, &folder_key(TriageBucket::Docs, "docs")));

    let more = more_key(SOURCE);
    assert!(!shows(&rt, &last));
    assert!(row_label(&rt, &more).starts_with("3 more folders of Source, 12 files, "));
    tab_to(&mut rt, &more);
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(shows(&rt, &last));
    assert_eq!(rt.state.tab(), WindowTab::Overview);
    assert_eq!(row_label(&rt, &more), "Show fewer folders of Source");
    click(&mut rt, &more);
    settle(&mut rt);
    assert!(!shows(&rt, &last));
}

#[test]
fn a_table_of_a_thousand_folders_builds_the_rows_in_view() {
    let (_fx, mut rt) = page_of(SamplePage::ManyFiles, SampleHost::Answered);
    rt.update(|s, _| {
        let sample = s.entries[2].clone();
        s.entries.extend((0..1000).map(|n| {
            let mut entry = sample.clone();
            entry.stat.path = format!("crates/many/{n:04}/lib.rs");
            entry
        }));
        s.nav_rows_changed();
    });
    settle(&mut rt);
    let folded = rt.elements().len();
    click(&mut rt, &more_key(SOURCE));
    settle(&mut rt);
    let open = rt.elements().len();
    // A thousand rows would be ten thousand elements.
    assert!(open < folded + 1500, "{open} elements, {folded} before");
    let last = folder_key(SOURCE, "crates/many/0999");
    assert!(!shows(&rt, &last));
    let key = last.clone();
    rt.update(move |_, tx| tx.scroll_into_view(format!("row-{key}")));
    settle(&mut rt);
    assert!(shows(&rt, &last));
}

/// A review of 14 changed files: 13 in two folders of the source, and one lockfile.
fn two_folders() -> Fixture {
    let fx = create_fixture();
    let repo = &fx.config.repo_path;
    git_in(repo, &["checkout", "main"]);
    git_in(repo, &["checkout", "-b", "feat/folders"]);
    for (folder, files) in [("src/big", 7), ("src/small", 6)] {
        std::fs::create_dir_all(repo.join(folder)).unwrap();
        for n in 0..files {
            let lines = if folder == "src/big" { 30 } else { 10 };
            let text: String = (0..lines)
                .map(|l| format!("pub fn f{l}() {{}}\n"))
                .collect();
            std::fs::write(repo.join(format!("{folder}/f{n}.rs")), text).unwrap();
        }
    }
    let lock: String = (0..40).map(|n| format!("[[package]] # {n}\n")).collect();
    std::fs::write(repo.join("Cargo.lock"), lock).unwrap();
    git_in(repo, &["add", "."]);
    git_in(repo, &["commit", "-m", "Add two folders"]);
    Fixture {
        config: GuiConfig {
            cli_base: Some("main".into()),
            ..fx.config.clone()
        },
        ..fx
    }
}

/// The row of the file at `path` in the list of changed files is on screen.
fn is_in_sight(rt: &Runtime<AppState>, path: &str) -> bool {
    rt.elements().iter().any(|e| {
        !e.exiting && e.visible[3] > 0.0 && e.key.as_deref() == Some(&format!("file-row-{path}"))
    })
}

#[test]
fn a_press_on_a_group_or_folder_opens_its_first_file_left_with_the_list_at_it() {
    let fx = two_folders();
    let mut rt = window_of(&fx);
    rt.update(|s, _| s.select_file("src/small/f0.rs"));
    settle(&mut rt);
    rt.update(|s, _| assert!(s.mark_shown_file(ReviewStatus::Reviewed)));
    settle(&mut rt);
    let overview = |rt: &mut Runtime<AppState>| {
        text_key(rt, "1");
        settle(rt);
    };

    overview(&mut rt);
    click(&mut rt, &folder_key(SOURCE, "src/small"));
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some("src/small/f1.rs"));
    assert!(is_in_sight(&rt, "src/small/f1.rs"));

    overview(&mut rt);
    click(&mut rt, &group_key(SOURCE));
    settle(&mut rt);
    assert_eq!(rt.state.shown_path(), Some("src/big/f0.rs"));

    // The list closes this group by default. It opens for the press.
    let generated = TriageBucket::GeneratedOrBinary;
    assert!(rt.state.collapsed_buckets.contains(&generated));
    overview(&mut rt);
    click(&mut rt, &group_key(generated));
    settle(&mut rt);
    assert_eq!(rt.state.shown_path(), Some("Cargo.lock"));
    assert!(is_in_sight(&rt, "Cargo.lock"));
    assert_eq!(rt.state.status_message, None);

    // A filter that hides the file goes, and not without a word.
    rt.update(|s, _| {
        s.tree_filter_path.text = "small".to_string();
        s.sync_tree_filter_path();
    });
    overview(&mut rt);
    click(&mut rt, &folder_key(SOURCE, "src/small"));
    settle(&mut rt);
    assert!(rt.state.list_is_searched(), "what it shows needs no change");
    overview(&mut rt);
    click(&mut rt, &folder_key(SOURCE, "src/big"));
    settle(&mut rt);
    assert_eq!(rt.state.shown_path(), Some("src/big/f0.rs"));
    assert!(is_in_sight(&rt, "src/big/f0.rs"));
    assert!(!rt.state.list_is_searched());
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert_eq!(said, "The list shows every changed file again.");
}

#[test]
fn lines_that_are_still_counted_show_as_such_and_have_no_bar() {
    let (_fx, mut rt) = page_of(SamplePage::ManyFiles, SampleHost::Answered);
    rt.update(|s, _| {
        for entry in &mut s.entries {
            entry.stat.stats_pending = true;
            entry.stat.net_diff_hash.clear();
        }
        s.nav_rows_changed();
    });
    settle(&mut rt);
    let label = row_label(&rt, &group_key(SOURCE));
    assert!(
        label.contains("54 files, lines still being counted"),
        "{label}"
    );
    let has_bar = |e: &rune::ElementInfo| !e.exiting && e.key.as_deref() == Some("bar");
    assert!(!rt.elements().iter().any(has_bar));
}

#[test]
fn a_review_of_nine_files_is_no_higher_than_nine_cards_were() {
    // What the cards of these files took at these widths.
    for (width, most) in [(1320.0, 160.0), (760.0, 230.0)] {
        let (_fx, rt) = page_at(width, SamplePage::PullRequest, SampleHost::Answered);
        let [_, _, _, height] = element_rect(&rt, "overview-files");
        assert!(height <= most, "{width}: {height}");
        assert!(rt.overflow_warnings().is_empty());
    }
}

#[test]
fn the_conversation_is_in_the_order_it_was_said() {
    let (_fx, rt) = page_of(SamplePage::PullRequest, SampleHost::Answered);
    assert_eq!(
        rt.state.overview_page().talk,
        [
            Said::Comment(0),
            Said::Review(0),
            Said::Review(1),
            Said::Comment(1)
        ]
    );
}

#[test]
fn references_of_commit_messages_are_one_folded_line() {
    let (_fx, mut rt) = page_of(SamplePage::PullRequest, SampleHost::Answered);
    let page = rt.state.overview_page();
    assert_eq!(page.issues.len(), 1);
    assert_eq!(page.issues[0].key, "PROJ-1234");
    assert!(page.issues[0].primary);
    let folded: Vec<&str> = page
        .commit_references
        .iter()
        .map(|issue| issue.key.as_str())
        .collect();
    assert_eq!(folded, ["#398", "#377"]);

    rt.update(|_, tx| tx.scroll_into_view("overview-commit-references"));
    settle(&mut rt);
    let label = activity_label(&rt, "overview-commit-references");
    assert_eq!(label.as_deref(), Some("2 references in commit messages"));
    assert!(!shows(&rt, "issue-link-1"));
    click(&mut rt, "overview-commit-references");
    settle(&mut rt);
    assert_eq!(text_of_key(&rt, "issue-link-1"), "#398");
}

#[test]
fn the_pull_request_number_of_a_squashed_commit_is_not_the_issue() {
    let fx = create_fixture();
    let repo = &fx.config.repo_path;
    std::fs::write(repo.join("src/extra.rs"), "pub fn extra() {}\n").unwrap();
    git_in(repo, &["add", "."]);
    git_in(repo, &["commit", "-m", "feat: something else (#177)"]);
    let host = "https://github.com/acme/widgets.git";
    git_in(repo, &["remote", "add", "origin", host]);
    let rt = overview_of(&fx);
    assert!(rt.state.external.primary_issue.is_none());
    let none = text_of_key(&rt, "issue-none");
    assert!(
        none.starts_with("No issue is named by the branch"),
        "{none}"
    );
    assert!(!shows(&rt, "issue-link-0"));
    assert_eq!(rt.state.overview_page().commit_references.len(), 1);
}

/// A branch cut from `origin/main` while `main` on this machine lags one commit behind.
fn behind_fixture() -> Fixture {
    let fx = create_fixture();
    let repo = &fx.config.repo_path;
    let origin = repo.parent().unwrap().join("origin");
    std::fs::create_dir_all(&origin).unwrap();
    git_in(&origin, &["init", "--bare", "-b", "main"]);
    git_in(repo, &["checkout", "main"]);
    git_in(
        repo,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git_in(repo, &["push", "-u", "origin", "main"]);
    git_in(repo, &["checkout", "-b", "feat/own"]);
    std::fs::write(repo.join("src/others.rs"), "pub fn others() {}\n").unwrap();
    git_in(repo, &["add", "."]);
    git_in(repo, &["commit", "-m", "Work of others"]);
    git_in(repo, &["push", "origin", "feat/own:main"]);
    std::fs::write(repo.join("src/own.rs"), "pub fn own() {}\n").unwrap();
    git_in(repo, &["add", "."]);
    git_in(repo, &["commit", "-m", "Own work"]);
    fx
}

#[test]
fn work_of_others_counted_as_the_branchs_own_is_said_and_one_press_takes_it_out() {
    let fx = behind_fixture();
    let mut rt = overview_of(&fx);
    let paths = |rt: &Runtime<AppState>| -> Vec<String> {
        let entries = rt.state.entries.iter();
        entries.map(|e| e.stat.path.clone()).collect()
    };
    assert_eq!(paths(&rt), ["src/others.rs", "src/own.rs"]);
    let page = said(&rt);
    assert!(
        page.contains("1 of the commits here is in origin/main already"),
        "{page}"
    );
    click(&mut rt, "overview-compare-upstream");
    settle(&mut rt);
    assert_eq!(paths(&rt), ["src/own.rs"]);
    assert_eq!(rt.state.tab(), WindowTab::Overview);
    assert_eq!(text_of_key(&rt, "overview-base"), "origin/main");
    assert!(!shows(&rt, "overview-behind"));

    // The next start keeps it, and it can be given back.
    let mut rt = overview_of(&fx);
    assert_eq!(paths(&rt), ["src/own.rs"]);
    click(&mut rt, "overview-default-base");
    settle(&mut rt);
    assert_eq!(paths(&rt), ["src/others.rs", "src/own.rs"]);
}

#[test]
fn a_branch_that_was_not_looked_up_says_so_in_plain_words() {
    let (_fx, rt) = page_of(SamplePage::Branch, SampleHost::NotAsked);
    let note = text_of_key(&rt, "overview-host-note");
    assert!(
        note.starts_with("Whether this branch has a pull request has not been looked up yet."),
        "{note}"
    );
    let label = activity_label(&rt, "btn-sync-external");
    assert_eq!(label.as_deref(), Some("Look for a pull request"));
    let buttons = rt.elements().into_iter();
    let syncs = buttons.filter(|e| e.key.as_deref() == Some("btn-sync-external"));
    assert_eq!(syncs.count(), 1, "one button for one thing");
}

#[test]
fn only_what_is_not_committed_is_one_press_away() {
    let fx = create_fixture();
    std::fs::write(fx.config.repo_path.join("src/new.rs"), "pub fn new() {}\n").unwrap();
    let mut rt = overview_of(&fx);
    assert_eq!(
        text_of_key(&rt, "overview-uncommitted-count"),
        "1 file uncommitted"
    );
    // Only the side that has lines is written, as in the table above it.
    let row = rt.elements().into_iter();
    let row = row.filter(|e| e.path.contains("overview-uncommitted-0"));
    let words: Vec<_> = row.filter_map(|e| e.text).collect();
    assert!(words.contains(&"+1".to_string()), "{words:?}");
    assert!(!words.iter().any(|word| word.ends_with('0')), "{words:?}");
    click(&mut rt, "overview-only-uncommitted");
    settle(&mut rt);
    let shown: Vec<_> = rt.state.entries.iter().map(|e| &e.stat.path).collect();
    assert_eq!(shown, ["src/new.rs"]);
    assert!(!shows(&rt, "overview-only-uncommitted"));
}

#[test]
fn a_commit_and_a_comment_lead_to_their_places() {
    use glintdiff_core::diff::DiffLineKind;

    let fx = create_fixture();
    let mut rt = overview_of(&fx);
    let line = rt.state.focused.as_ref().and_then(|f| {
        let mut lines = f.diff.hunks.iter().flat_map(|h| h.lines.iter());
        lines.find(|l| l.kind == DiffLineKind::Added)?.new_line
    });
    let line = line.expect("an added line");
    rt.update(move |s, _| {
        let ws = s.workspace.as_ref().unwrap();
        let comment = NewComment {
            session_id: ws.session.id,
            path: Some(PRICING.into()),
            anchor_kind: AnchorKind::Line,
            side: DiffSide::New,
            start_line: Some(line),
            end_line: Some(line),
            hunk_hash: None,
            label: "question".into(),
            blocking: false,
            body: "Is this **right**?".into(),
            snippet: None,
        };
        ws.store.add_comment(&comment).unwrap();
        s.request_reload(crate::worker::AfterReload::Reloaded);
    });
    settle(&mut rt);
    let id = rt.state.all_comments[0].id;
    rt.update(|s, _| s.select_file(PRICING_TEST));
    text_key(&mut rt, "1");
    settle(&mut rt);
    click_shown(&mut rt, &format!("overview-comment-{id}"));
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some(PRICING));
    assert_eq!(rt.state.cursor_line(), Some((DiffSide::New, line)));

    text_key(&mut rt, "1");
    settle(&mut rt);
    let commit = rt.state.workspace.as_ref().unwrap().context.commits[0].clone();
    click_shown(&mut rt, &format!("overview-commit-{}", commit.short_oid));
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
    let open = rt.state.history.inspector.as_ref();
    assert_eq!(open.map(|c| c.detail.oid.as_str()), Some(&*commit.oid));
}

#[test]
fn the_questions_show_only_while_an_assistant_is_set_up() {
    let (_fx, mut rt) = page_of(SamplePage::PullRequest, SampleHost::Answered);
    for key in ["summary", "issue", "news"] {
        assert!(shows(&rt, &format!("overview-ask-{key}")), "{key}");
    }
    click(&mut rt, "overview-ask-else");
    settle(&mut rt);
    assert!(field_has_focus(&rt, ASSISTANT_INPUT_KEY));

    text_key(&mut rt, "1");
    rt.update(|s, tx| {
        s.app_config.assistant.backend = AssistantBackend::Off;
        s.show_tab(WindowTab::Overview, Some(tx));
    });
    settle(&mut rt);
    assert!(!shows(&rt, "overview-questions"));
}

#[test]
fn the_repository_is_asked_once_per_list_and_only_while_the_page_shows() {
    let fx = create_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    text_key(&mut rt, "2");
    settle(&mut rt);
    rt.update(|s, _| s.request_reload(crate::worker::AfterReload::Reloaded));
    settle(&mut rt);
    let asks = |rt: &mut Runtime<AppState>| {
        let mut asked = false;
        rt.update(|s, _| asked = s.ask_for_overview());
        asked
    };
    assert!(!asks(&mut rt), "another tab shows");
    text_key(&mut rt, "1");
    settle(&mut rt);
    assert!(rt.state.overview_facts().is_some());
    assert!(!asks(&mut rt), "it was asked when the tab opened");
    rt.update(|s, _| s.request_reload(crate::worker::AfterReload::Reloaded));
    settle(&mut rt);
    assert!(!asks(&mut rt), "and again with the new list");
}

#[test]
fn tab_reaches_the_buttons_of_the_page_and_enter_presses_them() {
    let (_fx, mut rt) = page_of(SamplePage::PullRequest, SampleHost::Answered);
    let mut reached = Vec::new();
    for _ in 0..40 {
        press(&mut rt, Key::Tab, plain());
        reached.extend(focused_key(&rt));
    }
    for key in ["overview-only-new", "overview-continue"] {
        assert!(reached.iter().any(|k| k == key), "{key} in {reached:?}");
    }
}

/// Presses Tab until `key` has the keyboard.
fn tab_to(rt: &mut Runtime<AppState>, key: &str) {
    for _ in 0..120 {
        if focused_key(rt).as_deref() == Some(key) {
            return;
        }
        press(rt, Key::Tab, plain());
    }
    panic!("Tab does not reach {key}");
}

#[test]
fn a_button_with_the_keyboard_gets_enter_and_space_and_the_review_goes_on_only_without_one() {
    let fx = four_files();
    let space = || Key::Text(" ".into());
    for key in [Key::Enter, space()] {
        // A file that is not the next one.
        let mut rt = overview_of(&fx);
        assert_eq!(rt.state.overview_page().next.map(|(at, _)| at), Some(0));
        tab_to(&mut rt, &file_key("src/c.rs"));
        press(&mut rt, key.clone(), plain());
        settle(&mut rt);
        assert_eq!(rt.state.shown_path(), Some("src/c.rs"), "{key:?}");
        assert_eq!(rt.state.tab(), WindowTab::Changes);

        // Nothing has it: the review goes on.
        let mut rt = overview_of(&fx);
        assert_eq!(focused_key(&rt).as_deref(), Some(OVERVIEW_PANE_KEY));
        press(&mut rt, key.clone(), plain());
        settle(&mut rt);
        assert_eq!(rt.state.shown_path(), Some("src/a.rs"), "{key:?}");
        assert_eq!(rt.state.tab(), WindowTab::Changes);

        // Reading from the host, and what only shows more of the page, stay on the page.
        let (_fx, mut rt) = page_of(SamplePage::Long, SampleHost::Answered);
        tab_to(&mut rt, "overview-threads-all");
        press(&mut rt, key.clone(), plain());
        settle(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Overview, "{key:?}");
        assert!(rt.state.overview.shows(More::OpenThreads), "{key:?}");
        let (_fx, mut rt) = page_of(SamplePage::PullRequest, SampleHost::SignedOut);
        let before = rt.state.host_state();
        tab_to(&mut rt, "btn-sync-external");
        press(&mut rt, key.clone(), plain());
        assert!(rt.state.is_syncing_external() || rt.state.host_state() != before);
        settle(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Overview, "{key:?}");
    }
}

#[test]
fn the_description_is_one_element_whether_it_is_folded_or_whole() {
    let (_fx, mut rt) = page_at(760.0, SamplePage::Long, SampleHost::Answered);
    let height = |rt: &Runtime<AppState>| element_rect(rt, "overview-description-text")[3];
    let folded = height(&rt);
    tab_to(&mut rt, "overview-description-more");
    for whole in [true, false] {
        press(&mut rt, Key::Enter, plain());
        settle(&mut rt);
        assert_eq!(rt.state.overview.shows(More::Description), whole);
        assert_eq!(height(&rt) > folded, whole);
        let focused = focused_key(&rt);
        assert_eq!(focused.as_deref(), Some("overview-description-more"));
    }
}

#[test]
fn a_merged_branch_is_said_to_be_merged_and_offers_no_empty_comparison() {
    let fx = behind_fixture();
    let repo = &fx.config.repo_path;
    git_in(repo, &["push", "origin", "feat/own:main"]);
    let mut rt = overview_of(&fx);
    assert!(shows(&rt, "overview-behind"));
    let page = said(&rt);
    assert!(
        page.contains("in origin/main already: this is merged"),
        "{page}"
    );
    assert!(!shows(&rt, "overview-compare-upstream"));

    // What is not committed is all there is to compare then.
    std::fs::write(repo.join("src/own.rs"), "pub fn own() { todo!() }\n").unwrap();
    text_key(&mut rt, "r");
    settle(&mut rt);
    click(&mut rt, "overview-compare-upstream");
    settle(&mut rt);
    assert_eq!(rt.state.entries.len(), 1);
}

#[test]
fn a_base_that_does_not_resolve_leaves_the_one_from_the_command_line() {
    let mut fx = behind_fixture();
    fx.config.cli_base = Some("main".into());
    let mut rt = overview_of(&fx);
    // The repository cannot be read when it is asked for.
    let head = fx.config.repo_path.join(".git/HEAD");
    let whole = std::fs::read(&head).unwrap();
    std::fs::write(&head, "no ref\n").unwrap();
    click(&mut rt, "overview-compare-upstream");
    settle(&mut rt);
    let status = rt.state.status_message.clone().unwrap_or_default();
    assert!(status.starts_with("Reload failed"), "{status}");
    assert_eq!(rt.state.config.cli_base.as_deref(), Some("main"));
    assert_eq!(text_of_key(&rt, "overview-base"), "main");
    let ws = rt.state.workspace.as_ref().unwrap();
    assert_eq!(ws.session.base_ref_override, None);
    // The next start is not asked to compare with it either.
    std::fs::write(&head, whole).unwrap();
    fx.config.cli_base = None;
    let rt = overview_of(&fx);
    assert_ne!(text_of_key(&rt, "overview-base"), "origin/main");
}

/// A base chosen on the page belongs to its item: it is there again after other work, also
/// where the command line named another.
#[test]
fn a_chosen_base_is_there_again_after_a_comparison() {
    let mut fx = behind_fixture();
    fx.config.cli_base = Some("main".into());
    let mut rt = overview_of(&fx);
    let own = rt.state.open_items.active().expect("an item");
    click(&mut rt, "overview-compare-upstream");
    settle(&mut rt);
    assert_eq!(text_of_key(&rt, "overview-base"), "origin/main");
    // The branches are listed for the switcher.
    press(&mut rt, Key::Text("l".into()), command());
    settle(&mut rt);
    rt.update(|s, _| s.compare_branch("refs/heads/main"));
    settle(&mut rt);
    assert_ne!(rt.state.open_items.active(), Some(own));

    rt.update(move |s, _| s.switch_to_item(own));
    settle(&mut rt);
    assert_eq!(rt.state.open_items.active(), Some(own));
    assert_eq!(rt.state.tab(), WindowTab::Overview);
    assert_eq!(text_of_key(&rt, "overview-base"), "origin/main");
}

#[test]
fn a_fetched_pull_request_takes_the_note_of_a_failure_away() {
    let (_fx, mut rt) = page_of(SamplePage::PullRequest, SampleHost::Offline);
    assert!(shows(&rt, "overview-host-note"));
    rt.update(|s, _| s.pull_request_is_current());
    settle(&mut rt);
    assert!(!shows(&rt, "overview-host-note"));
}

#[test]
fn what_the_host_did_not_say_is_not_said_to_be_fine() {
    let (_fx, mut rt) = page_of(SamplePage::PullRequest, SampleHost::Answered);
    let change = |rt: &mut Runtime<AppState>, change: fn(&mut PullRequestInfo)| {
        rt.update(move |s, _| {
            let mut external = s.external.clone();
            change(external.pull_request.as_mut().unwrap());
            s.set_external(external);
        });
        settle(rt);
        said(rt)
    };
    let page = change(&mut rt, |pr| pr.checks.clear());
    assert!(page.contains("None ran for this pull request."), "{page}");
    let page = change(&mut rt, |pr| {
        pr.discussion.facts.checks_read = ChecksRead::Unknown;
    });
    assert!(!page.contains("None ran"), "{page}");
    assert!(page.contains("GitHub did not say how the checks stand."));

    // Read over REST: nothing says which threads are resolved.
    let page = change(&mut rt, |pr| pr.discussion.resolved_unknown = true);
    assert!(!page.contains("Open threads"), "{page}");
    assert!(page.contains("not known which are resolved."), "{page}");
    // All that were read are resolved, and there are more.
    let page = change(&mut rt, |pr| {
        pr.discussion.resolved_unknown = false;
        pr.discussion.cut.threads = true;
        pr.threads.iter_mut().for_each(|t| t.is_resolved = true);
    });
    assert!(!page.contains("Every thread is resolved"), "{page}");
    assert!(page.contains("Every thread that was read is resolved, but there are more."));
}

#[test]
fn a_hosts_words_are_plain_text_wherever_they_show() {
    let (_fx, mut rt) = page_of(SamplePage::PullRequest, SampleHost::Answered);
    // Turned around, invisible, and over several lines.
    const BAD: &str = "ab\u{202e}cd\u{200b}ef\nnext";
    rt.update(|s, _| {
        let mut external = s.external.clone();
        let pr = external.pull_request.as_mut().unwrap();
        for text in [&mut pr.title, &mut pr.head_ref, &mut pr.base_ref] {
            *text = BAD.into();
        }
        for thread in &mut pr.threads {
            thread
                .comments
                .iter_mut()
                .for_each(|c| c.author = BAD.into());
        }
        let talk = &mut pr.discussion;
        talk.conversation
            .iter_mut()
            .for_each(|c| c.author = BAD.into());
        talk.reviews.iter_mut().for_each(|r| r.author = BAD.into());
        for issue in &mut external.issues {
            issue.title = BAD.into();
            issue.description_md = format!("{BAD}\n  indented");
            issue.acceptance_criteria_md = None;
            issue.linked_docs = vec![LinkedDocument {
                title: BAD.into(),
                url: "https://example.com/spec".into(),
                excerpt_md: Some(BAD.into()),
            }];
        }
        s.overview.issue_open = external
            .issues
            .first()
            .map(|issue| issue.display_key.clone());
        s.set_external(external);
    });
    settle(&mut rt);
    assert_eq!(text_of_key(&rt, "pr-title"), "ab cd ef next");
    let page = drawn_text(&rt);
    assert!(page.contains("Spec: ab cd ef next"), "{page}");
    assert!(page.contains("  indented"), "a longer text keeps its lines");
    for hidden in ['\u{202e}', '\u{200b}'] {
        assert!(!page.contains(hidden), "{hidden:?} in {page:?}");
    }
}

#[test]
fn the_title_of_a_pull_request_has_the_room_of_the_worktree_in_a_narrow_window() {
    let worktrees = |rt: &mut Runtime<AppState>| {
        rt.update(|s, _| s.worktrees = glintdiff_core::refs::sample_worktrees());
        settle(rt);
    };
    let (_fx, mut rt) = page_at(760.0, SamplePage::Branch, SampleHost::Answered);
    worktrees(&mut rt);
    assert!(shows(&rt, "toolbar-worktree-badge"));
    let (_fx, mut rt) = page_at(760.0, SamplePage::PullRequest, SampleHost::Answered);
    worktrees(&mut rt);
    assert!(!shows(&rt, "toolbar-worktree-badge"));
}

#[test]
fn the_number_of_a_pull_request_is_whole_in_a_narrow_title_bar() {
    // The widths of the repository, the number and the title, and where the name ends.
    let name_at = |width: f32| {
        let (_fx, mut rt) = page_at(width, SamplePage::PullRequest, SampleHost::Answered);
        rt.update(|s, _| {
            let mut external = s.external.clone();
            let pull_request = external.pull_request.as_mut().expect("a pull request");
            pull_request.title = "Fix the race between two token refreshes of one login".into();
            s.set_external(external);
            // The title bar names the repository while the strip does not.
            s.set_strip_for_scene(false);
        });
        // With the window's own buttons beside it, as on macOS.
        rt.set_titlebar_inset(78.0);
        settle(&mut rt);
        let title = rt.state.open_title().expect("a pull request is open");
        let button = element_rect(&rt, crate::frame_ui::NAME_BUTTON_KEY);
        let inside = |e: &rune::ElementInfo| {
            e.rect[0] >= button[0] && e.rect[1] + e.rect[3] <= button[1] + button[3]
        };
        let width_of = |text: &str| {
            let elements = rt.elements();
            let part = elements
                .iter()
                .find(|e| e.text.as_deref() == Some(text) && inside(e));
            part.unwrap_or_else(|| panic!("no {text:?}")).rect
        };
        let number = element_rect(&rt, "titlebar-number");
        let name = width_of(&title.name);
        assert!(number[0] + number[2] <= name[0], "they stand side by side");
        assert!(
            name[0] + name[2] <= button[0] + button[2],
            "inside the button"
        );
        (width_of(&title.repository)[2], number[2], name[2])
    };
    let (repository, number, name) = name_at(760.0);
    let (whole_repository, whole_number, whole_name) = name_at(1320.0);
    assert_eq!(number, whole_number);
    assert!(repository < whole_repository && name < whole_name);
    assert!(name > number, "the title is still there to read: {name}");
}

#[test]
fn a_question_that_wraps_stands_under_the_first_one() {
    let (_fx, rt) = page_at(760.0, SamplePage::PullRequest, SampleHost::Answered);
    let left = element_rect(&rt, "overview-questions")[0];
    let y = element_rect(&rt, "overview-ask-else")[1];
    let elements = rt.elements();
    let above = |key: &str| key.starts_with("overview-ask-") && key != "overview-ask-else";
    let first = elements
        .iter()
        .find(|e| e.key.as_deref().is_some_and(above) && e.rect[1] < y);
    assert!(first.is_some(), "it is on a line of its own here");
    // Its words, which have no border or fill around them.
    let words = elements
        .iter()
        .find(|e| e.text.as_deref() == Some("Ask something else"));
    assert_eq!(words.expect("its words").rect[0], left);
}

// ----- Between the page and the changes ---------------------------------------------------

/// A window on the long files with a pull request and its threads, reading line 220 of the
/// long one, then on the Overview, scrolled down. Where both are.
fn reading_then_overview(fx: &Fixture) -> (Runtime<AppState>, Reading, f32) {
    let (mut rt, _) = comment_jump_runtime(fx);
    rt.poll = Some(crate::poll_state);
    let mut context = github_threads_context(&rt);
    if let Some(pr) = &mut context.pull_request {
        pr.body = (1..=80).map(|i| format!("Paragraph {i}.\n\n")).collect();
        // A reload reads it from there.
        let ws = rt.state.workspace.as_ref().unwrap();
        ws.store.upsert_pr_cache(ws.session.id, pr).unwrap();
    }
    rt.update(|s, tx| {
        s.set_external(context);
        s.navigate_to_target(LONG.to_string(), 220, DiffSide::New, true, Some(tx));
    });
    settle(&mut rt);
    let place = reading(&rt);
    assert_eq!(place.0, LONG);
    text_key(&mut rt, "1");
    settle(&mut rt);
    let offset = scroll_overview(&mut rt);
    (rt, place, offset)
}

fn scroll_overview(rt: &mut Runtime<AppState>) -> f32 {
    let [x, y] = rect_center(element_rect(rt, OVERVIEW_SCROLL_KEY));
    rt.wheel(x, y, -260.0);
    settle(rt);
    let offset = overview_offset(rt);
    assert!(offset > 100.0, "{offset}");
    offset
}

#[test]
fn a_thread_leads_to_its_line_beside_the_form_that_was_open_and_back() {
    let fx = create_rows_fixture(0);
    let (mut rt, _, _) = reading_then_overview(&fx);
    text_key(&mut rt, "P");
    settle(&mut rt);
    let form = rt.state.side_form().expect("a form beside the changes");
    text_key(&mut rt, "1");
    settle(&mut rt);
    assert_eq!(rt.state.side_form(), None, "it is not on this page");

    let threads = rt.state.pr_threads();
    let at = |id: &str| threads.iter().position(|t| t.id == id).unwrap();
    let (on_line, elsewhere) = (at("gh-800"), at("gh-gone"));
    // A thread on a file that is not among the changes says so and moves nothing.
    click_shown(&mut rt, &format!("pr-thread-{elsewhere}"));
    assert_eq!(rt.state.tab(), WindowTab::Overview);
    let why = rt.state.status_message.clone().unwrap_or_default();
    assert!(why.contains("src/elsewhere.rs"), "{why}");

    let thread = format!("pr-thread-{on_line}");
    let key = thread.clone();
    rt.update(|_, tx| tx.scroll_into_view(key));
    settle(&mut rt);
    let offset = overview_offset(&rt);
    click(&mut rt, &thread);
    settle_frames(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some(LONG));
    assert_eq!(rt.state.cursor_line(), Some((DiffSide::New, 800)));
    let card = rt.state.diff_thread_key("gh-800").unwrap();
    assert!(row_is_visible(&rt, crate::preview::DIFF_SCROLL_KEY, &card));
    assert_eq!(rt.state.side_form(), Some(form), "what was typed is there");
    let place = reading(&rt);

    text_key(&mut rt, "1");
    settle(&mut rt);
    assert_eq!(overview_offset(&rt), offset);
    text_key(&mut rt, "2");
    settle(&mut rt);
    assert_eq!(reading(&rt), place);
}

#[test]
fn a_question_of_the_page_is_about_the_review_and_shows_in_place_of_a_form() {
    use glintdiff_core::assistant::chat::ChatEntry;

    let fx = create_rows_fixture(0);
    let (mut rt, _, _) = reading_then_overview(&fx);
    text_key(&mut rt, "P");
    text_key(&mut rt, "1");
    // No agent is started: the program does not exist, and the question stands all the same.
    rt.update(|s, _| {
        s.app_config.assistant.backend = AssistantBackend::Acp;
        s.app_config.assistant.acp.command = "/nowhere/opencode acp".into();
    });
    settle(&mut rt);
    click_shown(&mut rt, "overview-ask-summary");
    rt.update(|s, _| s.cancel_assistant());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.side_form(), None);
    assert!(rt.state.shows_panel_tab(InspectorTab::Assistant));
    let asked = |rt: &Runtime<AppState>| {
        let mut entries = rt.state.assistant.entries.iter().rev();
        entries
            .find_map(|entry| match entry {
                ChatEntry::User { text, about } => Some((text.clone(), about.clone())),
                _ => None,
            })
            .expect("a question")
    };
    let (text, about) = asked(&rt);
    assert!(text.starts_with("Summarize what this pull request changes"));
    assert_eq!(about, None, "not about the file that is in the pane");

    // A question asked there is about that file.
    rt.update(|s, _| {
        s.ask_assistant("Is it safe?");
        s.cancel_assistant();
    });
    let about = asked(&rt).1.expect("a file");
    assert_eq!(about.path, LONG);
}

#[test]
fn a_reload_and_settings_leave_the_page_and_the_changes_where_they_were() {
    let fx = create_rows_fixture(0);
    let (mut rt, place, offset) = reading_then_overview(&fx);
    let stays = |rt: &Runtime<AppState>, what: &str| {
        assert_eq!(rt.state.tab(), WindowTab::Overview, "{what}");
        assert_eq!(overview_offset(rt), offset, "{what}");
        assert!(rt.state.overview_facts().is_some(), "{what}");
    };
    std::fs::write(fx.config.repo_path.join("src/new.rs"), "fn added() {}\n").unwrap();
    text_key(&mut rt, "r");
    settle(&mut rt);
    stays(&rt, "after a reload");
    let listed = |s: &AppState| s.entries.iter().any(|e| e.stat.path == "src/new.rs");
    assert!(listed(&rt.state));

    // Settings covers the page: its keys are not the page's, and a setting that reads the diff
    // again does not lead to it.
    press(&mut rt, Key::Text(",".into()), command());
    settle(&mut rt);
    assert!(rt.state.settings.open);
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(rt.state.settings.open, "Enter is not the page's now");
    rt.update(|s, _| {
        let before = s.app_config.clone();
        s.app_config.diff.context_lines += 2;
        s.settings_applied(&before);
    });
    settle(&mut rt);
    rt.update(|s, _| s.close_settings());
    settle(&mut rt);
    stays(&rt, "after Settings");
    text_key(&mut rt, "2");
    settle(&mut rt);
    assert_eq!((reading(&rt).0, reading(&rt).1), (place.0, place.1));

    text_key(&mut rt, "1");
    settle(&mut rt);
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes, "Enter goes on");
}

// ----- Between the page and the commits ---------------------------------------------------

/// How the commits are left, and what that is called.
type Leave = (&'static str, fn(&mut AppState));

/// Presses the commit with `subject` on the page and says which one it is.
fn press_commit(rt: &mut Runtime<AppState>, subject: &str) -> String {
    let commits = &rt.state.workspace.as_ref().unwrap().context.commits;
    let commit = commits.iter().find(|commit| commit.summary == subject);
    let commit = commit.expect("a commit of the branch").clone();
    click_shown(rt, &format!("overview-commit-{}", commit.short_oid));
    settle(rt);
    commit.oid
}

/// The commit `oid` is open among the review's own commits, with the diff of one of its files.
fn is_open_in_the_reviews_list(rt: &Runtime<AppState>, oid: &str, when: &str) {
    let history = &rt.state.history;
    assert_eq!(rt.state.tab(), WindowTab::History, "{when}");
    assert!(!history.all_branches, "{when}");
    assert_eq!(history.open_oid(), Some(oid), "{when}");
    let own = history.own.as_ref().expect("the review's own commits");
    assert!(own.entries.iter().any(|entry| entry.oid == oid), "{when}");
    assert!(rt.state.commit_file_shown().is_some(), "{when}");
    let row = format!("commit-{oid}");
    assert!(
        row_is_visible(rt, crate::focus_ui::NAV_SCROLL_KEY, &row),
        "{when}"
    );
}

#[test]
fn a_commit_opens_in_the_list_of_the_review_however_that_was_narrowed() {
    use super::commits::history_fixture;

    let fx = history_fixture(3, 4);
    let mut rt = overview_of(&fx);
    let review = rt.state.config.target.clone();
    let oid = press_commit(&mut rt, "Own 2");
    is_open_in_the_reviews_list(&rt, &oid, "the first time");

    // A word that this commit has not, and what it builds on unfolded.
    let left: [Leave; 3] = [
        ("a filter", |s| {
            s.history.filter = rune::TextEdit::new("Own 1".to_string());
            s.apply_commit_filter();
        }),
        ("no merges", |s| s.toggle_merges()),
        ("the earlier commits", |s| s.toggle_before()),
    ];
    for (when, leave) in left {
        rt.update(move |s, _| leave(s));
        settle(&mut rt);
        text_key(&mut rt, "1");
        settle(&mut rt);
        let oid = press_commit(&mut rt, "Own 3");
        is_open_in_the_reviews_list(&rt, &oid, when);
        assert_eq!(rt.state.history.filter.text, "", "{when}");
        assert_eq!(rt.state.history.own.as_ref().unwrap().len(), 4, "{when}");
    }

    // A commit that was made after the list was read.
    let repo = &fx.config.repo_path;
    std::fs::write(repo.join("src/late.rs"), "pub fn late() {}\n").unwrap();
    git_in(repo, &["add", "."]);
    git_in(repo, &["commit", "-m", "Own 5"]);
    text_key(&mut rt, "1");
    text_key(&mut rt, "r");
    settle(&mut rt);
    let oid = press_commit(&mut rt, "Own 5");
    is_open_in_the_reviews_list(&rt, &oid, "one made since");

    // The whole list starts at its top, with the keyboard.
    press_commit_from_page(&mut rt, "Own 2");
    rt.update(|s, tx| {
        s.show_tab(WindowTab::Overview, Some(tx));
        s.show_commits();
    });
    settle(&mut rt);
    is_open_in_the_reviews_list(&rt, &oid, "the list");
    assert_eq!(rt.state.history.cursor, ListCursor::Commit(oid));
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    assert_eq!(rt.state.config.target, review, "the review stays open");
}

fn press_commit_from_page(rt: &mut Runtime<AppState>, subject: &str) -> String {
    text_key(rt, "1");
    settle(rt);
    press_commit(rt, subject)
}

#[test]
fn a_commit_that_is_left_before_it_is_read_is_there_when_the_commits_show_again() {
    let fx = super::commits::history_fixture(3, 4);
    let mut rt = overview_of(&fx);
    let commits = &rt.state.workspace.as_ref().unwrap().context.commits;
    let commit = commits.iter().find(|commit| commit.summary == "Own 2");
    let commit = commit.unwrap().clone();
    rt.update(|s, _| s.hold_answers());
    click_shown(&mut rt, &format!("overview-commit-{}", commit.short_oid));
    assert_eq!(rt.state.tab(), WindowTab::History);
    text_key(&mut rt, "1");
    super::code::deliver(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Overview, "nobody is sent back");
    text_key(&mut rt, "3");
    super::code::deliver(&mut rt);
    is_open_in_the_reviews_list(&rt, &commit.oid, "the second time");
}

#[test]
fn a_commit_shows_in_a_narrow_window_too_and_leads_back() {
    let fx = super::commits::history_fixture(3, 4);
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = Runtime::new(state, view, (760.0, 700.0), Env::new(true, 2.0));
    rt.on_key = Some(handle_key);
    rt.poll = Some(crate::poll_state);
    text_key(&mut rt, "1");
    settle(&mut rt);
    let offset = overview_offset(&rt);
    let oid = press_commit(&mut rt, "Own 2");
    is_open_in_the_reviews_list(&rt, &oid, "narrow");
    assert!(shows(&rt, crate::commits_ui::BACK_TO_REVIEW_KEY));

    // One step back is the review, and the page is as it was.
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    text_key(&mut rt, "1");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Overview);
    assert_eq!(overview_offset(&rt), offset);
}

/// What the page leads to is of the file as it is now, whichever version of it Code shows.
#[test]
fn a_comment_and_a_file_open_as_they_are_now_beside_an_older_version_in_code() {
    use super::code::{PARSER, code_on, is_on, versions_fixture};

    let fx = versions_fixture();
    let text = std::fs::read_to_string(fx.config.repo_path.join(PARSER)).unwrap();
    let line = text.lines().position(|line| line.contains("LINE_120:"));
    let line = line.unwrap() as u32 + 1;
    let mut rt = code_on(&fx, 250);
    rt.update(move |s, _| {
        let ws = s.workspace.as_ref().unwrap();
        let comment = NewComment {
            session_id: ws.session.id,
            path: Some(PARSER.into()),
            anchor_kind: AnchorKind::Line,
            side: DiffSide::New,
            start_line: Some(line),
            end_line: Some(line),
            hunk_hash: None,
            label: "question".into(),
            blocking: false,
            body: "Is this right?".into(),
            snippet: None,
        };
        ws.store.add_comment(&comment).unwrap();
        s.request_reload(crate::worker::AfterReload::Reloaded);
    });
    settle(&mut rt);
    let comment = format!("overview-comment-{}", rt.state.all_comments[0].id);
    for browsed in [false, true] {
        for link in [comment.as_str(), "overview-continue"] {
            let when = format!("{link}, with the files at the commit open: {browsed}");
            text_key(&mut rt, "4");
            settle(&mut rt);
            if !rt.state.file_time_open() {
                text_key(&mut rt, "H");
                settle(&mut rt);
            }
            while !rt.state.reads_old_version() {
                text_key(&mut rt, "<");
                settle(&mut rt);
            }
            if browsed {
                text_key(&mut rt, "g");
                text_key(&mut rt, "O");
                settle(&mut rt);
                assert!(rt.state.is_read_only_browse(), "{when}");
                press(&mut rt, Key::Escape, plain());
                settle(&mut rt);
            }
            text_key(&mut rt, "1");
            settle(&mut rt);
            click_shown(&mut rt, link);
            settle(&mut rt);
            assert_eq!(rt.state.tab(), WindowTab::Changes, "{when}");
            assert_eq!(rt.state.main_view_mode, MainViewMode::Diff, "{when}");
            assert!(!rt.state.reads_old_version(), "{when}");
            let shown = rt.state.focused.as_ref().map(|f| f.stat.path.as_str());
            assert_eq!(shown, rt.state.shown_path(), "{when}");
            if link == comment {
                is_on(&rt, 120, &when);
            }

            // Code still has the version the reader left there.
            text_key(&mut rt, "4");
            settle(&mut rt);
            assert!(rt.state.reads_old_version(), "{when}");
            is_on(&rt, 250, &format!("back in Code, {when}"));
        }
    }
}

#[test]
fn a_filter_of_the_commits_does_not_go_without_a_word() {
    let fx = super::commits::history_fixture(3, 4);
    let mut rt = overview_of(&fx);
    let gone = "These are the commits of this review: the filter was taken out.";
    type Leave = fn(&mut AppState);
    let left: [(Option<&str>, Leave); 4] = [
        (None, |_| {}),
        (Some(gone), |s| {
            s.history.filter = rune::TextEdit::new("Base".to_string());
            s.apply_commit_filter();
        }),
        (Some(gone), |s| s.toggle_merges()),
        (None, |s| s.toggle_before()),
    ];
    for (at, (said, leave)) in left.into_iter().enumerate() {
        text_key(&mut rt, "3");
        settle(&mut rt);
        rt.update(move |s, _| leave(s));
        settle(&mut rt);
        text_key(&mut rt, "1");
        settle(&mut rt);
        rt.update(|s, _| s.status_message = None);
        press_commit(&mut rt, "Own 2");
        assert_eq!(rt.state.status_message.as_deref(), said, "{at}");
    }
}

#[test]
fn a_file_that_is_gone_after_the_reload_it_was_pressed_in_is_said_to_be() {
    let fx = four_files();
    for gone in [true, false] {
        let mut rt = overview_of(&fx);
        let path = fx.config.repo_path.join("src/c.rs");
        let changed = std::fs::read_to_string(&path).unwrap();
        if gone {
            git_in(
                &fx.config.repo_path,
                &["checkout", "feat/four", "--", "src/c.rs"],
            );
        }
        rt.update(|s, _| s.hold_answers());
        text_key(&mut rt, "r");
        click_shown(&mut rt, &file_key("src/c.rs"));
        assert!(rt.state.is_reloading());
        let mut any = true;
        while any {
            rt.update(|s, _| any = s.release_answer());
            settle(&mut rt);
        }
        std::fs::write(&path, changed).unwrap();
        let said = rt.state.status_message.as_deref();
        if gone {
            let gone = "Reloaded repository. src/c.rs is not in the review any more.";
            assert_eq!(said, Some(gone));
            assert_eq!(rt.state.shown_path(), Some("src/a.rs"));
        } else {
            assert_eq!(said, Some("Reloaded repository."));
            assert_eq!(rt.state.shown_path(), Some("src/c.rs"));
        }
    }
}

#[test]
fn what_is_not_known_is_not_said_to_be_none_and_a_cut_list_names_no_number() {
    let (_fx, mut rt) = page_of(SamplePage::Branch, SampleHost::Answered);
    rt.update(|s, _| {
        let context = &mut s.workspace.as_mut().unwrap().context;
        let one = context.commits[0].clone();
        context.commits = (0..200)
            .map(|n| glintdiff_core::git::CommitSummary {
                oid: format!("{n:040}"),
                short_oid: format!("{n:08}"),
                ..one.clone()
            })
            .collect();
        context.commits_cut = true;
        let facts = s.overview.facts.as_mut().unwrap();
        facts.uncommitted.clear();
        facts.uncommitted_total = 0;
        facts.uncommitted_unknown = true;
        s.external_changed();
    });
    settle(&mut rt);
    let page = said(&rt);
    assert!(page.contains("more than 200 commits ahead of"), "{page}");
    assert!(!page.contains("all 200"), "{page}");
    let all = activity_label(&rt, "overview-all-commits");
    assert_eq!(all.as_deref(), Some("Show all commits"));
    assert!(page.contains("uncommitted files not known"), "{page}");
    assert!(page.contains(overview::UNCOMMITTED_UNKNOWN), "{page}");
}

#[test]
fn the_cards_of_threads_and_comments_have_a_name_and_open_with_enter() {
    let fx = create_fixture();
    // The row of the list the card is in has its key too.
    let name_of = |rt: &Runtime<AppState>, key: &str| {
        let mut all = rt.elements().into_iter();
        let card = all.find(|e| e.key.as_deref() == Some(key) && e.role == "button");
        card.and_then(|card| card.label)
            .unwrap_or_else(|| panic!("no card {key}"))
    };
    let mut rt = overview_of(&fx);
    rt.update(|s, _| {
        let ws = s.workspace.as_ref().unwrap();
        let comment = NewComment {
            session_id: ws.session.id,
            path: Some(PRICING.into()),
            anchor_kind: AnchorKind::Line,
            side: DiffSide::New,
            start_line: Some(2),
            end_line: Some(2),
            hunk_hash: None,
            label: "question".into(),
            blocking: false,
            body: "Is it [this one](https://example.com/one)?".into(),
            snippet: None,
        };
        ws.store.add_comment(&comment).unwrap();
        s.request_reload(crate::worker::AfterReload::Reloaded);
    });
    settle(&mut rt);
    let key = format!("overview-comment-{}", rt.state.all_comments[0].id);
    let name = format!("Your comment (Question) on {PRICING}:2");
    assert_eq!(name_of(&rt, &key), name);
    rt.update(|s, _| s.select_file(PRICING_TEST));
    text_key(&mut rt, "1");
    settle(&mut rt);

    // The link in it is a stop of its own, and Enter on it does not open the card.
    tab_to(&mut rt, &key);
    press(&mut rt, Key::Tab, plain());
    let focused = rt.elements().into_iter().find(|e| e.focused && !e.exiting);
    assert_eq!(focused.map(|e| e.role.to_string()).as_deref(), Some("link"));
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Overview);
    press(
        &mut rt,
        Key::Tab,
        Mods {
            shift: true,
            ..plain()
        },
    );
    assert_eq!(focused_key(&rt).as_deref(), Some(&*key));
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some(PRICING));

    let (_fx, mut rt) = page_of(SamplePage::PullRequest, SampleHost::Answered);
    let first = rt.state.overview_page().open_threads[0];
    let thread = &rt.state.external.pull_request.as_ref().unwrap().threads[first];
    let place = glintdiff_core::review_threads::location_label(thread);
    let expected = format!("Thread by {} on {place}", thread.comments[0].author);
    let key = format!("pr-thread-{first}");
    assert_eq!(name_of(&rt, &key), expected);
    tab_to(&mut rt, &key);
}

#[test]
fn a_folded_description_is_built_no_further_than_it_shows() {
    let (_fx, mut rt) = page_at(760.0, SamplePage::PullRequest, SampleHost::Answered);
    let before = rt.elements().len();
    rt.update(|s, _| {
        let mut external = s.external.clone();
        let pr = external.pull_request.as_mut().unwrap();
        pr.body = "- Bumps `a-package` to the next version\n".repeat(1500);
        s.set_external(external);
    });
    settle(&mut rt);
    let items = |rt: &Runtime<AppState>| said(rt).matches("to the next version").count();
    let folded = items(&rt);
    assert!((15..=60).contains(&folded), "{folded} items");
    assert!(rt.elements().len() < before + 400);
    let shown = element_rect(&rt, "overview-description-text")[3];
    assert_eq!(shown, 300.0, "as tall as it was");
    click_shown(&mut rt, "overview-description-more");
    assert_eq!(items(&rt), 1500);
    click_shown(&mut rt, "overview-description-more");
    assert_eq!(items(&rt), folded);
}

/// A press on a file does what a press on its group does: the list shows the file too.
#[test]
fn a_press_on_a_file_brings_it_into_the_list() {
    let fx = create_fixture();
    let repo = &fx.config.repo_path;
    std::fs::write(repo.join("Cargo.lock"), "[[package]]\n").unwrap();
    git_in(repo, &["add", "."]);
    git_in(repo, &["commit", "-m", "Lock"]);
    // Not committed, so it is named in that list too.
    std::fs::write(repo.join("Cargo.lock"), "[[package]] # 2\n").unwrap();
    let generated = TriageBucket::GeneratedOrBinary;
    for key in [
        file_key("Cargo.lock"),
        group_key(generated),
        "overview-uncommitted-0".to_string(),
    ] {
        let mut rt = window_of(&fx);
        assert!(rt.state.collapsed_buckets.contains(&generated));
        text_key(&mut rt, "1");
        settle(&mut rt);
        if !shows(&rt, &key) {
            // A group of one file is one row, with the key of either.
            assert_ne!(key, "overview-uncommitted-0");
            continue;
        }
        click_shown(&mut rt, &key);
        assert_eq!(rt.state.shown_path(), Some("Cargo.lock"), "{key}");
        assert!(is_in_sight(&rt, "Cargo.lock"), "{key}");
        assert_eq!(rt.state.status_message, None, "{key}");
    }

    // A filter that hides the file goes, and not without a word.
    let mut rt = window_of(&fx);
    rt.update(|s, _| {
        s.tree_filter_path.text = "lock".to_string();
        s.sync_tree_filter_path();
    });
    text_key(&mut rt, "1");
    settle(&mut rt);
    let key = [file_key(PRICING), group_key(SOURCE)];
    let key = key.iter().find(|key| shows(&rt, key)).expect("its row");
    click_shown(&mut rt, key);
    assert_eq!(rt.state.shown_path(), Some(PRICING));
    assert!(is_in_sight(&rt, PRICING));
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert_eq!(said, "The list shows every changed file again.");
}
