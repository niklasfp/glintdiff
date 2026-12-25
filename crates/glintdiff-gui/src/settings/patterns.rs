//! Issue tracker patterns of the open repository, added and edited where they are listed.
//!
//! Rows, labels, validation and messages come from `glintdiff_core::autolink_settings`, shared
//! with the terminal UI. The patterns live in the repository's review database, not in
//! `config.toml`: every action writes to the store and reads the review's links again, and no
//! reset touches them.

use glintdiff_core::autolink_settings::{
    self, ABOUT, ADD_LABEL, EMPTY, FetchPatterns, IMPORT_HINT, IMPORTING, NoticeKind,
    PatternChange, PatternFetch, PatternField, PatternForm, PatternRow, PatternScope,
    REFERENCE_KINDS, REMOVED_AT_ONCE, SEARCH_TERMS,
};
use glintdiff_core::providers::fetch_github_autolinks;
use rune::{El, TextEdit, col, row, text};
use rune_kit::TextInput;

use super::page::{
    Cx, EDIT, Group, Line, REMOVE, Row, Tone, about, button, card, card_actions, card_field,
    choice, icon_button, note_el,
};
use super::text_edit_from;
use crate::AppState;
use crate::switcher_folders::SwitcherFrom;

/// Key of the text input of the key prefix in the card.
pub const PATTERN_PREFIX_INPUT_KEY: &str = "settings-pattern-prefix-input";
/// Key of the text input of the URL template in the card.
pub const PATTERN_TEMPLATE_INPUT_KEY: &str = "settings-pattern-template-input";
/// Key of the button that opens the card.
const ADD_PATTERN_KEY: &str = "settings-pattern-add";
/// Key of the button that offers a repository while none is open.
const OPEN_REPOSITORY_KEY: &str = "settings-patterns-open-repository";

/// State of the patterns section that is not part of the saved configuration.
pub struct PatternsUi {
    /// The stored patterns, the draft and what the last action did.
    pub form: PatternForm,
    /// Text input of the draft's key prefix.
    pub prefix: TextEdit,
    /// Text input of the draft's URL template.
    pub template: TextEdit,
    /// Whether the card to add or edit a pattern shows.
    pub card: bool,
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
            card: false,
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

    /// Settings opens: the stored patterns are read, and a question or a sentence left from last
    /// time is dropped. A pattern that is being typed stays, as other texts do. An import that is
    /// still running stays marked as running.
    pub fn open_patterns(&mut self) {
        let ui = &mut self.patterns_ui;
        ui.confirm_remove = None;
        if !(ui.card && ui.form.draft_is_unsaved()) {
            ui.form = PatternForm::default();
            ui.form.importing = ui.fetch.is_some();
            ui.card = false;
            ui.sync_inputs();
        }
        self.reload_patterns();
    }

    /// Reads the stored patterns again: when the section is opened, because another process
    /// may have changed them. Reads the review database and the Git configuration only.
    pub fn reload_patterns(&mut self) {
        if let Some(ws) = &self.workspace {
            self.patterns_ui.form.scope = PatternScope::of(ws, &self.app_config);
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
        // What was said about the text before is not about this one.
        ui.form.notice = None;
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
            Ok(change) => {
                self.apply_pattern_change(&change);
                if self.patterns_ui.form.draft.is_blank() {
                    self.close_pattern_card();
                }
            }
            Err(reason) => self.patterns_ui.form.fail(reason),
        }
    }

    /// Add pattern: the card, below the patterns. It holds the pattern that was removed last,
    /// so adding it undoes the removal.
    pub fn add_pattern(&mut self) {
        let ui = &mut self.patterns_ui;
        ui.confirm_remove = None;
        if ui.form.draft.is_blank() || ui.form.draft.editing.is_some() {
            ui.form.begin_add();
        }
        ui.form.notice = None;
        ui.sync_inputs();
        ui.card = true;
        self.pending_focus = Some(PATTERN_PREFIX_INPUT_KEY);
    }

