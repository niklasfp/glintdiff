//! The About dialog of the desktop app: the app icon and name, the version and commit, and
//! the About, Credits and Diagnostics tabs. What it says comes from `glintdiff_core::about`;
//! this module draws it and adds the one fact only the desktop app knows, how this run's
//! window draws.
//!
//! It is a Rune modal through [`crate::dialog_ui`], like every dialog of the window: the
//! scrim and the card, `Tab` kept inside the card, and `Esc`, `Enter` and a press beside the
//! card closing it. The opening motion is drawn from the poll's clock
//! ([`AppState::poll_about`]); under reduced motion the still frame is drawn at once.
//!
//! Opening About never reads the network; update checks run only when the user explicitly
//! triggers Check for updates (or opts into `[updates] check = "auto"`), and Copy diagnostics
//! copies only the Diagnostics tab's plain Markdown.

use glintdiff_core::about::{self, AboutTab, DiagnosticRow, MotionFrame};
use std::sync::OnceLock;

use rune::{Color, Cursor, El, Icon, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::Kit;

use crate::AppState;
use crate::renderer::{RendererChoice, RendererSource};
use crate::theme::{GuiTheme, rgb};

/// The width the card asks for; a narrower window keeps it inside its edges.
const CARD_WIDTH: f32 = 456.0;

/// The icon's size in points.
const ICON: f32 = 76.0;

/// The fixed height of the tab's pane, so switching tabs never moves the buttons.
const PANE_HEIGHT: f32 = 244.0;

/// Mounts the About dialog over the window when it is open.
pub(crate) fn mount(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    system_reduced_motion: bool,
    overlays: &mut Vec<El>,
) {
    if !s.about_open {
        return;
    }
    let frame = s.about_frame(system_reduced_motion);

    let scrim = crate::dialog_ui::scrim("about-scrim", theme);

    let header = col()
        .w_full()
        .items_center()
        .gap(4.0)
        .pt(4.0)
        .child(logo(frame, theme))
        .child(name(frame, theme, kit))
        .child(
            text(about::TAGLINE)
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        );

    let chips = row()
        .w_full()
        .justify_center()
        .gap(6.0)
        .child(chip(
            "about-version-chip",
            about::NAME,
            glintdiff_core::APP_VERSION,
            glintdiff_core::APP_VERSION,
            theme,
            kit,
        ))
        .child(chip(
            "about-commit-chip",
            "Commit",
            glintdiff_core::APP_GIT_SHA,
            glintdiff_core::APP_GIT_SHA,
            theme,
            kit,
        ));

    let tabs = row()
        .key("about-tabs")
        .role("tablist")
        .label("About, Credits, Diagnostics")
        // One Tab stop, the tab that shows, where the keyboard is when the dialog opens. The
        // arrow keys and `Enter` stay `handle_key`'s.
        .focus_group()
        .focus_group_active(tab_key(s.about_tab))
        .px(3.0)
        .py(3.0)
        .gap(2.0)
        .radius(8.0)
        .fill(theme.panel)
        .border(1.0, theme.border_subtle)
        .child(tab_button(s, AboutTab::About, theme, kit))
        .child(tab_button(s, AboutTab::Credits, theme, kit))
        .child(tab_button(s, AboutTab::Diagnostics, theme, kit));

    let pane = col()
        .key("about-pane")
        .w_full()
        .h(PANE_HEIGHT)
        .min_h(0.0)
        .pt(2.0)
        .child(match s.about_tab {
            AboutTab::About => about_tab(s, theme, kit),
            AboutTab::Credits => credits_tab(theme, kit),
            AboutTab::Diagnostics => diagnostics_tab(s, theme, kit),
        });

    let copied = s.about_copied_at.is_some();
    let actions = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(link_button(theme, kit))
        .child(copy_button(copied, theme, kit))
        .child(el().grow(1.0))
        .child(close_button(theme, kit));

    let dialog = col()
        .w_frac(1.0)
        .max_w(CARD_WIDTH)
        .radius(12.0)
        .clip_rounded(12.0)
        .padding(20.0)
        .pt(16.0)
        .gap(10.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .shadow(24.0, 60.0, Color::BLACK.alpha(0.35))
        .child(header)
        .child(chips)
        .child(row().w_full().justify_center().child(tabs))
        .child(pane)
        .child(el().w_full().h(1.0).fill(theme.border_subtle))
        .child(actions);

    let layer = col()
        .key("about-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(52.0)
        .px(16.0)
        .items_center()
        .child(crate::dialog_ui::modal(
            dialog,
            "about-dialog",
            |st: &mut AppState| {
                st.close_about_modal();
            },
        ));

    overlays.push(scrim);
    overlays.push(layer);
}

pub(crate) fn tab_key(tab: AboutTab) -> String {
    format!("about-tab-{}", tab.index())
}

fn tab_button(s: &AppState, tab: AboutTab, theme: &GuiTheme, kit: &Kit) -> El {
    let selected = s.about_tab == tab;
    row()
        .key(tab_key(tab))
        .role("tab")
        .label(tab.label())
        .checked(selected)
        .focusable(true)
        .keyboard_focus_only()
        .focus_ring(1.0, 0.0, theme.border_focus)
        .px(12.0)
        .py(3.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .fill(if selected { theme.bg } else { theme.panel })
        .on_press(move |st: &mut AppState| {
            st.about_tab = tab;
            st.about_copied_at = None;
        })
        .child(
            text(tab.label())
                .font(if selected {
                    theme.ui_semibold(kit)
                } else {
                    theme.small(kit)
                })
                .color(if selected {
                    theme.ink
                } else {
                    theme.ink_secondary
                }),
        )
}

/// The icon, drawn from the app's own SVG in three layers: the square and its divider, the
/// bars at the SVG's own places, as wide as the motion has them, and the stars. The last frame
/// of the motion and the still frame are the same drawing, so nothing jumps when it ends.
fn logo(frame: MotionFrame, theme: &GuiTheme) -> El {
    let colors = about::icon_colors(theme.dark);
    let scale = ICON / about::ICON_VIEW;
    let height = about::BAR_HEIGHT * scale;
    let mut logo = el()
        .key("about-icon")
        .w(ICON)
        .h(ICON)
        .a11y_hidden()
        .child(icon(icon_layer(theme.dark, IconLayer::Square), ICON).absolute(0.0, 0.0));
    for (bars, shares) in [
        (&about::LEFT_BARS[..], &frame.left[..]),
        (&about::RIGHT_BARS[..], &frame.right[..]),
    ] {
        for (bar, share) in bars.iter().zip(shares) {
            let width = bar.width * scale * share.clamp(0.0, 1.0);
            if width <= 0.0 {
                continue;
            }
            logo = logo.child(
                el().absolute(bar.x * scale, bar.y * scale)
                    // A bar grows from nothing: while it is narrower than its rounded ends,
                    // they are as round as its width allows.
                    .w(width)
                    .h(height)
                    .radius(width.min(height) / 2.0)
                    .fill(rgb(bar.color.rgb(colors))),
            );
        }
    }
    if frame.glint > 0.0 {
        // The stars grow from the big glint's centre while they fade in.
        let size = ICON * (0.6 + 0.4 * frame.glint);
        let (cx, cy) = about::GLINT_CENTRE;
        logo = logo.child(
            icon(icon_layer(theme.dark, IconLayer::Stars), size)
                .absolute(
                    cx * scale * (1.0 - size / ICON),
                    cy * scale * (1.0 - size / ICON),
                )
                .opacity(frame.glint.clamp(0.0, 1.0)),
        );
    }
    logo
}

#[derive(Clone, Copy)]
enum IconLayer {
    /// The rounded square, its rim and the divider: every element but the bars and stars.
    Square,
    /// The three stars: the icon's paths.
    Stars,
}

/// One layer of the app icon, cut from the same SVG the start page draws whole.
fn icon_layer(dark: bool, layer: IconLayer) -> &'static Icon {
    static BODIES: [OnceLock<String>; 4] = [const { OnceLock::new() }; 4];
    static ICONS: [OnceLock<Icon>; 4] = [const { OnceLock::new() }; 4];
    let (svg, name) = match (dark, layer) {
        (true, IconLayer::Square) => (DARK_SVG, "glintdiff-about-square"),
        (true, IconLayer::Stars) => (DARK_SVG, "glintdiff-about-stars"),
        (false, IconLayer::Square) => (LIGHT_SVG, "glintdiff-about-square-light"),
        (false, IconLayer::Stars) => (LIGHT_SVG, "glintdiff-about-stars-light"),
    };
    let index = usize::from(!dark) * 2 + usize::from(matches!(layer, IconLayer::Stars));
    let body = BODIES[index].get_or_init(|| {
        let bar = format!("height=\"{}\"", about::BAR_HEIGHT);
        let inner = svg
            .find("<svg")
            .and_then(|start| svg[start..].find('>').map(|end| start + end + 1))
            .and_then(|from| svg.rfind("</svg>").map(|to| &svg[from..to]))
            .unwrap_or_default();
        // The SVG has one element a line.
        inner
            .lines()
            .filter(|line| {
                let line = line.trim_start();
                match layer {
                    IconLayer::Stars => line.starts_with("<path"),
                    IconLayer::Square => !line.starts_with("<path") && !line.contains(&bar),
                }
            })
            .map(|line| format!("{line}\n"))
            .collect()
    });
    ICONS[index].get_or_init(|| Icon {
        name,
        view: about::ICON_VIEW,
        body,
    })
}

const DARK_SVG: &str = include_str!("../../../assets/glintdiff-icon.svg");
const LIGHT_SVG: &str = include_str!("../../../assets/glintdiff-icon-light.svg");

/// "GlintDiff" large, one letter lit while the shine crosses it.
fn name(frame: MotionFrame, theme: &GuiTheme, kit: &Kit) -> El {
    let font = TextStyle {
        size: (theme.fonts.ui.size * 1.9).round(),
        line_height: (theme.fonts.ui.line_height * 1.9).round(),
        ..theme.ui_semibold(kit)
    };
    let lit = frame
        .shine
        .map(|shine| {
            let across = (shine * about::NAME.chars().count() as f32).floor() as usize;
            [across.saturating_sub(1), across]
        })
        .unwrap_or([usize::MAX; 2]);
    let mut word = row().key("about-name").gap(0.0).center_y();
    for (index, ch) in about::NAME.chars().enumerate() {
        let on = lit.contains(&index);
        word = word.child(text(ch.to_string()).font(font).color(if on {
            theme.accent
        } else {
            theme.ink
        }));
    }
    word
}

fn chip(
    key: &'static str,
    label: &'static str,
    shown: &'static str,
    copied: &'static str,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(format!("Copy {label} {shown}"))
        .help("Copy")
        .px(10.0)
        .py(2.0)
        .radius(999.0)
        .fill(theme.panel)
        .border(1.0, theme.border_subtle)
        .cursor(Cursor::Pointer)
        .on_press(move |_st: &mut AppState, tx: &mut Tx| tx.copy(copied.to_string()))
        .child(
            text(shown)
                .font(theme.mono_small(kit))
                .color(theme.ink_secondary),
        )
}

fn about_tab(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    use glintdiff_core::updates::UpdateStatus;

    let status = &s.updates.status;
    let status_color = match status {
        UpdateStatus::Available(_) | UpdateStatus::ReadyToRestart { .. } => theme.accent,
        UpdateStatus::UpToDate { .. } => theme.good,
        UpdateStatus::Error { .. } => theme.crit,
        UpdateStatus::Checking
        | UpdateStatus::Downloading { .. }
        | UpdateStatus::Verifying { .. }
        | UpdateStatus::Restarting { .. } => theme.accent,
        // An answer, not a failure: there is nothing on the stable channel yet.
        UpdateStatus::Idle | UpdateStatus::NoStableRelease { .. } => theme.ink_secondary,
    };

    let mut update_card = col()
        .key("about-updates-card")
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(6.0)
        .radius(8.0)
        .fill(theme.panel)
        .border(1.0, theme.border_subtle)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(
                    text(status.status_line())
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap()
                        .font(theme.ui_semibold(kit))
                        .color(status_color),
                )
                .child(about_update_action_button(s, theme, kit)),
        );

    if let Some(detail) = status.detail_line() {
        update_card = update_card.child(
            text(detail)
                .w_full()
                .wrap()
                .font(theme.small(kit))
                .color(theme.muted),
        );
    }

    col()
        .w_full()
        .h_full()
        .items_center()
        .gap(8.0)
        .pt(10.0)
        .pb(6.0)
        .child(
            text(about::WHAT_IT_DOES)
                .wrap()
                .max_w(380.0)
                .center()
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        )
        .child(
            text(about::LICENSE)
                .font(theme.small(kit))
                .color(theme.muted),
        )
        .child(
            row().key("about-repo-link").child(
                crate::links_ui::link_label(
                    "github.com/niklasfp/glintdiff",
                    Some(glintdiff_core::APP_REPO_URL),
                    theme,
                )
                .font(theme.small(kit)),
            ),
        )
        .child(el().grow(1.0).min_h(12.0))
        .child(update_card)
}

fn about_update_action_button(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    use glintdiff_core::updates::UpdateStatus;

    match &s.updates.status {
        UpdateStatus::ReadyToRestart { .. } => row()
            .key("about-update-restart")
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
        UpdateStatus::Available(up) => {
            let release_url = up.release_url.clone();
            row()
                .key("about-update-open")
                .role("link")
                .label("Open release page")
                .px(10.0)
                .py(4.0)
                .radius(6.0)
                .fill(theme.accent)
                .cursor(Cursor::Pointer)
                .on_press(move |_st: &mut AppState, tx: &mut Tx| {
                    let _ = tx.open_url(&release_url);
                })
                .child(
                    text("Open release ↗")
                        .font(theme.ui_semibold(kit))
                        .color(theme.on_accent),
                )
        }
        status if status.is_busy() => row()
            .key("about-update-busy")
            .px(10.0)
            .py(4.0)
            .radius(6.0)
            .fill(theme.bg)
            .border(1.0, theme.border_subtle)
            .child(text("Working…").font(theme.small(kit)).color(theme.muted)),
        _ => row()
            .key("about-update-check")
            .role("button")
            .label("Check for updates")
            .px(10.0)
            .py(4.0)
            .radius(6.0)
            .fill(theme.bg)
            .border(1.0, theme.border_subtle)
            .cursor(Cursor::Pointer)
            .on_press(|st: &mut AppState, _: &mut Tx| st.check_for_updates())
            .child(
                text("Check for updates")
                    .font(theme.small(kit))
                    .color(theme.ink),
            ),
    }
}

fn credits_tab(theme: &GuiTheme, kit: &Kit) -> El {
    let mut list = col().w_full().gap(3.0);
    list = list.child(
        text(about::CREDITS_INTRO)
            .wrap()
            .font(theme.small(kit))
            .color(theme.muted),
    );
    for credit in about::CREDITS {
        list = list.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(10.0)
                .center_y()
                .child(
                    text(credit.name)
                        .w(112.0)
                        .font(theme.ui_semibold(kit))
                        .color(theme.ink),
                )
                .child(
                    text(credit.what)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap()
                        .font(theme.small(kit))
                        .color(theme.ink_secondary),
                )
                .child(
                    text(credit.license)
                        .font(theme.mono_small(kit))
                        .color(theme.muted),
                ),
        );
    }
    list
}

fn diagnostics_tab(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let rows = s.about_diagnostics(&theme.label);
    let mut list = col().w_full().gap(3.0);
    for fact in &rows {
        list = list.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(14.0)
                .child(
                    text(fact.label)
                        .w(96.0)
                        .font(theme.small(kit))
                        .color(theme.muted),
                )
                .child(
                    text(fact.value.clone())
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap()
                        .font(theme.mono_small(kit))
                        .color(theme.ink),
                ),
        );
    }
    let note = if s.about_copied_at.is_some() {
        text(about::COPIED)
            .font(theme.ui_semibold(kit))
            .color(theme.good)
    } else {
        text(about::DIAGNOSTICS_NOTE)
            .font(theme.small(kit))
            .color(theme.muted)
    };
    list.child(
        row()
            .w_full()
            .pt(6.0)
            .child(note.wrap().max_w(CARD_WIDTH - 48.0)),
    )
}

