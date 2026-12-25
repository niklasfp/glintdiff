//! Home: the views of the Review Queue, their rows and details, and what asks a host.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use glintdiff_core::error::Result;
use glintdiff_core::pull_request::OpenedPullRequest;
use glintdiff_core::review_queue::provider::{
    QueueEnrichment, QueueListing, QueueSearch, ReviewQueueProvider,
};
use glintdiff_core::review_queue::query::ViewQuery;
use glintdiff_core::review_queue::run::QueueEvent;
use glintdiff_core::review_queue::sample::sample_clock;
use glintdiff_core::review_queue::{
    Involvement, Known, QueueAuthor, QueueItem, QueueItemKey, ReviewQueue, SnoozeUntil,
};
use rune::Key;

use super::*;
use crate::home_detail_ui::{
    HOME_BACK_KEY, HOME_DETAIL_SCROLL_KEY, HOME_OPEN_KEY, HOME_SNOOZE_KEY,
};
use crate::home_ui::{
    HOME_DETAILS_KEY, HOME_EMPTY_KEY, HOME_KEY, HOME_OTHER_VIEW_KEY, HOME_PLACES_KEY,
    HOME_PLACES_TOGGLE_KEY, HOME_REPOSITORIES_KEY, HOME_ROWS_KEY, HomePlace, home_note_key,
    home_row_key, home_status, home_view_key,
};
use crate::pull_request_ui::OPEN_PR_CHOOSE_FOLDER_KEY;
use crate::repositories_ui::{QUEUE_OFF_KEY, QUEUE_TURN_ON_KEY};
use crate::review_queue_ui::{
    QUEUE_FILTER_ERROR_KEY, QUEUE_FILTER_KEY, QUEUE_SNOOZE_CHANGED_KEY, QUEUE_SNOOZE_KEY,
    QueueProviders, RowOrigin, queue_suggestion_key,
};

pub(super) fn item(repo: &str, number: u64, title: &str) -> QueueItem {
    let at = glintdiff_core::comment_time::sample_written_at();
    QueueItem {
        key: QueueItemKey {
            host: "github.com".to_string(),
            repo_path: repo.to_string(),
            number,
        },
        node_id: format!("PR_{repo}_{number}"),
        url: format!("https://github.com/{repo}/pull/{number}"),
        title: title.to_string(),
        author: QueueAuthor {
            login: "maria".to_string(),
            is_bot: false,
        },
        is_draft: false,
        created_at: at,
        updated_at: at + chrono::Duration::minutes(i64::try_from(number % 1000).unwrap()),
        base_ref: "main".to_string(),
        head_oid: format!("head{number}"),
        labels: Vec::new(),
        assignees: Vec::new(),
        size: None,
        review_decision: None,
        requested: Vec::new(),
        involvement: Involvement {
            review_requested: true,
            reviewed: false,
        },
        my_review: None,
        threads: Known::Unknown,
        ci: Known::Unknown,
    }
}

/// A provider that lists fixed rows and records what it was asked.
struct Fake {
    requested: Vec<QueueItem>,
    custom: Vec<QueueItem>,
    calls: Arc<Mutex<Vec<String>>>,
    /// Holds `list` until the test opens it.
    gate: Option<Arc<(Mutex<bool>, Condvar)>>,
    /// Added to the record of each `detail`: which settings built the provider.
    tag: Option<String>,
}

impl ReviewQueueProvider for Fake {
    fn provider_name(&self) -> &'static str {
        "fake"
    }

    fn host(&self) -> &str {
        "github.com"
    }

    fn viewer(&self) -> Result<String> {
        self.calls.lock().unwrap().push("viewer".to_string());
        Ok("acme-reviewer".to_string())
    }

    fn list(&self, search: &QueueSearch, _: usize) -> Result<QueueListing> {
        if let Some(gate) = &self.gate {
            let (open, wake) = &**gate;
            let mut open = open.lock().unwrap();
            while !*open {
                open = wake.wait(open).unwrap();
            }
        }
        let (name, items) = match search {
            QueueSearch::ReviewRequested => ("list:requested", self.requested.clone()),
            QueueSearch::Reviewed => ("list:reviewed", Vec::new()),
            QueueSearch::Custom(_) => ("list:custom", self.custom.clone()),
        };
        self.calls.lock().unwrap().push(name.to_string());
        Ok(QueueListing {
            items,
            truncated: false,
        })
    }

    fn enrich(&self, _: &[String]) -> Result<Vec<(String, QueueEnrichment)>> {
        self.calls.lock().unwrap().push("enrich".to_string());
        Ok(Vec::new())
    }

    fn detail(
        &self,
        key: &QueueItemKey,
        _: &str,
    ) -> Result<glintdiff_core::review_queue::detail::PullRequestDetail> {
        let call = match &self.tag {
            Some(tag) => format!("detail:{}:{tag}", key.number),
            None => format!("detail:{}", key.number),
        };
        self.calls.lock().unwrap().push(call);
        // Built with no token (`""`) or out of reach (`"offline"`): the host will not answer.
        let refused = match self.tag.as_deref() {
            Some("") => Some(glintdiff_core::providers::error::ProviderErrorKind::Unauthenticated),
            Some("offline") => {
                Some(glintdiff_core::providers::error::ProviderErrorKind::Unreachable)
            }
            _ => None,
        };
        if let Some(kind) = refused {
            use glintdiff_core::providers::error::ProviderError;
            return Err(glintdiff_core::error::CoreError::ProviderRequest(
                ProviderError {
                    provider: "github".to_string(),
                    host: Some("github.com".to_string()),
                    kind,
                    retry_at: None,
                    message: "The host will not answer.".to_string(),
                },
            ));
        }
        // The providers of the details are built apart from a run's, so their rows carry
        // another number: the pull request is the one asked about.
        let mut asked = item(&key.repo_path, key.number, "Read from its host");
        if let Some(listed) = self
            .requested
            .iter()
            .chain(&self.custom)
            .find(|i| i.key == *key)
        {
            asked = listed.clone();
        }
        Ok(glintdiff_core::review_queue::sample::sample_detail(&asked))
    }
}

/// Providers that list `requested` (with the number of the run added to each number)
/// and record the calls of every run in `calls`.
fn fake_providers(
    requested: Vec<QueueItem>,
    custom: Vec<QueueItem>,
    calls: Arc<Mutex<Vec<String>>>,
    gate: Option<Arc<(Mutex<bool>, Condvar)>>,
    runs: Arc<AtomicUsize>,
) -> QueueProviders {
    Arc::new(move |_| {
        let generation = runs.fetch_add(1, Ordering::SeqCst) as u64;
        let requested = requested
            .iter()
            .cloned()
            .map(|mut item| {
                item.key.number += generation * 100;
                item.node_id = format!("{}_{generation}", item.node_id);
                item
            })
            .collect();
        vec![(
            "github.com".to_string(),
            Ok(Box::new(Fake {
                requested,
                custom: custom.clone(),
                calls: Arc::clone(&calls),
                gate: gate.clone(),
                tag: None,
            }) as Box<dyn ReviewQueueProvider>),
        )]
    })
}

pub(super) fn numbers(state: &AppState) -> Vec<u64> {
    state
        .queue
        .rows()
        .iter()
        .map(|shown| shown.row.item.key.number)
        .collect()
}

pub(super) fn take_calls(calls: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    std::mem::take(&mut *calls.lock().unwrap())
}

/// Fills `queue` with `items` as the involvement listing of a run that finished at `now`.
pub(super) fn fill(queue: &mut ReviewQueue, items: Vec<QueueItem>, now: DateTime<Utc>) {
    let view = ViewQuery::parse("review-requested:@me").unwrap();
    let request = queue
        .refresh_request(&view, now, std::time::Duration::from_secs(60), true)
        .unwrap();
    for event in [
        QueueEvent::Hosts {
            hosts: vec!["github.com".to_string()],
        },
        QueueEvent::Listed {
            host: "github.com".to_string(),
            login: "acme-reviewer".to_string(),
            search: None,
            items,
            truncated: false,
        },
        QueueEvent::Finished,
    ] {
        queue.apply(request.seq, event, now);
    }
}

#[test]
fn home_with_the_queue_off_asks_nothing_until_it_is_turned_on() {
    let home = tempfile::tempdir().unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runs = Arc::new(AtomicUsize::new(0));
    let providers = fake_providers(
        vec![item("acme/app", 1, "Fix token refresh race")],
        Vec::new(),
        Arc::clone(&calls),
        None,
        Arc::clone(&runs),
    );
    let state = home_app(home.path()).with_review_queue_providers(providers);
    let mut rt = polled_window(state);

    // Off: the card, no section, no run, nothing asked.
    assert!(!rt.state.review_queue_enabled());
    assert!(rt.find(QUEUE_OFF_KEY).is_some());
    assert!(rt.find(HOME_ROWS_KEY).is_none());
    assert_eq!(rt.state.queue.runs_started, 0);
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    assert!(take_calls(&calls).is_empty());
    assert_eq!(rt.state.home_place(), HomePlace::Repositories);

    // Turn on: the setting is saved and the queue is asked for. A font zoomed for this
    // session only is not saved with it, and stays zoomed.
    rt.update(|s, _| s.zoom_code_font(Some(4)));
    let zoomed = rt.state.effective_fonts();
    assert_ne!(zoomed, glintdiff_core::config::FontConfig::default());
    click(&mut rt, QUEUE_TURN_ON_KEY);
    frames(&mut rt);
    assert!(rt.state.review_queue_enabled());
    let file = scratch_home_paths(home.path())
        .file()
        .unwrap()
        .to_path_buf();
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(saved.contains("[review_queue]"), "{saved}");
    assert!(saved.contains("enabled = true"), "{saved}");
    let on_disk = glintdiff_core::config::AppConfig::load_from(&file).unwrap();
    assert_eq!(
        on_disk.ui.fonts,
        glintdiff_core::config::FontConfig::default()
    );
    assert_eq!(rt.state.effective_fonts(), zoomed);
    assert_eq!(rt.state.queue.runs_started, 1);
    assert_eq!(numbers(&rt.state), [1]);
    assert_eq!(rt.state.home_place(), HomePlace::Queue);
    assert!(rt.find(HOME_ROWS_KEY).is_some());
    assert!(rt.find(QUEUE_OFF_KEY).is_none());
    assert!(
        rt.find(&home_row_key(&rt.state.queue.rows()[0].row.item.key))
            .is_some()
    );
    let asked = take_calls(&calls);
    assert!(asked.contains(&"list:requested".to_string()), "{asked:?}");

    // Shown again while it is fresh: nothing more is asked.
    rt.update(|s, _| s.home_shown());
    assert_eq!(rt.state.queue.runs_started, 1);
}

#[test]
fn switching_views_asks_only_for_what_the_view_needs() {
    let home = tempfile::tempdir().unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runs = Arc::new(AtomicUsize::new(0));
    let providers = fake_providers(
        vec![item("acme/app", 1, "Fix token refresh race")],
        vec![{
            let mut mine = item("acme/app", 2, "My own change");
            mine.author.login = "acme-reviewer".to_string();
            mine.involvement.review_requested = false;
            mine
        }],
        Arc::clone(&calls),
        None,
        Arc::clone(&runs),
    );
    let mut state = home_app(home.path());
    state.app_config.review_queue.enabled = true;
    let mut state = state.with_review_queue_providers(providers);
    assert_eq!(state.queue.runs_started, 1);
    let first = take_calls(&calls);
    assert!(first.contains(&"list:requested".to_string()), "{first:?}");
    assert!(first.contains(&"list:reviewed".to_string()), "{first:?}");
    assert!(!first.contains(&"list:custom".to_string()), "{first:?}");

    let index_of = |state: &AppState, name: &str| {
        state
            .queue
            .views()
            .iter()
            .position(|(view, _)| view.name == name)
            .unwrap()
    };
    // Another view of the involvement listing: fresh, nothing is asked.
    let re_review = index_of(&state, "Re-review");
    state.select_review_queue_view(re_review);
    assert_eq!(state.queue.runs_started, 1);
    // Home reads the selected row's details; no listing is asked for.
    let asked = take_calls(&calls);
    assert!(
        asked.iter().all(|call| call.starts_with("detail:")),
        "{asked:?}"
    );

    // A custom search: only its own listing is asked for.
    let mine = index_of(&state, "Mine");
    state.select_review_queue_view(mine);
    assert_eq!(state.queue.runs_started, 2);
    let asked = take_calls(&calls);
    assert!(asked.contains(&"list:custom".to_string()), "{asked:?}");
    assert!(!asked.contains(&"list:requested".to_string()), "{asked:?}");
    assert!(!asked.contains(&"list:reviewed".to_string()), "{asked:?}");
    assert_eq!(numbers(&state), [2]);

    // `[` goes back to Re-review, and `]` forward again, without asking.
    state.step_home_place(false);
    assert_eq!(state.queue.view_index(), mine - 1);
    state.step_home_place(true);
    assert_eq!(state.queue.view_index(), mine);
    assert_eq!(state.queue.runs_started, 2);
}

