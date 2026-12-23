//! The symbols of the focused file as both frontends list them: the rows, the filter typed
//! above them, the cursor, and the symbol the reader is in. The terminal app shows them in its
//! `AST Symbols` tab, flat, the desktop app under its list of files, as a tree.
//!
//! The list is built from symbols that were already extracted: the outline of a whole file in
//! Source view and the changed symbols in Diff view ([`SymbolList::show_outline`],
//! [`SymbolList::show_changed`]), or both at once ([`SymbolList::show_file`]). Filtering only walks those rows: it never
//! reads or parses the file again. The frontends draw [`SymbolList::rows`], which holds one
//! index per visible row, so a renderer builds the rows in its viewport and nothing else.

use std::ops::Range;

use crate::ast::{AstLanguage, AstSymbol, ChangedSymbol, SymbolChangeKind, SymbolKind};
use crate::store::DiffSide;
use crate::symbol_tree::SymbolTree;

/// Finds `needle` in `haystack` without regard to case and returns the char indices of
/// `haystack` that matched, or `None` when it does not match.
///
/// A contiguous occurrence wins. Otherwise the chars of `needle` have to appear in order with
/// anything between them (`rws` finds `ReviewWorkspace`). An empty needle matches everything
/// and highlights nothing.
pub fn fuzzy_positions(haystack: &str, needle: &str) -> Option<Vec<usize>> {
    let hay: Vec<char> = haystack.chars().collect();
    let needle: Vec<char> = needle.chars().collect();
    if needle.is_empty() {
        return Some(Vec::new());
    }
    if needle.len() > hay.len() {
        return None;
    }
    let same = |a: char, b: char| a == b || a.to_lowercase().eq(b.to_lowercase());

    for start in 0..=hay.len() - needle.len() {
        if needle
            .iter()
            .enumerate()
            .all(|(i, n)| same(hay[start + i], *n))
        {
            return Some((start..start + needle.len()).collect());
        }
    }

    let mut positions = Vec::with_capacity(needle.len());
    let mut wanted = needle.iter();
    let mut next = wanted.next();
    for (i, ch) in hay.iter().enumerate() {
        let Some(n) = next else { break };
        if same(*ch, *n) {
            positions.push(i);
            next = wanted.next();
        }
    }
    next.is_none().then_some(positions)
}

/// Whether [`fuzzy_positions`] finds `needle` in `haystack`, without building the positions:
/// a contiguous occurrence is also an occurrence in order, so one walk over `haystack` answers
/// it. For lists that only need to know which entries match.
pub fn fuzzy_matches(haystack: &str, needle: &str) -> bool {
    let mut wanted = needle.chars();
    let Some(mut next) = wanted.next() else {
        return true;
    };
    for ch in haystack.chars() {
        if ch == next || ch.to_lowercase().eq(next.to_lowercase()) {
            match wanted.next() {
                Some(n) => next = n,
                None => return true,
            }
        }
    }
    false
}

/// One symbol of the list, whichever view it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolItem {
    pub kind: SymbolKind,
    /// How the symbol changed. `None` in the outline of a whole file and for a symbol of the
    /// tree that did not.
    pub change: Option<SymbolChangeKind>,
    pub name: String,
    /// First line of the symbol in the old version of the file, when it exists there.
    pub old_line: Option<u32>,
    /// First line of the symbol in the new version of the file (the only version of an
    /// outline), when it exists there.
    pub new_line: Option<u32>,
    /// Last line of the symbol in the new version. Known for the symbols of an outline only.
    pub end_line: Option<u32>,
    /// Last line of the symbol in the old version, for one that changed or was removed.
    pub old_end_line: Option<u32>,
    /// The type, module or namespace the symbol is a member of (`AstSymbol::container`).
    pub container: Option<String>,
    /// How many symbols enclose this one (`AstSymbol::depth`).
    pub depth: u32,
}

impl SymbolItem {
    pub(crate) fn outline(symbol: &AstSymbol) -> Self {
        Self {
            kind: symbol.kind,
            change: None,
            name: symbol.name.clone(),
            old_line: None,
            new_line: Some(symbol.start_line),
            end_line: Some(symbol.end_line),
            old_end_line: None,
            container: symbol.container.clone(),
            depth: symbol.depth,
        }
    }

    pub(crate) fn changed(symbol: &ChangedSymbol) -> Self {
        Self {
            kind: symbol.kind,
            change: Some(symbol.change),
            name: symbol.name.clone(),
            old_line: symbol.old_line,
            new_line: symbol.new_line,
            end_line: None,
            old_end_line: symbol.old_end_line,
            container: symbol.container.clone(),
            depth: symbol.depth,
        }
    }

    /// Where activating the row goes: the symbol's first line on the new side, or on the old
    /// side for a symbol that was removed.
    pub fn target(&self) -> Option<(DiffSide, u32)> {
        self.new_line
            .map(|line| (DiffSide::New, line))
            .or_else(|| self.old_line.map(|line| (DiffSide::Old, line)))
    }

    /// The line shown at the end of the row (`L42`), empty when the symbol has none.
    pub fn line_label(&self) -> String {
        self.target()
            .map(|(_, line)| format!("L{line}"))
            .unwrap_or_default()
    }

    fn line_on(&self, side: DiffSide) -> Option<u32> {
        match side {
            DiffSide::Old => self.old_line,
            DiffSide::New => self.new_line,
        }
    }

    fn end_on(&self, side: DiffSide) -> Option<u32> {
        match side {
            DiffSide::Old => self.old_end_line,
            DiffSide::New => self.end_line,
        }
    }
}

