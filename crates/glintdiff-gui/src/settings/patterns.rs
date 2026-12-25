//! Issue links: the reviewer's patterns for all repositories and for the open one, added and
//! edited where they are listed, and the ones the repository's host has.
//!
//! Rows, labels, validation and messages come from `glintdiff_core::autolink_settings`, shared
//! with the terminal UI, and so does which pattern counts. The patterns for all repositories are
//! one setting, which every action changes at once. The ones for the open repository are in its
//! review database: an action writes there, and no reset touches them. The host's are read by a
//! sync. Nothing here asks a host.

use glintdiff_core::autolink_settings::{
    ABOUT, ADD_LABEL, ALL_ABOUT, ALL_EMPTY, EMPTY, FROM_HOST_ABOUT, FROM_HOST_LABEL, NO_REPOSITORY,
    NoticeKind, ORDER, Outcome, PatternChange, PatternField, PatternForm, PatternId, PatternRow,
    PatternScope, REFERENCE_KINDS, REMOVED_AT_ONCE, REPOSITORY_ABOUT, SEARCH_TERMS,
};
use std::borrow::Cow;
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use glintdiff_core::issue_links::{IssueLinks, IssueLinksConfig, PatternSource};
use glintdiff_core::settings_changes::SettingId;
use rune::{El, TextEdit, col, el, row, text};
use rune_kit::TextInput;

use super::page::{
    Cx, EDIT, Group, Line, Look, REMOVE, Row, Tone, about, button, card, card_actions, card_field,
    choice, hairline, icon_button, list_notice, note_el, switch_row,
};
use super::text_edit_from;
use crate::AppState;
use crate::switcher_folders::SwitcherFrom;

/// Key of the text input of the key prefix in the card.
pub const PATTERN_PREFIX_INPUT_KEY: &str = "settings-pattern-prefix-input";
/// Key of the text input of the URL template in the card.
pub const PATTERN_TEMPLATE_INPUT_KEY: &str = "settings-pattern-template-input";
/// Key of the button that offers a repository while none is open.
const OPEN_REPOSITORY_KEY: &str = "settings-links-open-repository";

/// Room above and below a pattern in its list, and between its lines.
const ROW_PADDING: f32 = 10.0;
const LINE_GAP: f32 = 2.0;

/// What the two rows of the reviewer's own patterns are called.
const FOR_ALL: &str = "Patterns for all repositories";
const FOR_ONE: &str = "Your patterns for this repository";

/// Key of the button that opens the card for a pattern of `scope`.
pub(super) const fn add_key(scope: PatternScope) -> &'static str {
    match scope {
        PatternScope::AllRepositories => "settings-pattern-add-all",
        PatternScope::Repository => "settings-pattern-add-repository",
    }
}

/// State of the section that is not part of the saved configuration.
#[derive(Default)]
pub struct PatternsUi {
    /// The patterns of the repository and its host, the draft and what the last action did.
    pub form: PatternForm,
    /// Text input of the draft's key prefix.
    pub prefix: TextEdit,
    /// Text input of the draft's URL template.
    pub template: TextEdit,
    /// Whether the card to add or edit a pattern shows.
    pub card: bool,
    /// The pattern whose removal waits for its second click: one of the repository, which is
    /// removed at once. A removal from the settings can be undone instead.
    pub confirm_remove: Option<PatternId>,
    listed: RefCell<Option<Rc<Listed>>>,
}

/// The rows of the page, made once and kept until a pattern changes: there can be a thousand,
/// and the page is drawn in every frame.
struct Listed {
    /// The patterns they were made from.
    of: IssueLinks,
    all: Listing,
    repository: Listing,
    host: Listing,
}

/// The patterns of one source.
#[derive(Clone)]
struct Listing {
    rows: Rc<Vec<PatternRow>>,
    /// What they are found by.
    words: Rc<str>,
}

impl Listing {
    fn of(rows: &[PatternRow], source: PatternSource) -> Self {
        let rows: Vec<PatternRow> = rows
            .iter()
            .filter(|row| row.id.source == source)
            .cloned()
            .collect();
        let mut words = String::new();
        for row in &rows {
            for word in [
                row.shown_prefix(),
                row.shown_template(),
                row.reference_label().to_string(),
            ] {
                words.push(' ');
                words.push_str(&word);
            }
        }
        Self {
            rows: Rc::new(rows),
            words: words.into(),
        }
    }

