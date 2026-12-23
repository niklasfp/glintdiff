//! End-to-end GUI benchmark process: runs one scenario against one repository without a window
//! and prints the measurements for `glintdiff-bench run` to collect.
//!
//! It drives the real application state, key handler, background worker and view through a
//! headless `rune::Runtime`: every frame runs the `poll` hook, the view, layout and paint-list
//! building, but nothing is rasterised on the GPU. (`glintdiff-bench run --gui-app` times the real executable with a
//! headless `--snap` launch for that part.) It is not a test and never runs under `cargo test`;
//! see `docs/benchmarks/README.md`.
//!
//! ```bash
//! cargo bench --manifest-path crates/glintdiff-gui/Cargo.toml --bench bench_gui -- \
//!   --repo <PATH> --scenario startup|interactions|session|open-items|one-item \
//!   [--base <REF>] [--mode <MODE>]
//! ```
#![forbid(unsafe_code)]

use std::process::ExitCode;
use std::time::{Duration, Instant};

use glintdiff_bench::report::{Recorder, ScenarioReport, emit};
use glintdiff_bench::scenario::{
    BARE_CARGO_BENCH_HINT, SCENARIO_INTERACTIONS, SCENARIO_ONE_ITEM, SCENARIO_OPEN_ITEMS,
    SCENARIO_SESSION, SCENARIO_STARTUP, ScenarioArgs, started_by_bare_cargo_bench,
};
use glintdiff_core::config::AppConfig;
use glintdiff_core::focus::FocusPane;
use glintdiff_core::git::FlatTreeRow;
use glintdiff_core::store::{AnchorKind, CardFold, CommentState, DiffSide, ReviewComment};
use glintdiff_core::theme::ThemeRegistry;
use glintdiff_gui::frame_ui::WindowTab;
use glintdiff_gui::{
    AppState, DiffLayoutMode, GuiConfig, InspectorTab, MainViewMode, NavScope, NavViewMode,
    handle_key, poll_state, view,
};
use rune::{Env, Key, KeyEvent, Mods, Runtime, Tx};

/// Window size and scale every scenario renders at (the size the README screenshots use).
const SIZE: (f32, f32) = (1320.0, 820.0);
const SCALE: f32 = 2.0;
/// Animation time advanced per frame.
const DT: f64 = 1.0 / 60.0;
/// A point inside the diff pane, where wheel events are sent.
const DIFF_POINT: (f32, f32) = (760.0, 430.0);
/// A point inside the panel on the right.
const PANEL_POINT: (f32, f32) = (1180.0, 430.0);
/// Wheel deltas that scroll down by one notch and by one page, in logical points (a negative
/// delta moves the content up, which is scrolling down).
const WHEEL_NOTCH: f32 = -60.0;
const WHEEL_PAGE: f32 = -700.0;
/// Most pages the scroll-through loop turns before it gives up finding the end.
const MAX_PAGES: usize = 20_000;

/// Longest wait for the worker to answer one input before the scenario gives up.
const WORKER_TIMEOUT: Duration = Duration::from_secs(120);

/// Upper bound on the time one loop of repeated operations may take, so a pathological input
/// cannot stall the whole run. Each loop still takes at least one sample.
const LOOP_BUDGET: Duration = Duration::from_secs(20);

/// The clock a blame's ages are read against, fixed so a run on another day measures the same.
const BLAME_NOW: i64 = 1_796_600_000;

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if started_by_bare_cargo_bench(&raw) {
        eprintln!("bench_gui {BARE_CARGO_BENCH_HINT}");
        return ExitCode::SUCCESS;
    }
    let args = match ScenarioArgs::parse(raw) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("bench_gui: {message}");
            return ExitCode::FAILURE;
        }
    };
    let result = match args.scenario.as_str() {
        SCENARIO_STARTUP => startup(&args),
        SCENARIO_INTERACTIONS => interactions(&args),
        SCENARIO_SESSION => session(&args),
        SCENARIO_OPEN_ITEMS => open_items(&args, SCENARIO_OPEN_ITEMS, true),
        SCENARIO_ONE_ITEM => open_items(&args, SCENARIO_ONE_ITEM, false),
        other => Err(format!(
            "bench_gui has no '{other}' scenario (expected startup, interactions, session, \
             open-items or one-item)"
        )),
    };
    match result {
        Ok((report, gui)) => {
            emit(&report);
            // Exit while the application is still alive: tearing down the widget tree, the
            // watcher and the database connection is not part of what the runner should time.
            let _alive = gui;
            std::process::exit(0);
        }
        Err(message) => {
            eprintln!("bench_gui: {message}");
            ExitCode::FAILURE
        }
    }
}

struct Gui {
    rt: Runtime<AppState>,
}

/// Opens the repository and builds the first frame the way the application does, recording
/// each step as a phase. The configuration file is read (and timed) like at a real start, but
/// the built-in defaults are what the scenario then runs with, so results do not depend on the
/// settings of whoever runs the benchmark.
/// A row of the search lists the benchmarks draw, as a search of the fixture would find it.
fn sample_search_match(index: usize) -> glintdiff_core::search::SearchMatch {
    glintdiff_core::search::SearchMatch {
        path: format!("src/mod{}/file{index}.rs", index % 20),
        line: (index % 400) as u32 + 1,
        column: 4,
        length: 9,
        line_text: "let workspace = workspace();".to_string(),
        is_definition: index.is_multiple_of(7),
    }
}

