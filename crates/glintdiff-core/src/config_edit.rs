//! Changing named keys of a TOML text in place.
//!
//! `config.toml` belongs to the user: it can hold comments, an order of its own, blank lines,
//! keys this version does not know, the line endings of another system and a byte-order mark.
//! [`apply`] therefore never writes the file from the settings it knows. It finds the places a
//! change is about in the text and replaces only those bytes. Everything else is copied as it
//! is.
//!
//! What a change does to the text:
//! - A key that is there gets another value where it stands; a comment behind it stays.
//! - A key that is not there goes behind the last key of its section, in the way the file
//!   writes that table already (a section, dotted keys or an inline table). A section that is
//!   not there is added next to its relatives, or at the end.
//! - A key that is removed takes its line with it. **A comment is never removed**: what stood
//!   behind the key or inside its value stays as a line of its own.
//! - A list of tables is changed by its entries ([`Edit::List`]), so entries somebody else
//!   added meanwhile stay, and each entry keeps its comments when the order changes. A list of
//!   plain values, such as the arguments of a command, is one value.
//!
//! The result is read again before it is handed back and compared with what the change means
//! for the values ([`apply_values`]). A text whose layout this module cannot change correctly
//! is refused, never guessed at.
//!
//! This module knows TOML and nothing about settings; [`crate::config_write`] does.

use std::ops::Range;

use toml::{Table, Value};
use toml_parser::Source;
use toml_parser::parser::{Event, EventKind, parse_document};

/// One step into a TOML document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Key(String),
    /// An entry of a list, counted from 0.
    Index(usize),
}

impl Step {
    fn key(&self) -> Option<&str> {
        match self {
            Self::Key(key) => Some(key),
            Self::Index(_) => None,
        }
    }
}

/// One change of a document.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    /// Gives a key a value, or adds the key. A table sets the keys it holds and leaves the
    /// others of the document's table alone.
    Set { path: Vec<Step>, value: Value },
    /// Removes a key, or a table with everything in it.
    Remove { path: Vec<Step> },
    /// Changes the entries of a list from `before` to `after`. The document's own list can
    /// hold other entries by now: those stay.
    List {
        path: Vec<Step>,
        before: Vec<Value>,
        after: Vec<Value>,
    },
    /// Changes a table that only makes sense whole, such as one MCP server: the keys that
    /// differ when the document has it, the whole table when it does not.
    Entry {
        path: Vec<Step>,
        before: Table,
        after: Table,
        together: Together,
    },
}

/// What of an [`Edit::Entry`] means something only together with the rest of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Together {
    /// What the entry is. When one of these differs between two versions of the entry, they are
    /// two things, and nothing of one is put into the other.
    pub is: &'static [&'static str],
    /// What only makes sense with that.
    pub with: &'static [&'static str],
}

impl Together {
    fn is_one_thing(self, a: &Table, b: &Table) -> bool {
        self.is.iter().all(|key| agree(a.get(*key), b.get(*key)))
    }

    /// Whether the change from `before` to `after` puts another entry in the place of `there`.
    fn replaces(self, there: &Table, before: &Table, after: &Table) -> bool {
        let same_after = before.is_empty() || self.is_one_thing(before, after);
        !(same_after && self.is_one_thing(there, after))
    }
}

/// Whether two keys say the same. An empty list or table says what its absence says.
fn agree(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => same(a, b),
        (Some(one), None) | (None, Some(one)) => !says_something(one),
        (None, None) => true,
    }
}

impl Edit {
    pub fn path(&self) -> &[Step] {
        match self {
            Self::Set { path, .. }
            | Self::Remove { path }
            | Self::List { path, .. }
            | Self::Entry { path, .. } => path,
        }
    }
}

/// Why a text was not changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditError {
    /// The text is not TOML.
    NotToml,
    /// A key the change is about is written in a way it cannot be changed in place.
    Layout,
    /// The change puts another entry in the place of one, and what belongs to that one
    /// ([`Together::with`]) is not what the change was made from: it would be lost unseen.
    Unseen,
}

/// What differs between two tables, as edits below `at`. `whole` says which tables are changed
/// as an [`Edit::Entry`] and removed whole, and which of their keys belong together.
pub fn differences(
    at: &[Step],
    before: &Table,
    after: &Table,
    whole: &dyn Fn(&[Step]) -> Option<Together>,
) -> Vec<Edit> {
    let mut edits = Vec::new();
    let empty = Table::new();
    for (key, old) in before {
        let path = below(at, Step::Key(key.clone()));
        match (old, after.get(key)) {
            (_, Some(new)) if same(old, new) => {}
            (Value::Table(old), Some(Value::Table(new))) if whole(&path).is_some() => {
                edits.push(Edit::Entry {
                    together: whole(&path).unwrap_or_default(),
                    path,
                    before: old.clone(),
                    after: new.clone(),
                });
            }
            (_, None) if whole(&path).is_some() => edits.push(Edit::Remove { path }),
            (Value::Table(old), new @ (None | Some(Value::Table(_)))) => {
                let new = new.and_then(Value::as_table).unwrap_or(&empty);
                edits.extend(differences(&path, old, new, whole));
            }
            (Value::Array(old), new @ (None | Some(Value::Array(_))))
                if has_tables(old)
                    || new
                        .and_then(Value::as_array)
                        .is_some_and(|new| has_tables(new)) =>
            {
                edits.push(Edit::List {
                    path,
                    before: old.clone(),
                    after: new.and_then(Value::as_array).cloned().unwrap_or_default(),
                });
            }
            (_, Some(Value::Array(new))) if new.is_empty() => edits.push(Edit::Remove { path }),
            (_, Some(new)) => edits.push(Edit::Set {
                path,
                value: new.clone(),
            }),
            (_, None) => edits.push(Edit::Remove { path }),
        }
    }
    for (key, new) in after {
        if before.contains_key(key) {
            continue;
        }
        let path = below(at, Step::Key(key.clone()));
        match new {
            Value::Table(new) if whole(&path).is_some() => edits.push(Edit::Entry {
                together: whole(&path).unwrap_or_default(),
                path,
                before: Table::new(),
                after: new.clone(),
            }),
            Value::Table(new) => edits.extend(differences(&path, &empty, new, whole)),
            Value::Array(new) if new.is_empty() => {}
            Value::Array(new) if has_tables(new) => edits.push(Edit::List {
                path,
                before: Vec::new(),
                after: new.clone(),
            }),
            _ => edits.push(Edit::Set {
                path,
                value: new.clone(),
            }),
        }
    }
    edits
}

fn has_tables(list: &[Value]) -> bool {
    list.iter().any(Value::is_table)
}

