//! Runs assistant turns on a background thread so the UI stays responsive while an answer
//! streams. Shared by the TUI and GUI.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use crate::ReviewWorkspace;
use crate::config::AssistantConfig;
use crate::git::DiffTarget;
use crate::pull_request::PullRequestKey;
use crate::store::ReviewStore;

use super::message::{AssistantError, ChatMessage};
use super::session::{
    AssistantEvent, TurnSummary, load_history, persist_message, run_configured_turn,
};
use crate::comment_labels::LabelSet;

/// Everything a background turn needs; it opens its own workspace and store connection.
#[derive(Clone, Debug)]
pub struct TurnLaunch {
    pub repo_path: PathBuf,
    pub cli_base: Option<String>,
    pub target: DiffTarget,
    pub config: AssistantConfig,
    /// The reviewer's comment labels, for the review tools the model API backends run here.
    /// Agent clients get theirs from the MCP server, which reads them from the settings.
    pub labels: LabelSet,
    /// Executable and arguments that start the GlintDiff MCP stdio server for this repository
    /// (used by agent clients such as Claude Code).
    pub mcp_command: Vec<String>,
    pub user_message: ChatMessage,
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
    let mode = match target {
        DiffTarget::BranchAndWorkingTree => "branch",
        DiffTarget::CommittedOnly => "committed",
        DiffTarget::UncommittedOnly => "uncommitted",
        DiffTarget::SingleCommit { .. } => "commit",
        DiffTarget::SinceLastReview => "since-last-review",
        // A range has no mode: it is named by its head and, when it has one of its own, its
        // review name. For a pull request this is the ref it was fetched into, and the parser
        // derives its base from that ref: no `--base` is emitted, so a display name is never
        // turned into a hard base. Another range gets the base the app resolved (a ref it
        // landed on, or the base commit).
        DiffTarget::Range { base, head, name } => {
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

/// Owns the conversation history and at most one running turn.
#[derive(Default)]
pub struct AssistantRunner {
    history: Vec<ChatMessage>,
    /// Session id of an external agent client, kept so follow-up questions continue it.
    agent_session: Option<String>,
    active: Option<ActiveTurn>,
}

impl AssistantRunner {
    pub fn new(history: Vec<ChatMessage>) -> Self {
        Self {
            history,
            agent_session: None,
            active: None,
        }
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

    /// Starts answering `launch.user_message` in the background.
    pub fn start(&mut self, launch: TurnLaunch) -> Result<(), AssistantError> {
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
                    run_configured_turn(
                        &launch.config,
                        &launch.labels,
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

    /// Asks the running turn to stop; it reports `Cancelled` through [`Self::poll`].
    pub fn cancel(&self) {
        if let Some(active) = &self.active {
            active.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Forgets the conversation, including the persisted copy. Ignored while a turn runs.
    pub fn clear(&mut self, store: &ReviewStore, session_id: i64) -> bool {
        if self.is_busy() {
            return false;
        }
        self.history.clear();
        self.agent_session = None;
        let _ = store.clear_assistant_messages(session_id);
        true
    }
}

impl Drop for AssistantRunner {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_server_command_uses_the_shared_binary_flags() {
        let cmd = mcp_server_command(
            Path::new("/opt/glintdiff"),
            Path::new("/work/repo"),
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
                "/work/repo",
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
        };
        assert_eq!(
            mcp_server_command(
                Path::new("/opt/glintdiff"),
                Path::new("/work/repo"),
                None,
                &range,
                "mcp",
            ),
            vec![
                "/opt/glintdiff",
                "--repo",
                "/work/repo",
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
        };
        assert_eq!(
            mcp_server_command(
                Path::new("/opt/glintdiff"),
                Path::new("/work/repo"),
                Some("a-display-base"),
                &pr,
                "mcp",
            ),
            vec![
                "/opt/glintdiff",
                "--repo",
                "/work/repo",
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
                labels: LabelSet::system(),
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
}
