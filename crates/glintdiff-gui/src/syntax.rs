//! Syntax highlighting for `glintdiff-gui` powered by `rune_kit::syntax` (80 languages)
//! combined with intra-line word diff emphasis spans.

use std::ops::Range;

use glintdiff_core::ast::LineIdentifier;
use glintdiff_core::diff::{InlineSpan, LineCut, cut_long_line};
use glintdiff_core::store::DiffSide;
use rune::{Color, Cursor, El, Link, LinkPaint, Span, TextStyle, rich, text};
use rune_kit::Kit;
use rune_kit::syntax::{Highlight, Syntax, SyntaxTheme, highlight, known, lang_for_path};

use crate::AppState;
use crate::theme::{GuiTheme, from_rgb};

/// Maximum source size fed to `rune_kit::syntax` (matches 128 KiB cap, safely below the 256 KiB invariant).
const MAX_HIGHLIGHT_BYTES: usize = 128 * 1024;

/// Resolves a `rune_kit::syntax` language name from a repo-relative file path.
///
/// `rune_kit`'s table matches a file name or extension case-sensitively, and it lists neither
/// `.svg` nor `Containerfile`, `GNUmakefile` or a shell dotfile. Those are resolved here, so a
/// file is coloured as the same kind of file in both apps.
pub fn resolve_language(path: &str) -> Option<String> {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let lower = name.to_ascii_lowercase();
    [
        lang_for_path(path),
        lang_for_path(&lower),
        from_file_name(&lower),
    ]
    .into_iter()
    .flatten()
    .find(|lang| known(lang))
    .map(str::to_string)
}

/// The language of a name `rune_kit`'s table does not list: a Dockerfile or Containerfile with a
/// suffix, `GNUmakefile`, a shell dotfile, `Podfile`, or a file of the XML or Markdown family
/// whose extension the table spells differently, which the highlighter knows as `xml`, `html`,
/// `markdown` and `makefile`.
fn from_file_name(lower: &str) -> Option<&'static str> {
    if lower == "containerfile"
        || lower.starts_with("containerfile.")
        || lower.starts_with("dockerfile.")
    {
        return Some("dockerfile");
    }
    if lower == "gnumakefile" || lower.starts_with("gnumakefile.") {
        return Some("makefile");
    }
    if lower == "podfile" {
        return Some("ruby");
    }
    if matches!(
        lower,
        ".bashrc"
            | ".bash_profile"
            | ".bash_login"
            | ".bash_logout"
            | ".profile"
            | ".zshrc"
            | ".zshenv"
            | ".zprofile"
            | ".zlogin"
            | ".zlogout"
    ) {
        return Some(if lower.starts_with(".z") {
            "zsh"
        } else {
            "bash"
        });
    }
    match lower.rsplit_once('.')?.1 {
        "svg" | "xsd" | "plist" | "csproj" | "props" | "targets" => Some("xml"),
        "xhtml" => Some("html"),
        "mdown" | "mkd" => Some("markdown"),
        "mak" => Some("makefile"),
        _ => None,
    }
}

/// The highlighter the rendered Markdown is drawn with: the built-in one, named here so the
/// preview and the description use the same one and a test can ask what it does with a fence's
/// language. `rune_kit::Markdown` keeps the highlights it gets per language and code.
pub(crate) fn highlight_fence(lang: Option<&str>, code: &str) -> Vec<Highlight> {
    highlight(lang, code).to_vec()
}

