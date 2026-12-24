//! The help with a filter of the Review Queue in the terminal: the list of what can be typed
//! next, `Tab` that completes it, and what is wrong with what was typed.
//!
//! What there is to filter by, the completions and the sentences are
//! [`glintdiff_core::review_queue::filters`]'. [`FilterHelp`] keeps only which line is chosen
//! and whether the list shows. The filter line of the queue and the query prompt of a view in
//! Settings each have one, with the same keys. The caret is always at the end of the text.

use std::cell::Cell;

use glintdiff_core::review_queue::filters::{
    Listed, Mistake, NEGATED, PLAIN_WORD, Suggestions, complete, is_being_typed, mistake,
};
use glintdiff_core::review_queue::text::one_line;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::mouse::{Hit, HitMap};
use crate::theme::TuiTheme;
use crate::view::{border_track, render_scrollbar};

/// What an empty line says while it has the keyboard.
pub const TYPING_HINT: &str = "? lists the filters · Tab completes";
/// The keys of the list, under it.
const KEYS: &str = " Tab takes the first · ↑↓ choose · Enter takes it · Esc closes ";
const KEYS_CHOSEN: &str = " Tab or Enter takes it · ↑↓ choose · Esc closes ";
/// How many lines of the list show at most.
const LIST_ROWS: usize = 14;

/// What a line a filter is typed into keeps for its help.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FilterHelp {
    /// The text the rest is about.
    text: String,
    found: Suggestions,
    /// What of the text cannot be read, also while it is still being typed.
    mistake: Option<Mistake>,
    chosen: Option<usize>,
    /// `?` asked for the list where it does not open by itself.
    asked: bool,
    /// `Esc` closed the list: it stays closed until something is typed.
    put_away: bool,
    /// The first line drawn, so that the chosen one is always in view.
    scroll: Cell<usize>,
}

impl FilterHelp {
    /// The line says `text`, in a queue that holds `listed`. Something else than before opens
    /// the list again by itself, with nothing chosen.
    pub fn follow(&mut self, text: &str, listed: &Listed) {
        let found = complete(text, text.len(), listed);
        if self.text != text {
            *self = Self {
                text: text.to_string(),
                ..Self::default()
            };
        } else if self.found != found {
            self.chosen = None;
        }
        self.found = found;
        self.mistake = mistake(text, listed);
    }

    /// The list shows: for a word that is being typed, and anywhere else once it was asked for.
    pub fn is_open(&self) -> bool {
        !self.put_away
            && !self.found.is_empty()
            && (self.asked || !self.found.everything && !self.found.corrects)
    }

    /// Something of the list is chosen, which `Enter` takes.
    pub fn has_chosen(&self) -> bool {
        self.is_open() && self.chosen.is_some()
    }

    /// `?` asks for the list here: where a filter can start, and not twice, so that a word can
    /// still start with it.
    pub fn asks_here(&self) -> bool {
        self.found.everything && !(self.asked && self.is_open())
    }

    pub fn ask(&mut self) {
        self.asked = true;
        self.put_away = false;
    }

    pub fn close(&mut self) {
        self.put_away = true;
        self.chosen = None;
    }

    /// Chooses the line after the chosen one, or before it; before the first is none.
    pub fn step(&mut self, down: bool) {
        let last = self.found.items.len().saturating_sub(1);
        self.chosen = match (self.chosen, down) {
            (None, true) => Some(0),
            (Some(at), true) => Some((at + 1).min(last)),
            (Some(0) | None, false) => None,
            (Some(at), false) => Some(at - 1),
        };
    }

    /// The text with the line `at` written in, or the chosen one.
    pub fn take(&self, at: Option<usize>) -> Option<String> {
        let (text, _) = self.found.accept(&self.text, at.or(self.chosen)?)?;
        Some(text)
    }

    /// `Tab`: the text with what is chosen, the first of what fits, or what is right in the
    /// place of the mistake. `None` where every filter fits, and then the list shows them.
    pub fn complete(&mut self) -> Option<String> {
        if self.is_open() || !self.found.everything && !self.found.corrects {
            let taken = self.take(Some(self.chosen.unwrap_or(0)));
            if taken.is_some() {
                return taken;
            }
        }
        let mistake = self.mistake.as_ref();
        let right = mistake.and_then(|mistake| mistake.corrected(&self.text));
        if right.is_none() {
            self.ask();
        }
        right
    }

    /// What is wrong, once it is said: not while the last term can still become right.
    /// `typing` says that the line has the keyboard.
    pub fn said(&self, typing: bool) -> Option<&Mistake> {
        self.mistake.as_ref().filter(|mistake| {
            !typing
                || self.put_away
                || !is_being_typed(mistake, &self.text, self.text.len(), &self.found)
        })
    }

    /// The last term is not typed to its end, so what is wrong with the text is not said.
    pub fn is_unfinished(&self) -> bool {
        self.mistake.is_some() && self.said(true).is_none()
    }

    /// What is wrong and how to put it right with the keyboard.
    pub fn sentence(&self, typing: bool) -> Option<String> {
        let mistake = self.said(typing)?;
        let sentence = one_line(&mistake.sentence());
        Some(if typing && mistake.instead.is_some() {
            format!("{sentence} Tab writes it.")
        } else {
            sentence
        })
    }

