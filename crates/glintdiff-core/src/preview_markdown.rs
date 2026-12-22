//! A Markdown file prepared for the desktop app's rendered preview.
//!
//! The desktop app draws a previewed file with a Markdown component that takes Markdown text.
//! That component drops HTML without a trace, draws an image it has no picture for as a broken
//! one, and draws an image only when it stands in a paragraph of its own. [`prepare`] rewrites
//! the file's text before it gets there, so what the preview shows follows the rules the rest
//! of GlintDiff keeps:
//!
//! - HTML is never interpreted and never fetched from: a tag shows as the text it is written
//!   as, and an HTML block keeps its lines.
//! - An image whose source is an address (`https://…`, `data:`, `//host/…`) is never fetched.
//!   It is the placeholder `[image: alt]`, a link to the address when that is an http(s) one,
//!   as in a pull request description.
//! - A link that holds nothing but an image of the repository, alone in its paragraph (a logo
//!   or a badge on a line of its own), is drawn as that image, and [`PreparedPreview::image_links`]
//!   says where pressing it goes. Several linked images in one paragraph stay as they are, so a
//!   row of badges does not turn into a column.
//! - An image of the repository in a heading, a table cell, emphasis or a link, which the
//!   component would not draw where it stands, is written as a `:name:` picture instead.
//!   [`PreparedPreview::inline_images`] says which image each name is. The component draws it on
//!   the text's line, as tall as that line and no taller, and without a press of its own: a
//!   linked badge keeps its link in the text, but pressing the picture does not follow it.
//! - A bracket or a parenthesis the author escaped (`\[x\]`, `\(x\)`) is written as a character
//!   reference: with the backslashes, the component takes it for a formula and shows them.
//!
//! What the result may hold is checked when it is made: no HTML, no image that is not one of
//! the file's own images of the repository, no link to anywhere the file does not link to or
//! show an image from. A text whose result would hold anything else is handed back as it was,
//! but for its escaped brackets.
//!
//! Pure string work: no repository, no file and no network access. Which image sources name a
//! file of the repository is the caller's to say.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use crate::description::{escape_markdown, escaped_brackets_as_references, image_placeholder};
use crate::markdown::{file_options, has_scheme};

/// A previewed Markdown file's text, ready for the desktop app's Markdown component.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreparedPreview {
    /// The Markdown to draw.
    pub markdown: String,
    /// Where pressing an image goes: by its source as written, the destination of the link it
    /// was alone in. Only images of the repository that occur once in the file are here.
    pub image_links: HashMap<String, String>,
    /// The picture drawn for each `:name:` in `markdown`: the image source it stands for. Only
    /// images of the repository that the component would not draw where they stand are here.
    pub inline_images: HashMap<String, String>,
}

/// Whether an image source is an address rather than a path: it names something outside the
/// repository that a preview must never fetch.
pub fn is_remote_source(src: &str) -> bool {
    let src = src.trim();
    src.starts_with("//") || has_scheme(src)
}

/// Normalises a Mermaid fence body the way the desktop app's Markdown component keys it:
/// without trailing line endings.
pub fn normalize_mermaid_source(src: &str) -> &str {
    src.trim_end_matches(['\n', '\r'])
}

/// Extracts every fenced ```` ```mermaid ```` block from `body` in document order, including blocks
/// inside quotes, alerts and lists, normalised with [`normalize_mermaid_source`].
///
/// The language check matches the desktop app's Markdown component: the first word of the fence
/// info string (up to whitespace or `,`), ASCII case-insensitive `"mermaid"`.
pub fn mermaid_blocks(body: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<String> = None;
    for event in Parser::new_ext(body, file_options()) {
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                let lang = info
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .next()
                    .unwrap_or("");
                if lang.eq_ignore_ascii_case("mermaid") {
                    current = Some(String::new());
                }
            }
            Event::Text(text) if current.is_some() => {
                if let Some(buf) = current.as_mut() {
                    buf.push_str(&text);
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some(buf) = current.take() {
                    blocks.push(normalize_mermaid_source(&buf).to_string());
                }
            }
            _ => {}
        }
    }
    blocks
}

/// The most steps the component's search for web addresses may take in one text: a sixth of a
/// second at the slowest. Text written to be read takes a small part of that.
const MAX_ADDRESS_SEARCH_STEPS: usize = 32 * 1024 * 1024;

