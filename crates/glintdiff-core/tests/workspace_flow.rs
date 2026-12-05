//! End-to-end integration tests for `glintdiff-core`:
//! - Iterative AI review loop (Reviewed -> AI follow-up edit -> Stale hunk + preserved Reviewed hunk)
//! - `Since Last Review Pass` interdiff against compressed SQLite snapshots
//! - Linked worktree shared `.git/glintdiff.db` via `git_common_dir`
//! - Structured Markdown / AI-prompt / JSON export

use std::path::Path;
use std::process::Command;

use glintdiff_core::ReviewWorkspace;
use glintdiff_core::autolinks::Autolink;
use glintdiff_core::classify::TriageBucket;
use glintdiff_core::diff::DiffOptions;
use glintdiff_core::export::{ExportFormat, ExportOptions, render_export};
use glintdiff_core::git::DiffTarget;
use glintdiff_core::references::{IssuePin, ReferenceKind, ReferenceSource};
use glintdiff_core::store::{
    AnchorKind, AuthorKind, DerivedStatus, DiffSide, NewComment, ReviewStatus,
};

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

#[test]
fn iterative_ai_review_loop_stale_hunks_interdiff_and_export() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();

    git(repo, &["init", "-b", "main"]);
    std::fs::create_dir_all(repo.join("src")).unwrap();

    // Create a file with two well-separated functions so edits create distinct hunks.
    let base_src = "\
// header 1
// header 2
// header 3
// header 4
// header 5
// header 6
// header 7
// header 8

pub fn first() -> i32 {
    1
}

// spacer 1
// spacer 2
// spacer 3
// spacer 4
// spacer 5
// spacer 6
// spacer 7
// spacer 8

