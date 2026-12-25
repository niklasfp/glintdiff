//! Frontend-neutral change tracking for Settings, shared by `glintdiff-tui` and
//! `glintdiff-gui`.
//!
//! Every setting is compared three ways: against the built-in default, against what is saved in
//! `config.toml`, and against the draft being edited. A [`ChangeTracker`] holds the two fixed
//! sides and turns a draft into [`SettingsChanges`]: the state of every row plus per-section and
//! total counts. The terminal app keeps a draft until Save; in the desktop app, where a change
//! applies when it is made, the draft is what the window runs with. Both draw their markers and
//! counts from that one value, so the numbers cannot disagree, and neither compares config
//! fields itself.

use std::fmt;

use crate::assistant_setup::{self, AssistantField, FieldKind};
use crate::config::{AnimationConfig, AppConfig, AssistantConfig, FontConfig, Renderer};
use crate::font_settings::{self, FontField, FontRole};
use crate::preview::PreviewClass;
use crate::provider_setup::{ProviderKind, ProviderSetup, ProviderSetups, SetupField};

/// Two floats closer than this are the same setting. Sizes, line heights and the animation
/// speed are stored as `f32` and move in steps of `0.05` or more, so a value that changed by
/// less only went through a text round trip.
const FLOAT_TOLERANCE: f32 = 1e-3;

/// The Settings section a setting is shown in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Section {
    /// What GlintDiff does rather than how it looks: update checks, the list of recent
    /// repositories and the terminal app's mouse. The section Settings opens at.
    General,
    Appearance,
    Diff,
    /// Comment labels (`[comments] labels`).
    Comments,
    Editor,
    Providers,
    /// The Review Queue: its switch and refresh interval, the view Home opens on and the
    /// views (`[[review_queue.views]]`, edited through [`crate::review_queue::view_settings`]).
    QueueViews,
    /// Issue links (`[issue_links]`, [`crate::autolink_settings`]). The section also lists the
    /// patterns of the repository under review, which are data of its `.git/glintdiff.db`: a
    /// change to them is stored when it is made, they have no [`SettingId`], no change marker
    /// and no count, and Save, Cancel, Reset Section and Reset to Defaults leave them alone.
    Patterns,
    Assistant,
}

impl Section {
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
}

/// One row of Settings. `Display` prints its config path (`ui.theme`,
/// `ui.fonts.code.size`, `github.host`), which is stable and safe to use as a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SettingId {
    Theme,
    InspectorOpen,
    /// Whether the desktop app keeps a list of the repositories it opened.
    RememberRecent,
    /// Whether the terminal app takes the mouse.
    TerminalMouse,
    /// Whether the Review Queue is on (`[review_queue] enabled`).
    ReviewQueueEnabled,
    /// Minutes before the Review Queue is refreshed again (`[review_queue]
    /// refresh_after_minutes`).
    ReviewQueueRefresh,
    /// When GlintDiff checks for signed releases (`[updates] check`).
    UpdatesCheck,
    /// Which release channel update checks follow (`[updates] channel`).
    UpdatesChannel,
    /// How the desktop app draws (`[ui] renderer`), which only the desktop app shows.
    Renderer,
    Font(FontRole, FontField),
    AnimationMode,
    AnimationSpeed,
    PanelTransitions,
    ModalTransitions,
    SmoothScroll,
    LandingHighlight,
    ContextLines,
    IgnoreWhitespace,
    SoftWrap,
    SideBySideMinCols,
    /// Whether the overview rail is shown beside the diff and source panes (`[diff] overview_rail`).
    OverviewRail,
    /// The mode one class of previewable file opens in.
    Preview(PreviewClass),
    EditorCommand,
    /// The custom comment labels, as one list: added, removed, changed or moved, it is one
    /// change.
    CommentLabels,
    /// The Review Queue's views, as one list: added, removed, changed or moved, it is one
    /// change. Empty is the default: the built-in views.
    ReviewQueueViews,
    /// The view the desktop app's Home opens on (`[review_queue] home_view`).
    ReviewQueueHomeView,
    /// The issue link patterns for all repositories, as one list: added, removed or changed, it
    /// is one change.
    IssueLinkPatterns,
    /// Whether a sync reads the link patterns of the repository's host
    /// (`[issue_links] from_host`).
    IssueLinksFromHost,
    /// A row of a provider connection form. Only rows the form currently shows have a state.
    Provider(ProviderKind, SetupField),
    /// A row of the assistant setup form. Only rows the chosen backend shows have a state.
    Assistant(AssistantField),
}

/// Settings that are a single config value, in display order. Provider rows are not listed
/// here because which of them exist depends on the chosen connection method.
const PLAIN_SETTINGS: [SettingId; 31] = [
    SettingId::UpdatesCheck,
    SettingId::UpdatesChannel,
    SettingId::RememberRecent,
    SettingId::TerminalMouse,
    SettingId::Theme,
    SettingId::InspectorOpen,
    SettingId::Renderer,
    SettingId::AnimationMode,
    SettingId::AnimationSpeed,
    SettingId::PanelTransitions,
    SettingId::ModalTransitions,
    SettingId::SmoothScroll,
    SettingId::LandingHighlight,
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
    SettingId::CommentLabels,
    SettingId::EditorCommand,
    SettingId::ReviewQueueEnabled,
    SettingId::ReviewQueueRefresh,
    SettingId::ReviewQueueViews,
    SettingId::ReviewQueueHomeView,
    SettingId::IssueLinkPatterns,
    SettingId::IssueLinksFromHost,
];

impl SettingId {
    pub fn section(self) -> Section {
        match self {
            Self::UpdatesCheck
            | Self::UpdatesChannel
            | Self::RememberRecent
            | Self::TerminalMouse => Section::General,
            Self::Theme
            | Self::InspectorOpen
            | Self::Renderer
            | Self::Font(..)
            | Self::AnimationMode
            | Self::AnimationSpeed
            | Self::PanelTransitions
            | Self::ModalTransitions
            | Self::SmoothScroll
            | Self::LandingHighlight => Section::Appearance,
            Self::ContextLines
            | Self::IgnoreWhitespace
            | Self::SoftWrap
            | Self::SideBySideMinCols
            | Self::OverviewRail
            | Self::Preview(_) => Section::Diff,
            Self::CommentLabels => Section::Comments,
            Self::EditorCommand => Section::Editor,
            Self::ReviewQueueEnabled
            | Self::ReviewQueueRefresh
            | Self::ReviewQueueViews
            | Self::ReviewQueueHomeView => Section::QueueViews,
            Self::IssueLinkPatterns | Self::IssueLinksFromHost => Section::Patterns,
            Self::Provider(..) => Section::Providers,
            Self::Assistant(..) => Section::Assistant,
        }
    }

    /// Whether this setting belongs to `[ui.animations]`, which only the desktop app displays.
    pub fn is_animation(self) -> bool {
        matches!(
            self,
            Self::AnimationMode
                | Self::AnimationSpeed
                | Self::PanelTransitions
                | Self::ModalTransitions
                | Self::SmoothScroll
                | Self::LandingHighlight
        )
    }

    /// Whether only the desktop app shows this setting: `[ui.animations]` and `[ui] renderer`.
    pub fn is_desktop_only(self) -> bool {
        self.is_animation() || self == Self::Renderer
    }
}

/// Which settings the Settings of an app show and can change.
///
/// The desktop app shows every setting ([`Scope::All`]). The terminal UI has no animations and
/// no renderer to choose, and shows no `[ui.animations]` rows and no `[ui] renderer` row
/// ([`Scope::Terminal`]), so those unseen settings are neither counted as changes nor wiped by
/// section or full resets. Both show the Review Queue's switch, refresh interval and views.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Every setting in `config.toml` (desktop app).
    #[default]
    All,
    /// Every setting except the desktop-only ones, `[ui.animations]` and `[ui] renderer`
    /// (terminal UI).
    Terminal,
}

impl Scope {
    /// Whether `id` is tracked and reset by a [`ChangeTracker`] with this scope.
    pub fn includes(self, id: SettingId) -> bool {
        match self {
            Self::All => true,
            Self::Terminal => !id.is_desktop_only(),
        }
    }
}

impl fmt::Display for SettingId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = match self {
            Self::Theme => "ui.theme",
            Self::InspectorOpen => "ui.inspector_open",
            Self::RememberRecent => "ui.remember_recent_repositories",
            Self::TerminalMouse => "ui.terminal_mouse",
            Self::ReviewQueueEnabled => "review_queue.enabled",
            Self::ReviewQueueRefresh => "review_queue.refresh_after_minutes",
            Self::UpdatesCheck => "updates.check",
            Self::UpdatesChannel => "updates.channel",
            Self::Renderer => "ui.renderer",
            Self::Font(role, field) => {
                return write!(
                    f,
                    "ui.fonts.{}.{}",
                    role.key(),
                    field.key().replace('-', "_")
                );
            }
            Self::AnimationMode => "ui.animations.mode",
            Self::AnimationSpeed => "ui.animations.speed_scale",
            Self::PanelTransitions => "ui.animations.panel_transitions",
            Self::ModalTransitions => "ui.animations.modal_transitions",
            Self::SmoothScroll => "ui.animations.smooth_scroll",
            Self::LandingHighlight => "ui.animations.landing_highlight",
            Self::ContextLines => "diff.context_lines",
            Self::IgnoreWhitespace => "diff.ignore_whitespace",
            Self::SoftWrap => "diff.soft_wrap",
            Self::SideBySideMinCols => "diff.side_by_side_min_cols",
            Self::OverviewRail => "diff.overview_rail",
            Self::Preview(class) => return write!(f, "diff.preview.{}", class.key()),
            Self::EditorCommand => "editor.command",
            Self::CommentLabels => "comments.labels",
            Self::ReviewQueueViews => "review_queue.views",
            Self::ReviewQueueHomeView => "review_queue.home_view",
            Self::IssueLinkPatterns => "issue_links.patterns",
            Self::IssueLinksFromHost => "issue_links.from_host",
            Self::Provider(kind, field) => {
                return write!(f, "{}.{}", kind.key(), field.key().replace('-', "_"));
            }
            Self::Assistant(field) => {
                return write!(f, "assistant.{}", field.key().replace('-', "_"));
            }
        };
        f.write_str(path)
    }
}

/// Why a row counts as unsaved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Unsaved {
    /// Changed in the draft.
    Edit,
    /// Changed in the draft back to the built-in default; saving removes the customisation.
    PendingReset,
    /// Differs from the saved config because of how the session is running (a `--theme` flag,
    /// a view toggle pressed before opening Settings), not because of an edit in Settings.
    /// Saving still writes it, so it is counted as unsaved.
    SessionOverride,
}

/// How a setting relates to its default and saved values. Unsaved wins over Modified.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingState {
    /// Untouched: draft, saved and default agree.
    #[default]
    Default,
    /// Customised and saved.
    Modified,
    /// The draft differs from the saved config.
    Unsaved(Unsaved),
}

impl SettingState {
    pub fn is_default(self) -> bool {
        self == Self::Default
    }

    pub fn is_modified(self) -> bool {
        self == Self::Modified
    }

    pub fn is_unsaved(self) -> bool {
        matches!(self, Self::Unsaved(_))
    }

    /// One-cell text marker, so the state never depends on color alone.
    pub fn marker(self) -> &'static str {
        match self {
            Self::Default => " ",
            Self::Modified => "●",
            Self::Unsaved(_) => "✱",
        }
    }

    /// Short name of the state, empty for [`SettingState::Default`].
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "",
            Self::Modified => "Modified",
            Self::Unsaved(Unsaved::Edit) => "Unsaved",
            Self::Unsaved(Unsaved::PendingReset) => "Unsaved · will reset to default on save",
            Self::Unsaved(Unsaved::SessionOverride) => "Session override · not saved",
        }
    }

    /// Words a settings search matches this state by. `modified` and `changed` find every row
    /// that is not at its default; `unsaved` narrows that to rows a save would write.
    pub fn search_keywords(self) -> &'static str {
        match self {
            Self::Default => "",
            Self::Modified => "modified changed",
            Self::Unsaved(_) => "modified changed unsaved edited",
        }
    }

    fn classify(
        draft_is_saved: bool,
        saved_is_default: bool,
        draft_is_default: bool,
        session_override: bool,
    ) -> Self {
        if draft_is_saved {
            if saved_is_default {
                Self::Default
            } else {
                Self::Modified
            }
        } else if session_override {
            Self::Unsaved(Unsaved::SessionOverride)
        } else if draft_is_default {
            Self::Unsaved(Unsaved::PendingReset)
        } else {
            Self::Unsaved(Unsaved::Edit)
        }
    }
}

