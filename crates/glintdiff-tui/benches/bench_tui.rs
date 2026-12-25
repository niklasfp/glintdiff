//! End-to-end TUI benchmark process: runs one scenario against one repository without a
//! terminal and prints the measurements for `glintdiff-bench run` to collect.
//!
//! It drives the real model (`update`), the real background worker and the real renderer, with
//! a `ratatui` `TestBackend` standing in for the terminal. It is not a test and never runs
//! under `cargo test`; see `docs/benchmarks/README.md`.
//!
//! ```bash
//! cargo bench -p glintdiff-tui --bench bench_tui -- \
//!   --repo <PATH> --scenario startup|interactions|session [--base <REF>] [--mode <MODE>]
//! ```
#![forbid(unsafe_code)]

use std::process::ExitCode;
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use glintdiff_bench::report::{Recorder, ScenarioReport, emit};
use glintdiff_bench::scenario::{
    BARE_CARGO_BENCH_HINT, SCENARIO_INTERACTIONS, SCENARIO_SESSION, SCENARIO_STARTUP, ScenarioArgs,
    started_by_bare_cargo_bench,
};
use glintdiff_core::ReviewWorkspace;
use glintdiff_core::assistant::{AssistantChat, AssistantRunner};
use glintdiff_core::config::AppConfig;
use glintdiff_core::config_paths::ConfigPaths;
use glintdiff_core::search::{SearchEvent, SearchMatch};
use glintdiff_core::theme::ThemeRegistry;
use glintdiff_core::watch::DirtyWatcher;
use glintdiff_tui::graphics::GraphicsProtocol;
use glintdiff_tui::links::detect_hyperlinks;
use glintdiff_tui::state::{MainViewMode, NavScope};
use glintdiff_tui::symbols_view::SymbolFilterMsg;
use glintdiff_tui::theme::detect_terminal_dark;
use glintdiff_tui::worker::{ImagePrepared, WorkerHandle, WorkerReq, WorkerResp};
use glintdiff_tui::{
    AppModel, ColorSupport, DiffLayoutPref, DiffVisualRow, Effect, FocusPane, Msg, NavRow,
    NavViewMode, Overlay, WorkspaceView, render, update,
};

/// Terminal size every scenario renders at: wide enough for the side-by-side layout.
const COLS: u16 = 160;
const ROWS: u16 = 45;

/// Upper bound on the time one open-ended loop (scrolling a whole diff, walking a file list)
/// may take, so a pathological input cannot stall the whole run.
const LOOP_BUDGET: Duration = Duration::from_secs(20);

/// How long to wait for the background worker before giving up on a response.
const WORKER_TIMEOUT: Duration = Duration::from_secs(300);

/// The clock a blame's ages are read against, fixed so a run on another day measures the same.
const BLAME_NOW: i64 = 1_796_600_000;

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if started_by_bare_cargo_bench(&raw) {
        eprintln!("bench_tui {BARE_CARGO_BENCH_HINT}");
        return ExitCode::SUCCESS;
    }
    let args = match ScenarioArgs::parse(raw) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("bench_tui: {message}");
            return ExitCode::FAILURE;
        }
    };
    let result = match args.scenario.as_str() {
        SCENARIO_STARTUP => startup(&args),
        SCENARIO_INTERACTIONS => interactions(&args),
        SCENARIO_SESSION => session(&args),
        other => Err(format!(
            "bench_tui has no '{other}' scenario (expected startup, interactions or session)"
        )),
    };
    match result {
        Ok((report, app)) => {
            emit(&report);
            // Exit while the application is still alive. Dropping it would join the worker
            // thread and stop the watcher, and that teardown would be charged to the
            // wall-clock time the runner measures.
            let _alive = app;
            std::process::exit(0);
        }
        Err(message) => {
            eprintln!("bench_tui: {message}");
            ExitCode::FAILURE
        }
    }
}

/// The running application minus the terminal: model, worker, and an off-screen frame buffer.
struct App {
    model: AppModel,
    /// Held for the whole scenario like the runtime holds them: the workspace owns a database
    /// connection, the watcher its event stream.
    _workspace: ReviewWorkspace,
    _watcher: Option<DirtyWatcher>,
    worker: WorkerHandle,
    terminal: Terminal<TestBackend>,
    /// Worker requests sent that have not been answered yet.
    pending: usize,
    /// The one blame thread, as the runtime holds it: the newest request wins.
    blame_run: Option<glintdiff_core::blame::BlameRun>,
}

