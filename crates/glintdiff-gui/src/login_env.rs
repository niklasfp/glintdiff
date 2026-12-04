//! The login shell's environment for a start without a terminal.
//!
//! Started from Finder, the Dock or an application menu, the app gets the desktop session's
//! environment, not the one the user's shell sets up: on macOS `PATH` is
//! `/usr/bin:/bin:/usr/sbin:/sbin`, and nothing from the shell's startup files is set. `gh`, an
//! assistant agent's command, a stdio MCP server, `$EDITOR` and API keys named by the config
//! are then missing.
//!
//! [`adopt_for_window`] closes that gap once, before the window opens: it asks the login shell
//! for its environment and starts this executable again in place, with that environment. The
//! process is replaced through `exec`, so nothing here mutates the environment of a running
//! process, and everything that reads it afterwards (this app, `glintdiff-core`, and the
//! libraries below them) sees what a start from a terminal would have seen.
//!
//! Rules:
//!
//! - A start from a terminal is left alone: any of stdin, stdout and stderr is a terminal, or
//!   `TERM` is set. No shell is run and nothing is delayed.
//! - [`SWITCH`] set to anything turns it off, for a shell whose startup files misbehave when no
//!   terminal is there. It is checked before the shell is run.
//! - The shell is the user's own (`$SHELL`), run as an interactive login shell, because tools
//!   are commonly put on `PATH` by the interactive startup file. Its standard input is closed,
//!   it gets [`TIMEOUT`] to answer, and its output is read up to [`MAX_OUTPUT_BYTES`]. The
//!   command it runs is a constant: nothing is interpolated into it. The shell itself is
//!   started with [`SWITCH`] set, so an app it starts from its startup files does not ask a
//!   shell in turn.
//! - The shell wins. It inherited this process's environment, so a variable its startup files
//!   did not touch comes back unchanged, and one they did touch is the value a terminal would
//!   have. Variables the shell does not report keep their value. The shell's own bookkeeping
//!   ([`SHELL_BOOKKEEPING`]) is never taken.
//! - Any failure keeps the current environment and lets the app start; the reason is returned
//!   for the status line.
//! - The environment holds tokens. It is never logged and never written anywhere: it only
//!   travels from the shell's output into the environment of the restarted process.
//!
//! Windows is not affected (a process started from Explorer has the user's environment), so
//! there this module does nothing.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::time::Duration;

/// The environment variable that turns this off: when it is set, to anything, the shell is not
/// asked. A user sets it (`GLINTDIFF_LOGIN_ENV=0`) to keep the app from running their shell.
/// The restarted process gets it too ([`ADOPTED`]), so that it, and anything it starts, does not
/// ask the shell again.
pub const SWITCH: &str = "GLINTDIFF_LOGIN_ENV";

/// The value of [`SWITCH`] in a process that has the shell's environment.
pub const ADOPTED: &str = "1";

/// How long the shell gets to print its environment.
pub const TIMEOUT: Duration = Duration::from_secs(5);

/// The most that is read from the shell, noise from its startup files included. Many times the
/// size of a real environment.
pub const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

/// Variables that describe the shell process that printed them, not the user's setup.
pub const SHELL_BOOKKEEPING: [&str; 4] = ["_", "OLDPWD", "PWD", "SHLVL"];

/// Printed before and after the environment, so that whatever the startup files print (a
/// banner, a prompt, a message on logout) is not taken for part of it.
const BEGIN_MARKER: &str = "__GLINTDIFF_LOGIN_ENV_BEGIN__";
const END_MARKER: &str = "__GLINTDIFF_LOGIN_ENV_END__";

/// Why the shell's environment was not read. Carries no part of the environment or of the
/// shell's output. Displayed as what the shell did, to follow its name in a sentence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The shell could not be started; the operating system's reason.
    Start(String),
    /// The shell did not print its environment in time.
    TimedOut(Duration),
    /// The shell printed more than [`MAX_OUTPUT_BYTES`].
    TooLarge,
    /// The shell ended, or closed its output, without printing its environment.
    NoEnvironment,
    /// This executable could not be started again; the operating system's reason.
    Restart(String),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Start(reason) => write!(f, "could not be started ({reason})"),
            Failure::TimedOut(limit) => {
                write!(f, "did not answer within {} s", limit.as_secs().max(1))
            }
            Failure::TooLarge => f.write_str("printed too much"),
            Failure::NoEnvironment => f.write_str("ended without printing its environment"),
            Failure::Restart(reason) => {
                write!(f, "answered, but the app could not be restarted ({reason})")
            }
        }
    }
}

