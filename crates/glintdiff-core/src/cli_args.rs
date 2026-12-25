//! Command-line switches shared by the `glintdiff` and `glintdiff-gui` binaries.
//!
//! [`ReviewArgs`] is the one definition of the switches that select what to review and how it is
//! shown: their names, values, help text and parse errors. Each binary flattens it into its own
//! clap parser and reads the result through [`parse_from`], which also applies the conflict rules
//! in [`ReviewArgs::selection`]. Switches that only make sense in one binary stay in that binary.
//!
//! # Adding a shared switch
//!
//! Everything is in this file:
//!
//! 1. Add a field to [`ReviewArgs`]. Its doc comment is the `--help` text in both binaries.
//! 2. Add what it selects to [`ReviewSelection`] and fill it in [`ReviewArgs::selection`], which
//!    is also where a combination that makes no sense is rejected.
//! 3. Add command lines that must be accepted and rejected to [`conformance::cases`]. Both
//!    binaries run those cases against their own parser, so neither can drift from the other.
//!
//! The binaries pick the new switch up from the flattened [`ReviewArgs`]. Each names every
//! [`ReviewSelection`] field where it reads the selection, so it stops compiling until it uses
//! the new one.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use clap::error::ErrorKind;
use clap::{Args, CommandFactory, Parser, ValueEnum};

use crate::git::DiffTarget;
use crate::pull_request::{PullRequestKey, PullRequestRef};
use crate::review_scope::RangePart;
use crate::theme::BUILTIN_THEME_IDS;
use crate::workspace_view::WorkspaceView;

/// The switches both binaries accept, with the same meaning in each.
#[derive(Args, Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewArgs {
    /// Path inside the Git repository (defaults to the current directory).
    #[arg(long, global = true, value_name = "PATH")]
    pub repo: Option<PathBuf>,

    /// Explicit base Git ref (overrides saved per-branch base / origin/HEAD / main).
    #[arg(long, global = true, value_name = "REF")]
    pub base: Option<String>,

    /// Initial diff mode.
    #[arg(long, global = true, value_enum, value_name = "MODE", default_value_t)]
    pub mode: DiffMode,

    /// Commit to review. Required by `--mode commit` and only valid with it.
    #[arg(long, global = true, value_name = "REV")]
    pub commit: Option<String>,

    /// Pull request to review without checking it out: its number (123), owner/repo#123, or
    /// its URL. It is fetched from the matching Git remote and compared with its base branch.
    #[arg(long, global = true, value_name = "PR")]
    pub pr: Option<PullRequestRef>,

    /// Head revision of a review that is not the checked-out branch. The apps use it to hand an
    /// already fetched pull request to their MCP server, which must not fetch again.
    #[arg(long, global = true, value_name = "REV", hide = true)]
    pub head: Option<String>,

    /// The review's session name, when it is not its head: the name of a comparison with
    /// another worktree's branch. The apps hand it to their MCP server with `--head`.
    #[arg(long, global = true, value_name = "NAME", hide = true)]
    pub review_name: Option<String>,

    #[arg(long, global = true, value_name = "THEME", help = theme_help())]
    pub theme: Option<String>,

    /// Which view to open: the review of the diff target, or the repository browser.
    #[arg(long, value_enum, value_name = "VIEW")]
    pub view: Option<ViewMode>,
}

/// Values of `--view`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum ViewMode {
    /// The changed files of the diff target (default).
    #[default]
    Review,
    /// The repository itself, read-only.
    Repo,
}

impl From<ViewMode> for WorkspaceView {
    fn from(mode: ViewMode) -> Self {
        match mode {
            ViewMode::Review => Self::Review,
            ViewMode::Repo => Self::Repo,
        }
    }
}

/// Values of `--mode`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum DiffMode {
    /// `merge-base(base, HEAD) -> Working Tree` (default).
    #[default]
    Branch,
    /// `merge-base(base, HEAD) -> HEAD`.
    Committed,
    /// `HEAD -> Working Tree`.
    Uncommitted,
    /// Single commit (`parent(rev) -> rev`), named with `--commit <REV>`.
    Commit,
    /// Per-file interdiff since last review pass.
    SinceLastReview,
}

fn theme_help() -> String {
    format!(
        "Color theme: auto, {}, or a custom theme name",
        BUILTIN_THEME_IDS.join(", ")
    )
}

