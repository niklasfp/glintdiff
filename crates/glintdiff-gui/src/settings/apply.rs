//! A setting that is changed on a page: applied at once, then written.
//!
//! - [`AppState::change_settings`] is the one way a page changes a setting. The change is
//!   checked first; one that cannot be used is refused, and its row says why. One that can is
//!   what the window runs with from then on ([`AppState::settings_applied`] says what each
//!   setting does), and it is handed to the writer.
//! - Writes go through one thread, in order ([`ConfigWriter`]). Each reads `config.toml` again
//!   and changes only the keys the change is about, so what the terminal app, another window or
//!   an editor changed meanwhile is kept, and shows here once the answer is in.
//! - A change that could not be written stays in effect until the app is closed. It is tried
//!   again with every later write and whenever Settings opens; until then its row says so. A
//!   file that cannot be read is never written.
//! - A slider applies while it is dragged and is written when it is let go of.
//! - A text is applied by `Enter` or when its field is left. A text that cannot be used stays
//!   in its field, with the reason below it, and changes nothing.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use glintdiff_core::assistant_setup::{self, AssistantField, FieldKind};
use glintdiff_core::config::{AppConfig, AssistantBackend, SecretStatus, blocks_settings_save};
use glintdiff_core::config_paths::ConfigPaths;
use glintdiff_core::config_write::{ConfigChanges, ConfigWriter, WrittenConfig, reason};
use glintdiff_core::font_settings::{self, FontField, FontRole};
use glintdiff_core::provider_setup::{ProviderKind, ProviderSetup, ProviderSetups, SetupField};
use glintdiff_core::review_queue::query::ViewQuery;
use glintdiff_core::review_queue::view_settings::{SavedViews, ViewForm, save_views};
use glintdiff_core::settings_changes::{ChangeTracker, EntryTable, Section, SettingId};
use glintdiff_core::theme::{ThemeOverride, ThemeRegistry};
use rune::TextEdit;

use super::{ListSetting, SettingsSection, Undo, text_edit_from};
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
const RAW_SECRET: &str =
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

/// A change that was asked for and has no answer yet.
struct Asked {
    changes: ConfigChanges,
    rows: Vec<RowRef>,
}

/// The writes of the window. They outlive the review on screen and the Settings page.
#[derive(Default)]
pub struct SettingsWrites {
    writer: Option<ConfigWriter<Answer>>,
    asked: VecDeque<Asked>,
    /// What could not be written so far, oldest first. The writer's thread keeps it.
    unwritten: Arc<Mutex<ConfigChanges>>,
}

impl SettingsWrites {
    /// Whether a write has not been answered yet.
    pub fn is_writing(&self) -> bool {
        self.writer.as_ref().is_some_and(ConfigWriter::is_writing)
    }
}

/// What a job of the writer's thread came to.
enum Outcome {
    /// The file says `config` now. `waiting` is what still could not be written.
    File {
        config: Box<AppConfig>,
        /// Set for a write that also made the file, or moved it.
        moved: Option<String>,
        waiting: ConfigChanges,
        themes: Option<ThemeRegistry>,
    },
    /// There is no file, and nothing to write to one.
    NoFile,
    Failed {
        reason: String,
        /// The reason the file cannot be read, when that is what stands in the way.
        unreadable: Option<String>,
        themes: Option<ThemeRegistry>,
    },
}

enum Answer {
    /// The answer to the oldest of [`SettingsWrites::asked`].
    Change(Outcome),
    /// The file was read again, and what waited was written.
    Sync(Outcome),
    /// "Save as view".
    View {
        form: Box<ViewForm>,
        from: Option<Box<ViewQuery>>,
        saved: Result<Option<SavedViews>, String>,
        waiting: ConfigChanges,
    },
}

const GAVE_UP: &str = "the settings could not be written";

fn gave_up() -> Outcome {
    Outcome::Failed {
        reason: GAVE_UP.to_string(),
        unreadable: None,
        themes: None,
    }
}

/// A lock whose holder panicked still holds changes that are worth writing.
fn held(unwritten: &Mutex<ConfigChanges>) -> MutexGuard<'_, ConfigChanges> {
    unwritten.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The custom themes a change leaves need the theme list read again, which looks at the disk.
