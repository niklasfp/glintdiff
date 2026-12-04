//! Frontend-neutral font settings form shared by `glintdiff-tui` and `glintdiff-gui`.
//!
//! [`FontConfig`](crate::config::FontConfig) is the persisted model. This module turns it into
//! what a Settings UI needs: the roles and rows to show, their labels, hints and formatted
//! values, how a row steps, which installed families to suggest, and the resolved text metrics
//! the desktop app renders with. Both frontends render these rows and write identical config;
//! only `glintdiff-gui` applies the fonts, because a terminal owns its own font.

use crate::config::{
    DEFAULT_CODE_FONT_SIZE, DEFAULT_INTERFACE_FONT_SIZE, FontConfig, MAX_CODE_BOLD_WEIGHT,
    MAX_CODE_FONT_SIZE, MAX_CODE_LINE_HEIGHT, MAX_FONT_LETTER_SPACING, MAX_INTERFACE_FONT_SIZE,
    MAX_INTERFACE_LINE_HEIGHT, MIN_CODE_BOLD_WEIGHT, MIN_CODE_FONT_SIZE, MIN_CODE_LINE_HEIGHT,
    MIN_FONT_LETTER_SPACING, MIN_INTERFACE_FONT_SIZE, MIN_INTERFACE_LINE_HEIGHT,
};

/// Shown wherever the font settings appear in the terminal UI.
pub const TERMINAL_FONT_NOTE: &str = "Applies to the desktop app. Terminal font, size and ligatures are set in your terminal emulator.";

/// Most families a font picker lists at once; the rest are reached by typing.
pub const MAX_FONT_PICKER_CHOICES: usize = 40;

/// Most installed families kept from the system font list.
pub const MAX_FONT_CATALOG_ENTRIES: usize = 4096;

/// One line of the code font preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewLine {
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    /// `' '` context, `'-'` removed or `'+'` added.
    pub sign: char,
    /// Syntax highlighting language of `text`.
    pub language: &'static str,
    pub text: &'static str,
}

/// Sample diff for the code preview: an emphasised heading, look-alike glyphs (`0O1lI`) and
/// character pairs some fonts join (`->`, `!=`, `>=`).
pub const CODE_PREVIEW_LINES: [PreviewLine; 4] = [
    PreviewLine {
        old_line: Some(11),
        new_line: Some(11),
        sign: ' ',
        language: "markdown",
        text: "## Review notes",
    },
    PreviewLine {
        old_line: Some(12),
        new_line: Some(12),
        sign: ' ',
        language: "rust",
        text: "fn main() -> Result<()> {",
    },
    PreviewLine {
        old_line: Some(13),
        new_line: None,
        sign: '-',
        language: "rust",
        text: "    let x = 0O1lI != \"il1\";",
    },
    PreviewLine {
        old_line: None,
        new_line: Some(13),
        sign: '+',
        language: "rust",
        text: "    let x = 0O1lI >= \"il1\";  // comment",
    },
];

/// Sample sentence for the interface preview.
pub const INTERFACE_PREVIEW_TEXT: &str = "Review 12 files · 3 open comments";

/// Code fonts suggested when the system font list is unavailable.
const CURATED_CODE_FAMILIES: &[&str] = &[
    "JetBrains Mono",
    "Fira Code",
    "Cascadia Code",
    "SF Mono",
    "Menlo",
    "Monaco",
    "Consolas",
    "Source Code Pro",
    "IBM Plex Mono",
    "Hack",
    "Iosevka",
    "DejaVu Sans Mono",
    "Ubuntu Mono",
];

/// Interface fonts suggested when the system font list is unavailable.
const CURATED_INTERFACE_FAMILIES: &[&str] = &[
    "Inter",
    "Helvetica Neue",
    "Segoe UI",
    "Roboto",
    "Noto Sans",
    "Ubuntu",
    "Cantarell",
    "IBM Plex Sans",
    "Source Sans 3",
    "Open Sans",
];

/// The two user-facing font roles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FontRole {
    /// Diffs, source view, line numbers and inline code.
    Code,
    /// Labels, navigator rows, comments and other chrome text.
    Interface,
}

impl FontRole {
    /// Roles in display order.
    pub const ALL: [Self; 2] = [Self::Code, Self::Interface];

    pub fn title(self) -> &'static str {
        match self {
            Self::Code => "Code",
            Self::Interface => "Interface",
        }
    }

    /// What the role's font is used for.
    pub fn purpose(self) -> &'static str {
        match self {
            Self::Code => "Diffs, source view and line numbers",
            Self::Interface => "Labels, file navigator and comments",
        }
    }

    /// Stable identifier used in element keys and config field names.
    pub fn key(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Interface => "interface",
        }
    }

    /// Rows to show for this role, in display order.
    pub fn fields(self) -> &'static [FontField] {
        match self {
            Self::Code => &[
                FontField::Family,
                FontField::Size,
                FontField::LineHeight,
                FontField::LetterSpacing,
                FontField::BoldWeight,
            ],
            Self::Interface => &[
                FontField::Family,
                FontField::Size,
                FontField::LineHeight,
                FontField::LetterSpacing,
            ],
        }
    }

    /// What an empty family resolves to.
    pub fn default_family_label(self) -> &'static str {
        match self {
            Self::Code => "Default (system monospace)",
            Self::Interface => "Default (Inter)",
        }
    }

    fn curated_families(self) -> &'static [&'static str] {
        match self {
            Self::Code => CURATED_CODE_FAMILIES,
            Self::Interface => CURATED_INTERFACE_FAMILIES,
        }
    }
}

