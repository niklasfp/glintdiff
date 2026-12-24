//! How the tooltips of the window look, and when one may come up.
//!
//! Rune draws them, on macOS too: the system's own can stand far from the row it is for, and
//! nothing of ours can say where. Rune puts one just below its element, above it where there is
//! no room, and takes it away on a scroll, a press or a key and when its element goes. What is
//! left to do here is that none comes up for something that slid under a mouse that stands
//! still: only the mouse asks for one.

use crate::AppState;
use crate::theme::GuiTheme;
use rune::HelpLook;
use rune_kit::Kit;
use std::borrow::Cow;
use std::time::Instant;

/// How long the mouse rests before a tooltip comes up, in seconds.
const DELAY: f64 = 0.5;
/// What a frame may be late by.
const LATE: f64 = 0.05;
/// Longer than anybody waits.
const NEVER: f64 = 1e9;
/// A longer text goes on in the next line.
const WIDEST: f32 = 480.0;
/// How far a tooltip stays from the edges of the window.
const MARGIN: f32 = 6.0;
/// Between the text and the edge of the tooltip, on both sides.
const PADDING: f32 = 7.0;

/// The most characters that stay together: as many as a line has room for at every size of the
/// text.
const TOGETHER: usize = 40;
/// Where a line may end, without a sign of it.
pub(crate) const MAY_END: char = '\u{200b}';

/// `text` with places for a line to end: a path, an address or the name of a branch has none of
/// its own, and would run out of the window. For the tooltip of any text the app did not write.
pub(crate) fn wrappable(text: &str) -> Cow<'_, str> {
    let longest = text.split_whitespace().map(|word| word.chars().count());
    if longest.max().unwrap_or(0) <= TOGETHER {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    let mut together = 0;
    for c in text.chars() {
        out.push(c);
        together += 1;
        if c.is_whitespace() {
            together = 0;
        } else if c == '/' || together == TOGETHER {
            out.push(MAY_END);
            together = 0;
        }
    }
    Cow::Owned(out)
}

/// What the mouse has asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Asked {
    /// Nothing since the last tooltip had its time.
    #[default]
    Nothing,
    /// It moved, last in the frame of this time.
    At(f64),
    /// This frame is the one its tooltip comes up in.
    Now,
}

#[derive(Default)]
pub struct Tooltips {
    moved: bool,
    asked: Asked,
}

impl Tooltips {
    pub(crate) fn mouse_moved(&mut self) {
        self.moved = true;
    }

    /// Called once a frame. Whether the window has to be drawn again for it.
    pub(crate) fn poll(&mut self, now: f64) -> bool {
        let before = self.asked;
        self.asked = match before {
            _ if std::mem::take(&mut self.moved) => Asked::At(now),
            Asked::At(at) if now >= at + DELAY + LATE => Asked::Now,
            Asked::At(at) => Asked::At(at),
            Asked::Now | Asked::Nothing => Asked::Nothing,
        };
        (before == Asked::Nothing) != (self.asked == Asked::Nothing)
    }
}

pub(crate) fn look(s: &AppState, theme: &GuiTheme, kit: &Kit, window: f32) -> HelpLook {
    let waits = s.tooltips.asked == Asked::Nothing
        // One thing at a time says what is under the mouse.
        || s.link_card.previews.is_showing(Instant::now())
        || s.split_note_shows();
    let room = window - 2.0 * (MARGIN + PADDING);
    HelpLook::system(true)
        // The one its text is the easiest to read on.
        .fill(if theme.dark { theme.bar } else { theme.bg })
        .ink(theme.ink)
        .ring(1.0, theme.border)
        .font(theme.small(kit))
        .padding(PADDING, 4.0)
        .margin(MARGIN)
        .max_width(Some(room.clamp(1.0, WIDEST * theme.fonts.interface_scale)))
        .delay(if waits { NEVER } else { DELAY })
}