/// Comment `index` of a long list, on one of `paths`. It lives in memory only.
fn sample_comment(index: usize, paths: &[String]) -> ReviewComment {
    let at = std::time::SystemTime::UNIX_EPOCH;
    ReviewComment {
        id: index as i64 + 1,
        session_id: 1,
        path: paths.get(index % paths.len().max(1)).cloned(),
        anchor_kind: AnchorKind::Line,
        side: DiffSide::New,
        start_line: Some(index as u32 % 40 + 1),
        end_line: None,
        hunk_hash: None,
        label: "comment".to_string(),
        blocking: false,
        state: CommentState::Open,
        body: format!("Remark {index}: `total` is read **twice** here, once per caller."),
        snippet: None,
        github_comment_id: None,
        created_at: at.into(),
        updated_at: at.into(),
        edited_at: None,
        fold: CardFold::default(),
        replies: Vec::new(),
    }
}

fn open_gui(args: &ScenarioArgs, rec: &mut Recorder) -> Result<Gui, String> {
    rec.set_viewport(format!("{}x{}@{}", SIZE.0, SIZE.1, SCALE));
    let _user_config = rec.phase("config_load", || {
        AppConfig::load_default().unwrap_or_default()
    });
    let app_config = AppConfig::default();
    let themes = rec.phase("theme_load", || ThemeRegistry::load(&app_config, None));
    // Fields this benchmark does not set keep their defaults, also ones added later.
    #[allow(clippy::needless_update)]
    let config = GuiConfig {
        repo_path: args.repo.clone(),
        cli_base: args.base.clone(),
        target: args.target.clone(),
        cli_theme: Some("dark".to_string()),
        ..GuiConfig::default()
    };
    let state = rec.phase("state_init", || {
        // As in the window: the worker is asked for the change list and nothing is waited
        // for. The windowed application starts the file watcher; so does the benchmark.
        AppState::from_config_with_app_config_in_background(config, app_config, themes, true)
    });
    if let Some(error) = &state.startup_error {
        return Err(format!("could not open {}: {error}", args.repo.display()));
    }

    let mut rt = rec.phase("runtime_new", || {
        Runtime::new(state, view, SIZE, Env::new(true, SCALE))
    });
    // The application's `poll` hook takes the worker's answers at the start of a frame.
    rt.poll = Some(poll_state);
    // Keys are delivered as the window delivers them.
    rt.on_key = Some(handle_key);
    rec.phase("first_frame", || {
        rt.frame(0.0);
    });
    // The first frame is out: that is where startup ends. What follows arrives after it.
    rec.stop_clock();
    let mut gui = Gui { rt };
    let frame_out = Instant::now();
    gui.settle_until(rec, |state| !state.is_listing_changes());
    let listed = frame_out.elapsed();
    rec.add_phase("changes_listed", listed);
    gui.settle(rec);
    rec.add_phase("file_and_stats", frame_out.elapsed().saturating_sub(listed));

    rec.counter("changed_files", gui.rt.state.entries.len());
    rec.counter("first_file_diff_rows", diff_rows(&gui.rt.state));
    Ok(gui)
}

/// Rows the diff pane lays out for the focused file in the current layout.
fn diff_rows(state: &AppState) -> usize {
    let Some(focused) = &state.focused else {
        return 0;
    };
    focused
        .diff
        .hunks
        .iter()
        .map(|h| match state.diff_layout {
            DiffLayoutMode::SideBySide => h.side_by_side.len(),
            DiffLayoutMode::Unified => h.lines.len(),
        })
        .sum()
}

/// Runs `step` up to `max` times, stopping early once [`LOOP_BUDGET`] is used up or `step`
/// returns `false`. Returns how many times it ran.
fn repeat(max: usize, mut step: impl FnMut() -> bool) -> usize {
    let started = Instant::now();
    let mut done = 0;
    while done < max {
        let again = step();
        done += 1;
        if !again || started.elapsed() > LOOP_BUDGET {
            break;
        }
    }
    done
}

impl Gui {
    /// Applies a state change and builds the next frame; records the whole as `ui:<name>`:
    /// how long the UI thread was busy before the frame was out. When the change started
    /// background work, also records `settled:<name>`: until the result of that work was on
    /// screen.
    fn act(&mut self, rec: &mut Recorder, name: &str, change: impl FnOnce(&mut AppState, &mut Tx)) {
        let start = Instant::now();
        self.rt.update(change);
        self.rt.frame(DT);
        rec.sample(&format!("ui:{name}"), start.elapsed());
        if self.rt.state.is_loading() {
            self.settle(rec);
            rec.sample(&format!("settled:{name}"), start.elapsed());
        }
    }

    /// Waits until the worker has answered everything it was asked. Each time answers have
    /// arrived they are applied and a frame is built, as the window does when the worker
    /// wakes it; that is recorded as `ui:apply_<kind>`, the time the UI thread is busy with
    /// an answer.
    fn settle(&mut self, rec: &mut Recorder) {
        self.settle_until(rec, |_| false);
    }

    /// [`Self::settle`], stopping early once `done` says so.
    fn settle_until(&mut self, rec: &mut Recorder, done: impl Fn(&AppState) -> bool) {
        let started = Instant::now();
        while self.rt.state.is_loading() && !done(&self.rt.state) {
            let kind = if self.rt.state.pending_load().is_some() {
                "file_loaded"
            } else if self.rt.state.is_listing_repo_files() {
                "repo_files_loaded"
            } else {
                "other"
            };
            let apply = Instant::now();
            let mut applied = false;
            self.rt.update(|s, _| applied = s.poll_worker());
            if applied {
                self.rt.frame(DT);
                rec.sample(&format!("ui:apply_{kind}"), apply.elapsed());
            } else if started.elapsed() > WORKER_TIMEOUT {
                rec.note(format!(
                    "the worker did not answer within {} s; later numbers are not valid",
                    WORKER_TIMEOUT.as_secs()
                ));
                return;
            } else {
                std::thread::sleep(Duration::from_micros(50));
            }
        }
    }