pub fn second() -> i32 {
    2
}
";
    std::fs::write(repo.join("src/engine.rs"), base_src).unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "initial"]);

    // AI creates feature branch and modifies both functions.
    git(repo, &["checkout", "-b", "feat/ai-pass"]);
    let pass1_src = base_src
        .replace("    1\n", "    10\n")
        .replace("    2\n", "    20\n");
    std::fs::write(repo.join("src/engine.rs"), &pass1_src).unwrap();

    let mut ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let (entries, summary) = ws.load_file_entries().unwrap();
    assert_eq!(summary.total_files, 1);
    assert_eq!(entries[0].status, DerivedStatus::Unreviewed);
    assert_eq!(entries[0].effective_bucket, TriageBucket::Source);

    // Focus file, verify 2 hunks + 2 modified AST symbols, and mark whole file Reviewed.
    let focused = ws
        .load_focused_file(&entries[0].stat, &DiffOptions::default(), false)
        .unwrap();
    assert_eq!(focused.diff.hunks.len(), 2);
    assert_eq!(focused.changed_symbols.len(), 2);

    ws.mark_file_status(
        &entries[0].stat,
        Some(&focused.diff),
        focused.blobs.new_bytes.as_deref(),
        ReviewStatus::Reviewed,
    )
    .unwrap();

    let (entries_after_review, summary_after) = ws.load_file_entries().unwrap();
    assert_eq!(entries_after_review[0].status, DerivedStatus::Reviewed);
    assert_eq!(summary_after.reviewed_files, 1);

    // Add a review comment on `second()`.
    let comment = ws
        .store
        .add_comment(&NewComment {
            session_id: ws.session.id,
            path: Some("src/engine.rs".into()),
            anchor_kind: AnchorKind::Line,
            side: DiffSide::New,
            start_line: Some(16),
            end_line: Some(16),
            hunk_hash: Some(focused.diff.hunks[1].hunk_hash.clone()),
            label: "change".into(),
            blocking: false,
            body: "Return 42 instead of 20".into(),
            snippet: focused.diff.snippet_for_hunk(1, 6),
        })
        .unwrap();

    // AI does a follow-up edit touching ONLY `second()` (and adds a blank line above `first()`
    // to prove line-number shifts don't invalidate hunk 0!).
    let pass2_src = format!(
        "// extra header line\n{}",
        pass1_src.replace("    20\n", "    42\n")
    );
    std::fs::write(repo.join("src/engine.rs"), &pass2_src).unwrap();
    ws.store
        .add_reply(
            comment.id,
            AuthorKind::Agent,
            "agent",
            "Updated second() to return 42",
        )
        .unwrap();
    ws.store.mark_comment_addressed(comment.id).unwrap();

    ws.reload(None).unwrap();
    let (entries_p2, summary_p2) = ws.load_file_entries().unwrap();
    assert_eq!(entries_p2[0].status, DerivedStatus::Stale);
    assert_eq!(entries_p2[0].effective_bucket, TriageBucket::StaleOrFlagged);
    assert_eq!(summary_p2.stale_files, 1);
    assert_eq!(summary_p2.addressed_comments, 1);

    // Inspect focused file: hunk 1 (first()) stayed Reviewed despite line shift, while the
    // new header hunk and modified second() hunk are Stale!
    let focused_p2 = ws
        .load_focused_file(&entries_p2[0].stat, &DiffOptions::default(), false)
        .unwrap();
    assert!(focused_p2.hunk_progress.reviewed_hunks >= 1);
    assert!(focused_p2.hunk_progress.stale_hunks >= 1);

    // Switch to `Since Last Review Pass`: interdiff shows ONLY what changed since pass1!
    ws.target = DiffTarget::SinceLastReview;
    let (inter_entries, _) = ws.load_file_entries().unwrap();
    assert_eq!(inter_entries.len(), 1);
    let inter_focused = ws
        .load_focused_file(&inter_entries[0].stat, &DiffOptions::default(), false)
        .unwrap();
    assert!(inter_focused.blobs.old_text.contains("20"));
    assert!(inter_focused.blobs.new_text.contains("42"));

    // Verify exports (Markdown, AI Prompt, JSON).
    let comments = ws.store.list_comments(ws.session.id, None).unwrap();
    let file_pairs: Vec<_> = entries_p2.iter().map(|e| (&e.stat, e.status)).collect();
    let external = ws.load_cached_external_context().unwrap();

    let md = render_export(
        &ws.context,
        &file_pairs,
        &comments,
        &external,
        &ExportOptions::default(),
    )
    .unwrap();
    assert!(md.contains("Return 42 instead of 20"));
    assert!(md.contains("src/engine.rs"));
    // The text formats write the label in front, the way a comment is typed.
    let label = &comments[0].label;
    assert!(md.contains(&format!("- **{label}:** (addressed)")), "{md}");

    let ai = render_export(
        &ws.context,
        &file_pairs,
        &comments,
        &external,
        &ExportOptions {
            format: ExportFormat::AiPrompt,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(ai.contains("Code Review Feedback to Address"));

    let json = render_export(
        &ws.context,
        &file_pairs,
        &comments,
        &external,
        &ExportOptions {
            format: ExportFormat::Json,
            ..Default::default()
        },
    )
    .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["branch"], "feat/ai-pass");
    assert_eq!(parsed["comments"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["comments"][0]["label"], comments[0].label.as_str());
    assert_eq!(parsed["comments"][0]["blocking"], comments[0].blocking);
    assert!(parsed["comments"][0].get("tag").is_none());
}

#[test]
fn linked_worktree_shares_sqlite_store_in_git_common_dir() {
    let dir = tempfile::tempdir().unwrap();
    let main_repo = dir.path().join("main-repo");
    let wt_repo = dir.path().join("linked-wt");
    std::fs::create_dir_all(&main_repo).unwrap();

    git(&main_repo, &["init", "-b", "main"]);
    std::fs::write(main_repo.join("app.rs"), "fn main() {}\n").unwrap();
    git(&main_repo, &["add", "."]);
    git(&main_repo, &["commit", "-m", "init"]);
    git(
        &main_repo,
        &[
            "worktree",
            "add",
            "-b",
            "feat/wt-test",
            wt_repo.to_str().unwrap(),
        ],
    );

    let ws_main =
        ReviewWorkspace::open(&main_repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let ws_wt = ReviewWorkspace::open(&wt_repo, None, DiffTarget::BranchAndWorkingTree).unwrap();

    // Canonicalize because macOS `/var` -> `/private/var`.
    assert_eq!(
        std::fs::canonicalize(ws_main.git.git_common_dir()).unwrap(),
        std::fs::canonicalize(ws_wt.git.git_common_dir()).unwrap(),
    );
    assert!(ws_wt.git.git_common_dir().join("glintdiff.db").exists());
}

#[test]
fn base_resolution_cascade_and_binary_file_triage() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();

    git(repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("root.txt"), "base\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "main init"]);

    // Create a second base branch `develop`
    git(repo, &["checkout", "-b", "develop"]);
    std::fs::write(repo.join("dev.txt"), "develop\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "develop commit"]);

    // Feature branch off `develop` with a binary PNG-like asset
    git(repo, &["checkout", "-b", "feat/binary-asset"]);
    std::fs::write(
        repo.join("icon.bin"),
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR",
    )
    .unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "add binary asset"]);

    // 1. Explicit --base develop resolves to develop and sees only icon.bin
    let ws =
        ReviewWorkspace::open(repo, Some("develop"), DiffTarget::BranchAndWorkingTree).unwrap();
    assert_eq!(ws.context.base_ref, "develop");
    let (entries, _) = ws.load_file_entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].stat.is_binary);
    assert_eq!(entries[0].base_bucket, TriageBucket::GeneratedOrBinary);

    // Loading focused binary file succeeds cleanly with empty text diff
    let focused = ws
        .load_focused_file(&entries[0].stat, &DiffOptions::default(), false)
        .unwrap();
    assert!(focused.diff.is_binary);
    assert!(focused.diff.hunks.is_empty());

    // 2. Saving per-branch base override in SQLite is honored when cli_base is None
    ws.store
        .set_base_ref_override(ws.session.id, Some("develop"))
        .unwrap();
    drop(ws);

    let ws_reopened = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    assert_eq!(ws_reopened.context.base_ref, "develop");
}

#[test]
fn a_row_without_lines_says_so_and_counts_its_comments() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("notes.txt"), "one\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "initial"]);
    git(repo, &["checkout", "-b", "feat/assets"]);
    std::fs::write(repo.join("notes.txt"), "one\ntwo\n").unwrap();
    std::fs::write(repo.join("icon.bin"), b"\x89PNG\r\n\x1a\n\x00\x00").unwrap();
    // A text file over the size cap.
    let big: String = (0..300_000).map(|i| format!("line {i}\n")).collect();
    assert!(big.len() > glintdiff_core::MAX_FILE_BYTES);
    std::fs::write(repo.join("big.txt"), big).unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "assets"]);

    let ws = open(repo);
    let (entries, _) = ws.load_file_entries().unwrap();
    let load = |path: &str, allow_large: bool| {
        let stat = &entries.iter().find(|e| e.stat.path == path).unwrap().stat;
        ws.load_focused_file(stat, &DiffOptions::default(), allow_large)
            .unwrap()
    };
    assert!(!load("notes.txt", false).has_no_lines());
    assert!(load("icon.bin", false).has_no_lines());
    assert!(load("big.txt", false).has_no_lines());
    assert!(!load("big.txt", true).has_no_lines(), "loaded whole");

    // The note counts every comment of the row and says how many are settled.
    assert_eq!(load("icon.bin", false).comments_note(), None);
    let comment = |line: Option<u32>| {
        ws.store
            .add_comment(&NewComment {
                session_id: ws.session.id,
                path: Some("icon.bin".into()),
                anchor_kind: if line.is_some() {
                    AnchorKind::Line
                } else {
                    AnchorKind::File
                },
                side: DiffSide::New,
                start_line: line,
                end_line: line,
                hunk_hash: None,
                label: "change".into(),
                blocking: false,
                body: "Why is this here?".into(),
                snippet: None,
            })
            .unwrap()
            .id
    };
    let first = comment(None);
    assert_eq!(
        load("icon.bin", false).comments_note().as_deref(),
        Some("1 comment on this file")
    );
    // A comment stored on a line of a file that has none is still one of the row's.
    let second = comment(Some(1));
    ws.store.mark_comment_addressed(first).unwrap();
    assert_eq!(
        load("icon.bin", false).comments_note().as_deref(),
        Some("2 comments on this file")
    );
    ws.store.resolve_comment_by_human(second).unwrap();
    assert_eq!(
        load("icon.bin", false).comments_note().as_deref(),
        Some("2 comments on this file, 1 resolved")
    );
    assert_eq!(load("icon.bin", false).comments.len(), 2);
    assert_eq!(load("notes.txt", false).comments_note(), None);
}

