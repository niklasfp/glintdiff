//! Mermaid diagram preparation and rendering for the desktop app's Markdown and `.mmd` /
//! `.mermaid` previews.
//!
//! Diagrams are parsed and laid out once when a document loads (and re-prepared once if the
//! theme or fonts change), never in a frame. Drawing a prepared [`PreparedDiagram`] in a frame
//! only turns its already-laid-out [`DrawingModel`] into Rune elements.
//!
//! Nothing here reaches the network, reads outside the repository, loads remote icons/fonts/images,
//! or follows diagram links: `rune-mermaid` renders purely with Rune shapes and the app's fonts,
//! and ignores Mermaid `click`, `link`, and `::icon(...)` directives.

use std::collections::{HashMap, HashSet};

use glintdiff_core::preview::{
    MAX_MERMAID_DIAGRAMS_PER_DOC, MAX_MERMAID_ITEMS, MAX_MERMAID_SOURCE_BYTES, format_byte_size,
};
use glintdiff_core::preview_markdown::{mermaid_blocks, normalize_mermaid_source};
use rune::{Color, Cursor, El, Icon, TextStyle, col, el, icon, row, text};
use rune_kit::mermaid::{DrawingModel, MermaidError, try_prepare};
use rune_kit::{Kit, MarkdownStyle};

use crate::AppState;
use crate::markdown_ui::outline_icon;
use crate::theme::GuiTheme;

/// Widest a fenced Mermaid diagram inside a Markdown preview lays out before scaling down.
pub const FENCE_MAX_WIDTH: f32 = 760.0;

/// Widest a standalone `.mmd` / `.mermaid` file preview lays out before scaling down.
pub const STANDALONE_MAX_WIDTH: f32 = 860.0;

/// Padding around the drawn diagram inside its card.
const CARD_PAD: f32 = 16.0;

/// Largest accessible description stored on a rendered diagram figure, computed once on load so
/// frames do not copy up to 64 KiB of raw source.
const MAX_A11Y_DESCRIPTION_BYTES: usize = 2048;

/// Warning triangle outline icon for diagram error banners.
static WARN_ICON: Icon = outline_icon!(
    "glintdiff-mermaid-warn",
    r#"<path d="M8 2L14.5 13.5H1.5Z"/><path d="M8 6.5V9.5"/><circle cx="8" cy="11.5" r="0.45" fill="currentColor"/>"#
);

#[cfg(test)]
thread_local! {
    static PARSE_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Number of Mermaid diagram parses performed on the current thread in tests.
#[cfg(test)]
pub fn parse_count() -> usize {
    PARSE_COUNT.with(std::cell::Cell::get)
}

/// Fingerprint of the theme colours, diagram font and target width a prepared diagram was laid out
/// for. A theme or font change alters this key so prepared diagrams are rebuilt once.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LookKey {
    dark: bool,
    text: Color,
    muted: Color,
    surface: Color,
    surface_border: Color,
    node_fill: Color,
    node_border: Color,
    line: Color,
    note_fill: Color,
    note_border: Color,
    hover: Color,
    font_size: f32,
    font_line_height: f32,
    font_tracking: f32,
    max_width: f32,
}

impl LookKey {
    pub fn from_theme(theme: &GuiTheme, kit: &Kit, max_width: f32) -> Self {
        let font = diagram_font(theme, kit);
        let node_fill = if theme.dark { theme.bar } else { theme.bg };
        Self {
            dark: theme.dark,
            text: theme.ink,
            muted: theme.muted,
            surface: theme.panel,
            surface_border: theme.border_subtle,
            node_fill,
            node_border: theme.border,
            line: theme.ink_secondary,
            note_fill: kit.c.warning.bg,
            note_border: kit.c.warning.border,
            hover: theme.accent,
            font_size: font.size,
            font_line_height: font.line_height,
            font_tracking: font.tracking,
            max_width,
        }
    }
}

/// One Mermaid diagram prepared at document load time.
#[derive(Clone)]
pub enum PreparedDiagram {
    Ready {
        kind: &'static str,
        description: String,
        model: Box<DrawingModel>,
    },
    Error {
        message: String,
    },
}

