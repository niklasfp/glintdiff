//! The Code tab: any file of the repository as the item that is open has it, with its search,
//! its outline and what is known about it.
//!
//! What the page holds beyond the file in the main pane is in [`CodeUi`]: which side of the
//! list on the left shows and its search (`search_ui.rs`), and the commits above the file with
//! the way back from an older version (`file_time.rs`).
//!
//! The side panel is one page here: the outline of the file above what is known about it and
//! who has worked on it. [`InspectorTab::AstSymbols`] and [`InspectorTab::FileInfo`] are its two
//! parts and say which one the panel's keys are for; the assistant is beside it.

use rune::{Cursor, El, ScrollSpec, col, row, text};
use rune_kit::Kit;

use crate::file_time::{FileTime, LineAsked, NowPlace};
use crate::frame_ui::WindowTab;
use crate::search_ui::{CodeList, SearchPlace, SearchUi};
use crate::theme::GuiTheme;
use crate::{AppState, InspectorTab};

/// What Code knows beyond the file in its pane.
#[derive(Debug, Default)]
pub struct CodeUi {
    pub list: CodeList,
    pub(crate) search: SearchUi,
    /// The commits of the file above it, while they are open.
    pub time: Option<FileTime>,
    /// Where the reader was in the version of now, while an older one shows.
    pub(crate) now: Option<NowPlace>,
    /// The lines that are being worked out in another version, each for something else, and
    /// the last such question.
    pub(crate) asked: Vec<LineAsked>,
    pub(crate) line_seq: u64,
    /// The file whose commits were open when the item was left: they are read again when it is
    /// back in the pane.
    pub(crate) time_again: Option<String>,
    /// The answer that was there before the version it is for was asked for.
    pub(crate) found: Option<u32>,
}

/// The part of the side panel with what is known about the file: its viewport.
pub const FILE_FACTS_SCROLL_KEY: &str = "file-facts-scroll";

/// What Code showed in a review that is not on screen: the side of its list and the search.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CodePlace {
    list: CodeList,
    search: Option<SearchPlace>,
    /// The file whose commits were above it.
    time: Option<String>,
    now: Option<NowPlace>,
}

impl AppState {
    /// What Code shows beyond its file, for when this review is opened again.
    pub(crate) fn code_page_place(&self) -> CodePlace {
        CodePlace {
            list: self.code.list,
            search: self.search_place(),
            time: self
                .file_time_path()
                .or_else(|| self.code.time_again.clone()),
            now: self.code.now.clone().map(NowPlace::without_text),
        }
    }

    /// Code as `place` has it: of the review that comes on screen, or a fresh one.
    pub(crate) fn restore_code_page(&mut self, place: CodePlace) {
        self.restore_search(place.search);
        self.code.list = place.list;
        self.code.time = None;
        self.code.asked.clear();
        self.code.now = place.now;
        self.code.time_again = place.time;
    }

    /// Whether All files has the text of a file in the pane, and not the diff of a changed one.
    pub(crate) fn reads_text_of_files(&self) -> bool {
        self.tab() == WindowTab::Code && self.main_view_mode == crate::MainViewMode::Source
    }

    /// Code is about to come on screen for the review the reader is in: a ref it remembers is
    /// left, with where the reader was in it.
    pub(crate) fn leave_remembered_ref(&mut self) {
        let memory = self.views.memory_of(crate::WorkspaceView::Repo);
        if memory.browse_ref.is_some() {
            self.forget_browse_ref();
            self.frame.code_place = None;
        }
    }
}

/// A button above the file that turns something on and off.
pub(crate) fn header_toggle(
    key: &'static str,
    label: &'static str,
    on: bool,
    help: &'static str,
    act: impl Fn(&mut AppState) + 'static,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .checked(on)
        .help(help)
        .px(8.0)
        .py(4.0)
        .radius(5.0)
        .fill(if on { theme.accent } else { theme.bar })
        .border(
            1.0,
            if on {
                theme.accent
            } else {
                theme.border_subtle
            },
        )
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| act(st))
        .child(text(label).font(theme.small(kit)).color(if on {
            theme.on_accent
        } else {
            theme.ink
        }))
}

/// The line over a file on All files: whether it is part of the review, and the way back.
pub const REVIEW_LINE_KEY: &str = "review-line";

/// Whether there is a review to go back to from All files: one that changes something, and not
/// the tree of a ref, which has a way back of its own.
pub(crate) fn has_way_back(s: &AppState) -> bool {
    !s.is_read_only_browse() && !(s.entries.is_empty() && s.changes_are_listed())
}

