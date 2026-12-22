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
    workdir.canonicalize().ok()
}

/// The path the worktree whose working tree is `workdir` is listed as, also when its folder is
/// gone: what is still there of the path is resolved, also a link that leads to nothing any
/// more, and the rest is taken as it is written.
pub(crate) fn listed_key(workdir: &Path) -> PathBuf {
    resolve_what_is_left(workdir, MAX_DEAD_LINKS)
}

/// The most links to a folder that is gone that are followed for one path, as many as Linux
/// follows for one: links can lead in a circle.
const MAX_DEAD_LINKS: usize = 40;

fn resolve_what_is_left(path: &Path, links: usize) -> PathBuf {
    if let Some(key) = trust_key(path) {
        return key;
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
            let path = PathBuf::from(entry.path);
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

/// What the trust question says before a worktree's first Code Mode turn with `agent`: exactly
/// what starting that agent there does, and nothing the code does not hold to. The question
/// comes first, then what holds whichever agent it names (the trust covers every agent, which
/// of them read without asking, the trust is the folder's), then what is the agent's own.
pub fn trust_question(workdir: &Path, agent: CodeAgent) -> Vec<String> {
    let mut lines = vec![format!(
        "Start {} in Code Mode in {}?",
        agent.name(),
        workdir.display()
    )];
    let sentences: &[&str] = match agent {
        CodeAgent::Opencode => &[
            "The agent runs in this worktree and can read its files without asking, but it asks \
             before opening .env files and files Git ignores. A search, or a command you allow, \
             can still show what is in them.",
            "It asks you before every file edit, command and web fetch. GlintDiff knows what a \
             call does only from what the agent reports.",
            "The repository's own opencode configuration, plugins, MCP servers and instruction \
             files are not loaded when it starts, and opencode's language servers and formatters \
             are off. The agent may still read a file such as AGENTS.md, and opencode loads the \
             one in a subfolder when the agent opens a file there.",
            "Your own opencode configuration still applies: the MCP servers it names start with \
             the agent, without asking, and its plugins load and run as your own code. A managed \
             or organisation opencode configuration can override these rules.",
        ],
        CodeAgent::Codex => &[
            "The agent runs in this worktree in Codex's read-only mode. Its shell, web search \
             and other tools are off: it reads the worktree only through GlintDiff's review \
             tools, and runs no command.",
            "It asks you before every file edit. Rejecting one ends its answer. GlintDiff knows \
             what a call does only from what the agent reports.",
            "Codex loads the worktree's AGENTS.md and skills. It would also load the worktree's \
             .codex folder, so it is not started in a worktree that has one.",
            "Your own Codex configuration still applies: the MCP servers it names start with the \
             agent, and your hooks run as your own code.",
        ],
        CodeAgent::Copilot => &[
            "The agent runs in this worktree with only its file tools and GlintDiff's review \
             tools: its shell and web access are off.",
            "It asks you before every file edit. GlintDiff knows what a call does only from what \
             the agent reports.",
            "Copilot loads the worktree's instruction files, skills and custom agents, but its \
             skill and sub-agent tools are off. It would also run the worktree's hooks and start \
             its MCP servers, so it is not started in a worktree that has .github/hooks, \
             .github/copilot, .mcp.json, .github/mcp.json or .claude settings files.",
            "Your own Copilot configuration still applies: the MCP servers it names start with \
             the agent, with their tools hidden from it, your hooks run as your own code, and \
             approvals you saved make a change complete without asking, which stops the answer.",
        ],
        CodeAgent::ClaudeAgent => &[
            "The agent runs in this worktree in Claude Code's default mode, with only its file \
             tools and GlintDiff's review tools: its shell, web tools and sub-agents are off.",
            "It asks you before every file edit. GlintDiff knows what a call does only from what \
             the agent reports.",
            "The worktree's Claude Code settings, hooks and CLAUDE.md are not loaded when it \
             starts. The agent may still read a file such as CLAUDE.md.",
            "Your own Claude Code configuration still applies: the MCP servers it names start \
             with the agent, and your hooks run as your own code. An allow rule of yours, for a \
             change or for one of those servers' tools, lets the call run without asking; that \
             stops the answer, but only once the call has run.",
        ],
    };
    // What holds for every agent comes first, so a short dialog shows it before it scrolls.
    lines.extend(shared_sentences(agent));
    lines.extend(sentences.iter().map(|s| s.to_string()));
    lines
}

/// What the trust question says whichever agent it names: that the trust is the worktree's
/// and covers every agent, which agents read files without asking and what that means, and
/// that it is kept by the folder's path.
fn shared_sentences(agent: CodeAgent) -> Vec<String> {
    let every = names(CodeAgent::ALL.iter().copied());
    let readers: Vec<CodeAgent> = CodeAgent::ALL
        .into_iter()
        .filter(|agent| agent.reads_without_asking())
        .collect();
    let verb = if readers.len() == 1 { "reads" } else { "read" };
    vec![
        format!(
            "Trusting this worktree trusts it for every Code Mode agent, not only {}: {every} \
             can all start here without being asked again.",
            agent.name()
        ),
        format!(
            "{} {verb} the worktree's files without asking. A read of a .env file or a file Git \
             ignores is caught only after it has happened, when GlintDiff stops the answer and \
             the agent. opencode asks before opening such a file, and Codex reads only through \
             GlintDiff's review tools.",
            names(readers.into_iter())
        ),
        "Trust belongs to this folder's path: you are asked once per worktree, and again if \
         its folder moves."
            .to_string(),
    ]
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
        assert_eq!(list.worktrees()[0].path, linked.canonicalize().unwrap());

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

    #[test]
    fn the_question_says_what_starting_the_agent_permits() {
        let lines = trust_question(Path::new("/work/repo"), CodeAgent::Opencode).join(" ");
        assert!(lines.contains("/work/repo"));
        assert!(lines.contains("read its files without asking, but it asks before opening .env"));
        assert!(lines.contains("files Git ignores"));
        assert!(lines.contains("A search, or a command you allow, can still show"));
        assert!(lines.contains("asks you before every file edit, command and web fetch"));
        assert!(lines.contains("only from what the agent reports"));
        assert!(lines.contains(
            "opencode configuration, plugins, MCP servers and instruction files are not loaded"
        ));
        assert!(lines.contains("language servers and formatters are off"));
        assert!(lines.contains("may still read a file such as AGENTS.md"));
        assert!(lines.contains("MCP servers it names start with the agent"));
        assert!(lines.contains("managed or organisation opencode configuration"));
        assert!(lines.contains("again if its folder moves"));
        assert!(lines.contains("trusts it for every Code Mode agent, not only opencode"));
        // Nothing it cannot hold to.
        assert!(!lines.contains("only what you allow runs"));
        assert!(!lines.contains("docs/"));
    }

    #[test]
    fn every_question_says_the_trust_covers_every_agent_and_who_reads_unasked() {
        for agent in CodeAgent::ALL {
            let text = trust_question(Path::new("/w"), agent).join(" ");
            assert!(
                text.contains(&format!(
                    "Trusting this worktree trusts it for every Code Mode agent, not only {}: \
                     opencode, Codex, GitHub Copilot CLI and Claude Code (ACP adapter) can all \
                     start here",
                    agent.name()
                )),
                "{text}"
            );
            assert!(
                text.contains(
                    "GitHub Copilot CLI and Claude Code (ACP adapter) read the worktree's files \
                     without asking. A read of a .env file or a file Git ignores is caught only \
                     after it has happened"
                ),
                "{text}"
            );
            assert!(text.contains("again if its folder moves"), "{text}");
            // The question first, then what holds for every agent, before the agent's own
            // sentences, so a short dialog shows it without scrolling.
            let lines = trust_question(Path::new("/w"), agent);
            assert!(
                lines[1].starts_with("Trusting this worktree trusts it"),
                "{lines:?}"
            );
            assert!(
                lines[2].contains("caught only after it has happened"),
                "{lines:?}"
            );
            assert!(
                lines[3].starts_with("Trust belongs to this folder's path"),
                "{lines:?}"
            );
        }
        let readers: Vec<CodeAgent> = CodeAgent::ALL
            .into_iter()
            .filter(|agent| agent.reads_without_asking())
            .collect();
        assert_eq!(readers, [CodeAgent::Copilot, CodeAgent::ClaudeAgent]);
        assert_eq!(names([CodeAgent::Codex].into_iter()), "Codex");
    }

    #[test]
    fn each_agent_is_named_and_its_own_limits_are_said() {
        for agent in [CodeAgent::Codex, CodeAgent::Copilot, CodeAgent::ClaudeAgent] {
            let lines = trust_question(Path::new("/work/repo"), agent);
            assert_eq!(
                lines[0],
                format!("Start {} in Code Mode in /work/repo?", agent.name())
            );
            let text = lines.join(" ");
            assert!(text.contains("asks you before every file edit"), "{text}");
            assert!(text.contains("only from what the agent reports"), "{text}");
            assert!(text.contains("again if its folder moves"), "{text}");
            assert!(!text.contains("docs/"), "{text}");
        }
        let codex = trust_question(Path::new("/w"), CodeAgent::Codex).join(" ");
        assert!(codex.contains("runs no command"));
        assert!(codex.contains(".codex folder"));
        let copilot = trust_question(Path::new("/w"), CodeAgent::Copilot).join(" ");
        assert!(copilot.contains(".github/hooks"));
        assert!(
            copilot.contains("MCP servers it names start with the agent, with their tools hidden")
        );
        let claude = trust_question(Path::new("/w"), CodeAgent::ClaudeAgent).join(" ");
        assert!(claude.contains("CLAUDE.md are not loaded"));
        // An allow rule lets a call of the reviewer's MCP servers run unasked: nothing says the
        // agent asks first.
        assert!(!claude.contains("asks you before it calls"), "{claude}");
        assert!(
            claude.contains(
                "An allow rule of yours, for a change or for one of those servers' tools, lets \
                 the call run without asking; that stops the answer, but only once the call has \
                 run."
            ),
            "{claude}"
        );
    }
}
