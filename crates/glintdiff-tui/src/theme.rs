//! Terminal theme adapter, `NO_COLOR` / ANSI-256 / ANSI-16 fallback, and terminal
//! background appearance detection for `glintdiff-tui`.

use ratatui::style::{Color, Modifier, Style};

use glintdiff_core::ast::SyntaxTokenKind;
use glintdiff_core::comment_labels::SystemLabel;
use glintdiff_core::markdown::AlertKind;
use glintdiff_core::store::DerivedStatus;
use glintdiff_core::theme::{Rgb, Theme};

/// Terminal color capability tier used to adapt `glintdiff_core::theme::Theme`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorSupport {
    #[default]
    TrueColor,
    Ansi256,
    Ansi16,
    NoColor,
}

impl ColorSupport {
    /// The colour depth as the About dialog's diagnostics name it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::TrueColor => "truecolor",
            Self::Ansi256 => "256 colors",
            Self::Ansi16 => "16 colors",
            Self::NoColor => "no colour",
        }
    }

    /// Detects terminal color depth from standard environment variables
    /// (`NO_COLOR`, `COLORTERM`, `TERM`, `TERM_PROGRAM`, `WT_SESSION`).
    pub fn detect() -> Self {
        let no_color = std::env::var("NO_COLOR").ok();
        let colorterm = std::env::var("COLORTERM").ok();
        let term = std::env::var("TERM").ok();
        let term_program = std::env::var("TERM_PROGRAM").ok();
        let wt_session = std::env::var("WT_SESSION").ok();
        Self::from_env(
            no_color.as_deref(),
            colorterm.as_deref(),
            term.as_deref(),
            term_program.as_deref(),
            wt_session.as_deref(),
        )
    }

    /// Pure, deterministic environment-based color support detection (unit-testable).
    pub fn from_env(
        no_color: Option<&str>,
        colorterm: Option<&str>,
        term: Option<&str>,
        term_program: Option<&str>,
        wt_session: Option<&str>,
    ) -> Self {
        // Per https://no-color.org/: when NO_COLOR is present and non-empty, disable ANSI colors.
        if no_color.is_some_and(|v| !v.is_empty()) {
            return Self::NoColor;
        }

        let term_lc = term.unwrap_or_default().trim().to_ascii_lowercase();
        if term_lc == "dumb" {
            return Self::NoColor;
        }

        let ct_lc = colorterm.unwrap_or_default().trim().to_ascii_lowercase();
        if ct_lc.contains("truecolor") || ct_lc.contains("24bit") {
            return Self::TrueColor;
        }

        if wt_session.is_some_and(|v| !v.is_empty()) {
            return Self::TrueColor;
        }

        if let Some(tp) = term_program {
            let tp_lc = tp.trim().to_ascii_lowercase();
            if matches!(
                tp_lc.as_str(),
                "iterm.app"
                    | "wezterm"
                    | "ghostty"
                    | "alacritty"
                    | "kitty"
                    | "vscode"
                    | "hyper"
                    | "warpterminal"
                    | "rio"
                    | "zed"
            ) {
                return Self::TrueColor;
            }
            if tp_lc == "apple_terminal" {
                return Self::Ansi256;
            }
        }

        if term_lc.contains("direct") || term_lc.contains("truecolor") || term_lc.contains("24bit")
        {
            return Self::TrueColor;
        }
        if term_lc.contains("256color") {
            return Self::Ansi256;
        }
        if !term_lc.is_empty() {
            return Self::Ansi16;
        }
        Self::TrueColor
    }

    /// Parses a CLI / test color-support name (`truecolor`, `256`, `16`, `none`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "truecolor" | "24bit" | "rgb" => Some(Self::TrueColor),
            "256" | "ansi256" | "256color" => Some(Self::Ansi256),
            "16" | "ansi16" | "ansi" => Some(Self::Ansi16),
            "none" | "no-color" | "nocolor" => Some(Self::NoColor),
            _ => None,
        }
    }

    pub const fn is_no_color(self) -> bool {
        matches!(self, Self::NoColor)
    }
}

