//! The front matter of a previewed Markdown file, drawn as a card above the document.
//!
//! What the card shows is decided in `glintdiff_core::front_matter`: the keys and values it
//! read, and the text of what it did not, so the TUI shows the same. A value is text: nothing
//! in it is rendered as Markdown, and the one thing in it that can be pressed is a web
//! address written out, which opens in the browser like every other link.

use std::ops::Range;

use glintdiff_core::front_matter::{
    Field, FieldValue, FrontMatter, Property, PropertyValue, list_item, value_urls,
};
use rune::{El, Link, Span, TextStyle, Tx, col, row, text};
use rune_kit::{Kit, Markdown, MarkdownStyle};

use crate::AppState;
use crate::theme::GuiTheme;

/// Key of the block above the rendered document.
pub const CARD_KEY: &str = "preview-front-matter";
/// Key of the caption over a block that is shown as written.
pub const CAPTION_KEY: &str = "preview-front-matter-caption";

/// Most characters of a key the key column is sized for; a longer key wraps inside it.
const MAX_KEY_CHARS: usize = 24;

/// Points a nested key is indented by.
const NESTED_INDENT: f32 = 16.0;

/// Front matter prepared for drawing. Made once when a file's preview loads, so a frame
/// only builds elements from it: it does not look for links, join lists or build code blocks.
pub struct FrontMatterCard {
    front_matter: FrontMatter,
    content: Content,
}

enum Content {
    /// The block was not read into rows: all of it, as a fenced code block.
    Written(String),
    Rows(Vec<Row>),
}

/// One row of the card.
struct Row {
    /// Key of the row's element.
    id: String,
    kind: RowKind,
}

enum RowKind {
    /// A key and, beside it, its value.
    Pair {
        key: String,
        value: Option<ValueText>,
        /// Characters the key column of this row's group is sized for.
        key_chars: usize,
        nested: bool,
        /// The first key of a list entry, which has a dash before it as it has in the file.
        dash: bool,
    },
    /// A list entry without keys: its dash alone.
    EmptyEntry,
    /// A value that was not read, as a fenced code block.
    Written(String),
}

/// A scalar, or a list in one line, and where the web addresses written out in it are.
struct ValueText {
    text: String,
    urls: Vec<Range<usize>>,
}

impl ValueText {
    fn new(text: String) -> Self {
        let urls = value_urls(&text);
        Self { text, urls }
    }

    fn of_field(value: &FieldValue) -> Self {
        match value {
            FieldValue::Text(text) => Self::new(text.clone()),
            FieldValue::List(items) => Self::list(items),
        }
    }

    /// A list of scalars as one comma-separated line.
    fn list(items: &[String]) -> Self {
        let line: Vec<_> = items.iter().map(|item| list_item(item)).collect();
        Self::new(line.join(", "))
    }
}

impl FrontMatterCard {
    pub fn new(front_matter: FrontMatter) -> Self {
        let language = front_matter.format.fence();
        let content = if front_matter.properties.is_empty() {
            Content::Written(fenced(language, &front_matter.raw))
        } else {
            let key_chars = key_chars(front_matter.properties.iter().map(|p| p.key.as_str()));
            let mut rows = Vec::new();
            for (index, property) in front_matter.properties.iter().enumerate() {
                property_rows(index, property, key_chars, language, &mut rows);
            }
            Content::Rows(rows)
        };
        Self {
            front_matter,
            content,
        }
    }

    pub fn front_matter(&self) -> &FrontMatter {
        &self.front_matter
    }
}

/// Characters a key column is sized for: those of the longest of `keys`, up to
/// [`MAX_KEY_CHARS`]. A longer key wraps inside the column.
fn key_chars<'k>(keys: impl Iterator<Item = &'k str>) -> usize {
    keys.map(|key| key.chars().count())
        .max()
        .unwrap_or(0)
        .clamp(1, MAX_KEY_CHARS)
}

/// The rows of one top-level key: its own, then one for each key nested under it.
fn property_rows(
    index: usize,
    property: &Property,
    key_chars_top: usize,
    language: &str,
    rows: &mut Vec<Row>,
) {
    let id = format!("front-matter-{index}");
    let head = |value: Option<ValueText>| Row {
        id: id.clone(),
        kind: RowKind::Pair {
            key: property.key.clone(),
            value,
            key_chars: key_chars_top,
            nested: false,
            dash: false,
        },
    };
    let field_row = |id: String, field: &Field, key_chars: usize, dash: bool| Row {
        id,
        kind: RowKind::Pair {
            key: field.key.clone(),
            value: Some(ValueText::of_field(&field.value)),
            key_chars,
            nested: true,
            dash,
        },
    };
    match &property.value {
        PropertyValue::Text(text) => rows.push(head(Some(ValueText::new(text.clone())))),
        PropertyValue::List(items) => rows.push(head(Some(ValueText::list(items)))),
        PropertyValue::Map(fields) => {
            rows.push(head(None));
            let width = key_chars(fields.iter().map(|f| f.key.as_str()));
            for (n, field) in fields.iter().enumerate() {
                rows.push(field_row(format!("{id}-{n}"), field, width, false));
            }
        }
        PropertyValue::Records(records) => {
            rows.push(head(None));
            let width = key_chars(records.iter().flatten().map(|f| f.key.as_str()));
            for (r, record) in records.iter().enumerate() {
                if record.is_empty() {
                    rows.push(Row {
                        id: format!("{id}-{r}"),
                        kind: RowKind::EmptyEntry,
                    });
                }
                for (n, field) in record.iter().enumerate() {
                    rows.push(field_row(format!("{id}-{r}-{n}"), field, width, n == 0));
                }
            }
        }
        PropertyValue::Raw(raw) => {
            rows.push(head(None));
            rows.push(Row {
                id: format!("{id}-raw"),
                kind: RowKind::Written(fenced(language, raw)),
            });
        }
    }
}

