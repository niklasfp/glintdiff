//! The head of the file in the main pane, the same over a diff, over what one commit changed and
//! over a file on All files: the path, how much there is, and what can be done with it.
//!
//! It takes one line where there is room and never more than two. The path, the counts,
//! **+ Comment** and **Mark Reviewed** are always there. Of the other buttons those that do not
//! fit are in the menu of **⋯**, by the same names and with their keys: the editor goes first and the
//! switch between the diff and the text of the file last. While another file is on its way, its
//! name can stand in the place of the counts. The widths are measured, so nothing
//! wraps by itself and no button ends up alone on a line. Back and forward are no action on the
//! file and stand in the title bar (`frame_ui`).

use std::cell::RefCell;

use rune::{Align, Cursor, El, Key, KeyEvent, LiveRegion, Side, Tx, col, el, row, text};
use rune_kit::Kit;

use crate::frame_ui::WindowTab;
use crate::theme::GuiTheme;
use crate::{AppState, COMPOSER_INPUT_KEY, MainViewMode};

/// The button that opens the menu of what has no room, and the menu.
pub const MORE_KEY: &str = "btn-file-more";
pub const MORE_MENU_KEY: &str = "file-more-menu";
const MORE_ROWS_KEY: &str = "file-more-rows";
/// The line of the path, and the one below it when there are two.
pub const FIRST_LINE_KEY: &str = "file-head-first";
pub const SECOND_LINE_KEY: &str = "file-head-second";
/// How much there is.
pub const COUNTS_KEY: &str = "file-head-counts";
const MORE_MENU_WIDTH: f32 = 210.0;

const GAP: f32 = 8.0;
/// What the head takes from the width of its pane at both sides, rounded up.
const INSET: f32 = 32.0;
/// The space at both sides of the words of a button, and of the one that marks the file.
const BUTTON_INSET: f32 = 8.0;
const MARK_INSET: f32 = 10.0;

/// Something that can be done with the file in the pane, as a button and as a row of the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileAct {
    Comment,
    /// From the diff to the text of the file.
    Source,
    /// And back.
    Diff,
    Blame,
    History,
    Preview,
    FullFile,
    /// `$EDITOR` at the line of the cursor in the diff.
    Editor,
    /// `$EDITOR` at the start of a file that is read.
    SourceEditor,
}

/// How a button is drawn.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    Plain,
    /// What it turns on is on.
    On,
    /// The same, for what is drawn beside the lines or above them.
    Strong,
    /// There is nothing to do; a press says why.
    Muted,
}

