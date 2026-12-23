//! One file through time, on All files: `H` puts a row of the file's commits above its text,
//! the oldest on the left and the version of now at the right end. Choosing one shows the file
//! as that commit has it, with the lines it changed marked.
//!
//! What is known here is small: the commits ([`FileTime`], pages of
//! [`glintdiff_core::history::FileHistory`]) and where the reader was in the version of now
//! ([`NowPlace`]). Which commit is chosen is not kept: it is the version in the pane, or the one
//! on its way there. A version that was reached another way (`gp`, `Ctrl-o`) is named by the
//! same strip, without the row of commits.
//!
//! The reader stays on the line. Which line of another version that is comes from comparing the
//! two texts on the worker ([`WorkerReq::FindLine`]), asked for just before the version itself,
//! so that the cursor is put there once. A reader who has not moved since gets back exactly to
//! where they were in the version of now, however much the versions between differ.
//!
//! A file at an older commit is read-only, like the files at a commit: `AppState::reads_old_version` is
//! what every write asks.

use glintdiff_core::file_versions::{FileVersion, LineIn};
use glintdiff_core::git::{DiffTarget, FileChangeKind};
use glintdiff_core::history::{FileHistory, FileHistoryEntry, FileHistoryPage};
use glintdiff_core::refs::BrowseRef;
use glintdiff_core::review_scope::RangePart;
use glintdiff_core::shown_file::ShownFile;
use rune::{Cursor, El, TextStyle, Tx, col, el, row, text};
use rune_kit::Kit;

use crate::frame_ui::WindowTab;
use crate::places::MainPlace;
use crate::theme::GuiTheme;
use crate::worker::WorkerReq;
use crate::{AppState, MainViewMode, WorkspaceView};

/// The strip above the file: the version that shows and, while the history is open, the row.
pub const TIME_STRIP_KEY: &str = "file-time";
/// The row of commits, which scrolls sideways.
pub const TIME_ROW_KEY: &str = "file-time-row";
/// The version of now, at the right end of the row.
pub const TIME_NOW_KEY: &str = "file-time-now";
/// Reads the commits before the oldest one of the row.
const TIME_OLDER_KEY: &str = "file-time-older";
/// How wide a commit of the row is.
const COMMIT_WIDTH: f32 = 84.0;

/// The key of the commit `oid` in the row.
pub fn time_commit_key(oid: &str) -> String {
    format!("file-time-{oid}")
}

/// A line of a version of a file: of the commit `rev`, or of the version of now.
#[derive(Clone, Debug, PartialEq)]
struct VersionLine {
    path: String,
    rev: Option<String>,
    line: u32,
}

/// The way back from an older version: where the reader was in the version of now.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NowPlace {
    place: MainPlace,
    /// The text `place` is a line of, while the item is open: the file can be written meanwhile,
    /// and then that line is another number.
    text: Option<ShownFile>,
    /// The line of the file as it is on disk by now that is the one of `place`. `None` while
    /// that is not known: the file was written, or can have been, since it was last compared.
    on_disk: Option<u32>,
    /// The reader has been on the same line since, whichever versions they looked at.
    stayed: bool,
    /// Where they came to in the version that is in the pane.
    landed: Option<VersionLine>,
    /// The line the version on its way is opened at is worked out from this one.
    from: VersionLine,
    /// The path of the version that was asked for last.
    reads: String,
}

impl NowPlace {
    /// What is kept of it for an item that is not on screen: no text of a file.
    pub(crate) fn without_text(self) -> Self {
        Self {
            text: None,
            on_disk: None,
            ..self
        }
    }

    /// The line of the version of now it was left on.
    fn line_left(&self) -> VersionLine {
        VersionLine {
            path: self.place.path.clone(),
            rev: None,
            line: self.place.line,
        }
    }

    /// The text of the version of now that was left, when `line` is one of it.
    fn text_of(&self, line: &VersionLine) -> Option<&ShownFile> {
        let of_now = line.rev.is_none() && line.path == self.place.path;
        self.text.as_ref().filter(|_| of_now)
    }
}

/// The row of commits above the file.
#[derive(Debug)]
pub struct FileTime {
    /// The path of the file now.
    path: String,
    /// Its commits, newest first, back through its renames.
    pub history: FileHistory,
    seq: u64,
    /// The commit that is browsed: the history is of the file as that commit has it.
    rev: Option<String>,
    head: Option<String>,
    /// `<` at the oldest commit asked for the ones before it, and goes on to the next of them.
    step_on: bool,
    /// The commit to bring into view, by its key.
    reveal: Option<String>,
    /// Changes with the commits.
    version: u64,
}

/// What the line a version is asked for is for.
#[derive(Clone, Debug)]
enum LineFor {
    /// The version on its way into the pane opens there.
    Load,
    /// The same for a line the reader saved: they are told when the versions cannot be compared.
    SavedLine,
    /// The place in the version of now that is being returned to.
    Place,
    /// The same line in Changes (`\`).
    Changes { path: String },
    /// The file opens there once the files of the other tree are listed. `from` is the text the
    /// line is counted in until then, `other_name` what the file can be called there instead.
    Tree {
        path: String,
        other_name: Option<String>,
        from: Box<LineIn>,
    },
    /// Which line of the file on disk the one is that the version of now at `path` was left on.
    Now { path: String },
}

/// The questions that take each other's place. One of another kind stands beside them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineSlot {
    /// Where the file on its way into the pane opens: it goes with that file.
    Pane,
    /// Where the file opens that waits for a listing: it goes with that file.
    Listing,
    /// Where the reader goes on in Changes: until they ask for something else.
    Changes,
    /// What is only kept.
    Now,
}

impl LineFor {
    fn slot(&self) -> LineSlot {
        match self {
            Self::Load | Self::SavedLine | Self::Place => LineSlot::Pane,
            Self::Tree { .. } => LineSlot::Listing,
            Self::Changes { .. } => LineSlot::Changes,
            Self::Now { .. } => LineSlot::Now,
        }
    }
}

/// The file `path` as `tree` has it. A range is read as the review is resolved now, so the
/// commit it was of is named.
fn version_in(path: &str, tree: DiffTarget) -> FileVersion {
    FileVersion {
        path: path.to_string(),
        rev: commit_of(&tree).or(tree.range_head()).map(str::to_string),
        target: tree,
    }
}

/// What is said of a line that was saved in another version of the file when the two cannot be
/// compared.
pub(crate) const LINE_OF_ANOTHER_VERSION: &str = "That position is from another version of the file: this is the same line number, not surely the same line.";

/// The one commit whose files `target` shows, when it is one commit.
pub(crate) fn commit_of(target: &DiffTarget) -> Option<&str> {
    match target {
        DiffTarget::SingleCommit { rev } => Some(rev),
        DiffTarget::Range {
            part: RangePart::Commit { rev },
            ..
        } => Some(rev),
        _ => None,
    }
}

