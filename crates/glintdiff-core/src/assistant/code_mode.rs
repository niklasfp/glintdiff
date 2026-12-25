//! Code Mode: the assistant as a coding agent in the open worktree, the one narrow exception to
//! the read-only assistant (Core Invariants #2 and #8 in `AGENTS.md`).
//!
//! Everywhere else the assistant reviews: its agent runs in a private directory of its own,
//! every permission request that is not for a review tool is refused, and an edit or command
//! that completes without asking stops it. In Code Mode an agent runs in the checked-out
//! working tree of the open worktree, and every edit, command or network fetch it asks for is
//! shown to the reviewer, who decides. This module holds what both frontends and the launch
//! share about it. It runs in both views of the workspace, and goes on while the reviewer stays
//! in the worktree.
//!
//! - when Code Mode may run at all ([`code_mode_refusal`], the one check, with the sentence the
//!   reviewer is told);
//! - the permission channel between the agent's request and the reviewer's answer
//!   ([`PermissionPrompt`], [`PermissionDecision`], [`PermissionBroker`]);
//! - the reviewer's "Allow edits until you leave this worktree" ([`SessionAllowlist`]) and the rule for
//!   which calls it may answer ([`session_covers`], with the files it never covers,
//!   [`kept_from_session`]);
//! - what a turn changed in the working tree ([`WorkingTreeSnapshot`]).
//!
//! The agent process itself is started by [`super::private_dir::RepoHost`], and the protocol
//! side of the permission channel lives in [`super::acp`].

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use tokio::sync::oneshot;

use crate::config::{AssistantBackend, AssistantConfig};
use crate::git::{DiffTarget, GitRepository};
use crate::link_preview::card_line;
use crate::paths::is_ambiguous_on_windows;
use crate::refs::{BrowseRef, is_read_only_browse};
use crate::shown_file::file_name;

use super::permission_change::{EditText, ProposedChange, one_line};
use super::permission_request::{Detail, OUTSIDE_WORKTREE, RequestValues};

/// What the assistant may do: review read-only, or work on the code with approvals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AssistantMode {
    /// The read-only review assistant: every rule of Core Invariant #8, unchanged.
    #[default]
    ReviewReadOnly,
    /// Code Mode: an agent in the working tree, every change approved by the reviewer.
    Code,
}

impl AssistantMode {
    /// The word the `[Ask | Code]` toggle shows.
    pub fn label(self) -> &'static str {
        match self {
            Self::ReviewReadOnly => "Ask",
            Self::Code => "Code",
        }
    }

    /// The other mode.
    pub fn toggled(self) -> Self {
        match self {
            Self::ReviewReadOnly => Self::Code,
            Self::Code => Self::ReviewReadOnly,
        }
    }
}

/// The badge Code Mode is shown under, in the warning colour of the theme.
pub const CODE_MODE_BADGE: &str = "CODE MODE";

/// The badge Review View's `AI` tab shows in place of the `[Ask | Code]` toggle while Code Mode
/// is allowed and the review is read from the repository's history: there is no working tree of
/// it to change.
pub const READ_ONLY_BADGE: &str = "Read-only";

/// The question box's placeholder in Code Mode, so it never reads like the review assistant's.
pub const CODE_MODE_PLACEHOLDER: &str =
    "Ask the agent to change code: every edit, command and fetch asks you first";

/// The chip a turn that changed the working tree ends with.
pub fn files_modified_chip(count: usize) -> String {
    let noun = if count == 1 { "file" } else { "files" };
    format!("{count} {noun} modified · Review changes →")
}

/// Why Code Mode cannot run here, with the sentence the reviewer is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CodeModeRefusal {
    /// `[assistant] allow_code_mode` is off.
    NotAllowed,
    /// The review is a snapshot read from the object database (a pull request or a
    /// comparison), not the checked-out working tree.
    Snapshot,
    /// Another revision of the repository is being browsed.
    BrowsingRevision,
    /// The repository has no working tree.
    NoWorkingTree,
    /// The worktree's directory is gone, or Git would prune it.
    WorktreeMissing,
    /// The backend is not an ACP agent: headless Claude Code (`claude -p`) or an API.
    Backend,
    /// The ACP agent is not one Code Mode is offered for.
    Agent,
    /// The agent command starts GitHub Copilot CLI with a switch that lets it do more than Code
    /// Mode's rules allow ([`copilot_widening`]).
    CopilotSwitch(CopilotSwitch),
    /// The reviewer has not trusted this worktree for Code Mode yet.
    Untrusted,
    /// The worktree's directory and the trust could not be looked at.
    Unchecked,
}

impl CodeModeRefusal {
    /// Whether the reviewer changes this under Settings → Assistant: the backend, the agent or
    /// the agent's command. Both apps then keep a note in the `AI` tab that leads there.
    pub fn is_assistant_setting(self) -> bool {
        matches!(self, Self::Backend | Self::Agent | Self::CopilotSwitch(_))
    }

    pub fn sentence(self) -> Cow<'static, str> {
        let sentence = match self {
            Self::NotAllowed => {
                "Code Mode is off. Turn on Allow Code Mode under Settings → Assistant to offer it."
            }
            Self::Snapshot => {
                "Code Mode works on the checked-out working tree only, and this review is read \
                 from the repository's history."
            }
            Self::BrowsingRevision => {
                "Code Mode works on the checked-out working tree only, not while another \
                 revision is browsed."
            }
            Self::NoWorkingTree => "Code Mode needs a working tree, and this repository has none.",
            Self::WorktreeMissing => {
                "This worktree's directory is missing or Git would prune it, so Code Mode cannot \
                 run in it."
            }
            Self::Backend => {
                "Code Mode needs an ACP agent: opencode, Codex (codex-acp), GitHub Copilot CLI or \
                 Claude Code's ACP adapter (claude-agent-acp). Headless Claude Code and the \
                 Anthropic and OpenAI-compatible APIs stay read-only. To use Claude Code, pick \
                 Claude Code (ACP adapter) under Settings → Assistant."
            }
            Self::Agent => {
                "Code Mode is offered for opencode, Codex (codex-acp), GitHub Copilot CLI and \
                 Claude Code's ACP adapter (claude-agent-acp), started by their own program name. \
                 Pick one of them as the ACP agent under Settings → Assistant."
            }
            Self::CopilotSwitch(CopilotSwitch::Named { switch, why }) => {
                return Cow::Owned(format!(
                    "Code Mode does not start GitHub Copilot CLI with `{switch}` in its command: \
                     {why}. Take it out of the agent command under Settings → Assistant to use \
                     Code Mode."
                ));
            }
            Self::CopilotSwitch(CopilotSwitch::Combined) => {
                "Code Mode does not start GitHub Copilot CLI with a word in its command that \
                 starts with one dash and has more than one character after it (such as -sC or \
                 -10): Copilot reads such a word as short switches written together, and some of \
                 them let it do more than Code Mode allows. Write each switch on its own under \
                 Settings → Assistant to use Code Mode."
            }
            Self::Untrusted => "This worktree has not been trusted for Code Mode yet.",
            Self::Unchecked => {
                "Could not look at this worktree, so Code Mode stays off. Open the worktree again \
                 to try once more."
            }
        };
        Cow::Borrowed(sentence)
    }
}

/// A switch in the command of GitHub Copilot CLI that lets it do more than Code Mode's rules
/// allow, which Code Mode refuses instead of taking out, so the reviewer knows it is still in
/// the agent command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CopilotSwitch {
    /// One of [`COPILOT_WIDENING`]'s switches, as the table names it, and why it widens.
    Named {
        switch: &'static str,
        why: &'static str,
    },
    /// A word that starts with one dash and has more than one character after it, which Copilot
    /// reads as short switches written together (`-sC/srv/other` as `-s -C /srv/other`).
    Combined,
}

/// Switches of GitHub Copilot CLI (1.0.119, `copilot --help` and the hidden ones it takes) that
/// let it do more than Code Mode's rules allow, each with why.
const COPILOT_WIDENING: &[(&[&str], &str)] = &[
    (
        &[
            "--allow-all",
            "--yolo",
            "--allow-all-tools",
            "--allow-all-paths",
            "--allow-all-urls",
            "--allow-tool",
            "--allow-url",
            "--assisted-approval",
        ],
        "it lets Copilot act without asking you",
    ),
    (
        &[
            "--add-dir",
            "--worktree",
            "-w",
            "--plugin-dir",
            "--trust-folder",
            "-C",
        ],
        "it gives Copilot another folder, or loads configuration that runs code without asking",
    ),
    (
        &["--agent"],
        "a custom agent brings tools and MCP servers of its own",
    ),
    (
        &["--additional-mcp-config", "--enable-mcp-server"],
        "it starts MCP servers Code Mode does not know",
    ),
    (
        &["--autopilot", "--mode"],
        "Code Mode holds the session in the mode that asks before every change",
    ),
];

/// The first word of a Copilot command, after the program, that lets it do more than Code Mode
/// allows: one of [`COPILOT_WIDENING`]'s switches, alone, with `=` and a value, or for a short
/// one with its value written on (`-C/srv/other`); or any other word of one dash and more than
/// one letter, since Copilot's parser reads `-sC/srv/other` as `-s -C /srv/other` and a short
/// switch can hide behind another. Copilot rejects an abbreviated long switch, so none is looked
/// for.
pub(crate) fn copilot_widening(argv: &[String]) -> Option<CopilotSwitch> {
    argv.iter().skip(1).find_map(|word| {
        let named = COPILOT_WIDENING.iter().find_map(|(switches, why)| {
            switches
                .iter()
                .find(|switch| {
                    let short = !switch.starts_with("--");
                    word == *switch
                        || word
                            .strip_prefix(**switch)
                            .is_some_and(|rest| short || rest.starts_with('='))
                })
                .map(|switch| CopilotSwitch::Named { switch, why })
        });
        let combined = word.starts_with('-') && !word.starts_with("--") && word.chars().count() > 2;
        named.or(combined.then_some(CopilotSwitch::Combined))
    })
}

/// Whether a worktree's directory is there to work in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorktreePresence {
    #[default]
    Present,
    /// The directory is gone, or holds no `.git`.
    Missing,
    /// Its `.git` file leads to a Git directory that is gone: Git would prune the worktree.
    Prunable,
}

/// The most of a `.git` file that is read: it holds one line naming a directory.
const MAX_GIT_FILE_BYTES: u64 = 4096;

impl WorktreePresence {
    /// Looks at `workdir` on disk: it must be a directory with a `.git` that is a directory,
    /// or a file whose `gitdir:` line names a Git directory that exists and has a `HEAD`.
    pub fn check(workdir: &Path) -> Self {
        if !workdir.is_dir() {
            return Self::Missing;
        }
        let dot_git = workdir.join(".git");
        let Ok(meta) = std::fs::symlink_metadata(&dot_git) else {
            return Self::Missing;
        };
        if meta.is_dir() {
            return Self::Present;
        }
        if !meta.is_file() || meta.len() > MAX_GIT_FILE_BYTES {
            return Self::Prunable;
        }
        let Ok(text) = std::fs::read_to_string(&dot_git) else {
            return Self::Prunable;
        };
        let Some(target) = text
            .lines()
            .next()
            .and_then(|line| line.strip_prefix("gitdir:"))
            .map(str::trim)
            .filter(|target| !target.is_empty())
        else {
            return Self::Prunable;
        };
        let target = Path::new(target);
        let admin = if target.is_absolute() {
            target.to_path_buf()
        } else {
            workdir.join(target)
        };
        if admin.is_dir() && admin.join("HEAD").is_file() {
            Self::Present
        } else {
            Self::Prunable
        }
    }
}

/// Everything [`code_mode_refusal`] decides on.
#[derive(Clone, Copy, Debug)]
pub struct CodeModeFacts<'a> {
    /// `[assistant] allow_code_mode`.
    pub allow_code_mode: bool,
    pub target: &'a DiffTarget,
    /// The branch, tag or commit Repo View browses instead of the working tree. Any one
    /// refuses Code Mode ([`is_read_only_browse`]), also the commit that is checked out.
    pub browse: Option<&'a BrowseRef>,
    /// The working tree; `None` for a bare repository.
    pub workdir: Option<&'a Path>,
    pub worktree: WorktreePresence,
    pub config: &'a AssistantConfig,
    /// The reviewer trusted this worktree ([`crate::code_mode_trust::CodeModeTrust`]).
    pub trusted: bool,
}

/// Why Code Mode cannot run with these facts, or `None` when it can. The one check: both
/// frontends ask it before they offer Code Mode, and the launch asks it again before an agent
/// is started. Trust is asked last, so a frontend shows its trust question only where nothing
/// else refuses.
pub fn code_mode_refusal(facts: &CodeModeFacts<'_>) -> Option<CodeModeRefusal> {
    if !facts.allow_code_mode {
        return Some(CodeModeRefusal::NotAllowed);
    }
    if BrowseRef::is_target(facts.target) {
        return Some(CodeModeRefusal::BrowsingRevision);
    }
    if !facts.target.is_checked_out() {
        return Some(CodeModeRefusal::Snapshot);
    }
    if is_read_only_browse(facts.browse) {
        return Some(CodeModeRefusal::BrowsingRevision);
    }
    if facts.workdir.is_none() {
        return Some(CodeModeRefusal::NoWorkingTree);
    }
    if facts.worktree != WorktreePresence::Present {
        return Some(CodeModeRefusal::WorktreeMissing);
    }
    if let Err(refusal) = code_mode_agent(facts.config) {
        return Some(refusal);
    }
    if !facts.trusted {
        return Some(CodeModeRefusal::Untrusted);
    }
    None
}

/// What [`code_mode_refusal`] reads from the disk for one working tree: whether its
/// directory is there and whether the reviewer trusted it. Each frontend has them read off its
/// UI thread ([`CodeModeDisk`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskFacts {
    pub worktree: WorktreePresence,
    pub trusted: bool,
}

impl DiskFacts {
    /// Reads them: the worktree's directory and its `.git`, and the trust file.
    pub fn read(workdir: &Path, trust_file: Option<&Path>) -> Self {
        Self {
            worktree: WorktreePresence::check(workdir),
            trusted: crate::code_mode_trust::CodeModeTrust::is_trusted_in(trust_file, workdir),
        }
    }
}

/// What a frontend shows for Code Mode, going by what it knows without the disk and the
/// [`DiskFacts`] read so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeModeState {
    /// Nothing refuses it.
    Ready,
    Refused(CodeModeRefusal),
    /// Nothing else refuses it, and the disk is still being read.
    Checking,
}