/// A visible row: a symbol that passed the filter, or in a tree one that such a symbol is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolRow {
    /// Index of the symbol in [`SymbolList::items`]. It stays the same while the filter
    /// changes, so it is what a frontend keys the row with.
    pub item: usize,
    /// Char indices of the symbol's name that the filter matched, in ascending order.
    pub matched: Vec<usize>,
    /// The symbol did not pass the filter. It shows where the ones inside it belong.
    pub context: bool,
}

impl SymbolRow {
    /// The matched chars as byte ranges of `name`, neighbours joined, for a frontend that
    /// styles text by byte range.
    pub fn matched_ranges(&self, name: &str) -> Vec<Range<usize>> {
        let mut ranges: Vec<Range<usize>> = Vec::new();
        let mut matched = self.matched.iter().copied().peekable();
        for (index, (start, ch)) in name.char_indices().enumerate() {
            if matched.next_if_eq(&index).is_none() {
                continue;
            }
            let end = start + ch.len_utf8();
            match ranges.last_mut() {
                Some(last) if last.end == start => last.end = end,
                _ => ranges.push(start..end),
            }
        }
        ranges
    }
}

/// Which symbols the list holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SymbolSource {
    /// No file is focused.
    #[default]
    None,
    /// Every symbol of the file (Source view).
    Outline,
    /// The symbols the diff touches (Diff view).
    Changed,
    /// Every symbol of the file as a tree, with what changed marked and what was removed.
    File,
}

/// The symbols of the focused file, the filter, and the cursor.
#[derive(Clone, Debug, Default)]
pub struct SymbolList {
    path: Option<String>,
    source: SymbolSource,
    items: Vec<SymbolItem>,
    /// Per item, whether it shows under the symbol it is a member of: the nearest row above it
    /// at a lower depth is one level up and is its container (see [`nested_under_container`]).
    nested: Vec<bool>,
    /// Per item of a tree, the item it is inside of. Empty when the list is flat.
    parents: Vec<Option<usize>>,
    /// The file of the tree is a changed one, so its symbols can be narrowed to what changed.
    is_changed_file: bool,
    /// The reader asked for all symbols of that file.
    whole_file: bool,
    query: String,
    rows: Vec<SymbolRow>,
    /// How many rows passed the filter.
    matches: usize,
    /// How many there would be without the filter.
    listable: usize,
    /// How many symbols of the whole file the filter finds, when it finds none that changed.
    matches_elsewhere: usize,
    cursor: usize,
    revision: u64,
}

impl SymbolList {
    /// Shows the outline of the whole file at `path` (Source view).
    pub fn show_outline(&mut self, path: &str, symbols: &[AstSymbol]) {
        let items = symbols.iter().map(SymbolItem::outline).collect();
        self.replace(path, SymbolSource::Outline, items, Vec::new());
    }

    /// Shows the changed symbols of the file at `path` (Diff view).
    pub fn show_changed(&mut self, path: &str, symbols: &[ChangedSymbol]) {
        let items = symbols.iter().map(SymbolItem::changed).collect();
        self.replace(path, SymbolSource::Changed, items, Vec::new());
    }

    /// Shows the symbols of the file at `path` as a tree. `changed` is what the review changed
    /// among them, `None` for a file it does not change. A changed file opens on those.
    pub fn show_file(
        &mut self,
        path: &str,
        outline: &[AstSymbol],
        changed: Option<&[ChangedSymbol]>,
    ) {
        let tree = SymbolTree::of(outline, changed.unwrap_or_default());
        self.is_changed_file = changed.is_some();
        if self.path.as_deref() != Some(path) {
            self.whole_file = false;
        }
        self.replace(path, SymbolSource::File, tree.items, tree.parents);
    }

    /// Whether the tree can be narrowed to what changed ([`Self::set_changed_only`]).
    pub fn is_changed_file(&self) -> bool {
        self.is_changed_file
    }

    /// Whether the tree shows only what changed.
    pub fn changed_only(&self) -> bool {
        self.is_changed_file && !self.whole_file
    }

    /// Shows what changed in the file, or all its symbols. The cursor stays on its symbol while
    /// that shows.
    pub fn set_changed_only(&mut self, changed_only: bool) {
        if self.is_changed_file && self.whole_file == changed_only {
            let item = self.rows.get(self.cursor).map(|row| row.item);
            self.whole_file = !changed_only;
            self.refilter();
            if !item.is_some_and(|item| self.select_item(item)) {
                self.cursor = self.first_match();
            }
        }
    }

    /// Empties the list: no file is focused.
    pub fn clear(&mut self) {
        *self = Self {
            revision: self.revision.wrapping_add(1),
            ..Self::default()
        };
    }

    /// Another file clears the filter. The same file loaded again (a reload, more context, the
    /// other view) keeps it, and keeps the cursor when the rows are still the same kind.
    fn replace(
        &mut self,
        path: &str,
        source: SymbolSource,
        items: Vec<SymbolItem>,
        parents: Vec<Option<usize>>,
    ) {
        let same_file = self.path.as_deref() == Some(path);
        if !same_file {
            self.query.clear();
            self.path = Some(path.to_string());
        }
        let same_rows = same_file && self.source == source;
        self.source = source;
        self.nested = nested_under_container(&items);
        self.items = items;
        self.parents = parents;
        self.refilter();
        if !same_rows {
            self.cursor = self.first_match();
        }
    }

    /// The file the symbols belong to.
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    pub fn source(&self) -> SymbolSource {
        self.source
    }

    /// Every symbol of the file, filtered or not.
    pub fn items(&self) -> &[SymbolItem] {
        &self.items
    }

    /// The rows that pass the filter, in the order of the file.
    pub fn rows(&self) -> &[SymbolRow] {
        &self.rows
    }

