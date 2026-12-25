//! Interactive `crossterm` terminal runtime executing MVU `Effect`s, background worker
//! messages, debounced filesystem watcher notifications, and clean `$EDITOR` handoff.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::cursor::MoveTo;
use crossterm::event::{
    self, DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture, Event,
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use glintdiff_core::ReviewWorkspace;
use glintdiff_core::assistant::ToolSettings;
use glintdiff_core::assistant::code_mode::AssistantMode;
use glintdiff_core::assistant::runner::{AssistantRunners, CodeLaunch};
use glintdiff_core::assistant::{
    AssistantChat, ChatMessage, RunnerUpdate, TurnLaunch, mcp_server_command,
};
use glintdiff_core::config::AppConfig;
use glintdiff_core::config_paths::{self, ConfigPaths};
use glintdiff_core::crash::CrashNotice;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::pull_request::{OpenedPullRequest, PullRequestOpening};
use glintdiff_core::store::{DiffSide, EditOutcome};
use glintdiff_core::theme::ThemeRegistry;
use glintdiff_core::watch::DirtyWatcher;

use crate::activity_view::Spin;
use crate::config_save::{WriteJob, Written};
use crate::graphics::{
    GraphicsProtocol, WindowGeometry, encode_kitty_place, encode_kitty_place_exact,
};
use crate::links::{detect_hyperlinks, osc52_copy, write_hyperlinks};
use crate::preview::{
    DrawnImage, ImageKey, MAX_IMAGE_JOBS, Picture, PictureSide, image_source, lookup_prepared_key,
    rgb_of, sides_have_same_size,
};
use crate::queue_picker::{PickerEffect, PickerMsg, QueuePicker};
use crate::queue_runs::{
    QueueRuns, known_repositories, load_snapshot, record_recent, save_snapshot, save_snoozes,
};
use crate::queue_view::QueuePanel;
use crate::state::{AppModel, Effect, Msg, Overlay, WorkspaceView, update};
use crate::symbols_view::SymbolFilterMsg;
use crate::theme::{ColorSupport, TuiTheme, detect_terminal_dark};
use crate::view::render;
use crate::worker::{ImageJob, ImagePrepared, ImageWorker, WorkerHandle, WorkerReq, WorkerResp};

/// Why the event loop returned.
enum Flow {
    Continue,
    Quit,
    /// Open another review in place of this one: a fetched pull request, or the checked-out
    /// branch again.
    Switch {
        target: DiffTarget,
        notice: Option<String>,
        /// The repository to open it in, when it is not the one open: a pull request of the
        /// Review Queue.
        repository: Option<PathBuf>,
        /// The file and line to open in the review that starts.
        file: Option<(String, u32)>,
    },
}

/// Debounce window after a terminal resize before dispatching per-size image jobs (such as
/// `Difference` mode, Sixel, or iTerm2). Reusable Kitty placements update immediately on every
/// resize frame without waiting for this window.
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(80);

/// Short poll slice used while background Git or image work is in flight so completed answers
/// reach the screen promptly without spinning when idle.
const ACTIVE_POLL_SLICE: Duration = Duration::from_millis(4);

/// Everything that belongs to one open review. Switching reviews replaces all of it, the same
/// way starting the app builds it, so nothing of the previous review's state is carried over.
struct ReviewUi {
    workspace: ReviewWorkspace,
    model: AppModel,
    worker: WorkerHandle,
    images: ImageWorker,
    worker_ready: Arc<AtomicBool>,
    watcher: Option<DirtyWatcher>,
    assistant: AssistantRunners,
    /// The Review Queue's runs and clone search, which wake the loop through `worker_ready`.
    queue_runs: QueueRuns,
}

impl ReviewUi {
    #[allow(clippy::too_many_arguments)]
    fn open(
        path: &Path,
        cli_base: Option<String>,
        target: DiffTarget,
        config: AppConfig,
        paths: &ConfigPaths,
        theme: Option<String>,
        initial_view: glintdiff_core::workspace_view::WorkspaceView,
        notes: OpeningNotes,
    ) -> Result<Self> {
        let terminal_dark = detect_terminal_dark();
        let color_support = ColorSupport::detect();
        let workspace = ReviewWorkspace::open(path, cli_base.as_deref(), target.clone())?;
        // The worker starts before the model is built and lists the changes meanwhile: the
        // first frame is drawn without them, and the list, the first file and the stats of
        // the rows arrive as answers.
        let worker_ready = Arc::new(AtomicBool::new(false));
        let worker = WorkerHandle::spawn(
            workspace.context.workdir.clone(),
            cli_base.clone(),
            target.clone(),
            config.issue_links.clone(),
        );
        let notify_flag = Arc::clone(&worker_ready);
        worker.set_notify(Arc::new(move || {
            notify_flag.store(true, Ordering::Release);
        }));
        let images = ImageWorker::spawn(Arc::clone(&worker_ready));
        let queue_runs = QueueRuns::new(Arc::clone(&worker_ready));
        // The Review Queue finds a pull request's clone among the repositories opened before.
        record_recent(&workspace.context.workdir, &config, paths);
        let mut model = AppModel::starting(
            &workspace,
            config,
            cli_base.clone(),
            theme,
            terminal_dark,
            color_support,
            paths,
        )?;
        model.reload_seq += 1;
        worker.send(WorkerReq::RefreshEntries {
            seq: model.reload_seq,
            target,
        });

        // Images are drawn only where the terminal has a graphics protocol.
        model.preview.graphics = GraphicsProtocol::detect();
        model.terminal_term = std::env::var("TERM").ok().filter(|term| !term.is_empty());
        // Issue and pull request links become terminal hyperlinks where the terminal takes
        // them.
        model.links.enabled = detect_hyperlinks();
        model.rebuild_diff_rows();
        crate::preview::on_file_loaded(&mut model, false);
        if initial_view != glintdiff_core::workspace_view::WorkspaceView::Review {
            model.enter_workspace_view(initial_view);
            model.nav_scope = crate::state::NavScope::AllFiles;
            model.rebuild_nav_rows();
            model.repo_files_seq += 1;
            let target = model.repo_target();
            model.repo_files_pending_target = Some(target.clone());
            worker.send(WorkerReq::ListRepoFiles {
                seq: model.repo_files_seq,
                target,
            });
        }
        model.status_message = startup_status(
            model.status_message.take(),
            notes.moved_notice,
            notes.opened,
        );

        // Restore the persisted assistant conversation (shared with the GUI through SQLite).
        let assistant = AssistantRunners::load(&workspace, &model.config.assistant);
        let proposals = std::mem::take(&mut model.assistant.proposals);
        model.assistant = AssistantChat::from_history(assistant.ask.history());
        model.assistant.proposals = proposals;
        // The Code Mode conversation is its own, in a table of its own.
        model.code_assistant = AssistantChat::from_history(assistant.code.history());
        model.refresh_answers();

        let watcher = DirtyWatcher::start(
            workspace.git.workdir(),
            workspace.git.git_dir(),
            Duration::from_millis(300),
        )
        .ok();

        Ok(Self {
            workspace,
            model,
            worker,
            images,
            worker_ready,
            watcher,
            assistant,
            queue_runs,
        })
    }

    /// The opt-in update check of a start: asked once, for the first review only. Nothing under
    /// the default `manual`, and nothing in CI or a development build.
    fn check_for_updates_at_start(&mut self) {
        if glintdiff_core::updates::should_auto_check(
            glintdiff_core::updates::AutoCheckInputs::for_process(
                self.model.config.updates.check,
                false,
                false,
            ),
        ) && let Some(Effect::CheckForUpdates { seq, channel }) = self
            .model
            .begin_update_check(self.model.config.updates.channel)
        {
            start_update_check(&mut self.model, &self.queue_runs, seq, channel);
        }
    }
}

/// Looks for a release on a thread of its own; the event loop applies the answer.
fn start_update_check(
    model: &mut AppModel,
    queue_runs: &QueueRuns,
    seq: u64,
    channel: glintdiff_core::config::UpdateChannel,
) {
    let req = glintdiff_core::updates::UpdateCheckRequest::for_current(
        glintdiff_core::updates::UpdateProduct::Cli,
        channel,
        false,
        model
            .config_paths
            .updates_state_file()
            .map(Path::to_path_buf),
    );
    model.update_run = Some(glintdiff_core::updates::UpdateCheckRun::start(
        seq,
        req,
        Some(queue_runs.wake_cb()),
    ));
}

/// What a review that opens has to say in the status line besides its own warnings.
struct OpeningNotes {
    /// What `--pr` or a switch of review opened.
    opened: Option<String>,
    /// That the settings are read from where macOS kept them before: on the first review of a
    /// start only.
    moved_notice: Option<String>,
}

/// What the status line says when a review opens. `own` is what opening it had to report (a
/// theme that could not be loaded), `opened` what `--pr` or a switch of review opened, which
/// takes the line from it. `moved_notice` is set on the first review of a start that still reads
/// the settings from where macOS kept them before: then the line is that notice, after `own`
/// when there is one, and `opened` is left out, because what was opened is on the screen
/// anyway.
pub fn startup_status(
    own: Option<String>,
    moved_notice: Option<String>,
    opened: Option<String>,
) -> Option<String> {
    match moved_notice {
        Some(_) => config_paths::startup_status(own, moved_notice),
        None => opened.or(own),
    }
}

/// The name the crash reports of the terminal app go by: the binary, `glintdiff`.
pub const CRASH_APP: &str = "glintdiff";

/// Whether the TUI holds the terminal right now (raw mode and the alternate screen), so that
/// [`restore_terminal_after_panic`] has something to give back.
static TERMINAL_HELD: AtomicBool = AtomicBool::new(false);

/// Whether the terminal sends the TUI its mouse events right now, so that leaving the TUI,
/// handing the terminal to an editor and [`restore_terminal_after_panic`] turn that off.
static MOUSE_CAPTURED: AtomicBool = AtomicBool::new(false);

/// Turns the terminal's mouse reporting on or off to match `wanted`, the `[ui] terminal_mouse`
/// setting. Does nothing when it already matches.
fn sync_mouse_capture(backend: &mut impl io::Write, wanted: bool) -> io::Result<()> {
    if MOUSE_CAPTURED.load(Ordering::SeqCst) == wanted {
        return Ok(());
    }
    if wanted {
        execute!(backend, EnableMouseCapture)?;
    } else {
        execute!(backend, DisableMouseCapture)?;
    }
    MOUSE_CAPTURED.store(wanted, Ordering::SeqCst);
    Ok(())
}

/// Gives the mouse back to the terminal if the TUI has it. Ignores errors: it runs on the way
/// out.
fn release_mouse(backend: &mut impl io::Write) {
    if MOUSE_CAPTURED.swap(false, Ordering::SeqCst) {
        let _ = execute!(backend, DisableMouseCapture);
    }
}

/// The thread the event loop runs on: the one whose panic ends the TUI.
static TUI_THREAD: OnceLock<ThreadId> = OnceLock::new();

/// Gives the terminal back after a panic of the event loop's thread, before the panic message
/// is printed: mouse reporting off, raw mode off, the alternate screen left and the cursor
/// shown, so the message is
/// readable and the shell usable. That panic unwinds out of [`run_tui`] and ends the app.
///
/// Does nothing for a panic on any other thread: a worker or a task of an async runtime may
/// panic and be caught, and the session goes on; giving the terminal back under the event loop
/// would leave it drawing on a terminal it no longer holds. Does nothing either while the TUI
/// does not hold the terminal: before it starts, after it ended, while an editor it started
/// has it. Called from the panic hook (`glintdiff_core::crash::install`), so it never panics
/// and ignores every error.
pub fn restore_terminal_after_panic() {
    if TUI_THREAD.get() != Some(&std::thread::current().id()) {
        return;
    }
    if !TERMINAL_HELD.swap(false, Ordering::SeqCst) {
        return;
    }
    release_mouse(&mut io::stdout());
    let _ = execute!(io::stdout(), DisableFocusChange);
    let _ = disable_raw_mode();
    let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
}

/// Launches the interactive GlintDiff terminal UI for the repository at `path`.
///
/// `startup_notice` is shown in the status line until the first key press: what `--pr` opened
/// (see [`startup_status`] for what takes its place).
pub fn run_tui(
    path: &Path,
    cli_base: Option<String>,
    initial_target: DiffTarget,
    cli_theme: Option<String>,
    startup_notice: Option<String>,
    initial_view: glintdiff_core::workspace_view::WorkspaceView,
) -> Result<()> {
    let paths = ConfigPaths::resolve();
    let config = paths.load().unwrap_or_default();
    // Said once per start: the first review opens with it, a review switched to does not.
    let moved_notice = paths.moved_notice();
    let theme_switch = cli_theme.clone().filter(|spec| !spec.trim().is_empty());
    // Opened before the terminal is taken over, so a failure prints like any other error.
    let mut ui = ReviewUi::open(
        path,
        cli_base.clone(),
        initial_target,
        config,
        &paths,
        cli_theme,
        initial_view,
        OpeningNotes {
            opened: startup_notice,
            moved_notice,
        },
    )?;

    ui.model.command_line_theme = theme_switch;

    // A crash of an earlier run: the banner offers its report. A few small files, read
    // before the terminal is taken over.
    ui.model.crash = paths
        .crash_dir()
        .and_then(|dir| CrashNotice::new(glintdiff_core::crash::unread_reports(dir, CRASH_APP)));

    // The listings the queue kept from the last start, when it is on.
    ui.model.queue = QueuePanel::new(
        load_snapshot(&ui.model.config, &paths),
        &ui.model.config.review_queue,
    );

    ui.check_for_updates_at_start();

    let mut terminal = take_terminal()?;
    let run_result = session_loop(&mut terminal, &mut ui, &paths, path, cli_base);
    restore_terminal(&mut terminal, &ui.model);
    run_result
}

/// Runs the reviews of one start on `terminal`, beginning with `ui`, until the reviewer quits:
/// a switch of review opens the next one in its place, in another repository when the switch
/// names one.
fn session_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    ui: &mut ReviewUi,
    paths: &ConfigPaths,
    path: &Path,
    cli_base: Option<String>,
) -> Result<()> {
    // Where the review on screen is, and the `--base` it was opened with: a switch to another
    // repository leaves the base of this one behind.
    let mut path = path.to_path_buf();
    let mut cli_base = cli_base;
    loop {
        let flow = event_loop(terminal, ui);
        match flow {
            Ok(Flow::Switch {
                target,
                notice,
                repository,
                file,
            }) => {
                let (next_path, next_base) = match repository {
                    Some(repository) if repository != ui.workspace.context.workdir => {
                        (repository, None)
                    }
                    _ => (path.clone(), cli_base.clone()),
                };
                // The theme in use and the settings stay; the review and all its state change.
                let view = ui.model.views.active();
                let next = ReviewUi::open(
                    &next_path,
                    next_base.clone(),
                    target,
                    ui.model.config.clone(),
                    paths,
                    Some(ui.model.theme_spec.clone()),
                    view,
                    OpeningNotes {
                        opened: notice,
                        moved_notice: None,
                    },
                );
                match next {
                    Ok(mut next) => {
                        // The notice is about the app, not the review: it stays.
                        next.model.crash = ui.model.crash.take();
                        if let Some((path, line)) = &file {
                            next.model.focused_path = Some(path.clone());
                            next.model.pending_jump = Some((
                                path.clone(),
                                *line,
                                glintdiff_core::store::DiffSide::New,
                                None,
                            ));
                        }
                        // So is the Review Queue, with what it listed.
                        next.model.queue = std::mem::take(&mut ui.model.queue);
                        next.queue_runs.keep_writes_of(&mut ui.queue_runs);
                        next.model.command_line_theme = ui.model.command_line_theme.take();
                        // And what is known of a newer release, with a check on its way.
                        next.model.keep_updates_of(&mut ui.model);
                        if let Some(protocol) = ui.model.preview.graphics {
                            let _ = io::Write::write_all(
                                terminal.backend_mut(),
                                protocol.clear_sequence(),
                            );
                        }
                        *ui = next;
                        path = next_path;
                        cli_base = next_base;
                        terminal.clear()?;
                    }
                    Err(e) => {
                        ui.model.status_message = Some(format!("Could not open the review: {e}"));
                    }
                }
            }
            Ok(_) => return Ok(()),
            Err(e) => return Err(e),
        }
    }
}

