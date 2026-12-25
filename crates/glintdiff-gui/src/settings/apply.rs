//! A setting that is changed on a page: applied at once, then written.
//!
//! - [`AppState::change_settings`] is the one way a page changes a setting. The change is
//!   checked first; one that cannot be used is refused, and its row says why. One that can is
//!   what the window runs with from then on ([`AppState::settings_applied`] says what each
//!   setting does), and it is handed to the writer.
//! - Writes go through one thread, in order ([`ConfigWriter`]). Each reads `config.toml` again
//!   and changes only the keys the change is about, so what the terminal app, another window or
//!   an editor changed meanwhile is kept, and shows here once the answer is in.
//! - A change that could not be written stays in effect until the app is closed, and its row
//!   says so ([`Unsaved`]). Nothing writes it later by itself: the reader presses **Try again**,
//!   on the row or for all of them, changes the setting once more, or takes the value the file
//!   has by then. A quit asks about it, and when the session ends one last attempt is made
//!   where nobody else changed the file. A file that cannot be read is never written.
//! - A slider applies while it is dragged and is written when it is let go of.
//! - A text is applied by `Enter` or when its field is left. A text that cannot be used stays
//!   in its field, with the reason below it, and changes nothing. So does an MCP server in place
//!   of one that has a login: that would be removed, and only the button on its row does it.
//! - What takes more than one row to say, a connection or an agent, stays in its form until it
//!   is filled in. What is in use stays in use until then.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use glintdiff_core::assistant_setup::{self, AGENT_CHANGED_MESSAGE, AssistantField, FieldKind};
use glintdiff_core::autolink_settings::PatternScope;
use glintdiff_core::config::{
    AppConfig, AssistantBackend, AssistantConfig, SecretStatus, blocks_settings_save,
};
use glintdiff_core::config_paths::ConfigPaths;
use glintdiff_core::config_unsaved::{
    Again, Part, Unsaved, Written, assistant_problem, write_parts,
};
use glintdiff_core::config_write::{ConfigChanges, ConfigWriter};
use glintdiff_core::font_settings::{self, FontField, FontRole};
use glintdiff_core::provider_setup::{ProviderKind, ProviderSetup, ProviderSetups, SetupField};
use glintdiff_core::review_queue::query::ViewQuery;
use glintdiff_core::review_queue::view_settings::{SavedViews, ViewForm, save_views};
use glintdiff_core::settings_changes::{
    ChangeTracker, EntryTable, Section, SettingId, value_on_screen,
};
use glintdiff_core::theme::{ThemeOverride, ThemeRegistry};
use rune::TextEdit;

use super::{SettingsSection, Undo, Undoable, text_edit_from};
use crate::{AppState, WorkspaceView};

/// What a row of a page is about: what its change mark, its **Reset** and the reason a change
/// was refused or not written belong to.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RowRef {
    Setting(SettingId),
    /// An entry of a table of `config.toml` that has no editor here.
    Entry(EntryTable, String),
}

impl From<SettingId> for RowRef {
    fn from(id: SettingId) -> Self {
        Self::Setting(id)
    }
}

/// What a row says when a key or token is typed in place of a reference to one.
pub(super) const RAW_SECRET: &str =
    "Raw keys are not accepted: enter the name of an environment variable or keychain:<service>.";

/// The text field of a setting: what is typed and what is applied.
#[derive(Clone, Debug, Default)]
pub struct SettingText {
    pub edit: TextEdit,
    applied: String,
}

impl SettingText {
    fn showing(value: &str) -> Self {
        Self {
            edit: text_edit_from(Some(value)),
            applied: value.to_string(),
        }
    }

    /// Whether something is typed that is not applied yet.
    pub fn is_dirty(&self) -> bool {
        self.edit.text.trim() != self.applied.trim()
    }
}

/// The settings that are typed.
pub fn text_settings() -> impl Iterator<Item = SettingId> {
    let providers = ProviderKind::ALL.into_iter().flat_map(|kind| {
        SetupField::TEXT_FIELDS
            .into_iter()
            .map(move |field| SettingId::Provider(kind, field))
    });
    std::iter::once(SettingId::EditorCommand)
        .chain(providers)
        .chain(
            AssistantField::TEXT_FIELDS
                .into_iter()
                .map(SettingId::Assistant),
        )
        .chain(
            FontRole::ALL
                .into_iter()
                .map(|role| SettingId::Font(role, FontField::Family)),
        )
}

/// A change of one or more rows, which is written as one.
type RowsPart = Part<RowRef>;

/// The writes of the window, and what could not be written. They outlive the review on screen
/// and the Settings page.
#[derive(Default)]
pub struct SettingsWrites {
    writer: Option<ConfigWriter<Answer>>,
    /// What was asked for and has no answer yet, one per write.
    asked: VecDeque<Vec<RowsPart>>,
    unsaved: Unsaved<RowRef>,
    /// The custom themes the window's list of themes was made with.
    themes: BTreeMap<String, ThemeOverride>,
}

impl SettingsWrites {
    /// The writes of a window that runs with `file`.
    pub(super) fn new(file: &AppConfig) -> Self {
        Self {
            unsaved: Unsaved::new(file.clone()),
            themes: file.themes.clone(),
            ..Self::default()
        }
    }

    /// Whether a write has not been answered yet.
    pub fn is_writing(&self) -> bool {
        self.writer.as_ref().is_some_and(ConfigWriter::is_writing)
    }

    /// Whether a change is on its way to the file, which could still change what it says.
    fn is_changing(&self) -> bool {
        self.asked.iter().any(|parts| !parts.is_empty())
    }

    fn asked(&self) -> impl Iterator<Item = &ConfigChanges> {
        self.asked.iter().flatten().map(|part| &part.changes)
    }
}

