//! Syntax highlighting for `glintdiff-gui` powered by `rune_kit::syntax` (80 languages)
//! combined with intra-line word diff emphasis spans.

use std::collections::HashMap;
use std::ops::Range;

use glintdiff_core::ast::LineIdentifier;
use glintdiff_core::diff::{InlineSpan, LineCut, cut_long_line};
use glintdiff_core::store::DiffSide;
use rune::{Color, Cursor, El, Link, LinkPaint, Span, TextStyle, rich, text};
use rune_kit::Kit;
use rune_kit::syntax::{Highlight, Highlighter, Paint, Syntax, SyntaxTheme, known, lang_for_path};

use crate::AppState;
use crate::theme::{GuiTheme, from_rgb};

/// Maximum source size eligible for incremental background syntax highlighting in the desktop app
/// (8 MiB per file / diff side). Larger files fall back to plain text with a status sentence.
pub const MAX_HIGHLIGHT_BYTES: usize = 8 * 1024 * 1024;

/// Maximum source size fed to synchronous one-shot [`highlight_document`] (used for small peek
/// snippets).
const ONE_SHOT_HIGHLIGHT_BYTES: usize = 128 * 1024;

/// Lines highlighted and cached as one incremental unit.
pub const CHUNK_LINES: usize = 128;

/// Maximum heap bytes retained by the desktop app's per-file syntax token cache.
/// In Diff view the budget is shared across old and new sides.
pub const MAX_FILE_TOKEN_CACHE_BYTES: usize = 8 * 1024 * 1024;

/// Status sentence shown when a loaded file with a known language exceeds [`MAX_HIGHLIGHT_BYTES`].
pub const CAP_FALLBACK_SENTENCE: &str =
    "Shown as plain text: syntax highlighting is skipped above 8 MiB.";

/// Estimated fixed per-chunk overhead (`HashMap` slot + `PackedChunk` slice headers).
const CHUNK_ENTRY_OVERHEAD: usize = 96;

/// Maximum line-relative UTF-8 byte offset representable in a 24-bit packed token word.
const MAX_PACKED_OFFSET: usize = 0x00ff_ffff;

/// Compact token storage for one [`CHUNK_LINES`]-line chunk.
///
/// Each token run is packed into a single `u32`: `(kind_tag << 24) | end_byte`.
/// `kind_tag == 0` advances the cursor over an unstyled gap to `end_byte`;
/// `kind_tag != 0` emits `(cursor..end_byte, Paint::Kind(syntax))` and advances `cursor`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackedChunk {
    line_offsets: Box<[u32]>,
    words: Box<[u32]>,
}

impl PackedChunk {
    /// Packs `lines` (one slice of ordered, non-overlapping line-relative [`Highlight`] runs per
    /// line) into a compact flat representation.
    pub fn from_lines(lines: &[Vec<Highlight>]) -> Self {
        let mut line_offsets = Vec::with_capacity(lines.len() + 1);
        let mut words = Vec::new();
        for line in lines {
            line_offsets.push(u32::try_from(words.len()).unwrap_or(u32::MAX));
            pack_line_runs(line, &mut words);
        }
        line_offsets.push(u32::try_from(words.len()).unwrap_or(u32::MAX));
        Self {
            line_offsets: line_offsets.into_boxed_slice(),
            words: words.into_boxed_slice(),
        }
    }

    /// Number of lines covered by this chunk.
    pub fn line_count(&self) -> usize {
        self.line_offsets.len().saturating_sub(1)
    }

    /// Exact heap bytes owned by this chunk's boxed slices.
    pub fn memory_bytes(&self) -> usize {
        self.line_offsets.len() * size_of::<u32>() + self.words.len() * size_of::<u32>()
    }

    /// Whether any line in this chunk has at least one styled token run.
    pub fn has_tokens(&self) -> bool {
        self.words.iter().any(|&w| (w >> 24) != 0)
    }

