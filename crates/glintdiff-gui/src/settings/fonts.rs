//! The fonts of Appearance and the font state behind them.
//!
//! Rows, labels, hints, stepping and family suggestions come from
//! `glintdiff_core::font_settings`, shared with the terminal UI. This module renders them and
//! applies the result to Rune: sizes through `GuiTheme`, families through the two font slots.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use glintdiff_core::config::FontConfig;
use glintdiff_core::font_settings::{
    self, CODE_PREVIEW_LINES, FontFamilyEntry, FontField, FontRole, INTERFACE_PREVIEW_TEXT,
    MAX_FONT_CATALOG_ENTRIES, ResolvedFonts, field_info,
};
use glintdiff_core::settings_changes::SettingId;
use rune::{Color, Cursor, El, ScrollSpec, Tx, col, el, row, text};
use rune_kit::syntax::Highlighter;

use super::page::{Cx, Group, Line, Row, Tone, button, text_input};
use super::{SettingsSection, text_edit_from};
use crate::syntax::{diff_code_el, syntax_theme};
use crate::{AppState, MainViewMode};

/// Family Rune puts behind its sans slot at launch.
pub const DEFAULT_SANS_FAMILY: &str = "Inter";
/// Family list Rune puts behind its mono slot at launch (the system monospace fonts).
pub const DEFAULT_MONO_FAMILY: &str = "ui-monospace";

const CATALOG_POLL: Duration = Duration::from_millis(60);

/// The font families installed on this machine, listed once on a background thread.
#[derive(Default)]
pub enum FontCatalog {
    #[default]
    NotLoaded,
    Loading(Receiver<Vec<FontFamilyEntry>>),
    /// Empty when the platform cannot list its fonts.
    Ready(Arc<[FontFamilyEntry]>),
}

/// Font state of the desktop app that is not part of the saved configuration.
#[derive(Default)]
pub struct FontSettingsUi {
    /// The code size `⌘+` and `⌘-` chose for this session.
    pub session_size: Option<f32>,
    /// Role whose family suggestions are expanded.
    pub picker_open: Option<FontRole>,
    pub catalog: FontCatalog,
    /// Configured families currently behind Rune's sans and mono slots (empty = launch default).
    applied_families: (String, String),
    /// Code line height the diff was last laid out with.
    code_line_height: Option<f32>,
}

impl FontSettingsUi {
    /// Installed families, once they are known and the platform could list any.
    pub fn installed_families(&self) -> Option<&[FontFamilyEntry]> {
        match &self.catalog {
            FontCatalog::Ready(entries) if !entries.is_empty() => Some(entries),
            _ => None,
        }
    }
}

impl AppState {
    /// The font configuration in effect: the settings, with the code size of this session.
    pub fn effective_fonts(&self) -> FontConfig {
        let mut fonts = self.app_config.ui.fonts.clone();
        if let Some(size) = self.fonts_ui.session_size {
            fonts.code.size = size;
        }
        fonts
    }

    /// `−` and `+` of a numeric font row.
    pub fn step_font_setting(&mut self, role: FontRole, field: FontField, steps: i32) {
        self.change_setting(SettingId::Font(role, field), |c| {
            font_settings::step_field(&mut c.ui.fonts, role, field, steps);
        });
    }

    /// Picks a suggested family for a role.
    pub fn choose_font_family(&mut self, role: FontRole, name: &str) {
        let id = SettingId::Font(role, FontField::Family);
        self.settings.texts.entry(id).or_default().edit = text_edit_from(Some(name));
        self.commit_setting_text(id);
    }

    /// **Keep** on the code size: the size of this session becomes the setting.
    pub fn keep_session_font_size(&mut self) {
        if let Some(size) = self.fonts_ui.session_size {
            self.change_setting(SettingId::Font(FontRole::Code, FontField::Size), |c| {
                c.ui.fonts.code.size = size;
            });
            self.fonts_ui.session_size = None;
        }
    }