/// Stages a submodule pointer: an index entry of mode 160000 naming a commit of another
/// repository. No submodule is cloned; the ids below exist nowhere.
fn gitlink(repo: &Path, path: &str, id: &str) {
    let info = format!("160000,{id},{path}");
    git(repo, &["update-index", "--add", "--cacheinfo", &info]);
}

const POINTER_1: &str = "1111111111111111111111111111111111111111";
const POINTER_2: &str = "2222222222222222222222222222222222222222";
const POINTER_3: &str = "3333333333333333333333333333333333333333";

#[test]
fn a_submodule_row_is_reviewed_goes_stale_and_is_exported() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();

    git(repo, &["init", "-b", "main"]);
    // A rule that would send the path to the collapsed "Generated" bucket if it were a file.
    std::fs::write(repo.join(".gitattributes"), "vendor/** linguist-vendored\n").unwrap();
    std::fs::write(repo.join("lib.rs"), "pub fn one() {}\n").unwrap();
    git(repo, &["add", "."]);
    gitlink(repo, "vendor/dep", POINTER_1);
    gitlink(repo, "vendor/gone", POINTER_1);
    git(repo, &["commit", "-m", "initial"]);

    git(repo, &["checkout", "-b", "feat/bump"]);
    gitlink(repo, "vendor/dep", POINTER_2);
    git(repo, &["update-index", "--force-remove", "vendor/gone"]);
    git(repo, &["commit", "-m", "bump dep, drop gone"]);

    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let (entries, summary) = ws.load_file_entries().unwrap();
    let paths: Vec<&str> = entries.iter().map(|e| e.stat.path.as_str()).collect();
    assert_eq!(paths, ["vendor/dep", "vendor/gone"]);
    assert_eq!(
        (
            summary.total_files,
            summary.total_additions,
            summary.total_deletions
        ),
        (2, 0, 0)
    );
    let dep = &entries[0];
    assert_eq!(dep.status, DerivedStatus::Unreviewed);
    // A dependency pointer goes with the build files, whatever `.gitattributes` says.
    assert_eq!(dep.base_bucket, TriageBucket::ConfigAndBuild);
    assert_eq!(dep.effective_bucket, TriageBucket::ConfigAndBuild);
    assert_eq!(
        dep.stat.submodule_summary().as_deref(),
        Some("submodule bumped 1111111..2222222")
    );

    // Focusing the row reads nothing: no blobs, no hunks, no symbols, no preview.
    let focused = ws
        .load_focused_file(&dep.stat, &DiffOptions::default(), false)
        .unwrap();
    assert!(focused.blobs.old_bytes.is_none() && focused.blobs.new_bytes.is_none());
    assert!(focused.diff.hunks.is_empty());
    assert!(!focused.diff.is_binary && !focused.diff.truncated);
    assert!(focused.changed_symbols.is_empty());
    assert!(focused.preview.old.is_none() && focused.preview.new.is_none());
    assert_eq!(focused.hunk_progress.total_hunks, 0);
    // Neither does asking for the path as a source file: there is no file there.
    let source = ws.load_source_file("vendor/dep", false).unwrap();
    assert!(source.blob.bytes.is_none());
    assert!(source.preview.is_none());

    // The row is marked reviewed the way a frontend does it for any row.
    let mark = |ws: &ReviewWorkspace, path: &str| {
        let (entries, _) = ws.load_file_entries().unwrap();
        let entry = entries.iter().find(|e| e.stat.path == path).unwrap();
        let focused = ws
            .load_focused_file(&entry.stat, &DiffOptions::default(), false)
            .unwrap();
        ws.mark_file_status(
            &entry.stat,
            Some(&focused.diff),
            focused.blobs.new_bytes.as_deref(),
            ReviewStatus::Reviewed,
        )
        .unwrap();
    };
    mark(&ws, "vendor/dep");
    mark(&ws, "vendor/gone");
    let (entries, summary) = ws.load_file_entries().unwrap();
    assert_eq!(entries[0].status, DerivedStatus::Reviewed);
    assert_eq!(entries[1].status, DerivedStatus::Reviewed);
    assert_eq!(summary.reviewed_files, 2);

    // It can carry a comment on the row as a whole; there are no lines to anchor one to.
    ws.store
        .add_comment(&NewComment {
            session_id: ws.session.id,
            path: Some("vendor/dep".into()),
            anchor_kind: AnchorKind::File,
            side: DiffSide::New,
            start_line: None,
            end_line: None,
            hunk_hash: None,
            label: "question".into(),
            blocking: false,
            body: "Does this bump include the security fix?".into(),
            snippet: None,
        })
        .unwrap();
    let (entries, _) = ws.load_file_entries().unwrap();
    assert_eq!(entries[0].open_comments, 1);
    let focused = ws
        .load_focused_file(&entries[0].stat, &DiffOptions::default(), false)
        .unwrap();
    assert_eq!(focused.comments.len(), 1);

    // Nothing moved since the review: "Since Last Review" has nothing to show.
    let since = ReviewWorkspace::open(repo, None, DiffTarget::SinceLastReview).unwrap();
    let (since_entries, _) = since.load_file_entries().unwrap();
    assert!(
        since_entries.is_empty(),
        "{:?}",
        since_entries
            .iter()
            .map(|e| &e.stat.path)
            .collect::<Vec<_>>()
    );

    // The pointer moves again: the reviewed row goes stale, and the removed one stays reviewed.
    gitlink(repo, "vendor/dep", POINTER_3);
    let (entries, summary) = ws.load_file_entries().unwrap();
    assert_eq!(entries[0].status, DerivedStatus::Stale);
    assert_eq!(entries[0].effective_bucket, TriageBucket::StaleOrFlagged);
    assert_eq!(entries[1].status, DerivedStatus::Reviewed);
    assert_eq!((summary.stale_files, summary.reviewed_files), (1, 1));
    assert_eq!(
        entries[0].stat.submodule_summary().as_deref(),
        Some("submodule bumped 1111111..3333333")
    );

    // "Since Last Review" shows the move since the commit that was reviewed, and only that.
    let (since_entries, _) = since.load_file_entries().unwrap();
    assert_eq!(since_entries.len(), 1);
    assert_eq!(since_entries[0].stat.path, "vendor/dep");
    assert_eq!(
        since_entries[0].stat.submodule_summary().as_deref(),
        Some("submodule bumped 2222222..3333333")
    );
    let since_focused = since
        .load_focused_file(&since_entries[0].stat, &DiffOptions::default(), false)
        .unwrap();
    assert!(since_focused.diff.hunks.is_empty());
    assert!(since_focused.blobs.old_bytes.is_none());

    // Every export format names the row and both commit ids.
    let comments = ws.store.list_comments(ws.session.id, None).unwrap();
    let external = ws.load_cached_external_context().unwrap();
    let files: Vec<_> = entries.iter().map(|e| (&e.stat, e.status)).collect();
    let export = |format: ExportFormat| {
        let opts = ExportOptions {
            format,
            ..ExportOptions::default()
        };
        render_export(&ws.context, &files, &comments, &external, &opts).unwrap()
    };
    for format in [ExportFormat::Markdown, ExportFormat::AiPrompt] {
        let text = export(format);
        assert!(text.contains("### Submodules\n\n"), "{text}");
        assert!(
            text.contains("- `vendor/dep` [stale] (submodule bumped 1111111..3333333)\n"),
            "{text}"
        );
        assert!(
            text.contains("- `vendor/gone` [reviewed] (submodule removed (was 1111111))\n"),
            "{text}"
        );
        // The same sentence stands in for line counts where the row needs attention.
        assert!(
            text.contains(
                "### Files Needing Attention\n\n\
                 - `vendor/dep` [stale] (submodule bumped 1111111..3333333)\n"
            ),
            "{text}"
        );
        assert!(text.contains("### `vendor/dep`"), "{text}");
        assert!(text.contains("file-level"), "{text}");
    }
    let json: serde_json::Value = serde_json::from_str(&export(ExportFormat::Json)).unwrap();
    assert_eq!(json["files"][0]["path"], "vendor/dep");
    assert_eq!(json["files"][0]["kind"], "S");
    assert_eq!(json["files"][0]["submodule"]["old_commit"], POINTER_1);
    assert_eq!(json["files"][0]["submodule"]["new_commit"], POINTER_3);
    assert_eq!(json["files"][1]["submodule"]["old_commit"], POINTER_1);
    assert!(json["files"][1]["submodule"]["new_commit"].is_null());

    // Reviewing it again at the new commit settles it.
    mark(&ws, "vendor/dep");
    let (entries, _) = ws.load_file_entries().unwrap();
    assert_eq!(entries[0].status, DerivedStatus::Reviewed);
    let (since_entries, _) = since.load_file_entries().unwrap();
    assert!(since_entries.is_empty());
}

