//! Comment labels: the built-in ones, which are fixed, and the reviewer's own, added and edited
//! where they are listed.
//!
//! Rows, messages and what an action may change come from
//! `glintdiff_core::comment_label_settings`, shared with the terminal UI. The labels are
//! `[comments] labels`, one setting: every action changes it at once.

use glintdiff_core::comment_label_settings::{
    ABOUT, ADD_LABEL, BUILT_IN, CUSTOM_HEADING, EMPTY, ICON_CHOICE_LABELS, ICON_CHOICES, LabelForm,
    LabelRow, LabelRowId, LabelRowKind, SEARCH_TERMS, SYSTEM_HEADING, blocking_label, icon_label,
    rows,
};
use glintdiff_core::comment_labels::{CustomLabel, LabelSet, display_name, label_name_problem};
use glintdiff_core::config::CommentsConfig;
use glintdiff_core::settings_changes::SettingId;
use rune::{El, Tx, col, row, text};
use rune_kit::{Switch, TextInput};

use super::page::{
    Cx, DOWN, EDIT, Group, Line, REMOVE, Row, Tone, UP, about, button, card, card_actions,
    card_field, chips, entries, follow_moved, icon_button, list_notice, note_el,
};
use super::text_edit_from;
use crate::AppState;
use crate::views::{tag_color, tag_icon};

/// Key of the text input of the name of the label in the card.
pub const LABEL_NAME_INPUT_KEY: &str = "settings-label-name-input";
/// Key of the button that opens the card.
pub(crate) const ADD_LABEL_KEY: &str = "settings-label-add";

impl AppState {
    /// Does `act` on the configured labels and applies what it changed.
    fn change_labels(
        &mut self,
        act: impl FnOnce(&mut LabelForm, &mut CommentsConfig) -> bool,
    ) -> bool {
        let mut comments = self.app_config.comments.clone();
        let done = act(&mut self.settings.labels, &mut comments);
        if done && comments != self.app_config.comments {
            return self.change_setting(SettingId::CommentLabels, |c| c.comments = comments);
        }
        done
    }

    /// Add label: the card, below the labels.
    pub fn add_comment_label(&mut self) {
        self.settings.labels.begin_add();
        self.settings.labels.notice = None;
        self.settings.label_name.clear();
        self.settings.label_card = true;
        self.settings.undo = None;
        self.pending_focus = Some(LABEL_NAME_INPUT_KEY);
    }

    /// Edit on a custom label: the card, in the place of its row.
    pub fn edit_comment_label(&mut self, id: LabelRowId) {
        let entries = &self.app_config.comments.labels;
        if self.settings.labels.begin_edit(entries, id) {
            self.settings.labels.notice = None;
            self.settings.label_name = text_edit_from(Some(&self.settings.labels.draft.name));
            self.settings.label_card = true;
            self.settings.undo = None;
            self.pending_focus = Some(LABEL_NAME_INPUT_KEY);
        }
    }

    /// The name was typed into.
    pub fn comment_label_name_changed(&mut self) {
        self.settings.labels.draft.name = self.settings.label_name.text.clone();
        // What was said about the name before is not about this one.
        self.settings.labels.notice = None;
    }

    /// Cancel on the card: what is in it goes, and the labels stay.
    pub fn close_label_card(&mut self) {
        self.settings.labels.clear_draft();
        self.settings.label_name.clear();
        if std::mem::take(&mut self.settings.label_card) {
            self.pending_focus = Some(ADD_LABEL_KEY);
        }
    }

    /// Add Label / Update Label: applied, or the card says why not.
    pub fn submit_comment_label(&mut self) {
        self.comment_label_name_changed();
        if self.change_labels(|form, comments| form.submit(&mut comments.labels)) {
            self.close_label_card();
        }
    }

