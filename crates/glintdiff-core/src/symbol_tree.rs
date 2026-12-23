//! The symbols of one file as a tree: the outline of the file as it is now, with what changed
//! marked, and the symbols that were removed among those they were beside.
//!
//! [`SymbolList::show_file`](crate::symbol_list::SymbolList::show_file) lists it. The tree is
//! made once, when the file is loaded, from symbols that were already extracted.

use std::collections::HashMap;

use crate::ast::{AstSymbol, ChangedSymbol, SymbolKind};
use crate::symbol_list::SymbolItem;

/// The items in the order they are listed, a symbol before what is inside it, and the item each
/// is inside of. [`SymbolItem::depth`] is the level in the tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SymbolTree {
    pub items: Vec<SymbolItem>,
    pub parents: Vec<Option<usize>>,
}

impl SymbolTree {
    pub fn of(outline: &[AstSymbol], changed: &[ChangedSymbol]) -> Self {
        let items: Vec<SymbolItem> = outline.iter().map(SymbolItem::outline).collect();
        let mut tree = Self {
            parents: parents_by_depth(&items),
            items,
        };
        tree.adopt_members_defined_elsewhere();
        let gone = tree.mark(changed);
        tree.add(gone);
        tree.in_order()
    }

    /// A Go method and a C++ function defined outside its class are at the top level of the
    /// file and name their type: they go under it when the file has it.
    fn adopt_members_defined_elsewhere(&mut self) {
        let mut types: HashMap<&str, usize> = HashMap::new();
        for (at, item) in self.items.iter().enumerate() {
            if holds_members(item.kind) {
                types.entry(item.name.as_str()).or_insert(at);
            }
        }
        let adopted: Vec<(usize, usize)> = self
            .items
            .iter()
            .enumerate()
            .filter(|(at, item)| self.parents[*at].is_none() && !holds_members(item.kind))
            .filter_map(|(at, item)| Some((at, *types.get(item.container.as_deref()?)?)))
            // A type inside the very function would make a circle.
            .filter(|(at, parent)| self.ancestors(*parent).all(|above| above != *at))
            .collect();
        for (at, parent) in adopted {
            self.parents[at] = Some(parent);
        }
    }

    /// Marks the symbols of the outline that changed. Gives back the changes it has no symbol
    /// for: the removed ones.
    fn mark(&mut self, changed: &[ChangedSymbol]) -> Vec<SymbolItem> {
        let mut by_place: HashMap<(u32, &str, SymbolKind), usize> = HashMap::new();
        for (at, item) in self.items.iter().enumerate() {
            if let Some(line) = item.new_line {
                by_place
                    .entry((line, item.name.as_str(), item.kind))
                    .or_insert(at);
            }
        }
        let mut gone = Vec::new();
        let mut marks = Vec::new();
        for symbol in changed {
            let at = symbol
                .new_line
                .and_then(|line| by_place.get(&(line, symbol.name.as_str(), symbol.kind)));
            match at {
                Some(at) => marks.push((*at, symbol)),
                None => gone.push(SymbolItem::changed(symbol)),
            }
        }
        for (at, symbol) in marks {
            let item = &mut self.items[at];
            item.change = Some(symbol.change);
            item.old_line = symbol.old_line;
            item.old_end_line = symbol.old_end_line;
        }
        gone
    }

    /// Adds the symbols the file does not have any more, each under what it was inside of. One
    /// pass over the old version: what changed or was removed there, in the order it was in.
    fn add(&mut self, gone: Vec<SymbolItem>) {
        if gone.is_empty() {
            return;
        }
        let types = TypesByName::of(self);
        let first_gone = self.items.len();
        self.parents.resize(first_gone + gone.len(), None);
        self.items.extend(gone);

        let mut old: Vec<usize> = (0..self.items.len())
            .filter(|at| self.items[*at].old_line.is_some())
            .collect();
        // What is around the others first.
        old.sort_by_key(|at| (self.items[*at].old_line, self.items[*at].depth));
        // The symbols the walk is inside of, the innermost last. What a symbol was removed from
        // changed with it, so its old lines are known.
        let mut around: Vec<usize> = Vec::new();
        for at in old {
            let item = &self.items[at];
            while around.last().is_some_and(|outer| {
                let outer = &self.items[*outer];
                outer.old_end_line < item.old_end_line || outer.depth >= item.depth
            }) {
                around.pop();
            }
            if at >= first_gone {
                self.parents[at] = around.last().copied().or_else(|| types.of_member(item));
            }
            around.push(at);
        }
    }

