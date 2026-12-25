//! `glintdiff` — terminal branch review UI and CLI.
//!
//! - Bare `glintdiff` launches the interactive `ratatui` TUI.
//! - `--pr <PR>` reviews a pull request without checking it out, in the TUI and every subcommand.
//! - `glintdiff summary` prints branch progress, triage counts, and changed files.
//! - `glintdiff export` emits structured Markdown, AI-prompt, or JSON review feedback.
//! - `glintdiff sync` fetches GitHub PR metadata and linked Jira/Confluence issues into SQLite cache.
//! - `glintdiff autolink` manages the issue link patterns (autolink references).
//! - `glintdiff issue` shows, pins or clears the review's primary issue.
//! - `glintdiff ask` / `glintdiff review` put a question to the configured review assistant.
//! - `glintdiff mcp` runs the stdio MCP server for coding-agent review handoff.
#![forbid(unsafe_code)]

use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand, ValueEnum};

use glintdiff_core::ReviewWorkspace;
use glintdiff_core::assistant::{
    AssistantEvent, PromptContext, QuickAction, ToolSettings, mcp_server_command,
    run_configured_turn,
};
use glintdiff_core::autolinks::{Autolink, Upsert};
use glintdiff_core::cli_args::{self, QueueSelection, ReviewArgs, ReviewSelection};
use glintdiff_core::comment_time::Clock;
use glintdiff_core::config::{AppConfig, UpdateChannel};
use glintdiff_core::config_paths::ConfigPaths;
use glintdiff_core::crash;
use glintdiff_core::export::{ExportFormat, ExportOptions, ExportProgress, render_export};
use glintdiff_core::git::DiffTarget;
use glintdiff_core::issue_links::{self, IssueLinks, IssueLinksConfig, PatternSource};
use glintdiff_core::providers::ExternalReviewContext;
use glintdiff_core::pull_request::{
    open_pull_request, review_branch, review_phrase, review_title, without_pull_request,
};
use glintdiff_core::references::IssuePin;
use glintdiff_core::review_scope::scope_note;
use glintdiff_core::updates::{
    self, APP_NAME, ARTIFACT_NAME, ManifestBuildInput, UpdateCheckOutcome, UpdateCheckRequest,
    UpdateProduct, UpdateStatus,
};
use glintdiff_core::visible_text::one_line;