    /// A number that changes whenever the rows may have: a renderer that keeps rows between
    /// frames knows from it when to look again.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// How many steps a visible row is indented: one per symbol around it, at most
    /// [`MAX_INDENT`]. In a tree those always show. A filtered flat list is not indented,
    /// because the symbols around a match may not be shown, and neither is a member whose type
    /// is not the row it would hang under (a removed member placed among the members of another
    /// type in Diff view, a member whose type did not change); [`Self::qualifier`] names its
    /// container instead.
    pub fn indent(&self, row: usize) -> usize {
        if self.source == SymbolSource::File {
            return self
                .item(row)
                .map_or(0, |item| (item.depth as usize).min(MAX_INDENT));
        }
        if self.is_filtered() {
            return 0;
        }
        let Some(item) = self.rows.get(row).map(|r| r.item) else {
            return 0;
        };
        if !self.nested.get(item).copied().unwrap_or(false) {
            return 0;
        }
        (self.items[item].depth as usize).min(MAX_INDENT)
    }

    /// What a row shows before the name so a member is not cut off from its type: the container
    /// and the language's separator (`Pricer::`, `Invoice.`). Every member in a filtered list,
    /// and a member that is not indented under its type in an unfiltered one; `None` where
    /// indentation shows the nesting, and for a symbol at the top level. In a tree, only a
    /// member whose type the file does not have.
    pub fn qualifier(&self, row: usize) -> Option<String> {
        let item = self.rows.get(row)?.item;
        let shows_nesting = match self.source {
            SymbolSource::File => self.parents[item].is_some(),
            _ => !self.is_filtered() && self.nested.get(item).copied().unwrap_or(true),
        };
        if shows_nesting {
            return None;
        }
        let container = self.items[item].container.as_deref()?;
        let separator = match self.path.as_deref().and_then(AstLanguage::from_path) {
            Some(AstLanguage::Rust | AstLanguage::C | AstLanguage::Cpp) => "::",
            _ => ".",
        };
        Some(format!("{container}{separator}"))
    }

    /// The row of what the symbol of `row` is inside of, in a tree.
    pub fn parent_row(&self, row: usize) -> Option<usize> {
        let parent = (*self.parents.get(self.rows.get(row)?.item)?)?;
        self.rows.binary_search_by_key(&parent, |r| r.item).ok()
    }

    /// The symbol of a visible row.
    pub fn item(&self, row: usize) -> Option<&SymbolItem> {
        self.rows.get(row).and_then(|r| self.items.get(r.item))
    }

    /// The filter as typed.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Whether a filter narrows the list.
    pub fn is_filtered(&self) -> bool {
        !self.query.trim().is_empty()
    }

    /// Sets the filter and puts the cursor on the first match. The same text again changes
    /// nothing, so a frontend may call this on every frame of a text field.
    pub fn set_query(&mut self, query: &str) {
        if self.query == query {
            return;
        }
        self.query = query.to_string();
        self.refilter();
        self.cursor = self.first_match();
    }

    /// The first row that is not only there for what is inside it.
    fn first_match(&self) -> usize {
        self.rows.iter().position(|row| !row.context).unwrap_or(0)
    }

    fn refilter(&mut self) {
        let (kind, text) = split_kind_prefix(self.query.trim());
        let changed_only = self.changed_only();
        self.matches_elsewhere = 0;
        let mut found: Vec<Option<SymbolRow>> = self
            .items
            .iter()
            .enumerate()
            .map(|(item, symbol)| {
                if kind.is_some_and(|kind| symbol.kind != kind) {
                    return None;
                }
                let matched = fuzzy_positions(&symbol.name, text)?;
                if changed_only && symbol.change.is_none() {
                    self.matches_elsewhere += 1;
                    return None;
                }
                Some(SymbolRow {
                    item,
                    matched,
                    context: false,
                })
            })
            .collect();
        self.matches = found.iter().flatten().count();
        self.listable = match changed_only {
            true => self.items.iter().filter(|i| i.change.is_some()).count(),
            false => self.items.len(),
        };
        // A symbol comes before what is inside it, so from the end up each parent is there by
        // the time its own is looked for.
        for item in (0..self.parents.len()).rev() {
            if let Some(parent) = self.parents[item]
                && found[item].is_some()
                && found[parent].is_none()
            {
                found[parent] = Some(SymbolRow {
                    item: parent,
                    matched: Vec::new(),
                    context: true,
                });
            }
        }
        self.rows = found.into_iter().flatten().collect();
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
        self.revision = self.revision.wrapping_add(1);
    }

