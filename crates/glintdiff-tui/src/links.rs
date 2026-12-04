//! Issue and pull request links in the terminal.
//!
//! A reference is drawn underlined in the link colour and registered with its URL while the
//! frame is built. Once the frame is complete, every underlined run of cells whose text is a
//! registered link becomes a [`Hyperlink`]. The runtime then rewrites those cells inside an
//! OSC 8 hyperlink sequence, after the frame, never through the cell buffer (an escape
//! sequence in a cell would break ratatui's width accounting).
//!
//! Matching on the finished frame keeps this independent of layout: a reference that was
//! wrapped or covered by an overlay no longer reads as its registered text, so it is simply
//! not a hyperlink.
//!
//! Markdown a host sent (a pull request description) has links of its own, whose text is
//! whatever its author wrote. Those are never registered by their text, which could then
//! claim the cells of a real key elsewhere in the frame: the renderer marks its area as
//! foreign and places each link on the cells it drew it on ([`LinkState::place`]).
//!
//! A key cut short at the edge of its area could read as another, shorter key that is linked
//! elsewhere in the same frame (`#1234` cut to `#12`). Rows that the terminal clips rather
//! than wraps therefore go through [`unlink_clipped`], which takes the underline off a link
//! that does not fit, and text cut by hand is cut on a word boundary.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{self, Write};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ratatui::backend::Backend;
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::state::AppModel;
use crate::theme::TuiTheme;

/// One run of cells on a row that is a hyperlink.
#[derive(Clone, Debug, PartialEq)]
pub struct Hyperlink {
    pub x: u16,
    pub y: u16,
    pub url: String,
    /// The cells as drawn, so they can be written again inside the hyperlink sequence.
    pub cells: Vec<Cell>,
}

impl Hyperlink {
    /// The link text as it reads on screen.
    pub fn text(&self) -> String {
        self.cells.iter().map(Cell::symbol).collect()
    }
}

/// Cells that were a hyperlink in the previous frame and are not one now: they are written
/// again plainly so the terminal forgets the link.
#[derive(Clone, Debug, PartialEq)]
pub struct StaleCells {
    pub x: u16,
    pub y: u16,
    pub cells: Vec<Cell>,
}

/// Link state of the TUI: what the current frame links, and what the terminal was last told.
#[derive(Debug, Default)]
pub struct LinkState {
    /// Whether the terminal is sent OSC 8 hyperlinks at all.
    pub enabled: bool,
    /// Link text and URL, registered by the renderers of the frame being built.
    registered: RefCell<BTreeMap<String, String>>,
    /// Areas of the frame whose underlined text belongs to someone else (the links of a
    /// Markdown preview have their own targets): nothing in them becomes a hyperlink by its
    /// text.
    foreign: RefCell<Vec<Rect>>,
    /// Links placed on the cells they were drawn on, by the renderers of the frame being
    /// built.
    placed: RefCell<Vec<PlacedLink>>,
    /// Hyperlinks of the frame just rendered.
    pub frame: Vec<Hyperlink>,
    /// Hyperlinks the terminal currently shows.
    pub drawn: Vec<Hyperlink>,
    /// Cells of `drawn` that the current frame no longer links.
    pub stale: Vec<StaleCells>,
    /// Terminal size the links were last written at; a resize clears the screen.
    pub drawn_on: Option<(u16, u16)>,
}

/// A link a renderer drew at a known place: `text`, underlined, starting at (`x`, `y`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlacedLink {
    pub x: u16,
    pub y: u16,
    pub text: String,
    pub url: String,
}

impl LinkState {
    /// Forgets the registered links; called before a frame is built.
    pub fn begin_frame(&self) {
        self.registered.borrow_mut().clear();
        self.foreign.borrow_mut().clear();
        self.placed.borrow_mut().clear();
    }

    /// Makes the cells starting at (`x`, `y`) a link to `url`, provided the finished frame
    /// still shows `text` there, underlined. For link text that is not a key: it links only
    /// where it was drawn, whatever else in the frame reads the same.
    pub fn place(&self, x: u16, y: u16, text: &str, url: &str) {
        if !text.is_empty() && is_safe_url(url) {
            self.placed.borrow_mut().push(PlacedLink {
                x,
                y,
                text: text.to_string(),
                url: url.to_string(),
            });
        }
    }

