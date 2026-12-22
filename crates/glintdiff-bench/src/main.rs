//! `glintdiff-bench`: generates benchmark fixtures, runs the end-to-end scenarios against them
//! (each in a process of its own), and compares two recorded runs.
//!
//! ```text
//! glintdiff-bench fixtures --out <DIR> [--fixture <NAME>]...
//! glintdiff-bench run --out <DIR> [--tui-bench <EXE>] [--gui-bench <EXE>] [--gui-app <EXE>] ...
//! glintdiff-bench summary <RESULTS.json>
//! glintdiff-bench compare <BASELINE.json> <NEW.json> [--threshold <PERCENT>]
//! glintdiff-bench core --repo <PATH> --scenario startup|watch ...
//! ```
//!
//! `tools/bench/run.sh` builds the release executables and calls `run`; see
//! `docs/benchmarks/README.md`.
#![forbid(unsafe_code)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use glintdiff_bench::fixtures::{self, BASE_BRANCH, RepoKind};
use glintdiff_bench::measure::peak_rss_from_time_output;
use glintdiff_bench::report::{
    LaunchStat, Machine, RepoInfo, RunReport, SCHEMA_VERSION, ScenarioReport, StartupSummary, emit,
    parse_result,
};
use glintdiff_bench::scenario::{
    SCENARIO_INTERACTIONS, SCENARIO_ONE_ITEM, SCENARIO_OPEN_ITEMS, SCENARIO_SESSION,
    SCENARIO_STARTUP, SCENARIO_WATCH, ScenarioArgs, core_startup, core_watch, parse_mode,
    refuse_own_repository,
};
use glintdiff_core::config::CONFIG_PATH_ENV;

const USAGE: &str = "\
glintdiff-bench: benchmark fixtures and end-to-end runner for GlintDiff

USAGE:
  glintdiff-bench fixtures --out <DIR> [--fixture <NAME>]...
  glintdiff-bench run --out <DIR> [OPTIONS]
  glintdiff-bench summary <RESULTS.json>
  glintdiff-bench compare <BASELINE.json> <NEW.json> [--threshold <PERCENT>]
  glintdiff-bench core --repo <PATH> --scenario startup|watch [--base <REF>] [--mode <MODE>]

FIXTURES (generated, deterministic, no network):
  small, huge-file, many-files, pathological; history (about 1,400 lines, built on request
  for the history and blame targets and the frontends' blame step)

RUN OPTIONS:
  --out <DIR>            Where results.json and summary.md are written (required)
  --fixtures <DIR>       Where generated repositories are kept and reused
                         (default: $GLINTDIFF_BENCH_FIXTURES, or glintdiff-bench-fixtures
                         in the system temp directory)
  --fixture <NAME>       Measure only this generated fixture (repeatable; default: all)
  --no-fixtures          Measure no generated fixture, only the --repo ones
  --repo <SPEC>          Measure an existing repository (repeatable). SPEC is
                         LABEL=PATH followed by optional ,base=<REF> ,mode=<MODE>
                         ,launches=<N> ,description=<TEXT> and ,owned. Only with ,owned may
                         the run delete that repository's review database and create a
                         scratch file in it.
  --tui-bench <EXE>      The bench_tui executable (TUI scenarios)
  --gui-bench <EXE>      The bench_gui executable (GUI scenarios)
  --gui-app <EXE>        The glintdiff-gui executable built with `--features tooling` (timed
                         with a headless --snap launch)
  --scenario <NAME>      startup, interactions, session, open-items, one-item or watch
                         (repeatable; default: all)
  --launches <N>         Process launches per startup measurement (default: 6)
  --timeout <SECONDS>    Longest one benchmark process may run (default: 1800)
  --conditions <TEXT>    Note recorded with the results (machine load, power source, ...)

MODE is branch (default), committed or uncommitted.
";

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let result = match args.next().as_deref() {
        Some("fixtures") => cmd_fixtures(args.collect()),
        Some("run") => cmd_run(args.collect()),
        Some("summary") => cmd_summary(args.collect()),
        Some("compare") => cmd_compare(args.collect()),
        Some("core") => cmd_core(args.collect()),
        Some("--help" | "-h" | "help") | None => {
            print!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown command '{other}'\n\n{USAGE}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("glintdiff-bench: {message}");
            ExitCode::FAILURE
        }
    }
}

