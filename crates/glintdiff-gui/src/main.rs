//! `glintdiff-gui` — native GPU-rendered desktop branch review app using Anomaly Rune.
//!
//! Usage:
//!   glintdiff-gui [--repo <PATH>] [--base <REF>] [--mode <MODE>] [--commit <REV>] [--pr <PR>] [--theme <THEME>] [--renderer <auto|gpu|cpu>] [--mcp] [RUNE_FLAGS...]
//!
//! `--repo`, `--base`, `--mode`, `--commit`, `--pr` and `--theme` are shared with `glintdiff`.
//!
//! Headless snapshot examples (only in a build with `--features tooling`):
//!   glintdiff-gui --repo . --snap diff.png --scene diff --theme dark --size 1320x820 --scale 2
//!   glintdiff-gui --repo . --snap overview.png --scene overview --theme light --size 1320x820 --scale 2
#![forbid(unsafe_code)]

use std::sync::atomic::AtomicBool;

use glintdiff_core::assistant::ToolSettings;
use glintdiff_core::cli_args::ReviewSelection;
use glintdiff_core::config::{AppConfig, Renderer};
use glintdiff_core::config_paths::ConfigPaths;
use glintdiff_core::crash;
use glintdiff_core::pull_request::open_pull_request;
use glintdiff_core::theme::ThemeRegistry;
use glintdiff_gui::cli::{self, Invocation};
use glintdiff_gui::renderer::RendererChoice;
use glintdiff_gui::repository_ui::{FileMenu, menu_items};
use glintdiff_gui::{
    AppState, GuiConfig, RELEASE_GPU_AFTER, TEXT_DRAG, app_spec, code_mode_ui, login_env,
    nav_modifiers, quit_ui,
};
use rune::{App, Titlebar};

/// What the command line asks for.
struct Args {
    cfg: GuiConfig,
    /// Whether `--repo` named the repository.
    repo_given: bool,
    rune_args: Vec<String>,
    /// Serve MCP instead of opening a window.
    mcp: bool,
    /// `--renderer`.
    renderer: Option<Renderer>,
}

/// Reads the command line into the startup config, whether `--repo` named the repository, the
/// flags for Rune, whether to serve MCP and the renderer asked for.
/// Prints the message and exits on `--help`, `--version` and invalid input.
fn parse_args() -> Args {
    let Invocation {
        selection,
        mcp,
        renderer,
        mut rune_args,
    } = cli::parse(std::env::args_os().skip(1)).unwrap_or_else(|err| err.exit());

    let repo_given = selection.repo.is_some();
    let repo_path = selection.repo_path();
    let part = selection.range_part();
    // Naming every field makes a switch added to the shared definition a compile error here
    // until this app uses it.
    let ReviewSelection {
        repo: _,
        base,
        target,
        pr,
        theme,
        view,
    } = selection;

    // Forward binary dark/light polarity to Rune so headless `--snap` and window chrome match
    // the requested preset or custom theme. It goes first so it stays ahead of a bare `--`.
    if let Some(theme) = theme.as_deref()
        && !theme.eq_ignore_ascii_case("auto")
    {
        let app_cfg = AppConfig::load_default().unwrap_or_default();
        let reg = ThemeRegistry::load_default(&app_cfg);
        let res = reg.resolve(theme, true, app_cfg.ui.theme_overrides.as_ref());
        let polarity = res.theme.appearance.label().to_string();
        rune_args.splice(0..0, ["--theme".to_string(), polarity]);
    }

    let mut cfg = GuiConfig {
        repo_path,
        cli_base: base,
        target,
        cli_theme: theme,
        open_pr: None,
        view,
    };
    // `--pr`: a window opens at once and fetches the pull request in the background, where the
    // fetch is shown and can be stopped. With no window to show it in (the MCP server, a
    // headless render) it is fetched here, before anything else runs.
    if let Some(reference) = pr {
        if mcp || is_headless_invocation(&rune_args) {
            // The MCP server has no window to say it in: like `glintdiff`, a run that reads
            // the settings from where macOS kept them before says so on stderr. A headless
            // render says it when its state is built, in `main`.
            let paths = ConfigPaths::resolve();
            if mcp && let Some(notice) = paths.moved_notice() {
                eprintln!("note: {notice}");
            }
            let app_cfg = paths.load().unwrap_or_default();
            eprintln!("Fetching pull request {reference}...");
            match open_pull_request(
                &cfg.repo_path,
                &reference,
                &app_cfg,
                &AtomicBool::new(false),
            ) {
                Ok(opened) => {
                    eprintln!("{}", opened.summary());
                    cfg.target = opened.target.with_part(part);
                }
                Err(e) => {
                    eprintln!("glintdiff-gui: {e}");
                    std::process::exit(1);
                }
            }
        } else {
            cfg.open_pr = Some(reference);
        }
    }
    Args {
        cfg,
        repo_given,
        rune_args,
        mcp,
        renderer,
    }
}

fn empty_init() -> AppState {
    unreachable!("App::init supplies the configured AppState")
}

fn is_headless_invocation(args: &[String]) -> bool {
    args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--snap"
                | "--scene"
                | "--tree"
                | "--trace"
                | "--frames"
                | "--strip"
                | "--first-pixels"
                | "--list-scenes"
                | "--list-windows"
                | "--html"
        )
    })
}

