//! Interactive code navigation (`gd`, `Ctrl-]`, `K`, `⌘+Click`/`Ctrl+Click`, jump history)
//! powered by a zero-config, bounded `tree-sitter` AST engine behind a clean `SymbolNavigator`
//! trait (allowing an optional read-only LSP backend later without frontend changes).

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::MAX_SYNTAX_HIGHLIGHT_BYTES;
use crate::ast::{
    AstLanguage, AstSymbol, ImportHint, LineIdentifier, SymbolKind, SyntaxSpan,
    enclosing_container_at, extract_identifier_at, extract_imports, extract_line_identifiers,
    extract_local_binding, extract_symbols, tokenize_lines,
};
use crate::error::Result;
use crate::git::{
    DiffTarget, FileChangeStat, GitRepository, RepoContext, RepoFileEntry, is_binary_bytes,
};
use crate::store::DiffSide;
use crate::workspace_view::{MainViewMode, WorkspaceView};
use crate::{FocusedFileView, SourceFileView};

/// The document a navigation query starts from.
///
/// A diff shows two sides of a file, and a definition may be on either. The Source view of a
/// repository file shows one text, which is the new side for both: a symbol there resolves
/// against the file the reviewer is reading.
#[derive(Clone, Copy)]
pub enum NavSource<'a> {
    Focused(&'a FocusedFileView),
    Source(&'a SourceFileView),
}

impl<'a> NavSource<'a> {
    /// The path the query is in.
    pub fn path(&self) -> &'a str {
        match self {
            Self::Focused(view) => &view.stat.path,
            Self::Source(view) => &view.path,
        }
    }

    /// The text of the old side.
    pub fn old_text(&self) -> &'a str {
        match self {
            Self::Focused(view) => &view.blobs.old_text,
            Self::Source(view) => &view.blob.text,
        }
    }

    /// The text of the new side.
    pub fn new_text(&self) -> &'a str {
        match self {
            Self::Focused(view) => &view.blobs.new_text,
            Self::Source(view) => &view.blob.text,
        }
    }

    /// Whether both sides are the one text (a Source view).
    pub fn is_source(&self) -> bool {
        matches!(self, Self::Source(_))
    }

    /// The text of `side`.
    pub fn text(&self, side: DiffSide) -> &'a str {
        match side {
            DiffSide::Old => self.old_text(),
            DiffSide::New => self.new_text(),
        }
    }
}

/// Maximum number of parsed files kept in the in-memory blob-OID symbol cache.
const MAX_CACHED_SYMBOL_FILES: usize = 2_048;

/// Maximum number of unchanged repository files scanned per navigation query to keep latency
/// predictable even on huge monorepos. `search` keeps the same bound for `gr`.
pub(crate) const MAX_REPO_SCAN_FILES: usize = 4_000;

/// Maximum number of candidate matches returned to the UI disambiguation picker.
const MAX_DEFINITION_MATCHES: usize = 32;

/// Maximum number of reference matches returned by `SymbolNavigator::references`. `search`
/// keeps the same cap for `gr`.
pub(crate) const MAX_REFERENCE_MATCHES: usize = 100;

/// Default maximum depth of the `Ctrl-o` / `Ctrl-i` jump history stack.
pub const DEFAULT_JUMP_HISTORY_LIMIT: usize = 100;

/// A resolved identifier query at a specific `(path, line, col, side)` in a diff or source file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolQuery {
    pub source_path: String,
    /// 1-based line number in the `side` snapshot.
    pub line: u32,
    /// Optional 0-based byte column within `line`.
    pub col: Option<usize>,
    pub side: DiffSide,
    pub identifier: LineIdentifier,
    /// Enclosing container (`impl Foo`, `class Bar`, `trait Baz`) around `line`, if any.
    pub enclosing_container: Option<String>,
}

/// Where a resolved definition match was discovered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchOrigin {
    LocalBinding,
    SameFile,
    ImportedFile,
    ChangedFile,
    RepoFile,
}

impl MatchOrigin {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::LocalBinding => "local",
            Self::SameFile => "same file",
            Self::ImportedFile => "imported",
            Self::ChangedFile => "changed",
            Self::RepoFile => "repo",
        }
    }
}

/// A candidate definition target returned by `SymbolNavigator::definitions`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefinitionMatch {
    pub path: String,
    /// 1-based start line of the definition.
    pub line: u32,
    /// 1-based end line of the definition.
    pub end_line: u32,
    pub name: String,
    pub kind: SymbolKind,
    pub container: Option<String>,
    pub signature: Option<String>,
    pub doc_comment: Option<String>,
    pub origin: MatchOrigin,
    /// `true` when `path` is part of the current diff review target.
    pub is_changed_file: bool,
    pub side: DiffSide,
    /// Internal ranking score (higher = stronger match).
    pub score: u32,
}

impl DefinitionMatch {
    /// Human-readable display label combining optional container and symbol name.
    pub fn qualified_name(&self) -> String {
        match &self.container {
            Some(c) if !c.is_empty() && c != &self.name => format!("{c}::{}", self.name),
            _ => self.name.clone(),
        }
    }
}

/// Syntax-highlighted read-only context snippet around a target definition for `K` peek popups
/// and unchanged-file previews.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeekSnippet {
    pub path: String,
    /// 1-based target definition line.
    pub target_line: u32,
    /// 1-based first line included in `lines`.
    pub start_line: u32,
    pub lines: Vec<String>,
    /// Per-line `tree-sitter` syntax spans aligned 1:1 with `lines` (for TUI rendering).
    pub syntax_spans: Vec<Vec<SyntaxSpan>>,
    pub symbol: DefinitionMatch,
    pub truncated: bool,
}

