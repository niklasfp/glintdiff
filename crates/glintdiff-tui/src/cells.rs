//! Text in rows, measured as it is drawn. `ratatui` draws what a reader takes for one character
//! (a grapheme cluster) as one piece, gives some of them more cells than their characters add up
//! to, skips those that take none, and leaves away what does not fit in its row. So text whose
//! end must not be lost is split here, by the same pieces and the same widths.

use ratatui::buffer::CellWidth;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

/// What is drawn as one piece.
pub(crate) struct Piece {
    pub text: String,
    /// Where it is in the text it is of.
    pub at: std::ops::Range<usize>,
    pub cells: usize,
}

/// The pieces of `text`, none of them wider than `room` cells, unless that is less than any
/// character can need. What would not be drawn at all, a mark with nothing to stand on or a
/// piece wider than the room, is written as the codes of its characters.
pub(crate) fn pieces(text: &str, room: usize) -> Vec<Piece> {
    let span = Span::raw(text);
    let mut pieces = Vec::new();
    let mut done = 0;
    for piece in span.styled_graphemes(Style::default()) {
        // Where the piece is, from where its text is: what is passed over is not drawn.
        let at = piece.symbol.as_ptr() as usize - text.as_ptr() as usize;
        write_out(&mut pieces, text, done..at);
        done = at + piece.symbol.len();
        match usize::from(piece.symbol.cell_width()) {
            cells if cells == 0 || cells > room.max(2) => write_out(&mut pieces, text, at..done),
            cells => pieces.push(Piece {
                text: piece.symbol.to_string(),
                at: at..done,
                cells,
            }),
        }
    }
    write_out(&mut pieces, text, done..text.len());
    pieces
}

fn write_out(pieces: &mut Vec<Piece>, text: &str, at: std::ops::Range<usize>) {
    for (offset, ch) in text[at.clone()].char_indices() {
        let from = at.start + offset;
        let code = format!("<U+{:04X}>", u32::from(ch));
        pieces.extend(code.chars().map(|letter| Piece {
            text: letter.to_string(),
            at: from..from + ch.len_utf8(),
            cells: 1,
        }));
    }
}

/// How many cells `text` takes.
pub(crate) fn width(text: &str) -> usize {
    pieces(text, usize::MAX).iter().map(|p| p.cells).sum()
}

/// How many cells `line` takes.
pub(crate) fn line_width(line: &Line<'_>) -> usize {
    line.spans.iter().map(|span| width(&span.content)).sum()
}

/// `pieces` with a style each, in as many rows of at most `room` cells as it takes, and how
/// many cells each row takes. There is always a row.
pub(crate) fn rows(
    pieces: impl IntoIterator<Item = (Piece, Style)>,
    room: usize,
) -> Vec<(Vec<Span<'static>>, usize)> {
    let mut rows: Vec<(Vec<Span<'static>>, usize)> = vec![(Vec::new(), 0)];
    for (piece, style) in pieces {
        if rows
            .last()
            .is_some_and(|(_, used)| used + piece.cells > room)
        {
            rows.push((Vec::new(), 0));
        }
        let Some((spans, used)) = rows.last_mut() else {
            continue;
        };
        *used += piece.cells;
        match spans.last_mut() {
            Some(last) if last.style == style => last.content.to_mut().push_str(&piece.text),
            _ => spans.push(Span::styled(piece.text, style)),
        }
    }
    rows
}

/// `text` in rows of at most `width` cells, broken between words, and within one that is wider
/// than a row. Only the space at a break is left away.
pub(crate) fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut rows = Vec::new();
    // The row being filled, and how much of it is up to and with its last space.
    let (mut row, mut used) = (String::new(), 0);
    let mut last_space: Option<(usize, usize)> = None;
    for piece in pieces(text.trim(), width) {
        let is_space = piece.text == " ";
        if used + piece.cells > width {
            match last_space.take() {
                _ if is_space => {
                    rows.push(std::mem::take(&mut row));
                    used = 0;
                    continue;
                }
                Some((bytes, cells)) => {
                    let rest = row.split_off(bytes);
                    row.pop();
                    rows.push(std::mem::replace(&mut row, rest));
                    used -= cells;
                    // What is left of the word can still leave too little room for this one.
                    if used + piece.cells > width {
                        rows.push(std::mem::take(&mut row));
                        used = 0;
                    }
                }
                None => {
                    rows.push(std::mem::take(&mut row));
                    used = 0;
                }
            }
        }
        row.push_str(&piece.text);
        used += piece.cells;
        if is_space {
            last_space = Some((row.len(), used));
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

/// Cuts `text` to `max` cells with an ellipsis.
pub(crate) fn clip(text: &str, max: usize) -> String {
    if width(text) <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for piece in pieces(text, max) {
        if used + piece.cells + 1 > max {
            break;
        }
        out.push_str(&piece.text);
        used += piece.cells;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_are_measured_as_they_are_drawn() {
        for (text, cells) in [
            ("abc", 3),
            ("\u{26A0}\u{FE0F}", 2),
            ("\u{1F469}\u{200D}\u{1F4BB}", 2),
            ("e\u{301}", 1),
            ("\u{301}", "<U+0301>".len()),
            ("a\tb", "a<U+0009>b".len()),
        ] {
            assert_eq!(width(text), cells, "{text:?}");
            let all: usize = pieces(text, 80).iter().map(|piece| piece.cells).sum();
            assert_eq!(all, cells, "{text:?}");
        }
        // However many it is given: as many as it is drawn with.
        let text = "\u{FF8A}\u{FF9E}";
        assert_eq!(width(text), usize::from(text.cell_width()));
    }

    #[test]
    fn words_are_broken_only_where_they_do_not_fit() {
        assert_eq!(wrap_words("one two three", 8), ["one two", "three"]);
        assert_eq!(wrap_words("one two  three", 10), ["one two ", "three"]);
        assert_eq!(wrap_words("eightlet ters", 8), ["eightlet", "ters"]);
        assert_eq!(
            wrap_words("to abcdefghijklmnop.", 8),
            ["to", "abcdefgh", "ijklmnop", "."]
        );
        assert_eq!(wrap_words("a  b", 8), ["a  b"]);
        assert!(wrap_words(" ", 8).is_empty());
        let text = "\u{FF8A}\u{FF9E} \u{26A0}\u{FE0F}x \u{65E5}\u{672C} ".repeat(20);
        let rows = wrap_words(&text, 9);
        assert!(rows.iter().all(|row| width(row) <= 9), "{rows:?}");
        let joined = rows.concat().replace(' ', "");
        assert_eq!(joined, text.replace(' ', ""));
    }

    #[test]
    fn a_wide_character_after_a_break_has_a_row_that_holds_it() {
        let wide = format!("\u{FF8A}{}", "\u{FF9E}".repeat(5));
        let text = format!("Runs in the folder a {wide}{wide}{wide}{wide}");
        for room in width(&wide)..40 {
            let rows = wrap_words(&text, room);
            assert!(rows.iter().all(|row| width(row) <= room), "{room} {rows:?}");
            assert_eq!(rows.concat().replace(' ', ""), text.replace(' ', ""));
        }
    }

    #[test]
    fn a_cut_text_fits() {
        assert_eq!(clip("short", 10), "short");
        assert_eq!(clip("a long sentence", 8), "a long …");
        let text = "\u{FF8A}\u{FF9E}".repeat(9);
        assert!((8..=10).contains(&width(&clip(&text, 10))));
    }
}