    /// Marks `area` as showing underlined text that is not an issue link, so a word in it
    /// that happens to read like a registered key is left alone.
    pub fn mark_foreign(&self, area: Rect) {
        self.foreign.borrow_mut().push(area);
    }

    /// Registers `text` as a link to `url` for this frame.
    pub fn register(&self, text: &str, url: &str) {
        if !text.is_empty() && is_safe_url(url) {
            self.registered
                .borrow_mut()
                .insert(text.to_string(), url.to_string());
        }
    }

    /// Reads the finished frame: finds its hyperlinks, and the cells of the links the
    /// terminal still shows that are gone now.
    pub fn end_frame(&mut self, buffer: &Buffer) {
        self.frame = collect_hyperlinks(
            buffer,
            &self.registered.borrow(),
            &self.foreign.borrow(),
            &self.placed.borrow(),
        );
        self.stale = self
            .drawn
            .iter()
            .filter(|old| !self.frame.contains(old))
            .flat_map(|old| unchanged_runs(old, buffer))
            .collect();
    }

    /// The terminal was cleared (resize, return from the editor): it shows no links any more.
    pub fn forget_drawn(&mut self) {
        self.drawn.clear();
        self.stale.clear();
    }
}

/// The cells of a link the terminal still shows that read exactly as they did when the link
/// was written. Only those still carry it: a cell whose content changed was already written
/// again by the frame, without a link. Writing a changed cell here could also land on
/// something that is not a cell at all, such as an image drawn where an overlay was.
fn unchanged_runs(old: &Hyperlink, buffer: &Buffer) -> Vec<StaleCells> {
    let mut runs = Vec::new();
    let mut current: Option<StaleCells> = None;
    for (i, was) in old.cells.iter().enumerate() {
        let x = old.x.checked_add(i as u16);
        let now = x.and_then(|x| buffer.cell((x, old.y)));
        match (x, now) {
            (Some(x), Some(now)) if now == was => match &mut current {
                Some(run) => run.cells.push(now.clone()),
                None => {
                    current = Some(StaleCells {
                        x,
                        y: old.y,
                        cells: vec![now.clone()],
                    });
                }
            },
            _ => runs.extend(current.take()),
        }
    }
    runs.extend(current);
    runs
}

/// Takes the underline off every link of `line` that does not fit in `width` columns. For a
/// row the terminal clips at its edge instead of wrapping: a key cut short there must not
/// read as another key.
pub fn unlink_clipped(mut line: Line<'_>, width: u16) -> Line<'_> {
    let mut used = 0usize;
    for span in &mut line.spans {
        used += span.width();
        if used > usize::from(width) && span.style.add_modifier.contains(Modifier::UNDERLINED) {
            span.style = span.style.remove_modifier(Modifier::UNDERLINED);
        }
    }
    line
}

/// The style of link text: the link colour, underlined. Underline alone marks a link where
/// colours are off.
pub fn link_style(t: &TuiTheme, base: Style) -> Style {
    base.fg(t.info).add_modifier(Modifier::UNDERLINED)
}

/// A span that is a link to `url`, registered for this frame.
pub fn link_span(
    model: &AppModel,
    text: impl Into<String>,
    url: &str,
    base: Style,
) -> Span<'static> {
    let text = text.into();
    if is_safe_url(url) {
        model.links.register(&text, url);
        Span::styled(text, link_style(&model.tui_theme, base))
    } else {
        Span::styled(text, base)
    }
}

/// A reference key as a link when it has a URL, as plain text when it has none.
pub fn key_span(model: &AppModel, key: &str, url: Option<&str>, base: Style) -> Span<'static> {
    match url {
        Some(url) => link_span(model, key, url, base),
        None => Span::styled(key.to_string(), base),
    }
}

/// `text` as spans in which every issue reference is a link.
pub fn linked_spans(model: &AppModel, text: &str, base: Style) -> Vec<Span<'static>> {
    model
        .external
        .links
        .segments(text)
        .into_iter()
        .map(|segment| match segment.url {
            Some(url) => link_span(model, segment.text, &url, base),
            None => Span::styled(segment.text.to_string(), base),
        })
        .collect()
}

