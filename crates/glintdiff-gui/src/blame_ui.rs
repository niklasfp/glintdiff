//! Repo View's blame gutter in the desktop app: the `B` toggle, the window of lines a scroll
//! widens, the run on its way, and the actions that open a blamed commit or peel back to its
//! parent.
//!
//! What is blamed and how the working tree is overlaid comes from `glintdiff_core::blame`;
//! this module only decides what the window asks for and keeps the run's state. The rows
//! themselves are built by index in `rows.rs`/`views.rs`, from the lines held here.

use std::ops::RangeInclusive;

use glintdiff_core::blame::{
    BLAME_MARGIN, BlameFile, BlameJob, BlameRequest, BlameRun, MAX_BLAME_LINES, strip_text,
    viewport_range,
};

use crate::AppState;
use crate::MainViewMode;
use crate::WorkspaceView;

/// Blame gutter state: whether it shows, the lines it holds, the run on its way and the
/// range that run asks for.
#[derive(Debug, Default)]
pub struct BlameUi {
    /// `B`: the reviewer wants the gutter beside the source.
    pub shown: bool,
    pub file: Option<BlameFile>,
    pub seq: u64,
    pub run: Option<BlameRun>,
    pub loading: bool,
    /// The range the newest request asks for.
    pub requested: Option<RangeInclusive<u32>>,
    pub error: Option<String>,
    /// "Blame read." was said since the gutter was turned on: a widening answer is quiet.
    pub announced: bool,
    /// The path and commit the gutter is for.
    pub path: Option<String>,
    pub rev: Option<String>,
    /// The clock the ages are read against, for a scene or a test whose ages must not change
    /// between runs. `None` in a window, which reads the clock when it asks.
    pub now: Option<i64>,
}

impl BlameUi {
    /// Forgets the lines of the file that was shown, keeping the reviewer's wish to see the
    /// gutter and the one blame thread. An answer still on its way is dropped by `seq`.
    pub fn forget_lines(&mut self) {
        self.ready();
    }

    /// Forgets the lines, the error and the range asked for: what a new file needs.
    pub fn ready(&mut self) {
        self.file = None;
        self.error = None;
        self.requested = None;
        self.path = None;
        self.rev = None;
    }
}

impl AppState {
    /// Whether the gutter can show here: Repo View's Source view of a text file.
    pub fn blame_available(&self) -> bool {
        self.view() == WorkspaceView::Repo
            && self.main_view_mode == MainViewMode::Source
            && self
                .source_view
                .as_ref()
                .is_some_and(|source| !source.blob.is_binary && !source.blob.truncated)
    }

