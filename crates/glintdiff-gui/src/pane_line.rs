//! The line between two panes that is dragged to resize them: one drawing and one set of
//! gestures for the panes of a review, the Outline below the lists, the message of a commit
//! beside its diff, and Home.
//!
//! The line has a strip of its own in the layout, wider than what is drawn of it, so the
//! pointer finds it and it never lies over a scroll bar beside it. It is drawn in the accent
//! colour while the pointer is on it and as long as it is dragged. A double press puts the
//! size back. From the keyboard `⌥←` / `⌥→` (`Alt`) move the line beside the pane that has the
//! keyboard, and `⌥↑` / `⌥↓` the one above the Outline ([`AppState::step_pane_line`]).

use glintdiff_core::focus::FocusPane;
use rune::{Cursor, Drag, El, Key, KeyEvent, Orientation, Phase, Tx, col, el};

use crate::commits_ui::{COMMIT_WIDTH, MAX_COMMIT_WIDTH, MIN_COMMIT_WIDTH};
use crate::frame_ui::{MIN_MAIN_WIDTH, SPLITTER_WIDTH, WindowTab};
use crate::home_ui::HomePlace;
use crate::theme::GuiTheme;
use crate::{
    AppState, DEFAULT_INSPECTOR_WIDTH, DEFAULT_NAV_WIDTH, MAX_INSPECTOR_WIDTH, MAX_NAV_WIDTH,
    MIN_INSPECTOR_WIDTH, MIN_NAV_WIDTH,
};

/// How far the pointer goes before a press on a line is a drag: a hand is never quite still.
const DRAG_STARTS: f32 = 2.0;

/// How far a key moves a line.
const KEY_STEP: f32 = 24.0;
/// The line as it is drawn, at rest and while it is pointed at or dragged.
const LINE: f32 = 1.0;
const LINE_LIT: f32 = 3.0;
/// The grip in its middle.
const GRIP: [f32; 2] = [3.0, 36.0];

/// The keys that move a line, as this platform writes them.
pub const PANE_LINE_KEYS: &str = if cfg!(target_os = "macos") {
    "⌥← / ⌥→"
} else {
    "Alt+← / Alt+→"
};
pub const OUTLINE_LINE_KEYS: &str = if cfg!(target_os = "macos") {
    "⌥↑ / ⌥↓"
} else {
    "Alt+↑ / Alt+↓"
};

/// The line beside a pane, which it resizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneLine {
    /// Right of the list on the left.
    List,
    /// Left of the side panel, or of the form in its place.
    Panel,
    /// Left of the message of a commit, beside its diff.
    Commit,
    /// Left of the details on Home.
    HomeDetails,
    /// Between the list and the Outline. It lies across the pane and changes a height.
    Outline,
}

/// What the window remembers of its lines.
#[derive(Default)]
pub struct PaneLines {
    /// The one under the pointer, or being dragged.
    pub(crate) lit: Option<PaneLine>,
    /// One is being dragged: its pane has no size to keep yet.
    pub(crate) held: bool,
    /// What the reader had given the pane of the held line before it was pressed.
    before: Option<f32>,
    /// The held line was moved, and not only pressed.
    moved: bool,
    /// The pane on the right had this width without the list beside it, before it was narrowed
    /// until the list came out: it can have it back.
    without_list: Option<(PaneLine, f32)>,
    /// How wide the details on Home are, once the reader has said so.
    home_details: Option<f32>,
}

impl PaneLine {
    pub const ALL: [Self; 5] = [
        Self::List,
        Self::Panel,
        Self::Commit,
        Self::HomeDetails,
        Self::Outline,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::List => "nav-splitter",
            Self::Panel => "inspector-splitter",
            Self::Commit => "commit-splitter",
            Self::HomeDetails => "home-splitter",
            Self::Outline => "outline-splitter",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::List => "Width of the list",
            Self::Panel => "Width of the side panel",
            Self::Commit => "Width of the message",
            Self::HomeDetails => "Width of the details",
            Self::Outline => "Height of the outline",
        }
    }

    fn keys(self) -> &'static str {
        match self {
            Self::Outline => OUTLINE_LINE_KEYS,
            _ => PANE_LINE_KEYS,
        }
    }

    /// What its pane gains when the line goes one point to the right, or down.
    fn direction(self) -> f32 {
        match self {
            Self::List => 1.0,
            Self::Panel | Self::Commit | Self::HomeDetails | Self::Outline => -1.0,
        }
    }
}

impl AppState {
    /// The width of the pane beside `line`, or the height of the Outline below it, as it shows
    /// or would show.
    pub fn pane_line_width(&self, line: PaneLine) -> f32 {
        match line {
            PaneLine::List => self.list_width(),
            PaneLine::Panel => self.panel_width(),
            PaneLine::Commit => self.panes().panel.unwrap_or(COMMIT_WIDTH),
            PaneLine::HomeDetails => {
                let (least, most) = self.home.details_range();
                let wanted = self.pane_lines.home_details;
                wanted
                    .unwrap_or_else(|| self.home.details_width())
                    .clamp(least, most)
            }
            PaneLine::Outline => self.outline_height().unwrap_or(0.0),
        }
    }