#[derive(Parser, Debug)]
#[command(
    name = "glintdiff",
    version = glintdiff_core::APP_VERSION,
    about = "Fast, low-memory Git branch code review for the terminal"
)]
struct Cli {
    /// The switches shared with `glintdiff-gui`; they are defined once, in `cli_args`.
    #[command(flatten)]
    review: ReviewArgs,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum CliExportFormat {
    Markdown,
    AiPrompt,
    Json,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Print branch review progress, triage buckets, and changed file stats.
    Summary {
        /// Output machine-readable JSON instead of human text.
        #[arg(long)]
        json: bool,
    },
    /// Export review comments and branch summary (Markdown, AI prompt, or JSON).
    Export {
        #[arg(long, value_enum, default_value_t = CliExportFormat::Markdown)]
        format: CliExportFormat,

        /// Include already-resolved comments in the export.
        #[arg(long)]
        include_resolved: bool,

        /// Write export to a file path instead of stdout.
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
    /// Sync GitHub PR metadata (checks, threads) and linked Atlassian issues into SQLite cache.
    Sync {
        /// Output machine-readable JSON instead of human text.
        #[arg(long)]
        json: bool,
    },
    /// Ask the configured review assistant a question about the current branch.
    Ask {
        /// The question to ask.
        #[arg(required = true)]
        question: Vec<String>,

        /// Focus the question on one changed file (repo-relative path).
        #[arg(long)]
        file: Option<String>,
    },
    /// Have the review assistant review the branch (or one file) and propose draft comments.
    Review {
        /// Review only this changed file (repo-relative path).
        #[arg(long)]
        file: Option<String>,
    },
    /// Manage the issue link patterns (autolink references) of this repository or of all
    /// repositories: a key prefix plus a URL template, as in GitHub's repository settings.
    Autolink {
        #[command(subcommand)]
        command: AutolinkCommands,
    },
    /// Show the issue this review belongs to, or pin, clear or re-deduce it.
    Issue {
        #[command(subcommand)]
        command: Option<IssueCommands>,
    },
    /// Run the stdio MCP server for coding-agent review handoff.
    Mcp,
    /// Pick a pull request from the Review Queue and review it: the open pull requests that
    /// wait for you across repositories, full-screen. Needs no repository; Enter opens the
    /// pull request in its clone among the repositories GlintDiff has opened.
    Queue,
    /// Check GitHub Releases for a newer Ed25519-signed GlintDiff release.
    Update {
        #[command(subcommand)]
        command: Option<UpdateCommands>,

        /// Release channel to check (overrides `[updates] channel`).
        #[arg(long, value_enum)]
        channel: Option<CliUpdateChannel>,

        /// Output machine-readable JSON instead of human text.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum CliUpdateChannel {
    Stable,
    Prerelease,
}

impl From<CliUpdateChannel> for UpdateChannel {
    fn from(value: CliUpdateChannel) -> Self {
        match value {
            CliUpdateChannel::Stable => Self::Stable,
            CliUpdateChannel::Prerelease => Self::Prerelease,
        }
    }
}

#[derive(Subcommand, Debug)]
enum UpdateCommands {
    /// Check GitHub Releases for a newer Ed25519-signed release (default).
    Check {
        /// Release channel to check (overrides `[updates] channel`).
        #[arg(long, value_enum)]
        channel: Option<CliUpdateChannel>,

        /// Output machine-readable JSON instead of human text.
        #[arg(long)]
        json: bool,
    },
    /// Generate and Ed25519-sign a canonical schema 1 `latest.json` manifest from release assets.
    #[command(hide = true)]
    SignManifest {
        #[arg(long)]
        assets_dir: PathBuf,
        #[arg(long)]
        tag: String,
        #[arg(long)]
        version: String,
        #[arg(long)]
        channel: String,
        #[arg(long)]
        sequence: u64,
        #[arg(long)]
        base_url: String,
        #[arg(long)]
        notes_url: Option<String>,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        write_public_key: Option<PathBuf>,
        #[arg(long)]
        ephemeral_dry_run: bool,
    },
    /// Verify Ed25519 signatures (and optionally local asset sizes and SHA-256 digests) of `latest.json`.
    #[command(hide = true)]
    VerifyManifest {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        assets_dir: Option<PathBuf>,
        #[arg(long)]
        public_keys_file: Option<PathBuf>,
    },
    /// Generate a new Ed25519 release signing keypair (base64 seed + public key).
    #[command(hide = true)]
    Keygen,
    /// Fail unless this build embeds every given release signing public key (release check).
    #[command(hide = true)]
    CheckKeys {
        /// The public keys the release was built with, separated by commas or whitespace.
        #[arg(long)]
        expect: String,
    },
}

#[derive(Subcommand, Debug)]
enum AutolinkCommands {
    /// List the patterns that apply to the repository, and where each comes from
    List {
        /// List only the patterns for all repositories; works outside a repository
        #[arg(long)]
        all_repositories: bool,

        /// Output machine-readable JSON instead of a table: the fields GitHub's API uses, with
        /// `source` (`repository`, `host`, `all_repositories`), `counts` and `note`
        #[arg(long)]
        json: bool,
    },
    /// Add a pattern, or update the one with the same prefix
    Add {
        /// Text before the reference, e.g. `PROJ-` (1-32 characters, no whitespace)
        prefix: String,

        /// Link target, an http(s) URL containing `<num>` where the reference goes,
        /// e.g. https://jira.example.com/browse/PROJ-<num>
        url_template: String,

        /// The reference may contain letters as well as digits (default: digits only)
        #[arg(long)]
        alphanumeric: bool,

        /// For all repositories, in the settings, instead of this repository only; works
        /// outside a repository
        #[arg(long)]
        all_repositories: bool,
    },
    /// Remove the pattern with this prefix
    Remove {
        /// Prefix of the pattern to remove
        prefix: String,

        /// The pattern for all repositories instead of the one of this repository; works
        /// outside a repository
        #[arg(long)]
        all_repositories: bool,
    },
    /// Import patterns from GitHub's repository settings, or from a file in the format
    /// GitHub's API returns
    Import {
        /// JSON file holding the array that GitHub's list-autolinks endpoint returns
        #[arg(
            value_name = "FILE",
            conflicts_with = "github",
            required_unless_present = "github"
        )]
        file: Option<PathBuf>,

        /// Read the autolink references of the repository's GitHub remote, with the GitHub
        /// credentials glintdiff already uses (needs admin access to the repository)
        #[arg(long)]
        github: bool,

        /// Make the stored set equal the imported one (default: merge by prefix)
        #[arg(long)]
        replace: bool,

        /// Store them for all repositories, in the settings, instead of this repository only
        #[arg(long)]
        all_repositories: bool,
    },
}

#[derive(Subcommand, Debug)]
enum IssueCommands {
    /// Show the primary issue and every other reference, with links and sources (default)
    Show {
        /// Output machine-readable JSON instead of human text.
        #[arg(long)]
        json: bool,
    },
    /// Make this key the review's primary issue, whatever was found
    Pin {
        /// Issue key, e.g. `PROJ-1234` or `#37`
        key: String,
    },
    /// Say the review has no primary issue, whatever was found
    Clear,
    /// Go back to deducing the primary issue from the branch, the pull request and the commits
    Auto,
}

/// `KEY  title [status]  url  (origin)`: one reference as a line of plain text. The URL is
/// printed in full so a terminal can open it.
fn reference_line(
    external: &ExternalReviewContext,
    key: &str,
    url: Option<&str>,
    origin: &str,
) -> String {
    let mut line = key.to_string();
    if let Some(issue) = external.issue(key) {
        line.push_str(&format!(
            "  {} [{}] ({})",
            issue.title,
            issue.state.label(),
            issue.kind_label()
        ));
    }
    if let Some(url) = url {
        line.push_str(&format!("  {url}"));
    }
    line.push_str(&format!("  ({origin})"));
    line
}

/// The review's primary issue and its other references, one per line, each with its link and
/// the source it was found in.
fn issue_lines(external: &ExternalReviewContext) -> Vec<String> {
    let mut lines = Vec::new();
    match (&external.primary_issue, &external.issue_pin) {
        (Some(primary), _) => lines.push(format!(
            "Issue: {}",
            reference_line(
                external,
                &primary.key,
                primary.url.as_deref(),
                &primary.origin_label()
            )
        )),
        (None, IssuePin::Cleared) => lines.push("Issue: none (cleared by you)".to_string()),
        (None, _) => {}
    }
    for (idx, r) in external.related_references().enumerate() {
        let label = if idx == 0 { "Related:" } else { "        " };
        lines.push(format!(
            "{label} {}",
            reference_line(external, &r.key, r.url.as_deref(), &r.sources_label())
        ));
    }
    lines
}

/// Reads the user's settings for a subcommand. When they still come from where macOS kept them
/// before, that is said on stderr, once per run, so stdout stays what the subcommand prints.
fn load_config() -> glintdiff_core::error::Result<AppConfig> {
    note_moved_settings();
    ConfigPaths::resolve().load()
}

/// The note of [`load_config`], for a subcommand that goes on when the settings cannot be read.
fn note_moved_settings() {
    static SAID: std::sync::Once = std::sync::Once::new();
    if let Some(notice) = ConfigPaths::resolve().moved_notice() {
        SAID.call_once(|| eprintln!("note: {notice}"));
    }
}

/// The comment labels of `config`, saying on stderr why an entry of `[comments] labels` was
/// left out or changed.
fn comment_labels(config: &AppConfig) -> glintdiff_core::comment_labels::LabelSet {
    let (labels, warnings) = config.comments.label_set();
    for warning in warnings {
        eprintln!("warning: {warning}");
    }
    labels
}

/// Reads the user's settings for a step before the terminal UI opens. The UI reads them again
/// and says in its status line when they still come from the old macOS file, so nothing is
/// said here: the same sentence would be left on the terminal a second time.
fn load_config_for_tui() -> glintdiff_core::error::Result<AppConfig> {
    ConfigPaths::resolve().load()
}

/// The settings, or the defaults while they cannot be read, which is said on stderr: for a
/// command that works without them.
fn saved_config() -> AppConfig {
    static SAID: std::sync::Once = std::sync::Once::new();
    let (config, problem) = ConfigPaths::resolve().load_or_defaults();
    if let Some(problem) = problem {
        SAID.call_once(|| {
            eprintln!(
                "warning: the settings could not be read, so the defaults are used: {problem}"
            );
        });
    }
    config
}

/// Changes the patterns for all repositories in the settings file as it is now. `change` says
/// what it did, or why it is refused; nothing is written then.
fn change_patterns_for_all<T>(
    change: impl FnOnce(&mut IssueLinksConfig) -> Result<T>,
) -> Result<T> {
    let mut outcome = None;
    let written = ConfigPaths::resolve().update(|config| {
        let before = config.issue_links.clone();
        let done = change(&mut config.issue_links);
        let write = done.is_ok() && config.issue_links != before;
        outcome = Some(done);
        write
    })?;
    if let Some(written) = written.filter(|written| written.saved.moved()) {
        eprintln!("note: {}", written.saved.message());
    }
    outcome.expect("the change is made once")
}

fn run_autolink(repo_path: &Path, command: AutolinkCommands) -> Result<()> {
    let open = || ReviewWorkspace::open(repo_path, None, DiffTarget::BranchAndWorkingTree);
    match command {
        AutolinkCommands::List {
            all_repositories,
            json,
        } => {
            // A list that left them out without a word would be wrong.
            let config = load_config()?;
            let links = if all_repositories {
                IssueLinks {
                    all: config.issue_links,
                    ..IssueLinks::default()
                }
            } else {
                open()?.issue_links(&config.issue_links, config.github.host.as_deref())?
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&patterns_json(&links))?);
            } else {
                print_patterns(&links, all_repositories);
            }
        }
        AutolinkCommands::Add {
            prefix,
            url_template,
            alphanumeric,
            all_repositories,
        } => {
            let link = Autolink {
                key_prefix: prefix,
                url_template,
                is_alphanumeric: alphanumeric,
            };
            let stored = if all_repositories {
                change_patterns_for_all(|links| Ok(links.store(&link)?))?
            } else {
                open()?.store.upsert_autolink(&link)?
            };
            let verb = match stored {
                Upsert::Added => "Added",
                Upsert::Updated => "Updated",
                Upsert::Unchanged => "Already stored:",
            };
            println!(
                "{verb} autolink {} -> {}{}",
                link.key_prefix,
                link.url_template,
                for_all(all_repositories)
            );
        }
        AutolinkCommands::Remove {
            prefix,
            all_repositories,
        } => {
            let removed = if all_repositories {
                change_patterns_for_all(|links| Ok(links.remove(&prefix).is_some()))?
            } else {
                open()?.store.remove_autolink(&prefix)?
            };
            if !removed {
                bail!(
                    "no autolink with the prefix '{prefix}' is stored{}; `glintdiff autolink \
                     list` says where each one comes from",
                    if all_repositories {
                        " for all repositories"
                    } else {
                        " for this repository"
                    }
                );
            }
            println!("Removed autolink {prefix}{}", for_all(all_repositories));
        }
        AutolinkCommands::Import {
            file,
            github,
            replace,
            all_repositories,
        } => {
            let place = if all_repositories {
                PatternSource::AllRepositories
            } else {
                PatternSource::Repository
            };
            let ((links, others), source) = match (file, github) {
                (Some(path), false) => {
                    let text = std::fs::read_to_string(&path)
                        .map_err(|e| anyhow::anyhow!("cannot read {}: {e}", path.display()))?;
                    (
                        issue_links::parse_list(&text, place)?,
                        path.display().to_string(),
                    )
                }
                (None, true) => {
                    note_moved_settings();
                    let config = saved_config();
                    let (repo, links) = open()?.fetch_github_autolinks(&config)?;
                    ((links, 0), format!("GitHub {}/{}", repo.owner, repo.repo))
                }
                _ => bail!("give either a FILE or --github"),
            };
            let stats = if all_repositories {
                change_patterns_for_all(|all| Ok(all.import(&links, replace)?))?
            } else {
                open()?.store.import_autolinks(&links, replace)?
            };
            println!(
                "Imported {} autolinks from {source}{}: {} added, {} updated, {} unchanged, {} removed",
                links.len(),
                for_all(all_repositories),
                stats.added,
                stats.updated,
                stats.unchanged,
                stats.removed
            );
            if others > 0 {
                println!(
                    "Left out {others} {} not {}",
                    if others == 1 {
                        "pattern that is"
                    } else {
                        "patterns that are"
                    },
                    if all_repositories {
                        "for all repositories"
                    } else {
                        "of the repository"
                    }
                );
            }
        }
    }
    Ok(())
}

