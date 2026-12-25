//! Unified semantic theme and color palette schema shared across `glintdiff` (TUI)
//! and `glintdiff-gui` (Rune desktop).
//!
//! Supports:
//! - Curated built-in presets: `dark`, `black`, `light`, `high-contrast-dark`, `high-contrast-light`,
//!   `colorblind-dark`, `colorblind-light`, `catppuccin-mocha`, `catppuccin-latte`,
//!   `tokyo-night`, `nord`, `gruvbox-dark`, `dracula`, `solarized-dark`, and `solarized-light`
//!   (plus `"auto"` appearance resolution).
//! - User-defined custom themes loaded from `themes/<name>.toml` in the configuration
//!   directory ([`crate::config_paths`]) and/or inline `[themes.<name>]` tables in
//!   `config.toml`.
//! - Partial inline color overrides via `[ui.theme_overrides]` in `config.toml`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::ast::SyntaxTokenKind;
use crate::classify::TriageBucket;
use crate::comment_labels::SystemLabel;
use crate::config::AppConfig;
use crate::config_paths::ConfigPaths;
use crate::error::{CoreError, Result};
use crate::markdown::AlertKind;
use crate::store::DerivedStatus;

/// Curated display ordering of built-in theme identifiers.
pub const BUILTIN_THEME_IDS: &[&str] = &[
    "dark",
    "black",
    "light",
    "high-contrast-dark",
    "high-contrast-light",
    "colorblind-dark",
    "colorblind-light",
    "catppuccin-mocha",
    "catppuccin-latte",
    "tokyo-night",
    "nord",
    "gruvbox-dark",
    "dracula",
    "solarized-dark",
    "solarized-light",
];

/// 24-bit sRGB color serialized as `"#rrggbb"` in TOML/JSON.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub const fn from_hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xff) as u8,
            g: ((hex >> 8) & 0xff) as u8,
            b: (hex & 0xff) as u8,
        }
    }

    /// Parses `"#RRGGBB"`, `"RRGGBB"`, `"#RGB"`, or `"RGB"` (case-insensitive).
    pub fn parse_hex(input: &str) -> Result<Self> {
        let raw = input.trim();
        let hex = raw.strip_prefix('#').unwrap_or(raw);
        match hex.len() {
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16)
                    .map_err(|_| CoreError::Config(format!("invalid hex color '{raw}'")))?;
                let g = u8::from_str_radix(&hex[2..4], 16)
                    .map_err(|_| CoreError::Config(format!("invalid hex color '{raw}'")))?;
                let b = u8::from_str_radix(&hex[4..6], 16)
                    .map_err(|_| CoreError::Config(format!("invalid hex color '{raw}'")))?;
                Ok(Self { r, g, b })
            }
            3 => {
                let expand = |s: &str| -> Result<u8> {
                    let nibble = u8::from_str_radix(s, 16)
                        .map_err(|_| CoreError::Config(format!("invalid hex color '{raw}'")))?;
                    Ok((nibble << 4) | nibble)
                };
                Ok(Self {
                    r: expand(&hex[0..1])?,
                    g: expand(&hex[1..2])?,
                    b: expand(&hex[2..3])?,
                })
            }
            _ => Err(CoreError::Config(format!(
                "invalid hex color '{raw}' (expected #RRGGBB or #RGB)"
            ))),
        }
    }

    /// Formats the color as lowercase `#rrggbb`.
    pub fn to_hex_string(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    /// Computes WCAG 2.1 relative luminance in `0.0..=1.0`.
    pub fn relative_luminance(self) -> f32 {
        let lin = |c: u8| {
            let v = c as f32 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    /// Computes WCAG 2.1 contrast ratio against `other` (`1.0..=21.0`).
    pub fn contrast_ratio(self, other: Self) -> f32 {
        let l1 = self.relative_luminance();
        let l2 = other.relative_luminance();
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// Returns `self` blended `amount` of the way towards `other` (`0.0` = `self`, `1.0` = `other`).
    #[must_use]
    pub fn mix(self, other: Self, amount: f32) -> Self {
        mix(self, other, amount)
    }
}

impl fmt::Display for Rgb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

impl Serialize for Rgb {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex_string())
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Rgb::parse_hex(&s).map_err(de::Error::custom)
    }
}

/// Base appearance polarity of a theme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeAppearance {
    #[default]
    Dark,
    Light,
}

impl ThemeAppearance {
    pub const fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

/// Surface, border, text, accent, and semantic status colors for UI chrome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChromePalette {
    pub bg: Rgb,
    pub panel: Rgb,
    pub bar: Rgb,
    pub border: Rgb,
    pub border_subtle: Rgb,
    pub border_focus: Rgb,
    pub ink: Rgb,
    pub ink_secondary: Rgb,
    pub muted: Rgb,
    pub hover: Rgb,
    pub selected_bg: Rgb,
    pub accent: Rgb,
    pub accent_secondary: Rgb,
    pub on_accent: Rgb,
    pub good: Rgb,
    pub warn: Rgb,
    pub crit: Rgb,
    pub info: Rgb,
    pub scrim: Rgb,
}

/// Diff row backgrounds, intra-line emphasis, hunk headers, and inline comment surface colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffPalette {
    pub add_bg: Rgb,
    pub add_emph_bg: Rgb,
    pub add_sign: Rgb,
    pub del_bg: Rgb,
    pub del_emph_bg: Rgb,
    pub del_sign: Rgb,
    pub hunk_bg: Rgb,
    pub hunk_fg: Rgb,
    pub comment_bg: Rgb,
    /// The outline of a comment card in the diff, one colour for every label: at least 3:1
    /// against the background of the pane, so a card stands out in every theme.
    pub comment_border: Rgb,
    /// The outline of the card of a pull request thread from GitHub: at least 3:1 against the
    /// background of the pane, like `comment_border`, and another colour than it, so the
    /// host's comments are told from the reviewer's own at a glance.
    pub github_border: Rgb,
    pub cursor_bg: Rgb,
}

/// The colours of the blame gutter's age bars, one per [`BlameAge`](crate::blame::BlameAge)
/// bucket, and the one a line that is not committed yet draws.
///
/// A theme derives them from its accent unless it sets them: the newest lines take the accent,
/// and each older bucket is a step further towards the pane's background, down to a floor that
/// still has 3:1 contrast. The steps are taken in contrast, so the buckets stay distinct and
/// in order in every built-in preset (colourblind ones included). A standalone custom theme
/// derives the colours it does not set from its own chrome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BlamePalette {
    pub fresh: Rgb,
    pub recent: Rgb,
    pub month: Rgb,
    pub year: Rgb,
    pub older: Rgb,
    /// A line of the working tree that no commit has yet.
    pub uncommitted: Rgb,
}

impl BlamePalette {
    /// The palette of a theme that sets none of its own: one heat gradient from the theme's
    /// accent down to a 3:1 floor against the pane's background, and the working tree in the
    /// theme's warning colour. The five steps are spaced in contrast, not in mix, so adjacent
    /// buckets differ and the order never inverts.
    pub fn from_chrome(chrome: &ChromePalette) -> Self {
        let readable = readable_on(chrome.accent, chrome.bg, chrome.ink, 3.0);
        // A faint accent leaves too little room between the 3:1 floor and the top of the
        // ramp for four visible steps: lift the top towards the ink colour until it does.
        let fresh = readable_on(readable, chrome.bg, chrome.ink, MIN_BLAME_TOP_CONTRAST);
        let top = fresh.contrast_ratio(chrome.bg).max(3.0);
        let step = |amount: f32| contrast_toward(fresh, chrome.bg, top - (top - 3.0) * amount);
        Self {
            fresh,
            recent: step(0.25),
            month: step(0.5),
            year: step(0.75),
            older: step(1.0),
            uncommitted: readable_on(chrome.warn, chrome.bg, chrome.ink, 3.0),
        }
    }
}

/// The least contrast the newest blame bar is given, so four steps can fit between it and the
/// 3:1 floor even in a theme whose accent is barely readable.
const MIN_BLAME_TOP_CONTRAST: f32 = 3.9;

/// `color` moved towards `background` until its contrast against it is `target` (1.0–21.0).
/// Mixing towards the background lowers the contrast monotonically, so bisection finds the
/// one point that has the asked-for contrast.
fn contrast_toward(color: Rgb, background: Rgb, target: f32) -> Rgb {
    let target = target.clamp(1.0, 21.0);
    let mut near = 0.0f32;
    let mut far = 1.0f32;
    for _ in 0..24 {
        let middle = (near + far) / 2.0;
        if mix(color, background, middle).contrast_ratio(background) > target {
            near = middle;
        } else {
            far = middle;
        }
    }
    // `near` is the last mix that is still above the target: rounding cannot leave a step
    // below the 3:1 floor.
    let _ = far;
    mix(color, background, near)
}

/// `color` moved `amount` of the way to `other` (0.0 is `color`, 1.0 is `other`).
fn mix(color: Rgb, other: Rgb, amount: f32) -> Rgb {
    let amount = amount.clamp(0.0, 1.0);
    let channel = |a: u8, b: u8| {
        (a as f32 + (b as f32 - a as f32) * amount)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Rgb {
        r: channel(color.r, other.r),
        g: channel(color.g, other.g),
        b: channel(color.b, other.b),
    }
}

/// `color` moved towards `ink` until it has at least `ratio` contrast against `bg`, so a mark
/// stays visible in a theme whose accents are faint.
fn readable_on(color: Rgb, bg: Rgb, ink: Rgb, ratio: f32) -> Rgb {
    if color.contrast_ratio(bg) >= ratio {
        return color;
    }
    let mut out = color;
    for step in 1..=10 {
        out = mix(color, ink, step as f32 / 10.0);
        if out.contrast_ratio(bg) >= ratio {
            break;
        }
    }
    out
}

impl Default for BlamePalette {
    /// The dark theme's semantic colours, for a theme table that sets only some of them.
    fn default() -> Self {
        Self {
            fresh: Rgb::from_hex(0x6aa5f8),
            recent: Rgb::from_hex(0x62d0e0),
            month: Rgb::from_hex(0x3fb950),
            year: Rgb::from_hex(0xc792ea),
            older: Rgb::from_hex(0x7e8596),
            uncommitted: Rgb::from_hex(0xe3b341),
        }
    }
}

/// The colours of the groups the changed files are sorted into, for what is not reviewed yet:
/// the parts of the bar over the files and the mark beside a group's name.
///
/// They are calm, and none is the colour of a state (reviewed, look again) or of a comment's
/// mark. Every preset sets its own; a standalone custom theme takes the ones of the preset it
/// starts from, moved towards its ink until they show on its surfaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupPalette {
    pub source: Rgb,
    pub tests: Rgb,
    pub config: Rgb,
    pub docs: Rgb,
    /// Generated files, lockfiles and binaries: the greyest of them.
    pub generated: Rgb,
}

impl GroupPalette {
    /// These colours with at least 3:1 on every surface of `chrome` a group is shown on.
    fn readable_in(self, chrome: &ChromePalette) -> Self {
        let on_all = |color: Rgb| {
            [chrome.bar, chrome.panel, chrome.bg]
                .into_iter()
                .fold(color, |color, on| readable_on(color, on, chrome.ink, 3.0))
        };
        Self {
            source: on_all(self.source),
            tests: on_all(self.tests),
            config: on_all(self.config),
            docs: on_all(self.docs),
            generated: on_all(self.generated),
        }
    }
}

impl Default for GroupPalette {
    /// The dark theme's, for a theme table that sets only some of them.
    fn default() -> Self {
        Self {
            source: Rgb::from_hex(0x6c80bb),
            tests: Rgb::from_hex(0x2d7f94),
            config: Rgb::from_hex(0x986045),
            docs: Rgb::from_hex(0x7f6675),
            generated: Rgb::from_hex(0x868686),
        }
    }
}

/// Review status badge colors (`Unreviewed`, `Reviewed`, `Stale`, `Flagged`, `Question`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusPalette {
    pub unreviewed: Rgb,
    pub reviewed: Rgb,
    pub stale: Rgb,
    pub flagged: Rgb,
    pub question: Rgb,
}

/// Review comment label colors: the four system labels (`blocker`, `change`, `question`,
/// `nit`), `custom` for any other label, and optional colours of custom labels by name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagPalette {
    pub blocker: Rgb,
    pub change: Rgb,
    pub question: Rgb,
    pub nit: Rgb,
    /// The colour of `comment`, the label that asks for nothing.
    pub comment: Rgb,
    /// The colour of a label that is not a system label and has no colour of its own here.
    pub custom: Rgb,
    /// Colours of custom labels by name (`praise = "#…"`). A system label's name here is never
    /// used: those four have their own slots.
    #[serde(default, flatten)]
    pub named: BTreeMap<String, Rgb>,
}

/// Syntax highlighting palette shared between `SyntaxTokenKind` (TUI) and `rune_kit::syntax` (GUI).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyntaxPalette {
    pub keyword: Rgb,
    pub string: Rgb,
    pub number: Rgb,
    pub comment: Rgb,
    #[serde(rename = "type")]
    pub type_name: Rgb,
    pub function: Rgb,
    pub property: Rgb,
    pub attribute: Rgb,
    pub operator: Rgb,
    pub constant: Rgb,
    pub regex: Rgb,
    pub punctuation: Rgb,
    pub variable: Rgb,
    pub parameter: Rgb,
    pub heading: Rgb,
    pub plain: Rgb,
}

impl SyntaxPalette {
    /// Maps a `glintdiff-core` `SyntaxTokenKind` to its semantic color.
    pub const fn color_for_token(&self, kind: SyntaxTokenKind) -> Rgb {
        match kind {
            SyntaxTokenKind::Keyword => self.keyword,
            SyntaxTokenKind::String => self.string,
            SyntaxTokenKind::Number => self.number,
            SyntaxTokenKind::Comment => self.comment,
            SyntaxTokenKind::Type => self.type_name,
            SyntaxTokenKind::Function => self.function,
            SyntaxTokenKind::Attribute => self.attribute,
            SyntaxTokenKind::Operator => self.operator,
            SyntaxTokenKind::Constant => self.constant,
            SyntaxTokenKind::Punctuation => self.punctuation,
            SyntaxTokenKind::Plain => self.plain,
        }
    }
}

/// Complete resolved theme used by both `glintdiff` (TUI) and `glintdiff-gui` (Rune desktop).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Theme {
    pub id: String,
    pub label: String,
    pub appearance: ThemeAppearance,
    pub chrome: ChromePalette,
    pub diff: DiffPalette,
    pub blame: BlamePalette,
    pub groups: GroupPalette,
    pub status: StatusPalette,
    pub tags: TagPalette,
    pub syntax: SyntaxPalette,
}

impl Theme {
    /// Returns true if the theme has a dark polarity.
    pub const fn is_dark(&self) -> bool {
        self.appearance.is_dark()
    }

    /// Returns a compact short label suitable for tight toolbar pills.
    pub fn short_label(&self) -> &str {
        match self.id.as_str() {
            "dark" => "Dark",
            "black" => "Black",
            "light" => "Light",
            "high-contrast-dark" => "HC Dark",
            "high-contrast-light" => "HC Light",
            "colorblind-dark" => "CB Dark",
            "colorblind-light" => "CB Light",
            "catppuccin-mocha" => "Mocha",
            "catppuccin-latte" => "Latte",
            "tokyo-night" => "Tokyo",
            "nord" => "Nord",
            "gruvbox-dark" => "Gruvbox",
            "dracula" => "Dracula",
            "solarized-dark" => "Sol Dark",
            "solarized-light" => "Sol Light",
            _ => self.label.as_str(),
        }
    }

