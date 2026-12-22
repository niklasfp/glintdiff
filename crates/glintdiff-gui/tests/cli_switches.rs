//! Runs the real `glintdiff-gui` binary to check the command-line switches it shares with
//! `glintdiff`. Every invocation here exits or serves MCP before a window would open.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use glintdiff_core::config::McpServerConfig;
use glintdiff_core::mcp_client::McpClient;

const BIN: &str = env!("CARGO_BIN_EXE_glintdiff-gui");

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .output()
        .expect("git");
    assert!(out.status.success());
}

/// A branch with two commits after `main`: the first changes `lib.rs`, the second adds `other.rs`.
fn two_commit_branch() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-b", "main"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "init"]);
    git(dir.path(), &["checkout", "-b", "feat/switches"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() -> i32 { 2 }\n").unwrap();
    git(dir.path(), &["commit", "-am", "return 2"]);
    std::fs::write(dir.path().join("other.rs"), "pub fn w() {}\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "add other"]);
    dir
}

/// The review `glintdiff-gui <switches> --mcp` serves, as its `get_review_summary` tool reports it.
fn review_summary(switches: &[&str]) -> serde_json::Value {
    let mut args: Vec<String> = switches.iter().map(ToString::to_string).collect();
    args.push("--mcp".into());
    // The repository under review, which the server is started outside of.
    let repo = switches
        .iter()
        .position(|switch| *switch == "--repo")
        .map(|at| switches[at + 1])
        .expect("every case names its repository");
    let mut client = McpClient::connect(
        &McpServerConfig::Stdio {
            command: BIN.to_string(),
            args,
            env: BTreeMap::new(),
        },
        std::path::Path::new(repo),
    )
    .expect("McpClient connects to glintdiff-gui --mcp");
    client
        .call_tool("get_review_summary", serde_json::json!({}))
        .unwrap()
        .parse_json_value()
        .unwrap()
}

#[test]
fn commit_mode_opens_the_single_commit_review() {
    let dir = two_commit_branch();
    let repo = dir.path().to_str().unwrap();

    let branch = review_summary(&["--repo", repo]);
    assert_eq!(branch["target"], "Branch + Working Tree");
    assert_eq!(branch["total_files"], 2);

    // The same review `glintdiff --mode commit --commit HEAD~1` opens: only that commit's change.
    for switches in [
        &["--repo", repo, "--mode", "commit", "--commit", "HEAD~1"][..],
        &["--commit=HEAD~1", "--mode=commit", "--repo", repo],
    ] {
        let commit = review_summary(switches);
        assert_eq!(commit["target"], "Commit HEAD~1", "{switches:?}");
        assert_eq!(commit["total_files"], 1, "{switches:?}");
        assert_eq!(commit["files"][0]["path"], "lib.rs", "{switches:?}");
    }
}

#[test]
fn invalid_shared_switches_are_usage_errors() {
    // Every case carries `--mcp`: if one were accepted after all, the app would serve MCP on an
    // empty stdin and exit at once, failing the test instead of opening a window.
    for (args, message) in [
        (
            vec!["--mode", "bogus", "--mcp"],
            "error: invalid value 'bogus' for '--mode <MODE>'",
        ),
        (
            vec!["--mcp", "--mode"],
            "error: a value is required for '--mode <MODE>' but none was supplied",
        ),
        (
            vec!["--commit", "HEAD~1", "--mcp"],
            "error: '--commit <REV>' requires '--mode commit'",
        ),
        (
            vec!["--mode", "commit", "--mcp"],
            "error: '--mode commit' requires '--commit <REV>'",
        ),
    ] {
        let out = Command::new(BIN).args(&args).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.contains(message), "{args:?}: {stderr}");
        assert!(
            stderr.contains("For more information, try '--help'."),
            "{args:?}: {stderr}"
        );
        assert!(out.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn help_lists_the_shared_switches_and_version_names_the_app() {
    let out = Command::new(BIN).arg("--help").output().unwrap();
    assert!(out.status.success());
    let help = String::from_utf8(out.stdout).unwrap();
    for needle in [
        "--repo <PATH>",
        "--base <REF>",
        "--mode <MODE>",
        "--commit <REV>",
        "--theme <THEME>",
        "- since-last-review:",
        "--mcp",
        "Headless tooling (passed to Rune, only in a build with its `tooling` feature):",
    ] {
        assert!(help.contains(needle), "{needle:?} missing from:\n{help}");
    }

    let out = Command::new(BIN).arg("--version").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("glintdiff-gui {}\n", glintdiff_core::app_version_with_sha())
    );
}

/// What an installed build asks a staged one before it replaces itself. The answer is compared
/// word for word, and it names the channel where `--version` otherwise names the commit.
#[test]
fn the_updaters_version_probe_is_answered_with_the_channel() {
    let out = Command::new(BIN)
        .arg("--version")
        .env("RUNE_STAGE_WARM", "1")
        .output()
        .unwrap();
    assert!(out.status.success());
    let version = glintdiff_core::APP_VERSION;
    let channel = if glintdiff_core::updates::is_prerelease(version) {
        "beta"
    } else {
        "stable"
    };
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("glintdiff-gui {version} ({channel})\n")
    );
}

/// The same probe as the Linux updater runs it, held to the exact answer a release build needs.
#[cfg(target_os = "linux")]
#[test]
fn the_linux_updater_accepts_this_binary_as_a_staged_release() {
    use glintdiff_core::config::UpdateChannel;
    use glintdiff_gui::updates_ui::{build_linux_config, build_updater_config};

    let version = glintdiff_core::APP_VERSION;
    let channel = if glintdiff_core::updates::is_prerelease(version) {
        UpdateChannel::Prerelease
    } else {
        UpdateChannel::Stable
    };
    let config = build_linux_config(&build_updater_config(channel, false, None));
    let dir = tempfile::tempdir().unwrap();
    let probe = |version: &str| {
        rune_update::linux::appimage::probe_binary_version(
            Path::new(BIN),
            dir.path(),
            &config,
            version,
            false,
        )
    };
    probe(version).unwrap();
    assert!(probe("99.0.0").is_err());
}

/// Writes `body` to `dir/name` as an executable program, and returns its path.
///
/// The body goes to a temporary file that is never run, and a child process copies it into
/// place, so this process never holds a descriptor open for writing on the path that is run.
#[cfg(unix)]
fn write_executable(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join(name);
    let temporary = dir.join(format!(".{name}.tmp"));
    std::fs::write(&temporary, body).unwrap();
    let copied = Command::new("/bin/cp")
        .arg(&temporary)
        .arg(&path)
        .status()
        .unwrap();
    assert!(
        copied.success(),
        "copying {} failed: {copied}",
        temporary.display()
    );
    std::fs::remove_file(&temporary).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Only a start that opens a window asks the login shell for its environment. Everything here
/// stops before a window, with no terminal behind it: the case in which a window start does
/// ask. `$SHELL` is a stand-in that leaves a file behind when it is run.
#[cfg(unix)]
#[test]
fn starts_that_open_no_window_never_run_the_login_shell() {
    use std::process::Stdio;

    let dir = tempfile::tempdir().unwrap();
    let ran = dir.path().join("shell-was-run");
    let shell = write_executable(
        dir.path(),
        "shell",
        &format!("#!/bin/sh\necho ran > '{}'\n", ran.display()),
    );
    let repo = dir.path().to_str().unwrap();

    // The way a desktop session starts the app: no terminal on any standard stream, no `TERM`.
    let run = |args: &[&str]| {
        Command::new(BIN)
            .args(args)
            .env("SHELL", &shell)
            .env_remove("TERM")
            .env_remove(glintdiff_gui::login_env::SWITCH)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap()
    };

    let version = run(&["--version"]);
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("glintdiff-gui "));
    assert!(run(&["--help"]).status.success());
    assert_eq!(run(&["--mode", "nonsense"]).status.code(), Some(2));
    // The MCP server: it reads the end of its input and stops.
    assert!(run(&["--repo", repo, "--mcp"]).stdout.is_empty());
    // A headless request. This one gets as far as the check that leaves it alone; what it
    // prints is not this test's business.
    run(&["--repo", repo, "--list-scenes"]);

    assert!(
        !ran.exists(),
        "a start without a window ran the login shell"
    );
}
