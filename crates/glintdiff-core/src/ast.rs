//! `tree-sitter` AST changed-symbol outline and syntax tokenization.
//!
//! Enforces the `MAX_SYNTAX_HIGHLIGHT_BYTES` (256 KiB) cap from `AGENTS.md` so giant
//! generated or minified files never stall the UI or consume unbounded memory.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use tree_sitter::{Language, Node, Parser};

use crate::MAX_SYNTAX_HIGHLIGHT_BYTES;

#[cfg(feature = "syntax-languages")]
mod markup;

/// Kind of structural AST symbol surfaced in the outline, fuzzy jump, and code navigation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Function,
    Method,
    Struct,
    Enum,
    Trait,
    Interface,
    Class,
    Impl,
    Module,
    Const,
    TypeAlias,
    Test,
    Macro,
    Variant,
    Field,
    Variable,
    /// A constructor (`constructor`, `__init__`, `initialize`, a C#/Java/C++ constructor).
    Constructor,
    /// A destructor or finalizer (`~Foo`, `__del__`).
    Destructor,
    /// A property: one entry per property, not one per accessor. Also C# events and indexers.
    Property,
}

impl SymbolKind {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Function => "fn",
            Self::Method => "method",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::Interface => "iface",
            Self::Class => "class",
            Self::Impl => "impl",
            Self::Module => "mod",
            Self::Const => "const",
            Self::TypeAlias => "type",
            Self::Test => "test",
            Self::Macro => "macro",
            Self::Variant => "variant",
            Self::Field => "field",
            Self::Variable => "var",
            Self::Constructor => "ctor",
            Self::Destructor => "dtor",
            Self::Property => "prop",
        }
    }

    /// Returns `true` for top-level / outline-worthy symbols (excluding fine-grained struct
    /// fields, enum variants, and local variables that would clutter the AST outline).
    pub const fn is_outline_kind(self) -> bool {
        !matches!(self, Self::Field | Self::Variant | Self::Variable)
    }

    /// Returns `true` for callable symbol kinds (functions, methods, constructors, destructors,
    /// tests, macros).
    pub const fn is_callable(self) -> bool {
        matches!(
            self,
            Self::Function
                | Self::Method
                | Self::Constructor
                | Self::Destructor
                | Self::Test
                | Self::Macro
        )
    }
}

/// How an AST symbol changed between the old and new versions of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolChangeKind {
    Added,
    Modified,
    Removed,
}

impl SymbolChangeKind {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Added => "+",
            Self::Modified => "~",
            Self::Removed => "-",
        }
    }
}

/// A symbol extracted from a single file version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AstSymbol {
    pub name: String,
    pub kind: SymbolKind,
    /// 1-based inclusive start line.
    pub start_line: u32,
    /// 1-based inclusive end line.
    pub end_line: u32,
    pub signature: Option<String>,
    /// Enclosing container type/module/class name (e.g. `ReviewWorkspace` for an `impl` method).
    #[serde(default)]
    pub container: Option<String>,
    /// Preceding doc comment lines immediately above the definition (trimmed, bounded).
    #[serde(default)]
    pub doc_comment: Option<String>,
    /// How many symbols of the file enclose this one (0 at the top level, 1 for a member of a
    /// type, more for a member of a nested type). The outline indents by it.
    #[serde(default)]
    pub depth: u32,
}

/// An interactive identifier occurrence within a single line of source code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineIdentifier {
    pub name: String,
    /// 0-based inclusive start byte offset within the line.
    pub start_byte: usize,
    /// 0-based exclusive end byte offset within the line.
    pub end_byte: usize,
    /// Syntactic qualifier/receiver text (e.g. `crate::store`, `self`, `Config`).
    #[serde(default)]
    pub qualifier: Option<String>,
    /// `true` when the identifier is invoked as a function/method call.
    #[serde(default)]
    pub is_call: bool,
    /// `true` when accessed as a member/method on a receiver (`obj.foo` / `self.bar`).
    #[serde(default)]
    pub is_member_access: bool,
    /// `true` when accessed on `self` / `Self` / `this`.
    #[serde(default)]
    pub is_self_receiver: bool,
    /// `true` when this identifier is the defining name of a declaration.
    #[serde(default)]
    pub is_definition: bool,
}

/// A file-level import / `use` / `include` hint extracted via `tree-sitter`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportHint {
    pub raw_path: String,
    /// Last/explicitly imported symbol names mentioned in this import statement.
    pub imported_names: Vec<String>,
    /// Normalized path/module segments useful for ranking candidate repository files.
    pub path_segments: Vec<String>,
}

/// A changed symbol displayed in the AST outline and searchable via `/` fuzzy jump.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub change: SymbolChangeKind,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub signature: Option<String>,
    /// Enclosing container name, as [`AstSymbol::container`].
    #[serde(default)]
    pub container: Option<String>,
    /// Nesting depth, as [`AstSymbol::depth`].
    #[serde(default)]
    pub depth: u32,
    /// The last line of the symbol in the old version, when it exists there.
    #[serde(skip)]
    pub old_end_line: Option<u32>,
}

/// Syntax token categories used by `glintdiff-tui` (and core consumers).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyntaxTokenKind {
    Keyword,
    String,
    Number,
    Comment,
    Type,
    Function,
    Attribute,
    Operator,
    Constant,
    Punctuation,
    Plain,
}

/// A highlighted byte span within a single line of source code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyntaxSpan {
    pub start: usize,
    pub end: usize,
    pub kind: SyntaxTokenKind,
}

/// Supported `tree-sitter` languages in `glintdiff-core`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AstLanguage {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Go,
    C,
    Cpp,
    Java,
    CSharp,
    Ruby,
    Bash,
}

impl AstLanguage {
    /// The language's name as a reader knows it, for a filter chip in Repo View's tree.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::TypeScript => "TypeScript",
            Self::Tsx => "TSX",
            Self::JavaScript => "JavaScript",
            Self::Python => "Python",
            Self::Go => "Go",
            Self::C => "C",
            Self::Cpp => "C++",
            Self::Java => "Java",
            Self::CSharp => "C#",
            Self::Ruby => "Ruby",
            Self::Bash => "Bash",
        }
    }

    /// Detects the `tree-sitter` language from a file's name or extension.
    ///
    /// A name with no extension (or a dotfile, whose name starts with the dot) is matched by
    /// name first: `.bashrc`, `.zshrc`, `.profile` and their siblings are Bash, and the
    /// extensionless scripts (`Gemfile`, `Rakefile`, `Podfile`) are Ruby. Markup and
    /// configuration names (`Dockerfile`, `Makefile`, `Containerfile`) are not listed here:
    /// they have no symbol outline and are handled by the syntax-only grammars.
    pub fn from_path(path: &str) -> Option<Self> {
        let name = path
            .rsplit(['/', '\\'])
            .next()
            .filter(|name| !name.is_empty())?;
        if let Some(lang) = Self::from_file_name(name) {
            return Some(lang);
        }
        let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
        match ext.as_str() {
            "rs" => Some(Self::Rust),
            "ts" | "mts" | "cts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            "js" | "mjs" | "cjs" | "jsx" => Some(Self::JavaScript),
            "py" | "pyi" => Some(Self::Python),
            "go" => Some(Self::Go),
            "c" | "h" => Some(Self::C),
            "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => Some(Self::Cpp),
            "java" => Some(Self::Java),
            "cs" => Some(Self::CSharp),
            "rb" => Some(Self::Ruby),
            "sh" | "bash" | "zsh" => Some(Self::Bash),
            _ => None,
        }
    }

    /// The name of the language as a reader knows it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::TypeScript => "TypeScript",
            Self::Tsx => "TSX",
            Self::JavaScript => "JavaScript",
            Self::Python => "Python",
            Self::Go => "Go",
            Self::C => "C",
            Self::Cpp => "C++",
            Self::Java => "Java",
            Self::CSharp => "C#",
            Self::Ruby => "Ruby",
            Self::Bash => "Shell",
        }
    }

    /// Detects the language from a file name that has no extension, or whose extension is not
    /// what names it (a dotfile). Matched without case.
    fn from_file_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            ".bashrc" | ".bash_profile" | ".bash_login" | ".bash_logout" | ".profile"
            | ".zshrc" | ".zshenv" | ".zprofile" | ".zlogin" | ".zlogout" => Some(Self::Bash),
            "gemfile" | "rakefile" | "podfile" | "brewfile" | "vagrantfile" | "guardfile"
            | "capfile" | "thorfile" | "berksfile" => Some(Self::Ruby),
            _ => None,
        }
    }

    /// Detects the language from a Markdown fence's info string (`yaml`, `html`, `c++`,
    /// `shell`, ...), matched without case. A fence may carry attributes after its language
    /// (`rust,ignore`, `js title="main.js"`) and wrap it in braces (`{.yaml}`); only the first
    /// word names the language.
    pub fn from_fence(lang: &str) -> Option<Self> {
        match fence_word(lang)?.as_str() {
            "rust" | "rs" => Some(Self::Rust),
            "typescript" | "ts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            "javascript" | "js" | "jsx" | "mjs" | "cjs" => Some(Self::JavaScript),
            "python" | "py" => Some(Self::Python),
            "go" | "golang" => Some(Self::Go),
            "c" | "h" => Some(Self::C),
            "cpp" | "c++" | "cxx" | "cc" | "hpp" => Some(Self::Cpp),
            "java" => Some(Self::Java),
            "csharp" | "cs" | "c#" => Some(Self::CSharp),
            "ruby" | "rb" => Some(Self::Ruby),
            "sh" | "bash" | "shell" | "zsh" | "console" => Some(Self::Bash),
            _ => None,
        }
    }

    fn ts_language(self) -> Language {
        match self {
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Self::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::Go => tree_sitter_go::LANGUAGE.into(),
            Self::C => tree_sitter_c::LANGUAGE.into(),
            Self::Cpp => tree_sitter_cpp::LANGUAGE.into(),
            Self::Java => tree_sitter_java::LANGUAGE.into(),
            Self::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
            Self::Ruby => tree_sitter_ruby::LANGUAGE.into(),
            Self::Bash => tree_sitter_bash::LANGUAGE.into(),
        }
    }
}

/// Extracts top-level and member AST symbols from `source` for `path`.
/// Returns an empty vector if the language is unsupported or `source` exceeds 256 KiB.
pub fn extract_symbols(path: &str, source: &str) -> Vec<AstSymbol> {
    if source.is_empty() || source.len() > MAX_SYNTAX_HIGHLIGHT_BYTES {
        return Vec::new();
    }
    let Some(lang) = AstLanguage::from_path(path) else {
        return Vec::new();
    };
    let mut parser = Parser::new();
    if parser.set_language(&lang.ts_language()).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };
    let mut symbols = Vec::new();
    let mut properties = HashMap::new();
    let walk = Walk {
        source,
        lang,
        out: &mut symbols,
        properties: &mut properties,
    };
    walk.collect(tree.root_node(), Ancestors::default(), None, 0);
    symbols
}

/// Computes changed AST symbols (added / modified / removed) intersecting the diff's changed lines.
pub fn extract_changed_symbols(
    path: &str,
    old_source: &str,
    new_source: &str,
    changed_old_lines: &HashSet<u32>,
    changed_new_lines: &HashSet<u32>,
) -> Vec<ChangedSymbol> {
    changed_symbols_against(
        path,
        old_source,
        (new_source, &extract_symbols(path, new_source)),
        changed_old_lines,
        changed_new_lines,
    )
}

/// [`extract_changed_symbols`] for a new version whose symbols ([`extract_symbols`]) are known,
/// so only the old one is parsed.
pub fn changed_symbols_against(
    path: &str,
    old_source: &str,
    (new_source, new_symbols): (&str, &[AstSymbol]),
    changed_old_lines: &HashSet<u32>,
    changed_new_lines: &HashSet<u32>,
) -> Vec<ChangedSymbol> {
    let old_symbols = extract_symbols(path, old_source);
    fn in_outline(symbols: &[AstSymbol]) -> Vec<&AstSymbol> {
        let of_kind = |s: &&AstSymbol| s.kind.is_outline_kind();
        symbols.iter().filter(of_kind).collect()
    }
    let old_syms = in_outline(&old_symbols);
    let new_syms = in_outline(new_symbols);

    // A symbol is matched across the versions by its container, name and kind. Symbols that
    // share all three (overloads, a C++ member declared in its class and defined outside it)
    // count as one, which changed when any of them did: the first one stands for them.
    type Key<'a> = (Option<&'a str>, &'a str, SymbolKind);
    fn key(sym: &AstSymbol) -> Key<'_> {
        (sym.container.as_deref(), sym.name.as_str(), sym.kind)
    }
    fn by_key<'a>(syms: &[&'a AstSymbol]) -> HashMap<Key<'a>, Vec<&'a AstSymbol>> {
        let mut map: HashMap<Key<'a>, Vec<&'a AstSymbol>> = HashMap::new();
        for &sym in syms {
            map.entry(key(sym)).or_default().push(sym);
        }
        map
    }
    fn touched(syms: &[&AstSymbol], lines: &HashSet<u32>) -> bool {
        syms.iter()
            .any(|s| range_intersects(s.start_line, s.end_line, lines))
    }
    let changed_symbol =
        |sym: &AstSymbol, change, old: Option<&AstSymbol>, new_line| ChangedSymbol {
            name: sym.name.clone(),
            kind: sym.kind,
            change,
            old_line: old.map(|old| old.start_line),
            old_end_line: old.map(|old| old.end_line),
            new_line,
            signature: sym.signature.clone(),
            container: sym.container.clone(),
            depth: sym.depth,
        };
    let old_by_key = by_key(&old_syms);
    let new_by_key = by_key(&new_syms);

    let mut changed = Vec::new();
    let mut seen = HashSet::new();

    // Check added and modified symbols in new version
    for &sym in &new_syms {
        let key = key(sym);
        if !seen.insert(key) {
            continue;
        }
        let touched_new = touched(&new_by_key[&key], changed_new_lines);
        if let Some(olds) = old_by_key.get(&key) {
            if touched_new || touched(olds, changed_old_lines) {
                changed.push(changed_symbol(
                    sym,
                    SymbolChangeKind::Modified,
                    Some(olds[0]),
                    Some(sym.start_line),
                ));
            }
        } else if touched_new || old_source.is_empty() {
            changed.push(changed_symbol(
                sym,
                SymbolChangeKind::Added,
                None,
                Some(sym.start_line),
            ));
        }
    }

    // Check removed symbols from old version
    for &sym in &old_syms {
        let key = key(sym);
        if new_by_key.contains_key(&key) || !seen.insert(key) {
            continue;
        }
        if touched(&old_by_key[&key], changed_old_lines) || new_source.is_empty() {
            changed.push(changed_symbol(
                sym,
                SymbolChangeKind::Removed,
                Some(sym),
                None,
            ));
        }
    }

    changed.sort_by_key(|s| {
        (
            s.new_line.or(s.old_line).unwrap_or(u32::MAX),
            s.name.clone(),
        )
    });
    changed
}

