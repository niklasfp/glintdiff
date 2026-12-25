//! The page of Settings: its frame, and the rows every section is made of.
//!
//! A section gives its rows as [`Group`]s of [`Row`]s, and a row is drawn only when it shows.
//! The same list answers the search and is counted, so a row cannot be on a page and missing
//! from the search. A row that is a setting shows **Reset** next to its title while it is not
//! at its default, and below it why a change was refused or could not be written.

use std::cell::RefCell;

use glintdiff_core::config::{AppConfig, SecretStatus};
use glintdiff_core::settings_changes::{
    ChangeTracker, EntryTable, Section, SettingId, SettingsChanges,
};
use rune::{Cursor, El, Icon, Key, KeyEvent, ScrollSpec, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{Kit, SegmentedControl, Slider, Switch, TextInput};

use super::{
    FILE_PROBLEM_KEY, NotSavedNote, RowRef, SETTINGS_CONTENT_KEY, SETTINGS_PAGE_KEY,
    SETTINGS_SEARCH_INPUT_KEY, SettingsSection,
};
use crate::AppState;
use crate::markdown_ui::outline_icon;
use crate::theme::GuiTheme;

/// Key of the list of sections.
pub(crate) const SECTIONS_KEY: &str = "settings-sections";
/// Key of the question **Reset these** asks.
pub(crate) const RESET_DIALOG_KEY: &str = "settings-reset-dialog";
/// Key of the button that puts back what was removed from a list.
pub(crate) const UNDO_KEY: &str = "settings-undo";
/// Key of the line that says how many settings are not saved.
pub(crate) const NOT_SAVED_KEY: &str = "settings-not-saved";
/// What **Reset these** does.
const RESET_NOTE: &str = "They apply at once, and their lines leave config.toml.";
/// The same where a page also lists what is no setting.
const RESET_NOTE_OF_PATTERNS: &str = "They apply at once, and their lines leave config.toml. The \
     patterns of the open repository stay.";
/// How many changed settings that question names.
const NAMED_IN_QUESTION: usize = 12;

/// The room left and right of the rows.
const PAGE_PADDING: f32 = 26.0;
/// The widest the rows get: a control stays near the title it belongs to.
const ROWS_MAX_WIDTH: f32 = 640.0;
/// The room a title keeps beside its control. With less, the control goes below.
const TITLE_MIN_WIDTH: f32 = 210.0;

/// Words every row of a list of the settings file's own entries is found by.
const ENTRY_KEYWORDS: &str = "config file entries custom theme overrides mcp server";
/// Words a changed row is also found by.
const CHANGED_KEYWORDS: &str = "modified changed";

/// The theme and the fonts, which is all a button or a note needs. The rows of a long list,
/// which are built once they are in view, have only this.
pub(crate) struct Look<'a> {
    pub theme: &'a GuiTheme,
    pub kit: &'a Kit,
}

/// What the rows are drawn from.
pub(crate) struct Cx<'a> {
    pub s: &'a AppState,
    look: Look<'a>,
    pub system_dark: bool,
    pub system_reduced_motion: bool,
    /// The width of the rows.
    pub width: f32,
    config: &'a AppConfig,
    changes: &'a SettingsChanges<'a>,
    defaults: &'a ChangeTracker,
    /// Lists that are open over the page.
    pub layer: RefCell<Vec<El>>,
}

impl<'a> std::ops::Deref for Cx<'a> {
    type Target = Look<'a>;

    fn deref(&self) -> &Look<'a> {
        &self.look
    }
}

/// How a line below a row reads.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Quiet,
    Good,
    Warn,
    Problem,
}

type Draw<'a> = Box<dyn FnOnce(&Cx<'a>) -> El + 'a>;

/// One row of a page.
pub(crate) struct Row<'a> {
    kind: RowKind,
    /// What a setting is called on its page and in the question of **Reset these**.
    title: String,
    words: String,
    draw: Draw<'a>,
}

enum RowKind {
    Setting(RowRef),
    /// Something to do or to read that has no default to differ from.
    Extra,
    /// Shows with the other rows of its group and never by itself.
    Note,
    /// What the last action did to rows of the group. It shows where they did.
    Said,
}

impl<'a> Row<'a> {
    /// A setting called `title`, which is also one of the words it is found by.
    pub fn setting(
        id: SettingId,
        title: impl Into<String>,
        words: impl std::fmt::Display,
        draw: impl FnOnce(&Cx<'a>) -> El + 'a,
    ) -> Self {
        let title = title.into();
        Self {
            kind: RowKind::Setting(id.into()),
            words: format!("{words} {title}"),
            title,
            draw: Box::new(draw),
        }
    }

    pub fn extra(words: impl Into<String>, draw: impl FnOnce(&Cx<'a>) -> El + 'a) -> Self {
        Self {
            kind: RowKind::Extra,
            title: String::new(),
            words: words.into(),
            draw: Box::new(draw),
        }
    }

    pub fn note(draw: impl FnOnce(&Cx<'a>) -> El + 'a) -> Self {
        Self {
            kind: RowKind::Note,
            title: String::new(),
            words: String::new(),
            draw: Box::new(draw),
        }
    }
}

/// Rows under one heading.
pub(crate) struct Group<'a> {
    title: String,
    rows: Vec<Row<'a>>,
}

impl<'a> Group<'a> {
    pub fn new(title: impl Into<String>, rows: Vec<Row<'a>>) -> Self {
        Self {
            title: title.into(),
            rows,
        }
    }
}

fn matches_query(query: &str, words: &str) -> bool {
    let lower = words.to_ascii_lowercase();
    query.split_whitespace().all(|word| lower.contains(word))
}

impl<'a> Cx<'a> {
    /// The settings as the pages show them: what applies, and a choice that is not filled in.
    pub fn config(&self) -> &'a AppConfig {
        self.config
    }

    fn is_changed(&self, row: &RowRef) -> bool {
        match row {
            RowRef::Setting(id) => !self.changes.state(*id).is_default(),
            // Only the ones that are in the file are listed.
            RowRef::Entry(..) => true,
        }
    }

    /// Whether a row passes the search and "Changed only".
    fn shows(&self, row: &Row<'_>, group: &str, section: &str, query: &str) -> bool {
        if self.s.settings.lists_unsaved() {
            let not_saved = matches!(&row.kind, RowKind::Setting(of)
                if self.s.settings.failed.contains_key(of));
            if !not_saved {
                return false;
            }
        }
        let changed = match &row.kind {
            RowKind::Setting(id) => self.is_changed(id),
            RowKind::Extra => false,
            RowKind::Said => true,
            RowKind::Note => return false,
        };
        if self.s.settings.modified_only && !changed {
            return false;
        }
        let mut words = format!("{section} {group} {}", row.words);
        if changed {
            words.push(' ');
            words.push_str(CHANGED_KEYWORDS);
        }
        matches_query(query, &words)
    }

    /// The groups of a section with the rows that show.
    fn shown(&self, section: SettingsSection, query: &str) -> Vec<Group<'a>> {
        let mut groups = groups(self, section);
        if !self.s.settings.is_filtering() {
            return groups;
        }
        for group in &mut groups {
            let any = group
                .rows
                .iter()
                .any(|row| self.shows(row, &group.title, section.label(), query));
            group.rows.retain(|row| {
                matches!(row.kind, RowKind::Note) && any
                    || self.shows(row, &group.title, section.label(), query)
            });
        }
        groups.retain(|group| !group.rows.is_empty());
        groups
    }
}