/// The file that opens in another tree of Code ([`AppState::open_in_tree`]).
#[derive(Clone, Debug)]
pub(crate) struct TreePlace {
    path: String,
    line: u32,
    /// The text the line is counted in, when it is another one than the tree has.
    text: Option<LineIn>,
    /// The name the file has on the other side of the review, when the review renames it.
    other_name: Option<String>,
}

/// A question about a line that has not been answered.
#[derive(Clone, Debug)]
pub(crate) struct LineAsked {
    seq: u64,
    what: LineFor,
    /// The same number, where the versions cannot be compared.
    otherwise: u32,
}

impl AppState {
    // ----- Which version shows ------------------------------------------------------------

    /// The commit whose version of the file Code shows, or is about to show. `None` for the
    /// file as the item that is open has it.
    pub fn version_shown(&self) -> Option<&str> {
        if self.view() != WorkspaceView::Repo {
            return None;
        }
        match self.pending_load() {
            Some(load) if load.view == MainViewMode::Source => load.version(),
            _ => self.source_rev.as_deref(),
        }
    }

    /// Whether one file is read as an older commit has it: like the files at a commit it is read-only.
    pub fn reads_old_version(&self) -> bool {
        self.version_shown().is_some()
    }

    /// The version of the file in the pane as a ref that is browsed, for the checks that ask
    /// about one: the same holds for one file at a commit.
    pub(crate) fn version_as_ref(&self) -> Option<BrowseRef> {
        self.version_shown().map(BrowseRef::of_commit)
    }

    /// The path the file in the pane has now, when it shows a version with another name.
    pub(crate) fn path_now(&self) -> Option<String> {
        let shown = self.shown_path()?;
        if self.source_rev.is_some()
            && let Some(now) = &self.code.now
        {
            return Some(now.place.path.clone());
        }
        Some(self.path_in_review(shown))
    }

    /// The path the review has for the file `path` of an older tree: its new name when the
    /// review renames it.
    pub(crate) fn path_in_review(&self, path: &str) -> String {
        let renamed = |from: &str| {
            let renamed = self.entries.iter();
            let mut renamed = renamed.filter(|e| e.stat.old_path.as_deref() == Some(from));
            renamed.next().map(|e| e.stat.path.clone())
        };
        let changed = self.entries.iter().any(|e| e.stat.path == path);
        let renamed = (!changed).then(|| renamed(path)).flatten();
        renamed.unwrap_or_else(|| path.to_string())
    }

    /// The other of the two names a file has that the review renames.
    fn other_name_in_review(&self, path: &str) -> Option<String> {
        let renamed = |entry: &&glintdiff_core::ReviewedFileEntry| entry.stat.path == path;
        let before = self.entries.iter().find(renamed);
        match before.and_then(|entry| entry.stat.old_path.clone()) {
            Some(before) => Some(before),
            None => Some(self.path_in_review(path)).filter(|now| now != path),
        }
    }

    /// Where the reader is in Code: in the version in the pane or in what is on its way there.
    /// While its line is being worked out, the line it is worked out from.
    fn here(&self) -> Option<VersionLine> {
        let place = self.main_place()?;
        if place.view != MainViewMode::Source {
            return None;
        }
        match &self.code.now {
            Some(now) if place.line == 0 => Some(now.from.clone()),
            // A file that is opened without a line starts at its top.
            _ => Some(VersionLine {
                path: place.path,
                rev: place.rev,
                line: place.line.max(1),
            }),
        }
    }

    /// Where the cursor is in the version in the pane, which can be about to give way to
    /// another. `None` while the pane still has the diff of Changes.
    fn line_in_pane(&self) -> Option<VersionLine> {
        if self.main_view_mode != MainViewMode::Source {
            return None;
        }
        Some(VersionLine {
            path: self.shown_path()?.to_string(),
            rev: self.source_rev.clone(),
            line: self.cursor_line().map_or(1, |(_, line)| line),
        })
    }

    /// The line of the version of now the reader is on, when it is known without comparing
    /// versions: they are in that version, or have not moved since they left it.
    pub(crate) fn line_now(&self) -> Option<u32> {
        let here = self.line_in_pane()?;
        if here.rev.is_none() {
            return Some(here.line);
        }
        let now = self.code.now.as_ref()?;
        let stayed = now.stayed && now.landed.as_ref() == Some(&here);
        stayed.then_some(now.place.line)
    }

    /// While an older version of the file shows, or is on its way into the pane or out of it:
    /// the file as it is called now, unless it is gone, and the line of it the reader is on,
    /// when that is known.
    pub(crate) fn place_beside_older_version(&self) -> Option<(Option<String>, Option<u32>)> {
        let older = self.view() == WorkspaceView::Repo
            && (self.reads_old_version() || self.source_rev.is_some());
        if !older {
            return None;
        }
        // Without a listing it is not known that the file is gone, nor is it of a file past
        // the end of one that was cut.
        let past_the_cut = |path: &String| {
            self.repo_files_truncated && self.repo_files.last().is_some_and(|last| last < path)
        };
        let is_there = |path: &String| {
            self.repo_files.is_empty()
                || past_the_cut(path)
                // In the order of the listing, which is sorted.
                || self.repo_files.binary_search(path).is_ok()
        };
        let path = self.path_now().filter(is_there);
        // The assistant reads the file on disk, which can have been written since.
        let on_disk = || match &self.code.now {
            Some(now) if self.source_rev.is_some() => now.on_disk,
            _ => self.line_now(),
        };
        let line = path
            .as_ref()
            .and_then(|_| self.line_now())
            .and_then(|_| on_disk());
        Some((path, line))
    }

    /// The commit Code reads its files at, when that is not the newest state of the review: the
    /// one that is browsed, or the one commit of the review that is shown.
    pub(crate) fn commit_of_code(&self) -> Option<BrowseRef> {
        use glintdiff_core::{git::DiffTarget, review_scope::ResolvedPart};
        if let Some(browse) = self.browse_ref() {
            return Some(browse);
        }
        let ws = self.workspace.as_ref()?;
        match (&ws.target, &ws.context.part) {
            (DiffTarget::SingleCommit { rev }, _) => {
                let is_id = rev.len() >= 40 && rev.bytes().all(|b| b.is_ascii_hexdigit());
                // One that was given by name keeps it.
                Some(match is_id {
                    true => BrowseRef::of_commit(rev),
                    false => BrowseRef::new(rev, rev),
                })
            }
            (_, ResolvedPart::Commit { oid, .. }) => Some(BrowseRef::of_commit(oid)),
            _ => None,
        }
    }

    /// What the version is called that is not of an older commit: "as it is now", or the one of
    /// the commit Code reads.
    fn as_now(&self) -> String {
        match self.commit_of_code() {
            Some(commit) => format!("as {} has it", commit.label),
            None => "as it is now".to_string(),
        }
    }

