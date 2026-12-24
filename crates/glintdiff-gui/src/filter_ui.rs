//! The help with a filter of the Review Queue: the menu that picks one in plain words, the chips
//! of what is set, what can be typed next, and what is wrong with what was.
//!
//! What there is to filter by, its words, the completions and the counts are
//! [`glintdiff_core::review_queue::filters`]'. The text of the field is the filter: the menu and
//! the chips write it and are read from it, and nothing is kept beside it. The list under the
//! field is the same for the filter line of Home and for the query of a view in Settings
//! ([`FilterField`]). No host is asked for any of it.

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use glintdiff_core::review_queue::filters::{
    Chip, Choice, Group, Listed, Menu, Mistake, NEGATED, PLAIN_WORD, Suggestions, Written,
    complete, explained, is_being_typed, menu,
};
use rune::{
    Align, Cursor, El, Key, KeyEvent, LiveRegion, ScrollSpec, Side, Span, Tx, col, el, row, text,
};
use rune_kit::{Kit, TextInput};

use crate::home_ui::HOME_KEY;
use crate::review_queue_ui::{QUEUE_FILTER_KEY, queue_button};
use crate::settings::views::VIEW_QUERY_INPUT_KEY;
use crate::theme::GuiTheme;
use crate::{AppState, ListKey};

/// Rune key of the button that opens the menu of filters.
pub const FILTER_BUTTON_KEY: &str = "queue-filter-button";
/// Rune key of that menu.
pub const FILTER_MENU_KEY: &str = "queue-filter-menu";
/// Rune key of its first line: what the filter leaves of the view.
pub const FILTER_RESULT_KEY: &str = "queue-filter-result";
const FILTER_MENU_SCROLL_KEY: &str = "queue-filter-menu-scroll";
/// Rune key of Clear in the menu.
pub const FILTER_MENU_CLEAR_KEY: &str = "queue-filter-menu-clear";
/// Rune key of the line of chips under the field.
pub const FILTER_CHIPS_KEY: &str = "queue-filter-chips";
/// Rune key of Clear at its end.
pub const FILTER_CLEAR_KEY: &str = "queue-filter-clear";
/// Rune key of the button that writes what would be right.
pub const FILTER_FIX_KEY: &str = "queue-filter-fix";
/// Rune key of the list of what can be typed.
pub const FILTER_LIST_KEY: &str = "queue-filter-list";
const FILTER_LIST_SCROLL_KEY: &str = "queue-filter-list-scroll";

const COLUMN_WIDTH: f32 = 228.0;
const COLUMN_GAP: f32 = 16.0;
const MENU_PADDING: f32 = 12.0;
const LIST_WIDTH: f32 = 520.0;
/// How many rows of the list show at most: half a row says that there are more below.
const LIST_ROWS: f32 = 12.5;
/// The room around the rows of the menu that the ring of the one with the keyboard needs.
const RING: f32 = 4.0;

/// Rune key of the menu's row for `term`.
pub fn filter_choice_key(term: &str) -> String {
    format!("filter-choice-{term}")
}

/// Rune key of the row at `index` of the list of what can be typed.
pub fn filter_suggestion_key(index: usize) -> String {
    format!("filter-suggestion-{index}")
}

/// Rune key of the chip of the term at `index`.
pub fn filter_chip_key(index: usize) -> String {
    format!("filter-chip-{index}")
}

/// A field a filter is typed into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterField {
    /// The filter line of Home.
    Line,
    /// The query of the view that is added or edited in Settings.
    View,
}

/// What a field of [`FilterField`] keeps for its list of what can be typed.
#[derive(Default)]
pub struct FilterHelp {
    /// The field has the keyboard.
    pub(crate) has_keyboard: bool,
    /// `Esc` closed the list: it stays closed until something is typed.
    put_away: bool,
    /// `↓` asked for the list where it does not open by itself.
    asked: bool,
    /// The chosen row of the list, by what it writes.
    chosen: Option<String>,
    /// What the queue holds, as it was at that revision of the rows.
    listed: RefCell<Option<(u64, Rc<Listed>)>>,
    /// The suggestions for a text and a caret at that revision.
    found: RefCell<Option<Found>>,
}