fn main() {
    // Intercept `--apply-update` (and Linux `--install-linux` / `--uninstall-linux`) before any
    // window, login-shell adoption, or repository state runs.
    glintdiff_gui::updates_ui::run_if_asked_early();

    let Args {
        cfg,
        repo_given,
        rune_args,
        mcp: mcp_server,
        renderer,
    } = parse_args();
    let headless = is_headless_invocation(&rune_args);
    // A panic from here on leaves a report the next start offers. A headless render is a
    // developer's tool and the MCP server speaks to an agent on stderr; neither keeps one. The
    // settings' environment may still change below (`login_env`), but when it does the
    // process starts over and comes through here again.
    if !headless && !mcp_server {
        crash::install(
            glintdiff_gui::crash_ui::CRASH_APP,
            ConfigPaths::resolve()
                .crash_dir()
                .map(std::path::Path::to_path_buf),
            None,
        );
        crash::note_repository_path(&cfg.repo_path);
    }
    if mcp_server {
        // Headless: serve the review tools over stdio and never open a window.
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let config = ConfigPaths::resolve().load().unwrap_or_default();
        let (labels, warnings) = config.comments.label_set();
        for warning in warnings {
            eprintln!("warning: {warning}");
        }
        if let Err(e) = glintdiff_mcp::run_stdio_server(
            &cfg.repo_path,
            cfg.cli_base.as_deref(),
            &cfg.target,
            &ToolSettings {
                labels,
                links: config.issue_links,
            },
            std::io::BufReader::new(stdin.lock()),
            stdout.lock(),
        ) {
            eprintln!("glintdiff-gui --mcp: {e}");
            std::process::exit(1);
        }
        return;
    }
    // Started from Finder or an application menu, the app first takes on the login shell's
    // environment, before the window opens, a process is started or a secret is resolved. When
    // that works the process starts over with it and never gets past this line; a start from a
    // terminal goes straight on.
    //
    // Where the configuration lives depends on that environment (`XDG_CONFIG_HOME`,
    // `GLINTDIFF_CONFIG`), so the settings the window runs with are read after this point, in
    // `init` below. `parse_args` above reads them once before it, for the polarity of a
    // `--theme`: when the process starts over, that is read again with the adopted environment,
    // and when it does not, the environment is the one it was read with.
    let environment_notice = if headless {
        None
    } else {
        login_env::adopt_for_window()
    };
    // How the window draws is chosen before it opens, from `RUNE_CPU_FIRST`, `--renderer` and
    // `[ui] renderer` in that order. The settings are read for it here, after the environment
    // above has been taken on, because that can change where they live. A headless render
    // draws as it always has: Rune ignores the choice there, so none is made.
    let renderer = (!headless).then(|| {
        let setting = ConfigPaths::resolve()
            .load()
            .map(|config| config.ui.renderer())
            .unwrap_or_default();
        RendererChoice::for_process(renderer, setting)
    });
    let mut app = App::new(app_spec(empty_init))
        .titlebar(Titlebar::new(40.0))
        .text_drag_and_drop(TEXT_DRAG)
        .release_gpu_when_minimized(RELEASE_GPU_AFTER);
    if let Some(choice) = &renderer {
        app = app.cpu_first(choice.cpu_first);
    }
    for item in menu_items(&FileMenu::default()) {
        app = app.menu_item(item);
    }
    let menu_handle = app.handle();
    app.init(move || {
        // In a window, repository work is answered in the background from the start: the
        // first frame is drawn before the change list has arrived. A headless render
        // waits for each answer, so it shows the result.
        //
        // A start that still reads the settings from where macOS kept them before says so:
        // a window in its status bar, a headless render on stderr, so that its picture is
        // the same wherever the settings are kept.
        let mut state = if headless {
            let mut state = AppState::from_config(cfg, false);
            // The times of comments read against a fixed clock, so a picture does not depend
            // on when or where it is drawn.
            state.clock = glintdiff_core::comment_time::sample_clock();
            if let Some(notice) = state.config_paths.moved_notice() {
                eprintln!("note: {notice}");
            }
            state
        } else {
            AppState::from_config_in_background(cfg, true).with_moved_settings_notice()
        }
        .with_startup_notice(environment_notice);
        if let Some(choice) = renderer {
            state = state.with_renderer(choice);
        }
        // Started from Finder or an application menu there is no repository to be in.
        if !repo_given {
            state = state.without_repo_argument();
        }
        // Only a real window remembers repositories, wires the desktop updater, and updates the
        // native menu bar.
        if !headless {
            state = state
                .with_window_layout()
                .with_recent_repositories()
                .with_review_queue()
                .with_crash_check()
                .with_desktop_updater(menu_handle.clone());
            let handle = menu_handle.clone();
            state.set_menu_hook(Box::new(move |items| {
                let _ = handle.set_menu(items);
            }));
        }
        state
    })
    // Ask before quitting or closing the last window when unsaved drafts or active assistant
    // work would be lost; never block OS logout/shutdown (`QuitReason::SessionEnd`).
    .on_quit_request_with_reason(quit_ui::on_quit_request)
    // Quitting normally: cancel any active assistant task, finish the writes of the settings and
    // clear the reports of panics that were caught in this run, unless the user was shown one (a
    // preview that failed).
    .on_quit(|s: &mut AppState, _| {
        s.assistant_runners.cancel();
        s.finish_settings_writes();
        s.finish_window_layout();
        s.quitting_updater();
        crash::discard_reports_of_this_run();
    })
    .on_modifiers(nav_modifiers)
    // A permission card counts as seen only while the window shows and has the keyboard.
    .on_visibility(code_mode_ui::window_visibility)
    .on_focus(code_mode_ui::window_focus)
    .args(rune_args)
    .run();
}
