//! The change list of every diff target on one repository that has each kind of change in it:
//! which rows there are, and their stats and hashes.
//!
//! The expected rows were recorded from the listing as it was when it read and diffed every
//! file while listing. `net_diff_hash` keys stored review state (a reviewed file is stale when
//! its hash differs) and hunk hashes key reviewed hunks, so neither may change for the same
//! contents: a reviewer's work would silently turn stale.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use glintdiff_core::assistant::tools::ReviewTools;
use glintdiff_core::classify::{TriageBucket, classify_path};
use glintdiff_core::diff::{DiffOptions, compute_diff_stats};
use glintdiff_core::export::{ExportFormat, ExportOptions, render_export};
use glintdiff_core::git::{DiffTarget, FileChangeKind, FileChangeStat, FileStats};
use glintdiff_core::providers::ExternalReviewContext;
use glintdiff_core::store::{DerivedStatus, ReviewStatus};
use glintdiff_core::{ReviewWorkspace, ReviewedFileEntry};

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
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn write(repo: &Path, path: &str, content: impl AsRef<[u8]>) {
    let full = repo.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(full, content).unwrap();
}

/// A source file of `lines` numbered lines; `edit` replaces the lines it names.
fn source(name: &str, lines: usize, edit: &[usize]) -> String {
    (0..lines)
        .map(|i| {
            if edit.contains(&i) {
                format!("let {name}_{i} = changed({i});\n")
            } else {
                format!("let {name}_{i} = original({i});\n")
            }
        })
        .collect()
}

fn binary(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) & 0xfe)
        .enumerate()
        .map(|(i, b)| if i % 7 == 0 { 0 } else { b })
        .collect()
}

/// Lines of text adding up to a little over the 2 MiB load cap.
fn oversize(marker: &str) -> String {
    let line = format!("{marker} 0123456789 0123456789 0123456789 0123456789 0123456789\n");
    line.repeat(2 * 1024 * 1024 / line.len() + 64)
}

/// `main` with a base commit, `feat` with one commit of every kind of committed change, and a
/// working tree with every kind of uncommitted change on top.
fn build_repo(repo: &Path) {
    git(repo, &["init", "-b", "main"]);
    // What is on disk is what the test wrote, on every platform.
    git(repo, &["config", "core.autocrlf", "false"]);

    write(repo, "src/keep.rs", source("keep", 12, &[]));
    write(repo, "src/keep2.rs", source("keep2", 12, &[]));
    write(repo, "src/modified.rs", source("modified", 40, &[]));
    write(repo, "src/deleted.rs", source("deleted", 9, &[]));
    write(repo, "src/renamed_old.rs", source("renamed", 14, &[]));
    write(repo, "src/moved_edit_old.rs", source("moved", 30, &[]));
    write(repo, "src/reverted.rs", source("reverted", 10, &[]));
    write(repo, "src/wt_deleted.rs", source("wt_deleted", 6, &[]));
    write(repo, "src/wt_renamed_old.rs", source("wt_renamed", 11, &[]));
    write(repo, "src/wt_moved_old.rs", source("wt_moved", 24, &[]));
    write(repo, "assets/logo.bin", binary(3, 900));
    write(repo, "assets/removed.bin", binary(5, 300));
    write(repo, "big/huge.txt", oversize("base"));
    write(repo, "crlf.txt", "one\r\ntwo\r\nthree\r\nfour\r\n");
    write(repo, "script.sh", "#!/bin/sh\necho hi\n");
    write(repo, "dup_a.txt", "the same text\nin both files\n");
    write(repo, "dup_b.txt", "the same text\nin both files\n");
    write(
        repo,
        "notes/blank lines.md",
        "# Title\n\n\ntext\n\n\n\nmore\n",
    );
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "base"]);

    git(repo, &["checkout", "-b", "feat"]);
    write(repo, "src/modified.rs", source("modified", 40, &[3, 4, 30]));
    std::fs::remove_file(repo.join("src/deleted.rs")).unwrap();
    git(repo, &["mv", "src/renamed_old.rs", "src/renamed_new.rs"]);
    git(
        repo,
        &["mv", "src/moved_edit_old.rs", "src/moved_edit_new.rs"],
    );
    write(repo, "src/moved_edit_new.rs", source("moved", 30, &[7, 21]));
    write(repo, "src/reverted.rs", source("reverted", 10, &[2]));
    write(repo, "src/added.rs", source("added", 8, &[]));
    write(repo, "empty.txt", "");
    write(repo, "assets/logo.bin", binary(9, 1100));
    std::fs::remove_file(repo.join("assets/removed.bin")).unwrap();
    write(repo, "big/huge.txt", oversize("feat"));
    write(repo, "crlf.txt", "one\r\n2\r\nthree\r\nfour\r\nfive\r\n");
    std::fs::remove_file(repo.join("dup_a.txt")).unwrap();
    std::fs::remove_file(repo.join("dup_b.txt")).unwrap();
    write(repo, "dup_c.txt", "the same text\nin both files\n");
    write(
        repo,
        "notes/blank lines.md",
        "# Title\n\n\ntext\n\nadded\n\nmore\n\n",
    );
    git(repo, &["add", "-A"]);
    git(repo, &["update-index", "--chmod=+x", "script.sh"]);
    git(repo, &["commit", "-m", "feature work"]);

    // Uncommitted work on top.
    write(
        repo,
        "src/modified.rs",
        source("modified", 40, &[3, 4, 30, 35]),
    );
    write(repo, "src/keep2.rs", source("keep2", 12, &[11]));
    write(repo, "src/reverted.rs", source("reverted", 10, &[]));
    std::fs::remove_file(repo.join("src/wt_deleted.rs")).unwrap();
    git(
        repo,
        &["mv", "src/wt_renamed_old.rs", "src/wt_renamed_new.rs"],
    );
    std::fs::remove_file(repo.join("src/wt_moved_old.rs")).unwrap();
    write(repo, "src/wt_moved_new.rs", source("wt_moved", 24, &[5]));
    write(repo, "src/staged.rs", source("staged", 5, &[]));
    git(repo, &["add", "src/staged.rs"]);
    write(repo, "src/untracked.rs", source("untracked", 4, &[]));
    write(repo, "assets/new.bin", binary(1, 64));
}

fn kind(stat: &FileChangeStat) -> String {
    match &stat.kind {
        FileChangeKind::Added => "added".into(),
        FileChangeKind::Modified => "modified".into(),
        FileChangeKind::Deleted => "deleted".into(),
        FileChangeKind::Renamed { from, similarity } => format!("renamed({from},{similarity})"),
        FileChangeKind::Copied { from } => format!("copied({from})"),
        FileChangeKind::TypeChanged => "type".into(),
        #[allow(unreachable_patterns)]
        other => format!("{other:?}"),
    }
}

fn render(rows: &[FileChangeStat]) -> String {
    rows.iter()
        .map(|s| {
            format!(
                "{} | {} | {} | +{} -{} | bin={} trunc={} untracked={} | {} -> {} | {}\n",
                s.path,
                s.old_path.as_deref().unwrap_or("-"),
                kind(s),
                s.additions,
                s.deletions,
                s.is_binary,
                s.truncated,
                s.is_untracked,
                s.old_size,
                s.new_size,
                s.net_diff_hash,
            )
        })
        .collect()
}

fn listed(repo: &Path, target: DiffTarget) -> String {
    let ws = ReviewWorkspace::open(repo, Some("main"), target).unwrap();
    let (entries, _) = ws.load_file_entries().unwrap();
    let rows: Vec<FileChangeStat> = entries.into_iter().map(|e| e.stat).collect();
    render(&rows)
}

fn assert_rows(name: &str, actual: &str, expected: &str) {
    assert!(
        actual == expected,
        "{name}: the change list differs from the recorded one.\n--- actual\n{actual}--- expected\n{expected}"
    );
}

