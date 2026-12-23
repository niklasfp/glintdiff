//! A frontend-neutral Markdown document model for the rendered file preview.
//!
//! [`parse_markdown`] turns CommonMark (with GFM tables, task lists and strikethrough) into
//! blocks of styled spans. A frontend lays those out for its own surface: the TUI wraps them
//! into terminal lines. Every block remembers the source line it starts on, so a preview can
//! open at the line the reader was on and hand that line back when it closes.
//!
//! Parsing is pure: no file, repository or network access. Raw HTML is kept as inert text and
//! never interpreted, and an image is only ever a span naming its source.
//!
//! Front matter is read only by [`parse_markdown_file`], the entry point for a file. Markdown
//! from anywhere else (a pull request description) goes through [`parse_markdown`] or
//! [`parse_markdown_with`], where a leading `---` is the horizontal rule it always was.

use std::ops::Range;

use pulldown_cmark::{
    Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, RefDefs, Tag, TagEnd,
};

use crate::emoji::replace_shortcodes;
use crate::front_matter::{FrontMatter, split_front_matter};
use crate::references::urls_in_text;

/// Deepest container nesting (lists, quotes) kept as structure. Deeper containers are folded
/// into the innermost kept one, so rendering a hostile document cannot exhaust the stack.
pub const MAX_MARKDOWN_NESTING: usize = 24;

/// A parsed Markdown document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MarkdownDoc {
    /// The metadata block the file opens with. Only [`parse_markdown_file`] looks for one;
    /// it is not among `blocks`, which start after it.
    pub front_matter: Option<FrontMatter>,
    pub blocks: Vec<MdBlock>,
}

/// One block and the 1-based source line it starts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdBlock {
    pub line: u32,
    pub kind: MdBlockKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MdBlockKind {
    Heading {
        level: u8,
        text: Vec<MdSpan>,
    },
    Paragraph {
        text: Vec<MdSpan>,
    },
    CodeBlock {
        /// The fence's info string up to its first space or comma (`rust`, `sh`), if any.
        lang: Option<String>,
        code: String,
    },
    List {
        /// The first number of an ordered list; `None` for a bullet list.
        start: Option<u64>,
        items: Vec<MdListItem>,
    },
    Quote {
        /// The kind of alert this quote is, when it is one: see [`AlertKind`]. The line that
        /// says so (`[!NOTE]`) is not among `blocks`.
        alert: Option<AlertKind>,
        blocks: Vec<MdBlock>,
    },
    Table {
        aligns: Vec<MdAlign>,
        head: Vec<Vec<MdSpan>>,
        rows: Vec<Vec<Vec<MdSpan>>>,
    },
    Rule,
    /// Raw HTML, shown as the text it is.
    Html {
        text: String,
    },
}

/// The five kinds of alert GitHub draws as a titled callout: a block quote whose first line is
/// `[!NOTE]`, `[!TIP]`, `[!IMPORTANT]`, `[!WARNING]` or `[!CAUTION]` and nothing else.
///
/// The rule is the host's. The kind is read without regard to case. The quote must stand at
/// the top level of the document: one inside a list or another quote is an ordinary quote.
/// Anything else on the marker line, or a kind that is not one of the five, leaves the quote
/// an ordinary quote that shows the line as the text it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AlertKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

impl AlertKind {
    pub const ALL: [Self; 5] = [
        Self::Note,
        Self::Tip,
        Self::Important,
        Self::Warning,
        Self::Caution,
    ];

    /// The word a callout is titled with. It says the kind where colour cannot.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Tip => "Tip",
            Self::Important => "Important",
            Self::Warning => "Warning",
            Self::Caution => "Caution",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.title().eq_ignore_ascii_case(name))
    }
}

/// Most alerts of one document that are drawn as callouts. The quotes after them are ordinary
/// quotes, so a document made of alerts cannot be cut into pieces without bound.
pub const MAX_MARKDOWN_ALERTS: usize = 128;

/// Most bytes of link reference definitions that [`alert_segments`] may repeat, over all the
/// pieces of one document. Every piece is read on its own and needs the definitions the
/// document's links refer to, so a document with many alerts and many definitions would
/// otherwise grow with their product. A document over the bound has no callouts: its alerts
/// are ordinary quotes, in [`parse_markdown`] as well, so both ways of reading it agree.
///
/// As much as a pull request description may hold: the desktop app reads the pieces of a
/// description again in every frame, and that stays within about twice the description.
pub const MAX_REPEATED_DEFINITION_BYTES: usize = 256 * 1024;

/// A document with the five kinds of alert and the quotes that are none, for scenes and tests.
#[doc(hidden)]
pub const SAMPLE_ALERTS: &str = include_str!("../tests/fixtures/markdown/alerts.md");

/// A piece of a document cut at its alerts, for a renderer that takes Markdown text and has
/// no callouts of its own. See [`alert_segments`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MdSegment {
    /// Markdown to render as it is.
    Markdown(String),
    /// An alert: what the quote holds, as Markdown without the quote marks and without the
    /// line that names the kind.
    Alert { kind: AlertKind, body: String },
}

impl MdSegment {
    /// The Markdown of the piece.
    pub fn markdown(&self) -> &str {
        match self {
            Self::Markdown(text) | Self::Alert { body: text, .. } => text,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdListItem {
    /// The state of a task list checkbox; `None` for an ordinary item.
    pub checked: Option<bool>,
    pub blocks: Vec<MdBlock>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MdAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// A run of inline text with one style.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MdSpan {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    /// The destination of the link this run is part of.
    pub link: Option<String>,
    /// The source of the image this run is the alt text of.
    pub image: Option<String>,
    /// A hard line break follows this run.
    pub hard_break: bool,
}

impl MdSpan {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
}

/// The extensions a file is read with.
pub(crate) fn file_options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
}

/// Parses `source` into blocks. Never fails: anything it does not understand stays as text.
/// Front matter is not looked for: a leading `---` is a horizontal rule.
///
/// A web address written out in the text is a link to itself, as it is on GitHub.
pub fn parse_markdown(source: &str) -> MarkdownDoc {
    parse_from_line(source, file_options(), 0, true)
}

/// Parses the text of a Markdown file: the front matter it opens with, if it has any, and
/// the document after it. The lines of the blocks are lines of the file.
pub fn parse_markdown_file(source: &str) -> MarkdownDoc {
    let Some(front_matter) = split_front_matter(source) else {
        return parse_markdown(source);
    };
    let body = &source[front_matter.body_start..];
    let mut doc = parse_from_line(body, file_options(), front_matter.line_count, true);
    doc.front_matter = Some(front_matter);
    doc
}

/// [`parse_markdown`] reading the given extensions, for text whose links are all written as
/// links already: an address written out in it stays text.
pub(crate) fn parse_markdown_with(source: &str, options: Options) -> MarkdownDoc {
    parse_from_line(source, options, 0, false)
}

/// Parses `source`, which `lines_before` lines of its file precede. `bare_urls` makes the web
/// addresses written out in its text links.
fn parse_from_line(
    source: &str,
    options: Options,
    lines_before: u32,
    bare_urls: bool,
) -> MarkdownDoc {
    // Emoji shortcodes are replaced before anything is read: lines stay where they are.
    let source = &*replace_shortcodes(source, options);
    let line_starts = line_starts(source);
    let build = |mut pieces: Option<&mut PiecesRead<'_>>| {
        let mut builder = Builder {
            bare_urls,
            ..Builder::default()
        };
        let mut scan = AlertScan::new(pieces.is_some(), options);
        for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
            let seen = scan.see(source, &event, &range);
            if let Some(pieces) = pieces.as_deref_mut() {
                pieces.see(&seen, &event);
                if pieces.differ {
                    break;
                }
            }
            let mut starts_at = range.start;
            match seen {
                Seen::Marker => continue,
                Seen::Alert { found, marker_only } => {
                    builder.open_quote_is(found.kind);
                    if marker_only {
                        continue;
                    }
                    // The paragraph the marker starts is shown from the line under it.
                    starts_at = found.marker_end;
                }
                Seen::Candidate | Seen::AlertEnd | Seen::Other => {}
            }
            let line = line_of(&line_starts, starts_at).saturating_add(lines_before);
            builder.event(event, line);
        }
        builder.finish()
    };
    // The alerts are those `alert_segments` cuts the document at, and only when its pieces
    // read as the document does: the same check, made while the blocks are built.
    if let Some(segments) = cut_at_alerts(source, options) {
        let mut pieces = PiecesRead::new(&segments, options);
        let doc = build(Some(&mut pieces));
        if pieces.finish() {
            return doc;
        }
    }
    build(None)
}

/// An alert found while the events of a document are walked in order.
struct FoundAlert {
    kind: AlertKind,
    /// The lines of the quote, whole: from the start of its first line to the end of its last.
    lines: Range<usize>,
    /// Where the marker line ends: the quote's content starts on the line after it.
    marker_end: usize,
    /// Where the lines of the paragraph the marker starts end. Equal to `marker_end` when the
    /// marker is all of that paragraph.
    paragraph_end: usize,
}

impl FoundAlert {
    /// What the quote holds, as Markdown of its own: its lines after the marker line,
    /// without their quote marks.
    fn body(&self, source: &str) -> String {
        let mut body = marker_paragraph_rest(source, self.marker_end, self.paragraph_end);
        body.push_str(&unquoted(&source[self.paragraph_end..self.lines.end]));
        body
    }
}

/// The lines that carry on the paragraph an alert's marker starts, as a paragraph of their
/// own: without quote marks, and without the indentation of the first of them, which means
/// nothing inside a paragraph and would make code of a line that starts one.
fn marker_paragraph_rest(source: &str, marker_end: usize, paragraph_end: usize) -> String {
    let rest = unquoted(&source[marker_end..paragraph_end]);
    let indent = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    rest[indent..].to_string()
}

/// What an event is to the alerts of a document.
enum Seen {
    /// The start of a block quote that the next event may make an alert.
    Candidate,
    /// Part of the line that names an alert's kind: not content.
    Marker,
    /// The start of the first paragraph of a block quote, which makes the quote an alert.
    /// `marker_only` says the paragraph is the marker and nothing else, so the event is not
    /// content either.
    Alert {
        found: FoundAlert,
        marker_only: bool,
    },
    /// The end of the block quote that is the alert last found.
    AlertEnd,
    Other,
}

/// A top-level block quote whose first line is an alert marker. It is an alert once the
/// first thing in it turns out to be the paragraph that marker starts.
struct Candidate {
    kind: AlertKind,
    marker: Range<usize>,
    /// The quote as the parser reports it.
    quote: Range<usize>,
    lines: Range<usize>,
}

/// Finds the alerts of a document. [`parse_markdown`] and [`alert_segments`] both ask this,
/// so they agree on which quotes are alerts.
///
/// An alert is a block quote at the top level whose first line is an alert marker and whose
/// first block is the paragraph that marker starts, as the host has it: a marker line that
/// the line under it makes a heading or the header of a table is no marker. One more thing is
/// asked, for [`alert_segments`], where the quote's content is read on its own: the lines
/// that carry on that paragraph must be a paragraph without the marker line above them. Text
/// that would be something else there (a link reference definition, a list that starts at 2)
/// leaves the quote an ordinary quote, so that cutting a document can never add a definition
/// or a block the document does not have.
///
/// A quote that holds its marker and nothing else is an ordinary quote, as on the host.
struct AlertScan {
    enabled: bool,
    options: Options,
    /// Containers and blocks open around the event being looked at.
    depth: usize,
    candidate: Option<Candidate>,
    /// The marker of the alert last found, through the end of its line.
    marker: Option<Range<usize>>,
    /// The quote of the alert last found, while it is open.
    open: Option<Range<usize>>,
    found: usize,
}

impl AlertScan {
    fn new(enabled: bool, options: Options) -> Self {
        Self {
            enabled,
            options,
            depth: 0,
            candidate: None,
            marker: None,
            open: None,
            found: 0,
        }
    }