fn parse_fixture(name: &str) -> Result<RepoKind, String> {
    RepoKind::parse(name).ok_or_else(|| {
        let known: Vec<&str> = RepoKind::ALL
            .iter()
            .map(|k| k.name())
            .chain([RepoKind::History.name(), RepoKind::Refs.name()])
            .collect();
        format!(
            "unknown fixture '{name}' (expected one of: {})",
            known.join(", ")
        )
    })
}

fn cmd_fixtures(args: Vec<String>) -> Result<(), String> {
    let mut out = None;
    let mut kinds = Vec::new();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--out" => out = Some(PathBuf::from(it.next().ok_or("--out needs a value")?)),
            "--fixture" => kinds.push(parse_fixture(&it.next().ok_or("--fixture needs a value")?)?),
            other => return Err(format!("unknown argument '{other}'\n\n{USAGE}")),
        }
    }
    let out = out.ok_or("--out is required")?;
    if kinds.is_empty() {
        kinds = RepoKind::ALL.to_vec();
    }
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    for kind in kinds {
        let repo = fixtures::ensure_repo(kind, &out).map_err(|e| e.to_string())?;
        println!(
            "{}\t{}\t{}",
            kind.name(),
            repo.path.display(),
            kind.description()
        );
    }
    Ok(())
}

fn cmd_core(args: Vec<String>) -> Result<(), String> {
    let args = ScenarioArgs::parse(args)?;
    let report = match args.scenario.as_str() {
        SCENARIO_STARTUP => core_startup(&args)?,
        SCENARIO_WATCH => core_watch(&args)?,
        other => {
            return Err(format!(
                "the core process has no '{other}' scenario (expected startup or watch)"
            ));
        }
    };
    emit(&report);
    Ok(())
}

fn read_run(path: &str) -> Result<RunReport, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let run: RunReport = serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))?;
    if run.schema_version != SCHEMA_VERSION {
        return Err(format!(
            "{path} uses result layout {} but this build reads layout {SCHEMA_VERSION}; \
             record it again with this build",
            run.schema_version
        ));
    }
    Ok(run)
}

/// Prints the Markdown summary of a recorded run, the same text `run` writes to `summary.md`.
fn cmd_summary(args: Vec<String>) -> Result<(), String> {
    let [path] = args.as_slice() else {
        return Err("summary needs one file: <RESULTS.json>".to_string());
    };
    print!("{}", read_run(path)?.summary_markdown());
    Ok(())
}

fn cmd_compare(args: Vec<String>) -> Result<(), String> {
    let mut paths = Vec::new();
    let mut threshold = 10.0f64;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--threshold" => {
                threshold = it
                    .next()
                    .ok_or("--threshold needs a value")?
                    .parse()
                    .map_err(|_| "--threshold needs a number".to_string())?;
            }
            _ => paths.push(arg),
        }
    }
    let [baseline, new] = paths.as_slice() else {
        return Err("compare needs two files: <BASELINE.json> <NEW.json>".to_string());
    };
    let baseline = read_run(baseline)?;
    let new = read_run(new)?;
    print!("{}", new.compare_markdown(&baseline, threshold));
    Ok(())
}

/// One repository to measure, generated or supplied.
#[derive(Clone, Debug, PartialEq)]
struct RepoSpec {
    label: String,
    path: PathBuf,
    base: Option<String>,
    mode: String,
    description: String,
    /// The benchmarks own this repository: they may delete its review database before the
    /// first launch and create a scratch file in it for the watch scenario.
    owned: bool,
    /// Startup launches for this repository, when it should differ from `--launches`.
    launches: Option<usize>,
}

