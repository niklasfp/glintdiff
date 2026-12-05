//! Comment labels section of the desktop Settings dialog.
//!
//! Rows, messages and what an action may change come from
//! `glintdiff_core::comment_label_settings`, shared with the terminal UI. The labels are
//! `[comments] labels` of the Settings draft: every action here changes the draft, Save writes
//! it, Cancel drops it, and Revert / Reset put the whole list back. The built-in labels are
//! listed first and have no controls. Icons are the composer's; colours come from the theme.

use glintdiff_core::comment_label_settings::{
    ABOUT, CUSTOM_HEADING, EMPTY, ICON_CHOICE_LABELS, ICON_CHOICES, LabelRow, LabelRowId,
    LabelRowKind, SEARCH_TERMS, SYSTEM_HEADING, blocking_label, icon_label, rows,
};
use glintdiff_core::settings_changes::SettingId;
use rune::{El, Tx, col, el, row, text};
use rune_kit::{Kit, SegmentedControl, Switch, TextInput};

use super::{Marks, setting_row, setting_row_stacked, settings_group, small_btn, text_edit_from};
use crate::AppState;
use crate::theme::GuiTheme;
use crate::views::{tag_color, tag_icon};

/// Key of the text input of the draft label's name.
pub const LABEL_NAME_INPUT_KEY: &str = "settings-label-name-input";

impl AppState {
    /// Starts the section afresh when Settings opens: no draft and no notice.
    pub fn open_comment_labels(&mut self) {
        self.settings.labels = Default::default();
        self.settings.label_name = Default::default();
    }

    /// The name input of the draft changed.
    pub fn comment_label_name_changed(&mut self) {
        self.settings.labels.draft.name = self.settings.label_name.text.clone();
    }

    /// Add Label / Update Label: writes the draft into the Settings draft, or says why not.
    pub fn submit_comment_label(&mut self) {
        self.comment_label_name_changed();
        let settings = &mut self.settings;
        if settings.labels.submit(&mut settings.draft.comments.labels) {
            settings.label_name = Default::default();
        }
        self.revalidate_settings();
    }

    /// Edit on a custom label: loads it into the draft.
    pub fn edit_comment_label(&mut self, id: LabelRowId) {
        let settings = &mut self.settings;
        if settings
            .labels
            .begin_edit(&settings.draft.comments.labels, id)
        {
            settings.label_name = text_edit_from(Some(&settings.labels.draft.name));
        }
    }

    /// Clear / Cancel Edit: drops the draft. The labels do not change.
    pub fn clear_comment_label_draft(&mut self) {
        self.settings.labels.clear_draft();
        self.settings.label_name = Default::default();
    }

    /// Remove on a label. A built-in label is refused, with the reason in the section.
    pub fn remove_comment_label(&mut self, id: LabelRowId) {
        let settings = &mut self.settings;
        settings
            .labels
            .remove(&mut settings.draft.comments.labels, id);
        self.revalidate_settings();
    }

    /// ↑ / ↓ on a label: moves it among the custom labels.
    pub fn move_comment_label(&mut self, id: LabelRowId, delta: isize) {
        let settings = &mut self.settings;
        settings
            .labels
            .move_by(&mut settings.draft.comments.labels, id, delta);
        self.revalidate_settings();
    }

    /// The blocking switch of a custom label.
    pub fn set_comment_label_blocking(&mut self, id: LabelRowId, blocking: bool) {
        let settings = &mut self.settings;
        settings
            .labels
            .set_blocking(&mut settings.draft.comments.labels, id, blocking);
        self.revalidate_settings();
    }
}

/// Search text of a label row.
fn row_haystack(row: &LabelRow) -> String {
    format!(
        "{SEARCH_TERMS} {} {} {}",
        row.name,
        icon_label(row.icon),
        blocking_label(row.blocking)
    )
}

/// Search text of the add and edit form.
fn add_haystack() -> String {
    format!("{SEARCH_TERMS} add new edit name icon")
}

/// Search text of the custom labels as one setting.
fn custom_haystack(rows: &[LabelRow]) -> String {
    let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
    format!("{SEARCH_TERMS} {}", names.join(" "))
}

/// Number of rows of the section that pass the search: the built-in labels, the custom
/// labels as one setting, and the add form.
pub(crate) fn match_count(s: &AppState, marks: &Marks<'_>, query: &str) -> usize {
    let all = rows(&s.settings.draft.comments.labels);
    let system = all
        .iter()
        .filter(|row| row.is_system() && marks.shows_extra(query, &row_haystack(row)))
        .count();
    system
        + usize::from(marks.shows(SettingId::CommentLabels, query, &custom_haystack(&all)))
        + usize::from(marks.shows_extra(query, &add_haystack()))
}

