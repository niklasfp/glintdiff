//! Front matter: the metadata block a Markdown file can open with, YAML between `---` lines
//! or TOML between `+++` lines.
//!
//! [`split_front_matter`] finds the block at the very start of a file and reads it into
//! [`Property`] rows both frontends show above the rendered document. Only a file is looked
//! at this way ([`crate::markdown::parse_markdown_file`]); Markdown from anywhere else, a pull
//! request description for one, never is.
//!
//! The block is untrusted file content and is only ever shown as text. YAML is read by a
//! deliberately small reader, not a YAML parser: it knows keys with scalar values, block
//! scalars, lists of scalars and one level of nesting, and shows everything else as it is
//! written rather than guess at it. A key whose value it does not read keeps that value as
//! raw text ([`PropertyValue::Raw`]); a block it does not read at all has no properties, and
//! [`FrontMatter::raw`] is then what there is to show. Anchors, aliases and tags are never
//! resolved. TOML is read by the `toml` crate. Reading is one pass over a block of at most
//! [`MAX_FRONT_MATTER_BYTES`]; nothing is fetched, opened or executed.

use std::ops::Range;

use toml::de::{DeTable, DeValue};

use crate::ast::{SyntaxSpan, SyntaxTokenKind};

/// Largest block that is read into properties. A larger one is shown as written.
pub const MAX_FRONT_MATTER_BYTES: usize = 64 * 1024;

/// Most rows (keys, and the keys nested under them) a block is shown as. One with more is
/// shown as written: a frontend builds every row of the block.
pub const MAX_FRONT_MATTER_ROWS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrontMatterFormat {
    Yaml,
    Toml,
}

impl FrontMatterFormat {
    /// The format as a code fence names it.
    pub fn fence(self) -> &'static str {
        match self {
            Self::Yaml => "yaml",
            Self::Toml => "toml",
        }
    }

    /// The format's name in a sentence.
    pub fn label(self) -> &'static str {
        match self {
            Self::Yaml => "YAML",
            Self::Toml => "TOML",
        }
    }
}

/// The metadata block at the start of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrontMatter {
    pub format: FrontMatterFormat,
    /// The text between the delimiter lines as it is written, with `\n` line ends.
    pub raw: String,
    /// Lines of the file the block takes, both delimiter lines included. The first line of
    /// `raw` is line 2 of the file ([`Self::raw_line`]).
    pub line_count: u32,
    /// The byte offset in the file at which the document under the block starts.
    pub body_start: usize,
    /// The top-level keys in the order they are written. Empty when the block was not read as
    /// keys and values: `raw` is then all there is to show.
    pub properties: Vec<Property>,
}

impl FrontMatter {
    /// The 1-based line of the file that line `index` of [`Self::raw`] (counted from 0) is
    /// on. Never past the closing line, also for a block whose lines are not the file's.
    pub fn raw_line(&self, index: usize) -> u32 {
        u32::try_from(index)
            .unwrap_or(u32::MAX)
            .saturating_add(2)
            .min(self.line_count)
    }
}

/// One top-level key of the block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Property {
    pub key: String,
    /// The 1-based line of the file the key is on.
    pub line: u32,
    pub value: PropertyValue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PropertyValue {
    /// A scalar, as text: a string without its quotes, a number, date or boolean as written.
    /// A block scalar keeps its line breaks as `\n`.
    Text(String),
    /// A list of scalars.
    List(Vec<String>),
    /// A nested map.
    Map(Vec<Field>),
    /// A list of maps.
    Records(Vec<Vec<Field>>),
    /// A value that is nested deeper, or written in a way that is not read: its source text.
    Raw(String),
}

/// A key nested one level under a [`Property`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub key: String,
    pub value: FieldValue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldValue {
    Text(String),
    List(Vec<String>),
}

/// The front matter `source` opens with.
///
/// A block starts on the first line, which is exactly `---` or `+++`, and ends at the next
/// line that is the same (`...` also ends a YAML block). As in `pulldown-cmark`'s metadata
/// blocks, the line after the opening one is neither blank nor the closing one, so a document
/// that starts with a horizontal rule is left to Markdown. A block that is never closed is
/// not front matter.
pub fn split_front_matter(source: &str) -> Option<FrontMatter> {
    let start = if source.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    let text = &source[start..];
    let (opener, raw_start) = next_line(text, 0);
    let format = match opener.trim_end_matches([' ', '\t']) {
        "---" => FrontMatterFormat::Yaml,
        "+++" => FrontMatterFormat::Toml,
        _ => return None,
    };

    let mut at = raw_start;
    let mut line_count: u32 = 1;
    while at < text.len() {
        let (line, next) = next_line(text, at);
        line_count = line_count.saturating_add(1);
        let line = line.trim_end_matches([' ', '\t']);
        let closes = match format {
            FrontMatterFormat::Yaml => line == "---" || line == "...",
            FrontMatterFormat::Toml => line == "+++",
        };
        if line_count == 2 && (closes || line.is_empty()) {
            return None;
        }
        if closes {
            let raw = text[raw_start..at].replace("\r\n", "\n");
            let raw = raw.strip_suffix('\n').unwrap_or(&raw);
            // A carriage return on its own is a line break to YAML and TOML but not to the
            // lines of the file counted here. Such a block is shown as written, each of its
            // lines apart, instead of read with two of them run together.
            let lone_cr = raw.contains('\r');
            let raw = raw.replace('\r', "\n");
            let properties = if lone_cr {
                Vec::new()
            } else {
                read_properties(format, &raw)
            };
            return Some(FrontMatter {
                format,
                raw,
                line_count,
                body_start: start + next,
                properties,
            });
        }
        at = next;
    }
    None
}

/// The line starting at `at`, without its line end, and the offset of the line after it.
fn next_line(text: &str, at: usize) -> (&str, usize) {
    let (line, next) = match text[at..].find('\n') {
        Some(len) => (&text[at..at + len], at + len + 1),
        None => (&text[at..], text.len()),
    };
    (line.strip_suffix('\r').unwrap_or(line), next)
}

fn read_properties(format: FrontMatterFormat, raw: &str) -> Vec<Property> {
    if raw.len() > MAX_FRONT_MATTER_BYTES {
        return Vec::new();
    }
    let properties = match format {
        FrontMatterFormat::Yaml => read_yaml(raw),
        FrontMatterFormat::Toml => read_toml(raw),
    };
    properties
        .filter(|properties| row_count(properties) <= MAX_FRONT_MATTER_ROWS)
        .unwrap_or_default()
}

fn row_count(properties: &[Property]) -> usize {
    properties
        .iter()
        .map(|property| {
            1 + match &property.value {
                PropertyValue::Map(fields) => fields.len(),
                PropertyValue::Records(records) => records.iter().map(Vec::len).sum(),
                PropertyValue::Text(_) | PropertyValue::List(_) | PropertyValue::Raw(_) => 0,
            }
        })
        .sum()
}