    /// Resolves a review status badge color.
    pub const fn status_color(&self, status: DerivedStatus) -> Rgb {
        match status {
            DerivedStatus::Unreviewed => self.status.unreviewed,
            DerivedStatus::Reviewed => self.status.reviewed,
            DerivedStatus::Stale => self.status.stale,
            DerivedStatus::Flagged => self.status.flagged,
            DerivedStatus::Question => self.status.question,
        }
    }

    /// The colour of a comment label: a system label's own slot, then the theme's colour for
    /// that name, then `custom`.
    pub fn tag_color(&self, label: &str) -> Rgb {
        match SystemLabel::from_name(label) {
            Some(SystemLabel::Blocker) => self.tags.blocker,
            Some(SystemLabel::Change) => self.tags.change,
            Some(SystemLabel::Question) => self.tags.question,
            Some(SystemLabel::Nit) => self.tags.nit,
            Some(SystemLabel::Comment) => self.tags.comment,
            None => self
                .tags
                .named
                .get(label)
                .copied()
                .unwrap_or(self.tags.custom),
        }
    }

    /// The colour of an alert's bar and title. The five kinds take five semantic colours
    /// every theme has, and they differ in every built-in preset; the title says the kind
    /// where colour cannot.
    pub const fn alert_color(&self, kind: AlertKind) -> Rgb {
        match kind {
            AlertKind::Note => self.chrome.info,
            AlertKind::Tip => self.chrome.good,
            AlertKind::Important => self.chrome.accent_secondary,
            AlertKind::Warning => self.chrome.warn,
            AlertKind::Caution => self.chrome.crit,
        }
    }

    /// The colour of a group of changed files. The files to look at again have the colour of
    /// that state.
    pub const fn group_color(&self, group: TriageBucket) -> Rgb {
        match group {
            TriageBucket::StaleOrFlagged => self.chrome.warn,
            TriageBucket::Source => self.groups.source,
            TriageBucket::Tests => self.groups.tests,
            TriageBucket::ConfigAndBuild => self.groups.config,
            TriageBucket::Docs => self.groups.docs,
            TriageBucket::GeneratedOrBinary => self.groups.generated,
        }
    }

    /// The colour of a blame age bar.
    pub const fn blame_color(&self, age: crate::blame::BlameAge) -> Rgb {
        match age {
            crate::blame::BlameAge::Fresh => self.blame.fresh,
            crate::blame::BlameAge::Recent => self.blame.recent,
            crate::blame::BlameAge::Month => self.blame.month,
            crate::blame::BlameAge::Year => self.blame.year,
            crate::blame::BlameAge::Older => self.blame.older,
        }
    }

    /// Resolves a `tree-sitter` syntax token color.
    pub const fn syntax_color(&self, kind: SyntaxTokenKind) -> Rgb {
        self.syntax.color_for_token(kind)
    }

    /// Looks up a built-in theme preset by identifier or common alias.
    pub fn builtin(id: &str) -> Option<Self> {
        match normalize_builtin_alias(id) {
            "dark" => Some(Self::dark()),
            "black" => Some(Self::black()),
            "light" => Some(Self::light()),
            "high-contrast-dark" => Some(Self::high_contrast_dark()),
            "high-contrast-light" => Some(Self::high_contrast_light()),
            "colorblind-dark" => Some(Self::colorblind_dark()),
            "colorblind-light" => Some(Self::colorblind_light()),
            "catppuccin-mocha" => Some(Self::catppuccin_mocha()),
            "catppuccin-latte" => Some(Self::catppuccin_latte()),
            "tokyo-night" => Some(Self::tokyo_night()),
            "nord" => Some(Self::nord()),
            "gruvbox-dark" => Some(Self::gruvbox_dark()),
            "dracula" => Some(Self::dracula()),
            "solarized-dark" => Some(Self::solarized_dark()),
            "solarized-light" => Some(Self::solarized_light()),
            _ => None,
        }
    }

    /// Curated default dark theme ("Glint Dark").
    pub fn dark() -> Self {
        let chrome = ChromePalette {
            bg: Rgb::from_hex(0x1b1e24),
            panel: Rgb::from_hex(0x16191f),
            bar: Rgb::from_hex(0x12141a),
            border: Rgb::from_hex(0x313640),
            border_subtle: Rgb::from_hex(0x262a33),
            border_focus: Rgb::from_hex(0x6aa5f8),
            ink: Rgb::from_hex(0xdde1ea),
            ink_secondary: Rgb::from_hex(0xb4bac7),
            muted: Rgb::from_hex(0x7e8596),
            hover: Rgb::from_hex(0x272b34),
            selected_bg: Rgb::from_hex(0x243859),
            accent: Rgb::from_hex(0x6aa5f8),
            accent_secondary: Rgb::from_hex(0xc792ea),
            on_accent: Rgb::from_hex(0x0c0e12),
            good: Rgb::from_hex(0x3fb950),
            warn: Rgb::from_hex(0xe3b341),
            crit: Rgb::from_hex(0xf85149),
            info: Rgb::from_hex(0x62d0e0),
            scrim: Rgb::from_hex(0x090b10),
        };
        Self {
            id: "dark".to_string(),
            label: "Glint Dark".to_string(),
            appearance: ThemeAppearance::Dark,
            chrome,
            blame: BlamePalette::from_chrome(&chrome),
            groups: GroupPalette {
                source: Rgb::from_hex(0x6c80bb),
                tests: Rgb::from_hex(0x2d7f94),
                config: Rgb::from_hex(0x986045),
                docs: Rgb::from_hex(0x7f6675),
                generated: Rgb::from_hex(0x868686),
            },
            diff: DiffPalette {
                add_bg: Rgb::from_hex(0x193124),
                add_emph_bg: Rgb::from_hex(0x285a3a),
                add_sign: chrome.good,
                del_bg: Rgb::from_hex(0x3b1d22),
                del_emph_bg: Rgb::from_hex(0x6d2b35),
                del_sign: chrome.crit,
                hunk_bg: Rgb::from_hex(0x21293a),
                hunk_fg: chrome.info,
                comment_bg: Rgb::from_hex(0x252438),
                comment_border: Rgb::from_hex(0x676878),
                github_border: chrome.accent,
                cursor_bg: Rgb::from_hex(0x2c3448),
            },
            status: StatusPalette {
                unreviewed: chrome.muted,
                reviewed: chrome.good,
                stale: chrome.warn,
                flagged: chrome.crit,
                question: chrome.accent_secondary,
            },
            tags: TagPalette {
                blocker: chrome.crit,
                change: chrome.warn,
                question: chrome.accent_secondary,
                nit: chrome.info,
                comment: chrome.muted,
                custom: chrome.good,
                named: BTreeMap::new(),
            },
            syntax: SyntaxPalette {
                keyword: Rgb::from_hex(0xc792ea),
                string: Rgb::from_hex(0xa6e3a1),
                number: Rgb::from_hex(0xfab387),
                comment: Rgb::from_hex(0x6e7686),
                type_name: Rgb::from_hex(0x74c7ec),
                function: Rgb::from_hex(0x89b4fa),
                property: Rgb::from_hex(0xf38ba8),
                attribute: Rgb::from_hex(0xf9e2af),
                operator: Rgb::from_hex(0x94e2d5),
                constant: Rgb::from_hex(0xdcaeef),
                regex: Rgb::from_hex(0xf5c2e7),
                punctuation: Rgb::from_hex(0x9399b2),
                variable: chrome.ink,
                parameter: Rgb::from_hex(0xeba0ac),
                heading: Rgb::from_hex(0x89b4fa),
                plain: chrome.ink,
            },
        }
    }

    /// Glint Dark on pure black ("Glint Black"), for OLED screens and dark rooms: the window,
    /// the file navigator, the diff and the side panel on `#000`, the bars, cards and hunk
    /// headers a step above it. Text, accents, labels and syntax keep Glint Dark's colours,
    /// which all read at 4.5:1 or more against black.
    pub fn black() -> Self {
        let mut theme = Self::dark();
        theme.id = "black".to_string();
        theme.label = "Glint Black".to_string();
        let chrome = &mut theme.chrome;
        chrome.bg = Rgb::from_hex(0x000000);
        chrome.panel = Rgb::from_hex(0x000000);
        chrome.bar = Rgb::from_hex(0x0b0c0f);
        // Panes and dialogs are black on black, so their borders carry the edges.
        chrome.border = Rgb::from_hex(0x3a3f4a);
        chrome.border_subtle = Rgb::from_hex(0x1a1d23);
        chrome.hover = Rgb::from_hex(0x16181d);
        chrome.selected_bg = Rgb::from_hex(0x1c2d4a);
        chrome.on_accent = Rgb::from_hex(0x000000);
        chrome.scrim = Rgb::from_hex(0x000000);
        theme.diff = DiffPalette {
            add_bg: Rgb::from_hex(0x0f2418),
            add_emph_bg: Rgb::from_hex(0x1f4a2f),
            add_sign: theme.chrome.good,
            del_bg: Rgb::from_hex(0x2e1418),
            del_emph_bg: Rgb::from_hex(0x5c2129),
            del_sign: theme.chrome.crit,
            hunk_bg: Rgb::from_hex(0x111827),
            hunk_fg: theme.chrome.info,
            comment_bg: Rgb::from_hex(0x15141f),
            comment_border: Rgb::from_hex(0x595a64),
            github_border: theme.chrome.accent,
            cursor_bg: Rgb::from_hex(0x232c3d),
        };
        theme
    }

    /// Curated default light theme ("Glint Light").
    pub fn light() -> Self {
        let chrome = ChromePalette {
            bg: Rgb::from_hex(0xffffff),
            panel: Rgb::from_hex(0xf5f6f8),
            bar: Rgb::from_hex(0xecedf0),
            border: Rgb::from_hex(0xd8dbe2),
            border_subtle: Rgb::from_hex(0xe6e8ee),
            border_focus: Rgb::from_hex(0x1f64c7),
            ink: Rgb::from_hex(0x1c2026),
            ink_secondary: Rgb::from_hex(0x464c59),
            muted: Rgb::from_hex(0x6f7685),
            hover: Rgb::from_hex(0xe9ebf0),
            selected_bg: Rgb::from_hex(0xdbe8fc),
            accent: Rgb::from_hex(0x1f64c7),
            accent_secondary: Rgb::from_hex(0x8839ef),
            on_accent: Rgb::from_hex(0xffffff),
            good: Rgb::from_hex(0x1a7f37),
            warn: Rgb::from_hex(0xb56700),
            crit: Rgb::from_hex(0xcf222e),
            info: Rgb::from_hex(0x04788e),
            scrim: Rgb::from_hex(0x0a0d14),
        };
        Self {
            id: "light".to_string(),
            label: "Glint Light".to_string(),
            appearance: ThemeAppearance::Light,
            chrome,
            blame: BlamePalette::from_chrome(&chrome),
            groups: GroupPalette {
                source: Rgb::from_hex(0x4d6fb1),
                tests: Rgb::from_hex(0x0091af),
                config: Rgb::from_hex(0x69433b),
                docs: Rgb::from_hex(0x94618d),
                generated: Rgb::from_hex(0x7d858d),
            },
            diff: DiffPalette {
                add_bg: Rgb::from_hex(0xe6ffec),
                add_emph_bg: Rgb::from_hex(0xabf2bc),
                add_sign: chrome.good,
                del_bg: Rgb::from_hex(0xffebe9),
                del_emph_bg: Rgb::from_hex(0xffc1ba),
                del_sign: chrome.crit,
                hunk_bg: Rgb::from_hex(0xeef5ff),
                hunk_fg: chrome.accent,
                comment_bg: Rgb::from_hex(0xf3f0ff),
                comment_border: Rgb::from_hex(0x92929d),
                github_border: chrome.accent,
                cursor_bg: Rgb::from_hex(0xdbe8fc),
            },
            status: StatusPalette {
                unreviewed: chrome.muted,
                reviewed: chrome.good,
                stale: chrome.warn,
                flagged: chrome.crit,
                question: chrome.accent_secondary,
            },
            tags: TagPalette {
                blocker: chrome.crit,
                change: chrome.warn,
                question: chrome.accent_secondary,
                nit: chrome.info,
                comment: chrome.muted,
                custom: chrome.good,
                named: BTreeMap::new(),
            },
            syntax: SyntaxPalette {
                keyword: Rgb::from_hex(0x8839ef),
                string: Rgb::from_hex(0x2f7d32),
                number: Rgb::from_hex(0xc75b00),
                comment: Rgb::from_hex(0x7c828d),
                type_name: Rgb::from_hex(0x04788e),
                function: Rgb::from_hex(0x1d4ed8),
                property: Rgb::from_hex(0xbe185d),
                attribute: Rgb::from_hex(0x9a6700),
                operator: Rgb::from_hex(0x0f766e),
                constant: Rgb::from_hex(0x7e22ce),
                regex: Rgb::from_hex(0xb4236c),
                punctuation: Rgb::from_hex(0x646a74),
                variable: chrome.ink,
                parameter: Rgb::from_hex(0x9f1239),
                heading: Rgb::from_hex(0x1d4ed8),
                plain: chrome.ink,
            },
        }
    }

    /// High-contrast dark theme meeting WCAG AAA body text contrast on pure black surfaces.
    pub fn high_contrast_dark() -> Self {
        let chrome = ChromePalette {
            bg: Rgb::from_hex(0x000000),
            panel: Rgb::from_hex(0x0a0c10),
            bar: Rgb::from_hex(0x05070a),
            border: Rgb::from_hex(0x8b949e),
            border_subtle: Rgb::from_hex(0x525964),
            border_focus: Rgb::from_hex(0x79c0ff),
            ink: Rgb::from_hex(0xffffff),
            ink_secondary: Rgb::from_hex(0xe6edf3),
            muted: Rgb::from_hex(0xb1bac4),
            hover: Rgb::from_hex(0x1c2128),
            selected_bg: Rgb::from_hex(0x1f4b82),
            accent: Rgb::from_hex(0x79c0ff),
            accent_secondary: Rgb::from_hex(0xe2b3ff),
            on_accent: Rgb::from_hex(0x000000),
            good: Rgb::from_hex(0x56d364),
            warn: Rgb::from_hex(0xffd33d),
            crit: Rgb::from_hex(0xff7b72),
            info: Rgb::from_hex(0x76e3ea),
            scrim: Rgb::from_hex(0x000000),
        };
        Self {
            id: "high-contrast-dark".to_string(),
            label: "High Contrast Dark".to_string(),
            appearance: ThemeAppearance::Dark,
            chrome,
            blame: BlamePalette::from_chrome(&chrome),
            groups: GroupPalette {
                source: Rgb::from_hex(0x6282b4),
                tests: Rgb::from_hex(0x19a8bb),
                config: Rgb::from_hex(0xaf6e4b),
                docs: Rgb::from_hex(0x97748b),
                generated: Rgb::from_hex(0x979797),
            },
            diff: DiffPalette {
                add_bg: Rgb::from_hex(0x0c381c),
                add_emph_bg: Rgb::from_hex(0x1c6b36),
                add_sign: chrome.good,
                del_bg: Rgb::from_hex(0x4b1118),
                del_emph_bg: Rgb::from_hex(0x8f1f2b),
                del_sign: chrome.crit,
                hunk_bg: Rgb::from_hex(0x122644),
                hunk_fg: chrome.info,
                comment_bg: Rgb::from_hex(0x1e1b38),
                comment_border: chrome.border,
                github_border: chrome.accent,
                cursor_bg: Rgb::from_hex(0x1f4b82),
            },
            status: StatusPalette {
                unreviewed: chrome.muted,
                reviewed: chrome.good,
                stale: chrome.warn,
                flagged: chrome.crit,
                question: chrome.accent_secondary,
            },
            tags: TagPalette {
                blocker: chrome.crit,
                change: chrome.warn,
                question: chrome.accent_secondary,
                nit: chrome.info,
                comment: chrome.muted,
                custom: chrome.good,
                named: BTreeMap::new(),
            },
            syntax: SyntaxPalette {
                keyword: Rgb::from_hex(0xe2b3ff),
                string: Rgb::from_hex(0x7ee787),
                number: Rgb::from_hex(0xffb86c),
                comment: Rgb::from_hex(0x9ea7b3),
                type_name: Rgb::from_hex(0x76e3ea),
                function: Rgb::from_hex(0x79c0ff),
                property: Rgb::from_hex(0xff9bce),
                attribute: Rgb::from_hex(0xffe066),
                operator: Rgb::from_hex(0x8cf5e5),
                constant: Rgb::from_hex(0xf2ccff),
                regex: Rgb::from_hex(0xffaad5),
                punctuation: Rgb::from_hex(0xd0d7de),
                variable: chrome.ink,
                parameter: Rgb::from_hex(0xffb4c6),
                heading: Rgb::from_hex(0x79c0ff),
                plain: chrome.ink,
            },
        }
    }