const BRANCH_AND_WORKING_TREE: &str = "\
assets/logo.bin | - | modified | +0 -0 | bin=true trunc=false untracked=false | 900 -> 1100 | 1066ff2805af87c80483d67a36f59532dbeb19cbcb4b72498fa0aa82e158511a
assets/new.bin | - | added | +0 -0 | bin=true trunc=false untracked=true | 0 -> 64 | 982687b6eb8484004b96cbb16eb4e4e8feca0447acb18546036955f5b8f6ac30
assets/removed.bin | - | deleted | +0 -0 | bin=true trunc=false untracked=false | 300 -> 0 | ecb514201a50362e5ff7b09a83aa80d82655ae5a9fc43cba4795bc206950113f
big/huge.txt | - | modified | +0 -0 | bin=false trunc=true untracked=false | 2100960 -> 2100960 | 5d8186c044df96f4f7aca7b3171697bdb79225a23a951e6092ef4cbfbcd99b12
crlf.txt | - | modified | +2 -1 | bin=false trunc=false untracked=false | 23 -> 27 | 5a1d3f802b6fba81b7c14f9abdad56f14a13aaac76316d5d78cd204d2fd394d3
dup_a.txt | - | deleted | +0 -2 | bin=false trunc=false untracked=false | 28 -> 0 | 1289fa6ae9320f02a2c4980f205fcc5f4c62ac1e3449d794442a61606c3dc412
dup_c.txt | dup_b.txt | renamed(dup_b.txt,100) | +0 -0 | bin=false trunc=false untracked=false | 28 -> 28 | e3e79c859a38c0d0ce0be7b2f0e70a39515284ea8ca276d9c153c523d824e4ff
empty.txt | - | added | +0 -0 | bin=false trunc=false untracked=false | 0 -> 0 | 362aeca82f1bf97b7ded1123a2f2f8a0e0c65ab4ae1aaf8dd12a6a53e032c35d
notes/blank lines.md | - | modified | +2 -1 | bin=false trunc=false untracked=false | 23 -> 29 | 10811719284589c76e5491d4e3de4eed2f22f1e5c78d12b2dda243f386209ce2
src/added.rs | - | added | +8 -0 | bin=false trunc=false untracked=false | 0 -> 216 | 3dbb5d7691db65eaba34f06d85c744667d95c2d513f47e18896a2fcf94856f4f
src/deleted.rs | - | deleted | +0 -9 | bin=false trunc=false untracked=false | 261 -> 0 | 27a5fcb7cea0a58d2d7af434292aae0ffbccd22b081abd29e744c2b9220b6864
src/keep2.rs | - | modified | +1 -1 | bin=false trunc=false untracked=false | 328 -> 327 | 2696120b4271a7720879947eafad96b51e5bf32a2ec7335c52277ada5241d30b
src/modified.rs | - | modified | +4 -4 | bin=false trunc=false untracked=false | 1260 -> 1256 | a0d827e5e83d5fcc3500659a3e9cb556c71fd0110ade569e359ab80cfeeeab5d
src/moved_edit_new.rs | src/moved_edit_old.rs | renamed(src/moved_edit_old.rs,87) | +2 -2 | bin=false trunc=false untracked=false | 850 -> 848 | 373c2a582181c01da316851b6324d1dd9f03c5a4ad9c0a3c01fb0cb99e7d37a2
src/renamed_new.rs | src/renamed_old.rs | renamed(src/renamed_old.rs,100) | +0 -0 | bin=false trunc=false untracked=false | 414 -> 414 | bacb4bc97a093c8e5983f8a38e5659d73d734d3c50ecf6a9d67f5ac3992e4e8d
src/staged.rs | - | added | +5 -0 | bin=false trunc=false untracked=false | 0 -> 140 | 40ef92f6c9ec87f2682a314fed8b4620807c91608699c5461c9cb7edebc98945
src/untracked.rs | - | added | +4 -0 | bin=false trunc=false untracked=true | 0 -> 124 | f93b7242cff643e2aab7f78c78b62b02842477f44951e5e23cc438996de6f1c5
src/wt_deleted.rs | - | deleted | +0 -6 | bin=false trunc=false untracked=false | 192 -> 0 | a07de6695f5baf207676893ccf0e3da9a444af370d094e198718c5f362095b4d
src/wt_moved_new.rs | src/wt_moved_old.rs | renamed(src/wt_moved_old.rs,92) | +1 -1 | bin=false trunc=false untracked=true | 748 -> 747 | a49528c4c15523f967481541a39ef816f037ed053bfbf3fa2cd3ea7add25db6a
src/wt_renamed_new.rs | src/wt_renamed_old.rs | renamed(src/wt_renamed_old.rs,100) | +0 -0 | bin=false trunc=false untracked=false | 354 -> 354 | ae1a6b1333d33de94ece7c9a959e58d75c7dc0407a7f476eea4be1a2a2b48a9e
";
const COMMITTED_ONLY: &str = "\
assets/logo.bin | - | modified | +0 -0 | bin=true trunc=false untracked=false | 900 -> 1100 | 1066ff2805af87c80483d67a36f59532dbeb19cbcb4b72498fa0aa82e158511a
assets/removed.bin | - | deleted | +0 -0 | bin=true trunc=false untracked=false | 300 -> 0 | ecb514201a50362e5ff7b09a83aa80d82655ae5a9fc43cba4795bc206950113f
big/huge.txt | - | modified | +0 -0 | bin=false trunc=true untracked=false | 2100960 -> 2100960 | 5d8186c044df96f4f7aca7b3171697bdb79225a23a951e6092ef4cbfbcd99b12
crlf.txt | - | modified | +2 -1 | bin=false trunc=false untracked=false | 23 -> 27 | 5a1d3f802b6fba81b7c14f9abdad56f14a13aaac76316d5d78cd204d2fd394d3
dup_b.txt | - | deleted | +0 -2 | bin=false trunc=false untracked=false | 28 -> 0 | 6a42d1b22e2f98fca19725ad670cc53f09d4df8fd4c2c059d61cc9c28a575c15
dup_c.txt | dup_a.txt | renamed(dup_a.txt,100) | +0 -0 | bin=false trunc=false untracked=false | 28 -> 28 | 377d71684027f4231e19b14103aa3a47d3d89b547f0269f64cee9c1b6e373a05
empty.txt | - | added | +0 -0 | bin=false trunc=false untracked=false | 0 -> 0 | 362aeca82f1bf97b7ded1123a2f2f8a0e0c65ab4ae1aaf8dd12a6a53e032c35d
notes/blank lines.md | - | modified | +2 -1 | bin=false trunc=false untracked=false | 23 -> 29 | 10811719284589c76e5491d4e3de4eed2f22f1e5c78d12b2dda243f386209ce2
script.sh | - | type | +0 -0 | bin=false trunc=false untracked=false | 18 -> 18 | d0d9dad00da652d09d8915312318d6e5841d7c5a5cdc2e0995d7fba973b1c49f
src/added.rs | - | added | +8 -0 | bin=false trunc=false untracked=false | 0 -> 216 | 3dbb5d7691db65eaba34f06d85c744667d95c2d513f47e18896a2fcf94856f4f
src/deleted.rs | - | deleted | +0 -9 | bin=false trunc=false untracked=false | 261 -> 0 | 27a5fcb7cea0a58d2d7af434292aae0ffbccd22b081abd29e744c2b9220b6864
src/modified.rs | - | modified | +3 -3 | bin=false trunc=false untracked=false | 1260 -> 1257 | 223d234c284700f0418664d411a18435d01ad2a829436e60e9e0da53a146b2c0
src/moved_edit_new.rs | src/moved_edit_old.rs | renamed(src/moved_edit_old.rs,80) | +2 -2 | bin=false trunc=false untracked=false | 850 -> 848 | 373c2a582181c01da316851b6324d1dd9f03c5a4ad9c0a3c01fb0cb99e7d37a2
src/renamed_new.rs | src/renamed_old.rs | renamed(src/renamed_old.rs,100) | +0 -0 | bin=false trunc=false untracked=false | 414 -> 414 | c733bdf93b48b457166226d9db4e3751e8ee7f9f0fd172b5d250e2266658915d
src/reverted.rs | - | modified | +1 -1 | bin=false trunc=false untracked=false | 300 -> 299 | ffb1b5b54c039315b0996d0d981a2fb044a15f4f10f277d7582c81b89dbf7f0f
";
const UNCOMMITTED_ONLY: &str = "\
assets/new.bin | - | added | +0 -0 | bin=true trunc=false untracked=true | 0 -> 64 | 982687b6eb8484004b96cbb16eb4e4e8feca0447acb18546036955f5b8f6ac30
src/keep2.rs | - | modified | +1 -1 | bin=false trunc=false untracked=false | 328 -> 327 | 2696120b4271a7720879947eafad96b51e5bf32a2ec7335c52277ada5241d30b
src/modified.rs | - | modified | +1 -1 | bin=false trunc=false untracked=false | 1257 -> 1256 | a9502397853958bd0b3cf2ec97d8fa3d178346f06ac6b13dcd47882305ba0ec8
src/reverted.rs | - | modified | +1 -1 | bin=false trunc=false untracked=false | 299 -> 300 | addae56ca5a335727069fcd14109d4a1635b0bf3bc97640ed337e71ac77d319b
src/staged.rs | - | added | +5 -0 | bin=false trunc=false untracked=false | 0 -> 140 | 40ef92f6c9ec87f2682a314fed8b4620807c91608699c5461c9cb7edebc98945
src/untracked.rs | - | added | +4 -0 | bin=false trunc=false untracked=true | 0 -> 124 | f93b7242cff643e2aab7f78c78b62b02842477f44951e5e23cc438996de6f1c5
src/wt_deleted.rs | - | deleted | +0 -6 | bin=false trunc=false untracked=false | 192 -> 0 | a07de6695f5baf207676893ccf0e3da9a444af370d094e198718c5f362095b4d
src/wt_moved_new.rs | src/wt_moved_old.rs | renamed(src/wt_moved_old.rs,92) | +1 -1 | bin=false trunc=false untracked=true | 748 -> 747 | a49528c4c15523f967481541a39ef816f037ed053bfbf3fa2cd3ea7add25db6a
src/wt_renamed_new.rs | src/wt_renamed_old.rs | renamed(src/wt_renamed_old.rs,100) | +0 -0 | bin=false trunc=false untracked=false | 354 -> 354 | ae1a6b1333d33de94ece7c9a959e58d75c7dc0407a7f476eea4be1a2a2b48a9e
";
const SINGLE_COMMIT: &str = "\
assets/logo.bin | - | modified | +0 -0 | bin=true trunc=false untracked=false | 900 -> 1100 | 1066ff2805af87c80483d67a36f59532dbeb19cbcb4b72498fa0aa82e158511a
assets/removed.bin | - | deleted | +0 -0 | bin=true trunc=false untracked=false | 300 -> 0 | ecb514201a50362e5ff7b09a83aa80d82655ae5a9fc43cba4795bc206950113f
big/huge.txt | - | modified | +0 -0 | bin=false trunc=true untracked=false | 2100960 -> 2100960 | 5d8186c044df96f4f7aca7b3171697bdb79225a23a951e6092ef4cbfbcd99b12
crlf.txt | - | modified | +2 -1 | bin=false trunc=false untracked=false | 23 -> 27 | 5a1d3f802b6fba81b7c14f9abdad56f14a13aaac76316d5d78cd204d2fd394d3
dup_b.txt | - | deleted | +0 -2 | bin=false trunc=false untracked=false | 28 -> 0 | 6a42d1b22e2f98fca19725ad670cc53f09d4df8fd4c2c059d61cc9c28a575c15
dup_c.txt | dup_a.txt | renamed(dup_a.txt,100) | +0 -0 | bin=false trunc=false untracked=false | 28 -> 28 | 377d71684027f4231e19b14103aa3a47d3d89b547f0269f64cee9c1b6e373a05
empty.txt | - | added | +0 -0 | bin=false trunc=false untracked=false | 0 -> 0 | 362aeca82f1bf97b7ded1123a2f2f8a0e0c65ab4ae1aaf8dd12a6a53e032c35d
notes/blank lines.md | - | modified | +2 -1 | bin=false trunc=false untracked=false | 23 -> 29 | 10811719284589c76e5491d4e3de4eed2f22f1e5c78d12b2dda243f386209ce2
script.sh | - | type | +0 -0 | bin=false trunc=false untracked=false | 18 -> 18 | d0d9dad00da652d09d8915312318d6e5841d7c5a5cdc2e0995d7fba973b1c49f
src/added.rs | - | added | +8 -0 | bin=false trunc=false untracked=false | 0 -> 216 | 3dbb5d7691db65eaba34f06d85c744667d95c2d513f47e18896a2fcf94856f4f
src/deleted.rs | - | deleted | +0 -9 | bin=false trunc=false untracked=false | 261 -> 0 | 27a5fcb7cea0a58d2d7af434292aae0ffbccd22b081abd29e744c2b9220b6864
src/modified.rs | - | modified | +3 -3 | bin=false trunc=false untracked=false | 1260 -> 1257 | 223d234c284700f0418664d411a18435d01ad2a829436e60e9e0da53a146b2c0
src/moved_edit_new.rs | src/moved_edit_old.rs | renamed(src/moved_edit_old.rs,80) | +2 -2 | bin=false trunc=false untracked=false | 850 -> 848 | 373c2a582181c01da316851b6324d1dd9f03c5a4ad9c0a3c01fb0cb99e7d37a2
src/renamed_new.rs | src/renamed_old.rs | renamed(src/renamed_old.rs,100) | +0 -0 | bin=false trunc=false untracked=false | 414 -> 414 | c733bdf93b48b457166226d9db4e3751e8ee7f9f0fd172b5d250e2266658915d
src/reverted.rs | - | modified | +1 -1 | bin=false trunc=false untracked=false | 300 -> 299 | ffb1b5b54c039315b0996d0d981a2fb044a15f4f10f277d7582c81b89dbf7f0f
";
const SINCE_LAST_REVIEW: &str = "\
assets/logo.bin | - | modified | +0 -0 | bin=true trunc=false untracked=false | 900 -> 1100 | 1066ff2805af87c80483d67a36f59532dbeb19cbcb4b72498fa0aa82e158511a
assets/new.bin | - | added | +0 -0 | bin=true trunc=false untracked=true | 0 -> 64 | 982687b6eb8484004b96cbb16eb4e4e8feca0447acb18546036955f5b8f6ac30
assets/removed.bin | - | deleted | +0 -0 | bin=true trunc=false untracked=false | 300 -> 0 | ecb514201a50362e5ff7b09a83aa80d82655ae5a9fc43cba4795bc206950113f
big/huge.txt | - | modified | +0 -0 | bin=false trunc=true untracked=false | 2100960 -> 2100960 | 5d8186c044df96f4f7aca7b3171697bdb79225a23a951e6092ef4cbfbcd99b12
crlf.txt | - | modified | +2 -1 | bin=false trunc=false untracked=false | 23 -> 27 | 5a1d3f802b6fba81b7c14f9abdad56f14a13aaac76316d5d78cd204d2fd394d3
dup_a.txt | - | deleted | +0 -2 | bin=false trunc=false untracked=false | 28 -> 0 | 1289fa6ae9320f02a2c4980f205fcc5f4c62ac1e3449d794442a61606c3dc412
dup_c.txt | dup_b.txt | renamed(dup_b.txt,100) | +0 -0 | bin=false trunc=false untracked=false | 28 -> 28 | e3e79c859a38c0d0ce0be7b2f0e70a39515284ea8ca276d9c153c523d824e4ff
empty.txt | - | added | +0 -0 | bin=false trunc=false untracked=false | 0 -> 0 | 362aeca82f1bf97b7ded1123a2f2f8a0e0c65ab4ae1aaf8dd12a6a53e032c35d
notes/blank lines.md | - | modified | +2 -1 | bin=false trunc=false untracked=false | 23 -> 29 | 10811719284589c76e5491d4e3de4eed2f22f1e5c78d12b2dda243f386209ce2
src/deleted.rs | - | deleted | +0 -9 | bin=false trunc=false untracked=false | 261 -> 0 | 27a5fcb7cea0a58d2d7af434292aae0ffbccd22b081abd29e744c2b9220b6864
src/modified.rs | - | modified | +1 -1 | bin=false trunc=false untracked=false | 1256 -> 1255 | 75cdf4cd82b3ca80af383d0317ac1c3022565ba187a46c8757335e52c978cf75
src/moved_edit_new.rs | src/moved_edit_old.rs | renamed(src/moved_edit_old.rs,87) | +2 -2 | bin=false trunc=false untracked=false | 850 -> 848 | 373c2a582181c01da316851b6324d1dd9f03c5a4ad9c0a3c01fb0cb99e7d37a2
src/renamed_new.rs | src/renamed_old.rs | renamed(src/renamed_old.rs,100) | +0 -0 | bin=false trunc=false untracked=false | 414 -> 414 | bacb4bc97a093c8e5983f8a38e5659d73d734d3c50ecf6a9d67f5ac3992e4e8d
src/staged.rs | - | added | +5 -0 | bin=false trunc=false untracked=false | 0 -> 140 | 40ef92f6c9ec87f2682a314fed8b4620807c91608699c5461c9cb7edebc98945
src/untracked.rs | - | added | +4 -0 | bin=false trunc=false untracked=true | 0 -> 124 | f93b7242cff643e2aab7f78c78b62b02842477f44951e5e23cc438996de6f1c5
src/wt_deleted.rs | - | deleted | +0 -6 | bin=false trunc=false untracked=false | 192 -> 0 | a07de6695f5baf207676893ccf0e3da9a444af370d094e198718c5f362095b4d
src/wt_moved_new.rs | src/wt_moved_old.rs | renamed(src/wt_moved_old.rs,92) | +1 -1 | bin=false trunc=false untracked=true | 748 -> 747 | a49528c4c15523f967481541a39ef816f037ed053bfbf3fa2cd3ea7add25db6a
src/wt_renamed_new.rs | src/wt_renamed_old.rs | renamed(src/wt_renamed_old.rs,100) | +0 -0 | bin=false trunc=false untracked=false | 354 -> 354 | ae1a6b1333d33de94ece7c9a959e58d75c7dc0407a7f476eea4be1a2a2b48a9e
";
const HUNK_HASHES: &str = "\
src/modified.rs | @@ -1,8 +1,8 @@ | 80d40b282af5e67e8edc77940f9f7894cbd3a1ec8d8008b96be89b23c6448a3d
src/modified.rs | @@ -28,12 +28,12 @@ | 7c4da3309349f0e2ba669841ffbc9c75ac8bab85ee308bf7060f7027b42e117d
crlf.txt | @@ -1,4 +1,5 @@ | a78c893575dc8e8630d9495f471872f3da510f4133bef9d2d6393bea852c65f4
notes/blank lines.md | @@ -3,6 +3,7 @@ | a54823211e877697748503b279332f211c5ef80f4777979d9a876cf2f8609697
src/wt_moved_new.rs | @@ -3,7 +3,7 @@ | 6e5010a179c0ef8e93be8245262791335ac8285c06709fd569a70f543b5a7e21
";

