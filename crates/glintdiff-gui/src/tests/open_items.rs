//! The strip's open items: what is listed, going from one to another and back to where the
//! reader was, and closing them.

use std::path::PathBuf;

use super::frame::{commit_reading, commit_with_long_message, overview_offset, read_long_commit};
use super::*;
use crate::frame_ui::WindowTab;
use crate::open_items::OpenItem;
use crate::strip_ui::{CLOSE_ITEM, OpenKind, SHOW_ITEM, open_item_key};

/// A repository with a long changed file, checked out on a branch, and a worktree of it on
/// `feat/linked` with the same long file changed.
pub(super) fn open_work_fixture() -> (Fixture, PathBuf) {
    let fx = create_worktree_fixture();
    let linked = fx._dir.path().join("linked");
    let mut long = String::from("pub fn discount(price: i64, pct: i64) -> i64 {\n");
    for i in 0..400 {
        long.push_str(&format!("    let step_{i} = price + {i};\n"));
    }
    long.push_str("    price\n}\n");
    std::fs::write(fx.config.repo_path.join(PRICING), &long).unwrap();
    std::fs::write(linked.join(PRICING), &long).unwrap();
    (fx, linked)
}

/// The answer to fetching `key`, which the fixture has fetched already.
fn opened(
    fx: &Fixture,
    key: &glintdiff_core::pull_request::PullRequestKey,
) -> glintdiff_core::pull_request::OpenedPullRequest {
    glintdiff_core::pull_request::OpenedPullRequest {
        key: key.clone(),
        target: key.target(),
        pull_request: rt_pull_request(fx, key),
        head_oid: "0123456789abcdef0123456789abcdef01234567".into(),
        head_in_fork: false,
        notices: Vec::new(),
    }
}

fn names(s: &AppState) -> Vec<String> {
    s.open_items
        .items()
        .iter()
        .map(|item| item.title.name.clone())
        .collect()
}

pub(super) fn active(s: &AppState) -> &OpenItem {
    let id = s.open_items.active().expect("an item is on screen");
    s.open_items.get(id).expect("the active item is listed")
}

pub(super) fn id_of(s: &AppState, name: &str) -> u64 {
    s.open_items
        .items()
        .iter()
        .find(|item| item.title.name == name)
        .unwrap_or_else(|| panic!("no item {name}: {:?}", names(s)))
        .id
}

/// Where the pane is: its file, the cursor's line, and the row at its top with how far it is
/// scrolled into it.
pub(super) type Reading = (String, Option<(DiffSide, u32)>, Option<(String, f64)>);

pub(super) fn reading(rt: &Runtime<AppState>) -> Reading {
    let place = rt.state.main_place().expect("a file is in the pane");
    (place.path.clone(), rt.state.cursor_line(), place.top)
}

/// Puts the cursor on `line` and scrolls the pane a little past where that left it.
pub(super) fn read_at(rt: &mut Runtime<AppState>, scroll: &'static str, line: u32) {
    let path = rt.state.shown_path().expect("a file").to_string();
    rt.update(move |s, tx| s.navigate_to_target(path, line, DiffSide::New, true, Some(tx)));
    settle(rt);
    let [x, y] = rect_center(element_rect(rt, scroll));
    rt.wheel(x, y, -57.0);
    settle(rt);
}