    /// High-contrast light theme meeting WCAG AAA body text contrast on pure white surfaces.
    pub fn high_contrast_light() -> Self {
        let chrome = ChromePalette {
            bg: Rgb::from_hex(0xffffff),
            panel: Rgb::from_hex(0xf2f4f7),
            bar: Rgb::from_hex(0xe7ebf0),
            border: Rgb::from_hex(0x3c434d),
            border_subtle: Rgb::from_hex(0x6e7781),
            border_focus: Rgb::from_hex(0x0550ae),
            ink: Rgb::from_hex(0x000000),
            ink_secondary: Rgb::from_hex(0x1f2328),
            muted: Rgb::from_hex(0x424a53),
            hover: Rgb::from_hex(0xdce2ea),
            selected_bg: Rgb::from_hex(0xb6d7ff),
            accent: Rgb::from_hex(0x0550ae),
            accent_secondary: Rgb::from_hex(0x6639ba),
            on_accent: Rgb::from_hex(0xffffff),
            good: Rgb::from_hex(0x116329),
            warn: Rgb::from_hex(0x7d4e00),
            crit: Rgb::from_hex(0xa40e26),
            info: Rgb::from_hex(0x035b6b),
            scrim: Rgb::from_hex(0x000000),
        };
        Self {
            id: "high-contrast-light".to_string(),
            label: "High Contrast Light".to_string(),
            appearance: ThemeAppearance::Light,
            chrome,
            blame: BlamePalette::from_chrome(&chrome),
            groups: GroupPalette {
                source: Rgb::from_hex(0x214e87),
                tests: Rgb::from_hex(0x2d6b7f),
                config: Rgb::from_hex(0x4f271d),
                docs: Rgb::from_hex(0x653c69),
                generated: Rgb::from_hex(0x38424b),
            },
            diff: DiffPalette {
                add_bg: Rgb::from_hex(0xdafbe1),
                add_emph_bg: Rgb::from_hex(0x82e596),
                add_sign: chrome.good,
                del_bg: Rgb::from_hex(0xffebe9),
                del_emph_bg: Rgb::from_hex(0xffaba8),
                del_sign: chrome.crit,
                hunk_bg: Rgb::from_hex(0xddf4ff),
                hunk_fg: chrome.accent,
                comment_bg: Rgb::from_hex(0xede7ff),
                comment_border: chrome.border,
                github_border: chrome.accent,
                cursor_bg: Rgb::from_hex(0xb6d7ff),
            },
            status: StatusPalette {
                unreviewed: chrome.muted,
                reviewed: chrome.good,
                stale: chrome.warn,
                flagged: chrome.crit,
                question: chrome.accent_secondary,
            },
            tags: TagPalette {
                blocker: chrome.crit,
                change: chrome.warn,
                question: chrome.accent_secondary,
                nit: chrome.info,
                comment: chrome.muted,
                custom: chrome.good,
                named: BTreeMap::new(),
            },
            syntax: SyntaxPalette {
                keyword: Rgb::from_hex(0x5b21b6),
                string: Rgb::from_hex(0x116329),
                number: Rgb::from_hex(0x953800),
                comment: Rgb::from_hex(0x4a525c),
                type_name: Rgb::from_hex(0x035b6b),
                function: Rgb::from_hex(0x0550ae),
                property: Rgb::from_hex(0x9d174d),
                attribute: Rgb::from_hex(0x7d4e00),
                operator: Rgb::from_hex(0x0b5b54),
                constant: Rgb::from_hex(0x581c87),
                regex: Rgb::from_hex(0x86198f),
                punctuation: Rgb::from_hex(0x2c333b),
                variable: chrome.ink,
                parameter: Rgb::from_hex(0x881337),
                heading: Rgb::from_hex(0x0550ae),
                plain: chrome.ink,
            },
        }
    }

    /// Colorblind-safe dark theme (Okabe-Ito inspired blue/orange diff palette for
    /// deuteranopia & protanopia, avoiding red/green confusion).
    pub fn colorblind_dark() -> Self {
        let chrome = ChromePalette {
            bg: Rgb::from_hex(0x181c24),
            panel: Rgb::from_hex(0x13171e),
            bar: Rgb::from_hex(0x0f1218),
            border: Rgb::from_hex(0x333b4a),
            border_subtle: Rgb::from_hex(0x252b36),
            border_focus: Rgb::from_hex(0x56b4e9),
            ink: Rgb::from_hex(0xe4e8f0),
            ink_secondary: Rgb::from_hex(0xb8c0cf),
            muted: Rgb::from_hex(0x828b9e),
            hover: Rgb::from_hex(0x242a36),
            selected_bg: Rgb::from_hex(0x253852),
            accent: Rgb::from_hex(0x56b4e9),
            accent_secondary: Rgb::from_hex(0xcc79a7),
            on_accent: Rgb::from_hex(0x0a0d12),
            good: Rgb::from_hex(0x56b4e9),
            warn: Rgb::from_hex(0xf0e442),
            crit: Rgb::from_hex(0xe69f00),
            info: Rgb::from_hex(0x88ccee),
            scrim: Rgb::from_hex(0x080a0f),
        };
        Self {
            id: "colorblind-dark".to_string(),
            label: "Colorblind Safe Dark".to_string(),
            appearance: ThemeAppearance::Dark,
            chrome,
            blame: BlamePalette::from_chrome(&chrome),
            groups: GroupPalette {
                source: Rgb::from_hex(0x7c74b4),
                tests: Rgb::from_hex(0x578c8f),
                config: Rgb::from_hex(0x9e735c),
                docs: Rgb::from_hex(0x95538f),
                generated: Rgb::from_hex(0x6a6a6a),
            },
            diff: DiffPalette {
                add_bg: Rgb::from_hex(0x122a40),
                add_emph_bg: Rgb::from_hex(0x1e4d78),
                add_sign: Rgb::from_hex(0x56b4e9),
                del_bg: Rgb::from_hex(0x3d2310),
                del_emph_bg: Rgb::from_hex(0x754218),
                del_sign: Rgb::from_hex(0xe69f00),
                hunk_bg: Rgb::from_hex(0x222638),
                hunk_fg: chrome.info,
                comment_bg: Rgb::from_hex(0x2a2135),
                comment_border: Rgb::from_hex(0x696575),
                github_border: chrome.accent,
                cursor_bg: Rgb::from_hex(0x2d3a52),
            },
            status: StatusPalette {
                unreviewed: chrome.muted,
                reviewed: Rgb::from_hex(0x56b4e9),
                stale: Rgb::from_hex(0xf0e442),
                flagged: Rgb::from_hex(0xe69f00),
                question: Rgb::from_hex(0xcc79a7),
            },
            tags: TagPalette {
                blocker: Rgb::from_hex(0xe69f00),
                change: Rgb::from_hex(0xf0e442),
                question: Rgb::from_hex(0xcc79a7),
                nit: Rgb::from_hex(0x56b4e9),
                comment: chrome.muted,
                custom: Rgb::from_hex(0x009e73),
                named: BTreeMap::new(),
            },
            syntax: SyntaxPalette {
                keyword: Rgb::from_hex(0xcc79a7),
                string: Rgb::from_hex(0x88ccee),
                number: Rgb::from_hex(0xf0e442),
                comment: Rgb::from_hex(0x7a8396),
                type_name: Rgb::from_hex(0x56b4e9),
                function: Rgb::from_hex(0x99ccff),
                property: Rgb::from_hex(0xeeaacc),
                attribute: Rgb::from_hex(0xe69f00),
                operator: Rgb::from_hex(0xb8dcff),
                constant: Rgb::from_hex(0xddaa33),
                regex: Rgb::from_hex(0xeebbcc),
                punctuation: Rgb::from_hex(0x9aa3b8),
                variable: chrome.ink,
                parameter: Rgb::from_hex(0xf0c27b),
                heading: Rgb::from_hex(0x56b4e9),
                plain: chrome.ink,
            },
        }
    }

    /// Colorblind-safe light theme (Okabe-Ito inspired blue/orange diff palette on light surfaces).
    pub fn colorblind_light() -> Self {
        let chrome = ChromePalette {
            bg: Rgb::from_hex(0xffffff),
            panel: Rgb::from_hex(0xf4f6f9),
            bar: Rgb::from_hex(0xe9edf3),
            border: Rgb::from_hex(0xcbd2dd),
            border_subtle: Rgb::from_hex(0xe2e7ef),
            border_focus: Rgb::from_hex(0x0072b2),
            ink: Rgb::from_hex(0x161b22),
            ink_secondary: Rgb::from_hex(0x3e4654),
            muted: Rgb::from_hex(0x636c7b),
            hover: Rgb::from_hex(0xe4eaf2),
            selected_bg: Rgb::from_hex(0xd6ebff),
            accent: Rgb::from_hex(0x0072b2),
            accent_secondary: Rgb::from_hex(0x9e3c78),
            on_accent: Rgb::from_hex(0xffffff),
            good: Rgb::from_hex(0x0072b2),
            warn: Rgb::from_hex(0x9a6700),
            crit: Rgb::from_hex(0xd55e00),
            info: Rgb::from_hex(0x006299),
            scrim: Rgb::from_hex(0x0a0d14),
        };
        Self {
            id: "colorblind-light".to_string(),
            label: "Colorblind Safe Light".to_string(),
            appearance: ThemeAppearance::Light,
            chrome,
            blame: BlamePalette::from_chrome(&chrome),
            groups: GroupPalette {
                source: Rgb::from_hex(0x59467a),
                tests: Rgb::from_hex(0x387e6f),
                config: Rgb::from_hex(0x6b4533),
                docs: Rgb::from_hex(0xa0798d),
                generated: Rgb::from_hex(0x5b6165),
            },
            diff: DiffPalette {
                add_bg: Rgb::from_hex(0xe1f1ff),
                add_emph_bg: Rgb::from_hex(0xa8d5ff),
                add_sign: Rgb::from_hex(0x0072b2),
                del_bg: Rgb::from_hex(0xfff0e0),
                del_emph_bg: Rgb::from_hex(0xffcfa0),
                del_sign: Rgb::from_hex(0xd55e00),
                hunk_bg: Rgb::from_hex(0xf0ecf9),
                hunk_fg: chrome.accent,
                comment_bg: Rgb::from_hex(0xf8edf5),
                comment_border: Rgb::from_hex(0x97939a),
                github_border: chrome.accent,
                cursor_bg: Rgb::from_hex(0xd6ebff),
            },
            status: StatusPalette {
                unreviewed: chrome.muted,
                reviewed: Rgb::from_hex(0x0072b2),
                stale: Rgb::from_hex(0x9a6700),
                flagged: Rgb::from_hex(0xd55e00),
                question: Rgb::from_hex(0x9e3c78),
            },
            tags: TagPalette {
                blocker: Rgb::from_hex(0xd55e00),
                change: Rgb::from_hex(0x9a6700),
                question: Rgb::from_hex(0x9e3c78),
                nit: Rgb::from_hex(0x0072b2),
                comment: chrome.muted,
                custom: Rgb::from_hex(0x009e73),
                named: BTreeMap::new(),
            },
            syntax: SyntaxPalette {
                keyword: Rgb::from_hex(0x9e3c78),
                string: Rgb::from_hex(0x0072b2),
                number: Rgb::from_hex(0xb84c00),
                comment: Rgb::from_hex(0x6b7280),
                type_name: Rgb::from_hex(0x005b8f),
                function: Rgb::from_hex(0x004e98),
                property: Rgb::from_hex(0x8c2d64),
                attribute: Rgb::from_hex(0x9a6700),
                operator: Rgb::from_hex(0x006680),
                constant: Rgb::from_hex(0x7a3470),
                regex: Rgb::from_hex(0xa3336e),
                punctuation: Rgb::from_hex(0x525b68),
                variable: chrome.ink,
                parameter: Rgb::from_hex(0x9c4200),
                heading: Rgb::from_hex(0x0072b2),
                plain: chrome.ink,
            },
        }
    }

    /// Catppuccin Mocha dark theme.
    pub fn catppuccin_mocha() -> Self {
        let chrome = ChromePalette {
            bg: Rgb::from_hex(0x1e1e2e),
            panel: Rgb::from_hex(0x181825),
            bar: Rgb::from_hex(0x11111b),
            border: Rgb::from_hex(0x45475a),
            border_subtle: Rgb::from_hex(0x313244),
            border_focus: Rgb::from_hex(0x89b4fa),
            ink: Rgb::from_hex(0xcdd6f4),
            ink_secondary: Rgb::from_hex(0xa6adc8),
            muted: Rgb::from_hex(0x7f849c),
            hover: Rgb::from_hex(0x313244),
            selected_bg: Rgb::from_hex(0x2a3554),
            accent: Rgb::from_hex(0x89b4fa),
            accent_secondary: Rgb::from_hex(0xcba6f7),
            on_accent: Rgb::from_hex(0x11111b),
            good: Rgb::from_hex(0xa6e3a1),
            warn: Rgb::from_hex(0xf9e2af),
            crit: Rgb::from_hex(0xf38ba8),
            info: Rgb::from_hex(0x89dceb),
            scrim: Rgb::from_hex(0x11111b),
        };
        Self {
            id: "catppuccin-mocha".to_string(),
            label: "Catppuccin Mocha".to_string(),
            appearance: ThemeAppearance::Dark,
            chrome,
            blame: BlamePalette::from_chrome(&chrome),
            groups: GroupPalette {
                source: Rgb::from_hex(0x5c84bd),
                tests: Rgb::from_hex(0x427575),
                config: Rgb::from_hex(0x896552),
                docs: Rgb::from_hex(0xa36196),
                generated: Rgb::from_hex(0x868686),
            },
            diff: DiffPalette {
                add_bg: Rgb::from_hex(0x23352f),
                add_emph_bg: Rgb::from_hex(0x335546),
                add_sign: chrome.good,
                del_bg: Rgb::from_hex(0x3b2434),
                del_emph_bg: Rgb::from_hex(0x69344c),
                del_sign: chrome.crit,
                hunk_bg: Rgb::from_hex(0x252841),
                hunk_fg: chrome.info,
                comment_bg: Rgb::from_hex(0x2a263f),
                comment_border: Rgb::from_hex(0x686984),
                github_border: chrome.accent,
                cursor_bg: Rgb::from_hex(0x313244),
            },
            status: StatusPalette {
                unreviewed: chrome.muted,
                reviewed: chrome.good,
                stale: chrome.warn,
                flagged: chrome.crit,
                question: chrome.accent_secondary,
            },
            tags: TagPalette {
                blocker: chrome.crit,
                change: chrome.warn,
                question: chrome.accent_secondary,
                nit: chrome.info,
                comment: chrome.muted,
                custom: chrome.good,
                named: BTreeMap::new(),
            },
            syntax: SyntaxPalette {
                keyword: Rgb::from_hex(0xcba6f7),
                string: Rgb::from_hex(0xa6e3a1),
                number: Rgb::from_hex(0xfab387),
                comment: Rgb::from_hex(0x6c7086),
                type_name: Rgb::from_hex(0xf9e2af),
                function: Rgb::from_hex(0x89b4fa),
                property: Rgb::from_hex(0xb4befe),
                attribute: Rgb::from_hex(0xf9e2af),
                operator: Rgb::from_hex(0x89dceb),
                constant: Rgb::from_hex(0xfab387),
                regex: Rgb::from_hex(0xf5c2e7),
                punctuation: Rgb::from_hex(0x9399b2),
                variable: chrome.ink,
                parameter: Rgb::from_hex(0xeba0ac),
                heading: Rgb::from_hex(0x89b4fa),
                plain: chrome.ink,
            },
        }
    }