/// `glintdiff queue`: the Review Queue on the whole screen, without a repository. Enter on a
/// row looks for its clone among the repositories opened before, fetches the pull request
/// there and opens the review of it in this terminal, as `--pr` would; from then on it is the
/// normal session. `q` or `Esc` leaves, and the app ends with status 0.
pub fn run_queue(cli_theme: Option<String>) -> Result<()> {
    let paths = ConfigPaths::resolve();
    let config = paths.load().unwrap_or_default();
    let moved_notice = paths.moved_notice();
    let theme_switch = cli_theme.clone().filter(|spec| !spec.trim().is_empty());
    let theme_spec = cli_theme
        .filter(|spec| !spec.trim().is_empty())
        .unwrap_or_else(|| config.ui.theme.clone());
    let registry = ThemeRegistry::load_from_dirs(&config, &paths.theme_dirs());
    let resolution = registry.resolve(
        &theme_spec,
        detect_terminal_dark(),
        config.ui.theme_overrides.as_ref(),
    );
    let theme = TuiTheme::from_core(&resolution.theme, ColorSupport::detect());
    let panel = QueuePanel::new(load_snapshot(&config, &paths), &config.review_queue);
    let mut picker = QueuePicker::new(panel, config, theme);
    let crash = paths
        .crash_dir()
        .and_then(|dir| CrashNotice::new(glintdiff_core::crash::unread_reports(dir, CRASH_APP)));

    let mut terminal = take_terminal()?;
    let mut moved_notice = moved_notice;
    let mut crash = crash;
    loop {
        let chosen = match picker_loop(&mut terminal, &mut picker, &paths) {
            Ok(chosen) => chosen,
            Err(e) => {
                release_picker(&mut terminal);
                return Err(e);
            }
        };
        let Some((clone, opened)) = chosen else {
            release_picker(&mut terminal);
            return Ok(());
        };
        let next = ReviewUi::open(
            &clone,
            None,
            opened.target.clone(),
            picker.config.clone(),
            &paths,
            Some(resolution.requested.clone()),
            glintdiff_core::workspace_view::WorkspaceView::Review,
            OpeningNotes {
                opened: Some(opened.summary()),
                moved_notice: moved_notice.take(),
            },
        );
        match next {
            Ok(mut ui) => {
                ui.model.crash = crash.take();
                ui.model.queue = std::mem::take(&mut picker.panel);
                ui.model.command_line_theme = theme_switch;
                if let Err(e) = terminal.clear() {
                    restore_terminal(&mut terminal, &ui.model);
                    return Err(e.into());
                }
                ui.check_for_updates_at_start();
                let result = session_loop(&mut terminal, &mut ui, &paths, &clone, None);
                restore_terminal(&mut terminal, &ui.model);
                return result;
            }
            Err(e) => {
                picker.panel.notice = Some(format!("Could not open the review: {e}"));
            }
        }
    }
}

/// What a write of settings is to the model.
fn model_message(written: Written) -> Msg {
    match written {
        Written::Settings(draft, outcome) => Msg::ConfigSaved(draft, outcome),
        Written::TurnedOn(outcome) => Msg::QueueTurnedOn(outcome),
        Written::View(form, outcome) => Msg::QueueViewSaved(form, outcome),
    }
}

/// Gives the terminal back after the picker, which draws no images.
fn release_picker(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) {
    if TERMINAL_HELD.swap(false, Ordering::SeqCst) {
        release_mouse(terminal.backend_mut());
        let _ = execute!(terminal.backend_mut(), DisableFocusChange);
        let _ = disable_raw_mode();
        let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
        let _ = terminal.show_cursor();
    }
}