/// A path that changes between a file and a submodule is one row: the file's, carrying the
/// pointer. Review state and exports treat it as the file it is and name both halves.
#[test]
fn a_file_replaced_by_a_submodule_and_the_reverse_are_reviewed_as_one_row_each() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();

    git(repo, &["init", "-b", "main"]);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/tool.rs"), "pub fn tool() {}\n").unwrap();
    git(repo, &["add", "."]);
    gitlink(repo, "src/dep.rs", POINTER_1);
    git(repo, &["commit", "-m", "initial"]);

    git(repo, &["checkout", "-b", "feat/swap"]);
    std::fs::remove_file(repo.join("src/tool.rs")).unwrap();
    git(repo, &["update-index", "--force-remove", "src/tool.rs"]);
    gitlink(repo, "src/tool.rs", POINTER_1);
    git(repo, &["update-index", "--force-remove", "src/dep.rs"]);
    std::fs::write(repo.join("src/dep.rs"), "pub fn dep() -> u8 {\n    1\n}\n").unwrap();
    git(repo, &["add", "src/dep.rs"]);
    git(repo, &["commit", "-m", "swap"]);

    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let (entries, summary) = ws.load_file_entries().unwrap();
    let rows: Vec<(&str, &str, Option<String>)> = entries
        .iter()
        .map(|e| {
            (
                e.stat.path.as_str(),
                e.stat.kind.badge(),
                e.stat.submodule_summary(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (
                "src/dep.rs",
                "A",
                Some("file added, submodule removed (was 1111111)".to_string())
            ),
            (
                "src/tool.rs",
                "D",
                Some("file deleted, submodule added at 1111111".to_string())
            ),
        ]
    );
    assert_eq!((summary.total_additions, summary.total_deletions), (3, 1));
    // Each is classified as the file it is.
    assert_eq!(entries[0].base_bucket, TriageBucket::Source);
    assert_eq!(entries[1].base_bucket, TriageBucket::Source);

    // The file half has its lines, hunks and symbols like any file.
    let added = ws
        .load_focused_file(&entries[0].stat, &DiffOptions::default(), false)
        .unwrap();
    assert_eq!(added.diff.hunks.len(), 1);
    assert_eq!(added.diff.additions, 3);
    assert_eq!(added.changed_symbols.len(), 1);
    let deleted = ws
        .load_focused_file(&entries[1].stat, &DiffOptions::default(), false)
        .unwrap();
    assert_eq!(deleted.diff.hunks.len(), 1);
    assert_eq!(deleted.diff.deletions, 1);

    // Reviewed as one row; it goes stale when the pointer half moves.
    ws.mark_file_status(
        &entries[1].stat,
        Some(&deleted.diff),
        deleted.blobs.new_bytes.as_deref(),
        ReviewStatus::Reviewed,
    )
    .unwrap();
    let (entries, _) = ws.load_file_entries().unwrap();
    assert_eq!(entries[1].status, DerivedStatus::Reviewed);
    gitlink(repo, "src/tool.rs", POINTER_2);
    let (entries, _) = ws.load_file_entries().unwrap();
    assert_eq!(entries[1].status, DerivedStatus::Stale);
    assert_eq!(
        entries[1].stat.submodule_summary().as_deref(),
        Some("file deleted, submodule added at 2222222")
    );

    let external = ws.load_cached_external_context().unwrap();
    let files: Vec<_> = entries.iter().map(|e| (&e.stat, e.status)).collect();
    let markdown = render_export(
        &ws.context,
        &files,
        &[],
        &external,
        &ExportOptions::default(),
    )
    .unwrap();
    assert!(
        markdown.contains(
            "### Submodules\n\n\
             - `src/dep.rs` [unreviewed] (+3 / -0, file added, submodule removed (was 1111111))\n\
             - `src/tool.rs` [stale] (+0 / -1, file deleted, submodule added at 2222222)\n"
        ),
        "{markdown}"
    );
    let opts = ExportOptions {
        format: ExportFormat::Json,
        ..ExportOptions::default()
    };
    let json: serde_json::Value =
        serde_json::from_str(&render_export(&ws.context, &files, &[], &external, &opts).unwrap())
            .unwrap();
    assert_eq!(json["files"][0]["kind"], "A");
    assert_eq!(json["files"][0]["submodule"]["old_commit"], POINTER_1);
    assert_eq!(json["files"][1]["kind"], "D");
    assert_eq!(json["files"][1]["submodule"]["new_commit"], POINTER_2);
}

/// "Since Last Review" compares a path with what it was when it was reviewed. When that was
/// a submodule pointer and the path is a file now, or the reverse, the two are different
/// things: the row is listed whole, never as a line diff against a commit id.
#[test]
fn since_last_review_never_compares_a_file_with_a_pointer() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("lib.rs"), "pub fn one() {}\n").unwrap();
    git(repo, &["add", "."]);
    gitlink(repo, "was-dep", POINTER_1);
    git(repo, &["commit", "-m", "initial"]);
    git(repo, &["checkout", "-b", "feat/kinds"]);
    gitlink(repo, "dep", POINTER_1);
    std::fs::write(repo.join("notes.txt"), "one\ntwo\n").unwrap();
    git(repo, &["update-index", "--force-remove", "was-dep"]);
    std::fs::write(repo.join("was-dep"), "a file\nof two lines\n").unwrap();
    git(repo, &["add", "notes.txt", "was-dep"]);
    git(repo, &["commit", "-m", "add a submodule and a file"]);

    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let since = ReviewWorkspace::open(repo, None, DiffTarget::SinceLastReview).unwrap();
    let review_all = || {
        let (entries, _) = ws.load_file_entries().unwrap();
        for entry in &entries {
            let focused = ws
                .load_focused_file(&entry.stat, &DiffOptions::default(), false)
                .unwrap();
            ws.mark_file_status(
                &entry.stat,
                Some(&focused.diff),
                focused.blobs.new_bytes.as_deref(),
                ReviewStatus::Reviewed,
            )
            .unwrap();
        }
    };
    let listed = || {
        let (entries, _) = since.load_file_entries().unwrap();
        entries
            .into_iter()
            .map(|e| {
                let summary = e.stat.submodule_summary();
                (e.stat.path.clone(), e.stat.kind.badge(), summary, e.stat)
            })
            .collect::<Vec<_>>()
    };
    let rows = |listed: &[(String, &'static str, Option<String>, _)]| {
        listed
            .iter()
            .map(|(path, badge, summary, _)| (path.clone(), *badge, summary.clone()))
            .collect::<Vec<_>>()
    };

    // Everything is reviewed as it is: nothing is left to show, including the file that
    // took the place of a submodule.
    review_all();
    assert_eq!(rows(&listed()), []);

    // The submodule becomes a file and the file becomes a submodule.
    git(repo, &["update-index", "--force-remove", "dep"]);
    std::fs::write(repo.join("dep"), "pub fn dep() {}\n").unwrap();
    std::fs::remove_file(repo.join("notes.txt")).unwrap();
    git(repo, &["update-index", "--force-remove", "notes.txt"]);
    gitlink(repo, "notes.txt", POINTER_2);
    // And the file that replaced a submodule gets a third line.
    std::fs::write(repo.join("was-dep"), "a file\nof two lines\nand a third\n").unwrap();

    let now = listed();
    assert_eq!(
        rows(&now),
        [
            // Reviewed as a pointer, a file now: listed whole, as the added file it is.
            ("dep".to_string(), "A", None),
            // Reviewed as a file, a pointer now: listed whole, as the pointer it is.
            (
                "notes.txt".to_string(),
                "S",
                Some("submodule added at 2222222".to_string())
            ),
            // A file then and now: only what changed since, like any file.
            ("was-dep".to_string(), "M", None),
        ]
    );
    let body = |index: usize| {
        let (_, _, _, stat): &(_, _, _, _) = &now[index];
        since
            .load_focused_file(stat, &DiffOptions::default(), false)
            .unwrap()
    };
    // The body of the file is the file, with no commit id as a removed line.
    let dep = body(0);
    assert_eq!((dep.diff.additions, dep.diff.deletions), (1, 0));
    assert!(dep.blobs.old_bytes.is_none());
    assert_eq!(dep.blobs.new_text, "pub fn dep() {}\n");
    // The pointer row has no lines at all.
    let notes = body(1);
    assert!(notes.diff.hunks.is_empty());
    assert!(notes.blobs.old_bytes.is_none() && notes.blobs.new_bytes.is_none());
    // The file's interdiff is its one new line.
    let was_dep = body(2);
    assert_eq!((was_dep.diff.additions, was_dep.diff.deletions), (1, 0));
    assert_eq!((now[2].3.additions, now[2].3.deletions), (1, 0));
}