#[test]
fn an_item_comes_back_at_its_tab_file_line_and_scroll_position() {
    use crate::preview::{DIFF_SCROLL_KEY, SOURCE_SCROLL_KEY};

    let (fx, linked) = open_work_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    assert_eq!(names(&rt.state), ["feat/safe-discount"]);

    // Changes, far down a long diff.
    read_at(&mut rt, DIFF_SCROLL_KEY, 220);
    let first = reading(&rt);
    assert_eq!(first.1, Some((DiffSide::New, 220)));
    assert!(first.2.as_ref().is_some_and(|(_, into)| *into > 0.0));

    // Another worktree opens as an item of its own, at its changes, and is read in Code.
    rt.update(|s, _| s.open_worktree_repository(linked.clone()));
    settle(&mut rt);
    assert_eq!(names(&rt.state), ["feat/safe-discount", "feat/linked"]);
    assert_eq!(active(&rt.state).title.kind, OpenKind::Worktree);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    text_key(&mut rt, "3");
    settle(&mut rt);
    read_at(&mut rt, SOURCE_SCROLL_KEY, 310);
    let second = reading(&rt);

    // `⌘1` and `⌘2` go back and forth, each to where it was.
    for _ in 0..2 {
        press(&mut rt, Key::Text("1".into()), command());
        settle(&mut rt);
        assert_eq!(active(&rt.state).title.name, "feat/safe-discount");
        assert_eq!(rt.state.tab(), WindowTab::Changes);
        assert_eq!(reading(&rt), first);
        press(&mut rt, Key::Text("2".into()), command());
        settle(&mut rt);
        assert_eq!(active(&rt.state).title.name, "feat/linked");
        assert_eq!(rt.state.tab(), WindowTab::Code);
        assert_eq!(reading(&rt), second);
    }
    assert_eq!(rt.state.open_items.items().len(), 2, "nothing opened twice");

    // The tab that was not on screen keeps its place as well.
    text_key(&mut rt, "2");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some(PRICING));
}

#[test]
fn a_pull_request_and_the_checked_out_branch_are_two_items_of_one_repository() {
    let fx = create_fixture();
    let key = fetch_pull_request_locally(&fx);
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    rt.update(|s, _| s.request_target_switch(key.target()));
    settle(&mut rt);

    let item = active(&rt.state);
    assert_eq!(item.title.kind, OpenKind::PullRequest(7));
    assert_eq!(item.title.name, "feat: clamp discount percentage");
    let status = rt.state.item_status(item);
    assert_eq!((status.reviewed, status.total), (0, 2));

    // One file is reviewed there, and the other one is on screen.
    rt.update(|s, _| s.select_file(PRICING_TEST));
    settle(&mut rt);
    text_key(&mut rt, "v");
    settle(&mut rt);
    assert_eq!(rt.state.item_status(active(&rt.state)).reviewed, 1);
    let shown = rt.state.shown_path().map(str::to_string);

    // The branch has its own part of the work on screen, which is still one item.
    press(&mut rt, Key::Text("1".into()), command());
    settle(&mut rt);
    rt.update(|s, _| s.request_target_switch(DiffTarget::UncommittedOnly));
    settle(&mut rt);
    assert_eq!(rt.state.open_items.items().len(), 2);
    text_key(&mut rt, "1");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Overview);

    // The strip goes on saying how far the pull request has come while it is not loaded.
    let tile = open_item_key(id_of(&rt.state, "feat: clamp discount percentage"));
    let label = labelled(&rt, &tile);
    assert!(
        label.contains("#7") && label.contains("1 of 2 files"),
        "{label}"
    );
    click(&mut rt, &tile);
    settle(&mut rt);
    assert_eq!(rt.state.config.target, key.target());
    assert_eq!(rt.state.shown_path().map(str::to_string), shown);

    // Back on the branch: its Overview, and the part of the work that was compared.
    press(&mut rt, Key::Text("1".into()), command());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Overview);
    assert_eq!(rt.state.config.target, DiffTarget::UncommittedOnly);
    text_key(&mut rt, "2");
    settle(&mut rt);
    assert_eq!(rt.state.shown_path(), Some(PRICING), "a file shows");
}

fn labelled(rt: &Runtime<AppState>, key: &str) -> String {
    accessible(rt, key).1
}

#[test]
fn history_comes_back_with_its_commit_and_the_row_of_the_list() {
    let (fx, linked) = open_work_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    text_key(&mut rt, "4");
    settle(&mut rt);
    text_key(&mut rt, "j");
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    let commit = |s: &AppState| s.history.inspector.as_ref().map(|c| c.detail.oid.clone());
    let opened = commit(&rt.state);
    assert!(opened.is_some());
    assert_eq!(rt.state.history.cursor, 1);

    rt.update(|s, _| s.open_worktree_repository(linked));
    settle(&mut rt);
    assert!(rt.state.history.is_empty(), "the other history is let go");
    press(&mut rt, Key::Text("1".into()), command());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
    assert_eq!(rt.state.history.cursor, 1);
    assert_eq!(commit(&rt.state), opened);

    // Left again from another tab, History still has its place.
    text_key(&mut rt, "2");
    settle(&mut rt);
    press(&mut rt, Key::Text("2".into()), command());
    settle(&mut rt);
    press(&mut rt, Key::Text("1".into()), command());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    text_key(&mut rt, "4");
    settle(&mut rt);
    assert_eq!(rt.state.history.cursor, 1);
    assert_eq!(commit(&rt.state), opened);
}

