//! A pull request description prepared for display.
//!
//! A description is Markdown written by whoever opened the pull request, so it is untrusted
//! text from the host. [`Description::prepare`] turns it into Markdown that both frontends can
//! hand to their Markdown renderer as it is (the TUI through [`crate::markdown`], the GUI
//! through its Markdown component), so the decisions about what a description may do are made
//! once, here:
//!
//! - HTML is never interpreted. Comments are removed, `<details>` / `<summary>` leave their
//!   text, `<img>` becomes the same placeholder as a Markdown image, a `<kbd>` element that
//!   holds the name of a key and nothing else becomes inline code, and every other tag is
//!   dropped.
//! - An image is never fetched: it is a placeholder naming its alt text that links to the
//!   image's address.
//! - A link stays a link only when it is an http(s) address. Anything else (a relative path,
//!   `file:`, `javascript:`, a mail address) keeps its text and loses its destination, so a
//!   description can never name a file of the reviewer's machine or of the repository.
//! - Issue and pull request references and URLs written out in the text become links, through
//!   the same resolver that links references everywhere else.
//! - Its size is bounded. A description over [`MAX_DESCRIPTION_BYTES`] is shown as plain text
//!   with a note.
//!
//! The bodies of review comments and replies are Markdown that agents and remote reviewers
//! write, and are prepared by the same rules ([`Description::prepare_comment`]); a frontend
//! keeps them prepared in [`PreparedBodies`]. Only what is shown is prepared: exports, the
//! command line and the MCP tools keep the text as it was written.
//!
//! Preparing is pure string work: no network, no repository, no file access.

use std::collections::HashMap;
use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use crate::emoji::{same_markup, text_is_label};
use crate::markdown::{MarkdownDoc, MdSegment, alert_segments_with, parse_markdown_with, start_of};
use crate::preview::format_byte_size;
use crate::references::{LinkResolver, is_http_url};

/// Largest description that is formatted. A larger one is shown as plain text.
pub const MAX_DESCRIPTION_BYTES: usize = 256 * 1024;

/// Most of a description that is shown when it is shown as plain text.
pub const MAX_PLAIN_DESCRIPTION_BYTES: usize = 64 * 1024;

/// Most bytes that turning references and URLs into links may add, over all passes.
/// References past it stay text, so a description made of thousands of `#1` cannot grow
/// without bound.
const MAX_ADDED_LINK_BYTES: usize = MAX_DESCRIPTION_BYTES;

/// Most passes over a description. One pass can uncover markup the pass before could not see
/// (text that was inside an HTML block, brackets around a link that lost its destination), so
/// the text is rewritten until a pass changes nothing. Ordinary descriptions settle in two or
/// three; one that does not settle is shown as plain text.
const MAX_PASSES: usize = 6;

/// The Markdown a description is read as, here and by both frontends: CommonMark with tables,
/// strikethrough and task lists. The GUI's Markdown component reads exactly these, so the
/// links, images and HTML this module leaves in a description are the same for both
/// renderers. (How blocks are grouped can still differ: the component starts a list at a
/// numbered line inside a paragraph, which CommonMark does not.)
pub(crate) fn description_options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS
}

/// Parses the Markdown of a prepared description ([`Description::Markdown`]) the way it was
/// prepared.
pub fn parse_prepared(markdown: &str) -> MarkdownDoc {
    parse_markdown_with(markdown, description_options())
}

/// A prepared description ([`Description::Markdown`]) cut at its alerts, for a renderer that
/// takes Markdown text: the same alerts [`parse_prepared`] reports. Nothing is added by the
/// cut: the pieces are compared with the description when they are made, and a description
/// whose pieces would read as anything but the description is handed back uncut.
pub fn segments_prepared(markdown: &str) -> Vec<MdSegment> {
    alert_segments_with(markdown, description_options())
}

/// More than a line of plain text holds, however wide it is drawn.
const LINE_BYTES: usize = 1024;

/// Longest alt text shown for an image.
const MAX_ALT_CHARS: usize = 120;

/// What the summary of a `<details>` block starts with.
const SUMMARY_MARK: &str = "▸ ";

/// A pull request description, or the body of a review comment or reply, ready to render.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Description {
    /// Nothing to show: no description, or only comments and blank lines.
    #[default]
    Empty,
    /// Markdown that is safe to render as it is. Every link in it is an http(s) address and it
    /// holds no HTML and no image.
    Markdown(String),
    /// The description could not be formatted. `text` is shown as it is, under `note`, which
    /// says why.
    Plain { text: String, note: String },
}

impl Description {
    /// Prepares `body` for display. `links` turns the references in it into links.
    pub fn prepare(body: &str, links: &LinkResolver) -> Self {
        Self::prepare_text(body, links, "description")
    }

    /// Prepares the body of a review comment or a reply for display, by the same rules as a
    /// description: an agent or a remote reviewer wrote it, so it is untrusted text as well.
    /// Only what a note says differs.
    pub fn prepare_comment(body: &str, links: &LinkResolver) -> Self {
        Self::prepare_text(body, links, "comment")
    }

    /// The start of it, at least `lines` lines tall, for a place that shows no more until it is
    /// asked to. `None` when that is all of it, or it cannot be told where to stop.
    pub fn start(&self, lines: usize) -> Option<Self> {
        match self {
            Self::Empty => None,
            Self::Markdown(markdown) => {
                start_of(markdown, description_options(), lines).map(Self::Markdown)
            }
            Self::Plain { text, note } => {
                let end = text
                    .match_indices('\n')
                    .nth(lines.saturating_sub(1))
                    .map(|(at, _)| at);
                let end = end.unwrap_or(text.len()).min(lines * LINE_BYTES);
                let end = text.floor_char_boundary(end);
                (end < text.trim_end().len()).then(|| Self::Plain {
                    text: text[..end].to_string(),
                    note: note.clone(),
                })
            }
        }
    }

    /// Prepares `body`, a text the note calls `noun`.
    pub(crate) fn prepare_text(body: &str, links: &LinkResolver, noun: &str) -> Self {
        if body.trim().is_empty() {
            return Self::Empty;
        }
        if body.len() > MAX_DESCRIPTION_BYTES {
            return Self::plain(
                body,
                format!(
                    "This {noun} is larger than {}, which is too large to format.",
                    format_byte_size(MAX_DESCRIPTION_BYTES as u64)
                ),
            );
        }
        match settle(body, links) {
            Some(markdown) if markdown.trim().is_empty() => Self::Empty,
            Some(markdown) => Self::Markdown(escaped_brackets_as_references(
                markdown,
                description_options(),
            )),
            None => Self::plain(body, format!("This {noun} could not be formatted.")),
        }
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    pub(crate) fn plain(body: &str, reason: String) -> Self {
        let shown = clip_to_lines(body, MAX_PLAIN_DESCRIPTION_BYTES);
        let note = if shown.len() < body.len() {
            format!(
                "{reason} Showing the first {} as plain text.",
                format_byte_size(shown.len() as u64)
            )
        } else {
            format!("{reason} Showing it as plain text.")
        };
        Self::Plain {
            text: shown.trim_end().to_string(),
            note,
        }
    }
}

/// Comment and reply bodies prepared for display, one entry per distinct text, for a frontend
/// that shows many of them: each body is prepared ([`Description::prepare_comment`]) once, when
/// it is first handed to [`Self::refresh`], and never while a frame is drawn. `T` is what the
/// frontend makes of a prepared body (a parsed document, the pieces of its alerts).
///
/// A body is looked up by its text, so a comment that is edited is prepared again and one
/// whose text is unchanged is not, whatever else about it changed (its state, its replies).
#[derive(Clone, Debug)]
pub struct PreparedBodies<T> {
    links: LinkResolver,
    entries: HashMap<String, T>,
}

impl<T> Default for PreparedBodies<T> {
    fn default() -> Self {
        Self {
            links: LinkResolver::default(),
            entries: HashMap::new(),
        }
    }
}

impl<T> PreparedBodies<T> {
    /// Makes the entries the bodies shown now: a body not prepared yet is prepared and handed
    /// to `make`, and a body no longer among `bodies` is forgotten, so what is kept is bounded
    /// by what is shown. When `links` differs from the resolver the entries were prepared
    /// with, every body is prepared again: what its references link to may have changed.
    pub fn refresh<'a>(
        &mut self,
        links: &LinkResolver,
        bodies: impl IntoIterator<Item = &'a str>,
        mut make: impl FnMut(Description) -> T,
    ) {
        if *links != self.links {
            self.links = links.clone();
            self.entries.clear();
        }
        let mut kept = HashMap::with_capacity(self.entries.len());
        for body in bodies {
            if kept.contains_key(body) {
                continue;
            }
            let (key, entry) = match self.entries.remove_entry(body) {
                Some(kept_entry) => kept_entry,
                None => (
                    body.to_string(),
                    make(Description::prepare_comment(body, links)),
                ),
            };
            kept.insert(key, entry);
        }
        self.entries = kept;
    }

