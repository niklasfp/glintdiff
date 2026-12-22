//! Markdown as the desktop app draws it, wherever the text comes from.
//!
//! The file preview and the pull request description are both drawn here: by
//! `rune_kit::Markdown`, with a callout for each alert (`> [!NOTE]` and its four siblings).
//! `rune_kit::Markdown` draws an alert as the quote it is written as, so the text is cut at
//! its alerts in `glintdiff-core` ([`Document`]) and each piece is drawn by a component of its
//! own, the alerts inside a callout. What an alert is, is decided in the core and nowhere
//! here, and so is which emoji shortcodes are shown as emoji: the pieces come with them
//! replaced.
//!
//! The cut is made once, when the text is loaded, never in a frame. What differs between the
//! places a document is shown (where images come from, what a link may do, how long words
//! wrap) is the component each of them configures and hands to [`render`].

use glintdiff_core::markdown::{AlertKind, MdSegment};
use rune::{El, Icon, TextStyle, col, el, icon, row, text};
use rune_kit::markdown::{Block, Dialect, parse_with};
use rune_kit::{Kit, Markdown, MarkdownStyle};

use crate::theme::GuiTheme;

/// Width of the bar a callout is marked with. A quote's rule is two points; a callout is told
/// from a quote by more than its colour.
const BAR_WIDTH: f32 = 3.0;
/// Space between the bar and what the callout holds, as between a quote's rule and its text.
const BAR_PAD: f32 = 12.0;
/// Space above and below a callout, as around a quote.
const CALLOUT_MARGIN: f32 = 16.0;
/// Space between the title of a callout and its text.
const TITLE_GAP: f32 = 6.0;

/// A Markdown text cut at its alerts, ready to draw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Document {
    /// The pieces in reading order. Empty for a text that is one piece as it is written,
    /// which is drawn from the text and needs no copy of itself here.
    segments: Vec<MdSegment>,
    /// The steps the search for web addresses can take in the pieces.
    address_search_steps: usize,
    /// Whether the component may do that search. Not in a text that was not read yet.
    look_for_addresses: bool,
}

impl Document {
    /// Takes what `glintdiff_core::markdown::alert_segments` (a file) or
    /// `glintdiff_core::description::segments_prepared` (a description) made of `source`.
    pub fn new(source: &str, segments: Vec<MdSegment>) -> Self {
        let as_written = matches!(
            segments.as_slice(),
            [MdSegment::Markdown(only)] if only == source
        );
        let address_search_steps = segments
            .iter()
            .map(|segment| {
                let (MdSegment::Markdown(piece) | MdSegment::Alert { body: piece, .. }) = segment;
                address_search_steps(piece)
            })
            .fold(0, usize::saturating_add);
        Self {
            segments: if as_written { Vec::new() } else { segments },
            address_search_steps,
            look_for_addresses: address_search_steps <= MAX_ADDRESS_SEARCH_STEPS,
        }
    }

    /// Whether the component that draws this may look for web addresses in it.
    pub const fn look_for_addresses(&self) -> bool {
        self.look_for_addresses
    }

    /// The kinds of the alerts drawn as callouts, in reading order.
    pub fn alerts(&self) -> impl Iterator<Item = AlertKind> + '_ {
        self.segments.iter().filter_map(|segment| match segment {
            MdSegment::Alert { kind, .. } => Some(*kind),
            MdSegment::Markdown(_) => None,
        })
    }
}

/// The most steps the component's search for web addresses may take in one text, or in all the
/// comments of a review together: a sixth of a second at the slowest. Text written to be read
/// takes a small part of that.
const MAX_ADDRESS_SEARCH_STEPS: usize = 32 * 1024 * 1024;

/// Whether the Markdown component may look for web addresses by itself (`autolink`,
/// `autolink_code`) in `markdown`. Asked once, when a text is loaded.
///
/// The component looks for them in the frame that first draws the text, and a text made for it
/// can make that take minutes: it reads an address again for each bracket, semicolon or colon
/// it leaves out at the end, and the rest of a word again for each address in it. What that can
/// come to is worked out from the text the component's own parser gives, because another parser
/// reads some texts differently, and what it takes for code is then searched all the same.
pub fn may_look_for_addresses(markdown: &str) -> bool {
    address_search_steps(markdown) <= MAX_ADDRESS_SEARCH_STEPS
}