#[test]
fn unsent_text_is_asked_about_before_another_item_shows() {
    let (fx, linked) = open_work_fixture();
    {
        let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
        settle(&mut rt);
        rt.update(|s, _| s.open_worktree_repository(linked));
        settle(&mut rt);
        rt.update(|s, _| s.assistant_input = rune::TextEdit::new("a question not yet sent"));
        settle(&mut rt);

        // Another working tree: the question comes, and keeping the text changes nothing.
        press(&mut rt, Key::Text("1".into()), command());
        settle(&mut rt);
        assert!(rt.state.switch_awaits_answer());
        press(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        assert_eq!(active(&rt.state).title.name, "feat/linked");
        assert_eq!(rt.state.assistant_input.text, "a question not yet sent");

        // Closing the item asks as well, and it stays when the text is kept.
        let id = active(&rt.state).id;
        rt.update(|s, _| s.close_item(id));
        settle(&mut rt);
        assert!(rt.state.switch_awaits_answer());
        press(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        press(&mut rt, Key::Text("1".into()), command());
        settle(&mut rt);
        press(&mut rt, Key::Tab, plain());
        press(&mut rt, Key::Enter, plain());
        settle(&mut rt);
        assert_eq!(active(&rt.state).title.name, "feat/safe-discount");
        assert!(rt.state.assistant_input.text.is_empty());
        assert_eq!(rt.state.open_items.items().len(), 2, "it was not closed");
    }

    // From a pull request the parts of the checked-out work are another review.
    let fx = create_fixture();
    let key = fetch_pull_request_locally(&fx);
    let mut rt = window_runtime(AppState::from_config(
        GuiConfig {
            target: key.target(),
            ..fx.config.clone()
        },
        false,
    ));
    settle(&mut rt);
    rt.update(|s, _| s.assistant_input = rune::TextEdit::new("not yet sent"));
    settle(&mut rt);
    rt.update(|s, _| s.request_target_switch(DiffTarget::CommittedOnly));
    settle(&mut rt);
    assert!(rt.state.switch_awaits_answer());
    assert_eq!(rt.state.config.target, key.target());
    assert_eq!(rt.state.assistant_input.text, "not yet sent");
}

#[test]
fn a_fetched_pull_request_asks_before_it_replaces_a_review_with_unsent_text() {
    let fx = create_fixture();
    let key = fetch_pull_request_locally(&fx);
    let opened = || opened(&fx, &key);
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    rt.update(|s, _| {
        s.assistant_input = rune::TextEdit::new("not yet sent");
        s.open_pull_request_prompt();
        s.open_pr.fetching = Some("#7".into());
        s.finish_open_pull_request(Ok(opened()));
    });
    settle(&mut rt);
    assert!(rt.state.switch_awaits_answer());
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(rt.state.config.target, DiffTarget::BranchAndWorkingTree);
    assert_eq!(rt.state.assistant_input.text, "not yet sent");
    assert!(rt.state.open_pr.fetching.is_none());
    assert_eq!(rt.state.open_items.items().len(), 1);

    rt.update(|s, _| s.finish_open_pull_request(Ok(opened())));
    settle(&mut rt);
    press(&mut rt, Key::Tab, plain());
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.config.target, key.target());
    assert_eq!(rt.state.open_items.items().len(), 2);
}

/// `--pr 7 --mode since-review`, stopped: the next pull request is another question.
#[test]
fn the_part_asked_for_with_a_pull_request_goes_when_its_fetch_is_stopped() {
    use glintdiff_core::review_scope::RangePart;

    let fx = create_fixture();
    let key = fetch_pull_request_locally(&fx);
    for stopped in [false, true] {
        let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
        settle(&mut rt);
        rt.update(|s, _| {
            s.open_pull_request_prompt();
            s.open_pr.part = RangePart::SinceReview;
            s.open_pr.fetching = Some("#7".into());
        });
        if stopped {
            rt.update(|s, _| s.close_open_pull_request());
        }
        let opened = opened(&fx, &key);
        rt.update(|s, _| s.finish_open_pull_request(Ok(opened)));
        settle(&mut rt);
        let part = if stopped {
            RangePart::All
        } else {
            RangePart::SinceReview
        };
        assert_eq!(rt.state.config.target, key.target().with_part(part));
    }
}

#[test]
fn closing_an_item_takes_it_out_of_the_strip_and_shows_the_one_beside_it() {
    let (fx, linked) = open_work_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    rt.update(|s, _| s.open_worktree_repository(linked.clone()));
    settle(&mut rt);
    let (first, second) = (
        id_of(&rt.state, "feat/safe-discount"),
        id_of(&rt.state, "feat/linked"),
    );

    // One that is not on screen just goes, from the menu of a right click.
    let [x, y] = rect_center(element_rect(&rt, &open_item_key(first)));
    secondary_click_at(&mut rt, (x, y));
    let menu = rt.popup_menu().expect("the item's menu");
    assert!(menu.find(SHOW_ITEM).is_some());
    assert!(menu.find(CLOSE_ITEM).is_some());
    rt.resolve_popup(Some(CLOSE_ITEM)).unwrap();
    settle(&mut rt);
    assert_eq!(names(&rt.state), ["feat/linked"]);
    assert_eq!(rt.state.open_items.active(), Some(second));
    assert!(fx.config.repo_path.join(PRICING).exists());

    // The one on screen gives way to the one beside it.
    rt.update(|s, _| s.open_repository(fx.config.repo_path.clone()));
    settle(&mut rt);
    let first = id_of(&rt.state, "feat/safe-discount");
    rt.update(|s, _| s.close_item(first));
    settle(&mut rt);
    assert_eq!(names(&rt.state), ["feat/linked"]);
    assert_eq!(rt.state.open_items.active(), Some(second));
    assert!(rt.state.workspace.is_some());

    // After the last one Home shows, with an empty strip.
    rt.update(|s, _| s.close_item(second));
    settle(&mut rt);
    assert!(rt.state.open_items.items().is_empty());
    assert!(rt.state.workspace.is_none());
    assert!(rt.state.shows_home());
    assert!(linked.join(PRICING).exists());
}

#[test]
fn closing_the_repository_keeps_the_other_items_and_home_goes_back_to_them() {
    let (fx, linked) = open_work_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    rt.update(|s, _| s.open_worktree_repository(linked));
    settle(&mut rt);
    rt.update(|s, _| s.close_repository());
    settle(&mut rt);
    assert_eq!(names(&rt.state), ["feat/safe-discount"]);
    assert_eq!(rt.state.open_items.active(), None);
    press(&mut rt, Key::Text("1".into()), command());
    settle(&mut rt);
    assert_eq!(active(&rt.state).title.name, "feat/safe-discount");
    assert_eq!(rt.state.shown_path(), Some(PRICING));

    // Under Home the item is still open: its tile is the way back.
    text_key(&mut rt, "Q");
    settle(&mut rt);
    assert!(rt.state.shows_home());
    let tile = open_item_key(active(&rt.state).id);
    click(&mut rt, &tile);
    settle(&mut rt);
    assert!(!rt.state.shows_home());
}

#[test]
fn an_item_whose_folder_is_gone_says_so_and_the_review_stays() {
    let (fx, linked) = open_work_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    rt.update(|s, _| s.open_worktree_repository(linked.clone()));
    settle(&mut rt);
    press(&mut rt, Key::Text("1".into()), command());
    settle(&mut rt);
    std::fs::rename(&linked, linked.with_extension("moved")).unwrap();

    press(&mut rt, Key::Text("2".into()), command());
    settle(&mut rt);
    let status = rt.state.status_message.clone().unwrap_or_default();
    assert!(status.contains("Close it in the strip"), "{status}");
    assert_eq!(active(&rt.state).title.name, "feat/safe-discount");
    // Closing the one on screen would lead there: it stays open instead.
    let first = active(&rt.state).id;
    rt.update(|s, _| s.close_item(first));
    settle(&mut rt);
    assert_eq!(rt.state.open_items.items().len(), 2);
    assert_eq!(rt.state.open_items.active(), Some(first));
}

#[test]
fn an_item_left_before_its_changes_are_listed_keeps_its_place() {
    let (fx, linked) = open_work_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.select_file(PRICING_TEST);
    state.open_worktree_repository(linked);
    let (first, second) = (id_of(&state, "feat/safe-discount"), active(&state).id);
    let mut state = state.load_in_background();

    // There and away again before the worker has said anything.
    state.switch_to_item(first);
    state.wait_for_repository_open();
    assert_eq!(state.open_items.active(), Some(first));
    assert!(state.entries.is_empty(), "nothing is listed yet");
    state.switch_to_item(second);
    state.wait_for_repository_open();
    state.settle();
    state.switch_to_item(first);
    state.wait_for_repository_open();
    state.settle();
    assert_eq!(state.shown_path(), Some(PRICING_TEST));
}

#[test]
fn a_repository_opened_for_a_pull_request_leaves_no_item_of_its_own() {
    let fx = create_fixture();
    let key = fetch_pull_request_locally(&fx);
    let other = create_fixture();
    let mut state = AppState::from_config(other.config.clone(), false);
    state.open_pr.starter = offline_opening;
    state.open_repository_for(fx.config.repo_path.clone(), "7".parse().unwrap());
    assert_eq!(names(&state), ["feat/safe-discount", "main"]);
    let opened = opened(&fx, &key);
    state.finish_open_pull_request(Ok(opened));
    assert_eq!(
        names(&state),
        ["feat/safe-discount", "feat: clamp discount percentage"]
    );
}

#[test]
fn an_agent_that_waits_shows_on_its_item() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    let tile = open_item_key(active(&rt.state).id);
    assert!(!labelled(&rt, &tile).contains("agent waits"));
    rt.update(|s, _| {
        s.code_assistant.begin_turn("Rename the function.");
        s.code_assistant.apply(&edit_request(1, true));
    });
    settle(&mut rt);
    assert!(rt.state.item_status(active(&rt.state)).waiting);
    assert!(labelled(&rt, &tile).contains("an agent waits for your answer"));
}