/// Runs the picker until a row's pull request is fetched (its clone and what was fetched) or
/// the reviewer leaves (`None`).
fn picker_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    picker: &mut QueuePicker,
    paths: &ConfigPaths,
) -> Result<Option<(PathBuf, OpenedPullRequest)>> {
    let wake = Arc::new(AtomicBool::new(false));
    let mut runs = QueueRuns::new(Arc::clone(&wake));
    let mut opening: Option<PullRequestOpening> = None;
    let mut effects = picker.shown();
    loop {
        wake.store(false, Ordering::Release);
        // Effects can answer with messages that have effects of their own.
        while !effects.is_empty() {
            for effect in std::mem::take(&mut effects) {
                match effect {
                    PickerEffect::StartRun(request) => {
                        runs.start(
                            request,
                            &picker.config,
                            known_repositories(None, &picker.config, paths),
                        );
                    }
                    PickerEffect::StartLocal(request) => {
                        runs.start_local(
                            request,
                            &picker.config,
                            known_repositories(None, &picker.config, paths),
                        );
                    }
                    PickerEffect::FindRepository(key) => {
                        runs.find(
                            key,
                            &picker.config,
                            known_repositories(None, &picker.config, paths),
                        );
                    }
                    PickerEffect::ReadDetail(request) => runs.read_detail(request, &picker.config),
                    PickerEffect::SaveSnapshot => {
                        if let Some(error) =
                            save_snapshot(&mut picker.panel.queue, picker.panel.clock.now(), paths)
                        {
                            picker.panel.notice = Some(error);
                        }
                    }
                    PickerEffect::SaveSnoozes => {
                        if let Some(error) =
                            save_snoozes(&mut picker.panel.queue, picker.panel.clock.now(), paths)
                        {
                            picker.panel.notice = Some(error);
                        }
                    }
                    PickerEffect::TurnOn => {
                        runs.write(WriteJob::TurnQueueOn, paths);
                    }
                    PickerEffect::SaveView(form) => {
                        runs.write(WriteJob::SaveView(form), paths);
                    }
                    PickerEffect::Open { key, clone } => {
                        opening = Some(PullRequestOpening::start(
                            &clone,
                            key.reference(),
                            &picker.config,
                        ));
                    }
                    PickerEffect::CancelOpen => opening = None,
                    PickerEffect::Review { clone, opened } => {
                        runs.stop();
                        return Ok(Some((clone, *opened)));
                    }
                    PickerEffect::Quit => {
                        runs.stop();
                        return Ok(None);
                    }
                }
            }
        }

        for msg in runs.poll() {
            effects.extend(picker.update(PickerMsg::Queue(msg)));
        }
        while let Some(written) = runs.written() {
            let msg = match written {
                Written::TurnedOn(outcome) => PickerMsg::TurnedOn(outcome),
                Written::View(form, outcome) => PickerMsg::ViewSaved(form, outcome),
                // The picker has no Settings.
                Written::Settings(..) => continue,
            };
            effects.extend(picker.update(msg));
        }
        if let Some(outcome) = opening.as_ref().and_then(PullRequestOpening::poll) {
            opening = None;
            let outcome = outcome.map_err(|e| e.to_string());
            effects.extend(picker.update(PickerMsg::Opened(Box::new(outcome))));
        }
        if !effects.is_empty() {
            continue;
        }

        sync_mouse_capture(terminal.backend_mut(), picker.config.ui.terminal_mouse)?;
        picker.panel.spin = Spin::now(&picker.config.ui.animations);
        if let Some(opening) = &opening {
            picker.show_opening(&opening.activity());
        }
        terminal.draw(|frame| crate::queue_picker::render(picker, frame))?;

        // A fetch has no waker: while one runs, the loop looks at it every few milliseconds.
        let slice = if opening.is_some() {
            Duration::from_millis(20)
        } else {
            Duration::from_millis(50)
        };
        if wake.load(Ordering::Acquire) || !event::poll(slice)? {
            continue;
        }
        let msg = match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                crate::queue_picker::map_key(key, picker)
            }
            Event::Mouse(mouse) => match crate::mouse::map_mouse_event(mouse) {
                Some(Msg::Click { column, row }) => Some(PickerMsg::Click { column, row }),
                Some(Msg::Wheel { column, row, down }) => {
                    Some(PickerMsg::Wheel { column, row, down })
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(msg) = msg {
            effects.extend(picker.update(msg));
        }
    }
}

/// Takes the terminal over: raw mode, the alternate screen, the event loop's thread noted for
/// [`restore_terminal_after_panic`]. When a step fails, what the steps before it changed is
/// given back, as [`restore_terminal`] does, before the error is returned.
fn take_terminal() -> Result<Terminal<CrosstermBackend<io::Stdout>>> {
    let _ = TUI_THREAD.set(std::thread::current().id());
    enable_raw_mode()?;
    TERMINAL_HELD.store(true, Ordering::SeqCst);
    let taken = (|| -> Result<Terminal<CrosstermBackend<io::Stdout>>> {
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        // Where the terminal reports it, a permission card counts as seen only while the
        // terminal has the keyboard ([`crate::code_mode_view::terminal_focus`]).
        let _ = execute!(stdout, EnableFocusChange);
        let backend = CrosstermBackend::new(stdout);
        Ok(Terminal::new(backend)?)
    })();
    if taken.is_err() && TERMINAL_HELD.swap(false, Ordering::SeqCst) {
        let mut stdout = io::stdout();
        let _ = execute!(stdout, DisableFocusChange);
        let _ = disable_raw_mode();
        let _ = execute!(stdout, LeaveAlternateScreen, crossterm::cursor::Show);
    }
    taken
}

/// Gives the terminal back, also after an error.
fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, model: &AppModel) {
    if TERMINAL_HELD.swap(false, Ordering::SeqCst) {
        if let Some(protocol) = model.preview.graphics {
            let _ = io::Write::write_all(terminal.backend_mut(), protocol.clear_sequence());
        }
        release_mouse(terminal.backend_mut());
        let _ = execute!(terminal.backend_mut(), DisableFocusChange);
        let _ = disable_raw_mode();
        let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
        let _ = terminal.show_cursor();
    }
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    ui: &mut ReviewUi,
) -> Result<Flow> {
    let ReviewUi {
        workspace,
        model,
        worker,
        images,
        worker_ready,
        watcher,
        assistant,
        queue_runs,
    } = ui;
    let (worker, images, worker_ready) = (&*worker, &*images, &**worker_ready);
    let watcher = watcher.as_ref();
    let mut last_resize_at: Option<Instant> = None;
    let mut synced_image_generation = model.preview.generation;
    loop {
        // Clear before draining so any completion arriving during or after drain sets it again.
        worker_ready.store(false, Ordering::Release);

        // 0. Drain streamed assistant progress (never blocks typing, scrolling, or navigation).
        for (mode, update_msg) in assistant.poll() {
            let code = mode == AssistantMode::Code;
            let (msg, finished) = match update_msg {
                RunnerUpdate::Event(event) if code => (Msg::CodeEvent(event), false),
                RunnerUpdate::Event(event) => (Msg::AssistantEvent(event), false),
                RunnerUpdate::Finished(result) if code => (Msg::CodeFinished(result), true),
                RunnerUpdate::Finished(result) => (Msg::AssistantFinished(result), true),
            };
            if finished {
                refresh_proposals(model, workspace);
            }
            let effects = update(model, msg);
            match execute_effects(
                effects, model, workspace, worker, watcher, assistant, queue_runs, terminal,
            )? {
                Flow::Continue => {}
                flow => return Ok(flow),
            }
        }

        // 1. Drain completed background worker responses.
        while let Some(resp) = worker.try_recv() {
            let msg = match resp {
                // Only the desktop app asks for it.
                WorkerResp::LineFound { .. } => continue,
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
                WorkerResp::JobDone(ImagePrepared { key, result }) => {
                    Msg::WorkerImagePrepared { key, result }
                }
                WorkerResp::CommitLogLoaded {
                    seq,
                    append,
                    query,
                    page,
                } => Msg::History(crate::history_view::HistoryMsg::LogLoaded {
                    seq,
                    append,
                    query,
                    result: Ok(page),
                }),
                WorkerResp::CommitDetailLoaded { seq, detail } => {
                    Msg::History(crate::history_view::HistoryMsg::DetailLoaded {
                        seq,
                        result: Ok(detail),
                    })
                }
                WorkerResp::FileHistoryLoaded {
                    seq,
                    path: _,
                    append,
                    page,
                } => Msg::History(crate::history_view::HistoryMsg::FileLoaded {
                    seq,
                    append,
                    result: Ok(page),
                }),
                WorkerResp::FileDossierLoaded { seq, path, dossier } => {
                    Msg::History(crate::history_view::HistoryMsg::DossierLoaded {
                        seq,
                        path,
                        result: Ok(dossier),
                    })
                }
                WorkerResp::LinksLoaded { external } => Msg::WorkerLinksLoaded { external },
                // Asked for by the desktop app only.
                WorkerResp::ExportSaved { .. } | WorkerResp::OverviewLoaded { .. } => continue,
                WorkerResp::WorktreesLoaded {
                    seq,
                    worktrees,
                    error,
                } => Msg::WorkerWorktrees {
                    seq,
                    worktrees,
                    error,
                },
                WorkerResp::RefsLoaded { seq, refs, error } => {
                    Msg::Branch(crate::branches_view::BranchMsg::RefsLoaded { seq, refs, error })
                }
                WorkerResp::AheadBehindLoaded {
                    seq,
                    base,
                    counts,
                    error,
                } => Msg::Branch(crate::branches_view::BranchMsg::CountsLoaded {
                    seq,
                    base,
                    counts,
                    error,
                }),
                WorkerResp::Error { seq, task, message } => match task {
                    glintdiff_core::worker::WorkerTask::CommitLog
                    | glintdiff_core::worker::WorkerTask::CommitDetail
                    | glintdiff_core::worker::WorkerTask::FileHistory
                    | glintdiff_core::worker::WorkerTask::FileDossier => {
                        Msg::WorkerHistoryError { seq, task, message }
                    }
                    _ => Msg::WorkerError { seq, task, message },
                },
            };
            let effects = update(model, msg);
            match execute_effects(
                effects, model, workspace, worker, watcher, assistant, queue_runs, terminal,
            )? {
                Flow::Continue => {}
                flow => return Ok(flow),
            }
        }

        // 1a. Drain completed background image preparations.
        while let Some(ImagePrepared { key, result }) = images.try_recv() {
            let effects = update(model, Msg::WorkerImagePrepared { key, result });
            match execute_effects(
                effects, model, workspace, worker, watcher, assistant, queue_runs, terminal,
            )? {
                Flow::Continue => {}
                flow => return Ok(flow),
            }
        }

        // 1a-bis. A blame of the Source view came back.
        if let Some(blame_msg) = crate::blame_view::poll(model) {
            let effects = update(model, Msg::Blame(blame_msg));
            match execute_effects(
                effects, model, workspace, worker, watcher, assistant, queue_runs, terminal,
            )? {
                Flow::Continue => {}
                flow => return Ok(flow),
            }
        }

        // Drop any queued image jobs that belong to a file we have already left.
        if model.preview.generation != synced_image_generation {
            synced_image_generation = model.preview.generation;
            drop_superseded_image_jobs(model, images.set_generation(synced_image_generation));
        }

        // 1b. A pull request being opened in the background has an outcome.
        if let Some(outcome) = worker.poll_pull_request() {
            let outcome = outcome.map_err(|e| e.to_string());
            let effects = update(model, Msg::PullRequestOpened(Box::new(outcome)));
            match execute_effects(
                effects, model, workspace, worker, watcher, assistant, queue_runs, terminal,
            )? {
                Flow::Continue => {}
                flow => return Ok(flow),
            }
        }

        // 1b2. The repository search on its way, on threads of its own.
        for (seq, event) in worker.poll_search() {
            let effects = update(model, Msg::SearchEvent { seq, event });
            match execute_effects(
                effects, model, workspace, worker, watcher, assistant, queue_runs, terminal,
            )? {
                Flow::Continue => {}
                flow => return Ok(flow),
            }
        }

        // 1c. The Review Queue's runs and the search for a row's clone.
        for queue_msg in queue_runs.poll() {
            let effects = update(model, Msg::Queue(queue_msg));
            match execute_effects(
                effects, model, workspace, worker, watcher, assistant, queue_runs, terminal,
            )? {
                Flow::Continue => {}
                flow => return Ok(flow),
            }
        }

        // Settings that were written, or were not.
        while let Some(written) = queue_runs.written() {
            let effects = update(model, model_message(written));
            match execute_effects(
                effects, model, workspace, worker, watcher, assistant, queue_runs, terminal,
            )? {
                Flow::Continue => {}
                flow => return Ok(flow),
            }
        }

        // 1c'. What Code Mode needs from the disk, read on a thread of its own while it can run.
        crate::code_mode_view::keep_disk(model);
        if let Some(answer) = model.code_disk.poll() {
            let effects = update(model, Msg::CodeModeDiskAnswered(answer));
            match execute_effects(
                effects, model, workspace, worker, watcher, assistant, queue_runs, terminal,
            )? {
                Flow::Continue => {}
                flow => return Ok(flow),
            }
        }

        // 1c''. The trusted worktrees Settings lists, read and changed on a thread of their own.
        if let Some(answer) = model.trusted.poll() {
            let effects = update(model, Msg::TrustedAnswered(answer));
            match execute_effects(
                effects, model, workspace, worker, watcher, assistant, queue_runs, terminal,
            )? {
                Flow::Continue => {}
                flow => return Ok(flow),
            }
        }

        // 1d. A link's preview card: its details fetched on threads of their own, and the
        // link the pointer rested on long enough to fetch.
        for (url, outcome) in model.link_card.fetches.poll() {
            let _ = update(model, Msg::LinkCardFetched { url, outcome });
        }
        // 1e. Background signed release update check (explicit or opt-in auto).
        if let Some(ev) = model.update_run.as_ref().and_then(|r| r.try_recv()) {
            model.update_run = None;
            let _ = update(
                model,
                Msg::UpdateCheckFinished {
                    seq: ev.seq,
                    result: ev.result,
                },
            );
        }
        if !model.link_card.fetches.is_full()
            && let Some(target) = model.link_card.previews.due(Instant::now())
        {
            match execute_effects(
                vec![Effect::FetchLinkCard(target)],
                model,
                workspace,
                worker,
                watcher,
                assistant,
                queue_runs,
                terminal,
            )? {
                Flow::Continue => {}
                flow => return Ok(flow),
            }
        }

        // 2. Poll debounced dirty watcher (banner-only, never shifts viewport!).
        if let Some(w) = watcher
            && w.is_dirty()
            && !model.dirty_banner
        {
            if glintdiff_core::pull_request::PullRequestKey::from_target(&model.target).is_some() {
                // The working tree and the branches are not what a pull request review shows:
                // their changes are nothing to reload for. A comparison with another
                // worktree's branch is watched like any range read from the object database:
                // its head can move.
                w.clear();
            } else {
                let effects = update(model, Msg::WatcherDirty);
                match execute_effects(
                    effects, model, workspace, worker, watcher, assistant, queue_runs, terminal,
                )? {
                    Flow::Continue => {}
                    flow => return Ok(flow),
                }
            }
        }

        // 3. Draw current viewport, then the images its picture preview reserved room for.
        // The mouse follows the setting, which Settings can change while the app runs.
        sync_mouse_capture(terminal.backend_mut(), model.config.ui.terminal_mouse)?;
        model.opening_activity = worker.pull_request_activity();
        model.spin = Spin::now(&model.config.ui.animations);
        model.queue.spin = model.spin;
        model.about.tick(&model.config.ui.animations);
        terminal.draw(|frame| render(model, frame))?;
        let debounce_until = sync_terminal_images(terminal, model, images, last_resize_at)?;
        sync_terminal_links(terminal, model)?;

        // 4. Poll input, waking promptly when background Git/image work or a resize debounce
        // finishes.
        let active_work = model.loading_file
            || model.changes_loading
            || model.blame.loading
            || model.preview.in_flight > 0
            || worker.searching()
            || debounce_until.is_some();
        if let Some(msg) = next_input(
            terminal,
            model,
            worker_ready,
            active_work,
            debounce_until,
            &mut last_resize_at,
        )? {
            let effects = update(model, msg);
            match execute_effects(
                effects, model, workspace, worker, watcher, assistant, queue_runs, terminal,
            )? {
                Flow::Continue => {}
                flow => return Ok(flow),
            }
        }
    }
}