fn count(groups: &[Group<'_>]) -> usize {
    groups
        .iter()
        .flat_map(|group| &group.rows)
        .filter(|row| matches!(row.kind, RowKind::Setting(_) | RowKind::Extra))
        .count()
}

fn groups<'a>(cx: &Cx<'a>, section: SettingsSection) -> Vec<Group<'a>> {
    let mut groups = match section {
        SettingsSection::General => super::general::groups(cx),
        SettingsSection::Appearance => super::appearance::groups(cx),
        SettingsSection::Diff => super::diff::groups(cx),
        SettingsSection::Comments => super::labels::groups(cx),
        SettingsSection::Editor => super::diff::editor_groups(cx),
        SettingsSection::Providers => super::providers::groups(cx),
        SettingsSection::QueueViews => super::views::groups(cx),
        SettingsSection::Patterns => super::patterns::groups(cx),
        SettingsSection::Assistant => super::assistant::groups(cx),
    };
    // Entries of the settings file that have no editor: every count has a row behind it.
    let mut entries: Vec<Row<'a>> = cx
        .changes
        .entries(section.changes_section())
        .map(|entry| entry_row(entry.table, entry.name))
        .collect();
    // The one that was removed last, where it was.
    if let Some(undo) = &cx.s.settings.undo
        && let RowRef::Entry(table, name) = &undo.of
        && table.section() == section.changes_section()
        && cx.s.undo_of(&undo.of).is_some()
    {
        entries.push(Row {
            kind: RowKind::Said,
            title: String::new(),
            words: format!("{ENTRY_KEYWORDS} {}", table.label(name)),
            draw: Box::new(|cx| {
                let said = list_notice(cx, undo.of.clone(), "settings-entries-notice", None);
                col().w_full().py(11.0).children(said)
            }),
        });
    }
    if !entries.is_empty() {
        groups.push(Group::new("From the settings file", entries));
    }
    // What is not saved has a row also when what it is about has none: an entry that was
    // removed, or a field of a connection that is not the one in use any more.
    let without_row: Vec<Row<'a>> =
        cx.s.settings
            .failed
            .keys()
            .filter(|of| section_of(of) == section.changes_section())
            .filter(|of| {
                let rows = groups.iter().flat_map(|group| &group.rows);
                !rows
                    .into_iter()
                    .any(|row| matches!(&row.kind, RowKind::Setting(shown) if shown == *of))
            })
            .map(|of| {
                let title = row_name(of);
                let (key, name) = (format!("settings-not-saved-{title}"), title.clone());
                let row = of.clone();
                Row {
                    words: format!("not saved {title}"),
                    title,
                    kind: RowKind::Setting(of.clone()),
                    draw: Box::new(move |cx| Line::new(key, name).of(row).without_reset().draw(cx)),
                }
            })
            .collect();
    if !without_row.is_empty() {
        groups.push(Group::new("Not saved", without_row));
    }
    groups
}

fn section_of(row: &RowRef) -> Section {
    match row {
        RowRef::Setting(id) => id.section(),
        RowRef::Entry(table, _) => table.section(),
    }
}

/// What a row is called where the page has none for it.
fn row_name(row: &RowRef) -> String {
    match row {
        RowRef::Setting(id) => id.to_string(),
        RowRef::Entry(table, name) => table.label(name),
    }
}

fn entry_row_key(table: EntryTable, name: &str) -> String {
    let table = table.noun().to_ascii_lowercase().replace(' ', "-");
    format!("settings-entry-{table}-{name}")
}

/// Key of the button that takes an entry out of the settings file.
pub(super) fn entry_remove_key(table: EntryTable, name: &str) -> String {
    format!("{}-reset", entry_row_key(table, name))
}

/// An entry of a table of the settings file.
fn entry_row<'a>(table: EntryTable, name: &str) -> Row<'a> {
    let of = RowRef::Entry(table, name.to_string());
    let label = table.label(name);
    let (key, remove_key) = (entry_row_key(table, name), entry_remove_key(table, name));
    Row {
        words: format!("{ENTRY_KEYWORDS} {label}"),
        title: label.clone(),
        kind: RowKind::Setting(of.clone()),
        draw: Box::new(move |cx| {
            let row = of.clone();
            let remove = button(&remove_key, "Remove", cx, move |st: &mut AppState| {
                st.reset_setting_row(&row);
            });
            Line::new(key, label)
                .about("Written in config.toml. Removing it takes it out of the file.")
                .of(of)
                .without_reset()
                .control(remove, 70.0)
                .draw(cx)
        }),
    }
}

// ----- Rows ----------------------------------------------------------------------------------

/// A row being put together: its title, what it does, its control and what is to be said
/// about it.
pub(crate) struct Line {
    key: String,
    title: String,
    about: String,
    of: Option<RowRef>,
    reset: bool,
    control: Option<(El, f32)>,
    under: Vec<El>,
    notes: Vec<(String, String, Tone)>,
}