impl AppState {
    /// Changed shows the text of a file the review does not change: it was opened before the
    /// changes were listed, or it was one of them then.
    pub(crate) fn changes_show_no_change(&self) -> bool {
        self.tab() == WindowTab::Changes
            && self.main_view_mode == crate::MainViewMode::Source
            && self
                .shown_path()
                .is_some_and(|path| self.is_no_change(path))
    }

    /// The way back to the review: to Changed as it was left, and there from a file that is no
    /// change to the first one that is.
    pub(crate) fn back_to_review(&mut self, tx: Option<&mut rune::Tx>) {
        if self.changes_show_no_change() {
            self.show_first_file();
        } else {
            self.show_tab(WindowTab::Changes, tx);
        }
    }
}

/// Says over a file on All files whether it is part of the review. The button beside it leads
/// back to where the review was left; it is where the one over the diff of a commit is.
pub(crate) fn review_line(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let says = match s.tab() {
        WindowTab::Code => true,
        WindowTab::Changes => s.changes_show_no_change(),
        WindowTab::Overview | WindowTab::History => false,
    };
    if !says || !has_way_back(s) || !s.changes_are_listed() {
        return None;
    }
    let changed = s.shown_path().is_some_and(|path| s.is_change(path));
    let (said, color, fill) = if s.source_rev.is_some() {
        (
            "An older version of the file, not part of this review",
            theme.info,
            theme.info.alpha(0.10),
        )
    } else if changed {
        ("Changed in this review", theme.ink_secondary, theme.panel)
    } else {
        (
            "Not part of this review: it does not change this file",
            theme.info,
            theme.info.alpha(0.10),
        )
    };
    Some(
        row()
            .key(REVIEW_LINE_KEY)
            .w_full()
            .px(12.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .fill(fill)
            .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
            .child(
                text(said)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0)
                    .font(theme.small(kit))
                    .color(color),
            )
            .child(crate::commits_ui::back_to_review(theme, kit)),
    )
}

/// Whether the side panel shows the page about the file: the outline and the facts.
pub(crate) fn shows_file_page(s: &AppState) -> bool {
    s.tab() == WindowTab::Code
        && matches!(
            s.inspector_tab,
            InspectorTab::AstSymbols | InspectorTab::FileInfo
        )
}

/// The button that shows the page about the file instead of the assistant.
pub(crate) fn file_page_button(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let active = shows_file_page(s);
    row()
        .key("tab-file-page")
        .px(8.0)
        .py(4.0)
        .radius(4.0)
        .fill(if active { theme.selected_bg } else { theme.bar })
        .on_press(|st: &mut AppState| {
            if !shows_file_page(st) {
                st.show_inspector_tab(InspectorTab::AstSymbols);
            }
        })
        .child(text("This file").font(theme.small(kit)).color(if active {
            theme.accent
        } else {
            theme.muted
        }))
}

/// The page about the file: its outline, then what is known about it. Each scrolls on its own,
/// and the heading of each takes the panel's keys to it.
pub(crate) fn render_file_page(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let heading = |key: &'static str, label: &'static str, tab: InspectorTab| {
        let active = s.inspector_tab == tab;
        row()
            .key(key)
            .role("button")
            .label(label)
            .checked(active)
            .w_full()
            .px(12.0)
            .pt(10.0)
            .pb(4.0)
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut AppState| st.show_inspector_tab(tab))
            .child(
                text(label)
                    .font(theme.section_heading(kit))
                    .color(if active { theme.accent } else { theme.muted }),
            )
    };
    let facts = kit.scroll_bar(
        col()
            .key(FILE_FACTS_SCROLL_KEY)
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .w_full()
                    // In line with the heading above.
                    .px(12.0)
                    .pb(8.0)
                    .child(crate::views::render_file_info_body(s, theme, kit)),
            ),
    );
    let part = || col().w_full().grow(1.0).flex_basis(0.0).min_h(0.0);
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(
            part()
                .child(heading("tab-ast", "Outline", InspectorTab::AstSymbols))
                .child(crate::symbols_ui::render_symbols_tab(s, theme, kit)),
        )
        .child(
            part()
                .border_sides([1.0, 0.0, 0.0, 0.0], theme.border_subtle)
                .child(heading(
                    "tab-file-info",
                    "About this file",
                    InspectorTab::FileInfo,
                ))
                .child(facts),
        )
}
