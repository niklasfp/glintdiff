//! Arguments shared by every benchmark process, and the scenarios that need only
//! `glintdiff-core`.
//!
//! Each scenario runs in a process of its own, so its peak memory and its startup cost belong
//! to that scenario alone.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use glintdiff_core::ast::tokenize_lines;
use glintdiff_core::classify::TriageBucket;
use glintdiff_core::config::AppConfig;
use glintdiff_core::diff::DiffOptions;
use glintdiff_core::git::{DiffTarget, GitRepository};
use glintdiff_core::nav::RepoSymbolCache;
use glintdiff_core::store::ReviewStore;
use glintdiff_core::theme::ThemeRegistry;
use glintdiff_core::watch::DirtyWatcher;
use glintdiff_core::{ReviewWorkspace, ReviewedFileEntry};

use crate::report::{Recorder, ScenarioReport};

/// Scenario names understood by the frontend benchmark processes.
pub const SCENARIO_STARTUP: &str = "startup";
pub const SCENARIO_INTERACTIONS: &str = "interactions";
pub const SCENARIO_SESSION: &str = "session";
pub const SCENARIO_WATCH: &str = "watch";
/// Five repositories opened in the desktop app one after another and all kept in the strip.
pub const SCENARIO_OPEN_ITEMS: &str = "open-items";
/// The same repositories opened the same way, each closed before the next one: what
/// [`SCENARIO_OPEN_ITEMS`] is compared with.
pub const SCENARIO_ONE_ITEM: &str = "one-item";

/// Arguments of one benchmark process: which repository, how to diff it, which scenario.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScenarioArgs {
    pub repo: PathBuf,
    pub base: Option<String>,
    pub target: DiffTarget,
    /// Name the results are filed under (defaults to the repository directory name).
    pub label: String,
    pub scenario: String,
    /// Lets the `watch` scenario create and delete one scratch file in the working tree to
    /// time change detection. Only ever pass this for a repository the benchmarks own.
    pub watch_touch: bool,
}

impl ScenarioArgs {
    pub const USAGE: &str = "--repo <PATH> --scenario <NAME> [--base <REF>] \
        [--mode branch|committed|uncommitted] [--label <NAME>] [--watch-touch]";

    /// Parses the arguments after the program name.
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut repo: Option<PathBuf> = None;
        let mut base = None;
        let mut target = DiffTarget::BranchAndWorkingTree;
        let mut label = None;
        let mut scenario = None;
        let mut watch_touch = false;

        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            let mut value = |name: &str| {
                it.next()
                    .ok_or_else(|| format!("{name} needs a value\nusage: {}", Self::USAGE))
            };
            match arg.as_str() {
                "--repo" => repo = Some(PathBuf::from(value("--repo")?)),
                "--base" => base = Some(value("--base")?),
                "--mode" => target = parse_mode(&value("--mode")?)?,
                "--label" => label = Some(value("--label")?),
                "--scenario" => scenario = Some(value("--scenario")?),
                "--watch-touch" => watch_touch = true,
                // `cargo bench` adds this to every bench target it runs.
                "--bench" => {}
                other => {
                    return Err(format!(
                        "unknown argument '{other}'\nusage: {}",
                        Self::USAGE
                    ));
                }
            }
        }

        let repo = repo.ok_or_else(|| format!("--repo is required\nusage: {}", Self::USAGE))?;
        let scenario =
            scenario.ok_or_else(|| format!("--scenario is required\nusage: {}", Self::USAGE))?;
        let label = label.unwrap_or_else(|| {
            repo.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "repo".to_string())
        });
        Ok(Self {
            repo,
            base,
            target,
            label,
            scenario,
            watch_touch,
        })
    }

    /// The `--mode` value that selects [`Self::target`].
    pub fn mode_name(&self) -> &'static str {
        mode_name(&self.target)
    }

    /// Arguments that reproduce `self` on another benchmark process's command line.
    pub fn to_args(&self) -> Vec<String> {
        let mut out = vec![
            "--repo".to_string(),
            self.repo.to_string_lossy().into_owned(),
            "--scenario".to_string(),
            self.scenario.clone(),
            "--mode".to_string(),
            self.mode_name().to_string(),
            "--label".to_string(),
            self.label.clone(),
        ];
        if let Some(base) = &self.base {
            out.push("--base".to_string());
            out.push(base.clone());
        }
        if self.watch_touch {
            out.push("--watch-touch".to_string());
        }
        out
    }
}