/// Finds the hyperlinks of a finished frame: every `placed` link whose cells still show it,
/// and every run of underlined cells on one row whose whole text is a registered link. Cells
/// inside a `foreign` area are never part of a registered one.
pub fn collect_hyperlinks(
    buffer: &Buffer,
    registered: &BTreeMap<String, String>,
    foreign: &[Rect],
    placed: &[PlacedLink],
) -> Vec<Hyperlink> {
    let mut out: Vec<Hyperlink> = placed
        .iter()
        .filter_map(|link| placed_hyperlink(buffer, link))
        .collect();
    if registered.is_empty() {
        return out;
    }
    let area = buffer.area;
    let is_link_cell = |x: u16, y: u16| {
        buffer[(x, y)].modifier.contains(Modifier::UNDERLINED)
            && !foreign
                .iter()
                .any(|r| r.contains(ratatui::layout::Position::new(x, y)))
    };
    for y in area.top()..area.bottom() {
        let mut x = area.left();
        while x < area.right() {
            if !is_link_cell(x, y) {
                x += 1;
                continue;
            }
            let start = x;
            let mut cells = Vec::new();
            while x < area.right() && is_link_cell(x, y) {
                cells.push(buffer[(x, y)].clone());
                x += 1;
            }
            let text: String = cells.iter().map(Cell::symbol).collect();
            if let Some(url) = registered.get(&text) {
                out.push(Hyperlink {
                    x: start,
                    y,
                    url: url.clone(),
                    cells,
                });
            }
        }
    }
    out
}

/// The hyperlink of a placed link, when the frame shows its text, underlined, on the cells it
/// was placed on. Anything drawn over it since (an overlay, another pane) makes it no link.
fn placed_hyperlink(buffer: &Buffer, link: &PlacedLink) -> Option<Hyperlink> {
    let width = u16::try_from(link.text.width()).ok()?;
    let end = link.x.checked_add(width)?;
    if width == 0 {
        return None;
    }
    let mut shown = String::new();
    let mut cells = Vec::with_capacity(usize::from(width));
    // A wide character owns the cell after it, which holds nothing of its own.
    let mut covered_until = link.x;
    for x in link.x..end {
        let cell = buffer.cell((x, link.y))?;
        if x >= covered_until {
            if !cell.modifier.contains(Modifier::UNDERLINED) {
                return None;
            }
            shown.push_str(cell.symbol());
            covered_until = x.saturating_add(cell.symbol().width().max(1) as u16);
        }
        cells.push(cell.clone());
    }
    (shown == link.text).then(|| Hyperlink {
        x: link.x,
        y: link.y,
        url: link.url.clone(),
        cells,
    })
}

/// Only http(s) URLs without control characters or whitespace go into an escape sequence or
/// to the system's URL opener.
pub fn is_safe_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// Whether to send OSC 8 hyperlinks, from `FORCE_HYPERLINK` and `TERM`. Terminals without
/// support ignore the sequence, so it is on unless the terminal is known not to cope (the
/// Linux console, a dumb terminal) or the user turned it off.
pub fn hyperlinks_supported(force: Option<&str>, term: Option<&str>) -> bool {
    match force.map(str::trim) {
        Some("0") | Some("false") => return false,
        Some(v) if !v.is_empty() => return true,
        _ => {}
    }
    !matches!(term.map(str::trim), None | Some("" | "dumb" | "linux"))
}

/// [`hyperlinks_supported`] for the process environment.
pub fn detect_hyperlinks() -> bool {
    hyperlinks_supported(
        std::env::var("FORCE_HYPERLINK").ok().as_deref(),
        std::env::var("TERM").ok().as_deref(),
    )
}

/// The OSC 8 sequence that starts a hyperlink to `url`.
pub fn osc8_open(url: &str) -> String {
    format!("\x1b]8;;{url}\x1b\\")
}

/// The OSC 8 sequence that ends a hyperlink.
pub const OSC8_CLOSE: &str = "\x1b]8;;\x1b\\";

/// The OSC 52 sequence that puts `text` on the system clipboard, where the terminal allows it.
pub fn osc52_copy(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", STANDARD.encode(text))
}