    /// Edit on a stored pattern: loads it into the draft.
    pub fn edit_pattern(&mut self, prefix: &str) {
        self.patterns_ui.confirm_remove = None;
        if self.patterns_ui.form.begin_edit(prefix) {
            self.patterns_ui.form.notice = None;
            self.patterns_ui.sync_inputs();
            self.patterns_ui.card = true;
            self.pending_focus = Some(PATTERN_PREFIX_INPUT_KEY);
        }
    }

    /// Cancel on the card: drops what was typed. Nothing stored changes.
    pub fn close_pattern_card(&mut self) {
        self.patterns_ui.form.clear_draft();
        self.patterns_ui.sync_inputs();
        if std::mem::take(&mut self.patterns_ui.card) {
            self.pending_focus = Some(ADD_PATTERN_KEY);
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
        let said = match &outcome {
            Ok(report) => Ok(report.message.clone()),
            Err(message) => Err(message.clone()),
        };
        let changed = self.patterns_ui.form.finish_import(outcome);
        self.patterns_ui.form.reload(&ws.store);
        self.say_outcome(said);
        if changed {
            self.reload_review_links();
        }
        true
    }
}

/// What a stored pattern is found by.
fn words(row: &PatternRow) -> String {
    format!(
        "{SEARCH_TERMS} {} {} {}",
        row.link.key_prefix,
        row.link.url_template,
        row.reference_label()
    )
}

pub(super) fn groups<'a>(cx: &Cx<'a>) -> Vec<Group<'a>> {
    if cx.s.workspace.is_none() {
        return vec![Group::new(
            "",
            vec![Row::extra(SEARCH_TERMS, |cx: &Cx<'a>| {
                col()
                    .w_full()
                    .items_start()
                    .gap(6.0)
                    .child(about(
                        "settings-patterns-none-open",
                        "No repository is open. Each repository has patterns of its own.",
                        cx,
                    ))
                    .child(button(
                        OPEN_REPOSITORY_KEY,
                        "Open a Repository…",
                        cx,
                        |st: &mut AppState| st.toggle_switcher(SwitcherFrom::Strip),
                    ))
            })],
        )];
    }
    let ui = &cx.s.patterns_ui;
    let stored = ui.form.rows();
    let editing = ui.form.draft.editing.as_deref().filter(|_| ui.card);
    let mut placed = false;
    let mut rows = vec![Row::note(note)];
    for (index, pattern) in stored.iter().enumerate() {
        if editing.is_some_and(|prefix| prefix.eq_ignore_ascii_case(&pattern.link.key_prefix)) {
            placed = true;
            rows.push(Row::extra(words(pattern), pattern_card));
        } else {
            rows.push(Row::extra(words(pattern), move |cx| {
                pattern_row(index, pattern, cx)
            }));
        }
    }
    if stored.is_empty() {
        rows.push(Row::note(|cx| about("settings-patterns-empty", EMPTY, cx)));
    }
    rows.push(Row::extra(
        format!("{SEARCH_TERMS} add new edit"),
        move |cx| {
            if cx.s.patterns_ui.card && !placed {
                pattern_card(cx)
            } else {
                row().w_full().py(10.0).child(button(
                    ADD_PATTERN_KEY,
                    ADD_LABEL,
                    cx,
                    |st: &mut AppState| st.add_pattern(),
                ))
            }
        },
    ));
    if let Some(label) = ui.form.scope.import_label() {
        rows.push(Row::extra(
            format!("{SEARCH_TERMS} {label} {IMPORT_HINT}"),
            move |cx| import(&label, cx),
        ));
    }
    vec![Group::new("", rows)]
}