fn range_intersects(start: u32, end: u32, lines: &HashSet<u32>) -> bool {
    if lines.is_empty() {
        return false;
    }
    if (end.saturating_sub(start)) as usize <= lines.len() {
        (start..=end).any(|l| lines.contains(&l))
    } else {
        lines.iter().any(|&l| l >= start && l <= end)
    }
}

/// The parent and grandparent of a node, handed down the walk: `Node::parent` searches from the
/// root, so a node's own ancestors are cheaper to carry than to look up.
#[derive(Clone, Copy, Default)]
struct Ancestors<'a> {
    parent: Option<Node<'a>>,
    grandparent: Option<Node<'a>>,
}

impl<'a> Ancestors<'a> {
    fn child_of(self, node: Node<'a>) -> Self {
        Self {
            parent: Some(node),
            grandparent: self.parent,
        }
    }

    fn parent_kind(self) -> Option<&'a str> {
        self.parent.map(|p| p.kind())
    }

    fn grandparent_kind(self) -> Option<&'a str> {
        self.grandparent.map(|p| p.kind())
    }
}

/// One pass over a file's tree. `properties` holds the properties listed so far, by the body
/// they are members of and their name, with their place in `out`: a property with a getter and
/// a setter (`get x()` / `set x(v)`, `@property` / `@x.setter`, `attr_reader :x` /
/// `attr_writer :x`) is listed once, where it is first seen, and its lines run to the end of the
/// last of them.
struct Walk<'s, 'o> {
    source: &'s str,
    lang: AstLanguage,
    out: &'o mut Vec<AstSymbol>,
    properties: &'o mut HashMap<(usize, String), usize>,
}

impl Walk<'_, '_> {
    /// `container` is the name the nearest type, module or namespace around `node` gives it,
    /// carried down rather than looked up per symbol.
    fn collect(
        mut self,
        node: Node<'_>,
        ancestors: Ancestors<'_>,
        container: Option<&str>,
        depth: u32,
    ) -> Self {
        let mut child_depth = depth;
        if let Some(mut sym) =
            classify_symbol_node(node, ancestors, container, self.source, self.lang)
        {
            let merged_into = (sym.kind == SymbolKind::Property)
                .then(|| (member_body_id(node), sym.name.clone()))
                .and_then(|key| match self.properties.get(&key) {
                    Some(&index) => Some(index),
                    None => {
                        self.properties.insert(key, self.out.len());
                        None
                    }
                });
            match merged_into {
                Some(index) => {
                    let first = &mut self.out[index];
                    first.end_line = first.end_line.max(sym.end_line);
                }
                None => {
                    sym.depth = depth;
                    self.out.push(sym);
                    child_depth = depth + 1;
                }
            }
        }

        let below = ancestors.child_of(node);
        let own = container_name(node, self.source, self.lang);
        let inner = own.as_deref().or(container);
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            self = self.collect(child, below, inner, child_depth);
        }
        self
    }
}

/// The id of the body a member belongs to (a class body, an interface body, an object literal),
/// or `usize::MAX` at the top level.
fn member_body_id(node: Node<'_>) -> usize {
    let mut cur = node.parent();
    while let Some(p) = cur {
        if matches!(
            p.kind(),
            "class_body"
                | "interface_body"
                | "object_type"
                | "object"
                | "block"
                | "body_statement"
                | "declaration_list"
                | "field_declaration_list"
        ) {
            return p.id();
        }
        cur = p.parent();
    }
    usize::MAX
}

fn classify_symbol_node(
    node: Node<'_>,
    ancestors: Ancestors<'_>,
    container: Option<&str>,
    source: &str,
    lang: AstLanguage,
) -> Option<AstSymbol> {
    let kind = node.kind();
    let sym_kind = match (lang, kind) {
        (AstLanguage::Rust, "function_item") => {
            if has_rust_test_attr(node, source) {
                SymbolKind::Test
            } else if is_inside_kind(node, &["impl_item", "trait_item"]) {
                SymbolKind::Method
            } else {
                SymbolKind::Function
            }
        }
        (AstLanguage::Rust, "function_signature_item") => SymbolKind::Method,
        (AstLanguage::Rust, "struct_item") => SymbolKind::Struct,
        (AstLanguage::Rust, "enum_item") => SymbolKind::Enum,
        (AstLanguage::Rust, "trait_item") => SymbolKind::Trait,
        (AstLanguage::Rust, "impl_item") => SymbolKind::Impl,
        (AstLanguage::Rust, "mod_item") => SymbolKind::Module,
        (AstLanguage::Rust, "const_item" | "static_item") => SymbolKind::Const,
        (AstLanguage::Rust, "type_item") => SymbolKind::TypeAlias,
        (AstLanguage::Rust, "macro_definition") => SymbolKind::Macro,
        (AstLanguage::Rust, "enum_variant") => SymbolKind::Variant,
        (AstLanguage::Rust, "field_declaration") => SymbolKind::Field,

        (
            AstLanguage::TypeScript | AstLanguage::Tsx | AstLanguage::JavaScript,
            "function_declaration",
        ) => SymbolKind::Function,
        (
            AstLanguage::TypeScript | AstLanguage::Tsx | AstLanguage::JavaScript,
            "method_definition" | "method_signature",
        )
        | (AstLanguage::TypeScript | AstLanguage::Tsx, "abstract_method_signature") => {
            js_member_function_kind(node, source)
        }
        (
            AstLanguage::TypeScript | AstLanguage::Tsx | AstLanguage::JavaScript,
            "class_declaration",
        )
        | (AstLanguage::TypeScript | AstLanguage::Tsx, "abstract_class_declaration") => {
            SymbolKind::Class
        }
        (AstLanguage::TypeScript | AstLanguage::Tsx, "interface_declaration") => {
            SymbolKind::Interface
        }
        (AstLanguage::TypeScript | AstLanguage::Tsx, "type_alias_declaration") => {
            SymbolKind::TypeAlias
        }
        (AstLanguage::TypeScript | AstLanguage::Tsx, "enum_declaration") => SymbolKind::Enum,
        (
            AstLanguage::TypeScript | AstLanguage::Tsx | AstLanguage::JavaScript,
            "public_field_definition",
        ) => SymbolKind::Field,
        // A property of an interface. A type literal's (`opts: { retries: number }`) stays a
        // field, as before: it is part of a type, not a member of one.
        (AstLanguage::TypeScript | AstLanguage::Tsx, "property_signature")
            if ancestors.parent_kind() == Some("interface_body") =>
        {
            SymbolKind::Property
        }
        (AstLanguage::TypeScript | AstLanguage::Tsx, "property_signature") => SymbolKind::Field,
        (
            AstLanguage::TypeScript | AstLanguage::Tsx | AstLanguage::JavaScript,
            "variable_declarator",
        ) => {
            let value_kind = node.child_by_field_name("value").map(|n| n.kind());
            if matches!(
                value_kind,
                Some("arrow_function" | "function_expression" | "function")
            ) {
                SymbolKind::Function
            } else if is_top_level_js_const(node) {
                SymbolKind::Const
            } else {
                return None;
            }
        }

        (AstLanguage::Python, "function_definition") => {
            let name = node_name(node, source)?;
            if name.starts_with("test_") {
                SymbolKind::Test
            } else if is_inside_kind(node, &["class_definition"]) {
                python_member_kind(ancestors, &name, source)
            } else {
                SymbolKind::Function
            }
        }
        (AstLanguage::Python, "class_definition") => SymbolKind::Class,
        (AstLanguage::Python, "assignment") if is_top_level_python_const(node, source) => {
            SymbolKind::Const
        }

        (AstLanguage::Go, "function_declaration") => {
            let name = node_name(node, source)?;
            if name.starts_with("Test") || name.starts_with("Benchmark") {
                SymbolKind::Test
            } else {
                SymbolKind::Function
            }
        }
        (AstLanguage::Go, "method_declaration" | "method_elem") => SymbolKind::Method,
        (AstLanguage::Go, "type_spec") => {
            match node.child_by_field_name("type").map(|n| n.kind()) {
                Some("interface_type") => SymbolKind::Interface,
                Some("struct_type") => SymbolKind::Struct,
                _ => SymbolKind::TypeAlias,
            }
        }
        (AstLanguage::Go, "const_spec") => SymbolKind::Const,

        (AstLanguage::C, "function_definition") => SymbolKind::Function,
        (AstLanguage::Cpp, "function_definition") => cpp_function_kind(node, ancestors, source),
        (AstLanguage::Cpp, "declaration") => cpp_member_declaration_kind(node, ancestors, source)?,
        (AstLanguage::Cpp, "field_declaration")
            if ancestors.parent_kind() == Some("field_declaration_list") =>
        {
            if cpp_function_target(node).is_some() {
                SymbolKind::Method
            } else {
                SymbolKind::Field
            }
        }
        (AstLanguage::Cpp, "namespace_definition") => SymbolKind::Module,
        (AstLanguage::C | AstLanguage::Cpp, "struct_specifier")
            if node.child_by_field_name("body").is_some() =>
        {
            SymbolKind::Struct
        }
        (AstLanguage::Cpp, "class_specifier") if node.child_by_field_name("body").is_some() => {
            SymbolKind::Class
        }
        (AstLanguage::C | AstLanguage::Cpp, "enum_specifier")
            if node.child_by_field_name("body").is_some() =>
        {
            SymbolKind::Enum
        }
        (AstLanguage::C | AstLanguage::Cpp, "preproc_def" | "preproc_function_def") => {
            SymbolKind::Macro
        }

        (AstLanguage::Java | AstLanguage::CSharp, "method_declaration") => SymbolKind::Method,
        (AstLanguage::Java | AstLanguage::CSharp, "class_declaration") => SymbolKind::Class,
        (AstLanguage::Java | AstLanguage::CSharp, "interface_declaration") => SymbolKind::Interface,
        (AstLanguage::Java | AstLanguage::CSharp, "enum_declaration") => SymbolKind::Enum,
        (AstLanguage::CSharp, "struct_declaration" | "record_declaration") => SymbolKind::Struct,
        (AstLanguage::Java | AstLanguage::CSharp, "constructor_declaration")
        | (AstLanguage::Java, "compact_constructor_declaration") => SymbolKind::Constructor,
        (AstLanguage::Java, "record_declaration") => SymbolKind::Struct,
        (AstLanguage::Java, "annotation_type_declaration") => SymbolKind::Interface,
        (AstLanguage::Java, "annotation_type_element_declaration") => SymbolKind::Method,
        (AstLanguage::CSharp, "destructor_declaration") => SymbolKind::Destructor,
        (
            AstLanguage::CSharp,
            "property_declaration" | "event_declaration" | "indexer_declaration",
        ) => SymbolKind::Property,
        (AstLanguage::CSharp, "variable_declarator")
            if ancestors.grandparent_kind() == Some("event_field_declaration") =>
        {
            SymbolKind::Property
        }

        (AstLanguage::Ruby, "method")
            if node_name(node, source).as_deref() == Some("initialize") =>
        {
            SymbolKind::Constructor
        }
        (AstLanguage::Ruby, "method" | "singleton_method") => SymbolKind::Method,
        (AstLanguage::Ruby, "simple_symbol")
            if ruby_attribute_call(ancestors, source).is_some() =>
        {
            SymbolKind::Property
        }
        (AstLanguage::Ruby, "class") => SymbolKind::Class,
        (AstLanguage::Ruby, "module") => SymbolKind::Module,

        (AstLanguage::Bash, "function_definition") => SymbolKind::Function,
        _ => return None,
    };

    // The node whose lines, first line and doc comment the symbol takes: the declaration a
    // member is written in, when one declaration lists several (`event A a, b;`,
    // `attr_reader :a, :b`).
    let mut outer = node;
    let name = if sym_kind == SymbolKind::Impl && lang == AstLanguage::Rust {
        rust_impl_name(node, source)?
    } else if lang == AstLanguage::Python && kind == "assignment" {
        node.child_by_field_name("left")
            .and_then(|n| n.utf8_text(source.as_bytes()).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())?
    } else if lang == AstLanguage::Cpp
        && matches!(
            kind,
            "function_definition" | "declaration" | "field_declaration"
        )
    {
        // A function is named by its declarator alone, never by an identifier found further in
        // (a parameter's type): one whose name is not understood is left out.
        if cpp_function_target(node).is_some() {
            cpp_function_name(node, source)?
        } else {
            node_name(node, source)?
        }
    } else if lang == AstLanguage::CSharp && kind == "destructor_declaration" {
        format!("~{}", node_name(node, source)?)
    } else if lang == AstLanguage::CSharp && kind == "indexer_declaration" {
        csharp_indexer_name(node, source)
    } else if lang == AstLanguage::CSharp && kind == "variable_declarator" {
        outer = ancestors.grandparent?;
        node_name(node, source)?
    } else if lang == AstLanguage::Ruby && kind == "simple_symbol" {
        outer = ruby_attribute_call(ancestors, source)?;
        let text = node.utf8_text(source.as_bytes()).ok()?;
        let name = text.trim().trim_start_matches(':');
        if name.is_empty() {
            return None;
        }
        name.to_string()
    } else {
        node_name(node, source)?
    };

    let start_line = outer.start_position().row as u32 + 1;
    let end_line = outer.end_position().row as u32 + 1;
    let sig = outer
        .utf8_text(source.as_bytes())
        .ok()
        .and_then(|txt| txt.lines().next())
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty());
    let container = own_container(node, source, lang).or_else(|| container.map(str::to_string));
    let doc_comment = extract_preceding_doc_comment(outer, source);

    Some(AstSymbol {
        name,
        kind: sym_kind,
        start_line,
        end_line,
        signature: sig,
        container,
        doc_comment,
        depth: 0,
    })
}