#[test]
fn every_target_lists_the_recorded_rows_stats_and_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    build_repo(repo);

    assert_rows(
        "branch and working tree",
        &listed(repo, DiffTarget::BranchAndWorkingTree),
        BRANCH_AND_WORKING_TREE,
    );
    assert_rows(
        "committed only",
        &listed(repo, DiffTarget::CommittedOnly),
        COMMITTED_ONLY,
    );
    assert_rows(
        "uncommitted only",
        &listed(repo, DiffTarget::UncommittedOnly),
        UNCOMMITTED_ONLY,
    );
    assert_rows(
        "single commit",
        &listed(repo, DiffTarget::SingleCommit { rev: "HEAD".into() }),
        SINGLE_COMMIT,
    );
    // A range between the two branches is the committed diff read from the object database.
    assert_rows(
        "range",
        &listed(
            repo,
            DiffTarget::Range {
                base: "main".into(),
                head: "feat".into(),
                name: None,
                part: glintdiff_core::review_scope::RangePart::All,
            },
        ),
        COMMITTED_ONLY,
    );
}

#[test]
fn since_last_review_lists_the_recorded_rows_stats_and_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    build_repo(repo);

    // Review two files as they are now, then change one of them, delete the other, and leave
    // everything else as it was.
    let mut ws =
        ReviewWorkspace::open(repo, Some("main"), DiffTarget::BranchAndWorkingTree).unwrap();
    let (entries, _) = ws.load_file_entries().unwrap();
    for path in ["src/modified.rs", "src/added.rs", "src/keep2.rs"] {
        let stat = &entries.iter().find(|e| e.stat.path == path).unwrap().stat;
        let view = ws
            .load_focused_file(stat, &DiffOptions::default(), false)
            .unwrap();
        ws.mark_shown_file(&view.change(), ReviewStatus::Reviewed)
            .unwrap();
    }
    write(
        repo,
        "src/modified.rs",
        source("modified", 40, &[3, 4, 30, 35, 36]),
    );
    std::fs::remove_file(repo.join("src/added.rs")).unwrap();

    ws.target = DiffTarget::SinceLastReview;
    ws.reload(Some("main")).unwrap();
    let (entries, _) = ws.load_file_entries().unwrap();
    let rows: Vec<FileChangeStat> = entries.into_iter().map(|e| e.stat).collect();
    assert_rows("since last review", &render(&rows), SINCE_LAST_REVIEW);
}