struct Found {
    text: String,
    caret: usize,
    revision: u64,
    items: Rc<Suggestions>,
}

impl FilterHelp {
    /// Something else is typed: the list opens again by itself, with nothing chosen.
    pub(crate) fn typed(&mut self) {
        self.put_away = false;
        self.asked = false;
        self.chosen = None;
    }

    fn keyboard(&mut self, has: bool) {
        self.typed();
        self.has_keyboard = has;
    }
}

impl AppState {
    // ----- What can be typed --------------------------------------------------------------

    fn filter_text(&self, field: FilterField) -> &rune::TextEdit {
        match field {
            FilterField::Line => &self.queue.filter,
            FilterField::View => &self.settings.view_query,
        }
    }

    pub(crate) fn filter_help(&self, field: FilterField) -> &FilterHelp {
        match field {
            FilterField::Line => &self.queue.help,
            FilterField::View => &self.settings.view_help,
        }
    }

    pub(crate) fn filter_help_mut(&mut self, field: FilterField) -> &mut FilterHelp {
        match field {
            FilterField::Line => &mut self.queue.help,
            FilterField::View => &mut self.settings.view_help,
        }
    }

    /// What the queue holds that `field` can name: the rows of the chosen view for the line that
    /// filters them, and every row for the query of a view. Counted once per change of the rows.
    pub(crate) fn filter_listed(&self, field: FilterField) -> Rc<Listed> {
        let revision = self.queue.revision;
        let mut kept = self.filter_help(field).listed.borrow_mut();
        if let Some((at, listed)) = &*kept
            && *at == revision
        {
            return listed.clone();
        }
        let queue = &self.queue.queue;
        let listed = Rc::new(match (field, self.queue.chosen()) {
            (FilterField::Line, Some(view)) => {
                Listed::of(queue.rows(view, None).into_iter().map(|shown| shown.row))
            }
            _ => Listed::of(queue.all_rows()),
        });
        *kept = Some((revision, listed.clone()));
        listed
    }

    /// What can be typed at the caret of `field`. Worked out when the text, the caret or the
    /// rows change.
    fn filter_suggestions(&self, field: FilterField) -> Rc<Suggestions> {
        let edit = self.filter_text(field);
        let revision = self.queue.revision;
        if let Some(found) = &*self.filter_help(field).found.borrow()
            && found.revision == revision
            && found.caret == edit.focus
            && found.text == edit.text
        {
            return found.items.clone();
        }
        let items = Rc::new(complete(&edit.text, edit.focus, &self.filter_listed(field)));
        *self.filter_help(field).found.borrow_mut() = Some(Found {
            text: edit.text.clone(),
            caret: edit.focus,
            revision,
            items: items.clone(),
        });
        items
    }

    /// The list under `field`, while it is open: for a word that is being typed, for the empty
    /// field, and anywhere else once `↓` asked for it.
    pub fn filter_list(&self, field: FilterField) -> Option<Rc<Suggestions>> {
        let help = self.filter_help(field);
        if !help.has_keyboard || help.put_away {
            return None;
        }
        let found = self.filter_suggestions(field);
        // A name that is no filter is a mistake, which has its own place and its own button.
        let opens = help.asked
            || !found.corrects
                && (!found.everything || self.filter_text(field).text.trim().is_empty());
        (opens && !found.is_empty()).then_some(found)
    }

    fn filter_chosen(&self, field: FilterField, found: &Suggestions) -> Option<usize> {
        let chosen = self.filter_help(field).chosen.as_ref()?;
        found.items.iter().position(|item| item.insert == *chosen)
    }

    /// Writes the suggestion at `index` into `field`.
    fn take_suggestion(&mut self, field: FilterField, index: usize) {
        let written = self
            .filter_suggestions(field)
            .accept(&self.filter_text(field).text, index);
        if let Some((text, caret)) = written {
            self.write_filter(field, &text, caret);
        }
    }