/// One editable row of a role's font settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FontField {
    Family,
    Size,
    LineHeight,
    LetterSpacing,
    BoldWeight,
}

impl FontField {
    /// Stable identifier used in element keys.
    pub fn key(self) -> &'static str {
        match self {
            Self::Family => "family",
            Self::Size => "size",
            Self::LineHeight => "line-height",
            Self::LetterSpacing => "letter-spacing",
            Self::BoldWeight => "bold-weight",
        }
    }

    /// Whether the row is free text rather than a stepped number.
    pub fn is_text(self) -> bool {
        self == Self::Family
    }
}

/// Display metadata for a [`FontField`] of a [`FontRole`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontFieldInfo {
    pub label: &'static str,
    /// Short explanation shown next to the row.
    pub hint: &'static str,
    /// Example value shown while a text row is empty.
    pub placeholder: &'static str,
    /// Lowercase words the settings search matches this row on.
    pub keywords: &'static str,
}

/// Every `(role, field)` row in display order.
pub fn font_rows() -> impl Iterator<Item = (FontRole, FontField)> {
    FontRole::ALL
        .into_iter()
        .flat_map(|role| role.fields().iter().map(move |&field| (role, field)))
}

/// Number of rows [`font_rows`] yields.
pub fn font_row_count() -> usize {
    FontRole::ALL.iter().map(|role| role.fields().len()).sum()
}

/// Label, hint, placeholder and search keywords for a row.
pub fn field_info(role: FontRole, field: FontField) -> FontFieldInfo {
    let (label, hint, placeholder, keywords) = match (field, role) {
        (FontField::Family, FontRole::Code) => (
            "Code font",
            "family name or list; blank = system monospace",
            "JetBrains Mono, Menlo",
            "fonts code font family typeface monospace diff source",
        ),
        (FontField::Family, FontRole::Interface) => (
            "Interface font",
            "family name or list; blank = Inter",
            "Inter, Helvetica Neue",
            "fonts interface ui font family typeface sans labels",
        ),
        (FontField::Size, FontRole::Code) => (
            "Code size",
            "8–32 pt",
            "",
            "fonts code font size points larger smaller zoom text accessibility",
        ),
        (FontField::Size, FontRole::Interface) => (
            "Interface size",
            "9–24 pt",
            "",
            "fonts interface ui font size points larger smaller text accessibility",
        ),
        (FontField::LineHeight, FontRole::Code) => (
            "Code line height",
            "1.0–2.5 × size",
            "",
            "fonts code line height spacing leading rows",
        ),
        (FontField::LineHeight, FontRole::Interface) => (
            "Interface line height",
            "1.0–2.0 × size",
            "",
            "fonts interface ui line height spacing leading",
        ),
        (FontField::LetterSpacing, FontRole::Code) => (
            "Code letter spacing",
            "−1.0–3.0 pt between characters",
            "",
            "fonts code letter spacing tracking kerning characters",
        ),
        (FontField::LetterSpacing, FontRole::Interface) => (
            "Interface letter spacing",
            "−1.0–3.0 pt between characters",
            "",
            "fonts interface ui letter spacing tracking kerning characters",
        ),
        (FontField::BoldWeight, _) => (
            "Code bold weight",
            "emphasised code such as Markdown headings",
            "",
            "fonts code bold weight semibold emphasis headings",
        ),
    };
    FontFieldInfo {
        label,
        hint,
        placeholder,
        keywords,
    }
}

/// The configured family of a role (untrimmed, as typed).
pub fn family(fonts: &FontConfig, role: FontRole) -> &str {
    match role {
        FontRole::Code => &fonts.code.family,
        FontRole::Interface => &fonts.interface.family,
    }
}

/// Sets the family of a role, trimming surrounding whitespace.
pub fn set_family(fonts: &mut FontConfig, role: FontRole, family: &str) {
    let value = family.trim().to_string();
    match role {
        FontRole::Code => fonts.code.family = value,
        FontRole::Interface => fonts.interface.family = value,
    }
}