    pub fn toggle_font_picker(&mut self, role: FontRole) {
        self.fonts_ui.picker_open = if self.fonts_ui.picker_open == Some(role) {
            None
        } else {
            Some(role)
        };
    }

    /// Changes the code font size outside Settings: `steps` half-points, or `None` for the
    /// default size. Lasts for this session; the row of the size in Settings can keep it.
    pub fn zoom_code_font(&mut self, steps: Option<i32>) {
        let mut fonts = self.effective_fonts();
        match steps {
            Some(steps) => {
                font_settings::step_field(&mut fonts, FontRole::Code, FontField::Size, steps);
            }
            None => fonts.code.size = FontConfig::default().code.size,
        }
        let label = font_settings::field_value_label(&fonts, FontRole::Code, FontField::Size);
        self.status_message = Some(format!(
            "Code font size: {label} for this session (keep it in Settings)"
        ));
        let configured = self.app_config.ui.fonts.code.size;
        self.fonts_ui.session_size = (fonts.code.size != configured).then_some(fonts.code.size);
    }

    /// The slot family lists Rune should switch to, when the effective families changed since
    /// they were last applied. A family that is not installed falls back to the launch default.
    pub fn take_font_family_change(&mut self) -> Option<(String, String)> {
        let fonts = self.effective_fonts();
        let sans = fonts.interface.family_list();
        let mono = fonts.code.family_list();
        let applied = &self.fonts_ui.applied_families;
        if applied.0 == sans.unwrap_or_default() && applied.1 == mono.unwrap_or_default() {
            return None;
        }
        let slots = (
            font_settings::slot_family_list(sans, DEFAULT_SANS_FAMILY),
            font_settings::slot_family_list(mono, DEFAULT_MONO_FAMILY),
        );
        self.fonts_ui.applied_families = (
            sans.unwrap_or_default().to_string(),
            mono.unwrap_or_default().to_string(),
        );
        Some(slots)
    }

    /// Per-frame font upkeep: switches Rune's font slots when the families changed, keeps the
    /// line under the reading cursor in view when the code line height changed, and collects
    /// the installed-font list once Settings needs it. Constant time unless something changed.
    pub fn poll_fonts(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        if let Some((sans, mono)) = self.take_font_family_change() {
            tx.set_font_families(sans, mono);
            changed = true;
        }

        let line_height = ResolvedFonts::from_config(&self.effective_fonts())
            .mono
            .line_height;
        let previous = self.fonts_ui.code_line_height.replace(line_height);
        if previous.is_some_and(|before| before != line_height)
            && self.main_view_mode == MainViewMode::Diff
            && let Some((side, line, _)) = self.active_diff_cursor
        {
            self.pending_scroll_key = Some(self.diff_line_key(side, line));
            changed = true;
        }

        changed | self.poll_font_catalog(tx)
    }

    fn poll_font_catalog(&mut self, tx: &mut Tx) -> bool {
        match &self.fonts_ui.catalog {
            FontCatalog::NotLoaded => {
                let wanted = self.settings.open
                    && (self.settings.section == SettingsSection::Appearance
                        || self.settings.is_filtering());
                if wanted {
                    self.fonts_ui.catalog = FontCatalog::Loading(spawn_font_catalog());
                    tx.wake_after(CATALOG_POLL);
                }
                false
            }
            FontCatalog::Loading(rx) => {
                let entries = match rx.try_recv() {
                    Ok(entries) => entries,
                    Err(TryRecvError::Empty) => {
                        tx.wake_after(CATALOG_POLL);
                        return false;
                    }
                    Err(TryRecvError::Disconnected) => Vec::new(),
                };
                self.fonts_ui.catalog = FontCatalog::Ready(entries.into());
                true
            }
            FontCatalog::Ready(_) => false,
        }
    }
}