/// Highlights an entire file document in one pass (preserving multi-line strings/comments)
/// and slices token ranges per 0-based line.
pub fn highlight_document(path: &str, source: &str) -> Vec<Vec<Highlight>> {
    let lines: Vec<&str> = source
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let mut per_line: Vec<Vec<Highlight>> = vec![Vec::new(); lines.len()];
    if lines.is_empty() || source.is_empty() || source.len() > MAX_HIGHLIGHT_BYTES {
        return per_line;
    }
    let Some(lang) = resolve_language(path) else {
        return per_line;
    };

    let mut joined = String::with_capacity(source.len().min(MAX_HIGHLIGHT_BYTES));
    let mut line_spans: Vec<(usize, Range<usize>)> = Vec::with_capacity(lines.len());
    for (idx, line) in lines.iter().enumerate() {
        let start = joined.len();
        if start + line.len() + 1 > MAX_HIGHLIGHT_BYTES {
            break;
        }
        joined.push_str(line);
        let end = joined.len();
        line_spans.push((idx, start..end));
        joined.push('\n');
    }
    if joined.is_empty() {
        return per_line;
    }

    let tokens = highlight(Some(lang.as_str()), &joined);
    if tokens.is_empty() {
        return per_line;
    }

    let mut li = 0usize;
    for &(ref range, paint) in tokens.iter() {
        while li < line_spans.len() && line_spans[li].1.end <= range.start {
            li += 1;
        }
        let mut cur = li;
        while cur < line_spans.len() && line_spans[cur].1.start < range.end {
            let (line_idx, ref lr) = line_spans[cur];
            let s = range.start.max(lr.start) - lr.start;
            let e = range.end.min(lr.end) - lr.start;
            let line_str = lines[line_idx];
            if s < e
                && e <= line_str.len()
                && line_str.is_char_boundary(s)
                && line_str.is_char_boundary(e)
            {
                per_line[line_idx].push((s..e, paint));
            }
            if range.end <= lr.end {
                break;
            }
            cur += 1;
        }
    }

    per_line
}

/// Syntax color palette mapped directly from the active `GuiTheme` (`glintdiff_core::theme::SyntaxPalette`).
pub fn syntax_theme(theme: &GuiTheme, kit: &Kit) -> SyntaxTheme {
    let syn = &theme.syntax;
    SyntaxTheme::from_kit(kit)
        .with(Syntax::Keyword, from_rgb(syn.keyword))
        .with(Syntax::String, from_rgb(syn.string))
        .with(Syntax::Number, from_rgb(syn.number))
        .with(Syntax::Comment, from_rgb(syn.comment))
        .with(Syntax::Type, from_rgb(syn.type_name))
        .with(Syntax::Function, from_rgb(syn.function))
        .with(Syntax::Property, from_rgb(syn.property))
        .with(Syntax::Attribute, from_rgb(syn.attribute))
        .with(Syntax::Operator, from_rgb(syn.operator))
        .with(Syntax::Regex, from_rgb(syn.regex))
        .with(Syntax::Punctuation, from_rgb(syn.punctuation))
        .with(Syntax::Variable, from_rgb(syn.variable))
        .with(Syntax::Parameter, from_rgb(syn.parameter))
        .with(Syntax::Heading, from_rgb(syn.heading))
        .with_weight(Syntax::Heading, theme.fonts.code_bold_weight)
}

/// Renders one line of code that is not a change and cannot be clicked (a line of a peek)
/// with `rune_kit::syntax` token spans and intra-line emphasis.
pub fn diff_code_el(
    line: &str,
    highlights: &[Highlight],
    inline_spans: &[InlineSpan],
    syn: &SyntaxTheme,
    base_color: Color,
    emph_bg: Color,
    font: TextStyle,
) -> El {
    code_el(
        line,
        cut_long_line(line),
        highlights,
        inline_spans,
        false,
        syn,
        base_color,
        emph_bg,
        font,
    )
}

