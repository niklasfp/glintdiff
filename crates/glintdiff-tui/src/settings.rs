//! Interactive Settings modal state and renderer for `glintdiff-tui`.

use std::path::Path;
use std::sync::Arc;

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use glintdiff_core::assistant_setup::{self, AssistantField, FieldKind};
use glintdiff_core::autolink_settings::{
    self, PatternChange, PatternField, PatternForm, PatternId,
};
use glintdiff_core::comment_label_settings::{self, LabelForm};
use glintdiff_core::config::{
    AppConfig, MAX_CONTEXT_LINES, MAX_SIDE_BY_SIDE_MIN_COLS, MIN_CONTEXT_LINES,
    MIN_SIDE_BY_SIDE_MIN_COLS, SecretStatus, ValidationIssue, blocks_settings_save,
};
use glintdiff_core::diff::DiffOptions;
use glintdiff_core::preview::PreviewClass;
use glintdiff_core::provider_setup::{ProviderKind, ProviderSetups, SetupField};
use glintdiff_core::review_queue::view_settings::{self as view_settings, ViewForm};
use glintdiff_core::settings_changes::{
    ChangeTracker, Scope, Section, SettingId, SettingState, SettingsChanges,
};
use glintdiff_core::trusted_worktrees::{self, TrustedList};

use crate::filter_help::FilterHelp;
use crate::state::AppModel;
use crate::theme::TuiTheme;
use crate::view::{border_track, render_scrollbar};

mod fonts;
mod labels;
mod patterns;
mod trusted;
mod views;

pub use labels::LabelCursor;
pub use patterns::PatternCursor;
pub use views::ViewCursor;

/// Top-level sections in the interactive Settings modal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsSection {
    /// Update checks, the list of recent repositories and the mouse. Settings opens here.
    #[default]
    General,
    Appearance,
    Diff,
    /// Comment labels: the built-in ones, read-only, and the custom ones of the draft.
    Comments,
    Editor,
    Providers,
    /// The Review Queue's views: the built-in ones until the first change, then the draft's.
    QueueViews,
    /// Issue links: the patterns for all repositories in the draft, and the ones of the
    /// repository, which are stored at once.
    Patterns,
    Assistant,
}

impl SettingsSection {
    pub const ALL: [Self; 9] = [
        Self::General,
        Self::Appearance,
        Self::Diff,
        Self::Comments,
        Self::Editor,
        Self::Providers,
        Self::QueueViews,
        Self::Patterns,
        Self::Assistant,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Diff => "Diff & Navigation",
            Self::Comments => comment_label_settings::SECTION_LABEL,
            Self::Editor => "Editor Handoff",
            Self::Providers => "Providers",
            Self::QueueViews => view_settings::SECTION_LABEL,
            Self::Patterns => autolink_settings::SECTION_LABEL,
            Self::Assistant => "Review Assistant",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Diff => "Diff",
            Self::Comments => comment_label_settings::SECTION_SHORT_LABEL,
            Self::Editor => "Editor",
            Self::Providers => "Providers",
            Self::QueueViews => view_settings::SECTION_SHORT_LABEL,
            Self::Patterns => autolink_settings::SECTION_SHORT_LABEL,
            Self::Assistant => "Assistant",
        }
    }

    /// Words a search finds the whole section by, beyond its label and the text of its rows.
    pub fn search_terms(self) -> &'static str {
        match self {
            Self::Patterns => autolink_settings::SEARCH_TERMS,
            Self::Comments => comment_label_settings::SEARCH_TERMS,
            Self::QueueViews => view_settings::SEARCH_TERMS,
            _ => "",
        }
    }

    /// The section as the shared change model names it.
    pub fn changes_section(self) -> Section {
        match self {
            Self::General => Section::General,
            Self::Appearance => Section::Appearance,
            Self::Diff => Section::Diff,
            Self::Comments => Section::Comments,
            Self::Editor => Section::Editor,
            Self::Providers => Section::Providers,
            Self::QueueViews => Section::QueueViews,
            Self::Patterns => Section::Patterns,
            Self::Assistant => Section::Assistant,
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::General => Self::Appearance,
            Self::Appearance => Self::Diff,
            Self::Diff => Self::Comments,
            Self::Comments => Self::Editor,
            Self::Editor => Self::Providers,
            Self::Providers => Self::QueueViews,
            Self::QueueViews => Self::Patterns,
            Self::Patterns => Self::Assistant,
            Self::Assistant => Self::General,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::General => Self::Assistant,
            Self::Appearance => Self::General,
            Self::Assistant => Self::Patterns,
            Self::Patterns => Self::QueueViews,
            Self::QueueViews => Self::Providers,
            Self::Diff => Self::Appearance,
            Self::Comments => Self::Diff,
            Self::Editor => Self::Comments,
            Self::Providers => Self::Editor,
        }
    }
}

/// The rows of `General`, in the order shown: the Updates rows (check cadence, release
/// channel, the check now action), then the Workspace rows (recent repositories, mouse).
const GENERAL_ROWS: [Option<SettingId>; 5] = [
    Some(SettingId::UpdatesCheck),
    Some(SettingId::UpdatesChannel),
    None, // Check for updates now
    Some(SettingId::RememberRecent),
    Some(SettingId::TerminalMouse),
];

/// The row of the update check cadence in `General`; the channel is the next.
const UPDATES_ROW: usize = 0;
/// The row of the check now action in `General`.
pub const UPDATES_CHECK_NOW_ROW: usize = UPDATES_ROW + 2;
/// The row of "Remember recent repositories" in `General`; the mouse is the next.
const WORKSPACE_ROW: usize = 3;

/// Number of Theme & Window rows before the Fonts subsection inside `Appearance`: the theme
/// and whether the side panel opens.
const APPEARANCE_WINDOW_ROWS: usize = 2;

/// Which text field is currently being edited inline inside the TUI Settings modal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsEditTarget {
    FontFamily(glintdiff_core::font_settings::FontRole),
    EditorCommand,
    /// A text or secret-reference row of the shared assistant setup form.
    Assistant(AssistantField),
    Provider {
        kind: ProviderKind,
        field: SetupField,
    },
    /// A text field of the issue link pattern being added or edited.
    Pattern(PatternField),
    /// The name of the comment label being added or renamed.
    CommentLabel,
    /// The name of the Review Queue view being added or edited; its query is asked next.
    QueueViewName,
    /// The query of the Review Queue view being added or edited.
    QueueViewQuery,
}

/// Active inline text editor prompt inside the Settings modal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsTextEdit {
    pub label: String,
    pub hint: String,
    pub buffer: String,
    pub target: SettingsEditTarget,
}