#[test]
fn an_item_is_a_name_and_a_few_numbers() {
    // What an item keeps does not grow with its review: no file, diff or list of changes.
    assert!(std::mem::size_of::<OpenItem>() < 2_048);
}

/// A fetched pull request whose description is far longer than the window, with an open
/// review thread.
pub(super) fn long_pull_request(fx: &Fixture) -> glintdiff_core::pull_request::PullRequestKey {
    use glintdiff_core::providers::{PrReviewThread, PrThreadComment};

    let key = fetch_pull_request_locally(fx);
    let mut pull_request = rt_pull_request(fx, &key);
    pull_request.body = (1..=200)
        .map(|i| format!("Paragraph {i} of the description.\n\n"))
        .collect();
    pull_request.threads = vec![PrReviewThread {
        id: "PRRT_1".into(),
        path: PRICING.into(),
        line: Some(2),
        comments: vec![PrThreadComment {
            id: "PRRC_1".into(),
            author: "reviewer".into(),
            body: "Why clamp it here?".into(),
            ..Default::default()
        }],
        ..Default::default()
    }];
    let ws = glintdiff_core::ReviewWorkspace::open(&fx.config.repo_path, None, key.target())
        .expect("the pull request opens");
    ws.store
        .upsert_pr_cache(ws.session.id, &pull_request)
        .unwrap();
    key
}