/// The edits of an [`Edit::Entry`] whose table the document has as `there`. While all three
/// are the same thing ([`Together::is`]), what differs from `before` is changed and the rest of
/// `there` stays. Otherwise the entry becomes what `after` says.
fn entry_edits(
    at: &[Step],
    before: &Table,
    after: &Table,
    together: Together,
    there: &Table,
) -> Vec<Edit> {
    if !together.replaces(there, before, after) {
        return differences(at, before, after, &|_| None);
    }
    let mut replaced = there.clone();
    if together.is_one_thing(there, before) {
        // Keys this version does not know were written for the entry that is changed.
        let known = [together.is, together.with].concat();
        replaced.retain(|key, _| {
            known.contains(&key) || before.contains_key(key) || after.contains_key(key)
        });
    }
    differences(at, &replaced, after, &|_| None)
}

/// Applies `edits` to `text` and leaves every byte they are not about as it is.
pub fn apply(text: &str, edits: &[Edit]) -> Result<String, EditError> {
    let mut wanted = read(text)?;
    for edit in edits {
        if loses_unseen(&wanted, edit) {
            return Err(EditError::Unseen);
        }
        apply_values(&mut wanted, std::slice::from_ref(edit));
    }
    let mut out = text.to_string();
    for edit in edits {
        out = apply_one(&out, edit)?;
    }
    // Read once more: a result that does not say what the change means is never handed out.
    let got = read(&out).map_err(|_| EditError::Layout)?;
    if same_table(&got, &wanted) {
        Ok(out)
    } else {
        Err(EditError::Layout)
    }
}

/// See [`EditError::Unseen`].
fn loses_unseen(table: &Table, edit: &Edit) -> bool {
    let Edit::Entry {
        path,
        before,
        after,
        together,
    } = edit
    else {
        return false;
    };
    let Some(Value::Table(there)) = value_at(table, path) else {
        return false;
    };
    together.replaces(there, before, after)
        && together.with.iter().any(|key| {
            let now = there.get(*key);
            now.is_some_and(says_something)
                && !agree(now, before.get(*key))
                && !agree(now, after.get(*key))
        })
}

/// What `edits` mean for the values of a document.
pub fn apply_values(table: &mut Table, edits: &[Edit]) {
    for edit in edits {
        match edit {
            Edit::Set { path, value } => set_value(table, path, value),
            Edit::Remove { path } => remove_value(table, path),
            Edit::List {
                path,
                before,
                after,
            } => {
                let current = value_at(table, path)
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let merged: Vec<Value> = merge(before, &current, after)
                    .into_iter()
                    .map(|entry| entry.value)
                    .collect();
                remove_value(table, path);
                if !merged.is_empty() {
                    set_value(table, path, &Value::Array(merged));
                }
            }
            Edit::Entry {
                path,
                before,
                after,
                together,
            } => match value_at(table, path) {
                Some(Value::Table(there)) => {
                    let edits = entry_edits(path, before, after, *together, there);
                    apply_values(table, &edits);
                }
                _ => set_value(table, path, &Value::Table(after.clone())),
            },
        }
    }
}

/// Whether two tables say the same. An empty table and an empty list say what their absence
/// says.
pub fn same_table(a: &Table, b: &Table) -> bool {
    a.iter().all(|(key, value)| agree(Some(value), b.get(key)))
        && b.iter()
            .all(|(key, value)| a.contains_key(key) || !says_something(value))
}

fn says_something(value: &Value) -> bool {
    match value {
        Value::Table(table) => table.values().any(says_something),
        Value::Array(list) => !list.is_empty(),
        _ => true,
    }
}

pub(crate) fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Table(a), Value::Table(b)) => same_table(a, b),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Float(a), Value::Float(b)) => a == b || (a.is_nan() && b.is_nan()),
        _ => a == b,
    }
}

fn below(at: &[Step], step: Step) -> Vec<Step> {
    let mut path = at.to_vec();
    path.push(step);
    path
}

fn read(text: &str) -> Result<Table, EditError> {
    toml::from_str(text.strip_prefix(BOM).unwrap_or(text)).map_err(|_| EditError::NotToml)
}

/// The byte-order mark some editors put in front of a text.
const BOM: char = '\u{feff}';

// ---------------------------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------------------------

pub(crate) fn value_at<'v>(table: &'v Table, path: &[Step]) -> Option<&'v Value> {
    let (first, rest) = path.split_first()?;
    let mut value = table.get(first.key()?)?;
    for step in rest {
        value = match step {
            Step::Key(key) => value.as_table()?.get(key)?,
            Step::Index(index) => value.as_array()?.get(*index)?,
        };
    }
    Some(value)
}

fn set_value(table: &mut Table, path: &[Step], value: &Value) {
    let Some((Step::Key(first), rest)) = path.split_first() else {
        return;
    };
    let slot = table
        .entry(first.clone())
        .or_insert_with(|| Value::Table(Table::new()));
    set_in(slot, rest, value);
}

fn set_in(slot: &mut Value, rest: &[Step], value: &Value) {
    match rest.split_first() {
        None => match (slot, value) {
            (Value::Table(slot), Value::Table(value)) => {
                for (key, value) in value {
                    set_value(slot, &[Step::Key(key.clone())], value);
                }
            }
            (slot, value) => *slot = value.clone(),
        },
        Some((Step::Key(_), _)) => {
            if !slot.is_table() {
                *slot = Value::Table(Table::new());
            }
            if let Value::Table(table) = slot {
                set_value(table, rest, value);
            }
        }
        Some((Step::Index(index), rest)) => {
            if let Some(entry) = slot.as_array_mut().and_then(|a| a.get_mut(*index)) {
                set_in(entry, rest, value);
            }
        }
    }
}

fn remove_value(table: &mut Table, path: &[Step]) {
    match path {
        [Step::Key(key)] => {
            table.remove(key);
        }
        [Step::Key(key), rest @ ..] => {
            if let Some(value) = table.get_mut(key) {
                remove_in(value, rest);
            }
        }
        _ => {}
    }
}

fn remove_in(value: &mut Value, rest: &[Step]) {
    match (value, rest) {
        (Value::Table(table), rest) => remove_value(table, rest),
        (Value::Array(array), [Step::Index(index)]) if *index < array.len() => {
            array.remove(*index);
        }
        (Value::Array(array), [Step::Index(index), rest @ ..]) => {
            if let Some(entry) = array.get_mut(*index) {
                remove_in(entry, rest);
            }
        }
        _ => {}
    }
}

/// One entry of a merged list.
#[derive(Clone, Debug, PartialEq)]
struct Merged {
    /// Which entry of the document's list this is; `None` for one it does not have.
    from: Option<usize>,
    value: Value,
}

