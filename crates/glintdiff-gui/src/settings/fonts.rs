//! Fonts subsection of Appearance & UI in the desktop Settings dialog and the font state behind it.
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
use rune::{Color, Cursor, El, ScrollSpec, TextEdit, Tx, col, el, row, text};
use rune_kit::syntax::Highlighter;
use rune_kit::{Kit, TextInput};

use glintdiff_core::settings_changes::SettingId;

use super::{Marks, SettingsSection, row_description, setting_row, settings_group, small_btn};
use crate::syntax::{diff_code_el, syntax_theme};
use crate::theme::GuiTheme;
use crate::{AppState, MainViewMode};

/// Family Rune puts behind its sans slot at launch.
pub const DEFAULT_SANS_FAMILY: &str = "Inter";
/// Family list Rune puts behind its mono slot at launch (the system monospace fonts).
pub const DEFAULT_MONO_FAMILY: &str = "ui-monospace";

const PREVIEW_KEYWORDS: &str = "fonts preview sample";
const RESET_KEYWORDS: &str = "fonts reset defaults";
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
    pub code_family: TextEdit,
    pub interface_family: TextEdit,
    /// Role whose family suggestions are expanded.
    pub picker_open: Option<FontRole>,
    pub catalog: FontCatalog,
    /// Configured families currently behind Rune's sans and mono slots (empty = launch default).
    applied_families: (String, String),
    /// Code line height the diff was last laid out with.
    code_line_height: Option<f32>,
}

impl FontSettingsUi {
    pub fn family_edit(&self, role: FontRole) -> &TextEdit {
        match role {
            FontRole::Code => &self.code_family,
            FontRole::Interface => &self.interface_family,
        }
    }

    pub fn family_edit_mut(&mut self, role: FontRole) -> &mut TextEdit {
        match role {
            FontRole::Code => &mut self.code_family,
            FontRole::Interface => &mut self.interface_family,
        }
    }

    /// Shows `fonts` in the family inputs and collapses the suggestions.
    pub fn sync_from(&mut self, fonts: &FontConfig) {
        for role in FontRole::ALL {
            let edit = self.family_edit_mut(role);
            *edit = TextEdit::default();
            edit.text = font_settings::family(fonts, role).trim().to_string();
            edit.anchor = edit.text.len();
            edit.focus = edit.text.len();
        }
        self.picker_open = None;
    }

    /// Installed families, once they are known and the platform could list any.
    pub fn installed_families(&self) -> Option<&[FontFamilyEntry]> {
        match &self.catalog {
            FontCatalog::Ready(entries) if !entries.is_empty() => Some(entries),
            _ => None,
        }
    }
}

impl AppState {
    /// The font configuration in effect: the live draft while Settings is open.
    pub fn effective_fonts(&self) -> &FontConfig {
        if self.settings.open {
            &self.settings.draft.ui.fonts
        } else {
            &self.app_config.ui.fonts
        }
    }

    /// Steps a numeric font row of the Settings draft with live preview.
    pub fn step_font_setting(
        &mut self,
        role: FontRole,
        field: FontField,
        steps: i32,
        system_dark: bool,
    ) {
        if font_settings::step_field(&mut self.settings.draft.ui.fonts, role, field, steps) {
            self.apply_settings_live_preview(system_dark);
        }
    }

    /// Takes the family typed into a role's input into the Settings draft with live preview.
    pub fn font_family_typed(&mut self, role: FontRole, system_dark: bool) {
        let typed = self.fonts_ui.family_edit(role).text.clone();
        font_settings::set_family(&mut self.settings.draft.ui.fonts, role, &typed);
        self.apply_settings_live_preview(system_dark);
    }

    /// Picks a suggested family for a role with live preview.
    pub fn choose_font_family(&mut self, role: FontRole, name: &str, system_dark: bool) {
        font_settings::set_family(&mut self.settings.draft.ui.fonts, role, name);
        let edit = self.fonts_ui.family_edit_mut(role);
        *edit = TextEdit::default();
        edit.text = name.trim().to_string();
        edit.anchor = edit.text.len();
        edit.focus = edit.text.len();
        self.apply_settings_live_preview(system_dark);
    }

