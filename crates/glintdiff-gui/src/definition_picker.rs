//! The list to choose from when a name has several definitions (`gd`, `K`, `⌘`-click).
//!
//! It is a list to pick from and not a question, so the window behind it is not dimmed: the code
//! the name stands in stays readable while one is chosen.

use glintdiff_core::nav::DefinitionMatch;
use rune::{Cursor, El, Key, KeyEvent, ScrollSpec, Tx, col, el, row, text};
use rune_kit::Kit;

use crate::theme::GuiTheme;
use crate::{AppState, DefinitionPickerState};

pub(crate) const DEF_PICKER_KEY: &str = "def-picker-dialog";
pub(crate) const DEF_PICKER_SCROLL_KEY: &str = "def-picker-scroll";

/// Rune key of the match at `index`.
pub(crate) fn match_key(index: usize) -> String {
    format!("def-match-{index}")
}

impl DefinitionPickerState {
    fn title(&self) -> String {
        format!("{} definitions of {}", self.matches.len(), self.query_name)
    }

    fn hint(&self) -> &'static str {
        if self.peek_only {
            "Enter shows it · e opens the editor"
        } else {
            "Enter goes there · e opens the editor"
        }
    }
}

impl AppState {
    /// Goes to the chosen definition, or shows it where one was only asked for a look.
    pub fn confirm_def_picker(&mut self, tx: Option<&mut Tx>) {
        let Some(picker) = self.def_picker.take() else {
            return;
        };
        if let Some(chosen) = picker.matches.get(picker.selected).cloned() {
            if picker.peek_only {
                self.open_peek_snippet(&chosen);
            } else {
                self.navigate_to_target(chosen.path, chosen.line, chosen.side, true, tx);
            }
        }
    }
}

/// The keys of the list while it is open.
pub(crate) fn def_picker_key(s: &mut AppState, e: &KeyEvent, cmd: bool, tx: &mut Tx) -> bool {
    let Some(picker) = &mut s.def_picker else {
        return false;
    };
    let last = picker.matches.len().saturating_sub(1);
    let at = picker.selected;
    let to = match &e.key {
        Key::Escape => {
            s.def_picker = None;
            return true;
        }
        Key::Enter => {
            s.confirm_def_picker(Some(tx));
            return true;
        }
        Key::Down => (at + 1).min(last),
        Key::Up => at.saturating_sub(1),
        Key::Home => 0,
        Key::End => last,
        Key::Text(t) if !cmd => match t.as_str() {
            "j" => (at + 1).min(last),
            "k" => at.saturating_sub(1),
            "e" => {
                if let Some(chosen) = picker.matches.get(at).cloned() {
                    s.def_picker = None;
                    s.open_path_in_editor(&chosen.path, chosen.line);
                }
                return true;
            }
            "q" => {
                s.def_picker = None;
                return true;
            }
            _ => return false,
        },
        _ => return false,
    };
    picker.selected = to;
    tx.scroll_into_view_in(DEF_PICKER_SCROLL_KEY, match_key(to));
    true
}

pub(crate) fn mount_def_picker(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    let Some(picker) = &s.def_picker else {
        return;
    };
    // A search for a definition ends after a few dozen.
    let rows = picker.matches.iter().enumerate();
    let rows = rows.map(|(index, m)| match_row(m, index, index == picker.selected, theme, kit));
    let title = picker.title();
    let card = col()
        .key(DEF_PICKER_KEY)
        .role("dialog")
        .label(title.clone())
        .w(620.0)
        .shrink()
        .min_h(0.0)
        .radius(8.0)
        .padding(6.0)
        .gap(4.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .shadow(4.0, 16.0, theme.scrim)
        .child(
            row()
                .w_full()
                .px(8.0)
                .py(6.0)
                .gap(12.0)
                .center_y()
                .child(
                    text(title)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate()
                        .font(theme.ui_semibold(kit))
                        .color(theme.ink),
                )
                .child(
                    text(picker.hint())
                        .font(theme.small(kit))
                        .color(theme.muted),
                ),
        )
        .child(
            kit.scroll_bar(
                col()
                    .key(DEF_PICKER_SCROLL_KEY)
                    .role("listbox")
                    .label("Definitions")
                    .w_full()
                    .max_h(360.0)
                    .min_h(0.0)
                    .shrink()
                    .scroll(ScrollSpec::default())
                    .child(col().w_full().children(rows)),
            ),
        );
    overlays.push(
        col()
            .key("def-picker-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .pt(84.0)
            .pb(24.0)
            .items_center()
            .child(crate::dialog_ui::modal(
                card,
                DEF_PICKER_KEY,
                |st: &mut AppState| st.def_picker = None,
            )),
    );
}

/// A definition: what it is, its name, where it is, and under that how it is written.
fn match_row(m: &DefinitionMatch, index: usize, chosen: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let place = format!("{}:{}", m.path, m.line);
    let mut first = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(m.kind.short_label())
                .font(theme.mono_small(kit))
                .color(theme.muted),
        )
        .child(
            text(m.qualified_name())
                .truncate()
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(el().grow(1.0));
    if m.is_changed_file {
        first = first.child(text("changed").font(theme.small(kit)).color(theme.accent));
    }
    first = first.child(
        // The end of a path says more than its start.
        text(place.clone())
            .truncate_head()
            .font(theme.mono_small(kit))
            .color(theme.ink_secondary),
    );
    col()
        .key(match_key(index))
        .role("option")
        .label(format!("{}, {place}", m.qualified_name()))
        .checked(chosen)
        .w_full()
        .px(8.0)
        .py(6.0)
        .gap(2.0)
        .radius(5.0)
        .fill(if chosen { theme.selected_bg } else { theme.bg })
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState, tx: &mut Tx| {
            if let Some(picker) = &mut st.def_picker {
                picker.selected = index;
            }
            st.confirm_def_picker(Some(tx));
        })
        .child(first)
        .children(m.signature.as_ref().map(|signature| {
            text(signature.clone())
                .truncate()
                .font(theme.mono_small(kit))
                .color(theme.muted)
        }))
}