/// Which repository the patterns are of, what one is, and what the last action did.
fn note(cx: &Cx<'_>) -> El {
    let ui = &cx.s.patterns_ui;
    let mut note = col()
        .w_full()
        .pb(6.0)
        .child(
            text(ui.form.scope.note())
                .key("settings-patterns-scope")
                .w_full()
                .pt(8.0)
                .wrap_anywhere()
                .font(cx.theme.ui(cx.kit))
                .color(cx.theme.ink),
        )
        .child(about("settings-patterns-note", &ABOUT.join(" "), cx));
    // The card says itself what is wrong with it.
    if let Some(notice) = ui
        .form
        .notice
        .as_ref()
        .filter(|notice| !(ui.card && notice.is_error()))
    {
        let tone = match notice.kind {
            NoticeKind::Changed => Tone::Good,
            NoticeKind::Unchanged => Tone::Quiet,
            NoticeKind::Failed => Tone::Problem,
        };
        note =
            note.child(note_el("settings-patterns-notice", &notice.text, tone, cx).role("status"));
    }
    note
}

/// The import, which says from where, on the button too for who does not see the row.
fn import(label: &str, cx: &Cx<'_>) -> El {
    let (control, width) = if cx.s.patterns_ui.form.importing {
        (
            text(IMPORTING)
                .key("settings-patterns-importing")
                .font(cx.theme.small(cx.kit))
                .color(cx.theme.accent),
            210.0,
        )
    } else {
        (
            button(
                "settings-patterns-import-btn",
                "Import",
                cx,
                |st: &mut AppState| st.start_pattern_import(),
            )
            .label(label),
            70.0,
        )
    };
    Line::new("settings-patterns-import", label)
        .about(IMPORT_HINT)
        .control(control, width)
        .draw(cx)
}

/// One stored pattern: its prefix and template, and what it makes of a reference, or why it is
/// ignored. A removal that was asked for has its question below.
fn pattern_row(index: usize, pattern: &PatternRow, cx: &Cx<'_>) -> El {
    let (theme, kit) = (cx.theme, cx.kit);
    let ui = &cx.s.patterns_ui;
    let key = format!("settings-pattern-{index}");
    let prefix = pattern.link.key_prefix.clone();
    let (makes, color) = match (pattern.problem_line(), pattern.example()) {
        (Some(problem), _) => (format!("✗ {problem}"), theme.crit),
        (None, Some((reference, url))) => (format!("{reference} → {url}"), theme.muted),
        (None, None) => (String::new(), theme.muted),
    };
    let words = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    text(prefix.clone())
                        .key(format!("{key}-prefix"))
                        .truncate()
                        .min_w(0.0)
                        .font(theme.ui_semibold(kit))
                        .color(theme.ink),
                )
                .child(
                    text(pattern.reference_label())
                        .key(format!("{key}-kind"))
                        .font(theme.small(kit))
                        .color(theme.muted),
                ),
        )
        .child(
            text(pattern.link.url_template.clone())
                .key(format!("{key}-template"))
                .w_full()
                .truncate()
                .font(theme.mono_small(kit))
                .color(theme.ink_secondary),
        )
        .child(
            text(makes)
                .key(format!("{key}-detail"))
                .w_full()
                .wrap_anywhere()
                .font(theme.small(kit))
                .color(color),
        );
    let (edited, removed) = (prefix.clone(), prefix.clone());
    let line = row()
        .key(key.clone())
        .w_full()
        .py(10.0)
        .gap(10.0)
        .center_y()
        .child(words)
        .child(icon_button(
            format!("{key}-edit"),
            format!("Edit {prefix}"),
            &EDIT,
            cx,
            move |st: &mut AppState| st.edit_pattern(&edited),
        ))
        .child(icon_button(
            format!("{key}-remove"),
            format!("Remove {prefix}…"),
            &REMOVE,
            cx,
            move |st: &mut AppState| st.ask_remove_pattern(&removed),
        ));
    let asking = ui
        .confirm_remove
        .as_deref()
        .is_some_and(|asked| asked.eq_ignore_ascii_case(&prefix));
    let Some(question) = asking.then(|| ui.form.remove_question(&prefix)).flatten() else {
        return line;
    };
    // The answer is at the leading edge, away from the button that asked: a second click in
    // the same place answers nothing.
    let answers = row()
        .key(format!("{key}-confirm"))
        .w_full()
        .pb(11.0)
        .gap(8.0)
        .center_y()
        .child(button(
            &format!("{key}-confirm-remove"),
            "Remove Pattern",
            cx,
            |st: &mut AppState| st.confirm_remove_pattern(),
        ))
        .child(button(
            &format!("{key}-confirm-keep"),
            "Keep",
            cx,
            |st: &mut AppState| st.keep_pattern(),
        ))
        .child(
            note_el(
                &format!("{key}-confirm-text"),
                &format!("{question} {REMOVED_AT_ONCE}"),
                Tone::Warn,
                cx,
            )
            .grow(1.0)
            .min_w(0.0),
        );
    col().w_full().child(line).child(answers)
}