/// A config table whose entries are added, changed or removed as whole units and have no
/// editor in Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EntryTable {
    /// `[themes.<name>]`
    Themes,
    /// `[ui.theme_overrides]`, a single entry.
    ThemeOverrides,
    /// `[mcp_servers.<name>]` entries that no provider form owns.
    McpServers,
}

impl EntryTable {
    pub fn section(self) -> Section {
        match self {
            Self::Themes | Self::ThemeOverrides => Section::Appearance,
            Self::McpServers => Section::Providers,
        }
    }

    /// What one entry of the table is called in a row label.
    pub fn noun(self) -> &'static str {
        match self {
            Self::Themes => "Custom theme",
            Self::ThemeOverrides => "Theme overrides",
            Self::McpServers => "MCP server",
        }
    }

    /// Row label of its entry `name`, e.g. `Custom theme "oceanic"`.
    pub fn label(self, name: &str) -> String {
        if name.is_empty() {
            self.noun().to_string()
        } else {
            format!("{} \"{name}\"", self.noun())
        }
    }
}

/// A table entry that is not at its default (defaults have no entries), counted once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryChange<'a> {
    pub table: EntryTable,
    /// Entry name, e.g. the theme id. Empty for [`EntryTable::ThemeOverrides`].
    pub name: &'a str,
    pub state: SettingState,
}

impl EntryChange<'_> {
    /// Row label, e.g. `Custom theme "oceanic"`.
    pub fn label(&self) -> String {
        self.table.label(self.name)
    }

    /// What the row says about its state.
    pub fn hint(&self) -> &'static str {
        match self.state {
            SettingState::Unsaved(Unsaved::PendingReset) => "Unsaved · will be removed on save",
            SettingState::Unsaved(_) => "Unsaved",
            _ => "Modified · defined in config.toml",
        }
    }
}

/// Number of rows in each non-default state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub modified: usize,
    pub unsaved: usize,
}

impl Counts {
    /// Rows that are not at their default.
    pub fn changed(self) -> usize {
        self.modified + self.unsaved
    }

    /// Header summary, e.g. `3 modified · 2 unsaved`.
    pub fn summary(self) -> String {
        format!("{} modified · {} unsaved", self.modified, self.unsaved)
    }

    fn add(&mut self, state: SettingState) {
        match state {
            SettingState::Default => {}
            SettingState::Modified => self.modified += 1,
            SettingState::Unsaved(_) => self.unsaved += 1,
        }
    }
}

/// Every non-default row of one draft. Compute it once per frame while Settings is open.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsChanges<'a> {
    settings: Vec<(SettingId, SettingState)>,
    entries: Vec<EntryChange<'a>>,
}

impl<'a> SettingsChanges<'a> {
    /// State of one row; rows that are hidden or untouched are [`SettingState::Default`].
    pub fn state(&self, id: SettingId) -> SettingState {
        self.settings
            .iter()
            .find(|(candidate, _)| *candidate == id)
            .map_or(SettingState::Default, |(_, state)| *state)
    }

    /// The settings of `section` that are not at their default, in the order of the rows.
    pub fn changed_settings(&self, section: Section) -> impl Iterator<Item = SettingId> {
        self.settings
            .iter()
            .filter(move |(id, state)| id.section() == section && !state.is_default())
            .map(|(id, _)| *id)
    }

    /// Non-default table entries shown in `section`.
    pub fn entries(&self, section: Section) -> impl Iterator<Item = &EntryChange<'a>> {
        self.entries
            .iter()
            .filter(move |entry| entry.table.section() == section)
    }

    pub fn counts(&self, section: Section) -> Counts {
        let mut counts = Counts::default();
        for (id, state) in &self.settings {
            if id.section() == section {
                counts.add(*state);
            }
        }
        for entry in self.entries(section) {
            counts.add(entry.state);
        }
        counts
    }

    pub fn total(&self) -> Counts {
        let mut counts = Counts::default();
        for (_, state) in &self.settings {
            counts.add(*state);
        }
        for entry in &self.entries {
            counts.add(entry.state);
        }
        counts
    }

    /// Whether saving would write anything.
    pub fn has_unsaved(&self) -> bool {
        self.total().unsaved > 0
    }

    /// Header summary, e.g. `3 modified · 2 unsaved`.
    pub fn summary(&self) -> String {
        self.total().summary()
    }
}

/// The fixed sides of the comparison: built-in defaults, the saved config, and the draft as it
/// was when Settings opened. Build one when Settings opens and again after a save.
#[derive(Clone, Debug, PartialEq)]
pub struct ChangeTracker {
    default: AppConfig,
    saved: AppConfig,
    opened: AppConfig,
    default_providers: ProviderSetups,
    saved_providers: ProviderSetups,
    scope: Scope,
    command_line: Vec<SettingId>,
}

impl Default for ChangeTracker {
    fn default() -> Self {
        let config = AppConfig::default();
        Self::new(&config, &config)
    }
}

impl ChangeTracker {
    /// `saved` is the config on disk. `opened` is the draft Settings starts with, which also
    /// carries session state such as a `--theme` flag; rows where the two differ are session
    /// overrides until the user edits them.
    pub fn new(saved: &AppConfig, opened: &AppConfig) -> Self {
        Self::with_scope(saved, opened, Scope::All)
    }

    /// Like [`ChangeTracker::new`], restricting change counts and resets to `scope`.
    pub fn with_scope(saved: &AppConfig, opened: &AppConfig, scope: Scope) -> Self {
        let default = AppConfig::default();
        Self {
            default_providers: ProviderSetups::from_config(&default),
            saved_providers: ProviderSetups::from_config(saved),
            default,
            saved: saved.clone(),
            opened: opened.clone(),
            scope,
            command_line: Vec::new(),
        }
    }

    /// Names the settings a switch on the command line decides for this run (`--theme`). As
    /// long as nobody edits such a row, it stands for what is saved and is never written.
    pub fn given_on_command_line(mut self, ids: impl IntoIterator<Item = SettingId>) -> Self {
        self.command_line.extend(ids);
        self
    }

    /// Whether the row of `id` shows what the command line said and nobody has edited it.
    pub fn is_from_command_line(&self, draft: &AppConfig, id: SettingId) -> bool {
        self.command_line.contains(&id) && same_setting(id, draft, &self.opened)
    }

    /// What the row of a setting says while the command line decides it.
    pub fn switch_note(&self, draft: &AppConfig, id: SettingId) -> Option<String> {
        self.is_from_command_line(draft, id).then(|| {
            format!(
                "From the command line for this run · saved is {}",
                self.saved_value_label(id)
            )
        })
    }

    /// The configuration a save of `draft` is about: the draft without what only the command
    /// line said.
    pub fn to_save(&self, draft: &AppConfig) -> AppConfig {
        let mut config = draft.clone();
        for id in &self.command_line {
            if self.is_from_command_line(draft, *id) {
                let mut providers = self.saved_providers.clone();
                copy_setting(
                    *id,
                    &self.saved,
                    &self.saved_providers,
                    &mut config,
                    &mut providers,
                );
            }
        }
        config
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    pub fn saved(&self) -> &AppConfig {
        &self.saved
    }

    /// State of every row of `draft`. `providers` is the live provider form, which knows the
    /// chosen method even before it is complete enough to be written to the config.
    pub fn changes<'a>(
        &'a self,
        draft: &'a AppConfig,
        providers: &ProviderSetups,
    ) -> SettingsChanges<'a> {
        let mut settings = Vec::with_capacity(8);
        let mut push = |id: SettingId, state: SettingState| {
            if !state.is_default() {
                settings.push((id, state));
            }
        };

        for id in PLAIN_SETTINGS {
            if self.scope.includes(id) {
                push(id, self.plain_state(draft, id));
            }
        }
        for (role, field) in font_settings::font_rows() {
            let id = SettingId::Font(role, field);
            push(id, self.plain_state(draft, id));
        }
        for kind in ProviderKind::ALL {
            let form = providers.get(kind);
            for field in form.visible_fields() {
                push(
                    SettingId::Provider(kind, field),
                    self.provider_state(form, field),
                );
            }
        }
        for field in assistant_setup::visible_fields(&draft.assistant) {
            let id = SettingId::Assistant(field);
            push(id, self.plain_state(draft, id));
        }