/// What a row says whose change is in use and not in the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotSavedNote {
    pub why: String,
    /// What the file says instead, when somebody changed it there meanwhile.
    pub file_says: Option<String>,
}

/// What a job of the writer's thread came to.
struct Outcome {
    written: Written,
    /// The list of themes and the custom ones it was made with, when those changed.
    themes: Option<(BTreeMap<String, ThemeOverride>, ThemeRegistry)>,
}

enum Answer {
    /// The answer to the oldest of [`SettingsWrites::asked`].
    Written(Box<Outcome>),
    /// "Save as view".
    View {
        form: Box<ViewForm>,
        from: Option<Box<ViewQuery>>,
        saved: Result<Option<SavedViews>, String>,
    },
}

const GAVE_UP: &str = "the settings could not be written";
/// How long a window that closes waits for a write that is still on its way.
const LAST_WAIT: Duration = Duration::from_secs(1);

impl AppState {
    // ----- Changing -----------------------------------------------------------------------

    /// Changes settings, applies them and has them written. `false` when the change cannot be
    /// used: nothing changed then, and the rows say why.
    pub fn change_settings(
        &mut self,
        rows: &[RowRef],
        change: impl FnOnce(&mut AppConfig),
    ) -> bool {
        match self.apply_change(rows, change) {
            Some(before) => {
                self.write_settings(&before, rows.to_vec());
                true
            }
            None => false,
        }
    }

    /// Checks a change of `rows` and applies it. Answers with the settings from before; `None`
    /// when it cannot be used.
    fn apply_change(
        &mut self,
        rows: &[RowRef],
        change: impl FnOnce(&mut AppConfig),
    ) -> Option<AppConfig> {
        self.finish_slide();
        let before = self.app_config.clone();
        let mut after = before.clone();
        change(&mut after);
        if let Some(problem) = self.new_problem(&before, &after) {
            for row in rows {
                self.settings.problems.insert(row.clone(), problem.clone());
            }
            return None;
        }
        for row in rows {
            self.settings.problems.remove(row);
        }
        // What was answered before a restart that did not happen is no answer about this.
        self.quit_answer = None;
        self.app_config = after;
        self.settings.providers.follow(&before, &self.app_config);
        self.settings_applied(&before);
        Some(before)
    }

    /// A problem `after` has and `before` had not. Problems elsewhere in the file do not stand
    /// in the way of a change that has nothing to do with them.
    fn new_problem(&self, before: &AppConfig, after: &AppConfig) -> Option<String> {
        let themes: Vec<&str> = self
            .theme_registry
            .list()
            .into_iter()
            .map(|t| t.id.as_str())
            .collect();
        let known = before.validate(Some(&themes));
        after
            .validate(Some(&themes))
            .into_iter()
            .find(|issue| blocks_settings_save(issue) && !known.contains(issue))
            .map(|issue| issue.message)
    }

    /// [`Self::change_settings`] for one setting.
    pub fn change_setting(&mut self, id: SettingId, change: impl FnOnce(&mut AppConfig)) -> bool {
        self.change_settings(&[id.into()], change)
    }

    /// A slider of `id` moved: shown at once, and applied and written when it is let go of
    /// (`done`), so that a drag is one change.
    pub fn slide_setting(
        &mut self,
        id: SettingId,
        done: bool,
        change: impl FnOnce(&mut AppConfig),
    ) {
        if self
            .settings
            .slide
            .as_ref()
            .is_some_and(|(_, sliding)| *sliding != id)
        {
            self.finish_slide();
        }
        if self.settings.slide.is_none() {
            self.settings.slide = Some((Box::new(self.app_config.clone()), id));
        }
        change(&mut self.app_config);
        if done {
            self.finish_slide();
        }
    }

    /// Applies and writes what a slider was moved to.
    pub(crate) fn finish_slide(&mut self) {
        let Some((before, id)) = self.settings.slide.take() else {
            return;
        };
        self.settings_applied(&before);
        self.write_settings(&before, vec![id.into()]);
    }

    /// A theme card. Choosing the theme that is configured already still shows it, when
    /// something else was picked for this session.
    pub fn choose_theme_setting(&mut self, spec: &str) {
        let same = self.app_config.ui.theme.eq_ignore_ascii_case(spec);
        if !same && !self.change_setting(SettingId::Theme, |c| c.ui.theme = spec.to_string()) {
            return;
        }
        if self.theme_from_command_line().is_none() {
            self.preview_theme_spec(spec, self.system_dark.get());
        }
    }

    /// The theme `--theme` names, which is what this run shows.
    pub(crate) fn theme_from_command_line(&self) -> Option<&str> {
        self.config
            .cli_theme
            .as_deref()
            .filter(|spec| !spec.trim().is_empty())
    }

    // ----- Texts --------------------------------------------------------------------------

    /// What a text setting is now, as its field shows it.
    fn text_value(&self, id: SettingId) -> String {
        match id {
            SettingId::EditorCommand => self.app_config.editor.command.clone().unwrap_or_default(),
            SettingId::Provider(kind, field) => {
                self.settings.providers.get(kind).value(field).to_string()
            }
            SettingId::Assistant(field) => assistant_setup::value(&self.assistant_form(), field),
            SettingId::Font(role, FontField::Family) => {
                font_settings::family(&self.app_config.ui.fonts, role)
                    .trim()
                    .to_string()
            }
            _ => String::new(),
        }
    }

    /// Shows the settings in the text fields. What is typed and not applied stays typed.
    pub(crate) fn sync_setting_texts(&mut self) {
        for id in text_settings() {
            let value = self.text_value(id);
            let field = self.settings.texts.entry(id).or_default();
            if field.is_dirty() {
                field.applied = value;
            } else if field.applied != value || field.edit.text.trim() != value.trim() {
                *field = SettingText::showing(&value);
            }
        }
    }

