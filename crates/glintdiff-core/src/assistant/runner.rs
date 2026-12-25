//! Runs assistant turns on a background thread so the UI stays responsive while an answer
//! streams. Shared by the TUI and GUI.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use crate::ReviewWorkspace;
use crate::code_mode_trust::CodeModeTrust;
use crate::config::AssistantConfig;
use crate::git::DiffTarget;
use crate::pull_request::PullRequestKey;
use crate::refs::BrowseRef;
use crate::review_scope::RangePart;
use crate::store::ReviewStore;

use super::code_mode::{
    AssistantMode, CodeModeFacts, CodeTurn, PermissionBroker, PermissionDecision, SessionAllowlist,
    WorkingTreeSnapshot, WorktreePresence, code_mode_refusal,
};
use super::message::{AssistantError, ChatMessage};
use super::session::{
    AssistantEvent, TurnSummary, load_code_history, load_history, persist_code_message,
    persist_message, run_configured_turn,
};
use super::tools::ToolSettings;

/// Everything a background turn needs; it opens its own workspace and store connection.
#[derive(Clone, Debug)]
pub struct TurnLaunch {
    pub repo_path: PathBuf,
    pub cli_base: Option<String>,
    pub target: DiffTarget,
    pub config: AssistantConfig,
    /// The reviewer's comment labels and issue links, for the review tools the model API
    /// backends run here. Agent clients get theirs from the MCP server, which reads them from
    /// the settings.
    pub settings: ToolSettings,
    /// Executable and arguments that start the GlintDiff MCP stdio server for this repository
    /// (used by agent clients such as Claude Code).
    pub mcp_command: Vec<String>,
    pub user_message: ChatMessage,
}

/// What a Code Mode turn is checked against once more on its own thread, with the trust file
/// read and the worktree's directory looked at there ([`code_mode_refusal`]).
#[derive(Clone, Debug)]
pub struct CodeLaunch {
    /// The branch, tag or commit Repo View browses instead of the working tree, if any.
    pub browse: Option<BrowseRef>,
    /// [`crate::config_paths::ConfigPaths::code_mode_trust_file`]; `None` trusts nothing.
    pub trust_file: Option<PathBuf>,
}

/// Builds the command line that starts the GlintDiff MCP stdio server for a repository, using
/// the `--repo` / `--base` / `--mode` / `--commit` switches shared by the `glintdiff` and
/// `glintdiff-gui` binaries (defined in `cli_args`, whose tests parse this command line back).
/// `mcp_arg` selects server mode: the `mcp` subcommand for `glintdiff`, the `--mcp` flag for
/// `glintdiff-gui`.
pub fn mcp_server_command(
    exe: &Path,
    repo_path: &Path,
    cli_base: Option<&str>,
    target: &DiffTarget,
    mcp_arg: &str,
) -> Vec<String> {
    // The server is started by the agent, in whatever directory the agent runs in, so the
    // repository is named by a path that means the same from anywhere.
    let repo_path = std::path::absolute(repo_path).unwrap_or_else(|_| repo_path.to_path_buf());
    let mut cmd = vec![
        exe.display().to_string(),
        "--repo".to_string(),
        repo_path.display().to_string(),
    ];
    let explicit_base = cli_base.map(str::trim).filter(|b| !b.is_empty());
    // The files at a commit are compared with nothing, whatever the app was started with.
    let explicit_base = explicit_base.filter(|_| !BrowseRef::is_target(target));
    let mode = match target {
        DiffTarget::BranchAndWorkingTree => "branch",
        DiffTarget::CommittedOnly => "committed",
        DiffTarget::UncommittedOnly => "uncommitted",
        DiffTarget::SingleCommit { .. } => "commit",
        DiffTarget::SinceLastReview => "since-last-review",
        // A range is named by its head and, when it has one of its own, its
        // review name. For a pull request this is the ref it was fetched into, and the parser
        // derives its base from that ref: no `--base` is emitted, so a display name is never
        // turned into a hard base. Another range gets the base the app resolved (a ref it
        // landed on, or the base commit).
        DiffTarget::Range {
            base,
            head,
            name,
            part,
        } => {
            if PullRequestKey::from_head_ref(head).is_none() {
                if let Some(base) = explicit_base {
                    cmd.extend(["--base".to_string(), base.to_string()]);
                } else if !base.trim().is_empty() {
                    cmd.extend(["--base".to_string(), base.clone()]);
                }
            }
            cmd.extend(["--head".to_string(), head.clone()]);
            if let Some(name) = name {
                cmd.extend(["--review-name".to_string(), name.clone()]);
            }
            match part {
                RangePart::All => {}
                RangePart::SinceReview => {
                    cmd.extend(["--mode".to_string(), "since-last-review".to_string()]);
                }
                RangePart::Commit { rev } => {
                    cmd.extend(["--mode", "commit", "--commit", rev].map(str::to_string));
                }
            }
            cmd.push(mcp_arg.to_string());
            return cmd;
        }
    };
    if let Some(base) = explicit_base {
        cmd.extend(["--base".to_string(), base.to_string()]);
    }
    cmd.extend(["--mode".to_string(), mode.to_string()]);
    if let DiffTarget::SingleCommit { rev } = target {
        cmd.extend(["--commit".to_string(), rev.clone()]);
    }
    cmd.push(mcp_arg.to_string());
    cmd
}