    /// The row the cursor is on. Always a valid row unless the list is empty.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn set_cursor(&mut self, row: usize) {
        self.cursor = row.min(self.rows.len().saturating_sub(1));
    }

    /// Moves the cursor by `delta` rows, stopping at either end.
    pub fn move_cursor(&mut self, delta: isize) {
        self.set_cursor(self.cursor.saturating_add_signed(delta));
    }

    /// The symbol under the cursor.
    pub fn selected(&self) -> Option<&SymbolItem> {
        self.item(self.cursor)
    }

    /// Puts the cursor on the row of the symbol at `item`, if the filter shows it.
    pub fn select_item(&mut self, item: usize) -> bool {
        match self.rows.binary_search_by_key(&item, |row| row.item) {
            Ok(row) => {
                self.cursor = row;
                true
            }
            Err(_) => false,
        }
    }

    /// The visible row of the symbol the reader is in, for a reading position at `line` on
    /// `side`. `None` when that symbol is filtered out or the position is in no symbol. In a
    /// tree, the innermost one around the position that shows.
    pub fn current_row(&self, side: DiffSide, line: u32) -> Option<usize> {
        let mut item = self.current_item(side, line)?;
        loop {
            if let Ok(row) = self.rows.binary_search_by_key(&item, |row| row.item) {
                return Some(row);
            }
            item = (*self.parents.get(item)?)?;
        }
    }

    /// The symbol the reader is in. An outline and a tree know where each symbol ends, so it is
    /// the innermost symbol around the line. A changed symbol carries only its first line, so in
    /// Diff view it is the last one that starts at or above the line on that side.
    fn current_item(&self, side: DiffSide, line: u32) -> Option<usize> {
        match self.source {
            SymbolSource::None => None,
            SymbolSource::Outline if side != DiffSide::New => None,
            SymbolSource::Outline | SymbolSource::File => self
                .items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| {
                    let start = item.line_on(side)?;
                    let end = item.end_on(side)?;
                    (start <= line && line <= end).then_some((start, index))
                })
                // The symbol that starts last is the innermost one; among symbols that
                // start on the same line, the first listed is.
                .max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)))
                .map(|(_, index)| index),
            SymbolSource::Changed => self
                .items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| {
                    let start = item.line_on(side)?;
                    (start <= line).then_some((start, index))
                })
                .max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)))
                .map(|(_, index)| index),
        }
    }

    /// What to say instead of an empty list, or `None` when there are rows to show.
    pub fn empty_message(&self) -> Option<String> {
        if !self.rows.is_empty() {
            return None;
        }
        if self.changed_only() && !self.items.is_empty() {
            return Some(self.nothing_changed_message());
        }
        Some(if !self.items.is_empty() {
            format!("No symbols match \"{}\".", self.query.trim())
        } else {
            match self.source {
                SymbolSource::None => "No file is focused.".to_string(),
                SymbolSource::Outline => "No AST symbols in this file.".to_string(),
                SymbolSource::Changed => "No changed AST symbols in this file.".to_string(),
                SymbolSource::File => "No symbols in this file.".to_string(),
            }
        })
    }

    /// Why nothing shows of a changed file that is narrowed to what changed, and what the whole
    /// file has.
    fn nothing_changed_message(&self) -> String {
        let query = self.query.trim();
        match (self.is_filtered(), self.matches_elsewhere) {
            (false, count) => format!("No symbol changed. The file has {count}."),
            (true, 0) => format!("No symbol of the file matches \"{query}\"."),
            (true, 1) => {
                format!("No changed symbol matches \"{query}\". 1 in the whole file does.")
            }
            (true, count) => {
                format!("No changed symbol matches \"{query}\". {count} in the whole file do.")
            }
        }
    }

    /// How many symbols the whole file has for the filter, when none that changed passes it.
    pub fn matches_elsewhere(&self) -> usize {
        if self.rows.is_empty() {
            self.matches_elsewhere
        } else {
            0
        }
    }

    /// `3 of 120` while a filter narrows the list, for the filter row.
    pub fn match_count_label(&self) -> Option<String> {
        self.is_filtered()
            .then(|| format!("{} of {}", self.matches, self.listable))
    }
}

/// Splits a leading `kind:` off a filter (`fn:parse`), where the kind is one of the labels the
/// rows show. Anything else before a colon is part of the text to match.
fn split_kind_prefix(query: &str) -> (Option<SymbolKind>, &str) {
    let Some((prefix, rest)) = query.split_once(':') else {
        return (None, query);
    };
    let prefix = prefix.trim();
    match ALL_KINDS
        .iter()
        .find(|kind| kind.short_label().eq_ignore_ascii_case(prefix))
    {
        Some(kind) => (Some(*kind), rest.trim()),
        None => (None, query),
    }
}

/// Which items show under the row they would hang under. An item at depth `d > 0` does when the
/// nearest item above it at a lower depth is at `d - 1` and is its container: its name holds
/// the container's name (`impl Display for Invoice` holds `Invoice`), or the item has no
/// container to compare (a function nested in a function). Top-level items count as nested:
/// they need no qualifier. One pass with a stack of the open parents.
fn nested_under_container(items: &[SymbolItem]) -> Vec<bool> {
    let mut open: Vec<&SymbolItem> = Vec::new();
    items
        .iter()
        .map(|item| {
            while open.last().is_some_and(|p| p.depth >= item.depth) {
                open.pop();
            }
            let nested = item.depth == 0
                || open.last().is_some_and(|parent| {
                    parent.depth + 1 == item.depth
                        && item
                            .container
                            .as_deref()
                            .is_none_or(|c| parent.name.contains(c))
                });
            open.push(item);
            nested
        })
        .collect()
}

/// The deepest indentation a row gets; deeper symbols line up with it, so a narrow side panel
/// keeps room for names.
pub const MAX_INDENT: usize = 4;

const ALL_KINDS: [SymbolKind; 19] = [
    SymbolKind::Function,
    SymbolKind::Method,
    SymbolKind::Struct,
    SymbolKind::Enum,
    SymbolKind::Trait,
    SymbolKind::Interface,
    SymbolKind::Class,
    SymbolKind::Impl,
    SymbolKind::Module,
    SymbolKind::Const,
    SymbolKind::TypeAlias,
    SymbolKind::Test,
    SymbolKind::Macro,
    SymbolKind::Variant,
    SymbolKind::Field,
    SymbolKind::Variable,
    SymbolKind::Constructor,
    SymbolKind::Destructor,
    SymbolKind::Property,
];

#[cfg(test)]
mod tests {
    use super::*;

    fn outline(name: &str, kind: SymbolKind, start: u32, end: u32) -> AstSymbol {
        AstSymbol {
            name: name.to_string(),
            kind,
            start_line: start,
            end_line: end,
            signature: None,
            container: None,
            doc_comment: None,
            depth: 0,
        }
    }

    fn changed(
        name: &str,
        change: SymbolChangeKind,
        old_line: Option<u32>,
        new_line: Option<u32>,
    ) -> ChangedSymbol {
        ChangedSymbol {
            name: name.to_string(),
            kind: SymbolKind::Function,
            change,
            old_line,
            new_line,
            signature: None,
            container: None,
            depth: 0,
            old_end_line: None,
        }
    }