    /// Sends a key press as the window delivers it: the frame takes the answers of the worker
    /// and then routes the key, which is the order the application's key handler counts on.
    /// Recorded like [`Self::act`].
    fn key(&mut self, rec: &mut Recorder, name: &str, key: Key, mods: Mods) {
        self.key_as(rec, key, mods, |_| name);
    }

    /// [`Self::key`] for a key whose step is named by what the key did.
    fn key_as<'a>(
        &mut self,
        rec: &mut Recorder,
        key: Key,
        mods: Mods,
        name: impl FnOnce(&AppState) -> &'a str,
    ) {
        let start = Instant::now();
        self.rt.key(KeyEvent { key, mods });
        self.rt.frame(DT);
        let busy = start.elapsed();
        let name = name(&self.rt.state);
        rec.sample(&format!("ui:{name}"), busy);
        if self.rt.state.is_loading() {
            self.settle(rec);
            rec.sample(&format!("settled:{name}"), start.elapsed());
        }
    }

    fn text_key(&mut self, rec: &mut Recorder, name: &str, text: &str) {
        self.key(rec, name, Key::Text(text.into()), Mods::default());
    }

    /// Frames of an unchanged view: `frame:idle_<name>` (nothing invalidated, so the view is
    /// not re-run) and `frame:rebuild_<name>` (the view re-runs and the tree is laid out again,
    /// which is what any state change costs).
    fn frames(&mut self, rec: &mut Recorder, name: &str, count: usize) {
        let idle = format!("frame:idle_{name}");
        repeat(count, || {
            let start = Instant::now();
            self.rt.frame(DT);
            rec.sample(&idle, start.elapsed());
            true
        });
        let rebuild = format!("frame:rebuild_{name}");
        repeat(count, || {
            let start = Instant::now();
            self.rt.invalidate();
            self.rt.frame(DT);
            rec.sample(&rebuild, start.elapsed());
            true
        });
    }

    /// One wheel event over the diff pane, and the frame that shows the result.
    fn wheel(&mut self, rec: &mut Recorder, name: &str, distance: f32) {
        self.wheel_at(rec, name, DIFF_POINT, distance);
    }

    fn wheel_at(&mut self, rec: &mut Recorder, name: &str, at: (f32, f32), distance: f32) {
        let start = Instant::now();
        self.rt.wheel(at.0, at.1, distance);
        self.rt.frame(DT);
        rec.sample(&format!("ui:{name}"), start.elapsed());
    }

    fn scroll_key(&self) -> &'static str {
        match self.rt.state.main_view_mode {
            MainViewMode::Diff => "diff-scroll",
            MainViewMode::Source => "source-scroll",
        }
    }

    /// The changed text file with the most changed lines: the large diff of this repository.
    fn largest_diff_path(&self) -> Option<String> {
        self.rt
            .state
            .entries
            .iter()
            .filter(|e| !e.stat.is_binary)
            .max_by_key(|e| e.stat.additions + e.stat.deletions)
            .map(|e| e.stat.path.clone())
    }
}

/// What a scenario hands back: its measurements, and the application to keep alive until exit.
type Outcome = Result<(ScenarioReport, Gui), String>;

fn startup(args: &ScenarioArgs) -> Outcome {
    let mut rec = Recorder::new("gui", SCENARIO_STARTUP, &args.label);
    let gui = open_gui(args, &mut rec)?;
    rec.note(
        "application state, view, layout and paint list of the first frame in a headless \
         runtime; no window and no GPU work (see the gui-app row for the real executable)",
    );
    Ok((rec.finish(), gui))
}

