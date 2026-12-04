//! The build script embeds the short commit SHA, so it has to run again when `HEAD` moves and
//! must not run again when nothing moved. These tests lay out git directories by hand and check
//! what the script asks cargo to watch.

use std::fs;
use std::path::{Path, PathBuf};

/// The build script itself; its `main` is not used here.
#[allow(dead_code)]
#[path = "../build.rs"]
mod build_script;

use build_script::git_head_inputs;

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// A checkout at `root` on `branch`, with the branch stored as its own file.
fn checkout_on(root: &Path, branch: &str) {
    write(
        &root.join(".git/HEAD"),
        &format!("ref: refs/heads/{branch}\n"),
    );
    write(&root.join(".git/refs/heads").join(branch), "0123abc\n");
}

fn assert_inputs(root: &Path, expected: &[PathBuf]) {
    let inputs = git_head_inputs(root);
    assert_eq!(inputs, expected);
    // Cargo reruns the script on every build while a watched path is missing.
    for input in &inputs {
        assert!(input.exists(), "{} does not exist", input.display());
    }
}

#[test]
fn a_checkout_watches_head_and_its_branch() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    checkout_on(root, "main");
    assert_inputs(
        root,
        &[root.join(".git/HEAD"), root.join(".git/refs/heads/main")],
    );

    // A commit on the branch rewrites the branch file; `packed-refs` is watched once it exists.
    write(&root.join(".git/packed-refs"), "# pack-refs\n");
    assert_inputs(
        root,
        &[
            root.join(".git/HEAD"),
            root.join(".git/refs/heads/main"),
            root.join(".git/packed-refs"),
        ],
    );
}

#[test]
fn a_packed_branch_watches_the_directory_its_file_will_appear_in() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join(".git/HEAD"), "ref: refs/heads/feat/topic\n");
    write(
        &root.join(".git/packed-refs"),
        "0123abc refs/heads/feat/topic\n",
    );
    fs::create_dir_all(root.join(".git/refs/heads")).unwrap();

    // The next commit creates `refs/heads/feat/topic`, which changes `refs/heads`.
    assert_inputs(
        root,
        &[
            root.join(".git/HEAD"),
            root.join(".git/refs/heads"),
            root.join(".git/packed-refs"),
        ],
    );
}

#[test]
fn a_linked_worktree_watches_its_own_head_and_the_shared_branch() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("main");
    checkout_on(&main, "main");
    write(&main.join(".git/refs/heads/feat/topic"), "0123abc\n");

    // A linked worktree has a `.git` file pointing at its own directory inside the main
    // checkout's git directory; branches stay in the shared one.
    let worktree = dir.path().join("worktree");
    let worktree_git_dir = main.join(".git/worktrees/worktree");
    write(
        &worktree.join(".git"),
        &format!("gitdir: {}\n", worktree_git_dir.display()),
    );
    write(
        &worktree_git_dir.join("HEAD"),
        "ref: refs/heads/feat/topic\n",
    );
    write(&worktree_git_dir.join("commondir"), "../..\n");

    assert_inputs(
        &worktree,
        &[
            worktree_git_dir.join("HEAD"),
            worktree_git_dir.join("../../refs/heads/feat/topic"),
        ],
    );
}

#[test]
fn a_detached_head_watches_head_only() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    checkout_on(root, "main");
    write(
        &root.join(".git/HEAD"),
        "0123abc0123abc0123abc0123abc0123abc0123a\n",
    );
    assert_inputs(root, &[root.join(".git/HEAD")]);
}

#[test]
fn a_source_tree_without_git_watches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    assert_inputs(dir.path(), &[]);
}