impl Line {
    pub fn new(key: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            title: title.into(),
            about: String::new(),
            of: None,
            reset: true,
            control: None,
            under: Vec::new(),
            notes: Vec::new(),
        }
    }

    pub fn about(mut self, about: impl Into<String>) -> Self {
        self.about = about.into();
        self
    }

    pub fn of(mut self, row: impl Into<RowRef>) -> Self {
        self.of = Some(row.into());
        self
    }

    fn without_reset(mut self) -> Self {
        self.reset = false;
        self
    }

    /// The control, and about how wide it is: beside the title where it fits.
    pub fn control(mut self, control: El, width: f32) -> Self {
        self.control = Some((control, width));
        self
    }

    /// Something across the row, below its title.
    pub fn under(mut self, el: El) -> Self {
        self.under.push(el);
        self
    }

    /// A line below the row, keyed `<row>-<key>`.
    pub fn note(mut self, key: &str, note: impl Into<String>, tone: Tone) -> Self {
        self.notes.push((key.to_string(), note.into(), tone));
        self
    }

    pub fn draw(self, cx: &Cx<'_>) -> El {
        let (theme, kit) = (cx.theme, cx.kit);
        let changed = self.of.as_ref().is_some_and(|row| cx.is_changed(row));
        let typed = matches!(&self.of, Some(RowRef::Setting(id))
            if cx.s.settings.texts.get(id).is_some_and(|field| field.is_dirty())
                && cx.s.settings.problems.contains_key(&RowRef::Setting(*id)));
        let mut title = row().w_full().gap(8.0).center_y().child(
            text(self.title.clone())
                .key(format!("{}-title", self.key))
                .min_w(0.0)
                .wrap_anywhere()
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        );
        if self.reset
            && (changed || typed)
            && let Some(row) = &self.of
        {
            title = title.child(reset_button(&self.key, &self.title, row, cx));
        }
        let mut labels = col().min_w(0.0).gap(2.0).child(title);
        if !self.about.is_empty() {
            labels = labels.child(
                text(self.about)
                    .key(format!("{}-about", self.key))
                    .wrap_anywhere()
                    .font(theme.small(kit))
                    .color(theme.muted),
            );
        }
        let mut line = col()
            .key(self.key.clone())
            .w_full()
            .min_w(0.0)
            .py(11.0)
            .gap(7.0);
        line = match self.control {
            Some((control, width))
                if width + TITLE_MIN_WIDTH * theme.fonts.interface_scale <= cx.width =>
            {
                line.child(
                    row()
                        .w_full()
                        .gap(18.0)
                        .center_y()
                        .child(labels.grow(1.0))
                        .child(control),
                )
            }
            Some((control, _)) => line
                .child(labels.w_full())
                .child(row().w_full().min_w(0.0).child(control)),
            None => line.child(labels.w_full()),
        };
        for under in self.under {
            line = line.child(under);
        }
        for (key, note, tone) in self.notes {
            line = line.child(note_el(&format!("{}-{key}", self.key), &note, tone, cx));
        }
        if let Some(row) = &self.of {
            if let Some(problem) = cx.s.settings.problems.get(row) {
                line = line.child(
                    note_el(&format!("{}-refused", self.key), problem, Tone::Problem, cx)
                        .role("alert"),
                );
            }
            if let Some(note) = cx.s.settings.failed.get(row) {
                line = line.child(not_saved(&self.key, &self.title, row, note, cx));
            }
        }
        line
    }
}

/// A sentence below a row. A problem has a mark, so its colour is not the only sign.
pub(crate) fn note_el(key: &str, note: &str, tone: Tone, cx: &Look<'_>) -> El {
    let (mark, color) = match tone {
        Tone::Quiet => ("", cx.theme.ink_secondary),
        Tone::Good => ("✓ ", cx.theme.good),
        Tone::Warn => ("! ", cx.theme.warn),
        Tone::Problem => ("✗ ", cx.theme.crit),
    };
    text(format!("{mark}{note}"))
        .key(key.to_string())
        .w_full()
        .wrap_anywhere()
        .font(cx.theme.small(cx.kit))
        .color(color)
}

/// Why the change of a row is not in the file, and what can be done about it.
fn not_saved(key: &str, title: &str, of: &RowRef, note: &NotSavedNote, cx: &Cx<'_>) -> El {
    let mut said = note.why.clone();
    if let Some(file_says) = &note.file_says {
        said = format!("{said} {file_says}");
    }
    let again_key = format!("{key}-try-again");
    let mut buttons = row().w_full().gap(8.0).flex_wrap().child(
        button(&again_key, "Try again", cx, {
            let (key, own_key, of) = (key.to_string(), again_key.clone(), of.clone());
            move |st: &mut AppState, tx: &mut Tx| {
                let here = tx.focus_within(&own_key);
                st.try_settings_again(Some(&of));
                if here && !st.settings.failed.contains_key(&of) {
                    tx.focus_next_in(key.clone(), true);
                }
            }
        })
        .label(format!("Try again to save {title}")),
    );
    if note.file_says.is_some() {
        let file_key = format!("{key}-use-file");
        buttons = buttons.child(
            button(&file_key, "Use the file’s value", cx, {
                let (key, own_key, of) = (key.to_string(), file_key.clone(), of.clone());
                move |st: &mut AppState, tx: &mut Tx| {
                    if tx.focus_within(&own_key) {
                        tx.focus_next_in(key.clone(), true);
                    }
                    st.use_file_value(&of);
                }
            })
            .label(format!("Use the file’s value for {title}")),
        );
    }
    col()
        .w_full()
        .min_w(0.0)
        .gap(7.0)
        .child(note_el(&format!("{key}-failed"), &said, Tone::Problem, cx).role("alert"))
        .child(buttons)
}

/// What a list or a section is about: muted lines that belong to no control.
pub(crate) fn about(key: &str, sentences: &str, cx: &Cx<'_>) -> El {
    text(sentences.to_string())
        .key(key.to_string())
        .w_full()
        .py(8.0)
        .wrap_anywhere()
        .font(cx.theme.small(cx.kit))
        .color(cx.theme.muted)
}

/// **Reset**: the keyboard goes on to the control of the row, because the button is gone.
fn reset_button(key: &str, title: &str, of: &RowRef, cx: &Cx<'_>) -> El {
    let button_key = format!("{key}-reset");
    let help = match of {
        RowRef::Setting(id) => match cx.defaults.saved_value_label(*id) {
            label if label.trim().is_empty() => "Back to the default".to_string(),
            label => format!("Back to the default: {label}"),
        },
        RowRef::Entry(..) => String::new(),
    };
    let (row_key, own_key, of) = (key.to_string(), button_key.clone(), of.clone());
    row()
        .key(button_key)
        .role("button")
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .label(format!("Reset {title}"))
        .help(help)
        .px(4.0)
        .radius(4.0)
        .cursor(Cursor::Pointer)
        .hover(cx.theme.hover)
        .on_press(move |st: &mut AppState, tx: &mut Tx| {
            if tx.focus_within(&own_key) {
                tx.focus_next_in(row_key.clone(), true);
            }
            st.reset_setting_row(&of);
        })
        .child(
            text("Reset")
                .font(cx.theme.small(cx.kit))
                .color(cx.theme.accent),
        )
}