#[test]
fn a_forced_refresh_drops_the_run_before_it_and_its_events() {
    let home = tempfile::tempdir().unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runs = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let providers = fake_providers(
        vec![item("acme/app", 1, "Fix token refresh race")],
        Vec::new(),
        Arc::clone(&calls),
        Some(Arc::clone(&gate)),
        Arc::clone(&runs),
    );
    let mut state = home_app(home.path());
    state.app_config.review_queue.enabled = true;
    state.background.set_wait(false);
    let state = state.with_review_queue_providers(providers);
    let mut rt = polled_window(state);

    // The first run waits at the host.
    assert!(rt.state.queue.is_running());
    let first_seq = rt.state.queue_run_seq().unwrap();
    let started = std::time::Instant::now();
    while runs.load(Ordering::SeqCst) < 1 {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::yield_now();
    }

    // `r` forces a new run; the old one is dropped.
    window_key(&mut rt, Key::Text("r".into()), plain());
    assert_eq!(rt.state.queue.runs_started, 2);
    let second_seq = rt.state.queue_run_seq().unwrap();
    assert_ne!(first_seq, second_seq);
    while runs.load(Ordering::SeqCst) < 2 {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::yield_now();
    }

    // Both runs may go on now: only the second one's rows arrive.
    {
        let (open, wake) = &*gate;
        *open.lock().unwrap() = true;
        wake.notify_all();
    }
    while rt.state.queue.is_running() {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(5));
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(numbers(&rt.state), [101]);

    // A late event of the dropped run changes nothing.
    let before = rt.state.queue.rows().to_vec();
    rt.update(|s, _| {
        let changed = s.apply_queue_events(
            first_seq,
            vec![QueueEvent::Listed {
                host: "github.com".to_string(),
                login: "acme-reviewer".to_string(),
                search: None,
                items: vec![item("acme/app", 999, "From the dropped run")],
                truncated: false,
            }],
        );
        assert!(!changed);
    });
    assert_eq!(rt.state.queue.rows(), before.as_slice());
}

#[test]
fn leaving_home_stops_the_run_on_its_way() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        None,
    );
    let calls = Arc::new(Mutex::new(Vec::new()));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let providers = fake_providers(
        vec![item("acme/app", 1, "Fix token refresh race")],
        Vec::new(),
        calls,
        Some(Arc::clone(&gate)),
        Arc::new(AtomicUsize::new(0)),
    );
    let mut state = window_app(home.path(), &app);
    state.app_config.review_queue.enabled = true;
    state.background.set_wait(false);
    let mut state = state.with_review_queue_providers(providers);
    state.settle();
    let mut rt = polled_window(state);
    // Not on Home: nothing is asked.
    assert_eq!(rt.state.queue.runs_started, 0);

    rt.update(|s, _| s.toggle_home());
    frames(&mut rt);
    assert!(rt.state.queue.is_running());
    rt.update(|s, _| s.close_home());
    frames(&mut rt);
    assert!(!rt.state.queue.is_running());
    let view = rt.state.queue.views()[0].1.clone();
    assert!(
        rt.state
            .queue
            .queue
            .accounts(&view)
            .iter()
            .all(|account| !account.refreshing)
    );
    let (open, wake) = &*gate;
    *open.lock().unwrap() = true;
    wake.notify_all();
}

#[test]
fn a_filter_with_a_term_that_cannot_be_read_says_why_and_shows_the_rows_of_the_rest() {
    let mut state = AppState::from_config(create_fixture().config, false);
    state.no_repository_scene();
    let now = state.clock.now();
    state.review_queue_scene(true, |queue| {
        fill(
            queue,
            vec![
                item("acme/app", 1, "Fix token refresh race"),
                item("acme/infra", 2, "Bump base image"),
            ],
            now,
        );
    });
    assert_eq!(numbers(&state).len(), 2);

    state.set_review_queue_filter("infra");
    assert_eq!(numbers(&state), [2]);
    assert!(state.queue.mistake.is_none());

    state.set_review_queue_filter("infra frobnicate:yes");
    let error = state.queue.mistake.clone().expect("a parse error").says;
    assert!(error.contains("frobnicate"), "{error}");
    // The rows are the ones of the terms that can be read.
    assert_eq!(numbers(&state), [2]);
    let rt = runtime(state, true);
    assert_eq!(text_of_key(&rt, QUEUE_FILTER_ERROR_KEY), error);
    let mut state = rt.state;
    state.set_review_queue_filter("frobnicate:yes token");
    assert_eq!(numbers(&state), [1]);

    state.set_review_queue_filter("");
    assert_eq!(numbers(&state).len(), 2);
    assert!(state.queue.mistake.is_none());
}

#[test]
fn with_five_hundred_rows_only_the_rows_in_view_are_built() {
    let mut state = AppState::from_config(create_fixture().config, false);
    state.no_repository_scene();
    let now = state.clock.now();
    let items: Vec<QueueItem> = (1..=500)
        .map(|number| item("acme/app", number, &format!("Change {number}")))
        .collect();
    state.review_queue_scene(true, |queue| fill(queue, items, now));
    assert_eq!(state.queue.rows().len(), 500);
    let keys: Vec<String> = state
        .queue
        .rows()
        .iter()
        .map(|shown| home_row_key(&shown.row.item.key))
        .collect();
    let rt = runtime(state, true);
    let built = keys.iter().filter(|key| rt.find(key).is_some()).count();
    assert!(built > 0, "no row is built");
    assert!(built <= 40, "{built} of 500 rows are built");
}

#[test]
fn a_row_opens_in_the_clone_that_has_it_and_home_closes_onto_the_diff() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "feature/proj-12-first",
        PLATFORM_FILE,
        Some("https://github.com/acme/platform.git"),
    );
    let list_file = scratch_home_paths(home.path())
        .recent_file()
        .unwrap()
        .to_path_buf();
    glintdiff_core::recent::RecentRepositories::record(&list_file, &platform, Utc::now()).unwrap();

    let mut state = home_app(home.path());
    state.open_pr.starter = offline_opening;
    let now = state.clock.now();
    state.review_queue_scene(true, |queue| {
        fill(
            queue,
            vec![
                item("acme/platform", 12, "First change"),
                item("acme/elsewhere", 7, "Not cloned here"),
            ],
            now,
        );
    });
    let first = state
        .queue
        .rows()
        .iter()
        .position(|shown| shown.row.item.key.number == 12)
        .unwrap();
    state.select_home_row(first);
    let mut rt = polled_window(state);

    window_key(&mut rt, Key::Enter, plain());
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&platform)));
    assert_eq!(
        openings().last().cloned(),
        Some((
            platform.clone(),
            "https://github.com/acme/platform/pull/12".to_string()
        ))
    );
    assert!(!rt.state.shows_home(), "Home closed onto the review");
    await_opening(&mut rt);
    rt.update(|s, _| s.close_open_pull_request());

    // A row no known clone has: the prompt offers to choose its folder.
    rt.update(|s, _| s.toggle_home());
    frames(&mut rt);
    let key = rt
        .state
        .queue
        .rows()
        .iter()
        .find(|shown| shown.row.item.key.number == 7)
        .unwrap()
        .row
        .item
        .key
        .clone();
    click(&mut rt, &home_row_key(&key));
    frames(&mut rt);
    assert!(!rt.state.open_pr.open, "a press chooses the row");
    window_key(&mut rt, Key::Enter, plain());
    frames(&mut rt);
    assert!(rt.state.open_pr.open);
    assert!(rt.state.open_pr.unmatched.is_some());
    assert!(rt.find(OPEN_PR_CHOOSE_FOLDER_KEY).is_some());
}

/// The switcher's row of the first pull request it suggests.
fn suggested(s: &AppState) -> crate::switcher_ui::SwitcherRow {
    crate::switcher_ui::SwitcherRow::PullRequest(0, s.suggestion_key(0).unwrap())
}

#[test]
fn the_open_pull_request_prompt_suggests_rows_of_the_first_view() {
    let mut state = AppState::from_config(create_fixture().config, false);
    state.no_repository_scene();
    let now = state.clock.now();
    state.review_queue_scene(true, |queue| {
        fill(
            queue,
            vec![
                item("acme/app", 1, "Fix token refresh race"),
                item("acme/infra", 2, "Bump base image"),
            ],
            now,
        );
    });
    let mut rt = polled_window(state);
    window_key(&mut rt, Key::Text("#".into()), plain());
    assert!(rt.state.open_pr.open);
    assert_eq!(rt.state.queue.suggestions().len(), 2);
    assert!(rt.find(&queue_suggestion_key(0)).is_some());

    // Typing filters the suggestions with the queue's own words.
    rt.update(|s, _| s.open_pr.input = rune::TextEdit::new("infra".to_string()));
    frames(&mut rt);
    assert_eq!(rt.state.queue.suggestions().len(), 1);
    assert_eq!(rt.state.queue.suggestions()[0].row.item.key.number, 2);

    // The arrows choose it, here on the way back from the line below the list; an edit of what is
    // typed lets go of it again.
    window_key(&mut rt, Key::Down, plain());
    window_key(&mut rt, Key::Up, plain());
    assert_eq!(rt.state.switcher.picked, Some(suggested(&rt.state)));
    click_shown(&mut rt, crate::pull_request_ui::OPEN_PR_INPUT_KEY);
    // A space leaves the same suggestions, so only the edit can let go of the choice.
    type_keys(&mut rt, " ");
    frames(&mut rt);
    assert_eq!(rt.state.open_pr.input.text, "infra ");
    assert_eq!(rt.state.queue.suggestions().len(), 1);
    assert_eq!(rt.state.switcher.picked, None);

    // Chosen again, Enter opens it the way its reference would be.
    rt.update(|s, _| s.open_pr.input = rune::TextEdit::new("infra".to_string()));
    frames(&mut rt);
    window_key(&mut rt, Key::Down, plain());
    window_key(&mut rt, Key::Up, plain());
    assert_eq!(rt.state.switcher.picked, Some(suggested(&rt.state)));
    window_key(&mut rt, Key::Enter, plain());
    frames(&mut rt);
    assert_eq!(
        rt.state.open_pr.input.text,
        "https://github.com/acme/infra/pull/2"
    );
}

#[test]
fn turning_the_queue_off_in_settings_deletes_its_snapshot() {
    let home = tempfile::tempdir().unwrap();
    let paths = scratch_home_paths(home.path());
    let file = paths.review_queue_file().unwrap().to_path_buf();
    let mut kept = ReviewQueue::default();
    fill(
        &mut kept,
        vec![item("acme/app", 1, "Fix token refresh race")],
        Utc::now(),
    );
    kept.save(&file).unwrap();
    assert!(file.exists());

    let mut state = home_app(home.path()).with_review_queue_snapshot(file.clone());
    state.app_config.review_queue.enabled = true;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut state = state.with_review_queue_providers(fake_providers(
        Vec::new(),
        Vec::new(),
        calls,
        None,
        Arc::new(AtomicUsize::new(0)),
    ));
    // A snooze next to it, kept as a snooze is kept.
    let snooze_file = file.with_file_name("review_queue_snoozed.json");
    let key = state.queue.rows()[0].row.item.key.clone();
    state.ask_snooze_review_queue_row(&key);
    state.snooze_review_queue_row(SnoozeUntil::Changed);
    assert!(snooze_file.exists());
    state.open_settings();
    let queue = glintdiff_core::settings_changes::SettingId::ReviewQueueEnabled;
    assert!(state.change_setting(queue, |c| c.review_queue.enabled = false));
    assert!(!file.exists(), "the snapshot was deleted");
    assert!(!snooze_file.exists(), "the snoozes were deleted");
    assert!(state.queue.rows().is_empty());
}

#[test]
fn the_badge_snoozing_and_bringing_back_ask_no_host() {
    use glintdiff_core::review_queue::sample::{SampleQueue, sample_queue};
    use glintdiff_core::review_queue::text::{
        CHANGED_SINCE_OPENED, snoozed_sentence, unsnoozed_sentence,
    };

    let home = tempfile::tempdir().unwrap();
    let file = scratch_home_paths(home.path())
        .review_queue_file()
        .unwrap()
        .to_path_buf();
    let snooze_file = file.with_file_name("review_queue_snoozed.json");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut state = home_app(home.path()).with_review_queue_snapshot(file);
    state.clock = glintdiff_core::review_queue::sample::sample_clock();
    state.app_config.review_queue.enabled = true;
    let mut state = state.with_review_queue_providers(fake_providers(
        Vec::new(),
        Vec::new(),
        Arc::clone(&calls),
        None,
        Arc::new(AtomicUsize::new(0)),
    ));
    state.fill_review_queue(sample_queue(SampleQueue::LocalFirst));
    take_calls(&calls);
    let runs = state.queue.runs_started;
    let mut rt = polled_window(state);

    // The pull request that moved on since its review was opened here says so; the two
    // snoozed ones are not in Needs review.
    let drawn = drawn_text(&rt);
    assert!(drawn.contains(CHANGED_SINCE_OPENED), "{drawn}");
    assert!(drawn.contains("Snooze\nz"), "{drawn}");
    let shown = numbers(&rt.state);
    assert!(shown.contains(&412), "{shown:?}");
    assert!(!shown.contains(&1203) && !shown.contains(&77), "{shown:?}");

    // `z` asks until when; `t` snoozes it until tomorrow, and the file keeps it.
    let at = shown.iter().position(|n| *n == 412).unwrap();
    let key = rt.state.queue.rows()[at].row.item.key.clone();
    rt.update(|s, _| s.select_home_row(at));
    window_key(&mut rt, Key::Text("z".into()), plain());
    frames(&mut rt);
    assert!(rt.find(QUEUE_SNOOZE_KEY).is_some());
    window_key(&mut rt, Key::Text("t".into()), plain());
    frames(&mut rt);
    assert!(rt.find(QUEUE_SNOOZE_KEY).is_none());
    assert!(!numbers(&rt.state).contains(&412));
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(snoozed_sentence(&key, SnoozeUntil::Tomorrow).as_str())
    );
    let kept = glintdiff_core::review_queue::Snoozes::load(&snooze_file);
    assert!(matches!(
        kept.get(&key).map(|snooze| &snooze.end),
        Some(glintdiff_core::review_queue::SnoozeEnd::At { .. })
    ));

    // The Snoozed view lists it with the other two, and `u` brings it back.
    let snoozed = |s: &AppState| {
        let views = s.queue.views();
        views.iter().position(|(_, query)| query.shows_snoozed())
    };
    rt.update(|s, _| s.select_review_queue_view(snoozed(s).unwrap()));
    frames(&mut rt);
    let listed = numbers(&rt.state);
    for number in [412, 1203, 77] {
        assert!(listed.contains(&number), "{listed:?}");
    }
    assert!(drawn_text(&rt).contains("Bring back\nu"));
    let at = listed.iter().position(|n| *n == 412).unwrap();
    rt.update(|s, _| s.select_home_row(at));
    window_key(&mut rt, Key::Text("u".into()), plain());
    frames(&mut rt);
    assert!(!numbers(&rt.state).contains(&412));
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(unsnoozed_sentence(&key).as_str())
    );
    assert!(
        glintdiff_core::review_queue::Snoozes::load(&snooze_file)
            .get(&key)
            .is_none()
    );

    // The button of the details asks too, and the question's buttons answer it.
    rt.update(|s, _| s.select_review_queue_view(0));
    settle(&mut rt);
    let other = rt.state.home_selected().unwrap().row.item.key.clone();
    click(&mut rt, HOME_SNOOZE_KEY);
    frames(&mut rt);
    assert!(rt.find(QUEUE_SNOOZE_KEY).is_some());
    click(&mut rt, QUEUE_SNOOZE_CHANGED_KEY);
    frames(&mut rt);
    assert!(
        rt.state.queue.snooze.is_none(),
        "{:?}",
        rt.state.status_message
    );
    assert!(
        !rt.state
            .queue
            .rows()
            .iter()
            .any(|shown| shown.row.item.key == other)
    );

    // None of it asked a host for a list, and nothing was written to one: only the details of
    // a row that was chosen are read.
    let asked = take_calls(&calls);
    assert!(
        asked.iter().all(|call| call.starts_with("detail")),
        "{asked:?}"
    );
    assert_eq!(rt.state.queue.runs_started, runs);
}

