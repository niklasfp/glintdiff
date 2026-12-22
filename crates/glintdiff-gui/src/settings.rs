//! Interactive Settings modal state and Rune views for `glintdiff-gui`.
//!
//! Styled after native macOS / Terminal Settings:
//! - Left sidebar with live cross-section search (`⌘F` / `/`) and section navigation
//! - Right content pane with grouped inset cards, hairline dividers, and native `rune-kit`
//!   `Switch`, `SegmentedControl`, `Slider`, and `TextInput` controls
//! - Instant live preview with `Esc` rollback and atomic `config.toml` persistence

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use glintdiff_core::assistant_setup::{self, AssistantField};
use glintdiff_core::config::{
    ANIMATION_SPEED_PRESETS, AnimationConfig, AnimationMode, AppConfig, MAX_ANIMATION_SPEED_SCALE,
    MAX_CONTEXT_LINES, MAX_SIDE_BY_SIDE_MIN_COLS, MIN_ANIMATION_SPEED_SCALE, MIN_CONTEXT_LINES,
    MIN_SIDE_BY_SIDE_MIN_COLS, Renderer, SecretStatus, ValidationIssue, blocks_settings_save,
};
use glintdiff_core::diff::DiffOptions;
use glintdiff_core::preview::{PreviewClass, PreviewMode};
use glintdiff_core::provider_setup::{ProviderKind, ProviderSetups, SetupField};
use glintdiff_core::settings_changes::{
    ChangeTracker, EntryChange, Section, SettingId, SettingState, SettingsChanges, Unsaved,
};
use rune::{Color, Cursor, El, Icon, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{Kit, SegmentedControl, Slider, Switch, TextInput};

use crate::AppState;
use crate::assistant_ui::{append_assistant_groups, assistant_haystack, assistant_text_fields};
use crate::theme::{GuiTheme, from_rgb};

pub mod fonts;
pub mod labels;
pub mod patterns;
pub mod trusted;
pub mod views;

/// Focus key for the Settings sidebar search input (`⌘F` / `/`).
pub const SETTINGS_SEARCH_INPUT_KEY: &str = "settings-search-input";

/// Key of the Settings dialog, which has the keyboard when it opens.
pub const SETTINGS_DIALOG_KEY: &str = "settings-dialog";

/// Sidebar sections in the desktop Settings dialog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsSection {
    /// What GlintDiff does rather than how it looks: update checks, the list of recent
    /// repositories and the terminal app's mouse. The section Settings opens at.
    #[default]
    General,
    Appearance,
    Diff,
    /// Comment labels: the built-in ones, read-only, and the custom ones of the draft.
    Comments,
    Editor,
    Providers,
    /// The Review Queue: its switch and refresh interval, Home's Suggested reviews and the
    /// views, which are the built-in ones until the first change.
    QueueViews,
    /// The repository's issue tracker patterns: stored at once, outside the config draft.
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
            Self::Comments => glintdiff_core::comment_label_settings::SECTION_LABEL,
            Self::Editor => "Editor Handoff",
            Self::Providers => "Providers",
            Self::QueueViews => glintdiff_core::review_queue::view_settings::SECTION_LABEL,
            Self::Patterns => glintdiff_core::autolink_settings::SECTION_LABEL,
            Self::Assistant => "Review Assistant",
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            // General draws a vector gear instead (`GEAR`): the text gear is drawn smaller
            // than the other glyphs by every font that has it.
            Self::General => "",
            Self::Appearance => "◐",
            Self::Diff => "⇄",
            Self::Comments => "◆",
            Self::Editor => "✎",
            Self::Providers => "⚡",
            Self::QueueViews => "☰",
            Self::Patterns => "#",
            Self::Assistant => "✧",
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

/// Complete state of the interactive Settings modal in `glintdiff-gui`.
pub struct GuiSettingsState {
    pub open: bool,
    pub section: SettingsSection,
    pub search_query: TextEdit,
    /// "Modified only": hide rows that are still at their default.
    pub modified_only: bool,
    /// Defaults, the saved config and the draft as opened: the fixed sides every row is
    /// compared against.
    pub tracker: ChangeTracker,
    pub draft: AppConfig,
    pub original: AppConfig,
    pub original_theme_spec: String,
    pub original_diff_opts: DiffOptions,
    pub original_inspector_open: bool,
    pub validation_errors: Vec<ValidationIssue>,
    /// Optional explicit save path used by hermetic tests (defaults to the file of
    /// `AppState::config_paths`).
    pub config_path_override: Option<PathBuf>,

    pub editor_command: TextEdit,
    /// Provider connection forms shared with the TUI; written through to `draft` on every edit.
    pub providers: ProviderSetups,
    /// Text input buffers for each provider form field.
    pub provider_edits: BTreeMap<(ProviderKind, SetupField), TextEdit>,

    /// Text fields backing the shared assistant setup form's text and secret-reference rows.
    pub assistant_edits: BTreeMap<AssistantField, TextEdit>,

    /// The comment label being added or edited, and what the last action did. The labels
    /// themselves are `draft.comments.labels`.
    pub labels: glintdiff_core::comment_label_settings::LabelForm,
    /// Text input of the draft label's name.
    pub label_name: TextEdit,

    /// The Review Queue view being added or edited, and what the last action did. The views
    /// themselves are `draft.review_queue.views`.
    pub views: glintdiff_core::review_queue::view_settings::ViewForm,
    /// Text input of the draft view's name.
    pub view_name: TextEdit,
    /// Text input of the draft view's query.
    pub view_query: TextEdit,
    /// Text input of the filter of Home's Suggested reviews (`[review_queue] home_filter`).
    pub home_filter: TextEdit,
}

impl Default for GuiSettingsState {
    fn default() -> Self {
        Self {
            open: false,
            section: SettingsSection::General,
            search_query: TextEdit::default(),
            modified_only: false,
            tracker: ChangeTracker::default(),
            draft: AppConfig::default(),
            original: AppConfig::default(),
            original_theme_spec: "dark".to_string(),
            original_diff_opts: DiffOptions::default(),
            original_inspector_open: false,
            validation_errors: Vec::new(),
            config_path_override: None,
            editor_command: TextEdit::default(),
            providers: ProviderSetups::default(),
            provider_edits: BTreeMap::new(),
            assistant_edits: BTreeMap::new(),
            labels: Default::default(),
            label_name: TextEdit::default(),
            views: Default::default(),
            view_name: TextEdit::default(),
            view_query: TextEdit::default(),
            home_filter: TextEdit::default(),
        }
    }
}

impl GuiSettingsState {
    pub fn sync_text_edits_from_draft(&mut self) {
        self.editor_command = text_edit_from(self.draft.editor.command.as_deref());
        self.home_filter = text_edit_from(Some(&self.draft.review_queue.home_filter));
        self.providers = ProviderSetups::from_config(&self.draft);
        self.provider_edits.clear();
        for kind in ProviderKind::ALL {
            for field in SetupField::TEXT_FIELDS {
                let value = self.providers.get(kind).value(field);
                self.provider_edits
                    .insert((kind, field), text_edit_from(Some(value)));
            }
        }
        for field in assistant_text_fields() {
            let value = assistant_setup::value(&self.draft.assistant, field);
            self.assistant_edits
                .insert(field, text_edit_from(Some(&value)));
        }
    }

    pub fn sync_draft_from_text_edits(&mut self) {
        self.draft.editor.command = non_empty_opt(&self.editor_command.text);
        self.draft.review_queue.home_filter = self.home_filter.text.trim().to_string();
        for ((kind, field), edit) in &self.provider_edits {
            self.providers.get_mut(*kind).set_value(*field, &edit.text);
        }
        self.providers.apply(&mut self.draft);
        for (field, edit) in &self.assistant_edits {
            // Input that is not valid yet (a half-typed number) leaves the draft unchanged.
            let _ = assistant_setup::set_text(&mut self.draft.assistant, *field, &edit.text);
        }
    }

    /// Selects how a provider connects and writes the choice through to the draft.
    pub fn set_provider_method(&mut self, kind: ProviderKind, index: usize) {
        self.sync_draft_from_text_edits();
        let setup = self.providers.get_mut(kind);
        setup.set_method_index(index);
        setup.apply(&mut self.draft);
    }

    /// Shows the draft and the provider forms in the text inputs, keeping the forms as they
    /// are. Use after a reset or revert changed them from outside the inputs.
    pub fn sync_text_edits_from_forms(&mut self) {
        self.editor_command = text_edit_from(self.draft.editor.command.as_deref());
        self.home_filter = text_edit_from(Some(&self.draft.review_queue.home_filter));
        for kind in ProviderKind::ALL {
            for field in SetupField::TEXT_FIELDS {
                let value = self.providers.get(kind).value(field);
                self.provider_edits
                    .insert((kind, field), text_edit_from(Some(value)));
            }
        }
        for field in assistant_text_fields() {
            let value = assistant_setup::value(&self.draft.assistant, field);
            self.assistant_edits
                .insert(field, text_edit_from(Some(&value)));
        }
    }

    /// State of every row of the draft, with per-section and total counts.
    pub fn changes(&self) -> SettingsChanges<'_> {
        self.tracker.changes(&self.draft, &self.providers)
    }

    /// Whether saving would write anything.
    pub fn is_dirty(&self) -> bool {
        self.changes().has_unsaved()
    }

    /// Whether the right pane lists rows from every section instead of one section.
    pub fn is_filtering(&self) -> bool {
        self.modified_only || !self.search_query.text.trim().is_empty()
    }

    pub fn normalized_query(&self) -> String {
        self.search_query.text.trim().to_ascii_lowercase()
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

fn non_empty_opt(s: &str) -> Option<String> {
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub(crate) fn matches_query(query: &str, haystack: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let lower = haystack.to_ascii_lowercase();
    query.split_whitespace().all(|tok| lower.contains(tok))
}

const RECENT_KEYWORDS: &str =
    "workspace window remember recent repositories start page open recent list history privacy";
const QUEUE_KEYWORDS: &str =
    "workspace home start page review queue pull requests waiting needs review github on off";
const QUEUE_REFRESH_KEYWORDS: &str =
    "workspace home start page review queue refresh minutes stale interval github";
const UPDATES_CHECK_KEYWORDS: &str =
    "updates update check manual automatic auto startup network privacy signed release";
const UPDATES_CHANNEL_KEYWORDS: &str =
    "updates update channel stable prerelease alpha beta rc release";

/// The steps of the Review Queue's refresh interval slider, in minutes.
const QUEUE_REFRESH_STEPS: [u32; 11] = [1, 2, 5, 10, 15, 30, 60, 120, 240, 480, 1440];

/// The step of [`QUEUE_REFRESH_STEPS`] nearest to `minutes`.
fn queue_refresh_step(minutes: u32) -> usize {
    QUEUE_REFRESH_STEPS
        .iter()
        .enumerate()
        .min_by_key(|(_, step)| step.abs_diff(minutes))
        .map_or(0, |(index, _)| index)
}

const RENDERER_KEYWORDS: &str = "appearance window renderer rendering draw drawing gpu cpu graphics \
     driver software metal vulkan direct3d virtual machine remote desktop automatic";
/// What the Renderer row says under its title.
pub(crate) const RENDERER_DESCRIPTION: &str = "Takes effect the next time GlintDiff starts.";

const TERMINAL_MOUSE_KEYWORDS: &str =
    "workspace terminal tui mouse click scroll wheel select text capture";
const INSPECTOR_KEYWORDS: &str =
    "appearance ui window side panel inspector drawer default open sidebar ast comments pr jira ai";
const THEME_KEYWORDS: &str = "appearance theme color palette dark light catppuccin tokyo nord gruvbox dracula solarized high contrast colorblind auto";
const EDITOR_KEYWORDS: &str =
    "editor handoff command template visual vi vim nvim code cursor zed {path} {line}";
const ENTRY_KEYWORDS: &str = "config file entries custom theme overrides mcp server";

/// Animation rows in display order, with their search text.
const ANIMATION_ROWS: [(SettingId, &str); 6] = [
    (
        SettingId::AnimationMode,
        "animations motion master mode auto on off reduce reduced accessibility",
    ),
    (
        SettingId::AnimationSpeed,
        "animations motion transition speed scale instant fast normal relaxed slow slider",
    ),
    (
        SettingId::PanelTransitions,
        "animations motion side panel drawer transitions navigator inspector",
    ),
    (
        SettingId::ModalTransitions,
        "animations motion modal popover transitions palette composer theme",
    ),
    (
        SettingId::SmoothScroll,
        "animations motion smooth scroll jump to line glide",
    ),
    (
        SettingId::LandingHighlight,
        "animations motion landing line highlight fade flash",
    ),
];

/// Diff rows in display order, with their search text.
const DIFF_ROWS: [(SettingId, &str); 10] = [
    (
        SettingId::ContextLines,
        "diff navigation default context lines hunk",
    ),
    (
        SettingId::IgnoreWhitespace,
        "diff navigation ignore whitespace indentation -w",
    ),
    (SettingId::SoftWrap, "diff navigation soft wrap lines"),
    (
        SettingId::SideBySideMinCols,
        "diff navigation side by side split min columns threshold unified",
    ),
    (
        SettingId::OverviewRail,
        "diff navigation overview rail minimap scrollbar hunks comments threads find",
    ),
    (
        SettingId::Preview(PreviewClass::Image),
        "diff navigation preview images png jpeg gif webp rendered picture",
    ),
    (
        SettingId::Preview(PreviewClass::Svg),
        "diff navigation preview svg vector rendered picture",
    ),
    (
        SettingId::Preview(PreviewClass::Markdown),
        "diff navigation preview markdown rendered readme docs",
    ),
    (
        SettingId::Preview(PreviewClass::Html),
        "diff navigation preview html htm inert rendered document",
    ),
    (
        SettingId::Preview(PreviewClass::Table),
        "diff navigation preview csv tsv table spreadsheet delimited",
    ),
];

/// The switch of each preview default: its row index in [`DIFF_ROWS`], element key, title and
/// description.
const PREVIEW_ROWS: [(usize, PreviewClass, &str, &str, &str); 5] = [
    (
        5,
        PreviewClass::Image,
        "settings-preview-image",
        "Open images as a preview",
        "Show PNG, JPEG, GIF, WebP, BMP and ICO files as pictures instead of a binary placeholder",
    ),
    (
        6,
        PreviewClass::Svg,
        "settings-preview-svg",
        "Open SVG as a preview",
        "Show SVG files drawn instead of as source",
    ),
    (
        7,
        PreviewClass::Markdown,
        "settings-preview-markdown",
        "Open Markdown as a preview",
        "Show Markdown files rendered instead of as source (a diff always opens as text)",
    ),
    (
        8,
        PreviewClass::Html,
        "settings-preview-html",
        "Open HTML as a preview",
        "Show HTML files as inert text documents with no fetches or scripts (a diff always opens as text)",
    ),
    (
        9,
        PreviewClass::Table,
        "settings-preview-table",
        "Open CSV and TSV as a preview",
        "Show CSV and TSV files as tables instead of as source (a diff always opens as text)",
    ),
];

/// What changed in the draft, computed once per frame and handed to every section renderer so
/// rows, sidebar badges, the header summary and the Save button all read the same numbers.
pub(crate) struct Marks<'a> {
    changes: &'a SettingsChanges<'a>,
    tracker: &'a ChangeTracker,
    modified_only: bool,
    system_dark: bool,
}

impl Marks<'_> {
    fn state(&self, id: SettingId) -> SettingState {
        self.changes.state(id)
    }

    /// Whether a setting's row passes the text search and the "Modified only" filter. A changed
    /// row is also found by its state: `modified`, `changed`, `unsaved`.
    pub(crate) fn shows(&self, id: SettingId, query: &str, haystack: &str) -> bool {
        let state = self.state(id);
        if self.modified_only && state.is_default() {
            return false;
        }
        matches_query(query, haystack)
            || (!state.is_default()
                && matches_query(query, &format!("{haystack} {}", state.search_keywords())))
    }

    /// Whether a row that is not a setting (a preview, a note) passes the filters.
    pub(crate) fn shows_extra(&self, query: &str, haystack: &str) -> bool {
        !self.modified_only && matches_query(query, haystack)
    }

    fn shows_entry(&self, entry: &EntryChange<'_>, query: &str) -> bool {
        matches_query(
            query,
            &format!(
                "{ENTRY_KEYWORDS} {} {}",
                entry.label(),
                entry.state.search_keywords()
            ),
        )
    }

    /// Marks a changed row: a bar at its leading edge, a line saying what changed (so color is
    /// never the only signal), and controls to undo it. Rows at their default are returned as
    /// they are, so an untouched dialog looks exactly as it did.
    pub(crate) fn wrap(
        &self,
        id: SettingId,
        key: &str,
        theme: &GuiTheme,
        kit: &Kit,
        inner: El,
    ) -> El {
        self.wrap_at(id, key, theme, kit, inner, false)
    }

    /// [`Marks::wrap`] with the change line above the row instead of below it, for rows tall
    /// enough that a line below could be scrolled out of view.
    fn wrap_at(
        &self,
        id: SettingId,
        key: &str,
        theme: &GuiTheme,
        kit: &Kit,
        inner: El,
        strip_first: bool,
    ) -> El {
        let state = self.state(id);
        if state.is_default() {
            return inner;
        }
        let system_dark = self.system_dark;
        let mut strip = change_strip(key, state, &self.tracker.hint(id, state), theme, kit);
        if state.is_unsaved() {
            strip = strip.child(small_btn(
                format!("{key}-revert"),
                "↶ Revert",
                theme,
                kit,
                move |st| st.revert_setting(id, system_dark),
            ));
        }
        if state != SettingState::Unsaved(Unsaved::PendingReset) {
            strip = strip.child(small_btn(
                format!("{key}-reset"),
                "↺ Reset",
                theme,
                kit,
                move |st| st.reset_setting(id, system_dark),
            ));
        }
        if strip_first {
            marked(key, state, theme, strip.pt(9.0).pb(0.0), inner)
        } else {
            marked(key, state, theme, inner, strip)
        }
    }

    /// Rows for config table entries that have no editor in this dialog, so that every count
    /// has a row behind it.
    fn entry_rows(&self, section: Section, query: &str, theme: &GuiTheme, kit: &Kit) -> Vec<El> {
        let system_dark = self.system_dark;
        self.changes
            .entries(section)
            .filter(|entry| self.shows_entry(entry, query))
            .map(|entry| {
                let key = format!(
                    "settings-entry-{}-{}",
                    entry.table.noun().to_ascii_lowercase().replace(' ', "-"),
                    entry.name
                );
                let (table, state) = (entry.table, entry.state);
                let mut strip = change_strip(&key, state, entry.hint(), theme, kit);
                if state.is_unsaved() {
                    let name = entry.name.to_string();
                    strip = strip.child(small_btn(
                        format!("{key}-revert"),
                        "↶ Revert",
                        theme,
                        kit,
                        move |st| st.revert_settings_entry(table, &name, system_dark),
                    ));
                }
                if state != SettingState::Unsaved(Unsaved::PendingReset) {
                    let name = entry.name.to_string();
                    strip = strip.child(small_btn(
                        format!("{key}-reset"),
                        "Remove",
                        theme,
                        kit,
                        move |st| st.reset_settings_entry(table, &name, system_dark),
                    ));
                }
                let title = row()
                    .key(key.clone())
                    .w_full()
                    .px(14.0)
                    .pt(11.0)
                    .pb(4.0)
                    .child(
                        text(entry.label())
                            .truncate()
                            .font(theme.ui_semibold(kit))
                            .color(theme.ink),
                    );
                marked(&key, state, theme, title, strip)
            })
            .collect()
    }
}

/// General's mark in the sidebar: a gear of eight teeth with its hub cut out, 15 units square
/// like the title bar's icons. A vector body, so it is tinted like the glyphs beside it and as
/// large as they are at every interface font size.
static GEAR: Icon = Icon {
    name: "glintdiff-settings-general",
    view: 15.0,
    body: concat!(
        r#"<path fill="currentColor" fill-rule="evenodd" d="M12.57 5.95 L14.37 6.16 L14.37 8.84 "#,
        r#"L12.57 9.05 L12.18 9.99 L13.30 11.41 L11.41 13.30 L9.99 12.18 L9.05 12.57 L8.84 14.37 "#,
        r#"L6.16 14.37 L5.95 12.57 L5.01 12.18 L3.59 13.30 L1.70 11.41 L2.82 9.99 L2.43 9.05 "#,
        r#"L0.63 8.84 L0.63 6.16 L2.43 5.95 L2.82 5.01 L1.70 3.59 L3.59 1.70 L5.01 2.82 L5.95 2.43 "#,
        r#"L6.16 0.63 L8.84 0.63 L9.05 2.43 L9.99 2.82 L11.41 1.70 L13.30 3.59 L12.18 5.01Z "#,
        r#"M9.80 7.5A2.3 2.3 0 1 0 5.20 7.5A2.3 2.3 0 1 0 9.80 7.5Z"/>"#
    ),
};

/// The mark in front of a section's name in the sidebar: its glyph, or General's gear.
fn section_mark(sec: SettingsSection, theme: &GuiTheme, kit: &Kit, color: Color) -> El {
    if sec == SettingsSection::General {
        icon(&GEAR, theme.fonts.small.size)
            .color(color)
            .a11y_hidden()
    } else {
        text(sec.glyph()).font(theme.small(kit)).color(color)
    }
}

/// Color of a change marker; the marker glyph and text carry the state on their own.
fn state_color(theme: &GuiTheme, state: SettingState) -> Color {
    match state {
        SettingState::Default => theme.muted,
        SettingState::Modified => theme.accent,
        SettingState::Unsaved(_) => theme.warn,
    }
}

/// The line under a changed row: marker glyph and what changed, then room for its controls.
fn change_strip(key: &str, state: SettingState, hint: &str, theme: &GuiTheme, kit: &Kit) -> El {
    row()
        .key(format!("{key}-state"))
        .w_full()
        .px(14.0)
        .pb(9.0)
        .gap(8.0)
        .center_y()
        .child(
            text(format!("{} {hint}", state.marker()))
                .key(format!("{key}-state-text"))
                .grow(1.0)
                .truncate()
                .font(theme.small(kit))
                .color(state_color(theme, state)),
        )
}

/// A changed row with its leading bar: `first` above `second`, one the row and one its
/// change strip.
fn marked(key: &str, state: SettingState, theme: &GuiTheme, first: El, second: El) -> El {
    col()
        .key(format!("{key}-marked"))
        .w_full()
        .child(
            el().key(format!("{key}-bar"))
                .pin(Some(0.0), Some(0.0), None, Some(0.0))
                .w(3.0)
                .fill(state_color(theme, state)),
        )
        .child(first)
        .child(second)
}

/// Number of rows of a section that pass the active search and "Modified only" filter.
fn section_match_count(
    s: &AppState,
    marks: &Marks<'_>,
    sec: SettingsSection,
    query: &str,
) -> usize {
    if !s.settings.is_filtering() {
        return 0;
    }
    let entries = marks
        .changes
        .entries(sec.changes_section())
        .filter(|entry| marks.shows_entry(entry, query))
        .count();
    let count = |rows: &[(SettingId, &str)]| {
        rows.iter()
            .filter(|(id, haystack)| marks.shows(*id, query, haystack))
            .count()
    };
    entries
        + match sec {
            SettingsSection::General => count(&[
                (SettingId::UpdatesCheck, UPDATES_CHECK_KEYWORDS),
                (SettingId::UpdatesChannel, UPDATES_CHANNEL_KEYWORDS),
                (SettingId::RememberRecent, RECENT_KEYWORDS),
                (SettingId::TerminalMouse, TERMINAL_MOUSE_KEYWORDS),
            ]),
            SettingsSection::Appearance => {
                count(&[
                    (SettingId::InspectorOpen, INSPECTOR_KEYWORDS),
                    (SettingId::Renderer, RENDERER_KEYWORDS),
                    (SettingId::Theme, THEME_KEYWORDS),
                ]) + fonts::match_count(marks, query)
                    + count(&ANIMATION_ROWS)
            }
            SettingsSection::Diff => count(&DIFF_ROWS),
            SettingsSection::Comments => labels::match_count(s, marks, query),
            SettingsSection::Editor => count(&[(SettingId::EditorCommand, EDITOR_KEYWORDS)]),
            SettingsSection::Providers => ProviderKind::ALL
                .into_iter()
                .map(|kind| {
                    let haystack = provider_haystack(s, kind);
                    s.settings
                        .providers
                        .get(kind)
                        .visible_fields()
                        .into_iter()
                        .filter(|field| {
                            marks.shows(SettingId::Provider(kind, *field), query, &haystack)
                        })
                        .count()
                })
                .sum(),
            SettingsSection::QueueViews => {
                count(&[
                    (SettingId::ReviewQueueEnabled, QUEUE_KEYWORDS),
                    (SettingId::ReviewQueueRefresh, QUEUE_REFRESH_KEYWORDS),
                ]) + views::match_count(s, marks, query)
            }
            SettingsSection::Patterns => patterns::match_count(s, marks, query),
            SettingsSection::Assistant => {
                assistant_setup::visible_fields(&s.settings.draft.assistant)
                    .into_iter()
                    .filter(|field| {
                        marks.shows(
                            SettingId::Assistant(*field),
                            query,
                            &assistant_haystack(*field),
                        )
                    })
                    .count()
                    + trusted::match_count(s, marks, query)
            }
        }
}

/// Mounts the interactive Settings modal overlay when `s.settings.open` is true.
pub fn mount_settings_modal(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    system_dark: bool,
    system_reduced_motion: bool,
    overlays: &mut Vec<El>,
) {
    if !s.settings.open {
        return;
    }

    let query = s.settings.normalized_query();
    let changes = s.settings.changes();
    let marks = Marks {
        changes: &changes,
        tracker: &s.settings.tracker,
        modified_only: s.settings.modified_only,
        system_dark,
    };

    let scrim = crate::dialog_ui::scrim("settings-scrim", theme);

    let sidebar = render_sidebar(s, theme, kit, &query, &marks);
    let content = render_right_pane(
        s,
        theme,
        kit,
        system_dark,
        system_reduced_motion,
        &query,
        &marks,
    );
    let footer = render_footer(s, theme, kit, system_dark, &marks);

    let dialog = col()
        .key(SETTINGS_DIALOG_KEY)
        .role("dialog")
        .label("GlintDiff Settings")
        // The keyboard goes to the dialog, not to the search field that comes first in it,
        // so the keys stay the dialog's until a field is chosen.
        .on_mount(|_: &mut AppState, tx: &mut Tx| tx.focus(SETTINGS_DIALOG_KEY, false))
        .w(900.0)
        .h(620.0)
        .radius(12.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .clip_rounded(12.0)
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(sidebar)
                .child(content),
        )
        .child(footer);

    let layer = col()
        .key("settings-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .child(crate::dialog_ui::modal(
            dialog,
            SETTINGS_DIALOG_KEY,
            AppState::cancel_settings,
        ));

    overlays.push(scrim);
    overlays.push(layer);
}