/// A button with a border.
pub(crate) fn button<M>(
    key: &str,
    label: &str,
    cx: &Look<'_>,
    on_press: impl rune::IntoPressHandler<M>,
) -> El {
    row()
        .key(key.to_string())
        .role("button")
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .label(label)
        .px(10.0)
        .py(4.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .fill(cx.theme.panel)
        .hover(cx.theme.hover)
        .border(1.0, cx.theme.border_subtle)
        .on_press(on_press)
        .child(
            text(label)
                .font(cx.theme.small(cx.kit))
                .color(cx.theme.ink_secondary),
        )
}

/// The button a card or a question is for.
pub(crate) fn main_button<M>(
    key: &str,
    label: &str,
    cx: &Cx<'_>,
    on_press: impl rune::IntoPressHandler<M>,
) -> El {
    row()
        .key(key.to_string())
        .role("button")
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .label(label)
        .px(12.0)
        .py(5.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .fill(cx.theme.accent)
        .border(1.0, cx.theme.accent)
        .on_press(on_press)
        .child(
            text(label)
                .font(cx.theme.ui_semibold(cx.kit))
                .color(cx.theme.on_accent),
        )
}

/// A switch that applies as it is pressed.
pub(crate) fn switch_line(
    cx: &Cx<'_>,
    id: SettingId,
    key: &str,
    title: &str,
    about: &str,
    on: bool,
    set: fn(&mut AppConfig, bool),
) -> Line {
    let switch = Switch::new(on)
        .label(title)
        .hide_label()
        .on_toggle(move |st: &mut AppState| {
            st.change_setting(id, |c| set(c, !on));
        })
        .build(cx.kit)
        .key(format!("{key}-control"));
    Line::new(key, title)
        .about(about)
        .of(id)
        .control(switch, 44.0)
}

/// A choice of a few, side by side.
pub(crate) fn choice(
    cx: &Cx<'_>,
    key: &str,
    title: &str,
    labels: &[&str],
    chosen: Option<usize>,
    pick: impl Fn(&mut AppState, usize) + Clone + 'static,
) -> (El, f32) {
    let font = cx.theme.ui(cx.kit);
    let width: f32 = labels
        .iter()
        .map(|label| rune::text::advance(label, font) + 26.0)
        .sum::<f32>()
        + 8.0;
    let segments = SegmentedControl::new(labels, chosen)
        .label(title)
        .fit()
        .on_pick(move |st: &mut AppState, at, _: &mut Tx| pick(st, at))
        .build(cx.kit)
        .key(key.to_string());
    (segments, width)
}

/// A choice of many: chips that wrap. One Tab stop, the arrows go from chip to chip and
/// `Enter` or `Space` chooses, so that no option on the way is applied.
pub(crate) fn chips(
    cx: &Cx<'_>,
    key: &str,
    title: &str,
    labels: &[&str],
    chosen: usize,
    pick: impl Fn(&mut AppState, usize) + Clone + 'static,
) -> El {
    let theme = cx.theme;
    let chip_key = |at: usize| format!("{key}-{at}");
    let mut chips = row()
        .key(key.to_string())
        .role("radiogroup")
        .label(title)
        .focus_group()
        .no_focus_follows()
        .focus_group_active(chip_key(chosen))
        .w_full()
        .gap(6.0)
        .flex_wrap();
    for (at, label) in labels.iter().enumerate() {
        let on = at == chosen;
        let pick = pick.clone();
        chips = chips.child(
            row()
                .key(chip_key(at))
                .role("radio")
                .focusable(true)
                .keyboard_focus_only()
                .press_on_return()
                .label(*label)
                .checked(on)
                .px(10.0)
                .py(4.0)
                .radius(7.0)
                .cursor(Cursor::Pointer)
                .fill(if on { theme.selected_bg } else { theme.panel })
                .hover(theme.hover)
                .border(
                    1.0,
                    if on {
                        theme.accent
                    } else {
                        theme.border_subtle
                    },
                )
                .on_press(move |st: &mut AppState| pick(st, at))
                .child(text(*label).font(theme.small(cx.kit)).color(if on {
                    theme.accent
                } else {
                    theme.ink_secondary
                })),
        );
    }
    chips
}

/// A slider with its value beside it. It applies while it is dragged and is written when it
/// is let go of.
#[allow(clippy::too_many_arguments)]
pub(crate) fn slider(
    cx: &Cx<'_>,
    id: SettingId,
    key: &str,
    title: &str,
    value: f32,
    range: std::ops::RangeInclusive<f32>,
    step: f32,
    shown: String,
    set: fn(&mut AppConfig, f32),
) -> (El, f32) {
    let slider = Slider::new(key, value)
        .label(title)
        .hide_label()
        .range(range)
        .step(step)
        .width(150.0)
        .on_change(move |st: &mut AppState, value, done| {
            st.slide_setting(id, done, |c| set(c, value));
        })
        .build(cx.kit);
    let font = cx.theme.mono(cx.kit);
    let room = rune::text::advance("9999 lines", font).max(rune::text::advance(&shown, font));
    (
        row().gap(12.0).center_y().child(slider).child(
            text(shown)
                .key(format!("{key}-value"))
                .min_w(room)
                .font(font)
                .color(cx.theme.ink),
        ),
        150.0 + 12.0 + room,
    )
}

/// A row that is a switch.
pub(crate) fn switch_row<'a>(
    id: SettingId,
    key: &'static str,
    title: &'static str,
    about: &'static str,
    words: &str,
    on: fn(&AppConfig) -> bool,
    set: fn(&mut AppConfig, bool),
) -> Row<'a> {
    Row::setting(id, title, format!("{words} {about}"), move |cx| {
        switch_line(cx, id, key, title, about, on(cx.config()), set).draw(cx)
    })
}

/// The field of a setting that is typed. `Enter` applies the text; [`text_field`] also does
/// when the field is left.
pub(crate) fn text_input(
    cx: &Cx<'_>,
    id: SettingId,
    key: &str,
    label: &str,
    placeholder: &str,
    width: Option<f32>,
) -> El {
    let empty = rune::TextEdit::default();
    let edit =
        cx.s.settings
            .texts
            .get(&id)
            .map_or(&empty, |field| &field.edit);
    TextInput::new(edit)
        .label(label)
        .placeholder(placeholder)
        .width(width)
        .invalid(cx.s.settings.problems.contains_key(&id.into()))
        .on_edit(move |st: &mut AppState| &mut st.settings.texts.entry(id).or_default().edit)
        .on_change(move |st: &mut AppState, _| st.setting_text_edited(id))
        .on_submit(move |st: &mut AppState, _| {
            st.commit_setting_text(id);
        })
        .build(cx.kit)
        .key(format!("{key}-input"))
}