    fn see(&mut self, source: &str, event: &Event<'_>, range: &Range<usize>) -> Seen {
        if self
            .marker
            .as_ref()
            .is_some_and(|marker| marker.start <= range.start && range.end <= marker.end)
        {
            return Seen::Marker;
        }
        if let Some(candidate) = self.candidate.take()
            && matches!(event, Event::Start(Tag::Paragraph))
            && range.start == candidate.marker.start
        {
            let marker_end = candidate.marker.end;
            let paragraph_end = line_end(source, range.end).max(marker_end);
            let marker_only = range.end <= marker_end;
            let holds_something = !marker_only
                || source
                    .get(paragraph_end..candidate.lines.end)
                    .is_some_and(|rest| rest.chars().any(|c| c != '>' && !c.is_whitespace()));
            if holds_something && self.is_paragraph_alone(source, marker_end, paragraph_end) {
                if !marker_only {
                    self.depth += 1;
                }
                self.marker = Some(candidate.marker);
                self.open = Some(candidate.quote);
                self.found += 1;
                return Seen::Alert {
                    found: FoundAlert {
                        kind: candidate.kind,
                        lines: candidate.lines,
                        marker_end,
                        paragraph_end,
                    },
                    marker_only,
                };
            }
        }
        match event {
            Event::Start(tag) => {
                let top_level = self.depth == 0;
                self.depth += 1;
                if self.enabled
                    && top_level
                    && matches!(tag, Tag::BlockQuote(_))
                    && self.found < MAX_MARKDOWN_ALERTS
                    && let Some((kind, marker)) = alert_marker(source, range.start)
                {
                    self.candidate = Some(Candidate {
                        kind,
                        marker,
                        quote: range.clone(),
                        lines: line_start(source, range.start)..line_end(source, range.end),
                    });
                    return Seen::Candidate;
                }
            }
            Event::End(end) => {
                self.depth = self.depth.saturating_sub(1);
                if matches!(end, TagEnd::BlockQuote(_)) && self.open.as_ref() == Some(range) {
                    self.open = None;
                    return Seen::AlertEnd;
                }
            }
            _ => {}
        }
        Seen::Other
    }

    /// Whether the lines that carry on the marker's paragraph are one paragraph when nothing
    /// stands above them.
    fn is_paragraph_alone(&self, source: &str, marker_end: usize, paragraph_end: usize) -> bool {
        if paragraph_end <= marker_end {
            return true;
        }
        let rest = marker_paragraph_rest(source, marker_end, paragraph_end);
        let text_end = rest.trim_end().len();
        let mut events = Parser::new_ext(&rest, self.options).into_offset_iter();
        matches!(
            events.next(),
            Some((Event::Start(Tag::Paragraph), range)) if range.start == 0 && range.end >= text_end
        )
    }
}

/// The alert marker of the block quote that starts at `quote_start`: its kind, and where the
/// marker is, from its `[` through the end of its line. `None` when the quote's first line is
/// anything but `[!KIND]` for one of the five kinds.
fn alert_marker(source: &str, quote_start: usize) -> Option<(AlertKind, Range<usize>)> {
    let start = line_start(source, quote_start);
    let end = source[quote_start..]
        .find('\n')
        .map_or(source.len(), |i| quote_start + i + 1);
    let line = &source[start..end];
    // A quote at the top level is indented by at most three spaces; one indented further is
    // inside something (a footnote, a list item).
    let quote = line.trim_start_matches(' ');
    if line.len() - quote.len() > 3 {
        return None;
    }
    let after = quote.strip_prefix('>')?;
    // The space that belongs to the `>`, and at most three more before it would be code.
    let content = after.trim_start_matches(' ');
    if after.len() - content.len() > 4 {
        return None;
    }
    let name = content.strip_prefix("[!")?;
    let close = name.find(']')?;
    let kind = AlertKind::from_name(&name[..close])?;
    name[close + 1..]
        .trim()
        .is_empty()
        .then(|| (kind, end - content.len()..end))
}

/// The start of the line `offset` is on.
fn line_start(source: &str, offset: usize) -> usize {
    source[..offset].rfind('\n').map_or(0, |i| i + 1)
}

/// Where the lines up to `offset` end: `offset` itself when it is the start of a line, else
/// the end of the line it is on, after its line break.
fn line_end(source: &str, offset: usize) -> usize {
    if offset > 0 && source.as_bytes()[offset - 1] == b'\n' {
        return offset;
    }
    source[offset..]
        .find('\n')
        .map_or(source.len(), |i| offset + i + 1)
}

/// What every piece of a document with `alerts` alerts starts with: the document's link
/// reference definitions, written out. `None` when repeating them in every piece would take
/// more than [`MAX_REPEATED_DEFINITION_BYTES`], which leaves the document uncut.
fn repeated_definitions(alerts: usize, definitions: &RefDefs<'_>) -> Option<String> {
    if alerts == 0 {
        return Some(String::new());
    }
    let written = written_definitions(definitions);
    (written.len().saturating_mul(2 * alerts + 1) <= MAX_REPEATED_DEFINITION_BYTES)
        .then_some(written)
}

/// Cuts `source` at its alerts, for a renderer that takes Markdown text: the text between
/// the alerts as it is written, and each alert as its kind and the Markdown inside it. A
/// document without alerts is one piece, the source itself. The alerts are exactly those
/// [`parse_markdown`] reports.
///
/// Every piece is read on its own, so each starts with the link reference definitions of the
/// whole document: `[text][label]` resolves in a piece as it does in the document, to the
/// same definition. A document whose definitions cannot be repeated that often
/// ([`MAX_REPEATED_DEFINITION_BYTES`]) is not cut: it is one piece, and its alerts are the
/// ordinary quotes they are without this.
///
/// The pieces read as the document does, and that is checked, not assumed: they are read
/// once and compared with the document, event by event. A document whose pieces would read
/// as anything else (a quote whose lines mean something else without their marks, such as a
/// tab that is indentation only behind a `>`) is not cut either. So the cut never adds a
/// link, an image or HTML that the document does not have, and never drops text.
pub fn alert_segments(source: &str) -> Vec<MdSegment> {
    alert_segments_with(source, file_options())
}

/// [`alert_segments`] reading the given extensions.
pub(crate) fn alert_segments_with(source: &str, options: Options) -> Vec<MdSegment> {
    // The same replacement `parse_markdown` makes, so the pieces show what the document does.
    let source = &*replace_shortcodes(source, options);
    match cut_at_alerts(source, options) {
        Some(segments) if pieces_read_as_whole(source, options, &segments) => segments,
        _ => vec![MdSegment::Markdown(source.to_string())],
    }
}

/// `source` cut at the quotes that look like alerts, or `None` when there is none or the
/// definitions cannot be repeated. Whether the pieces read as the document does is not known
/// yet: [`PiecesRead`] says.
fn cut_at_alerts(source: &str, options: Options) -> Option<Vec<MdSegment>> {
    // Every marker starts with these two characters: most documents are not read twice.
    if !source.contains("[!") {
        return None;
    }
    let mut scan = AlertScan::new(true, options);
    let mut alerts: Vec<FoundAlert> = Vec::new();
    let mut events = Parser::new_ext(source, options).into_offset_iter();
    for (event, range) in events.by_ref() {
        if let Seen::Alert { found, .. } = scan.see(source, &event, &range) {
            alerts.push(found);
        }
    }
    if alerts.is_empty() {
        return None;
    }
    let definitions = repeated_definitions(alerts.len(), events.reference_definitions())?;
    let piece = |text: &str| format!("{definitions}{text}");

    let mut segments = Vec::with_capacity(2 * alerts.len() + 1);
    let mut at = 0;
    for alert in alerts {
        // Quotes do not overlap, but nothing here depends on the parser keeping to that.
        if alert.lines.start < at
            || alert.marker_end > alert.paragraph_end
            || alert.paragraph_end > alert.lines.end
        {
            return None;
        }
        let before = &source[at..alert.lines.start];
        if !before.trim().is_empty() {
            segments.push(MdSegment::Markdown(piece(before)));
        }
        segments.push(MdSegment::Alert {
            kind: alert.kind,
            body: piece(&alert.body(source)),
        });
        at = alert.lines.end;
    }
    let rest = &source[at..];
    if !rest.trim().is_empty() {
        segments.push(MdSegment::Markdown(piece(rest)));
    }
    Some(segments)
}

/// Whether `segments`, what [`cut_at_alerts`] made of `source`, read as `source` does.
fn pieces_read_as_whole(source: &str, options: Options, segments: &[MdSegment]) -> bool {
    let mut pieces = PiecesRead::new(segments, options);
    let mut scan = AlertScan::new(true, options);
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        pieces.see(&scan.see(source, &event, &range), &event);
        if pieces.differ {
            return false;
        }
    }
    pieces.finish()
}

/// The start of `source` that is at least `lines` lines tall however wide it is drawn, for a
/// place that shows no more than that: whole blocks, and of a list at the top level whole
/// items. `None` when that is all of it, or when the start would not read as it does in the
/// document (a list whose items are set apart only further down).
pub(crate) fn start_of(source: &str, options: Options, lines: usize) -> Option<String> {
    let mut events = Parser::new_ext(source, options).into_offset_iter();
    let definitions = written_definitions(events.reference_definitions());
    let (mut open, mut tall) = (Vec::new(), 0);
    let end = events.by_ref().find_map(|(event, range)| {
        match event {
            Event::Start(tag) => open.push((tag.to_end(), tall)),
            Event::End(tag) => {
                let at_its_start = open.pop().map(|(_, tall)| tall);
                let is_item = tag == TagEnd::Item;
                tall += usize::from(match tag {
                    TagEnd::Paragraph
                    | TagEnd::Heading(_)
                    | TagEnd::TableHead
                    | TagEnd::TableRow => true,
                    // One line of text, unless what it holds was counted.
                    TagEnd::Item => at_its_start == Some(tall),
                    _ => false,
                });
                let ends = open.is_empty() || is_item && open.len() == 1;
                return (ends && tall >= lines).then_some(range.end);
            }
            Event::Text(text) if matches!(open.last(), Some((TagEnd::CodeBlock, _))) => {
                tall += text.matches('\n').count();
            }
            _ => {}
        }
        None
    })?;
    if source[end..].trim().is_empty() {
        return None;
    }
    let start = format!("{definitions}{}", &source[..end]);
    let mut whole = Parser::new_ext(source, options);
    let mut left =
        Parser::new_ext(&start, options).skip_while(|event| whole.next().as_ref() == Some(event));
    left.all(|event| matches!(event, Event::End(TagEnd::List(_))))
        .then_some(start)
}

/// Compares a document with the pieces it was cut into, while the document is read: the
/// events of the pieces, one piece after another, must be the events of the document without
/// the quote marks and the marker of each alert. Text is compared by what it says, however
/// the parser hands it out.
///
/// This is what makes the cut safe whatever the lines of a quote hold. Taking the marks off
/// a quote is done by rules that follow how Markdown is read. Where they miss a case the
/// pieces read differently, which is found out here, and the document stays uncut.
struct PiecesRead<'p> {
    pieces: std::iter::Peekable<Box<dyn Iterator<Item = Event<'p>> + 'p>>,
    /// Text of the document that the pieces have not been asked for yet.
    text: String,
    /// The start of a block quote that is left out if the quote turns out to be an alert.
    held: Option<Event<'static>>,
    differ: bool,
}

impl<'p> PiecesRead<'p> {
    fn new(segments: &'p [MdSegment], options: Options) -> Self {
        let events: Box<dyn Iterator<Item = Event<'p>> + 'p> = Box::new(
            segments
                .iter()
                .flat_map(move |segment| Parser::new_ext(segment.markdown(), options)),
        );
        Self {
            pieces: events.peekable(),
            text: String::new(),
            held: None,
            differ: false,
        }
    }

    /// Takes the next event of the document and what [`AlertScan`] said it is.
    fn see(&mut self, seen: &Seen, event: &Event<'_>) {
        match seen {
            Seen::Candidate => {
                self.release();
                self.held = Some(event.clone().into_static());
            }
            Seen::Alert { marker_only, .. } => {
                self.held = None;
                if !marker_only {
                    self.event(event);
                }
            }
            Seen::Marker | Seen::AlertEnd => {}
            Seen::Other => {
                self.release();
                self.event(event);
            }
        }
    }

    /// The quote that was held back is no alert: its start is an event like any other.
    fn release(&mut self) {
        if let Some(held) = self.held.take() {
            self.event(&held);
        }
    }

    fn event(&mut self, event: &Event<'_>) {
        if let Event::Text(text) = event {
            self.text.push_str(text);
            return;
        }
        self.text_ends();
        if self.pieces.next().as_ref() != Some(event) {
            self.differ = true;
        }
    }

    /// The run of text of the document has ended: the pieces must have the same text here.
    fn text_ends(&mut self) {
        let mut rest = self.text.as_str();
        while !rest.is_empty() {
            match self.pieces.next_if(|event| matches!(event, Event::Text(_))) {
                Some(Event::Text(text)) if rest.starts_with(&*text) => rest = &rest[text.len()..],
                _ => {
                    self.differ = true;
                    break;
                }
            }
        }
        // Text the pieces have beyond the document's.
        while let Some(Event::Text(text)) = self.pieces.peek() {
            if !text.is_empty() {
                self.differ = true;
                break;
            }
            self.pieces.next();
        }
        self.text.clear();
    }