    fn pricing_outline() -> Vec<AstSymbol> {
        vec![
            outline("PricingEngine", SymbolKind::Struct, 3, 6),
            outline("PricingEngine", SymbolKind::Impl, 8, 40),
            outline("calculate_total", SymbolKind::Method, 9, 20),
            outline("apply_discount", SymbolKind::Method, 22, 39),
            outline("round_cents", SymbolKind::Function, 42, 44),
        ]
    }

    fn names(list: &SymbolList) -> Vec<&str> {
        (0..list.rows().len())
            .map(|row| list.item(row).unwrap().name.as_str())
            .collect()
    }

    #[test]
    fn fuzzy_positions_prefers_a_contiguous_match_and_ignores_case() {
        assert_eq!(
            fuzzy_positions("apply_discount", "DISC"),
            Some(vec![6, 7, 8, 9])
        );
        // `ct` occurs contiguously nowhere: the chars are found in order instead.
        assert_eq!(
            fuzzy_positions("calculate_total", "ctt"),
            Some(vec![0, 7, 10])
        );
        // The first char that fits is taken: the `w` of `Review`, not the `W` of `Workspace`.
        assert_eq!(
            fuzzy_positions("ReviewWorkspace", "rws"),
            Some(vec![0, 5, 10])
        );
        assert_eq!(fuzzy_positions("round", "rx"), None);
        assert_eq!(fuzzy_positions("ab", "abc"), None);
        assert_eq!(fuzzy_positions("anything", ""), Some(Vec::new()));
        // Positions are char indices, also behind a char that is several bytes long.
        assert_eq!(fuzzy_positions("größe_max", "max"), Some(vec![6, 7, 8]));
    }

    #[test]
    fn fuzzy_matches_agrees_with_fuzzy_positions() {
        let names = [
            "apply_discount",
            "calculate_total",
            "ReviewWorkspace",
            "größe_max",
            "",
        ];
        let needles = [
            "",
            "a",
            "DISC",
            "ctt",
            "rws",
            "max",
            "xyz",
            "apply_discountx",
            "ß",
            "tl",
        ];
        for name in names {
            for needle in needles {
                assert_eq!(
                    fuzzy_matches(name, needle),
                    fuzzy_positions(name, needle).is_some(),
                    "{name:?} / {needle:?}"
                );
            }
        }
    }

    #[test]
    fn every_symbol_kind_can_be_a_filter_prefix() {
        // Fails to compile when a kind is added, as a reminder to add it to `ALL_KINDS`.
        fn listed(kind: SymbolKind) -> bool {
            match kind {
                SymbolKind::Function
                | SymbolKind::Method
                | SymbolKind::Struct
                | SymbolKind::Enum
                | SymbolKind::Trait
                | SymbolKind::Interface
                | SymbolKind::Class
                | SymbolKind::Impl
                | SymbolKind::Module
                | SymbolKind::Const
                | SymbolKind::TypeAlias
                | SymbolKind::Test
                | SymbolKind::Macro
                | SymbolKind::Variant
                | SymbolKind::Field
                | SymbolKind::Variable
                | SymbolKind::Constructor
                | SymbolKind::Destructor
                | SymbolKind::Property => ALL_KINDS.contains(&kind),
            }
        }
        assert!(ALL_KINDS.iter().all(|kind| listed(*kind)));
        for (index, kind) in ALL_KINDS.iter().enumerate() {
            assert!(
                !ALL_KINDS[..index].contains(kind),
                "{kind:?} is listed twice"
            );
            let query = format!("{}:", kind.short_label());
            assert_eq!(split_kind_prefix(&query), (Some(*kind), ""));
        }
    }

    #[test]
    fn filter_narrows_rows_in_file_order_and_reports_matched_chars() {
        let mut list = SymbolList::default();
        list.show_outline("src/pricing.rs", &pricing_outline());
        assert_eq!(list.rows().len(), 5);
        assert!(!list.is_filtered());
        assert_eq!(list.match_count_label(), None);

        list.set_query("pri");
        assert_eq!(names(&list), ["PricingEngine", "PricingEngine"]);
        assert_eq!(list.rows()[0].item, 0);
        assert_eq!(list.rows()[0].matched, vec![0, 1, 2]);
        assert_eq!(list.match_count_label().as_deref(), Some("2 of 5"));

        // Fuzzy: `ctl` is no substring of any name.
        list.set_query("ctl");
        assert_eq!(names(&list), ["calculate_total"]);
        assert_eq!(list.rows()[0].item, 2);
    }

    #[test]
    fn a_kind_prefix_filters_by_kind() {
        let mut list = SymbolList::default();
        list.show_outline("src/pricing.rs", &pricing_outline());

        list.set_query("method:");
        assert_eq!(names(&list), ["calculate_total", "apply_discount"]);
        list.set_query("METHOD: disc");
        assert_eq!(names(&list), ["apply_discount"]);
        assert_eq!(list.rows()[0].matched, vec![6, 7, 8, 9]);
        list.set_query("struct:pricing");
        assert_eq!(list.rows().len(), 1);
        assert_eq!(list.item(0).unwrap().kind, SymbolKind::Struct);
        // Not a kind: the colon is text to match, and no name holds one.
        list.set_query("nokind:x");
        assert!(list.rows().is_empty());
    }

    fn member(name: &str, kind: SymbolKind, line: u32, container: &str) -> AstSymbol {
        AstSymbol {
            container: Some(container.to_string()),
            depth: 1,
            ..outline(name, kind, line, line)
        }
    }