/// Formatted current value of a row, clamped the way it will render.
pub fn field_value_label(fonts: &FontConfig, role: FontRole, field: FontField) -> String {
    let resolved = ResolvedFonts::from_config(fonts);
    match (field, role) {
        (FontField::Family, _) => match role {
            FontRole::Code => fonts.code.family_list(),
            FontRole::Interface => fonts.interface.family_list(),
        }
        .map_or_else(|| role.default_family_label().to_string(), str::to_string),
        (FontField::Size, FontRole::Code) => format!("{} pt", trim_number(resolved.mono.size, 1)),
        (FontField::Size, FontRole::Interface) => {
            format!("{} pt", trim_number(resolved.ui.size, 1))
        }
        (FontField::LineHeight, FontRole::Code) => format!(
            "{:.2} ({} px)",
            fonts.code.clamped_line_height(),
            trim_number(resolved.mono.line_height, 1)
        ),
        (FontField::LineHeight, FontRole::Interface) => format!(
            "{:.2} ({} px)",
            fonts.interface.clamped_line_height(),
            trim_number(resolved.ui.line_height, 1)
        ),
        (FontField::LetterSpacing, FontRole::Code) => spacing_label(resolved.code_letter_spacing),
        (FontField::LetterSpacing, FontRole::Interface) => {
            spacing_label(resolved.interface_letter_spacing)
        }
        (FontField::BoldWeight, _) => weight_label(fonts.code.clamped_bold_weight()),
    }
}

/// Letter spacing to one decimal, never as a negative zero.
fn spacing_label(points: f32) -> String {
    let tenths = (points * 10.0).round() / 10.0;
    format!("{:.1} pt", if tenths == 0.0 { 0.0 } else { tenths })
}

/// Human name of a font weight, e.g. `"Semibold (600)"`.
pub fn weight_label(weight: u16) -> String {
    let name = match weight {
        400 => "Regular",
        500 => "Medium",
        600 => "Semibold",
        700 => "Bold",
        800 => "Extrabold",
        900 => "Black",
        _ => return weight.to_string(),
    };
    format!("{name} ({weight})")
}

/// Moves a numeric row `steps` increments up (positive) or down (negative), staying in range.
///
/// Values land on the row's step grid, so stepping from a hand-edited value snaps to the next
/// grid line. Returns whether the value changed; text rows never change.
pub fn step_field(fonts: &mut FontConfig, role: FontRole, field: FontField, steps: i32) -> bool {
    if steps == 0 {
        return false;
    }
    let before = fonts.clone();
    match (field, role) {
        (FontField::Family, _) => {}
        (FontField::Size, FontRole::Code) => {
            fonts.code.size = step_float(
                fonts.code.clamped_size(),
                0.5,
                steps,
                MIN_CODE_FONT_SIZE,
                MAX_CODE_FONT_SIZE,
            );
        }
        (FontField::Size, FontRole::Interface) => {
            fonts.interface.size = step_float(
                fonts.interface.clamped_size(),
                0.5,
                steps,
                MIN_INTERFACE_FONT_SIZE,
                MAX_INTERFACE_FONT_SIZE,
            );
        }
        (FontField::LineHeight, FontRole::Code) => {
            fonts.code.line_height = step_float(
                fonts.code.clamped_line_height(),
                0.05,
                steps,
                MIN_CODE_LINE_HEIGHT,
                MAX_CODE_LINE_HEIGHT,
            );
        }
        (FontField::LineHeight, FontRole::Interface) => {
            fonts.interface.line_height = step_float(
                fonts.interface.clamped_line_height(),
                0.05,
                steps,
                MIN_INTERFACE_LINE_HEIGHT,
                MAX_INTERFACE_LINE_HEIGHT,
            );
        }
        (FontField::LetterSpacing, FontRole::Code) => {
            fonts.code.letter_spacing = step_float(
                fonts.code.clamped_letter_spacing(),
                0.1,
                steps,
                MIN_FONT_LETTER_SPACING,
                MAX_FONT_LETTER_SPACING,
            );
        }
        (FontField::LetterSpacing, FontRole::Interface) => {
            fonts.interface.letter_spacing = step_float(
                fonts.interface.clamped_letter_spacing(),
                0.1,
                steps,
                MIN_FONT_LETTER_SPACING,
                MAX_FONT_LETTER_SPACING,
            );
        }
        (FontField::BoldWeight, _) => {
            let grid = i32::from(fonts.code.clamped_bold_weight()) / 50;
            let exact = i32::from(fonts.code.clamped_bold_weight()) % 50 == 0;
            let base = if steps < 0 && !exact { grid + 1 } else { grid };
            let next = (base + steps) * 50;
            fonts.code.bold_weight = next.clamp(
                i32::from(MIN_CODE_BOLD_WEIGHT),
                i32::from(MAX_CODE_BOLD_WEIGHT),
            ) as u16;
        }
    }
    *fonts != before
}

/// Whether a numeric row can still move in the direction of `steps`.
pub fn can_step(fonts: &FontConfig, role: FontRole, field: FontField, steps: i32) -> bool {
    let mut probe = fonts.clone();
    step_field(&mut probe, role, field, steps)
}

/// Restores one role's font settings to their defaults.
pub fn reset_role(fonts: &mut FontConfig, role: FontRole) {
    match role {
        FontRole::Code => fonts.code = Default::default(),
        FontRole::Interface => fonts.interface = Default::default(),
    }
}

