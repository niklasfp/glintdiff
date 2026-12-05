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
//!
//! What the result may hold is checked when it is made: no HTML, no image that is not one of
//! the file's own images of the repository, no link to anywhere the file does not link to or
//! show an image from. A text whose result would hold anything else is handed back unchanged.
//!
//! Pure string work: no repository, no file and no network access. Which image sources name a
//! file of the repository is the caller's to say.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use pulldown_cmark::{Event, Parser, Tag, TagEnd};

use crate::description::{escape_markdown, image_placeholder};
use crate::markdown::{file_options, has_scheme};

/// A previewed Markdown file's text, ready for the desktop app's Markdown component.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreparedPreview {
    /// The Markdown to draw.
    pub markdown: String,
    /// Where pressing an image goes: by its source as written, the destination of the link it
    /// was alone in. Only images of the repository that occur once in the file are here.
    pub image_links: HashMap<String, String>,
}

/// Whether an image source is an address rather than a path: it names something outside the
/// repository that a preview must never fetch.
pub fn is_remote_source(src: &str) -> bool {
    let src = src.trim();
    src.starts_with("//") || has_scheme(src)
}

/// Prepares `body`, the Markdown of a previewed file after its front matter. `is_repo_image`
/// says whether an image source as written names a file of the repository that the preview
/// shows as a picture.
pub fn prepare(body: &str, is_repo_image: impl Fn(&str) -> bool) -> PreparedPreview {
    let unchanged = || PreparedPreview {
        markdown: body.to_string(),
        image_links: HashMap::new(),
    };
    let events: Vec<(Event<'_>, Range<usize>)> = Parser::new_ext(body, file_options())
        .into_offset_iter()
        .collect();
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut image_links = HashMap::new();

    // How often each image source occurs: a press is only given to one that occurs once, so it
    // cannot reach another image of the same source.
    let mut source_count: HashMap<&str, usize> = HashMap::new();
    for (event, _) in &events {
        if let Event::Start(Tag::Image { dest_url, .. }) = event {
            *source_count.entry(dest_url.as_ref()).or_default() += 1;
        }
    }

    let mut links = 0usize;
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
                    edits.extend(html_block_edits(&lines));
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
                });
            }
            Event::Start(Tag::Link { .. }) => links += 1,
            Event::End(TagEnd::Link) => links = links.saturating_sub(1),
            Event::Start(Tag::Paragraph) => {
                if let Some((link_range, url, image_range, src)) = lone_linked_image(&events, index)
                    && source_count.get(src) == Some(&1)
                    && !is_remote_source(src)
                    && is_repo_image(src)
                {
                    edits.push((link_range, body[image_range].to_string()));
                    image_links.insert(src.to_string(), url.to_string());
                }
            }
            _ => {}
        }
    }

    let Some(markdown) = apply(body, edits) else {
        return unchanged();
    };
    if !reads_as_allowed(body, &markdown, &image_links) {
        return unchanged();
    }
    PreparedPreview {
        markdown,
        image_links,
    }
}

/// An image whose alt text is being read.
struct OpenImage<'a> {
    range: Range<usize>,
    src: &'a str,
    alt: String,
    html: Vec<(Range<usize>, String)>,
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

/// The edits that show an HTML block as the text it is written as: each line escaped, a line
/// followed by another one ending in a hard break so the lines stay lines, a blank line kept
/// blank. A line's leading whitespace is dropped, as a paragraph drops it, so that a line
/// after a blank one is not read as indented code.
fn html_block_edits(lines: &[(Range<usize>, &str)]) -> Vec<(Range<usize>, String)> {
    let blank = |text: &str| text.trim().is_empty();
    let mut edits = Vec::with_capacity(lines.len());
    for (i, (range, text)) in lines.iter().enumerate() {
        if blank(text) {
            continue;
        }
        let content = text.trim_end_matches(['\n', '\r']);
        let ending = &text[content.len()..];
        let mut line = escape_markdown(content.trim_start());
        let next_is_text = lines.get(i + 1).is_some_and(|(_, next)| !blank(next));
        if next_is_text && !ending.is_empty() {
            line.push('\\');
        }
        line.push_str(ending);
        edits.push((range.clone(), line));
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

/// Whether `prepared` holds only what it may: no HTML; images only of sources `source` shows
/// as images and are not addresses; links only to where `source` links to or shows an image
/// from; and an image link only for an image it still shows.
fn reads_as_allowed(source: &str, prepared: &str, image_links: &HashMap<String, String>) -> bool {
    let mut images = HashSet::new();
    let mut destinations = HashSet::new();
    for event in Parser::new_ext(source, file_options()) {
        match event {
            Event::Start(Tag::Image { dest_url, .. }) => {
                if !is_remote_source(&dest_url) {
                    images.insert(dest_url.to_string());
                }
                destinations.insert(dest_url.to_string());
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                destinations.insert(dest_url.to_string());
            }
            _ => {}
        }
    }
    let mut shown = HashSet::new();
    for event in Parser::new_ext(prepared, file_options()) {
        match event {
            Event::Html(_) | Event::InlineHtml(_) => return false,
            Event::Start(Tag::Image { dest_url, .. }) => {
                if !images.contains(dest_url.as_ref()) {
                    return false;
                }
                shown.insert(dest_url.to_string());
            }
            Event::Start(Tag::Link { dest_url, .. })
                if !destinations.contains(dest_url.as_ref()) =>
            {
                return false;
            }
            _ => {}
        }
    }
    image_links
        .iter()
        .all(|(src, url)| shown.contains(src) && destinations.contains(url))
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
    fn linked_images_among_other_text_or_each_other_stay_as_written() {
        for body in [
            "[![a](assets/a.png)](https://a.example) [![b](assets/b.png)](https://b.example)\n",
            "See [![a](assets/a.png)](https://a.example)\n",
            "[![a](assets/a.png) and text](https://a.example)\n",
            "| [![a](assets/a.png)](https://a.example) |\n| - |\n",
            // The same source twice: a press could not tell them apart.
            "[![a](assets/a.png)](https://a.example)\n\n![a](assets/a.png)\n",
            // Not an image of the repository.
            "[![a](docs/a.png)](https://a.example)\n",
        ] {
            let out = prepared(body);
            assert_eq!(out.markdown, body);
            assert!(out.image_links.is_empty(), "{body}");
        }
    }

    #[test]
    fn repository_images_and_ordinary_text_are_left_alone() {
        let body = "# Title\n\n![a](assets/a.png)\n\n| ![a](assets/b.png) |\n| - |\n\n`<img>` in code\n\n```html\n<img src=x>\n```\n";
        assert_eq!(markdown(body), body);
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

    #[test]
    fn a_hostile_text_is_prepared_in_bounded_time() {
        let body =
            "<div>[![a](assets/a.png)](x)</div>\n".repeat(20_000) + &"<img src=x>".repeat(20_000);
        let started = std::time::Instant::now();
        let out = markdown(&body);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(reading(&out).is_empty());
    }
}