fn is_top_level_js_const(node: Node<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if parent.kind() != "lexical_declaration" {
        return false;
    }
    let Some(gp) = parent.parent() else {
        return false;
    };
    matches!(gp.kind(), "program" | "export_statement")
}

/// A method of a JavaScript/TypeScript class, object or interface: a `get`/`set` accessor is a
/// property, `constructor` in a class is the constructor, anything else a method.
fn js_member_function_kind(node: Node<'_>, source: &str) -> SymbolKind {
    let name = node.child_by_field_name("name");
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if Some(child) == name {
            break;
        }
        if matches!(child.kind(), "get" | "set") {
            return SymbolKind::Property;
        }
    }
    let is_constructor = node.kind() == "method_definition"
        && node.parent().is_some_and(|p| p.kind() == "class_body")
        && name
            .and_then(|n| n.utf8_text(source.as_bytes()).ok())
            .is_some_and(|n| n == "constructor");
    if is_constructor {
        SymbolKind::Constructor
    } else {
        SymbolKind::Method
    }
}

/// A function defined in a Python class: `__init__` is the constructor, `__del__` the
/// destructor, a function decorated as a property (`@property`, `@cached_property`, or the
/// `@x.setter` / `@x.deleter` of one) is a property, anything else a method.
///
/// Only a function defined in the class's own body is any of these; one nested in a method
/// stays a method, as before.
fn python_member_kind(ancestors: Ancestors<'_>, name: &str, source: &str) -> SymbolKind {
    let decorated = ancestors
        .parent
        .filter(|p| p.kind() == "decorated_definition");
    let body = match decorated {
        Some(_) => ancestors.grandparent,
        None => ancestors.parent,
    };
    let in_class_body = body.is_some_and(|b| {
        b.kind() == "block" && b.parent().is_some_and(|c| c.kind() == "class_definition")
    });
    if !in_class_body {
        return SymbolKind::Method;
    }
    match name {
        "__init__" => return SymbolKind::Constructor,
        "__del__" => return SymbolKind::Destructor,
        _ => {}
    }
    let Some(decorated) = decorated else {
        return SymbolKind::Method;
    };
    let mut cursor = decorated.walk();
    for decorator in decorated.children(&mut cursor) {
        if decorator.kind() != "decorator" {
            continue;
        }
        let Some(expr) = decorator.named_child(0) else {
            continue;
        };
        let text = |n: Node<'_>| n.utf8_text(source.as_bytes()).unwrap_or_default();
        let is_property = match expr.kind() {
            "identifier" => matches!(
                text(expr),
                "property" | "cached_property" | "abstractproperty"
            ),
            "attribute" => {
                let attribute = expr.child_by_field_name("attribute").map(text);
                let object_is_name = expr
                    .child_by_field_name("object")
                    .is_some_and(|o| o.kind() == "identifier");
                match attribute {
                    Some("cached_property" | "abstractproperty") => true,
                    Some("setter" | "getter" | "deleter") => object_is_name,
                    _ => false,
                }
            }
            _ => false,
        };
        if is_property {
            return SymbolKind::Property;
        }
    }
    SymbolKind::Method
}

/// The `attr_reader` / `attr_writer` / `attr_accessor` call (without a receiver) that `symbol`
/// is an argument of.
fn ruby_attribute_call<'a>(symbol: Ancestors<'a>, source: &str) -> Option<Node<'a>> {
    symbol.parent.filter(|p| p.kind() == "argument_list")?;
    let call = symbol.grandparent.filter(|c| c.kind() == "call")?;
    if call.child_by_field_name("receiver").is_some() {
        return None;
    }
    let method = call
        .child_by_field_name("method")?
        .utf8_text(source.as_bytes())
        .ok()?;
    matches!(method, "attr_reader" | "attr_writer" | "attr_accessor").then_some(call)
}

/// The `function_declarator` a C++ declarator declares, through pointer and reference
/// declarators (`int *f()`, `Foo &g()`, `Foo &&h()`). A reference declarator has no fields in
/// this grammar: what it declares is its one named child.
fn cpp_function_declarator(declarator: Node<'_>) -> Option<Node<'_>> {
    let mut cur = declarator;
    loop {
        match cur.kind() {
            "function_declarator" => return Some(cur),
            "pointer_declarator" => cur = cur.child_by_field_name("declarator")?,
            "reference_declarator" => cur = cur.named_child(0)?,
            _ => return None,
        }
    }
}

/// What a C++ function declarator names: the innermost scope it is qualified with
/// (`Foo` in `ns::Foo::bar`, `None` when unqualified) and the name node itself.
fn cpp_function_target<'a>(node: Node<'a>) -> Option<(Option<Node<'a>>, Node<'a>)> {
    let declarator = cpp_function_declarator(node.child_by_field_name("declarator")?)?;
    let mut name = declarator.child_by_field_name("declarator")?;
    // `void (*callback)(int);` declares a pointer to a function, not a function.
    if name.kind() == "parenthesized_declarator" {
        return None;
    }
    let mut scope = None;
    while name.kind() == "qualified_identifier" {
        scope = name.child_by_field_name("scope");
        name = name.child_by_field_name("name")?;
    }
    Some((scope, name))
}