/// State of the interactive TUI Settings modal overlay.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsOverlayState {
    pub section: SettingsSection,
    pub field_index: usize,
    pub search_query: String,
    pub searching: bool,
    pub draft: AppConfig,
    /// Provider connection forms; every change is written through to `draft`.
    pub providers: ProviderSetups,
    pub original: AppConfig,
    pub original_theme_spec: String,
    pub original_diff_opts: DiffOptions,
    pub original_soft_wrap: bool,
    pub original_inspector_open: bool,
    pub editing: Option<SettingsTextEdit>,
    /// The patterns of the repository and its host, and the pattern being added or edited.
    /// Those of the repository are not part of `draft`: a change is stored when it is made.
    /// The ones for all repositories are `draft.issue_links`.
    pub patterns: PatternForm,
    /// The pattern of the repository whose removal waits for `Enter`. Removing is stored at
    /// once, so it is asked first.
    pub confirm_remove: Option<PatternId>,
    /// The comment label being added or renamed, and what the last action did. The labels
    /// themselves are `draft.comments.labels`.
    pub labels: LabelForm,
    /// The Review Queue view being added or edited, and what the last action did. The views
    /// themselves are `draft.review_queue.views`.
    pub views: ViewForm,
    /// What can be typed next into the query of that view, and which of it is chosen.
    pub(crate) query_help: FilterHelp,
    /// The worktrees trusted for Code Mode, as last read. Not part of `draft`: "Stop
    /// trusting" is written at once.
    pub trusted: TrustedList,
    pub validation_errors: Vec<ValidationIssue>,
    /// Whether the draft is being written: until the answer is there it is not edited, so what
    /// is saved is what is shown.
    pub saving: bool,
    /// Whether saving would write anything, as counted by `tracker`.
    pub dirty: bool,
    /// Defaults, the saved config and the draft as opened: the fixed sides every row is
    /// compared against. Shared so cloning the overlay state stays cheap.
    pub tracker: Arc<ChangeTracker>,
}

impl SettingsOverlayState {
    pub fn from_model(model: &AppModel) -> Self {
        let mut draft = model.config.clone();
        draft.ui.theme = model.theme_spec.clone();
        draft.ui.inspector_open = model.inspector_open;
        draft.diff.context_lines = model.diff_opts.context_lines;
        draft.diff.ignore_whitespace = model.diff_opts.ignore_whitespace;
        draft.diff.soft_wrap = model.soft_wrap;

        // The draft carries session state (a `--theme` flag, view toggles), so rows where it
        // differs from the saved config start out as session overrides. `[ui.animations]` and
        // `[ui] renderer` are the desktop app's and have no rows here, so the tracker ignores
        // and preserves them.
        let from_switch = model.command_line_theme.as_ref() == Some(&model.theme_spec);
        let tracker = Arc::new(
            ChangeTracker::with_scope(&model.config, &draft, Scope::Terminal)
                .given_on_command_line(from_switch.then_some(SettingId::Theme)),
        );
        let mut st = Self {
            tracker,
            section: SettingsSection::General,
            field_index: 0,
            search_query: String::new(),
            searching: false,
            providers: ProviderSetups::from_config(&draft),
            draft,
            original: model.config.clone(),
            original_theme_spec: model.theme_spec.clone(),
            original_diff_opts: model.diff_opts.clone(),
            original_soft_wrap: model.soft_wrap,
            original_inspector_open: model.inspector_open,
            editing: None,
            patterns: PatternForm::default(),
            confirm_remove: None,
            labels: LabelForm::default(),
            views: ViewForm::default(),
            query_help: FilterHelp::default(),
            trusted: model.trusted.list().clone(),
            validation_errors: Vec::new(),
            saving: false,
            dirty: false,
        };
        st.revalidate(model);
        st
    }

    pub fn field_count(&self) -> usize {
        match self.section {
            SettingsSection::General => GENERAL_ROWS.len(),
            SettingsSection::Appearance => {
                APPEARANCE_WINDOW_ROWS + glintdiff_core::font_settings::font_row_count()
            }
            SettingsSection::Diff => 5 + PreviewClass::ALL.len(),
            SettingsSection::Comments => labels::row_count(&self.draft.comments),
            SettingsSection::Editor => 1,
            SettingsSection::Providers => self.providers.rows().len(),
            SettingsSection::QueueViews => views::row_count(&self.draft.review_queue),
            SettingsSection::Patterns => {
                patterns::row_count(&self.patterns, &self.draft.issue_links)
            }
            SettingsSection::Assistant => {
                assistant_setup::visible_fields(&self.draft.assistant).len()
                    + self.trusted.rows().len()
            }
        }
    }

    /// Shows the Review Queue section with the cursor on its first view, past the queue's
    /// switch and refresh rows: what the queue's `E` opens.
    pub fn show_queue_views(&mut self) {
        self.section = SettingsSection::QueueViews;
        self.field_index = views::QUEUE_ROWS;
    }

    /// The assistant setup row under the cursor, when the Assistant section is active.
    pub fn selected_assistant_field(&self) -> Option<AssistantField> {
        if self.section != SettingsSection::Assistant {
            return None;
        }
        assistant_setup::visible_fields(&self.draft.assistant)
            .get(self.field_index)
            .copied()
    }

    pub fn clamp_field_index(&mut self) {
        let count = self.field_count();
        if count == 0 {
            self.field_index = 0;
        } else {
            self.field_index = self.field_index.min(count - 1);
        }
    }

    pub fn revalidate(&mut self, model: &AppModel) {
        let theme_ids: Vec<&str> = model
            .theme_registry
            .list()
            .into_iter()
            .map(|t| t.id.as_str())
            .collect();
        self.validation_errors = self.draft.validate(Some(&theme_ids));
        self.dirty = self.changes().has_unsaved();
    }

