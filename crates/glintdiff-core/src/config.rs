//! User configuration model (`config.toml` in the configuration directory, which
//! [`crate::config_paths`] resolves per platform).
//!
//! Secrets (tokens, API keys) are referenced by environment variable name or OS keychain key
//! and are never persisted inside `.git/glintdiff.db`.

use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::comment_labels::LabelSet;
use crate::config_paths::ConfigPaths;
use crate::error::{CoreError, Result};
use crate::preview::PreviewDefaults;
use crate::review_queue::query::ViewQuery;
use crate::review_queue::{QueueView, builtin_views};
use crate::theme::ThemeOverride;

/// Default threshold in terminal columns above which side-by-side diff is enabled.
pub const DEFAULT_SIDE_BY_SIDE_MIN_COLS: u16 = 120;

/// Minimum allowed diff context lines.
pub const MIN_CONTEXT_LINES: usize = 0;

/// Maximum allowed diff context lines.
pub const MAX_CONTEXT_LINES: usize = 50;

/// Minimum allowed side-by-side column threshold.
pub const MIN_SIDE_BY_SIDE_MIN_COLS: u16 = 60;

/// Maximum allowed side-by-side column threshold.
pub const MAX_SIDE_BY_SIDE_MIN_COLS: u16 = 400;

/// Minimum allowed animation transition speed multiplier (`0.0` = instant).
pub const MIN_ANIMATION_SPEED_SCALE: f32 = 0.0;

/// Maximum allowed animation transition speed multiplier.
pub const MAX_ANIMATION_SPEED_SCALE: f32 = 3.0;

/// Minimum / maximum / default interface font size in points (`[ui.fonts.interface] size`).
pub const MIN_INTERFACE_FONT_SIZE: f32 = 9.0;
pub const MAX_INTERFACE_FONT_SIZE: f32 = 24.0;
pub const DEFAULT_INTERFACE_FONT_SIZE: f32 = 12.5;

/// Minimum / maximum / default interface line height multiplier (`[ui.fonts.interface] line_height`).
pub const MIN_INTERFACE_LINE_HEIGHT: f32 = 1.0;
pub const MAX_INTERFACE_LINE_HEIGHT: f32 = 2.0;
pub const DEFAULT_INTERFACE_LINE_HEIGHT: f32 = 1.36;

/// Minimum / maximum / default code font size in points (`[ui.fonts.code] size`).
pub const MIN_CODE_FONT_SIZE: f32 = 8.0;
pub const MAX_CODE_FONT_SIZE: f32 = 32.0;
pub const DEFAULT_CODE_FONT_SIZE: f32 = 12.0;

/// Minimum / maximum / default code line height multiplier (`[ui.fonts.code] line_height`).
pub const MIN_CODE_LINE_HEIGHT: f32 = 1.0;
pub const MAX_CODE_LINE_HEIGHT: f32 = 2.5;
pub const DEFAULT_CODE_LINE_HEIGHT: f32 = 1.42;

/// Minimum / maximum / default letter spacing in points for both font roles.
pub const MIN_FONT_LETTER_SPACING: f32 = -1.0;
pub const MAX_FONT_LETTER_SPACING: f32 = 3.0;
pub const DEFAULT_FONT_LETTER_SPACING: f32 = 0.0;

/// Minimum / maximum / default weight of emphasised code (`[ui.fonts.code] bold_weight`).
pub const MIN_CODE_BOLD_WEIGHT: u16 = 400;
pub const MAX_CODE_BOLD_WEIGHT: u16 = 900;
pub const DEFAULT_CODE_BOLD_WEIGHT: u16 = 650;

/// Longest accepted font family value (a family name or CSS-style list), in characters.
pub const MAX_FONT_FAMILY_CHARS: usize = 200;

/// Named transition speed presets shared across TUI and GUI settings.
pub const ANIMATION_SPEED_PRESETS: &[(&str, f32)] = &[
    ("Instant", 0.0),
    ("Fast", 0.5),
    ("Normal", 1.0),
    ("Relaxed", 1.5),
    ("Slow", 2.0),
];

/// Environment variable naming the config file, in place of `config.toml` in the configuration
/// directory ([`crate::config_paths::ConfigPaths`]).
pub const CONFIG_PATH_ENV: &str = "GLINTDIFF_CONFIG";

/// Default Anthropic Messages API model used by the review assistant.
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-opus-5-5";

/// Default Anthropic API base URL.
pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";

/// Environment variable read for the Anthropic API key when no secret spec is configured.
pub const DEFAULT_ANTHROPIC_API_KEY_ENV: &str = "ANTHROPIC_API_KEY";

/// Default OpenAI-compatible API base URL.
pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";

/// Environment variable read for the OpenAI-compatible API key when no secret spec is configured.
pub const DEFAULT_OPENAI_API_KEY_ENV: &str = "OPENAI_API_KEY";

/// Default output token ceiling per assistant response on the Anthropic backend.
pub const DEFAULT_ASSISTANT_MAX_TOKENS: u32 = 32_000;

/// Minimum allowed output token ceiling per assistant response.
pub const MIN_ASSISTANT_MAX_TOKENS: u32 = 256;

/// Maximum allowed output token ceiling per assistant response.
pub const MAX_ASSISTANT_MAX_TOKENS: u32 = 128_000;

/// Default number of tool-call rounds the assistant may run for one question.
pub const DEFAULT_ASSISTANT_TOOL_ROUNDS: u32 = 16;

/// Maximum allowed number of tool-call rounds per question.
pub const MAX_ASSISTANT_TOOL_ROUNDS: u32 = 64;

/// Default minutes between refreshes of the Review Queue.
pub const DEFAULT_REVIEW_QUEUE_REFRESH_MINUTES: u32 = 5;

/// Minimum allowed minutes between Review Queue refreshes.
pub const MIN_REVIEW_QUEUE_REFRESH_MINUTES: u32 = 1;

/// Maximum allowed minutes between Review Queue refreshes.
pub const MAX_REVIEW_QUEUE_REFRESH_MINUTES: u32 = 1440;

/// Counter for unique sibling temp files during atomic `config.toml` writes.
static ATOMIC_SAVE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Root configuration loaded from `config.toml` ([`crate::config_paths::ConfigPaths::load`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub editor: EditorConfig,
    pub diff: DiffConfig,
    pub ui: UiConfig,
    pub github: GitHubConfig,
    pub atlassian: AtlassianConfig,
    pub assistant: AssistantConfig,
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
    /// Review comments (`[comments]`): the custom labels.
    #[serde(skip_serializing_if = "CommentsConfig::is_empty")]
    pub comments: CommentsConfig,
    /// Review Queue (`[review_queue]`): saved views, opt-in, and the refresh interval.
    #[serde(skip_serializing_if = "ReviewQueueConfig::is_default")]
    pub review_queue: ReviewQueueConfig,
    /// Release update checks (`[updates]`): manual by default, plus release channel.
    #[serde(skip_serializing_if = "UpdatesConfig::is_default")]
    pub updates: UpdatesConfig,
    /// Inline named custom themes (`[themes.<name>]`) extending built-in presets.
    pub themes: BTreeMap<String, ThemeOverride>,
}

/// `[updates] check`: when GlintDiff checks for newer signed releases.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateCheckMode {
    /// Never contact the network until the reviewer explicitly asks to check (default).
    #[default]
    Manual,
    /// Opt-in periodic check for interactive release builds (never in headless, `--mcp`, CI,
    /// or local dev builds).
    Auto,
}

impl UpdateCheckMode {
    pub const ALL: [Self; 2] = [Self::Manual, Self::Auto];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Auto => "auto",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::Auto => "Automatic",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Manual => Self::Auto,
            Self::Auto => Self::Manual,
        }
    }
}

/// `[updates] channel`: which release stream update checks follow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    /// Stable releases only (`vX.Y.Z`, default).
    #[default]
    Stable,
    /// Include prereleases (`vX.Y.Z-alpha.N`, `-beta.N`, `-rc.N`) alongside newer stable releases.
    Prerelease,
}

impl UpdateChannel {
    pub const ALL: [Self; 2] = [Self::Stable, Self::Prerelease];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Prerelease => "prerelease",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Stable => "Stable",
            Self::Prerelease => "Prerelease",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Stable => Self::Prerelease,
            Self::Prerelease => Self::Stable,
        }
    }
}

/// `[updates]`: opt-in release update checks and channel selection.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdatesConfig {
    /// Check cadence (`manual` by default — zero network traffic on startup).
    pub check: UpdateCheckMode,
    /// Release stream (`stable` by default).
    pub channel: UpdateChannel,
}

impl UpdatesConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `[comments]`: the custom comment labels, after the five system labels.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommentsConfig {
    /// `labels = [{ name = "praise", icon = "star", blocking = false }, …]`, kept as written:
    /// an entry is read, and left out with a warning when it cannot be used, by
    /// [`CommentsConfig::label_set`], so one bad entry never stops the settings from loading.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<toml::Value>,
}

impl CommentsConfig {
    /// Whether nothing is configured: the five system labels only.
    pub fn is_empty(&self) -> bool {
        self.labels.is_empty()
    }

    /// The labels of the composer's row, and a warning for each entry that is left out or
    /// changed ([`LabelSet::from_config`]).
    pub fn label_set(&self) -> (LabelSet, Vec<String>) {
        LabelSet::from_config(&self.labels)
    }

    /// The labels of the composer's row, without the warnings.
    pub fn labels(&self) -> LabelSet {
        self.label_set().0
    }
}

/// `[review_queue]`: whether the queue is on, when it refreshes, and the saved views.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewQueueConfig {
    /// The queue is off until the user turns it on.
    pub enabled: bool,
    /// Minutes between refreshes while the queue is on.
    pub refresh_after_minutes: u32,
    /// A setting of earlier versions that means nothing any more. Kept as it is written, of
    /// whatever type, so a file that has it loads as before and a save leaves it there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_suggestions: Option<toml::Value>,
    /// The view the desktop app's Home opens on, by name. Empty, or a name no view has, is the
    /// first view.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub home_view: String,
    /// Kept as it is written and without a meaning, like [`Self::home_suggestions`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_filter: Option<toml::Value>,
    /// `[[review_queue.views]]` entries, in the order the tabs show them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub views: Vec<QueueView>,
}

impl Default for ReviewQueueConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            refresh_after_minutes: DEFAULT_REVIEW_QUEUE_REFRESH_MINUTES,
            home_suggestions: None,
            home_view: String::new(),
            home_filter: None,
            views: Vec::new(),
        }
    }
}

impl ReviewQueueConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The views the tabs show: the configured ones, or the built-ins when none are
    /// configured. A view whose query is flagged by validation is returned too;
    /// [`Self::usable_views`] is the one that skips it.
    pub fn effective_views(&self) -> Vec<QueueView> {
        if self.views.is_empty() {
            builtin_views()
        } else {
            self.views.clone()
        }
    }

    /// The effective views that parse and have a source, each with its parsed query. When none
    /// of them is usable, the built-ins are returned instead.
    pub fn usable_views(&self) -> Vec<(QueueView, ViewQuery)> {
        let views = parse_usable_views(self.effective_views());
        if views.is_empty() {
            parse_usable_views(builtin_views())
        } else {
            views
        }
    }
}

impl ReviewQueueConfig {
    /// The place among [`Self::usable_views`] of the view Home opens on: the usable view named
    /// [`Self::home_view`], else the first.
    pub fn home_view_index(&self, usable: &[(QueueView, ViewQuery)]) -> usize {
        let name = self.home_view.trim();
        if name.is_empty() {
            return 0;
        }
        usable
            .iter()
            .position(|(view, _)| view.name.trim() == name)
            .unwrap_or(0)
    }
}

fn parse_usable_views(views: Vec<QueueView>) -> Vec<(QueueView, ViewQuery)> {
    views
        .into_iter()
        .filter_map(|view| {
            let query = ViewQuery::parse(&view.query).ok()?;
            query.source().ok()?;
            Some((view, query))
        })
        .collect()
}

/// Whether a validation problem in `field` belongs to `[review_queue]`.
fn is_review_queue_field(field: &str) -> bool {
    field == "review_queue" || field.starts_with("review_queue.")
}

/// Whether a validation problem stops a Settings save. A problem in `[review_queue]` is
/// reported at start and never blocks saving the other settings: a view that `config.toml`
/// holds and that does not parse is left as it is until it is corrected, in Settings or in the
/// file, and the views form never writes a view with a problem
/// ([`crate::review_queue::view_settings`]). An unknown `[ui] renderer` does not block either:
/// the terminal app has no row to correct it in, and the desktop app reports it at start and
/// draws as with `auto` ([`renderer_startup_warning`]).
pub fn blocks_settings_save(issue: &ValidationIssue) -> bool {
    !is_review_queue_field(&issue.field) && issue.field != "ui.renderer"
}

/// The problems in `[review_queue]` as a start reports them, one sentence each.
pub fn review_queue_startup_warnings(config: &AppConfig) -> Vec<String> {
    config
        .validate(None)
        .into_iter()
        .filter(|issue| is_review_queue_field(&issue.field))
        .map(|issue| format!("{} Edit [review_queue] in config.toml.", issue.message))
        .collect()
}

/// External editor / IDE launch preferences (`e` key).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorConfig {
    /// Explicit command template, e.g. `"code --goto {path}:{line}"` or `"nvim +{line} {path}"`.
    /// Falls back to `$VISUAL`, then `$EDITOR`, then `"vi"`.
    pub command: Option<String>,
}

/// Diff rendering defaults.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffConfig {
    pub context_lines: usize,
    pub ignore_whitespace: bool,
    pub soft_wrap: bool,
    pub side_by_side_min_cols: u16,
    /// Show the overview rail beside the diff and source panes.
    pub overview_rail: bool,
    /// Whether a previewable file opens as its source or rendered (`[diff.preview]`).
    pub preview: PreviewDefaults,
}

impl Default for DiffConfig {
    fn default() -> Self {
        Self {
            context_lines: 3,
            ignore_whitespace: false,
            soft_wrap: false,
            side_by_side_min_cols: DEFAULT_SIDE_BY_SIDE_MIN_COLS,
            overview_rail: true,
            preview: PreviewDefaults::default(),
        }
    }
}

/// Master animation mode (`[ui.animations] mode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnimationMode {
    /// Follow the operating system's Reduce Motion accessibility preference.
    #[default]
    Auto,
    /// Always enable animations regardless of OS Reduce Motion.
    On,
    /// Always disable animations (maps directly to reduced motion).
    Off,
}