#[test]
fn after_publishing_n_opens_the_next_row_of_the_view_it_was_opened_from() {
    use glintdiff_core::pull_request::OpenedPullRequest;
    use glintdiff_core::review_queue::LocalFacts;

    let fx = create_fixture();
    let key = fetch_pull_request_locally(&fx);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let state = AppState::from_config(fx.config.clone(), false).with_review_queue_providers(
        fake_providers(
            Vec::new(),
            Vec::new(),
            Arc::clone(&calls),
            None,
            Arc::new(AtomicUsize::new(0)),
        ),
    );
    let mut rt = polled_window(state);
    // Newest first: #7 is the pull request on screen, #6 has no clone here, #5 comes next.
    let mut queue = ReviewQueue::default();
    let now = rt.state.clock.now();
    fill(
        &mut queue,
        vec![
            item("acme/app", 7, "Clamp the discount"),
            item("acme/app", 6, "No clone of this one"),
            item("acme/app", 5, "Next one"),
        ],
        now,
    );
    let local = queue.local_request().unwrap();
    let six = item("acme/app", 6, "").key;
    for event in [
        QueueEvent::Local {
            updates: vec![(
                six,
                LocalFacts {
                    clone: None,
                    remote: None,
                    repository: None,
                    reviewed_files: 0,
                    flagged_files: 0,
                    open_comments: 0,
                    unpublished_comments: 0,
                    last_opened_head: None,
                },
            )],
        },
        QueueEvent::Finished,
    ] {
        queue.apply(local.seq, event, now);
    }
    rt.update(|s, _| s.fill_review_queue(queue));
    let order = numbers(&rt.state);
    let seven = item("acme/app", 7, "").key;
    let five = item("acme/app", 5, "").key;

    // The row opened from the first view is fetched and shown.
    let opened = OpenedPullRequest {
        key: key.clone(),
        target: key.target(),
        pull_request: rt_pull_request(&fx, &key),
        head_oid: "0123456789abcdef0123456789abcdef01234567".into(),
        head_in_fork: false,
        notices: Vec::new(),
    };
    rt.update(|s, _| {
        s.queue.opening = Some(("Needs review".to_string(), seven.clone()));
        s.finish_open_pull_request(Ok(opened));
    });
    settle_frames(&mut rt);
    assert_eq!(
        rt.state.queue.opened.as_ref().map(|o| o.key.clone()),
        Some(seven.clone())
    );

    // Published: the status line names the key, and nothing opens on its own.
    rt.update(|s, _| {
        s.apply_worker_resp(crate::worker::WorkerResp::ReviewPublished {
            message: "1 comment".into(),
        })
    });
    settle_frames(&mut rt);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Published PR review: 1 comment · N opens the next pull request in Needs review.")
    );
    assert!(!rt.state.open_pr.open);

    // `N` goes on in that view: #6 has no clone and is skipped, #5 is looked up.
    window_key(&mut rt, Key::Text("N".into()), plain());
    frames(&mut rt);
    assert!(rt.state.open_pr.open, "{order:?}");
    assert_eq!(
        rt.state.open_pr.input.text,
        five.reference().to_string(),
        "{:?}",
        rt.state.status_message
    );
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Next in Needs review: opening acme/app #5…")
    );

    // After the last row the view is done, in one sentence.
    rt.update(|s, _| {
        s.close_open_pull_request();
        if let Some(opened) = s.queue.opened.as_mut() {
            opened.key = five.clone();
        }
    });
    window_key(&mut rt, Key::Text("N".into()), plain());
    assert!(!rt.state.open_pr.open);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Needs review is done: no pull request with a clone here comes after acme/app #5.")
    );
    assert!(take_calls(&calls).is_empty());
    assert_eq!(rt.state.queue.runs_started, 0);
}

#[test]
fn n_moves_past_a_row_whose_clone_was_not_found_before_any_local_join() {
    use glintdiff_core::pull_request::OpenedPullRequest;

    let fx = create_fixture();
    let key = fetch_pull_request_locally(&fx);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let state = AppState::from_config(fx.config.clone(), false).with_review_queue_providers(
        fake_providers(
            Vec::new(),
            Vec::new(),
            Arc::clone(&calls),
            None,
            Arc::new(AtomicUsize::new(0)),
        ),
    );
    let mut rt = polled_window(state);
    // Newest first: #7 is on screen, #6 is of a repository with no clone here, #5 comes
    // after it. No local join has run, so nothing is known about #6's clone.
    let mut queue = ReviewQueue::default();
    let now = rt.state.clock.now();
    fill(
        &mut queue,
        vec![
            item("acme/app", 7, "Clamp the discount"),
            item("acme/elsewhere", 6, "No clone of this one"),
            item("acme/app", 5, "Next one"),
        ],
        now,
    );
    rt.update(|s, _| s.fill_review_queue(queue));
    let seven = item("acme/app", 7, "").key;
    let six = item("acme/elsewhere", 6, "").key;
    let five = item("acme/app", 5, "").key;
    let opened = OpenedPullRequest {
        key: key.clone(),
        target: key.target(),
        pull_request: rt_pull_request(&fx, &key),
        head_oid: "0123456789abcdef0123456789abcdef01234567".into(),
        head_in_fork: false,
        notices: Vec::new(),
    };
    rt.update(|s, _| {
        s.queue.opening = Some(("Needs review".to_string(), seven.clone()));
        s.finish_open_pull_request(Ok(opened));
    });
    settle_frames(&mut rt);

    // `N` looks for #6's clone and finds none.
    window_key(&mut rt, Key::Text("N".into()), plain());
    frames(&mut rt);
    assert_eq!(rt.state.open_pr.input.text, six.reference().to_string());
    assert!(
        rt.state.open_pr.error.is_some(),
        "{:?}",
        rt.state.status_message
    );
    let row = rt
        .state
        .queue
        .rows()
        .iter()
        .find(|shown| shown.row.item.key == six)
        .expect("the row of #6");
    assert!(
        matches!(&row.row.local, Known::Known(local) if local.clone.is_none()),
        "{:?}",
        row.row.local
    );

    // Closed and pressed again, `N` goes past it to #5 instead of looking for #6 again.
    rt.update(|s, _| s.close_open_pull_request());
    window_key(&mut rt, Key::Text("N".into()), plain());
    frames(&mut rt);
    assert_eq!(
        rt.state.open_pr.input.text,
        five.reference().to_string(),
        "{:?}",
        rt.state.status_message
    );
    assert!(take_calls(&calls).is_empty());
}

#[test]
fn the_empty_snoozed_view_does_not_offer_a_refresh() {
    let home = tempfile::tempdir().unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut state = home_app(home.path());
    state.app_config.review_queue.enabled = true;
    let mut state = state.with_review_queue_providers(fake_providers(
        Vec::new(),
        Vec::new(),
        Arc::clone(&calls),
        None,
        Arc::new(AtomicUsize::new(0)),
    ));
    // Nothing is listed at all: the view of snoozed rows still has nothing to fetch.
    state.fill_review_queue(ReviewQueue::default());
    // Home opens on the Snoozed view.
    state.app_config.review_queue.home_view = "Snoozed".to_string();
    state.sync_queue_views();
    take_calls(&calls);
    let rt = polled_window(state);
    let drawn = drawn_text(&rt);
    assert!(
        drawn.contains("No pull request is snoozed. z on a row snoozes it."),
        "{drawn}"
    );
    assert!(!drawn.contains("Press r"), "{drawn}");
    assert!(take_calls(&calls).is_empty());
}

#[test]
fn leaving_home_drops_an_unanswered_snooze_question() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    let mut queue = ReviewQueue::default();
    let now = state.clock.now();
    fill(&mut queue, vec![item("acme/app", 7, "Snooze me")], now);
    state.fill_review_queue(queue);
    state.toggle_home();
    assert!(state.home.open);
    let seven = item("acme/app", 7, "").key;
    state.ask_snooze_review_queue_row(&seven);
    assert!(state.queue.snooze.is_some());
    state.toggle_home();
    assert!(!state.home.open);
    assert!(state.queue.snooze.is_none());
}

/// Applies `items` as the involvement listing of a run, as its events arrive.
fn arrive(state: &mut AppState, items: Vec<QueueItem>) {
    let now = state.clock.now();
    let view = ViewQuery::parse("review-requested:@me").unwrap();
    let request = state
        .queue
        .queue
        .refresh_request(&view, now, std::time::Duration::from_secs(60), true)
        .unwrap();
    state.apply_queue_events(
        request.seq,
        vec![
            QueueEvent::Hosts {
                hosts: vec!["github.com".to_string()],
            },
            QueueEvent::Listed {
                host: "github.com".to_string(),
                login: "acme-reviewer".to_string(),
                search: None,
                items,
                truncated: false,
            },
            QueueEvent::Finished,
        ],
    );
}

fn items(numbers: &[u64]) -> Vec<QueueItem> {
    numbers
        .iter()
        .map(|&number| item("acme/app", number, &format!("Change {number}")))
        .collect()
}

#[test]
fn the_chosen_row_stays_the_same_pull_request_while_the_queue_changes() {
    let mut state = AppState::from_config(create_fixture().config, false);
    state.no_repository_scene();
    let now = state.clock.now();
    state.review_queue_scene(true, |queue| fill(queue, items(&[1, 2]), now));
    let chosen = |s: &AppState| s.home_selected().unwrap().row.item.key.number;

    // It stays on its pull request wherever the row goes, and so do the details.
    state.select_home_row(0);
    assert_eq!(chosen(&state), 2);
    arrive(&mut state, items(&[1, 2, 3, 4]));
    assert_eq!(numbers(&state), [4, 3, 2, 1]);
    assert_eq!(chosen(&state), 2);
    assert_eq!(state.home.cursor, 2);
    assert_eq!(state.home.pane.detail.as_ref().unwrap().key.number, 2);

    // Its row gone: the row that took its place.
    arrive(&mut state, items(&[1, 3, 4]));
    assert_eq!(chosen(&state), 1);

    // A filter: the same pull request while it is shown, no row when none is left, and one
    // again with the rows.
    state.select_home_row(1);
    assert_eq!(chosen(&state), 3);
    state.set_review_queue_filter("Change 3");
    assert_eq!(numbers(&state), [3]);
    assert_eq!(chosen(&state), 3);
    state.set_review_queue_filter("nothing-matches-this");
    assert!(state.home_selected().is_none() && state.home.pane.detail.is_none());
    state.set_review_queue_filter("");
    assert!(state.home_selected().is_some() && state.home.pane.detail.is_some());

    // Snoozed away, the row that took its place is chosen.
    state.select_home_row(0);
    let first = state.home_anchor().unwrap();
    state.ask_snooze_review_queue_row(&first);
    state.snooze_review_queue_row(SnoozeUntil::Changed);
    assert_eq!(chosen(&state), 3);
}

/// Writes a snapshot that is fresh now, so a refresh that is not forced asks nothing.
fn fresh_snapshot(home: &Path) -> std::path::PathBuf {
    let file = scratch_home_paths(home)
        .review_queue_file()
        .unwrap()
        .to_path_buf();
    let mut kept = ReviewQueue::default();
    fill(&mut kept, items(&[1, 2]), Utc::now());
    kept.save(&file).unwrap();
    file
}

fn await_queue(rt: &mut Runtime<AppState>) {
    let started = std::time::Instant::now();
    while !rt.state.review_queue_loaded() || rt.state.queue.is_running() {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(5));
        rt.frame(1.0 / 60.0);
    }
    frames(rt);
}

#[test]
fn a_refresh_asked_for_before_the_snapshot_is_read_is_forced_once_it_is() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        None,
    );
    let file = fresh_snapshot(home.path());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let providers = fake_providers(
        items(&[1, 2]),
        Vec::new(),
        Arc::clone(&calls),
        None,
        Arc::new(AtomicUsize::new(0)),
    );

    // The palette's "Refresh Review Queue" from a review: Home, and one forced run,
    // although the snapshot is fresh and is still being read.
    let mut state = window_app(home.path(), &app).with_review_queue_snapshot(file.clone());
    state.app_config.review_queue.enabled = true;
    state.background.set_wait(false);
    let mut state = state.with_review_queue_providers(Arc::clone(&providers));
    state.settle();
    let mut rt = polled_window(state);
    assert!(!rt.state.review_queue_loaded());
    rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::RefreshReviewQueue));
    assert!(rt.state.shows_home());
    await_queue(&mut rt);
    assert_eq!(rt.state.queue.runs_started, 1);

    // `r` on Home before the snapshot is read: one forced run once it is.
    let mut state = home_app(home.path()).with_review_queue_snapshot(file);
    state.app_config.review_queue.enabled = true;
    state.background.set_wait(false);
    let mut state = state.with_review_queue_providers(providers);
    assert!(!state.review_queue_loaded());
    state.refresh_review_queue();
    assert_eq!(state.queue.runs_started, 0);
    let mut rt = polled_window(state);
    await_queue(&mut rt);
    assert_eq!(rt.state.queue.runs_started, 1);
}