/// Opens the repository and renders the first frame the way `run_tui` does, recording each
/// step as a phase. The configuration file is read (and timed) like at a real start, but the
/// built-in defaults are what the scenario then runs with, so results do not depend on the
/// settings of whoever runs the benchmark.
fn open_app(args: &ScenarioArgs, rec: &mut Recorder) -> Result<App, String> {
    rec.set_viewport(format!("{COLS}x{ROWS}"));
    let user_config = rec.phase("config_load", || {
        AppConfig::load_default().unwrap_or_default()
    });
    // What `run_tui` asks the environment around opening the repository: terminal background
    // (on macOS a `defaults` process when the terminal does not say), colour depth, the user's
    // themes, and the terminal's image and hyperlink support. Timed and then discarded in
    // favour of fixed values (no images, no hyperlinks: the off-screen buffer shows neither).
    rec.phase("theme_detect", || {
        let dark = detect_terminal_dark();
        let colors = ColorSupport::detect();
        let themes = ThemeRegistry::load_default(&user_config);
        let graphics = GraphicsProtocol::detect();
        let hyperlinks = detect_hyperlinks();
        (dark, colors, themes.warnings.len(), graphics, hyperlinks)
    });
    let workspace = rec
        .phase("workspace_open", || {
            ReviewWorkspace::open(&args.repo, args.base.as_deref(), args.target.clone())
        })
        .map_err(|e| e.to_string())?;
    // The worker starts first and lists the changes while the model is built without them.
    let worker = rec.phase("worker_spawn", || {
        let worker = WorkerHandle::spawn(
            workspace.context.workdir.clone(),
            args.base.clone(),
            args.target.clone(),
            AppConfig::default().issue_links,
        );
        worker.send(WorkerReq::RefreshEntries {
            seq: 1,
            target: args.target.clone(),
        });
        worker
    });
    let mut model = rec
        .phase("model_init", || {
            AppModel::starting(
                &workspace,
                AppConfig::default(),
                args.base.clone(),
                None,
                true,
                ColorSupport::TrueColor,
                &ConfigPaths::default(),
            )
        })
        .map_err(|e| e.to_string())?;
    model.reload_seq = 1;
    // No image protocol: the off-screen buffer cannot show pictures, so previews stay text.
    rec.phase("preview_init", || {
        model.preview.graphics = None;
        model.rebuild_diff_rows();
        glintdiff_tui::preview::on_file_loaded(&mut model, false);
    });
    rec.phase("assistant_load", || {
        let runner = AssistantRunner::load(&workspace, &model.config.assistant);
        let proposals = std::mem::take(&mut model.assistant.proposals);
        model.assistant = AssistantChat::from_history(runner.history());
        model.assistant.proposals = proposals;
    });
    let watcher = rec.phase("watcher_start", || {
        DirtyWatcher::start(
            workspace.git.workdir(),
            workspace.git.git_dir(),
            Duration::from_millis(300),
        )
        .ok()
    });

    // The off-screen backend has no way to fail, so there is no error to convert.
    let mut terminal = Terminal::new(TestBackend::new(COLS, ROWS)).expect("an off-screen terminal");
    rec.phase("first_frame", || {
        terminal
            .draw(|f| render(&mut model, f))
            .expect("drawing into an off-screen buffer");
    });

    // The first frame is out: that is where startup ends. What follows arrives after it.
    rec.stop_clock();
    let mut app = App {
        model,
        _workspace: workspace,
        _watcher: watcher,
        worker,
        terminal,
        // The change list asked for when the worker was started.
        pending: 1,
        blame_run: None,
    };
    let frame_out = Instant::now();
    app.settle_one(rec)?;
    let listed = frame_out.elapsed();
    rec.add_phase("changes_listed", listed);
    app.settle(rec)?;
    rec.add_phase("file_and_stats", frame_out.elapsed().saturating_sub(listed));

    rec.counter("changed_files", app.model.entries.len());
    rec.counter("nav_rows", app.model.nav_rows.len());
    rec.counter("first_file_diff_rows", app.model.diff_rows.len());
    Ok(app)
}

fn worker_msg(resp: WorkerResp) -> Msg {
    match resp {
        WorkerResp::Reloaded {
            seq,
            context,
            session,
            entries,
            summary,
            all_comments,
            external,
        } => Msg::WorkerReloaded {
            seq,
            context,
            session_id: session.id,
            entries,
            summary,
            all_comments,
            external,
        },
        WorkerResp::FileLoaded {
            seq,
            focused,
            old_syntax,
            new_syntax,
            behind,
        } => Msg::WorkerFileLoaded {
            seq,
            focused,
            old_syntax,
            new_syntax,
            behind,
        },
        WorkerResp::StatsCompleted { seq, stats, error } => {
            Msg::WorkerStatsCompleted { seq, stats, error }
        }
        WorkerResp::RepoFilesLoaded {
            seq,
            files,
            truncated,
        } => Msg::WorkerRepoFilesLoaded {
            seq,
            files,
            truncated,
        },
        WorkerResp::SourceLoaded {
            seq,
            source,
            syntax,
            gutter,
            behind,
        } => Msg::WorkerSourceLoaded {
            seq,
            source,
            syntax,
            gutter,
            behind,
        },
        WorkerResp::ExternalSynced { report } => Msg::WorkerExternalSynced { report },
        WorkerResp::ReviewPublished { message } => Msg::WorkerReviewPublished { message },
        WorkerResp::PublishRefused { why } => Msg::WorkerPublishRefused { why },
        WorkerResp::ThreadActed {
            thread_id,
            action,
            outcome,
        } => Msg::WorkerThreadActed {
            thread_id,
            action,
            outcome,
        },
        WorkerResp::DefinitionResolved {
            seq,
            query_name,
            matches,
            peek_only,
            initial_snippet,
        } => Msg::WorkerDefinitionResolved {
            seq,
            query_name,
            matches,
            peek_only,
            initial_snippet,
        },
        WorkerResp::PeekSnippetLoaded { seq, snippet } => {
            Msg::WorkerPeekSnippetLoaded { seq, snippet }
        }
        WorkerResp::LineFound { .. } => {
            unreachable!("the terminal app asks for no line of another version")
        }
        WorkerResp::JobDone(ImagePrepared { key, result }) => {
            Msg::WorkerImagePrepared { key, result }
        }
        WorkerResp::CommitLogLoaded {
            seq,
            append,
            query,
            page,
        } => Msg::History(glintdiff_tui::history_view::HistoryMsg::LogLoaded {
            seq,
            append,
            query,
            result: Ok(page),
        }),
        WorkerResp::CommitDetailLoaded { seq, detail } => {
            Msg::History(glintdiff_tui::history_view::HistoryMsg::DetailLoaded {
                seq,
                result: Ok(detail),
            })
        }
        WorkerResp::FileHistoryLoaded {
            seq, append, page, ..
        } => Msg::History(glintdiff_tui::history_view::HistoryMsg::FileLoaded {
            seq,
            append,
            result: Ok(page),
        }),
        WorkerResp::FileDossierLoaded { seq, path, dossier } => {
            Msg::History(glintdiff_tui::history_view::HistoryMsg::DossierLoaded {
                seq,
                path,
                result: Ok(dossier),
            })
        }
        WorkerResp::LinksLoaded { external } => Msg::WorkerLinksLoaded { external },
        WorkerResp::ExportSaved { .. } | WorkerResp::OverviewLoaded { .. } => {
            unreachable!("the terminal app does not ask for it")
        }
        WorkerResp::WorktreesLoaded {
            seq,
            worktrees,
            error,
        } => Msg::WorkerWorktrees {
            seq,
            worktrees,
            error,
        },
        WorkerResp::ShownCompared {
            seq,
            path,
            changed,
            agent,
        } => Msg::WorkerShownCompared {
            seq,
            path,
            changed,
            agent,
        },
        WorkerResp::Error { seq, task, message } => Msg::WorkerError { seq, task, message },
        WorkerResp::RefsLoaded { .. } | WorkerResp::AheadBehindLoaded { .. } => Msg::RequestReload,
    }
}