fn render_sidebar(s: &AppState, theme: &GuiTheme, kit: &Kit, query: &str, marks: &Marks<'_>) -> El {
    let filtering = s.settings.is_filtering();
    let modified_only = s.settings.modified_only;
    let filter_toggle = row()
        .key("settings-modified-only")
        .w_full()
        .px(8.0)
        .py(4.0)
        .gap(6.0)
        .radius(5.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .fill(if modified_only {
            theme.selected_bg
        } else {
            theme.bg
        })
        .border(
            1.0,
            if modified_only {
                theme.accent
            } else {
                theme.border_subtle
            },
        )
        .on_press(|st: &mut AppState| {
            st.settings.modified_only = !st.settings.modified_only;
        })
        .child(
            text(if modified_only { "✓" } else { "○" })
                .font(theme.small(kit))
                .color(if modified_only {
                    theme.accent
                } else {
                    theme.muted
                }),
        )
        .child(
            text("Modified only")
                .font(theme.small(kit))
                .color(if modified_only {
                    theme.accent
                } else {
                    theme.ink_secondary
                }),
        );

    let search_input = TextInput::new(&s.settings.search_query)
        .label("Search settings")
        .placeholder("Search settings…")
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.settings.search_query)
        .build(kit)
        .key(SETTINGS_SEARCH_INPUT_KEY);

    let mut search_row = row()
        .w_full()
        .gap(4.0)
        .center_y()
        // The first `Esc` clears a typed search from the focused field.
        .on_key_preview(|st: &mut AppState, e: &KeyEvent, _: &mut Tx| {
            crate::settings_search_key(st, e)
        })
        .child(col().grow(1.0).min_w(0.0).child(search_input));

    if !query.is_empty() {
        search_row = search_row.child(
            row()
                .key("settings-search-clear")
                .px(6.0)
                .py(4.0)
                .radius(5.0)
                .cursor(Cursor::Pointer)
                .fill(theme.bg)
                .border(1.0, theme.border_subtle)
                .on_press(|st: &mut AppState| {
                    st.settings.search_query = TextEdit::default();
                })
                .child(text("×").font(theme.small(kit)).color(theme.muted)),
        );
    }

    let mut nav = col()
        .key("settings-sidebar")
        .w(232.0)
        .h_full()
        .padding(12.0)
        .gap(6.0)
        .fill(theme.bar)
        .border_sides([0.0, 1.0, 0.0, 0.0], theme.border)
        .child(
            row()
                .w_full()
                .px(4.0)
                .pb(2.0)
                .center_y()
                .child(
                    text("Settings")
                        .font(theme.ui_semibold(kit))
                        .color(theme.ink),
                )
                .child(el().grow(1.0))
                .child(text("⌘,").font(theme.small(kit)).color(theme.muted)),
        )
        .child(search_row)
        .child(filter_toggle)
        .child(el().h(4.0));

    for sec in SettingsSection::ALL {
        let active = !filtering && s.settings.section == sec;
        let matches = section_match_count(s, marks, sec, query);
        let dimmed = filtering && matches == 0;
        let counts = marks.changes.counts(sec.changes_section());

        let mut item = row()
            .key(sec.key_id())
            .w_full()
            .px(10.0)
            .py(7.0)
            .gap(8.0)
            .radius(7.0)
            .center_y()
            .cursor(Cursor::Pointer)
            .fill(if active {
                theme.selected_bg
            } else {
                Color::TRANSPARENT
            })
            .border(
                1.0,
                if active {
                    theme.accent.alpha(0.6)
                } else {
                    Color::TRANSPARENT
                },
            )
            .on_press(move |st: &mut AppState| {
                st.settings.search_query = TextEdit::default();
                st.settings.modified_only = false;
                st.settings.section = sec;
                // Another process may have changed the patterns since they were read.
                if sec == SettingsSection::Patterns {
                    st.reload_patterns();
                }
                // Or the trusted worktrees.
                if sec == SettingsSection::Assistant {
                    st.refresh_trusted();
                }
            })
            .child(section_mark(
                sec,
                theme,
                kit,
                if active {
                    theme.accent
                } else if dimmed {
                    theme.muted.alpha(0.45)
                } else {
                    theme.ink_secondary
                },
            ))
            .child(
                text(sec.label())
                    .grow(1.0)
                    .truncate()
                    .font(if active {
                        theme.ui_semibold(kit)
                    } else {
                        theme.ui(kit)
                    })
                    .color(if active {
                        theme.accent
                    } else if dimmed {
                        theme.muted.alpha(0.45)
                    } else {
                        theme.ink
                    }),
            );

        let badge = |n: usize| {
            row()
                .px(6.0)
                .py(1.0)
                .radius(8.0)
                .fill(theme.selected_bg)
                .child(
                    text(n.to_string())
                        .key(format!("{}-badge", sec.key_id()))
                        .font(theme.small(kit))
                        .color(theme.accent),
                )
        };
        if filtering {
            if matches > 0 {
                item = item.child(badge(matches));
            }
        } else {
            // Saved customisations as a badge, unsaved changes as a separate marked count.
            if counts.modified > 0 {
                item = item.child(badge(counts.modified).key(format!("{}-modified", sec.key_id())));
            }
            if counts.unsaved > 0 {
                item = item.child(
                    text(format!(
                        "{}{}",
                        SettingState::Unsaved(Unsaved::Edit).marker(),
                        counts.unsaved
                    ))
                    .key(format!("{}-unsaved", sec.key_id()))
                    .font(theme.small(kit))
                    .color(theme.warn),
                );
            }
        }

        nav = nav.child(item);
    }

    nav
}

