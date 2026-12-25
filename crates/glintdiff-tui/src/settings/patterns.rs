//! Issue links section of the terminal Settings modal.
//!
//! Rows, labels, validation, messages and which pattern counts come from
//! `glintdiff_core::autolink_settings`. The patterns for all repositories and the switch for
//! the ones of the host are `[issue_links]` of the Settings draft: Save writes them and Cancel
//! drops them. The patterns of the repository live in its review database: an action on one
//! yields a [`PatternChange`], which the reducer turns into an effect and the runtime writes.

use glintdiff_core::autolink_settings::{
    ABOUT, ADD_LABEL, ALL_ABOUT, ALL_EMPTY, ALL_HEADING, APPLIES_AT_ONCE, EMPTY, FROM_HOST_HINT,
    FROM_HOST_LABEL, NO_REPOSITORY, NoticeKind, ORDER, Outcome, PatternChange, PatternField,
    PatternForm, PatternId, PatternRow, PatternScope, SETTINGS_UNREAD,
};
use glintdiff_core::comment_time::Clock;
use glintdiff_core::issue_links::{IssueLinksConfig, PatternSource};
use glintdiff_core::settings_changes::{SettingId, SettingState};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::{SettingsEditTarget, SettingsOverlayState, SettingsSection, SettingsTextEdit};
use crate::theme::TuiTheme;

/// What the cursor rests on in the section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PatternCursor {
    /// A pattern; one of the host's is only read here.
    Pattern(PatternId),
    /// Add a pattern that applies here.
    Add(PatternScope),
    /// The switch for the patterns of the host.
    FromHost,
}

impl PatternCursor {
    /// The setting a row is part of; `None` for the rows of the repository, which are no
    /// setting.
    pub fn row_setting(&self) -> Option<SettingId> {
        match self {
            Self::Pattern(id) => (id.source == PatternSource::AllRepositories)
                .then_some(SettingId::IssueLinkPatterns),
            Self::Add(PatternScope::AllRepositories) => Some(SettingId::IssueLinkPatterns),
            Self::Add(PatternScope::Repository) => None,
            Self::FromHost => Some(SettingId::IssueLinksFromHost),
        }
    }

    /// Whether both are the same row, also when a pattern has moved in its list.
    fn is_same_row(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Pattern(a), Self::Pattern(b)) => {
                a.source == b.source && a.prefix.eq_ignore_ascii_case(&b.prefix)
            }
            _ => self == other,
        }
    }
}

/// The keys of the section, under the patterns they are for.
const KEYS: &str = "Enter: edit · ←/→: numeric or alphanumeric · d: remove";

/// The rows the cursor can rest on, in the order they are drawn: the patterns for all
/// repositories, Add and the switch, then those of the repository, Add and those of its host.
fn cursors(form: &PatternForm, all: &IssueLinksConfig) -> Vec<PatternCursor> {
    let rows = form.rows(all);
    let of = |source| {
        rows.iter()
            .filter(move |row| row.id.source == source)
            .map(|row| PatternCursor::Pattern(row.id.clone()))
    };
    let mut cursors: Vec<_> = of(PatternSource::AllRepositories).collect();
    cursors.push(PatternCursor::Add(PatternScope::AllRepositories));
    cursors.push(PatternCursor::FromHost);
    if form.repository.is_some() {
        cursors.extend(of(PatternSource::Repository));
        cursors.push(PatternCursor::Add(PatternScope::Repository));
        cursors.extend(of(PatternSource::Host));
    }
    cursors
}

pub(super) fn row_count(form: &PatternForm, all: &IssueLinksConfig) -> usize {
    cursors(form, all).len()
}

/// The setting of this row: the list of patterns for all repositories is one, of its Add row.
/// Its change marker is on the heading of the list.
pub(super) fn setting_at(
    form: &PatternForm,
    all: &IssueLinksConfig,
    index: usize,
) -> Option<SettingId> {
    match cursors(form, all).get(index)? {
        PatternCursor::Pattern(_) => None,
        cursor => cursor.row_setting(),
    }
}

impl SettingsOverlayState {
    /// What the cursor rests on, when the issue links section is active.
    pub fn pattern_cursor(&self) -> Option<PatternCursor> {
        if self.section != SettingsSection::Patterns {
            return None;
        }
        let mut cursors = cursors(&self.patterns, &self.draft.issue_links);
        (self.field_index < cursors.len()).then(|| cursors.swap_remove(self.field_index))
    }