/// Short name of a worker response, used to label the time the UI thread spends applying it.
fn response_kind(resp: &WorkerResp) -> &'static str {
    match resp {
        WorkerResp::Reloaded { .. } => "reload",
        WorkerResp::FileLoaded { .. } => "file_loaded",
        WorkerResp::StatsCompleted { .. } => "stats_completed",
        WorkerResp::RepoFilesLoaded { .. } => "repo_files_loaded",
        WorkerResp::SourceLoaded { .. } => "source_loaded",
        WorkerResp::ShownCompared { .. } => "shown_compared",
        WorkerResp::DefinitionResolved { .. } => "definition_resolved",
        WorkerResp::PeekSnippetLoaded { .. } => "peek_loaded",
        WorkerResp::CommitLogLoaded { .. } => "commit_log",
        WorkerResp::CommitDetailLoaded { .. } => "commit_detail",
        WorkerResp::FileHistoryLoaded { .. } => "file_history",
        WorkerResp::FileDossierLoaded { .. } => "file_dossier",
        WorkerResp::RefsLoaded { .. } => "refs_loaded",
        WorkerResp::AheadBehindLoaded { .. } => "ahead_behind",
        WorkerResp::JobDone(_) => "image_prepared",
        WorkerResp::ExternalSynced { .. }
        | WorkerResp::ReviewPublished { .. }
        | WorkerResp::PublishRefused { .. }
        | WorkerResp::ExportSaved { .. }
        | WorkerResp::OverviewLoaded { .. }
        | WorkerResp::ThreadActed { .. }
        | WorkerResp::LinksLoaded { .. }
        | WorkerResp::WorktreesLoaded { .. }
        | WorkerResp::LineFound { .. }
        | WorkerResp::Error { .. } => "other",
    }
}

impl App {
    fn draw(&mut self) {
        let model = &mut self.model;
        let _ = self.terminal.draw(|f| render(model, f));
    }