/// Detects whether the current terminal prefers a dark appearance (`true`) or light (`false`).
///
/// Checks `TERM_BACKGROUND`, `COLORFGBG`, and (on macOS when unset) system appearance,
/// safely falling back to dark (`true`) without blocking stdin.
pub fn detect_terminal_dark() -> bool {
    if let Ok(bg) = std::env::var("TERM_BACKGROUND") {
        let lc = bg.trim().to_ascii_lowercase();
        if lc == "light" {
            return false;
        }
        if lc == "dark" {
            return true;
        }
    }

    if let Ok(cfgbg) = std::env::var("COLORFGBG")
        && let Some(is_dark) = parse_colorfgbg_is_dark(&cfgbg)
    {
        return is_dark;
    }

    detect_os_dark_fallback().unwrap_or(true)
}

/// Parses standard `COLORFGBG` (`"fg;bg"` or `"fg;extra;bg"`) to determine dark vs light background.
pub fn parse_colorfgbg_is_dark(raw: &str) -> Option<bool> {
    let last = raw.trim().rsplit(';').next()?.trim();
    let bg: u8 = last.parse().ok()?;
    match bg {
        0..=6 | 8 => Some(true),
        7 | 9..=15 => Some(false),
        _ => None,
    }
}

/// Parses an OSC 11 terminal background query response (`rgb:RRRR/GGGG/BBBB` or `rgb:RR/GG/BB`)
/// and returns `Some(true)` for dark backgrounds (relative luminance < 0.5) or `Some(false)` for light.
pub fn parse_osc11_response_is_dark(response: &str) -> Option<bool> {
    let idx = response.find("rgb:")?;
    let after = &response[idx + 4..];
    let payload: String = after
        .chars()
        .take_while(|c| c.is_ascii_hexdigit() || *c == '/')
        .collect();
    let mut parts = payload.split('/');
    let r = parse_osc_channel(parts.next()?)?;
    let g = parse_osc_channel(parts.next()?)?;
    let b = parse_osc_channel(parts.next()?)?;
    Some(Rgb::new(r, g, b).relative_luminance() < 0.5)
}

