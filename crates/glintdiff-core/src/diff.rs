//! Lazy per-file diff engine built on `gix-imara-diff`.
//!
//! Computes:
//! - Line-shift-resilient hunk hashes (`sha256(path, normalized_removed, normalized_added)`)
//! - Unified diff hunks with expandable context (`+20 lines` / `full file`)
//! - Aligned side-by-side rows
//! - Intra-line word/token highlighting spans
//! - Whitespace-ignore mode without altering displayed source lines

use std::collections::{BTreeMap, HashSet};

use gix_imara_diff::{Algorithm, Diff, InternedInput, TokenSource};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::store::DiffSide;

/// Adapter exposing a `&[&str]` slice as a `gix_imara_diff::TokenSource`.
struct SliceTokens<'a>(&'a [&'a str]);

impl<'a> TokenSource for SliceTokens<'a> {
    type Token = &'a str;
    type Tokenizer = std::iter::Copied<std::slice::Iter<'a, &'a str>>;

    fn tokenize(&self) -> Self::Tokenizer {
        self.0.iter().copied()
    }

    fn estimate_tokens(&self) -> u32 {
        self.0.len().min(u32::MAX as usize) as u32
    }
}

/// Maximum line length for intra-line word diffing to keep diffing strictly bounded.
const MAX_INTRALINE_LEN: usize = 2048;

/// Options controlling diff computation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffOptions {
    /// Context lines surrounding each change hunk (default: 3).
    pub context_lines: usize,
    /// Ignore whitespace differences when matching lines.
    pub ignore_whitespace: bool,
    /// Show the full file with all unchanged lines expanded.
    pub expand_all_context: bool,
    /// Extra lines expanded at specific gap indices (0 = before hunk 0, i = before hunk i,
    /// `hunks.len()` = after last hunk).
    pub expanded_gaps: BTreeMap<usize, usize>,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            context_lines: 3,
            ignore_whitespace: false,
            expand_all_context: false,
            expanded_gaps: BTreeMap::new(),
        }
    }
}

/// Byte span within a diff line indicating an intra-line changed token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineSpan {
    pub start: usize,
    pub end: usize,
    pub emphasized: bool,
}

/// Classification of a single line within a diff hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Context,
    Added,
    Deleted,
}

/// Single line inside a `DiffHunk`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub content: String,
    pub inline_spans: Vec<InlineSpan>,
}

/// What is shown of a line that is too long to be shown whole
/// ([`MAX_LINE_DISPLAY_CHARS`](crate::MAX_LINE_DISPLAY_CHARS)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineCut {
    /// How many bytes of the line are shown: its first `MAX_LINE_DISPLAY_CHARS` characters.
    pub shown_bytes: usize,
    /// How many characters follow them.
    pub hidden_chars: usize,
}

/// Where `line` is cut for display, when it is longer than
/// [`MAX_LINE_DISPLAY_CHARS`](crate::MAX_LINE_DISPLAY_CHARS) characters. `None` for a line
/// that is shown whole, which costs nothing to find out for a line of ordinary length.
pub fn cut_long_line(line: &str) -> Option<LineCut> {
    // A line has at most as many characters as bytes.
    if line.len() <= crate::MAX_LINE_DISPLAY_CHARS {
        return None;
    }
    let (shown_bytes, _) = line.char_indices().nth(crate::MAX_LINE_DISPLAY_CHARS)?;
    Some(LineCut {
        shown_bytes,
        hidden_chars: line[shown_bytes..].chars().count(),
    })
}

impl LineCut {
    /// Whether the part of the line that is not shown holds changed text, so that the note in
    /// its place has to say so: a reviewer must not take a line for unchanged beyond what
    /// they see.
    ///
    /// `line_changed` is whether the line is an added or removed one. `spans` are its
    /// intra-line spans: where there are some, they say which parts changed, and the hidden
    /// part is changed when an emphasized span reaches into it. Where there are none (they
    /// are not computed for long lines), the whole of an added or removed line is a change.
    pub fn hides_changes(&self, line_changed: bool, spans: &[InlineSpan]) -> bool {
        line_changed
            && (spans.is_empty()
                || spans
                    .iter()
                    .any(|span| span.emphasized && span.end > self.shown_bytes))
    }

    /// The note that stands for the part of the line that is not shown.
    pub fn note(&self, hides_changes: bool) -> String {
        let hidden = group_thousands(self.hidden_chars);
        let unit = if self.hidden_chars == 1 {
            "character"
        } else {
            "characters"
        };
        if hides_changes {
            format!("… {hidden} more {unit} on this line, including changes")
        } else {
            format!("… {hidden} more {unit} on this line")
        }
    }
}

/// `n` with a comma between groups of three digits.
fn group_thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// One visual row in side-by-side mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideBySideRow {
    pub left: Option<DiffLine>,
    pub right: Option<DiffLine>,
}

/// One diff hunk with stable content-based identity and pre-aligned side-by-side rows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub index: usize,
    pub hunk_hash: String,
    pub header: String,
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub lines: Vec<DiffLine>,
    pub side_by_side: Vec<SideBySideRow>,
    /// Number of hidden context lines immediately before this hunk (gap index = `self.index`).
    pub hidden_before: usize,
}

/// Complete computed diff for a single file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    pub is_binary: bool,
    pub truncated: bool,
    pub total_old_lines: usize,
    pub total_new_lines: usize,
    pub additions: usize,
    pub deletions: usize,
    pub hunks: Vec<DiffHunk>,
    /// Number of hidden context lines after the last hunk (gap index = `hunks.len()`).
    pub hidden_after: usize,
}

impl DiffHunk {
    /// The first line the hunk shows, which is what a comment on the hunk's header is
    /// anchored to: its first line on the new side, or on the old side when it has none
    /// there (the hunk of a deleted file, whose `new_start` is a line no row shows).
    pub fn first_line(&self) -> (DiffSide, u32) {
        if self.new_count == 0 {
            (DiffSide::Old, self.old_start.max(1))
        } else {
            (DiffSide::New, self.new_start.max(1))
        }
    }
}

