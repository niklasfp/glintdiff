//! Settings: a page with a section list and a search on the left and the rows of one section
//! on the right.
//!
//! A change applies when it is made: there is no Save and no Cancel, and a row that is not at
//! its default has its own **Reset** ([`apply`] says how a change is checked, applied and
//! written). Rows, sentences, checks and defaults come from `glintdiff-core`, shared with the
//! terminal app.
//!
//! The page covers what was on screen, as Home does, and gives it back as it was. A Code Mode
//! agent keeps running behind it. What a page holds is one list of rows ([`page::Group`]),
//! which draws the section, answers the search and is counted.

use std::collections::BTreeMap;

use glintdiff_core::assistant_setup::AssistantField;
use glintdiff_core::config::{
    AppConfig, AssistantBackend, CommentsConfig, McpServerConfig, ReviewQueueConfig,
};
use glintdiff_core::issue_links::IssueLinksConfig;
use glintdiff_core::provider_setup::{ProviderKind, ProviderSetups, SetupField};
use glintdiff_core::settings_changes::{Section, SettingId};
use glintdiff_core::theme::ThemeOverride;
use rune::{Key, KeyEvent, TextEdit, Tx};
use rune_kit::SelectState;

use crate::AppState;
use crate::focus_ui::{Move, TrackedScroll, scroll_viewport};

mod appearance;
pub mod apply;
mod assistant;
mod diff;
pub mod fonts;
mod general;
pub mod labels;
mod page;
pub mod patterns;
mod providers;
pub mod trusted;
pub mod views;

pub use apply::{NotSavedNote, RowRef, SettingText, text_settings};
pub(crate) use page::{mount_reset_question, render_settings, unsaved_names};

/// Focus key for the search field of Settings (`⌘F` / `/`).
pub const SETTINGS_SEARCH_INPUT_KEY: &str = "settings-search-input";
/// Key of the page, which has the keyboard when it opens.
pub const SETTINGS_PAGE_KEY: &str = "settings-page";
/// Key of the scroll view the rows are in.
pub const SETTINGS_CONTENT_KEY: &str = "settings-content-scroll";
/// Key of what the page says about a settings file that cannot be read.
pub const FILE_PROBLEM_KEY: &str = "settings-file-problem";

/// What the status line says when Settings is left while an MCP server waits for an answer.
const SERVER_WAITS: &str =
    "The new MCP server is not in use yet: it waits for your answer in Settings, Providers.";

/// The sections of Settings, each a page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsSection {
    /// What GlintDiff does rather than how it looks: update checks, the list of recent
    /// repositories and the terminal app's mouse. The section Settings opens at.
    #[default]
    General,
    Appearance,
    Diff,
    /// Comment labels: the built-in ones, read-only, and the custom ones.
    Comments,
    Editor,
    Providers,
    /// The Review Queue: its switch and refresh interval, the view Home opens on and the
    /// views, which are the built-in ones until the first change.
    QueueViews,
    /// Issue links: the patterns for all repositories, which are settings, and the ones of the
    /// open repository and its host, which are not.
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
            Self::Diff => "Diff & navigation",
            Self::Comments => "Comment labels",
            Self::Editor => "Editor",
            Self::Providers => "Providers",
            Self::QueueViews => "Review Queue",
            Self::Patterns => glintdiff_core::autolink_settings::SECTION_LABEL,
            Self::Assistant => "Assistant",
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

    pub fn key_id(self) -> &'static str {
        match self {
            Self::General => "settings-nav-general",
            Self::Appearance => "settings-nav-appearance",
            Self::Diff => "settings-nav-diff",
            Self::Comments => "settings-nav-comments",
            Self::Editor => "settings-nav-editor",
            Self::Providers => "settings-nav-providers",
            Self::QueueViews => "settings-nav-views",
            Self::Patterns => "settings-nav-patterns",
            Self::Assistant => "settings-nav-assistant",
        }
    }
}