/// The list of the document, `current`, with the change from `before` to `after` made to it.
/// Entries of the document that `before` does not know were added by somebody else and stay
/// behind the entry they follow; entries it does not have any more stay away unless the change
/// is about them.
fn merge(before: &[Value], current: &[Value], after: &[Value]) -> Vec<Merged> {
    let after_from = pair(after, before);
    let before_in = pair(before, current);
    let mut out: Vec<Merged> = Vec::new();
    let mut known = vec![false; current.len()];
    for at in before_in.iter().flatten() {
        known[*at] = true;
    }
    for (value, from) in after.iter().zip(&after_from) {
        let Some(old) = *from else {
            // New here. Somebody else may have added the very same entry.
            let twin = (0..current.len()).find(|&at| !known[at] && same(&current[at], value));
            if let Some(at) = twin {
                known[at] = true;
            }
            out.push(Merged {
                from: twin,
                value: value.clone(),
            });
            continue;
        };
        let changed = !same(&before[old], value);
        match before_in[old] {
            Some(at) if changed => out.push(Merged {
                from: Some(at),
                value: merge_entry(&before[old], &current[at], value),
            }),
            Some(at) => out.push(Merged {
                from: Some(at),
                value: current[at].clone(),
            }),
            None if changed => out.push(Merged {
                from: None,
                value: value.clone(),
            }),
            None => {}
        }
    }
    for at in 0..current.len() {
        if known[at] {
            continue;
        }
        // The nearest entry before it that is still there.
        let behind = (0..at)
            .rev()
            .find_map(|earlier| out.iter().position(|m| m.from == Some(earlier)));
        out.insert(
            behind.map_or(0, |place| place + 1),
            Merged {
                from: Some(at),
                value: current[at].clone(),
            },
        );
    }
    out
}

/// `current` with what changed from `before` to `after`.
fn merge_entry(before: &Value, current: &Value, after: &Value) -> Value {
    match (before, current, after) {
        (Value::Table(before), Value::Table(current), Value::Table(after)) => {
            let mut merged = current.clone();
            apply_values(&mut merged, &differences(&[], before, after, &|_| None));
            Value::Table(merged)
        }
        _ => after.clone(),
    }
}

/// For each entry of `these`, the entry of `those` it is: the same value first, then the one
/// of the same name, then, in lists of equal length, the one in the same place. Each entry is
/// taken once.
fn pair(these: &[Value], those: &[Value]) -> Vec<Option<usize>> {
    let mut taken = vec![false; those.len()];
    let mut pairs = vec![None; these.len()];
    let mut take = |pairs: &mut [Option<usize>], is: &dyn Fn(usize, usize) -> bool| {
        for (this, pair) in pairs.iter_mut().enumerate() {
            if pair.is_some() {
                continue;
            }
            if let Some(that) = (0..those.len()).find(|&that| !taken[that] && is(this, that)) {
                taken[that] = true;
                *pair = Some(that);
            }
        }
    };
    // In the same place first, so equal entries keep theirs.
    take(&mut pairs, &|a, b| a == b && same(&these[a], &those[b]));
    take(&mut pairs, &|a, b| same(&these[a], &those[b]));
    take(&mut pairs, &|a, b| {
        name_of(&these[a]).is_some_and(|name| name_of(&those[b]) == Some(name))
    });
    if these.len() == those.len() {
        take(&mut pairs, &|a, b| {
            a == b && these[a].is_table() && those[b].is_table()
        });
    }
    pairs
}

/// What an entry of a list is known by: its name, or the prefix of an issue link.
fn name_of(value: &Value) -> Option<&str> {
    let table = value.as_table()?;
    table
        .get("name")
        .or_else(|| table.get("key_prefix"))?
        .as_str()
}

// ---------------------------------------------------------------------------------------------
// The document: where everything is in the text
// ---------------------------------------------------------------------------------------------

#[derive(Debug)]
struct Document {
    /// The keys above the first header, then one section per header.
    sections: Vec<Section>,
    comments: Vec<Range<usize>>,
    /// The line ending of the text's first line.
    eol: &'static str,
}

#[derive(Debug)]
struct Section {
    path: Vec<Step>,
    /// The start of the header's line; where the text starts for the first section.
    start: usize,
    /// The end of the header's line with its line ending.
    body: usize,
    entries: Vec<Entry>,
}

#[derive(Debug)]
struct Entry {
    /// The key below its section, more than one step for a dotted key.
    path: Vec<Step>,
    /// The entry's lines, with their last line ending.
    lines: Range<usize>,
    value: Node,
}

#[derive(Debug)]
struct Node {
    span: Range<usize>,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    Scalar,
    Array(Vec<Item>),
    Inline(Vec<Item>),
}

#[derive(Debug)]
struct Item {
    /// The key in an inline table; empty in an array.
    path: Vec<Step>,
    start: usize,
    value: Node,
    /// Where the comma behind it is.
    comma: Option<usize>,
}

struct Reader<'t> {
    text: &'t str,
    events: Vec<Event>,
    at: usize,
}

impl Reader<'_> {
    fn kind(&self) -> Option<EventKind> {
        self.events.get(self.at).map(Event::kind)
    }

    fn span(&self) -> Range<usize> {
        let at = self.at.min(self.events.len().saturating_sub(1));
        self.events
            .get(at)
            .map(|event| event.span().start()..event.span().end())
            .unwrap_or(0..0)
    }

    fn skip_blank(&mut self) {
        while matches!(
            self.kind(),
            Some(EventKind::Whitespace | EventKind::Newline | EventKind::Comment)
        ) {
            self.at += 1;
        }
    }

    /// Reads `a.b.c` up to what follows it.
    fn key(&mut self) -> Vec<Step> {
        let mut keys = Vec::new();
        loop {
            match self.kind() {
                Some(EventKind::SimpleKey) => {
                    let event = &self.events[self.at];
                    let span = event.span();
                    let raw = toml_parser::Raw::new_unchecked(
                        &self.text[span.start()..span.end()],
                        event.encoding(),
                        span,
                    );
                    let mut key = String::new();
                    raw.decode_key(&mut key, &mut ());
                    keys.push(Step::Key(key));
                }
                Some(EventKind::KeySep | EventKind::Whitespace) => {}
                _ => return keys,
            }
            self.at += 1;
        }
    }

    fn value(&mut self) -> Option<Node> {
        self.skip_blank();
        let start = self.span().start;
        match self.kind()? {
            EventKind::ArrayOpen => {
                let (items, end) = self.items(EventKind::ArrayClose, false)?;
                Some(Node {
                    span: start..end,
                    kind: Kind::Array(items),
                })
            }
            EventKind::InlineTableOpen => {
                let (items, end) = self.items(EventKind::InlineTableClose, true)?;
                Some(Node {
                    span: start..end,
                    kind: Kind::Inline(items),
                })
            }
            EventKind::Scalar => {
                let span = self.span();
                self.at += 1;
                Some(Node {
                    span,
                    kind: Kind::Scalar,
                })
            }
            _ => None,
        }
    }

    fn items(&mut self, close: EventKind, keyed: bool) -> Option<(Vec<Item>, usize)> {
        self.at += 1;
        let mut items: Vec<Item> = Vec::new();
        loop {
            self.skip_blank();
            let kind = self.kind()?;
            if kind == close {
                let end = self.span().end;
                self.at += 1;
                return Some((items, end));
            }
            if kind == EventKind::ValueSep {
                items.last_mut()?.comma = Some(self.span().start);
                self.at += 1;
                continue;
            }
            let start = self.span().start;
            let path = if keyed {
                let path = self.key();
                if self.kind()? != EventKind::KeyValSep {
                    return None;
                }
                self.at += 1;
                path
            } else {
                Vec::new()
            };
            let value = self.value()?;
            items.push(Item {
                path,
                start,
                value,
                comma: None,
            });
        }
    }
}