    /// State of every row of the draft, with per-section and total counts.
    pub fn changes(&self) -> SettingsChanges<'_> {
        self.tracker.changes(&self.draft, &self.providers)
    }

    /// The setting under the cursor.
    pub fn selected_setting(&self) -> Option<SettingId> {
        self.setting_at(self.field_index)
    }

    /// The setting shown at `index` of the active section.
    pub fn setting_at(&self, index: usize) -> Option<SettingId> {
        const DIFF: [SettingId; 10] = [
            SettingId::ContextLines,
            SettingId::IgnoreWhitespace,
            SettingId::SoftWrap,
            SettingId::SideBySideMinCols,
            SettingId::OverviewRail,
            SettingId::Preview(PreviewClass::Image),
            SettingId::Preview(PreviewClass::Svg),
            SettingId::Preview(PreviewClass::Markdown),
            SettingId::Preview(PreviewClass::Html),
            SettingId::Preview(PreviewClass::Table),
        ];
        match self.section {
            SettingsSection::General => GENERAL_ROWS.get(index).copied().flatten(),
            SettingsSection::Appearance => [SettingId::Theme, SettingId::InspectorOpen]
                .get(index)
                .copied()
                .or_else(|| {
                    index
                        .checked_sub(APPEARANCE_WINDOW_ROWS)
                        .and_then(|i| glintdiff_core::font_settings::font_rows().nth(i))
                        .map(|(role, field)| SettingId::Font(role, field))
                }),
            SettingsSection::Diff => DIFF.get(index).copied(),
            // The list is one setting: its change marker is on the Add row, the last.
            SettingsSection::Comments => (index + 1 == labels::row_count(&self.draft.comments))
                .then_some(SettingId::CommentLabels),
            SettingsSection::Editor => (index == 0).then_some(SettingId::EditorCommand),
            // The list is one setting: its change marker is on the Add row, after the views;
            // the switch, the refresh age and the view Home opens on are a setting each.
            SettingsSection::QueueViews => views::setting_at(&self.draft.review_queue, index),
            SettingsSection::Providers => self
                .providers
                .rows()
                .get(index)
                .map(|&(kind, field)| SettingId::Provider(kind, field)),
            SettingsSection::Patterns => {
                patterns::setting_at(&self.patterns, &self.draft.issue_links, index)
            }
            SettingsSection::Assistant => assistant_setup::visible_fields(&self.draft.assistant)
                .get(index)
                .map(|&field| SettingId::Assistant(field)),
        }
    }

    /// Puts the setting under the cursor back to its default (`to_saved == false`) or to its
    /// saved value. Returns the setting when the draft changed.
    pub fn restore_selected_setting(
        &mut self,
        model: &AppModel,
        to_saved: bool,
    ) -> Option<SettingId> {
        // Every row of the comment labels is part of one setting, the list.
        let id = match self.section {
            SettingsSection::Comments => SettingId::CommentLabels,
            SettingsSection::QueueViews => self
                .view_cursor()
                .and_then(ViewCursor::row_setting)
                .unwrap_or(SettingId::ReviewQueueViews),
            SettingsSection::Patterns => self.pattern_cursor()?.row_setting()?,
            _ => self.selected_setting()?,
        };
        let before = (self.draft.clone(), self.providers.clone());
        let tracker = Arc::clone(&self.tracker);
        if to_saved {
            tracker.revert_to_saved(&mut self.draft, &mut self.providers, id);
        } else {
            tracker.reset_to_default(&mut self.draft, &mut self.providers, id);
        }
        self.clamp_field_index();
        self.revalidate(model);
        (before != (self.draft.clone(), self.providers.clone())).then_some(id)
    }

    /// Resets every setting of the active section to its default.
    pub fn reset_section(&mut self, model: &AppModel) {
        let tracker = Arc::clone(&self.tracker);
        tracker.reset_section(
            &mut self.draft,
            &mut self.providers,
            self.section.changes_section(),
        );
        self.clamp_field_index();
        self.revalidate(model);
    }

    /// The provider row under the cursor, when the Providers section is active.
    pub fn selected_provider_row(&self) -> Option<(ProviderKind, SetupField)> {
        if self.section != SettingsSection::Providers {
            return None;
        }
        self.providers.rows().get(self.field_index).copied()
    }

    pub fn step_field(&mut self, model: &AppModel, delta: i32) {
        match (self.section, self.field_index) {
            (SettingsSection::Appearance, 0) => {
                let mut options = vec!["auto".to_string()];
                for theme in model.theme_registry.list() {
                    options.push(theme.id.clone());
                }
                let cur = options
                    .iter()
                    .position(|id| id.eq_ignore_ascii_case(&self.draft.ui.theme))
                    .unwrap_or(0);
                let len = options.len() as i32;
                let next = (cur as i32 + delta).rem_euclid(len) as usize;
                self.draft.ui.theme = options[next].clone();
            }
            (SettingsSection::Appearance, 1) => {
                self.draft.ui.inspector_open = !self.draft.ui.inspector_open;
            }
            (SettingsSection::General, UPDATES_ROW) => {
                self.draft.updates.check = self.draft.updates.check.toggle();
            }
            (SettingsSection::General, idx) if idx == UPDATES_ROW + 1 => {
                self.draft.updates.channel = self.draft.updates.channel.toggle();
            }
            (SettingsSection::General, UPDATES_CHECK_NOW_ROW) => {}
            (SettingsSection::General, WORKSPACE_ROW) => {
                self.draft.ui.remember_recent_repositories =
                    !self.draft.ui.remember_recent_repositories;
            }
            (SettingsSection::General, idx) if idx == WORKSPACE_ROW + 1 => {
                self.draft.ui.terminal_mouse = !self.draft.ui.terminal_mouse;
            }
            (SettingsSection::Appearance, idx) if idx >= APPEARANCE_WINDOW_ROWS => {
                fonts::step(
                    &mut self.draft.ui.fonts,
                    idx - APPEARANCE_WINDOW_ROWS,
                    delta,
                );
            }
            (SettingsSection::Diff, 0) => {
                let cur = self.draft.diff.context_lines as i32;
                let next = (cur + delta).clamp(MIN_CONTEXT_LINES as i32, MAX_CONTEXT_LINES as i32);
                self.draft.diff.context_lines = next as usize;
            }
            (SettingsSection::Diff, 1) => {
                self.draft.diff.ignore_whitespace = !self.draft.diff.ignore_whitespace;
            }
            (SettingsSection::Diff, 2) => {
                self.draft.diff.soft_wrap = !self.draft.diff.soft_wrap;
            }
            (SettingsSection::Diff, 3) => {
                let cur = self.draft.diff.side_by_side_min_cols as i32;
                let next = (cur + delta * 10).clamp(
                    MIN_SIDE_BY_SIDE_MIN_COLS as i32,
                    MAX_SIDE_BY_SIDE_MIN_COLS as i32,
                );
                self.draft.diff.side_by_side_min_cols = next as u16;
            }
            (SettingsSection::Diff, 4) => {
                self.draft.diff.overview_rail = !self.draft.diff.overview_rail;
            }
            (SettingsSection::Diff, row) if row < 5 + PreviewClass::ALL.len() => {
                let class = PreviewClass::ALL[row - 5];
                let preview = &mut self.draft.diff.preview;
                preview.set_mode(class, preview.mode(class).toggle());
            }
            (SettingsSection::QueueViews, _) => {
                self.step_queue_row(delta);
            }
            (SettingsSection::Providers, _) => {
                if let Some((kind, SetupField::Method)) = self.selected_provider_row() {
                    let setup = self.providers.get_mut(kind);
                    setup.cycle_method(if delta >= 0 { 1 } else { -1 });
                    setup.apply(&mut self.draft);
                }
            }
            (SettingsSection::Assistant, _) => {
                if let Some(field) = self.selected_assistant_field() {
                    assistant_setup::cycle(
                        &mut self.draft.assistant,
                        field,
                        if delta >= 0 { 1 } else { -1 },
                    );
                    // Changing the backend changes which rows exist.
                    self.clamp_field_index();
                }
            }
            _ => {}
        }
        self.revalidate(model);
    }

    pub fn activate_field(&mut self, model: &AppModel) {
        match self.section {
            SettingsSection::Assistant => match self.selected_assistant_field() {
                Some(field) if matches!(field.kind(), FieldKind::Text | FieldKind::Secret) => {
                    let info = field.info();
                    self.editing = Some(SettingsTextEdit {
                        label: format!("Assistant · {}", info.label),
                        hint: format!("{} · e.g. {}", info.hint, info.placeholder),
                        buffer: assistant_setup::value(&self.draft.assistant, field),
                        target: SettingsEditTarget::Assistant(field),
                    });
                }
                Some(_) => self.step_field(model, 1),
                None => {}
            },
            SettingsSection::General => self.step_field(model, 1),
            SettingsSection::Appearance => {
                if let Some(font_idx) = self.field_index.checked_sub(APPEARANCE_WINDOW_ROWS) {
                    self.editing = fonts::activate(&mut self.draft.ui.fonts, font_idx);
                    self.revalidate(model);
                } else {
                    self.step_field(model, 1);
                }
            }
            SettingsSection::Diff => {
                self.step_field(model, 1);
            }
            SettingsSection::Editor => {
                self.editing = Some(SettingsTextEdit {
                    label: "Editor command template".to_string(),
                    hint: "e.g. code --goto {path}:{line}  (leave blank for $VISUAL/$EDITOR)"
                        .to_string(),
                    buffer: self.draft.editor.command.clone().unwrap_or_default(),
                    target: SettingsEditTarget::EditorCommand,
                });
            }
            SettingsSection::Providers => match self.selected_provider_row() {
                Some((_, SetupField::Method)) => self.step_field(model, 1),
                Some((kind, field)) => {
                    let setup = self.providers.get(kind);
                    let info = setup.field_info(field);
                    let hint = if info.placeholder.is_empty() {
                        info.hint.to_string()
                    } else {
                        format!("{} · e.g. {}", info.hint, info.placeholder)
                    };
                    self.editing = Some(SettingsTextEdit {
                        label: format!("{} · {}", kind.title(), info.label),
                        hint,
                        buffer: setup.value(field).to_string(),
                        target: SettingsEditTarget::Provider { kind, field },
                    });
                }
                None => {}
            },
            SettingsSection::Comments => self.activate_label(),
            SettingsSection::QueueViews => {
                if self.activate_view() {
                    self.revalidate(model);
                }
            }
            SettingsSection::Patterns => {
                self.activate_pattern();
                self.revalidate(model);
            }
        }
    }

    /// Applies the inline text editor. Returns the change to store when the editor was the
    /// last step of adding or editing a pattern of the repository.
    pub fn commit_text_edit(&mut self, model: &AppModel) -> Option<PatternChange> {
        let edit = self.editing.take()?;
        let trimmed = edit.buffer.trim().to_string();
        let opt = (!trimmed.is_empty()).then_some(trimmed.clone());

        match edit.target {
            SettingsEditTarget::FontFamily(role) => {
                glintdiff_core::font_settings::set_family(&mut self.draft.ui.fonts, role, &trimmed);
            }
            SettingsEditTarget::EditorCommand => self.draft.editor.command = opt,
            SettingsEditTarget::Assistant(field) => {
                if let Err(message) =
                    assistant_setup::set_text(&mut self.draft.assistant, field, &trimmed)
                {
                    // Keep the editor open with the reason so the value can be corrected.
                    self.editing = Some(SettingsTextEdit {
                        hint: message,
                        buffer: trimmed,
                        ..edit
                    });
                    return None;
                }
            }
            SettingsEditTarget::Pattern(field) => {
                let change = self.commit_pattern_edit(field, edit, trimmed);
                self.revalidate(model);
                return change;
            }
            SettingsEditTarget::CommentLabel => self.commit_label_edit(edit, trimmed),
            SettingsEditTarget::QueueViewName => self.commit_view_name(edit, trimmed),
            SettingsEditTarget::QueueViewQuery => self.commit_view_query(edit, trimmed),
            SettingsEditTarget::Provider { kind, field } => {
                let setup = self.providers.get_mut(kind);
                setup.set_value(field, &trimmed);
                setup.apply(&mut self.draft);
            }
        }
        self.revalidate(model);
        None
    }

    /// `Esc` in the inline text editor: drops what was typed. A pattern or comment label that
    /// was being added or edited is dropped with it; nothing stored changes.
    pub fn cancel_text_edit(&mut self) {
        match self.editing.take().map(|edit| edit.target) {
            Some(SettingsEditTarget::Pattern(_)) => self.patterns.clear_draft(),
            Some(SettingsEditTarget::CommentLabel) => self.labels.clear_draft(),
            Some(SettingsEditTarget::QueueViewName | SettingsEditTarget::QueueViewQuery) => {
                self.views.clear_draft();
            }
            _ => {}
        }
    }

    /// Puts every setting this modal shows back to its default. `[ui.animations]` is
    /// outside the tracker's scope and keeps what the draft has.
    pub fn reset_to_defaults(&mut self, model: &AppModel) {
        let tracker = Arc::clone(&self.tracker);
        tracker.reset_all(&mut self.draft, &mut self.providers);
        self.clamp_field_index();
        self.revalidate(model);
    }
}