/// A window with Changes far down the long file and Code on another one, on `tab`.
pub(super) fn reading_two_files(fx: &Fixture, tab: WindowTab) -> (Runtime<AppState>, [Reading; 2]) {
    use crate::preview::DIFF_SCROLL_KEY;

    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    read_at(&mut rt, DIFF_SCROLL_KEY, 220);
    let changes = reading(&rt);
    text_key(&mut rt, "3");
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file(PRICING_TEST, true));
    settle(&mut rt);
    let code = reading(&rt);
    assert_ne!(changes.0, code.0);
    text_key(&mut rt, tab.digit());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), tab);
    (rt, [changes, code])
}

/// Checks that the item on screen is on `tab`, with Changes and Code where `places` says.
pub(super) fn is_back(rt: &mut Runtime<AppState>, tab: WindowTab, places: &[Reading; 2]) {
    assert_eq!(rt.state.tab(), tab);
    let order = match tab {
        WindowTab::Code => [("3", 1), ("2", 0)],
        _ => [("2", 0), ("3", 1)],
    };
    for (digit, at) in order {
        text_key(rt, digit);
        settle(rt);
        assert_eq!(reading(rt), places[at], "{digit} from {tab:?}");
    }
}

#[test]
fn a_comparison_leaves_the_item_at_the_tab_and_the_files_it_was_on() {
    let (fx, _linked) = open_work_fixture();
    for tab in WindowTab::ALL {
        let (mut rt, places) = reading_two_files(&fx, tab);
        // The worktree's row of the switcher, compared.
        press(&mut rt, Key::Text("l".into()), command());
        rt.update(|s, _| s.open_pr.input = rune::TextEdit::new("linked"));
        settle(&mut rt);
        press(&mut rt, Key::Enter, command());
        settle(&mut rt);
        assert_eq!(active(&rt.state).title.kind, OpenKind::Comparison);
        assert_eq!(rt.state.tab(), WindowTab::Changes, "from {tab:?}");
        press(&mut rt, Key::Text("1".into()), command());
        settle(&mut rt);
        assert_eq!(active(&rt.state).title.name, "feat/safe-discount");
        is_back(&mut rt, tab, &places);
    }
}

