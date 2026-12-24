//! The header of the lists of files, the changed ones and all of the repository: the field that
//! filters them by name, what of them is shown, and the order the changed ones are in. Every
//! function takes which list is shown, so whatever chooses between the lists goes above it. The
//! commits have a header of their own (`commits_ui.rs`).

use std::collections::HashSet;

use glintdiff_core::classify::TriageBucket;
use glintdiff_core::workspace_view::TreeFilters;
use rune::{
    Align, Cursor, El, Icon, Key, KeyEvent, LiveRegion, Side, TextEdit, Tx, col, el, icon, row,
    text,
};
use rune_kit::{Kit, TextInput};

use crate::frame_ui::WindowTab;
use crate::theme::GuiTheme;
use crate::views::wrap_when_enlarged;
use crate::{
    AppState, FocusPane, ListKey, NavFilter, NavScope, NavViewMode, TREE_FILTER_INPUT_KEY,
    WorkspaceView,
};

pub const ORDER_BUTTON_KEY: &str = "list-order";
pub const ORDER_MENU_KEY: &str = "list-order-menu";
const ORDER_ROWS_KEY: &str = "list-order-rows";
pub const CLEAR_FILTER_KEY: &str = "list-clear-filter";
/// The space at the sides of the header.
const INSET: f32 = 8.0;
const CHIP_INSET: f32 = 4.0;
const CHIP_GAP: f32 = 2.0;
const ORDER_INSET: f32 = 5.0;
const ORDER_GAP: f32 = 4.0;
const MENU_WIDTH: f32 = 210.0;