/// Whether the desktop app's Markdown component may look for web addresses in `markdown` by
/// itself, in its text and its inline code. Asked once, when a text is loaded.
///
/// The component looks for them in the frame that first draws the text, and a text made for it
/// can make that take minutes: it reads an address again for each bracket, semicolon or colon
/// it leaves out at the end, and the rest of a word again for each address in it. This is the
/// most that can come to, from the text as the component reads it: without its markup and its
/// code blocks, in which it does not look.
pub fn may_look_for_addresses(markdown: &str) -> bool {
    let mut steps = 0_usize;
    // The text of the block that is being read. Markup in it may leave no text, and what is on
    // both sides of that is one word.
    let mut text = String::new();
    let mut in_code_block = false;
    let options = file_options().difference(Options::ENABLE_FOOTNOTES);
    for event in Parser::new_ext(markdown, options) {
        match event {
            Event::Start(Tag::CodeBlock(_)) => in_code_block = true,
            Event::End(TagEnd::CodeBlock) => in_code_block = false,
            Event::Text(part) if !in_code_block => text.push_str(&part),
            Event::Code(code) => {
                steps = steps.saturating_add(address_search_steps(&code));
                // Inline code is looked through apart from the text around it.
                text.push(' ');
            }
            Event::SoftBreak | Event::HardBreak => text.push(' '),
            Event::Start(
                Tag::Emphasis
                | Tag::Strong
                | Tag::Strikethrough
                | Tag::Link { .. }
                | Tag::Image { .. },
            )
            | Event::End(
                TagEnd::Emphasis
                | TagEnd::Strong
                | TagEnd::Strikethrough
                | TagEnd::Link
                | TagEnd::Image,
            ) => {}
            Event::Start(_) | Event::End(_) => {
                steps = steps.saturating_add(address_search_steps(&text));
                text.clear();
            }
            _ => {}
        }
        if steps > MAX_ADDRESS_SEARCH_STEPS {
            return false;
        }
    }
    true
}

/// The most steps the search takes in `text`: in each word, its length for each address in it,
/// once and again for each character that can be left out at the end by reading all of it.
fn address_search_steps(text: &str) -> usize {
    text.split_whitespace()
        .map(|word| {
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
        })
        .fold(0, usize::saturating_add)
}

/// Prepares `body`, the Markdown of a previewed file after its front matter. `is_repo_image`
/// says whether an image source as written names a file of the repository that the preview
/// shows as a picture.
pub fn prepare(body: &str, is_repo_image: impl Fn(&str) -> bool) -> PreparedPreview {
    let unchanged = || PreparedPreview {
        markdown: escaped_brackets_as_references(body.to_string(), file_options()),
        image_links: HashMap::new(),
        inline_images: HashMap::new(),
    };
    let events: Vec<(Event<'_>, Range<usize>)> = Parser::new_ext(body, file_options())
        .into_offset_iter()
        .collect();
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut image_links = HashMap::new();
    let mut inline_images: HashMap<String, String> = HashMap::new();
    // The name each image source already has, so its occurrences share one picture.
    let mut name_of_src: HashMap<&str, String> = HashMap::new();
    let mut used_names = used_inline_names(body);
    let mut next_name = 0usize;

    // How often each image source occurs: a press is only given to one that occurs once, so it
    // cannot reach another image of the same source.
    let mut source_count: HashMap<&str, usize> = HashMap::new();
    for (event, _) in &events {
        if let Event::Start(Tag::Image { dest_url, .. }) = event {
            *source_count.entry(dest_url.as_ref()).or_default() += 1;
        }
    }

    let mut links = 0usize;
    // Where the component will not lift an image into a block of its own.
    let mut heading = 0usize;
    let mut cell = 0usize;
    let mut emphasis = 0usize;
    // The images a paragraph's lone link already turns into a block image.
    let mut lone_images: HashSet<usize> = HashSet::new();

    // The image whose alt text is being read: its range, source, alt text so far and the edits
    // that escape HTML in that text, which apply when the image is kept. An image inside
    // another one's alt text is part of that text.
    let mut image: Option<OpenImage<'_>> = None;
    let mut nested_images = 0usize;
    let mut html_block: Option<Vec<(Range<usize>, &str)>> = None;

    for (index, (event, range)) in events.iter().enumerate() {
        if let Some(open) = image.as_mut() {
            match event {
                Event::Start(Tag::Image { .. }) => nested_images += 1,
                Event::End(TagEnd::Image) if nested_images > 0 => nested_images -= 1,
                Event::End(TagEnd::Image) => {
                    let Some(open) = image.take() else { continue };
                    if is_remote_source(open.src) {
                        let placeholder = image_placeholder(&open.alt, open.src, links > 0);
                        edits.push((open.range, placeholder));
                    } else if open.inline && !open.lone && is_repo_image(open.src) {
                        let name = name_of_src
                            .entry(open.src)
                            .or_insert_with(|| next_inline_name(&mut used_names, &mut next_name))
                            .clone();
                        edits.push((open.range, format!(":{name}:")));
                        inline_images.insert(name, open.src.to_string());
                    } else {
                        edits.extend(open.html);
                    }
                }
                Event::Text(text) | Event::Code(text) => open.alt.push_str(text),
                Event::SoftBreak | Event::HardBreak => open.alt.push(' '),
                Event::InlineHtml(text) => open.html.push((range.clone(), escape_markdown(text))),
                _ => {}
            }
            continue;
        }
        match event {
            Event::Start(Tag::HtmlBlock) => html_block = Some(Vec::new()),
            Event::End(TagEnd::HtmlBlock) => {
                if let Some(lines) = html_block.take() {
                    edits.extend(html_block_edits(body, &lines));
                }
            }
            Event::Html(text) => match html_block.as_mut() {
                Some(lines) => lines.push((range.clone(), text.as_ref())),
                None => edits.push((range.clone(), escape_markdown(text))),
            },
            Event::InlineHtml(text) => edits.push((range.clone(), escape_markdown(text))),
            Event::Start(Tag::Image { dest_url, .. }) => {
                image = Some(OpenImage {
                    range: range.clone(),
                    src: dest_url.as_ref(),
                    alt: String::new(),
                    html: Vec::new(),
                    inline: heading > 0 || cell > 0 || emphasis > 0 || links > 0,
                    lone: lone_images.contains(&range.start),
                });
            }
            Event::Start(Tag::Link { .. }) => links += 1,
            Event::End(TagEnd::Link) => links = links.saturating_sub(1),
            Event::Start(Tag::Heading { .. }) => heading += 1,
            Event::End(TagEnd::Heading(_)) => heading = heading.saturating_sub(1),
            Event::Start(Tag::TableCell) => cell += 1,
            Event::End(TagEnd::TableCell) => cell = cell.saturating_sub(1),
            Event::Start(Tag::Emphasis | Tag::Strong | Tag::Strikethrough) => emphasis += 1,
            Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough) => {
                emphasis = emphasis.saturating_sub(1);
            }
            Event::Start(Tag::Paragraph) => {
                if let Some((link_range, url, image_range, src)) = lone_linked_image(&events, index)
                    && source_count.get(src) == Some(&1)
                    && !is_remote_source(src)
                    && is_repo_image(src)
                {
                    edits.push((link_range, body[image_range.clone()].to_string()));
                    image_links.insert(src.to_string(), url.to_string());
                    lone_images.insert(image_range.start);
                }
            }
            _ => {}
        }
    }

    let Some(markdown) = apply(body, edits) else {
        return unchanged();
    };
    if !reads_as_allowed(body, &markdown, &image_links, &inline_images) {
        return unchanged();
    }
    PreparedPreview {
        markdown: escaped_brackets_as_references(markdown, file_options()),
        image_links,
        inline_images,
    }
}