fn parse_osc_channel(hex: &str) -> Option<u8> {
    match hex.len() {
        1 => {
            let n = u8::from_str_radix(hex, 16).ok()?;
            Some((n << 4) | n)
        }
        2 => u8::from_str_radix(hex, 16).ok(),
        3..=4 => {
            let v = u16::from_str_radix(hex, 16).ok()?;
            let max = (1u32 << (hex.len() * 4)) - 1;
            Some(((v as u32 * 255 + max / 2) / max) as u8)
        }
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn detect_os_dark_fallback() -> Option<bool> {
    let out = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleInterfaceStyle"])
        .output()
        .ok()?;
    if out.status.success() {
        let s = String::from_utf8_lossy(&out.stdout);
        Some(s.trim().eq_ignore_ascii_case("dark"))
    } else {
        // On macOS, `AppleInterfaceStyle` is absent when Light appearance is active.
        Some(false)
    }
}

#[cfg(not(target_os = "macos"))]
fn detect_os_dark_fallback() -> Option<bool> {
    None
}

/// Converts a 24-bit `Rgb` color into a `ratatui::style::Color` matching `support`.
pub fn rgb_to_ratatui(rgb: Rgb, support: ColorSupport) -> Color {
    match support {
        ColorSupport::TrueColor => Color::Rgb(rgb.r, rgb.g, rgb.b),
        ColorSupport::Ansi256 => Color::Indexed(rgb_to_xterm256(rgb)),
        ColorSupport::Ansi16 => rgb_to_ansi16(rgb),
        ColorSupport::NoColor => Color::Reset,
    }
}

/// Maps 24-bit sRGB to the closest xterm 256-color index (`16..=255`).
pub fn rgb_to_xterm256(rgb: Rgb) -> u8 {
    const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];

    let nearest_cube_idx = |v: u8| -> usize {
        let mut best_i = 0usize;
        let mut best_d = u16::MAX;
        for (i, &lvl) in CUBE_LEVELS.iter().enumerate() {
            let d = v.abs_diff(lvl) as u16;
            if d < best_d {
                best_d = d;
                best_i = i;
            }
        }
        best_i
    };

    let ri = nearest_cube_idx(rgb.r);
    let gi = nearest_cube_idx(rgb.g);
    let bi = nearest_cube_idx(rgb.b);
    let cube_color = Rgb::new(CUBE_LEVELS[ri], CUBE_LEVELS[gi], CUBE_LEVELS[bi]);
    let cube_idx = 16u8 + (36 * ri + 6 * gi + bi) as u8;
    let cube_dist = sq_dist(rgb, cube_color);

    // Check 24-step grayscale ramp (indices 232..=255 -> luminance 8, 18, ..., 238).
    let avg = ((rgb.r as u16 + rgb.g as u16 + rgb.b as u16) / 3) as u8;
    let gray_step = if avg < 8 {
        0u8
    } else if avg > 238 {
        23u8
    } else {
        ((avg - 8) as u16 * 23 / 230) as u8
    };
    let gray_lvl = 8u8 + gray_step * 10;
    let gray_color = Rgb::new(gray_lvl, gray_lvl, gray_lvl);
    let gray_dist = sq_dist(rgb, gray_color);

    if gray_dist < cube_dist {
        232u8 + gray_step
    } else {
        cube_idx
    }
}

/// Maps 24-bit sRGB to the closest standard 16-color ANSI palette entry.
pub fn rgb_to_ansi16(rgb: Rgb) -> Color {
    const ANSI16: &[(Color, Rgb)] = &[
        (Color::Black, Rgb::new(0, 0, 0)),
        (Color::Red, Rgb::new(194, 54, 33)),
        (Color::Green, Rgb::new(37, 188, 36)),
        (Color::Yellow, Rgb::new(173, 173, 39)),
        (Color::Blue, Rgb::new(73, 46, 225)),
        (Color::Magenta, Rgb::new(211, 56, 211)),
        (Color::Cyan, Rgb::new(51, 187, 200)),
        (Color::Gray, Rgb::new(203, 204, 205)),
        (Color::DarkGray, Rgb::new(129, 131, 131)),
        (Color::LightRed, Rgb::new(252, 57, 31)),
        (Color::LightGreen, Rgb::new(49, 231, 34)),
        (Color::LightYellow, Rgb::new(234, 236, 35)),
        (Color::LightBlue, Rgb::new(88, 51, 255)),
        (Color::LightMagenta, Rgb::new(249, 53, 248)),
        (Color::LightCyan, Rgb::new(20, 240, 240)),
        (Color::White, Rgb::new(255, 255, 255)),
    ];

    let mut best_color = Color::White;
    let mut best_dist = u32::MAX;
    for &(color, sample) in ANSI16 {
        let d = sq_dist(rgb, sample);
        if d < best_dist {
            best_dist = d;
            best_color = color;
        }
    }
    best_color
}

/// The sRGB color an xterm 256-color index (`16..=255`) is drawn with.
fn xterm256_to_rgb(index: u8) -> Rgb {
    const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    if index >= 232 {
        let lvl = 8 + (index - 232) * 10;
        return Rgb::new(lvl, lvl, lvl);
    }
    let i = index.saturating_sub(16) as usize;
    Rgb::new(
        CUBE_LEVELS[i / 36],
        CUBE_LEVELS[(i / 6) % 6],
        CUBE_LEVELS[i % 6],
    )
}

/// The color the terminal actually shows for `rgb` at `support`. Only the tiers that
/// paint a cursor background matter here, so the 16-color and no-color tiers pass through.
fn displayed_rgb(rgb: Rgb, support: ColorSupport) -> Rgb {
    match support {
        ColorSupport::Ansi256 => xterm256_to_rgb(rgb_to_xterm256(rgb)),
        _ => rgb,
    }
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let ch = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Rgb::new(ch(a.r, b.r), ch(a.g, b.g), ch(a.b, b.b))
}

/// Smallest RGB distance the cursor row must keep from the surfaces it sits on, measured
/// on the colors the terminal really draws. Quantizing to 256 colors can collapse a
/// theme's subtle cursor tint into the neighbouring gray step.
const MIN_CURSOR_DISTANCE: u32 = 50;

/// The theme's cursor background, pushed toward the focus accent until it stands out
/// from both the diff surface and the panel surface at this color tier.
fn legible_cursor_bg(theme: &Theme, support: ColorSupport) -> Rgb {
    let bg = displayed_rgb(theme.chrome.bg, support);
    let panel = displayed_rgb(theme.chrome.panel, support);
    let min = MIN_CURSOR_DISTANCE * MIN_CURSOR_DISTANCE;
    let stands_out = |candidate: Rgb| {
        let shown = displayed_rgb(candidate, support);
        sq_dist(shown, bg) >= min && sq_dist(shown, panel) >= min
    };

    let base = theme.diff.cursor_bg;
    let mut candidate = base;
    for step in 0..=6 {
        candidate = mix(base, theme.chrome.border_focus, step as f32 * 0.1);
        if stands_out(candidate) {
            break;
        }
    }
    candidate
}

fn sq_dist(a: Rgb, b: Rgb) -> u32 {
    let dr = a.r as i32 - b.r as i32;
    let dg = a.g as i32 - b.g as i32;
    let db = a.b as i32 - b.b as i32;
    (dr * dr + dg * dg + db * db) as u32
}

/// Precomputed `ratatui` palette derived from a `glintdiff_core::theme::Theme` and `ColorSupport`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TuiTheme {
    pub no_color: bool,
    pub is_dark: bool,
    /// The cursor row is drawn in reverse video instead of with `cursor_bg`: with 16
    /// colors or none there is no background that is both distinct and legible.
    pub cursor_reversed: bool,
    /// The marks of alert titles and their bars are drawn in ASCII: a terminal with 16
    /// colors or none is as likely a console whose font has little else.
    pub ascii_marks: bool,

    pub bg: Color,
    pub panel: Color,
    pub bar: Color,
    pub border: Color,
    pub border_subtle: Color,
    pub border_focus: Color,
    pub ink: Color,
    pub ink_secondary: Color,
    pub muted: Color,
    pub selected_bg: Color,
    pub accent: Color,
    pub accent_secondary: Color,
    pub on_accent: Color,
    pub good: Color,
    pub warn: Color,
    pub crit: Color,
    pub info: Color,

    pub add_bg: Color,
    pub add_emph_bg: Color,
    pub add_sign: Color,
    pub del_bg: Color,
    pub del_emph_bg: Color,
    pub del_sign: Color,
    pub hunk_bg: Color,
    pub hunk_fg: Color,
    pub comment_bg: Color,
    /// The outline of a comment card in the diff.
    pub comment_border: Color,
    /// The outline of the card of a review thread from GitHub.
    pub github_border: Color,
    pub cursor_bg: Color,
    /// Overview rail colours: added/deleted hunks (bright and dimmed-reviewed) and foreground
    /// ticks (our comments, GitHub threads, find matches).
    pub overview_add: Color,
    pub overview_del: Color,
    pub overview_add_reviewed: Color,
    pub overview_del_reviewed: Color,
    pub overview_comment: Color,
    pub overview_thread: Color,
    pub overview_find: Color,
    /// The blame gutter's age bars, in the order of [`BlameAge::all`], and the one a line
    /// that is not committed yet draws.
    blame_colors: [Color; 5],
    blame_uncommitted: Color,

    pub status_unreviewed: Color,
    pub status_reviewed: Color,
    pub status_stale: Color,
    pub status_flagged: Color,
    pub status_question: Color,

    /// The colours of the five alert kinds, in the order of [`AlertKind::ALL`].
    alert_colors: [Color; 5],

    pub tag_blocker: Color,
    pub tag_change: Color,
    pub tag_question: Color,
    pub tag_nit: Color,
    pub tag_comment: Color,
    /// The colour of a label that is not a system label.
    pub tag_custom: Color,
    /// The colours the theme names for particular custom labels, by label name.
    pub tag_named: std::collections::BTreeMap<String, Color>,

    pub syn_keyword: Color,
    pub syn_string: Color,
    pub syn_number: Color,
    pub syn_comment: Color,
    pub syn_type: Color,
    pub syn_function: Color,
    pub syn_attribute: Color,
    pub syn_operator: Color,
    pub syn_constant: Color,
    pub syn_punctuation: Color,
    pub syn_plain: Color,
}