/// A loaded file gets its stats from the content it shows. They are those of the list for every
/// kind of row, or a mark would be of no version the list ever has.
#[test]
fn a_loaded_file_has_the_stats_of_its_row() {
    for target in [
        DiffTarget::BranchAndWorkingTree,
        DiffTarget::UncommittedOnly,
        DiffTarget::CommittedOnly,
        DiffTarget::SinceLastReview,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        build_repo(repo);
        // Taken out of the index and ignored, but still on disk.
        git(repo, &["rm", "--cached", "--quiet", "src/keep2.rs"]);
        write(repo, ".git/info/exclude", "src/keep2.rs\n");
        let ws = ReviewWorkspace::open(repo, Some("main"), target.clone()).unwrap();
        let (entries, _) = ws.load_file_entries().unwrap();
        assert!(!entries.is_empty());
        for entry in entries {
            let stat = entry.stat;
            let view = ws
                .load_focused_file(&stat, &DiffOptions::default(), false)
                .unwrap();
            assert_eq!(
                render(std::slice::from_ref(&view.stat)),
                render(std::slice::from_ref(&stat)),
                "{target:?}"
            );
        }
    }
}

/// And so has the Source view: a file marked there is reviewed in the list, whatever its row is
/// and however much of the file was loaded.
#[test]
fn a_mark_from_the_source_view_is_of_the_row_of_the_list() {
    for (target, allow_large) in [
        (DiffTarget::BranchAndWorkingTree, false),
        (DiffTarget::BranchAndWorkingTree, true),
        (DiffTarget::UncommittedOnly, false),
        (DiffTarget::CommittedOnly, false),
        (DiffTarget::CommittedOnly, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        build_repo(repo);
        let ws = ReviewWorkspace::open(repo, Some("main"), target.clone()).unwrap();
        let (entries, _) = ws.load_file_entries().unwrap();
        let mut marked = Vec::new();
        for ReviewedFileEntry { stat, .. } in entries {
            let what = format!("{} {target:?} {allow_large}", stat.path);
            let Ok(mut source) = ws.load_source_file(&stat.path, allow_large) else {
                // A submodule has no text.
                assert!(stat.is_submodule(), "{what}");
                continue;
            };
            let diff_opts = DiffOptions::default();
            ws.compare_source(&mut source, &stat, &diff_opts, allow_large)
                .unwrap();
            let change = source.change().unwrap_or_else(|| panic!("{what}"));
            assert_eq!(
                render(std::slice::from_ref(change.stat)),
                render(std::slice::from_ref(&stat)),
                "{what}"
            );
            let view = ws
                .load_focused_file(&stat, &diff_opts, allow_large)
                .unwrap();
            let hunks = |diff: &glintdiff_core::diff::FileDiff| -> Vec<String> {
                diff.hunks.iter().map(|h| h.hunk_hash.clone()).collect()
            };
            assert_eq!(hunks(change.diff), hunks(&view.diff), "{what}");
            assert_eq!(change.content, view.blobs.new_bytes.as_deref(), "{what}");
            ws.mark_shown_file(&change, ReviewStatus::Reviewed).unwrap();
            marked.push(stat.path);
        }
        assert!(marked.len() > 5, "{target:?}: {marked:?}");
        let (entries, _) = ws.load_file_entries().unwrap();
        for path in marked {
            assert_eq!(
                entry(&entries, &path).status,
                DerivedStatus::Reviewed,
                "{path} {target:?} {allow_large}"
            );
        }
    }
}

#[test]
fn hunk_hashes_are_the_recorded_ones() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    build_repo(repo);

    let ws = ReviewWorkspace::open(repo, Some("main"), DiffTarget::BranchAndWorkingTree).unwrap();
    let (entries, _) = ws.load_file_entries().unwrap();
    let mut actual = String::new();
    for path in [
        "src/modified.rs",
        "crlf.txt",
        "notes/blank lines.md",
        "src/wt_moved_new.rs",
    ] {
        let stat = &entries.iter().find(|e| e.stat.path == path).unwrap().stat;
        let view = ws
            .load_focused_file(stat, &DiffOptions::default(), false)
            .unwrap();
        for hunk in &view.diff.hunks {
            actual.push_str(&format!("{path} | {} | {}\n", hunk.header, hunk.hunk_hash));
        }
    }
    assert_rows("hunk hashes", &actual, HUNK_HASHES);
}

// ---- The list shown before its stats ---------------------------------------------------------

fn rows_of(entries: &[ReviewedFileEntry]) -> Vec<FileChangeStat> {
    entries.iter().map(|e| e.stat.clone()).collect()
}

/// What a row is before it has stats: everything that decides where it is in the list.
fn identity(rows: &[FileChangeStat]) -> String {
    rows.iter()
        .map(|s| {
            format!(
                "{} | {} | {} | untracked={}\n",
                s.path,
                s.old_path.as_deref().unwrap_or("-"),
                kind(s),
                s.is_untracked
            )
        })
        .collect()
}

fn entry<'a>(entries: &'a [ReviewedFileEntry], path: &str) -> &'a ReviewedFileEntry {
    entries
        .iter()
        .find(|e| e.stat.path == path)
        .unwrap_or_else(|| panic!("{path} is not listed"))
}

fn pending_paths(entries: &[ReviewedFileEntry]) -> Vec<&str> {
    entries
        .iter()
        .filter(|e| e.stat.stats_pending)
        .map(|e| e.stat.path.as_str())
        .collect()
}

#[test]
fn the_list_without_stats_has_the_same_rows_and_completes_to_the_recorded_stats() {
    let cases = [
        (
            "branch and working tree",
            DiffTarget::BranchAndWorkingTree,
            BRANCH_AND_WORKING_TREE,
            true,
        ),
        (
            "committed only",
            DiffTarget::CommittedOnly,
            COMMITTED_ONLY,
            false,
        ),
        (
            "uncommitted only",
            DiffTarget::UncommittedOnly,
            UNCOMMITTED_ONLY,
            true,
        ),
        (
            "single commit",
            DiffTarget::SingleCommit { rev: "HEAD".into() },
            SINGLE_COMMIT,
            false,
        ),
    ];
    for (name, target, expected, working_tree) in cases {
        // A repository of its own, so nothing is stored yet.
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        build_repo(repo);
        let ws = ReviewWorkspace::open(repo, Some("main"), target).unwrap();

        let (entries, summary) = ws.load_change_list().unwrap();
        let mut rows = rows_of(&entries);
        assert_eq!(summary.total_files, rows.len(), "{name}");
        assert_eq!(
            summary.pending_stats,
            rows.len(),
            "{name}: no row has stats yet"
        );
        assert_eq!((summary.total_additions, summary.total_deletions), (0, 0));
        for row in &rows {
            assert!(row.stats_pending, "{name}: {}", row.path);
            assert_eq!(row.net_diff_hash, "", "{name}: {}", row.path);
            assert_eq!(
                (row.additions, row.deletions),
                (0, 0),
                "{name}: {}",
                row.path
            );
            // The new side of a row is a blob in a listing read from the object database,
            // and the file on disk in one that includes the working tree.
            let names_new_blob = row.new_oid.is_some();
            let deleted = row.kind == FileChangeKind::Deleted;
            assert_eq!(
                names_new_blob,
                !working_tree && !deleted,
                "{name}: {}",
                row.path
            );
        }

        // Stats fill in; no row appears, disappears, or changes kind or pairing.
        let before = identity(&rows);
        ws.complete_stats(&mut rows).unwrap();
        assert_eq!(identity(&rows), before, "{name}");
        assert_rows(name, &render(&rows), expected);

        // They were stored. A row that names both sides by blob id has them at once in the
        // next list. A row whose new side is a file on disk is stored under the hash of that
        // file, which is known once it is read: it is pending in the list and filled in from
        // the store, without a diff, when it is completed.
        let (entries, summary) = ws.load_change_list().unwrap();
        let on_disk: Vec<&str> = entries
            .iter()
            .filter(|e| working_tree && e.stat.kind != FileChangeKind::Deleted)
            .map(|e| e.stat.path.as_str())
            .collect();
        assert_eq!(pending_paths(&entries), on_disk, "{name}");
        assert_eq!(summary.pending_stats, on_disk.len(), "{name}");
        assert_eq!(working_tree, !on_disk.is_empty(), "{name}");
        let mut rows = rows_of(&entries);
        ws.complete_stats(&mut rows).unwrap();
        assert_rows(name, &render(&rows), expected);
    }
}