    /// Remove on a label. It can be undone.
    pub fn remove_comment_label(&mut self, id: LabelRowId) {
        self.with_undo(
            &SettingId::CommentLabels.into(),
            |s| said(&s.settings.labels),
            |s| {
                s.change_labels(|form, comments| form.remove(&mut comments.labels, id));
            },
        );
    }

    /// Up / down on a label: moves it among the custom labels.
    pub fn move_comment_label(&mut self, id: LabelRowId, delta: isize) {
        self.change_labels(|form, comments| form.move_by(&mut comments.labels, id, delta));
    }

    /// The blocking switch of a custom label.
    pub fn set_comment_label_blocking(&mut self, id: LabelRowId, blocking: bool) {
        self.change_labels(|form, comments| form.set_blocking(&mut comments.labels, id, blocking));
    }
}

fn said(form: &LabelForm) -> String {
    form.notice
        .as_ref()
        .map_or_else(String::new, |notice| notice.text.clone())
}

/// What a row is found by.
fn words(label: &LabelRow) -> String {
    format!(
        "{SEARCH_TERMS} {} {} {}",
        label.name,
        icon_label(label.icon),
        blocking_label(label.blocking)
    )
}

pub(super) fn groups<'a>(cx: &Cx<'a>) -> Vec<Group<'a>> {
    let (built_in, custom): (Vec<_>, Vec<_>) = rows(&cx.config().comments.labels)
        .into_iter()
        .partition(LabelRow::is_system);
    let mut fixed = vec![Row::note(|cx| {
        about("settings-labels-note", &ABOUT.join(" "), cx)
    })];
    fixed.extend(built_in.into_iter().map(|label| {
        Row::extra(words(&label), move |cx: &Cx<'a>| {
            label_row(&label, None, cx)
        })
    }));
    let names: Vec<String> = custom.iter().map(words).collect();
    let own = Row::setting(
        SettingId::CommentLabels,
        CUSTOM_HEADING,
        format!("{SEARCH_TERMS} add new edit name {}", names.join(" ")),
        move |cx| own_labels(&custom, cx),
    );
    vec![Group::new("", vec![own]), Group::new(SYSTEM_HEADING, fixed)]
}

/// The reviewer's labels: one setting, with a line for each.
fn own_labels(custom: &[LabelRow], cx: &Cx<'_>) -> El {
    let form = &cx.s.settings.labels;
    let open = cx.s.settings.label_card;
    let edited = form.draft.editing.as_deref().filter(|_| open);
    let last = custom.len().saturating_sub(1);
    let mut lines: Vec<El> = Vec::new();
    let mut placed = false;
    for (at, label) in custom.iter().enumerate() {
        if edited == Some(label.name.as_str()) && label.can_edit() {
            placed = true;
            lines.push(label_card(cx));
        } else {
            lines.push(label_row(label, Some((at, last)), cx));
        }
    }
    if open && !placed {
        lines.push(label_card(cx));
    }
    let mut line = Line::new("settings-labels-list", CUSTOM_HEADING)
        .about("They follow the built-in ones, in this order.")
        .of(SettingId::CommentLabels)
        .control(
            button(ADD_LABEL_KEY, ADD_LABEL, cx, |st: &mut AppState| {
                st.add_comment_label()
            }),
            90.0,
        );
    let notice = form
        .notice
        .as_ref()
        // The card says itself what is wrong with it.
        .filter(|notice| !(open && notice.is_error))
        .map(|notice| (notice.text.as_str(), notice.is_error));
    if let Some(notice) = list_notice(
        cx,
        SettingId::CommentLabels,
        "settings-labels-notice",
        notice,
    ) {
        line = line.under(notice);
    }
    if lines.is_empty() {
        return line.note("empty", EMPTY, Tone::Quiet).draw(cx);
    }
    line.under(entries("settings-labels-custom", lines, cx))
        .draw(cx)
}