/// A text field that applies what is typed on `Enter` and when it is left.
pub(crate) fn text_field(
    cx: &Cx<'_>,
    id: SettingId,
    key: &str,
    label: &str,
    placeholder: &str,
    width: Option<f32>,
) -> El {
    let input = text_input(cx, id, key, label, placeholder, width);
    let holder = col()
        .min_w(0.0)
        .on_focus_within_change(move |st: &mut AppState, within, _: &mut Tx| {
            if !within {
                st.commit_setting_text(id);
            }
        })
        .child(input);
    match width {
        Some(_) => holder,
        None => holder.w_full(),
    }
}

/// How a reference to a key resolves, beside its field.
pub(crate) fn secret_badge(status: SecretStatus, cx: &Cx<'_>) -> El {
    let theme = cx.theme;
    let color = match status {
        SecretStatus::Resolved => theme.good,
        SecretStatus::Invalid => theme.crit,
        SecretStatus::Unset | SecretStatus::Missing => theme.muted,
    };
    text(status.badge()).font(theme.small(cx.kit)).color(color)
}

/// What the last action on the row `of` did, with **Undo** when it took something away.
pub(crate) fn list_notice(
    cx: &Cx<'_>,
    of: impl Into<RowRef>,
    key: &str,
    notice: Option<(&str, bool)>,
) -> Option<El> {
    if let Some(undo) = cx.s.undo_of(&of.into()) {
        return Some(
            row()
                .w_full()
                .gap(10.0)
                .center_y()
                .child(
                    note_el(key, &undo.said, Tone::Good, cx)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(button(
                    UNDO_KEY,
                    "Undo",
                    cx,
                    |st: &mut AppState, tx: &mut Tx| {
                        if let Some(next) = st.undo_setting_removal() {
                            tx.focus_when_shown(next, false);
                        }
                    },
                )),
        );
    }
    let (said, is_error) = notice?;
    let tone = if is_error { Tone::Problem } else { Tone::Good };
    Some(note_el(key, said, tone, cx).role("status"))
}

/// A card in the rows: something is being added or edited in it.
pub(crate) fn card(key: &str, label: &str, cx: &Cx<'_>) -> El {
    col()
        .key(key.to_string())
        .role("group")
        .label(label)
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .padding(14.0)
        .gap(10.0)
        .radius(9.0)
        .fill(cx.theme.panel)
        .border(1.0, cx.theme.border)
}

/// A field of such a card, with its name above it.
pub(crate) fn card_field(name: &str, control: El, cx: &Cx<'_>) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(
            text(name)
                .font(cx.theme.small(cx.kit))
                .color(cx.theme.ink_secondary),
        )
        .child(control)
}

/// The last line of such a card: what is wrong with it, then **Cancel** and what it is for.
pub(crate) fn card_actions(
    cx: &Cx<'_>,
    key: &str,
    message: Option<(String, Tone)>,
    submit: &str,
    cancel: fn(&mut AppState),
    act: fn(&mut AppState),
) -> El {
    let message = match message {
        Some((message, tone)) => note_el(&format!("{key}-message"), &message, tone, cx),
        None => el(),
    };
    row()
        .key(format!("{key}-actions"))
        .w_full()
        .gap(8.0)
        .center_y()
        .child(message.grow(1.0).min_w(0.0))
        .child(button(&format!("{key}-clear"), "Cancel", cx, cancel))
        .child(main_button(&format!("{key}-submit"), submit, cx, act))
}

/// Something a card is about, behind a hairline: the entries of a list setting.
pub(crate) fn entries(key: &str, rows: Vec<El>, cx: &Cx<'_>) -> El {
    let mut list = col().key(key.to_string()).w_full().min_w(0.0);
    for (at, line) in rows.into_iter().enumerate() {
        if at > 0 {
            list = list.child(hairline(cx));
        }
        list = list.child(line);
    }
    list
}

/// The line between two entries of a list.
pub(crate) fn hairline(look: &Look<'_>) -> El {
    el().w_full().h(1.0).fill(look.theme.border_subtle)
}

// ----- The page ------------------------------------------------------------------------------

/// Settings, as it covers what was on screen. `layer` gets the lists that are open over it.
pub(crate) fn render_settings(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    system_dark: bool,
    system_reduced_motion: bool,
    layer: &mut Vec<El>,
) -> El {
    let scale = theme.fonts.interface_scale.clamp(1.0, 1.35);
    let sections_width = (200.0 * scale).round();
    let window = s.frame.window_width.get();
    let page = if window > 0.0 { window } else { 1320.0 } - s.strip_width();
    let width = (page - sections_width - 2.0 * PAGE_PADDING).clamp(280.0, ROWS_MAX_WIDTH * scale);

    let config = s.shown_config();
    let defaults = ChangeTracker::default();
    let changes = defaults.changes(&config, &s.settings.providers);
    let cx = Cx {
        config: &config,
        s,
        look: Look { theme, kit },
        system_dark,
        system_reduced_motion,
        width,
        changes: &changes,
        defaults: &defaults,
        layer: RefCell::new(Vec::new()),
    };
    let page = col()
        .key(SETTINGS_PAGE_KEY)
        .role("group")
        .label("Settings")
        .focusable(true)
        .no_focus_ring()
        .on_key(crate::handle_key)
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(theme.bg)
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(sections(&cx, sections_width))
                .child(content(&cx)),
        );
    layer.append(&mut cx.layer.borrow_mut());
    page
}