/// True when the arguments (after the program name) are just what `cargo bench` passes to a
/// bench target. The frontend scenario processes are bench targets so that `cargo test` does
/// not link them, which means a bare `cargo bench` runs them too; they then say what they are
/// and exit successfully instead of failing on a missing `--repo`.
pub fn started_by_bare_cargo_bench(args: &[String]) -> bool {
    !args.is_empty() && args.iter().all(|arg| arg == "--bench")
}

/// Hint printed by a scenario process that `cargo bench` started without a scenario.
pub const BARE_CARGO_BENCH_HINT: &str = "is an end-to-end scenario process, not a benchmark \
    of its own: run tools/bench/run.sh (see docs/benchmarks/README.md)";

/// Parses a `--mode` value.
pub fn parse_mode(value: &str) -> Result<DiffTarget, String> {
    match value {
        "branch" => Ok(DiffTarget::BranchAndWorkingTree),
        "committed" => Ok(DiffTarget::CommittedOnly),
        "uncommitted" => Ok(DiffTarget::UncommittedOnly),
        other => Err(format!(
            "unknown mode '{other}' (expected branch, committed or uncommitted)"
        )),
    }
}

/// The `--mode` value for `target`. Modes the benchmarks do not use map to `branch`.
pub fn mode_name(target: &DiffTarget) -> &'static str {
    match target {
        DiffTarget::CommittedOnly => "committed",
        DiffTarget::UncommittedOnly => "uncommitted",
        _ => "branch",
    }
}

/// Startup broken into the `glintdiff-core` steps both frontends go through before their first
/// frame: configuration and themes, opening the repository and the review store, resolving the
/// base, listing the changes, and computing and highlighting the first diff.
///
/// The steps are the public functions `ReviewWorkspace::open` and the frontends call, in the
/// same order, so each can be timed on its own without a hook in production code.
pub fn core_startup(args: &ScenarioArgs) -> Result<ScenarioReport, String> {
    let mut rec = Recorder::new("core", SCENARIO_STARTUP, &args.label);
    let err = |e: glintdiff_core::error::CoreError| e.to_string();

    let config = rec.phase("config_load", || {
        AppConfig::load_default().unwrap_or_default()
    });
    let themes = rec.phase("theme_load", || ThemeRegistry::load_default(&config));
    drop(themes);

    let git = rec
        .phase("repo_open", || GitRepository::discover(&args.repo))
        .map_err(err)?;
    let store = rec
        .phase("store_open", || {
            ReviewStore::open(&ReviewStore::default_db_path(git.git_common_dir()))
        })
        .map_err(err)?;
    let attrs = rec.phase("gitattributes", || git.load_gitattributes());
    let context = rec
        .phase("resolve_context", || {
            git.resolve_context(args.base.as_deref(), None, None)
        })
        .map_err(err)?;
    let session = rec
        .phase("ensure_session", || {
            store.ensure_session(
                &context.branch_name,
                context.merge_base_oid.as_deref(),
                context.head_oid.as_deref(),
            )
        })
        .map_err(err)?;
    let ws = ReviewWorkspace {
        git,
        store,
        attrs,
        context,
        session,
        target: args.target.clone(),
        symbol_cache: RepoSymbolCache::new(),
        ref_names: Default::default(),
        merges: Default::default(),
    };

    let (entries, summary) = rec
        .phase("list_changes", || ws.load_file_entries())
        .map_err(err)?;
    rec.counter("changed_files", entries.len());
    rec.counter("additions", summary.total_additions);
    rec.counter("deletions", summary.total_deletions);

    if let Some(entry) = first_visible_entry(&entries) {
        let focused = rec
            .phase("first_diff", || {
                ws.load_focused_file(&entry.stat, &DiffOptions::default(), false)
            })
            .map_err(err)?;
        rec.phase("first_syntax", || {
            (
                tokenize_lines(&focused.stat.path, &focused.blobs.old_text),
                tokenize_lines(&focused.stat.path, &focused.blobs.new_text),
            )
        });
        rec.counter("first_file_hunks", focused.diff.hunks.len());
        rec.counter("first_file_new_bytes", focused.blobs.new_text.len());
    } else {
        rec.note("no changed files: the first-diff phases were skipped");
    }
    rec.memory("after_first_diff");
    Ok(rec.finish())
}