/// Something the UI should react to, returned by [`AssistantRunner::poll`].
#[derive(Clone, Debug, PartialEq)]
pub enum RunnerUpdate {
    Event(AssistantEvent),
    Finished(Result<TurnSummary, AssistantError>),
}

enum ThreadMessage {
    Event(AssistantEvent),
    Finished {
        history: Vec<ChatMessage>,
        agent_session: Option<String>,
        result: Result<TurnSummary, AssistantError>,
    },
}

struct ActiveTurn {
    rx: Receiver<ThreadMessage>,
    cancel: Arc<AtomicBool>,
}

/// Keeps a synthetic assistant turn busy until dropped, for deterministic frontend tests without
/// spawning a worker thread, agent subprocess, or network request.
#[doc(hidden)]
pub struct HeldAssistantTurn {
    _tx: mpsc::Sender<ThreadMessage>,
    cancel: Arc<AtomicBool>,
    broker: PermissionBroker,
}

/// A permission request of a [`HeldAssistantTurn`] that waits for the reviewer.
#[doc(hidden)]
pub struct HeldPermissionRequest {
    pub id: u64,
    answer: tokio::sync::oneshot::Receiver<PermissionDecision>,
}

impl HeldPermissionRequest {
    /// What it was answered with; `None` while it waits.
    pub fn answer(&mut self) -> Option<PermissionDecision> {
        self.answer.try_recv().ok()
    }
}

impl HeldAssistantTurn {
    /// The agent asks for something and waits.
    pub fn ask_permission(&self) -> HeldPermissionRequest {
        let (id, answer) = self.broker.register().expect("the turn is not stopped yet");
        HeldPermissionRequest { id, answer }
    }

    /// Whether [`AssistantRunner::cancel`] (or dropping the runner) cancelled this held turn.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// Owns the conversation history and at most one running turn, of one mode: the read-only
/// assistant (Ask) or Code Mode. [`AssistantRunners`] holds one of each.
pub struct AssistantRunner {
    history: Vec<ChatMessage>,
    /// Session id of an external agent client, kept so follow-up questions continue it.
    agent_session: Option<String>,
    active: Option<ActiveTurn>,
    mode: AssistantMode,
    /// Code Mode: hands the reviewer's answers to the agent's waiting permission requests.
    broker: PermissionBroker,
    /// Code Mode: the reviewer's "Allow edits until you leave this worktree", in memory only.
    allowlist: SessionAllowlist,
}

impl Default for AssistantRunner {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl AssistantRunner {
    pub fn new(history: Vec<ChatMessage>) -> Self {
        Self::of_mode(AssistantMode::ReviewReadOnly, history)
    }

    /// A Code Mode runner continuing `history`.
    pub fn new_code(history: Vec<ChatMessage>) -> Self {
        Self::of_mode(AssistantMode::Code, history)
    }

    fn of_mode(mode: AssistantMode, history: Vec<ChatMessage>) -> Self {
        Self {
            history,
            agent_session: None,
            active: None,
            mode,
            broker: PermissionBroker::default(),
            allowlist: SessionAllowlist::default(),
        }
    }

    /// Restores the persisted Code Mode conversation for the workspace's review session
    /// (`assistant_code_messages`), when history persistence is enabled.
    pub fn load_code(ws: &ReviewWorkspace, config: &AssistantConfig) -> Self {
        let history = if config.persist_history {
            load_code_history(&ws.store, ws.session.id).unwrap_or_default()
        } else {
            Vec::new()
        };
        Self::new_code(history)
    }

    pub fn mode(&self) -> AssistantMode {
        self.mode
    }

    /// Restores the persisted conversation for the workspace's review session, when history
    /// persistence is enabled.
    pub fn load(ws: &ReviewWorkspace, config: &AssistantConfig) -> Self {
        let history = if config.persist_history {
            load_history(&ws.store, ws.session.id).unwrap_or_default()
        } else {
            Vec::new()
        };
        Self::new(history)
    }

    pub fn history(&self) -> &[ChatMessage] {
        &self.history
    }