impl AnimationMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (OS)",
            Self::On => "On",
            Self::Off => "Off",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::On,
            Self::On => Self::Off,
            Self::Off => Self::Auto,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Auto => Self::Off,
            Self::On => Self::Auto,
            Self::Off => Self::On,
        }
    }
}

/// How the desktop app draws its window (`[ui] renderer`). The terminal app has nothing to
/// choose and never reads it.
///
/// The choice is made when the window opens; a change takes effect at the next start. The
/// value is kept in [`UiConfig::renderer`] as it is written, so that a value this version does
/// not know is reported (`renderer_startup_warning`) instead of stopping the settings from
/// being read, and drawn as [`Renderer::Auto`] meanwhile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Renderer {
    /// The GPU where there is a usable one, the CPU where there is not.
    #[default]
    Auto,
    /// The GPU, also a software one, as soon as it is ready; the CPU only while there is none.
    Gpu,
    /// The CPU.
    Cpu,
}

impl Renderer {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Gpu, Self::Cpu];

    /// The word `config.toml` and `--renderer` use.
    pub fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Gpu => "gpu",
            Self::Cpu => "cpu",
        }
    }

    /// What Settings calls it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automatic",
            Self::Gpu => "GPU",
            Self::Cpu => "CPU",
        }
    }

    /// Reads a value of `[ui] renderer` or `--renderer`: one of [`Self::key`], in any case and
    /// with spaces around it.
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        Self::ALL
            .into_iter()
            .find(|renderer| renderer.key().eq_ignore_ascii_case(value))
    }
}

fn is_auto_renderer(value: &str) -> bool {
    Renderer::parse(value) == Some(Renderer::Auto)
}

fn default_renderer() -> String {
    Renderer::Auto.key().to_string()
}

/// `[ui] renderer` as written, whatever its type: a value that is not text (`renderer = 1`)
/// is kept as its TOML text and reported like any unknown value, so it never stops the file
/// from loading.
fn renderer_as_written<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(match toml::Value::deserialize(deserializer)? {
        toml::Value::String(text) => text,
        other => other.to_string(),
    })
}

/// What a start says about a `[ui] renderer` it does not know, in one sentence, and `None`
/// when it knows it.
pub fn renderer_startup_warning(config: &AppConfig) -> Option<String> {
    config.ui.renderer_issue().map(|message| {
        format!("{message}: the window draws as with \"auto\". Edit [ui] renderer in config.toml or pick one in Settings.")
    })
}

/// Animation & motion preferences (`[ui.animations]`) of the desktop app; the terminal app
/// reads only `mode`, for its activity spinner. Keys it no longer has (`tui_spinners`) are
/// ignored when read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnimationConfig {
    /// Master animation mode (`"auto"`, `"on"`, or `"off"`).
    pub mode: AnimationMode,
    /// Transition duration multiplier (`0.0` = instant, `0.5` = fast, `1.0` = normal,
    /// `1.5` = relaxed, `2.0` = slow, clamped to `0.0..=3.0`).
    pub speed_scale: f32,
    /// Animate file navigator & side panel open/close transitions.
    pub panel_transitions: bool,
    /// Animate modal & popover transitions (command palette, theme picker, comment composer).
    pub modal_transitions: bool,
    /// Smooth scroll & jump-to-line glide on code navigation.
    pub smooth_scroll: bool,
    /// Landing-line highlight fade/flash on code navigation jumps.
    pub landing_highlight: bool,
}

impl Default for AnimationConfig {
    fn default() -> Self {
        Self {
            mode: AnimationMode::Auto,
            speed_scale: 1.0,
            panel_transitions: true,
            modal_transitions: true,
            smooth_scroll: true,
            landing_highlight: true,
        }
    }
}

impl AnimationConfig {
    /// Returns whether reduced motion should be active given the OS preference.
    pub fn is_reduced_motion(&self, system_reduced_motion: bool) -> bool {
        match self.mode {
            AnimationMode::Off => true,
            AnimationMode::On => false,
            AnimationMode::Auto => system_reduced_motion,
        }
    }

    /// Returns `speed_scale` clamped to `[MIN_ANIMATION_SPEED_SCALE, MAX_ANIMATION_SPEED_SCALE]`,
    /// falling back to `1.0` for non-finite values.
    pub fn clamped_speed_scale(&self) -> f32 {
        if !self.speed_scale.is_finite() {
            1.0
        } else {
            self.speed_scale
                .clamp(MIN_ANIMATION_SPEED_SCALE, MAX_ANIMATION_SPEED_SCALE)
        }
    }

    /// Returns the effective transition speed multiplier (`0.0` when reduced motion is active).
    pub fn effective_speed_scale(&self, system_reduced_motion: bool) -> f32 {
        if self.is_reduced_motion(system_reduced_motion) {
            0.0
        } else {
            self.clamped_speed_scale()
        }
    }

    /// Returns a copy with `speed_scale` normalized into valid bounds.
    pub fn normalized(&self) -> Self {
        let mut copy = self.clone();
        copy.speed_scale = self.clamped_speed_scale();
        copy
    }

    /// Returns the human-readable preset name matching `speed_scale`, or `"Custom"`.
    pub fn speed_preset_label(speed_scale: f32) -> &'static str {
        for &(name, val) in ANIMATION_SPEED_PRESETS {
            if (speed_scale - val).abs() < 0.01 {
                return name;
            }
        }
        "Custom"
    }
}

/// Returns `value` clamped to `[min, max]`, or `default` when it is not finite.
fn clamp_finite(value: f32, min: f32, max: f32, default: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        default
    }
}

/// Trims a configured font family, returning `None` when it means "platform default": empty,
/// longer than [`MAX_FONT_FAMILY_CHARS`], or containing control characters.
fn usable_font_family(family: &str) -> Option<&str> {
    let trimmed = family.trim();
    if trimmed.is_empty() || font_family_issue(trimmed).is_some() {
        None
    } else {
        Some(trimmed)
    }
}

/// Explains why a font family value cannot be saved, if it cannot.
///
/// A family that is not installed is not an issue: it falls back to the default when rendering.
fn font_family_issue(family: &str) -> Option<String> {
    let trimmed = family.trim();
    if trimmed.chars().any(char::is_control) {
        Some("font family cannot contain control characters".to_string())
    } else if trimmed.chars().count() > MAX_FONT_FAMILY_CHARS {
        Some(format!(
            "font family must be at most {MAX_FONT_FAMILY_CHARS} characters"
        ))
    } else {
        None
    }
}

/// Font used for chrome text: labels, navigator rows, comments (`[ui.fonts.interface]`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InterfaceFontConfig {
    /// Family name or CSS-style list (`"Inter, Helvetica Neue"`); empty = platform default.
    pub family: String,
    /// Size in points, clamped to `9.0..=24.0`.
    pub size: f32,
    /// Line height as a multiplier of `size`, clamped to `1.0..=2.0`.
    pub line_height: f32,
    /// Extra letter spacing in points, clamped to `-1.0..=3.0`.
    pub letter_spacing: f32,
}

impl Default for InterfaceFontConfig {
    fn default() -> Self {
        Self {
            family: String::new(),
            size: DEFAULT_INTERFACE_FONT_SIZE,
            line_height: DEFAULT_INTERFACE_LINE_HEIGHT,
            letter_spacing: DEFAULT_FONT_LETTER_SPACING,
        }
    }
}

impl InterfaceFontConfig {
    /// The configured family, or `None` for the platform default.
    pub fn family_list(&self) -> Option<&str> {
        usable_font_family(&self.family)
    }

    pub fn clamped_size(&self) -> f32 {
        clamp_finite(
            self.size,
            MIN_INTERFACE_FONT_SIZE,
            MAX_INTERFACE_FONT_SIZE,
            DEFAULT_INTERFACE_FONT_SIZE,
        )
    }

    pub fn clamped_line_height(&self) -> f32 {
        clamp_finite(
            self.line_height,
            MIN_INTERFACE_LINE_HEIGHT,
            MAX_INTERFACE_LINE_HEIGHT,
            DEFAULT_INTERFACE_LINE_HEIGHT,
        )
    }

    pub fn clamped_letter_spacing(&self) -> f32 {
        clamp_finite(
            self.letter_spacing,
            MIN_FONT_LETTER_SPACING,
            MAX_FONT_LETTER_SPACING,
            DEFAULT_FONT_LETTER_SPACING,
        )
    }

    /// Returns a copy with every value trimmed and clamped into valid bounds.
    pub fn normalized(&self) -> Self {
        Self {
            family: self.family_list().unwrap_or_default().to_string(),
            size: self.clamped_size(),
            line_height: self.clamped_line_height(),
            letter_spacing: self.clamped_letter_spacing(),
        }
    }
}

/// Font used for diffs, source view, line numbers and inline code (`[ui.fonts.code]`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodeFontConfig {
    /// Family name or CSS-style list (`"JetBrains Mono, Menlo"`); empty = platform default.
    pub family: String,
    /// Size in points, clamped to `8.0..=32.0`.
    pub size: f32,
    /// Line height as a multiplier of `size`, clamped to `1.0..=2.5`.
    pub line_height: f32,
    /// Extra letter spacing in points, clamped to `-1.0..=3.0`.
    pub letter_spacing: f32,
    /// Weight of emphasised code such as Markdown headings, clamped to `400..=900`.
    pub bold_weight: u16,
}

impl Default for CodeFontConfig {
    fn default() -> Self {
        Self {
            family: String::new(),
            size: DEFAULT_CODE_FONT_SIZE,
            line_height: DEFAULT_CODE_LINE_HEIGHT,
            letter_spacing: DEFAULT_FONT_LETTER_SPACING,
            bold_weight: DEFAULT_CODE_BOLD_WEIGHT,
        }
    }
}

impl CodeFontConfig {
    /// The configured family, or `None` for the platform default.
    pub fn family_list(&self) -> Option<&str> {
        usable_font_family(&self.family)
    }

    pub fn clamped_size(&self) -> f32 {
        clamp_finite(
            self.size,
            MIN_CODE_FONT_SIZE,
            MAX_CODE_FONT_SIZE,
            DEFAULT_CODE_FONT_SIZE,
        )
    }

    pub fn clamped_line_height(&self) -> f32 {
        clamp_finite(
            self.line_height,
            MIN_CODE_LINE_HEIGHT,
            MAX_CODE_LINE_HEIGHT,
            DEFAULT_CODE_LINE_HEIGHT,
        )
    }

    pub fn clamped_letter_spacing(&self) -> f32 {
        clamp_finite(
            self.letter_spacing,
            MIN_FONT_LETTER_SPACING,
            MAX_FONT_LETTER_SPACING,
            DEFAULT_FONT_LETTER_SPACING,
        )
    }

    pub fn clamped_bold_weight(&self) -> u16 {
        self.bold_weight
            .clamp(MIN_CODE_BOLD_WEIGHT, MAX_CODE_BOLD_WEIGHT)
    }

    /// Returns a copy with every value trimmed and clamped into valid bounds.
    pub fn normalized(&self) -> Self {
        Self {
            family: self.family_list().unwrap_or_default().to_string(),
            size: self.clamped_size(),
            line_height: self.clamped_line_height(),
            letter_spacing: self.clamped_letter_spacing(),
            bold_weight: self.clamped_bold_weight(),
        }
    }
}

/// Desktop font preferences (`[ui.fonts]`).
///
/// A terminal cannot choose its font, so only `glintdiff-gui` renders with these; the TUI shows
/// and edits them and keeps them intact when it saves.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FontConfig {
    pub interface: InterfaceFontConfig,
    pub code: CodeFontConfig,
}

impl FontConfig {
    /// Returns a copy with every value trimmed and clamped into valid bounds.
    pub fn normalized(&self) -> Self {
        Self {
            interface: self.interface.normalized(),
            code: self.code.normalized(),
        }
    }

    /// Reports every font value `normalized` would have to change.
    fn validate_into(&self, issues: &mut Vec<ValidationIssue>) {
        let mut number = |field: &str, value: f32, min: f32, max: f32| {
            if !value.is_finite() || !(min..=max).contains(&value) {
                issues.push(ValidationIssue::new(
                    field,
                    format!("must be between {min} and {max}"),
                ));
            }
        };
        number(
            "ui.fonts.interface.size",
            self.interface.size,
            MIN_INTERFACE_FONT_SIZE,
            MAX_INTERFACE_FONT_SIZE,
        );
        number(
            "ui.fonts.interface.line_height",
            self.interface.line_height,
            MIN_INTERFACE_LINE_HEIGHT,
            MAX_INTERFACE_LINE_HEIGHT,
        );
        number(
            "ui.fonts.interface.letter_spacing",
            self.interface.letter_spacing,
            MIN_FONT_LETTER_SPACING,
            MAX_FONT_LETTER_SPACING,
        );
        number(
            "ui.fonts.code.size",
            self.code.size,
            MIN_CODE_FONT_SIZE,
            MAX_CODE_FONT_SIZE,
        );
        number(
            "ui.fonts.code.line_height",
            self.code.line_height,
            MIN_CODE_LINE_HEIGHT,
            MAX_CODE_LINE_HEIGHT,
        );
        number(
            "ui.fonts.code.letter_spacing",
            self.code.letter_spacing,
            MIN_FONT_LETTER_SPACING,
            MAX_FONT_LETTER_SPACING,
        );
        if !(MIN_CODE_BOLD_WEIGHT..=MAX_CODE_BOLD_WEIGHT).contains(&self.code.bold_weight) {
            issues.push(ValidationIssue::new(
                "ui.fonts.code.bold_weight",
                format!("must be between {MIN_CODE_BOLD_WEIGHT} and {MAX_CODE_BOLD_WEIGHT}"),
            ));
        }
        if let Some(message) = font_family_issue(&self.interface.family) {
            issues.push(ValidationIssue::new("ui.fonts.interface.family", message));
        }
        if let Some(message) = font_family_issue(&self.code.family) {
            issues.push(ValidationIssue::new("ui.fonts.code.family", message));
        }
    }
}