/// Something of the reviewer's own that one press took out of a setting, and how it was before:
/// what **Undo** puts back. It is offered only while the setting is still what that press made
/// of it.
pub(crate) struct Undo {
    pub(crate) of: RowRef,
    /// What happened, as the line with **Undo** says it.
    pub(crate) said: String,
    before: Undoable,
    after: Undoable,
}

/// The value of a row whose removals can be undone.
#[derive(Clone, PartialEq)]
enum Undoable {
    Labels(CommentsConfig),
    /// The link patterns for all repositories, as they are in the file.
    Links(IssueLinksConfig),
    /// The views, and the one Home opens on, which goes with its view.
    Views(ReviewQueueConfig),
    /// Who answers, and the command of the agent.
    Agent(AssistantBackend, String),
    /// The custom themes, the theme overrides and the MCP servers.
    Entries(
        BTreeMap<String, ThemeOverride>,
        Box<Option<ThemeOverride>>,
        BTreeMap<String, McpServerConfig>,
    ),
}

impl Undoable {
    fn of(row: &RowRef, config: &AppConfig) -> Option<Self> {
        match row {
            RowRef::Setting(SettingId::CommentLabels) => {
                Some(Self::Labels(config.comments.clone()))
            }
            RowRef::Setting(SettingId::IssueLinkPatterns) => Some(Self::Links(IssueLinksConfig {
                patterns: config.issue_links.patterns.clone(),
                ..IssueLinksConfig::default()
            })),
            RowRef::Setting(SettingId::ReviewQueueViews) => Some(Self::Views(ReviewQueueConfig {
                views: config.review_queue.views.clone(),
                home_view: config.review_queue.home_view.clone(),
                ..ReviewQueueConfig::default()
            })),
            RowRef::Setting(SettingId::Assistant(AssistantField::AcpAgent)) => Some(Self::Agent(
                config.assistant.backend,
                config.assistant.acp.command.clone(),
            )),
            RowRef::Setting(_) => None,
            RowRef::Entry(..) => Some(Self::Entries(
                config.themes.clone(),
                Box::new(config.ui.theme_overrides.clone()),
                config.mcp_servers.clone(),
            )),
        }
    }

    fn put_into(self, config: &mut AppConfig) {
        match self {
            Self::Labels(comments) => config.comments = comments,
            Self::Links(links) => config.issue_links.patterns = links.patterns,
            Self::Views(queue) => {
                config.review_queue.views = queue.views;
                config.review_queue.home_view = queue.home_view;
            }
            Self::Agent(backend, command) => {
                config.assistant.backend = backend;
                config.assistant.acp.command = command;
            }
            Self::Entries(themes, overrides, servers) => {
                config.themes = themes;
                config.ui.theme_overrides = *overrides;
                config.mcp_servers = servers;
            }
        }
    }
}

/// The state of Settings. It belongs to the window, not to a review.
#[derive(Default)]
pub struct GuiSettingsState {
    /// The page shows.
    pub open: bool,
    pub section: SettingsSection,
    pub search_query: TextEdit,
    /// "Changed only": hide rows that are still at their default.
    pub modified_only: bool,
    /// The text fields, with what is typed and not applied yet.
    pub texts: BTreeMap<SettingId, SettingText>,
    /// How each provider connects. Ahead of the settings while a connection is not filled in.
    pub providers: ProviderSetups,
    /// An agent is being chosen as the assistant, and there is no command yet that starts it.
    pub(crate) choosing_agent: bool,
    /// Why the last change of a row was not applied.
    pub problems: BTreeMap<RowRef, String>,
    /// Rows whose change applies and is not in the file, because it could not be written.
    pub failed: BTreeMap<RowRef, NotSavedNote>,
    /// Only the rows that are not saved show, of every section.
    pub(crate) unsaved_only: bool,
    /// What is wrong with the settings file, while it cannot be read.
    pub unreadable: Option<String>,
    /// The page **Reset these** asks about.
    pub reset_question: Option<SettingsSection>,