fn parse_repo_spec(spec: &str) -> Result<RepoSpec, String> {
    let mut parts = spec.split(',');
    let head = parts.next().unwrap_or_default();
    let (label, path) = head
        .split_once('=')
        .filter(|(label, path)| !label.is_empty() && !path.is_empty())
        .ok_or_else(|| format!("--repo '{spec}' must start with LABEL=PATH"))?;
    let mut repo = RepoSpec {
        label: label.to_string(),
        path: PathBuf::from(path),
        base: None,
        mode: "branch".to_string(),
        description: String::new(),
        owned: false,
        launches: None,
    };
    for part in parts {
        match part.split_once('=') {
            Some(("base", value)) => repo.base = Some(value.to_string()),
            Some(("mode", value)) => {
                parse_mode(value)?;
                repo.mode = value.to_string();
            }
            Some(("description", value)) => repo.description = value.to_string(),
            Some(("launches", value)) => {
                repo.launches = Some(value.parse().ok().filter(|n| *n >= 1).ok_or_else(|| {
                    format!("--repo '{spec}': launches needs a whole number of at least 1")
                })?);
            }
            None if part == "owned" => repo.owned = true,
            _ => return Err(format!("--repo '{spec}': unknown part '{part}'")),
        }
    }
    Ok(repo)
}

#[derive(Debug, Default)]
struct RunOptions {
    out: Option<PathBuf>,
    fixtures_dir: Option<PathBuf>,
    fixtures: Vec<RepoKind>,
    no_fixtures: bool,
    repos: Vec<RepoSpec>,
    tui_bench: Option<PathBuf>,
    gui_bench: Option<PathBuf>,
    gui_app: Option<PathBuf>,
    scenarios: Vec<String>,
    launches: usize,
    /// Longest one benchmark process may run before it is stopped.
    timeout: Duration,
    conditions: String,
}

const ALL_SCENARIOS: [&str; 6] = [
    SCENARIO_STARTUP,
    SCENARIO_INTERACTIONS,
    SCENARIO_SESSION,
    SCENARIO_OPEN_ITEMS,
    SCENARIO_ONE_ITEM,
    SCENARIO_WATCH,
];

fn parse_run_options(args: Vec<String>) -> Result<RunOptions, String> {
    let mut opts = RunOptions {
        launches: 6,
        timeout: Duration::from_secs(1800),
        ..RunOptions::default()
    };
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--out" => opts.out = Some(PathBuf::from(value("--out")?)),
            "--fixtures" => opts.fixtures_dir = Some(PathBuf::from(value("--fixtures")?)),
            "--fixture" => opts.fixtures.push(parse_fixture(&value("--fixture")?)?),
            "--no-fixtures" => opts.no_fixtures = true,
            "--repo" => opts.repos.push(parse_repo_spec(&value("--repo")?)?),
            "--tui-bench" => opts.tui_bench = Some(PathBuf::from(value("--tui-bench")?)),
            "--gui-bench" => opts.gui_bench = Some(PathBuf::from(value("--gui-bench")?)),
            "--gui-app" => opts.gui_app = Some(PathBuf::from(value("--gui-app")?)),
            "--scenario" => {
                let name = value("--scenario")?;
                if !ALL_SCENARIOS.contains(&name.as_str()) {
                    return Err(format!(
                        "unknown scenario '{name}' (expected one of: {})",
                        ALL_SCENARIOS.join(", ")
                    ));
                }
                opts.scenarios.push(name);
            }
            "--launches" => {
                opts.launches = value("--launches")?
                    .parse()
                    .ok()
                    .filter(|n| *n >= 1)
                    .ok_or("--launches needs a whole number of at least 1")?;
            }
            "--timeout" => {
                opts.timeout = value("--timeout")?
                    .parse()
                    .ok()
                    .filter(|secs| *secs >= 1)
                    .map(Duration::from_secs)
                    .ok_or("--timeout needs a whole number of seconds, at least 1")?;
            }
            "--conditions" => opts.conditions = value("--conditions")?,
            other => return Err(format!("unknown argument '{other}'\n\n{USAGE}")),
        }
    }
    if opts.scenarios.is_empty() {
        opts.scenarios = ALL_SCENARIOS.iter().map(ToString::to_string).collect();
    }
    if opts.no_fixtures && !opts.fixtures.is_empty() {
        return Err("--no-fixtures and --fixture cannot be combined".to_string());
    }
    if opts.no_fixtures && opts.repos.is_empty() {
        return Err("--no-fixtures leaves nothing to measure: add a --repo".to_string());
    }
    Ok(opts)
}