/// One symbol reference occurrence returned by `SymbolNavigator::references`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceMatch {
    pub path: String,
    /// 1-based line number.
    pub line: u32,
    /// 0-based byte column within `line`.
    pub col: usize,
    pub line_text: String,
    pub is_definition: bool,
}

/// Hover / peek payload combining symbol metadata and source context.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoverInfo {
    pub symbol: DefinitionMatch,
    pub snippet: PeekSnippet,
}

/// Clean navigation provider trait in `glintdiff-core`.
///
/// v1 ships with [`TreeSitterNavigator`] (zero-config, snapshot-accurate, read-only). An opt-in
/// read-only LSP client can implement this same trait later with zero TUI/GUI changes.
pub trait SymbolNavigator {
    fn definitions(&self, query: &SymbolQuery) -> Result<Vec<DefinitionMatch>>;
    fn hover(&self, query: &SymbolQuery) -> Result<Option<HoverInfo>>;
    fn references(&self, query: &SymbolQuery) -> Result<Vec<ReferenceMatch>>;
}

/// Cached `tree-sitter` symbols for one blob/file snapshot, keyed by Git blob OID (or workdir
/// size+mtime key).
#[derive(Clone, Debug)]
struct CachedFileSymbols {
    symbols: Vec<AstSymbol>,
}

/// Thread-safe, bounded in-memory symbol cache keyed by Git blob OID or workdir mtime+size.
#[derive(Default)]
pub struct RepoSymbolCache {
    inner: Mutex<HashMap<String, CachedFileSymbols>>,
}

impl RepoSymbolCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.clear();
        }
    }

    pub fn len(&self) -> usize {
        self.inner.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn get(&self, key: &str) -> Option<Vec<AstSymbol>> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.get(key).map(|c| c.symbols.clone()))
    }

    fn insert(&self, key: String, symbols: Vec<AstSymbol>) {
        if let Ok(mut guard) = self.inner.lock() {
            if guard.len() >= MAX_CACHED_SYMBOL_FILES && !guard.contains_key(&key) {
                // Simple bounded eviction when cache hits cap.
                guard.clear();
            }
            guard.insert(key, CachedFileSymbols { symbols });
        }
    }
}

/// Zero-config `tree-sitter` implementation of [`SymbolNavigator`].
pub struct TreeSitterNavigator<'a> {
    git: &'a GitRepository,
    context: &'a RepoContext,
    target: &'a DiffTarget,
    cache: &'a RepoSymbolCache,
    focused_path: &'a str,
    focused_old_text: &'a str,
    focused_new_text: &'a str,
    changed_paths: HashSet<&'a str>,
}

impl<'a> TreeSitterNavigator<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        git: &'a GitRepository,
        context: &'a RepoContext,
        target: &'a DiffTarget,
        cache: &'a RepoSymbolCache,
        focused_path: &'a str,
        focused_old_text: &'a str,
        focused_new_text: &'a str,
        changed_entries: &'a [FileChangeStat],
    ) -> Self {
        let changed_paths: HashSet<&'a str> =
            changed_entries.iter().map(|s| s.path.as_str()).collect();
        Self {
            git,
            context,
            target,
            cache,
            focused_path,
            focused_old_text,
            focused_new_text,
            changed_paths,
        }
    }

    /// Builds a [`SymbolQuery`] for `(focused_path, line, col, side)` from the focused file text.
    pub fn build_query(
        &self,
        line: u32,
        col: Option<usize>,
        side: DiffSide,
    ) -> Option<SymbolQuery> {
        let source = self.focused_source(side);
        let identifier = extract_identifier_at(self.focused_path, source, line, col)?;
        let enclosing_container = enclosing_container_at(self.focused_path, source, line);
        Some(SymbolQuery {
            source_path: self.focused_path.to_string(),
            line,
            col,
            side,
            identifier,
            enclosing_container,
        })
    }

    /// Resolves definitions by raw symbol name (e.g., from a command palette or explicit query).
    pub fn definitions_by_name(&self, name: &str, side: DiffSide) -> Result<Vec<DefinitionMatch>> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let query = SymbolQuery {
            source_path: self.focused_path.to_string(),
            line: 0,
            col: None,
            side,
            identifier: LineIdentifier {
                name: trimmed.to_string(),
                start_byte: 0,
                end_byte: trimmed.len(),
                qualifier: None,
                is_call: false,
                is_member_access: false,
                is_self_receiver: false,
                is_definition: false,
            },
            enclosing_container: None,
        };
        self.definitions(&query)
    }

    /// Loads a syntax-highlighted read-only context snippet around `def.line`.
    pub fn load_peek_snippet(
        &self,
        def: &DefinitionMatch,
        context_before: u32,
        context_after: u32,
    ) -> Result<PeekSnippet> {
        let (text, truncated) = if def.path == self.focused_path {
            (self.focused_source(def.side).to_string(), false)
        } else {
            match self.git.read_snapshot_file(
                self.context,
                self.target,
                &def.path,
                def.side,
                false,
            )? {
                Some((_key, bytes, trunc)) => {
                    if trunc || is_binary_bytes(&bytes) {
                        (String::new(), true)
                    } else {
                        (String::from_utf8_lossy(&bytes).into_owned(), false)
                    }
                }
                None => (String::new(), false),
            }
        };

        let all_lines: Vec<&str> = text
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .collect();
        if all_lines.is_empty() {
            return Ok(PeekSnippet {
                path: def.path.clone(),
                target_line: def.line,
                start_line: def.line.max(1),
                lines: Vec::new(),
                syntax_spans: Vec::new(),
                symbol: def.clone(),
                truncated,
            });
        }

        let target_idx = (def.line.saturating_sub(1) as usize).min(all_lines.len() - 1);
        let start_idx = target_idx.saturating_sub(context_before as usize);
        let end_idx = (target_idx + context_after as usize).min(all_lines.len() - 1);

        let lines: Vec<String> = all_lines[start_idx..=end_idx]
            .iter()
            .map(|s| (*s).to_string())
            .collect();

        let full_tokens = if text.len() <= MAX_SYNTAX_HIGHLIGHT_BYTES {
            tokenize_lines(&def.path, &text)
        } else {
            Vec::new()
        };
        let syntax_spans: Vec<Vec<SyntaxSpan>> = (start_idx..=end_idx)
            .map(|idx| full_tokens.get(idx).cloned().unwrap_or_default())
            .collect();

        Ok(PeekSnippet {
            path: def.path.clone(),
            target_line: def.line,
            start_line: (start_idx + 1) as u32,
            lines,
            syntax_spans,
            symbol: def.clone(),
            truncated,
        })
    }

    fn focused_source(&self, side: DiffSide) -> &'a str {
        match side {
            DiffSide::Old => self.focused_old_text,
            DiffSide::New => self.focused_new_text,
        }
    }

    fn symbols_for_snapshot_file(
        &self,
        entry: &RepoFileEntry,
        side: DiffSide,
        needle: &str,
    ) -> Result<Option<Vec<AstSymbol>>> {
        // Fast path: if we already have cached symbols for this exact Git blob OID, use them
        // without reading or parsing the blob again!
        if let Some(oid) = &entry.blob_oid {
            let cache_key = format!("oid:{oid}");
            if let Some(cached) = self.cache.get(&cache_key) {
                return Ok(Some(cached));
            }
        }

        let Some((cache_key, bytes, trunc)) =
            self.git
                .read_snapshot_file(self.context, self.target, &entry.path, side, false)?
        else {
            return Ok(None);
        };
        if trunc || bytes.len() > MAX_SYNTAX_HIGHLIGHT_BYTES || is_binary_bytes(&bytes) {
            return Ok(None);
        }

        // Check workdir mtime+size cache key as well.
        if let Some(cached) = self.cache.get(&cache_key) {
            return Ok(Some(cached));
        }

        let text = String::from_utf8_lossy(&bytes);
        // Fast substring pre-check: avoid invoking tree-sitter on files that don't even contain
        // the target identifier bytes.
        if !needle.is_empty() && !text.contains(needle) {
            return Ok(None);
        }

        let symbols = extract_symbols(&entry.path, &text);
        self.cache.insert(cache_key, symbols.clone());
        Ok(Some(symbols))
    }
}

