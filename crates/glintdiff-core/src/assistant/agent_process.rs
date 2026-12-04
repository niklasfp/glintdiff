//! Starting and stopping the agent program of one question, and a provider's stdio MCP server
//! for one connection (`mcp_client.rs`), which a launcher such as `npx` starts as a child of
//! its own in the same way.
//!
//! The command the reviewer configured is often not the agent itself but something that starts
//! it: `npx @github/copilot …`, `env … agent`, a shell script. Killing the process GlintDiff
//! started would then reach only that wrapper, and the agent could finish a tool call it had
//! begun and keep writing into its session directory while GlintDiff removes it.
//!
//! On Unix the agent is therefore started as the leader of a process group of its own, and
//! stopping it signals the whole group: the wrapper, the agent, and what the agent started
//! (the GlintDiff MCP server among it). The workspace forbids `unsafe` and the standard library
//! can only signal one child, so the signal is sent by the `kill` that is built into the
//! system's shell, `/bin/sh`, and where there is no such shell by the `kill` program at
//! `/bin/kill` or `/usr/bin/kill`. A `kill` is never looked up on the search path: that path
//! can have entries inside the repository under review. A process that left the group on
//! purpose (a daemon that made a session of its own) is not reached.
//!
//! A second, small process stands by in that group: a `/bin/sh` that waits on a pipe from
//! GlintDiff and, when the pipe closes because GlintDiff itself has ended (quit, crashed,
//! interrupted from the terminal), sends the group the same signal. Without it an agent that is
//! answering when GlintDiff ends would only end when it notices that its input has closed, and
//! one that does not would run on. The shell also keeps the group's id from being given to
//! another process while GlintDiff may still signal it. On a system without `/bin/sh` nothing
//! stands by, and a group whose leader has ended is no longer signalled.
//!
//! An agent that ends its answer as it should and exits on its own is left as it ended: what
//! it started and did not take down is not signalled ([`AgentProcess::wait_or_stop`]). After
//! anything else (a Stop, an edit or command that ran unasked, a failure) the group is
//! signalled whether or not the agent has exited ([`AgentProcess::stop_after`]).
//!
//! Elsewhere (Windows) only the started process is stopped; what it started may live on until
//! its input closes, and nothing stands by for the case that GlintDiff ends first.
//!
//! The program is the reviewer's command, found the way the system finds a program by name. A
//! relative path is refused: where it is looked up differs between systems, and on Windows it
//! is the directory GlintDiff was started in, which is the repository under review.

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus};
use std::time::{Duration, Instant};

/// How often a wait looks whether the agent has ended.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// The agent program GlintDiff started for one question, with everything it started in turn.
/// Dropping it stops the agent if it has not ended.
pub(crate) struct AgentProcess {
    child: Child,
    /// The process that stops the group when GlintDiff ends first, where there is one.
    watchdog: Option<Child>,
    /// Whether the agent has ended and been collected.
    ended: bool,
}

impl AgentProcess {
    /// Starts `command` so that [`AgentProcess::stop`] reaches everything it starts.
    pub(crate) fn spawn(command: &mut Command) -> io::Result<Self> {
        if is_relative_path(command.get_program()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the command is a relative path, which would be looked up in the directory \
                 GlintDiff was started in; give the program's name or its absolute path",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let child = command.spawn()?;
        let watchdog = watchdog_for(&child);
        Ok(Self {
            child,
            watchdog,
            ended: false,
        })
    }

    pub(crate) fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    pub(crate) fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    pub(crate) fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    /// The agent's exit status if it has ended, without waiting.
    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.child.try_wait();
        if matches!(status, Ok(Some(_))) {
            self.agent_ended();
        }
        status
    }

    /// Whether the started process has exited. Unlike [`AgentProcess::try_wait`] this does not
    /// take the agent for ended: its process group can still be stopped afterwards.
    pub(crate) fn has_exited(&mut self) -> bool {
        self.ended || matches!(self.child.try_wait(), Ok(Some(_)))
    }