static ORDER_ICON: Icon = Icon {
    name: "glintdiff-list-order",
    view: 15.0,
    body: r#"<path d="M4.5 3V12M4.5 12L2.5 10M4.5 12L6.5 10M8.5 4H13M8.5 7.5H12M8.5 11H11" stroke="currentColor" stroke-width="1.2" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

static MENU_ARROW: Icon = Icon {
    name: "glintdiff-menu-arrow",
    view: 10.0,
    body: r#"<path d="M2 2.7H8L5 9Z" fill="currentColor"/>"#,
};

/// The arrow of a button that opens a menu. It is drawn and not written: the fonts of some
/// systems have a much wider one, which takes the room of the words beside it.
pub(crate) fn menu_arrow(theme: &GuiTheme) -> El {
    icon(&MENU_ARROW, menu_arrow_side(theme))
        .color(theme.muted)
        .a11y_hidden()
}

/// How wide [`menu_arrow`] is.
pub(crate) fn menu_arrow_side(theme: &GuiTheme) -> f32 {
    theme.fonts.small.size / 2.0
}

/// What the lists of files hold beyond their rows.
#[derive(Default)]
pub struct ListUi {
    /// The groups and folders that were closed while something is typed into the filter. The
    /// folds of the list itself wait for the field to be empty again.
    closed_while_typed: (HashSet<TriageBucket>, HashSet<String>),
    /// The open list of orders: the row its cursor is on.
    pub(crate) order_menu: Option<usize>,
}

impl AppState {
    // ----- What is typed ------------------------------------------------------------------

    /// Something is typed into the filter of the lists.
    pub fn list_is_searched(&self) -> bool {
        !self.tree_filters.path.is_empty()
    }

    pub(crate) fn closed_buckets(&self) -> &HashSet<TriageBucket> {
        match self.list_is_searched() {
            true => &self.list_ui.closed_while_typed.0,
            false => &self.collapsed_buckets,
        }
    }

    pub(crate) fn closed_dirs(&self) -> &HashSet<String> {
        match self.list_is_searched() {
            true => &self.list_ui.closed_while_typed.1,
            false => &self.collapsed_dirs,
        }
    }

    /// Opens or closes a group of the changed files.
    pub(crate) fn toggle_bucket(&mut self, bucket: TriageBucket) {
        let closed = match self.list_is_searched() {
            true => &mut self.list_ui.closed_while_typed.0,
            false => &mut self.collapsed_buckets,
        };
        if !closed.remove(&bucket) {
            closed.insert(bucket);
        }
    }

    /// Toggles collapsed state of a directory in the file tree (preserved across reloads).
    pub fn toggle_dir_collapsed(&mut self, dir_path: &str) {
        let closed = match self.list_is_searched() {
            true => &mut self.list_ui.closed_while_typed.1,
            false => &mut self.collapsed_dirs,
        };
        if !closed.remove(dir_path) {
            closed.insert(dir_path.to_string());
        }
        self.nav_rows_changed();
    }

    /// Opens every folder above `path` in the navigator's tree.
    pub(crate) fn expand_parents_of(&mut self, path: &str) {
        let mut rest = path;
        while let Some((dir, _)) = rest.rsplit_once('/') {
            self.collapsed_dirs.remove(dir);
            self.list_ui.closed_while_typed.1.remove(dir);
            rest = dir;
        }
    }

    /// Applies what is typed into the filter field. What was closed for the text before opens
    /// again: a new match can be in it.
    pub fn sync_tree_filter_path(&mut self) {
        let typed = self.tree_filter_path.text.clone();
        if self.tree_filters.path == typed {
            return;
        }
        self.tree_filters.path = typed;
        self.list_ui.closed_while_typed = Default::default();
        self.nav_rows_changed();
    }

    /// Takes away what is typed; the other filters stay.
    pub(crate) fn clear_list_search(&mut self) {
        // Not another `TextEdit`: this one knows that it has the keyboard.
        self.tree_filter_path.clear();
        self.sync_tree_filter_path();
    }

    /// The filters a review was left with, or none for one that is new here.
    pub(crate) fn restore_list_filters(&mut self, filters: TreeFilters) {
        self.tree_filter_path = TextEdit::new(&filters.path);
        self.tree_filters = filters;
        self.list_ui.closed_while_typed = Default::default();
        self.nav_rows_changed();
    }

    /// How many files the list `shown` has under its filters, and how many without them.
    pub fn list_count(&self, shown: NavScope) -> (usize, usize) {
        match shown {
            NavScope::Changed => (self.nav_rows().files(), self.entries.len()),
            NavScope::AllFiles => (self.repo_files_shown.len(), self.repo_files.len()),
        }
    }

    /// The keyboard goes to the filter of the list on screen (`gF`), and from the Overview to
    /// that of all files.
    pub fn focus_tree_filter(&mut self) {
        if !self.tab_shows_file() {
            self.switch_workspace_view(WorkspaceView::Repo, None);
        }
        if !self.list_shown() {
            self.toggle_file_list();
        }
        if self.tab() == WindowTab::Code {
            self.show_code_list(crate::search_ui::CodeList::Files);
        }
        self.focus = FocusPane::Files;
        self.pending_focus = Some(match self.reads_commit() {
            true => crate::history_ui::COMMIT_FILTER_KEY,
            false => TREE_FILTER_INPUT_KEY,
        });
    }

    // ----- The order ----------------------------------------------------------------------

    /// The order of the files of the list on screen: the changed ones, or those of a commit.
    pub fn list_order(&self) -> NavViewMode {
        match self.reads_commit() {
            true => self.history.order,
            false => self.nav_mode,
        }
    }

    /// The orders the list on screen can be in.
    pub fn list_orders(&self) -> &'static [NavViewMode] {
        match self.reads_commit() {
            true => &NavViewMode::OF_COMMIT,
            false => &NavViewMode::ALL,
        }
    }

    /// `t`: the order after the one in use.
    pub fn next_list_order(&mut self) {
        let orders = self.list_orders();
        let at = orders.iter().position(|&order| order == self.list_order());
        self.set_list_order(orders[at.map_or(0, |at| (at + 1) % orders.len())]);
    }

    /// Puts the changed files, or those of a commit, in the order `order`, and says so.
    pub fn set_list_order(&mut self, order: NavViewMode) {
        self.list_ui.order_menu = None;
        if self.reads_commit() {
            if self.list_orders().contains(&order) {
                self.set_commit_order(order);
                self.status_message = Some(format!("Order: {}", order.label()));
            }
            return;
        }
        if self.view() != WorkspaceView::Review || self.nav_scope != NavScope::Changed {
            self.status_message =
                Some("All files are shown by folder. The changed files have an order.".into());
            return;
        }
        self.nav_mode = order;
        self.status_message = Some(format!("Order: {}", order.label()));
    }

    pub fn toggle_order_menu(&mut self) {
        if self.list_ui.order_menu.take().is_none() {
            let mut orders = self.list_orders().iter();
            let at = orders.position(|&order| order == self.list_order());
            self.list_ui.order_menu = Some(at.unwrap_or(0));
            self.pending_focus = Some(ORDER_ROWS_KEY);
        }
    }
}