impl Document {
    fn parse(text: &str) -> Result<Self, EditError> {
        let mut events: Vec<Event> = Vec::new();
        let mut errors: Vec<toml_parser::ParseError> = Vec::new();
        let tokens = Source::new(text).lex().into_vec();
        parse_document(&tokens, &mut events, &mut errors);
        if !errors.is_empty() {
            return Err(EditError::NotToml);
        }
        let comments = events
            .iter()
            .filter(|event| event.kind() == EventKind::Comment)
            .map(|event| event.span().start()..event.span().end())
            .collect();
        let top = if text.starts_with(BOM) {
            BOM.len_utf8()
        } else {
            0
        };
        let mut document = Self {
            sections: vec![Section {
                path: Vec::new(),
                start: top,
                body: top,
                entries: Vec::new(),
            }],
            comments,
            eol: match text.find('\n') {
                Some(at) if text[..at].ends_with('\r') => "\r\n",
                _ => "\n",
            },
        };
        let mut lists: Vec<(Vec<Step>, usize)> = Vec::new();
        let mut reader = Reader {
            text,
            events,
            at: 0,
        };
        while let Some(kind) = reader.kind() {
            match kind {
                EventKind::StdTableOpen | EventKind::ArrayTableOpen => {
                    let start = line_start(text, reader.span().start, top);
                    reader.at += 1;
                    let keys = reader.key();
                    let end = reader.span().end;
                    let list = kind == EventKind::ArrayTableOpen;
                    let path = resolve(&keys, list, &mut lists);
                    document.sections.push(Section {
                        path,
                        start,
                        body: line_end(text, end),
                        entries: Vec::new(),
                    });
                    reader.at += 1;
                }
                EventKind::SimpleKey => {
                    let start = line_start(text, reader.span().start, top);
                    let path = reader.key();
                    if reader.kind() != Some(EventKind::KeyValSep) {
                        return Err(EditError::NotToml);
                    }
                    reader.at += 1;
                    let value = reader.value().ok_or(EditError::NotToml)?;
                    let lines = start..line_end(text, value.span.end);
                    if let Some(section) = document.sections.last_mut() {
                        section.entries.push(Entry { path, lines, value });
                    }
                }
                _ => reader.at += 1,
            }
        }
        Ok(document)
    }

    /// The value at `path`, when the text writes one there as a value.
    fn value(&self, path: &[Step]) -> Option<&Node> {
        self.sections.iter().find_map(|section| {
            let rest = path.strip_prefix(section.path.as_slice())?;
            section
                .entries
                .iter()
                .find_map(|entry| descend(&entry.value, rest.strip_prefix(entry.path.as_slice())?))
        })
    }

    /// The innermost inline table that would hold `path`, and how much of the path is below
    /// it.
    fn inline_holder(&self, path: &[Step]) -> Option<(&Node, usize)> {
        self.sections.iter().find_map(|section| {
            let rest = path.strip_prefix(section.path.as_slice())?;
            section
                .entries
                .iter()
                .find_map(|entry| holder(&entry.value, rest.strip_prefix(entry.path.as_slice())?))
        })
    }

    /// The end of the section's own text: where the comment lines directly above the next
    /// header start, or the end of the text.
    fn section_end(&self, text: &str, index: usize) -> usize {
        match self.sections.get(index + 1) {
            Some(next) => self.lead(text, next.start, self.sections[index].body),
            None => text.len(),
        }
    }

    /// Where the comment lines directly above the line at `start` begin.
    fn lead(&self, text: &str, start: usize, floor: usize) -> usize {
        let mut lead = start;
        while lead > floor {
            let above = line_start(text, lead - 1, floor);
            let line = text[above..lead].trim();
            if !line.starts_with('#') || !self.is_comment_line(text, above, lead) {
                break;
            }
            lead = above;
        }
        lead
    }

    /// Whether the line from `start` to `end` is a comment and nothing else, and not a line of
    /// a longer string.
    fn is_comment_line(&self, text: &str, start: usize, end: usize) -> bool {
        let first = start + (text[start..end].len() - text[start..end].trim_start().len());
        self.comments.iter().any(|comment| comment.start == first)
    }

    fn comments_in<'t>(&self, text: &'t str, range: &Range<usize>) -> Vec<&'t str> {
        self.comments
            .iter()
            .filter(|c| c.start >= range.start && c.end <= range.end)
            .map(|c| &text[c.clone()])
            .collect()
    }
}

fn descend<'d>(node: &'d Node, rest: &[Step]) -> Option<&'d Node> {
    if rest.is_empty() {
        return Some(node);
    }
    match &node.kind {
        Kind::Scalar => None,
        Kind::Array(items) => match rest {
            [Step::Index(index), rest @ ..] => descend(&items.get(*index)?.value, rest),
            _ => None,
        },
        Kind::Inline(items) => items
            .iter()
            .find_map(|item| descend(&item.value, rest.strip_prefix(item.path.as_slice())?)),
    }
}

fn holder<'d>(node: &'d Node, rest: &[Step]) -> Option<(&'d Node, usize)> {
    if rest.is_empty() {
        return None;
    }
    match &node.kind {
        Kind::Scalar => None,
        Kind::Array(items) => match rest {
            [Step::Index(index), rest @ ..] => holder(&items.get(*index)?.value, rest),
            _ => None,
        },
        Kind::Inline(items) => items
            .iter()
            .find_map(|item| holder(&item.value, rest.strip_prefix(item.path.as_slice())?))
            .or(Some((node, rest.len()))),
    }
}

/// The path a header names: below the last entry of every list it goes through.
fn resolve(keys: &[Step], list: bool, lists: &mut Vec<(Vec<Step>, usize)>) -> Vec<Step> {
    let mut path: Vec<Step> = Vec::new();
    for (index, key) in keys.iter().enumerate() {
        path.push(key.clone());
        let known = lists.iter_mut().find(|(at, _)| *at == path);
        let last = index + 1 == keys.len();
        match known {
            Some((_, count)) => {
                if last && list {
                    *count += 1;
                }
                let entry = Step::Index(*count - 1);
                path.push(entry);
            }
            None if last && list => {
                lists.push((path.clone(), 1));
                path.push(Step::Index(0));
            }
            None => {}
        }
    }
    path
}