/// The name of a C++ function: `~Foo` for a destructor, `operator==` for an operator, the last
/// segment of a qualified name, a template's name without its arguments. `None` for a name of
/// another shape (a conversion operator).
fn cpp_function_name(node: Node<'_>, source: &str) -> Option<String> {
    let (_, mut name) = cpp_function_target(node)?;
    if matches!(name.kind(), "template_function" | "template_method") {
        name = name.child_by_field_name("name")?;
    }
    if !matches!(
        name.kind(),
        "identifier" | "field_identifier" | "destructor_name" | "operator_name"
    ) {
        return None;
    }
    let text = name.utf8_text(source.as_bytes()).ok()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The scope a C++ function definition outside its class is qualified with (`Foo` in
/// `void Foo::bar() {}`), without template arguments.
fn cpp_definition_scope(node: Node<'_>, source: &str) -> Option<String> {
    let (scope, _) = cpp_function_target(node)?;
    let text = scope?.utf8_text(source.as_bytes()).ok()?;
    let base = strip_generics(text.trim());
    (!base.is_empty()).then_some(base)
}

/// The name of the class or struct whose body a node with these ancestors is a member of,
/// through a template, without template arguments (`Box` for `template<> class Box<int>`).
fn cpp_member_of(ancestors: Ancestors<'_>, source: &str) -> Option<String> {
    let mut body = ancestors.parent?;
    if body.kind() == "template_declaration" {
        body = ancestors.grandparent?;
    }
    if body.kind() != "field_declaration_list" {
        return None;
    }
    let name = strip_generics(&node_name(body.parent()?, source)?);
    (!name.is_empty()).then_some(name)
}

/// A C++ function definition: a constructor or destructor, in its class or qualified outside it
/// (`Foo::Foo()`, `Foo::~Foo()`), a method when defined in its class, otherwise a function.
fn cpp_function_kind(node: Node<'_>, ancestors: Ancestors<'_>, source: &str) -> SymbolKind {
    let Some((scope, name)) = cpp_function_target(node) else {
        return SymbolKind::Function;
    };
    if name.kind() == "destructor_name" {
        return SymbolKind::Destructor;
    }
    let text = name.utf8_text(source.as_bytes()).unwrap_or_default().trim();
    if let Some(scope) = scope {
        let scope = scope.utf8_text(source.as_bytes()).unwrap_or_default();
        return if strip_generics(scope.trim()) == text {
            SymbolKind::Constructor
        } else {
            SymbolKind::Function
        };
    }
    match cpp_member_of(ancestors, source) {
        Some(class) if node.child_by_field_name("type").is_none() && class == text => {
            SymbolKind::Constructor
        }
        Some(_) => SymbolKind::Method,
        None => SymbolKind::Function,
    }
}

/// A function declared in a C++ class body by a declaration rather than a field declaration: a
/// constructor or destructor (`Foo(int);`, `virtual ~Foo();`) or a member template
/// (`template <typename T> void visit(T);`). Declarations anywhere else (locals, prototypes)
/// are not symbols.
fn cpp_member_declaration_kind(
    node: Node<'_>,
    ancestors: Ancestors<'_>,
    source: &str,
) -> Option<SymbolKind> {
    let (scope, name) = cpp_function_target(node)?;
    if scope.is_some() {
        return None;
    }
    let class = cpp_member_of(ancestors, source)?;
    if name.kind() == "destructor_name" {
        return Some(SymbolKind::Destructor);
    }
    let is_constructor = node.child_by_field_name("type").is_none()
        && name.utf8_text(source.as_bytes()).ok()?.trim() == class;
    Some(if is_constructor {
        SymbolKind::Constructor
    } else {
        SymbolKind::Method
    })
}

/// A C# indexer is named by the types it is indexed with (`this[int]`, `this[string, int]`), so
/// overloads are entries of their own.
fn csharp_indexer_name(node: Node<'_>, source: &str) -> String {
    let mut types = Vec::new();
    if let Some(params) = node.child_by_field_name("parameters") {
        let mut cursor = params.walk();
        for param in params.named_children(&mut cursor) {
            if let Some(ty) = param
                .child_by_field_name("type")
                .and_then(|t| t.utf8_text(source.as_bytes()).ok())
            {
                types.push(ty.trim());
            }
        }
    }
    format!("this[{}]", types.join(", "))
}

fn is_top_level_python_const(node: Node<'_>, source: &str) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if parent.kind() != "expression_statement" {
        return false;
    }
    if parent.parent().map(|n| n.kind()) != Some("module") {
        return false;
    }
    let Some(left) = node.child_by_field_name("left") else {
        return false;
    };
    if left.kind() != "identifier" {
        return false;
    }
    left.utf8_text(source.as_bytes()).ok().is_some_and(|t| {
        t.len() >= 2
            && t.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    })
}

fn enclosing_container_name(node: Node<'_>, source: &str, lang: AstLanguage) -> Option<String> {
    if let Some(own) = own_container(node, source, lang) {
        return Some(own);
    }
    let mut cur = node.parent();
    while let Some(p) = cur {
        if let Some(name) = container_name(p, source, lang) {
            return Some(name);
        }
        cur = p.parent();
    }
    None
}

/// The container a symbol names itself, before any around it: a Go method's receiver type, the
/// class a C++ function defined outside it is qualified with (`void Foo::bar() {}`).
fn own_container(node: Node<'_>, source: &str, lang: AstLanguage) -> Option<String> {
    match (lang, node.kind()) {
        (AstLanguage::Go, "method_declaration") => {
            find_first_type_identifier(node.child_by_field_name("receiver")?, source)
        }
        (AstLanguage::Cpp, "function_definition") => cpp_definition_scope(node, source),
        _ => None,
    }
}

/// The name `node` gives the symbols inside it when it is a type, module or namespace.
fn container_name(node: Node<'_>, source: &str, lang: AstLanguage) -> Option<String> {
    match (lang, node.kind()) {
        (AstLanguage::Rust, "impl_item") => {
            let ty = node
                .child_by_field_name("type")?
                .utf8_text(source.as_bytes())
                .ok()?;
            let base = strip_generics(ty.trim());
            (!base.is_empty()).then_some(base)
        }
        (AstLanguage::Rust, "struct_item" | "enum_item" | "trait_item" | "mod_item")
        | (
            AstLanguage::TypeScript | AstLanguage::Tsx | AstLanguage::JavaScript,
            "class_declaration" | "interface_declaration" | "enum_declaration",
        )
        | (AstLanguage::TypeScript | AstLanguage::Tsx, "abstract_class_declaration")
        | (AstLanguage::Python, "class_definition")
        | (AstLanguage::Go, "type_spec")
        | (AstLanguage::C | AstLanguage::Cpp, "struct_specifier" | "class_specifier")
        | (AstLanguage::Cpp, "namespace_definition")
        | (AstLanguage::Java, "annotation_type_declaration")
        | (
            AstLanguage::Java | AstLanguage::CSharp,
            "class_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "struct_declaration"
            | "record_declaration",
        )
        | (AstLanguage::Ruby, "class" | "module") => node_name(node, source),
        _ => None,
    }
}

fn find_first_type_identifier(node: Node<'_>, source: &str) -> Option<String> {
    if node.kind() == "type_identifier" {
        return node
            .utf8_text(source.as_bytes())
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(found) = find_first_type_identifier(child, source) {
            return Some(found);
        }
    }
    None
}

fn strip_generics(ty: &str) -> String {
    let trimmed = ty.split('<').next().unwrap_or(ty).trim();
    trimmed
        .rsplit("::")
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

fn extract_preceding_doc_comment(node: Node<'_>, source: &str) -> Option<String> {
    // Walk backward across attributes/decorators and comments immediately above the item.
    let anchor = if node
        .parent()
        .is_some_and(|p| matches!(p.kind(), "export_statement" | "lexical_declaration"))
    {
        node.parent().unwrap_or(node)
    } else {
        node
    };
    let mut comments: Vec<String> = Vec::new();
    let mut expected_max_row = anchor.start_position().row;
    let mut prev = anchor.prev_sibling();
    while let Some(sib) = prev {
        let sk = sib.kind();
        if matches!(
            sk,
            "attribute_item" | "decorator" | "modifiers" | "annotation"
        ) {
            expected_max_row = sib.start_position().row;
            prev = sib.prev_sibling();
            continue;
        }
        if sk.contains("comment") {
            let end_row = sib.end_position().row;
            if expected_max_row.saturating_sub(end_row) > 1 {
                break;
            }
            if let Ok(raw) = sib.utf8_text(source.as_bytes()) {
                for line in raw.lines().rev() {
                    let cleaned = line
                        .trim()
                        .trim_start_matches("///")
                        .trim_start_matches("//!")
                        .trim_start_matches("//")
                        .trim_start_matches("/**")
                        .trim_start_matches("/*")
                        .trim_end_matches("*/")
                        .trim_start_matches('*')
                        .trim_start_matches('#')
                        .trim();
                    if !cleaned.is_empty() {
                        comments.push(cleaned.to_string());
                    }
                    if comments.len() >= 6 {
                        break;
                    }
                }
            }
            expected_max_row = sib.start_position().row;
            prev = sib.prev_sibling();
            if comments.len() >= 6 {
                break;
            }
        } else {
            break;
        }
    }
    if comments.is_empty() {
        return None;
    }
    comments.reverse();
    let joined = comments.join("\n");
    if joined.len() > 500 {
        let mut end = 500;
        while !joined.is_char_boundary(end) {
            end -= 1;
        }
        Some(format!("{}…", &joined[..end]))
    } else {
        Some(joined)
    }
}

fn node_name(node: Node<'_>, source: &str) -> Option<String> {
    if let Some(name_node) = node.child_by_field_name("name") {
        let text = name_node.utf8_text(source.as_bytes()).ok()?.trim();
        if !text.is_empty() {
            return Some(text.to_string());
        }
    }
    if let Some(decl) = node.child_by_field_name("declarator") {
        return find_first_identifier(decl, source);
    }
    None
}

fn find_first_identifier(node: Node<'_>, source: &str) -> Option<String> {
    if matches!(
        node.kind(),
        "identifier" | "field_identifier" | "type_identifier" | "word"
    ) {
        return node
            .utf8_text(source.as_bytes())
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(found) = find_first_identifier(child, source) {
            return Some(found);
        }
    }
    None
}

fn rust_impl_name(node: Node<'_>, source: &str) -> Option<String> {
    let ty = node
        .child_by_field_name("type")
        .and_then(|n| n.utf8_text(source.as_bytes()).ok())
        .map(str::trim)?;
    if let Some(tr) = node
        .child_by_field_name("trait")
        .and_then(|n| n.utf8_text(source.as_bytes()).ok())
        .map(str::trim)
    {
        Some(format!("{tr} for {ty}"))
    } else {
        Some(ty.to_string())
    }
}

fn has_rust_test_attr(node: Node<'_>, source: &str) -> bool {
    let mut prev = node.prev_sibling();
    while let Some(sib) = prev {
        if sib.kind() == "attribute_item" {
            if let Ok(text) = sib.utf8_text(source.as_bytes())
                && text.contains("test")
            {
                return true;
            }
            prev = sib.prev_sibling();
        } else {
            break;
        }
    }
    false
}

fn is_inside_kind(node: Node<'_>, kinds: &[&str]) -> bool {
    let mut cur = node.parent();
    while let Some(p) = cur {
        if kinds.contains(&p.kind()) {
            return true;
        }
        cur = p.parent();
    }
    false
}

/// Tokenizes `source` per line using `tree-sitter` for fast terminal syntax highlighting.
/// Enforces the 256 KiB cap (`MAX_SYNTAX_HIGHLIGHT_BYTES`).
///
/// A markup, data or configuration file (YAML, HTML, JSON, TOML, CSS, SQL, XML/SVG, Markdown,
/// Dockerfile, Make, PHP, HCL, Protocol Buffers, diff) is coloured by its own grammar when the
/// `syntax-languages` feature is on; every other file by the language of its extension.
pub fn tokenize_lines(path: &str, source: &str) -> Vec<Vec<SyntaxSpan>> {
    if source.is_empty() || source.len() > MAX_SYNTAX_HIGHLIGHT_BYTES {
        return empty_lines(source);
    }
    #[cfg(feature = "syntax-languages")]
    if let Some(lang) = markup::Language::from_path(path) {
        return markup::tokenize(lang, source);
    }
    match AstLanguage::from_path(path) {
        Some(lang) => tokenize_with(lang, source),
        None => empty_lines(source),
    }
}

/// The size cap on a Markdown fence tokenized by [`tokenize_fence_lines`]. A fence is laid out on
/// a frontend's UI thread (the terminal app reads a document's fences while it draws), while a
/// file is tokenized on the worker, so a fence is cut sooner: the longest fenced block that still
/// gets colours, and anything above it stays plain.
pub const MAX_FENCE_HIGHLIGHT_BYTES: usize = 64 * 1024;

/// Tokenizes the code of one Markdown fenced code block. `fence_lang` is the fence's info string
/// (`yaml`, `html`, `rust`, `c++`, `shell`, ...), matched without case, and may carry attributes
/// after the language. Returns one empty list per line for a fence whose language is not known.
pub fn tokenize_fence_lines(fence_lang: &str, source: &str) -> Vec<Vec<SyntaxSpan>> {
    if source.is_empty() || source.len() > MAX_FENCE_HIGHLIGHT_BYTES {
        return empty_lines(source);
    }
    #[cfg(feature = "syntax-languages")]
    if let Some(lang) = markup::Language::from_fence(fence_lang) {
        return markup::tokenize(lang, source);
    }
    match AstLanguage::from_fence(fence_lang) {
        Some(lang) => tokenize_with(lang, source),
        None => empty_lines(source),
    }
}

/// The language name of a Markdown fence info string: its first word, without a surrounding
/// `{.` / `}` and in lowercase.
pub(super) fn fence_word(lang: &str) -> Option<String> {
    let word = lang
        .trim()
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .next()?
        .trim_start_matches(['{', '.'])
        .trim_end_matches('}');
    (!word.is_empty()).then(|| word.to_ascii_lowercase())
}

fn empty_lines(source: &str) -> Vec<Vec<SyntaxSpan>> {
    vec![Vec::new(); compute_line_starts(source).len()]
}

fn tokenize_with(lang: AstLanguage, source: &str) -> Vec<Vec<SyntaxSpan>> {
    let mut parser = Parser::new();
    if parser.set_language(&lang.ts_language()).is_err() {
        return empty_lines(source);
    }
    let Some(tree) = parser.parse(source, None) else {
        return empty_lines(source);
    };
    let mut raw_tokens: Vec<(usize, usize, SyntaxTokenKind)> = Vec::new();
    collect_leaf_tokens(tree.root_node(), source, &mut raw_tokens);
    spans_by_line(source, raw_tokens)
}

/// Splits byte-range tokens into per-line spans: a token that runs over several lines is cut at
/// each of them, and CRLF's `\r` is left out of the span.
fn spans_by_line(
    source: &str,
    raw_tokens: Vec<(usize, usize, SyntaxTokenKind)>,
) -> Vec<Vec<SyntaxSpan>> {
    let line_starts = compute_line_starts(source);
    let line_count = line_starts.len();
    let mut per_line: Vec<Vec<SyntaxSpan>> = vec![Vec::new(); line_count];

    for (start, end, kind) in raw_tokens {
        if kind == SyntaxTokenKind::Plain || start >= end || end > source.len() {
            continue;
        }
        let mut line_idx = match line_starts.binary_search(&start) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        while line_idx < line_count {
            let ls = line_starts[line_idx];
            let le = if line_idx + 1 < line_count {
                line_starts[line_idx + 1]
                    .saturating_sub(1)
                    .min(source.len())
            } else {
                source.len()
            };
            // Trim trailing \r if CRLF
            let le_clean = if le > ls && source.as_bytes().get(le - 1) == Some(&b'\r') {
                le - 1
            } else {
                le
            };
            if ls >= end {
                break;
            }
            let s = start.max(ls);
            let e = end.min(le_clean);
            if s < e && source.is_char_boundary(s) && source.is_char_boundary(e) {
                per_line[line_idx].push(SyntaxSpan {
                    start: s - ls,
                    end: e - ls,
                    kind,
                });
            }
            line_idx += 1;
        }
    }

    per_line
}

fn compute_line_starts(source: &str) -> Vec<usize> {
    if source.is_empty() {
        return Vec::new();
    }
    let mut starts = vec![0usize];
    for (idx, b) in source.bytes().enumerate() {
        if b == b'\n' && idx + 1 < source.len() {
            starts.push(idx + 1);
        }
    }
    starts
}

/// Walks the tree iteratively, so a file nested thousands of levels deep cannot exhaust the
/// stack. A comment, a string literal or an attribute is coloured whole and its children are not
/// visited. The walk carries the ancestors' kinds and the field of the node it is on, because
/// `Node::parent` searches from the root and the walk would otherwise be quadratic in the depth.
fn collect_leaf_tokens(
    root: Node<'_>,
    source: &str,
    out: &mut Vec<(usize, usize, SyntaxTokenKind)>,
) {
    let mut cursor = root.walk();
    let mut ancestors: Vec<&str> = Vec::new();
    loop {
        let node = cursor.node();
        let kind = node.kind();
        let parent_kind = ancestors.last().copied().unwrap_or("");
        let mut descend = true;

        // Treat comments and string literals as atomic highlighted spans (even if they have
        // children).
        if kind.contains("comment") {
            out.push((node.start_byte(), node.end_byte(), SyntaxTokenKind::Comment));
            descend = false;
        } else if matches!(
            kind,
            "string_literal"
                | "raw_string_literal"
                | "char_literal"
                | "string"
                | "template_string"
                | "interpreted_string_literal"
                | "raw_string"
                | "string_content"
        ) {
            out.push((node.start_byte(), node.end_byte(), SyntaxTokenKind::String));
            descend = false;
        } else if kind == "attribute_item" || kind == "inner_attribute_item" || kind == "decorator"
        {
            out.push((
                node.start_byte(),
                node.end_byte(),
                SyntaxTokenKind::Attribute,
            ));
            descend = false;
        } else if node.child_count() == 0 {
            let token = classify_leaf(node, parent_kind, cursor.field_name(), source);
            if token != SyntaxTokenKind::Plain {
                out.push((node.start_byte(), node.end_byte(), token));
            }
            descend = false;
        }

        if descend && cursor.goto_first_child() {
            ancestors.push(kind);
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return;
            }
            ancestors.pop();
        }
    }
}

fn classify_leaf(
    node: Node<'_>,
    parent_kind: &str,
    field: Option<&str>,
    source: &str,
) -> SyntaxTokenKind {
    let kind = node.kind();
    let text = node.utf8_text(source.as_bytes()).unwrap_or("");

    if kind.contains("number")
        || kind.contains("integer")
        || kind.contains("float")
        || kind == "boolean_literal"
        || matches!(
            text,
            "true" | "false" | "None" | "null" | "nil" | "undefined"
        )
    {
        return SyntaxTokenKind::Number;
    }

    if kind == "type_identifier"
        || kind == "primitive_type"
        || kind == "predefined_type"
        || kind == "builtin_type"
    {
        return SyntaxTokenKind::Type;
    }

    if kind == "identifier" || kind == "field_identifier" {
        if (parent_kind.contains("function")
            || parent_kind.contains("method")
            || parent_kind == "call_expression"
            || parent_kind == "call")
            && matches!(field, Some("name") | Some("function"))
        {
            return SyntaxTokenKind::Function;
        }
        if text.len() >= 2
            && text
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            return SyntaxTokenKind::Constant;
        }
        return SyntaxTokenKind::Plain;
    }

    if !node.is_named() {
        if text.chars().all(|c| c.is_ascii_alphabetic() || c == '_') && !text.is_empty() {
            return SyntaxTokenKind::Keyword;
        }
        if matches!(
            text,
            "+" | "-"
                | "*"
                | "/"
                | "%"
                | "="
                | "=="
                | "!="
                | "<"
                | "<="
                | ">"
                | ">="
                | "&&"
                | "||"
                | "!"
                | "&"
                | "|"
                | "^"
                | "->"
                | "=>"
                | "::"
                | ".."
                | "..="
        ) {
            return SyntaxTokenKind::Operator;
        }
        return SyntaxTokenKind::Punctuation;
    }

    SyntaxTokenKind::Plain
}

impl AstLanguage {
    /// Returns `true` when two languages share a compatible module/symbol ecosystem
    /// (e.g., TypeScript, TSX, and JavaScript; C and C++).
    pub const fn same_family(self, other: Self) -> bool {
        match (self, other) {
            (
                Self::TypeScript | Self::Tsx | Self::JavaScript,
                Self::TypeScript | Self::Tsx | Self::JavaScript,
            ) => true,
            (Self::C | Self::Cpp, Self::C | Self::Cpp) => true,
            _ => self as u8 == other as u8,
        }
    }
}