fn interactions(args: &ScenarioArgs) -> Outcome {
    let mut rec = Recorder::new("gui", SCENARIO_INTERACTIONS, &args.label);
    let mut gui = open_gui(args, &mut rec)?;
    rec.memory("after_open");

    // Review ↔ Repo: the source view of the repository tree and back.
    gui.text_key(&mut rec, "switch_to_repo_view", "\\");
    gui.frames(&mut rec, "repo_view_first_file", 30);

    // The blame gutter of the source in Repo View: the toggle and its first window on the
    // blame thread, a jump to the end (which asks for the rest when the file is longer than
    // that window), and off again.
    if gui.rt.state.view() == glintdiff_gui::WorkspaceView::Repo
        && gui.rt.state.main_view_mode == MainViewMode::Source
    {
        gui.rt.update(|s, _| s.blame.now = Some(BLAME_NOW));
        let started = Instant::now();
        gui.act(&mut rec, "blame_toggle", |s, _| s.toggle_blame());
        while gui.rt.state.blame.loading && started.elapsed() < WORKER_TIMEOUT {
            gui.rt.update(|s, _| {
                s.poll_blame();
            });
            gui.rt.frame(DT);
            std::thread::sleep(Duration::from_micros(100));
        }
        rec.sample("settled:blame_toggle", started.elapsed());
        rec.counter(
            "blame_lines",
            gui.rt
                .state
                .blame
                .file
                .as_ref()
                .map(|file| file.lines.len())
                .unwrap_or(0),
        );
        gui.frames(&mut rec, "blame_view", 20);
        gui.act(&mut rec, "blame_focus_main", |s, _| {
            s.focus = FocusPane::Diff
        });
        let jump_started = Instant::now();
        gui.text_key(&mut rec, "blame_jump_bottom", "G");
        while gui.rt.state.blame.loading && jump_started.elapsed() < WORKER_TIMEOUT {
            gui.rt.update(|s, _| {
                s.poll_blame();
            });
            gui.rt.frame(DT);
            std::thread::sleep(Duration::from_micros(100));
        }
        rec.sample("settled:blame_jump_bottom", jump_started.elapsed());
        gui.frames(&mut rec, "blame_scrolled", 10);
        rec.counter(
            "blame_lines_after_jump",
            gui.rt
                .state
                .blame
                .file
                .as_ref()
                .map(|file| file.lines.len())
                .unwrap_or(0),
        );
        gui.act(&mut rec, "blame_toggle_off", |s, _| s.toggle_blame());
    }

    // The file through time: its commits above it, two versions back, and away again.
    gui.text_key(&mut rec, "file_time_open", "H");
    gui.settle(&mut rec);
    for _ in 0..2 {
        gui.text_key(&mut rec, "file_time_older", "<");
        gui.settle(&mut rec);
    }
    gui.frames(&mut rec, "file_time_drawn", 10);
    gui.text_key(&mut rec, "file_time_close", "H");
    gui.settle(&mut rec);

    // History: the commits, their filters, the next page, a commit and the ones after it.
    gui.text_key(&mut rec, "open_commits_g", "g");
    gui.text_key(&mut rec, "open_commits_c", "c");
    gui.frames(&mut rec, "commits_list", 10);
    gui.text_key(&mut rec, "commit_cycle_scope", "a");
    gui.text_key(&mut rec, "commit_toggle_merges", "m");
    gui.act(&mut rec, "commit_load_more", |s, _| {
        if s.history.log.can_load_more() {
            s.history.cursor = s.history.len().saturating_sub(1);
            s.history_activate();
        }
    });
    repeat(20, || {
        gui.text_key(&mut rec, "commit_step", "k");
        true
    });
    gui.settle(&mut rec);
    gui.act(&mut rec, "open_commit", |s, _| {
        if !s.history.is_empty() {
            s.history.cursor = 0;
            s.history_activate();
        }
    });
    gui.frames(&mut rec, "commit_inspector", 10);
    // Repository search, textual references, in-file find and the tree filters. The lists are
    // answered with a fixed result set, so the step measures the list and its rows;
    // `glintdiff-bench --bench search` measures the scanner itself.
    gui.act(&mut rec, "open_repo_search", |s, _| s.open_repo_search());
    gui.act(&mut rec, "type_repo_search", |s, _| {
        s.search_input = rune::TextEdit::new("workspace");
        s.sync_search_input();
    });
    gui.act(&mut rec, "apply_repository_search_results", |s, _| {
        if let Some(seq) = s.search.as_ref().map(|search| search.seq) {
            s.apply_search_event(
                seq,
                glintdiff_core::search::SearchEvent::Batch {
                    matches: (0..200).map(sample_search_match).collect(),
                    scanned: 5_000,
                    total: 5_000,
                },
            );
            s.apply_search_event(
                seq,
                glintdiff_core::search::SearchEvent::Finished {
                    scanned: 5_000,
                    total: 5_000,
                    capped: false,
                    files_cut: false,
                    listing_capped: false,
                    limited: false,
                    elapsed_ms: 20,
                },
            );
        }
    });
    gui.frames(&mut rec, "repository_search_results_drawn", 40);
    gui.act(&mut rec, "close_repo_search", |s, _| s.close_search());

    gui.act(&mut rec, "open_references", |s, _| s.open_references(None));
    gui.act(&mut rec, "apply_references_results", |s, _| {
        if let Some(seq) = s.search.as_ref().map(|search| search.seq) {
            s.apply_search_event(
                seq,
                glintdiff_core::search::SearchEvent::Batch {
                    matches: (0..100).map(sample_search_match).collect(),
                    scanned: 5_000,
                    total: 5_000,
                },
            );
            s.apply_search_event(
                seq,
                glintdiff_core::search::SearchEvent::Finished {
                    scanned: 5_000,
                    total: 5_000,
                    capped: true,
                    files_cut: false,
                    listing_capped: false,
                    limited: false,
                    elapsed_ms: 12,
                },
            );
        }
    });
    gui.frames(&mut rec, "references_drawn", 40);
    gui.act(&mut rec, "close_references", |s, _| s.close_search());

    gui.act(&mut rec, "open_find_in_file", |s, _| s.open_find_in_file());
    gui.act(&mut rec, "type_find_in_file", |s, _| {
        s.find_input = rune::TextEdit::new("workspace");
        s.sync_find_input();
    });
    gui.frames(&mut rec, "find_in_file_drawn", 40);
    gui.act(&mut rec, "close_find_in_file", |s, _| s.close_find());

    gui.act(&mut rec, "filter_tree_by_path", |s, _| {
        s.tree_filter_path = rune::TextEdit::new("src");
        s.sync_tree_filter_path();
        s.cycle_tree_language();
        s.toggle_hide_generated();
    });
    gui.frames(&mut rec, "tree_filtered_drawn", 40);

    // The branches beside the commits: the list, its filter, going through it, Browse-at-Ref.
    // `gc` shows History, and once more gives the branches the keyboard.
    gui.text_key(&mut rec, "open_branches_g", "g");
    gui.text_key(&mut rec, "open_branches_c", "c");
    gui.text_key(&mut rec, "branches_keyboard_g", "g");
    gui.text_key(&mut rec, "branches_keyboard_c", "c");
    gui.frames(&mut rec, "branches_list", 10);
    gui.settle(&mut rec);
    gui.text_key(&mut rec, "branch_filter_f", "f");
    gui.text_key(&mut rec, "branch_filter_type", "main");
    gui.key(&mut rec, "branch_filter_done", Key::Enter, Mods::default());
    gui.key(
        &mut rec,
        "branch_move",
        Key::Text("j".into()),
        Mods::default(),
    );
    gui.settle(&mut rec);
    if !gui.rt.state.branches_shown() {
        return Err("the branches are not shown: gc did not reach History".to_string());
    }
    let rows = gui.rt.state.branch_rows();
    let index = (0..rows.len())
        .find(|index| {
            matches!(
                rows.get(*index),
                Some(glintdiff_gui::rows::BranchRow::Ref(_))
            )
        })
        .ok_or_else(|| "the list of History has no ref row to browse".to_string())?;
    gui.rt.state.branches.cursor = index;
    gui.text_key(&mut rec, "branch_browse", "b");
    gui.frames(&mut rec, "browse_ref_source", 10);
    gui.key(&mut rec, "branch_return", Key::Escape, Mods::default());
    gui.text_key(&mut rec, "switch_to_review_view", "\\");
    rec.memory("after_repo_round_trip");

    // Frame time of the first file in both layouts.
    gui.frames(&mut rec, "split_first_file", 60);
    gui.text_key(&mut rec, "toggle_layout_first_file", "s");
    gui.frames(&mut rec, "unified_first_file", 60);
    gui.text_key(&mut rec, "toggle_layout_first_file", "s");

    // Open the largest diff of the change set.
    if let Some(path) = gui.largest_diff_path() {
        let target = path.clone();
        gui.act(&mut rec, "open_largest_diff", move |s, _| {
            s.select_file(&target);
        });
        if let Some(focused) = &gui.rt.state.focused {
            rec.counter("largest_diff_additions", focused.diff.additions);
            rec.counter("largest_diff_deletions", focused.diff.deletions);
            rec.counter("largest_diff_hunks", focused.diff.hunks.len());
            rec.counter("largest_diff_new_bytes", focused.blobs.new_text.len());
        }
        rec.counter("largest_diff_rows_split", diff_rows(&gui.rt.state));
        rec.note(format!("largest diff: {path}"));
    }
    rec.memory("after_large_diff");

    gui.frames(&mut rec, "split_large_diff", 30);
    gui.text_key(&mut rec, "toggle_layout_large_diff", "s");
    rec.counter("largest_diff_rows_unified", diff_rows(&gui.rt.state));
    gui.frames(&mut rec, "unified_large_diff", 30);
    gui.text_key(&mut rec, "toggle_layout_large_diff", "s");

    // Scrolling: by wheel notch, then page by page to the end of the diff.
    repeat(300, || {
        gui.wheel(&mut rec, "scroll_wheel", WHEEL_NOTCH);
        true
    });
    let scroll_key = gui.scroll_key();
    let mut pages = 0usize;
    let mut at_end = Some(false);
    repeat(MAX_PAGES, || {
        gui.wheel(&mut rec, "scroll_page_through_diff", WHEEL_PAGE);
        pages += 1;
        at_end = gui.rt.scroll_at_bottom(scroll_key);
        at_end == Some(false)
    });
    rec.counter("pages_scrolled_through_diff", pages);
    match at_end {
        Some(true) => {}
        Some(false) => rec.note(format!(
            "scrolling through the largest diff stopped after {pages} pages (limits: {} s, \
             {MAX_PAGES} pages), before the end",
            LOOP_BUDGET.as_secs()
        )),
        None => rec.note(format!(
            "the scroll view '{scroll_key}' was not found: scrolling through the diff was not measured"
        )),
    }
    rec.memory("after_scroll_end_to_end");

    // The keyboard in the diff pane: to the top and the bottom, the cursor line by line, and
    // from hunk to hunk. The keys that move go to the pane that has the keyboard.
    let opened_on = gui.rt.state.active_diff_cursor;
    gui.act(&mut rec, "focus_diff_pane", |s, tx| {
        s.focus_pane(FocusPane::Diff, tx)
    });
    // `gg`: the first key only arms the chord, the second one jumps.
    gui.text_key(&mut rec, "g_prefix", "g");
    gui.text_key(&mut rec, "jump_top", "g");
    repeat(300, || {
        gui.text_key(&mut rec, "scroll_line", "j");
        true
    });
    gui.text_key(&mut rec, "jump_bottom", "G");
    gui.text_key(&mut rec, "g_prefix", "g");
    gui.text_key(&mut rec, "jump_top", "g");
    for (name, key) in [("next_hunk", "n"), ("prev_hunk", "p")] {
        repeat(200, || {
            let before = gui.rt.state.cursor_line();
            gui.text_key(&mut rec, name, key);
            gui.rt.state.cursor_line() != before
        });
    }
    // The steps below start where the file opened: at its top, the cursor on its first change.
    gui.text_key(&mut rec, "g_prefix", "g");
    gui.text_key(&mut rec, "jump_top", "g");
    gui.rt.update(|s, _| s.active_diff_cursor = opened_on);
    gui.rt.frame(DT);

    // A selection of the whole diff, most of it in rows that are not built: selecting it,
    // frames and scrolling while it lasts, and copying it. The copy goes to a clipboard in
    // memory, never the system's.
    let clipboard = rune::clipboard::memory();
    gui.rt.use_clipboard(&clipboard);
    let command = Mods {
        cmd: true,
        ..Mods::default()
    };
    gui.key(&mut rec, "select_all", Key::Command('a'), command);
    if gui.rt.selected_text().is_none() {
        rec.note("select all selected nothing in the diff: the selection was not measured");
    }
    gui.frames(&mut rec, "selected_large_diff", 30);
    repeat(100, || {
        gui.wheel(&mut rec, "scroll_wheel_selected", WHEEL_NOTCH);
        true
    });
    gui.key(&mut rec, "copy_selection", Key::Command('c'), command);
    rec.counter(
        "copied_lines",
        clipboard.text().map_or(0, |text| text.lines().count()),
    );
    gui.act(&mut rec, "clear_selection", |_, tx| {
        tx.clear_text_selection()
    });

    // The options that recompute the diff. Each pair of toggles ends where it started, also
    // when the loop budget cuts it short.
    repeat(2, || {
        gui.text_key(&mut rec, "toggle_whitespace", "w");
        true
    });
    if gui.rt.state.diff_opts.ignore_whitespace {
        gui.text_key(&mut rec, "toggle_whitespace", "w");
    }
    repeat(5, || {
        gui.act(&mut rec, "expand_context", |s, _| s.expand_gap(0));
        true
    });
    repeat(2, || {
        gui.act(&mut rec, "toggle_full_context", |s, _| {
            s.toggle_full_context()
        });
        true
    });
    if gui.rt.state.diff_opts.expand_all_context {
        gui.act(&mut rec, "toggle_full_context", |s, _| {
            s.toggle_full_context()
        });
    }

    // Go to definition from the first changed line: first with an empty symbol index.
    for lookup in 0..6 {
        let name = if lookup == 0 {
            "peek_definition_first"
        } else {
            "peek_definition"
        };
        gui.text_key(&mut rec, name, "K");
        gui.key(&mut rec, "close_overlay", Key::Escape, Mods::default());
    }

    // A file over the load cap: opening it shows the notice, "load anyway" reads and diffs it.
    let over_cap = gui
        .rt
        .state
        .entries
        .iter()
        .find(|e| e.stat.truncated)
        .map(|e| e.stat.path.clone());
    if let Some(path) = over_cap {
        let (open, load) = (path.clone(), path.clone());
        gui.act(&mut rec, "open_file_over_cap", move |s, _| {
            s.select_file(&open);
        });
        gui.act(&mut rec, "load_anyway", move |s, _| {
            s.load_whole(&load, MainViewMode::Diff);
        });
        rec.counter("over_cap_diff_rows", diff_rows(&gui.rt.state));
        rec.note(format!("file over the load cap: {path}"));
    }

    // File switching with `j` in the triage list, which has to have the keyboard. The cursor
    // rests on the heading of a group on its way, where no file is opened.
    gui.act(&mut rec, "focus_navigator", |s, tx| {
        s.focus_pane(FocusPane::Files, tx)
    });
    repeat(100, || {
        let file = gui.rt.state.selected_path.clone();
        let heading = gui.rt.state.nav_cursor.clone();
        gui.key_as(&mut rec, Key::Text("j".into()), Mods::default(), |s| {
            if s.selected_path != file {
                "file_switch"
            } else {
                "navigator_heading"
            }
        });
        gui.rt.state.selected_path != file || gui.rt.state.nav_cursor != heading
    });

    // Navigator modes and collapsing folders in the directory tree.
    repeat(5, || {
        gui.text_key(&mut rec, "cycle_nav_mode", "t");
        true
    });
    gui.act(&mut rec, "show_directory_tree", |s, _| {
        s.nav_mode = NavViewMode::DirectoryTree;
    });
    let folders: Vec<String> = gui
        .rt
        .state
        .visible_tree_rows()
        .into_iter()
        .filter_map(|row| match row {
            FlatTreeRow::Dir { dir_path, .. } => Some(dir_path),
            FlatTreeRow::File { .. } => None,
        })
        .take(20)
        .collect();
    let mut folders = folders.into_iter();
    repeat(20, || {
        let Some(folder) = folders.next() else {
            return false;
        };
        let (collapse, expand) = (folder.clone(), folder);
        gui.act(&mut rec, "tree_collapse", move |s, _| {
            s.toggle_dir_collapsed(&collapse)
        });
        gui.act(&mut rec, "tree_expand", move |s, _| {
            s.toggle_dir_collapsed(&expand)
        });
        true
    });

    // The whole repository tree, and viewing unchanged source files from it.
    gui.text_key(&mut rec, "show_all_files", "a");
    rec.counter("repo_files", gui.rt.state.repo_files.len());
    let changed: std::collections::HashSet<String> = gui
        .rt
        .state
        .entries
        .iter()
        .map(|e| e.stat.path.clone())
        .collect();
    let step = (gui.rt.state.repo_files.len() / 40).max(1);
    let sources: Vec<String> = gui
        .rt
        .state
        .repo_files
        .iter()
        .step_by(step)
        .filter(|p| !changed.contains(*p))
        .take(40)
        .cloned()
        .collect();
    let mut sources = sources.into_iter();
    repeat(40, || {
        let Some(path) = sources.next() else {
            return false;
        };
        gui.act(&mut rec, "open_source_file", move |s, _| {
            s.open_repo_file(&path, true);
        });
        true
    });
    if gui.rt.state.main_view_mode == MainViewMode::Source {
        gui.frames(&mut rec, "source_view", 30);
        // The symbol list of that file: show it, narrow the outline as typed, jump to the
        // first match. The drawer is put back for the steps that follow.
        let (inspector_open, inspector_tab) =
            (gui.rt.state.inspector_open, gui.rt.state.inspector_tab);
        rec.counter("symbol_rows", gui.rt.state.symbols.rows().len());
        gui.act(&mut rec, "symbols_open", |s, _| {
            s.inspector_open = true;
            s.inspector_tab = InspectorTab::AstSymbols;
        });
        let mut typed = String::new();
        for ch in "new".chars() {
            typed.push(ch);
            let text = typed.clone();
            gui.act(&mut rec, "symbols_filter_type", move |s, _| {
                s.set_symbol_filter(&text);
            });
        }
        gui.act(&mut rec, "symbols_jump", |s, tx| {
            s.activate_selected_symbol(Some(tx));
        });
        gui.act(&mut rec, "symbols_filter_clear", |s, _| {
            s.set_symbol_filter("")
        });
        gui.rt.update(move |s, _| {
            s.inspector_open = inspector_open;
            s.inspector_tab = inspector_tab;
        });
    }
    gui.text_key(&mut rec, "show_changed_files", "a");
    debug_assert_eq!(gui.rt.state.nav_scope, NavScope::Changed);

    // A pull request with a long description: show the PR tab and rebuild it. The review's
    // own context and the drawer are put back for the steps that follow.
    {
        let (inspector_open, inspector_tab) =
            (gui.rt.state.inspector_open, gui.rt.state.inspector_tab);
        let own = gui.rt.state.external.clone();
        let mut context = glintdiff_core::providers::sample_description_context();
        if let Some(pr) = &mut context.pull_request {
            pr.body = pr.body.repeat(40);
            rec.counter("pr_description_bytes", pr.body.len());
        }
        gui.act(&mut rec, "pr_description_open", move |s, _| {
            s.set_external(context);
            s.inspector_open = true;
            s.inspector_tab = InspectorTab::PrAndIssues;
        });
        gui.frames(&mut rec, "pr_description", 30);
        gui.rt.update(move |s, _| {
            s.set_external(own);
            s.inspector_open = inspector_open;
            s.inspector_tab = inspector_tab;
        });
    }

    // A long list of comments in the panel on the right, and the same ones handed off.
    {
        let (inspector_open, inspector_tab) =
            (gui.rt.state.inspector_open, gui.rt.state.inspector_tab);
        let own = gui.rt.state.all_comments.clone();
        gui.act(&mut rec, "show_changes_tab", |s, _| {
            s.show_tab(WindowTab::Changes, None);
        });
        let entries = &gui.rt.state.entries;
        let paths: Vec<String> = entries
            .iter()
            .take(50)
            .map(|e| e.stat.path.clone())
            .collect();
        gui.act(&mut rec, "comments_open", move |s, _| {
            s.all_comments = (0..500).map(|n| sample_comment(n, &paths)).collect();
            s.refresh_comment_bodies();
            s.inspector_open = true;
            s.inspector_tab = InspectorTab::Comments;
        });
        gui.frames(&mut rec, "comments", 30);
        repeat(100, || {
            gui.wheel_at(&mut rec, "scroll_comments", PANEL_POINT, WHEEL_NOTCH);
            true
        });
        gui.text_key(&mut rec, "hand_off_open", "P");
        gui.frames(&mut rec, "hand_off", 30);
        gui.key(&mut rec, "hand_off_close", Key::Escape, Mods::default());
        gui.rt.update(move |s, _| {
            s.all_comments = own;
            s.refresh_comment_bodies();
            s.inspector_open = inspector_open;
            s.inspector_tab = inspector_tab;
        });
        gui.rt.frame(DT);
    }

    // What is shown of the review, and going on from file to file.
    gui.text_key(&mut rec, "scopes_open", "m");
    gui.frames(&mut rec, "scopes", 10);
    gui.key(&mut rec, "scopes_close", Key::Escape, Mods::default());
    rec.memory("after_comments");
    // Forty times another file. Where `]` ends at the last one it starts over by hand, so runs
    // of different versions load equally many files and their memory can be compared.
    let first = gui.rt.state.entries.first().map(|e| e.stat.path.clone());
    let mut changes = 0;
    repeat(80, || {
        let file = gui.rt.state.selected_path.clone();
        gui.text_key(&mut rec, "next_file", "]");
        if gui.rt.state.selected_path != file {
            changes += 1;
        } else if let Some(first) = first.clone() {
            gui.rt.update(move |s, _| s.select_file(&first));
            gui.rt.frame(DT);
        }
        changes < 40
    });
    rec.memory("after_next_file");

    // The command palette: open, type, pick.
    let command = Mods {
        cmd: true,
        ..Mods::default()
    };
    gui.key(&mut rec, "palette_open", Key::Command('k'), command);
    for ch in "src/mod".chars() {
        gui.act(&mut rec, "palette_type", move |s, _| {
            s.palette_query.text.push(ch);
            s.palette_index = 0;
        });
    }
    gui.act(&mut rec, "palette_confirm", |s, _| {
        s.execute_selected_palette_entry();
        s.palette_open = false;
    });

    rec.memory("end");
    Ok((rec.finish(), gui))
}