    // ----- Going to a version -------------------------------------------------------------

    /// Shows the file as `rev` has it, where it can be at another path, or as it is now. The
    /// reader stays on their line. Returns whether it was asked for.
    pub fn read_version(&mut self, path: &str, rev: Option<&str>) -> bool {
        if !self.has_worker() || self.tab() != WindowTab::Code {
            return false;
        }
        let Some(from) = self.leave_version(path) else {
            return false;
        };
        self.returning_to = None;
        self.load_version_from(path, rev, from);
        true
    }

    /// Takes note of where the reader is before the version of `path` comes into the pane, and
    /// says which line its own is worked out from.
    fn leave_version(&mut self, path: &str) -> Option<VersionLine> {
        if self.code.now.is_none() {
            // The file can still be on its way into the pane: the reader is where it opens.
            let place = self.main_place()?;
            if place.view != MainViewMode::Source {
                return None;
            }
            let here = VersionLine {
                path: place.path.clone(),
                rev: place.rev.clone(),
                line: place.line.max(1),
            };
            let place = if here.rev.is_none() {
                place
            } else {
                self.place_not_known(here.path.clone())
            };
            let in_pane = here.rev.is_none() && self.line_in_pane().as_ref() == Some(&here);
            self.code.now = Some(NowPlace {
                stayed: place.line > 0,
                on_disk: Some(place.line).filter(|line| *line > 0 && in_pane),
                place,
                text: in_pane.then(|| self.text_in_pane()).flatten(),
                landed: None,
                from: here.clone(),
                reads: path.to_string(),
            });
            return Some(here);
        }
        let here = self.here()?;
        // A version is on its way: the reader has been nowhere since it was asked for.
        let comes = self.returning_to.is_none() && self.version_comes();
        let now = self.code.now.as_mut()?;
        let left = now.line_left();
        if !(comes && now.stayed) {
            let landed = now.landed.as_ref() == Some(&here);
            now.stayed = here == left || now.stayed && landed;
        }
        now.from = if now.stayed { left } else { here };
        now.reads = path.to_string();
        Some(now.from.clone())
    }

    /// The version of now of the file at `path`, for a reader who came to an older one without
    /// having been in it.
    fn place_not_known(&self, path: String) -> MainPlace {
        MainPlace::in_source(self.path_in_review(&path), 0)
    }

    fn load_version_from(&mut self, path: &str, rev: Option<&str>, from: VersionLine) {
        let line = from.line;
        let to = FileVersion {
            path: path.to_string(),
            rev: rev.map(str::to_string),
            target: self.repo_target(),
        };
        // Before the version itself: the worker answers in order, so the line is known when the
        // text arrives.
        self.code.found = None;
        self.ask_for_line(from, to, LineFor::Load);
        self.load_at_line_asked(path, rev, line);
    }

    /// Loads the version whose line has just been asked for; `line` is the one without an
    /// answer.
    fn load_at_line_asked(&mut self, path: &str, rev: Option<&str>, line: u32) {
        let asked = self.take_question_of_pane();
        let line = self.code.found.take().unwrap_or(line);
        self.load_version(path, rev, line);
        self.wait_for_line(asked);
    }

    /// The jump history leads to `line` of the file `path` in `tree`, which is not the tree
    /// Code shows any more: the file of this one opens on the line that is the same. Where
    /// that cannot be told the reader is told so.
    pub(crate) fn open_line_of_tree(&mut self, path: &str, line: u32, tree: DiffTarget) {
        let here = self.path_in_review(path);
        self.returning_to = None;
        self.clear_pending_jump();
        self.code.found = None;
        let from = LineIn::Version(version_in(path, tree));
        let to = FileVersion {
            path: here.clone(),
            rev: None,
            target: self.repo_target(),
        };
        self.send_line_question(from, line, to, LineFor::SavedLine);
        self.load_at_line_asked(&here, None, line);
    }

    fn take_question_of_pane(&mut self) -> Option<LineAsked> {
        let of_pane = |asked: &LineAsked| asked.what.slot() == LineSlot::Pane;
        let at = self.code.asked.iter().position(of_pane)?;
        Some(self.code.asked.remove(at))
    }

    /// The question stands while its file is on its way.
    pub(crate) fn wait_for_line(&mut self, asked: Option<LineAsked>) {
        if self.pending_load().is_some() {
            self.code.asked.extend(asked);
        }
    }

    /// Asks for files again because the review was read again. The reader has asked for
    /// nothing else, so what is being worked out about their line still counts.
    pub(crate) fn keeping_lines_asked<R>(&mut self, load: impl FnOnce(&mut Self) -> R) -> R {
        let asked = std::mem::take(&mut self.code.asked);
        let done = load(self);
        for asked in asked {
            let slot = asked.what.slot();
            // The file it is for did not come after all.
            let for_nothing = slot == LineSlot::Pane && self.pending_load().is_none();
            if !for_nothing && self.code.asked.iter().all(|new| new.what.slot() != slot) {
                self.code.asked.push(asked);
            }
        }
        done
    }

    /// The files of the working tree can have been written: which line of the file on disk the
    /// reader left the version of now on is worked out again.
    pub(crate) fn file_of_now_can_have_moved(&mut self) {
        let target = self.repo_target();
        if !target.includes_working_tree() || !self.has_worker() {
            return;
        }
        let Some(now) = self.code.now.as_mut().filter(|now| now.place.line > 0) else {
            return;
        };
        now.on_disk = None;
        let (path, line) = (now.place.path.clone(), now.place.line);
        let Some(text) = now.text.clone() else {
            return;
        };
        let to = FileVersion {
            path: path.clone(),
            rev: None,
            target,
        };
        self.send_line_question(LineIn::Shown(text), line, to, LineFor::Now { path });
    }

    fn text_in_pane(&self) -> Option<ShownFile> {
        match self.main_view_mode {
            MainViewMode::Source => ShownFile::of_source(self.source_view.as_ref()?),
            MainViewMode::Diff => ShownFile::of_diff(self.focused.as_ref()?),
        }
    }

    /// `place` is where the reader was in the version of now, and the file is about to be read
    /// for it. It can have been written since: asks which line of it theirs is. Called with
    /// `place` as the one that is returned to; what has to be kept of the question once the
    /// file is asked for is returned.
    pub(crate) fn ask_for_place_of_now(&mut self, place: &MainPlace) -> Option<LineAsked> {
        let here = VersionLine {
            path: place.path.clone(),
            rev: None,
            line: place.line,
        };
        // While the pane has the version of now its text is the one that is read again.
        let in_pane = self.source_rev.is_none() && self.shown_path() == Some(&here.path);
        if self.tab() != WindowTab::Code || place.rev.is_some() || in_pane {
            return None;
        }
        let now = self.code.now.as_ref();
        let text = now.filter(|now| now.place.line == here.line)?;
        let text = text.text_of(&here)?.clone();
        let to = FileVersion {
            path: here.path,
            rev: None,
            target: self.repo_target(),
        };
        self.send_line_question(LineIn::Shown(text), here.line, to, LineFor::Place);
        self.take_question_of_pane()
    }

