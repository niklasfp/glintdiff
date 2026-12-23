//! Review comment and reply bodies as the terminal draws them: Markdown, laid out by
//! [`crate::markdown_view`] like the pull request description.
//!
//! A body is untrusted text (an agent or a remote reviewer may have written it), so it is
//! prepared by `glintdiff_core::description` exactly as a description is: no HTML, no image,
//! links to web addresses only, and plain text with a note when it is too large. Bodies are
//! prepared and parsed once, when the comments are loaded ([`AppModel::refresh_comment_bodies`]),
//! and each is laid out once per width, theme and way of showing links; drawing a comment
//! slices lines out of that layout. The composer edits plain text, and exports, the command
//! line and the MCP tools keep the text as written: only what is drawn here is Markdown.
//!
//! [`AppModel::refresh_comment_bodies`]: crate::state::AppModel::refresh_comment_bodies

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use glintdiff_core::description::{Description, PreparedBodies, parse_prepared};
use glintdiff_core::markdown::{MarkdownDoc, plain_text_doc};
use glintdiff_core::references::LinkResolver;

use crate::markdown_view::{LinkDisplay, MdLine, MdSurface, layout_markdown_with};
use crate::pr_view::without_key_links;
use crate::state::{AppModel, FocusPane, InspectorTab, Msg, Overlay};
use crate::theme::TuiTheme;

/// Layouts kept per body: enough for every place a body can be drawn at once (the diff pane
/// at two indents, as a comment and as a reply, the Comments tab at two, the PR tab), so
/// drawing one does not throw away the layout of another.
const KEPT_LAYOUTS: usize = 6;

/// What a layout depends on.
type LayoutKey = (u16, LinkDisplay, MdSurface, TuiTheme);

/// A comment or reply body, prepared and parsed once, with its recent layouts.
#[derive(Debug)]
pub struct CommentBody {
    description: Description,
    doc: MarkdownDoc,
    layouts: RefCell<Vec<(LayoutKey, Rc<[MdLine]>)>>,
}

/// Every body the TUI shows, by text.
pub type CommentBodies = PreparedBodies<CommentBody>;

impl CommentBody {
    pub fn new(description: Description) -> Self {
        let doc = match &description {
            Description::Empty => MarkdownDoc::default(),
            Description::Markdown(markdown) => parse_prepared(markdown),
            Description::Plain { text, .. } => plain_text_doc(text),
        };
        Self {
            description,
            doc,
            layouts: RefCell::new(Vec::new()),
        }
    }

    /// The body laid out as `layout` says, kept like that of a comment.
    pub fn lines_for(&self, layout: BodyLayout<'_>) -> Rc<[MdLine]> {
        self.lines(layout.key(), layout.known)
    }

    /// The body laid out `width` cells wide: computed the first time it is asked for with
    /// these settings, and handed back from then on.
    fn lines(&self, key: LayoutKey, known: &LinkResolver) -> Rc<[MdLine]> {
        let mut layouts = self.layouts.borrow_mut();
        if let Some(at) = layouts.iter().position(|(k, _)| *k == key) {
            let entry = layouts.remove(at);
            let lines = Rc::clone(&entry.1);
            layouts.push(entry);
            return lines;
        }
        let lines: Rc<[MdLine]> = lay_out(&self.description, &self.doc, key.clone(), known).into();
        if layouts.len() == KEPT_LAYOUTS {
            layouts.remove(0);
        }
        layouts.push((key, Rc::clone(&lines)));
        lines
    }
}

fn lay_out(
    description: &Description,
    doc: &MarkdownDoc,
    (width, links, surface, t): LayoutKey,
    known: &LinkResolver,
) -> Vec<MdLine> {
    let mut out = Vec::new();
    if let Description::Plain { note, .. } = description {
        // Why the body is not formatted, in the colour of a warning, above the text.
        for mut line in layout_markdown_with(
            &plain_text_doc(note),
            width,
            &t,
            LinkDisplay::Spelled,
            surface,
        ) {
            for span in &mut line.line.spans {
                span.style = Style::default().fg(t.warn);
            }
            out.push(line);
        }
    }
    // Where destinations are written out, an issue key is shown alone, as everywhere else:
    // its address is on the issue's own row.
    let spelled;
    let doc = match links {
        LinkDisplay::Hyperlink => doc,
        LinkDisplay::Spelled => {
            spelled = MarkdownDoc {
                front_matter: None,
                blocks: without_key_links(&doc.blocks, known),
            };
            &spelled
        }
    };
    out.extend(layout_markdown_with(doc, width, &t, links, surface));
    out
}

/// Where a body is drawn, and what that place lays it out with.
#[derive(Clone, Copy)]
pub struct BodyLayout<'a> {
    pub width: u16,
    pub links: LinkDisplay,
    pub surface: MdSurface,
    pub theme: &'a TuiTheme,
    /// The review's link resolver, which says which links are issue keys.
    pub known: &'a LinkResolver,
}

impl BodyLayout<'_> {
    fn key(&self) -> LayoutKey {
        (self.width, self.links, self.surface, self.theme.clone())
    }
}

/// `body` laid out as `layout` says. A body that was not prepared (it was not among the
/// comments loaded) is shown as the plain text it is, laid out but not kept.
pub fn body_lines(bodies: &CommentBodies, body: &str, layout: BodyLayout<'_>) -> Rc<[MdLine]> {
    match bodies.get(body) {
        Some(prepared) => prepared.lines_for(layout),
        None => layout_markdown_with(
            &plain_text_doc(body),
            layout.width,
            layout.theme,
            LinkDisplay::Spelled,
            layout.surface,
        )
        .into(),
    }
}