struct ThemesNow {
    listed: std::collections::BTreeMap<String, ThemeOverride>,
    dirs: Vec<PathBuf>,
}

impl ThemesNow {
    fn read_for(&self, config: &AppConfig) -> Option<ThemeRegistry> {
        (config.themes != self.listed).then(|| ThemeRegistry::load_from_dirs(config, &self.dirs))
    }
}

fn written(written: WrittenConfig, waiting: ConfigChanges, themes: &ThemesNow) -> Outcome {
    let after = waiting
        .applied_to(&written.config)
        .unwrap_or_else(|_| written.config.clone());
    Outcome::File {
        moved: written.saved.moved().then(|| written.saved.message()),
        themes: themes.read_for(&after),
        config: Box::new(written.config),
        waiting,
    }
}

/// Writes `mine` and what could not be written before it. `after` is what the window runs with.
fn write_change(
    paths: &ConfigPaths,
    unwritten: &Mutex<ConfigChanges>,
    mine: ConfigChanges,
    after: &AppConfig,
    themes: &ThemesNow,
) -> Outcome {
    let older = held(unwritten).clone();
    let mut all = older.clone();
    all.then(mine.clone());
    *held(unwritten) = all.clone();
    let failed = match paths.write(&all) {
        Ok(done) => {
            *held(unwritten) = ConfigChanges::default();
            return written(done, ConfigChanges::default(), themes);
        }
        Err(e) => e,
    };
    // What waited may be what cannot be written: this change is not held up by it.
    if !older.is_empty()
        && let Ok(done) = paths.write(&mine)
    {
        let mut waiting = older;
        waiting.give_way_to(&mine);
        *held(unwritten) = waiting.clone();
        return written(done, waiting, themes);
    }
    Outcome::Failed {
        reason: reason(&failed),
        // Without a folder for it there is no file to have a problem with.
        unreadable: paths
            .file()
            .and_then(|_| paths.read().err())
            .map(|e| reason(&e)),
        themes: themes.read_for(after),
    }
}

/// Reads the file again and writes what waits.
fn sync(paths: &ConfigPaths, unwritten: &Mutex<ConfigChanges>, themes: &ThemesNow) -> Outcome {
    let waiting = held(unwritten).clone();
    let mut why = None;
    if !waiting.is_empty() {
        match paths.write(&waiting) {
            Ok(done) => {
                *held(unwritten) = ConfigChanges::default();
                return written(done, ConfigChanges::default(), themes);
            }
            Err(e) => why = Some(reason(&e)),
        }
    }
    match (paths.read(), why) {
        (Err(e), why) => {
            let unreadable = reason(&e);
            Outcome::Failed {
                reason: why.unwrap_or_else(|| unreadable.clone()),
                unreadable: Some(unreadable),
                themes: None,
            }
        }
        (Ok(_), Some(reason)) => Outcome::Failed {
            reason,
            unreadable: None,
            themes: None,
        },
        (Ok(Some(config)), None) => Outcome::File {
            moved: None,
            waiting,
            themes: themes.read_for(&config),
            config: Box::new(config),
        },
        (Ok(None), None) => Outcome::NoFile,
    }
}

impl AppState {
    // ----- Changing -----------------------------------------------------------------------

    /// Changes settings, applies them and has them written. `false` when the change cannot be
    /// used: nothing changed then, and the rows say why.
    pub fn change_settings(
        &mut self,
        rows: &[RowRef],
        change: impl FnOnce(&mut AppConfig),
    ) -> bool {
        self.finish_slide();
        let before = self.app_config.clone();
        let mut after = before.clone();
        change(&mut after);
        if let Some(problem) = self.new_problem(&before, &after) {
            for row in rows {
                self.settings.problems.insert(row.clone(), problem.clone());
            }
            return false;
        }
        for row in rows {
            self.settings.problems.remove(row);
        }
        self.app_config = after;
        self.settings_applied(&before);
        self.write_settings(&before, rows.to_vec());
        true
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
            SettingId::Assistant(field) => {
                assistant_setup::value(&self.app_config.assistant, field)
            }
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
    /// `false` when it cannot be used.
    pub fn commit_setting_text(&mut self, id: SettingId) -> bool {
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
            let value = self.text_value(id);
            self.settings.texts.insert(id, SettingText::showing(&value));
        }
        done
    }