    /// Whether the pieces were the document, to its end.
    fn finish(mut self) -> bool {
        self.release();
        self.text_ends();
        !self.differ && self.pieces.next().is_none()
    }
}

/// The lines of a block quote without their quote marks: the Markdown the quote holds.
fn unquoted(lines: &str) -> String {
    let mut out = String::with_capacity(lines.len());
    for line in lines.split_inclusive('\n') {
        let indent = line.len() - line.trim_start_matches(' ').len();
        match line[indent..].strip_prefix('>') {
            Some(rest) if indent <= 3 => {
                if let Some(rest) = rest.strip_prefix(' ') {
                    out.push_str(rest);
                } else if let Some(rest) = rest.strip_prefix('\t') {
                    // A tab runs to the next multiple of four columns. One column of it is
                    // the space that belongs to the `>`; the rest is indentation.
                    let width = 4 - (indent + 1) % 4;
                    out.push_str(&" ".repeat(width - 1));
                    out.push_str(rest);
                } else {
                    out.push_str(rest);
                }
            }
            // A line without a mark carries on the paragraph above it. Standing alone, a
            // line of `=` or of `-` would make a heading of that paragraph instead.
            _ => {
                let text = line.trim();
                if text.starts_with('=') || (!text.is_empty() && text.bytes().all(|b| b == b'-')) {
                    out.push_str(&line[..indent]);
                    out.push('\\');
                    out.push_str(&line[indent..]);
                } else {
                    out.push_str(line);
                }
            }
        }
    }
    out
}

/// The link reference definitions of a document written out again, in the order they are
/// defined, each on a line of its own, with a blank line after the last. Empty when there
/// are none. Every definition is the one the document resolves its label to.
pub(crate) fn written_definitions(definitions: &RefDefs<'_>) -> String {
    let mut defs: Vec<_> = definitions.iter().collect();
    if defs.is_empty() {
        return String::new();
    }
    defs.sort_by_key(|(_, def)| def.span.start);
    let mut out = String::new();
    for (label, def) in defs {
        out.push('[');
        out.push_str(label);
        out.push_str("]: <");
        push_escaped(&mut out, &def.dest, &['<', '>']);
        out.push('>');
        if let Some(title) = &def.title {
            out.push_str(" \"");
            push_escaped(&mut out, title, &['"']);
            out.push('"');
        }
        out.push('\n');
    }
    out.push('\n');
    out
}

/// Appends `text` so that it reads back as `text`: `special` and the backslash escaped, and
/// `&` and line breaks as their character references.
fn push_escaped(out: &mut String, text: &str, special: &[char]) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            ch if ch == '\\' || special.contains(&ch) => {
                out.push('\\');
                out.push(ch);
            }
            ch => out.push(ch),
        }
    }
}

/// `text` as a document that shows it as it is: nothing in it is read as Markdown. A run of
/// lines is one paragraph that keeps its line breaks; a blank line starts the next one.
pub fn plain_text_doc(text: &str) -> MarkdownDoc {
    let mut blocks: Vec<MdBlock> = Vec::new();
    let mut open = false;
    for (idx, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            open = false;
            continue;
        }
        let span = MdSpan::plain(line.trim_end());
        match blocks.last_mut() {
            Some(MdBlock {
                kind: MdBlockKind::Paragraph { text },
                ..
            }) if open => {
                if let Some(last) = text.last_mut() {
                    last.hard_break = true;
                }
                text.push(span);
            }
            _ => blocks.push(MdBlock {
                line: idx as u32 + 1,
                kind: MdBlockKind::Paragraph { text: vec![span] },
            }),
        }
        open = true;
    }
    MarkdownDoc {
        front_matter: None,
        blocks,
    }
}

/// Resolves a link or image destination written in the file at `base_file` to a path relative
/// to the repository root. Returns `None` for anything that is not a file inside the
/// repository: URLs with a scheme, protocol-relative URLs, fragments, and paths that climb out
/// of the root.
///
/// The link is percent-decoded before any of that is checked, so an encoded `..`, separator
/// or scheme is treated as what it decodes to. The result is a lexical path: a caller that
/// reads it from a working tree must still make sure it names a file of the repository
/// (a directory symlink inside the tree can point anywhere).
pub fn resolve_repo_link(base_file: &str, link: &str) -> Option<String> {
    let link = link.trim();
    let link = link.split(['#', '?']).next().unwrap_or("");
    let link = percent_decode(link)?;
    if link.is_empty()
        || link.starts_with("//")
        || has_scheme(&link)
        || link.chars().any(|c| c == '\\' || c.is_control())
    {
        return None;
    }

    let mut parts: Vec<&str> = if link.starts_with('/') {
        // Root-relative, as code hosts resolve it.
        Vec::new()
    } else {
        let mut dir: Vec<&str> = base_file.split('/').collect();
        dir.pop();
        dir
    };
    for segment in link.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

pub(crate) fn has_scheme(link: &str) -> bool {
    let Some((scheme, _)) = link.split_once(':') else {
        return false;
    };
    !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
}

/// Decodes `%XX` escapes. `None` when the result is not valid UTF-8.
fn percent_decode(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(value) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(value);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(
        source
            .bytes()
            .enumerate()
            .filter(|(_, b)| *b == b'\n')
            .map(|(i, _)| i + 1),
    );
    starts
}

fn line_of(line_starts: &[usize], offset: usize) -> u32 {
    let idx = match line_starts.binary_search(&offset) {
        Ok(i) => i,
        Err(i) => i.saturating_sub(1),
    };
    (idx + 1) as u32
}

/// An open container whose child blocks are being collected.
enum Frame {
    Root(Vec<MdBlock>),
    Quote {
        line: u32,
        alert: Option<AlertKind>,
        blocks: Vec<MdBlock>,
    },
    List {
        line: u32,
        start: Option<u64>,
        items: Vec<MdListItem>,
    },
    Item {
        checked: Option<bool>,
        blocks: Vec<MdBlock>,
    },
}

/// The block whose inline content is being collected.
enum Leaf {
    Heading {
        line: u32,
        level: u8,
    },
    Paragraph {
        line: u32,
    },
    Code {
        line: u32,
        lang: Option<String>,
    },
    Html {
        line: u32,
    },
    /// A table cell; cells are collected into `Builder::table`.
    Cell,
}

#[derive(Default)]
struct TableState {
    line: u32,
    aligns: Vec<MdAlign>,
    head: Vec<Vec<MdSpan>>,
    rows: Vec<Vec<Vec<MdSpan>>>,
    row: Vec<Vec<MdSpan>>,
    in_head: bool,
}

struct Builder {
    frames: Vec<Frame>,
    leaf: Option<Leaf>,
    spans: Vec<MdSpan>,
    raw: String,
    table: Option<TableState>,
    bold: u32,
    italic: u32,
    strike: u32,
    links: Vec<String>,
    images: Vec<String>,
    /// Container starts skipped because they were nested past [`MAX_MARKDOWN_NESTING`].
    folded: usize,
    /// Web addresses written out in the text become links.
    bare_urls: bool,
    /// The raw HTML in the spans being collected, by span and bytes of its text, in order:
    /// nothing in it is read as anything, an address included.
    inert: Vec<(usize, Range<usize>)>,
}

impl Default for Builder {
    fn default() -> Self {
        Self {
            frames: vec![Frame::Root(Vec::new())],
            leaf: None,
            spans: Vec::new(),
            raw: String::new(),
            table: None,
            bold: 0,
            italic: 0,
            strike: 0,
            links: Vec::new(),
            images: Vec::new(),
            folded: 0,
            bare_urls: false,
            inert: Vec::new(),
        }
    }
}

impl Builder {
    /// The block quote that was just opened is an alert of `kind`.
    fn open_quote_is(&mut self, kind: AlertKind) {
        if let Some(Frame::Quote { alert, .. }) = self.frames.last_mut() {
            *alert = Some(kind);
        }
    }

    fn event(&mut self, event: Event<'_>, line: u32) {
        match event {
            Event::Start(tag) => self.start(tag, line),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => self.text(&text, line),
            Event::Code(code) => {
                self.ensure_leaf(line);
                let mut span = self.styled(code.to_string());
                span.code = true;
                self.spans.push(span);
            }
            Event::SoftBreak => self.text(" ", line),
            Event::HardBreak => {
                if let Some(last) = self.spans.last_mut() {
                    last.hard_break = true;
                }
            }
            Event::Rule => self.push_block(MdBlock {
                line,
                kind: MdBlockKind::Rule,
            }),
            Event::TaskListMarker(done) => {
                if let Some(Frame::Item { checked, .. }) = self.frames.last_mut() {
                    *checked = Some(done);
                }
            }
            Event::Html(html) => {
                if !matches!(self.leaf, Some(Leaf::Html { .. })) {
                    self.close_leaf();
                    self.leaf = Some(Leaf::Html { line });
                }
                self.raw.push_str(&html);
            }
            Event::InlineHtml(html) => {
                self.text(&html, line);
                // It was added to the last span, as its end.
                if let Some((index, last)) = self.spans.iter().enumerate().next_back() {
                    let end = last.text.len();
                    self.inert
                        .push((index, end.saturating_sub(html.len())..end));
                }
            }
            Event::FootnoteReference(name) => self.text(&format!("[^{name}]"), line),
            Event::InlineMath(math) | Event::DisplayMath(math) => self.text(&math, line),
        }
    }

    fn start(&mut self, tag: Tag<'_>, line: u32) {
        match tag {
            Tag::Paragraph => self.open_leaf(Leaf::Paragraph { line }),
            Tag::Heading { level, .. } => self.open_leaf(Leaf::Heading {
                line,
                level: heading_level(level),
            }),
            Tag::CodeBlock(kind) => {
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split([' ', ',', '\t'])
                        .next()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    CodeBlockKind::Indented => None,
                };
                self.open_leaf(Leaf::Code { line, lang });
            }
            Tag::HtmlBlock => self.open_leaf(Leaf::Html { line }),
            Tag::BlockQuote(_) => self.open_container(Frame::Quote {
                line,
                alert: None,
                blocks: Vec::new(),
            }),
            Tag::List(start) => self.open_container(Frame::List {
                line,
                start,
                items: Vec::new(),
            }),
            Tag::Item => {
                if self.folded == 0 {
                    self.close_leaf();
                    self.frames.push(Frame::Item {
                        checked: None,
                        blocks: Vec::new(),
                    });
                } else {
                    // An item of a folded list: keep its text apart from its siblings.
                    self.close_leaf();
                }
            }
            Tag::FootnoteDefinition(name) => {
                self.open_leaf(Leaf::Paragraph { line });
                self.spans.push(MdSpan::plain(format!("[^{name}]: ")));
            }
            Tag::Table(aligns) => {
                self.close_leaf();
                self.table = Some(TableState {
                    line,
                    aligns: aligns.iter().map(|a| alignment(*a)).collect(),
                    ..TableState::default()
                });
            }
            Tag::TableHead => {
                if let Some(table) = &mut self.table {
                    table.in_head = true;
                }
            }
            Tag::TableRow => {}
            Tag::TableCell => {
                self.spans.clear();
                self.leaf = Some(Leaf::Cell);
            }
            Tag::Emphasis => self.italic += 1,
            Tag::Strong => self.bold += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link { dest_url, .. } => {
                self.ensure_leaf(line);
                self.links.push(dest_url.to_string());
            }
            Tag::Image { dest_url, .. } => {
                self.ensure_leaf(line);
                self.images.push(dest_url.to_string());
            }
            Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::MetadataBlock(_)
            | Tag::Superscript
            | Tag::Subscript => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph
            | TagEnd::Heading(_)
            | TagEnd::CodeBlock
            | TagEnd::HtmlBlock
            | TagEnd::FootnoteDefinition => self.close_leaf(),
            TagEnd::BlockQuote(_) | TagEnd::List(_) => self.close_container(),
            TagEnd::Item => {
                self.close_leaf();
                if self.folded == 0
                    && matches!(self.frames.last(), Some(Frame::Item { .. }))
                    && let Some(Frame::Item { checked, blocks }) = self.frames.pop()
                    && let Some(Frame::List { items, .. }) = self.frames.last_mut()
                {
                    items.push(MdListItem { checked, blocks });
                }
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.spans);
                let cell = self.linked(cell);
                self.leaf = None;
                if let Some(table) = &mut self.table {
                    table.row.push(cell);
                }
            }
            TagEnd::TableHead => {
                if let Some(table) = &mut self.table {
                    table.head = std::mem::take(&mut table.row);
                    table.in_head = false;
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut table.row);
                    table.rows.push(row);
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.push_block(MdBlock {
                        line: table.line,
                        kind: MdBlockKind::Table {
                            aligns: table.aligns,
                            head: table.head,
                            rows: table.rows,
                        },
                    });
                }
            }
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link => {
                self.links.pop();
            }
            TagEnd::Image => {
                // An image with no alt text still has to show up as something.
                if let Some(src) = self.images.pop()
                    && !self
                        .spans
                        .last()
                        .is_some_and(|s| s.image.as_deref() == Some(src.as_str()))
                {
                    let mut span = self.styled(String::new());
                    span.image = Some(src);
                    self.spans.push(span);
                }
            }
            TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::MetadataBlock(_)
            | TagEnd::Superscript
            | TagEnd::Subscript => {}
        }
    }

    fn text(&mut self, text: &str, line: u32) {
        match self.leaf {
            Some(Leaf::Code { .. } | Leaf::Html { .. }) => self.raw.push_str(text),
            _ => {
                self.ensure_leaf(line);
                let span = self.styled(text.to_string());
                match self.spans.last_mut() {
                    Some(last) if same_style(last, &span) && !last.hard_break => {
                        last.text.push_str(text);
                    }
                    _ => self.spans.push(span),
                }
            }
        }
    }

    fn styled(&self, text: String) -> MdSpan {
        MdSpan {
            text,
            bold: self.bold > 0,
            italic: self.italic > 0,
            strike: self.strike > 0,
            code: false,
            link: self.links.last().cloned(),
            image: self.images.last().cloned(),
            hard_break: false,
        }
    }

    /// `spans`, the spans collected last, with the web addresses written out in their text as
    /// links to themselves, when this document is read that way. Text that is code, a link,
    /// an image or raw HTML stays as it is.
    fn linked(&mut self, spans: Vec<MdSpan>) -> Vec<MdSpan> {
        let inert = std::mem::take(&mut self.inert);
        if !self.bare_urls {
            return spans;
        }
        let mut inert = inert.into_iter().peekable();
        let mut out = Vec::with_capacity(spans.len());
        for (index, mut span) in spans.into_iter().enumerate() {
            let plain = !span.code && span.link.is_none() && span.image.is_none();
            let mut urls = if plain {
                urls_in_text(&span.text)
            } else {
                Vec::new()
            };
            // Both are in the order of the text, so one walk tells which addresses are HTML.
            let mut html: Vec<Range<usize>> = Vec::new();
            while let Some((_, range)) = inert.next_if(|(of, _)| *of <= index) {
                html.push(range);
            }
            let mut html = html.into_iter().peekable();
            urls.retain(|url| {
                while html.next_if(|range| range.end <= url.start).is_some() {}
                html.peek().is_none_or(|range| range.start >= url.end)
            });
            if urls.is_empty() {
                out.push(span);
                continue;
            }
            let text = std::mem::take(&mut span.text);
            let hard_break = std::mem::take(&mut span.hard_break);
            let mut piece = |range: Range<usize>, linked: bool| {
                if !range.is_empty() {
                    let text = text[range].to_string();
                    out.push(MdSpan {
                        link: linked.then(|| text.clone()),
                        text,
                        ..span.clone()
                    });
                }
            };
            let mut at = 0;
            for url in urls {
                piece(at..url.start, false);
                piece(url.clone(), true);
                at = url.end;
            }
            piece(at..text.len(), false);
            if let Some(last) = out.last_mut() {
                last.hard_break = hard_break;
            }
        }
        out
    }

    /// Inline content outside any block (a tight list item's text) opens a paragraph.
    fn ensure_leaf(&mut self, line: u32) {
        if self.leaf.is_none() {
            self.leaf = Some(Leaf::Paragraph { line });
        }
    }

    fn open_leaf(&mut self, leaf: Leaf) {
        self.close_leaf();
        self.leaf = Some(leaf);
    }

    fn close_leaf(&mut self) {
        let Some(leaf) = self.leaf.take() else {
            return;
        };
        let spans = std::mem::take(&mut self.spans);
        let raw = std::mem::take(&mut self.raw);
        let spans = match leaf {
            Leaf::Heading { .. } | Leaf::Paragraph { .. } => self.linked(spans),
            Leaf::Code { .. } | Leaf::Html { .. } | Leaf::Cell => spans,
        };
        let block = match leaf {
            Leaf::Heading { line, level } => MdBlock {
                line,
                kind: MdBlockKind::Heading { level, text: spans },
            },
            Leaf::Paragraph { line } => {
                if spans
                    .iter()
                    .all(|s| s.text.trim().is_empty() && s.image.is_none())
                {
                    return;
                }
                MdBlock {
                    line,
                    kind: MdBlockKind::Paragraph { text: spans },
                }
            }
            Leaf::Code { line, lang } => MdBlock {
                line,
                kind: MdBlockKind::CodeBlock {
                    lang,
                    code: raw.strip_suffix('\n').unwrap_or(&raw).to_string(),
                },
            },
            Leaf::Html { line } => MdBlock {
                line,
                kind: MdBlockKind::Html {
                    text: raw.trim_end().to_string(),
                },
            },
            Leaf::Cell => {
                self.spans = spans;
                self.leaf = Some(Leaf::Cell);
                return;
            }
        };
        self.push_block(block);
    }

    fn open_container(&mut self, frame: Frame) {
        self.close_leaf();
        if self.folded > 0 || self.frames.len() > MAX_MARKDOWN_NESTING {
            self.folded += 1;
        } else {
            self.frames.push(frame);
        }
    }

    fn close_container(&mut self) {
        self.close_leaf();
        if self.folded > 0 {
            self.folded -= 1;
            return;
        }
        let block = match self.frames.pop() {
            Some(Frame::Quote {
                line,
                alert,
                blocks,
            }) => MdBlock {
                line,
                kind: MdBlockKind::Quote { alert, blocks },
            },
            Some(Frame::List { line, start, items }) => MdBlock {
                line,
                kind: MdBlockKind::List { start, items },
            },
            Some(other) => {
                // Unbalanced input: put the frame back and keep what was collected.
                self.frames.push(other);
                return;
            }
            None => return,
        };
        self.push_block(block);
    }

    fn push_block(&mut self, block: MdBlock) {
        match self.frames.last_mut() {
            Some(
                Frame::Root(blocks) | Frame::Quote { blocks, .. } | Frame::Item { blocks, .. },
            ) => {
                blocks.push(block);
            }
            Some(Frame::List { items, .. }) => {
                // A block directly inside a list (only reachable when its item was folded).
                items.push(MdListItem {
                    checked: None,
                    blocks: vec![block],
                });
            }
            None => {}
        }
    }

    fn finish(mut self) -> MarkdownDoc {
        self.close_leaf();
        self.folded = 0;
        while self.frames.len() > 1 {
            match self.frames.pop() {
                Some(Frame::Item { checked, blocks }) => {
                    if let Some(Frame::List { items, .. }) = self.frames.last_mut() {
                        items.push(MdListItem { checked, blocks });
                    }
                }
                Some(Frame::Quote {
                    line,
                    alert,
                    blocks,
                }) => self.push_block(MdBlock {
                    line,
                    kind: MdBlockKind::Quote { alert, blocks },
                }),
                Some(Frame::List { line, start, items }) => self.push_block(MdBlock {
                    line,
                    kind: MdBlockKind::List { start, items },
                }),
                Some(Frame::Root(_)) | None => break,
            }
        }
        match self.frames.pop() {
            Some(Frame::Root(blocks)) => MarkdownDoc {
                front_matter: None,
                blocks,
            },
            _ => MarkdownDoc::default(),
        }
    }
}