/// Makes `documents` share the limit of one, because all of them can be drawn in one frame. The
/// ones that take the fewest steps come first, so a text made to be slow loses its own links
/// and leaves the others theirs.
pub fn share_address_search<'a>(documents: impl Iterator<Item = &'a mut Document>) {
    let mut documents: Vec<_> = documents.collect();
    documents.sort_unstable_by_key(|document| document.address_search_steps);
    let mut steps = 0_usize;
    // Those that take equally many are treated alike: their order here says nothing.
    for alike in documents.chunk_by_mut(|a, b| a.address_search_steps == b.address_search_steps) {
        for document in alike.iter() {
            steps = steps.saturating_add(document.address_search_steps);
        }
        for document in alike {
            document.look_for_addresses = steps <= MAX_ADDRESS_SEARCH_STEPS;
        }
    }
}

/// The steps the search can take in `markdown`: those of each text in it. Code blocks have no
/// such text.
fn address_search_steps(markdown: &str) -> usize {
    let blocks = parse_with(markdown, Dialect::new().autolink(false));
    let mut steps = 0_usize;
    // Where a text ends in the first line of a table, the parser searches that line as a
    // paragraph before it makes cells of it, and the cells do not show all that it searched. So
    // it counts as the worst line of its length: an eighth of it addresses of four bytes, half
    // of it brackets.
    if let Some(Block::Table(table)) = blocks.last()
        && table.open
        && table.rows.is_empty()
    {
        steps = last_lines_bytes(markdown).saturating_pow(3) / 16;
    }
    let mut open = vec![blocks.as_slice()];
    while let Some(blocks) = open.pop() {
        for block in blocks {
            let mut add = |text: &str| steps = steps.saturating_add(steps_in_text(text));
            match block {
                Block::Para(line) | Block::Heading(_, line) => add(&line.text),
                Block::Table(table) => table
                    .head
                    .iter()
                    .chain(table.rows.iter().flatten())
                    .for_each(|cell| add(&cell.text)),
                Block::List { items, .. } => open.extend(items.iter().map(Vec::as_slice)),
                Block::Quote(quoted) => open.push(quoted),
                Block::Code(_)
                | Block::Diff(_)
                | Block::Mermaid(_)
                | Block::Rule
                | Block::Image { .. } => {}
            }
        }
    }
    steps
}

/// The length of the last two lines: that of a table's first line, and of the start of the line
/// under it that makes it one.
fn last_lines_bytes(markdown: &str) -> usize {
    let lines = markdown.trim_end().lines().rev();
    lines.take(2).map(str::len).sum()
}

/// The steps of each word. An address also ends at the quotes and the punctuation of texts
/// written without spaces, but after a `<` the search reads on to the end of the word.
fn steps_in_text(text: &str) -> usize {
    let ends_address = |c| {
        matches!(
            c,
            '"' | '、' | '。' | '〈'
                ..='】' | '！' | '（' | '）' | '，' | '：' | '；' | '？' | '“' | '”'
        )
    };
    text.split_whitespace()
        .map(|word| {
            if word.contains('<') {
                steps_in_word(word)
            } else {
                word.split(ends_address)
                    .map(steps_in_word)
                    .fold(0, usize::saturating_add)
            }
        })
        .fold(0, usize::saturating_add)
}

/// The length of `word` for each address in it, once and again for each character that can be
/// left out at the end by reading all of it.
fn steps_in_word(word: &str) -> usize {
    let schemes = word.matches("://").count();
    let addresses = schemes + word.matches("www.").count();
    if addresses == 0 {
        return 0;
    }
    let left_out = word
        .bytes()
        .filter(|b| matches!(b, b')' | b']' | b'}' | b';' | b':'))
        .count()
        - schemes;
    addresses
        .saturating_mul(left_out + 1)
        .saturating_mul(word.len())
}

/// How the text of a document looks where it is shown.
pub struct Look<'a> {
    pub style: &'a MarkdownStyle,
    /// The font of the running text. The title of a callout is set in it, heavier.
    pub body: TextStyle,
}