fn for_all(all_repositories: bool) -> &'static str {
    if all_repositories {
        " for all repositories"
    } else {
        ""
    }
}

/// The patterns as GitHub's API names their fields, with where each comes from, whether it
/// makes links here and why it does not.
fn patterns_json(links: &IssueLinks) -> Vec<serde_json::Value> {
    let host = links.host.host_name();
    links
        .listed()
        .into_iter()
        .map(|pattern| {
            serde_json::json!({
                "key_prefix": pattern.link.key_prefix,
                "url_template": pattern.link.url_template,
                "is_alphanumeric": pattern.link.is_alphanumeric,
                "source": pattern.source,
                "counts": pattern.counts(),
                "note": pattern.why_not(host),
            })
        })
        .collect()
}

fn print_patterns(links: &IssueLinks, only_for_all: bool) {
    let host = links.host.host_name();
    // The rows are the patterns; what a host wrote is made visible before it reaches the
    // terminal.
    let rows: Vec<[String; 4]> = links
        .listed()
        .into_iter()
        .map(|pattern| {
            let from = match pattern.source {
                PatternSource::Repository => "this repository",
                PatternSource::Host => host,
                PatternSource::AllRepositories => "all repositories",
            };
            let kind = if pattern.link.is_alphanumeric {
                "alphanumeric"
            } else {
                "numeric"
            };
            let note = pattern
                .why_not(host)
                .map_or_else(String::new, |why| format!("  ({why})"));
            [
                one_line(&pattern.link.key_prefix),
                kind.to_string(),
                from.to_string(),
                format!(
                    "{}{}",
                    one_line(&pattern.link.url_template),
                    one_line(&note)
                ),
            ]
        })
        .collect();
    if rows.is_empty() {
        let (none, option) = if only_for_all {
            (
                "No autolink patterns are stored for all repositories.",
                " --all-repositories",
            )
        } else {
            ("No autolink patterns are stored.", "")
        };
        println!("{none} Add one with `glintdiff autolink add{option}`.");
    } else {
        let headings = ["PREFIX", "REFERENCE", "FROM", "URL TEMPLATE"].map(str::to_string);
        let width = |column: usize| {
            let cells = rows.iter().chain([&headings]);
            cells
                .map(|row| row[column].chars().count())
                .max()
                .unwrap_or(0)
        };
        let (prefix, kind, from) = (width(0), width(1), width(2));
        for [a, b, c, d] in std::iter::once(&headings).chain(&rows) {
            println!("{a:<prefix$}  {b:<kind$}  {c:<from$}  {d}");
        }
    }
    if !only_for_all {
        println!("{}", one_line(&links.host.status(&Clock::System)));
    }
}

