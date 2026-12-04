//! Result model shared by every benchmark process, the JSON it is exchanged in, and the
//! human-readable summary and comparison built from it.
//!
//! One scenario runs in one process: the child fills a [`Recorder`] and prints a
//! [`ScenarioReport`] as a single marked line on stdout; the runner reads that line, adds the
//! wall-clock time it measured from outside, and collects everything into a [`RunReport`].

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::process::Command;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::measure::{Samples, TimingSummary, current_rss_bytes, median, peak_rss_bytes};

/// Version of the JSON layout. Bump it when a field changes meaning or is removed.
pub const SCHEMA_VERSION: u32 = 1;

/// Prefix of the stdout line that carries a child's [`ScenarioReport`].
pub const RESULT_MARKER: &str = "GLINTDIFF_BENCH_RESULT ";

/// One named step of a sequence that runs once, such as a startup phase.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Phase {
    pub name: String,
    pub ms: f64,
}

/// Memory reading taken at a named point of a scenario.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemoryPoint {
    pub checkpoint: String,
    /// Resident set size at that moment.
    pub rss_bytes: Option<u64>,
    /// Highest resident set size the process had reached by then.
    pub peak_rss_bytes: Option<u64>,
}

/// Everything one benchmark process measured.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ScenarioReport {
    /// `core`, `tui` or `gui`.
    pub frontend: String,
    /// `startup`, `interactions`, `session` or `watch`.
    pub scenario: String,
    /// Label of the repository the scenario ran against.
    pub repo: String,
    /// Terminal size (`156x40`) or window size (`1320x820@2`); empty for `core`.
    pub viewport: String,
    /// Steps that ran once, in order.
    pub phases: Vec<Phase>,
    /// Time from the start of the child's `main` to the end of the scenario.
    pub total_ms: f64,
    /// Repeated operations, summarised with percentiles.
    pub timings: Vec<TimingSummary>,
    pub memory: Vec<MemoryPoint>,
    /// Peak resident set size of the whole process.
    pub peak_rss_bytes: Option<u64>,
    /// Sizes that explain the numbers (changed files, diff rows, ...).
    pub counters: BTreeMap<String, u64>,
    pub notes: Vec<String>,
    /// Wall-clock time from spawning the process to its exit, measured by the runner.
    #[serde(default)]
    pub wall_ms: Option<f64>,
}

/// Collects phases, samples, memory readings and counters while a scenario runs.
pub struct Recorder {
    report: ScenarioReport,
    started: Instant,
    /// Where [`Recorder::stop_clock`] ended the total, if it was called.
    stopped_after: Option<Duration>,
    samples: Vec<(String, Samples)>,
}

impl Recorder {
    /// Starts the clock. Create it first thing in `main` so `total_ms` covers everything.
    pub fn new(frontend: &str, scenario: &str, repo: &str) -> Self {
        Self {
            report: ScenarioReport {
                frontend: frontend.to_string(),
                scenario: scenario.to_string(),
                repo: repo.to_string(),
                ..ScenarioReport::default()
            },
            started: Instant::now(),
            stopped_after: None,
            samples: Vec::new(),
        }
    }

    /// Ends the scenario's total here: `total_ms` is the time up to this call, whatever is
    /// recorded after it. A startup scenario calls it when its first frame is out, and then
    /// records as further phases what arrives after that frame (the change list, the stats).
    pub fn stop_clock(&mut self) {
        self.stopped_after.get_or_insert(self.started.elapsed());
    }

    pub fn set_viewport(&mut self, viewport: impl Into<String>) {
        self.report.viewport = viewport.into();
    }

    /// Runs `f` once and records it as a phase.
    pub fn phase<T>(&mut self, name: &str, f: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let value = f();
        self.add_phase(name, start.elapsed());
        value
    }

    pub fn add_phase(&mut self, name: &str, elapsed: Duration) {
        self.report.phases.push(Phase {
            name: name.to_string(),
            ms: elapsed.as_secs_f64() * 1e3,
        });
    }

    /// Adds one sample to the named repeated operation.
    pub fn sample(&mut self, name: &str, elapsed: Duration) {
        match self.samples.iter_mut().find(|(n, _)| n == name) {
            Some((_, samples)) => samples.push(elapsed),
            None => {
                let mut samples = Samples::new();
                samples.push(elapsed);
                self.samples.push((name.to_string(), samples));
            }
        }
    }

