//! The strip on the left edge of the window: Home, the work that is open, **+**, Settings and the
//! switch between its two widths.
//!
//! **Collapsed** it shows icons, **expanded** the names beside them. It is expanded until the reader
//! chooses otherwise, and what they choose ([`StripUi`]) is kept for the next start. A window that
//! has no room for the names beside the panes shows the icons all the same. There the switch
//! brings the names out and puts them away again, which is no choice and holds until there is
//! room. The icons and the switch are at the same place in both.

use std::cell::Cell;
use std::ffi::OsStr;
use std::path::Component;

use glintdiff_core::font_settings::ResolvedFonts;
use glintdiff_core::git::{DiffTarget, RepoContext};
use glintdiff_core::overview::host_line;
use glintdiff_core::pull_request::{PullRequestKey, review_title};
use glintdiff_core::refs::BrowseRef;
use rune::{
    Cursor, El, Icon, PointerPress, PopupItem, PopupMenu, ScrollSpec, Tx, col, el, icon, row, text,
};
use rune_kit::Kit;

use crate::changes_ui::split_width;
use crate::frame_ui::{
    BRANCH_ICON, COMPARE_ICON, FILES_ICON, MIN_MAIN_WIDTH, PULL_REQUEST_ICON, SPLITTER_WIDTH,
    shortcut,
};
use crate::open_items::{ItemStatus, OpenItem};
use crate::split_room::PutAway;
use crate::switcher_folders::SwitcherFrom;
use crate::theme::GuiTheme;
use crate::{AppState, DEFAULT_INSPECTOR_WIDTH, DEFAULT_NAV_WIDTH, FocusPane};

/// How wide the strip is while it shows icons.
pub const STRIP_WIDTH: f32 = 56.0;
/// How wide it is with the names, at the usual size of the interface font.
const EXPANDED_WIDTH: f32 = 224.0;
/// The most of a window the names take, for a large interface font in a narrow one.
const MOST_OF_WINDOW: f32 = 0.3;
/// The strip.
pub const STRIP_KEY: &str = "work-strip";
/// The switch between its two widths.
pub const STRIP_SWITCH_KEY: &str = "btn-strip";
/// The key that does the same, as a tooltip and the command palette say it.
pub const STRIP_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⇧⌘B"
} else {
    "Ctrl+Shift+B"
};
/// The side of a button of the strip, and the room every icon is in the middle of.
const TILE: f32 = 40.0;
/// The room at both sides of a button that shows its name.
const INSET: f32 = 8.0;

/// How the strip is, beyond what it lists. It belongs to the window.
#[derive(Debug, Default)]
pub struct StripUi {
    /// Whether the reader wants the names, once they have chosen in a window with room for them.
    pub(crate) chosen: Option<bool>,
    /// The names were asked for in a window that has no room for them, which holds until it has.
    brought_out: Cell<bool>,
    /// The scale of the interface font the last view was built with, and how wide the main pane
    /// has to be for the Split layout; `0.0` before the first.
    scale: Cell<f32>,
    split: Cell<f32>,
}

impl AppState {
    /// Whether the strip shows names.
    pub fn strip_expanded(&self) -> bool {
        if self.has_room_for_names() {
            self.strip.chosen.unwrap_or(true)
        } else {
            self.strip.brought_out.get()
        }
    }

    /// How wide the strip is.
    pub fn strip_width(&self) -> f32 {
        self.strip_width_without(PutAway::default())
    }

    /// [`Self::strip_width`] as it would be with `away` put away.
    pub(crate) fn strip_width_without(&self, away: PutAway) -> f32 {
        if self.strip_expanded() && !away.names {
            self.expanded_width()
        } else {
            STRIP_WIDTH
        }
    }

    fn expanded_width(&self) -> f32 {
        let scale = match self.strip.scale.get() {
            0.0 => 1.0,
            scale => scale.max(1.0),
        };
        let width = EXPANDED_WIDTH * scale;
        match self.frame.window_width.get() {
            0.0 => width,
            window => width.min((window * MOST_OF_WINDOW).max(EXPANDED_WIDTH)),
        }
        .round()
    }

    /// Whether the window has room for the names beside the panes: beside the list, the main pane
    /// and the panel on the right, and beside the list and a diff in the Split layout, so that
    /// the names never cost a reader that layout. They can cost a column of the Overview, and
    /// that is meant: at 1320 points the page has two beside the names, where it has three
    /// beside the icons, and it reads as well in two. The panes count as wide as they start out,
    /// and also while they are hidden: the strip changes with the window and the size of the
    /// fonts, and never because a pane opened or its line was dragged.
    fn has_room_for_names(&self) -> bool {
        let window = self.frame.window_width.get();
        let panel = DEFAULT_INSPECTOR_WIDTH + SPLITTER_WIDTH;
        let main = (MIN_MAIN_WIDTH + panel).max(self.strip.split.get());
        let list = DEFAULT_NAV_WIDTH + SPLITTER_WIDTH;
        window <= 0.0 || window >= self.expanded_width() + list + main
    }