/// What the `[Ask | Code]` toggle says while the worktree is being looked at.
pub const CHECKING_WORKTREE: &str = "Checking worktree…";

/// [`code_mode_refusal`] with the disk's part from `disk`: `Some(Some(facts))` once read,
/// `Some(None)` when they could not be read, `None` while they are being read.
/// `facts.worktree` and `facts.trusted` are not looked at.
pub fn code_mode_state(
    facts: &CodeModeFacts<'_>,
    disk: Option<Option<DiskFacts>>,
) -> CodeModeState {
    let with = |worktree, trusted| {
        code_mode_refusal(&CodeModeFacts {
            worktree,
            trusted,
            ..*facts
        })
    };
    match disk {
        Some(Some(read)) => match with(read.worktree, read.trusted) {
            Some(refusal) => CodeModeState::Refused(refusal),
            None => CodeModeState::Ready,
        },
        Some(None) => match with(WorktreePresence::Present, true) {
            Some(refusal) => CodeModeState::Refused(refusal),
            None => CodeModeState::Refused(CodeModeRefusal::Unchecked),
        },
        None => match with(WorktreePresence::Present, true) {
            Some(refusal) => CodeModeState::Refused(refusal),
            None => CodeModeState::Checking,
        },
    }
}

/// The answer of a look at a working tree ([`CodeModeDisk`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskAnswer {
    pub workdir: PathBuf,
    /// `None` when they could not be read: no thread could be started.
    pub facts: Option<DiskFacts>,
    /// The look recorded the reviewer's trust first ([`CodeModeDisk::trust`]).
    pub trusted_now: bool,
    /// Why the trust could not be recorded, as the reviewer is told.
    pub trust_error: Option<String>,
}

#[derive(Debug)]
struct DiskLook {
    workdir: PathBuf,
    answer: std::sync::mpsc::Receiver<DiskAnswer>,
}

/// The [`DiskFacts`] of the working tree a frontend shows, read on a thread of their own
/// (`glintdiff-code-mode-check`), never on the UI thread. One per frontend: it looks when it
/// is asked to keep the facts of a working tree it does not have ([`CodeModeDisk::keep`],
/// called while Code Mode is allowed and the review is of the checked-out worktree; anything
/// else forgets them, and so does a turn that ended with an error ([`CodeModeDisk::forget`]), so
/// they are read again), and after the reviewer trusted one ([`CodeModeDisk::trust`]). The
/// launch reads them once more on the turn's own thread.
#[derive(Debug, Default)]
pub struct CodeModeDisk {
    known: Option<(PathBuf, Option<DiskFacts>)>,
    look: Option<DiskLook>,
}

impl CodeModeDisk {
    /// What is known about `workdir`: `Some(Some(_))` read, `Some(None)` could not be read,
    /// `None` not yet.
    pub fn facts(&self, workdir: &Path) -> Option<Option<DiskFacts>> {
        match &self.known {
            Some((known, facts)) if known == workdir => Some(*facts),
            _ => None,
        }
    }

    /// Whether a look is on its way.
    pub fn is_checking(&self) -> bool {
        self.look.is_some()
    }

    /// Keeps the facts of `workdir` known: starts a look when they are not and none is on its
    /// way for it. `None` forgets everything, and drops a look on its way.
    pub fn keep(
        &mut self,
        workdir: Option<&Path>,
        trust_file: Option<&Path>,
        notify: impl FnOnce() + Send + 'static,
    ) {
        let Some(workdir) = workdir else {
            self.known = None;
            self.look = None;
            return;
        };
        let looking = self
            .look
            .as_ref()
            .is_some_and(|look| look.workdir == workdir);
        if self.facts(workdir).is_none() && !looking {
            self.start(workdir, trust_file.map(Path::to_path_buf), None, notify);
        }
    }

    /// The facts may not hold any more, so [`Self::keep`] reads them again: a turn was refused
    /// or failed, and the trust may have been taken back in another GlintDiff. A look on its
    /// way goes on.
    pub fn forget(&mut self) {
        self.known = None;
    }

    /// Records the reviewer's trust of `workdir` in `trust_file` and reads its facts again, on
    /// the thread; replaces any look on its way.
    pub fn trust(
        &mut self,
        workdir: &Path,
        trust_file: &Path,
        now: chrono::DateTime<chrono::Utc>,
        notify: impl FnOnce() + Send + 'static,
    ) {
        self.start(workdir, Some(trust_file.to_path_buf()), Some(now), notify);
    }

    fn start(
        &mut self,
        workdir: &Path,
        trust_file: Option<PathBuf>,
        trust_at: Option<chrono::DateTime<chrono::Utc>>,
        notify: impl FnOnce() + Send + 'static,
    ) {
        let (send, answer) = std::sync::mpsc::channel();
        let workdir = workdir.to_path_buf();
        let thread_workdir = workdir.clone();
        let thread_send = send.clone();
        let started = std::thread::Builder::new()
            .name("glintdiff-code-mode-check".to_string())
            .spawn(move || {
                let trust_error = match (trust_at, &trust_file) {
                    (Some(now), Some(file)) => {
                        crate::code_mode_trust::CodeModeTrust::trust(file, &thread_workdir, now)
                            .err()
                            .map(|e| e.to_string())
                    }
                    _ => None,
                };
                let facts = DiskFacts::read(&thread_workdir, trust_file.as_deref());
                let _ = thread_send.send(DiskAnswer {
                    workdir: thread_workdir,
                    facts: Some(facts),
                    trusted_now: trust_at.is_some(),
                    trust_error,
                });
                notify();
            });
        if started.is_err() {
            let _ = send.send(DiskAnswer {
                workdir: workdir.clone(),
                facts: None,
                trusted_now: trust_at.is_some(),
                trust_error: trust_at
                    .map(|_| "no thread could be started to record it".to_string()),
            });
        }
        self.look = Some(DiskLook { workdir, answer });
    }

    /// The answer of the look on its way, once it is there; it is then what is known.
    pub fn poll(&mut self) -> Option<DiskAnswer> {
        let answer = self.look.as_ref()?.answer.try_recv();
        let answer = match answer {
            Ok(answer) => answer,
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                let look = self.look.take()?;
                DiskAnswer {
                    workdir: look.workdir,
                    facts: None,
                    trusted_now: false,
                    trust_error: None,
                }
            }
        };
        self.look = None;
        self.known = Some((answer.workdir.clone(), answer.facts));
        Some(answer)
    }

    /// Waits for the look on its way and applies it: for headless renders, scenes and tests,
    /// which draw what the answer shows, never the window.
    pub fn wait(&mut self) -> Option<DiskAnswer> {
        let look = self.look.as_ref()?;
        let answer = look.answer.recv().ok();
        let look = self.look.take()?;
        let answer = answer.unwrap_or(DiskAnswer {
            workdir: look.workdir,
            facts: None,
            trusted_now: false,
            trust_error: None,
        });
        self.known = Some((answer.workdir.clone(), answer.facts));
        Some(answer)
    }
}

/// An ACP agent Code Mode is offered for. Each asks the client before every edit and command
/// it does not take for read-only, and is started with switches of its own so that it does
/// (`super::acp`): the safety model is the same for all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CodeAgent {
    /// opencode, in an agent of GlintDiff's own whose rules ask.
    Opencode,
    /// Codex through its ACP adapter, `codex-acp`.
    Codex,
    /// GitHub Copilot CLI (`copilot --acp`).
    Copilot,
    /// Claude Code through its ACP adapter, `claude-agent-acp`.
    ClaudeAgent,
}

impl CodeAgent {
    /// Every agent Code Mode is offered for, in the order the reviewer is told of them.
    pub const ALL: [Self; 4] = [
        Self::Opencode,
        Self::Codex,
        Self::Copilot,
        Self::ClaudeAgent,
    ];

    /// Whether the agent opens the working tree's files without asking GlintDiff first, so
    /// that a read of a file [`read_needs_asking`] names is seen only after it happened, when
    /// it stops the turn. opencode asks before such a read, and Codex reads only through the
    /// review tools.
    pub fn reads_without_asking(self) -> bool {
        matches!(self, Self::Copilot | Self::ClaudeAgent)
    }

    /// The file names each agent's program is installed under.
    const PROGRAMS: [(&'static [&'static str], Self); 4] = [
        (&["opencode", "opencode-ai"], Self::Opencode),
        (&["codex-acp"], Self::Codex),
        (&["copilot"], Self::Copilot),
        (&["claude-agent-acp"], Self::ClaudeAgent),
    ];

    /// What the reviewer is shown for the agent.
    pub fn name(self) -> &'static str {
        match self {
            Self::Opencode => "opencode",
            Self::Codex => "Codex",
            Self::Copilot => "GitHub Copilot CLI",
            Self::ClaudeAgent => "Claude Code (ACP adapter)",
        }
    }

    /// The agent as the subject of a sentence: what it asks for, what it changed.
    pub fn short_name(self) -> &'static str {
        match self {
            Self::ClaudeAgent => "Claude Code",
            other => other.name(),
        }
    }
}

/// The agent Code Mode would start: the ACP backend with a command whose program is one of
/// [`CodeAgent`]'s itself. A wrapper (`npx`, `sh -c`, a script) is not recognised, so it is
/// refused. Headless Claude Code and the API backends are refused as [`CodeModeRefusal::Backend`]:
/// they have no permission channel and stay read-only.
pub fn code_mode_agent(config: &AssistantConfig) -> Result<CodeAgent, CodeModeRefusal> {
    match config.backend {
        AssistantBackend::Acp => {}
        AssistantBackend::ClaudeCode | AssistantBackend::Anthropic | AssistantBackend::OpenAi => {
            return Err(CodeModeRefusal::Backend);
        }
        AssistantBackend::Off => return Err(CodeModeRefusal::Agent),
    }
    let argv =
        super::acp::split_command(&config.acp.command).map_err(|_| CodeModeRefusal::Agent)?;
    let agent = code_agent_of(&argv).ok_or(CodeModeRefusal::Agent)?;
    if agent == CodeAgent::Copilot
        && let Some(switch) = copilot_widening(&argv)
    {
        return Err(CodeModeRefusal::CopilotSwitch(switch));
    }
    Ok(agent)
}

/// The agent a command starts, going by its first word alone (its file name, without the
/// directory, an `.exe` or `.cmd`, and case): what [`code_mode_agent`] decides by, and the launch
/// again on the command it starts.
pub(crate) fn code_agent_of(argv: &[String]) -> Option<CodeAgent> {
    let program = argv.first()?;
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let base = [".exe", ".cmd"]
        .iter()
        .find_map(|ext| {
            let cut = base.len().checked_sub(ext.len())?;
            (base.is_char_boundary(cut) && base[cut..].eq_ignore_ascii_case(ext))
                .then(|| &base[..cut])
        })
        .unwrap_or(base);
    CodeAgent::PROGRAMS
        .iter()
        .find(|(names, _)| names.iter().any(|name| name.eq_ignore_ascii_case(base)))
        .map(|(_, agent)| *agent)
}

/// What a call the agent asks permission for does, as its kind says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PermissionKind {
    Edit,
    Delete,
    Move,
    Execute,
    Fetch,
    Read,
    Search,
    Other,
}

impl PermissionKind {
    /// The word a permission card leads with.
    pub fn label(self) -> &'static str {
        match self {
            Self::Edit => "Edit",
            Self::Delete => "Delete",
            Self::Move => "Move",
            Self::Execute => "Run command",
            Self::Fetch => "Fetch",
            Self::Read => "Read",
            Self::Search => "Search",
            Self::Other => "Tool",
        }
    }

    /// Whether Code Mode runs a call of this kind only with an approval: one that changes
    /// files, runs a command or fetches.
    pub fn needs_approval(self) -> bool {
        matches!(
            self,
            Self::Edit | Self::Delete | Self::Move | Self::Execute | Self::Fetch
        )
    }
}

/// A request of the agent's that waits for the reviewer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionPrompt {
    /// GlintDiff's id of the request, which the answer names.
    pub id: u64,
    /// The agent's id of the tool call.
    pub tool_call_id: String,
    pub kind: PermissionKind,
    pub title: String,
    /// What the call acts on: its paths, its command line, or the address it fetches.
    /// Written to be drawn, so never compared with a path or opened: that is [`Self::files`].
    pub targets: Vec<String>,
    /// The files the call names, from the working tree where they lie in it, by their real
    /// names. Empty for a command or a fetch.
    pub files: Vec<PathBuf>,
    /// Whether "Allow edits until you leave this worktree" may be offered: an edit whose every path is
    /// inside the working tree ([`edit_paths_inside`]).
    pub session_eligible: bool,
    /// What else the request says ([`super::permission_request`]).
    pub more: Vec<Detail>,
    /// What an edit changes, as the agent describes it; `None` for a call that is no edit.
    /// Shared, since the transcript keeps the prompt.
    pub change: Option<Arc<ProposedChange>>,
}

impl PermissionPrompt {
    /// The prompt with the sentence that it stands in for one the reviewer had allowed.
    pub fn renewed(mut self) -> Self {
        self.more
            .insert(0, Detail::Note(CARD_RENEWED_MESSAGE.to_string()));
        self
    }

    /// What the card lists under its heading: the title, unless it says what the call acts on
    /// and nothing else, GlintDiff's sentences about the request, what the call acts on, and
    /// every other value the agent sent. A command or an address comes before the sentences, so
    /// that nothing pushes it away, all but the one row that says it runs outside the worktree.
    /// Only for an edit, deletion or move does the change
    /// stand in for what it acts on, since it names the files itself; a call of any other kind
    /// keeps its targets.
    pub fn details(&self) -> Vec<Detail> {
        let files_in_change = self.change.is_some()
            && matches!(
                self.kind,
                PermissionKind::Edit | PermissionKind::Delete | PermissionKind::Move
            );
        let targets: &[String] = if files_in_change { &[] } else { &self.targets };
        let said = targets
            .iter()
            .any(|target| self.title_only_names(&one_line(target)));
        // A sentence about a value stays below it; those before the values are about the request.
        let before = match self.kind {
            PermissionKind::Execute | PermissionKind::Fetch => self
                .more
                .iter()
                .take_while(|detail| {
                    [OUTSIDE_WORKTREE, CARD_RENEWED_MESSAGE].contains(&detail.text())
                })
                .count(),
            _ => self
                .more
                .iter()
                .position(|detail| matches!(detail, Detail::Sent(_)))
                .unwrap_or(self.more.len()),
        };
        let (notes, sent) = self.more.split_at(before);
        (!said)
            .then(|| Detail::Sent(self.title.clone()))
            .into_iter()
            .chain(notes.iter().cloned())
            .chain(targets.iter().cloned().map(Detail::Sent))
            .chain(sent.iter().cloned())
            .collect()
    }