/// Lists the installed font families off the UI thread, bounded to
/// [`MAX_FONT_CATALOG_ENTRIES`].
fn spawn_font_catalog() -> Receiver<Vec<FontFamilyEntry>> {
    let (sender, receiver) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("glintdiff-font-catalog".to_string())
        .spawn(move || {
            let entries = rune::text::installed_families()
                .iter()
                .take(MAX_FONT_CATALOG_ENTRIES)
                .map(|family| FontFamilyEntry {
                    name: family.name().to_string(),
                    monospace: family.monospace(),
                })
                .collect();
            let _ = sender.send(entries);
        });
    // A thread that never started drops the sender, which reads as "no fonts listed".
    drop(spawned);
    receiver
}

/// The fonts of code, then those of the interface, each with a sample above its rows.
pub(super) fn groups<'a>(_: &Cx<'a>) -> Vec<Group<'a>> {
    FontRole::ALL
        .into_iter()
        .map(|role| {
            let mut rows = vec![Row::note(move |cx| match role {
                FontRole::Code => code_preview(cx),
                FontRole::Interface => interface_preview(cx),
            })];
            for &field in role.fields() {
                let info = field_info(role, field);
                let words = format!("{} {}", info.keywords, info.hint);
                rows.push(Row::setting(
                    SettingId::Font(role, field),
                    info.label,
                    words,
                    move |cx| {
                        if field.is_text() {
                            family_row(role, cx)
                        } else {
                            number_row(role, field, cx)
                        }
                    },
                ));
            }
            Group::new(role.title(), rows)
        })
        .collect()
}

fn number_row(role: FontRole, field: FontField, cx: &Cx<'_>) -> El {
    let info = field_info(role, field);
    let id = SettingId::Font(role, field);
    let key = format!("settings-font-{}-{}", role.key(), field.key());
    let (control, width) = stepper(role, field, cx);
    let mut line = Line::new(key.clone(), info.label)
        .about(info.hint)
        .of(id)
        .control(control, width);
    if (role, field) == (FontRole::Code, FontField::Size) && cx.s.fonts_ui.session_size.is_some() {
        let now = font_settings::field_value_label(&cx.s.effective_fonts(), role, field);
        line = line.under(
            row()
                .w_full()
                .gap(10.0)
                .center_y()
                .child(
                    text(format!("This session shows {now}."))
                        .key(format!("{key}-session"))
                        .font(cx.theme.small(cx.kit))
                        .color(cx.theme.ink_secondary),
                )
                .child(button(
                    &format!("{key}-keep"),
                    "Keep it",
                    cx,
                    |st: &mut AppState| st.keep_session_font_size(),
                )),
        );
    }
    line.draw(cx)
}

fn family_row(role: FontRole, cx: &Cx<'_>) -> El {
    let s = cx.s;
    let info = field_info(role, FontField::Family);
    let id = SettingId::Font(role, FontField::Family);
    let key = format!("settings-font-{}-family", role.key());
    let open = s.fonts_ui.picker_open == Some(role);
    let input = text_input(
        cx,
        id,
        &key,
        info.label,
        role.default_family_label(),
        Some(220.0),
    );
    let browse = button(
        &format!("{key}-browse"),
        if open { "Hide ▴" } else { "Browse ▾" },
        cx,
        move |st: &mut AppState| st.toggle_font_picker(role),
    )
    .expanded(open);
    let mut line = Line::new(key, info.label).about(info.hint).of(id).control(
        row().gap(8.0).center_y().child(input).child(browse),
        220.0 + 8.0 + 80.0,
    );
    let status = font_settings::family_status(
        font_settings::family(&cx.config().ui.fonts, role),
        s.fonts_ui.installed_families(),
    );
    if let Some(hint) = font_settings::family_status_hint(role, status) {
        line = line.note("hint", hint, Tone::Warn);
    }
    if open {
        line = line.under(family_picker(role, cx));
    }
    // The list belongs to the field: going from one to the other does not leave it.
    line.draw(cx)
        .on_focus_within_change(move |st: &mut AppState, within, _: &mut Tx| {
            if !within {
                st.commit_setting_text(id);
            }
        })
}