    /// Runs `f` and records its duration as one sample of `name`.
    pub fn time<T>(&mut self, name: &str, f: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let value = f();
        self.sample(name, start.elapsed());
        value
    }

    /// Records current and peak resident set size under `checkpoint`.
    pub fn memory(&mut self, checkpoint: &str) {
        self.report.memory.push(MemoryPoint {
            checkpoint: checkpoint.to_string(),
            rss_bytes: current_rss_bytes(),
            peak_rss_bytes: peak_rss_bytes(),
        });
    }

    pub fn counter(&mut self, name: &str, value: usize) {
        self.report.counters.insert(name.to_string(), value as u64);
    }

    pub fn note(&mut self, text: impl Into<String>) {
        self.report.notes.push(text.into());
    }

    /// Time since the recorder was created.
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Stops the clock and returns the finished report.
    pub fn finish(mut self) -> ScenarioReport {
        let total = self.stopped_after.unwrap_or_else(|| self.started.elapsed());
        self.report.total_ms = total.as_secs_f64() * 1e3;
        self.report.peak_rss_bytes = peak_rss_bytes();
        self.report.timings = self
            .samples
            .iter()
            .filter_map(|(name, samples)| samples.summary(name))
            .collect();
        self.report
    }
}

/// Prints `report` as the marked result line the runner looks for.
pub fn emit(report: &ScenarioReport) {
    match serde_json::to_string(report) {
        Ok(json) => println!("{RESULT_MARKER}{json}"),
        Err(e) => eprintln!("could not serialise the benchmark result: {e}"),
    }
}

/// Finds and parses the marked result line in a child's stdout.
pub fn parse_result(stdout: &str) -> Result<ScenarioReport, String> {
    let line = stdout
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(RESULT_MARKER))
        .ok_or_else(|| "the benchmark process printed no result line".to_string())?;
    serde_json::from_str(line).map_err(|e| format!("unreadable benchmark result: {e}"))
}

/// First launch and the launches after it, for one startup measurement.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LaunchStat {
    pub name: String,
    /// The first launch: no review database yet, caches as the operating system left them.
    pub first_ms: f64,
    /// Median, fastest and slowest of the launches after the first. Equal to `first_ms` when
    /// there was only one launch.
    pub warm_median_ms: f64,
    pub warm_min_ms: f64,
    pub warm_max_ms: f64,
}

impl LaunchStat {
    /// Builds the statistic from one value per launch, in launch order.
    pub fn from_launches(name: &str, values: &[f64]) -> Option<Self> {
        let (&first, warm) = values.split_first()?;
        let warm = if warm.is_empty() { values } else { warm };
        Some(Self {
            name: name.to_string(),
            first_ms: first,
            warm_median_ms: median(warm)?,
            warm_min_ms: warm.iter().copied().fold(f64::INFINITY, f64::min),
            warm_max_ms: warm.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        })
    }
}

/// Startup of one frontend against one repository, over several process launches.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StartupSummary {
    pub frontend: String,
    pub repo: String,
    pub viewport: String,
    pub launches: usize,
    /// Spawn to exit, measured by the runner: includes loading the executable.
    pub wall: Option<LaunchStat>,
    /// Start of `main` to first frame, measured inside the process. `None` for a process that
    /// reports nothing itself and is only timed from outside (`gui-app`).
    pub total: Option<LaunchStat>,
    pub phases: Vec<LaunchStat>,
    /// Highest peak resident set size over the launches.
    pub peak_rss_bytes: Option<u64>,
    pub counters: BTreeMap<String, u64>,
    pub notes: Vec<String>,
}