    #[test]
    fn members_are_indented_and_a_filter_names_their_container_instead() {
        let mut symbols = vec![
            outline("Invoice", SymbolKind::Class, 1, 20),
            member("Invoice", SymbolKind::Constructor, 2, "Invoice"),
            member("~Invoice", SymbolKind::Destructor, 4, "Invoice"),
            member("Total", SymbolKind::Property, 6, "Invoice"),
        ];
        // Classes nested six deep in `Total`'s class: the deepest line up at `MAX_INDENT`.
        for depth in 1..=6 {
            let container = if depth == 1 {
                "Invoice".to_string()
            } else {
                format!("N{}", depth - 1)
            };
            symbols.push(AstSymbol {
                depth,
                ..member(
                    &format!("N{depth}"),
                    SymbolKind::Class,
                    7 + depth,
                    &container,
                )
            });
        }
        let mut list = SymbolList::default();
        list.show_outline("src/Invoice.cs", &symbols);
        assert_eq!(
            (0..10).map(|row| list.indent(row)).collect::<Vec<_>>(),
            [0, 1, 1, 1, 1, 2, 3, MAX_INDENT, MAX_INDENT, MAX_INDENT]
        );
        assert_eq!(list.qualifier(1), None);

        list.set_query("prop:");
        assert_eq!(names(&list), ["Total"]);
        assert_eq!(list.indent(0), 0);
        assert_eq!(list.qualifier(0).as_deref(), Some("Invoice."));
        list.set_query("ctor:");
        assert_eq!(names(&list), ["Invoice"]);
        list.set_query("dtor:");
        assert_eq!(names(&list), ["~Invoice"]);
        // A symbol at the top level has nothing to name.
        list.set_query("class:inv");
        assert_eq!(list.qualifier(0), None);

        // Rust, C and C++ write a member's container with `::`.
        list.show_outline("src/invoice.cpp", &symbols);
        list.set_query("prop:");
        assert_eq!(list.qualifier(0).as_deref(), Some("Invoice::"));
    }

    #[test]
    fn a_member_away_from_its_type_is_not_indented_under_another_and_names_its_type() {
        // Diff view: B's removed `gone` is placed among A's members by its old line number.
        let changed = |name: &str, line: u32, container: Option<&str>, depth: u32| ChangedSymbol {
            name: name.to_string(),
            kind: SymbolKind::Method,
            change: SymbolChangeKind::Modified,
            old_line: Some(line),
            new_line: Some(line),
            signature: None,
            container: container.map(str::to_string),
            depth,
            old_end_line: None,
        };
        let symbols = vec![
            ChangedSymbol {
                kind: SymbolKind::Class,
                ..changed("A", 1, None, 0)
            },
            changed("x1", 2, Some("A"), 1),
            changed("gone", 3, Some("B"), 1),
            changed("x2", 4, Some("A"), 1),
            ChangedSymbol {
                kind: SymbolKind::Impl,
                ..changed("Display for Invoice", 6, None, 0)
            },
            changed("fmt", 7, Some("Invoice"), 1),
        ];
        let mut list = SymbolList::default();
        list.show_changed("src/ab.ts", &symbols);
        assert_eq!(
            (0..6).map(|row| list.indent(row)).collect::<Vec<_>>(),
            [0, 1, 0, 1, 0, 1]
        );
        assert_eq!(
            (0..6).map(|row| list.qualifier(row)).collect::<Vec<_>>(),
            [None, None, Some("B.".to_string()), None, None, None]
        );
    }

    #[test]
    fn a_new_query_puts_the_cursor_on_the_first_match_and_the_cursor_stays_in_range() {
        let mut list = SymbolList::default();
        list.show_outline("src/pricing.rs", &pricing_outline());
        list.move_cursor(3);
        assert_eq!(list.cursor(), 3);
        list.move_cursor(10);
        assert_eq!(list.cursor(), 4);
        list.move_cursor(-10);
        assert_eq!(list.cursor(), 0);

        list.set_cursor(4);
        list.set_query("o");
        assert_eq!(list.cursor(), 0);
        assert_eq!(list.selected().unwrap().name, "calculate_total");
        list.move_cursor(1);
        // The same text again is not a new query.
        list.set_query("o");
        assert_eq!(list.cursor(), 1);

        list.set_query("zzz");
        assert_eq!(list.cursor(), 0);
        assert!(list.selected().is_none());
        list.move_cursor(1);
        assert_eq!(list.cursor(), 0);
    }

    #[test]
    fn empty_lists_say_why() {
        let mut list = SymbolList::default();
        assert_eq!(list.empty_message().as_deref(), Some("No file is focused."));
        list.show_outline("README.md", &[]);
        assert_eq!(
            list.empty_message().as_deref(),
            Some("No AST symbols in this file.")
        );
        list.show_changed("README.md", &[]);
        assert_eq!(
            list.empty_message().as_deref(),
            Some("No changed AST symbols in this file.")
        );
        list.show_outline("src/pricing.rs", &pricing_outline());
        assert_eq!(list.empty_message(), None);
        list.set_query(" nothing ");
        assert_eq!(
            list.empty_message().as_deref(),
            Some("No symbols match \"nothing\".")
        );
    }

