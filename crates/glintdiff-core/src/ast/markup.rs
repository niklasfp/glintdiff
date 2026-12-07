//! The markup, data and configuration languages that `tokenize_lines` colours but that have no
//! AST-symbol or identifier outline: YAML, HTML, JSON, TOML, CSS, SQL, XML/SVG, Markdown,
//! Dockerfile, Make, PHP, HCL, Protocol Buffers and diff files.
//!
//! They share the tokenizer of [`super`] — the same byte spans per line and the same
//! `MAX_SYNTAX_HIGHLIGHT_BYTES` cap — and differ only in which grammar parses the text and which
//! syntax-tree nodes become which [`SyntaxTokenKind`]. These grammars are data rather than code,
//! so the node names they give a key, a tag, an attribute or a literal are what the classifier
//! below reads, not the identifiers of a programming language.

use tree_sitter::{Language as TsLanguage, Node, Parser};

use super::{SyntaxSpan, SyntaxTokenKind, empty_lines, fence_word, spans_by_line};

/// The deepest YAML nesting the grammar's scanner can serialize. It keeps two `int16_t` per
/// indentation level behind ten bytes of header in a 1 KiB buffer, and tree-sitter asserts that
/// the serialized length fits: past about 253 levels its C parser calls `abort()`, which a release
/// build keeps (the grammar has no `NDEBUG`). This bound leaves generous headroom.
const MAX_YAML_NESTING_DEPTH: usize = 200;

/// The deepest element nesting the XML and HTML grammars are asked to parse. Both take time
/// quadratic in it, and a fence is tokenized on a UI thread, so a deeper document stays plain.
const MAX_MARKUP_NESTING_DEPTH: usize = 256;

/// A language with no symbol outline, coloured only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Language {
    Yaml,
    Html,
    Json,
    Toml,
    Css,
    Sql,
    Xml,
    Markdown,
    Dockerfile,
    Make,
    Php,
    Hcl,
    Protobuf,
    Diff,
}

impl Language {
    /// Detects the language from a file's name or extension, matched without case, including
    /// the extensionless and dotted names (`Dockerfile.dev`, `Containerfile`, `GNUmakefile`,
    /// `Makefile`, `*.dockerfile`, `*.mk`).
    pub(super) fn from_path(path: &str) -> Option<Self> {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let lower = name.to_ascii_lowercase();
        if lower == "dockerfile"
            || lower.starts_with("dockerfile.")
            || lower == "containerfile"
            || lower.starts_with("containerfile.")
        {
            return Some(Self::Dockerfile);
        }
        if matches!(lower.as_str(), "makefile" | "gnumakefile") {
            return Some(Self::Make);
        }
        Self::from_extension(lower.rsplit_once('.')?.1)
    }

    fn from_extension(ext: &str) -> Option<Self> {
        Some(match ext {
            "yml" | "yaml" => Self::Yaml,
            "html" | "htm" | "xhtml" => Self::Html,
            "json" | "jsonc" | "jsonl" => Self::Json,
            "toml" => Self::Toml,
            "css" => Self::Css,
            "sql" => Self::Sql,
            "xml" | "svg" | "xsd" | "plist" | "csproj" | "props" | "targets" => Self::Xml,
            "md" | "markdown" | "mdown" | "mkd" => Self::Markdown,
            "dockerfile" => Self::Dockerfile,
            "mk" | "mak" => Self::Make,
            "php" | "phtml" => Self::Php,
            "hcl" | "tf" | "tfvars" => Self::Hcl,
            "proto" => Self::Protobuf,
            "diff" | "patch" => Self::Diff,
            _ => return None,
        })
    }

    /// Detects the language from a Markdown fence's info string, matched without case.
    pub(super) fn from_fence(lang: &str) -> Option<Self> {
        Some(match fence_word(lang)?.as_str() {
            "yaml" | "yml" => Self::Yaml,
            "html" | "htm" | "xhtml" => Self::Html,
            "json" | "jsonc" | "jsonl" => Self::Json,
            "toml" => Self::Toml,
            "css" => Self::Css,
            "sql" | "postgresql" | "mysql" | "sqlite" | "plsql" => Self::Sql,
            "xml" | "svg" | "xsd" | "plist" | "csproj" | "props" | "targets" => Self::Xml,
            "md" | "markdown" | "mdown" | "mkd" => Self::Markdown,
            "dockerfile" | "docker" | "containerfile" => Self::Dockerfile,
            "makefile" | "make" | "mk" | "gnumakefile" => Self::Make,
            "php" => Self::Php,
            "hcl" | "terraform" | "tf" | "tfvars" => Self::Hcl,
            "proto" | "protobuf" => Self::Protobuf,
            "diff" | "patch" => Self::Diff,
            _ => return None,
        })
    }