impl SymbolNavigator for TreeSitterNavigator<'_> {
    fn definitions(&self, query: &SymbolQuery) -> Result<Vec<DefinitionMatch>> {
        let name = query.identifier.name.as_str();
        if name.is_empty() {
            return Ok(Vec::new());
        }

        let source_text = self.focused_source(query.side);
        let source_lang = AstLanguage::from_path(&query.source_path);
        let imports = extract_imports(&query.source_path, source_text);
        let qualifier_segments = split_qualifier_segments(query.identifier.qualifier.as_deref());

        let mut matches: Vec<DefinitionMatch> = Vec::new();
        let mut seen: HashSet<(String, u32, String)> = HashSet::new();

        // 1. Local variable / parameter binding inside the enclosing function (only when not a
        //    member access or qualified path, and not clicking on the definition itself).
        if query.line > 0
            && !query.identifier.is_member_access
            && query.identifier.qualifier.is_none()
            && !query.identifier.is_definition
            && let Some(local) =
                extract_local_binding(&query.source_path, source_text, query.line, name)
            && local.start_line != query.line
        {
            let key = (
                query.source_path.clone(),
                local.start_line,
                local.name.clone(),
            );
            if seen.insert(key) {
                matches.push(DefinitionMatch {
                    path: query.source_path.clone(),
                    line: local.start_line,
                    end_line: local.end_line,
                    name: local.name,
                    kind: local.kind,
                    container: local.container,
                    signature: local.signature,
                    doc_comment: local.doc_comment,
                    origin: MatchOrigin::LocalBinding,
                    is_changed_file: self.changed_paths.contains(query.source_path.as_str()),
                    side: query.side,
                    score: 1_000,
                });
            }
        }

        // 2. Same-file definitions (respecting active diff side: old vs new snapshot).
        let same_file_syms = extract_symbols(&query.source_path, source_text);
        for sym in same_file_syms {
            if sym.name != name {
                continue;
            }
            // Skip jumping to the exact same definition line when user triggers `gd` on a def.
            if query.identifier.is_definition && sym.start_line == query.line {
                continue;
            }
            let score = score_match(
                &sym,
                &query.source_path,
                MatchOrigin::SameFile,
                query,
                &qualifier_segments,
                source_lang,
            );
            let key = (query.source_path.clone(), sym.start_line, sym.name.clone());
            if seen.insert(key) {
                matches.push(DefinitionMatch {
                    path: query.source_path.clone(),
                    line: sym.start_line,
                    end_line: sym.end_line,
                    name: sym.name,
                    kind: sym.kind,
                    container: sym.container,
                    signature: sym.signature,
                    doc_comment: sym.doc_comment,
                    origin: MatchOrigin::SameFile,
                    is_changed_file: self.changed_paths.contains(query.source_path.as_str()),
                    side: query.side,
                    score,
                });
            }
        }

        // Fast short-circuit: if we found an exact local binding or exact `self`/`Self` container
        // method in the same file, no need to scan the rest of the repository.
        if matches.iter().any(|m| m.score >= 920) {
            sort_and_truncate_matches(&mut matches);
            return Ok(matches);
        }

        // 3. Cross-file resolution: list snapshot files once via `gix` + workdir overlay,
        //    prioritizing imported files -> other changed files -> unchanged repo files.
        let snapshot_files =
            self.git
                .list_snapshot_files(self.context, self.target, query.side, &[])?;

        // Merge changed paths that might be untracked/new in working tree if `list_snapshot_files`
        // didn't have them (when passed empty `changed` slice, overlay `self.changed_paths`).
        let mut candidates: Vec<RepoFileEntry> = Vec::with_capacity(snapshot_files.len());
        let mut seen_paths: HashSet<String> = HashSet::new();
        for entry in snapshot_files {
            if entry.path == query.source_path {
                continue;
            }
            seen_paths.insert(entry.path.clone());
            candidates.push(entry);
        }
        for &changed_path in &self.changed_paths {
            if changed_path != query.source_path && seen_paths.insert(changed_path.to_string()) {
                candidates.push(RepoFileEntry {
                    path: changed_path.to_string(),
                    blob_oid: None,
                    is_workdir: true,
                });
            }
        }

        // Partition candidates by priority: imported hints -> changed files -> same-language repo
        // files -> other repo files.
        let mut imported_entries = Vec::new();
        let mut changed_entries = Vec::new();
        let mut repo_same_lang = Vec::new();
        let mut repo_other_lang = Vec::new();

        for entry in candidates {
            let entry_lang = AstLanguage::from_path(&entry.path);
            let same_lang = match (source_lang, entry_lang) {
                (Some(a), Some(b)) => a.same_family(b),
                (None, Some(_)) => true,
                _ => false,
            };
            if entry_lang.is_none() {
                continue;
            }

            let is_imported = path_matches_imports(&entry.path, &imports, name)
                || path_matches_qualifier(&entry.path, &qualifier_segments);
            if is_imported {
                imported_entries.push(entry);
            } else if self.changed_paths.contains(entry.path.as_str()) {
                changed_entries.push(entry);
            } else if same_lang {
                repo_same_lang.push(entry);
            } else {
                repo_other_lang.push(entry);
            }
        }

        let scan_groups: [(&[RepoFileEntry], MatchOrigin); 4] = [
            (&imported_entries, MatchOrigin::ImportedFile),
            (&changed_entries, MatchOrigin::ChangedFile),
            (&repo_same_lang, MatchOrigin::RepoFile),
            (&repo_other_lang, MatchOrigin::RepoFile),
        ];

        let mut scanned = 0usize;
        for (group, origin) in scan_groups {
            // Skip scanning unrelated languages if we already found matches in the same language.
            if matches!(origin, MatchOrigin::RepoFile)
                && std::ptr::eq(group, repo_other_lang.as_slice())
                && !matches.is_empty()
            {
                break;
            }
            for entry in group {
                if scanned >= MAX_REPO_SCAN_FILES {
                    break;
                }
                scanned += 1;
                let Some(symbols) = self.symbols_for_snapshot_file(entry, query.side, name)? else {
                    continue;
                };
                let is_changed = self.changed_paths.contains(entry.path.as_str());
                for sym in symbols {
                    if sym.name != name {
                        continue;
                    }
                    let effective_origin = if origin == MatchOrigin::ImportedFile {
                        MatchOrigin::ImportedFile
                    } else if is_changed {
                        MatchOrigin::ChangedFile
                    } else {
                        MatchOrigin::RepoFile
                    };
                    let score = score_match(
                        &sym,
                        &entry.path,
                        effective_origin,
                        query,
                        &qualifier_segments,
                        source_lang,
                    );
                    let key = (entry.path.clone(), sym.start_line, sym.name.clone());
                    if seen.insert(key) {
                        matches.push(DefinitionMatch {
                            path: entry.path.clone(),
                            line: sym.start_line,
                            end_line: sym.end_line,
                            name: sym.name,
                            kind: sym.kind,
                            container: sym.container,
                            signature: sym.signature,
                            doc_comment: sym.doc_comment,
                            origin: effective_origin,
                            is_changed_file: is_changed,
                            side: query.side,
                            score,
                        });
                    }
                }
            }
        }

        sort_and_truncate_matches(&mut matches);
        Ok(matches)
    }

    fn hover(&self, query: &SymbolQuery) -> Result<Option<HoverInfo>> {
        let defs = self.definitions(query)?;
        let Some(top) = defs.into_iter().next() else {
            return Ok(None);
        };
        let snippet = self.load_peek_snippet(&top, 4, 14)?;
        Ok(Some(HoverInfo {
            symbol: top,
            snippet,
        }))
    }

    fn references(&self, query: &SymbolQuery) -> Result<Vec<ReferenceMatch>> {
        let name = query.identifier.name.as_str();
        if name.is_empty() {
            return Ok(Vec::new());
        }
        let source_lang = AstLanguage::from_path(&query.source_path);
        let mut refs = Vec::new();

        // The file the query started in comes first, whatever the scan of the repository finds.
        collect_file_references(
            &query.source_path,
            self.focused_source(query.side),
            name,
            &mut refs,
        );

        // The rest of the repository is read by the shared bounded, parallel scanner, on the
        // caller's thread: [search::SearchRun] is what the two apps use to keep that off the
        // UI thread, and this call is the synchronous, capped form of the same scan. The
        // scan skips the focused file, which was read above, and returns its matches in path
        // order, so a capped result is the same on every run.
        let remaining = MAX_REFERENCE_MATCHES.saturating_sub(refs.len());
        if remaining > 0 {
            let request = crate::search::SearchRequest::References {
                name: name.to_string(),
                language: source_lang,
            };
            let stop = AtomicBool::new(false);
            let mut found = Vec::new();
            crate::search::scan_snapshot(
                crate::search::ScanRequest {
                    repo: self.git,
                    context: self.context,
                    target: self.target,
                    side: query.side,
                    request: &request,
                    matcher: None,
                    limits: request.limits(),
                    skip_path: Some(&query.source_path),
                },
                &stop,
                |_| {},
                |matches, _| found.extend(matches),
            )?;
            for found_match in found {
                if refs.len() >= MAX_REFERENCE_MATCHES {
                    break;
                }
                refs.push(ReferenceMatch {
                    path: found_match.path,
                    line: found_match.line,
                    col: found_match.column,
                    line_text: found_match.line_text,
                    is_definition: found_match.is_definition,
                });
            }
        }

        refs.truncate(MAX_REFERENCE_MATCHES);
        Ok(refs)
    }
}