/// `code` as a fenced block of `language`. The fence is longer than any run of backticks in
/// the code, so nothing in it can close the block.
fn fenced(language: &str, code: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for byte in code.bytes() {
        run = if byte == b'`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{language}\n{code}\n{fence}\n")
}

/// A fenced block drawn as the highlighted code it is. It is shown as written: nothing in it
/// becomes a link.
fn written(fenced: &str, kit: &Kit, style: MarkdownStyle) -> El {
    Markdown::new(fenced)
        .style(style)
        .selectable(true)
        .autolink(false)
        .build(kit)
        // Selected with the document under it, in the preview's selection.
        .selection_group(false)
}

/// The block above the document: a card of key and value rows, or the text of the block in a
/// highlighted code block, captioned with its format, when it was not read into rows.
/// `style` is the style of the document under it.
pub fn render(card: &FrontMatterCard, theme: &GuiTheme, kit: &Kit, style: MarkdownStyle) -> El {
    let block = col().key(CARD_KEY).w_full().min_w(0.0).mb(18.0);
    let rows = match &card.content {
        Content::Written(fenced) => {
            let caption = format!("Front matter · {}", card.front_matter.format.label());
            return block
                .gap(6.0)
                .child(
                    text(caption)
                        .key(CAPTION_KEY)
                        .font(theme.small(kit))
                        .color(theme.muted),
                )
                .child(written(fenced, kit, style));
        }
        Content::Rows(rows) => rows,
    };

    let look = Look::new(theme, kit);
    let mut card = block
        .px(14.0)
        .py(10.0)
        .gap(5.0)
        .radius(6.0)
        .fill(theme.panel)
        .border(1.0, theme.border_subtle);
    for row in rows {
        let el = match &row.kind {
            RowKind::Pair {
                key,
                value,
                key_chars,
                nested,
                dash,
            } => look.pair(key, value.as_ref(), *key_chars, *nested, *dash),
            RowKind::EmptyEntry => look.pair("", None, 1, true, true),
            RowKind::Written(fenced) => col().w_full().min_w(0.0).pl(NESTED_INDENT).child(written(
                fenced,
                kit,
                style.clone(),
            )),
        };
        card = card.child(el.key(row.id.clone()));
    }
    card
}

/// The fonts and colours of the card: smaller than the document under it.
struct Look<'a> {
    theme: &'a GuiTheme,
    key: TextStyle,
    value: TextStyle,
}

impl<'a> Look<'a> {
    fn new(theme: &'a GuiTheme, kit: &Kit) -> Self {
        let value = theme.small(kit);
        let code = theme.mono_small(kit);
        // One line height for key and value, so their first lines sit on one row.
        let line_height = value.line_height.max(code.line_height);
        Self {
            theme,
            key: TextStyle {
                line_height,
                ..code
            },
            value: TextStyle {
                line_height,
                ..value
            },
        }
    }

    /// The width of a key column for keys of `chars` characters. Keys are set in the code
    /// font, whose characters are one width.
    fn key_width(&self, chars: usize) -> f32 {
        (chars as f32 * self.key.size * 0.62).ceil() + 2.0
    }

    fn key(&self, key: &str) -> El {
        text(key)
            .wrap_anywhere()
            .selectable(true)
            .font(self.key)
            .color(self.theme.muted)
    }

    /// A value as text in which the web addresses written out are links.
    fn value(&self, value: &ValueText) -> El {
        let theme = self.theme;
        let mut el = text(value.text.as_str())
            .spans(
                value
                    .urls
                    .iter()
                    .map(|url| Span {
                        underline: Some(theme.accent),
                        ..Span::new(url.start, url.end).color(theme.accent)
                    })
                    .collect::<Vec<_>>(),
            )
            .wrap_anywhere()
            .selectable(true)
            .font(self.value)
            .color(theme.ink);
        if value.urls.is_empty() {
            return el;
        }
        for url in &value.urls {
            let address = &value.text[url.clone()];
            el = el.link(Link::new(url.clone(), address).href(address));
        }
        el.on_link(|st: &mut AppState, url: &str, tx: &mut Tx| st.open_link(url, tx))
    }

    /// A key and its value side by side. A nested pair is indented, with room before its key
    /// for the dash of a list entry.
    fn pair(
        &self,
        key: &str,
        value: Option<&ValueText>,
        key_chars: usize,
        nested: bool,
        dash: bool,
    ) -> El {
        let mut pair = row().w_full().gap(8.0);
        if nested {
            let dash = text(if dash { "-" } else { "" })
                .font(self.key)
                .color(self.theme.muted);
            pair = pair.pl(NESTED_INDENT).child(col().w(8.0).child(dash));
        }
        // The key column ends in the space that sets the value apart from it.
        let key_column = self.key_width(key_chars) + 6.0;
        pair = pair.child(col().w(key_column).child(self.key(key)));
        match value {
            Some(value) => pair.child(col().grow(1.0).min_w(0.0).child(self.value(value))),
            None => pair,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fenced;

    #[test]
    fn a_fence_is_longer_than_any_run_of_backticks_in_the_code() {
        assert_eq!(fenced("yaml", "a: 1"), "```yaml\na: 1\n```\n");
        assert_eq!(
            fenced("toml", "a = '''\n```\n````'''"),
            "`````toml\na = '''\n```\n````'''\n`````\n"
        );
    }
}