/// Removes the review database of a repository the benchmarks own, so the next launch is a
/// first launch. Never called for a repository that was not marked `owned`.
fn remove_review_database(repo: &RepoSpec) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(repo.path.join(".git").join(format!("glintdiff.db{suffix}")));
    }
}

fn scenario_args(repo: &RepoSpec, scenario: &str) -> Vec<String> {
    let mut args = vec![
        "--repo".to_string(),
        repo.path.to_string_lossy().into_owned(),
        "--scenario".to_string(),
        scenario.to_string(),
        "--mode".to_string(),
        repo.mode.clone(),
        "--label".to_string(),
        repo.label.clone(),
    ];
    if let Some(base) = &repo.base {
        args.push("--base".to_string());
        args.push(base.clone());
    }
    if repo.owned && scenario == SCENARIO_WATCH {
        args.push("--watch-touch".to_string());
    }
    args
}

/// A configuration path that does not exist, so a process started with it uses the defaults.
const NO_USER_CONFIG: &str = "glintdiff-bench-no-user-config.toml";

/// What a finished child process left behind.
struct ChildOutput {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
    wall: Duration,
}

/// Runs `command` to completion, capturing its output when the matching stream is piped, and
/// measures the wall-clock time from spawn to exit. A process still running after `timeout` is
/// killed.
fn run_with_timeout(
    mut command: Command,
    name: &str,
    timeout: Duration,
) -> Result<ChildOutput, String> {
    fn drain(stream: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<String> {
        // Read on a thread of its own so a chatty child can never block on a full pipe.
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(mut stream) = stream {
                let _ = stream.read_to_string(&mut text);
            }
            text
        })
    }

    let start = Instant::now();
    let mut child = command
        .stdin(Stdio::null())
        // Every measured process runs with the built-in settings: the user's configuration
        // file (theme, fonts, open panels) would change what is rendered and measured.
        .env(CONFIG_PATH_ENV, NO_USER_CONFIG)
        .spawn()
        .map_err(|e| format!("could not start {name}: {e}"))?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() > timeout => {
                // Started through the time tool, the benchmark is this process's child.
                let _ = Command::new("pkill")
                    .args(["-KILL", "-P", &child.id().to_string()])
                    .status();
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{name} was stopped after {} s without finishing",
                    timeout.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_micros(200)),
            Err(e) => return Err(format!("waiting for {name}: {e}")),
        }
    };
    let wall = start.elapsed();
    let join = |handle: std::thread::JoinHandle<String>| {
        handle
            .join()
            .map_err(|_| format!("reading the output of {name} failed"))
    };
    Ok(ChildOutput {
        status,
        stdout: join(stdout)?,
        stderr: join(stderr)?,
        wall,
    })
}

/// How the peak memory of a benchmark process is obtained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PeakSource {
    /// The process reports it itself (Linux, from `/proc/self/status`), or nobody can.
    Reported,
    /// The process cannot, so it is started through `/usr/bin/time`, which reports it after
    /// the process ends. The wrapper adds a few milliseconds of its own, so a launch started
    /// this way gives no wall-clock time.
    TimeTool,
}

/// `/usr/bin/time` and the flag that makes it print resource usage, where the platform has one.
fn time_tool() -> Option<(&'static Path, &'static str)> {
    let tool = Path::new("/usr/bin/time");
    let flag = match std::env::consts::OS {
        "macos" => "-l",
        "linux" => "-v",
        _ => return None,
    };
    tool.exists().then_some((tool, flag))
}

