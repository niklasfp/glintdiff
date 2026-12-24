//! Desktop color palettes and typography helpers for `glintdiff-gui`,
//! derived directly from `glintdiff_core::theme::Theme`.

use glintdiff_core::classify::TriageBucket;
use glintdiff_core::comment_labels::SystemLabel;
use glintdiff_core::font_settings::{ResolvedFonts, TextMetrics};
use glintdiff_core::markdown::AlertKind;
use glintdiff_core::store::DerivedStatus;
use glintdiff_core::theme::{Rgb, SyntaxPalette, Theme};
use rune::{Color, El, TextStyle, el};
use rune_kit::{Kit, PaletteSeed, ScrollBarStyle};

/// The key of [`GuiTheme::group_mark`] beside each name.
pub(crate) const GROUP_MARK_KEY: &str = "group-mark";

fn srgb_u8(v: u8) -> f32 {
    let c = v as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Construct an opaque linear-light `Color` from a 24-bit sRGB `0xRRGGBB` hex literal.
pub fn rgb(hex: u32) -> Color {
    from_rgb(Rgb::from_hex(hex))
}

/// Convert a core `Rgb` color into an opaque linear-light Rune `Color`.
pub fn from_rgb(c: Rgb) -> Color {
    Color {
        r: srgb_u8(c.r),
        g: srgb_u8(c.g),
        b: srgb_u8(c.b),
        a: 1.0,
    }
}

/// `color` moved towards `ink` until it has 3:1 against `bg`.
fn seen_on(color: Rgb, bg: Rgb, ink: Rgb) -> Rgb {
    (0..=20)
        .map(|step| color.mix(ink, step as f32 / 20.0))
        .find(|color| color.contrast_ratio(bg) >= 3.0)
        .unwrap_or(ink)
}

/// Semantic desktop palette supporting built-in presets, accessibility palettes, and custom themes.
#[derive(Clone, Debug)]
pub struct GuiTheme {
    pub id: String,
    pub label: String,
    pub short_label: String,
    pub dark: bool,

    pub bg: Color,
    pub panel: Color,
    pub bar: Color,
    pub border: Color,
    pub border_subtle: Color,
    pub border_focus: Color,
    /// The line between two panes, which can be dragged: at least 3:1 against `bg`, also in a
    /// theme of the reader's own.
    pub pane_line: Color,
    /// Background of the line the cursor of the main pane is on.
    pub cursor_bg: Color,
    pub ink: Color,
    pub ink_secondary: Color,
    pub muted: Color,
    pub hover: Color,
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
    /// Overview rail semantic colours: added/deleted hunks (bright and dimmed-reviewed),
    /// foreground ticks (comments, GitHub threads, find matches), and viewport band.
    pub overview_add: Color,
    pub overview_del: Color,
    pub overview_add_reviewed: Color,
    pub overview_del_reviewed: Color,
    pub overview_comment: Color,
    pub overview_thread: Color,
    pub overview_find: Color,
    pub overview_viewport_fill: Color,
    pub overview_viewport_border: Color,
    /// The blame gutter's age bars, in the order of [`BlameAge::all`], and the one a line
    /// that is not committed yet draws.
    blame_colors: [Color; 5],
    blame_uncommitted: Color,
    /// The colour of each group of changed files, in the order of [`TriageBucket::ALL`].
    group_colors: [Color; 6],
    pub scrim: Color,

    pub status_unreviewed: Color,
    pub status_reviewed: Color,
    pub status_stale: Color,
    pub status_flagged: Color,
    pub status_question: Color,

    pub tag_blocker: Color,
    pub tag_change: Color,
    pub tag_question: Color,
    pub tag_nit: Color,
    pub tag_comment: Color,
    /// The colour of a label that is not a system label.
    pub tag_custom: Color,
    /// The colours the theme names for particular custom labels, by label name.
    pub tag_named: std::collections::BTreeMap<String, Color>,
    /// The colour of each kind of Markdown alert, in the order of `AlertKind::ALL`.
    alert_colors: [Color; 5],

    pub syntax: SyntaxPalette,

    /// Text metrics from `[ui.fonts]`; the default reproduces the built-in look.
    pub fonts: ResolvedFonts,
}

impl GuiTheme {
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

    /// The colour of a group of changed files: of what is not reviewed yet in it, and of the
    /// mark beside its name.
    pub const fn group_color(&self, group: TriageBucket) -> Color {
        self.group_colors[group as usize]
    }

    /// The small mark in the colour of `group` that stands beside its name.
    pub(crate) fn group_mark(&self, group: TriageBucket) -> El {
        let side = 0.75 * self.fonts.small.size;
        el().key(GROUP_MARK_KEY)
            .w(side)
            .h(side)
            .radius(2.0)
            .fill(self.group_color(group))
            .a11y_hidden()
    }

    /// Builds a desktop `GuiTheme` from a resolved `glintdiff_core::theme::Theme`.
    pub fn from_core(theme: &Theme) -> Self {
        let dark = theme.is_dark();
        let scrim_alpha = if dark { 0.55 } else { 0.35 };
        Self {
            id: theme.id.clone(),
            label: theme.label.clone(),
            short_label: theme.short_label().to_string(),
            dark,

            bg: from_rgb(theme.chrome.bg),
            panel: from_rgb(theme.chrome.panel),
            bar: from_rgb(theme.chrome.bar),
            border: from_rgb(theme.chrome.border),
            border_subtle: from_rgb(theme.chrome.border_subtle),
            border_focus: from_rgb(theme.chrome.border_focus),
            pane_line: from_rgb(seen_on(
                theme.chrome.border,
                theme.chrome.bg,
                theme.chrome.ink,
            )),
            cursor_bg: from_rgb(theme.diff.cursor_bg),
            ink: from_rgb(theme.chrome.ink),
            ink_secondary: from_rgb(theme.chrome.ink_secondary),
            muted: from_rgb(theme.chrome.muted),
            hover: from_rgb(theme.chrome.hover),
            selected_bg: from_rgb(theme.chrome.selected_bg),
            accent: from_rgb(theme.chrome.accent),
            accent_secondary: from_rgb(theme.chrome.accent_secondary),
            on_accent: from_rgb(theme.chrome.on_accent),
            good: from_rgb(theme.chrome.good),
            warn: from_rgb(theme.chrome.warn),
            crit: from_rgb(theme.chrome.crit),
            info: from_rgb(theme.chrome.info),

            add_bg: from_rgb(theme.diff.add_bg),
            add_emph_bg: from_rgb(theme.diff.add_emph_bg),
            add_sign: from_rgb(theme.diff.add_sign),
            del_bg: from_rgb(theme.diff.del_bg),
            del_emph_bg: from_rgb(theme.diff.del_emph_bg),
            del_sign: from_rgb(theme.diff.del_sign),
            hunk_bg: from_rgb(theme.diff.hunk_bg),
            hunk_fg: from_rgb(theme.diff.hunk_fg),
            comment_bg: from_rgb(theme.diff.comment_bg),
            comment_border: from_rgb(theme.diff.comment_border),
            github_border: from_rgb(theme.diff.github_border),
            overview_add: from_rgb(theme.diff.add_sign),
            overview_del: from_rgb(theme.diff.del_sign),
            overview_add_reviewed: from_rgb(theme.diff.add_sign.mix(theme.chrome.panel, 0.58)),
            overview_del_reviewed: from_rgb(theme.diff.del_sign.mix(theme.chrome.panel, 0.58)),
            overview_comment: from_rgb(theme.chrome.accent_secondary),
            overview_thread: from_rgb(theme.diff.github_border),
            overview_find: from_rgb(theme.chrome.warn),
            overview_viewport_fill: from_rgb(theme.chrome.accent).alpha(if dark {
                0.20
            } else {
                0.16
            }),
            overview_viewport_border: from_rgb(theme.chrome.border_focus).alpha(if dark {
                0.72
            } else {
                0.62
            }),
            blame_colors: glintdiff_core::blame::BlameAge::all()
                .map(|age| from_rgb(theme.blame_color(age))),
            blame_uncommitted: from_rgb(theme.blame.uncommitted),
            group_colors: TriageBucket::ALL.map(|group| from_rgb(theme.group_color(group))),
            scrim: from_rgb(theme.chrome.scrim).alpha(scrim_alpha),

            status_unreviewed: from_rgb(theme.status.unreviewed),
            status_reviewed: from_rgb(theme.status.reviewed),
            status_stale: from_rgb(theme.status.stale),
            status_flagged: from_rgb(theme.status.flagged),
            status_question: from_rgb(theme.status.question),

            tag_blocker: from_rgb(theme.tags.blocker),
            tag_change: from_rgb(theme.tags.change),
            tag_question: from_rgb(theme.tags.question),
            tag_nit: from_rgb(theme.tags.nit),
            tag_comment: from_rgb(theme.tags.comment),
            tag_custom: from_rgb(theme.tags.custom),
            tag_named: theme
                .tags
                .named
                .iter()
                .map(|(name, rgb)| (name.clone(), from_rgb(*rgb)))
                .collect(),
            alert_colors: AlertKind::ALL.map(|kind| from_rgb(theme.alert_color(kind))),

            syntax: theme.syntax,

            fonts: ResolvedFonts::default(),
        }
    }

    /// Renders text with `fonts` instead of the built-in metrics.
    pub fn with_fonts(mut self, fonts: ResolvedFonts) -> Self {
        self.fonts = fonts;
        self
    }

    pub fn for_appearance(dark: bool) -> Self {
        if dark { Self::dark() } else { Self::light() }
    }

    pub fn dark() -> Self {
        Self::from_core(&Theme::dark())
    }

    pub fn light() -> Self {
        Self::from_core(&Theme::light())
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

    /// The colour a Markdown alert of `kind` is marked with: its bar, icon and title.
    pub const fn alert_color(&self, kind: AlertKind) -> Color {
        self.alert_colors[kind as usize]
    }

    /// `width` points at the usual text size, wider with larger text: for a column of labels.
    pub(crate) fn text_width(&self, width: f32) -> f32 {
        width * self.fonts.interface_scale.max(1.0)
    }

    /// `button` with the height and the corners of a text field, for the line it shares with one.
    /// The field grows with the interface font, and so does the button.
    pub(crate) fn beside_field(button: rune::El, kit: &Kit) -> rune::El {
        const FIELD_HEIGHT: f32 = 28.0;
        const FIELD_PADDING: f32 = 12.0;
        button
            .h(FIELD_HEIGHT.max(kit.ty.ui_compact.line_px() + FIELD_PADDING))
            .py(0.0)
            .center_y()
            .radius(kit.radius.md)
    }

    pub fn kit(&self) -> Kit {
        let mut k = Kit::from_palette(PaletteSeed {
            bg: self.bg,
            fg: self.ink,
            accent: self.accent,
        });
        k.c.page = self.bar;
        k.c.bg_base = self.bg;
        k.c.bg_deep = self.bar;
        k.c.layer_01 = self.panel;
        k.c.layer_02 = self.bar;
        k.c.layer_03 = self.hover;
        k.c.text_base = self.ink;
        k.c.text_muted = self.muted;
        k.c.text_accent = self.accent;
        k.c.border_base = self.border;
        k.c.border_muted = self.border_subtle;
        k.c.border_weak = self.border_subtle;
        k.c.border_focus = self.border_focus;
        k.c.hover = self.hover;
        k.c.bg_accent = self.accent;
        k.c.text_contrast = self.on_accent;
        k.c.scrim = self.scrim;
        // Rune draws the knob of a switch and a slider in the ink, which is black on a light theme.
        if self.bg.luminance() > 0.5 {
            k.c.knob = Color::WHITE;
            k.c.knob_on = Color::WHITE;
            k.c.layer_04 = self.border;
        }
        k.radius.sm = 4.0;
        k.radius.md = 6.0;
        if self.fonts != ResolvedFonts::default() {
            self.scale_kit_type(&mut k);
        }
        k
    }

    /// Carries the configured sizes and letter spacing into the type tokens `rune-kit` widgets
    /// draw their own text with (inputs, switches, segmented controls), so they follow the
    /// interface font instead of staying at their built-in size.
    fn scale_kit_type(&self, k: &mut Kit) {
        let fonts = &self.fonts;
        let scaled = |style: &mut TextStyle, scale: f32, spacing: f32| {
            style.size *= scale;
            if style.line_height > 0.0 {
                style.line_height = (style.line_height * scale).round().max(style.size.ceil());
            }
            style.tracking += spacing;
        };
        let ty = &mut k.ty;
        for style in [
            &mut ty.ui,
            &mut ty.ui_medium,
            &mut ty.ui_compact,
            &mut ty.small,
            &mut ty.small_medium,
            &mut ty.body,
            &mut ty.body_medium,
            &mut ty.text_small,
            &mut ty.text_small_medium,
            &mut ty.text_xsmall,
            &mut ty.text_xsmall_medium,
        ] {
            scaled(style, fonts.interface_scale, fonts.interface_letter_spacing);
        }
        scaled(&mut ty.mono, fonts.code_scale(), fonts.code_letter_spacing);
    }

    fn styled(base: TextStyle, metrics: TextMetrics) -> TextStyle {
        TextStyle {
            size: metrics.size,
            line_height: metrics.line_height,
            ..base
        }
    }

    // `k` is this theme's own `kit()`, whose type tokens already carry the letter spacing.

    pub fn ui(&self, k: &Kit) -> TextStyle {
        Self::styled(k.ty.ui, self.fonts.ui)
    }

    pub fn ui_semibold(&self, k: &Kit) -> TextStyle {
        TextStyle {
            weight: 600.0,
            ..Self::styled(k.ty.ui_medium, self.fonts.ui)
        }
    }

    pub fn small(&self, k: &Kit) -> TextStyle {
        Self::styled(k.ty.text_small, self.fonts.small)
    }

    pub fn section_heading(&self, k: &Kit) -> TextStyle {
        TextStyle {
            weight: 600.0,
            tracking: 0.7 + self.fonts.interface_letter_spacing,
            ..Self::styled(k.ty.ui_medium, self.fonts.section_heading)
        }
    }

    pub fn mono(&self, k: &Kit) -> TextStyle {
        Self::styled(k.ty.mono, self.fonts.mono)
    }

    pub fn mono_small(&self, k: &Kit) -> TextStyle {
        Self::styled(k.ty.mono, self.fonts.mono_small)
    }

    pub fn scrollbar(&self, k: &Kit) -> ScrollBarStyle {
        ScrollBarStyle::from_kit(k)
            .thumb(if self.dark {
                self.muted.alpha(0.55)
            } else {
                self.muted.alpha(0.42)
            })
            .thumb_hover(self.ink_secondary.alpha(0.8))
            .always_visible()
            .track_inset(3.0)
    }
}