    /// What `body` was made into, when it was among the bodies of the last refresh.
    pub fn get(&self, body: &str) -> Option<&T> {
        self.entries.get(body)
    }

    /// What every body was made into, in no particular order.
    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.entries.values_mut()
    }

    /// How many distinct bodies are kept.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// The start of `text`, at most `max_bytes` long, ending after a whole line when it has one.
fn clip_to_lines(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    match text[..end].rfind('\n') {
        Some(newline) => &text[..=newline],
        None => &text[..end],
    }
}

/// Whether a link written here may point to `url`: an http(s) address that can be written
/// as a Markdown link destination without changing what surrounds it.
fn linkable(url: &str) -> bool {
    is_http_url(url) && !url.contains(['<', '>', '|', '\\'])
}

/// Rewrites `source` until a pass changes nothing, so the result holds nothing a pass would
/// still remove. `None` when a pass fails or the text does not settle.
fn settle(source: &str, links: &LinkResolver) -> Option<String> {
    let mut link_budget = MAX_ADDED_LINK_BYTES;
    let mut current = rewrite(source, links, &mut link_budget)?;
    if current == source {
        return Some(current);
    }
    for _ in 1..MAX_PASSES {
        let next = rewrite(&current, links, &mut link_budget)?;
        if next == current {
            return Some(current);
        }
        current = next;
    }
    None
}

/// A link whose text is being read.
struct OpenLink {
    range: Range<usize>,
    keep: bool,
    /// Where its text starts and ends in the source, once any of it was seen.
    inner: Option<Range<usize>>,
}

/// An image whose alt text is being read.
struct OpenImage {
    range: Range<usize>,
    src: String,
    alt: String,
}

struct Rewriter<'a> {
    source: &'a str,
    links: &'a LinkResolver,
    /// Bytes that links may still add; at zero, references stay text.
    link_budget: &'a mut usize,
    /// Replacements of source ranges, in no particular order.
    edits: Vec<(Range<usize>, String)>,
    /// Plain text waiting to be searched for references: adjoining text events are one run.
    run: Option<Range<usize>>,
    in_code_block: bool,
    /// Depth inside table cells and headings, where a line break would end the block.
    one_line: usize,
    open_links: Vec<OpenLink>,
    open_images: Vec<OpenImage>,
    /// An HTML comment was opened on an earlier line of the HTML block being read.
    in_comment: bool,
    /// The `<kbd>` element that was replaced by inline code last: nothing inside it is read.
    key: Range<usize>,
}

/// One pass over `source` as described in the module documentation. `None` when the
/// replacements do not fit together, which leaves the caller to show the text as it is.
fn rewrite(source: &str, links: &LinkResolver, link_budget: &mut usize) -> Option<String> {
    let mut rewriter = Rewriter {
        source,
        links,
        link_budget,
        edits: Vec::new(),
        run: None,
        in_code_block: false,
        one_line: 0,
        open_links: Vec::new(),
        open_images: Vec::new(),
        in_comment: false,
        key: 0..0,
    };
    for (event, range) in Parser::new_ext(source, description_options()).into_offset_iter() {
        rewriter.event(event, range);
    }
    rewriter.end_run();
    apply_edits(source, rewriter.edits)
}