impl FileDiff {
    /// Returns sets of 1-based line numbers touched on the old and new sides.
    pub fn changed_line_sets(&self) -> (HashSet<u32>, HashSet<u32>) {
        let mut old_set = HashSet::new();
        let mut new_set = HashSet::new();
        for hunk in &self.hunks {
            for line in &hunk.lines {
                match line.kind {
                    DiffLineKind::Deleted => {
                        if let Some(n) = line.old_line {
                            old_set.insert(n);
                        }
                    }
                    DiffLineKind::Added => {
                        if let Some(n) = line.new_line {
                            new_set.insert(n);
                        }
                    }
                    DiffLineKind::Context => {}
                }
            }
        }
        (old_set, new_set)
    }

    /// Extracts a compact snippet around an anchor line or hunk for comment storage and MCP handoff.
    pub fn snippet_for_hunk(&self, hunk_idx: usize, max_lines: usize) -> Option<String> {
        let hunk = self.hunks.get(hunk_idx)?;
        let mut out = String::new();
        out.push_str(&hunk.header);
        out.push('\n');
        for line in hunk.lines.iter().take(max_lines.max(1)) {
            let prefix = match line.kind {
                DiffLineKind::Context => ' ',
                DiffLineKind::Added => '+',
                DiffLineKind::Deleted => '-',
            };
            out.push(prefix);
            out.push_str(&line.content);
            out.push('\n');
        }
        Some(out)
    }
}

/// Computes the line-shift-resilient SHA-256 hunk hash:
/// `sha256(path, normalized_removed_lines, normalized_added_lines)`.
pub fn compute_hunk_hash(path: &str, removed: &[&str], added: &[&str]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(path.as_bytes());
    hasher.update(b"\0-\0");
    for line in removed {
        hasher.update(normalize_for_hash(line).as_bytes());
        hasher.update(b"\n");
    }
    hasher.update(b"\0+\0");
    for line in added {
        hasher.update(normalize_for_hash(line).as_bytes());
        hasher.update(b"\n");
    }
    hex::encode(hasher.finalize())
}

/// Computes a stable SHA-256 hash of a file's net diff content (independent of line numbers).
pub fn compute_net_diff_hash(path: &str, old_text: &str, new_text: &str) -> String {
    let old_lines = split_lines(old_text);
    let new_lines = split_lines(new_text);
    let input = InternedInput::new(
        SliceTokens(old_lines.as_slice()),
        SliceTokens(new_lines.as_slice()),
    );
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);

    let mut hasher = Sha256::new();
    hasher.update(path.as_bytes());
    hasher.update(b"\0");
    for hunk in diff.hunks() {
        hasher.update(b"H-\0");
        for idx in hunk.before {
            hasher.update(normalize_for_hash(old_lines[idx as usize]).as_bytes());
            hasher.update(b"\n");
        }
        hasher.update(b"H+\0");
        for idx in hunk.after {
            hasher.update(normalize_for_hash(new_lines[idx as usize]).as_bytes());
            hasher.update(b"\n");
        }
    }
    hex::encode(hasher.finalize())
}

/// Computes fast `(additions, deletions, net_diff_hash)` stats without building side-by-side rows
/// or intra-line token spans (used during initial repository scan).
pub fn compute_diff_stats(path: &str, old_text: &str, new_text: &str) -> (usize, usize, String) {
    let old_lines = split_lines(old_text);
    let new_lines = split_lines(new_text);
    let input = InternedInput::new(
        SliceTokens(old_lines.as_slice()),
        SliceTokens(new_lines.as_slice()),
    );
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);

    let mut additions = 0usize;
    let mut deletions = 0usize;
    let mut hasher = Sha256::new();
    hasher.update(path.as_bytes());
    hasher.update(b"\0");

    for hunk in diff.hunks() {
        deletions += hunk.before.len();
        additions += hunk.after.len();
        hasher.update(b"H-\0");
        for idx in hunk.before {
            hasher.update(normalize_for_hash(old_lines[idx as usize]).as_bytes());
            hasher.update(b"\n");
        }
        hasher.update(b"H+\0");
        for idx in hunk.after {
            hasher.update(normalize_for_hash(new_lines[idx as usize]).as_bytes());
            hasher.update(b"\n");
        }
    }

    (additions, deletions, hex::encode(hasher.finalize()))
}