    /// The least and the most the pane beside `line` can have, so that what is on the other
    /// side of it keeps its room: past that a pane would fold away under the pointer. The list
    /// gives way to the pane on the right, down to its least width, as it does when that opens.
    fn pane_line_range(&self, line: PaneLine) -> (f32, f32) {
        let (least, widest) = match line {
            PaneLine::List => (MIN_NAV_WIDTH, MAX_NAV_WIDTH),
            PaneLine::Panel => (MIN_INSPECTOR_WIDTH, MAX_INSPECTOR_WIDTH),
            PaneLine::Commit => (MIN_COMMIT_WIDTH, MAX_COMMIT_WIDTH),
            PaneLine::HomeDetails => return self.home.details_range(),
            PaneLine::Outline => return self.outline_range().unwrap_or_default(),
        };
        let spare = self
            .main_pane_width()
            .map_or(f32::INFINITY, |width| width - MIN_MAIN_WIDTH);
        let spare = match line {
            PaneLine::Panel | PaneLine::Commit => {
                let list = self.panes().list;
                spare + list.map_or(0.0, |width| (width - MIN_NAV_WIDTH).max(0.0))
            }
            _ => spare,
        };
        let most = self.pane_line_width(line) + spare.max(0.0);
        let had = self.pane_lines.without_list.filter(|(of, _)| *of == line);
        let most = had.map_or(most, |(_, width)| most.max(width));
        let most = most.min(widest).max(least);
        (least, most)
    }

    /// Gives the pane beside `line` the width it can have that is nearest to `width`. When that
    /// is the width it shows, nothing is stored: a narrow window can have taken some of what the
    /// reader gave it, and that is there again in a wider one.
    pub fn set_pane_line(&mut self, line: PaneLine, width: f32) {
        let beside_list = matches!(line, PaneLine::Panel | PaneLine::Commit);
        // A pane that is back at the width at which the list went away has more room again.
        for _ in 0..2 {
            let (least, most) = self.pane_line_range(line);
            let to = width.clamp(least, most);
            let (before, had_list) = (self.pane_line_width(line), self.list_shown());
            if to == before {
                return;
            }
            self.store_pane_line(line, Some(to));
            match (had_list, self.list_shown()) {
                (false, true) if beside_list => {
                    self.pane_lines.without_list = Some((line, before));
                }
                (true, false) if beside_list => self.pane_lines.without_list = None,
                _ => return,
            }
        }
    }

    /// What the reader gave the pane beside `line`; `None` where it is as it starts.
    fn stored_pane_line(&self, line: PaneLine) -> Option<f32> {
        match line {
            PaneLine::List => Some(self.nav_width),
            PaneLine::Panel => Some(self.inspector_width),
            PaneLine::Commit => self.frame.commit_width,
            PaneLine::HomeDetails => self.pane_lines.home_details,
            PaneLine::Outline => self.outline.height,
        }
    }

    fn store_pane_line(&mut self, line: PaneLine, width: Option<f32>) {
        match line {
            PaneLine::List => self.nav_width = width.unwrap_or(DEFAULT_NAV_WIDTH),
            PaneLine::Panel => self.inspector_width = width.unwrap_or(DEFAULT_INSPECTOR_WIDTH),
            PaneLine::Commit => self.frame.commit_width = width,
            PaneLine::HomeDetails => self.pane_lines.home_details = width,
            PaneLine::Outline => self.set_outline_height(width),
        }
    }

    /// A double press: the width the pane starts with.
    pub fn reset_pane_line(&mut self, line: PaneLine) {
        self.store_pane_line(line, None);
    }

    /// The palette's "Reset Pane Sizes".
    pub(crate) fn reset_pane_lines(&mut self) {
        for line in PaneLine::ALL {
            self.reset_pane_line(line);
        }
        self.status_message = Some("The panes have the sizes they start with.".to_string());
    }

    /// Moves `line` by `steps` steps, to the right or down for a positive number.
    fn move_pane_line(&mut self, line: PaneLine, steps: f32) {
        // From the width it has, which a narrow window can have taken some of.
        let width = self.pane_line_width(line) + line.direction() * steps * KEY_STEP;
        self.set_pane_line(line, width);
    }

    /// The line the keys move: the one beside the pane that has the keyboard. The main pane
    /// has two, and the one of the list goes first.
    pub fn keyboard_pane_line(&self) -> Option<PaneLine> {
        if self.settings.open {
            return None;
        }
        if self.shows_home() {
            let beside = self.home_place() == HomePlace::Queue && !self.home.narrow();
            return beside.then_some(PaneLine::HomeDetails);
        }
        let shown = self.panes();
        let panel = shown.panel.map(|_| match self.tab() {
            WindowTab::History => PaneLine::Commit,
            _ => PaneLine::Panel,
        });
        let list = shown.list.map(|_| PaneLine::List);
        match self.focused_pane() {
            FocusPane::Inspector => panel,
            FocusPane::Files => list,
            FocusPane::Diff => list.or(panel),
        }
    }