    /// Hands the reducer's effects to the worker, like the runtime does. Effects that write
    /// review state, start an editor, or reach the network are never produced by the inputs
    /// these scenarios send, and are ignored if they ever are.
    fn dispatch(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            let request = match effect {
                Effect::RequestReload => Some(WorkerReq::Reload {
                    seq: self.model.reload_seq,
                    cli_base: self.model.cli_base.clone(),
                    target: self.model.target.clone(),
                }),
                Effect::RequestRepoFiles { seq, target } => {
                    Some(WorkerReq::ListRepoFiles { seq, target })
                }
                Effect::RequestStats { seq, stats } => {
                    Some(WorkerReq::CompleteStats { seq, stats })
                }
                Effect::RequestLoadSource {
                    path,
                    allow_large,
                    rev,
                } => Some(WorkerReq::LoadSource {
                    seq: self.model.file_seq,
                    shown: self.model.version_to_keep(&path),
                    rev,
                    changed: self.model.changed_row(&path).map(Box::new),
                    gutter: self.model.view() == WorkspaceView::Repo,
                    path,
                    target: self.model.target.clone(),
                    allow_large,
                    diff_opts: self.model.diff_opts.clone(),
                }),
                // A blame runs on a thread of its own, as in the runtime: the UI thread never
                // waits for it, and `settle_blame` takes the answer.
                Effect::RequestBlame {
                    seq,
                    request,
                    context,
                    target,
                } => {
                    let job = glintdiff_core::blame::BlameJob {
                        seq,
                        git: self._workspace.git.clone(),
                        context: *context,
                        target,
                        request,
                        now: BLAME_NOW,
                    };
                    self.blame_run
                        .get_or_insert_with(|| glintdiff_core::blame::BlameRun::start(None))
                        .request(job);
                    None
                }
                Effect::RequestLoadFile { stat, allow_large } => Some(WorkerReq::LoadFile {
                    seq: self.model.file_seq,
                    shown: self.model.version_to_keep(&stat.path),
                    stat: Box::new(stat),
                    target: self.model.target.clone(),
                    diff_opts: self.model.diff_opts.clone(),
                    allow_large,
                }),
                Effect::ResolveDefinition {
                    seq,
                    line,
                    col,
                    side,
                    peek_only,
                } => self
                    .model
                    .nav_target()
                    .map(|document| WorkerReq::ResolveDefinition {
                        seq,
                        document,
                        changed_stats: self.model.entries.iter().map(|e| e.stat.clone()).collect(),
                        target: self.model.target.clone(),
                        line,
                        col,
                        side,
                        peek_only,
                    }),
                Effect::LoadPeekSnippet { seq, target } => {
                    self.model
                        .nav_target()
                        .map(|document| WorkerReq::LoadPeekSnippet {
                            seq,
                            document,
                            target_mode: self.model.target.clone(),
                            definition: target,
                        })
                }
                _ => None,
            };
            if let Some(request) = request {
                self.worker.send(request);
                self.pending += 1;
            }
        }
    }

    /// Waits until every outstanding worker request is answered, applying each answer and
    /// drawing a frame, and records how long the UI thread was busy with each one.
    fn settle(&mut self, rec: &mut Recorder) -> Result<(), String> {
        while self.pending > 0 {
            self.settle_one(rec)?;
        }
        Ok(())
    }

    /// Waits for one answer, applies it and draws a frame. An answer may ask for more.
    fn settle_one(&mut self, rec: &mut Recorder) -> Result<(), String> {
        let started = Instant::now();
        while self.pending > 0 {
            match self.worker.try_recv() {
                Some(resp) => {
                    self.pending -= 1;
                    let kind = response_kind(&resp);
                    let apply = Instant::now();
                    let effects = update(&mut self.model, worker_msg(resp));
                    self.dispatch(effects);
                    self.draw();
                    rec.sample(&format!("ui:apply_{kind}"), apply.elapsed());
                    break;
                }
                None => {
                    if started.elapsed() > WORKER_TIMEOUT {
                        return Err(format!(
                            "the worker did not answer within {} s",
                            WORKER_TIMEOUT.as_secs()
                        ));
                    }
                    std::thread::sleep(Duration::from_micros(50));
                }
            }
        }
        Ok(())
    }

    /// Waits for the blames on their way, applying each answer and drawing the frame.
    fn settle_blame(&mut self, rec: &mut Recorder) -> Result<(), String> {
        let started = Instant::now();
        while self.model.blame.loading {
            let mut answered = false;
            if let Some(answer) = self.blame_run.as_ref().and_then(|run| run.poll()) {
                let apply = Instant::now();
                let effects = update(
                    &mut self.model,
                    Msg::Blame(glintdiff_tui::blame_view::BlameMsg::Loaded {
                        seq: answer.seq,
                        result: answer.result.map_err(|error| error.to_string()),
                    }),
                );
                self.dispatch(effects);
                self.draw();
                rec.sample("ui:apply_blame", apply.elapsed());
                answered = true;
            }
            if !answered && started.elapsed() > WORKER_TIMEOUT {
                return Err(format!(
                    "a blame did not answer within {} s",
                    WORKER_TIMEOUT.as_secs()
                ));
            }
            if !answered {
                std::thread::sleep(Duration::from_micros(50));
            }
        }
        Ok(())
    }

    /// Sends one input and draws the next frame. Records `ui:<name>` (how long the UI thread
    /// was busy before the frame was out) and, when the input started background work,
    /// `settled:<name>` (until the result of that work was on screen).
    fn input(&mut self, rec: &mut Recorder, name: &str, msg: Msg) -> Result<(), String> {
        let start = Instant::now();
        let effects = update(&mut self.model, msg);
        self.dispatch(effects);
        self.draw();
        rec.sample(&format!("ui:{name}"), start.elapsed());
        if self.pending > 0 {
            self.settle(rec)?;
            rec.sample(&format!("settled:{name}"), start.elapsed());
        }
        if self.model.blame.loading {
            self.settle_blame(rec)?;
            rec.sample(&format!("settled:blame_{name}"), start.elapsed());
        }
        Ok(())
    }

    /// Sends the same input up to `max` times, stopping early once [`LOOP_BUDGET`] is used up
    /// (an input that recomputes a huge diff can take many seconds each time).
    fn repeat(
        &mut self,
        rec: &mut Recorder,
        name: &str,
        msg: Msg,
        max: usize,
    ) -> Result<(), String> {
        let started = Instant::now();
        for _ in 0..max {
            self.input(rec, name, msg.clone())?;
            if started.elapsed() > LOOP_BUDGET {
                break;
            }
        }
        Ok(())
    }

    /// Like [`Self::repeat`] for an input that moves the diff cursor: stops once the cursor no
    /// longer moves, so inputs that do nothing are not counted as samples of the operation.
    fn walk(&mut self, rec: &mut Recorder, name: &str, msg: Msg, max: usize) -> Result<(), String> {
        let started = Instant::now();
        for _ in 0..max {
            let before = self.model.diff_cursor;
            self.input(rec, name, msg.clone())?;
            if self.model.diff_cursor == before || started.elapsed() > LOOP_BUDGET {
                break;
            }
        }
        Ok(())
    }

    /// Redraws the unchanged view `count` times.
    fn frames(&mut self, rec: &mut Recorder, name: &str, count: usize) {
        for _ in 0..count {
            let start = Instant::now();
            self.draw();
            rec.sample(&format!("frame:{name}"), start.elapsed());
        }
    }

    fn set_layout(&mut self, layout: DiffLayoutPref) {
        self.model.diff_layout = layout;
        self.model.rebuild_diff_rows();
    }

    /// Puts the navigator cursor on `path` in the flat path list (set-up, not measured).
    fn select_in_flat_list(&mut self, path: &str) -> bool {
        self.model.nav_scope = NavScope::Changed;
        self.model.nav_mode = NavViewMode::FlatPath;
        self.model.rebuild_nav_rows();
        let entries = &self.model.entries;
        let row = self.model.nav_rows.iter().position(|r| {
            matches!(r, NavRow::File { entry_idx, .. } if entries[*entry_idx].stat.path == path)
        });
        match row {
            Some(row) => {
                self.model.nav_cursor = row;
                self.model.focus = FocusPane::Files;
                true
            }
            None => false,
        }
    }

    /// The changed text file with the most changed lines: the large diff of this repository.
    fn largest_diff_path(&self) -> Option<String> {
        self.model
            .entries
            .iter()
            .filter(|e| !e.stat.is_binary)
            .max_by_key(|e| e.stat.additions + e.stat.deletions)
            .map(|e| e.stat.path.clone())
    }
}