    /// Catppuccin Latte light theme.
    pub fn catppuccin_latte() -> Self {
        let chrome = ChromePalette {
            bg: Rgb::from_hex(0xeff1f5),
            panel: Rgb::from_hex(0xe6e9ef),
            bar: Rgb::from_hex(0xdce0e8),
            border: Rgb::from_hex(0xbcc0cc),
            border_subtle: Rgb::from_hex(0xccd0da),
            border_focus: Rgb::from_hex(0x1e66f5),
            ink: Rgb::from_hex(0x4c4f69),
            ink_secondary: Rgb::from_hex(0x5c5f77),
            muted: Rgb::from_hex(0x6c6f85),
            hover: Rgb::from_hex(0xdce0e8),
            selected_bg: Rgb::from_hex(0xd1dff8),
            accent: Rgb::from_hex(0x1e66f5),
            accent_secondary: Rgb::from_hex(0x8839ef),
            on_accent: Rgb::from_hex(0xeff1f5),
            good: Rgb::from_hex(0x40a02b),
            warn: Rgb::from_hex(0xdf8e1d),
            crit: Rgb::from_hex(0xd20f39),
            info: Rgb::from_hex(0x04a5e5),
            scrim: Rgb::from_hex(0x11111b),
        };
        Self {
            id: "catppuccin-latte".to_string(),
            label: "Catppuccin Latte".to_string(),
            appearance: ThemeAppearance::Light,
            chrome,
            blame: BlamePalette::from_chrome(&chrome),
            groups: GroupPalette {
                source: Rgb::from_hex(0x5b77c2),
                tests: Rgb::from_hex(0x15859f),
                config: Rgb::from_hex(0x886351),
                docs: Rgb::from_hex(0x925e88),
                generated: Rgb::from_hex(0x7b7b7b),
            },
            diff: DiffPalette {
                add_bg: Rgb::from_hex(0xdff1df),
                add_emph_bg: Rgb::from_hex(0xb2dfaf),
                add_sign: chrome.good,
                del_bg: Rgb::from_hex(0xf6dfe4),
                del_emph_bg: Rgb::from_hex(0xebb2bf),
                del_sign: chrome.crit,
                hunk_bg: Rgb::from_hex(0xdfe8f7),
                hunk_fg: chrome.accent,
                comment_bg: Rgb::from_hex(0xe8e2f5),
                comment_border: Rgb::from_hex(0x8988a0),
                github_border: chrome.accent,
                cursor_bg: Rgb::from_hex(0xd1dff8),
            },
            status: StatusPalette {
                unreviewed: chrome.muted,
                reviewed: chrome.good,
                stale: chrome.warn,
                flagged: chrome.crit,
                question: chrome.accent_secondary,
            },
            tags: TagPalette {
                blocker: chrome.crit,
                change: chrome.warn,
                question: chrome.accent_secondary,
                nit: Rgb::from_hex(0x209fb5),
                comment: chrome.muted,
                custom: chrome.good,
                named: BTreeMap::new(),
            },
            syntax: SyntaxPalette {
                keyword: Rgb::from_hex(0x8839ef),
                string: Rgb::from_hex(0x40a02b),
                number: Rgb::from_hex(0xfe640b),
                comment: Rgb::from_hex(0x7c7f93),
                type_name: Rgb::from_hex(0xdf8e1d),
                function: Rgb::from_hex(0x1e66f5),
                property: Rgb::from_hex(0x7287fd),
                attribute: Rgb::from_hex(0xdf8e1d),
                operator: Rgb::from_hex(0x04a5e5),
                constant: Rgb::from_hex(0xfe640b),
                regex: Rgb::from_hex(0xea76cb),
                punctuation: Rgb::from_hex(0x6c6f85),
                variable: chrome.ink,
                parameter: Rgb::from_hex(0xe64553),
                heading: Rgb::from_hex(0x1e66f5),
                plain: chrome.ink,
            },
        }
    }

    /// Tokyo Night dark theme.
    pub fn tokyo_night() -> Self {
        let chrome = ChromePalette {
            bg: Rgb::from_hex(0x1a1b26),
            panel: Rgb::from_hex(0x16161e),
            bar: Rgb::from_hex(0x13141c),
            border: Rgb::from_hex(0x3b4261),
            border_subtle: Rgb::from_hex(0x292e42),
            border_focus: Rgb::from_hex(0x7aa2f7),
            ink: Rgb::from_hex(0xc0caf5),
            ink_secondary: Rgb::from_hex(0xa9b1d6),
            muted: Rgb::from_hex(0x737aa2),
            hover: Rgb::from_hex(0x24283b),
            selected_bg: Rgb::from_hex(0x283457),
            accent: Rgb::from_hex(0x7aa2f7),
            accent_secondary: Rgb::from_hex(0xbb9af7),
            on_accent: Rgb::from_hex(0x15161e),
            good: Rgb::from_hex(0x9ece6a),
            warn: Rgb::from_hex(0xe0af68),
            crit: Rgb::from_hex(0xf7768e),
            info: Rgb::from_hex(0x7dcfff),
            scrim: Rgb::from_hex(0x0f1017),
        };
        Self {
            id: "tokyo-night".to_string(),
            label: "Tokyo Night".to_string(),
            appearance: ThemeAppearance::Dark,
            chrome,
            blame: BlamePalette::from_chrome(&chrome),
            groups: GroupPalette {
                source: Rgb::from_hex(0x6385bd),
                tests: Rgb::from_hex(0x0e7686),
                config: Rgb::from_hex(0xae6f4e),
                docs: Rgb::from_hex(0x915a6b),
                generated: Rgb::from_hex(0x7f7f7f),
            },
            diff: DiffPalette {
                add_bg: Rgb::from_hex(0x20303b),
                add_emph_bg: Rgb::from_hex(0x2f534c),
                add_sign: chrome.good,
                del_bg: Rgb::from_hex(0x37222c),
                del_emph_bg: Rgb::from_hex(0x6b2f43),
                del_sign: chrome.crit,
                hunk_bg: Rgb::from_hex(0x222943),
                hunk_fg: chrome.info,
                comment_bg: Rgb::from_hex(0x24233b),
                comment_border: Rgb::from_hex(0x626685),
                github_border: chrome.accent,
                cursor_bg: Rgb::from_hex(0x292e42),
            },
            status: StatusPalette {
                unreviewed: chrome.muted,
                reviewed: chrome.good,
                stale: chrome.warn,
                flagged: chrome.crit,
                question: chrome.accent_secondary,
            },
            tags: TagPalette {
                blocker: chrome.crit,
                change: chrome.warn,
                question: chrome.accent_secondary,
                nit: chrome.info,
                comment: chrome.muted,
                custom: chrome.good,
                named: BTreeMap::new(),
            },
            syntax: SyntaxPalette {
                keyword: Rgb::from_hex(0xbb9af7),
                string: Rgb::from_hex(0x9ece6a),
                number: Rgb::from_hex(0xff9e64),
                comment: Rgb::from_hex(0x565f89),
                type_name: Rgb::from_hex(0x2ac3de),
                function: Rgb::from_hex(0x7aa2f7),
                property: Rgb::from_hex(0x73daca),
                attribute: Rgb::from_hex(0xe0af68),
                operator: Rgb::from_hex(0x89ddff),
                constant: Rgb::from_hex(0xff9e64),
                regex: Rgb::from_hex(0xb4f9f8),
                punctuation: Rgb::from_hex(0x89ddff),
                variable: chrome.ink,
                parameter: Rgb::from_hex(0xe0af68),
                heading: Rgb::from_hex(0x7aa2f7),
                plain: chrome.ink,
            },
        }
    }

    /// Nord arctic dark theme.
    pub fn nord() -> Self {
        let chrome = ChromePalette {
            bg: Rgb::from_hex(0x2e3440),
            panel: Rgb::from_hex(0x292e39),
            bar: Rgb::from_hex(0x242933),
            border: Rgb::from_hex(0x4c566a),
            border_subtle: Rgb::from_hex(0x3b4252),
            border_focus: Rgb::from_hex(0x88c0d0),
            ink: Rgb::from_hex(0xeceff4),
            ink_secondary: Rgb::from_hex(0xd8dee9),
            muted: Rgb::from_hex(0x818ba0),
            hover: Rgb::from_hex(0x3b4252),
            selected_bg: Rgb::from_hex(0x37475e),
            accent: Rgb::from_hex(0x88c0d0),
            accent_secondary: Rgb::from_hex(0xb48ead),
            on_accent: Rgb::from_hex(0x242933),
            good: Rgb::from_hex(0xa3be8c),
            warn: Rgb::from_hex(0xebcb8b),
            crit: Rgb::from_hex(0xbf616a),
            info: Rgb::from_hex(0x8fbcbb),
            scrim: Rgb::from_hex(0x1e222a),
        };
        Self {
            id: "nord".to_string(),
            label: "Nord".to_string(),
            appearance: ThemeAppearance::Dark,
            chrome,
            blame: BlamePalette::from_chrome(&chrome),
            groups: GroupPalette {
                source: Rgb::from_hex(0x5e88bf),
                tests: Rgb::from_hex(0x63a09f),
                config: Rgb::from_hex(0xcf8a44),
                docs: Rgb::from_hex(0xa966ac),
                generated: Rgb::from_hex(0x748289),
            },
            diff: DiffPalette {
                add_bg: Rgb::from_hex(0x303f39),
                add_emph_bg: Rgb::from_hex(0x45604d),
                add_sign: chrome.good,
                del_bg: Rgb::from_hex(0x433039),
                del_emph_bg: Rgb::from_hex(0x703f49),
                del_sign: chrome.crit,
                hunk_bg: Rgb::from_hex(0x354053),
                hunk_fg: chrome.accent,
                comment_bg: Rgb::from_hex(0x383649),
                comment_border: Rgb::from_hex(0x7c7c8a),
                github_border: chrome.accent,
                cursor_bg: Rgb::from_hex(0x434c5e),
            },
            status: StatusPalette {
                unreviewed: chrome.muted,
                reviewed: chrome.good,
                stale: chrome.warn,
                flagged: chrome.crit,
                question: chrome.accent_secondary,
            },
            tags: TagPalette {
                blocker: chrome.crit,
                change: chrome.warn,
                question: chrome.accent_secondary,
                nit: chrome.accent,
                comment: chrome.muted,
                custom: chrome.good,
                named: BTreeMap::new(),
            },
            syntax: SyntaxPalette {
                keyword: Rgb::from_hex(0x81a1c1),
                string: Rgb::from_hex(0xa3be8c),
                number: Rgb::from_hex(0xb48ead),
                comment: Rgb::from_hex(0x7b88a1),
                type_name: Rgb::from_hex(0x8fbcbb),
                function: Rgb::from_hex(0x88c0d0),
                property: Rgb::from_hex(0xd8dee9),
                attribute: Rgb::from_hex(0xebcb8b),
                operator: Rgb::from_hex(0x81a1c1),
                constant: Rgb::from_hex(0xd08770),
                regex: Rgb::from_hex(0xebcb8b),
                punctuation: Rgb::from_hex(0xb8c2d3),
                variable: chrome.ink,
                parameter: Rgb::from_hex(0xd8dee9),
                heading: Rgb::from_hex(0x88c0d0),
                plain: chrome.ink,
            },
        }
    }

    /// Gruvbox Dark warm retro theme.
    pub fn gruvbox_dark() -> Self {
        let chrome = ChromePalette {
            bg: Rgb::from_hex(0x282828),
            panel: Rgb::from_hex(0x1d2021),
            bar: Rgb::from_hex(0x17191a),
            border: Rgb::from_hex(0x504945),
            border_subtle: Rgb::from_hex(0x3c3836),
            border_focus: Rgb::from_hex(0x83a598),
            ink: Rgb::from_hex(0xebdbb2),
            ink_secondary: Rgb::from_hex(0xd5c4a1),
            muted: Rgb::from_hex(0xa89984),
            hover: Rgb::from_hex(0x3c3836),
            selected_bg: Rgb::from_hex(0x374542),
            accent: Rgb::from_hex(0x83a598),
            accent_secondary: Rgb::from_hex(0xd3869b),
            on_accent: Rgb::from_hex(0x1d2021),
            good: Rgb::from_hex(0xb8bb26),
            warn: Rgb::from_hex(0xfabd2f),
            crit: Rgb::from_hex(0xfb4934),
            info: Rgb::from_hex(0x8ec07c),
            scrim: Rgb::from_hex(0x121314),
        };
        Self {
            id: "gruvbox-dark".to_string(),
            label: "Gruvbox Dark".to_string(),
            appearance: ThemeAppearance::Dark,
            chrome,
            blame: BlamePalette::from_chrome(&chrome),
            groups: GroupPalette {
                source: Rgb::from_hex(0x5677b0),
                tests: Rgb::from_hex(0x149db1),
                config: Rgb::from_hex(0xa16458),
                docs: Rgb::from_hex(0x9e5f92),
                generated: Rgb::from_hex(0x848484),
            },
            diff: DiffPalette {
                add_bg: Rgb::from_hex(0x2c3624),
                add_emph_bg: Rgb::from_hex(0x4b5c2d),
                add_sign: chrome.good,
                del_bg: Rgb::from_hex(0x422422),
                del_emph_bg: Rgb::from_hex(0x7c322c),
                del_sign: chrome.crit,
                hunk_bg: Rgb::from_hex(0x2b3638),
                hunk_fg: chrome.accent,
                comment_bg: Rgb::from_hex(0x382c36),
                comment_border: Rgb::from_hex(0x7c6f65),
                github_border: chrome.accent,
                cursor_bg: Rgb::from_hex(0x3c3836),
            },
            status: StatusPalette {
                unreviewed: chrome.muted,
                reviewed: chrome.good,
                stale: chrome.warn,
                flagged: chrome.crit,
                question: chrome.accent_secondary,
            },
            tags: TagPalette {
                blocker: chrome.crit,
                change: chrome.warn,
                question: chrome.accent_secondary,
                nit: chrome.accent,
                comment: chrome.muted,
                custom: chrome.good,
                named: BTreeMap::new(),
            },
            syntax: SyntaxPalette {
                keyword: Rgb::from_hex(0xfb4934),
                string: Rgb::from_hex(0xb8bb26),
                number: Rgb::from_hex(0xd3869b),
                comment: Rgb::from_hex(0x928374),
                type_name: Rgb::from_hex(0xfabd2f),
                function: Rgb::from_hex(0x8ec07c),
                property: Rgb::from_hex(0x83a598),
                attribute: Rgb::from_hex(0xfe8019),
                operator: Rgb::from_hex(0xfe8019),
                constant: Rgb::from_hex(0xd3869b),
                regex: Rgb::from_hex(0x8ec07c),
                punctuation: Rgb::from_hex(0xbdae93),
                variable: chrome.ink,
                parameter: Rgb::from_hex(0x83a598),
                heading: Rgb::from_hex(0xb8bb26),
                plain: chrome.ink,
            },
        }
    }