/// UI preferences shared across TUI and GUI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// Theme preset or custom name (`"auto"`, `"dark"`, `"black"`, `"light"`, `"high-contrast-dark"`,
    /// `"high-contrast-light"`, `"colorblind-dark"`, `"colorblind-light"`, or a user theme).
    pub theme: String,
    /// Whether the right side panel (`Comments`, `AST Symbols`, `PR & Jira`, `AI`) is open at
    /// start. The key keeps the panel's earlier name.
    pub inspector_open: bool,
    /// Whether the apps remember the repositories they opened, for the desktop app's start
    /// page and File menu and for finding the clone of a Review Queue row. The list is kept in
    /// the state directory, not in this file. Off: nothing is recorded, read or shown.
    pub remember_recent_repositories: bool,
    /// Whether the terminal app takes the mouse: clicks focus panes, pick tabs, files and
    /// lines, and the wheel scrolls the pane under the pointer. Off: the terminal keeps the
    /// mouse for itself, and selecting text works as in any other program.
    pub terminal_mouse: bool,
    /// Optional inline palette overrides (`[ui.theme_overrides]`) applied on top of `theme`.
    pub theme_overrides: Option<ThemeOverride>,
    /// Animation & motion preferences (`[ui.animations]`).
    pub animations: AnimationConfig,
    /// Desktop font preferences (`[ui.fonts]`).
    pub fonts: FontConfig,
    /// How the desktop app draws (`"auto"`, `"gpu"` or `"cpu"`), as written: see
    /// [`Renderer`] and [`UiConfig::renderer`].
    #[serde(
        default = "default_renderer",
        deserialize_with = "renderer_as_written",
        skip_serializing_if = "is_auto_renderer"
    )]
    pub renderer: String,
}

impl UiConfig {
    /// The renderer `[ui] renderer` chooses; a value this version does not know is
    /// [`Renderer::Auto`].
    pub fn renderer(&self) -> Renderer {
        Renderer::parse(&self.renderer).unwrap_or_default()
    }

    /// Why `[ui] renderer` cannot be used, when it cannot.
    fn renderer_issue(&self) -> Option<String> {
        Renderer::parse(&self.renderer).is_none().then(|| {
            format!(
                "unknown renderer '{}' (use 'auto', 'gpu' or 'cpu')",
                self.renderer.trim()
            )
        })
    }
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            theme: "dark".to_string(),
            inspector_open: false,
            remember_recent_repositories: true,
            terminal_mouse: true,
            theme_overrides: None,
            animations: AnimationConfig::default(),
            fonts: FontConfig::default(),
            renderer: default_renderer(),
        }
    }
}

/// GitHub provider backend preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitHubBackend {
    #[default]
    GhCliOrRest,
    Mcp,
}

impl GitHubBackend {
    pub fn label(self) -> &'static str {
        match self {
            Self::GhCliOrRest => "gh CLI / REST",
            Self::Mcp => "MCP",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::GhCliOrRest => Self::Mcp,
            Self::Mcp => Self::GhCliOrRest,
        }
    }
}

/// GitHub provider configuration (never stores raw tokens).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitHubConfig {
    pub backend: GitHubBackend,
    pub host: Option<String>,
    pub token_env: Option<String>,
    pub mcp_server: Option<String>,
}

/// Atlassian provider backend preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AtlassianBackend {
    #[default]
    Mcp,
    Rest,
}

impl AtlassianBackend {
    pub fn label(self) -> &'static str {
        match self {
            Self::Mcp => "MCP",
            Self::Rest => "REST",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Mcp => Self::Rest,
            Self::Rest => Self::Mcp,
        }
    }
}

/// Atlassian (Jira + Confluence) provider configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AtlassianConfig {
    pub backend: AtlassianBackend,
    pub base_url: Option<String>,
    pub email: Option<String>,
    pub token_env: Option<String>,
    pub mcp_server: Option<String>,
}

/// Which backend answers review assistant questions (`[assistant] backend`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistantBackend {
    /// Assistant disabled.
    #[default]
    Off,
    /// Claude Code running headless (`claude -p`), using its own sign-in and agent loop.
    ClaudeCode,
    /// Anthropic Messages API (`/v1/messages`).
    Anthropic,
    /// OpenAI-compatible HTTP API (`/v1/chat/completions` or `/v1/responses`).
    #[serde(rename = "openai")]
    OpenAi,
    /// Any agent that speaks the Agent Client Protocol over stdio (agy, opencode, Gemini CLI,
    /// Claude Code through its ACP adapter), using its own sign-in and agent loop.
    Acp,
}

impl AssistantBackend {
    pub const ALL: [Self; 5] = [
        Self::Off,
        Self::ClaudeCode,
        Self::Anthropic,
        Self::OpenAi,
        Self::Acp,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::ClaudeCode => "Claude Code (CLI)",
            Self::Anthropic => "Anthropic API",
            Self::OpenAi => "OpenAI-compatible API",
            Self::Acp => "ACP agent",
        }
    }

    /// Compact label for segmented controls.
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::ClaudeCode => "Claude Code",
            Self::Anthropic => "Anthropic",
            Self::OpenAi => "OpenAI",
            Self::Acp => "ACP",
        }
    }
}

/// How much reasoning effort the Anthropic backend requests (`output_config.effort`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistantEffort {
    /// Leave the parameter out and use the model's own default.
    ModelDefault,
    Low,
    Medium,
    #[default]
    High,
    Xhigh,
    Max,
}

impl AssistantEffort {
    pub const ALL: [Self; 6] = [
        Self::ModelDefault,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Xhigh,
        Self::Max,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::ModelDefault => "Model default",
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::Xhigh => "Extra high",
            Self::Max => "Max",
        }
    }

    /// Compact label for segmented controls.
    pub fn short_label(self) -> &'static str {
        match self {
            Self::ModelDefault => "Auto",
            Self::Low => "Low",
            Self::Medium => "Med",
            Self::High => "High",
            Self::Xhigh => "XHigh",
            Self::Max => "Max",
        }
    }

    /// Wire value for `output_config.effort`, or `None` to omit the parameter.
    pub fn api_value(self) -> Option<&'static str> {
        match self {
            Self::ModelDefault => None,
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
            Self::Xhigh => Some("xhigh"),
            Self::Max => Some("max"),
        }
    }
}

/// Which OpenAI-compatible endpoint the assistant calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenAiApi {
    /// `POST {base_url}/chat/completions` — supported by nearly every compatible server.
    #[default]
    ChatCompletions,
    /// `POST {base_url}/responses`.
    Responses,
}

impl OpenAiApi {
    pub const ALL: [Self; 2] = [Self::ChatCompletions, Self::Responses];

    pub fn label(self) -> &'static str {
        match self {
            Self::ChatCompletions => "Chat Completions",
            Self::Responses => "Responses",
        }
    }

    /// Compact label for segmented controls.
    pub fn short_label(self) -> &'static str {
        match self {
            Self::ChatCompletions => "Chat",
            Self::Responses => "Responses",
        }
    }
}

/// Default executable for the Claude Code backend.
pub const DEFAULT_CLAUDE_CODE_COMMAND: &str = "claude";

/// Claude Code CLI settings (`[assistant.claude_code]`). Authentication is Claude Code's own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClaudeCodeAssistantConfig {
    /// Executable name or path of the Claude Code CLI.
    pub command: String,
    /// Model alias or id passed as `--model`; unset uses Claude Code's default.
    pub model: Option<String>,
}

impl Default for ClaudeCodeAssistantConfig {
    fn default() -> Self {
        Self {
            command: DEFAULT_CLAUDE_CODE_COMMAND.to_string(),
            model: None,
        }
    }
}

/// An agent client known to speak ACP over stdio, offered as a preset in Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcpAgentPreset {
    pub label: &'static str,
    /// Compact label for segmented controls.
    pub short_label: &'static str,
    /// Executable and arguments that start the agent in ACP mode.
    pub command: &'static str,
}

/// ACP agents offered in Settings. Each command is the one the agent's own documentation
/// gives for ACP mode, with the options that keep the agent to the review.
pub const ACP_AGENT_PRESETS: &[AcpAgentPreset] = &[
    AcpAgentPreset {
        label: "agy",
        short_label: "agy",
        command: "agy acp",
    },
    AcpAgentPreset {
        label: "opencode",
        short_label: "opencode",
        command: "opencode acp",
    },
    AcpAgentPreset {
        label: "Gemini CLI",
        short_label: "Gemini",
        command: "gemini --acp",
    },
    AcpAgentPreset {
        label: "Claude Code (ACP adapter)",
        short_label: "Claude",
        command: "claude-agent-acp",
    },
    // `--permission-mode default` makes Grok ask before edits and commands, which GlintDiff
    // refuses; in its stdio default it runs them without asking.
    AcpAgentPreset {
        label: "Grok",
        short_label: "Grok",
        command: "grok --permission-mode default agent stdio",
    },
    // `--available-tools=glintdiff` leaves Copilot CLI with the tools of the MCP server of that
    // name, GlintDiff's review tools, and nothing else: no shell (it runs commands it takes
    // for read-only without asking), no file tools, none of the reviewer's own MCP servers.
    // Offered where GlintDiff can verify that the directory it starts an agent in is the
    // user's alone (see `assistant/acp.rs`): Copilot runs the hook files it finds from there.
    #[cfg(unix)]
    AcpAgentPreset {
        label: "GitHub Copilot",
        short_label: "Copilot",
        command: COPILOT_ACP_COMMAND,
    },
    // OpenAI's Codex CLI through its ACP adapter. `assistant/acp.rs` starts it in its read-only
    // mode with its shell and its other tools switched off, so it is left with the review
    // tools. Offered where the directory it is started in is verified to be the user's alone:
    // the adapter trusts that directory, and Codex runs the hooks and loads the configuration
    // it finds there without asking.
    #[cfg(unix)]
    AcpAgentPreset {
        label: "Codex (ACP adapter)",
        short_label: "Codex",
        command: CODEX_ACP_COMMAND,
    },
];

/// How OpenAI's Codex CLI is started as the review assistant: through its ACP adapter,
/// `@agentclientprotocol/codex-acp`.
pub const CODEX_ACP_COMMAND: &str = "codex-acp";

/// How GitHub Copilot CLI is started as the review assistant.
pub const COPILOT_ACP_COMMAND: &str = "copilot --acp --stdio --available-tools=glintdiff";

/// ACP agent settings (`[assistant.acp]`). Authentication is the agent's own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcpAssistantConfig {
    /// Executable and arguments that start the agent in ACP mode over stdio, e.g.
    /// `"opencode acp"`. Quote arguments that contain spaces.
    pub command: String,
    /// Model to select when the agent offers a model choice for the session; unset uses the
    /// agent's default.
    pub model: Option<String>,
}

impl AcpAssistantConfig {
    /// The preset whose command matches the configured one, ignoring extra whitespace.
    pub fn preset(&self) -> Option<&'static AcpAgentPreset> {
        let normalized = self
            .command
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        ACP_AGENT_PRESETS.iter().find(|p| p.command == normalized)
    }
}

/// Anthropic Messages API settings (`[assistant.anthropic]`). Never stores a raw API key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnthropicAssistantConfig {
    pub model: String,
    /// Env var name or `keychain:<service>`; falls back to `ANTHROPIC_API_KEY` when unset.
    pub api_key_env: Option<String>,
    /// Overrides `https://api.anthropic.com` (gateways and proxies).
    pub base_url: Option<String>,
    pub max_tokens: u32,
    pub effort: AssistantEffort,
    /// Lets the API answer on a fallback model when safety classifiers decline a request.
    pub refusal_fallback: bool,
}

impl Default for AnthropicAssistantConfig {
    fn default() -> Self {
        Self {
            model: DEFAULT_ANTHROPIC_MODEL.to_string(),
            api_key_env: None,
            base_url: None,
            max_tokens: DEFAULT_ASSISTANT_MAX_TOKENS,
            effort: AssistantEffort::default(),
            refusal_fallback: true,
        }
    }
}

/// OpenAI-compatible API settings (`[assistant.openai]`). Never stores a raw API key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenAiAssistantConfig {
    pub api: OpenAiApi,
    pub model: String,
    /// Env var name or `keychain:<service>`; falls back to `OPENAI_API_KEY` when unset.
    pub api_key_env: Option<String>,
    /// Overrides `https://api.openai.com/v1` (Azure OpenAI, OpenRouter, LiteLLM, Ollama, vLLM,
    /// LM Studio).
    pub base_url: Option<String>,
    /// Output token ceiling; unset uses the server default.
    pub max_output_tokens: Option<u32>,
    /// Extra request headers; `${VAR}` placeholders expand from the environment.
    pub headers: BTreeMap<String, String>,
}

/// Review assistant configuration (`[assistant]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AssistantConfig {
    pub backend: AssistantBackend,
    /// Keeps the conversation in `.git/glintdiff.db` so it survives reloads and is shared
    /// between the TUI and GUI.
    pub persist_history: bool,
    /// Offers the assistant's Code Mode in Repo View: an opencode agent that works in the
    /// checked-out working tree and asks before every edit, command and web fetch. Off by
    /// default; each worktree is trusted on its own before its first use. Kept in the file only:
    /// no Settings row turns it on.
    pub allow_code_mode: bool,
    /// Tool-call rounds allowed for one question before the assistant must answer.
    pub max_tool_rounds: u32,
    pub claude_code: ClaudeCodeAssistantConfig,
    pub anthropic: AnthropicAssistantConfig,
    pub openai: OpenAiAssistantConfig,
    pub acp: AcpAssistantConfig,
}

impl Default for AssistantConfig {
    fn default() -> Self {
        Self {
            backend: AssistantBackend::Off,
            persist_history: true,
            allow_code_mode: false,
            max_tool_rounds: DEFAULT_ASSISTANT_TOOL_ROUNDS,
            claude_code: ClaudeCodeAssistantConfig::default(),
            anthropic: AnthropicAssistantConfig::default(),
            openai: OpenAiAssistantConfig::default(),
            acp: AcpAssistantConfig::default(),
        }
    }
}

impl AssistantConfig {
    pub fn is_enabled(&self) -> bool {
        self.backend != AssistantBackend::Off
    }

    /// Secret spec used for the active backend's API key (configured value or the default
    /// environment variable).
    pub fn active_api_key_spec(&self) -> Option<&str> {
        match self.backend {
            AssistantBackend::Off | AssistantBackend::ClaudeCode | AssistantBackend::Acp => None,
            AssistantBackend::Anthropic => Some(
                non_blank(self.anthropic.api_key_env.as_deref())
                    .unwrap_or(DEFAULT_ANTHROPIC_API_KEY_ENV),
            ),
            AssistantBackend::OpenAi => Some(
                non_blank(self.openai.api_key_env.as_deref()).unwrap_or(DEFAULT_OPENAI_API_KEY_ENV),
            ),
        }
    }