fn run_issue(
    repo_path: &Path,
    cli_base: Option<&str>,
    target: DiffTarget,
    command: IssueCommands,
) -> Result<()> {
    let ws = ReviewWorkspace::open(repo_path, cli_base, target)?;
    let issue_links = saved_config().issue_links;
    let json = match command {
        IssueCommands::Show { json } => json,
        IssueCommands::Pin { key } => {
            if key.trim().is_empty() {
                bail!("the issue key to pin is empty");
            }
            // Store the key as the patterns spell it (`proj-12` becomes `PROJ-12`).
            let external = ws.load_cached_external_context(&issue_links)?;
            let key = external.links.resolve_key(&key).key;
            ws.set_issue_pin(&IssuePin::Pinned(key))?;
            false
        }
        IssueCommands::Clear => {
            ws.set_issue_pin(&IssuePin::Cleared)?;
            false
        }
        IssueCommands::Auto => {
            ws.set_issue_pin(&IssuePin::Auto)?;
            false
        }
    };
    let external = ws.load_cached_external_context(&issue_links)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "branch": review_branch(&ws.context, external.pull_request.as_ref()),
                "primary_issue": external.primary_issue,
                "issue_pin": external.issue_pin,
                "references": external.references,
                "issues": external.issues,
            }))?
        );
        return Ok(());
    }
    let lines = issue_lines(&external);
    if lines.is_empty() {
        println!(
            "No issue reference found in {}, its commits or its pull request.",
            review_phrase(&ws.context)
        );
    }
    for line in lines {
        println!("{line}");
    }
    Ok(())
}