    /// What the row called `title` that lists them is found by.
    fn words(&self, title: &str) -> String {
        format!("{SEARCH_TERMS} add new edit {title}{}", self.words)
    }
}

impl PatternsUi {
    /// The patterns there are now, as rows.
    fn listed(&self, all: &IssueLinksConfig) -> Rc<Listed> {
        let mut kept = self.listed.borrow_mut();
        if let Some(listed) = kept
            .as_ref()
            .filter(|kept| self.form.still_has(&kept.of, all))
        {
            return listed.clone();
        }
        let rows = self.form.rows(all);
        let listed = Rc::new(Listed {
            of: self.form.links(all),
            all: Listing::of(&rows, PatternSource::AllRepositories),
            repository: Listing::of(&rows, PatternSource::Repository),
            host: Listing::of(&rows, PatternSource::Host),
        });
        *kept = Some(listed.clone());
        listed
    }

    /// Shows the draft in the two text inputs, after it changed from outside them.
    fn sync_inputs(&mut self) {
        self.prefix = text_edit_from(Some(&self.form.draft.prefix));
        self.template = text_edit_from(Some(&self.form.draft.template));
    }

    /// Whether a pattern of `scope` is being written.
    pub(crate) fn writes(&self, scope: PatternScope) -> bool {
        self.form.draft.scope == scope && self.form.draft_is_unsaved()
    }

    /// Whether the card of a pattern of the repository shows, which goes with the repository.
    pub(crate) fn card_of_repository(&self) -> bool {
        self.card && self.form.draft.scope == PatternScope::Repository
    }

    /// What of this stays with the window when it shows another repository: a pattern for all
    /// repositories that is being written.
    pub(crate) fn for_another_repository(&mut self) -> Self {
        if !self.writes(PatternScope::AllRepositories) {
            return Self::default();
        }
        let mut kept = std::mem::take(self);
        kept.form.leave_repository();
        kept.confirm_remove = None;
        kept
    }
}

impl AppState {
    /// Settings opens: the patterns are read, and a question or a sentence left from last time
    /// is dropped. A pattern that is being typed stays, as other texts do.
    pub fn open_patterns(&mut self) {
        let ui = &mut self.patterns_ui;
        ui.confirm_remove = None;
        if !(ui.card && ui.form.draft_is_unsaved()) {
            ui.form = PatternForm::default();
            ui.card = false;
            ui.sync_inputs();
        }
        self.reload_patterns();
    }