/// A row of the search lists the benchmarks draw, as a search of the fixture would find it.
fn sample_search_match(index: usize) -> SearchMatch {
    SearchMatch {
        path: format!("src/mod{}/file{index}.rs", index % 20),
        line: (index % 400) as u32 + 1,
        column: 4,
        length: 9,
        line_text: "let workspace = workspace();".to_string(),
        is_definition: index.is_multiple_of(7),
    }
}

/// What a scenario hands back: its measurements, and the application to keep alive until exit.
type Outcome = Result<(ScenarioReport, App), String>;

fn startup(args: &ScenarioArgs) -> Outcome {
    let mut rec = Recorder::new("tui", SCENARIO_STARTUP, &args.label);
    let app = open_app(args, &mut rec)?;
    rec.note(
        "same calls as run_tui in the same order, with an off-screen buffer for the terminal; \
         the detected theme settings and the user's configuration are read but not applied",
    );
    Ok((rec.finish(), app))
}

fn interactions(args: &ScenarioArgs) -> Outcome {
    let mut rec = Recorder::new("tui", SCENARIO_INTERACTIONS, &args.label);
    let mut app = open_app(args, &mut rec)?;
    app.settle(&mut rec)?;
    rec.memory("after_open");

    // Review ↔ Repo: the source view of the repository tree and back.
    app.input(&mut rec, "switch_to_repo_view", Msg::ToggleWorkspaceView)?;
    app.settle(&mut rec)?;
    rec.memory("repo_view_first_file");

    // The blame gutter of the source in Repo View: the toggle and its first window, a jump to
    // the end (which asks for the rest when the file is longer than that window), and off
    // again.
    if app.model.view() == WorkspaceView::Repo && app.model.main_view_mode == MainViewMode::Source {
        let toggle = || Msg::Blame(glintdiff_tui::blame_view::BlameMsg::Toggle);
        app.input(&mut rec, "blame_toggle", toggle())?;
        rec.counter(
            "blame_lines",
            app.model
                .blame
                .file
                .as_ref()
                .map(|file| file.lines.len())
                .unwrap_or(0),
        );
        app.frames(&mut rec, "blame_view", 20);
        app.input(&mut rec, "blame_jump_bottom", Msg::JumpBottom)?;
        rec.counter(
            "blame_lines_after_jump",
            app.model
                .blame
                .file
                .as_ref()
                .map(|file| file.lines.len())
                .unwrap_or(0),
        );
        app.frames(&mut rec, "blame_scrolled", 10);
        app.input(&mut rec, "blame_toggle_off", toggle())?;
    }

    // Repo View's commits: the list, its filters, the next page and a commit's inspector.
    app.input(
        &mut rec,
        "open_commits",
        Msg::History(glintdiff_tui::history_view::HistoryMsg::ToggleSubView),
    )?;
    app.settle(&mut rec)?;
    app.input(
        &mut rec,
        "commit_cycle_scope",
        Msg::History(glintdiff_tui::history_view::HistoryMsg::CycleScope),
    )?;
    app.settle(&mut rec)?;
    app.input(
        &mut rec,
        "commit_toggle_merges",
        Msg::History(glintdiff_tui::history_view::HistoryMsg::ToggleMerges),
    )?;
    app.settle(&mut rec)?;
    if app.model.history.log.can_load_more() {
        app.model.history.cursor = app.model.history.len().saturating_sub(1);
        app.input(
            &mut rec,
            "commit_load_more",
            Msg::History(glintdiff_tui::history_view::HistoryMsg::Activate),
        )?;
        app.settle(&mut rec)?;
    }
    if !app.model.history.is_empty() {
        app.model.history.cursor = 0;
        app.input(
            &mut rec,
            "open_commit",
            Msg::History(glintdiff_tui::history_view::HistoryMsg::Activate),
        )?;
        app.settle(&mut rec)?;
    }
    // Repository search, textual references, in-file find and the tree filters. The lists are
    // answered with a fixed result set, so the step measures the dialogs and their rows;
    // `glintdiff-bench --bench search` measures the scanner itself.
    app.input(&mut rec, "open_repo_search", Msg::OpenRepoSearch)?;
    for ch in "workspace".chars() {
        app.input(&mut rec, "type_repo_search", Msg::OverlayChar(ch))?;
    }
    if let Some(seq) = app.model.search.as_ref().map(|search| search.seq) {
        let matches: Vec<SearchMatch> = (0..200).map(sample_search_match).collect();
        app.input(
            &mut rec,
            "repository_search_results",
            Msg::SearchEvent {
                seq,
                event: SearchEvent::Batch {
                    matches,
                    scanned: 5_000,
                    total: 5_000,
                },
            },
        )?;
        app.input(
            &mut rec,
            "repository_search_finished",
            Msg::SearchEvent {
                seq,
                event: SearchEvent::Finished {
                    scanned: 5_000,
                    total: 5_000,
                    capped: false,
                    files_cut: false,
                    listing_capped: false,
                    limited: false,
                    elapsed_ms: 20,
                },
            },
        )?;
        app.frames(&mut rec, "repository_search_results_drawn", 50);
    }
    app.input(&mut rec, "close_repo_search", Msg::OverlayCancel)?;

    app.input(&mut rec, "open_references", Msg::OpenReferences)?;
    if let Some(seq) = app.model.search.as_ref().map(|search| search.seq) {
        let matches: Vec<SearchMatch> = (0..100).map(sample_search_match).collect();
        app.input(
            &mut rec,
            "references_results",
            Msg::SearchEvent {
                seq,
                event: SearchEvent::Batch {
                    matches,
                    scanned: 5_000,
                    total: 5_000,
                },
            },
        )?;
        app.input(
            &mut rec,
            "references_finished",
            Msg::SearchEvent {
                seq,
                event: SearchEvent::Finished {
                    scanned: 5_000,
                    total: 5_000,
                    capped: true,
                    files_cut: false,
                    listing_capped: false,
                    limited: false,
                    elapsed_ms: 12,
                },
            },
        )?;
        app.frames(&mut rec, "references_drawn", 50);
        app.input(&mut rec, "close_references", Msg::OverlayCancel)?;
    }

    app.input(&mut rec, "open_find_in_file", Msg::OpenFindInFile)?;
    if app.model.find.is_some() {
        for ch in "workspace".chars() {
            app.input(&mut rec, "type_find_in_file", Msg::OverlayChar(ch))?;
        }
        app.frames(&mut rec, "find_in_file_drawn", 50);
        app.input(&mut rec, "close_find_in_file", Msg::OverlayCancel)?;
    }

    app.input(&mut rec, "open_tree_filters", Msg::OpenTreeFilters)?;
    if app.model.overlay == Overlay::TreeFilters {
        for ch in "src".chars() {
            app.input(&mut rec, "type_tree_filter", Msg::OverlayChar(ch))?;
        }
        app.input(&mut rec, "cycle_language_filter", Msg::MoveRight)?;
        app.frames(&mut rec, "tree_filtered_drawn", 50);
        app.input(&mut rec, "close_tree_filters", Msg::OverlayCancel)?;
    }

    // Repo View's branches: the list, its filter, the movement keys and Browse-at-Ref.
    app.input(
        &mut rec,
        "open_branches",
        Msg::History(glintdiff_tui::history_view::HistoryMsg::ToggleSubView),
    )?;
    app.settle(&mut rec)?;
    app.input(&mut rec, "branch_move", Msg::MoveDown)?;
    app.input(
        &mut rec,
        "branch_filter",
        Msg::Branch(glintdiff_tui::branches_view::BranchMsg::FocusFilter),
    )?;
    for ch in "main".chars() {
        app.input(
            &mut rec,
            "branch_filter_type",
            Msg::Branch(glintdiff_tui::branches_view::BranchMsg::FilterChar(ch)),
        )?;
    }
    app.input(
        &mut rec,
        "branch_filter_done",
        Msg::Branch(glintdiff_tui::branches_view::BranchMsg::FilterDone),
    )?;
    app.settle(&mut rec)?;
    if !app.model.branches_shown() {
        return Err("the Branches navigator is not shown: gc did not reach it".to_string());
    }
    let rows = app.model.branches.rows.clone();
    let index = rows
        .iter()
        .position(|row| matches!(row, glintdiff_tui::branches_view::BranchRow::Ref(_)))
        .ok_or_else(|| "the Branches navigator has no ref row to browse".to_string())?;
    app.model.branches.cursor = index;
    app.input(
        &mut rec,
        "branch_browse",
        Msg::Branch(glintdiff_tui::branches_view::BranchMsg::Activate),
    )?;
    app.settle(&mut rec)?;
    app.frames(&mut rec, "browse_ref_source", 10);
    app.input(&mut rec, "branch_return", Msg::ReturnToWorkingTree)?;
    app.settle(&mut rec)?;
    app.input(&mut rec, "switch_to_review_view", Msg::ToggleWorkspaceView)?;
    app.settle(&mut rec)?;

    // Frame time of the first file in both layouts.
    app.set_layout(DiffLayoutPref::SideBySide);
    app.frames(&mut rec, "split_first_file", 100);
    app.set_layout(DiffLayoutPref::Unified);
    app.frames(&mut rec, "unified_first_file", 100);
    app.set_layout(DiffLayoutPref::SideBySide);

    // Open the largest diff of the change set.
    if let Some(path) = app.largest_diff_path()
        && app.select_in_flat_list(&path)
    {
        if app.model.focused_path.as_deref() == Some(path.as_str()) {
            rec.note("the largest diff is the file already open: open_largest_diff loads nothing");
        }
        app.input(&mut rec, "open_largest_diff", Msg::SelectOrActivate)?;
        if let Some(focused) = &app.model.focused {
            rec.counter("largest_diff_additions", focused.diff.additions);
            rec.counter("largest_diff_deletions", focused.diff.deletions);
            rec.counter("largest_diff_hunks", focused.diff.hunks.len());
            rec.counter("largest_diff_new_bytes", focused.blobs.new_text.len());
        }
        rec.counter("largest_diff_rows_split", app.model.diff_rows.len());
        rec.note(format!("largest diff: {path}"));
    }
    app.model.focus = FocusPane::Diff;
    rec.memory("after_large_diff");

    app.frames(&mut rec, "split_large_diff", 100);
    app.set_layout(DiffLayoutPref::Unified);
    rec.counter("largest_diff_rows_unified", app.model.diff_rows.len());
    app.frames(&mut rec, "unified_large_diff", 100);
    app.set_layout(DiffLayoutPref::SideBySide);

    // Scrolling: by line, by half page, and through the whole diff.
    app.repeat(&mut rec, "scroll_line", Msg::MoveDown, 300)?;
    let half_page = usize::from(ROWS / 2);
    app.repeat(
        &mut rec,
        "scroll_half_page",
        Msg::HalfPageDown(half_page),
        100,
    )?;
    app.input(&mut rec, "jump_top", Msg::JumpTop)?;
    let scroll_started = Instant::now();
    let mut pages = 0usize;
    loop {
        let before = app.model.diff_cursor;
        app.input(
            &mut rec,
            "scroll_page_through_diff",
            Msg::HalfPageDown(half_page * 2),
        )?;
        pages += 1;
        if app.model.diff_cursor == before {
            break;
        }
        if scroll_started.elapsed() > LOOP_BUDGET {
            rec.note(format!(
                "scrolling through the largest diff stopped after {} s at row {} of {}",
                LOOP_BUDGET.as_secs(),
                app.model.diff_cursor,
                app.model.diff_rows.len()
            ));
            break;
        }
    }
    rec.counter("pages_scrolled_through_diff", pages);
    rec.memory("after_scroll_end_to_end");
    for _ in 0..20 {
        app.input(&mut rec, "jump_top", Msg::JumpTop)?;
        app.input(&mut rec, "jump_bottom", Msg::JumpBottom)?;
    }

    // Hunk navigation.
    app.input(&mut rec, "jump_top", Msg::JumpTop)?;
    app.walk(&mut rec, "next_hunk", Msg::NextHunk, 200)?;
    app.walk(&mut rec, "prev_hunk", Msg::PrevHunk, 200)?;

    // Layout, soft wrap, and the options that recompute the diff in the background.
    app.repeat(&mut rec, "cycle_layout_large_diff", Msg::CycleDiffLayout, 6)?;
    app.set_layout(DiffLayoutPref::SideBySide);
    app.input(&mut rec, "toggle_soft_wrap", Msg::ToggleSoftWrap)?;
    app.frames(&mut rec, "split_large_diff_soft_wrap", 50);
    app.input(&mut rec, "toggle_soft_wrap", Msg::ToggleSoftWrap)?;
    // An even number of toggles, so the options end where they started.
    app.repeat(
        &mut rec,
        "toggle_whitespace",
        Msg::ToggleIgnoreWhitespace,
        2,
    )?;
    if app.model.diff_opts.ignore_whitespace {
        app.input(&mut rec, "toggle_whitespace", Msg::ToggleIgnoreWhitespace)?;
    }
    app.input(&mut rec, "next_hunk", Msg::NextHunk)?;
    app.repeat(&mut rec, "expand_context", Msg::ExpandContext20, 5)?;
    app.repeat(
        &mut rec,
        "toggle_full_context",
        Msg::ToggleFullFileContext,
        2,
    )?;
    if app.model.diff_opts.expand_all_context {
        app.input(&mut rec, "toggle_full_context", Msg::ToggleFullFileContext)?;
    }

    // Go to definition from a changed line: first with an empty symbol index, then warm.
    app.input(&mut rec, "jump_top", Msg::JumpTop)?;
    app.input(&mut rec, "next_hunk", Msg::NextHunk)?;
    for lookup in 0..6 {
        let row = app.model.diff_cursor;
        if matches!(
            app.model.diff_rows.get(row),
            Some(DiffVisualRow::HunkHeader { .. })
        ) {
            app.input(&mut rec, "scroll_line", Msg::MoveDown)?;
        }
        let name = if lookup == 0 {
            "peek_definition_first"
        } else {
            "peek_definition"
        };
        app.input(&mut rec, name, Msg::PeekDefinition)?;
        if !matches!(app.model.overlay, Overlay::None) {
            app.input(&mut rec, "close_overlay", Msg::OverlayCancel)?;
        }
    }

    // A file over the load cap: opening it shows the notice, "load anyway" reads and diffs it.
    let over_cap = app
        .model
        .entries
        .iter()
        .find(|e| e.stat.truncated)
        .map(|e| e.stat.path.clone());
    if let Some(path) = over_cap
        && app.select_in_flat_list(&path)
    {
        app.input(&mut rec, "open_file_over_cap", Msg::SelectOrActivate)?;
        app.input(&mut rec, "load_anyway", Msg::ForceLoadLargeFile)?;
        rec.counter("over_cap_diff_rows", app.model.diff_rows.len());
        rec.note(format!("file over the load cap: {path}"));
    }

    // File switching in the triage list.
    app.model.nav_mode = NavViewMode::TriageGroups;
    app.model.rebuild_nav_rows();
    app.model.focus = FocusPane::Files;
    app.model.nav_cursor = 0;
    let switch_started = Instant::now();
    for _ in 0..100 {
        if app.model.nav_cursor + 1 >= app.model.nav_rows.len()
            || switch_started.elapsed() > LOOP_BUDGET
        {
            break;
        }
        app.input(&mut rec, "file_switch", Msg::MoveDown)?;
    }

    // Navigator modes and collapsing folders in the directory tree.
    app.repeat(&mut rec, "cycle_nav_mode", Msg::CycleNavMode, 5)?;
    app.model.nav_mode = NavViewMode::DirectoryTree;
    app.model.rebuild_nav_rows();
    let mut toggled = 0usize;
    let mut row = 0usize;
    while toggled < 20 && row < app.model.nav_rows.len() {
        if matches!(app.model.nav_rows[row], NavRow::DirHeader { .. }) {
            app.model.nav_cursor = row;
            app.input(&mut rec, "tree_collapse", Msg::SelectOrActivate)?;
            app.input(&mut rec, "tree_expand", Msg::SelectOrActivate)?;
            toggled += 1;
        }
        row += 1;
    }

    // The whole repository tree, and viewing unchanged source files from it.
    app.input(&mut rec, "show_all_files", Msg::ToggleNavScope)?;
    rec.counter("repo_files", app.model.repo_files.len());
    rec.counter("repo_tree_rows", app.model.nav_rows.len());
    app.model.nav_cursor = 0;
    let browse_started = Instant::now();
    for _ in 0..200 {
        if app.model.nav_cursor + 1 >= app.model.nav_rows.len()
            || browse_started.elapsed() > LOOP_BUDGET
        {
            break;
        }
        let name = match app.model.nav_rows.get(app.model.nav_cursor + 1) {
            Some(NavRow::RepoFile { .. }) => "tree_move_to_file",
            _ => "tree_move_to_folder",
        };
        app.input(&mut rec, name, Msg::MoveDown)?;
    }
    if app.model.main_view_mode == MainViewMode::Source {
        app.frames(&mut rec, "source_view", 50);

        // The symbol list of that file: open its filter, narrow the outline as typed, jump to
        // the first match. The drawer and the focus are put back for the steps that follow.
        let (inspector_open, inspector_tab, focus) = (
            app.model.inspector_open,
            app.model.inspector_tab,
            app.model.focus,
        );
        rec.counter("symbol_rows", app.model.symbols.rows().len());
        let filter = |msg: SymbolFilterMsg| Msg::SymbolFilter(msg);
        app.input(&mut rec, "symbols_open", filter(SymbolFilterMsg::Focus))?;
        for ch in "new".chars() {
            app.input(
                &mut rec,
                "symbols_filter_type",
                filter(SymbolFilterMsg::Char(ch)),
            )?;
        }
        app.input(&mut rec, "symbols_jump", filter(SymbolFilterMsg::Confirm))?;
        app.input(
            &mut rec,
            "symbols_filter_clear",
            filter(SymbolFilterMsg::Clear),
        )?;
        app.model.inspector_open = inspector_open;
        app.model.inspector_tab = inspector_tab;
        app.model.focus = focus;
    }
    app.input(&mut rec, "show_changed_files", Msg::ToggleNavScope)?;

    // A pull request with a long description: show the PR tab and read through it. The
    // review's own context and the drawer are put back for the steps that follow.
    {
        let (inspector_open, inspector_tab, focus) = (
            app.model.inspector_open,
            app.model.inspector_tab,
            app.model.focus,
        );
        let own = app.model.external.clone();
        let mut context = glintdiff_core::providers::sample_description_context();
        if let Some(pr) = &mut context.pull_request {
            pr.body = pr.body.repeat(40);
            rec.counter("pr_description_bytes", pr.body.len());
        }
        let start = Instant::now();
        app.model.set_external(context);
        app.model.inspector_open = true;
        app.model.inspector_tab = glintdiff_tui::InspectorTab::PrAndIssues;
        app.model.focus = FocusPane::Inspector;
        app.draw();
        rec.sample("ui:pr_description_open", start.elapsed());
        rec.counter("pr_description_rows", app.model.pr_tab.description_rows());
        app.repeat(&mut rec, "pr_description_scroll", Msg::MoveDown, 200)?;
        app.repeat(
            &mut rec,
            "pr_description_page",
            Msg::HalfPageDown(usize::from(ROWS / 2)),
            40,
        )?;
        app.frames(&mut rec, "pr_description", 50);
        app.model.set_external(own);
        app.model.inspector_open = inspector_open;
        app.model.inspector_tab = inspector_tab;
        app.model.focus = focus;
    }

    // The fuzzy file jump (the TUI's palette): open, type, pick.
    app.input(&mut rec, "palette_open", Msg::OpenFuzzyJump)?;
    for ch in "src/mod".chars() {
        app.input(&mut rec, "palette_type", Msg::OverlayChar(ch))?;
    }
    app.input(&mut rec, "palette_confirm", Msg::OverlayConfirm)?;
    if !matches!(app.model.overlay, Overlay::None) {
        app.input(&mut rec, "close_overlay", Msg::OverlayCancel)?;
    }

    app.settle(&mut rec)?;
    rec.memory("end");
    Ok((rec.finish(), app))
}