#[test]
fn the_open_pull_request_prompt_reads_the_snapshot_without_asking_a_host() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        None,
    );
    let file = fresh_snapshot(home.path());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runs = Arc::new(AtomicUsize::new(0));
    let mut state = window_app(home.path(), &app).with_review_queue_snapshot(file);
    state.app_config.review_queue.enabled = true;
    let state = state.with_review_queue_providers(fake_providers(
        Vec::new(),
        Vec::new(),
        Arc::clone(&calls),
        None,
        Arc::clone(&runs),
    ));
    let mut rt = polled_window(state);
    assert!(!rt.state.review_queue_loaded());

    window_key(&mut rt, Key::Text("#".into()), plain());
    frames(&mut rt);
    assert!(rt.state.open_pr.open);
    assert_eq!(rt.state.queue.suggestions().len(), 2);
    assert!(rt.find(&queue_suggestion_key(0)).is_some());
    assert_eq!(rt.state.queue.runs_started, 0);
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    assert!(take_calls(&calls).is_empty());
}

fn drain_queue_io(state: &mut AppState) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        state.poll_review_queue();
        if !state.queue_io_pending() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for background queue I/O"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn serialized_async_snooze_adopts_cross_instance_merge_and_retries_failed_write() {
    let dir = tempfile::tempdir().unwrap();
    let snapshot_file = dir.path().join("review_queue.json");
    let snooze_file = dir.path().join("review_queue_snoozed.json");
    let now = sample_clock().now();
    let mut queue = ReviewQueue::default();
    fill(&mut queue, items(&[5, 6, 7]), now);

    let mut state = AppState::from_config(create_fixture().config, false)
        .with_review_queue_snapshot(snapshot_file)
        .load_in_background();
    state.clock = sample_clock();
    state.fill_review_queue(queue);

    let five = item("acme/app", 5, "").key;
    let six = item("acme/app", 6, "").key;
    let seven = item("acme/app", 7, "").key;

    // Another running instance snoozed #5 on disk.
    let mut other = glintdiff_core::review_queue::ReviewQueue::default();
    fill(&mut other, items(&[5, 6, 7]), now);
    assert!(other.snooze(&five, SnoozeUntil::Tomorrow, &sample_clock()));
    other.save_snoozes(&snooze_file, now).unwrap();

    // This async window snoozes #7; polling adopts #5 from the other instance into memory.
    state.ask_snooze_review_queue_row(&seven);
    state.snooze_review_queue_row(SnoozeUntil::Changed);
    drain_queue_io(&mut state);
    assert!(
        state.queue.queue.snooze_of(&five).is_some(),
        "cross-instance snooze for #5 must be adopted in memory"
    );
    assert!(state.queue.queue.snooze_of(&seven).is_some());
    assert_eq!(numbers(&state), vec![6]);
    let on_disk = glintdiff_core::review_queue::Snoozes::load(&snooze_file);
    assert!(on_disk.get(&five).is_some());
    assert!(on_disk.get(&seven).is_some());

    // Make snooze_file fail to write by replacing it with a directory.
    std::fs::remove_file(&snooze_file).unwrap();
    std::fs::create_dir(&snooze_file).unwrap();
    state.ask_snooze_review_queue_row(&six);
    state.snooze_review_queue_row(SnoozeUntil::Changed);
    drain_queue_io(&mut state);
    assert!(
        state.queue.queue.has_snooze_changes(),
        "failed async snooze save must restore pending changes for retry"
    );
    assert!(
        state.status_message.as_deref().is_some_and(|msg| {
            msg.starts_with("Could not keep the snoozed pull requests for the next start:")
        }),
        "failed async snooze save must surface an error in status_message: {:?}",
        state.status_message
    );

    // Restore a writable path and unsnooze #7: both the restored #6 snooze and the newer
    // #7 unsnooze are written in chronological order.
    std::fs::remove_dir(&snooze_file).unwrap();
    state.unsnooze_review_queue_row(&seven);
    drain_queue_io(&mut state);
    assert!(!state.queue.queue.has_snooze_changes());
    let on_disk = glintdiff_core::review_queue::Snoozes::load(&snooze_file);
    assert!(
        on_disk.get(&six).is_some(),
        "retried snooze #6 must persist"
    );
    assert!(
        on_disk.get(&seven).is_none(),
        "newer unsnooze #7 must persist"
    );
}

#[test]
fn serialized_async_turn_off_deletes_files_after_inflight_saves() {
    let dir = tempfile::tempdir().unwrap();
    let snapshot_file = dir.path().join("review_queue.json");
    let snooze_file = dir.path().join("review_queue_snoozed.json");
    let now = sample_clock().now();
    let mut queue = ReviewQueue::default();
    fill(&mut queue, items(&[5, 7]), now);
    queue.save(&snapshot_file).unwrap();

    let mut state = AppState::from_config(create_fixture().config, false)
        .with_review_queue_snapshot(snapshot_file.clone())
        .load_in_background();
    state.clock = sample_clock();
    state.fill_review_queue(queue);

    let seven = item("acme/app", 7, "").key;
    // Enqueue an async snooze save, then immediately disable the queue.
    state.ask_snooze_review_queue_row(&seven);
    state.snooze_review_queue_row(SnoozeUntil::Changed);
    state.app_config.review_queue.enabled = false;
    state.review_queue_setting_saved(true);
    drain_queue_io(&mut state);

    assert!(
        !snapshot_file.exists(),
        "snapshot must stay deleted after in-flight saves drain"
    );
    assert!(
        !snooze_file.exists(),
        "snooze file must stay deleted after in-flight saves drain"
    );
    assert!(state.queue.queue.snoozes().is_empty());
}

#[test]
fn opened_from_survives_view_reorder_and_delete_in_settings() {
    let fx = create_fixture();
    let key = fetch_pull_request_locally(&fx);
    let state = AppState::from_config(fx.config.clone(), false)
        .with_review_queue_providers(Arc::new(|_| panic!("Next in Review Queue asks no host")));
    let now = sample_clock().now();
    let mut queue = ReviewQueue::default();
    fill(&mut queue, items(&[7, 5]), now);
    let mut rt = polled_window(state);
    rt.update(|s, _| s.fill_review_queue(queue));
    let seven = item("acme/app", 7, "").key;
    let opened = OpenedPullRequest {
        key: key.clone(),
        target: key.target(),
        pull_request: rt_pull_request(&fx, &key),
        head_oid: "0123456789abcdef0123456789abcdef01234567".into(),
        head_in_fork: false,
        notices: Vec::new(),
    };
    rt.update(|s, _| {
        s.queue.opening = Some(("Needs review".to_string(), seven.clone()));
        s.finish_open_pull_request(Ok(opened));
    });
    settle_frames(&mut rt);
    assert_eq!(rt.state.next_in_queue_view(), Some("Needs review"));

    // Reorder "Needs review" from index 0 to index 1.
    let mut views = glintdiff_core::review_queue::builtin_views();
    views.swap(0, 1);
    rt.update(|s, _| {
        s.app_config.review_queue.views = views.clone();
        s.sync_queue_views();
        s.select_review_queue_view(0);
    });
    settle_frames(&mut rt);
    assert_eq!(rt.state.queue.views()[1].0.name, "Needs review");
    assert_eq!(rt.state.next_in_queue_view(), Some("Needs review"));

    // Delete the view before "Needs review": it shifts back to index 0 and still resolves.
    views.remove(0);
    rt.update(|s, _| {
        s.app_config.review_queue.views = views.clone();
        s.sync_queue_views();
    });
    assert_eq!(rt.state.queue.views()[0].0.name, "Needs review");
    assert_eq!(rt.state.next_in_queue_view(), Some("Needs review"));

    // Delete "Needs review" itself: never redirects to whichever unrelated view is now index 0.
    views.remove(0);
    rt.update(|s, _| {
        s.app_config.review_queue.views = views;
        s.sync_queue_views();
    });
    assert_eq!(rt.state.next_in_queue_view(), None);
    rt.update(|s, _| s.next_in_review_queue());
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("The view Needs review is no longer in the Review Queue.")
    );
}

#[test]
fn ad_hoc_is_snoozed_filter_shows_bring_back_button_and_footer_hint() {
    use glintdiff_core::review_queue::sample::{SampleQueue, sample_queue};

    let mut state = AppState::from_config(create_fixture().config, false);
    state.clock = sample_clock();
    state.no_repository_scene();
    state.fill_review_queue(sample_queue(SampleQueue::LocalFirst));
    let mut rt = window_runtime(state);
    settle(&mut rt);

    // Ordinary "Needs review" view filtered with ad-hoc `is:snoozed`.
    assert_eq!(
        rt.state.queue.views()[rt.state.queue.view_index()].0.name,
        "Needs review"
    );
    rt.update(|s, _| {
        s.set_review_queue_filter("is:snoozed");
    });
    settle(&mut rt);
    assert_eq!(rt.state.queue.rows().len(), 2);
    let first_key = rt.state.queue.rows()[0].row.item.key.clone();
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("Bring back\nu"), "{drawn}");
    // Pressing the button brings it back instead of opening the Snooze dialog.
    rt.update(|s, _| s.select_home_row(0));
    settle(&mut rt);
    click(&mut rt, HOME_SNOOZE_KEY);
    settle(&mut rt);
    assert!(rt.find(QUEUE_SNOOZE_KEY).is_none());
    assert!(rt.state.queue.queue.snooze_of(&first_key).is_none());
    assert_eq!(rt.state.queue.rows().len(), 1);
}

#[test]
fn held_view_refresh_shows_status_note_and_github_settings_reset_freshness() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();

    let runs = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut state = home_app(dir.path());
    state.config_paths = glintdiff_core::config_paths::ConfigPaths::for_file(&cfg_path);
    state.app_config.review_queue.enabled = true;
    let state = state.with_review_queue_providers(fake_providers(
        items(&[7]),
        Vec::new(),
        Arc::clone(&calls),
        None,
        Arc::clone(&runs),
    ));
    let mut rt = polled_window(state);
    assert_eq!(rt.state.queue.runs_started, 1);

    // Choosing Snoozed and pressing `r` shows the status note and starts no run.
    frames(&mut rt);
    let listed = rt.state.queue.runs_started;
    let snoozed_idx = rt
        .state
        .queue
        .views()
        .iter()
        .position(|(_, q)| q.shows_snoozed())
        .unwrap();
    rt.update(|s, _| {
        s.select_review_queue_view(snoozed_idx);
        s.refresh_review_queue();
    });
    assert_eq!(rt.state.queue.runs_started, listed);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(glintdiff_core::review_queue::text::HELD_VIEW_REFRESH_NOTE)
    );

    // Switch back to Needs review (which is fresh) and change `[github] token_env` in
    // Settings: attempt freshness resets and a new run starts immediately.
    rt.update(|s, _| {
        use glintdiff_core::provider_setup::{ProviderKind, SetupField};
        use glintdiff_core::settings_changes::SettingId;
        s.select_review_queue_view(0);
        s.open_settings();
        assert!(s.change_provider(
            ProviderKind::GitHub,
            SettingId::Provider(ProviderKind::GitHub, SetupField::Token),
            |form| form.set_value(SetupField::Token, "GH_CUSTOM_TOKEN"),
        ));
    });
    settle_frames(&mut rt);
    assert_eq!(rt.state.queue.runs_started, listed + 1);
}

/// A review of the fixture with the queue on, two rows listed by `providers`' host.
fn home_over_review(
    home: &std::path::Path,
    fx: &Fixture,
    calls: &Arc<Mutex<Vec<String>>>,
) -> Runtime<AppState> {
    home_over(
        home,
        fx,
        calls,
        vec![
            item("acme/app", 1, "Fix token refresh race"),
            item("acme/web", 2, "New onboarding flow"),
        ],
    )
}

/// The page's review with sixty rows, more than the window shows: `acme/app#400` to
/// `#459`, of which `#412` has the long sample details.
pub(super) fn home_with_long_rows(
    home: &std::path::Path,
    fx: &Fixture,
    calls: &Arc<Mutex<Vec<String>>>,
) -> Runtime<AppState> {
    let rows = (400..460)
        .map(|n| item("acme/app", n, &format!("Change number {n}")))
        .collect();
    home_over(home, fx, calls, rows)
}

fn home_over(
    home: &std::path::Path,
    fx: &Fixture,
    calls: &Arc<Mutex<Vec<String>>>,
    requested: Vec<QueueItem>,
) -> Runtime<AppState> {
    let providers = fake_providers(
        requested,
        Vec::new(),
        Arc::clone(calls),
        None,
        Arc::new(AtomicUsize::new(0)),
    );
    let mut state = window_app(home, &fx.config.repo_path);
    state.app_config.review_queue.enabled = true;
    polled_window(state.with_review_queue_providers(providers))
}

