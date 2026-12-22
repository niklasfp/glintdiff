//! The crash guard's panic hook, end to end: a child process (this test binary, run again with
//! one test selected) installs the guard and panics, and the parent reads what it left.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use glintdiff_core::crash;

const CHILD_ENV: &str = "GLINTDIFF_CRASH_HOOK_CHILD";
const DIR_ENV: &str = "GLINTDIFF_CRASH_HOOK_DIR";
const CAUGHT_ENV: &str = "GLINTDIFF_CRASH_HOOK_CAUGHT";

/// The scratch repository: beside the scratch home directory, outside it.
fn repository_of(home: &Path) -> PathBuf {
    home.parent()
        .and_then(Path::parent)
        .unwrap_or(home)
        .join("work")
        .join("example-app")
}

fn restore() {
    let _ = std::io::stderr().write_all(b"TERMINAL-RESTORED\n");
}

/// Runs only as the child.
#[test]
fn child_installs_the_guard_and_panics() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    let dir = PathBuf::from(std::env::var_os(DIR_ENV).unwrap());
    let home = dirs::home_dir().unwrap_or_default();
    // Not passed in a variable: its path would then be redacted as that variable's value.
    let repo = repository_of(&home);
    crash::install("glintdiff-test", Some(dir), Some(restore));
    crash::note_repository(&repo);
    let token = std::env::var("GLINTDIFF_TEST_TOKEN").unwrap_or_default();
    panic!(
        "could not read {}/src/lib.rs under {} with {token}",
        repo.display(),
        home.display()
    );
}

/// Runs only as the child: panics that are caught, as a guarded highlighter's are, then ends
/// normally or not.
#[test]
fn child_catches_panics() {
    let Some(mode) = std::env::var_os(CAUGHT_ENV) else {
        return;
    };
    let dir = PathBuf::from(std::env::var_os(DIR_ENV).unwrap());
    crash::install("glintdiff-test", Some(dir), None);
    let catch = |message: &'static str| {
        assert!(std::panic::catch_unwind(|| panic!("{message}")).is_err());
    };
    if mode == "shown-to-the-user" {
        assert!(!crash::keep_report_of_caught_panic(), "nothing panicked");
        catch("shown");
        // A panic of another thread is not the one this thread caught.
        assert!(std::thread::spawn(|| panic!("elsewhere")).join().is_err());
        assert!(crash::keep_report_of_caught_panic());
        assert!(
            !crash::keep_report_of_caught_panic(),
            "asked once per panic"
        );
    }
    if mode == "shown-after-the-cap" {
        catch("first");
        catch("second");
        catch("shown");
        assert!(!crash::keep_report_of_caught_panic(), "it left no report");
    }
    for _ in 0..5 {
        catch("caught");
    }
    if mode != "crash" {
        crash::discard_reports_of_this_run();
    }
}

fn run_child(home: &Path, dir: &Path) -> std::process::Output {
    Command::new(std::env::current_exe().unwrap())
        .args([
            "child_installs_the_guard_and_panics",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_ENV, "1")
        .env(DIR_ENV, dir)
        .env("HOME", home)
        .env("USER", "alexsample")
        .env("GLINTDIFF_TEST_TOKEN", "tok_0123456789abcdef")
        .env_remove("RUST_BACKTRACE")
        .output()
        .unwrap()
}

#[test]
fn a_panic_leaves_a_redacted_report_and_the_default_message() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home").join("alexsample");
    let repo = repository_of(&home);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    let dir = home
        .join(".local")
        .join("state")
        .join("glintdiff")
        .join("crashes");

    let out = run_child(&home, &dir);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    // The terminal is given back first, then the default hook speaks, then the report is named.
    let restored = stderr.find("TERMINAL-RESTORED").expect(&stderr);
    let default = stderr.find("panicked at").expect(&stderr);
    let saved = stderr
        .find("glintdiff-test: a crash report was saved to")
        .expect(&stderr);
    assert!(restored < default && default < saved, "{stderr}");

    let unread = crash::unread_reports(&dir, "glintdiff-test");
    let report = unread.newest.expect("a report").text;
    assert!(
        report.starts_with("GlintDiff crash report\n\nApp: glintdiff-test "),
        "{report}"
    );
    assert!(report.contains(&format!(
        "System: {} {}",
        std::env::consts::OS,
        std::env::consts::ARCH
    )));
    assert!(report.contains("crash_hook.rs:"), "{report}");
    assert!(
        report.contains("Message:\ncould not read <repo>/src/lib.rs under "),
        "{report}"
    );
    assert!(report.contains("Backtrace:\n"));
    // A backtrace is taken without `RUST_BACKTRACE`.
    assert!(
        report.contains("child_installs_the_guard_and_panics"),
        "{report}"
    );
    for secret in ["tok_0123456789abcdef", "alexsample", "example-app"] {
        assert!(!report.contains(secret), "{secret} in {report}");
    }
    assert!(!report.contains(&*repo.to_string_lossy()));
    #[cfg(unix)]
    {
        assert!(!report.contains(&*home.to_string_lossy()));
        assert!(
            report.contains("under ~ with <env:GLINTDIFF_TEST_TOKEN>"),
            "{report}"
        );
    }
}

#[test]
fn caught_panics_write_at_most_two_reports_and_a_normal_exit_keeps_only_one_that_was_shown() {
    let scratch = tempfile::tempdir().unwrap();
    for (mode, expected) in [
        ("crash", 2),
        ("normal-exit", 0),
        ("shown-to-the-user", 1),
        ("shown-after-the-cap", 0),
    ] {
        let dir = scratch.path().join(mode);
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "child_catches_panics",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CAUGHT_ENV, mode)
            .env(DIR_ENV, &dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let unread = crash::unread_reports(&dir, "glintdiff-test");
        assert_eq!(unread.paths().len(), expected, "{mode}");
        if mode == "shown-to-the-user" {
            let report = unread.newest.expect("a report").text;
            assert!(report.contains("Message:\nshown\n"), "{report}");
        }
    }
}