impl Rewriter<'_> {
    fn event(&mut self, event: Event<'_>, range: Range<usize>) {
        if !matches!(event, Event::Text(_)) {
            self.end_run();
        }
        if !matches!(event, Event::End(_)) {
            for link in &mut self.open_links {
                let inner = link.inner.get_or_insert_with(|| {
                    // The backslash of an escape is part of what the text is written as.
                    let escaped =
                        matches!(event, Event::Text(_)) && is_escaped(self.source, range.start);
                    range.start - usize::from(escaped)..range.end
                });
                inner.start = inner.start.min(range.start);
                inner.end = inner.end.max(range.end);
            }
        }
        // What a key that became inline code holds was replaced with it.
        if self.key.start <= range.start && range.end <= self.key.end {
            return;
        }
        match event {
            Event::Start(tag) => self.start(tag, range),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => self.text(&text, range),
            Event::Code(code) => {
                if let Some(image) = self.open_images.last_mut() {
                    image.alt.push_str(&code);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some(image) = self.open_images.last_mut() {
                    image.alt.push(' ');
                }
            }
            Event::Html(_) => {
                let source = self.source;
                let line = &source[range.clone()];
                let (body, newline) = match line.strip_suffix('\n') {
                    Some(body) => (body, "\n"),
                    None => (line, ""),
                };
                let mut text = self.html(body, true, true);
                // Indentation means nothing in HTML and would make a code block of it here.
                let indent = text.len() - text.trim_start_matches([' ', '\t']).len();
                text.drain(..indent);
                text.push_str(newline);
                self.edits.push((range, text));
            }
            // Inside an image's alt text the whole image is replaced, HTML and all.
            Event::InlineHtml(_) if self.open_images.is_empty() => {
                let source = self.source;
                if let Some((key, element)) = key_at(source, &range) {
                    self.edits.push((element.clone(), format!("`{key}`")));
                    self.key = element;
                    return;
                }
                // Whether the line ends right after this piece.
                let after = source[range.end..].trim_start_matches([' ', '\t']);
                let line_ends = after.is_empty() || after.starts_with(['\n', '\r']);
                let text = self.html(&source[range.clone()], false, line_ends);
                self.edits.push((range, text));
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>, range: Range<usize>) {
        match tag {
            Tag::CodeBlock(_) => self.in_code_block = true,
            Tag::HtmlBlock => self.in_comment = false,
            Tag::Heading { .. } | Tag::TableCell => self.one_line += 1,
            // A link the author wrote stays as written when it is a web address.
            Tag::Link { dest_url, .. } => self.open_links.push(OpenLink {
                range,
                keep: is_http_url(&dest_url),
                inner: None,
            }),
            Tag::Image { dest_url, .. } => self.open_images.push(OpenImage {
                range,
                src: dest_url.to_string(),
                alt: String::new(),
            }),
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::CodeBlock => self.in_code_block = false,
            TagEnd::HtmlBlock => self.in_comment = false,
            TagEnd::Heading(_) | TagEnd::TableCell => {
                self.one_line = self.one_line.saturating_sub(1);
            }
            TagEnd::Link => {
                let Some(link) = self.open_links.pop() else {
                    return;
                };
                if link.keep || !self.open_images.is_empty() {
                    return;
                }
                // Not an address a description may link to: keep the text, drop the rest.
                match link.inner {
                    Some(inner) => {
                        self.edits
                            .push((link.range.start..inner.start, String::new()));
                        self.edits.push((inner.end..link.range.end, String::new()));
                    }
                    None => self.edits.push((link.range, String::new())),
                }
            }
            TagEnd::Image => {
                let Some(image) = self.open_images.pop() else {
                    return;
                };
                match self.open_images.last_mut() {
                    // An image inside another's alt text is part of that text.
                    Some(outer) => outer.alt.push_str(&image.alt),
                    None => {
                        let text = image_placeholder(&image.alt, &image.src, self.in_kept_link());
                        self.edits.push((image.range, text));
                    }
                }
            }
            _ => {}
        }
    }

    fn text(&mut self, text: &str, range: Range<usize>) {
        if let Some(image) = self.open_images.last_mut() {
            image.alt.push_str(text);
            self.end_run();
            return;
        }
        // Text that is not the source as written (an entity, an escape) is left alone.
        let searchable =
            !self.in_code_block && !self.in_kept_link() && text == &self.source[range.clone()];
        if !searchable {
            self.end_run();
            return;
        }
        match &mut self.run {
            Some(run) if run.end == range.start => run.end = range.end,
            _ => {
                self.end_run();
                self.run = Some(range);
            }
        }
    }

    fn in_kept_link(&self) -> bool {
        self.open_links.iter().any(|link| link.keep)
    }

    /// Turns the references and URLs of the collected run of text into links.
    fn end_run(&mut self) {
        let Some(run) = self.run.take() else {
            return;
        };
        if *self.link_budget == 0 {
            return;
        }
        let text = &self.source[run.clone()];
        // A backslash right before the run escapes its first character.
        let escaped = self.source[..run.start].ends_with('\\');
        for link in self.links.links_in_text(text) {
            let written = &text[link.range.clone()];
            if (escaped && link.range.start == 0)
                || !linkable(&link.url)
                || written.contains(['|', '\n'])
            {
                continue;
            }
            let replacement = if link.is_url {
                format!("<{written}>")
            } else {
                format!("[{}](<{}>)", escape_markdown(written), link.url)
            };
            let cost = replacement.len().saturating_sub(written.len());
            if cost > *self.link_budget {
                *self.link_budget = 0;
                return;
            }
            *self.link_budget -= cost;
            self.edits.push((
                run.start + link.range.start..run.start + link.range.end,
                replacement,
            ));
        }
    }

    /// What is left of a piece of HTML: its text, without comments and tags. `block` says the
    /// piece is one line of an HTML block, which may hold text and may end inside a comment.
    /// `ends_line` says nothing follows the piece on its line.
    fn html(&mut self, fragment: &str, block: bool, ends_line: bool) -> String {
        let mut out = String::new();
        let mut at = 0;
        // Bytes read looking for the end of something that turned out to be no tag. A line
        // made of thousands of `<` that never close would otherwise be read to its end once
        // per `<`; past a few times its length, the rest of the line is taken as text.
        let mut wasted = 0;
        let waste_limit = 4 * fragment.len();
        while at < fragment.len() {
            if self.in_comment {
                match fragment[at..].find("-->") {
                    Some(close) => {
                        at += close + 3;
                        self.in_comment = false;
                    }
                    None => break,
                }
                continue;
            }
            let Some(open) = fragment[at..].find('<').map(|i| at + i) else {
                out.push_str(&fragment[at..]);
                break;
            };
            out.push_str(&fragment[at..open]);
            let rest = &fragment[open..];
            if rest.starts_with("<!--") {
                // Only an HTML block can leave a comment open at the end of a line.
                self.in_comment = true;
                at = open + 4;
                if !block && !fragment[at..].contains("-->") {
                    break;
                }
                continue;
            }
            if wasted > waste_limit {
                // Nothing more on this line is read as a tag: it is shown as the text it is.
                out.push_str(&rest.replace('<', "&lt;"));
                break;
            }
            match HtmlTag::parse(rest) {
                Ok(tag) => {
                    at = open + tag.len;
                    let line_ends = ends_line && fragment[at..].trim().is_empty();
                    self.html_tag(&tag, block, line_ends, &mut out);
                }
                Err(read) if block => {
                    // Not a tag: shown as the text it is.
                    out.push_str("&lt;");
                    at = open + 1;
                    wasted += read;
                }
                // Inline HTML is one whole construct; one that is no tag is dropped.
                Err(_) => break,
            }
        }
        if !block {
            self.in_comment = false;
        }
        out
    }

    fn html_tag(&self, tag: &HtmlTag<'_>, block: bool, line_ends: bool, out: &mut String) {
        // Ends the line where one may end, and is a space where it may not.
        let line_break = |out: &mut String| {
            if self.one_line > 0 {
                out.push(' ');
            } else if line_ends {
                out.push_str("  ");
            } else {
                out.push_str("  \n");
            }
        };
        match (tag.name.as_str(), tag.closing) {
            ("summary", false) => out.push_str(SUMMARY_MARK),
            ("summary", true) | ("br", _) => line_break(out),
            ("img", false) => {
                let src = tag.attribute("src").unwrap_or_default();
                let alt = tag.attribute("alt").unwrap_or_default();
                out.push_str(&image_placeholder(
                    &alt,
                    &src,
                    !block && self.in_kept_link(),
                ));
            }
            _ => {}
        }
    }
}

/// Longest name of a key that is shown as inline code.
const MAX_KEY_BYTES: usize = 32;

/// The key a `<kbd>` element names, when the tag at `open` starts one that is written on one
/// line and holds nothing but the name: the name, and the element from `<kbd>` to `</kbd>`.
/// Such a key is shown as inline code. Any other `<kbd>` is HTML like the rest: its tags
/// are removed and its text stays.
fn key_at<'a>(source: &'a str, open: &Range<usize>) -> Option<(&'a str, Range<usize>)> {
    const CLOSE: &str = "</kbd>";
    if !source[open.clone()].eq_ignore_ascii_case("<kbd>") {
        return None;
    }
    let rest = &source[open.end..];
    let mut window = rest.len().min(MAX_KEY_BYTES + CLOSE.len());
    while !rest.is_char_boundary(window) {
        window -= 1;
    }
    let close = rest[..window].to_ascii_lowercase().find(CLOSE)?;
    let key = &rest[..close];
    // Nothing that is markup, or would be inside inline code: a name is letters, digits and
    // the signs keys are written with.
    let plain = |c: char| {
        c.is_alphanumeric()
            || matches!(
                c,
                ' ' | '+' | '-' | '.' | ',' | '/' | '=' | ';' | '\'' | '(' | ')' | '?'
            )
            || (!c.is_ascii() && !c.is_whitespace() && !c.is_control())
    };
    (!key.trim().is_empty() && key.chars().all(plain))
        .then(|| (key, open.start..open.end + close + CLOSE.len()))
}

/// What stands in for an image: `[image: alt]`, a link to the image's address when it has one
/// a description may link to. `in_link` says the image is already inside a link.
pub(crate) fn image_placeholder(alt: &str, src: &str, in_link: bool) -> String {
    let alt = alt.split_whitespace().collect::<Vec<_>>().join(" ");
    let label = if alt.is_empty() {
        "[image]".to_string()
    } else if alt.chars().count() > MAX_ALT_CHARS {
        let cut: String = alt.chars().take(MAX_ALT_CHARS).collect();
        format!("[image: {cut}…]")
    } else {
        format!("[image: {alt}]")
    };
    let label = escape_markdown(&label);
    if !in_link && linkable(src) {
        format!("[{label}](<{src}>)")
    } else {
        label
    }
}

/// `text` as Markdown that shows exactly `text`: every character Markdown could read as
/// markup is escaped, and control characters are dropped. Brackets and parentheses are written
/// as character references ([`bracket_reference`]).
pub(crate) fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        if let Some(reference) = bracket_reference(ch) {
            out.push_str(reference);
        } else if ch.is_ascii_punctuation() {
            out.push('\\');
            out.push(ch);
        } else if ch.is_whitespace() {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

/// A square bracket or a parenthesis as the character reference that is only ever that
/// character. A backslash is not enough: `\[x\]` and `\(x\)` are formulas to the desktop app's
/// Markdown component, which shows them backslashes and all.
fn bracket_reference(ch: char) -> Option<&'static str> {
    match ch {
        '[' => Some("&lsqb;"),
        ']' => Some("&rsqb;"),
        '(' => Some("&lpar;"),
        ')' => Some("&rpar;"),
        _ => None,
    }
}

/// Whether the character at `at` is one a backslash right before it escapes.
fn is_escaped(source: &str, at: usize) -> bool {
    let backslashes = source.as_bytes()[..at].iter().rev();
    backslashes.take_while(|b| **b == b'\\').count() % 2 == 1
}

/// `markdown` with the brackets and parentheses the author escaped written as
/// [`bracket_reference`] writes them. Code, addresses and the label of a reference link stay as
/// written.
///
/// The Markdown stays the Markdown it was: a definition can be labelled with the very
/// references written here, so when the result would read as anything else (a link more, a
/// footnote), `markdown` is handed back unchanged.
pub(crate) fn escaped_brackets_as_references(markdown: String, options: Options) -> String {
    let escapes = ["\\[", "\\]", "\\(", "\\)"];
    if !escapes.iter().any(|escape| markdown.contains(escape)) {
        return markdown;
    }
    let mut out = String::with_capacity(markdown.len() + markdown.len() / 8);
    let mut at = 0;
    let mut in_code_block = false;
    // The links and images open around the text: whether the text of each is its label, and
    // how many of them there are.
    let mut open: Vec<bool> = Vec::new();
    let mut labels = 0usize;
    for (event, range) in Parser::new_ext(&markdown, options).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(_)) => in_code_block = true,
            Event::End(TagEnd::CodeBlock) => in_code_block = false,
            Event::Start(Tag::Link { link_type, .. } | Tag::Image { link_type, .. }) => {
                let label = text_is_label(link_type);
                labels += usize::from(label);
                open.push(label);
            }
            Event::End(TagEnd::Link | TagEnd::Image) => {
                labels -= usize::from(open.pop() == Some(true));
            }
            // The parser starts a new text after every backslash that escapes, so a bracket
            // that is escaped is the first character of one.
            Event::Text(_) if !in_code_block && labels == 0 => {
                let first = markdown[range.start..].chars().next();
                let Some(reference) = first.and_then(bracket_reference) else {
                    continue;
                };
                if range.start > at && is_escaped(&markdown, range.start) {
                    out.push_str(&markdown[at..range.start - 1]);
                    out.push_str(reference);
                    at = range.start + 1;
                }
            }
            _ => {}
        }
    }
    out.push_str(&markdown[at..]);
    if same_markup(&markdown, &out, options) {
        out
    } else {
        markdown
    }
}

/// An HTML tag at the start of a piece of text.
struct HtmlTag<'a> {
    /// Lower-case name.
    name: String,
    closing: bool,
    /// Everything between the name and the closing `>`.
    attributes: &'a str,
    /// Bytes from `<` to `>`.
    len: usize,
}

