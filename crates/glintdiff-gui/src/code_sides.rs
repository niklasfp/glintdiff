//! The three sides of the Code tab and the switch between them: the files the review changes,
//! its commits, and every file of the repository. The switch is at the top of the list on the
//! left, whichever list that is, with the buttons that hide the list and the Outline below it.
//! While the list is hidden the page's bar starts with all three, at the very same place: none of
//! them ever moves under the pointer.
//!
//! Inside the window each side is a [`WindowTab`] of its own with a place of its own, so what
//! is true of a tab (its keyboard, its panes, what it comes back with) is true of a side.

use rune::{Cursor, El, Tx, col, row, text};
use rune_kit::Kit;

use crate::AppState;
use crate::frame_ui::WindowTab;
use crate::panel_toggle::{SidePanel, toggle_button};
use crate::theme::GuiTheme;

/// The switch between the sides.
pub const SIDE_SWITCH_KEY: &str = "code-sides";

/// The room above the switch, in the list's header and in the page's bar alike.
pub(crate) const SWITCH_TOP: f32 = 6.0;

/// What a button at the head of the list takes, with the gap beside it, and how many there are.
const HEAD_BUTTON: f32 = 32.0;
const HEAD_BUTTONS: f32 = 2.0;
/// What the names of the sides take in the default font with everything around them, and what a
/// count and each of its digits add.
const NAMES: f32 = 172.0;
const COUNT: f32 = 4.0;
const DIGIT: f32 = 7.0;

/// The sides of the Code tab, in the order of the switch.
pub const CODE_SIDES: [WindowTab; 3] = [WindowTab::Changes, WindowTab::History, WindowTab::Code];

impl AppState {
    /// The side the Code tab shows, or shows when it is opened: the one it was left on, and at
    /// first what the review changes.
    pub fn code_side(&self) -> WindowTab {
        match self.tab() {
            WindowTab::Overview => self.frame.side.unwrap_or(WindowTab::Changes),
            side => side,
        }
    }

    /// Notes the side on screen, before another tab comes there.
    pub(crate) fn note_code_side(&mut self) {
        self.frame.side = Some(self.code_side());
    }

    /// How many entries a side lists, where that says something: every file of the repository
    /// is a number nobody asked for.
    fn side_count(&self, side: WindowTab) -> Option<usize> {
        match side {
            WindowTab::Changes => Some(self.summary.total_files),
            WindowTab::History => {
                let context = &self.workspace.as_ref()?.context;
                // A list that was cut names no number.
                (!context.commits_cut).then_some(context.commits.len())
            }
            WindowTab::Code | WindowTab::Overview => None,
        }
    }

    /// The number a side has in the switch: none for an empty one, and a short one for thousands.
    fn side_number(&self, side: WindowTab) -> Option<String> {
        let count = self.side_count(side).filter(|count| *count > 0)?;
        Some(match count {
            1000.. => "999+".to_string(),
            _ => count.to_string(),
        })
    }

    /// Whether the switch fits in one line beside the buttons at the head of the list: with its
    /// counts, and with the names alone.
    fn switch_fits(&self, theme: &GuiTheme) -> (bool, bool) {
        let room = self.list_width() - 16.0 - HEAD_BUTTONS * HEAD_BUTTON;
        let scale = theme.fonts.interface_scale;
        let counts: f32 = (CODE_SIDES.iter())
            .filter_map(|side| self.side_number(*side))
            .map(|number| COUNT + DIGIT * number.len() as f32)
            .sum();
        ((NAMES + counts) * scale <= room, NAMES * scale <= room)
    }
}

/// The switch, as wide as what it is in.
pub(crate) fn switch(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let shown = s.code_side();
    // Below each other there is room for the counts again.
    let (all_fits, names_fit) = s.switch_fits(theme);
    let counts = all_fits || !names_fit;
    let mut switch = switch_frame(SIDE_SWITCH_KEY, "What the list shows", shown.key(), theme);
    for side in CODE_SIDES {
        if side.is_of_review() && s.is_read_only_browse() {
            continue;
        }
        let active = side == shown;
        let mut label = row().gap(COUNT).center().child(
            // One weight for all of them: a bolder label would be wider and move the others.
            text(side.label()).font(theme.ui(kit)).color(if active {
                theme.ink
            } else {
                theme.ink_secondary
            }),
        );
        let mut spoken = side.label().to_string();
        if let Some(count) = s.side_count(side).filter(|count| *count > 0) {
            spoken = format!("{spoken}, {count}");
        }
        if counts && let Some(number) = s.side_number(side) {
            label = label.child(text(number).font(theme.small(kit)).color(theme.muted));
        }
        let part = switch_part(side.key(), spoken, active, theme)
            .help(format!("{} ({})", side.help(), side.digit()))
            .grow(1.0)
            // In the page's bar it is as wide as it needs to be.
            .px(if s.list_shown() { 2.0 } else { 4.0 })
            .py(4.0)
            .on_press(move |st: &mut AppState, tx: &mut Tx| st.show_tab(side, Some(tx)))
            .child(label);
        switch = switch.child(part);
    }
    switch
}

/// What the parts of a switch are in: this one, and the one between the layouts of a diff.
/// `shown` is the part that is marked.
pub(crate) fn switch_frame(
    key: &'static str,
    label: &'static str,
    shown: &'static str,
    theme: &GuiTheme,
) -> El {
    row()
        .key(key)
        .role("tablist")
        .label(label)
        .focus_group()
        .focus_group_active(shown)
        .gap(2.0)
        .padding(2.0)
        .radius(7.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
}

/// One part of a switch, marked while it is the `active` one.
pub(crate) fn switch_part(
    key: &'static str,
    spoken: impl Into<String>,
    active: bool,
    theme: &GuiTheme,
) -> El {
    let part = row()
        .key(key)
        .role("tab")
        .label(spoken)
        .a11y_selected(active)
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .center()
        .radius(5.0)
        .cursor(Cursor::Pointer);
    if active {
        part.fill(theme.selected_bg)
    } else {
        part.hover(theme.hover)
    }
}

/// The column on the left: the buttons and the switch, and `list` below them. They are beside the pane of the list and not in it, so `Enter` and the arrows on a
/// side of the switch are the switch's and not a step in the list.
pub(crate) fn list_column(s: &AppState, list: El, theme: &GuiTheme, kit: &Kit) -> El {
    let mut switch = switch(s, theme, kit).grow(1.0).min_w(0.0);
    if !s.switch_fits(theme).1 {
        // Its parts go below each other instead of being cut.
        switch = switch.flex_wrap();
    }
    let top = top(s, theme).w_full().child(switch);
    col()
        .w(s.list_width())
        .h_full()
        .fill(theme.panel)
        .child(row().w_full().px(8.0).pt(SWITCH_TOP).pb(6.0).child(top))
        .child(list)
}

/// The start of the page's bar while no list is there to hold the switch.
pub(crate) fn top_in_bar(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    (s.tab() != WindowTab::Overview && !s.list_shown())
        .then(|| top(s, theme).child(switch(s, theme, kit)))
}

fn top(s: &AppState, theme: &GuiTheme) -> El {
    row()
        .gap(6.0)
        .center_y()
        .child(toggle_button(SidePanel::Navigator, s, theme))
        .child(toggle_button(SidePanel::Outline, s, theme))
}