    /// `⌥←` and `⌥→`: the line beside the pane that has the keyboard goes to the left or to
    /// the right. `⌥↑` and `⌥↓`: the line above the Outline goes up or down. Returns whether the
    /// key was one of them.
    pub(crate) fn step_pane_line(&mut self, e: &KeyEvent) -> bool {
        let (steps, across) = match e.key {
            Key::Left => (-1.0, false),
            Key::Right => (1.0, false),
            Key::Up => (-1.0, true),
            Key::Down => (1.0, true),
            _ => return false,
        };
        if !e.mods.alt || e.mods.cmd || e.mods.ctrl || e.mods.shift {
            return false;
        }
        let line = if across {
            let shows = !self.settings.open && !self.shows_home();
            (shows && self.outline_height().is_some()).then_some(PaneLine::Outline)
        } else {
            self.keyboard_pane_line()
        };
        match line {
            Some(line) => self.move_pane_line(line, steps),
            None => {
                self.status_message = Some("There is no line between panes to move.".to_string());
            }
        }
        true
    }
}

fn line_key(s: &mut AppState, line: PaneLine, e: &KeyEvent, tx: &mut Tx) -> bool {
    let plain = !(e.mods.alt || e.mods.cmd || e.mods.ctrl);
    match e.key {
        // The line above the Outline is in a pane, which would take them.
        Key::Up | Key::Down if plain && line == PaneLine::Outline => {
            s.move_pane_line(line, if e.key == Key::Up { -1.0 } else { 1.0 });
            true
        }
        // Its own arrows go to `on_step`.
        Key::Left | Key::Right | Key::Up | Key::Down if plain => false,
        _ => crate::handle_key(s, e, tx),
    }
}

/// `line`, as an element between its two panes.
pub(crate) fn render(s: &AppState, line: PaneLine, theme: &GuiTheme) -> El {
    let lit = s.pane_lines.lit == Some(line);
    let (color, width) = match lit {
        true => (theme.accent, LINE_LIT),
        false => (theme.pane_line, LINE),
    };
    let across = line == PaneLine::Outline;
    let (least, most) = s.pane_line_range(line);
    let over = |content: El| {
        col()
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .child(content)
    };
    let mut strip = el()
        .key(line.key())
        .role("separator")
        .orientation(match across {
            true => Orientation::Horizontal,
            false => Orientation::Vertical,
        })
        .label(line.label())
        .description(format!("Drag, or {} · double press resets", line.keys()))
        .range_value(
            f64::from(s.pane_line_width(line)),
            f64::from(least),
            f64::from(most),
        )
        .range_step(f64::from(KEY_STEP))
        .focusable(true)
        .keyboard_focus_only()
        .focus_ring(1.0, 0.0, theme.border_focus)
        .on_key(move |s: &mut AppState, e: &KeyEvent, tx: &mut Tx| line_key(s, line, e, tx))
        .on_step(move |st: &mut AppState, steps, _tx: &mut Tx| {
            // One more is the arrow to the right, and the one up.
            let steps = if across { -steps } else { steps };
            st.move_pane_line(line, steps as f32);
        })
        .fill(theme.bg)
        .cursor(match across {
            true => Cursor::ResizeRow,
            false => Cursor::ResizeColumn,
        })
        .on_drag(move |st: &mut AppState, d: &mut Drag, tx: &mut Tx| {
            // A pane is as wide as it was dragged at once: one that trails the pointer is not
            // where the line is.
            tx.instant();
            st.pane_lines.held = !matches!(d.phase, Phase::Up) && !d.cancelled();
            match d.phase {
                Phase::Down => {
                    d.data = st.pane_line_width(line);
                    st.pane_lines.before = st.stored_pane_line(line);
                    st.pane_lines.moved = false;
                }
                Phase::Move | Phase::Up if d.cancelled() => {
                    st.store_pane_line(line, st.pane_lines.before);
                }
                Phase::Move | Phase::Up => {
                    let by = if across { d.dy } else { d.dx };
                    st.pane_lines.moved |= by.abs() >= DRAG_STARTS;
                    if st.pane_lines.moved {
                        st.set_pane_line(line, d.data + line.direction() * by);
                    }
                }
            }
        })
        .on_double_press(move |st: &mut AppState| st.reset_pane_line(line))
        // A held press keeps the pointer inside, so the line stays lit during a drag.
        .on_hover_change(move |st: &mut AppState, inside: bool, tx: &mut Tx| {
            let lit = inside.then_some(line);
            if inside || st.pane_lines.lit == Some(line) {
                st.pane_lines.lit = lit;
            } else {
                tx.live_only();
            }
        })
        .child(over(match across {
            true => el().h(width).w_full().fill(color),
            false => el().w(width).h_full().fill(color),
        }));
    strip = match across {
        true => strip.h(SPLITTER_WIDTH).w_full(),
        false => strip.w(SPLITTER_WIDTH).h_full(),
    };
    if !lit {
        let [thick, long] = GRIP;
        let grip = match across {
            true => el().size(long, thick),
            false => el().size(thick, long),
        };
        strip = strip.child(over(grip.radius(thick / 2.0).fill(color)));
    }
    strip
}