/// Draws `source`, the text `document` was cut from. `component` makes the Markdown component
/// of one piece of text, set up as the place it is shown in needs; the style is added here.
///
/// A text that is one piece is one component and nothing around it, exactly what was drawn
/// before there were callouts.
///
/// The document is one selection, as a web page is: a drag crosses from a piece into a callout
/// and out of it, and `⌘A` takes the whole document. Each component is a selection group of
/// its own, so the pieces are made part of the page's instead. A place that draws more
/// selectable text around the document (the front matter of a file) can take the document
/// into a selection of its own with `.selection_group(false)` on what this returns.
pub fn render(
    source: &str,
    document: &Document,
    look: &Look<'_>,
    theme: &GuiTheme,
    kit: &Kit,
    component: impl Fn(usize, &str) -> Markdown,
) -> El {
    let draw = |segment: usize, markdown: &str| {
        component(segment, markdown)
            .style(look.style.clone())
            .build(kit)
    };
    if document.segments.is_empty() {
        return draw(0, source);
    }
    if let [MdSegment::Markdown(only)] = document.segments.as_slice() {
        return draw(0, only);
    }
    let mut page = col().w_full().min_w(0.0);
    for (index, segment) in document.segments.iter().enumerate() {
        // Each piece is a component of its own, which numbers its blocks from the start:
        // the key keeps the blocks of one piece apart from those of the next.
        let piece = match segment {
            MdSegment::Markdown(markdown) => draw(index, markdown)
                .selection_group(false)
                .key(format!("md-piece-{index}")),
            MdSegment::Alert { kind, body } => callout(
                index,
                *kind,
                draw(index, body).selection_group(false),
                look,
                theme,
                kit,
            ),
        };
        let above = if index == 0 { 0.0 } else { CALLOUT_MARGIN };
        page = page.child(piece.mt(above));
    }
    page.selection_group(true)
}

/// An alert: a bar in the colour of its kind, the kind as an icon and a word, and under them
/// what the alert holds. The word says the kind where the colour cannot.
fn callout(
    index: usize,
    kind: AlertKind,
    body: El,
    look: &Look<'_>,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let color = theme.alert_color(kind);
    let title_font = TextStyle {
        weight: 600.0,
        ..look.body
    };
    let title = row()
        .key(format!("md-alert-title-{index}"))
        .center_y()
        .gap(6.0)
        .child(
            icon(kind_icon(kind), title_font.size)
                .color(color)
                .a11y_hidden(),
        )
        // Copied with what the callout holds, as a browser copies the title of an alert.
        .child(
            text(kind.title())
                .font(title_font)
                .color(color)
                .selectable(true)
                .selection_color(kit.selection())
                .copy_breaks(2, 1),
        );
    row()
        .key(format!("md-alert-{index}"))
        .role("note")
        .label(kind.title())
        .w_full()
        .child(
            el().w(BAR_WIDTH)
                .h_full()
                .radius(BAR_WIDTH / 2.0)
                .fill(color),
        )
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .shrink()
                .pl(BAR_PAD)
                .gap(TITLE_GAP)
                .child(title)
                .child(body.key(format!("md-alert-body-{index}"))),
        )
}

/// The outline every alert icon, and every comment tag icon (`views::tag_icon`), is drawn with:
/// one unit wide in a 16 unit square, rounded where lines meet.
macro_rules! outline_icon {
    ($name:literal, $body:literal) => {
        ::rune::Icon {
            name: $name,
            view: 16.0,
            body: concat!(
                r#"<g fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round">"#,
                $body,
                "</g>"
            ),
        }
    };
}
pub(crate) use outline_icon;

/// A circle with an `i`.
static NOTE: Icon = outline_icon!(
    "glintdiff-alert-note",
    r#"<circle cx="8" cy="8" r="6.25"/><path d="M8 7.5V11.25"/><circle cx="8" cy="4.9" r="0.55" fill="currentColor"/>"#
);
/// A light bulb.
static TIP: Icon = outline_icon!(
    "glintdiff-alert-tip",
    r#"<path d="M5.75 10.5V9.6A4.25 4.25 0 1 1 10.25 9.6V10.5Z"/><path d="M6.25 12.75H9.75"/><path d="M7 14.5H9"/>"#
);
/// A speech bubble with an exclamation mark.
static IMPORTANT: Icon = outline_icon!(
    "glintdiff-alert-important",
    r#"<path d="M2 2.75H14V11H8.5L5.25 13.75V11H2Z"/><path d="M8 4.75V7.25"/><circle cx="8" cy="9" r="0.45" fill="currentColor"/>"#
);
/// A triangle with an exclamation mark.
static WARNING: Icon = outline_icon!(
    "glintdiff-alert-warning",
    r#"<path d="M8 2L14.5 13.5H1.5Z"/><path d="M8 6.5V9.5"/><circle cx="8" cy="11.5" r="0.45" fill="currentColor"/>"#
);
/// An octagon with an exclamation mark.
static CAUTION: Icon = outline_icon!(
    "glintdiff-alert-caution",
    r#"<path d="M5.4 1.75H10.6L14.25 5.4V10.6L10.6 14.25H5.4L1.75 10.6V5.4Z"/><path d="M8 4.75V8.5"/><circle cx="8" cy="11" r="0.5" fill="currentColor"/>"#
);

