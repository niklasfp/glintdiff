//! Issue and pull request links for `glintdiff-gui`.
//!
//! A reference is a pressable range of ordinary text (`rune::Link`): it shows a hand, opens
//! the system browser on click, on Enter or Space when focused, and offers Copy Link on a
//! secondary click, and shows a preview card while the pointer rests on it
//! ([`crate::link_card_ui`]). Which ranges are references, and where they point, comes from the
//! resolver that travels with the review context (`glintdiff_core::references`), so the GUI
//! links exactly what the TUI, the CLI and the exports link.

use rune::{El, Link, Span, Tx, text};

use crate::AppState;
use crate::theme::GuiTheme;

fn link_span(start: usize, end: usize, theme: &GuiTheme) -> Span {
    Span {
        underline: Some(theme.accent),
        ..Span::new(start, end).color(theme.accent)
    }
}

fn with_links(mut el: El, links: Vec<Link>) -> El {
    if links.is_empty() {
        return el;
    }
    for link in links {
        el = el.link(link);
    }
    el.on_link(|st: &mut AppState, url: &str, tx: &mut Tx| st.open_link(url, tx))
        // An issue or pull request link shows its preview card while the pointer rests on it.
        .on_link_hover(|st: &mut AppState, url, rect, tx: &mut Tx| st.hover_link(url, rect, tx))
}

/// `body` as text in which every issue reference is a link. The caller sets font, colour and
/// wrapping as for any text.
pub fn linked_text(s: &AppState, body: &str, theme: &GuiTheme) -> El {
    let mut spans = Vec::new();
    let mut links = Vec::new();
    let mut at = 0;
    for segment in s.external.links.segments(body) {
        let end = at + segment.text.len();
        if let Some(url) = segment.url {
            spans.push(link_span(at, end, theme));
            links.push(Link::new(at..end, url.clone()).href(url));
        }
        at = end;
    }
    with_links(text(body).spans(spans), links)
}

/// A name that leads to a web address and looks like the text it is: for a list in which every
/// line is one, or beside a title, where the colour and line of a link would be all there is
/// to see.
pub fn quiet_link(label: impl Into<String>, url: Option<&str>) -> El {
    let label = label.into();
    let link = url
        .filter(|u| glintdiff_core::references::is_http_url(u))
        .map(|url| Link::new(0..label.len(), url).href(url));
    with_links(text(label), link.into_iter().collect())
}

/// A label that is one link as a whole (`PR #42`, an issue key). Without a URL it is plain
/// text: a reference with no known address is never given a guessed one.
pub fn link_label(label: impl Into<String>, url: Option<&str>, theme: &GuiTheme) -> El {
    let label = label.into();
    match url.filter(|u| glintdiff_core::references::is_http_url(u)) {
        Some(url) => {
            let end = label.len();
            with_links(
                text(label).spans(vec![link_span(0, end, theme)]),
                vec![Link::new(0..end, url).href(url)],
            )
        }
        None => text(label),
    }
}
