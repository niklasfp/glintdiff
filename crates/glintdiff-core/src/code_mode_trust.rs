//! The worktrees the reviewer trusted for the assistant's Code Mode.
//!
//! Code Mode starts an agent in a worktree's working tree, where it can read every file and
//! asks before it changes anything. Each worktree is trusted on its own, by the canonical path
//! of its working tree: another worktree can have another branch checked out, with other
//! files for the agent to read. The list is state, not configuration, and it is the user's:
//! it lives in the file [`crate::config_paths::ConfigPaths::code_mode_trust_file`] names, in
//! the per-user state directory next to `recent.json`, never in `config.toml`, never in a
//! repository and never in `.git/glintdiff.db`, so nothing a branch carries can trust itself.
//!
//! - A path from the file is data: never expanded or run, and an entry that is not an absolute
//!   path is not an entry.
//! - Reading is tolerant: a file that is missing, too large, damaged or of another version
//!   trusts nothing.
//! - A change reads the file again, changes that entry, and writes a temporary file next to it
//!   that is renamed over it, readable by its owner only. A lock file next to it is held from
//!   the reading to the writing, so two running GlintDiffs keep each other's changes.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::assistant::code_mode::CodeAgent;
use crate::error::{CoreError, Result};
use crate::recent::write_owner_only;

/// A file larger than this was not written by GlintDiff and is not read.
const MAX_FILE_BYTES: u64 = 256 * 1024;

/// The most worktrees the file keeps; trusting one more drops the one trusted longest ago.
pub const MAX_TRUSTED_WORKTREES: usize = 200;

/// The version of the file format. A file of another version trusts nothing.
const FILE_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct StoredTrust {
    version: u32,
    worktrees: Vec<StoredWorktree>,
}

#[derive(Serialize, Deserialize)]
struct StoredWorktree {
    path: String,
    trusted_at: DateTime<Utc>,
}

/// One trusted worktree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedWorktree {
    /// The working tree, canonical.
    pub path: PathBuf,
    pub trusted_at: DateTime<Utc>,
}

/// The worktrees trusted for Code Mode, the most recently trusted first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodeModeTrust {
    worktrees: Vec<TrustedWorktree>,
}

/// The key a worktree is trusted under: its working tree's canonical path. `None` when the
/// directory cannot be resolved (it is gone), which is never trusted.
pub fn trust_key(workdir: &Path) -> Option<PathBuf> {
    crate::paths::resolved(workdir).ok()
}

/// The path the worktree whose working tree is `workdir` is listed as, also when its folder is
/// gone: what is still there of the path is resolved, also a link that leads to nothing any
/// more, and the rest is taken as it is written.
pub(crate) fn listed_key(workdir: &Path) -> PathBuf {
    crate::paths::plain(resolve_what_is_left(workdir, MAX_DEAD_LINKS))
}

/// The most links to a folder that is gone that are followed for one path, as many as Linux
/// follows for one: links can lead in a circle.
const MAX_DEAD_LINKS: usize = 40;

fn resolve_what_is_left(path: &Path, links: usize) -> PathBuf {
    if let Ok(resolved) = path.canonicalize() {
        return resolved;
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return path.to_path_buf();
    };
    if parent.as_os_str().is_empty() {
        return path.to_path_buf();
    }
    let parent = resolve_what_is_left(parent, links);
    let resolved = parent.join(name);
    match std::fs::read_link(&resolved) {
        // A link's target is written from the folder the link is in.
        Ok(target) if links > 0 => resolve_what_is_left(&parent.join(target), links - 1),
        _ => resolved,
    }
}

/// How long a change waits for another one that is being written, before it gives up. A change
/// takes milliseconds; it waits on a thread of its own, never on a UI thread.
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// The file next to the list that is locked while the list is changed. The list itself is
/// replaced by each write, so a lock on it would not hold.
fn lock_file(file: &Path) -> PathBuf {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    file.with_file_name(format!(".{name}.lock"))
}

