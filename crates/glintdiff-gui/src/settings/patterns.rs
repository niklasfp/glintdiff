//! Issue tracker patterns section of the desktop Settings dialog.
//!
//! Rows, labels, validation and messages come from `glintdiff_core::autolink_settings`, shared
//! with the terminal UI. The patterns live in the repository's review database, not in
//! `config.toml`, so nothing here goes through the Settings draft: every action writes to the
//! store at once and reads the review's links again. Save, Cancel and the reset actions leave
//! patterns alone.

use glintdiff_core::autolink_settings::{
    self, ABOUT, EMPTY, FetchPatterns, IMPORT_HINT, IMPORT_LABEL, IMPORTING, PatternChange,
    PatternFetch, PatternField, PatternForm, REFERENCE_KINDS, REMOVE_WARNING, SEARCH_TERMS,
    STORAGE_NOTE,
};
use glintdiff_core::providers::fetch_github_autolinks;
use rune::{El, TextEdit, Tx, col, row, text};
use rune_kit::{Kit, SegmentedControl, TextInput};

use super::{Marks, setting_row, settings_group, small_btn, text_edit_from};
use crate::AppState;
use crate::theme::GuiTheme;

/// State of the patterns section that is not part of the saved configuration.
pub struct PatternsUi {
    /// The stored patterns, the draft and what the last action did.
    pub form: PatternForm,
    /// Text input of the draft's key prefix.
    pub prefix: TextEdit,
    /// Text input of the draft's URL template.
    pub template: TextEdit,
    /// Prefix of the pattern whose removal waits for its second click. Removing is stored at
    /// once, so it is asked first.
    pub confirm_remove: Option<String>,
    /// The request of an import in progress, on its own thread.
    fetch: Option<PatternFetch>,
    /// Reads a GitHub repository's autolink references. Tests put a function here that makes
    /// no request.
    pub fetcher: FetchPatterns,
}

impl Default for PatternsUi {
    fn default() -> Self {
        Self {
            form: PatternForm::default(),
            prefix: TextEdit::default(),
            template: TextEdit::default(),
            confirm_remove: None,
            fetch: None,
            fetcher: fetch_github_autolinks,
        }
    }
}

impl PatternsUi {
    /// Shows the draft in the two text inputs, after it changed from outside them.
    fn sync_inputs(&mut self) {
        self.prefix = text_edit_from(Some(&self.form.draft.prefix));
        self.template = text_edit_from(Some(&self.form.draft.template));
    }
}

impl AppState {
    /// An import of issue tracker patterns is on its way, whether or not Settings is open.
    pub fn importing_patterns(&self) -> bool {
        self.patterns_ui.fetch.is_some()
    }

    /// Starts the section afresh when Settings opens: the stored patterns are read, and a
    /// draft or a question left from last time is dropped. An import that is still running
    /// stays marked as running.
    pub fn open_patterns(&mut self) {
        let importing = self.patterns_ui.fetch.is_some();
        self.patterns_ui.form = PatternForm::default();
        self.patterns_ui.form.importing = importing;
        self.patterns_ui.confirm_remove = None;
        self.patterns_ui.sync_inputs();
        self.reload_patterns();
    }

    /// Reads the stored patterns again: when the section is opened, because another process
    /// may have changed them. Reads the review database only.
    pub fn reload_patterns(&mut self) {
        if let Some(ws) = &self.workspace {
            self.patterns_ui.form.reload(&ws.store);
        }
    }

    /// A text input of the draft changed.
    pub fn pattern_inputs_changed(&mut self) {
        let ui = &mut self.patterns_ui;
        ui.form
            .draft
            .set_value(PatternField::Prefix, &ui.prefix.text);
        ui.form
            .draft
            .set_value(PatternField::Template, &ui.template.text);
    }

    /// Writes a change to the stored patterns, then reads the review's links and primary
    /// issue again, which come from them.
    fn apply_pattern_change(&mut self, change: &PatternChange) {
        let Some(ws) = &self.workspace else {
            return;
        };
        self.patterns_ui.confirm_remove = None;
        if self.patterns_ui.form.commit(&ws.store, change) {
            self.reload_review_links();
        }
        // A stored draft is cleared, and a removed pattern is put in the draft for undo.
        self.patterns_ui.sync_inputs();
    }

    fn reload_review_links(&mut self) {
        let Some(ws) = &self.workspace else {
            return;
        };
        match ws.load_cached_external_context() {
            Ok(external) => self.set_external(external),
            Err(e) => {
                self.patterns_ui.form.fail(format!(
                    "The pattern is stored, but the links were not read again: {e}"
                ));
            }
        }
    }