#[test]
fn q_opens_home_over_the_review_and_goes_back_to_it() {
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_over_review(home.path(), &fx, &calls);
    assert!(rt.state.workspace.is_some());
    assert!(rt.find(HOME_KEY).is_none());
    assert!(
        take_calls(&calls).is_empty(),
        "nothing is asked over a review"
    );

    window_key(&mut rt, Key::Text("Q".into()), shift());
    frames(&mut rt);
    assert!(rt.state.home.open);
    for key in [HOME_KEY, HOME_PLACES_KEY, HOME_ROWS_KEY, HOME_OPEN_KEY] {
        assert!(rt.find(key).is_some(), "{key}");
    }
    // Home asked for the view, and for the details of the row it chose.
    let asked = take_calls(&calls);
    assert!(asked.contains(&"list:requested".to_string()), "{asked:?}");
    let first = rt.state.queue.rows()[0].row.item.key.clone();
    assert!(
        asked.contains(&format!("detail:{}", first.number)),
        "{asked:?}"
    );
    let detail = rt.state.home.pane.detail.clone().unwrap();
    assert_eq!(detail.key, first);
    assert_eq!(
        detail.status,
        glintdiff_core::review_queue::detail::DetailStatus::Loaded
    );
    assert!(
        detail
            .branches
            .ends_with(&format!("maria/pr-{}", first.number))
    );

    // Back on the same row, nothing is read again.
    window_key(&mut rt, Key::Text("j".into()), plain());
    window_key(&mut rt, Key::Text("k".into()), plain());
    let asked = take_calls(&calls);
    assert_eq!(
        asked.iter().filter(|c| c.starts_with("detail:")).count(),
        1,
        "only the second row was read: {asked:?}"
    );

    // `Esc` goes back to the review as it was, and the run stops with Home.
    window_key(&mut rt, Key::Escape, plain());
    frames(&mut rt);
    assert!(!rt.state.home.open);
    assert!(rt.find(HOME_KEY).is_none());
    assert!(rt.find("diff-pane").is_some());
    assert!(!rt.state.queue.is_running());

    // So does `Q`, and the palette opens it at the queue, also when it was left elsewhere.
    window_key(&mut rt, Key::Text("Q".into()), shift());
    frames(&mut rt);
    click(&mut rt, HOME_REPOSITORIES_KEY);
    frames(&mut rt);
    assert_eq!(rt.state.home_place(), HomePlace::Repositories);
    window_key(&mut rt, Key::Text("Q".into()), shift());
    assert!(!rt.state.home.open);
    rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::ShowHome));
    frames(&mut rt);
    assert!(rt.state.home.open);
    assert_eq!(
        rt.state.home_place(),
        HomePlace::Repositories,
        "as it was left"
    );
    rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::ShowReviewQueue));
    frames(&mut rt);
    assert_eq!(rt.state.home_place(), HomePlace::Queue);
}

#[test]
fn a_click_selects_a_row_of_the_page_and_enter_or_a_double_click_opens_it() {
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_over_review(home.path(), &fx, &calls);
    rt.update(|s, _| s.show_review_queue());
    frames(&mut rt);
    let second = rt.state.queue.rows()[1].row.item.key.clone();

    // A click selects and shows the details: nothing is opened.
    click(&mut rt, &home_row_key(&second));
    frames(&mut rt);
    assert_eq!(rt.state.home.cursor, 1);
    assert_eq!(
        rt.state.home.pane.detail.as_ref().map(|d| d.key.clone()),
        Some(second.clone())
    );
    assert!(!rt.state.open_pr.open);

    // Enter opens the selected row the way a row of Home opens.
    window_key(&mut rt, Key::Enter, plain());
    assert!(rt.state.open_pr.open);
    assert_eq!(rt.state.open_pr.input.text, second.reference().to_string());
    rt.update(|s, _| s.close_open_pull_request());
    frames(&mut rt);

    // So does a double click.
    let first = rt.state.queue.rows()[0].row.item.key.clone();
    let (x, y) = rt.find(&home_row_key(&first)).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    frames(&mut rt);
    assert!(rt.state.open_pr.open);
    assert_eq!(rt.state.open_pr.input.text, first.reference().to_string());
    assert_eq!(rt.state.home.cursor, 0);
}

#[test]
fn home_folds_its_places_when_narrow_or_by_hand_and_takes_turns_when_narrower() {
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_over_review(home.path(), &fx, &calls);
    rt.update(|s, _| s.show_review_queue());
    frames(&mut rt);
    assert!(rt.state.home.places_shown());

    // By width, while nothing was chosen by hand: folded, then with the rows and the details
    // taking turns, and all of it back in a wide window.
    for (width, places, narrow) in [(1010.0, false, false), (760.0, false, true)] {
        rt.viewport = (width, 700.0);
        rt.update(|_, _| ());
        settle(&mut rt);
        assert_eq!(
            rt.state.home.places_shown(),
            places,
            "{width} {:?}",
            rect_of_key(&rt, HOME_KEY)
        );
        assert_eq!(rt.find(HOME_PLACES_KEY).is_some(), places, "{width}");
        assert_eq!(rt.state.home.narrow(), narrow, "{width}");
        assert!(rt.find(HOME_ROWS_KEY).is_some());
        assert_eq!(rt.find(HOME_OPEN_KEY).is_none(), narrow, "{width}");
    }
    // Narrow: the details take the place of the rows, with a button and a key back.
    window_key(&mut rt, Key::Right, plain());
    frames(&mut rt);
    assert!(rt.find(HOME_ROWS_KEY).is_none() && rt.find(HOME_OPEN_KEY).is_some());
    assert!(home_status(&rt.state).ends_with("Esc back to the rows"));
    click(&mut rt, HOME_BACK_KEY);
    frames(&mut rt);
    assert!(rt.find(HOME_ROWS_KEY).is_some() && rt.find(HOME_OPEN_KEY).is_none());
    click(&mut rt, HOME_DETAILS_KEY);
    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.home.shows_detail() && rt.state.home.open);

    // The places come out over it by hand, and stay out whatever the width.
    click(&mut rt, HOME_PLACES_TOGGLE_KEY);
    frames(&mut rt);
    assert!(rt.find(HOME_PLACES_KEY).is_some() && rt.find(HOME_ROWS_KEY).is_some());
    rt.viewport = (1320.0, 820.0);
    frames(&mut rt);
    assert!(rt.find(HOME_PLACES_KEY).is_some());
    window_key(&mut rt, Key::Text("\\".into()), command());
    frames(&mut rt);
    assert!(rt.find(HOME_PLACES_KEY).is_none());
    assert!(rt.find(HOME_PLACES_TOGGLE_KEY).is_some());
    window_key(&mut rt, Key::Text("b".into()), ctrl());
    assert!(rt.state.home.places_shown());
    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.home.open);
}
#[test]
fn a_github_setting_saved_with_the_page_open_reads_the_details_with_it() {
    let home = tempfile::tempdir().unwrap();
    let cfg_path = home.path().join("config.toml");
    std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&calls);
    // Each provider says which `token_env` it was built with.
    let providers: crate::review_queue_ui::QueueProviders = Arc::new(move |config| {
        vec![(
            "github.com".to_string(),
            Ok(Box::new(Fake {
                requested: vec![
                    item("acme/app", 1, "Fix token refresh race"),
                    item("acme/web", 2, "New onboarding flow"),
                ],
                custom: Vec::new(),
                calls: Arc::clone(&recorded),
                gate: None,
                tag: Some(config.github.token_env.clone().unwrap_or_default()),
            }) as Box<dyn ReviewQueueProvider>),
        )]
    });
    let mut state = window_app(home.path(), &fx.config.repo_path);
    state.config_paths = glintdiff_core::config_paths::ConfigPaths::for_file(&cfg_path);
    state.app_config.review_queue.enabled = true;
    let mut rt = polled_window(state.with_review_queue_providers(providers));
    rt.update(|s, _| s.show_review_queue());
    frames(&mut rt);
    let asked = take_calls(&calls);
    assert!(
        asked
            .iter()
            .any(|c| c.starts_with("detail:") && c.ends_with(':')),
        "read with the settings as they were: {asked:?}"
    );
    assert!(matches!(
        rt.state.home.pane.detail.as_ref().map(|d| &d.status),
        Some(glintdiff_core::review_queue::detail::DetailStatus::Unavailable(_))
    ));

    rt.update(|s, _| {
        use glintdiff_core::provider_setup::{ProviderKind, SetupField};
        use glintdiff_core::settings_changes::SettingId;
        s.open_settings();
        assert!(s.change_provider(
            ProviderKind::GitHub,
            SettingId::Provider(ProviderKind::GitHub, SetupField::Token),
            |form| form.set_value(SetupField::Token, "GH_CUSTOM_TOKEN"),
        ));
    });
    settle_frames(&mut rt);
    assert!(rt.state.home.open);
    // The row shown is read again with the settings as saved, not as the fetch began.
    let asked = take_calls(&calls);
    let details: Vec<&String> = asked.iter().filter(|c| c.starts_with("detail:")).collect();
    assert!(
        !details.is_empty() && details.iter().all(|c| c.ends_with(":GH_CUSTOM_TOKEN")),
        "{asked:?}"
    );
    assert_eq!(
        rt.state.home.pane.detail.as_ref().map(|d| &d.status),
        Some(&glintdiff_core::review_queue::detail::DetailStatus::Loaded)
    );
}

/// The key of the selected row, and of the first.
fn selected_and_first(rt: &Runtime<AppState>) -> (QueueItemKey, QueueItemKey) {
    let rows = rt.state.queue.rows();
    (
        rows[rt.state.home.cursor].row.item.key.clone(),
        rows[0].row.item.key.clone(),
    )
}

#[test]
fn another_view_on_the_page_starts_at_its_first_row_scrolled_to_it() {
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_with_long_rows(home.path(), &fx, &calls);
    rt.update(|s, _| s.show_review_queue());
    frames(&mut rt);
    window_key(&mut rt, Key::End, plain());
    frames(&mut rt);
    assert_eq!(rt.state.home.cursor, 59);
    let (last, first) = selected_and_first(&rt);
    assert!(row_is_visible(&rt, HOME_ROWS_KEY, &home_row_key(&last)));
    assert!(!row_is_visible(&rt, HOME_ROWS_KEY, &home_row_key(&first)));

    // "No open threads" lists the same rows (their threads are not known).
    click(&mut rt, &home_view_key(2));
    frames(&mut rt);
    assert_eq!(rt.state.queue.view_index(), 2);
    assert_eq!(rt.state.queue.rows().len(), 60);
    assert_eq!(rt.state.home.cursor, 0, "starts at its first row");
    let (_, first) = selected_and_first(&rt);
    assert!(
        row_is_visible(&rt, HOME_ROWS_KEY, &home_row_key(&first)),
        "and shows it"
    );

    // Another pull request's details start at their top.
    let rich = rt
        .state
        .queue
        .rows()
        .iter()
        .position(|r| r.row.item.key.number == 412)
        .unwrap();
    rt.update(|s, _| s.select_home_row(rich));
    frames(&mut rt);
    // A description long enough to scroll.
    rt.update(|s, _| {
        use glintdiff_core::review_queue::detail::{DetailAnswer, DetailOutcome, PreparedDetail};
        let row = s.home_selected().unwrap().row.clone();
        let mut detail = glintdiff_core::review_queue::sample::sample_detail(&row.item);
        detail.body = "A paragraph of the description.\n\n".repeat(80);
        let outcome = DetailOutcome::Read(Ok(Box::new(PreparedDetail::prepare(
            detail,
            &Default::default(),
        ))));
        let now = s.clock.now();
        s.home.pane.details.apply(
            DetailAnswer {
                key: row.item.key.clone(),
                outcome,
            },
            now,
        );
        s.sync_queue_detail();
    });
    frames(&mut rt);
    let facts = "home-detail-facts";
    assert!(row_is_visible(&rt, HOME_DETAIL_SCROLL_KEY, facts));
    let [left, top, width, height] = rect_of_key(&rt, HOME_DETAIL_SCROLL_KEY);
    rt.wheel(left + width / 2.0, top + height / 2.0, -600.0);
    frames(&mut rt);
    assert!(
        !row_is_visible(&rt, HOME_DETAIL_SCROLL_KEY, facts),
        "scrolled down"
    );
    window_key(&mut rt, Key::Text("j".into()), plain());
    frames(&mut rt);
    assert!(row_is_visible(&rt, HOME_DETAIL_SCROLL_KEY, facts));
}

#[test]
fn save_as_view_on_the_page_keeps_the_selected_pull_request() {
    let home = tempfile::tempdir().unwrap();
    let cfg_path = home.path().join("config.toml");
    std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_with_long_rows(home.path(), &fx, &calls);
    rt.update(|s, _| {
        s.config_paths = glintdiff_core::config_paths::ConfigPaths::for_file(&cfg_path);
        s.show_review_queue();
    });
    frames(&mut rt);
    rt.update(|s, _| s.set_review_queue_filter("repo:acme/app"));
    frames(&mut rt);
    window_key(&mut rt, Key::End, plain());
    frames(&mut rt);
    let (selected, _) = selected_and_first(&rt);
    rt.update(|s, _| {
        s.begin_save_queue_view();
        s.queue.save_view_name = rune::TextEdit::new("Open ones");
        s.save_view_name_changed();
        s.save_queue_view();
    });
    // The filter's chips are gone with it, and the rows glide up into their place.
    settle(&mut rt);
    assert_eq!(
        rt.state.queue.views()[rt.state.queue.view_index()].0.name,
        "Open ones"
    );
    let (now_selected, _) = selected_and_first(&rt);
    assert_eq!(now_selected, selected, "the rows are the ones on screen");
    assert!(row_is_visible(&rt, HOME_ROWS_KEY, &home_row_key(&selected)));
}

#[test]
fn the_selected_row_is_in_view_when_the_page_opens_again() {
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_with_long_rows(home.path(), &fx, &calls);
    rt.update(|s, _| s.show_review_queue());
    frames(&mut rt);
    window_key(&mut rt, Key::End, plain());
    frames(&mut rt);
    let (last, _) = selected_and_first(&rt);
    window_key(&mut rt, Key::Escape, plain());
    // Long enough for the rows to leave, with their scroll position.
    for _ in 0..20 {
        rt.frame(0.5);
    }
    assert!(rt.find(HOME_ROWS_KEY).is_none());
    rt.update(|s, _| s.show_review_queue());
    frames(&mut rt);
    assert_eq!(rt.state.home.cursor, 59);
    assert!(row_is_visible(&rt, HOME_ROWS_KEY, &home_row_key(&last)));
}