/// An entry of a list as it is shown in a comma-separated line: in quotes when it is empty
/// or holds a comma itself, so that it cannot be taken for no entry or for two.
pub fn list_item(item: &str) -> std::borrow::Cow<'_, str> {
    if item.is_empty() || item.contains(',') {
        format!("\"{item}\"").into()
    } else {
        item.into()
    }
}

/// The byte ranges of the http(s) URLs written out in a value.
pub fn value_urls(text: &str) -> Vec<Range<usize>> {
    crate::references::urls_in_text(text)
}

/// `text` without control characters, which no value is shown with. Line breaks and tabs stay.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

// ---------------------------------------------------------------------------------------------
// YAML
// ---------------------------------------------------------------------------------------------

/// One line of a YAML block.
struct Line<'a> {
    /// Leading spaces.
    indent: usize,
    /// The line without its indentation and trailing whitespace.
    text: &'a str,
    full: &'a str,
}

impl<'a> Line<'a> {
    fn new(full: &'a str) -> Self {
        let indent = full.len() - full.trim_start_matches(' ').len();
        Self {
            indent,
            text: full[indent..].trim_end(),
            full,
        }
    }

    fn is_blank(&self) -> bool {
        self.text.is_empty()
    }

    fn is_comment(&self) -> bool {
        self.text.starts_with('#')
    }

    /// Neither blank nor a comment.
    fn is_content(&self) -> bool {
        !self.is_blank() && !self.is_comment()
    }

    /// An entry of a block sequence.
    fn is_item(&self) -> bool {
        self.text == "-" || self.text.starts_with("- ")
    }

    /// Indented with a tab, which YAML does not allow where structure is read.
    fn is_tabbed(&self) -> bool {
        self.text.starts_with('\t')
    }
}

/// A value as the reader understands it.
enum Value {
    Text(String),
    List(Vec<String>),
    Map(Vec<Field>),
    Records(Vec<Vec<Field>>),
}

/// The top-level keys of a YAML block, or `None` when its top level is not a plain mapping.
fn read_yaml(raw: &str) -> Option<Vec<Property>> {
    let lines: Vec<Line<'_>> = raw.split('\n').map(Line::new).collect();
    let mut properties = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = &lines[i];
        if !line.is_content() {
            i += 1;
            continue;
        }
        if line.indent > 0 || line.is_tabbed() {
            return None;
        }
        let (key, rest) = split_key(line.text)?;
        let absent = value_is_absent(rest);
        let mut end = i + 1;
        while end < lines.len() {
            let next = &lines[end];
            // A list may sit at the indentation of the key it belongs to.
            if next.is_blank() || next.indent > 0 || (absent && next.is_item()) {
                end += 1;
            } else {
                break;
            }
        }
        let block = &lines[i + 1..end];
        let value = match read_value(rest, block, 0, true) {
            Some(Value::Text(text)) => PropertyValue::Text(text),
            Some(Value::List(items)) => PropertyValue::List(items),
            Some(Value::Map(fields)) => PropertyValue::Map(fields),
            Some(Value::Records(records)) => PropertyValue::Records(records),
            None => PropertyValue::Raw(source_of(rest, block)),
        };
        properties.push(Property {
            key,
            // The block starts on the second line of the file.
            line: (i as u32).saturating_add(2),
            value,
        });
        i = end;
    }
    Some(properties)
}

/// A value as it is written: what follows the key on its line, then its other lines without
/// the indentation they share.
fn source_of(rest: &str, block: &[Line<'_>]) -> String {
    let last = block
        .iter()
        .rposition(|l| !l.is_blank())
        .map_or(0, |i| i + 1);
    let block = &block[..last];
    let shared = block
        .iter()
        .filter(|l| !l.is_blank())
        .map(|l| l.indent)
        .min()
        .unwrap_or(0);
    let mut out = rest.trim().to_string();
    let mut started = !out.is_empty();
    for line in block {
        if !started && line.is_blank() {
            continue;
        }
        if started {
            out.push('\n');
        }
        started = true;
        if !line.is_blank() {
            out.push_str(line.full[shared..].trim_end());
        }
    }
    clean(&out)
}

/// Whether nothing but a comment follows a key on its line.
fn value_is_absent(rest: &str) -> bool {
    let rest = rest.trim_start();
    rest.is_empty() || rest.starts_with('#')
}

/// Splits `key: rest`. `None` when the line is not a key this reader takes.
fn split_key(text: &str) -> Option<(String, &str)> {
    if text.starts_with(['"', '\'']) {
        let (key, after) = quoted(text)?;
        let rest = after.trim_start().strip_prefix(':')?;
        return (rest.is_empty() || rest.starts_with([' ', '\t'])).then_some((key, rest));
    }
    if starts_with_indicator(text) {
        return None;
    }
    // The first colon that a space or the end of the line follows.
    let mut from = 0;
    let colon = loop {
        let at = from + text[from..].find(':')?;
        let after = &text[at + 1..];
        if after.is_empty() || after.starts_with([' ', '\t']) {
            break at;
        }
        from = at + 1;
    };
    let key = text[..colon].trim_end();
    if key.is_empty() || comment_start(key).is_some() {
        return None;
    }
    Some((clean(key), &text[colon + 1..]))
}

/// Whether `text` starts with a character that gives it a meaning other than a plain scalar:
/// a collection, an anchor, an alias, a tag, a block scalar, a directive.
fn starts_with_indicator(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        Some(
            '[' | ']' | '{' | '}' | ',' | '#' | '&' | '*' | '!' | '|' | '>' | '%' | '@' | '`' | '"'
            | '\'',
        ) => true,
        Some('-' | '?' | ':') => matches!(chars.next(), None | Some(' ' | '\t')),
        _ => false,
    }
}

/// Where a comment starts in `text`: a `#` at its start or after whitespace.
fn comment_start(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    text.match_indices('#')
        .map(|(at, _)| at)
        .find(|&at| at == 0 || matches!(bytes[at - 1], b' ' | b'\t'))
}

fn without_comment(text: &str) -> &str {
    match comment_start(text) {
        Some(at) => &text[..at],
        None => text,
    }
    .trim()
}

/// Whether only whitespace or a comment follows a value on its line.
fn only_comment_follows(after: &str) -> bool {
    let trimmed = after.trim_start();
    trimmed.is_empty() || (trimmed.len() < after.len() && trimmed.starts_with('#'))
}

/// Whether a line of text would be a mapping to a YAML parser (`a: b`). A line a scalar
/// goes on over, or an entry of a flow list, that looks like one is left as written.
fn looks_like_mapping(text: &str) -> bool {
    text.contains(": ") || text.contains(":\t") || text.ends_with(':')
}

