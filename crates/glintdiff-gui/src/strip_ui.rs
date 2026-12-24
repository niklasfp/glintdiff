//! The strip on the left edge of the window: Home, the work that is open, **+** and Settings.

use std::ffi::OsStr;
use std::path::Component;

use glintdiff_core::git::{DiffTarget, RepoContext};
use glintdiff_core::overview::host_line;
use glintdiff_core::pull_request::{PullRequestKey, review_title};
use glintdiff_core::refs::BrowseRef;
use rune::{
    Cursor, El, Icon, PointerPress, PopupItem, PopupMenu, ScrollSpec, Tx, col, el, icon, row, text,
};
use rune_kit::Kit;

use crate::AppState;
use crate::frame_ui::{BRANCH_ICON, COMPARE_ICON, FILES_ICON, PULL_REQUEST_ICON, shortcut};
use crate::open_items::{ItemStatus, OpenItem};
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
    /// The files at a commit, a branch or a tag, to read and with nothing to review.
    Files,
}

impl OpenKind {
    pub(crate) fn of(target: &DiffTarget, context: &RepoContext) -> Self {
        match PullRequestKey::from_review_name(&context.branch_name) {
            Some(key) if !target.is_checked_out() => Self::PullRequest(key.number()),
            _ if target.is_checked_out() => Self::Worktree,
            _ if BrowseRef::is_target(target) => Self::Files,
            _ => Self::Comparison,
        }
    }