    fn ancestors(&self, of: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(Some(of), |at| self.parents[*at])
    }

    /// The same tree with the items in the order they are listed: by line among those that are
    /// inside the same symbol, where a removed one goes by the line it had.
    fn in_order(self) -> Self {
        let line = |at: usize| self.items[at].target().map_or(0, |(_, line)| line);
        let mut inside: Vec<Vec<usize>> = vec![Vec::new(); self.items.len()];
        let mut top = Vec::new();
        for (at, parent) in self.parents.iter().enumerate() {
            match parent {
                Some(parent) => inside[*parent].push(at),
                None => top.push(at),
            }
        }
        for siblings in inside.iter_mut().chain([&mut top]) {
            siblings.sort_by_key(|at| line(*at));
        }

        let mut listed = Self::default();
        // What is still to be listed, the next one last, with where its parent was listed.
        let mut open: Vec<(usize, Option<usize>)> =
            top.into_iter().rev().map(|at| (at, None)).collect();
        while let Some((at, parent)) = open.pop() {
            let place = listed.items.len();
            listed.items.push(SymbolItem {
                depth: parent.map_or(0, |parent: usize| listed.items[parent].depth + 1),
                ..self.items[at].clone()
            });
            listed.parents.push(parent);
            open.extend(inside[at].iter().rev().map(|at| (*at, Some(place))));
        }
        listed
    }
}

/// The types of a file, for a removed member whose type is known by its name only.
struct TypesByName {
    /// By the name members have as their container: where the type starts and the kinds of its
    /// members.
    types: HashMap<String, Vec<(usize, u32, Vec<SymbolKind>)>>,
}

impl TypesByName {
    fn of(tree: &SymbolTree) -> Self {
        let mut members: HashMap<usize, Vec<SymbolKind>> = HashMap::new();
        for (parent, item) in tree.parents.iter().zip(&tree.items) {
            if let Some(parent) = parent {
                let kinds = members.entry(*parent).or_default();
                if !kinds.contains(&item.kind) {
                    kinds.push(item.kind);
                }
            }
        }
        let mut types: HashMap<String, Vec<_>> = HashMap::new();
        for (at, item) in tree.items.iter().enumerate() {
            if holds_members(item.kind) {
                // `Display for Invoice<T>` holds members of `Invoice`.
                let name = item.name.rsplit(" for ").next().unwrap_or(&item.name);
                let name = match item.kind {
                    SymbolKind::Impl => name.split('<').next().unwrap_or(name),
                    _ => name,
                };
                types.entry(name.trim().to_string()).or_default().push((
                    at,
                    item.new_line.unwrap_or(0),
                    members.remove(&at).unwrap_or_default(),
                ));
            }
        }
        Self { types }
    }

    /// The type `item` names as its container: one that has members like it before one that has
    /// none (a Rust `impl` before the `struct`), else the one that starts closest above it.
    fn of_member(&self, item: &SymbolItem) -> Option<usize> {
        let line = item.old_line.unwrap_or(0);
        self.types
            .get(item.container.as_deref()?)?
            .iter()
            .max_by_key(|(_, start, kinds)| {
                (
                    kinds.contains(&item.kind),
                    *start <= line,
                    std::cmp::Reverse(start.abs_diff(line)),
                )
            })
            .map(|(at, ..)| *at)
    }
}

/// The nearest item above each that is one level up, in an outline where a symbol comes before
/// what is inside it.
fn parents_by_depth(items: &[SymbolItem]) -> Vec<Option<usize>> {
    let mut open: Vec<usize> = Vec::new();
    items
        .iter()
        .enumerate()
        .map(|(at, item)| {
            while open.last().is_some_and(|p| items[*p].depth >= item.depth) {
                open.pop();
            }
            let parent = open.last().copied();
            open.push(at);
            parent
        })
        .collect()
}