    pub fn toggle_font_picker(&mut self, role: FontRole) {
        self.fonts_ui.picker_open = if self.fonts_ui.picker_open == Some(role) {
            None
        } else {
            Some(role)
        };
    }

    /// Resets only the font settings of the Settings draft, with live preview.
    pub fn reset_font_settings(&mut self, system_dark: bool) {
        self.settings.sync_draft_from_text_edits();
        self.settings.draft.ui.fonts = FontConfig::default();
        self.settings_draft_restored(system_dark);
        self.status_message = Some("Fonts reset to defaults (click Save to persist).".to_string());
    }

    /// Changes the code font size outside Settings: `steps` half-points, or `None` for the
    /// default size. Lasts for this session; saving Settings keeps it.
    pub fn zoom_code_font(&mut self, steps: Option<i32>) {
        let fonts = &mut self.app_config.ui.fonts;
        match steps {
            Some(steps) => {
                font_settings::step_field(fonts, FontRole::Code, FontField::Size, steps);
            }
            None => fonts.code.size = FontConfig::default().code.size,
        }
        let label = font_settings::field_value_label(fonts, FontRole::Code, FontField::Size);
        self.status_message = Some(format!(
            "Code font size: {label} (save in Settings to keep)"
        ));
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

        let line_height = ResolvedFonts::from_config(self.effective_fonts())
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

/// Number of Fonts rows matching a settings search.
pub(super) fn match_count(marks: &Marks<'_>, query: &str) -> usize {
    font_settings::font_rows()
        .filter(|&(role, field)| {
            marks.shows(
                SettingId::Font(role, field),
                query,
                field_info(role, field).keywords,
            )
        })
        .count()
}

/// Builds the Fonts groups: one card per role with its rows and a live preview, then reset.
pub(super) fn font_groups(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    system_dark: bool,
    query: &str,
    marks: &Marks<'_>,
) -> Vec<El> {
    let fonts = &s.settings.draft.ui.fonts;
    let mut groups = Vec::new();

    for role in FontRole::ALL {
        let mut rows = Vec::new();
        for &field in role.fields() {
            let info = field_info(role, field);
            let id = SettingId::Font(role, field);
            if !marks.shows(id, query, info.keywords) {
                continue;
            }
            let key = format!("settings-font-{}-{}", role.key(), field.key());
            if field.is_text() {
                rows.push(marks.wrap(
                    id,
                    &key,
                    theme,
                    kit,
                    family_row(s, role, theme, kit, system_dark),
                ));
                if s.fonts_ui.picker_open == Some(role) {
                    rows.push(family_picker(s, role, theme, kit, system_dark));
                }
            } else {
                rows.push(marks.wrap(
                    id,
                    &key,
                    theme,
                    kit,
                    setting_row(
                        key.clone(),
                        info.label,
                        info.hint,
                        stepper(fonts, role, field, theme, kit, system_dark),
                        theme,
                        kit,
                    ),
                ));
            }
        }
        if !rows.is_empty() && marks.shows_extra(query, PREVIEW_KEYWORDS) {
            rows.push(match role {
                FontRole::Code => code_preview(theme, kit),
                FontRole::Interface => interface_preview(theme, kit),
            });
        }
        if !rows.is_empty() {
            groups.push(settings_group(role.title(), rows, theme, kit));
        }
    }

    if !groups.is_empty() && marks.shows_extra(query, RESET_KEYWORDS) {
        groups.push(row().w_full().child(small_btn(
            "settings-font-reset",
            "Reset fonts to defaults",
            theme,
            kit,
            move |st| st.reset_font_settings(system_dark),
        )));
    }

    groups
}

fn family_row(s: &AppState, role: FontRole, theme: &GuiTheme, kit: &Kit, system_dark: bool) -> El {
    let info = field_info(role, FontField::Family);
    let typed = font_settings::family(&s.settings.draft.ui.fonts, role);
    let status = font_settings::family_status(typed, s.fonts_ui.installed_families());
    let open = s.fonts_ui.picker_open == Some(role);

    let input = TextInput::new(s.fonts_ui.family_edit(role))
        .label(info.label)
        .placeholder(role.default_family_label())
        .width(Some(230.0))
        .on_edit(move |st: &mut AppState| st.fonts_ui.family_edit_mut(role))
        .on_change(move |st: &mut AppState, _| st.font_family_typed(role, system_dark))
        .build(kit)
        .key(format!("settings-font-{}-family-input", role.key()));

    let browse = small_btn(
        format!("settings-font-{}-family-browse", role.key()),
        if open { "Hide ▴" } else { "Browse ▾" },
        theme,
        kit,
        move |st| st.toggle_font_picker(role),
    );

    let mut labels = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(
            text(info.label)
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(row_description(info.hint, theme, kit));
    if let Some(hint) = font_settings::family_status_hint(role, status) {
        labels = labels.child(
            text(hint)
                .key(format!("settings-font-{}-family-hint", role.key()))
                .font(theme.small(kit))
                .color(theme.warn),
        );
    }

    let family = row()
        .key(format!("settings-font-{}-family", role.key()))
        .w_full()
        .px(14.0)
        .py(11.0)
        .gap(16.0)
        .center_y()
        .justify_between()
        .child(labels)
        .child(row().gap(8.0).center_y().child(input).child(browse));
    // The input keeps its width, so at enlarged sizes it moves below the labels.
    if theme.fonts.interface_scale > 1.0 {
        family.flex_wrap()
    } else {
        family
    }
}

/// Suggested families for a role, bounded by `font_settings::font_choices`.
fn family_picker(
    s: &AppState,
    role: FontRole,
    theme: &GuiTheme,
    kit: &Kit,
    system_dark: bool,
) -> El {
    let typed = font_settings::family(&s.settings.draft.ui.fonts, role);
    let listed = font_settings::font_choices(role, typed, s.fonts_ui.installed_families());

    let mut list = col().w_full().padding(6.0).gap(2.0);
    for choice in &listed.choices {
        let name = choice.name.to_string();
        let mut item = row()
            .key(format!(
                "settings-font-{}-choice-{}",
                role.key(),
                choice.name
            ))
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
            .on_press(move |st: &mut AppState| st.choose_font_family(role, &name, system_dark))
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

fn stepper(
    fonts: &FontConfig,
    role: FontRole,
    field: FontField,
    theme: &GuiTheme,
    kit: &Kit,
    system_dark: bool,
) -> El {
    let button = |suffix: &str, glyph: &'static str, steps: i32| {
        let enabled = font_settings::can_step(fonts, role, field, steps);
        row()
            .key(format!(
                "settings-font-{}-{}-{suffix}",
                role.key(),
                field.key()
            ))
            .px(10.0)
            .py(3.0)
            .radius(6.0)
            .cursor(Cursor::Pointer)
            .fill(theme.bg)
            .border(1.0, theme.border_subtle)
            .on_press(move |st: &mut AppState| {
                st.step_font_setting(role, field, steps, system_dark);
            })
            .child(text(glyph).font(theme.ui_semibold(kit)).color(if enabled {
                theme.ink
            } else {
                theme.muted.alpha(0.45)
            }))
    };

    row()
        .gap(8.0)
        .center_y()
        .child(button("dec", "−", -1))
        .child(
            row().min_w(96.0).center().child(
                text(font_settings::field_value_label(fonts, role, field))
                    .key(format!(
                        "settings-font-{}-{}-value",
                        role.key(),
                        field.key()
                    ))
                    .font(theme.ui(kit))
                    .color(theme.ink),
            ),
        )
        .child(button("inc", "+", 1))
}

/// A short diff in the draft code font with real diff colours and syntax highlighting.
fn code_preview(theme: &GuiTheme, kit: &Kit) -> El {
    let syn = syntax_theme(theme, kit);
    let number = |n: Option<u32>| n.map_or_else(|| "    ".to_string(), |n| format!("{n:>4}"));

    let mut lines = col()
        .key("settings-font-code-preview")
        .w_full()
        .py(6.0)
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

/// A sample sentence and caption in the draft interface font.
fn interface_preview(theme: &GuiTheme, kit: &Kit) -> El {
    col()
        .key("settings-font-interface-preview")
        .w_full()
        .px(14.0)
        .py(11.0)
        .gap(3.0)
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