impl PreparedDiagram {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    pub fn error_message(&self) -> Option<&str> {
        match self {
            Self::Ready { .. } => None,
            Self::Error { message } => Some(message.as_str()),
        }
    }
}

/// Builds a `MarkdownStyle` configured with GlintDiff's theme colours, diagram font and caps for
/// preparing Mermaid diagrams.
pub fn diagram_style(theme: &GuiTheme, kit: &Kit, max_width: f32) -> MarkdownStyle {
    let font = diagram_font(theme, kit);
    let node_fill = if theme.dark { theme.bar } else { theme.bg };
    let cluster_fill = theme.ink.alpha(if theme.dark { 0.04 } else { 0.035 });
    MarkdownStyle::from_kit(kit)
        .text(theme.ink)
        .muted(theme.muted)
        .diagram(node_fill, theme.border, theme.ink_secondary)
        .diagram_surface(theme.panel, theme.border_subtle, cluster_fill)
        .diagram_note(kit.c.warning.bg, kit.c.warning.border)
        .diagram_font(font)
        .diagram_max_width(max_width)
        .diagram_min_scale(0.75)
        .diagram_max_items(MAX_MERMAID_ITEMS)
        .diagram_hover(theme.accent, true)
}

fn diagram_font(theme: &GuiTheme, kit: &Kit) -> TextStyle {
    let ui = theme.ui(kit);
    let size = (ui.size * 0.95).round().max(11.0);
    let line_height = (size * 1.4).round().max(size + 3.0);
    TextStyle {
        size,
        line_height,
        ..ui
    }
}

/// Parses and lays out one Mermaid diagram source under GlintDiff's source-size and item-count
/// caps. Call when a document loads or when the theme changes, never in a frame.
pub fn prepare_one(src: &str, style: &MarkdownStyle, max_width: f32) -> PreparedDiagram {
    #[cfg(test)]
    PARSE_COUNT.with(|c| c.set(c.get() + 1));

    let trimmed = normalize_mermaid_source(src);
    if trimmed.len() > MAX_MERMAID_SOURCE_BYTES {
        return PreparedDiagram::Error {
            message: format!(
                "Mermaid diagram is {}; diagrams are limited to {}.",
                format_byte_size(trimmed.len() as u64),
                format_byte_size(MAX_MERMAID_SOURCE_BYTES as u64)
            ),
        };
    }
    match try_prepare(trimmed, style, max_width) {
        Ok(model) => PreparedDiagram::Ready {
            kind: diagram_kind_label(trimmed),
            description: bounded_description(trimmed),
            model: Box::new(model),
        },
        Err(err) => PreparedDiagram::Error {
            message: format_error(&err),
        },
    }
}

/// Parses and lays out every fenced ```` ```mermaid ```` block in a Markdown body, deduplicated by
/// normalised source and capped at [`MAX_MERMAID_DIAGRAMS_PER_DOC`] diagrams per document.
pub fn prepare_document(
    body: &str,
    style: &MarkdownStyle,
    max_width: f32,
) -> HashMap<String, PreparedDiagram> {
    let mut out = HashMap::new();
    let mut prepared_count = 0usize;
    let mut seen = HashSet::new();
    for block in mermaid_blocks(body) {
        if !seen.insert(block.clone()) {
            continue;
        }
        let diagram = if prepared_count < MAX_MERMAID_DIAGRAMS_PER_DOC {
            prepared_count += 1;
            prepare_one(&block, style, max_width)
        } else {
            PreparedDiagram::Error {
                message: format!(
                    "Document has more than {MAX_MERMAID_DIAGRAMS_PER_DOC} Mermaid diagrams; showing source."
                ),
            }
        };
        out.insert(block, diagram);
    }
    out
}