/// What the shared switches select, after the conflict rules have passed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewSelection {
    /// `--repo`, when given. [`ReviewSelection::repo_path`] applies the default.
    pub repo: Option<PathBuf>,
    /// `--base`: overrides the base cascade.
    pub base: Option<String>,
    /// `--mode`, with `--commit` for the single-commit mode, or the range `--head` names.
    ///
    /// With `--pr` this is only the mode that was asked for: the app fetches the pull request
    /// (`pull_request::open_pull_request`) and reviews the target that returns instead.
    pub target: DiffTarget,
    /// `--pr`: the pull request to fetch and review.
    pub pr: Option<PullRequestRef>,
    /// `--theme`: overrides `[ui] theme` for this run.
    pub theme: Option<String>,
    /// `--view`: the view the app opens in.
    pub view: WorkspaceView,
}

impl ReviewSelection {
    /// The path to open the repository from: `--repo`, or the current directory.
    pub fn repo_path(&self) -> PathBuf {
        self.repo
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }

    /// The part of the pull request `--pr` names that is asked for with `--mode`: for the
    /// target the app has fetched ([`DiffTarget::with_part`]).
    pub fn range_part(&self) -> RangePart {
        self.target.range_part()
    }
}

/// A combination of shared switches that makes no sense together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchConflict(String);

impl SwitchConflict {
    fn new(message: &str) -> Self {
        Self(message.to_string())
    }
}

impl fmt::Display for SwitchConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SwitchConflict {}

impl ReviewArgs {
    /// Applies the conflict rules and turns the switches into what they select.
    ///
    /// Rules that compare one switch with another's value belong here, so both binaries reject
    /// the same command lines with the same message.
    pub fn selection(&self) -> Result<ReviewSelection, SwitchConflict> {
        if self.review_name.is_some() && self.head.is_none() {
            return Err(SwitchConflict::new(
                "'--review-name <NAME>' requires '--head <REV>'",
            ));
        }
        // A pull request or a named head is reviewed from the object database: the mode that
        // is about the working tree does not apply to it. The others show a part of it.
        let ref_only = match (&self.pr, &self.head) {
            (Some(_), Some(_)) => {
                return Err(SwitchConflict::new(
                    "'--pr <PR>' cannot be used with '--head <REV>'",
                ));
            }
            (Some(_), None) => Some("'--pr <PR>'"),
            (None, Some(_)) => Some("'--head <REV>'"),
            (None, None) => None,
        };
        if let Some(switch) = ref_only
            && self.mode == DiffMode::Uncommitted
        {
            return Err(SwitchConflict(format!(
                "{switch} cannot be used with '--mode uncommitted': it is reviewed without the \
                 working tree"
            )));
        }
        let target = match (self.mode, &self.commit) {
            (DiffMode::Commit, Some(rev)) => DiffTarget::SingleCommit { rev: rev.clone() },
            (DiffMode::Commit, None) => {
                return Err(SwitchConflict::new(
                    "'--mode commit' requires '--commit <REV>'",
                ));
            }
            (_, Some(_)) => {
                return Err(SwitchConflict::new(
                    "'--commit <REV>' requires '--mode commit'",
                ));
            }
            (DiffMode::Branch, None) => DiffTarget::BranchAndWorkingTree,
            (DiffMode::Committed, None) => DiffTarget::CommittedOnly,
            (DiffMode::Uncommitted, None) => DiffTarget::UncommittedOnly,
            (DiffMode::SinceLastReview, None) => DiffTarget::SinceLastReview,
        };
        if let Some(head) = &self.head {
            // A pull request head brings its fetched base along; any other head is compared
            // with `--base` or the usual base cascade.
            let base = PullRequestKey::from_head_ref(head)
                .map(|pr| pr.base_ref())
                .unwrap_or_default();
            return Ok(ReviewSelection {
                repo: self.repo.clone(),
                base: self.base.clone(),
                target: DiffTarget::Range {
                    base,
                    head: head.clone(),
                    name: self.review_name.clone(),
                    part: target.range_part(),
                },
                pr: None,
                theme: self.theme.clone(),
                view: self.view.unwrap_or_default().into(),
            });
        }

        Ok(ReviewSelection {
            repo: self.repo.clone(),
            base: self.base.clone(),
            target,
            pr: self.pr.clone(),
            theme: self.theme.clone(),
            view: self.view.unwrap_or_default().into(),
        })
    }
}

/// Parses `argv` (program name first) with a binary's own parser `P`, then applies the shared
/// conflict rules to the [`ReviewArgs`] that `review` picks out of it.
///
/// Both binaries parse through here, so a conflict is reported like any other clap error: on
/// stderr with the binary's usage line and exit code 2 when the caller calls
/// [`clap::Error::exit`].
pub fn parse_from<P, I, T>(
    argv: I,
    review: impl FnOnce(&P) -> &ReviewArgs,
) -> Result<(P, ReviewSelection), clap::Error>
where
    P: Parser,
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let parsed = P::try_parse_from(argv)?;
    let selection = selection_for::<P>(review(&parsed))?;
    Ok((parsed, selection))
}