    /// Runs `change` on the patterns and keeps the cursor on the row it was on, wherever that
    /// is listed now. Rows come and go when patterns are stored, removed or read again.
    pub fn update_patterns<T>(
        &mut self,
        change: impl FnOnce(&mut PatternForm, &mut IssueLinksConfig) -> T,
    ) -> T {
        let cursor = self.pattern_cursor();
        let result = change(&mut self.patterns, &mut self.draft.issue_links);
        if let Some(cursor) = cursor {
            self.rest_on_pattern(&cursor);
        }
        result
    }

    fn rest_on_pattern(&mut self, cursor: &PatternCursor) {
        let rows = cursors(&self.patterns, &self.draft.issue_links);
        if let Some(index) = rows.iter().position(|row| row.is_same_row(cursor)) {
            self.field_index = index;
        }
        self.clamp_field_index();
    }

    /// Runs an action on the patterns. Gives back what is to be written to the repository; an
    /// action on the ones for all repositories has changed the draft.
    fn change_patterns(
        &mut self,
        action: impl FnOnce(&mut PatternForm, &mut IssueLinksConfig) -> Outcome,
    ) -> Option<PatternChange> {
        match self.update_patterns(action) {
            Outcome::Store(change) => Some(change),
            Outcome::Settings | Outcome::Refused => None,
        }
    }

    /// The pattern under the cursor.
    fn selected_pattern(&self) -> Option<PatternRow> {
        let PatternCursor::Pattern(id) = self.pattern_cursor()? else {
            return None;
        };
        let rows = self.patterns.rows(&self.draft.issue_links);
        rows.into_iter().find(|row| row.id == id)
    }

    /// `Enter` in the section: edits the pattern under the cursor, starts a new one, or flips
    /// the switch. Editing and adding open the inline text editor on the key prefix; the URL
    /// template follows.
    pub fn activate_pattern(&mut self) {
        match self.pattern_cursor() {
            Some(PatternCursor::Pattern(id)) => {
                if self.patterns.begin_edit(&self.draft.issue_links, &id) {
                    self.editing = Some(self.pattern_prompt(PatternField::Prefix));
                } else {
                    self.patterns.refuse_edit(&id);
                }
            }
            Some(PatternCursor::Add(scope)) => {
                // A draft left by an edit, or for elsewhere, is not a new pattern here. One left
                // by a removal is kept: going through the prompts again adds the pattern back.
                let draft = &self.patterns.draft;
                if draft.editing.is_some() || draft.scope != scope {
                    self.patterns.begin_add(scope);
                }
                self.editing = Some(self.pattern_prompt(PatternField::Prefix));
            }
            Some(PatternCursor::FromHost) => self.toggle_from_host(),
            None => {}
        }
    }

    fn toggle_from_host(&mut self) {
        self.update_patterns(|_, all| all.from_host = !all.from_host);
    }

    /// `←` / `→` in the section: makes the pattern under the cursor numeric or alphanumeric, or
    /// flips the switch.
    pub fn step_pattern(&mut self) -> Option<PatternChange> {
        if self.pattern_cursor()? == PatternCursor::FromHost {
            self.toggle_from_host();
            return None;
        }
        let row = self.selected_pattern()?;
        self.change_patterns(|form, all| {
            form.set_reference(all, &row.id, !row.link.is_alphanumeric)
        })
    }

    /// `d` on a pattern. One for all repositories leaves the draft, and one of the repository
    /// is asked about first, because its removal is stored at once. False when the cursor is
    /// not on a pattern.
    pub fn remove_pattern(&mut self) -> bool {
        let Some(PatternCursor::Pattern(id)) = self.pattern_cursor() else {
            return false;
        };
        if self.patterns.remove_question(&id).is_some() {
            self.confirm_remove = Some(id);
            return true;
        }
        // After the last pattern the cursor goes to the one above it, not onto Add, where
        // another `d` would reset the whole list.
        let last = id.index + 1 == self.draft.issue_links.patterns.len();
        self.change_patterns(|form, all| form.remove(all, &id));
        if id.source == PatternSource::AllRepositories
            && last
            && self.field_index == self.draft.issue_links.patterns.len()
        {
            self.field_index = self.field_index.saturating_sub(1);
        }
        true
    }

    /// `Enter` on the question: the removal to store.
    pub fn confirm_remove_pattern(&mut self) -> Option<PatternChange> {
        let id = self.confirm_remove.take()?;
        self.change_patterns(|form, all| form.remove(all, &id))
    }

    /// The inline editor for one text field of the pattern being added or edited.
    fn pattern_prompt(&self, field: PatternField) -> SettingsTextEdit {
        let info = field.info();
        SettingsTextEdit {
            label: format!("{} · {}", self.patterns.draft_title(), info.label),
            hint: format!("{} · e.g. {}", info.hint, info.placeholder),
            buffer: self.patterns.draft.value(field).to_string(),
            target: SettingsEditTarget::Pattern(field),
        }
    }