/// Renders one fenced ```` ```mermaid ```` block inside a Markdown preview from its pre-parsed
/// [`PreparedDiagram`], never parsing during a frame.
pub fn render_fence(
    fence_id: (usize, usize),
    src: &str,
    prepared: &PreparedDiagram,
    show_source: bool,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let suffix = format!("{}-{}", fence_id.0, fence_id.1);
    match prepared {
        PreparedDiagram::Ready {
            kind,
            description,
            model,
        } => {
            let title = if show_source {
                format!("{kind} · Source")
            } else {
                (*kind).to_string()
            };
            let button_label = if show_source { "Diagram" } else { "Source" };
            let toggle = row()
                .key(format!("mermaid-toggle-{suffix}"))
                .role("button")
                .label(if show_source {
                    "Show diagram"
                } else {
                    "Show Mermaid source"
                })
                .focusable(true)
                .focus_ring(1.0, 0.0, theme.border_focus)
                .px(8.0)
                .py(2.0)
                .radius(4.0)
                .fill(theme.panel)
                .border(1.0, theme.border_subtle)
                .hover(theme.hover)
                .cursor(Cursor::Pointer)
                .on_press(move |st: &mut AppState| st.preview.toggle_mermaid_source(fence_id))
                .child(text(button_label).font(theme.small(kit)).color(theme.ink));
            let header = card_header(title, Some(toggle), theme, kit);
            let body = if show_source {
                source_body(src, format!("mermaid-source-{suffix}"), theme, kit)
            } else {
                diagram_body(format!("mermaid-scroll-{suffix}"), kind, description, model)
            };
            card_frame(format!("mermaid-card-{suffix}"), theme.border_subtle, theme)
                .child(header)
                .child(body)
        }
        PreparedDiagram::Error { message } => render_error_card(
            format!("mermaid-card-{suffix}"),
            format!("mermaid-error-{suffix}"),
            format!("mermaid-source-{suffix}"),
            message,
            src,
            theme,
            kit,
        ),
    }
}

/// Renders a standalone `.mmd` / `.mermaid` file in Preview mode from its pre-parsed
/// [`PreparedDiagram`], never parsing during a frame.
pub fn render_standalone(src: &str, prepared: &PreparedDiagram, theme: &GuiTheme, kit: &Kit) -> El {
    match prepared {
        PreparedDiagram::Ready {
            kind,
            description,
            model,
        } => {
            let hint = text("M for source")
                .font(theme.small(kit))
                .color(theme.muted);
            let header = card_header((*kind).to_string(), Some(hint), theme, kit);
            let body = diagram_body(
                "mermaid-scroll-standalone".to_string(),
                kind,
                description,
                model,
            );
            card_frame(
                "preview-mermaid-card".to_string(),
                theme.border_subtle,
                theme,
            )
            .child(header)
            .child(body)
        }
        PreparedDiagram::Error { message } => render_error_card(
            "preview-mermaid-card".to_string(),
            "mermaid-error-standalone".to_string(),
            "mermaid-source-standalone".to_string(),
            message,
            src,
            theme,
            kit,
        ),
    }
}

fn card_frame(key: String, border_color: Color, theme: &GuiTheme) -> El {
    col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .radius(6.0)
        .fill(theme.panel)
        .border(1.0, border_color)
        .border_layout()
        .clip_rounded(6.0)
}

