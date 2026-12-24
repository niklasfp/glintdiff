//! Room for the Split layout.
//!
//! Where the pane of the diff is too narrow for two sides, a press on **Split** makes the room: it
//! puts away the least of what stands beside the diff that is enough ([`STEPS`]), and says what.
//! What still has something of the reader's in it stays ([`AppState::panel_is_in_use`]). Where
//! nothing is enough Split is off, and a press says why at the button.

use std::time::Duration;

use glintdiff_core::workspace_view::InspectorTab;
use rune::{Align, El, Side, Tx, col, text};
use rune_kit::Kit;

use crate::AppState;
use crate::changes_ui::split_width;
use crate::finish_ui::SideForm;
use crate::frame_ui::WindowTab;
use crate::theme::GuiTheme;

/// Rune key of the switch's part for Split.
pub(crate) const SPLIT_KEY: &str = "btn-layout-split";
/// Rune key of what a press on it says while it is off.
pub(crate) const SPLIT_NOTE_KEY: &str = "split-note";

/// How long that stays, in seconds.
const NOTE_SECONDS: f64 = 5.0;
const NOTE_WAKE: rune::WakeKey = rune::WakeKey::new(0x676c_696e_7473_706c);

/// What is put away of what stands beside the diff.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PutAway {
    /// The names of the strip, which keeps its icons.
    pub(crate) names: bool,
    pub(crate) panel: bool,
    pub(crate) list: bool,
}

/// In the order they are tried: the list of files is the last to go.
const STEPS: [PutAway; 7] = {
    const fn step(names: bool, panel: bool, list: bool) -> PutAway {
        PutAway { names, panel, list }
    }
    [
        step(true, false, false),
        step(false, true, false),
        step(true, true, false),
        step(false, false, true),
        step(true, false, true),
        step(false, true, true),
        step(true, true, true),
    ]
};

/// What a press on Split does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SplitRoom {
    /// There is room as it is.
    Fits,
    /// There is once this is put away.
    After(PutAway),
    /// There is none.
    None,
}

/// Why Split is off, at the button from the press on.
#[derive(Debug, Default)]
pub(crate) struct SplitNote {
    asked: bool,
    since: Option<f64>,
}

impl SplitNote {
    pub(crate) fn ask(&mut self) {
        *self = Self {
            asked: true,
            since: None,
        };
    }

    /// It goes, as a tooltip does. Whether it was there.
    pub(crate) fn quiet(&mut self) -> bool {
        std::mem::take(self).asked
    }
}

impl AppState {
    pub(crate) fn split_room(&self) -> SplitRoom {
        self.split_room_with(self.panel_is_in_use())
    }

    fn split_room_with(&self, panel_stays: bool) -> SplitRoom {
        if self.split_fits_without(PutAway::default()) {
            return SplitRoom::Fits;
        }
        let there = PutAway {
            names: self.strip_expanded(),
            panel: self.right_pane_wanted() && !panel_stays,
            list: self.nav_open,
        };
        STEPS
            .into_iter()
            .filter(|step| {
                (there.names || !step.names)
                    && (there.panel || !step.panel)
                    && (there.list || !step.list)
            })
            .find(|step| self.split_fits_without(*step))
            .map_or(SplitRoom::None, SplitRoom::After)
    }

    pub(crate) fn split_fits_without(&self, away: PutAway) -> bool {
        let fonts =
            glintdiff_core::font_settings::ResolvedFonts::from_config(&self.effective_fonts());
        self.main_pane_width_without(away)
            .is_none_or(|width| width >= split_width(&fonts))
    }

    /// Whether the panel beside the diff is a form, or holds what is not sent yet: a typed
    /// question, an answer that is being written, a request of the agent.
    fn panel_is_in_use(&self) -> bool {
        self.side_form().is_some()
            || self.panel_tab() == Some(InspectorTab::Assistant)
                && (!self.assistant_input.text.trim().is_empty()
                    || self.assistant_runners.busy_mode().is_some()
                    || self.code_assistant.waiting_permission().is_some())
    }