    /// Something was typed: what was wrong with the text before may not be any more.
    pub(crate) fn setting_text_edited(&mut self, id: SettingId) {
        self.settings.problems.remove(&id.into());
    }

    /// `Enter` in the field of a text setting, or the field is left: what is typed is applied.
    /// `false` when it cannot be used, or waits for an answer.
    pub fn commit_setting_text(&mut self, id: SettingId) -> bool {
        if let SettingId::Provider(kind, SetupField::McpServer) = id
            && self.settings.login_at_stake(kind).is_some()
        {
            return false;
        }
        self.apply_setting_text(id)
    }

    /// Applies what is typed, also when the login of a server goes with it: that was answered.
    pub(crate) fn apply_setting_text(&mut self, id: SettingId) -> bool {
        let Some(field) = self.settings.texts.get(&id) else {
            return true;
        };
        if !field.is_dirty() {
            self.settings.problems.remove(&id.into());
            return true;
        }
        let typed = field.edit.text.trim().to_string();
        let done = match id {
            SettingId::EditorCommand => self.change_setting(id, |c| {
                c.editor.command = (!typed.is_empty()).then(|| typed.clone());
            }),
            SettingId::Font(role, FontField::Family) => self.change_setting(id, |c| {
                font_settings::set_family(&mut c.ui.fonts, role, &typed);
            }),
            SettingId::Assistant(field) => self.commit_assistant_text(field, &typed),
            SettingId::Provider(kind, field) => {
                self.change_provider(kind, id, |form| form.set_value(field, &typed))
            }
            _ => true,
        };
        if done {
            self.drop_typed(id);
        }
        done
    }

    fn commit_assistant_text(&mut self, field: AssistantField, typed: &str) -> bool {
        let id = SettingId::Assistant(field);
        let mut tried = self.app_config.assistant.clone();
        if let Err(why) = assistant_setup::set_text(&mut tried, field, typed) {
            self.settings.problems.insert(id.into(), why);
            return false;
        }
        if field.kind() == FieldKind::Secret
            && assistant_setup::secret_status(&tried, field) == SecretStatus::Invalid
        {
            self.settings
                .problems
                .insert(id.into(), RAW_SECRET.to_string());
            return false;
        }
        self.change_assistant(field, |assistant| {
            // It was tried above.
            let _ = assistant_setup::set_text(assistant, field, typed);
        })
    }

    /// Applies every text that is typed and not applied: the page or its section is left.
    pub(crate) fn commit_setting_texts(&mut self) {
        let typed: Vec<SettingId> = self
            .settings
            .texts
            .iter()
            .filter(|(_, field)| field.is_dirty())
            .map(|(id, _)| *id)
            .collect();
        for id in typed {
            self.commit_setting_text(id);
        }
    }

    // ----- The assistant ------------------------------------------------------------------