    /// Whether the title says no more than `target`: it is that, or for a call on a file that
    /// after a word for what is done.
    fn title_only_names(&self, target: &str) -> bool {
        const VERBS: &[&str] = &[
            "create", "delete", "edit", "move", "open", "read", "update", "view", "write",
        ];
        let Some(before) = self.title.trim_matches('`').strip_suffix(target) else {
            return false;
        };
        before.is_empty()
            || !matches!(self.kind, PermissionKind::Execute | PermissionKind::Fetch)
                && VERBS.contains(&before.trim().to_lowercase().as_str())
    }
}

/// What the card and the status line say when an allowed request is asked about again, because
/// what it is about had changed since its card was made.
pub const CARD_RENEWED_MESSAGE: &str = "The worktree changed while this request waited, so \
     nothing was allowed. This is the request as it is now: answer it again.";

/// What a sentence that starts with the agent calls one whose name is not known.
pub const UNNAMED_AGENT: &str = "The agent";

/// The agent of a turn as a sentence names it. A turn keeps the agent it was started with:
/// Settings can name another one while it runs.
pub fn agent_in_sentence(agent: Option<CodeAgent>) -> &'static str {
    agent.map_or(UNNAMED_AGENT, CodeAgent::short_name)
}

/// The most characters of a command or an address the status line shows.
const MAX_WAITING_TARGET_CHARS: usize = 60;

/// What the status line says while a request waits and its card is not on screen: who asks to do
/// what, `opencode asks to edit client.rs`. The card says it whole; this leads to it.
pub fn waiting_sentence(agent: &str, prompt: &PermissionPrompt) -> String {
    let files = || match prompt.targets.as_slice() {
        [] => "a file".to_string(),
        [one] => file_name(one),
        [first, rest @ ..] => {
            let noun = if rest.len() == 1 { "file" } else { "files" };
            format!("{} and {} more {noun}", file_name(first), rest.len())
        }
    };
    let text = |what: &str| match prompt.targets.first() {
        Some(target) => card_line(target, MAX_WAITING_TARGET_CHARS),
        None => what.to_string(),
    };
    let does = match prompt.kind {
        PermissionKind::Edit => format!("edit {}", files()),
        PermissionKind::Delete => format!("delete {}", files()),
        PermissionKind::Move => format!("move {}", files()),
        PermissionKind::Read => format!("open {}", files()),
        PermissionKind::Execute => format!("run {}", text("a command")),
        PermissionKind::Fetch => format!("fetch {}", text("an address")),
        PermissionKind::Search => format!("search {}", text("the worktree")),
        PermissionKind::Other => {
            format!("use {}", card_line(&prompt.title, MAX_WAITING_TARGET_CHARS))
        }
    };
    format!("{agent} asks to {does}")
}

/// The reviewer's answer to a [`PermissionPrompt`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PermissionDecision {
    /// This call, once.
    AllowOnce,
    /// This call, once, and every later edit inside the working tree while Code Mode stays on.
    AllowEditsInRepo,
    Reject,
    /// Nobody answered: the turn was stopped, the worktree or Code Mode left, or the app quit.
    Cancelled,
}

impl PermissionDecision {
    pub fn allows(self) -> bool {
        matches!(self, Self::AllowOnce | Self::AllowEditsInRepo)
    }

    /// What a permission card says once it is answered.
    pub fn outcome_label(self) -> &'static str {
        match self {
            Self::AllowOnce => "Allowed once",
            Self::AllowEditsInRepo => "Allowed (edits until you leave this worktree)",
            Self::Reject => "Rejected",
            Self::Cancelled => "Cancelled",
        }
    }
}

/// The labels of a permission card's buttons, in order.
pub const ALLOW_ONCE_LABEL: &str = "Allow once";
pub const ALLOW_EDITS_LABEL: &str = "Allow edits until you leave this worktree";
pub const REJECT_LABEL: &str = "Reject";

#[derive(Default)]
struct BrokerState {
    next_id: u64,
    waiting: HashMap<u64, oneshot::Sender<PermissionDecision>>,
    closed: bool,
}

/// Hands the reviewer's answers to the requests waiting for them. Shared by the runner, which
/// the frontend answers through, and the turn's thread, where each request waits on a oneshot.
#[derive(Clone, Default)]
pub struct PermissionBroker {
    state: Arc<Mutex<BrokerState>>,
}

impl PermissionBroker {
    /// A request starts to wait. `None` once the broker is closed: nobody will answer.
    pub(crate) fn register(&self) -> Option<(u64, oneshot::Receiver<PermissionDecision>)> {
        let mut state = self.state.lock().ok()?;
        if state.closed {
            return None;
        }
        state.next_id += 1;
        let id = state.next_id;
        let (tx, rx) = oneshot::channel();
        state.waiting.insert(id, tx);
        Some((id, rx))
    }

    /// Answers the request `id`. `false` when it is not waiting (answered, cancelled, unknown).
    pub fn respond(&self, id: u64, decision: PermissionDecision) -> bool {
        let sender = self
            .state
            .lock()
            .ok()
            .and_then(|mut state| state.waiting.remove(&id));
        sender.is_some_and(|tx| tx.send(decision).is_ok())
    }

    /// Forgets the request `id` without answering it, for a request that stopped waiting.
    pub(crate) fn forget(&self, id: u64) {
        if let Ok(mut state) = self.state.lock() {
            state.waiting.remove(&id);
        }
    }

    /// Answers every waiting request `Cancelled`. Returns how many were waiting.
    pub fn cancel_all(&self) -> usize {
        let waiting: Vec<_> = match self.state.lock() {
            Ok(mut state) => state.waiting.drain().collect(),
            Err(_) => return 0,
        };
        let count = waiting.len();
        for (_, tx) in waiting {
            let _ = tx.send(PermissionDecision::Cancelled);
        }
        count
    }

    /// Answers every waiting request `Cancelled` and refuses new ones.
    pub fn close(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
        }
        self.cancel_all();
    }

    /// How many requests wait for the reviewer. While any does, the turn's timeouts stand
    /// still.
    pub fn waiting(&self) -> usize {
        self.state
            .lock()
            .map(|state| state.waiting.len())
            .unwrap_or(0)
    }
}

/// How long the card of a request shows before it can be allowed: a key typed for something
/// else just as the card appears, or the second press of a double click on the card before it,
/// never allows what nobody has read. Every key of the card waits for it, and so does a press
/// on a button that allows; a press on **Reject** answers at once.
pub const PERMISSION_ARMING: std::time::Duration = std::time::Duration::from_millis(500);

/// When the card of the request that waits became visible, for [`PERMISSION_ARMING`]. One per
/// frontend, kept by what draws the card: [`Self::show`] for every frame the card is visible in,
/// [`Self::hide`] for every frame it is not (another tab, a dialog over it), so a card that
/// arrived out of sight, or is shown again, counts from when it is seen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PermissionArming {
    shown: Option<(u64, std::time::Instant)>,
}

impl PermissionArming {
    /// The card of the request `id` showed at `at`.
    pub fn shown_since(id: u64, at: std::time::Instant) -> Self {
        Self {
            shown: Some((id, at)),
        }
    }

    /// The card of the request `id` shows from `now` on; kept as it was when it already
    /// showed.
    pub fn show(&mut self, id: u64, now: std::time::Instant) {
        if self.shown.map(|(shown, _)| shown) != Some(id) {
            self.shown = Some((id, now));
        }
    }

    /// The card is not visible: the next time it shows, it counts from then.
    pub fn hide(&mut self) {
        self.shown = None;
    }

    /// How long the card of the request `id`, which shows, still has to; `None` when it does
    /// not show.
    pub fn remaining(&self, id: u64, now: std::time::Instant) -> Option<std::time::Duration> {
        let (_, at) = self.shown.filter(|(shown, _)| *shown == id)?;
        Some(PERMISSION_ARMING.saturating_sub(now.saturating_duration_since(at)))
    }

    /// Whether the card of the request `id` can be allowed, and answers its keys, at `now`.
    pub fn armed(&self, id: u64, now: std::time::Instant) -> bool {
        matches!(self.shown, Some((shown, at)) if shown == id
            && now.saturating_duration_since(at) >= PERMISSION_ARMING)
    }
}

/// The time a card counts by: the system's, or one that a test moves by hand.
#[derive(Clone, Debug, Default)]
pub struct CardClock {
    by_hand: Option<std::rc::Rc<std::cell::Cell<std::time::Instant>>>,
}

impl CardClock {
    /// A clock that stands still until it is moved, also by a clone of it.
    pub fn by_hand() -> Self {
        let now = std::time::Instant::now();
        Self {
            by_hand: Some(std::rc::Rc::new(std::cell::Cell::new(now))),
        }
    }

    pub fn now(&self) -> std::time::Instant {
        match &self.by_hand {
            Some(at) => at.get(),
            None => std::time::Instant::now(),
        }
    }

    /// Moves a clock made with [`Self::by_hand`]; the system's goes on by itself.
    pub fn advance(&self, by: std::time::Duration) {
        if let Some(at) = &self.by_hand {
            at.set(at.get() + by);
        }
    }
}

/// In a terminal that does not say which key events are a held key's auto-repeat, the longest
/// gap between two of them the terminal app takes for one: a card's key that comes sooner after
/// the last key of a card answers nothing, so holding `y` does not answer the next request too.
pub const HELD_KEY_GAP: std::time::Duration = std::time::Duration::from_millis(250);

/// What the status line says when a key or a press comes before the card is armed.
pub const TOO_SOON_MESSAGE: &str =
    "The agent's request has just appeared. Read it, then press again to answer.";

/// What the status line says after a press on the card of a request that another one took the
/// place of.
pub const ANOTHER_REQUEST_MESSAGE: &str =
    "That request no longer waits for an answer. Nothing was done with the one shown now.";

/// What assistive technology is told of a button that does not allow yet.
pub const NOT_READY_YET: &str = "Not ready yet: it can be pressed once the request has been in \
     view for a moment.";

/// The reviewer's "Allow edits until you leave this worktree": in memory only, for one working
/// tree, until Code Mode is left or another worktree is opened.
///
/// A turn gets a handle of its own ([`Self::for_turn`]). Its thread takes an answer a moment
/// after the reviewer gave it, and Code Mode can have been left by then: a handle from before
/// [`Self::clear`] sets nothing and is allowed nothing any more.
#[derive(Clone, Default)]
pub struct SessionAllowlist {
    allowed: Arc<Mutex<Allowance>>,
    /// The generation this handle is of.
    generation: u64,
}

#[derive(Default)]
struct Allowance {
    /// Raised each time the allowance is forgotten.
    generation: u64,
    workdir: Option<PathBuf>,
}

impl SessionAllowlist {
    /// A handle for a turn that starts now.
    pub fn for_turn(&self) -> Self {
        Self {
            allowed: Arc::clone(&self.allowed),
            generation: self
                .allowed
                .lock()
                .map_or(self.generation, |allowed| allowed.generation),
        }
    }

    /// Edits inside `workdir` are allowed from now on, unless the allowance was cleared since
    /// this handle was made.
    pub fn allow(&self, workdir: &Path) {
        if let Ok(mut allowed) = self.allowed.lock()
            && allowed.generation == self.generation
        {
            allowed.workdir = Some(workdir.to_path_buf());
        }
    }

    /// Forgets the allowance, for every handle there is.
    pub fn clear(&self) {
        if let Ok(mut allowed) = self.allowed.lock() {
            allowed.generation += 1;
            allowed.workdir = None;
        }
    }

    /// Whether edits are allowed anywhere, for what a panel says the agent may do.
    pub fn is_given(&self) -> bool {
        self.allowed
            .lock()
            .is_ok_and(|allowed| allowed.workdir.is_some())
    }

    /// Whether edits inside `workdir` are allowed. Another working tree's allowance is none.
    pub fn allows(&self, workdir: &Path) -> bool {
        self.allowed.lock().ok().is_some_and(|allowed| {
            allowed.generation == self.generation && allowed.workdir.as_deref() == Some(workdir)
        })
    }
}

/// Whether every one of `paths` lies inside the working tree `workdir` and outside any `.git`
/// directory, after symlinks are resolved. A path that does not exist yet is checked through
/// its nearest existing parent; a relative path is taken from `workdir`. A path with a `..`
/// in it, one that cannot be resolved, and an empty list are not inside.
pub fn edit_paths_inside(workdir: &Path, paths: &[PathBuf]) -> bool {
    let Ok(root) = workdir.canonicalize() else {
        return false;
    };
    !paths.is_empty() && paths.iter().all(|path| path_inside(&root, path))
}

fn path_inside(root: &Path, path: &Path) -> bool {
    part_inside(root, path).is_some()
}

/// `path` as a path relative to the working tree `root` (canonical), after symlinks are
/// resolved, or `None` when it is not inside or lies inside a `.git` directory: the rule of
/// [`edit_paths_inside`].
pub(super) fn part_inside(root: &Path, path: &Path) -> Option<PathBuf> {
    resolved_inside(root, path).filter(|inside| !inside.as_os_str().is_empty())
}

/// [`part_inside`], where the working tree itself is inside too, as the empty path.
fn resolved_inside(root: &Path, path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    // The nearest part of the path that exists, with what does not exist yet below it.
    let mut existing = full.as_path();
    let mut missing: Vec<&std::ffi::OsStr> = Vec::new();
    while std::fs::symlink_metadata(existing).is_err() {
        missing.push(existing.file_name()?);
        existing = existing.parent()?;
    }
    // Follows every symlink, the last part included: a link that leads out is out, and one
    // that leads nowhere does not resolve.
    let mut resolved = existing.canonicalize().ok()?;
    for name in missing.iter().rev() {
        resolved.push(name);
    }
    let inside = resolved.strip_prefix(root).ok()?;
    (!inside
        .components()
        .any(|c| c.as_os_str().eq_ignore_ascii_case(".git")))
    .then(|| inside.to_path_buf())
}

/// A file the session allowance never covers, wherever in the working tree it is, because
/// another program runs or reads it later: an edit of it is asked for every time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeptFromSession {
    /// The name of the file or folder, compared without regard to case. A `*` in it stands
    /// for any text of at least one character (`mise.*.toml`).
    pub name: &'static str,
    /// Why, as the reviewer is told.
    pub reason: &'static str,
}