    /// Dracula dark theme.
    pub fn dracula() -> Self {
        let chrome = ChromePalette {
            bg: Rgb::from_hex(0x282a36),
            panel: Rgb::from_hex(0x21222c),
            bar: Rgb::from_hex(0x191a21),
            border: Rgb::from_hex(0x44475a),
            border_subtle: Rgb::from_hex(0x343746),
            border_focus: Rgb::from_hex(0xbd93f9),
            ink: Rgb::from_hex(0xf8f8f2),
            ink_secondary: Rgb::from_hex(0xd8d8e6),
            muted: Rgb::from_hex(0x8c96bf),
            hover: Rgb::from_hex(0x343746),
            selected_bg: Rgb::from_hex(0x3c365c),
            accent: Rgb::from_hex(0xbd93f9),
            accent_secondary: Rgb::from_hex(0xff79c6),
            on_accent: Rgb::from_hex(0x191a21),
            good: Rgb::from_hex(0x50fa7b),
            warn: Rgb::from_hex(0xf1fa8c),
            crit: Rgb::from_hex(0xff5555),
            info: Rgb::from_hex(0x8be9fd),
            scrim: Rgb::from_hex(0x111217),
        };
        Self {
            id: "dracula".to_string(),
            label: "Dracula".to_string(),
            appearance: ThemeAppearance::Dark,
            chrome,
            blame: BlamePalette::from_chrome(&chrome),
            groups: GroupPalette {
                source: Rgb::from_hex(0x6c88c2),
                tests: Rgb::from_hex(0x6a9d9b),
                config: Rgb::from_hex(0xb08777),
                docs: Rgb::from_hex(0xa1719e),
                generated: Rgb::from_hex(0x797979),
            },
            diff: DiffPalette {
                add_bg: Rgb::from_hex(0x213c2e),
                add_emph_bg: Rgb::from_hex(0x2e6645),
                add_sign: chrome.good,
                del_bg: Rgb::from_hex(0x44252d),
                del_emph_bg: Rgb::from_hex(0x7c3441),
                del_sign: chrome.crit,
                hunk_bg: Rgb::from_hex(0x2d3048),
                hunk_fg: chrome.info,
                comment_bg: Rgb::from_hex(0x352c4a),
                comment_border: Rgb::from_hex(0x777183),
                github_border: chrome.accent,
                cursor_bg: Rgb::from_hex(0x44475a),
            },
            status: StatusPalette {
                unreviewed: chrome.muted,
                reviewed: chrome.good,
                stale: chrome.warn,
                flagged: chrome.crit,
                question: chrome.accent_secondary,
            },
            tags: TagPalette {
                blocker: chrome.crit,
                change: chrome.warn,
                question: chrome.accent_secondary,
                nit: chrome.info,
                comment: chrome.muted,
                custom: chrome.good,
                named: BTreeMap::new(),
            },
            syntax: SyntaxPalette {
                keyword: Rgb::from_hex(0xff79c6),
                string: Rgb::from_hex(0xf1fa8c),
                number: Rgb::from_hex(0xbd93f9),
                comment: Rgb::from_hex(0x6272a4),
                type_name: Rgb::from_hex(0x8be9fd),
                function: Rgb::from_hex(0x50fa7b),
                property: Rgb::from_hex(0x8be9fd),
                attribute: Rgb::from_hex(0x50fa7b),
                operator: Rgb::from_hex(0xff79c6),
                constant: Rgb::from_hex(0xbd93f9),
                regex: Rgb::from_hex(0xff5555),
                punctuation: Rgb::from_hex(0xc8cce0),
                variable: chrome.ink,
                parameter: Rgb::from_hex(0xffb86c),
                heading: Rgb::from_hex(0xbd93f9),
                plain: chrome.ink,
            },
        }
    }

    /// Solarized Dark theme.
    pub fn solarized_dark() -> Self {
        let chrome = ChromePalette {
            bg: Rgb::from_hex(0x002b36),
            panel: Rgb::from_hex(0x073642),
            bar: Rgb::from_hex(0x00212b),
            border: Rgb::from_hex(0x285662),
            border_subtle: Rgb::from_hex(0x12424f),
            border_focus: Rgb::from_hex(0x268bd2),
            ink: Rgb::from_hex(0x93a1a1),
            ink_secondary: Rgb::from_hex(0x839496),
            muted: Rgb::from_hex(0x657b83),
            hover: Rgb::from_hex(0x0d404e),
            selected_bg: Rgb::from_hex(0x0f4c63),
            accent: Rgb::from_hex(0x268bd2),
            accent_secondary: Rgb::from_hex(0x6c71c4),
            on_accent: Rgb::from_hex(0xfdf6e3),
            good: Rgb::from_hex(0x859900),
            warn: Rgb::from_hex(0xb58900),
            crit: Rgb::from_hex(0xdc322f),
            info: Rgb::from_hex(0x2aa198),
            scrim: Rgb::from_hex(0x001a21),
        };
        Self {
            id: "solarized-dark".to_string(),
            label: "Solarized Dark".to_string(),
            appearance: ThemeAppearance::Dark,
            chrome,
            blame: BlamePalette::from_chrome(&chrome),
            groups: GroupPalette {
                source: Rgb::from_hex(0x6c98e2),
                tests: Rgb::from_hex(0x278a95),
                config: Rgb::from_hex(0xab6e62),
                docs: Rgb::from_hex(0xaf6dae),
                generated: Rgb::from_hex(0x7c7c7c),
            },
            diff: DiffPalette {
                add_bg: Rgb::from_hex(0x0c3c31),
                add_emph_bg: Rgb::from_hex(0x1f5f3a),
                add_sign: chrome.good,
                del_bg: Rgb::from_hex(0x3a262c),
                del_emph_bg: Rgb::from_hex(0x6e2e30),
                del_sign: chrome.crit,
                hunk_bg: Rgb::from_hex(0x083d52),
                hunk_fg: chrome.info,
                comment_bg: Rgb::from_hex(0x15364d),
                comment_border: Rgb::from_hex(0x5d737d),
                github_border: chrome.accent,
                cursor_bg: Rgb::from_hex(0x0f4c63),
            },
            status: StatusPalette {
                unreviewed: chrome.muted,
                reviewed: chrome.good,
                stale: chrome.warn,
                flagged: chrome.crit,
                question: chrome.accent_secondary,
            },
            tags: TagPalette {
                blocker: chrome.crit,
                change: chrome.warn,
                question: chrome.accent_secondary,
                nit: chrome.info,
                comment: chrome.muted,
                custom: chrome.good,
                named: BTreeMap::new(),
            },
            syntax: SyntaxPalette {
                keyword: Rgb::from_hex(0x859900),
                string: Rgb::from_hex(0x2aa198),
                number: Rgb::from_hex(0xd33682),
                comment: Rgb::from_hex(0x586e75),
                type_name: Rgb::from_hex(0xb58900),
                function: Rgb::from_hex(0x268bd2),
                property: Rgb::from_hex(0x268bd2),
                attribute: Rgb::from_hex(0xcb4b16),
                operator: Rgb::from_hex(0x859900),
                constant: Rgb::from_hex(0x2aa198),
                regex: Rgb::from_hex(0xdc322f),
                punctuation: Rgb::from_hex(0x839496),
                variable: chrome.ink,
                parameter: Rgb::from_hex(0xcb4b16),
                heading: Rgb::from_hex(0x268bd2),
                plain: chrome.ink,
            },
        }
    }

    /// Solarized Light theme.
    pub fn solarized_light() -> Self {
        let chrome = ChromePalette {
            bg: Rgb::from_hex(0xfdf6e3),
            panel: Rgb::from_hex(0xeee8d5),
            bar: Rgb::from_hex(0xe5dec9),
            border: Rgb::from_hex(0xc9c2ae),
            border_subtle: Rgb::from_hex(0xddd6c1),
            border_focus: Rgb::from_hex(0x268bd2),
            ink: Rgb::from_hex(0x586e75),
            ink_secondary: Rgb::from_hex(0x657b83),
            muted: Rgb::from_hex(0x839496),
            hover: Rgb::from_hex(0xe5dec9),
            selected_bg: Rgb::from_hex(0xd3e6f2),
            accent: Rgb::from_hex(0x268bd2),
            accent_secondary: Rgb::from_hex(0x6c71c4),
            on_accent: Rgb::from_hex(0xfdf6e3),
            good: Rgb::from_hex(0x6b7c00),
            warn: Rgb::from_hex(0xa67c00),
            crit: Rgb::from_hex(0xdc322f),
            info: Rgb::from_hex(0x2aa198),
            scrim: Rgb::from_hex(0x002b36),
        };
        Self {
            id: "solarized-light".to_string(),
            label: "Solarized Light".to_string(),
            appearance: ThemeAppearance::Light,
            chrome,
            blame: BlamePalette::from_chrome(&chrome),
            groups: GroupPalette {
                source: Rgb::from_hex(0x28498d),
                tests: Rgb::from_hex(0x005047),
                config: Rgb::from_hex(0x804515),
                docs: Rgb::from_hex(0x6d376e),
                generated: Rgb::from_hex(0x363740),
            },
            diff: DiffPalette {
                add_bg: Rgb::from_hex(0xe9f0d2),
                add_emph_bg: Rgb::from_hex(0xc8dc9a),
                add_sign: chrome.good,
                del_bg: Rgb::from_hex(0xf9e1dc),
                del_emph_bg: Rgb::from_hex(0xf0b8ae),
                del_sign: chrome.crit,
                hunk_bg: Rgb::from_hex(0xe2ecf2),
                hunk_fg: chrome.accent,
                comment_bg: Rgb::from_hex(0xece6f2),
                comment_border: Rgb::from_hex(0x839199),
                github_border: chrome.accent,
                cursor_bg: Rgb::from_hex(0xd3e6f2),
            },
            status: StatusPalette {
                unreviewed: chrome.muted,
                reviewed: chrome.good,
                stale: chrome.warn,
                flagged: chrome.crit,
                question: chrome.accent_secondary,
            },
            tags: TagPalette {
                blocker: chrome.crit,
                change: chrome.warn,
                question: chrome.accent_secondary,
                nit: chrome.info,
                comment: chrome.muted,
                custom: chrome.good,
                named: BTreeMap::new(),
            },
            syntax: SyntaxPalette {
                keyword: Rgb::from_hex(0x859900),
                string: Rgb::from_hex(0x2aa198),
                number: Rgb::from_hex(0xd33682),
                comment: Rgb::from_hex(0x93a1a1),
                type_name: Rgb::from_hex(0xb58900),
                function: Rgb::from_hex(0x268bd2),
                property: Rgb::from_hex(0x268bd2),
                attribute: Rgb::from_hex(0xcb4b16),
                operator: Rgb::from_hex(0x859900),
                constant: Rgb::from_hex(0x2aa198),
                regex: Rgb::from_hex(0xdc322f),
                punctuation: Rgb::from_hex(0x657b83),
                variable: chrome.ink,
                parameter: Rgb::from_hex(0xcb4b16),
                heading: Rgb::from_hex(0x268bd2),
                plain: chrome.ink,
            },
        }
    }

    /// Applies partial overrides from a `ThemeOverride`, producing a new `Theme`.
    pub fn apply_override(&self, ov: &ThemeOverride) -> Self {
        let mut out = self.clone();
        if let Some(ref label) = ov.label
            && !label.trim().is_empty()
        {
            out.label = label.trim().to_string();
        }
        if let Some(appearance) = ov.appearance {
            out.appearance = appearance;
        }
        ov.chrome.apply_to(&mut out.chrome);
        ov.diff.apply_to(&mut out.diff);
        ov.blame.apply_to(&mut out.blame);
        ov.groups.apply_to(&mut out.groups);
        ov.status.apply_to(&mut out.status);
        ov.tags.apply_to(&mut out.tags);
        ov.syntax.apply_to(&mut out.syntax);
        out
    }
}

/// Partial override schema for `themes/<name>.toml` in the configuration directory,
/// `[themes.<name>]`, and `[ui.theme_overrides]` in `config.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeOverride {
    /// Base theme to inherit unset fields from (defaults to `"light"` if `appearance = "light"`, else `"dark"`).
    pub extends: Option<String>,
    /// Human-friendly display name shown in theme pickers.
    pub label: Option<String>,
    /// Theme polarity (`"dark"` or `"light"`).
    pub appearance: Option<ThemeAppearance>,
    pub chrome: ChromePaletteOverride,
    pub diff: DiffPaletteOverride,
    pub blame: BlamePaletteOverride,
    pub groups: GroupPaletteOverride,
    pub status: StatusPaletteOverride,
    pub tags: TagPaletteOverride,
    pub syntax: SyntaxPaletteOverride,
}