    /// Short description of the active backend and model, e.g. `"Anthropic · claude-opus-5-5"`.
    pub fn summary(&self) -> String {
        match self.backend {
            AssistantBackend::Off => "Off".to_string(),
            AssistantBackend::ClaudeCode => match non_blank(self.claude_code.model.as_deref()) {
                Some(model) => format!("Claude Code · {model}"),
                None => "Claude Code".to_string(),
            },
            AssistantBackend::Anthropic => format!("Anthropic · {}", self.anthropic.model.trim()),
            AssistantBackend::Acp => {
                let agent = match self.acp.preset() {
                    Some(preset) => preset.label.to_string(),
                    None => self
                        .acp
                        .command
                        .split_whitespace()
                        .next()
                        .map(|exe| exe.rsplit('/').next().unwrap_or(exe).to_string())
                        .unwrap_or_else(|| "(no command)".to_string()),
                };
                match non_blank(self.acp.model.as_deref()) {
                    Some(model) => format!("ACP · {agent} · {model}"),
                    None => format!("ACP · {agent}"),
                }
            }
            AssistantBackend::OpenAi => {
                let model = self.openai.model.trim();
                if model.is_empty() {
                    "OpenAI-compatible · (no model)".to_string()
                } else {
                    format!("OpenAI-compatible · {model}")
                }
            }
        }
    }
}

fn non_blank(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// Transport configuration for a configured MCP server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum McpServerConfig {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    StreamableHttp {
        url: String,
        #[serde(default)]
        bearer_token_env: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
}

/// One configuration validation failure returned by [`AppConfig::validate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationIssue {
    pub field: String,
    pub message: String,
}

impl ValidationIssue {
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

/// Read-only resolution status for a secret specification (env var or macOS Keychain).
/// Never exposes the underlying secret value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretStatus {
    /// No env var or keychain spec configured.
    Unset,
    /// Spec is valid and resolves to a non-empty secret.
    Resolved,
    /// Spec is valid, but currently unset/empty in environment or Keychain.
    Missing,
    /// Spec is invalid or looks like a raw secret/token.
    Invalid,
}

impl SecretStatus {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Unset => "○ unset",
            Self::Resolved => "✓ resolved",
            Self::Missing => "○ not set",
            Self::Invalid => "✗ invalid",
        }
    }
}

/// Validates that a secret spec is either a valid env var name (`[A-Za-z_][A-Za-z0-9_]*`)
/// or a macOS Keychain spec (`keychain:<service>[:<account>]`), rejecting raw API keys/tokens.
pub fn validate_secret_spec(spec: &str) -> std::result::Result<(), &'static str> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if let Some(rest) = trimmed.strip_prefix("keychain:") {
        if rest.is_empty() || rest.chars().any(char::is_whitespace) {
            return Err(
                "keychain spec must be 'keychain:<service>' or 'keychain:<service>:<account>' without spaces",
            );
        }
        let mut parts = rest.split(':');
        let service = parts.next().unwrap_or("");
        if service.is_empty() {
            return Err("keychain service name cannot be empty");
        }
        if let Some(account) = parts.next()
            && (account.is_empty() || parts.next().is_some())
        {
            return Err(
                "keychain spec must be 'keychain:<service>' or 'keychain:<service>:<account>'",
            );
        }
        return Ok(());
    }

    // Reject well-known raw token prefixes even though they match [A-Za-z0-9_]+.
    const RAW_TOKEN_PREFIXES: &[&str] = &[
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat_",
        "xoxb_",
        "xoxp_",
        "ATATT",
        "sk-",
        "Bearer ",
    ];
    if RAW_TOKEN_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
    {
        return Err("raw tokens are forbidden; use an env var name or 'keychain:<service>'");
    }

    let mut chars = trimmed.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !first_ok || !rest_ok {
        return Err("must be an env var name (e.g. GITHUB_TOKEN) or 'keychain:<service>'");
    }
    Ok(())
}

/// Checks the read-only resolution status of an optional secret spec without returning the secret.
pub fn secret_spec_status(spec: Option<&str>) -> SecretStatus {
    let Some(raw) = spec.map(str::trim).filter(|s| !s.is_empty()) else {
        return SecretStatus::Unset;
    };
    if validate_secret_spec(raw).is_err() {
        return SecretStatus::Invalid;
    }
    if resolve_secret_spec(raw).is_some() {
        SecretStatus::Resolved
    } else {
        SecretStatus::Missing
    }
}