/// Marks the row under the cursor, in the second cell of a row. The first cell is the
/// change-marker column.
const CURSOR_MARK: char = '▸';

/// The field of the active section drawn on line `line` of its body, if that line is one.
/// Found by drawing the section with the cursor on each field in turn: the lines are made by
/// many forms, and this is the one way that never disagrees with them. Only a click asks. The
/// issue links can be a thousand and move with the cursor, so they say themselves where each
/// is drawn.
pub(crate) fn field_at_line(
    model: &AppModel,
    settings: &SettingsOverlayState,
    line: usize,
) -> Option<usize> {
    if settings.section == SettingsSection::Patterns {
        let shown = shown_patterns(model, settings, &settings.changes());
        let drawn = patterns::push_lines(&mut Vec::new(), &shown, &|_, _, _, _, _| Line::default());
        return drawn.iter().position(|drawn| *drawn == line);
    }
    let mut probe = settings.clone();
    (0..settings.field_count()).find(|&field| {
        probe.field_index = field;
        let changes = probe.changes();
        build_section_lines(model, &probe, &changes)
            .iter()
            .position(is_cursor_line)
            == Some(line)
    })
}

/// What the issue links section is drawn from.
fn shown_patterns<'s>(
    model: &'s AppModel,
    settings: &'s SettingsOverlayState,
    changes: &SettingsChanges<'_>,
) -> patterns::Shown<'s> {
    let change = changes.state(SettingId::IssueLinkPatterns);
    patterns::Shown {
        form: &settings.patterns,
        all: &settings.draft.issue_links,
        cursor: settings.field_index,
        change,
        change_hint: settings.tracker.hint(SettingId::IssueLinkPatterns, change),
        clock: model.clock,
        theme: &model.tui_theme,
    }
}

/// Whether `line` is the field row under the cursor.
fn is_cursor_line(line: &Line<'_>) -> bool {
    line.spans
        .get(1)
        .is_some_and(|span| span.content.starts_with(CURSOR_MARK))
}

/// The state a row's change marker stands for; `Default` for rows without a marker.
fn marker_state(line: &Line<'_>) -> SettingState {
    use glintdiff_core::settings_changes::Unsaved;
    let marker = line.spans.first().map(|span| span.content.as_ref());
    [SettingState::Modified, SettingState::Unsaved(Unsaved::Edit)]
        .into_iter()
        .find(|state| marker == Some(state.marker()))
        .unwrap_or_default()
}

/// Color of a change marker. The marker glyph and the row's text hint carry the state on
/// their own; color only reinforces it.
fn state_color(t: &TuiTheme, state: SettingState) -> ratatui::style::Color {
    match state {
        SettingState::Default => t.muted,
        SettingState::Modified => t.accent,
        SettingState::Unsaved(_) => t.warn,
    }
}

/// The line that is typed into in the footer, and what is said under it.
fn prompt_lines(
    settings: &SettingsOverlayState,
    edit: &SettingsTextEdit,
    t: &TuiTheme,
) -> (Line<'static>, Line<'static>) {
    let mut typed = vec![Span::styled(
        format!(" {}: ", edit.label),
        Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
    )];
    // A view's query says as it is typed what it does, or what is wrong with it.
    let (hint, problem) = if edit.target == SettingsEditTarget::QueueViewQuery {
        typed.extend(views::query_prompt_spans(settings, &edit.buffer, t));
        typed.push(Span::styled("▏", Style::default().fg(t.ink)));
        views::query_prompt_hint(settings, edit)
    } else {
        typed.push(Span::styled(
            format!("{}▏", edit.buffer),
            Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
        ));
        (edit.hint.clone(), false)
    };
    (
        Line::from(typed),
        Line::styled(
            format!(" {hint}  [Enter: apply · Esc: cancel]"),
            Style::default().fg(if problem { t.crit } else { t.muted }),
        ),
    )
}