    fn ts_language(self) -> TsLanguage {
        match self {
            Self::Yaml => tree_sitter_yaml::LANGUAGE.into(),
            Self::Html => tree_sitter_html::LANGUAGE.into(),
            Self::Json => tree_sitter_json::LANGUAGE.into(),
            Self::Toml => tree_sitter_toml_ng::LANGUAGE.into(),
            Self::Css => tree_sitter_css::LANGUAGE.into(),
            Self::Sql => tree_sitter_sequel::LANGUAGE.into(),
            Self::Xml => tree_sitter_xml::LANGUAGE_XML.into(),
            Self::Markdown => tree_sitter_md::LANGUAGE.into(),
            Self::Dockerfile => tree_sitter_containerfile::LANGUAGE.into(),
            Self::Make => tree_sitter_make::LANGUAGE.into(),
            Self::Php => tree_sitter_php::LANGUAGE_PHP.into(),
            Self::Hcl => tree_sitter_hcl::LANGUAGE.into(),
            Self::Protobuf => tree_sitter_proto::LANGUAGE.into(),
            Self::Diff => tree_sitter_diff::LANGUAGE.into(),
        }
    }
}

/// Tokenizes `source` in `lang`, cut into one list of spans per line.
pub(super) fn tokenize(lang: Language, source: &str) -> Vec<Vec<SyntaxSpan>> {
    if nesting_too_deep(lang, source) {
        return empty_lines(source);
    }
    let mut parser = Parser::new();
    if parser.set_language(&lang.ts_language()).is_err() {
        return empty_lines(source);
    }
    let Some(tree) = parser.parse(source, None) else {
        return empty_lines(source);
    };
    let mut raw: Vec<(usize, usize, SyntaxTokenKind)> = Vec::new();
    collect(tree.root_node(), source, lang, &mut raw);
    spans_by_line(source, raw)
}

/// Whether `source` could nest deeper than its grammar can be asked to take: the YAML scanner
/// overruns a buffer and aborts the process, the XML and HTML parsers take quadratic time. The
/// scan is one pass over the bytes and errs towards plain, which only loses colour.
fn nesting_too_deep(lang: Language, source: &str) -> bool {
    match lang {
        Language::Yaml => yaml_nesting_too_deep(source),
        Language::Xml => markup_nesting_too_deep(source, false),
        Language::Html => markup_nesting_too_deep(source, true),
        _ => false,
    }
}