    /// Decodes line `offset_in_chunk` into `out` after clearing it.
    pub fn decode_line(&self, offset_in_chunk: usize, out: &mut Vec<Highlight>) {
        out.clear();
        let Some(&start_idx) = self.line_offsets.get(offset_in_chunk) else {
            return;
        };
        let Some(&end_idx) = self.line_offsets.get(offset_in_chunk + 1) else {
            return;
        };
        let Some(slice) = self.words.get(start_idx as usize..end_idx as usize) else {
            return;
        };
        if slice.is_empty() {
            return;
        }
        out.reserve(slice.len());
        let mut cursor = 0usize;
        for &word in slice {
            let end = (word & 0x00ff_ffff) as usize;
            let tag = (word >> 24) as u8;
            if tag != 0
                && end > cursor
                && let Some(kind) = syntax_from_tag(tag)
            {
                out.push((cursor..end, Paint::Kind(kind)));
            }
            cursor = end;
        }
    }
}

fn pack_line_runs(runs: &[Highlight], words: &mut Vec<u32>) {
    let mut cursor = 0usize;
    for (range, paint) in runs {
        let Paint::Kind(kind) = *paint else {
            continue;
        };
        let Some(tag) = syntax_to_tag(kind) else {
            continue;
        };
        if range.start < cursor || range.start >= range.end || range.end > MAX_PACKED_OFFSET {
            continue;
        }
        if range.start > cursor {
            words.push(range.start as u32);
        }
        words.push(((tag as u32) << 24) | (range.end as u32));
        cursor = range.end;
    }
}

fn syntax_to_tag(kind: Syntax) -> Option<u8> {
    match kind {
        Syntax::Keyword => Some(1),
        Syntax::String => Some(2),
        Syntax::Number => Some(3),
        Syntax::Comment => Some(4),
        Syntax::Type => Some(5),
        Syntax::Function => Some(6),
        Syntax::Property => Some(7),
        Syntax::Punctuation => Some(8),
        Syntax::Inserted => Some(9),
        Syntax::Deleted => Some(10),
        Syntax::Parameter => Some(11),
        Syntax::Heading => Some(12),
        Syntax::Link => Some(13),
        Syntax::Operator => Some(14),
        Syntax::Regex => Some(15),
        Syntax::Attribute => Some(16),
        Syntax::Variable => Some(17),
        _ => None,
    }
}

fn syntax_from_tag(tag: u8) -> Option<Syntax> {
    match tag {
        1 => Some(Syntax::Keyword),
        2 => Some(Syntax::String),
        3 => Some(Syntax::Number),
        4 => Some(Syntax::Comment),
        5 => Some(Syntax::Type),
        6 => Some(Syntax::Function),
        7 => Some(Syntax::Property),
        8 => Some(Syntax::Punctuation),
        9 => Some(Syntax::Inserted),
        10 => Some(Syntax::Deleted),
        11 => Some(Syntax::Parameter),
        12 => Some(Syntax::Heading),
        13 => Some(Syntax::Link),
        14 => Some(Syntax::Operator),
        15 => Some(Syntax::Regex),
        16 => Some(Syntax::Attribute),
        17 => Some(Syntax::Variable),
        _ => None,
    }
}

/// Sorted, deduplicated set of [`CHUNK_LINES`]-line chunk indices covering the lines visible
/// in the viewport (and around the cursor when a programmatic scroll may skip a viewport report).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChunkViewport(Vec<usize>);

impl ChunkViewport {
    /// Empty viewport (no visible chunks known).
    pub fn empty() -> Self {
        Self(Vec::new())
    }

    /// Creates a viewport covering every chunk touched by 0-based `lines`.
    pub fn from_lines(lines: Range<usize>) -> Self {
        if lines.is_empty() {
            return Self::empty();
        }
        let first = lines.start / CHUNK_LINES;
        let last = (lines.end - 1) / CHUNK_LINES;
        Self((first..=last).collect())
    }

    /// Creates a viewport from an arbitrary sequence of chunk indices (sorted and deduplicated).
    pub fn from_chunks(chunks: impl IntoIterator<Item = usize>) -> Self {
        let mut out: Vec<usize> = chunks.into_iter().collect();
        out.sort_unstable();
        out.dedup();
        Self(out)
    }

    /// Sorted union of two viewports.
    pub fn union(&self, other: &Self) -> Self {
        if self.0.is_empty() {
            return other.clone();
        }
        if other.0.is_empty() {
            return self.clone();
        }
        let mut out = Vec::with_capacity(self.0.len() + other.0.len());
        out.extend_from_slice(&self.0);
        out.extend_from_slice(&other.0);
        out.sort_unstable();
        out.dedup();
        Self(out)
    }