/// Renders the interactive Settings modal overlay in $O(\text{viewport})$ time.
pub fn render_settings_overlay(
    model: &AppModel,
    settings: &SettingsOverlayState,
    frame: &mut Frame<'_>,
    area: Rect,
) {
    let t = &model.tui_theme;
    let popup = centered_rect(86, 82, area);
    frame.render_widget(Clear, popup);

    let changes = settings.changes();
    let total = changes.total();
    let dirty_tag = if total.unsaved > 0 {
        format!(" [{} unsaved]", total.unsaved)
    } else {
        String::new()
    };
    let title = format!(
        " Settings{dirty_tag}  (Tab/h/l: section · /: search · j/k: field · Enter: edit/toggle · s: save · Esc: cancel) "
    );
    let outer = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .style(t.surface_style())
        .border_style(Style::default().fg(t.border_focus));
    let inner = outer.inner(popup);
    frame.render_widget(outer, popup);

    if inner.height < 6 || inner.width < 30 {
        return;
    }

    // A pending removal asks its question in the footer. The question names the pattern in
    // full and the keys that answer it have a line of their own, so both are wrapped to the
    // dialog's width instead of being cut off in a narrow terminal.
    let remove_question = settings
        .confirm_remove
        .as_ref()
        .and_then(|id| settings.patterns.remove_question(id))
        .map(|question| {
            [
                format!(" {question}"),
                " [Enter: remove · Esc: keep]".to_string(),
                format!(" {}", autolink_settings::REMOVE_WARNING),
            ]
        });
    let prompt = settings
        .editing
        .as_ref()
        .map(|edit| prompt_lines(settings, edit, t));
    let footer_height = match &remove_question {
        Some(lines) => {
            let width = usize::from(inner.width.max(1));
            let rows: usize = lines
                .iter()
                .map(|line| line.chars().count().div_ceil(width).max(1))
                .sum();
            // One more for the rule above; the section body keeps at least four rows.
            (rows + 1).min(usize::from(inner.height.saturating_sub(6)).max(3)) as u16
        }
        None => match &prompt {
            // The hint is wrapped, so that neither a correction nor the keys are cut off.
            Some((_, hint)) => {
                let rows = Paragraph::new(hint.clone())
                    .wrap(Wrap { trim: false })
                    .line_count(inner.width);
                (rows.max(1) + 2).min(usize::from(inner.height.saturating_sub(6)).max(3)) as u16
            }
            None => 2,
        },
    };

    let show_search_bar = settings.searching || !settings.search_query.is_empty();
    let v_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(if show_search_bar { 3 } else { 2 }),
            Constraint::Min(4),
            Constraint::Length(footer_height),
        ])
        .split(inner);

    // 1. Section tab bar (+ optional search bar)
    let mut tab_spans = Vec::new();
    tab_spans.push(Span::raw(" "));
    // Where each section's label is drawn, for the mouse.
    let mut x = v_chunks[0].x.saturating_add(1);
    for sec in SettingsSection::ALL {
        let active = sec == settings.section && settings.search_query.trim().is_empty();
        // "Appearance 2 ✱1": two saved customisations and one unsaved change.
        let counts = changes.counts(sec.changes_section());
        let mut label = format!(" {}", sec.short_label());
        if counts.modified > 0 {
            label.push_str(&format!(" {}", counts.modified));
        }
        if counts.unsaved > 0 {
            label.push_str(&format!(
                " {}{}",
                SettingState::Unsaved(glintdiff_core::settings_changes::Unsaved::Edit).marker(),
                counts.unsaved
            ));
        }
        label.push(' ');
        let width = unicode_width::UnicodeWidthStr::width(label.as_str()) as u16;
        let right = v_chunks[0].right().min(x.saturating_add(width));
        if x < right {
            model.hits.add(
                Rect {
                    x,
                    y: v_chunks[0].y,
                    width: right - x,
                    height: 1,
                },
                crate::mouse::Hit::SettingsSection(sec),
            );
        }
        x = x.saturating_add(width).saturating_add(1);
        if active {
            tab_spans.push(Span::styled(label, t.badge_style()));
        } else if counts.unsaved > 0 {
            tab_spans.push(Span::styled(label, Style::default().fg(t.warn)));
        } else if counts.modified > 0 {
            tab_spans.push(Span::styled(label, Style::default().fg(t.ink_secondary)));
        } else {
            tab_spans.push(Span::styled(label, Style::default().fg(t.muted)));
        }
        tab_spans.push(Span::raw(" "));
    }
    let mut header_lines = vec![Line::from(tab_spans)];
    if show_search_bar {
        let cursor = if settings.searching { "▏" } else { "" };
        header_lines.push(Line::from(vec![
            Span::styled(
                " / Search: ",
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{}{}", settings.search_query, cursor),
                Style::default().fg(t.ink),
            ),
            Span::styled(
                if settings.searching {
                    "   [Enter: done · Esc: clear]"
                } else {
                    "   [/: edit · Esc: clear]"
                },
                Style::default().fg(t.muted),
            ),
        ]));
    }
    header_lines.push(Line::styled(
        "─".repeat(v_chunks[0].width as usize),
        Style::default().fg(t.border),
    ));
    frame.render_widget(
        Paragraph::new(header_lines).style(t.surface_style()),
        v_chunks[0],
    );

    // 2. Section body (or filtered cross-section search results)
    let query = settings.search_query.trim().to_ascii_lowercase();
    let body_lines = if query.is_empty() {
        build_section_lines(model, settings, &changes)
    } else {
        build_search_lines(model, settings, &changes, &query)
    };
    let body = v_chunks[1];
    let visible_height = body.height as usize;
    let line_heights: Vec<usize> = body_lines
        .iter()
        .map(|line| {
            Paragraph::new(line.clone())
                .wrap(Wrap { trim: false })
                .line_count(body.width)
                .max(1)
        })
        .collect();
    let total_visual_rows: usize = line_heights.iter().sum();
    let cursor_line = body_lines
        .iter()
        .position(is_cursor_line)
        .unwrap_or_else(|| settings.field_index.min(body_lines.len().saturating_sub(1)));
    let mut scroll_offset = 0usize;
    if !line_heights.is_empty() && visible_height > 0 {
        let cursor_line = cursor_line.min(line_heights.len() - 1);
        // 1. Ensure the focused row (all of its wrapped lines) fits inside the viewport.
        let mut height_to_cursor: usize = line_heights[..=cursor_line].iter().sum();
        while height_to_cursor > visible_height && scroll_offset < cursor_line {
            height_to_cursor -= line_heights[scroll_offset];
            scroll_offset += 1;
        }
        // 2. Keep up to 2 visual rows of lookahead below the cursor without creating blank
        //    trailing space at the bottom of the viewport.
        let mut height_from_scroll: usize = line_heights[scroll_offset..].iter().sum();
        let rows_below_cursor = height_from_scroll.saturating_sub(height_to_cursor);
        let lookahead = rows_below_cursor.min(2);
        while height_to_cursor + lookahead > visible_height
            && scroll_offset < cursor_line
            && height_from_scroll.saturating_sub(line_heights[scroll_offset]) >= visible_height
        {
            height_to_cursor -= line_heights[scroll_offset];
            height_from_scroll -= line_heights[scroll_offset];
            scroll_offset += 1;
        }
    }
    let scrolled_visual_rows: usize = line_heights[..scroll_offset].iter().sum();
    let sliced: Vec<Line<'_>> = body_lines
        .into_iter()
        .skip(scroll_offset)
        .take(visible_height)
        .collect();
    // Where each line is drawn, for the mouse: a line is as tall as it wraps to. The lines of
    // a search span sections and are not clicked.
    if query.is_empty() {
        let mut y = body.y;
        for (offset, &rows) in line_heights
            .iter()
            .skip(scroll_offset)
            .take(sliced.len())
            .enumerate()
        {
            if y >= body.bottom() {
                break;
            }
            let rows = u16::try_from(rows).unwrap_or(u16::MAX);
            model.hits.add_row(
                body,
                y,
                rows,
                crate::mouse::Hit::SettingsLine(scroll_offset + offset),
            );
            y = y.saturating_add(rows);
        }
    }
    frame.render_widget(
        Paragraph::new(sliced)
            .style(t.surface_style())
            .wrap(Wrap { trim: false }),
        body,
    );
    render_scrollbar(
        frame,
        t,
        border_track(popup, body),
        Style::default().fg(t.border_focus),
        total_visual_rows,
        visible_height,
        scrolled_visual_rows,
    );

    // 3. Footer: a removal to confirm, the active text editor, OR validation / config path
    if let Some([question, keys, warning]) = remove_question {
        let lines = vec![
            Line::styled(
                "─".repeat(v_chunks[2].width as usize),
                Style::default().fg(t.border),
            ),
            Line::styled(
                question,
                Style::default().fg(t.warn).add_modifier(Modifier::BOLD),
            ),
            Line::styled(
                keys,
                Style::default()
                    .fg(t.accent_secondary)
                    .add_modifier(Modifier::BOLD),
            ),
            Line::styled(warning, Style::default().fg(t.muted)),
        ];
        frame.render_widget(
            Paragraph::new(lines)
                .style(t.surface_style())
                .wrap(Wrap { trim: false }),
            v_chunks[2],
        );
    } else if let Some((typed, hint)) = prompt {
        let rule = Line::styled(
            "─".repeat(v_chunks[2].width as usize),
            Style::default().fg(t.border),
        );
        // Where there is no room for both, what is typed shows and the hint does not.
        let [typed_area, hint_area] =
            Layout::vertical([Constraint::Length(2), Constraint::Fill(1)]).areas(v_chunks[2]);
        frame.render_widget(
            Paragraph::new(vec![rule, typed]).style(t.surface_style()),
            typed_area,
        );
        frame.render_widget(
            Paragraph::new(hint)
                .style(t.surface_style())
                .wrap(Wrap { trim: false }),
            hint_area,
        );
        if settings.types_view_query() {
            // Over the section, right above the line it is about.
            let room = Rect {
                x: v_chunks[1].x + 1,
                width: v_chunks[1].width.saturating_sub(2),
                ..v_chunks[1]
            };
            settings.query_help.render(t, None, frame, room, true);
        }
    } else {
        let status_line = if let Some(first_err) = settings
            .validation_errors
            .iter()
            .find(|issue| blocks_settings_save(issue))
        {
            Line::from(vec![
                Span::styled(
                    format!(" ✗ Validation ({}): ", first_err.field),
                    Style::default().fg(t.crit).add_modifier(Modifier::BOLD),
                ),
                Span::styled(first_err.message.clone(), Style::default().fg(t.crit)),
            ])
        } else {
            let path_display = model.config_paths.file_label();
            // Counts and keys come first so a narrow terminal cuts off the path, not them.
            Line::from(vec![
                Span::styled(
                    format!(" {}", total.summary()),
                    Style::default().fg(if total.unsaved > 0 { t.warn } else { t.muted }),
                ),
                Span::styled(
                    format!(
                        "   [s: {}]  {}  [Esc: Cancel]",
                        if total.unsaved > 0 {
                            format!("Save ({})", total.unsaved)
                        } else {
                            "Nothing to save".to_string()
                        },
                        match settings.section {
                            SettingsSection::Patterns
                                if matches!(
                                    settings.pattern_cursor(),
                                    Some(PatternCursor::Pattern(_))
                                ) =>
                            {
                                "[d: Remove pattern]  [u: Revert]  [D: Reset section]  [R: Reset all]"
                            }
                            SettingsSection::Assistant if settings.selected_trusted().is_some() => {
                                "[d: Stop trusting]  [D: Reset section]  [R: Reset all]"
                            }
                            SettingsSection::Comments => {
                                "[d: Remove label]  [u: Revert labels]  [D: Reset section]  [R: Reset all]"
                            }
                            // `d` removes only a view: on the Add and Restore rows it does nothing.
                            SettingsSection::QueueViews
                                if matches!(settings.view_cursor(), Some(ViewCursor::Row(_))) =>
                            {
                                "[d: Remove view]  [u: Revert views]  [D: Reset section]  [R: Reset all]"
                            }
                            SettingsSection::QueueViews
                                if settings
                                    .view_cursor()
                                    .and_then(ViewCursor::row_setting)
                                    .is_some() =>
                            {
                                "[d: Reset]  [u: Revert]  [D: Reset section]  [R: Reset all]"
                            }
                            SettingsSection::QueueViews => {
                                "[u: Revert views]  [D: Reset section]  [R: Reset all]"
                            }
                            _ => "[d: Reset]  [u: Revert]  [D: Reset section]  [R: Reset all]",
                        }
                    ),
                    Style::default().fg(t.accent_secondary),
                ),
                Span::styled("   Config: ", Style::default().fg(t.muted)),
                Span::styled(path_display, Style::default().fg(t.ink_secondary)),
            ])
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(
                    "─".repeat(v_chunks[2].width as usize),
                    Style::default().fg(t.border),
                ),
                status_line,
            ])
            .style(t.surface_style()),
            v_chunks[2],
        );
    }
}