fn collect_file_references(path: &str, source: &str, name: &str, out: &mut Vec<ReferenceMatch>) {
    if !source.contains(name) {
        return;
    }
    let lines: Vec<&str> = source
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let per_line = extract_line_identifiers(path, source);
    for (idx, ids) in per_line.into_iter().enumerate() {
        if out.len() >= MAX_REFERENCE_MATCHES {
            break;
        }
        for id in ids {
            if id.name == name {
                out.push(ReferenceMatch {
                    path: path.to_string(),
                    line: (idx + 1) as u32,
                    col: id.start_byte,
                    line_text: lines.get(idx).copied().unwrap_or("").to_string(),
                    is_definition: id.is_definition,
                });
                if out.len() >= MAX_REFERENCE_MATCHES {
                    break;
                }
            }
        }
    }
}

fn split_qualifier_segments(qualifier: Option<&str>) -> Vec<String> {
    let Some(q) = qualifier else {
        return Vec::new();
    };
    q.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .map(str::trim)
        .filter(|s| !s.is_empty() && !matches!(*s, "crate" | "self" | "Self" | "super" | "this"))
        .map(ToString::to_string)
        .collect()
}

fn path_matches_imports(path: &str, imports: &[ImportHint], name: &str) -> bool {
    let lower_path = path.to_ascii_lowercase();
    for imp in imports {
        let name_mentioned = imp.imported_names.iter().any(|n| n == name);
        let seg_match = imp.path_segments.iter().any(|seg| {
            let s = seg.to_ascii_lowercase();
            s.len() >= 2
                && (lower_path.contains(&format!("/{s}."))
                    || lower_path.contains(&format!("/{s}/"))
                    || lower_path.starts_with(&format!("{s}."))
                    || lower_path.starts_with(&format!("{s}/")))
        });
        if seg_match && (name_mentioned || imp.imported_names.is_empty()) {
            return true;
        }
        if name_mentioned
            && imp
                .path_segments
                .iter()
                .any(|s| lower_path.contains(&s.to_ascii_lowercase()))
        {
            return true;
        }
    }
    false
}