fn render_right_pane(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    system_dark: bool,
    system_reduced_motion: bool,
    query: &str,
    marks: &Marks<'_>,
) -> El {
    let filtering = s.settings.is_filtering();
    let total_matches: usize = SettingsSection::ALL
        .iter()
        .map(|&sec| section_match_count(s, marks, sec, query))
        .sum();

    let heading_title = if !filtering {
        s.settings.section.label().to_string()
    } else if query.is_empty() {
        format!("Modified Settings ({total_matches})")
    } else {
        format!("Search Results ({total_matches})")
    };

    let header = row()
        .w_full()
        .px(22.0)
        .py(13.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(
            text(heading_title)
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(el().grow(1.0))
        .child(
            text(marks.changes.summary())
                .key("settings-summary")
                .font(theme.small(kit))
                .color(if marks.changes.has_unsaved() {
                    theme.warn
                } else {
                    theme.muted
                }),
        );

    let mut body = col()
        .key("settings-section-body")
        .w_full()
        .px(22.0)
        .py(18.0)
        .gap(18.0);

    if !filtering {
        body = match s.settings.section {
            SettingsSection::General => append_general_groups(s, theme, kit, "", marks, body),
            SettingsSection::Appearance => append_appearance_groups(
                s,
                theme,
                kit,
                system_dark,
                system_reduced_motion,
                "",
                marks,
                body,
            ),
            SettingsSection::Diff => {
                append_diff_groups(s, theme, kit, system_dark, "", marks, body)
            }
            SettingsSection::Comments => {
                labels::append_labels_groups(s, theme, kit, "", marks, body)
            }
            SettingsSection::Editor => append_editor_groups(s, theme, kit, "", marks, body),
            SettingsSection::Providers => append_providers_groups(s, theme, kit, "", marks, body),
            SettingsSection::QueueViews => {
                views::append_views_groups(s, theme, kit, "", marks, body)
            }
            SettingsSection::Patterns => {
                patterns::append_patterns_groups(s, theme, kit, "", marks, body)
            }
            SettingsSection::Assistant => append_assistant_groups(s, theme, kit, "", marks, body),
        };
    } else if total_matches == 0 {
        let (title, advice) = if query.is_empty() {
            (
                "No modified settings".to_string(),
                "Every setting is at its default. Turn off \"Modified only\" to see them all.",
            )
        } else {
            (
                format!(
                    "No settings match \"{}\"",
                    s.settings.search_query.text.trim()
                ),
                "Try searching for theme, font, motion, speed, whitespace, context, editor, label, github, jira, mcp, pattern, or modified.",
            )
        };
        body = body.child(
            col()
                .key("settings-search-empty")
                .w_full()
                .padding(28.0)
                .gap(10.0)
                .center()
                .radius(10.0)
                .fill(theme.panel)
                .border(1.0, theme.border_subtle)
                .child(text(title).font(theme.ui_semibold(kit)).color(theme.ink))
                .child(text(advice).font(theme.small(kit)).color(theme.muted))
                .child(small_btn(
                    "settings-clear-search-empty",
                    "Clear Filters",
                    theme,
                    kit,
                    |st| {
                        st.settings.search_query = TextEdit::default();
                        st.settings.modified_only = false;
                    },
                )),
        );
    } else {
        body = append_general_groups(s, theme, kit, query, marks, body);
        body = append_appearance_groups(
            s,
            theme,
            kit,
            system_dark,
            system_reduced_motion,
            query,
            marks,
            body,
        );
        body = append_diff_groups(s, theme, kit, system_dark, query, marks, body);
        body = labels::append_labels_groups(s, theme, kit, query, marks, body);
        body = append_editor_groups(s, theme, kit, query, marks, body);
        body = append_providers_groups(s, theme, kit, query, marks, body);
        body = views::append_views_groups(s, theme, kit, query, marks, body);
        body = patterns::append_patterns_groups(s, theme, kit, query, marks, body);
        body = append_assistant_groups(s, theme, kit, query, marks, body);
    }

    col().grow(1.0).min_w(0.0).h_full().child(header).child(
        kit.scroll_bar(
            col()
                .key("settings-content-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(body),
        ),
    )
}

fn append_subsection(
    mut body: El,
    has_prior: &mut bool,
    key: &'static str,
    title: &'static str,
    groups: Vec<El>,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    if groups.is_empty() {
        return body;
    }
    if *has_prior {
        body = body.child(el().w_full().h(1.0).mt(4.0).fill(theme.border_subtle));
    }
    body = body.child(
        text(title)
            .key(key)
            .px(2.0)
            .font(theme.ui_semibold(kit))
            .color(theme.ink),
    );
    for group in groups {
        body = body.child(group);
    }
    *has_prior = true;
    body
}

/// Appends General: the update checks, then the rest of what the app does rather than how it
/// looks. No subsection heading: the section is short enough to read as one.
fn append_general_groups(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    query: &str,
    marks: &Marks<'_>,
    mut body: El,
) -> El {
    let show_recent = marks.shows(SettingId::RememberRecent, query, RECENT_KEYWORDS);
    let show_mouse = marks.shows(SettingId::TerminalMouse, query, TERMINAL_MOUSE_KEYWORDS);
    let show_updates_check = marks.shows(SettingId::UpdatesCheck, query, UPDATES_CHECK_KEYWORDS);
    let show_updates_channel =
        marks.shows(SettingId::UpdatesChannel, query, UPDATES_CHANNEL_KEYWORDS);

    let mut updates_rows = Vec::new();
    if show_updates_check {
        let current = s.settings.draft.updates.check;
        let selected = match current {
            glintdiff_core::config::UpdateCheckMode::Manual => 0,
            glintdiff_core::config::UpdateCheckMode::Auto => 1,
        };
        let seg = SegmentedControl::new(&["Manual", "Automatic"], Some(selected))
            .label("Update checks")
            .fit()
            .on_pick(|st: &mut AppState, idx, _tx: &mut Tx| {
                st.settings.draft.updates.check = if idx == 1 {
                    glintdiff_core::config::UpdateCheckMode::Auto
                } else {
                    glintdiff_core::config::UpdateCheckMode::Manual
                };
            })
            .build(kit)
            .key("settings-updates-check-choice");
        updates_rows.push(marks.wrap(
            SettingId::UpdatesCheck,
            "settings-updates-check",
            theme,
            kit,
            setting_row(
                "settings-updates-check",
                "Update checks",
                glintdiff_core::updates::privacy_note(current),
                seg,
                theme,
                kit,
            ),
        ));
    }
    if show_updates_channel {
        let current = s.settings.draft.updates.channel;
        let selected = match current {
            glintdiff_core::config::UpdateChannel::Stable => 0,
            glintdiff_core::config::UpdateChannel::Prerelease => 1,
        };
        let seg = SegmentedControl::new(&["Stable", "Prerelease"], Some(selected))
            .label("Release channel")
            .fit()
            .on_pick(|st: &mut AppState, idx, _tx: &mut Tx| {
                st.settings.draft.updates.channel = if idx == 1 {
                    glintdiff_core::config::UpdateChannel::Prerelease
                } else {
                    glintdiff_core::config::UpdateChannel::Stable
                };
            })
            .build(kit)
            .key("settings-updates-channel-choice");
        updates_rows.push(marks.wrap(
            SettingId::UpdatesChannel,
            "settings-updates-channel",
            theme,
            kit,
            setting_row(
                "settings-updates-channel",
                "Release channel",
                "Follow stable releases only, or include alpha/beta/rc prereleases",
                seg,
                theme,
                kit,
            ),
        ));
    }
    if show_updates_check || show_updates_channel {
        let action_btn = match &s.updates.status {
            glintdiff_core::updates::UpdateStatus::ReadyToRestart { .. } => row()
                .key("settings-updates-restart-btn")
                .role("button")
                .label("Restart to update")
                .px(10.0)
                .py(4.0)
                .radius(6.0)
                .fill(theme.accent)
                .cursor(Cursor::Pointer)
                .on_press(|st: &mut AppState, _: &mut Tx| st.restart_to_update())
                .child(
                    text("Restart to update")
                        .font(theme.ui_semibold(kit))
                        .color(theme.on_accent),
                ),
            glintdiff_core::updates::UpdateStatus::Available(up) => {
                let url = up.release_url.clone();
                row()
                    .gap(8.0)
                    .center_y()
                    .child(check_updates_button("Check again", theme, kit))
                    .child(
                        row()
                            .key("settings-updates-open-btn")
                            .role("link")
                            .label("Open release page")
                            .px(10.0)
                            .py(4.0)
                            .radius(6.0)
                            .fill(theme.accent)
                            .cursor(Cursor::Pointer)
                            .on_press(move |_st: &mut AppState, tx: &mut Tx| {
                                let _ = tx.open_url(&url);
                            })
                            .child(
                                text("Open release ↗")
                                    .font(theme.ui_semibold(kit))
                                    .color(theme.on_accent),
                            ),
                    )
            }
            status if status.is_busy() => row()
                .key("settings-updates-busy-btn")
                .px(10.0)
                .py(4.0)
                .radius(6.0)
                .fill(theme.panel)
                .border(1.0, theme.border_subtle)
                .child(text("Checking…").font(theme.small(kit)).color(theme.muted)),
            _ => check_updates_button("Check for updates", theme, kit),
        };
        updates_rows.push(setting_row(
            "settings-updates-now",
            "Check for updates",
            &s.updates.status.status_line(),
            action_btn,
            theme,
            kit,
        ));
    }
    if !updates_rows.is_empty() {
        body = body.child(settings_group("Updates", updates_rows, theme, kit));
    }

    let mut workspace_rows = Vec::new();
    if show_recent {
        let sw = Switch::new(s.settings.draft.ui.remember_recent_repositories)
            .label("Remember recent repositories")
            .hide_label()
            .on_toggle(|st: &mut AppState| {
                st.settings.draft.ui.remember_recent_repositories =
                    !st.settings.draft.ui.remember_recent_repositories;
            })
            .build(kit);
        workspace_rows.push(marks.wrap(
            SettingId::RememberRecent,
            "settings-toggle-recent",
            theme,
            kit,
            setting_row(
                "settings-toggle-recent",
                "Remember recent repositories",
                "Show on the start page and Open Recent; turning off deletes the list",
                sw,
                theme,
                kit,
            ),
        ));
    }
    if show_mouse {
        let sw = Switch::new(s.settings.draft.ui.terminal_mouse)
            .label("Mouse in the terminal app")
            .hide_label()
            .on_toggle(|st: &mut AppState| {
                st.settings.draft.ui.terminal_mouse = !st.settings.draft.ui.terminal_mouse;
            })
            .build(kit);
        workspace_rows.push(marks.wrap(
            SettingId::TerminalMouse,
            "settings-toggle-terminal-mouse",
            theme,
            kit,
            setting_row(
                "settings-toggle-terminal-mouse",
                "Mouse in the terminal app",
                "Click and scroll in glintdiff in a terminal; off leaves the mouse to the terminal",
                sw,
                theme,
                kit,
            ),
        ));
    }
    if !workspace_rows.is_empty() {
        body = body.child(settings_group("Workspace", workspace_rows, theme, kit));
    }
    body
}

/// The Review Queue's switch and refresh interval: the first group of its section.
pub(crate) fn review_queue_group(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    query: &str,
    marks: &Marks<'_>,
) -> Option<El> {
    let show_queue = marks.shows(SettingId::ReviewQueueEnabled, query, QUEUE_KEYWORDS);
    let show_queue_refresh =
        marks.shows(SettingId::ReviewQueueRefresh, query, QUEUE_REFRESH_KEYWORDS);

    let mut queue_rows = Vec::new();
    if show_queue {
        let sw = Switch::new(s.settings.draft.review_queue.enabled)
            .label("Review Queue on Home")
            .hide_label()
            .on_toggle(|st: &mut AppState| {
                st.settings.draft.review_queue.enabled = !st.settings.draft.review_queue.enabled;
            })
            .build(kit);
        queue_rows.push(marks.wrap(
            SettingId::ReviewQueueEnabled,
            "settings-toggle-review-queue",
            theme,
            kit,
            setting_row(
                "settings-toggle-review-queue",
                "Review Queue on Home",
                "Ask GitHub for the pull requests that involve you; turning off deletes the \
                 saved list",
                sw,
                theme,
                kit,
            ),
        ));
    }
    if show_queue_refresh {
        let minutes = s.settings.draft.review_queue.refresh_after_minutes;
        let slider = Slider::new(
            "settings-review-queue-refresh-slider",
            queue_refresh_step(minutes) as f32,
        )
        .label("Refresh the queue after")
        .hide_label()
        .range(0.0..=(QUEUE_REFRESH_STEPS.len() - 1) as f32)
        .step(1.0)
        .width(150.0)
        .on_change(|st: &mut AppState, val, _dragging| {
            let at = (val.round().max(0.0) as usize).min(QUEUE_REFRESH_STEPS.len() - 1);
            st.settings.draft.review_queue.refresh_after_minutes = QUEUE_REFRESH_STEPS[at];
        })
        .build(kit);
        queue_rows.push(
            marks.wrap(
                SettingId::ReviewQueueRefresh,
                "settings-review-queue-refresh",
                theme,
                kit,
                setting_row(
                    "settings-review-queue-refresh",
                    "Refresh the queue after",
                    "Opening Home asks again once the list is this old; r on Home always asks",
                    row().gap(10.0).center_y().child(slider).child(
                        text(format!("{minutes} min"))
                            .font(theme.mono(kit))
                            .color(theme.ink),
                    ),
                    theme,
                    kit,
                ),
            ),
        );
    }
    (!queue_rows.is_empty()).then(|| settings_group("Review Queue", queue_rows, theme, kit))
}

#[allow(clippy::too_many_arguments)]
fn append_appearance_groups(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    system_dark: bool,
    system_reduced_motion: bool,
    query: &str,
    marks: &Marks<'_>,
    mut body: El,
) -> El {
    let show_inspector = marks.shows(SettingId::InspectorOpen, query, INSPECTOR_KEYWORDS);
    let show_renderer = marks.shows(SettingId::Renderer, query, RENDERER_KEYWORDS);
    let show_themes = marks.shows(SettingId::Theme, query, THEME_KEYWORDS);

    let mut theme_window_groups = Vec::new();
    let mut window_rows = Vec::new();
    if show_inspector {
        let sw = Switch::new(s.settings.draft.ui.inspector_open)
            .label("Open side panel by default")
            .hide_label()
            .on_toggle(move |st: &mut AppState| {
                st.settings.draft.ui.inspector_open = !st.settings.draft.ui.inspector_open;
                st.apply_settings_live_preview(system_dark);
            })
            .build(kit);
        window_rows.push(marks.wrap(
            SettingId::InspectorOpen,
            "settings-toggle-inspector",
            theme,
            kit,
            setting_row(
                "settings-toggle-inspector",
                "Open side panel by default",
                "Show the panel with Comments, AST Symbols, PR & Jira and AI on launch",
                sw,
                theme,
                kit,
            ),
        ));
    }
    if !window_rows.is_empty() {
        theme_window_groups.push(settings_group("Window", window_rows, theme, kit));
    }
    if show_renderer {
        let row = marks.wrap(
            SettingId::Renderer,
            "settings-renderer",
            theme,
            kit,
            renderer_row(s, theme, kit),
        );
        theme_window_groups.push(settings_group("Drawing", vec![row], theme, kit));
    }

    if show_themes {
        let entries = s.theme_picker_entries(system_dark);
        let mut grid_rows = col().w_full().padding(10.0).gap(6.0);
        for chunk in entries.chunks(2) {
            let mut r = row().w_full().gap(8.0);
            for entry in chunk {
                let is_active = s.settings.draft.ui.theme.eq_ignore_ascii_case(&entry.spec);
                let spec_click = entry.spec.clone();
                let p = &entry.preview_theme;
                let dot = |c: Color| {
                    el().w(10.0)
                        .h(10.0)
                        .radius(5.0)
                        .fill(c)
                        .border(1.0, theme.border_subtle)
                };
                r = r.child(
                    row()
                        .key(format!("settings-theme-{}", entry.spec))
                        .grow(1.0)
                        .min_w(0.0)
                        .px(10.0)
                        .py(8.0)
                        .gap(8.0)
                        .radius(7.0)
                        .center_y()
                        .cursor(Cursor::Pointer)
                        .fill(if is_active {
                            theme.selected_bg
                        } else {
                            theme.bg
                        })
                        .border(
                            1.0,
                            if is_active {
                                theme.accent
                            } else {
                                theme.border_subtle
                            },
                        )
                        .on_press(move |st: &mut AppState| {
                            st.settings.draft.ui.theme = spec_click.clone();
                            st.apply_settings_live_preview(system_dark);
                        })
                        .child(
                            row()
                                .gap(2.5)
                                .center_y()
                                .child(dot(from_rgb(p.chrome.bg)))
                                .child(dot(from_rgb(p.chrome.accent)))
                                .child(dot(from_rgb(p.diff.add_sign)))
                                .child(dot(from_rgb(p.diff.del_sign))),
                        )
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .child(
                                    text(entry.label.clone())
                                        .truncate()
                                        .font(theme.ui_semibold(kit))
                                        .color(theme.ink),
                                )
                                .child(
                                    text(entry.subtitle.clone())
                                        .truncate()
                                        .font(theme.small(kit))
                                        .color(theme.muted),
                                ),
                        )
                        .child(
                            text(if is_active { "✓" } else { "" })
                                .font(theme.ui_semibold(kit))
                                .color(theme.accent),
                        ),
                );
            }
            if chunk.len() == 1 {
                r = r.child(el().grow(1.0));
            }
            grid_rows = grid_rows.child(r);
        }

        theme_window_groups.push(
            col()
                .w_full()
                .gap(6.0)
                .child(
                    text("Color Theme")
                        .px(4.0)
                        .font(theme.section_heading(kit))
                        .color(theme.muted),
                )
                .child(
                    col()
                        .w_full()
                        .radius(10.0)
                        .fill(theme.panel)
                        .border(1.0, theme.border_subtle)
                        .clip_rounded(10.0)
                        .child(marks.wrap_at(
                            SettingId::Theme,
                            "settings-theme",
                            theme,
                            kit,
                            grid_rows,
                            true,
                        )),
                ),
        );
    }

    let entries = marks.entry_rows(Section::Appearance, query, theme, kit);
    if !entries.is_empty() {
        theme_window_groups.push(settings_group("Config File Entries", entries, theme, kit));
    }

    let mut has_prior = false;
    body = append_subsection(
        body,
        &mut has_prior,
        "settings-subsection-theme-window",
        "Theme & Window",
        theme_window_groups,
        theme,
        kit,
    );

    let font_groups = fonts::font_groups(s, theme, kit, system_dark, query, marks);
    body = append_subsection(
        body,
        &mut has_prior,
        "settings-subsection-fonts",
        "Fonts",
        font_groups,
        theme,
        kit,
    );

    let anim_groups = animations_groups(s, theme, kit, system_reduced_motion, query, marks);
    body = append_subsection(
        body,
        &mut has_prior,
        "settings-subsection-animations",
        "Animations & Motion",
        anim_groups,
        theme,
        kit,
    );

    body
}

/// The notes under the Renderer row, each with whether it is a problem: a value of
/// `[ui] renderer` this version does not know, and what comes before the setting in this run
/// when the switch or Rune's variable does.
pub(crate) fn renderer_notes(s: &AppState) -> Vec<(String, bool)> {
    let mut notes = Vec::new();
    let written = s.settings.draft.ui.renderer.trim();
    if Renderer::parse(written).is_none() {
        notes.push((
            format!(
                "config.toml has renderer = \"{written}\", which is not one of these: the window \
             draws as with Automatic."
            ),
            true,
        ));
    }
    if let Some(note) = s
        .renderer
        .as_ref()
        .and_then(|choice| choice.override_note())
    {
        notes.push((note, false));
    }
    notes
}

fn renderer_row(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let chosen = Renderer::parse(&s.settings.draft.ui.renderer);
    let labels: Vec<&str> = Renderer::ALL.iter().map(|r| r.label()).collect();
    let seg = SegmentedControl::new(
        &labels,
        chosen.and_then(|c| Renderer::ALL.iter().position(|r| *r == c)),
    )
    .label("Renderer")
    .fit()
    .on_pick(|st: &mut AppState, idx, _tx: &mut Tx| {
        if let Some(renderer) = Renderer::ALL.get(idx) {
            st.settings.draft.ui.renderer = renderer.key().to_string();
            st.revalidate_settings();
        }
    })
    .build(kit)
    .key("settings-renderer-choice");
    let row = setting_row(
        "settings-renderer",
        "Renderer",
        RENDERER_DESCRIPTION,
        seg,
        theme,
        kit,
    );
    let notes = renderer_notes(s);
    if notes.is_empty() {
        return row;
    }
    let mut column = col().w_full().child(row);
    for (index, (note, problem)) in notes.into_iter().enumerate() {
        column = column.child(
            text(note)
                .key(format!("settings-renderer-note-{index}"))
                .wrap()
                .w_full()
                .px(14.0)
                .pb(10.0)
                .font(theme.small(kit))
                .color(if problem {
                    theme.warn
                } else {
                    theme.ink_secondary
                }),
        );
    }
    column
}

fn animations_groups(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    system_reduced_motion: bool,
    query: &str,
    marks: &Marks<'_>,
) -> Vec<El> {
    let system_dark = marks.system_dark;
    let anim = &s.settings.draft.ui.animations;
    let shows = |index: usize| {
        let (id, haystack) = ANIMATION_ROWS[index];
        marks.shows(id, query, haystack)
    };
    let effective_reduced = anim.is_reduced_motion(system_reduced_motion);
    let effective_scale = anim.effective_speed_scale(system_reduced_motion);

    let mut groups = Vec::new();
    let show_mode = shows(0);
    let show_speed = shows(1);

    if show_mode || show_speed {
        let mut motion_rows = Vec::new();
        if show_mode {
            let mode_idx = match anim.mode {
                AnimationMode::Auto => 0,
                AnimationMode::On => 1,
                AnimationMode::Off => 2,
            };
            let seg = SegmentedControl::new(&["Auto (OS)", "On", "Off"], Some(mode_idx))
                .label("Master animation mode")
                .fit()
                .on_pick(move |st: &mut AppState, idx, _tx: &mut Tx| {
                    st.settings.draft.ui.animations.mode = match idx {
                        0 => AnimationMode::Auto,
                        1 => AnimationMode::On,
                        _ => AnimationMode::Off,
                    };
                    st.apply_settings_live_preview(system_dark);
                })
                .build(kit);

            let status_desc = if effective_reduced {
                format!(
                    "OS Reduce Motion: {} · Effective: Reduced (instant)",
                    if system_reduced_motion { "On" } else { "Off" }
                )
            } else {
                format!(
                    "OS Reduce Motion: {} · Effective: Active @ {:.1}×",
                    if system_reduced_motion { "On" } else { "Off" },
                    effective_scale
                )
            };

            motion_rows.push(marks.wrap(
                SettingId::AnimationMode,
                "settings-anim-mode",
                theme,
                kit,
                setting_row(
                    "settings-anim-mode",
                    "Animation mode",
                    &status_desc,
                    seg,
                    theme,
                    kit,
                ),
            ));
        }

        if show_speed {
            let cur_speed = anim.clamped_speed_scale().min(2.0);
            let slider = Slider::new("settings-speed-slider", cur_speed)
                .label("Transition speed")
                .hide_label()
                .range(MIN_ANIMATION_SPEED_SCALE..=2.0)
                .step(0.1)
                .width(160.0)
                .on_change(move |st: &mut AppState, val, _dragging| {
                    let rounded = (val * 10.0).round() / 10.0;
                    st.settings.draft.ui.animations.speed_scale =
                        rounded.clamp(MIN_ANIMATION_SPEED_SCALE, MAX_ANIMATION_SPEED_SCALE);
                    st.apply_settings_live_preview(system_dark);
                })
                .build(kit);

            let mut presets = row().gap(4.0).center_y();
            for &(label, val) in ANIMATION_SPEED_PRESETS {
                let active = (anim.clamped_speed_scale() - val).abs() < 0.05;
                presets = presets.child(
                    row()
                        .key(format!("settings-speed-{label}"))
                        .px(7.0)
                        .py(2.0)
                        .radius(5.0)
                        .cursor(Cursor::Pointer)
                        .fill(if active { theme.selected_bg } else { theme.bg })
                        .border(
                            1.0,
                            if active {
                                theme.accent
                            } else {
                                theme.border_subtle
                            },
                        )
                        .on_press(move |st: &mut AppState| {
                            st.settings.draft.ui.animations.speed_scale = val;
                            st.apply_settings_live_preview(system_dark);
                        })
                        .child(text(label).font(theme.small(kit)).color(if active {
                            theme.accent
                        } else {
                            theme.muted
                        })),
                );
            }

            let speed_ctrl = col()
                .items_end()
                .gap(6.0)
                .child(
                    row().gap(10.0).center_y().child(slider).child(
                        text(format!(
                            "{:.1}× {}",
                            anim.clamped_speed_scale(),
                            AnimationConfig::speed_preset_label(anim.clamped_speed_scale())
                        ))
                        .font(theme.mono(kit))
                        .color(theme.ink),
                    ),
                )
                .child(presets);

            motion_rows.push(marks.wrap(
                SettingId::AnimationSpeed,
                "settings-anim-speed",
                theme,
                kit,
                setting_row(
                    "settings-anim-speed",
                    "Transition speed",
                    "Scales Rune spring durations and modal/panel transitions",
                    speed_ctrl,
                    theme,
                    kit,
                ),
            ));
        }

        groups.push(settings_group("Motion", motion_rows, theme, kit));
    }

    let mut effect_rows = Vec::new();
    if shows(2) {
        effect_rows.push(marks.wrap(
            SettingId::PanelTransitions,
            "settings-anim-panels",
            theme,
            kit,
            switch_row(
                "settings-anim-panels",
                "Panel transitions",
                "Animate file navigator and side panel open/close",
                anim.panel_transitions,
                theme,
                kit,
                move |st| {
                    st.settings.draft.ui.animations.panel_transitions =
                        !st.settings.draft.ui.animations.panel_transitions;
                    st.apply_settings_live_preview(system_dark);
                },
            ),
        ));
    }
    if shows(3) {
        effect_rows.push(marks.wrap(
            SettingId::ModalTransitions,
            "settings-anim-modals",
            theme,
            kit,
            switch_row(
                "settings-anim-modals",
                "Modal & popover transitions",
                "Animate command palette, theme picker, and comment composer",
                anim.modal_transitions,
                theme,
                kit,
                move |st| {
                    st.settings.draft.ui.animations.modal_transitions =
                        !st.settings.draft.ui.animations.modal_transitions;
                    st.apply_settings_live_preview(system_dark);
                },
            ),
        ));
    }
    if shows(4) {
        effect_rows.push(marks.wrap(
            SettingId::SmoothScroll,
            "settings-anim-scroll",
            theme,
            kit,
            switch_row(
                "settings-anim-scroll",
                "Smooth scroll & jump-to-line glide",
                "Wheel glide and scroll-into-view on symbol navigation",
                anim.smooth_scroll,
                theme,
                kit,
                move |st| {
                    st.settings.draft.ui.animations.smooth_scroll =
                        !st.settings.draft.ui.animations.smooth_scroll;
                    st.apply_settings_live_preview(system_dark);
                },
            ),
        ));
    }
    if shows(5) {
        effect_rows.push(marks.wrap(
            SettingId::LandingHighlight,
            "settings-anim-landing",
            theme,
            kit,
            switch_row(
                "settings-anim-landing",
                "Landing-line highlight fade",
                "Subtle highlight flash on target line after code jumps",
                anim.landing_highlight,
                theme,
                kit,
                move |st| {
                    st.settings.draft.ui.animations.landing_highlight =
                        !st.settings.draft.ui.animations.landing_highlight;
                    st.apply_settings_live_preview(system_dark);
                },
            ),
        ));
    }
    if !effect_rows.is_empty() {
        groups.push(settings_group("Granular Effects", effect_rows, theme, kit));
    }

    groups
}

fn append_diff_groups(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    system_dark: bool,
    query: &str,
    marks: &Marks<'_>,
    mut body: El,
) -> El {
    let diff = &s.settings.draft.diff;
    let mut rows = Vec::new();
    let shows = |index: usize| {
        let (id, haystack) = DIFF_ROWS[index];
        marks.shows(id, query, haystack)
    };

    if shows(0) {
        let slider = Slider::new("settings-context-slider", diff.context_lines as f32)
            .range(MIN_CONTEXT_LINES as f32..=MAX_CONTEXT_LINES as f32)
            .step(1.0)
            .width(150.0)
            .on_change(move |st: &mut AppState, val, _dragging| {
                st.settings.draft.diff.context_lines =
                    (val.round() as usize).clamp(MIN_CONTEXT_LINES, MAX_CONTEXT_LINES);
                st.apply_settings_live_preview(system_dark);
            })
            .build(kit);

        rows.push(
            marks.wrap(
                SettingId::ContextLines,
                "settings-context-lines",
                theme,
                kit,
                setting_row(
                    "settings-context-lines",
                    "Default context lines",
                    "Unchanged lines shown around each hunk (0–50)",
                    row().gap(10.0).center_y().child(slider).child(
                        text(format!("{} lines", diff.context_lines))
                            .font(theme.mono(kit))
                            .color(theme.ink),
                    ),
                    theme,
                    kit,
                ),
            ),
        );
    }

    if shows(1) {
        rows.push(marks.wrap(
            SettingId::IgnoreWhitespace,
            "settings-diff-ws",
            theme,
            kit,
            switch_row(
                "settings-diff-ws",
                "Ignore whitespace by default",
                "Hide indentation-only changes when computing hunks",
                diff.ignore_whitespace,
                theme,
                kit,
                move |st| {
                    st.settings.draft.diff.ignore_whitespace =
                        !st.settings.draft.diff.ignore_whitespace;
                    st.apply_settings_live_preview(system_dark);
                },
            ),
        ));
    }

    if shows(2) {
        rows.push(marks.wrap(
            SettingId::SoftWrap,
            "settings-diff-wrap",
            theme,
            kit,
            switch_row(
                "settings-diff-wrap",
                "Soft wrap by default",
                "Wrap long diff lines instead of horizontal clipping",
                diff.soft_wrap,
                theme,
                kit,
                move |st| {
                    st.settings.draft.diff.soft_wrap = !st.settings.draft.diff.soft_wrap;
                    st.apply_settings_live_preview(system_dark);
                },
            ),
        ));
    }

    if shows(3) {
        let slider = Slider::new("settings-sbs-slider", diff.side_by_side_min_cols as f32)
            .range(MIN_SIDE_BY_SIDE_MIN_COLS as f32..=MAX_SIDE_BY_SIDE_MIN_COLS as f32)
            .step(10.0)
            .width(150.0)
            .on_change(move |st: &mut AppState, val, _dragging| {
                st.settings.draft.diff.side_by_side_min_cols = (val.round() as u16)
                    .clamp(MIN_SIDE_BY_SIDE_MIN_COLS, MAX_SIDE_BY_SIDE_MIN_COLS);
                st.apply_settings_live_preview(system_dark);
            })
            .build(kit);

        rows.push(
            marks.wrap(
                SettingId::SideBySideMinCols,
                "settings-sbs-cols",
                theme,
                kit,
                setting_row(
                    "settings-sbs-cols",
                    "Side-by-side column threshold",
                    "Minimum TUI columns before auto-collapsing to Unified (60–400)",
                    row().gap(10.0).center_y().child(slider).child(
                        text(format!("{} cols", diff.side_by_side_min_cols))
                            .font(theme.mono(kit))
                            .color(theme.ink),
                    ),
                    theme,
                    kit,
                ),
            ),
        );
    }

    if shows(4) {
        rows.push(marks.wrap(
            SettingId::OverviewRail,
            "settings-diff-overview-rail",
            theme,
            kit,
            switch_row(
                "settings-diff-overview-rail",
                "Overview rail",
                "Show hunks, comments, GitHub threads, and find matches on a rail beside the diff",
                diff.overview_rail,
                theme,
                kit,
                move |st| {
                    st.settings.draft.diff.overview_rail = !st.settings.draft.diff.overview_rail;
                    st.apply_settings_live_preview(system_dark);
                },
            ),
        ));
    }

    for (index, class, key, title, description) in PREVIEW_ROWS {
        if shows(index) {
            rows.push(marks.wrap(
                SettingId::Preview(class),
                key,
                theme,
                kit,
                switch_row(
                    key,
                    title,
                    description,
                    diff.preview.mode(class) == PreviewMode::Preview,
                    theme,
                    kit,
                    move |st| {
                        let preview = &mut st.settings.draft.diff.preview;
                        preview.set_mode(class, preview.mode(class).toggle());
                        st.apply_settings_live_preview(system_dark);
                    },
                ),
            ));
        }
    }

    if !rows.is_empty() {
        body = body.child(settings_group("Diff & Navigation", rows, theme, kit));
    }

    body
}

fn append_editor_groups(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    query: &str,
    marks: &Marks<'_>,
    mut body: El,
) -> El {
    if !marks.shows(SettingId::EditorCommand, query, EDITOR_KEYWORDS) {
        return body;
    }

    let editor_input = TextInput::new(&s.settings.editor_command)
        .label("Editor command template")
        .placeholder("code --goto {path}:{line}  (blank = $VISUAL / $EDITOR)")
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.settings.editor_command)
        .on_change(|st: &mut AppState, _| {
            st.settings.sync_draft_from_text_edits();
            st.revalidate_settings();
        })
        .build(kit);

    let (cmd, args) = s
        .settings
        .draft
        .gui_editor_command(Path::new("src/main.rs"), 42);
    let resolved_preview = if args.is_empty() {
        cmd
    } else {
        format!("{cmd} {}", args.join(" "))
    };

    let rows = vec![
        marks.wrap(SettingId::EditorCommand, "settings-editor-command", theme, kit, col()
            .key("settings-editor-command")
            .w_full()
            .px(14.0)
            .py(12.0)
            .gap(6.0)
            .child(
                text("Command template")
                    .font(theme.ui_semibold(kit))
                    .color(theme.ink),
            )
            .child(
                text("Supports {path} and {line}. Falls back to $VISUAL → $EDITOR → GUI editor in $PATH → OS default.")
                    .font(theme.small(kit))
                    .color(theme.muted),
            )
            .child(editor_input)),
        col()
            .w_full()
            .px(14.0)
            .py(11.0)
            .gap(4.0)
            .child(
                text("Resolved preview (src/main.rs:42)")
                    .font(theme.small(kit))
                    .color(theme.muted),
            )
            .child(
                text(resolved_preview)
                    .font(theme.mono(kit))
                    .color(theme.good),
            ),
    ];

    body = body.child(settings_group("Editor Handoff", rows, theme, kit));
    body
}

fn append_providers_groups(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    query: &str,
    marks: &Marks<'_>,
    mut body: El,
) -> El {
    for kind in ProviderKind::ALL {
        let haystack = provider_haystack(s, kind);
        let setup = s.settings.providers.get(kind);
        let shows =
            |field: SetupField| marks.shows(SettingId::Provider(kind, field), query, &haystack);
        if !setup.visible_fields().into_iter().any(shows) {
            continue;
        }
        let id = kind.key();

        let labels: Vec<&str> = kind.methods().iter().map(|m| m.short_label()).collect();
        let method_seg = SegmentedControl::new(&labels, Some(setup.method_index()))
            .label(format!("{} connection", kind.title()))
            .fit()
            .on_pick(move |st: &mut AppState, i, _tx: &mut Tx| {
                st.settings.set_provider_method(kind, i);
                st.revalidate_settings();
            })
            .build(kit);

        let mut rows = Vec::new();
        if shows(SetupField::Method) {
            let key = format!("settings-{id}-method");
            rows.push(marks.wrap(
                SettingId::Provider(kind, SetupField::Method),
                &key,
                theme,
                kit,
                setting_row(
                    key.clone(),
                    "Connect using",
                    setup.method.label(),
                    method_seg,
                    theme,
                    kit,
                ),
            ));
        }

        let mut note = col()
            .key(format!("settings-{id}-help"))
            .w_full()
            .px(14.0)
            .py(9.0)
            .gap(3.0)
            .child(text(setup.help()).font(theme.small(kit)).color(theme.muted));
        if let Some(problem) = setup.problem() {
            note = note.child(
                text(problem)
                    .key(format!("settings-{id}-problem"))
                    .font(theme.small(kit))
                    .color(theme.crit),
            );
        }
        if marks.shows_extra(query, &haystack) {
            rows.push(note);
        }

        let empty = TextEdit::default();
        for field in setup.visible_fields() {
            if field == SetupField::Method || !shows(field) {
                continue;
            }
            let info = setup.field_info(field);
            let edit = s
                .settings
                .provider_edits
                .get(&(kind, field))
                .unwrap_or(&empty);
            let input = TextInput::new(edit)
                .label(format!("{} {}", kind.title(), info.label))
                .placeholder(info.placeholder)
                .width(Some(280.0))
                .on_edit(move |st: &mut AppState| {
                    st.settings.provider_edits.entry((kind, field)).or_default()
                })
                .on_change(|st: &mut AppState, _| {
                    st.settings.sync_draft_from_text_edits();
                    st.revalidate_settings();
                })
                .build(kit);
            let control = if field.is_secret() {
                row()
                    .gap(8.0)
                    .center_y()
                    .child(secret_badge(setup.secret_status(field), theme, kit))
                    .child(input)
            } else {
                input
            };
            let key = format!("settings-{id}-{}", field.key());
            rows.push(marks.wrap(
                SettingId::Provider(kind, field),
                &key,
                theme,
                kit,
                setting_row(key.clone(), info.label, info.hint, control, theme, kit),
            ));
        }

        body = body.child(settings_group(
            &format!("{} — {}", kind.title(), kind.purpose()),
            rows,
            theme,
            kit,
        ));
    }

    let entries = marks.entry_rows(Section::Providers, query, theme, kit);
    if !entries.is_empty() {
        body = body.child(settings_group("Config File Entries", entries, theme, kit));
    }

    body
}

/// Search text for a provider group: its name, purpose, and every method and visible field.
fn provider_haystack(s: &AppState, kind: ProviderKind) -> String {
    let setup = s.settings.providers.get(kind);
    let mut hay = format!(
        "providers {} {} connection connect mcp token env keychain",
        kind.title(),
        kind.purpose()
    );
    for method in kind.methods() {
        hay.push(' ');
        hay.push_str(method.label());
    }
    for field in setup.visible_fields() {
        let info = setup.field_info(field);
        hay.push(' ');
        hay.push_str(info.label);
        hay.push(' ');
        hay.push_str(info.hint);
    }
    hay
}

fn render_footer(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    system_dark: bool,
    marks: &Marks<'_>,
) -> El {
    let first_error = s
        .settings
        .validation_errors
        .iter()
        .find(|issue| blocks_settings_save(issue));
    let has_errors = first_error.is_some();
    let unsaved = marks.changes.total().unsaved;
    // Save reads as inactive when there is nothing to write or the draft is invalid.
    let inactive = has_errors || unsaved == 0;
    let section = s.settings.section;
    let left_text = if let Some(err) = first_error {
        format!("✗ {}: {}", err.field, err.message)
    } else {
        match &s.settings.config_path_override {
            Some(path) => path.display().to_string(),
            None => s.config_paths.file_label(),
        }
    };

    let mut footer = row()
        .key("settings-footer")
        .w_full()
        .px(16.0)
        .py(10.0)
        .gap(8.0)
        .center_y()
        .fill(theme.bar)
        .border_sides([1.0, 0.0, 0.0, 0.0], theme.border)
        .child(
            text(left_text)
                .key("settings-footer-text")
                .truncate()
                .grow(1.0)
                .font(theme.small(kit))
                .color(if has_errors { theme.crit } else { theme.muted }),
        );
    // A section outside the draft has nothing to reset.
    if !s.settings.is_filtering() && section.changes_section().tracks_changes() {
        footer = footer.child(small_btn(
            "settings-reset-section-btn",
            "Reset Section",
            theme,
            kit,
            move |st| st.reset_settings_section(section, system_dark),
        ));
    }

    footer
        .child(small_btn(
            "settings-reset-btn",
            "Reset to Defaults",
            theme,
            kit,
            move |st| st.reset_settings_to_defaults(system_dark),
        ))
        .child(small_btn(
            "settings-cancel-btn",
            "Cancel",
            theme,
            kit,
            |st| st.cancel_settings(),
        ))
        .child(
            row()
                .key("settings-save-btn")
                .px(14.0)
                .py(5.0)
                .radius(6.0)
                .cursor(Cursor::Pointer)
                .fill(if inactive { theme.panel } else { theme.accent })
                .border(1.0, if inactive { theme.border } else { theme.accent })
                .on_press(move |st: &mut AppState| {
                    let _ = st.save_settings(system_dark);
                })
                .child(
                    text(if unsaved > 0 {
                        format!("Save ({unsaved})")
                    } else {
                        "Save".to_string()
                    })
                    .key("settings-save-label")
                    .font(theme.ui_semibold(kit))
                    .color(if inactive {
                        theme.muted
                    } else {
                        theme.on_accent
                    }),
                ),
        )
}

/// Renders a macOS / Terminal-Settings grouped inset card with hairline dividers.
pub(crate) fn settings_group(title: &str, rows: Vec<El>, theme: &GuiTheme, kit: &Kit) -> El {
    let mut card = col()
        .w_full()
        .radius(10.0)
        .fill(theme.panel)
        .border(1.0, theme.border_subtle)
        .clip_rounded(10.0);

    for (idx, r) in rows.into_iter().enumerate() {
        if idx > 0 {
            card = card.child(el().w_full().h(1.0).fill(theme.border_subtle.alpha(0.7)));
        }
        card = card.child(r);
    }

    col()
        .w_full()
        .gap(6.0)
        .child(
            text(title)
                .px(4.0)
                .font(theme.section_heading(kit))
                .color(theme.muted),
        )
        .child(card)
}

pub(crate) fn setting_row(
    key: impl Into<String>,
    title: &str,
    description: &str,
    control: El,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    row()
        .key(key.into())
        .w_full()
        .px(14.0)
        .py(11.0)
        .gap(16.0)
        .center_y()
        .justify_between()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(text(title).font(theme.ui_semibold(kit)).color(theme.ink))
                .child(row_description(description, theme, kit)),
        )
        .child(control)
}