/// Extra search terms for a rendered line of `section`, beyond its visible text.
fn line_search_keywords(line: &Line<'_>, section: SettingsSection) -> &'static str {
    if !matches!(
        section,
        SettingsSection::General | SettingsSection::Appearance | SettingsSection::Assistant
    ) {
        return "";
    }
    // A trusted worktree is named by its path, so it is known by its action.
    if section == SettingsSection::Assistant
        && line
            .spans
            .get(2)
            .is_some_and(|value| value.content.contains(trusted_worktrees::STOP_LABEL))
    {
        return trusted_worktrees::SEARCH_TERMS;
    }
    let Some(label_span) = line.spans.get(1) else {
        return "";
    };
    let label = label_span
        .content
        .trim_start_matches([' ', CURSOR_MARK])
        .trim();
    match label {
        "Side panel open" => "window workspace",
        "Remember recent repositories" => "window workspace history",
        label if label == AssistantField::AllowCodeMode.info().label => {
            assistant_setup::CODE_MODE_SEARCH_TERMS
        }
        "Update checks" | "Release channel" | "Check now" => "updates releases version",
        _ => {
            for (role, field) in glintdiff_core::font_settings::font_rows() {
                let info = glintdiff_core::font_settings::field_info(role, field);
                if info.label == label {
                    return info.keywords;
                }
            }
            ""
        }
    }
}

fn build_search_lines<'a>(
    model: &AppModel,
    settings: &SettingsOverlayState,
    changes: &SettingsChanges<'_>,
    query: &str,
) -> Vec<Line<'a>> {
    let t = &model.tui_theme;
    let mut results = Vec::new();
    for sec in SettingsSection::ALL {
        let mut temp = settings.clone();
        temp.section = sec;
        temp.field_index = usize::MAX;
        let sec_lines = build_section_lines(model, &temp, changes);
        let matched: Vec<Line<'a>> = sec_lines
            .into_iter()
            .filter(|line| {
                // `modified`, `changed` and `unsaved` find rows by their change marker.
                let mut text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                let extra = line_search_keywords(line, sec);
                if !extra.is_empty() {
                    text.push(' ');
                    text.push_str(extra);
                }
                text.push(' ');
                text.push_str(marker_state(line).search_keywords());
                let lower = text.to_ascii_lowercase();
                !lower.trim().is_empty()
                    && query.split_whitespace().all(|tok| {
                        lower.contains(tok)
                            || sec.label().to_ascii_lowercase().contains(tok)
                            || sec.search_terms().contains(tok)
                    })
            })
            .collect();
        if !matched.is_empty() {
            results.push(Line::styled(
                format!(" {} ", sec.label()),
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ));
            results.extend(matched);
            results.push(Line::raw(""));
        }
    }
    if results.is_empty() {
        results.push(Line::styled(
            format!(" No settings match \"{query}\". Press Esc to clear search."),
            Style::default().fg(t.muted),
        ));
    }
    results
}