/// Extracts interactive identifier occurrences per 0-based line using `tree-sitter`
/// (with a lightweight ASCII identifier fallback for unsupported languages).
/// Strictly bounded by `MAX_SYNTAX_HIGHLIGHT_BYTES` (256 KiB).
pub fn extract_line_identifiers(path: &str, source: &str) -> Vec<Vec<LineIdentifier>> {
    let line_starts = compute_line_starts(source);
    let line_count = line_starts.len();
    let mut per_line: Vec<Vec<LineIdentifier>> = vec![Vec::new(); line_count];

    if source.is_empty() || source.len() > MAX_SYNTAX_HIGHLIGHT_BYTES {
        return per_line;
    }

    let Some(lang) = AstLanguage::from_path(path) else {
        return fallback_line_identifiers(source, &line_starts);
    };
    let mut parser = Parser::new();
    if parser.set_language(&lang.ts_language()).is_err() {
        return fallback_line_identifiers(source, &line_starts);
    }
    let Some(tree) = parser.parse(source, None) else {
        return fallback_line_identifiers(source, &line_starts);
    };

    collect_line_identifiers(tree.root_node(), source, &line_starts, &mut per_line);
    for line_ids in &mut per_line {
        line_ids.sort_by_key(|id| id.start_byte);
        line_ids.dedup_by(|a, b| a.start_byte == b.start_byte && a.end_byte == b.end_byte);
    }
    per_line
}

/// Resolves the best interactive identifier at 1-based `line` and optional 0-based byte `col_byte`.
///
/// When `col_byte` is `Some(col)`, picks the identifier covering `col` (or the nearest one on the
/// line). When `col_byte` is `None` (e.g., line-oriented Vim `gd`/`K` in TUI), prefers a
/// non-definition call/type/member identifier on that line, falling back to the first identifier.
pub fn extract_identifier_at(
    path: &str,
    source: &str,
    line: u32,
    col_byte: Option<usize>,
) -> Option<LineIdentifier> {
    if line == 0 {
        return None;
    }
    let all = extract_line_identifiers(path, source);
    let ids = all.get((line - 1) as usize)?;
    if ids.is_empty() {
        return None;
    }

    if let Some(col) = col_byte {
        if let Some(exact) = ids
            .iter()
            .find(|id| id.start_byte <= col && col <= id.end_byte)
        {
            return Some(exact.clone());
        }
        return ids
            .iter()
            .min_by_key(|id| {
                if col < id.start_byte {
                    id.start_byte - col
                } else {
                    col.saturating_sub(id.end_byte)
                }
            })
            .cloned();
    }

    // Line-level heuristic: prefer non-definition calls > non-definition qualified/type ids >
    // any non-definition identifier > first identifier on the line.
    ids.iter()
        .max_by_key(|id| {
            let mut score: i32 = 0;
            if !id.is_definition {
                score += 100;
            }
            if id.is_call {
                score += 40;
            }
            if id.qualifier.is_some() {
                score += 20;
            }
            if id
                .name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
            {
                score += 15;
            }
            if id.name.len() <= 1 {
                score -= 30;
            }
            // Slight preference for earlier tokens when scores tie.
            (score, std::cmp::Reverse(id.start_byte))
        })
        .cloned()
}

/// Returns the enclosing container name (`impl Foo`, `class Bar`, `trait Baz`) around 1-based `line`.
pub fn enclosing_container_at(path: &str, source: &str, line: u32) -> Option<String> {
    if line == 0 || source.is_empty() || source.len() > MAX_SYNTAX_HIGHLIGHT_BYTES {
        return None;
    }
    let lang = AstLanguage::from_path(path)?;
    let mut parser = Parser::new();
    parser.set_language(&lang.ts_language()).ok()?;
    let tree = parser.parse(source, None)?;
    let row = (line - 1) as usize;
    let point = tree_sitter::Point::new(row, 0);
    let node = tree
        .root_node()
        .descendant_for_point_range(point, tree_sitter::Point::new(row, usize::MAX / 2))?;
    enclosing_container_name(node, source, lang)
}

/// Looks up a local variable or parameter binding named `name` inside the enclosing function/method
/// containing 1-based `line`, occurring at or before `line`.
pub fn extract_local_binding(path: &str, source: &str, line: u32, name: &str) -> Option<AstSymbol> {
    if line == 0
        || name.is_empty()
        || source.is_empty()
        || source.len() > MAX_SYNTAX_HIGHLIGHT_BYTES
    {
        return None;
    }
    let lang = AstLanguage::from_path(path)?;
    let mut parser = Parser::new();
    parser.set_language(&lang.ts_language()).ok()?;
    let tree = parser.parse(source, None)?;
    let row = (line - 1) as usize;
    let mut cur = tree.root_node().descendant_for_point_range(
        tree_sitter::Point::new(row, 0),
        tree_sitter::Point::new(row, 0),
    )?;

    // Ascend to enclosing function / method node.
    let fn_node = loop {
        if matches!(
            cur.kind(),
            "function_item"
                | "function_declaration"
                | "function_definition"
                | "method_definition"
                | "method_declaration"
                | "arrow_function"
                | "closure_expression"
                | "method"
                | "singleton_method"
        ) {
            break cur;
        }
        cur = cur.parent()?;
    };

    let mut found: Option<AstSymbol> = None;
    collect_local_binding(fn_node, source, line, name, &mut found);
    found
}

fn collect_local_binding(
    node: Node<'_>,
    source: &str,
    target_line: u32,
    name: &str,
    best: &mut Option<AstSymbol>,
) {
    let node_line = node.start_position().row as u32 + 1;
    if node_line > target_line {
        return;
    }

    let k = node.kind();
    if matches!(
        k,
        "parameter"
            | "required_parameter"
            | "optional_parameter"
            | "formal_parameter"
            | "parameter_declaration"
            | "let_declaration"
            | "variable_declarator"
            | "short_var_declaration"
            | "assignment"
    ) {
        let pat_node = node
            .child_by_field_name("pattern")
            .or_else(|| node.child_by_field_name("name"))
            .or_else(|| node.child_by_field_name("left"))
            .unwrap_or(node);
        if subtree_contains_ident(pat_node, source, name) {
            let sig = node
                .utf8_text(source.as_bytes())
                .ok()
                .and_then(|s| s.lines().next())
                .map(|l| l.trim().to_string());
            let end_line = node.end_position().row as u32 + 1;
            // Prefer the closest prior declaration (latest line <= target_line).
            if best.as_ref().is_none_or(|b| node_line >= b.start_line) {
                *best = Some(AstSymbol {
                    name: name.to_string(),
                    kind: SymbolKind::Variable,
                    start_line: node_line,
                    end_line,
                    signature: sig,
                    container: None,
                    doc_comment: None,
                    depth: 0,
                });
            }
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_local_binding(child, source, target_line, name, best);
    }
}

fn subtree_contains_ident(node: Node<'_>, source: &str, name: &str) -> bool {
    if matches!(
        node.kind(),
        "identifier" | "shorthand_field_identifier" | "field_identifier"
    ) && node.utf8_text(source.as_bytes()).ok() == Some(name)
    {
        return true;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if subtree_contains_ident(child, source, name) {
            return true;
        }
    }
    false
}

/// Extracts file-level import / `use` / `include` hints from `source`.
pub fn extract_imports(path: &str, source: &str) -> Vec<ImportHint> {
    if source.is_empty() || source.len() > MAX_SYNTAX_HIGHLIGHT_BYTES {
        return Vec::new();
    }
    let Some(lang) = AstLanguage::from_path(path) else {
        return Vec::new();
    };
    let mut parser = Parser::new();
    if parser.set_language(&lang.ts_language()).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    collect_imports(tree.root_node(), source, lang, &mut out);
    out
}

fn collect_imports(node: Node<'_>, source: &str, lang: AstLanguage, out: &mut Vec<ImportHint>) {
    let k = node.kind();
    let is_import = match lang {
        AstLanguage::Rust => k == "use_declaration",
        AstLanguage::TypeScript | AstLanguage::Tsx | AstLanguage::JavaScript => {
            k == "import_statement"
        }
        AstLanguage::Python => matches!(k, "import_statement" | "import_from_statement"),
        AstLanguage::Go => k == "import_spec",
        AstLanguage::C | AstLanguage::Cpp => k == "preproc_include",
        AstLanguage::Java => k == "import_declaration",
        AstLanguage::CSharp => k == "using_directive",
        _ => false,
    };

    if is_import {
        if let Ok(raw) = node.utf8_text(source.as_bytes()) {
            let hint = parse_import_hint(raw, lang);
            if !hint.path_segments.is_empty() || !hint.imported_names.is_empty() {
                out.push(hint);
            }
        }
        return;
    }

    // Only descend into top-level / module blocks to stay fast.
    if matches!(
        k,
        "source_file"
            | "program"
            | "module"
            | "translation_unit"
            | "compilation_unit"
            | "import_declaration"
            | "import_spec_list"
            | "declaration_list"
            | "mod_item"
    ) {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            collect_imports(child, source, lang, out);
        }
    }
}

fn parse_import_hint(raw: &str, lang: AstLanguage) -> ImportHint {
    let cleaned = raw.trim().trim_end_matches(';').trim();
    let mut imported_names = Vec::new();
    let mut path_segments = Vec::new();

    match lang {
        AstLanguage::Rust => {
            // e.g. `use crate::store::{ReviewStore, DiffSide}` or `use super::ast::AstSymbol`
            let body = cleaned
                .trim_start_matches("pub")
                .trim()
                .trim_start_matches("use")
                .trim();
            if let Some((prefix, rest)) = body.split_once('{') {
                for seg in prefix.split("::") {
                    let s = seg.trim();
                    if !s.is_empty() && !matches!(s, "crate" | "self" | "super") {
                        path_segments.push(s.to_string());
                    }
                }
                let inner = rest.trim_end_matches('}');
                for item in inner.split(',') {
                    let name = item
                        .split(" as ")
                        .next()
                        .unwrap_or(item)
                        .rsplit("::")
                        .next()
                        .unwrap_or("")
                        .trim();
                    if !name.is_empty() && name != "*" && name != "self" {
                        imported_names.push(name.to_string());
                    }
                }
            } else {
                let path_part = body.split(" as ").next().unwrap_or(body).trim();
                let segs: Vec<&str> = path_part.split("::").map(str::trim).collect();
                for (idx, seg) in segs.iter().enumerate() {
                    if seg.is_empty() || matches!(*seg, "crate" | "self" | "super" | "*") {
                        continue;
                    }
                    if idx + 1 == segs.len() {
                        imported_names.push((*seg).to_string());
                    }
                    path_segments.push((*seg).to_string());
                }
            }
        }
        AstLanguage::TypeScript | AstLanguage::Tsx | AstLanguage::JavaScript => {
            // Extract named imports inside `{ ... }` and string path after `from`.
            if let Some((_, rest)) = cleaned.split_once('{')
                && let Some((inner, _)) = rest.split_once('}')
            {
                for item in inner.split(',') {
                    let name = item.split(" as ").next().unwrap_or(item).trim();
                    if !name.is_empty() {
                        imported_names.push(name.to_string());
                    }
                }
            }
            if let Some(quoted) = extract_quoted_string(cleaned) {
                for seg in quoted.split('/') {
                    let s = seg
                        .trim()
                        .trim_end_matches(".ts")
                        .trim_end_matches(".tsx")
                        .trim_end_matches(".js")
                        .trim_end_matches(".jsx");
                    if !s.is_empty() && s != "." && s != ".." {
                        path_segments.push(s.to_string());
                    }
                }
            }
        }
        AstLanguage::Python => {
            if let Some(rest) = cleaned.strip_prefix("from ") {
                if let Some((module_part, names_part)) = rest.split_once(" import ") {
                    for seg in module_part.trim().trim_start_matches('.').split('.') {
                        let s = seg.trim();
                        if !s.is_empty() {
                            path_segments.push(s.to_string());
                        }
                    }
                    for item in names_part.trim_matches(&['(', ')'][..]).split(',') {
                        let name = item.split(" as ").next().unwrap_or(item).trim();
                        if !name.is_empty() && name != "*" {
                            imported_names.push(name.to_string());
                        }
                    }
                }
            } else if let Some(rest) = cleaned.strip_prefix("import ") {
                for item in rest.split(',') {
                    let path_part = item.split(" as ").next().unwrap_or(item).trim();
                    for seg in path_part.split('.') {
                        let s = seg.trim();
                        if !s.is_empty() {
                            path_segments.push(s.to_string());
                        }
                    }
                    if let Some(last) = path_part.rsplit('.').next()
                        && !last.is_empty()
                    {
                        imported_names.push(last.to_string());
                    }
                }
            }
        }
        AstLanguage::Go | AstLanguage::C | AstLanguage::Cpp => {
            if let Some(quoted) = extract_quoted_string(cleaned) {
                for seg in quoted.split('/') {
                    let s = seg.trim().trim_end_matches(".h").trim_end_matches(".hpp");
                    if !s.is_empty() {
                        path_segments.push(s.to_string());
                    }
                }
            }
        }
        AstLanguage::Java | AstLanguage::CSharp => {
            let body = cleaned
                .trim_start_matches("import")
                .trim_start_matches("using")
                .trim()
                .trim_start_matches("static")
                .trim();
            let segs: Vec<&str> = body.split('.').map(str::trim).collect();
            for (idx, seg) in segs.iter().enumerate() {
                if seg.is_empty() || *seg == "*" {
                    continue;
                }
                if idx + 1 == segs.len() {
                    imported_names.push((*seg).to_string());
                }
                path_segments.push((*seg).to_string());
            }
        }
        _ => {}
    }

    ImportHint {
        raw_path: cleaned.to_string(),
        imported_names,
        path_segments,
    }
}

fn extract_quoted_string(s: &str) -> Option<&str> {
    for (open, close) in [('"', '"'), ('\'', '\''), ('<', '>')] {
        if let Some(start) = s.find(open) {
            let rest = &s[start + 1..];
            if let Some(end) = rest.find(close) {
                return Some(&rest[..end]);
            }
        }
    }
    None
}