#[test]
fn a_view_moved_in_settings_under_the_page_starts_the_one_in_its_place_at_its_first_row() {
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_with_long_rows(home.path(), &fx, &calls);
    rt.update(|s, _| s.show_review_queue());
    frames(&mut rt);
    click(&mut rt, &home_view_key(2));
    frames(&mut rt);
    window_key(&mut rt, Key::End, plain());
    frames(&mut rt);
    assert_eq!(rt.state.home.cursor, 59);
    // The chosen view moves: the view now in its place, which lists the same rows,
    // starts at its first row.
    let mut views = glintdiff_core::review_queue::builtin_views();
    views.swap(0, 2);
    rt.update(|s, _| {
        s.app_config.review_queue.views = views;
        s.sync_queue_views();
    });
    frames(&mut rt);
    assert_eq!(rt.state.home.cursor, 0);
}

#[test]
fn a_view_renamed_in_settings_under_the_page_keeps_its_selection() {
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_with_long_rows(home.path(), &fx, &calls);
    rt.update(|s, _| s.show_review_queue());
    frames(&mut rt);
    click(&mut rt, &home_view_key(2));
    frames(&mut rt);
    window_key(&mut rt, Key::End, plain());
    frames(&mut rt);
    assert_eq!(rt.state.home.cursor, 59);
    let mut views = glintdiff_core::review_queue::builtin_views();
    views[2].name = "Renamed".to_string();
    rt.update(|s, _| {
        s.app_config.review_queue.views = views;
        s.sync_queue_views();
    });
    frames(&mut rt);
    assert_eq!(rt.state.home.cursor, 59, "the same rows");
}

#[test]
fn the_github_switch_and_the_queue_switch_saved_together_read_the_details_again() {
    let home = tempfile::tempdir().unwrap();
    let cfg_path = home.path().join("config.toml");
    std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&calls);
    let providers: crate::review_queue_ui::QueueProviders = Arc::new(move |config| {
        vec![(
            "github.com".to_string(),
            Ok(Box::new(Fake {
                requested: vec![item("acme/app", 1, "Fix token refresh race")],
                custom: Vec::new(),
                calls: Arc::clone(&recorded),
                gate: None,
                tag: Some(config.github.token_env.clone().unwrap_or_default()),
            }) as Box<dyn ReviewQueueProvider>),
        )]
    });
    let mut state = window_app(home.path(), &fx.config.repo_path);
    state.config_paths = glintdiff_core::config_paths::ConfigPaths::for_file(&cfg_path);
    state.app_config.review_queue.enabled = true;
    let mut rt = polled_window(state.with_review_queue_providers(providers));
    rt.update(|s, _| s.show_review_queue());
    frames(&mut rt);
    take_calls(&calls);
    rt.update(|s, _| {
        use glintdiff_core::provider_setup::{ProviderKind, SetupField};
        use glintdiff_core::settings_changes::SettingId;
        s.open_settings();
        assert!(s.change_provider(
            ProviderKind::GitHub,
            SettingId::Provider(ProviderKind::GitHub, SetupField::Token),
            |form| form.set_value(SetupField::Token, "GH_CUSTOM_TOKEN"),
        ));
        assert!(s.change_setting(SettingId::ReviewQueueRefresh, |c| {
            c.review_queue.refresh_after_minutes += 1;
        }));
    });
    settle_frames(&mut rt);
    let asked = take_calls(&calls);
    assert!(
        asked.iter().any(|c| c == "detail:1:GH_CUSTOM_TOKEN"),
        "{asked:?}"
    );
}

#[test]
fn in_a_narrow_window_another_view_s_or_the_filter_brings_the_rows_back() {
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_over_review(home.path(), &fx, &calls);
    rt.update(|s, _| s.show_review_queue());
    frames(&mut rt);
    rt.viewport.0 = 556.0;
    rt.update(|_, _| ());
    frames(&mut rt);
    for key in ["/", "S"] {
        rt.update(|s, _| s.show_home_detail());
        assert!(rt.state.home.shows_detail());
        window_key(&mut rt, Key::Text(key.into()), plain());
        assert!(!rt.state.home.shows_detail(), "{key}");
        rt.update(|s, _| s.cancel_save_queue_view());
        frames(&mut rt);
    }
    // Another view with rows of its own ("No open threads").
    rt.update(|s, _| s.show_home_detail());
    rt.update(|s, _| s.select_review_queue_view(2));
    assert!(!rt.state.queue.rows().is_empty());
    assert!(!rt.state.home.shows_detail());
}

/// A window whose queue reads every detail from a provider built with `tag`.
fn home_tagged(
    home: &std::path::Path,
    fx: &Fixture,
    calls: &Arc<Mutex<Vec<String>>>,
    tag: &str,
) -> Runtime<AppState> {
    let recorded = Arc::clone(calls);
    let tag = tag.to_string();
    let providers: crate::review_queue_ui::QueueProviders = Arc::new(move |_| {
        vec![(
            "github.com".to_string(),
            Ok(Box::new(Fake {
                requested: vec![
                    item("acme/app", 1, "Fix token refresh race"),
                    item("acme/app", 2, "New onboarding flow"),
                ],
                custom: Vec::new(),
                calls: Arc::clone(&recorded),
                gate: None,
                tag: Some(tag.clone()),
            }) as Box<dyn ReviewQueueProvider>),
        )]
    });
    let mut state = window_app(home, &fx.config.repo_path);
    state.app_config.review_queue.enabled = true;
    let mut rt = polled_window(state.with_review_queue_providers(providers));
    rt.update(|s, _| s.show_review_queue());
    frames(&mut rt);
    assert!(take_calls(calls).iter().any(|c| c.starts_with("detail:")));
    rt
}

#[test]
fn a_host_the_details_found_out_of_reach_holds_its_link_cards_and_the_reverse() {
    use glintdiff_core::link_preview::{FetchOutcome, LinkTarget};
    use glintdiff_core::providers::error::ProviderErrorKind;
    let link = |s: &AppState, url: &str| -> LinkTarget { s.link_card_target(url).unwrap() };
    let now = std::time::Instant::now();
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));

    // Signed out for the details is not signed out for the cards: a public repository
    // answers them without a login.
    let mut rt = home_tagged(home.path(), &fx, &calls, "");
    rt.update(|s, _| {
        let pr = link(s, "https://github.com/acme/web/pull/9");
        s.link_card.previews.peek(pr.clone(), None, now);
        assert_eq!(s.link_card.previews.due(now), Some(pr));
    });

    // Out of reach for the details is out of reach for the cards.
    let mut rt = home_tagged(home.path(), &fx, &calls, "offline");
    rt.update(|s, _| {
        let pr = link(s, "https://github.com/acme/web/pull/9");
        s.link_card.previews.peek(pr, None, now);
        assert_eq!(s.link_card.previews.due(now), None);
        assert_eq!(
            s.link_card
                .previews
                .card(now, &s.clock)
                .and_then(|card| card.note().map(str::to_string))
                .as_deref(),
            Some("GitHub could not be reached: offline?")
        );
    });

    // The reverse: a link card that found the host out of reach holds the next row.
    rt.update(|s, _| {
        s.link_card.previews = Default::default();
        s.home.pane.details.forget_failures();
        let issue = link(s, "https://github.com/acme/web/issues/10");
        s.link_card.previews.peek(issue.clone(), None, now);
        assert_eq!(s.link_card.previews.due(now), Some(issue.clone()));
        s.link_card.previews.answer(
            &issue.url,
            FetchOutcome::Failed {
                kind: ProviderErrorKind::Unreachable,
                retry_at: None,
            },
            now,
        );
    });
    frames(&mut rt);
    take_calls(&calls);
    window_key(&mut rt, Key::Text("j".into()), plain());
    frames(&mut rt);
    assert!(
        !take_calls(&calls).iter().any(|c| c.starts_with("detail:")),
        "the host is held"
    );
    assert_eq!(
        rt.state.home.pane.detail.as_ref().map(|d| &d.status),
        Some(
            &glintdiff_core::review_queue::detail::DetailStatus::Unavailable(
                "github.com could not be reached: offline?".to_string()
            )
        )
    );
}

#[test]
fn a_link_to_a_pull_request_the_page_read_shows_its_details_at_once() {
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_with_long_rows(home.path(), &fx, &calls);
    rt.update(|s, _| s.show_review_queue());
    frames(&mut rt);
    let rich = rt
        .state
        .queue
        .rows()
        .iter()
        .position(|r| r.row.item.key.number == 412)
        .unwrap();
    rt.update(|s, _| s.select_home_row(rich));
    frames(&mut rt);
    let other = usize::from(rich == 0);
    rt.update(|s, _| s.select_home_row(other));
    frames(&mut rt);
    rt.update(|s, tx| {
        s.hover_link(Some("https://github.com/acme/app/pull/412"), None, tx);
        let now = std::time::Instant::now();
        assert_eq!(s.link_card.previews.due(now), None, "nothing to fetch");
        let card = s.link_card.previews.card(now, &s.clock).unwrap();
        assert!(!card.excerpt().is_empty(), "the description the page read");
    });
}

#[test]
fn with_no_review_open_link_cards_are_fetched_only_by_a_state_that_asks_hosts() {
    let fx = create_fixture();
    let mut headless = AppState::from_config(fx.config.clone(), false);
    headless.workspace = None;
    assert!(headless.link_fetch_setup().is_none());

    let home = tempfile::tempdir().unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_over_review(home.path(), &fx, &calls);
    rt.update(|s, _| s.workspace = None);
    let setup = rt.state.link_fetch_setup().unwrap();
    assert!(setup.repository.is_none() && setup.db_path.is_none());
}

#[test]
fn the_details_on_their_way_are_an_activity_of_the_window() {
    use crate::activity_ui::summary;
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_over_review(home.path(), &fx, &calls);
    rt.update(|s, _| s.show_review_queue());
    frames(&mut rt);
    let key = rt.state.home_selected().map(|r| r.row.item.key.clone());
    let Some(key) = key else {
        panic!("the page has rows");
    };
    rt.update(|s, _| {
        let row = s.home_selected().unwrap().row.clone();
        s.home.pane.details.mark_loading(&row);
    });
    assert_eq!(
        summary(&rt.state).as_deref(),
        Some(format!("Reading the details of {}#{}…", key.repo_path, key.number).as_str())
    );
    rt.update(|s, _| s.close_home());
    assert_eq!(summary(&rt.state), None, "gone with the page");
}

#[test]
fn in_a_narrow_window_a_click_selects_and_the_details_take_turns_with_the_rows() {
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_over_review(home.path(), &fx, &calls);
    rt.viewport.0 = 556.0;
    rt.update(|s, _| s.show_review_queue());
    frames(&mut rt);
    assert!(rt.state.home.narrow());
    let second = rt.state.queue.rows()[1].row.item.key.clone();

    // A click only selects: the second press of a double click finds the row still there.
    click(&mut rt, &home_row_key(&second));
    frames(&mut rt);
    assert_eq!(rt.state.home.cursor, 1);
    assert!(!rt.state.home.shows_detail());

    click(&mut rt, HOME_DETAILS_KEY);
    frames(&mut rt);
    assert!(rt.state.home.shows_detail());
    assert!(rt.find(HOME_BACK_KEY).is_some());

    // The filter is with the rows: `f` brings them back before it takes the keyboard.
    window_key(&mut rt, Key::Text("f".into()), plain());
    assert!(!rt.state.home.shows_detail());
}

#[test]
fn next_goes_on_where_the_row_was_opened_whatever_shows_now() {
    let fx = create_fixture();
    let key = fetch_pull_request_locally(&fx);
    let mut state = AppState::from_config(fx.config.clone(), false)
        .with_review_queue_providers(Arc::new(|_| panic!("Next in Review Queue asks no host")));
    state.clock = sample_clock();
    let now = sample_clock().now();
    let mut queue = ReviewQueue::default();
    fill(&mut queue, items(&[7, 5, 3]), now);
    let mut rt = polled_window(state);
    rt.update(|s, _| s.fill_review_queue(queue));
    let rows: Vec<QueueItemKey> = rt
        .state
        .queue
        .rows()
        .iter()
        .map(|shown| shown.row.item.key.clone())
        .collect();
    let opened = OpenedPullRequest {
        key: key.clone(),
        target: key.target(),
        pull_request: rt_pull_request(&fx, &key),
        head_oid: "0123456789abcdef0123456789abcdef01234567".into(),
        head_in_fork: false,
        notices: Vec::new(),
    };
    rt.update(|s, _| {
        s.queue.opening = Some(("Needs review".to_string(), rows[0].clone()));
        s.finish_open_pull_request(Ok(opened));
    });
    settle_frames(&mut rt);

    // Another view was chosen since, and Repositories shows: N goes on in the view the review
    // was opened from, and leaves Home where it is.
    rt.update(|s, _| {
        s.select_review_queue_view(1);
        s.show_home_place(HomePlace::Repositories);
        s.next_in_review_queue();
    });
    assert_eq!(
        rt.state.queue.opening,
        Some(("Needs review".to_string(), rows[1].clone()))
    );
    assert_eq!(rt.state.home_place(), HomePlace::Repositories);
    assert_eq!(rt.state.home_anchor().as_ref(), Some(&rows[1]));

    // A suggestion of the switcher goes on in the first view, whatever Home has chosen.
    rt.update(|s, _| {
        s.close_open_pull_request();
        s.select_review_queue_view(1);
        s.open_review_queue_row_from(&rows[2], RowOrigin::Prompt);
    });
    assert_eq!(
        rt.state.queue.opening,
        Some(("Needs review".to_string(), rows[2].clone()))
    );
}

#[test]
fn next_before_anything_was_opened_starts_at_the_first_row_on_screen() {
    let mut state = AppState::from_config(create_fixture().config, false)
        .with_review_queue_providers(Arc::new(|_| panic!("Next in Review Queue asks no host")));
    state.no_repository_scene();
    let now = state.clock.now();
    state.review_queue_scene(true, |queue| fill(queue, items(&[7, 5, 3]), now));
    state.set_review_queue_filter("Change 5");
    assert_eq!(numbers(&state), [5]);
    assert!(state.queue.opened.is_none());
    let mut rt = polled_window(state);
    rt.update(|s, _| s.next_in_review_queue());
    let (view, key) = rt.state.queue.opening.clone().expect("a row being opened");
    assert_eq!((view.as_str(), key.number), ("Needs review", 5));
}