    /// Add Pattern / Update Pattern: stores the draft, or says why it is refused.
    pub fn submit_pattern(&mut self) {
        self.pattern_inputs_changed();
        match self.patterns_ui.form.submit() {
            Ok(change) => self.apply_pattern_change(&change),
            Err(reason) => self.patterns_ui.form.fail(reason),
        }
    }

    /// Edit on a stored pattern: loads it into the draft.
    pub fn edit_pattern(&mut self, prefix: &str) {
        self.patterns_ui.confirm_remove = None;
        if self.patterns_ui.form.begin_edit(prefix) {
            self.patterns_ui.form.notice = None;
            self.patterns_ui.sync_inputs();
        }
    }

    /// Clear / Cancel Edit: drops what was typed. Nothing stored changes.
    pub fn clear_pattern_draft(&mut self) {
        self.patterns_ui.form.clear_draft();
        self.patterns_ui.sync_inputs();
    }

    /// Makes a stored pattern numeric or alphanumeric.
    pub fn set_pattern_reference(&mut self, prefix: &str, alphanumeric: bool) {
        match self.patterns_ui.form.set_reference(prefix, alphanumeric) {
            Ok(change) => self.apply_pattern_change(&change),
            Err(reason) => self.patterns_ui.form.fail(reason),
        }
    }

    /// Remove on a stored pattern: asks first. Nothing is removed yet.
    pub fn ask_remove_pattern(&mut self, prefix: &str) {
        self.patterns_ui.confirm_remove = self
            .patterns_ui
            .form
            .row(prefix)
            .map(|row| row.link.key_prefix.clone());
    }

    /// Keep on the question: the pattern stays.
    pub fn keep_pattern(&mut self) {
        self.patterns_ui.confirm_remove = None;
    }

    /// Remove on the question: the removal is stored.
    pub fn confirm_remove_pattern(&mut self) {
        let Some(prefix) = self.patterns_ui.confirm_remove.take() else {
            return;
        };
        if let Some(change) = self.patterns_ui.form.remove(&prefix) {
            self.apply_pattern_change(&change);
        }
    }

    /// The Import button: starts copying the GitHub repository's autolink references. The
    /// request runs on its own thread; this is the only place it is started from.
    pub fn start_pattern_import(&mut self) {
        let Some(ws) = &self.workspace else {
            return;
        };
        if !self.patterns_ui.form.begin_import() {
            return;
        }
        match ws.autolink_import_remote() {
            Ok(remote) => {
                self.patterns_ui.fetch = Some(PatternFetch::start(
                    &remote,
                    &self.app_config,
                    self.patterns_ui.fetcher,
                ));
            }
            // No remote to ask: said at once, without a request.
            Err(e) => {
                let outcome = autolink_settings::store_imported(&ws.store, Err(e));
                self.patterns_ui.form.finish_import(outcome);
            }
        }
    }

    /// Picks up what the import read, stores it and reads the review's links again. Returns
    /// whether anything changed.
    pub fn poll_pattern_import(&mut self) -> bool {
        let Some(fetched) = self.patterns_ui.fetch.as_ref().and_then(|f| f.poll()) else {
            return false;
        };
        self.patterns_ui.fetch = None;
        let Some(ws) = &self.workspace else {
            self.patterns_ui.form.importing = false;
            return true;
        };
        let outcome = autolink_settings::store_imported(&ws.store, fetched);
        // Said on the status bar too: Settings may have been closed in the meantime.
        self.status_message = Some(match &outcome {
            Ok(report) => report.message.clone(),
            Err(message) => message.clone(),
        });
        let changed = self.patterns_ui.form.finish_import(outcome);
        self.patterns_ui.form.reload(&ws.store);
        if changed {
            self.reload_review_links();
        }
        true
    }
}

/// Number of rows of the section that pass the search: the stored patterns, the add form and
/// the import action. None of them is a setting with a change state, so "Modified only" shows
/// none.
pub(crate) fn match_count(s: &AppState, marks: &Marks<'_>, query: &str) -> usize {
    let form = &s.patterns_ui.form;
    let patterns = form
        .rows()
        .iter()
        .filter(|row| marks.shows_extra(query, &row_haystack(row)))
        .count();
    patterns
        + usize::from(marks.shows_extra(query, &add_haystack()))
        + usize::from(marks.shows_extra(query, &import_haystack()))
}

fn row_haystack(row: &autolink_settings::PatternRow) -> String {
    format!(
        "{SEARCH_TERMS} {} {} {}",
        row.link.key_prefix,
        row.link.url_template,
        row.reference_label()
    )
}

/// Search text of the add and edit form: the section's terms plus its own words.
fn add_haystack() -> String {
    format!("{SEARCH_TERMS} add new edit")
}

/// Search text of the import action.
fn import_haystack() -> String {
    format!("{SEARCH_TERMS} {IMPORT_LABEL} copy admin")
}