    /// Whether this viewport contains no chunks.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Sorted slice of visible chunk indices.
    pub fn as_slice(&self) -> &[usize] {
        &self.0
    }

    /// Whether `chunk` is directly in this viewport.
    pub fn contains(&self, chunk: usize) -> bool {
        self.0.binary_search(&chunk).is_ok()
    }

    /// Whether `chunk` is in or immediately adjacent (±1) to this viewport.
    pub fn near(&self, chunk: usize) -> bool {
        self.distance(chunk) <= 1
    }

    /// Minimum chunk distance from `chunk` to any chunk in this viewport (`0` when visible).
    /// Returns `chunk` when the viewport is empty.
    pub fn distance(&self, chunk: usize) -> usize {
        if self.0.is_empty() {
            return chunk;
        }
        match self.0.binary_search(&chunk) {
            Ok(_) => 0,
            Err(pos) => {
                let left = pos
                    .checked_sub(1)
                    .map_or(usize::MAX, |i| chunk.abs_diff(self.0[i]));
                let right = self.0.get(pos).map_or(usize::MAX, |&c| chunk.abs_diff(c));
                left.min(right)
            }
        }
    }
}

/// Replaces standalone `\r` bytes (not followed by `\n`) with ASCII space `' '` in place.
///
/// `rune_kit::syntax::SyntaxSession` treats a lone `\r` as a line break, whereas `SourceLines`
/// and `glintdiff-core`'s diff split on `\n` only. Replacing lone `\r` with `' '` keeps line
/// counts aligned without changing byte lengths or UTF-8 offsets on any line.
pub fn sanitize_lone_cr(text: &mut String) {
    if !text.as_bytes().contains(&b'\r') {
        return;
    }
    let bytes = text.as_bytes();
    let mut needs_fix = false;
    for i in 0..bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) != Some(&b'\n') {
            needs_fix = true;
            break;
        }
    }
    if !needs_fix {
        return;
    }
    let mut owned = std::mem::take(text).into_bytes();
    for i in 0..owned.len() {
        if owned[i] == b'\r' && owned.get(i + 1) != Some(&b'\n') {
            owned[i] = b' ';
        }
    }
    // Replacing single ASCII byte 0x0D with ASCII 0x20 always preserves valid UTF-8.
    *text = String::from_utf8(owned).expect("ASCII byte replacement preserves UTF-8");
}

/// Chunked, memory-bounded per-file (or per-diff-side) syntax token cache.
///
/// Chunks cover [`CHUNK_LINES`] consecutive 0-based lines. Visible chunks in `viewport` are never
/// skipped or evicted; when inserting a chunk would exceed [`Self::budget`], the non-visible chunk
/// farthest from `viewport` is evicted first, and a distant off-screen chunk farther than every
/// resident non-visible chunk is skipped instead of thrashing chunks near the viewport.
#[derive(Clone, Debug)]
pub struct FileHighlights {
    chunks: HashMap<usize, PackedChunk>,
    bytes: usize,
    budget: usize,
    evicted_any: bool,
}

impl Default for FileHighlights {
    fn default() -> Self {
        Self::with_budget(MAX_FILE_TOKEN_CACHE_BYTES)
    }
}

impl FileHighlights {
    /// Creates an empty cache capped at `budget` heap bytes.
    pub fn with_budget(budget: usize) -> Self {
        Self {
            chunks: HashMap::new(),
            bytes: 0,
            budget,
            evicted_any: false,
        }
    }

    /// Resets the cache to empty with a new byte budget, releasing all cached chunks.
    pub fn reset(&mut self, budget: usize) {
        self.chunks.clear();
        self.chunks.shrink_to_fit();
        self.bytes = 0;
        self.budget = budget;
        self.evicted_any = false;
    }

    /// Updates the byte budget without discarding currently resident chunks.
    pub fn set_budget(&mut self, budget: usize) {
        self.budget = budget;
    }