// ----- What Home says and does ---------------------------------------------------------------

/// The scene called `name`, in a window of the usual size.
fn home_scene_window(name: &str) -> Runtime<AppState> {
    let mut state = AppState::from_config(create_fixture().config, false);
    let (_, scene) = SCENES
        .iter()
        .find(|(scene, _)| *scene == name)
        .unwrap_or_else(|| panic!("no scene {name}"));
    scene(&mut state);
    let mut rt = window_runtime(state);
    settle(&mut rt);
    rt
}

#[test]
fn the_details_follow_the_patterns_for_all_repositories() {
    use glintdiff_core::settings_changes::SettingId;

    let file = super::settings::SettingsFile::new("[review_queue]\nenabled = true\n");
    let mut state = super::settings::start(&create_fixture(), &file);
    let (_, scene) = SCENES.iter().find(|(scene, _)| *scene == "home").unwrap();
    scene(&mut state);
    let mut rt = window_runtime(state);
    settle(&mut rt);
    let tracker = |rt: &Runtime<AppState>| {
        let detail = rt.state.home.pane.detail.as_ref().expect("the details");
        let mut issues = detail.linked_issues.iter();
        let issue = issues.find(|issue| issue.display_key == "PROJ-1234");
        issue.expect("the key in the description").url.clone()
    };
    assert_eq!(tracker(&rt), None);
    let store = |rt: &mut Runtime<AppState>, host: &str| {
        let link = glintdiff_core::autolinks::Autolink {
            key_prefix: "PROJ-".into(),
            url_template: format!("https://{host}.example.com/PROJ-<num>"),
            is_alphanumeric: false,
        };
        rt.update(|s, _| {
            s.change_setting(SettingId::IssueLinkPatterns, |c| {
                c.issue_links.store(&link).unwrap();
            });
        });
        settle(rt);
    };
    for host in ["one", "two"] {
        store(&mut rt, host);
        let url = format!("https://{host}.example.com/PROJ-1234");
        assert_eq!(
            tracker(&rt),
            Some(url),
            "at once, also what was read before"
        );
    }
}

#[test]
fn each_state_of_the_queue_has_its_sentence_and_keeps_the_rows_it_had() {
    // The account's sentence stands above rows that were read before.
    for (scene, says) in [
        (crate::HOME_SIGNED_OUT_SCENE, "gh auth login"),
        (crate::HOME_RATE_LIMITED_SCENE, "limit"),
        (crate::HOME_OFFLINE_SCENE, "Could not reach github.com."),
    ] {
        let rt = home_scene_window(scene);
        let note = text_of_key(&rt, &home_note_key(0));
        assert!(note.contains(says), "{scene}: {note}");
        assert!(
            rt.state.queue.rows().is_empty() || note.contains("Showing rows from"),
            "{scene}: {note}"
        );
    }
    for scene in [crate::HOME_RATE_LIMITED_SCENE, crate::HOME_OFFLINE_SCENE] {
        let rt = home_scene_window(scene);
        assert!(!rt.state.queue.rows().is_empty(), "{scene}");
        assert!(rt.find(HOME_ROWS_KEY).is_some(), "{scene}");
    }

    // Refreshing: what is asked is named, and the rows stay.
    let rt = home_scene_window(crate::HOME_REFRESHING_SCENE);
    assert!(rt.find(crate::activity_ui::QUEUE_ACTIVITY_KEY).is_some());
    assert!(rt.find(HOME_ROWS_KEY).is_some());

    // Nothing here, and where there is something.
    let mut rt = home_scene_window(crate::HOME_EMPTY_SCENE);
    let says = text_of_key(&rt, HOME_EMPTY_KEY);
    assert!(!says.is_empty());
    assert!(rt.find(HOME_ROWS_KEY).is_none());
    if rt.find(HOME_OTHER_VIEW_KEY).is_some() {
        click(&mut rt, HOME_OTHER_VIEW_KEY);
        settle(&mut rt);
        assert!(!rt.state.queue.rows().is_empty());
    }

    // Off: Repositories with the card.
    let rt = home_scene_window(crate::HOME_QUEUE_OFF_SCENE);
    assert!(rt.find(QUEUE_OFF_KEY).is_some());
    assert_eq!(rt.state.home_place(), HomePlace::Repositories);
}

#[test]
fn an_empty_view_leads_to_one_that_has_rows() {
    let mut state = AppState::from_config(create_fixture().config, false);
    state.no_repository_scene();
    let now = state.clock.now();
    let mut seen = item("acme/app", 4, "Looked at before");
    seen.involvement = Involvement {
        review_requested: false,
        reviewed: true,
    };
    state.review_queue_scene(true, |queue| fill(queue, vec![seen], now));
    state.app_config.review_queue.views = vec![
        glintdiff_core::review_queue::QueueView {
            name: "Needs review".to_string(),
            query: "review-requested:@me".to_string(),
        },
        glintdiff_core::review_queue::QueueView {
            name: "Seen".to_string(),
            query: "reviewed-by:@me".to_string(),
        },
    ];
    state.sync_queue_views();
    let mut rt = window_runtime(state);
    settle(&mut rt);
    assert!(rt.state.queue.rows().is_empty());
    assert_eq!(accessible(&rt, HOME_OTHER_VIEW_KEY).1, "Seen has 1");
    click(&mut rt, HOME_OTHER_VIEW_KEY);
    settle(&mut rt);
    assert_eq!(numbers(&rt.state), [4]);
}

#[test]
fn the_stored_queue_shows_at_once_and_is_refreshed_behind_it() {
    let home = tempfile::tempdir().unwrap();
    let file = scratch_home_paths(home.path())
        .review_queue_file()
        .unwrap()
        .to_path_buf();
    // Read a day ago, so it is asked for again.
    let mut kept = ReviewQueue::default();
    let yesterday = Utc::now() - chrono::Duration::days(1);
    fill(&mut kept, items(&[1, 2]), yesterday);
    kept.save(&file).unwrap();

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let providers: QueueProviders = {
        let (calls, gate) = (Arc::clone(&calls), Arc::clone(&gate));
        Arc::new(move |_| {
            vec![(
                "github.com".to_string(),
                Ok(Box::new(Fake {
                    requested: items(&[2, 3]),
                    custom: Vec::new(),
                    calls: Arc::clone(&calls),
                    gate: Some(Arc::clone(&gate)),
                    tag: None,
                }) as Box<dyn ReviewQueueProvider>),
            )]
        })
    };
    let mut state = home_app(home.path()).with_review_queue_snapshot(file);
    state.app_config.review_queue.enabled = true;
    state.background.set_wait(false);
    let mut rt = polled_window(state.with_review_queue_providers(providers));
    let started = std::time::Instant::now();
    while rt.state.queue.rows().is_empty() || !rt.state.queue.is_running() {
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
        rt.frame(1.0 / 60.0);
    }
    // The host has not answered: the rows are the stored ones, and the reader chooses one.
    assert_eq!(numbers(&rt.state), [2, 1]);
    assert!(rt.find(HOME_ROWS_KEY).is_some());
    rt.update(|s, _| s.select_home_row(0));

    let (open, wake) = &*gate;
    *open.lock().unwrap() = true;
    wake.notify_all();
    await_queue(&mut rt);
    assert_eq!(numbers(&rt.state), [3, 2]);
    // The run's rows came in around the chosen one.
    assert_eq!(rt.state.home_selected().unwrap().row.item.key.number, 2);
}

#[test]
fn home_opens_on_the_view_the_settings_name_and_comes_back_as_it_was_left() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    let now = state.clock.now();
    state.app_config.review_queue.home_view = "Re-review".to_string();
    let mut queue = ReviewQueue::default();
    fill(&mut queue, items(&[1, 2]), now);
    state.fill_review_queue(queue);
    let mut rt = polled_window(state);
    let view = |rt: &Runtime<AppState>| {
        let at = rt.state.queue.view_index();
        rt.state.queue.views()[at].0.name.clone()
    };
    window_key(&mut rt, Key::Text("Q".into()), shift());
    frames(&mut rt);
    assert_eq!(view(&rt), "Re-review");

    // As it was left, not on the named view again.
    click(&mut rt, &home_view_key(0));
    frames(&mut rt);
    assert_eq!(view(&rt), "Needs review");
    for _ in 0..2 {
        window_key(&mut rt, Key::Text("Q".into()), shift());
        frames(&mut rt);
    }
    assert!(rt.state.home.open);
    assert_eq!(view(&rt), "Needs review");

    // The setting names another one.
    rt.update(|s, _| {
        s.app_config.review_queue.home_view = "Mine".to_string();
        s.sync_queue_views();
    });
    assert_eq!(view(&rt), "Mine");
    // A name no view has is the first view, as Settings says.
    rt.update(|s, _| {
        s.app_config.review_queue.home_view = "Gone".to_string();
        s.sync_queue_views();
    });
    assert_eq!(view(&rt), "Needs review");
}

#[test]
fn the_strip_counts_the_first_view_whatever_view_home_shows() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    let label = |rt: &Runtime<AppState>| accessible(rt, "btn-home").1;
    let now = state.clock.now();
    let mut queue = ReviewQueue::default();
    fill(&mut queue, items(&[1, 2, 3]), now);
    state.fill_review_queue(queue);
    let mut rt = polled_window(state);
    assert_eq!(label(&rt), "Home, 3 pull requests");
    rt.update(|s, _| {
        s.show_review_queue();
        s.select_review_queue_view(4);
        s.set_review_queue_filter("nothing-matches-this");
    });
    frames(&mut rt);
    assert!(rt.state.queue.rows().is_empty());
    assert_eq!(label(&rt), "Home, 3 pull requests");
    rt.update(|s, _| s.app_config.review_queue.enabled = false);
    frames(&mut rt);
    assert_eq!(label(&rt), "Home");
}

thread_local! {
    /// What [`local_opening`] answers with.
    static FETCHED: std::cell::RefCell<Option<OpenedPullRequest>> =
        const { std::cell::RefCell::new(None) };
}

/// Stands in for the fetch of a pull request that the fixture has fetched already.
pub(super) fn local_opening(
    _: &Path,
    reference: glintdiff_core::pull_request::PullRequestRef,
    _: &glintdiff_core::config::AppConfig,
) -> glintdiff_core::pull_request::PullRequestOpening {
    let fetched = FETCHED.with(|fetched| fetched.borrow().clone());
    glintdiff_core::pull_request::PullRequestOpening::run(reference, move |_| {
        Ok(fetched.expect("a pull request"))
    })
}

/// A review of the fixture with its pull request, `acme/app#7`, in the queue, and Home open.
pub(super) fn home_with_a_fetched_row(fx: &Fixture) -> Runtime<AppState> {
    let key = fetch_pull_request_locally(fx);
    // What makes it a clone of the row's repository.
    let out = std::process::Command::new("git")
        .args(["remote", "add", "origin", "git@github.com:acme/app.git"])
        .current_dir(&fx.config.repo_path)
        .output()
        .expect("git");
    assert!(out.status.success(), "{out:?}");
    let opened = OpenedPullRequest {
        key: key.clone(),
        target: key.target(),
        pull_request: rt_pull_request(fx, &key),
        head_oid: "0123456789abcdef0123456789abcdef01234567".into(),
        head_in_fork: false,
        notices: Vec::new(),
    };
    FETCHED.with(|fetched| *fetched.borrow_mut() = Some(opened));
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_pr.starter = local_opening;
    let now = state.clock.now();
    let mut queue = ReviewQueue::default();
    fill(&mut queue, items(&[7, 5]), now);
    state.fill_review_queue(queue);
    let mut rt = polled_window(state);
    settle(&mut rt);
    text_key(&mut rt, "Q");
    settle(&mut rt);
    let seven = numbers(&rt.state).iter().position(|n| *n == 7).unwrap();
    rt.update(move |s, _| s.select_home_row(seven));
    settle(&mut rt);
    rt
}

#[test]
fn a_row_opened_from_home_joins_the_strip_and_lands_on_its_overview() {
    use crate::frame_ui::WindowTab;

    let fx = create_fixture();
    let mut rt = home_with_a_fetched_row(&fx);
    let before = rt.state.open_items.items().len();
    click(&mut rt, HOME_OPEN_KEY);
    await_opening(&mut rt);
    settle(&mut rt);
    assert!(!rt.state.shows_home(), "{:?}", rt.state.status_message);
    assert_eq!(rt.state.open_items.items().len(), before + 1);
    assert_eq!(rt.state.tab(), WindowTab::Overview);
    let item = rt.state.open_items.active();

    // It is one item: opened again from Home it comes back as it was left.
    // (Opening one puts the prompt back as a start has it, and with it what fetches.)
    rt.update(|s, _| s.open_pr.starter = local_opening);
    text_key(&mut rt, "2");
    settle(&mut rt);
    text_key(&mut rt, "Q");
    settle(&mut rt);
    window_key(&mut rt, Key::Enter, plain());
    await_opening(&mut rt);
    settle(&mut rt);
    assert!(!rt.state.shows_home(), "{:?}", rt.state.open_pr.error);
    assert_eq!(rt.state.open_items.active(), item);
    assert_eq!(rt.state.open_items.items().len(), before + 1);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
}

#[test]
fn unsaved_text_is_asked_about_before_a_row_opens_and_kept_when_the_reader_stays() {
    use crate::repository_ui::{SWITCH_DIALOG_KEY, SWITCH_KEEP_KEY};

    let fx = create_fixture();
    let mut rt = home_with_a_fetched_row(&fx);
    rt.update(|s, _| s.assistant_input = rune::TextEdit::new("Why is this?"));
    window_key(&mut rt, Key::Enter, plain());
    // The fetch counts as on its way until the question is answered.
    let started = std::time::Instant::now();
    while !rt.state.switch_awaits_answer() {
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(5));
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);
    assert!(rt.find(SWITCH_DIALOG_KEY).is_some());
    assert!(rt.state.shows_home());
    click(&mut rt, SWITCH_KEEP_KEY);
    settle(&mut rt);
    assert!(rt.state.shows_home());
    assert_eq!(rt.state.assistant_input.text, "Why is this?");
}