/// The files and folders the session allowance never covers by name, besides every name that
/// starts with a dot ([`kept_from_session`]).
pub const KEPT_FROM_SESSION: &[KeptFromSession] = &[
    KeptFromSession {
        name: "opencode.json",
        reason: "opencode loads it when it is started in the folder outside Code Mode",
    },
    KeptFromSession {
        name: "opencode.jsonc",
        reason: "opencode loads it when it is started in the folder outside Code Mode",
    },
    KeptFromSession {
        name: "mise.toml",
        reason: "mise runs the tasks and hooks in it when a shell enters the folder",
    },
    KeptFromSession {
        name: "mise.local.toml",
        reason: "mise runs the tasks and hooks in it when a shell enters the folder",
    },
    KeptFromSession {
        name: "mise.*.toml",
        reason: "mise runs the tasks and hooks in it when a shell enters the folder",
    },
    KeptFromSession {
        name: "mise",
        reason: "mise runs the tasks and hooks of the configuration in it when a shell enters \
                 the folder",
    },
    KeptFromSession {
        name: "lefthook.yml",
        reason: "lefthook runs the commands in it as Git hooks",
    },
    KeptFromSession {
        name: "lefthook.yaml",
        reason: "lefthook runs the commands in it as Git hooks",
    },
    KeptFromSession {
        name: "lefthook.json",
        reason: "lefthook runs the commands in it as Git hooks",
    },
    KeptFromSession {
        name: "lefthook.jsonc",
        reason: "lefthook runs the commands in it as Git hooks",
    },
    KeptFromSession {
        name: "lefthook.toml",
        reason: "lefthook runs the commands in it as Git hooks",
    },
    KeptFromSession {
        name: "lefthook-local.yml",
        reason: "lefthook runs the commands in it as Git hooks",
    },
    KeptFromSession {
        name: "lefthook-local.yaml",
        reason: "lefthook runs the commands in it as Git hooks",
    },
    KeptFromSession {
        name: "AGENTS.md",
        reason: "coding agents read their instructions from it",
    },
    KeptFromSession {
        name: "AGENT.md",
        reason: "coding agents read their instructions from it",
    },
    KeptFromSession {
        name: "CLAUDE.md",
        reason: "Claude Code reads its instructions from it",
    },
    KeptFromSession {
        name: "GEMINI.md",
        reason: "Gemini CLI reads its instructions from it",
    },
];

/// The reason a path with a part whose name starts with a dot is never covered.
const DOT_REASON: &str = "a name that starts with a dot is where tools keep their configuration, \
                          hooks and settings";

/// The reason the hooks directory is never covered.
const HOOKS_REASON: &str = "Git runs the hooks in it (core.hooksPath) on the next commit";

/// The reason a file with more than one hard link is never covered.
const LINKED_REASON: &str = "the file has other names, which an edit of it changes too";

/// The reason a path with such a name is never covered.
const AMBIGUOUS_REASON: &str = "Windows can take a name in it for that of another file";

/// Why the session allowance does not cover an edit of `path` inside the working tree
/// `workdir`, or `None` when it may. The rule, in this order:
///
/// - a path that is not inside the working tree ([`edit_paths_inside`]),
/// - on Windows, a path with a part that has a `:` in it, ends with a dot or a space or is the
///   name of a device, as it is written or as it resolves: Windows writes `mise.toml` for
///   `mise.toml.` and `mise.toml::$DATA`, which the names below would not find. Elsewhere
///   these are names like any other,
/// - a path with any part whose name starts with a dot (`.husky/`, `.vscode/tasks.json`,
///   `.envrc`, `.mcp.json`),
/// - the directory `core.hooksPath` names inside the working tree and anything below it,
///   compared without regard to case, also while it does not exist,
/// - a file or folder of [`KEPT_FROM_SESSION`] as any part of the path, without regard to case,
/// - an existing file with more than one hard link, whose other names may lie anywhere (checked
///   on Unix only).
///
/// Each answer is the reason the reviewer is told.
pub fn kept_from_session(workdir: &Path, path: &Path) -> Option<&'static str> {
    const OUTSIDE: &str = "it is not inside the working tree";
    let Ok(root) = workdir.canonicalize() else {
        return Some(OUTSIDE);
    };
    let hooks = hooks_dir_inside(&root);
    kept_from_session_in(&root, hooks.as_deref(), path)
}

fn kept_from_session_in(root: &Path, hooks: Option<&Path>, path: &Path) -> Option<&'static str> {
    let Some(inside) = part_inside(root, path) else {
        return Some("it is not inside the working tree");
    };
    let ambiguous = |path: &Path| is_ambiguous_on_windows(&path.to_string_lossy());
    if cfg!(windows) && (ambiguous(path) || ambiguous(&inside)) {
        return Some(AMBIGUOUS_REASON);
    }
    if inside
        .components()
        .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
    {
        return Some(DOT_REASON);
    }
    if hooks.is_some_and(|hooks| starts_with_ignoring_case(&inside, hooks)) {
        return Some(HOOKS_REASON);
    }
    for kept in KEPT_FROM_SESSION {
        if inside
            .components()
            .any(|c| name_matches(&c.as_os_str().to_string_lossy(), kept.name))
        {
            return Some(kept.reason);
        }
    }
    if has_other_links(&root.join(&inside)) {
        return Some(LINKED_REASON);
    }
    None
}

/// `name` in a form that two names share when a file system can take them for one. macOS
/// ignores more than the case of A to Z: `ſ` is an `s` there, the Kelvin sign a `k`, `ﬁ` the two
/// letters and `ß` two `s`, `Ä` is `ä`, and an accent may stand apart from its letter. It joins
/// a few names that no file system does (`ı` and `i`), which are asked about once too often.
///
/// The names of the environment files and of `.git` need none of it: none of their letters has
/// another form than its capital.
fn folded(name: &str) -> String {
    let apart = gix::utils::str::decompose(name.into());
    // By way of the capitals, which is where the special letters become ordinary ones.
    apart
        .chars()
        .flat_map(char::to_lowercase)
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether the name of a part of a path is `kept`, without regard to case ([`folded`]), where
/// a `*` in `kept` stands for any text of at least one character.
fn name_matches(name: &str, kept: &str) -> bool {
    let name = folded(name);
    let kept = folded(kept);
    match kept.split_once('*') {
        None => name == kept,
        Some((head, tail)) => {
            name.len() > head.len() + tail.len() && name.starts_with(head) && name.ends_with(tail)
        }
    }
}

/// Whether `path` is `prefix` or lies below it, each part compared without regard to case
/// ([`folded`]).
fn starts_with_ignoring_case(path: &Path, prefix: &Path) -> bool {
    let mut parts = path.components();
    prefix.components().all(|want| {
        parts
            .next()
            .is_some_and(|part| same_name(part.as_os_str(), want.as_os_str()))
    })
}

fn same_name(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    folded(&a.to_string_lossy()) == folded(&b.to_string_lossy())
}

#[cfg(unix)]
fn has_other_links(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.nlink() > 1)
}

#[cfg(not(unix))]
fn has_other_links(_: &Path) -> bool {
    false
}

/// The Git hooks directory the repository's configuration names (`core.hooksPath`), as a
/// path relative to the working tree `root`, when it lies inside it. Read with `gix`, from
/// every configuration file Git itself reads for the repository.
fn hooks_dir_inside(root: &Path) -> Option<PathBuf> {
    let repo = gix::open(root).ok()?;
    let value = repo.config_snapshot().string("core.hooksPath")?;
    let value = gix::path::from_bstr(value).ok()?.into_owned();
    let path = match value.strip_prefix("~") {
        Ok(rest) => std::env::var_os("HOME").map(PathBuf::from)?.join(rest),
        Err(_) if value.is_absolute() => value,
        // Git runs hooks in the working tree, and takes a relative path from there.
        Err(_) => root.join(value),
    };
    part_inside(root, &path)
}

/// Whether the reviewer's "Allow edits until you leave this worktree" covers an edit of every one of
/// `paths`: each inside the working tree ([`edit_paths_inside`]) and none kept from the
/// session ([`kept_from_session`]).
pub fn session_covers(workdir: &Path, paths: &[PathBuf]) -> bool {
    let Ok(root) = workdir.canonicalize() else {
        return false;
    };
    let hooks = hooks_dir_inside(&root);
    !paths.is_empty()
        && paths
            .iter()
            .all(|path| kept_from_session_in(&root, hooks.as_deref(), path).is_none())
}

/// Whether a read in Code Mode that names `paths` is one GlintDiff allows without asking the
/// reviewer: they all lead to the same file or folder of the working tree `workdir`, and none of
/// them needs asking ([`read_needs_asking`]).
pub fn is_ordinary_read(workdir: &Path, paths: &[PathBuf]) -> bool {
    let Ok(root) = workdir.canonicalize() else {
        return false;
    };
    let mut resolved = paths.iter().map(|path| resolved_inside(&root, path));
    let Some(Some(first)) = resolved.next() else {
        return false;
    };
    resolved.all(|path| path.as_ref() == Some(&first)) && !reads_need_asking(&root, paths)
}

/// Whether Code Mode's agent may open `path` only with the reviewer's approval: unless it is
/// plain that it is an ordinary file or folder of the working tree `workdir`. It is not when the
/// path as written, or the one it leads to once symbolic links are followed,
///
/// - is not inside the working tree, lies inside a `.git` directory or does not exist (opencode
///   can open a file with a similar name in its place),
/// - has a file name that starts with `.env`, ends with `.env` or contains `.env.`, without
///   regard to case, unless it ends with `.env.example`,
/// - is ignored by Git, itself or a folder above it, and not tracked,
/// - lies inside a submodule or another repository, whose own rules are not read here,
/// - has a part with a `:` in it, which on Windows names a stream of the file before it,
///
/// and when any of that cannot be told. Nothing here recognises a hard link: it is the file its
/// path names.
pub fn read_needs_asking(workdir: &Path, path: &Path) -> bool {
    reads_need_asking(workdir, &[path.to_path_buf()])
}

/// Whether any of `paths` needs asking ([`read_needs_asking`]), with the repository opened once.
/// `false` for no paths.
pub fn reads_need_asking(workdir: &Path, paths: &[PathBuf]) -> bool {
    !paths.is_empty() && reads_unasked(workdir, paths) != Some(true)
}

/// Whether every one of `paths` may be opened without asking, or `None` when that cannot be told.
///
/// Each path is looked at in every form it can name the same file in: as written and as it
/// resolves, each also composed and decomposed (Unicode NFC and NFD). The file systems of macOS
/// find a file under either form, while Git, with `core.precomposeUnicode` (which `git init`
/// sets there), composes a name before it matches it against the ignore rules and the index,
/// and without it matches the bytes as written. A name decomposed on disk (as the Finder, archives
/// and downloads write it) that an ignore rule names composed would otherwise be opened unasked.
/// Each form is judged on its own: one form that is tracked does not excuse another that is
/// ignored.
fn reads_unasked(workdir: &Path, paths: &[PathBuf]) -> Option<bool> {
    let root = workdir.canonicalize().ok()?;
    let given = crate::paths::plain(root.clone());
    let mut forms: Vec<(PathBuf, bool)> = Vec::new();
    let mut seen: Vec<&PathBuf> = Vec::new();
    for path in paths {
        if seen.contains(&path) {
            continue;
        }
        seen.push(path);
        let resolved = resolved_inside(&root, path)?;
        let is_dir = std::fs::symlink_metadata(root.join(&resolved))
            .ok()?
            .is_dir();
        let written: PathBuf = match path.is_absolute() {
            // An agent writes it from the working tree as it was given that.
            true => path
                .strip_prefix(&root)
                .or_else(|_| path.strip_prefix(&given))
                .ok()?,
            false => path,
        }
        .components()
        .filter(|part| !matches!(part, Component::CurDir))
        .collect();
        for form in [written, resolved]
            .iter()
            .flat_map(|path| unicode_forms(path))
        {
            if !forms.iter().any(|(known, _)| *known == form) {
                forms.push((form, is_dir));
            }
        }
    }
    if forms
        .iter()
        .any(|(path, _)| is_env_file(path) || names_a_stream(path))
    {
        return Some(false);
    }
    let repo = gix::open(&root).ok()?;
    if repo.workdir()?.canonicalize().ok()? != root {
        return None;
    }
    let index = repo.index_or_empty().ok()?;
    let mut rules = repo
        .excludes(
            &index,
            None,
            gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped,
        )
        .ok()?;
    for (inside, is_dir) in &forms {
        if inside.as_os_str().is_empty() {
            continue;
        }
        if inside
            .ancestors()
            .any(|part| !part.as_os_str().is_empty() && is_other_repository(&root, &index, part))
        {
            return Some(false);
        }
        if index.entry_by_path(index_path(inside)?.as_ref()).is_some() {
            continue;
        }
        let mode = if *is_dir {
            gix::index::entry::Mode::DIR
        } else {
            gix::index::entry::Mode::FILE
        };
        if rules.at_path(inside, Some(mode)).ok()?.is_excluded() {
            return Some(false);
        }
    }
    Some(true)
}

/// `path` as written, composed and decomposed (Unicode NFC and NFD), each once. A path that is
/// not Unicode is only itself.
fn unicode_forms(path: &Path) -> Vec<PathBuf> {
    use gix::utils::str::{decompose, precompose_path};
    let mut forms = vec![path.to_path_buf()];
    let composed = precompose_path(path.into()).into_owned();
    let decomposed = path
        .to_str()
        .map(|text| PathBuf::from(decompose(text.into()).into_owned()));
    for form in std::iter::once(composed).chain(decomposed) {
        if !forms.contains(&form) {
            forms.push(form);
        }
    }
    forms
}

/// Whether a part of `path` has a `:` in it: on Windows `name:stream` is a stream of the file
/// `name`, which the rules for `name` would not reach.
fn names_a_stream(path: &Path) -> bool {
    path.components()
        .any(|part| part.as_os_str().as_encoded_bytes().contains(&b':'))
}

/// Whether the file name of `path` is one that environment files with secrets have.
fn is_env_file(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        let name = name.to_string_lossy().to_lowercase();
        (name.starts_with(".env") || name.ends_with(".env") || name.contains(".env."))
            && !name.ends_with(".env.example")
    })
}

/// Whether `part`, a path relative to the working tree `root`, is a submodule or has a
/// repository of its own, or that cannot be told.
fn is_other_repository(root: &Path, index: &gix::index::State, part: &Path) -> bool {
    use std::io::ErrorKind;
    let submodule = index_path(part).is_none_or(|path| {
        index
            .entry_by_path(path.as_ref())
            .is_some_and(|entry| entry.mode == gix::index::entry::Mode::COMMIT)
    });
    submodule
        || match std::fs::symlink_metadata(root.join(part).join(".git")) {
            Ok(_) => true,
            Err(error) => !matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory),
        }
}