    /// Drops any chunks at index `>= total_chunks` (used after a same-file reload shrinks a file).
    pub fn retain_below(&mut self, total_chunks: usize) {
        let stale: Vec<usize> = self
            .chunks
            .keys()
            .copied()
            .filter(|&idx| idx >= total_chunks)
            .collect();
        for idx in stale {
            if let Some(removed) = self.chunks.remove(&idx) {
                self.bytes = self
                    .bytes
                    .saturating_sub(removed.memory_bytes().saturating_add(CHUNK_ENTRY_OVERHEAD));
            }
        }
    }

    /// Releases all cached chunks while keeping the current budget.
    pub fn clear(&mut self) {
        let budget = self.budget;
        self.reset(budget);
    }

    /// Current tracked heap bytes held by cached chunks.
    pub fn memory_bytes(&self) -> usize {
        self.bytes
    }

    /// Configured byte budget for this cache.
    pub fn budget(&self) -> usize {
        self.budget
    }

    /// Number of cached [`CHUNK_LINES`]-line chunks.
    pub fn cached_chunks(&self) -> usize {
        self.chunks.len()
    }

    /// Whether any chunk has been evicted or skipped to stay within [`Self::budget`].
    pub fn evicted_any(&self) -> bool {
        self.evicted_any
    }

    /// Whether chunk `chunk_idx` is currently resident in the cache.
    pub fn has_chunk(&self, chunk_idx: usize) -> bool {
        self.chunks.contains_key(&chunk_idx)
    }

    /// Whether 0-based `line_idx` is covered by a resident chunk.
    pub fn has_line(&self, line_idx: usize) -> bool {
        self.has_chunk(line_idx / CHUNK_LINES)
    }

    /// Whether any cached chunk contains at least one styled token.
    pub fn has_any_tokens(&self) -> bool {
        self.chunks.values().any(PackedChunk::has_tokens)
    }

    /// Inserts `chunk` at `chunk_idx`, keeping [`Self::memory_bytes`] within [`Self::budget`] by
    /// evicting non-visible chunks farthest from `viewport` (or skipping a distant non-visible
    /// `chunk_idx` if it is no closer than any resident non-visible chunk). Chunks inside
    /// `viewport` are never skipped or evicted. Returns `true` if inserted.
    pub fn insert_chunk(
        &mut self,
        chunk_idx: usize,
        chunk: PackedChunk,
        viewport: &ChunkViewport,
    ) -> bool {
        let entry_bytes = chunk.memory_bytes().saturating_add(CHUNK_ENTRY_OVERHEAD);
        if let Some(prev) = self.chunks.remove(&chunk_idx) {
            self.bytes = self
                .bytes
                .saturating_sub(prev.memory_bytes().saturating_add(CHUNK_ENTRY_OVERHEAD));
        }
        let incoming_visible = viewport.contains(chunk_idx);
        let incoming_dist = viewport.distance(chunk_idx);

        // If inserting an off-screen chunk would exceed the budget and it is not strictly closer
        // than the farthest evictable chunk, skip it so background work never thrashes chunks near
        // the viewport.
        if !incoming_visible && self.bytes.saturating_add(entry_bytes) > self.budget {
            let farthest = self.farthest_evictable(viewport, chunk_idx);
            match farthest {
                Some((_, max_dist)) if incoming_dist >= max_dist => {
                    self.evicted_any = true;
                    return false;
                }
                None => {
                    // Only visible chunks are resident and they already fill the budget.
                    self.evicted_any = true;
                    return false;
                }
                _ => {}
            }
        }

        self.chunks.insert(chunk_idx, chunk);
        self.bytes = self.bytes.saturating_add(entry_bytes);

        while self.bytes > self.budget && self.chunks.len() > 1 {
            let Some((victim, _)) = self.farthest_evictable(viewport, chunk_idx) else {
                break;
            };
            if let Some(removed) = self.chunks.remove(&victim) {
                self.bytes = self
                    .bytes
                    .saturating_sub(removed.memory_bytes().saturating_add(CHUNK_ENTRY_OVERHEAD));
                self.evicted_any = true;
            }
        }
        true
    }

    fn farthest_evictable(
        &self,
        viewport: &ChunkViewport,
        protect: usize,
    ) -> Option<(usize, usize)> {
        self.chunks
            .keys()
            .copied()
            .filter(|&k| k != protect && !viewport.contains(k))
            .map(|k| (k, viewport.distance(k)))
            .max_by_key(|&(k, dist)| (dist, k))
    }