/// Puts one question to the configured assistant, streaming the answer to stdout and tool
/// activity to stderr. Draft comments it proposes are saved for the reviewer to decide on.
fn run_assistant(
    repo_path: &Path,
    cli_base: Option<&str>,
    target: DiffTarget,
    question: Option<String>,
    file: Option<String>,
) -> Result<()> {
    let config = load_config()?;
    let ws = ReviewWorkspace::open(repo_path, cli_base, target.clone())?;
    let external = ws
        .load_cached_external_context(&config.issue_links)
        .unwrap_or_default();
    let context = PromptContext {
        branch: review_title(&ws.context, external.pull_request.as_ref()).to_string(),
        base_ref: ws.context.base_ref.clone(),
        target_label: ws.target.label(),
        files_on_disk_differ: !ws.target.is_checked_out(),
        focused_path: file,
        primary_issue: external.primary_issue_line(),
        issue_keys: external.issue_keys,
        ..PromptContext::default()
    };
    let question = match question {
        Some(q) => q,
        None => QuickAction::ReviewFile.prompt(&context).unwrap_or_else(|| {
            "Review this branch. Look for bugs, missed edge cases, and error handling or \
             concurrency problems, and propose comments for what you find."
                .to_string()
        }),
    };

    let exe = std::env::current_exe()?;
    let mcp_command = mcp_server_command(&exe, &ws.context.workdir, cli_base, &target, "mcp");
    let cancel = AtomicBool::new(false);
    let mut stdout = io::stdout();
    let settings = ToolSettings {
        labels: comment_labels(&config),
        links: config.issue_links.clone(),
    };
    let result = run_configured_turn(
        &config.assistant,
        &settings,
        &ws,
        &mcp_command,
        &mut None,
        &mut Vec::new(),
        context.question(&question),
        &cancel,
        &mut |event| match event {
            AssistantEvent::TextDelta(text) => {
                let _ = write!(stdout, "{text}");
                let _ = stdout.flush();
            }
            AssistantEvent::ToolCallStarted { summary, .. } => eprintln!("  · {summary}"),
            AssistantEvent::Notice(text) => eprintln!("note: {text}"),
            _ => {}
        },
    );
    println!();
    match result {
        Ok(summary) => {
            if summary.proposals_changed {
                eprintln!(
                    "Draft comments were proposed. Open glintdiff to accept or dismiss them."
                );
            }
            Ok(())
        }
        Err(e) => bail!("{e}"),
    }
}

/// What the command line asks for: the Review Queue's picker, or a review (the TUI or a
/// subcommand) of what the shared switches select.
enum Launch {
    Queue(QueueSelection),
    Update {
        command: Option<Box<UpdateCommands>>,
        channel: Option<CliUpdateChannel>,
        json: bool,
    },
    Review(Box<Cli>, Box<ReviewSelection>),
}

/// Parses the command line. `queue` reads the shared switches its own way: it picks the
/// repository and the pull request, so the switches that choose them are refused.
fn parse_launch<I, T>(argv: I) -> Result<Launch, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let cli = Cli::try_parse_from(argv)?;
    if matches!(cli.command, Some(Commands::Queue)) {
        return cli_args::queue_selection_for::<Cli>(&cli.review).map(Launch::Queue);
    }
    if let Some(Commands::Update {
        command,
        channel,
        json,
    }) = cli.command
    {
        if let Some(switch) = cli.review.review_switch() {
            let mut cmd = <Cli as clap::CommandFactory>::command();
            return Err(cmd.error(
                clap::error::ErrorKind::ArgumentConflict,
                format!("'update' cannot be used with {switch}: it opens no review"),
            ));
        }
        return Ok(Launch::Update {
            command: command.map(Box::new),
            channel,
            json,
        });
    }
    let selection = cli_args::selection_for::<Cli>(&cli.review)?;
    Ok(Launch::Review(Box::new(cli), Box::new(selection)))
}