    /// The assistant as its page shows it: the configured one, or an agent that is being chosen
    /// and has no command yet.
    pub(crate) fn assistant_form(&self) -> Cow<'_, AssistantConfig> {
        let assistant = &self.app_config.assistant;
        if self.settings.choosing_agent {
            Cow::Owned(assistant_setup::with_open_agent(assistant))
        } else {
            Cow::Borrowed(assistant)
        }
    }

    /// The settings as the pages show them.
    pub(crate) fn shown_config(&self) -> Cow<'_, AppConfig> {
        if self.settings.choosing_agent {
            let mut shown = self.app_config.clone();
            shown.assistant = assistant_setup::with_open_agent(&shown.assistant);
            Cow::Owned(shown)
        } else {
            Cow::Borrowed(&self.app_config)
        }
    }

    /// Changes a row of the assistant. An agent without a command cannot be started: choosing
    /// one stays in the form, and the assistant from before answers, until a known agent or a
    /// typed command applies both.
    pub(crate) fn change_assistant(
        &mut self,
        field: AssistantField,
        edit: impl FnOnce(&mut AssistantConfig),
    ) -> bool {
        use AssistantField::{AcpAgent, AcpCommand, Backend};
        let id = SettingId::Assistant(field);
        if !matches!(field, Backend | AcpAgent | AcpCommand) {
            return self.change_setting(id, |c| edit(&mut c.assistant));
        }
        let mut form = self.assistant_form().into_owned();
        edit(&mut form);
        // Emptying the command of the agent in use is a mistake, which its row says.
        let emptied = field == AcpCommand && !self.settings.choosing_agent;
        if assistant_setup::agent_is_open(&form) && !emptied {
            self.open_agent_choice(&[id.into()]);
            return true;
        }
        let chosen = std::mem::take(&mut self.settings.choosing_agent);
        let mut rows = vec![RowRef::from(id)];
        if chosen && field != Backend {
            // What was being chosen applies with it.
            rows.push(SettingId::Assistant(Backend).into());
        }
        let done = self.change_settings(&rows, |c| {
            c.assistant.backend = form.backend;
            if field != Backend {
                c.assistant.acp.command = form.acp.command;
            }
        });
        // The answer of the write can have opened the choice again.
        self.settings.choosing_agent |= chosen && !done;
        done
    }

    fn open_agent_choice(&mut self, rows: &[RowRef]) {
        for row in rows {
            self.settings.problems.remove(row);
        }
        self.settings.choosing_agent = true;
        self.sync_setting_texts();
    }

    /// Picks an agent. One that takes the place of a command somebody typed can be undone.
    pub(crate) fn pick_agent(&mut self, at: usize) {
        let acp = &self.app_config.assistant.acp;
        let own =
            (acp.preset().is_none() && !acp.command.trim().is_empty()).then(|| acp.command.clone());
        let pick = |s: &mut Self| {
            s.change_assistant(AssistantField::AcpAgent, |assistant| {
                assistant_setup::set_choice_index(assistant, AssistantField::AcpAgent, at);
            });
        };
        self.settings.undo = None;
        match own {
            Some(own) => self.with_undo(
                &SettingId::Assistant(AssistantField::AcpAgent).into(),
                |_| {
                    let program = assistant_setup::program_name(&own);
                    format!("Replaced your command “{program}”.")
                },
                pick,
            ),
            None => pick(self),
        }
        // A known agent brings its command along.
        self.sync_setting_texts();
    }

    // ----- Providers ----------------------------------------------------------------------

    /// Changes how a provider connects. A connection that is not filled in yet stays in the
    /// form, whose note says what is missing; the connection saved before is used until then.
    pub(crate) fn change_provider(
        &mut self,
        kind: ProviderKind,
        id: SettingId,
        edit: impl FnOnce(&mut ProviderSetup),
    ) -> bool {
        let old = self.settings.providers.get(kind).clone();
        let mut form = old.clone();
        edit(&mut form);
        // One that is in the file already is said on its own row, and stops no other change.
        let raw = |field: &SetupField| {
            field.is_secret()
                && form.secret_status(*field) == SecretStatus::Invalid
                && form.value(*field) != old.value(*field)
        };
        if form.visible_fields().iter().any(raw) {
            // Not kept anywhere but in the field it was typed into.
            self.settings
                .problems
                .insert(id.into(), RAW_SECRET.to_string());
            return false;
        }
        *self.settings.providers.get_mut(kind) = form.clone();
        if form.problem().is_some() {
            self.settings.problems.remove(&id.into());
        } else if !self.change_setting(id, |c| form.apply(c)) {
            *self.settings.providers.get_mut(kind) = old;
            return false;
        }
        self.sync_setting_texts();
        true
    }

    // ----- Reset --------------------------------------------------------------------------

    /// **Reset** on a row: the setting has its default again, and its key leaves the file.
    pub fn reset_setting_row(&mut self, row: &RowRef) {
        self.settings.problems.remove(row);
        let defaults = ChangeTracker::default();
        match row {
            RowRef::Setting(id @ SettingId::Provider(kind, _)) => {
                let mut config = self.app_config.clone();
                let mut forms = self.settings.providers.clone();
                defaults.reset_to_default(&mut config, &mut forms, *id);
                let form = forms.get(*kind).clone();
                self.drop_typed(*id);
                self.change_provider(*kind, *id, |now| *now = form);
            }
            RowRef::Setting(
                id @ SettingId::Assistant(
                    field @ (AssistantField::Backend
                    | AssistantField::AcpAgent
                    | AssistantField::AcpCommand),
                ),
            ) => {
                self.drop_typed(*id);
                if *field == AssistantField::Backend {
                    self.change_assistant(*field, |assistant| {
                        assistant.backend = AssistantBackend::default();
                    });
                } else {
                    // Their default is that no agent is chosen.
                    self.open_agent_choice(std::slice::from_ref(row));
                }
            }
            RowRef::Setting(id) => {
                let id = *id;
                self.drop_typed(id);
                self.with_undo(
                    row,
                    |_| "Back to the default.".to_string(),
                    |s| {
                        let mut forms = s.settings.providers.clone();
                        s.change_setting(id, |c| defaults.reset_to_default(c, &mut forms, id));
                    },
                );
                self.after_reset(id);
            }
            RowRef::Entry(table, name) => self.with_undo(
                row,
                |_| format!("Removed {}.", table.label(name)),
                |s| {
                    s.change_settings(std::slice::from_ref(row), |c| {
                        defaults.reset_entry(c, *table, name);
                    });
                },
            ),
        }
        self.sync_setting_texts();
    }

    /// The field shows what the setting is, whatever is typed in it.
    pub(crate) fn drop_typed(&mut self, id: SettingId) {
        let value = self.text_value(id);
        if let Some(field) = self.settings.texts.get_mut(&id) {
            *field = SettingText::showing(&value);
        }
    }

    fn after_reset(&mut self, id: SettingId) {
        match id {
            SettingId::Theme if self.theme_from_command_line().is_none() => {
                let spec = self.app_config.ui.theme.clone();
                self.preview_theme_spec(&spec, self.system_dark.get());
            }
            SettingId::CommentLabels => self.close_label_card(),
            SettingId::ReviewQueueViews => self.close_view_card(),
            SettingId::IssueLinkPatterns => {
                self.patterns_ui.form.notice = None;
                if self.patterns_ui.form.draft.scope == PatternScope::AllRepositories {
                    self.close_pattern_card();
                }
            }
            _ => {}
        }
    }

    /// **Reset these**: the question. Nothing is reset yet.
    pub fn ask_reset_section(&mut self) {
        self.finish_slide();
        self.settings.reset_question = Some(self.settings.section);
        self.pending_focus = Some(super::page::RESET_DIALOG_KEY);
    }

    /// Keep them.
    pub fn cancel_reset_section(&mut self) {
        if self.settings.reset_question.take().is_some() {
            self.pending_focus = Some(super::SETTINGS_PAGE_KEY);
        }
    }

    /// Resets the page the question is about.
    pub fn confirm_reset_section(&mut self) {
        let Some(section) = self.settings.reset_question.take() else {
            return;
        };
        self.pending_focus = Some(super::SETTINGS_PAGE_KEY);
        let rows = self.changed_rows(section);
        let section = section.changes_section();
        for row in &rows {
            if let RowRef::Setting(id) = row {
                self.settings.problems.remove(row);
                self.drop_typed(*id);
            }
        }
        let mut forms = self.settings.providers.clone();
        let Some(before) = self.apply_change(&rows, |c| {
            ChangeTracker::default().reset_section(c, &mut forms, section);
        }) else {
            return;
        };
        let parts = self.parts_of_reset(&before, rows.clone());
        self.write_changes(parts);
        match section {
            Section::Providers => self.settings.providers = forms,
            Section::Assistant => self.settings.choosing_agent = false,
            _ => {}
        }
        self.settings.undo = None;
        for id in rows.iter().filter_map(|row| match row {
            RowRef::Setting(id) => Some(*id),
            RowRef::Entry(..) => None,
        }) {
            self.after_reset(id);
        }
        if section == Section::Appearance {
            self.fonts_ui.session_size = None;
        }
        self.sync_setting_texts();
    }

    /// What **Reset these** made of `before`, with one part for each of `rows`, so that one that
    /// cannot be written stops no other. Which assistant answers and what starts it are one:
    /// half of that is refused.
    fn parts_of_reset(&self, before: &AppConfig, rows: Vec<RowRef>) -> Vec<RowsPart> {
        let defaults = ChangeTracker::default();
        let (agent, others) = rows.into_iter().partition::<Vec<_>, _>(is_choice_of_agent);
        let mut groups: Vec<Vec<RowRef>> = others.into_iter().map(|row| vec![row]).collect();
        if !agent.is_empty() {
            groups.push(agent);
        }
        let mut written = before.clone();
        let mut resets = Vec::new();
        for rows in groups {
            let mut after = before.clone();
            let mut forms = ProviderSetups::from_config(before);
            for row in &rows {
                match row {
                    RowRef::Setting(id) => defaults.reset_to_default(&mut after, &mut forms, *id),
                    RowRef::Entry(table, name) => defaults.reset_entry(&mut after, *table, name),
                }
            }
            let changes = ConfigChanges::between(before, &after);
            written = changes.applied_to(&written).unwrap_or(written);
            resets.push((rows, changes));
        }
        // What belongs to a row and is no value of it, such as the server of a connection.
        let rest = ConfigChanges::between(&written, &self.app_config);
        if let Some((_, first)) = resets.first_mut() {
            first.then(rest);
        }
        let part = |(rows, changes)| part_of(before, rows, changes);
        resets.into_iter().map(part).collect()
    }

    /// The rows of a section that are not at their default, on the page or in what is used
    /// while the page shows a choice that is not filled in.
    pub(crate) fn changed_rows(&self, section: SettingsSection) -> Vec<RowRef> {
        let tracker = ChangeTracker::default();
        let section = section.changes_section();
        let mut rows: Vec<RowRef> = Vec::new();
        let in_use = ProviderSetups::from_config(&self.app_config);
        for (config, forms) in [
            (self.shown_config(), &self.settings.providers),
            (Cow::Borrowed(&self.app_config), &in_use),
        ] {
            let changes = tracker.changes(&config, forms);
            let settings = changes.changed_settings(section).map(RowRef::Setting);
            let entries = changes
                .entries(section)
                .map(|entry| RowRef::Entry(entry.table, entry.name.to_string()));
            for row in settings.chain(entries) {
                if !rows.contains(&row) {
                    rows.push(row);
                }
            }
        }
        rows
    }

    /// Does `act`, which takes something of the reviewer's own out of `row`, and offers to undo
    /// it.
    pub(crate) fn with_undo(
        &mut self,
        row: &RowRef,
        said: impl FnOnce(&Self) -> String,
        act: impl FnOnce(&mut Self),
    ) {
        let before = Undoable::of(row, &self.app_config);
        act(self);
        let after = Undoable::of(row, &self.app_config);
        if let (Some(before), Some(after)) = (before, after)
            && before != after
        {
            self.settings.undo = Some(Undo {
                of: row.clone(),
                said: said(self),
                before,
                after,
            });
            // The button that was pressed is gone with its row, which can be far below.
            self.pending_focus = Some(super::page::UNDO_KEY);
            self.settings.scroll_to = Some(super::page::UNDO_KEY.to_string());
        }
    }

    /// The removal from `row` that can be undone: the setting is still as it left it.
    pub(crate) fn undo_of(&self, row: &RowRef) -> Option<&Undo> {
        self.settings.undo.as_ref().filter(|undo| {
            undo.of == *row && Undoable::of(row, &self.app_config).as_ref() == Some(&undo.after)
        })
    }

    /// **Undo**. Answers with the key of the control the keyboard goes on to.
    pub fn undo_setting_removal(&mut self) -> Option<String> {
        let undo = self.settings.undo.take()?;
        if Undoable::of(&undo.of, &self.app_config).as_ref() != Some(&undo.after) {
            return None;
        }
        self.settings.labels.notice = None;
        self.settings.views.notice = None;
        self.patterns_ui.form.notice = None;
        self.settings.choosing_agent &= !matches!(undo.before, Undoable::Agent(..));
        self.change_settings(std::slice::from_ref(&undo.of), |c| {
            undo.before.put_into(c);
        });
        self.sync_setting_texts();
        Some(match &undo.of {
            RowRef::Setting(SettingId::CommentLabels) => super::labels::ADD_LABEL_KEY.to_string(),
            RowRef::Setting(SettingId::IssueLinkPatterns) => {
                super::patterns::add_key(PatternScope::AllRepositories).to_string()
            }
            RowRef::Setting(SettingId::Assistant(_)) => super::assistant::command_input_key(),
            RowRef::Setting(_) => super::views::ADD_VIEW_KEY.to_string(),
            RowRef::Entry(table, name) => super::page::entry_remove_key(*table, name),
        })
    }

    // ----- What a setting does ------------------------------------------------------------

    /// The settings of the window changed from `before`: what each of them does at once. None
    /// of it drops a draft or moves the reader, and only a change of the assistant's own
    /// settings stops an agent.
    pub(crate) fn settings_applied(&mut self, before: &AppConfig) {
        let now = self.app_config.clone();
        // Code Mode turned off stops its agent before anything else.
        self.keep_code_mode_valid();
        if before.assistant.agent() != now.assistant.agent() {
            self.assistant_agent_changed();
        }
        if before.ui.theme != now.ui.theme && self.theme_from_command_line().is_none() {
            self.theme_spec = now.ui.theme.clone();
        }
        if before.ui.inspector_open != now.ui.inspector_open {
            self.inspector_open = now.ui.inspector_open;
        }
        if before.ui.fonts.code.size != now.ui.fonts.code.size {
            // The size that was chosen is the one to see.
            self.fonts_ui.session_size = None;
        }
        let context = before.diff.context_lines != now.diff.context_lines;
        let whitespace = before.diff.ignore_whitespace != now.diff.ignore_whitespace;
        if context {
            self.diff_opts.context_lines = now.diff.context_lines;
        }
        if whitespace {
            self.diff_opts.ignore_whitespace = now.diff.ignore_whitespace;
        }
        if context || whitespace {
            self.diff_options_changed();
        }
        if before.diff.preview != now.diff.preview {
            // A default that was chosen replaces what the session remembered.
            self.preview.modes = now.diff.preview;
        }
        if before.comments != now.comments {
            self.comment_labels = now.comments.labels();
        }
        if before.issue_links != now.issue_links {
            self.use_issue_links();
            self.sync_queue_detail();
        }
        if before.updates != now.updates {
            self.updates.sync_config(&now);
        }
        if before.ui.remember_recent_repositories != now.ui.remember_recent_repositories {
            // Turned off, the list is deleted.
            self.recent_setting_saved();
        }
        let github = before.github != now.github || before.mcp_servers != now.mcp_servers;
        if github || before.atlassian != now.atlassian {
            // A sign-in or another backend can answer what could not be fetched.
            self.link_card.previews.clear_cache();
        }
        if before.review_queue != now.review_queue {
            if github && self.review_queue_enabled() {
                self.queue.queue.reset_freshness();
                self.queue_details_reset();
            }
            // Turned off, the queue's files are deleted.
            self.review_queue_setting_saved(before.review_queue.enabled);
        } else if before.github != now.github {
            self.review_queue_github_setting_saved();
        }
    }

    /// The diff on screen is made again with other options. The reader stays where they are.
    fn diff_options_changed(&mut self) {
        if self.view() == WorkspaceView::Repo {
            return;
        }
        if let Some(path) = self.selected_path.clone()
            && self.main_view_mode == crate::MainViewMode::Diff
        {
            self.select_file(&path);
        }
    }

    /// Another assistant, or another program for it: one that is answering is stopped.
    fn assistant_agent_changed(&mut self) {
        let busy = self.assistant_runners.busy_mode().is_some();
        let code = self.code_mode();
        self.leave_code_mode();
        self.cancel_assistant();
        if busy || code {
            self.status_message = Some(AGENT_CHANGED_MESSAGE.to_string());
        }
    }

    // ----- Writing ------------------------------------------------------------------------

    /// Has the difference to `before` written, as one change of `rows`.
    fn write_settings(&mut self, before: &AppConfig, rows: Vec<RowRef>) {
        let mut before = before.clone();
        let file = self.settings.writes.unsaved.file();
        let chooses = rows.iter().any(is_choice_of_agent);
        if chooses && assistant_problem(file).is_some() && !self.settings.writes.is_changing() {
            // The window does not run with that one, so a choice is a change of the file's.
            let (assistant, file) = (&mut before.assistant, &file.assistant);
            assistant.backend = file.backend;
            assistant.acp.command.clone_from(&file.acp.command);
        }
        let changes = ConfigChanges::between(&before, &self.app_config);
        self.write_changes(vec![part_of(&before, rows, changes)]);
    }

    /// Has changes written that apply already: each by itself, whatever is not saved from before.
    fn write_changes(&mut self, mut parts: Vec<RowsPart>) {
        parts.retain(|part| !part.changes.is_empty());
        if !parts.is_empty() {
            self.run_settings_write(parts, Again::Asked);
        }
    }

    /// Writes `parts`; without any, the file is only read.
    fn run_settings_write(&mut self, parts: Vec<RowsPart>, again: Again) {
        // What the themes are read for once the write is through.
        let mut after = self.settings.writes.unsaved.clone();
        let asked: Vec<ConfigChanges> = self.settings.writes.asked().cloned().collect();
        let listed = self.settings.writes.themes.clone();
        self.settings.writes.asked.push_back(parts.clone());
        let failed = Answer::Written(Box::new(Outcome {
            written: Written {
                failed: (0..parts.len())
                    .map(|at| (at, GAVE_UP.to_string()))
                    .collect(),
                ..Written::default()
            },
            themes: None,
        }));
        self.run_settings_job(
            move |paths| {
                let written = write_parts(paths, &parts, again);
                after.answered(parts, &written);
                let now = after.in_use(&asked);
                // Reading them looks at the disk.
                let themes = (now.themes != listed)
                    .then(|| ThemeRegistry::load_from_dirs(&now, &paths.theme_dirs()))
                    .map(|registry| (now.themes, registry));
                Answer::Written(Box::new(Outcome { written, themes }))
            },
            failed,
        );
    }

    /// Settings opens, or **Read it again**: the file is read, for what was changed outside this
    /// window. Nothing is written.
    pub fn read_settings_file(&mut self) {
        if self.config_paths.file().is_some() {
            self.finish_slide();
            self.run_settings_write(Vec::new(), Again::Asked);
        }
    }

    /// **Try again** on a row that was not saved, or for all of them: what the app uses now is
    /// written. A value the file has by then and the row has not said is said first.
    pub fn try_settings_again(&mut self, row: Option<&RowRef>) {
        self.finish_slide();
        let mut rows = self.rows_not_saved().into_iter();
        let writes = &mut self.settings.writes;
        // What was changed since is on its way, and is what the reader wants.
        let changed: Vec<&RowRef> = writes.asked.iter().flatten().flat_map(|p| &p.of).collect();
        let parts = writes.unsaved.take(|_| {
            let of = rows.next().unwrap_or_default();
            row.is_none_or(|row| of.contains(row)) && !changed.iter().any(|row| of.contains(row))
        });
        if !parts.is_empty() {
            self.run_settings_write(parts, Again::Asked);
        }
    }

    /// **Use the file's value** on a row that was not saved.
    pub fn use_file_value(&mut self, row: &RowRef) {
        self.finish_slide();
        let mut rows = self.rows_not_saved().into_iter();
        let unsaved = &mut self.settings.writes.unsaved;
        unsaved.take(|_| rows.next().is_some_and(|of| of.contains(row)));
        self.settings.problems.remove(row);
        if let RowRef::Setting(id) = row {
            self.drop_typed(*id);
        }
        let before = self.adopt_settings();
        self.settings_adopted(&before);
        self.note_not_saved();
        // It may say something else again by now, and can hold other themes.
        self.read_settings_file();
    }

    /// Adds a view to the views of the file, for "Save as view".
    pub(crate) fn write_saved_view(&mut self, form: ViewForm, from: Option<ViewQuery>) {
        self.finish_slide();
        let failed = Answer::View {
            form: Box::new(form.clone()),
            from: from.clone().map(Box::new),
            saved: Err(format!("Not saved: {GAVE_UP}.")),
        };
        self.run_settings_job(
            move |paths| {
                let mut form = form;
                let saved = save_views(paths, &mut form, |form, views| form.submit(views));
                Answer::View {
                    form: Box::new(form),
                    from: from.map(Box::new),
                    saved,
                }
            },
            failed,
        );
    }

    fn run_settings_job(
        &mut self,
        job: impl FnOnce(&ConfigPaths) -> Answer + Send + 'static,
        failed: Answer,
    ) {
        let paths = &self.config_paths;
        let waker = self.repository.waker();
        self.settings
            .writes
            .writer
            .get_or_insert_with(|| {
                ConfigWriter::new(paths.clone(), move || {
                    if let Some(wake) = &waker {
                        wake();
                    }
                })
            })
            .run(job, failed);
        self.poll_settings_writes();
    }

    /// Applies the answers of the writer's thread. Headless renders, scenes and tests wait for
    /// them. Returns whether anything changed.
    pub(crate) fn poll_settings_writes(&mut self) -> bool {
        // An answer in the middle of a drag would move the slider under the pointer.
        if self.settings.slide.is_some() {
            return false;
        }
        let waits = self.background.waits();
        let mut changed = false;
        while let Some(answer) = self
            .settings
            .writes
            .writer
            .as_mut()
            .and_then(|writer| if waits { writer.wait() } else { writer.poll() })
        {
            self.settings_answered(answer);
            changed = true;
        }
        changed
    }

    fn settings_answered(&mut self, answer: Answer) {
        match answer {
            Answer::Written(outcome) => self.settings_written(*outcome),
            Answer::View { form, from, saved } => {
                let saved = match saved {
                    Ok(Some(saved)) => {
                        self.settings.writes.unsaved.saw(*saved.config.clone());
                        let before = self.adopt_settings();
                        self.note_not_saved();
                        self.queue_view_saved(&saved, from.map(|from| *from));
                        self.settings_adopted(&before);
                        return;
                    }
                    Ok(None) => Ok(()),
                    Err(sentence) => Err(sentence),
                };
                self.queue_view_not_saved(*form, saved.err());
            }
        }
    }

    /// The answer to the oldest write that was asked for, or to reading the file.
    fn settings_written(&mut self, outcome: Outcome) {
        let Outcome { written, themes } = outcome;
        let parts = self.settings.writes.asked.pop_front().unwrap_or_default();
        if let Some((_, why)) = written.failed.first()
            // The page says it on the row.
            && !self.settings.open
        {
            self.say_failed(format!(
                "Not saved: {why}. The change lasts until GlintDiff is closed."
            ));
        }
        self.settings.writes.unsaved.answered(parts, &written);
        self.settings.unreadable = written.unreadable;
        if let Some((listed, registry)) = themes {
            self.settings.writes.themes = listed;
            self.theme_registry = registry;
        }
        if written.file.is_some() {
            let before = self.adopt_settings();
            self.settings_adopted(&before);
        }
        self.note_not_saved();
        if self.settings.failed.is_empty() {
            self.settings.unsaved_only = false;
        }
        if let Some(saved) = written.saved.filter(|saved| saved.moved()) {
            self.status_message = Some(saved.message());
        }
    }

    /// The rows of each change that is not saved: the ones it was made on, and every other one
    /// on the pages that shows something else for it. Which rows there are can have changed since.
    fn rows_not_saved(&self) -> Vec<BTreeSet<RowRef>> {
        let writes = &self.settings.writes;
        let rows = writes.unsaved.iter().map(|not_saved| {
            let without = writes
                .unsaved
                .in_use_without(Some(not_saved), writes.asked());
            let mut rows = rows_that_differ(&without, &self.app_config);
            rows.extend(not_saved.of().iter().cloned());
            rows
        });
        rows.collect()
    }

    /// What the rows say about changes that are not saved.
    fn note_not_saved(&mut self) {
        let unsaved = &self.settings.writes.unsaved;
        let file = unsaved.file();
        let mut notes = BTreeMap::new();
        for (not_saved, rows) in unsaved.iter().zip(self.rows_not_saved()) {
            let overtaken = not_saved.is_overtaken(file);
            let why = match &self.settings.unreadable {
                // The page says what is wrong with the file.
                Some(_) => "Not saved. It lasts until GlintDiff is closed.".to_string(),
                None => format!(
                    "Not saved: {}. It lasts until GlintDiff is closed.",
                    not_saved.reason
                ),
            };
            for row in rows {
                let note = NotSavedNote {
                    why: why.clone(),
                    file_says: overtaken.then(|| file_says(&row, file)),
                };
                notes.insert(row, note);
            }
        }
        self.settings.failed = notes;
    }

    /// The window runs with what the file says from now on, and with what is not in it. Returns
    /// what it ran with before.
    ///
    /// It never runs with an assistant that fails the check. A choice that does with what the
    /// file says by now, a command that is gone for example, is let go of and its row says so;
    /// and while the file itself has such an assistant, the one from before answers.
    fn adopt_settings(&mut self) -> AppConfig {
        let writes = &mut self.settings.writes;
        let mut now = writes.unsaved.in_use(writes.asked());
        if let Some(problem) = assistant_problem(&now) {
            let open = assistant_setup::agent_is_open(&now.assistant);
            let runs = assistant_problem(&self.app_config).is_none();
            let rows = if assistant_problem(writes.unsaved.file()).is_none() {
                writes.unsaved.drop_assistant()
            } else if runs {
                vec![SettingId::Assistant(AssistantField::Backend).into()]
            } else {
                Vec::new()
            };
            now = writes.unsaved.in_use(writes.asked());
            if runs && assistant_problem(&now).is_some() {
                now.assistant.clone_from(&self.app_config.assistant);
            }
            let why = if open {
                "the settings file has no command that starts the agent".to_string()
            } else {
                format!("the settings file has an assistant that cannot be used ({problem})")
            };
            self.settings.choosing_agent |= open && !rows.is_empty();
            for row in rows {
                let known = self
                    .settings
                    .problems
                    .insert(row, format!("Not changed: {why}."));
                if known.is_none() && !self.settings.open {
                    self.say_failed(format!("The assistant was not changed: {why}."));
                }
            }
        }
        std::mem::replace(&mut self.app_config, now)
    }

    /// What was changed outside this window takes effect as if it had been changed here.
    fn settings_adopted(&mut self, before: &AppConfig) {
        if *before == self.app_config {
            return;
        }
        self.settings.providers.follow(before, &self.app_config);
        self.settings_applied(before);
        self.sync_setting_texts();
    }

    /// The window closes: what is typed and usable is applied, what is not saved is tried once
    /// more where nobody else changed the file, and the writes are finished. A quit has waited
    /// for them already where there was time to, and has asked about what could not be saved.
    pub fn finish_settings_writes(&mut self) {
        self.finish_slide();
        self.commit_setting_texts();
        if self.quit_answer.is_none() && self.config_paths.file().is_some() {
            let parts = self.settings.writes.unsaved.take(|_| true);
            if !parts.is_empty() {
                self.run_settings_write(parts, Again::Last);
            }
        }
        if let Some(writer) = self.settings.writes.writer.take() {
            writer.finish(LAST_WAIT);
        }
    }
}

