//! Code Mode: the assistant as a coding agent in Repo View, the one narrow exception to the
//! read-only assistant (Core Invariants #2 and #8 in `AGENTS.md`).
//!
//! Everywhere else the assistant reviews: its agent runs in a private directory of its own,
//! every permission request that is not for a review tool is refused, and an edit or command
//! that completes without asking stops it. In Code Mode an agent runs in the checked-out
//! working tree of the open worktree, and every edit, command or network fetch it asks for is
//! shown to the reviewer, who decides. This module holds what both frontends and the launch
//! share about it:
//!
//! - when Code Mode may run at all ([`code_mode_refusal`], the one check, with the sentence the
//!   reviewer is told);
//! - the permission channel between the agent's request and the reviewer's answer
//!   ([`PermissionPrompt`], [`PermissionDecision`], [`PermissionBroker`]);
//! - the reviewer's "Allow edits in repo (session)" ([`SessionAllowlist`]) and the rule for
//!   which calls it may answer ([`edit_paths_inside`]);
//! - what a turn changed in the working tree ([`WorkingTreeSnapshot`]).
//!
//! The agent process itself is started by [`super::private_dir::RepoHost`], and the protocol
//! side of the permission channel lives in [`super::acp`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use tokio::sync::oneshot;

use crate::config::{AssistantBackend, AssistantConfig};
use crate::git::{DiffTarget, GitRepository};
use crate::workspace_view::WorkspaceView;

/// What the assistant may do: review read-only, or work on the code with approvals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AssistantMode {
    /// The read-only review assistant of Review View and of Repo View's Ask: every rule of
    /// Core Invariant #8, unchanged.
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

/// The badge Review View's `AI` tab shows while Code Mode is allowed: the assistant there is
/// the read-only one, whatever Repo View does.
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
    /// The workspace shows Review View.
    ReviewView,
    /// The review is a snapshot read from the object database (a pull request or a
    /// comparison), not the checked-out working tree.
    Snapshot,
    /// Another revision of the repository is being browsed.
    BrowsingRevision,
    /// The repository has no working tree.
    NoWorkingTree,
    /// The worktree's directory is gone, or Git would prune it.
    WorktreeMissing,
    /// The backend or agent is not one Code Mode is offered for.
    Agent,
    /// The reviewer has not trusted this worktree for Code Mode yet.
    Untrusted,
}

impl CodeModeRefusal {
    pub fn sentence(self) -> &'static str {
        match self {
            Self::NotAllowed => {
                "Code Mode is off. Set allow_code_mode = true in the [assistant] section of \
                 config.toml to offer it in Repo View."
            }
            Self::ReviewView => {
                "Code Mode runs in Repo View only. The assistant in Review View is read-only."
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
            Self::Agent => {
                "Code Mode is offered for opencode only. Pick opencode as the ACP agent under \
                 Settings → Assistant."
            }
            Self::Untrusted => "This worktree has not been trusted for Code Mode yet.",
        }
    }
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
    pub view: WorkspaceView,
    pub target: &'a DiffTarget,
    /// A revision the repository is browsed at instead of its working tree. Anything here
    /// refuses Code Mode, whatever revision it names.
    pub browsing_rev: Option<&'a str>,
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
    if facts.view != WorkspaceView::Repo {
        return Some(CodeModeRefusal::ReviewView);
    }
    if !facts.target.is_checked_out() {
        return Some(CodeModeRefusal::Snapshot);
    }
    if facts.browsing_rev.is_some() {
        return Some(CodeModeRefusal::BrowsingRevision);
    }
    if facts.workdir.is_none() {
        return Some(CodeModeRefusal::NoWorkingTree);
    }
    if facts.worktree != WorktreePresence::Present {
        return Some(CodeModeRefusal::WorktreeMissing);
    }
    if code_mode_agent(facts.config).is_err() {
        return Some(CodeModeRefusal::Agent);
    }
    if !facts.trusted {
        return Some(CodeModeRefusal::Untrusted);
    }
    None
}

/// File names of the agents Code Mode is offered for: opencode only, for now.
const CODE_MODE_PROGRAMS: &[&str] = &["opencode", "opencode-ai"];

/// The agent command Code Mode would start, split into words, when the configuration names an
/// agent Code Mode is offered for: the ACP backend with a command whose program is opencode
/// itself. A wrapper (`npx`, `sh -c`, a script) is not recognised, so it is refused.
pub fn code_mode_agent(config: &AssistantConfig) -> Result<Vec<String>, CodeModeRefusal> {
    if config.backend != AssistantBackend::Acp {
        return Err(CodeModeRefusal::Agent);
    }
    let argv =
        super::acp::split_command(&config.acp.command).map_err(|_| CodeModeRefusal::Agent)?;
    let Some(program) = argv.first() else {
        return Err(CodeModeRefusal::Agent);
    };
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let base = [".exe", ".cmd"]
        .iter()
        .find_map(|ext| {
            let cut = base.len().checked_sub(ext.len())?;
            (base.is_char_boundary(cut) && base[cut..].eq_ignore_ascii_case(ext))
                .then(|| &base[..cut])
        })
        .unwrap_or(base);
    if CODE_MODE_PROGRAMS
        .iter()
        .any(|name| name.eq_ignore_ascii_case(base))
    {
        Ok(argv)
    } else {
        Err(CodeModeRefusal::Agent)
    }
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
    pub targets: Vec<String>,
    /// Whether "Allow edits in repo (session)" may be offered: an edit whose every path is
    /// inside the working tree ([`edit_paths_inside`]).
    pub session_eligible: bool,
}