/// Suggested families for a role, for what is typed so far; bounded by
/// `font_settings::font_choices`.
fn family_picker(role: FontRole, cx: &Cx<'_>) -> El {
    let (s, theme, kit) = (cx.s, cx.theme, cx.kit);
    let id = SettingId::Font(role, FontField::Family);
    let typed = s
        .settings
        .texts
        .get(&id)
        .map_or("", |field| field.edit.text.as_str());
    let listed = font_settings::font_choices(role, typed, s.fonts_ui.installed_families());
    let choice_key = |name: &str| format!("settings-font-{}-choice-{name}", role.key());

    let mut list = col()
        .role("listbox")
        .label(format!("{} families", role.title()))
        .focus_group()
        .w_full()
        .padding(6.0)
        .gap(2.0);
    if let Some(chosen) = listed.choices.iter().find(|choice| choice.selected) {
        list = list.focus_group_active(choice_key(chosen.name));
    }
    for choice in &listed.choices {
        let name = choice.name.to_string();
        let mut item = row()
            .key(choice_key(choice.name))
            .role("option")
            .label(name.clone())
            .a11y_selected(choice.selected)
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .w_full()
            .px(8.0)
            .py(4.0)
            .gap(8.0)
            .radius(5.0)
            .center_y()
            .cursor(Cursor::Pointer)
            .fill(if choice.selected {
                theme.selected_bg
            } else {
                Color::TRANSPARENT
            })
            .hover(theme.hover)
            .on_press(move |st: &mut AppState| st.choose_font_family(role, &name))
            .child(
                text(choice.name.to_string())
                    .grow(1.0)
                    .truncate()
                    .font(theme.ui(kit))
                    .color(if choice.selected {
                        theme.accent
                    } else {
                        theme.ink
                    }),
            );
        if choice.monospace == Some(true) {
            item = item.child(text("monospaced").font(theme.small(kit)).color(theme.muted));
        }
        if choice.selected {
            item = item.child(text("✓").font(theme.small(kit)).color(theme.accent));
        }
        list = list.child(item);
    }

    let note = if listed.choices.is_empty() {
        format!("No installed font matches \"{}\".", typed.trim())
    } else if matches!(s.fonts_ui.catalog, FontCatalog::Loading(_)) {
        "Suggested fonts · loading installed fonts…".to_string()
    } else if !listed.installed {
        "Suggested fonts · any installed family name works.".to_string()
    } else if listed.hidden() > 0 {
        format!("{} more · type to narrow the list.", listed.hidden())
    } else {
        format!("{} installed fonts.", listed.total)
    };

    col()
        .key(format!("settings-font-{}-picker", role.key()))
        .w_full()
        .radius(8.0)
        .border(1.0, theme.border_subtle)
        .clip_rounded(8.0)
        .fill(theme.bg)
        .child(
            kit.scroll_bar(
                col()
                    .key(format!("settings-font-{}-picker-scroll", role.key()))
                    .w_full()
                    .max_h(190.0)
                    .scroll(ScrollSpec::default())
                    .child(list),
            ),
        )
        .child(
            text(note)
                .px(14.0)
                .py(6.0)
                .font(theme.small(kit))
                .color(theme.muted),
        )
}