impl TuiTheme {
    /// The colour of a blamed line's age bar: the age bucket's colour, or the working tree's
    /// own for a line no commit has yet.
    pub fn blame_color(&self, age: glintdiff_core::blame::BlameAge, uncommitted: bool) -> Color {
        if uncommitted {
            return self.blame_uncommitted;
        }
        let index = glintdiff_core::blame::BlameAge::all()
            .iter()
            .position(|bucket| *bucket == age)
            .unwrap_or(0);
        self.blame_colors[index]
    }

    /// Builds a precomputed `TuiTheme` from a core `Theme` and terminal `ColorSupport`.
    pub fn from_core(theme: &Theme, support: ColorSupport) -> Self {
        let c = |rgb: Rgb| rgb_to_ratatui(rgb, support);
        Self {
            no_color: support.is_no_color(),
            is_dark: theme.is_dark(),
            cursor_reversed: matches!(support, ColorSupport::NoColor | ColorSupport::Ansi16),
            ascii_marks: matches!(support, ColorSupport::NoColor | ColorSupport::Ansi16),
            alert_colors: AlertKind::ALL.map(|kind| c(theme.alert_color(kind))),

            bg: c(theme.chrome.bg),
            panel: c(theme.chrome.panel),
            bar: c(theme.chrome.bar),
            border: c(theme.chrome.border),
            border_subtle: c(theme.chrome.border_subtle),
            border_focus: c(theme.chrome.border_focus),
            ink: c(theme.chrome.ink),
            ink_secondary: c(theme.chrome.ink_secondary),
            muted: c(theme.chrome.muted),
            selected_bg: c(theme.chrome.selected_bg),
            accent: c(theme.chrome.accent),
            accent_secondary: c(theme.chrome.accent_secondary),
            on_accent: c(theme.chrome.on_accent),
            good: c(theme.chrome.good),
            warn: c(theme.chrome.warn),
            crit: c(theme.chrome.crit),
            info: c(theme.chrome.info),

            add_bg: c(theme.diff.add_bg),
            add_emph_bg: c(theme.diff.add_emph_bg),
            add_sign: c(theme.diff.add_sign),
            del_bg: c(theme.diff.del_bg),
            del_emph_bg: c(theme.diff.del_emph_bg),
            del_sign: c(theme.diff.del_sign),
            hunk_bg: c(theme.diff.hunk_bg),
            hunk_fg: c(theme.diff.hunk_fg),
            comment_bg: c(theme.diff.comment_bg),
            comment_border: c(theme.diff.comment_border),
            github_border: c(theme.diff.github_border),
            cursor_bg: c(legible_cursor_bg(theme, support)),
            overview_add: c(theme.diff.add_sign),
            overview_del: c(theme.diff.del_sign),
            overview_add_reviewed: c(theme.diff.add_sign.mix(theme.chrome.bg, 0.58)),
            overview_del_reviewed: c(theme.diff.del_sign.mix(theme.chrome.bg, 0.58)),
            overview_comment: c(theme.chrome.accent_secondary),
            overview_thread: c(theme.diff.github_border),
            overview_find: c(theme.chrome.warn),
            blame_colors: glintdiff_core::blame::BlameAge::all()
                .map(|age| c(theme.blame_color(age))),
            blame_uncommitted: c(theme.blame.uncommitted),

            status_unreviewed: c(theme.status.unreviewed),
            status_reviewed: c(theme.status.reviewed),
            status_stale: c(theme.status.stale),
            status_flagged: c(theme.status.flagged),
            status_question: c(theme.status.question),

            tag_blocker: c(theme.tags.blocker),
            tag_change: c(theme.tags.change),
            tag_question: c(theme.tags.question),
            tag_nit: c(theme.tags.nit),
            tag_comment: c(theme.tags.comment),
            tag_custom: c(theme.tags.custom),
            tag_named: theme
                .tags
                .named
                .iter()
                .map(|(name, rgb)| (name.clone(), c(*rgb)))
                .collect(),

            syn_keyword: c(theme.syntax.keyword),
            syn_string: c(theme.syntax.string),
            syn_number: c(theme.syntax.number),
            syn_comment: c(theme.syntax.comment),
            syn_type: c(theme.syntax.type_name),
            syn_function: c(theme.syntax.function),
            syn_attribute: c(theme.syntax.attribute),
            syn_operator: c(theme.syntax.operator),
            syn_constant: c(theme.syntax.constant),
            syn_punctuation: c(theme.syntax.punctuation),
            syn_plain: c(theme.syntax.plain),
        }
    }