    /// The text as it is typed, with the place of what is wrong marked.
    pub fn spans(&self, typing: bool, t: &TuiTheme) -> Vec<Span<'static>> {
        let typed = Style::default().fg(t.ink).add_modifier(Modifier::BOLD);
        let wrong = typed.fg(t.crit).add_modifier(Modifier::UNDERLINED);
        let marked = self.said(typing).and_then(|mistake| {
            let (start, end) = (mistake.start, mistake.end);
            Some((
                self.text.get(..start)?,
                self.text.get(start..end)?,
                self.text.get(end..)?,
            ))
        });
        match marked {
            Some((before, bad, after)) => vec![
                Span::styled(visible(before), typed),
                Span::styled(visible(bad), wrong),
                Span::styled(visible(after), typed),
            ],
            None => vec![Span::styled(visible(&self.text), typed)],
        }
    }

    /// Draws the list in `room`: at its top, or at its bottom for a line that is under it.
    pub fn render(
        &self,
        t: &TuiTheme,
        hits: Option<&HitMap>,
        frame: &mut Frame<'_>,
        room: Rect,
        at_bottom: bool,
    ) {
        if !self.is_open() || room.height < 3 || room.width < 20 {
            return;
        }
        let items = &self.found.items;
        let keys = match self.chosen {
            Some(_) => KEYS_CHOSEN,
            None => KEYS,
        };
        let notes: &[&str] = if self.found.everything && room.height > 10 {
            &[PLAIN_WORD, NEGATED]
        } else {
            &[]
        };
        let room_for_rows = usize::from(room.height) - 2 - notes.len();
        let shown = items.len().min(LIST_ROWS).min(room_for_rows);
        // What a filter finds stands first, and what is typed for it starts at one column.
        let says_width = items
            .iter()
            .take(40)
            .map(|item| item.says.width())
            .max()
            .unwrap_or_default()
            .min(usize::from(room.width) * 6 / 10);
        let insert_width = items
            .iter()
            .take(40)
            .map(|item| item.insert.width())
            .max()
            .unwrap_or_default();
        let width = (says_width + insert_width + 6)
            .max(keys.width() + 2)
            .max(notes.iter().map(|note| note.width() + 5).max().unwrap_or(0))
            .min(usize::from(room.width));
        let height = u16::try_from(shown + notes.len() + 2).unwrap_or(room.height);
        let area = Rect {
            x: room.x,
            y: if at_bottom {
                room.bottom() - height
            } else {
                room.y
            },
            width: u16::try_from(width).unwrap_or(room.width),
            height,
        };
        let block = Block::default()
            .title(" What can be typed ")
            .title_bottom(Line::styled(keys, Style::default().fg(t.muted)))
            .borders(Borders::ALL)
            .style(t.surface_style())
            .border_style(Style::default().fg(t.border_focus));
        let inner = block.inner(area);
        let list = Rect {
            height: u16::try_from(shown).unwrap_or(inner.height),
            ..inner
        };
        // The scroll moves only as far as it takes to keep the chosen line in view.
        let mut scroll = self.scroll.get().min(items.len() - shown);
        if let Some(chosen) = self.chosen {
            scroll = scroll.min(chosen).max((chosen + 1).saturating_sub(shown));
        } else {
            scroll = 0;
        }
        self.scroll.set(scroll);
        if let Some(hits) = hits {
            hits.add(area, Hit::FilterList);
        }
        let mut lines = Vec::with_capacity(shown + notes.len());
        for (at, item) in items.iter().enumerate().skip(scroll).take(shown) {
            let chosen = self.chosen == Some(at);
            let (mark, style) = match chosen {
                true => ("▸ ", t.cursor_style().add_modifier(Modifier::BOLD)),
                false => ("  ", Style::default()),
            };
            let says = glintdiff_core::review_queue::text::clipped_line(&item.says, says_width);
            let gap = " ".repeat(says_width.saturating_sub(says.width()) + 2);
            let insert = one_line(&item.insert);
            let rest = usize::from(list.width).saturating_sub(says_width + 4 + insert.width());
            lines.push(Line::from(vec![
                Span::styled(format!("{mark}{says}{gap}"), style.fg(t.ink)),
                Span::styled(
                    format!("{insert}{}", " ".repeat(rest)),
                    style.fg(if chosen { t.ink } else { t.muted }),
                ),
            ]));
            if let Some(hits) = hits {
                let y = list.y + u16::try_from(at - scroll).unwrap_or(0);
                hits.add_row(list, y, 1, Hit::FilterSuggestion(at));
            }
        }
        for note in notes {
            lines.push(Line::styled(
                format!("  {note}."),
                Style::default().fg(t.muted),
            ));
        }
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        frame.render_widget(Paragraph::new(lines), inner);
        render_scrollbar(
            frame,
            t,
            border_track(area, list),
            Style::default().fg(t.border_focus),
            items.len(),
            shown,
            scroll,
        );
    }
}

/// `text` with everything a terminal does not draw as a space, so that no other place moves.
fn visible(text: &str) -> String {
    text.chars()
        .map(
            |ch| match one_line(ch.encode_utf8(&mut [0; 4])).is_empty() {
                true => ' ',
                false => ch,
            },
        )
        .collect()
}