    /// The comment label being added or edited, and what the last action did. The labels
    /// themselves are `[comments] labels` of the settings.
    pub labels: glintdiff_core::comment_label_settings::LabelForm,
    pub label_name: TextEdit,
    /// Whether the card to add or edit a label shows.
    pub label_card: bool,

    /// The Review Queue view being added or edited, and what the last action did.
    pub views: glintdiff_core::review_queue::view_settings::ViewForm,
    pub view_name: TextEdit,
    pub view_query: TextEdit,
    pub view_card: bool,
    /// What the query's field keeps for its list of what can be typed.
    pub(crate) view_help: crate::filter_ui::FilterHelp,
    /// What is wrong with the query, and what would be right. Worked out when it changes.
    pub(crate) view_mistake: Option<glintdiff_core::review_queue::filters::Mistake>,
    /// What the query of that card lists now. Worked out when it changes.
    pub view_preview: Option<String>,
    /// The list of views Home can open on.
    pub home_select: SelectState,

    pub(crate) undo: Option<Undo>,
    /// The slider that is being dragged, with the settings as they were before.
    pub(crate) slide: Option<(Box<AppConfig>, SettingId)>,
    pub writes: apply::SettingsWrites,
    /// The row to bring into view once it is drawn.
    pub(crate) scroll_to: Option<String>,
    scroll_top: bool,
    /// Where the rows were last reported to be scrolled to.
    content_scroll: TrackedScroll,
}

impl GuiSettingsState {
    /// The state of a window that runs with `config`, as the file has it.
    pub(crate) fn of(config: &AppConfig) -> Self {
        Self {
            providers: ProviderSetups::from_config(config),
            writes: apply::SettingsWrites::new(config),
            ..Self::default()
        }
    }

    /// Whether the page lists what is not saved. It goes back by itself once everything is.
    pub(crate) fn lists_unsaved(&self) -> bool {
        self.unsaved_only && !self.failed.is_empty()
    }

    /// Whether the page lists rows from every section instead of one section.
    pub fn is_filtering(&self) -> bool {
        self.modified_only || self.lists_unsaved() || !self.search_query.text.trim().is_empty()
    }

    pub fn normalized_query(&self) -> String {
        self.search_query.text.trim().to_ascii_lowercase()
    }

    /// What the MCP server that is typed for `kind` would take away. It waits in its field: only
    /// the answer on its row applies it.
    pub(crate) fn login_at_stake(&self, kind: ProviderKind) -> Option<String> {
        let id = SettingId::Provider(kind, SetupField::McpServer);
        let typed = self.texts.get(&id).filter(|field| field.is_dirty())?;
        self.providers.get(kind).login_removed_by(&typed.edit.text)
    }

    fn server_waits(&self) -> bool {
        let mut kinds = ProviderKind::ALL.into_iter();
        kinds.any(|kind| self.login_at_stake(kind).is_some())
    }

    /// Something is typed here that no setting has yet: a text that cannot be used, or a label
    /// or view that has not been added.
    pub(crate) fn has_unused_text(&self) -> bool {
        let waits = |id: &SettingId| match id {
            SettingId::Provider(kind, SetupField::McpServer) => {
                self.login_at_stake(*kind).is_some()
            }
            _ => false,
        };
        let mut texts = self.texts.iter();
        texts.any(|(id, field)| field.is_dirty() && !waits(id))
            || self.labels.draft_is_unsaved()
            || self.views.draft_is_unsaved()
    }

    /// What is typed or chosen here and does not apply, each as a line of a question about
    /// losing it. `config` is what applies.
    pub(crate) fn unfinished(&self, config: &AppConfig) -> Vec<&'static str> {
        [
            (
                self.has_unused_text(),
                "What you typed in Settings and is not applied",
            ),
            (
                self.server_waits(),
                "A new MCP server in Settings, which would remove the login of the old one",
            ),
            (
                self.providers.is_unfinished(config),
                "A connection in Settings that is not filled in",
            ),
            (
                self.choosing_agent,
                "An assistant in Settings that is not filled in",
            ),
        ]
        .into_iter()
        .filter_map(|(is, line)| is.then_some(line))
        .collect()
    }
}