/// Computes a full lazy `FileDiff` for a focused file.
pub fn compute_file_diff(
    path: &str,
    old_path: Option<&str>,
    old_text: &str,
    new_text: &str,
    opts: &DiffOptions,
) -> FileDiff {
    let old_lines = split_lines(old_text);
    let new_lines = split_lines(new_text);

    let old_norm: Vec<String>;
    let new_norm: Vec<String>;
    let raw_changes: Vec<(std::ops::Range<usize>, std::ops::Range<usize>)> =
        if opts.ignore_whitespace {
            old_norm = old_lines.iter().map(|l| collapse_whitespace(l)).collect();
            new_norm = new_lines.iter().map(|l| collapse_whitespace(l)).collect();
            let old_refs: Vec<&str> = old_norm.iter().map(String::as_str).collect();
            let new_refs: Vec<&str> = new_norm.iter().map(String::as_str).collect();
            let input = InternedInput::new(
                SliceTokens(old_refs.as_slice()),
                SliceTokens(new_refs.as_slice()),
            );
            let mut diff = Diff::compute(Algorithm::Histogram, &input);
            diff.postprocess_lines(&input);
            diff.hunks()
                .map(|h| {
                    (
                        h.before.start as usize..h.before.end as usize,
                        h.after.start as usize..h.after.end as usize,
                    )
                })
                .collect()
        } else {
            let input = InternedInput::new(
                SliceTokens(old_lines.as_slice()),
                SliceTokens(new_lines.as_slice()),
            );
            let mut diff = Diff::compute(Algorithm::Histogram, &input);
            diff.postprocess_lines(&input);
            diff.hunks()
                .map(|h| {
                    (
                        h.before.start as usize..h.before.end as usize,
                        h.after.start as usize..h.after.end as usize,
                    )
                })
                .collect()
        };

    if raw_changes.is_empty() {
        return FileDiff {
            path: path.to_string(),
            old_path: old_path.map(ToString::to_string),
            is_binary: false,
            truncated: false,
            total_old_lines: old_lines.len(),
            total_new_lines: new_lines.len(),
            additions: 0,
            deletions: 0,
            hunks: Vec::new(),
            hidden_after: 0,
        };
    }

    // Group raw change ranges into display hunks using `context_lines` (or single full-file hunk).
    let mut grouped: Vec<Vec<(std::ops::Range<usize>, std::ops::Range<usize>)>> = Vec::new();
    if opts.expand_all_context {
        grouped.push(raw_changes);
    } else {
        let merge_threshold = opts.context_lines.saturating_mul(2);
        for change in raw_changes {
            if let Some(last_group) = grouped.last_mut() {
                let prev = last_group.last().expect("group non-empty");
                let gap_old = change.0.start.saturating_sub(prev.0.end);
                let gap_new = change.1.start.saturating_sub(prev.1.end);
                if gap_old <= merge_threshold && gap_new <= merge_threshold {
                    last_group.push(change);
                    continue;
                }
            }
            grouped.push(vec![change]);
        }
    }

    let mut total_additions = 0usize;
    let mut total_deletions = 0usize;
    let mut hunks = Vec::with_capacity(grouped.len());
    let mut prev_old_end = 0usize;
    let mut prev_new_end = 0usize;

    for (hunk_idx, group) in grouped.iter().enumerate() {
        let first = group.first().expect("group non-empty");
        let last = group.last().expect("group non-empty");

        let extra_before = opts.expanded_gaps.get(&hunk_idx).copied().unwrap_or(0);
        let extra_after = if hunk_idx + 1 == grouped.len() {
            opts.expanded_gaps.get(&grouped.len()).copied().unwrap_or(0)
        } else {
            0
        };

        let ctx_before = if opts.expand_all_context {
            first.0.start.max(first.1.start)
        } else {
            opts.context_lines.saturating_add(extra_before)
        };
        let ctx_after = if opts.expand_all_context {
            old_lines
                .len()
                .saturating_sub(last.0.end)
                .max(new_lines.len().saturating_sub(last.1.end))
        } else {
            opts.context_lines.saturating_add(extra_after)
        };

        let old_start = first.0.start.saturating_sub(ctx_before).max(prev_old_end);
        let new_start = first.1.start.saturating_sub(ctx_before).max(prev_new_end);
        let old_end = (last.0.end + ctx_after).min(old_lines.len());
        let new_end = (last.1.end + ctx_after).min(new_lines.len());

        let hidden_before = old_start.saturating_sub(prev_old_end);

        let mut lines = Vec::new();
        let mut removed_for_hash: Vec<&str> = Vec::new();
        let mut added_for_hash: Vec<&str> = Vec::new();

        let mut cur_old = old_start;
        let mut cur_new = new_start;

        for (old_rng, new_rng) in group {
            // Leading / intermediate context lines
            while cur_old < old_rng.start && cur_new < new_rng.start {
                lines.push(DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some((cur_old + 1) as u32),
                    new_line: Some((cur_new + 1) as u32),
                    content: new_lines[cur_new].to_string(),
                    inline_spans: Vec::new(),
                });
                cur_old += 1;
                cur_new += 1;
            }

            let del_start_idx = lines.len();
            for oi in old_rng.clone() {
                let text = old_lines[oi];
                removed_for_hash.push(text);
                total_deletions += 1;
                lines.push(DiffLine {
                    kind: DiffLineKind::Deleted,
                    old_line: Some((oi + 1) as u32),
                    new_line: None,
                    content: text.to_string(),
                    inline_spans: Vec::new(),
                });
            }
            let add_start_idx = lines.len();
            for ni in new_rng.clone() {
                let text = new_lines[ni];
                added_for_hash.push(text);
                total_additions += 1;
                lines.push(DiffLine {
                    kind: DiffLineKind::Added,
                    old_line: None,
                    new_line: Some((ni + 1) as u32),
                    content: text.to_string(),
                    inline_spans: Vec::new(),
                });
            }

            // Compute intra-line word diffs for paired delete/add runs.
            let del_count = add_start_idx - del_start_idx;
            let add_count = lines.len() - add_start_idx;
            let pairs = del_count.min(add_count);
            for offset in 0..pairs {
                let del_idx = del_start_idx + offset;
                let add_idx = add_start_idx + offset;
                let (del_spans, add_spans) =
                    compute_intraline_spans(&lines[del_idx].content, &lines[add_idx].content);
                lines[del_idx].inline_spans = del_spans;
                lines[add_idx].inline_spans = add_spans;
            }

            cur_old = old_rng.end;
            cur_new = new_rng.end;
        }

        // Trailing context lines
        while cur_old < old_end && cur_new < new_end {
            lines.push(DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some((cur_old + 1) as u32),
                new_line: Some((cur_new + 1) as u32),
                content: new_lines[cur_new].to_string(),
                inline_spans: Vec::new(),
            });
            cur_old += 1;
            cur_new += 1;
        }

        let actual_old_count = cur_old.saturating_sub(old_start);
        let actual_new_count = cur_new.saturating_sub(new_start);
        let display_old_start = if actual_old_count == 0 {
            old_start as u32
        } else {
            (old_start + 1) as u32
        };
        let display_new_start = if actual_new_count == 0 {
            new_start as u32
        } else {
            (new_start + 1) as u32
        };

        let header = format!(
            "@@ -{},{} +{},{} @@",
            display_old_start, actual_old_count, display_new_start, actual_new_count
        );
        let hunk_hash = compute_hunk_hash(path, &removed_for_hash, &added_for_hash);
        let side_by_side = build_side_by_side(&lines);

        hunks.push(DiffHunk {
            index: hunk_idx,
            hunk_hash,
            header,
            old_start: display_old_start,
            old_count: actual_old_count as u32,
            new_start: display_new_start,
            new_count: actual_new_count as u32,
            lines,
            side_by_side,
            hidden_before,
        });

        prev_old_end = cur_old;
        prev_new_end = cur_new;
    }

    let hidden_after = old_lines
        .len()
        .saturating_sub(prev_old_end)
        .max(new_lines.len().saturating_sub(prev_new_end));

    FileDiff {
        path: path.to_string(),
        old_path: old_path.map(ToString::to_string),
        is_binary: false,
        truncated: false,
        total_old_lines: old_lines.len(),
        total_new_lines: new_lines.len(),
        additions: total_additions,
        deletions: total_deletions,
        hunks,
        hidden_after,
    }
}

