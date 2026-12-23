//! Appearance: the theme, the window, how it is drawn, the fonts and the motion.

use glintdiff_core::config::{
    ANIMATION_SPEED_PRESETS, AnimationConfig, AnimationMode, AppConfig, MAX_ANIMATION_SPEED_SCALE,
    MIN_ANIMATION_SPEED_SCALE, Renderer,
};
use glintdiff_core::settings_changes::SettingId;
use glintdiff_core::theme::{Rgb, Theme};
use rune::{Color, Cursor, El, FocusGroupAxis, col, row, text};

use super::page::{Cx, Group, Line, Row, Tone, choice, slider, switch_row};
use crate::theme::from_rgb;
use crate::{AppState, ThemePickerEntry};

const THEME_WORDS: &str = "appearance theme color colour palette dark light catppuccin tokyo nord \
     gruvbox dracula solarized high contrast colorblind auto";
const PANEL_WORDS: &str =
    "appearance ui window side panel inspector drawer default open sidebar ast comments pr jira ai";
const RENDERER_WORDS: &str = "appearance window renderer rendering draw drawing gpu cpu graphics \
     driver software metal vulkan direct3d virtual machine remote desktop automatic";
/// What the Renderer row says under its title.
pub(crate) const RENDERER_DESCRIPTION: &str = "Takes effect the next time GlintDiff starts.";

pub(super) fn groups<'a>(cx: &Cx<'a>) -> Vec<Group<'a>> {
    let mut groups = vec![
        Group::new(
            "",
            vec![Row::setting(
                SettingId::Theme,
                "Theme",
                THEME_WORDS,
                theme_cards,
            )],
        ),
        Group::new(
            "Window",
            vec![
                switch_row(
                    SettingId::InspectorOpen,
                    "settings-toggle-inspector",
                    "Open side panel by default",
                    "The panel with the comments, the symbols and the assistant.",
                    PANEL_WORDS,
                    |c| c.ui.inspector_open,
                    |c, on| c.ui.inspector_open = on,
                ),
                Row::setting(SettingId::Renderer, "Renderer", RENDERER_WORDS, renderer),
            ],
        ),
    ];
    groups.extend(super::fonts::groups(cx));
    groups.push(motion());
    groups
}

// ----- The theme -----------------------------------------------------------------------------

/// Every theme as a small diff in its own colours.
fn theme_cards(cx: &Cx<'_>) -> El {
    let entries = cx.s.theme_picker_entries(cx.system_dark);
    let columns = match cx.width / cx.theme.fonts.interface_scale {
        w if w >= 560.0 => 4,
        w if w >= 410.0 => 3,
        _ => 2,
    };
    let gap = 10.0;
    let width = ((cx.width - gap * (columns - 1) as f32) / columns as f32).floor();
    let chosen = &cx.config().ui.theme;
    let mut cards = row()
        .key("settings-themes")
        .role("radiogroup")
        .label("Theme")
        .focus_group()
        .focus_group_axis(FocusGroupAxis::Both)
        .focus_group_active(format!("settings-theme-{}", chosen.to_ascii_lowercase()))
        .w_full()
        .gap(gap)
        .flex_wrap();
    for entry in &entries {
        cards = cards.child(theme_card(
            entry,
            entry.spec.eq_ignore_ascii_case(chosen),
            width,
            cx,
        ));
    }
    let mut line = Line::new("settings-theme", "Theme")
        .about("Auto follows the system. Files in the themes folder are listed here too.")
        .of(SettingId::Theme)
        .under(cards);
    if let Some(spec) = cx.s.theme_from_command_line() {
        line = line.note(
            "session",
            format!(
                "This run was started with --theme {spec}, which is what it shows. A theme chosen \
                 here shows from the next start."
            ),
            Tone::Warn,
        );
    } else if !cx.s.theme_spec.eq_ignore_ascii_case(chosen) {
        line = line.note(
            "session",
            "Another theme was picked for this session. Choose one here to keep it.",
            Tone::Quiet,
        );
    }
    line.draw(cx)
}