fn stepper(role: FontRole, field: FontField, cx: &Cx<'_>) -> (El, f32) {
    let (theme, kit) = (cx.theme, cx.kit);
    let fonts = &cx.config().ui.fonts;
    let info = field_info(role, field);
    let key = format!("settings-font-{}-{}", role.key(), field.key());
    let step = |suffix: &str, glyph: &'static str, label: &str, steps: i32| {
        let enabled = font_settings::can_step(fonts, role, field, steps);
        row()
            .key(format!("{key}-{suffix}"))
            .role("button")
            .label(format!("{}: {label}", info.label))
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .disabled(!enabled)
            .px(10.0)
            .py(3.0)
            .radius(6.0)
            .cursor(Cursor::Pointer)
            .fill(theme.panel)
            .hover(theme.hover)
            .border(1.0, theme.border_subtle)
            .on_press(move |st: &mut AppState| st.step_font_setting(role, field, steps))
            .child(text(glyph).font(theme.ui_semibold(kit)).color(if enabled {
                theme.ink
            } else {
                theme.muted.alpha(0.45)
            }))
    };
    let room = 96.0 * theme.fonts.interface_scale;
    let control = row()
        .gap(8.0)
        .center_y()
        .child(step("dec", "−", "less", -1))
        .child(
            row().min_w(room).center().child(
                text(font_settings::field_value_label(fonts, role, field))
                    .key(format!("{key}-value"))
                    .font(theme.ui(kit))
                    .color(theme.ink),
            ),
        )
        .child(step("inc", "+", "more", 1));
    (control, room + 90.0)
}

/// A short diff in the code font, with real diff colours and syntax highlighting.
fn code_preview(cx: &Cx<'_>) -> El {
    let (theme, kit) = (cx.theme, cx.kit);
    let syn = syntax_theme(theme, kit);
    let number = |n: Option<u32>| n.map_or_else(|| "    ".to_string(), |n| format!("{n:>4}"));

    let mut lines = col()
        .key("settings-font-code-preview")
        .w_full()
        .my(8.0)
        .py(6.0)
        .radius(8.0)
        .border(1.0, theme.border_subtle)
        .clip_rounded(8.0)
        .fill(theme.bg);
    for line in CODE_PREVIEW_LINES {
        let (bg, emph_bg, sign_color) = match line.sign {
            '+' => (theme.add_bg, theme.add_emph_bg, theme.add_sign),
            '-' => (theme.del_bg, theme.del_emph_bg, theme.del_sign),
            _ => (theme.bg, theme.bg, theme.muted),
        };
        let highlights = Highlighter::builtin().highlight(Some(line.language), line.text);
        lines = lines.child(
            row()
                .w_full()
                .px(8.0)
                .py(1.0)
                .gap(8.0)
                .fill(bg)
                .child(
                    text(format!(
                        "{} {}",
                        number(line.old_line),
                        number(line.new_line)
                    ))
                    .font(theme.mono_small(kit))
                    .color(theme.muted),
                )
                .child(
                    text(line.sign.to_string())
                        .font(theme.mono(kit))
                        .color(sign_color),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .clip_rounded(0.0)
                        .child(diff_code_el(
                            line.text,
                            &highlights,
                            &[],
                            &syn,
                            theme.ink,
                            emph_bg,
                            theme.mono(kit),
                        )),
                ),
        );
    }
    lines
}

/// A sample sentence and caption in the interface font.
fn interface_preview(cx: &Cx<'_>) -> El {
    let (theme, kit) = (cx.theme, cx.kit);
    col()
        .key("settings-font-interface-preview")
        .w_full()
        .my(8.0)
        .px(14.0)
        .py(11.0)
        .gap(3.0)
        .radius(8.0)
        .border(1.0, theme.border_subtle)
        .fill(theme.bg)
        .child(
            text(INTERFACE_PREVIEW_TEXT)
                .font(theme.ui(kit))
                .color(theme.ink),
        )
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    text("CHANGED FILES")
                        .font(theme.section_heading(kit))
                        .color(theme.muted),
                )
                .child(el().w(1.0).h(10.0).fill(theme.border_subtle))
                .child(
                    text("src/pricing.rs · +3 −1")
                        .font(theme.small(kit))
                        .color(theme.ink_secondary),
                ),
        )
}
