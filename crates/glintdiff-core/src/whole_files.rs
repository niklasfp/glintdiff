//! The files the reviewer asked to see whole.
//!
//! A file over [`MAX_FILE_BYTES`](crate::MAX_FILE_BYTES) is shown cut off until the reviewer
//! asks for all of it ("Load anyway", `L`). That choice is about the file, not about one
//! load of it: it holds while the app shows this review, so the file is read whole again
//! whenever it is loaded again (a reload after a comment or a mark, `r`, another context
//! width, its other view, coming back to it from another file), also when it has grown.
//!
//! Each frontend keeps one [`WholeFiles`] in its state and asks it wherever it builds a load
//! request: the `allow_large` of [`WorkerReq::LoadFile`](crate::worker::WorkerReq::LoadFile)
//! and [`WorkerReq::LoadSource`](crate::worker::WorkerReq::LoadSource) is
//! [`WholeFiles::allows`] and nothing else, so no file is read over the limit that the
//! reviewer did not ask for. The choice lives in memory only: a restart forgets it.

use std::collections::BTreeSet;

use crate::ReviewedFileEntry;

/// The repo-relative paths the reviewer asked to see whole in the review on screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WholeFiles {
    paths: BTreeSet<String>,
}

impl WholeFiles {
    /// The reviewer asked for all of the file at `path`.
    pub fn ask(&mut self, path: &str) {
        self.paths.insert(path.to_string());
    }

    /// Whether a load of `path` reads past the load limit: what a load request passes as
    /// `allow_large`.
    pub fn allows(&self, path: &str) -> bool {
        self.paths.contains(path)
    }

    /// The change list of the review was listed again: `before` is the list that was shown,
    /// `now` the one that replaces it. A file that was a change and is none any more has left
    /// the change set, and its choice with it; should it come back, it is cut off again until
    /// it is asked for. A file that was read in Source view without being a change keeps its
    /// choice: it has not left anything.
    pub fn change_list_replaced(
        &mut self,
        before: &[ReviewedFileEntry],
        now: &[ReviewedFileEntry],
    ) {
        if self.paths.is_empty() {
            return;
        }
        let listed =
            |list: &[ReviewedFileEntry], path: &str| list.iter().any(|e| e.stat.path == path);
        self.paths
            .retain(|path| listed(now, path) || !listed(before, path));
    }

    /// The app shows another review: nothing asked for in the one it left holds here.
    pub fn review_changed(&mut self) {
        self.paths.clear();
    }

    /// Nothing was asked for.
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::TriageBucket;
    use crate::git::{FileChangeKind, FileChangeStat};
    use crate::store::DerivedStatus;

    fn changes(paths: &[&str]) -> Vec<ReviewedFileEntry> {
        paths
            .iter()
            .map(|path| ReviewedFileEntry {
                stat: FileChangeStat {
                    path: (*path).into(),
                    kind: FileChangeKind::Modified,
                    ..Default::default()
                },
                base_bucket: TriageBucket::Source,
                effective_bucket: TriageBucket::Source,
                status: DerivedStatus::Unreviewed,
                open_comments: 0,
                addressed_comments: 0,
                has_snapshot: false,
                marked_hunks: 0,
                shown_reviewed: false,
            })
            .collect()
    }

    #[test]
    fn only_a_file_that_was_asked_for_is_allowed() {
        let mut whole = WholeFiles::default();
        assert!(whole.is_empty());
        assert!(!whole.allows("big.txt"));

        whole.ask("big.txt");
        assert!(whole.allows("big.txt"));
        assert!(!whole.allows("other.txt"));
        assert!(!whole.allows("big.txt.bak"));
    }

    #[test]
    fn a_file_keeps_its_choice_while_it_is_a_change() {
        let mut whole = WholeFiles::default();
        whole.ask("big.txt");
        let list = changes(&["big.txt", "small.txt"]);

        whole.change_list_replaced(&list, &list);
        assert!(whole.allows("big.txt"));
        // Other files coming and going do not touch it.
        whole.change_list_replaced(&list, &changes(&["big.txt"]));
        whole.change_list_replaced(&changes(&["big.txt"]), &changes(&["a.txt", "big.txt"]));
        assert!(whole.allows("big.txt"));
    }

    #[test]
    fn a_file_that_leaves_the_change_set_is_forgotten() {
        let mut whole = WholeFiles::default();
        whole.ask("big.txt");
        whole.ask("kept.txt");
        let before = changes(&["big.txt", "kept.txt"]);

        whole.change_list_replaced(&before, &changes(&["kept.txt"]));
        assert!(!whole.allows("big.txt"));
        assert!(whole.allows("kept.txt"));

        // Back in the change set: cut off again until it is asked for.
        whole.change_list_replaced(&changes(&["kept.txt"]), &before);
        assert!(!whole.allows("big.txt"));
    }

    #[test]
    fn a_file_that_was_never_a_change_keeps_its_choice_until_the_review_changes() {
        let mut whole = WholeFiles::default();
        whole.ask("docs/unchanged.txt");
        let list = changes(&["src/a.rs"]);

        whole.change_list_replaced(&list, &list);
        whole.change_list_replaced(&list, &[]);
        assert!(whole.allows("docs/unchanged.txt"));

        // It becomes a change and stops being one: now it has left the change set.
        let with_it = changes(&["docs/unchanged.txt", "src/a.rs"]);
        whole.change_list_replaced(&list, &with_it);
        assert!(whole.allows("docs/unchanged.txt"));
        whole.change_list_replaced(&with_it, &list);
        assert!(!whole.allows("docs/unchanged.txt"));

        whole.ask("docs/unchanged.txt");
        whole.review_changed();
        assert!(whole.is_empty());
        assert!(!whole.allows("docs/unchanged.txt"));
    }
}