fn run_update(
    command: Option<UpdateCommands>,
    top_channel: Option<CliUpdateChannel>,
    top_json: bool,
) -> Result<()> {
    match command {
        None => run_update_check(top_channel, top_json),
        Some(UpdateCommands::Check { channel, json }) => {
            run_update_check(channel.or(top_channel), json || top_json)
        }
        Some(UpdateCommands::SignManifest {
            assets_dir,
            tag,
            version,
            channel,
            sequence,
            base_url,
            notes_url,
            output,
            write_public_key,
            ephemeral_dry_run,
        }) => {
            let secret_seed = match std::env::var("GLINTDIFF_UPDATE_SIGNING_KEY") {
                Ok(raw) if !raw.trim().is_empty() => updates::decode_key_base64(&raw)?,
                _ if ephemeral_dry_run => updates::generate_keypair_seed()?,
                _ => bail!(
                    "GLINTDIFF_UPDATE_SIGNING_KEY environment variable is required to sign a release manifest"
                ),
            };
            let targets = updates::collect_release_targets(&assets_dir, &tag, &base_url)?;
            let manifest_json = updates::build_and_sign_manifest(
                &ManifestBuildInput {
                    app: APP_NAME.to_string(),
                    artifact: ARTIFACT_NAME.to_string(),
                    channel,
                    sequence,
                    version,
                    rollout_percent: 100,
                    required: false,
                    notes: notes_url,
                    targets,
                },
                &secret_seed,
            )?;
            if let Some(parent) = output.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&output, &manifest_json)?;
            let pub_key = updates::public_key_from_secret(&secret_seed);
            let pub_b64 = updates::encode_base64(&pub_key);
            if let Some(pub_path) = write_public_key {
                if let Some(parent) = pub_path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&pub_path, format!("{pub_b64}\n"))?;
            }
            println!(
                "Signed {} ({} bytes) with public key {}",
                output.display(),
                manifest_json.len(),
                pub_b64
            );
            Ok(())
        }
        Some(UpdateCommands::VerifyManifest {
            manifest,
            assets_dir,
            public_keys_file,
        }) => {
            let body = std::fs::read_to_string(&manifest)?;
            let parsed = updates::parse_manifest(
                &body,
                "https://github.com/niklasfp/glintdiff/releases/latest/download/latest.json",
            )?;
            let keys = match public_keys_file {
                Some(path) => {
                    let raw = std::fs::read_to_string(&path)?;
                    updates::parse_public_keys(&raw)?
                }
                None => updates::trusted_public_keys(),
            };
            updates::verify_manifest_all_targets(&parsed, &keys)?;
            if let Some(dir) = assets_dir {
                updates::verify_manifest_assets(&parsed, &dir)?;
            }
            println!(
                "Verified {} ({} targets, channel {}, sequence {})",
                manifest.display(),
                parsed.release.targets.len(),
                parsed.channel,
                parsed.sequence
            );
            Ok(())
        }
        Some(UpdateCommands::CheckKeys { expect }) => {
            let count = updates::check_embedded_keys(&expect)?;
            println!(
                "{count} release signing public key(s) embedded, every expected one among them"
            );
            Ok(())
        }
        Some(UpdateCommands::Keygen) => {
            let seed = updates::generate_keypair_seed()?;
            let pub_key = updates::public_key_from_secret(&seed);
            println!(
                "GLINTDIFF_UPDATE_SIGNING_KEY={}",
                updates::encode_base64(&seed)
            );
            println!(
                "GLINTDIFF_UPDATE_PUBLIC_KEYS={}",
                updates::encode_base64(&pub_key)
            );
            Ok(())
        }
    }
}