fn theme_card(entry: &ThemePickerEntry, on: bool, width: f32, cx: &Cx<'_>) -> El {
    let theme = &entry.preview_theme;
    let spec = entry.spec.clone();
    let border = if on { cx.theme.accent } else { cx.theme.border };
    col()
        .key(format!("settings-theme-{}", entry.spec))
        .role("radio")
        .label(format!("{}, {}", entry.label, entry.subtitle))
        .checked(on)
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .w(width)
        .radius(8.0)
        .clip_rounded(8.0)
        .border(if on { 2.0 } else { 1.0 }, border)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| st.choose_theme_setting(&spec))
        .child(sample_diff(theme, cx))
        .child(
            row()
                .w_full()
                .px(9.0)
                .py(5.0)
                .gap(6.0)
                .center_y()
                .fill(cx.theme.panel)
                .child(
                    text(entry.label.clone())
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate()
                        .font(cx.theme.small(cx.kit))
                        .color(cx.theme.ink),
                )
                .child(
                    text(if on { "✓" } else { "" })
                        .font(cx.theme.small(cx.kit))
                        .color(cx.theme.accent),
                ),
        )
}

/// Three lines of a diff: unchanged, removed and added.
fn sample_diff(theme: &Theme, cx: &Cx<'_>) -> El {
    let syntax = &theme.syntax;
    let bg = from_rgb(theme.chrome.bg);
    let line = |fill: Color, sign: (&'static str, Rgb), words: &[(&'static str, Rgb)]| {
        let word = |(word, color): (&'static str, Rgb)| {
            text(word)
                .font(cx.theme.mono_small(cx.kit))
                .color(from_rgb(color))
        };
        let mut out = row().w_full().px(8.0).fill(fill).child(word(sign).w(12.0));
        for part in words {
            out = out.child(word(*part));
        }
        out
    };
    col()
        .w_full()
        .py(6.0)
        .fill(bg)
        .a11y_hidden()
        .child(line(
            bg,
            (" ", syntax.plain),
            &[
                ("let ", syntax.keyword),
                ("n = ", syntax.plain),
                ("0", syntax.number),
                (";", syntax.punctuation),
            ],
        ))
        .child(line(
            from_rgb(theme.diff.del_bg),
            ("-", theme.diff.del_sign),
            &[("refresh", syntax.function), ("()", syntax.punctuation)],
        ))
        .child(line(
            from_rgb(theme.diff.add_bg),
            ("+", theme.diff.add_sign),
            &[("renew", syntax.function), ("()", syntax.punctuation)],
        ))
}

// ----- How the window draws ------------------------------------------------------------------