pub(crate) fn text_edit_from(val: Option<&str>) -> TextEdit {
    let mut te = TextEdit::default();
    if let Some(s) = val {
        te.text = s.to_string();
        te.anchor = te.text.len();
        te.focus = te.text.len();
    }
    te
}

impl AppState {
    // ----- Coming and going ---------------------------------------------------------------

    /// Settings, at its first page. What it covers stays as it is.
    pub fn open_settings(&mut self) {
        self.open_settings_at(SettingsSection::General);
    }

    /// Settings, at `section`.
    pub fn open_settings_at(&mut self, section: SettingsSection) {
        self.palette_open = false;
        self.composer_open = false;
        self.about_open = false;
        if self.theme_picker_open {
            self.cancel_theme_picker();
        }
        self.end_g_chord();
        if self.settings.open {
            self.show_settings_section(section);
            return;
        }
        self.note_settings_opened();
        self.settings.open = true;
        self.settings.modified_only = false;
        self.settings.unsaved_only = false;
        self.settings.search_query = TextEdit::default();
        self.settings.section = section;
        self.settings.undo = None;
        self.settings.reset_question = None;
        self.settings.scroll_top = true;
        self.fonts_ui.picker_open = None;
        self.sync_setting_texts();
        self.open_patterns();
        self.open_trusted();
        self.read_settings_file();
        self.pending_focus = Some(SETTINGS_PAGE_KEY);
    }

    /// Back to what Settings covered. Everything that is typed and usable is applied; what is
    /// not stays in its field for the next time.
    pub fn close_settings(&mut self) {
        if !self.settings.open {
            return;
        }
        self.finish_slide();
        self.commit_setting_texts();
        if self.settings.server_waits() {
            self.status_message = Some(SERVER_WAITS.to_string());
        }
        self.settings.open = false;
        self.settings.reset_question = None;
        self.settings.home_select = SelectState::default();
        self.settings.undo = None;
        self.settings.search_query = TextEdit::default();
        self.settings.modified_only = false;
        self.settings.unsaved_only = false;
        self.fonts_ui.picker_open = None;
        if self.shows_home() {
            self.pending_focus = Some(crate::home_ui::HOME_KEY);
        } else {
            self.keyboard_to(self.focused_pane());
        }
    }

    /// Settings stayed on screen while the repository under it was replaced: what it shows of the
    /// repository is that of the new one, and everything else is left alone.
    pub(crate) fn settings_stay(&mut self) {
        self.open_patterns();
        self.refresh_trusted();
    }

    /// Quitting was confirmed: what is typed here and not applied is let go.
    pub(crate) fn discard_setting_texts(&mut self) {
        self.settings.texts.clear();
        self.settings.providers = ProviderSetups::from_config(&self.app_config);
        self.settings.choosing_agent = false;
        self.sync_setting_texts();
        self.close_label_card();
        self.close_view_card();
    }

    /// `⌘,` and the strip's button.
    pub fn toggle_settings(&mut self) {
        if self.settings.open {
            self.close_settings();
        } else {
            self.open_settings();
        }
    }

    /// Goes to a page, out of a search.
    pub fn show_settings_section(&mut self, section: SettingsSection) {
        self.finish_slide();
        self.commit_setting_texts();
        self.clear_settings_filter();
        self.settings.undo = None;
        self.settings.home_select = SelectState::default();
        self.settings.section = section;
        self.settings.scroll_top = true;
        match section {
            // Another process may have changed these since they were read.
            SettingsSection::Patterns => self.reload_patterns(),
            SettingsSection::Assistant => self.refresh_trusted(),
            _ => {}
        }
    }

    pub(crate) fn clear_settings_filter(&mut self) {
        // Cleared in place: a new `TextEdit` would be another field to Rune and drop the focus.
        self.settings.search_query.clear();
        self.settings.modified_only = false;
        self.settings.unsaved_only = false;
    }