/// Computes an interdiff between a last-reviewed file snapshot and the current file contents.
pub fn compute_interdiff(
    path: &str,
    snapshot_text: &str,
    current_text: &str,
    opts: &DiffOptions,
) -> FileDiff {
    compute_file_diff(path, None, snapshot_text, current_text, opts)
}

/// The line of `new` that line `line` (counted from 1) of `old` is. A line that was replaced is
/// the one in its place, a line that was removed the one that follows it, and a line past the
/// end the last one.
pub fn line_across(old: &str, new: &str, line: u32) -> u32 {
    let old_lines = split_lines(old);
    let new_lines = split_lines(new);
    if old_lines.is_empty() {
        return 1;
    }
    let input = InternedInput::new(
        SliceTokens(old_lines.as_slice()),
        SliceTokens(new_lines.as_slice()),
    );
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);

    let at = line.saturating_sub(1);
    // Where the unchanged lines after the last change above `at` begin, in both texts.
    let (mut old_from, mut new_from) = (0, 0);
    for hunk in diff.hunks() {
        if at < hunk.before.start {
            break;
        }
        if at < hunk.before.end {
            let last = hunk.after.len().saturating_sub(1) as u32;
            let within = (at - hunk.before.start).min(last);
            return clamp_line(hunk.after.start + within + 1, new_lines.len());
        }
        (old_from, new_from) = (hunk.before.end, hunk.after.end);
    }
    clamp_line(new_from + (at - old_from) + 1, new_lines.len())
}

fn clamp_line(line: u32, count: usize) -> u32 {
    line.clamp(1, count.clamp(1, u32::MAX as usize) as u32)
}

/// Aligns unified hunk lines into side-by-side rows.
fn build_side_by_side(lines: &[DiffLine]) -> Vec<SideBySideRow> {
    let mut rows = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        match lines[i].kind {
            DiffLineKind::Context => {
                rows.push(SideBySideRow {
                    left: Some(lines[i].clone()),
                    right: Some(lines[i].clone()),
                });
                i += 1;
            }
            DiffLineKind::Deleted => {
                let del_start = i;
                while i < lines.len() && lines[i].kind == DiffLineKind::Deleted {
                    i += 1;
                }
                let add_start = i;
                while i < lines.len() && lines[i].kind == DiffLineKind::Added {
                    i += 1;
                }
                let dels = &lines[del_start..add_start];
                let adds = &lines[add_start..i];
                let max_len = dels.len().max(adds.len());
                for k in 0..max_len {
                    rows.push(SideBySideRow {
                        left: dels.get(k).cloned(),
                        right: adds.get(k).cloned(),
                    });
                }
            }
            DiffLineKind::Added => {
                rows.push(SideBySideRow {
                    left: None,
                    right: Some(lines[i].clone()),
                });
                i += 1;
            }
        }
    }
    rows
}

/// Computes intra-line word/token emphasis spans for a paired deleted/added line.
pub fn compute_intraline_spans(
    old_line: &str,
    new_line: &str,
) -> (Vec<InlineSpan>, Vec<InlineSpan>) {
    if old_line.len() > MAX_INTRALINE_LEN || new_line.len() > MAX_INTRALINE_LEN {
        return (Vec::new(), Vec::new());
    }
    if old_line.is_empty() && new_line.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let old_tokens = tokenize_words(old_line);
    let new_tokens = tokenize_words(new_line);
    let old_strs: Vec<&str> = old_tokens.iter().map(|t| t.text).collect();
    let new_strs: Vec<&str> = new_tokens.iter().map(|t| t.text).collect();

    let input = InternedInput::new(
        SliceTokens(old_strs.as_slice()),
        SliceTokens(new_strs.as_slice()),
    );
    let diff = Diff::compute(Algorithm::Histogram, &input);

    let mut old_emphasized = vec![false; old_tokens.len()];
    let mut new_emphasized = vec![false; new_tokens.len()];

    for hunk in diff.hunks() {
        for idx in hunk.before {
            old_emphasized[idx as usize] = true;
        }
        for idx in hunk.after {
            new_emphasized[idx as usize] = true;
        }
    }

    (
        merge_token_spans(&old_tokens, &old_emphasized),
        merge_token_spans(&new_tokens, &new_emphasized),
    )
}

struct WordToken<'a> {
    start: usize,
    end: usize,
    text: &'a str,
}

