//! The file of the review while the diff of one commit is in the main pane.
//!
//! The pane has one diff at a time, and the reader who looks at a commit is still in the middle
//! of a file of the review: the version of it that was read stays the one on screen until `r`,
//! whatever happened to the file since. So the diff and the source that were in the pane are put
//! aside when the Commits side comes on screen, and put back when it goes, before anything else
//! shows. Where the reader was in them is not kept here: that is a [`MainPlace`] of its tab.
//!
//! Whatever changes the files of the review meanwhile says so here ([`AppState::parked_is_old`]),
//! and the file is then read again as its tab shows it.
//!
//! [`MainPlace`]: crate::places::MainPlace

use std::collections::BTreeMap;

use glintdiff_core::git::DiffTarget;
use glintdiff_core::store::DiffSide;
use glintdiff_core::workspace_view::SourceDiffGutter;
use glintdiff_core::{FocusedFileView, SourceFileView};

use crate::focus_ui::NavHeading;
use crate::symbols_ui::OutlineSearch;
use crate::{AppState, MainViewMode};

/// What the main pane held of the review.
pub(crate) struct ParkedPane {
    focused: Option<FocusedFileView>,
    source_view: Option<SourceFileView>,
    source_rev: Option<String>,
    source_gutter: Option<SourceDiffGutter>,
    shown_as: Option<(MainViewMode, DiffTarget)>,
    main_view_mode: MainViewMode,
    selected_path: Option<String>,
    nav_cursor: Option<NavHeading>,
    cursor: Option<(DiffSide, u32, Option<usize>)>,
    expanded_gaps: BTreeMap<usize, usize>,
    expand_all_context: bool,
    outline: Option<OutlineSearch>,
    /// It is not what was asked for last ([`AppState::pane_holds`]).
    is_old: bool,
}

impl ParkedPane {
    /// The path of the file that was in the pane.
    pub(crate) fn path(&self) -> Option<&str> {
        match self.main_view_mode {
            MainViewMode::Diff => Some(&self.focused.as_ref()?.stat.path),
            MainViewMode::Source => Some(&self.source_view.as_ref()?.path),
        }
    }
}

impl AppState {
    /// The Commits side comes on screen: the pane is empty until a commit's diff is in it.
    pub(crate) fn park_pane(&mut self) {
        if self.parked.is_some() {
            return;
        }
        self.drop_load();
        self.close_find();
        self.parked = Some(Box::new(ParkedPane {
            focused: self.focused.take(),
            source_view: self.source_view.take(),
            source_rev: self.source_rev.take(),
            source_gutter: self.source_gutter.take(),
            shown_as: self.shown_as.take(),
            main_view_mode: self.main_view_mode,
            selected_path: self.selected_path.take(),
            nav_cursor: self.nav_cursor.take(),
            cursor: self.active_diff_cursor.take(),
            expanded_gaps: std::mem::take(&mut self.diff_opts.expanded_gaps),
            expand_all_context: std::mem::take(&mut self.diff_opts.expand_all_context),
            outline: self.outline_search(),
            is_old: self.take_load_dropped(),
        }));
        self.clear_pane();
    }

    /// The Commits side goes from the screen: the pane has the file of the review again.
    pub(crate) fn unpark_pane(&mut self) {
        let Some(parked) = self.parked.take() else {
            return;
        };
        self.drop_load();
        self.clear_pane();
        self.focused = parked.focused;
        self.source_view = parked.source_view;
        self.source_rev = parked.source_rev;
        self.source_gutter = parked.source_gutter;
        self.shown_as = parked.shown_as;
        self.main_view_mode = parked.main_view_mode;
        self.selected_path = parked.selected_path;
        self.nav_cursor = parked.nav_cursor;
        self.active_diff_cursor = parked.cursor;
        self.diff_opts.expanded_gaps = parked.expanded_gaps;
        self.diff_opts.expand_all_context = parked.expand_all_context;
        self.set_load_dropped(parked.is_old);
        self.main_file_changed();
        match self.main_view_mode {
            MainViewMode::Diff => self.start_syntax_for_focused(false),
            MainViewMode::Source => self.start_syntax_for_source(false),
        }
        self.sync_symbol_list();
        if let Some(outline) = parked.outline {
            self.restore_outline_search(outline);
        }
        self.sync_preview_after_load(false);
        self.rebuild_file_info();
        // What was to be looked at meanwhile is the file that is back.
        self.look_once_loaded();
    }

    /// The files of the review were listed again, or a mark was stored: the file that is put
    /// aside is read again when it is back.
    pub(crate) fn parked_is_old(&mut self) {
        if let Some(parked) = &mut self.parked {
            parked.is_old = true;
        }
    }

    /// Nothing is in the main pane.
    pub(crate) fn clear_pane(&mut self) {
        self.unread = None;
        self.focused = None;
        self.focused_rev = None;
        self.source_view = None;
        self.source_rev = None;
        self.shown_as = None;
        self.main_view_mode = MainViewMode::Diff;
        self.selected_path = None;
        self.active_diff_cursor = None;
        self.highlighted_line = None;
        self.old_identifiers.clear();
        self.new_identifiers.clear();
        self.source_identifiers.clear();
        self.clear_syntax();
        self.main_file_changed();
        self.sync_symbol_list();
        self.outline_follows_afresh();
        self.sync_preview_after_load(false);
    }
}