impl<'a> HtmlTag<'a> {
    /// Reads a tag that starts at the first byte of `text` and ends in it. A `>` inside a
    /// quoted attribute value does not end the tag. When there is no tag, the error is how
    /// many bytes were read to find that out.
    fn parse(text: &'a str) -> Result<Self, usize> {
        let rest = text.strip_prefix('<').ok_or(0usize)?;
        let (closing, rest) = match rest.strip_prefix('/') {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        let name_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
            .count();
        if name_len == 0 || !rest.as_bytes()[0].is_ascii_alphabetic() {
            return Err(name_len);
        }
        let after = &rest[name_len..];
        if !after.starts_with(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/') {
            return Err(name_len);
        }
        let mut quote: Option<u8> = None;
        let end = after.bytes().position(|b| match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
                false
            }
            None => {
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                }
                b == b'>'
            }
        });
        let Some(end) = end else {
            return Err(text.len());
        };
        Ok(Self {
            name: rest[..name_len].to_ascii_lowercase(),
            closing,
            attributes: &after[..end],
            len: text.len() - after.len() + end + 1,
        })
    }

    /// The value of an attribute, with the few character references a URL or an alt text
    /// commonly holds decoded.
    fn attribute(&self, wanted: &str) -> Option<String> {
        let mut rest = self.attributes;
        loop {
            rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
            if rest.is_empty() {
                return None;
            }
            let name_len = rest
                .find(|c: char| c.is_ascii_whitespace() || matches!(c, '=' | '/'))
                .unwrap_or(rest.len());
            let name = &rest[..name_len];
            rest = rest[name_len..].trim_start();
            let mut value = "";
            if let Some(after) = rest.strip_prefix('=') {
                let after = after.trim_start();
                let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''));
                (value, rest) = match quote {
                    Some(q) => match after[1..].find(q) {
                        Some(close) => (&after[1..1 + close], &after[close + 2..]),
                        None => (&after[1..], ""),
                    },
                    None => {
                        let len = after
                            .find(|c: char| c.is_ascii_whitespace())
                            .unwrap_or(after.len());
                        (&after[..len], &after[len..])
                    }
                };
            } else if name.is_empty() {
                // Neither a name nor a value: skip the character so the scan moves on.
                let skip = rest.chars().next().map_or(0, char::len_utf8);
                rest = &rest[skip..];
                continue;
            }
            if name.eq_ignore_ascii_case(wanted) {
                return Some(
                    value
                        .replace("&quot;", "\"")
                        .replace("&#39;", "'")
                        .replace("&lt;", "<")
                        .replace("&gt;", ">")
                        .replace("&amp;", "&"),
                );
            }
        }
    }
}