fn path_matches_qualifier(path: &str, qualifier_segments: &[String]) -> bool {
    if qualifier_segments.is_empty() {
        return false;
    }
    let lower_path = path.to_ascii_lowercase();
    qualifier_segments.iter().any(|seg| {
        let s = seg.to_ascii_lowercase();
        s.len() >= 2
            && (lower_path.contains(&format!("/{s}."))
                || lower_path.contains(&format!("/{s}/"))
                || lower_path.starts_with(&format!("{s}.")))
    })
}

fn score_match(
    sym: &AstSymbol,
    path: &str,
    origin: MatchOrigin,
    query: &SymbolQuery,
    qualifier_segments: &[String],
    source_lang: Option<AstLanguage>,
) -> u32 {
    let mut score: i32 = match origin {
        MatchOrigin::LocalBinding => 1_000,
        MatchOrigin::SameFile => 800,
        MatchOrigin::ImportedFile => 740,
        MatchOrigin::ChangedFile => 620,
        MatchOrigin::RepoFile => 500,
    };

    // Exact `self.foo()` / `Self::foo()` match inside the same enclosing container.
    if query.identifier.is_self_receiver
        && origin == MatchOrigin::SameFile
        && query.enclosing_container.is_some()
        && sym.container == query.enclosing_container
    {
        score += 160;
    }

    // Qualified `Type::method` or `Type.field` matching `sym.container`.
    if let Some(last_qual) = qualifier_segments.last()
        && sym
            .container
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(last_qual))
    {
        score += 140;
    }

    // Path matches qualifier module segment (e.g., `store::ReviewStore` -> `.../store.rs`).
    if path_matches_qualifier(path, qualifier_segments) {
        score += 50;
    }

    // Call-site vs field/type affinity.
    if query.identifier.is_call {
        if sym.kind.is_callable() {
            score += 45;
        } else if matches!(sym.kind, SymbolKind::Field | SymbolKind::Variant) {
            score -= 40;
        }
    } else if query.identifier.is_member_access {
        if matches!(
            sym.kind,
            SymbolKind::Field | SymbolKind::Method | SymbolKind::Property
        ) {
            score += 35;
        }
    } else if matches!(
        sym.kind,
        SymbolKind::Struct
            | SymbolKind::Enum
            | SymbolKind::Trait
            | SymbolKind::Interface
            | SymbolKind::Class
            | SymbolKind::TypeAlias
            | SymbolKind::Function
            | SymbolKind::Const
    ) {
        score += 20;
    }

    // Avoid `impl Foo` blocks outranking `struct Foo` / `enum Foo`.
    if sym.kind == SymbolKind::Impl {
        score -= 60;
    }

    // A C or C++ function declared without its body (`void send();` in a class) ranks below
    // the definition, wherever that is.
    if sym.kind.is_callable()
        && matches!(
            AstLanguage::from_path(path),
            Some(AstLanguage::C | AstLanguage::Cpp)
        )
        && sym
            .signature
            .as_deref()
            .is_some_and(|sig| sig.trim_end().ends_with(';'))
    {
        score -= 10;
    }

    // Same language family bonus.
    if let (Some(sl), Some(tl)) = (source_lang, AstLanguage::from_path(path))
        && sl.same_family(tl)
    {
        score += 30;
    }

    score.max(0) as u32
}

