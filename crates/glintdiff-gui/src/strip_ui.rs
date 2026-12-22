//! The strip on the left edge of the window: Home, the work that is open, **+** and Settings.

use std::ffi::OsStr;
use std::path::Component;

use glintdiff_core::git::{DiffTarget, RepoContext};
use glintdiff_core::pull_request::{PullRequestKey, review_title};
use rune::{Cursor, El, Icon, col, el, icon, row, text};
use rune_kit::Kit;

use crate::AppState;
use crate::frame_ui::{BRANCH_ICON, COMPARE_ICON, PULL_REQUEST_ICON, shortcut};
use crate::theme::GuiTheme;

/// How wide the strip is.
pub const STRIP_WIDTH: f32 = 56.0;
/// The strip.
pub const STRIP_KEY: &str = "work-strip";
/// The side of a button of the strip.
const TILE: f32 = 40.0;

/// What is open: the kinds of review the strip and the title bar tell apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpenKind {
    /// A fetched pull request, by its number.
    PullRequest(u64),
    /// The checked-out branch of a working tree, whichever part of its work is shown.
    Worktree,
    /// A branch, tag or commit compared with a base, without a checkout.
    Comparison,
}

impl OpenKind {
    pub(crate) fn of(target: &DiffTarget, context: &RepoContext) -> Self {
        match PullRequestKey::from_review_name(&context.branch_name) {
            Some(key) if !target.is_checked_out() => Self::PullRequest(key.number()),
            _ if target.is_checked_out() => Self::Worktree,
            _ => Self::Comparison,
        }
    }

    pub(crate) fn icon(self) -> &'static Icon {
        match self {
            Self::PullRequest(_) => &PULL_REQUEST_ICON,
            Self::Worktree => &BRANCH_ICON,
            Self::Comparison => &COMPARE_ICON,
        }
    }
}

/// What is open, as the title bar and the strip name it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenTitle {
    pub kind: OpenKind,
    /// The repository's folder.
    pub repository: String,
    /// The pull request's title, or the branch.
    pub name: String,
}

impl OpenTitle {
    /// The whole of it in words, for a tooltip and assistive technology.
    pub fn spoken(&self) -> String {
        match self.kind {
            OpenKind::PullRequest(number) => {
                format!("{} #{number}, {}", self.repository, self.name)
            }
            _ => format!("{}, {}", self.repository, self.name),
        }
    }
}

/// The name of a repository: the folder of its main working tree, which its linked worktrees
/// share. Worked out from the path as it is written: a frame asks for it.
pub(crate) fn repository_name(context: &RepoContext) -> String {
    let mut folders: Vec<&OsStr> = Vec::new();
    for part in context.git_common_dir.components() {
        match part {
            // A linked worktree names the shared directory from its own: `…/worktrees/x/../..`.
            Component::ParentDir => {
                folders.pop();
            }
            Component::Normal(name) => folders.push(name),
            _ => {}
        }
    }
    if folders.last().is_some_and(|name| *name == ".git") {
        folders.pop();
    }
    let name = folders.last().map_or(".".into(), |n| n.to_string_lossy());
    name.trim_end_matches(".git").to_string()
}

impl AppState {
    /// What the review on screen is called. `None` while nothing is open.
    pub fn open_title(&self) -> Option<OpenTitle> {
        let ws = self.workspace.as_ref()?;
        let kind = OpenKind::of(&self.config.target, &ws.context);
        let pr = self.external.pull_request.as_ref();
        let name = match (kind, pr) {
            (OpenKind::PullRequest(_), Some(pr)) if !pr.title.trim().is_empty() => pr.title.clone(),
            _ => review_title(&ws.context, pr).to_string(),
        };
        Some(OpenTitle {
            kind,
            repository: repository_name(&ws.context),
            name,
        })
    }
}

// ----- Icons ------------------------------------------------------------------------------

static HOME_ICON: Icon = Icon {
    name: "glintdiff-home",
    view: 15.0,
    body: concat!(
        r#"<path d="M1.5 7 7.5 2l6 5" stroke="currentColor" stroke-width="1" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#,
        r#"<path d="M3.5 6.5V12.5H11.5V6.5" stroke="currentColor" stroke-width="1" fill="none" stroke-linejoin="round"/>"#
    ),
};