impl FileAct {
    pub fn key(self) -> &'static str {
        match self {
            Self::Comment => "btn-file-comment",
            Self::Source => "btn-view-source",
            Self::Diff => "btn-view-diff",
            Self::Blame => "btn-source-blame",
            Self::History => "btn-source-history",
            Self::Preview => "btn-toggle-preview",
            Self::FullFile => "btn-full-ctx",
            Self::Editor => "btn-open-editor",
            Self::SourceEditor => "btn-source-editor",
        }
    }

    /// Its row in the menu.
    pub fn row_key(self) -> String {
        format!("more-{}", self.key())
    }

    /// What the button says.
    fn words(self) -> &'static str {
        match self {
            Self::Comment => "+ Comment",
            _ => self.name(),
        }
    }

    /// Its name in the menu and for assistive technology.
    pub fn name(self) -> &'static str {
        match self {
            Self::Comment => "Comment",
            Self::Source => "Source",
            Self::Diff => "Diff",
            Self::Blame => "Blame",
            Self::History => "History",
            Self::Preview => "Preview",
            Self::FullFile => "Full File",
            Self::Editor | Self::SourceEditor => "Editor",
        }
    }

    /// The key that does the same.
    fn shortcut(self) -> &'static str {
        match self {
            // `c` writes about the line of the cursor, which is something else.
            Self::Comment => "",
            Self::Source | Self::Diff => "o",
            Self::Blame => "B",
            Self::History => "H",
            Self::Preview => "M",
            Self::FullFile => "F",
            Self::Editor | Self::SourceEditor => "e",
        }
    }

    fn help(self, s: &AppState) -> &'static str {
        match self {
            Self::Comment if s.composes_on_first_hunk() => {
                "Comment on the first line of the first hunk"
            }
            Self::Comment => "Comment on the file",
            Self::Source => "The text of the file (o)",
            Self::Diff => "What changed in the file (o)",
            Self::Blame => "Who last changed each line (B)",
            Self::History => "The file through time (H)",
            Self::Preview => "The file as it is meant to look (M)",
            Self::FullFile => "The lines between the changes too (F)",
            Self::Editor | Self::SourceEditor => "Open the file in your editor (e)",
        }
    }

    /// When it goes into the menu: the lowest goes first. `None` for what stays in sight.
    fn goes(self) -> Option<u8> {
        match self {
            Self::Comment => None,
            Self::Editor | Self::SourceEditor => Some(LAST_BEFORE_SECOND_LINE),
            Self::FullFile => Some(2),
            Self::Preview => Some(3),
            Self::Blame => Some(4),
            Self::History => Some(5),
            Self::Source | Self::Diff => Some(LAST_TO_GO),
        }
    }

    fn look(self, s: &AppState) -> Look {
        let when = |on: bool, look: Look| if on { look } else { Look::Plain };
        match self {
            Self::Comment | Self::Source | Self::Editor | Self::SourceEditor => Look::Plain,
            Self::Diff => Look::On,
            Self::Blame => when(s.blame.shown, Look::Strong),
            Self::History => when(s.file_time_open(), Look::Strong),
            Self::Preview if s.preview.active => Look::On,
            Self::Preview => {
                let shows = s.preview_subject().is_some_and(|p| p.unavailable.is_none());
                when(!shows, Look::Muted)
            }
            Self::FullFile => when(s.diff_opts.expand_all_context, Look::On),
        }
    }

    /// Whether it turns something on and off, and so says which of the two it is.
    fn is_switch(self) -> bool {
        matches!(
            self,
            Self::Blame | Self::History | Self::Preview | Self::FullFile
        )
    }

    fn run(self, s: &mut AppState, tx: &mut Tx) {
        match self {
            Self::Comment => {
                s.open_composer(None, None);
                tx.focus_when_shown(COMPOSER_INPUT_KEY, false);
            }
            Self::Source | Self::Diff => s.toggle_diff_source_mode(),
            Self::Blame => s.toggle_blame(),
            Self::History => s.toggle_file_time(),
            Self::Preview => s.toggle_preview(),
            Self::FullFile => s.toggle_full_context(),
            Self::Editor => {
                let line = s.active_diff_cursor.map_or(1, |(_, line, _)| line);
                s.open_in_editor(line);
            }
            Self::SourceEditor => s.open_in_editor(1),
        }
    }
}

/// What goes into the menu before the head takes a second line.
const LAST_BEFORE_SECOND_LINE: u8 = 1;
const LAST_TO_GO: u8 = 6;

/// What a head is made of.
pub(crate) struct FileHead<'a> {
    pub key: &'static str,
    pub path: &'a str,
    /// The word before the path that says what is shown of the file.
    pub badge: Option<&'static str>,
    /// How much there is.
    pub counts: Option<String>,
    /// In the order they are drawn.
    pub acts: Vec<FileAct>,
    /// The words of the button that marks the file, and whether it is reviewed.
    pub mark: Option<(&'static str, bool)>,
}

/// How a head is laid out: in one line or two, and up to where the buttons are in the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fit {
    two_lines: bool,
    hidden: u8,
}

/// The widths a layout is found by. Every width has the gap before it in it.
struct Widths {
    /// The path at its narrowest and the button at the end of its line.
    first_line: f32,
    counts: f32,
    more: f32,
    acts: Vec<(Option<u8>, f32)>,
}