/// A setting whose control is too wide to sit beside its title: the title and description on
/// one line each, the control underneath across the row. The control reaches a little further
/// out than the text, so the segments inside its groove line up with the title.
pub(crate) fn setting_row_stacked(
    key: impl Into<String>,
    title: &str,
    description: &str,
    control: El,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    col()
        .key(key.into())
        .w_full()
        .py(11.0)
        .gap(8.0)
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .px(14.0)
                .gap(2.0)
                .child(text(title).font(theme.ui_semibold(kit)).color(theme.ink))
                .child(row_description(description, theme, kit)),
        )
        .child(row().w_full().px(8.0).child(control))
}

/// A row's description line, wrapped so long sentences never run into the row's control.
fn row_description(description: &str, theme: &GuiTheme, kit: &Kit) -> El {
    text(description)
        .wrap()
        .font(theme.small(kit))
        .color(theme.muted)
}

fn switch_row<F>(
    key: &'static str,
    title: &str,
    description: &str,
    checked: bool,
    theme: &GuiTheme,
    kit: &Kit,
    on_toggle: F,
) -> El
where
    F: Fn(&mut AppState) + 'static,
{
    let sw = Switch::new(checked)
        .label(title)
        .hide_label()
        .on_toggle(on_toggle)
        .build(kit);
    setting_row(key, title, description, sw, theme, kit)
}