    /// Sets the text of `field` as typing it would, with the caret at `caret`.
    pub(crate) fn write_filter(&mut self, field: FilterField, text: &str, caret: usize) {
        let edit = match field {
            FilterField::Line => &mut self.queue.filter,
            FilterField::View => &mut self.settings.view_query,
        };
        edit.replace_text_recorded(text);
        edit.set_selection(caret, caret);
        match field {
            FilterField::Line => self.queue_filter_edited(),
            FilterField::View => self.view_query_edited(),
        }
    }

    /// What is wrong with the text of `field`, once it is said: not while the term at the caret
    /// can still become right.
    pub(crate) fn said_mistake<'a>(
        &self,
        field: FilterField,
        mistake: Option<&'a Mistake>,
    ) -> Option<&'a Mistake> {
        let help = self.filter_help(field);
        let edit = self.filter_text(field);
        mistake.filter(|mistake| {
            !help.has_keyboard
                || help.put_away
                || !is_being_typed(
                    mistake,
                    &edit.text,
                    edit.focus,
                    &self.filter_suggestions(field),
                )
        })
    }

    /// The mistake of the query in Settings, in the words of the filter line.
    pub(crate) fn view_query_mistake(&self) -> Option<Mistake> {
        let check = self.settings.views.draft_query_check()?;
        let problem = check.problem()?;
        let (text, marked) = (&self.settings.view_query.text, problem.start..problem.end);
        let listed = self.filter_listed(FilterField::View);
        Some(explained(text, problem.message.clone(), marked, &listed))
    }

    /// Writes what would be right in the place of `mistake`.
    fn correct_filter(&mut self, field: FilterField, mistake: &Mistake) {
        let text = self.filter_text(field).text.clone();
        if let Some(right) = mistake.corrected(&text) {
            self.write_filter(field, &right, right.len());
        }
    }

    // ----- The menu -----------------------------------------------------------------------

    /// `F`, or the Filter button: the menu of filters, or away with it.
    pub fn toggle_filter_menu(&mut self) {
        if self.queue.menu.take().is_some() || !self.shows_home_queue() {
            return;
        }
        // The button is with the rows, which a narrow window may have put aside.
        self.show_home_rows();
        self.quiet_row_card();
        self.queue.menu = Some(Menu::default());
        self.work_out_filter_menu();
        let groups = self.queue.menu.iter().flat_map(|menu| &menu.groups);
        let choices: Vec<&Choice> = groups.flat_map(|group| &group.choices).collect();
        let picked = choices.iter().find(|choice| choice.picked);
        self.queue.menu_focus = picked
            .or(choices.first())
            .map(|choice| filter_choice_key(&choice.term));
    }

    /// The palette's "Filter Pull Requests…": Home at the view it was left on, with the menu.
    pub fn show_filter_menu_on_home(&mut self) {
        self.show_review_queue();
        self.queue.menu = None;
        self.toggle_filter_menu();
    }

    /// Works the open menu out again: the rows, the view or the filter changed.
    pub(crate) fn work_out_filter_menu(&mut self) {
        let ui = &mut self.queue;
        if ui.menu.is_some()
            && let Some((_, view)) = ui.views().get(ui.view_index())
        {
            ui.menu = Some(menu(&ui.queue, view, &ui.filter.text));
        }
    }

    /// Puts the keyboard on the first filter of a menu that has just opened.
    pub(crate) fn focus_filter_menu(&mut self, tx: &mut Tx) -> bool {
        match self.queue.menu_focus.take() {
            Some(key) => {
                tx.focus_when_shown(key, true);
                true
            }
            None => false,
        }
    }

    /// Picks the filter `term`, or takes it out again.
    pub fn pick_filter(&mut self, term: &str) {
        let text = Written::read(&self.queue.filter.text).toggled(term);
        self.write_filter(FilterField::Line, &text, text.len());
    }

    /// Takes the chip `index` out, while it is still the term `term`.
    fn remove_chip(&mut self, index: usize, term: &str) {
        let text = &self.queue.filter.text;
        let written = Written::read(text);
        if !written
            .chips()
            .iter()
            .any(|chip| chip.index == index && chip.term == term)
        {
            return;
        }
        let text = written.without(index);
        self.write_filter(FilterField::Line, &text, text.len());
    }

    /// Takes every filter out.
    pub fn clear_filter(&mut self) {
        self.write_filter(FilterField::Line, "", 0);
    }

    /// Leaves the menu to type a value of the filter `name`, with the list of all there are.
    fn type_filter(&mut self, name: &str) {
        self.queue.menu = None;
        let (text, caret) = Written::read(&self.queue.filter.text).with_name(name);
        self.write_filter(FilterField::Line, &text, caret);
        self.pending_focus = Some(QUEUE_FILTER_KEY);
    }
}