fn drop_superseded_image_jobs(model: &mut AppModel, dropped: Vec<ImageKey>) {
    for key in dropped {
        model.preview.requested.remove(&key);
        model.preview.in_flight = model.preview.in_flight.saturating_sub(1);
    }
}

/// Waits up to one tick for input that means something and returns its message. Events that
/// mean nothing (the pointer moving within or between cells that are no link, a drag, a
/// released button or key) are read and dropped within the same tick, so moving the mouse
/// wakes a redraw only when it moves onto another link or off one. A resize records its
/// timestamp and returns at once with no message, so the next frame is drawn (and any
/// already-uploaded Kitty images are re-placed immediately), while per-size worker decodes
/// wait out [`RESIZE_DEBOUNCE`].
fn next_input(
    terminal: &Terminal<CrosstermBackend<io::Stdout>>,
    model: &mut AppModel,
    worker_ready: &AtomicBool,
    active_work: bool,
    debounce_until: Option<Instant>,
    last_resize_at: &mut Option<Instant>,
) -> Result<Option<Msg>> {
    if worker_ready.load(Ordering::Acquire) {
        return Ok(None);
    }
    let now = Instant::now();
    let mut deadline = now + Duration::from_millis(50);
    if let Some(until) = debounce_until {
        if now >= until {
            return Ok(None);
        }
        deadline = deadline.min(until);
    }
    loop {
        if worker_ready.load(Ordering::Acquire) {
            return Ok(None);
        }
        let now = Instant::now();
        let left = deadline.saturating_duration_since(now);
        if left.is_zero() {
            return Ok(None);
        }
        let slice = if active_work {
            left.min(ACTIVE_POLL_SLICE)
        } else {
            left
        };
        if !event::poll(slice)? {
            if !active_work || Instant::now() >= deadline {
                return Ok(None);
            }
            continue;
        }
        match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                model.status_message = None;
                let viewport_half = (terminal.size()?.height / 2).max(5) as usize;
                let msg = map_key(key, model, viewport_half);
                // Any other key takes a link's card down too, and does what it does.
                if !matches!(msg, Some(Msg::DismissLinkCard | Msg::PeekLinkCard)) {
                    crate::link_card::dismiss(model);
                }
                return Ok(msg);
            }
            Event::Mouse(mouse) => {
                let Some(msg) = crate::mouse::map_mouse_event(mouse) else {
                    continue;
                };
                // A move counts only when it takes the pointer onto another link/rail cell or off one.
                if let Msg::PointerMoved { column, row } = msg
                    && !crate::link_card::hover_changes(model, column, row)
                    && !crate::mouse::overview_rail_hover_changes(model, column, row)
                {
                    continue;
                }
                // The regions are of the frame on the screen: a click on a screen of another
                // size waits for the frame that size draws.
                let size = terminal.size()?;
                let area = model.hits.area();
                if (area.width, area.height) != (size.width, size.height) {
                    return Ok(None);
                }
                return Ok(Some(msg));
            }
            Event::FocusGained => return Ok(Some(Msg::TerminalFocus(true))),
            Event::FocusLost => return Ok(Some(Msg::TerminalFocus(false))),
            Event::Resize(..) => {
                *last_resize_at = Some(Instant::now());
                return Ok(None);
            }
            _ => {}
        }
    }
}

/// Brings the images on the terminal in line with the frame just drawn: asks the dedicated
/// image worker to prepare any missing pictures, uploads Kitty images once by ID and places
/// them via lightweight `a=p` commands, and writes cell-grid protocols (iTerm2/Sixel) only
/// when placements change. Returns a wakeup instant when a per-size job was deferred by
/// [`RESIZE_DEBOUNCE`].
fn sync_terminal_images(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    model: &mut AppModel,
    images: &ImageWorker,
    last_resize_at: Option<Instant>,
) -> Result<Option<Instant>> {
    let Some(protocol) = model.preview.graphics else {
        return Ok(None);
    };

    // A resized terminal was cleared by `draw` (`CSI 2 J`), which clears visible placements
    // while keeping Kitty's stored image data intact.
    let size = terminal.size()?;
    let screen = (size.width, size.height);
    let resized = model.preview.drawn_on != Some(screen);
    if resized {
        model.preview.drawn.clear();
        model.preview.drawn_on = Some(screen);
    }

    // Switching files frees stored Kitty image memory in the terminal so RAM never grows.
    let mut needs_flush = false;
    if protocol == GraphicsProtocol::Kitty
        && !model.preview.kitty_uploaded.is_empty()
        && model.preview.kitty_uploaded_generation != model.preview.generation
    {
        io::Write::write_all(terminal.backend_mut(), protocol.clear_sequence())?;
        model.preview.kitty_uploaded.clear();
        model.preview.drawn.clear();
        model.preview.kitty_uploaded_generation = model.preview.generation;
        needs_flush = true;
    }

    // No images while an overlay is up: it is drawn in cells they would cover.
    let slots = if model.overlay == Overlay::None && model.preview.active {
        model.preview.image_slots.clone()
    } else {
        Vec::new()
    };

    let window = crossterm::terminal::window_size()
        .ok()
        .and_then(|w| WindowGeometry::new(w.columns, w.rows, w.width, w.height));
    let generation = model.preview.generation;
    let debounce_deadline = last_resize_at
        .map(|at| at + RESIZE_DEBOUNCE)
        .filter(|&until| Instant::now() < until);
    let mut deferred_until: Option<Instant> = None;

    let mut ready: Vec<DrawnImage> = Vec::new();
    for slot in &slots {
        if let Some(found_key) = lookup_prepared_key(model, slot.picture, slot.area) {
            match model.preview.prepared.get(&found_key) {
                // A hidden slot is prepared for the key that shows it, and not drawn until then.
                Some(Ok(_)) if slot.hidden => {}
                Some(Ok(prepared)) => {
                    let placement_cmd = match (prepared.kitty, window) {
                        (Some(kitty), Some(win)) if kitty.resizable => encode_kitty_place(
                            kitty.id,
                            kitty.source_width,
                            kitty.source_height,
                            kitty.downscaled,
                            slot.area,
                            win,
                        ),
                        (Some(kitty), _) => Some(encode_kitty_place_exact(
                            kitty.id,
                            prepared.placement.columns,
                            prepared.placement.rows,
                        )),
                        (None, _) => None,
                    };
                    ready.push(DrawnImage {
                        key: found_key,
                        area: slot.area,
                        placement_cmd,
                    });
                }
                Some(Err(_)) | None => {}
            }
            continue;
        }

        let reusable_kitty = protocol == GraphicsProtocol::Kitty
            && window.is_some()
            && !matches!(slot.picture, Picture::Difference);
        if !reusable_kitty && let Some(until) = debounce_deadline {
            // Defer per-size decode/encode while the user is actively dragging the window edge.
            deferred_until = Some(until);
            continue;
        }

        let request_key = if reusable_kitty {
            let picture = match slot.picture {
                Picture::Flip(side) if sides_have_same_size(model) => Picture::Side(side),
                other => other,
            };
            ImageKey::reusable(generation, picture)
        } else {
            ImageKey {
                generation,
                picture: slot.picture,
                columns: slot.area.width,
                rows: slot.area.height,
            }
        };

        if model.preview.in_flight < MAX_IMAGE_JOBS
            && !model.preview.requested.contains(&request_key)
            && let Some(source) = image_source(model, request_key.picture)
        {
            let kitty_id =
                (protocol == GraphicsProtocol::Kitty).then(|| model.preview.alloc_kitty_id());
            let dropped = images.submit(ImageJob {
                key: request_key,
                source,
                window,
                protocol,
                background: rgb_of(model.tui_theme.bg),
                kitty_id,
            });
            drop_superseded_image_jobs(model, dropped);
            model.preview.requested.insert(request_key);
            model.preview.in_flight += 1;
        }
    }

    if ready == model.preview.drawn {
        if needs_flush {
            io::Write::flush(terminal.backend_mut())?;
        }
        return Ok(deferred_until);
    }

    if protocol == GraphicsProtocol::Kitty {
        // Kitty images live outside the cell grid: clear placements only (`d=a`) so already
        // uploaded images stay in terminal RAM and can be re-placed with a ~35-byte `a=p`.
        if !model.preview.drawn.is_empty() || (resized && !model.preview.kitty_uploaded.is_empty())
        {
            io::Write::write_all(terminal.backend_mut(), protocol.clear_placements_sequence())?;
        }
        for item in &ready {
            let Some(Ok(image)) = model.preview.prepared.get(&item.key) else {
                continue;
            };
            if let Some(kitty) = image.kitty {
                if !model.preview.kitty_uploaded.contains(&kitty.id) {
                    io::Write::write_all(terminal.backend_mut(), &image.payload)?;
                    model.preview.kitty_uploaded.insert(kitty.id);
                    model.preview.kitty_uploaded_generation = model.preview.generation;
                }
                if let Some(place) = &item.placement_cmd {
                    execute!(terminal.backend_mut(), MoveTo(item.area.x, item.area.y))?;
                    io::Write::write_all(terminal.backend_mut(), place)?;
                }
            } else {
                execute!(terminal.backend_mut(), MoveTo(item.area.x, item.area.y))?;
                io::Write::write_all(terminal.backend_mut(), &image.payload)?;
            }
        }
        io::Write::flush(terminal.backend_mut())?;
        model.preview.drawn = ready;
        return Ok(deferred_until);
    }

    // iTerm2 and Sixel draw into the cell grid: when replacing existing images, a frame with
    // plain blanks under them followed by the normal frame makes the terminal diff rewrite
    // those cells. When `drawn` was empty, the outer `terminal.draw` already drew the frame.
    if !model.preview.drawn.is_empty() {
        model.preview.blank_images = true;
        let blanked = terminal.draw(|frame| render(model, frame)).map(|_| ());
        model.preview.blank_images = false;
        blanked?;
        terminal.draw(|frame| render(model, frame))?;
    }
    for item in &ready {
        if let Some(Ok(image)) = model.preview.prepared.get(&item.key) {
            execute!(terminal.backend_mut(), MoveTo(item.area.x, item.area.y))?;
            io::Write::write_all(terminal.backend_mut(), &image.payload)?;
        }
    }
    io::Write::flush(terminal.backend_mut())?;
    model.preview.drawn = ready;
    Ok(deferred_until)
}