    /// Waits for the agent to end on its own.
    #[cfg(test)]
    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait();
        self.agent_ended();
        status
    }

    /// Waits up to `grace` for the agent to end on its own, and stops it and everything in its
    /// process group if it has not. For an agent that ended its answer as it should.
    pub(crate) fn wait_or_stop(&mut self, grace: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + grace;
        loop {
            match self.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL_INTERVAL),
                _ => return self.stop(),
            }
        }
    }

    /// Waits up to `grace` for the agent to end, and then stops whatever is left in its process
    /// group, whether or not the agent itself has exited. For an agent that did not end its
    /// answer as it should: what it started must not run on.
    pub(crate) fn stop_after(&mut self, grace: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + grace;
        // Asked without collecting the agent through `AgentProcess::try_wait`: until then the
        // group is still GlintDiff's to signal.
        while !self.ended && matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline
        {
            std::thread::sleep(POLL_INTERVAL);
        }
        self.stop()
    }

    /// Stops the agent and everything in its process group, and waits for the started process.
    pub(crate) fn stop(&mut self) -> Option<ExitStatus> {
        let exited = matches!(self.child.try_wait(), Ok(Some(_)));
        // The group's id is the agent's process id. It is GlintDiff's to signal while the
        // agent has not been collected, and after that for as long as the watchdog is alive
        // in the group. An agent that ended and was collected earlier is not signalled again:
        // its watchdog went with it.
        if !self.ended && (!exited || self.watchdog_alive()) {
            signal_group(&self.child);
        }
        let _ = self.child.kill();
        let status = self.child.wait().ok();
        self.agent_ended();
        status
    }

    fn watchdog_alive(&mut self) -> bool {
        self.watchdog
            .as_mut()
            .is_some_and(|watchdog| matches!(watchdog.try_wait(), Ok(None)))
    }

    /// The agent has been collected: nothing is left to watch.
    fn agent_ended(&mut self) {
        self.ended = true;
        if let Some(mut watchdog) = self.watchdog.take() {
            // Killed before its input closes, so it never sends its signal.
            let _ = watchdog.kill();
            let _ = watchdog.wait();
        }
    }
}

impl Drop for AgentProcess {
    fn drop(&mut self) {
        if !self.ended {
            self.stop();
        }
    }
}

/// Whether a program is named by a relative path (`./agent`, `tools/agent`, `C:agent.exe`)
/// rather than by its name alone or an absolute path.
pub(crate) fn is_relative_path(program: &OsStr) -> bool {
    let path = Path::new(program);
    !path.is_absolute() && path.components().count() > 1
}

/// What sends `KILL` to the process group whose id is the script's first argument, with the
/// `kill` built into the shell. Shells differ in which form they take for a negative id, so
/// the second is tried when the first is refused.
#[cfg(unix)]
const KILL_GROUP: &str = r#"kill -s KILL -- "-$1" 2>/dev/null || kill -KILL "-$1" 2>/dev/null"#;

/// Sends `KILL` to the process group `child` leads.
#[cfg(unix)]
fn signal_group(child: &Child) {
    use std::process::Stdio;

    let group = child.id().to_string();
    let quiet = |command: &mut Command| {
        command
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };
    if quiet(Command::new("/bin/sh").args(["-c", KILL_GROUP, "sh", &group])) {
        return;
    }
    // No shell there, or it could not signal: the `kill` program at its usual places. Never
    // one found on the search path, which can have entries inside the repository under review.
    let target = format!("-{group}");
    for program in ["/bin/kill", "/usr/bin/kill"] {
        if quiet(Command::new(program).args(["-s", "KILL", "--", &target])) {
            return;
        }
    }
}

#[cfg(not(unix))]
fn signal_group(_child: &Child) {}

/// Starts the process that stops the group `child` leads when GlintDiff ends: a shell in that
/// group whose input is a pipe only GlintDiff holds. Reading it returns when GlintDiff is gone,
/// and the shell then signals the group, itself included. `None` when it cannot be started;
/// the agent then ends when its own input closes, as it would without this.
///
/// The shell gets an empty environment and the root directory: it must not depend on, or act
/// in, the directory GlintDiff runs in, which is the repository under review.
#[cfg(unix)]
fn watchdog_for(child: &Child) -> Option<Child> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let group = i32::try_from(child.id()).ok()?;
    Command::new("/bin/sh")
        .args([
            "-c",
            &format!("read -r line; {KILL_GROUP}"),
            "sh",
            &group.to_string(),
        ])
        .env_clear()
        .current_dir("/")
        .process_group(group)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

#[cfg(not(unix))]
fn watchdog_for(_child: &Child) -> Option<Child> {
    None
}

/// What holds on every system.
#[cfg(test)]
mod portable_tests {
    use super::*;