    pub fn is_busy(&self) -> bool {
        self.active.is_some()
    }

    /// Marks this runner busy with an in-memory channel for deterministic frontend tests, without
    /// spawning a thread, agent subprocess, or network request.
    #[doc(hidden)]
    pub fn hold_busy_for_tests(&mut self) -> HeldAssistantTurn {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.active = Some(ActiveTurn {
            rx,
            cancel: Arc::clone(&cancel),
        });
        HeldAssistantTurn {
            _tx: tx,
            cancel,
            broker: self.broker.clone(),
        }
    }

    /// Starts answering `launch.user_message` in the background. A Code Mode runner takes
    /// its turns through [`AssistantRunners::start`], which brings what they are checked
    /// against.
    pub fn start(&mut self, launch: TurnLaunch) -> Result<(), AssistantError> {
        if self.mode == AssistantMode::Code {
            return Err(AssistantError::Config(
                "A Code Mode question needs the worktree it is asked in.".to_string(),
            ));
        }
        self.start_turn(launch, None)
    }

    fn start_turn(
        &mut self,
        launch: TurnLaunch,
        code: Option<CodeLaunch>,
    ) -> Result<(), AssistantError> {
        if self.is_busy() {
            return Err(AssistantError::Config(
                "The assistant is still answering the previous question.".to_string(),
            ));
        }
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);
        let mut history = std::mem::take(&mut self.history);
        let mut agent_session = self.agent_session.take();
        let code = code.map(|code| (code, self.broker.clone(), self.allowlist.for_turn()));

        let spawned = thread::Builder::new()
            .name("glintdiff-assistant".to_string())
            .spawn(move || {
                let result = (|| {
                    let ws = ReviewWorkspace::open(
                        &launch.repo_path,
                        launch.cli_base.as_deref(),
                        launch.target.clone(),
                    )
                    .map_err(|e| AssistantError::Config(e.to_string()))?;
                    let persist = launch.config.persist_history;
                    if let Some((code, broker, allowlist)) = code {
                        return run_code_mode_turn(
                            &launch,
                            &code,
                            broker,
                            allowlist,
                            &ws,
                            &mut agent_session,
                            &mut history,
                            &thread_cancel,
                            &mut |event| {
                                if persist && let AssistantEvent::MessageAppended(message) = &event
                                {
                                    let _ = persist_code_message(&ws.store, ws.session.id, message);
                                }
                                let _ = tx.send(ThreadMessage::Event(event));
                            },
                        );
                    }
                    run_configured_turn(
                        &launch.config,
                        &launch.settings,
                        &ws,
                        &launch.mcp_command,
                        &mut agent_session,
                        &mut history,
                        launch.user_message.clone(),
                        &thread_cancel,
                        &mut |event| {
                            if persist && let AssistantEvent::MessageAppended(message) = &event {
                                let _ = persist_message(&ws.store, ws.session.id, message);
                            }
                            let _ = tx.send(ThreadMessage::Event(event));
                        },
                    )
                })();
                let _ = tx.send(ThreadMessage::Finished {
                    history,
                    agent_session,
                    result,
                });
            });
        match spawned {
            Ok(_) => {
                self.active = Some(ActiveTurn { rx, cancel });
                Ok(())
            }
            Err(e) => Err(AssistantError::Transport(format!(
                "start assistant thread: {e}"
            ))),
        }
    }

    /// Drains progress from the running turn without blocking.
    pub fn poll(&mut self) -> Vec<RunnerUpdate> {
        let mut updates = Vec::new();
        let Some(active) = &self.active else {
            return updates;
        };
        loop {
            match active.rx.try_recv() {
                Ok(ThreadMessage::Event(event)) => updates.push(RunnerUpdate::Event(event)),
                Ok(ThreadMessage::Finished {
                    history,
                    agent_session,
                    result,
                }) => {
                    self.history = history;
                    self.agent_session = agent_session;
                    self.active = None;
                    updates.push(RunnerUpdate::Finished(result));
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.active = None;
                    updates.push(RunnerUpdate::Finished(Err(AssistantError::Protocol(
                        "the assistant worker stopped unexpectedly".to_string(),
                    ))));
                    break;
                }
            }
        }
        updates
    }

    /// Asks the running turn to stop; it reports `Cancelled` through [`Self::poll`]. Every
    /// permission request that waits for the reviewer is answered `Cancelled`, and the agent
    /// is stopped with everything it started.
    pub fn cancel(&self) {
        if let Some(active) = &self.active {
            active.cancel.store(true, Ordering::Relaxed);
        }
        self.broker.cancel_all();
    }