/// Turns the links of the frame just drawn into terminal hyperlinks (OSC 8). The cells are
/// written again inside the hyperlink sequence, after the frame, so the cell buffer never
/// holds an escape sequence. Writes nothing while the links are unchanged.
fn sync_terminal_links(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    model: &mut AppModel,
) -> Result<()> {
    if !model.links.enabled {
        return Ok(());
    }
    // A resized terminal was cleared and redrawn by `draw`, links included.
    let size = terminal.size()?;
    let screen = (size.width, size.height);
    if model.links.drawn_on != Some(screen) {
        model.links.forget_drawn();
        model.links.drawn_on = Some(screen);
    }
    write_hyperlinks(terminal.backend_mut(), &mut model.links)?;
    Ok(())
}

/// Maps a key press for `model`: [`map_key_event`], except where a key depends on what has
/// the keyboard. While the filter field of the AST Symbols tab has it, keys are typed into
/// the field; on that tab's list, `Esc` clears a filter.
pub fn map_key(key: KeyEvent, model: &AppModel, half_page: usize) -> Option<Msg> {
    if model.symbol_filter_has_keyboard() {
        return crate::symbols_view::map_filter_key(key);
    }
    // About GlintDiff has keys of its own: its tabs, copy, GitHub and close.
    if model.overlay == Overlay::About {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Some(Msg::Quit);
        }
        return crate::about_view::map_key(key, model.about.tab);
    }
    // The Review Queue has keys of its own. `Ctrl-C` closes it, as it closes every dialog
    // (`Msg::Quit` over an overlay), and does not quit the app.
    if model.overlay == Overlay::ReviewQueue {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Some(Msg::Quit);
        }
        let enabled = model.config.review_queue.enabled;
        return crate::queue_view::map_key(key, &model.queue, enabled).map(Msg::Queue);
    }
    // `Esc` takes a link's preview card down before it does anything else.
    if key.code == KeyCode::Esc && crate::link_card::is_shown(model, Instant::now()) {
        return Some(Msg::DismissLinkCard);
    }
    // `K` in the `PR & Jira` tab shows the card of the row under the cursor.
    if key.code == KeyCode::Char('K')
        && key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
        && crate::link_card::peeks_here(model)
    {
        return Some(Msg::PeekLinkCard);
    }
    // `gy` goes to the request of the Code Mode agent that waits: never its answer, also where
    // `y` alone is one.
    if model.overlay == Overlay::None
        && model.pending_g
        && key.modifiers.is_empty()
        && key.code == KeyCode::Char('y')
    {
        return Some(Msg::ShowPermissionRequest);
    }
    // While a Code Mode request waits and the side panel has the keyboard, `y`, `Y` and `n`
    // answer it; a held key's repeat, where the terminal marks one, never does.
    if crate::code_mode_view::takes_permission_keys(model)
        && key.kind == KeyEventKind::Press
        && key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
        && let KeyCode::Char(ch) = key.code
        && let Some(decision) = crate::code_mode_view::permission_key(ch)
    {
        return Some(Msg::PermissionKey(decision));
    }
    if key.code == KeyCode::Esc && model.symbol_list_focused() && model.symbols.is_filtered() {
        return Some(Msg::SymbolFilter(SymbolFilterMsg::Clear));
    }
    // Repo View's history surfaces have keys of their own, before the global map.
    if let Some(msg) = crate::history_view::map_key(model, key) {
        return Some(msg);
    }
    if let Some(msg) = crate::branches_view::map_key(model, key) {
        return Some(msg);
    }
    // `1`–`4` pick a side panel tab, as many as the view shows.
    if model.overlay == Overlay::None
        && let KeyCode::Char(digit @ '1'..='4') = key.code
        && let Some(tab) = crate::state::InspectorTab::numbered(model.view(), digit)
    {
        return Some(Msg::ShowInspectorTab(tab));
    }
    // `\` switches between Review View and Repo View, as `gv` does.
    if model.overlay == Overlay::None && key.code == KeyCode::Char('\\') {
        return Some(Msg::ToggleWorkspaceView);
    }
    // The `g` chord's find keys: `g/` searches the repository, `gf` finds in the file,
    // `gr` the textual references of the symbol, `gF` filters the file tree.
    if model.overlay == Overlay::None && model.pending_g {
        match key.code {
            KeyCode::Char('/') => return Some(Msg::OpenRepoSearch),
            KeyCode::Char('f') => return Some(Msg::OpenFindInFile),
            KeyCode::Char('r') => return Some(Msg::OpenReferences),
            KeyCode::Char('F') => return Some(Msg::OpenTreeFilters),
            KeyCode::Char('?') => return Some(Msg::OpenAbout),
            _ => {}
        }
    }
    // `H` cycles the filter of the Comments tab, and means nothing while that tab is hidden.
    if key.code == KeyCode::Char('H')
        && key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
        && model.overlay == Overlay::None
        && model.inspector_open
        && model.inspector_tab == crate::state::InspectorTab::Comments
    {
        return Some(Msg::CycleCommentFilter);
    }
    map_key_event(key, &model.overlay, half_page)
}