    fn commit_assistant_text(&mut self, field: AssistantField, typed: &str) -> bool {
        let id = SettingId::Assistant(field);
        let mut assistant = self.app_config.assistant.clone();
        if let Err(why) = assistant_setup::set_text(&mut assistant, field, typed) {
            self.settings.problems.insert(id.into(), why);
            return false;
        }
        if field.kind() == FieldKind::Secret
            && assistant_setup::secret_status(&assistant, field) == SecretStatus::Invalid
        {
            self.settings
                .problems
                .insert(id.into(), RAW_SECRET.to_string());
            return false;
        }
        self.change_setting(id, |c| c.assistant = assistant)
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

    // ----- Providers ----------------------------------------------------------------------

    /// Changes how a provider connects. A connection that is not filled in yet stays in the
    /// form, whose note says what is missing; the connection saved before is used until then.
    pub(crate) fn change_provider(
        &mut self,
        kind: ProviderKind,
        id: SettingId,
        edit: impl FnOnce(&mut ProviderSetup),
    ) -> bool {
        let mut form = self.settings.providers.get(kind).clone();
        edit(&mut form);
        let raw = |field: &SetupField| {
            field.is_secret() && form.secret_status(*field) == SecretStatus::Invalid
        };
        if form.visible_fields().iter().any(raw) {
            // Not kept anywhere but in the field it was typed into.
            self.settings
                .problems
                .insert(id.into(), RAW_SECRET.to_string());
            return false;
        }
        if form.problem().is_some() {
            self.settings.problems.remove(&id.into());
            *self.settings.providers.get_mut(kind) = form;
            self.sync_setting_texts();
            return true;
        }
        if !self.change_setting(id, |c| form.apply(c)) {
            return false;
        }
        *self.settings.providers.get_mut(kind) = form;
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
            RowRef::Setting(id) => {
                let id = *id;
                self.drop_typed(id);
                self.with_undo(
                    id,
                    |_| "Back to the default.".to_string(),
                    |s| {
                        let mut forms = s.settings.providers.clone();
                        s.change_setting(id, |c| defaults.reset_to_default(c, &mut forms, id));
                    },
                );
                self.after_reset(id);
            }
            RowRef::Entry(table, name) => {
                self.change_settings(std::slice::from_ref(row), |c| {
                    defaults.reset_entry(c, *table, name);
                });
            }
        }
        self.sync_setting_texts();
    }