        SettingsChanges {
            settings,
            entries: self.entry_changes(draft, providers),
        }
    }

    /// State of a single row. Prefer [`ChangeTracker::changes`] when drawing all of Settings.
    pub fn state(
        &self,
        draft: &AppConfig,
        providers: &ProviderSetups,
        id: SettingId,
    ) -> SettingState {
        if !self.scope.includes(id) {
            return SettingState::Default;
        }
        match id {
            SettingId::Provider(kind, field) => {
                let form = providers.get(kind);
                if form.visible_fields().contains(&field) {
                    self.provider_state(form, field)
                } else {
                    SettingState::Default
                }
            }
            SettingId::Assistant(field)
                if !assistant_setup::visible_fields(&draft.assistant).contains(&field) =>
            {
                SettingState::Default
            }
            _ => self.plain_state(draft, id),
        }
    }

    fn plain_state(&self, draft: &AppConfig, id: SettingId) -> SettingState {
        if self.is_from_command_line(draft, id) {
            // The switch is not a change of the file.
            let saved_is_default = same_setting(id, &self.saved, &self.default);
            return SettingState::classify(true, saved_is_default, false, false);
        }
        let draft_is_saved = same_setting(id, draft, &self.saved);
        let session_override = !draft_is_saved
            && same_setting(id, draft, &self.opened)
            && !same_setting(id, &self.opened, &self.saved);
        SettingState::classify(
            draft_is_saved,
            same_setting(id, &self.saved, &self.default),
            same_setting(id, draft, &self.default),
            session_override,
        )
    }

    /// Provider rows compare what the form shows, not raw config fields, so switching the
    /// method and back leaves nothing behind.
    fn provider_state(&self, form: &ProviderSetup, field: SetupField) -> SettingState {
        let saved = self.saved_providers.get(form.kind);
        let default = self.default_providers.get(form.kind);
        let same = |a: &ProviderSetup, b: &ProviderSetup| match field {
            SetupField::Method => a.method == b.method,
            _ => a.value(field).trim() == b.value(field).trim(),
        };
        SettingState::classify(
            same(form, saved),
            same(saved, default),
            same(form, default),
            false,
        )
    }

    fn entry_changes<'a>(
        &'a self,
        draft: &'a AppConfig,
        providers: &ProviderSetups,
    ) -> Vec<EntryChange<'a>> {
        let mut entries = Vec::new();
        let state = |in_draft: bool, same: bool| {
            if same {
                SettingState::Modified
            } else if in_draft {
                SettingState::Unsaved(Unsaved::Edit)
            } else {
                SettingState::Unsaved(Unsaved::PendingReset)
            }
        };

        if draft.ui.theme_overrides.is_some() || self.saved.ui.theme_overrides.is_some() {
            entries.push(EntryChange {
                table: EntryTable::ThemeOverrides,
                name: "",
                state: state(
                    draft.ui.theme_overrides.is_some(),
                    draft.ui.theme_overrides == self.saved.ui.theme_overrides,
                ),
            });
        }

        for name in merged_keys(draft.themes.keys(), self.saved.themes.keys()) {
            let (d, s) = (draft.themes.get(name), self.saved.themes.get(name));
            entries.push(EntryChange {
                table: EntryTable::Themes,
                name,
                state: state(d.is_some(), d == s),
            });
        }

        for name in merged_keys(draft.mcp_servers.keys(), self.saved.mcp_servers.keys()) {
            // A provider form owns its server entry and reports it through its own rows.
            let owned = ProviderKind::ALL.into_iter().any(|kind| {
                providers.get(kind).server_name() == name
                    || self.saved_providers.get(kind).server_name() == name
            });
            if owned {
                continue;
            }
            let (d, s) = (
                draft.mcp_servers.get(name),
                self.saved.mcp_servers.get(name),
            );
            entries.push(EntryChange {
                table: EntryTable::McpServers,
                name,
                state: state(d.is_some(), d == s),
            });
        }
        entries
    }

    /// Puts one setting back to its built-in default in the draft and the provider form.
    /// Settings outside this tracker's [`Scope`] are left unchanged.
    pub fn reset_to_default(
        &self,
        draft: &mut AppConfig,
        providers: &mut ProviderSetups,
        id: SettingId,
    ) {
        if self.scope.includes(id) {
            copy_setting(id, &self.default, &self.default_providers, draft, providers);
        }
    }

    /// Puts one setting back to its saved value in the draft and the provider form.
    /// Settings outside this tracker's [`Scope`] are left unchanged.
    pub fn revert_to_saved(
        &self,
        draft: &mut AppConfig,
        providers: &mut ProviderSetups,
        id: SettingId,
    ) {
        if self.scope.includes(id) {
            copy_setting(id, &self.saved, &self.saved_providers, draft, providers);
        }
    }

    /// Removes a table entry from the draft; defaults have none.
    pub fn reset_entry(&self, draft: &mut AppConfig, table: EntryTable, name: &str) {
        match table {
            EntryTable::Themes => {
                draft.themes.remove(name);
            }
            EntryTable::ThemeOverrides => draft.ui.theme_overrides = None,
            EntryTable::McpServers => {
                draft.mcp_servers.remove(name);
            }
        }
    }

    /// Restores a table entry in the draft to what is saved.
    pub fn revert_entry(&self, draft: &mut AppConfig, table: EntryTable, name: &str) {
        match table {
            EntryTable::Themes => match self.saved.themes.get(name) {
                Some(entry) => {
                    draft.themes.insert(name.to_string(), entry.clone());
                }
                None => {
                    draft.themes.remove(name);
                }
            },
            EntryTable::ThemeOverrides => {
                draft.ui.theme_overrides = self.saved.ui.theme_overrides.clone();
            }
            EntryTable::McpServers => match self.saved.mcp_servers.get(name) {
                Some(entry) => {
                    draft.mcp_servers.insert(name.to_string(), entry.clone());
                }
                None => {
                    draft.mcp_servers.remove(name);
                }
            },
        }
    }

    /// Resets every setting and table entry of one section to its default. Settings outside
    /// this tracker's [`Scope`] (such as `[ui.animations]` under [`Scope::Terminal`]) are left
    /// untouched.
    pub fn reset_section(
        &self,
        draft: &mut AppConfig,
        providers: &mut ProviderSetups,
        section: Section,
    ) {
        match section {
            Section::General => {
                self.reset_to_default(draft, providers, SettingId::UpdatesCheck);
                self.reset_to_default(draft, providers, SettingId::UpdatesChannel);
                self.reset_to_default(draft, providers, SettingId::RememberRecent);
                self.reset_to_default(draft, providers, SettingId::TerminalMouse);
            }
            Section::Appearance => {
                self.reset_to_default(draft, providers, SettingId::Theme);
                self.reset_to_default(draft, providers, SettingId::InspectorOpen);
                self.reset_to_default(draft, providers, SettingId::Renderer);
                draft.ui.theme_overrides = None;
                draft.themes.clear();
                draft.ui.fonts = FontConfig::default();
                if self.scope == Scope::All {
                    draft.ui.animations = AnimationConfig::default();
                }
            }
            Section::Diff => draft.diff = self.default.diff.clone(),
            Section::Comments => draft.comments = self.default.comments.clone(),
            Section::Editor => draft.editor = self.default.editor.clone(),
            Section::QueueViews => {
                self.reset_to_default(draft, providers, SettingId::ReviewQueueEnabled);
                self.reset_to_default(draft, providers, SettingId::ReviewQueueRefresh);
                draft.review_queue.views = self.default.review_queue.views.clone();
                self.reset_to_default(draft, providers, SettingId::ReviewQueueHomeView);
            }
            Section::Providers => {
                draft.github = self.default.github.clone();
                draft.atlassian = self.default.atlassian.clone();
                draft.mcp_servers.clear();
                *providers = ProviderSetups::from_config(draft);
            }
            Section::Assistant => draft.assistant = AssistantConfig::default(),
            Section::Patterns => {
                self.reset_to_default(draft, providers, SettingId::IssueLinkPatterns);
                self.reset_to_default(draft, providers, SettingId::IssueLinksFromHost);
            }
        }
    }

    /// Resets every setting in this tracker's [`Scope`] to its built-in default. Settings
    /// outside the scope (`[ui.animations]` and `[ui] renderer` under [`Scope::Terminal`])
    /// keep what `draft` holds. The Review Queue's views are shown in the Settings of both apps and
    /// go back to the built-in views.
    pub fn reset_all(&self, draft: &mut AppConfig, providers: &mut ProviderSetups) {
        let animations = (!self.scope.includes(SettingId::AnimationMode))
            .then(|| std::mem::take(&mut draft.ui.animations));
        let renderer = (!self.scope.includes(SettingId::Renderer))
            .then(|| std::mem::take(&mut draft.ui.renderer));
        // Keys of earlier versions no row shows: what the user wrote stays in the file.
        let home_suggestions = draft.review_queue.home_suggestions.take();
        let home_filter = draft.review_queue.home_filter.take();
        // Settings that could not be read are not read now either.
        let unread = draft.issue_links.unread;
        *draft = self.default.clone();
        draft.issue_links.unread = unread;
        draft.review_queue.home_suggestions = home_suggestions;
        draft.review_queue.home_filter = home_filter;
        if let Some(animations) = animations {
            draft.ui.animations = animations;
        }
        if let Some(renderer) = renderer {
            draft.ui.renderer = renderer;
        }
        *providers = ProviderSetups::from_config(draft);
    }

    /// The saved value of a row, formatted for a "was …" hint.
    pub fn saved_value_label(&self, id: SettingId) -> String {
        value_label(id, &self.saved, &self.saved_providers)
    }

    /// What a non-default row says about itself, e.g. `Unsaved · was 12 pt`. Empty for rows at
    /// their default.
    pub fn hint(&self, id: SettingId, state: SettingState) -> String {
        match state {
            SettingState::Default => String::new(),
            SettingState::Unsaved(Unsaved::Edit) => {
                format!("Unsaved · was {}", self.saved_value_label(id))
            }
            SettingState::Unsaved(Unsaved::SessionOverride) => {
                format!("Session override · saved is {}", self.saved_value_label(id))
            }
            _ => state.label().to_string(),
        }
    }
}

/// Names present in either map, each once, in order.
fn merged_keys<'a>(
    a: impl Iterator<Item = &'a String>,
    b: impl Iterator<Item = &'a String>,
) -> Vec<&'a str> {
    let mut names: Vec<&str> = a.chain(b).map(String::as_str).collect();
    names.sort_unstable();
    names.dedup();
    names
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() <= FLOAT_TOLERANCE
}

/// Text settings ignore surrounding whitespace, and empty is the same as absent.
fn same_text(a: Option<&str>, b: Option<&str>) -> bool {
    a.map(str::trim).filter(|s| !s.is_empty()) == b.map(str::trim).filter(|s| !s.is_empty())
}

/// Whether a non-provider setting has the same effective value in two configs. Numbers are
/// compared the way they will be used: clamped, and with a tolerance for floats.
fn same_setting(id: SettingId, a: &AppConfig, b: &AppConfig) -> bool {
    let (anim_a, anim_b) = (&a.ui.animations, &b.ui.animations);
    match id {
        SettingId::Theme => a.ui.theme.trim().eq_ignore_ascii_case(b.ui.theme.trim()),
        SettingId::InspectorOpen => a.ui.inspector_open == b.ui.inspector_open,
        SettingId::RememberRecent => {
            a.ui.remember_recent_repositories == b.ui.remember_recent_repositories
        }
        SettingId::TerminalMouse => a.ui.terminal_mouse == b.ui.terminal_mouse,
        SettingId::ReviewQueueEnabled => a.review_queue.enabled == b.review_queue.enabled,
        SettingId::ReviewQueueRefresh => {
            a.review_queue.refresh_after_minutes == b.review_queue.refresh_after_minutes
        }
        SettingId::UpdatesCheck => a.updates.check == b.updates.check,
        SettingId::UpdatesChannel => a.updates.channel == b.updates.channel,
        SettingId::Renderer => {
            a.ui.renderer
                .trim()
                .eq_ignore_ascii_case(b.ui.renderer.trim())
        }
        SettingId::Font(role, field) => same_font_field(&a.ui.fonts, &b.ui.fonts, role, field),
        SettingId::AnimationMode => anim_a.mode == anim_b.mode,
        SettingId::AnimationSpeed => {
            close(anim_a.clamped_speed_scale(), anim_b.clamped_speed_scale())
        }
        SettingId::PanelTransitions => anim_a.panel_transitions == anim_b.panel_transitions,
        SettingId::ModalTransitions => anim_a.modal_transitions == anim_b.modal_transitions,
        SettingId::SmoothScroll => anim_a.smooth_scroll == anim_b.smooth_scroll,
        SettingId::LandingHighlight => anim_a.landing_highlight == anim_b.landing_highlight,
        SettingId::ContextLines => a.diff.context_lines == b.diff.context_lines,
        SettingId::IgnoreWhitespace => a.diff.ignore_whitespace == b.diff.ignore_whitespace,
        SettingId::SoftWrap => a.diff.soft_wrap == b.diff.soft_wrap,
        SettingId::SideBySideMinCols => {
            a.diff.side_by_side_min_cols == b.diff.side_by_side_min_cols
        }
        SettingId::OverviewRail => a.diff.overview_rail == b.diff.overview_rail,
        SettingId::Preview(class) => a.diff.preview.mode(class) == b.diff.preview.mode(class),
        SettingId::EditorCommand => {
            same_text(a.editor.command.as_deref(), b.editor.command.as_deref())
        }
        SettingId::CommentLabels => a.comments.labels == b.comments.labels,
        SettingId::ReviewQueueViews => a.review_queue.views == b.review_queue.views,
        SettingId::ReviewQueueHomeView => {
            a.review_queue.home_view.trim() == b.review_queue.home_view.trim()
        }
        SettingId::IssueLinkPatterns => a.issue_links.patterns == b.issue_links.patterns,
        SettingId::IssueLinksFromHost => a.issue_links.from_host == b.issue_links.from_host,
        // Provider rows are compared through their forms.
        SettingId::Provider(..) => true,
        SettingId::Assistant(field) => same_assistant_field(&a.assistant, &b.assistant, field),
    }
}