#[test]
fn tab_and_the_brackets_walk_the_views_and_then_repositories() {
    let mut state = AppState::from_config(create_fixture().config, false);
    state.no_repository_scene();
    let now = state.clock.now();
    state.review_queue_scene(true, |queue| fill(queue, items(&[1, 2]), now));
    let views = state.queue.views().len();
    let mut rt = window_runtime(state);
    settle(&mut rt);
    for at in 0..views {
        assert_eq!(rt.state.home_place(), HomePlace::Queue);
        assert_eq!(rt.state.queue.view_index(), at);
        window_key(&mut rt, Key::Tab, plain());
    }
    assert_eq!(rt.state.home_place(), HomePlace::Repositories);
    window_key(&mut rt, Key::Text("]".into()), plain());
    assert_eq!(rt.state.home_place(), HomePlace::Queue);
    assert_eq!(rt.state.queue.view_index(), 0);
    window_key(&mut rt, Key::Text("[".into()), plain());
    assert_eq!(rt.state.home_place(), HomePlace::Repositories);
    // The card of a view does not follow to another place.
    click(&mut rt, &home_view_key(1));
    settle(&mut rt);
    assert_eq!(rt.state.queue.view_index(), 1);
}

#[test]
fn letters_typed_into_the_filter_are_text_and_enter_gives_the_keyboard_back() {
    let mut state = AppState::from_config(create_fixture().config, false);
    state.no_repository_scene();
    let now = state.clock.now();
    state.review_queue_scene(true, |queue| fill(queue, items(&[1, 2]), now));
    let mut rt = polled_window(state);
    window_key(&mut rt, Key::Text("f".into()), plain());
    settle(&mut rt);
    assert!(field_has_focus(&rt, QUEUE_FILTER_KEY));
    type_keys(&mut rt, "Change 2");
    settle(&mut rt);
    assert_eq!(rt.state.queue.filter.text, "Change 2");
    assert_eq!(numbers(&rt.state), [2]);
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(!field_has_focus(&rt, QUEUE_FILTER_KEY));
    window_key(&mut rt, Key::Text("z".into()), plain());
    assert!(rt.state.queue.snooze.is_some());
}

#[test]
fn what_went_wrong_for_an_account_leaves_the_status_bar_to_the_keys() {
    for scene in [
        crate::HOME_SIGNED_OUT_SCENE,
        crate::HOME_RATE_LIMITED_SCENE,
        crate::HOME_OFFLINE_SCENE,
    ] {
        let mut rt = home_scene_window(scene);
        rt.viewport = (760.0, 820.0);
        rt.update(|_, _| ());
        settle(&mut rt);
        assert!(rt.find(&home_note_key(0)).is_some(), "{scene}");
        let says = home_status(&rt.state);
        assert!(says.starts_with("j/k move"), "{scene}: {says}");
        assert!(says.ends_with("Esc back to the review"), "{scene}: {says}");
    }
    // With nothing wrong it says how fresh the rows are.
    let says = home_status(&home_scene_window("home").state);
    assert!(says.starts_with("Review Queue: "), "{says}");
}

#[test]
fn the_place_home_is_at_is_in_view_among_many() {
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let providers = fake_providers(
        vec![item("acme/app", 1, "Fix token refresh race")],
        Vec::new(),
        Arc::new(Mutex::new(Vec::new())),
        None,
        Arc::new(AtomicUsize::new(0)),
    );
    let mut state = window_app(home.path(), &fx.config.repo_path);
    state.app_config.review_queue.enabled = true;
    state.app_config.review_queue.views = (0..40)
        .map(|n| glintdiff_core::review_queue::QueueView {
            name: format!("View {n}"),
            query: "review-requested:@me".to_string(),
        })
        .collect();
    let mut rt = polled_window(state.with_review_queue_providers(providers));
    window_key(&mut rt, Key::Text("Q".into()), shift());
    frames(&mut rt);
    let in_view = |rt: &Runtime<AppState>, key: &str| {
        row_is_visible(rt, crate::home_ui::HOME_PLACES_SCROLL_KEY, key)
    };
    assert!(in_view(&rt, &home_view_key(0)));

    // `[` wraps around to Repositories, the last place, and then to the last view.
    window_key(&mut rt, Key::Text("[".into()), plain());
    frames(&mut rt);
    assert_eq!(rt.state.home_place(), HomePlace::Repositories);
    assert!(in_view(&rt, crate::home_ui::HOME_REPOSITORIES_KEY));
    window_key(&mut rt, Key::Text("[".into()), plain());
    frames(&mut rt);
    assert_eq!(rt.state.queue.view_index(), 39);
    assert!(in_view(&rt, &home_view_key(39)));

    // Home opens again where it was left, and so do the places when they are unfolded.
    window_key(&mut rt, Key::Text("Q".into()), shift());
    frames(&mut rt);
    assert!(!rt.state.shows_home());
    window_key(&mut rt, Key::Text("Q".into()), shift());
    frames(&mut rt);
    assert!(in_view(&rt, &home_view_key(39)));
    for _ in 0..2 {
        rt.update(|s, _| s.toggle_home_places());
        frames(&mut rt);
    }
    assert!(in_view(&rt, &home_view_key(39)));

    // From the last place on to the first.
    for _ in 0..2 {
        window_key(&mut rt, Key::Text("]".into()), plain());
        frames(&mut rt);
    }
    assert_eq!(rt.state.queue.view_index(), 0);
    assert!(in_view(&rt, &home_view_key(0)));
}

#[test]
fn unfolding_the_places_leaves_the_rows_where_the_reader_scrolled_them() {
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_with_long_rows(home.path(), &fx, &calls);
    window_key(&mut rt, Key::Text("Q".into()), shift());
    frames(&mut rt);
    let chosen = home_row_key(&rt.state.home_selected().unwrap().row.item.key);
    let last = home_row_key(&rt.state.queue.rows().last().unwrap().row.item.key);
    rt.update(|_, tx| tx.scroll_into_view(last.clone()));
    frames(&mut rt);
    assert!(!row_is_visible(&rt, HOME_ROWS_KEY, &chosen));
    for _ in 0..2 {
        rt.update(|s, _| s.toggle_home_places());
        frames(&mut rt);
    }
    assert!(row_is_visible(&rt, HOME_ROWS_KEY, &last));
}

#[test]
fn the_filter_is_still_there_when_home_is_left_and_opened_again() {
    let home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut rt = home_with_long_rows(home.path(), &fx, &calls);
    window_key(&mut rt, Key::Text("Q".into()), shift());
    frames(&mut rt);
    let all = numbers(&rt.state);
    window_key(&mut rt, Key::Text("f".into()), plain());
    frames(&mut rt);
    type_keys(&mut rt, "number 41");
    window_key(&mut rt, Key::Enter, plain());
    frames(&mut rt);
    let listed = numbers(&rt.state);
    assert!(!listed.is_empty() && listed.len() < all.len(), "{listed:?}");
    window_key(&mut rt, Key::Escape, plain());
    frames(&mut rt);
    assert!(!rt.state.shows_home());
    window_key(&mut rt, Key::Text("Q".into()), shift());
    frames(&mut rt);
    assert_eq!(rt.state.queue.filter.text, "number 41");
    assert_eq!(numbers(&rt.state), listed);
}

#[test]
fn a_filter_typed_letter_by_letter_comes_back_to_the_chosen_row() {
    let chosen = |rt: &Runtime<AppState>| rt.state.home_selected().map(|s| s.row.item.key.number);
    let type_filter = |rt: &mut Runtime<AppState>, text: &str| {
        window_key(rt, Key::Text("f".into()), plain());
        settle(rt);
        for letter in text.chars() {
            type_keys(rt, &letter.to_string());
            settle(rt);
        }
    };
    let on_the_third_row = || {
        let mut rt = home_scene_window("home");
        for _ in 0..2 {
            window_key(&mut rt, Key::Text("j".into()), plain());
        }
        settle(&mut rt);
        assert_eq!(chosen(&rt), Some(398));
        rt
    };

    // At `ci` no row is listed; the finished filter lists the chosen one among others.
    let mut rt = on_the_third_row();
    type_filter(&mut rt, "ci");
    assert!(numbers(&rt.state).is_empty());
    assert_eq!(chosen(&rt), None);
    for letter in ":failing".chars() {
        type_keys(&mut rt, &letter.to_string());
        settle(&mut rt);
    }
    assert!(numbers(&rt.state).len() > 1, "{:?}", numbers(&rt.state));
    assert_ne!(numbers(&rt.state)[0], 398);
    assert_eq!(chosen(&rt), Some(398));

    // A filter that leaves the row out shows another; without the filter it is back.
    let mut rt = on_the_third_row();
    type_filter(&mut rt, "412");
    assert_eq!(chosen(&rt), Some(412));
    rt.update(|s, _| s.set_review_queue_filter(""));
    settle(&mut rt);
    assert_eq!(chosen(&rt), Some(398));

    // A row the reader moved to since is the choice, and another view starts at its first.
    let mut rt = on_the_third_row();
    type_filter(&mut rt, "412");
    rt.update(|s, _| s.select_home_row(0));
    rt.update(|s, _| s.set_review_queue_filter(""));
    settle(&mut rt);
    assert_eq!(chosen(&rt), Some(412));

    let mut rt = on_the_third_row();
    type_filter(&mut rt, "412");
    rt.update(|s, _| s.select_review_queue_view(1));
    settle(&mut rt);
    rt.update(|s, _| s.select_review_queue_view(0));
    rt.update(|s, _| s.set_review_queue_filter(""));
    settle(&mut rt);
    assert_ne!(chosen(&rt), Some(398));
}

/// The facts of a row are whole or not there: half a size reads as another number. With less
/// room the size goes first, then how far the review is, then that it changed.
#[test]
fn a_row_shows_what_has_room_whole_and_the_checks_and_threads_longest() {
    let (_, scene) = crate::SCENES
        .iter()
        .find(|(name, _)| *name == crate::HOME_LOCAL_SCENE)
        .unwrap();
    let mut state = AppState::from_config(create_fixture().config, false);
    scene(&mut state);
    let mut rt = window_runtime(state);
    let mut seen = Vec::new();
    for width in (760..=1700).step_by(20) {
        rt.viewport.0 = width as f32;
        rt.update(|_, _| ());
        settle(&mut rt);
        let row = rt.state.queue.rows()[0].row.item.key.clone();
        let key = crate::home_ui::home_row_key(&row);
        let [left, top, wide, high] = element_rect(&rt, &key);
        assert!(
            (wide - crate::review_queue_ui::home_rows_width(&rt.state)).abs() < 1.0,
            "{width}: a row is as wide as it is taken to be"
        );
        let words: Vec<(String, [f32; 4])> = rt
            .elements()
            .into_iter()
            // What Home covers comes before its rows.
            .skip_while(|e| e.key.as_deref() != Some(key.as_str()))
            .filter(|e| !e.exiting && e.rect[0] >= left && e.rect[0] < left + wide)
            // The second line.
            .filter(|e| e.rect[1] > top + 0.5 * high - 4.0 && e.rect[1] < top + 0.5 * high + 4.0)
            .filter_map(|e| Some((e.text?, e.rect)))
            .collect();
        let has = |part: &str| {
            let found = words.iter().find(|(text, _)| text.contains(part));
            found.is_some_and(|(text, [x, _, w, _])| {
                let whole = x + w <= left + wide - 11.0 && !text.contains('…');
                assert!(whole, "{width}: {text}");
                true
            })
        };
        let shown = [
            has("unresolved"),
            has("changed since you opened it"),
            has("3 of 6 files marked reviewed"),
            has("2 local drafts"),
            has("+"),
        ];
        assert!(shown[0], "{width}: {words:?}");
        assert!(
            shown.is_sorted_by(|a, b| a >= b),
            "{width}: {shown:?} {words:?}"
        );
        seen.push((width, shown));
    }
    let at = |width: i32| seen.iter().find(|(at, _)| *at == width).unwrap().1;
    assert_eq!(at(1320)[..2], [true; 2], "with the names in the strip");
    assert_eq!(at(880), [true; 5], "the rows have the page for themselves");
    // Of what this machine knows, the end goes first.
    assert!(seen.iter().any(|(_, shown)| shown[2] && !shown[3]));
    assert!(seen.iter().any(|(_, shown)| shown[3] && !shown[4]));
}

/// A long name of the author gives way before a fact does.
#[test]
fn a_long_author_name_is_shortened_before_a_fact_is_left_out() {
    let (_, scene) = crate::SCENES
        .iter()
        .find(|(name, _)| *name == crate::HOME_LOCAL_SCENE)
        .unwrap();
    let mut state = AppState::from_config(create_fixture().config, false);
    scene(&mut state);
    let login = "a-very-long-name-of-an-automated-account";
    state.queue.rows_mut()[0].row.item.author.login = login.to_string();
    let mut rt = window_runtime(state);
    settle(&mut rt);
    let key = crate::home_ui::home_row_key(&rt.state.queue.rows()[0].row.item.key);
    let [left, top, wide, high] = element_rect(&rt, &key);
    let words: Vec<(String, [f32; 4])> = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.rect[0] >= left && e.rect[0] < left + wide)
        .filter(|e| e.rect[1] > top && e.rect[1] < top + high)
        .filter_map(|e| Some((e.text?, e.rect)))
        .collect();
    let of = |part: &str| words.iter().find(|(text, _)| text.contains(part));
    let (_, author) = of("a-very").expect("the author");
    assert!(author[2] > 60.0 && author[2] < 200.0, "{author:?}");
    for fact in ["unresolved", "changed since you opened it"] {
        let (_, rect) = of(fact).unwrap_or_else(|| panic!("{fact}: {words:?}"));
        assert!(rect[0] >= author[0] + author[2]);
        assert!(rect[0] + rect[2] <= left + wide - 11.0);
    }
}