#[test]
fn a_second_listing_reads_stored_stats_and_diffs_nothing_again() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    build_repo(repo);
    let ws = ReviewWorkspace::open(repo, Some("main"), DiffTarget::BranchAndWorkingTree).unwrap();
    let (first, _) = ws.load_file_entries().unwrap();

    // Mark what is stored for a committed file and for a file on disk. A listing that
    // diffed them again would not show the mark.
    let marked = ["src/added.rs", "src/untracked.rs"];
    let rows = ws
        .git
        .list_change_rows(&ws.context, &ws.target, None)
        .unwrap();
    for path in marked {
        let row = rows.iter().find(|r| r.path == path).unwrap();
        let key = ws.git.stats_keys(&[row], true).remove(0).expect("a key");
        let stored = ws
            .store
            .get_diff_stats(&[Some(key.clone())])
            .remove(0)
            .expect("stored by the first listing");
        assert_eq!(stored.additions, entry(&first, path).stat.additions);
        let mark = FileStats {
            additions: 4242,
            ..stored
        };
        assert_eq!(ws.store.put_diff_stats(&[(key, mark)]), 1);
    }

    let (second, _) = ws.load_file_entries().unwrap();
    assert_eq!(second.len(), first.len());
    for (a, b) in first.iter().zip(&second) {
        if marked.contains(&a.stat.path.as_str()) {
            assert_eq!(b.stat.additions, 4242, "{}", a.stat.path);
            assert_eq!(b.stat.net_diff_hash, a.stat.net_diff_hash);
        } else {
            assert_eq!(a.stat, b.stat);
        }
    }

    // The stats belong to the content, not to the review or its mode: another process
    // listing the committed changes reads the same row.
    let committed = ReviewWorkspace::open(repo, Some("main"), DiffTarget::CommittedOnly).unwrap();
    let (entries, _) = committed.load_file_entries().unwrap();
    assert_eq!(entry(&entries, "src/added.rs").stat.additions, 4242);

    // An edited file is other content, so another key: it is diffed.
    write(repo, "src/untracked.rs", source("untracked", 6, &[]));
    let (third, _) = ws.load_file_entries().unwrap();
    assert_eq!(entry(&third, "src/untracked.rs").stat.additions, 6);
}

#[test]
fn review_status_is_exact_in_the_list_without_stats() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    build_repo(repo);
    let mut ws =
        ReviewWorkspace::open(repo, Some("main"), DiffTarget::BranchAndWorkingTree).unwrap();
    let (entries, _) = ws.load_file_entries().unwrap();
    let mark = |ws: &ReviewWorkspace, path: &str, status: ReviewStatus| {
        let stat = &entry(&entries, path).stat;
        let view = ws
            .load_focused_file(stat, &DiffOptions::default(), false)
            .unwrap();
        ws.mark_shown_file(&view.change(), status).unwrap();
    };
    for path in [
        "src/added.rs",
        "src/modified.rs",
        "src/keep2.rs",
        "crlf.txt",
    ] {
        mark(&ws, path, ReviewStatus::Reviewed);
    }
    mark(&ws, "src/deleted.rs", ReviewStatus::Flagged);
    mark(&ws, "empty.txt", ReviewStatus::Question);

    // New work arrives: a commit changes one reviewed file and adds a file, and another
    // reviewed file is edited on disk. None of these contents has been listed before.
    write(repo, "src/added.rs", source("added", 8, &[2]));
    write(repo, "src/later.rs", source("later", 3, &[]));
    git(repo, &["add", "src/added.rs", "src/later.rs"]);
    git(repo, &["commit", "-m", "more work"]);
    write(
        repo,
        "src/modified.rs",
        source("modified", 40, &[3, 4, 30, 35, 38]),
    );
    ws.reload(Some("main")).unwrap();

    let (list, summary) = ws.load_change_list().unwrap();
    // A file with a `Reviewed` record has its stats in the list, because they decide
    // between reviewed and stale.
    for (path, status) in [
        ("src/added.rs", DerivedStatus::Stale),
        ("src/modified.rs", DerivedStatus::Stale),
        ("src/keep2.rs", DerivedStatus::Reviewed),
        ("crlf.txt", DerivedStatus::Reviewed),
    ] {
        let row = entry(&list, path);
        assert_eq!(row.status, status, "{path}");
        assert!(!row.stat.stats_pending, "{path}");
        assert_ne!(row.stat.net_diff_hash, "", "{path}");
    }
    assert_eq!(
        entry(&list, "src/added.rs").effective_bucket,
        TriageBucket::StaleOrFlagged
    );
    // The other statuses do not depend on stats.
    assert_eq!(
        entry(&list, "src/deleted.rs").status,
        DerivedStatus::Flagged
    );
    assert_eq!(entry(&list, "empty.txt").status, DerivedStatus::Question);
    // A file nobody reviewed waits for its stats.
    let later = entry(&list, "src/later.rs");
    assert!(later.stat.stats_pending);
    assert_eq!(later.status, DerivedStatus::Unreviewed);
    assert_eq!(summary.stale_files, 2);
    assert_eq!(summary.reviewed_files, 2);
    assert!(summary.pending_stats > 0);

    // Nothing changes when the stats arrive: every row has the status and the triage group
    // of the complete list.
    let (complete, complete_summary) = ws.load_file_entries().unwrap();
    assert_eq!(complete_summary.pending_stats, 0);
    assert_eq!(list.len(), complete.len());
    for (early, full) in list.iter().zip(&complete) {
        assert_eq!(early.stat.path, full.stat.path);
        assert_eq!(early.status, full.status, "{}", early.stat.path);
        assert_eq!(
            early.effective_bucket, full.effective_bucket,
            "{}",
            early.stat.path
        );
    }
    assert_eq!(
        (
            summary.reviewed_files,
            summary.stale_files,
            summary.flagged_files,
            summary.question_files
        ),
        (
            complete_summary.reviewed_files,
            complete_summary.stale_files,
            complete_summary.flagged_files,
            complete_summary.question_files
        )
    );

    // A binary file on disk is known to be one before its stats: the listing looks at how
    // the file starts.
    for path in ["assets/new.bin", "assets/logo.bin"] {
        let early = entry(&list, path);
        assert!(early.stat.stats_pending && early.stat.is_binary, "{path}");
        assert_eq!(early.base_bucket, TriageBucket::GeneratedOrBinary, "{path}");
    }
    let text = entry(&list, "src/later.rs");
    assert!(text.stat.stats_pending && !text.stat.is_binary);
}

/// The one thing decided from the path alone while a row is pending: the triage group of a
/// row that has no file on disk to look at, in a listing read from the object database or
/// for a deleted file. It is right as soon as the stats are stored.
#[test]
fn a_binary_file_with_no_file_on_disk_is_grouped_by_path_until_its_stats_are_known() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    build_repo(repo);
    let ws = ReviewWorkspace::open(repo, Some("main"), DiffTarget::CommittedOnly).unwrap();
    let by_path = classify_path("assets/logo.bin", false, &ws.attrs);
    assert_ne!(by_path, TriageBucket::GeneratedOrBinary);

    let (list, _) = ws.load_change_list().unwrap();
    for path in ["assets/logo.bin", "assets/removed.bin"] {
        let early = entry(&list, path);
        assert!(early.stat.stats_pending && !early.stat.is_binary, "{path}");
        assert_eq!(early.base_bucket, by_path, "{path}");
    }

    let mut rows = rows_of(&list);
    ws.complete_stats(&mut rows).unwrap();
    let (list, summary) = ws.load_change_list().unwrap();
    assert_eq!(summary.pending_stats, 0);
    for path in ["assets/logo.bin", "assets/removed.bin"] {
        let stored = entry(&list, path);
        assert!(stored.stat.is_binary, "{path}");
        assert_eq!(
            stored.base_bucket,
            TriageBucket::GeneratedOrBinary,
            "{path}"
        );
    }
}