    /// Reads the patterns of the repository and what a sync read from its host again: when the
    /// section is opened, because another process may have changed them, and after a sync. Reads
    /// the review database and the Git configuration only.
    pub fn reload_patterns(&mut self) {
        if let Some(ws) = &self.workspace {
            self.patterns_ui.form.reload(ws, &self.app_config);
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

    /// Does `act` on the patterns, and applies or stores what it changed.
    fn change_patterns(
        &mut self,
        act: impl FnOnce(&mut PatternForm, &mut IssueLinksConfig) -> Outcome,
    ) {
        let mut links = self.app_config.issue_links.clone();
        match act(&mut self.patterns_ui.form, &mut links) {
            Outcome::Settings if links != self.app_config.issue_links => {
                self.change_setting(SettingId::IssueLinkPatterns, |c| c.issue_links = links);
            }
            Outcome::Store(change) => self.store_pattern_change(&change),
            Outcome::Settings | Outcome::Refused => {}
        }
        // A stored draft is cleared, and a pattern taken out of the repository is put in it.
        self.patterns_ui.sync_inputs();
    }

    /// Writes a change to the patterns of the repository, then has the review's links and
    /// primary issue read again, which come from them.
    fn store_pattern_change(&mut self, change: &PatternChange) {
        let Some(ws) = &self.workspace else {
            return;
        };
        self.patterns_ui.confirm_remove = None;
        if self.patterns_ui.form.commit(&ws.store, change) {
            self.use_issue_links();
        }
    }

    /// Add Pattern / Update Pattern: stores the draft, or says why it is refused.
    pub fn submit_pattern(&mut self) {
        self.pattern_inputs_changed();
        self.change_patterns(PatternForm::submit);
        if self.patterns_ui.form.draft.is_blank() {
            self.close_pattern_card();
        }
    }

    /// Add pattern: the card, below the patterns of `scope`. It holds the pattern that was
    /// removed from the repository last, so adding it undoes the removal. Pressed for the other
    /// place while a pattern is being written, what is typed goes along.
    pub fn add_pattern(&mut self, scope: PatternScope) {
        self.settings.undo = None;
        let ui = &mut self.patterns_ui;
        ui.confirm_remove = None;
        let draft = &mut ui.form.draft;
        if ui.card && draft.scope != scope && !draft.is_blank() {
            draft.scope = scope;
            draft.editing = None;
        } else if draft.is_blank() || draft.editing.is_some() || draft.scope != scope {
            ui.form.begin_add(scope);
        }
        ui.form.notice = None;
        ui.sync_inputs();
        ui.card = true;
        self.pending_focus = Some(PATTERN_PREFIX_INPUT_KEY);
    }

    /// Edit on a pattern: loads it into the draft.
    pub fn edit_pattern(&mut self, id: &PatternId) {
        let ui = &mut self.patterns_ui;
        ui.confirm_remove = None;
        if ui.form.begin_edit(&self.app_config.issue_links, id) {
            ui.form.notice = None;
            ui.sync_inputs();
            ui.card = true;
            self.settings.undo = None;
            self.pending_focus = Some(PATTERN_PREFIX_INPUT_KEY);
        } else {
            ui.form.refuse_edit(id);
        }
    }

    /// Cancel on the card: drops what was typed. No pattern changes.
    pub fn close_pattern_card(&mut self) {
        let scope = self.patterns_ui.form.draft.scope;
        self.patterns_ui.form.clear_draft();
        self.patterns_ui.sync_inputs();
        if std::mem::take(&mut self.patterns_ui.card) {
            self.pending_focus = Some(add_key(scope));
        }
    }

    /// Remove on a pattern. One for all repositories is removed, which can be undone; one of
    /// the repository is asked about first.
    pub fn remove_pattern(&mut self, id: &PatternId) {
        if self.patterns_ui.form.remove_question(id).is_some() {
            self.patterns_ui.confirm_remove = Some(id.clone());
            return;
        }
        self.with_undo(
            &SettingId::IssueLinkPatterns.into(),
            |s| {
                let notice = s.patterns_ui.form.notice.as_ref();
                notice.map_or_else(String::new, |notice| notice.text.clone())
            },
            |s| s.change_patterns(|form, all| form.remove(all, id)),
        );
    }

    /// Keep on the question: the pattern stays.
    pub fn keep_pattern(&mut self) {
        self.patterns_ui.confirm_remove = None;
    }

    /// Remove on the question: the removal is stored.
    pub fn confirm_remove_pattern(&mut self) {
        if let Some(id) = self.patterns_ui.confirm_remove.take() {
            self.change_patterns(|form, all| form.remove(all, &id));
        }
    }
}

pub(super) fn groups<'a>(cx: &Cx<'a>) -> Vec<Group<'a>> {
    let form = &cx.s.patterns_ui.form;
    let config = &cx.config().issue_links;
    let listed = cx.s.patterns_ui.listed(config);
    let all = listed.all.clone();
    let everywhere = vec![
        Row::note(|cx| about("settings-links-about", &ABOUT.join(" "), cx)),
        Row::setting(
            SettingId::IssueLinkPatterns,
            FOR_ALL,
            all.words(FOR_ALL),
            move |cx| {
                let line = Line::new("settings-links-all", FOR_ALL)
                    .about(ALL_ABOUT)
                    .of(SettingId::IssueLinkPatterns);
                own_patterns(
                    line,
                    PatternScope::AllRepositories,
                    ALL_EMPTY,
                    &all.rows,
                    cx,
                )
            },
        ),
        switch_row(
            SettingId::IssueLinksFromHost,
            "settings-links-from-host",
            FROM_HOST_LABEL,
            FROM_HOST_ABOUT,
            SEARCH_TERMS,
            |c| c.issue_links.from_host,
            |c, on| c.issue_links.from_host = on,
        ),
    ];
    let mut groups = vec![Group::new("", everywhere)];
    let Some(repository) = &form.repository else {
        groups.push(Group::new(
            "One repository",
            vec![Row::extra(SEARCH_TERMS, no_repository)],
        ));
        return groups;
    };
    let own = listed.repository.clone();
    let host = listed.host.clone();
    groups.push(Group::new(
        repository.clone(),
        vec![
            Row::extra(own.words(FOR_ONE), move |cx| {
                let line = Line::new("settings-links-repository", FOR_ONE).about(REPOSITORY_ABOUT);
                own_patterns(line, PatternScope::Repository, EMPTY, &own.rows, cx)
            }),
            Row::extra(host.words(&form.host_heading()), move |cx| {
                host_patterns(&host.rows, cx)
            }),
            Row::note(|cx| about("settings-links-order", ORDER, cx)),
        ],
    ));
    groups
}