impl AppState {
    /// A scene with `text` typed into the filter line, which has the keyboard.
    pub(crate) fn filter_typing_scene(&mut self, text: &str) {
        self.set_review_queue_filter(text);
        self.filter_help_mut(FilterField::Line).has_keyboard = true;
    }
}

// ----- Keys ----------------------------------------------------------------------------------

/// The keys of a field while its list is open, before the field takes them: `↓` and `↑` choose,
/// `Enter` takes what is chosen, `Tab` that or the first, and `Esc` closes the list and nothing
/// else. `↓` opens the list where it is closed.
pub(crate) fn field_key(s: &mut AppState, field: FilterField, e: &KeyEvent, tx: &mut Tx) -> bool {
    s.quiet_row_card();
    let Some(key) = ListKey::from_event(e) else {
        return false;
    };
    let is_tab = e.key == Key::Tab;
    let Some(found) = s.filter_list(field) else {
        if key != ListKey::Next || is_tab {
            return false;
        }
        let help = s.filter_help_mut(field);
        help.put_away = false;
        help.asked = true;
        return s.filter_list(field).is_some();
    };
    let at = s.filter_chosen(field, &found);
    let last = found.items.len() - 1;
    let to = match key {
        ListKey::Dismiss => {
            s.filter_help_mut(field).put_away = true;
            return true;
        }
        // On an empty line `Tab` goes on to the next control, as it does everywhere.
        _ if is_tab && (e.mods.shift || (found.everything && at.is_none())) => return false,
        ListKey::Next if is_tab => {
            s.take_suggestion(field, at.unwrap_or(0));
            return true;
        }
        ListKey::Accept => {
            let Some(at) = at else {
                return false;
            };
            s.take_suggestion(field, at);
            return true;
        }
        ListKey::Next => at.map_or(0, |at| (at + 1).min(last)),
        ListKey::Previous => match at {
            Some(0) | None => {
                s.filter_help_mut(field).chosen = None;
                return true;
            }
            Some(at) => at - 1,
        },
    };
    s.filter_help_mut(field).chosen = Some(found.items[to].insert.clone());
    tx.instant();
    tx.scroll_into_view_in(FILTER_LIST_SCROLL_KEY, filter_suggestion_key(to));
    true
}

/// The keys of the menu: `Esc` or `F` closes it and `c` clears the filter. The arrows, `Tab`,
/// `Enter` and `Space` are the ones every control has; `j` and `k` go as the arrows do.
pub(crate) fn menu_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    if e.mods.cmd || e.mods.ctrl || e.mods.alt {
        return true;
    }
    match &e.key {
        Key::Escape => s.queue.menu = None,
        Key::Text(t) => match t.as_str() {
            "F" | "q" => s.queue.menu = None,
            "c" => s.clear_filter(),
            "j" => tx.focus_next_in(FILTER_MENU_KEY, true),
            "k" => tx.focus_previous_in(FILTER_MENU_KEY, true),
            _ => return false,
        },
        _ => return false,
    }
    true
}

// ----- Layout --------------------------------------------------------------------------------

/// `input` with the line of its list that is chosen while the keyboard stays in the field, for a
/// screen reader.
pub(crate) fn with_list(input: TextInput, which: FilterField, s: &AppState) -> TextInput {
    let chosen = s
        .filter_list(which)
        .and_then(|found| s.filter_chosen(which, &found));
    input.active_descendant(chosen.map(filter_suggestion_key))
}