/// The reviewer's answer to a [`PermissionPrompt`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PermissionDecision {
    /// This call, once.
    AllowOnce,
    /// This call, once, and every later edit inside the working tree in this session.
    AllowEditsInRepo,
    Reject,
    /// Nobody answered: the turn was stopped, the view or worktree left, or the app quit.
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
            Self::AllowEditsInRepo => "Allowed (edits in repo for this session)",
            Self::Reject => "Rejected",
            Self::Cancelled => "Cancelled",
        }
    }
}

/// The labels of a permission card's buttons, in order.
pub const ALLOW_ONCE_LABEL: &str = "Allow once";
pub const ALLOW_EDITS_LABEL: &str = "Allow edits in repo (session)";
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

/// The reviewer's "Allow edits in repo (session)": in memory only, for one working tree, until
/// Code Mode is left or another worktree is opened.
#[derive(Clone, Default)]
pub struct SessionAllowlist {
    workdir: Arc<Mutex<Option<PathBuf>>>,
}

impl SessionAllowlist {
    /// Edits inside `workdir` are allowed from now on.
    pub fn allow(&self, workdir: &Path) {
        if let Ok(mut allowed) = self.workdir.lock() {
            *allowed = Some(workdir.to_path_buf());
        }
    }

    pub fn clear(&self) {
        if let Ok(mut allowed) = self.workdir.lock() {
            *allowed = None;
        }
    }

    /// Whether edits inside `workdir` are allowed. Another working tree's allowance is none.
    pub fn allows(&self, workdir: &Path) -> bool {
        self.workdir
            .lock()
            .ok()
            .is_some_and(|allowed| allowed.as_deref() == Some(workdir))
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
    if path.as_os_str().is_empty() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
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
        let Some(name) = existing.file_name() else {
            return false;
        };
        missing.push(name);
        let Some(parent) = existing.parent() else {
            return false;
        };
        existing = parent;
    }
    // Follows every symlink, the last part included: a link that leads out is out, and one
    // that leads nowhere does not resolve.
    let Ok(mut resolved) = existing.canonicalize() else {
        return false;
    };
    for name in missing.iter().rev() {
        resolved.push(name);
    }
    let Ok(inside) = resolved.strip_prefix(root) else {
        return false;
    };
    inside.components().next().is_some()
        && !inside
            .components()
            .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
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

/// What the agent is told in Code Mode, in place of the review instructions.
pub const CODE_SYSTEM_PROMPT: &str = "You are a coding agent working in the user's repository \
through GlintDiff's Code Mode. You run in the checked-out working tree. You may read its files. \
Every file edit, shell command and web fetch is shown to the user, who allows or rejects it; a \
rejected call must not be retried in another form. GlintDiff's review tools (the `glintdiff` MCP \
server) describe the branch under review and its review comments. Make the change the user asks \
for, keep it focused, and say briefly what you changed and why.";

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
            view: WorkspaceView::Repo,
            target,
            browsing_rev: None,
            workdir: Some(workdir),
            worktree: WorktreePresence::Present,
            config,
            trusted: true,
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
        };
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
                    view: WorkspaceView::Review,
                    ..ok
                },
                CodeModeRefusal::ReviewView,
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
                    browsing_rev: Some("v1.0"),
                    ..ok
                },
                CodeModeRefusal::BrowsingRevision,
            ),
            (
                CodeModeFacts {
                    browsing_rev: Some("HEAD"),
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
        // Trust is asked last: an untrusted worktree in Review View is refused for the view.
        assert_eq!(
            code_mode_refusal(&CodeModeFacts {
                trusted: false,
                view: WorkspaceView::Review,
                ..ok
            }),
            Some(CodeModeRefusal::ReviewView)
        );
    }

    #[test]
    fn only_opencode_is_offered_code_mode() {
        let target = DiffTarget::BranchAndWorkingTree;
        let workdir = Path::new("/work/repo");
        for command in [
            "opencode acp",
            "/usr/local/bin/opencode acp",
            "'/opt/my tools/opencode' acp",
            "opencode-ai acp",
            "OpenCode.exe acp",
        ] {
            let mut config = opencode();
            config.acp.command = command.to_string();
            assert!(code_mode_agent(&config).is_ok(), "{command}");
            assert_eq!(code_mode_refusal(&facts(&config, &target, workdir)), None);
        }
        for command in [
            "",
            "agy acp",
            "gemini --acp",
            "claude-agent-acp",
            "codex-acp",
            "copilot --acp --stdio",
            "npx opencode-ai acp",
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
        // Claude Code and the API backends have no Code Mode, whatever the ACP command says.
        for backend in [
            AssistantBackend::ClaudeCode,
            AssistantBackend::Anthropic,
            AssistantBackend::OpenAi,
            AssistantBackend::Off,
        ] {
            let config = AssistantConfig {
                backend,
                ..opencode()
            };
            assert_eq!(code_mode_agent(&config), Err(CodeModeRefusal::Agent));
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
        assert!(!allowlist.allows(here));
        allowlist.allow(here);
        assert!(allowlist.allows(here));
        assert!(!allowlist.allows(Path::new("/work/other")));
        let shared = allowlist.clone();
        shared.clear();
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