impl ThemeOverride {
    /// Returns true if no fields are set.
    pub fn is_empty(&self) -> bool {
        self.extends.is_none()
            && self.label.is_none()
            && self.appearance.is_none()
            && self.chrome == ChromePaletteOverride::default()
            && self.diff == DiffPaletteOverride::default()
            && self.blame == BlamePaletteOverride::default()
            && self.groups == GroupPaletteOverride::default()
            && self.status == StatusPaletteOverride::default()
            && self.tags == TagPaletteOverride::default()
            && self.syntax == SyntaxPaletteOverride::default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChromePaletteOverride {
    pub bg: Option<Rgb>,
    pub panel: Option<Rgb>,
    pub bar: Option<Rgb>,
    pub border: Option<Rgb>,
    pub border_subtle: Option<Rgb>,
    pub border_focus: Option<Rgb>,
    pub ink: Option<Rgb>,
    pub ink_secondary: Option<Rgb>,
    pub muted: Option<Rgb>,
    pub hover: Option<Rgb>,
    pub selected_bg: Option<Rgb>,
    pub accent: Option<Rgb>,
    pub accent_secondary: Option<Rgb>,
    pub on_accent: Option<Rgb>,
    pub good: Option<Rgb>,
    pub warn: Option<Rgb>,
    pub crit: Option<Rgb>,
    pub info: Option<Rgb>,
    pub scrim: Option<Rgb>,
}

impl ChromePaletteOverride {
    fn apply_to(&self, dst: &mut ChromePalette) {
        if let Some(v) = self.bg {
            dst.bg = v;
        }
        if let Some(v) = self.panel {
            dst.panel = v;
        }
        if let Some(v) = self.bar {
            dst.bar = v;
        }
        if let Some(v) = self.border {
            dst.border = v;
        }
        if let Some(v) = self.border_subtle {
            dst.border_subtle = v;
        }
        if let Some(v) = self.border_focus {
            dst.border_focus = v;
        }
        if let Some(v) = self.ink {
            dst.ink = v;
        }
        if let Some(v) = self.ink_secondary {
            dst.ink_secondary = v;
        }
        if let Some(v) = self.muted {
            dst.muted = v;
        }
        if let Some(v) = self.hover {
            dst.hover = v;
        }
        if let Some(v) = self.selected_bg {
            dst.selected_bg = v;
        }
        if let Some(v) = self.accent {
            dst.accent = v;
        }
        if let Some(v) = self.accent_secondary {
            dst.accent_secondary = v;
        }
        if let Some(v) = self.on_accent {
            dst.on_accent = v;
        }
        if let Some(v) = self.good {
            dst.good = v;
        }
        if let Some(v) = self.warn {
            dst.warn = v;
        }
        if let Some(v) = self.crit {
            dst.crit = v;
        }
        if let Some(v) = self.info {
            dst.info = v;
        }
        if let Some(v) = self.scrim {
            dst.scrim = v;
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffPaletteOverride {
    pub add_bg: Option<Rgb>,
    pub add_emph_bg: Option<Rgb>,
    pub add_sign: Option<Rgb>,
    pub del_bg: Option<Rgb>,
    pub del_emph_bg: Option<Rgb>,
    pub del_sign: Option<Rgb>,
    pub hunk_bg: Option<Rgb>,
    pub hunk_fg: Option<Rgb>,
    pub comment_bg: Option<Rgb>,
    pub comment_border: Option<Rgb>,
    pub github_border: Option<Rgb>,
    pub cursor_bg: Option<Rgb>,
}

impl DiffPaletteOverride {
    fn apply_to(&self, dst: &mut DiffPalette) {
        if let Some(v) = self.add_bg {
            dst.add_bg = v;
        }
        if let Some(v) = self.add_emph_bg {
            dst.add_emph_bg = v;
        }
        if let Some(v) = self.add_sign {
            dst.add_sign = v;
        }
        if let Some(v) = self.del_bg {
            dst.del_bg = v;
        }
        if let Some(v) = self.del_emph_bg {
            dst.del_emph_bg = v;
        }
        if let Some(v) = self.del_sign {
            dst.del_sign = v;
        }
        if let Some(v) = self.hunk_bg {
            dst.hunk_bg = v;
        }
        if let Some(v) = self.hunk_fg {
            dst.hunk_fg = v;
        }
        if let Some(v) = self.comment_bg {
            dst.comment_bg = v;
        }
        if let Some(v) = self.comment_border {
            dst.comment_border = v;
        }
        if let Some(v) = self.github_border {
            dst.github_border = v;
        }
        if let Some(v) = self.cursor_bg {
            dst.cursor_bg = v;
        }
    }
}

/// Partial override of the blame gutter's age colours (`[blame]` in a theme).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BlamePaletteOverride {
    pub fresh: Option<Rgb>,
    pub recent: Option<Rgb>,
    pub month: Option<Rgb>,
    pub year: Option<Rgb>,
    pub older: Option<Rgb>,
    pub uncommitted: Option<Rgb>,
}

impl BlamePaletteOverride {
    fn apply_to(&self, dst: &mut BlamePalette) {
        if let Some(v) = self.fresh {
            dst.fresh = v;
        }
        if let Some(v) = self.recent {
            dst.recent = v;
        }
        if let Some(v) = self.month {
            dst.month = v;
        }
        if let Some(v) = self.year {
            dst.year = v;
        }
        if let Some(v) = self.older {
            dst.older = v;
        }
        if let Some(v) = self.uncommitted {
            dst.uncommitted = v;
        }
    }
}

/// Partial override of the colours of the groups (`[groups]` in a theme).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupPaletteOverride {
    pub source: Option<Rgb>,
    pub tests: Option<Rgb>,
    pub config: Option<Rgb>,
    pub docs: Option<Rgb>,
    pub generated: Option<Rgb>,
}

impl GroupPaletteOverride {
    fn apply_to(&self, dst: &mut GroupPalette) {
        if let Some(v) = self.source {
            dst.source = v;
        }
        if let Some(v) = self.tests {
            dst.tests = v;
        }
        if let Some(v) = self.config {
            dst.config = v;
        }
        if let Some(v) = self.docs {
            dst.docs = v;
        }
        if let Some(v) = self.generated {
            dst.generated = v;
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StatusPaletteOverride {
    pub unreviewed: Option<Rgb>,
    pub reviewed: Option<Rgb>,
    pub stale: Option<Rgb>,
    pub flagged: Option<Rgb>,
    pub question: Option<Rgb>,
}

impl StatusPaletteOverride {
    fn apply_to(&self, dst: &mut StatusPalette) {
        if let Some(v) = self.unreviewed {
            dst.unreviewed = v;
        }
        if let Some(v) = self.reviewed {
            dst.reviewed = v;
        }
        if let Some(v) = self.stale {
            dst.stale = v;
        }
        if let Some(v) = self.flagged {
            dst.flagged = v;
        }
        if let Some(v) = self.question {
            dst.question = v;
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TagPaletteOverride {
    pub blocker: Option<Rgb>,
    pub change: Option<Rgb>,
    pub question: Option<Rgb>,
    pub nit: Option<Rgb>,
    pub comment: Option<Rgb>,
    pub custom: Option<Rgb>,
    /// Colours of custom labels by name. A key that is not a label name, or whose value is not
    /// a colour, is ignored, as unknown keys of a palette always were.
    #[serde(flatten, deserialize_with = "lenient_named_colours")]
    pub named: BTreeMap<String, Rgb>,
}

/// The named label colours of a `[tags]` table: every key whose value is a `"#rrggbb"`
/// colour. Anything else is left out instead of failing the theme, or the whole settings
/// file for `[ui.theme_overrides.tags]`.
fn lenient_named_colours<'de, D>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, Rgb>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = BTreeMap::<String, toml::Value>::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .filter_map(|(key, value)| {
            let color = Rgb::parse_hex(value.as_str()?).ok()?;
            Some((key, color))
        })
        .collect())
}

impl TagPaletteOverride {
    fn apply_to(&self, dst: &mut TagPalette) {
        if let Some(v) = self.blocker {
            dst.blocker = v;
        }
        if let Some(v) = self.change {
            dst.change = v;
        }
        if let Some(v) = self.question {
            dst.question = v;
        }
        if let Some(v) = self.nit {
            dst.nit = v;
        }
        if let Some(v) = self.comment {
            dst.comment = v;
        }
        if let Some(v) = self.custom {
            dst.custom = v;
        }
        for (name, color) in &self.named {
            if crate::comment_labels::is_label_name(name) {
                dst.named.insert(name.clone(), *color);
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyntaxPaletteOverride {
    pub keyword: Option<Rgb>,
    pub string: Option<Rgb>,
    pub number: Option<Rgb>,
    pub comment: Option<Rgb>,
    #[serde(rename = "type")]
    pub type_name: Option<Rgb>,
    pub function: Option<Rgb>,
    pub property: Option<Rgb>,
    pub attribute: Option<Rgb>,
    pub operator: Option<Rgb>,
    pub constant: Option<Rgb>,
    pub regex: Option<Rgb>,
    pub punctuation: Option<Rgb>,
    pub variable: Option<Rgb>,
    pub parameter: Option<Rgb>,
    pub heading: Option<Rgb>,
    pub plain: Option<Rgb>,
}

impl SyntaxPaletteOverride {
    fn apply_to(&self, dst: &mut SyntaxPalette) {
        if let Some(v) = self.keyword {
            dst.keyword = v;
        }
        if let Some(v) = self.string {
            dst.string = v;
        }
        if let Some(v) = self.number {
            dst.number = v;
        }
        if let Some(v) = self.comment {
            dst.comment = v;
        }
        if let Some(v) = self.type_name {
            dst.type_name = v;
        }
        if let Some(v) = self.function {
            dst.function = v;
        }
        if let Some(v) = self.property {
            dst.property = v;
        }
        if let Some(v) = self.attribute {
            dst.attribute = v;
        }
        if let Some(v) = self.operator {
            dst.operator = v;
        }
        if let Some(v) = self.constant {
            dst.constant = v;
        }
        if let Some(v) = self.regex {
            dst.regex = v;
        }
        if let Some(v) = self.punctuation {
            dst.punctuation = v;
        }
        if let Some(v) = self.variable {
            dst.variable = v;
        }
        if let Some(v) = self.parameter {
            dst.parameter = v;
        }
        if let Some(v) = self.heading {
            dst.heading = v;
        }
        if let Some(v) = self.plain {
            dst.plain = v;
        }
    }
}

/// Outcome of resolving a theme specification (such as `"auto"`, `"dark"`, or `"my-custom"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeResolution {
    pub theme: Theme,
    pub requested: String,
    pub is_auto: bool,
    pub fallback_warning: Option<String>,
}

/// Registry of built-in and user-defined themes.
#[derive(Clone, Debug)]
pub struct ThemeRegistry {
    themes: BTreeMap<String, Theme>,
    pub warnings: Vec<String>,
}

impl Default for ThemeRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

impl ThemeRegistry {
    /// Creates a registry containing only the built-in presets (hermetic, no filesystem access).
    pub fn builtin() -> Self {
        let mut themes = BTreeMap::new();
        for &id in BUILTIN_THEME_IDS {
            if let Some(t) = Theme::builtin(id) {
                themes.insert(id.to_string(), t);
            }
        }
        Self {
            themes,
            warnings: Vec::new(),
        }
    }

    /// Loads built-in presets, the `*.toml` theme files of `themes_dir` when there is one, and
    /// inline `[themes.<name>]` entries from `config`.
    pub fn load(config: &AppConfig, themes_dir: Option<&Path>) -> Self {
        Self::load_from_dirs(config, themes_dir.map(Path::to_path_buf).as_slice())
    }

    /// Loads built-in presets, the `*.toml` theme files of each directory in `theme_dirs`, and
    /// inline `[themes.<name>]` entries from `config`. The directories are read in order, so a
    /// theme file replaces one of the same name from an earlier directory; a directory that
    /// does not exist is skipped.
    pub fn load_from_dirs(config: &AppConfig, theme_dirs: &[PathBuf]) -> Self {
        let mut reg = Self::builtin();

        // 1. Load custom TOML theme files from each directory.
        for dir in theme_dirs {
            reg.load_theme_files(dir);
        }

        // 2. Load inline `[themes.<name>]` definitions from `config.toml` (takes precedence over files).
        for (raw_id, ov) in &config.themes {
            let id = normalize_theme_id(raw_id);
            if id.is_empty() || id == "auto" {
                continue;
            }
            reg.register_override(&id, ov);
        }

        reg
    }

    /// Loads built-in presets, the user's custom theme files from where [`ConfigPaths`] finds
    /// them for this process, and `config.themes`.
    pub fn load_default(config: &AppConfig) -> Self {
        Self::load_from_dirs(config, &ConfigPaths::resolve().theme_dirs())
    }

    /// Registers the `*.toml` theme files of `dir`, in file name order. A directory that is not
    /// there adds nothing; a file that cannot be read or parsed adds a warning.
    fn load_theme_files(&mut self, dir: &Path) {
        let reg = self;
        if dir.is_dir()
            && let Ok(entries) = std::fs::read_dir(dir)
        {
            let mut paths: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|ent| ent.path()))
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
                })
                .collect();
            paths.sort();

            for path in paths {
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let id = normalize_theme_id(stem);
                if id.is_empty() || id == "auto" {
                    continue;
                }
                match std::fs::read_to_string(&path) {
                    Ok(raw) => match toml::from_str::<ThemeOverride>(&raw) {
                        Ok(ov) => reg.register_override(&id, &ov),
                        Err(e) => reg
                            .warnings
                            .push(format!("Failed to parse theme '{}': {e}", path.display())),
                    },
                    Err(e) => reg
                        .warnings
                        .push(format!("Failed to read theme '{}': {e}", path.display())),
                }
            }
        }
    }

    /// Registers (or overrides) a named theme from a `ThemeOverride`.
    pub fn register_override(&mut self, id: &str, ov: &ThemeOverride) {
        let base_id = ov
            .extends
            .as_deref()
            .map(normalize_theme_id)
            .map(|s| normalize_builtin_alias(&s).to_string())
            .unwrap_or_else(|| match ov.appearance {
                Some(ThemeAppearance::Light) => "light".to_string(),
                _ => "dark".to_string(),
            });

        let base = self
            .themes
            .get(&base_id)
            .cloned()
            .or_else(|| Theme::builtin(&base_id))
            .unwrap_or_else(Theme::dark);

        let mut theme = base.apply_override(ov);
        // A theme of its own, extending nothing, written before label colours had a
        // `custom` slot: a label without a colour takes the theme's muted text colour,
        // rather than the colour of a preset the theme never asked for.
        if ov.extends.is_none() && ov.tags.custom.is_none() && base_id != id {
            theme.tags.custom = theme.chrome.muted;
        }
        if ov.extends.is_none() && ov.tags.comment.is_none() && base_id != id {
            theme.tags.comment = theme.chrome.muted;
        }
        // The same for the outline of comment cards: the theme's own border colour, rather
        // than one picked for a preset's background.
        if ov.extends.is_none() && ov.diff.comment_border.is_none() && base_id != id {
            theme.diff.comment_border = theme.chrome.border;
        }
        // And for the outline of GitHub's threads: the theme's own accent.
        if ov.extends.is_none() && ov.diff.github_border.is_none() && base_id != id {
            theme.diff.github_border = theme.chrome.accent;
        }
        // A theme of its own derives its blame gradient from its own accent, not from the
        // preset it was based on; the colours it sets itself win.
        if ov.extends.is_none() && base_id != id {
            let mut blame = BlamePalette::from_chrome(&theme.chrome);
            ov.blame.apply_to(&mut blame);
            theme.blame = blame;
            theme.groups = theme.groups.readable_in(&theme.chrome);
            ov.groups.apply_to(&mut theme.groups);
        }
        theme.id = id.to_string();
        if ov.label.as_deref().is_none_or(|l| l.trim().is_empty()) {
            theme.label = title_case_slug(id);
        }
        self.themes.insert(id.to_string(), theme);
    }

    /// Returns all available themes with built-ins in curated order first, followed by custom themes.
    pub fn list(&self) -> Vec<&Theme> {
        let mut out = Vec::with_capacity(self.themes.len());
        for &id in BUILTIN_THEME_IDS {
            if let Some(t) = self.themes.get(id) {
                out.push(t);
            }
        }
        for (id, t) in &self.themes {
            if !BUILTIN_THEME_IDS.contains(&id.as_str()) {
                out.push(t);
            }
        }
        out
    }

    /// Looks up a theme directly by identifier or built-in alias.
    pub fn get(&self, id: &str) -> Option<&Theme> {
        let norm = normalize_theme_id(id);
        let canonical = normalize_builtin_alias(&norm);
        self.themes
            .get(canonical)
            .or_else(|| self.themes.get(&norm))
    }

    /// Resolves a theme selector (`"auto"`, preset name, alias, or custom name) using
    /// `system_dark` for `"auto"` and optional inline `[ui.theme_overrides]`.
    pub fn resolve(
        &self,
        spec: &str,
        system_dark: bool,
        inline_overrides: Option<&ThemeOverride>,
    ) -> ThemeResolution {
        let trimmed = spec.trim();
        let norm = normalize_theme_id(trimmed);

        let (mut theme, is_auto, fallback_warning) = if norm.is_empty() || norm == "auto" {
            let target = if system_dark { "dark" } else { "light" };
            let t = self.get(target).cloned().unwrap_or_else(|| {
                if system_dark {
                    Theme::dark()
                } else {
                    Theme::light()
                }
            });
            (t, true, None)
        } else if let Some(found) = self.get(&norm) {
            (found.clone(), false, None)
        } else {
            let fallback_id = if system_dark { "dark" } else { "light" };
            let fallback = self.get(fallback_id).cloned().unwrap_or_else(|| {
                if system_dark {
                    Theme::dark()
                } else {
                    Theme::light()
                }
            });
            let warn = format!(
                "Unknown theme '{trimmed}' — falling back to '{}'",
                fallback.id
            );
            (fallback, false, Some(warn))
        };

        if let Some(ov) = inline_overrides
            && !ov.is_empty()
        {
            theme = theme.apply_override(ov);
        }

        ThemeResolution {
            theme,
            requested: if trimmed.is_empty() {
                "auto".to_string()
            } else {
                trimmed.to_string()
            },
            is_auto,
            fallback_warning,
        }
    }

    /// Returns the next theme identifier after `current_id` in curated registry order.
    pub fn next_theme_id(&self, current_id: &str) -> String {
        let all = self.list();
        if all.is_empty() {
            return "dark".to_string();
        }
        let norm = normalize_theme_id(current_id);
        let canonical = normalize_builtin_alias(&norm);
        let pos = all
            .iter()
            .position(|t| t.id == canonical || t.id == norm)
            .unwrap_or(0);
        all[(pos + 1) % all.len()].id.clone()
    }
}

fn normalize_theme_id(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace('_', "-")
}

fn normalize_builtin_alias(norm: &str) -> &str {
    match norm {
        "glint-dark" => "dark",
        "glint-black" => "black",
        "glint-light" => "light",
        "hc-dark" | "highcontrast-dark" => "high-contrast-dark",
        "hc-light" | "highcontrast-light" => "high-contrast-light",
        "cb-dark" | "colorblind" | "deuteranopia-dark" | "protanopia-dark" => "colorblind-dark",
        "cb-light" | "deuteranopia-light" | "protanopia-light" => "colorblind-light",
        "catppuccin" | "mocha" => "catppuccin-mocha",
        "latte" => "catppuccin-latte",
        "tokyonight" | "tokyo" => "tokyo-night",
        "gruvbox" => "gruvbox-dark",
        "solarized" => "solarized-dark",
        other => other,
    }
}

fn title_case_slug(slug: &str) -> String {
    slug.split(['-', '_', ' '])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut s = first.to_uppercase().to_string();
                    s.push_str(chars.as_str());
                    s
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_hex_colors() {
        assert_eq!(
            Rgb::parse_hex("#1b1e24").unwrap(),
            Rgb::new(0x1b, 0x1e, 0x24)
        );
        assert_eq!(
            Rgb::parse_hex("ABCDEF").unwrap(),
            Rgb::new(0xab, 0xcd, 0xef)
        );
        assert_eq!(Rgb::parse_hex("#f0a").unwrap(), Rgb::new(0xff, 0x00, 0xaa));
        assert_eq!(Rgb::new(0x0a, 0xbc, 0x05).to_hex_string(), "#0abc05");
        assert!(Rgb::parse_hex("#12345").is_err());
        assert!(Rgb::parse_hex("#gggggg").is_err());
    }

    #[test]
    fn every_builtin_blame_bar_is_readable_and_in_age_order() {
        for &id in BUILTIN_THEME_IDS {
            let theme = Theme::builtin(id).unwrap_or_else(|| panic!("no built-in theme {id}"));
            let bucket = [
                ("fresh", theme.blame.fresh),
                ("recent", theme.blame.recent),
                ("month", theme.blame.month),
                ("year", theme.blame.year),
                ("older", theme.blame.older),
            ];
            let contrasts: Vec<f32> = bucket
                .iter()
                .map(|(_, color)| color.contrast_ratio(theme.chrome.bg))
                .collect();
            for (index, (name, color)) in bucket.iter().enumerate() {
                assert!(
                    contrasts[index] >= 3.0 - 0.01,
                    "{id}: {name} {} has {:.2}:1 against the background",
                    color.to_hex_string(),
                    contrasts[index]
                );
            }
            for index in 0..bucket.len() - 1 {
                assert!(
                    contrasts[index] >= contrasts[index + 1] + 0.15,
                    "{id}: {} and {} are not distinct enough or out of age order: {:?}",
                    bucket[index].0,
                    bucket[index + 1].0,
                    contrasts
                );
                assert_ne!(
                    bucket[index].1,
                    bucket[index + 1].1,
                    "{id}: {} and {} draw the same bar",
                    bucket[index].0,
                    bucket[index + 1].0
                );
            }
            // A line that is not committed yet is told apart from every age bucket.
            let uncommitted = theme.blame.uncommitted.contrast_ratio(theme.chrome.bg);
            assert!(
                uncommitted >= 3.0 - 0.01,
                "{id}: uncommitted is {uncommitted:.2}:1"
            );
            for (_, color) in &bucket {
                assert_ne!(theme.blame.uncommitted, *color, "{id}");
            }
        }
    }

    #[test]
    fn high_contrast_presets_meet_wcag_aaa_body_contrast() {
        let hc_dark = Theme::high_contrast_dark();
        let hc_light = Theme::high_contrast_light();

        assert!(
            hc_dark.chrome.ink.contrast_ratio(hc_dark.chrome.bg) >= 15.0,
            "high-contrast-dark ink/bg contrast should exceed WCAG AAA"
        );
        assert!(
            hc_light.chrome.ink.contrast_ratio(hc_light.chrome.bg) >= 15.0,
            "high-contrast-light ink/bg contrast should exceed WCAG AAA"
        );
        assert!(hc_dark.is_dark());
        assert!(!hc_light.is_dark());
    }

    #[test]
    fn colorblind_presets_use_distinct_blue_and_orange_diff_palettes() {
        for theme in [Theme::colorblind_dark(), Theme::colorblind_light()] {
            // Additions are cool/blue-dominant (b > r); deletions are warm/orange-dominant (r > b).
            assert!(
                theme.diff.add_sign.b > theme.diff.add_sign.r,
                "{}: add_sign should be blue-dominant",
                theme.id
            );
            assert!(
                theme.diff.del_sign.r > theme.diff.del_sign.b,
                "{}: del_sign should be orange-dominant",
                theme.id
            );
        }
    }

    #[test]
    fn resolves_auto_aliases_and_unknown_fallback() {
        let reg = ThemeRegistry::builtin();

        let auto_dark = reg.resolve("auto", true, None);
        assert!(auto_dark.is_auto);
        assert_eq!(auto_dark.theme.id, "dark");
        assert!(auto_dark.fallback_warning.is_none());

        let auto_light = reg.resolve("auto", false, None);
        assert!(auto_light.is_auto);
        assert_eq!(auto_light.theme.id, "light");
        assert!(auto_light.fallback_warning.is_none());

        let alias = reg.resolve("hc-dark", true, None);
        assert_eq!(alias.theme.id, "high-contrast-dark");
        assert!(alias.fallback_warning.is_none());

        let unknown = reg.resolve("nonexistent-theme", false, None);
        assert_eq!(unknown.theme.id, "light");
        assert!(unknown.fallback_warning.is_some());
    }

    #[test]
    fn loads_custom_theme_from_directory_and_inline_config_overrides() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("nordic.toml"),
            r##"
extends = "dark"
label = "Nordic Frost"

[chrome]
bg = "#2e3440"
accent = "#88c0d0"

[diff]
add_bg = "#23352d"

[syntax]
keyword = "#81a1c1"
type = "#8fbcbb"
"##,
        )
        .unwrap();
        // Invalid file should produce a warning, not panic or abort loading.
        std::fs::write(dir.path().join("broken.toml"), "bg = [invalid").unwrap();

        let toml_cfg = r##"
[ui]
theme = "nordic"

[ui.theme_overrides.chrome]
warn = "#ebcb8b"

[themes.solar-inline]
extends = "light"
label = "Solar Inline"

[themes.solar-inline.chrome]
bg = "#fdf6e3"
"##;
        let cfg: AppConfig = toml::from_str(toml_cfg).unwrap();
        let reg = ThemeRegistry::load(&cfg, Some(dir.path()));

        assert_eq!(reg.warnings.len(), 1);

        let nordic = reg.resolve(&cfg.ui.theme, true, cfg.ui.theme_overrides.as_ref());
        assert_eq!(nordic.theme.id, "nordic");
        assert_eq!(nordic.theme.label, "Nordic Frost");
        assert_eq!(nordic.theme.chrome.bg, Rgb::from_hex(0x2e3440));
        assert_eq!(nordic.theme.chrome.accent, Rgb::from_hex(0x88c0d0));
        // Inline `[ui.theme_overrides]` applied on top.
        assert_eq!(nordic.theme.chrome.warn, Rgb::from_hex(0xebcb8b));
        assert_eq!(nordic.theme.syntax.type_name, Rgb::from_hex(0x8fbcbb));
        // Inherited from `dark`.
        assert_eq!(nordic.theme.diff.del_bg, Theme::dark().diff.del_bg);

        let inline = reg.resolve("solar-inline", true, None);
        assert_eq!(inline.theme.id, "solar-inline");
        assert_eq!(inline.theme.label, "Solar Inline");
        assert!(!inline.theme.is_dark());
        assert_eq!(inline.theme.chrome.bg, Rgb::from_hex(0xfdf6e3));
    }

    #[test]
    fn label_colours_resolve_system_slot_then_named_colour_then_custom() {
        let dir = tempfile::tempdir().unwrap();
        // A theme of its own from before label colours had `custom`.
        std::fs::write(
            dir.path().join("old.toml"),
            r##"
label = "Old"

[chrome]
muted = "#123456"

[tags]
blocker = "#ff0000"
"##,
        )
        .unwrap();
        // A theme that extends a preset inherits the preset's `custom`, and names a colour.
        std::fs::write(
            dir.path().join("named.toml"),
            r##"
extends = "nord"

[tags]
praise = "#00ff00"
nit = "#0000ff"
"Not A Label" = "#abcdef"
broken = "green"
listed = ["#00ff00"]
"##,
        )
        .unwrap();
        // A file that tweaks a built-in under its own name keeps that theme's `custom`.
        std::fs::write(
            dir.path().join("light.toml"),
            "appearance = \"light\"\n[chrome]\naccent = \"#336699\"\n",
        )
        .unwrap();
        let cfg: AppConfig = toml::from_str(
            r##"
[ui.theme_overrides.tags]
security = "#aa00aa"
"##,
        )
        .unwrap();
        let reg = ThemeRegistry::load(&cfg, Some(dir.path()));
        assert!(reg.warnings.is_empty(), "{:?}", reg.warnings);

        let old = reg.resolve("old", true, None).theme;
        assert_eq!(old.tag_color("blocker"), Rgb::from_hex(0xff0000));
        assert_eq!(old.tag_color("change"), Theme::dark().tags.change);
        assert_eq!(old.tags.custom, Rgb::from_hex(0x123456));
        assert_eq!(old.tag_color("praise"), Rgb::from_hex(0x123456));
        assert_eq!(old.tag_color("comment"), Rgb::from_hex(0x123456));

        let named = reg
            .resolve("named", true, cfg.ui.theme_overrides.as_ref())
            .theme;
        let nord = Theme::nord();
        assert_eq!(named.tags.custom, nord.tags.custom);
        assert_eq!(named.tag_color("praise"), Rgb::from_hex(0x00ff00));
        assert_eq!(named.tag_color("nit"), Rgb::from_hex(0x0000ff));
        assert_eq!(named.tag_color("security"), Rgb::from_hex(0xaa00aa));
        assert_eq!(named.tag_color("other"), nord.tags.custom);
        assert_eq!(named.tag_color("comment"), nord.tags.comment);
        assert_eq!(named.tag_color("blocker"), nord.tags.blocker);
        assert!(!named.tags.named.contains_key("Not A Label"));
        assert!(!named.tags.named.contains_key("broken"));
        assert!(!named.tags.named.contains_key("listed"));

        let light = reg.resolve("light", false, None).theme;
        assert_eq!(light.chrome.accent, Rgb::from_hex(0x336699));
        assert_eq!(light.tags.custom, Theme::light().tags.custom);
        assert_eq!(light.tags.comment, Theme::light().tags.comment);

        // Inline overrides without `custom` keep the base theme's.
        let dark = reg
            .resolve("dark", true, cfg.ui.theme_overrides.as_ref())
            .theme;
        assert_eq!(dark.tags.custom, Theme::dark().tags.custom);
        assert_eq!(dark.tags.comment, Theme::dark().tags.comment);
        assert_eq!(dark.tag_color("security"), Rgb::from_hex(0xaa00aa));
    }

    #[test]
    fn every_builtin_preset_has_a_custom_label_colour_apart_from_its_system_ones() {
        for &id in BUILTIN_THEME_IDS {
            let t = Theme::builtin(id).unwrap();
            let system = [t.tags.blocker, t.tags.change, t.tags.question, t.tags.nit];
            assert_eq!(t.tags.comment, t.chrome.muted, "{id}: comment is not muted");
            assert!(
                !system.contains(&t.tags.comment),
                "{id}: the comment label colour equals another system label's"
            );
            assert!(
                !system.contains(&t.tags.custom),
                "{id}: custom label colour equals a system label's"
            );
            if id.starts_with("colorblind") || id.starts_with("high-contrast") {
                for (i, a) in system.iter().enumerate() {
                    for b in &system[i + 1..] {
                        assert_ne!(a, b, "{id}: two system label colours are equal");
                    }
                }
            }
        }
    }

    #[test]
    fn next_theme_id_cycles_deterministically() {
        let reg = ThemeRegistry::builtin();
        let mut cur = "dark".to_string();
        let mut seen = Vec::new();
        for _ in 0..BUILTIN_THEME_IDS.len() {
            seen.push(cur.clone());
            cur = reg.next_theme_id(&cur);
        }
        assert_eq!(seen.len(), BUILTIN_THEME_IDS.len());
        assert_eq!(cur, "dark");
    }

    /// The focus colour draws the ring of the pane that has the keyboard and the lines of the
    /// cursor row: it has to be seen beside every background a pane or a line of a diff has.
    /// WCAG asks 3:1 of a mark that is not text; every theme has that except Solarized Light,
    /// whose own blue is at 2.95 on its deleted lines.
    #[test]
    fn the_focus_colour_of_every_builtin_theme_stands_out_from_what_it_marks() {
        let reg = ThemeRegistry::builtin();
        for &id in BUILTIN_THEME_IDS {
            let theme = reg.resolve(id, true, None).theme;
            let focus = theme.chrome.border_focus;
            for (name, on) in [
                ("bg", theme.chrome.bg),
                ("panel", theme.chrome.panel),
                ("add_bg", theme.diff.add_bg),
                ("del_bg", theme.diff.del_bg),
            ] {
                let ratio = focus.contrast_ratio(on);
                assert!(ratio >= 2.9, "{id}: border_focus on {name} is {ratio:.2}");
            }
            // Not the line every pane has between it and the next one.
            assert_ne!(focus, theme.chrome.border, "{id}");
            assert_ne!(focus, theme.chrome.border_subtle, "{id}");
            // The cursor tint is not the colour of an added or a deleted line.
            assert_ne!(theme.diff.cursor_bg, theme.diff.add_bg, "{id}");
            assert_ne!(theme.diff.cursor_bg, theme.diff.del_bg, "{id}");
            assert_ne!(theme.diff.cursor_bg, theme.chrome.bg, "{id}");
        }
    }

    #[test]
    fn the_five_alert_kinds_have_colours_of_their_own_in_every_builtin_preset() {
        let reg = ThemeRegistry::builtin();
        for &id in BUILTIN_THEME_IDS {
            let theme = reg.resolve(id, true, None).theme;
            let colors = AlertKind::ALL.map(|kind| theme.alert_color(kind));
            for (i, a) in colors.iter().enumerate() {
                for b in &colors[i + 1..] {
                    assert_ne!(a, b, "{id}: two alert kinds share {a:?}");
                }
            }
            // A title is drawn in its kind's colour on the page and on the side panel. The
            // palettes taken over from elsewhere keep the colours they come with, of which
            // some are fainter; the title's word and the text under it do not depend on them.
            let needed = if id.starts_with("high-contrast") {
                4.5
            } else if matches!(
                id,
                "dark" | "light" | "colorblind-dark" | "colorblind-light"
            ) {
                3.0
            } else {
                2.0
            };
            for (kind, color) in AlertKind::ALL.into_iter().zip(colors) {
                for (surface, name) in [(theme.chrome.bg, "bg"), (theme.chrome.panel, "panel")] {
                    let ratio = color.contrast_ratio(surface);
                    assert!(
                        ratio >= needed,
                        "{id}: {} title on {name} has contrast {ratio:.2}, needs {needed}",
                        kind.title()
                    );
                }
            }
        }
    }

    #[test]
    fn glint_black_is_glint_dark_on_black_with_text_that_reads_on_every_surface() {
        let black = Theme::builtin("black").unwrap();
        let dark = Theme::dark();
        assert_eq!(black.label, "Glint Black");
        assert!(black.is_dark());
        assert_eq!(black.chrome.bg, Rgb::from_hex(0x000000));
        assert_eq!(black.chrome.panel, Rgb::from_hex(0x000000));
        // The colours of text, labels and syntax are Glint Dark's.
        assert_eq!(black.chrome.ink, dark.chrome.ink);
        assert_eq!(black.chrome.accent, dark.chrome.accent);
        assert_eq!(black.chrome.ink_secondary, dark.chrome.ink_secondary);
        assert_eq!(black.chrome.border_focus, dark.chrome.border_focus);
        assert_eq!(black.tags, dark.tags);
        assert_eq!(black.status, dark.status);
        assert_eq!(black.syntax, dark.syntax);
        assert_eq!(black.short_label(), "Black");
        assert_eq!(
            ThemeRegistry::builtin()
                .resolve("glint-black", true, None)
                .theme
                .id,
            "black"
        );
        let c = &black.chrome;
        let d = &black.diff;
        for (name, surface) in [
            ("bg", c.bg),
            ("bar", c.bar),
            ("hover", c.hover),
            ("selected_bg", c.selected_bg),
            ("add_bg", d.add_bg),
            ("del_bg", d.del_bg),
            ("hunk_bg", d.hunk_bg),
            ("comment_bg", d.comment_bg),
            ("cursor_bg", d.cursor_bg),
        ] {
            let ink = c.ink.contrast_ratio(surface);
            assert!(ink >= 7.0, "ink on {name}: {ink:.2}");
            let muted = c.muted.contrast_ratio(surface);
            assert!(muted >= 3.0, "muted on {name}: {muted:.2}");
            if name != "bg" {
                assert_ne!(surface, c.bg, "{name} is a step above black");
            }
        }
        // Dialogs sit on black over black: their border is what marks their edge, and the
        // panes are told apart by theirs.
        let border = c.border.contrast_ratio(c.bg);
        assert!(border >= 1.9, "border on black: {border:.2}");
        // The cursor line shows on changed lines, and changed words within them.
        assert!(d.cursor_bg.contrast_ratio(d.add_bg) >= 1.15);
        assert!(d.cursor_bg.contrast_ratio(d.del_bg) >= 1.15);
        assert!(d.add_emph_bg.contrast_ratio(d.add_bg) >= 1.5);
        assert!(d.del_emph_bg.contrast_ratio(d.del_bg) >= 1.3);
    }

    #[test]
    fn comment_cards_have_an_outline_that_stands_out_in_every_builtin_preset() {
        let reg = ThemeRegistry::builtin();
        for &id in BUILTIN_THEME_IDS {
            let theme = &reg.resolve(id, true, None).theme;
            let ratio = theme.diff.comment_border.contrast_ratio(theme.chrome.bg);
            assert!(
                ratio >= 3.0,
                "{id}: comment border against the background is {ratio:.2}, below 3:1"
            );
        }
    }

    #[test]
    fn github_threads_have_an_outline_of_their_own_that_stands_out_in_every_builtin_preset() {
        let reg = ThemeRegistry::builtin();
        for &id in BUILTIN_THEME_IDS {
            let theme = &reg.resolve(id, true, None).theme;
            let ratio = theme.diff.github_border.contrast_ratio(theme.chrome.bg);
            assert!(
                ratio >= 3.0,
                "{id}: GitHub border against the background is {ratio:.2}, below 3:1"
            );
            assert_ne!(
                theme.diff.github_border, theme.diff.comment_border,
                "{id}: GitHub threads and own comments share an outline"
            );
        }
    }

    #[test]
    fn a_theme_of_its_own_outlines_github_threads_in_its_accent() {
        let mut reg = ThemeRegistry::builtin();
        let ov: ThemeOverride = toml::from_str(
            r##"
[chrome]
accent = "#123456"
"##,
        )
        .unwrap();
        reg.register_override("mine", &ov);
        assert_eq!(
            reg.resolve("mine", true, None).theme.diff.github_border,
            Rgb::from_hex(0x123456)
        );
        let ov: ThemeOverride = toml::from_str(
            r##"
extends = "light"
[diff]
github_border = "#654321"
"##,
        )
        .unwrap();
        reg.register_override("mine-light", &ov);
        assert_eq!(
            reg.resolve("mine-light", true, None)
                .theme
                .diff
                .github_border,
            Rgb::from_hex(0x654321)
        );
    }

    #[test]
    fn a_theme_of_its_own_outlines_comment_cards_in_its_border_colour() {
        let mut reg = ThemeRegistry::builtin();
        let ov: ThemeOverride = toml::from_str(
            r##"
[chrome]
border = "#123456"
"##,
        )
        .unwrap();
        reg.register_override("mine", &ov);
        let theme = &reg.resolve("mine", true, None).theme;
        assert_eq!(theme.diff.comment_border, Rgb::from_hex(0x123456));

        let ov: ThemeOverride = toml::from_str(
            r##"
extends = "light"
[diff]
comment_border = "#654321"
"##,
        )
        .unwrap();
        reg.register_override("mine-light", &ov);
        let theme = &reg.resolve("mine-light", true, None).theme;
        assert_eq!(theme.diff.comment_border, Rgb::from_hex(0x654321));
    }

    /// A colour as the eye tells it from another (Oklab), as it is and as somebody sees it
    /// who does not see green or red (Machado and others, 2009).
    fn as_seen(color: Rgb) -> [[f32; 3]; 3] {
        type Matrix = [[f32; 3]; 3];
        const NO_GREEN: Matrix = [
            [0.367322, 0.860646, -0.227968],
            [0.280085, 0.672501, 0.047413],
            [-0.011820, 0.042940, 0.968881],
        ];
        const NO_RED: Matrix = [
            [0.152286, 1.052583, -0.204868],
            [0.114503, 0.786281, 0.099216],
            [-0.003882, -0.048116, 1.051998],
        ];
        const TO_LMS: Matrix = [
            [0.412_221_46, 0.536_332_55, 0.051_445_995],
            [0.211_903_5, 0.680_699_5, 0.107_396_96],
            [0.088_302_46, 0.281_718_85, 0.629_978_7],
        ];
        const TO_LAB: Matrix = [
            [0.210_454_26, 0.793_617_8, -0.004_072_047],
            [1.977_998_5, -2.428_592_2, 0.450_593_7],
            [0.025_904_037, 0.782_771_77, -0.808_675_77],
        ];
        let times = |m: &Matrix, v: [f32; 3]| {
            m.map(|row| row.iter().zip(v).map(|(a, b)| a * b).sum::<f32>())
        };
        let linear = [color.r, color.g, color.b].map(|channel| {
            let c = f32::from(channel) / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        });
        let lab = |rgb: [f32; 3]| times(&TO_LAB, times(&TO_LMS, rgb).map(|v| v.max(0.0).cbrt()));
        let without = |m| lab(times(m, linear).map(|v| v.clamp(0.0, 1.0)));
        [lab(linear), without(&NO_GREEN), without(&NO_RED)]
    }

    /// How far apart two colours are: seen as they are, and at worst with a colour blindness.
    fn apart(a: Rgb, b: Rgb) -> (f32, f32) {
        let (a, b) = (as_seen(a), as_seen(b));
        let far = |i: usize| {
            let square = |(x, y): (f32, f32)| (x - y) * (x - y);
            a[i].into_iter().zip(b[i]).map(square).sum::<f32>().sqrt()
        };
        (far(0), far(1).min(far(2)))
    }

    #[test]
    fn every_builtin_group_colour_shows_and_is_told_from_the_others_and_the_states() {
        let groups = &TriageBucket::ALL[1..];
        for &id in BUILTIN_THEME_IDS {
            let theme = Theme::builtin(id).unwrap_or_else(|| panic!("no built-in theme {id}"));
            let chrome = &theme.chrome;
            for (at, &group) in groups.iter().enumerate() {
                let color = theme.group_color(group);
                let name = format!("{id}: {} {}", group.label(), color.to_hex_string());
                for (on, surface) in [
                    ("bar", chrome.bar),
                    ("panel", chrome.panel),
                    ("background", chrome.bg),
                ] {
                    let ratio = color.contrast_ratio(surface);
                    assert!(ratio >= 3.0, "{name} has {ratio:.2}:1 on the {on}");
                }
                // Any two can be neighbours: a review need not have files of every group.
                for &other in &groups[at + 1..] {
                    let (seen, blind) = apart(color, theme.group_color(other));
                    let other = other.label();
                    assert!(seen >= 0.07, "{name} is like {other}: {seen:.3}");
                    assert!(
                        blind >= 0.03,
                        "{name} is like {other}: {blind:.3} colourblind"
                    );
                }
                // What says that something was done, the marks of comments and of the open file.
                for (what, state, least, least_blind) in [
                    ("reviewed", chrome.good, 0.12, 0.08),
                    ("look again", chrome.warn, 0.12, 0.08),
                    ("an error", chrome.crit, 0.10, 0.0),
                    ("a comment", chrome.accent_secondary, 0.10, 0.0),
                    ("the open file", chrome.ink, 0.11, 0.08),
                ] {
                    let (seen, blind) = apart(color, state);
                    assert!(seen >= least, "{name} is like {what}: {seen:.3}");
                    assert!(
                        blind >= least_blind,
                        "{name} is like {what}: {blind:.3} colourblind"
                    );
                }
            }
            // Generated files matter least, so theirs is the greyest.
            let strength = |group: TriageBucket| {
                let [_, a, b] = as_seen(theme.group_color(group))[0];
                a.hypot(b)
            };
            let generated = strength(TriageBucket::GeneratedOrBinary);
            assert!(
                groups[..4].iter().all(|&group| strength(group) > generated),
                "{id}"
            );
            assert_eq!(theme.group_color(TriageBucket::StaleOrFlagged), chrome.warn);
        }
    }

    #[test]
    fn a_theme_of_its_own_sets_its_group_colours_or_gets_ones_that_show() {
        let mut reg = ThemeRegistry::builtin();
        // Grey surfaces, on which the dark theme's own colours would be lost.
        let ov: ThemeOverride = toml::from_str(
            r##"
[chrome]
bg = "#4a4f58"
panel = "#454a53"
bar = "#40454d"
ink = "#ffffff"
[groups]
docs = "#123456"
"##,
        )
        .unwrap();
        assert!(!ov.is_empty());
        reg.register_override("mine", &ov);
        let theme = &reg.resolve("mine", true, None).theme;
        assert_eq!(theme.groups.docs, Rgb::from_hex(0x123456));
        assert!(Theme::dark().groups.source.contrast_ratio(theme.chrome.bg) < 3.0);
        for color in [
            theme.groups.source,
            theme.groups.tests,
            theme.groups.config,
            theme.groups.generated,
        ] {
            for on in [theme.chrome.bg, theme.chrome.panel, theme.chrome.bar] {
                assert!(color.contrast_ratio(on) >= 3.0, "{}", color.to_hex_string());
            }
        }

        // One that extends another inherits what it does not set.
        let ov: ThemeOverride =
            toml::from_str("extends = \"light\"\n[groups]\ntests = \"#654321\"").unwrap();
        reg.register_override("mine-light", &ov);
        let theme = &reg.resolve("mine-light", true, None).theme;
        assert_eq!(theme.groups.tests, Rgb::from_hex(0x654321));
        assert_eq!(theme.groups.source, Theme::light().groups.source);
    }

    #[test]
    fn a_theme_of_its_own_derives_its_blame_gradient_from_its_own_accent() {
        let mut reg = ThemeRegistry::builtin();
        let ov: ThemeOverride = toml::from_str(
            r##"
[chrome]
accent = "#123456"
"##,
        )
        .unwrap();
        reg.register_override("mine", &ov);
        let theme = &reg.resolve("mine", true, None).theme;
        let derived = BlamePalette::from_chrome(&theme.chrome);
        assert_eq!(theme.blame.fresh, derived.fresh);
        assert_eq!(theme.blame.older, derived.older);
        assert_ne!(
            theme.blame.fresh,
            Theme::dark().blame.fresh,
            "the gradient is the theme's own, not the preset's"
        );

        // A colour the theme names itself wins over the derived one.
        let ov: ThemeOverride = toml::from_str(
            r##"
extends = "light"
[blame]
fresh = "#654321"
"##,
        )
        .unwrap();
        reg.register_override("mine-light", &ov);
        let theme = &reg.resolve("mine-light", true, None).theme;
        assert_eq!(theme.blame.fresh, Rgb::from_hex(0x654321));
    }

    #[test]
    fn all_builtin_presets_resolve_with_consistent_polarity_and_legible_contrast() {
        let reg = ThemeRegistry::builtin();
        assert_eq!(reg.list().len(), BUILTIN_THEME_IDS.len());
        for &id in BUILTIN_THEME_IDS {
            let res = reg.resolve(id, true, None);
            assert_eq!(res.theme.id, id);
            assert!(res.fallback_warning.is_none());
            let bg_lum = res.theme.chrome.bg.relative_luminance();
            if res.theme.is_dark() {
                assert!(
                    bg_lum < 0.2,
                    "{id} marked dark but bg luminance is {bg_lum}"
                );
            } else {
                assert!(
                    bg_lum > 0.7,
                    "{id} marked light but bg luminance is {bg_lum}"
                );
            }
            let ratio = res.theme.chrome.ink.contrast_ratio(res.theme.chrome.bg);
            assert!(
                ratio >= 4.5,
                "{id} ink/bg contrast ratio {ratio:.2} should meet WCAG AA (>= 4.5)"
            );
        }

        // Verify popular preset aliases resolve cleanly.
        assert_eq!(
            reg.resolve("mocha", true, None).theme.id,
            "catppuccin-mocha"
        );
        assert_eq!(
            reg.resolve("latte", true, None).theme.id,
            "catppuccin-latte"
        );
        assert_eq!(
            reg.resolve("tokyonight", true, None).theme.id,
            "tokyo-night"
        );
        assert_eq!(reg.resolve("gruvbox", true, None).theme.id, "gruvbox-dark");
        assert_eq!(
            reg.resolve("solarized", true, None).theme.id,
            "solarized-dark"
        );
    }
}