    /// The panel beside the diff as a sentence names it.
    fn panel_name(&self) -> &'static str {
        match (self.tab(), self.side_form(), self.panel_tab()) {
            (WindowTab::History, ..) => "the commit message",
            (_, Some(SideForm::Finish), _) => "Finish review",
            (_, Some(SideForm::HandOff), _) => "Hand off",
            (.., Some(InspectorTab::Assistant)) => "the assistant",
            (.., Some(tab)) => tab.title(),
            (.., None) => "the panel",
        }
    }

    /// What `away` takes off the screen, in words that start with `fold`, `close` and `hide`.
    /// What does not show now is not named.
    fn put_away_words(&self, away: PutAway, [fold, close, hide]: [&str; 3]) -> String {
        let panes = self.panes();
        let list = match self.tab() {
            WindowTab::History => "the list of commits",
            _ => "the file list",
        };
        let words: Vec<String> = [
            (away.names, format!("{fold} the names on the left")),
            (
                away.panel && panes.panel.is_some(),
                format!("{close} {}", self.panel_name()),
            ),
            (away.list && panes.list.is_some(), format!("{hide} {list}")),
        ]
        .into_iter()
        .filter_map(|(does, words)| does.then_some(words))
        .collect();
        match words.as_slice() {
            [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
            words => words.concat(),
        }
    }

    /// What the tooltip of Split says, which is what a press does.
    pub(crate) fn split_help(&self) -> String {
        match self.split_room() {
            SplitRoom::Fits => "Split (s)".to_string(),
            SplitRoom::After(away) => {
                let words = self.put_away_words(away, ["folds", "closes", "hides"]);
                format!("Split (s): {words} to make room")
            }
            SplitRoom::None => self.no_room_for_split(),
        }
    }

    fn no_room_for_split(&self) -> String {
        if self.split_room_with(false) == SplitRoom::None {
            "The window is too narrow for Split.".to_string()
        } else {
            format!(
                "Split has no room beside {}. Close it or widen the window.",
                self.panel_name()
            )
        }
    }

    /// Puts away what Split needs the room of. Whether there is room then.
    pub(crate) fn make_room_for_split(&mut self) -> bool {
        let away = match self.split_room() {
            SplitRoom::Fits => return true,
            SplitRoom::After(away) => away,
            SplitRoom::None => {
                self.status_message = Some(self.no_room_for_split());
                self.changes.split_note.ask();
                return false;
            }
        };
        let words = self.put_away_words(away, ["folded", "closed", "hid"]);
        let had = self.focused_pane();
        if away.names {
            self.show_names(false);
        }
        if away.panel {
            match self.tab() {
                WindowTab::History => self.history.message_open = false,
                _ => self.inspector_open = false,
            }
        }
        if away.list {
            self.nav_open = false;
            self.frame.list_brought_out = false;
        }
        self.settle_focus();
        if self.focus != had {
            self.keyboard_to(self.focus);
        }
        let mut said = words;
        if let Some(first) = said.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        self.status_message = Some(format!("{said} to make room for Split."));
        true
    }

    /// The reason at the button goes after a while, and once it is none any more.
    pub(crate) fn poll_split_note(&mut self, now: f64, tx: &mut Tx) -> bool {
        // Before the first frame nobody knows how wide the window is.
        if !self.changes.split_note.asked || self.main_pane_width().is_none() {
            return false;
        }
        let since = *self.changes.split_note.since.get_or_insert(now);
        let left = since + NOTE_SECONDS - now;
        if left <= 0.0 || self.split_room() != SplitRoom::None {
            tx.cancel_wake(NOTE_WAKE);
            return self.changes.split_note.quiet();
        }
        tx.wake_after_key(NOTE_WAKE, Duration::from_secs_f64(left));
        false
    }

    pub(crate) fn split_note_shows(&self) -> bool {
        self.changes.split_note.asked && !self.covers_review() && !self.dialog_open()
    }
}

/// Why Split is off, just below the button. It takes no pointer.
pub(crate) fn mount_note(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    if !s.split_note_shows() {
        return;
    }
    let why = s.no_room_for_split();
    overlays.push(
        col()
            .key(SPLIT_NOTE_KEY)
            .px(8.0)
            .py(5.0)
            .max_w(320.0 * theme.fonts.interface_scale)
            .radius(5.0)
            .fill(theme.bar)
            .border(1.0, theme.border)
            .shadow(2.0, 8.0, theme.scrim)
            .role("tooltip")
            .label(why.clone())
            .child(text(why).wrap().font(theme.small(kit)).color(theme.ink))
            .anchored_fit(SPLIT_KEY, Side::Bottom, Align::Center, 6.0),
    );
}