fn no_repository(cx: &Cx<'_>) -> El {
    col()
        .w_full()
        .items_start()
        .gap(6.0)
        .child(about("settings-links-none-open", NO_REPOSITORY, cx))
        .child(button(
            OPEN_REPOSITORY_KEY,
            "Open a Repository…",
            cx,
            |st: &mut AppState| st.toggle_switcher(SwitcherFrom::Strip),
        ))
}

/// The reviewer's patterns of `scope` below `line`, with **Add pattern** and the card.
fn own_patterns(
    line: Line,
    scope: PatternScope,
    empty: &str,
    patterns: &Rc<Vec<PatternRow>>,
    cx: &Cx<'_>,
) -> El {
    let ui = &cx.s.patterns_ui;
    let open = ui.card && ui.form.draft.scope == scope;
    let mut line = line.control(
        button(add_key(scope), ADD_LABEL, cx, move |st: &mut AppState| {
            st.add_pattern(scope)
        })
        .label(format!("{ADD_LABEL} for {}", ui.form.applies_to(scope))),
        100.0,
    );
    if let Some(notice) = notice(scope, open, cx) {
        line = line.under(notice);
    }
    if patterns.is_empty() && !open {
        return line.note("empty", empty, Tone::Quiet).draw(cx);
    }
    let key = format!("settings-links-{}-patterns", scope.key());
    if !open {
        return line
            .under(pattern_rows(&key, patterns, 0..patterns.len(), cx))
            .draw(cx);
    }
    // The card is in place of the pattern it edits, else below the last one. It is no row of
    // the list, so what is typed in it stays when it is scrolled out of view.
    let count = patterns.len();
    let edited = patterns.iter().position(|row| ui.form.is_editing(&row.id));
    let at = edited.unwrap_or(count);
    let below = edited.map_or(count, |at| at + 1);
    let mut list = col().key(key.clone()).w_full().min_w(0.0);
    if at > 0 {
        list = list
            .child(pattern_rows(&format!("{key}-above"), patterns, 0..at, cx))
            .child(hairline(cx));
    }
    list = list.child(pattern_card(cx));
    if below < count {
        list = list.child(pattern_rows(
            &format!("{key}-below"),
            patterns,
            below..count,
            cx,
        ));
    }
    line.under(list).draw(cx)
}

/// The patterns of `shown`, a list whose rows are built when they are in view.
fn pattern_rows(key: &str, patterns: &Rc<Vec<PatternRow>>, shown: Range<usize>, cx: &Cx<'_>) -> El {
    let (theme, kit) = (cx.theme.clone(), cx.kit.clone());
    let small = theme.small(&kit).line_px();
    let height = theme.ui_semibold(&kit).line_px()
        + theme.mono_small(&kit).line_px()
        + small
        + 2.0 * (ROW_PADDING + LINE_GAP);
    let (rows, of_keys) = (patterns.clone(), patterns.clone());
    let from = shown.start;
    col()
        .key(key.to_string())
        .w_full()
        .min_w(0.0)
        .growth(crate::views::rows_land_at_once())
        .virtual_rows(
            shown.len(),
            height,
            move |_: &AppState, at| match of_keys.get(from + at) {
                Some(row) => Cow::Owned(format!("row-{}", row_key(&row.id))),
                None => Cow::Borrowed("row-gone"),
            },
            move |s: &AppState, at| {
                let Some(row) = rows.get(from + at) else {
                    return el();
                };
                let look = Look {
                    theme: &theme,
                    kit: &kit,
                };
                // The list gives the outermost element a key of its own.
                col()
                    .w_full()
                    .min_w(0.0)
                    .children((from + at > 0).then(|| hairline(&look)))
                    .child(pattern_row(row, s, &look))
            },
        )
}