fn sections(cx: &Cx<'_>, width: f32) -> El {
    let (s, theme, kit) = (cx.s, cx.theme, cx.kit);
    let filtering = s.settings.is_filtering();
    let query = s.settings.normalized_query();
    let modified_only = s.settings.modified_only;

    let search = TextInput::new(&s.settings.search_query)
        .label("Find a setting")
        .placeholder("Find a setting")
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.settings.search_query)
        .on_change(|st: &mut AppState, _| {
            st.settings.scroll_top = true;
            st.fonts_ui.picker_open = None;
        })
        .build(kit)
        .key(SETTINGS_SEARCH_INPUT_KEY);
    let mut search_row = row()
        .w_full()
        .gap(4.0)
        .center_y()
        // The first `Esc` clears what is typed and keeps the keyboard in the field.
        .on_key_preview(|st: &mut AppState, e: &KeyEvent, _: &mut Tx| {
            super::settings_search_key(st, e)
        })
        .child(col().grow(1.0).min_w(0.0).child(search));
    if !query.is_empty() {
        let clear = button("settings-search-clear", "×", cx, |st: &mut AppState| {
            st.settings.search_query.clear();
        })
        .label("Clear the search")
        .px(9.0);
        search_row = search_row.child(crate::theme::GuiTheme::beside_field(clear, kit));
    }

    let only = row()
        .key("settings-modified-only")
        .role("checkbox")
        .label("Changed only")
        .checked(modified_only)
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .w_full()
        .px(8.0)
        .py(4.0)
        .gap(7.0)
        .radius(6.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .fill(if modified_only {
            theme.selected_bg
        } else {
            theme.bar
        })
        .hover(theme.hover)
        .on_press(|st: &mut AppState| {
            st.settings.modified_only = !st.settings.modified_only;
            st.settings.scroll_top = true;
        })
        .child(
            text(if modified_only { "✓" } else { "○" })
                .font(theme.small(kit))
                .color(if modified_only {
                    theme.accent
                } else {
                    theme.muted
                }),
        )
        .child(
            text("Changed only")
                .font(theme.small(kit))
                .color(if modified_only {
                    theme.accent
                } else {
                    theme.ink_secondary
                }),
        );

    let mut list = col()
        .key(SECTIONS_KEY)
        .role("tablist")
        .label("Sections of Settings")
        // One Tab stop. The arrow keys go to the next page, like `j` and `k`.
        .focus_group()
        .focus_group_active(s.settings.section.key_id())
        .w_full()
        .gap(2.0);
    for section in SettingsSection::ALL {
        let here = !filtering && s.settings.section == section;
        let shown = if filtering {
            count(&cx.shown(section, &query))
        } else {
            cx.changes.counts(section.changes_section()).changed()
        };
        let dimmed = filtering && shown == 0;
        let hint = section_hint(s, section).filter(|_| !filtering);
        let mut spoken = section.label().to_string();
        if let Some(hint) = hint {
            spoken = format!("{spoken}, {hint}");
        }
        if shown > 0 {
            let counted = if filtering { "found" } else { "changed" };
            spoken = format!("{spoken}, {shown} {counted}");
        }
        let mut item = row()
            .key(section.key_id())
            .role("tab")
            .label(spoken)
            .a11y_selected(here)
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .focus_ring(1.0, 0.0, theme.border_focus)
            .w_full()
            .px(8.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .fill(if here { theme.selected_bg } else { theme.bar })
            .hover(theme.hover)
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut AppState| st.show_settings_section(section))
            .child(
                text(section.label())
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0)
                    .font(if here {
                        theme.ui_semibold(kit)
                    } else {
                        theme.ui(kit)
                    })
                    .color(if dimmed { theme.muted } else { theme.ink }),
            );
        if let Some(hint) = hint {
            item = item.child(
                text(hint)
                    .truncate()
                    .font(theme.small(kit))
                    .color(theme.muted),
            );
        }
        if shown > 0 {
            item = item.child(
                row()
                    .px(6.0)
                    .radius(8.0)
                    .fill(if here { theme.bg } else { theme.panel })
                    .child(
                        text(shown.to_string())
                            .key(format!("{}-badge", section.key_id()))
                            .font(theme.small(kit))
                            .color(theme.ink_secondary),
                    ),
            );
        }
        list = list.child(item);
    }

    kit.scroll_bar(
        col()
            .key("settings-sidebar")
            .w(width)
            .h_full()
            .fill(theme.bar)
            .border_sides([0.0, 1.0, 0.0, 0.0], theme.border)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .w_full()
                    .padding(10.0)
                    .gap(8.0)
                    .child(search_row)
                    .child(only)
                    .child(list),
            ),
    )
}

/// What a section's name has beside it: a release that waits.
fn section_hint(s: &AppState, section: SettingsSection) -> Option<&'static str> {
    use glintdiff_core::updates::UpdateStatus;
    match section {
        SettingsSection::General => matches!(
            s.updates.status,
            UpdateStatus::Available(_) | UpdateStatus::ReadyToRestart { .. }
        )
        .then_some("Update"),
        _ => None,
    }
}

fn content(cx: &Cx<'_>) -> El {
    let (s, kit) = (cx.s, cx.kit);
    let mut body = col()
        .key("settings-section-body")
        .w(cx.width)
        .min_w(0.0)
        .pt(20.0)
        .pb(40.0)
        .gap(20.0);
    if let Some(problem) = &s.settings.unreadable {
        body = body.child(file_problem(problem, cx));
    }
    if !s.settings.failed.is_empty() {
        body = body.child(not_saved_line(s.settings.failed.len(), cx));
    }
    body = if s.settings.is_filtering() {
        found(body, cx)
    } else {
        let section = s.settings.section;
        let changed = cx.changes.counts(section.changes_section()).changed();
        body = body.child(heading(section.label().to_string(), changed, cx));
        for group in groups(cx, section) {
            body = body.child(draw_group(group, cx));
        }
        body
    };
    let into = s.settings.content_scroll.clone();
    kit.scroll_bar(
        col()
            .key(SETTINGS_CONTENT_KEY)
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .scroll(ScrollSpec::default())
            .on_scroll_offset(move |pos| into.set(pos))
            // `Esc` leaves a field, which applies it, before it leaves Settings. The page has
            // the keyboard then.
            .on_key_preview(|_: &mut AppState, e: &KeyEvent, tx: &mut Tx| {
                let leaves = e.key == Key::Escape && tx.text_focused();
                if leaves {
                    tx.focus(SETTINGS_PAGE_KEY, false);
                }
                leaves
            })
            .child(row().w_full().px(PAGE_PADDING).child(body)),
    )
}

/// The page's name, how much of it differs from the default, and **Reset these**.
fn heading(title: String, changed: usize, cx: &Cx<'_>) -> El {
    let (theme, kit) = (cx.theme, cx.kit);
    let size = (theme.fonts.ui.size * 1.6).round();
    let mut head = col().w_full().gap(5.0).child(
        text(title)
            .key("settings-heading")
            .role("heading")
            .wrap_anywhere()
            .font(TextStyle {
                size,
                line_height: (size * 1.25).round(),
                ..theme.ui_semibold(kit)
            })
            .color(theme.ink),
    );
    if changed > 0 {
        head = head.child(
            row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(
                    text(format!("{changed} changed from the default"))
                        .key("settings-summary")
                        .font(theme.ui(kit))
                        .color(theme.muted),
                )
                .child(button(
                    "settings-reset-section-btn",
                    "Reset these",
                    cx,
                    |st: &mut AppState| st.ask_reset_section(),
                )),
        );
    }
    head
}

