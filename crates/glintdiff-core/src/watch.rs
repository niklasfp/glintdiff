//! Lightweight debounced filesystem + `.git` ref watcher.
//!
//! Signals `"Changes detected — press r to reload"` without ever mutating UI state or
//! shifting the user's reading viewport. Explicitly ignores `.git/glintdiff.db*` so
//! GlintDiff's own SQLite writes never cause self-triggered reload banners.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::error::{CoreError, Result};

/// Debounced dirty-flag watcher over a repository's working tree and `.git` refs.
pub struct DirtyWatcher {
    _watcher: RecommendedWatcher,
    dirty: Arc<AtomicBool>,
}

impl DirtyWatcher {
    /// Starts watching `workdir` and `git_dir` (for ref/HEAD/index updates) with `debounce`.
    pub fn start(workdir: &Path, git_dir: &Path, debounce: Duration) -> Result<Self> {
        let dirty = Arc::new(AtomicBool::new(false));
        let dirty_flag = Arc::clone(&dirty);
        let workdir_owned = workdir.to_path_buf();
        let git_dir_owned = git_dir.to_path_buf();

        let last_signal = std::sync::Mutex::new(Instant::now() - debounce);

        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else {
                return;
            };
            if !is_relevant_kind(&event.kind) {
                return;
            }
            if !event
                .paths
                .iter()
                .any(|p| is_relevant_path(p, &workdir_owned, &git_dir_owned))
            {
                return;
            }
            if let Ok(mut guard) = last_signal.lock()
                && guard.elapsed() >= debounce
            {
                *guard = Instant::now();
                dirty_flag.store(true, Ordering::Release);
            }
        })
        .map_err(|e| CoreError::Watch(e.to_string()))?;

        watcher
            .watch(workdir, RecursiveMode::Recursive)
            .map_err(|e| CoreError::Watch(e.to_string()))?;

        // If git_dir is outside workdir (e.g. linked worktree), watch it explicitly too.
        if !git_dir.starts_with(workdir) && git_dir.exists() {
            let _ = watcher.watch(git_dir, RecursiveMode::Recursive);
        }

        Ok(Self {
            _watcher: watcher,
            dirty,
        })
    }

    /// Returns `true` if repository changes have been detected since the last `clear()`.
    pub fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }

    /// Clears the dirty flag (called when the user presses `r` to reload).
    pub fn clear(&self) {
        self.dirty.store(false, Ordering::Release);
    }

    /// Returns an `Arc<AtomicBool>` handle for cheap lock-free polling from UI loops.
    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.dirty)
    }
}

fn is_relevant_kind(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    )
}

pub(crate) fn is_relevant_path(path: &Path, workdir: &Path, git_dir: &Path) -> bool {
    // Never trigger on GlintDiff's own SQLite database, WAL, SHM, or journal files.
    if let Some(name) = path.file_name().and_then(|s| s.to_str())
        && name.starts_with("glintdiff.db")
    {
        return false;
    }

    // Check if path is inside `.git`
    let rel_git = path.strip_prefix(git_dir).ok().or_else(|| {
        path.strip_prefix(workdir)
            .ok()
            .and_then(|r| r.strip_prefix(".git").ok())
    });

    if let Some(in_git) = rel_git {
        let s = in_git.to_string_lossy();
        // GlintDiff's own refs (fetched pull requests) are its own writes, like its database.
        // New commits of a pull request are reported by a sync, which asks its host.
        if s.starts_with("refs/glintdiff/") || s.starts_with("refs\\glintdiff\\") {
            return false;
        }
        // Only trigger on HEAD, index, MERGE_HEAD, refs/**
        return s == "HEAD"
            || s == "index"
            || s == "MERGE_HEAD"
            || s == "packed-refs"
            || s.starts_with("refs/")
            || s.starts_with("refs\\");
    }

    // Ignore common heavy build output directories inside workdir.
    if let Ok(rel) = path.strip_prefix(workdir) {
        for comp in rel.components() {
            if let std::path::Component::Normal(os) = comp
                && let Some(seg) = os.to_str()
                && matches!(seg, "target" | "node_modules" | ".git")
            {
                return false;
            }
        }
    }

    // Ignore editor swap/backup/lock/temp files and OS metadata so transient editor
    // probes never trigger false `"Changes detected"` reload banners.
    let path_buf: PathBuf = path.to_path_buf();
    if let Some(name) = path_buf.file_name().and_then(|s| s.to_str())
        && is_ignored_temp_filename(name)
    {
        return false;
    }

    true
}

fn is_ignored_temp_filename(name: &str) -> bool {
    name == "4913"
        || name == ".DS_Store"
        || name.starts_with(".#")
        || (name.starts_with('#') && name.ends_with('#') && name.len() > 2)
        || name.ends_with(".swp")
        || name.ends_with(".swo")
        || name.ends_with(".swn")
        || name.ends_with(".swx")
        || name.ends_with(".tmp")
        || name.ends_with('~')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_glintdiff_sqlite_wal_and_target_dir() {
        let wd = Path::new("/repo");
        let gd = Path::new("/repo/.git");

        assert!(!is_relevant_path(
            Path::new("/repo/.git/glintdiff.db"),
            wd,
            gd
        ));
        assert!(!is_relevant_path(
            Path::new("/repo/.git/glintdiff.db-wal"),
            wd,
            gd
        ));
        assert!(!is_relevant_path(
            Path::new("/repo/.git/glintdiff.db-shm"),
            wd,
            gd
        ));
        assert!(!is_relevant_path(
            Path::new("/repo/.git/objects/ab/cdef"),
            wd,
            gd
        ));
        assert!(!is_relevant_path(
            Path::new("/repo/target/debug/glintdiff"),
            wd,
            gd
        ));

        // A pull request fetched for review is GlintDiff's own write.
        assert!(!is_relevant_path(
            Path::new("/repo/.git/refs/glintdiff/pr/origin/7/head"),
            wd,
            gd
        ));

        assert!(is_relevant_path(Path::new("/repo/.git/HEAD"), wd, gd));
        assert!(is_relevant_path(
            Path::new("/repo/.git/refs/heads/main"),
            wd,
            gd
        ));
        assert!(is_relevant_path(Path::new("/repo/src/lib.rs"), wd, gd));
    }

    #[test]
    fn ignores_editor_swap_backup_and_temp_files() {
        let wd = Path::new("/repo");
        let gd = Path::new("/repo/.git");

        for ignored in [
            "/repo/src/.lib.rs.swp",
            "/repo/src/.lib.rs.swo",
            "/repo/src/.lib.rs.swn",
            "/repo/src/.lib.rs.swx",
            "/repo/src/lib.rs~",
            "/repo/src/.#lib.rs",
            "/repo/src/#lib.rs#",
            "/repo/src/4913",
            "/repo/src/lib.rs.tmp",
            "/repo/.DS_Store",
        ] {
            assert!(
                !is_relevant_path(Path::new(ignored), wd, gd),
                "expected {ignored} to be ignored"
            );
        }
    }
}