static PLUS_ICON: Icon = Icon {
    name: "glintdiff-plus",
    view: 15.0,
    body: r#"<path d="M7.5 3V12M3 7.5H12" stroke="currentColor" stroke-width="1.2" fill="none" stroke-linecap="round"/>"#,
};

/// Two sliders: the settings.
static SETTINGS_ICON: Icon = Icon {
    name: "glintdiff-settings",
    view: 15.0,
    body: concat!(
        r#"<path d="M2 4.5H8M11.5 4.5H13M2 10.5H3.5M7 10.5H13" stroke="currentColor" stroke-width="1" fill="none" stroke-linecap="round"/>"#,
        r#"<circle cx="9.75" cy="4.5" r="1.75" stroke="currentColor" stroke-width="1" fill="none"/>"#,
        r#"<circle cx="5.25" cy="10.5" r="1.75" stroke="currentColor" stroke-width="1" fill="none"/>"#
    ),
};

// ----- The strip --------------------------------------------------------------------------

/// A button of the strip with an icon. `active`: what it leads to is on screen.
fn icon_tile(
    key: &'static str,
    label: String,
    help: String,
    glyph: &'static Icon,
    active: bool,
    theme: &GuiTheme,
) -> El {
    col()
        .key(key)
        .role("button")
        .label(label)
        .help(help)
        .checked(active)
        .w(TILE)
        .h(TILE)
        .center()
        .radius(8.0)
        .fill(if active { theme.selected_bg } else { theme.bar })
        .hover(theme.hover)
        .cursor(Cursor::Pointer)
        .child(
            icon(glyph, 20.0)
                .color(if active {
                    theme.accent
                } else {
                    theme.ink_secondary
                })
                .a11y_hidden(),
        )
}

/// The Home button, with how many pull requests wait in Home's view of the Review Queue.
fn home_tile(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let on_home = s.shows_start_page() && !s.queue.page.open;
    let count = if s.review_queue_enabled() {
        s.queue.home_count.unwrap_or(0)
    } else {
        0
    };
    let label = match count {
        0 => "Home".to_string(),
        1 => "Home, 1 pull request".to_string(),
        n => format!("Home, {n} pull requests"),
    };
    let help = if on_home && s.workspace.is_some() {
        "Back to the review (Q)"
    } else {
        "Home (Q)"
    };
    let tile = icon_tile(
        "btn-start-page",
        label,
        help.to_string(),
        &HOME_ICON,
        on_home,
        theme,
    )
    .on_press(|st: &mut AppState| {
        // Over the Review Queue page, Home is what shows next, not what is toggled.
        if st.queue.page.open {
            st.show_home_from_queue_page();
        } else {
            st.toggle_start_page();
        }
    });
    if count == 0 {
        return tile;
    }
    let shown = if count > 99 {
        "99+".to_string()
    } else {
        count.to_string()
    };
    tile.child(
        row()
            .pin(None, Some(0.0), Some(0.0), None)
            .px(4.0)
            .radius(7.0)
            .fill(theme.accent)
            .a11y_hidden()
            .child(text(shown).font(theme.small(kit)).color(theme.on_accent)),
    )
}

/// The strip: Home, what is open, **+** and, at the bottom, Settings.
pub(crate) fn render_strip(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    col()
        .key(STRIP_KEY)
        .role("navigation")
        .label("Open work")
        .w(STRIP_WIDTH)
        .h_full()
        .py(8.0)
        .gap(6.0)
        .items_center()
        .fill(theme.bar)
        .border_sides([0.0, 1.0, 0.0, 0.0], theme.border)
        .child(home_tile(s, theme, kit))
        .child(el().w(24.0).h(1.0).fill(theme.border))
        .child(
            icon_tile(
                "btn-open-more",
                "Open something else".to_string(),
                format!(
                    "Open a pull request, worktree or branch ({})",
                    shortcut("L")
                ),
                &PLUS_ICON,
                false,
                theme,
            )
            .on_press(|st: &mut AppState| st.toggle_switcher()),
        )
        .child(el().grow(1.0).min_h(0.0))
        .child(
            icon_tile(
                "btn-settings",
                "Settings".to_string(),
                format!("Settings ({})", shortcut(",")),
                &SETTINGS_ICON,
                s.settings.open,
                theme,
            )
            .on_press(|st: &mut AppState| {
                if st.settings.open {
                    st.cancel_settings();
                } else {
                    st.open_settings();
                }
            }),
        )
}