    #[test]
    fn the_filter_survives_the_same_file_and_is_cleared_by_another() {
        let mut list = SymbolList::default();
        list.show_outline("src/pricing.rs", &pricing_outline());
        list.set_query("o");
        list.move_cursor(1);

        // The same file again (a reload) keeps the filter and the cursor.
        list.show_outline("src/pricing.rs", &pricing_outline());
        assert_eq!(list.query(), "o");
        assert_eq!(list.cursor(), 1);

        // The other view of the same file keeps the filter; the rows are other rows, so the
        // cursor starts over.
        let changed_rows = [
            changed(
                "apply_discount",
                SymbolChangeKind::Modified,
                Some(20),
                Some(22),
            ),
            changed("round_cents", SymbolChangeKind::Added, None, Some(42)),
        ];
        list.show_changed("src/pricing.rs", &changed_rows);
        assert_eq!(list.query(), "o");
        assert_eq!(list.cursor(), 0);
        assert_eq!(names(&list), ["apply_discount", "round_cents"]);

        list.show_changed("src/other.rs", &changed_rows);
        assert_eq!(list.query(), "");
        assert_eq!(list.path(), Some("src/other.rs"));

        list.set_query("round");
        list.clear();
        assert_eq!(list.query(), "");
        assert_eq!(list.source(), SymbolSource::None);
        assert!(list.rows().is_empty());
    }

    #[test]
    fn activation_targets_the_new_side_and_the_old_side_of_a_removed_symbol() {
        let mut list = SymbolList::default();
        list.show_changed(
            "src/pricing.rs",
            &[
                changed("kept", SymbolChangeKind::Modified, Some(4), Some(7)),
                changed("gone", SymbolChangeKind::Removed, Some(30), None),
                changed("nowhere", SymbolChangeKind::Modified, None, None),
            ],
        );
        assert_eq!(list.item(0).unwrap().target(), Some((DiffSide::New, 7)));
        assert_eq!(list.item(0).unwrap().line_label(), "L7");
        assert_eq!(list.item(1).unwrap().target(), Some((DiffSide::Old, 30)));
        assert_eq!(list.item(2).unwrap().target(), None);
        assert_eq!(list.item(2).unwrap().line_label(), "");
    }

    #[test]
    fn the_current_symbol_of_an_outline_is_the_innermost_one_around_the_line() {
        let mut list = SymbolList::default();
        list.show_outline("src/pricing.rs", &pricing_outline());
        assert_eq!(list.current_row(DiffSide::New, 1), None);
        assert_eq!(list.current_row(DiffSide::New, 4), Some(0));
        // Line 8 is the `impl` line; line 12 is inside a method inside the impl.
        assert_eq!(list.current_row(DiffSide::New, 8), Some(1));
        assert_eq!(list.current_row(DiffSide::New, 12), Some(2));
        assert_eq!(list.current_row(DiffSide::New, 21), Some(1));
        assert_eq!(list.current_row(DiffSide::New, 41), None);
        assert_eq!(list.current_row(DiffSide::New, 43), Some(4));
        // An outline has one version of the file only.
        assert_eq!(list.current_row(DiffSide::Old, 12), None);

        // The mark follows the symbol to its row in a filtered list, or goes with it.
        list.set_query("total");
        assert_eq!(list.current_row(DiffSide::New, 12), Some(0));
        assert_eq!(list.current_row(DiffSide::New, 43), None);
    }

    #[test]
    fn the_current_changed_symbol_is_the_last_one_starting_at_or_above_the_line() {
        let mut list = SymbolList::default();
        list.show_changed(
            "src/pricing.rs",
            &[
                changed("first", SymbolChangeKind::Modified, Some(5), Some(5)),
                changed("gone", SymbolChangeKind::Removed, Some(12), None),
                changed("second", SymbolChangeKind::Added, None, Some(20)),
            ],
        );
        assert_eq!(list.current_row(DiffSide::New, 4), None);
        assert_eq!(list.current_row(DiffSide::New, 5), Some(0));
        assert_eq!(list.current_row(DiffSide::New, 19), Some(0));
        assert_eq!(list.current_row(DiffSide::New, 25), Some(2));
        // The removed symbol exists on the old side only.
        assert_eq!(list.current_row(DiffSide::Old, 14), Some(1));
        assert_eq!(list.current_row(DiffSide::Old, 8), Some(0));
    }

    #[test]
    fn matched_chars_become_joined_byte_ranges() {
        let row = |matched: &[usize]| SymbolRow {
            item: 0,
            context: false,
            matched: matched.to_vec(),
        };
        assert_eq!(row(&[]).matched_ranges("area"), Vec::<Range<usize>>::new());
        assert_eq!(row(&[0, 1, 2]).matched_ranges("area"), vec![0..3]);
        assert_eq!(
            row(&[0, 7, 10]).matched_ranges("calculate_total"),
            vec![0..1, 7..8, 10..11]
        );
        // `ö` and `ß` are two bytes each: chars 2 and 3 are bytes 2..6, char 6 starts at byte 8.
        assert_eq!(
            row(&[2, 3, 6]).matched_ranges("größe_max"),
            vec![2..6, 8..9]
        );
    }

    #[test]
    fn the_revision_changes_with_the_rows() {
        let mut list = SymbolList::default();
        let empty = list.revision();
        list.show_outline("src/pricing.rs", &pricing_outline());
        let shown = list.revision();
        assert_ne!(shown, empty);
        list.set_query("pri");
        let filtered = list.revision();
        assert_ne!(filtered, shown);
        // Moving the cursor or typing the same text shows the same rows.
        list.move_cursor(1);
        list.set_query("pri");
        assert_eq!(list.revision(), filtered);
        list.clear();
        assert_ne!(list.revision(), filtered);
    }

    #[test]
    fn select_item_follows_a_symbol_into_the_filtered_rows() {
        let mut list = SymbolList::default();
        list.show_outline("src/pricing.rs", &pricing_outline());
        list.set_query("method:");
        assert!(list.select_item(3));
        assert_eq!(list.cursor(), 1);
        assert!(!list.select_item(0));
        assert_eq!(list.cursor(), 1);
    }