impl AppConfig {
    /// Loads configuration from `path`, returning `AppConfig::default()` if the file does not exist.
    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path)?;
        toml::from_str(&raw).map_err(|e| CoreError::Config(format!("{}: {e}", path.display())))
    }

    /// Loads the user's configuration from where [`ConfigPaths`] finds it for this process, and
    /// the defaults when there is no file.
    pub fn load_default() -> Result<Self> {
        ConfigPaths::resolve().load()
    }

    /// Validates all configuration fields before saving.
    ///
    /// When `available_theme_ids` is `Some`, checks that `ui.theme` is either `"auto"` or one of
    /// the known theme identifiers (case-insensitive, `_` normalized to `-`).
    pub fn validate(&self, available_theme_ids: Option<&[&str]>) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();

        // Diff settings
        if self.diff.context_lines > MAX_CONTEXT_LINES {
            issues.push(ValidationIssue::new(
                "diff.context_lines",
                format!("must be between {MIN_CONTEXT_LINES} and {MAX_CONTEXT_LINES}"),
            ));
        }
        if !(MIN_SIDE_BY_SIDE_MIN_COLS..=MAX_SIDE_BY_SIDE_MIN_COLS)
            .contains(&self.diff.side_by_side_min_cols)
        {
            issues.push(ValidationIssue::new(
                "diff.side_by_side_min_cols",
                format!(
                    "must be between {MIN_SIDE_BY_SIDE_MIN_COLS} and {MAX_SIDE_BY_SIDE_MIN_COLS}"
                ),
            ));
        }

        // UI & Theme
        let theme_trim = self.ui.theme.trim();
        if theme_trim.is_empty() {
            issues.push(ValidationIssue::new(
                "ui.theme",
                "theme name cannot be empty (use 'auto' or a theme id)",
            ));
        } else if let Some(valid_ids) = available_theme_ids {
            let norm = theme_trim.to_ascii_lowercase().replace('_', "-");
            if norm != "auto" && !valid_ids.iter().any(|id| id.eq_ignore_ascii_case(&norm)) {
                issues.push(ValidationIssue::new(
                    "ui.theme",
                    format!("unknown theme '{theme_trim}'"),
                ));
            }
        }

        // Animations
        let speed = self.ui.animations.speed_scale;
        if !speed.is_finite()
            || !(MIN_ANIMATION_SPEED_SCALE..=MAX_ANIMATION_SPEED_SCALE).contains(&speed)
        {
            issues.push(ValidationIssue::new(
                "ui.animations.speed_scale",
                format!(
                    "must be between {MIN_ANIMATION_SPEED_SCALE:.1} and {MAX_ANIMATION_SPEED_SCALE:.1}"
                ),
            ));
        }

        // Renderer
        if let Some(message) = self.ui.renderer_issue() {
            issues.push(ValidationIssue::new("ui.renderer", message));
        }

        // Fonts
        self.ui.fonts.validate_into(&mut issues);

        // Review Queue
        let queue = &self.review_queue;
        if !(MIN_REVIEW_QUEUE_REFRESH_MINUTES..=MAX_REVIEW_QUEUE_REFRESH_MINUTES)
            .contains(&queue.refresh_after_minutes)
        {
            issues.push(ValidationIssue::new(
                "review_queue.refresh_after_minutes",
                format!(
                    "refresh_after_minutes must be between {MIN_REVIEW_QUEUE_REFRESH_MINUTES} \
                     and {MAX_REVIEW_QUEUE_REFRESH_MINUTES}."
                ),
            ));
        }
        let home_view = queue.home_view.trim();
        if !home_view.is_empty()
            && !queue
                .usable_views()
                .iter()
                .any(|(view, _)| view.name.trim() == home_view)
        {
            let shown = crate::review_queue::text::clipped_line(home_view, 60);
            issues.push(ValidationIssue::new(
                "review_queue.home_view",
                format!(
                    "Home should open on the view \"{shown}\", which no usable view is called: \
                     it opens on the first view."
                ),
            ));
        }
        let mut names = HashSet::new();
        for (index, view) in queue.views.iter().enumerate() {
            let name = view.name.trim();
            let shown = crate::review_queue::text::clipped_line(name, 60);
            let label = if name.is_empty() {
                format!("View {}", index + 1)
            } else {
                format!("The view \"{shown}\"")
            };
            if name.is_empty() {
                issues.push(ValidationIssue::new(
                    format!("review_queue.views[{index}].name"),
                    "A view needs a name.",
                ));
            } else if !names.insert(name.to_string()) {
                issues.push(ValidationIssue::new(
                    format!("review_queue.views[{index}].name"),
                    format!("The view name \"{shown}\" is used more than once."),
                ));
            }
            match ViewQuery::parse(&view.query) {
                Err(error) => issues.push(ValidationIssue::new(
                    format!("review_queue.views[{index}].query"),
                    format!("{label} could not be read: {}", error.message),
                )),
                Ok(query) => {
                    if let Err(error) = query.source() {
                        issues.push(ValidationIssue::new(
                            format!("review_queue.views[{index}].query"),
                            format!("{label} names nothing to list. {}", error.message),
                        ));
                    }
                }
            }
        }

        // GitHub provider
        if let Some(spec) = self.github.token_env.as_deref()
            && let Err(msg) = validate_secret_spec(spec)
        {
            issues.push(ValidationIssue::new("github.token_env", msg));
        }
        if let Some(host) = self.github.host.as_deref()
            && !host.trim().is_empty()
            && host.chars().any(char::is_whitespace)
        {
            issues.push(ValidationIssue::new(
                "github.host",
                "host cannot contain whitespace",
            ));
        }

        // Atlassian provider
        if let Some(url) = self.atlassian.base_url.as_deref() {
            let trimmed = url.trim();
            if !trimmed.is_empty()
                && !trimmed.starts_with("http://")
                && !trimmed.starts_with("https://")
            {
                issues.push(ValidationIssue::new(
                    "atlassian.base_url",
                    "base URL must start with http:// or https://",
                ));
            }
        }
        if let Some(spec) = self.atlassian.token_env.as_deref()
            && let Err(msg) = validate_secret_spec(spec)
        {
            issues.push(ValidationIssue::new("atlassian.token_env", msg));
        }

        // Review assistant
        let assistant = &self.assistant;
        for (field, spec) in [
            (
                "assistant.anthropic.api_key_env",
                assistant.anthropic.api_key_env.as_deref(),
            ),
            (
                "assistant.openai.api_key_env",
                assistant.openai.api_key_env.as_deref(),
            ),
        ] {
            if let Some(spec) = spec
                && let Err(msg) = validate_secret_spec(spec)
            {
                issues.push(ValidationIssue::new(field, msg));
            }
        }
        for (field, url) in [
            (
                "assistant.anthropic.base_url",
                assistant.anthropic.base_url.as_deref(),
            ),
            (
                "assistant.openai.base_url",
                assistant.openai.base_url.as_deref(),
            ),
        ] {
            if let Some(url) = non_blank(url)
                && !url.starts_with("http://")
                && !url.starts_with("https://")
            {
                issues.push(ValidationIssue::new(
                    field,
                    "base URL must start with http:// or https://",
                ));
            }
        }
        let token_range = MIN_ASSISTANT_MAX_TOKENS..=MAX_ASSISTANT_MAX_TOKENS;
        if !token_range.contains(&assistant.anthropic.max_tokens) {
            issues.push(ValidationIssue::new(
                "assistant.anthropic.max_tokens",
                format!(
                    "must be between {MIN_ASSISTANT_MAX_TOKENS} and {MAX_ASSISTANT_MAX_TOKENS}"
                ),
            ));
        }
        if let Some(tokens) = assistant.openai.max_output_tokens
            && !token_range.contains(&tokens)
        {
            issues.push(ValidationIssue::new(
                "assistant.openai.max_output_tokens",
                format!(
                    "must be between {MIN_ASSISTANT_MAX_TOKENS} and {MAX_ASSISTANT_MAX_TOKENS}"
                ),
            ));
        }
        if assistant.claude_code.command.trim().is_empty() {
            issues.push(ValidationIssue::new(
                "assistant.claude_code.command",
                "command cannot be empty (use 'claude')",
            ));
        }
        if assistant.backend == AssistantBackend::Acp && assistant.acp.command.trim().is_empty() {
            issues.push(ValidationIssue::new(
                "assistant.acp.command",
                "command cannot be empty (for example 'opencode acp')",
            ));
        }
        if !(1..=MAX_ASSISTANT_TOOL_ROUNDS).contains(&assistant.max_tool_rounds) {
            issues.push(ValidationIssue::new(
                "assistant.max_tool_rounds",
                format!("must be between 1 and {MAX_ASSISTANT_TOOL_ROUNDS}"),
            ));
        }
        for (name, value) in &assistant.openai.headers {
            if name.trim().is_empty() || name.chars().any(char::is_whitespace) {
                issues.push(ValidationIssue::new(
                    "assistant.openai.headers",
                    "header names cannot be empty or contain whitespace",
                ));
            }
            if name.eq_ignore_ascii_case("authorization") && !value.contains("${") {
                issues.push(ValidationIssue::new(
                    "assistant.openai.headers",
                    "set the API key through api_key_env, or reference it as ${ENV_VAR}",
                ));
            }
        }

        // MCP servers
        for (name, server) in &self.mcp_servers {
            if name.trim().is_empty() {
                issues.push(ValidationIssue::new(
                    "mcp_servers",
                    "MCP server name cannot be empty",
                ));
            }
            match server {
                McpServerConfig::Stdio { command, .. } => {
                    if command.trim().is_empty() {
                        issues.push(ValidationIssue::new(
                            format!("mcp_servers.{name}.command"),
                            "stdio MCP command cannot be empty",
                        ));
                    }
                }
                McpServerConfig::StreamableHttp {
                    url,
                    bearer_token_env,
                    ..
                } => {
                    let trimmed = url.trim();
                    if trimmed.is_empty()
                        || (!trimmed.starts_with("http://") && !trimmed.starts_with("https://"))
                    {
                        issues.push(ValidationIssue::new(
                            format!("mcp_servers.{name}.url"),
                            "streamable_http URL must start with http:// or https://",
                        ));
                    }
                    if let Some(spec) = bearer_token_env.as_deref()
                        && let Err(msg) = validate_secret_spec(spec)
                    {
                        issues.push(ValidationIssue::new(
                            format!("mcp_servers.{name}.bearer_token_env"),
                            msg,
                        ));
                    }
                }
            }
        }

        issues
    }

    /// Validates and atomically persists this configuration to `path` using write-and-rename,
    /// creating parent directories if needed so partial writes never corrupt `config.toml`.
    /// Problems in `[review_queue]` do not block the save: they are reported at start and
    /// edited in `config.toml`.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        let issues = self.validate(None);
        if let Some(first) = issues.iter().find(|issue| blocks_settings_save(issue)) {
            return Err(CoreError::Config(format!(
                "invalid configuration ({}): {}",
                first.field, first.message
            )));
        }

        let serialized = toml::to_string_pretty(self)
            .map_err(|e| CoreError::Config(format!("failed to serialize config: {e}")))?;

        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;

        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("config.toml");
        let pid = std::process::id();
        let seq = ATOMIC_SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));

        let write_result = (|| -> std::io::Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            file.write_all(serialized.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(CoreError::Io(err));
        }

        if let Err(err) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(CoreError::Io(err));
        }

        Ok(())
    }

    /// Resolves the command + arguments to open `file` at 1-based `line` in the user's editor.
    pub fn editor_command(&self, file: &Path, line: u32) -> (String, Vec<String>) {
        let line = line.max(1);
        let file_str = file.to_string_lossy().to_string();

        if let Some(template) = self.editor.command.as_deref()
            && !template.trim().is_empty()
        {
            let parts: Vec<String> = template
                .split_whitespace()
                .map(|part| {
                    part.replace("{path}", &file_str)
                        .replace("{line}", &line.to_string())
                })
                .collect();
            if let Some((cmd, args)) = parts.split_first() {
                return (cmd.clone(), args.to_vec());
            }
        }

        let editor = std::env::var("VISUAL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("EDITOR")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
            .unwrap_or_else(|| "vi".to_string());

        let mut parts = editor.split_whitespace();
        let cmd = parts.next().unwrap_or("vi").to_string();
        let mut args: Vec<String> = parts.map(ToString::to_string).collect();

        let base = Path::new(&cmd)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&cmd)
            .to_ascii_lowercase();

        match base.as_str() {
            "code" | "code-insiders" | "cursor" | "windsurf" => {
                args.push("--goto".to_string());
                args.push(format!("{file_str}:{line}"));
            }
            "zed" | "subl" | "helix" | "hx" => {
                args.push(format!("{file_str}:{line}"));
            }
            "vim" | "nvim" | "vi" | "nano" | "emacs" | "emacsclient" => {
                args.push(format!("+{line}"));
                args.push(file_str);
            }
            _ => {
                args.push(file_str);
            }
        }
        (cmd, args)
    }

    /// Resolves a desktop-aware command + arguments to open `file` at 1-based `line` from a GUI
    /// process that has no controlling TTY.
    ///
    /// Resolution order:
    /// 1. Explicit `editor.command` template from `config.toml`.
    /// 2. `$VISUAL` or `$EDITOR` — launched directly when it is a GUI editor, or wrapped in a
    ///    terminal emulator when it is a terminal editor (`vi`, `vim`, `nvim`, `nano`, `hx`, etc.).
    /// 3. First available GUI editor in `$PATH` (`zed`, `cursor`, `code`, `code-insiders`,
    ///    `windsurf`, `subl`).
    /// 4. Platform fallback (`open -t` on macOS, `xdg-open` on Linux, `cmd /C start` on Windows).
    pub fn gui_editor_command(&self, file: &Path, line: u32) -> (String, Vec<String>) {
        let env_editor = std::env::var("VISUAL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("EDITOR")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        self.gui_editor_command_with(file, line, env_editor.as_deref(), is_executable_in_path)
    }

    /// Resolves a desktop-aware command + arguments to open a folder (a worktree's working
    /// tree) in the user's editor. Unlike [`Self::gui_editor_command`] it names no line: some
    /// editors refuse the `+<line>` a file at a line is opened with.
    pub fn gui_editor_folder_command(&self, folder: &Path) -> (String, Vec<String>) {
        let env_editor = std::env::var("VISUAL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("EDITOR")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        self.gui_editor_folder_command_with(folder, env_editor.as_deref(), is_executable_in_path)
    }

    /// The folder counterpart of [`Self::gui_editor_command_with`], for a test that fills in
    /// the environment itself.
    fn gui_editor_folder_command_with<F>(
        &self,
        folder: &Path,
        env_editor: Option<&str>,
        in_path: F,
    ) -> (String, Vec<String>)
    where
        F: Fn(&str) -> bool,
    {
        let folder_str = folder.to_string_lossy().to_string();

        if let Some(template) = self.editor.command.as_deref()
            && !template.trim().is_empty()
        {
            let parts: Vec<String> = template
                .split_whitespace()
                .map(|part| part.replace("{path}", &folder_str).replace("{line}", ""))
                .filter(|part| !part.is_empty())
                .collect();
            if let Some((cmd, args)) = parts.split_first() {
                return (cmd.clone(), args.to_vec());
            }
        }

        if let Some(editor) = env_editor
            && !editor.trim().is_empty()
        {
            let mut parts = editor.split_whitespace();
            let cmd = parts.next().unwrap_or("").to_string();
            let extra: Vec<String> = parts.map(ToString::to_string).collect();
            if !cmd.is_empty() {
                let base = editor_basename(&cmd);
                if is_terminal_editor(&base) {
                    let mut term_args = extra;
                    term_args.push(folder_str.clone());
                    if let Some(wrapped) = wrap_in_desktop_terminal(&cmd, &term_args, &in_path) {
                        return wrapped;
                    }
                } else {
                    return format_editor_invocation(cmd, extra, &folder_str, None);
                }
            }
        }

        for candidate in ["zed", "cursor", "code", "code-insiders", "windsurf", "subl"] {
            if in_path(candidate) {
                return format_editor_invocation(
                    candidate.to_string(),
                    Vec::new(),
                    &folder_str,
                    None,
                );
            }
        }

        platform_fallback_editor(&folder_str)
    }

    fn gui_editor_command_with<F>(
        &self,
        file: &Path,
        line: u32,
        env_editor: Option<&str>,
        in_path: F,
    ) -> (String, Vec<String>)
    where
        F: Fn(&str) -> bool,
    {
        let line = line.max(1);
        let file_str = file.to_string_lossy().to_string();

        if let Some(template) = self.editor.command.as_deref()
            && !template.trim().is_empty()
        {
            return self.editor_command(file, line);
        }

        if let Some(editor) = env_editor
            && !editor.trim().is_empty()
        {
            let mut parts = editor.split_whitespace();
            let cmd = parts.next().unwrap_or("").to_string();
            let extra: Vec<String> = parts.map(ToString::to_string).collect();
            if !cmd.is_empty() {
                let base = editor_basename(&cmd);
                if is_terminal_editor(&base) {
                    let mut term_args = extra;
                    match base.as_str() {
                        "helix" | "hx" => term_args.push(format!("{file_str}:{line}")),
                        _ => {
                            term_args.push(format!("+{line}"));
                            term_args.push(file_str.clone());
                        }
                    }
                    if let Some(wrapped) = wrap_in_desktop_terminal(&cmd, &term_args, &in_path) {
                        return wrapped;
                    }
                } else {
                    return format_editor_invocation(cmd, extra, &file_str, Some(line));
                }
            }
        }

        for candidate in ["zed", "cursor", "code", "code-insiders", "windsurf", "subl"] {
            if in_path(candidate) {
                return format_editor_invocation(
                    candidate.to_string(),
                    Vec::new(),
                    &file_str,
                    Some(line),
                );
            }
        }

        platform_fallback_editor(&file_str)
    }
}

fn editor_basename(cmd: &str) -> String {
    Path::new(cmd)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(cmd)
        .to_ascii_lowercase()
}

fn is_terminal_editor(base: &str) -> bool {
    matches!(
        base,
        "vi" | "vim"
            | "nvim"
            | "nano"
            | "hx"
            | "helix"
            | "emacs"
            | "kak"
            | "micro"
            | "pico"
            | "joe"
            | "ed"
    )
}

fn format_editor_invocation(
    cmd: String,
    mut args: Vec<String>,
    file_str: &str,
    line: Option<u32>,
) -> (String, Vec<String>) {
    let base = editor_basename(&cmd);
    match (base.as_str(), line) {
        (_, None) => args.push(file_str.to_string()),
        ("code" | "code-insiders" | "cursor" | "windsurf", Some(line)) => {
            args.push("--goto".to_string());
            args.push(format!("{file_str}:{line}"));
        }
        ("zed" | "subl" | "helix" | "hx", Some(line)) => {
            args.push(format!("{file_str}:{line}"));
        }
        ("vim" | "nvim" | "vi" | "nano" | "emacs" | "emacsclient", Some(line)) => {
            args.push(format!("+{line}"));
            args.push(file_str.to_string());
        }
        (_, Some(_)) => args.push(file_str.to_string()),
    }
    (cmd, args)
}

#[cfg(target_os = "macos")]
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn wrap_in_desktop_terminal<F>(
    cmd: &str,
    args: &[String],
    in_path: &F,
) -> Option<(String, Vec<String>)>
where
    F: Fn(&str) -> bool,
{
    #[cfg(target_os = "macos")]
    {
        let _ = in_path;
        let mut full = vec![shell_quote(cmd)];
        full.extend(args.iter().map(|a| shell_quote(a)));
        let joined = full.join(" ");
        let escaped = joined.replace('\\', "\\\\").replace('"', "\\\"");
        let script =
            format!("tell application \"Terminal\"\nactivate\ndo script \"{escaped}\"\nend tell");
        Some((
            "/usr/bin/osascript".to_string(),
            vec!["-e".to_string(), script],
        ))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for (term, flag) in [
            ("x-terminal-emulator", "-e"),
            ("kitty", "-e"),
            ("alacritty", "-e"),
            ("wezterm", "start"),
            ("gnome-terminal", "--"),
        ] {
            if in_path(term) {
                let mut targs = vec![flag.to_string(), cmd.to_string()];
                targs.extend(args.iter().cloned());
                return Some((term.to_string(), targs));
            }
        }
        None
    }
    #[cfg(not(unix))]
    {
        let _ = (cmd, args, in_path);
        None
    }
}

fn platform_fallback_editor(file_str: &str) -> (String, Vec<String>) {
    #[cfg(target_os = "macos")]
    {
        (
            "/usr/bin/open".to_string(),
            vec!["-t".to_string(), file_str.to_string()],
        )
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        ("xdg-open".to_string(), vec![file_str.to_string()])
    }
    #[cfg(windows)]
    {
        (
            "cmd".to_string(),
            vec![
                "/C".to_string(),
                "start".to_string(),
                String::new(),
                file_str.to_string(),
            ],
        )
    }
}

fn is_executable_in_path(bin: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return true;
        }
    }
    false
}

/// Resolves a secret specification from environment variables or macOS Keychain.
///
/// Supported formats:
/// - `"ENV_VAR_NAME"` — reads `$ENV_VAR_NAME` from the process environment.
/// - `"keychain:<service>"` — reads generic password from macOS Keychain (`/usr/bin/security`).
/// - `"keychain:<service>:<account>"` — reads generic password matching service + account on macOS.
///
/// Raw secrets are never stored in `.git/glintdiff.db`.
pub fn resolve_secret_spec(spec: &str) -> Option<String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("keychain:") {
        return read_macos_keychain(rest);
    }
    std::env::var(trimmed)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Expands `${VAR}` placeholders inside header or environment values using process environment