    /// Asks the worker which line of `to` the line `from` is.
    fn ask_for_line(&mut self, from: VersionLine, to: FileVersion, what: LineFor) {
        let shown = (self.line_in_pane().as_ref() == Some(&from))
            .then(|| self.text_in_pane())
            .flatten()
            .or_else(|| self.code.now.as_ref()?.text_of(&from).cloned());
        let otherwise = from.line;
        let from = match shown {
            Some(shown) => LineIn::Shown(shown),
            None => LineIn::Version(FileVersion {
                path: from.path,
                rev: from.rev,
                target: self.repo_target(),
            }),
        };
        self.send_line_question(from, otherwise, to, what);
    }

    fn send_line_question(&mut self, from: LineIn, line: u32, to: FileVersion, what: LineFor) {
        self.code.line_seq += 1;
        let seq = self.code.line_seq;
        let slot = what.slot();
        let other_name = match &what {
            LineFor::Tree { other_name, .. } => other_name.clone(),
            _ => None,
        };
        self.code.asked.retain(|asked| asked.what.slot() != slot);
        self.code.asked.push(LineAsked {
            seq,
            what,
            otherwise: line,
        });
        // A file over the load limit is read whole only where the reader asked for that. Then it
        // is the same file under each of its names.
        let whole = &self.background.whole_files;
        let from_whole = match &from {
            LineIn::Version(version) => whole.allows(&version.path),
            LineIn::Shown(_) => false,
        };
        let allow_large = from_whole || whole.allows(&to.path);
        self.send_worker(WorkerReq::FindLine {
            seq,
            from: Box::new(from),
            line,
            to: Box::new(to),
            other_name,
            allow_large,
        });
    }

    /// The worker said which line it is, in the file of the name `found_as`. An answer to a question that was replaced, or whose
    /// reason is gone, changes nothing.
    pub(crate) fn line_found(&mut self, seq: u64, found_as: String, line: Option<u32>) {
        let Some(at) = self.code.asked.iter().position(|asked| asked.seq == seq) else {
            return;
        };
        let asked = self.code.asked.remove(at);
        let known = line;
        let line = line.unwrap_or(asked.otherwise);
        if matches!(asked.what, LineFor::SavedLine) && known.is_none() {
            self.status_message = Some(LINE_OF_ANOTHER_VERSION.to_string());
        }
        match asked.what {
            LineFor::Load | LineFor::SavedLine => {
                if !self.version_opens_at(line) {
                    // The answer was there before the version was asked for.
                    self.code.found = Some(line);
                }
            }
            LineFor::Place => {
                if let Some(place) = &mut self.returning_to {
                    place.goes_to_line(line);
                }
            }
            // Home or the queue came over the file since: the reader is not sent anywhere.
            LineFor::Changes { .. } if self.covers_review() => {}
            LineFor::Changes { path } => self.cross_to_changes(path, line, None),
            LineFor::Tree { path, .. } => {
                if let Some((waiting, at)) = &mut self.pending_repo_handoff {
                    if *waiting == path && *at == asked.otherwise {
                        *waiting = found_as;
                        *at = line;
                    }
                } else if let Some(place) = &mut self.frame.code_place
                    && place.path == path
                    && place.rev.is_none()
                    && place.line == asked.otherwise
                {
                    // Another tab was chosen before the files were listed.
                    place.path = found_as;
                    place.goes_to_line(line);
                }
            }
            LineFor::Now { path } => {
                if let Some(now) = &mut self.code.now
                    && now.place.path == path
                    && now.place.line == asked.otherwise
                {
                    now.on_disk = known;
                }
            }
        }
    }

    /// Whether the line of the version on its way is still being worked out.
    pub(crate) fn line_is_asked(&self) -> bool {
        (self.code.asked.iter())
            .any(|asked| matches!(asked.what, LineFor::Load | LineFor::SavedLine))
    }

    /// The reader asked for something else than the line of a question was for.
    pub(crate) fn forget_line_asked(&mut self) {
        self.code
            .asked
            .retain(|asked| matches!(asked.what.slot(), LineSlot::Now | LineSlot::Listing));
    }

    /// The tab is left: the answer to a question that is open is not waited for. A version on its
    /// way is kept as one whose line is not known, so that it is worked out when the tab shows
    /// again.
    pub(crate) fn leave_line_open(&mut self) {
        if self.line_is_asked() {
            self.version_opens_at(0);
        }
        self.forget_line_asked();
    }

    /// `\` from Code: which file Changes shows, and the line of it when that is known. A line
    /// of another version has to be worked out ([`Self::ask_line_for_changes`]). `None` without
    /// a file.
    pub(crate) fn place_for_changes(&mut self) -> Option<(String, Option<u32>)> {
        let Some(here) = self.here() else {
            let (path, line) = self.pending_repo_handoff.as_ref()?;
            let known = self.line_for_listing().is_none();
            return Some((self.path_in_review(path), known.then_some(*line)));
        };
        let now = self.code.now.as_ref();
        let path = now.map_or(&here.path, |now| &now.place.path);
        let path = self.path_in_review(path);
        // The version of now that was left can have been written since: its number is one of the
        // text it had then.
        let of_text_left = self.source_rev.is_some()
            && now.is_some_and(|now| now.line_left() == here && now.text.is_some());
        let known = here.rev.is_none() && !of_text_left;
        Some((path, known.then_some(here.line)))
    }

    /// Asks which line of Changes the reader is on: it shows when the worker has found it.
    pub(crate) fn ask_line_for_changes(&mut self, path: String) {
        let to = FileVersion {
            path: path.clone(),
            rev: None,
            target: self.config.target.clone(),
        };
        let what = LineFor::Changes { path };
        let Some(here) = self.here() else {
            // The file of Code waits for the listing of its tree.
            let Some((path, line)) = self.pending_repo_handoff.clone() else {
                return;
            };
            let of_tree = || LineIn::Version(version_in(&path, self.repo_target()));
            let from = self.line_for_listing().cloned().unwrap_or_else(of_tree);
            self.send_line_question(from, line, to, what);
            return;
        };
        // A reader who has not moved is on the line they left the version of now on.
        let now = self.code.now.as_ref();
        let now = now.filter(|now| now.stayed && now.landed.as_ref() == Some(&here));
        let from = now.map_or(here, NowPlace::line_left);
        self.ask_for_line(from, to, what);
    }

    /// `\` from the diff of a commit: asks which line of the review's file `now` the line `line`
    /// of `path` is, as the commit `rev` has it.
    pub(crate) fn ask_line_of_commit_for_changes(
        &mut self,
        path: String,
        rev: String,
        line: u32,
        now: String,
    ) {
        let version = |path, rev| FileVersion {
            path,
            rev,
            target: self.config.target.clone(),
        };
        let from = LineIn::Version(version(path, Some(rev)));
        let to = version(now.clone(), None);
        self.send_line_question(from, line, to, LineFor::Changes { path: now });
    }