    /// A class whose second method changed and whose third was removed, and a function that
    /// did not change, as the tree of a changed file.
    fn changed_file() -> SymbolList {
        let outline = [
            outline("Invoice", SymbolKind::Class, 1, 20),
            member("total", SymbolKind::Method, 2, "Invoice"),
            AstSymbol {
                end_line: 9,
                ..member("send", SymbolKind::Method, 5, "Invoice")
            },
            outline("round", SymbolKind::Function, 30, 40),
            outline("resend", SymbolKind::Function, 50, 60),
        ];
        let in_class = |name: &str, change, old: u32, new| ChangedSymbol {
            kind: SymbolKind::Method,
            container: Some("Invoice".to_string()),
            depth: 1,
            old_end_line: Some(old + 2),
            ..changed(name, change, Some(old), new)
        };
        let mut list = SymbolList::default();
        list.show_file(
            "src/invoice.ts",
            &outline,
            Some(&[
                in_class("send", SymbolChangeKind::Modified, 5, Some(5)),
                in_class("gone", SymbolChangeKind::Removed, 10, None),
            ]),
        );
        list
    }

    #[test]
    fn a_changed_file_opens_on_what_changed_inside_what_it_is_in() {
        let mut list = changed_file();
        assert!(list.changed_only());
        assert_eq!(names(&list), ["Invoice", "send", "gone"]);
        assert_eq!(
            list.rows().iter().map(|r| r.context).collect::<Vec<_>>(),
            [true, false, false]
        );
        assert_eq!(
            (0..3).map(|row| list.indent(row)).collect::<Vec<_>>(),
            [0, 1, 1]
        );
        // The cursor starts on what changed, not on the class around it.
        assert_eq!(list.selected().unwrap().name, "send");

        list.set_changed_only(false);
        assert_eq!(
            names(&list),
            ["Invoice", "total", "send", "gone", "round", "resend"]
        );
        assert_eq!(list.selected().unwrap().name, "send");
        let marks: Vec<_> = list.items().iter().map(|i| i.change).collect();
        assert_eq!(
            marks,
            [
                None,
                None,
                Some(SymbolChangeKind::Modified),
                Some(SymbolChangeKind::Removed),
                None,
                None
            ]
        );
        // The file loaded again keeps the choice, another starts on its changes.
        let again = changed_file();
        list.show_file("src/invoice.ts", &pricing_outline(), Some(&[]));
        assert!(!list.changed_only());
        list.show_file("src/other.ts", &pricing_outline(), Some(&[]));
        assert!(list.changed_only());
        assert!(again.changed_only());
        // A file the review does not change has nothing to choose.
        list.show_file("src/plain.ts", &pricing_outline(), None);
        assert!(!list.is_changed_file() && !list.changed_only());
        assert_eq!(list.rows().len(), 5);
        list.set_changed_only(true);
        assert_eq!(list.rows().len(), 5);
    }

    #[test]
    fn a_match_in_a_tree_keeps_what_it_is_in_and_the_count_leaves_that_out() {
        let mut list = changed_file();
        list.set_changed_only(false);
        list.set_query("send");
        assert_eq!(names(&list), ["Invoice", "send", "resend"]);
        assert!(list.rows()[0].context && list.rows()[0].matched.is_empty());
        assert_eq!(list.selected().unwrap().name, "send");
        assert_eq!(list.indent(1), 1);
        assert_eq!(list.match_count_label().as_deref(), Some("2 of 6"));
        // One that matches itself is a match, whatever is inside it.
        list.set_query("inv");
        assert_eq!(names(&list), ["Invoice"]);
        assert!(!list.rows()[0].context);

        list.set_changed_only(true);
        list.set_query("send");
        assert_eq!(names(&list), ["Invoice", "send"]);
        assert_eq!(list.match_count_label().as_deref(), Some("1 of 2"));
    }

    #[test]
    fn a_search_that_no_change_matches_says_what_the_whole_file_has() {
        let mut list = changed_file();
        let said = |list: &mut SymbolList, query: &str| {
            list.set_query(query);
            (list.empty_message(), list.matches_elsewhere())
        };
        assert_eq!(said(&mut list, "send"), (None, 0));
        assert_eq!(
            said(&mut list, "round"),
            (
                Some("No changed symbol matches \"round\". 1 in the whole file does.".into()),
                1
            )
        );
        assert_eq!(
            said(&mut list, "fn:"),
            (
                Some("No changed symbol matches \"fn:\". 2 in the whole file do.".into()),
                2
            )
        );
        assert_eq!(
            said(&mut list, "zzz"),
            (Some("No symbol of the file matches \"zzz\".".into()), 0)
        );
        list.show_file("src/imports.ts", &pricing_outline(), Some(&[]));
        assert_eq!(
            said(&mut list, ""),
            (Some("No symbol changed. The file has 5.".into()), 5)
        );
        list.show_file("README.md", &[], Some(&[]));
        assert_eq!(
            said(&mut list, ""),
            (Some("No symbols in this file.".into()), 0)
        );
    }

    #[test]
    fn the_reader_is_in_the_innermost_symbol_of_the_tree_that_shows() {
        let mut list = changed_file();
        let at = |list: &SymbolList, side, line| {
            let row = list.current_row(side, line)?;
            Some(list.item(row)?.name.clone())
        };
        assert_eq!(at(&list, DiffSide::New, 6).as_deref(), Some("send"));
        // `total` did not change: its class stands for it.
        assert_eq!(at(&list, DiffSide::New, 2).as_deref(), Some("Invoice"));
        assert_eq!(at(&list, DiffSide::New, 35), None);
        assert_eq!(at(&list, DiffSide::Old, 11).as_deref(), Some("gone"));
        assert_eq!(at(&list, DiffSide::Old, 14), None);
        list.set_changed_only(false);
        assert_eq!(at(&list, DiffSide::New, 2).as_deref(), Some("total"));
        assert_eq!(at(&list, DiffSide::New, 35).as_deref(), Some("round"));
    }
}