/// Applies the replacements to `source`. `None` when two of them overlap or one does not
/// fall on character boundaries.
pub(crate) fn apply_edits(source: &str, mut edits: Vec<(Range<usize>, String)>) -> Option<String> {
    edits.retain(|(range, text)| !(range.is_empty() && text.is_empty()));
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    let mut out = String::with_capacity(source.len() + source.len() / 8);
    let mut at = 0;
    for (range, text) in &edits {
        if range.start < at
            || range.end < range.start
            || range.end > source.len()
            || !source.is_char_boundary(range.start)
            || !source.is_char_boundary(range.end)
        {
            return None;
        }
        out.push_str(&source[at..range.start]);
        out.push_str(text);
        at = range.end;
    }
    out.push_str(&source[at..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autolinks::Autolink;
    use crate::markdown::{MdBlock, MdBlockKind, MdSpan};
    use crate::providers::github::GitHubRepoRef;

    fn resolver() -> LinkResolver {
        LinkResolver::new(
            vec![Autolink {
                key_prefix: "PROJ-".into(),
                url_template: "https://jira.example.com/browse/PROJ-<num>".into(),
                is_alphanumeric: false,
            }],
            Some(GitHubRepoRef {
                host: "github.com".into(),
                owner: "acme".into(),
                repo: "widgets".into(),
            }),
        )
    }

    #[test]
    fn a_comment_is_prepared_by_the_rules_of_a_description() {
        let r = resolver();
        let body = "> [!WARNING]\n> Run `cargo test` first.\n\n<b>bold</b> ![x](https://e.com/x.png) see #12 and [file](../secret.txt)";
        let Description::Markdown(markdown) = Description::prepare_comment(body, &r) else {
            panic!("expected Markdown");
        };
        assert_eq!(
            markdown,
            markdown_of(body),
            "the same text as a description"
        );
        assert!(!markdown.contains("<b>"), "{markdown}");
        assert!(
            markdown.contains(r"[&lsqb;image\: x&rsqb;](<https://e.com/x.png>)"),
            "{markdown}"
        );
        assert!(markdown.contains("https://github.com/acme/widgets/issues/12"));
        assert!(!markdown.contains("secret.txt"), "{markdown}");
        assert!(matches!(
            parse_prepared(&markdown).blocks.first().map(|b| &b.kind),
            Some(MdBlockKind::Quote {
                alert: Some(crate::markdown::AlertKind::Warning),
                ..
            })
        ));
    }

    #[test]
    fn an_oversized_comment_is_plain_text_with_a_note_about_a_comment() {
        let body = "word ".repeat(MAX_DESCRIPTION_BYTES / 5 + 10);
        let Description::Plain { text, note } = Description::prepare_comment(&body, &resolver())
        else {
            panic!("expected plain text");
        };
        assert!(note.starts_with("This comment is larger than"), "{note}");
        assert!(text.len() <= MAX_PLAIN_DESCRIPTION_BYTES);
    }

    #[test]
    fn prepared_bodies_prepare_each_text_once_and_forget_what_is_not_shown() {
        let r = resolver();
        let mut bodies = PreparedBodies::default();
        let made = std::cell::Cell::new(0);
        let count = |d: Description| {
            made.set(made.get() + 1);
            d
        };
        bodies.refresh(&r, ["one `a`", "two", "one `a`"], count);
        assert_eq!((made.get(), bodies.len()), (2, 2));
        bodies.refresh(&r, ["one `a`", "three"], count);
        assert_eq!(made.get(), 3, "only the new text is prepared");
        assert!(
            bodies.get("two").is_none(),
            "a text no longer shown is forgotten"
        );
        assert_eq!(
            bodies.get("one `a`"),
            Some(&Description::Markdown("one `a`".to_string()))
        );
        bodies.refresh(&LinkResolver::default(), ["one `a`"], count);
        assert_eq!(made.get(), 4, "other links prepare every text again");
    }

    fn markdown_of(body: &str) -> String {
        markdown(body)
    }

    fn markdown(body: &str) -> String {
        match Description::prepare(body, &resolver()) {
            Description::Markdown(markdown) => markdown,
            other => panic!("expected Markdown, got {other:?}"),
        }
    }

    fn spans_of(blocks: &[MdBlock], out: &mut Vec<MdSpan>) {
        for block in blocks {
            match &block.kind {
                MdBlockKind::Heading { text, .. } | MdBlockKind::Paragraph { text } => {
                    out.extend(text.iter().cloned());
                }
                MdBlockKind::Table { head, rows, .. } => {
                    for cell in head.iter().chain(rows.iter().flatten()) {
                        out.extend(cell.iter().cloned());
                    }
                }
                MdBlockKind::List { items, .. } => {
                    for item in items {
                        spans_of(&item.blocks, out);
                    }
                }
                MdBlockKind::Quote { blocks, .. } => spans_of(blocks, out),
                MdBlockKind::CodeBlock { .. } | MdBlockKind::Rule | MdBlockKind::Html { .. } => {}
            }
        }
    }

    /// The prepared description as the TUI parses it.
    fn parsed(body: &str) -> (MarkdownDoc, Vec<MdSpan>) {
        let doc = parse_prepared(&markdown(body));
        let mut spans = Vec::new();
        spans_of(&doc.blocks, &mut spans);
        (doc, spans)
    }

    /// Link text and destination of every link, in order; a link's runs are joined.
    fn links(spans: &[MdSpan]) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let mut last: Option<&str> = None;
        for span in spans {
            match (&span.link, out.last_mut()) {
                (Some(url), Some(open)) if last == Some(url.as_str()) => {
                    open.0.push_str(&span.text);
                }
                (Some(url), _) => out.push((span.text.clone(), url.clone())),
                (None, _) => {}
            }
            last = span.link.as_deref();
        }
        out
    }

    fn text(spans: &[MdSpan]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    fn has_html(blocks: &[MdBlock]) -> bool {
        blocks.iter().any(|block| match &block.kind {
            MdBlockKind::Html { .. } => true,
            MdBlockKind::List { items, .. } => items.iter().any(|i| has_html(&i.blocks)),
            MdBlockKind::Quote { blocks, .. } => has_html(blocks),
            _ => false,
        })
    }

    /// A description is not a file: one that starts like front matter is the Markdown it
    /// always was, a rule and then a heading underlined by the second `---`.
    #[test]
    fn a_description_that_starts_with_a_rule_has_no_front_matter() {
        for body in [
            "---\nname: verify\ndescription: Checks things.\n---\n\nBody\n",
            "+++\ntitle = \"x\"\n+++\n\nBody\n",
            "---\n\nSummary\n\n---\n\nBody\n",
        ] {
            let (doc, _) = parsed(body);
            assert!(doc.front_matter.is_none(), "{body:?}");
            assert!(!doc.blocks.is_empty(), "{body:?}");
        }
        let (doc, _) = parsed("---\nname: verify\ndescription: Checks things.\n---\n\nBody\n");
        assert_eq!(doc.blocks[0].kind, MdBlockKind::Rule);
        let MdBlockKind::Heading {
            level,
            text: heading,
        } = &doc.blocks[1].kind
        else {
            panic!("{:?}", doc.blocks);
        };
        assert_eq!(
            (*level, text(heading).as_str()),
            (2, "name: verify description: Checks things.")
        );
        assert_eq!(doc.blocks.len(), 3);
    }

    #[test]
    fn an_empty_or_comment_only_description_is_empty() {
        let r = resolver();
        assert_eq!(Description::prepare("", &r), Description::Empty);
        assert_eq!(Description::prepare("  \n\n", &r), Description::Empty);
        assert_eq!(
            Description::prepare(
                "<!-- Describe your change -->\n\n<!--\nchecklist\n-->\n",
                &r
            ),
            Description::Empty
        );
    }

    #[test]
    fn ordinary_markdown_is_kept_as_written() {
        let body = "## Summary\n\n- [x] done\n- [ ] todo\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n\
                    ```rust\nfn main() {}\n```\n\n> quote\n\n---\n\n**bold** and `code`\n";
        assert_eq!(markdown(body), body);
    }

    #[test]
    fn html_comments_are_removed_wherever_they_are() {
        let body = "<!-- template hint -->\n## Title\n\nbefore <!-- inline\ncomment --> after\n\n\
                    <!--\nmulti\nline\n-->\n\nlast\n";
        let (doc, spans) = parsed(body);
        let shown = text(&spans);
        assert_eq!(shown, "Titlebefore  afterlast");
        assert!(!has_html(&doc.blocks));
        // A comment marker inside code is code.
        let code = markdown("`<!-- kept -->`\n\n```\n<!-- kept too -->\n```\n");
        assert!(code.contains("<!-- kept -->") && code.contains("<!-- kept too -->"));
    }

    #[test]
    fn an_unterminated_comment_hides_the_rest_as_the_host_does() {
        let (_, spans) = parsed("shown\n\n<!-- never closed\nhidden\n\nhidden too\n");
        assert_eq!(text(&spans), "shown");
    }

    #[test]
    fn a_key_is_inline_code() {
        let shown = |body: &str| {
            let (_, spans) = parsed(body);
            spans
                .iter()
                .map(|s| (s.text.clone(), s.code))
                .collect::<Vec<_>>()
        };
        let text = |t: &str| (t.to_string(), false);
        let code = |t: &str| (t.to_string(), true);
        assert_eq!(
            shown("Press <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<KBD>P</KBD>, or <kbd>⌘K</kbd>."),
            [
                text("Press "),
                code("Ctrl"),
                text("+"),
                code("Shift"),
                text("+"),
                code("P"),
                text(", or "),
                code("⌘K"),
                text(".")
            ]
        );
        // What a key holds is its name: a reference in it is not a link.
        let (_, spans) = parsed("<kbd>GH-12</kbd> and GH-12");
        assert_eq!(spans[0].text, "GH-12");
        assert!(spans[0].code && spans[0].link.is_none());
        assert_eq!(links(&spans).len(), 1);
        // In a heading, a table cell and the text of a link.
        assert_eq!(
            markdown(
                "# <kbd>F1</kbd>\n\n|a|\n|-|\n|<kbd>F2</kbd>|\n\n[<kbd>F3</kbd>](https://example.com)\n"
            ),
            "# `F1`\n\n|a|\n|-|\n|`F2`|\n\n[`F3`](https://example.com)\n"
        );

        // Anything else in a `<kbd>` is HTML like the rest: the tags go, the text stays.
        for (body, expected) in [
            ("a<kbd></kbd>b", "ab"),
            ("a<kbd> </kbd>b", "a b"),
            ("<kbd>a*b</kbd>", "a*b"),
            ("<kbd>`</kbd>", "`"),
            ("<kbd>a<b>c</b></kbd>", "ac"),
            ("<kbd>never closed", "never closed"),
            ("<kbd class=\"x\">K</kbd>", "K"),
            (
                "<kbd>a name that is far too long to be the name of a key</kbd>",
                "a name that is far too long to be the name of a key",
            ),
            ("<sub>low</sub> and <sup>high</sup>", "low and high"),
        ] {
            let (_, spans) = parsed(body);
            assert!(spans.iter().all(|s| !s.code), "{body:?}: {spans:?}");
            let shown: String = spans.iter().map(|s| s.text.as_str()).collect();
            assert_eq!(shown, expected, "{body:?}");
        }
    }

    #[test]
    fn details_and_summary_leave_their_text() {
        let body = "<details>\n<summary>Click <b>me</b></summary>\n\ncontent **md** #5\n\n\
                    </details>\n";
        let (doc, spans) = parsed(body);
        assert!(!has_html(&doc.blocks));
        assert_eq!(text(&spans), "▸ Click mecontent md #5");
        assert_eq!(
            links(&spans),
            [(
                "#5".to_string(),
                "https://github.com/acme/widgets/issues/5".to_string()
            )]
        );
        // On one line, the summary still ends its line.
        let (_, spans) = parsed("<details><summary>One line</summary>\ninner text\n</details>\n");
        assert_eq!(text(&spans), "▸ One lineinner text");
        assert!(spans.iter().any(|s| s.hard_break), "{spans:?}");
    }

    #[test]
    fn other_html_is_dropped_and_never_left_as_html() {
        let body = "<div align=\"center\">\n    <h3>Title &amp; more</h3>\n</div>\n\n\
                    a <kbd>Ctrl</kbd>+<kbd>K</kbd> b<br>c <script>alert(1)</script>\n\n\
                    <script>\nalert(2)\n</script>\n\n<?php echo 1 ?>\n";
        let prepared = markdown(body);
        let doc = parse_prepared(&prepared);
        assert!(!has_html(&doc.blocks), "{prepared}");
        let mut spans = Vec::new();
        spans_of(&doc.blocks, &mut spans);
        let shown = text(&spans);
        assert!(shown.contains("Title & more"), "{shown}");
        assert!(shown.contains("a Ctrl+K b"), "{shown}");
        assert!(
            !shown.contains("<kbd>") && !shown.contains("<script>"),
            "{shown}"
        );
        // What is not a tag is shown as the text it is.
        assert!(shown.contains("<?php echo 1 ?>"), "{shown}");
        // Indented HTML is not turned into a code block.
        assert!(
            !doc.blocks
                .iter()
                .any(|b| matches!(b.kind, MdBlockKind::CodeBlock { .. })),
            "{doc:?}"
        );
    }

    #[test]
    fn references_and_written_urls_become_links() {
        let body = "Closes #37, see acme/platform#12 and PROJ-1180.\n\n\
                    Docs: https://example.com/guide. Code: `#99`, escaped \\#98.\n\n\
                    | Issue | Note |\n|---|---|\n| #7 | PROJ-2 |\n";
        let (_, spans) = parsed(body);
        assert_eq!(
            links(&spans),
            [
                ("#37", "https://github.com/acme/widgets/issues/37"),
                (
                    "acme/platform#12",
                    "https://github.com/acme/platform/issues/12"
                ),
                ("PROJ-1180", "https://jira.example.com/browse/PROJ-1180"),
                ("https://example.com/guide", "https://example.com/guide"),
                ("#7", "https://github.com/acme/widgets/issues/7"),
                ("PROJ-2", "https://jira.example.com/browse/PROJ-2"),
            ]
            .map(|(text, url)| (text.to_string(), url.to_string()))
        );
        assert!(text(&spans).contains("escaped #98"));
    }

    #[test]
    fn a_reference_inside_a_link_or_code_is_left_alone() {
        let body = "[see #5 here](https://example.com/x) and <https://example.com/#6>\n\n\
                    ```\n#7\n```\n";
        let prepared = markdown(body);
        assert_eq!(prepared, body);
    }

    #[test]
    fn only_web_addresses_stay_links() {
        let body = "[web](https://example.com/a) [rel](../../etc/passwd) \
                    [enc](%2e%2e/%2e%2e/secret) [file](file:///etc/passwd) \
                    [js](javascript:alert(1)) [abs](/etc/passwd) <me@example.org> \
                    [ref][r] [data](data:text/html,x)\n\n[r]: ./local.md\n";
        let (_, spans) = parsed(body);
        assert_eq!(
            links(&spans),
            [("web".to_string(), "https://example.com/a".to_string())]
        );
        assert_eq!(
            text(&spans),
            "web rel enc file js abs me@example.org ref data"
        );
        // Nothing is left that a renderer could resolve against the repository or the disk.
        for span in &spans {
            assert!(span.image.is_none(), "{span:?}");
            if let Some(url) = &span.link {
                assert!(is_http_url(url), "{url}");
            }
        }
    }

    #[test]
    fn an_unlinked_link_still_links_the_reference_in_its_text() {
        let (_, spans) = parsed("[#12](../issues/12)\n");
        assert_eq!(
            links(&spans),
            [(
                "#12".to_string(),
                "https://github.com/acme/widgets/issues/12".to_string()
            )]
        );
    }

    #[test]
    fn images_become_placeholders_that_link_to_the_image() {
        let body = "![Screen *shot*](https://img.example/a.png \"title\")\n\n\
                    ![](https://img.example/b.png) ![local](docs/shot.png) \
                    ![data](data:image/png;base64,AAAA)\n\n\
                    [![build](https://img.example/badge.svg)](https://ci.example/run)\n\n\
                    <img width=\"800\" alt=\"GUI &amp; TUI\" src=\"https://img.example/c.png?a=1&amp;b=2\" />\n\n\
                    inline <img src='rel.png' alt=inline> image\n";
        let (doc, spans) = parsed(body);
        assert!(!has_html(&doc.blocks));
        assert!(spans.iter().all(|s| s.image.is_none()), "{spans:?}");
        assert_eq!(
            links(&spans),
            [
                ("[image: Screen shot]", "https://img.example/a.png"),
                ("[image]", "https://img.example/b.png"),
                ("[image: build]", "https://ci.example/run"),
                ("[image: GUI & TUI]", "https://img.example/c.png?a=1&b=2"),
            ]
            .map(|(text, url)| (text.to_string(), url.to_string()))
        );
        let shown = text(&spans);
        assert!(shown.contains("[image: local]"), "{shown}");
        assert!(shown.contains("[image: data]"), "{shown}");
        assert!(shown.contains("inline [image: inline] image"), "{shown}");
        assert!(!shown.contains("base64"), "{shown}");
    }

    #[test]
    fn alt_text_cannot_add_markup_or_a_link() {
        let (_, spans) = parsed(
            "![x](https://evil.example) [y](https://evil.example/2)](https://img.example/a.png)\n",
        );
        // Whatever the alt text holds, the result links only to web addresses and holds no
        // image; the placeholder text is plain.
        assert!(spans.iter().all(|s| s.image.is_none()));
        let (_, spans) = parsed("![**bold** `code` | pipe\nnext](https://img.example/a.png)\n");
        assert_eq!(
            links(&spans),
            [(
                "[image: bold code | pipe next]".to_string(),
                "https://img.example/a.png".to_string()
            )]
        );
        assert!(spans.iter().all(|s| !s.bold && !s.code));
    }

    /// Whether `markdown` holds a bracket or a parenthesis behind the backslash that escapes it.
    fn has_escaped_bracket(markdown: &str) -> bool {
        let mut escaped = false;
        markdown.chars().any(|c| {
            let found = escaped && matches!(c, '[' | ']' | '(' | ')');
            escaped = !escaped && c == '\\';
            found
        })
    }

    #[test]
    fn escaped_text_reads_back_as_written_and_escapes_no_bracket() {
        let ascii: String = (' '..='~').collect();
        for written in [
            ascii.as_str(),
            "[image: a (b) [c]]",
            "\\[x\\] \\(y\\)",
            "](https://evil.example)",
            "&lsqb; &amp; #12",
        ] {
            let escaped = escape_markdown(written);
            assert!(!has_escaped_bracket(&escaped), "{escaped}");
            let (doc, spans) = {
                let doc = parse_prepared(&escaped);
                let mut spans = Vec::new();
                spans_of(&doc.blocks, &mut spans);
                (doc, spans)
            };
            assert_eq!(text(&spans).trim(), written.trim(), "{escaped}");
            assert!(links(&spans).is_empty(), "{escaped}");
            assert!(!has_html(&doc.blocks), "{escaped}");
        }
    }

    #[test]
    fn brackets_the_author_escaped_are_shown_without_their_backslash() {
        for (body, shown) in [
            ("\\[security\\] bump x (\\#12)\n", "[security] bump x (#12)"),
            ("Call \\(a, b\\) now\n", "Call (a, b) now"),
            ("\\[E = mc^2\\]\n", "[E = mc^2]"),
            ("# \\[x\\]\n", "[x]"),
            ("**\\[x\\]**\n", "[x]"),
            ("two \\\\\\[x\\]\n", "two \\[x]"),
        ] {
            let prepared = markdown(body);
            assert!(!has_escaped_bracket(&prepared), "{prepared}");
            let (_, spans) = parsed(body);
            assert_eq!(text(&spans).trim(), shown, "{prepared}");
        }
        // A backslash that is itself escaped escapes nothing, and code is not text.
        for kept in ["a \\\\[x] b\n", "`\\[x\\]`\n", "```\n\\[x\\]\n```\n"] {
            assert_eq!(markdown(kept), kept);
        }
    }

    #[test]
    fn escaped_brackets_stay_when_their_references_would_complete_a_definition() {
        for (body, shown) in [
            (
                "[a \\[b\\]]\n\n[a &lsqb;b&rsqb;]: https://a.example\n",
                "[a [b]]",
            ),
            (
                "[a \\(b\\)]\n\n[a &LPAR;b&rpar;]: https://a.example\n",
                "[a (b)]",
            ),
            (
                "[x][a \\[b\\]]\n\n[a &lsqb;b&rsqb;]: https://a.example\n",
                "[x][a [b]]",
            ),
            (
                "![a \\[b\\]]\n\n[a &lsqb;b&rsqb;]: https://a.example/x.png\n",
                "![a [b]]",
            ),
            ("[a \\[b\\]]\n\n[a &lsqb;b&rsqb;]: ../secret\n", "[a [b]]"),
        ] {
            let (_, spans) = parsed(body);
            assert!(links(&spans).is_empty(), "{body}: {spans:?}");
            assert_eq!(text(&spans), shown, "{body}");
        }
    }

    #[test]
    fn a_reference_and_a_table_keep_their_meaning_around_escaped_brackets() {
        let issue = "https://github.com/acme/widgets/issues/12".to_string();
        for (body, shown, url) in [
            ("\\[#12\\] now\n", "[#12] now", Some(&issue)),
            ("\\(#12\\) now\n", "(#12) now", Some(&issue)),
            ("[\\[#12\\]](../y)\n", "[#12]", Some(&issue)),
            (
                "[\\[x](../y)](https://a.example)\n",
                "[x](https://a.example)",
                None,
            ),
        ] {
            let (_, spans) = parsed(body);
            assert_eq!(text(&spans), shown, "{body}");
            let expected: Vec<_> = url
                .map(|url| ("#12".into(), url.clone()))
                .into_iter()
                .collect();
            let own: Vec<_> = links(&spans)
                .into_iter()
                .filter(|(text, _)| text == "#12")
                .collect();
            assert_eq!(own, expected, "{body}");
        }
        let prepared = markdown(
            "| \\[a\\] \\| \\(b\\) | [\\[c\\]](../y) |\n| --- | --- |\n| [\\|d](../y) | \\[e |\n",
        );
        assert_eq!(
            prepared,
            "| &lsqb;a&rsqb; \\| &lpar;b&rpar; | &lsqb;c&rsqb; |\n| --- | --- |\n| \\|d | &lsqb;e |\n"
        );
    }

    #[test]
    fn an_escaped_bracket_in_a_link_keeps_the_link() {
        let (_, spans) = parsed(
            "[\\[docs\\] (v1)](https://a.example/x) and [\\[local\\] \\*x\\*](../y)\n\n\
             [a\\]b] [c\\]d][]\n\n[a\\]b]: https://a.example/1\n[c\\]d]: https://a.example/2\n",
        );
        assert_eq!(
            links(&spans),
            [
                ("[docs] (v1)", "https://a.example/x"),
                ("a]b", "https://a.example/1"),
                ("c]d", "https://a.example/2"),
            ]
            .map(|(text, url)| (text.to_string(), url.to_string()))
        );
        assert!(text(&spans).contains("and [local] *x*"), "{spans:?}");
    }

    #[test]
    fn a_table_keeps_its_cells_when_they_hold_links_images_and_breaks() {
        let body = "| A | B |\n|---|---|\n| #1<br>two | ![s](https://img.example/s.png) |\n\
                    | https://example.com/a | <!-- c -->x |\n";
        let doc = parse_prepared(&markdown(body));
        let MdBlockKind::Table { head, rows, .. } = &doc.blocks[0].kind else {
            panic!("{doc:?}");
        };
        assert_eq!(head.len(), 2);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.len() == 2), "{rows:?}");
        assert_eq!(text(&rows[0][0]), "#1 two");
        assert_eq!(text(&rows[1][1]), "x");
    }

    #[test]
    fn text_inside_containers_keeps_its_structure() {
        let body = "> quote #9\n> more <!-- c --> text\n\n- item #10\n  cont <b>x</b>\n  - nested PROJ-3\n";
        let doc = parse_prepared(&markdown(body));
        assert!(matches!(doc.blocks[0].kind, MdBlockKind::Quote { .. }));
        let MdBlockKind::List { items, .. } = &doc.blocks[1].kind else {
            panic!("{doc:?}");
        };
        assert_eq!(items.len(), 1);
        let mut spans = Vec::new();
        spans_of(&doc.blocks, &mut spans);
        assert_eq!(links(&spans).len(), 3);
    }

    #[test]
    fn an_oversized_description_is_plain_text_with_a_note() {
        let line = "## heading #1 [x](https://example.com)\n";
        let body = line.repeat(MAX_DESCRIPTION_BYTES / line.len() + 1);
        let Description::Plain { text, note } = Description::prepare(&body, &resolver()) else {
            panic!("expected plain text");
        };
        assert!(text.len() <= MAX_PLAIN_DESCRIPTION_BYTES);
        assert!(text.starts_with("## heading #1"));
        assert!(text.ends_with("(https://example.com)"), "cut inside a line");
        assert_eq!(
            note,
            "This description is larger than 256.0 KiB, which is too large to format. \
             Showing the first 64.0 KiB as plain text."
        );
    }

    #[test]
    fn linking_references_cannot_grow_a_description_without_bound() {
        let body = "#1 ".repeat(MAX_DESCRIPTION_BYTES / 3);
        let prepared = markdown(&body);
        assert!(prepared.len() <= body.len() + MAX_ADDED_LINK_BYTES + 64);
        assert!(prepared.contains("[\\#1](<https://github.com/acme/widgets/issues/1>)"));
    }

    #[test]
    fn overlapping_replacements_fall_back_instead_of_garbling() {
        assert_eq!(
            apply_edits("abcdef", vec![(1..4, "X".into()), (3..5, "Y".into())]),
            None
        );
        assert_eq!(
            apply_edits("abcdef", vec![(4..5, "Y".into()), (1..3, "X".into())]),
            Some("aXdYf".to_string())
        );
        assert_eq!(apply_edits("é", vec![(1..2, String::new())]), None);
    }

    /// What both renderers rely on: read the way they read it, a prepared description holds
    /// no HTML and no image, and every link in it is a web address.
    fn assert_inert(body: &str, markdown: &str) {
        for (event, _) in Parser::new_ext(markdown, description_options()).into_offset_iter() {
            match event {
                Event::Html(html) | Event::InlineHtml(html) => {
                    panic!("HTML {html:?} is left in {markdown:?} (from {body:?})")
                }
                Event::Start(Tag::Image { dest_url, .. }) => {
                    panic!("image {dest_url:?} is left in {markdown:?} (from {body:?})")
                }
                Event::Start(Tag::Link { dest_url, .. }) => assert!(
                    is_http_url(&dest_url),
                    "link to {dest_url:?} is left in {markdown:?} (from {body:?})"
                ),
                _ => {}
            }
        }
        // What a frontend reads is this text with its emoji shortcodes replaced: the TUI the
        // blocks, the desktop app the pieces.
        let mut spans = Vec::new();
        spans_of(&parse_prepared(markdown).blocks, &mut spans);
        for span in &spans {
            assert!(
                span.image.is_none(),
                "image {:?} is read from {markdown:?} (from {body:?})",
                span.image
            );
            assert!(
                span.link.as_deref().is_none_or(is_http_url),
                "link to {:?} is read from {markdown:?} (from {body:?})",
                span.link
            );
        }
        for segment in segments_prepared(markdown) {
            let text = segment.markdown();
            for event in Parser::new_ext(text, description_options()) {
                match event {
                    Event::Html(html) | Event::InlineHtml(html) => {
                        panic!("HTML {html:?} in a piece of {markdown:?} (from {body:?})")
                    }
                    Event::Start(Tag::Image { dest_url, .. }) => {
                        panic!("image {dest_url:?} in a piece of {markdown:?} (from {body:?})")
                    }
                    Event::Start(Tag::Link { dest_url, .. }) => assert!(
                        is_http_url(&dest_url),
                        "link to {dest_url:?} in a piece of {markdown:?} (from {body:?})"
                    ),
                    _ => {}
                }
            }
        }
        // Preparing what is already prepared changes nothing (unless it grew past the cap,
        // which is then shown as plain text).
        if markdown.len() <= MAX_DESCRIPTION_BYTES {
            assert_eq!(
                Description::prepare(markdown, &resolver()),
                Description::Markdown(markdown.to_string()),
                "not settled (from {body:?})"
            );
        }
    }

    const HOSTILE: &[&str] = &[
        "<",
        "<!--",
        "<!-->",
        "-->",
        "<<!-- x -->script>alert(1)</script>",
        "<scr<b>ipt>alert(1)</script>",
        "<img",
        "<img src=>",
        "<img src=\"",
        "<img src='https://a.example/x.png' alt=\"un>closed>",
        "<img src=\"https://a.example/x.png\" alt=\"](javascript:alert(1)) [x\">",
        "<a href=\"javascript:alert(1)\">x</a>",
        "[a](<javascript:alert(1)>)",
        "[[a](x)](javascript:alert(1))",
        "[[[a](x)](y)](../../etc/passwd)",
        "[a][b](../secret.md)",
        "[](x) ![]() []() <>",
        "![a](b ![c](d) e)",
        "![a](x)](file:///etc/passwd)",
        "[![a](x)](../up.md)",
        "[x]: javascript:alert(1)\n\n[x] [x][] [y][x]",
        "[^x]: javascript:alert(1)\n\n[^x]",
        "[#1]: file:///etc/passwd\n\n[#1] #1",
        "\\",
        "\\[a](../x)",
        "&#x3C;script&#x3E; &lt;b&gt; &#91;a&#93;(../x)",
        "> <details>\n> <summary>s</summary>\n> text [l](../x)\n> </details>",
        "- <!-- a\n  b -->\n- c",
        "|a|\n|-|\n|<!-- x|\n",
        "|a|b|\n|-|-|\n|[x](../y)|<img src=x>|\n",
        "<summary>\u{0}\u{202e}</summary>",
        "<div>\n[a](../x) ![b](../y) #5\n</div>",
        "<p>[a]</p>\n(javascript:alert(1))",
        "<b>[a]</b>(../x)",
        "[a]<!-- -->(../x)",
        "![a]<!-- -->(../x.png)",
        "<https://ok.example/a|b> <mailto:a@b.example> <file:///etc/passwd>",
        "```\n<script>\n```\n<script>",
        "    <script>indented code</script>\n",
        "<kbd>Ctrl</kbd>",
        "` <kbd>K</kbd> [a](../x)",
        "[<kbd>K</kbd>](javascript:alert(1)) <kbd>`</kbd> <kbd><script></kbd>",
        "<kbd>a</kbd><kbd>b</kbd>`<kbd>c",
        // Text that is a link only once an emoji stands in it, or once its quote marks are
        // taken off.
        "See [:rocket:] now\n\n[🚀]: file:///etc/passwd",
        "[:x: :rocket:]\n\n[❌ 🚀]: javascript:alert(1)\n\n[:x: :rocket:]: https://ok.example/",
        "[the full report]\n--\n[the full report]: file:///etc/passwd",
        "`inline\n--\n![pixel](https://tracker.example/p.png) [run](javascript:alert(1))\n<img src=\"https://tracker.example/q.png\">\n`",
        "\tfoo [a](../x)\n\t\t<script>",
    ];

    #[test]
    fn an_alert_in_a_description_is_an_alert() {
        use crate::markdown::AlertKind;

        let prepared = markdown("Intro #5\n\n> [!WARNING]\n> Breaks #12, see <b>notes</b>.\n");
        let doc = parse_prepared(&prepared);
        let MdBlockKind::Quote { alert, blocks } = &doc.blocks[1].kind else {
            panic!("{doc:?}");
        };
        assert_eq!(*alert, Some(AlertKind::Warning));
        let mut spans = Vec::new();
        spans_of(blocks, &mut spans);
        assert_eq!(text(&spans), "Breaks #12, see notes.");
        assert_eq!(
            links(&spans),
            vec![(
                "#12".to_string(),
                "https://github.com/acme/widgets/issues/12".to_string()
            )]
        );

        let segments = segments_prepared(&prepared);
        assert_eq!(segments.len(), 2);
        assert!(
            matches!(
                &segments[1],
                MdSegment::Alert { kind: AlertKind::Warning, body } if body.contains("[\\#12](<https://github.com/acme/widgets/issues/12>)")
            ),
            "{segments:?}"
        );
    }

    #[test]
    fn the_pieces_of_a_hostile_description_are_as_inert_as_the_whole() {
        let r = resolver();
        let quoted =
            |case: &str| -> String { case.lines().map(|line| format!("> {line}\n")).collect() };
        let mut bodies: Vec<String> = vec![
            // A line of `-` without a quote mark, which is text behind the quote and the
            // underline of a heading without it.
            "> [!NOTE]\n> Read this first.\n>\n> [the full report]\n--\n[the full report]: file:///etc/passwd\n".to_string(),
            "> [!NOTE]\n> Summary.\n>\n> `inline\n--\n![pixel](https://tracker.example/p.png) [run](javascript:alert(1))\n<img src=\"https://tracker.example/q.png\">\n`\n".to_string(),
            "> [!NOTE]\n> a\n>\n> \t[a](../x) <script>\n".to_string(),
        ];
        for case in HOSTILE {
            // Under the marker, after an alert, and around one.
            bodies.push(format!("> [!NOTE]\n{}", quoted(case)));
            bodies.push(format!("> [!NOTE]\n>\n{}", quoted(case)));
            bodies.push(format!("> [!NOTE]\n> text\n{case}"));
            bodies.push(format!("{case}\n\n> [!TIP]\n> text\n\n{case}"));
            for other in HOSTILE {
                bodies.push(format!("{case}\n> [!NOTE]\n{}", quoted(other)));
                bodies.push(format!("> [!CAUTION]\n{}{other}", quoted(case)));
            }
        }
        let mut cut = 0;
        for body in &bodies {
            let Description::Markdown(markdown) = Description::prepare(body, &r) else {
                continue;
            };
            // The pieces are looked at there, with the description itself.
            assert_inert(body, &markdown);
            cut += usize::from(segments_prepared(&markdown).len() > 1);
        }
        // The cases are about pieces: many of them must have been cut. Not all can be: a
        // case that reads differently without its quote marks leaves its description whole.
        assert!(cut > bodies.len() / 3, "{cut} of {} cut", bodies.len());
    }

    #[test]
    fn hostile_input_leaves_no_html_no_image_and_only_web_links() {
        let r = resolver();
        let mut bodies: Vec<String> = Vec::new();
        for case in HOSTILE {
            bodies.push(case.to_string());
            bodies.push(case.repeat(20));
            bodies.push(format!("{case}\n\n{case}"));
            // Next to one another, pieces can complete each other.
            for other in HOSTILE {
                bodies.push(format!("{case}{other}"));
                bodies.push(format!("{case}\n{other}"));
            }
        }
        for body in &bodies {
            match Description::prepare(body, &r) {
                Description::Markdown(markdown) => assert_inert(body, &markdown),
                // Shown as written, with nothing in it read as Markdown.
                Description::Empty | Description::Plain { .. } => {}
            }
        }
    }

    #[test]
    fn text_written_to_be_slow_is_prepared_in_time_proportional_to_its_size() {
        use std::time::{Duration, Instant};

        let size = MAX_DESCRIPTION_BYTES - 64;
        let fill = |unit: &str| unit.repeat(size / unit.len());
        // Each of these made a scan start over at every character: tags that never close,
        // with and without an open quote, and runs that look like the start of a reference.
        let cases = [
            format!("<div {}\n", fill("<a ")),
            format!("<div {}\n", fill("<a \"")),
            format!("<div {}>\n", fill("<a '\" ")),
            format!("a{}", fill("-")),
            format!("a{}", fill("-b")),
            format!("a{}", fill("/b")),
            fill("PROJ-"),
            fill("#"),
            fill("A-"),
            fill("["),
            fill("<"),
            fill("<!-- "),
            fill("![a]("),
            fill("https://x.example/ "),
            fill("\\"),
            format!("[{}](x)", fill("\\")),
            fill("[\\\\](x)"),
            fill("\\["),
            fill("![\\]](x)"),
        ];
        let r = resolver();
        for case in &cases {
            let started = Instant::now();
            let prepared = Description::prepare(case, &r);
            let took = started.elapsed();
            // Linear work on 256 KiB takes milliseconds; the scans this guards against
            // took tens of seconds. The limit is far from both, so it holds on a slow,
            // busy machine and in an unoptimised build.
            assert!(
                took < Duration::from_secs(5),
                "{took:?} for {:?}...",
                &case[..40]
            );
            if let Description::Markdown(markdown) = &prepared {
                assert_inert(&case[..40], markdown);
            }
        }
    }

    #[test]
    fn markup_uncovered_by_a_pass_is_handled_by_the_next() {
        // Dropping the inner link leaves brackets that would make a link of the rest.
        let (_, spans) = parsed("[[a](x)](javascript:alert(1))\n");
        assert!(links(&spans).is_empty(), "{spans:?}");
        assert_eq!(text(&spans), "a");
        // Text inside an HTML block is Markdown once the tags are gone: its references link.
        let (_, spans) = parsed("<div>\nSee #5 and [x](../y)\n</div>\n");
        assert_eq!(
            links(&spans),
            [(
                "#5".to_string(),
                "https://github.com/acme/widgets/issues/5".to_string()
            )]
        );
        assert_eq!(text(&spans), "See #5 and x");
        // A footnote definition is not a way around the link rule.
        let prepared = markdown("[^x]: javascript:alert(1)\n\nSee [^x].\n");
        assert_inert("footnote", &prepared);
    }

    #[test]
    fn the_start_of_a_description_is_whole_blocks_and_whole_items_of_it() {
        let start = |body: &str| match Description::prepare(body, &resolver()).start(10) {
            Some(Description::Markdown(start)) => {
                let whole = markdown(body);
                assert!(start.len() < whole.len() / 2, "{} bytes", start.len());
                assert_inert("start", &start);
                // It reads as the whole does, as far as it goes.
                let (whole, start) = (parse_prepared(&whole), parse_prepared(&start));
                let last = start.blocks.len() - 1;
                assert_eq!(start.blocks[..last], whole.blocks[..last]);
                Some(start)
            }
            Some(other) => panic!("{other:?}"),
            None => None,
        };
        let paragraphs = "Some *words* with [a link](https://a.example/x) and #5.\n\n".repeat(100);
        assert_eq!(start(&paragraphs).unwrap().blocks.len(), 10);
        for list in [
            "- one\n",
            "3. one\n",
            "- one\n  - below it\n",
            "- one\n\n  more\n\n",
        ] {
            let cut = start(&list.repeat(100)).unwrap();
            let [
                MdBlock {
                    kind: MdBlockKind::List { items, .. },
                    ..
                },
            ] = &cut.blocks[..]
            else {
                panic!("{:?}", cut.blocks);
            };
            assert!((5..=10).contains(&items.len()), "{list:?}: {}", items.len());
        }
        // Code and tables are not cut in the middle.
        let code = format!("```rust\n{}```\n\n", "let a = 1;\n".repeat(30));
        assert_eq!(start(&code.repeat(5)).unwrap().blocks.len(), 1);
        let table = format!("| a | b |\n| - | - |\n{}\n", "| 1 | 2 |\n".repeat(30));
        assert_eq!(start(&table.repeat(5)).unwrap().blocks.len(), 1);
        // A short one is all of it, and so is one whose end nothing follows.
        assert_eq!(start("One paragraph.\n"), None);
        assert_eq!(start(&code), None);
        // The items are set apart by the last one only, which changes how the first ones read.
        assert_eq!(start(&format!("{}\n- last\n", "- one\n".repeat(100))), None);
    }

    #[test]
    fn a_link_defined_at_the_end_is_one_in_the_start_too() {
        let whole = format!(
            "{}[a]: https://a.example/x\n",
            "See [it][a].\n\n".repeat(50)
        );
        let start = start_of(&whole, description_options(), 10).unwrap();
        assert!(start.len() < whole.len() / 2);
        let mut spans = Vec::new();
        spans_of(&parse_prepared(&start).blocks, &mut spans);
        assert_eq!(links(&spans).len(), 10);
        assert_eq!(links(&spans)[0].1, "https://a.example/x");
    }

    #[test]
    fn the_start_of_plain_text_is_its_first_lines() {
        let plain = |text: String| Description::plain(&text, "A note.".to_string());
        let start = |text: String| match plain(text).start(10) {
            Some(Description::Plain { text, note }) => {
                assert!(note.starts_with("A note."));
                Some(text)
            }
            None => None,
            other => panic!("{other:?}"),
        };
        let first = start("line\n".repeat(50)).unwrap();
        assert_eq!(first.lines().count(), 10);
        // One line without an end, of characters of three bytes.
        let long = start("、".repeat(100_000)).unwrap();
        assert!(
            (9_000..=10 * LINE_BYTES).contains(&long.len()),
            "{}",
            long.len()
        );
        assert_eq!(start("line\n".repeat(5)), None);
        assert_eq!(Description::Empty.start(10), None);
    }

    #[test]
    fn a_description_that_does_not_settle_is_plain_text() {
        // Each pass peels one layer; more layers than passes is not ordinary writing.
        let mut body = "a".to_string();
        for _ in 0..MAX_PASSES + 2 {
            body = format!("[{body}](x)");
        }
        // Only the innermost pair is a link at first, so every pass uncovers the next.
        let prepared = Description::prepare(&body, &resolver());
        match prepared {
            Description::Plain { text, note } => {
                assert_eq!(text, body);
                assert_eq!(
                    note,
                    "This description could not be formatted. Showing it as plain text."
                );
            }
            Description::Markdown(markdown) => assert_inert(&body, &markdown),
            Description::Empty => panic!("the text is gone"),
        }
    }
}