    /// Whether the line of `place`, which Code comes back to, is one of the tree from before
    /// until the files of this one are listed.
    pub(crate) fn waits_for_listing(&self, place: &MainPlace) -> bool {
        self.code.asked.iter().any(|asked| {
            matches!(&asked.what, LineFor::Tree { path, .. } if *path == place.path)
                && place.rev.is_none()
                && place.line == asked.otherwise
        })
    }

    /// The text the line of the file that waits for a listing is counted in, while its line in
    /// the tree that is listed is still being worked out.
    fn line_for_listing(&self) -> Option<&LineIn> {
        self.code.asked.iter().find_map(|asked| match &asked.what {
            LineFor::Tree { from, .. } => Some(&**from),
            _ => None,
        })
    }

    /// The files at the commit `rev` are about to be opened: which of them shows, the line it is
    /// on now and the text that line is counted in.
    pub(crate) fn place_in_tree(&self, rev: &str) -> Option<TreePlace> {
        if self.reads_commit() && self.history.open_oid() == Some(rev) {
            // The diff of that very commit: its line is the line.
            return Some(TreePlace {
                path: self.commit_file_shown()?.to_string(),
                line: self.cursor_line_on_disk().unwrap_or(1),
                text: None,
                other_name: None,
            });
        }
        let target = self.repo_target();
        // Read once another review is open, which has another newest commit.
        let head = self
            .review_head()
            .filter(|_| !target.includes_working_tree());
        let version = |path: &str, rev: &Option<String>| {
            LineIn::Version(FileVersion {
                path: path.to_string(),
                rev: rev.clone().or_else(|| head.clone()),
                target: target.clone(),
            })
        };
        // Beside the list of commits the pane is not on screen.
        let in_pane = self
            .line_in_pane()
            .or_else(|| self.line_in_diff_of_review())
            .filter(|_| self.tab() != WindowTab::History);
        let (path, line, at, text) = match (in_pane, &self.frame.code_place) {
            (Some(here), _) => {
                let shown = self.text_in_pane();
                let text = shown.map_or_else(|| version(&here.path, &here.rev), LineIn::Shown);
                (here.path, here.line, here.rev, Some(text))
            }
            (None, Some(place)) if place.line > 0 => (
                place.path.clone(),
                place.line,
                place.rev.clone(),
                Some(version(&place.path, &place.rev)),
            ),
            _ => {
                let path = self.selected_path.clone()?;
                let text = version(&path, &None);
                (path, 1, None, Some(text))
            }
        };
        // The very commit whose version it is: the line is the line.
        let same = Some(rev) == at.as_deref();
        Some(TreePlace {
            other_name: self.other_name_in_review(&path),
            path,
            line,
            text: text.filter(|_| !same),
        })
    }

    /// Where the cursor is in the file of the review whose diff the pane shows.
    fn line_in_diff_of_review(&self) -> Option<VersionLine> {
        let of_review = self.main_view_mode == MainViewMode::Diff && self.focused_rev.is_none();
        if !of_review || !self.shows_selected_file() {
            return None;
        }
        Some(VersionLine {
            path: self.shown_path()?.to_string(),
            rev: None,
            line: self.cursor_line_on_disk()?,
        })
    }

    /// The file of the tree Code shows from here on opens at `place`: at the line there that
    /// is the one the reader was on.
    pub(crate) fn open_in_tree(&mut self, place: Option<TreePlace>) {
        let of_listing = |asked: &LineAsked| asked.what.slot() == LineSlot::Listing;
        self.code.asked.retain(|asked| !of_listing(asked));
        let Some(place) = place else {
            self.pending_repo_handoff = None;
            return;
        };
        self.pending_repo_handoff = Some((place.path.clone(), place.line));
        let Some(text) = place.text.filter(|_| self.has_worker()) else {
            return;
        };
        let to = FileVersion {
            path: place.path.clone(),
            rev: None,
            target: self.repo_target(),
        };
        // Answered before the listing the file waits for.
        let what = LineFor::Tree {
            path: place.path,
            other_name: place.other_name,
            from: Box::new(text.clone()),
        };
        self.send_line_question(text, place.line, to, what);
    }

    /// An older version is about to come into the pane at a line that is known: "Blame parent
    /// commit" names it.
    pub(crate) fn leave_for_version(&mut self, path: &str) {
        self.leave_version(path);
    }

    /// The jump history leads to an older version: the line there is not the one the reader
    /// left the version of now on.
    pub(crate) fn jumps_to_version(&mut self) {
        if let Some(now) = &mut self.code.now {
            now.stayed = false;
        }
    }

    /// The version `path` at `place`'s commit is asked for again, whose line was still being
    /// worked out when the reader left. Returns whether that is what `place` is.
    pub(crate) fn reads_version_again(&mut self, place: &MainPlace) -> bool {
        if place.line > 0 || self.tab() != WindowTab::Code {
            return false;
        }
        let Some(from) = self
            .code
            .now
            .as_ref()
            .filter(|now| now.reads == place.path && now.from.line > 0)
            .map(|now| now.from.clone())
        else {
            return false;
        };
        self.load_version_from(&place.path, place.rev.as_deref(), from);
        true
    }

    /// Code is about to load `path`, of the commit `rev` or of now. The commits of another file
    /// and the way back to it go.
    pub(crate) fn file_goes_on(&mut self, path: &str, rev: Option<&str>) {
        let now = self.code.now.as_ref();
        let of_now = now.is_some_and(|now| now.place.path == path);
        let of_time = self.code.time.as_ref().is_some_and(|time| {
            time.path == path || time.history.entries.iter().any(|entry| entry.path == path)
        });
        let read = rev.is_some() && now.is_some_and(|now| now.reads == path);
        if !of_now && !read {
            self.code.now = None;
        }
        if !of_now && !read && !of_time {
            self.code.time = None;
        }
        if !of_now && !read && self.code.time_again.as_deref() != Some(path) {
            self.code.time_again = None;
        }
    }

    /// A version of a file has come into the pane, and the cursor is where it opens.
    pub(crate) fn version_arrived(&mut self) {
        if self.view() != WorkspaceView::Repo {
            return;
        }
        if self.source_rev.is_none() {
            self.code.now = None;
            return;
        }
        let Some(here) = self.line_in_pane() else {
            return;
        };
        if self.code.now.is_none() {
            let place = self.place_not_known(here.path.clone());
            self.code.now = Some(NowPlace {
                place,
                text: None,
                on_disk: None,
                stayed: false,
                landed: None,
                from: here.clone(),
                reads: here.path.clone(),
            });
        }
        if let Some(now) = &mut self.code.now {
            // The same version read again: the reader can have moved in it since.
            let again = (now.landed.as_ref())
                .is_some_and(|landed| landed.path == here.path && landed.rev == here.rev);
            if !again {
                now.landed = Some(here);
            }
        }
    }