/// One line of code as text. A line longer than `glintdiff_core::MAX_LINE_DISPLAY_CHARS` is
/// drawn up to `cut`, and a note in place of the rest says how many characters follow. When
/// they hold changes (`line_changed`: the line is an added or removed one) the note says so
/// and is drawn like changed text, so that a cut never passes a change off as unchanged.
#[allow(clippy::too_many_arguments)]
fn code_el(
    whole: &str,
    cut: Option<LineCut>,
    highlights: &[Highlight],
    inline_spans: &[InlineSpan],
    line_changed: bool,
    syn: &SyntaxTheme,
    base_color: Color,
    emph_bg: Color,
    font: TextStyle,
) -> El {
    let line = &whole[..cut.map_or(whole.len(), |cut| cut.shown_bytes)];
    let mut spans: Vec<Span> = if highlights.is_empty() {
        Vec::new()
    } else if cut.is_some() {
        let shown: Vec<Highlight> = highlights
            .iter()
            .filter(|(range, _)| range.end <= line.len())
            .cloned()
            .collect();
        syn.spans(&shown, 0)
    } else {
        syn.spans(highlights, 0)
    };

    for ispan in inline_spans {
        if ispan.emphasized
            && ispan.start < ispan.end
            && ispan.end <= line.len()
            && line.is_char_boundary(ispan.start)
            && line.is_char_boundary(ispan.end)
        {
            let mut sp = Span::new(ispan.start, ispan.end);
            sp.bg = Some(emph_bg);
            sp.bg_pad = 1.0;
            spans.push(sp);
        }
    }

    let mut shown = line.to_string();
    let mut note_at = None;
    if shown.is_empty() {
        // A selection never holds an empty text, and a blank line is still a line of a copy:
        // a space that is drawn and never copied gives it something to select.
        note_at = Some(0);
        shown.push(' ');
    }
    if let Some(cut) = cut {
        note_at = Some(shown.len());
        let hides_changes = cut.hides_changes(line_changed, inline_spans);
        shown.push(' ');
        let start = shown.len();
        shown.push_str(&cut.note(hides_changes));
        let note = Span::new(start, shown.len());
        spans.push(if hides_changes {
            Span {
                bg: Some(emph_bg),
                bg_pad: 1.0,
                ..note.color(base_color).bold()
            }
        } else {
            note.color(base_color.alpha(0.55))
        });
    }
    let end = shown.len();
    let el = if spans.is_empty() {
        text(shown).font(font).color(base_color)
    } else {
        rich(shown, spans).font(font).color(base_color)
    };
    // The code can be selected and copied; the note about the rest of a cut line, and the
    // space of a blank line, are drawn but never copied.
    let el = el.selectable(true);
    match note_at {
        Some(at) => el.uncopied(at..end),
        None => el,
    }
}

/// Renders one diff source line with syntax spans, intra-line emphasis, and interactive
/// `⌘+Click` (macOS) / `Ctrl+Click` (elsewhere) identifier links (with modifier-hover underline
/// & pointer affordance).
/// `rows_stamp` is `AppState::main_rows_stamp` of the rows the line is drawn for: a click that
/// arrives after the file in the pane was replaced does nothing. `line_changed` is whether the
/// line is an added or removed one, for the note of a line that is not drawn to its end.
#[allow(clippy::too_many_arguments)]
pub fn diff_code_el_interactive(
    line: &str,
    highlights: &[Highlight],
    inline_spans: &[InlineSpan],
    identifiers: &[LineIdentifier],
    side: DiffSide,
    line_no: Option<u32>,
    line_changed: bool,
    nav_modifier_held: bool,
    rows_stamp: u64,
    theme: &GuiTheme,
    syn: &SyntaxTheme,
    base_color: Color,
    emph_bg: Color,
    font: TextStyle,
) -> El {
    let cut = cut_long_line(line);
    let mut el = code_el(
        line,
        cut,
        highlights,
        inline_spans,
        line_changed,
        syn,
        base_color,
        emph_bg,
        font,
    );
    // The code is what a selection in the rows copies, told apart by its side.
    el = el.key(crate::copy_ui::code_key(side));
    // Only what is drawn of the line can be pressed.
    let line = &line[..cut.map_or(line.len(), |cut| cut.shown_bytes)];

    // Only attach per-identifier `Link` hit-boxes while `⌘` (macOS) / `Ctrl` is held so normal file
    // navigation and scrolling pay zero link-layout or focus-stop overhead on large diffs.
    if !nav_modifier_held || identifiers.is_empty() {
        return el;
    }
    let Some(ln) = line_no else {
        return el;
    };

    let side_tag = match side {
        DiffSide::Old => 'o',
        DiffSide::New => 'n',
    };
    let hover_paint = LinkPaint::new().color(theme.accent).underline(theme.accent);

    let mut attached = false;
    for id in identifiers {
        if id.start_byte < id.end_byte
            && id.end_byte <= line.len()
            && line.is_char_boundary(id.start_byte)
            && line.is_char_boundary(id.end_byte)
        {
            let link_id = format!("{side_tag}:{ln}:{}", id.start_byte);
            let link = Link::new(id.start_byte..id.end_byte, link_id)
                .hover(hover_paint)
                .help(format!("{NAV_CLICK} to go to `{}`", id.name));
            el = el.link(link);
            attached = true;
        }
    }

    if attached {
        el = el.link_menu(false).link_cursor(Cursor::Pointer).on_link(
            move |s: &mut AppState, id: &str, tx| {
                if let Some((clicked_side, clicked_line, col_byte)) = parse_ident_link_id(id)
                    && s.main_rows_are(rows_stamp)
                {
                    s.active_diff_cursor = Some((clicked_side, clicked_line, Some(col_byte)));
                    let mods = tx.mods();
                    if mods.primary() || s.nav_modifier_held {
                        s.trigger_code_nav(
                            clicked_line,
                            Some(col_byte),
                            clicked_side,
                            false,
                            Some(tx),
                        );
                    }
                }
            },
        );
    }

    el
}