#[test]
fn a_comparison_that_is_not_found_moves_nothing() {
    let (fx, _linked) = open_work_fixture();
    for tab in WindowTab::ALL {
        let (mut rt, places) = reading_two_files(&fx, tab);
        rt.update(|s, _| {
            s.compare_in_review(
                DiffTarget::Range {
                    base: "main".into(),
                    head: "refs/heads/not-there".into(),
                    name: Some("not-there".into()),
                    part: glintdiff_core::review_scope::RangePart::All,
                },
                "Comparing not-there with main.".into(),
            );
        });
        settle(&mut rt);
        let status = rt.state.status_message.clone().unwrap_or_default();
        assert!(status.starts_with("Reload failed"), "{status}");
        assert_eq!(rt.state.open_items.items().len(), 1);
        assert_eq!(rt.state.config.target, DiffTarget::BranchAndWorkingTree);
        is_back(&mut rt, tab, &places);
    }
}

#[test]
fn a_commit_opened_from_a_comparison_asks_and_leaves_it_where_it_was() {
    let (fx, _linked) = open_work_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    let key = rt
        .state
        .worktrees
        .iter()
        .find(|worktree| !worktree.is_current)
        .map(|worktree| worktree.key())
        .expect("the linked worktree");
    rt.update(move |s, _| s.compare_worktree(&key));
    settle(&mut rt);
    text_key(&mut rt, "4");
    settle(&mut rt);
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    let oid = rt
        .state
        .history
        .inspector
        .as_ref()
        .expect("a commit")
        .detail
        .oid
        .clone();
    rt.update(|s, _| s.assistant_input = rune::TextEdit::new("not yet sent"));

    // The commit is a part of the checked-out work, which is another review.
    rt.update(|s, _| s.commit_open_in_review());
    settle(&mut rt);
    assert!(rt.state.switch_awaits_answer());
    assert_eq!(rt.state.tab(), WindowTab::History);
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(rt.state.assistant_input.text, "not yet sent");
    assert_eq!(rt.state.tab(), WindowTab::History);

    rt.update(|s, _| s.open_commit_in_review_at(oid.clone(), Some(PRICING.into())));
    settle(&mut rt);
    rt.update(|s, _| s.confirm_switch());
    settle(&mut rt);
    assert_eq!(
        rt.state.config.target,
        DiffTarget::SingleCommit { rev: oid.clone() }
    );
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some(PRICING));

    // The comparison still has its commit open.
    press(&mut rt, Key::Text("2".into()), command());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::History);
    let opened = rt
        .state
        .history
        .inspector
        .as_ref()
        .map(|c| c.detail.oid.clone());
    assert_eq!(opened, Some(oid));
}