impl StartupSummary {
    /// Folds the reports of repeated launches of the same startup scenario into one summary.
    pub fn from_launches(reports: &[ScenarioReport]) -> Option<Self> {
        let first = reports.first()?;
        let totals: Vec<f64> = reports.iter().map(|r| r.total_ms).collect();
        let walls: Vec<f64> = reports.iter().filter_map(|r| r.wall_ms).collect();
        let phases = first
            .phases
            .iter()
            .filter_map(|phase| {
                let values: Vec<f64> = reports
                    .iter()
                    .filter_map(|r| r.phases.iter().find(|p| p.name == phase.name))
                    .map(|p| p.ms)
                    .collect();
                LaunchStat::from_launches(&phase.name, &values)
            })
            .collect();
        Some(Self {
            frontend: first.frontend.clone(),
            repo: first.repo.clone(),
            viewport: first.viewport.clone(),
            launches: reports.len(),
            wall: (walls.len() == reports.len())
                .then(|| LaunchStat::from_launches("wall", &walls))
                .flatten(),
            total: Some(LaunchStat::from_launches("total", &totals)?),
            phases,
            peak_rss_bytes: reports.iter().filter_map(|r| r.peak_rss_bytes).max(),
            counters: first.counters.clone(),
            notes: first.notes.clone(),
        })
    }
}

/// The machine a run was recorded on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Machine {
    pub os: String,
    pub os_version: String,
    pub arch: String,
    pub cpu: String,
    pub logical_cores: usize,
    pub memory_bytes: Option<u64>,
}

fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

impl Machine {
    /// Describes the current machine as well as the platform allows; unknown parts stay empty.
    pub fn detect() -> Self {
        let os = std::env::consts::OS.to_string();
        let (os_version, cpu, memory_bytes) = match os.as_str() {
            "macos" => (
                command_output("sw_vers", &["-productVersion"]),
                command_output("sysctl", &["-n", "machdep.cpu.brand_string"]),
                command_output("sysctl", &["-n", "hw.memsize"]).and_then(|s| s.parse().ok()),
            ),
            "linux" => (
                command_output("uname", &["-r"]),
                std::fs::read_to_string("/proc/cpuinfo").ok().and_then(|s| {
                    s.lines()
                        .find(|l| l.starts_with("model name") || l.starts_with("Model"))
                        .and_then(|l| l.split(':').nth(1))
                        .map(|v| v.trim().to_string())
                }),
                std::fs::read_to_string("/proc/meminfo").ok().and_then(|s| {
                    s.lines()
                        .find(|l| l.starts_with("MemTotal:"))
                        .and_then(|l| l.split_whitespace().nth(1))
                        .and_then(|kib| kib.parse::<u64>().ok())
                        .map(|kib| kib * 1024)
                }),
            ),
            _ => (None, None, None),
        };
        Self {
            os,
            os_version: os_version.unwrap_or_default(),
            arch: std::env::consts::ARCH.to_string(),
            cpu: cpu.unwrap_or_default(),
            logical_cores: std::thread::available_parallelism().map_or(0, |n| n.get()),
            memory_bytes,
        }
    }
}

/// A repository the run measured.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RepoInfo {
    pub label: String,
    pub description: String,
    pub base: Option<String>,
    pub mode: String,
}

/// Everything one invocation of the runner produced.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunReport {
    pub schema_version: u32,
    /// Seconds since the Unix epoch when the run started.
    pub created_unix: u64,
    pub glintdiff_version: String,
    pub machine: Machine,
    /// Free-text note on the conditions of the run (load on the machine, power source, ...).
    pub conditions: String,
    pub repos: Vec<RepoInfo>,
    pub startup: Vec<StartupSummary>,
    pub scenarios: Vec<ScenarioReport>,
    /// Scenarios that could not be measured, with the reason.
    pub failures: Vec<String>,
}

fn mib(bytes: Option<u64>) -> String {
    bytes.map_or_else(
        || "n/a".to_string(),
        |b| format!("{:.1}", b as f64 / (1024.0 * 1024.0)),
    )
}

fn ms(value: f64) -> String {
    if value >= 100.0 {
        format!("{value:.0}")
    } else if value >= 10.0 {
        format!("{value:.1}")
    } else if value >= 1.0 {
        format!("{value:.2}")
    } else {
        format!("{value:.3}")
    }
}

/// One repeated operation with where it was measured, for ranking across the whole run.
struct RankedTiming<'a> {
    scenario: &'a ScenarioReport,
    timing: &'a TimingSummary,
}