    pub fn surface_style(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(self.ink).bg(self.bg)
        }
    }

    pub fn panel_style(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(self.ink).bg(self.panel)
        }
    }

    pub fn bar_style(&self) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(self.ink_secondary).bg(self.bar)
        }
    }

    pub fn badge_style(&self) -> Style {
        if self.no_color {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::default()
                .fg(self.on_accent)
                .bg(self.accent)
                .add_modifier(Modifier::BOLD)
        }
    }

    pub fn banner_style(&self) -> Style {
        if self.no_color {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::default()
                .fg(self.on_accent)
                .bg(self.warn)
                .add_modifier(Modifier::BOLD)
        }
    }

    pub fn border_style(&self, active: bool) -> Style {
        if self.no_color {
            if active {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default().add_modifier(Modifier::DIM)
            }
        } else if active {
            Style::default().fg(self.border_focus)
        } else {
            Style::default().fg(self.border)
        }
    }

    /// Style of the active row. Paint it with `view::fill_row` so it covers spans that
    /// carry their own background.
    pub fn cursor_style(&self) -> Style {
        if self.cursor_reversed {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default().bg(self.cursor_bg)
        }
    }

    pub fn diff_emph_modifier(&self) -> Modifier {
        if self.no_color {
            Modifier::BOLD | Modifier::UNDERLINED
        } else {
            Modifier::BOLD
        }
    }

    pub const fn status_color(&self, status: DerivedStatus) -> Color {
        match status {
            DerivedStatus::Unreviewed => self.status_unreviewed,
            DerivedStatus::Reviewed => self.status_reviewed,
            DerivedStatus::Stale => self.status_stale,
            DerivedStatus::Flagged => self.status_flagged,
            DerivedStatus::Question => self.status_question,
        }
    }

    /// The colour of a comment label: a system label's own, then the colour the theme names for it, else the colour of any other.
    pub fn tag_color(&self, label: &str) -> Color {
        match SystemLabel::from_name(label) {
            Some(SystemLabel::Blocker) => self.tag_blocker,
            Some(SystemLabel::Change) => self.tag_change,
            Some(SystemLabel::Question) => self.tag_question,
            Some(SystemLabel::Nit) => self.tag_nit,
            Some(SystemLabel::Comment) => self.tag_comment,
            None => self
                .tag_named
                .get(label)
                .copied()
                .unwrap_or(self.tag_custom),
        }
    }

    /// The colour of an alert's bar and title.
    pub const fn alert_color(&self, kind: AlertKind) -> Color {
        self.alert_colors[kind as usize]
    }

    /// The mark an alert's title starts with. The title's word says the kind; the mark makes
    /// the line stand out as a title.
    pub const fn alert_mark(&self, kind: AlertKind) -> &'static str {
        match (kind, self.ascii_marks) {
            (AlertKind::Note, false) => "●",
            (AlertKind::Tip, false) => "✦",
            (AlertKind::Important, false) => "◆",
            (AlertKind::Warning, false) => "▲",
            (AlertKind::Caution, false) => "✖",
            (AlertKind::Note, true) => "(i)",
            (AlertKind::Tip, true) => "(*)",
            (AlertKind::Important, true) => "(!)",
            (AlertKind::Warning, true) => "/!\\",
            (AlertKind::Caution, true) => "(x)",
        }
    }

    /// The bar down the side of an alert.
    pub const fn alert_bar(&self) -> &'static str {
        if self.ascii_marks { "| " } else { "▎ " }
    }

    pub const fn syntax_color(&self, kind: SyntaxTokenKind) -> Color {
        match kind {
            SyntaxTokenKind::Keyword => self.syn_keyword,
            SyntaxTokenKind::String => self.syn_string,
            SyntaxTokenKind::Number => self.syn_number,
            SyntaxTokenKind::Comment => self.syn_comment,
            SyntaxTokenKind::Type => self.syn_type,
            SyntaxTokenKind::Function => self.syn_function,
            SyntaxTokenKind::Attribute => self.syn_attribute,
            SyntaxTokenKind::Operator => self.syn_operator,
            SyntaxTokenKind::Constant => self.syn_constant,
            SyntaxTokenKind::Punctuation => self.syn_punctuation,
            SyntaxTokenKind::Plain => self.syn_plain,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_the_theme_names_takes_its_colour_and_any_other_the_custom_one() {
        let mut core = Theme::dark();
        core.tags
            .named
            .insert("praise".into(), Rgb::from_hex(0x123456));
        let t = TuiTheme::from_core(&core, ColorSupport::TrueColor);
        assert_eq!(t.tag_color("praise"), Color::Rgb(0x12, 0x34, 0x56));
        assert_eq!(t.tag_color("security"), t.tag_custom);
        assert_eq!(t.tag_color("nit"), t.tag_nit);
    }

    #[test]
    fn detects_color_support_tiers_and_no_color() {
        assert_eq!(
            ColorSupport::from_env(
                Some("1"),
                Some("truecolor"),
                Some("xterm-256color"),
                None,
                None
            ),
            ColorSupport::NoColor
        );
        // Empty NO_COLOR does NOT disable colors per no-color.org.
        assert_eq!(
            ColorSupport::from_env(
                Some(""),
                Some("truecolor"),
                Some("xterm-256color"),
                None,
                None
            ),
            ColorSupport::TrueColor
        );
        assert_eq!(
            ColorSupport::from_env(
                None,
                None,
                Some("xterm-256color"),
                Some("Apple_Terminal"),
                None
            ),
            ColorSupport::Ansi256
        );
        assert_eq!(
            ColorSupport::from_env(None, None, Some("xterm-256color"), Some("iTerm.app"), None),
            ColorSupport::TrueColor
        );
        assert_eq!(
            ColorSupport::from_env(None, None, Some("vt100"), None, None),
            ColorSupport::Ansi16
        );
        assert_eq!(
            ColorSupport::from_env(None, None, Some("dumb"), None, None),
            ColorSupport::NoColor
        );
    }

    #[test]
    fn parses_colorfgbg_and_osc11_responses() {
        assert_eq!(parse_colorfgbg_is_dark("15;0"), Some(true));
        assert_eq!(parse_colorfgbg_is_dark("0;15"), Some(false));
        assert_eq!(parse_colorfgbg_is_dark("default;default;7"), Some(false));
        assert_eq!(parse_colorfgbg_is_dark("15;8"), Some(true));
        assert_eq!(parse_colorfgbg_is_dark("invalid"), None);

        assert_eq!(
            parse_osc11_response_is_dark("\x1b]11;rgb:1b1b/1e1e/2424\x07"),
            Some(true)
        );
        assert_eq!(
            parse_osc11_response_is_dark("\x1b]11;rgb:ffff/ffff/ffff\x1b\\"),
            Some(false)
        );
        assert_eq!(
            parse_osc11_response_is_dark("\x1b]11;rgb:f5/f6/f8\x07"),
            Some(false)
        );
        assert_eq!(parse_osc11_response_is_dark("garbage"), None);
    }

    #[test]
    fn cursor_row_stands_out_from_both_surfaces_in_every_theme_and_tier() {
        let registry = glintdiff_core::theme::ThemeRegistry::builtin();
        for theme in registry.list() {
            for support in [ColorSupport::TrueColor, ColorSupport::Ansi256] {
                let cursor = displayed_rgb(legible_cursor_bg(theme, support), support);
                for surface in [theme.chrome.bg, theme.chrome.panel] {
                    let surface = displayed_rgb(surface, support);
                    assert!(
                        sq_dist(cursor, surface) >= MIN_CURSOR_DISTANCE * MIN_CURSOR_DISTANCE,
                        "{} cursor {cursor:?} too close to {surface:?} at {support:?}",
                        theme.id
                    );
                }
                let t = TuiTheme::from_core(theme, support);
                assert!(!t.cursor_reversed);
                assert_ne!(t.cursor_bg, t.bg);
                assert_ne!(t.cursor_bg, t.panel);
            }
            for support in [ColorSupport::Ansi16, ColorSupport::NoColor] {
                let t = TuiTheme::from_core(theme, support);
                assert!(t.cursor_reversed);
                assert!(t.cursor_style().add_modifier.contains(Modifier::REVERSED));
            }
        }
    }

    #[test]
    fn xterm256_index_round_trips_to_its_own_color() {
        for index in 16..=255u8 {
            assert_eq!(rgb_to_xterm256(xterm256_to_rgb(index)), index, "{index}");
        }
    }

    #[test]
    fn rgb_quantization_works_for_all_tiers() {
        let accent = Rgb::from_hex(0x6aa5f8);
        assert_eq!(
            rgb_to_ratatui(accent, ColorSupport::TrueColor),
            Color::Rgb(0x6a, 0xa5, 0xf8)
        );
        assert!(matches!(
            rgb_to_ratatui(accent, ColorSupport::Ansi256),
            Color::Indexed(16..=255)
        ));
        assert_ne!(rgb_to_ratatui(accent, ColorSupport::Ansi16), Color::Reset);
        assert_eq!(rgb_to_ratatui(accent, ColorSupport::NoColor), Color::Reset);
    }
}