    /// `Enter` in the inline editor of a pattern field. The key prefix leads on to the URL
    /// template, and the template to the pattern in the draft or the change that stores it. A
    /// value that is refused keeps the editor open with the reason, and nothing is stored.
    pub(super) fn commit_pattern_edit(
        &mut self,
        field: PatternField,
        edit: SettingsTextEdit,
        value: String,
    ) -> Option<PatternChange> {
        self.patterns.draft.set_value(field, &value);
        let refused = |hint: String| SettingsTextEdit {
            hint,
            buffer: value.clone(),
            ..edit.clone()
        };
        match field {
            PatternField::Prefix => {
                self.editing = Some(match self.patterns.field_problem(PatternField::Prefix) {
                    Some(reason) => refused(reason),
                    None => {
                        let mut next = self.pattern_prompt(PatternField::Template);
                        // Say before the last step when another stored pattern is replaced.
                        if let Some(note) = self.patterns.draft_note(&self.draft.issue_links) {
                            next.hint = note;
                        }
                        next
                    }
                });
                None
            }
            PatternField::Template => {
                let scope = self.patterns.draft.scope;
                let prefix = self.patterns.draft.link().key_prefix;
                match self.patterns.submit(&mut self.draft.issue_links) {
                    Outcome::Store(change) => Some(change),
                    // The cursor goes to the pattern, which is where it can be changed again.
                    Outcome::Settings => {
                        self.rest_on_pattern(&PatternCursor::Pattern(PatternId {
                            source: scope.source(),
                            index: 0,
                            prefix,
                        }));
                        None
                    }
                    Outcome::Refused => {
                        let notice = self.patterns.notice.take();
                        let why = notice.map_or_else(|| edit.hint.clone(), |n| n.text);
                        self.editing = Some(refused(why));
                        None
                    }
                }
            }
            PatternField::Reference => None,
        }
    }
}

/// Draws a row the cursor can rest on: its place among them, the setting whose change marker it
/// has, its label, value and hint. The section works its rows out once and hands each over, so
/// nothing here asks for the setting by its place.
type DrawRow<'d, 'a> = &'d dyn Fn(usize, Option<SettingId>, &str, String, &str) -> Line<'a>;

/// What the section is drawn from.
pub(super) struct Shown<'s> {
    pub form: &'s PatternForm,
    pub all: &'s IssueLinksConfig,
    /// The row the cursor is on.
    pub cursor: usize,
    /// Where the patterns for all repositories stand against what is saved, and in words.
    pub change: SettingState,
    pub change_hint: String,
    pub clock: Clock,
    pub theme: &'s TuiTheme,
}