const fn kind_icon(kind: AlertKind) -> &'static Icon {
    match kind {
        AlertKind::Note => &NOTE,
        AlertKind::Tip => &TIP,
        AlertKind::Important => &IMPORTANT,
        AlertKind::Warning => &WARNING,
        AlertKind::Caution => &CAUTION,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: usize = 1024;
    const ADDRESS: &str = "https://example.com/";

    /// About `bytes` bytes of `unit`.
    fn fill(unit: &str, bytes: usize) -> String {
        unit.repeat(bytes / unit.len())
    }

    #[test]
    fn addresses_are_not_looked_for_in_a_text_made_to_make_that_slow() {
        let long_host = format!("https://{}/", "a".repeat(32 * KIB));
        let code = |text: String| format!("Read this.\n\n- `{text}`\n");
        for (name, text) in [
            // In inline code: what is left out at the end, and what follows an address.
            (
                "brackets",
                code(format!("{ADDRESS}{}", fill(")", 32 * KIB))),
            ),
            ("mixed", code(format!("{ADDRESS}{}", fill("}].", 64 * KIB)))),
            (
                "colons",
                code(format!("{long_host}{}", fill(":", 32 * KIB))),
            ),
            ("tags", code(fill("https://a<", 64 * KIB))),
            ("closed tags", code(fill("https://a<b>", 64 * KIB))),
            ("tags in Chinese", code(fill("https://a<。", 64 * KIB))),
            // In the text: also addresses that turn out to be none, each read to the end of
            // the word.
            ("text", format!("{ADDRESS}{}", fill(")", 32 * KIB))),
            ("entities", format!("{ADDRESS}{}", fill("&#41;", 128 * KIB))),
            ("references", format!("{ADDRESS}{}", fill(")&a;", 32 * KIB))),
            ("escapes", format!("{ADDRESS}{}", fill("\\)", 32 * KIB))),
            ("semicolons", format!("{ADDRESS}{}", fill(";", 32 * KIB))),
            ("schemes", fill("https://", 64 * KIB)),
            ("quoted", fill("'https://a", 64 * KIB)),
            ("www", fill("www.a_b)", 64 * KIB)),
            (
                "both",
                format!("{}{}", fill("https://", KIB), fill("a", 512 * KIB)) + &fill(")", 127),
            ),
            // Many words that take a little each.
            (
                "words",
                (fill("https://", KIB) + &fill(")", 127) + " ").repeat(1024),
            ),
            // Words the reader puts together: what stands between them leaves no text.
            (
                "empty links",
                format!("{ADDRESS}{}", fill(")[]( )", 64 * KIB)),
            ),
            (
                "empty references",
                format!("{ADDRESS}{}\n\n[a b]: /x\n", fill(")[][a b]", 64 * KIB)),
            ),
            (
                "tags in text",
                format!("{ADDRESS}{}", fill(")<b c>", 64 * KIB)),
            ),
            ("emphasis", format!("{ADDRESS}{}", fill("*)*", 64 * KIB))),
            // Each kind of block that holds text.
            ("heading", format!("# {ADDRESS}{}", fill(")", 32 * KIB))),
            ("quote", format!("> {ADDRESS}{}", fill(")", 32 * KIB))),
            (
                "head of a table",
                format!("| a | {ADDRESS}{} |\n|---|---|\n", fill(")", 32 * KIB)),
            ),
            (
                "row of a table",
                format!("| a |\n|---|\n| {ADDRESS}{} |\n", fill(")", 32 * KIB)),
            ),
        ] {
            assert!(!may_look_for_addresses(&text), "{name}");
        }
    }

    /// The component looks for addresses in all of these. Another parser takes the address for
    /// the content of a code block or for no text at all, or the parsed text does not have it.
    #[test]
    fn a_text_is_read_as_the_component_reads_it() {
        let code = format!("`{ADDRESS}{}`", fill(")", 32 * KIB));
        let deep = "> ".repeat(1100);
        for (name, text) in [
            ("empty task", format!("- [ ]\n\n    {code}\n")),
            ("item after a quote", format!("> quoted\n2.     {code}\n")),
            ("formula", format!("- $$\n\t```\n  $$\n  {code}\n")),
            ("deep quotes", format!("{deep}```\n{deep}{code}\n")),
            // Searched before it is made a table, and what is past its last column is dropped.
            (
                "table that is not whole",
                format!("| a {}{code}", "| b ".repeat(200)),
            ),
            (
                "table with half a second line",
                format!("| a {}{code}\n|--", "| b ".repeat(200)),
            ),
        ] {
            assert!(!may_look_for_addresses(&text), "{name}");
        }
    }

    fn document(source: &str) -> Document {
        Document::new(source, glintdiff_core::markdown::alert_segments(source))
    }

    #[test]
    fn the_pieces_of_a_document_count_together() {
        let alert = format!("> [!NOTE]\n> {ADDRESS}{}\n\n", fill(")", 4 * KIB));
        for (alerts, looks) in [(1, true), (4, false)] {
            let document = document(&alert.repeat(alerts));
            assert_eq!(document.alerts().count(), alerts);
            assert_eq!(document.look_for_addresses(), looks, "{alerts} alerts");
        }
    }

    #[test]
    fn documents_drawn_together_share_the_limit_and_the_slow_ones_lose_their_links() {
        let slow = |n: usize| document(&format!("{n} {ADDRESS}{}", fill(")", 4 * KIB)));
        let line = |n: usize| document(&format!("{n}\n\n| a | {} |", fill("www.a)", 480)));
        let plain = |n: usize| document(&format!("See `{ADDRESS}{n}`."));
        for (name, made) in [
            ("brackets", &slow as &dyn Fn(usize) -> Document),
            ("table", &line),
        ] {
            // One of them alone is searched.
            let mut few = [made(1), plain(1), document("No address.")];
            share_address_search(few.iter_mut());
            assert!(few.iter().all(Document::look_for_addresses), "{name}");

            let mut many: Vec<_> = (0..40).map(made).chain((0..400).map(plain)).collect();
            assert!(many.iter().all(Document::look_for_addresses), "{name}");
            share_address_search(many.iter_mut());
            let (slow, plain) = many.split_at(40);
            assert!(!slow.iter().any(Document::look_for_addresses), "{name}");
            assert!(plain.iter().all(Document::look_for_addresses), "{name}");

            // Fewer of them again: what was switched off comes back.
            share_address_search(many[39..41].iter_mut());
            assert!(many[39].look_for_addresses(), "{name}");
        }
    }

    #[test]
    fn addresses_are_looked_for_in_what_people_write() {
        let json = format!(
            "[{}]",
            vec![r#"{"url":"https://example.com/1","tags":["a","b"],"ok":true}"#; 400].join(",")
        );
        let badge = "[![b](https://img.example.com/b.svg)](https://example.com/b)";
        // No spaces, and brackets and colons that are not the wide ones.
        let chinese =
            "请参阅https://example.com/a(说明):内容如下;详见(附录)和https://example.com/b。";
        for (name, text) in [
            ("nothing", String::new()),
            (
                "an address in inline code",
                "Run `curl -fsSL https://example.com/install.sh | sh`.".into(),
            ),
            (
                "a long address",
                format!("https://example.com/play?code={}", "aB3_-%2F".repeat(4096)),
            ),
            (
                "a long address in inline code",
                format!(
                    "`https://example.com/play?code={}`",
                    "aB3_-%2F".repeat(4096)
                ),
            ),
            ("badges without a space", badge.repeat(1000)),
            (
                "a line of JSON in a fence",
                format!("```json\n{json}\n```\n"),
            ),
            ("a line of JSON in inline code", format!("`{json}`")),
            (
                "a long line of code",
                format!("`{}`", "f(a[0]);".repeat(8192)),
            ),
            ("dashes", "\\-".repeat(8192)),
            (
                "a page of addresses",
                "- https://example.com/a?b=c;d (see `https://example.com/b`):\n".repeat(16384),
            ),
            (
                "addresses joined by commas",
                vec!["https://example.com/some/page"; 200].join(","),
            ),
            (
                "a table that is not whole",
                format!("{ADDRESS}\n\n| a | `{ADDRESS}` |"),
            ),
            (
                "a page of Chinese",
                format!("{}\n\n", chinese.repeat(8)).repeat(200),
            ),
        ] {
            assert!(may_look_for_addresses(&text), "{name}");
        }
    }
}