    /// Decodes the [`Highlight`] spans for 0-based `line_idx` into `out` (cleared first).
    /// Returns `true` when the chunk was cached, `false` when still pending or evicted.
    pub fn decode_line(&self, line_idx: usize, out: &mut Vec<Highlight>) -> bool {
        out.clear();
        let chunk_idx = line_idx / CHUNK_LINES;
        let Some(chunk) = self.chunks.get(&chunk_idx) else {
            return false;
        };
        chunk.decode_line(line_idx % CHUNK_LINES, out);
        true
    }

    /// Convenience helper returning decoded [`Highlight`] spans for 0-based `line_idx` (empty if
    /// pending, plain, or evicted).
    pub fn line_highlights(&self, line_idx: usize) -> Vec<Highlight> {
        let mut out = Vec::new();
        self.decode_line(line_idx, &mut out);
        out
    }

    /// Convenience helper returning decoded [`Highlight`] spans for 1-based `line` (empty if
    /// `None`, pending, plain, or evicted).
    pub fn line_highlights_1based(&self, line: Option<u32>) -> Vec<Highlight> {
        match line {
            Some(n) if n > 0 => self.line_highlights((n - 1) as usize),
            _ => Vec::new(),
        }
    }
}

/// Picks the next un-emitted chunk index for a document of `total_chunks` chunks given the
/// reader's currently visible chunk set `viewport`:
///
/// 1. Every un-emitted chunk in `viewport`, in ascending order.
/// 2. Un-emitted chunks expanding outward from `viewport` by chunk distance (below a visible
///    chunk before above at the same distance).
///
/// Returns `(chunk_idx, is_visible)` or `None` once every chunk has been emitted.
pub fn next_chunk_to_emit(
    viewport: &ChunkViewport,
    total_chunks: usize,
    emitted: &[bool],
) -> Option<(usize, bool)> {
    if total_chunks == 0 || emitted.len() < total_chunks {
        return None;
    }
    let last_chunk = total_chunks - 1;

    // 1. Visible chunks first, in reading order.
    for &chunk in viewport.as_slice() {
        if chunk <= last_chunk && !emitted[chunk] {
            return Some((chunk, true));
        }
    }

    // Fallback when viewport is empty: top to bottom.
    if viewport.is_empty() {
        return (0..total_chunks)
            .find(|&chunk| !emitted[chunk])
            .map(|chunk| (chunk, false));
    }

    // 2. Outward from all visible chunks: closest distance first, preferring below over above
    //    at equal distance so downward scrolling stays warm.
    let mut best: Option<(usize, bool, usize)> = None;
    for (chunk, &done) in emitted.iter().enumerate().take(total_chunks) {
        if done {
            continue;
        }
        let dist = viewport.distance(chunk);
        let is_below = chunk
            .checked_sub(dist)
            .is_some_and(|v| viewport.contains(v));
        let key = (dist, !is_below, chunk);
        if best.is_none_or(|b| key < b) {
            best = Some(key);
        }
    }
    best.map(|(_, _, chunk)| (chunk, false))
}

/// Resolves a `rune_kit::syntax` language name from a repo-relative file path.
///
/// `rune_kit`'s table lists neither `Containerfile`, `GNUmakefile` nor a shell dotfile, and it
/// names any other extension that looks like code `auto`, a lexer that guesses. Those names are
/// resolved here and `auto` is never taken, so a file of a language neither table knows is
/// left plain rather than guessed at.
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
    .find(|lang| *lang != GUESSED_LANGUAGE && known(lang))
    .map(str::to_string)
}

/// The name `rune_kit` gives a file of code whose language it does not know.
const GUESSED_LANGUAGE: &str = "auto";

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