/// How links are shown in a body drawn by a view whose rows are where they are drawn.
pub fn link_display(hyperlinks: bool) -> LinkDisplay {
    if hyperlinks {
        LinkDisplay::Hyperlink
    } else {
        LinkDisplay::Spelled
    }
}

/// `line` indented by `indent` cells, every cell without a background of its own given
/// `background`, filled to `width` cells.
pub fn card_line(
    line: &Line<'static>,
    indent: usize,
    background: Style,
    width: u16,
) -> Line<'static> {
    let mut spans = Vec::with_capacity(line.spans.len() + 2);
    spans.push(Span::styled(" ".repeat(indent), background));
    spans.extend(line.spans.iter().map(|span| {
        let mut span = span.clone();
        if span.style.bg.is_none() {
            span.style.bg = background.bg;
        }
        span
    }));
    fill(Line::from(spans), background, width)
}

/// `line` with blank cells of `background` up to `width` cells.
pub fn fill(mut line: Line<'static>, background: Style, width: u16) -> Line<'static> {
    let used = line.width();
    let width = usize::from(width);
    if used < width {
        line.spans
            .push(Span::styled(" ".repeat(width - used), background));
    }
    line
}

/// Where the Comments tab of the side panel is scrolled to, and the rows of the card under
/// the cursor as last drawn. A card taller than the panel is read by scrolling through it:
/// `j` / `k` scroll a row while the card under the cursor goes on below or above the view,
/// and move to the next card once it is read.
#[derive(Debug, Default)]
pub struct CommentsTabState {
    /// First row of the tab in view.
    scroll: usize,
    /// The cursor the last frame showed: when it moves, the view shows its card.
    shown_cursor: Option<usize>,
    /// The rows of the card under the cursor, and the rows in view, as last drawn.
    card: Range<usize>,
    viewport: usize,
}

impl CommentsTabState {
    /// The first row in view for a frame that shows the card `card` under `cursor` in
    /// `viewport` rows: the whole card when the cursor has moved to it (its heading first
    /// when it does not fit), else where the keys scrolled to, kept inside the card.
    pub fn scroll_for(&mut self, cursor: usize, card: Range<usize>, viewport: usize) -> usize {
        let fitted = card.end.saturating_sub(viewport).min(card.start);
        let last = card.end.saturating_sub(viewport).max(fitted);
        self.scroll = if self.shown_cursor == Some(cursor) {
            self.scroll.clamp(fitted, last)
        } else {
            fitted
        };
        self.shown_cursor = Some(cursor);
        self.card = card;
        self.viewport = viewport;
        self.scroll
    }
}

/// Lets the Comments tab scroll through a card taller than the panel before the cursor moves
/// to the next one. Returns `true` when the message was consumed.
pub fn intercept(model: &mut AppModel, msg: &Msg) -> bool {
    if model.focus != FocusPane::Inspector
        || model.inspector_tab != InspectorTab::Comments
        || model.overlay != Overlay::None
        // Not drawn yet, or drawn for another cursor: the view is the card's next frame.
        || model.comments_tab.viewport == 0
        || model.comments_tab.shown_cursor != Some(model.inspector_cursor)
    {
        return false;
    }
    let tab = &mut model.comments_tab;
    match msg {
        Msg::MoveDown if tab.card.end > tab.scroll + tab.viewport => {
            tab.scroll += 1;
            true
        }
        Msg::MoveUp if tab.card.start < tab.scroll => {
            tab.scroll -= 1;
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glintdiff_core::theme::Theme;

    fn theme() -> TuiTheme {
        TuiTheme::from_core(&Theme::dark(), crate::theme::ColorSupport::TrueColor)
    }

    fn text_of(lines: &[MdLine]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn a_body_is_laid_out_once_per_width_and_kept_for_each_place_it_is_drawn() {
        let known = LinkResolver::default();
        let mut bodies = CommentBodies::default();
        let body = "Use `Option`:\n\n- one\n- two";
        bodies.refresh(&known, [body], CommentBody::new);
        let t = theme();
        let at = |width| BodyLayout {
            width,
            links: LinkDisplay::Hyperlink,
            surface: MdSurface::Main,
            theme: &t,
            known: &known,
        };
        let first = body_lines(&bodies, body, at(40));
        assert_eq!(text_of(&first), ["Use Option:", "", "• one", "• two"]);
        let narrow = body_lines(&bodies, body, at(20));
        assert!(Rc::ptr_eq(&first, &body_lines(&bodies, body, at(40))));
        assert!(Rc::ptr_eq(&narrow, &body_lines(&bodies, body, at(20))));
    }

    #[test]
    fn an_oversized_body_is_plain_text_under_a_note() {
        let known = LinkResolver::default();
        let mut bodies = CommentBodies::default();
        let body = format!(
            "# not a heading\n{}",
            "x".repeat(glintdiff_core::description::MAX_DESCRIPTION_BYTES)
        );
        bodies.refresh(&known, [body.as_str()], CommentBody::new);
        let t = theme();
        let lines = body_lines(
            &bodies,
            &body,
            BodyLayout {
                width: 60,
                links: LinkDisplay::Spelled,
                surface: MdSurface::Panel,
                theme: &t,
                known: &known,
            },
        );
        let text = text_of(&lines);
        assert!(
            text[0].starts_with("This comment is larger than"),
            "{text:?}"
        );
        assert!(
            text.iter().any(|l| l == "# not a heading"),
            "shown as written"
        );
    }
}