fn draw_group<'a>(group: Group<'a>, cx: &Cx<'a>) -> El {
    let (theme, kit) = (cx.theme, cx.kit);
    let mut out = col().w_full().min_w(0.0);
    if !group.title.is_empty() {
        out = out.child(
            text(group.title)
                .w_full()
                .wrap_anywhere()
                .pb(2.0)
                .font(theme.ui_semibold(kit))
                .color(theme.muted),
        );
    }
    let last = group.rows.len().saturating_sub(1);
    for (at, line) in group.rows.into_iter().enumerate() {
        out = out.child((line.draw)(cx));
        if at < last {
            out = out.child(
                el().key(format!("settings-line-{at}"))
                    .w_full()
                    .h(1.0)
                    .fill(theme.border_subtle),
            );
        }
    }
    out
}

/// The rows of every section that pass the search, each section's under its name.
fn found(mut body: El, cx: &Cx<'_>) -> El {
    let (s, theme, kit) = (cx.s, cx.theme, cx.kit);
    let query = s.settings.normalized_query();
    let typed = s.settings.search_query.text.trim();
    let shown: Vec<(SettingsSection, Vec<Group<'_>>)> = SettingsSection::ALL
        .into_iter()
        .map(|section| (section, cx.shown(section, &query)))
        .filter(|(_, groups)| !groups.is_empty())
        .collect();
    let title = if typed.is_empty() && s.settings.lists_unsaved() {
        "Settings that are not saved".to_string()
    } else if typed.is_empty() {
        "Changed settings".to_string()
    } else {
        format!("Settings with “{typed}”")
    };
    body = body.child(heading(title, 0, cx));
    if shown.is_empty() {
        let (title, advice) = if typed.is_empty() && s.settings.lists_unsaved() {
            (
                "Every setting that is not saved is at its default.".to_string(),
                "Turn off “Changed only” to see them.",
            )
        } else if typed.is_empty() {
            (
                "Every setting is at its default.".to_string(),
                "Turn off “Changed only” to see them all.",
            )
        } else {
            (
                format!("No setting matches “{typed}”."),
                "Try theme, font, motion, whitespace, context, editor, label, jira, mcp, pattern \
                 or changed.",
            )
        };
        return body.child(
            col()
                .key("settings-search-empty")
                .w_full()
                .gap(8.0)
                .items_start()
                .child(
                    text(title)
                        .wrap_anywhere()
                        .font(theme.ui(kit))
                        .color(theme.ink),
                )
                .child(
                    text(advice)
                        .wrap_anywhere()
                        .font(theme.small(kit))
                        .color(theme.muted),
                )
                .child(button(
                    "settings-clear-search-empty",
                    "Show all settings",
                    cx,
                    |st: &mut AppState| st.clear_settings_filter(),
                )),
        );
    }
    for (section, groups) in shown {
        let mut part = col().w_full().gap(12.0).child(
            row().child(
                row()
                    .key(format!("{}-found", section.key_id()))
                    .role("link")
                    .focusable(true)
                    .keyboard_focus_only()
                    .press_on_return()
                    .label(format!("{}, the whole page", section.label()))
                    .cursor(Cursor::Pointer)
                    .on_press(move |st: &mut AppState| st.show_settings_section(section))
                    .child(
                        text(section.label())
                            .font(theme.ui_semibold(kit))
                            .color(theme.accent),
                    ),
            ),
        );
        for group in groups {
            part = part.child(draw_group(group, cx));
        }
        body = body.child(part);
    }
    body
}

/// How many settings are not saved, on every page, with the way to them.
fn not_saved_line(count: usize, cx: &Cx<'_>) -> El {
    let said = match count {
        1 => "1 setting is not saved.".to_string(),
        _ => format!("{count} settings are not saved."),
    };
    let listed = cx.s.settings.lists_unsaved();
    let way = if listed {
        button(
            "settings-not-saved-back",
            "Show all settings",
            cx,
            |st: &mut AppState, tx: &mut Tx| {
                st.clear_settings_filter();
                tx.focus(SETTINGS_PAGE_KEY, false);
            },
        )
    } else {
        button(
            "settings-not-saved-show",
            "Show them",
            cx,
            |st: &mut AppState, tx: &mut Tx| {
                st.show_unsaved_settings();
                tx.focus(SETTINGS_PAGE_KEY, false);
            },
        )
        .label("Show them: the settings that are not saved")
    };
    let again = button(
        "settings-not-saved-try-again",
        "Try again",
        cx,
        |st: &mut AppState, tx: &mut Tx| {
            st.try_settings_again(None);
            if st.settings.failed.is_empty() {
                tx.focus(SETTINGS_PAGE_KEY, false);
            }
        },
    )
    .label("Try again to save all of them");
    row()
        .key(NOT_SAVED_KEY)
        .role("status")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .radius(8.0)
        .border(1.0, cx.theme.crit)
        .child(
            text(format!("✗ {said}"))
                .key(format!("{NOT_SAVED_KEY}-text"))
                .min_w(0.0)
                .grow(1.0)
                .font(cx.theme.ui(cx.kit))
                .color(cx.theme.crit),
        )
        .child(way)
        .child(again)
}

/// What is wrong with the settings file, and what that means for a change.
fn file_problem(problem: &str, cx: &Cx<'_>) -> El {
    let (theme, kit) = (cx.theme, cx.kit);
    let mut sentence = problem.to_string();
    if !sentence.ends_with('.') {
        sentence.push('.');
    }
    col()
        .key(FILE_PROBLEM_KEY)
        .role("alert")
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .items_start()
        .radius(8.0)
        .border(1.0, theme.crit)
        .child(
            text("The settings file cannot be read")
                .font(theme.ui_semibold(kit))
                .color(theme.crit),
        )
        .child(
            text(format!(
                "{sentence} What you change here applies, and lasts until GlintDiff is closed."
            ))
            .w_full()
            .wrap_anywhere()
            .font(theme.small(kit))
            .color(theme.ink_secondary),
        )
        .child(button(
            "settings-file-retry",
            "Read it again",
            cx,
            |st: &mut AppState| st.read_settings_file(),
        ))
}

// ----- Reset these ---------------------------------------------------------------------------

/// What the page calls each of `rows`, for the question. Where the page has two rows of that
/// name, the name of their group comes first.
fn row_names(cx: &Cx<'_>, section: SettingsSection, rows: &[RowRef]) -> Vec<String> {
    let groups = groups(cx, section);
    let titled: Vec<(&RowRef, &str, &str)> = groups
        .iter()
        .flat_map(|group| {
            group.rows.iter().filter_map(|row| match &row.kind {
                RowKind::Setting(of) => Some((of, group.title.as_str(), row.title.as_str())),
                _ => None,
            })
        })
        .collect();
    rows.iter()
        .map(|row| {
            let found = titled.iter().find(|(of, ..)| *of == row);
            match (found, row) {
                (Some((_, group, title)), _) => {
                    let same = titled.iter().filter(|(_, _, other)| other == title);
                    if same.count() > 1 && !group.is_empty() {
                        format!("{group}: {title}")
                    } else {
                        (*title).to_string()
                    }
                }
                (None, row) => row_name(row),
            }
        })
        .collect()
}

/// What is not saved, a line for each page with what the page calls it, for the question before
/// a quit.
pub(crate) fn unsaved_names(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Vec<String> {
    let defaults = ChangeTracker::default();
    let config = s.shown_config();
    let changes = defaults.changes(&config, &s.settings.providers);
    let cx = Cx {
        config: &config,
        s,
        look: Look { theme, kit },
        system_dark: false,
        system_reduced_motion: false,
        width: 0.0,
        changes: &changes,
        defaults: &defaults,
        layer: RefCell::new(Vec::new()),
    };
    let mut lines = Vec::new();
    for section in SettingsSection::ALL {
        let rows = s.settings.failed.keys();
        let rows: Vec<RowRef> = rows
            .filter(|row| section_of(row) == section.changes_section())
            .cloned()
            .collect();
        if !rows.is_empty() {
            let names = row_names(&cx, section, &rows).join(", ");
            lines.push(format!("Settings, {}: {names}", section.label()));
        }
    }
    lines
}

/// The question **Reset these** asks, with what it is about.
pub(crate) fn mount_reset_question(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    overlays: &mut Vec<El>,
) {
    let Some(section) = s.settings.reset_question.filter(|_| s.settings.open) else {
        return;
    };
    let rows = s.changed_rows(section);
    let defaults = ChangeTracker::default();
    let config = s.shown_config();
    let changes = defaults.changes(&config, &s.settings.providers);
    let cx = Cx {
        config: &config,
        s,
        look: Look { theme, kit },
        system_dark: false,
        system_reduced_motion: false,
        width: 0.0,
        changes: &changes,
        defaults: &defaults,
        layer: RefCell::new(Vec::new()),
    };
    let mut names = col().w_full().gap(3.0);
    let named = row_names(&cx, section, &rows);
    for (at, name) in named.into_iter().take(NAMED_IN_QUESTION).enumerate() {
        names = names.child(
            text(name)
                .key(format!("settings-reset-name-{at}"))
                .w_full()
                .truncate()
                .font(theme.ui(kit))
                .color(theme.ink_secondary),
        );
    }
    if rows.len() > NAMED_IN_QUESTION {
        names = names.child(
            text(format!("and {} more", rows.len() - NAMED_IN_QUESTION))
                .font(theme.small(kit))
                .color(theme.muted),
        );
    }
    let title = format!("Reset {} to the defaults?", section.label());
    let dialog = col()
        .key(RESET_DIALOG_KEY)
        .role("dialog")
        .label(title.clone())
        .w(440.0)
        .padding(18.0)
        .gap(12.0)
        .radius(11.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .child(
            text(title)
                .wrap_anywhere()
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(names)
        .child(
            text(match section {
                SettingsSection::Patterns => RESET_NOTE_OF_PATTERNS,
                _ => RESET_NOTE,
            })
            .key("settings-reset-note")
            .wrap_anywhere()
            .font(theme.small(kit))
            .color(theme.muted),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(el().grow(1.0))
                .child(button(
                    "settings-reset-keep",
                    "Keep them",
                    &cx,
                    |st: &mut AppState| st.cancel_reset_section(),
                ))
                .child(main_button(
                    "settings-reset-confirm",
                    "Reset these",
                    &cx,
                    |st: &mut AppState| st.confirm_reset_section(),
                )),
        );
    overlays.push(crate::dialog_ui::scrim("settings-reset-scrim", theme));
    overlays.push(
        col()
            .key("settings-reset-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .center()
            .child(crate::dialog_ui::modal(
                dialog,
                RESET_DIALOG_KEY,
                AppState::cancel_reset_section,
            )),
    );
}

/// Keeps the keyboard on an entry of a list that was moved from place `at` by `delta`: on the
/// same button of its new place, or on the other one where that is the end of the list.
pub(crate) fn follow_moved(
    tx: &mut Tx,
    key: impl Fn(usize) -> String,
    at: usize,
    delta: isize,
    last: usize,
) {
    let way = |up: bool| if up { "up" } else { "down" };
    let up = delta < 0;
    if !tx.focus_within(&format!("{}-{}", key(at), way(up))) {
        return;
    }
    let to = at.saturating_add_signed(delta).min(last);
    let up = (up && to > 0) || to == last;
    tx.focus_when_shown(format!("{}-{}", key(to), way(up)), true);
}

/// The pictograms of the buttons at the end of a row.
pub(crate) static UP: Icon = outline_icon!(
    "glintdiff-settings-up",
    r#"<path d="M8 13V3.5"/><path d="M4 7.25L8 3.25L12 7.25"/>"#
);
pub(crate) static DOWN: Icon = outline_icon!(
    "glintdiff-settings-down",
    r#"<path d="M8 3V12.5"/><path d="M4 8.75L8 12.75L12 8.75"/>"#
);
pub(crate) static EDIT: Icon = outline_icon!(
    "glintdiff-settings-edit",
    r#"<path d="M3 13L3.6 10.2L10.7 3.1A1.1 1.1 0 0 1 12.3 3.1L12.9 3.7A1.1 1.1 0 0 1 12.9 5.3L5.8 12.4Z"/><path d="M9.5 4.3L11.7 6.5"/>"#
);
pub(crate) static REMOVE: Icon = outline_icon!(
    "glintdiff-settings-remove",
    r#"<path d="M3 4.5H13"/><path d="M6.25 4.5V2.75H9.75V4.5"/><path d="M4.25 4.5L4.9 13.25H11.1L11.75 4.5"/><path d="M6.9 7V10.75"/><path d="M9.1 7V10.75"/>"#
);

/// A pictogram button at the end of a row: up, down, edit, remove.
pub(crate) fn icon_button<M>(
    key: String,
    label: String,
    glyph: &'static Icon,
    cx: &Look<'_>,
    on_press: impl rune::IntoPressHandler<M>,
) -> El {
    row()
        .key(key)
        .role("button")
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .label(label.clone())
        .help(label)
        .padding(5.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .hover(cx.theme.hover)
        .on_press(on_press)
        .child(
            icon(glyph, cx.theme.fonts.ui.line_height * 0.8)
                .color(cx.theme.ink_secondary)
                .a11y_hidden(),
        )
}