fn link_button(theme: &GuiTheme, kit: &Kit) -> El {
    row()
        .key("about-github")
        .role("link")
        .label("GitHub")
        .help(glintdiff_core::APP_REPO_URL)
        .px(10.0)
        .py(5.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .on_press(|_st: &mut AppState, tx: &mut Tx| {
            let _ = tx.open_url(glintdiff_core::APP_REPO_URL);
        })
        .child(
            text("GitHub ↗")
                .font(theme.ui_semibold(kit))
                .color(theme.accent),
        )
}

fn copy_button(copied: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let label = theme.label.clone();
    row()
        .key("about-copy")
        .role("button")
        .label(if copied {
            about::COPIED
        } else {
            "Copy diagnostics"
        })
        .help("Copy the Diagnostics tab as Markdown")
        .px(12.0)
        .py(5.0)
        .radius(6.0)
        .fill(theme.panel)
        .border(1.0, theme.border_subtle)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState, tx: &mut Tx| st.copy_about_diagnostics(&label, tx))
        .child(
            text(if copied {
                about::COPIED_BUTTON
            } else {
                "Copy diagnostics"
            })
            .font(theme.small(kit))
            .color(if copied { theme.good } else { theme.ink }),
        )
}

fn close_button(theme: &GuiTheme, kit: &Kit) -> El {
    row()
        .key("about-close")
        .role("button")
        .label("Close")
        .px(14.0)
        .py(5.0)
        .radius(6.0)
        .fill(theme.accent)
        .cursor(Cursor::Pointer)
        .on_press(|st: &mut AppState, _: &mut Tx| st.close_about_modal())
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(
                    text("Close")
                        .font(theme.ui_semibold(kit))
                        .color(theme.on_accent),
                )
                .child(
                    text("esc")
                        .font(theme.mono_small(kit))
                        .color(theme.on_accent.alpha(0.65))
                        .a11y_hidden(),
                ),
        )
}

