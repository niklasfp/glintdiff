//! The pull request description of the Overview, and the bodies of review
//! comments, replies and review threads, which are drawn the same way.
//!
//! The description is Markdown from the host. `AppState::set_external` prepares it once when
//! the review's context changes (`glintdiff_core::description`): what arrives here holds no
//! HTML and no image, and every link in it is a web address. It is drawn the way the file
//! preview is (`markdown_ui`), with nothing that reads the repository or the network attached:
//! no image source, and a link handler that opens web addresses only.
//!
//! Comment and reply bodies are untrusted text too (agents and remote reviewers write them)
//! and are prepared by the same rules, once each, when the comments are loaded: see
//! [`CommentBodies`]. The composer edits plain text; only stored bodies are drawn here.

use glintdiff_core::assistant::answer::{folders_before_name, place_of};
use glintdiff_core::description::{Description, PreparedBodies, segments_prepared};
use rune::{El, InlineBox, TextStyle, Tx, col, text};
use rune_kit::syntax::SyntaxTheme;
use rune_kit::{InlineBoxItem, InlineDecorations, InlineTextCtx, Kit, Markdown, MarkdownStyle};

use crate::AppState;
use crate::markdown_ui;
use crate::theme::GuiTheme;

/// A comment or reply body as the desktop app keeps it: prepared, and cut at its alerts, once
/// when the comments are loaded (`AppState::refresh_comment_bodies`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentBody {
    pub description: Description,
    pub document: markdown_ui::Document,
}

impl CommentBody {
    pub fn new(description: Description) -> Self {
        let document = document_of(&description);
        Self {
            description,
            document,
        }
    }
}

/// Every comment, reply and review thread body the app shows, by text.
pub type CommentBodies = PreparedBodies<CommentBody>;

/// `description` cut at its alerts, for [`markdown_ui::render`].
pub fn document_of(description: &Description) -> markdown_ui::Document {
    match description {
        Description::Markdown(markdown) => {
            markdown_ui::Document::new(markdown, segments_prepared(markdown))
        }
        Description::Empty | Description::Plain { .. } => markdown_ui::Document::default(),
    }
}

/// One piece of an answer of the assistant, drawn as a comment is. A link to a place of the
/// review (`glintdiff_core::assistant::answer::place_of`) goes there.
pub fn render_answer_piece(
    piece: &CommentBody,
    key: &str,
    theme: &GuiTheme,
    kit: &Kit,
    syn: &SyntaxTheme,
) -> Option<El> {
    render_prepared(
        &piece.description,
        &piece.document,
        Selection::OfTheWhole,
        key,
        theme.ui(kit),
        theme,
        kit,
        syn,
    )
}

/// The description of the review's pull request, or `None` when there is nothing to show.
/// `folded` where only its start is in sight: a long one is then no more than that.
pub fn render(
    s: &AppState,
    folded: bool,
    font: TextStyle,
    theme: &GuiTheme,
    kit: &Kit,
    syn: &SyntaxTheme,
) -> Option<El> {
    let start = s.pr_description_start.as_ref().filter(|_| folded);
    let (description, document) = match start {
        Some(start) => (&start.description, &start.document),
        None => (&s.pr_description, &s.pr_description_document),
    };
    render_prepared(
        description,
        document,
        Selection::ItsOwn,
        "pr-description",
        font,
        theme,
        kit,
        syn,
    )
}

/// A pull request description other than the review's own (a row of the Review Queue), cut
/// at its alerts in `document`, drawn as the PR card draws the review's.
pub fn render_description(
    description: &Description,
    document: &markdown_ui::Document,
    key: &str,
    theme: &GuiTheme,
    kit: &Kit,
    syn: &SyntaxTheme,
) -> Option<El> {
    render_prepared(
        description,
        document,
        Selection::ItsOwn,
        key,
        theme.small(kit),
        theme,
        kit,
        syn,
    )
}

/// The body of a comment or a reply, drawn as a description is, in `font`. `key` names it
/// among the other bodies of its card. A body that was not prepared (it is not among the
/// comments loaded) is shown as the text it is.
pub fn render_comment_body(
    s: &AppState,
    body: &str,
    key: &str,
    font: TextStyle,
    theme: &GuiTheme,
    kit: &Kit,
    syn: &SyntaxTheme,
) -> El {
    let rendered = match s.comment_bodies.get(body) {
        Some(prepared) => render_prepared(
            &prepared.description,
            &prepared.document,
            Selection::ItsOwn,
            key,
            font,
            theme,
            kit,
            syn,
        ),
        // A selection of its own, also inside the rows of a diff.
        None => Some(
            col().key(key.to_string()).selection_group(true).child(
                text(body.to_string())
                    .wrap()
                    .font(font)
                    .color(theme.ink)
                    .selectable(true),
            ),
        ),
    };
    rendered.unwrap_or_else(|| col().key(key.to_string()))
}