fn same_assistant_field(a: &AssistantConfig, b: &AssistantConfig, field: AssistantField) -> bool {
    use AssistantField as F;
    let text = |x: &Option<String>, y: &Option<String>| same_text(x.as_deref(), y.as_deref());
    match field {
        F::Backend => a.backend == b.backend,
        F::ClaudeCommand => a.claude_code.command.trim() == b.claude_code.command.trim(),
        F::ClaudeModel => text(&a.claude_code.model, &b.claude_code.model),
        F::AnthropicModel => a.anthropic.model.trim() == b.anthropic.model.trim(),
        F::AnthropicApiKey => text(&a.anthropic.api_key_env, &b.anthropic.api_key_env),
        F::AnthropicBaseUrl => text(&a.anthropic.base_url, &b.anthropic.base_url),
        F::AnthropicEffort => a.anthropic.effort == b.anthropic.effort,
        F::AnthropicMaxTokens => a.anthropic.max_tokens == b.anthropic.max_tokens,
        F::AnthropicRefusalFallback => a.anthropic.refusal_fallback == b.anthropic.refusal_fallback,
        F::OpenAiApi => a.openai.api == b.openai.api,
        F::OpenAiModel => a.openai.model.trim() == b.openai.model.trim(),
        F::OpenAiBaseUrl => text(&a.openai.base_url, &b.openai.base_url),
        F::OpenAiApiKey => text(&a.openai.api_key_env, &b.openai.api_key_env),
        F::OpenAiMaxTokens => a.openai.max_output_tokens == b.openai.max_output_tokens,
        F::AcpAgent | F::AcpCommand => same_text(Some(&a.acp.command), Some(&b.acp.command)),
        F::AcpModel => text(&a.acp.model, &b.acp.model),
        F::PersistHistory => a.persist_history == b.persist_history,
        F::AllowCodeMode => a.allow_code_mode == b.allow_code_mode,
    }
}

fn copy_assistant_field(from: &AssistantConfig, to: &mut AssistantConfig, field: AssistantField) {
    use AssistantField as F;
    match field {
        F::Backend => to.backend = from.backend,
        F::ClaudeCommand => to.claude_code.command = from.claude_code.command.clone(),
        F::ClaudeModel => to.claude_code.model = from.claude_code.model.clone(),
        F::AnthropicModel => to.anthropic.model = from.anthropic.model.clone(),
        F::AnthropicApiKey => to.anthropic.api_key_env = from.anthropic.api_key_env.clone(),
        F::AnthropicBaseUrl => to.anthropic.base_url = from.anthropic.base_url.clone(),
        F::AnthropicEffort => to.anthropic.effort = from.anthropic.effort,
        F::AnthropicMaxTokens => to.anthropic.max_tokens = from.anthropic.max_tokens,
        F::AnthropicRefusalFallback => {
            to.anthropic.refusal_fallback = from.anthropic.refusal_fallback;
        }
        F::OpenAiApi => to.openai.api = from.openai.api,
        F::OpenAiModel => to.openai.model = from.openai.model.clone(),
        F::OpenAiBaseUrl => to.openai.base_url = from.openai.base_url.clone(),
        F::OpenAiApiKey => to.openai.api_key_env = from.openai.api_key_env.clone(),
        F::OpenAiMaxTokens => to.openai.max_output_tokens = from.openai.max_output_tokens,
        F::AcpAgent | F::AcpCommand => to.acp.command = from.acp.command.clone(),
        F::AcpModel => to.acp.model = from.acp.model.clone(),
        F::PersistHistory => to.persist_history = from.persist_history,
        F::AllowCodeMode => to.allow_code_mode = from.allow_code_mode,
    }
}

fn same_font_field(a: &FontConfig, b: &FontConfig, role: FontRole, field: FontField) -> bool {
    match (role, field) {
        (_, FontField::Family) => same_text(
            Some(font_settings::family(a, role)),
            Some(font_settings::family(b, role)),
        ),
        (FontRole::Code, FontField::Size) => close(a.code.clamped_size(), b.code.clamped_size()),
        (FontRole::Interface, FontField::Size) => {
            close(a.interface.clamped_size(), b.interface.clamped_size())
        }
        (FontRole::Code, FontField::LineHeight) => {
            close(a.code.clamped_line_height(), b.code.clamped_line_height())
        }
        (FontRole::Interface, FontField::LineHeight) => close(
            a.interface.clamped_line_height(),
            b.interface.clamped_line_height(),
        ),
        (FontRole::Code, FontField::LetterSpacing) => close(
            a.code.clamped_letter_spacing(),
            b.code.clamped_letter_spacing(),
        ),
        (FontRole::Interface, FontField::LetterSpacing) => close(
            a.interface.clamped_letter_spacing(),
            b.interface.clamped_letter_spacing(),
        ),
        // Only the code font has a bold weight.
        (_, FontField::BoldWeight) => a.code.clamped_bold_weight() == b.code.clamped_bold_weight(),
    }
}

/// Copies one setting from `from` into the draft (and the provider form for provider rows).
fn copy_setting(
    id: SettingId,
    from: &AppConfig,
    from_providers: &ProviderSetups,
    draft: &mut AppConfig,
    providers: &mut ProviderSetups,
) {
    let (anim, from_anim) = (&mut draft.ui.animations, &from.ui.animations);
    match id {
        SettingId::Theme => draft.ui.theme = from.ui.theme.clone(),
        SettingId::InspectorOpen => draft.ui.inspector_open = from.ui.inspector_open,
        SettingId::RememberRecent => {
            draft.ui.remember_recent_repositories = from.ui.remember_recent_repositories;
        }
        SettingId::TerminalMouse => draft.ui.terminal_mouse = from.ui.terminal_mouse,
        SettingId::ReviewQueueEnabled => draft.review_queue.enabled = from.review_queue.enabled,
        SettingId::ReviewQueueRefresh => {
            draft.review_queue.refresh_after_minutes = from.review_queue.refresh_after_minutes;
        }
        SettingId::UpdatesCheck => draft.updates.check = from.updates.check,
        SettingId::UpdatesChannel => draft.updates.channel = from.updates.channel,
        SettingId::Renderer => draft.ui.renderer = from.ui.renderer.clone(),
        SettingId::Font(role, field) => {
            copy_font_field(&from.ui.fonts, &mut draft.ui.fonts, role, field);
        }
        SettingId::AnimationMode => anim.mode = from_anim.mode,
        SettingId::AnimationSpeed => anim.speed_scale = from_anim.speed_scale,
        SettingId::PanelTransitions => anim.panel_transitions = from_anim.panel_transitions,
        SettingId::ModalTransitions => anim.modal_transitions = from_anim.modal_transitions,
        SettingId::SmoothScroll => anim.smooth_scroll = from_anim.smooth_scroll,
        SettingId::LandingHighlight => anim.landing_highlight = from_anim.landing_highlight,
        SettingId::ContextLines => draft.diff.context_lines = from.diff.context_lines,
        SettingId::IgnoreWhitespace => draft.diff.ignore_whitespace = from.diff.ignore_whitespace,
        SettingId::SoftWrap => draft.diff.soft_wrap = from.diff.soft_wrap,
        SettingId::SideBySideMinCols => {
            draft.diff.side_by_side_min_cols = from.diff.side_by_side_min_cols;
        }
        SettingId::OverviewRail => draft.diff.overview_rail = from.diff.overview_rail,
        SettingId::Preview(class) => {
            draft
                .diff
                .preview
                .set_mode(class, from.diff.preview.mode(class));
        }
        SettingId::EditorCommand => draft.editor.command = from.editor.command.clone(),
        SettingId::CommentLabels => draft.comments.labels = from.comments.labels.clone(),
        SettingId::IssueLinkPatterns => {
            draft.issue_links.patterns = from.issue_links.patterns.clone();
        }
        SettingId::IssueLinksFromHost => draft.issue_links.from_host = from.issue_links.from_host,
        SettingId::ReviewQueueViews => {
            // Home's view goes along: a view the copy renames back is followed, one it takes
            // away is let go of.
            let before = std::mem::replace(
                &mut draft.review_queue.views,
                from.review_queue.views.clone(),
            );
            crate::review_queue::view_settings::keep_home_view(
                &mut draft.review_queue.home_view,
                &before,
                &draft.review_queue.views,
            );
        }
        SettingId::ReviewQueueHomeView => {
            // A name the draft's views do not have would only leave a warning behind.
            let name = from.review_queue.home_view.trim();
            let known = crate::review_queue::view_settings::rows(&draft.review_queue.views)
                .iter()
                .any(|row| row.name.trim() == name);
            draft.review_queue.home_view = if known {
                from.review_queue.home_view.clone()
            } else {
                String::new()
            };
        }
        SettingId::Provider(kind, field) => {
            let source = from_providers.get(kind);
            let form = providers.get_mut(kind);
            match field {
                SetupField::Method => form.method = source.method,
                _ => form.set_value(field, source.value(field)),
            }
            form.apply(draft);
        }
        SettingId::Assistant(field) => {
            copy_assistant_field(&from.assistant, &mut draft.assistant, field);
        }
    }
}

fn copy_font_field(from: &FontConfig, to: &mut FontConfig, role: FontRole, field: FontField) {
    match (role, field) {
        (_, FontField::Family) => {
            font_settings::set_family(to, role, font_settings::family(from, role));
        }
        (FontRole::Code, FontField::Size) => to.code.size = from.code.size,
        (FontRole::Interface, FontField::Size) => to.interface.size = from.interface.size,
        (FontRole::Code, FontField::LineHeight) => to.code.line_height = from.code.line_height,
        (FontRole::Interface, FontField::LineHeight) => {
            to.interface.line_height = from.interface.line_height;
        }
        (FontRole::Code, FontField::LetterSpacing) => {
            to.code.letter_spacing = from.code.letter_spacing;
        }
        (FontRole::Interface, FontField::LetterSpacing) => {
            to.interface.letter_spacing = from.interface.letter_spacing;
        }
        (_, FontField::BoldWeight) => to.code.bold_weight = from.code.bold_weight,
    }
}

fn on_off(value: bool) -> String {
    if value { "On" } else { "Off" }.to_string()
}

/// Formatted value of a setting, matching how the Settings rows show it.
fn value_label(id: SettingId, config: &AppConfig, providers: &ProviderSetups) -> String {
    let anim = &config.ui.animations;
    match id {
        SettingId::Theme => config.ui.theme.trim().to_string(),
        SettingId::InspectorOpen => on_off(config.ui.inspector_open),
        SettingId::RememberRecent => on_off(config.ui.remember_recent_repositories),
        SettingId::TerminalMouse => on_off(config.ui.terminal_mouse),
        SettingId::ReviewQueueEnabled => on_off(config.review_queue.enabled),
        SettingId::ReviewQueueRefresh => {
            format!("{} min", config.review_queue.refresh_after_minutes)
        }
        SettingId::UpdatesCheck => config.updates.check.label().to_string(),
        SettingId::UpdatesChannel => config.updates.channel.label().to_string(),
        SettingId::Renderer => match Renderer::parse(&config.ui.renderer) {
            Some(renderer) => renderer.label().to_string(),
            None => config.ui.renderer.trim().to_string(),
        },
        SettingId::Font(role, field) => {
            font_settings::field_value_label(&config.ui.fonts, role, field)
        }
        SettingId::AnimationMode => anim.mode.label().to_string(),
        SettingId::AnimationSpeed => format!("{:.1}×", anim.clamped_speed_scale()),
        SettingId::PanelTransitions => on_off(anim.panel_transitions),
        SettingId::ModalTransitions => on_off(anim.modal_transitions),
        SettingId::SmoothScroll => on_off(anim.smooth_scroll),
        SettingId::LandingHighlight => on_off(anim.landing_highlight),
        SettingId::ContextLines => format!("{} lines", config.diff.context_lines),
        SettingId::IgnoreWhitespace => on_off(config.diff.ignore_whitespace),
        SettingId::SoftWrap => on_off(config.diff.soft_wrap),
        SettingId::SideBySideMinCols => format!("{} cols", config.diff.side_by_side_min_cols),
        SettingId::OverviewRail => on_off(config.diff.overview_rail),
        SettingId::Preview(class) => config.diff.preview.mode(class).label().to_string(),
        SettingId::EditorCommand => config
            .editor
            .command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("auto")
            .to_string(),
        SettingId::CommentLabels => match config.comments.labels.len() {
            0 => "no custom labels".to_string(),
            1 => "1 custom label".to_string(),
            n => format!("{n} custom labels"),
        },
        SettingId::IssueLinkPatterns => match config.issue_links.patterns.len() {
            0 => "no patterns".to_string(),
            1 => "1 pattern".to_string(),
            n => format!("{n} patterns"),
        },
        SettingId::IssueLinksFromHost => on_off(config.issue_links.from_host),
        SettingId::ReviewQueueViews => match config.review_queue.views.len() {
            0 => "the built-in views".to_string(),
            1 => "1 view".to_string(),
            n => format!("{n} views"),
        },
        SettingId::ReviewQueueHomeView => match config.review_queue.home_view.trim() {
            "" => "the first view".to_string(),
            name => name.to_string(),
        },
        SettingId::Provider(kind, field) => {
            let value = providers.get(kind).value(field).trim();
            if value.is_empty() { "unset" } else { value }.to_string()
        }
        SettingId::Assistant(field) => {
            let value = assistant_setup::value(&config.assistant, field);
            if value.trim().is_empty() {
                "unset".to_string()
            } else {
                value
            }
        }
    }
}