    /// An older version could not be read: the pane stays on the version it has.
    pub(crate) fn version_not_read(&mut self) {
        self.take_question_of_pane();
        if self.source_rev.is_none() {
            self.code.now = None;
        }
    }

    /// Back to the file as it is now: exactly where the reader was in it, or the line they have
    /// gone to since.
    pub fn read_now(&mut self) {
        if !self.reads_old_version() {
            return;
        }
        let here = self.line_in_pane();
        let exact = self.code.now.as_ref().filter(|now| {
            let stayed = now.landed.is_none() || now.landed == here;
            now.stayed && stayed && now.place.line > 0
        });
        if let Some(place) = exact.map(|now| now.place.clone()) {
            self.open_place(place);
            return;
        }
        let path = match (&self.code.now, &here) {
            (Some(now), _) => now.place.path.clone(),
            (None, Some(here)) => self.path_in_review(&here.path),
            (None, None) => return,
        };
        self.read_version(&path, None);
    }

    // ----- The row of commits -------------------------------------------------------------

    /// Whether the commits of the file are above it.
    pub fn file_time_open(&self) -> bool {
        self.tab() == WindowTab::Code && self.code.time.is_some()
    }

    /// The file whose commits are above it.
    pub(crate) fn file_time_path(&self) -> Option<String> {
        self.code.time.as_ref().map(|time| time.path.clone())
    }

    /// The commits that were open when the item was left are read again once their file is in
    /// the pane. Called when a file arrives and by the poll of every frame.
    pub(crate) fn reopen_file_time(&mut self) -> bool {
        if self.code.time_again.is_none()
            || self.tab() != WindowTab::Code
            || self.shown_path().is_none()
            || self.main_view_mode != MainViewMode::Source
            || self.pending_load().is_some()
        {
            return false;
        }
        let path = self.code.time_again.take();
        if path == self.path_now() {
            self.open_file_time();
        }
        true
    }

    /// `H` on All files and the **History** button.
    pub fn toggle_file_time(&mut self) {
        let waits = self.code.time_again.take().is_some();
        if self.file_time_open() || waits {
            self.close_file_time();
        } else if self.tab() == WindowTab::Code
            && self.main_view_mode == MainViewMode::Diff
            && let Some(path) = self.selected_path.clone()
        {
            // They are above the text of the file: it takes the place of its diff first.
            self.open_repo_file(&path, true);
            if self.pending_load().is_some() {
                self.code.time_again = Some(path);
            } else if self.main_view_mode == MainViewMode::Source {
                self.open_file_time();
            }
        } else {
            self.open_file_time();
        }
    }

    /// Puts the commits of the file in the pane above it.
    pub fn open_file_time(&mut self) {
        let place = self.main_place().map(|place| place.path);
        // Of an older version the file as it is called now, and of one that is still on its way
        // into the pane the path it was asked for with.
        let path = if self.source_rev.is_some() {
            self.path_now().or(place)
        } else {
            place
        };
        let Some(path) = path.filter(|_| self.tab() == WindowTab::Code) else {
            self.status_message = Some("Open a file to see its history.".to_string());
            return;
        };
        if !self.has_worker() {
            return;
        }
        self.code.time = Some(FileTime {
            history: FileHistory::new(path.clone()),
            path: path.clone(),
            seq: 0,
            rev: self.commit_of_code().map(|commit| commit.rev),
            head: None,
            step_on: false,
            reveal: Some(TIME_NOW_KEY.to_string()),
            version: 0,
        });
        self.ask_for_file_time(path, false);
    }

    fn ask_for_file_time(&mut self, path: String, more: bool) {
        let head = self.review_head();
        self.history.file_asked += 1;
        let seq = self.history.file_asked;
        let Some(time) = &mut self.code.time else {
            return;
        };
        let cursor = more.then(|| time.history.more()).flatten();
        if more && cursor.is_none() {
            return;
        }
        time.seq = seq;
        time.head = head;
        time.history.loading = true;
        let rev = time.rev.clone();
        self.send_worker(WorkerReq::LoadFileHistory {
            seq,
            path,
            cursor,
            append: more,
            rev,
            links: Box::new(self.external.links.clone()),
        });
    }

    fn review_head(&self) -> Option<String> {
        let ws = self.workspace.as_ref()?;
        ws.context.head_oid.clone()
    }

    /// The review was read again: so are the commits when its head has moved, or when another
    /// part of it is shown and Code reads another commit.
    pub(crate) fn refresh_file_time(&mut self) {
        let head = self.review_head();
        let rev = self.commit_of_code().map(|commit| commit.rev);
        let Some(time) = &mut self.code.time else {
            return;
        };
        if time.rev != rev || time.head != head {
            time.rev = rev;
            let path = time.path.clone();
            self.ask_for_file_time(path, false);
        }
    }

    /// A page of commits. Returns whether the row above the file had asked for it.
    pub(crate) fn file_time_arrived(
        &mut self,
        seq: u64,
        append: bool,
        page: &mut Option<FileHistoryPage>,
    ) -> bool {
        // A file that is renamed and not committed has its commits under the name it had.
        let named_before = (self.code.time.as_ref())
            .and_then(|time| {
                self.entries
                    .iter()
                    .find(|entry| entry.stat.path == time.path)
            })
            .and_then(|entry| entry.stat.old_path.clone());
        let Some(time) = self.code.time.as_mut().filter(|time| time.seq == seq) else {
            return false;
        };
        let Some(page) = page.take() else {
            return false;
        };
        if append {
            let oldest = time.history.entries.last().map(|entry| entry.oid.clone());
            time.history.append(page);
            time.reveal = oldest.map(|oid| time_commit_key(&oid));
        } else {
            time.history.replace(page);
        }
        time.version += 1;
        let nothing = time.history.is_empty() && !time.history.can_load_more();
        let before = named_before.filter(|before| nothing && *before != time.history.path);
        let goes_on = std::mem::take(&mut time.step_on);
        if let Some(path) = before {
            self.ask_for_file_time(path, false);
        } else if goes_on {
            self.step_file_time(true);
        } else if !append {
            self.reveal_version();
        }
        true
    }

    /// The commits could not be read. Returns whether the row had asked for them.
    pub(crate) fn file_time_failed(&mut self, seq: u64) -> bool {
        let Some(time) = self.code.time.as_mut().filter(|time| time.seq == seq) else {
            return false;
        };
        time.history.loading = false;
        time.step_on = false;
        true
    }

    fn reveal_version(&mut self) {
        let key = match self.version_shown() {
            Some(oid) => time_commit_key(oid),
            None => TIME_NOW_KEY.to_string(),
        };
        if let Some(time) = &mut self.code.time {
            time.reveal = Some(key);
        }
    }