/// Held from reading the list to writing it, so a trust and a "Stop trusting" never write over
/// each other, on two threads of this process or in two running GlintDiffs. The system lets go
/// of it with the process that holds it.
#[derive(Debug)]
struct Writing {
    _file: File,
}

fn lock_writes(file: &Path) -> Result<Writing> {
    lock_writes_within(file, LOCK_WAIT)
}

fn lock_writes_within(file: &Path, wait: Duration) -> Result<Writing> {
    let lock = lock_file(file);
    if let Some(parent) = lock.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let opened = options.open(&lock)?;
    let until = Instant::now() + wait;
    loop {
        match opened.try_lock() {
            Ok(()) => return Ok(Writing { _file: opened }),
            Err(TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(TryLockError::WouldBlock) => {
                return Err(CoreError::InvalidOperation(
                    "Another GlintDiff is changing the list of trusted worktrees. Try again."
                        .to_string(),
                ));
            }
            // A file system without locks: the change is made as it would be without one.
            Err(TryLockError::Error(_)) => return Ok(Writing { _file: opened }),
        }
    }
}

impl CodeModeTrust {
    /// Reads the list from `file`. Whatever cannot be used is left out.
    pub fn load(file: &Path) -> Self {
        let Ok(meta) = std::fs::metadata(file) else {
            return Self::default();
        };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return Self::default();
        }
        let Ok(text) = std::fs::read_to_string(file) else {
            return Self::default();
        };
        let Ok(stored) = serde_json::from_str::<StoredTrust>(&text) else {
            return Self::default();
        };
        if stored.version != FILE_VERSION {
            return Self::default();
        }
        let mut worktrees: Vec<TrustedWorktree> = Vec::new();
        for entry in stored.worktrees {
            let path = crate::paths::plain(PathBuf::from(entry.path));
            if !path.is_absolute() || worktrees.iter().any(|w| w.path == path) {
                continue;
            }
            worktrees.push(TrustedWorktree {
                path,
                trusted_at: entry.trusted_at,
            });
            if worktrees.len() == MAX_TRUSTED_WORKTREES {
                break;
            }
        }
        Self { worktrees }
    }

    pub fn worktrees(&self) -> &[TrustedWorktree] {
        &self.worktrees
    }

    /// Whether the worktree whose working tree is `workdir` is trusted.
    pub fn is_trusted(&self, workdir: &Path) -> bool {
        trust_key(workdir).is_some_and(|key| self.worktrees.iter().any(|w| w.path == key))
    }

    /// Whether `workdir` is trusted in the list kept in `file`; no file trusts nothing.
    pub fn is_trusted_in(file: Option<&Path>, workdir: &Path) -> bool {
        file.is_some_and(|file| Self::load(file).is_trusted(workdir))
    }

    /// Trusts the worktree whose working tree is `workdir`, as of `now`, in the list kept in
    /// `file`, and returns the list as written.
    pub fn trust(file: &Path, workdir: &Path, now: DateTime<Utc>) -> Result<Self> {
        let Some(key) = trust_key(workdir) else {
            return Err(CoreError::InvalidOperation(format!(
                "{} is not a directory that can be trusted",
                workdir.display()
            )));
        };
        if key.to_str().is_none() {
            return Err(CoreError::InvalidOperation(format!(
                "{} cannot be written to the trust file",
                key.display()
            )));
        }
        let _writing = lock_writes(file)?;
        let mut list = Self::load(file);
        list.worktrees.retain(|w| w.path != key);
        list.worktrees.insert(
            0,
            TrustedWorktree {
                path: key,
                trusted_at: now,
            },
        );
        list.worktrees.truncate(MAX_TRUSTED_WORKTREES);
        list.write(file)?;
        Ok(list)
    }

    /// Takes the worktree whose working tree is `workdir` out of the list kept in `file`.
    pub fn revoke(file: &Path, workdir: &Path) -> Result<Self> {
        Self::revoke_listed(file, &listed_key(workdir))
    }

    /// Takes the entry listed as `path` out of the list kept in `file`, by the path the file
    /// has: the folder may be gone, or lead somewhere else by now.
    pub fn revoke_listed(file: &Path, path: &Path) -> Result<Self> {
        let _writing = lock_writes(file)?;
        let mut list = Self::load(file);
        let before = list.worktrees.len();
        list.worktrees.retain(|w| w.path != path);
        if list.worktrees.len() != before {
            list.write(file)?;
        }
        Ok(list)
    }

    fn write(&self, file: &Path) -> Result<()> {
        let stored = StoredTrust {
            version: FILE_VERSION,
            worktrees: self
                .worktrees
                .iter()
                .filter_map(|w| {
                    Some(StoredWorktree {
                        path: w.path.to_str()?.to_string(),
                        trusted_at: w.trusted_at,
                    })
                })
                .collect(),
        };
        let mut text = serde_json::to_string_pretty(&stored)?;
        text.push('\n');
        write_owner_only(file, &text)
    }
}