/// A path relative to the working tree as the index has it.
fn index_path(path: &Path) -> Option<gix::bstr::BString> {
    let path = gix::path::into_bstr(path).ok()?;
    Some(gix::path::to_unix_separators_on_windows(path).into_owned())
}

/// What one tool call was approved for, by the reviewer, by the session allowance or as an
/// ordinary read ([`is_ordinary_read`]): the kind it was asked for as, the paths it named and,
/// for a command or a fetch, what it runs or fetches. An approval holds only for that
/// ([`Approval::exceeded_by`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
    kind: PermissionKind,
    /// The paths of an edit, deletion, move or read, each resolved as [`edit_paths_inside`] resolves
    /// it, or made absolute from the working tree when it does not resolve.
    paths: BTreeSet<PathBuf>,
    /// The command or address of a command or fetch, as the card showed it.
    targets: BTreeSet<String>,
    /// The changes it was given for, each with its files and its text: one of them has to cover
    /// all that a report says, so two approvals of one call never add up to a third change.
    changes: Vec<ApprovedChange>,
    /// The files whose diffs the card showed besides `paths`, compared like those. Only a diff
    /// is held to them: a location or an input that names one goes by `paths`.
    files: BTreeSet<PathBuf>,
    /// The folder of a command, and every other value its card listed.
    values: RequestValues,
}

/// One change an [`Approval`] holds for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ApprovedChange {
    paths: BTreeSet<PathBuf>,
    /// The text of the inputs its card was made from, each on its own. Empty when there was
    /// none, and for an edit nobody was shown.
    texts: Vec<EditText>,
}

impl Approval {
    /// The approval of a call of `kind` that named `paths` and showed `targets` on its card,
    /// in the working tree `workdir`.
    pub fn new(
        workdir: &Path,
        kind: PermissionKind,
        paths: &[PathBuf],
        targets: &[String],
    ) -> Self {
        let root = workdir
            .canonicalize()
            .unwrap_or_else(|_| workdir.to_path_buf());
        let mut approval = Self {
            kind,
            paths: BTreeSet::new(),
            targets: BTreeSet::new(),
            changes: Vec::new(),
            files: BTreeSet::new(),
            values: RequestValues::default(),
        };
        if approval.binds_paths() {
            approval.paths = paths
                .iter()
                .map(|path| approved_path(&root, path))
                .collect();
        } else {
            approval.targets = targets.iter().cloned().collect();
        }
        approval.changes.push(ApprovedChange {
            paths: approval.paths.clone(),
            texts: Vec::new(),
        });
        approval
    }

    /// The same, given for a change whose card was made from inputs with these `texts`, which
    /// name `files`.
    pub fn with_texts(mut self, workdir: &Path, texts: Vec<EditText>, files: &[PathBuf]) -> Self {
        let root = workdir
            .canonicalize()
            .unwrap_or_else(|_| workdir.to_path_buf());
        for change in &mut self.changes {
            change.texts.clone_from(&texts);
            change
                .paths
                .extend(files.iter().map(|path| approved_path(&root, path)));
        }
        self
    }

    /// The same, given for a request whose diffs are of `files`.
    pub fn with_files(mut self, workdir: &Path, files: &[PathBuf]) -> Self {
        let root = workdir
            .canonicalize()
            .unwrap_or_else(|_| workdir.to_path_buf());
        self.files
            .extend(files.iter().map(|path| approved_path(&root, path)));
        self
    }

    /// Whether `files`, which the agent reports a diff of for the approved call, has one the
    /// approval was not given for. A command, a fetch and a tool whose card showed no diff
    /// name no files, so their approval is held to none.
    pub fn is_for_other_files(&self, workdir: &Path, files: &[PathBuf]) -> bool {
        if files.is_empty() || !self.binds_paths() && self.files.is_empty() {
            return false;
        }
        let root = workdir
            .canonicalize()
            .unwrap_or_else(|_| workdir.to_path_buf());
        files.iter().any(|path| {
            let path = approved_path(&root, path);
            !self.paths.contains(&path) && !self.files.contains(&path)
        })
    }

    /// The same, given for a request whose card also listed `values`.
    pub fn with_values(mut self, values: RequestValues) -> Self {
        self.values = values;
        self
    }

    /// Whether `input`, which the agent reports for the approved call, says something else than
    /// its card listed, such as another folder for a command to run in.
    pub fn is_for_other_values(&self, workdir: &Path, input: Option<&serde_json::Value>) -> bool {
        self.values.are_exceeded_by(workdir, input)
    }

    /// Whether `input`, which the agent reports for the approved change, has other text than
    /// the reviewer was shown, or the text of one approved change for the file of another. An
    /// approval given without any text holds for whatever comes later for its files: the card
    /// said there was none.
    pub fn is_for_other_text(&self, workdir: &Path, input: Option<&serde_json::Value>) -> bool {
        let text = EditText::of(input);
        if text.is_empty() {
            return false;
        }
        let root = workdir
            .canonicalize()
            .unwrap_or_else(|_| workdir.to_path_buf());
        let paths: Vec<PathBuf> = EditText::paths(input)
            .iter()
            .map(|path| approved_path(&root, path))
            .collect();
        !self.changes.iter().any(|change| {
            (!self.binds_paths() || paths.iter().all(|path| change.paths.contains(path)))
                && (change.texts.is_empty() || change.texts.iter().any(|known| known.covers(&text)))
        })
    }

    /// The approval of a call approved twice: it holds for what either holds for.
    pub fn merge(&mut self, other: Approval) {
        if self.kind == other.kind {
            self.paths.extend(other.paths);
            self.targets.extend(other.targets);
            self.changes.extend(other.changes);
            self.files.extend(other.files);
            self.values.merge(other.values);
        }
    }

    /// Whether this approval holds for paths (an edit, deletion, move or read) rather than for
    /// a command or an address.
    fn binds_paths(&self) -> bool {
        matches!(
            self.kind,
            PermissionKind::Edit
                | PermissionKind::Delete
                | PermissionKind::Move
                | PermissionKind::Read
        )
    }

    /// Whether this is the approval of a read that names every one of `paths`.
    pub fn covers_read(&self, workdir: &Path, paths: &[PathBuf]) -> bool {
        let root = workdir
            .canonicalize()
            .unwrap_or_else(|_| workdir.to_path_buf());
        self.kind == PermissionKind::Read
            && paths
                .iter()
                .all(|path| self.paths.contains(&approved_path(&root, path)))
    }

    /// Whether what the agent reports for the approved call after the approval goes beyond
    /// it: a kind that needs approval other than the one approved (for a read, any other kind), a
    /// path the approval of an edit, deletion, move or read did not name, or a command or address
    /// other than the approved one. `kind` is `None` and `paths` and `targets` are empty when the report does not say.
    pub fn exceeded_by(
        &self,
        workdir: &Path,
        kind: Option<PermissionKind>,
        paths: &[PathBuf],
        targets: &[String],
    ) -> bool {
        if let Some(kind) = kind
            && kind != self.kind
            && (kind.needs_approval() || self.kind == PermissionKind::Read)
        {
            return true;
        }
        if self.binds_paths() {
            let root = workdir
                .canonicalize()
                .unwrap_or_else(|_| workdir.to_path_buf());
            paths
                .iter()
                .any(|path| !self.paths.contains(&approved_path(&root, path)))
        } else {
            targets.iter().any(|target| !self.targets.contains(target))
        }
    }
}

/// A path an approval names, compared as [`edit_paths_inside`] resolves it, or made absolute
/// from the working tree `root` when it does not resolve inside.
fn approved_path(root: &Path, path: &Path) -> PathBuf {
    match part_inside(root, path) {
        Some(inside) => root.join(inside),
        None if path.is_absolute() => path.to_path_buf(),
        None => root.join(path),
    }
}

/// The most uncommitted paths a snapshot keeps; more are counted as one change.
pub const MAX_SNAPSHOT_PATHS: usize = 20_000;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Fingerprint {
    len: Option<u64>,
    modified: Option<SystemTime>,
    is_dir: bool,
}

impl Fingerprint {
    fn of(path: &Path) -> Self {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Self {
                len: Some(meta.len()),
                modified: meta.modified().ok(),
                is_dir: meta.is_dir(),
            },
            Err(_) => Self {
                len: None,
                modified: None,
                is_dir: false,
            },
        }
    }
}

/// The working tree as Git sees it, to tell what a Code Mode turn changed: `HEAD`, and every
/// uncommitted path with its size and modification time. Read with `gix` and one `lstat` per
/// path; nothing is diffed or written, and at most [`MAX_SNAPSHOT_PATHS`] paths are kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkingTreeSnapshot {
    head: Option<String>,
    paths: BTreeMap<String, Fingerprint>,
    truncated: bool,
}

impl WorkingTreeSnapshot {
    pub fn capture(git: &GitRepository) -> crate::Result<Self> {
        let (head, listed) = git.working_tree_status()?;
        let truncated = listed.len() > MAX_SNAPSHOT_PATHS;
        let paths = listed
            .into_iter()
            .take(MAX_SNAPSHOT_PATHS)
            .map(|path| {
                let fingerprint = Fingerprint::of(&git.workdir().join(&path));
                (path, fingerprint)
            })
            .collect();
        Ok(Self {
            head,
            paths,
            truncated,
        })
    }

    /// The paths that differ between this snapshot and `after`: a path that became or stopped
    /// being uncommitted, one whose size or modification time changed, and, when `HEAD` moved,
    /// every path the two commits differ in.
    pub fn changed_paths(&self, after: &Self, git: &GitRepository) -> BTreeSet<String> {
        let mut changed = BTreeSet::new();
        for (path, fingerprint) in &self.paths {
            if after.paths.get(path) != Some(fingerprint) {
                changed.insert(path.clone());
            }
        }
        for path in after.paths.keys() {
            if !self.paths.contains_key(path) {
                changed.insert(path.clone());
            }
        }
        if self.head != after.head
            && let Ok(paths) =
                git.paths_between_commits(self.head.as_deref(), after.head.as_deref())
        {
            changed.extend(paths.into_iter().take(MAX_SNAPSHOT_PATHS));
        }
        changed
    }

    /// Whether a list was cut at [`MAX_SNAPSHOT_PATHS`].
    pub fn truncated(&self) -> bool {
        self.truncated
    }
}

/// What the agent is told in Code Mode, in place of the review instructions. It names the
/// review tools that work on review comments and never `resolve_comment`: no agent resolves a
/// comment (Core Invariant #6), and the registry has no such tool.
pub const CODE_SYSTEM_PROMPT: &str = "You are a coding agent working in the user's repository \
through GlintDiff's Code Mode. You run in the checked-out working tree. You may read its files. \
Every file edit, shell command and web fetch, and opening an environment file (`.env`) or a file \
Git ignores, is shown to the user, who allows or rejects it; a rejected call must not be retried \
in another form, and no command or search is a way around one. Do not start sub-agents or \
background tasks, and do not search the web: GlintDiff stops the answer when a call it was not \
asked about changes something. GlintDiff's review tools (the MCP server whose name starts with \
`glintdiff`) describe the branch and its review comments: `list_open_comments` lists the open \
comments, `reply_to_comment` answers one, and `mark_comment_addressed` marks one addressed once \
the change it asks for is made. Never resolve a comment: only the user does that. Make the \
change the user asks for, keep it focused, and say briefly what you changed and why.";

/// Where a Code Mode turn runs and how its permission requests are answered. The runner makes
/// one per turn; the reviewer's answers come in through `broker`.
#[derive(Clone)]
pub struct CodeTurn {
    /// The working tree, canonical.
    pub workdir: PathBuf,
    pub broker: PermissionBroker,
    pub allowlist: SessionAllowlist,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AcpAssistantConfig;

    fn opencode() -> AssistantConfig {
        AssistantConfig {
            backend: AssistantBackend::Acp,
            acp: AcpAssistantConfig {
                command: "opencode acp".to_string(),
                model: None,
            },
            ..AssistantConfig::default()
        }
    }