/// Appends the section: where patterns are stored and what the last action did, the stored
/// patterns, the add and edit form, and the import.
pub(crate) fn append_patterns_groups(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    query: &str,
    marks: &Marks<'_>,
    mut body: El,
) -> El {
    let ui = &s.patterns_ui;
    let form = &ui.form;
    let shown: Vec<(usize, &autolink_settings::PatternRow)> = form
        .rows()
        .iter()
        .enumerate()
        .filter(|(_, row)| marks.shows_extra(query, &row_haystack(row)))
        .collect();
    let show_add = marks.shows_extra(query, &add_haystack());
    let show_import = marks.shows_extra(query, &import_haystack());
    if shown.is_empty() && !show_add && !show_import {
        return body;
    }

    // 1. Where patterns live, and what the last action did.
    let mut note = col()
        .key("settings-patterns-note")
        .w_full()
        .px(14.0)
        .py(11.0)
        .gap(4.0)
        .child(
            text(STORAGE_NOTE.join(" "))
                .wrap()
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        )
        .child(
            text(ABOUT.join(" "))
                .wrap()
                .font(theme.small(kit))
                .color(theme.muted),
        );
    if let Some(notice) = &form.notice {
        note = note.child(
            text(format!(
                "{} {}",
                if notice.is_error { "✗" } else { "✓" },
                notice.text
            ))
            .key("settings-patterns-notice")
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

    // 2. The stored patterns.
    if form.rows().is_empty() {
        rows.push(
            row()
                .key("settings-patterns-empty")
                .w_full()
                .px(14.0)
                .py(11.0)
                .child(text(EMPTY).font(theme.small(kit)).color(theme.muted)),
        );
    }
    for (index, pattern) in shown {
        rows.push(pattern_row(s, index, pattern, theme, kit));
    }
    body = body.child(settings_group(
        autolink_settings::SECTION_LABEL,
        rows,
        theme,
        kit,
    ));

    // 3. The pattern being added or edited.
    if show_add {
        body = body.child(settings_group(
            &form.draft_title(),
            draft_rows(s, theme, kit),
            theme,
            kit,
        ));
    }

    // 4. Import.
    if show_import {
        let control = if form.importing {
            text(IMPORTING)
                .key("settings-patterns-importing")
                .font(theme.small(kit))
                .color(theme.accent)
        } else {
            small_btn("settings-patterns-import-btn", "Import", theme, kit, |st| {
                st.start_pattern_import()
            })
        };
        body = body.child(settings_group(
            "GitHub",
            vec![setting_row(
                "settings-patterns-import",
                IMPORT_LABEL,
                IMPORT_HINT,
                control,
                theme,
                kit,
            )],
            theme,
            kit,
        ));
    }

    body
}

/// One stored pattern: prefix, template and what it links (or why it is ignored), then the
/// kind of reference, Edit and Remove. A removal that was asked for shows its question below.
fn pattern_row(
    s: &AppState,
    index: usize,
    pattern: &autolink_settings::PatternRow,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let key = format!("settings-pattern-{index}");
    let prefix = pattern.link.key_prefix.clone();

    let detail = match (pattern.problem_line(), pattern.example()) {
        (Some(problem), _) => text(problem).color(theme.crit),
        (None, Some((reference, url))) => text(format!("{reference} → {url}")).color(theme.muted),
        (None, None) => text("").color(theme.muted),
    }
    .key(format!("{key}-detail"))
    .truncate()
    .font(theme.small(kit));

    let kind = {
        let prefix = prefix.clone();
        SegmentedControl::new(
            &REFERENCE_KINDS,
            Some(usize::from(pattern.link.is_alphanumeric)),
        )
        .label(format!("{prefix} reference"))
        .fit()
        .on_pick(move |st: &mut AppState, picked, _tx: &mut Tx| {
            st.set_pattern_reference(&prefix, picked == 1);
        })
        .build(kit)
    };
    let edit = {
        let prefix = prefix.clone();
        small_btn(format!("{key}-edit"), "Edit", theme, kit, move |st| {
            st.edit_pattern(&prefix)
        })
    };
    let remove = {
        let prefix = prefix.clone();
        small_btn(format!("{key}-remove"), "Remove…", theme, kit, move |st| {
            st.ask_remove_pattern(&prefix)
        })
    };

    // Prefix and controls share the first line; the template and what it links to (or why it
    // is ignored) get the full width below, where a long address has room.
    let line = col()
        .key(key.clone())
        .w_full()
        .px(14.0)
        .py(11.0)
        .gap(4.0)
        .child(
            row()
                .w_full()
                .gap(10.0)
                .center_y()
                .child(
                    text(prefix.clone())
                        .key(format!("{key}-prefix"))
                        .grow(1.0)
                        .truncate()
                        .font(theme.ui_semibold(kit))
                        .color(theme.ink),
                )
                .child(kind)
                .child(edit)
                .child(remove),
        )
        .child(
            text(pattern.link.url_template.clone())
                .key(format!("{key}-template"))
                .truncate()
                .font(theme.mono_small(kit))
                .color(theme.ink_secondary),
        )
        .child(detail);

    let asking = s
        .patterns_ui
        .confirm_remove
        .as_deref()
        .is_some_and(|asked| asked.eq_ignore_ascii_case(&prefix));
    let Some(question) = asking
        .then(|| s.patterns_ui.form.remove_question(&prefix))
        .flatten()
    else {
        return line;
    };

    // The answer sits at the leading edge, away from the Remove button that asked and from
    // Save: a second click in the same place answers nothing.
    let confirm = row()
        .key(format!("{key}-confirm"))
        .w_full()
        .px(14.0)
        .pb(11.0)
        .gap(8.0)
        .center_y()
        .child(small_btn(
            format!("{key}-confirm-remove"),
            "Remove Pattern",
            theme,
            kit,
            |st| st.confirm_remove_pattern(),
        ))
        .child(small_btn(
            format!("{key}-confirm-keep"),
            "Keep",
            theme,
            kit,
            |st| st.keep_pattern(),
        ))
        .child(
            text(format!("{question} {REMOVE_WARNING}"))
                .key(format!("{key}-confirm-text"))
                .grow(1.0)
                .wrap()
                .font(theme.small(kit))
                .color(theme.warn),
        );
    col().w_full().child(line).child(confirm)
}

/// The add and edit form: key prefix, URL template, kind of reference, then the action with
/// what is wrong with the draft, or which stored pattern it replaces.
fn draft_rows(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Vec<El> {
    let ui = &s.patterns_ui;
    let form = &ui.form;

    let prefix_info = PatternField::Prefix.info();
    let prefix_input = TextInput::new(&ui.prefix)
        .label(prefix_info.label)
        .placeholder(prefix_info.placeholder)
        .width(Some(220.0))
        .on_edit(|st: &mut AppState| &mut st.patterns_ui.prefix)
        .on_change(|st: &mut AppState, _| st.pattern_inputs_changed())
        .on_submit(|st: &mut AppState, _| st.submit_pattern())
        .build(kit);

    let template_info = PatternField::Template.info();
    let template_input = TextInput::new(&ui.template)
        .label(template_info.label)
        .placeholder(template_info.placeholder)
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.patterns_ui.template)
        .on_change(|st: &mut AppState, _| st.pattern_inputs_changed())
        .on_submit(|st: &mut AppState, _| st.submit_pattern())
        .build(kit);

    let reference_info = PatternField::Reference.info();
    let kind = SegmentedControl::new(&REFERENCE_KINDS, Some(usize::from(form.draft.alphanumeric)))
        .label(reference_info.label)
        .fit()
        .on_pick(|st: &mut AppState, picked, _tx: &mut Tx| {
            st.patterns_ui.form.draft.alphanumeric = picked == 1;
        })
        .build(kit);

    // What stands in the way of storing the draft, else what storing it replaces.
    let message = match (form.draft_problem(), form.draft_note()) {
        (Some(problem), _) => text(problem).color(theme.crit),
        (None, Some(note)) => text(note).color(theme.warn),
        (None, None) => text("").color(theme.muted),
    }
    .key("settings-pattern-draft-message")
    .grow(1.0)
    .wrap()
    .font(theme.small(kit));

    let mut actions = row()
        .key("settings-pattern-actions")
        .w_full()
        .px(14.0)
        .py(11.0)
        .gap(8.0)
        .center_y()
        .child(small_btn(
            "settings-pattern-submit",
            form.submit_label(),
            theme,
            kit,
            |st| st.submit_pattern(),
        ));
    if !form.draft.is_blank() || form.draft.editing.is_some() {
        actions = actions.child(small_btn(
            "settings-pattern-clear",
            if form.draft.editing.is_some() {
                "Cancel Edit"
            } else {
                "Clear"
            },
            theme,
            kit,
            |st| st.clear_pattern_draft(),
        ));
    }
    actions = actions.child(message);

    vec![
        setting_row(
            "settings-pattern-prefix",
            prefix_info.label,
            prefix_info.hint,
            prefix_input,
            theme,
            kit,
        ),
        col()
            .key("settings-pattern-template")
            .w_full()
            .px(14.0)
            .py(11.0)
            .gap(6.0)
            .child(
                text(template_info.label)
                    .font(theme.ui_semibold(kit))
                    .color(theme.ink),
            )
            .child(
                text(template_info.hint)
                    .font(theme.small(kit))
                    .color(theme.muted),
            )
            .child(template_input),
        setting_row(
            "settings-pattern-reference",
            reference_info.label,
            reference_info.hint,
            kind,
            theme,
            kit,
        ),
        actions,
    ]
}