/// Element key of a label row.
fn row_key(row: &LabelRow) -> String {
    match row.id {
        LabelRowId::System(label) => format!("settings-label-{}", label.as_str()),
        LabelRowId::Entry(index) => format!("settings-label-entry-{index}"),
    }
}

/// How a comment with the label reads where it is published.
fn sent_as(labels: &LabelSet, name: &str, blocking: bool) -> String {
    let prefix = labels.prefix(name, blocking);
    let blocks = if blocking {
        "blocks unless a comment says otherwise"
    } else {
        "does not block unless a comment says otherwise"
    };
    if prefix.is_empty() {
        format!("Sent without a label, and {blocks}.")
    } else {
        format!("Sent as “{prefix} …”, and {blocks}.")
    }
}

/// One label: its icon and name in the label's own colour, what a comment with it is sent as,
/// and what reading its entry gave. `place` is where a label of the reviewer's is in its list.
fn label_row(label: &LabelRow, place: Option<(usize, usize)>, cx: &Cx<'_>) -> El {
    let (theme, kit) = (cx.theme, cx.kit);
    let key = row_key(label);
    let skipped = label.kind == LabelRowKind::Skipped;
    let color = if skipped {
        theme.muted
    } else {
        tag_color(&label.name, theme)
    };
    let font = theme.ui_semibold(kit);
    let about = if skipped {
        "Not used: see below.".to_string()
    } else {
        sent_as(&cx.s.comment_labels, &label.name, label.blocking)
    };
    let mut words = col().grow(1.0).min_w(0.0).gap(2.0).child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(tag_icon(label.icon, color, font.size))
            .child(
                text(label.display_name())
                    .key(format!("{key}-name"))
                    .truncate()
                    .min_w(0.0)
                    .font(font)
                    .color(color),
            ),
    );
    words = words.child(
        text(about)
            .key(format!("{key}-summary"))
            .wrap_anywhere()
            .font(theme.small(kit))
            .color(theme.muted),
    );
    for (i, warning) in label.warnings.iter().enumerate() {
        let tone = if skipped { Tone::Problem } else { Tone::Warn };
        words = words.child(note_el(&format!("{key}-warning-{i}"), warning, tone, cx));
    }
    let line = row()
        .key(key.clone())
        .w_full()
        .py(9.0)
        .gap(10.0)
        .center_y()
        .child(words);
    match place {
        Some((at, last)) => line.child(controls(label, &key, at, last, cx)),
        None => line.child(text(BUILT_IN).font(theme.small(kit)).color(theme.muted)),
    }
}

/// The controls of a label of the reviewer's: whether it blocks, its place, Edit and Remove. An
/// entry that is not used can only be moved or removed.
fn controls(label: &LabelRow, key: &str, at: usize, last: usize, cx: &Cx<'_>) -> El {
    let id = label.id;
    let name = label.display_name();
    let mut controls = row().gap(4.0).center_y();
    if label.can_edit() {
        let on = label.blocking;
        controls = controls
            .child(
                text("Blocks")
                    .font(cx.theme.small(cx.kit))
                    .color(cx.theme.muted)
                    .a11y_hidden(),
            )
            .child(
                Switch::new(on)
                    .label(format!("{name} blocks"))
                    .hide_label()
                    .on_toggle(move |st: &mut AppState| st.set_comment_label_blocking(id, !on))
                    .build(cx.kit)
                    .key(format!("{key}-blocking")),
            );
    }
    if at > 0 {
        controls = controls.child(icon_button(
            format!("{key}-up"),
            format!("Move {name} up"),
            &UP,
            cx,
            move |st: &mut AppState, tx: &mut Tx| {
                st.move_comment_label(id, -1);
                follow_moved(tx, |i| format!("settings-label-entry-{i}"), at, -1, last);
            },
        ));
    }
    if at < last {
        controls = controls.child(icon_button(
            format!("{key}-down"),
            format!("Move {name} down"),
            &DOWN,
            cx,
            move |st: &mut AppState, tx: &mut Tx| {
                st.move_comment_label(id, 1);
                follow_moved(tx, |i| format!("settings-label-entry-{i}"), at, 1, last);
            },
        ));
    }
    if label.can_edit() {
        controls = controls.child(icon_button(
            format!("{key}-edit"),
            format!("Edit {name}"),
            &EDIT,
            cx,
            move |st: &mut AppState| st.edit_comment_label(id),
        ));
    }
    controls.child(icon_button(
        format!("{key}-remove"),
        format!("Remove {name}"),
        &REMOVE,
        cx,
        move |st: &mut AppState| st.remove_comment_label(id),
    ))
}