    pub(crate) fn icon(self) -> &'static Icon {
        match self {
            Self::PullRequest(_) => &PULL_REQUEST_ICON,
            Self::Worktree => &BRANCH_ICON,
            Self::Comparison => &COMPARE_ICON,
            Self::Files => &FILES_ICON,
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
            OpenKind::Files => format!("{}, the files at {}", self.repository, self.name),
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
        let kind = OpenKind::of(&ws.target, &ws.context);
        let pr = self.external.pull_request.as_ref();
        let name = match (kind, pr) {
            (OpenKind::Files, _) => self.browse_ref()?.label,
            (OpenKind::PullRequest(_), Some(pr)) if !pr.title.trim().is_empty() => {
                host_line(&pr.title)
            }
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
pub(crate) static SETTINGS_ICON: Icon = Icon {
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
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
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

/// The Home button, with how many pull requests wait in the first view of the
/// Review Queue.
fn home_tile(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    // Settings can be over Home: its own tile is the one that is on then.
    let on_home = s.shows_home() && !s.settings.open;
    let count = if s.review_queue_enabled() {
        s.queue.counts.first().copied().flatten().unwrap_or(0)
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
        "btn-home",
        label,
        help.to_string(),
        &HOME_ICON,
        on_home,
        theme,
    )
    .on_press(|st: &mut AppState| st.toggle_home());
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

/// The element of an item's tile.
pub fn open_item_key(id: u64) -> String {
    format!("open-item-{id}")
}

/// The menu of an item: what a right click on its tile offers.
fn item_menu(item: &OpenItem) -> PopupMenu {
    let name = match item.title.kind {
        OpenKind::PullRequest(number) => format!("#{number}"),
        _ => item.title.name.clone(),
    };
    PopupMenu::new()
        .item(PopupItem::new(SHOW_ITEM, format!("Show {name}")))
        .separator()
        .item(PopupItem::new(CLOSE_ITEM, format!("Close {name}")))
}

/// The items of an item's menu.
pub const SHOW_ITEM: &str = "show-item";
pub const CLOSE_ITEM: &str = "close-item";

/// How far a review has come, as a thin bar.
fn progress_bar(status: ItemStatus, theme: &GuiTheme) -> El {
    const WIDTH: f32 = 28.0;
    row()
        .w(WIDTH)
        .h(3.0)
        .radius(1.5)
        .fill(theme.border)
        .a11y_hidden()
        .child(
            el().w((WIDTH * status.progress()).round())
                .h(3.0)
                .radius(1.5)
                .fill(theme.good),
        )
}

/// The tile of an open item: its icon, a pull request's number, and how far the review has come.
/// The strip has no room for the name of a branch: the tooltip has it, and the title bar while it
/// shows. `place` is its position from one, for the key that shows it.
fn item_tile(
    item: &OpenItem,
    status: ItemStatus,
    place: usize,
    active: bool,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let id = item.id;
    let spoken = format!("{}{}", item.title.spoken(), status.spoken());
    let ink = if active {
        theme.ink
    } else {
        theme.ink_secondary
    };
    let mut help = spoken.clone();
    if place <= 9 {
        help.push_str(&format!(" ({})", shortcut(&place.to_string())));
    }
    let number = match item.title.kind {
        OpenKind::PullRequest(number) => Some(
            text(number.to_string())
                .font(theme.small(kit))
                .color(ink)
                .max_w(STRIP_WIDTH - 16.0)
                .truncate()
                .a11y_hidden(),
        ),
        OpenKind::Worktree | OpenKind::Comparison | OpenKind::Files => None,
    };
    let (glyph, padding, gap) = match number {
        Some(_) => (16.0, 6.0, 3.0),
        None => (20.0, 9.0, 6.0),
    };
    let mut tile = col()
        .key(open_item_key(id))
        .role("button")
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .label(spoken)
        .help(help)
        .checked(active)
        .w(STRIP_WIDTH - 6.0)
        .py(padding)
        .gap(gap)
        .items_center()
        .radius(8.0)
        .fill(if active { theme.selected_bg } else { theme.bar })
        .hover(theme.hover)
        .cursor(Cursor::Pointer)
        .child(
            icon(item.title.kind.icon(), glyph)
                .color(if active { theme.accent } else { ink })
                .a11y_hidden(),
        )
        .children(number)
        // There is no review of files that are only read, so nothing to be far with.
        .child(match item.title.kind {
            OpenKind::Files => el().h(3.0),
            _ => progress_bar(status, theme),
        })
        .on_press(move |st: &mut AppState| st.switch_to_item(id))
        .on_middle_press(move |st: &mut AppState| st.close_item(id))
        .on_secondary_press(move |st: &mut AppState, at: PointerPress, tx: &mut Tx| {
            let Some(item) = st.open_items.get(id) else {
                return;
            };
            tx.popup_menu(
                item_menu(item),
                at,
                move |st: &mut AppState, picked, _| match picked {
                    Some(SHOW_ITEM) => st.switch_to_item(id),
                    Some(CLOSE_ITEM) => st.close_item(id),
                    _ => {}
                },
            );
        });
    if active {
        tile = tile.child(
            el().pin(Some(0.0), Some(8.0), None, Some(8.0))
                .w(3.0)
                .radius(1.5)
                .fill(theme.accent)
                .a11y_hidden(),
        );
    }
    if status.waiting {
        tile = tile.child(
            el().pin(None, Some(4.0), Some(4.0), None)
                .w(9.0)
                .h(9.0)
                .radius(4.5)
                .fill(theme.warn)
                .a11y_hidden(),
        );
    }
    tile
}

/// What is open, one tile each. A window that is too low for all of them scrolls them.
fn item_tiles(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    // Home covers the review: nothing of it is what shows.
    let active = s.open_items.active().filter(|_| !s.covers_review());
    let mut tiles = col().w_full().gap(4.0).items_center();
    for (at, item) in s.open_items.items().iter().enumerate() {
        let status = s.item_status(item);
        let shown = active == Some(item.id);
        tiles = tiles.child(item_tile(item, status, at + 1, shown, theme, kit));
    }
    kit.scroll_bar(
        col()
            .key("open-items")
            .role("group")
            .label("Open items")
            .w_full()
            .min_h(0.0)
            .shrink()
            .scroll(ScrollSpec::default())
            .child(tiles),
    )
}

/// The strip: Home, what is open, **+** and, at the bottom, Settings.
pub(crate) fn render_strip(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let strip = col()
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
        .child(el().w(24.0).h(1.0).fill(theme.border));
    let strip = if s.open_items.items().is_empty() {
        strip
    } else {
        strip.child(item_tiles(s, theme, kit))
    };
    strip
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
            .on_press(|st: &mut AppState| st.toggle_settings()),
        )
}