    /// Takes the commits away. A reader who looks at an older version is back in the version of
    /// now, on the line they were on when they left it.
    pub fn close_file_time(&mut self) {
        self.code.time = None;
        if !self.reads_old_version() {
            return;
        }
        let now = self.code.now.as_ref().map(|now| now.place.clone());
        match now.filter(|place| place.line > 0) {
            Some(place) => {
                self.open_place(place);
            }
            None => self.read_now(),
        }
        self.status_message = Some(format!("Back to the file {}.", self.as_now()));
    }

    /// The commit of the row whose version shows: its place in the history, newest first.
    fn time_position(&self) -> Option<usize> {
        let shown = self.version_shown()?;
        let entries = &self.code.time.as_ref()?.history.entries;
        entries.iter().position(|entry| entry.oid == shown)
    }

    /// Shows the file as the commit `oid` of the row has it.
    pub fn choose_version(&mut self, oid: &str) {
        let Some(entry) = self
            .code
            .time
            .as_ref()
            .and_then(|time| time.history.entries.iter().find(|entry| entry.oid == oid))
        else {
            return;
        };
        let path = entry.path.clone();
        let said = format!("{} {}", entry.short_oid, entry.subject);
        if self.read_version(&path, Some(oid)) {
            self.status_message = Some(said);
            self.reveal_version();
        }
    }

    /// `<` and `>`: the version before the one that shows, or after it.
    pub fn step_file_time(&mut self, older: bool) {
        let at = self.time_position();
        let on_now = !self.reads_old_version();
        let Some(time) = &mut self.code.time else {
            return;
        };
        let count = time.history.len();
        let to = match (at, older) {
            (Some(at), true) => at + 1,
            (None, true) => 0,
            (Some(0) | None, false) if !on_now => {
                self.read_now();
                self.status_message = Some(format!("The file {}.", self.as_now()));
                self.reveal_now();
                return;
            }
            (Some(at), false) => at - 1,
            (None, false) => {
                self.status_message = Some(format!("This is the file {}.", self.as_now()));
                return;
            }
        };
        if to < count {
            let oid = time.history.entries[to].oid.clone();
            self.choose_version(&oid);
        } else if time.history.can_load_more() {
            time.step_on = true;
            self.read_older_versions();
        } else {
            self.status_message = Some(match time.history.loading {
                true => "The commits of the file are being read.".to_string(),
                false => "This is the oldest version of the file there is.".to_string(),
            });
        }
    }

    fn reveal_now(&mut self) {
        if let Some(time) = &mut self.code.time {
            time.reveal = Some(TIME_NOW_KEY.to_string());
        }
    }

    /// Reads the commits before the oldest one of the row.
    pub fn read_older_versions(&mut self) {
        let Some(time) = &self.code.time else {
            return;
        };
        if time.history.loading || !time.history.can_load_more() {
            return;
        }
        let path = time.history.path.clone();
        self.status_message = Some("Reading older commits…".to_string());
        self.ask_for_file_time(path, true);
    }

    /// Opens the commit whose version shows (`go`).
    pub fn open_commit_of_version(&mut self) {
        match self.version_shown().map(str::to_string) {
            Some(oid) => self.show_commit(oid, self.shown_path().map(str::to_string)),
            None => self.say_no_version(),
        }
    }

    /// Browses the whole repository at the commit whose version shows (`gO`).
    pub fn browse_at_version(&mut self) {
        match self.version_as_ref() {
            Some(browse) => self.browse_version(browse),
            None => self.say_no_version(),
        }
    }

    fn say_no_version(&mut self) {
        self.status_message = Some(format!(
            "This is the file {}. Open its history (H) and choose a commit first.",
            self.as_now()
        ));
    }

    /// Brings the chosen commit into view in the row, when it is asked for. Called by the poll
    /// of every frame.
    pub(crate) fn reveal_in_file_time(&mut self, tx: &mut Tx) -> bool {
        if !self.file_time_open() || self.covers_review() {
            return false;
        }
        let Some(key) = self.code.time.as_mut().and_then(|time| time.reveal.take()) else {
            return false;
        };
        tx.scroll_into_view_in(TIME_ROW_KEY, key);
        true
    }
}

// ----- Drawing ----------------------------------------------------------------------------

/// The day of a commit, or how long ago it was, for its narrow column.
fn said_day(s: &AppState, seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .map(|at| s.clock.short(at))
        .unwrap_or_default()
}

/// When a commit was written, with its time of day.
fn said_at(s: &AppState, seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .map(|at| s.clock.date_time(at))
        .unwrap_or_default()
}

/// The **History** button above the file.
pub(crate) fn history_button(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    crate::code_ui::header_toggle(
        "btn-source-history",
        "History",
        s.file_time_open(),
        "The file through time (H)",
        |st: &mut AppState| st.toggle_file_time(),
        theme,
        kit,
    )
}

/// The strip between the header of the file and its text: which version shows and what can be
/// done with it, and the commits while they are open.
pub(crate) fn render_strip(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    if s.tab() != WindowTab::Code || !(s.file_time_open() || s.reads_old_version()) {
        return None;
    }
    let mut strip = col()
        .key(TIME_STRIP_KEY)
        .role("group")
        .label("The file through time")
        .w_full()
        .fill(theme.panel)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(version_line(s, theme, kit));
    if let Some(time) = &s.code.time {
        strip = strip.children(commits(s, time, theme, kit));
    }
    Some(strip)
}

/// What shows and, for an older version, what can be done from there.
fn version_line(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let shown = s.version_shown();
    let entry = s.time_position().and_then(|at| {
        let time = s.code.time.as_ref()?;
        time.history.get(at)
    });
    let semibold = TextStyle {
        weight: 600.0,
        ..theme.small(kit)
    };
    let (heading, about) = match (shown, entry) {
        (Some(_), Some(entry)) => (entry.subject.clone(), about_commit(s, entry)),
        (Some(_), None) => ("An older version of the file".to_string(), String::new()),
        (None, _) => (format!("The file {}", s.as_now()), String::new()),
    };
    let line = col().w_full().px(12.0).py(6.0).gap(6.0).child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(
                text(heading)
                    .truncate()
                    .shrink()
                    .min_w(0.0)
                    .font(semibold)
                    .color(theme.ink),
            )
            .child(text(about).font(theme.small(kit)).color(theme.muted)),
    );
    let Some(oid) = shown else {
        return line;
    };
    let short = glintdiff_core::history::short_id(oid);
    let action = |key: &'static str, label: &str, help: &str| {
        let label = label.to_string();
        row()
            .key(key)
            .role("button")
            .label(label.clone())
            .help(help)
            .px(8.0)
            .py(3.0)
            .radius(5.0)
            .fill(theme.bar)
            .border(1.0, theme.border_subtle)
            .cursor(Cursor::Pointer)
            .child(text(label).font(theme.small(kit)).color(theme.ink))
    };
    let actions = row()
        .w_full()
        .flex_wrap()
        .gap(8.0)
        .center_y()
        .child(
            text(format!("At {short} · read-only"))
                .key("file-time-version")
                .font(theme.small(kit))
                .color(theme.info),
        )
        .child(
            action(
                "file-time-open-commit",
                "Open commit",
                "Show what this commit changed (go)",
            )
            .on_press(|st: &mut AppState| st.open_commit_of_version()),
        )
        .child(
            action(
                "file-time-browse",
                "Browse everything here",
                "Read the whole repository as this commit has it (gO)",
            )
            .on_press(|st: &mut AppState| st.browse_at_version()),
        )
        .child(
            action(
                "file-time-back",
                &s.commit_of_code().map_or_else(
                    || "Back to now".to_string(),
                    |commit| format!("Back to {}", commit.label),
                ),
                &format!(
                    "Show the file {}, on the line you were on (Esc)",
                    s.as_now()
                ),
            )
            .on_press(|st: &mut AppState| st.close_file_time()),
        );
    line.child(actions)
}

