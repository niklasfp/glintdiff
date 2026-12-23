//! What the local clones know about listed pull requests, with no network and no writes.
//!
//! The known repositories are scanned once per run, the first time it has rows to join: each
//! that is the working tree of a repository itself (the rule
//! [`crate::pull_request::repository_for`] applies) with its hosted remotes and where its review
//! database is. Then, for each row, the first of them that has the
//! row's repository as a Git remote by the rule of [`match_remote`] is its clone, the matched
//! remote's name is what the pull request is reviewed under, and [`ReviewStore::glance`] reads
//! the review of [`PullRequestKey::review_name`] from that clone's database: read-only, never
//! creating a database or a file next to one. A row whose repository has no clone among them
//! gets [`LocalFacts`] with `clone: None`.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::pull_request::{
    HostedRemote, PullRequestKey, hosted_remotes, match_remote, open_working_tree,
};
use crate::review_queue::{LocalFacts, QueueItemKey};
use crate::store::ReviewStore;

/// Where a join looks for clones.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalScan {
    /// The known working trees, the most recently opened first, which decides between several
    /// clones of one repository.
    pub repositories: Vec<PathBuf>,
    /// The `[github] host` setting, which stands in for a remote's host when a clone's remote
    /// URL uses an SSH alias, as [`match_remote`] takes it.
    pub host_override: Option<String>,
}

/// A known repository, as one scan found it.
struct KnownClone {
    path: PathBuf,
    remotes: Vec<HostedRemote>,
    repository: PathBuf,
    db: PathBuf,
}

/// The known repositories, scanned once, for any number of joins.
pub(crate) struct KnownClones {
    known: Vec<KnownClone>,
    host_override: Option<String>,
}

/// The local facts of each of `keys`, in their order.
pub fn join(keys: &[QueueItemKey], scan: &LocalScan) -> Vec<(QueueItemKey, LocalFacts)> {
    KnownClones::scan_until(scan, &|| false)
        .and_then(|clones| clones.join_until(keys, &|| false))
        .unwrap_or_default()
}

impl KnownClones {
    /// Scans the repositories of `scan`, given up between two of them once `stopped` says so:
    /// `None` then.
    pub(crate) fn scan_until(scan: &LocalScan, stopped: &dyn Fn() -> bool) -> Option<Self> {
        let mut known = Vec::new();
        for path in &scan.repositories {
            if stopped() {
                return None;
            }
            let Some(git) = open_working_tree(path) else {
                continue;
            };
            known.push(KnownClone {
                path: path.clone(),
                remotes: hosted_remotes(&git),
                repository: git
                    .git_common_dir()
                    .canonicalize()
                    .unwrap_or_else(|_| git.git_common_dir().to_path_buf()),
                db: ReviewStore::default_db_path(git.git_common_dir()),
            });
        }
        Some(Self {
            known,
            host_override: scan.host_override.clone(),
        })
    }

    /// The local facts of each of `keys`, in their order, given up between two of them once
    /// `stopped` says so: `None` then. Each listed repository is matched once.
    pub(crate) fn join_until(
        &self,
        keys: &[QueueItemKey],
        stopped: &dyn Fn() -> bool,
    ) -> Option<Vec<(QueueItemKey, LocalFacts)>> {
        let host_override = self.host_override.as_deref();
        // The clone of each listed repository and the remote it has it under.
        let mut clones: HashMap<(String, String), Option<(usize, String)>> = HashMap::new();
        let mut out = Vec::with_capacity(keys.len());
        for key in keys {
            if stopped() {
                return None;
            }
            let repository = (key.host.to_lowercase(), key.repo_path.to_lowercase());
            let clone = clones.entry(repository).or_insert_with(|| {
                let reference = key.reference();
                self.known.iter().enumerate().find_map(|(at, clone)| {
                    match_remote(&reference, &clone.remotes, host_override)
                        .ok()
                        .map(|remote| (at, remote.name.clone()))
                })
            });
            let clone = clone
                .as_ref()
                .map(|(at, remote)| (&self.known[*at], remote.as_str()));
            out.push((key.clone(), facts(key, clone)));
        }
        Some(out)
    }
}