/// `field`, which holds the input for `which`, with its keys and its list.
pub(crate) fn with_help(field: El, which: FilterField) -> El {
    field
        .on_key_preview(move |st: &mut AppState, e: &KeyEvent, tx: &mut Tx| {
            field_key(st, which, e, tx)
        })
        .on_focus_within_change(move |st: &mut AppState, within, _: &mut Tx| {
            st.filter_help_mut(which).keyboard(within);
        })
}

/// The mark of the place of `mistake` in the text of its field.
pub(crate) fn mark(mistake: &Mistake, theme: &GuiTheme) -> Span {
    Span {
        underline: Some(theme.crit),
        ..Span::new(mistake.start, mistake.end).color(theme.crit)
    }
}

/// The button beside the filter line. It is lit while something is picked.
pub(crate) fn filter_button(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let set = !s.queue.chips.is_empty();
    let ink = if set { theme.accent } else { theme.ink };
    // A whole number of points, so that the field beside it starts at the same place always.
    let words = |words: &str| rune::text::measure(words, &[], theme.small(kit), None).0;
    let width = (words("Filter") + words("▾") + 27.0).ceil();
    let button = row()
        .key(FILTER_BUTTON_KEY)
        .role("button")
        .label(match s.queue.chips.len() {
            0 => "Filter".to_string(),
            some => format!("Filter, {some} set"),
        })
        .help("Pick what to see (F)")
        .expanded(s.queue.menu.is_some())
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .w(width)
        .px(10.0)
        .gap(5.0)
        .fill(theme.panel)
        .border(1.0, if set { theme.accent } else { theme.border })
        .hover_border(theme.accent)
        .cursor(Cursor::Pointer)
        .on_press(|st: &mut AppState| st.toggle_filter_menu())
        .child(text("Filter").font(theme.small(kit)).color(ink))
        .child(
            text("▾")
                .font(theme.small(kit))
                .color(theme.muted)
                .a11y_hidden(),
        );
    GuiTheme::beside_field(button, kit)
}

/// The filters that are set, each with a press that takes it out, and Clear.
pub(crate) fn chips(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    if s.queue.chips.is_empty() {
        return None;
    }
    Some(
        row()
            .key(FILTER_CHIPS_KEY)
            .role("group")
            .label("Filters that are set")
            .w_full()
            .gap(6.0)
            .flex_wrap()
            .center_y()
            .children(s.queue.chips.iter().map(|chip| chip_el(chip, theme, kit)))
            .child(
                queue_button(
                    FILTER_CLEAR_KEY,
                    "Clear",
                    "Show every row of the view again",
                    theme,
                    kit,
                    |st| st.clear_filter(),
                )
                .focusable(true)
                .keyboard_focus_only()
                .press_on_return(),
            ),
    )
}

fn chip_el(chip: &Chip, theme: &GuiTheme, kit: &Kit) -> El {
    let (index, term) = (chip.index, chip.term.clone());
    row()
        .key(filter_chip_key(index))
        .role("button")
        .label(format!("Remove filter: {}", chip.words))
        .help(crate::tooltips::wrappable(&format!(
            "{}: press to take it out",
            chip.term
        )))
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .px(8.0)
        .py(3.0)
        .gap(6.0)
        .center_y()
        .radius(5.0)
        .fill(theme.selected_bg)
        .border(1.0, theme.border_subtle)
        .hover_border(theme.accent)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| st.remove_chip(index, &term))
        .child(
            text(chip.words.clone())
                .font(theme.small(kit))
                .color(theme.ink),
        )
        .child(
            text("×")
                .font(theme.small(kit))
                .color(theme.ink_secondary)
                .a11y_hidden(),
        )
}

/// What is wrong with the text of `field`, and the button that puts it right. `key` is the
/// sentence's.
pub(crate) fn mistake_el(
    mistake: &Mistake,
    field: FilterField,
    key: &'static str,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let says = text(mistake.says.clone())
        .key(key)
        .wrap()
        .font(theme.small(kit))
        .color(theme.crit);
    let Some(label) = mistake.use_words() else {
        return says;
    };
    let fix = mistake.clone();
    col().w_full().gap(6.0).items_start().child(says).child(
        row()
            .key(FILTER_FIX_KEY)
            .role("button")
            .label(label.clone())
            .help("Write it in the place of the marked part")
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .px(8.0)
            .py(3.0)
            .radius(5.0)
            .fill(theme.panel)
            .border(1.0, theme.border)
            .hover_border(theme.accent)
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut AppState, tx: &mut Tx| {
                st.correct_filter(field, &fix);
                tx.focus_when_shown(field.key(), false);
            })
            .child(text(label).font(theme.small(kit)).color(theme.ink)),
    )
}