pub(crate) fn secret_badge(status: SecretStatus, theme: &GuiTheme, kit: &Kit) -> El {
    let color = match status {
        SecretStatus::Resolved => theme.good,
        SecretStatus::Invalid => theme.crit,
        SecretStatus::Unset | SecretStatus::Missing => theme.muted,
    };
    text(status.badge()).font(theme.small(kit)).color(color)
}

fn small_btn<F>(key: impl Into<String>, label: &str, theme: &GuiTheme, kit: &Kit, on_press: F) -> El
where
    F: Fn(&mut AppState) + 'static,
{
    row()
        .key(key.into())
        .px(10.0)
        .py(5.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .fill(theme.panel)
        .border(1.0, theme.border_subtle)
        .on_press(on_press)
        .child(
            text(label)
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        )
}

/// The button of the Updates rows that looks for a release.
fn check_updates_button(label: &'static str, theme: &GuiTheme, kit: &Kit) -> El {
    row()
        .key("settings-updates-check-btn")
        .role("button")
        .label(label)
        .px(10.0)
        .py(4.0)
        .radius(6.0)
        .fill(theme.panel)
        .border(1.0, theme.border_subtle)
        .cursor(Cursor::Pointer)
        .on_press(|st: &mut AppState, _: &mut Tx| st.check_for_updates())
        .child(text(label).font(theme.small(kit)).color(theme.ink))
}