/// A solid-colour PNG of the given pixel size.
fn png(width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![200u8; (width * height * 4) as usize];
    glintdiff_core::preview::encode_png(width, height, &pixels).unwrap()
}

#[test]
fn previews_are_decided_per_side_of_a_changed_file() {
    use glintdiff_core::preview::{ImageFormat, PreviewKind};

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("logo.png"), png(4, 2)).unwrap();
    std::fs::write(repo.join("big.png"), png(4, 2)).unwrap();
    std::fs::write(repo.join("README.md"), "# Old\n").unwrap();
    std::fs::write(repo.join("gone.md"), "# Gone\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "initial"]);

    git(repo, &["checkout", "-b", "feat/preview"]);
    std::fs::write(repo.join("logo.png"), png(8, 4)).unwrap();
    std::fs::write(repo.join("added.png"), png(16, 16)).unwrap();
    // Over the 2 MiB load limit: a valid PNG followed by padding the decoder never reads.
    let mut big = png(8, 4);
    big.resize(3 * 1024 * 1024, 0);
    std::fs::write(repo.join("big.png"), big).unwrap();
    // Over the 16 MiB image preview cap.
    let mut huge = png(8, 4);
    huge.resize(17 * 1024 * 1024, 0);
    std::fs::write(repo.join("huge.png"), huge).unwrap();
    std::fs::write(repo.join("big.txt"), vec![b'a'; 3 * 1024 * 1024]).unwrap();
    std::fs::write(repo.join("data.bin"), vec![0u8; 3 * 1024 * 1024]).unwrap();
    // Text under a picture's name, over the load limit: read for a preview, not shown as text.
    std::fs::write(repo.join("fake.png"), vec![b'a'; 3 * 1024 * 1024]).unwrap();
    // An SVG between the load limit and the image preview cap.
    let mut svg =
        String::from("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"4\">\n");
    while svg.len() < 3 * 1024 * 1024 {
        svg.push_str("<rect x=\"0\" y=\"0\" width=\"1\" height=\"1\"/>\n");
    }
    svg.push_str("</svg>\n");
    std::fs::write(repo.join("big.svg"), &svg).unwrap();
    // The same content under another type: no longer Markdown.
    git(repo, &["mv", "README.md", "README.txt"]);
    git(repo, &["rm", "-q", "gone.md"]);
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "change"]);

    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    let (entries, _) = ws.load_file_entries().unwrap();
    let focused = |path: &str, allow_large: bool| {
        let entry = entries
            .iter()
            .find(|e| e.stat.path == path)
            .unwrap_or_else(|| panic!("{path} not in {entries:?}"));
        ws.load_focused_file(&entry.stat, &DiffOptions::default(), allow_large)
            .unwrap()
    };

    // Changed image: both sides, each with its own header facts.
    let logo = focused("logo.png", false).preview;
    assert_eq!(logo.kind(), Some(PreviewKind::Image(ImageFormat::Png)));
    let (old, new) = (logo.old.as_ref().unwrap(), logo.new.as_ref().unwrap());
    assert_eq!(old.image.map(|i| (i.width, i.height)), Some((4, 2)));
    assert_eq!(new.image.map(|i| (i.width, i.height)), Some((8, 4)));
    assert!(logo.is_available());
    assert!(logo.describe_change().unwrap().starts_with("4×2 → 8×4 · "));

    // Added and deleted files have one side.
    let added = focused("added.png", false).preview;
    assert!(added.old.is_none() && added.new.is_some());
    let gone = focused("gone.md", false).preview;
    assert_eq!(gone.kind(), Some(PreviewKind::Markdown));
    assert!(gone.new.is_none() && gone.old.is_some());

    // An image over the 2 MiB load limit is read up to the image preview cap: it is a binary
    // file whose two sides both preview, with no "Load anyway".
    let big = focused("big.png", false);
    assert!(big.diff.is_binary && !big.diff.truncated);
    let (old, new) = (
        big.preview.old.as_ref().unwrap(),
        big.preview.new.as_ref().unwrap(),
    );
    assert!(old.is_available(), "{:?}", old.unavailable);
    assert_eq!(old.image.map(|i| (i.width, i.height)), Some((4, 2)));
    assert!(new.is_available(), "{:?}", new.unavailable);
    assert_eq!(new.byte_size, 3 * 1024 * 1024);
    assert!(big.preview.is_comparable());

    // Over the image preview cap it is not read, is still a binary file, and says why it has
    // no preview in the words of an image.
    let huge = focused("huge.png", false);
    assert!(huge.diff.is_binary, "an unread image is binary by its name");
    assert!(huge.blobs.new_bytes.is_none());
    let reason = huge
        .preview
        .new
        .as_ref()
        .unwrap()
        .unavailable
        .clone()
        .unwrap();
    assert_eq!(
        reason,
        "image is 17.0 MiB; previews are limited to 16.0 MiB"
    );

    // Text over the load limit is cut off as before.
    let text = focused("big.txt", false);
    assert!(text.diff.truncated && !text.diff.is_binary);
    assert!(text.blobs.new_text.is_empty());
    let text = focused("big.txt", true);
    assert!(!text.diff.truncated);
    assert_eq!(text.blobs.new_text.len(), 3 * 1024 * 1024);
    // Another binary file over it, on disk, is seen to be binary from its first bytes.
    let data = focused("data.bin", false);
    assert!(data.diff.is_binary, "{:?}", data.diff);

    // Renamed to a type with no preview: what the file used to be is not offered.
    let renamed = focused("README.txt", false).preview;
    assert_eq!(renamed.kind(), None);
    assert!(renamed.old.is_none() && renamed.new.is_none());

    // The Source view of a path that does not exist has no preview either.
    assert!(
        ws.load_source_file("missing.md", false)
            .unwrap()
            .preview
            .is_none()
    );
    let source = ws.load_source_file("added.png", false).unwrap();
    assert!(source.preview.unwrap().is_available());
    // The Source view reads an image over the load limit whole, too.
    let source = ws.load_source_file("big.png", false).unwrap();
    assert!(source.blob.is_binary && !source.blob.truncated);
    assert!(source.preview.unwrap().is_available());
    let source = ws.load_source_file("big.txt", false).unwrap();
    assert!(source.blob.truncated && !source.blob.is_binary);

    // Text named like an image is read for its preview, which is not a picture, and its diff
    // is cut off like any other text over the load limit.
    let fake = focused("fake.png", false);
    assert!(!fake.diff.is_binary && fake.diff.truncated);
    assert!(fake.blobs.new_text.is_empty());
    let reason = fake.preview.new.as_ref().unwrap().unavailable.clone();
    let reason = reason.unwrap_or_default();
    assert!(reason.contains("not a readable PNG image"), "{reason}");
    let source = ws.load_source_file("fake.png", false).unwrap();
    assert!(source.blob.truncated && !source.blob.is_binary);

    // An SVG over the load limit previews without loading it by hand; its text is cut off.
    let svg = focused("big.svg", false);
    assert!(svg.diff.truncated && !svg.diff.is_binary);
    assert!(svg.blobs.new_text.is_empty());
    assert_eq!(svg.preview.kind(), Some(PreviewKind::Svg));
    let new = svg.preview.new.as_ref().unwrap();
    assert!(new.is_available(), "{:?}", new.unavailable);
    let source = ws.load_source_file("big.svg", false).unwrap();
    assert!(source.blob.truncated && !source.blob.is_binary);
    assert!(source.preview.unwrap().is_available());

    // A read that shares a budget reads no more than it has left: over it, nothing is read.
    let within = |path: &str, max: usize| {
        ws.git
            .read_repo_file_within(&ws.context, &ws.target, path, max)
            .unwrap()
    };
    let cut = within("big.png", 1024 * 1024);
    assert!(cut.bytes.is_none() && cut.truncated);
    assert_eq!(cut.size, 3 * 1024 * 1024);
    assert_eq!(
        within("big.png", 4 * 1024 * 1024).bytes.unwrap().len(),
        3 * 1024 * 1024
    );
    // Nor more than a picture is read up to without a budget.
    assert!(within("huge.png", usize::MAX).bytes.is_none());

    // The same from the object database: both sides are blobs.
    let committed = ReviewWorkspace::open(repo, None, DiffTarget::CommittedOnly).unwrap();
    let (entries, _) = committed.load_file_entries().unwrap();
    let load = |path: &str| {
        let entry = entries.iter().find(|e| e.stat.path == path).unwrap();
        committed
            .load_focused_file(&entry.stat, &DiffOptions::default(), false)
            .unwrap()
    };
    let big = load("big.png");
    assert!(big.diff.is_binary && !big.diff.truncated);
    assert!(big.preview.is_comparable());
    let huge = load("huge.png");
    assert!(huge.diff.is_binary && huge.blobs.new_bytes.is_none());
    assert!(load("big.txt").diff.truncated);
    // A binary blob over the load limit is not read, so it cannot be told from text.
    let data = load("data.bin");
    assert!(data.diff.truncated && !data.diff.is_binary);
    let source = committed.load_source_file("big.png", false).unwrap();
    assert!(source.preview.unwrap().is_available());
}