/// Steps `value` along a grid of `step`, snapping off-grid values to the next grid line in the
/// direction of travel.
fn step_float(value: f32, step: f32, steps: i32, min: f32, max: f32) -> f32 {
    let position = f64::from(value) / f64::from(step);
    let base = if steps > 0 {
        (position + 1e-3).floor()
    } else {
        (position - 1e-3).ceil()
    };
    let next = (base + f64::from(steps)) * f64::from(step);
    let rounded = (next * 100.0).round() / 100.0;
    (rounded as f32).clamp(min, max)
}

/// Formats `value` with at most `decimals` decimals, without trailing zeros.
fn trim_number(value: f32, decimals: usize) -> String {
    let text = format!("{value:.decimals$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        text
    }
}

/// Size and line height of one text style, in points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextMetrics {
    pub size: f32,
    pub line_height: f32,
}

/// The text metrics the desktop app renders with, derived from a [`FontConfig`].
///
/// Only the two base sizes are configured; the secondary styles keep their fixed offsets from
/// the base size and share its line-height ratio. Line heights are whole pixels so rows stay
/// crisp, which also makes the default config reproduce the original fixed metrics exactly.
/// Every value is clamped and finite whatever the config holds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedFonts {
    /// Body text and emphasised labels.
    pub ui: TextMetrics,
    /// Toolbar buttons, navigator rows and captions.
    pub small: TextMetrics,
    /// Group headings.
    pub section_heading: TextMetrics,
    /// Diff and source code.
    pub mono: TextMetrics,
    /// Line numbers, counters and tree glyphs.
    pub mono_small: TextMetrics,
    /// Extra tracking for interface text, in points.
    pub interface_letter_spacing: f32,
    /// Extra tracking for code text, in points.
    pub code_letter_spacing: f32,
    /// Weight of emphasised code.
    pub code_bold_weight: f32,
    /// Interface size relative to its default, for scaling built-in widget text.
    pub interface_scale: f32,
}

impl Default for ResolvedFonts {
    fn default() -> Self {
        Self::from_config(&FontConfig::default())
    }
}

impl ResolvedFonts {
    /// Resolves `fonts` in constant time without allocating.
    pub fn from_config(fonts: &FontConfig) -> Self {
        let ui_size = fonts.interface.clamped_size();
        let ui = base_metrics(ui_size, fonts.interface.clamped_line_height());
        let mono_size = fonts.code.clamped_size();
        let mono = base_metrics(mono_size, fonts.code.clamped_line_height());
        Self {
            ui,
            small: derived_metrics(ui, ui_size - 1.0),
            section_heading: derived_metrics(ui, ui_size - 2.0),
            mono,
            mono_small: derived_metrics(mono, mono_size - 1.0),
            interface_letter_spacing: fonts.interface.clamped_letter_spacing(),
            code_letter_spacing: fonts.code.clamped_letter_spacing(),
            code_bold_weight: f32::from(fonts.code.clamped_bold_weight()),
            interface_scale: ui_size / DEFAULT_INTERFACE_FONT_SIZE,
        }
    }

    /// Code size relative to its default.
    pub fn code_scale(&self) -> f32 {
        self.mono.size / DEFAULT_CODE_FONT_SIZE
    }
}

fn base_metrics(size: f32, line_height: f32) -> TextMetrics {
    TextMetrics {
        size,
        line_height: (size * line_height).round().max(size.ceil()),
    }
}

/// A smaller companion style: `size` with the base style's line-height ratio, rounded down to a
/// whole pixel but never shorter than the glyphs.
fn derived_metrics(base: TextMetrics, size: f32) -> TextMetrics {
    let scaled = (base.line_height * size / base.size + 1e-3).floor();
    TextMetrics {
        size,
        line_height: scaled.max(size.ceil()),
    }
}

/// CSS-style family list for a renderer's font slot: the configured families followed by the
/// renderer's own default, so an uninstalled family falls back instead of failing.
///
/// Each configured name is re-quoted, so whatever was typed (stray quotes, semicolons, braces)
/// cannot break the list and take the trailing default with it.
pub fn slot_family_list(configured: Option<&str>, renderer_default: &str) -> String {
    let mut list = String::new();
    for name in configured.into_iter().flat_map(family_names) {
        if generic_family_monospace(name).is_some() {
            list.push_str(name);
        } else {
            let safe: String = name
                .chars()
                .filter(|c| !matches!(c, '"' | '\\') && !c.is_control())
                .collect();
            if safe.trim().is_empty() {
                continue;
            }
            list.push('"');
            list.push_str(safe.trim());
            list.push('"');
        }
        list.push_str(", ");
    }
    list.push_str(renderer_default);
    list
}

/// A font family installed on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontFamilyEntry {
    pub name: String,
    /// Whether every glyph has the same advance width.
    pub monospace: bool,
}

/// How a configured family resolves against the installed families.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontFamilyStatus {
    /// No family configured: the platform default is used.
    Default,
    /// The first installed family of the list.
    Installed { monospace: bool },
    /// None of the listed families is installed: the platform default is used.
    NotInstalled,
    /// The installed families are not known (still loading, or unsupported here).
    Unknown,
}