/// The keys of the filter field that are not typed: `↓` goes into the list, `Enter` opens the
/// first match, and `Esc` takes the text away and then gives the keyboard back to the list.
fn filter_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    if e.key == Key::Tab && e.mods.shift {
        s.cycle_focus(true, tx);
        return true;
    }
    let rows = s.nav_rows();
    match ListKey::from_event(e) {
        Some(ListKey::Dismiss) if s.list_is_searched() => {
            s.clear_list_search();
            tx.announce("Filter cleared", LiveRegion::Polite);
        }
        Some(ListKey::Dismiss) => s.focus_pane(FocusPane::Files, tx),
        Some(ListKey::Next) => {
            s.focus_pane(FocusPane::Files, tx);
            if s.nav_cursor_row(&rows).is_none() {
                s.set_nav_cursor(0, &rows, tx);
            }
        }
        Some(ListKey::Accept) => {
            if let Some(first) = rows.first_file(&s.entries) {
                s.focus_pane(FocusPane::Files, tx);
                s.set_nav_cursor(first, &rows, tx);
            }
        }
        Some(ListKey::Previous) | None => return false,
    }
    true
}

/// The keys of the open list of orders.
pub(crate) fn order_menu_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) {
    let Some(at) = s.list_ui.order_menu else {
        return;
    };
    let orders = s.list_orders();
    let last = orders.len() - 1;
    let to = match &e.key {
        Key::Escape => return s.list_ui.order_menu = None,
        Key::Enter => return s.set_list_order(orders[at]),
        Key::Text(t) if t == " " => return s.set_list_order(orders[at]),
        Key::Down => (at + 1).min(last),
        Key::Up => at.saturating_sub(1),
        Key::Text(t) if t == "j" => (at + 1).min(last),
        Key::Text(t) if t == "k" => at.saturating_sub(1),
        Key::Home => 0,
        Key::End => last,
        _ => return,
    };
    s.list_ui.order_menu = Some(to);
    tx.instant();
    tx.announce(orders[to].label(), LiveRegion::Polite);
}

/// The header of the list `shown`: the filter field, and under it what of the list is shown.
pub(crate) fn render(s: &AppState, shown: NavScope, theme: &GuiTheme, kit: &Kit) -> El {
    col()
        .w_full()
        .gap(6.0)
        .child(filter_field(s, shown, theme, kit))
        .child(match shown {
            NavScope::Changed => changed_line(s, theme, kit),
            NavScope::AllFiles => all_files_line(s, theme, kit),
        })
}