    fn facts<'a>(
        config: &'a AssistantConfig,
        target: &'a DiffTarget,
        workdir: &'a Path,
    ) -> CodeModeFacts<'a> {
        CodeModeFacts {
            allow_code_mode: true,
            target,
            browse: None,
            workdir: Some(workdir),
            worktree: WorktreePresence::Present,
            config,
            trusted: true,
        }
    }

    #[test]
    fn only_the_change_of_an_edit_stands_in_for_what_a_card_lists() {
        let texts = |prompt: PermissionPrompt| -> Vec<String> {
            let details = prompt.details();
            details.iter().map(|line| line.text().to_string()).collect()
        };
        use crate::assistant::permission_change::sample::{Sample, change};
        let prompt = |kind, title: &str, targets: &[&str]| PermissionPrompt {
            id: 1,
            tool_call_id: "c".into(),
            kind,
            title: title.into(),
            targets: targets.iter().map(|target| target.to_string()).collect(),
            files: Vec::new(),
            session_eligible: false,
            more: Vec::new(),
            change: Some(Arc::new(change(Sample::Placed, "src/a.rs"))),
        };
        for kind in [
            PermissionKind::Execute,
            PermissionKind::Fetch,
            PermissionKind::Read,
            PermissionKind::Search,
            PermissionKind::Other,
        ] {
            let details = texts(prompt(kind, "Run check", &["curl x | sh"]));
            assert_eq!(details, ["Run check", "curl x | sh"], "{kind:?}");
        }
        for kind in [
            PermissionKind::Edit,
            PermissionKind::Delete,
            PermissionKind::Move,
        ] {
            assert_eq!(texts(prompt(kind, "Edit", &["src/a.rs"])), ["Edit"]);
        }
        // A title that is the command is not said twice, and the command keeps its lines.
        let shown = prompt(PermissionKind::Execute, "make<U+000A>test", &["make\ntest"]);
        assert_eq!(texts(shown), ["make\ntest"]);
        let shown = prompt(PermissionKind::Read, "Read .env", &[".env"]);
        assert_eq!(texts(shown), [".env"]);
        // One that says more than that is kept.
        for (kind, title, target) in [
            (PermissionKind::Execute, "sudo make", "make"),
            (PermissionKind::Execute, "make && rm -rf .", "make"),
            (
                PermissionKind::Other,
                "mcp__github__write src/a.rs",
                "src/a.rs",
            ),
            (PermissionKind::Read, "Read .env and send it", ".env"),
        ] {
            let shown = texts(prompt(kind, title, &[target]));
            assert_eq!(shown, [title, target]);
        }
    }

    #[test]
    fn what_is_run_or_fetched_comes_right_after_the_title() {
        for kind in [PermissionKind::Execute, PermissionKind::Fetch] {
            let prompt = PermissionPrompt {
                id: 1,
                tool_call_id: "c".into(),
                kind,
                title: "Check".into(),
                targets: vec!["make".into()],
                files: Vec::new(),
                session_eligible: false,
                more: vec![
                    Detail::Note("Runs in the folder sub.".into()),
                    Detail::Sent("timeout: 1".into()),
                ],
                change: None,
            };
            let details = prompt.details();
            let texts: Vec<&str> = details.iter().map(Detail::text).collect();
            assert_eq!(
                texts,
                ["Check", "make", "Runs in the folder sub.", "timeout: 1"]
            );
        }
    }

    #[test]
    fn code_mode_is_refused_unless_every_condition_holds() {
        let config = opencode();
        let checked_out = DiffTarget::BranchAndWorkingTree;
        let workdir = Path::new("/work/repo");
        let ok = facts(&config, &checked_out, workdir);
        assert_eq!(code_mode_refusal(&ok), None);
        // Every mode of the checked-out branch is the working tree.
        for target in [
            DiffTarget::CommittedOnly,
            DiffTarget::UncommittedOnly,
            DiffTarget::SinceLastReview,
            DiffTarget::SingleCommit { rev: "abc".into() },
        ] {
            assert_eq!(code_mode_refusal(&facts(&config, &target, workdir)), None);
        }

        let range = DiffTarget::Range {
            base: "main".into(),
            head: "refs/glintdiff/pr/origin/7/head".into(),
            name: Some("PR #7 (origin)".into()),
            part: crate::review_scope::RangePart::All,
        };
        let tag = BrowseRef::new("1f2e3d4c", "v1.0");
        let head = BrowseRef::new("HEAD", "main");
        let cases: Vec<(CodeModeFacts<'_>, CodeModeRefusal)> = vec![
            (
                CodeModeFacts {
                    allow_code_mode: false,
                    ..ok
                },
                CodeModeRefusal::NotAllowed,
            ),
            (
                CodeModeFacts {
                    target: &range,
                    ..ok
                },
                CodeModeRefusal::Snapshot,
            ),
            (
                CodeModeFacts {
                    browse: Some(&tag),
                    ..ok
                },
                CodeModeRefusal::BrowsingRevision,
            ),
            (
                CodeModeFacts {
                    browse: Some(&head),
                    ..ok
                },
                CodeModeRefusal::BrowsingRevision,
            ),
            (
                CodeModeFacts {
                    workdir: None,
                    ..ok
                },
                CodeModeRefusal::NoWorkingTree,
            ),
            (
                CodeModeFacts {
                    worktree: WorktreePresence::Missing,
                    ..ok
                },
                CodeModeRefusal::WorktreeMissing,
            ),
            (
                CodeModeFacts {
                    worktree: WorktreePresence::Prunable,
                    ..ok
                },
                CodeModeRefusal::WorktreeMissing,
            ),
            (
                CodeModeFacts {
                    trusted: false,
                    ..ok
                },
                CodeModeRefusal::Untrusted,
            ),
        ];
        for (facts, refusal) in cases {
            assert_eq!(code_mode_refusal(&facts), Some(refusal), "{facts:?}");
            assert!(!refusal.sentence().is_empty());
            assert!(!refusal.sentence().contains("docs/"), "{refusal:?}");
        }
        // Trust is asked last: an untrusted worktree's comparison is refused for what it is.
        assert_eq!(
            code_mode_refusal(&CodeModeFacts {
                trusted: false,
                target: &range,
                ..ok
            }),
            Some(CodeModeRefusal::Snapshot)
        );
    }

    #[test]
    fn only_the_agents_that_ask_are_offered_code_mode() {
        let target = DiffTarget::BranchAndWorkingTree;
        let workdir = Path::new("/work/repo");
        for (command, agent) in [
            ("opencode acp", CodeAgent::Opencode),
            ("/usr/local/bin/opencode acp", CodeAgent::Opencode),
            ("'/opt/my tools/opencode' acp", CodeAgent::Opencode),
            ("opencode-ai acp", CodeAgent::Opencode),
            ("OpenCode.exe acp", CodeAgent::Opencode),
            ("codex-acp", CodeAgent::Codex),
            ("/opt/bin/codex-acp", CodeAgent::Codex),
            (
                "copilot --acp --stdio --available-tools=glintdiff",
                CodeAgent::Copilot,
            ),
            ("copilot --acp --stdio", CodeAgent::Copilot),
            ("claude-agent-acp", CodeAgent::ClaudeAgent),
            ("/usr/local/bin/claude-agent-acp", CodeAgent::ClaudeAgent),
        ] {
            let mut config = opencode();
            config.acp.command = command.to_string();
            assert_eq!(code_mode_agent(&config), Ok(agent), "{command}");
            assert_eq!(code_mode_refusal(&facts(&config, &target, workdir)), None);
        }
        for command in [
            "",
            "agy acp",
            "gemini --acp",
            "grok --permission-mode default agent stdio",
            "claude-code-acp",
            "npx opencode-ai acp",
            "npx @agentclientprotocol/claude-agent-acp",
            "env codex-acp",
            "sh -c 'opencode acp'",
            "opencoder acp",
            "'unclosed",
        ] {
            let mut config = opencode();
            config.acp.command = command.to_string();
            assert_eq!(code_mode_agent(&config), Err(CodeModeRefusal::Agent));
            assert_eq!(
                code_mode_refusal(&facts(&config, &target, workdir)),
                Some(CodeModeRefusal::Agent),
                "{command}"
            );
        }
        // Claude Code and the API backends have no Code Mode, whatever the ACP command says:
        // they are told what to pick instead.
        for backend in [
            AssistantBackend::ClaudeCode,
            AssistantBackend::Anthropic,
            AssistantBackend::OpenAi,
        ] {
            let config = AssistantConfig {
                backend,
                ..opencode()
            };
            assert_eq!(code_mode_agent(&config), Err(CodeModeRefusal::Backend));
            assert_eq!(
                code_mode_refusal(&facts(&config, &target, workdir)),
                Some(CodeModeRefusal::Backend)
            );
        }
        let sentence = CodeModeRefusal::Backend.sentence();
        assert!(
            sentence.contains("Code Mode needs an ACP agent"),
            "{sentence}"
        );
        assert!(sentence.contains("claude-agent-acp"), "{sentence}");
        assert!(sentence.contains("stay read-only"), "{sentence}");
        let off = AssistantConfig {
            backend: AssistantBackend::Off,
            ..opencode()
        };
        assert_eq!(code_mode_agent(&off), Err(CodeModeRefusal::Agent));
    }

    #[test]
    fn copilot_with_a_switch_that_lets_it_do_more_is_refused_before_anything_is_asked() {
        let target = DiffTarget::BranchAndWorkingTree;
        let workdir = Path::new("/work/repo");
        for (command, refusal) in [
            (
                "copilot --acp --stdio --allow-all",
                CodeModeRefusal::CopilotSwitch(CopilotSwitch::Named {
                    switch: "--allow-all",
                    why: "it lets Copilot act without asking you",
                }),
            ),
            (
                "copilot --acp --allow-tool=write",
                CodeModeRefusal::CopilotSwitch(CopilotSwitch::Named {
                    switch: "--allow-tool",
                    why: "it lets Copilot act without asking you",
                }),
            ),
            (
                "copilot --acp --worktree feature",
                CodeModeRefusal::CopilotSwitch(CopilotSwitch::Named {
                    switch: "--worktree",
                    why: "it gives Copilot another folder, or loads configuration that runs \
                          code without asking",
                }),
            ),
            (
                "copilot --acp -sC/srv/other",
                CodeModeRefusal::CopilotSwitch(CopilotSwitch::Combined),
            ),
        ] {
            let mut config = opencode();
            config.acp.command = command.to_string();
            assert_eq!(code_mode_agent(&config), Err(refusal), "{command}");
            // Refused before the trust question: an untrusted worktree hears this, not that it
            // is untrusted.
            assert_eq!(
                code_mode_refusal(&CodeModeFacts {
                    trusted: false,
                    ..facts(&config, &target, workdir)
                }),
                Some(refusal),
                "{command}"
            );
            let sentence = refusal.sentence();
            assert!(sentence.contains("GitHub Copilot CLI"), "{sentence}");
            assert!(sentence.contains("Settings → Assistant"), "{sentence}");
            assert!(!sentence.contains("docs/"), "{sentence}");
        }
        assert!(
            CodeModeRefusal::CopilotSwitch(CopilotSwitch::Named {
                switch: "--allow-all",
                why: "it lets Copilot act without asking you",
            })
            .sentence()
            .contains("`--allow-all`")
        );
        // The same switches mean nothing to another agent, and Copilot without one is offered.
        for (command, agent) in [
            ("opencode acp --allow-all", CodeAgent::Opencode),
            ("copilot --acp --stdio -s", CodeAgent::Copilot),
        ] {
            let mut config = opencode();
            config.acp.command = command.to_string();
            assert_eq!(code_mode_agent(&config), Ok(agent), "{command}");
        }
    }

    #[test]
    fn a_worktree_is_present_only_with_its_git_directory() {
        let scratch = tempfile::tempdir().unwrap();
        let main = scratch.path().join("main");
        std::fs::create_dir_all(main.join(".git")).unwrap();
        assert_eq!(WorktreePresence::check(&main), WorktreePresence::Present);
        assert_eq!(
            WorktreePresence::check(&scratch.path().join("gone")),
            WorktreePresence::Missing
        );
        let plain = scratch.path().join("plain");
        std::fs::create_dir(&plain).unwrap();
        assert_eq!(WorktreePresence::check(&plain), WorktreePresence::Missing);

        // A linked worktree: its `.git` file names the administrative directory.
        let admin = main.join(".git").join("worktrees").join("linked");
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::write(admin.join("HEAD"), "ref: refs/heads/feat\n").unwrap();
        let linked = scratch.path().join("linked");
        std::fs::create_dir(&linked).unwrap();
        std::fs::write(
            linked.join(".git"),
            format!("gitdir: {}\n", admin.display()),
        )
        .unwrap();
        assert_eq!(WorktreePresence::check(&linked), WorktreePresence::Present);
        // Git pruned the administrative directory: the worktree is prunable.
        std::fs::remove_dir_all(&admin).unwrap();
        assert_eq!(WorktreePresence::check(&linked), WorktreePresence::Prunable);
        std::fs::write(linked.join(".git"), "not a gitdir line\n").unwrap();
        assert_eq!(WorktreePresence::check(&linked), WorktreePresence::Prunable);
    }

    #[test]
    fn the_broker_hands_each_answer_to_its_request_once() {
        let broker = PermissionBroker::default();
        let (first, mut first_rx) = broker.register().unwrap();
        let (second, mut second_rx) = broker.register().unwrap();
        assert_ne!(first, second);
        assert_eq!(broker.waiting(), 2);
        assert!(broker.respond(first, PermissionDecision::AllowOnce));
        assert!(
            !broker.respond(first, PermissionDecision::Reject),
            "answered once"
        );
        assert_eq!(first_rx.try_recv(), Ok(PermissionDecision::AllowOnce));
        assert_eq!(broker.waiting(), 1);
        assert_eq!(broker.cancel_all(), 1);
        assert_eq!(second_rx.try_recv(), Ok(PermissionDecision::Cancelled));
        assert!(!broker.respond(99, PermissionDecision::AllowOnce));
        broker.close();
        assert!(
            broker.register().is_none(),
            "a closed broker takes no request"
        );
    }

    #[test]
    fn the_session_allowlist_is_for_one_working_tree_and_clears() {
        let allowlist = SessionAllowlist::default();
        let here = Path::new("/work/repo");
        assert!(!allowlist.allows(here) && !allowlist.is_given());
        allowlist.allow(here);
        assert!(allowlist.allows(here) && allowlist.is_given());
        assert!(!allowlist.allows(Path::new("/work/other")));
        let shared = allowlist.clone();
        shared.clear();
        assert!(!allowlist.allows(here) && !allowlist.is_given());
        // A turn from before that sets nothing and is allowed nothing; the next one starts anew.
        allowlist.allow(here);
        let next = shared.for_turn();
        assert!(!next.allows(here));
        next.allow(here);
        assert!(next.allows(here) && shared.for_turn().allows(here));
        assert!(!allowlist.allows(here));
    }

    #[cfg(unix)]
    #[test]
    fn edits_are_inside_only_when_every_resolved_path_is() {
        let scratch = tempfile::tempdir().unwrap();
        let repo = scratch.path().join("repo");
        let outside = scratch.path().join("outside");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".git").join("hooks")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(repo.join("src").join("lib.rs"), "").unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("escape")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), repo.join("dangling")).unwrap();
        std::os::unix::fs::symlink(repo.join("src"), repo.join("inner")).unwrap();

        let inside = |paths: &[&str]| {
            let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
            edit_paths_inside(&repo, &paths)
        };
        let abs = |rel: &str| repo.join(rel).display().to_string();
        assert!(inside(&["src/lib.rs"]));
        assert!(inside(&[&abs("src/lib.rs")]));
        // A file that does not exist yet, in a directory that does not either.
        assert!(inside(&["src/new/module.rs"]));
        assert!(inside(&["inner/lib.rs"]), "a link that stays inside");
        assert!(inside(&["src/lib.rs", "src/other.rs"]));

        assert!(!inside(&[]), "no path is no edit to allow");
        assert!(!inside(&["../outside/x"]));
        assert!(!inside(&["src/../../outside/x"]));
        assert!(!inside(&["escape/x"]), "a link that leads out");
        assert!(!inside(&["escape"]));
        assert!(!inside(&["dangling"]), "a link that leads nowhere");
        assert!(!inside(&[&outside.join("x").display().to_string()]));
        assert!(
            !inside(&["src/lib.rs", "../outside/x"]),
            "one path out is out"
        );
        assert!(!inside(&[".git/hooks/pre-commit"]));
        assert!(!inside(&[".git/config"]));
        assert!(!inside(&["vendor/.git/config"]));
        assert!(!inside(&["."]), "the working tree itself is no file");
        assert!(!inside(&[""]));
    }

    #[test]
    fn the_session_allowance_never_covers_what_other_programs_run_or_read() {
        let scratch = tempfile::tempdir().unwrap();
        let repo = scratch.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        gix::init(&repo).unwrap();
        let covers = |paths: &[&str]| {
            let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
            session_covers(&repo, &paths)
        };
        assert!(covers(&["src/lib.rs", "README.md"]));
        assert!(!covers(&[]));
        assert!(!covers(&["../elsewhere.rs"]));
        for kept in [
            ".husky/pre-commit",
            ".envrc",
            "web/.envrc",
            ".claude/settings.json",
            ".mcp.json",
            ".vscode/tasks.json",
            ".pre-commit-config.yaml",
            ".cargo/config.toml",
            ".github/workflows/ci.yml",
            ".opencode/plugin/tool.ts",
            "src/.hidden/lib.rs",
            "opencode.json",
            "opencode.jsonc",
            "mise.toml",
            "tools/mise.toml",
            "mise.local.toml",
            "mise.production.toml",
            "MISE.Local.Dev.TOML",
            "mise/config.toml",
            "tools/Mise/config.toml",
            ".mise/config.toml",
            ".config/mise/config.toml",
            "lefthook.yml",
            "lefthook.yaml",
            "lefthook.json",
            "lefthook.jsonc",
            "lefthook.toml",
            "lefthook-local.yml",
            "lefthook-local.yaml",
            "LEFTHOOK-LOCAL.YML",
            "web/Lefthook.Toml",
            "AGENTS.md",
            "AGENT.md",
            "docs/agent.md",
            "docs/AGENTS.md",
            "CLAUDE.md",
            "GEMINI.md",
            "pkg/gemini.md",
            "agents.md",
        ] {
            assert!(!covers(&[kept]), "{kept}");
            assert!(!covers(&["src/lib.rs", kept]), "{kept} among others");
            assert!(
                kept_from_session(&repo, Path::new(kept)).is_some(),
                "{kept}"
            );
        }
        assert_eq!(
            kept_from_session(&repo, Path::new(".mcp.json")),
            Some(DOT_REASON)
        );
        // The same names to a file system that ignores case as macOS does.
        for spelled in [
            "mi\u{17f}e.toml",
            "mi\u{17f}e.dev.toml",
            "tools/Mi\u{17f}E/config.toml",
            "opencode.j\u{17f}on",
            "AGENT\u{17f}.md",
            "lefthoo\u{212a}.yml",
        ] {
            assert!(!covers(&[spelled]), "{spelled}");
        }
        // Other spellings of such a name on Windows, and the names of other files elsewhere.
        for spelled in [
            "mise.toml::$DATA",
            "lefthook.yml::$DATA",
            "mise.toml.",
            "AGENTS.md ",
            "mise./config.toml",
            "src/lib.rs:stream",
        ] {
            assert_eq!(covers(&[spelled]), !cfg!(windows), "{spelled:?}");
            let whole = crate::paths::resolved(&repo).unwrap().join(spelled);
            let whole = whole.to_str().unwrap();
            assert_eq!(covers(&[whole]), !cfg!(windows), "{whole:?}");
        }
        let whole = crate::paths::resolved(&repo).unwrap().join("src/lib.rs");
        assert!(covers(&[whole.to_str().unwrap()]), "{whole:?}");
        // Each name has its reason.
        for kept in KEPT_FROM_SESSION {
            assert!(!kept.reason.is_empty(), "{}", kept.name);
        }
        // Ordinary source files stay covered, a dot inside a name included.
        for covered in [
            "src/lib.rs",
            "src/main.rs",
            "Cargo.toml",
            "web/app.config.ts",
            "docs/guide.md",
            "src/mise.rs",
            "promise.toml",
            "mise..toml",
            "lefthook.md",
            "docs/agents-guide.md",
        ] {
            assert!(covers(&[covered]), "{covered}");
            assert_eq!(
                kept_from_session(&repo, Path::new(covered)),
                None,
                "{covered}"
            );
        }

        // A hooks directory the repository's configuration names inside the working tree,
        // and everything below it, wherever the path is written from and whatever its case,
        // also before the directory exists.
        assert!(covers(&["githooks/pre-commit"]));
        let config = repo.join(".git/config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str("[core]\n\thooksPath = githooks\n");
        std::fs::write(&config, text).unwrap();
        assert!(!repo.join("githooks").exists());
        assert!(!covers(&["githooks/pre-commit"]));
        assert!(!covers(&["githooks"]));
        assert!(!covers(&["GitHooks/pre-commit"]));
        let absolute = crate::paths::resolved(&repo)
            .unwrap()
            .join("githooks/post-merge");
        assert!(!covers(&[absolute.to_str().unwrap()]));
        assert_eq!(
            kept_from_session(&repo, Path::new("githooks/pre-push")),
            Some(HOOKS_REASON)
        );
        std::fs::create_dir_all(repo.join("githooks")).unwrap();
        assert!(!covers(&["GITHOOKS/pre-commit"]));
        assert!(covers(&["src/githooks.rs"]));

        // Any name can be the one of that directory.
        let text = std::fs::read_to_string(&config).unwrap();
        let text = text.replace("= githooks", "= Prüfung/off-kißhooks");
        std::fs::write(&config, text).unwrap();
        for hook in [
            "Prüfung/off-kißhooks/pre-commit",
            "PRÜFUNG/OFF-KISSHOOKS/pre-commit",
            "pru\u{308}fung/o\u{fb00}-\u{212a}i\u{17f}\u{17f}hook\u{17f}/pre-commit",
        ] {
            assert_eq!(
                kept_from_session(&repo, Path::new(hook)),
                Some(HOOKS_REASON),
                "{hook}"
            );
        }
        assert!(covers(&["Prufung/off-kisshooks/pre-commit"]));
    }

    #[cfg(unix)]
    #[test]
    fn the_session_allowance_never_covers_a_file_with_other_names() {
        let scratch = tempfile::tempdir().unwrap();
        let repo = scratch.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "fn a() {}\n").unwrap();
        assert!(session_covers(&repo, &[PathBuf::from("src/lib.rs")]));
        // Another name of the same file, outside the working tree.
        std::fs::hard_link(repo.join("src/lib.rs"), scratch.path().join("elsewhere")).unwrap();
        assert!(!session_covers(&repo, &[PathBuf::from("src/lib.rs")]));
        assert_eq!(
            kept_from_session(&repo, Path::new("src/lib.rs")),
            Some(LINKED_REASON)
        );
        // A file that does not exist yet has no other names.
        assert!(session_covers(&repo, &[PathBuf::from("src/new.rs")]));
    }

    fn git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A repository, canonical, with files that are tracked, ignored in each way Git has, and
    /// named like environment files.
    fn repo_with_private_files(dir: &Path) -> PathBuf {
        let dir = crate::paths::resolved(dir).unwrap();
        let repo = dir.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        let excludes = dir.join("global-ignore");
        std::fs::write(&excludes, "everywhere.txt\n").unwrap();
        git(
            &repo,
            &["config", "core.excludesFile", excludes.to_str().unwrap()],
        );
        std::fs::create_dir_all(repo.join(".git/info")).unwrap();
        std::fs::write(repo.join(".git/info/exclude"), "excluded.txt\n").unwrap();
        for path in [
            "src/lib.rs",
            "kept.gen",
            "build/kept.txt",
            "linked.env.txt",
            "build/out.txt",
            "build/deep/x.txt",
            "loose.gen",
            "ignored.txt",
            "web/local.txt",
            "excluded.txt",
            "everywhere.txt",
            "notes.txt",
            "src/environment.rs",
            ".env",
            ".env.local",
            "prod.env",
            "web/.env",
            "upper/.ENV",
            "upper/Prod.Env.Yaml",
            ".envrc",
            ".env.example",
            "web/prod.ENV.example",
            "nested/a.txt",
            "nested/deep/b.txt",
            "sub/a.txt",
        ] {
            write(&repo, path, "text\n");
        }
        write(&repo, ".gitignore", "ignored.txt\nbuild/\n*.gen\n");
        write(&repo, "web/.gitignore", "local.txt\n");
        git(&repo, &["add", ".gitignore", "src/lib.rs"]);
        git(&repo, &["add", "-f", "kept.gen", "build/kept.txt"]);
        git(
            &repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000,1111111111111111111111111111111111111111,sub",
            ],
        );
        git(&repo.join("nested"), &["init", "-q"]);
        repo
    }

    #[test]
    fn opening_an_environment_file_or_one_git_ignores_needs_asking() {
        let scratch = tempfile::tempdir().unwrap();
        let repo = repo_with_private_files(scratch.path());
        let asks = |path: &str| read_needs_asking(&repo, Path::new(path));
        let abs = |path: &str| repo.join(path).display().to_string();

        for ordinary in [
            "src/lib.rs",
            "./src/lib.rs",
            "src",
            "src/",
            ".",
            "notes.txt",
            ".gitignore",
            "web",
            // Not environment files.
            "src/environment.rs",
            ".env.example",
            "web/prod.ENV.example",
            // Match an ignore rule, but are tracked.
            "kept.gen",
            "build/kept.txt",
        ] {
            assert!(!asks(ordinary), "{ordinary}");
            assert!(!asks(&abs(ordinary)), "{ordinary}, absolute");
        }
        for private in [
            ".env",
            ".env.local",
            "prod.env",
            "web/.env",
            "upper/.ENV",
            "upper/Prod.Env.Yaml",
            "linked.env.txt",
            ".envrc",
            // Ignored by a file of the working tree, also one further down.
            "ignored.txt",
            "loose.gen",
            "web/local.txt",
            // In an ignored folder, and the folder.
            "build/out.txt",
            "build/deep/x.txt",
            "build/deep",
            "build",
            // Ignored by the repository's and the user's own files.
            "excluded.txt",
            "everywhere.txt",
            // In another case: the same file where the file system says so, else none.
            "IGNORED.TXT",
            "BUILD/out.txt",
            "Excluded.txt",
            // Another repository in this one, and a submodule.
            "nested",
            "nested/a.txt",
            "nested/deep/b.txt",
            "sub",
            "sub/a.txt",
            // Not there.
            "missing.txt",
            "src/missing/x.rs",
            "src/lib.rs/x",
            // Not inside, or not plainly.
            ".git/config",
            ".git",
            "nested/.git/config",
            "src/../src/lib.rs",
            "../repo/src/lib.rs",
            "../global-ignore",
            "/etc/hosts",
            "~/notes.txt",
            "",
        ] {
            assert!(asks(private), "{private}");
            assert!(
                private.is_empty() || asks(&abs(private)),
                "{private}, absolute"
            );
        }
    }

    #[test]
    fn a_file_git_ignores_needs_asking_under_its_name_in_either_unicode_form() {
        // `café.txt` composed (NFC) and decomposed (NFD).
        let composed = "caf\u{e9}.txt";
        let decomposed = "cafe\u{301}.txt";
        for precompose in ["true", "false"] {
            for (rule, on_disk) in [(composed, decomposed), (decomposed, composed)] {
                let scratch = tempfile::tempdir().unwrap();
                let repo = crate::paths::resolved(scratch.path()).unwrap().join("repo");
                std::fs::create_dir(&repo).unwrap();
                git(&repo, &["init", "-q"]);
                git(&repo, &["config", "core.precomposeUnicode", precompose]);
                write(&repo, ".gitignore", &format!("{rule}\n"));
                write(&repo, "src/lib.rs", "fn a() {}\n");
                write(&repo, on_disk, "text\n");
                git(&repo, &["add", ".gitignore", "src/lib.rs"]);
                let case = format!("precompose {precompose}, rule {rule:?}, on disk {on_disk:?}");
                for name in [composed, decomposed] {
                    assert!(
                        read_needs_asking(&repo, Path::new(name)),
                        "{case}: {name:?}"
                    );
                    assert!(
                        read_needs_asking(&repo, &repo.join(name)),
                        "{case}: {name:?}, absolute"
                    );
                    assert!(
                        reads_need_asking(&repo, &[PathBuf::from("src/lib.rs"), name.into()]),
                        "{case}: {name:?} with another"
                    );
                }
                assert!(!read_needs_asking(&repo, Path::new("src/lib.rs")), "{case}");
            }
        }

        // A form that is tracked does not excuse another that is ignored.
        let scratch = tempfile::tempdir().unwrap();
        let repo = crate::paths::resolved(scratch.path()).unwrap().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        write(&repo, ".gitignore", &format!("{decomposed}\n"));
        write(&repo, composed, "text\n");
        git(&repo, &["add", "-f", ".gitignore", composed]);
        assert!(read_needs_asking(&repo, Path::new(composed)));
    }

    /// On Windows `name:stream` names a stream of the file `name`. A file of that name here, which
    /// Git tracks and nothing else would ask for, still needs asking.
    #[cfg(unix)]
    #[test]
    fn a_path_with_a_colon_in_a_part_needs_asking() {
        let scratch = tempfile::tempdir().unwrap();
        let repo = repo_with_private_files(scratch.path());
        let paths = ["notes.txt:secret", "notes.txt::$DATA", "src:x/lib.rs"];
        for path in paths {
            write(&repo, path, "text\n");
        }
        git(
            &repo,
            &["add", "-f", "--"]
                .into_iter()
                .chain(paths)
                .collect::<Vec<_>>(),
        );
        for path in paths {
            assert!(read_needs_asking(&repo, Path::new(path)), "{path}");
            assert!(
                read_needs_asking(&repo, &repo.join(path)),
                "{path}, absolute"
            );
        }
        assert!(!read_needs_asking(&repo, Path::new("notes.txt")));
        assert!(!reads_need_asking(&repo, &[]));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_needs_asking_for_what_it_leads_to_and_for_its_own_name() {
        use std::os::unix::fs::symlink;
        let scratch = tempfile::tempdir().unwrap();
        let repo = repo_with_private_files(scratch.path());
        let asks = |path: &str| read_needs_asking(&repo, Path::new(path));
        let link = |to: &str, name: &str| symlink(repo.join(to), repo.join(name)).unwrap();

        link("src/lib.rs", "to-tracked");
        link("src", "to-src");
        for ordinary in ["to-tracked", "to-src", "to-src/lib.rs"] {
            assert!(!asks(ordinary), "{ordinary}");
        }

        for (to, name) in [
            (".env", "to-env"),
            (".env.local", "to-env-local"),
            ("prod.env", "to-prod"),
            ("upper/.ENV", "to-upper"),
            (".envrc", "to-envrc"),
            ("ignored.txt", "to-ignored"),
            ("build/out.txt", "to-out"),
            ("excluded.txt", "to-excluded"),
            ("everywhere.txt", "to-everywhere"),
            ("nested/a.txt", "to-nested-file"),
            ("sub/a.txt", "to-sub-file"),
            (".git/config", "to-git"),
            ("missing.txt", "to-nothing"),
            // An ordinary file under a name that is not.
            ("src/lib.rs", "src/.env"),
            ("src/lib.rs", "build/link.rs"),
        ] {
            link(to, name);
            assert!(asks(name), "{name}");
        }
        for (to, name, below) in [
            ("build", "to-build", "to-build/out.txt"),
            ("nested", "to-nested", "to-nested/a.txt"),
            ("web", "to-web", "to-web/local.txt"),
            ("..", "to-above", "to-above/global-ignore"),
        ] {
            link(to, name);
            assert!(asks(below), "{below}");
        }
        assert!(asks("to-build"));
        assert!(asks("to-nested"));
        assert!(asks("to-above"));

        // A tracked link to a file that needs asking.
        git(&repo, &["add", "-f", "to-env"]);
        assert!(asks("to-env"));
        // A hard link is not recognised: it is a file of its own name.
        std::fs::hard_link(repo.join(".env"), repo.join("plain.txt")).unwrap();
        assert!(!asks("plain.txt"));
    }

    #[test]
    fn a_file_needs_asking_when_git_cannot_say_whether_it_ignores_it() {
        let scratch = tempfile::tempdir().unwrap();
        let repo = repo_with_private_files(scratch.path());
        let file = Path::new("lib.rs");
        assert!(!read_needs_asking(&repo, &Path::new("src").join(file)));
        // The working tree is not the repository's, and there is none.
        assert!(read_needs_asking(&repo.join("src"), file));
        let plain = scratch.path().join("plain");
        write(&plain, "lib.rs", "text\n");
        assert!(read_needs_asking(&plain, file));
        assert!(read_needs_asking(&scratch.path().join("missing"), file));
        // A folder whose own `.git` cannot be looked for.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = repo.join("locked");
            std::fs::create_dir(&locked).unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            let asks = read_needs_asking(&repo, Path::new("locked"));
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(asks);
            assert!(!read_needs_asking(&repo, Path::new("locked")));
        }
        // A repository whose working tree is another folder (`core.worktree`): its rules are
        // about that folder.
        let elsewhere = scratch.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        git(
            &repo,
            &["config", "core.worktree", elsewhere.to_str().unwrap()],
        );
        assert!(read_needs_asking(&repo, &Path::new("src").join(file)));
        git(&repo, &["config", "--unset", "core.worktree"]);
        assert!(!read_needs_asking(&repo, &Path::new("src").join(file)));
        // An index that cannot be read.
        std::fs::write(repo.join(".git/index"), "not an index").unwrap();
        assert!(read_needs_asking(&repo, &Path::new("src").join(file)));
    }

    #[test]
    fn a_linked_worktree_has_the_repositorys_ignore_rules() {
        let scratch = tempfile::tempdir().unwrap();
        let repo = repo_with_private_files(scratch.path());
        git(&repo, &["rm", "-q", "-f", "--cached", "sub"]);
        git(&repo, &["commit", "-q", "-m", "First"]);
        let linked = crate::paths::resolved(scratch.path())
            .unwrap()
            .join("linked");
        git(&repo, &["worktree", "add", "-q", linked.to_str().unwrap()]);
        for path in ["excluded.txt", "everywhere.txt", "ignored.txt", "notes.txt"] {
            write(&linked, path, "text\n");
            assert_eq!(
                read_needs_asking(&linked, Path::new(path)),
                path != "notes.txt",
                "{path}"
            );
        }
        assert!(!read_needs_asking(&linked, Path::new("src/lib.rs")));
        assert!(read_needs_asking(&linked, Path::new(".git")));
    }

    #[test]
    fn a_read_is_ordinary_only_when_it_names_one_ordinary_path() {
        let scratch = tempfile::tempdir().unwrap();
        let repo = repo_with_private_files(scratch.path());
        let ordinary = |paths: &[&str]| {
            let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
            is_ordinary_read(&repo, &paths)
        };
        let abs = repo.join("src/lib.rs").display().to_string();
        assert!(ordinary(&["src/lib.rs"]));
        assert!(ordinary(&[&abs, "src/lib.rs"]), "the same file twice");
        assert!(ordinary(&["."]));
        assert!(!ordinary(&[]));
        assert!(!ordinary(&["src/lib.rs", "notes.txt"]));
        assert!(!ordinary(&["src/lib.rs", ".env"]));
        assert!(!ordinary(&["src/lib.rs", "/etc/hosts"]));
        assert!(!ordinary(&[".env"]));
        assert!(!is_ordinary_read(
            &scratch.path().join("missing"),
            &[PathBuf::from("src/lib.rs")]
        ));
    }

    #[test]
    fn the_approval_of_a_read_holds_for_that_read_only() {
        let scratch = tempfile::tempdir().unwrap();
        let repo = repo_with_private_files(scratch.path());
        let paths = |paths: &[&str]| -> Vec<PathBuf> { paths.iter().map(PathBuf::from).collect() };
        let approval = Approval::new(&repo, PermissionKind::Read, &paths(&[".env"]), &[]);
        let abs = repo.join(".env").display().to_string();
        assert!(approval.covers_read(&repo, &paths(&[&abs, ".env"])));
        assert!(!approval.covers_read(&repo, &paths(&[".env", "prod.env"])));
        assert!(!approval.exceeded_by(&repo, Some(PermissionKind::Read), &paths(&[&abs]), &[]));
        assert!(approval.exceeded_by(&repo, None, &paths(&["prod.env"]), &[]));
        for kind in [
            PermissionKind::Edit,
            PermissionKind::Delete,
            PermissionKind::Move,
            PermissionKind::Execute,
            PermissionKind::Fetch,
            PermissionKind::Search,
            PermissionKind::Other,
        ] {
            assert!(
                approval.exceeded_by(&repo, Some(kind), &[], &[]),
                "{kind:?}"
            );
        }
        // An approval of anything else is none of a read.
        let edit = Approval::new(&repo, PermissionKind::Edit, &paths(&[".env"]), &[]);
        assert!(!edit.covers_read(&repo, &paths(&[".env"])));
    }

    #[test]
    fn code_mode_waits_for_the_disk_only_when_nothing_else_refuses_it() {
        let config = opencode();
        let checked_out = DiffTarget::BranchAndWorkingTree;
        let workdir = Path::new("/work/repo");
        let mut ask = facts(&config, &checked_out, workdir);
        // What is on the disk is never taken from the facts a frontend fills in.
        ask.worktree = WorktreePresence::Missing;
        ask.trusted = false;
        assert_eq!(code_mode_state(&ask, None), CodeModeState::Checking);
        let read = |worktree, trusted| Some(Some(DiskFacts { worktree, trusted }));
        assert_eq!(
            code_mode_state(&ask, read(WorktreePresence::Present, true)),
            CodeModeState::Ready
        );
        assert_eq!(
            code_mode_state(&ask, read(WorktreePresence::Present, false)),
            CodeModeState::Refused(CodeModeRefusal::Untrusted)
        );
        assert_eq!(
            code_mode_state(&ask, read(WorktreePresence::Prunable, true)),
            CodeModeState::Refused(CodeModeRefusal::WorktreeMissing)
        );
        assert_eq!(
            code_mode_state(&ask, Some(None)),
            CodeModeState::Refused(CodeModeRefusal::Unchecked)
        );
        // What refuses it without the disk is said at once.
        ask.allow_code_mode = false;
        assert_eq!(
            code_mode_state(&ask, None),
            CodeModeState::Refused(CodeModeRefusal::NotAllowed)
        );
    }

    #[test]
    fn a_request_out_of_sight_is_named_in_one_line() {
        let ask = |kind, targets: &[&str]| {
            waiting_sentence(
                "opencode",
                &PermissionPrompt {
                    id: 1,
                    tool_call_id: "call-1".to_string(),
                    kind,
                    title: "Some\ntool".to_string(),
                    targets: targets.iter().map(|t| t.to_string()).collect(),
                    files: Vec::new(),
                    session_eligible: false,
                    more: Vec::new(),
                    change: None,
                },
            )
        };
        use PermissionKind as K;
        for (kind, targets, sentence) in [
            (K::Edit, &["src/net/client.rs"][..], "edit client.rs"),
            (K::Edit, &["a/b.rs", "c.rs"], "edit b.rs and 1 more file"),
            (K::Edit, &["a", "b", "c"], "edit a and 2 more files"),
            (K::Edit, &[], "edit a file"),
            (K::Delete, &["old.rs"], "delete old.rs"),
            (
                K::Move,
                &["old.rs", "new.rs"],
                "move old.rs and 1 more file",
            ),
            (K::Read, &[".env"], "open .env"),
            (K::Execute, &["cargo test\n  --all"], "run cargo test --all"),
            (K::Execute, &[], "run a command"),
            (
                K::Fetch,
                &["https://example.com"],
                "fetch https://example.com",
            ),
            (K::Search, &[], "search the worktree"),
            (K::Other, &[], "use Some tool"),
        ] {
            assert_eq!(ask(kind, targets), format!("opencode asks to {sentence}"));
        }
        let long = "x".repeat(400);
        assert!(ask(K::Execute, &[&long]).chars().count() < 90);
    }

    #[test]
    fn the_disk_is_read_off_the_calling_thread_and_kept_per_working_tree() {
        let scratch = tempfile::tempdir().unwrap();
        let repo = scratch.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        gix::init(&repo).unwrap();
        let repo = crate::paths::resolved(&repo).unwrap();
        let trust_file = scratch.path().join("state/code_mode_trust.json");
        let mut disk = CodeModeDisk::default();
        assert_eq!(disk.facts(&repo), None);

        let (woke, wakes) = std::sync::mpsc::channel();
        let notify = move || {
            let _ = woke.send(());
        };
        disk.keep(Some(&repo), Some(&trust_file), notify.clone());
        assert!(disk.is_checking());
        // Asked again while it looks: no second look.
        disk.keep(Some(&repo), Some(&trust_file), || panic!("a second look"));
        wakes
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        let answer = disk.poll().unwrap();
        assert_eq!(answer.workdir, repo);
        let untrusted = DiskFacts {
            worktree: WorktreePresence::Present,
            trusted: false,
        };
        assert_eq!(answer.facts, Some(untrusted));
        assert!(!disk.is_checking());
        assert_eq!(disk.facts(&repo), Some(Some(untrusted)));
        // Known: kept, no look.
        disk.keep(Some(&repo), Some(&trust_file), || panic!("looked again"));
        assert!(!disk.is_checking());

        // Trusting records it on the thread and reads the facts again.
        disk.trust(&repo, &trust_file, chrono::Utc::now(), notify.clone());
        let answer = disk.wait().unwrap();
        assert!(answer.trusted_now);
        assert_eq!(answer.trust_error, None);
        assert_eq!(
            disk.facts(&repo),
            Some(Some(DiskFacts {
                worktree: WorktreePresence::Present,
                trusted: true,
            }))
        );
        assert!(crate::code_mode_trust::CodeModeTrust::is_trusted_in(
            Some(&trust_file),
            &repo
        ));

        // The trust is taken back elsewhere, which nothing here notices until the facts are
        // forgotten.
        crate::code_mode_trust::CodeModeTrust::revoke(&trust_file, &repo).unwrap();
        disk.keep(Some(&repo), Some(&trust_file), || panic!("looked again"));
        disk.forget();
        disk.keep(Some(&repo), Some(&trust_file), notify.clone());
        assert_eq!(disk.wait().unwrap().facts, Some(untrusted));
        // Forgetting does not drop a look that records a trust.
        disk.trust(&repo, &trust_file, chrono::Utc::now(), notify.clone());
        disk.forget();
        assert!(disk.wait().unwrap().trusted_now);

        // Another working tree is not known; keeping none forgets everything.
        assert_eq!(disk.facts(scratch.path()), None);
        disk.keep(None, None, || {});
        assert_eq!(disk.facts(&repo), None);
        assert!(!disk.is_checking());
    }

    #[test]
    fn a_card_takes_keys_only_once_it_has_shown_a_moment() {
        let start = std::time::Instant::now();
        let mut arming = PermissionArming::default();
        assert!(!arming.armed(1, start + PERMISSION_ARMING));
        arming.show(1, start);
        assert!(!arming.armed(1, start));
        assert!(!arming.armed(1, start + PERMISSION_ARMING / 2));
        assert!(arming.armed(1, start + PERMISSION_ARMING));
        // Shown again: not from the start.
        arming.show(1, start + PERMISSION_ARMING);
        assert!(arming.armed(1, start + PERMISSION_ARMING));
        // Out of sight and shown again: from then.
        arming.hide();
        assert!(!arming.armed(1, start + PERMISSION_ARMING * 2));
        arming.show(1, start + PERMISSION_ARMING * 2);
        assert!(!arming.armed(1, start + PERMISSION_ARMING * 2));
        assert!(arming.armed(1, start + PERMISSION_ARMING * 3));
        // The next request's card is new.
        arming.show(2, start + PERMISSION_ARMING);
        assert!(!arming.armed(2, start + PERMISSION_ARMING));
        assert!(!arming.armed(1, start + PERMISSION_ARMING * 4));
        assert!(PermissionArming::shown_since(3, start).armed(3, start + PERMISSION_ARMING));
    }

    #[test]
    fn the_registry_has_no_tool_that_resolves_or_writes_to_a_host() {
        // Core Invariants #6 and #7 hold in Code Mode: its agent gets this registry.
        for spec in super::super::tools::review_tool_specs() {
            let name = spec.name;
            for word in ["resolve", "publish", "github", "merge", "approve"] {
                assert!(!name.contains(word), "{name}");
            }
        }
    }

    #[test]
    fn code_mode_is_told_of_the_comment_tools_and_never_to_resolve() {
        let names: Vec<&str> = super::super::tools::review_tool_specs()
            .into_iter()
            .map(|spec| spec.name)
            .collect();
        for tool in [
            "list_open_comments",
            "reply_to_comment",
            "mark_comment_addressed",
        ] {
            assert!(names.contains(&tool), "{tool} is a review tool");
            assert!(CODE_SYSTEM_PROMPT.contains(&format!("`{tool}`")), "{tool}");
        }
        assert!(!CODE_SYSTEM_PROMPT.contains("resolve_comment"));
        assert!(CODE_SYSTEM_PROMPT.contains("Never resolve a comment"));
    }

    #[test]
    fn the_chip_counts_files() {
        assert_eq!(files_modified_chip(1), "1 file modified · Review changes →");
        assert_eq!(
            files_modified_chip(3),
            "3 files modified · Review changes →"
        );
        assert_eq!(AssistantMode::default(), AssistantMode::ReviewReadOnly);
        assert_eq!(AssistantMode::Code.toggled().label(), "Ask");
    }
}