#[test]
fn a_reply_that_was_put_aside_is_asked_about_before_its_review_is_left() {
    use crate::thread_actions_ui::THREAD_REPLY_INPUT_KEY;
    const REPLY: &str = "The reply to a GitHub thread you are writing";

    let fx = create_fixture();
    let key = long_pull_request(&fx);
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    let target = key.target();
    rt.update(move |s, _| s.request_target_switch(target));
    settle(&mut rt);
    rt.update(|s, _| s.open_thread_reply("PRRT_1"));
    settle(&mut rt);
    assert!(rt.find(THREAD_REPLY_INPUT_KEY).is_some());
    rt.update(|s, _| s.thread_reply = rune::TextEdit::new("Because callers pass 120."));
    press(&mut rt, Key::Escape, plain());
    rt.update(|s, _| s.cancel_thread_dialog());
    settle(&mut rt);
    assert!(rt.state.thread_dialog.is_none());
    assert_eq!(rt.state.unsaved_drafts(), [REPLY]);

    // Keeping it keeps the review and the reply.
    press(&mut rt, Key::Text("1".into()), command());
    settle(&mut rt);
    assert!(rt.state.switch_awaits_answer());
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(rt.state.config.target, key.target());
    assert_eq!(
        rt.state.thread_actions.kept_reply("PRRT_1"),
        Some("Because callers pass 120.")
    );

    // Closing its item asks as well, and so does quitting.
    let id = active(&rt.state).id;
    rt.update(move |s, _| s.close_item(id));
    settle(&mut rt);
    assert!(rt.state.switch_awaits_answer());
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    rt.update(|s, tx| {
        let answer = s.handle_quit_request(rune::QuitReason::User, tx);
        assert_eq!(answer, rune::QuitResponse::Defer);
        s.confirm_quit(tx);
    });
    assert!(rt.state.unsaved_drafts().is_empty());
}

#[test]
fn a_reply_on_its_way_to_github_is_asked_about() {
    use glintdiff_core::thread_actions::{PendingThreadAction, ThreadAction};

    let (fx, _linked) = open_work_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    let pending = |action| PendingThreadAction {
        thread_id: "PRRT_1".into(),
        action,
    };
    state.thread_actions.start(pending(ThreadAction::Resolve));
    assert!(state.unsaved_drafts().is_empty(), "no text is in it");
    state
        .thread_actions
        .start(pending(ThreadAction::Reply("Done.".into())));
    assert_eq!(
        state.unsaved_drafts(),
        ["The reply GitHub has not taken yet"]
    );
}

#[test]
fn text_typed_into_a_form_of_settings_goes_along_and_is_asked_about_at_the_end() {
    let (fx, _linked) = open_work_fixture();
    for form in ["view", "label"] {
        let mut state = AppState::from_config(fx.config.clone(), false);
        state.open_settings();
        let typed = |state: &AppState| match form {
            "view" => state.settings.views.draft.query.clone(),
            _ => state.settings.labels.draft.name.clone(),
        };
        match form {
            "view" => {
                state.add_queue_view();
                state.settings.view_query = rune::TextEdit::new("is:open");
                state.queue_view_draft_changed();
            }
            _ => {
                state.add_comment_label();
                state.settings.label_name = rune::TextEdit::new("typo");
                state.comment_label_name_changed();
            }
        }
        assert!(state.unsaved_drafts().is_empty(), "no review loses it");
        let text = typed(&state);
        assert!(!text.is_empty());
        let mut next = state.successor(fx.config.clone());
        next.open_settings();
        assert_eq!(typed(&next), text, "{form}");
        assert!(next.settings.has_unused_text(), "{form}");
    }
}