/// A long review session: step through the visible files forward and back, looking at each
/// one, and read memory at intervals. Growth between the passes points at a leak or a cache
/// that is never trimmed.
fn session(args: &ScenarioArgs) -> Outcome {
    const FILES_PER_PASS: usize = 300;
    const MEMORY_EVERY: usize = 100;

    let mut rec = Recorder::new("gui", SCENARIO_SESSION, &args.label);
    let mut gui = open_gui(args, &mut rec)?;
    rec.memory("after_open");

    gui.act(&mut rec, "show_flat_list", |s, _| {
        s.nav_mode = NavViewMode::FlatPath;
    });
    let steps = FILES_PER_PASS.min(gui.rt.state.ordered_visible_paths().len().saturating_sub(1));
    rec.counter("files_per_pass", steps);

    let mut opened = 0usize;
    for pass in 1..=3 {
        let delta: isize = if pass % 2 == 1 { 1 } else { -1 };
        let started = Instant::now();
        for step in 1..=steps {
            if started.elapsed() > LOOP_BUDGET * 3 {
                rec.note(format!(
                    "pass {pass} stopped after {} s at file {step} of {steps}",
                    (LOOP_BUDGET * 3).as_secs()
                ));
                break;
            }
            gui.act(&mut rec, "file_switch", move |s, _| {
                s.select_adjacent_file(delta)
            });
            opened += 1;
            // Look at each file a little, as a reviewer would.
            for _ in 0..3 {
                gui.wheel(&mut rec, "scroll_wheel", WHEEL_NOTCH * 4.0);
            }
            if step % MEMORY_EVERY == 0 {
                rec.memory(&format!("pass_{pass}_after_{step}_files"));
            }
        }
        rec.memory(&format!("pass_{pass}_end"));
    }
    rec.counter("files_opened", opened);
    Ok((rec.finish(), gui))
}