/// The question before a worktree's first Code Mode turn: exactly what starting the agent there
/// does, and nothing the code does not hold to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustQuestion {
    /// `Let opencode change code in client?`
    pub title: String,
    /// The folder the trust is for, whole.
    pub folder: String,
    pub points: [TrustPoint; 4],
}

/// One of the four things the reviewer is told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustPoint {
    pub topic: TrustTopic,
    /// What to know when only this is read.
    pub heading: String,
    /// The rest of it. What holds for every agent comes first.
    pub text: String,
}

/// What a point is about, for the icon a frontend puts before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustTopic {
    /// Whose the trust is.
    Folder,
    /// What is read without asking.
    Reads,
    /// What is asked about.
    Asks,
    /// What of the reviewer's own setup, and of the repository's, starts with the agent.
    Setup,
}

/// Where the trust is taken back, said under the points.
pub const TRUST_TAKE_BACK: &str = "You can take this back in Settings → Assistant.";

impl TrustQuestion {
    /// All of it as text, a paragraph each.
    pub fn lines(&self) -> Vec<String> {
        let points = self
            .points
            .iter()
            .map(|point| format!("{} {}", point.heading, point.text));
        [self.title.clone(), self.folder.clone()]
            .into_iter()
            .chain(points)
            .chain([TRUST_TAKE_BACK.to_string()])
            .collect()
    }
}

/// The trust question for `agent` in the worktree at `workdir`. The two points that hold
/// whichever agent it names come first (the trust is the folder's and covers every agent, and
/// which of them read without asking), so a short dialog shows them before it scrolls.
pub fn trust_question(workdir: &Path, agent: CodeAgent) -> TrustQuestion {
    let name = agent.name();
    let place = workdir.file_name().map_or_else(
        || workdir.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    TrustQuestion {
        title: format!("Let {name} change code in {place}?"),
        folder: workdir.display().to_string(),
        points: [
            folder_point(agent),
            reads_point(agent),
            asks_point(agent),
            setup_point(agent),
        ],
    }
}

/// The trust is kept by the folder's path and covers every agent.
fn folder_point(agent: CodeAgent) -> TrustPoint {
    TrustPoint {
        topic: TrustTopic::Folder,
        heading: format!("Trust belongs to the folder, not to {}.", agent.name()),
        text: format!(
            "{} can all start here without being asked again. You are asked once per worktree, \
             and again if its folder moves.",
            names(CodeAgent::ALL.iter().copied())
        ),
    }
}

/// What `agent` asks about and what it reads without asking, in short: what both apps say where a
/// question can be asked in Code Mode. The question before the trust says all of it.
pub fn asks_and_reads(agent: CodeAgent) -> &'static str {
    match agent {
        CodeAgent::Opencode => {
            "It asks you before every edit, command and web fetch, and before it opens a .env file \
             or a file Git ignores. It reads other files without asking."
        }
        CodeAgent::Codex => {
            "It asks you before every edit. It runs no command, and reads files only through \
             GlintDiff's review tools."
        }
        CodeAgent::Copilot | CodeAgent::ClaudeAgent => {
            "It asks you before every edit and runs no command. It reads files without asking: a \
             .env file or a file Git ignores too, and GlintDiff stops it only after it has read one."
        }
    }
}