/// Brings the terminal's hyperlinks in line with the frame just drawn. Nothing is written
/// while the links are unchanged: the cell diff leaves untouched cells, and their links, alone.
pub fn write_hyperlinks<B: Backend + Write>(
    backend: &mut B,
    state: &mut LinkState,
) -> io::Result<()> {
    if !state.enabled || (state.frame == state.drawn && state.stale.is_empty()) {
        return Ok(());
    }
    for stale in &state.stale {
        draw_cells(backend, stale.x, stale.y, &stale.cells)?;
    }
    for link in &state.frame {
        backend.write_all(osc8_open(&link.url).as_bytes())?;
        draw_cells(backend, link.x, link.y, &link.cells)?;
        backend.write_all(OSC8_CLOSE.as_bytes())?;
    }
    Write::flush(backend)?;
    state.drawn = state.frame.clone();
    state.stale.clear();
    Ok(())
}

fn draw_cells<B: Backend>(backend: &mut B, x: u16, y: u16, cells: &[Cell]) -> io::Result<()> {
    // The cell after a wide character belongs to it and is not written on its own.
    let mut covered_until = 0;
    let visible = cells.iter().enumerate().filter(|(i, cell)| {
        let own = *i >= covered_until;
        if own {
            covered_until = i + cell.symbol().width().max(1);
        }
        own
    });
    backend
        .draw(visible.map(|(i, cell)| (x.saturating_add(i as u16), y, cell)))
        .map_err(|e| io::Error::other(e.to_string()))
}

#[cfg(test)]
mod tests {
    use ratatui::widgets::Widget;

    use super::*;

    fn frame(lines: Vec<Line<'_>>, width: u16) -> Buffer {
        let area = Rect::new(0, 0, width, lines.len() as u16);
        let mut buffer = Buffer::empty(area);
        for (y, line) in lines.into_iter().enumerate() {
            line.render(Rect::new(0, y as u16, width, 1), &mut buffer);
        }
        buffer
    }