/// The status line for a start that goes on without the shell's environment: what happened and
/// what it means for the session.
pub fn failure_notice(shell: &OsStr, failure: &Failure) -> String {
    format!(
        "Shell environment not read: {} {failure}. Tools on your shell's PATH, $EDITOR and API \
         keys from your shell profile may be missing.",
        shell.to_string_lossy()
    )
}

/// Whether to ask the shell: this start has no terminal behind it, and [`SWITCH`] is not set
/// (by the user, to turn this off, or by the restart that already adopted the environment).
/// `stdio_is_terminal` is whether any of stdin, stdout and stderr is a terminal.
pub fn should_ask_shell(
    stdio_is_terminal: bool,
    term: Option<&OsStr>,
    switch: Option<&OsStr>,
) -> bool {
    !stdio_is_terminal && term.is_none_or(OsStr::is_empty) && switch.is_none()
}

/// The environment between the markers in `output`, or `None` when the markers are missing or
/// nothing is between them. Entries without a name are dropped. The last begin marker before
/// the last end marker counts, so startup noise before and logout noise after are ignored.
pub fn parse_dump(output: &[u8]) -> Option<Vec<(Vec<u8>, Vec<u8>)>> {
    let end = rfind(output, END_MARKER.as_bytes())?;
    let begin = rfind(&output[..end], BEGIN_MARKER.as_bytes())? + BEGIN_MARKER.len();
    let vars: Vec<(Vec<u8>, Vec<u8>)> = output[begin..end]
        .split(|byte| *byte == 0)
        .filter_map(|entry| {
            let eq = entry.iter().position(|byte| *byte == b'=')?;
            (eq > 0).then(|| (entry[..eq].to_vec(), entry[eq + 1..].to_vec()))
        })
        .collect();
    (!vars.is_empty()).then_some(vars)
}

fn rfind(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .rposition(|window| window == needle)
}

/// The variables to set in the restarted process: what the shell reported, without its
/// bookkeeping, and [`SWITCH`] so that the restarted process does not ask again.
pub fn adopted_variables(reported: Vec<(OsString, OsString)>) -> Vec<(OsString, OsString)> {
    let mut vars: Vec<(OsString, OsString)> = reported
        .into_iter()
        .filter(|(name, _)| name != SWITCH && !SHELL_BOOKKEEPING.iter().any(|skip| name == skip))
        .collect();
    vars.push((SWITCH.into(), ADOPTED.into()));
    vars
}