    /// **Show them** in the line that says how many settings are not saved.
    pub fn show_unsaved_settings(&mut self) {
        self.finish_slide();
        self.commit_setting_texts();
        self.clear_settings_filter();
        self.settings.unsaved_only = true;
        self.settings.scroll_top = true;
    }

    /// `↑` / `↓` on the section list.
    fn step_settings_section(&mut self, delta: isize) {
        let all = SettingsSection::ALL;
        let at = all
            .iter()
            .position(|section| *section == self.settings.section)
            .unwrap_or(0);
        let next = at.saturating_add_signed(delta).min(all.len() - 1);
        if next != at || self.settings.is_filtering() {
            self.show_settings_section(all[next]);
        }
    }

    /// Scrolls the page asked for. Called by the poll of every frame.
    pub(crate) fn apply_settings_scroll(&mut self, tx: &mut Tx) -> bool {
        if !self.settings.open {
            return false;
        }
        let top = std::mem::take(&mut self.settings.scroll_top);
        // A row that was asked for comes before the top of its page.
        match self.settings.scroll_to.take() {
            Some(key) => tx.scroll_into_view(key),
            None if top => tx.scroll_to_instant(SETTINGS_CONTENT_KEY, 0.0, 0.0),
            None => return false,
        }
        true
    }
}

/// The keys of the page, wherever in it the keyboard is outside of a text field.
pub(crate) fn settings_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    // The question of **Reset these** is over the page, and answers with its buttons.
    if s.settings.reset_question.is_some() {
        if e.key == Key::Escape {
            s.cancel_reset_section();
        }
        return e.key == Key::Escape;
    }
    if e.key == Key::Escape {
        if s.settings.is_filtering() {
            s.clear_settings_filter();
        } else {
            s.close_settings();
        }
        return true;
    }
    if e.mods.cmd || e.mods.ctrl || e.mods.alt {
        let find = match &e.key {
            Key::Command(c) => c.eq_ignore_ascii_case(&'f'),
            Key::Text(t) => t.eq_ignore_ascii_case("f"),
            _ => false,
        };
        if find && !e.mods.alt {
            tx.focus_when_shown(SETTINGS_SEARCH_INPUT_KEY, false);
        }
        return find && !e.mods.alt;
    }
    // `gy`: the request of a Code Mode agent that waits behind the page.
    if s.pending_g {
        s.pending_g = false;
        if matches!(&e.key, Key::Text(t) if t == "y") {
            s.show_permission_request();
            return true;
        }
    }
    if let Key::Text(t) = &e.key {
        match t.as_str() {
            "/" => {
                tx.focus_when_shown(SETTINGS_SEARCH_INPUT_KEY, false);
                return true;
            }
            "g" => {
                s.pending_g = true;
                return true;
            }
            "Q" => {
                s.toggle_home();
                return true;
            }
            _ => {}
        }
    }
    let Some(step) = Move::from_event(e) else {
        return false;
    };
    let on_sections = !tx.focus_within(SETTINGS_CONTENT_KEY);
    let delta = match step {
        Move::Down if on_sections => 1,
        Move::Up if on_sections => -1,
        // A control that has the keyboard has these for itself.
        Move::Left | Move::Right | Move::Activate => return false,
        step => {
            scroll_viewport(
                tx,
                SETTINGS_CONTENT_KEY,
                s.settings.content_scroll.get(),
                step,
            );
            return true;
        }
    };
    s.step_settings_section(delta);
    if tx.focus_within(page::SECTIONS_KEY) {
        tx.focus(s.settings.section.key_id(), true);
    }
    true
}

/// `Esc` in the search field clears it and keeps the keyboard; with nothing typed the key is
/// not taken. The field's row has it as its key preview, because the field alone would only
/// lose the keyboard.
pub fn settings_search_key(s: &mut AppState, e: &KeyEvent) -> bool {
    if e.key != Key::Escape || s.settings.search_query.text.is_empty() {
        return false;
    }
    s.settings.search_query.clear();
    true
}