/// What the last action on the patterns of `scope` did, with **Undo** where that is offered.
fn notice(scope: PatternScope, open: bool, cx: &Cx<'_>) -> Option<El> {
    let key = format!("settings-links-{}-notice", scope.key());
    if scope == PatternScope::AllRepositories
        && let Some(undo) = list_notice(cx, SettingId::IssueLinkPatterns, &key, None)
    {
        return Some(undo);
    }
    let notice = cx.s.patterns_ui.form.notice_of(scope)?;
    let tone = match notice.kind {
        // The card says itself what is wrong with it.
        NoticeKind::Failed if open => return None,
        NoticeKind::Failed => Tone::Problem,
        NoticeKind::Unchanged => Tone::Quiet,
        NoticeKind::Changed => Tone::Good,
    };
    Some(note_el(&key, &notice.text, tone, cx).role("status"))
}

/// The patterns the host has, which are changed there, and when they were read or why there
/// are none.
fn host_patterns(patterns: &Rc<Vec<PatternRow>>, cx: &Cx<'_>) -> El {
    let form = &cx.s.patterns_ui.form;
    let status = form.host_status(&cx.config().issue_links, &cx.s.clock);
    let mut line = Line::new("settings-links-host", form.host_heading()).about(status);
    if !patterns.is_empty() {
        let key = "settings-links-host-patterns";
        line = line.under(pattern_rows(key, patterns, 0..patterns.len(), cx));
    }
    line.draw(cx)
}

/// Element key of a pattern's row.
fn row_key(id: &PatternId) -> String {
    let of = match id.source {
        PatternSource::Repository => "repository",
        PatternSource::Host => "host",
        PatternSource::AllRepositories => "all",
    };
    format!("settings-pattern-{of}-{}", id.index)
}

/// One pattern: its prefix and template, and what it makes of a reference, or why it makes no
/// link. A removal that was asked for has its question below.
fn pattern_row(pattern: &PatternRow, s: &AppState, cx: &Look<'_>) -> El {
    let (theme, kit) = (cx.theme, cx.kit);
    let ui = &s.patterns_ui;
    let key = row_key(&pattern.id);
    let prefix = pattern.shown_prefix();
    let unused = pattern.why_not.is_some();
    let detail = match (&pattern.why_not, pattern.example()) {
        (Some(why), _) => {
            let tone = if pattern.is_invalid() {
                Tone::Problem
            } else {
                Tone::Quiet
            };
            note_el(&format!("{key}-detail"), why, tone, cx)
        }
        (None, example) => {
            let makes = example.map_or_else(String::new, |(reference, url)| {
                format!("{reference} → {url}")
            });
            note_el(&format!("{key}-detail"), &makes, Tone::Quiet, cx)
        }
    };
    let (ink, second) = if unused {
        (theme.muted, theme.muted)
    } else {
        (theme.ink, theme.ink_secondary)
    };
    let words = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(LINE_GAP)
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
                        .color(ink),
                )
                .child(
                    text(pattern.reference_label())
                        .key(format!("{key}-kind"))
                        .font(theme.small(kit))
                        .color(theme.muted),
                ),
        )
        .child(
            text(pattern.shown_template())
                .key(format!("{key}-template"))
                .w_full()
                .truncate()
                .font(theme.mono_small(kit))
                .color(second),
        )
        .child(detail);
    let mut line = row()
        .key(key.clone())
        .w_full()
        .py(ROW_PADDING)
        .gap(10.0)
        .center_y()
        .child(words);
    let question = ui.form.remove_question(&pattern.id);
    if pattern.can_edit() {
        let (edited, removed) = (pattern.id.clone(), pattern.id.clone());
        // One that is asked about first says so.
        let asks = if question.is_some() { "…" } else { "" };
        line = line
            .child(icon_button(
                format!("{key}-edit"),
                format!("Edit {prefix}"),
                &EDIT,
                cx,
                move |st: &mut AppState| st.edit_pattern(&edited),
            ))
            .child(icon_button(
                format!("{key}-remove"),
                format!("Remove {prefix}{asks}"),
                &REMOVE,
                cx,
                move |st: &mut AppState| st.remove_pattern(&removed),
            ));
    }
    let asking = ui.confirm_remove.as_ref() == Some(&pattern.id);
    let Some(question) = question.filter(|_| asking) else {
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
    let message = match (
        form.draft_problem().or(refused),
        form.draft_note(&cx.config().issue_links),
    ) {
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