fn facts(key: &QueueItemKey, clone: Option<(&KnownClone, &str)>) -> LocalFacts {
    let Some((clone, remote)) = clone else {
        return LocalFacts {
            clone: None,
            remote: None,
            repository: None,
            reviewed_files: 0,
            flagged_files: 0,
            open_comments: 0,
            unpublished_comments: 0,
            last_opened_head: None,
        };
    };
    let glance = PullRequestKey::new(remote, key.number)
        .ok()
        .and_then(|pr| ReviewStore::glance(&clone.db, &pr.review_name()))
        .unwrap_or_default();
    LocalFacts {
        clone: Some(clone.path.clone()),
        remote: Some(remote.to_string()),
        repository: Some(clone.repository.clone()),
        reviewed_files: glance.reviewed_files,
        flagged_files: glance.flagged_files,
        open_comments: glance.open_comments,
        unpublished_comments: glance.unpublished_comments,
        last_opened_head: glance.last_opened_head,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use super::*;
    use crate::store::{AnchorKind, DiffSide, NewComment, PublishedComment, ReviewStatus};

    /// Where the review database of the repository at `repo` is.
    fn db_of(repo: &Path) -> PathBuf {
        repo.join(".git").join("glintdiff.db")
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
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
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn repository(root: &Path, name: &str, remotes: &[(&str, &str)]) -> PathBuf {
        let repo = root.join(name);
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "# Example\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "initial"]);
        for (remote, url) in remotes {
            git(&repo, &["remote", "add", remote, url]);
        }
        repo
    }

    fn key(repo_path: &str, number: u64) -> QueueItemKey {
        QueueItemKey {
            host: "github.com".to_string(),
            repo_path: repo_path.to_string(),
            number,
        }
    }

    fn scan(repositories: Vec<PathBuf>, host_override: Option<&str>) -> LocalScan {
        LocalScan {
            repositories,
            host_override: host_override.map(str::to_string),
        }
    }

    /// Every file and directory under `dir`, relative to it, sorted.
    fn files_under(dir: &Path) -> Vec<(String, Option<Vec<u8>>)> {
        fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, Option<Vec<u8>>)>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(root).unwrap().display().to_string();
                if path.is_dir() {
                    out.push((name, None));
                    walk(&path, root, out);
                } else {
                    out.push((name, Some(std::fs::read(&path).unwrap())));
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    #[test]
    fn a_clone_with_a_review_of_the_pull_request_gives_its_counts() {
        let root = tempfile::tempdir().unwrap();
        let app = repository(
            root.path(),
            "app",
            &[
                ("origin", "https://github.com/acme/fork.git"),
                ("upstream", "git@github.com:acme/app.git"),
            ],
        );
        let other = repository(
            root.path(),
            "other",
            &[("origin", "https://github.com/x/y")],
        );
        {
            let store = ReviewStore::open(&db_of(&app)).unwrap();
            let session = store
                .ensure_session("PR #412 (upstream)", Some("base1"), Some("head1"))
                .unwrap();
            store
                .set_file_review(session.id, "a.rs", ReviewStatus::Reviewed, "h", None, None)
                .unwrap();
            store
                .set_file_review(session.id, "b.rs", ReviewStatus::Flagged, "h", None, None)
                .unwrap();
            for body in ["one", "two"] {
                store
                    .add_comment(&NewComment {
                        session_id: session.id,
                        path: Some("a.rs".to_string()),
                        anchor_kind: AnchorKind::File,
                        side: DiffSide::New,
                        start_line: None,
                        end_line: None,
                        hunk_hash: None,
                        label: "comment".into(),
                        blocking: false,
                        body: body.to_string(),
                        snippet: None,
                    })
                    .unwrap();
            }
            let comments = store.list_comments(session.id, None).unwrap();
            store
                .mark_comments_published(&[PublishedComment::from(&comments[0])], "review #1")
                .unwrap();
            // The same number on the other remote is another pull request.
            store
                .ensure_session("PR #412 (origin)", None, Some("other"))
                .unwrap();
        }
        let before = files_under(root.path());

        let keys = [
            key("acme/app", 412),
            key("ACME/App", 7),
            key("acme/missing", 1),
        ];
        let facts = join(&keys, &scan(vec![other.clone(), app.clone()], None));
        assert_eq!(facts.len(), 3);
        assert_eq!(facts[0].0, keys[0]);
        assert_eq!(
            facts[0].1,
            LocalFacts {
                clone: Some(app.clone()),
                remote: Some("upstream".to_string()),
                repository: Some(app.join(".git").canonicalize().unwrap()),
                reviewed_files: 1,
                flagged_files: 1,
                open_comments: 2,
                unpublished_comments: 1,
                last_opened_head: Some("head1".to_string()),
            }
        );
        // A pull request of a cloned repository that was never opened here.
        assert_eq!(facts[1].1.clone, Some(app.clone()));
        assert_eq!(facts[1].1.remote.as_deref(), Some("upstream"));
        assert_eq!(facts[1].1.open_comments, 0);
        assert_eq!(facts[1].1.last_opened_head, None);
        // A repository with no clone among them.
        assert_eq!(facts[2].1.clone, None);
        assert_eq!(facts[2].1.remote, None);

        // Nothing was written to any repository or database.
        assert_eq!(files_under(root.path()), before);
    }

    #[test]
    fn a_repository_without_a_matching_remote_is_no_clone_and_gets_no_database() {
        let root = tempfile::tempdir().unwrap();
        let plain = repository(root.path(), "plain", &[]);
        let elsewhere = repository(
            root.path(),
            "elsewhere",
            &[("origin", "https://github.example.com/acme/app.git")],
        );
        let gone = root.path().join("gone");
        let before = files_under(root.path());

        let facts = join(
            &[key("acme/app", 3)],
            &scan(vec![gone, plain.clone(), elsewhere], None),
        );
        assert_eq!(facts[0].1.clone, None);
        assert_eq!(facts[0].1.unpublished_comments, 0);
        assert!(!db_of(&plain).exists());
        assert_eq!(files_under(root.path()), before);
    }

    #[test]
    fn the_host_override_stands_in_for_a_remote_host() {
        let root = tempfile::tempdir().unwrap();
        let app = repository(
            root.path(),
            "app",
            &[("origin", "git@ghe-alias.internal:acme/app.git")],
        );
        let enterprise = QueueItemKey {
            host: "github.example.com".to_string(),
            repo_path: "acme/app".to_string(),
            number: 5,
        };
        let facts = join(
            std::slice::from_ref(&enterprise),
            &scan(vec![app.clone()], None),
        );
        assert_eq!(facts[0].1.clone, None);
        let facts = join(
            &[enterprise],
            &scan(vec![app.clone()], Some("github.example.com")),
        );
        assert_eq!(facts[0].1.clone, Some(app));
        assert_eq!(facts[0].1.remote.as_deref(), Some("origin"));
    }

    #[test]
    fn a_join_gives_up_once_stopped() {
        let root = tempfile::tempdir().unwrap();
        let app = repository(
            root.path(),
            "app",
            &[("origin", "https://github.com/acme/app")],
        );
        let scan = scan(vec![app], None);
        assert!(KnownClones::scan_until(&scan, &|| true).is_none());
        let clones = KnownClones::scan_until(&scan, &|| false).unwrap();
        assert_eq!(clones.join_until(&[key("acme/app", 1)], &|| true), None);
    }
}