/// The numbers of the `:glintdiffimgN:` names `body` already uses, so a picture is never given
/// a name the text itself would show.
fn used_inline_names(body: &str) -> HashSet<usize> {
    let mut used = HashSet::new();
    for (offset, _) in body.match_indices(":glintdiffimg") {
        let rest = &body[offset + ":glintdiffimg".len()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty()
            && rest[digits.len()..].starts_with(':')
            && let Ok(number) = digits.parse()
        {
            used.insert(number);
        }
    }
    used
}

/// The next name for an inline picture that neither the text nor a picture before it uses.
fn next_inline_name(used: &mut HashSet<usize>, next: &mut usize) -> String {
    loop {
        let number = *next;
        *next += 1;
        if used.insert(number) {
            return format!("glintdiffimg{number}");
        }
    }
}

/// The names of the `:glintdiffimgN:` pictures `markdown` shows.
fn names_in(markdown: &str) -> HashSet<&str> {
    let mut names = HashSet::new();
    for (offset, _) in markdown.match_indices(":glintdiffimg") {
        let start = offset + 1;
        let rest = &markdown[start + "glintdiffimg".len()..];
        let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
        let end = start + "glintdiffimg".len() + digits;
        if digits > 0 && markdown[end..].starts_with(':') {
            names.insert(&markdown[start..end]);
        }
    }
    names
}

/// An image whose alt text is being read.
struct OpenImage<'a> {
    range: Range<usize>,
    src: &'a str,
    alt: String,
    html: Vec<(Range<usize>, String)>,
    /// Whether the component would not draw this image where it stands, so it is written as a
    /// `:name:` picture instead.
    inline: bool,
    /// Whether the paragraph's lone link already turns it into a block image.
    lone: bool,
}

/// The link and the image of a paragraph that starts at `events[start]` and holds nothing but
/// one link around one image: the link's range and destination, and the image's range and
/// source.
fn lone_linked_image<'e>(
    events: &'e [(Event<'_>, Range<usize>)],
    start: usize,
) -> Option<(Range<usize>, &'e str, Range<usize>, &'e str)> {
    let (Event::Start(Tag::Link { dest_url, .. }), link_range) = events.get(start + 1)? else {
        return None;
    };
    let (Event::Start(Tag::Image { dest_url: src, .. }), image_range) = events.get(start + 2)?
    else {
        return None;
    };
    // The image's end, past anything in its alt text.
    let mut depth = 0usize;
    let mut end = None;
    for (offset, (event, _)) in events[start + 2..].iter().enumerate() {
        match event {
            Event::Start(Tag::Image { .. }) => depth += 1,
            Event::End(TagEnd::Image) => {
                depth -= 1;
                if depth == 0 {
                    end = Some(start + 2 + offset);
                    break;
                }
            }
            _ => {}
        }
    }
    let end = end?;
    matches!(events.get(end + 1), Some((Event::End(TagEnd::Link), _))).then_some(())?;
    matches!(
        events.get(end + 2),
        Some((Event::End(TagEnd::Paragraph), _))
    )
    .then_some(())?;
    Some((
        link_range.clone(),
        dest_url.as_ref(),
        image_range.clone(),
        src.as_ref(),
    ))
}