    fn underlined(text: &str) -> Span<'_> {
        Span::styled(text, Style::default().add_modifier(Modifier::UNDERLINED))
    }

    fn registry(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn underlined_runs_that_read_as_a_registered_link_are_hyperlinks() {
        let buffer = frame(
            vec![
                Line::from(vec![
                    Span::raw(" Fix "),
                    underlined("PROJ-12"),
                    Span::raw(" and "),
                    underlined("#3"),
                ]),
                // Underlined, but not a link; and a link text that is not underlined.
                Line::from(vec![underlined("heading"), Span::raw(" PROJ-12")]),
                // A key cut at the pane edge reads as something else: no link.
                Line::from(vec![underlined("PROJ-1")]),
            ],
            24,
        );
        let registered = registry(&[
            ("PROJ-12", "https://j.example/PROJ-12"),
            ("#3", "https://g.example/3"),
        ]);
        let links = collect_hyperlinks(&buffer, &registered, &[], &[]);
        let found: Vec<(u16, u16, String, &str)> = links
            .iter()
            .map(|l| (l.x, l.y, l.text(), l.url.as_str()))
            .collect();
        assert_eq!(
            found,
            vec![
                (5, 0, "PROJ-12".to_string(), "https://j.example/PROJ-12"),
                (17, 0, "#3".to_string(), "https://g.example/3"),
            ]
        );
        assert!(collect_hyperlinks(&buffer, &BTreeMap::new(), &[], &[]).is_empty());

        // Underlined text of another renderer (a Markdown preview's own links) is left
        // alone even when it reads like a registered key.
        let preview = Rect::new(0, 0, 12, 1);
        let outside: Vec<String> = collect_hyperlinks(&buffer, &registered, &[preview], &[])
            .iter()
            .map(Hyperlink::text)
            .collect();
        assert_eq!(outside, ["#3"]);
    }

    #[test]
    fn a_placed_link_links_only_the_cells_it_was_drawn_on() {
        let buffer = frame(
            vec![
                // A real key, and host text that reads the same further along the row.
                Line::from(vec![underlined("#3"), Span::raw(" see "), underlined("#3")]),
                // Two links with the same text, and two that touch.
                Line::from(vec![
                    underlined("here"),
                    Span::raw(" "),
                    underlined("here"),
                    underlined("next"),
                ]),
                // Wide characters own two cells each.
                Line::from(vec![Span::raw("a "), underlined("日本 docs")]),
            ],
            24,
        );
        let registered = registry(&[("#3", "https://g.example/3")]);
        let host = [Rect::new(3, 0, 21, 1), Rect::new(0, 1, 24, 2)];
        let place = |x, y, text: &str, url: &str| PlacedLink {
            x,
            y,
            text: text.to_string(),
            url: url.to_string(),
        };
        let placed = [
            place(7, 0, "#3", "https://host.example/other"),
            place(0, 1, "here", "https://host.example/a"),
            place(5, 1, "here", "https://host.example/b"),
            place(9, 1, "next", "https://host.example/c"),
            place(2, 2, "日本 docs", "https://host.example/d"),
            // Not what the frame shows there, not underlined, and off the frame.
            place(0, 1, "herx", "https://host.example/wrong"),
            place(2, 0, " see", "https://host.example/plain"),
            place(22, 2, "long", "https://host.example/edge"),
            place(0, 9, "here", "https://host.example/below"),
        ];
        let mut found: Vec<(u16, u16, String)> =
            collect_hyperlinks(&buffer, &registered, &host, &placed)
                .iter()
                .map(|l| (l.x, l.y, l.url.clone()))
                .collect();
        found.sort();
        assert_eq!(
            found,
            vec![
                (0, 0, "https://g.example/3".to_string()),
                (0, 1, "https://host.example/a".to_string()),
                (2, 2, "https://host.example/d".to_string()),
                (5, 1, "https://host.example/b".to_string()),
                (7, 0, "https://host.example/other".to_string()),
                (9, 1, "https://host.example/c".to_string()),
            ]
        );

        // Only web addresses are placed at all.
        let state = LinkState::default();
        state.place(0, 0, "x", "file:///etc/passwd");
        state.place(0, 0, "x", "javascript:alert(1)");
        state.place(0, 0, "", "https://x.example");
        assert!(state.placed.borrow().is_empty());
        state.place(0, 0, "x", "https://x.example");
        assert_eq!(state.placed.borrow().len(), 1);
        state.begin_frame();
        assert!(state.placed.borrow().is_empty());
    }

    #[test]
    fn a_link_that_does_not_fit_its_row_loses_its_underline() {
        let line = || {
            Line::from(vec![
                Span::raw("Fix "),
                underlined("#12"),
                Span::raw(" and "),
                underlined("#1234"),
            ])
        };
        let registered = registry(&[
            ("#12", "https://g.example/12"),
            ("#1234", "https://g.example/1234"),
        ]);
        let texts = |line: Line<'_>, width: u16| -> Vec<String> {
            collect_hyperlinks(&frame(vec![line], width), &registered, &[], &[])
                .iter()
                .map(Hyperlink::text)
                .collect()
        };
        // Clipped by the terminal, `#1234` reads as `#12` and would link the wrong issue.
        assert_eq!(texts(line(), 15), ["#12", "#12"]);
        assert_eq!(texts(unlink_clipped(line(), 15), 15), ["#12"]);
        // A row that fits keeps every link.
        assert_eq!(texts(unlink_clipped(line(), 17), 17), ["#12", "#1234"]);
    }

    #[test]
    fn only_http_urls_are_registered() {
        let state = LinkState::default();
        state.register("A-1", "javascript:alert(1)");
        state.register("A-2", "https://x.example/\x1b]8;;evil");
        state.register("A-3", "https://x.example/3");
        state.register("", "https://x.example/4");
        assert_eq!(
            *state.registered.borrow(),
            registry(&[("A-3", "https://x.example/3")])
        );
        state.begin_frame();
        assert!(state.registered.borrow().is_empty());
    }

    #[test]
    fn hyperlink_support_follows_the_environment() {
        assert!(hyperlinks_supported(None, Some("xterm-256color")));
        assert!(hyperlinks_supported(None, Some("xterm-ghostty")));
        assert!(!hyperlinks_supported(None, Some("dumb")));
        assert!(!hyperlinks_supported(None, Some("linux")));
        assert!(!hyperlinks_supported(None, None));
        assert!(!hyperlinks_supported(Some("0"), Some("xterm-256color")));
        assert!(hyperlinks_supported(Some("1"), Some("dumb")));
        assert!(hyperlinks_supported(Some(""), Some("xterm")));
    }

    #[test]
    fn escape_sequences_are_well_formed() {
        assert_eq!(
            osc8_open("https://x.example/1"),
            "\x1b]8;;https://x.example/1\x1b\\"
        );
        assert_eq!(OSC8_CLOSE, "\x1b]8;;\x1b\\");
        assert_eq!(osc52_copy("hi"), "\x1b]52;c;aGk=\x07");
    }

    /// A backend that records what is written to it, in order.
    #[derive(Default)]
    struct Recorder {
        out: Vec<u8>,
    }

    impl Write for Recorder {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.out.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Backend for Recorder {
        type Error = io::Error;

        fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
        where
            I: Iterator<Item = (u16, u16, &'a Cell)>,
        {
            for (x, y, cell) in content {
                self.out
                    .extend_from_slice(format!("[{x},{y}:{}]", cell.symbol()).as_bytes());
            }
            Ok(())
        }
        fn hide_cursor(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn show_cursor(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn get_cursor_position(&mut self) -> io::Result<ratatui::layout::Position> {
            Ok(ratatui::layout::Position::ORIGIN)
        }
        fn set_cursor_position<P: Into<ratatui::layout::Position>>(
            &mut self,
            _position: P,
        ) -> io::Result<()> {
            Ok(())
        }
        fn clear(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn clear_region(&mut self, _clear_type: ratatui::backend::ClearType) -> io::Result<()> {
            Ok(())
        }
        fn size(&self) -> io::Result<ratatui::layout::Size> {
            Ok(ratatui::layout::Size::new(24, 3))
        }
        fn window_size(&mut self) -> io::Result<ratatui::backend::WindowSize> {
            Err(io::Error::other("no window"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn links_are_written_once_and_removed_when_they_go() {
        let mut state = LinkState {
            enabled: true,
            ..LinkState::default()
        };
        let linked = frame(vec![Line::from(vec![Span::raw("x "), underlined("#3")])], 8);
        state.register("#3", "https://g.example/3");
        state.end_frame(&linked);
        let mut backend = Recorder::default();
        write_hyperlinks(&mut backend, &mut state).unwrap();
        assert_eq!(
            String::from_utf8(backend.out.clone()).unwrap(),
            "\x1b]8;;https://g.example/3\x1b\\[2,0:#][3,0:3]\x1b]8;;\x1b\\"
        );

        // The same frame again writes nothing.
        backend.out.clear();
        state.begin_frame();
        state.register("#3", "https://g.example/3");
        state.end_frame(&linked);
        write_hyperlinks(&mut backend, &mut state).unwrap();
        assert!(backend.out.is_empty());

        // The link is gone but the cells did not change: they are rewritten without it.
        state.begin_frame();
        state.end_frame(&linked);
        write_hyperlinks(&mut backend, &mut state).unwrap();
        assert_eq!(
            String::from_utf8(backend.out.clone()).unwrap(),
            "[2,0:#][3,0:3]"
        );
        assert!(state.drawn.is_empty());

        // A link whose cells were replaced (an overlay closed, an image is drawn there now)
        // is not rewritten: the frame already wrote those cells, and without the link.
        state.begin_frame();
        state.register("#3", "https://g.example/3");
        state.end_frame(&linked);
        write_hyperlinks(&mut backend, &mut state).unwrap();
        assert_eq!(state.drawn.len(), 1);
        backend.out.clear();
        let replaced = frame(vec![Line::from(vec![Span::raw("x "), Span::raw("# ")])], 8);
        state.begin_frame();
        state.end_frame(&replaced);
        assert!(state.stale.is_empty(), "{:?}", state.stale);
        write_hyperlinks(&mut backend, &mut state).unwrap();
        assert!(backend.out.is_empty());
        assert!(state.drawn.is_empty());

        // A terminal that gets no hyperlinks is written nothing.
        let mut off = LinkState::default();
        off.register("#3", "https://g.example/3");
        off.end_frame(&linked);
        assert_eq!(off.frame.len(), 1);
        backend.out.clear();
        write_hyperlinks(&mut backend, &mut off).unwrap();
        assert!(backend.out.is_empty());
    }
}