fn line_start(text: &str, at: usize, floor: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |nl| nl + 1).max(floor)
}

fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |nl| at + nl + 1)
}

fn splice(text: &str, range: Range<usize>, with: &str) -> String {
    let mut out = String::with_capacity(text.len() + with.len());
    out.push_str(&text[..range.start]);
    out.push_str(with);
    out.push_str(&text[range.end..]);
    out
}

// ---------------------------------------------------------------------------------------------
// Writing keys and values
// ---------------------------------------------------------------------------------------------

fn key_text(key: &str) -> String {
    let bare = !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if bare {
        return key.to_string();
    }
    let mut table = Table::new();
    table.insert(key.to_string(), Value::Boolean(true));
    toml::to_string(&table)
        .ok()
        .and_then(|line| Some(line.trim_end().strip_suffix(" = true")?.to_string()))
        .unwrap_or_else(|| key.to_string())
}

fn dotted_text(path: &[Step]) -> String {
    let keys: Vec<String> = path.iter().filter_map(Step::key).map(key_text).collect();
    keys.join(".")
}

/// The keys of a new table, what it is called or what kind it is first.
fn in_order(table: &Table) -> Vec<(&String, &Value)> {
    let mut pairs: Vec<_> = table.iter().collect();
    pairs.sort_by_key(|(key, _)| !matches!(key.as_str(), "name" | "transport" | "key_prefix"));
    pairs
}

