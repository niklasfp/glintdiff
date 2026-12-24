//! Diff & navigation, and Editor.

use std::path::Path;

use glintdiff_core::config::{
    AppConfig, MAX_CONTEXT_LINES, MAX_SIDE_BY_SIDE_MIN_COLS, MIN_CONTEXT_LINES,
    MIN_SIDE_BY_SIDE_MIN_COLS,
};
use glintdiff_core::preview::{PreviewClass, PreviewMode};
use glintdiff_core::settings_changes::SettingId;
use rune::{El, text};

use super::page::{Cx, Group, Line, Row, slider, switch_row, text_field};

const EDITOR_WORDS: &str =
    "editor handoff command template visual vi vim nvim code cursor zed {path} {line} open in";

pub(super) fn groups<'a>(_: &Cx<'a>) -> Vec<Group<'a>> {
    vec![
        Group::new(
            "Diff",
            vec![
                Row::setting(
                    SettingId::ContextLines,
                    "Context lines",
                    "diff navigation default context lines hunk unchanged",
                    context_lines,
                ),
                switch_row(
                    SettingId::IgnoreWhitespace,
                    "settings-diff-ws",
                    "Hide whitespace",
                    "A line that only moved in or out is no change.",
                    "diff navigation default whitespace ignore indentation -w",
                    |c| c.diff.ignore_whitespace,
                    |c, on| c.diff.ignore_whitespace = on,
                ),
                switch_row(
                    SettingId::SoftWrap,
                    "settings-diff-wrap",
                    "Wrap long lines",
                    "A line that is too long goes on below instead of out of sight.",
                    "diff navigation default soft wrap lines",
                    |c| c.diff.soft_wrap,
                    |c, on| c.diff.soft_wrap = on,
                ),
                Row::setting(
                    SettingId::SideBySideMinCols,
                    "Side by side from",
                    "diff navigation side by side from split min columns threshold unified terminal",
                    side_by_side,
                ),
                switch_row(
                    SettingId::OverviewRail,
                    "settings-diff-overview-rail",
                    "Overview rail",
                    "Changes, comments, review threads and matches of a search on a rail beside \
                     the file.",
                    "diff navigation minimap scrollbar hunks find",
                    |c| c.diff.overview_rail,
                    |c, on| c.diff.overview_rail = on,
                ),
            ],
        ),
        Group::new(
            "Open as a preview",
            vec![
                preview_row(
                    PreviewClass::Image,
                    "settings-preview-image",
                    "Images",
                    "PNG, JPEG, GIF, WebP, BMP and ICO files as pictures.",
                    "png jpeg gif webp bmp ico rendered picture",
                    |c| shows(c, PreviewClass::Image),
                    |c, on| set_preview(c, PreviewClass::Image, on),
                ),
                preview_row(
                    PreviewClass::Svg,
                    "settings-preview-svg",
                    "SVG",
                    "Drawn instead of as source.",
                    "vector rendered picture",
                    |c| shows(c, PreviewClass::Svg),
                    |c, on| set_preview(c, PreviewClass::Svg, on),
                ),
                preview_row(
                    PreviewClass::Markdown,
                    "settings-preview-markdown",
                    "Markdown",
                    "Rendered instead of as source. A diff always opens as text.",
                    "rendered readme docs",
                    |c| shows(c, PreviewClass::Markdown),
                    |c, on| set_preview(c, PreviewClass::Markdown, on),
                ),
                preview_row(
                    PreviewClass::Html,
                    "settings-preview-html",
                    "HTML",
                    "As a document that fetches and runs nothing. A diff always opens as text.",
                    "htm inert rendered document",
                    |c| shows(c, PreviewClass::Html),
                    |c, on| set_preview(c, PreviewClass::Html, on),
                ),
                preview_row(
                    PreviewClass::Table,
                    "settings-preview-table",
                    "CSV and TSV",
                    "As a table. A diff always opens as text.",
                    "spreadsheet delimited",
                    |c| shows(c, PreviewClass::Table),
                    |c, on| set_preview(c, PreviewClass::Table, on),
                ),
            ],
        ),
    ]
}