/// Maps a raw `crossterm` key press into an MVU `Msg`.
pub fn map_key_event(key: KeyEvent, overlay: &Overlay, half_page: usize) -> Option<Msg> {
    // The two query settings of search and find: `Alt-r` regular expression, `Alt-c`
    // matching case.
    if key.modifiers.contains(KeyModifiers::ALT)
        && matches!(overlay, Overlay::RepositorySearch | Overlay::FindInFile)
    {
        return match key.code {
            KeyCode::Char('r') => Some(Msg::ToggleSearchRegex),
            KeyCode::Char('c') => Some(Msg::ToggleSearchCase),
            _ => None,
        };
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return match key.code {
            KeyCode::Char('c') => Some(Msg::Quit),
            KeyCode::Char('d') => Some(Msg::HalfPageDown(half_page)),
            KeyCode::Char('u') => Some(Msg::HalfPageUp(half_page)),
            KeyCode::Char(']') | KeyCode::Char('\x1d') => Some(Msg::GoToDefinition),
            KeyCode::Char('o') => Some(Msg::JumpBack),
            KeyCode::Char('i') => Some(Msg::JumpForward),
            // Next and previous result in the fuzzy jump, as in other palettes.
            KeyCode::Char('n') if matches!(overlay, Overlay::FuzzyJump { .. }) => {
                Some(Msg::MoveDown)
            }
            KeyCode::Char('p') if matches!(overlay, Overlay::FuzzyJump { .. }) => Some(Msg::MoveUp),
            KeyCode::Char('b') if matches!(overlay, Overlay::CommentComposer { .. }) => {
                Some(Msg::ComposerToggleBlocking)
            }
            _ => None,
        };
    }

    if matches!(overlay, Overlay::About) {
        return None;
    }

    // Text-entry overlays capture printable keys directly.
    match overlay {
        Overlay::About => {}
        Overlay::ThreadActionConfirm { .. } => {
            return match key.code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => Some(Msg::OverlayCancel),
                KeyCode::Enter | KeyCode::Char('y') => Some(Msg::OverlayConfirm),
                _ => None,
            };
        }
        // The question's text scrolls under its keys at a small terminal.
        Overlay::CodeModeTrust { .. } => {
            return match key.code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => Some(Msg::OverlayCancel),
                KeyCode::Enter | KeyCode::Char('y') => Some(Msg::OverlayConfirm),
                KeyCode::Down | KeyCode::Char('j') => Some(Msg::MoveDown),
                KeyCode::Up | KeyCode::Char('k') => Some(Msg::MoveUp),
                KeyCode::PageDown => Some(Msg::HalfPageDown(half_page * 2)),
                KeyCode::PageUp => Some(Msg::HalfPageUp(half_page * 2)),
                KeyCode::Home | KeyCode::Char('g') => Some(Msg::JumpTop),
                KeyCode::End | KeyCode::Char('G') => Some(Msg::JumpBottom),
                _ => None,
            };
        }
        Overlay::CommentComposer { .. }
        | Overlay::ThreadReply { .. }
        | Overlay::FuzzyJump { .. }
        | Overlay::PublishReview { .. }
        | Overlay::OpenPullRequest { .. }
        | Overlay::AssistantPrompt { .. } => {
            return match key.code {
                KeyCode::Esc => Some(Msg::OverlayCancel),
                KeyCode::Enter => Some(Msg::OverlayConfirm),
                KeyCode::Backspace => Some(Msg::OverlayBackspace),
                KeyCode::Tab => Some(Msg::OverlayTab),
                KeyCode::BackTab => Some(Msg::OverlayBackTab),
                KeyCode::Down => Some(Msg::MoveDown),
                KeyCode::Up => Some(Msg::MoveUp),
                KeyCode::Char(c) => Some(Msg::OverlayChar(c)),
                _ => None,
            };
        }
        Overlay::ModeSwitcher { .. } | Overlay::ThemePicker { .. } => {
            return match key.code {
                KeyCode::Esc | KeyCode::Char('q') => Some(Msg::OverlayCancel),
                KeyCode::Char('?') => Some(Msg::ToggleHelp),
                KeyCode::Enter => Some(Msg::OverlayConfirm),
                KeyCode::Down | KeyCode::Char('j') => Some(Msg::MoveDown),
                KeyCode::Up | KeyCode::Char('k') => Some(Msg::MoveUp),
                _ => None,
            };
        }
        Overlay::WorktreeSwitcher { .. } => {
            return match key.code {
                KeyCode::Esc | KeyCode::Char('q') => Some(Msg::OverlayCancel),
                KeyCode::Enter => Some(Msg::OverlayConfirm),
                KeyCode::Down | KeyCode::Char('j') => Some(Msg::MoveDown),
                KeyCode::Up | KeyCode::Char('k') => Some(Msg::MoveUp),
                KeyCode::Char('c') => Some(Msg::CompareWorktree),
                KeyCode::Char('y') => Some(Msg::CopyWorktreePath),
                _ => None,
            };
        }
        Overlay::SwitchReviewConfirm { .. } => {
            return match key.code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => Some(Msg::OverlayCancel),
                KeyCode::Enter => Some(Msg::OverlayConfirm),
                KeyCode::Char('y') => Some(Msg::DiscardReviewSwitch),
                KeyCode::Tab | KeyCode::Left | KeyCode::Right => Some(Msg::OverlayTab),
                _ => None,
            };
        }
        Overlay::Help { .. } => {
            return match key.code {
                KeyCode::Esc | KeyCode::Char('q') => Some(Msg::OverlayCancel),
                KeyCode::Char('?') => Some(Msg::ToggleHelp),
                KeyCode::Enter => Some(Msg::OverlayConfirm),
                KeyCode::Down | KeyCode::Char('j') => Some(Msg::MoveDown),
                KeyCode::Up | KeyCode::Char('k') => Some(Msg::MoveUp),
                KeyCode::PageDown => Some(Msg::HalfPageDown(half_page * 2)),
                KeyCode::PageUp => Some(Msg::HalfPageUp(half_page * 2)),
                KeyCode::Home | KeyCode::Char('g') => Some(Msg::JumpTop),
                KeyCode::End | KeyCode::Char('G') => Some(Msg::JumpBottom),
                _ => None,
            };
        }
        Overlay::CrashReport { .. } => return crate::crash_view::map_key(key, half_page),
        // Its keys depend on the panel's state: `map_key` routes them.
        Overlay::ReviewQueue => return None,
        Overlay::RepositorySearch | Overlay::FindInFile => {
            return match key.code {
                KeyCode::Esc => Some(Msg::OverlayCancel),
                KeyCode::Enter => Some(Msg::OverlayConfirm),
                KeyCode::Backspace => Some(Msg::OverlayBackspace),
                KeyCode::Tab => Some(Msg::OverlayTab),
                KeyCode::BackTab => Some(Msg::OverlayBackTab),
                KeyCode::Down => Some(Msg::MoveDown),
                KeyCode::Up => Some(Msg::MoveUp),
                KeyCode::Char(c) => Some(Msg::OverlayChar(c)),
                _ => None,
            };
        }
        Overlay::References => {
            return match key.code {
                KeyCode::Esc | KeyCode::Char('q') => Some(Msg::OverlayCancel),
                KeyCode::Enter => Some(Msg::OverlayConfirm),
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => Some(Msg::MoveDown),
                KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => Some(Msg::MoveUp),
                _ => None,
            };
        }
        Overlay::TreeFilters => {
            // The letters are the path filter's: the rows move with `Tab` and the arrows, and
            // the language with the left and right keys.
            return match key.code {
                KeyCode::Esc | KeyCode::Enter => Some(Msg::OverlayCancel),
                KeyCode::Down => Some(Msg::MoveDown),
                KeyCode::Up => Some(Msg::MoveUp),
                KeyCode::Left => Some(Msg::MoveLeft),
                KeyCode::Right => Some(Msg::MoveRight),
                KeyCode::Tab => Some(Msg::OverlayTab),
                KeyCode::BackTab => Some(Msg::OverlayBackTab),
                KeyCode::Backspace => Some(Msg::OverlayBackspace),
                KeyCode::Char(c) => Some(Msg::OverlayChar(c)),
                _ => None,
            };
        }
        Overlay::DefinitionPicker { .. } | Overlay::DefinitionPeek { .. } => {
            return match key.code {
                KeyCode::Esc | KeyCode::Char('q') => Some(Msg::OverlayCancel),
                KeyCode::Char('K') => Some(Msg::PeekDefinition),
                KeyCode::Char('e') => Some(Msg::OpenInEditor),
                KeyCode::Enter => Some(Msg::OverlayConfirm),
                KeyCode::Down | KeyCode::Char('j') => Some(Msg::MoveDown),
                KeyCode::Up | KeyCode::Char('k') => Some(Msg::MoveUp),
                _ => None,
            };
        }
        Overlay::Settings(st) => {
            if st.editing.is_some() || st.searching || st.confirm_remove.is_some() {
                return match key.code {
                    KeyCode::Esc => Some(Msg::OverlayCancel),
                    KeyCode::Enter => Some(Msg::OverlayConfirm),
                    KeyCode::Backspace => Some(Msg::OverlayBackspace),
                    // The query of a view has a list of what can be typed.
                    KeyCode::Tab if st.types_view_query() => Some(Msg::OverlayTab),
                    KeyCode::Down if st.types_view_query() => Some(Msg::MoveDown),
                    KeyCode::Up if st.types_view_query() => Some(Msg::MoveUp),
                    KeyCode::Char(c) => Some(Msg::OverlayChar(c)),
                    _ => None,
                };
            }
            return match key.code {
                KeyCode::Esc | KeyCode::Char('q') => Some(Msg::OverlayCancel),
                KeyCode::Char('/') => Some(Msg::SettingsStartSearch),
                KeyCode::Tab | KeyCode::Char('l') => Some(Msg::OverlayTab),
                KeyCode::BackTab | KeyCode::Char('h') => Some(Msg::OverlayBackTab),
                KeyCode::Down | KeyCode::Char('j') => Some(Msg::MoveDown),
                KeyCode::Up | KeyCode::Char('k') => Some(Msg::MoveUp),
                KeyCode::Left | KeyCode::Char('-') => Some(Msg::MoveLeft),
                KeyCode::Right | KeyCode::Char('+') | KeyCode::Char('=') => Some(Msg::MoveRight),
                KeyCode::Enter | KeyCode::Char(' ') => Some(Msg::OverlayConfirm),
                KeyCode::Char('s') => Some(Msg::SettingsSave),
                KeyCode::Char('R') => Some(Msg::SettingsResetDefaults),
                KeyCode::Char('d') | KeyCode::Delete => Some(Msg::SettingsResetField),
                KeyCode::Char('u') => Some(Msg::SettingsRevertField),
                KeyCode::Char('D') => Some(Msg::SettingsResetSection),
                KeyCode::Char('K') => Some(Msg::SettingsMoveItemUp),
                KeyCode::Char('J') => Some(Msg::SettingsMoveItemDown),
                KeyCode::Char('b') => Some(Msg::SettingsToggleBlocking),
                _ => None,
            };
        }
        Overlay::None => {}
    }

    match key.code {
        KeyCode::Char('q') => Some(Msg::Quit),
        KeyCode::Char('j') | KeyCode::Down => Some(Msg::MoveDown),
        KeyCode::Char('k') | KeyCode::Up => Some(Msg::MoveUp),
        KeyCode::Char('h') | KeyCode::Left => Some(Msg::MoveLeft),
        KeyCode::Char('l') | KeyCode::Right => Some(Msg::MoveRight),
        KeyCode::Char('g') => Some(Msg::PressG),
        KeyCode::Char('d') => Some(Msg::PressD),
        KeyCode::Home => Some(Msg::JumpTop),
        KeyCode::Char('G') | KeyCode::End => Some(Msg::JumpBottom),
        KeyCode::Char('K') => Some(Msg::PeekDefinition),
        KeyCode::Char('\x1d') => Some(Msg::GoToDefinition),
        KeyCode::PageDown => Some(Msg::HalfPageDown(half_page * 2)),
        KeyCode::PageUp => Some(Msg::HalfPageUp(half_page * 2)),
        KeyCode::Char('n') => Some(Msg::NextHunk),
        KeyCode::Char('p') => Some(Msg::PrevHunk),
        KeyCode::Char('B') => Some(Msg::Blame(crate::blame_view::BlameMsg::Toggle)),
        KeyCode::Tab => Some(Msg::NextPane),
        KeyCode::BackTab => Some(Msg::PrevPane),
        KeyCode::Enter | KeyCode::Char(' ') => Some(Msg::SelectOrActivate),
        KeyCode::Char('v') => Some(Msg::ToggleFileReviewed),
        KeyCode::Char('V') => Some(Msg::CycleFileStatus),
        KeyCode::Char('x') => Some(Msg::ToggleHunkReviewed),
        KeyCode::Char('X') => Some(Msg::FlagHunk),
        KeyCode::Char('s') => Some(Msg::CycleDiffLayout),
        KeyCode::Char('w') => Some(Msg::ToggleIgnoreWhitespace),
        KeyCode::Char('W') => Some(Msg::ToggleSoftWrap),
        KeyCode::Char('E') => Some(Msg::ExpandContext20),
        KeyCode::Char('F') => Some(Msg::ToggleFullFileContext),
        KeyCode::Char('L') => Some(Msg::ForceLoadLargeFile),
        KeyCode::Char('t') => Some(Msg::CycleNavMode),
        KeyCode::Char('a') => Some(Msg::ToggleNavScope),
        KeyCode::Char('O') => Some(Msg::ToggleDiffSource),
        KeyCode::Char('D') => Some(Msg::OpenReviewAtLine),
        KeyCode::Char('M') => Some(Msg::TogglePreview),
        KeyCode::Char('I') => Some(Msg::CycleImageCompare),
        KeyCode::Char('<') => Some(Msg::ShowImageSide(PictureSide::Old)),
        KeyCode::Char('>') => Some(Msg::ShowImageSide(PictureSide::New)),
        KeyCode::Char('T') => Some(Msg::OpenThemePicker),
        KeyCode::Char(',') => Some(Msg::OpenSettings),
        KeyCode::Char('u') => Some(Msg::ToggleFilterUnreviewed),
        KeyCode::Char('f') => Some(Msg::ToggleFilterFlagged),
        KeyCode::Char('b') | KeyCode::Char('[') => Some(Msg::ToggleNavPane),
        KeyCode::Char('i') => Some(Msg::ToggleInspector),
        KeyCode::Char(']') => Some(Msg::ToggleInspectorTab),
        KeyCode::Char('c') => Some(Msg::OpenCommentComposer),
        KeyCode::Char('m') => Some(Msg::OpenModeSwitcher),
        KeyCode::Char('/') => Some(Msg::OpenFuzzyJump),
        KeyCode::Char('?') => Some(Msg::ToggleHelp),
        KeyCode::Char(crate::crash_view::OPEN_KEY) => Some(Msg::OpenCrashReport),
        KeyCode::Char('e') => Some(Msg::OpenInEditor),
        KeyCode::Char('r') => Some(Msg::RequestReload),
        KeyCode::Char('S') => Some(Msg::SyncExternal),
        KeyCode::Char('P') => Some(Msg::OpenPublishReview),
        KeyCode::Char('#') => Some(Msg::OpenPullRequestPrompt),
        KeyCode::Char('Q') => Some(Msg::OpenReviewQueue),
        KeyCode::Char('N') => Some(Msg::NextInReviewQueue),
        KeyCode::Char('A') => Some(Msg::OpenAssistantPrompt),
        KeyCode::Char('C') => Some(Msg::AssistantClear),
        KeyCode::Esc => Some(Msg::AssistantCancel),
        KeyCode::Char('R') => Some(Msg::ResolveSelectedComment),
        KeyCode::Char('o') => Some(Msg::ReopenSelectedComment),
        KeyCode::Char('U') => Some(Msg::EditSelectedComment),
        KeyCode::Char('z') => Some(Msg::ToggleCommentFold),
        KeyCode::Char('y') => Some(Msg::CopyLink),
        KeyCode::Char('*') => Some(Msg::PinIssue),
        KeyCode::Char('-') => Some(Msg::ClearIssue),
        _ => None,
    }
}