fn tokenize_words(line: &str) -> Vec<WordToken<'_>> {
    let mut tokens = Vec::new();
    let mut chars = line.char_indices().peekable();
    while let Some(&(start, ch)) = chars.peek() {
        let cls = char_class(ch);
        let mut end = start + ch.len_utf8();
        chars.next();
        if cls != 2 {
            while let Some(&(idx, next_ch)) = chars.peek() {
                if char_class(next_ch) == cls {
                    end = idx + next_ch.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
        }
        tokens.push(WordToken {
            start,
            end,
            text: &line[start..end],
        });
    }
    tokens
}

fn char_class(ch: char) -> u8 {
    if ch.is_alphanumeric() || ch == '_' {
        0
    } else if ch.is_whitespace() {
        1
    } else {
        2
    }
}

fn merge_token_spans(tokens: &[WordToken<'_>], emphasized: &[bool]) -> Vec<InlineSpan> {
    let mut spans: Vec<InlineSpan> = Vec::new();
    for (tok, &emp) in tokens.iter().zip(emphasized.iter()) {
        if let Some(last) = spans.last_mut()
            && last.emphasized == emp
            && last.end == tok.start
        {
            last.end = tok.end;
            continue;
        }
        spans.push(InlineSpan {
            start: tok.start,
            end: tok.end,
            emphasized: emp,
        });
    }
    spans
}

/// Splits `text` into lines without their line breaks.
///
/// A line ends at `\n`. One `\r` at the end of a line (before its `\n`, or at the very end of
/// the text) is not part of the line. A final `\n` closes the last line and does not start
/// another one, so `"a\n"` is one line and `"a\n\n"` is two.
///
/// One pass over the text: this runs on both sides of every diff, so its cost must not depend
/// on what the lines contain.
fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.strip_suffix('\n')
        .unwrap_or(text)
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

fn normalize_for_hash(line: &str) -> &str {
    line.trim_end_matches(['\r', '\n'])
}

fn collapse_whitespace(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_ws = false;
    for ch in line.trim().chars() {
        if ch.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_line_of_a_hunk_is_a_line_the_hunk_shows() {
        let opts = DiffOptions::default();
        // A change: the hunk starts with context, which both sides have.
        let changed =
            compute_file_diff("a.txt", None, "one\ntwo\nthree\n", "one\n2\nthree\n", &opts);
        assert_eq!(changed.hunks[0].first_line(), (DiffSide::New, 1));
        // An added file has new lines only.
        let added = compute_file_diff("a.txt", None, "", "one\ntwo\n", &opts);
        assert_eq!(added.hunks[0].first_line(), (DiffSide::New, 1));
        // A deleted file has no line on the new side: its `new_start` is 0, and line 1 of
        // the new side is a line no row shows.
        let deleted = compute_file_diff("a.txt", None, "one\ntwo\n", "", &opts);
        assert_eq!(deleted.hunks[0].new_count, 0);
        assert_eq!(deleted.hunks[0].first_line(), (DiffSide::Old, 1));
        let shown = deleted.hunks[0].lines.iter().any(|l| l.old_line == Some(1));
        assert!(shown, "the old side of the hunk starts at line 1");
    }

    #[test]
    fn a_line_is_cut_for_display_only_beyond_the_limit_and_between_characters() {
        let limit = crate::MAX_LINE_DISPLAY_CHARS;
        assert_eq!(cut_long_line(""), None);
        assert_eq!(cut_long_line("let total = price * 10;"), None);
        // Exactly at the limit: shown whole. One more character: cut.
        assert_eq!(cut_long_line(&"x".repeat(limit)), None);
        assert_eq!(
            cut_long_line(&"x".repeat(limit + 1)),
            Some(LineCut {
                shown_bytes: limit,
                hidden_chars: 1
            })
        );
        // The limit counts characters, not bytes: a line of two-byte characters at the
        // limit is twice the bytes and still shown whole.
        assert_eq!(cut_long_line(&"é".repeat(limit)), None);
        // The cut falls between two characters, and what is hidden is counted in
        // characters: one ASCII character, then multi-byte ones across the cut.
        let line = format!("x{}", "é".repeat(limit + 9));
        let cut = cut_long_line(&line).expect("longer than the limit");
        assert_eq!(cut.shown_bytes, 1 + 2 * (limit - 1));
        assert!(line.is_char_boundary(cut.shown_bytes));
        assert_eq!(line[..cut.shown_bytes].chars().count(), limit);
        assert_eq!(cut.hidden_chars, 10);
        assert_eq!(line[cut.shown_bytes..].chars().count(), cut.hidden_chars);
        let wide = "漢".repeat(limit + 1);
        let cut = cut_long_line(&wide).unwrap();
        assert_eq!((cut.shown_bytes, cut.hidden_chars), (3 * limit, 1));
    }

    #[test]
    fn the_note_of_a_cut_line_says_when_the_hidden_part_is_changed() {
        let limit = crate::MAX_LINE_DISPLAY_CHARS;
        let cut = cut_long_line(&"x".repeat(limit + 1_562_885)).unwrap();
        assert_eq!(cut.note(false), "… 1,562,885 more characters on this line");
        assert_eq!(
            cut.note(true),
            "… 1,562,885 more characters on this line, including changes"
        );
        let one = cut_long_line(&"x".repeat(limit + 1)).unwrap();
        assert_eq!(one.note(false), "… 1 more character on this line");
        assert_eq!(group_thousands(0), "0");
        assert_eq!(group_thousands(999), "999");
        assert_eq!(group_thousands(1_000), "1,000");
        assert_eq!(group_thousands(12_345_678), "12,345,678");

        let span = |start: usize, end: usize, emphasized: bool| InlineSpan {
            start,
            end,
            emphasized,
        };
        // An unchanged line hides no change, whatever its spans say.
        assert!(!cut.hides_changes(false, &[]));
        assert!(!cut.hides_changes(false, &[span(limit + 5, limit + 9, true)]));
        // An added or removed line without intra-line spans is a change from end to end.
        assert!(cut.hides_changes(true, &[]));
        // With spans, the hidden part is changed when a changed span is wholly beyond the
        // cut or straddles it, and unchanged when every changed span ends before it.
        assert!(cut.hides_changes(true, &[span(limit + 5, limit + 9, true)]));
        assert!(cut.hides_changes(true, &[span(limit - 3, limit + 2, true)]));
        assert!(!cut.hides_changes(true, &[span(10, 20, true)]));
        assert!(!cut.hides_changes(true, &[span(limit - 3, limit, true)]));
        // A span that is not a change does not count, wherever it is.
        assert!(!cut.hides_changes(
            true,
            &[span(10, 20, true), span(limit - 3, limit + 50, false)]
        ));
    }

    #[test]
    fn hunk_hash_is_resilient_to_line_number_shifts() {
        let old1 = "fn a() {}\nfn b() {\n    let x = 1;\n}\n";
        let new1 = "fn a() {}\nfn b() {\n    let x = 2;\n}\n";

        let old2 = "// prepended header\n// second line\nfn a() {}\nfn b() {\n    let x = 1;\n}\n";
        let new2 = "// prepended header\n// second line\nfn a() {}\nfn b() {\n    let x = 2;\n}\n";

        let d1 = compute_file_diff("src/lib.rs", None, old1, new1, &DiffOptions::default());
        let d2 = compute_file_diff("src/lib.rs", None, old2, new2, &DiffOptions::default());

        assert_eq!(d1.hunks.len(), 1);
        assert_eq!(d2.hunks.len(), 1);
        assert_ne!(d1.hunks[0].old_start, d2.hunks[0].old_start);
        assert_eq!(d1.hunks[0].hunk_hash, d2.hunks[0].hunk_hash);
    }

    #[test]
    fn intraline_diff_highlights_changed_tokens() {
        let (old_spans, new_spans) =
            compute_intraline_spans("let total = price * 10;", "let total = price * 20;");
        let old_emp: Vec<&str> = old_spans
            .iter()
            .filter(|s| s.emphasized)
            .map(|s| &"let total = price * 10;"[s.start..s.end])
            .collect();
        let new_emp: Vec<&str> = new_spans
            .iter()
            .filter(|s| s.emphasized)
            .map(|s| &"let total = price * 20;"[s.start..s.end])
            .collect();
        assert_eq!(old_emp, vec!["10"]);
        assert_eq!(new_emp, vec!["20"]);
    }

    #[test]
    fn ignore_whitespace_hides_indentation_only_changes() {
        let old = "fn main() {\n    println!(\"hi\");\n}\n";
        let new = "fn main() {\n        println!(\"hi\");\n}\n";

        let strict = compute_file_diff("src/main.rs", None, old, new, &DiffOptions::default());
        assert_eq!(strict.hunks.len(), 1);

        let relaxed = compute_file_diff(
            "src/main.rs",
            None,
            old,
            new,
            &DiffOptions {
                ignore_whitespace: true,
                ..Default::default()
            },
        );
        assert!(relaxed.hunks.is_empty());
    }

    #[test]
    fn expandable_context_reduces_hidden_lines() {
        let mut old_lines = Vec::new();
        let mut new_lines = Vec::new();
        for i in 1..=30 {
            old_lines.push(format!("line {i}"));
            if i == 25 {
                new_lines.push("line 25 CHANGED".to_string());
            } else {
                new_lines.push(format!("line {i}"));
            }
        }
        let old = old_lines.join("\n") + "\n";
        let new = new_lines.join("\n") + "\n";

        let d_default = compute_file_diff("a.txt", None, &old, &new, &DiffOptions::default());
        assert_eq!(d_default.hunks.len(), 1);
        assert!(d_default.hunks[0].hidden_before > 15);

        let mut expanded_gaps = BTreeMap::new();
        expanded_gaps.insert(0, 20);
        let d_exp = compute_file_diff(
            "a.txt",
            None,
            &old,
            &new,
            &DiffOptions {
                expanded_gaps,
                ..Default::default()
            },
        );
        assert!(d_exp.hunks[0].hidden_before < d_default.hunks[0].hidden_before);

        let d_full = compute_file_diff(
            "a.txt",
            None,
            &old,
            &new,
            &DiffOptions {
                expand_all_context: true,
                ..Default::default()
            },
        );
        assert_eq!(d_full.hunks[0].hidden_before, 0);
        assert_eq!(d_full.hidden_after, 0);
    }

    #[test]
    fn side_by_side_aligns_delete_and_add_pairs() {
        let old = "a\nb\nc\nd\n";
        let new = "a\nb_mod\nc_mod\nc_extra\nd\n";
        let diff = compute_file_diff("f.txt", None, old, new, &DiffOptions::default());
        let rows = &diff.hunks[0].side_by_side;
        assert_eq!(rows.len(), 5); // a, (b|b_mod), (c|c_mod), (None|c_extra), d
        assert!(rows[1].left.is_some() && rows[1].right.is_some());
        assert!(rows[3].left.is_none() && rows[3].right.is_some());
    }

    // Line splitting feeds every hash that keys stored review state, so the tests below hold
    // its output to what the previous implementation gave, and pin the hashes of a corpus.

    /// `split_lines` as it was while it recounted the lines of the whole text for every blank
    /// line. Kept as the reference the current one is compared against.
    fn split_lines_reference(text: &str) -> Vec<&str> {
        if text.is_empty() {
            return Vec::new();
        }
        text.split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .collect::<Vec<_>>()
            .into_iter()
            .enumerate()
            .filter(|&(idx, s)| {
                !(idx > 0
                    && s.is_empty()
                    && text.ends_with('\n')
                    && idx == text.split('\n').count() - 1)
            })
            .map(|(_, s)| s)
            .collect()
    }

    /// Small seedable generator (SplitMix64) so the corpus is the same on every run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }

        fn chance(&mut self, per_mille: u32) -> bool {
            self.next() % 1000 < u64::from(per_mille)
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Eol {
        Lf,
        CrLf,
        Mixed,
    }

    #[derive(Clone, Copy, Debug)]
    enum Ending {
        /// The last line ends with a line break, as in almost every source file.
        Newline,
        /// The last line has no line break.
        Unterminated,
        /// An empty line follows the last one.
        BlankLine,
    }

    #[derive(Clone, Copy, Debug)]
    enum Edit {
        Unchanged,
        Sparse,
        Light,
        Heavy,
        /// Only indentation changes, which `ignore_whitespace` hides.
        Indentation,
    }

    /// Lines that occur many times in real source code.
    const REPEATED_LINES: &[&str] = &[
        "}",
        "    }",
        "        }",
        "    return None;",
        "    Ok(())",
        "#[derive(Clone, Debug)]",
        "    let value = input;",
        "\t// note",
        "    }  ",
        "};",
        "    } else {",
        "        continue;",
    ];

    fn push_eol(out: &mut String, rng: &mut Rng, eol: Eol) {
        let crlf = match eol {
            Eol::Lf => false,
            Eol::CrLf => true,
            Eol::Mixed => rng.chance(500),
        };
        out.push_str(if crlf { "\r\n" } else { "\n" });
    }

    /// Text shaped like source code: blank lines, lines that repeat, and lines that occur once.
    fn source_like(
        rng: &mut Rng,
        lines: usize,
        blank_per_mille: u32,
        eol: Eol,
        ending: Ending,
    ) -> String {
        use std::fmt::Write as _;

        let mut out = String::new();
        for n in 0..lines {
            if rng.chance(blank_per_mille) {
                // A blank line.
            } else if rng.chance(300) {
                let _ = write!(out, "fn item_{n}_{}() {{", rng.below(1000));
            } else {
                out.push_str(REPEATED_LINES[rng.below(REPEATED_LINES.len())]);
            }
            push_eol(&mut out, rng, eol);
        }
        match ending {
            Ending::Newline => {}
            Ending::Unterminated => {
                if out.ends_with('\n') {
                    out.pop();
                }
                if out.ends_with('\r') {
                    out.pop();
                }
            }
            Ending::BlankLine => push_eol(&mut out, rng, eol),
        }
        out
    }

    /// Rewrites, inserts and drops lines of `text`, keeping each line's own line break.
    fn edited(text: &str, rng: &mut Rng, edit: Edit) -> String {
        use std::fmt::Write as _;

        let (modify, insert, delete) = match edit {
            Edit::Unchanged => return text.to_string(),
            Edit::Sparse => (4, 2, 2),
            Edit::Light => (30, 10, 10),
            Edit::Heavy => (350, 30, 30),
            Edit::Indentation => (200, 0, 0),
        };
        let mut out = String::with_capacity(text.len() + text.len() / 8);
        for piece in text.split_inclusive('\n') {
            let body = piece.trim_end_matches(['\n', '\r']);
            let eol = &piece[body.len()..];
            if rng.chance(delete) {
                continue;
            }
            if rng.chance(modify) {
                if matches!(edit, Edit::Indentation) {
                    out.push_str("  ");
                    out.push_str(body);
                } else {
                    out.push_str(body);
                    let _ = write!(out, " // rev {}", rng.below(1000));
                }
                out.push_str(eol);
            } else {
                out.push_str(piece);
            }
            if rng.chance(insert) {
                if !rng.chance(300) {
                    out.push_str(REPEATED_LINES[rng.below(REPEATED_LINES.len())]);
                }
                out.push_str(if eol.is_empty() { "\n" } else { eol });
            }
        }
        out
    }

    struct Case {
        name: String,
        old: String,
        new: String,
    }

    /// Short texts on which a line splitter can go wrong: no line break at the end, several,
    /// carriage returns alone and in pairs, lines of only spaces.
    const SHAPES: &[&str] = &[
        "",
        "\n",
        "\r\n",
        "\r",
        "\n\n",
        "\r\n\r\n",
        "a",
        "a\n",
        "a\r\n",
        "a\n\n",
        "a\r\n\r\n",
        "\na\n",
        "a\nb",
        "a\nb\n",
        "a\r\nb\r\n",
        "a\n\r",
        "a\r\r\n",
        "a\rb\n",
        " \n",
        "\n \n",
        "a\n\n\nb\n\n",
        "é\n\nü\n",
    ];

    const EDITS: [Edit; 5] = [
        Edit::Unchanged,
        Edit::Sparse,
        Edit::Light,
        Edit::Heavy,
        Edit::Indentation,
    ];

    /// The generated corpus: every pair of [`SHAPES`], source-like texts of many sizes, blank
    /// line densities, line endings and edits, and lines that repeat more often than the
    /// histogram diff tracks.
    fn generated_corpus() -> Vec<Case> {
        let mut cases = Vec::new();
        for (i, old) in SHAPES.iter().enumerate() {
            for (j, new) in SHAPES.iter().enumerate() {
                cases.push(Case {
                    name: format!("shape {i} -> {j}"),
                    old: (*old).to_string(),
                    new: (*new).to_string(),
                });
            }
        }

        let mut rng = Rng(0x5EED);
        for lines in [0usize, 1, 2, 3, 7, 40, 150] {
            for blank_per_mille in [0u32, 150, 450, 1000] {
                for eol in [Eol::Lf, Eol::CrLf, Eol::Mixed] {
                    for ending in [Ending::Newline, Ending::Unterminated, Ending::BlankLine] {
                        for edit in EDITS {
                            let old = source_like(&mut rng, lines, blank_per_mille, eol, ending);
                            let new = edited(&old, &mut rng, edit);
                            cases.push(Case {
                                name: format!(
                                    "{lines} lines, {blank_per_mille} blank, {eol:?}, {ending:?}, {edit:?}"
                                ),
                                old,
                                new,
                            });
                        }
                    }
                }
            }
        }

        for blank_per_mille in [150u32, 450] {
            for eol in [Eol::Lf, Eol::CrLf, Eol::Mixed] {
                for edit in [Edit::Sparse, Edit::Light, Edit::Heavy, Edit::Indentation] {
                    let old = source_like(&mut rng, 600, blank_per_mille, eol, Ending::Newline);
                    let new = edited(&old, &mut rng, edit);
                    cases.push(Case {
                        name: format!("600 lines, {blank_per_mille} blank, {eol:?}, {edit:?}"),
                        old,
                        new,
                    });
                }
            }
        }

        for (name, unit) in [("one line", "x\n"), ("line and blank", "}\n\n")] {
            for edit in [Edit::Sparse, Edit::Heavy] {
                let old = unit.repeat(400);
                let new = edited(&old, &mut rng, edit);
                cases.push(Case {
                    name: format!("400 times {name}, {edit:?}"),
                    old,
                    new,
                });
            }
        }
        cases
    }

    /// Large files full of blank lines, on which the previous `split_lines` took seconds: too
    /// slow to run as a reference here, so these are held by the pinned digest alone.
    fn large_corpus() -> Vec<Case> {
        let mut rng = Rng(0xB16);
        let mut cases = Vec::new();
        for blank_per_mille in [150u32, 400] {
            for edit in [Edit::Sparse, Edit::Heavy] {
                let old = source_like(&mut rng, 6000, blank_per_mille, Eol::Lf, Ending::Newline);
                let new = edited(&old, &mut rng, edit);
                cases.push(Case {
                    name: format!("6000 lines, {blank_per_mille} blank, {edit:?}"),
                    old,
                    new,
                });
            }
        }
        cases
    }

    fn option_variants() -> Vec<(&'static str, DiffOptions)> {
        vec![
            ("default", DiffOptions::default()),
            (
                "ignore_whitespace",
                DiffOptions {
                    ignore_whitespace: true,
                    ..Default::default()
                },
            ),
            (
                "full_context",
                DiffOptions {
                    expand_all_context: true,
                    ..Default::default()
                },
            ),
            (
                "no_context",
                DiffOptions {
                    context_lines: 0,
                    ..Default::default()
                },
            ),
            (
                "expanded_gaps",
                DiffOptions {
                    expanded_gaps: BTreeMap::from([(0, 5), (1, 20)]),
                    ..Default::default()
                },
            ),
        ]
    }

    const CORPUS_PATH: &str = "src/corpus.rs";

    /// One digest over everything stored review state is keyed by, for every case: additions,
    /// deletions, the net diff hash, and each hunk's hash and position under every option.
    fn review_identity_digest(cases: &[Case]) -> String {
        let mut hasher = Sha256::new();
        for case in cases {
            let (additions, deletions, net_hash) =
                compute_diff_stats(CORPUS_PATH, &case.old, &case.new);
            hasher.update(format!(
                "{}|{additions}|{deletions}|{net_hash}|{}",
                case.name,
                compute_net_diff_hash(CORPUS_PATH, &case.old, &case.new)
            ));
            for (variant, opts) in option_variants() {
                let diff = compute_file_diff(CORPUS_PATH, None, &case.old, &case.new, &opts);
                hasher.update(format!(
                    "|{variant}|{}|{}|{}|{}|{}",
                    diff.total_old_lines,
                    diff.total_new_lines,
                    diff.additions,
                    diff.deletions,
                    diff.hidden_after
                ));
                for hunk in &diff.hunks {
                    hasher.update(format!(
                        "|{}|{}|{}",
                        hunk.hunk_hash, hunk.header, hunk.hidden_before
                    ));
                }
            }
            hasher.update(b"\n");
        }
        hex::encode(hasher.finalize())
    }

    #[test]
    fn review_identity_of_the_generated_corpus_is_pinned() {
        // A different value means that hunk hashes, net diff hashes, counts or hunk boundaries
        // (header and hidden lines, which are display only) changed for some input. Changed
        // hashes mark reviewed work in existing databases stale, or keep stale work reviewed,
        // so find the cause before recording a new value. The digest covers this file's line
        // splitting, hunk grouping and hashing, and what `gix-imara-diff` contributes: the
        // alignment the histogram diff picks and where its postprocessing puts each hunk.
        let mut cases = generated_corpus();
        cases.extend(large_corpus());
        assert_eq!(cases.len(), 1776);
        assert_eq!(
            review_identity_digest(&cases),
            "8b7ffebfaee36cc9eb849e56bc88c87309d91e6bd3edebdb4a7c187878357dff"
        );
    }

    /// Real files: sources of this crate and its manifest.
    const REAL_FILES: &[(&str, &str)] = &[
        ("error.rs", include_str!("error.rs")),
        ("watch.rs", include_str!("watch.rs")),
        ("export.rs", include_str!("export.rs")),
        ("classify.rs", include_str!("classify.rs")),
        ("diff.rs", include_str!("diff.rs")),
        ("store.rs", include_str!("store.rs")),
        ("Cargo.toml", include_str!("../Cargo.toml")),
    ];

    /// Each real file against edited copies of itself, against itself with the other kind of
    /// line break, and against the next file (two texts with little in common).
    fn real_file_corpus() -> Vec<Case> {
        let mut rng = Rng(0xF11E);
        let mut cases = Vec::new();
        for (idx, (name, text)) in REAL_FILES.iter().enumerate() {
            // A checkout may have converted the line breaks, so both kinds are built here.
            let lf = text.replace("\r\n", "\n");
            let crlf = lf.replace('\n', "\r\n");
            for edit in EDITS {
                cases.push(Case {
                    name: format!("{name}, {edit:?}"),
                    new: edited(&lf, &mut rng, edit),
                    old: lf.clone(),
                });
            }
            cases.push(Case {
                name: format!("{name}, CRLF, Heavy"),
                new: edited(&crlf, &mut rng, Edit::Heavy),
                old: crlf.clone(),
            });
            cases.push(Case {
                name: format!("{name}, LF -> CRLF"),
                old: lf.clone(),
                new: crlf,
            });
            let (next_name, next) = REAL_FILES[(idx + 1) % REAL_FILES.len()];
            cases.push(Case {
                name: format!("{name} -> {next_name}"),
                old: lf,
                new: next.replace("\r\n", "\n"),
            });
        }
        cases
    }

    #[test]
    fn split_lines_matches_the_previous_implementation() {
        // Every text of up to seven characters over a letter, a space and the two line break
        // characters: all the ways lines can start, end and be empty.
        let alphabet = ['a', ' ', '\n', '\r'];
        let mut texts = vec![String::new()];
        let mut from = 0;
        for _ in 0..7 {
            let until = texts.len();
            for idx in from..until {
                for ch in alphabet {
                    let mut text = texts[idx].clone();
                    text.push(ch);
                    texts.push(text);
                }
            }
            from = until;
        }
        assert_eq!(texts.len(), 21_845);
        for text in &texts {
            assert_eq!(split_lines(text), split_lines_reference(text), "{text:?}");
        }

        // Generated and real texts. Everything a diff function computes, it computes from
        // these lines, so equal lines mean equal hunks and equal hashes.
        let cases: Vec<Case> = generated_corpus()
            .into_iter()
            .chain(real_file_corpus())
            .collect();
        assert_eq!(cases.len(), 1772 + 56);
        let mut lines = 0usize;
        for case in &cases {
            for text in [&case.old, &case.new] {
                let split = split_lines(text);
                assert_eq!(split, split_lines_reference(text), "{}", case.name);
                lines += split.len();
            }
        }
        // The corpus must be real work, not a handful of short texts.
        assert!(lines > 100_000, "only {lines} lines compared");
    }

    #[test]
    fn a_line_is_found_again_in_another_version_of_the_text() {
        let old = "a\nb\nc\nd\ne\nf\n";
        // Two lines come in at the top, `c` is another line, `e` goes.
        let new = "x\ny\na\nb\nC\nd\nf\n";
        let across: Vec<u32> = (1..=6).map(|line| line_across(old, new, line)).collect();
        assert_eq!(across, [3, 4, 5, 6, 7, 7]);
        let back: Vec<u32> = (1..=7).map(|line| line_across(new, old, line)).collect();
        assert_eq!(back, [1, 1, 1, 2, 3, 4, 6]);
        assert_eq!(line_across(old, old, 4), 4);
        // Nothing to go to, a line past the end, and a text whose end was cut off.
        assert_eq!(line_across(old, "", 4), 1);
        assert_eq!(line_across("", old, 1), 1);
        assert_eq!(line_across(old, old, 99), 6);
        assert_eq!(line_across(old, "a\nb\n", 6), 2);
    }
}