/// Whether a YAML document nests deeper than its grammar can read safely.
///
/// The scanner's indentation stack grows once per block level, so a line's leading whitespace
/// column (a nested block is always indented further than its parent) plus the `- `, `? ` and
/// `: ` indicators that open a further level on that same line is an upper bound on the levels
/// it reaches. Flow brackets are counted across lines, and brackets inside a scalar are counted
/// too: the scan may see more nesting than the grammar does, never less.
fn yaml_nesting_too_deep(source: &str) -> bool {
    let mut flow_depth: usize = 0;
    for line in source.lines() {
        let content = line.trim_start_matches([' ', '\t']);
        let indent = line.len() - content.len();
        let mut indicators: usize = 0;
        let mut rest = content;
        loop {
            rest = rest.trim_start_matches([' ', '\t']);
            if let Some(tail) = rest
                .strip_prefix("- ")
                .or_else(|| rest.strip_prefix("? "))
                .or_else(|| rest.strip_prefix(": "))
            {
                indicators += 1;
                rest = tail;
            } else if matches!(rest, "-" | "?" | ":") {
                indicators += 1;
                break;
            } else {
                break;
            }
        }
        if indent + indicators > MAX_YAML_NESTING_DEPTH {
            return true;
        }
        for byte in content.bytes() {
            match byte {
                b'[' | b'{' => {
                    flow_depth += 1;
                    if flow_depth > MAX_YAML_NESTING_DEPTH {
                        return true;
                    }
                }
                b']' | b'}' => flow_depth = flow_depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    false
}

/// Whether an XML or HTML document nests deeper than those grammars are asked to parse, read
/// without a parser.
///
/// A tag is opened on `<name` and closed on `</name`: a closing tag pops only the name it names,
/// so a stream of unrelated closers cannot hide real nesting, and a name that never comes back
/// leaves its level on the stack, so optional end tags only make the estimate larger. Comments,
/// CDATA sections, processing instructions and the doctype are jumped over whole, void HTML
/// elements never open a level, and a quoted attribute value is never searched for `>`.
fn markup_nesting_too_deep(source: &str, html: bool) -> bool {
    let bytes = source.as_bytes();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let rest = &bytes[i..];
        if rest.starts_with(b"<!--") {
            i = skip_past(bytes, i + 4, b"-->");
        } else if rest.starts_with(b"<![CDATA[") {
            i = skip_past(bytes, i + 9, b"]]>");
        } else if rest.starts_with(b"<!") || rest.starts_with(b"<?") {
            i = skip_past(bytes, i + 2, b">");
        } else if rest.starts_with(b"</") {
            let (name_start, name_end) = tag_name(bytes, i + 2);
            if name_end > name_start {
                let closes_top = stack.last().is_some_and(|&(start, end)| {
                    name_matches(&bytes[start..end], &bytes[name_start..name_end], html)
                });
                if closes_top {
                    stack.pop();
                }
            }
            i = skip_past(bytes, i + 2, b">");
        } else {
            let (name_start, name_end) = tag_name(bytes, i + 1);
            let Some(end) = tag_end(bytes, i + 1) else {
                return false;
            };
            if name_end > name_start
                && bytes[end - 2] != b'/'
                && !is_void_element(&bytes[name_start..name_end], html)
            {
                stack.push((name_start, name_end));
                if stack.len() > MAX_MARKUP_NESTING_DEPTH {
                    return true;
                }
            }
            i = end;
        }
    }
    false
}

/// The byte range of a tag name that starts at `start`, or an empty range when no name starts
/// there (a `<` that is text, as in `a < b`).
fn tag_name(bytes: &[u8], start: usize) -> (usize, usize) {
    let mut end = start;
    while end < bytes.len()
        && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'-' | b'_' | b':' | b'.'))
    {
        end += 1;
    }
    (start, end)
}

/// The index just past the next occurrence of `needle` at or after `from`, or the end of the
/// input when it does not occur.
fn skip_past(bytes: &[u8], from: usize, needle: &[u8]) -> usize {
    let mut i = from;
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            return i + needle.len();
        }
        i += 1;
    }
    bytes.len()
}