/// A repository on branch `feature/proj-1234-fix-login` whose only branch commit says
/// `Fixes #37` and `Refs: PROJ-77` in its body and mentions `UTF-8` in its subject.
fn issue_reference_repo(remote: Option<&str>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "initial"]);
    if let Some(url) = remote {
        git(repo, &["remote", "add", "origin", url]);
    }
    git(repo, &["checkout", "-b", "feature/proj-1234-fix-login"]);
    std::fs::write(repo.join("a.txt"), "two\n").unwrap();
    git(repo, &["add", "."]);
    git(
        repo,
        &[
            "commit",
            "-m",
            "Decode UTF-8 input",
            "-m",
            "Fixes #37\nRefs: PROJ-77",
        ],
    );
    dir
}

fn open(repo: &Path) -> ReviewWorkspace {
    ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap()
}

#[test]
fn the_review_issue_is_deduced_offline_from_branch_commits_and_patterns() {
    let dir = issue_reference_repo(Some("https://github.com/acme/widgets.git"));
    let ws = open(dir.path());
    assert_eq!(ws.context.commits.len(), 1);
    assert_eq!(ws.context.commits[0].summary, "Decode UTF-8 input");
    assert_eq!(ws.context.commits[0].body, "Fixes #37\nRefs: PROJ-77");

    // No pattern stored: the GitHub number resolves from the remote alone, and the
    // `PROJ-123` shape still counts (so `UTF-8` does too, as before).
    let plain = ws.load_cached_external_context().unwrap();
    let github = plain.references.iter().find(|r| r.key == "#37").unwrap();
    assert_eq!(github.kind, ReferenceKind::GitHub);
    assert_eq!(
        github.url.as_deref(),
        Some("https://github.com/acme/widgets/issues/37")
    );
    assert_eq!(github.sources, vec![ReferenceSource::CommitBody]);
    assert!(plain.issue_keys.contains(&"UTF-8".to_string()));
    assert_eq!(plain.issue_keys, ws.extract_branch_issue_keys(None));

    // With a pattern, the branch name names the primary issue and only real prefixes count.
    ws.store
        .upsert_autolink(&Autolink {
            key_prefix: "PROJ-".into(),
            url_template: "https://jira.example.com/browse/PROJ-<num>".into(),
            is_alphanumeric: false,
        })
        .unwrap();
    let ctx = ws.load_cached_external_context().unwrap();
    assert_eq!(ctx.issue_keys, ["PROJ-1234", "#37", "PROJ-77"]);
    let primary = ctx.primary_issue.as_ref().unwrap();
    assert_eq!(primary.key, "PROJ-1234");
    assert_eq!(
        primary.url.as_deref(),
        Some("https://jira.example.com/browse/PROJ-1234")
    );
    assert_eq!(primary.sources, vec![ReferenceSource::Branch]);
    assert!(!primary.pinned);
    assert_eq!(
        ctx.related_references()
            .map(|r| r.key.as_str())
            .collect::<Vec<_>>(),
        ["#37", "PROJ-77"]
    );
    assert!(ctx.pull_request.is_none());
    // The resolver that travels with the context links any text the same way.
    assert_eq!(
        ctx.links.linkify_markdown("see PROJ-5"),
        "see [PROJ-5](https://jira.example.com/browse/PROJ-5)"
    );

    // Exports carry the links and the sources.
    let (entries, _) = ws.load_file_entries().unwrap();
    let file_pairs: Vec<_> = entries.iter().map(|e| (&e.stat, e.status)).collect();
    let md = render_export(
        &ws.context,
        &file_pairs,
        &[],
        &ctx,
        &ExportOptions::default(),
    )
    .unwrap();
    assert!(
        md.contains(
            "- **Issue:** [PROJ-1234](https://jira.example.com/browse/PROJ-1234) \
             (from the branch name)"
        ),
        "{md}"
    );
    assert!(
        md.contains("[#37](https://github.com/acme/widgets/issues/37) (commit message)"),
        "{md}"
    );
    let json = render_export(
        &ws.context,
        &file_pairs,
        &[],
        &ctx,
        &ExportOptions {
            format: ExportFormat::Json,
            ..Default::default()
        },
    )
    .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["primary_issue"]["key"], "PROJ-1234");
    assert_eq!(parsed["primary_issue"]["sources"][0], "branch");
    assert_eq!(parsed["references"][1]["key"], "#37");
    assert_eq!(
        parsed["references"][1]["url"],
        "https://github.com/acme/widgets/issues/37"
    );
    assert_eq!(parsed["references"][1]["sources"][0], "commit_body");
}