/// The notes under the Renderer row, each with whether it is a problem: a value of
/// `[ui] renderer` this version does not know, and what comes before the setting in this run
/// when the switch or Rune's variable does.
pub(crate) fn renderer_notes(s: &AppState) -> Vec<(String, bool)> {
    let mut notes = Vec::new();
    let written = s.app_config.ui.renderer.trim();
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

fn renderer(cx: &Cx<'_>) -> El {
    let chosen = Renderer::parse(&cx.config().ui.renderer)
        .and_then(|chosen| Renderer::ALL.iter().position(|r| *r == chosen));
    let labels: Vec<&str> = Renderer::ALL.iter().map(|r| r.label()).collect();
    let (control, width) = choice(
        cx,
        "settings-renderer-choice",
        "Renderer",
        &labels,
        chosen,
        |st, at| {
            if let Some(renderer) = Renderer::ALL.get(at) {
                st.change_setting(SettingId::Renderer, |c| {
                    c.ui.renderer = renderer.key().to_string();
                });
            }
        },
    );
    let mut line = Line::new("settings-renderer", "Renderer")
        .about(RENDERER_DESCRIPTION)
        .of(SettingId::Renderer)
        .control(control, width);
    for (index, (note, problem)) in renderer_notes(cx.s).into_iter().enumerate() {
        line = line.note(
            &format!("note-{index}"),
            note,
            if problem { Tone::Warn } else { Tone::Quiet },
        );
    }
    line.draw(cx)
}

// ----- Motion --------------------------------------------------------------------------------

fn motion<'a>() -> Group<'a> {
    Group::new(
        "Motion",
        vec![
            Row::setting(
                SettingId::AnimationMode,
                "Animations",
                "animations motion master mode auto on off reduce reduced accessibility",
                motion_mode,
            ),
            Row::setting(
                SettingId::AnimationSpeed,
                "Speed",
                "animations motion transition speed scale instant fast normal relaxed slow slider",
                motion_speed,
            ),
            switch_row(
                SettingId::PanelTransitions,
                "settings-anim-panels",
                "Panels",
                "The list and the side panel slide in and out.",
                "animations motion side panel drawer transitions navigator inspector",
                |c| c.ui.animations.panel_transitions,
                |c, on| c.ui.animations.panel_transitions = on,
            ),
            switch_row(
                SettingId::ModalTransitions,
                "settings-anim-modals",
                "Dialogs",
                "The palette, the switcher and the comment composer fade in.",
                "animations motion modal popover transitions palette composer theme",
                |c| c.ui.animations.modal_transitions,
                |c, on| c.ui.animations.modal_transitions = on,
            ),
            switch_row(
                SettingId::SmoothScroll,
                "settings-anim-scroll",
                "Smooth scrolling",
                "The wheel and a jump to a line glide instead of stepping.",
                "animations motion smooth scroll jump to line glide",
                |c| c.ui.animations.smooth_scroll,
                |c, on| c.ui.animations.smooth_scroll = on,
            ),
            switch_row(
                SettingId::LandingHighlight,
                "settings-anim-landing",
                "Highlight the line of a jump",
                "The line that was jumped to flashes and fades.",
                "animations motion landing line highlight fade flash",
                |c| c.ui.animations.landing_highlight,
                |c, on| c.ui.animations.landing_highlight = on,
            ),
        ],
    )
}

fn motion_mode(cx: &Cx<'_>) -> El {
    let motion = &cx.config().ui.animations;
    let system = if cx.system_reduced_motion {
        "The system asks for reduced motion"
    } else {
        "The system does not ask for reduced motion"
    };
    let now = if motion.is_reduced_motion(cx.system_reduced_motion) {
        "nothing moves".to_string()
    } else {
        format!(
            "things move at {:.1}×",
            motion.effective_speed_scale(cx.system_reduced_motion)
        )
    };
    let (control, width) = choice(
        cx,
        "settings-anim-mode-choice",
        "Animations",
        &["Auto (OS)", "On", "Off"],
        Some(match motion.mode {
            AnimationMode::Auto => 0,
            AnimationMode::On => 1,
            AnimationMode::Off => 2,
        }),
        |st, at| {
            st.change_setting(SettingId::AnimationMode, |c| {
                c.ui.animations.mode = match at {
                    0 => AnimationMode::Auto,
                    1 => AnimationMode::On,
                    _ => AnimationMode::Off,
                };
            });
        },
    );
    Line::new("settings-anim-mode", "Animations")
        .about(format!("{system}: {now}."))
        .of(SettingId::AnimationMode)
        .control(control, width)
        .draw(cx)
}

fn set_speed(config: &mut AppConfig, speed: f32) {
    let speed = (speed * 10.0).round() / 10.0;
    config.ui.animations.speed_scale =
        speed.clamp(MIN_ANIMATION_SPEED_SCALE, MAX_ANIMATION_SPEED_SCALE);
}

fn motion_speed(cx: &Cx<'_>) -> El {
    let speed = cx.config().ui.animations.clamped_speed_scale();
    let (control, width) = slider(
        cx,
        SettingId::AnimationSpeed,
        "settings-speed-slider",
        "Speed",
        speed.min(2.0),
        MIN_ANIMATION_SPEED_SCALE..=2.0,
        0.1,
        format!("{speed:.1}×"),
        set_speed,
    );
    let named = ANIMATION_SPEED_PRESETS
        .iter()
        .position(|(_, preset)| (speed - preset).abs() < 0.05);
    let mut presets = row().gap(6.0).flex_wrap();
    for (at, &(label, preset)) in ANIMATION_SPEED_PRESETS.iter().enumerate() {
        let on = named == Some(at);
        presets = presets.child(
            super::page::button(
                &format!("settings-speed-{label}"),
                label,
                cx,
                move |st: &mut AppState| {
                    st.change_setting(SettingId::AnimationSpeed, |c| set_speed(c, preset));
                },
            )
            .a11y_selected(on)
            .border(
                1.0,
                if on {
                    cx.theme.accent
                } else {
                    cx.theme.border_subtle
                },
            ),
        );
    }
    Line::new("settings-anim-speed", "Speed")
        .about(format!(
            "How long a movement takes: {} now.",
            AnimationConfig::speed_preset_label(speed).to_lowercase()
        ))
        .of(SettingId::AnimationSpeed)
        .control(control, width)
        .under(presets)
        .draw(cx)
}