/// The index just past the `>` that ends a tag starting at `from`, skipping quoted attribute
/// values, or `None` when the tag is never closed.
fn tag_end(bytes: &[u8], from: usize) -> Option<usize> {
    let mut quote = 0u8;
    let mut i = from;
    while i < bytes.len() {
        let byte = bytes[i];
        if quote != 0 {
            if byte == quote {
                quote = 0;
            }
        } else if byte == b'"' || byte == b'\'' {
            quote = byte;
        } else if byte == b'>' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn name_matches(open: &[u8], close: &[u8], html: bool) -> bool {
    if html {
        open.eq_ignore_ascii_case(close)
    } else {
        open == close
    }
}

/// An HTML element that never has content, so its tag opens no level.
fn is_void_element(name: &[u8], html: bool) -> bool {
    if !html {
        return false;
    }
    const VOID: [&[u8]; 14] = [
        b"area", b"base", b"br", b"col", b"embed", b"hr", b"img", b"input", b"link", b"meta",
        b"param", b"source", b"track", b"wbr",
    ];
    VOID.iter().any(|void| name.eq_ignore_ascii_case(void))
}

/// Walks the tree iteratively, so a document nested thousands of levels deep cannot exhaust the
/// stack. A comment or a string/key that is coloured whole has its children left unvisited. The
/// walk carries the ancestors' kinds and whether it is inside a mapping key, because
/// `Node::parent` searches from the root and the walk would otherwise be quadratic in the depth.
fn collect(
    root: Node<'_>,
    source: &str,
    lang: Language,
    out: &mut Vec<(usize, usize, SyntaxTokenKind)>,
) {
    let mut cursor = root.walk();
    let mut ancestors: Vec<&str> = Vec::new();
    let mut in_keys: Vec<bool> = Vec::new();
    loop {
        let node = cursor.node();
        let parent_kind = ancestors.last().copied().unwrap_or("");
        let in_key = match (is_pair(parent_kind), cursor.field_name()) {
            (true, Some("key")) => true,
            // A value of a pair is never part of a key, even inside a complex key: the mapping
            // written as `? {a: "b"}` has `"b"` as the value of its own pair.
            (true, Some("value")) => false,
            _ => in_keys.last().copied().unwrap_or(false),
        };
        let mut descend = true;

        // A comment can hold children (an HTML comment inside a doctype) and some grammars spell
        // the node with a capital (`Comment` in XML).
        if is_comment(node.kind()) {
            out.push((node.start_byte(), node.end_byte(), SyntaxTokenKind::Comment));
            descend = false;
        } else if let Some(token) = atom(lang, node, in_key) {
            // A string or key that the grammar wraps round its content is coloured as one span,
            // never split into its delimiters and the text between them.
            out.push((node.start_byte(), node.end_byte(), token));
            descend = false;
        } else if node.child_count() == 0 {
            let token = classify_leaf(lang, node, parent_kind, in_key, source);
            if token != SyntaxTokenKind::Plain {
                out.push((node.start_byte(), node.end_byte(), token));
            }
            descend = false;
        }

        if descend && cursor.goto_first_child() {
            ancestors.push(node.kind());
            in_keys.push(in_key);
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
            in_keys.pop();
        }
    }
}

fn is_comment(kind: &str) -> bool {
    kind.contains("comment") || kind.eq_ignore_ascii_case("comment")
}

/// Whether a node of `parent_kind` is a mapping pair, whose `key` and `value` fields say which
/// side of the mapping a child is.
fn is_pair(parent_kind: &str) -> bool {
    matches!(parent_kind, "pair" | "block_mapping_pair" | "flow_pair")
}

/// The token kind of a node that is coloured whole, whatever its children.
fn atom(lang: Language, node: Node<'_>, in_key: bool) -> Option<SyntaxTokenKind> {
    use SyntaxTokenKind::{Attribute, Number, String};
    Some(match (lang, node.kind()) {
        (Language::Yaml, "double_quote_scalar" | "single_quote_scalar" | "block_scalar") => {
            if in_key {
                Attribute
            } else {
                String
            }
        }
        (Language::Json, "string") => {
            if in_key {
                Attribute
            } else {
                String
            }
        }
        (Language::Toml, "string") => String,
        (Language::Toml, "quoted_key") => Attribute,
        (Language::Php, "string" | "encapsed_string") => String,
        (Language::Protobuf, "string") => String,
        (Language::Dockerfile, "double_quoted_string" | "single_quoted_string" | "image_tag") => {
            String
        }
        (Language::Xml, "AttValue" | "CData") => String,
        (Language::Css, "color_value") => String,
        (Language::Css, "integer_value" | "float_value") => Number,
        (Language::Hcl, "string_lit") => String,
        _ => return None,
    })
}

fn classify_leaf(
    lang: Language,
    node: Node<'_>,
    parent_kind: &str,
    in_key: bool,
    source: &str,
) -> SyntaxTokenKind {
    use SyntaxTokenKind::{Attribute, Constant, Keyword, Number, Punctuation, String, Type};
    let kind = node.kind();
    let text = node.utf8_text(source.as_bytes()).unwrap_or("");
    // The grammars spell a number in the same few ways, whatever the language.
    if kind.contains("number")
        || kind.contains("integer")
        || kind.contains("float")
        || kind.ends_with("_lit")
    {
        return Number;
    }
    match lang {
        Language::Yaml => match kind {
            "string_scalar" => {
                if in_key {
                    Attribute
                } else {
                    String
                }
            }
            "boolean_scalar" | "null_scalar" => Constant,
            "anchor_name" | "alias_name" | "tag" => Attribute,
            _ => plain_token(node, text),
        },
        Language::Html => match kind {
            "tag_name" => Type,
            "attribute_name" => Attribute,
            "attribute_value" => String,
            "entity" => Constant,
            "doctype" => Keyword,
            _ => plain_token(node, text),
        },
        Language::Json => match kind {
            "true" | "false" | "null" => Constant,
            _ => plain_token(node, text),
        },
        Language::Toml => match kind {
            "bare_key" => Attribute,
            "boolean" => Constant,
            "offset_date_time" | "local_date_time" | "local_date" | "local_time" => Number,
            _ => plain_token(node, text),
        },
        Language::Css => match kind {
            "property_name" | "feature_name" => Attribute,
            "tag_name" | "class_name" | "id_name" | "identifier" | "keyframes_name"
            | "namespace_name" | "unit" => Type,
            "plain_value" => Constant,
            "important" => Keyword,
            _ => plain_token(node, text),
        },
        Language::Sql => match kind {
            k if k.starts_with("keyword_") => Keyword,
            "literal" => {
                if text.starts_with('\'') || text.starts_with('"') {
                    String
                } else {
                    Number
                }
            }
            _ => plain_token(node, text),
        },
        Language::Xml => match kind {
            "Name" => match parent_kind {
                "Attribute" | "PITarget" => Attribute,
                "EntityRef" => Constant,
                _ => Type,
            },
            "EntityRef" => Constant,
            "PITarget" => Attribute,
            "VersionNum" | "EncodingName" => String,
            _ => plain_token(node, text),
        },
        Language::Markdown => match kind {
            k if k.starts_with("atx_h") || k.starts_with("setext_h") => Keyword,
            "thematic_break" => Keyword,
            k if k.starts_with("list_marker_") => Punctuation,
            "task_list_marker_checked" | "task_list_marker_unchecked" => Constant,
            "fenced_code_block_delimiter" => Punctuation,
            "language" => Type,
            "link_label" | "html_block" | "html_tag" => Attribute,
            _ => plain_token(node, text),
        },
        Language::Dockerfile => match kind {
            "image_name" | "image_alias" => Type,
            "path" | "unquoted_string" => String,
            "expose_port" => Number,
            _ => plain_token(node, text),
        },
        Language::Make => match kind {
            "word" => match parent_kind {
                "variable_reference" => Constant,
                "variable_assignment" => Attribute,
                _ => Type,
            },
            "text" => String,
            _ => plain_token(node, text),
        },
        Language::Php => match kind {
            "php_tag" => Keyword,
            _ => plain_token(node, text),
        },
        Language::Hcl => match kind {
            "identifier" => match parent_kind {
                "block" => Keyword,
                "variable_expr" => Constant,
                _ => Attribute,
            },
            "template_literal" => String,
            "quoted_template_start" | "quoted_template_end" => String,
            _ => plain_token(node, text),
        },
        Language::Protobuf => match kind {
            "decimal_lit" | "octal_lit" | "hex_lit" | "float_lit" => Number,
            _ => plain_token(node, text),
        },
        Language::Diff => match kind {
            "filename" => String,
            "linerange" => Number,
            "argument" => Attribute,
            _ => plain_token(node, text),
        },
    }
}

/// The token kind of a leaf that carries no syntax of its own: a keyword is a bare word of the
/// grammar (never a name or the text of a document), an operator and punctuation are the marks
/// the languages share, and the three literals that stand for a truth value or nothing are
/// constants.
fn plain_token(node: Node<'_>, text: &str) -> SyntaxTokenKind {
    use SyntaxTokenKind::{Constant, Keyword, Operator, Plain, Punctuation};
    if matches!(text, "true" | "false" | "null") {
        return Constant;
    }
    // Only a grammar's own bare word is a keyword: a named leaf that gets here is a name or a
    // run of document text (`text`, `inline`, `identifier`, `name`), which is plain.
    if !node.is_named() {
        if !text.is_empty() && text.chars().all(|c| c.is_ascii_alphabetic() || c == '_') {
            return Keyword;
        }
        if text.len() > 1
            && text.starts_with('@')
            && text[1..].chars().all(|c| c.is_ascii_alphabetic())
        {
            return Keyword;
        }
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
            | ":="
            | "@@"
            | "---"
            | "+++"
            | "--"
    ) {
        return Operator;
    }
    if matches!(
        text,
        "." | ","
            | ":"
            | ";"
            | "("
            | ")"
            | "["
            | "]"
            | "{"
            | "}"
            | "/>"
            | "</"
            | "<!"
            | "<?"
            | "?>"
            | "]]>"
            | "<!["
            | "\\"
    ) {
        return Punctuation;
    }
    Plain
}