/// Gives a start without a terminal the login shell's environment, before the window opens.
///
/// When it succeeds this does not return: the process is replaced by the same executable with
/// the same arguments and the adopted environment. It returns `None` when there is nothing to
/// do (a terminal start, [`SWITCH`] set, Windows), and the status line to show when the shell's
/// environment could not be read.
///
/// Call it only for a start that opens a window: the MCP server and the headless renders are
/// started by a process that already has an environment.
pub fn adopt_for_window() -> Option<String> {
    #[cfg(unix)]
    {
        unix::adopt_for_window()
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[cfg(unix)]
mod unix {
    use std::ffi::{OsStr, OsString};
    use std::io::{IsTerminal, Read};
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{
        ADOPTED, END_MARKER, Failure, MAX_OUTPUT_BYTES, SWITCH, TIMEOUT, adopted_variables,
        failure_notice, parse_dump, should_ask_shell,
    };

    /// What the shell is asked to run: the markers around the environment. Everything goes
    /// through `/usr/bin/env` by its absolute path, the one place it has on every system,
    /// because an interactive shell may have an alias or a function named `env` or `printf`.
    /// `env -0` ends each variable with a NUL byte, so values with newlines survive. The same
    /// text is valid in sh, bash, zsh, fish and csh.
    pub(super) const DUMP_COMMAND: &str = "/usr/bin/env printf __GLINTDIFF_LOGIN_ENV_BEGIN__; \
                                           /usr/bin/env -0; \
                                           /usr/bin/env printf __GLINTDIFF_LOGIN_ENV_END__";

    /// The shell of an account that does not say which one it uses.
    #[cfg(target_os = "macos")]
    const DEFAULT_SHELL: &str = "/bin/zsh";
    #[cfg(not(target_os = "macos"))]
    const DEFAULT_SHELL: &str = "/bin/sh";

    /// How long a shell that has printed its environment gets to end by itself.
    const EXIT_GRACE: Duration = Duration::from_millis(250);

    /// How long a killed shell is waited for before the wait is left to a thread.
    const REAP_GRACE: Duration = Duration::from_millis(250);

    pub(super) fn adopt_for_window() -> Option<String> {
        let stdio_is_terminal = std::io::stdin().is_terminal()
            || std::io::stdout().is_terminal()
            || std::io::stderr().is_terminal();
        if !should_ask_shell(
            stdio_is_terminal,
            std::env::var_os("TERM").as_deref(),
            std::env::var_os(SWITCH).as_deref(),
        ) {
            return None;
        }
        let shell = login_shell(std::env::var_os("SHELL"));
        let failure = match read_shell_environment(&shell, TIMEOUT, MAX_OUTPUT_BYTES) {
            Ok(reported) => match std::env::current_exe() {
                // `exec` only returns when it failed.
                Ok(exe) => Failure::Restart(
                    restart_command(&exe, std::env::args_os(), reported)
                        .exec()
                        .to_string(),
                ),
                Err(e) => Failure::Restart(e.to_string()),
            },
            Err(failure) => failure,
        };
        Some(failure_notice(shell.as_os_str(), &failure))
    }

    /// `$SHELL` when it is an absolute path, else the platform's default shell.
    pub(super) fn login_shell(configured: Option<OsString>) -> PathBuf {
        configured
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| PathBuf::from(DEFAULT_SHELL))
    }

    /// The switches that make `shell` an interactive login shell running one command. csh and
    /// tcsh accept `-l` only as their sole switch.
    pub(super) fn shell_arguments(shell: &Path) -> &'static [&'static str] {
        match shell.file_name().and_then(OsStr::to_str) {
            Some("csh" | "tcsh") => &["-i", "-c"],
            _ => &["-l", "-i", "-c"],
        }
    }

    /// This executable again: the same arguments, the current environment, and the adopted
    /// variables on top of it.
    pub(super) fn restart_command(
        exe: &Path,
        mut args: impl Iterator<Item = OsString>,
        reported: Vec<(OsString, OsString)>,
    ) -> Command {
        let mut command = Command::new(exe);
        if let Some(arg0) = args.next() {
            command.arg0(arg0);
        }
        command.args(args).envs(adopted_variables(reported));
        command
    }

    /// Runs `shell` as an interactive login shell and returns the environment it prints.
    ///
    /// The shell reads nothing (stdin is `/dev/null`), its error output is discarded, and it
    /// runs in a process group of its own, which is killed when the shell does not answer. A
    /// program that left that group (a background job of a shell with job control, a daemon)
    /// is not reached. The shell has been dealt with when this returns, whatever the outcome.
    pub(super) fn read_shell_environment(
        shell: &Path,
        timeout: Duration,
        max_output: usize,
    ) -> Result<Vec<(OsString, OsString)>, Failure> {
        let mut child = Command::new(shell)
            .args(shell_arguments(shell))
            .arg(DUMP_COMMAND)
            // An app started by the startup files must not ask a shell in turn.
            .env(SWITCH, ADOPTED)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|e| Failure::Start(e.to_string()))?;

        // The output is read on a thread, so that a shell that never finishes cannot hold the
        // start up for longer than `timeout`.
        let (done, outcome) = mpsc::channel();
        if let Some(stdout) = child.stdout.take() {
            thread::spawn(move || {
                let _ = done.send(read_dump(stdout, max_output));
            });
        }
        let result = match outcome.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(Failure::TimedOut(timeout)),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(Failure::NoEnvironment),
        };
        stop(child, result.is_ok());
        result
    }

    /// Reads until the end marker has arrived. Not until the end of the output: a program the
    /// startup files left running can keep the pipe open long after the shell has answered.
    fn read_dump(
        mut stdout: impl Read,
        max_output: usize,
    ) -> Result<Vec<(OsString, OsString)>, Failure> {
        let mut output = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let read = match stdout.read(&mut chunk) {
                Ok(0) => return Err(Failure::NoEnvironment),
                Ok(read) => read,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(Failure::NoEnvironment),
            };
            // The marker may straddle two reads.
            let rescan_from = output.len().saturating_sub(END_MARKER.len() - 1);
            output.extend_from_slice(&chunk[..read]);
            if output.len() > max_output {
                return Err(Failure::TooLarge);
            }
            let complete = output[rescan_from..]
                .windows(END_MARKER.len())
                .any(|window| window == END_MARKER.as_bytes());
            if complete && let Some(vars) = parse_dump(&output) {
                return Ok(vars
                    .into_iter()
                    .map(|(name, value)| (OsString::from_vec(name), OsString::from_vec(value)))
                    .collect());
            }
        }
    }

    /// Deals with the shell once its answer, or the lack of one, is known. A shell that has
    /// answered gets a moment to end by itself, and what its startup files left running is then
    /// left alone. Otherwise the shell and its process group are killed.
    fn stop(mut child: Child, answered: bool) {
        if answered && ended_within(&mut child, EXIT_GRACE) {
            return;
        }
        // The group's ID is the shell's process ID, which stays ours until the shell is waited
        // for. std has no call for signalling a group, hence the `kill` program.
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = child.kill();
        // A killed process is normally gone at once. One stuck in the kernel (a startup file
        // on a network drive that stopped answering) is not, and must not hold the start up.
        if !ended_within(&mut child, REAP_GRACE) {
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }

    /// Waits up to `limit` for `child` to end, and says whether it did.
    fn ended_within(child: &mut Child, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return true,
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(5));
                }
                _ => return false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_start_without_a_terminal_asks_the_shell() {
        let term = OsStr::new("xterm-256color");
        assert!(should_ask_shell(false, None, None));
        assert!(should_ask_shell(false, Some(OsStr::new("")), None));
        // A terminal, or a terminal's environment.
        assert!(!should_ask_shell(true, None, None));
        assert!(!should_ask_shell(false, Some(term), None));
        assert!(!should_ask_shell(true, Some(term), None));
    }

    #[test]
    fn the_switch_turns_it_off_whatever_its_value() {
        // Set by the restart that adopted the environment, or by the user, to anything.
        for value in [ADOPTED, "0", "off", ""] {
            assert!(!should_ask_shell(false, None, Some(OsStr::new(value))));
        }
    }

    fn dump(body: &[u8]) -> Vec<u8> {
        [BEGIN_MARKER.as_bytes(), body, END_MARKER.as_bytes()].concat()
    }

    fn pairs(vars: &[(&str, &str)]) -> Vec<(Vec<u8>, Vec<u8>)> {
        vars.iter()
            .map(|(name, value)| (name.as_bytes().to_vec(), value.as_bytes().to_vec()))
            .collect()
    }

    #[test]
    fn parses_values_with_newlines_equals_signs_and_no_content() {
        let output = dump(b"PATH=/a:/b\0MULTI=one\ntwo\0URL=https://x/?a=b\0EMPTY=\0");
        assert_eq!(
            parse_dump(&output),
            Some(pairs(&[
                ("PATH", "/a:/b"),
                ("MULTI", "one\ntwo"),
                ("URL", "https://x/?a=b"),
                ("EMPTY", ""),
            ]))
        );
    }

    #[test]
    fn keeps_bytes_that_are_not_utf8() {
        let output = dump(b"RAW=\xff\xfe\0");
        assert_eq!(
            parse_dump(&output),
            Some(vec![(b"RAW".to_vec(), vec![0xff, 0xfe])])
        );
    }

    #[test]
    fn ignores_what_the_startup_files_print_around_the_environment() {
        let mut output = b"Welcome back!\nFAKE=1\0Last login: today\n".to_vec();
        output.extend(dump(b"REAL=1\0"));
        output.extend(b"\nlogout\nALSO_FAKE=1\0");
        assert_eq!(parse_dump(&output), Some(pairs(&[("REAL", "1")])));
    }

    #[test]
    fn drops_entries_without_a_name() {
        let output = dump(b"=nameless\0no equals sign\0OK=1\0");
        assert_eq!(parse_dump(&output), Some(pairs(&[("OK", "1")])));
    }

    #[test]
    fn rejects_output_without_a_complete_environment() {
        assert_eq!(parse_dump(b""), None);
        assert_eq!(parse_dump(b"PATH=/a\0"), None);
        assert_eq!(parse_dump(&dump(b"")), None);
        assert_eq!(parse_dump(&dump(b"no variables here")), None);
        // Begin without end, end without begin, and end before begin.
        assert_eq!(parse_dump(&dump(b"A=1\0")[..BEGIN_MARKER.len() + 4]), None);
        assert_eq!(parse_dump(&dump(b"A=1\0")[BEGIN_MARKER.len()..]), None);
        let reversed = [END_MARKER.as_bytes(), b"A=1\0", BEGIN_MARKER.as_bytes()].concat();
        assert_eq!(parse_dump(&reversed), None);
    }

    #[test]
    fn adopts_what_the_shell_reported_without_its_bookkeeping() {
        let reported = [
            ("PATH", "/shell/bin:/usr/bin"),
            ("SHLVL", "1"),
            ("PWD", "/"),
            ("OLDPWD", "/"),
            ("_", "/usr/bin/env"),
            ("EDITOR", "zed --wait"),
            (SWITCH, "from the profile"),
        ]
        .map(|(name, value)| (OsString::from(name), OsString::from(value)))
        .to_vec();
        let adopted = adopted_variables(reported);
        let expected = [
            ("PATH", "/shell/bin:/usr/bin"),
            ("EDITOR", "zed --wait"),
            (SWITCH, ADOPTED),
        ]
        .map(|(name, value)| (OsString::from(name), OsString::from(value)))
        .to_vec();
        assert_eq!(adopted, expected);
    }

    #[test]
    fn the_notice_says_what_the_shell_did_and_what_that_means() {
        let consequence = "Tools on your shell's PATH, $EDITOR and API keys from your shell \
                           profile may be missing.";
        let shell = OsStr::new("/bin/zsh");
        for (failure, what_happened) in [
            (
                Failure::Start("No such file or directory (os error 2)".into()),
                "/bin/zsh could not be started (No such file or directory (os error 2))",
            ),
            (
                Failure::TimedOut(TIMEOUT),
                "/bin/zsh did not answer within 5 s",
            ),
            (Failure::TooLarge, "/bin/zsh printed too much"),
            (
                Failure::NoEnvironment,
                "/bin/zsh ended without printing its environment",
            ),
            (
                Failure::Restart("Permission denied (os error 13)".into()),
                "/bin/zsh answered, but the app could not be restarted (Permission denied (os \
                 error 13))",
            ),
        ] {
            assert_eq!(
                failure_notice(shell, &failure),
                format!("Shell environment not read: {what_happened}. {consequence}")
            );
        }
    }
}