/// Appends the section body: the patterns for all repositories with the switch for those of the
/// host, then the repository's own and its host's, each with what the last action on it did,
/// and what a pattern is. Answers with the line each row the cursor can rest on is on.
pub(super) fn push_lines<'a>(
    lines: &mut Vec<Line<'a>>,
    shown: &Shown<'_>,
    draw: DrawRow<'_, 'a>,
) -> Vec<usize> {
    let Shown {
        form,
        all,
        cursor,
        change,
        change_hint,
        clock,
        theme,
    } = shown;
    let muted = Style::default().fg(theme.muted);
    let heading = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let rows = form.rows(all);
    let of = |source| rows.iter().filter(move |row| row.id.source == source);
    let mut drawn = Vec::with_capacity(rows.len() + 3);
    // The place of the row that is about to be drawn on this line.
    let mut next = |line: usize| {
        drawn.push(line);
        drawn.len() - 1
    };

    let changed = Style::default().fg(super::state_color(theme, *change));
    lines.push(Line::from(vec![
        Span::styled(change.marker(), changed.add_modifier(Modifier::BOLD)),
        Span::styled(format!("  {ALL_HEADING}"), heading),
        Span::styled(format!("   {change_hint}"), changed),
    ]));
    lines.push(Line::styled(format!("   {ALL_ABOUT}"), muted));
    for row in of(PatternSource::AllRepositories) {
        let at = next(lines.len());
        push_pattern(lines, row, (at, *cursor), theme, draw);
    }
    lines.push(if all.patterns.is_empty() {
        Line::styled(format!("   {ALL_EMPTY}"), muted)
    } else {
        Line::styled(format!("     {KEYS}"), muted)
    });
    let at = next(lines.len());
    lines.push(add_row(form, PatternScope::AllRepositories, at, draw));
    let unsaved = change.is_unsaved();
    push_notice(lines, form, PatternScope::AllRepositories, unsaved, theme);
    lines.push(draw(
        next(lines.len()),
        Some(SettingId::IssueLinksFromHost),
        FROM_HOST_LABEL,
        super::bool_badge(all.from_host),
        "",
    ));
    lines.push(if all.unread {
        Line::styled(
            format!("     ! {SETTINGS_UNREAD}"),
            Style::default().fg(theme.warn),
        )
    } else {
        Line::styled(format!("     {FROM_HOST_HINT}"), muted)
    });
    lines.push(Line::raw(""));

    let Some(repository) = &form.repository else {
        lines.push(Line::styled(format!("   {NO_REPOSITORY}"), muted));
        return drawn;
    };
    lines.push(Line::styled(format!("   {repository}"), heading));
    lines.push(Line::styled(format!("   {APPLIES_AT_ONCE}"), muted));
    let mut none = true;
    for row in of(PatternSource::Repository) {
        none = false;
        let at = next(lines.len());
        push_pattern(lines, row, (at, *cursor), theme, draw);
    }
    lines.push(if none {
        Line::styled(format!("   {EMPTY}"), muted)
    } else {
        Line::styled(format!("     {KEYS} (asks first)"), muted)
    });
    let at = next(lines.len());
    lines.push(add_row(form, PatternScope::Repository, at, draw));
    push_notice(lines, form, PatternScope::Repository, false, theme);
    lines.push(Line::raw(""));
    for row in of(PatternSource::Host) {
        let at = next(lines.len());
        push_pattern(lines, row, (at, *cursor), theme, draw);
    }
    lines.push(Line::styled(
        format!("   {}", form.host_status(all, clock)),
        Style::default().fg(theme.ink_secondary),
    ));

    lines.push(Line::raw(""));
    for sentence in ABOUT.into_iter().chain([ORDER]) {
        lines.push(Line::styled(format!("   {sentence}"), muted));
    }
    drawn
}

/// One pattern: its prefix, its template and the kind of its references, with the host it comes
/// from, and below it why it makes no links here, or for the one under the cursor what it makes
/// of a reference.
fn push_pattern<'a>(
    lines: &mut Vec<Line<'a>>,
    row: &PatternRow,
    (index, cursor): (usize, usize),
    theme: &TuiTheme,
    draw: DrawRow<'_, 'a>,
) {
    let kind = row.reference_label();
    let hint = match &row.from_host {
        Some(host) => format!("{kind} · from {host}"),
        None => kind.to_string(),
    };
    lines.push(draw(
        index,
        None,
        &row.shown_prefix(),
        row.shown_template(),
        &hint,
    ));
    if let Some(why) = &row.why_not {
        let (mark, color) = if row.is_invalid() {
            ("! ", theme.crit)
        } else {
            ("", theme.warn)
        };
        lines.push(Line::styled(
            format!("     {mark}{why}"),
            Style::default().fg(color),
        ));
    } else if index == cursor
        && let Some((reference, url)) = row.example()
    {
        lines.push(Line::styled(
            format!("     {reference} → {url}"),
            Style::default().fg(theme.ink_secondary),
        ));
    }
}

fn add_row<'a>(
    form: &PatternForm,
    scope: PatternScope,
    index: usize,
    draw: DrawRow<'_, 'a>,
) -> Line<'a> {
    let draft = &form.draft;
    let hint = if draft.is_blank() || draft.editing.is_some() || draft.scope != scope {
        "key prefix, then URL template".to_string()
    } else {
        format!("continues with {} → {}", draft.prefix, draft.template)
    };
    draw(index, None, ADD_LABEL, "[Enter]".to_string(), &hint)
}

/// What the last action on the patterns of this scope did. While they are `unsaved` it has
/// only changed the draft, and says so.
fn push_notice(
    lines: &mut Vec<Line<'_>>,
    form: &PatternForm,
    scope: PatternScope,
    unsaved: bool,
    theme: &TuiTheme,
) {
    let Some(notice) = form.notice_of(scope) else {
        return;
    };
    let (mark, color, then) = match notice.kind {
        NoticeKind::Changed if unsaved => ("", theme.ink, " Not saved yet: s saves it."),
        NoticeKind::Changed => ("✓ ", theme.good, ""),
        NoticeKind::Unchanged => ("", theme.ink, ""),
        NoticeKind::Failed => ("! ", theme.crit, ""),
    };
    lines.push(Line::styled(
        format!("   {mark}{}{then}", notice.text),
        Style::default().fg(color),
    ));
}