fn card_header(title: String, trailing: Option<El>, theme: &GuiTheme, kit: &Kit) -> El {
    let mut bar = row()
        .w_full()
        .px(12.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .fill(theme.bar)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(
            text(title)
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        )
        .child(el().grow(1.0));
    if let Some(right) = trailing {
        bar = bar.child(right);
    }
    bar
}

fn diagram_body(
    scroll_key: String,
    kind: &'static str,
    description: &str,
    model: &DrawingModel,
) -> El {
    let drawing = model.draw(|_| Vec::new());
    let figure = drawing
        .el
        .role("figure")
        .label(kind)
        .description(description.to_string());
    // Always place the diagram inside a horizontal scroll viewport with flexible spacers on
    // both sides: when the diagram fits the pane it centres cleanly, and when the pane is
    // narrower than the diagram both spacers collapse to zero so the leading edge stays at 0
    // and the user can scroll sideways without clipping either side.
    col().key(scroll_key).w_full().scroll_x().child(
        row()
            .w_full()
            .child(el().grow(1.0).shrink())
            .child(col().padding(CARD_PAD).child(figure))
            .child(el().grow(1.0).shrink()),
    )
}

fn bounded_description(src: &str) -> String {
    let trimmed = src.trim();
    if trimmed.len() <= MAX_A11Y_DESCRIPTION_BYTES {
        return trimmed.to_string();
    }
    let mut cut = MAX_A11Y_DESCRIPTION_BYTES;
    while cut > 0 && !trimmed.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut out = String::with_capacity(cut + '…'.len_utf8());
    out.push_str(&trimmed[..cut]);
    out.push('…');
    out
}

fn source_body(src: &str, key: String, theme: &GuiTheme, kit: &Kit) -> El {
    let shown = normalize_mermaid_source(src);
    let shown = if shown.is_empty() { " " } else { shown };
    col().w_full().scroll_x().child(
        col().padding(12.0).child(
            text(shown.to_string())
                .key(key)
                .font(theme.mono(kit))
                .color(theme.ink)
                .selectable(true)
                .selection_color(kit.selection()),
        ),
    )
}

fn render_error_card(
    card_key: String,
    error_key: String,
    source_key: String,
    message: &str,
    src: &str,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let title_font = TextStyle {
        weight: 600.0,
        ..theme.small(kit)
    };
    let banner = col()
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(4.0)
        .fill(theme.bar)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(
            row()
                .center_y()
                .gap(6.0)
                .child(
                    icon(&WARN_ICON, title_font.size)
                        .color(theme.warn)
                        .a11y_hidden(),
                )
                .child(
                    text("Mermaid diagram could not be rendered")
                        .font(title_font)
                        .color(theme.warn),
                ),
        )
        .child(
            text(message.to_string())
                .key(error_key)
                .role("status")
                .font(theme.small(kit))
                .color(theme.ink_secondary)
                .wrap()
                .selectable(true)
                .selection_color(kit.selection()),
        );
    card_frame(card_key, theme.warn.alpha(0.55), theme)
        .child(banner)
        .child(source_body(src, source_key, theme, kit))
}

fn format_error(err: &MermaidError) -> String {
    let raw = err.to_string();
    let mut chars = raw.chars();
    let mut out = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
        None => "Mermaid diagram could not be parsed".to_string(),
    };
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

/// Human-readable label for a Mermaid diagram from its header line, skipping leading blank lines,
/// `%%` comments/directives and optional `--- ... ---` front matter.
pub fn diagram_kind_label(src: &str) -> &'static str {
    let mut lines = src.lines().map(str::trim).peekable();
    while let Some(line) = lines.peek().copied() {
        if line.is_empty() || line.starts_with("%%") {
            lines.next();
            continue;
        }
        if line == "---" {
            lines.next();
            for inner in lines.by_ref() {
                if inner == "---" {
                    break;
                }
            }
            continue;
        }
        break;
    }
    let Some(header) = lines.next() else {
        return "Diagram";
    };
    let keyword = header
        .split(|c: char| c.is_whitespace() || c == ';' || c == ':')
        .next()
        .unwrap_or("");
    match keyword.trim_end_matches("-beta").trim_end_matches("-v2") {
        "graph" | "flowchart" => "Flowchart",
        "sequenceDiagram" => "Sequence diagram",
        "stateDiagram" => "State diagram",
        "classDiagram" => "Class diagram",
        "erDiagram" => "Entity relationship diagram",
        "gantt" => "Gantt chart",
        "pie" => "Pie chart",
        "mindmap" => "Mind map",
        "timeline" => "Timeline",
        "journey" => "User journey",
        "gitGraph" => "Git graph",
        "quadrantChart" => "Quadrant chart",
        "xychart" => "XY chart",
        "sankey" => "Sankey diagram",
        "block" => "Block diagram",
        "requirementDiagram" => "Requirement diagram",
        c if c.starts_with("C4") => "C4 diagram",
        _ => "Diagram",
    }
}
