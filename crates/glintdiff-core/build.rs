use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=GLINTDIFF_GIT_SHA");
    println!("cargo:rerun-if-env-changed=GLINTDIFF_VERSION");
    for input in git_head_inputs(Path::new("../..")) {
        println!("cargo:rerun-if-changed={}", input.display());
    }

    let sha = std::env::var("GLINTDIFF_GIT_SHA")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(git_short_sha)
        .unwrap_or_else(|| "dev".to_string());

    println!("cargo:rustc-env=GLINTDIFF_GIT_SHA={sha}");
}

/// The files and directories that change when the commit `HEAD` names changes, for the checkout
/// at `root`: `HEAD` itself, the branch it points to, and `packed-refs`.
///
/// Only paths that exist are returned, because cargo reruns the build script on every build
/// while a watched path is missing. Without a git directory (a source tarball) nothing is
/// watched.
pub fn git_head_inputs(root: &Path) -> Vec<PathBuf> {
    let Some(git_dir) = git_dir(root) else {
        return Vec::new();
    };
    let head = git_dir.join("HEAD");
    let mut inputs = vec![head.clone()];

    let head_content = std::fs::read_to_string(&head).unwrap_or_default();
    // A detached `HEAD` holds the commit itself; otherwise it names a branch.
    if let Some(branch) = head_content.trim().strip_prefix("ref: ") {
        // Branches belong to the repository, which a linked worktree shares with its main
        // checkout.
        let common_dir = std::fs::read_to_string(git_dir.join("commondir"))
            .map(|relative| git_dir.join(relative.trim()))
            .unwrap_or_else(|_| git_dir.clone());

        // A packed branch has no file of its own until it next moves, and then git creates
        // one: the nearest existing directory above it shows that.
        let mut branch_input = common_dir.join(branch);
        while !branch_input.exists() && branch_input.pop() && branch_input != common_dir {}
        if branch_input != common_dir {
            inputs.push(branch_input);
        }
        inputs.push(common_dir.join("packed-refs"));
    }

    inputs.retain(|input| input.exists());
    inputs
}

/// The git directory of the checkout at `root`: `.git` itself, or for a linked worktree the
/// directory its `.git` file points to.
fn git_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let pointer = std::fs::read_to_string(&dot_git).ok()?;
    let target = pointer.trim().strip_prefix("gitdir: ")?;
    Some(root.join(target))
}

fn git_short_sha() -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if sha.is_empty() { None } else { Some(sha) }
}