/// Appends the section: what a label is and what the last action did with the built-in
/// labels, the custom labels with their controls and change mark, and the add and edit form.
pub(crate) fn append_labels_groups(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    query: &str,
    marks: &Marks<'_>,
    mut body: El,
) -> El {
    let all = rows(&s.settings.draft.comments.labels);
    let system: Vec<&LabelRow> = all
        .iter()
        .filter(|row| row.is_system() && marks.shows_extra(query, &row_haystack(row)))
        .collect();
    let show_custom = marks.shows(SettingId::CommentLabels, query, &custom_haystack(&all));
    let show_add = marks.shows_extra(query, &add_haystack());

    // 1. What a label is, what the last action did, and the built-in labels.
    if !system.is_empty() {
        let mut note = col()
            .key("settings-labels-note")
            .w_full()
            .px(14.0)
            .py(11.0)
            .gap(4.0)
            .child(
                text(ABOUT.join(" "))
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.muted),
            );
        if let Some(notice) = &s.settings.labels.notice {
            note = note.child(
                text(format!(
                    "{} {}",
                    if notice.is_error { "✗" } else { "✓" },
                    notice.text
                ))
                .key("settings-labels-notice")
                .wrap()
                .font(theme.small(kit))
                .color(if notice.is_error {
                    theme.crit
                } else {
                    theme.good
                }),
            );
        }
        let mut rows = vec![note];
        rows.extend(system.iter().map(|row| label_row(row, theme, kit)));
        body = body.child(settings_group(SYSTEM_HEADING, rows, theme, kit));
    }

    // 2. The custom labels: one setting, marked as a whole when it changed.
    if show_custom {
        let custom: Vec<&LabelRow> = all.iter().filter(|row| !row.is_system()).collect();
        let mut list = col().key("settings-labels-custom").w_full();
        if custom.is_empty() {
            list = list.child(
                row()
                    .key("settings-labels-empty")
                    .w_full()
                    .px(14.0)
                    .py(11.0)
                    .child(text(EMPTY).font(theme.small(kit)).color(theme.muted)),
            );
        }
        let last = custom.len().saturating_sub(1);
        for (position, label) in custom.iter().enumerate() {
            if position > 0 {
                list = list.child(el().w_full().h(1.0).fill(theme.border_subtle.alpha(0.7)));
            }
            list = list.child(
                label_row(label, theme, kit).child(controls(label, position, last, theme, kit)),
            );
        }
        let marked = marks.wrap(
            SettingId::CommentLabels,
            "settings-labels-list",
            theme,
            kit,
            list,
        );
        body = body.child(settings_group(CUSTOM_HEADING, vec![marked], theme, kit));
    }

    // 3. The label being added or edited.
    if show_add {
        body = body.child(settings_group(
            &s.settings.labels.draft_title(),
            draft_rows(s, theme, kit),
            theme,
            kit,
        ));
    }
    body
}

/// Element key of a label row.
fn row_key(row: &LabelRow) -> String {
    match row.id {
        LabelRowId::System(label) => format!("settings-label-{}", label.as_str()),
        LabelRowId::Entry(index) => format!("settings-label-entry-{index}"),
    }
}

/// One label: its icon and name in the label's theme colour, then what it is, and below the
/// warnings reading its entry gave. Controls are added by the caller.
fn label_row(label: &LabelRow, theme: &GuiTheme, kit: &Kit) -> El {
    let key = row_key(label);
    let skipped = label.kind == LabelRowKind::Skipped;
    let color = if skipped {
        theme.muted
    } else {
        tag_color(&label.name, theme)
    };
    let font = theme.ui_semibold(kit);
    let mut title = col().grow(1.0).min_w(0.0).gap(2.0).child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(tag_icon(label.icon, color, font.size))
            .child(
                text(label.display_name())
                    .key(format!("{key}-name"))
                    .truncate()
                    .font(font)
                    .color(color),
            )
            .child(
                text(label.summary())
                    .key(format!("{key}-summary"))
                    .truncate()
                    .font(theme.small(kit))
                    .color(theme.muted),
            ),
    );
    for (i, warning) in label.warnings.iter().enumerate() {
        title = title.child(
            text(format!("! {warning}"))
                .key(format!("{key}-warning-{i}"))
                .wrap()
                .font(theme.small(kit))
                .color(if skipped { theme.crit } else { theme.warn }),
        );
    }
    row()
        .key(key)
        .w_full()
        .px(14.0)
        .py(9.0)
        .gap(10.0)
        .center_y()
        .child(title)
}