/// Leaves out what does not have to show of a link to a place: the folders before the name of a
/// file no other file of the review goes by. The card is narrow. Only the drawing leaves them
/// out: a copy and a screen reader have the whole path.
fn without_folders(ctx: &InlineTextCtx<'_>, content: &str) -> InlineDecorations {
    let mut shown = InlineDecorations::new();
    for (start, end, url) in ctx.links() {
        let folders = folders_before_name(url);
        if folders == 0 {
            continue;
        }
        // The text of a link in inline code starts with the room around the code.
        let at = place_of(url).and_then(|place| {
            let folders = place.path.get(..folders)?;
            Some(*start + content.get(*start..*end)?.find(folders)?)
        });
        if let Some(at) = at {
            shown.push_inline_box(InlineBoxItem::replace(
                at..at + folders,
                InlineBox::new(0.0, 0.0),
                col().key(format!("place-folders-{at}")),
            ));
        }
    }
    shown
}

/// What a drag over a prepared text selects.
#[derive(Clone, Copy)]
enum Selection {
    /// The text alone.
    ItsOwn,
    /// What the text is a piece of, which is a selection group itself.
    OfTheWhole,
}

/// Text from the host, prepared: Markdown with no HTML and no image whose links are web
/// addresses, or plain text under a note. Nothing that reads the repository or the network is
/// attached: no image source, and a link handler that opens web addresses and places of the review
/// only.
#[allow(clippy::too_many_arguments)]
fn render_prepared(
    description: &Description,
    document: &markdown_ui::Document,
    selection: Selection,
    key: &str,
    font: TextStyle,
    theme: &GuiTheme,
    kit: &Kit,
    syn: &SyntaxTheme,
) -> Option<El> {
    match description {
        Description::Empty => None,
        Description::Markdown(markdown) => {
            let style = style(theme, kit, syn, font);
            let look = markdown_ui::Look {
                style: &style,
                body: font,
            };
            let look_for_addresses = document.look_for_addresses();
            let is_piece = matches!(selection, Selection::OfTheWhole);
            let document =
                markdown_ui::render(markdown, document, &look, theme, kit, |_, markdown| {
                    Markdown::new(markdown)
                        // A long table builds the rows in view only.
                        .windowed(true)
                        .tasks_read_only()
                        .selectable(true)
                        // Mermaid diagrams are prepared on load for file previews only; keep
                        // fences in untrusted descriptions and comments as code blocks so nothing
                        // parses a diagram in a frame here.
                        .diagram_renderer(|_, _| None)
                        // Every link in the text is written out by the time it gets here: the
                        // component is not left to find more. An address in inline code cannot
                        // be written as a link, so the component finds those. What is shown is
                        // where the link goes.
                        .autolink(false)
                        .autolink_code(look_for_addresses)
                        // The card is narrow: a long address or path breaks rather than
                        // widening it.
                        .wrap_anywhere(true)
                        .on_inline_text(without_folders)
                        // The text of a link is the author's; where it goes is shown on
                        // hover.
                        .link_help(|url| {
                            let to = place_of(url).map(|at| at.label());
                            let to = to.as_deref().unwrap_or(url);
                            Some(crate::tooltips::wrappable(to).into_owned())
                        })
                        .on_link_tx(|st: &mut AppState, url, tx: &mut Tx| match place_of(url) {
                            Some(at) => st.go_to_place(at, tx),
                            None => st.open_link(url, tx),
                        })
                        .on_link_hover(|st: &mut AppState, url, rect, tx: &mut Tx| {
                            st.hover_link(url.filter(|url| place_of(url).is_none()), rect, tx)
                        })
                });
            Some(
                col()
                    .key(key.to_string())
                    .w_full()
                    .min_w(0.0)
                    .child(if is_piece {
                        document.selection_group(false)
                    } else {
                        document
                    }),
            )
        }
        Description::Plain { text: body, note } => Some(
            col()
                .key(key.to_string())
                .w_full()
                .min_w(0.0)
                .gap(4.0)
                .child(
                    text(note.clone())
                        .key(format!("{key}-note"))
                        .wrap()
                        .font(font)
                        .color(theme.warn),
                )
                .child(
                    text(body.clone())
                        .key(format!("{key}-plain"))
                        .wrap()
                        .font(font)
                        .color(theme.ink_secondary)
                        .selectable(true),
                )
                // A selection of its own, also inside the rows of a diff.
                .selection_group(matches!(selection, Selection::ItsOwn)),
        ),
    }
}

/// The Markdown style of a card: `body` for the text, headings a little above it, code in
/// the code font. Sizes come from the configured fonts.
fn style(theme: &GuiTheme, kit: &Kit, syn: &SyntaxTheme, body: TextStyle) -> MarkdownStyle {
    let heading = |scale: f32| TextStyle {
        size: (body.size * scale).round(),
        line_height: (body.size * scale * 1.35).round(),
        weight: 600.0,
        ..body
    };
    MarkdownStyle::from_kit(kit)
        .text(theme.ink_secondary)
        .muted(theme.muted)
        .link(theme.accent)
        .body_font(body)
        .heading_font(1, heading(1.3))
        .heading_font(2, heading(1.15))
        .heading_font(3, heading(1.05))
        .code_block_font(theme.mono_small(kit))
        .code_block(theme.panel, theme.border_subtle)
        .rule(theme.border)
        .syntax_theme(*syn)
}