/// Reads the value of a key: `rest` follows the key on its line and `block` holds the lines
/// that belong to it. `nest` allows a map or a list of maps; one level below, it does not.
fn read_value(rest: &str, block: &[Line<'_>], parent_indent: usize, nest: bool) -> Option<Value> {
    let rest = rest.trim();
    let has_block = block.iter().any(Line::is_content);
    match rest.chars().next() {
        None | Some('#') => read_block(block, parent_indent, nest),
        Some('|' | '>') => block_scalar(rest, block, parent_indent).map(Value::Text),
        Some('"' | '\'') => {
            let (text, after) = quoted(rest)?;
            (only_comment_follows(after) && !has_block).then_some(Value::Text(text))
        }
        Some('[') => {
            if has_block {
                return None;
            }
            flow_list(rest).map(Value::List)
        }
        Some(_) => plain_scalar(rest, block).map(Value::Text),
    }
}

/// A value that starts on the line after its key.
fn read_block(block: &[Line<'_>], parent_indent: usize, nest: bool) -> Option<Value> {
    let Some(first) = block.iter().position(Line::is_content) else {
        return Some(Value::Text(String::new()));
    };
    let line = &block[first];
    if line.is_tabbed() {
        return None;
    }
    if line.is_item() {
        return sequence(block, nest);
    }
    if split_key(line.text).is_some() {
        if !nest {
            return None;
        }
        return fields(block, line.indent, None).map(Value::Map);
    }
    // A scalar on the lines below its key.
    match read_value(line.text, &block[first + 1..], parent_indent, false)? {
        Value::Text(text) => Some(Value::Text(text)),
        Value::List(items) => Some(Value::List(items)),
        Value::Map(_) | Value::Records(_) => None,
    }
}

/// A plain scalar and the lines it goes on over: a line break folds into a space and a blank
/// line into a line break, as YAML folds them.
fn plain_scalar(first: &str, block: &[Line<'_>]) -> Option<String> {
    let text = without_comment(first);
    // The rest of the key's line is its value, also where a YAML parser would stop at a
    // second `: ` (`description: Use when: ...`), which no parser reads as anything else.
    if text.is_empty() || starts_with_indicator(text) {
        return None;
    }
    let mut out = text.to_string();
    // A comment ends the scalar: nothing of it may follow.
    let mut ended = comment_start(first).is_some();
    let mut blanks = 0;
    for line in block {
        if line.is_blank() {
            blanks += 1;
            continue;
        }
        if line.is_comment() {
            ended = true;
            continue;
        }
        if ended || line.is_tabbed() {
            return None;
        }
        let part = without_comment(line.text);
        ended = comment_start(line.text).is_some();
        if looks_like_mapping(part) {
            return None;
        }
        if blanks > 0 {
            out.extend(std::iter::repeat_n('\n', blanks));
        } else {
            out.push(' ');
        }
        out.push_str(part);
        blanks = 0;
    }
    Some(clean(&out))
}

/// A block sequence: scalars, or maps of scalars when `nest` allows them.
fn sequence(block: &[Line<'_>], nest: bool) -> Option<Value> {
    let indent = block.iter().find(|l| l.is_content())?.indent;
    let mut texts: Vec<String> = Vec::new();
    let mut records: Vec<Vec<Field>> = Vec::new();
    let mut i = 0;
    while i < block.len() {
        let line = &block[i];
        if !line.is_content() {
            i += 1;
            continue;
        }
        if line.indent != indent || !line.is_item() {
            return None;
        }
        let mut end = i + 1;
        while end < block.len() && (block[end].is_blank() || block[end].indent > indent) {
            end += 1;
        }
        let inner = &block[i + 1..end];
        let after_dash = &line.text[1..];
        let item = after_dash.trim_start();
        // The column the item's own text starts in: where the keys of a map item line up.
        let column = indent + 1 + (after_dash.len() - item.len());
        if value_is_absent(item) {
            if inner.iter().any(Line::is_content) {
                return None;
            }
            texts.push(String::new());
        } else if let Some((key, rest)) = split_key(item) {
            if !nest {
                return None;
            }
            records.push(fields(inner, column, Some((key, rest)))?);
        } else if item.starts_with(['"', '\'']) {
            let (text, after) = quoted(item)?;
            if !only_comment_follows(after) || inner.iter().any(Line::is_content) {
                return None;
            }
            texts.push(text);
        } else {
            texts.push(plain_scalar(item, inner)?);
        }
        i = end;
    }
    match (texts.is_empty(), records.is_empty()) {
        (false, true) => Some(Value::List(texts)),
        (true, false) => Some(Value::Records(records)),
        _ => None,
    }
}

/// The keys of a nested map, all at `indent`. `first` is a key already taken off its line
/// (the one that follows the dash of a list item); its value's lines lead `lines`.
fn fields(lines: &[Line<'_>], indent: usize, first: Option<(String, &str)>) -> Option<Vec<Field>> {
    let mut out = Vec::new();
    let mut pending = first;
    let mut i = 0;
    loop {
        let (key, rest) = match pending.take() {
            Some(first) => first,
            None => {
                while i < lines.len() && !lines[i].is_content() {
                    i += 1;
                }
                let Some(line) = lines.get(i) else {
                    break;
                };
                if line.indent != indent || line.is_tabbed() {
                    return None;
                }
                i += 1;
                split_key(line.text)?
            }
        };
        let absent = value_is_absent(rest);
        let start = i;
        while i < lines.len() {
            let next = &lines[i];
            let item_here = absent && next.indent == indent && next.is_item();
            if next.is_blank() || next.indent > indent || item_here {
                i += 1;
            } else {
                break;
            }
        }
        let value = match read_value(rest, &lines[start..i], indent, false)? {
            Value::Text(text) => FieldValue::Text(text),
            Value::List(items) => FieldValue::List(items),
            Value::Map(_) | Value::Records(_) => return None,
        };
        out.push(Field { key, value });
    }
    Some(out)
}

/// A block scalar: `|` keeps its line breaks, `>` folds them. Line breaks at its end are
/// dropped whatever its chomping indicator says: they would only be empty rows.
fn block_scalar(header: &str, block: &[Line<'_>], parent_indent: usize) -> Option<String> {
    let literal = header.starts_with('|');
    let mut explicit: Option<usize> = None;
    let mut chomp = false;
    let mut rest = &header[1..];
    while let Some(c) = rest.chars().next() {
        match c {
            '+' | '-' if !chomp => chomp = true,
            '1'..='9' if explicit.is_none() => explicit = Some(c as usize - '0' as usize),
            _ => break,
        }
        rest = &rest[1..];
    }
    if !only_comment_follows(rest) {
        return None;
    }

    let content_indent = match explicit {
        Some(digits) => parent_indent + digits,
        None => match block.iter().find(|l| !l.is_blank()) {
            Some(first) => first.indent,
            None => return Some(String::new()),
        },
    };
    if content_indent == 0 {
        return None;
    }

    let mut out = String::new();
    let mut blanks = 0;
    // Whether a line has been written, and whether that line was indented further.
    let mut previous: Option<bool> = None;
    for line in block {
        if line.is_blank() {
            blanks += 1;
            continue;
        }
        if line.indent < content_indent {
            return None;
        }
        let text = line.full[content_indent..].trim_end();
        let further = text.starts_with([' ', '\t']);
        let breaks = match previous {
            None => blanks,
            Some(_) if literal => blanks + 1,
            // Folded: a line break next to a further indented line stays, any other is a
            // space, and blank lines are line breaks.
            Some(before) if before || further => blanks + 1,
            Some(_) => blanks,
        };
        if breaks == 0 && previous.is_some() {
            out.push(' ');
        } else {
            out.extend(std::iter::repeat_n('\n', breaks));
        }
        out.push_str(text);
        blanks = 0;
        previous = Some(further);
    }
    Some(clean(&out))
}

/// A flow sequence of scalars on one line: `[a, "b", c]`.
fn flow_list(text: &str) -> Option<Vec<String>> {
    let mut rest = text.strip_prefix('[')?.trim_start();
    let mut items = Vec::new();
    loop {
        if let Some(after) = rest.strip_prefix(']') {
            return only_comment_follows(after).then_some(items);
        }
        let (item, after) = if rest.starts_with(['"', '\'']) {
            quoted(rest)?
        } else {
            let end = rest.find([',', ']'])?;
            let item = rest[..end].trim();
            if item.is_empty()
                || item.contains(['[', '{', '}'])
                || comment_start(item).is_some()
                || starts_with_indicator(item)
                || looks_like_mapping(item)
            {
                return None;
            }
            (clean(item), &rest[end..])
        };
        items.push(item);
        let after = after.trim_start();
        rest = match after.strip_prefix(',') {
            Some(next) => next.trim_start(),
            // Only the closing bracket may follow an item that no comma follows.
            None if after.starts_with(']') => after,
            None => return None,
        };
    }
}

/// A quoted scalar at the start of `text`, which must end on the same line, and what follows
/// its closing quote.
fn quoted(text: &str) -> Option<(String, &str)> {
    let mut chars = text.char_indices();
    let (_, quote) = chars.next()?;
    let mut out = String::new();
    if quote == '\'' {
        while let Some((at, c)) = chars.next() {
            if c != '\'' {
                out.push(c);
            } else if text[at + 1..].starts_with('\'') {
                chars.next();
                out.push('\'');
            } else {
                return Some((clean(&out), &text[at + 1..]));
            }
        }
        return None;
    }
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Some((clean(&out), &text[at + 1..])),
            '\\' => {
                let (_, escape) = chars.next()?;
                let mut hex = |digits: usize| -> Option<char> {
                    let mut value: u32 = 0;
                    for _ in 0..digits {
                        value = value * 16 + chars.next()?.1.to_digit(16)?;
                    }
                    char::from_u32(value)
                };
                out.push(match escape {
                    'n' => '\n',
                    't' | '\t' => '\t',
                    'r' => '\r',
                    '0' => '\0',
                    'a' => '\u{7}',
                    'b' => '\u{8}',
                    'e' => '\u{1b}',
                    'f' => '\u{c}',
                    'v' => '\u{b}',
                    ' ' | '"' | '/' | '\\' => escape,
                    'N' => '\u{85}',
                    '_' => '\u{a0}',
                    'L' => '\u{2028}',
                    'P' => '\u{2029}',
                    'x' => hex(2)?,
                    'u' => hex(4)?,
                    'U' => hex(8)?,
                    _ => return None,
                });
            }
            c => out.push(c),
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// TOML
// ---------------------------------------------------------------------------------------------

/// The top-level keys of a TOML block in the order they are written, or `None` when it is
/// not valid TOML or nests deeper than one level. The parser bounds its own recursion: a
/// block nested past its limit is an error, which is a block shown as written.
fn read_toml(raw: &str) -> Option<Vec<Property>> {
    let table = DeTable::parse(raw).ok()?.into_inner();
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(raw.match_indices('\n').map(|(at, _)| at + 1))
        .collect();
    let mut entries: Vec<_> = table.iter().collect();
    // The table is sorted by key; where each key is written gives the order back.
    entries.sort_by_key(|(key, _)| key.span().start);
    entries
        .into_iter()
        .map(|(key, value)| {
            let line = line_starts.partition_point(|&start| start <= key.span().start);
            Some(Property {
                key: clean(key.get_ref()),
                // `line` is 1-based in the block, which starts on the second line of the file.
                line: (line as u32).saturating_add(1),
                value: toml_value(raw, value)?,
            })
        })
        .collect()
}

fn toml_value(raw: &str, value: &toml::Spanned<DeValue<'_>>) -> Option<PropertyValue> {
    if let Some(text) = toml_scalar(raw, value) {
        return Some(PropertyValue::Text(text));
    }
    match value.get_ref() {
        DeValue::Table(table) => toml_fields(raw, table).map(PropertyValue::Map),
        DeValue::Array(items) => {
            if !items.is_empty() && items.iter().all(|item| item.get_ref().is_table()) {
                items
                    .iter()
                    .map(|item| toml_fields(raw, item.get_ref().as_table()?))
                    .collect::<Option<Vec<_>>>()
                    .map(PropertyValue::Records)
            } else {
                toml_list(raw, items).map(PropertyValue::List)
            }
        }
        _ => None,
    }
}

fn toml_fields(raw: &str, table: &DeTable<'_>) -> Option<Vec<Field>> {
    let mut entries: Vec<_> = table.iter().collect();
    entries.sort_by_key(|(key, _)| key.span().start);
    entries
        .into_iter()
        .map(|(key, value)| {
            let value = match (toml_scalar(raw, value), value.get_ref()) {
                (Some(text), _) => FieldValue::Text(text),
                (None, DeValue::Array(items)) => FieldValue::List(toml_list(raw, items)?),
                (None, _) => return None,
            };
            Some(Field {
                key: clean(key.get_ref()),
                value,
            })
        })
        .collect()
}

fn toml_list(raw: &str, items: &[toml::Spanned<DeValue<'_>>]) -> Option<Vec<String>> {
    items.iter().map(|item| toml_scalar(raw, item)).collect()
}

/// A scalar as text: a string's value, anything else as it is written.
fn toml_scalar(raw: &str, value: &toml::Spanned<DeValue<'_>>) -> Option<String> {
    match value.get_ref() {
        DeValue::String(text) => Some(clean(text)),
        DeValue::Integer(_) | DeValue::Float(_) | DeValue::Boolean(_) | DeValue::Datetime(_) => {
            Some(clean(raw.get(value.span())?.trim()))
        }
        DeValue::Array(_) | DeValue::Table(_) => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Highlighting of a block shown as written
// ---------------------------------------------------------------------------------------------

/// Syntax spans for each line of a block shown as written: comments, keys, table headers and
/// quoted strings. Lexical only, so it marks up text that is not valid YAML or TOML as well.
pub fn highlight_raw(format: FrontMatterFormat, raw: &str) -> Vec<Vec<SyntaxSpan>> {
    raw.split('\n')
        .map(|line| highlight_line(format, line))
        .collect()
}

fn highlight_line(format: FrontMatterFormat, line: &str) -> Vec<SyntaxSpan> {
    let span = |start: usize, end: usize, kind: SyntaxTokenKind| SyntaxSpan { start, end, kind };
    let indent = line.len() - line.trim_start().len();
    let text = &line[indent..];
    if text.starts_with('#') {
        return vec![span(indent, line.len(), SyntaxTokenKind::Comment)];
    }
    let mut spans = Vec::new();
    let value_start = match format {
        FrontMatterFormat::Yaml => {
            // A key may follow the dash of a list item.
            let lead = match text.strip_prefix("- ") {
                Some(item) => text.len() - item.trim_start().len(),
                None => 0,
            };
            match split_key(&text[lead..]) {
                Some((_, rest)) => {
                    let colon = line.len() - rest.len() - 1;
                    spans.push(span(indent + lead, colon, SyntaxTokenKind::Attribute));
                    colon + 1
                }
                None => indent + lead,
            }
        }
        FrontMatterFormat::Toml => {
            if text.starts_with('[') {
                let end = line.find(']').map_or(line.len(), |at| at + 1);
                let end = end + usize::from(line[end..].starts_with(']'));
                spans.push(span(indent, end, SyntaxTokenKind::Type));
                end
            } else {
                match text.find('=') {
                    Some(equals) if !text[..equals].contains(['"', '\'', '#']) => {
                        let key = text[..equals].trim_end();
                        spans.push(span(indent, indent + key.len(), SyntaxTokenKind::Attribute));
                        indent + equals + 1
                    }
                    _ => indent,
                }
            }
        }
    };

    // The rest of the line: quoted strings, then a comment.
    let rest = &line[value_start..];
    let mut chars = rest.char_indices();
    let mut previous = ' ';
    while let Some((at, c)) = chars.next() {
        match c {
            '"' | '\'' => {
                let mut end = rest.len();
                while let Some((close, d)) = chars.next() {
                    if d == '\\' && c == '"' {
                        chars.next();
                    } else if d == c {
                        end = close + 1;
                        break;
                    }
                }
                spans.push(span(
                    value_start + at,
                    value_start + end,
                    SyntaxTokenKind::String,
                ));
                previous = c;
            }
            '#' if previous.is_whitespace() => {
                spans.push(span(value_start + at, line.len(), SyntaxTokenKind::Comment));
                break;
            }
            c => previous = c,
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn front(source: &str) -> FrontMatter {
        split_front_matter(source).unwrap_or_else(|| panic!("no front matter in {source:?}"))
    }

    fn text(value: &str) -> PropertyValue {
        PropertyValue::Text(value.to_string())
    }

    fn list(items: &[&str]) -> PropertyValue {
        PropertyValue::List(items.iter().map(|s| s.to_string()).collect())
    }

    fn field(key: &str, value: &str) -> Field {
        Field {
            key: key.to_string(),
            value: FieldValue::Text(value.to_string()),
        }
    }

    fn values(source: &str) -> Vec<(String, PropertyValue)> {
        front(source)
            .properties
            .into_iter()
            .map(|p| (p.key, p.value))
            .collect()
    }

    fn value(yaml: &str) -> PropertyValue {
        let mut all = values(&format!("---\n{yaml}\n---\n"));
        assert_eq!(all.len(), 1, "{yaml:?} gave {all:?}");
        all.remove(0).1
    }

    #[test]
    fn a_block_is_found_only_at_the_very_start_and_only_when_closed() {
        let source = "---\nname: verify\n---\n\n# Verify\n";
        let fm = split_front_matter(source).unwrap();
        let body = fm.body_start;
        assert_eq!(fm.format, FrontMatterFormat::Yaml);
        assert_eq!(fm.raw, "name: verify");
        assert_eq!(fm.line_count, 3);
        assert_eq!(&source[body..], "\n# Verify\n");

        // Closed by the last line of the file, with or without a line end.
        for source in ["---\na: 1\n---", "---\na: 1\n---\n", "---\na: 1\n...\n"] {
            let fm = split_front_matter(source).unwrap();
            let body = fm.body_start;
            assert_eq!(
                (fm.raw.as_str(), body),
                ("a: 1", source.len()),
                "{source:?}"
            );
        }

        for not_front_matter in [
            "",
            "# Title\n\n---\na: 1\n---\n",
            "\n---\na: 1\n---\n",
            " ---\na: 1\n---\n",
            "----\na: 1\n----\n",
            "--- a\na: 1\n---\n",
            // Never closed.
            "---\na: 1\n",
            "---\na: 1\n--- \u{a0}\n",
            "---\na: 1\n ---\n",
            // A horizontal rule: the next line is blank, or there is nothing in between.
            "---\n\n# Title\n\n---\n",
            "---\n   \na: 1\n---\n",
            "---\n---\n",
            "---",
            "---\n",
            // The delimiters of one format do not close the other.
            "---\na: 1\n+++\n",
            "+++\na = 1\n---\n",
            "+++\na = 1\n...\n",
        ] {
            assert!(
                split_front_matter(not_front_matter).is_none(),
                "{not_front_matter:?}"
            );
        }
    }

    #[test]
    fn delimiters_may_carry_trailing_blanks_a_byte_order_mark_and_crlf() {
        let source = "\u{feff}---  \r\nname: a\r\nlist:\r\n  - x\r\n--- \t\r\nBody\r\n";
        let fm = split_front_matter(source).unwrap();
        let body = fm.body_start;
        assert_eq!(fm.raw, "name: a\nlist:\n  - x");
        assert_eq!(fm.line_count, 5);
        assert_eq!(&source[body..], "Body\r\n");
        assert_eq!(
            fm.properties
                .iter()
                .map(|p| (p.key.as_str(), p.line))
                .collect::<Vec<_>>(),
            [("name", 2), ("list", 3)]
        );
    }

    #[test]
    fn reads_the_keys_of_a_skill_file() {
        let source = "---\nname: verify\ndescription: Use when changes in the repo need \
                      checking before a commit, a push, or marking a PR ready.\n---\n\n# Verify\n";
        assert_eq!(
            values(source),
            [
                ("name".to_string(), text("verify")),
                (
                    "description".to_string(),
                    text(
                        "Use when changes in the repo need checking before a commit, a push, \
                         or marking a PR ready."
                    )
                ),
            ]
        );
    }

    #[test]
    fn scalars_are_text_as_written() {
        let all = values(
            "---\ntitle: A title   # with a comment\ndraft: true\ndate: 2024-05-01\n\
             weight: 10\nnothing:\ntilde: ~\nurl: https://example.com/a#b\ntime: 12:30\n\
             dash: -1\nempty: \"\"\n---\n",
        );
        let expected = [
            ("title", "A title"),
            ("draft", "true"),
            ("date", "2024-05-01"),
            ("weight", "10"),
            ("nothing", ""),
            ("tilde", "~"),
            ("url", "https://example.com/a#b"),
            ("time", "12:30"),
            ("dash", "-1"),
            ("empty", ""),
        ];
        assert_eq!(
            all,
            expected.map(|(key, value)| (key.to_string(), text(value)))
        );
    }

    #[test]
    fn quoted_strings_lose_their_quotes_and_keep_what_is_inside() {
        assert_eq!(
            value(r#"a: "one: two # not a comment" # a comment"#),
            text("one: two # not a comment")
        );
        assert_eq!(
            value(r#"a: "tab\there \"q\" \u00e9 \x41""#),
            text("tab\there \"q\" é A")
        );
        assert_eq!(value("a: 'it''s # here'"), text("it's # here"));
        assert_eq!(value(r#""quoted key": 1"#), text("1"));
        assert_eq!(values("---\n'a b' : c\n---\n")[0].0, "a b");
        // An escape that would be a control character is not shown.
        assert_eq!(value(r#"a: "x\e[31my\0z""#), text("x[31myz"));
    }

    #[test]
    fn a_plain_scalar_is_the_rest_of_its_line() {
        // A second `: ` on the line is an error to a YAML parser; skill descriptions have
        // it all the time, and there is nothing else it could mean.
        assert_eq!(
            value("description: Use when: the user asks to ship, or says: go"),
            text("Use when: the user asks to ship, or says: go")
        );
        assert_eq!(value("a: ends with a colon:"), text("ends with a colon:"));
        assert_eq!(
            value("a:\n  - Note: this"),
            PropertyValue::Records(vec![vec![field("Note", "this")]])
        );
    }

    #[test]
    fn a_plain_scalar_goes_on_over_indented_lines() {
        assert_eq!(
            value("description: Use when\n  the thing\n  happens.\n\n  Then more."),
            text("Use when the thing happens.\nThen more.")
        );
        assert_eq!(
            value("description:\n  starts below\n  its key"),
            text("starts below its key")
        );
    }

    #[test]
    fn block_scalars_keep_or_fold_their_lines() {
        assert_eq!(
            value("text: |\n  first\n    indented\n\n  last\n"),
            text("first\n  indented\n\nlast")
        );
        assert_eq!(
            value("text: >-\n  folded\n  into one\n\n  second paragraph\n"),
            text("folded into one\nsecond paragraph")
        );
        assert_eq!(
            value("text: >\n  a\n    further\n  b\n"),
            text("a\n  further\nb")
        );
        // An indentation indicator keeps leading spaces of the first line.
        assert_eq!(
            value("text: |2+ # note\n    two\n  zero"),
            text("  two\nzero")
        );
        assert_eq!(
            value("text: |\n  # not a comment\n  x: y"),
            text("# not a comment\nx: y")
        );
        assert_eq!(value("text: |"), text(""));
        // The key after a block scalar is read as a key.
        assert_eq!(
            values("---\ntext: |\n  body\n\nnext: 1\n---\n"),
            [
                ("text".to_string(), text("body")),
                ("next".to_string(), text("1"))
            ]
        );
    }

    #[test]
    fn lists_of_scalars_are_read_in_both_notations() {
        assert_eq!(
            value("tags: [rust, \"two words\", 'x', 3]"),
            list(&["rust", "two words", "x", "3"])
        );
        assert_eq!(
            value("tags: [ a , b, ]  # trailing comma"),
            list(&["a", "b"])
        );
        assert_eq!(value("tags: []"), list(&[]));
        assert_eq!(
            value("tags:\n  - one\n  - \"two\"\n  - three # c"),
            list(&["one", "two", "three"])
        );
        // A list may sit at the indentation of its key.
        assert_eq!(
            values("---\ntags:\n- one\n- two\nnext: x\n---\n"),
            [
                ("tags".to_string(), list(&["one", "two"])),
                ("next".to_string(), text("x"))
            ]
        );
        assert_eq!(
            value("tags:\n  - a long\n    item\n  -\n  - b"),
            list(&["a long item", "", "b"])
        );
    }

    #[test]
    fn one_level_of_nesting_is_structured() {
        assert_eq!(
            value(
                "author:\n  name: Jane\n  tags: [a, b]\n  langs:\n    - en\n    - da\n  bio: >\n    Writes\n    code.\n"
            ),
            PropertyValue::Map(vec![
                field("name", "Jane"),
                Field {
                    key: "tags".to_string(),
                    value: FieldValue::List(vec!["a".to_string(), "b".to_string()]),
                },
                Field {
                    key: "langs".to_string(),
                    value: FieldValue::List(vec!["en".to_string(), "da".to_string()]),
                },
                field("bio", "Writes code."),
            ])
        );
        assert_eq!(
            value(
                "links:\n  - name: Docs\n    url: https://example.com/docs\n  - name: Code\n\n    url: https://example.com/code\n"
            ),
            PropertyValue::Records(vec![
                vec![
                    field("name", "Docs"),
                    field("url", "https://example.com/docs")
                ],
                vec![
                    field("name", "Code"),
                    field("url", "https://example.com/code")
                ],
            ])
        );
    }

    #[test]
    fn what_is_not_read_stays_as_it_is_written_under_its_key() {
        let raw = |yaml: &str| match value(yaml) {
            PropertyValue::Raw(text) => text,
            other => panic!("{yaml:?} was read as {other:?}"),
        };
        // Two levels of nesting.
        assert_eq!(raw("a:\n  b:\n    c: 1\n  d: 2"), "b:\n  c: 1\nd: 2");
        assert_eq!(raw("a:\n  - b:\n      c: 1"), "- b:\n    c: 1");
        assert_eq!(raw("a:\n  - - nested"), "- - nested");
        // Flow maps, anchors, aliases, tags: shown, never resolved.
        assert_eq!(raw("a: {b: 1}"), "{b: 1}");
        assert_eq!(raw("a: &anchor value"), "&anchor value");
        assert_eq!(raw("a: *anchor"), "*anchor");
        assert_eq!(raw("a: !!binary aGk="), "!!binary aGk=");
        assert_eq!(raw("<<: *defaults"), "*defaults");
        assert_eq!(raw("a: [b, [c]]"), "[b, [c]]");
        assert_eq!(raw("a: [b, c"), "[b, c");
        // Not valid YAML: a mapping on the line a scalar goes on over, a quote that never
        // closes.
        assert_eq!(raw("a: Use when\n  it: matters"), "Use when\nit: matters");
        assert_eq!(raw("a: \"open"), "\"open");
        assert_eq!(raw("a: \"multi\n  line\""), "\"multi\nline\"");
        assert_eq!(raw("a: \"bad \\q escape\""), "\"bad \\q escape\"");
        assert_eq!(raw("a:\n  - x\n  y: 1"), "- x\ny: 1");
        assert_eq!(raw("a:\n  - x\n  - y: 1"), "- x\n- y: 1");
        assert_eq!(raw("a: |\n   three\n  two"), "|\n three\ntwo");
        // The keys around it are still read.
        assert_eq!(
            values("---\nname: x\nmeta: {a: 1}\nlast: y\n---\n"),
            [
                ("name".to_string(), text("x")),
                ("meta".to_string(), PropertyValue::Raw("{a: 1}".to_string())),
                ("last".to_string(), text("y")),
            ]
        );
    }

    #[test]
    fn a_block_that_is_not_keys_has_no_properties_and_keeps_its_text() {
        for yaml in [
            "just some text",
            "- a\n- b",
            "name: x\n  stray: indent\nnot a key",
            "name: x\n- item",
            "\tname: x",
            "? complex\n: key",
            "{a: 1}",
            "# only a comment",
            "name: x\n--- second document",
            "a # b: c",
        ] {
            let fm = front(&format!("---\n{yaml}\n---\n"));
            assert!(
                fm.properties.is_empty(),
                "{yaml:?} gave {:?}",
                fm.properties
            );
            assert_eq!(fm.raw, yaml);
        }
    }

    #[test]
    fn a_lone_carriage_return_is_a_line_break_and_the_block_is_shown_as_written() {
        let fm = front("---\nname: x\rdescription: y\nlast: z\n---\nBody\n");
        assert!(fm.properties.is_empty());
        assert_eq!(fm.raw, "name: x\ndescription: y\nlast: z");
        // Lines of the block stay inside it, though it has one more than the file counts.
        assert_eq!(fm.line_count, 4);
        assert_eq!(
            (0..3).map(|i| fm.raw_line(i)).collect::<Vec<_>>(),
            [2, 3, 4]
        );
        // The same line ends written as CRLF are ordinary line ends.
        assert_eq!(
            values("---\r\nname: x\r\ndescription: y\r\n---\r\n").len(),
            2
        );
    }

    #[test]
    fn list_entries_that_could_be_misread_in_a_line_are_quoted() {
        assert_eq!(list_item("plain entry"), "plain entry");
        assert_eq!(list_item("a, b"), "\"a, b\"");
        assert_eq!(list_item(""), "\"\"");
    }

    #[test]
    fn comments_and_blank_lines_between_keys_are_skipped() {
        assert_eq!(
            values("---\n# header\nname: x\n\n  # indented comment\n\nother: y # trailing\n---\n"),
            [
                ("name".to_string(), text("x")),
                ("other".to_string(), text("y"))
            ]
        );
    }

    #[test]
    fn every_key_knows_its_line_in_the_file() {
        let fm =
            front("---\nname: x\ndescription: >\n  long\n  text\n\ntags:\n  - a\nlast: z\n---\n");
        assert_eq!(
            fm.properties
                .iter()
                .map(|p| (p.key.as_str(), p.line))
                .collect::<Vec<_>>(),
            [("name", 2), ("description", 3), ("tags", 7), ("last", 9)]
        );
        assert_eq!(fm.line_count, 10);
    }

    #[test]
    fn toml_is_read_into_the_same_rows_in_the_order_written() {
        let source = "+++\ntitle = \"A \\\"post\\\"\"\ndate = 2024-05-01T10:00:00Z\ndraft = false\n\
                      weight = 1_000 # a comment\ntags = [\"b\", 'a', 3]\n\n[params]\n\
                      author = \"Jane\"\nlangs = [\"en\"]\n\n[[links]]\nname = \"Docs\"\n\
                      url = \"https://example.com\"\n\n[[links]]\nname = \"Code\"\n+++\nBody\n";
        let fm = split_front_matter(source).unwrap();
        let body = fm.body_start;
        assert_eq!(fm.format, FrontMatterFormat::Toml);
        assert_eq!(&source[body..], "Body\n");
        assert_eq!(
            fm.properties
                .iter()
                .map(|p| (p.key.as_str(), p.line))
                .collect::<Vec<_>>(),
            [
                ("title", 2),
                ("date", 3),
                ("draft", 4),
                ("weight", 5),
                ("tags", 6),
                ("params", 8),
                ("links", 12)
            ]
        );
        let value = |key: &str| {
            fm.properties
                .iter()
                .find(|p| p.key == key)
                .map(|p| p.value.clone())
                .unwrap()
        };
        assert_eq!(value("title"), text("A \"post\""));
        assert_eq!(value("date"), text("2024-05-01T10:00:00Z"));
        assert_eq!(value("draft"), text("false"));
        assert_eq!(value("weight"), text("1_000"));
        assert_eq!(value("tags"), list(&["b", "a", "3"]));
        assert_eq!(
            value("params"),
            PropertyValue::Map(vec![
                field("author", "Jane"),
                Field {
                    key: "langs".to_string(),
                    value: FieldValue::List(vec!["en".to_string()]),
                }
            ])
        );
        assert_eq!(
            value("links"),
            PropertyValue::Records(vec![
                vec![field("name", "Docs"), field("url", "https://example.com")],
                vec![field("name", "Code")],
            ])
        );
    }

    #[test]
    fn toml_that_is_invalid_or_nested_deeper_keeps_its_text() {
        for toml in [
            "title = ",
            "title = \"a\"\ntitle = \"b\"",
            "[menu.main]\nweight = 1",
            "a = { b = { c = 1 } }",
            "a = [[1, 2], [3]]",
            "a = [1, { b = 2 }]",
            "not toml at all",
            // Past the parser's own recursion limit: an error, not a deep stack.
            &format!("a = {}1{}", "[".repeat(20_000), "]".repeat(20_000)),
            &format!("a = {}1{}", "[\"]\", ".repeat(8_000), "]".repeat(8_000)),
        ] {
            let fm = front(&format!("+++\n{toml}\n+++\n"));
            assert!(
                fm.properties.is_empty(),
                "{toml:?} gave {:?}",
                fm.properties
            );
            assert_eq!(fm.raw, toml);
        }
    }

    #[test]
    fn a_block_over_the_caps_is_shown_as_written() {
        let many: String = (0..=MAX_FRONT_MATTER_ROWS)
            .map(|n| format!("key{n}: {n}\n"))
            .collect();
        let fm = front(&format!("---\n{many}---\n"));
        assert!(fm.properties.is_empty());
        assert_eq!(fm.raw.lines().count(), MAX_FRONT_MATTER_ROWS + 1);

        let fits: String = (0..MAX_FRONT_MATTER_ROWS)
            .map(|n| format!("key{n}: {n}\n"))
            .collect();
        assert_eq!(
            front(&format!("---\n{fits}---\n")).properties.len(),
            MAX_FRONT_MATTER_ROWS
        );

        let long = format!("---\nname: {}\n---\n", "x".repeat(MAX_FRONT_MATTER_BYTES));
        let fm = front(&long);
        assert!(fm.properties.is_empty());
        assert_eq!(fm.raw.len(), MAX_FRONT_MATTER_BYTES + "name: ".len());
    }

    #[test]
    fn urls_in_a_value_are_found_where_they_are_written() {
        let value = "see https://example.com/a, http://b.example and ftp://c.example";
        assert_eq!(
            value_urls(value)
                .into_iter()
                .map(|range| &value[range])
                .collect::<Vec<_>>(),
            ["https://example.com/a", "http://b.example"]
        );
        assert!(value_urls("no link, not even javascript:alert(1)").is_empty());
    }

    #[test]
    fn a_block_shown_as_written_is_highlighted_by_line() {
        let kinds = |format, line: &str| -> Vec<(String, SyntaxTokenKind)> {
            highlight_raw(format, line)
                .remove(0)
                .into_iter()
                .map(|s| (line[s.start..s.end].to_string(), s.kind))
                .collect()
        };
        use SyntaxTokenKind::{Attribute, Comment, String as Str, Type};
        assert_eq!(
            kinds(FrontMatterFormat::Yaml, "  name: \"a # b\" # c"),
            [
                ("name".to_string(), Attribute),
                ("\"a # b\"".to_string(), Str),
                ("# c".to_string(), Comment)
            ]
        );
        assert_eq!(
            kinds(FrontMatterFormat::Yaml, "- key: v"),
            [("key".to_string(), Attribute)]
        );
        assert_eq!(
            kinds(FrontMatterFormat::Yaml, "  # note"),
            [("# note".to_string(), Comment)]
        );
        assert_eq!(
            kinds(FrontMatterFormat::Toml, "[[links]] # c"),
            [
                ("[[links]]".to_string(), Type),
                ("# c".to_string(), Comment)
            ]
        );
        assert_eq!(
            kinds(FrontMatterFormat::Toml, "title = 'x'"),
            [("title".to_string(), Attribute), ("'x'".to_string(), Str)]
        );
        // Text that is neither still gets through, one entry per line.
        let odd = "é: \"unclosed\n\t[\n= = =\n'";
        assert_eq!(highlight_raw(FrontMatterFormat::Yaml, odd).len(), 4);
        assert_eq!(highlight_raw(FrontMatterFormat::Toml, odd).len(), 4);
    }

    /// A small deterministic generator, so the tests below need no dependency and no seed.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
            from[(self.next() % from.len() as u64) as usize]
        }
    }

    /// Blocks generated from what the reader knows and what it does not: reading never
    /// panics, the block ends at its first closing line, a block without properties keeps
    /// its text exactly, and what is read is rows of the block with drawable keys.
    #[test]
    fn generated_blocks_are_read_without_panicking_and_keep_their_text() {
        const PIECES: [&str; 40] = [
            "key", "a b", "name", "'q'", "\"d\"", ":", ": ", " :", "-", "- ", "  ", "    ", "\t",
            "\n", "\n", "\n", "#", " #", "|", ">", "|-", ">2", "[", "]", ",", "{", "}", "&a", "*a",
            "!t", "\\", "\"", "'", "é", "\u{1b}", "?", "=", "+++", "...", "text",
        ];
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for _ in 0..20_000 {
            let len = 1 + rng.next() % 24;
            let body: String = (0..len).map(|_| rng.pick(&PIECES)).collect();
            for (open, close) in [("---", "---"), ("+++", "+++")] {
                let source = format!("{open}\n{body}\n{close}\nBody\n");
                let Some(fm) = split_front_matter(&source) else {
                    continue;
                };
                // The body starts after the first closing line, wherever the block put it.
                assert!(source[fm.body_start..].ends_with("Body\n"), "{source:?}");
                assert!(body.starts_with(&fm.raw), "{source:?}");
                for property in &fm.properties {
                    assert!(
                        property.line >= 2 && property.line < fm.line_count,
                        "{source:?}"
                    );
                    let shown = |c: char| !c.is_control() || c == '\t';
                    assert!(property.key.chars().all(shown), "{source:?}");
                }
                let _ = highlight_raw(fm.format, &fm.raw);
            }
        }
    }

    /// Reading is one pass: hostile blocks at the size cap take milliseconds, not seconds.
    #[test]
    fn hostile_blocks_are_read_in_linear_time() {
        let cap = MAX_FRONT_MATTER_BYTES;
        let fill = |unit: &str| unit.repeat(cap / unit.len());
        let mut blocks: Vec<(FrontMatterFormat, String)> = Vec::new();
        for yaml in [
            // Colons that never end a key, quotes that never close, comment starts.
            format!("a{}", fill(":")),
            format!("a: \"{}", fill("\\\"")),
            format!("a: '{}", fill("''")),
            format!("a: {}", fill(" #")),
            format!("a: [{}", fill("x,")),
            format!("a: [{}", fill("\"x\" ,")),
            format!("a: [{}", fill("[")),
            // Deep indentation, long lists, many short keys, one key with a huge block.
            (0..2_000)
                .map(|n| format!("{}k:\n", " ".repeat(n % 30)))
                .collect(),
            format!("a:\n{}", fill("  - x\n")),
            format!("a:\n{}", fill("  - b: 1\n    c: 2\n")),
            fill("k: v\n"),
            format!("a: |\n{}", fill("  line\n\n")),
            format!("a: >\n{}", fill("  line\n   more\n")),
            format!("a: start\n{}", fill("  more\n")),
            format!("a:\n{}", fill(" ")),
            format!("a: {}", fill("&x *x ")),
            fill("- "),
            fill("#"),
            fill("\"a\": \"b\"\n"),
            fill("https://example.com/ http://"),
        ] {
            blocks.push((FrontMatterFormat::Yaml, yaml));
        }
        for toml in [
            format!("a = {}", fill("[")),
            format!("a = {}1{}", "[".repeat(cap / 2), "]".repeat(cap / 2)),
            format!("a = {}", fill("{ b = ")),
            fill("[a]\n"),
            fill("[[a]]\nb = 1\n"),
            format!("a = \"{}", fill("\\\"")),
            format!("a = [{}]", fill("1, ")),
            (0..3_000).map(|n| format!("key{n} = {n}\n")).collect(),
            format!("{}= 1", fill("a.")),
            fill("= "),
        ] {
            blocks.push((FrontMatterFormat::Toml, toml));
        }

        let started = std::time::Instant::now();
        for (format, block) in &blocks {
            let fence = match format {
                FrontMatterFormat::Yaml => "---",
                FrontMatterFormat::Toml => "+++",
            };
            let block = block.trim_end_matches('\n');
            let block = &block[..block.len().min(cap)];
            let source = format!("{fence}\n{block}\n{fence}\nBody\n");
            let one = std::time::Instant::now();
            if let Some(fm) = split_front_matter(&source) {
                let _ = highlight_raw(fm.format, &fm.raw);
                for property in &fm.properties {
                    if let PropertyValue::Text(text) = &property.value {
                        let _ = value_urls(text);
                    }
                }
            }
            assert!(
                one.elapsed() < std::time::Duration::from_secs(2),
                "{:?} for a block starting {:?}",
                one.elapsed(),
                &block[..block.len().min(40)]
            );
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    /// A document far larger than any block, with an opening line and no closing one, is
    /// scanned once.
    #[test]
    fn an_unclosed_block_in_a_large_file_is_scanned_once() {
        let source = format!("---\n{}", "a: 1\n".repeat(400_000));
        let started = std::time::Instant::now();
        assert!(split_front_matter(&source).is_none());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }
}