fn filter_field(s: &AppState, shown: NavScope, theme: &GuiTheme, kit: &Kit) -> El {
    let (matching, all) = s.list_count(shown);
    let count = match matching == all {
        true => all.to_string(),
        false => format!("{matching} of {all}"),
    };
    let spoken = format!("{count} files");
    let mut field = TextInput::new(&s.tree_filter_path)
        .label("Filter the files by name or folder")
        .description(spoken.clone())
        .placeholder("Filter files…")
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.tree_filter_path)
        .on_change(|st: &mut AppState, tx: &mut Tx| {
            st.sync_tree_filter_path();
            let (matching, all) = st.list_count(st.nav_scope);
            tx.announce(format!("{matching} of {all} files"), LiveRegion::Polite);
        });
    if all > 0 {
        field = field.trailing(
            text(count)
                .key("list-count")
                .label(spoken)
                .font(theme.mono_small(kit))
                .color(theme.muted),
        );
    }
    if s.list_is_searched() {
        field = field
            .clear_button()
            .clear_button_label("Clear the filter (Esc)")
            .on_action(|st: &mut AppState, tx: &mut Tx| {
                st.clear_list_search();
                tx.focus(TREE_FILTER_INPUT_KEY, false);
            });
    }
    col()
        .key(TREE_FILTER_INPUT_KEY)
        .w_full()
        .on_key_preview(filter_key)
        .child(field.build(kit))
}

/// A switch of what is shown.
fn chip(key: &'static str, label: String, on: bool, theme: &GuiTheme, kit: &Kit) -> El {
    row()
        .key(key)
        .role("button")
        .checked(on)
        .px(CHIP_INSET)
        .py(2.0)
        .radius(4.0)
        .cursor(Cursor::Pointer)
        .fill(if on { theme.selected_bg } else { theme.panel })
        .child(text(label).font(theme.small(kit)).color(if on {
            theme.accent
        } else {
            theme.muted
        }))
}

const CHIPS: [(&str, NavFilter); 3] = [
    ("flt-all", NavFilter::All),
    ("flt-unrev", NavFilter::UnreviewedOnly),
    ("flt-stale", NavFilter::FlaggedOrStaleOnly),
];

/// Which of the changed files are shown, and at the end of the line their order.
fn changed_line(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let chips = CHIPS.map(|(key, filter)| {
        chip(
            key,
            filter.label().to_string(),
            s.nav_filter == filter,
            theme,
            kit,
        )
        .on_press(move |st: &mut AppState| st.nav_filter = filter)
    });
    let width = |words: &str| rune::text::measure(words, &[], theme.small(kit), None).0;
    let beside = CHIPS
        .iter()
        .map(|(_, filter)| width(filter.label()) + 2.0 * CHIP_INSET + CHIP_GAP)
        .sum();
    row()
        .w_full()
        .gap(CHIP_GAP)
        .center_y()
        .flex_wrap()
        .children(chips)
        .child(el().grow(1.0))
        .child(order_button(s, beside, theme, kit))
}

/// The order with its name where the line has room for it, else as an icon. `beside` is the
/// width of what else is on its line, with the gaps.
pub(crate) fn order_button(s: &AppState, beside: f32, theme: &GuiTheme, kit: &Kit) -> El {
    let label = format!("Order: {}", s.list_order().label());
    let width = |words: &str| rune::text::measure(words, &[], theme.small(kit), None).0;
    let words = width(&label) + ORDER_GAP + menu_arrow_side(theme);
    // The border and the gap before the button too.
    let named = words + 2.0 * ORDER_INSET + 2.0 + CHIP_GAP;
    let room = s.list_width() - 2.0 * INSET - 2.0;
    let button = row()
        .key(ORDER_BUTTON_KEY)
        .role("button")
        .label(label.clone())
        .help(match s.reads_commit() {
            true => "Choose the order of the files of a commit (t goes through them)",
            false => "Choose the order of the files (t goes through them)",
        })
        .expanded(s.list_ui.order_menu.is_some())
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .px(ORDER_INSET)
        .py(1.0)
        .gap(ORDER_GAP)
        .center_y()
        .radius(4.0)
        .border(1.0, theme.border)
        .hover_border(theme.accent)
        .cursor(Cursor::Pointer)
        .on_press(|st: &mut AppState| st.toggle_order_menu());
    if beside + named > room {
        let side = theme.fonts.small.line_height;
        return button.child(icon(&ORDER_ICON, side).color(theme.ink_secondary));
    }
    button
        .child(
            text(label)
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        )
        .child(menu_arrow(theme))
}