/// The edits that show an HTML block as the text it is written as. Only what each line holds
/// is rewritten: escaped, its leading whitespace dropped as a paragraph drops it (so that a
/// line after a blank one is not read as indented code), and ending in a hard break when the
/// next line of the block follows it directly, so the lines stay lines. The prefixes of the
/// containers the block is in (`> `, a list item's indentation) and the line endings, CRLF
/// included, stay as they are in `source`.
///
/// Escaped, the block is a paragraph, which the line after it could continue: a link
/// reference definition, `---` or indented code would become its text. So when a line that is
/// not blank follows the block, a blank line is put between them, inside the same quotes.
fn html_block_edits(source: &str, lines: &[(Range<usize>, &str)]) -> Vec<(Range<usize>, String)> {
    let content: Vec<Range<usize>> = lines
        .iter()
        .filter_map(|(range, text)| {
            let line = text.trim_end_matches(['\n', '\r']);
            (!line.trim().is_empty()).then(|| range.start..range.start + line.len())
        })
        .collect();
    let mut edits = Vec::with_capacity(content.len() + 1);
    for (i, range) in content.iter().enumerate() {
        let mut line = escape_markdown(source[range.clone()].trim_start());
        let next_follows = content
            .get(i + 1)
            .and_then(|next| source.get(range.end..next.start))
            .is_some_and(|between| between.matches('\n').count() == 1);
        if next_follows {
            line.push('\\');
        }
        edits.push((range.clone(), line));
    }
    if let Some(last) = content.last()
        && let Some(newline) = source[last.end..].find('\n')
    {
        let after = last.end + newline + 1;
        let next_line = source[after..].split('\n').next().unwrap_or("");
        let next_is_blank = next_line
            .trim_matches(|c: char| c == '>' || c.is_whitespace())
            .is_empty();
        if !next_is_blank {
            let line_start = source[..last.start].rfind('\n').map_or(0, |i| i + 1);
            // Only the quote markers of the prefix: a list marker would start a new item.
            let quotes: String = source[line_start..last.start]
                .chars()
                .map(|c| if c == '>' { '>' } else { ' ' })
                .collect();
            let ending = if source[..after].ends_with("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            edits.push((after..after, format!("{}{ending}", quotes.trim_end())));
        }
    }
    edits
}

/// `source` with `edits` made, or `None` when two of them overlap.
fn apply(source: &str, mut edits: Vec<(Range<usize>, String)>) -> Option<String> {
    edits.sort_by_key(|(range, _)| range.start);
    let mut out = String::with_capacity(source.len() + source.len() / 8);
    let mut at = 0;
    for (range, text) in edits {
        if range.start < at || range.end > source.len() {
            return None;
        }
        out.push_str(source.get(at..range.start)?);
        out.push_str(&text);
        at = range.end;
    }
    out.push_str(source.get(at..)?);
    Some(out)
}

/// The images and the link destinations a text shows, and whether it holds HTML.
#[derive(Default)]
struct Reading {
    images: HashSet<String>,
    links: HashSet<String>,
    html: bool,
}

fn read(markdown: &str) -> Reading {
    let mut reading = Reading::default();
    for event in Parser::new_ext(markdown, file_options()) {
        match event {
            Event::Html(_) | Event::InlineHtml(_) => reading.html = true,
            Event::Start(Tag::Image { dest_url, .. }) => {
                reading.images.insert(dest_url.to_string());
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                reading.links.insert(dest_url.to_string());
            }
            _ => {}
        }
    }
    reading
}

/// Whether `prepared` shows what `source` does and nothing more, but for what preparing is
/// for. It holds no HTML. Its images are the images of `source` that are not addresses, every
/// one of them, except those written as `:name:` pictures (`inline_images`). Its links go where
/// `source` links to or shows an image from, and every link of `source` is still a link there
/// or the press of an image (`image_links`), so a rewrite that made a reference definition or a
/// link into text is refused as one that adds a link is.
fn reads_as_allowed(
    source: &str,
    prepared: &str,
    image_links: &HashMap<String, String>,
    inline_images: &HashMap<String, String>,
) -> bool {
    let before = read(source);
    let after = read(prepared);
    let own_images: HashSet<&String> = before
        .images
        .iter()
        .filter(|src| !is_remote_source(src))
        .collect();
    let may_link = |url: &String| before.links.contains(url) || before.images.contains(url);
    // Every image the preparation took out of the text is drawn by a name that is in the
    // result, and every name is one of the file's own images.
    let drawn: HashSet<&str> = inline_images.values().map(String::as_str).collect();
    let removed: Vec<&String> = own_images
        .iter()
        .filter(|src| !after.images.contains((**src).as_str()))
        .copied()
        .collect();
    let named = names_in(prepared);
    !after.html
        && after.images.iter().all(|src| own_images.contains(src))
        && removed.iter().all(|src| drawn.contains(src.as_str()))
        && inline_images
            .iter()
            .all(|(name, src)| before.images.contains(src) && named.contains(name.as_str()))
        && after.links.iter().all(may_link)
        && before.links.iter().all(|url| {
            after.links.contains(url) || image_links.values().any(|pressed| pressed == url)
        })
        && image_links
            .iter()
            .all(|(src, url)| after.images.contains(src) && before.links.contains(url))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared(body: &str) -> PreparedPreview {
        prepare(body, |src| src.starts_with("assets/"))
    }

    fn markdown(body: &str) -> String {
        prepared(body).markdown
    }

    #[test]
    fn addresses_are_not_looked_for_in_a_text_made_to_make_that_slow() {
        const KIB: usize = 1024;
        let fill = |unit: &str, bytes: usize| unit.repeat(bytes / unit.len());
        let address = "https://example.com/";
        let long_host = format!("https://{}/", "a".repeat(32 * KIB));
        let code = |text: String| format!("Read this.\n\n- `{text}`\n");
        for (name, text) in [
            // In inline code: what is left out at the end, and what follows an address.
            (
                "brackets",
                code(format!("{address}{}", fill(")", 32 * KIB))),
            ),
            ("mixed", code(format!("{address}{}", fill("}].", 64 * KIB)))),
            (
                "colons",
                code(format!("{long_host}{}", fill(":", 32 * KIB))),
            ),
            ("tags", code(fill("https://a<", 64 * KIB))),
            ("closed tags", code(fill("https://a<b>", 64 * KIB))),
            // In the text: also addresses that turn out to be none, each read to the end of
            // the word.
            ("text", format!("{address}{}", fill(")", 32 * KIB))),
            ("entities", format!("{address}{}", fill("&#41;", 128 * KIB))),
            ("references", format!("{address}{}", fill(")&a;", 32 * KIB))),
            ("escapes", format!("{address}{}", fill("\\)", 32 * KIB))),
            ("semicolons", format!("{address}{}", fill(";", 32 * KIB))),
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
                format!("{address}{}", fill(")[]( )", 64 * KIB)),
            ),
            (
                "empty references",
                format!("{address}{}\n\n[a b]: /x\n", fill(")[][a b]", 64 * KIB)),
            ),
            (
                "tags in text",
                format!("{address}{}", fill(")<b c>", 64 * KIB)),
            ),
            ("emphasis", format!("{address}{}", fill("*)*", 64 * KIB))),
        ] {
            assert!(!may_look_for_addresses(&text), "{name}");
        }
    }

    #[test]
    fn addresses_are_looked_for_in_what_people_write() {
        let json = format!(
            "[{}]",
            vec![r#"{"url":"https://example.com/1","tags":["a","b"],"ok":true}"#; 400].join(",")
        );
        let badge = "[![b](https://img.example.com/b.svg)](https://example.com/b)";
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
        ] {
            assert!(may_look_for_addresses(&text), "{name}");
        }
    }

    /// What `markdown` shows as images, links and HTML, read the way the preview reads it.
    fn reading(markdown: &str) -> Vec<String> {
        Parser::new_ext(markdown, file_options())
            .filter_map(|event| match event {
                Event::Start(Tag::Image { dest_url, .. }) => Some(format!("image {dest_url}")),
                Event::Start(Tag::Link { dest_url, .. }) => Some(format!("link {dest_url}")),
                Event::Html(html) | Event::InlineHtml(html) => Some(format!("html {html}")),
                _ => None,
            })
            .collect()
    }

    /// The text `markdown` shows, blocks one per line.
    fn shown_text(markdown: &str) -> String {
        let mut out = String::new();
        for event in Parser::new_ext(markdown, file_options()) {
            match event {
                Event::Text(text) | Event::Code(text) => out.push_str(&text),
                Event::SoftBreak => out.push(' '),
                Event::HardBreak | Event::End(TagEnd::Paragraph) => out.push('\n'),
                _ => {}
            }
        }
        out
    }

    #[test]
    fn html_shows_as_written_and_is_never_read_as_html() {
        let body = "<picture>\n  <source srcset=\"assets/a.png\">\n  <img src=\"assets/a.png\" alt=\"A *b*\">\n</picture>\n\nInline <img src=\"assets/a.png\"> and <b>bold</b> text.\n";
        let out = markdown(body);
        assert!(reading(&out).is_empty(), "{out}");
        assert_eq!(
            shown_text(&out),
            "<picture>\n<source srcset=\"assets/a.png\">\n<img src=\"assets/a.png\" alt=\"A *b*\">\n</picture>\nInline <img src=\"assets/a.png\"> and <b>bold</b> text.\n"
        );
    }

    #[test]
    fn an_html_block_with_blank_lines_and_indentation_stays_text() {
        let body = "<details>\n\n    <summary>Hi</summary>\n\n</details>\n";
        let out = markdown(body);
        assert!(reading(&out).is_empty(), "{out}");
        assert_eq!(
            shown_text(&out),
            "<details>\n<summary>Hi</summary>\n</details>\n"
        );
    }

    #[test]
    fn html_inside_lists_quotes_and_tables_stays_in_place() {
        let body = "- item\n\n  <div>in a list</div>\n\n> <div>quoted</div>\n\n| a | b |\n| - | - |\n| <br> | x |\n";
        let out = markdown(body);
        assert!(reading(&out).is_empty(), "{out}");
        let blocks: Vec<_> = Parser::new_ext(&out, file_options())
            .filter_map(|event| match event {
                Event::Start(Tag::List(_)) => Some("list"),
                Event::Start(Tag::BlockQuote(_)) => Some("quote"),
                Event::Start(Tag::Table(_)) => Some("table"),
                _ => None,
            })
            .collect();
        assert_eq!(blocks, ["list", "quote", "table"], "{out}");
        let text = shown_text(&out);
        for written in ["<div>in a list</div>", "<div>quoted</div>", "<br>"] {
            assert!(text.contains(written), "{written} in {text}");
        }
    }

    #[test]
    fn a_remote_image_is_a_placeholder_that_is_never_an_image() {
        let out = markdown(
            "![remote](https://example.com/a.png)\n\n![](//cdn.example.com/b.png)\n\n![data](data:image/png;base64,AAAA)\n",
        );
        assert_eq!(reading(&out), ["link https://example.com/a.png"], "{out}");
        assert_eq!(
            shown_text(&out),
            "[image: remote]\n[image]\n[image: data]\n"
        );
    }

    #[test]
    fn a_remote_badge_in_a_link_keeps_the_link_and_loses_the_image() {
        let out =
            markdown("[![build](https://ci.example.com/badge.svg)](https://ci.example.com) text\n");
        assert_eq!(reading(&out), ["link https://ci.example.com"], "{out}");
        assert_eq!(shown_text(&out), "[image: build] text\n");
    }

    #[test]
    fn html_in_the_alt_text_of_a_repository_image_is_escaped_too() {
        let out = markdown("![a <b>b</b>](assets/a.png)\n\n<br>\n");
        assert_eq!(reading(&out), ["image assets/a.png"], "{out}");
    }

    #[test]
    fn a_linked_repository_image_alone_in_its_paragraph_is_an_image_that_links() {
        let body = "Intro.\n\n[![Logo](assets/logo.png)](https://example.com)\n\nAfter.\n";
        let prepared = prepared(body);
        assert_eq!(reading(&prepared.markdown), ["image assets/logo.png"]);
        assert!(prepared.markdown.contains("\n![Logo](assets/logo.png)\n"));
        assert_eq!(
            prepared.image_links,
            HashMap::from([("assets/logo.png".into(), "https://example.com".into())])
        );
    }

    #[test]
    fn linked_images_among_other_text_or_each_other_are_pictures() {
        // A row of badges: each image is drawn where it stands and its link stays around it.
        let body =
            "[![a](assets/a.png)](https://a.example) [![b](assets/b.png)](https://b.example)\n";
        let out = prepared(body);
        assert_eq!(
            out.markdown,
            "[:glintdiffimg0:](https://a.example) [:glintdiffimg1:](https://b.example)\n"
        );
        assert_eq!(
            out.inline_images,
            HashMap::from([
                ("glintdiffimg0".into(), "assets/a.png".into()),
                ("glintdiffimg1".into(), "assets/b.png".into()),
            ])
        );
        assert_eq!(
            reading(&out.markdown),
            ["link https://a.example", "link https://b.example"]
        );

        // An image beside text in its link, and one in a table cell.
        for (body, markdown) in [
            (
                "See [![a](assets/a.png)](https://a.example)\n",
                "See [:glintdiffimg0:](https://a.example)\n",
            ),
            (
                "| [![a](assets/a.png)](https://a.example) |\n| - |\n",
                "| [:glintdiffimg0:](https://a.example) |\n| - |\n",
            ),
            (
                "[![a](assets/a.png) and text](https://a.example)\n",
                "[:glintdiffimg0: and text](https://a.example)\n",
            ),
        ] {
            assert_eq!(prepared(body).markdown, markdown, "{body}");
        }

        // Not an image of the repository: left as written.
        let body = "[![a](docs/a.png)](https://a.example)\n";
        let out = prepared(body);
        assert_eq!(out.markdown, body);
        assert!(out.inline_images.is_empty(), "{body}");
    }

    #[test]
    fn a_row_of_linked_badges_draws_each_image_and_keeps_its_link() {
        let body = "[![build](assets/build.svg)](https://ci.example/a) [![docs](assets/docs.svg)](https://ci.example/b)\n";
        let out = prepared(body);
        assert_eq!(
            out.markdown,
            "[:glintdiffimg0:](https://ci.example/a) [:glintdiffimg1:](https://ci.example/b)\n"
        );
        assert_eq!(out.inline_images.len(), 2);
        assert!(out.image_links.is_empty(), "no press, so no image link");
    }

    #[test]
    fn an_image_in_a_table_cell_and_in_a_heading_is_a_picture() {
        let body = "# ![Logo](assets/logo.png) Guide\n\n| Kind | Image |\n|:-----|------:|\n| One | ![Shot](assets/shot.png) |\n";
        let out = prepared(body);
        assert_eq!(
            out.markdown,
            "# :glintdiffimg0: Guide\n\n| Kind | Image |\n|:-----|------:|\n| One | :glintdiffimg1: |\n"
        );
        assert_eq!(
            out.inline_images,
            HashMap::from([
                ("glintdiffimg0".into(), "assets/logo.png".into()),
                ("glintdiffimg1".into(), "assets/shot.png".into()),
            ])
        );
    }

    #[test]
    fn an_image_in_emphasis_is_a_picture() {
        for (body, markdown) in [
            ("**![Logo](assets/logo.png)**\n", "**:glintdiffimg0:**\n"),
            (
                "A *![Logo](assets/logo.png)* word.\n",
                "A *:glintdiffimg0:* word.\n",
            ),
            ("~~![Logo](assets/logo.png)~~\n", "~~:glintdiffimg0:~~\n"),
        ] {
            assert_eq!(prepared(body).markdown, markdown, "{body}");
        }
    }

    #[test]
    fn a_name_the_text_already_uses_is_never_taken_for_a_picture() {
        let body = "A :glintdiffimg0: word.\n\n| ![Logo](assets/logo.png) |\n| - |\n";
        let out = prepared(body);
        assert!(out.markdown.contains("A :glintdiffimg0: word."));
        assert!(
            out.markdown.contains("| :glintdiffimg1: |"),
            "{}",
            out.markdown
        );
        assert_eq!(
            out.inline_images,
            HashMap::from([("glintdiffimg1".into(), "assets/logo.png".into())])
        );
    }

    #[test]
    fn the_same_image_twice_shares_one_picture() {
        let body = "| ![Logo](assets/logo.png) |\n| - |\n\n# ![Logo](assets/logo.png)\n";
        let out = prepared(body);
        assert_eq!(out.inline_images.len(), 1);
        assert_eq!(
            out.markdown,
            "| :glintdiffimg0: |\n| - |\n\n# :glintdiffimg0:\n"
        );
    }

    #[test]
    fn a_remote_image_in_a_table_cell_stays_a_placeholder() {
        let out = prepared("| ![remote](https://example.com/a.png) |\n| - |\n");
        assert!(out.inline_images.is_empty());
        assert_eq!(reading(&out.markdown), ["link https://example.com/a.png"]);
        assert!(shown_text(&out.markdown).contains("[image: remote]"));
    }

    #[test]
    fn repository_images_and_ordinary_text_are_left_alone() {
        let body = "# Title\n\n![a](assets/a.png)\n\n| ![a](assets/b.png) |\n| - |\n\n`<img>` in code\n\n```html\n<img src=x>\n```\n";
        let out = prepared(body);
        assert_eq!(
            out.markdown,
            "# Title\n\n![a](assets/a.png)\n\n| :glintdiffimg0: |\n| - |\n\n`<img>` in code\n\n```html\n<img src=x>\n```\n"
        );
        assert_eq!(
            out.inline_images,
            HashMap::from([("glintdiffimg0".into(), "assets/b.png".into())])
        );
    }

    #[test]
    fn brackets_are_never_written_behind_a_backslash() {
        for (body, shown) in [
            (
                "![a (b) [c]](https://img.example/a.png)\n",
                "[image: a (b) [c]]\n",
            ),
            ("<a href=\"x(1)[2]\">\n", "<a href=\"x(1)[2]\">\n"),
            (
                "Inline <b title=\"[x](y)\"> here\n",
                "Inline <b title=\"[x](y)\"> here\n",
            ),
            ("- \\[ \\] not a task\n", "[ ] not a task"),
            ("\\[E = mc^2\\]\n", "[E = mc^2]\n"),
            ("Call \\(a\\) and **\\[b\\]**\n", "Call (a) and [b]\n"),
        ] {
            let out = markdown(body);
            for escaped in ["\\[", "\\]", "\\(", "\\)"] {
                assert!(!out.contains(escaped), "{out}");
            }
            assert_eq!(shown_text(&out), shown, "{out}");
            assert_eq!(markdown(&out), out, "preparing it again changes nothing");
        }
        // An escaped backslash escapes no bracket, and neither code nor an address is text.
        for body in [
            "a \\\\[x] b\n",
            "`\\[x\\]` and [y](docs/a\\(1\\).md)\n",
            "```\n\\[x\\]\n```\n",
            "    \\[x\\]\n",
        ] {
            assert_eq!(markdown(body), body);
        }
        // A definition labelled with the references themselves never gets a link, an image or a
        // footnote out of text.
        for body in [
            "[ok](docs/a.md)\n\n[x][a \\[b\\]]\n\n[a &lsqb;b&rsqb;]: docs/a.md\n",
            "![ok](assets/a.png)\n\n![a \\[b\\]]\n\n[a &lsqb;b&rsqb;]: assets/a.png\n",
            "[^a\\(1\\)]\n\n[^a&lpar;1&rpar;]: note\n",
        ] {
            assert_eq!(markdown(body), body);
        }
        // The label of a reference is what finds its definition.
        let body = "[a\\]b] and [\\[c\\]][a\\]b]\n\n[a\\]b]: docs/a.md\n";
        let out = markdown(body);
        assert_eq!(reading(&out), ["link docs/a.md", "link docs/a.md"], "{out}");
        assert_eq!(shown_text(&out), "a]b and [c]\n", "{out}");
    }

    #[test]
    fn nothing_is_added_that_the_file_does_not_have() {
        // Brackets and parentheses around HTML that, escaped, could otherwise read as a link.
        let body = "[<span>x</span>](https://a.example) [x]<b>(javascript:alert(1))</b>\n\n<a href=\"https://evil.example\">click</a>\n";
        let out = markdown(body);
        assert!(
            reading(&out).iter().all(|r| r == "link https://a.example"),
            "{out}"
        );
    }

    /// The kinds of block `markdown` is read as, in order, with the text of each code block.
    fn blocks(markdown: &str) -> Vec<String> {
        Parser::new_ext(markdown, file_options())
            .filter_map(|event| match event {
                Event::Start(Tag::Paragraph) => Some("paragraph".to_string()),
                Event::Start(Tag::Heading { .. }) => Some("heading".to_string()),
                Event::Rule => Some("rule".to_string()),
                Event::Start(Tag::CodeBlock(_)) => Some("code".to_string()),
                Event::Start(Tag::BlockQuote(_)) => Some("quote".to_string()),
                Event::Start(Tag::List(_)) => Some("list".to_string()),
                // What an HTML block becomes once it is escaped.
                Event::Start(Tag::HtmlBlock) => Some("paragraph".to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_line_after_an_html_block_is_read_as_it_was() {
        // A reference definition, a rule and indented code right under a comment: escaped,
        // the comment is a paragraph, which must not take the line after it in.
        let body = "[home] and [docs].\n\n<!-- links -->\n[home]: https://example.com/home\n[docs]: https://example.com/docs\n\n<!-- c -->\n---\n\n<!-- c -->\n    code\n";
        let out = markdown(body);
        assert_eq!(
            reading(&out),
            [
                "link https://example.com/home",
                "link https://example.com/docs"
            ],
            "{out}"
        );
        assert_eq!(
            blocks(&out),
            [
                "paragraph",
                "paragraph",
                "paragraph",
                "rule",
                "paragraph",
                "code"
            ],
            "{out}"
        );
        assert_eq!(blocks(&out), blocks(body));
        assert!(shown_text(&out).contains("<!-- links -->"), "{out}");
    }

    #[test]
    fn the_line_after_an_html_block_in_a_quote_or_a_list_stays_there() {
        let quoted = "> [home]\n>\n> <!-- c -->\n> [home]: https://example.com/home\n> ---\n";
        let out = markdown(quoted);
        assert_eq!(reading(&out), ["link https://example.com/home"], "{out}");
        assert_eq!(
            blocks(&out),
            ["quote", "paragraph", "paragraph", "rule"],
            "{out}"
        );
        assert_eq!(blocks(&out), blocks(quoted));

        let listed = "- [home]\n\n  <!-- c -->\n  [home]: https://example.com/home\n      code\n";
        let out = markdown(listed);
        assert_eq!(reading(&out), ["link https://example.com/home"], "{out}");
        assert_eq!(blocks(&out), blocks(listed), "{out}");
        assert!(shown_text(&out).contains("code"), "{out}");
    }

    #[test]
    fn an_html_block_keeps_its_lines_with_crlf_endings() {
        let out = markdown("<div>\r\nx\r\n</div>\r\n\r\nAfter.\r\n");
        assert!(reading(&out).is_empty(), "{out:?}");
        assert_eq!(shown_text(&out), "<div>\nx\n</div>\nAfter.\n");
    }

    #[test]
    fn a_rewrite_that_would_lose_a_link_is_not_made() {
        // The label of a shortcut reference is written with HTML: escaped, it would no longer
        // match its definition. The text is left as it is rather than losing the link.
        let body = "[<b>x</b>]\n\n[<b>x</b>]: https://example.com\n";
        assert_eq!(markdown(body), body);
    }
    #[test]
    fn a_hostile_text_is_prepared_in_bounded_time() {
        let body =
            "<div>[![a](assets/a.png)](x)</div>\n".repeat(20_000) + &"<img src=x>".repeat(20_000);
        let started = std::time::Instant::now();
        let out = markdown(&body);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(reading(&out).is_empty());
    }

    #[test]
    fn an_image_without_alt_text_in_a_table_cell_is_a_picture() {
        let out = prepared("| ![](assets/a.png) |\n| - |\n");
        assert_eq!(out.markdown, "| :glintdiffimg0: |\n| - |\n");
        assert_eq!(
            out.inline_images,
            HashMap::from([("glintdiffimg0".into(), "assets/a.png".into())])
        );
    }

    #[test]
    fn a_hostile_table_of_images_is_prepared_in_bounded_time() {
        let body = "| ![a](assets/a.png) |\n| - |\n".repeat(5_000);
        let started = std::time::Instant::now();
        let out = prepared(&body);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(out.inline_images.len(), 1, "one picture for one source");
        assert!(out.markdown.contains(":glintdiffimg0:"), "{}", out.markdown);
    }

    #[test]
    fn extracts_mermaid_blocks_and_preserves_them_during_prepare() {
        let body = "# Arch\n\n```mermaid\nflowchart LR\n  A[Start<br>here] --> B[Done]\n```\n\n> ```MERMAID,title=seq\n> sequenceDiagram\n>   Alice->>Bob: https://example.com\n> ```\n\n```rust\nfn main() {}\n```\n\n    flowchart LR\n      Indented --> Ignored\n";
        let out = prepared(body);
        assert_eq!(out.markdown, body);
        let blocks = mermaid_blocks(&out.markdown);
        assert_eq!(
            blocks,
            vec![
                "flowchart LR\n  A[Start<br>here] --> B[Done]".to_string(),
                "sequenceDiagram\n  Alice->>Bob: https://example.com".to_string(),
            ]
        );
    }
}