/// Resolves `family` (a name or CSS-style list) against `catalog`.
pub fn family_status(family: &str, catalog: Option<&[FontFamilyEntry]>) -> FontFamilyStatus {
    let mut names = family_names(family).peekable();
    if names.peek().is_none() {
        return FontFamilyStatus::Default;
    }
    let Some(catalog) = catalog else {
        return FontFamilyStatus::Unknown;
    };
    for name in names {
        if let Some(monospace) = generic_family_monospace(name) {
            return FontFamilyStatus::Installed { monospace };
        }
        if let Some(entry) = catalog.iter().find(|e| e.name.eq_ignore_ascii_case(name)) {
            return FontFamilyStatus::Installed {
                monospace: entry.monospace,
            };
        }
    }
    FontFamilyStatus::NotInstalled
}

/// Non-blocking note to show beside a family row, if any.
pub fn family_status_hint(role: FontRole, status: FontFamilyStatus) -> Option<&'static str> {
    match (status, role) {
        (FontFamilyStatus::NotInstalled, _) => Some("Font not installed, using default"),
        (FontFamilyStatus::Installed { monospace: false }, FontRole::Code) => {
            Some("Not monospaced: diff alignment assumes a fixed-width font")
        }
        _ => None,
    }
}

/// The family names of a CSS-style list, trimmed and unquoted.
fn family_names(family: &str) -> impl Iterator<Item = &str> {
    family
        .split(',')
        .map(|name| name.trim().trim_matches(['"', '\'']).trim())
        .filter(|name| !name.is_empty())
}

/// Whether `name` is a CSS generic family, and if so whether it is monospaced.
fn generic_family_monospace(name: &str) -> Option<bool> {
    const GENERIC: [(&str, bool); 8] = [
        ("monospace", true),
        ("ui-monospace", true),
        ("sans-serif", false),
        ("serif", false),
        ("system-ui", false),
        ("ui-sans-serif", false),
        ("ui-serif", false),
        ("ui-rounded", false),
    ];
    GENERIC
        .iter()
        .find(|(generic, _)| generic.eq_ignore_ascii_case(name))
        .map(|&(_, monospace)| monospace)
}

/// One family offered by a font picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontChoice<'a> {
    pub name: &'a str,
    /// Whether the family is monospaced, when known.
    pub monospace: Option<bool>,
    /// Whether this is the family the role currently uses.
    pub selected: bool,
}

/// The families a font picker shows, bounded to [`MAX_FONT_PICKER_CHOICES`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontChoices<'a> {
    pub choices: Vec<FontChoice<'a>>,
    /// Matching families, including those beyond the bound.
    pub total: usize,
    /// Whether the choices come from the installed families rather than the curated list.
    pub installed: bool,
}

impl FontChoices<'_> {
    /// Matching families not shown because of the bound.
    pub fn hidden(&self) -> usize {
        self.total.saturating_sub(self.choices.len())
    }
}