fn collect_line_identifiers(
    node: Node<'_>,
    source: &str,
    line_starts: &[usize],
    per_line: &mut [Vec<LineIdentifier>],
) {
    let kind = node.kind();
    // Skip comments and string literals completely.
    if kind.contains("comment")
        || matches!(
            kind,
            "string_literal"
                | "raw_string_literal"
                | "char_literal"
                | "string"
                | "template_string"
                | "interpreted_string_literal"
                | "raw_string"
                | "string_content"
        )
    {
        return;
    }

    if node.child_count() == 0
        && matches!(
            kind,
            "identifier"
                | "type_identifier"
                | "field_identifier"
                | "property_identifier"
                | "shorthand_property_identifier"
                | "shorthand_property_identifier_pattern"
                | "constant"
                | "simple_identifier"
        )
    {
        let start = node.start_byte();
        let end = node.end_byte();
        if start < end
            && end <= source.len()
            && let Ok(text) = node.utf8_text(source.as_bytes())
        {
            let name = text.trim();
            if !name.is_empty() && !is_non_navigable_ident(name) {
                let line_idx = match line_starts.binary_search(&start) {
                    Ok(i) => i,
                    Err(i) => i.saturating_sub(1),
                };
                if let Some(ls) = line_starts.get(line_idx).copied()
                    && start >= ls
                {
                    let (qualifier, is_call, is_member_access, is_self_receiver, is_definition) =
                        analyze_ident_context(node, source);
                    if let Some(bucket) = per_line.get_mut(line_idx) {
                        bucket.push(LineIdentifier {
                            name: name.to_string(),
                            start_byte: start - ls,
                            end_byte: end - ls,
                            qualifier,
                            is_call,
                            is_member_access,
                            is_self_receiver,
                            is_definition,
                        });
                    }
                }
            }
        }
        return;
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_line_identifiers(child, source, line_starts, per_line);
    }
}

fn is_non_navigable_ident(name: &str) -> bool {
    matches!(
        name,
        "self"
            | "Self"
            | "this"
            | "super"
            | "crate"
            | "true"
            | "false"
            | "None"
            | "null"
            | "nil"
            | "undefined"
            | "_"
            | "bool"
            | "char"
            | "str"
            | "usize"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "f32"
            | "f64"
            | "void"
            | "int"
            | "float"
            | "string"
            | "number"
            | "boolean"
            | "any"
            | "unknown"
            | "never"
    )
}

fn analyze_ident_context(node: Node<'_>, source: &str) -> (Option<String>, bool, bool, bool, bool) {
    let mut qualifier: Option<String> = None;
    let mut is_call = false;
    let mut is_member_access = false;
    let mut is_self_receiver = false;
    let mut is_definition = false;

    let Some(parent) = node.parent() else {
        return (None, false, false, false, false);
    };
    let pk = parent.kind();

    // Check if this identifier is the defining name of a declaration.
    if parent.child_by_field_name("name").map(|n| n.id()) == Some(node.id())
        && matches!(
            pk,
            "function_item"
                | "function_signature_item"
                | "struct_item"
                | "enum_item"
                | "trait_item"
                | "mod_item"
                | "const_item"
                | "static_item"
                | "type_item"
                | "macro_definition"
                | "enum_variant"
                | "field_declaration"
                | "function_declaration"
                | "method_definition"
                | "method_signature"
                | "class_declaration"
                | "interface_declaration"
                | "type_alias_declaration"
                | "enum_declaration"
                | "function_definition"
                | "class_definition"
                | "method_declaration"
                | "type_spec"
                | "const_spec"
                | "struct_declaration"
                | "record_declaration"
                | "method"
                | "singleton_method"
                | "class"
                | "module"
        )
    {
        is_definition = true;
    }

    // Direct call: `foo(...)` or `foo!(...)`
    if matches!(pk, "call_expression" | "call" | "macro_invocation")
        && (parent.child_by_field_name("function").map(|n| n.id()) == Some(node.id())
            || parent.child_by_field_name("macro").map(|n| n.id()) == Some(node.id()))
    {
        is_call = true;
    }

    // Qualified path: `crate::store::ReviewStore`, `Config::new`, `Self::open`
    if matches!(
        pk,
        "scoped_identifier" | "scoped_type_identifier" | "qualified_identifier"
    ) && parent.child_by_field_name("name").map(|n| n.id()) == Some(node.id())
    {
        if let Some(path_node) = parent.child_by_field_name("path")
            && let Ok(txt) = path_node.utf8_text(source.as_bytes())
        {
            let q = txt.trim().to_string();
            if q == "Self" || q == "self" {
                is_self_receiver = true;
            }
            if !q.is_empty() {
                qualifier = Some(q);
            }
        }
        if let Some(gp) = parent.parent()
            && matches!(gp.kind(), "call_expression" | "call")
            && gp.child_by_field_name("function").map(|n| n.id()) == Some(parent.id())
        {
            is_call = true;
        }
    }

    // Member/method access: `obj.field`, `self.helper()`, `this.render()`, `pkg.Func()`
    if matches!(
        pk,
        "field_expression" | "member_expression" | "attribute" | "selector_expression"
    ) {
        let member_child = parent
            .child_by_field_name("field")
            .or_else(|| parent.child_by_field_name("property"))
            .or_else(|| parent.child_by_field_name("attribute"));
        if member_child.map(|n| n.id()) == Some(node.id()) {
            is_member_access = true;
            let recv_node = parent
                .child_by_field_name("value")
                .or_else(|| parent.child_by_field_name("object"))
                .or_else(|| parent.child_by_field_name("operand"));
            if let Some(recv) = recv_node
                && let Ok(txt) = recv.utf8_text(source.as_bytes())
            {
                let q = txt.trim().to_string();
                if matches!(q.as_str(), "self" | "this" | "Self") {
                    is_self_receiver = true;
                }
                if !q.is_empty() {
                    qualifier = Some(q);
                }
            }
            if let Some(gp) = parent.parent()
                && matches!(gp.kind(), "call_expression" | "call")
                && gp.child_by_field_name("function").map(|n| n.id()) == Some(parent.id())
            {
                is_call = true;
            }
        }
    }

    (
        qualifier,
        is_call,
        is_member_access,
        is_self_receiver,
        is_definition,
    )
}