#[test]
fn the_overview_and_an_open_commit_come_back_where_they_were_scrolled() {
    use crate::focus_ui::OVERVIEW_SCROLL_KEY;

    let fx = create_fixture();
    let key = long_pull_request(&fx);
    commit_with_long_message(&fx.config.repo_path);
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    let target = key.target();
    rt.update(move |s, _| s.request_target_switch(target));
    settle(&mut rt);

    // The description of the pull request, and a commit of the branch.
    text_key(&mut rt, "1");
    settle(&mut rt);
    let [x, y] = rect_center(element_rect(&rt, OVERVIEW_SCROLL_KEY));
    rt.wheel(x, y, -900.0);
    settle(&mut rt);
    let overview = overview_offset(&rt);
    assert!(overview > 800.0, "{overview}");
    press(&mut rt, Key::Text("1".into()), command());
    settle(&mut rt);
    let commit = read_long_commit(&mut rt);

    for _ in 0..2 {
        press(&mut rt, Key::Text("2".into()), command());
        settle(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Overview);
        assert_eq!(overview_offset(&rt), overview);
        press(&mut rt, Key::Text("1".into()), command());
        settle(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::History);
        assert_eq!(commit_reading(&rt), commit);
    }

    // Left on another tab, both are there when their tab is shown, also after the item was
    // left again without showing them.
    text_key(&mut rt, "2");
    settle(&mut rt);
    press(&mut rt, Key::Text("2".into()), command());
    settle(&mut rt);
    text_key(&mut rt, "3");
    settle(&mut rt);
    for digit in ["1", "2"] {
        press(&mut rt, Key::Text(digit.into()), command());
        settle(&mut rt);
    }
    press(&mut rt, Key::Text("1".into()), command());
    settle(&mut rt);
    text_key(&mut rt, "4");
    settle(&mut rt);
    assert_eq!(commit_reading(&rt), commit);
    press(&mut rt, Key::Text("2".into()), command());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    text_key(&mut rt, "1");
    settle(&mut rt);
    assert_eq!(overview_offset(&rt), overview);
}

#[test]
fn a_pull_request_that_is_not_shown_is_not_what_next_goes_on_from() {
    let fx = create_fixture();
    let key = fetch_pull_request_locally(&fx);
    let row = glintdiff_core::review_queue::QueueItemKey {
        host: "github.com".into(),
        repo_path: "acme/app".into(),
        number: 7,
    };
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    let answer = opened(&fx, &key);
    let again = answer.clone();
    let opening = row.clone();
    rt.update(move |s, _| {
        s.assistant_input = rune::TextEdit::new("not yet sent");
        s.queue.opening = Some(("Needs review".into(), opening));
        s.open_pr.fetching = Some("#7".into());
        s.finish_open_pull_request(Ok(answer));
    });
    settle(&mut rt);
    assert!(rt.state.switch_awaits_answer());
    assert!(rt.state.queue.opened.is_none());
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(rt.state.queue.opened.is_none());
    assert!(rt.state.queue.opening.is_none());

    // Shown, it is.
    let opening = row.clone();
    rt.update(move |s, _| {
        s.queue.opening = Some(("Needs review".into(), opening));
        s.open_pr.fetching = Some("#7".into());
        s.finish_open_pull_request(Ok(again));
        s.confirm_switch();
    });
    settle(&mut rt);
    assert_eq!(rt.state.config.target, key.target());
    assert_eq!(rt.state.queue.opened.as_ref().map(|o| &o.key), Some(&row));
}

#[test]
fn the_palette_offers_the_review_under_home_after_it_was_open_over_the_review() {
    let (fx, _linked) = open_work_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    let id = rt.state.open_items.active().expect("an item");
    let offered = |rt: &mut Runtime<AppState>| {
        press(rt, Key::Text("k".into()), command());
        assert!(rt.state.palette_open);
        let rows = rt.state.palette_rows();
        let shows_it = |e: &crate::PaletteEntry| matches!(e.action, crate::PaletteAction::SwitchToItem(item) if item == id);
        let found = rows.entries().iter().any(shows_it);
        press(rt, Key::Escape, Mods::default());
        found
    };
    assert!(!offered(&mut rt), "it is on screen");
    text_key(&mut rt, "Q");
    assert!(offered(&mut rt));
    press(&mut rt, Key::Escape, Mods::default());
    assert!(!offered(&mut rt));
}

#[test]
fn a_tile_of_the_strip_shows_no_name_that_would_be_cut_off() {
    let fx = create_worktree_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.sample_items_for_scene();
    let mut rt = window_runtime(state);
    settle(&mut rt);
    let in_strip: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.rect[0] + e.rect[2] <= crate::strip_ui::STRIP_WIDTH)
        .filter_map(|e| e.text)
        .filter(|shown| !shown.trim().is_empty())
        .collect();
    // The number of the pull request is all there is to read.
    assert_eq!(in_strip, ["412"]);
    // Each tile still says what it is of.
    for item in rt.state.open_items.items() {
        let (_, name, _) = accessible(&rt, &open_item_key(item.id));
        assert!(name.contains(&item.title.name), "{name}");
    }
}