impl Widths {
    fn below(&self, hidden: u8) -> f32 {
        let is_hidden = |goes: Option<u8>| goes.is_some_and(|goes| goes <= hidden);
        let shown: f32 = (self.acts.iter())
            .filter(|(goes, _)| !is_hidden(*goes))
            .map(|(_, width)| width)
            .sum();
        let any_hidden = self.acts.iter().any(|(goes, _)| is_hidden(*goes));
        self.counts + shown + if any_hidden { self.more } else { 0.0 }
    }

    fn fit(&self, room: f32) -> Fit {
        // One line is worth the editor, and no more than that.
        let one = (0..=LAST_BEFORE_SECOND_LINE)
            .find(|&hidden| self.first_line + self.below(hidden) <= room);
        if let Some(hidden) = one {
            return Fit {
                two_lines: false,
                hidden,
            };
        }
        let hidden = (0..LAST_TO_GO).find(|&hidden| self.below(hidden) - GAP <= room);
        Fit {
            two_lines: true,
            hidden: hidden.unwrap_or(LAST_TO_GO),
        }
    }
}

/// The open menu, and what the head on screen has in it.
#[derive(Debug, Default)]
pub struct FileHeadUi {
    /// What the cursor is on while the menu is open.
    pub(crate) menu: Option<FileAct>,
    /// The file and the tab it was opened for.
    menu_of: Option<(String, WindowTab)>,
    hidden: RefCell<Vec<FileAct>>,
}

impl AppState {
    /// Called by every view before a head is drawn.
    pub(crate) fn no_file_head_yet(&self) {
        self.file_head.hidden.borrow_mut().clear();
    }

    /// What of the head on screen is in its menu.
    pub fn file_head_hidden(&self) -> Vec<FileAct> {
        self.file_head.hidden.borrow().clone()
    }

    pub fn toggle_file_menu(&mut self) {
        if self.file_head.menu.take().is_none() {
            self.file_head.menu = self.file_head.hidden.borrow().first().copied();
            self.file_head.menu_of = self.file_of_menu();
            if self.file_head.menu.is_some() {
                self.pending_focus = Some(MORE_ROWS_KEY);
            }
        }
    }

    fn file_of_menu(&self) -> Option<(String, WindowTab)> {
        Some((self.shown_path()?.to_string(), self.tab()))
    }

    /// Called by the poll of every frame, after what has arrived. The menu is about one file and
    /// goes with it. A pane that grew has buttons again: the cursor of the open menu is on
    /// something that is still in it, and an empty menu is closed.
    pub(crate) fn follow_file_menu(&mut self) {
        if self.file_head.menu.is_some() && self.file_head.menu_of != self.file_of_menu() {
            self.file_head.menu = None;
        }
        let drawn = self.frame.window_width.get() > 0.0;
        if let Some(act) = self.file_head.menu.filter(|_| drawn) {
            let hidden = self.file_head.hidden.borrow();
            if !hidden.contains(&act) {
                self.file_head.menu = hidden.first().copied();
            }
        }
    }

    /// The list and the comments, both dragged wide, take the room of some buttons, for a scene
    /// and the tests.
    pub(crate) fn leave_file_no_room(&mut self) {
        self.inspector_open = true;
        self.inspector_width = crate::MAX_INSPECTOR_WIDTH;
        self.nav_width = crate::MAX_NAV_WIDTH;
    }

    fn choose_from_file_menu(&mut self, act: FileAct, tx: &mut Tx) {
        self.file_head.menu = None;
        act.run(self, tx);
    }
}