/// A value on one line.
fn value_text(value: &Value) -> String {
    match value {
        Value::Array(values) => {
            let values: Vec<String> = values.iter().map(value_text).collect();
            format!("[{}]", values.join(", "))
        }
        Value::Table(table) if table.is_empty() => "{}".to_string(),
        Value::Table(table) => {
            let pairs: Vec<String> = in_order(table)
                .into_iter()
                .map(|(key, value)| format!("{} = {}", key_text(key), value_text(value)))
                .collect();
            format!("{{ {} }}", pairs.join(", "))
        }
        Value::String(text) if text.contains(['\n', '\r']) => {
            // One line, also for a text of several.
            let mut out = String::from("\"");
            for c in text.chars() {
                match c {
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    c if c.is_control() => {
                        out.push_str(&format!("\\u{:04X}", u32::from(c)));
                    }
                    c => out.push(c),
                }
            }
            out.push('"');
            out
        }
        value => value.to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// Edits of the text
// ---------------------------------------------------------------------------------------------

fn apply_one(text: &str, edit: &Edit) -> Result<String, EditError> {
    match edit {
        Edit::Set { path, value } => match (value_at(&read(text)?, path), value) {
            // Written another way it still says so.
            (Some(there), value) if !value.is_table() && same(there, value) => Ok(text.to_string()),
            // The values that stay keep their place and their comments.
            (Some(Value::Array(there)), Value::Array(value)) => list(text, path, there, value),
            _ => set(text, path, value),
        },
        Edit::Remove { path } => remove(text, path),
        Edit::List {
            path,
            before,
            after,
        } => list(text, path, before, after),
        Edit::Entry {
            path,
            before,
            after,
            together,
        } => match value_at(&read(text)?, path) {
            Some(Value::Table(there)) => {
                let mut out = text.to_string();
                for edit in entry_edits(path, before, after, *together, there) {
                    out = apply_one(&out, &edit)?;
                }
                Ok(out)
            }
            _ => set(text, path, &Value::Table(after.clone())),
        },
    }
}

fn set(text: &str, path: &[Step], value: &Value) -> Result<String, EditError> {
    if let Value::Table(table) = value {
        let mut out = text.to_string();
        // Its own keys first: a table inside it starts a section of its own.
        let (tables, keys): (Vec<_>, Vec<_>) =
            in_order(table).into_iter().partition(|(_, v)| v.is_table());
        for (key, value) in keys.into_iter().chain(tables) {
            out = set(&out, &below(path, Step::Key(key.clone())), value)?;
        }
        return Ok(out);
    }
    let document = Document::parse(text)?;
    let written = value_text(value);
    if let Some(node) = document.value(path) {
        return Ok(splice(text, node.span.clone(), &written));
    }
    if let Some((node, depth)) = document.inline_holder(path) {
        let rest = &path[path.len() - depth..];
        return Ok(add_to_inline(&document, text, node, rest, &written));
    }
    insert_key(&document, text, path, &written)
}

/// Adds the key `rest` to the inline table `node`.
fn add_to_inline(
    document: &Document,
    text: &str,
    node: &Node,
    rest: &[Step],
    written: &str,
) -> String {
    let items = match &node.kind {
        Kind::Inline(items) => items.as_slice(),
        _ => &[],
    };
    let dotted = items
        .iter()
        .any(|item| item.path.len() > 1 && item.path.first() == rest.first());
    let body = if dotted {
        format!("{} = {written}", dotted_text(rest))
    } else {
        let mut body = written.to_string();
        for (index, step) in rest.iter().enumerate().rev() {
            body = format!("{} = {body}", key_text(step.key().unwrap_or_default()));
            if index > 0 {
                body = format!("{{ {body} }}");
            }
        }
        body
    };
    let mut parts = Parts::split(document, text, node);
    parts.append(body, document.eol, true);
    splice(text, node.span.clone(), &parts.text(document.eol))
}

/// Adds a key that is not in the text.
fn insert_key(
    document: &Document,
    text: &str,
    path: &[Step],
    written: &str,
) -> Result<String, EditError> {
    let (name, parent) = path.split_last().ok_or(EditError::Layout)?;
    let name = name.key().ok_or(EditError::Layout)?;
    // Inside an entry of a list the entry's own header is the only place.
    let entry = path
        .iter()
        .rposition(|step| matches!(step, Step::Index(_)))
        .map_or(0, |at| at + 1);
    let section = document
        .sections
        .iter()
        .position(|section| section.path == parent && !(parent.is_empty() && path.len() > 1));
    if let Some(index) = section {
        return Ok(insert_line(
            document,
            text,
            index,
            None,
            &format!("{} = {written}", key_text(name)),
        ));
    }
    // A table written with dotted keys goes on in dotted keys, in the section that has them.
    let mut dotted: Option<(usize, usize, usize)> = None;
    for (index, section) in document.sections.iter().enumerate() {
        let Some(rest) = parent.strip_prefix(section.path.as_slice()) else {
            continue;
        };
        for (at, found) in section.entries.iter().enumerate() {
            let shared = found.path[..found.path.len() - 1]
                .iter()
                .zip(rest)
                .take_while(|(a, b)| a == b)
                .count();
            let depth = section.path.len() + shared;
            if shared > 0 && dotted.is_none_or(|(_, _, best)| depth >= best) {
                dotted = Some((index, at, depth));
            }
        }
    }
    let nearest = document
        .sections
        .iter()
        .filter(|section| parent.starts_with(&section.path))
        .map(|section| section.path.len())
        .max()
        .unwrap_or(0);
    if let Some((index, at, depth)) = dotted
        && depth > nearest
    {
        let rest = &path[document.sections[index].path.len()..];
        return Ok(insert_line(
            document,
            text,
            index,
            Some(at),
            &format!("{} = {written}", dotted_text(rest)),
        ));
    }
    if entry > 0 {
        let index = document
            .sections
            .iter()
            .position(|section| section.path == path[..entry])
            .ok_or(EditError::Layout)?;
        return Ok(insert_line(
            document,
            text,
            index,
            None,
            &format!("{} = {written}", dotted_text(&path[entry..])),
        ));
    }
    let block = [
        format!("[{}]", dotted_text(parent)),
        format!("{} = {written}", key_text(name)),
    ];
    Ok(insert_block(document, text, parent, &block))
}

/// Puts `line` behind the entry `after` of a section, or behind its last one.
fn insert_line(
    document: &Document,
    text: &str,
    index: usize,
    after: Option<usize>,
    line: &str,
) -> String {
    let section = &document.sections[index];
    let neighbour = match after {
        Some(at) => section.entries.get(at),
        None => section.entries.last(),
    };
    if let Some(entry) = neighbour {
        let first = &text[entry.lines.clone()];
        let indent = &first[..first.len() - first.trim_start_matches([' ', '\t']).len()];
        return insert_lines(document, text, entry.lines.end, &format!("{indent}{line}"));
    }
    if !section.path.is_empty() {
        return insert_lines(document, text, section.body, line);
    }
    // The first key above every header: below what the file opens with, its own paragraph.
    let at = document.section_end(text, index);
    let mut lines = line.to_string();
    if at < text.len() {
        lines.push_str(document.eol);
    }
    insert_lines(document, text, at, &lines)
}

/// Puts whole lines at `at`, the start of a line or the end of the text. A text without a line
/// ending at its end keeps none.
fn insert_lines(document: &Document, text: &str, at: usize, lines: &str) -> String {
    let eol = document.eol;
    let open = at == text.len() && !text[..at].is_empty() && !text.ends_with('\n');
    let bare = text.trim_start_matches(BOM).is_empty();
    let with = if open && !bare {
        format!("{eol}{lines}")
    } else {
        format!("{lines}{eol}")
    };
    splice(text, at..at, &with)
}

/// Adds a section for `parent`: above the first section below it, else behind the last one that
/// starts with the same key, else at the end.
fn insert_block(document: &Document, text: &str, parent: &[Step], lines: &[String]) -> String {
    let sections = &document.sections;
    let child = sections
        .iter()
        .position(|s| s.path.len() > parent.len() && s.path.starts_with(parent));
    if let Some(index) = child {
        let floor = sections[index - 1].body;
        let at = document.lead(text, sections[index].start, floor);
        return block_at(document, text, at, lines);
    }
    let relative = sections
        .iter()
        .rposition(|s| !s.path.is_empty() && s.path.first() == parent.first());
    let at = match relative {
        Some(index) => document.section_end(text, index),
        None => text.len(),
    };
    block_at(document, text, at, lines)
}

/// Puts a section at `at` with an empty line on either side.
fn block_at(document: &Document, text: &str, at: usize, lines: &[String]) -> String {
    let eol = document.eol;
    let before = text[..at].trim_start_matches(BOM);
    let mut with = String::new();
    let at_end = at == text.len();
    let final_eol = before.is_empty() || before.ends_with('\n') || !at_end;
    if !before.is_empty() {
        if !before.ends_with('\n') {
            with.push_str(eol);
        }
        let last_line = before.trim_end_matches(['\n', '\r']);
        let blank = before[last_line.len()..].matches('\n').count() > 1 || last_line.is_empty();
        if !blank {
            with.push_str(eol);
        }
    }
    with.push_str(&lines.join(eol));
    if final_eol {
        with.push_str(eol);
    }
    if !at_end {
        with.push_str(eol);
    }
    splice(text, at..at, &with)
}

fn remove(text: &str, path: &[Step]) -> Result<String, EditError> {
    let mut out = text.to_string();
    while let Some(next) = remove_first(&out, path)? {
        out = next;
    }
    Ok(out)
}

/// Removes the first place that writes something of `path`.
fn remove_first(text: &str, path: &[Step]) -> Result<Option<String>, EditError> {
    let document = Document::parse(text)?;
    for (index, section) in document.sections.iter().enumerate() {
        if index > 0 && section.path.starts_with(path) {
            return Ok(Some(remove_section(&document, text, index)));
        }
        let Some(rest) = path.strip_prefix(section.path.as_slice()) else {
            continue;
        };
        for entry in &section.entries {
            if entry.path.starts_with(rest) {
                return Ok(Some(remove_entry(&document, text, entry)));
            }
            if let Some(rest) = rest.strip_prefix(entry.path.as_slice())
                && let Some((node, place)) = item_of(&entry.value, rest)
            {
                let mut parts = Parts::split(&document, text, node);
                parts.remove(place, document.eol);
                return Ok(Some(splice(
                    text,
                    node.span.clone(),
                    &parts.text(document.eol),
                )));
            }
        }
    }
    Ok(None)
}

/// The inline table with an item that writes something of `rest`, and which one.
fn item_of<'d>(node: &'d Node, rest: &[Step]) -> Option<(&'d Node, usize)> {
    match &node.kind {
        Kind::Scalar => None,
        Kind::Array(items) => match rest {
            [Step::Index(index), rest @ ..] => item_of(&items.get(*index)?.value, rest),
            _ => None,
        },
        Kind::Inline(items) => items.iter().enumerate().find_map(|(place, item)| {
            if item.path.starts_with(rest) {
                return Some((node, place));
            }
            item_of(&item.value, rest.strip_prefix(item.path.as_slice())?)
        }),
    }
}

/// Takes lines out of the text. `kept` are the comments that stay in their place.
fn cut(text: &str, lines: Range<usize>, kept: &str) -> String {
    let mut from = lines.start;
    if lines.end == text.len() && kept.is_empty() && !text.ends_with('\n') {
        // The text ends without a line ending, and goes on doing so.
        let before = &text[..from];
        from -= before.len()
            - before
                .strip_suffix("\r\n")
                .or_else(|| before.strip_suffix('\n'))
                .unwrap_or(before)
                .len();
    }
    splice(text, from..lines.end, kept)
}

fn remove_entry(document: &Document, text: &str, entry: &Entry) -> String {
    let first = &text[entry.lines.clone()];
    let indent = &first[..first.len() - first.trim_start_matches([' ', '\t']).len()];
    let ends = first.ends_with('\n');
    let mut kept: String = document
        .comments_in(text, &entry.lines)
        .iter()
        .map(|comment| format!("{indent}{comment}{}", document.eol))
        .collect();
    if !ends {
        kept.truncate(kept.trim_end_matches(['\r', '\n']).len());
    }
    cut(text, entry.lines.clone(), &kept)
}

/// Removes a section with its header and its keys. The comments in it and above it stay.
fn remove_section(document: &Document, text: &str, index: usize) -> String {
    let eol = document.eol;
    let section = &document.sections[index];
    let end = document.section_end(text, index);
    let kept = document.comments_in(text, &(section.start..end));
    let top = document.sections[0].start;
    let above = document.lead(text, section.start, top) < section.start;
    let at_end = end == text.len();
    let mut with: String = kept.iter().map(|c| format!("{c}{eol}")).collect();
    if at_end {
        if !text.ends_with('\n') {
            with.truncate(with.trim_end_matches(['\r', '\n']).len());
        }
        if with.is_empty() && !above {
            // Nor the empty lines that set it apart.
            let before = &text[..section.start];
            let content = before.trim_end_matches(['\r', '\n', ' ', '\t']);
            let from = if content.trim_start_matches(BOM).is_empty() {
                content.len()
            } else if text.ends_with('\n') {
                line_end(text, content.len())
            } else {
                content.len()
            };
            return splice(text, from.min(section.start)..end, "");
        }
    } else if !with.is_empty() || above {
        // A comment that stays is not the next section's.
        with.push_str(eol);
    }
    cut(text, section.start..end, &with)
}

// ---------------------------------------------------------------------------------------------
// Arrays and inline tables
// ---------------------------------------------------------------------------------------------

/// An array or an inline table taken apart, so its items can be moved with what belongs to
/// them.
struct Parts {
    open: char,
    close: char,
    items: Vec<Part>,
    /// Whether the last item has a comma behind it.
    trailing_comma: bool,
    /// What is between the last item and the closing bracket.
    tail: String,
}

struct Part {
    /// What is in front of the item: spaces, line endings and comment lines.
    lead: String,
    body: String,
    /// The comment behind the item on its line.
    trail: String,
}

impl Parts {
    fn split(document: &Document, text: &str, node: &Node) -> Self {
        let (items, open, close) = match &node.kind {
            Kind::Array(items) => (items.as_slice(), '[', ']'),
            Kind::Inline(items) => (items.as_slice(), '{', '}'),
            Kind::Scalar => (&[][..], '[', ']'),
        };
        let close_at = node.span.end - 1;
        let mut at = node.span.start + 1;
        let mut parts = Vec::with_capacity(items.len());
        for item in items {
            let lead = text[at..item.start].to_string();
            let (body, behind) = match item.comma {
                Some(comma) => (&text[item.start..comma], comma + 1),
                None => (&text[item.start..item.value.span.end], item.value.span.end),
            };
            let trail_end = document
                .comments
                .iter()
                .find(|comment| {
                    comment.start >= behind
                        && comment.start < close_at
                        && text[behind..comment.start]
                            .chars()
                            .all(|c| c == ' ' || c == '\t')
                })
                .map_or(behind, |comment| comment.end);
            parts.push(Part {
                lead,
                body: body.to_string(),
                trail: text[behind..trail_end].to_string(),
            });
            at = trail_end;
        }
        Self {
            open,
            close,
            trailing_comma: items.last().is_some_and(|item| item.comma.is_some()),
            items: parts,
            tail: text[at..close_at].to_string(),
        }
    }

    fn append(&mut self, body: String, eol: &str, spaced: bool) {
        let lead = match self.items.last() {
            Some(last) => match last.lead.rfind('\n') {
                Some(nl) => {
                    let indent = last.lead[nl + 1..].to_string();
                    let indent = &indent[..indent.len() - indent.trim_start().len()];
                    format!("{eol}{indent}")
                }
                None => " ".to_string(),
            },
            None if spaced => {
                if self.tail.is_empty() {
                    self.tail = " ".to_string();
                }
                " ".to_string()
            }
            None => {
                if !self.tail.contains(['\n', '#']) {
                    self.tail.clear();
                }
                String::new()
            }
        };
        self.items.push(Part {
            lead,
            body,
            trail: String::new(),
        });
    }

    fn remove(&mut self, place: usize, eol: &str) {
        let removed = self.items.remove(place);
        let mut kept: Vec<String> = Vec::new();
        for text in [&removed.lead, &removed.body, &removed.trail] {
            kept.extend(comments_of(text));
        }
        let (next, is_tail) = match self.items.get_mut(place) {
            Some(next) => (&mut next.lead, false),
            None => (&mut self.tail, true),
        };
        if kept.is_empty() {
            if place == 0 && !is_tail && next.trim().is_empty() && !next.contains('\n') {
                *next = removed.lead;
            }
            return;
        }
        let indent = removed
            .lead
            .rfind('\n')
            .map(|nl| &removed.lead[nl + 1..])
            .filter(|indent| indent.trim().is_empty())
            .unwrap_or("  ");
        let mut lead: String = kept.iter().map(|c| format!("{eol}{indent}{c}")).collect();
        if !next.starts_with(['\r', '\n']) {
            lead.push_str(eol);
            if !is_tail {
                lead.push_str(indent);
            }
        }
        lead.push_str(next.trim_start_matches([' ', '\t']));
        *next = lead;
    }

    /// Puts the items in the order `order` names them in.
    fn reorder(&mut self, order: &[usize]) {
        let plain: Vec<Option<String>> = self
            .items
            .iter()
            .map(|item| item.lead.trim().is_empty().then(|| item.lead.clone()))
            .collect();
        let mut old: Vec<Option<Part>> = std::mem::take(&mut self.items)
            .into_iter()
            .map(Some)
            .collect();
        for (slot, from) in order.iter().enumerate() {
            if let Some(mut part) = old.get_mut(*from).and_then(Option::take) {
                // Spaces belong to the place, comments to the item.
                if part.lead.trim().is_empty()
                    && let Some(Some(lead)) = plain.get(slot)
                {
                    part.lead.clone_from(lead);
                }
                self.items.push(part);
            }
        }
    }

    fn text(&self, eol: &str) -> String {
        let mut out = String::from(self.open);
        // A comment runs to the end of its line: whatever comes next starts a new one.
        let mut in_comment = false;
        let mut push = |text: &str, comment: bool| {
            if text.is_empty() {
                return;
            }
            if in_comment && !text.starts_with(['\r', '\n']) {
                out.push_str(eol);
            }
            in_comment = comment;
            out.push_str(text);
        };
        for (index, item) in self.items.iter().enumerate() {
            push(&item.lead, false);
            push(&item.body, false);
            if index + 1 < self.items.len() || self.trailing_comma {
                push(",", false);
            }
            push(&item.trail, true);
        }
        push(&self.tail, false);
        push(self.close.encode_utf8(&mut [0; 4]), false);
        out
    }
}

/// The comments in a piece of an array.
fn comments_of(text: &str) -> Vec<String> {
    let mut events: Vec<Event> = Vec::new();
    // Read as the inside of an array, which is where the piece is from.
    let wrapped = format!("k = [{text}\n]");
    let tokens = Source::new(&wrapped).lex().into_vec();
    parse_document(&tokens, &mut events, &mut ());
    events
        .iter()
        .filter(|event| event.kind() == EventKind::Comment)
        .map(|event| wrapped[event.span().start()..event.span().end()].to_string())
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Lists
// ---------------------------------------------------------------------------------------------

fn list(text: &str, path: &[Step], before: &[Value], after: &[Value]) -> Result<String, EditError> {
    let table = read(text)?;
    let current = match value_at(&table, path) {
        Some(Value::Array(current)) => current.clone(),
        Some(_) => return Err(EditError::Layout),
        None => Vec::new(),
    };
    let merged = merge(before, &current, after);
    if merged.is_empty() {
        return if current.is_empty() {
            Ok(text.to_string())
        } else {
            remove(text, path)
        };
    }
    let mut out = text.to_string();
    // The entries that stay are changed where they stand.
    for entry in &merged {
        let Some(at) = entry.from else { continue };
        let old = &current[at];
        if same(old, &entry.value) {
            continue;
        }
        let place = below(path, Step::Index(at));
        out = match (old, &entry.value) {
            (Value::Table(old), Value::Table(new)) => {
                let mut out = out;
                for edit in differences(&place, old, new, &|_| None) {
                    out = apply_one(&out, &edit)?;
                }
                out
            }
            (_, new) => replace_item(&out, &place, new)?,
        };
    }
    let document = Document::parse(&out)?;
    if let Some(node) = document.value(path) {
        return Ok(arrange_inline(&document, &out, node, &merged));
    }
    let headers = document
        .sections
        .iter()
        .any(|s| s.path.len() > path.len() && s.path.starts_with(path));
    let tables = merged.iter().all(|entry| entry.value.is_table());
    if !headers && (!tables || document.inline_holder(path).is_some()) {
        let values: Vec<Value> = merged.into_iter().map(|entry| entry.value).collect();
        return set(&out, path, &Value::Array(values));
    }
    arrange_headers(&out, path, current.len(), &merged)
}

fn replace_item(text: &str, place: &[Step], value: &Value) -> Result<String, EditError> {
    let document = Document::parse(text)?;
    let node = document.value(place).ok_or(EditError::Layout)?;
    Ok(splice(text, node.span.clone(), &value_text(value)))
}

/// Where each kept entry is once the removed ones are gone and the new ones stand at the end,
/// in the order they are to have.
fn order_of(count: usize, merged: &[Merged]) -> (Vec<usize>, Vec<usize>) {
    let kept: Vec<usize> = (0..count)
        .filter(|at| merged.iter().any(|entry| entry.from == Some(*at)))
        .collect();
    let gone = (0..count).filter(|at| !kept.contains(at)).collect();
    let mut added = kept.len();
    let order = merged
        .iter()
        .map(|entry| match entry.from {
            Some(at) => kept.iter().position(|k| *k == at).unwrap_or(0),
            None => {
                added += 1;
                added - 1
            }
        })
        .collect();
    (gone, order)
}

fn arrange_inline(document: &Document, text: &str, node: &Node, merged: &[Merged]) -> String {
    let mut parts = Parts::split(document, text, node);
    let (gone, order) = order_of(parts.items.len(), merged);
    for entry in merged.iter().filter(|entry| entry.from.is_none()) {
        parts.append(value_text(&entry.value), document.eol, false);
    }
    for at in gone.into_iter().rev() {
        parts.remove(at, document.eol);
    }
    if order.windows(2).any(|pair| pair[0] > pair[1]) {
        parts.reorder(&order);
    }
    splice(text, node.span.clone(), &parts.text(document.eol))
}

fn arrange_headers(
    text: &str,
    path: &[Step],
    count: usize,
    merged: &[Merged],
) -> Result<String, EditError> {
    let (gone, order) = order_of(count, merged);
    let mut out = text.to_string();
    let added = merged.iter().filter(|entry| entry.from.is_none());
    for (there, entry) in (count..).zip(added) {
        let mut lines = vec![format!("[[{}]]", dotted_text(path))];
        if let Value::Table(table) = &entry.value {
            for (key, value) in in_order(table) {
                lines.push(format!("{} = {}", key_text(key), value_text(value)));
            }
        }
        let document = Document::parse(&out)?;
        let last = there
            .checked_sub(1)
            .and_then(|last| chunk(&document, &out, &below(path, Step::Index(last))));
        out = match last {
            Some(last) => {
                let at = last.end;
                let eol = document.eol;
                splice(&out, at..at, &format!("{eol}{eol}{}", lines.join(eol)))
            }
            None => insert_block(&document, &out, path, &lines),
        };
    }
    for at in gone.into_iter().rev() {
        let entry = below(path, Step::Index(at));
        let document = Document::parse(&out)?;
        // From the last one up, so the entry that takes its place is not taken for it.
        for index in (1..document.sections.len()).rev() {
            if document.sections[index].path.starts_with(&entry) {
                out = remove_section(&Document::parse(&out)?, &out, index);
            }
        }
    }
    if order.windows(2).any(|pair| pair[0] > pair[1]) {
        let document = Document::parse(&out)?;
        let chunks: Vec<Range<usize>> = (0..order.len())
            .map(|at| chunk(&document, &out, &below(path, Step::Index(at))))
            .collect::<Option<_>>()
            .ok_or(EditError::Layout)?;
        let texts: Vec<String> = order
            .iter()
            .map(|from| out[chunks[*from].clone()].to_string())
            .collect();
        for (slot, text) in chunks.iter().zip(texts).rev() {
            out = splice(&out, slot.clone(), &text);
        }
    }
    Ok(out)
}

/// The text of one entry of a list of `[[…]]` sections: from the comment lines directly above
/// its header to its last line, without the line ending.
fn chunk(document: &Document, text: &str, entry: &[Step]) -> Option<Range<usize>> {
    let first = document.sections.iter().position(|s| s.path == entry)?;
    let mut last = first;
    while document
        .sections
        .get(last + 1)
        .is_some_and(|s| s.path.starts_with(entry))
    {
        last += 1;
    }
    let floor = document.sections[first - 1].body;
    let start = document.lead(text, document.sections[first].start, floor);
    let end = document.section_end(text, last);
    let end = start
        + text[start..end]
            .trim_end_matches(['\r', '\n', ' ', '\t'])
            .len();
    Some(start..end)
}

#[cfg(test)]
#[path = "config_edit_tests.rs"]
mod tests;