/// [`ReviewArgs::selection`] for a binary's parser `P`, for a binary that parses first and then
/// decides how to read the shared switches (`glintdiff queue` reads them its own way): a
/// conflict is reported like any other clap error, with the binary's usage line.
pub fn selection_for<P: CommandFactory>(
    review: &ReviewArgs,
) -> Result<ReviewSelection, clap::Error> {
    review
        .selection()
        .map_err(|conflict| conflict_error::<P>(&conflict))
}

fn conflict_error<P: CommandFactory>(conflict: &SwitchConflict) -> clap::Error {
    P::command().error(ErrorKind::ArgumentConflict, conflict)
}

/// What `glintdiff queue` takes of the shared switches. The queue picks the repository and the
/// pull request itself, so only `--theme` applies to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueueSelection {
    /// `--theme`: overrides `[ui] theme` for this run.
    pub theme: Option<String>,
}

impl ReviewArgs {
    /// The first switch given that chooses what to review or the view it opens in, as a message
    /// names it. A subcommand that opens no review refuses these instead of ignoring them.
    pub fn review_switch(&self) -> Option<&'static str> {
        let switches = [
            (self.repo.is_some(), "'--repo <PATH>'"),
            (self.pr.is_some(), "'--pr <PR>'"),
            (self.head.is_some(), "'--head <REV>'"),
            (self.review_name.is_some(), "'--review-name <NAME>'"),
            (self.base.is_some(), "'--base <REF>'"),
            (self.view.is_some(), "'--view <VIEW>'"),
            (
                self.commit.is_some() || self.mode != DiffMode::Branch,
                "'--mode <MODE>' or '--commit <REV>'",
            ),
        ];
        switches
            .into_iter()
            .find_map(|(given, switch)| given.then_some(switch))
    }

    /// The shared switches as `glintdiff queue` reads them: a switch that chooses what to review
    /// is refused, because the queue chooses it.
    pub fn queue_selection(&self) -> Result<QueueSelection, SwitchConflict> {
        if let Some(switch) = self.review_switch() {
            return Err(SwitchConflict(format!(
                "'queue' cannot be used with {switch}: the queue picks the repository and the \
                 pull request"
            )));
        }
        Ok(QueueSelection {
            theme: self.theme.clone(),
        })
    }
}

/// [`ReviewArgs::queue_selection`] for a binary's parser `P`: a conflict is reported like any
/// other clap error, with the binary's usage line.
pub fn queue_selection_for<P: CommandFactory>(
    review: &ReviewArgs,
) -> Result<QueueSelection, clap::Error> {
    review
        .queue_selection()
        .map_err(|conflict| conflict_error::<P>(&conflict))
}

/// Command lines made of shared switches, with what they must do in every binary.
///
/// Each binary has a test that hands its own parser to [`check`], so a binary that drops a
/// shared switch, redefines one, or parses one differently fails its test run.
pub mod conformance {
    use std::path::PathBuf;

    use clap::{Arg, Args, Command};

    use super::{
        DiffTarget, PullRequestRef, QueueSelection, RangePart, ReviewArgs, ReviewSelection,
    };
    use crate::workspace_view::WorkspaceView;