/// variables (leaving unmatched placeholders intact).
pub fn expand_env_placeholders(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('}') {
            let var_name = &after[..end];
            if let Ok(val) = std::env::var(var_name) {
                out.push_str(&val);
            } else {
                out.push_str("${");
                out.push_str(var_name);
                out.push('}');
            }
            rest = &after[end + 1..];
        } else {
            out.push_str("${");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(target_os = "macos")]
fn read_macos_keychain(spec: &str) -> Option<String> {
    let (service, account) = match spec.split_once(':') {
        Some((s, a)) if !a.is_empty() => (s, Some(a)),
        _ => (spec, None),
    };
    if service.is_empty() {
        return None;
    }
    let mut cmd = std::process::Command::new("/usr/bin/security");
    cmd.args(["find-generic-password", "-s", service]);
    if let Some(acct) = account {
        cmd.args(["-a", acct]);
    }
    cmd.arg("-w");
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let secret = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if secret.is_empty() {
        None
    } else {
        Some(secret)
    }
}

#[cfg(not(target_os = "macos"))]
fn read_macos_keychain(_spec: &str) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_renderer_is_automatic_unless_config_toml_names_another() {
        let absent: AppConfig = toml::from_str("[ui]\ntheme = \"light\"\n").unwrap();
        assert_eq!(absent.ui.renderer(), Renderer::Auto);
        assert_eq!(AppConfig::default().ui.renderer(), Renderer::Auto);
        for (written, renderer) in [
            ("auto", Renderer::Auto),
            ("gpu", Renderer::Gpu),
            ("cpu", Renderer::Cpu),
            (" CPU ", Renderer::Cpu),
        ] {
            let cfg: AppConfig =
                toml::from_str(&format!("[ui]\nrenderer = \"{written}\"\n")).unwrap();
            assert_eq!(cfg.ui.renderer(), renderer, "{written:?}");
            assert!(renderer_startup_warning(&cfg).is_none(), "{written:?}");
            assert!(cfg.validate(None).is_empty(), "{written:?}");
        }
    }

    #[test]
    fn an_unknown_renderer_is_reported_and_drawn_as_auto_without_failing_the_file() {
        let cfg: AppConfig =
            toml::from_str("[ui]\ntheme = \"light\"\nrenderer = \"vulkan\"\n").unwrap();
        // The rest of the file is read as written.
        assert_eq!(cfg.ui.theme, "light");
        assert_eq!(cfg.ui.renderer(), Renderer::Auto);
        let warning = renderer_startup_warning(&cfg).expect("a warning");
        assert!(warning.contains("'vulkan'"), "{warning}");
        assert!(warning.contains("[ui] renderer"), "{warning}");
        let issues = cfg.validate(None);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].field, "ui.renderer");
        // Neither Settings dialog is kept from saving the other settings by it.
        assert!(!blocks_settings_save(&issues[0]));
        // A save keeps what was written until someone picks a renderer.
        let saved = toml::to_string_pretty(&cfg).unwrap();
        assert!(saved.contains("renderer = \"vulkan\""), "{saved}");
    }

    #[test]
    fn a_renderer_that_is_not_text_is_reported_without_failing_the_file() {
        for (written, shown) in [
            ("1", "'1'"),
            ("true", "'true'"),
            ("[\"cpu\"]", "'[\"cpu\"]'"),
        ] {
            let cfg: AppConfig =
                toml::from_str(&format!("[ui]\ntheme = \"light\"\nrenderer = {written}\n"))
                    .unwrap();
            assert_eq!(cfg.ui.theme, "light");
            assert_eq!(cfg.ui.renderer(), Renderer::Auto);
            let warning = renderer_startup_warning(&cfg).expect("a warning");
            assert!(warning.contains(shown), "{warning}");
        }
    }

    #[test]
    fn automatic_is_not_written_and_a_choice_is() {
        let saved = toml::to_string_pretty(&AppConfig::default()).unwrap();
        assert!(!saved.contains("renderer"), "{saved}");
        let mut cfg = AppConfig::default();
        cfg.ui.renderer = Renderer::Cpu.key().to_string();
        let saved = toml::to_string_pretty(&cfg).unwrap();
        assert!(saved.contains("renderer = \"cpu\""), "{saved}");
        let back: AppConfig = toml::from_str(&saved).unwrap();
        assert_eq!(back.ui.renderer(), Renderer::Cpu);
    }

    #[test]
    fn parses_toml_config_with_mcp_servers() {
        let toml_str = r#"
[editor]
command = "code --goto {path}:{line}"

[diff]
context_lines = 5
ignore_whitespace = true

[github]
backend = "mcp"
mcp_server = "github"

[atlassian]
backend = "mcp"
mcp_server = "atlassian"

[mcp_servers.github]
transport = "stdio"
command = "github-mcp-server"
args = ["stdio"]

[mcp_servers.atlassian]
transport = "streamable_http"
url = "https://mcp.atlassian.com/v1/mcp"
bearer_token_env = "ATLASSIAN_MCP_TOKEN"
"#;
        let cfg: AppConfig = toml::from_str(toml_str).expect("valid config");
        assert_eq!(cfg.diff.context_lines, 5);
        assert!(cfg.diff.ignore_whitespace);
        assert_eq!(cfg.github.backend, GitHubBackend::Mcp);
        assert_eq!(cfg.atlassian.backend, AtlassianBackend::Mcp);
        assert_eq!(cfg.mcp_servers.len(), 2);

        let (cmd, args) = cfg.editor_command(Path::new("src/main.rs"), 42);
        assert_eq!(cmd, "code");
        assert_eq!(args, vec!["--goto", "src/main.rs:42"]);
    }

    #[test]
    fn missing_config_file_returns_default() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = AppConfig::load_from(&dir.path().join("nope.toml")).unwrap();
        assert_eq!(cfg, AppConfig::default());
    }

    #[test]
    fn gui_editor_prefers_explicit_config_then_gui_env_then_path_probe() {
        let mut cfg = AppConfig::default();
        cfg.editor.command = Some("zed {path}:{line}".to_string());
        let (cmd, args) =
            cfg.gui_editor_command_with(Path::new("/repo/src/lib.rs"), 12, Some("vim"), |_| false);
        assert_eq!(cmd, "zed");
        assert_eq!(args, vec!["/repo/src/lib.rs:12"]);

        let default_cfg = AppConfig::default();
        let (cmd, args) = default_cfg.gui_editor_command_with(
            Path::new("/repo/src/lib.rs"),
            7,
            Some("code"),
            |_| false,
        );
        assert_eq!(cmd, "code");
        assert_eq!(args, vec!["--goto", "/repo/src/lib.rs:7"]);

        // When no VISUAL/EDITOR is set, probe PATH for GUI editors.
        let (cmd, args) =
            default_cfg.gui_editor_command_with(Path::new("/repo/src/lib.rs"), 3, None, |bin| {
                bin == "cursor"
            });
        assert_eq!(cmd, "cursor");
        assert_eq!(args, vec!["--goto", "/repo/src/lib.rs:3"]);

        // Terminal editor in GUI mode must never spawn raw headless `vi`/`nvim`.
        let (cmd, _args) = default_cfg.gui_editor_command_with(
            Path::new("/repo/src/lib.rs"),
            9,
            Some("nvim"),
            |_| false,
        );
        assert_ne!(cmd, "nvim");
    }

    #[test]
    fn a_folder_is_opened_without_a_line() {
        let cfg = AppConfig::default();
        let (cmd, args) =
            cfg.gui_editor_folder_command_with(Path::new("/repos/linked"), None, |bin| {
                bin == "code"
            });
        assert_eq!(cmd, "code");
        assert_eq!(args, vec!["/repos/linked"]);

        // A `$VISUAL` that is a GUI editor gets the folder, not `folder:1`.
        let (cmd, args) =
            cfg.gui_editor_folder_command_with(Path::new("/repos/linked"), Some("zed"), |_| false);
        assert_eq!(cmd, "zed");
        assert_eq!(args, vec!["/repos/linked"]);

        // A configured template keeps its `{path}` and drops the line placeholder.
        let mut with_template = AppConfig::default();
        with_template.editor.command = Some("my-editor --folder {path} {line}".to_string());
        let (cmd, args) =
            with_template
                .gui_editor_folder_command_with(Path::new("/repos/linked"), None, |_| false);
        assert_eq!(cmd, "my-editor");
        assert_eq!(args, vec!["--folder", "/repos/linked"]);
    }

    #[test]
    fn a_config_file_with_the_removed_tui_spinners_key_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        for value in ["true", "false"] {
            let path = dir.path().join(format!("config-{value}.toml"));
            std::fs::write(
                &path,
                format!(
                    "[ui.animations]\nmode = \"off\"\nsmooth_scroll = false\ntui_spinners = {value}\n"
                ),
            )
            .unwrap();
            let cfg = AppConfig::load_from(&path).expect("loads with the old key");
            assert_eq!(cfg.ui.animations.mode, AnimationMode::Off);
            assert!(!cfg.ui.animations.smooth_scroll);
            assert!(cfg.ui.animations.panel_transitions);
        }
    }

    #[test]
    fn animation_config_defaults_and_reduced_motion_resolution() {
        let anim = AnimationConfig::default();
        assert_eq!(anim.mode, AnimationMode::Auto);
        assert!((anim.speed_scale - 1.0).abs() < f32::EPSILON);
        assert!(anim.panel_transitions);
        assert!(anim.modal_transitions);
        assert!(anim.smooth_scroll);
        assert!(anim.landing_highlight);

        // Auto follows OS reduced motion.
        assert!(!anim.is_reduced_motion(false));
        assert!(anim.is_reduced_motion(true));
        assert!((anim.effective_speed_scale(false) - 1.0).abs() < f32::EPSILON);
        assert!((anim.effective_speed_scale(true) - 0.0).abs() < f32::EPSILON);

        // Explicit Off forces reduced motion even when OS does not request it.
        let mut off = anim.clone();
        off.mode = AnimationMode::Off;
        assert!(off.is_reduced_motion(false));
        assert!((off.effective_speed_scale(false) - 0.0).abs() < f32::EPSILON);

        // Explicit On overrides OS reduced motion.
        let mut on = anim.clone();
        on.mode = AnimationMode::On;
        on.speed_scale = 0.5;
        assert!(!on.is_reduced_motion(true));
        assert!((on.effective_speed_scale(true) - 0.5).abs() < f32::EPSILON);

        // Speed clamping & non-finite safety.
        let mut wild = anim.clone();
        wild.speed_scale = 99.0;
        assert!((wild.clamped_speed_scale() - MAX_ANIMATION_SPEED_SCALE).abs() < f32::EPSILON);
        wild.speed_scale = -2.0;
        assert!((wild.clamped_speed_scale() - MIN_ANIMATION_SPEED_SCALE).abs() < f32::EPSILON);
        wild.speed_scale = f32::NAN;
        assert!((wild.clamped_speed_scale() - 1.0).abs() < f32::EPSILON);

        assert_eq!(AnimationConfig::speed_preset_label(0.0), "Instant");
        assert_eq!(AnimationConfig::speed_preset_label(0.5), "Fast");
        assert_eq!(AnimationConfig::speed_preset_label(1.0), "Normal");
        assert_eq!(AnimationConfig::speed_preset_label(1.5), "Relaxed");
        assert_eq!(AnimationConfig::speed_preset_label(2.0), "Slow");
        assert_eq!(AnimationConfig::speed_preset_label(1.25), "Custom");
    }

    #[test]
    fn atomic_save_and_reload_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join("nested")
            .join("glintdiff")
            .join("config.toml");

        let mut cfg = AppConfig::default();
        cfg.ui.theme = "catppuccin-mocha".to_string();
        cfg.ui.inspector_open = true;
        cfg.ui.animations.mode = AnimationMode::On;
        cfg.ui.animations.speed_scale = 0.5;
        cfg.ui.animations.smooth_scroll = false;
        cfg.diff.context_lines = 5;
        cfg.diff.ignore_whitespace = true;
        cfg.diff.soft_wrap = true;
        cfg.diff.side_by_side_min_cols = 140;
        cfg.diff.preview.markdown = crate::preview::PreviewMode::Preview;
        cfg.editor.command = Some("code --goto {path}:{line}".to_string());
        cfg.github.backend = GitHubBackend::Mcp;
        cfg.github.token_env = Some("GITHUB_TOKEN".to_string());
        cfg.atlassian.backend = AtlassianBackend::Rest;
        cfg.atlassian.base_url = Some("https://acme.atlassian.net".to_string());
        cfg.atlassian.token_env = Some("keychain:glintdiff-jira:alice".to_string());
        cfg.mcp_servers.insert(
            "github".to_string(),
            McpServerConfig::Stdio {
                command: "github-mcp-server".to_string(),
                args: vec!["stdio".to_string()],
                env: BTreeMap::new(),
            },
        );
        cfg.mcp_servers.insert(
            "atlassian".to_string(),
            McpServerConfig::StreamableHttp {
                url: "https://mcp.atlassian.com/v1/mcp".to_string(),
                bearer_token_env: Some("ATLASSIAN_MCP_TOKEN".to_string()),
                headers: BTreeMap::new(),
            },
        );

        cfg.save_to(&path).expect("atomic save succeeds");
        let reloaded = AppConfig::load_from(&path).expect("reload succeeds");
        assert_eq!(reloaded, cfg);

        // Overwrite existing file and verify no leftover temp files remain.
        cfg.diff.context_lines = 8;
        cfg.save_to(&path).expect("second atomic save succeeds");
        let reloaded2 = AppConfig::load_from(&path).expect("second reload succeeds");
        assert_eq!(reloaded2.diff.context_lines, 8);

        let entries: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(entries.len(), 1, "no temporary files left behind");
    }

    #[test]
    fn validation_rejects_out_of_bounds_and_raw_secrets() {
        let mut cfg = AppConfig::default();
        cfg.diff.context_lines = MAX_CONTEXT_LINES + 1;
        cfg.diff.side_by_side_min_cols = 40;
        cfg.ui.animations.speed_scale = 5.0;
        cfg.ui.theme = "nonexistent-theme".to_string();
        cfg.github.token_env = Some("ghp_1234567890abcdef".to_string());
        cfg.atlassian.base_url = Some("ftp://bad.example.com".to_string());
        cfg.atlassian.token_env = Some("ATATT3xFfGF0secret".to_string());
        cfg.mcp_servers.insert(
            "broken_stdio".to_string(),
            McpServerConfig::Stdio {
                command: "   ".to_string(),
                args: Vec::new(),
                env: BTreeMap::new(),
            },
        );
        cfg.mcp_servers.insert(
            "broken_http".to_string(),
            McpServerConfig::StreamableHttp {
                url: "not-a-url".to_string(),
                bearer_token_env: Some("Bearer raw-secret".to_string()),
                headers: BTreeMap::new(),
            },
        );

        let issues = cfg.validate(Some(&["dark", "light"]));
        let fields: Vec<&str> = issues.iter().map(|i| i.field.as_str()).collect();
        assert!(fields.contains(&"diff.context_lines"));
        assert!(fields.contains(&"diff.side_by_side_min_cols"));
        assert!(fields.contains(&"ui.animations.speed_scale"));
        assert!(fields.contains(&"ui.theme"));
        assert!(fields.contains(&"github.token_env"));
        assert!(fields.contains(&"atlassian.base_url"));
        assert!(fields.contains(&"atlassian.token_env"));
        assert!(fields.contains(&"mcp_servers.broken_stdio.command"));
        assert!(fields.contains(&"mcp_servers.broken_http.url"));
        assert!(fields.contains(&"mcp_servers.broken_http.bearer_token_env"));

        let dir = tempfile::tempdir().unwrap();
        let save_err = cfg.save_to(&dir.path().join("config.toml"));
        assert!(save_err.is_err(), "save_to must refuse invalid config");
    }

    #[test]
    fn assistant_config_parses_round_trips_and_rejects_raw_keys() {
        let toml_str = r#"
[assistant]
backend = "openai"
max_tool_rounds = 8

[assistant.claude_code]
model = "opus"

[assistant.anthropic]
api_key_env = "keychain:glintdiff-anthropic"
effort = "xhigh"

[assistant.openai]
api = "responses"
model = "gpt-test"
base_url = "http://localhost:11434/v1"

[assistant.openai.headers]
"X-Title" = "glintdiff"
"#;
        let cfg: AppConfig = toml::from_str(toml_str).expect("valid config");
        let a = &cfg.assistant;
        assert_eq!(a.backend, AssistantBackend::OpenAi);
        assert!(a.is_enabled());
        assert!(a.persist_history);
        assert_eq!(a.max_tool_rounds, 8);
        assert_eq!(a.claude_code.command, "claude");
        assert_eq!(a.claude_code.model.as_deref(), Some("opus"));
        assert_eq!(a.anthropic.model, DEFAULT_ANTHROPIC_MODEL);
        assert_eq!(a.anthropic.effort, AssistantEffort::Xhigh);
        assert!(a.anthropic.refusal_fallback);
        assert_eq!(a.openai.api, OpenAiApi::Responses);
        assert_eq!(a.summary(), "OpenAI-compatible · gpt-test");
        assert_eq!(a.active_api_key_spec(), Some(DEFAULT_OPENAI_API_KEY_ENV));
        assert!(cfg.validate(None).is_empty());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        cfg.save_to(&path).unwrap();
        assert_eq!(AppConfig::load_from(&path).unwrap(), cfg);

        let defaults = AssistantConfig::default();
        assert!(!defaults.is_enabled());
        assert_eq!(defaults.summary(), "Off");
        assert_eq!(defaults.active_api_key_spec(), None);

        let mut bad = AppConfig::default();
        bad.assistant.anthropic.api_key_env = Some("sk-ant-raw-secret".to_string());
        bad.assistant.openai.api_key_env = Some("sk-proj-raw".to_string());
        bad.assistant.openai.base_url = Some("localhost:11434".to_string());
        bad.assistant.anthropic.max_tokens = 10;
        bad.assistant.max_tool_rounds = 0;
        bad.assistant.claude_code.command = " ".to_string();
        bad.assistant
            .openai
            .headers
            .insert("Authorization".to_string(), "Bearer raw".to_string());
        let issues = bad.validate(None);
        let fields: Vec<&str> = issues.iter().map(|i| i.field.as_str()).collect();
        for expected in [
            "assistant.anthropic.api_key_env",
            "assistant.openai.api_key_env",
            "assistant.openai.base_url",
            "assistant.anthropic.max_tokens",
            "assistant.max_tool_rounds",
            "assistant.claude_code.command",
            "assistant.openai.headers",
        ] {
            assert!(
                fields.contains(&expected),
                "missing {expected} in {fields:?}"
            );
        }
    }

    #[test]
    fn acp_assistant_config_round_trips_and_recognizes_presets() {
        let toml_str = r#"
[assistant]
backend = "acp"

[assistant.acp]
command = "opencode   acp"
model = "anthropic/claude-sonnet-5-5"
"#;
        let cfg: AppConfig = toml::from_str(toml_str).expect("valid config");
        let a = &cfg.assistant;
        assert_eq!(a.backend, AssistantBackend::Acp);
        assert_eq!(a.acp.preset().map(|p| p.label), Some("opencode"));
        assert_eq!(a.summary(), "ACP · opencode · anthropic/claude-sonnet-5-5");
        assert_eq!(a.active_api_key_spec(), None);
        assert!(cfg.validate(None).is_empty());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        cfg.save_to(&path).unwrap();
        assert_eq!(AppConfig::load_from(&path).unwrap(), cfg);

        let mut custom = cfg.clone();
        custom.assistant.acp.command = "/opt/bin/my-agent --acp".to_string();
        custom.assistant.acp.model = None;
        assert_eq!(custom.assistant.acp.preset(), None);
        assert_eq!(custom.assistant.summary(), "ACP · my-agent");

        // GitHub Copilot CLI is offered with the option that leaves it the review tools only,
        // where GlintDiff can verify that the directory it is started in is the user's alone.
        let copilot = ACP_AGENT_PRESETS
            .iter()
            .find(|p| p.label == "GitHub Copilot");
        assert_eq!(copilot.is_some(), cfg!(unix));
        assert_eq!(
            COPILOT_ACP_COMMAND,
            "copilot --acp --stdio --available-tools=glintdiff"
        );
        if let Some(copilot) = copilot {
            assert_eq!(copilot.command, COPILOT_ACP_COMMAND);
            custom.assistant.acp.command = COPILOT_ACP_COMMAND.to_string();
            assert_eq!(custom.assistant.acp.preset(), Some(copilot));
            assert_eq!(custom.assistant.summary(), "ACP · GitHub Copilot");
            // With an option of the reviewer's own it is a custom command.
            custom.assistant.acp.command = format!("{COPILOT_ACP_COMMAND} --model gpt-5.6");
            assert_eq!(custom.assistant.acp.preset(), None);
            assert_eq!(custom.assistant.summary(), "ACP · copilot");
        }

        // An empty command only matters while the ACP backend is selected.
        custom.assistant.acp.command = "  ".to_string();
        let fields: Vec<String> = custom.validate(None).into_iter().map(|i| i.field).collect();
        assert_eq!(fields, ["assistant.acp.command"]);
        custom.assistant.backend = AssistantBackend::Off;
        assert!(custom.validate(None).is_empty());
    }

    #[test]
    fn secret_spec_status_reports_without_exposing_values() {
        assert_eq!(secret_spec_status(None), SecretStatus::Unset);
        assert_eq!(secret_spec_status(Some("   ")), SecretStatus::Unset);
        assert_eq!(
            secret_spec_status(Some("ghp_raw_token_should_be_rejected")),
            SecretStatus::Invalid
        );
        assert_eq!(
            secret_spec_status(Some("GLINTDIFF_DEFINITELY_UNSET_TEST_VAR_999")),
            SecretStatus::Missing
        );
        assert_eq!(secret_spec_status(Some("PATH")), SecretStatus::Resolved);
        assert!(validate_secret_spec("GITHUB_TOKEN").is_ok());
        assert!(validate_secret_spec("keychain:glintdiff-gh").is_ok());
        assert!(validate_secret_spec("keychain:glintdiff-gh:alice").is_ok());
        assert!(validate_secret_spec("keychain:").is_err());
        assert!(validate_secret_spec("keychain:svc:").is_err());
    }

    #[test]
    fn font_config_defaults_to_the_built_in_look() {
        let fonts = FontConfig::default();
        assert_eq!(fonts.interface.family, "");
        assert_eq!(fonts.interface.size, 12.5);
        assert_eq!(fonts.interface.line_height, 1.36);
        assert_eq!(fonts.interface.letter_spacing, 0.0);
        assert_eq!(fonts.code.family, "");
        assert_eq!(fonts.code.size, 12.0);
        assert_eq!(fonts.code.line_height, 1.42);
        assert_eq!(fonts.code.letter_spacing, 0.0);
        assert_eq!(fonts.code.bold_weight, 650);
        assert_eq!(fonts.interface.family_list(), None);
        assert_eq!(fonts.code.family_list(), None);
        assert_eq!(fonts.normalized(), fonts);
        assert!(AppConfig::default().validate(None).is_empty());

        // No `[ui.fonts]` at all, and an empty one, both mean the defaults.
        let absent: AppConfig = toml::from_str("[ui]\ntheme = \"light\"\n").unwrap();
        assert_eq!(absent.ui.fonts, fonts);
        let empty: AppConfig = toml::from_str("[ui.fonts]\n").unwrap();
        assert_eq!(empty.ui.fonts, fonts);
    }

    #[test]
    fn font_config_partial_sections_keep_defaults_for_missing_keys() {
        let cfg: AppConfig = toml::from_str(
            r#"
[ui.fonts.code]
family = "JetBrains Mono, Menlo"
size = 14

[ui.fonts.interface]
line_height = 1.5
"#,
        )
        .expect("partial font config parses");
        assert_eq!(cfg.ui.fonts.code.family, "JetBrains Mono, Menlo");
        assert_eq!(cfg.ui.fonts.code.size, 14.0);
        assert_eq!(cfg.ui.fonts.code.line_height, DEFAULT_CODE_LINE_HEIGHT);
        assert_eq!(cfg.ui.fonts.code.bold_weight, DEFAULT_CODE_BOLD_WEIGHT);
        assert_eq!(cfg.ui.fonts.interface.family, "");
        assert_eq!(cfg.ui.fonts.interface.size, DEFAULT_INTERFACE_FONT_SIZE);
        assert_eq!(cfg.ui.fonts.interface.line_height, 1.5);
        assert!(cfg.validate(None).is_empty());
    }

    #[test]
    fn font_config_round_trips_through_save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        let mut cfg = AppConfig::default();
        cfg.ui.fonts.code.family = "JetBrains Mono, Menlo".to_string();
        cfg.ui.fonts.code.size = 14.5;
        cfg.ui.fonts.code.line_height = 1.55;
        cfg.ui.fonts.code.letter_spacing = 0.3;
        cfg.ui.fonts.code.bold_weight = 700;
        cfg.ui.fonts.interface.family = "Helvetica Neue".to_string();
        cfg.ui.fonts.interface.size = 13.0;
        cfg.ui.fonts.interface.line_height = 1.4;
        cfg.ui.fonts.interface.letter_spacing = -0.2;

        cfg.save_to(&path).expect("save succeeds");
        let reloaded = AppConfig::load_from(&path).expect("reload succeeds");
        assert_eq!(reloaded, cfg);

        // Values are written as the short decimals a person would type.
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("[ui.fonts.code]"), "{raw}");
        assert!(raw.contains("[ui.fonts.interface]"), "{raw}");
        assert!(raw.contains("line_height = 1.55\n"), "{raw}");
        assert!(raw.contains("letter_spacing = -0.2\n"), "{raw}");
        assert!(raw.contains("size = 14.5\n"), "{raw}");

        // A default config round-trips too, including the off-grid default multipliers.
        let defaults = AppConfig::default();
        defaults.save_to(&path).expect("default save succeeds");
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("line_height = 1.36\n"), "{raw}");
        assert!(raw.contains("line_height = 1.42\n"), "{raw}");
        assert_eq!(AppConfig::load_from(&path).unwrap(), defaults);
    }

    #[test]
    fn font_config_clamps_out_of_range_and_non_finite_values() {
        let mut fonts = FontConfig::default();
        fonts.interface.size = 2.0;
        fonts.interface.line_height = 9.0;
        fonts.interface.letter_spacing = -40.0;
        fonts.code.size = 400.0;
        fonts.code.line_height = 0.1;
        fonts.code.letter_spacing = 40.0;
        fonts.code.bold_weight = 100;
        assert_eq!(fonts.interface.clamped_size(), MIN_INTERFACE_FONT_SIZE);
        assert_eq!(
            fonts.interface.clamped_line_height(),
            MAX_INTERFACE_LINE_HEIGHT
        );
        assert_eq!(
            fonts.interface.clamped_letter_spacing(),
            MIN_FONT_LETTER_SPACING
        );
        assert_eq!(fonts.code.clamped_size(), MAX_CODE_FONT_SIZE);
        assert_eq!(fonts.code.clamped_line_height(), MIN_CODE_LINE_HEIGHT);
        assert_eq!(fonts.code.clamped_letter_spacing(), MAX_FONT_LETTER_SPACING);
        assert_eq!(fonts.code.clamped_bold_weight(), MIN_CODE_BOLD_WEIGHT);

        // Non-finite values fall back to the default rather than an edge of the range.
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            fonts.interface.size = bad;
            fonts.interface.line_height = bad;
            fonts.interface.letter_spacing = bad;
            fonts.code.size = bad;
            fonts.code.line_height = bad;
            fonts.code.letter_spacing = bad;
            assert_eq!(fonts.interface.clamped_size(), DEFAULT_INTERFACE_FONT_SIZE);
            assert_eq!(
                fonts.interface.clamped_line_height(),
                DEFAULT_INTERFACE_LINE_HEIGHT
            );
            assert_eq!(
                fonts.interface.clamped_letter_spacing(),
                DEFAULT_FONT_LETTER_SPACING
            );
            assert_eq!(fonts.code.clamped_size(), DEFAULT_CODE_FONT_SIZE);
            assert_eq!(fonts.code.clamped_line_height(), DEFAULT_CODE_LINE_HEIGHT);
            assert_eq!(
                fonts.code.clamped_letter_spacing(),
                DEFAULT_FONT_LETTER_SPACING
            );
        }

        let normalized = fonts.normalized();
        let mut clean = AppConfig::default();
        clean.ui.fonts = normalized;
        assert!(clean.validate(None).is_empty());
    }

    #[test]
    fn font_config_validation_names_every_numeric_field() {
        let mut cfg = AppConfig::default();
        cfg.ui.fonts.interface.size = 30.0;
        cfg.ui.fonts.interface.line_height = f32::NAN;
        cfg.ui.fonts.interface.letter_spacing = 9.0;
        cfg.ui.fonts.code.size = 2.0;
        cfg.ui.fonts.code.line_height = f32::INFINITY;
        cfg.ui.fonts.code.letter_spacing = -9.0;
        cfg.ui.fonts.code.bold_weight = 1000;

        let issues = cfg.validate(None);
        let message = |field: &str| {
            issues
                .iter()
                .find(|i| i.field == field)
                .map(|i| i.message.clone())
                .unwrap_or_else(|| panic!("no issue for {field}"))
        };
        assert_eq!(
            message("ui.fonts.interface.size"),
            "must be between 9 and 24"
        );
        assert_eq!(
            message("ui.fonts.interface.line_height"),
            "must be between 1 and 2"
        );
        assert_eq!(
            message("ui.fonts.interface.letter_spacing"),
            "must be between -1 and 3"
        );
        assert_eq!(message("ui.fonts.code.size"), "must be between 8 and 32");
        assert_eq!(
            message("ui.fonts.code.line_height"),
            "must be between 1 and 2.5"
        );
        assert_eq!(
            message("ui.fonts.code.letter_spacing"),
            "must be between -1 and 3"
        );
        assert_eq!(
            message("ui.fonts.code.bold_weight"),
            "must be between 400 and 900"
        );

        let dir = tempfile::tempdir().unwrap();
        assert!(cfg.save_to(&dir.path().join("config.toml")).is_err());
    }

    #[test]
    fn font_family_is_trimmed_capped_and_never_fails_for_unknown_fonts() {
        let mut cfg = AppConfig::default();

        // A font that is not installed is fine: it falls back when rendering.
        cfg.ui.fonts.code.family = "  Definitely Not Installed Mono  ".to_string();
        assert!(cfg.validate(None).is_empty());
        assert_eq!(
            cfg.ui.fonts.code.family_list(),
            Some("Definitely Not Installed Mono")
        );
        assert_eq!(
            cfg.ui.fonts.code.normalized().family,
            "Definitely Not Installed Mono"
        );

        cfg.ui.fonts.code.family = "   ".to_string();
        assert_eq!(cfg.ui.fonts.code.family_list(), None);
        assert!(cfg.validate(None).is_empty());

        // Exactly at the cap is accepted; one more is rejected and treated as the default.
        cfg.ui.fonts.interface.family = "é".repeat(MAX_FONT_FAMILY_CHARS);
        assert!(cfg.validate(None).is_empty());
        assert!(cfg.ui.fonts.interface.family_list().is_some());
        cfg.ui.fonts.interface.family = "é".repeat(MAX_FONT_FAMILY_CHARS + 1);
        let issues = cfg.validate(None);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].field, "ui.fonts.interface.family");
        assert_eq!(
            issues[0].message,
            "font family must be at most 200 characters"
        );
        assert_eq!(cfg.ui.fonts.interface.family_list(), None);
        assert_eq!(cfg.ui.fonts.interface.normalized().family, "");

        cfg.ui.fonts.interface.family = String::new();
        cfg.ui.fonts.code.family = "Menlo\u{7}".to_string();
        let issues = cfg.validate(None);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].field, "ui.fonts.code.family");
        assert_eq!(
            issues[0].message,
            "font family cannot contain control characters"
        );
        assert_eq!(cfg.ui.fonts.code.family_list(), None);
    }

    #[test]
    fn diff_preview_table_parses_and_defaults() {
        use crate::preview::{PreviewClass, PreviewMode};

        let absent: AppConfig = toml::from_str("[diff]\ncontext_lines = 4\n").unwrap();
        assert_eq!(absent.diff.preview, PreviewDefaults::default());
        assert_eq!(
            absent.diff.preview.mode(PreviewClass::Image),
            PreviewMode::Preview
        );

        let cfg: AppConfig =
            toml::from_str("[diff.preview]\nmarkdown = \"preview\"\nimage = \"source\"\n").unwrap();
        assert_eq!(cfg.diff.preview.markdown, PreviewMode::Preview);
        assert_eq!(cfg.diff.preview.image, PreviewMode::Source);
        assert_eq!(cfg.diff.preview.svg, PreviewMode::Source);

        let saved = toml::to_string(&cfg).unwrap();
        assert!(saved.contains("[diff.preview]"), "{saved}");
        let back: AppConfig = toml::from_str(&saved).unwrap();
        assert_eq!(back.diff.preview, cfg.diff.preview);
    }

    #[test]
    fn comment_labels_load_with_invalid_entries_skipped_and_round_trip() {
        use crate::comment_labels::LabelIcon;

        let missing: AppConfig = toml::from_str("[ui]\ntheme = \"dark\"\n").unwrap();
        let (labels, warnings) = missing.comments.label_set();
        assert_eq!(labels, LabelSet::system());
        assert!(warnings.is_empty());
        assert!(!toml::to_string(&missing).unwrap().contains("[comments]"));

        let cfg: AppConfig = toml::from_str(
            r#"
            [comments]
            labels = [
              { name = "praise", icon = "star" },
              { name = "blocker", icon = "flag" },
              { name = "security", icon = "lightbulb", blocking = true },
              42,
            ]
            "#,
        )
        .unwrap();
        let (labels, warnings) = cfg.comments.label_set();
        let custom: Vec<_> = labels
            .custom()
            .iter()
            .map(|c| (c.name.as_str(), c.icon, c.blocking))
            .collect();
        assert_eq!(
            custom,
            [
                ("praise", LabelIcon::Star, false),
                ("security", LabelIcon::Lightbulb, true)
            ]
        );
        // The entry named after a system label changes nothing about it.
        assert_eq!(labels.icon("blocker"), LabelIcon::Stop);
        assert!(labels.default_blocking("blocker"));
        assert_eq!(warnings.len(), 2, "{warnings:?}");

        // Saving keeps every entry as written, also those that are left out when read.
        let saved = toml::to_string(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&saved).unwrap();
        assert_eq!(back.comments, cfg.comments);
    }

    #[test]
    fn review_queue_defaults_load_and_save_without_the_section() {
        let missing: AppConfig = toml::from_str("[ui]\ntheme = \"dark\"\n").unwrap();
        assert!(!missing.review_queue.enabled);
        assert_eq!(
            missing.review_queue.refresh_after_minutes,
            DEFAULT_REVIEW_QUEUE_REFRESH_MINUTES
        );
        assert!(missing.review_queue.views.is_empty());
        assert_eq!(missing.review_queue.effective_views(), builtin_views());
        let saved = toml::to_string(&missing).unwrap();
        assert!(!saved.contains("[review_queue]"), "{saved}");
    }

    #[test]
    fn review_queue_config_round_trips() {
        let cfg: AppConfig = toml::from_str(
            r#"
            [review_queue]
            enabled = true
            refresh_after_minutes = 15

            [[review_queue.views]]
            name = "Small and green"
            query = "review-requested:@me size:<200 ci:passing"

            [[review_queue.views]]
            name = "Mine"
            query = "author:@me"
            "#,
        )
        .unwrap();
        assert!(cfg.review_queue.enabled);
        assert_eq!(cfg.review_queue.refresh_after_minutes, 15);
        let views = cfg.review_queue.effective_views();
        assert_eq!(views.len(), 2);
        assert_eq!(views[0].name, "Small and green");
        assert_eq!(views[1].query, "author:@me");

        let saved = toml::to_string(&cfg).unwrap();
        assert!(saved.contains("[review_queue]"), "{saved}");
        let back: AppConfig = toml::from_str(&saved).unwrap();
        assert_eq!(back.review_queue, cfg.review_queue);
    }

    #[test]
    fn home_view_round_trips_and_picks_the_view_home_opens_on() {
        let defaults = ReviewQueueConfig::default();
        let usable = defaults.usable_views();
        assert_eq!(defaults.home_view_index(&usable), 0);

        let cfg: AppConfig = toml::from_str(
            r#"
            [review_queue]
            enabled = true
            home_view = "Re-review"
            "#,
        )
        .unwrap();
        let queue = &cfg.review_queue;
        let usable = queue.usable_views();
        assert_eq!(usable[queue.home_view_index(&usable)].0.name, "Re-review");
        assert!(cfg.validate(None).is_empty(), "{:?}", cfg.validate(None));
        let saved = toml::to_string(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&saved).unwrap();
        assert_eq!(back.review_queue, cfg.review_queue);

        // The defaults write nothing of their own.
        let on = AppConfig {
            review_queue: ReviewQueueConfig {
                enabled: true,
                ..ReviewQueueConfig::default()
            },
            ..AppConfig::default()
        };
        let saved = toml::to_string(&on).unwrap();
        assert!(!saved.contains("home_"), "{saved}");
    }

    #[test]
    fn a_home_view_that_no_view_is_called_warns_and_falls_back() {
        let cfg: AppConfig = toml::from_str("[review_queue]\nhome_view = \"Gone\"\n").unwrap();
        let queue = &cfg.review_queue;
        assert_eq!(queue.home_view_index(&queue.usable_views()), 0);
        let fields: Vec<String> = cfg.validate(None).into_iter().map(|i| i.field).collect();
        assert_eq!(fields, ["review_queue.home_view"]);
        // Reported at start, never blocking a save.
        assert_eq!(review_queue_startup_warnings(&cfg).len(), 1);
        assert!(!blocks_settings_save(&cfg.validate(None)[0]));
    }

    /// Settings of earlier versions: read without a word whatever they hold, and still where
    /// they were in the file after a save.
    #[test]
    fn home_settings_of_earlier_versions_load_silently_and_survive_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for (suggestions, filter) in [
            ("false", "\"repo:acme/app\""),
            ("true", "\"milestone:done\""),
            ("\"no\"", "[\"ci:\", 3]"),
        ] {
            let lines = format!(
                "home_suggestions = {suggestions}\nhome_view = \"Mine\"\nhome_filter = {filter}\n"
            );
            std::fs::write(&path, format!("[review_queue]\nenabled = true\n{lines}")).unwrap();
            let mut cfg = AppConfig::load_from(&path).unwrap();
            assert!(cfg.validate(None).is_empty(), "{:?}", cfg.validate(None));
            assert!(review_queue_startup_warnings(&cfg).is_empty());

            cfg.diff.context_lines += 1;
            cfg.save_to(&path).unwrap();
            let saved: Vec<String> = std::fs::read_to_string(&path)
                .unwrap()
                .lines()
                .filter(|line| {
                    line.starts_with("home_") || line.starts_with("    ") || *line == "]"
                })
                .map(str::to_string)
                .collect();
            let keys: Vec<&str> = saved
                .iter()
                .filter_map(|line| line.split_once(" = ").map(|(key, _)| key))
                .collect();
            assert_eq!(keys, ["home_suggestions", "home_view", "home_filter"]);
            assert_eq!(AppConfig::load_from(&path).unwrap(), cfg);
        }
        // They are kept also when nothing else of the section is set.
        std::fs::write(&path, "[review_queue]\nhome_suggestions = false\n").unwrap();
        AppConfig::load_from(&path).unwrap().save_to(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("home_suggestions = false"), "{text}");
    }

    #[test]
    fn review_queue_validation_reports_every_problem_without_failing() {
        let cfg: AppConfig = toml::from_str(
            r#"
            [review_queue]
            refresh_after_minutes = 0

            [[review_queue.views]]
            name = ""
            query = "author:@me"

            [[review_queue.views]]
            name = "Duplicated"
            query = "author:@me"

            [[review_queue.views]]
            name = "Duplicated"
            query = "author:@me"

            [[review_queue.views]]
            name = "Broken"
            query = "milestone:done"

            [[review_queue.views]]
            name = "No source"
            query = "threads:resolved"

            [[review_queue.views]]
            name = ""
            query = "milestone:done"
            "#,
        )
        .unwrap();
        let issues = cfg.validate(None);
        let messages: Vec<&str> = issues.iter().map(|issue| issue.message.as_str()).collect();
        assert!(
            messages.contains(&"refresh_after_minutes must be between 1 and 1440."),
            "{messages:?}"
        );
        assert!(messages.contains(&"A view needs a name."), "{messages:?}");
        assert!(
            messages.contains(&"The view name \"Duplicated\" is used more than once."),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|message| message
                == &"The view \"Broken\" could not be read: \"milestone:\" is not a filter \
                    GlintDiff knows."),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|message| message.contains(
                "The view \"No source\" names nothing to list. Say which pull requests to list"
            )),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|message| message
                == &"View 6 could not be read: \"milestone:\" is not a filter GlintDiff knows."),
            "{messages:?}"
        );
        assert_eq!(issues.len(), 7, "{messages:?}");

        // None of them blocks a Settings save; the start names the section that holds them.
        assert!(issues.iter().all(|issue| !blocks_settings_save(issue)));
        let warnings = review_queue_startup_warnings(&cfg);
        assert_eq!(warnings.len(), issues.len());
        for warning in &warnings {
            assert!(
                warning.ends_with("Edit [review_queue] in config.toml."),
                "{warning}"
            );
        }
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("The view \"Broken\" could not be read")),
            "{warnings:?}"
        );
    }

    #[test]
    fn only_non_review_queue_issues_block_a_save() {
        assert!(!blocks_settings_save(&ValidationIssue::new(
            "review_queue.views[0].query",
            "The view \"Broken\" could not be read: \"milestone:\" is not a filter GlintDiff knows."
        )));
        assert!(!blocks_settings_save(&ValidationIssue::new(
            "review_queue.refresh_after_minutes",
            "Refresh after minutes must be between 1 and 1440."
        )));
        assert!(blocks_settings_save(&ValidationIssue::new(
            "diff.context_lines",
            "must be between 0 and 50"
        )));
    }

    #[test]
    fn an_invalid_review_queue_does_not_block_saving_other_settings() {
        let cfg: AppConfig = toml::from_str(
            r#"
            [diff]
            context_lines = 5

            [review_queue]
            refresh_after_minutes = 0

            [[review_queue.views]]
            name = "Broken"
            query = "milestone:done"
            "#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        cfg.save_to(&path)
            .expect("the queue does not block the save");
        let reloaded = AppConfig::load_from(&path).unwrap();
        assert_eq!(reloaded, cfg);
    }

    #[test]
    fn usable_views_skip_flagged_views_and_fall_back_to_the_builtins() {
        use crate::review_queue::QueueView;

        let config = |views: Vec<QueueView>| ReviewQueueConfig {
            enabled: true,
            refresh_after_minutes: DEFAULT_REVIEW_QUEUE_REFRESH_MINUTES,
            views,
            ..ReviewQueueConfig::default()
        };
        let view = |name: &str, query: &str| QueueView {
            name: name.to_string(),
            query: query.to_string(),
        };

        // All valid: each comes back with its parsed query.
        let valid = config(vec![
            view("Needs review", "review-requested:@me"),
            view("Mine", "author:@me"),
        ]);
        let usable = valid.usable_views();
        assert_eq!(usable.len(), 2);
        assert_eq!(usable[0].0.name, "Needs review");
        assert_eq!(
            usable[1].1.source().unwrap(),
            crate::review_queue::query::Source::Search(crate::review_queue::query::HostSearch {
                terms: vec![crate::review_queue::query::HostTerm {
                    negated: false,
                    kind: crate::review_queue::query::HostTermKind::Author(
                        crate::review_queue::query::UserRef::Me
                    ),
                }],
            })
        );

        // Mixed: only the usable views are listed.
        let mixed = config(vec![
            view("Good", "author:@me"),
            view("Broken", "milestone:done"),
            view("No source", "threads:resolved"),
        ]);
        let usable = mixed.usable_views();
        assert_eq!(usable.len(), 1);
        assert_eq!(usable[0].0.name, "Good");

        // None usable: the built-ins are listed instead.
        let broken = config(vec![view("Broken", "milestone:done")]);
        let usable = broken.usable_views();
        assert_eq!(usable.len(), builtin_views().len());
        assert_eq!(
            usable
                .iter()
                .map(|(view, _)| view.name.as_str())
                .collect::<Vec<_>>(),
            builtin_views()
                .iter()
                .map(|view| view.name.as_str())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_keys_settings_groups_under_general_and_review_queue_keep_their_tables() {
        // Settings sections are a grouping of the dialog only: a file written before the
        // General section existed reads the same, and a save writes the same tables and keys.
        let text = r#"
[ui]
theme = "nord"
remember_recent_repositories = false
terminal_mouse = false

[updates]
check = "auto"
channel = "prerelease"

[review_queue]
enabled = true
refresh_after_minutes = 30
"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, text).unwrap();
        let cfg = AppConfig::load_from(&path).expect("an older file loads");
        assert_eq!(cfg.ui.theme, "nord");
        assert!(!cfg.ui.remember_recent_repositories);
        assert!(!cfg.ui.terminal_mouse);
        assert_eq!(cfg.updates.check, UpdateCheckMode::Auto);
        assert_eq!(cfg.updates.channel, UpdateChannel::Prerelease);
        assert!(cfg.review_queue.enabled);
        assert_eq!(cfg.review_queue.refresh_after_minutes, 30);

        cfg.save_to(&path).expect("save succeeds");
        assert_eq!(AppConfig::load_from(&path).unwrap(), cfg);
        let saved: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let key = |table: &str, key: &str| saved.get(table).and_then(|t| t.get(key)).cloned();
        assert_eq!(
            key("ui", "remember_recent_repositories"),
            Some(toml::Value::Boolean(false))
        );
        assert_eq!(
            key("ui", "terminal_mouse"),
            Some(toml::Value::Boolean(false))
        );
        assert_eq!(
            key("updates", "check"),
            Some(toml::Value::String("auto".to_string()))
        );
        assert_eq!(
            key("updates", "channel"),
            Some(toml::Value::String("prerelease".to_string()))
        );
        assert_eq!(
            key("review_queue", "enabled"),
            Some(toml::Value::Boolean(true))
        );
        assert_eq!(
            key("review_queue", "refresh_after_minutes"),
            Some(toml::Value::Integer(30))
        );
        assert!(saved.get("general").is_none());
    }
}