/// Whether a symbol of this kind can have members.
fn holds_members(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Struct
            | SymbolKind::Enum
            | SymbolKind::Trait
            | SymbolKind::Interface
            | SymbolKind::Class
            | SymbolKind::Impl
            | SymbolKind::Module
            | SymbolKind::TypeAlias
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{extract_changed_symbols, extract_symbols};
    use std::collections::HashSet;

    /// The tree of `new`, changed from `old`, one line per symbol: indented by its level, with
    /// its badge.
    fn tree(path: &str, old: &str, new: &str) -> Vec<String> {
        let lines = |one: &str, other: &str| -> HashSet<u32> {
            let other: HashSet<&str> = other.lines().collect();
            (1..)
                .zip(one.lines())
                .filter(|(_, line)| !other.contains(line))
                .map(|(at, _)| at)
                .collect()
        };
        let changed = extract_changed_symbols(path, old, new, &lines(old, new), &lines(new, old));
        let tree = SymbolTree::of(&extract_symbols(path, new), &changed);
        for (at, parent) in tree.parents.iter().enumerate() {
            assert!(parent.is_none_or(|parent| parent < at), "{at} is after it");
        }
        tree.items
            .iter()
            .map(|item| {
                format!(
                    "{}{}{} {}",
                    "  ".repeat(item.depth as usize),
                    item.change.map_or(" ", |change| change.badge()),
                    item.kind.short_label(),
                    item.name
                )
            })
            .collect()
    }

    #[test]
    fn a_removed_method_is_listed_in_the_type_it_was_in() {
        let old = "struct Invoice {\n    id: u32,\n}\n\nimpl Invoice {\n    fn total(&self) -> u32 {\n        1\n    }\n    fn gone(&self) -> u32 {\n        2\n    }\n    fn kept(&self) {}\n}\n\nfn helper() {}\nfn old_helper() {}\n";
        let new = "// A longer head,\n// of many\n// lines.\n// ...\n// ...\n// ...\nstruct Invoice {\n    id: u32,\n}\n\nimpl Invoice {\n    fn total(&self) -> u32 {\n        3\n    }\n    fn kept(&self) {}\n    fn fresh(&self) {}\n}\n\nfn helper() {}\n";
        assert_eq!(
            tree("src/invoice.rs", old, new),
            [
                " struct Invoice",
                "   field id",
                "~impl Invoice",
                "  -method gone",
                "  ~method total",
                "   method kept",
                "  +method fresh",
                "-fn old_helper",
                " fn helper",
            ]
        );
    }

    #[test]
    fn a_removed_type_keeps_its_members() {
        let old = "class Kept {\n  a() {}\n}\nclass Gone {\n  a() { return 1; }\n  b() { return 2; }\n}\n";
        let new = "class Kept {\n  a() {}\n}\n";
        assert_eq!(
            tree("src/two.ts", old, new),
            [
                " class Kept",
                "   method a",
                "-class Gone",
                "  -method a",
                "  -method b",
            ]
        );
    }

    #[test]
    fn a_method_defined_away_from_its_type_is_listed_in_it() {
        let go = "package billing\n\nfunc (i *Invoice) Send() {}\n\nfunc Free() {}\n\ntype Invoice struct{}\n\nfunc (i *Invoice) Total() int { return 1 }\n";
        let old = go.replace(
            "func Free() {}",
            "func (i *Invoice) Void() {}\n\nfunc Free() {}",
        );
        assert_eq!(
            tree("billing/invoice.go", &old, go),
            [
                " fn Free",
                " struct Invoice",
                "   method Send",
                "  -method Void",
                "   method Total",
            ]
        );
    }

    #[test]
    fn a_method_removed_from_one_of_several_blocks_goes_to_one_with_methods() {
        let old = "struct Pricer {\n    rate: u32,\n}\nimpl Pricer {\n    fn a() {}\n}\nimpl Pricer {\n    fn b() {}\n    fn gone() {}\n}\n";
        let new = "struct Pricer {\n    rate: u32,\n}\nimpl Pricer {\n    fn a() {}\n}\nimpl Pricer {\n    fn b() {}\n}\n";
        assert_eq!(
            tree("src/pricer.rs", old, new),
            [
                " struct Pricer",
                "   field rate",
                "~impl Pricer",
                "   method a",
                " impl Pricer",
                "   method b",
                "  -method gone",
            ]
        );
    }

    #[test]
    fn a_file_of_thousands_of_removed_symbols_is_listed_at_once() {
        let class = |name: &str, count: usize| {
            let methods: String = (0..count)
                .map(|at| format!("  {name}{at}() {{}}\n"))
                .collect();
            format!("class {name} {{\n{methods}}}\n")
        };
        let old: String = (0..40).map(|at| class(&format!("Old{at}x"), 100)).collect();
        let new: String = (0..40).map(|at| class(&format!("New{at}x"), 100)).collect();
        let started = std::time::Instant::now();
        assert_eq!(tree("src/many.ts", &old, &new).len(), 2 * 40 * 101);
        assert!(started.elapsed().as_secs() < 20);
    }

    #[test]
    fn a_file_that_was_deleted_lists_what_it_had() {
        let old = "class Gone {\n  a() {}\n}\n";
        assert_eq!(tree("src/gone.ts", old, ""), ["-class Gone", "  -method a"]);
    }
}