fn preview_row<'a>(
    class: PreviewClass,
    key: &'static str,
    title: &'static str,
    about: &'static str,
    words: &str,
    on: fn(&AppConfig) -> bool,
    set: fn(&mut AppConfig, bool),
) -> Row<'a> {
    let words = format!("diff navigation preview {words}");
    switch_row(
        SettingId::Preview(class),
        key,
        title,
        about,
        &words,
        on,
        set,
    )
}

fn shows(config: &AppConfig, class: PreviewClass) -> bool {
    config.diff.preview.mode(class) == PreviewMode::Preview
}

fn set_preview(config: &mut AppConfig, class: PreviewClass, on: bool) {
    if shows(config, class) != on {
        let other = config.diff.preview.mode(class).toggle();
        config.diff.preview.set_mode(class, other);
    }
}

fn context_lines(cx: &Cx<'_>) -> El {
    let lines = cx.config().diff.context_lines;
    let (control, width) = slider(
        cx,
        SettingId::ContextLines,
        "settings-context-slider",
        "Context lines",
        lines as f32,
        MIN_CONTEXT_LINES as f32..=MAX_CONTEXT_LINES as f32,
        1.0,
        format!("{lines} lines"),
        |c, value| {
            c.diff.context_lines =
                (value.round() as usize).clamp(MIN_CONTEXT_LINES, MAX_CONTEXT_LINES);
        },
    );
    Line::new("settings-context-lines", "Context lines")
        .about("Unchanged lines around each change.")
        .of(SettingId::ContextLines)
        .control(control, width)
        .draw(cx)
}

fn side_by_side(cx: &Cx<'_>) -> El {
    let columns = cx.config().diff.side_by_side_min_cols;
    let (control, width) = slider(
        cx,
        SettingId::SideBySideMinCols,
        "settings-sbs-slider",
        "Side by side from",
        f32::from(columns),
        f32::from(MIN_SIDE_BY_SIDE_MIN_COLS)..=f32::from(MAX_SIDE_BY_SIDE_MIN_COLS),
        10.0,
        format!("{columns} cols"),
        |c, value| {
            c.diff.side_by_side_min_cols =
                (value.round() as u16).clamp(MIN_SIDE_BY_SIDE_MIN_COLS, MAX_SIDE_BY_SIDE_MIN_COLS);
        },
    );
    Line::new("settings-sbs-cols", "Side by side from")
        .about(
            "How wide a terminal has to be for two columns in the terminal app, which reads this \
             when it starts.",
        )
        .of(SettingId::SideBySideMinCols)
        .control(control, width)
        .draw(cx)
}

// ----- Editor --------------------------------------------------------------------------------

pub(super) fn editor_groups<'a>(_: &Cx<'a>) -> Vec<Group<'a>> {
    vec![Group::new(
        "",
        vec![Row::setting(
            SettingId::EditorCommand,
            "Command",
            EDITOR_WORDS,
            editor_command,
        )],
    )]
}

/// The command, and what it comes to for one line of one file.
fn editor_command(cx: &Cx<'_>) -> El {
    let id = SettingId::EditorCommand;
    let mut typed = cx.config().clone();
    if let Some(field) = cx.s.settings.texts.get(&id) {
        let command = field.edit.text.trim();
        typed.editor.command = (!command.is_empty()).then(|| command.to_string());
    }
    let (command, args) = typed.gui_editor_command(Path::new("src/main.rs"), 42);
    let runs = std::iter::once(command)
        .chain(args)
        .collect::<Vec<_>>()
        .join(" ");
    Line::new("settings-editor-command", "Command")
        .about(
            "{path} and {line} are filled in. Empty uses $VISUAL, then $EDITOR, then an editor it \
             finds.",
        )
        .of(id)
        .under(text_field(
            cx,
            id,
            "settings-editor-command",
            "Editor command",
            "code --goto {path}:{line}",
            None,
        ))
        .under(
            text(format!("Runs: {runs}"))
                .key("settings-editor-runs")
                .w_full()
                .wrap_anywhere()
                .font(cx.theme.mono_small(cx.kit))
                .color(cx.theme.ink_secondary),
        )
        .draw(cx)
}