#[test]
fn review_state_is_stored_only_against_a_row_with_its_stats() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    build_repo(repo);
    let ws = ReviewWorkspace::open(repo, Some("main"), DiffTarget::BranchAndWorkingTree).unwrap();
    let (list, _) = ws.load_change_list().unwrap();

    // The row as the list has it: no stats. Loading the file gives a view whose row has them.
    let pending = entry(&list, "src/added.rs").stat.clone();
    assert!(pending.stats_pending && pending.net_diff_hash.is_empty());
    let view = ws
        .load_focused_file(&pending, &DiffOptions::default(), false)
        .unwrap();
    assert!(!view.stat.stats_pending);
    assert_eq!((view.stat.additions, view.stat.deletions), (8, 0));
    assert_eq!(
        view.stat.net_diff_hash,
        "3dbb5d7691db65eaba34f06d85c744667d95c2d513f47e18896a2fcf94856f4f"
    );
    assert_eq!(view.file_status, DerivedStatus::Unreviewed);

    // Marking with the pending row is refused, whatever the status, and stores nothing: its
    // hash would be of the file as it is now, which need not be what was looked at.
    let mut unread = view.clone();
    unread.stat = pending.clone();
    for status in [
        ReviewStatus::Reviewed,
        ReviewStatus::Flagged,
        ReviewStatus::Unreviewed,
    ] {
        let refused = ws.mark_shown_file(&unread.change(), status);
        let message = refused.unwrap_err().to_string();
        assert!(message.contains("src/added.rs"), "{message}");
    }
    let refused = ws.mark_shown_hunk(&unread.change(), 0, ReviewStatus::Reviewed);
    assert!(refused.is_err());
    assert!(
        ws.store
            .list_file_reviews(ws.session.id)
            .unwrap()
            .is_empty()
    );
    assert!(
        ws.store
            .list_hunk_reviews(ws.session.id, "src/added.rs")
            .unwrap()
            .is_empty()
    );

    // With the view's row it is stored, against the hash of what was loaded.
    ws.mark_shown_file(&view.change(), ReviewStatus::Reviewed)
        .unwrap();

    // Hunk by hunk, on a file that is on disk.
    let pending = entry(&list, "src/modified.rs").stat.clone();
    assert!(pending.stats_pending);
    let view = ws
        .load_focused_file(&pending, &DiffOptions::default(), false)
        .unwrap();
    assert_eq!(view.diff.hunks.len(), 2);
    // The row of the view is the row of the content of the view.
    assert_eq!(
        view.stat.net_diff_hash,
        compute_diff_stats(
            "src/modified.rs",
            &view.blobs.old_text,
            &view.blobs.new_text
        )
        .2
    );
    for hunk in 0..view.diff.hunks.len() {
        ws.mark_shown_hunk(&view.change(), hunk, ReviewStatus::Reviewed)
            .unwrap();
    }

    let saved = ws.store.list_file_reviews(ws.session.id).unwrap();
    assert_eq!(
        saved["src/added.rs"].net_diff_hash,
        "3dbb5d7691db65eaba34f06d85c744667d95c2d513f47e18896a2fcf94856f4f"
    );
    assert_eq!(
        saved["src/modified.rs"].net_diff_hash,
        "a0d827e5e83d5fcc3500659a3e9cb556c71fd0110ade569e359ab80cfeeeab5d"
    );
    let (list, _) = ws.load_change_list().unwrap();
    for path in ["src/added.rs", "src/modified.rs"] {
        assert_eq!(entry(&list, path).status, DerivedStatus::Reviewed, "{path}");
    }

    // A file edited after it was loaded and before it was marked is stale, not reviewed:
    // what was stored is the hash of what the reviewer had in front of them.
    let pending = entry(&list, "src/untracked.rs").stat.clone();
    let view = ws
        .load_focused_file(&pending, &DiffOptions::default(), false)
        .unwrap();
    write(repo, "src/untracked.rs", source("untracked", 4, &[1]));
    ws.mark_shown_file(&view.change(), ReviewStatus::Reviewed)
        .unwrap();
    let (list, _) = ws.load_change_list().unwrap();
    assert_eq!(
        entry(&list, "src/untracked.rs").status,
        DerivedStatus::Stale
    );
}

#[test]
fn every_surface_but_the_list_without_stats_gets_complete_rows() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    build_repo(repo);

    for target in [
        DiffTarget::BranchAndWorkingTree,
        DiffTarget::CommittedOnly,
        DiffTarget::UncommittedOnly,
        DiffTarget::SinceLastReview,
        DiffTarget::SingleCommit { rev: "HEAD".into() },
    ] {
        // A database of its own per target, so nothing is read back from an earlier one.
        let _ = std::fs::remove_file(repo.join(".git/glintdiff.db"));
        let ws = ReviewWorkspace::open(repo, Some("main"), target.clone()).unwrap();
        let (entries, summary) = ws.load_file_entries().unwrap();
        assert!(!entries.is_empty());
        assert_eq!(summary.pending_stats, 0, "{target:?}");
        for e in &entries {
            assert!(!e.stat.stats_pending, "{target:?}: {}", e.stat.path);
            assert_eq!(
                e.stat.net_diff_hash.len(),
                64,
                "{target:?}: {}",
                e.stat.path
            );
        }

        // The assistant and MCP tools.
        let tools = ReviewTools::new(&ws, "test");
        let summary_json = tools
            .call("get_review_summary", &serde_json::json!({}))
            .unwrap();
        assert!(!summary_json.contains("stats_pending"), "{summary_json}");
        let listed: serde_json::Value = serde_json::from_str(&summary_json).unwrap();
        let files = listed["files"].as_array().expect("files");
        assert_eq!(files.len(), entries.len());
        for (file, e) in files.iter().zip(&entries) {
            assert_eq!(file["additions"], e.stat.additions, "{}", e.stat.path);
            assert_eq!(file["deletions"], e.stat.deletions, "{}", e.stat.path);
        }

        // The exports.
        let files: Vec<(&FileChangeStat, DerivedStatus)> =
            entries.iter().map(|e| (&e.stat, e.status)).collect();
        for format in [
            ExportFormat::Json,
            ExportFormat::Markdown,
            ExportFormat::AiPrompt,
        ] {
            let out = render_export(
                &ws.context,
                &files,
                &[],
                &ExternalReviewContext::default(),
                &ExportOptions {
                    format,
                    ..ExportOptions::default()
                },
            )
            .unwrap();
            assert!(!out.contains("stats_pending"), "{target:?} {format:?}");
        }
    }
}

// ---- The new side is the file on disk ----------------------------------------------------------

fn listed_rows(repo: &Path, target: DiffTarget) -> Vec<FileChangeStat> {
    let ws = ReviewWorkspace::open(repo, Some("main"), target).unwrap();
    rows_of(&ws.load_file_entries().unwrap().0)
}

fn row<'a>(rows: &'a [FileChangeStat], path: &str) -> &'a FileChangeStat {
    rows.iter()
        .find(|r| r.path == path)
        .unwrap_or_else(|| panic!("{path} is not listed"))
}

/// In a listing that includes the working tree, a file is compared as it is on disk, whether
/// its path is committed, staged or neither. A filter that writes other bytes on checkout
/// than Git stores (`ident` here; Git LFS and line ending conversion are others) therefore
/// gives a clean and an edited file the same treatment, and committing a file does not
/// change its hash: a file reviewed before the commit is still reviewed after it.
#[test]
fn a_file_is_compared_as_it_is_on_disk_whether_or_not_its_path_is_clean() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "core.autocrlf", "false"]);
    // `ident` is a filter Git has built in: checkout expands `$Id$` to the blob id.
    write(repo, ".gitattributes", "*.txt ident\n");
    let base = "$Id$\nfirst\nsecond\n";
    write(repo, "note.txt", base);
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "base"]);
    git(repo, &["checkout", "-b", "feat"]);
    write(repo, "note.txt", "$Id$\nfirst\nchanged\n");
    git(repo, &["commit", "-am", "change"]);

    // Check the file out again, so the filter writes it. Its path is clean, and on disk it
    // is not what the blob holds.
    std::fs::remove_file(repo.join("note.txt")).unwrap();
    git(repo, &["checkout", "--", "note.txt"]);
    let on_disk = std::fs::read_to_string(repo.join("note.txt")).unwrap();
    assert!(
        on_disk.starts_with("$Id: "),
        "the filter did not run: {on_disk:?}"
    );

    let committed = listed_rows(repo, DiffTarget::CommittedOnly);
    let branch = listed_rows(repo, DiffTarget::BranchAndWorkingTree);
    let note = row(&branch, "note.txt");
    // The expanded line counts as a change, as it does in the diff pane, which reads the
    // same file.
    let (additions, deletions, disk_hash) = compute_diff_stats("note.txt", base, &on_disk);
    assert_eq!((additions, deletions), (2, 2));
    assert_eq!((note.additions, note.deletions), (2, 2));
    assert_eq!(note.net_diff_hash, disk_hash);
    assert!(note.new_oid.is_none());
    // The committed listing reads the object database and sees the one real change.
    let stored = row(&committed, "note.txt");
    assert_eq!((stored.additions, stored.deletions), (1, 1));
    assert_ne!(stored.net_diff_hash, disk_hash);

    // Reviewed while edited and uncommitted, then committed with the same bytes on disk:
    // the hash is the same, so the file stays reviewed.
    let edited = format!("{on_disk}more\n");
    write(repo, "note.txt", &edited);
    let mut ws =
        ReviewWorkspace::open(repo, Some("main"), DiffTarget::BranchAndWorkingTree).unwrap();
    let (entries, _) = ws.load_file_entries().unwrap();
    let dirty = entry(&entries, "note.txt").stat.clone();
    assert_eq!(
        dirty.net_diff_hash,
        compute_diff_stats("note.txt", base, &edited).2
    );
    let view = ws
        .load_focused_file(&dirty, &DiffOptions::default(), false)
        .unwrap();
    ws.mark_shown_file(&view.change(), ReviewStatus::Reviewed)
        .unwrap();
    git(repo, &["commit", "-am", "more"]);
    assert_eq!(
        std::fs::read_to_string(repo.join("note.txt")).unwrap(),
        edited
    );
    ws.reload(Some("main")).unwrap();
    let (entries, _) = ws.load_file_entries().unwrap();
    let after = entry(&entries, "note.txt");
    assert_eq!(after.stat.net_diff_hash, dirty.net_diff_hash);
    assert_eq!(after.status, DerivedStatus::Reviewed);
}