/// Which files of the repository are shown.
fn all_files_line(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let filters = &s.tree_filters;
    let language = filters.language.as_deref().unwrap_or("All languages");
    wrap_when_enlarged(row().w_full().gap(4.0).center_y(), theme)
        .child(
            chip(
                "chip-language",
                language.to_string(),
                filters.language.is_some(),
                theme,
                kit,
            )
            .on_press(|st: &mut AppState| st.cycle_tree_language()),
        )
        .child(
            chip(
                "chip-generated",
                "Hide generated".to_string(),
                filters.hide_generated,
                theme,
                kit,
            )
            .on_press(|st: &mut AppState| st.toggle_hide_generated()),
        )
}

/// What a list without a row says while something is typed, and the way out of it.
pub(crate) fn no_match(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let filters = &s.tree_filters;
    let others = match s.nav_scope {
        NavScope::Changed if s.nav_filter != NavFilter::All => {
            format!(" among {}", s.nav_filter.label())
        }
        NavScope::AllFiles if filters.language.is_some() || filters.hide_generated => {
            " with the other filters".to_string()
        }
        _ => String::new(),
    };
    col()
        .w_full()
        .padding(8.0)
        .gap(8.0)
        .items_start()
        .child(
            text(format!("No file matches “{}”{others}.", filters.path))
                .wrap()
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        )
        .child(
            row()
                .key(CLEAR_FILTER_KEY)
                .role("button")
                .label("Clear the filter")
                .focusable(true)
                .keyboard_focus_only()
                .press_on_return()
                .px(8.0)
                .py(4.0)
                .radius(5.0)
                .fill(theme.bar)
                .border(1.0, theme.border)
                .cursor(Cursor::Pointer)
                .on_press(|st: &mut AppState, tx: &mut Tx| {
                    st.clear_list_search();
                    st.focus_pane(FocusPane::Files, tx);
                })
                .child(
                    text("Clear the filter")
                        .font(theme.small(kit))
                        .color(theme.ink),
                ),
        )
}

/// The open list of orders, under its button. It dims nothing.
pub(crate) fn mount_order_menu(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    let Some(at) = s.list_ui.order_menu else {
        return;
    };
    let rows = s.list_orders().iter().enumerate().map(|(index, &order)| {
        let in_use = order == s.list_order();
        row()
            .key(format!("list-order-{index}"))
            .role("option")
            .label(order.label())
            .a11y_selected(in_use)
            .w_full()
            .px(8.0)
            .py(5.0)
            .gap(8.0)
            .center_y()
            .radius(5.0)
            .fill(if index == at {
                theme.selected_bg
            } else {
                theme.bg
            })
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut AppState| st.set_list_order(order))
            .child(
                text(if in_use { "✓" } else { "" })
                    .w(theme.text_width(12.0))
                    .font(theme.small(kit))
                    .color(theme.accent)
                    .a11y_hidden(),
            )
            .child(text(order.label()).font(theme.small(kit)).color(theme.ink))
    });
    let card = col()
        .role("dialog")
        .label(match s.reads_commit() {
            true => "Order of the files of a commit",
            false => "Order of the changed files",
        })
        .w(MENU_WIDTH)
        .radius(8.0)
        .padding(6.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .shadow(4.0, 16.0, theme.scrim)
        .child(
            col()
                .key(ORDER_ROWS_KEY)
                .role("listbox")
                .label("Orders")
                .focusable(true)
                .keyboard_focus_only()
                .w_full()
                .children(rows),
        );
    overlays.push(
        crate::dialog_ui::modal(card, ORDER_MENU_KEY, |st: &mut AppState| {
            st.list_ui.order_menu = None
        })
        .anchored_fit(ORDER_BUTTON_KEY, Side::Bottom, Align::End, 4.0),
    );
}

/// A scene with `typed` in the filter of the list.
pub(crate) fn filter_scene(s: &mut AppState, typed: &str) {
    s.restore_list_filters(TreeFilters {
        path: typed.to_string(),
        ..TreeFilters::default()
    });
}