#[test]
fn a_pinned_primary_issue_survives_reopening_the_repository() {
    let dir = issue_reference_repo(Some("git@github.com:acme/widgets.git"));
    {
        let ws = open(dir.path());
        ws.set_issue_pin(&IssuePin::Pinned("#37".into())).unwrap();
    }
    {
        let ws = open(dir.path());
        let ctx = ws.load_cached_external_context().unwrap();
        let primary = ctx.primary_issue.unwrap();
        assert_eq!(primary.key, "#37");
        assert!(primary.pinned);
        assert_eq!(ctx.issue_pin, IssuePin::Pinned("#37".into()));
        ws.set_issue_pin(&IssuePin::Cleared).unwrap();
    }
    {
        let ws = open(dir.path());
        let ctx = ws.load_cached_external_context().unwrap();
        assert_eq!(ctx.primary_issue, None);
        assert!(!ctx.references.is_empty());
        ws.set_issue_pin(&IssuePin::Auto).unwrap();
    }
    let ctx = open(dir.path()).load_cached_external_context().unwrap();
    assert!(!ctx.primary_issue.unwrap().pinned);
}

#[test]
fn a_remote_that_is_not_github_gives_numbers_no_link() {
    for remote in [None, Some("https://gitlab.com/acme/widgets.git")] {
        let dir = issue_reference_repo(remote);
        let ctx = open(dir.path()).load_cached_external_context().unwrap();
        assert!(!ctx.issue_keys.contains(&"#37".to_string()), "{remote:?}");
        assert!(ctx.references.iter().all(|r| r.url.is_none()), "{remote:?}");
    }
}