fn build_section_lines<'a>(
    model: &AppModel,
    settings: &SettingsOverlayState,
    changes: &SettingsChanges<'_>,
) -> Vec<Line<'a>> {
    let t = &model.tui_theme;
    let draft = &settings.draft;
    let mut lines = Vec::new();

    // A row is: change marker, cursor mark, label, value, then its hint.
    let row_of =
        |idx: usize, id: Option<SettingId>, label: &str, value: String, hint: &str| -> Line<'a> {
            let selected = idx == settings.field_index;
            let state = id.map_or(SettingState::Default, |id| changes.state(id));
            let cursor = if selected { CURSOR_MARK } else { ' ' };
            let label_style = if selected {
                t.cursor_style().add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(t.ink)
            };
            let val_style = if selected {
                t.cursor_style().fg(t.accent_secondary)
            } else {
                Style::default().fg(t.accent)
            };
            let hint_style = Style::default().fg(t.muted);
            let mut spans = vec![
                Span::styled(
                    state.marker(),
                    Style::default()
                        .fg(state_color(t, state))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("{cursor} {label:<30}"), label_style),
                Span::styled(format!(" {value} "), val_style),
            ];
            // A changed row says what changed instead of repeating its usage hint, which keeps
            // it on one line.
            if let Some(note) = id.and_then(|id| settings.tracker.switch_note(&settings.draft, id))
            {
                spans.push(Span::styled(format!("  {note}"), hint_style));
            } else if let Some(id) = id.filter(|_| !state.is_default()) {
                spans.push(Span::styled(
                    format!("  {}", settings.tracker.hint(id, state)),
                    Style::default().fg(state_color(t, state)),
                ));
            } else if !hint.is_empty() {
                spans.push(Span::styled(format!("  {hint}"), hint_style));
            }
            Line::from(spans)
        };
    let field_row = |idx: usize, label: &str, value: String, hint: &str| -> Line<'a> {
        row_of(idx, settings.setting_at(idx), label, value, hint)
    };

    // Config table entries without an editor here: shown so their counts have a row.
    let entry_rows = |lines: &mut Vec<Line<'a>>| {
        for entry in changes.entries(settings.section.changes_section()) {
            let color = state_color(t, entry.state);
            lines.push(Line::from(vec![
                Span::styled(
                    entry.state.marker(),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("  {:<30}", entry.label()),
                    Style::default().fg(t.ink),
                ),
                Span::styled(format!("  {}", entry.hint()), Style::default().fg(color)),
            ]));
        }
    };

    match settings.section {
        SettingsSection::General => {
            lines.push(Line::from(vec![
                Span::styled(
                    "   Updates",
                    Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "  Ed25519-signed release checks",
                    Style::default().fg(t.muted),
                ),
            ]));
            lines.push(field_row(
                UPDATES_ROW,
                "Update checks",
                format!("‹ {} ›", draft.updates.check.label()),
                glintdiff_core::updates::privacy_note(draft.updates.check),
            ));
            lines.push(field_row(
                UPDATES_ROW + 1,
                "Release channel",
                format!("‹ {} ›", draft.updates.channel.label()),
                "Stable releases only, or include alpha/beta/rc prereleases",
            ));
            let check_action_label = if model.update_status.is_busy() {
                "Checking…".to_string()
            } else {
                "[ Check for updates ]".to_string()
            };
            lines.push(field_row(
                UPDATES_CHECK_NOW_ROW,
                "Check now",
                check_action_label,
                &model.update_status.status_line(),
            ));
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                "   Workspace",
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ));
            lines.push(field_row(
                WORKSPACE_ROW,
                "Remember recent repositories",
                bool_badge(draft.ui.remember_recent_repositories),
                "Home, Open Recent, Review Queue clones",
            ));
            lines.push(field_row(
                WORKSPACE_ROW + 1,
                "Mouse",
                bool_badge(draft.ui.terminal_mouse),
                "terminal: click and scroll · off: the terminal selects text",
            ));
        }
        SettingsSection::Appearance => {
            lines.push(Line::styled(
                "   Theme & Window",
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ));
            let theme_label = if draft.ui.theme.eq_ignore_ascii_case("auto") {
                format!("auto ({})", model.theme.label)
            } else {
                model
                    .theme_registry
                    .get(&draft.ui.theme)
                    .map(|th| format!("{} ({})", th.label, th.id))
                    .unwrap_or_else(|| draft.ui.theme.clone())
            };
            lines.push(field_row(
                0,
                "Active theme",
                theme_label,
                "live preview · ←/→ or Enter",
            ));
            lines.push(field_row(
                1,
                "Side panel open",
                bool_badge(draft.ui.inspector_open),
                "default state on launch",
            ));
            entry_rows(&mut lines);
            // The directory this process loads them from, not a path written out here.
            if let Some(theme_files) = model.config_paths.theme_files_label() {
                lines.push(Line::raw(""));
                lines.push(Line::styled(
                    format!("   Tip: Custom themes are loaded from {theme_files}"),
                    Style::default().fg(t.muted),
                ));
            }
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                "   Fonts",
                Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
            ));
            fonts::push_lines(
                &mut lines,
                &draft.ui.fonts,
                APPEARANCE_WINDOW_ROWS,
                t,
                &field_row,
            );
        }
        SettingsSection::Diff => {
            lines.push(field_row(
                0,
                "Default context lines",
                draft.diff.context_lines.to_string(),
                "0..=50 lines around hunks",
            ));
            lines.push(field_row(
                1,
                "Ignore whitespace by default",
                bool_badge(draft.diff.ignore_whitespace),
                "live preview",
            ));
            lines.push(field_row(
                2,
                "Soft wrap by default",
                bool_badge(draft.diff.soft_wrap),
                "live preview",
            ));
            lines.push(field_row(
                3,
                "Side-by-side min columns",
                format!("{} cols", draft.diff.side_by_side_min_cols),
                "60..=400 (auto-collapses narrower)",
            ));
            lines.push(field_row(
                4,
                "Overview rail",
                bool_badge(draft.diff.overview_rail),
                "live preview",
            ));
            for (i, class) in PreviewClass::ALL.into_iter().enumerate() {
                lines.push(field_row(
                    5 + i,
                    match class {
                        PreviewClass::Image => "Images open as",
                        PreviewClass::Svg => "SVG opens as",
                        PreviewClass::Markdown => "Markdown opens as",
                        PreviewClass::Html => "HTML opens as",
                        PreviewClass::Table => "CSV / TSV opens as",
                    },
                    draft.diff.preview.mode(class).label().to_string(),
                    match class {
                        PreviewClass::Image => "preview needs terminal graphics",
                        PreviewClass::Svg => "rendered in glintdiff-gui only",
                        PreviewClass::Markdown => "M toggles per file",
                        PreviewClass::Html => "inert text preview · M toggles",
                        PreviewClass::Table => "aligned table · M toggles",
                    },
                ));
            }
        }
        SettingsSection::Editor => {
            let cmd_display = draft
                .editor
                .command
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("(auto: $VISUAL → $EDITOR → vi)")
                .to_string();
            lines.push(field_row(
                0,
                "Editor command template",
                cmd_display,
                "Enter to edit",
            ));
            let (resolved_cmd, resolved_args) = draft.editor_command(Path::new("src/main.rs"), 42);
            let preview = if resolved_args.is_empty() {
                resolved_cmd
            } else {
                format!("{resolved_cmd} {}", resolved_args.join(" "))
            };
            lines.push(Line::raw(""));
            lines.push(Line::from(vec![
                Span::styled(
                    "   Resolved preview (src/main.rs:42): ",
                    Style::default().fg(t.muted),
                ),
                Span::styled(preview, Style::default().fg(t.good)),
            ]));
            lines.push(Line::styled(
                "   Placeholders: {path} and {line}. Leave blank to use $VISUAL → $EDITOR → vi.",
                Style::default().fg(t.muted),
            ));
        }
        SettingsSection::Providers => {
            let mut idx = 0;
            for kind in ProviderKind::ALL {
                let setup = settings.providers.get(kind);
                if kind != ProviderKind::ALL[0] {
                    lines.push(Line::raw(""));
                }
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("   {}", kind.title()),
                        Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("  {}", kind.purpose()),
                        Style::default().fg(t.muted),
                    ),
                ]));
                for field in setup.visible_fields() {
                    let info = setup.field_info(field);
                    let raw = setup.value(field);
                    let (value, hint) = if field == SetupField::Method {
                        (format!("‹ {raw} ›"), "←/→ or Enter to change".to_string())
                    } else if field.is_secret() {
                        let status = setup.secret_status(field);
                        (
                            format!(
                                "{}  [{}]",
                                opt_display(Some(raw), "(unset)"),
                                status.badge()
                            ),
                            secret_hint(status, info.hint).to_string(),
                        )
                    } else {
                        let fallback = if info.placeholder.is_empty() {
                            "(unset)".to_string()
                        } else {
                            format!("(e.g. {})", info.placeholder)
                        };
                        (opt_display(Some(raw), &fallback), info.hint.to_string())
                    };
                    lines.push(field_row(idx, info.label, value, &hint));
                    idx += 1;
                    if field == SetupField::McpServer
                        && let Some(said) = setup.login_removed_by(raw)
                    {
                        lines.push(Line::styled(
                            format!("     ! {said}"),
                            Style::default().fg(t.warn),
                        ));
                    }
                }
                lines.push(Line::styled(
                    format!("     {}", setup.help()),
                    Style::default().fg(t.muted),
                ));
                if let Some(problem) = setup.problem() {
                    lines.push(Line::styled(
                        format!("     ! {problem}"),
                        Style::default().fg(t.crit),
                    ));
                }
            }
            if changes.entries(Section::Providers).next().is_some() {
                lines.push(Line::raw(""));
                entry_rows(&mut lines);
            }
        }
        SettingsSection::Comments => labels::push_lines(
            &mut lines,
            &draft.comments,
            &settings.labels,
            settings.field_index,
            t,
            &field_row,
        ),
        SettingsSection::QueueViews => views::push_lines(
            &mut lines,
            &draft.review_queue,
            &settings.views,
            settings.field_index,
            t,
            &field_row,
        ),
        SettingsSection::Patterns => {
            let shown = shown_patterns(model, settings, changes);
            patterns::push_lines(&mut lines, &shown, &row_of);
        }
        SettingsSection::Assistant => {
            let cfg = &draft.assistant;
            for (idx, field) in assistant_setup::visible_fields(cfg).into_iter().enumerate() {
                let info = field.info();
                let raw = assistant_setup::value(cfg, field);
                let (value, hint) = match field.kind() {
                    FieldKind::Choice => {
                        (format!("‹ {raw} ›"), "←/→ or Enter to change".to_string())
                    }
                    FieldKind::Toggle => (
                        bool_badge(assistant_setup::toggle_value(cfg, field)),
                        info.hint.to_string(),
                    ),
                    FieldKind::Secret => {
                        let status = assistant_setup::secret_status(cfg, field);
                        (
                            format!(
                                "{}  [{}]",
                                opt_display(Some(&raw), &format!("({})", info.placeholder)),
                                status.badge()
                            ),
                            match status {
                                SecretStatus::Invalid => "raw keys forbidden".to_string(),
                                _ => info.hint.to_string(),
                            },
                        )
                    }
                    FieldKind::Text => (
                        opt_display(Some(&raw), &format!("({})", info.placeholder)),
                        info.hint.to_string(),
                    ),
                };
                // What Code Mode may do is said below the row, where it also shows while the
                // row says how it changed.
                let below = field == AssistantField::AllowCodeMode;
                lines.push(field_row(
                    idx,
                    info.label,
                    value,
                    if below { "" } else { &hint },
                ));
                if below {
                    lines.push(Line::styled(
                        format!("     {hint}"),
                        Style::default().fg(t.muted),
                    ));
                }
                if let Some(note) = assistant_setup::note(cfg, field) {
                    lines.push(Line::styled(
                        format!("     ! {note}"),
                        Style::default().fg(t.warn),
                    ));
                }
            }
            lines.push(Line::raw(""));
            trusted::push_lines(
                &mut lines,
                &settings.trusted,
                assistant_setup::visible_fields(cfg).len(),
                t,
                &field_row,
            );
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                format!("   {}", assistant_setup::help(cfg)),
                Style::default().fg(t.muted),
            ));
            if let Some(problem) = assistant_setup::problem(cfg) {
                lines.push(Line::styled(
                    format!("   ! {problem}"),
                    Style::default().fg(t.crit),
                ));
            }
            lines.push(Line::styled(
                "   API keys are read from the named environment variable or macOS Keychain entry; they are never stored.",
                Style::default().fg(t.muted),
            ));
        }
    }

    lines
}

fn bool_badge(val: bool) -> String {
    if val {
        "[✓] On".to_string()
    } else {
        "[ ] Off".to_string()
    }
}

fn opt_display(val: Option<&str>, fallback: &str) -> String {
    val.map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

fn secret_hint(status: SecretStatus, fallback: &'static str) -> &'static str {
    match status {
        SecretStatus::Invalid => "raw tokens forbidden",
        _ => fallback,
    }
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1]);
    horizontal[1]
}