impl FilterField {
    fn key(self) -> &'static str {
        match self {
            Self::Line => QUEUE_FILTER_KEY,
            Self::View => VIEW_QUERY_INPUT_KEY,
        }
    }
}

/// The menu, under its button. The rows behind it are not dimmed: they are what a pick changes.
pub(crate) fn mount_menu(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    let Some(menu) = s
        .queue
        .menu
        .as_ref()
        .filter(|_| s.shows_home() && !s.settings.open)
    else {
        return;
    };
    let grown = (theme.fonts.small.line_height / 16.0).max(1.0);
    let column = COLUMN_WIDTH * grown;
    let width = |columns: f32| {
        columns * column + (columns - 1.0) * COLUMN_GAP + 2.0 * (MENU_PADDING + RING) + 2.0
    };
    // The places of the groups: what the pull request came to, where it is from, what it is.
    let columns: &[&[usize]] = if s.home.page_width() > width(3.0) + 40.0 {
        &[&[0, 1, 2], &[3, 4, 5], &[6, 7, 8]]
    } else if s.home.page_width() > width(2.0) {
        &[&[0, 1, 2, 7], &[3, 4, 5, 6, 8]]
    } else {
        &[&[0, 1, 2, 3, 4, 5, 6, 7, 8]]
    };
    let body = row()
        .padding(RING)
        .gap(COLUMN_GAP)
        .items_start()
        .directional_focus()
        .children(columns.iter().map(|places| {
            col().w(column).gap(12.0).children(
                places
                    .iter()
                    .filter_map(|&at| menu.groups.get(at))
                    .filter(|group| !group.choices.is_empty())
                    .map(|group| group_el(group, theme, kit)),
            )
        }));
    let mut head = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .px(2.0 * RING)
        .min_h(theme.fonts.small.line_height + 8.0)
        .child(
            text(menu.result())
                .key(FILTER_RESULT_KEY)
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(
            text("Each number is what is left with that filter")
                .truncate()
                .min_w(0.0)
                .grow(1.0)
                .font(theme.small(kit))
                .color(theme.muted),
        );
    if !s.queue.filter.text.trim().is_empty() {
        head = head.child(
            queue_button(
                FILTER_MENU_CLEAR_KEY,
                "Clear",
                "Show every row of the view again (c)",
                theme,
                kit,
                |st| st.clear_filter(),
            )
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return(),
        );
    }
    let card = col()
        .role("dialog")
        .label("Filters")
        .w(width(columns.len() as f32))
        .shrink()
        .min_h(0.0)
        .radius(8.0)
        .padding(MENU_PADDING)
        .gap(10.0 - RING)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .shadow(4.0, 16.0, theme.scrim)
        .child(head)
        .child(
            kit.scroll_bar(
                col()
                    .key(FILTER_MENU_SCROLL_KEY)
                    .w_full()
                    .min_h(0.0)
                    .shrink()
                    .scroll(ScrollSpec::default())
                    .child(body),
            ),
        );
    overlays.push(
        crate::dialog_ui::modal(card, FILTER_MENU_KEY, |st: &mut AppState| {
            st.queue.menu = None;
        })
        .anchored_fit(FILTER_BUTTON_KEY, Side::Bottom, Align::Start, 4.0),
    );
}

fn group_el(group: &Group, theme: &GuiTheme, kit: &Kit) -> El {
    let mut out = col()
        .role(if group.one_of { "radiogroup" } else { "group" })
        .label(match group.note() {
            Some(note) => format!("{}, {note}", group.title),
            None => group.title.to_string(),
        })
        .w_full()
        .gap(1.0)
        .child(
            row()
                .px(RING)
                .gap(6.0)
                .center_y()
                .child(
                    text(group.title)
                        .font(theme.section_heading(kit))
                        .color(theme.ink_secondary),
                )
                .children(group.note().map(|note| {
                    text(note)
                        .truncate()
                        .min_w(0.0)
                        .font(theme.small(kit))
                        .color(theme.muted)
                })),
        )
        .children(
            group
                .choices
                .iter()
                .map(|choice| choice_el(group, choice, theme, kit)),
        );
    if group.more > 0 {
        let name = group.name;
        let label = format!("{} more…", group.more);
        out = out.child(
            menu_row(format!("filter-more-{name}"), theme)
                .role("button")
                .label(format!("{}: {label}", group.title))
                .on_press(move |st: &mut AppState| st.type_filter(name))
                .child(el().w(theme.fonts.small.line_height.max(14.0)))
                .child(
                    text(label)
                        .font(theme.small(kit))
                        .color(theme.ink_secondary),
                ),
        );
    }
    out
}

fn menu_row(key: String, theme: &GuiTheme) -> El {
    row()
        .key(key)
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .w_full()
        .px(RING)
        .py(3.0)
        .gap(7.0)
        .center_y()
        .radius(5.0)
        .hover(theme.hover)
        .cursor(Cursor::Pointer)
}

fn choice_el(group: &Group, choice: &Choice, theme: &GuiTheme, kit: &Kit) -> El {
    let term = choice.term.clone();
    let side = theme.fonts.small.line_height.max(14.0);
    let none = choice.leaves.rows == 0 && !choice.picked;
    menu_row(filter_choice_key(&choice.term), theme)
        .role(if group.one_of { "radio" } else { "checkbox" })
        .label(format!(
            "{}: {}, leaves {}",
            group.title,
            choice.label,
            choice.leaves.words()
        ))
        .checked(choice.picked)
        .help(match choice.leaves.why_not_known() {
            Some(why) => why,
            None if choice.picked => format!("{}: press to take it out", choice.term),
            None if group.clash || group.one_of && group.choices.iter().any(|c| c.picked) => {
                format!("{}: takes the place of what is set", choice.term)
            }
            None => choice.term.clone(),
        })
        .on_press(move |st: &mut AppState, tx: &mut Tx| {
            st.pick_filter(&term);
            if let Some(menu) = &st.queue.menu {
                tx.announce(menu.result(), LiveRegion::Polite);
            }
        })
        .child(
            row()
                .w(side)
                .h(side)
                .radius(if group.one_of { side / 2.0 } else { 3.0 })
                .center()
                .fill(if choice.picked {
                    theme.accent
                } else {
                    theme.bg
                })
                .border(
                    1.0,
                    if choice.picked {
                        theme.accent
                    } else {
                        theme.muted
                    },
                )
                .children(choice.picked.then(|| {
                    match group.one_of {
                        true => el()
                            .w(side * 0.4)
                            .h(side * 0.4)
                            .radius(side * 0.2)
                            .fill(theme.on_accent),
                        false => text("✓")
                            .font(theme.small(kit))
                            .color(theme.on_accent)
                            .a11y_hidden(),
                    }
                })),
        )
        .child(
            text(choice.label.clone())
                .wrap()
                .grow(1.0)
                .min_w(0.0)
                .font(theme.small(kit))
                .color(if none { theme.muted } else { theme.ink }),
        )
        .child(
            text(choice.leaves.short())
                .font(theme.small(kit))
                .color(theme.muted),
        )
}

/// The list of what can be typed, under the field that has the keyboard.
pub(crate) fn mount_list(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    let field = match (s.settings.open, s.shows_home()) {
        (true, _) => FilterField::View,
        (false, true) => FilterField::Line,
        (false, false) => return,
    };
    if s.dialog_open() {
        return;
    }
    let Some(found) = s.filter_list(field) else {
        return;
    };
    let chosen = s.filter_chosen(field, &found);
    let height = theme.fonts.small.line_height + 10.0;
    let count = found.items.len();
    // The width of the longest of what they find, so that what is typed starts at one line.
    let words_width = found
        .items
        .iter()
        .take(40)
        .map(|item| rune::text::measure(&item.says, &[], theme.small(kit), None).0)
        .fold(0.0, f32::max)
        .min(LIST_WIDTH * 0.64)
        .ceil();
    let (row_theme, row_kit) = (theme.clone(), kit.clone());
    let rows = col()
        .w_full()
        .growth(crate::views::rows_land_at_once())
        .virtual_rows(
            count,
            height,
            |_: &AppState, index| Cow::Owned(filter_suggestion_key(index)),
            {
                let found = found.clone();
                move |_: &AppState, index| match found.items.get(index) {
                    Some(item) => suggestion_el(
                        field,
                        (index, chosen == Some(index)),
                        (&item.insert, &item.says),
                        (height, words_width),
                        &row_theme,
                        &row_kit,
                    ),
                    None => el(),
                }
            },
        )
        .virtual_rows_version((
            Rc::as_ptr(&found) as usize,
            chosen,
            s.queue.revision,
            s.filter_text(field).text.clone(),
        ))
        .no_scroll_anchor();
    let hint = |says: &str| {
        text(says.to_string())
            .wrap()
            .font(theme.small(kit))
            .color(theme.muted)
    };
    let mut foot = col()
        .w_full()
        .px(8.0)
        .pt(6.0)
        .pb(2.0)
        .gap(2.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], theme.border_subtle);
    if found.everything {
        foot = foot
            .child(hint(&format!("{PLAIN_WORD}.")))
            .child(hint(&format!("{NEGATED}.")));
    }
    let foot = foot.child(hint(if found.everything {
        "↑ ↓ choose · Enter takes it · Esc closes"
    } else {
        "Tab takes the first · ↑ ↓ choose · Enter takes it · Esc closes"
    }));
    overlays.push(
        col()
            .key(FILTER_LIST_KEY)
            .w(LIST_WIDTH)
            .shrink()
            .min_h(0.0)
            .radius(8.0)
            .padding(4.0)
            .gap(4.0)
            .fill(theme.bg)
            .border(1.0, theme.border)
            .shadow(4.0, 16.0, theme.scrim)
            .child(
                kit.scroll_bar(
                    col()
                        .key(FILTER_LIST_SCROLL_KEY)
                        .role("group")
                        .label("What can be typed")
                        .w_full()
                        .max_h(LIST_ROWS * height)
                        .min_h(0.0)
                        .shrink()
                        .scroll(ScrollSpec::default())
                        .child(rows),
                ),
            )
            .child(foot)
            .anchored_fit(field.key(), Side::Bottom, Align::Start, 4.0),
    );
}