/// Which [`PeakSource`] a scenario process needs on this platform.
fn peak_source() -> PeakSource {
    if cfg!(target_os = "linux") || time_tool().is_none() {
        PeakSource::Reported
    } else {
        PeakSource::TimeTool
    }
}

/// Runs one benchmark process to completion and returns its report. Started directly, the
/// report carries the wall-clock time from spawn to exit; started through the time tool, it
/// carries the peak memory that tool measured instead.
fn run_child(
    exe: &Path,
    prefix: &[&str],
    args: &[String],
    timeout: Duration,
    peak: PeakSource,
) -> Result<ScenarioReport, String> {
    let name = exe.display().to_string();
    let wrapper = match peak {
        PeakSource::TimeTool => time_tool(),
        PeakSource::Reported => None,
    };
    let mut command = match wrapper {
        Some((tool, flag)) => {
            let mut command = Command::new(tool);
            // The tool writes its report to stderr, so that is captured instead of shown.
            command.arg(flag).arg(exe).stderr(Stdio::piped());
            command
        }
        None => {
            let mut command = Command::new(exe);
            command.stderr(Stdio::inherit());
            command
        }
    };
    command.args(prefix).args(args).stdout(Stdio::piped());
    let output = run_with_timeout(command, &name, timeout)?;
    if !output.status.success() {
        let detail = output.stderr.lines().next().unwrap_or_default().trim();
        let detail = if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        };
        return Err(format!("{name} exited with {}{detail}", output.status));
    }
    let mut report = parse_result(&output.stdout)?;
    if wrapper.is_some() {
        report.peak_rss_bytes = peak_rss_from_time_output(&output.stderr).or(report.peak_rss_bytes);
    } else {
        report.wall_ms = Some(output.wall.as_secs_f64() * 1e3);
    }
    Ok(report)
}

/// One process that can run scenarios: the executable, the arguments that select its scenario
/// mode, and the frontend name used in messages.
struct Frontend<'a> {
    name: &'static str,
    exe: &'a Path,
    prefix: &'static [&'static str],
}

fn measure_startup(
    frontend: &Frontend<'_>,
    repo: &RepoSpec,
    opts: &RunOptions,
    run: &mut RunReport,
) {
    let launches = repo.launches.unwrap_or(opts.launches);
    if repo.owned {
        remove_review_database(repo);
    }
    let args = scenario_args(repo, SCENARIO_STARTUP);
    let mut reports = Vec::with_capacity(launches);
    for launch in 0..launches {
        // Timed launches are started directly, so their wall-clock time has no wrapper in it.
        let started = run_child(
            frontend.exe,
            frontend.prefix,
            &args,
            opts.timeout,
            PeakSource::Reported,
        );
        match started {
            Ok(report) => reports.push(report),
            Err(e) => {
                run.failures.push(format!(
                    "{} / {} / startup launch {}: {e}",
                    repo.label,
                    frontend.name,
                    launch + 1
                ));
                return;
            }
        }
    }
    let Some(mut summary) = StartupSummary::from_launches(&reports) else {
        return;
    };
    // Where the process cannot report its own peak memory, one more launch through the time
    // tool measures it. Its timings are not used.
    if summary.peak_rss_bytes.is_none() && peak_source() == PeakSource::TimeTool {
        match run_child(
            frontend.exe,
            frontend.prefix,
            &args,
            opts.timeout,
            PeakSource::TimeTool,
        ) {
            Ok(report) => summary.peak_rss_bytes = report.peak_rss_bytes,
            Err(e) => run.failures.push(format!(
                "{} / {} / startup, peak memory launch: {e}",
                repo.label, frontend.name
            )),
        }
    }
    if let Some(total) = &summary.total {
        eprintln!(
            "  {} startup: first {:.1} ms, warm {:.1} ms",
            frontend.name, total.first_ms, total.warm_median_ms
        );
    }
    run.startup.push(summary);
}

