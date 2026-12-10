//! Helpers for tests that write a program and then run it.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

/// Writes `body` to `dir/name` as an executable program, and returns its path.
///
/// The body is written to a temporary file that is never run, and the final program is copied
/// there by a child process, so this process never holds a descriptor open for writing on the
/// path a test runs.
pub(crate) fn write_executable(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    let temporary = dir.join(format!(".{name}.tmp"));
    std::fs::write(&temporary, body).unwrap();
    let copied = std::process::Command::new("/bin/cp")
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
    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&path, permissions).unwrap();
    path
}