/// What a turn of the assistant is started with, in either mode.
fn turn_launch(model: &AppModel, workspace: &ReviewWorkspace, message: ChatMessage) -> TurnLaunch {
    let exe = std::env::current_exe().unwrap_or_else(|_| "glintdiff".into());
    TurnLaunch {
        repo_path: workspace.context.workdir.clone(),
        cli_base: model.cli_base.clone(),
        target: model.target.clone(),
        config: model.config.assistant.clone(),
        settings: ToolSettings::of(&model.config),
        mcp_command: mcp_server_command(
            &exe,
            &workspace.context.workdir,
            model.cli_base.as_deref(),
            &model.target,
            "mcp",
        ),
        user_message: message,
    }
}

/// Re-reads pending draft comments (agents may add them through the assistant or MCP).
fn refresh_proposals(model: &mut AppModel, workspace: &ReviewWorkspace) {
    if let Ok(proposals) = workspace
        .store
        .list_comment_proposals(model.session_id, true)
    {
        model.set_assistant_proposals(proposals);
    }
}

/// Opens an http(s) URL in the system browser without waiting for it.
fn open_in_browser(url: &str) -> io::Result<()> {
    let (program, args) = glintdiff_core::references::open_url_command(url)
        .ok_or_else(|| io::Error::other("not an http(s) link"))?;
    Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

fn request_reload(model: &mut AppModel, worker: &WorkerHandle) {
    model.reload_seq += 1;
    worker.send(WorkerReq::Reload {
        seq: model.reload_seq,
        cli_base: model.cli_base.clone(),
        target: model.target.clone(),
    });
}

/// Has the worker read the links of the review again, with the patterns the settings have.
fn use_issue_links(model: &AppModel, worker: &WorkerHandle) {
    worker.send(WorkerReq::UseIssueLinks {
        config: Box::new(model.config.issue_links.clone()),
    });
}

#[allow(clippy::too_many_arguments)]
fn execute_effects(
    effects: Vec<Effect>,
    model: &mut AppModel,
    workspace: &mut ReviewWorkspace,
    worker: &WorkerHandle,
    watcher: Option<&DirtyWatcher>,
    assistant: &mut AssistantRunners,
    queue_runs: &mut QueueRuns,
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
) -> Result<Flow> {
    for effect in effects {
        match effect {
            Effect::Quit => return Ok(Flow::Quit),
            Effect::OpenPullRequest {
                reference,
                repository,
            } => {
                let repository = repository.unwrap_or_else(|| workspace.context.workdir.clone());
                worker.open_pull_request(&repository, reference, &model.config);
            }
            Effect::CancelOpenPullRequest => worker.cancel_pull_request(),
            Effect::ListWorktrees { seq } => worker.send(WorkerReq::ListWorktrees { seq }),
            Effect::StartSearch { seq, request } => worker.start_search(
                workspace.git.clone(),
                workspace.context.clone(),
                model.repo_target(),
                DiffSide::New,
                request,
                seq,
            ),
            Effect::CancelSearch => worker.cancel_search(),
            Effect::SwitchReview {
                target,
                notice,
                repository,
                file,
            } => {
                return Ok(Flow::Switch {
                    target,
                    notice,
                    repository,
                    file,
                });
            }
            Effect::StartQueueRun(request) => {
                let known = known_repositories(
                    Some(&workspace.context.workdir),
                    &model.config,
                    &model.config_paths,
                );
                queue_runs.start(request, &model.config, known);
            }
            Effect::StartQueueLocal(request) => {
                let known = known_repositories(
                    Some(&workspace.context.workdir),
                    &model.config,
                    &model.config_paths,
                );
                queue_runs.start_local(request, &model.config, known);
            }
            Effect::FindQueueRepository(key) => {
                let known = known_repositories(
                    Some(&workspace.context.workdir),
                    &model.config,
                    &model.config_paths,
                );
                queue_runs.find(key, &model.config, known);
            }
            Effect::StopQueueRuns => queue_runs.stop(),
            Effect::ReadQueueDetail(request) => queue_runs.read_detail(request, &model.config),
            Effect::TurnQueueOn => {
                queue_runs.write(WriteJob::TurnQueueOn, &model.config_paths);
            }
            Effect::SaveQueueView(form) => {
                queue_runs.write(WriteJob::SaveView(form), &model.config_paths);
            }
            Effect::SaveQueueSnapshot => {
                if let Some(error) = save_snapshot(
                    &mut model.queue.queue,
                    model.queue.clock.now(),
                    &model.config_paths,
                ) {
                    model.status_message = Some(error);
                }
            }
            Effect::SaveQueueSnoozes => {
                if let Some(error) = save_snoozes(
                    &mut model.queue.queue,
                    model.queue.clock.now(),
                    &model.config_paths,
                ) {
                    model.status_message = Some(error);
                }
            }
            Effect::RequestReload => {
                if let Some(w) = watcher {
                    w.clear();
                }
                refresh_proposals(model, workspace);
                worker.send(WorkerReq::Reload {
                    seq: model.reload_seq,
                    cli_base: model.cli_base.clone(),
                    target: model.target.clone(),
                });
            }
            Effect::RequestStats { seq, stats } => {
                worker.send(WorkerReq::CompleteStats { seq, stats });
            }
            Effect::RequestRepoFiles { seq, target } => {
                worker.send(WorkerReq::ListRepoFiles { seq, target });
            }
            Effect::ListRefs { seq } => worker.send(WorkerReq::ListRefs { seq }),
            Effect::AheadBehind { seq, tips } => {
                worker.send(WorkerReq::AheadBehind { seq, tips });
            }
            Effect::RequestCommitLog { seq, query, append } => {
                worker.send(WorkerReq::LoadCommitLog {
                    seq,
                    query: Box::new(query),
                    append,
                    rev: None,
                    links: Box::new(model.external.links.clone()),
                });
            }
            Effect::RequestCommitDetail { seq, rev } => {
                worker.send(WorkerReq::LoadCommitDetail {
                    seq,
                    rev,
                    links: Box::new(model.external.links.clone()),
                });
            }
            Effect::RequestFileHistory {
                seq,
                path,
                cursor,
                append,
            } => {
                worker.send(WorkerReq::LoadFileHistory {
                    seq,
                    path,
                    cursor,
                    append,
                    rev: None,
                    links: Box::new(model.external.links.clone()),
                });
            }
            Effect::RequestFileDossier { seq, path } => {
                worker.send(WorkerReq::LoadFileDossier {
                    seq,
                    path,
                    rev: None,
                    links: Box::new(model.external.links.clone()),
                });
            }
            Effect::RequestLoadSource {
                path,
                allow_large,
                rev,
            } => {
                let shown = model.version_to_keep(&path);
                worker.send(WorkerReq::LoadSource {
                    seq: model.file_seq,
                    shown,
                    changed: model.changed_row(&path).map(Box::new),
                    gutter: model.view() == WorkspaceView::Repo,
                    path,
                    target: model.repo_target(),
                    allow_large,
                    rev,
                    diff_opts: model.diff_opts.clone(),
                });
            }
            Effect::RequestBlame {
                seq,
                request,
                context,
                target,
            } => {
                let job = glintdiff_core::blame::BlameJob {
                    seq,
                    git: workspace.git.clone(),
                    context: *context,
                    target,
                    request,
                    now: chrono::Utc::now().timestamp(),
                };
                // One blame thread for the whole app: it keeps the newest request and reads
                // one at a time, so a reader who steps through files starts no second one.
                model
                    .blame
                    .run
                    .get_or_insert_with(|| glintdiff_core::blame::BlameRun::start(None))
                    .request(job);
            }
            Effect::RequestLoadFile { stat, allow_large } => {
                worker.send(WorkerReq::LoadFile {
                    seq: model.file_seq,
                    shown: model.version_to_keep(&stat.path),
                    stat: Box::new(stat),
                    target: model.target.clone(),
                    diff_opts: model.diff_opts.clone(),
                    allow_large,
                });
            }
            Effect::CompareShown { agent } => {
                if let Some(shown) = model.shown_version() {
                    worker.send(WorkerReq::CompareShown {
                        seq: model.file_seq,
                        target: model.repo_target(),
                        shown,
                        agent,
                    });
                }
            }
            Effect::PersistFileStatus { stat, status } => {
                // Asked for the file on screen: its row, diff and text are of one version.
                let Some(change) = model
                    .shown_change()
                    .filter(|change| change.stat.path == stat.path)
                else {
                    continue;
                };
                match workspace.mark_shown_file(&change, status) {
                    Err(e) => model.status_message = Some(format!("Save failed: {e}")),
                    Ok(outcome) => {
                        model.say_mark_outcome(&stat.path, status, outcome);
                        model.reload_seq += 1;
                        worker.send(WorkerReq::Reload {
                            seq: model.reload_seq,
                            cli_base: model.cli_base.clone(),
                            target: model.target.clone(),
                        });
                    }
                }
            }
            Effect::PersistHunkStatus {
                stat,
                hunk_index,
                status,
            } => {
                if let Some(focused) = model.focused.as_ref().filter(|f| f.stat.path == stat.path) {
                    match workspace.mark_shown_hunk(&focused.change(), hunk_index, status) {
                        Err(e) => model.status_message = Some(format!("Save hunk failed: {e}")),
                        Ok(outcome) => {
                            model.say_mark_outcome(&stat.path, status, outcome);
                            model.reload_seq += 1;
                            worker.send(WorkerReq::Reload {
                                seq: model.reload_seq,
                                cli_base: model.cli_base.clone(),
                                target: model.target.clone(),
                            });
                        }
                    }
                }
            }
            Effect::PersistNewComment { comment } => {
                if let Err(e) = workspace.store.add_comment(&comment) {
                    model.status_message = Some(format!("Comment failed: {e}"));
                } else {
                    model.status_message = Some("Saved review comment.".to_string());
                    model.reload_seq += 1;
                    worker.send(WorkerReq::Reload {
                        seq: model.reload_seq,
                        cli_base: model.cli_base.clone(),
                        target: model.target.clone(),
                    });
                }
            }
            Effect::PersistCommentEdit { comment_id, edit } => {
                let outcome = workspace.store.edit_comment(comment_id, &edit);
                if outcome.is_ok() {
                    model.close_comment_editor(comment_id);
                }
                match outcome {
                    Err(e) => model.status_message = Some(format!("Edit failed: {e}")),
                    Ok(EditOutcome::Unchanged) => {
                        model.status_message = Some("Comment unchanged.".to_string());
                    }
                    Ok(EditOutcome::Edited) => {
                        model.status_message = Some("Saved the edited comment.".to_string());
                        model.reload_seq += 1;
                        worker.send(WorkerReq::Reload {
                            seq: model.reload_seq,
                            cli_base: model.cli_base.clone(),
                            target: model.target.clone(),
                        });
                    }
                }
            }
            Effect::StoreCommentFold {
                comment_id,
                collapsed,
            } => {
                // The rows show it already; a fold that is not stored is only lost on the
                // next reload.
                if let Err(e) = workspace.store.set_comment_collapsed(comment_id, collapsed) {
                    model.status_message = Some(format!("Could not store the fold: {e}"));
                }
            }
            Effect::ResolveComment { comment_id } => {
                let _ = workspace.store.resolve_comment_by_human(comment_id);
                model.reload_seq += 1;
                worker.send(WorkerReq::Reload {
                    seq: model.reload_seq,
                    cli_base: model.cli_base.clone(),
                    target: model.target.clone(),
                });
            }
            Effect::ReopenComment { comment_id } => {
                let _ = workspace.store.reopen_comment(comment_id);
                model.reload_seq += 1;
                worker.send(WorkerReq::Reload {
                    seq: model.reload_seq,
                    cli_base: model.cli_base.clone(),
                    target: model.target.clone(),
                });
            }
            Effect::OpenInEditor { path, line } => {
                let (cmd, args) = model.config.editor_command(&path, line);
                // The editor has the terminal while it runs: a panic meanwhile leaves it be.
                TERMINAL_HELD.store(false, Ordering::SeqCst);
                // The editor gets the mouse too; the event loop takes it back if it should.
                release_mouse(terminal.backend_mut());
                let _ = execute!(terminal.backend_mut(), DisableFocusChange);
                let _ = disable_raw_mode();
                let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
                let status = Command::new(&cmd).args(&args).status();
                let _ = execute!(terminal.backend_mut(), EnterAlternateScreen);
                let _ = execute!(terminal.backend_mut(), EnableFocusChange);
                let _ = enable_raw_mode();
                TERMINAL_HELD.store(true, Ordering::SeqCst);
                let _ = terminal.clear();
                // The cleared screen holds no images and no hyperlinks any more.
                model.preview.drawn.clear();
                model.preview.kitty_uploaded.clear();
                model.links.forget_drawn();
                match status {
                    Ok(s) if s.success() => {
                        model.status_message =
                            Some(format!("Returned from {cmd} ({}:{line})", path.display()));
                    }
                    Ok(s) => {
                        model.status_message = Some(format!("Editor {cmd} exited with {s}"));
                    }
                    Err(e) => {
                        model.status_message = Some(format!("Failed to launch {cmd}: {e}"));
                    }
                }
            }
            Effect::SyncExternal => {
                worker.send(WorkerReq::SyncExternal {
                    config: Box::new(model.config.clone()),
                });
            }
            Effect::ActOnThread { thread_id, action } => {
                worker.send(WorkerReq::ThreadAction {
                    config: Box::new(model.config.clone()),
                    thread_id,
                    action,
                });
            }
            Effect::PublishPrReview { request } => {
                worker.send(WorkerReq::PublishReview {
                    config: Box::new(model.config.clone()),
                    request: Box::new(request),
                });
            }
            Effect::ResolveDefinition {
                seq,
                line,
                col,
                side,
                peek_only,
            } => {
                if let Some(document) = model.nav_target() {
                    let changed_stats: Vec<_> =
                        model.entries.iter().map(|e| e.stat.clone()).collect();
                    worker.send(WorkerReq::ResolveDefinition {
                        seq,
                        document,
                        changed_stats,
                        target: model.repo_target(),
                        line,
                        col,
                        side,
                        peek_only,
                    });
                }
            }
            Effect::LoadPeekSnippet { seq, target } => {
                if let Some(document) = model.nav_target() {
                    worker.send(WorkerReq::LoadPeekSnippet {
                        seq,
                        document,
                        target_mode: model.repo_target(),
                        definition: target,
                    });
                }
            }
            Effect::AssistantSend { message } => {
                let launch = turn_launch(model, workspace, *message);
                if let Err(e) = assistant.start(AssistantMode::ReviewReadOnly, launch, None) {
                    let _ = update(model, Msg::AssistantFinished(Err(e)));
                }
            }
            Effect::CodeSend { message } => {
                let launch = turn_launch(model, workspace, *message);
                let code = CodeLaunch {
                    browse: model.browse_ref().cloned(),
                    trust_file: model
                        .config_paths
                        .code_mode_trust_file()
                        .map(Path::to_path_buf),
                };
                if let Err(e) = assistant.start(AssistantMode::Code, launch, Some(code)) {
                    let _ = update(model, Msg::CodeFinished(Err(e)));
                }
            }
            Effect::AssistantCancel => assistant.cancel(),
            Effect::AssistantClear => {
                assistant.ask.clear(&workspace.store, model.session_id);
            }
            Effect::CodeClear => {
                assistant.code.clear(&workspace.store, model.session_id);
            }
            Effect::CheckCodeMode => {
                // Decided from what was read of the disk off this thread; while it is still
                // being read, the answer decides when it comes.
                crate::code_mode_view::keep_disk(model);
                if let Some(msg) = crate::code_mode_view::check_now(model) {
                    let more = update(model, msg);
                    let flow = execute_effects(
                        more, model, workspace, worker, watcher, assistant, queue_runs, terminal,
                    )?;
                    if !matches!(flow, Flow::Continue) {
                        return Ok(flow);
                    }
                }
            }
            Effect::TrustWorktree { workdir } => {
                let Some(file) = model
                    .config_paths
                    .code_mode_trust_file()
                    .map(Path::to_path_buf)
                else {
                    model.status_message = Some(
                        "There is no state directory to keep the trust in, so Code Mode stays off."
                            .to_string(),
                    );
                    continue;
                };
                // Recorded on a thread of its own, which reads the facts again; the answer
                // starts Code Mode ([`Msg::CodeModeDiskAnswered`]).
                model
                    .code_disk
                    .trust(&workdir, &file, chrono::Utc::now(), || {});
                model.code_wanted = true;
            }
            Effect::LeaveCodeMode => assistant.leave_code_mode(),
            Effect::RespondPermission { id, decision } => {
                if !assistant.respond_permission(id, decision) {
                    model.status_message =
                        Some("That request is no longer waiting for an answer.".to_string());
                }
            }
            Effect::AcceptProposal { id } => {
                match workspace.store.accept_comment_proposal(id) {
                    Ok(_) => {
                        model.status_message =
                            Some("Saved the draft as a local review comment.".to_string());
                        request_reload(model, worker);
                    }
                    Err(e) => model.status_message = Some(format!("Accept failed: {e}")),
                }
                refresh_proposals(model, workspace);
            }
            Effect::DismissProposal { id } => {
                match workspace.store.dismiss_comment_proposal(id) {
                    Ok(()) => model.status_message = Some("Dismissed the draft.".to_string()),
                    Err(e) => model.status_message = Some(format!("Dismiss failed: {e}")),
                }
                refresh_proposals(model, workspace);
            }
            Effect::FetchLinkCard(target) => {
                let setup =
                    workspace.link_fetch_setup(&model.config, model.external.links.github());
                model
                    .link_card
                    .fetches
                    .push(glintdiff_core::link_preview::LinkCardFetch::start(
                        target,
                        setup,
                        || {},
                    ));
            }
            Effect::OpenUrl(url) => {
                model.status_message = Some(match open_in_browser(&url) {
                    Ok(()) => format!("Opened {url}"),
                    Err(e) => format!("Could not open {url}: {e}"),
                });
            }
            Effect::CopyAboutDiagnostics(text) => {
                let _ = io::Write::write_all(terminal.backend_mut(), osc52_copy(&text).as_bytes())
                    .and_then(|()| io::Write::flush(terminal.backend_mut()));
            }
            Effect::CopyCrashReport(text) => {
                let written =
                    io::Write::write_all(terminal.backend_mut(), osc52_copy(&text).as_bytes())
                        .and_then(|()| io::Write::flush(terminal.backend_mut()));
                model.status_message = Some(match written {
                    Ok(()) => glintdiff_core::crash::COPIED_MESSAGE.to_string(),
                    Err(e) => format!("Could not copy the crash report: {e}"),
                });
            }
            Effect::OpenCrashIssue(url) => {
                model.status_message = Some(match open_in_browser(&url) {
                    Ok(()) => glintdiff_core::crash::OPENED_MESSAGE.to_string(),
                    Err(e) => format!("Could not open the browser: {e}"),
                });
            }
            Effect::MarkCrashReportsRead(paths) => {
                for path in paths {
                    let _ = glintdiff_core::crash::mark_read(&path);
                }
            }
            Effect::CopyText(text) => {
                // OSC 52: the terminal puts the text on the system clipboard.
                let written =
                    io::Write::write_all(terminal.backend_mut(), osc52_copy(&text).as_bytes())
                        .and_then(|()| io::Write::flush(terminal.backend_mut()));
                model.status_message = Some(match written {
                    Ok(()) => format!("Copied {text}"),
                    Err(e) => format!("Could not copy {text}: {e}"),
                });
            }
            Effect::SetIssuePin(pin) => {
                match workspace.store.set_issue_pin(model.session_id, &pin) {
                    Ok(()) => request_reload(model, worker),
                    Err(e) => {
                        model.status_message = Some(format!("Could not save the issue: {e}"));
                    }
                }
            }
            Effect::LoadPatterns => model.load_patterns(workspace),
            Effect::LoadTrusted { opening } => {
                let workdir = Some(model.context.workdir.as_path());
                if opening {
                    model.trusted.open(&model.config_paths, workdir, || {});
                } else {
                    model.trusted.refresh(&model.config_paths, workdir, || {});
                }
                crate::code_mode_view::show_trusted(model);
            }
            Effect::StopTrusting { path } => {
                let workdir = Some(model.context.workdir.as_path());
                model
                    .trusted
                    .stop_trusting(&model.config_paths, workdir, &path, || {});
                crate::code_mode_view::show_trusted(model);
            }
            Effect::ApplyPatternChange(change) => {
                // The links and the primary issue come from the patterns.
                if model.commit_pattern_change(&workspace.store, &change) {
                    use_issue_links(model, worker);
                }
            }
            Effect::UseIssueLinks => use_issue_links(model, worker),
            Effect::CheckForUpdates { seq, channel } => {
                start_update_check(model, queue_runs, seq, channel);
            }
            Effect::SaveConfig(draft) => {
                queue_runs.write(model.settings_write(draft), &model.config_paths);
            }
        }
    }
    Ok(Flow::Continue)
}