    /// Code Mode: answers the permission request `id`. `false` when it no longer waits.
    pub fn respond_permission(&self, id: u64, decision: PermissionDecision) -> bool {
        self.broker.respond(id, decision)
    }

    /// Code Mode: how many permission requests wait for the reviewer.
    pub fn waiting_permissions(&self) -> usize {
        self.broker.waiting()
    }

    /// Code Mode: forgets "Allow edits until you leave this worktree".
    pub fn clear_session_allowance(&self) {
        self.allowlist.clear();
    }

    /// Whether the reviewer allowed edits until they leave the worktree.
    pub fn edits_allowed(&self) -> bool {
        self.allowlist.is_given()
    }

    /// Forgets the conversation, including the persisted copy. Ignored while a turn runs.
    pub fn clear(&mut self, store: &ReviewStore, session_id: i64) -> bool {
        if self.is_busy() {
            return false;
        }
        self.history.clear();
        self.agent_session = None;
        let _ = match self.mode {
            AssistantMode::ReviewReadOnly => store.clear_assistant_messages(session_id),
            AssistantMode::Code => store.clear_assistant_code_messages(session_id),
        };
        true
    }
}

impl Drop for AssistantRunner {
    fn drop(&mut self) {
        self.cancel();
        self.broker.close();
    }
}

/// Runs one Code Mode turn on the turn's thread, against the workspace it opened: the refusal
/// is asked once more with the trust file read and the worktree's directory looked at here, and
/// the working tree is looked at before and after for what the turn changed.
#[allow(clippy::too_many_arguments)]
fn run_code_mode_turn(
    launch: &TurnLaunch,
    code: &CodeLaunch,
    broker: PermissionBroker,
    allowlist: SessionAllowlist,
    ws: &ReviewWorkspace,
    agent_session: &mut Option<String>,
    history: &mut Vec<ChatMessage>,
    cancel: &AtomicBool,
    on_event: &mut dyn FnMut(AssistantEvent),
) -> Result<TurnSummary, AssistantError> {
    let workdir = ws.git.workdir().to_path_buf();
    let facts = CodeModeFacts {
        allow_code_mode: launch.config.allow_code_mode,
        target: &ws.target,
        browse: code.browse.as_ref(),
        workdir: Some(&workdir),
        worktree: WorktreePresence::check(&workdir),
        config: &launch.config,
        trusted: CodeModeTrust::is_trusted_in(code.trust_file.as_deref(), &workdir),
    };
    if let Some(refusal) = code_mode_refusal(&facts) {
        return Err(AssistantError::Config(refusal.sentence().to_string()));
    }
    let workdir = crate::paths::resolved(&workdir)
        .map_err(|e| AssistantError::Config(format!("Code Mode cannot start here: {e}.")))?;
    let before = WorkingTreeSnapshot::capture(&ws.git).ok();
    let turn = CodeTurn {
        workdir,
        broker,
        allowlist,
    };
    let result = super::acp::run_code_turn(
        &launch.config.acp,
        &turn,
        &launch.mcp_command,
        agent_session,
        history,
        launch.user_message.clone(),
        cancel,
        on_event,
    );
    // Also after a turn that failed or was stopped: what it changed is on disk all the same.
    let changed = before.and_then(|before| {
        let after = WorkingTreeSnapshot::capture(&ws.git).ok()?;
        Some(before.changed_paths(&after, &ws.git).len())
    });
    if let Some(count) = changed.filter(|count| *count > 0) {
        on_event(AssistantEvent::FilesModified(count));
    }
    result.map(|summary| TurnSummary {
        files_modified: changed,
        ..summary
    })
}

/// The assistant's two runners: the read-only assistant (Ask) and Code Mode, each with its own
/// conversation. A turn starts in one only while the other is not answering.
pub struct AssistantRunners {
    pub ask: AssistantRunner,
    pub code: AssistantRunner,
}

impl Default for AssistantRunners {
    fn default() -> Self {
        Self::new(
            AssistantRunner::new(Vec::new()),
            AssistantRunner::new_code(Vec::new()),
        )
    }
}

impl AssistantRunners {
    pub fn new(ask: AssistantRunner, code: AssistantRunner) -> Self {
        Self { ask, code }
    }

    /// Both conversations of the workspace's review session.
    pub fn load(ws: &ReviewWorkspace, config: &AssistantConfig) -> Self {
        Self::new(
            AssistantRunner::load(ws, config),
            AssistantRunner::load_code(ws, config),
        )
    }

    pub fn runner(&self, mode: AssistantMode) -> &AssistantRunner {
        match mode {
            AssistantMode::ReviewReadOnly => &self.ask,
            AssistantMode::Code => &self.code,
        }
    }

