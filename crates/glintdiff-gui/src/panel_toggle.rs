//! The toggles at the ends of a page's bar: the file list on the left (`b`), the Outline below
//! it, and the side panel with the comments, file info and assistant on the right (`i`).
//!
//! Each is an icon of a window with the pane it controls marked: a line where the pane begins
//! while the panel is hidden, the pane filled in while it is shown. The icons are vector
//! bodies, so they are tinted by the theme and sized by the interface font like the text
//! beside them.

use rune::{El, Icon, icon, row};

use crate::AppState;
use crate::theme::GuiTheme;

/// One of the panels beside the diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidePanel {
    /// The file navigator, on the left.
    Navigator,
    /// The symbols of the file, below the navigator.
    Outline,
    /// The side panel, on the right.
    Inspector,
}

/// A window frame with `$pane` drawn in. The drawing is 15 units square, the height of a line
/// of toolbar text at the default font size, with the frame and the pane's edge on half
/// units: at that size one unit is one point and the one-point strokes fill whole pixels. The
/// pane is a third of the window, as the panels are of the app's.
macro_rules! window_icon {
    ($name:literal, $pane:literal) => {
        Icon {
            name: $name,
            view: 15.0,
            body: concat!(
                r#"<rect x="1.5" y="2.5" width="12" height="10" rx="2.5" stroke="currentColor" stroke-width="1" fill="none"/>"#,
                $pane
            ),
        }
    };
}

static NAVIGATOR_HIDDEN: Icon = window_icon!(
    "glintdiff-navigator-hidden",
    r#"<path d="M5.5 2.5V12.5" stroke="currentColor" stroke-width="1"/>"#
);
static NAVIGATOR_SHOWN: Icon = window_icon!(
    "glintdiff-navigator-shown",
    r#"<path d="M4 2.5H5.5V12.5H4A2.5 2.5 0 0 1 1.5 10V5A2.5 2.5 0 0 1 4 2.5Z" fill="currentColor"/>"#
);
static OUTLINE_HIDDEN: Icon = window_icon!(
    "glintdiff-outline-hidden",
    r#"<path d="M5.5 2.5V12.5M1.5 7.5H5.5" stroke="currentColor" stroke-width="1" fill="none"/>"#
);
static OUTLINE_SHOWN: Icon = window_icon!(
    "glintdiff-outline-shown",
    r#"<path d="M5.5 2.5V12.5" stroke="currentColor" stroke-width="1"/><path d="M1.5 7H6V12.5H4A2.5 2.5 0 0 1 1.5 10Z" fill="currentColor"/>"#
);
static INSPECTOR_HIDDEN: Icon = window_icon!(
    "glintdiff-side-panel-hidden",
    r#"<path d="M9.5 2.5V12.5" stroke="currentColor" stroke-width="1"/>"#
);
static INSPECTOR_SHOWN: Icon = window_icon!(
    "glintdiff-side-panel-shown",
    r#"<path d="M9.5 2.5H11A2.5 2.5 0 0 1 13.5 5V10A2.5 2.5 0 0 1 11 12.5H9.5Z" fill="currentColor"/>"#
);

impl SidePanel {
    /// Element key of the panel's toggle in the page's bar.
    pub const fn toggle_key(self) -> &'static str {
        match self {
            Self::Navigator => "btn-nav-panel",
            Self::Outline => "btn-outline",
            Self::Inspector => "btn-side-panel",
        }
    }

    /// What the panel is called: the toggle's accessible name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Navigator => "File navigator",
            Self::Outline => "Outline",
            Self::Inspector => "Side panel",
        }
    }

    /// The key that toggles the panel, or goes to it.
    pub const fn shortcut(self) -> &'static str {
        match self {
            Self::Navigator => "b",
            Self::Outline => "gs",
            Self::Inspector => "i",
        }
    }

    /// The toggle's tooltip: what a press does to the panel, and the key that does the same.
    pub fn tooltip(self, open: bool) -> String {
        let verb = if open { "Hide" } else { "Show" };
        let name = self.name().to_lowercase();
        if self == Self::Outline && open {
            // Its key goes to it and does not put it away.
            return format!("{verb} {name}");
        }
        format!("{verb} {name} ({})", self.shortcut())
    }

    pub fn is_open(self, s: &AppState) -> bool {
        match self {
            Self::Navigator => s.list_shown(),
            Self::Outline => s.outline_is_on(),
            Self::Inspector => s.panel_shown(),
        }
    }

    pub fn toggle(self, s: &mut AppState) {
        match self {
            Self::Navigator => s.toggle_file_list(),
            Self::Outline => s.toggle_outline(),
            Self::Inspector => s.toggle_side_panel(),
        }
    }

    const fn icon(self, open: bool) -> &'static Icon {
        match (self, open) {
            (Self::Navigator, false) => &NAVIGATOR_HIDDEN,
            (Self::Navigator, true) => &NAVIGATOR_SHOWN,
            (Self::Outline, false) => &OUTLINE_HIDDEN,
            (Self::Outline, true) => &OUTLINE_SHOWN,
            (Self::Inspector, false) => &INSPECTOR_HIDDEN,
            (Self::Inspector, true) => &INSPECTOR_SHOWN,
        }
    }
}

/// The button that shows and hides `panel`. It is the same size whether the panel is
/// open or not, so it never moves under the pointer.
pub fn toggle_button(panel: SidePanel, s: &AppState, theme: &GuiTheme) -> El {
    let on_commits = s.tab() == crate::frame_ui::WindowTab::History;
    // On Home no panel is shown and there is nothing to hide or show, so the
    // toggle keeps its place but is drawn as the closed, unavailable control it is.
    let disabled = s.covers_review();
    let open = !disabled && panel.is_open(s);
    // As tall as a line of the toolbar's text, so the button matches the text buttons at
    // every interface font size.
    let side = theme.fonts.small.line_height;
    let button = row()
        .key(panel.toggle_key())
        .role("button")
        .label(match (panel, on_commits) {
            (SidePanel::Navigator, true) => "Commits",
            _ => panel.name(),
        })
        .checked(open)
        .px(6.0)
        .py(4.0)
        .radius(5.0)
        .center()
        .fill(if open { theme.selected_bg } else { theme.panel })
        .border(
            1.0,
            if open {
                theme.accent
            } else {
                theme.border_subtle
            },
        )
        .disabled(disabled)
        .child(
            icon(panel.icon(open), side)
                .color(if disabled {
                    theme.muted.alpha(0.45)
                } else if open {
                    theme.accent
                } else {
                    theme.ink_secondary
                })
                .a11y_hidden(),
        );
    if disabled {
        button
    } else {
        let verb = if open { "Hide" } else { "Show" };
        button
            .help(match (panel, on_commits) {
                (SidePanel::Navigator, true) => {
                    format!("{verb} commits ({})", crate::frame_ui::shortcut("B"))
                }
                _ => panel.tooltip(open),
            })
            .on_press(move |st: &mut AppState| panel.toggle(st))
    }
}