fn sort_and_truncate_matches(matches: &mut Vec<DefinitionMatch>) {
    matches.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.is_changed_file.cmp(&a.is_changed_file))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.line.cmp(&b.line))
    });
    matches.truncate(MAX_DEFINITION_MATCHES);
}

/// One saved reading position in the `Ctrl-o` / `Ctrl-i` navigation jump history.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JumpLocation {
    pub path: String,
    /// 1-based line number.
    pub line: u32,
    pub scroll_offset: usize,
    pub side: DiffSide,
    /// The view the position is in: a jump may cross Review ↔ Repo.
    #[serde(default)]
    pub view: WorkspaceView,
    /// The main pane's mode at the position.
    #[serde(default)]
    pub main_view_mode: MainViewMode,
    /// The head revision the review is of, when the position belongs to a range rather than
    /// the checked-out branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<String>,
    /// The commit whose version of the file the Source view showed, when it was not the
    /// checked-out one (blame peeled back to a parent). Restoring the position reads that
    /// version again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_rev: Option<String>,
    /// What the files were read at, which can be a commit that was browsed: the line is one of
    /// the file there. `None` in a frontend that does not say it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<crate::git::DiffTarget>,
}

/// Bounded browser/Vim-style jump history stack (`Ctrl-o` back, `Ctrl-i` forward).
#[derive(Clone, Debug)]
pub struct JumpHistory {
    back: Vec<JumpLocation>,
    forward: Vec<JumpLocation>,
    max_len: usize,
}

impl Default for JumpHistory {
    fn default() -> Self {
        Self::new(DEFAULT_JUMP_HISTORY_LIMIT)
    }
}

impl JumpHistory {
    pub fn new(max_len: usize) -> Self {
        Self {
            back: Vec::new(),
            forward: Vec::new(),
            max_len: max_len.max(1),
        }
    }

    /// Records `current` before jumping to a new destination (clears the forward stack).
    pub fn push(&mut self, current: JumpLocation) {
        if self.back.last().is_some_and(|last| {
            last.path == current.path
                && last.line == current.line
                && last.side == current.side
                && last.view == current.view
                && last.main_view_mode == current.main_view_mode
                && last.rev == current.rev
                && last.source_rev == current.source_rev
                && last.tree == current.tree
        }) {
            return;
        }
        if self.back.len() >= self.max_len {
            self.back.remove(0);
        }
        self.back.push(current);
        self.forward.clear();
    }

    /// Pops the previous location (`Ctrl-o`), saving `current` onto the forward stack.
    pub fn go_back(&mut self, current: JumpLocation) -> Option<JumpLocation> {
        let prev = self.back.pop()?;
        if self.forward.len() >= self.max_len {
            self.forward.remove(0);
        }
        self.forward.push(current);
        Some(prev)
    }