pub(crate) fn render(head: FileHead, s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let small = theme.small(kit);
    let advance = |words: &str| rune::text::advance(words, small).ceil();
    let button_width = |words: &str| advance(words) + 2.0 * BUTTON_INSET + GAP;
    let room = (s.main_pane_width()).map_or(f32::INFINITY, |pane| (pane - INSET).max(0.0));

    let badge = head.badge.map(|words| badge(words, theme, kit));
    let badge_width = head.badge.map_or(0.0, |words| {
        rune::text::advance(words, theme.mono_small(kit)).ceil() + 14.0 + GAP
    });
    let mark_width = (head.mark).map_or(0.0, |(words, _)| advance(words) + 2.0 * MARK_INSET + GAP);
    let beside_path = badge_width + mark_width;
    let name = head.path.rsplit('/').next().unwrap_or(head.path);
    // The one button of a head without counts would be alone on a second line: it stays beside
    // the path, however long that is.
    let only_button = match head.acts[..] {
        [act] if head.counts.is_none() => button_width(act.words()),
        _ => 0.0,
    };
    // With the ellipsis of the folders before it.
    let name_width = (rune::text::advance(&format!("…{name}"), theme.mono(kit)).ceil() + 2.0)
        .min((room - beside_path - only_button).max(0.0));
    let widths = Widths {
        first_line: beside_path + name_width,
        counts: head
            .counts
            .as_ref()
            .map_or(0.0, |words| advance(words) + GAP),
        more: button_width("⋯"),
        acts: (head.acts.iter())
            .map(|act| (act.goes(), button_width(act.words())))
            .collect(),
    };
    let fit = widths.fit(room);
    let (hidden, shown): (Vec<FileAct>, Vec<FileAct>) =
        (head.acts.iter()).partition(|act| act.goes().is_some_and(|goes| goes <= fit.hidden));

    // The file on its way is named beside the path. Where that could not be read it stands in the
    // place of the counts, which are of the file that leaves, and takes what else the path has
    // beyond the name. No button moves for either.
    let beyond_name = match fit.two_lines {
        true => room - beside_path - name_width,
        false => room - widths.first_line - widths.below(fit.hidden),
    };
    let counts_width = head.counts.as_deref().map_or(0.0, advance);
    let for_counts = match fit.two_lines {
        true => counts_width,
        false => counts_width + beyond_name.max(0.0),
    };
    let (mut beside, mut in_place_of_counts) = (None, None);
    if let Some(label) = crate::views::LoadingLabel::of(s, theme, kit) {
        if let Some(width) = label.fits(beyond_name - crate::views::PATH_GAP) {
            beside = Some(label.render(width, theme, kit));
        } else if head.counts.is_some()
            && let Some(width) = label.fits(for_counts)
        {
            in_place_of_counts = Some(label.render(width.max(counts_width), theme, kit));
        }
    }

    let mut others: Vec<El> = Vec::new();
    others.extend(head.counts.map(|words| {
        if let Some(label) = in_place_of_counts {
            return label;
        }
        text(words.clone())
            .key(COUNTS_KEY)
            .truncate()
            .shrink()
            .min_w(0.0)
            .help_when_truncated(words)
            .font(small)
            .color(theme.muted)
    }));
    others.extend(shown.into_iter().map(|act| button(act, s, theme, kit)));
    if !hidden.is_empty() {
        others.push(more_button(s, theme, kit));
    }
    s.file_head.hidden.replace(hidden);

    let line = |key: &'static str| row().key(key).w_full().min_w(0.0).gap(GAP).center_y();
    let path = crate::views::path_column(head.path, name_width, beside, s, theme, kit);
    let mark = head.mark.map(|(words, reviewed)| {
        row()
            .key("btn-mark-reviewed")
            .px(MARK_INSET)
            .py(4.0)
            .radius(5.0)
            .fill(if reviewed { theme.good } else { theme.accent })
            .on_press(|st: &mut AppState| st.toggle_focused_file_reviewed())
            .child(text(words).font(small).color(theme.on_accent))
    });
    // As high as a button, also without one.
    let first = line(FIRST_LINE_KEY)
        .min_h(theme.fonts.small.line_height + 8.0)
        .children(badge)
        .child(path);
    let lines = if fit.two_lines {
        vec![first.children(mark), line(SECOND_LINE_KEY).children(others)]
    } else {
        vec![first.children(others).children(mark)]
    };
    col()
        .key(head.key)
        // The buttons are where they belong at once when the width or the number of lines
        // changes. They would slide there otherwise, away from the pointer.
        .instant_changes()
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(GAP)
        .fill(theme.panel)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border)
        .children(lines)
}