/// What `config` says for `id`, for a sentence about the settings file. `None` when that is not
/// for a screen: a name of a key, and an address that holds a login. Of a command it is the
/// program alone.
pub fn value_on_screen(id: SettingId, config: &AppConfig) -> Option<String> {
    use AssistantField as A;
    let providers = ProviderSetups::from_config(config);
    let value = value_label(id, config, &providers);
    let is_address = |value: &str| value.starts_with("http://") || value.starts_with("https://");
    let address = |value: String| (!value.contains(['@', '?', '#'])).then_some(value);
    let is_set = !matches!(value.as_str(), "unset" | "auto");
    match id {
        SettingId::Provider(_, field) if field.is_secret() => None,
        SettingId::Assistant(field) if field.kind() == FieldKind::Secret => None,
        SettingId::Provider(_, SetupField::McpServer) if is_address(&value) => address(value),
        SettingId::Provider(_, SetupField::BaseUrl | SetupField::GitHubHost)
        | SettingId::Assistant(A::AnthropicBaseUrl | A::OpenAiBaseUrl) => address(value),
        SettingId::EditorCommand
        | SettingId::Provider(_, SetupField::McpServer)
        | SettingId::Assistant(A::ClaudeCommand | A::AcpCommand)
            if is_set =>
        {
            Some(assistant_setup::program_name(&value))
        }
        _ => Some(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AnimationMode, McpServerConfig};
    use crate::preview::PreviewMode;
    use crate::provider_setup::ConnectionMethod;
    use crate::review_queue::QueueView;
    use crate::theme::ThemeOverride;

    const CODE_SIZE: SettingId = SettingId::Font(FontRole::Code, FontField::Size);
    const CODE_FAMILY: SettingId = SettingId::Font(FontRole::Code, FontField::Family);
    const GH_METHOD: SettingId = SettingId::Provider(ProviderKind::GitHub, SetupField::Method);
    const GH_HOST: SettingId = SettingId::Provider(ProviderKind::GitHub, SetupField::GitHubHost);

    /// Tracker for Settings opened on `saved` with no session state.
    fn opened_on(saved: &AppConfig) -> (ChangeTracker, AppConfig, ProviderSetups) {
        (
            ChangeTracker::new(saved, saved),
            saved.clone(),
            ProviderSetups::from_config(saved),
        )
    }

    #[test]
    fn what_the_command_line_decides_counts_as_saved_until_its_row_is_edited() {
        let mut saved = AppConfig::default();
        saved.ui.theme = "nord".to_string();
        let mut opened = saved.clone();
        opened.ui.theme = "light".to_string();
        let tracker = ChangeTracker::new(&saved, &opened).given_on_command_line([SettingId::Theme]);
        let providers = ProviderSetups::from_config(&opened);
        let mut draft = opened.clone();
        draft.diff.context_lines = 9;
        assert_eq!(
            tracker.state(&draft, &providers, SettingId::Theme),
            SettingState::Modified,
            "nord is not the default"
        );
        assert_eq!(
            tracker.switch_note(&draft, SettingId::Theme).as_deref(),
            Some("From the command line for this run · saved is nord")
        );
        let mut expected = saved.clone();
        expected.diff.context_lines = 9;
        assert_eq!(tracker.to_save(&draft), expected);

        draft.ui.theme = "dracula".to_string();
        assert!(!tracker.is_from_command_line(&draft, SettingId::Theme));
        assert_eq!(tracker.switch_note(&draft, SettingId::Theme), None);
        assert!(
            tracker
                .state(&draft, &providers, SettingId::Theme)
                .is_unsaved()
        );
        assert_eq!(tracker.to_save(&draft), draft);
    }

    #[test]
    fn reverting_or_resetting_the_views_takes_homes_view_along() {
        let view = |name: &str, query: &str| QueueView {
            name: name.to_string(),
            query: query.to_string(),
        };
        // Saved with the built-in views; "Mine" renamed in the draft, Home's view with it.
        let (tracker, mut draft, mut providers) = opened_on(&AppConfig::default());
        let mut renamed = crate::review_queue::builtin_views();
        let mine = renamed.iter().position(|v| v.name == "Mine").unwrap();
        renamed[mine].name = "Authored".to_string();
        draft.review_queue.views = renamed;
        draft.review_queue.home_view = "Authored".to_string();
        tracker.revert_to_saved(&mut draft, &mut providers, SettingId::ReviewQueueViews);
        assert!(draft.review_queue.views.is_empty());
        assert_eq!(draft.review_queue.home_view, "Mine");

        // Saved with two views of one's own, Home on the second: the built-in views do not
        // have it, so Home goes back to the first view.
        let mut saved = AppConfig::default();
        saved.review_queue.views = vec![view("Mine", "author:@me"), view("Bugs", "label:bug")];
        saved.review_queue.home_view = "Bugs".to_string();
        let (tracker, mut draft, mut providers) = opened_on(&saved);
        tracker.reset_to_default(&mut draft, &mut providers, SettingId::ReviewQueueViews);
        assert!(draft.review_queue.views.is_empty());
        assert_eq!(draft.review_queue.home_view, "");
        // Reverting to the two views takes away a built-in view Home came from as well.
        draft.review_queue.home_view = "Re-review".to_string();
        tracker.revert_to_saved(&mut draft, &mut providers, SettingId::ReviewQueueViews);
        assert_eq!(draft.review_queue.home_view, "");

        // A view added and the saved one beside it removed, Home on the new one: reverting
        // the list does not hand Home the view the new one took the place of.
        let (tracker, mut draft, mut providers) = opened_on(&saved);
        draft.review_queue.views = vec![
            view("Mine", "author:@me"),
            view("Security", "label:security"),
        ];
        draft.review_queue.home_view = "Security".to_string();
        tracker.revert_to_saved(&mut draft, &mut providers, SettingId::ReviewQueueViews);
        assert_eq!(draft.review_queue.home_view, "");

        // Reverting Home's view alone to a view the draft's list no longer has: the first view.
        let (tracker, mut draft, mut providers) = opened_on(&saved);
        draft.review_queue.views = vec![view("Mine", "author:@me")];
        draft.review_queue.home_view = "Mine".to_string();
        tracker.revert_to_saved(&mut draft, &mut providers, SettingId::ReviewQueueHomeView);
        assert_eq!(draft.review_queue.home_view, "");
        draft.review_queue.views = saved.review_queue.views.clone();
        tracker.revert_to_saved(&mut draft, &mut providers, SettingId::ReviewQueueHomeView);
        assert_eq!(draft.review_queue.home_view, "Bugs");
    }

    fn state_of(
        tracker: &ChangeTracker,
        draft: &AppConfig,
        providers: &ProviderSetups,
        id: SettingId,
    ) -> SettingState {
        let from_changes = tracker.changes(draft, providers).state(id);
        assert_eq!(from_changes, tracker.state(draft, providers, id), "{id}");
        from_changes
    }

    /// Walks one setting through Default → Unsaved → Modified → pending reset → Default.
    fn assert_lifecycle(id: SettingId, edit: impl Fn(&mut AppConfig, &mut ProviderSetups)) {
        let (tracker, mut draft, mut providers) = opened_on(&AppConfig::default());
        assert_eq!(
            state_of(&tracker, &draft, &providers, id),
            SettingState::Default,
            "{id}"
        );

        edit(&mut draft, &mut providers);
        assert_eq!(
            state_of(&tracker, &draft, &providers, id),
            SettingState::Unsaved(Unsaved::Edit),
            "{id}"
        );
        let changes = tracker.changes(&draft, &providers);
        assert_eq!(
            changes.total(),
            Counts {
                modified: 0,
                unsaved: 1
            },
            "{id}"
        );
        assert_eq!(changes.counts(id.section()).unsaved, 1, "{id}");
        assert!(changes.has_unsaved());
        assert!(
            tracker
                .hint(id, SettingState::Unsaved(Unsaved::Edit))
                .starts_with("Unsaved · was ")
        );

        // Saving turns the edit into a saved customisation.
        let saved = draft.clone();
        let tracker = ChangeTracker::new(&saved, &saved);
        assert_eq!(
            state_of(&tracker, &draft, &providers, id),
            SettingState::Modified,
            "{id}"
        );
        assert_eq!(
            tracker.changes(&draft, &providers).total(),
            Counts {
                modified: 1,
                unsaved: 0
            },
            "{id}"
        );

        // Resetting only that setting is a pending reset until it is saved.
        tracker.reset_to_default(&mut draft, &mut providers, id);
        assert_eq!(
            state_of(&tracker, &draft, &providers, id),
            SettingState::Unsaved(Unsaved::PendingReset),
            "{id}"
        );

        // Reverting restores the saved value instead.
        tracker.revert_to_saved(&mut draft, &mut providers, id);
        assert_eq!(
            state_of(&tracker, &draft, &providers, id),
            SettingState::Modified,
            "{id}"
        );

        tracker.reset_to_default(&mut draft, &mut providers, id);
        let tracker = ChangeTracker::new(&draft, &draft);
        assert_eq!(
            state_of(&tracker, &draft, &providers, id),
            SettingState::Default,
            "{id}"
        );
        assert_eq!(
            tracker.changes(&draft, &providers).total(),
            Counts::default(),
            "{id}"
        );
    }

    #[test]
    fn default_config_has_no_changes() {
        let (tracker, draft, providers) = opened_on(&AppConfig::default());
        let changes = tracker.changes(&draft, &providers);
        assert_eq!(changes.total(), Counts::default());
        assert!(!changes.has_unsaved());
        assert_eq!(changes.summary(), "0 modified · 0 unsaved");
        for section in Section::ALL {
            assert_eq!(changes.counts(section), Counts::default());
            assert_eq!(changes.entries(section).count(), 0);
        }
    }

    #[test]
    fn every_setting_type_goes_through_all_three_states() {
        // bool
        assert_lifecycle(SettingId::InspectorOpen, |d, _| d.ui.inspector_open = true);
        assert_lifecycle(SettingId::RememberRecent, |d, _| {
            d.ui.remember_recent_repositories = false
        });
        assert_lifecycle(SettingId::TerminalMouse, |d, _| d.ui.terminal_mouse = false);
        assert_lifecycle(SettingId::ReviewQueueEnabled, |d, _| {
            d.review_queue.enabled = true
        });
        assert_lifecycle(
            SettingId::Assistant(AssistantField::AllowCodeMode),
            |d, _| d.assistant.allow_code_mode = true,
        );
        assert_lifecycle(SettingId::ReviewQueueViews, |d, _| {
            d.review_queue.views = vec![QueueView {
                name: "Mine".to_string(),
                query: "author:@me".to_string(),
            }]
        });
        assert_lifecycle(SettingId::ReviewQueueHomeView, |d, _| {
            d.review_queue.home_view = "Re-review".to_string()
        });
        assert_lifecycle(SettingId::ReviewQueueRefresh, |d, _| {
            d.review_queue.refresh_after_minutes = 30
        });
        assert_lifecycle(SettingId::SmoothScroll, |d, _| {
            d.ui.animations.smooth_scroll = false
        });
        // enum
        assert_lifecycle(SettingId::AnimationMode, |d, _| {
            d.ui.animations.mode = AnimationMode::Off;
        });
        assert_lifecycle(SettingId::Preview(PreviewClass::Markdown), |d, _| {
            d.diff.preview.markdown = PreviewMode::Preview;
        });
        assert_lifecycle(SettingId::Preview(PreviewClass::Image), |d, _| {
            d.diff.preview.image = PreviewMode::Source;
        });
        // integer
        assert_lifecycle(SettingId::ContextLines, |d, _| d.diff.context_lines = 8);
        assert_lifecycle(SettingId::SideBySideMinCols, |d, _| {
            d.diff.side_by_side_min_cols = 140
        });
        // float
        assert_lifecycle(CODE_SIZE, |d, _| d.ui.fonts.code.size = 14.0);
        assert_lifecycle(SettingId::AnimationSpeed, |d, _| {
            d.ui.animations.speed_scale = 0.5
        });
        // text
        assert_lifecycle(SettingId::Theme, |d, _| d.ui.theme = "light".to_string());
        assert_lifecycle(CODE_FAMILY, |d, _| {
            d.ui.fonts.code.family = "Menlo".to_string()
        });
        // optional text
        assert_lifecycle(SettingId::EditorCommand, |d, _| {
            d.editor.command = Some("code --goto {path}:{line}".to_string());
        });
        // provider row
        assert_lifecycle(GH_HOST, |d, p| {
            p.github
                .set_value(SetupField::GitHubHost, "ghe.example.com");
            p.github.apply(d);
        });
        assert_lifecycle(GH_METHOD, |d, p| {
            p.github.method = ConnectionMethod::Mcp;
            p.github.apply(d);
        });
        // a list
        assert_lifecycle(SettingId::CommentLabels, |d, _| {
            d.comments.labels = vec![toml::Value::Table(toml::map::Map::from_iter([(
                "name".to_string(),
                toml::Value::String("praise".to_string()),
            )]))];
        });
    }

    #[test]
    fn comment_labels_are_one_setting_of_their_own_section() {
        use crate::comment_label_settings::{LabelDraft, LabelForm, LabelRowId};

        let mut saved = AppConfig::default();
        let mut form = LabelForm::default();
        form.draft = LabelDraft {
            name: "praise".to_string(),
            ..LabelDraft::default()
        };
        assert!(form.submit(&mut saved.comments.labels));
        let (tracker, mut draft, mut providers) = opened_on(&saved);
        let id = SettingId::CommentLabels;
        assert_eq!(id.to_string(), "comments.labels");
        assert_eq!(id.section(), Section::Comments);
        assert_eq!(
            state_of(&tracker, &draft, &providers, id),
            SettingState::Modified
        );

        // Adding, moving and changing labels is one unsaved change.
        form.draft = LabelDraft {
            name: "security".to_string(),
            blocking: true,
            ..LabelDraft::default()
        };
        assert!(form.submit(&mut draft.comments.labels));
        assert!(form.move_by(&mut draft.comments.labels, LabelRowId::Entry(1), -1));
        let changes = tracker.changes(&draft, &providers);
        assert_eq!(changes.state(id), SettingState::Unsaved(Unsaved::Edit));
        assert_eq!(
            changes.counts(Section::Comments),
            Counts {
                modified: 0,
                unsaved: 1
            }
        );
        assert_eq!(
            tracker.hint(id, changes.state(id)),
            "Unsaved · was 1 custom label"
        );

        // Moving back is not the saved order yet; revert is.
        tracker.revert_to_saved(&mut draft, &mut providers, id);
        assert_eq!(draft.comments, saved.comments);
        assert_eq!(
            state_of(&tracker, &draft, &providers, id),
            SettingState::Modified
        );

        // The default is no custom labels, and the section reset leaves other sections.
        draft.diff.context_lines = 9;
        tracker.reset_section(&mut draft, &mut providers, Section::Comments);
        assert!(draft.comments.labels.is_empty());
        assert_eq!(draft.diff.context_lines, 9);
        assert_eq!(
            state_of(&tracker, &draft, &providers, id),
            SettingState::Unsaved(Unsaved::PendingReset)
        );
        assert_eq!(tracker.saved_value_label(id), "1 custom label");
    }

    #[test]
    fn assistant_rows_follow_the_chosen_backend() {
        use crate::config::AssistantBackend;
        let backend = SettingId::Assistant(AssistantField::Backend);
        let model = SettingId::Assistant(AssistantField::ClaudeModel);

        // A row of the assistant form goes through the same states as any other.
        assert_lifecycle(backend, |d, _| {
            d.assistant.backend = AssistantBackend::ClaudeCode
        });
        let mut saved = AppConfig::default();
        saved.assistant.backend = AssistantBackend::ClaudeCode;
        saved.assistant.claude_code.model = Some("opus".to_string());
        let (tracker, mut draft, mut providers) = opened_on(&saved);
        let changes = tracker.changes(&draft, &providers);
        assert_eq!(changes.state(backend), SettingState::Modified);
        assert_eq!(changes.state(model), SettingState::Modified);
        assert_eq!(
            changes.counts(Section::Assistant),
            Counts {
                modified: 2,
                unsaved: 0
            }
        );
        assert_eq!(model.to_string(), "assistant.claude_model");
        assert_eq!(tracker.saved_value_label(model), "opus");

        // Switching backend hides the Claude rows: one unsaved row, no leftovers.
        draft.assistant.backend = AssistantBackend::Off;
        let changes = tracker.changes(&draft, &providers);
        assert_eq!(changes.state(model), SettingState::Default);
        assert_eq!(
            tracker.state(&draft, &providers, model),
            SettingState::Default
        );
        assert_eq!(
            changes.counts(Section::Assistant),
            Counts {
                modified: 0,
                unsaved: 1
            }
        );

        // And back: what we started with.
        tracker.revert_to_saved(&mut draft, &mut providers, backend);
        assert_eq!(draft, saved);

        tracker.reset_section(&mut draft, &mut providers, Section::Assistant);
        assert_eq!(draft.assistant, AssistantConfig::default());
    }

    #[test]
    fn floats_compare_with_a_tolerance_after_clamping() {
        let mut saved = AppConfig::default();
        // A value that went through a text round trip.
        saved.ui.fonts.interface.line_height = 1.360_000_1;
        saved.ui.animations.speed_scale = 0.999_999_9;
        // Out of range values are used clamped, so they equal the bound.
        saved.ui.fonts.code.size = 99.0;
        let (tracker, mut draft, providers) = opened_on(&saved);
        let line_height = SettingId::Font(FontRole::Interface, FontField::LineHeight);
        assert_eq!(
            state_of(&tracker, &draft, &providers, line_height),
            SettingState::Default
        );
        assert_eq!(
            state_of(&tracker, &draft, &providers, SettingId::AnimationSpeed),
            SettingState::Default
        );
        assert_eq!(
            state_of(&tracker, &draft, &providers, CODE_SIZE),
            SettingState::Modified
        );

        draft.ui.fonts.code.size = crate::config::MAX_CODE_FONT_SIZE;
        assert_eq!(
            state_of(&tracker, &draft, &providers, CODE_SIZE),
            SettingState::Modified
        );

        // A real step is still a change.
        draft.ui.fonts.interface.line_height = 1.41;
        assert_eq!(
            state_of(&tracker, &draft, &providers, line_height),
            SettingState::Unsaved(Unsaved::Edit)
        );
    }

    #[test]
    fn text_is_trimmed_and_empty_equals_absent() {
        let mut saved = AppConfig::default();
        saved.ui.fonts.code.family = "Menlo".to_string();
        let (tracker, mut draft, providers) = opened_on(&saved);

        draft.ui.fonts.code.family = "  Menlo ".to_string();
        draft.editor.command = Some("   ".to_string());
        draft.ui.theme = " DARK ".to_string();
        let changes = tracker.changes(&draft, &providers);
        assert_eq!(changes.state(CODE_FAMILY), SettingState::Modified);
        assert_eq!(
            changes.state(SettingId::EditorCommand),
            SettingState::Default
        );
        assert_eq!(changes.state(SettingId::Theme), SettingState::Default);
        assert_eq!(
            changes.total(),
            Counts {
                modified: 1,
                unsaved: 0
            }
        );
    }

    #[test]
    fn switching_a_provider_method_and_back_leaves_no_phantom_changes() {
        let mut saved = AppConfig::default();
        saved.github.host = Some("ghe.example.com".to_string());
        let (tracker, mut draft, mut providers) = opened_on(&saved);
        let before = tracker.changes(&draft, &providers).total();
        assert_eq!(
            before,
            Counts {
                modified: 1,
                unsaved: 0
            }
        );

        // To MCP: one unsaved row (the method); the host row is hidden, not counted.
        providers.github.method = ConnectionMethod::Mcp;
        providers.github.apply(&mut draft);
        let changes = tracker.changes(&draft, &providers);
        assert_eq!(
            changes.state(GH_METHOD),
            SettingState::Unsaved(Unsaved::Edit)
        );
        assert_eq!(changes.state(GH_HOST), SettingState::Default);
        assert_eq!(
            changes.total(),
            Counts {
                modified: 0,
                unsaved: 1
            }
        );

        // Typing a server adds its own row.
        providers
            .github
            .set_value(SetupField::McpServer, "github-mcp-server stdio");
        providers.github.apply(&mut draft);
        assert_eq!(tracker.changes(&draft, &providers).total().unsaved, 2);

        // And back: exactly the counts we started with.
        providers.github.method = ConnectionMethod::GhCli;
        providers.github.apply(&mut draft);
        let changes = tracker.changes(&draft, &providers);
        assert_eq!(changes.total(), before);
        assert_eq!(changes.state(GH_HOST), SettingState::Modified);
        assert_eq!(changes.entries(Section::Providers).count(), 0);
    }

    #[test]
    fn provider_rows_loaded_from_config_are_modified() {
        let mut saved = AppConfig::default();
        saved.atlassian.base_url = Some("https://acme.atlassian.net".to_string());
        saved.atlassian.email = Some("dev@example.com".to_string());
        saved.atlassian.backend = crate::config::AtlassianBackend::Rest;
        let (tracker, draft, providers) = opened_on(&saved);
        let changes = tracker.changes(&draft, &providers);
        let row = |field| changes.state(SettingId::Provider(ProviderKind::Atlassian, field));
        assert_eq!(row(SetupField::Method), SettingState::Modified);
        assert_eq!(row(SetupField::BaseUrl), SettingState::Modified);
        assert_eq!(row(SetupField::Email), SettingState::Modified);
        assert_eq!(row(SetupField::Token), SettingState::Default);
        assert_eq!(
            changes.counts(Section::Providers),
            Counts {
                modified: 3,
                unsaved: 0
            }
        );
    }

    #[test]
    fn map_entries_count_once_each_and_owned_servers_are_not_double_counted() {
        let mut saved = AppConfig::default();
        saved
            .themes
            .insert("oceanic".to_string(), ThemeOverride::default());
        saved
            .themes
            .insert("sand".to_string(), ThemeOverride::default());
        saved.ui.theme_overrides = Some(ThemeOverride::default());
        saved.mcp_servers.insert(
            "linear".to_string(),
            McpServerConfig::Stdio {
                command: "linear-mcp".to_string(),
                args: vec!["--stdio".to_string(), "--verbose".to_string()],
                env: Default::default(),
            },
        );
        // The GitHub form owns this one and reports it as its own rows.
        saved.github.backend = crate::config::GitHubBackend::Mcp;
        saved.mcp_servers.insert(
            "github".to_string(),
            McpServerConfig::Stdio {
                command: "github-mcp-server".to_string(),
                args: vec!["stdio".to_string()],
                env: Default::default(),
            },
        );
        let (tracker, mut draft, mut providers) = opened_on(&saved);

        let changes = tracker.changes(&draft, &providers);
        let appearance: Vec<_> = changes.entries(Section::Appearance).collect();
        assert_eq!(appearance.len(), 3);
        assert!(appearance.iter().all(|e| e.state == SettingState::Modified));
        assert_eq!(appearance[1].label(), "Custom theme \"oceanic\"");
        let servers: Vec<_> = changes.entries(Section::Providers).collect();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].label(), "MCP server \"linear\"");
        assert_eq!(
            changes.counts(Section::Appearance),
            Counts {
                modified: 3,
                unsaved: 0
            }
        );
        // Method + server row from the form, plus the unowned `linear` entry.
        assert_eq!(
            changes.counts(Section::Providers),
            Counts {
                modified: 3,
                unsaved: 0
            }
        );

        // Removing an entry is one pending removal; reverting brings it back.
        tracker.reset_entry(&mut draft, EntryTable::Themes, "oceanic");
        let changes = tracker.changes(&draft, &providers);
        let removed = changes
            .entries(Section::Appearance)
            .find(|e| e.name == "oceanic")
            .unwrap();
        assert_eq!(removed.state, SettingState::Unsaved(Unsaved::PendingReset));
        assert_eq!(removed.hint(), "Unsaved · will be removed on save");
        assert_eq!(
            changes.counts(Section::Appearance),
            Counts {
                modified: 2,
                unsaved: 1
            }
        );
        tracker.revert_entry(&mut draft, EntryTable::Themes, "oceanic");
        assert_eq!(draft, saved);

        // Resetting a section clears its settings and its entries, and nothing else.
        tracker.reset_section(&mut draft, &mut providers, Section::Providers);
        assert!(draft.mcp_servers.is_empty());
        assert_eq!(draft.themes, saved.themes);
        let changes = tracker.changes(&draft, &providers);
        assert_eq!(
            changes.counts(Section::Appearance),
            Counts {
                modified: 3,
                unsaved: 0
            }
        );
        assert_eq!(changes.counts(Section::Providers).modified, 0);
        assert!(changes.counts(Section::Providers).unsaved >= 2);
    }

    #[test]
    fn session_overrides_are_unsaved_until_the_user_edits_them() {
        let mut saved = AppConfig::default();
        saved.diff.context_lines = 5;
        // Launched with `--theme light` and `w` pressed before opening Settings.
        let mut opened = saved.clone();
        opened.ui.theme = "light".to_string();
        opened.diff.ignore_whitespace = true;
        let tracker = ChangeTracker::new(&saved, &opened);
        let mut draft = opened.clone();
        let mut providers = ProviderSetups::from_config(&draft);

        let changes = tracker.changes(&draft, &providers);
        let session = SettingState::Unsaved(Unsaved::SessionOverride);
        assert_eq!(changes.state(SettingId::Theme), session);
        assert_eq!(changes.state(SettingId::IgnoreWhitespace), session);
        assert_eq!(
            changes.state(SettingId::ContextLines),
            SettingState::Modified
        );
        // Save would write them, so they count as unsaved.
        assert_eq!(
            changes.total(),
            Counts {
                modified: 1,
                unsaved: 2
            }
        );
        assert_eq!(
            tracker.hint(SettingId::Theme, session),
            "Session override · saved is dark"
        );

        // Editing the row makes it an ordinary unsaved edit.
        draft.ui.theme = "nord".to_string();
        assert_eq!(
            state_of(&tracker, &draft, &providers, SettingId::Theme),
            SettingState::Unsaved(Unsaved::Edit)
        );

        // Reverting to saved drops the override for that row only.
        tracker.revert_to_saved(&mut draft, &mut providers, SettingId::Theme);
        let changes = tracker.changes(&draft, &providers);
        assert_eq!(changes.state(SettingId::Theme), SettingState::Default);
        assert_eq!(changes.state(SettingId::IgnoreWhitespace), session);
    }

    #[test]
    fn section_reset_touches_only_its_own_settings() {
        let mut saved = AppConfig::default();
        saved.ui.theme = "nord".to_string();
        saved.ui.fonts.code.size = 14.0;
        saved.ui.fonts.interface.family = "Inter".to_string();
        saved.ui.animations.mode = AnimationMode::Off;
        saved.diff.context_lines = 9;
        let (tracker, mut draft, mut providers) = opened_on(&saved);

        assert_eq!(Section::ALL.len(), 9);
        assert_eq!(Section::ALL[0], Section::General);
        assert_eq!(SettingId::ReviewQueueViews.section(), Section::QueueViews);
        assert_eq!(CODE_SIZE.section(), Section::Appearance);
        assert_eq!(SettingId::AnimationMode.section(), Section::Appearance);
        assert_eq!(
            tracker
                .changes(&draft, &providers)
                .counts(Section::Appearance),
            Counts {
                modified: 4,
                unsaved: 0
            }
        );

        tracker.reset_section(&mut draft, &mut providers, Section::Appearance);
        assert_eq!(draft.ui.theme, "dark");
        assert_eq!(draft.ui.fonts, FontConfig::default());
        assert_eq!(draft.ui.animations, AnimationConfig::default());
        assert_eq!(draft.diff.context_lines, 9);
        let changes = tracker.changes(&draft, &providers);
        assert_eq!(
            changes.counts(Section::Appearance),
            Counts {
                modified: 0,
                unsaved: 4
            }
        );
        assert_eq!(
            changes.counts(Section::Diff),
            Counts {
                modified: 1,
                unsaved: 0
            }
        );
        assert_eq!(
            changes.state(CODE_SIZE),
            SettingState::Unsaved(Unsaved::PendingReset)
        );
        assert_eq!(
            changes.state(SettingId::AnimationMode),
            SettingState::Unsaved(Unsaved::PendingReset)
        );
        assert_eq!(
            SettingState::Unsaved(Unsaved::PendingReset).label(),
            "Unsaved · will reset to default on save"
        );
    }

    #[test]
    fn general_holds_the_updates_the_recent_list_and_the_mouse() {
        use crate::config::{UpdateChannel, UpdateCheckMode};
        let general = [
            SettingId::UpdatesCheck,
            SettingId::UpdatesChannel,
            SettingId::RememberRecent,
            SettingId::TerminalMouse,
        ];
        for id in general {
            assert_eq!(id.section(), Section::General, "{id}");
            assert!(!id.is_desktop_only(), "{id}");
        }
        assert_eq!(SettingId::ReviewQueueEnabled.section(), Section::QueueViews);
        assert_eq!(SettingId::ReviewQueueRefresh.section(), Section::QueueViews);
        assert_eq!(SettingId::Theme.section(), Section::Appearance);
        assert_eq!(SettingId::InspectorOpen.section(), Section::Appearance);

        let mut saved = AppConfig::default();
        saved.updates.check = UpdateCheckMode::Auto;
        saved.updates.channel = UpdateChannel::Prerelease;
        saved.ui.remember_recent_repositories = !saved.ui.remember_recent_repositories;
        saved.ui.terminal_mouse = !saved.ui.terminal_mouse;
        saved.ui.theme = "nord".to_string();
        saved.ui.inspector_open = !saved.ui.inspector_open;
        saved.review_queue.enabled = true;
        saved.review_queue.refresh_after_minutes = 30;
        for scope in [Scope::All, Scope::Terminal] {
            let tracker = ChangeTracker::with_scope(&saved, &saved, scope);
            let mut draft = saved.clone();
            let mut providers = ProviderSetups::from_config(&draft);
            let changes = tracker.changes(&draft, &providers);
            for (section, modified) in [
                (Section::General, 4),
                (Section::Appearance, 2),
                (Section::QueueViews, 2),
            ] {
                assert_eq!(
                    changes.counts(section),
                    Counts {
                        modified,
                        unsaved: 0
                    },
                    "{section:?} {scope:?}"
                );
            }

            // Appearance's reset leaves the updates, the recent list, the mouse and the queue.
            tracker.reset_section(&mut draft, &mut providers, Section::Appearance);
            assert_eq!(draft.ui.theme, AppConfig::default().ui.theme);
            assert_eq!(
                draft.ui.inspector_open,
                AppConfig::default().ui.inspector_open
            );
            assert_eq!(draft.updates, saved.updates, "{scope:?}");
            assert_eq!(
                draft.ui.remember_recent_repositories,
                saved.ui.remember_recent_repositories
            );
            assert_eq!(draft.ui.terminal_mouse, saved.ui.terminal_mouse);
            assert_eq!(draft.review_queue, saved.review_queue, "{scope:?}");

            // General's reset puts back exactly its four keys.
            let mut draft = saved.clone();
            tracker.reset_section(&mut draft, &mut providers, Section::General);
            let mut expected = saved.clone();
            expected.updates = AppConfig::default().updates;
            expected.ui.remember_recent_repositories =
                AppConfig::default().ui.remember_recent_repositories;
            expected.ui.terminal_mouse = AppConfig::default().ui.terminal_mouse;
            assert_eq!(draft, expected, "{scope:?}");
            let changes = tracker.changes(&draft, &providers);
            assert_eq!(
                changes.counts(Section::General),
                Counts {
                    modified: 0,
                    unsaved: 4
                }
            );
            assert_eq!(
                changes.counts(Section::Appearance),
                Counts {
                    modified: 2,
                    unsaved: 0
                }
            );
        }
    }

    #[test]
    fn both_scopes_count_and_reset_the_queue_settings_and_its_views() {
        let mut saved = AppConfig::default();
        saved.review_queue.enabled = true;
        saved.review_queue.refresh_after_minutes = 30;
        saved.review_queue.views = vec![QueueView {
            name: "Mine".to_string(),
            query: "author:@me".to_string(),
        }];
        for scope in [Scope::All, Scope::Terminal] {
            assert!(scope.includes(SettingId::ReviewQueueEnabled), "{scope:?}");
            assert!(scope.includes(SettingId::ReviewQueueRefresh), "{scope:?}");
            assert!(scope.includes(SettingId::ReviewQueueViews), "{scope:?}");
            let tracker = ChangeTracker::with_scope(&saved, &saved, scope);
            let mut draft = saved.clone();
            let mut providers = ProviderSetups::from_config(&draft);

            let changes = tracker.changes(&draft, &providers);
            assert_eq!(
                changes.counts(Section::Appearance),
                Counts::default(),
                "{scope:?}"
            );
            assert_eq!(
                changes.state(SettingId::ReviewQueueEnabled),
                SettingState::Modified
            );
            assert_eq!(
                changes.counts(Section::QueueViews),
                Counts {
                    modified: 3,
                    unsaved: 0
                },
                "{scope:?}"
            );

            // Neither Appearance nor General holds the queue: their resets leave it as it is.
            tracker.reset_section(&mut draft, &mut providers, Section::Appearance);
            tracker.reset_section(&mut draft, &mut providers, Section::General);
            assert_eq!(draft.review_queue, saved.review_queue, "{scope:?}");
            tracker.reset_section(&mut draft, &mut providers, Section::QueueViews);
            assert!(!draft.review_queue.enabled, "{scope:?}");
            assert_eq!(
                draft.review_queue.refresh_after_minutes,
                AppConfig::default().review_queue.refresh_after_minutes
            );
            assert!(draft.review_queue.views.is_empty(), "{scope:?}");

            let mut draft = saved.clone();
            tracker.reset_all(&mut draft, &mut providers);
            assert!(!draft.review_queue.enabled, "{scope:?}");
            assert!(draft.review_queue.views.is_empty(), "{scope:?}");
        }
    }

    #[test]
    fn the_renderer_is_tracked_by_the_desktop_app_and_left_alone_by_the_terminal() {
        let mut saved = AppConfig::default();
        saved.ui.renderer = "cpu".to_string();
        assert_eq!(SettingId::Renderer.section(), Section::Appearance);
        assert_eq!(SettingId::Renderer.to_string(), "ui.renderer");

        // The desktop app: the saved choice is a change, an edit is unsaved, and the resets
        // put it back to automatic.
        let tracker = ChangeTracker::new(&saved, &saved);
        let mut draft = saved.clone();
        let mut providers = ProviderSetups::from_config(&draft);
        assert_eq!(
            tracker.state(&draft, &providers, SettingId::Renderer),
            SettingState::Modified
        );
        draft.ui.renderer = "gpu".to_string();
        assert_eq!(
            tracker.state(&draft, &providers, SettingId::Renderer),
            SettingState::Unsaved(Unsaved::Edit)
        );
        assert_eq!(
            tracker.hint(SettingId::Renderer, SettingState::Unsaved(Unsaved::Edit)),
            "Unsaved · was CPU"
        );
        tracker.reset_section(&mut draft, &mut providers, Section::Appearance);
        assert_eq!(draft.ui.renderer(), Renderer::Auto);
        let mut draft = saved.clone();
        tracker.reset_all(&mut draft, &mut providers);
        assert_eq!(draft.ui.renderer(), Renderer::Auto);

        // The terminal app shows no renderer: it neither counts nor resets it.
        assert!(!Scope::Terminal.includes(SettingId::Renderer));
        let tracker = ChangeTracker::with_scope(&saved, &saved, Scope::Terminal);
        let mut draft = saved.clone();
        let changes = tracker.changes(&draft, &providers);
        assert_eq!(changes.state(SettingId::Renderer), SettingState::Default);
        assert_eq!(changes.total(), Counts::default());
        tracker.reset_to_default(&mut draft, &mut providers, SettingId::Renderer);
        tracker.reset_section(&mut draft, &mut providers, Section::Appearance);
        assert_eq!(draft.ui.renderer, "cpu");
        tracker.reset_all(&mut draft, &mut providers);
        assert_eq!(draft.ui.renderer, "cpu");
    }

    #[test]
    fn without_animations_scope_ignores_and_preserves_animations() {
        let mut saved = AppConfig::default();
        saved.ui.theme = "nord".to_string();
        saved.ui.fonts.code.size = 14.0;
        saved.ui.animations.mode = AnimationMode::Off;
        saved.ui.animations.speed_scale = 0.5;
        saved.ui.animations.smooth_scroll = false;
        saved.diff.context_lines = 9;

        let tracker = ChangeTracker::with_scope(&saved, &saved, Scope::Terminal);
        let mut draft = saved.clone();
        let mut providers = ProviderSetups::from_config(&draft);

        // Unseen animation customisations are neither counted nor reported on Appearance.
        let changes = tracker.changes(&draft, &providers);
        assert_eq!(
            changes.counts(Section::Appearance),
            Counts {
                modified: 2,
                unsaved: 0
            }
        );
        assert_eq!(
            changes.total(),
            Counts {
                modified: 3,
                unsaved: 0
            }
        );
        assert!(!changes.has_unsaved());
        assert_eq!(
            changes.state(SettingId::AnimationMode),
            SettingState::Default
        );
        assert_eq!(
            tracker.state(&draft, &providers, SettingId::AnimationSpeed),
            SettingState::Default
        );

        // Single-setting reset/revert leave out-of-scope animation settings untouched.
        tracker.reset_to_default(&mut draft, &mut providers, SettingId::AnimationMode);
        assert_eq!(draft.ui.animations, saved.ui.animations);

        // Resetting Appearance resets theme and fonts but preserves `[ui.animations]` and Diff.
        tracker.reset_section(&mut draft, &mut providers, Section::Appearance);
        assert_eq!(draft.ui.theme, "dark");
        assert_eq!(draft.ui.fonts, FontConfig::default());
        assert_eq!(draft.ui.animations, saved.ui.animations);
        assert_eq!(draft.diff.context_lines, 9);
        let changes = tracker.changes(&draft, &providers);
        assert_eq!(
            changes.counts(Section::Appearance),
            Counts {
                modified: 0,
                unsaved: 2
            }
        );
        assert_eq!(
            changes.total(),
            Counts {
                modified: 1,
                unsaved: 2
            }
        );

        // Resetting all resets visible sections and still preserves `[ui.animations]`.
        tracker.reset_all(&mut draft, &mut providers);
        assert_eq!(draft.ui.animations, saved.ui.animations);
        assert_eq!(
            draft.diff.context_lines,
            AppConfig::default().diff.context_lines
        );
        let mut expected = AppConfig::default();
        expected.ui.animations = saved.ui.animations.clone();
        assert_eq!(draft, expected);
        assert_eq!(
            tracker.changes(&draft, &providers).total(),
            Counts {
                modified: 0,
                unsaved: 3
            }
        );
    }

    #[test]
    fn reset_all_resets_the_review_queue_switches_and_its_views() {
        let mut saved = AppConfig::default();
        saved.ui.theme = "nord".to_string();
        saved.review_queue.enabled = true;
        saved.review_queue.refresh_after_minutes = 15;
        saved.review_queue.views = vec![QueueView {
            name: "Mine".to_string(),
            query: "author:@me".to_string(),
        }];
        saved.review_queue.home_filter = Some("repo:acme/app".into());
        let (tracker, mut draft, mut providers) = opened_on(&saved);
        draft.diff.context_lines = 9;

        tracker.reset_all(&mut draft, &mut providers);

        // A reset leaves a key that no row shows in the file.
        assert_eq!(
            draft.review_queue.home_filter,
            saved.review_queue.home_filter
        );

        // The Settings of both apps show the switch, the interval and the views: the views go back
        // to the built-in ones.
        assert!(!draft.review_queue.enabled);
        assert_eq!(
            draft.review_queue.refresh_after_minutes,
            AppConfig::default().review_queue.refresh_after_minutes
        );
        assert!(draft.review_queue.views.is_empty());
        assert_eq!(
            tracker.state(&draft, &providers, SettingId::ReviewQueueViews),
            SettingState::Unsaved(Unsaved::PendingReset)
        );
        assert_eq!(draft.ui.theme, AppConfig::default().ui.theme);
        assert_eq!(
            draft.diff.context_lines,
            AppConfig::default().diff.context_lines
        );
    }

    #[test]
    fn issue_links_are_two_settings_of_their_section() {
        let (patterns, from_host) = (SettingId::IssueLinkPatterns, SettingId::IssueLinksFromHost);
        for id in [patterns, from_host] {
            assert_eq!(id.section(), Section::Patterns, "{id}");
        }
        let link = crate::autolinks::link("PROJ-", "https://x.example/<num>", false);
        let mut saved = AppConfig::default();
        saved.issue_links.store(&link).unwrap();
        let (tracker, mut draft, mut providers) = opened_on(&saved);
        assert_eq!(
            state_of(&tracker, &draft, &providers, patterns),
            SettingState::Modified
        );
        assert_eq!(tracker.saved_value_label(patterns), "1 pattern");

        draft.issue_links.remove("PROJ-");
        draft.issue_links.from_host = false;
        assert_eq!(
            tracker
                .changes(&draft, &providers)
                .counts(Section::Patterns),
            Counts {
                modified: 0,
                unsaved: 2
            }
        );
        tracker.revert_to_saved(&mut draft, &mut providers, patterns);
        assert_eq!(draft.issue_links.patterns, saved.issue_links.patterns);
        tracker.reset_section(&mut draft, &mut providers, Section::Patterns);
        assert!(draft.issue_links.is_default());
    }

    #[test]
    fn settings_that_could_not_be_read_count_as_no_change_and_no_reset_reads_them() {
        let mut saved = AppConfig::default();
        saved.issue_links.unread = true;
        let (tracker, mut draft, mut providers) = opened_on(&saved);
        let changes = tracker.changes(&draft, &providers);
        assert_eq!(changes.counts(Section::Patterns), Counts::default());
        assert_eq!(changes.total(), Counts::default());
        tracker.reset_section(&mut draft, &mut providers, Section::Patterns);
        assert!(draft.issue_links.unread);
        tracker.reset_all(&mut draft, &mut providers);
        assert!(draft.issue_links.unread);
    }

    #[test]
    fn keys_are_config_paths_and_states_are_searchable_without_color() {
        assert_eq!(SettingId::Theme.to_string(), "ui.theme");
        assert_eq!(SettingId::ContextLines.to_string(), "diff.context_lines");
        assert_eq!(CODE_SIZE.to_string(), "ui.fonts.code.size");
        assert_eq!(
            SettingId::Font(FontRole::Interface, FontField::LineHeight).to_string(),
            "ui.fonts.interface.line_height"
        );
        assert_eq!(GH_HOST.to_string(), "github.host");

        let unsaved = SettingState::Unsaved(Unsaved::Edit);
        assert_ne!(SettingState::Modified.marker(), unsaved.marker());
        assert_eq!(SettingState::Default.marker(), " ");
        assert!(
            SettingState::Modified
                .search_keywords()
                .contains("modified")
        );
        assert!(!SettingState::Modified.search_keywords().contains("unsaved"));
        assert!(unsaved.search_keywords().contains("unsaved"));
        assert!(unsaved.search_keywords().contains("changed"));
        assert!(SettingState::Default.search_keywords().is_empty());
    }

    #[test]
    fn no_key_is_in_what_the_file_says() {
        use crate::config::{AssistantBackend, GitHubBackend};
        let shown = |id, change: &dyn Fn(&mut AppConfig)| {
            let mut config = AppConfig::default();
            change(&mut config);
            value_on_screen(id, &config)
        };
        let some = |text: &str| Some(text.to_string());
        let agent = SettingId::Assistant(AssistantField::AcpCommand);
        assert_eq!(
            shown(agent, &|c| {
                c.assistant.backend = AssistantBackend::Acp;
                c.assistant.acp.command = "my-agent --api-key secret".to_string();
            }),
            some("my-agent")
        );
        assert_eq!(shown(agent, &|_| {}), some("unset"));
        let base = SettingId::Assistant(AssistantField::OpenAiBaseUrl);
        assert_eq!(
            shown(base, &|c| c.assistant.openai.base_url =
                some("https://me:secret@ai.example.com")),
            None
        );
        assert_eq!(
            shown(base, &|c| c.assistant.openai.base_url =
                some("https://ai.example.com/v1")),
            some("https://ai.example.com/v1")
        );
        let key = SettingId::Assistant(AssistantField::OpenAiApiKey);
        assert_eq!(
            shown(key, &|c| c.assistant.openai.api_key_env = some("secret")),
            None
        );
        let token = SettingId::Provider(ProviderKind::GitHub, SetupField::Token);
        assert_eq!(shown(token, &|c| c.github.token_env = some("secret")), None);
        let server = SettingId::Provider(ProviderKind::GitHub, SetupField::McpServer);
        assert_eq!(
            shown(server, &|c| {
                c.github.backend = GitHubBackend::Mcp;
                let run = McpServerConfig::Stdio {
                    command: "/opt/github-mcp".to_string(),
                    args: vec!["--token".to_string(), "secret".to_string()],
                    env: Default::default(),
                };
                c.mcp_servers.insert("github".to_string(), run);
            }),
            some("github-mcp")
        );
        assert_eq!(
            shown(SettingId::ContextLines, &|c| c.diff.context_lines = 12),
            some("12 lines")
        );
    }

    #[test]
    fn was_labels_reuse_the_row_value_formatting() {
        let mut saved = AppConfig::default();
        saved.ui.fonts.code.size = 12.0;
        let (tracker, _, _) = opened_on(&saved);
        assert_eq!(tracker.saved_value_label(CODE_SIZE), "12 pt");
        assert_eq!(
            tracker.saved_value_label(SettingId::ContextLines),
            "3 lines"
        );
        assert_eq!(tracker.saved_value_label(SettingId::SoftWrap), "Off");
        assert_eq!(tracker.saved_value_label(SettingId::EditorCommand), "auto");
        assert_eq!(tracker.saved_value_label(GH_HOST), "unset");
        assert_eq!(
            tracker.hint(CODE_SIZE, SettingState::Unsaved(Unsaved::Edit)),
            "Unsaved · was 12 pt"
        );
        assert_eq!(tracker.hint(CODE_SIZE, SettingState::Modified), "Modified");
        assert_eq!(tracker.hint(CODE_SIZE, SettingState::Default), "");
    }
}