/// The file both frontends open first: the first path of the first triage group that is not
/// collapsed by default, or simply the first entry when every group is collapsed.
pub fn first_visible_entry(entries: &[ReviewedFileEntry]) -> Option<&ReviewedFileEntry> {
    TriageBucket::ALL
        .into_iter()
        .filter(|bucket| !bucket.collapsed_by_default())
        .find_map(|bucket| {
            entries
                .iter()
                .filter(|e| e.effective_bucket == bucket)
                .min_by(|a, b| a.stat.path.cmp(&b.stat.path))
        })
        .or_else(|| entries.first())
}

/// Refuses to benchmark the repository this executable was built from. Opening a repository
/// creates its review database, and this one's is shared by every worktree of the project.
///
/// The runner checks every `--repo` with this. The scenario processes do not (two repository
/// lookups would be charged to the startup they measure), so do not point one at this
/// repository by hand.
pub fn refuse_own_repository(repo: &Path) -> Result<(), String> {
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (Ok(own), Ok(target)) = (GitRepository::discover(own), GitRepository::discover(repo))
    else {
        // Not built from a checkout any more, or not a repository: nothing to protect here.
        return Ok(());
    };
    let canonical = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    if canonical(own.git_common_dir()) == canonical(target.git_common_dir()) {
        return Err(format!(
            "{} is the GlintDiff repository itself; benchmarks only run against generated \
             fixtures or other repositories, because this one's review database is shared by \
             every worktree",
            repo.display()
        ));
    }
    Ok(())
}

/// Name prefix of the scratch file the `watch` scenario creates with `--watch-touch`.
const TOUCH_PREFIX: &str = "glintdiff-bench-touch-";

/// How long the `watch` scenario waits for a change to be reported before giving up.
const WATCH_TIMEOUT: Duration = Duration::from_secs(15);