/// Whether a row is part of what says which assistant answers and what starts it.
fn is_choice_of_agent(row: &RowRef) -> bool {
    matches!(
        row,
        RowRef::Setting(SettingId::Assistant(
            AssistantField::Backend | AssistantField::AcpAgent | AssistantField::AcpCommand
        ))
    )
}

/// `changes` of `before`, which `rows` made, with every row that shows something else for it: a
/// row that says nothing is one whose value is in the file.
fn part_of(before: &AppConfig, rows: Vec<RowRef>, changes: ConfigChanges) -> RowsPart {
    let mut of: BTreeSet<RowRef> = rows.into_iter().collect();
    if let Ok(after) = changes.applied_to(before) {
        of.extend(rows_that_differ(before, &after));
    }
    Part::new(of.into_iter().collect(), changes)
}

/// The rows of `now` that show something else than in `before`.
pub(crate) fn rows_that_differ(before: &AppConfig, now: &AppConfig) -> BTreeSet<RowRef> {
    let tracker = ChangeTracker::new(before, before);
    let changes = tracker.changes(now, &ProviderSetups::from_config(now));
    let mut rows = BTreeSet::new();
    for section in SettingsSection::ALL.map(SettingsSection::changes_section) {
        let settings = changes.changed_settings(section);
        let settings = settings.filter(|id| changes.state(*id).is_unsaved());
        rows.extend(settings.map(RowRef::Setting));
        let entries = changes.entries(section);
        let entries = entries.filter(|entry| entry.state.is_unsaved());
        rows.extend(entries.map(|entry| RowRef::Entry(entry.table, entry.name.to_string())));
    }
    rows
}

/// What the file says for a row, as a sentence, and never a key.
fn file_says(row: &RowRef, file: &AppConfig) -> String {
    match row {
        RowRef::Setting(id) => match value_on_screen(*id, file) {
            Some(value) => format!("The file says {value}."),
            None => "The file says something else.".to_string(),
        },
        RowRef::Entry(..) => "The file says something else.".to_string(),
    }
}