    /// Pops the next forward location (`Ctrl-i`), saving `current` onto the back stack.
    pub fn go_forward(&mut self, current: JumpLocation) -> Option<JumpLocation> {
        let next = self.forward.pop()?;
        if self.back.len() >= self.max_len {
            self.back.remove(0);
        }
        self.back.push(current);
        Some(next)
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn back_len(&self) -> usize {
        self.back.len()
    }

    pub fn forward_len(&self) -> usize {
        self.forward.len()
    }

    pub fn clear(&mut self) {
        self.back.clear();
        self.forward.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ReviewWorkspace;
    use std::process::Command;

    fn run_git(dir: &std::path::Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_nav_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        run_git(dir.path(), &["init", "-b", "main"]);
        run_git(dir.path(), &["config", "user.name", "Test"]);
        run_git(dir.path(), &["config", "user.email", "test@example.com"]);
        run_git(dir.path(), &["config", "commit.gpgsign", "false"]);

        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        // Unchanged repo file containing helper definition.
        std::fs::write(
            dir.path().join("src/utils.rs"),
            "/// Formats currency in cents.\npub fn format_cents(cents: u64) -> String {\n    format!(\"${cents}\")\n}\n",
        )
        .unwrap();
        // Another file with a colliding `render` method.
        std::fs::write(
            dir.path().join("src/widget_a.rs"),
            "pub struct WidgetA;\nimpl WidgetA {\n    pub fn render(&self) -> &'static str { \"a\" }\n}\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/widget_b.rs"),
            "pub struct WidgetB;\nimpl WidgetB {\n    pub fn render(&self) -> &'static str { \"b\" }\n}\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/app.rs"),
            "use crate::utils::format_cents;\n\npub struct App;\n\nimpl App {\n    pub fn run(&self) -> String {\n        format_cents(100)\n    }\n}\n",
        )
        .unwrap();
        run_git(dir.path(), &["add", "."]);
        run_git(dir.path(), &["commit", "-m", "initial"]);

        // Create a feature branch and modify src/app.rs and add src/billing.rs.
        run_git(dir.path(), &["checkout", "-b", "feat/nav"]);
        std::fs::write(
            dir.path().join("src/billing.rs"),
            "/// Calculates tax.\npub fn calc_tax(amount: u64) -> u64 {\n    amount / 10\n}\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/app.rs"),
            "use crate::utils::format_cents;\nuse crate::billing::calc_tax;\n\npub struct App;\n\nimpl App {\n    pub fn run(&self, w: &WidgetA) -> String {\n        let total = calc_tax(100);\n        let _ = w.render();\n        self.finish(total)\n    }\n\n    fn finish(&self, n: u64) -> String {\n        format_cents(n)\n    }\n}\n",
        )
        .unwrap();
        dir
    }

    #[test]
    fn resolves_same_file_changed_file_unchanged_file_and_disambiguates() {
        let dir = init_nav_repo();
        let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
        let (entries, _summary) = ws.load_file_entries().unwrap();
        let stats: Vec<FileChangeStat> = entries.iter().map(|e| e.stat.clone()).collect();
        let app_stat = stats.iter().find(|s| s.path == "src/app.rs").unwrap();
        let focused = ws
            .load_focused_file(app_stat, &crate::diff::DiffOptions::default(), false)
            .unwrap();

        // 1. Same-file `self.finish(total)` on line 10 resolves directly to `App::finish` (line 13).
        let (q, defs) = ws
            .resolve_definitions(
                crate::nav::NavSource::Focused(&focused),
                &stats,
                10,
                None,
                DiffSide::New,
            )
            .unwrap();
        assert_eq!(q.unwrap().identifier.name, "finish");
        assert_eq!(defs[0].path, "src/app.rs");
        assert_eq!(defs[0].line, 13);
        assert_eq!(defs[0].container.as_deref(), Some("App"));
        assert_eq!(defs[0].origin, MatchOrigin::SameFile);

        // 2. Changed-file `calc_tax(100)` on line 8 resolves to `src/billing.rs:2`.
        let (_q, defs) = ws
            .resolve_definitions(
                crate::nav::NavSource::Focused(&focused),
                &stats,
                8,
                None,
                DiffSide::New,
            )
            .unwrap();
        assert_eq!(defs[0].path, "src/billing.rs");
        assert_eq!(defs[0].line, 2);
        assert!(defs[0].is_changed_file);
        assert_eq!(defs[0].doc_comment.as_deref(), Some("Calculates tax."));

        // 3. Unchanged-file `format_cents(n)` on line 14 resolves to `src/utils.rs:2` + peek works.
        let (_q, defs) = ws
            .resolve_definitions(
                crate::nav::NavSource::Focused(&focused),
                &stats,
                14,
                None,
                DiffSide::New,
            )
            .unwrap();
        assert_eq!(defs[0].path, "src/utils.rs");
        assert_eq!(defs[0].line, 2);
        assert!(!defs[0].is_changed_file);
        assert_eq!(
            defs[0].doc_comment.as_deref(),
            Some("Formats currency in cents.")
        );
        let peek = ws
            .load_peek_snippet(crate::nav::NavSource::Focused(&focused), &defs[0], 2, 4)
            .unwrap();
        assert_eq!(peek.path, "src/utils.rs");
        assert_eq!(peek.target_line, 2);
        assert!(peek.lines.iter().any(|l| l.contains("pub fn format_cents")));
        assert!(!peek.syntax_spans.is_empty());

        // 4. Ambiguous `w.render()` on line 9 returns both WidgetA and WidgetB matches.
        let (_q, defs) = ws
            .resolve_definitions(
                crate::nav::NavSource::Focused(&focused),
                &stats,
                9,
                None,
                DiffSide::New,
            )
            .unwrap();
        assert!(defs.len() >= 2);
        assert!(defs.iter().any(|d| d.path == "src/widget_a.rs"));
        assert!(defs.iter().any(|d| d.path == "src/widget_b.rs"));

        // Cache was populated by blob OID for unchanged files.
        assert!(!ws.symbol_cache.is_empty());
    }

    #[test]
    fn a_cpp_definition_outranks_its_declaration_in_the_class() {
        let symbol = |signature: &str, line| AstSymbol {
            name: "send".into(),
            kind: SymbolKind::Method,
            start_line: line,
            end_line: line,
            signature: Some(signature.into()),
            container: Some("Invoice".into()),
            doc_comment: None,
            depth: 1,
        };
        let query = SymbolQuery {
            source_path: "src/invoice.cpp".into(),
            line: 20,
            col: None,
            side: DiffSide::New,
            identifier: LineIdentifier {
                name: "send".into(),
                start_byte: 0,
                end_byte: 4,
                qualifier: Some("Invoice".into()),
                is_call: true,
                is_member_access: false,
                is_self_receiver: false,
                is_definition: false,
            },
            enclosing_container: None,
        };
        let segments = vec!["Invoice".to_string()];
        let score = |sym: &AstSymbol| {
            score_match(
                sym,
                "src/invoice.cpp",
                MatchOrigin::SameFile,
                &query,
                &segments,
                Some(AstLanguage::Cpp),
            )
        };
        let declaration = symbol("void send();", 3);
        let definition = symbol("void Invoice::send() {", 10);
        assert!(score(&definition) > score(&declaration));
        // Elsewhere a signature ending in `;` says nothing about a body.
        let ts = |sym: &AstSymbol| {
            score_match(
                sym,
                "src/invoice.ts",
                MatchOrigin::SameFile,
                &query,
                &segments,
                None,
            )
        };
        assert_eq!(ts(&declaration), ts(&definition));
    }

    #[test]
    fn jump_history_pushes_goes_back_and_forward_cleanly() {
        let mut hist = JumpHistory::new(4);
        let a = JumpLocation {
            path: "src/a.rs".into(),
            line: 10,
            scroll_offset: 5,
            side: DiffSide::New,
            ..Default::default()
        };
        let b = JumpLocation {
            path: "src/b.rs".into(),
            line: 20,
            scroll_offset: 12,
            side: DiffSide::New,
            ..Default::default()
        };
        let c = JumpLocation {
            path: "src/c.rs".into(),
            line: 30,
            scroll_offset: 25,
            side: DiffSide::Old,
            ..Default::default()
        };

        hist.push(a.clone());
        hist.push(a.clone()); // consecutive duplicate ignored
        assert_eq!(hist.back_len(), 1);

        hist.push(b.clone());
        assert_eq!(hist.back_len(), 2);

        // Ctrl-o from c -> b
        let back1 = hist.go_back(c.clone()).unwrap();
        assert_eq!(back1, b);
        assert_eq!(hist.forward_len(), 1);

        // Ctrl-o from b -> a
        let back2 = hist.go_back(b.clone()).unwrap();
        assert_eq!(back2, a);
        assert!(!hist.can_go_back());

        // Ctrl-i from a -> b -> c
        assert_eq!(hist.go_forward(a.clone()).unwrap(), b);
        assert_eq!(hist.go_forward(b.clone()).unwrap(), c);
        assert!(!hist.can_go_forward());
    }

    #[test]
    fn references_count_only_their_language_family_against_the_scan_bound() {
        let dir = tempfile::tempdir().unwrap();
        run_git(dir.path(), &["init", "-b", "main"]);
        run_git(dir.path(), &["config", "user.name", "Test"]);
        run_git(dir.path(), &["config", "user.email", "test@example.com"]);
        run_git(dir.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join("README.md"), "# Fixture\n").unwrap();
        run_git(dir.path(), &["add", "."]);
        run_git(dir.path(), &["commit", "-m", "initial"]);
        // More other-language files than the scan bound, all sorting before the Rust one.
        for index in 0..=MAX_REPO_SCAN_FILES {
            std::fs::write(dir.path().join(format!("aaa{index:04}.ts")), "alpha(1);\n").unwrap();
        }
        std::fs::write(
            dir.path().join("focused.rs"),
            "pub fn alpha() -> u64 { alpha() }\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("zzz.rs"),
            "pub fn use_it() -> u64 { alpha() }\n",
        )
        .unwrap();

        let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
        let focused_text = std::fs::read_to_string(dir.path().join("focused.rs")).unwrap();
        let nav = TreeSitterNavigator::new(
            &ws.git,
            &ws.context,
            &ws.target,
            &ws.symbol_cache,
            "focused.rs",
            &focused_text,
            &focused_text,
            &[],
        );
        let query = nav
            .build_query(1, None, DiffSide::New)
            .expect("alpha on the line");
        let found = nav.references(&query).unwrap();
        assert!(
            found.iter().any(|reference| reference.path == "zzz.rs"),
            "the Rust file past the other language's 4,000 paths is scanned: {:?}",
            found
                .iter()
                .map(|reference| &reference.path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn references_are_the_same_on_every_run_when_capped() {
        let dir = tempfile::tempdir().unwrap();
        run_git(dir.path(), &["init", "-b", "main"]);
        run_git(dir.path(), &["config", "user.name", "Test"]);
        run_git(dir.path(), &["config", "user.email", "test@example.com"]);
        run_git(dir.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/focused.rs"),
            "pub fn alpha(amount: u64) -> u64 {\n    alpha(amount)\n}\n",
        )
        .unwrap();
        for file in 0..3 {
            let body: String = (0..60).map(|_| "    alpha(1);\n").collect();
            std::fs::write(
                dir.path().join(format!("src/many{file}.rs")),
                format!("pub fn go() {{\n{body}}}\n"),
            )
            .unwrap();
        }
        std::fs::write(dir.path().join("notes.md"), "alpha\n").unwrap();
        run_git(dir.path(), &["add", "."]);
        run_git(dir.path(), &["commit", "-m", "initial"]);

        let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
        let focused_text = std::fs::read_to_string(dir.path().join("src/focused.rs")).unwrap();
        let nav = TreeSitterNavigator::new(
            &ws.git,
            &ws.context,
            &ws.target,
            &ws.symbol_cache,
            "src/focused.rs",
            &focused_text,
            &focused_text,
            &[],
        );
        let query = nav
            .build_query(2, None, DiffSide::New)
            .expect("alpha on line 2");

        let first = nav.references(&query).unwrap();
        assert_eq!(first.len(), MAX_REFERENCE_MATCHES);
        assert_eq!(
            first[0].path, "src/focused.rs",
            "the focused file comes first"
        );
        for _ in 0..4 {
            assert_eq!(
                nav.references(&query).unwrap(),
                first,
                "a capped reference list is the same on every run"
            );
        }
        // The capped list is the first matches by path, not whichever thread finished first.
        let paths: Vec<&str> = first.iter().map(|found| found.path.as_str()).collect();
        let mut sorted = paths.clone();
        sorted.sort_unstable();
        let tail = &paths[1..];
        let mut tail_sorted = tail.to_vec();
        tail_sorted.sort_unstable();
        assert_eq!(tail, tail_sorted, "{paths:?}");
    }
}