    #[test]
    fn a_command_that_is_a_relative_path_is_not_started() {
        for relative in ["./agent", "tools/agent", "../agent", "bin/../agent"] {
            assert!(is_relative_path(OsStr::new(relative)), "{relative}");
            let error = AgentProcess::spawn(&mut Command::new(relative))
                .err()
                .expect("a relative path must not be started");
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{relative}");
            assert!(error.to_string().contains("relative path"), "{error}");
        }
        // A program's name is looked up as the system does, and an absolute path is itself.
        for fine in ["agent", "claude", "npx"] {
            assert!(!is_relative_path(OsStr::new(fine)), "{fine}");
        }
        let absolute = std::env::current_exe().unwrap();
        assert!(!is_relative_path(absolute.as_os_str()));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;

    use super::*;

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// Whether a process with this id exists (`kill -0` asks without signalling).
    fn alive(pid: &str) -> bool {
        Command::new("/bin/kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn wait_for_file(path: &Path) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(text) = std::fs::read_to_string(path)
                && text.ends_with('\n')
            {
                return text.trim().to_string();
            }
            assert!(
                Instant::now() < deadline,
                "{} never written",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_until_gone(pid: &str, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while alive(pid) {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A wrapper, as a reviewer might configure one, that starts the "real agent" and waits
    /// for it. The agent records its process id in `agent.pid` and ignores the signals a
    /// polite stop would send. Returns the started wrapper and the agent's process id.
    fn wrapped_agent(dir: &Path) -> (AgentProcess, String) {
        let agent = script(
            dir,
            "real-agent",
            &format!(
                "#!/bin/sh\ntrap '' TERM HUP INT\necho $$ > '{}/agent.pid'\nwhile :; do sleep 1; done\n",
                dir.display()
            ),
        );
        let wrapper = script(
            dir,
            "wrapper",
            &format!("#!/bin/sh\n'{}' &\nwait\n", agent.display()),
        );
        let mut command = Command::new(&wrapper);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let process = AgentProcess::spawn(&mut command).unwrap();
        let agent_pid = wait_for_file(&dir.join("agent.pid"));
        assert_ne!(agent_pid, process.child.id().to_string());
        assert!(alive(&agent_pid));
        (process, agent_pid)
    }

    #[test]
    fn stopping_a_wrapper_stops_the_agent_behind_it() {
        let dir = tempfile::tempdir().unwrap();
        let (mut process, agent_pid) = wrapped_agent(dir.path());
        let watchdog_pid = process.watchdog.as_ref().unwrap().id().to_string();

        assert!(process.stop().is_some());
        // The agent behind the wrapper is gone as well, not only the wrapper, and so is the
        // process that stood by.
        wait_until_gone(&agent_pid, "the agent outlived its wrapper");
        wait_until_gone(&watchdog_pid, "the watchdog outlived the agent");
    }

    #[test]
    fn dropping_an_agent_that_was_not_waited_for_stops_it() {
        let dir = tempfile::tempdir().unwrap();
        let (process, agent_pid) = wrapped_agent(dir.path());
        drop(process);
        wait_until_gone(&agent_pid, "the agent outlived the turn");
    }

    #[test]
    fn the_agent_is_stopped_when_glintdiff_itself_ends() {
        let dir = tempfile::tempdir().unwrap();
        let (mut process, agent_pid) = wrapped_agent(dir.path());

        // What the system does when GlintDiff ends, however it ends: the pipe only GlintDiff
        // held closes. Nothing else is done here: no stop, no signal from the test.
        drop(process.watchdog.as_mut().unwrap().stdin.take());

        wait_until_gone(&agent_pid, "the agent outlived GlintDiff");
        // The wrapper was signalled too: it did not end on its own.
        let status = process.wait().unwrap();
        assert!(!status.success(), "{status:?}");
    }

    #[test]
    fn what_an_agent_left_behind_is_stopped_when_its_answer_did_not_end_well() {
        let dir = tempfile::tempdir().unwrap();
        // The agent starts something that ignores a polite stop, and exits by itself.
        let job = script(
            dir.path(),
            "job",
            &format!(
                "#!/bin/sh\ntrap '' TERM HUP INT\necho $$ > '{}/left.pid'\nwhile :; do sleep 1; done\n",
                dir.path().display()
            ),
        );
        let agent = script(
            dir.path(),
            "agent",
            &format!(
                "#!/bin/sh\n'{}' &\nwhile [ ! -s '{}/left.pid' ]; do sleep 0.05; done\nexit 0\n",
                job.display(),
                dir.path().display()
            ),
        );
        let mut command = Command::new(&agent);
        command.stdout(Stdio::null()).stderr(Stdio::null());
        let mut process = AgentProcess::spawn(&mut command).unwrap();
        let left = wait_for_file(&dir.path().join("left.pid"));

        // The agent has exited by the time the wait is over; what it left has not.
        let status = process.stop_after(Duration::from_secs(5));
        assert_eq!(status.and_then(|s| s.code()), Some(0));
        wait_until_gone(&left, "what the agent started outlived the stop");
    }

    #[test]
    fn an_agent_that_ended_on_its_own_is_only_collected() {
        let dir = tempfile::tempdir().unwrap();
        // The agent leaves a process behind and ends.
        let agent = script(
            dir.path(),
            "agent",
            &format!(
                "#!/bin/sh\nsleep 600 &\necho $! > '{}/left.pid'\nexit 3\n",
                dir.path().display()
            ),
        );
        let mut command = Command::new(&agent);
        command.stdout(Stdio::null()).stderr(Stdio::null());
        let mut process = AgentProcess::spawn(&mut command).unwrap();
        let watchdog_pid = process.watchdog.as_ref().unwrap().id().to_string();
        let left = wait_for_file(&dir.path().join("left.pid"));

        assert_eq!(process.wait().unwrap().code(), Some(3));
        // Nothing stands by any more, and what the agent left running was not signalled:
        // not when the agent was collected, and not by a stop that comes after it.
        wait_until_gone(&watchdog_pid, "the watchdog outlived the agent");
        assert_eq!(process.stop().and_then(|s| s.code()), Some(3));
        drop(process);
        assert!(alive(&left));
        // The test's own cleanup.
        let _ = Command::new("/bin/kill")
            .args(["-s", "KILL", &left])
            .status();
    }
}