/// The label being added or edited: its name, icon and whether it blocks, and what a comment
/// with it will look like.
fn label_card(cx: &Cx<'_>) -> El {
    let (theme, kit) = (cx.theme, cx.kit);
    let form = &cx.s.settings.labels;
    let problem = form
        .draft_problem(&cx.config().comments.labels)
        .or_else(|| {
            form.notice
                .as_ref()
                .filter(|notice| notice.is_error)
                .map(|notice| notice.text.clone())
        });
    let name = TextInput::new(&cx.s.settings.label_name)
        .label("Label name")
        .placeholder("praise")
        .width(Some(220.0))
        .invalid(problem.is_some())
        .on_edit(|st: &mut AppState| &mut st.settings.label_name)
        .on_change(|st: &mut AppState, _| {
            st.settings.labels.notice = None;
            st.comment_label_name_changed();
        })
        .on_submit(|st: &mut AppState, _| st.submit_comment_label())
        .build(kit)
        .key(LABEL_NAME_INPUT_KEY);
    let icons = chips(
        cx,
        "settings-label-icon",
        "Icon",
        &ICON_CHOICE_LABELS,
        form.draft.icon_index(),
        |st, at| {
            if let Some(icon) = ICON_CHOICES.get(at) {
                st.settings.labels.draft.icon = *icon;
            }
        },
    );
    let blocking = form.draft.blocking;
    let blocks = row()
        .gap(10.0)
        .center_y()
        .child(
            Switch::new(blocking)
                .label("Blocks by default")
                .hide_label()
                .on_toggle(move |st: &mut AppState| st.settings.labels.draft.blocking = !blocking)
                .build(kit)
                .key("settings-label-blocking"),
        )
        .child(
            text("Blocks by default")
                .font(theme.ui(kit))
                .color(theme.ink)
                .a11y_hidden(),
        );

    let typed = form.draft.name.trim();
    let preview = if typed.is_empty() || label_name_problem(typed).is_some() {
        text("What a comment with it looks like shows here.")
            .key("settings-label-preview")
            .wrap_anywhere()
            .font(theme.small(kit))
            .color(theme.muted)
    } else {
        let labels = LabelSet::with_custom([CustomLabel {
            name: typed.to_string(),
            icon: form.draft.icon,
            blocking,
        }]);
        let color = tag_color(typed, theme);
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(tag_icon(form.draft.icon, color, theme.fonts.ui.size))
            .child(
                text(display_name(typed))
                    .font(theme.ui_semibold(kit))
                    .color(color),
            )
            .child(
                text(sent_as(&labels, typed, blocking))
                    .key("settings-label-preview")
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap_anywhere()
                    .font(theme.small(kit))
                    .color(theme.ink_secondary),
            )
    };
    let title = form.draft_title();
    card("settings-label-card", &title, cx)
        .child(
            text(title.clone())
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(card_field(
            "Name: a lowercase word of letters, digits and “-”",
            name,
            cx,
        ))
        .child(card_field("Icon", icons, cx))
        .child(blocks)
        .child(preview)
        .child(card_actions(
            cx,
            "settings-label",
            problem.map(|problem| (problem, Tone::Problem)),
            form.submit_label(),
            AppState::close_label_card,
            AppState::submit_comment_label,
        ))
}