/// Which agents read files without asking, and what that means for a file with secrets.
fn reads_point(agent: CodeAgent) -> TrustPoint {
    let readers: Vec<CodeAgent> = CodeAgent::ALL
        .into_iter()
        .filter(|agent| agent.reads_without_asking())
        .collect();
    let verb = if readers.len() == 1 { "opens" } else { "open" };
    let shared = format!(
        "{} {verb} any file: a read of a .env file or a file Git ignores is caught only after it \
         has happened, when GlintDiff stops the answer and the agent. opencode asks before \
         opening such a file, and Codex reads only through GlintDiff's review tools.",
        names(readers.into_iter())
    );
    let own = match agent {
        CodeAgent::Opencode => {
            " A search of opencode's, or a command you allow, can still show what is in them."
        }
        CodeAgent::Codex | CodeAgent::Copilot | CodeAgent::ClaudeAgent => "",
    };
    TrustPoint {
        topic: TrustTopic::Reads,
        heading: "Files here are read without asking.".to_string(),
        text: format!("{shared}{own}"),
    }
}

/// What the agent asks about before it does it, and which of its tools are off.
fn asks_point(agent: CodeAgent) -> TrustPoint {
    let own = match agent {
        CodeAgent::Opencode => "",
        CodeAgent::Codex => {
            " Rejecting one ends its answer. It runs in Codex's read-only mode with its shell, \
             web search and other tools off, and runs no command."
        }
        CodeAgent::Copilot => {
            " It has only its file tools and GlintDiff's review tools: its shell and web access \
             are off."
        }
        CodeAgent::ClaudeAgent => {
            " It runs in Claude Code's default mode with only its file tools and GlintDiff's \
             review tools: its shell, web tools and sub-agents are off."
        }
    };
    TrustPoint {
        topic: TrustTopic::Asks,
        heading: match agent {
            CodeAgent::Opencode => "It asks you before every edit, command and web fetch.",
            CodeAgent::Codex | CodeAgent::Copilot | CodeAgent::ClaudeAgent => {
                "It asks you before every edit."
            }
        }
        .to_string(),
        text: format!("GlintDiff knows what a call does only from what the agent reports.{own}"),
    }
}

/// What of the reviewer's own configuration and of the repository's applies.
fn setup_point(agent: CodeAgent) -> TrustPoint {
    let (heading, text) = match agent {
        CodeAgent::Opencode => (
            "Your own opencode setup applies.",
            "Its MCP servers start with the agent, without asking, and its plugins run as your \
             own code. A managed or organisation configuration can override these rules. The \
             repository's opencode configuration, plugins, MCP servers and instruction files are \
             not loaded when it starts, and its language servers and formatters are off. It may \
             still read a file such as AGENTS.md, and it loads the one in a subfolder when it \
             opens a file there.",
        ),
        CodeAgent::Codex => (
            "Your own Codex setup applies.",
            "Its MCP servers start with the agent, and your hooks run as your own code. Codex \
             loads the worktree's AGENTS.md and skills. It would also load a .codex folder, so \
             it is not started in a worktree that has one.",
        ),
        CodeAgent::Copilot => (
            "Your own Copilot setup applies.",
            "Its MCP servers start with the agent, with their tools hidden from it, and your \
             hooks run as your own code. Approvals you saved make a change complete without \
             asking, which stops the answer. Copilot loads the worktree's instruction files, \
             skills and custom agents, but its skill and sub-agent tools are off. It would also \
             run the worktree's hooks and start its MCP servers, so it is not started in a \
             worktree that has .github/hooks, .github/copilot, .mcp.json, .github/mcp.json or \
             .claude settings files.",
        ),
        CodeAgent::ClaudeAgent => (
            "Your own Claude Code setup applies.",
            "Its MCP servers start with the agent, and your hooks run as your own code. An allow \
             rule of yours, for a change or for one of those servers' tools, lets the call run \
             without asking; that stops the answer, but only once the call has run. The \
             worktree's Claude Code settings, hooks and CLAUDE.md are not loaded when it starts. \
             It may still read a file such as CLAUDE.md.",
        ),
    };
    TrustPoint {
        topic: TrustTopic::Setup,
        heading: heading.to_string(),
        text: text.to_string(),
    }
}