/// The shell is stood in for by scripts, so that no test depends on the developer's own shell
/// or its startup files.
#[cfg(all(test, unix))]
mod shell_tests {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use super::unix::{
        DUMP_COMMAND, login_shell, read_shell_environment, restart_command, shell_arguments,
    };
    use super::*;

    /// Long enough for a loaded CI machine; the scripts answer in milliseconds.
    const GENEROUS: Duration = Duration::from_secs(30);

    /// Runs the command it is given the way a shell would, after `$PREAMBLE`.
    fn stand_in(dir: &Path, name: &str, preamble: &str, epilogue: &str) -> PathBuf {
        let path = dir.join(name);
        let script = format!(
            "#!/bin/sh\n\
             # Called as: <shell> -l -i -c <command>\n\
             for last; do :; done\n\
             {preamble}\n\
             /bin/sh -c \"$last\"\n\
             {epilogue}\n"
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// A script written a moment ago can be refused as busy (`ETXTBSY`, 26 on Linux and macOS)
    /// while another test's child process still holds the descriptor it was written through.
    fn read(
        shell: &Path,
        timeout: Duration,
        max: usize,
    ) -> Result<Vec<(OsString, OsString)>, Failure> {
        let busy = std::io::Error::from_raw_os_error(26).to_string();
        loop {
            match read_shell_environment(shell, timeout, max) {
                Err(Failure::Start(reason)) if reason == busy => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                other => return other,
            }
        }
    }

    fn value(vars: &[(OsString, OsString)], name: &str) -> Option<OsString> {
        vars.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    }

    fn is_running(pid: &str) -> bool {
        Command::new("/bin/kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    #[test]
    fn the_command_prints_the_markers_the_parser_looks_for() {
        assert_eq!(
            DUMP_COMMAND,
            format!(
                "/usr/bin/env printf {BEGIN_MARKER}; /usr/bin/env -0; \
                 /usr/bin/env printf {END_MARKER}"
            )
        );
        // `printf` is given the markers as its format, so they must not hold a directive.
        assert!(!BEGIN_MARKER.contains(['%', '\\']) && !END_MARKER.contains(['%', '\\']));
    }

    #[test]
    fn reads_what_the_startup_files_exported() {
        let dir = tempfile::tempdir().unwrap();
        let shell = stand_in(
            dir.path(),
            "ok",
            "PATH=\"/opt/tools/bin:$PATH\"; EDITOR='zed --wait'; API_KEY='s3cr=t'\n\
             MULTI='one\ntwo'; EMPTY=; RAW=$(/usr/bin/printf '\\377\\376')\n\
             export PATH EDITOR API_KEY MULTI EMPTY RAW",
            "",
        );
        let vars = read(&shell, GENEROUS, MAX_OUTPUT_BYTES).unwrap();
        let path = value(&vars, "PATH").unwrap();
        assert!(path.to_string_lossy().starts_with("/opt/tools/bin:"));
        assert_eq!(value(&vars, "EDITOR"), Some("zed --wait".into()));
        assert_eq!(value(&vars, "API_KEY"), Some("s3cr=t".into()));
        assert_eq!(value(&vars, "MULTI"), Some("one\ntwo".into()));
        assert_eq!(value(&vars, "EMPTY"), Some("".into()));
        assert_eq!(
            value(&vars, "RAW"),
            Some(OsString::from_vec(vec![0xff, 0xfe]))
        );
        // The shell was told that the environment is being read, so that an app its startup
        // files start does not ask a shell in turn.
        assert_eq!(value(&vars, SWITCH), Some(ADOPTED.into()));
    }

    #[test]
    fn a_noisy_profile_does_not_corrupt_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let shell = stand_in(
            dir.path(),
            "noisy",
            "echo 'Welcome back!'; /usr/bin/printf 'FAKE=1\\0'; echo 'oops' >&2\n\
             /usr/bin/printf 'Password: '; read answer\n\
             REAL=yes; export REAL",
            "echo; echo 'logout'; /usr/bin/printf 'LATE=1\\0'",
        );
        let vars = read(&shell, GENEROUS, MAX_OUTPUT_BYTES).unwrap();
        assert_eq!(value(&vars, "REAL"), Some("yes".into()));
        assert_eq!(value(&vars, "FAKE"), None);
        assert_eq!(value(&vars, "LATE"), None);
    }

    #[test]
    fn a_slow_profile_is_stopped_at_the_timeout_with_its_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let shell = stand_in(
            dir.path(),
            "slow",
            &format!("/bin/sleep 600 &\necho $! > '{}'\nwait", pid_file.display()),
            "",
        );
        let timeout = Duration::from_secs(1);
        let started = Instant::now();
        assert_eq!(
            read(&shell, timeout, MAX_OUTPUT_BYTES),
            Err(Failure::TimedOut(timeout))
        );
        assert!(started.elapsed() < GENEROUS);
        // The `sleep` the profile started is in the shell's process group and went with it.
        let pid = std::fs::read_to_string(&pid_file)
            .expect("the stand-in shell did not start its child within the timeout");
        let deadline = Instant::now() + GENEROUS;
        while is_running(pid.trim()) {
            assert!(
                Instant::now() < deadline,
                "the shell's child was left running"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_failing_profile_yields_no_environment() {
        let dir = tempfile::tempdir().unwrap();
        let shell = stand_in(dir.path(), "failing", "echo 'syntax error' >&2; exit 3", "");
        assert_eq!(
            read(&shell, GENEROUS, MAX_OUTPUT_BYTES),
            Err(Failure::NoEnvironment)
        );
        // A profile that replaces the shell with something else, as an `exec tmux` would.
        let replaced = stand_in(dir.path(), "replaced", "exec /usr/bin/true", "");
        assert_eq!(
            read(&replaced, GENEROUS, MAX_OUTPUT_BYTES),
            Err(Failure::NoEnvironment)
        );
    }

    #[test]
    fn a_missing_shell_is_reported_as_not_started() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-such-shell");
        // `ENOENT`, as the operating system words it.
        assert_eq!(
            read(&missing, GENEROUS, MAX_OUTPUT_BYTES),
            Err(Failure::Start(
                std::io::Error::from_raw_os_error(2).to_string()
            ))
        );
    }

    #[test]
    fn oversized_output_is_cut_off() {
        let dir = tempfile::tempdir().unwrap();
        // Endless output: only the size cap can end this before the timeout.
        let shell = stand_in(
            dir.path(),
            "oversized",
            "while :; do echo 0123456789012345678901234567890123456789; done",
            "",
        );
        assert_eq!(read(&shell, GENEROUS, 64 * 1024), Err(Failure::TooLarge));
        // An environment larger than the cap is refused as well.
        let big = stand_in(
            dir.path(),
            "big",
            // Below Linux's limit of 128 KiB for one variable.
            "BIG=$(/usr/bin/head -c 100000 /dev/zero | /usr/bin/tr '\\0' x); export BIG",
            "",
        );
        assert_eq!(read(&big, GENEROUS, 64 * 1024), Err(Failure::TooLarge));
        assert!(read(&big, GENEROUS, MAX_OUTPUT_BYTES).is_ok());
    }

    #[test]
    fn a_program_left_running_by_the_profile_does_not_delay_the_answer() {
        let dir = tempfile::tempdir().unwrap();
        // The background `sleep` inherits the shell's output and keeps the pipe open.
        let pid_file = dir.path().join("pid");
        let shell = stand_in(
            dir.path(),
            "lingering",
            &format!("/bin/sleep 600 &\necho $! > '{}'", pid_file.display()),
            "",
        );
        let started = Instant::now();
        let vars = read(&shell, Duration::from_secs(120), MAX_OUTPUT_BYTES).unwrap();
        assert!(value(&vars, "PATH").is_some());
        assert!(started.elapsed() < GENEROUS);
        // Whether it is still there depends on how fast the shell ended; either way it is not
        // left behind by this test.
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let _ = Command::new("/bin/kill")
            .arg(pid.trim())
            .stderr(Stdio::null())
            .status();
    }

    #[test]
    fn shell_comes_from_the_environment_when_it_is_an_absolute_path() {
        assert_eq!(
            login_shell(Some("/opt/homebrew/bin/fish".into())),
            PathBuf::from("/opt/homebrew/bin/fish")
        );
        let default = login_shell(None);
        assert!(default.is_absolute());
        assert_eq!(login_shell(Some("zsh".into())), default);
        assert_eq!(login_shell(Some("".into())), default);
    }

    #[test]
    fn shells_are_started_as_interactive_login_shells() {
        assert_eq!(shell_arguments(Path::new("/bin/zsh")), ["-l", "-i", "-c"]);
        assert_eq!(
            shell_arguments(Path::new("/usr/bin/fish")),
            ["-l", "-i", "-c"]
        );
        assert_eq!(shell_arguments(Path::new("/bin/tcsh")), ["-i", "-c"]);
    }

    #[test]
    fn the_restart_keeps_the_arguments_and_adds_the_adopted_variables() {
        let args = ["GlintDiff", "--repo", "/src/my repo"].map(OsString::from);
        let reported = vec![
            (OsString::from("PATH"), OsString::from("/shell/bin")),
            (OsString::from("SHLVL"), OsString::from("1")),
        ];
        let command = restart_command(
            Path::new("/Applications/GlintDiff.app/Contents/MacOS/glintdiff-gui"),
            args.into_iter(),
            reported,
        );
        assert_eq!(
            command.get_program(),
            "/Applications/GlintDiff.app/Contents/MacOS/glintdiff-gui"
        );
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["--repo", "/src/my repo"]
        );
        // Only additions: the rest of the current environment is inherited as it is.
        let envs: Vec<_> = command.get_envs().collect();
        assert_eq!(
            envs,
            [
                (
                    std::ffi::OsStr::new(SWITCH),
                    Some(std::ffi::OsStr::new(ADOPTED))
                ),
                (
                    std::ffi::OsStr::new("PATH"),
                    Some(std::ffi::OsStr::new("/shell/bin"))
                ),
            ]
        );
    }
}