    pub fn runner_mut(&mut self, mode: AssistantMode) -> &mut AssistantRunner {
        match mode {
            AssistantMode::ReviewReadOnly => &mut self.ask,
            AssistantMode::Code => &mut self.code,
        }
    }

    pub fn is_busy(&self, mode: AssistantMode) -> bool {
        self.runner(mode).is_busy()
    }

    /// The mode whose turn is running, if any.
    pub fn busy_mode(&self) -> Option<AssistantMode> {
        [AssistantMode::ReviewReadOnly, AssistantMode::Code]
            .into_iter()
            .find(|mode| self.is_busy(*mode))
    }

    /// Starts a turn in `mode`. Code Mode needs `code`, and is refused here already when what
    /// the frontend knows refuses it ([`launch_refusal`]); the turn's thread asks again with
    /// the trust file and the worktree's directory.
    pub fn start(
        &mut self,
        mode: AssistantMode,
        launch: TurnLaunch,
        code: Option<CodeLaunch>,
    ) -> Result<(), AssistantError> {
        if let Some(other) = self.busy_mode().filter(|busy| *busy != mode) {
            return Err(AssistantError::Config(format!(
                "The assistant is still answering in {} mode. Wait for it, or stop it, first.",
                other.label()
            )));
        }
        match mode {
            AssistantMode::ReviewReadOnly => self.ask.start_turn(launch, None),
            AssistantMode::Code => {
                let Some(code) = code else {
                    return Err(AssistantError::Config(
                        "A Code Mode question needs the worktree it is asked in.".to_string(),
                    ));
                };
                if let Some(refusal) = launch_refusal(&launch, &code) {
                    return Err(AssistantError::Config(refusal.sentence().to_string()));
                }
                self.code.start_turn(launch, Some(code))
            }
        }
    }

    /// Answers the Code Mode permission request `id`.
    pub fn respond_permission(&self, id: u64, decision: PermissionDecision) -> bool {
        self.code.respond_permission(id, decision)
    }

    /// Drains both runners: the updates of each, with the mode they belong to.
    pub fn poll(&mut self) -> Vec<(AssistantMode, RunnerUpdate)> {
        let mut updates: Vec<_> = self
            .ask
            .poll()
            .into_iter()
            .map(|update| (AssistantMode::ReviewReadOnly, update))
            .collect();
        updates.extend(
            self.code
                .poll()
                .into_iter()
                .map(|update| (AssistantMode::Code, update)),
        );
        updates
    }

    /// Stops a running turn of either mode.
    pub fn cancel(&self) {
        self.ask.cancel();
        self.code.cancel();
    }