/// The agents' names as a list in a sentence: `a`, `a and b`, `a, b and c`.
fn names(agents: impl Iterator<Item = CodeAgent>) -> String {
    let names: Vec<&str> = agents.map(CodeAgent::name).collect();
    match names.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_string(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// The trust question's buttons.
pub const TRUST_CONFIRM_LABEL: &str = "Trust and start Code Mode";
pub const TRUST_CANCEL_LABEL: &str = "Cancel";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worktree_far_down_is_listed_under_one_path_also_when_it_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let mut folder = dir.path().canonicalize().unwrap();
        while folder.as_os_str().len() < 190 {
            folder.push("far-down");
        }
        folder.push("a-worktree-with-a-name");
        std::fs::create_dir_all(&folder).unwrap();
        let there = listed_key(&folder);
        std::fs::remove_dir(&folder).unwrap();
        assert_eq!(listed_key(&folder), there);
    }
    use crate::config_paths::{ConfigPaths, PathEnv, Platform};

    /// The trust file of a scratch home directory, never the real one.
    fn scratch_paths(home: &Path) -> ConfigPaths {
        ConfigPaths::from_env(&PathEnv {
            platform: Platform::Unix,
            home: Some(home.to_path_buf()),
            ..PathEnv::default()
        })
    }

    #[test]
    fn trust_round_trips_per_worktree_by_canonical_path() {
        let scratch = tempfile::tempdir().unwrap();
        let paths = scratch_paths(&scratch.path().join("home"));
        let file = paths.code_mode_trust_file().unwrap().to_path_buf();
        assert!(file.starts_with(scratch.path()));
        let main = scratch.path().join("repo");
        let linked = scratch.path().join("repo-linked");
        std::fs::create_dir_all(&main).unwrap();
        std::fs::create_dir_all(&linked).unwrap();

        assert!(!CodeModeTrust::is_trusted_in(Some(&file), &main));
        assert!(!CodeModeTrust::is_trusted_in(None, &main));
        let now = Utc::now();
        CodeModeTrust::trust(&file, &main, now).unwrap();
        // The same directory written another way is the same worktree.
        let spelled = main.join(".").join("..").join("repo");
        assert!(CodeModeTrust::is_trusted_in(Some(&file), &spelled));
        // Each worktree is trusted on its own.
        assert!(!CodeModeTrust::is_trusted_in(Some(&file), &linked));
        CodeModeTrust::trust(&file, &linked, now).unwrap();
        let list = CodeModeTrust::load(&file);
        assert_eq!(list.worktrees().len(), 2);
        assert_eq!(
            list.worktrees()[0].path,
            crate::paths::resolved(&linked).unwrap()
        );

        CodeModeTrust::revoke(&file, &main).unwrap();
        assert!(!CodeModeTrust::is_trusted_in(Some(&file), &main));
        assert!(CodeModeTrust::is_trusted_in(Some(&file), &linked));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // A directory that is gone is never trusted, and cannot be.
        let gone = scratch.path().join("gone");
        assert!(!CodeModeTrust::is_trusted_in(Some(&file), &gone));
        assert!(CodeModeTrust::trust(&file, &gone, now).is_err());
    }

    #[test]
    fn a_change_waits_for_another_glintdiff_that_is_writing_the_list() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("code_mode_trust.json");
        let dir = |name: &str| {
            let dir = scratch.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            dir
        };
        let (first, second) = (dir("first"), dir("second"));
        CodeModeTrust::trust(&file, &first, Utc::now()).unwrap();

        // Another process between reading the list and writing it: it holds the lock through
        // an opening of its own, as this one does.
        let other = std::fs::OpenOptions::new()
            .write(true)
            .open(lock_file(&file))
            .unwrap();
        other.lock().unwrap();
        let read_by_other = CodeModeTrust::load(&file);
        let (send, done) = std::sync::mpsc::channel();
        let thread = std::thread::spawn({
            let (file, second) = (file.clone(), second.clone());
            move || {
                let written = CodeModeTrust::trust(&file, &second, Utc::now());
                send.send(()).unwrap();
                written.unwrap();
            }
        });
        let early = done.recv_timeout(std::time::Duration::from_millis(200));
        assert!(early.is_err(), "it wrote while the other one held the lock");
        read_by_other.write(&file).unwrap();
        other.unlock().unwrap();
        thread.join().unwrap();
        for worktree in [&first, &second] {
            assert!(CodeModeTrust::is_trusted_in(Some(&file), worktree));
        }

        // One that never lets go is not waited for without end, and nothing is written.
        other.lock().unwrap();
        let error = lock_writes_within(&file, std::time::Duration::from_millis(50)).unwrap_err();
        assert!(error.to_string().contains("Another GlintDiff"), "{error}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(lock_file(&file)).unwrap().permissions();
            assert_eq!(mode.mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn a_file_that_cannot_be_used_trusts_nothing() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("code_mode_trust.json");
        let repo = scratch.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let canonical = repo.canonicalize().unwrap().display().to_string();
        let entry = |version: u32| {
            format!(
                r#"{{"version":{version},"worktrees":[{{"path":{},"trusted_at":"2026-12-01T00:00:00Z"}}]}}"#,
                serde_json::to_string(&canonical).unwrap()
            )
        };
        std::fs::write(&file, entry(1)).unwrap();
        assert!(CodeModeTrust::is_trusted_in(Some(&file), &repo));
        for text in [
            entry(2),
            "not json".to_string(),
            r#"{"version":1,"worktrees":[{"path":"relative/repo","trusted_at":"2026-12-01T00:00:00Z"}]}"#
                .to_string(),
            " ".repeat(300 * 1024),
        ] {
            std::fs::write(&file, &text).unwrap();
            assert!(!CodeModeTrust::is_trusted_in(Some(&file), &repo));
        }
        // A change over a damaged file writes a good one.
        CodeModeTrust::trust(&file, &repo, Utc::now()).unwrap();
        assert!(CodeModeTrust::is_trusted_in(Some(&file), &repo));
    }

    /// Every fact the question has to say, for each agent, in the words it says it with. A text
    /// that is made shorter keeps them all.
    #[test]
    fn every_fact_of_the_trust_question_is_said_for_each_agent() {
        const EVERY: &[&str] = &[
            // The trust covers every agent, and is the folder's.
            "opencode, Codex, GitHub Copilot CLI and Claude Code (ACP adapter) can all start \
             here without being asked again",
            "asked once per worktree, and again if its folder moves",
            // Who reads without asking, and what is caught late.
            "Files here are read without asking.",
            "GitHub Copilot CLI and Claude Code (ACP adapter) open any file: a read of a .env \
             file or a file Git ignores is caught only after it has happened, when GlintDiff \
             stops the answer and the agent",
            "opencode asks before opening such a file",
            "Codex reads only through GlintDiff's review tools",
            // What it asks about, and what GlintDiff knows.
            "It asks you before every edit",
            "GlintDiff knows what a call does only from what the agent reports",
            "MCP servers start with the agent",
            "You can take this back in Settings → Assistant.",
        ];
        let own: [(CodeAgent, &[&str]); 4] = [
            (
                CodeAgent::Opencode,
                &[
                    "Let opencode change code in repo?",
                    "before every edit, command and web fetch",
                    "A search of opencode's, or a command you allow, can still show what is in \
                     them",
                    "start with the agent, without asking",
                    "its plugins run as your own code",
                    "A managed or organisation configuration can override these rules",
                    "opencode configuration, plugins, MCP servers and instruction files are not \
                     loaded when it starts",
                    "language servers and formatters are off",
                    "may still read a file such as AGENTS.md",
                    "loads the one in a subfolder when it opens a file there",
                ],
            ),
            (
                CodeAgent::Codex,
                &[
                    "Let Codex change code in repo?",
                    "Codex's read-only mode",
                    "its shell, web search and other tools off, and runs no command",
                    "Rejecting one ends its answer",
                    "loads the worktree's AGENTS.md and skills",
                    "would also load a .codex folder, so it is not started in a worktree that \
                     has one",
                    "your hooks run as your own code",
                ],
            ),
            (
                CodeAgent::Copilot,
                &[
                    "Let GitHub Copilot CLI change code in repo?",
                    "only its file tools and GlintDiff's review tools",
                    "its shell and web access are off",
                    "loads the worktree's instruction files, skills and custom agents",
                    "its skill and sub-agent tools are off",
                    "would also run the worktree's hooks and start its MCP servers, so it is not \
                     started in a worktree that has .github/hooks, .github/copilot, .mcp.json, \
                     .github/mcp.json or .claude settings files",
                    "with their tools hidden from it",
                    "your hooks run as your own code",
                    "Approvals you saved make a change complete without asking, which stops the \
                     answer",
                ],
            ),
            (
                CodeAgent::ClaudeAgent,
                &[
                    "Let Claude Code (ACP adapter) change code in repo?",
                    "Claude Code's default mode",
                    "only its file tools and GlintDiff's review tools",
                    "its shell, web tools and sub-agents are off",
                    "settings, hooks and CLAUDE.md are not loaded when it starts",
                    "may still read a file such as CLAUDE.md",
                    "your hooks run as your own code",
                    "An allow rule of yours, for a change or for one of those servers' tools, \
                     lets the call run without asking; that stops the answer, but only once the \
                     call has run",
                ],
            ),
        ];
        assert_eq!(own.map(|(agent, _)| agent), CodeAgent::ALL);
        for (agent, facts) in own {
            let question = trust_question(Path::new("/work/repo"), agent);
            assert_eq!(question.folder, "/work/repo");
            let text = question.lines().join(" ");
            for fact in EVERY.iter().chain(facts) {
                assert!(
                    text.contains(fact),
                    "{agent:?} does not say: {fact}\n{text}"
                );
            }
            // Nothing it cannot hold to, and no path into the documentation.
            assert!(!text.contains("only what you allow runs"), "{text}");
            assert!(!text.contains("asks you before it calls"), "{text}");
            assert!(!text.contains("docs/"), "{text}");
        }
    }

    #[test]
    fn the_short_words_say_which_agents_read_files_without_asking() {
        for agent in CodeAgent::ALL {
            let words = asks_and_reads(agent);
            assert!(words.contains("It asks you before every edit"), "{words}");
            // An agent whose read of a file with secrets is caught only afterwards says so.
            assert_eq!(
                words.contains("only after it has read one"),
                agent.reads_without_asking(),
                "{words}"
            );
            assert_eq!(
                words.contains("before every edit, command and web fetch"),
                agent == CodeAgent::Opencode,
                "{words}"
            );
        }
    }

    #[test]
    fn what_holds_for_every_agent_comes_before_what_is_the_agents_own() {
        let all = CodeAgent::ALL.map(|agent| trust_question(Path::new("/w"), agent));
        for question in &all {
            assert_eq!(
                question.points.each_ref().map(|point| point.topic),
                [
                    TrustTopic::Folder,
                    TrustTopic::Reads,
                    TrustTopic::Asks,
                    TrustTopic::Setup
                ]
            );
            // The first two say the same for every agent, but for its name and what they add
            // at their end.
            assert_eq!(question.points[0].text, all[0].points[0].text);
            assert_eq!(question.points[1].heading, all[0].points[1].heading);
            let shared = &all[1].points[1].text;
            assert!(question.points[1].text.starts_with(shared.as_str()));
        }
        let readers: Vec<CodeAgent> = CodeAgent::ALL
            .into_iter()
            .filter(|agent| agent.reads_without_asking())
            .collect();
        assert_eq!(readers, [CodeAgent::Copilot, CodeAgent::ClaudeAgent]);
        assert_eq!(names([CodeAgent::Codex].into_iter()), "Codex");
    }
}