fn run_update_check(channel_override: Option<CliUpdateChannel>, json: bool) -> Result<()> {
    let config = load_config().unwrap_or_default();
    let channel = channel_override
        .map(UpdateChannel::from)
        .unwrap_or(config.updates.channel);
    let paths = ConfigPaths::resolve();
    let req = UpdateCheckRequest::for_current(
        UpdateProduct::Cli,
        channel,
        false,
        paths.updates_state_file().map(Path::to_path_buf),
    );
    match updates::check_for_updates(&req) {
        Ok(outcome) => {
            if json {
                println!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                for line in update_check_lines(&outcome) {
                    println!("{line}");
                }
            }
            Ok(())
        }
        Err(err) => {
            if json {
                let payload = serde_json::json!({
                    "error": err.message,
                    "kind": format!("{:?}", err.kind),
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                eprintln!(
                    "{}",
                    UpdateStatus::Error {
                        message: err.message.clone()
                    }
                    .status_line()
                );
            }
            std::process::exit(1);
        }
    }
}

/// What `glintdiff update` prints for a check that got an answer.
fn update_check_lines(outcome: &UpdateCheckOutcome) -> Vec<String> {
    let status = UpdateStatus::from_outcome(outcome.clone());
    match outcome {
        UpdateCheckOutcome::UpToDate { .. } => {
            let mut lines = vec![status.status_line()];
            lines.extend(status.detail_line());
            lines
        }
        UpdateCheckOutcome::Available(up) => vec![
            status.status_line(),
            format!("Release: {}", up.release_url),
            format!("Download: {}", up.download_url),
            up.upgrade_hint.clone(),
        ],
        // The apps' wording points at their Settings; here it is a switch and a config key.
        UpdateCheckOutcome::NoStableRelease { .. } => {
            let mut lines = vec![
                updates::NO_STABLE_RELEASE.to_string(),
                updates::NO_STABLE_RELEASE_CLI_HINT.to_string(),
            ];
            lines.extend(status.detail_line());
            lines
        }
    }
}

/// `glintdiff queue`: the picker, then the review of the pull request picked.
fn run_queue(selection: QueueSelection) -> Result<()> {
    let paths = ConfigPaths::resolve();
    crash::install(
        glintdiff_tui::CRASH_APP,
        paths.crash_dir().map(Path::to_path_buf),
        Some(glintdiff_tui::restore_terminal_after_panic),
    );
    glintdiff_tui::run_queue(selection.theme)?;
    // It ended normally: a panic it had was caught, and is no crash.
    crash::discard_reports_of_this_run();
    Ok(())
}

fn main() -> Result<()> {
    let (cli, selection) = match parse_launch(std::env::args_os()).unwrap_or_else(|err| err.exit())
    {
        Launch::Queue(selection) => return run_queue(selection),
        Launch::Update {
            command,
            channel,
            json,
        } => return run_update(command.map(|command| *command), channel, json),
        Launch::Review(cli, selection) => (*cli, *selection),
    };
    // Only the terminal UI keeps crash reports: a subcommand's panic is said on stderr, where a
    // script or an agent reads it, and one that only met a closed pipe (`summary | head`) is no
    // crash to offer the next time. The TUI gives the terminal back before anything is printed.
    if cli.command.is_none() {
        let paths = ConfigPaths::resolve();
        crash::install(
            glintdiff_tui::CRASH_APP,
            paths.crash_dir().map(Path::to_path_buf),
            Some(glintdiff_tui::restore_terminal_after_panic),
        );
        crash::note_repository_path(&selection.repo_path());
    }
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

    // `--view` picks a view of the interactive app. A subcommand that is not one refuses it.
    if cli.command.is_some() && cli.review.view.is_some() {
        let mut command = <Cli as clap::CommandFactory>::command();
        let err = command.error(
            clap::error::ErrorKind::ArgumentConflict,
            "'--view <VIEW>' can only be used when the terminal app opens: this command is not one",
        );
        err.exit();
    }

    // `--pr`: look the pull request up and fetch it, then review it like any other target.
    // Progress goes to stderr, so `mcp` and the JSON outputs keep stdout to themselves.
    let mut startup_notice = None;
    let target = match pr {
        Some(reference) => {
            let config = if cli.command.is_none() {
                load_config_for_tui()
            } else {
                load_config()
            }
            .unwrap_or_default();
            eprintln!("Fetching pull request {reference}...");
            let opened =
                open_pull_request(&repo_path, &reference, &config, &AtomicBool::new(false))?;
            eprintln!("{}", opened.summary());
            startup_notice = Some(opened.summary());
            opened.target.with_part(part)
        }
        None => target,
    };

    match cli.command {
        None => {
            glintdiff_tui::run_tui(&repo_path, base, target, theme, startup_notice, view)?;
            // It ended normally: a panic it had was caught, and is no crash.
            crash::discard_reports_of_this_run();
        }
        Some(Commands::Summary { json }) => {
            let ws = ReviewWorkspace::open(&repo_path, base.as_deref(), target)?;
            let (entries, summary) = ws.load_file_entries()?;
            let external = ws
                .load_cached_external_context(&saved_config().issue_links)
                .unwrap_or_default();
            if json {
                let payload = serde_json::json!({
                    // For a pull request review this is the pull request's head branch.
                    "branch": review_branch(&ws.context, external.pull_request.as_ref()),
                    "base_ref": ws.context.base_ref,
                    "target": ws.target.label(),
                    // Which part of the review the files are, when they are not all of it.
                    "shown": scope_note(&ws.target, &ws.context, &summary),
                    "total_files": summary.total_files,
                    "reviewed_files": summary.reviewed_files,
                    "stale_files": summary.stale_files,
                    "flagged_files": summary.flagged_files,
                    "open_comments": summary.open_comments,
                    "addressed_comments": summary.addressed_comments,
                    "additions": summary.total_additions,
                    "deletions": summary.total_deletions,
                    "pull_request": external.pull_request,
                    "primary_issue": external.primary_issue,
                    "references": external.references,
                    "issue_keys": external.issue_keys,
                    "issues": external.issues,
                    "files": entries.iter().map(|e| e.summary_json()).collect::<Vec<_>>()
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                println!(
                    "GlintDiff — {} -> {} [{}]",
                    ws.context.branch_name,
                    ws.context.base_ref,
                    ws.target.label()
                );
                if let Some(ref pr) = external.pull_request {
                    println!(
                        "PR #{}: {} [{}] ({} checks · {} threads) {}",
                        pr.number,
                        pr.title,
                        pr.state,
                        pr.checks.len(),
                        pr.threads.len(),
                        pr.url
                    );
                    for note in pr.discussion.notes() {
                        println!("{note}");
                    }
                }
                for line in issue_lines(&external) {
                    println!("{line}");
                }
                let note = scope_note(&ws.target, &ws.context, &summary);
                if let Some(note) = note.filter(|_| !ws.target.is_checked_out()) {
                    println!("{note}");
                }
                println!(
                    "Progress: {}/{} reviewed · {} stale · {} flagged · {} open / {} addressed notes (+{} -{})",
                    summary.reviewed_files,
                    summary.total_files,
                    summary.stale_files,
                    summary.flagged_files,
                    summary.open_comments,
                    summary.addressed_comments,
                    summary.total_additions,
                    summary.total_deletions
                );
                for entry in &entries {
                    // A submodule pointer has no lines to count: its row says where the
                    // pointer went. A file that shares its path with one says both.
                    let lines = format!("+{} -{}", entry.stat.additions, entry.stat.deletions);
                    let change = match entry.stat.submodule_summary() {
                        Some(pointer) if entry.stat.is_submodule() => pointer,
                        Some(pointer) => format!("{lines} ({pointer})"),
                        None => lines,
                    };
                    println!(
                        "  [{}] {} {:<30} {:<40} {}",
                        entry.badge(),
                        entry.stat.kind.badge(),
                        entry.effective_bucket.label(),
                        entry.stat.path,
                        change
                    );
                }
            }
        }
        Some(Commands::Sync { json }) => {
            note_moved_settings();
            let config = saved_config();
            let ws = ReviewWorkspace::open(&repo_path, base.as_deref(), target)?;
            let report = ws.sync_external_context(&config)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "GlintDiff Sync — {} -> {}",
                    ws.context.branch_name, ws.context.base_ref
                );
                match &report.context.pull_request {
                    Some(pr) => {
                        println!(
                            "  PR #{}: {} [{}] ({} checks, {} threads) {}",
                            pr.number,
                            pr.title,
                            pr.state,
                            pr.checks.len(),
                            pr.threads.len(),
                            pr.url
                        );
                        for note in pr.discussion.notes() {
                            println!("  {note}");
                        }
                    }
                    // Why it was not looked for is among the warnings.
                    None if without_pull_request(&ws.context, &ws.target).is_some() => {
                        println!("  PR: not looked up for {}", review_phrase(&ws.context));
                    }
                    None => println!("  PR: none found for {}", review_phrase(&ws.context)),
                }
                let lines = issue_lines(&report.context);
                if lines.is_empty() {
                    println!("  Issues: none detected in branch, commits or pull request");
                }
                for line in lines {
                    println!("  {line}");
                }
                for warn in &report.warnings {
                    eprintln!("warning: {warn}");
                }
            }
        }
        Some(Commands::Export {
            format,
            include_resolved,
            output,
        }) => {
            let ws = ReviewWorkspace::open(&repo_path, base.as_deref(), target)?;
            let (entries, summary) = ws.load_file_entries()?;
            let comments = ws.store.list_comments(ws.session.id, None)?;
            let config = saved_config();
            let external = ws
                .load_cached_external_context(&config.issue_links)
                .unwrap_or_default();
            let file_pairs: Vec<_> = entries.iter().map(|e| (&e.stat, e.status)).collect();
            let opts = ExportOptions {
                format: match format {
                    CliExportFormat::Markdown => ExportFormat::Markdown,
                    CliExportFormat::AiPrompt => ExportFormat::AiPrompt,
                    CliExportFormat::Json => ExportFormat::Json,
                },
                include_resolved,
                include_file_summary: true,
                labels: comment_labels(&config),
                progress: Some(ExportProgress::of(
                    &ws.target,
                    &ws.context,
                    &summary,
                    &entries,
                )),
                ..ExportOptions::default()
            };
            let rendered = render_export(&ws.context, &file_pairs, &comments, &external, &opts)?;
            if let Some(out_path) = output {
                std::fs::write(&out_path, rendered)?;
            } else {
                print!("{rendered}");
            }
        }
        Some(Commands::Ask { question, file }) => {
            run_assistant(
                &repo_path,
                base.as_deref(),
                target,
                Some(question.join(" ")),
                file,
            )?;
        }
        Some(Commands::Review { file }) => {
            run_assistant(&repo_path, base.as_deref(), target, None, file)?;
        }
        Some(Commands::Autolink { command }) => {
            run_autolink(&repo_path, command)?;
        }
        Some(Commands::Issue { command }) => {
            run_issue(
                &repo_path,
                base.as_deref(),
                target,
                command.unwrap_or(IssueCommands::Show { json: false }),
            )?;
        }
        // Answered before a repository is looked at.
        Some(Commands::Queue) => unreachable!("`queue` is launched on its own"),
        Some(Commands::Update { .. }) => unreachable!("`update` is launched on its own"),
        Some(Commands::Mcp) => {
            let stdin = io::stdin();
            let stdout = io::stdout();
            let settings = glintdiff_mcp::SavedSettings::new(ConfigPaths::resolve());
            glintdiff_mcp::run_stdio_server(
                &repo_path,
                base.as_deref(),
                &target,
                &|| settings.read(),
                BufReader::new(stdin.lock()),
                stdout.lock(),
            )?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;
    use glintdiff_core::cli_args::conformance;

    use super::*;

    fn select(args: &[&str]) -> Result<ReviewSelection, clap::Error> {
        let argv = std::iter::once("glintdiff").chain(args.iter().copied());
        match parse_launch(argv)? {
            Launch::Review(_, selection) => Ok(*selection),
            Launch::Queue(_) | Launch::Update { .. } => {
                panic!("{args:?} selected non-review launch")
            }
        }
    }

    #[test]
    fn the_queue_subcommand_conforms_to_the_shared_definition() {
        conformance::check_queue(|args| {
            let argv = std::iter::once("glintdiff").chain(args.iter().copied());
            match parse_launch(argv)? {
                Launch::Queue(selection) => Ok(selection),
                Launch::Review(..) | Launch::Update { .. } => {
                    panic!("{args:?} did not select the queue")
                }
            }
        });
    }

    #[test]
    fn shared_switches_conform_to_the_shared_definition() {
        conformance::check(&Cli::command(), select);
    }

    #[test]
    fn shared_switches_mean_the_same_after_a_subcommand() {
        conformance::check_after_subcommand(&Cli::command(), |args| {
            select(&[&["summary"], args].concat())
        });
    }

    #[test]
    fn a_stable_channel_without_releases_points_at_the_prerelease_switch() {
        let lines = update_check_lines(&UpdateCheckOutcome::NoStableRelease {
            current_version: "0.1.0-alpha.5".to_string(),
        });
        assert_eq!(lines[0], "There is no stable release yet.");
        let text = lines.join("\n");
        assert!(
            text.contains("glintdiff update --channel prerelease"),
            "{text}"
        );
        assert!(text.contains("v0.1.0-alpha.5"), "{text}");
        assert!(!text.contains("failed"), "{text}");
        // The apps' Settings are no place to send a terminal reader.
        assert!(!text.contains("Settings"), "{text}");
    }
}