    /// What was typed and never applied goes with a reset.
    fn drop_typed(&mut self, id: SettingId) {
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
            _ => {}
        }
    }

    /// **Reset these**: the question. Nothing is reset yet.
    pub fn ask_reset_section(&mut self) {
        let section = self.settings.section;
        if section.changes_section().tracks_changes() {
            self.finish_slide();
            self.settings.reset_question = Some(section);
            self.pending_focus = Some(super::page::RESET_DIALOG_KEY);
        }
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
        if !self.change_settings(&rows, |c| {
            ChangeTracker::default().reset_section(c, &mut forms, section);
        }) {
            return;
        }
        self.settings.providers = forms;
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

    /// The rows of a section that are not at their default.
    pub(crate) fn changed_rows(&self, section: SettingsSection) -> Vec<RowRef> {
        let tracker = ChangeTracker::default();
        let changes = tracker.changes(&self.app_config, &self.settings.providers);
        let section = section.changes_section();
        let settings = changes
            .changed_settings(section)
            .map(RowRef::Setting)
            .collect::<Vec<_>>();
        settings
            .into_iter()
            .chain(
                changes
                    .entries(section)
                    .map(|entry| RowRef::Entry(entry.table, entry.name.to_string())),
            )
            .collect()
    }

    /// Does `act`, which takes something out of the list `id`, and offers to undo it.
    pub(crate) fn with_undo(
        &mut self,
        id: SettingId,
        said: impl FnOnce(&Self) -> String,
        act: impl FnOnce(&mut Self),
    ) {
        let before = ListSetting::of(id, &self.app_config);
        act(self);
        let after = ListSetting::of(id, &self.app_config);
        if let (Some(before), Some(after)) = (before, after)
            && before != after
        {
            self.settings.undo = Some(Undo {
                of: id,
                said: said(self),
                before,
                after,
            });
            // The button that was pressed is gone with its row.
            self.pending_focus = Some(super::page::UNDO_KEY);
        }
    }

    /// The removal of `id` that can be undone: the list is still as it left it.
    pub(crate) fn undo_of(&self, id: SettingId) -> Option<&Undo> {
        self.settings.undo.as_ref().filter(|undo| {
            undo.of == id && ListSetting::of(id, &self.app_config).as_ref() == Some(&undo.after)
        })
    }

    /// **Undo**.
    pub fn undo_setting_removal(&mut self) {
        let Some(undo) = self.settings.undo.take() else {
            return;
        };
        if ListSetting::of(undo.of, &self.app_config).as_ref() != Some(&undo.after) {
            return;
        }
        self.settings.labels.notice = None;
        self.settings.views.notice = None;
        self.change_setting(undo.of, |c| undo.before.put_into(c));
        self.pending_focus = Some(match undo.of {
            SettingId::CommentLabels => super::labels::ADD_LABEL_KEY,
            _ => super::views::ADD_VIEW_KEY,
        });
    }

    // ----- What a setting does ------------------------------------------------------------

    /// The settings of the window changed from `before`: what each of them does at once. None
    /// of it drops a draft or moves the reader, and only a change of the assistant's own
    /// settings stops an agent.
    pub(crate) fn settings_applied(&mut self, before: &AppConfig) {
        let now = self.app_config.clone();
        // Code Mode turned off stops its agent before anything else.
        self.keep_code_mode_valid();
        if agent_of(before) != agent_of(&now) {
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
            self.status_message =
                Some("Stopped the agent: the assistant was changed in Settings.".to_string());
        }
    }

    // ----- Writing ------------------------------------------------------------------------

    /// Has the difference to `before` written.
    fn write_settings(&mut self, before: &AppConfig, rows: Vec<RowRef>) {
        let changes = ConfigChanges::between(before, &self.app_config);
        if changes.is_empty() {
            return;
        }
        let after = self.app_config.clone();
        let themes = self.themes_now(before);
        let unwritten = Arc::clone(&self.settings.writes.unwritten);
        self.settings.writes.asked.push_back(Asked {
            changes: changes.clone(),
            rows,
        });
        self.run_settings_job(
            move |paths| Answer::Change(write_change(paths, &unwritten, changes, &after, &themes)),
            Answer::Change(gave_up()),
        );
    }

    /// Settings opens, or **Try again**: the file is read again, for what was changed outside
    /// this window, and what could not be written is tried again.
    pub fn sync_settings_file(&mut self) {
        if self.config_paths.file().is_none() {
            return;
        }
        self.finish_slide();
        let themes = self.themes_now(&self.app_config);
        let unwritten = Arc::clone(&self.settings.writes.unwritten);
        self.run_settings_job(
            move |paths| Answer::Sync(sync(paths, &unwritten, &themes)),
            Answer::Sync(gave_up()),
        );
    }

    /// Adds a view to the views of the file, for "Save as view".
    pub(crate) fn write_saved_view(&mut self, form: ViewForm, from: Option<ViewQuery>) {
        self.finish_slide();
        let unwritten = Arc::clone(&self.settings.writes.unwritten);
        let failed = Answer::View {
            form: Box::new(form.clone()),
            from: from.clone().map(Box::new),
            saved: Err(format!("Not saved: {GAVE_UP}.")),
            waiting: ConfigChanges::default(),
        };
        self.run_settings_job(
            move |paths| {
                let mut form = form;
                let saved = save_views(paths, &mut form, |form, views| form.submit(views));
                Answer::View {
                    form: Box::new(form),
                    from: from.map(Box::new),
                    saved,
                    waiting: held(&unwritten).clone(),
                }
            },
            failed,
        );
    }

    fn themes_now(&self, config: &AppConfig) -> ThemesNow {
        ThemesNow {
            listed: config.themes.clone(),
            dirs: self.config_paths.theme_dirs(),
        }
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
            Answer::Change(outcome) => {
                let rows = self
                    .settings
                    .writes
                    .asked
                    .pop_front()
                    .map(|asked| asked.rows)
                    .unwrap_or_default();
                self.settings_outcome(outcome, rows);
            }
            Answer::Sync(outcome) => self.settings_outcome(outcome, Vec::new()),
            Answer::View {
                form,
                from,
                saved,
                waiting,
            } => {
                let saved = match saved {
                    Ok(Some(saved)) => {
                        let before = self.adopt_settings(*saved.config.clone(), &waiting);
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

    fn settings_outcome(&mut self, outcome: Outcome, rows: Vec<RowRef>) {
        match outcome {
            Outcome::NoFile => {
                self.settings.unreadable = None;
                self.settings.failed.clear();
            }
            Outcome::File {
                config,
                moved,
                waiting,
                themes,
            } => {
                self.settings.unreadable = None;
                if waiting.is_empty() {
                    self.settings.failed.clear();
                } else {
                    for row in &rows {
                        self.settings.failed.remove(row);
                    }
                }
                let before = self.adopt_settings(*config, &waiting);
                if let Some(themes) = themes {
                    self.theme_registry = themes;
                }
                self.settings_adopted(&before);
                if let Some(moved) = moved {
                    self.status_message = Some(moved);
                }
            }
            Outcome::Failed {
                reason,
                unreadable,
                themes,
            } => {
                if let Some(themes) = themes {
                    self.theme_registry = themes;
                }
                let sentence = match &unreadable {
                    // The page says what is wrong with the file.
                    Some(_) => "Not saved. It lasts until GlintDiff is closed.".to_string(),
                    None => format!("Not saved: {reason}. It lasts until GlintDiff is closed."),
                };
                if !self.settings.open && !rows.is_empty() {
                    self.status_message = Some(format!(
                        "Not saved: {reason}. The change lasts until GlintDiff is closed."
                    ));
                }
                self.settings.unreadable = unreadable;
                for row in rows {
                    self.settings.failed.insert(row, sentence.clone());
                }
            }
        }
    }

    /// The window runs with what the file says from now on, and with what is not in it yet.
    /// Returns what it ran with before.
    fn adopt_settings(&mut self, file: AppConfig, waiting: &ConfigChanges) -> AppConfig {
        let mut now = file;
        let asked = self
            .settings
            .writes
            .asked
            .iter()
            .map(|asked| &asked.changes);
        for changes in std::iter::once(waiting).chain(asked) {
            if let Ok(next) = changes.applied_to(&now) {
                now = next;
            }
        }
        std::mem::replace(&mut self.app_config, now)
    }

    /// What was changed outside this window takes effect as if it had been changed here.
    fn settings_adopted(&mut self, before: &AppConfig) {
        if *before == self.app_config {
            return;
        }
        let now = &self.app_config;
        if before.github != now.github
            || before.atlassian != now.atlassian
            || before.mcp_servers != now.mcp_servers
        {
            self.settings.providers = ProviderSetups::from_config(now);
        }
        self.settings_applied(before);
        self.sync_setting_texts();
    }

    /// The window closes: what is typed and usable is applied, and every write is finished.
    pub fn finish_settings_writes(&mut self) {
        self.finish_slide();
        self.commit_setting_texts();
        // Dropping the writer waits for its thread.
        self.settings.writes.writer = None;
    }
}

/// The assistant and the program it runs, as far as a change of them ends what is running.
fn agent_of(config: &AppConfig) -> (AssistantBackend, &str) {
    let assistant = &config.assistant;
    let command = match assistant.backend {
        AssistantBackend::ClaudeCode => assistant.claude_code.command.as_str(),
        AssistantBackend::Acp => assistant.acp.command.as_str(),
        _ => "",
    };
    (assistant.backend, command)
}

/// A sentence per row.
pub type RowNotes = BTreeMap<RowRef, String>;