/// Five repositories opened one after another, each with its largest diff scrolled and its
/// source looked at, and then visited in turn, with memory after each step. With `keep` they
/// all stay in the strip; without it each is closed before the next one opens, so the two runs
/// open and read the same and differ in what the strip holds.
fn open_items(args: &ScenarioArgs, scenario: &str, keep: bool) -> Outcome {
    const ITEMS: usize = 5;
    const ROUNDS: usize = 3;

    // The other four are copies: repositories of their own with the same changes.
    let copies = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut repos = vec![args.repo.clone()];
    for n in 2..=ITEMS {
        let to = copies.path().join(format!("copy-{n}"));
        let copied = std::process::Command::new("cp")
            .arg("-R")
            .args([&args.repo, &to])
            .status();
        if !copied.is_ok_and(|status| status.success()) {
            return Err(format!("could not copy {}", args.repo.display()));
        }
        repos.push(to);
    }

    let mut rec = Recorder::new("gui", scenario, &args.label);
    let mut gui = open_gui(args, &mut rec)?;
    gui.read_item(&mut rec);
    rec.memory("opened_1");
    for (at, repo) in repos.iter().enumerate().skip(1) {
        gui.show_repository(&mut rec, repo, keep)?;
        gui.read_item(&mut rec);
        rec.memory(&format!("opened_{}", at + 1));
    }
    for round in 1..=ROUNDS {
        for repo in &repos {
            gui.show_repository(&mut rec, repo, keep)?;
            gui.read_item(&mut rec);
        }
        rec.memory(&format!("round_{round}"));
    }
    rec.counter("items", gui.rt.state.open_items.items().len());
    Ok((rec.finish(), gui))
}