/// Families to offer for `role` given what is typed in its family row.
///
/// With a known `catalog` these are installed families (monospaced first for code); otherwise a
/// short curated list. What is typed narrows the list, unless it already names a listed family
/// or is a list of several, in which case everything is offered.
pub fn font_choices<'a>(
    role: FontRole,
    typed: &str,
    catalog: Option<&'a [FontFamilyEntry]>,
) -> FontChoices<'a> {
    let typed = typed.trim();
    let current = family_names(typed).next().unwrap_or_default();
    let installed = catalog.is_some_and(|c| !c.is_empty());

    let mut all: Vec<FontChoice<'a>> = match catalog.filter(|c| !c.is_empty()) {
        Some(catalog) => catalog
            .iter()
            .map(|entry| FontChoice {
                name: entry.name.as_str(),
                monospace: Some(entry.monospace),
                selected: entry.name.eq_ignore_ascii_case(current),
            })
            .collect(),
        None => role
            .curated_families()
            .iter()
            .map(|&name| FontChoice {
                name,
                monospace: None,
                selected: name.eq_ignore_ascii_case(current),
            })
            .collect(),
    };

    let narrows = !typed.is_empty() && !typed.contains(',') && !all.iter().any(|c| c.selected);
    if narrows {
        let needle = typed.to_lowercase();
        all.retain(|choice| {
            let name = choice.name.to_lowercase();
            needle.split_whitespace().all(|token| name.contains(token))
        });
    }
    if role == FontRole::Code {
        // Stable: keeps the alphabetical order within each group.
        all.sort_by_key(|choice| choice.monospace == Some(false));
    }

    let total = all.len();
    all.truncate(MAX_FONT_PICKER_CHOICES);
    FontChoices {
        choices: all,
        total,
        installed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CodeFontConfig, InterfaceFontConfig};

    fn catalog() -> Vec<FontFamilyEntry> {
        [
            ("Arial", false),
            ("Fira Code", true),
            ("Helvetica Neue", false),
            ("JetBrains Mono", true),
            ("Menlo", true),
        ]
        .into_iter()
        .map(|(name, monospace)| FontFamilyEntry {
            name: name.to_string(),
            monospace,
        })
        .collect()
    }

    #[test]
    fn default_config_reproduces_the_original_fixed_metrics() {
        let r = ResolvedFonts::default();
        assert_eq!((r.ui.size, r.ui.line_height), (12.5, 17.0));
        assert_eq!((r.small.size, r.small.line_height), (11.5, 15.0));
        assert_eq!(
            (r.section_heading.size, r.section_heading.line_height),
            (10.5, 14.0)
        );
        assert_eq!((r.mono.size, r.mono.line_height), (12.0, 17.0));
        assert_eq!((r.mono_small.size, r.mono_small.line_height), (11.0, 15.0));
        assert_eq!(r.interface_letter_spacing, 0.0);
        assert_eq!(r.code_letter_spacing, 0.0);
        assert_eq!(r.code_bold_weight, 650.0);
        assert_eq!(r.interface_scale, 1.0);
        assert_eq!(r.code_scale(), 1.0);
    }

    #[test]
    fn resolved_metrics_are_clamped_finite_and_never_clip_glyphs() {
        let wild = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -50.0, 1e9];
        for &size in &wild {
            for &line_height in &wild {
                let fonts = FontConfig {
                    interface: InterfaceFontConfig {
                        size,
                        line_height,
                        letter_spacing: size,
                        ..Default::default()
                    },
                    code: CodeFontConfig {
                        size,
                        line_height,
                        letter_spacing: line_height,
                        bold_weight: 9999,
                        ..Default::default()
                    },
                };
                let r = ResolvedFonts::from_config(&fonts);
                for m in [r.ui, r.small, r.section_heading, r.mono, r.mono_small] {
                    assert!(m.size.is_finite() && m.size >= 6.0 && m.size <= 32.0);
                    assert!(m.line_height.is_finite() && m.line_height >= m.size);
                    assert_eq!(m.line_height.fract(), 0.0, "whole-pixel line height");
                }
                assert!((MIN_INTERFACE_FONT_SIZE..=MAX_INTERFACE_FONT_SIZE).contains(&r.ui.size));
                assert!((MIN_CODE_FONT_SIZE..=MAX_CODE_FONT_SIZE).contains(&r.mono.size));
                assert!((-1.0..=3.0).contains(&r.interface_letter_spacing));
                assert!((-1.0..=3.0).contains(&r.code_letter_spacing));
                assert_eq!(r.code_bold_weight, 900.0);
            }
        }
    }

    #[test]
    fn extremes_scale_secondary_styles_with_the_base() {
        let mut fonts = FontConfig::default();
        fonts.code.size = MAX_CODE_FONT_SIZE;
        fonts.code.line_height = MAX_CODE_LINE_HEIGHT;
        fonts.interface.size = MIN_INTERFACE_FONT_SIZE;
        fonts.interface.line_height = MIN_INTERFACE_LINE_HEIGHT;
        let r = ResolvedFonts::from_config(&fonts);
        assert_eq!((r.mono.size, r.mono.line_height), (32.0, 80.0));
        assert_eq!((r.mono_small.size, r.mono_small.line_height), (31.0, 77.0));
        assert_eq!((r.ui.size, r.ui.line_height), (9.0, 9.0));
        assert_eq!((r.small.size, r.small.line_height), (8.0, 8.0));
        assert_eq!(
            (r.section_heading.size, r.section_heading.line_height),
            (7.0, 7.0)
        );
    }

    #[test]
    fn stepping_snaps_to_the_grid_and_stops_at_the_bounds() {
        let mut fonts = FontConfig::default();
        assert!(step_field(&mut fonts, FontRole::Code, FontField::Size, 1));
        assert_eq!(fonts.code.size, 12.5);
        assert!(step_field(&mut fonts, FontRole::Code, FontField::Size, -3));
        assert_eq!(fonts.code.size, 11.0);

        // 1.42 is off the 0.05 grid: up goes to 1.45, down to 1.40.
        assert!(step_field(
            &mut fonts,
            FontRole::Code,
            FontField::LineHeight,
            1
        ));
        assert!((fonts.code.line_height - 1.45).abs() < 1e-6);
        fonts.code.line_height = 1.42;
        assert!(step_field(
            &mut fonts,
            FontRole::Code,
            FontField::LineHeight,
            -1
        ));
        assert!((fonts.code.line_height - 1.40).abs() < 1e-6);

        assert!(step_field(
            &mut fonts,
            FontRole::Interface,
            FontField::LetterSpacing,
            -1
        ));
        assert!((fonts.interface.letter_spacing + 0.1).abs() < 1e-6);
        assert!(step_field(
            &mut fonts,
            FontRole::Interface,
            FontField::LetterSpacing,
            1
        ));
        assert_eq!(fonts.interface.letter_spacing, 0.0);

        fonts.code.size = MAX_CODE_FONT_SIZE;
        assert!(!step_field(&mut fonts, FontRole::Code, FontField::Size, 1));
        assert!(!can_step(&fonts, FontRole::Code, FontField::Size, 1));
        assert!(can_step(&fonts, FontRole::Code, FontField::Size, -1));
        fonts.interface.size = MIN_INTERFACE_FONT_SIZE;
        assert!(!step_field(
            &mut fonts,
            FontRole::Interface,
            FontField::Size,
            -1
        ));

        assert!(step_field(
            &mut fonts,
            FontRole::Code,
            FontField::BoldWeight,
            1
        ));
        assert_eq!(fonts.code.bold_weight, 700);
        fonts.code.bold_weight = 610;
        assert!(step_field(
            &mut fonts,
            FontRole::Code,
            FontField::BoldWeight,
            -1
        ));
        assert_eq!(fonts.code.bold_weight, 600);
        fonts.code.bold_weight = 900;
        assert!(!step_field(
            &mut fonts,
            FontRole::Code,
            FontField::BoldWeight,
            1
        ));

        assert!(!step_field(
            &mut fonts,
            FontRole::Code,
            FontField::Family,
            1
        ));
        assert!(!step_field(&mut fonts, FontRole::Code, FontField::Size, 0));
    }

    #[test]
    fn stepping_out_of_range_values_recovers_into_range() {
        let mut fonts = FontConfig::default();
        fonts.code.size = f32::NAN;
        assert!(step_field(&mut fonts, FontRole::Code, FontField::Size, 1));
        assert_eq!(fonts.code.size, 12.5);
        fonts.interface.line_height = 99.0;
        assert!(step_field(
            &mut fonts,
            FontRole::Interface,
            FontField::LineHeight,
            -1
        ));
        assert!((fonts.interface.line_height - 1.95).abs() < 1e-6);
    }

    #[test]
    fn value_labels_show_what_will_render() {
        let mut fonts = FontConfig::default();
        let label = |fonts: &FontConfig, role, field| field_value_label(fonts, role, field);
        assert_eq!(
            label(&fonts, FontRole::Code, FontField::Family),
            "Default (system monospace)"
        );
        assert_eq!(
            label(&fonts, FontRole::Interface, FontField::Family),
            "Default (Inter)"
        );
        assert_eq!(label(&fonts, FontRole::Code, FontField::Size), "12 pt");
        assert_eq!(
            label(&fonts, FontRole::Interface, FontField::Size),
            "12.5 pt"
        );
        assert_eq!(
            label(&fonts, FontRole::Code, FontField::LineHeight),
            "1.42 (17 px)"
        );
        assert_eq!(
            label(&fonts, FontRole::Interface, FontField::LineHeight),
            "1.36 (17 px)"
        );
        assert_eq!(
            label(&fonts, FontRole::Code, FontField::LetterSpacing),
            "0.0 pt"
        );
        assert_eq!(label(&fonts, FontRole::Code, FontField::BoldWeight), "650");

        fonts.code.family = "  JetBrains Mono, Menlo ".to_string();
        fonts.code.size = 500.0;
        fonts.code.bold_weight = 600;
        fonts.interface.letter_spacing = -0.04;
        assert_eq!(
            label(&fonts, FontRole::Code, FontField::Family),
            "JetBrains Mono, Menlo"
        );
        assert_eq!(label(&fonts, FontRole::Code, FontField::Size), "32 pt");
        assert_eq!(
            label(&fonts, FontRole::Code, FontField::BoldWeight),
            "Semibold (600)"
        );
        assert_eq!(
            label(&fonts, FontRole::Interface, FontField::LetterSpacing),
            "0.0 pt"
        );
        fonts.interface.letter_spacing = -0.5;
        assert_eq!(
            label(&fonts, FontRole::Interface, FontField::LetterSpacing),
            "-0.5 pt"
        );
    }

    #[test]
    fn rows_cover_every_role_field_once_with_metadata() {
        let rows: Vec<_> = font_rows().collect();
        assert_eq!(rows.len(), font_row_count());
        assert_eq!(rows.len(), 9);
        assert_eq!(rows[0], (FontRole::Code, FontField::Family));
        assert_eq!(rows[5], (FontRole::Interface, FontField::Family));
        for (role, field) in rows {
            let info = field_info(role, field);
            assert!(!info.label.is_empty() && !info.hint.is_empty());
            assert!(info.keywords.starts_with("fonts "));
            assert_eq!(info.keywords, info.keywords.to_lowercase());
            assert_eq!(field.is_text(), !info.placeholder.is_empty());
        }
    }

    #[test]
    fn set_family_trims_and_reset_role_restores_defaults() {
        let mut fonts = FontConfig::default();
        set_family(&mut fonts, FontRole::Code, "  Fira Code  ");
        set_family(&mut fonts, FontRole::Interface, "Helvetica Neue");
        fonts.code.size = 20.0;
        assert_eq!(family(&fonts, FontRole::Code), "Fira Code");
        assert_eq!(family(&fonts, FontRole::Interface), "Helvetica Neue");

        reset_role(&mut fonts, FontRole::Code);
        assert_eq!(fonts.code, CodeFontConfig::default());
        assert_eq!(fonts.interface.family, "Helvetica Neue");
        reset_role(&mut fonts, FontRole::Interface);
        assert_eq!(fonts, FontConfig::default());
    }

    #[test]
    fn slot_family_list_always_ends_in_the_renderer_default() {
        assert_eq!(slot_family_list(None, "ui-monospace"), "ui-monospace");
        assert_eq!(slot_family_list(Some("  "), "Inter"), "Inter");
        assert_eq!(
            slot_family_list(Some("JetBrains Mono, 'Menlo'"), "ui-monospace"),
            "\"JetBrains Mono\", \"Menlo\", ui-monospace"
        );
        // Generic keywords stay keywords.
        assert_eq!(
            slot_family_list(Some("Fira Code, monospace"), "ui-monospace"),
            "\"Fira Code\", monospace, ui-monospace"
        );
        // Nothing typed can unbalance the list or drop the default.
        assert_eq!(
            slot_family_list(Some("\"Unclosed, ,, a\"b\\c; {}"), "ui-monospace"),
            "\"Unclosed\", \"abc; {}\", ui-monospace"
        );
        assert_eq!(slot_family_list(Some("\"\", '\\'"), "Inter"), "Inter");
    }

    #[test]
    fn family_status_resolves_lists_generics_and_missing_fonts() {
        let cat = catalog();
        let cat = Some(cat.as_slice());
        assert_eq!(family_status("", cat), FontFamilyStatus::Default);
        assert_eq!(family_status("  , ", cat), FontFamilyStatus::Default);
        assert_eq!(family_status("Menlo", None), FontFamilyStatus::Unknown);
        assert_eq!(
            family_status("menlo", cat),
            FontFamilyStatus::Installed { monospace: true }
        );
        assert_eq!(
            family_status("Nope Mono, 'Arial'", cat),
            FontFamilyStatus::Installed { monospace: false }
        );
        assert_eq!(
            family_status("Nope Mono, monospace", cat),
            FontFamilyStatus::Installed { monospace: true }
        );
        assert_eq!(
            family_status("Nope Mono", cat),
            FontFamilyStatus::NotInstalled
        );

        assert_eq!(
            family_status_hint(FontRole::Code, FontFamilyStatus::NotInstalled),
            Some("Font not installed, using default")
        );
        assert!(
            family_status_hint(
                FontRole::Code,
                FontFamilyStatus::Installed { monospace: false }
            )
            .is_some_and(|h| h.contains("monospaced"))
        );
        assert_eq!(
            family_status_hint(
                FontRole::Interface,
                FontFamilyStatus::Installed { monospace: false }
            ),
            None
        );
        assert_eq!(
            family_status_hint(FontRole::Code, FontFamilyStatus::Unknown),
            None
        );
    }

    #[test]
    fn font_choices_filter_order_and_bound_the_list() {
        let cat = catalog();
        fn names<'a>(c: &FontChoices<'a>) -> Vec<&'a str> {
            c.choices.iter().map(|c| c.name).collect()
        }

        // Code lists monospaced families first, alphabetical within each group.
        let all = font_choices(FontRole::Code, "", Some(&cat));
        assert!(all.installed);
        assert_eq!(
            names(&all),
            [
                "Fira Code",
                "JetBrains Mono",
                "Menlo",
                "Arial",
                "Helvetica Neue"
            ]
        );
        let ui = font_choices(FontRole::Interface, "", Some(&cat));
        assert_eq!(names(&ui)[0], "Arial");

        // Typing narrows; an exact family or a list shows everything with the match selected.
        let narrowed = font_choices(FontRole::Code, "mono", Some(&cat));
        assert_eq!(names(&narrowed), ["JetBrains Mono"]);
        let exact = font_choices(FontRole::Code, "menlo", Some(&cat));
        assert_eq!(exact.total, 5);
        assert!(
            exact
                .choices
                .iter()
                .any(|c| c.name == "Menlo" && c.selected)
        );
        let list = font_choices(FontRole::Code, "Nope, Menlo", Some(&cat));
        assert_eq!(list.total, 5);

        // Without a catalog the curated list stands in.
        let curated = font_choices(FontRole::Code, "", None);
        assert!(!curated.installed);
        assert!(names(&curated).contains(&"JetBrains Mono"));
        assert!(curated.choices.iter().all(|c| c.monospace.is_none()));
        let empty_catalog = font_choices(FontRole::Interface, "", Some(&[]));
        assert!(!empty_catalog.installed);
        assert!(names(&empty_catalog).contains(&"Inter"));

        // The list is bounded however many families are installed.
        let big: Vec<FontFamilyEntry> = (0..500)
            .map(|i| FontFamilyEntry {
                name: format!("Family {i:03}"),
                monospace: i % 2 == 0,
            })
            .collect();
        let bounded = font_choices(FontRole::Code, "family", Some(&big));
        assert_eq!(bounded.choices.len(), MAX_FONT_PICKER_CHOICES);
        assert_eq!(bounded.total, 500);
        assert_eq!(bounded.hidden(), 500 - MAX_FONT_PICKER_CHOICES);
    }
}
