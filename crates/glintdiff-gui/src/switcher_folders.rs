//! Another repository, from the switcher: the ones opened before, a folder whose path is typed,
//! and **Open a Folder…**, which shows the system's folder picker.
//!
//! All three end in what opens a repository anywhere else (`repository_ui`, and
//! [`AppState::open_worktree_from_home`] for one of the list), and a typed path always in
//! [`AppState::open_typed_folder`], looked up by then or not, so the
//! question about unsaved text and what is said of a folder that cannot be opened are the same.
//! Whether a typed path leads to a repository is looked up on a thread: a path can be on a
//! drive that takes its time. One on another machine is not looked up before `Enter`.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;

use glintdiff_core::recent::ListedRepository;

use crate::AppState;
use crate::repository_ui::{repository_root, same_folder};
use crate::switcher_ui::SwitcherRow;

/// The line that shows the folder picker, below the list.
pub const OPEN_FOLDER_ROW_KEY: &str = "switcher-open-folder";
/// The heading of the repositories opened before.
pub const RECENT_HEADING: &str = "RECENT REPOSITORIES";
/// The heading of a typed path.
pub const FOLDER_HEADING: &str = "FOLDER";
/// How many repositories are listed while nothing is typed.
const RECENT_AT_FIRST: usize = 5;

/// The row of the repository that is opened at `folder`.
pub fn switcher_repository_key(folder: &Path) -> String {
    format!("switcher-repository-{}", folder.display())
}

/// What the switcher was opened with, which says what the reader most likely looks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SwitcherFrom {
    /// The name in the title bar or `⌘L`: the worktrees and branches of this repository.
    #[default]
    Name,
    /// **+** in the strip: other work, so the repositories come first.
    Strip,
    /// `#`: a pull request.
    PullRequest,
}

/// What a typed path leads to.
#[derive(Clone, Debug, PartialEq)]
enum Found {
    /// A repository with this working tree. `inside`: the path is a folder in it.
    Repository {
        root: PathBuf,
        inside: bool,
    },
    NoRepository,
    NotThere,
}

impl Found {
    fn at(path: &Path) -> Self {
        if !path.is_dir() {
            return Self::NotThere;
        }
        match repository_root(path, false, "") {
            Ok(root) => Self::Repository {
                inside: !same_folder(path, &root),
                root,
            },
            Err(_) => Self::NoRepository,
        }
    }
}

/// The typed path that was looked up last, and the one that is being looked up. One at a time:
/// a drive that does not answer holds one thread and not one for every letter.
#[derive(Default)]
pub struct TypedFolder {
    found: Option<(PathBuf, Found)>,
    asking: Option<(PathBuf, mpsc::Receiver<Found>)>,
    /// Counts the changes of what the list shows of it.
    version: u64,
}

impl TypedFolder {
    pub(crate) fn version(&self) -> u64 {
        self.version
    }
}

/// The path `typed` is: an absolute one, or one from the home folder (`~`). Quotes around it,
/// as a copied path can have them, are not a part of it.
fn typed_path(typed: &str, home: Option<&Path>) -> Option<PathBuf> {
    let typed = typed.trim();
    let quoted = |quote| typed.strip_prefix(quote)?.strip_suffix(quote);
    let typed = quoted('"').or_else(|| quoted('\'')).unwrap_or(typed);
    let path = match typed.strip_prefix('~') {
        Some("") => home?.to_path_buf(),
        Some(rest) => home?.join(rest.strip_prefix(std::path::is_separator)?),
        None => PathBuf::from(typed),
    };
    // The root alone is the start of a path and none to look at.
    (path.is_absolute() && path.parent().is_some()).then_some(path)
}

/// Whether `path` names another machine: looking at it asks that machine, and Windows signs in
/// there by itself. Only Windows has such paths (`\\host\share`).
fn is_on_another_machine(path: &str, windows: bool) -> bool {
    let separator = |c: char| c == '\\' || c == '/';
    let mut chars = path.chars();
    windows && chars.next().is_some_and(separator) && chars.next().is_some_and(separator)
}

/// Whether nothing looks at `path` before the reader presses `Enter`.
fn waits_for_enter(path: &Path) -> bool {
    is_on_another_machine(&path.to_string_lossy(), cfg!(windows))
}

impl AppState {
    /// The folder whose path is typed in the switcher.
    pub(crate) fn typed_folder(&self) -> Option<PathBuf> {
        typed_path(&self.open_pr.input.text, self.config_paths.home())
    }

    /// The typed path that nobody has looked at yet.
    pub(crate) fn typed_folder_not_looked_at(&self) -> Option<PathBuf> {
        let path = self.typed_folder()?;
        let found = &self.switcher.folder.found;
        let known = found.as_ref().is_some_and(|(of, _)| *of == path);
        (!known).then_some(path)
    }

