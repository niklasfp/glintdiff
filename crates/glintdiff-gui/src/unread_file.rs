//! A file that could not be read, in the main pane.
//!
//! While a file loads the pane keeps the one before it. Once the load has failed the pane belongs
//! to the file that was asked for: its name, what went wrong, and what can be done. The file from
//! before leaves the pane for good, so that nothing (a mark, a copy, the Outline) is about a file
//! that is not on screen; where the reader was in it is kept for when they go back.

use glintdiff_core::ReviewedFileEntry;
use rune::{Cursor, El, Tx, col, row, text};
use rune_kit::Kit;

use crate::places::MainPlace;
use crate::submodule_ui::NO_EDITOR_FOR_SUBMODULE;
use crate::theme::GuiTheme;
use crate::{AppState, MainViewMode};

pub const TRY_AGAIN_KEY: &str = "unread-try-again";
pub const EDITOR_KEY: &str = "unread-editor";
pub const PATH_KEY: &str = "unread-path";

/// The file that could not be read.
#[derive(Debug)]
pub(crate) struct UnreadFile {
    /// What was asked for.
    asked: MainPlace,
    /// What went wrong, in the words of the worker.
    why: String,
    /// Where the reader was in the file the pane showed until then.
    left: Option<MainPlace>,
    /// Whether there was a file at the path on disk.
    on_disk: bool,
}

impl UnreadFile {
    /// Its path, when it is the file as the commit `rev` has it.
    pub(crate) fn of_commit(&self, rev: &str) -> Option<&str> {
        (self.asked.rev.as_deref() == Some(rev)).then_some(self.asked.path.as_str())
    }
}

impl AppState {
    /// `asked` could not be read, and `left` is where the reader was in the file the pane still
    /// shows: that file goes.
    pub(crate) fn file_not_read(&mut self, asked: MainPlace, why: String, left: Option<MainPlace>) {
        let left = left.or_else(|| self.unread.take()?.left);
        let cursor = self.nav_cursor.take();
        self.clear_pane();
        self.main_view_mode = asked.view;
        self.close_find();
        self.nav_cursor = cursor;
        self.selected_path = Some(asked.path.clone());
        // It is where the reader is: a tab that is shown again asks for it once more.
        self.returning_to = Some(asked.clone());
        let workdir = self.workspace.as_ref().map(|ws| &ws.context.workdir);
        self.unread = Some(UnreadFile {
            on_disk: workdir.is_some_and(|dir| dir.join(&asked.path).is_file()),
            asked,
            why,
            left,
        });
    }

    /// The file the pane says could not be read. `None` once another one is on its way.
    pub(crate) fn unread_file(&self) -> Option<&UnreadFile> {
        let unread = self.unread.as_ref()?;
        let selected = self.selected_path.as_ref() == Some(&unread.asked.path);
        (selected && self.main_pane_is_empty() && self.pending_load().is_none()).then_some(unread)
    }

    /// Asks for the file once more that could not be read.
    pub fn read_unread_file_again(&mut self) {
        if let Some(asked) = self.unread_file().map(|unread| unread.asked.clone()) {
            self.open_place(asked);
        }
    }

    /// The reader goes back to the file that was in the pane before one that could not be read:
    /// it opens where they left it. Returns whether it was that file.
    pub(crate) fn goes_back_from_unread(
        &mut self,
        path: &str,
        view: MainViewMode,
        rev: Option<&str>,
    ) -> bool {
        let is_left = |place: &mut MainPlace| {
            place.path == path && place.view == view && place.rev.as_deref() == rev
        };
        // A jump goes to a line of its own.
        if self.jump_is_on_its_way() {
            return false;
        }
        let unread = self.unread.as_mut();
        let left = unread.and_then(|unread| unread.left.take_if(is_left));
        left.is_some_and(|place| self.open_place(place))
    }

    /// Whether the editor can open the file that could not be read: it is on disk, as the review
    /// has it. A submodule is a folder there.
    fn editor_may_help(&self) -> bool {
        self.unread_file()
            .is_some_and(|unread| unread.on_disk && unread.asked.rev.is_none())
            && self.config.target.is_checked_out()
            && !self.is_read_only_browse()
    }

    /// **Editor** and `e` for the file that could not be read. Returns whether the pane is of
    /// one.
    pub(crate) fn open_unread_in_editor(&mut self) -> bool {
        let Some(path) = self.unread_file().map(|unread| unread.asked.path.clone()) else {
            return false;
        };
        let is_submodule = |entry: &ReviewedFileEntry| {
            entry.stat.path == path && (entry.stat.is_submodule() || entry.stat.is_submodule_now())
        };
        if self.editor_may_help() {
            self.launch_editor(1);
        } else if self.entries.iter().any(is_submodule) {
            self.status_message = Some(NO_EDITOR_FOR_SUBMODULE.to_string());
        } else {
            self.status_message = Some(format!("There is no file {path} on disk."));
        }
        true
    }
}

/// The path of the file, what went wrong and what can be done.
pub(crate) fn render(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let unread = s.unread_file()?;
    let button = |key: &'static str, label: &'static str, main: bool| {
        let (fill, border, ink) = match main {
            true => (theme.accent, theme.accent, theme.on_accent),
            false => (theme.bar, theme.border_subtle, theme.ink),
        };
        row()
            .key(key)
            .role("button")
            .label(label)
            .px(10.0)
            .py(5.0)
            .radius(5.0)
            .fill(fill)
            .border(1.0, border)
            .cursor(Cursor::Pointer)
            .child(text(label).font(theme.small(kit)).color(ink))
    };
    let editor = s.editor_may_help().then(|| {
        button(EDITOR_KEY, "Editor", false)
            .help("Open the file in your editor")
            .on_press(|st: &mut AppState| st.open_in_editor(1))
    });
    Some(
        col()
            .w_full()
            .min_w(0.0)
            .padding(24.0)
            .gap(10.0)
            .child(
                text(unread.asked.path.clone())
                    .key(PATH_KEY)
                    .truncate_head()
                    .help_when_truncated(crate::tooltips::wrappable(&unread.asked.path))
                    .font(theme.mono(kit))
                    .color(theme.ink),
            )
            .child(
                text(format!(
                    "This file could not be read: {}.",
                    unread.why.trim_end_matches('.')
                ))
                .w_full()
                .wrap_anywhere()
                .font(theme.ui(kit))
                .color(theme.crit),
            )
            .child(
                row()
                    .gap(8.0)
                    .pt(4.0)
                    .child(
                        button(TRY_AGAIN_KEY, "Try again", true).on_press(
                            |st: &mut AppState, _tx: &mut Tx| st.read_unread_file_again(),
                        ),
                    )
                    .children(editor),
            ),
    )
}