fn about_commit(s: &AppState, entry: &FileHistoryEntry) -> String {
    let mut about = format!("{} · {}", entry.author_name, said_at(s, entry.authored_at));
    match (&entry.kind, &entry.old_path) {
        (FileChangeKind::Renamed { from, .. }, _) => about += &format!(" · renamed from {from}"),
        (_, Some(from)) => about += &format!(" · renamed from {from}"),
        (FileChangeKind::Added, None) => about += " · added the file",
        _ => {}
    }
    about
}

/// The commits, oldest first, or the sentence that says why there are none yet.
fn commits(s: &AppState, time: &FileTime, theme: &GuiTheme, kit: &Kit) -> Vec<El> {
    let history = &time.history;
    let note = |said: &'static str| {
        text(said)
            .key("file-time-note")
            .px(12.0)
            .pb(6.0)
            .wrap()
            .font(theme.small(kit))
            .color(theme.muted)
    };
    if history.is_empty() {
        return vec![note(if history.loading {
            "Reading the commits of the file…"
        } else if history.truncated || history.can_load_more() {
            "No commit of this file among the newest ones."
        } else {
            "No commit has this file yet."
        })];
    }
    let older = usize::from(history.can_load_more());
    let count = history.len() + older + 1;
    let height = theme.fonts.small.line_height * 2.0 + 26.0;
    let (look, kit_) = (theme.clone(), kit.clone());
    let row = row()
        .key(TIME_ROW_KEY)
        .w_full()
        .h(height)
        .px(8.0)
        .scroll_x()
        .child(
            rune::row()
                .key("file-time-commits")
                .h_full()
                .virtual_cols(
                    count,
                    COMMIT_WIDTH,
                    |st: &AppState, index| column_key(st, index).into(),
                    move |st: &AppState, index| column_el(st, index, &look, &kit_),
                )
                .virtual_rows_version(s.list_version(time.version)),
        );
    let mut parts = vec![kit.scroll_bar(row)];
    if history.truncated {
        parts.push(note(
            "The history goes on past the commits that were looked through.",
        ));
    }
    parts
}

/// What column `index` of the row is.
enum Column<'a> {
    Older,
    Commit(&'a FileHistoryEntry),
    Now,
}

fn column(s: &AppState, index: usize) -> Column<'_> {
    let Some(time) = &s.code.time else {
        return Column::Now;
    };
    let older = usize::from(time.history.can_load_more());
    if index < older {
        return Column::Older;
    }
    // The history has the newest first.
    let from_oldest = index - older;
    let at = time.history.len().checked_sub(from_oldest + 1);
    at.and_then(|at| time.history.get(at))
        .map_or(Column::Now, Column::Commit)
}

fn column_key(s: &AppState, index: usize) -> String {
    match column(s, index) {
        Column::Older => TIME_OLDER_KEY.to_string(),
        Column::Commit(entry) => time_commit_key(&entry.oid),
        Column::Now => TIME_NOW_KEY.to_string(),
    }
}

fn column_el(s: &AppState, index: usize, theme: &GuiTheme, kit: &Kit) -> El {
    let shown = s.version_shown();
    let (name, when, spoken, chosen) = match column(s, index) {
        Column::Older => (
            "Older…".to_string(),
            String::new(),
            "Read older commits".to_string(),
            false,
        ),
        Column::Commit(entry) => {
            let when = said_day(s, entry.authored_at);
            let in_full = said_at(s, entry.authored_at);
            let first = entry.author_name.split_whitespace().next();
            (
                first.unwrap_or_default().to_string(),
                when,
                format!("{}, {}, {in_full}", entry.subject, entry.author_name),
                shown == Some(entry.oid.as_str()),
            )
        }
        Column::Now => {
            let name = s.commit_of_code().map(|commit| commit.label);
            (
                name.unwrap_or_else(|| "Now".to_string()),
                String::new(),
                format!("The file {}", s.as_now()),
                shown.is_none(),
            )
        }
    };
    let ink = if chosen { theme.accent } else { theme.muted };
    let line = |drawn: bool| {
        let line = el().h(2.0).grow(1.0);
        if drawn { line.fill(theme.border) } else { line }
    };
    let last = matches!(column(s, index), Column::Now);
    let dot = el()
        .w(10.0)
        .h(10.0)
        .radius(5.0)
        .fill(if chosen { theme.accent } else { theme.panel })
        .border(2.0, if chosen { theme.accent } else { theme.muted });
    let label = |said: String, style: TextStyle| {
        text(said)
            .max_w(COMMIT_WIDTH - 8.0)
            .truncate()
            .font(style)
            .color(ink)
    };
    let name_style = if chosen {
        TextStyle {
            weight: 600.0,
            ..theme.small(kit)
        }
    } else {
        theme.small(kit)
    };
    let column_ = col()
        .key(format!("{}-column", column_key(s, index)))
        .w(COMMIT_WIDTH)
        .h_full()
        .items_center()
        .gap(2.0)
        .role("button")
        .label(spoken.clone())
        .checked(chosen)
        .help(spoken)
        .cursor(Cursor::Pointer)
        .hover(theme.hover)
        .radius(5.0)
        .child(label(name, name_style))
        .child(label(when, theme.small(kit)))
        .child(
            row()
                .w_full()
                .center_y()
                .child(line(index > 0))
                .child(dot)
                .child(line(!last)),
        );
    match column(s, index) {
        Column::Older => column_.on_press(|st: &mut AppState| st.read_older_versions()),
        Column::Now => column_.on_press(|st: &mut AppState| {
            st.read_now();
            st.reveal_now();
        }),
        Column::Commit(entry) => {
            let oid = entry.oid.clone();
            column_.on_press(move |st: &mut AppState| st.choose_version(&oid))
        }
    }
}