    /// Code Mode is left (another worktree or review, a browsed ref, Home, the toggle, Settings
    /// that turn it off, quitting): every waiting request is answered `Cancelled`, a running Code
    /// Mode turn is stopped with the agent and what it started, and the session's allowance for
    /// edits is forgotten.
    pub fn leave_code_mode(&self) {
        self.code.cancel();
        self.code.clear_session_allowance();
    }
}

/// What refuses a Code Mode launch going by what the frontend knows, before a thread starts:
/// everything [`code_mode_refusal`] asks but the trust file and the worktree's directory, which
/// the turn's thread reads.
pub fn launch_refusal(
    launch: &TurnLaunch,
    code: &CodeLaunch,
) -> Option<super::code_mode::CodeModeRefusal> {
    code_mode_refusal(&CodeModeFacts {
        allow_code_mode: launch.config.allow_code_mode,
        target: &launch.target,
        browse: code.browse.as_ref(),
        workdir: Some(&launch.repo_path),
        worktree: WorktreePresence::Present,
        config: &launch.config,
        trusted: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An absolute path, which on Windows has a drive.
    const REPO: &str = if cfg!(windows) {
        r"C:\work\repo"
    } else {
        "/work/repo"
    };

    #[test]
    fn stop_and_quitting_cancel_the_code_turn_and_its_waiting_request() {
        for quit in [false, true] {
            let mut runners = AssistantRunners {
                ask: AssistantRunner::new(Vec::new()),
                code: AssistantRunner::new_code(Vec::new()),
            };
            let held = runners.code.hold_busy_for_tests();
            let broker = runners.code.broker.clone();
            let (_, mut answer) = broker.register().unwrap();
            assert!(!held.is_cancelled());

            if quit {
                drop(runners);
                assert!(broker.register().is_none(), "nobody is left to answer");
            } else {
                runners.cancel();
            }
            assert!(held.is_cancelled(), "quit: {quit}");
            assert_eq!(answer.try_recv(), Ok(PermissionDecision::Cancelled));
            assert_eq!(broker.waiting(), 0);
        }
    }

    #[test]
    fn mcp_server_command_opens_the_files_at_a_commit_and_no_comparison() {
        let target = BrowseRef::new("abc123", "v1.0.0").review_target();
        let DiffTarget::Range { name, .. } = &target else {
            panic!("{target:?}");
        };
        let cmd = mcp_server_command(
            Path::new("/opt/glintdiff"),
            Path::new(REPO),
            Some("origin/main"),
            &target,
            "mcp",
        );
        let name = name.as_deref().unwrap();
        let of_review = [
            "--base",
            "abc123",
            "--head",
            "abc123",
            "--review-name",
            name,
        ];
        assert_eq!(cmd[3..9], of_review);
    }

    #[test]
    fn mcp_server_command_uses_the_shared_binary_flags() {
        let cmd = mcp_server_command(
            Path::new("/opt/glintdiff"),
            Path::new(REPO),
            Some("origin/main"),
            &DiffTarget::SingleCommit {
                rev: "abc123".into(),
            },
            "mcp",
        );
        assert_eq!(
            cmd,
            vec![
                "/opt/glintdiff",
                "--repo",
                REPO,
                "--base",
                "origin/main",
                "--mode",
                "commit",
                "--commit",
                "abc123",
                "mcp"
            ]
        );
        let gui = mcp_server_command(
            Path::new("glintdiff-gui"),
            Path::new("."),
            None,
            &DiffTarget::SinceLastReview,
            "--mcp",
        );
        // A relative repository path is spelled out: the agent may start the server from
        // another directory than this process is in.
        let here = std::env::current_dir().unwrap().display().to_string();
        assert_eq!(
            gui,
            vec![
                "glintdiff-gui",
                "--repo",
                here.as_str(),
                "--mode",
                "since-last-review",
                "--mcp"
            ]
        );

        // A comparison reopens its own session, with its base and name, and no network.
        let range = DiffTarget::Range {
            base: "main".into(),
            head: "feat/linked".into(),
            name: Some("feat/linked (worktree linked)".into()),
            part: crate::review_scope::RangePart::All,
        };
        assert_eq!(
            mcp_server_command(
                Path::new("/opt/glintdiff"),
                Path::new(REPO),
                None,
                &range,
                "mcp",
            ),
            vec![
                "/opt/glintdiff",
                "--repo",
                REPO,
                "--base",
                "main",
                "--head",
                "feat/linked",
                "--review-name",
                "feat/linked (worktree linked)",
                "mcp"
            ]
        );

        // A pull request's fetched head derives its own base: a display name is never sent.
        let pr = DiffTarget::Range {
            base: "main".into(),
            head: "refs/glintdiff/pr/origin/7/head".into(),
            name: None,
            part: crate::review_scope::RangePart::All,
        };
        assert_eq!(
            mcp_server_command(
                Path::new("/opt/glintdiff"),
                Path::new(REPO),
                Some("a-display-base"),
                &pr,
                "mcp",
            ),
            vec![
                "/opt/glintdiff",
                "--repo",
                REPO,
                "--head",
                "refs/glintdiff/pr/origin/7/head",
                "mcp"
            ]
        );
    }

    #[test]
    fn runner_reports_configuration_errors_and_keeps_history() {
        let prior = vec![ChatMessage::user_text("earlier")];
        let mut runner = AssistantRunner::new(prior.clone());
        assert!(!runner.is_busy());
        assert!(runner.poll().is_empty());

        // An unusable repository path fails inside the worker and is reported through poll().
        runner
            .start(TurnLaunch {
                repo_path: PathBuf::from("/definitely/not/a/repo"),
                cli_base: None,
                target: DiffTarget::BranchAndWorkingTree,
                config: AssistantConfig::default(),
                settings: ToolSettings::default(),
                mcp_command: Vec::new(),
                user_message: ChatMessage::user_text("hi"),
            })
            .unwrap();
        assert!(runner.is_busy());
        let finished = loop {
            let updates = runner.poll();
            if let Some(RunnerUpdate::Finished(result)) = updates.into_iter().last() {
                break result;
            }
            thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(matches!(finished, Err(AssistantError::Config(_))));
        assert!(!runner.is_busy());
        assert_eq!(runner.history(), prior.as_slice());
    }

    fn code_launch(trust_file: Option<PathBuf>) -> CodeLaunch {
        CodeLaunch {
            browse: None,
            trust_file,
        }
    }

    fn opencode_config(command: &str) -> AssistantConfig {
        let mut config = AssistantConfig {
            backend: crate::config::AssistantBackend::Acp,
            allow_code_mode: true,
            persist_history: true,
            ..AssistantConfig::default()
        };
        config.acp.command = command.to_string();
        config
    }

    fn launch(repo_path: &Path, target: DiffTarget, config: AssistantConfig) -> TurnLaunch {
        TurnLaunch {
            repo_path: repo_path.to_path_buf(),
            cli_base: None,
            target,
            config,
            settings: ToolSettings::default(),
            mcp_command: vec!["/opt/glintdiff".to_string(), "mcp".to_string()],
            user_message: ChatMessage::user_text("Rename a to b."),
        }
    }

    fn finished(
        runners: &mut AssistantRunners,
        mode: AssistantMode,
    ) -> Result<TurnSummary, AssistantError> {
        loop {
            for (from, update) in runners.poll() {
                if let (true, RunnerUpdate::Finished(result)) = (from == mode, update) {
                    return result;
                }
            }
            thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn code_mode_is_refused_at_launch_before_any_thread_starts() {
        let mut runners = AssistantRunners::default();
        let config = opencode_config("opencode acp");
        let refused = |runners: &mut AssistantRunners,
                       target: DiffTarget,
                       config: AssistantConfig,
                       code: Option<CodeLaunch>| {
            let error = runners
                .start(
                    AssistantMode::Code,
                    launch(Path::new("/work/tree"), target, config),
                    code,
                )
                .unwrap_err();
            assert!(!runners.is_busy(AssistantMode::Code));
            error.to_string()
        };
        let repo = Some(code_launch(None));
        assert!(
            refused(
                &mut runners,
                DiffTarget::BranchAndWorkingTree,
                config.clone(),
                None
            )
            .contains("needs the worktree")
        );
        let range = DiffTarget::Range {
            base: "main".into(),
            head: "feat/x".into(),
            name: None,
            part: crate::review_scope::RangePart::All,
        };
        assert!(
            refused(&mut runners, range, config.clone(), repo.clone())
                .contains(&*super::super::code_mode::CodeModeRefusal::Snapshot.sentence())
        );
        let mut off = config.clone();
        off.allow_code_mode = false;
        assert!(
            refused(
                &mut runners,
                DiffTarget::BranchAndWorkingTree,
                off,
                repo.clone()
            )
            .contains(&*super::super::code_mode::CodeModeRefusal::NotAllowed.sentence())
        );
        let mut browsing = code_launch(None);
        browsing.browse = Some(BrowseRef::new("1f2e3d4c", "v1.0"));
        assert!(
            refused(
                &mut runners,
                DiffTarget::BranchAndWorkingTree,
                config.clone(),
                Some(browsing)
            )
            .contains(&*super::super::code_mode::CodeModeRefusal::BrowsingRevision.sentence())
        );
        let claude = opencode_config("claude --acp");
        assert!(
            refused(
                &mut runners,
                DiffTarget::BranchAndWorkingTree,
                claude,
                repo.clone()
            )
            .contains(&*super::super::code_mode::CodeModeRefusal::Agent.sentence())
        );
        // The read-only runner never takes a Code Mode turn, whatever it is asked.
        let mut code_runner = AssistantRunner::new_code(Vec::new());
        assert!(
            code_runner
                .start(launch(
                    Path::new("/work/tree"),
                    DiffTarget::BranchAndWorkingTree,
                    config
                ))
                .is_err()
        );
    }

    #[test]
    fn a_turn_starts_in_one_mode_only_while_the_other_is_not_answering() {
        let mut runners = AssistantRunners::default();
        // An unusable repository fails inside the Ask turn's thread; until that is polled
        // the Ask runner is busy.
        runners
            .start(
                AssistantMode::ReviewReadOnly,
                launch(
                    Path::new("/definitely/not/a/repo"),
                    DiffTarget::BranchAndWorkingTree,
                    AssistantConfig::default(),
                ),
                None,
            )
            .unwrap();
        let error = runners
            .start(
                AssistantMode::Code,
                launch(
                    Path::new("/definitely/not/a/repo"),
                    DiffTarget::BranchAndWorkingTree,
                    opencode_config("opencode acp"),
                ),
                Some(code_launch(None)),
            )
            .unwrap_err();
        assert!(
            error.to_string().contains("still answering in Ask mode"),
            "{error}"
        );
        assert!(!runners.is_busy(AssistantMode::Code));
        assert!(finished(&mut runners, AssistantMode::ReviewReadOnly).is_err());
        assert_eq!(runners.busy_mode(), None);
    }

    #[cfg(unix)]
    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A repository with one commit, a state directory for the trust file, and a stand-in
    /// opencode outside both that writes `made.txt` once an edit is allowed.
    #[cfg(unix)]
    fn code_mode_repo() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        std::fs::write(repo.join("lib.rs"), "fn a() {}\n").unwrap();
        git(&repo, &["add", "lib.rs"]);
        git(&repo, &["commit", "-m", "init"]);
        std::fs::create_dir(root.join("bin")).unwrap();
        let agent = crate::test_support::write_executable(
            &root.join("bin"),
            "opencode",
            r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while read -r line; do
  id=$(printf '%s\n' "$line" | sed -nE 's/.*"id":("[^"]*"|[0-9]+).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*) reply "$id" '{"protocolVersion":1,"agentCapabilities":{},"agentInfo":{"name":"OpenCode","version":"2.4.3"}}' ;;
    *'"method":"session/new"'*)
      agent=$(printf '%s' "$OPENCODE_CONFIG_CONTENT" | sed -nE 's/.*"default_agent":"([^"]*)".*/\1/p')
      reply "$id" "{\"sessionId\":\"sess-1\",\"modes\":{\"currentModeId\":\"$agent\",\"availableModes\":[{\"id\":\"$agent\",\"name\":\"$agent\"}]}}" ;;
    *'"method":"session/prompt"'*)
      printf '{"jsonrpc":"2.0","id":"perm-1","method":"session/request_permission","params":{"sessionId":"sess-1","toolCall":{"toolCallId":"call-1","title":"Write made.txt","kind":"edit","rawInput":{"filePath":"made.txt","content":"x"}},"options":[{"optionId":"once","name":"Once","kind":"allow_once"},{"optionId":"no","name":"No","kind":"reject_once"}]}}\n'
      read -r answer
      case "$answer" in *'"once"'*) printf 'x\n' > made.txt ;; esac
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Done."}}}}\n'
      reply "$id" '{"stopReason":"end_turn"}' ;;
  esac
done
"#,
        );
        let trust_file = root.join("state/code_mode_trust.json");
        (scratch, repo, agent, trust_file)
    }

    #[cfg(unix)]
    #[test]
    fn an_untrusted_worktree_is_refused_on_the_turns_thread() {
        let (_scratch, repo, agent, trust_file) = code_mode_repo();
        let mut runners = AssistantRunners::default();
        let config = opencode_config(&format!("'{}' acp", agent.display()));
        for trust in [None, Some(trust_file.clone())] {
            runners
                .start(
                    AssistantMode::Code,
                    launch(&repo, DiffTarget::BranchAndWorkingTree, config.clone()),
                    Some(code_launch(trust)),
                )
                .unwrap();
            let error = finished(&mut runners, AssistantMode::Code).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(&*super::super::code_mode::CodeModeRefusal::Untrusted.sentence()),
                "{error}"
            );
        }
        assert!(!repo.join("made.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_trusted_code_mode_turn_reports_what_it_changed_and_keeps_its_own_conversation() {
        let (_scratch, repo, agent, trust_file) = code_mode_repo();
        CodeModeTrust::trust(&trust_file, &repo, chrono::Utc::now()).unwrap();
        let config = opencode_config(&format!("'{}' acp", agent.display()));
        let ws = ReviewWorkspace::open(&repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
        let mut runners = AssistantRunners::load(&ws, &config);
        runners
            .start(
                AssistantMode::Code,
                launch(&repo, DiffTarget::BranchAndWorkingTree, config.clone()),
                Some(code_launch(Some(trust_file))),
            )
            .unwrap();
        let mut events = Vec::new();
        let result = loop {
            let mut done = None;
            for (mode, update) in runners.poll() {
                assert_eq!(mode, AssistantMode::Code);
                match update {
                    RunnerUpdate::Event(AssistantEvent::PermissionRequested(prompt)) => {
                        assert!(
                            runners.respond_permission(prompt.id, PermissionDecision::AllowOnce)
                        );
                        events.push(AssistantEvent::PermissionRequested(prompt));
                    }
                    RunnerUpdate::Event(event) => events.push(event),
                    RunnerUpdate::Finished(result) => done = Some(result),
                }
            }
            if let Some(result) = done {
                break result;
            }
            thread::sleep(std::time::Duration::from_millis(5));
        };
        let summary = result.unwrap();
        assert!(repo.join("made.txt").is_file());
        assert_eq!(summary.files_modified, Some(1));
        assert!(events.contains(&AssistantEvent::FilesModified(1)));

        // The conversation is the Code Mode one; the read-only assistant's stays empty.
        assert!(
            ws.store
                .list_assistant_messages(ws.session.id, 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            ws.store
                .list_assistant_code_messages(ws.session.id, 10)
                .unwrap()
                .len(),
            2
        );
        let reloaded = AssistantRunners::load(&ws, &config);
        assert!(reloaded.ask.history().is_empty());
        assert_eq!(reloaded.code.history().len(), 2);
        assert_eq!(reloaded.code.mode(), AssistantMode::Code);
    }
}