/// The pattern being added or edited, with what it makes of a reference.
fn pattern_card(cx: &Cx<'_>) -> El {
    let (theme, kit) = (cx.theme, cx.kit);
    let ui = &cx.s.patterns_ui;
    let form = &ui.form;
    let wrong = |field: PatternField| form.field_problem(field).is_some();
    let prefix_info = PatternField::Prefix.info();
    let prefix = TextInput::new(&ui.prefix)
        .label(prefix_info.label)
        .placeholder(prefix_info.placeholder)
        .width(Some(220.0))
        .invalid(!form.draft.is_blank() && wrong(PatternField::Prefix))
        .on_edit(|st: &mut AppState| &mut st.patterns_ui.prefix)
        .on_change(|st: &mut AppState, _| st.pattern_inputs_changed())
        .on_submit(|st: &mut AppState, _| st.submit_pattern())
        .build(kit)
        .key(PATTERN_PREFIX_INPUT_KEY);
    let template_info = PatternField::Template.info();
    let template = TextInput::new(&ui.template)
        .label(template_info.label)
        .placeholder(template_info.placeholder)
        .width(None)
        .invalid(!form.draft.is_blank() && wrong(PatternField::Template))
        .on_edit(|st: &mut AppState| &mut st.patterns_ui.template)
        .on_change(|st: &mut AppState, _| st.pattern_inputs_changed())
        .on_submit(|st: &mut AppState, _| st.submit_pattern())
        .build(kit)
        .key(PATTERN_TEMPLATE_INPUT_KEY);
    let reference_info = PatternField::Reference.info();
    let (kind, _) = choice(
        cx,
        "settings-pattern-reference",
        reference_info.label,
        &REFERENCE_KINDS,
        Some(usize::from(form.draft.alphanumeric)),
        |st, at| st.patterns_ui.form.draft.alphanumeric = at == 1,
    );

    // What stands in the way of storing it, else what storing it replaces.
    let refused = form
        .notice
        .as_ref()
        .filter(|notice| notice.is_error())
        .map(|notice| notice.text.clone());
    let message = match (form.draft_problem().or(refused), form.draft_note()) {
        (Some(problem), _) => Some((problem, Tone::Problem)),
        (None, Some(note)) => Some((note, Tone::Warn)),
        (None, None) => None,
    };
    let preview = form.draft_example().map_or_else(
        || "What it makes of a reference shows here.".to_string(),
        |(reference, url)| format!("{reference} → {url}"),
    );
    let title = form.draft_title();
    let named = |label: &str, hint: &str| format!("{label}: {hint}");
    card("settings-pattern-card", &title, cx)
        .child(
            text(title.clone())
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(card_field(
            &named(prefix_info.label, prefix_info.hint),
            prefix,
            cx,
        ))
        .child(card_field(
            &named(template_info.label, template_info.hint),
            template,
            cx,
        ))
        .child(card_field(
            &named(reference_info.label, reference_info.hint),
            kind,
            cx,
        ))
        .child(note_el(
            "settings-pattern-preview",
            &preview,
            Tone::Quiet,
            cx,
        ))
        .child(card_actions(
            cx,
            "settings-pattern",
            message,
            form.submit_label(),
            AppState::close_pattern_card,
            AppState::submit_pattern,
        ))
}