    /// One command line (without the program name) and its required outcome: the selection, or
    /// the error message up to the first blank line.
    pub struct Case {
        pub args: &'static [&'static str],
        pub expect: Result<ReviewSelection, &'static str>,
    }

    fn selects(target: DiffTarget) -> ReviewSelection {
        ReviewSelection {
            repo: None,
            base: None,
            target,
            pr: None,
            theme: None,
            view: WorkspaceView::Review,
        }
    }

    fn selects_pr(reference: &str, target: DiffTarget) -> ReviewSelection {
        let pr: PullRequestRef = reference.parse().expect("a pull request reference");
        ReviewSelection {
            pr: Some(pr),
            ..selects(target)
        }
    }

    /// The cases every binary must pass.
    pub fn cases() -> Vec<Case> {
        let accept = |args, selection| Case {
            args,
            expect: Ok(selection),
        };
        let reject = |args, message| Case {
            args,
            expect: Err(message),
        };
        vec![
            accept(&[], selects(DiffTarget::BranchAndWorkingTree)),
            accept(
                &["--mode", "branch"],
                selects(DiffTarget::BranchAndWorkingTree),
            ),
            accept(&["--mode", "committed"], selects(DiffTarget::CommittedOnly)),
            accept(
                &["--mode", "uncommitted"],
                selects(DiffTarget::UncommittedOnly),
            ),
            accept(
                &["--mode=since-last-review"],
                selects(DiffTarget::SinceLastReview),
            ),
            accept(
                &["--mode", "commit", "--commit", "HEAD~1"],
                selects(DiffTarget::SingleCommit {
                    rev: "HEAD~1".into(),
                }),
            ),
            accept(
                &["--commit=abc123", "--mode=commit"],
                selects(DiffTarget::SingleCommit {
                    rev: "abc123".into(),
                }),
            ),
            accept(
                &[
                    "--repo",
                    "/work/repo",
                    "--base",
                    "origin/main",
                    "--theme",
                    "nord",
                ],
                ReviewSelection {
                    repo: Some(PathBuf::from("/work/repo")),
                    base: Some("origin/main".into()),
                    target: DiffTarget::BranchAndWorkingTree,
                    pr: None,
                    theme: Some("nord".into()),
                    view: WorkspaceView::Review,
                },
            ),
            // A theme name is not validated on the command line: an unknown one falls back with
            // a warning in the app, because custom themes are only known once config is loaded.
            accept(
                &["--theme", "no-such-theme"],
                ReviewSelection {
                    theme: Some("no-such-theme".into()),
                    ..selects(DiffTarget::BranchAndWorkingTree)
                },
            ),
            // The view the app opens in; `review` is the default.
            accept(
                &["--view", "review"],
                selects(DiffTarget::BranchAndWorkingTree),
            ),
            accept(
                &["--view=repo"],
                ReviewSelection {
                    view: WorkspaceView::Repo,
                    ..selects(DiffTarget::BranchAndWorkingTree)
                },
            ),
            reject(
                &["--view", "bogus"],
                "error: invalid value 'bogus' for '--view <VIEW>'\n  [possible values: review, repo]",
            ),
            reject(
                &["--view"],
                "error: a value is required for '--view <VIEW>' but none was supplied\n  [possible values: review, repo]",
            ),
            reject(
                &["--view", "repo", "--view", "review"],
                "error: the argument '--view <VIEW>' cannot be used multiple times",
            ),
            // A pull request, in every form a reference can take. The mode stays what was
            // asked for; the app replaces it with the fetched pull request.
            accept(
                &["--pr", "123"],
                selects_pr("#123", DiffTarget::BranchAndWorkingTree),
            ),
            accept(
                &["--pr=#123"],
                selects_pr("#123", DiffTarget::BranchAndWorkingTree),
            ),
            accept(
                &["--pr", "acme/app#7", "--mode", "committed"],
                selects_pr("acme/app#7", DiffTarget::CommittedOnly),
            ),
            accept(
                &[
                    "--pr",
                    "https://github.example.com/acme/app/pull/7/files?w=1#diff-1",
                    "--base",
                    "origin/release",
                ],
                ReviewSelection {
                    base: Some("origin/release".into()),
                    ..selects_pr(
                        "https://github.example.com/acme/app/pull/7",
                        DiffTarget::BranchAndWorkingTree,
                    )
                },
            ),
            // The head of an already fetched pull request: its fetched base comes with it.
            accept(
                &["--head", "refs/glintdiff/pr/origin/7/head"],
                selects(DiffTarget::Range {
                    base: "refs/glintdiff/pr/origin/7/base".into(),
                    head: "refs/glintdiff/pr/origin/7/head".into(),
                    name: None,
                    part: crate::review_scope::RangePart::All,
                }),
            ),
            accept(
                &[
                    "--head",
                    "feature",
                    "--review-name",
                    "feature (worktree PROJ-9-old)",
                    "--base",
                    "main",
                ],
                ReviewSelection {
                    base: Some("main".into()),
                    ..selects(DiffTarget::Range {
                        base: String::new(),
                        head: "feature".into(),
                        name: Some("feature (worktree PROJ-9-old)".into()),
                        part: crate::review_scope::RangePart::All,
                    })
                },
            ),
            reject(
                &["--review-name", "feature (worktree PROJ-9-old)"],
                "error: '--review-name <NAME>' requires '--head <REV>'",
            ),
            accept(
                &["--head", "feature", "--base", "main", "--mode", "committed"],
                ReviewSelection {
                    base: Some("main".into()),
                    ..selects(DiffTarget::Range {
                        base: String::new(),
                        head: "feature".into(),
                        name: None,
                        part: crate::review_scope::RangePart::All,
                    })
                },
            ),
            reject(
                &["--pr", "not-a-pr"],
                "error: invalid value 'not-a-pr' for '--pr <PR>': 'not-a-pr' is not a pull request: give its number (123 or #123), owner/repo#123, or its URL (https://github.com/owner/repo/pull/123)",
            ),
            reject(
                &["--pr"],
                "error: a value is required for '--pr <PR>' but none was supplied",
            ),
            reject(
                &["--pr", "1", "--pr", "2"],
                "error: the argument '--pr <PR>' cannot be used multiple times",
            ),
            // A part of a pull request: one commit, or what is new since the last review.
            accept(
                &["--pr", "123", "--mode", "commit", "--commit", "abc1234"],
                selects_pr(
                    "#123",
                    DiffTarget::SingleCommit {
                        rev: "abc1234".into(),
                    },
                ),
            ),
            reject(
                &["--pr", "123", "--commit", "abc1234"],
                "error: '--commit <REV>' requires '--mode commit'",
            ),
            reject(
                &["--pr", "123", "--mode", "commit"],
                "error: '--mode commit' requires '--commit <REV>'",
            ),
            reject(
                &["--pr", "123", "--mode", "uncommitted"],
                "error: '--pr <PR>' cannot be used with '--mode uncommitted': it is reviewed without the working tree",
            ),
            accept(
                &["--mode=since-last-review", "--pr=123"],
                selects_pr("#123", DiffTarget::SinceLastReview),
            ),
            accept(
                &["--head", "feature", "--mode", "since-last-review"],
                selects(DiffTarget::Range {
                    base: String::new(),
                    head: "feature".into(),
                    name: None,
                    part: RangePart::SinceReview,
                }),
            ),
            accept(
                &[
                    "--head", "feature", "--mode", "commit", "--commit", "abc1234",
                ],
                selects(DiffTarget::Range {
                    base: String::new(),
                    head: "feature".into(),
                    name: None,
                    part: RangePart::Commit {
                        rev: "abc1234".into(),
                    },
                }),
            ),
            reject(
                &["--head", "feature", "--mode", "uncommitted"],
                "error: '--head <REV>' cannot be used with '--mode uncommitted': it is reviewed without the working tree",
            ),
            reject(
                &["--pr", "123", "--head", "feature"],
                "error: '--pr <PR>' cannot be used with '--head <REV>'",
            ),
            reject(
                &["--mode", "bogus"],
                "error: invalid value 'bogus' for '--mode <MODE>'\n  [possible values: branch, committed, uncommitted, commit, since-last-review]",
            ),
            reject(
                &["--mode"],
                "error: a value is required for '--mode <MODE>' but none was supplied\n  [possible values: branch, committed, uncommitted, commit, since-last-review]",
            ),
            reject(
                &["--repo"],
                "error: a value is required for '--repo <PATH>' but none was supplied",
            ),
            reject(
                &["--base"],
                "error: a value is required for '--base <REF>' but none was supplied",
            ),
            reject(
                &["--commit"],
                "error: a value is required for '--commit <REV>' but none was supplied",
            ),
            reject(
                &["--theme"],
                "error: a value is required for '--theme <THEME>' but none was supplied",
            ),
            reject(
                &["--mode", "branch", "--mode", "committed"],
                "error: the argument '--mode <MODE>' cannot be used multiple times",
            ),
            reject(
                &["--commit", "HEAD~1"],
                "error: '--commit <REV>' requires '--mode commit'",
            ),
            reject(
                &["--mode", "uncommitted", "--commit", "HEAD~1"],
                "error: '--commit <REV>' requires '--mode commit'",
            ),
            reject(
                &["--mode", "commit"],
                "error: '--mode commit' requires '--commit <REV>'",
            ),
        ]
    }

    /// One `queue` command line (without the program name) and its required outcome.
    pub struct QueueCase {
        pub args: &'static [&'static str],
        pub expect: Result<QueueSelection, &'static str>,
    }

    /// The cases a binary with a `queue` subcommand must pass. The shared switches are global,
    /// so they are accepted before and after the subcommand alike.
    pub fn queue_cases() -> Vec<QueueCase> {
        let accept = |args, theme: Option<&str>| QueueCase {
            args,
            expect: Ok(QueueSelection {
                theme: theme.map(str::to_string),
            }),
        };
        let reject = |args, message| QueueCase {
            args,
            expect: Err(message),
        };
        vec![
            accept(&["queue"], None),
            accept(&["queue", "--theme", "nord"], Some("nord")),
            accept(&["--theme=nord", "queue"], Some("nord")),
            // The default mode, named, is no choice of what to review.
            accept(&["queue", "--mode", "branch"], None),
            reject(
                &["queue", "--pr", "123"],
                "error: 'queue' cannot be used with '--pr <PR>': the queue picks the repository and the pull request",
            ),
            reject(
                &["--repo", "/work/repo", "queue"],
                "error: 'queue' cannot be used with '--repo <PATH>': the queue picks the repository and the pull request",
            ),
            reject(
                &["queue", "--base", "main"],
                "error: 'queue' cannot be used with '--base <REF>': the queue picks the repository and the pull request",
            ),
            reject(
                &["queue", "--mode", "committed"],
                "error: 'queue' cannot be used with '--mode <MODE>' or '--commit <REV>': the queue picks the repository and the pull request",
            ),
            reject(
                &["queue", "--commit", "abc123"],
                "error: 'queue' cannot be used with '--mode <MODE>' or '--commit <REV>': the queue picks the repository and the pull request",
            ),
            reject(
                &["queue", "--head", "feature"],
                "error: 'queue' cannot be used with '--head <REV>': the queue picks the repository and the pull request",
            ),
            reject(
                &["queue", "--view", "repo"],
                "error: unexpected argument '--view' found",
            ),
            reject(
                &["queue", "--review-name", "feature (worktree PROJ-9-old)"],
                "error: 'queue' cannot be used with '--review-name <NAME>': the queue picks the repository and the pull request",
            ),
            reject(
                &["queue", "--theme"],
                "error: a value is required for '--theme <THEME>' but none was supplied",
            ),
        ]
    }

    /// Asserts that a binary's `queue` subcommand passes every case in [`queue_cases`].
    /// `parse` runs the binary's real argument handling on a command line (without the program
    /// name) and returns what `queue` selected.
    pub fn check_queue(parse: impl Fn(&[&str]) -> Result<QueueSelection, clap::Error>) {
        for case in queue_cases() {
            let outcome = parse(case.args).map_err(|err| headline(&err));
            let expected = case.expect.map_err(str::to_string);
            assert_eq!(outcome, expected, "command line {:?}", case.args);
        }
    }

    /// Asserts that a binary defines every shared switch exactly as [`ReviewArgs`] does and
    /// passes every case in [`cases`] made of switches that are global, for a binary that
    /// reads them after a subcommand. (`--view` is not global: a subcommand refuses it.)
    pub fn check_after_subcommand(
        command: &Command,
        parse: impl Fn(&[&str]) -> Result<ReviewSelection, clap::Error>,
    ) {
        let reference = ReviewArgs::augment_args(Command::new("reference"));
        for shared in reference.get_arguments() {
            let own = command
                .get_arguments()
                .find(|arg| arg.get_id() == shared.get_id())
                .unwrap_or_else(|| panic!("shared switch `{}` is missing", shared.get_id()));
            assert_eq!(
                definition(own),
                definition(shared),
                "shared switch `{}` is defined differently",
                shared.get_id()
            );
        }

        for case in cases().into_iter().filter(|case| {
            !case
                .args
                .iter()
                .any(|arg| arg == &"--view" || arg.starts_with("--view="))
        }) {
            let outcome = parse(case.args).map_err(|err| headline(&err));
            let expected = case.expect.map_err(str::to_string);
            assert_eq!(outcome, expected, "command line {:?}", case.args);
        }
    }

    /// Asserts that a binary defines every shared switch exactly as [`ReviewArgs`] does and
    /// passes every case in [`cases`].
    ///
    /// `command` is the binary's clap command; `parse` runs the binary's real argument handling
    /// on a command line (without the program name) and returns what it selected.
    pub fn check(
        command: &Command,
        parse: impl Fn(&[&str]) -> Result<ReviewSelection, clap::Error>,
    ) {
        let reference = ReviewArgs::augment_args(Command::new("reference"));
        for shared in reference.get_arguments() {
            let own = command
                .get_arguments()
                .find(|arg| arg.get_id() == shared.get_id())
                .unwrap_or_else(|| panic!("shared switch `{}` is missing", shared.get_id()));
            assert_eq!(
                definition(own),
                definition(shared),
                "shared switch `{}` is defined differently",
                shared.get_id()
            );
        }

        for case in cases() {
            let outcome = parse(case.args).map_err(|err| headline(&err));
            let expected = case.expect.map_err(str::to_string);
            assert_eq!(outcome, expected, "command line {:?}", case.args);
        }

        // An alias or a short flag must behave as the long name does. The definition check
        // above cannot see a binary that handles arguments before clap does and knows only
        // some spellings.
        for (long, other) in spellings(&reference) {
            let as_long = parse(&as_strs(&long)).map_err(|err| headline(&err));
            let as_other = parse(&as_strs(&other)).map_err(|err| headline(&err));
            assert_eq!(as_other, as_long, "{other:?} must behave as {long:?}");
        }
    }

    fn as_strs(args: &[String]) -> Vec<&str> {
        args.iter().map(String::as_str).collect()
    }

    /// For every alias and short flag in `shared`: the command line that uses the long name,
    /// and the same command line in the other spelling.
    pub(super) fn spellings(shared: &Command) -> Vec<(Vec<String>, Vec<String>)> {
        let mut pairs = Vec::new();
        for arg in shared.get_arguments() {
            let Some(long) = arg.get_long() else { continue };
            let value = arg.get_action().takes_values().then(|| {
                arg.get_possible_values()
                    .first()
                    .map_or_else(|| "value".to_string(), |v| v.get_name().to_string())
            });
            let command_line = |switch: String| -> Vec<String> {
                std::iter::once(switch).chain(value.clone()).collect()
            };
            let aliases = arg.get_all_aliases().unwrap_or_default();
            let shorts = arg
                .get_short()
                .into_iter()
                .chain(arg.get_all_short_aliases().unwrap_or_default());
            let others = aliases
                .into_iter()
                .map(|alias| format!("--{alias}"))
                .chain(shorts.map(|short| format!("-{short}")));
            for other in others {
                pairs.push((command_line(format!("--{long}")), command_line(other)));
            }
        }
        pairs
    }

    /// Everything about a switch that a user can observe: its spelling, value, help and default.
    fn definition(arg: &Arg) -> String {
        format!(
            "long={:?} short={:?} aliases={:?} value_names={:?} action={:?} global={} \
             required={} hidden={} defaults={:?} values={:?} help={:?} long_help={:?}",
            arg.get_long(),
            arg.get_short(),
            arg.get_all_aliases(),
            arg.get_value_names(),
            arg.get_action(),
            arg.is_global_set(),
            arg.is_required_set(),
            arg.is_hide_set(),
            arg.get_default_values(),
            arg.get_possible_values()
                .iter()
                .map(|value| (
                    value.get_name().to_string(),
                    value.get_help().map(ToString::to_string)
                ))
                .collect::<Vec<_>>(),
            arg.get_help().map(ToString::to_string),
            arg.get_long_help().map(ToString::to_string),
        )
    }

    /// The error message up to the first blank line: what went wrong, without the usage line.
    fn headline(err: &clap::Error) -> String {
        let rendered = err.render().to_string();
        rendered
            .split("\n\n")
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::assistant::mcp_server_command;

    /// A parser with nothing but the shared switches, standing in for a binary.
    #[derive(Parser, Debug)]
    #[command(name = "reference")]
    struct Reference {
        #[command(flatten)]
        review: ReviewArgs,
    }

    fn parse(args: &[&str]) -> Result<ReviewSelection, clap::Error> {
        let argv = std::iter::once("reference").chain(args.iter().copied());
        parse_from::<Reference, _, _>(argv, |cli| &cli.review).map(|(_, selection)| selection)
    }

    /// A parser with the shared switches and a `queue` subcommand, standing in for `glintdiff`.
    #[derive(Parser, Debug)]
    #[command(name = "reference")]
    struct WithQueue {
        #[command(flatten)]
        review: ReviewArgs,
        #[command(subcommand)]
        command: Option<QueueCommand>,
    }

    #[derive(clap::Subcommand, Debug)]
    enum QueueCommand {
        Queue,
    }

    #[test]
    fn the_queue_subcommand_passes_its_conformance_cases() {
        conformance::check_queue(|args| {
            let argv = std::iter::once("reference").chain(args.iter().copied());
            let parsed = WithQueue::try_parse_from(argv)?;
            assert!(matches!(parsed.command, Some(QueueCommand::Queue)));
            queue_selection_for::<WithQueue>(&parsed.review)
        });
    }

    #[test]
    fn the_shared_definition_passes_its_own_conformance_cases() {
        conformance::check(&Reference::command(), parse);
    }

    #[test]
    fn every_mode_has_a_command_line_that_selects_it() {
        // An absolute path, which on Windows has a drive.
        let repo = Path::new(if cfg!(windows) {
            r"C:\work\repo"
        } else {
            "/work/repo"
        });
        for mode in DiffMode::value_variants() {
            let name = mode.to_possible_value().unwrap().get_name().to_string();
            let mut args = vec!["--mode", name.as_str()];
            if *mode == DiffMode::Commit {
                args.extend(["--commit", "abc123"]);
            }
            let selection = parse(&args).unwrap_or_else(|err| panic!("{name}: {err}"));
            // The command line the assistant builds to start the MCP server from either binary
            // must select the same review when that binary parses it.
            let command = mcp_server_command(
                Path::new("glintdiff"),
                repo,
                Some("origin/main"),
                &selection.target,
                "--mcp",
            );
            let shared: Vec<&str> = command[1..command.len() - 1]
                .iter()
                .map(String::as_str)
                .collect();
            let reparsed = parse(&shared).unwrap_or_else(|err| panic!("{name}: {err}"));
            assert_eq!(reparsed.target, selection.target, "--mode {name}");
            assert_eq!(reparsed.repo.as_deref(), Some(repo));
            assert_eq!(reparsed.base.as_deref(), Some("origin/main"));
        }
    }

    #[test]
    fn a_fetched_pull_request_has_a_command_line_that_reopens_it_without_the_network() {
        let key = PullRequestKey::new("origin", 123).unwrap();
        for base in [None, Some("origin/release")] {
            let command = mcp_server_command(
                Path::new("glintdiff"),
                Path::new("/work/repo"),
                base,
                &key.target(),
                "mcp",
            );
            assert!(
                !command.iter().any(|arg| arg == "--pr"),
                "--pr would fetch again: {command:?}"
            );
            let shared: Vec<&str> = command[1..command.len() - 1]
                .iter()
                .map(String::as_str)
                .collect();
            let reparsed = parse(&shared).unwrap_or_else(|err| panic!("{err}"));
            assert_eq!(reparsed.target, key.target());
            assert_eq!(reparsed.pr, None);
            // A pull request's fetched head derives its base; the app's display name is never
            // sent as a hard base.
            assert_eq!(reparsed.base, None);
            assert!(
                command.iter().all(|arg| arg != "--base"),
                "a pull request range names no base: {command:?}"
            );
        }
    }

    #[test]
    fn help_documents_pr_and_keeps_the_internal_head_switch_out() {
        let help = Reference::command().render_long_help().to_string();
        assert!(help.contains("--pr <PR>"), "{help}");
        assert!(help.contains("without checking it out"), "{help}");
        assert!(!help.contains("--head"), "{help}");
        assert!(!help.contains("--review-name"), "{help}");
    }

    #[test]
    fn conformance_covers_every_alias_and_short_flag() {
        use clap::{Arg, ArgAction, Command};

        // No shared switch has an alias or a short flag today, so build a command that does.
        let command = Command::new("app")
            .arg(
                Arg::new("mode")
                    .long("mode")
                    .short('m')
                    .alias("diff-mode")
                    .value_parser(["branch", "commit"])
                    .action(ArgAction::Set),
            )
            .arg(Arg::new("plain").long("plain").action(ArgAction::Set))
            .arg(
                Arg::new("flag")
                    .long("flag")
                    .short_alias('f')
                    .action(ArgAction::SetTrue),
            );
        let pair = |long: &[&str], other: &[&str]| {
            let owned = |args: &[&str]| args.iter().map(ToString::to_string).collect::<Vec<_>>();
            (owned(long), owned(other))
        };
        assert_eq!(
            conformance::spellings(&command),
            [
                pair(&["--mode", "branch"], &["--diff-mode", "branch"]),
                pair(&["--mode", "branch"], &["-m", "branch"]),
                pair(&["--flag"], &["-f"]),
            ]
        );
        assert!(conformance::spellings(&Reference::command()).is_empty());
    }

    #[test]
    fn a_conflict_is_a_usage_error_naming_the_binary() {
        let err = parse(&["--commit", "abc123"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::ArgumentConflict);
        assert_eq!(err.exit_code(), 2);
        let rendered = err.render().to_string();
        assert!(rendered.contains("Usage: reference"), "{rendered}");
    }

    #[test]
    fn theme_help_lists_every_built_in_theme() {
        let help = theme_help();
        for id in BUILTIN_THEME_IDS {
            assert!(help.contains(id), "{id} missing from: {help}");
        }
    }

    #[test]
    fn repo_path_defaults_to_the_current_directory() {
        let selection = parse(&[]).unwrap();
        assert_eq!(selection.repo_path(), std::env::current_dir().unwrap());
        let selection = parse(&["--repo", "/work/repo"]).unwrap();
        assert_eq!(selection.repo_path(), Path::new("/work/repo"));
    }
}