/// File watching on the repository's working tree: the cost of starting the watcher, its
/// memory, whether it reports changes that did not happen, and (with `--watch-touch`) how long
/// a real change takes to be reported.
pub fn core_watch(args: &ScenarioArgs) -> Result<ScenarioReport, String> {
    let mut rec = Recorder::new("core", SCENARIO_WATCH, &args.label);
    let git = GitRepository::discover(&args.repo).map_err(|e| e.to_string())?;
    rec.memory("before_watcher");

    let watcher = rec
        .phase("watcher_start", || {
            DirtyWatcher::start(git.workdir(), git.git_dir(), Duration::from_millis(300))
        })
        .map_err(|e| e.to_string())?;
    rec.memory("after_watcher_start");

    // A quiet tree must stay quiet: anything reported here is a false positive.
    std::thread::sleep(Duration::from_secs(2));
    rec.counter("dirty_while_idle", usize::from(watcher.is_dirty()));
    watcher.clear();

    if args.watch_touch {
        // A scratch file an interrupted run left behind would show up as a change from then on.
        if let Ok(dir) = std::fs::read_dir(git.workdir()) {
            for entry in dir.flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(TOUCH_PREFIX)
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        // Not a `.tmp` name: the watcher ignores editor temp files by design.
        let scratch = git
            .workdir()
            .join(format!("{TOUCH_PREFIX}{}.txt", std::process::id()));
        let start = Instant::now();
        std::fs::write(&scratch, b"benchmark scratch file\n").map_err(|e| e.to_string())?;
        let mut detected = None;
        while start.elapsed() < WATCH_TIMEOUT {
            if watcher.is_dirty() {
                detected = Some(start.elapsed());
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = std::fs::remove_file(&scratch);
        match detected {
            Some(elapsed) => rec.add_phase("change_to_dirty", elapsed),
            None => rec.note(format!(
                "a new file in the working tree was not reported within {} s",
                WATCH_TIMEOUT.as_secs()
            )),
        }
    } else {
        rec.note("change detection was not timed (run with --watch-touch on a scratch repository)");
    }
    rec.memory("after_watch");
    Ok(rec.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<ScenarioArgs, String> {
        ScenarioArgs::parse(args.iter().map(ToString::to_string))
    }

    #[test]
    fn parses_required_and_optional_arguments() {
        let args = parse(&[
            "--repo",
            "/tmp/fixtures/many-files",
            "--scenario",
            "startup",
            "--base",
            "main",
            "--mode",
            "committed",
            "--watch-touch",
        ])
        .unwrap();
        assert_eq!(args.label, "many-files");
        assert_eq!(args.base.as_deref(), Some("main"));
        assert_eq!(args.target, DiffTarget::CommittedOnly);
        assert!(args.watch_touch);
        assert_eq!(
            parse(
                &args
                    .to_args()
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
            ),
            Ok(args)
        );
    }

    #[test]
    fn defaults_to_branch_mode_without_a_base() {
        let args = parse(&["--repo", "repo", "--scenario", "session", "--label", "rust"]).unwrap();
        assert_eq!(args.target, DiffTarget::BranchAndWorkingTree);
        assert_eq!(args.base, None);
        assert_eq!(args.label, "rust");
        assert!(!args.watch_touch);
    }

    #[test]
    fn refuses_the_repository_it_was_built_from() {
        let own = Path::new(env!("CARGO_MANIFEST_DIR"));
        let err = refuse_own_repository(own).unwrap_err();
        assert!(err.contains("GlintDiff repository itself"), "{err}");
        // Anything that is not this repository passes, repository or not.
        assert_eq!(refuse_own_repository(&std::env::temp_dir()), Ok(()));
    }

    #[test]
    fn tolerates_the_flag_cargo_bench_adds() {
        let args = parse(&["--bench", "--repo", "repo", "--scenario", "startup"]).unwrap();
        assert_eq!(args.scenario, "startup");
        let only_flag = ["--bench".to_string()];
        assert!(started_by_bare_cargo_bench(&only_flag));
        assert!(!started_by_bare_cargo_bench(&[]));
        assert!(!started_by_bare_cargo_bench(&[
            "--bench".to_string(),
            "--repo".to_string()
        ]));
    }

    #[test]
    fn rejects_missing_and_unknown_arguments() {
        assert!(
            parse(&["--scenario", "startup"])
                .unwrap_err()
                .contains("--repo is required")
        );
        assert!(
            parse(&["--repo", "x"])
                .unwrap_err()
                .contains("--scenario is required")
        );
        assert!(parse(&["--repo"]).unwrap_err().contains("needs a value"));
        assert!(
            parse(&["--repo", "x", "--scenario", "s", "--frobnicate"])
                .unwrap_err()
                .contains("unknown argument")
        );
        assert!(
            parse(&["--repo", "x", "--scenario", "s", "--mode", "sideways"])
                .unwrap_err()
                .contains("unknown mode")
        );
    }
}