fn badge(words: &'static str, theme: &GuiTheme, kit: &Kit) -> El {
    row()
        .px(6.0)
        .py(2.0)
        .radius(4.0)
        .fill(theme.selected_bg)
        .border(1.0, theme.accent)
        .child(text(words).font(theme.mono_small(kit)).color(theme.accent))
}

fn button(act: FileAct, s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let look = act.look(s);
    let (fill, border, ink) = match look {
        Look::Plain => (theme.bar, theme.border_subtle, theme.ink),
        Look::On => (theme.selected_bg, theme.accent, theme.accent),
        Look::Strong => (theme.accent, theme.accent, theme.on_accent),
        Look::Muted => (theme.bar, theme.border_subtle, theme.muted),
    };
    let button = row()
        .key(act.key())
        .role("button")
        .label(act.name())
        .help(act.help(s))
        .px(BUTTON_INSET)
        .py(4.0)
        .radius(5.0)
        .fill(fill)
        .border(1.0, border)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState, tx: &mut Tx| act.run(st, tx))
        .child(text(act.words()).font(theme.small(kit)).color(ink));
    if act.is_switch() {
        button.checked(matches!(look, Look::On | Look::Strong))
    } else {
        button
    }
}

fn more_button(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let open = s.file_head.menu.is_some();
    row()
        .key(MORE_KEY)
        .role("button")
        .label("More for this file")
        .help("More for this file")
        .px(BUTTON_INSET)
        .py(4.0)
        .radius(5.0)
        .fill(if open { theme.selected_bg } else { theme.bar })
        .border(1.0, theme.border_subtle)
        .cursor(Cursor::Pointer)
        .on_press(|st: &mut AppState| st.toggle_file_menu())
        .child(text("⋯").font(theme.small(kit)).color(theme.ink))
}

/// The keys of the open menu.
pub(crate) fn menu_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) {
    let Some(act) = s.file_head.menu else {
        return;
    };
    let hidden = s.file_head_hidden();
    let at = hidden.iter().position(|row| *row == act).unwrap_or(0);
    let last = hidden.len().saturating_sub(1);
    let to = match &e.key {
        Key::Escape => return s.file_head.menu = None,
        Key::Enter => return s.choose_from_file_menu(act, tx),
        Key::Text(t) if t == " " => return s.choose_from_file_menu(act, tx),
        Key::Down => (at + 1).min(last),
        Key::Up => at.saturating_sub(1),
        Key::Text(t) if t == "j" => (at + 1).min(last),
        Key::Text(t) if t == "k" => at.saturating_sub(1),
        Key::Home => 0,
        Key::End => last,
        _ => return,
    };
    s.file_head.menu = hidden.get(to).copied();
    tx.instant();
    if let Some(act) = s.file_head.menu {
        tx.announce(act.name(), LiveRegion::Polite);
    }
}

/// The open menu, under its button.
pub(crate) fn mount_menu(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    let hidden = s.file_head_hidden();
    let Some(chosen) = s.file_head.menu.filter(|_| !hidden.is_empty()) else {
        return;
    };
    let rows = hidden.into_iter().map(|act| {
        let look = act.look(s);
        let on = matches!(look, Look::On | Look::Strong) && act.is_switch();
        row()
            .key(act.row_key())
            .role("option")
            .label(format!("{}, {}", act.name(), act.shortcut()))
            .a11y_selected(on)
            .w_full()
            .px(8.0)
            .py(5.0)
            .gap(8.0)
            .center_y()
            .radius(5.0)
            .fill(if act == chosen {
                theme.selected_bg
            } else {
                theme.bg
            })
            .hover(theme.hover)
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut AppState, tx: &mut Tx| st.choose_from_file_menu(act, tx))
            .child(
                text(if on { "✓" } else { "" })
                    .w(12.0)
                    .font(theme.small(kit))
                    .color(theme.accent)
                    .a11y_hidden(),
            )
            .child(
                text(act.name())
                    .font(theme.small(kit))
                    .color(if look == Look::Muted {
                        theme.muted
                    } else {
                        theme.ink
                    }),
            )
            .child(el().grow(1.0))
            .child(
                text(act.shortcut())
                    .font(theme.small(kit))
                    .color(theme.muted),
            )
    });
    let card = col()
        .role("dialog")
        .label("More for this file")
        .w(MORE_MENU_WIDTH * theme.fonts.interface_scale.max(1.0))
        .radius(8.0)
        .padding(6.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .child(
            col()
                .key(MORE_ROWS_KEY)
                .role("listbox")
                .label("What can be done with the file")
                .focusable(true)
                .keyboard_focus_only()
                .w_full()
                .children(rows),
        );
    // A small menu beside its button and no question: the window behind it is not dimmed.
    overlays.push(
        crate::dialog_ui::modal(card, MORE_MENU_KEY, |st: &mut AppState| {
            st.file_head.menu = None
        })
        .anchored_fit(MORE_KEY, Side::Bottom, Align::End, 4.0),
    );
}