/// An uncommitted change is listed from the bytes on disk even when nothing but the content
/// gives it away: the same size, and the modification time the index recorded.
#[test]
fn a_change_that_left_size_and_time_alone_is_still_listed() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "core.autocrlf", "false"]);
    write(repo, "a.rs", "one\ntwo\n");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "base"]);
    git(repo, &["checkout", "-b", "feat"]);
    write(repo, "a.rs", "one\n2wo\n");
    git(repo, &["commit", "-am", "change"]);

    let path = repo.join("a.rs");
    let recorded = std::fs::metadata(&path).unwrap().modified().unwrap();
    write(repo, "a.rs", "one\n3wo\n");
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(recorded)
        .unwrap();

    let uncommitted = listed_rows(repo, DiffTarget::UncommittedOnly);
    assert_eq!(
        row(&uncommitted, "a.rs").net_diff_hash,
        compute_diff_stats("a.rs", "one\n2wo\n", "one\n3wo\n").2
    );
    let branch = listed_rows(repo, DiffTarget::BranchAndWorkingTree);
    assert_eq!(
        row(&branch, "a.rs").net_diff_hash,
        compute_diff_stats("a.rs", "one\ntwo\n", "one\n3wo\n").2
    );

    // Written back to what the base has, the same way: no net change, so no row.
    write(repo, "a.rs", "one\ntwo\n");
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(recorded)
        .unwrap();
    assert!(listed_rows(repo, DiffTarget::BranchAndWorkingTree).is_empty());
}

/// The reverse: a file that was only written again with what it had is no uncommitted
/// change, however stale the index's record of it is.
#[test]
fn a_file_rewritten_with_the_same_content_is_no_uncommitted_change() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "core.autocrlf", "false"]);
    write(repo, "a.rs", "one\ntwo\n");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "base"]);
    git(repo, &["checkout", "-b", "feat"]);
    write(repo, "a.rs", "one\n2wo\n");
    git(repo, &["commit", "-am", "change"]);

    let path = repo.join("a.rs");
    let later = std::fs::metadata(&path).unwrap().modified().unwrap() + Duration::from_secs(90);
    write(repo, "a.rs", "one\n2wo\n");
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(later)
        .unwrap();

    assert!(listed_rows(repo, DiffTarget::UncommittedOnly).is_empty());
    let branch = listed_rows(repo, DiffTarget::BranchAndWorkingTree);
    assert_eq!(
        row(&branch, "a.rs").net_diff_hash,
        compute_diff_stats("a.rs", "one\ntwo\n", "one\n2wo\n").2
    );
}

/// Git for Windows writes files with `\r\n` and stores them with `\n`. A file that was put back to
/// what the base has is no change, whoever put it back; where Git does not convert line endings
/// it is one, as `git status` says too.
#[test]
fn a_file_put_back_to_the_base_with_the_line_endings_of_windows_is_no_change() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "core.autocrlf", "true"]);
    let base = "one\ntwo\nthree\n";
    let on_windows = base.replace('\n', "\r\n");
    for path in ["checkout.rs", "restored.rs", "by_hand.rs", "gone.rs"] {
        write(repo, path, base);
    }
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "base"]);
    git(repo, &["checkout", "-b", "feat"]);
    for path in ["checkout.rs", "restored.rs", "by_hand.rs"] {
        write(repo, path, "one\n2\nthree\n");
    }
    std::fs::remove_file(repo.join("gone.rs")).unwrap();
    git(repo, &["commit", "-am", "change"]);

    git(repo, &["checkout", "main", "--", "checkout.rs", "gone.rs"]);
    git(repo, &["restore", "--source=main", "restored.rs"]);
    write(repo, "by_hand.rs", &on_windows);
    for path in ["checkout.rs", "restored.rs", "gone.rs"] {
        let written = std::fs::read_to_string(repo.join(path)).unwrap();
        assert_eq!(written, on_windows, "{path}: Git converts it");
    }
    let target = DiffTarget::BranchAndWorkingTree;
    let paths = |target| {
        let rows = listed_rows(repo, target);
        rows.into_iter().map(|row| row.path).collect::<Vec<_>>()
    };
    assert!(paths(target.clone()).is_empty(), "{:?}", paths(target));

    // One more line is a change, with these line endings as with the others.
    write(repo, "by_hand.rs", format!("{on_windows}four\r\n"));
    let rows = listed_rows(repo, target.clone());
    let changed = row(&rows, "by_hand.rs");
    assert_eq!((changed.additions, changed.deletions), (1, 0));
    assert_eq!(rows.len(), 1);

    // Not converted by Git, for one file or for all.
    write(repo, "by_hand.rs", &on_windows);
    write(repo, ".git/info/attributes", "by_hand.rs -text\n");
    assert_eq!(paths(target.clone()), ["by_hand.rs"]);
    std::fs::remove_file(repo.join(".git/info/attributes")).unwrap();
    git(repo, &["config", "core.autocrlf", "false"]);
    let all = ["by_hand.rs", "checkout.rs", "gone.rs", "restored.rs"];
    assert_eq!(paths(target), all);
}

/// What a filter driver would make of a file is not asked: listing changes starts no program of
/// the repository's configuration because of the line endings. The file stays listed.
#[test]
fn a_filter_driver_is_not_started_to_look_at_line_endings() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "core.autocrlf", "true"]);
    write(repo, "a.rs", "one\ntwo\nthree\n");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "base"]);
    git(repo, &["checkout", "-b", "feat"]);
    write(repo, "a.rs", "one\n2\nthree\n");
    git(repo, &["commit", "-am", "change"]);

    let trace = repo.join(".git/driver-ran");
    let to = trace.to_str().unwrap().replace('\\', "/");
    let driver = format!("echo ran >> '{to}'; cat");
    git(repo, &["config", "filter.probe.clean", &driver]);
    write(repo, "a.rs", "one\r\ntwo\r\nthree\r\n");
    // Named at the file, or by a macro.
    for attributes in [
        "*.rs filter=probe\n",
        "[attr]mine filter=probe\n*.rs mine\n",
    ] {
        write(repo, ".git/info/attributes", attributes);
        // It leaves a trace when it runs, as it does for Git.
        git(repo, &["hash-object", "--path=a.rs", "a.rs"]);
        std::fs::remove_file(&trace).expect("the driver runs");

        let rows = listed_rows(repo, DiffTarget::BranchAndWorkingTree);
        assert!(!trace.exists(), "{attributes}: listing the changes ran it");
        row(&rows, "a.rs");
    }
}

/// The base has `a.sh` with `\n`, stored with the attributes `rule`; `feat` starts there.
fn repo_with_rule(rule: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "core.autocrlf", "false"]);
    write(repo, ".gitattributes", format!("*.sh {rule}\n"));
    write(repo, "a.sh", "one\ntwo\nthree\n");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "base"]);
    git(repo, &["checkout", "-b", "feat"]);
    dir
}

/// Puts `content` into the index as it is, which is how a file with `\r\n` gets into a
/// repository that converts line endings: from a tool that does not, or before the rule.
fn stage_as_it_is(repo: &Path, path: &str, content: &str) {
    write(repo, ".git/staged", content);
    let out = Command::new("git")
        .args(["hash-object", "-w", "--no-filters", ".git/staged"])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success());
    let id = String::from_utf8(out.stdout).unwrap();
    let entry = format!("100644,{},{path}", id.trim());
    git(repo, &["update-index", "--cacheinfo", &entry]);
}

fn listed_paths(repo: &Path, target: DiffTarget) -> Vec<String> {
    let rows = listed_rows(repo, target);
    rows.into_iter().map(|row| row.path).collect()
}