    /// Looks the typed path up and takes what was found. Returns whether the list shows
    /// something else for it.
    pub(crate) fn poll_typed_folder(&mut self) -> bool {
        if !self.open_pr.open {
            self.switcher.folder.found = None;
            return false;
        }
        let mut changed = false;
        if let Some((path, answer)) = self.switcher.folder.asking.take() {
            let found = if self.background.waits() {
                answer.recv().map_err(|_| mpsc::TryRecvError::Disconnected)
            } else {
                answer.try_recv()
            };
            match found {
                Ok(found) => {
                    self.switcher.folder.found = Some((path, found));
                    self.switcher.folder.version += 1;
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.switcher.folder.asking = Some((path, answer));
                }
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
        }
        if self.switcher.folder.asking.is_none()
            && let Some(path) = self.typed_folder_not_looked_at()
            && !waits_for_enter(&path)
        {
            let (tx, rx) = mpsc::channel();
            let (of, waker) = (path.clone(), self.repository.waker());
            let started = thread::Builder::new()
                .name("glintdiff-typed-folder".to_string())
                .spawn(move || {
                    let _ = tx.send(Found::at(&of));
                    if let Some(notify) = waker {
                        notify();
                    }
                });
            if started.is_ok() {
                self.switcher.folder.asking = Some((path, rx));
                if self.background.waits() {
                    changed |= self.poll_typed_folder();
                }
            }
        }
        changed
    }

    /// The row that opens the typed path, or what is said of a path that leads to no repository.
    /// While a path is looked up the sentence of the one before stays, so it does not flicker
    /// under the reader who types on.
    pub(crate) fn typed_folder_row(&self) -> Option<SwitcherRow> {
        let path = self.typed_folder()?;
        if waits_for_enter(&path) {
            return Some(SwitcherRow::Note(
                "That is on another machine. Press Enter to look there.".into(),
            ));
        }
        let found = self.switcher.folder.found.as_ref();
        Some(match found {
            Some((of, Found::Repository { root, .. })) if *of == path => {
                SwitcherRow::Folder(root.clone())
            }
            Some((_, Found::NotThere)) => SwitcherRow::Note("No folder is at that path.".into()),
            Some((_, Found::NoRepository)) => {
                SwitcherRow::Note("That folder is not in a Git repository.".into())
            }
            _ => SwitcherRow::Note("Looking for that folder…".into()),
        })
    }

    /// Whether the typed path is a folder inside the repository it opens.
    pub(crate) fn typed_folder_is_inside(&self) -> bool {
        let found = self.switcher.folder.found.as_ref();
        matches!(found, Some((_, Found::Repository { inside: true, .. })))
    }

    /// The repositories opened before that are listed for `typed`: neither the one whose
    /// worktrees are listed, nor one that is gone, nor one whose row would lead to the same item
    /// as a row above.
    pub(crate) fn switcher_repositories(&self, typed: &str) -> Vec<SwitcherRow> {
        if self.offers_repositories_for_a_number() {
            return Vec::new();
        }
        let open = self.workspace.as_ref().map(|ws| ws.git.workdir());
        let here = |folder: &PathBuf| {
            open.is_some_and(|open| open == folder || same_text(open, folder))
                || (open.is_some()
                    && self
                        .worktrees
                        .iter()
                        .any(|w| w.path.as_ref() == Some(folder)))
        };
        let gone = |r: &ListedRepository| r.glance.as_ref().is_some_and(|g| !g.is_present());
        let shown = |r: &ListedRepository, folder: &Path| {
            let path = self.config_paths.display(folder);
            let words = [r.name.clone(), path, folder.display().to_string()];
            typed.is_empty() || words.iter().any(|w| w.to_lowercase().contains(typed))
        };
        let most = if typed.is_empty() {
            RECENT_AT_FIRST
        } else {
            usize::MAX
        };
        let listed = self.repositories.listed().iter();
        listed
            .filter(|r| !gone(r) && !r.entries.iter().any(here))
            .filter_map(|r| Some((r, r.entries.first()?)))
            .filter(|(r, folder)| shown(r, folder))
            .filter(|(_, folder)| self.open_items.of_worktree(folder).is_none())
            .take(most)
            .map(|(_, folder)| SwitcherRow::Repository(folder.clone()))
            .collect()
    }

    /// The repository of the list that is opened at `folder`.
    pub(crate) fn listed_repository(&self, folder: &Path) -> Option<&ListedRepository> {
        let mut listed = self.repositories.listed().iter();
        listed.find(|r| r.entries.first().is_some_and(|first| first == folder))
    }

    /// Whether the repositories come before everything else that is listed.
    pub(crate) fn repositories_come_first(&self) -> bool {
        self.switcher.from == SwitcherFrom::Strip || self.workspace.is_none()
    }

    /// The folder picker, in place of the switcher.
    pub(crate) fn choose_folder_from_switcher(&mut self) {
        self.close_open_pull_request();
        self.choose_repository();
    }
}

/// Whether two paths are written the same but for a separator at the end.
fn same_text(a: &Path, b: &Path) -> bool {
    a.components().eq(b.components())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_on_another_machine_is_known_by_its_start() {
        for (path, windows, there) in [
            (r"\\host\share\app", true, true),
            ("//host/share/app", true, true),
            (r"\\?\UNC\host\share\app", true, true),
            (r"C:\src\app", true, false),
            (r"\src\app", true, false),
            ("//src/app", false, false),
            ("/src/app", false, false),
        ] {
            assert_eq!(is_on_another_machine(path, windows), there, "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_path_is_absolute_or_from_the_home_folder() {
        let home = Path::new("/home/ada");
        let of = |typed: &str| typed_path(typed, Some(home));
        for (typed, path) in [
            ("/src/app", "/src/app"),
            ("  /src/app/\n", "/src/app/"),
            ("~", "/home/ada"),
            ("~/src/app", "/home/ada/src/app"),
            ("'/src/two words'", "/src/two words"),
            ("\"~/src/app\"", "/home/ada/src/app"),
        ] {
            assert_eq!(of(typed), Some(PathBuf::from(path)), "{typed}");
        }
        for typed in [
            "",
            "/",
            "src/app",
            "feat/x",
            "~ada/src",
            "#412",
            "https://x.example/y",
        ] {
            assert_eq!(of(typed), None, "{typed}");
        }
        assert_eq!(typed_path("~/src", None), None);
    }
}