fn measure_scenario(
    frontend: &Frontend<'_>,
    repo: &RepoSpec,
    scenario: &str,
    opts: &RunOptions,
    run: &mut RunReport,
) {
    let args = scenario_args(repo, scenario);
    // These scenarios are not timed from outside, so the time tool can wrap them directly.
    match run_child(
        frontend.exe,
        frontend.prefix,
        &args,
        opts.timeout,
        peak_source(),
    ) {
        Ok(report) => {
            eprintln!(
                "  {} {scenario}: {:.0} ms, peak RSS {} MiB",
                frontend.name,
                report.total_ms,
                report
                    .peak_rss_bytes
                    .map_or_else(|| "n/a".to_string(), |b| (b / (1024 * 1024)).to_string())
            );
            run.scenarios.push(report);
        }
        Err(e) => run.failures.push(format!(
            "{} / {} / {scenario}: {e}",
            repo.label, frontend.name
        )),
    }
}

/// Times headless `--snap` launches of the real desktop application: process start, GPU
/// setup, the first rendered frame, and writing it out as a PNG.
fn measure_gui_app(
    app: &Path,
    repo: &RepoSpec,
    opts: &RunOptions,
    out: &Path,
    run: &mut RunReport,
) {
    let launches = repo.launches.unwrap_or(opts.launches);
    if repo.owned {
        remove_review_database(repo);
    }
    let snap = out.join(format!("gui-app-{}.png", repo.label));
    let wrapper = time_tool();

    let mut walls = Vec::with_capacity(launches);
    let mut peak: Option<u64> = None;
    for launch in 0..launches {
        let mut command = match wrapper {
            Some((tool, flag)) => {
                let mut c = Command::new(tool);
                c.arg(flag).arg(app);
                c
            }
            None => Command::new(app),
        };
        command
            .arg("--repo")
            .arg(&repo.path)
            .args(["--mode", &repo.mode]);
        if let Some(base) = &repo.base {
            command.args(["--base", base]);
        }
        command
            .args([
                "--theme", "dark", "--scene", "diff", "--size", "1320x820", "--scale", "2",
            ])
            .arg("--snap")
            .arg(&snap)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let output = match run_with_timeout(command, &app.display().to_string(), opts.timeout) {
            Ok(output) => output,
            Err(e) => {
                run.failures.push(format!(
                    "{} / gui-app launch {}: {e}",
                    repo.label,
                    launch + 1
                ));
                return;
            }
        };
        if !output.status.success() {
            // The first line is the application's own message; the rest is `time`'s report.
            run.failures.push(format!(
                "{} / gui-app launch {}: exited with {}: {}",
                repo.label,
                launch + 1,
                output.status,
                output.stderr.lines().next().unwrap_or_default().trim()
            ));
            return;
        }
        walls.push(output.wall.as_secs_f64() * 1e3);
        peak = peak.max(peak_rss_from_time_output(&output.stderr));
    }
    let _ = std::fs::remove_file(&snap);
    let Some(wall) = LaunchStat::from_launches("wall", &walls) else {
        return;
    };
    eprintln!(
        "  gui-app startup: first {:.1} ms, warm {:.1} ms (wall)",
        wall.first_ms, wall.warm_median_ms
    );
    run.startup.push(StartupSummary {
        frontend: "gui-app".to_string(),
        repo: repo.label.clone(),
        viewport: "1320x820@2".to_string(),
        launches,
        wall: Some(wall),
        total: None,
        phases: Vec::new(),
        peak_rss_bytes: peak,
        counters: Default::default(),
        notes: vec![
            "the glintdiff-gui release executable, built with Rune's tooling feature (so not \
             byte-identical to a shipped build), rendering one headless frame to a PNG (--snap): \
             spawn to exit, including GPU setup, PNG encoding and the `time` wrapper"
                .to_string(),
        ],
    });
}

