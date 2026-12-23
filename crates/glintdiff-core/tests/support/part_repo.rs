//! A branch reviewed part by part: the repository and the steps the tests of marks share.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

use glintdiff_core::diff::DiffOptions;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::review_scope::{MarkOutcome, RangePart, ResolvedPart};
use glintdiff_core::store::ReviewStatus;
use glintdiff_core::{FocusedFileView, ReviewProgressSummary, ReviewWorkspace, ReviewedFileEntry};

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        // Nothing of the machine's own settings: a commit is not signed here.
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

pub struct Repo {
    _dir: tempfile::TempDir,
    pub path: PathBuf,
}

impl Repo {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        git(&path, &["init", "-b", "main"]);
        git(&path, &["config", "core.autocrlf", "false"]);
        let repo = Self { _dir: dir, path };
        repo.push("base", &[("a", &[]), ("b", &[]), ("c", &[])]);
        git(&repo.path, &["checkout", "-b", "feature"]);
        repo
    }

    /// Commits `files`, each 40 lines with the numbered ones changed.
    pub fn push(&self, message: &str, files: &[(&str, &[usize])]) -> String {
        for (name, changed) in files {
            let text: String = (1..=40)
                .map(|i| match changed.contains(&i) {
                    true => format!("{name} {i}: changed\n"),
                    false => format!("{name} {i}: as it was\n"),
                })
                .collect();
            std::fs::write(self.path.join(format!("{name}.txt")), text).unwrap();
        }
        git(&self.path, &["add", "."]);
        git(&self.path, &["commit", "-m", message]);
        git(&self.path, &["rev-parse", "HEAD"])
    }

    /// Runs `git` in the repository.
    pub fn git(&self, args: &[&str]) -> String {
        git(&self.path, args)
    }

    pub fn put(&self, name: &str, text: &str) {
        std::fs::write(self.path.join(name), text).unwrap();
    }

    /// Commits the working tree as it is.
    pub fn commit(&self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    pub fn open(&self, part: RangePart) -> ReviewWorkspace {
        let target = DiffTarget::Range {
            base: "main".into(),
            head: "feature".into(),
            name: None,
            part,
        };
        ReviewWorkspace::open(&self.path, None, target).unwrap()
    }
}

pub fn list(ws: &ReviewWorkspace) -> (Vec<ReviewedFileEntry>, ReviewProgressSummary) {
    ws.load_change_list().unwrap()
}

pub fn paths(ws: &ReviewWorkspace) -> Vec<String> {
    list(ws).0.into_iter().map(|e| e.stat.path).collect()
}

pub fn entry(ws: &ReviewWorkspace, path: &str) -> ReviewedFileEntry {
    let found = list(ws).0.into_iter().find(|e| e.stat.path == path);
    found.unwrap_or_else(|| panic!("{path} is not listed"))
}

pub fn view(ws: &ReviewWorkspace, path: &str) -> FocusedFileView {
    let stat = entry(ws, path).stat;
    ws.load_focused_file(&stat, &DiffOptions::default(), false)
        .unwrap()
}

pub fn mark(ws: &ReviewWorkspace, path: &str, status: ReviewStatus) -> MarkOutcome {
    let done = ws.mark_shown_file(&view(ws, path).change(), status);
    list(ws);
    done.unwrap()
}

pub fn publish(ws: &ReviewWorkspace) {
    let head = ws.context.head_oid.clone().unwrap();
    ws.store
        .note_head_finished(
            ws.session.id,
            &head,
            ws.context.merge_base_oid.as_deref(),
            true,
        )
        .unwrap();
}

pub fn start(ws: &ReviewWorkspace) -> Option<String> {
    match &ws.context.part {
        ResolvedPart::Since { head, .. } => Some(head.clone()),
        _ => None,
    }
}