impl AppState {
    /// The rows of the About dialog's Diagnostics tab: the build, the system and its version,
    /// how this run's window draws, the theme on screen and where the configuration lives.
    pub fn about_diagnostics(&self, theme: &str) -> Vec<DiagnosticRow> {
        let extra = [
            DiagnosticRow::new(
                "OS version",
                // Read once per run; a system that does not say has no version to show.
                procwatch::os_version().map_or("unknown".to_string(), ToString::to_string),
            ),
            DiagnosticRow::new("Renderer", renderer_fact(self.renderer.as_ref())),
            DiagnosticRow::new(
                "Updates",
                glintdiff_core::updates::diagnostics_value(
                    self.app_config.updates.check,
                    self.app_config.updates.channel,
                    glintdiff_core::updates::install_mode_label(
                        self.updates.capability.is_in_place(),
                    ),
                ),
            ),
        ];
        about::diagnostics(
            theme,
            self.config_paths.file(),
            self.config_paths.home(),
            &extra,
        )
    }

    /// The Diagnostics tab as Markdown, put on the clipboard by Copy diagnostics.
    pub fn about_diagnostics_markdown(&self, theme: &str) -> String {
        about::diagnostics_markdown(&self.about_diagnostics(theme))
    }

    /// Puts the Diagnostics tab on the clipboard and shows the confirmation.
    pub fn copy_about_diagnostics(&mut self, theme: &str, tx: &mut Tx) {
        tx.copy(self.about_diagnostics_markdown(theme));
        self.about_copied_at = Some(tx.clock());
    }
}

/// How this run's window draws and why, from [`RendererChoice`].
fn renderer_fact(choice: Option<&RendererChoice>) -> String {
    let Some(choice) = choice else {
        return "not chosen here".to_string();
    };
    let how = match choice.cpu_first {
        rune::CpuFirst::Auto => "GPU when available",
        rune::CpuFirst::Gpu => "GPU",
        rune::CpuFirst::Only => "CPU",
        _ => "GPU when available",
    };
    let why = match &choice.source {
        RendererSource::Setting => "from [ui] renderer".to_string(),
        RendererSource::Switch(renderer) => format!("from --renderer {}", renderer.key()),
        RendererSource::Environment(value) => {
            format!("from {}={value}", crate::renderer::ENVIRONMENT_VARIABLE)
        }
    };
    format!("{how} · {why}")
}