/// What a diff can have done with it: `of_commit` when it is what one commit changed, which is
/// read and not reviewed.
pub(crate) fn acts_of_diff(s: &AppState, has_file: bool, of_commit: bool) -> Vec<FileAct> {
    // No editor in a pull request review (the file on disk is another version) or at a path that
    // is a submodule now (what is on disk there is its directory).
    let on_disk = !of_commit && !s.shows_submodule_path() && s.config.target.is_checked_out();
    [
        (!of_commit, FileAct::Comment),
        (has_file, FileAct::Source),
        (s.preview_subject().is_some(), FileAct::Preview),
        (has_file, FileAct::FullFile),
        (on_disk, FileAct::Editor),
    ]
    .into_iter()
    .filter_map(|(offered, act)| offered.then_some(act))
    .collect()
}

/// What the text of a file can have done with it. `gone`: the file is not there any more.
pub(crate) fn acts_of_source(s: &AppState, changed: bool, gone: bool) -> Vec<FileAct> {
    let on_code = s.view() == glintdiff_core::workspace_view::WorkspaceView::Repo;
    let on_disk = s.config.target.is_checked_out() && !gone && !s.reads_old_version();
    [
        (changed && s.source_rev.is_none(), FileAct::Diff),
        (on_code && !gone, FileAct::Blame),
        // Also on a file that is gone from here: its commits still have it.
        (on_code, FileAct::History),
        (s.preview_subject().is_some(), FileAct::Preview),
        (on_disk, FileAct::SourceEditor),
    ]
    .into_iter()
    .filter_map(|(offered, act)| offered.then_some(act))
    .collect()
}

/// A scene with the menu open.
pub(crate) fn menu_scene(s: &mut AppState) {
    s.main_view_mode = MainViewMode::Diff;
    s.leave_file_no_room();
    s.set_strip_for_scene(false);
    s.file_head.menu = Some(FileAct::Editor);
    s.file_head.menu_of = s.file_of_menu();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn widths() -> Widths {
        Widths {
            first_line: 200.0,
            counts: 100.0,
            more: 30.0,
            acts: [
                FileAct::Comment,
                FileAct::Source,
                FileAct::FullFile,
                FileAct::Editor,
            ]
            .map(|act| (act.goes(), 50.0))
            .to_vec(),
        }
    }

    #[test]
    fn the_editor_goes_before_the_head_takes_a_second_line() {
        let fit = |room: f32| {
            let fit = widths().fit(room);
            (fit.two_lines, fit.hidden)
        };
        assert_eq!(fit(500.0), (false, 0));
        assert_eq!(fit(499.0), (false, 1));
        assert_eq!(fit(480.0), (false, 1));
        // Below that everything is in sight again, in two lines.
        assert_eq!(fit(479.0), (true, 0));
        assert_eq!(fit(292.0), (true, 0));
        assert_eq!(fit(291.0), (true, 1));
        assert_eq!(fit(271.0), (true, 2));
        // The switch to the text of the file is the last to go.
        assert_eq!(fit(221.0), (true, LAST_TO_GO));
        assert_eq!(fit(0.0), (true, LAST_TO_GO));
    }
}