impl Gui {
    /// Looks at what is on screen as a reviewer would: its largest diff to the end, and the
    /// same file in Code.
    fn read_item(&mut self, rec: &mut Recorder) {
        if let Some(path) = self.largest_diff_path() {
            self.act(rec, "open_largest_diff", |s, _| s.select_file(&path));
        }
        for _ in 0..20 {
            self.wheel(rec, "scroll_page", WHEEL_PAGE);
        }
        self.text_key(rec, "cross_to_code", "\\");
        self.text_key(rec, "cross_to_changes", "\\");
    }

    /// Shows the review of `repo` through the strip, opening it when it is not there, and
    /// waits until its first file is on screen. Without `keep` the item it leaves is closed.
    fn show_repository(
        &mut self,
        rec: &mut Recorder,
        repo: &std::path::Path,
        keep: bool,
    ) -> Result<(), String> {
        let left = self.rt.state.open_items.active();
        let started = Instant::now();
        let repo = repo.to_path_buf();
        self.rt.update(|s, _| s.open_repository(repo.clone()));
        self.rt.frame(DT);
        rec.sample("ui:switch_item", started.elapsed());
        while self.rt.state.is_opening_repository() {
            if started.elapsed() > WORKER_TIMEOUT {
                return Err(format!("{} did not open", repo.display()));
            }
            std::thread::sleep(Duration::from_micros(100));
            self.rt.frame(DT);
        }
        self.settle(rec);
        rec.sample("settled:switch_item", started.elapsed());
        if let Some(error) = &self.rt.state.startup_error {
            return Err(format!("could not open {}: {error}", repo.display()));
        }
        if !keep
            && let Some(left) = left
            && self.rt.state.open_items.active() != Some(left)
        {
            self.rt.update(|s, _| s.close_item(left));
        }
        self.rt.frame(DT);
        Ok(())
    }
}