fn same_style(a: &MdSpan, b: &MdSpan) -> bool {
    a.bold == b.bold
        && a.italic == b.italic
        && a.strike == b.strike
        && a.code == b.code
        && a.link == b.link
        && a.image == b.image
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn alignment(align: Alignment) -> MdAlign {
    match align {
        Alignment::None | Alignment::Left => MdAlign::Left,
        Alignment::Center => MdAlign::Center,
        Alignment::Right => MdAlign::Right,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(spans: &[MdSpan]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn plain_text_is_shown_as_written() {
        let doc = plain_text_doc("# not a heading\n[x](y) *z*\n\n\nsecond   \n");
        assert_eq!(doc.blocks.len(), 2);
        let MdBlockKind::Paragraph { text } = &doc.blocks[0].kind else {
            panic!("{doc:?}");
        };
        assert_eq!(text[0].text, "# not a heading");
        assert!(text[0].hard_break);
        assert_eq!(text[1].text, "[x](y) *z*");
        assert!(text.iter().all(|s| s.link.is_none() && !s.italic));
        assert_eq!(doc.blocks[1].line, 5);
        assert_eq!(plain_text_doc("\n \n"), MarkdownDoc::default());
    }

    #[test]
    fn a_file_gives_its_front_matter_apart_from_its_blocks() {
        let source = "---\nname: verify\ndescription: Checks things.\n---\n\n# Verify\n\nBody\n";
        let doc = parse_markdown_file(source);
        let front_matter = doc.front_matter.as_ref().expect("front matter");
        assert_eq!(
            front_matter
                .properties
                .iter()
                .map(|p| p.key.as_str())
                .collect::<Vec<_>>(),
            ["name", "description"]
        );
        // No rule from the opening line and no heading from the closing one.
        assert_eq!(doc.blocks.len(), 2);
        let MdBlockKind::Heading { level, text } = &doc.blocks[0].kind else {
            panic!("{:?}", doc.blocks);
        };
        assert_eq!((*level, text_of(text).as_str()), (1, "Verify"));
        assert!(matches!(doc.blocks[1].kind, MdBlockKind::Paragraph { .. }));
        // Lines are those of the file, so the preview opens and closes at the right place.
        assert_eq!((doc.blocks[0].line, doc.blocks[1].line), (6, 8));

        // Front matter and nothing else.
        let only = parse_markdown_file("+++\ntitle = \"x\"\n+++");
        assert!(only.front_matter.is_some() && only.blocks.is_empty());
    }

    #[test]
    fn a_file_without_front_matter_parses_as_it_always_did() {
        for source in [
            "# Title\n\nBody\n",
            // A horizontal rule on the first line, with more rules below.
            "---\n\n# Title\n\n---\n\nBody\n",
            "---\n",
            "---\n---\n",
            "***\ntext\n***\n",
            // An opening line that is never closed.
            "---\nname: verify\n\n# Title\n",
            "+++\ntitle = 1\n\n# Title\n",
            // Front matter that is not on the first line.
            "\n---\nname: verify\n---\n",
            "Intro\n\n---\nname: verify\n---\n",
            "",
        ] {
            let doc = parse_markdown_file(source);
            assert_eq!(doc, parse_markdown(source), "{source:?}");
            assert!(doc.front_matter.is_none(), "{source:?}");
        }
    }

    #[test]
    fn only_the_file_entry_point_looks_for_front_matter() {
        let source = "---\nname: verify\n---\n\nBody\n";
        let doc = parse_markdown(source);
        assert!(doc.front_matter.is_none());
        // What CommonMark makes of it: a rule, then a heading underlined by the second line.
        assert_eq!(doc.blocks[0].kind, MdBlockKind::Rule);
        assert!(matches!(
            doc.blocks[1].kind,
            MdBlockKind::Heading { level: 2, .. }
        ));
        assert!(parse_markdown_file(source).front_matter.is_some());
    }

    #[test]
    fn parses_headings_paragraphs_and_inline_styles() {
        let doc = parse_markdown(
            "# Title\n\nSome **bold**, *italic*, ~~gone~~ and `code` text\nwrapped here.\n",
        );
        assert_eq!(doc.blocks.len(), 2);
        assert_eq!(doc.blocks[0].line, 1);
        let MdBlockKind::Heading { level, text } = &doc.blocks[0].kind else {
            panic!("expected a heading");
        };
        assert_eq!((*level, text_of(text).as_str()), (1, "Title"));

        assert_eq!(doc.blocks[1].line, 3);
        let MdBlockKind::Paragraph { text } = &doc.blocks[1].kind else {
            panic!("expected a paragraph");
        };
        assert_eq!(
            text_of(text),
            "Some bold, italic, gone and code text wrapped here."
        );
        assert!(text.iter().any(|s| s.bold && s.text == "bold"));
        assert!(text.iter().any(|s| s.italic && s.text == "italic"));
        assert!(text.iter().any(|s| s.strike && s.text == "gone"));
        assert!(text.iter().any(|s| s.code && s.text == "code"));
    }

    #[test]
    fn parses_lists_with_task_markers_and_nesting() {
        let doc = parse_markdown(
            "- [x] done\n- [ ] todo\n- plain\n  1. first\n  2. second\n\n3. three\n4. four\n",
        );
        assert_eq!(doc.blocks.len(), 2);
        let MdBlockKind::List { start, items } = &doc.blocks[0].kind else {
            panic!("expected a list");
        };
        assert_eq!(*start, None);
        assert_eq!(
            items.iter().map(|i| i.checked).collect::<Vec<_>>(),
            vec![Some(true), Some(false), None]
        );
        let MdBlockKind::List {
            start: inner_start,
            items: inner,
        } = &items[2].blocks[1].kind
        else {
            panic!("expected a nested list, got {:?}", items[2].blocks);
        };
        assert_eq!((*inner_start, inner.len()), (Some(1), 2));
        assert_eq!(items[2].blocks[1].line, 4);

        let MdBlockKind::List { start, items } = &doc.blocks[1].kind else {
            panic!("expected an ordered list");
        };
        assert_eq!((*start, items.len()), (Some(3), 2));
        assert_eq!(doc.blocks[1].line, 7);
    }

    #[test]
    fn parses_fenced_code_with_its_language() {
        let doc = parse_markdown("```rust,ignore\nfn main() {}\n\nlet x = 1;\n```\n\n    plain\n");
        let MdBlockKind::CodeBlock { lang, code } = &doc.blocks[0].kind else {
            panic!("expected code");
        };
        assert_eq!(lang.as_deref(), Some("rust"));
        assert_eq!(code, "fn main() {}\n\nlet x = 1;");
        let MdBlockKind::CodeBlock { lang, code } = &doc.blocks[1].kind else {
            panic!("expected indented code");
        };
        assert_eq!((lang.as_deref(), code.as_str()), (None, "plain"));
        assert_eq!(doc.blocks[1].line, 7);
    }

    #[test]
    fn parses_tables_with_alignment() {
        let doc =
            parse_markdown("| Name | Size |\n|:-----|-----:|\n| a.png | **12** |\n| b | 3 |\n");
        let MdBlockKind::Table { aligns, head, rows } = &doc.blocks[0].kind else {
            panic!("expected a table, got {:?}", doc.blocks);
        };
        assert_eq!(aligns, &[MdAlign::Left, MdAlign::Right]);
        assert_eq!(
            head.iter().map(|c| text_of(c)).collect::<Vec<_>>(),
            ["Name", "Size"]
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(text_of(&rows[0][0]), "a.png");
        assert!(rows[0][1][0].bold);
    }

    #[test]
    fn parses_quotes_rules_links_and_images() {
        let doc = parse_markdown(
            "> quoted **text**\n>\n> - item\n\n---\n\nSee [the docs](docs/guide.md) and ![Logo](assets/logo.png).\n",
        );
        let MdBlockKind::Quote { alert, blocks } = &doc.blocks[0].kind else {
            panic!("expected a quote");
        };
        assert_eq!(*alert, None);
        assert_eq!(blocks.len(), 2);
        assert!(matches!(blocks[1].kind, MdBlockKind::List { .. }));
        assert_eq!(doc.blocks[1].kind, MdBlockKind::Rule);
        assert_eq!(doc.blocks[1].line, 5);

        let MdBlockKind::Paragraph { text } = &doc.blocks[2].kind else {
            panic!("expected a paragraph");
        };
        let link = text.iter().find(|s| s.link.is_some()).unwrap();
        assert_eq!(
            (link.text.as_str(), link.link.as_deref()),
            ("the docs", Some("docs/guide.md"))
        );
        let image = text.iter().find(|s| s.image.is_some()).unwrap();
        assert_eq!(
            (image.text.as_str(), image.image.as_deref()),
            ("Logo", Some("assets/logo.png"))
        );
    }

    #[test]
    fn an_image_without_alt_text_still_yields_a_span() {
        let doc = parse_markdown("![](shot.png)\n");
        let MdBlockKind::Paragraph { text } = &doc.blocks[0].kind else {
            panic!("expected a paragraph, got {:?}", doc.blocks);
        };
        assert_eq!(text[0].image.as_deref(), Some("shot.png"));
    }

    #[test]
    fn raw_html_stays_inert_text() {
        let doc = parse_markdown(
            "<script>alert(1)</script>\n\nInline <img src=\"https://example.com/x.png\"> tag.\n",
        );
        assert_eq!(
            doc.blocks[0].kind,
            MdBlockKind::Html {
                text: "<script>alert(1)</script>".to_string()
            }
        );
        let MdBlockKind::Paragraph { text } = &doc.blocks[1].kind else {
            panic!("expected a paragraph");
        };
        assert!(text.iter().all(|s| s.image.is_none() && s.link.is_none()));
        assert!(text_of(text).contains("<img src="));
    }

    #[test]
    fn a_web_address_written_out_in_a_file_is_a_link_to_itself() {
        let links = |source: &str| {
            let mut out = Vec::new();
            links_of(&parse_markdown(source).blocks, &mut out);
            out
        };
        let itself = |url: &str| (url.to_string(), url.to_string());
        assert_eq!(
            links("See https://example.com/a_b_c?x=1, then http://example.com/b.\n"),
            [
                itself("https://example.com/a_b_c?x=1"),
                itself("http://example.com/b")
            ]
        );
        // In a heading, a list, a table cell and an alert.
        assert_eq!(
            links(
                "# At https://example.com/h\n\n- https://example.com/l\n\n| a |\n|---|\n| https://example.com/t |\n\n> [!NOTE]\n> https://example.com/n\n"
            ),
            [
                itself("https://example.com/h"),
                itself("https://example.com/l"),
                itself("https://example.com/t"),
                itself("https://example.com/n")
            ]
        );
        // The style of the text around it is kept, and a hard break stays at the end.
        let doc = parse_markdown("**bold https://example.com/x end**  \nnext\n");
        let MdBlockKind::Paragraph { text } = &doc.blocks[0].kind else {
            panic!("expected a paragraph");
        };
        let shown: Vec<(&str, bool, bool, bool)> = text
            .iter()
            .map(|s| (s.text.as_str(), s.bold, s.link.is_some(), s.hard_break))
            .collect();
        assert_eq!(
            shown,
            [
                ("bold ", true, false, false),
                ("https://example.com/x", true, true, false),
                (" end", true, false, true),
                ("next", false, false, false)
            ]
        );

        // Not an address, or not text: nothing is linked.
        for source in [
            "example.com and www.example.com\n",
            "xhttps://example.com/in-a-word\n",
            "ftp://example.com/x file:///etc/passwd javascript:alert(1)\n",
            "`https://example.com/code`\n",
            "```\nhttps://example.com/block\n```\n",
            "    https://example.com/indented\n",
            "<a href=\"https://example.com/html\">x</a>\n",
            "<div>\nhttps://example.com/html-block\n</div>\n",
        ] {
            assert_eq!(links(source), [], "{source:?}");
        }
        // A link the author wrote is that link, and nothing inside it is another.
        assert_eq!(
            links("[https://example.com/shown](https://example.com/real)\n"),
            [(
                "https://example.com/shown".to_string(),
                "https://example.com/real".to_string()
            )]
        );
        assert_eq!(
            links("![https://example.com/alt](pic.png)\n"),
            [],
            "the alt text of an image is not a link"
        );

        // Text whose links are written out already is not searched for more.
        let mut out = Vec::new();
        let doc = parse_markdown_with("https://example.com/left-as-text\n", file_options());
        links_of(&doc.blocks, &mut out);
        assert_eq!(out, []);
    }

    #[test]
    fn many_addresses_and_tags_on_one_line_are_read_in_time_proportional_to_its_size() {
        let size = 256 * 1024;
        let fill = |unit: &str| unit.repeat(size / unit.len());
        for source in [
            fill("https://e.x/a "),
            fill("<b>https://e.x/a</b> "),
            fill("<b> "),
            fill("https://"),
            fill("h"),
            fill("http://a<i>"),
        ] {
            let started = std::time::Instant::now();
            let doc = parse_markdown(&source);
            assert!(
                started.elapsed() < std::time::Duration::from_secs(5),
                "{} bytes starting {:?} took {:?}",
                source.len(),
                &source[..12],
                started.elapsed()
            );
            assert!(!doc.blocks.is_empty());
        }
    }

    #[test]
    fn an_emoji_shortcode_is_its_emoji_wherever_markdown_is_read() {
        let source =
            "# :memo: Notes\n\n:rocket: shipped, `:rocket:` not.\n\n> [!TIP]\n> :bulb: idea\n";
        let doc = parse_markdown(source);
        let MdBlockKind::Heading { text, .. } = &doc.blocks[0].kind else {
            panic!("expected a heading");
        };
        assert_eq!(text_of(text), "📝 Notes");
        let MdBlockKind::Paragraph { text } = &doc.blocks[1].kind else {
            panic!("expected a paragraph");
        };
        assert_eq!(text_of(text), "🚀 shipped, :rocket: not.");
        // Lines are the lines of the file.
        assert_eq!(
            doc.blocks.iter().map(|b| b.line).collect::<Vec<_>>(),
            [1, 3, 5]
        );
        // The pieces a renderer of Markdown text gets show the same emoji.
        let segments = alert_segments(source);
        assert_eq!(
            segments,
            [
                MdSegment::Markdown("# 📝 Notes\n\n🚀 shipped, `:rocket:` not.\n\n".to_string()),
                MdSegment::Alert {
                    kind: AlertKind::Tip,
                    body: "💡 idea\n".to_string()
                }
            ]
        );
        // Without alerts the one piece is the text with its emoji, and without either it is
        // the text itself.
        assert_eq!(
            alert_segments("done :tada:\n"),
            [MdSegment::Markdown("done 🎉\n".to_string())]
        );
        assert_eq!(
            alert_segments("at 10:30:45, a::b\n"),
            [MdSegment::Markdown("at 10:30:45, a::b\n".to_string())]
        );
    }

    #[test]
    fn hard_breaks_are_kept() {
        let doc = parse_markdown("one  \ntwo\n");
        let MdBlockKind::Paragraph { text } = &doc.blocks[0].kind else {
            panic!("expected a paragraph");
        };
        assert!(text[0].hard_break);
        assert_eq!(text[1].text, "two");
    }

    #[test]
    fn nesting_past_the_bound_is_folded_not_dropped() {
        let depth = MAX_MARKDOWN_NESTING * 4;
        let source = format!("{} deep text\n", ">".repeat(depth));
        let doc = parse_markdown(&source);

        fn measure(blocks: &[MdBlock]) -> (usize, bool) {
            let mut deepest = 0;
            let mut found = false;
            for block in blocks {
                match &block.kind {
                    MdBlockKind::Quote { blocks, .. } => {
                        let (d, f) = measure(blocks);
                        deepest = deepest.max(d + 1);
                        found |= f;
                    }
                    MdBlockKind::Paragraph { text } => {
                        found |= text.iter().any(|s| s.text.contains("deep text"));
                    }
                    _ => {}
                }
            }
            (deepest, found)
        }
        let (deepest, found) = measure(&doc.blocks);
        assert!(deepest <= MAX_MARKDOWN_NESTING, "depth {deepest}");
        assert!(found, "the innermost text survives folding");
    }

    /// The alert a block is, and the text of its blocks.
    fn alert_of(block: &MdBlock) -> (Option<AlertKind>, String) {
        let MdBlockKind::Quote { alert, blocks } = &block.kind else {
            panic!("expected a quote, got {block:?}");
        };
        (*alert, all_text(blocks))
    }

    /// The text of `blocks`, one block after another with a `|` between them.
    fn all_text(blocks: &[MdBlock]) -> String {
        let mut out: Vec<String> = Vec::new();
        for block in blocks {
            out.push(match &block.kind {
                MdBlockKind::Heading { text, .. } | MdBlockKind::Paragraph { text } => {
                    text_of(text)
                }
                MdBlockKind::CodeBlock { code, .. } => code.clone(),
                MdBlockKind::List { items, .. } => items
                    .iter()
                    .map(|item| all_text(&item.blocks))
                    .collect::<Vec<_>>()
                    .join(","),
                MdBlockKind::Quote { blocks, .. } => format!("> {}", all_text(blocks)),
                MdBlockKind::Table { .. } => "table".to_string(),
                MdBlockKind::Rule => "---".to_string(),
                MdBlockKind::Html { text } => text.clone(),
            });
        }
        out.join("|")
    }

    #[test]
    fn the_five_alert_kinds_are_read_without_regard_to_case() {
        for (marker, kind) in [
            ("[!NOTE]", AlertKind::Note),
            ("[!TIP]", AlertKind::Tip),
            ("[!IMPORTANT]", AlertKind::Important),
            ("[!WARNING]", AlertKind::Warning),
            ("[!CAUTION]", AlertKind::Caution),
            ("[!note]", AlertKind::Note),
            ("[!Tip]", AlertKind::Tip),
            ("[!iMpOrTaNt]", AlertKind::Important),
        ] {
            let doc = parse_markdown(&format!("> {marker}\n> Useful **text**\n> on two lines.\n"));
            assert_eq!(doc.blocks.len(), 1, "{marker}");
            // The marker line is not part of what the alert says.
            assert_eq!(
                alert_of(&doc.blocks[0]),
                (Some(kind), "Useful text on two lines.".to_string()),
                "{marker}"
            );
        }
        assert_eq!(
            AlertKind::ALL.map(AlertKind::title),
            ["Note", "Tip", "Important", "Warning", "Caution"]
        );
    }

    #[test]
    fn the_sample_document_has_every_kind_and_the_quotes_that_are_none() {
        let doc = parse_markdown(SAMPLE_ALERTS);
        let alerts: Vec<AlertKind> = doc
            .blocks
            .iter()
            .filter_map(|block| match &block.kind {
                MdBlockKind::Quote { alert, .. } => *alert,
                _ => None,
            })
            .collect();
        assert_eq!(alerts, AlertKind::ALL);
        let quotes = doc
            .blocks
            .iter()
            .filter(|b| matches!(b.kind, MdBlockKind::Quote { alert: None, .. }))
            .count();
        assert_eq!(quotes, 2);
        assert_eq!(
            blocks_of_segments(&alert_segments(SAMPLE_ALERTS)),
            without_lines(&doc.blocks)
        );
        // The colours and marks of the kinds are looked up by their place in `ALL`.
        for (i, kind) in AlertKind::ALL.into_iter().enumerate() {
            assert_eq!(kind as usize, i);
        }
    }

    #[test]
    fn anything_else_on_the_marker_line_leaves_an_ordinary_quote() {
        for (source, shown) in [
            (
                "> [!NOTE] text on the line\n> more\n",
                "[!NOTE] text on the line more",
            ),
            ("> [!NOTE]]\n> x\n", "[!NOTE]] x"),
            // Not one of the five kinds.
            ("> [!DANGER]\n> x\n", "[!DANGER] x"),
            ("> [!NOTES]\n> x\n", "[!NOTES] x"),
            ("> [!]\n> x\n", "[!] x"),
            ("> [! NOTE]\n> x\n", "[! NOTE] x"),
            ("> [NOTE]\n> x\n", "[NOTE] x"),
            // The marker is not on the quote's first line.
            ("> intro\n> [!NOTE]\n> x\n", "intro [!NOTE] x"),
            ("> \n> [!NOTE]\n> x\n", "[!NOTE] x"),
            // Escaped, it is text.
            ("> \\[!NOTE]\n> x\n", "[!NOTE] x"),
        ] {
            let doc = parse_markdown(source);
            assert_eq!(
                alert_of(&doc.blocks[0]),
                (None, shown.to_string()),
                "{source:?}"
            );
            assert!(
                matches!(alert_segments(source).as_slice(), [MdSegment::Markdown(text)] if text == source),
                "{source:?}"
            );
        }
        // Indented as code inside the quote, it is code.
        let doc = parse_markdown(">      [!NOTE]\n");
        let MdBlockKind::Quote { alert, blocks } = &doc.blocks[0].kind else {
            panic!("{doc:?}");
        };
        assert_eq!(*alert, None);
        assert!(matches!(blocks[0].kind, MdBlockKind::CodeBlock { .. }));
    }

    #[test]
    fn the_marker_may_be_indented_and_followed_by_spaces() {
        for source in [
            ">[!NOTE]\n>x\n",
            "   > [!NOTE]\n   > x\n",
            ">    [!NOTE]\n> x\n",
            "> [!NOTE]   \n> x\n",
            // Two spaces at the end of a line are a hard break, which goes with the marker.
            "> [!NOTE]  \n> x\n",
            "> [!NOTE]\r\n> x\r\n",
            // A quote can interrupt a paragraph.
            "> [!NOTE]\nx\n",
        ] {
            let doc = parse_markdown(source);
            let last = doc.blocks.last().expect("a block");
            assert_eq!(
                alert_of(last),
                (Some(AlertKind::Note), "x".to_string()),
                "{source:?}"
            );
        }
        let doc = parse_markdown("text\n> [!TIP]\n> x\n");
        assert_eq!(doc.blocks.len(), 2);
        assert_eq!(alert_of(&doc.blocks[1]).0, Some(AlertKind::Tip));
    }

    #[test]
    fn an_alert_holds_any_blocks() {
        let doc = parse_markdown(
            "> [!WARNING]\n> - one\n> - two\n>\n> ```sh\n> rm -rf x\n> ```\n>\n> > quoted\n\nafter\n",
        );
        assert_eq!(doc.blocks.len(), 2);
        assert_eq!(
            alert_of(&doc.blocks[0]),
            (
                Some(AlertKind::Warning),
                "one,two|rm -rf x|> quoted".to_string()
            )
        );
        let MdBlockKind::Quote { blocks, .. } = &doc.blocks[0].kind else {
            unreachable!()
        };
        // Lines are still lines of the source.
        assert_eq!(
            blocks.iter().map(|b| b.line).collect::<Vec<_>>(),
            vec![2, 5, 9]
        );
        // Text that carries on the marker's paragraph is on the line under the marker.
        let doc = parse_markdown("intro\n\n> [!NOTE]\n> text\n> more\n");
        let MdBlockKind::Quote { blocks, .. } = &doc.blocks[1].kind else {
            unreachable!()
        };
        assert_eq!((doc.blocks[1].line, blocks[0].line), (3, 4));

        // The marker stands in a paragraph of its own: what follows is the alert's text.
        let doc = parse_markdown("> [!NOTE]\n>\n> text\n");
        assert_eq!(
            alert_of(&doc.blocks[0]),
            (Some(AlertKind::Note), "text".to_string())
        );
    }

    #[test]
    fn a_marker_with_nothing_under_it_is_an_ordinary_quote() {
        // As on the host: a callout needs something to say.
        for source in [
            "> [!NOTE]\n",
            "> [!NOTE]",
            "> [!NOTE]\n>\n",
            "> [!NOTE]\n> \n>\n",
            "> [!NOTE]\n\ntext\n",
        ] {
            let doc = parse_markdown(source);
            assert_eq!(
                alert_of(&doc.blocks[0]),
                (None, "[!NOTE]".to_string()),
                "{source:?}"
            );
            assert_eq!(
                alert_segments(source),
                vec![MdSegment::Markdown(source.to_string())],
                "{source:?}"
            );
        }
    }

    #[test]
    fn an_alert_inside_another_element_is_an_ordinary_quote() {
        for source in [
            // In a list item, bulleted and numbered.
            "- item\n\n  > [!NOTE]\n  > x\n",
            "- > [!NOTE]\n  > x\n",
            "1. > [!NOTE]\n   > x\n",
            // In another quote, an alert or not.
            "> > [!NOTE]\n> > x\n",
            "> [!TIP]\n> text\n>\n> > [!NOTE]\n> > x\n",
            // In a footnote.
            "[^1]: note\n\n    > [!NOTE]\n    > x\n",
        ] {
            let doc = parse_markdown(source);
            fn nested(
                blocks: &[MdBlock],
                depth: usize,
                out: &mut Vec<(usize, Option<AlertKind>, String)>,
            ) {
                for block in blocks {
                    match &block.kind {
                        MdBlockKind::Quote { alert, blocks } => {
                            out.push((depth, *alert, all_text(blocks)));
                            nested(blocks, depth + 1, out);
                        }
                        MdBlockKind::List { items, .. } => {
                            for item in items {
                                nested(&item.blocks, depth + 1, out);
                            }
                        }
                        _ => {}
                    }
                }
            }
            let mut quotes = Vec::new();
            nested(&doc.blocks, 0, &mut quotes);
            let inner = quotes.last().expect("a quote");
            // The innermost quote is no alert, and shows its first line as the text it is.
            assert_eq!(inner.1, None, "{source:?}");
            assert_eq!(inner.2, "[!NOTE] x", "{source:?}");
            assert!(
                quotes
                    .iter()
                    .all(|(depth, alert, _)| alert.is_none() || *depth == 0),
                "{source:?}: {quotes:?}"
            );
        }
    }

    #[test]
    fn a_marker_that_is_also_a_link_label_is_still_the_marker() {
        let doc = parse_markdown("> [!NOTE]\n> x\n\n[!NOTE]: https://example.com\n");
        assert_eq!(
            alert_of(&doc.blocks[0]),
            (Some(AlertKind::Note), "x".to_string())
        );
    }

    #[test]
    fn alerts_past_the_cap_are_ordinary_quotes() {
        let source = "> [!NOTE]\n> x\n\n".repeat(MAX_MARKDOWN_ALERTS + 3);
        let doc = parse_markdown(&source);
        let alerts = doc
            .blocks
            .iter()
            .filter(|b| alert_of(b).0.is_some())
            .count();
        assert_eq!(alerts, MAX_MARKDOWN_ALERTS);
        assert_eq!(
            alert_of(doc.blocks.last().unwrap()),
            (None, "[!NOTE] x".to_string())
        );
        let segments = alert_segments(&source);
        let callouts = segments
            .iter()
            .filter(|s| matches!(s, MdSegment::Alert { .. }))
            .count();
        assert_eq!(callouts, MAX_MARKDOWN_ALERTS);
        assert!(
            matches!(segments.last(), Some(MdSegment::Markdown(rest)) if rest.matches("[!NOTE]").count() == 3)
        );
    }

    /// `blocks` without their source lines, which a piece read on its own cannot know.
    fn without_lines(blocks: &[MdBlock]) -> Vec<MdBlock> {
        blocks
            .iter()
            .map(|block| MdBlock {
                line: 0,
                kind: match &block.kind {
                    MdBlockKind::Quote { alert, blocks } => MdBlockKind::Quote {
                        alert: *alert,
                        blocks: without_lines(blocks),
                    },
                    MdBlockKind::List { start, items } => MdBlockKind::List {
                        start: *start,
                        items: items
                            .iter()
                            .map(|item| MdListItem {
                                checked: item.checked,
                                blocks: without_lines(&item.blocks),
                            })
                            .collect(),
                    },
                    other => other.clone(),
                },
            })
            .collect()
    }

    /// What a renderer that draws the pieces one after another shows, as blocks: a piece of
    /// Markdown gives its blocks, an alert the quote it is.
    fn blocks_of_segments(segments: &[MdSegment]) -> Vec<MdBlock> {
        let mut out = Vec::new();
        for segment in segments {
            match segment {
                // A piece is read without alerts: there are none left in it but those past
                // the cap and those inside another element, which are quotes anyway.
                MdSegment::Markdown(text) => {
                    out.extend(without_lines(&parse_from_line_without_alerts(text)));
                }
                MdSegment::Alert { kind, body } => out.push(MdBlock {
                    line: 0,
                    kind: MdBlockKind::Quote {
                        alert: Some(*kind),
                        blocks: without_lines(&parse_from_line_without_alerts(body)),
                    },
                }),
            }
        }
        out
    }

    fn parse_from_line_without_alerts(source: &str) -> Vec<MdBlock> {
        let mut builder = Builder {
            bare_urls: true,
            ..Builder::default()
        };
        let line_starts = line_starts(source);
        for (event, range) in Parser::new_ext(source, file_options()).into_offset_iter() {
            builder.event(event, line_of(&line_starts, range.start));
        }
        builder.finish().blocks
    }

    /// Documents whose pieces must read as the whole does.
    const ALERT_DOCUMENTS: &[&str] = &[
        "# Title\n\n> [!NOTE]\n> Body with `code` and [a link](https://example.com).\n\nAfter.\n",
        "> [!TIP]\n> first\n\n> [!WARNING]\n> second\n> [!CAUTION]\n> third\n",
        "intro\n> [!NOTE]\n> x\nlazy line\n=====\n\nnext\n",
        "> [!NOTE]\n> text\n===\n",
        "> [!NOTE]\n> text\n   = not a heading\n",
        "> [!IMPORTANT]\n> - one\n>   - nested\n> - two\n>\n> 1. first\n> 2. second\n",
        "> [!CAUTION]\n> ```rust\n> fn main() {}\n> ```\n>\n>     indented code\n",
        "> [!NOTE]\n>> nested quote\n>> [!TIP]\n> back\n",
        "> [!NOTE]\n>\ttabbed\n>\t\tcode after a tab\n",
        "  > [!NOTE]\n  >\ttabbed under an indented mark\n   >  two spaces\n",
        "> [!NOTE]\n> | a | b |\n> |---|---|\n> | 1 | 2 |\n",
        "> [!NOTE]\n> - [x] done\n> - [ ] todo\n",
        "> [!NOTE]\n> # Heading\n> text  \n> hard break\n> ***\n",
        "> [!NOTE]\n> <div>\n> html\n> </div>\n",
        "- list\n\n> [!NOTE]\n> x\n\n- list\n",
        "> [!NOTE]\n> a\n\n> [!TIP]\n>\n> b\n",
        "> [!NOTE]\n> x",
        "text\n\n> [!NOTE]\n> x",
        // Lines without a mark that carry on a paragraph of the quote, and would be the
        // underline of a heading under that paragraph alone.
        "> [!NOTE]\n> first\n>\n> second\n--\nthird\n",
        "> [!NOTE]\n> first\n-\n> second\n  --  \n=\n",
        // A tab in a code block of the quote is a tab of the code.
        "> [!TIP]\n> ```make\n> all:\n> \tcc main.c\n> ```\n",
        "\n\n> [!NOTE]\n> x\n\n\n",
        "> [!NOTE]\r\n> crlf\r\n\r\nafter\r\n",
        // Reference definitions, wherever they stand, resolve in every piece.
        "See [the docs][d] and [x].\n\n> [!NOTE]\n> Read [the docs][d], [x] and [Y][].\n\nMore [docs][D].\n\n[d]: https://example.com/docs \"The docs\"\n[x]: <https://example.com/a b>\n[y]: https://example.com/y 'Why'\n",
        "> [!NOTE]\n> text\n>\n> [in]: https://example.com/in\n>\n> uses [out]\n\nuses [in]\n\n[out]: https://example.com/out\n",
        // The first definition of a label is the one that counts, in every piece.
        "[a]: https://example.com/first\n\n> [!NOTE]\n>\n> [a]: https://example.com/second\n>\n> [a]\n\n[a]: https://example.com/third\n\n[a]\n",
        // Indentation after the marker line means nothing: the line carries on a paragraph.
        "> [!NOTE]\n>      not code\n>      still not\n",
        "[a\\]b]: https://example.com/?q=1&amp;r=2&lt \"a \\\"title\\\" & more\"\n\n> [!TIP]\n> [a\\]b] [A\\]B][]\n",
        "[multi\nline]: https://example.com/m\n  \"title\n  on lines\"\n\n> [!NOTE]\n> [multi line]\n",
        // Emoji and addresses written out are the same in a piece as in the document.
        ":rocket: before https://example.com/a\n\n> [!TIP]\n> :bulb: **:warning: both** at https://example.com/b.\n\n:x: after `:x:`\n",
        "> [!NOTE]\n> :tada:\n",
    ];

    #[test]
    fn the_pieces_of_a_document_read_as_the_document_does() {
        for source in ALERT_DOCUMENTS {
            let whole = without_lines(&parse_markdown(source).blocks);
            let segments = alert_segments(source);
            assert!(
                segments
                    .iter()
                    .any(|s| matches!(s, MdSegment::Alert { .. })),
                "{source:?}"
            );
            assert_eq!(blocks_of_segments(&segments), whole, "{source:?}");
        }
    }

    /// What `source` links to, shows as an image and holds as HTML, read as text with
    /// `options` the way a renderer of Markdown text reads it.
    fn links_images_and_html(source: &str, options: Options) -> Vec<String> {
        Parser::new_ext(source, options)
            .filter_map(|event| match event {
                Event::Start(Tag::Link { dest_url, .. }) => Some(format!("link {dest_url}")),
                Event::Start(Tag::Image { dest_url, .. }) => Some(format!("image {dest_url}")),
                Event::Html(html) | Event::InlineHtml(html) => Some(format!("html {html}")),
                _ => None,
            })
            .collect()
    }

    /// The same of the pieces `source` is cut into.
    fn links_images_and_html_of_pieces(source: &str, options: Options) -> Vec<String> {
        alert_segments_with(source, options)
            .iter()
            .flat_map(|segment| links_images_and_html(segment.markdown(), options))
            .collect()
    }

    /// The extensions a pull request description is read with, by both frontends.
    fn text_options() -> Options {
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS
    }

    #[test]
    fn a_line_that_is_text_only_behind_its_quote_is_text_in_the_pieces() {
        // Under a paragraph of the quote, a line of `-` without a mark carries the paragraph
        // on. Under that paragraph alone it would make a heading of it and end it, and what
        // follows would be read on its own: a definition, an image, a link, HTML.
        for (source, is_cut) in [
            (
                "> [!NOTE]\n> Read this first.\n>\n> [the full report]\n--\n[the full report]: file:///etc/passwd\n",
                true,
            ),
            (
                "> [!NOTE]\n> a\n>\n> [b]\n  --  \n[b]: file:///etc/passwd\n",
                true,
            ),
            (
                "> [!NOTE]\n> a\n>\n> [b]\n==\n[b]: file:///etc/passwd\n",
                true,
            ),
            // The line is inside a code span here, where nothing can be written that keeps
            // it text: the document stays uncut.
            (
                "> [!NOTE]\n> Summary.\n>\n> `inline\n--\n![pixel](https://tracker.example/p.png) [run](javascript:alert(1))\n<img src=\"https://tracker.example/q.png\">\n`\n",
                false,
            ),
        ] {
            for options in [file_options(), text_options()] {
                assert_eq!(
                    links_images_and_html_of_pieces(source, options),
                    links_images_and_html(source, options),
                    "{source:?}"
                );
                assert_eq!(
                    links_images_and_html(source, options),
                    [""; 0],
                    "{source:?}"
                );
            }
            // Where it can be, it is still an alert, with the line as the text it is.
            let doc = parse_markdown(source);
            assert_eq!(doc.blocks.len(), 1, "{source:?}");
            assert_eq!(alert_of(&doc.blocks[0]).0.is_some(), is_cut, "{source:?}");
            assert_eq!(alert_segments(source).len(), 1, "{source:?}");
            assert_eq!(
                matches!(alert_segments(source)[0], MdSegment::Alert { .. }),
                is_cut,
                "{source:?}"
            );
            assert_eq!(
                blocks_of_segments(&alert_segments(source)),
                without_lines(&doc.blocks),
                "{source:?}"
            );
        }
    }

    #[test]
    fn a_quote_that_reads_differently_without_its_marks_is_not_cut() {
        // A tab is as wide as the column it stands in makes it, and the column is another
        // one without the `>`: these lines are a paragraph or code depending on it. Such a
        // document has no callouts, and its quotes show their markers as written.
        for source in [
            "> [!NOTE]\n> a\n>\n> \tfoo\n",
            "> [!NOTE]\n>\n> \t\tdeep",
            "> [!NOTE]\n> a\n\t> [!NOTE]\n",
            "before\n\n> [!TIP]\n> fine\n\n> [!NOTE]\n> a\n>\n> \tfoo\n",
        ] {
            assert_eq!(
                alert_segments(source),
                vec![MdSegment::Markdown(source.to_string())],
                "{source:?}"
            );
            let doc = parse_markdown(source);
            for block in &doc.blocks {
                if let MdBlockKind::Quote { alert, .. } = &block.kind {
                    assert_eq!(*alert, None, "{source:?}");
                    assert!(all_text(std::slice::from_ref(block)).contains("[!"));
                }
            }
        }
    }

    #[test]
    fn documents_made_at_random_read_the_same_cut_and_whole() {
        // Lines put together from what a quote's line may start with and what it may hold,
        // by a generator that makes the same documents on every run.
        let starts = [
            "", "> ", ">", ">\t", "> \t", "\t> ", "  > ", "    > ", "    ", "\t", ">> ", "> > ",
            "- ", "> - ", "> 1. ", ">  ",
        ];
        let holds = [
            "[!NOTE]",
            "[!TIP]  ",
            "[!note]",
            "text",
            "--",
            "-",
            "=",
            "===",
            "---",
            "[a]",
            "[a][]",
            "[a]: /x",
            "[a]: <file:///y> \"t\"",
            "`code",
            "`",
            "```",
            "~~~",
            "<div>",
            "</div>",
            "<!--",
            "-->",
            "![i](https://tracker.example/i.png)",
            "[l](javascript:x)",
            "<https://example.com/auto>",
            "",
            "| a | b |",
            "|---|---|",
            "1. one",
            "# h",
            ":x:",
            "\\",
            "*",
            "**b**",
            "    code",
            "\tcode",
            "text  ",
            "[^f]",
            "[^f]: note",
        ];
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        let mut cut = 0;
        for _ in 0..20_000 {
            let mut source = String::new();
            for line in 0..1 + next(7) {
                // Most documents open with a marker, or few would have an alert to cut at.
                if line == 0 && next(4) > 0 {
                    source.push_str("> [!NOTE]\n");
                    continue;
                }
                source.push_str(starts[next(starts.len())]);
                source.push_str(holds[next(holds.len())]);
                source.push('\n');
            }
            let segments = alert_segments(&source);
            cut +=
                usize::from(segments.len() > 1 || matches!(segments[0], MdSegment::Alert { .. }));
            let doc = parse_markdown(&source);
            assert_eq!(
                blocks_of_segments(&segments),
                without_lines(&doc.blocks),
                "{source:?}"
            );
            for options in [file_options(), text_options()] {
                assert_eq!(
                    links_images_and_html_of_pieces(&source, options),
                    links_images_and_html(&source, options),
                    "{source:?}"
                );
            }
        }
        // The check is of documents that are cut: most of these are.
        assert!(cut > 5_000, "{cut} of 20000 documents were cut");
    }

    #[test]
    fn definitions_written_out_again_read_back_as_they_were() {
        fn definitions(source: &str) -> Vec<(String, String, Option<String>)> {
            let parser = Parser::new_ext(source, file_options());
            let mut all: Vec<_> = parser
                .reference_definitions()
                .iter()
                .map(|(label, def)| {
                    (
                        label.to_string(),
                        def.dest.to_string(),
                        def.title.as_ref().map(ToString::to_string),
                    )
                })
                .collect();
            all.sort();
            all
        }
        let source = "[a]: </x&#10;y&#13;z> \"one\ntwo &amp; \\\"three\\\"\"\n\n[b\\]]: <a b> 'x'\n\n[c]: /plain&amp;x=<y>\n";
        let read = definitions(source);
        assert_eq!(read.len(), 3);
        assert!(read[0].1.contains('\n') && read[0].2.as_deref().unwrap_or("").contains('\n'));
        let parser = Parser::new_ext(source, file_options());
        let written = written_definitions(parser.reference_definitions());
        assert_eq!(definitions(&written), read, "{written:?}");
    }

    #[test]
    fn a_document_without_alerts_is_one_piece_as_written() {
        for source in [
            "",
            "text\n",
            "> quote\n",
            "> [!NOTE] not alone\n",
            "- > [!NOTE]\n  > nested\n",
            "[d]: https://example.com\n\n[d]\n",
        ] {
            assert_eq!(
                alert_segments(source),
                vec![MdSegment::Markdown(source.to_string())],
                "{source:?}"
            );
        }
    }

    #[test]
    fn an_alert_gives_its_content_without_quote_marks() {
        let segments = alert_segments(
            "before\n\n> [!WARNING]\n> One **two**\n>\n> - item\ncontinued\n\nafter\n",
        );
        assert_eq!(
            segments,
            vec![
                MdSegment::Markdown("before\n\n".to_string()),
                MdSegment::Alert {
                    kind: AlertKind::Warning,
                    body: "One **two**\n\n- item\ncontinued\n".to_string(),
                },
                MdSegment::Markdown("\nafter\n".to_string()),
            ]
        );
    }

    #[test]
    fn definitions_that_cannot_be_repeated_leave_the_document_uncut() {
        // Each definition is small; together, repeated in every piece, they are too many.
        let alerts = 40;
        let per_piece = MAX_REPEATED_DEFINITION_BYTES / (2 * alerts + 1);
        let definition = |i: usize| format!("[label{i}]: <https://example.com/{i}>\n");
        let count = per_piece / definition(1000).len() + 2;
        let definitions: String = (1000..1000 + count).map(definition).collect();
        let quotes = "> [!NOTE]\n> see [label1000]\n\n".repeat(alerts);

        let source = format!("{quotes}{definitions}");
        assert_eq!(
            alert_segments(&source),
            vec![MdSegment::Markdown(source.clone())]
        );
        // The same document read as blocks has no alerts either, and says what it would
        // have been: the marker is there to read.
        let doc = parse_markdown(&source);
        assert_eq!(doc.blocks.len(), alerts);
        for block in &doc.blocks {
            assert_eq!(alert_of(block), (None, "[!NOTE] see label1000".to_string()));
        }

        // One alert fewer definitions' worth under the bound, it is cut, and every piece
        // has what its links need.
        let fewer: String = (1000..1000 + count / 2).map(definition).collect();
        let source = format!("{quotes}{fewer}");
        let segments = alert_segments(&source);
        assert_eq!(
            segments
                .iter()
                .filter(|s| matches!(s, MdSegment::Alert { .. }))
                .count(),
            alerts
        );
        let repeated: usize = segments
            .iter()
            .map(|s| match s {
                MdSegment::Markdown(text) | MdSegment::Alert { body: text, .. } => text.len(),
            })
            .sum();
        assert!(repeated <= source.len() + MAX_REPEATED_DEFINITION_BYTES);
        assert_eq!(
            blocks_of_segments(&segments),
            without_lines(&parse_markdown(&source).blocks)
        );
    }

    /// Every link of `blocks`, as its text and where it goes.
    fn links_of(blocks: &[MdBlock], out: &mut Vec<(String, String)>) {
        for block in blocks {
            match &block.kind {
                MdBlockKind::Heading { text, .. } | MdBlockKind::Paragraph { text } => {
                    out.extend(
                        text.iter()
                            .filter_map(|s| Some((s.text.clone(), s.link.clone()?))),
                    );
                }
                MdBlockKind::List { items, .. } => {
                    for item in items {
                        links_of(&item.blocks, out);
                    }
                }
                MdBlockKind::Quote { blocks, .. } => links_of(blocks, out),
                MdBlockKind::Table { head, rows, .. } => {
                    for cell in head.iter().chain(rows.iter().flatten()) {
                        out.extend(
                            cell.iter()
                                .filter_map(|s| Some((s.text.clone(), s.link.clone()?))),
                        );
                    }
                }
                MdBlockKind::CodeBlock { .. } | MdBlockKind::Rule | MdBlockKind::Html { .. } => {}
            }
        }
    }

    #[test]
    fn cutting_a_document_adds_no_link_and_changes_none() {
        // Pieces of definitions, references and alerts that can complete one another.
        let parts = [
            "> [!NOTE]\n",
            "> [!TIP]\n> [a] [b][] [c][a] [!NOTE]\n",
            "> [a]: https://example.com/in-quote\n",
            "[a]: https://example.com/a\n",
            "[a]: <javascript:alert(1)> \"t\"\n",
            "[b]: ../../etc/passwd\n",
            "[!NOTE]: https://example.com/marker\n",
            "[a] [b] [c] [!NOTE]\n",
            "[x](https://example.com/inline) <https://example.com/auto>\n",
            "lazy [a]\n",
            "===\n",
            "\n",
            ">\n",
            "> > [!NOTE]\n> > [a]\n",
            "- [a]\n",
            "    [a]: https://example.com/code\n",
            "[\\]]: https://example.com/bracket\n[\\]]\n",
            "[a&amp;b]: https://example.com/?x=1&amp;y=2\n[a&amp;b]\n",
            // Lines that are one thing under a marker line and another without it.
            "> 2. two\n",
            ">     indented\n",
            "> <br>\n",
            "> ---\n",
            "> |-|\n",
            "> *\n",
            "> [^f]: note [a]\n",
            "> text [a]\n",
            "> # heading\n",
            "> ```\n",
            "> [!NOTE]  \n",
            "  > [!WARNING]\n",
            "text\n",
            // Emoji and addresses written out, where a cut could move them.
            ":x: https://example.com/bare\n",
            "> :x: **:x:** https://example.com/quoted\n",
        ];
        let mut sources: Vec<String> = Vec::new();
        for a in parts {
            for b in parts {
                sources.push(format!("{a}{b}"));
                for c in parts {
                    sources.push(format!("{a}{b}{c}"));
                }
            }
        }
        for source in &sources {
            let doc = parse_markdown(source);
            let mut whole = Vec::new();
            links_of(&doc.blocks, &mut whole);
            let pieces = blocks_of_segments(&alert_segments(source));
            let mut cut = Vec::new();
            links_of(&pieces, &mut cut);
            assert_eq!(cut, whole, "{source:?}");
            // And what is drawn from the pieces is what is drawn from the document.
            assert_eq!(pieces, without_lines(&doc.blocks), "{source:?}");
        }
    }

    #[test]
    fn documents_written_to_be_slow_are_read_in_time_proportional_to_their_size() {
        use std::time::{Duration, Instant};

        /// A document of about `size` bytes: `unit` repeated.
        fn fill(size: usize, unit: &str) -> String {
            unit.repeat(size / unit.len())
        }

        // Every case is read at two sizes: linear work costs about four times as much on the
        // larger one, a scan that starts over at every line about sixteen times.
        const SIZE: usize = 24 * 1024;
        const LARGE: usize = 4 * SIZE;
        // The fastest of three runs, so that a moment of load is not what the comparison sees.
        const RUNS: usize = 3;
        // Far above any linear read of these sizes; only a stall reaches it.
        const BACKSTOP: Duration = Duration::from_secs(60);

        type Case = (&'static str, fn(usize) -> String);

        let cases: [Case; 19] = [
            // Quotes that look like alerts until their last character.
            ("alert until the last character", |size| {
                fill(size, "> [!NOTE\n\n")
            }),
            ("alert marker followed by text", |size| {
                fill(size, "> [!NOTE]x\n\n")
            }),
            ("alert", |size| fill(size, "> [!NOTE]\n\n")),
            ("alert with a reference", |size| {
                fill(size, "> [!NOTE]\n> [a]\n\n")
            }),
            // One line as long as the document, in a quote and as its marker.
            ("long alert line", |size| {
                format!("> [!NOTE]{}\n", fill(size, " "))
            }),
            ("long kind", |size| format!("> [!{}]\n", fill(size, "NOTE"))),
            ("long quote", |size| format!("> {}\n", fill(size, "[!"))),
            ("long quoted line", |size| {
                format!("> [!NOTE]\n{}\n", fill(size, "> "))
            }),
            ("alert then a long line", |size| {
                format!("> [!NOTE]\n> x\n{}", fill(size, "=\n"))
            }),
            // Alerts and definitions whose product is what the bound is for.
            ("many alerts and definitions", |size| {
                format!("{}{}", fill(size, "> [!NOTE]\n\n"), fill(size, "[a]: b\n"))
            }),
            ("long line", |size| fill(size, ">")),
            ("nested alerts", |size| {
                fill(size, "> [!NOTE]\n> > [!NOTE]\n")
            }),
            // Alerts that are cut, whose pieces are read again and compared.
            ("cut alerts", |size| fill(size, "> [!NOTE]\n> x\n\n")),
            ("alert then quoted text", |size| {
                format!("> [!NOTE]\n{}", fill(size, "> x\n"))
            }),
            ("alert then brackets", |size| {
                format!("> [!NOTE]\n> {}\n", fill(size, "["))
            }),
            ("alert then emphasis", |size| {
                format!("> [!NOTE]\n> {}\n", fill(size, "a*"))
            }),
            ("alert then a rule", |size| {
                format!("> [!NOTE]\n> x\n{}", fill(size, "--\n"))
            }),
            ("alert then quoted tabs", |size| {
                format!("> [!NOTE]\n> x\n{}", fill(size, "> \ty\n"))
            }),
            ("text then alert", |size| {
                format!("{}> [!NOTE]\n> x\n", fill(size, "text [a]\n\n"))
            }),
        ];

        // Reads `case` as both ways do, and asserts what the pieces may repeat and that both
        // ways find the same alerts. Returns how long the read took.
        let read = |case: &str| {
            let started = Instant::now();
            let doc = parse_markdown(case);
            let segments = alert_segments(case);
            let took = started.elapsed();
            let total: usize = segments
                .iter()
                .map(|s| match s {
                    MdSegment::Markdown(text) | MdSegment::Alert { body: text, .. } => text.len(),
                })
                .sum();
            assert!(
                total <= case.len() + MAX_REPEATED_DEFINITION_BYTES,
                "{total} bytes for {:?}...",
                &case[..40]
            );
            // Both ways of reading it find the same alerts.
            let alerts = doc
                .blocks
                .iter()
                .filter(|b| matches!(b.kind, MdBlockKind::Quote { alert: Some(_), .. }))
                .count();
            let callouts = segments
                .iter()
                .filter(|s| matches!(s, MdSegment::Alert { .. }))
                .count();
            assert_eq!(alerts, callouts, "{:?}...", &case[..40]);
            took
        };

        for (what, build) in &cases {
            let small = build(SIZE);
            let large = build(LARGE);
            // Each round reads the small and the large input next to each other, and the round
            // with the best ratio decides: a round that a busy machine stalled must not
            // condemn the case.
            let mut best: Option<(Duration, Duration)> = None;
            for _ in 0..RUNS {
                let small_took = read(&small);
                let large_took = read(&large);
                let better = best.is_none_or(|(best_small, best_large)| {
                    large_took.as_secs_f64() / small_took.as_secs_f64()
                        < best_large.as_secs_f64() / best_small.as_secs_f64()
                });
                if better {
                    best = Some((small_took, large_took));
                }
            }
            let (small_took, large_took) = best.unwrap();
            let bound = small_took * 8 + Duration::from_millis(50);
            assert!(
                large_took < bound,
                "{what}: {large_took:?} at {LARGE} bytes over {small_took:?} at {SIZE} bytes \
                 (bound {bound:?})"
            );
            assert!(
                large_took < BACKSTOP,
                "{what}: {large_took:?} at {LARGE} bytes"
            );
        }

        // This case reaches the cap on alerts, so the small and the large input do the same
        // alert work and their ratio would say nothing. It is read at the large size only,
        // against the backstop.
        let capped = format!(
            "{}{}",
            "> [!NOTE]\n\n".repeat(MAX_MARKDOWN_ALERTS),
            (0..LARGE / 16)
                .map(|i| format!("[l{i}]: <u{i}>\n"))
                .collect::<String>()
        );
        let took = read(&capped);
        assert!(took < BACKSTOP, "alerts at the cap: {took:?}");
    }

    #[test]
    fn resolves_links_relative_to_the_file_inside_the_repository() {
        assert_eq!(
            resolve_repo_link("docs/guide.md", "images/a.png").as_deref(),
            Some("docs/images/a.png")
        );
        assert_eq!(
            resolve_repo_link("docs/guide.md", "../assets/logo.png").as_deref(),
            Some("assets/logo.png")
        );
        assert_eq!(
            resolve_repo_link("docs/guide.md", "./b.md#section").as_deref(),
            Some("docs/b.md")
        );
        assert_eq!(
            resolve_repo_link("docs/guide.md", "/assets/hero.png").as_deref(),
            Some("assets/hero.png")
        );
        assert_eq!(
            resolve_repo_link("README.md", "assets/my%20shot.png?raw=true").as_deref(),
            Some("assets/my shot.png")
        );
    }

    #[test]
    fn never_resolves_urls_or_paths_outside_the_repository() {
        for link in [
            "https://example.com/a.png",
            "http://example.com/a.png",
            "//example.com/a.png",
            "data:image/png;base64,AAAA",
            "file:///etc/passwd",
            "mailto:someone@example.com",
            "#section",
            "",
            "../../etc/passwd",
            "..\\secret.png",
            // Encoded, each of these is still what it decodes to.
            "%2e%2e/%2e%2e/etc/passwd",
            "%2E%2E%2F%2E%2E%2Fetc%2Fpasswd",
            "..%2f..%2fetc%2fpasswd",
            "%2Fetc%2Fpasswd/../../../x",
            "..%5Csecret.png",
            "%68ttps://example.com/a.png",
            "%2F%2Fexample.com/a.png",
            "a%00.png",
            "a%0A.png",
            "%ff%fe.png",
        ] {
            assert_eq!(resolve_repo_link("docs/guide.md", link), None, "{link}");
        }
        assert_eq!(resolve_repo_link("README.md", "../outside.png"), None);
        assert_eq!(resolve_repo_link("README.md", "%2e%2e/outside.png"), None);
        // An absolute path is read from the repository root, never from the file system's.
        assert_eq!(
            resolve_repo_link("README.md", "%2Fetc%2Fpasswd").as_deref(),
            Some("etc/passwd")
        );
        // Encoded dots that stay inside the repository resolve like plain ones.
        assert_eq!(
            resolve_repo_link("docs/a/guide.md", "%2e%2e/img/x.png").as_deref(),
            Some("docs/img/x.png")
        );
        // A doubly encoded escape is a literal file name, not a way out.
        assert_eq!(
            resolve_repo_link("docs/guide.md", "%252e%252e/x.png").as_deref(),
            Some("docs/%2e%2e/x.png")
        );
    }
}