impl RunReport {
    fn ranked_timings(&self) -> Vec<RankedTiming<'_>> {
        let mut all: Vec<RankedTiming<'_>> = self
            .scenarios
            .iter()
            .flat_map(|scenario| {
                scenario
                    .timings
                    .iter()
                    .map(move |timing| RankedTiming { scenario, timing })
            })
            .collect();
        all.sort_by(|a, b| b.timing.p95_ms.total_cmp(&a.timing.p95_ms));
        all
    }

    /// Renders the run as Markdown: startup, repeated operations, memory, and the slowest items.
    pub fn summary_markdown(&self) -> String {
        let mut out = String::new();
        let m = &self.machine;
        let _ = writeln!(out, "# GlintDiff benchmark run\n");
        let _ = writeln!(
            out,
            "- GlintDiff: {}\n- Machine: {} ({} {}, {}), {} logical cores, {} GiB memory",
            self.glintdiff_version,
            if m.cpu.is_empty() {
                "unknown CPU"
            } else {
                &m.cpu
            },
            m.os,
            m.os_version,
            m.arch,
            m.logical_cores,
            m.memory_bytes.map_or_else(
                || "?".to_string(),
                |b| (b / (1024 * 1024 * 1024)).to_string()
            ),
        );
        if !self.conditions.is_empty() {
            let _ = writeln!(out, "- Conditions: {}", self.conditions);
        }
        let _ = writeln!(out, "- Recorded: {} (Unix time)", self.created_unix);

        if !self.repos.is_empty() {
            let _ = writeln!(out, "\n## Repositories\n");
            let _ = writeln!(out, "| Repository | Contents | Base | Mode |");
            let _ = writeln!(out, "| --- | --- | --- | --- |");
            for repo in &self.repos {
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} |",
                    repo.label,
                    repo.description,
                    repo.base.as_deref().unwrap_or("default"),
                    repo.mode
                );
            }
        }

        if !self.startup.is_empty() {
            let _ = writeln!(out, "\n## Startup: process start to first frame\n");
            let _ = writeln!(
                out,
                "Times in milliseconds. \"First\" is the first launch (no review database yet); \"warm\" is the median of the launches after it. \"In process\" runs from the start of `main` to the first frame; \"wall\" is spawn to exit and adds loading the executable. `gui-app` is timed from outside only.\n"
            );
            let _ = writeln!(
                out,
                "| Repository | Frontend | Changed files | First, in process | Warm, in process | Warm range | First, wall | Warm, wall | Peak RSS (MiB) |"
            );
            let _ = writeln!(
                out,
                "| --- | --- | ---: | ---: | ---: | --- | ---: | ---: | ---: |"
            );
            let stat = |stat: Option<&LaunchStat>, pick: fn(&LaunchStat) -> f64| {
                stat.map_or_else(|| "n/a".to_string(), |s| ms(pick(s)))
            };
            for s in &self.startup {
                let total = s.total.as_ref();
                let wall = s.wall.as_ref();
                // The spread of whichever clock this row has.
                let spread = total.or(wall);
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} | {} | {} to {} | {} | {} | {} |",
                    s.repo,
                    s.frontend,
                    s.counters
                        .get("changed_files")
                        .map_or_else(|| "n/a".to_string(), u64::to_string),
                    stat(total, |t| t.first_ms),
                    stat(total, |t| t.warm_median_ms),
                    stat(spread, |t| t.warm_min_ms),
                    stat(spread, |t| t.warm_max_ms),
                    stat(wall, |w| w.first_ms),
                    stat(wall, |w| w.warm_median_ms),
                    mib(s.peak_rss_bytes),
                );
            }

            let _ = writeln!(
                out,
                "\n### Startup phases (warm median, first launch in brackets)\n"
            );
            // A process timed only from outside has no phases to list.
            for s in self.startup.iter().filter(|s| !s.phases.is_empty()) {
                let phases: Vec<String> = s
                    .phases
                    .iter()
                    .map(|p| format!("{} {} ({})", p.name, ms(p.warm_median_ms), ms(p.first_ms)))
                    .collect();
                let _ = writeln!(
                    out,
                    "- **{} / {}**: {}",
                    s.repo,
                    s.frontend,
                    phases.join(", ")
                );
            }
        }

        let timed: Vec<&ScenarioReport> = self
            .scenarios
            .iter()
            .filter(|s| !s.timings.is_empty())
            .collect();
        if !timed.is_empty() {
            let _ = writeln!(out, "\n## Frames and interactions\n");
            let _ = writeln!(
                out,
                "Times in milliseconds. `frame:` rows redraw an unchanged view; `ui:` rows are the time the UI thread is busy from the input to the next frame; `settled:` rows run until the result of background work is on screen.\n"
            );
            let _ = writeln!(
                out,
                "| Repository | Frontend | Scenario | Operation | n | p50 | p95 | p99 | max |"
            );
            let _ = writeln!(
                out,
                "| --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: |"
            );
            for scenario in &timed {
                for t in &scenario.timings {
                    let _ = writeln!(
                        out,
                        "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                        scenario.repo,
                        scenario.frontend,
                        scenario.scenario,
                        t.name,
                        t.count,
                        ms(t.p50_ms),
                        ms(t.p95_ms),
                        ms(t.p99_ms),
                        ms(t.max_ms)
                    );
                }
            }
        }

        let watches: Vec<&ScenarioReport> = self
            .scenarios
            .iter()
            .filter(|s| s.scenario == "watch")
            .collect();
        if !watches.is_empty() {
            let phase = |s: &ScenarioReport, name: &str| {
                s.phases
                    .iter()
                    .find(|p| p.name == name)
                    .map_or_else(|| "n/a".to_string(), |p| ms(p.ms))
            };
            let _ = writeln!(out, "\n## File watching\n");
            let _ = writeln!(
                out,
                "Times in milliseconds. \"Change reported\" runs from creating a file in the working tree to the watcher flagging it. \"False report\" is whether the watcher flagged a change during two idle seconds.\n"
            );
            let _ = writeln!(
                out,
                "| Repository | Watcher start | Change reported | False report | RSS after start (MiB) |"
            );
            let _ = writeln!(out, "| --- | ---: | ---: | --- | ---: |");
            for s in &watches {
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} | {} |",
                    s.repo,
                    phase(s, "watcher_start"),
                    phase(s, "change_to_dirty"),
                    match s.counters.get("dirty_while_idle") {
                        Some(0) => "no",
                        Some(_) => "yes",
                        None => "n/a",
                    },
                    mib(s
                        .memory
                        .iter()
                        .find(|m| m.checkpoint == "after_watcher_start")
                        .and_then(|m| m.rss_bytes)),
                );
            }
        }

        let with_memory: Vec<&ScenarioReport> = self
            .scenarios
            .iter()
            .filter(|s| !s.memory.is_empty() || s.peak_rss_bytes.is_some())
            .collect();
        if !with_memory.is_empty() {
            let _ = writeln!(out, "\n## Memory\n");
            let _ = writeln!(
                out,
                "Resident set size in MiB. \"Peak\" is the highest value the process had reached by that checkpoint.\n"
            );
            let _ = writeln!(
                out,
                "| Repository | Frontend | Scenario | Checkpoint | RSS | Peak |"
            );
            let _ = writeln!(out, "| --- | --- | --- | --- | ---: | ---: |");
            for scenario in &with_memory {
                for point in &scenario.memory {
                    let _ = writeln!(
                        out,
                        "| {} | {} | {} | {} | {} | {} |",
                        scenario.repo,
                        scenario.frontend,
                        scenario.scenario,
                        point.checkpoint,
                        mib(point.rss_bytes),
                        mib(point.peak_rss_bytes)
                    );
                }
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | whole process | | {} |",
                    scenario.repo,
                    scenario.frontend,
                    scenario.scenario,
                    mib(scenario.peak_rss_bytes)
                );
            }
        }

        let ranked = self.ranked_timings();
        if !ranked.is_empty() {
            let _ = writeln!(out, "\n## Slowest operations (by p95)\n");
            let _ = writeln!(
                out,
                "| Repository | Frontend | Scenario | Operation | p50 | p95 | max |"
            );
            let _ = writeln!(out, "| --- | --- | --- | --- | ---: | ---: | ---: |");
            for item in ranked.iter().take(25) {
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} | {} | {} | {} |",
                    item.scenario.repo,
                    item.scenario.frontend,
                    item.scenario.scenario,
                    item.timing.name,
                    ms(item.timing.p50_ms),
                    ms(item.timing.p95_ms),
                    ms(item.timing.max_ms)
                );
            }
        }

        let notes: Vec<String> = self
            .scenarios
            .iter()
            .flat_map(|s| {
                s.notes
                    .iter()
                    .map(move |n| format!("{} / {} / {}: {n}", s.repo, s.frontend, s.scenario))
            })
            .chain(self.startup.iter().flat_map(|s| {
                s.notes
                    .iter()
                    .map(move |n| format!("{} / {} / startup: {n}", s.repo, s.frontend))
            }))
            .collect();
        if !notes.is_empty() {
            let _ = writeln!(out, "\n## Notes\n");
            for note in notes {
                let _ = writeln!(out, "- {note}");
            }
        }

        if !self.failures.is_empty() {
            let _ = writeln!(out, "\n## Not measured\n");
            for failure in &self.failures {
                let _ = writeln!(out, "- {failure}");
            }
        }
        out
    }

    /// Compares `self` (the new run) with `baseline`, row by row, as Markdown.
    ///
    /// Only rows present in both runs are listed. `threshold_pct` marks a row as changed when
    /// its value moved by more than that percentage; timings on a busy machine move by more
    /// than a few percent on their own, so a small threshold mostly reports noise.
    pub fn compare_markdown(&self, baseline: &RunReport, threshold_pct: f64) -> String {
        let mut rows: Vec<(String, f64, f64)> = Vec::new();
        for new in &self.startup {
            let Some(old) = baseline
                .startup
                .iter()
                .find(|o| o.frontend == new.frontend && o.repo == new.repo)
            else {
                continue;
            };
            // In-process time where the process reports it, wall time otherwise.
            let (Some(old), Some(new_stat)) = (
                old.total.as_ref().or(old.wall.as_ref()),
                new.total.as_ref().or(new.wall.as_ref()),
            ) else {
                continue;
            };
            rows.push((
                format!("{} / {} / startup, warm", new.repo, new.frontend),
                old.warm_median_ms,
                new_stat.warm_median_ms,
            ));
            rows.push((
                format!("{} / {} / startup, first", new.repo, new.frontend),
                old.first_ms,
                new_stat.first_ms,
            ));
        }
        for new in &self.scenarios {
            let Some(old) = baseline.scenarios.iter().find(|o| {
                o.frontend == new.frontend && o.repo == new.repo && o.scenario == new.scenario
            }) else {
                continue;
            };
            for timing in &new.timings {
                if let Some(old_timing) = old.timings.iter().find(|t| t.name == timing.name) {
                    rows.push((
                        format!(
                            "{} / {} / {} / {} p50",
                            new.repo, new.frontend, new.scenario, timing.name
                        ),
                        old_timing.p50_ms,
                        timing.p50_ms,
                    ));
                    rows.push((
                        format!(
                            "{} / {} / {} / {} p95",
                            new.repo, new.frontend, new.scenario, timing.name
                        ),
                        old_timing.p95_ms,
                        timing.p95_ms,
                    ));
                }
            }
            if let (Some(old_peak), Some(new_peak)) = (old.peak_rss_bytes, new.peak_rss_bytes) {
                rows.push((
                    format!(
                        "{} / {} / {} peak RSS (MiB)",
                        new.repo, new.frontend, new.scenario
                    ),
                    old_peak as f64 / (1024.0 * 1024.0),
                    new_peak as f64 / (1024.0 * 1024.0),
                ));
            }
        }

        let mut out = String::new();
        let _ = writeln!(out, "# GlintDiff benchmark comparison\n");
        let _ = writeln!(
            out,
            "Baseline: {} on {}. New: {} on {}. Rows that moved by more than {threshold_pct}% are marked.\n",
            baseline.glintdiff_version,
            baseline.machine.cpu,
            self.glintdiff_version,
            self.machine.cpu
        );
        let _ = writeln!(out, "| Measurement | Baseline | New | Change | |");
        let _ = writeln!(out, "| --- | ---: | ---: | ---: | --- |");
        let mut regressions = 0usize;
        let mut improvements = 0usize;
        for (name, old, new) in &rows {
            let change = if *old > 0.0 {
                (new - old) / old * 100.0
            } else {
                0.0
            };
            let mark = if change > threshold_pct {
                regressions += 1;
                "slower"
            } else if change < -threshold_pct {
                improvements += 1;
                "faster"
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "| {name} | {} | {} | {change:+.1}% | {mark} |",
                ms(*old),
                ms(*new)
            );
        }
        let _ = writeln!(
            out,
            "\n{} rows compared: {regressions} slower, {improvements} faster, {} within {threshold_pct}%.",
            rows.len(),
            rows.len() - regressions - improvements
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scenario(frontend: &str, scenario: &str, repo: &str) -> ScenarioReport {
        ScenarioReport {
            frontend: frontend.into(),
            scenario: scenario.into(),
            repo: repo.into(),
            ..ScenarioReport::default()
        }
    }

    fn launch(total: f64, wall: Option<f64>, open: f64) -> ScenarioReport {
        ScenarioReport {
            total_ms: total,
            wall_ms: wall,
            phases: vec![Phase {
                name: "workspace_open".into(),
                ms: open,
            }],
            peak_rss_bytes: Some((total as u64) * 1024 * 1024),
            ..scenario("tui", "startup", "small")
        }
    }

    #[test]
    fn the_total_ends_where_the_clock_was_stopped() {
        let mut rec = Recorder::new("tui", "startup", "small");
        rec.phase("first_frame", || ());
        rec.stop_clock();
        let at_stop = rec.elapsed();
        std::thread::sleep(Duration::from_millis(30));
        // What arrives after the first frame is recorded, and is not part of the total.
        rec.add_phase("changes_listed", Duration::from_millis(30));
        rec.stop_clock();
        let report = rec.finish();
        assert!(report.total_ms <= at_stop.as_secs_f64() * 1e3);
        assert_eq!(report.phases.len(), 2);
    }

    #[test]
    fn recorder_groups_samples_and_keeps_phase_order() {
        let mut rec = Recorder::new("tui", "interactions", "small");
        rec.phase("open", || ());
        rec.phase("first_frame", || ());
        rec.sample("ui:scroll", Duration::from_millis(2));
        rec.sample("frame:split", Duration::from_millis(5));
        rec.sample("ui:scroll", Duration::from_millis(4));
        rec.counter("changed_files", 3);
        let report = rec.finish();
        let phases: Vec<&str> = report.phases.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(phases, ["open", "first_frame"]);
        assert_eq!(report.timings.len(), 2);
        assert_eq!(report.timings[0].name, "ui:scroll");
        assert_eq!(report.timings[0].count, 2);
        assert_eq!(report.timings[0].max_ms, 4.0);
        assert_eq!(report.counters["changed_files"], 3);
        assert!(report.total_ms >= 0.0);
    }

    #[test]
    fn result_line_round_trips_through_noisy_stdout() {
        let mut report = scenario("gui", "startup", "many-files");
        report.total_ms = 12.5;
        let json = serde_json::to_string(&report).unwrap();
        let stdout = format!("warming up\n{RESULT_MARKER}{json}\ntrailing line\n");
        assert_eq!(parse_result(&stdout).unwrap(), report);
        assert!(parse_result("nothing here\n").is_err());
        assert!(parse_result(&format!("{RESULT_MARKER}{{not json")).is_err());
    }

    #[test]
    fn startup_summary_separates_first_launch_from_warm_ones() {
        let launches = [
            launch(90.0, Some(120.0), 40.0),
            launch(30.0, Some(50.0), 10.0),
            launch(20.0, Some(40.0), 8.0),
            launch(25.0, Some(45.0), 9.0),
        ];
        let summary = StartupSummary::from_launches(&launches).unwrap();
        assert_eq!(summary.launches, 4);
        let total = summary.total.as_ref().unwrap();
        assert_eq!(total.first_ms, 90.0);
        assert_eq!(total.warm_median_ms, 25.0);
        assert_eq!(total.warm_min_ms, 20.0);
        assert_eq!(total.warm_max_ms, 30.0);
        assert_eq!(summary.wall.as_ref().unwrap().warm_median_ms, 45.0);
        assert_eq!(summary.phases[0].first_ms, 40.0);
        assert_eq!(summary.phases[0].warm_median_ms, 9.0);
        assert_eq!(summary.peak_rss_bytes, Some(90 * 1024 * 1024));
    }

    #[test]
    fn single_launch_counts_as_both_first_and_warm() {
        let summary = StartupSummary::from_launches(&[launch(70.0, None, 30.0)]).unwrap();
        let total = summary.total.as_ref().unwrap();
        assert_eq!(total.first_ms, 70.0);
        assert_eq!(total.warm_median_ms, 70.0);
        assert!(summary.wall.is_none());
        assert!(StartupSummary::from_launches(&[]).is_none());
    }

    fn run_with(p95: f64, startup: f64) -> RunReport {
        let mut interactions = scenario("tui", "interactions", "huge-file");
        interactions.timings = vec![TimingSummary {
            name: "ui:scroll_line".into(),
            count: 10,
            min_ms: 1.0,
            mean_ms: 2.0,
            p50_ms: 2.0,
            p95_ms: p95,
            p99_ms: p95,
            max_ms: p95,
        }];
        interactions.peak_rss_bytes = Some(64 * 1024 * 1024);
        RunReport {
            schema_version: SCHEMA_VERSION,
            startup: vec![
                StartupSummary::from_launches(&[launch(startup, Some(startup + 5.0), 3.0)])
                    .unwrap(),
            ],
            scenarios: vec![interactions],
            ..RunReport::default()
        }
    }

    #[test]
    fn summary_lists_startup_operations_memory_and_slowest() {
        let text = run_with(8.0, 40.0).summary_markdown();
        assert!(text.contains("## Startup: process start to first frame"));
        assert!(text.contains("| small | tui |"));
        assert!(text.contains("| huge-file | tui | interactions | ui:scroll_line | 10 |"));
        assert!(text.contains("## Memory"));
        assert!(text.contains("## Slowest operations (by p95)"));
    }

    #[test]
    fn a_process_timed_only_from_outside_shows_wall_time_and_no_in_process_time() {
        let run = RunReport {
            startup: vec![StartupSummary {
                frontend: "gui-app".into(),
                repo: "small".into(),
                viewport: String::new(),
                launches: 3,
                wall: LaunchStat::from_launches("wall", &[900.0, 80.0, 90.0]),
                total: None,
                phases: Vec::new(),
                peak_rss_bytes: Some(96 * 1024 * 1024),
                counters: BTreeMap::new(),
                notes: Vec::new(),
            }],
            ..RunReport::default()
        };
        let text = run.summary_markdown();
        assert!(
            text.contains(
                "| small | gui-app | n/a | n/a | n/a | 80.0 to 90.0 | 900 | 80.0 | 96.0 |"
            ),
            "{text}"
        );
        // Compared on wall time, since that is all it has.
        let text = run.compare_markdown(&run, 10.0);
        assert!(text.contains("| small / gui-app / startup, warm | 80.0 | 80.0 | +0.0% |  |"));
    }

    #[test]
    fn summary_reports_file_watching() {
        let mut watch = scenario("core", "watch", "many-files");
        watch.phases = vec![
            Phase {
                name: "watcher_start".into(),
                ms: 3.5,
            },
            Phase {
                name: "change_to_dirty".into(),
                ms: 42.0,
            },
        ];
        watch.counters.insert("dirty_while_idle".into(), 0);
        watch.memory = vec![MemoryPoint {
            checkpoint: "after_watcher_start".into(),
            rss_bytes: Some(8 * 1024 * 1024),
            peak_rss_bytes: Some(8 * 1024 * 1024),
        }];
        let run = RunReport {
            scenarios: vec![watch],
            ..RunReport::default()
        };
        let text = run.summary_markdown();
        assert!(text.contains("## File watching"));
        assert!(text.contains("| many-files | 3.50 | 42.0 | no | 8.0 |"));
    }

    #[test]
    fn comparison_marks_rows_beyond_the_threshold() {
        let baseline = run_with(8.0, 40.0);
        let slower = run_with(16.0, 41.0);
        let text = slower.compare_markdown(&baseline, 10.0);
        assert!(text.contains("| huge-file / tui / interactions / ui:scroll_line p95 | 8.00 | 16.0 | +100.0% | slower |"));
        assert!(text.contains("| small / tui / startup, warm | 40.0 | 41.0 | +2.5% |  |"));
        assert!(text.contains("1 slower, 0 faster"));
        let faster = run_with(4.0, 40.0).compare_markdown(&baseline, 10.0);
        assert!(faster.contains("-50.0% | faster |"));
    }

    #[test]
    fn report_json_round_trips() {
        let run = run_with(8.0, 40.0);
        let json = serde_json::to_string_pretty(&run).unwrap();
        assert_eq!(serde_json::from_str::<RunReport>(&json).unwrap(), run);
    }
}