/// Line endings that were committed or staged are a change of what the repository stores, also
/// where Git would take them out of the file on disk.
#[test]
fn line_endings_that_were_committed_or_staged_are_listed() {
    let on_windows = "one\r\ntwo\r\nthree\r\n";
    for rule in ["text", "text eol=lf"] {
        let dir = repo_with_rule(rule);
        let repo = dir.path();
        write(repo, "a.sh", on_windows);
        for target in [
            DiffTarget::BranchAndWorkingTree,
            DiffTarget::SinceLastReview,
            DiffTarget::UncommittedOnly,
        ] {
            let on_disk_only = listed_paths(repo, target.clone());
            assert!(on_disk_only.is_empty(), "{rule}: {target:?}");
        }

        stage_as_it_is(repo, "a.sh", on_windows);
        for target in [
            DiffTarget::BranchAndWorkingTree,
            DiffTarget::SinceLastReview,
            DiffTarget::UncommittedOnly,
        ] {
            let staged = listed_paths(repo, target.clone());
            assert_eq!(staged, ["a.sh"], "{rule}, staged: {target:?}");
        }

        git(repo, &["commit", "-m", "line endings"]);
        for target in [
            DiffTarget::BranchAndWorkingTree,
            DiffTarget::SinceLastReview,
            DiffTarget::CommittedOnly,
        ] {
            let committed = listed_paths(repo, target.clone());
            assert_eq!(committed, ["a.sh"], "{rule}, committed: {target:?}");
        }
    }
}

/// A file with other line endings on disk stays listed when anything else about it differs in
/// what is staged, or when Git was told not to look at the file on disk.
#[test]
fn line_endings_hide_nothing_else_that_was_staged() {
    type Step = fn(&Path);
    let steps: [(&str, Step); 5] = [
        ("executable", |repo| {
            git(repo, &["update-index", "--chmod=+x", "a.sh"]);
        }),
        ("taken out of the index", |repo| {
            git(repo, &["rm", "--cached", "a.sh"]);
        }),
        ("only announced", |repo| {
            git(repo, &["rm", "--cached", "a.sh"]);
            git(repo, &["add", "--intent-to-add", "a.sh"]);
        }),
        ("not looked at", |repo| {
            stage_as_it_is(repo, "a.sh", "one\n2\nthree\n");
            git(repo, &["commit", "-m", "change"]);
            git(repo, &["update-index", "--assume-unchanged", "a.sh"]);
        }),
        ("left out of the checkout", |repo| {
            stage_as_it_is(repo, "a.sh", "one\n2\nthree\n");
            git(repo, &["commit", "-m", "change"]);
            git(repo, &["update-index", "--skip-worktree", "a.sh"]);
        }),
    ];
    for (name, step) in steps {
        let dir = repo_with_rule("text");
        let repo = dir.path();
        write(repo, "a.sh", "one\r\ntwo\r\nthree\r\n");
        step(repo);
        let listed = listed_paths(repo, DiffTarget::BranchAndWorkingTree);
        assert_eq!(listed, ["a.sh"], "{name}");
    }
}

/// The executable bit of the file on disk counts where Git looks at it.
#[cfg(unix)]
#[test]
fn line_endings_do_not_hide_a_file_that_was_made_executable() {
    use std::os::unix::fs::PermissionsExt;

    let dir = repo_with_rule("text");
    let repo = dir.path();
    write(repo, "a.sh", "one\r\ntwo\r\nthree\r\n");
    let executable = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(repo.join("a.sh"), executable).unwrap();
    let listed = || listed_paths(repo, DiffTarget::UncommittedOnly);
    git(repo, &["config", "core.fileMode", "true"]);
    assert_eq!(listed(), ["a.sh"]);
    git(repo, &["config", "core.fileMode", "false"]);
    assert!(listed().is_empty());
    // Git looks at it unless it is told not to.
    git(repo, &["config", "--unset", "core.fileMode"]);
    assert_eq!(listed(), ["a.sh"]);
    // What cannot be read says nothing, whatever the bit is.
    let not_executable = std::fs::Permissions::from_mode(0o644);
    std::fs::set_permissions(repo.join("a.sh"), not_executable).unwrap();
    assert!(listed().is_empty());
    git(repo, &["config", "core.fileMode", "perhaps"]);
    assert_eq!(listed(), ["a.sh"]);
}

/// A directory that became a file leaves the files it held without a place on disk. Looking
/// for them is no error: they are deleted, and the file that took the directory's name is
/// added.
#[test]
fn a_directory_replaced_by_a_file_is_listed_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "core.autocrlf", "false"]);
    write(repo, "p/x.rs", source("x", 6, &[]));
    write(repo, "q/y.rs", source("y", 9, &[]));
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "base"]);
    git(repo, &["checkout", "-b", "feat"]);
    // In a commit.
    std::fs::remove_dir_all(repo.join("p")).unwrap();
    write(repo, "p", "now a file\n");
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-m", "p is a file"]);

    let described = |rows: &[FileChangeStat]| -> Vec<(String, String, usize, usize)> {
        rows.iter()
            .map(|r| (r.path.clone(), kind(r), r.additions, r.deletions))
            .collect()
    };
    let committed = vec![
        ("p".to_string(), "added".to_string(), 1, 0),
        ("p/x.rs".to_string(), "deleted".to_string(), 0, 6),
    ];
    assert_eq!(
        described(&listed_rows(repo, DiffTarget::CommittedOnly)),
        committed
    );
    assert_eq!(
        described(&listed_rows(repo, DiffTarget::BranchAndWorkingTree)),
        committed
    );
    assert!(listed_rows(repo, DiffTarget::UncommittedOnly).is_empty());

    // And in the working tree only.
    std::fs::remove_dir_all(repo.join("q")).unwrap();
    write(repo, "q", "a file too\nof two lines\n");
    let uncommitted = vec![
        ("q".to_string(), "added".to_string(), 2, 0),
        ("q/y.rs".to_string(), "deleted".to_string(), 0, 9),
    ];
    assert_eq!(
        described(&listed_rows(repo, DiffTarget::UncommittedOnly)),
        uncommitted
    );
    let mut all = committed.clone();
    all.extend(uncommitted);
    assert_eq!(
        described(&listed_rows(repo, DiffTarget::BranchAndWorkingTree)),
        all
    );
}

/// A row says itself where its two sides are, so rows are completed as what they are even
/// when the workspace has moved on to another mode meanwhile (a switch that overtook the
/// request for their stats).
#[test]
fn rows_are_completed_as_what_they_are_whatever_the_workspace_reviews_now() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    build_repo(repo);
    let mut ws =
        ReviewWorkspace::open(repo, Some("main"), DiffTarget::BranchAndWorkingTree).unwrap();
    let mut working_tree_rows = rows_of(&ws.load_change_list().unwrap().0);
    assert!(working_tree_rows.iter().all(|r| r.stats_pending));

    ws.target = DiffTarget::CommittedOnly;
    ws.reload(Some("main")).unwrap();
    let mut committed_rows = rows_of(&ws.load_change_list().unwrap().0);
    ws.complete_stats(&mut working_tree_rows).unwrap();
    assert_rows(
        "working tree rows, completed in committed mode",
        &render(&working_tree_rows),
        BRANCH_AND_WORKING_TREE,
    );

    ws.target = DiffTarget::UncommittedOnly;
    ws.reload(Some("main")).unwrap();
    ws.complete_stats(&mut committed_rows).unwrap();
    assert_rows(
        "committed rows, completed in uncommitted mode",
        &render(&committed_rows),
        COMMITTED_ONLY,
    );
}

/// A path that is not valid UTF-8 has no row in a listing that includes the working tree
/// (it never had one: no name finds it again on disk), and does not fail the listing. The
/// committed listing shows it under its lossy name, as before.
#[cfg(unix)]
#[test]
fn a_path_that_is_not_utf8_does_not_fail_the_working_tree_listing() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "core.autocrlf", "false"]);
    write(repo, "plain.rs", source("plain", 3, &[]));
    git(repo, &["add", "."]);

    // Straight into the index: not every file system can hold such a name.
    let add_entry = |content: &str| {
        write(repo, "blob.tmp", content);
        let out = Command::new("git")
            .args(["hash-object", "-w", "blob.tmp"])
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(out.status.success());
        std::fs::remove_file(repo.join("blob.tmp")).unwrap();
        let oid = String::from_utf8(out.stdout).unwrap();
        let mut info = format!("100644,{},", oid.trim()).into_bytes();
        info.extend_from_slice(b"n\xff.rs");
        let out = Command::new("git")
            .arg("update-index")
            .arg("--add")
            .arg("--cacheinfo")
            .arg(OsString::from_vec(info))
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    add_entry("one\n");
    git(repo, &["commit", "-m", "base"]);
    git(repo, &["checkout", "-b", "feat"]);
    add_entry("one\ntwo\n");
    git(repo, &["commit", "-m", "change"]);

    let branch = listed_rows(repo, DiffTarget::BranchAndWorkingTree);
    assert!(branch.is_empty(), "{}", render(&branch));
    let committed = listed_rows(repo, DiffTarget::CommittedOnly);
    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].path, "n\u{fffd}.rs");
    assert_eq!((committed[0].additions, committed[0].deletions), (1, 0));
}
