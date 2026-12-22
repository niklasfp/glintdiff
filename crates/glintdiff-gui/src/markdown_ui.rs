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

/// The most of what [`may_look_for_addresses`] counts that one word may hold.
const MAX_ADDRESS_MARKS: usize = 256;

/// Whether the Markdown component may look for web addresses in `markdown` by itself
/// (`autolink`, `autolink_code`). Asked once, when the text is loaded.
///
/// The component looks for them in the frame that first draws the text. It reads an address
/// again for each bracket or semicolon it leaves out at its end, and the rest of the word again
/// for each address in it, so a word made of thousands of those stops the window for seconds.
/// Nothing written to be read has hundreds of them in one word.
pub fn may_look_for_addresses(markdown: &str) -> bool {
    markdown.split_whitespace().all(|word| {
        // The shortest word that could hold too many is longer than nearly every word.
        if word.len() <= MAX_ADDRESS_MARKS {
            return true;
        }
        let marks = word
            .bytes()
            .filter(|b| matches!(b, b')' | b']' | b'}' | b';' | b'<' | b'\\'))
            .count();
        let addresses = word.matches("://").count() + word.matches("www.").count();
        marks + addresses <= MAX_ADDRESS_MARKS
    })
}

/// A Markdown text cut at its alerts, ready to draw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Document {
    /// The pieces in reading order. Empty for a text that is one piece as it is written,
    /// which is drawn from the text and needs no copy of itself here.
    segments: Vec<MdSegment>,
    /// [`may_look_for_addresses`] of the text. Not in a text that was not read yet.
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
        Self {
            segments: if as_written { Vec::new() } else { segments },
            look_for_addresses: may_look_for_addresses(source),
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