/// Highlights an entire file document in one pass (preserving multi-line strings/comments)
/// and slices token ranges per 0-based line.
pub fn highlight_document(path: &str, source: &str) -> Vec<Vec<Highlight>> {
    let lines: Vec<&str> = source
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let mut per_line: Vec<Vec<Highlight>> = vec![Vec::new(); lines.len()];
    if lines.is_empty() || source.is_empty() || source.len() > ONE_SHOT_HIGHLIGHT_BYTES {
        return per_line;
    }
    let Some(lang) = resolve_language(path) else {
        return per_line;
    };

    let mut joined = String::with_capacity(source.len().min(ONE_SHOT_HIGHLIGHT_BYTES));
    let mut line_spans: Vec<(usize, Range<usize>)> = Vec::with_capacity(lines.len());
    for (idx, line) in lines.iter().enumerate() {
        let start = joined.len();
        if start + line.len() + 1 > ONE_SHOT_HIGHLIGHT_BYTES {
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

    let tokens = Highlighter::builtin().highlight(Some(lang.as_str()), &joined);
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
    // A name that is longer than its line goes on in the next one, or its end would be cut off.
    let el = el.wrap_anywhere();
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

    #[test]
    fn packed_chunk_round_trips_all_syntax_kinds_and_gaps() {
        let kinds = [
            Syntax::Keyword,
            Syntax::String,
            Syntax::Number,
            Syntax::Comment,
            Syntax::Type,
            Syntax::Function,
            Syntax::Property,
            Syntax::Punctuation,
            Syntax::Inserted,
            Syntax::Deleted,
            Syntax::Parameter,
            Syntax::Heading,
            Syntax::Link,
            Syntax::Operator,
            Syntax::Regex,
            Syntax::Attribute,
            Syntax::Variable,
        ];
        let mut line0 = Vec::new();
        let mut pos = 2usize;
        for kind in kinds {
            line0.push((pos..pos + 3, Paint::Kind(kind)));
            pos += 5; // 2-byte plain gap between runs
        }
        let lines = vec![
            line0.clone(),
            Vec::new(),
            vec![
                (0..4, Paint::Kind(Syntax::Keyword)),
                (4..10, Paint::Kind(Syntax::String)),
            ],
        ];
        let packed = PackedChunk::from_lines(&lines);
        assert_eq!(packed.line_count(), 3);
        assert!(packed.has_tokens());
        assert!(packed.memory_bytes() > 0);

        let mut decoded = Vec::new();
        for (idx, expected) in lines.iter().enumerate() {
            packed.decode_line(idx, &mut decoded);
            assert_eq!(&decoded, expected, "line {idx}");
        }
        // Out-of-bounds line decodes cleanly to empty.
        packed.decode_line(99, &mut decoded);
        assert!(decoded.is_empty());
    }

    #[test]
    fn next_chunk_to_emit_prioritizes_viewport_then_expands_outward() {
        let total = 10usize;
        let mut emitted = vec![false; total];
        // Viewport spans lines 500..650 -> chunks 3, 4, 5 (since CHUNK_LINES == 128).
        let vp = ChunkViewport::from_lines(500..650);
        let mut order = Vec::new();
        while let Some((chunk, vis)) = next_chunk_to_emit(&vp, total, &emitted) {
            emitted[chunk] = true;
            order.push((chunk, vis));
        }
        assert_eq!(
            order,
            vec![
                (3, true),
                (4, true),
                (5, true),
                (6, false),
                (2, false),
                (7, false),
                (1, false),
                (8, false),
                (0, false),
                (9, false),
            ]
        );
    }

    #[test]
    fn next_chunk_to_emit_handles_disjoint_hunks_without_marking_gap_visible() {
        let total = 500usize;
        let mut emitted = vec![false; total];
        let vp = ChunkViewport::from_chunks([1, 400]);
        let (first, vis1) = next_chunk_to_emit(&vp, total, &emitted).unwrap();
        emitted[first] = true;
        let (second, vis2) = next_chunk_to_emit(&vp, total, &emitted).unwrap();
        emitted[second] = true;
        let (third, vis3) = next_chunk_to_emit(&vp, total, &emitted).unwrap();
        assert_eq!((first, vis1), (1, true));
        assert_eq!((second, vis2), (400, true));
        assert!(!vis3, "collapsed gap chunks must not be marked visible");
        assert!(third == 2 || third == 401);
    }

    #[test]
    fn file_highlights_budget_evicts_farthest_and_protects_disjoint_visible_chunks() {
        let make_chunk = || {
            let line = vec![(0..5, Paint::Kind(Syntax::Keyword)); 1];
            PackedChunk::from_lines(&vec![line; CHUNK_LINES])
        };
        let sample = make_chunk();
        let entry_cost = sample.memory_bytes() + CHUNK_ENTRY_OVERHEAD;
        // Budget fits exactly 3 chunks.
        let budget = entry_cost * 3;
        let mut cache = FileHighlights::with_budget(budget);
        let vp0 = ChunkViewport::from_chunks([0]);

        assert!(cache.insert_chunk(0, make_chunk(), &vp0));
        assert!(cache.insert_chunk(1, make_chunk(), &vp0));
        assert!(cache.insert_chunk(2, make_chunk(), &vp0));
        assert_eq!(cache.cached_chunks(), 3);
        assert!(cache.memory_bytes() <= budget);
        assert!(!cache.evicted_any());

        // Chunk 8 is farther from vp0 than all cached chunks (0, 1, 2): skipped, no thrash.
        assert!(!cache.insert_chunk(8, make_chunk(), &vp0));
        assert!(cache.evicted_any());
        assert_eq!(cache.cached_chunks(), 3);
        assert!(cache.has_chunk(0) && cache.has_chunk(1) && cache.has_chunk(2));
        assert!(!cache.has_chunk(8));

        // Disjoint viewport: chunks 0 and 400 are both visible! Chunk 400 enters and evicts
        // non-visible chunk 2 while both visible chunks (0 and 400) remain resident.
        let vp_disjoint = ChunkViewport::from_chunks([0, 400]);
        assert!(cache.insert_chunk(400, make_chunk(), &vp_disjoint));
        assert!(cache.has_chunk(0));
        assert!(cache.has_chunk(400));
        assert!(!cache.has_chunk(2));
        assert!(cache.memory_bytes() <= budget);
    }

    #[test]
    fn sanitize_lone_cr_preserves_crlf_and_byte_length() {
        let mut crlf = "pub fn a() {}\r\npub fn b() {}\r\n".to_string();
        let orig = crlf.clone();
        sanitize_lone_cr(&mut crlf);
        assert_eq!(crlf, orig);

        let mut lone = "let x = \"a\rb\";\nlet y = 1;\r".to_string();
        let orig_len = lone.len();
        sanitize_lone_cr(&mut lone);
        assert_eq!(lone.len(), orig_len);
        assert_eq!(lone, "let x = \"a b\";\nlet y = 1; ");
    }

    #[test]
    fn syntax_session_matches_one_shot_highlight_document_on_small_files() {
        use rune_kit::syntax::{SessionConfig, SyntaxSession};

        let cases = [
            (
                "src/lib.rs",
                "/* block\n   comment */\npub fn add(a: i32, b: i32) -> i32 {\n    let s = \"hello\\nworld\";\n    a + b + s.len() as i32\n}\n",
            ),
            (
                "web/app.ts",
                "interface User { id: number; name: string }\nexport const greet = (u: User) => `hi ${u.name}`;\n",
            ),
            (
                "script.py",
                "# comment\ndef fib(n: int) -> int:\n    return n if n < 2 else fib(n - 1) + fib(n - 2)\n",
            ),
            (
                "config.yaml",
                "# header\nname: glintdiff\nenabled: true\ncount: 42\n",
            ),
            (
                "page.html",
                "<html><body class=\"main\"><!-- note -->Hi</body></html>\n",
            ),
            (
                "data.json",
                "{\n  \"key\": \"value\",\n  \"count\": 123,\n  \"ok\": true\n}\n",
            ),
        ];

        for (path, source) in cases {
            let lang = resolve_language(path).expect("known language");
            let one_shot = highlight_document(path, source);

            let mut session =
                SyntaxSession::with_config(Some(lang.as_str()), source, SessionConfig::default());
            session.flush();

            let mut line_buf = Vec::with_capacity(session.line_count());
            let mut scratch = Vec::new();
            for line in 0..session.line_count() {
                scratch.clear();
                let _ = session.line_highlights_into(line, &mut scratch);
                line_buf.push(scratch.clone());
            }
            let packed = PackedChunk::from_lines(&line_buf);
            assert_eq!(
                packed.line_count(),
                one_shot.len(),
                "{path} line count mismatch"
            );
            let mut decoded = Vec::new();
            for (idx, expected) in one_shot.iter().enumerate() {
                packed.decode_line(idx, &mut decoded);
                assert_eq!(
                    &decoded, expected,
                    "{path} line {idx} tokens differ from one-shot highlight_document"
                );
            }
        }
    }
}