fn fallback_line_identifiers(source: &str, line_starts: &[usize]) -> Vec<Vec<LineIdentifier>> {
    let mut per_line = Vec::with_capacity(line_starts.len());
    for (idx, &ls) in line_starts.iter().enumerate() {
        let le = if idx + 1 < line_starts.len() {
            line_starts[idx + 1].saturating_sub(1).min(source.len())
        } else {
            source.len()
        };
        let line = source
            .get(ls..le)
            .unwrap_or("")
            .strip_suffix('\r')
            .unwrap_or_else(|| source.get(ls..le).unwrap_or(""));
        let mut ids = Vec::new();
        let bytes = line.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            // Stop at simple line comments.
            if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
                break;
            }
            if bytes[i] == b'#' {
                break;
            }
            if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
                let start = i;
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let name = &line[start..i];
                if name.len() >= 2 && !is_non_navigable_ident(name) {
                    let is_call = bytes.get(i) == Some(&b'(');
                    let is_member_access = start > 0 && bytes[start - 1] == b'.';
                    ids.push(LineIdentifier {
                        name: name.to_string(),
                        start_byte: start,
                        end_byte: i,
                        qualifier: None,
                        is_call,
                        is_member_access,
                        is_self_receiver: false,
                        is_definition: false,
                    });
                }
            } else {
                i += 1;
            }
        }
        per_line.push(ids);
    }
    per_line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_rust_changed_symbols_added_modified_removed() {
        let old = r#"
pub struct Config {
    pub port: u16,
}

pub fn keep_me() -> i32 {
    1
}

pub fn old_helper() -> i32 {
    2
}

pub fn compute(x: i32) -> i32 {
    x + 1
}
"#;
        let new = r#"
pub struct Config {
    pub port: u16,
}

pub fn keep_me() -> i32 {
    1
}

pub fn compute(x: i32) -> i32 {
    x * 2
}

#[test]
fn test_compute() {
    assert_eq!(compute(3), 6);
}
"#;
        let diff = crate::diff::compute_file_diff(
            "src/lib.rs",
            None,
            old,
            new,
            &crate::diff::DiffOptions::default(),
        );
        let (old_lines, new_lines) = diff.changed_line_sets();
        let syms = extract_changed_symbols("src/lib.rs", old, new, &old_lines, &new_lines);

        assert!(
            syms.iter()
                .any(|s| s.name == "old_helper" && s.change == SymbolChangeKind::Removed)
        );
        assert!(
            syms.iter()
                .any(|s| s.name == "compute" && s.change == SymbolChangeKind::Modified)
        );
        assert!(syms.iter().any(|s| s.name == "test_compute"
            && s.kind == SymbolKind::Test
            && s.change == SymbolChangeKind::Added));
        assert!(!syms.iter().any(|s| s.name == "keep_me"));
    }

    #[test]
    fn tokenizes_rust_lines_and_respects_size_cap() {
        let src = "// comment\npub fn hello() -> usize { 42 }\n";
        let tokens = tokenize_lines("src/lib.rs", src);
        assert_eq!(tokens.len(), 2);
        assert!(tokens[0].iter().any(|t| t.kind == SyntaxTokenKind::Comment));
        assert!(tokens[1].iter().any(|t| t.kind == SyntaxTokenKind::Keyword));
        assert!(
            tokens[1]
                .iter()
                .any(|t| t.kind == SyntaxTokenKind::Function)
        );
        assert!(tokens[1].iter().any(|t| t.kind == SyntaxTokenKind::Number));

        // Exceeding 256 KiB cap returns empty spans without parsing.
        let huge = "let x = 1;\n".repeat(30_000);
        assert!(huge.len() > MAX_SYNTAX_HIGHLIGHT_BYTES);
        let huge_tokens = tokenize_lines("src/huge.rs", &huge);
        assert!(huge_tokens.iter().all(|l| l.is_empty()));
    }

    /// Every token kind `tokenize_lines` gave a file, once each and in a stable order.
    #[cfg(feature = "syntax-languages")]
    fn token_kinds(path: &str, source: &str) -> Vec<SyntaxTokenKind> {
        let mut kinds: Vec<SyntaxTokenKind> = tokenize_lines(path, source)
            .into_iter()
            .flatten()
            .map(|token| token.kind)
            .collect();
        kinds.sort_by_key(|kind| format!("{kind:?}"));
        kinds.dedup();
        kinds
    }

    #[cfg(feature = "syntax-languages")]
    #[test]
    fn colours_markup_data_and_configuration_languages() {
        use SyntaxTokenKind::{Attribute, Comment, Constant, Keyword, Number, String, Type};

        const CASES: &[(&str, &str, &[SyntaxTokenKind])] = &[
            (
                "config.yaml",
                "# note\nname: glintdiff\nenabled: true\nlist:\n  - a\n",
                &[Attribute, Comment, Constant, String],
            ),
            (
                "page.html",
                "<!DOCTYPE html>\n<html lang=\"en\"><!-- note --><p>Hi &amp; bye</p></html>\n",
                &[Attribute, Comment, Constant, Keyword, String, Type],
            ),
            (
                "data.json",
                "{\"name\": \"x\", \"n\": 42, \"ok\": true}\n",
                &[Attribute, Constant, Number, String],
            ),
            (
                "Cargo.toml",
                "# note\n[package]\nname = \"x\"\nversion = 1\n",
                &[Attribute, Comment, Number, String],
            ),
            (
                "style.css",
                "/* note */\nbody > .main { color: #fff; margin: 1px; }\n",
                &[Attribute, Comment, Number, String, Type],
            ),
            (
                "query.sql",
                "-- note\nSELECT id FROM users WHERE name = 'x' AND n = 42;\n",
                &[Comment, Keyword, Number, String],
            ),
            (
                "feed.xml",
                "<!-- note -->\n<note id=\"1\"><to>Tove</to></note>\n",
                &[Attribute, Comment, String, Type],
            ),
            ("README.md", "# Title\n\n- item\n", &[Keyword]),
            (
                "Dockerfile",
                "# note\nFROM rust:1.80 AS build\nRUN echo hi\n",
                &[Comment, Keyword, String, Type],
            ),
            (
                "Makefile",
                "# note\nCC := gcc\nall: build\n\t$(CC) -o app\n",
                &[Attribute, Comment, String, Type],
            ),
            (
                "index.php",
                "<?php\n// note\nclass A { function f() { return 'x'; } }\n$n = 42;\n",
                &[Comment, Keyword, Number, String],
            ),
            (
                "main.tf",
                "# note\nresource \"aws_instance\" \"web\" {\n  count = 2\n}\n",
                &[Attribute, Comment, Keyword, Number, String],
            ),
            (
                "user.proto",
                "// note\nmessage User {\n  string name = 1;\n}\n",
                &[Comment, Keyword, Number, String],
            ),
            (
                "change.diff",
                "diff --git a/x b/x\n@@ -1,3 +1,3 @@\n-old line\n+new line\n",
                &[Attribute, Number, String],
            ),
        ];

        for (path, source, expected) in CASES {
            let kinds = token_kinds(path, source);
            for kind in *expected {
                assert!(kinds.contains(kind), "{path} has no {kind:?}: {kinds:?}");
            }
            assert!(
                kinds.iter().any(|kind| !matches!(
                    kind,
                    SyntaxTokenKind::Plain | SyntaxTokenKind::Punctuation
                )),
                "{path} carries no meaningful token: {kinds:?}"
            );
        }
    }

    #[cfg(feature = "syntax-languages")]
    #[test]
    fn finds_languages_by_file_name_and_by_dotfile() {
        use SyntaxTokenKind::{Keyword, String, Type};

        // Extensionless names, a name with a suffix, and a dotted suffix.
        for path in [
            "Dockerfile",
            "Dockerfile.dev",
            "app.dockerfile",
            "Containerfile",
            "Containerfile.debug",
            "deploy/Containerfile",
        ] {
            let kinds = token_kinds(path, "FROM alpine:3.20 AS build\n");
            assert!(kinds.contains(&Keyword), "{path}: {kinds:?}");
            assert!(kinds.contains(&Type), "{path}: {kinds:?}");
        }
        for path in ["Makefile", "GNUmakefile", "makefile", "rules.mk"] {
            let kinds = token_kinds(path, "all: build\n");
            assert!(kinds.contains(&Type), "{path}: {kinds:?}");
        }
        for path in [".bashrc", ".zshrc", ".profile", "src/.bash_profile"] {
            let kinds = token_kinds(path, "export PATH=\"$PATH:/opt/bin\"\n");
            assert!(kinds.contains(&Keyword), "{path}: {kinds:?}");
            assert!(kinds.contains(&String), "{path}: {kinds:?}");
        }
        for path in ["Gemfile", "Rakefile"] {
            let kinds = token_kinds(path, "source \"https://example.test\"\n");
            assert!(kinds.contains(&String), "{path}: {kinds:?}");
        }

        // Punctuation-only and unknown names stay plain.
        assert!(
            tokenize_lines("notes.txt", "a: 1\n")
                .iter()
                .all(Vec::is_empty)
        );
        assert!(tokenize_lines("LICENSE", "MIT\n").iter().all(Vec::is_empty));
    }

    #[test]
    fn syntax_only_languages_have_no_symbol_outline() {
        assert!(extract_symbols("config.yaml", "name: glintdiff\n").is_empty());
        assert!(extract_symbols("Makefile", "all: build\n").is_empty());
    }

    #[cfg(feature = "syntax-languages")]
    #[test]
    fn resolves_a_markdown_fence_language() {
        use SyntaxTokenKind::{Attribute, Keyword, Type};

        const CASES: &[(&str, &str, SyntaxTokenKind)] = &[
            ("yaml", "name: glintdiff\n", Attribute),
            ("HTML", "<p class=\"a\">Hi</p>\n", Type),
            ("json", "{\"name\": \"x\"}\n", Attribute),
            ("{.toml}", "name = \"x\"\n", Attribute),
            ("ts", "const x = 1;\n", Keyword),
            ("c++", "int main() { return 0; }\n", Keyword),
            ("rust,ignore", "fn main() {}\n", Keyword),
            ("sql", "SELECT 1;\n", Keyword),
            ("Docker", "FROM alpine\n", Keyword),
        ];
        for (fence, source, expected) in CASES {
            let tokens = tokenize_fence_lines(fence, source);
            assert!(
                tokens.iter().flatten().any(|token| token.kind == *expected),
                "fence {fence:?} has no {expected:?}"
            );
        }

        // One empty list per line for a fence nothing colours, as the view expects.
        let plain = tokenize_fence_lines("text", "a\nb\n");
        assert_eq!(plain.len(), 2);
        assert!(plain.iter().all(Vec::is_empty));
    }

    #[cfg(feature = "syntax-languages")]
    #[test]
    fn markup_and_fences_respect_the_size_cap() {
        let huge = "name: value\n".repeat(30_000);
        assert!(huge.len() > MAX_SYNTAX_HIGHLIGHT_BYTES);
        assert!(tokenize_lines("huge.yaml", &huge).iter().all(Vec::is_empty));
        assert!(
            tokenize_fence_lines("yaml", &huge)
                .iter()
                .all(Vec::is_empty)
        );
    }

    /// Runs `f` on a thread with the worker's 2 MiB stack, so a recursive walk fails here the
    /// way it would fail in the app.
    fn on_worker_stack(f: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(f)
            .expect("spawn")
            .join()
            .expect("the tokenizer did not overflow the worker's stack");
    }

    #[test]
    fn a_deeply_nested_tree_does_not_overflow_the_worker_stack() {
        // The walk is iterative in both tokenizers; a recursive one exhausts 2 MiB here.
        on_worker_stack(|| {
            let js = "(".repeat(30_000);
            assert!(!tokenize_lines("deep.js", &js).iter().all(Vec::is_empty));
        });
    }

    #[cfg(feature = "syntax-languages")]
    #[test]
    fn a_deeply_nested_markup_tree_does_not_overflow_the_worker_stack() {
        on_worker_stack(|| {
            let json = "[".repeat(30_000);
            assert!(!tokenize_lines("deep.json", &json).iter().all(Vec::is_empty));
            // HTML deeper than the pre-scan allows is answered plain without the grammar, and
            // one within it still walks the tree iteratively.
            let html = "<div>".repeat(8_000);
            assert!(tokenize_lines("deep.html", &html).iter().all(Vec::is_empty));
            let html = "<div>".repeat(150);
            assert!(!tokenize_lines("deep.html", &html).iter().all(Vec::is_empty));
        });
    }

    #[cfg(feature = "syntax-languages")]
    #[test]
    fn a_yaml_document_too_deep_for_its_scanner_is_left_plain() {
        // tree-sitter-yaml 0.7.2's scanner overruns its 1 KiB serialization buffer at about 255
        // levels of block nesting, and the parser asserts that length in release builds too: a C
        // `abort()` no Rust panic hook sees. Both shapes must come back plain, on the worker's
        // stack and on the UI thread's smaller one alike.
        on_worker_stack(|| {
            let dashes = format!("{}x", "- ".repeat(300));
            assert!(dashes.len() < MAX_SYNTAX_HIGHLIGHT_BYTES);
            assert!(
                tokenize_lines("deep.yaml", &dashes)
                    .iter()
                    .all(Vec::is_empty)
            );
            assert!(
                tokenize_fence_lines("yaml", &dashes)
                    .iter()
                    .all(Vec::is_empty)
            );

            let mut keys = String::new();
            for level in 1..=300 {
                keys.push_str(&" ".repeat(level));
                keys.push_str("k:\n");
            }
            assert!(keys.len() < MAX_SYNTAX_HIGHLIGHT_BYTES);
            assert!(tokenize_lines("deep.yaml", &keys).iter().all(Vec::is_empty));
            assert!(
                tokenize_fence_lines("yaml", &keys)
                    .iter()
                    .all(Vec::is_empty)
            );
        });
    }

    #[cfg(feature = "syntax-languages")]
    #[test]
    fn a_quoted_yaml_key_is_an_attribute_and_its_complex_value_stays_a_string() {
        use SyntaxTokenKind::{Attribute, String};

        let text = "\"name\": glintdiff\n";
        let spans = &tokenize_lines("key.yaml", text)[0];
        assert!(
            spans
                .iter()
                .any(|span| span.kind == Attribute && &text[span.start..span.end] == "\"name\""),
            "a quoted key is not an attribute: {spans:?}"
        );

        // Inside a complex key the inner mapping is still a mapping: its own value is a string,
        // not part of the outer key.
        let text = "? {a: \"b\"}\n";
        let spans = &tokenize_lines("key.yaml", text)[0];
        assert!(
            spans
                .iter()
                .any(|span| span.kind == Attribute && &text[span.start..span.end] == "a"),
            "the inner key is not an attribute: {spans:?}"
        );
        assert!(
            spans
                .iter()
                .any(|span| span.kind == String && &text[span.start..span.end] == "\"b\""),
            "the value of a complex key is not a string: {spans:?}"
        );
    }

    #[cfg(feature = "syntax-languages")]
    #[test]
    fn deeply_nested_xml_and_html_are_left_plain_quickly() {
        // The XML and HTML grammars parse nesting quadratically. A fence is tokenized on the
        // UI thread, so a document deep enough to freeze it is not parsed at all.
        let started = std::time::Instant::now();

        let xml = "<a>".repeat(37_000);
        assert!(xml.len() < MAX_SYNTAX_HIGHLIGHT_BYTES);
        assert!(tokenize_lines("deep.xml", &xml).iter().all(Vec::is_empty));

        let html = "<div>".repeat(30_000);
        assert!(html.len() < MAX_SYNTAX_HIGHLIGHT_BYTES);
        assert!(tokenize_lines("deep.html", &html).iter().all(Vec::is_empty));
        assert!(
            tokenize_fence_lines("html", &"<div>".repeat(8_000))
                .iter()
                .all(Vec::is_empty)
        );

        // A generous bound that still catches a return to the grammars' own parsers.
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "deeply nested XML and HTML took {elapsed:?}"
        );
    }

    #[cfg(feature = "syntax-languages")]
    #[test]
    fn a_large_fence_is_left_plain_but_the_same_file_is_coloured() {
        // A fence is laid out on the terminal app's UI thread on every frame it is shown; a file
        // is tokenized on the worker. The smaller fence cap keeps a long code block from freezing
        // the UI without costing the file its colours.
        let big = "let x = 1;\n".repeat(8_000);
        assert!(big.len() > MAX_FENCE_HIGHLIGHT_BYTES);
        assert!(big.len() < MAX_SYNTAX_HIGHLIGHT_BYTES);
        assert!(tokenize_fence_lines("rust", &big).iter().all(Vec::is_empty));
        assert!(!tokenize_lines("big.rs", &big).iter().all(Vec::is_empty));
    }

    #[cfg(feature = "syntax-languages")]
    #[test]
    fn deeply_nested_keys_and_flow_sequences_are_coloured_in_linear_time() {
        let started = std::time::Instant::now();

        // JSON has no nesting bound.
        let mut json = String::new();
        for _ in 0..400 {
            json.push_str("{\"a\":");
        }
        json.push('1');
        for _ in 0..400 {
            json.push('}');
        }
        assert!(!tokenize_lines("deep.json", &json).iter().all(Vec::is_empty));
        assert!(
            !tokenize_fence_lines("json", &json)
                .iter()
                .all(Vec::is_empty)
        );

        // Below the YAML pre-scan's bound, so the grammar still reads these.
        let depth = 150;
        let mut yaml = "[".repeat(depth);
        yaml.push_str("\"x\"");
        yaml.push_str(&"]".repeat(depth));
        assert!(!tokenize_lines("deep.yaml", &yaml).iter().all(Vec::is_empty));

        let mut mapping = "{a: ".repeat(depth);
        mapping.push_str("\"x\"");
        mapping.push_str(&"}".repeat(depth));
        assert!(
            !tokenize_lines("deep.yaml", &mapping)
                .iter()
                .all(Vec::is_empty)
        );

        // These were seconds per kilobyte when the key check walked ancestors; a generous bound
        // still catches a return to that shape without being flaky on a loaded CI machine.
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "deeply nested markup took {elapsed:?}"
        );
    }

    #[test]
    fn extracts_container_doc_comment_identifiers_and_imports() {
        let src = r#"use crate::store::{ReviewStore, DiffSide};

/// Computes pricing totals.
pub struct Pricer {
    pub rate: u32,
}

impl Pricer {
    /// Applies a discount.
    pub fn apply(&self, base: u32) -> u32 {
        let factor = self.rate;
        self.helper(base + factor)
    }

    fn helper(&self, v: u32) -> u32 {
        v
    }
}
"#;
        let syms = extract_symbols("src/pricing.rs", src);
        let apply = syms.iter().find(|s| s.name == "apply").expect("apply");
        assert_eq!(apply.kind, SymbolKind::Method);
        assert_eq!(apply.container.as_deref(), Some("Pricer"));
        assert_eq!(apply.doc_comment.as_deref(), Some("Applies a discount."));

        let pricer = syms.iter().find(|s| s.name == "Pricer").expect("Pricer");
        assert_eq!(
            pricer.doc_comment.as_deref(),
            Some("Computes pricing totals.")
        );

        let rate = syms.iter().find(|s| s.name == "rate").expect("rate");
        assert_eq!(rate.kind, SymbolKind::Field);
        assert_eq!(rate.container.as_deref(), Some("Pricer"));

        // Line 12: `        self.helper(base + factor)`
        let id = extract_identifier_at("src/pricing.rs", src, 12, None).expect("id");
        assert_eq!(id.name, "helper");
        assert!(id.is_call);
        assert!(id.is_member_access);
        assert!(id.is_self_receiver);
        assert_eq!(id.qualifier.as_deref(), Some("self"));

        // Local binding lookup for `factor` at line 12 -> declared at line 11.
        let local = extract_local_binding("src/pricing.rs", src, 12, "factor").expect("factor");
        assert_eq!(local.kind, SymbolKind::Variable);
        assert_eq!(local.start_line, 11);

        // Container at line 12 is `Pricer`.
        assert_eq!(
            enclosing_container_at("src/pricing.rs", src, 12).as_deref(),
            Some("Pricer")
        );

        // Imports extracted.
        let imports = extract_imports("src/pricing.rs", src);
        assert_eq!(imports.len(), 1);
        assert!(
            imports[0]
                .imported_names
                .contains(&"ReviewStore".to_string())
        );
        assert!(imports[0].path_segments.contains(&"store".to_string()));
    }

    /// `(kind label, name, container, depth)` of every symbol, in file order.
    fn members(path: &str, src: &str) -> Vec<(&'static str, String, Option<String>, u32)> {
        extract_symbols(path, src)
            .into_iter()
            .map(|s| (s.kind.short_label(), s.name, s.container, s.depth))
            .collect()
    }

    fn m(
        kind: &'static str,
        name: &str,
        container: Option<&str>,
        depth: u32,
    ) -> (&'static str, String, Option<String>, u32) {
        (kind, name.to_string(), container.map(str::to_string), depth)
    }

    #[test]
    fn csharp_members_are_their_own_kinds_nested_under_their_type() {
        let src = r#"namespace Acme.Platform {
    class Invoice {
        public Invoice(int id) {}
        ~Invoice() {}
        public decimal Total { get; set; }
        public int this[int i] => i;
        public int this[string key, int i] => i;
        public event EventHandler Changed, Paid;
        public event EventHandler Voided { add {} remove {} }
        public void Send() {}
    }
    interface IStore {
        int Count { get; }
        void Save();
        event EventHandler Saved;
    }
    record Line(int Qty);
}
"#;
        assert_eq!(
            members("src/Invoice.cs", src),
            [
                m("class", "Invoice", None, 0),
                m("ctor", "Invoice", Some("Invoice"), 1),
                m("dtor", "~Invoice", Some("Invoice"), 1),
                m("prop", "Total", Some("Invoice"), 1),
                m("prop", "this[int]", Some("Invoice"), 1),
                m("prop", "this[string, int]", Some("Invoice"), 1),
                m("prop", "Changed", Some("Invoice"), 1),
                m("prop", "Paid", Some("Invoice"), 1),
                m("prop", "Voided", Some("Invoice"), 1),
                m("method", "Send", Some("Invoice"), 1),
                m("iface", "IStore", None, 0),
                m("prop", "Count", Some("IStore"), 1),
                m("method", "Save", Some("IStore"), 1),
                m("prop", "Saved", Some("IStore"), 1),
                m("struct", "Line", None, 0),
            ]
        );
        // An event declared with others takes the lines and first line of its declaration.
        let syms = extract_symbols("src/Invoice.cs", src);
        let paid = syms.iter().find(|s| s.name == "Paid").unwrap();
        assert_eq!(paid.start_line, 8);
        assert_eq!(
            paid.signature.as_deref(),
            Some("public event EventHandler Changed, Paid;")
        );
    }

    #[test]
    fn java_constructors_records_and_annotation_types() {
        let src = r#"class Invoice {
    Invoice(int id) {}
    void send() {}
    enum State { OPEN; State() {} }
}
record Line(int qty) {
    Line {}
    int total() { return qty; }
}
@interface Audited {
    String value() default "";
}
interface Store {
    void save();
}
"#;
        assert_eq!(
            members("src/Invoice.java", src),
            [
                m("class", "Invoice", None, 0),
                m("ctor", "Invoice", Some("Invoice"), 1),
                m("method", "send", Some("Invoice"), 1),
                m("enum", "State", Some("Invoice"), 1),
                m("ctor", "State", Some("State"), 2),
                m("struct", "Line", None, 0),
                m("ctor", "Line", Some("Line"), 1),
                m("method", "total", Some("Line"), 1),
                m("iface", "Audited", None, 0),
                m("method", "value", Some("Audited"), 1),
                m("iface", "Store", None, 0),
                m("method", "save", Some("Store"), 1),
            ]
        );
    }

    #[test]
    fn typescript_constructors_accessors_and_interface_members() {
        let src = r#"export class Invoice {
    total = 0;
    constructor(id: number) {}
    get amount(): number { return 1; }
    set amount(v: number) {}
    static get zero() { return 0; }
    get() { return 2; }
    send(): void {}
}
abstract class Base {
    abstract run(): void;
    abstract get size(): number;
}
interface Store {
    count: number;
    save(): void;
    get label(): string;
}
const handlers = { constructor() {}, get ready() { return true; } };
function configure(opts: { retries: number }) {}
"#;
        assert_eq!(
            members("src/invoice.ts", src),
            [
                m("class", "Invoice", None, 0),
                m("field", "total", Some("Invoice"), 1),
                m("ctor", "constructor", Some("Invoice"), 1),
                m("prop", "amount", Some("Invoice"), 1),
                m("prop", "zero", Some("Invoice"), 1),
                m("method", "get", Some("Invoice"), 1),
                m("method", "send", Some("Invoice"), 1),
                m("class", "Base", None, 0),
                m("method", "run", Some("Base"), 1),
                m("prop", "size", Some("Base"), 1),
                m("iface", "Store", None, 0),
                m("prop", "count", Some("Store"), 1),
                m("method", "save", Some("Store"), 1),
                m("prop", "label", Some("Store"), 1),
                m("const", "handlers", None, 0),
                m("method", "constructor", None, 1),
                m("prop", "ready", None, 1),
                m("fn", "configure", None, 0),
                // A type literal's property is part of a type, not a member: a field, as before.
                m("field", "retries", None, 1),
            ]
        );
        // The setter after its getter is the same property: one entry, from the getter to the
        // end of the setter.
        let syms = extract_symbols("src/invoice.ts", src);
        let amount: Vec<_> = syms.iter().filter(|s| s.name == "amount").collect();
        assert_eq!(amount.len(), 1);
        assert_eq!((amount[0].start_line, amount[0].end_line), (4, 5));
    }

    #[test]
    fn javascript_and_tsx_share_the_class_member_kinds() {
        let src = "class Invoice {\n  constructor() {}\n  set amount(v) {}\n  get amount() { return 1; }\n}\n";
        for path in ["src/invoice.js", "src/Invoice.tsx"] {
            assert_eq!(
                members(path, src),
                [
                    m("class", "Invoice", None, 0),
                    m("ctor", "constructor", Some("Invoice"), 1),
                    m("prop", "amount", Some("Invoice"), 1),
                ],
                "{path}"
            );
        }
    }

    #[test]
    fn cpp_members_namespaces_and_out_of_line_definitions() {
        let src = r#"namespace acme {
class Invoice {
public:
    Invoice();
    explicit Invoice(int id) : id(id) {}
    virtual ~Invoice();
    void send();
    int total() const { return id; }
    Invoice *next();
    Invoice &self();
    const Invoice &line(int) const { return *this; }
    bool operator==(const Invoice &) const;
    void (*callback)(int);
    int id;
    template <typename T> void visit(T t) {}
    template <typename T> void accept(T t);
};
struct Line { Line() = default; };
template <> class Box<int> { Box(); };
}
acme::Invoice::Invoice() {}
Invoice::~Invoice() {}
void Invoice::send() {}
namespace acme::io { void flush() {} }
"#;
        assert_eq!(
            members("src/invoice.cpp", src),
            [
                m("mod", "acme", None, 0),
                m("class", "Invoice", Some("acme"), 1),
                m("ctor", "Invoice", Some("Invoice"), 2),
                m("ctor", "Invoice", Some("Invoice"), 2),
                m("dtor", "~Invoice", Some("Invoice"), 2),
                m("method", "send", Some("Invoice"), 2),
                m("method", "total", Some("Invoice"), 2),
                m("method", "next", Some("Invoice"), 2),
                m("method", "self", Some("Invoice"), 2),
                m("method", "line", Some("Invoice"), 2),
                m("method", "operator==", Some("Invoice"), 2),
                m("field", "callback", Some("Invoice"), 2),
                m("field", "id", Some("Invoice"), 2),
                m("method", "visit", Some("Invoice"), 2),
                m("method", "accept", Some("Invoice"), 2),
                m("struct", "Line", Some("acme"), 1),
                m("ctor", "Line", Some("Line"), 2),
                m("class", "Box<int>", Some("acme"), 1),
                m("ctor", "Box", Some("Box<int>"), 2),
                m("ctor", "Invoice", Some("Invoice"), 0),
                m("dtor", "~Invoice", Some("Invoice"), 0),
                m("fn", "send", Some("Invoice"), 0),
                m("mod", "acme::io", None, 0),
                m("fn", "flush", Some("acme::io"), 1),
            ]
        );
    }

    #[test]
    fn c_functions_and_structs_are_unchanged() {
        let src = "struct point { int x; };\nint area(struct point p) { return p.x; }\n";
        assert_eq!(
            members("src/geo.c", src),
            [m("struct", "point", None, 0), m("fn", "area", None, 0)]
        );
    }

    #[test]
    fn python_constructors_destructors_and_properties() {
        let src = r#"class Invoice:
    def __init__(self, id):
        self.id = id

    def __del__(self):
        pass

    @property
    def total(self):
        return 1

    @total.setter
    def total(self, value):
        pass

    @functools.cached_property
    def lines(self):
        return []

    @staticmethod
    def parse(text):
        def __init__():
            pass

def __init__():
    pass
"#;
        assert_eq!(
            members("src/invoice.py", src),
            [
                m("class", "Invoice", None, 0),
                m("ctor", "__init__", Some("Invoice"), 1),
                m("dtor", "__del__", Some("Invoice"), 1),
                m("prop", "total", Some("Invoice"), 1),
                m("prop", "lines", Some("Invoice"), 1),
                m("method", "parse", Some("Invoice"), 1),
                // Nested in a method, not a member of the class: a method, as before.
                m("method", "__init__", Some("Invoice"), 2),
                m("fn", "__init__", None, 0),
            ]
        );
    }

    #[test]
    fn ruby_initialize_and_attribute_properties() {
        let src = r#"module Billing
  class Invoice
    attr_accessor :total, :due
    attr_reader :id
    attr_writer :id
    def initialize(id)
      @id = id
    end
    def send_it; end
  end
end
"#;
        assert_eq!(
            members("lib/invoice.rb", src),
            [
                m("mod", "Billing", None, 0),
                m("class", "Invoice", Some("Billing"), 1),
                m("prop", "total", Some("Invoice"), 2),
                m("prop", "due", Some("Invoice"), 2),
                m("prop", "id", Some("Invoice"), 2),
                m("ctor", "initialize", Some("Invoice"), 2),
                m("method", "send_it", Some("Invoice"), 2),
            ]
        );
        let syms = extract_symbols("lib/invoice.rb", src);
        let due = syms.iter().find(|s| s.name == "due").unwrap();
        assert_eq!(due.signature.as_deref(), Some("attr_accessor :total, :due"));
    }

    #[test]
    fn go_interface_methods_are_members_of_their_interface() {
        let src = "package billing\n\ntype Store interface {\n\tSave(id int) error\n\tio.Reader\n}\n\ntype Invoice struct{}\n\nfunc (i *Invoice) Send() {}\n";
        assert_eq!(
            members("billing/store.go", src),
            [
                m("iface", "Store", None, 0),
                m("method", "Save", Some("Store"), 1),
                m("struct", "Invoice", None, 0),
                m("method", "Send", Some("Invoice"), 0),
            ]
        );
    }

    #[test]
    fn rust_members_nest_under_their_impl_and_bash_is_unchanged() {
        let src = "struct Invoice { id: u32 }\nimpl Invoice {\n    fn new() -> Self { Invoice { id: 0 } }\n}\n";
        assert_eq!(
            members("src/invoice.rs", src),
            [
                m("struct", "Invoice", None, 0),
                m("field", "id", Some("Invoice"), 1),
                m("impl", "Invoice", None, 0),
                m("method", "new", Some("Invoice"), 1),
            ]
        );
        assert_eq!(
            members("bin/deploy.sh", "deploy() {\n  echo PROJ-1\n}\n"),
            [m("fn", "deploy", None, 0)]
        );
    }

    #[test]
    fn an_out_of_line_cpp_body_change_is_a_change_of_its_member() {
        let header =
            "class Invoice {\npublic:\n    Invoice();\n    ~Invoice();\n    void send();\n};\n";
        let old = format!(
            "{header}Invoice::Invoice() {{ int x = 1; }}\nInvoice::~Invoice() {{ int y = 1; }}\n"
        );
        let new = format!(
            "{header}Invoice::Invoice() {{ int x = 2; }}\nInvoice::~Invoice() {{ int y = 2; }}\n"
        );
        let changed = extract_changed_symbols(
            "src/invoice.cpp",
            &old,
            &new,
            &HashSet::from([7, 8]),
            &HashSet::from([7, 8]),
        );
        let found: Vec<_> = changed
            .iter()
            .map(|s| (s.kind, s.name.as_str(), s.change))
            .collect();
        assert_eq!(
            found,
            [
                (
                    SymbolKind::Constructor,
                    "Invoice",
                    SymbolChangeKind::Modified
                ),
                (
                    SymbolKind::Destructor,
                    "~Invoice",
                    SymbolChangeKind::Modified
                ),
            ]
        );
    }

    #[test]
    fn same_named_members_of_two_types_change_separately() {
        let old = "class A {\n  run() { return 1; }\n}\nclass B {\n  run() { return 1; }\n}\n";
        let new = "class A {\n  run() { return 1; }\n}\nclass B {\n  run() { return 2; }\n}\n";
        let changed = extract_changed_symbols(
            "src/ab.ts",
            old,
            new,
            &HashSet::from([5]),
            &HashSet::from([5]),
        );
        let runs: Vec<_> = changed.iter().filter(|s| s.name == "run").collect();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].container.as_deref(), Some("B"));
        assert_eq!(runs[0].new_line, Some(5));
    }

    #[test]
    fn a_change_to_a_setter_alone_changes_its_property() {
        let old = "class Invoice:\n    @property\n    def total(self):\n        return 1\n\n    @total.setter\n    def total(self, v):\n        pass\n";
        let new = old.replace("        pass\n", "        self._t = v\n");
        let changed = extract_changed_symbols(
            "src/invoice.py",
            old,
            &new,
            &HashSet::from([8]),
            &HashSet::from([8]),
        );
        assert!(
            changed
                .iter()
                .any(|s| s.name == "total" && s.kind == SymbolKind::Property),
            "{changed:?}"
        );
    }

    #[test]
    fn a_changed_member_carries_its_container_and_depth() {
        let old = "class Invoice {\n  get total() { return 1; }\n}\n";
        let new = "class Invoice {\n  get total() { return 2; }\n}\n";
        let changed = extract_changed_symbols(
            "src/invoice.ts",
            old,
            new,
            &HashSet::from([2]),
            &HashSet::from([2]),
        );
        let total = changed.iter().find(|s| s.name == "total").unwrap();
        assert_eq!(total.kind, SymbolKind::Property);
        assert_eq!(total.change, SymbolChangeKind::Modified);
        assert_eq!(total.container.as_deref(), Some("Invoice"));
        assert_eq!(total.depth, 1);
    }
}