/// The controls of a custom or skipped label: blocking (a custom label only), up, down, Edit
/// (a custom label only) and Remove.
fn controls(label: &LabelRow, position: usize, last: usize, theme: &GuiTheme, kit: &Kit) -> El {
    let key = row_key(label);
    let id = label.id;
    let mut controls = row().gap(6.0).center_y();
    if label.can_edit() {
        controls = controls
            .child(text("Blocks").font(theme.small(kit)).color(theme.muted))
            .child(
                Switch::new(label.blocking)
                    .label(format!("{} blocks", label.display_name()))
                    .hide_label()
                    .on_toggle(move |st: &mut AppState| {
                        let blocking = rows(&st.settings.draft.comments.labels)
                            .into_iter()
                            .find(|row| row.id == id)
                            .is_some_and(|row| row.blocking);
                        st.set_comment_label_blocking(id, !blocking);
                    })
                    .build(kit)
                    .key(format!("{key}-blocking")),
            );
    }
    if position > 0 {
        controls = controls.child(small_btn(
            format!("{key}-up"),
            "↑",
            theme,
            kit,
            move |st| st.move_comment_label(id, -1),
        ));
    }
    if position < last {
        controls = controls.child(small_btn(
            format!("{key}-down"),
            "↓",
            theme,
            kit,
            move |st| st.move_comment_label(id, 1),
        ));
    }
    if label.can_edit() {
        controls = controls.child(small_btn(
            format!("{key}-edit"),
            "Edit",
            theme,
            kit,
            move |st| st.edit_comment_label(id),
        ));
    }
    controls.child(small_btn(
        format!("{key}-remove"),
        "Remove",
        theme,
        kit,
        move |st| st.remove_comment_label(id),
    ))
}

/// The add and edit form: name, icon and blocking, then the action with what is wrong with the
/// name.
fn draft_rows(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Vec<El> {
    let form = &s.settings.labels;
    let entries = &s.settings.draft.comments.labels;

    let name_input = TextInput::new(&s.settings.label_name)
        .label("Label name")
        .placeholder("praise")
        .width(Some(220.0))
        .on_edit(|st: &mut AppState| &mut st.settings.label_name)
        .on_change(|st: &mut AppState, _| st.comment_label_name_changed())
        .on_submit(|st: &mut AppState, _| st.submit_comment_label())
        .build(kit)
        .key(LABEL_NAME_INPUT_KEY);

    let icon = SegmentedControl::new(&ICON_CHOICE_LABELS, Some(form.draft.icon_index()))
        .label("Icon")
        .fit()
        .on_pick(|st: &mut AppState, picked, _tx: &mut Tx| {
            if let Some(icon) = ICON_CHOICES.get(picked) {
                st.settings.labels.draft.icon = *icon;
            }
        })
        .build(kit);

    let blocking = Switch::new(form.draft.blocking)
        .label("Blocks by default")
        .hide_label()
        .on_toggle(|st: &mut AppState| {
            st.settings.labels.draft.blocking = !st.settings.labels.draft.blocking;
        })
        .build(kit);

    let message = match form.draft_problem(entries) {
        Some(problem) => text(problem).color(theme.crit),
        None => text("").color(theme.muted),
    }
    .key("settings-label-draft-message")
    .grow(1.0)
    .wrap()
    .font(theme.small(kit));

    let mut actions = row()
        .key("settings-label-actions")
        .w_full()
        .px(14.0)
        .py(11.0)
        .gap(8.0)
        .center_y()
        .child(small_btn(
            "settings-label-submit",
            form.submit_label(),
            theme,
            kit,
            |st| st.submit_comment_label(),
        ));
    if !form.draft.is_blank() || form.draft.editing.is_some() {
        actions = actions.child(small_btn(
            "settings-label-clear",
            if form.draft.editing.is_some() {
                "Cancel Edit"
            } else {
                "Clear"
            },
            theme,
            kit,
            |st| st.clear_comment_label_draft(),
        ));
    }
    actions = actions.child(message);

    vec![
        setting_row(
            "settings-label-name",
            "Name",
            "A lowercase word: a letter a-z, then letters, digits or '-'",
            name_input,
            theme,
            kit,
        ),
        setting_row_stacked(
            "settings-label-icon",
            "Icon",
            "Shown in the composer, on comment cards and in the Comments tab",
            icon,
            theme,
            kit,
        ),
        setting_row(
            "settings-label-blocking",
            "Blocks by default",
            "A comment with this label blocks unless it says (non-blocking)",
            blocking,
            theme,
            kit,
        ),
        actions,
    ]
}