/// The click that goes to a definition, as the help of an identifier names it: on macOS a
/// Control-click is a secondary click, so only `⌘` goes there.
pub const NAV_CLICK: &str = if cfg!(target_os = "macos") {
    "⌘+Click"
} else {
    "Ctrl+Click"
};

fn parse_ident_link_id(id: &str) -> Option<(DiffSide, u32, usize)> {
    let mut parts = id.split(':');
    let side = match parts.next()? {
        "o" => DiffSide::Old,
        "n" => DiffSide::New,
        _ => return None,
    };
    let line: u32 = parts.next()?.parse().ok()?;
    let col: usize = parts.next()?.parse().ok()?;
    Some((side, line, col))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_the_names_rune_kit_does_not_list() {
        for (path, expected) in [
            ("src/config.yaml", "yaml"),
            ("src/config.YAML", "yaml"),
            ("src/config.YML", "yml"),
            ("docs/page.HTML", "html"),
            ("docs/page.xhtml", "html"),
            ("docs/guide.mdown", "markdown"),
            ("docs/guide.mkd", "markdown"),
            ("data/response.JSON", "json"),
            ("db/seed.SQL", "sql"),
            ("Dockerfile", "dockerfile"),
            ("Dockerfile.dev", "dockerfile"),
            ("deploy/app.dockerfile", "dockerfile"),
            ("deploy/Containerfile", "dockerfile"),
            ("deploy/Containerfile.debug", "dockerfile"),
            ("GNUmakefile", "makefile"),
            ("build/rules.mk", "makefile"),
            ("build/rules.mak", "makefile"),
            ("logo.svg", "xml"),
            ("assets/LOGO.SVG", "xml"),
            ("App.csproj", "xml"),
            (".bashrc", "bash"),
            ("src/.bash_profile", "bash"),
            (".zshrc", "zsh"),
            ("home/.zprofile", "zsh"),
            ("ios/Podfile", "ruby"),
        ] {
            assert_eq!(
                resolve_language(path).as_deref(),
                Some(expected),
                "{path} should be {expected}"
            );
        }
    }

    #[test]
    fn leaves_unknown_and_text_files_plain() {
        for path in ["notes.txt", "LICENSE", "Makefile.in", "a.unknownext"] {
            assert_eq!(resolve_language(path), None, "{path}");
        }
    }

    #[test]
    fn highlights_yaml_html_and_svg_sources() {
        for (path, source) in [
            ("config.yaml", "name: glintdiff\nenabled: true\n# note\n"),
            (
                "page.html",
                "<html><body class=\"main\"><!-- note -->Hi</body></html>\n",
            ),
            ("logo.svg", "<svg viewBox=\"0 0 1 1\"><!-- note --></svg>\n"),
            (
                "App.csproj",
                "<Project Sdk=\"Microsoft.NET.Sdk\"></Project>\n",
            ),
            (
                "Dockerfile.dev",
                "FROM rust:1.80 AS build\nRUN cargo build\n",
            ),
        ] {
            let highlighted = highlight_document(path, source);
            assert!(
                highlighted.iter().any(|line| !line.is_empty()),
                "{path} drew no highlight"
            );
        }
    }
}