    /// Called by every view, before anything asks how wide the strip is.
    pub(crate) fn fit_strip(&self, fonts: &ResolvedFonts) {
        self.strip.scale.set(fonts.interface_scale);
        self.strip.split.set(split_width(fonts));
        if self.has_room_for_names() {
            self.strip.brought_out.set(false);
        }
    }

    /// `⇧⌘B`: shows the names in the strip, or its icons alone. That is a choice where there is
    /// room for the names, and else only about this window as it is now.
    pub fn toggle_strip(&mut self) {
        let had = self.focused_pane();
        self.show_names(!self.strip_expanded());
        self.keep_keyboard_beside_strip(had);
    }

    pub(crate) fn show_names(&mut self, expand: bool) {
        if self.has_room_for_names() {
            self.strip.chosen = Some(expand);
        } else {
            self.strip.brought_out.set(expand);
        }
    }

    /// In a narrow window the list can fold away for the names: whatever had the keyboard there
    /// gives it to the main pane, as when the list is hidden.
    fn keep_keyboard_beside_strip(&mut self, had: FocusPane) {
        self.settle_focus();
        if self.focus != had {
            self.keyboard_to(self.focus);
        }
    }

    /// The names show, or do not, whatever the width of the window.
    pub(crate) fn set_strip_for_scene(&mut self, expanded: bool) {
        self.strip.chosen = Some(expanded);
        self.strip.brought_out.set(expanded);
    }
}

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
    /// The number of a pull request.
    pub fn number(&self) -> Option<u64> {
        match self.kind {
            OpenKind::PullRequest(number) => Some(number),
            OpenKind::Worktree | OpenKind::Comparison | OpenKind::Files => None,
        }
    }

    /// What is written of it below the repository, or beside it. The words say what the icon
    /// says of a comparison and of files that are only read.
    pub fn shown(&self) -> String {
        match self.kind {
            OpenKind::Comparison => format!("Compare {}", self.name),
            OpenKind::Files => format!("at {}", self.name),
            OpenKind::PullRequest(_) | OpenKind::Worktree => self.name.clone(),
        }
    }

    /// The whole of it in words, for a tooltip and assistive technology.
    pub fn spoken(&self) -> String {
        match self.kind {
            OpenKind::PullRequest(number) => {
                format!("{} #{number}, {}", self.repository, self.name)
            }
            OpenKind::Files => format!("{}, the files at {}", self.repository, self.name),
            OpenKind::Comparison => format!("{}, compare {}", self.repository, self.name),
            OpenKind::Worktree => format!("{}, {}", self.repository, self.name),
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

/// Two arrowheads that point to where the strip grows, and back. Not the drawing of a window with
/// a pane in it, which the switches of the panes beside it are.
macro_rules! switch_icon {
    ($name:literal, $body:literal) => {
        Icon {
            name: $name,
            view: 15.0,
            body: $body,
        }
    };
}

static EXPAND_ICON: Icon = switch_icon!(
    "glintdiff-strip-expand",
    r#"<path d="M3.5 4 7 7.5 3.5 11M8 4 11.5 7.5 8 11" stroke="currentColor" stroke-width="1.2" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#
);
static COLLAPSE_ICON: Icon = switch_icon!(
    "glintdiff-strip-collapse",
    r#"<path d="M7 4 3.5 7.5 7 11M11.5 4 8 7.5 11.5 11" stroke="currentColor" stroke-width="1.2" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#
);

// ----- The strip --------------------------------------------------------------------------

/// The frame of every button of the strip: a tile, or as wide as the strip where names show.
fn strip_button(expanded: bool) -> El {
    let button = if expanded {
        row().w_full().center_y().pr(INSET)
    } else {
        col().items_center()
    };
    button
        .role("button")
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .radius(8.0)
        .cursor(Cursor::Pointer)
}

/// The icon at the start of a button, at the same place in both widths.
fn slot(glyph: &'static Icon, size: f32, color: rune::Color) -> El {
    row()
        .w(TILE)
        .center()
        .child(icon(glyph, size).color(color).a11y_hidden())
}

/// A button that leads to a page, or does something to the strip.
struct Tile {
    key: &'static str,
    /// What it is called by assistive technology.
    label: String,
    help: String,
    glyph: &'static Icon,
    /// The name beside the icon.
    name: &'static str,
    /// What it leads to is on screen.
    active: bool,
    /// It leads to a page, and says whether that is on screen. **+** and the switch of the width
    /// do not: their names are what a press does.
    leads: bool,
}

fn tile(tile: Tile, s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let expanded = s.strip_expanded();
    let ink = if tile.active {
        theme.accent
    } else {
        theme.ink_secondary
    };
    let button = strip_button(expanded).key(tile.key).label(tile.label);
    let button = match tile.leads {
        true => button.checked(tile.active),
        false => button,
    };
    let button = button
        .help(crate::tooltips::wrappable(&tile.help))
        .h(TILE)
        .fill(if tile.active {
            theme.selected_bg
        } else {
            theme.bar
        })
        .hover(theme.hover)
        .child(slot(tile.glyph, 20.0, ink).h(TILE));
    if !expanded {
        return button.w(TILE);
    }
    button.child(
        text(tile.name)
            .grow(1.0)
            .min_w(0.0)
            .truncate()
            .font(theme.ui(kit))
            .color(if tile.active { theme.ink } else { ink })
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
    let home = Tile {
        key: "btn-home",
        label,
        help: help.to_string(),
        glyph: &HOME_ICON,
        name: "Home",
        active: on_home,
        leads: true,
    };
    let tile = tile(home, s, theme, kit).on_press(|st: &mut AppState| st.toggle_home());
    if count == 0 {
        return tile;
    }
    let shown = if count > 99 {
        "99+".to_string()
    } else {
        count.to_string()
    };
    let badge = row()
        .px(4.0)
        .radius(7.0)
        .fill(theme.accent)
        .a11y_hidden()
        .child(text(shown).font(theme.small(kit)).color(theme.on_accent));
    tile.child(if s.strip_expanded() {
        badge
    } else {
        badge.pin(None, Some(0.0), Some(0.0), None)
    })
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
fn progress_bar(status: ItemStatus, width: f32, theme: &GuiTheme) -> El {
    row()
        .w(width)
        .h(3.0)
        .radius(1.5)
        .fill(theme.border)
        .a11y_hidden()
        .child(
            el().w((width * status.progress()).round())
                .h(3.0)
                .radius(1.5)
                .fill(theme.good),
        )
}

/// What an item shows below its icon: a pull request's number, and how far the review has come.
/// There is no room for the name of a branch: the tooltip has it, and the title bar while it
/// shows.
fn small_item(
    tile: El,
    item: &OpenItem,
    status: ItemStatus,
    colors: [rune::Color; 2],
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let [accent, ink] = colors;
    let number = item.title.number().map(|number| {
        text(number.to_string())
            .font(theme.small(kit))
            .color(ink)
            .max_w(STRIP_WIDTH - 16.0)
            .truncate()
            .a11y_hidden()
    });
    let (glyph, padding, gap) = match number {
        Some(_) => (16.0, 6.0, 3.0),
        None => (20.0, 9.0, 6.0),
    };
    tile.w(STRIP_WIDTH - 6.0)
        .py(padding)
        .gap(gap)
        .child(slot(item.title.kind.icon(), glyph, accent))
        .children(number)
        // There is no review of files that are only read, so nothing to be far with.
        .child(match item.title.kind {
            OpenKind::Files => el().h(3.0),
            _ => progress_bar(status, 28.0, theme),
        })
}

/// What an item shows beside its icon: the repository, what of it is open, and what tells it from
/// another item that says the same. `width` is how wide the strip is.
fn named_item(
    tile: El,
    item: &OpenItem,
    status: ItemStatus,
    active: bool,
    colors: [rune::Color; 2],
    width: f32,
    (theme, kit): (&GuiTheme, &Kit),
) -> El {
    const WAITS: f32 = 9.0;
    let [accent, ink] = colors;
    let line = |words: String| text(words).truncate().min_w(0.0).a11y_hidden();
    let quiet = |words: String| line(words).font(theme.small(kit)).color(theme.muted);
    let number = item.title.number().map(|number| {
        // Never cut: half a number names nothing.
        text(format!("#{number}"))
            .font(theme.ui(kit))
            .color(theme.ink_secondary)
            .a11y_hidden()
    });
    let name = line(item.title.shown())
        .shrink()
        .font(if active {
            theme.ui_semibold(kit)
        } else {
            theme.ui(kit)
        })
        .color(ink);
    // Both insets of the strip, the icon, the room at the end and the line around the strip.
    let bar = width - 2.0 * INSET - TILE - INSET - 1.0;
    // Beside the repository, whose name is the short one, so what is open keeps its room.
    let waits = status.waiting.then(|| {
        el().w(WAITS)
            .h(WAITS)
            .radius(WAITS / 2.0)
            .fill(theme.warn)
            .a11y_hidden()
    });
    let repository = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(quiet(item.title.repository.clone()).grow(1.0))
        .children(waits);
    let words = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(1.0)
        .child(repository)
        .child(row().w_full().gap(5.0).children(number).child(name))
        .children(item.apart.clone().map(quiet))
        .children((item.title.kind != OpenKind::Files).then(|| {
            row()
                .pt(3.0)
                .a11y_hidden()
                .child(progress_bar(status, bar, theme))
        }));
    tile.py(6.0)
        .gap(0.0)
        .child(slot(item.title.kind.icon(), 20.0, accent))
        .child(words)
}

/// An open item. `place` is its position from one, for the key that shows it.
fn item_tile(
    s: &AppState,
    item: &OpenItem,
    place: usize,
    active: bool,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let id = item.id;
    let status = s.item_status(item);
    let expanded = s.strip_expanded();
    let spoken = format!("{}{}", item.spoken(), status.spoken());
    let ink = if active {
        theme.ink
    } else {
        theme.ink_secondary
    };
    let accent = if active { theme.accent } else { ink };
    let mut help = spoken.clone();
    if place <= 9 {
        help.push_str(&format!(" ({})", shortcut(&place.to_string())));
    }
    let tile = strip_button(expanded)
        .key(open_item_key(id))
        .label(spoken)
        .help(help)
        .checked(active)
        .fill(if active { theme.selected_bg } else { theme.bar })
        .hover(theme.hover)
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
    let mut tile = if expanded {
        let width = s.strip_width();
        named_item(
            tile,
            item,
            status,
            active,
            [accent, ink],
            width,
            (theme, kit),
        )
    } else {
        small_item(tile, item, status, [accent, ink], theme, kit)
    };
    if active {
        tile = tile.child(
            el().pin(Some(0.0), Some(8.0), None, Some(8.0))
                .w(3.0)
                .radius(1.5)
                .fill(theme.accent)
                .a11y_hidden(),
        );
    }
    if status.waiting && !expanded {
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
    if s.strip_expanded() {
        tiles = tiles.px(INSET);
    }
    for (at, item) in s.open_items.items().iter().enumerate() {
        let shown = active == Some(item.id);
        tiles = tiles.child(item_tile(s, item, at + 1, shown, theme, kit));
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

/// The strip: Home, what is open, **+** and, at the bottom, Settings and the switch of its width.
pub(crate) fn render_strip(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let expanded = s.strip_expanded();
    // The items scroll, and their bar is at the edge of the strip: everything else is inset.
    let inset = |child: El| {
        let line = row().w_full().justify_center();
        if expanded { line.px(INSET) } else { line }.child(child)
    };
    let more = Tile {
        key: "btn-open-more",
        label: "Open something else".to_string(),
        help: format!(
            "Open a pull request, worktree or branch ({})",
            shortcut("L")
        ),
        glyph: &PLUS_ICON,
        name: "Open something else",
        active: false,
        leads: false,
    };
    let settings = Tile {
        key: "btn-settings",
        label: "Settings".to_string(),
        help: format!("Settings ({})", shortcut(",")),
        glyph: &SETTINGS_ICON,
        name: "Settings",
        active: s.settings.open,
        leads: true,
    };
    let (verb, glyph) = match expanded {
        true => ("Collapse", &COLLAPSE_ICON),
        false => ("Expand", &EXPAND_ICON),
    };
    let switch = Tile {
        key: STRIP_SWITCH_KEY,
        label: format!("{verb} the strip"),
        help: format!("{verb} the strip ({STRIP_SHORTCUT})"),
        glyph,
        name: verb,
        active: false,
        leads: false,
    };
    let strip = col()
        .key(STRIP_KEY)
        .role("navigation")
        .label("Open work")
        .w(s.strip_width())
        .h_full()
        .py(8.0)
        .gap(6.0)
        .items_center()
        .fill(theme.bar)
        .border_sides([0.0, 1.0, 0.0, 0.0], theme.border)
        .child(inset(home_tile(s, theme, kit)))
        .child(inset(
            el().w(if expanded {
                s.strip_width() - 2.0 * INSET - 1.0
            } else {
                24.0
            })
            .h(1.0)
            .fill(theme.border),
        ));
    let strip = if s.open_items.items().is_empty() {
        strip
    } else {
        strip.child(item_tiles(s, theme, kit))
    };
    strip
        .child(inset(tile(more, s, theme, kit).on_press(
            |st: &mut AppState| {
                st.toggle_switcher(SwitcherFrom::Strip);
            },
        )))
        .child(el().grow(1.0).min_h(0.0))
        .child(inset(
            tile(settings, s, theme, kit).on_press(|st: &mut AppState| st.toggle_settings()),
        ))
        .child(inset(
            tile(switch, s, theme, kit).on_press(|st: &mut AppState| st.toggle_strip()),
        ))
}