fn suggestion_el(
    field: FilterField,
    (index, chosen): (usize, bool),
    (insert, says): (&str, &str),
    (height, words_width): (f32, f32),
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let written = insert.to_string();
    row()
        .key(filter_suggestion_key(index))
        .role("button")
        .label(format!("{says}, {insert}"))
        .w_full()
        .h(height)
        .px(8.0)
        .gap(12.0)
        .center_y()
        .radius(5.0)
        .fill(if chosen { theme.selected_bg } else { theme.bg })
        .hover(theme.hover)
        .cursor(Cursor::Pointer)
        .keyboard_focus_only()
        .on_press(move |st: &mut AppState, tx: &mut Tx| {
            // The row that was drawn, wherever it is by now.
            let at = st
                .filter_suggestions(field)
                .items
                .iter()
                .position(|item| item.insert == written);
            if let Some(at) = at {
                st.take_suggestion(field, at);
            }
            tx.focus_when_shown(field.key(), false);
        })
        .child(
            text(says.to_string())
                .truncate()
                .w(words_width)
                .font(theme.small(kit))
                .color(theme.ink),
        )
        .child(
            text(insert.to_string())
                .truncate()
                .min_w(0.0)
                .grow(1.0)
                .font(theme.mono_small(kit))
                .color(theme.muted),
        )
}

/// `Enter` in the filter line with nothing chosen: the keyboard goes to the rows.
pub(crate) fn line_submitted(_: &mut AppState, tx: &mut Tx) {
    tx.focus_when_shown(HOME_KEY, false);
}