fn cmd_run(args: Vec<String>) -> Result<(), String> {
    let opts = parse_run_options(args)?;
    let out = opts.out.clone().ok_or("--out is required")?;
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    for (name, exe) in [
        ("--tui-bench", &opts.tui_bench),
        ("--gui-bench", &opts.gui_bench),
        ("--gui-app", &opts.gui_app),
    ] {
        if let Some(exe) = exe
            && !exe.is_file()
        {
            return Err(format!("{name}: {} is not a file", exe.display()));
        }
    }

    let mut repos = Vec::new();
    if !opts.no_fixtures {
        let dir = opts
            .fixtures_dir
            .clone()
            .unwrap_or_else(fixtures::default_root);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let kinds = if opts.fixtures.is_empty() {
            RepoKind::ALL.to_vec()
        } else {
            opts.fixtures.clone()
        };
        for kind in kinds {
            eprintln!("fixture {}: {}", kind.name(), kind.description());
            let repo = fixtures::ensure_repo(kind, &dir).map_err(|e| e.to_string())?;
            repos.push(RepoSpec {
                label: kind.name().to_string(),
                path: repo.path,
                base: Some(BASE_BRANCH.to_string()),
                mode: "branch".to_string(),
                description: kind.description().to_string(),
                owned: true,
                launches: None,
            });
        }
    }
    for repo in &opts.repos {
        refuse_own_repository(&repo.path)?;
        if !repo.path.join(".git").exists() {
            return Err(format!(
                "--repo {}: {} is not a Git working tree",
                repo.label,
                repo.path.display()
            ));
        }
        repos.push(repo.clone());
    }

    let self_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut frontends = vec![Frontend {
        name: "core",
        exe: &self_exe,
        prefix: &["core"],
    }];
    if let Some(exe) = &opts.tui_bench {
        frontends.push(Frontend {
            name: "tui",
            exe,
            prefix: &[],
        });
    }
    if let Some(exe) = &opts.gui_bench {
        frontends.push(Frontend {
            name: "gui",
            exe,
            prefix: &[],
        });
    }

    let mut run = RunReport {
        schema_version: SCHEMA_VERSION,
        created_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        glintdiff_version: glintdiff_core::app_version_with_sha(),
        machine: Machine::detect(),
        conditions: opts.conditions.clone(),
        ..RunReport::default()
    };
    let wants = |scenario: &str| opts.scenarios.iter().any(|s| s == scenario);

    for repo in &repos {
        eprintln!("== {} ({})", repo.label, repo.path.display());
        run.repos.push(RepoInfo {
            label: repo.label.clone(),
            description: repo.description.clone(),
            base: repo.base.clone(),
            mode: repo.mode.clone(),
        });
        for frontend in &frontends {
            if wants(SCENARIO_STARTUP) {
                measure_startup(frontend, repo, &opts, &mut run);
            }
            // The core process has no interactive scenarios; the frontends have no watch one.
            // Only the desktop app keeps several reviews at hand.
            let scenarios: &[&str] = match frontend.name {
                "core" => &[SCENARIO_WATCH],
                "gui" => &[
                    SCENARIO_INTERACTIONS,
                    SCENARIO_SESSION,
                    SCENARIO_OPEN_ITEMS,
                    SCENARIO_ONE_ITEM,
                ],
                _ => &[SCENARIO_INTERACTIONS, SCENARIO_SESSION],
            };
            for scenario in scenarios.iter().filter(|s| wants(s)) {
                measure_scenario(frontend, repo, scenario, &opts, &mut run);
            }
        }
        if let Some(app) = &opts.gui_app
            && wants(SCENARIO_STARTUP)
        {
            measure_gui_app(app, repo, &opts, &out, &mut run);
        }
    }

    let json = serde_json::to_string_pretty(&run).map_err(|e| e.to_string())?;
    let json_path = out.join("results.json");
    let summary_path = out.join("summary.md");
    std::fs::write(&json_path, json + "\n").map_err(|e| format!("{}: {e}", json_path.display()))?;
    std::fs::write(&summary_path, run.summary_markdown())
        .map_err(|e| format!("{}: {e}", summary_path.display()))?;
    println!("results: {}", json_path.display());
    println!("summary: {}", summary_path.display());
    if run.failures.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} measurement(s) failed; see \"Not measured\" in {}",
            run.failures.len(),
            summary_path.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn repo_spec_parses_label_path_and_options() {
        let repo =
            parse_repo_spec("rust=/cache/rust,base=1.80.0,mode=committed,description=rust-lang/rust 1.80.0..1.90.0,owned")
                .unwrap();
        assert_eq!(repo.label, "rust");
        assert_eq!(repo.path, PathBuf::from("/cache/rust"));
        assert_eq!(repo.base.as_deref(), Some("1.80.0"));
        assert_eq!(repo.mode, "committed");
        assert_eq!(repo.description, "rust-lang/rust 1.80.0..1.90.0");
        assert!(repo.owned);
        assert_eq!(repo.launches, None);
        assert_eq!(
            parse_repo_spec("llvm=/cache/llvm,launches=1")
                .unwrap()
                .launches,
            Some(1)
        );
    }

    #[test]
    fn repo_spec_is_not_owned_unless_it_says_so() {
        let repo = parse_repo_spec("mine=/src/project").unwrap();
        assert!(!repo.owned);
        assert_eq!(repo.mode, "branch");
        assert_eq!(repo.base, None);
        assert!(!scenario_args(&repo, SCENARIO_WATCH).contains(&"--watch-touch".to_string()));
    }

    #[test]
    fn repo_spec_rejects_malformed_input() {
        assert!(parse_repo_spec("/just/a/path").is_err());
        assert!(parse_repo_spec("=path").is_err());
        assert!(parse_repo_spec("a=b,mode=sideways").is_err());
        assert!(parse_repo_spec("a=b,surprise").is_err());
        assert!(parse_repo_spec("a=b,launches=0").is_err());
    }

    #[test]
    fn owned_repositories_get_the_touch_flag_only_for_watch() {
        let repo = parse_repo_spec("fx=/tmp/fx,base=main,owned").unwrap();
        let watch = scenario_args(&repo, SCENARIO_WATCH);
        assert!(watch.contains(&"--watch-touch".to_string()));
        assert!(!scenario_args(&repo, SCENARIO_STARTUP).contains(&"--watch-touch".to_string()));
        // The arguments are exactly what a benchmark process parses back.
        let parsed = ScenarioArgs::parse(watch).unwrap();
        assert_eq!(parsed.label, "fx");
        assert_eq!(parsed.base.as_deref(), Some("main"));
        assert!(parsed.watch_touch);
    }

    #[test]
    fn run_options_default_to_every_scenario_and_six_launches() {
        let opts = parse_run_options(strings(&["--out", "results"])).unwrap();
        assert_eq!(opts.launches, 6);
        assert_eq!(opts.timeout, Duration::from_secs(1800));
        assert_eq!(opts.scenarios, ALL_SCENARIOS);
        assert!(opts.fixtures.is_empty() && !opts.no_fixtures);
    }

    #[test]
    fn run_options_reject_contradictions_and_bad_values() {
        assert!(parse_run_options(strings(&["--no-fixtures"])).is_err());
        assert!(parse_run_options(strings(&["--no-fixtures", "--fixture", "small"])).is_err());
        assert!(parse_run_options(strings(&["--launches", "0"])).is_err());
        assert!(parse_run_options(strings(&["--timeout", "soon"])).is_err());
        assert!(parse_run_options(strings(&["--scenario", "nap"])).is_err());
        assert!(parse_run_options(strings(&["--fixture", "gigantic"])).is_err());
        assert!(
            parse_run_options(strings(&[
                "--no-fixtures",
                "--repo",
                "a=/b",
                "--scenario",
                "watch"
            ]))
            .is_ok()
        );
    }
}