    /// Why the gutter cannot show here, in the words both apps use when it is asked for.
    pub fn blame_unavailable_message(&self) -> &'static str {
        if self.main_view_mode != MainViewMode::Source {
            "Blame shows in the Source view: press o to read the file."
        } else {
            "Blame is not available for a binary file or one over the load limit."
        }
    }

    /// `B`: show or hide the blame gutter beside the Source view. In Review View it changes
    /// nothing, so that view behaves as it always has.
    pub fn toggle_blame(&mut self) {
        if self.view() != WorkspaceView::Repo {
            return;
        }
        if self.blame.shown {
            self.blame.shown = false;
            // An answer still on its way belongs to a gutter that is no longer shown.
            self.blame.seq += 1;
            self.blame.loading = false;
            self.blame.forget_lines();
            self.main_rows_changed();
            self.status_message = Some("Blame gutter hidden.".to_string());
            return;
        }
        if !self.blame_available() {
            self.blame.shown = false;
            self.status_message = Some(self.blame_unavailable_message().to_string());
            return;
        }
        self.blame.shown = true;
        self.blame.announced = false;
        self.blame.ready();
        self.request_blame_around(self.cursor_line_in_pane());
        self.main_rows_changed();
        // A state that waits for its answers already has them: its status is the one the
        // answer set.
        if let Some(error) = &self.blame.error {
            self.status_message = Some(error.clone());
        } else if self.blame.loading {
            self.status_message = Some("Reading the blame…".to_string());
        }
    }

    /// Turns the gutter on if it is off, as the File Info row does. Never hides it.
    pub fn show_blame(&mut self) {
        if !self.blame.shown {
            self.toggle_blame();
        }
    }

    /// The line of the file in the pane the keyboard's cursor rests on.
    pub fn cursor_line_in_pane(&self) -> u32 {
        self.active_diff_cursor
            .map(|(_, line, _)| line)
            .unwrap_or(1)
            .max(1)
    }

    /// Whether `gb` and `gp` are the blame keys here: Repo View's Source view.
    pub fn blame_keys_act(&self) -> bool {
        self.view() == WorkspaceView::Repo && self.main_view_mode == MainViewMode::Source
    }

    /// Shows what `oid` changed, from a press on the blame gutter.
    pub fn blame_open_commit_for(&mut self, oid: &str) {
        self.blamed_commit(oid.to_string());
    }

    /// `gb`, `Enter` or a press on the gutter: what the cursor line's commit changed.
    pub fn blame_open_commit(&mut self) {
        if self.view() != WorkspaceView::Repo {
            return;
        }
        let line = self.cursor_line_in_pane();
        let Some(oid) = self
            .blame
            .file
            .as_ref()
            .and_then(|file| file.at(line))
            .and_then(|blamed| blamed.commit.as_ref())
            .map(|commit| commit.oid.clone())
        else {
            self.status_message = Some(
                "No commit to open here: the line is not committed yet or its blame is not read."
                    .to_string(),
            );
            return;
        };
        self.blamed_commit(oid);
    }

    /// Shows what `oid` changed in the file that is blamed, under the name it had there.
    fn blamed_commit(&mut self, oid: String) {
        let commits = self.blame.file.as_ref().map(|file| file.lines.iter());
        let blamed = commits.and_then(|mut lines| {
            lines.find_map(|line| line.commit.as_ref().filter(|commit| commit.oid == oid))
        });
        let there = blamed.and_then(|commit| commit.path_at_commit.clone());
        let path = there.or_else(|| Some(self.blame.file.as_ref()?.blame_path.clone()));
        self.show_commit(oid, path);
    }

    /// `gp`: blame the parent of the cursor line's commit at the path the file had there, and
    /// remember where the reviewer was so `Ctrl-o` comes back.
    pub fn blame_parent(&mut self) {
        if self.view() != WorkspaceView::Repo {
            return;
        }
        let line = self.cursor_line_in_pane();
        let Some(target) = self
            .blame
            .file
            .as_ref()
            .and_then(|file| file.parent_target(line))
        else {
            self.status_message = Some(
                "No earlier version to blame: the line's commit is the first one for this file."
                    .to_string(),
            );
            return;
        };
        if let Some(current) = self.current_jump_location() {
            self.jump_history.push(current);
        }
        // The lines of the file being left stay until its version arrives; the answer is the
        // one load site that asks for the source, and it asks for one blame after it.
        self.leave_for_version(&target.path);
        self.open_repo_file_at_rev(&target.path, &target.rev, target.line);
        self.status_message = Some("Blaming the parent commit.".to_string());
    }

    /// A new source file (or another version of it) is in the pane: its lines are not the
    /// ones the gutter held.
    pub fn blame_after_source_loaded(&mut self) {
        self.blame.ready();
        if self.blame.shown && self.blame_available() {
            self.request_blame_around(self.cursor_line_in_pane());
        } else {
            // Nothing new will be asked for: an answer for the old lines must not land.
            self.blame.seq += 1;
            self.blame.loading = false;
        }
        self.main_rows_changed();
    }

    /// Asks for a wider range when the cursor or the rows in view are beyond the lines the
    /// gutter holds.
    pub fn blame_ensure_visible(&mut self) {
        if !self.blame.shown || !self.blame_available() {
            return;
        }
        let cursor = self.cursor_line_in_pane();
        let visible = self.main_rows_in_view();
        let Some(file) = self.blame.file.as_ref() else {
            self.request_blame_around(cursor);
            return;
        };
        let covers = file.covers(cursor);
        // The rows of the Source view are its lines: row `i` is line `i + 1`, and the end of
        // the range is the line after the last one in view.
        let first_in_view = visible.start as u32 + 1;
        let last_in_view = visible.end as u32;
        let view_covers =
            visible.is_empty() || (file.covers(first_in_view) && file.covers(last_in_view));
        // The view is what the reviewer reads: a cursor scrolled far out of it is never
        // chased, or it and the view would ask for each other's lines frame after frame. Only
        // a cursor inside the view (or one with no view to speak for it) decides that the
        // lines that ended at its edge need more.
        let cursor_in_view = visible.is_empty() || (first_in_view..=last_in_view).contains(&cursor);
        // Only an edge the file goes on past is worth another call: the top of the file has
        // nothing above it to blame, and the bottom of a whole answer has nothing below it.
        let near_top =
            cursor_in_view && file.first_line > 1 && cursor <= file.first_line + BLAME_MARGIN / 4;
        let near_bottom =
            cursor_in_view && file.partial && cursor + BLAME_MARGIN / 4 >= file.last_line();
        if (cursor_in_view && !covers) || !view_covers || near_top || near_bottom {
            // A view the answer does not cover is what the reader is looking at: ask around
            // it, not around a cursor that may be far away.
            let line = if !view_covers && !visible.is_empty() {
                last_in_view
            } else if near_top && !visible.is_empty() {
                first_in_view
            } else {
                cursor
            };
            self.request_blame_around(line.max(1));
        }
    }

    /// The range a reviewer at `line` needs, or `None` while the lines they would see are
    /// already there.
    fn blame_wanted_range(&self, line: u32) -> Option<RangeInclusive<u32>> {
        let near_edge = BLAME_MARGIN / 4;
        match self.blame.requested.as_ref() {
            Some(range) if line > *range.start() + near_edge && line + near_edge < *range.end() => {
                None
            }
            Some(range) => {
                let start = (*range.start()).min(*viewport_range(line).start()).max(1);
                let end = (*range.end()).max(*viewport_range(line).end());
                let width = end.saturating_sub(start).saturating_add(1);
                if width > MAX_BLAME_LINES {
                    Some(viewport_range(line))
                } else if start == *range.start() && end == *range.end() {
                    None
                } else {
                    Some(start..=end)
                }
            }
            None => Some(viewport_range(line)),
        }
    }

    /// Asks for the lines around `line`, taking over from a run that is on its way.
    pub fn request_blame_around(&mut self, line: u32) {
        let Some(source) = &self.source_view else {
            return;
        };
        let path = source.path.clone();
        let rev = self.source_rev.clone();
        if self.blame.path.as_deref() != Some(path.as_str()) || self.blame.rev != rev {
            self.blame.ready();
            self.blame.path = Some(path.clone());
            self.blame.rev = rev.clone();
        }
        let Some(range) = self.blame_wanted_range(line) else {
            return;
        };
        let Some(workspace) = &self.workspace else {
            return;
        };
        // A newer request takes over from the one on its way: the thread keeps the newest.
        self.blame.seq += 1;
        self.blame.loading = true;
        self.blame.requested = Some(range.clone());
        let seq = self.blame.seq;
        let job = BlameJob {
            seq,
            git: workspace.git.clone(),
            context: workspace.context.clone(),
            target: self.repo_target(),
            request: BlameRequest { path, rev, range },
            now: self
                .blame
                .now
                .unwrap_or_else(|| chrono::Utc::now().timestamp()),
        };
        // One blame thread for the whole window, woken through the same waker the other
        // background runs use.
        let run = self
            .blame
            .run
            .get_or_insert_with(|| BlameRun::start(self.repository.waker()));
        run.request(job);
        if self.background.waits() {
            let mut answer = run.wait();
            while answer.seq != seq {
                // An older answer for a request this one overtook.
                answer = run.wait();
            }
            self.apply_blame_answer(answer.seq, answer.result.map_err(|error| error.to_string()));
        }
    }

    /// Takes the answer of a running blame, and reports whether anything changed.
    pub fn poll_blame(&mut self) -> bool {
        let Some(answer) = self.blame.run.as_ref().and_then(BlameRun::poll) else {
            return false;
        };
        self.apply_blame_answer(answer.seq, answer.result.map_err(|error| error.to_string()))
    }

    pub(crate) fn apply_blame_answer(
        &mut self,
        seq: u64,
        result: Result<BlameFile, String>,
    ) -> bool {
        if seq != self.blame.seq {
            // A request another one overtook: its answer changes nothing.
            return false;
        }
        self.blame.loading = false;
        match result {
            Ok(file) => {
                let same_file = self
                    .source_view
                    .as_ref()
                    .is_some_and(|source| source.path == file.path)
                    && self.blame.rev == self.source_rev;
                if !same_file {
                    return false;
                }
                self.blame.error = None;
                self.blame.file = Some(file);
                if !self.blame.announced {
                    self.blame.announced = true;
                    self.status_message = Some("Blame read.".to_string());
                }
            }
            Err(message) => {
                self.blame.file = None;
                self.blame.error = Some(message.clone());
                self.status_message = Some(message);
                // The thread's answer ended it: the next request starts a new one.
                self.blame.run = None;
            }
        }
        self.main_rows_changed();
        true
    }

    /// The strip under the pane naming the cursor line's commit. `None` when the gutter is
    /// off or the line's blame is not read.
    pub fn blame_strip(&self) -> Option<String> {
        let file = self.blame.file.as_ref()?;
        let line = self.cursor_line_in_pane();
        let blamed = file.at(line)?;
        if blamed.uncommitted {
            return Some("Not committed yet in this file.".to_string());
        }
        strip_text(file, line)
    }
}