/// A long review session: walk the flat file list forward and back, opening every file on the
/// way, and read memory at intervals. Growth between the passes points at a leak or a cache
/// that is never trimmed.
fn session(args: &ScenarioArgs) -> Outcome {
    const FILES_PER_PASS: usize = 300;
    const MEMORY_EVERY: usize = 100;

    let mut rec = Recorder::new("tui", SCENARIO_SESSION, &args.label);
    let mut app = open_app(args, &mut rec)?;
    app.settle(&mut rec)?;
    rec.memory("after_open");

    app.model.nav_mode = NavViewMode::FlatPath;
    app.model.rebuild_nav_rows();
    app.model.focus = FocusPane::Files;
    app.model.nav_cursor = 0;
    let steps = FILES_PER_PASS.min(app.model.nav_rows.len().saturating_sub(1));
    rec.counter("files_per_pass", steps);

    let mut opened = 0usize;
    for pass in 1..=3 {
        let started = Instant::now();
        let msg = if pass % 2 == 1 {
            Msg::MoveDown
        } else {
            Msg::MoveUp
        };
        for step in 1..=steps {
            if started.elapsed() > LOOP_BUDGET * 3 {
                rec.note(format!(
                    "pass {pass} stopped after {} s at file {step} of {steps}",
                    (LOOP_BUDGET * 3).as_secs()
                ));
                break;
            }
            app.input(&mut rec, "file_switch", msg.clone())?;
            opened += 1;
            // Look at each file a little, as a reviewer would.
            app.model.focus = FocusPane::Diff;
            for _ in 0..3 {
                app.input(
                    &mut rec,
                    "scroll_half_page",
                    Msg::HalfPageDown(usize::from(ROWS / 2)),
                )?;
            }
            app.model.focus = FocusPane::Files;
            if step % MEMORY_EVERY == 0 {
                rec.memory(&format!("pass_{pass}_after_{step}_files"));
            }
        }
        rec.memory(&format!("pass_{pass}_end"));
    }
    rec.counter("files_opened", opened);
    Ok((rec.finish(), app))
}
