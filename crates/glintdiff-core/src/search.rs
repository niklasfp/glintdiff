//! Bounded, parallel, cancellable repository text search, textual references and in-file find.
//!
//! One scanner powers everything that reads a repository file to find occurrences of
//! something: the repository-wide search, the textual references of `gr`, and the match list of
//! in-file find. Nothing is indexed: a search lists the files of the snapshot it reads (the
//! same listing Repo View's tree shows) and scans them, in parallel on at most
//! [`MAX_SEARCH_THREADS`] threads, until it is done or stopped.
//!
//! The scanner is never run on the UI thread nor on the shared worker thread of
//! `crate::worker`: [`SearchRun`] is a background run of its own, like `GlanceRun` and
//! `ReviewQueueRun`, whose threads end with the search. A frontend polls its events and starts
//! a new run (or drops the old one) when the query changes, so a search never holds up a file
//! load.
//!
//! The labels are the honest ones: [`REFERENCES_LABEL`] says that `gr` matches text, not that
//! it knows the language's semantics.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Instant;

use regex::RegexBuilder;

use crate::ast::{AstLanguage, extract_line_identifiers};
use crate::error::Result;
use crate::git::{DiffTarget, GitRepository, RepoContext, is_binary_bytes};
use crate::store::DiffSide;
use crate::worker::WorkerNotify;

/// The most threads a search reads files on. Bounded like `MAX_STATS_THREADS`: a search of a
/// monorepo must not use every core of the machine.
pub const MAX_SEARCH_THREADS: usize = 8;

/// The most matches one search keeps. Past this the search stops and says it was capped.
pub const MAX_SEARCH_MATCHES: usize = 500;

/// The most matches one file contributes, so one generated file cannot fill the list.
pub const MAX_MATCHES_PER_FILE: usize = 20;

/// The most bytes of a matching line the list carries. A longer line is cut; the match is then
/// marked only when it falls inside what was kept.
pub const MAX_SEARCH_LINE_CHARS: usize = 320;

/// The most matches in-file find keeps in a document.
pub const MAX_IN_FILE_MATCHES: usize = 2_000;

/// The most bytes a user's regular expression may compile to. The pattern is input, so its
/// compiled program is capped instead of trusted.
pub const REGEX_SIZE_LIMIT: usize = 2 * 1024 * 1024;

/// The label both apps show for `gr`. Textual, not semantic: the scanner reads the identifiers
/// of files of the same language family.
pub const REFERENCES_LABEL: &str = "Textual references (same language family, capped)";

/// What a search looks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    /// The pattern is a regular expression rather than literal text.
    pub regex: bool,
    /// The pattern is matched with case.
    pub case_sensitive: bool,
}

/// One repository search as the reviewer typed it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchQuery {
    pub text: String,
    pub options: SearchOptions,
}

impl SearchQuery {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            options: SearchOptions::default(),
        }
    }

    /// Whether nothing would be searched for.
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// The matcher of this query: a literal search, or the compiled regular expression.
    pub fn matcher(&self) -> std::result::Result<LineMatcher, String> {
        if self.text.is_empty() {
            return Ok(LineMatcher::Literal {
                needle: String::new(),
            });
        }
        if self.options.regex {
            return RegexBuilder::new(&self.text)
                .case_insensitive(!self.options.case_sensitive)
                .size_limit(REGEX_SIZE_LIMIT)
                .dfa_size_limit(REGEX_SIZE_LIMIT)
                .build()
                .map(LineMatcher::Regex)
                .map_err(|error| format!("Invalid regular expression: {error}"));
        }
        if self.options.case_sensitive {
            Ok(LineMatcher::Literal {
                needle: self.text.clone(),
            })
        } else {
            // A case-insensitive literal is the escaped pattern, built once: the regex engine
            // matches it without the caller having to fold every line it reads.
            RegexBuilder::new(&regex::escape(&self.text))
                .case_insensitive(true)
                .size_limit(REGEX_SIZE_LIMIT)
                .dfa_size_limit(REGEX_SIZE_LIMIT)
                .build()
                .map(LineMatcher::Regex)
                .map_err(|error| format!("Invalid search: {error}"))
        }
    }

    /// What the query searches for, one short phrase: `needle`, `needle · regex`.
    pub fn describe(&self) -> String {
        let mut text = format!("“{}”", self.text);
        if self.options.regex {
            text.push_str(" · regex");
        }
        if self.options.case_sensitive {
            text.push_str(" · case-sensitive");
        }
        text
    }
}

/// The compiled form of a [`SearchQuery`]: literal text matched with case, or a regular
/// expression that carries its own case setting.
#[derive(Clone, Debug)]
pub enum LineMatcher {
    Literal { needle: String },
    Regex(regex::Regex),
}

impl LineMatcher {
    /// The first match in `line`, as a byte column and a byte length.
    pub fn find(&self, line: &str) -> Option<(usize, usize)> {
        match self {
            Self::Literal { needle } => {
                if needle.is_empty() {
                    return None;
                }
                line.find(needle.as_str())
                    .map(|start| (start, needle.len()))
            }
            Self::Regex(regex) => regex
                .find(line)
                .map(|found| (found.start(), found.end().saturating_sub(found.start()))),
        }
    }

    /// Every match in `line`, in order, as byte columns and lengths. Both arms advance past a
    /// match as the engine does, so `ab` in `abab` is two matches and a zero-length match
    /// (an anchor, say) is found once per position it holds.
    pub fn find_all(&self, line: &str) -> Vec<(usize, usize)> {
        match self {
            Self::Literal { needle } => {
                if needle.is_empty() {
                    return Vec::new();
                }
                line.match_indices(needle.as_str())
                    .map(|(start, _)| (start, needle.len()))
                    .collect()
            }
            Self::Regex(regex) => regex
                .find_iter(line)
                .map(|found| (found.start(), found.end().saturating_sub(found.start())))
                .collect(),
        }
    }
}

/// One match inside already loaded text (in-file find), on a 1-based line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextMatch {
    pub line: u32,
    /// 0-based byte column within the line.
    pub column: usize,
    /// Byte length of the match.
    pub length: usize,
}

/// Every match of a query in one text, in document order: every occurrence on every line, not
/// just the first.
pub fn find_in_text(text: &str, matcher: &LineMatcher) -> (Vec<TextMatch>, bool) {
    let mut matches = Vec::new();
    for (index, line) in text.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        for (column, length) in matcher.find_all(line) {
            matches.push(TextMatch {
                line: (index + 1) as u32,
                column,
                length,
            });
            if matches.len() >= MAX_IN_FILE_MATCHES {
                return (matches, true);
            }
        }
    }
    (matches, false)
}

/// In-file find over the text the main pane shows: the query, its matches in document order and
/// the one the reviewer is on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InFileFind {
    pub query: SearchQuery,
    pub matches: Vec<TextMatch>,
    /// The index of the match the cursor went to, if any.
    pub current: Option<usize>,
    /// The match list stopped at [`MAX_IN_FILE_MATCHES`].
    pub capped: bool,
    /// Why the pattern could not be used.
    pub error: Option<String>,
}

impl InFileFind {
    /// Finds every match of `query` in `text`. An empty query, or one that does not compile,
    /// has no matches and says why. A text over [`crate::MAX_FILE_BYTES`] is not searched, also
    /// when `L` loaded it whole for the pane: find says that.
    pub fn new(text: &str, query: SearchQuery) -> Self {
        let mut find = Self {
            query,
            ..Self::default()
        };
        find.refind(text);
        find
    }

    /// Finds the matches of the query again in `text`, keeping the query. The text is borrowed:
    /// typing a key does not clone the file.
    pub fn refind(&mut self, text: &str) {
        self.matches.clear();
        self.current = None;
        self.capped = false;
        self.error = None;
        if self.query.is_empty() {
            return;
        }
        if text.len() > crate::MAX_FILE_BYTES {
            self.error = Some(format!(
                "This file is over the {} MiB find limit.",
                crate::MAX_FILE_BYTES / (1024 * 1024)
            ));
            return;
        }
        match self.query.matcher() {
            Ok(matcher) => {
                let (matches, capped) = find_in_text(text, &matcher);
                self.current = (!matches.is_empty()).then_some(0);
                self.matches = matches;
                self.capped = capped;
            }
            Err(error) => self.error = Some(error),
        }
    }

    /// The matches on `line`, in column order. The list is in document order, so a rendered
    /// row asks by binary search instead of walking every match.
    pub fn matches_on_line(&self, line: u32) -> &[TextMatch] {
        let start = self.matches.partition_point(|found| found.line < line);
        let end = self.matches.partition_point(|found| found.line <= line);
        &self.matches[start..end]
    }

    /// The match the reviewer is on.
    pub fn current_match(&self) -> Option<TextMatch> {
        self.current
            .and_then(|index| self.matches.get(index))
            .copied()
    }

    /// The next match, wrapping to the first.
    pub fn next_match(&mut self) -> Option<TextMatch> {
        if self.matches.is_empty() {
            return None;
        }
        let next = match self.current {
            Some(index) => (index + 1) % self.matches.len(),
            None => 0,
        };
        self.current = Some(next);
        self.matches.get(next).copied()
    }

    /// The previous match, wrapping to the last.
    pub fn previous_match(&mut self) -> Option<TextMatch> {
        if self.matches.is_empty() {
            return None;
        }
        let previous = match self.current {
            Some(0) | None => self.matches.len() - 1,
            Some(index) => index - 1,
        };
        self.current = Some(previous);
        self.matches.get(previous).copied()
    }

    /// `3 of 12`, `no matches`, or why nothing was searched.
    pub fn count_label(&self) -> String {
        if let Some(error) = &self.error {
            return error.clone();
        }
        if self.query.is_empty() {
            return String::new();
        }
        if self.matches.is_empty() {
            return "no matches".to_string();
        }
        let index = self.current.unwrap_or(0) + 1;
        let mut label = format!("{index} of {}", self.matches.len());
        if self.capped {
            label.push_str(&format!(" (first {MAX_IN_FILE_MATCHES})"));
        }
        label
    }
}

/// One match of a repository-wide search, or one textual reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub path: String,
    /// 1-based line number.
    pub line: u32,
    /// 0-based byte column of the match within the line.
    pub column: usize,
    /// Byte length of the match.
    pub length: usize,
    /// The matching line, cut to [`MAX_SEARCH_LINE_CHARS`].
    pub line_text: String,
    /// The identifier is its declaration, for a textual reference.
    pub is_definition: bool,
}

impl SearchMatch {
    /// `path:line`, the place a result jumps to.
    pub fn place(&self) -> String {
        format!("{}:{}", self.path, self.line)
    }

    /// The match's span inside [`Self::line_text`], when it lies within what was kept. A line
    /// that was cut ends with an ellipsis, which is not the file's text: a match that reaches
    /// into it is clamped to the text before it, and one that starts past it has no span.
    pub fn highlight(&self) -> Option<(usize, usize)> {
        let kept_end = if self.line_text.ends_with('…') {
            self.line_text.len() - '…'.len_utf8()
        } else {
            self.line_text.len()
        };
        if self.column >= kept_end {
            return None;
        }
        Some((self.column, self.length.min(kept_end - self.column)))
    }
}

/// What a search run looks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchRequest {
    /// The typed text, literal or a regular expression.
    Text(SearchQuery),
    /// `gr`: the identifiers named `name`, in files of `language`'s family. Textual, not
    /// semantic: a file of another family is not read.
    References {
        name: String,
        language: Option<AstLanguage>,
    },
}

impl SearchRequest {
    /// The pattern the request searches for, as the UI shows it.
    pub fn pattern(&self) -> &str {
        match self {
            Self::Text(query) => &query.text,
            Self::References { name, .. } => name,
        }
    }

    /// The heading of the list.
    pub fn title(&self) -> &'static str {
        match self {
            Self::Text(_) => "Repository search",
            Self::References { .. } => REFERENCES_LABEL,
        }
    }

    /// Whether the request searches for nothing.
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Text(query) => query.is_empty(),
            Self::References { name, .. } => name.is_empty(),
        }
    }

    /// The compiled matcher of a text request; `None` for a `gr` request, which matches by
    /// name on the AST's identifiers instead. A caller compiles it once and hands it to the
    /// scan, so the pattern is not compiled again for every run.
    pub fn compile(&self) -> std::result::Result<Option<LineMatcher>, String> {
        match self {
            Self::Text(query) => query.matcher().map(Some),
            Self::References { .. } => Ok(None),
        }
    }

    /// The caps of this request: text search reads every file the listing holds and keeps
    /// [`MAX_MATCHES_PER_FILE`] / [`MAX_SEARCH_MATCHES`]; `gr` restores the older bound of
    /// [`crate::nav::MAX_REPO_SCAN_FILES`] files and [`crate::nav::MAX_REFERENCE_MATCHES`]
    /// matches, with no smaller per-file cap.
    pub fn limits(&self) -> ScanLimits {
        match self {
            Self::Text(_) => ScanLimits {
                per_file: MAX_MATCHES_PER_FILE,
                total: MAX_SEARCH_MATCHES,
                max_files: crate::git::MAX_REPO_FILES,
            },
            Self::References { .. } => ScanLimits {
                per_file: crate::nav::MAX_REFERENCE_MATCHES,
                total: crate::nav::MAX_REFERENCE_MATCHES,
                max_files: crate::nav::MAX_REPO_SCAN_FILES,
            },
        }
    }
}

/// What one scan keeps: matches per file, matches in all, and files it reads at most.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanLimits {
    pub per_file: usize,
    pub total: usize,
    pub max_files: usize,
}

/// What a [`SearchRun`] reports while it goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchEvent {
    /// The file listing is there: the search reads `total` files.
    Started { total: usize },
    /// Matches found since the last event, and how many files were read so far.
    Batch {
        matches: Vec<SearchMatch>,
        scanned: usize,
        total: usize,
    },
    /// The search read every file, or stopped at a cap.
    Finished {
        scanned: usize,
        total: usize,
        /// The match cap was reached, so later matches are not in the list.
        capped: bool,
        /// At least one file had more matches than a file may contribute.
        files_cut: bool,
        /// The repository listing itself was cut at `git::MAX_REPO_FILES`.
        listing_capped: bool,
        /// The scan stopped before every listed file was read (the file bound or a cancel).
        limited: bool,
        elapsed_ms: u128,
    },
    /// The query could not be used, or the snapshot could not be listed.
    Failed { message: String },
}

impl SearchEvent {
    /// Whether the run is over.
    pub fn is_finished(&self) -> bool {
        matches!(self, Self::Finished { .. } | Self::Failed { .. })
    }
}

/// How a scan ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanSummary {
    /// Files looked at, in listing order.
    pub scanned: usize,
    /// Files the listing holds.
    pub total: usize,
    /// The match cap was reached: later matches are not in the result.
    pub capped: bool,
    /// A file had more matches than it may contribute, and only its first ones are in the
    /// result. The scan goes on: this does not end it.
    pub files_cut: bool,
    /// The listing was cut at `git::MAX_REPO_FILES` before the scan began.
    pub listing_capped: bool,
    /// The scan stopped before it read every listed file.
    pub limited: bool,
}

/// The search a frontend shows: what it looks for, the matches that arrived, and how far the
/// run got. Both apps hold one of these while the search dialog is open, so the rows, the
/// selection and the status line read the same in each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchView {
    /// The run these events belong to. Events of another run are dropped.
    pub seq: u64,
    pub request: SearchRequest,
    pub results: Vec<SearchMatch>,
    pub selected: usize,
    pub running: bool,
    pub scanned: usize,
    pub total: usize,
    pub capped: bool,
    pub files_cut: bool,
    pub listing_capped: bool,
    pub limited: bool,
    pub elapsed_ms: u128,
    pub error: Option<String>,
}

impl SearchView {
    /// A repository-wide text search, about to run as run `seq`.
    pub fn text(seq: u64, query: SearchQuery) -> Self {
        Self::new(seq, SearchRequest::Text(query))
    }

    /// The textual references of `name`, about to run as run `seq`.
    pub fn references(seq: u64, name: impl Into<String>, language: Option<AstLanguage>) -> Self {
        Self::new(
            seq,
            SearchRequest::References {
                name: name.into(),
                language,
            },
        )
    }

    fn new(seq: u64, request: SearchRequest) -> Self {
        Self {
            seq,
            request,
            results: Vec::new(),
            selected: 0,
            running: true,
            scanned: 0,
            total: 0,
            capped: false,
            files_cut: false,
            listing_capped: false,
            limited: false,
            elapsed_ms: 0,
            error: None,
        }
    }

    /// Whether the search is the typed repository-wide one, whose query can be edited.
    pub fn is_text(&self) -> bool {
        matches!(self.request, SearchRequest::Text(_))
    }

    /// The query a text search runs.
    pub fn query(&self) -> Option<&SearchQuery> {
        match &self.request {
            SearchRequest::Text(query) => Some(query),
            SearchRequest::References { .. } => None,
        }
    }

    /// Replaces the query of a text search. What the old query found is dropped: the rows of a
    /// search that is no longer asked for would be answers to another question.
    pub fn set_query(&mut self, query: SearchQuery) {
        self.request = SearchRequest::Text(query);
        self.clear_results();
    }

    /// Empties the list and stops claiming to be a finished search.
    pub fn clear_results(&mut self) {
        self.results.clear();
        self.selected = 0;
        self.running = false;
        self.scanned = 0;
        self.total = 0;
        self.capped = false;
        self.files_cut = false;
        self.listing_capped = false;
        self.limited = false;
        self.elapsed_ms = 0;
        self.error = None;
    }

    /// Starts the request again as run `seq`: the list starts over.
    pub fn restart(&mut self, seq: u64) {
        self.seq = seq;
        self.clear_results();
        self.running = true;
    }

    /// Takes one event of run `seq`. Returns whether it belonged to this search.
    pub fn apply(&mut self, seq: u64, event: SearchEvent) -> bool {
        if seq != self.seq {
            return false;
        }
        match event {
            SearchEvent::Started { total } => {
                self.total = total;
                self.running = true;
            }
            SearchEvent::Batch {
                matches,
                scanned,
                total,
            } => {
                self.scanned = scanned;
                if total > 0 {
                    self.total = total;
                }
                if !matches.is_empty() {
                    let room = MAX_SEARCH_MATCHES.saturating_sub(self.results.len());
                    if room > 0 {
                        self.results.extend(matches.into_iter().take(room));
                    }
                }
                self.running = true;
            }
            SearchEvent::Finished {
                scanned,
                total,
                capped,
                files_cut,
                listing_capped,
                limited,
                elapsed_ms,
            } => {
                // Files are read in listing order, so this never goes backwards; a guard
                // keeps a late event of the same run from moving it either.
                self.scanned = self.scanned.max(scanned);
                self.total = total;
                self.capped = capped;
                self.files_cut = files_cut;
                self.listing_capped = listing_capped;
                self.limited = limited;
                self.elapsed_ms = elapsed_ms;
                self.running = false;
            }
            SearchEvent::Failed { message } => {
                self.error = Some(message);
                self.running = false;
            }
        }
        true
    }

    /// The match the list's cursor is on.
    pub fn selected_match(&self) -> Option<&SearchMatch> {
        self.results.get(self.selected)
    }

    /// Moves the list's cursor by `delta`, staying inside the list.
    pub fn move_selection(&mut self, delta: isize) {
        if self.results.is_empty() {
            return;
        }
        let last = self.results.len() - 1;
        let next = self.selected as isize + delta;
        self.selected = next.clamp(0, last as isize) as usize;
    }

    /// The heading of the list.
    pub fn heading(&self) -> String {
        match &self.request {
            SearchRequest::Text(query) => {
                format!("{} — {}", self.request.title(), query.describe())
            }
            SearchRequest::References { name, .. } => {
                format!("{REFERENCES_LABEL} — “{name}”")
            }
        }
    }

    /// What the status line says: what is searched, how far it got, and what it found.
    pub fn status_line(&self) -> String {
        if let Some(error) = &self.error {
            return error.clone();
        }
        let matches = self.results.len();
        let noun = |n: usize| {
            if n == 1 {
                "match".to_string()
            } else {
                "matches".to_string()
            }
        };
        if self.running {
            return if self.total > 0 {
                format!(
                    "Searching {} files — {} read · {} {} so far",
                    self.total,
                    self.scanned,
                    matches,
                    noun(matches)
                )
            } else {
                "Listing the repository…".to_string()
            };
        }
        if matches == 0 {
            let mut line = format!("No matches in {} files", self.scanned);
            self.push_caps(&mut line);
            return line;
        }
        let mut line = format!(
            "{} {} in {} files · {} ms",
            matches,
            noun(matches),
            self.scanned,
            self.elapsed_ms
        );
        self.push_caps(&mut line);
        line
    }

    /// The sentences for the caps that shaped the list, if any did.
    fn push_caps(&self, line: &mut String) {
        if self.capped {
            line.push_str(&format!(" · capped at {} matches", self.total_cap()));
        }
        if self.files_cut {
            line.push_str(" · some files had more matches than shown");
        }
        if self.listing_capped {
            line.push_str(&format!(
                " · the repository has more than {} files; the first were searched",
                crate::git::MAX_REPO_FILES
            ));
        }
        if self.limited && self.scanned < self.total {
            line.push_str(&format!(
                " · stopped after {} of {} files",
                self.scanned, self.total
            ));
        }
    }

    /// The number of matches the list stops at.
    fn total_cap(&self) -> usize {
        self.request.limits().total
    }
}

/// Scans the files of `(target, side)` for `request`, on up to [`MAX_SEARCH_THREADS`] threads.
///
/// `on_total` is called once the file listing is there, with how many files it holds. `sink`
/// receives each file's matches as they are found, with how many files have been read so far;
/// it is called from several threads and must be `Sync`. `stop` is checked between files and
/// between lines, so a dropped run ends promptly. A file that is binary, over
/// [`crate::MAX_FILE_BYTES`], or of another language family than a `gr` request is skipped
/// without being read whole.
/// One scan: what it reads, with what compiled pattern, and within which limits.
pub struct ScanRequest<'a> {
    pub repo: &'a GitRepository,
    pub context: &'a RepoContext,
    pub target: &'a DiffTarget,
    pub side: DiffSide,
    pub request: &'a SearchRequest,
    /// The compiled pattern of a text request; `None` for `gr`, which matches identifiers.
    pub matcher: Option<&'a LineMatcher>,
    pub limits: ScanLimits,
    /// A path the scan does not read, for a caller that read it itself (the focused file of
    /// `gr`).
    pub skip_path: Option<&'a str>,
}

/// Scans the files [`GitRepository::list_repo_files_bounded`] lists — the paths Repo View's
/// tree shows, untracked and staged ones included — for `request`.
///
/// Files are read in chunks of at most a few files per thread, and the matches of a chunk are
/// merged in listing order before the next chunk: the result is the same on every run, ordered
/// by path, and a cap keeps the first matches in that order rather than whichever thread
/// finished first. `on_total` is called once the listing is there; `sink` receives a chunk's
/// matches with how many files have been read so far, on this thread. `stop` is checked between
/// files and between lines. A file that is binary, over [`crate::MAX_FILE_BYTES`], of another
/// language family than a `gr` request, or the skipped path is not read.
pub fn scan_snapshot<F>(
    scan: ScanRequest<'_>,
    stop: &AtomicBool,
    on_total: impl FnOnce(usize),
    mut sink: F,
) -> Result<ScanSummary>
where
    F: FnMut(Vec<SearchMatch>, usize),
{
    let listing = scan
        .repo
        .list_repo_files_bounded(scan.context, scan.target)?;
    let listing_capped = listing.truncated;
    let all = listing.paths;
    // A `gr` request reads its own language family only, and the file bound counts those
    // files: a repository whose first thousands of paths are another language must not hide
    // the files the query can match.
    let candidates: Vec<&str> = match scan.request {
        SearchRequest::References {
            language: Some(source),
            ..
        } => all
            .iter()
            .filter(|path| {
                AstLanguage::from_path(path).is_some_and(|entry| source.same_family(entry))
            })
            .map(String::as_str)
            .collect(),
        _ => all.iter().map(String::as_str).collect(),
    };
    let total = candidates.len();
    on_total(total);

    let files: Vec<&str> = candidates
        .into_iter()
        .take(scan.limits.max_files.min(total))
        .collect();
    let threads = search_threads();
    let chunk_size = (threads * 16).max(1);
    let mut scanned = 0usize;
    let mut found = 0usize;
    let mut capped = false;
    let mut files_cut = false;

    for chunk in files.chunks(chunk_size) {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let next = AtomicUsize::new(0);
        let mut results: Vec<(usize, Vec<SearchMatch>, bool)> = thread::scope(|scope| {
            let mut handles = Vec::with_capacity(threads.min(chunk.len()));
            for _ in 0..threads.min(chunk.len()) {
                handles.push(scope.spawn(|| {
                    let mut scanned = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(path) = chunk.get(index).copied() else {
                            break;
                        };
                        scanned.push(scan_file(&scan, stop, path, index));
                    }
                    scanned
                }));
            }
            handles
                .into_iter()
                .filter_map(|handle| handle.join().ok())
                .flatten()
                .collect()
        });
        results.sort_by_key(|(index, _, _)| *index);

        let mut batch = Vec::new();
        for (index, mut matches, file_cut) in results {
            if index == usize::MAX || stop.load(Ordering::Relaxed) {
                continue;
            }
            scanned += 1;
            if file_cut {
                files_cut = true;
            }
            if matches.is_empty() {
                continue;
            }
            let remaining = scan.limits.total.saturating_sub(found);
            if remaining == 0 {
                capped = true;
                break;
            }
            if matches.len() > remaining {
                matches.truncate(remaining);
                capped = true;
            }
            found += matches.len();
            batch.extend(matches);
            if found >= scan.limits.total {
                capped = true;
                break;
            }
        }
        // Every chunk reports, so a frontend sees how far the scan got even while nothing
        // matches.
        sink(batch, scanned);
        if capped {
            break;
        }
    }

    Ok(ScanSummary {
        scanned,
        total,
        capped,
        files_cut,
        listing_capped,
        limited: scanned < total,
    })
}

/// Reads and scans one file of the listing, for the scan's request and limits.
fn scan_file(
    scan: &ScanRequest<'_>,
    stop: &AtomicBool,
    path: &str,
    index: usize,
) -> (usize, Vec<SearchMatch>, bool) {
    if scan.skip_path == Some(path) {
        return (index, Vec::new(), false);
    }
    if let SearchRequest::References {
        language: Some(source),
        ..
    } = scan.request
        && AstLanguage::from_path(path).is_none_or(|entry| !source.same_family(entry))
    {
        return (index, Vec::new(), false);
    }
    let read = scan
        .repo
        .read_snapshot_file(scan.context, scan.target, path, scan.side, false)
        .ok()
        .flatten();
    let Some((_key, bytes, truncated)) = read else {
        return (index, Vec::new(), false);
    };
    if truncated || is_binary_bytes(&bytes) {
        return (index, Vec::new(), false);
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut matches = Vec::new();
    let mut cut = false;
    match scan.request {
        SearchRequest::Text(_) => {
            if let Some(matcher) = scan.matcher {
                collect_text_matches(
                    path,
                    &text,
                    matcher,
                    scan.limits.per_file,
                    stop,
                    &mut matches,
                    &mut cut,
                );
            }
        }
        SearchRequest::References { name, .. } => collect_identifier_matches(
            path,
            &text,
            name,
            scan.limits.per_file,
            stop,
            &mut matches,
            &mut cut,
        ),
    }
    (index, matches, cut)
}

/// A background search: its threads end with the search, and dropping the run stops it.
pub struct SearchRun {
    seq: u64,
    stop: Arc<AtomicBool>,
    /// The run has sent its last event, `Finished` or `Failed`, and its threads have ended.
    finished: Arc<AtomicBool>,
    events: Receiver<SearchEvent>,
    notify: Arc<OnceLock<WorkerNotify>>,
}

impl SearchRun {
    /// Starts a search of `(target, side)` and returns at once. `notify`, when given, is called
    /// on the search thread after each event, so a frontend that sleeps until something happens
    /// wakes up and takes it.
    pub fn start(
        repo: GitRepository,
        context: RepoContext,
        target: DiffTarget,
        side: DiffSide,
        request: SearchRequest,
        seq: u64,
        notify: Option<WorkerNotify>,
    ) -> Self {
        let (tx, events) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let thread_finished = Arc::clone(&finished);
        let slot = Arc::new(OnceLock::new());
        if let Some(notify) = notify {
            let _ = slot.set(notify);
        }
        let thread_stop = Arc::clone(&stop);
        let thread_notify = Arc::clone(&slot);
        let _ = thread::Builder::new()
            .name("glintdiff-search".to_string())
            .spawn(move || {
                let send = |event: SearchEvent| {
                    let over = event.is_finished();
                    if tx.send(event).is_err() {
                        // The receiver is gone; no event follows either way.
                        thread_finished.store(true, Ordering::Release);
                        return false;
                    }
                    // Release pairs with the Acquire in `is_finished`: a poller that sees the
                    // flag sees every event, the last `send` included.
                    if over {
                        thread_finished.store(true, Ordering::Release);
                    }
                    if let Some(notify) = thread_notify.get() {
                        notify();
                    }
                    !over
                };
                let started = Instant::now();
                let finish = |summary: ScanSummary, elapsed_ms: u128| SearchEvent::Finished {
                    scanned: summary.scanned,
                    total: summary.total,
                    capped: summary.capped,
                    files_cut: summary.files_cut,
                    listing_capped: summary.listing_capped,
                    limited: summary.limited,
                    elapsed_ms,
                };
                if request.is_empty() {
                    send(SearchEvent::Finished {
                        scanned: 0,
                        total: 0,
                        capped: false,
                        files_cut: false,
                        listing_capped: false,
                        limited: false,
                        elapsed_ms: 0,
                    });
                    return;
                }
                // The pattern is compiled once, here; the scan does not compile it again.
                let matcher = match request.compile() {
                    Ok(matcher) => matcher,
                    Err(message) => {
                        send(SearchEvent::Failed { message });
                        return;
                    }
                };
                let total_cell = Arc::new(AtomicUsize::new(0));
                let total_for_sink = Arc::clone(&total_cell);
                match scan_snapshot(
                    ScanRequest {
                        repo: &repo,
                        context: &context,
                        target: &target,
                        side,
                        request: &request,
                        matcher: matcher.as_ref(),
                        limits: request.limits(),
                        skip_path: None,
                    },
                    &thread_stop,
                    |total| {
                        total_cell.store(total, Ordering::Relaxed);
                        send(SearchEvent::Started { total });
                    },
                    |matches, scanned| {
                        send(SearchEvent::Batch {
                            matches,
                            scanned,
                            total: total_for_sink.load(Ordering::Relaxed),
                        });
                    },
                ) {
                    Ok(summary) => {
                        send(finish(summary, started.elapsed().as_millis()));
                    }
                    Err(error) => {
                        send(SearchEvent::Failed {
                            message: error.to_string(),
                        });
                    }
                }
            });
        Self {
            seq,
            stop,
            finished,
            events,
            notify: slot,
        }
    }

    /// The sequence number of the run.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Has `notify` called on the search thread after every event from now on.
    pub fn set_notify(&self, notify: WorkerNotify) {
        let _ = self.notify.set(notify);
    }

    /// The events that arrived since the last call.
    pub fn poll(&self) -> Vec<SearchEvent> {
        self.events.try_iter().collect()
    }

    /// Waits for every event that is still to come: for a test or a headless render that shows
    /// the finished search.
    pub fn wait(self) -> Vec<SearchEvent> {
        self.events.iter().collect()
    }

    /// Whether the run has sent its last event, `Finished` or `Failed`, and no event follows.
    /// The events it sent are still there to poll.
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// Asks the search to stop at its next check. It then reports `Finished` with what it
    /// read, so a caller that stops a run it keeps can drain it.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for SearchRun {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn search_threads() -> usize {
    thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .min(MAX_SEARCH_THREADS)
}

fn collect_text_matches(
    path: &str,
    text: &str,
    matcher: &LineMatcher,
    limit: usize,
    stop: &AtomicBool,
    out: &mut Vec<SearchMatch>,
    capped: &mut bool,
) {
    for (index, line) in text.split('\n').enumerate() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let line = line.strip_suffix('\r').unwrap_or(line);
        let Some((column, length)) = matcher.find(line) else {
            continue;
        };
        out.push(SearchMatch {
            path: path.to_string(),
            line: (index + 1) as u32,
            column,
            length,
            line_text: cut_line(line),
            is_definition: false,
        });
        if out.len() >= limit {
            *capped = true;
            return;
        }
    }
}

fn collect_identifier_matches(
    path: &str,
    text: &str,
    name: &str,
    limit: usize,
    stop: &AtomicBool,
    out: &mut Vec<SearchMatch>,
    capped: &mut bool,
) {
    if !text.contains(name) {
        return;
    }
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    for (index, identifiers) in extract_line_identifiers(path, text).iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        for identifier in identifiers {
            if identifier.name != name {
                continue;
            }
            let line = lines.get(index).copied().unwrap_or("");
            out.push(SearchMatch {
                path: path.to_string(),
                line: (index + 1) as u32,
                column: identifier.start_byte,
                length: identifier.end_byte.saturating_sub(identifier.start_byte),
                line_text: cut_line(line),
                is_definition: identifier.is_definition,
            });
            if out.len() >= limit {
                *capped = true;
                return;
            }
        }
    }
}

fn cut_line(line: &str) -> String {
    if line.chars().count() <= MAX_SEARCH_LINE_CHARS {
        return line.to_string();
    }
    let cut: String = line.chars().take(MAX_SEARCH_LINE_CHARS).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use super::*;
    use crate::git::DiffTarget;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args([
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
                "-c",
                "user.name=Tester",
                "-c",
                "user.email=tester@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn repo_with(files: &[(&str, &str)]) -> (tempfile::TempDir, GitRepository, RepoContext) {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-b", "main"]);
        for (path, text) in files {
            let full = dir.path().join(path);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(full, text).unwrap();
        }
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-m", "initial"]);
        let ws = crate::ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree)
            .unwrap();
        let (repo, context) = (ws.git.clone(), ws.context.clone());
        (dir, repo, context)
    }

    fn search(
        repo: &GitRepository,
        context: &RepoContext,
        request: SearchRequest,
    ) -> (Vec<SearchMatch>, ScanSummary) {
        let stop = AtomicBool::new(false);
        let matcher = request.compile().unwrap();
        let mut found = Vec::new();
        let summary = scan_snapshot(
            ScanRequest {
                repo,
                context,
                target: &DiffTarget::BranchAndWorkingTree,
                side: DiffSide::New,
                request: &request,
                matcher: matcher.as_ref(),
                limits: request.limits(),
                skip_path: None,
            },
            &stop,
            |_| {},
            |matches, _| found.extend(matches),
        )
        .unwrap();
        (found, summary)
    }

    #[test]
    fn a_literal_search_finds_case_sensitively_or_not_and_skips_binary_and_ignored_files() {
        let (_dir, repo, context) = repo_with(&[
            ("src/a.rs", "fn alpha() {}\nfn beta() {}\n"),
            ("src/b.rs", "// ALPHA in a comment\n"),
            ("keep.bin", "alpha\u{0}binary"),
        ]);
        std::fs::write(context.workdir.join("ignored.txt"), "alpha").unwrap();
        std::fs::write(context.workdir.join(".gitignore"), "ignored.txt").unwrap();

        // Without `case_sensitive` the query is case-insensitive: both files match.
        let (matches, summary) = search(
            &repo,
            &context,
            SearchRequest::Text(SearchQuery::new("alpha")),
        );
        assert_eq!(matches.len(), 2);
        assert!(matches.iter().all(|found| found.path.starts_with("src/")));
        assert_eq!(matches[0].path, "src/a.rs");
        assert_eq!(matches[0].line, 1);
        assert_eq!(matches[0].column, 3);
        assert_eq!(matches[0].length, 5);
        assert!(!summary.capped);

        let mut options = SearchQuery::new("ALPHA");
        options.options.case_sensitive = true;
        let (matches, _) = search(&repo, &context, SearchRequest::Text(options));
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].path, "src/b.rs");

        let (matches, _) = search(
            &repo,
            &context,
            SearchRequest::Text(SearchQuery::new("ALPHA")),
        );
        assert_eq!(matches.len(), 2);
    }

    #[test]
    fn an_invalid_regular_expression_is_refused_with_a_sentence() {
        let mut query = SearchQuery::new("(");
        query.options.regex = true;
        let error = query.matcher().unwrap_err();
        assert!(error.starts_with("Invalid regular expression"));
    }

    #[test]
    fn a_regular_expression_matches_on_the_line_it_is_written_on() {
        let mut query = SearchQuery::new(r"fn\s+alpha");
        query.options.regex = true;
        let (_dir, repo, context) = repo_with(&[("src/a.rs", "one\nfn alpha() {}\n")]);
        let (matches, _) = search(&repo, &context, SearchRequest::Text(query));
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].line, 2);
        assert_eq!(matches[0].column, 0);
    }

    #[test]
    fn references_are_identifiers_of_the_same_language_family_only() {
        let (_dir, repo, context) = repo_with(&[
            ("src/a.rs", "fn alpha() {}\nfn beta() { alpha(); }\n"),
            ("src/b.rs", "alpha();\n"),
            ("notes.md", "alpha\n"),
            ("web/a.ts", "alpha();\n"),
        ]);
        let (matches, _) = search(
            &repo,
            &context,
            SearchRequest::References {
                name: "alpha".to_string(),
                language: Some(AstLanguage::Rust),
            },
        );
        assert!(matches.iter().all(|m| m.path.ends_with(".rs")));
        assert_eq!(matches.len(), 3);
        assert!(
            matches
                .iter()
                .any(|m| m.is_definition && m.path == "src/a.rs")
        );
        assert!(
            matches
                .iter()
                .any(|m| !m.is_definition && m.path == "src/a.rs")
        );
    }

    #[test]
    fn the_caps_are_kept_and_said() {
        // 30 files, each with more matches than a file may contribute: the per-file caps
        // alone exceed the total cap.
        let files: Vec<(String, String)> = (0..30)
            .map(|index| {
                (
                    format!("src/file{index:02}.txt"),
                    (0..(MAX_MATCHES_PER_FILE + 5))
                        .map(|_| "needle\n")
                        .collect(),
                )
            })
            .collect();
        let borrowed: Vec<(&str, &str)> = files
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect();
        let (_dir, repo, context) = repo_with(&borrowed);
        let (matches, summary) = search(
            &repo,
            &context,
            SearchRequest::Text(SearchQuery::new("needle")),
        );
        // The total cap ends the scan; the per-file cap only cuts that file and is said
        // apart from it.
        assert!(summary.capped);
        assert!(summary.files_cut);
        assert_eq!(matches.len(), MAX_SEARCH_MATCHES);
        assert_eq!(
            matches
                .iter()
                .filter(|m| m.path == "src/file00.txt")
                .count(),
            MAX_MATCHES_PER_FILE
        );
    }

    #[test]
    fn a_file_at_its_per_file_cap_does_not_end_the_scan() {
        let (_dir, repo, context) = repo_with(&[
            (
                "src/a.txt",
                &(0..(MAX_MATCHES_PER_FILE + 5))
                    .map(|_| "needle\n")
                    .collect::<String>(),
            ),
            ("src/b.txt", "needle\n"),
        ]);
        let (matches, summary) = search(
            &repo,
            &context,
            SearchRequest::Text(SearchQuery::new("needle")),
        );
        assert!(summary.files_cut, "a.txt was cut at its per-file cap");
        assert!(!summary.capped, "the scan went on to b.txt");
        assert_eq!(matches.len(), MAX_MATCHES_PER_FILE + 1);
        assert!(matches.iter().any(|m| m.path == "src/b.txt"));
    }

    #[test]
    fn a_capped_search_returns_the_same_first_matches_on_every_run() {
        let files: Vec<(String, String)> = (0..40)
            .map(|index| {
                (
                    format!("src/file{index:02}.txt"),
                    (0..(MAX_MATCHES_PER_FILE + 2))
                        .map(|_| "needle\n")
                        .collect(),
                )
            })
            .collect();
        let borrowed: Vec<(&str, &str)> = files
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect();
        let (_dir, repo, context) = repo_with(&borrowed);
        let request = SearchRequest::Text(SearchQuery::new("needle"));
        let (first, summary) = search(&repo, &context, request.clone());
        assert!(summary.capped);
        assert_eq!(first.len(), MAX_SEARCH_MATCHES);
        for _ in 0..4 {
            let (again, _) = search(&repo, &context, request.clone());
            assert_eq!(again, first, "a capped search is the same every run");
        }
    }

    #[test]
    fn in_file_find_answers_a_line_by_binary_search() {
        let find = InFileFind::new("alpha\nbeta\nalpha alpha\ngamma", SearchQuery::new("alpha"));
        assert_eq!(find.matches_on_line(1).len(), 1);
        assert!(find.matches_on_line(2).is_empty());
        assert_eq!(find.matches_on_line(3).len(), 2);
        assert!(find.matches_on_line(9).is_empty());
    }

    #[test]
    fn a_reference_scan_bounds_the_files_of_its_family_only() {
        let (_dir, repo, context) = repo_with(&[
            ("aaa.ts", "alpha(1);\n"),
            ("aab.ts", "alpha(1);\n"),
            ("zzz.rs", "fn alpha() {}\n"),
        ]);
        let request = SearchRequest::References {
            name: "alpha".to_string(),
            language: Some(AstLanguage::Rust),
        };
        let stop = AtomicBool::new(false);
        let mut found = Vec::new();
        let summary = scan_snapshot(
            ScanRequest {
                repo: &repo,
                context: &context,
                target: &DiffTarget::BranchAndWorkingTree,
                side: DiffSide::New,
                request: &request,
                matcher: None,
                limits: ScanLimits {
                    per_file: 20,
                    total: 100,
                    max_files: 1,
                },
                skip_path: None,
            },
            &stop,
            |_| {},
            |matches, _| found.extend(matches),
        )
        .unwrap();
        assert_eq!(summary.total, 1, "only the Rust file is a candidate");
        assert!(
            found.iter().any(|found| found.path == "zzz.rs"),
            "the family filter comes before the file bound: {found:?}"
        );
    }

    #[test]
    fn in_file_find_finds_every_occurrence_on_a_line() {
        let abab = InFileFind::new("abab", SearchQuery::new("ab"));
        assert_eq!(
            abab.matches
                .iter()
                .map(|found| found.column)
                .collect::<Vec<_>>(),
            [0, 2]
        );

        let zeros = InFileFind::new("1000", SearchQuery::new("0"));
        assert_eq!(zeros.matches.len(), 3);
        assert_eq!(
            zeros
                .matches
                .iter()
                .map(|found| found.column)
                .collect::<Vec<_>>(),
            [1, 2, 3]
        );

        // `^` anchors to the text itself, not to every slice of it.
        let mut query = SearchQuery::new("^a");
        query.options.regex = true;
        let anchors = InFileFind::new("a a a", query);
        assert_eq!(anchors.matches.len(), 1);
        assert_eq!(anchors.matches[0].column, 0);
    }

    #[test]
    fn a_highlight_that_reaches_into_the_cut_ellipsis_stops_at_the_text() {
        let mut line = "x".repeat(MAX_SEARCH_LINE_CHARS - 5);
        line.push_str("needle");
        let found = SearchMatch {
            path: "src/long.txt".into(),
            line: 1,
            column: MAX_SEARCH_LINE_CHARS - 5,
            length: 6,
            line_text: cut_line(&line),
            is_definition: false,
        };
        assert!(found.line_text.ends_with('…'));
        assert_eq!(found.highlight(), Some((MAX_SEARCH_LINE_CHARS - 5, 5)));
    }

    #[test]
    fn an_oversized_line_is_cut_and_a_match_past_the_cut_is_not_marked() {
        let long = format!("{}needle", "x".repeat(MAX_SEARCH_LINE_CHARS + 50));
        let (_dir, repo, context) = repo_with(&[("src/long.txt", &format!("{long}\n"))]);
        let (matches, _) = search(
            &repo,
            &context,
            SearchRequest::Text(SearchQuery::new("needle")),
        );
        assert_eq!(matches.len(), 1);
        assert!(matches[0].line_text.ends_with('…'));
        assert_eq!(matches[0].highlight(), None);
    }

    #[test]
    fn a_stopped_scan_returns_quickly_and_ignores_what_it_did_not_read() {
        let (_dir, repo, context) = repo_with(&[("src/a.txt", "needle\nneedle\n")]);
        let stop = AtomicBool::new(true);
        let request = SearchRequest::Text(SearchQuery::new("needle"));
        let matcher = request.compile().unwrap();
        let summary = scan_snapshot(
            ScanRequest {
                repo: &repo,
                context: &context,
                target: &DiffTarget::BranchAndWorkingTree,
                side: DiffSide::New,
                request: &request,
                matcher: matcher.as_ref(),
                limits: request.limits(),
                skip_path: None,
            },
            &stop,
            |_| {},
            |_, _| {},
        )
        .unwrap();
        assert_eq!(summary.scanned, 0);
    }

    #[test]
    fn in_file_find_walks_its_matches_and_wraps() {
        let text = "one needle\nneedle two\nneedle needle\n";
        let mut find = InFileFind::new(text, SearchQuery::new("needle"));
        assert_eq!(find.matches.len(), 4);
        assert_eq!(find.count_label(), "1 of 4");
        assert_eq!(find.next_match().unwrap().line, 2);
        assert_eq!(find.next_match().unwrap().line, 3);
        assert_eq!(find.next_match().unwrap().line, 3);
        assert_eq!(find.next_match().unwrap().line, 1);
        assert_eq!(find.previous_match().unwrap().line, 3);
        assert_eq!(find.previous_match().unwrap().line, 3);
        assert_eq!(find.previous_match().unwrap().line, 2);
    }

    #[test]
    fn in_file_find_says_why_it_found_nothing() {
        let mut query = SearchQuery::new("[");
        query.options.regex = true;
        let find = InFileFind::new("text", query);
        assert!(find.error.is_some());
        assert!(find.count_label().starts_with("Invalid regular expression"));

        let find = InFileFind::new("text", SearchQuery::new("missing"));
        assert_eq!(find.count_label(), "no matches");
    }

    #[test]
    fn a_search_view_says_what_it_searched_and_drops_an_older_runs_events() {
        let mut view = SearchView::text(2, SearchQuery::new("needle"));
        assert!(!view.apply(1, SearchEvent::Started { total: 10 }));
        assert!(view.apply(2, SearchEvent::Started { total: 10 }));
        assert_eq!(
            view.status_line(),
            "Searching 10 files — 0 read · 0 matches so far"
        );
        let found = SearchMatch {
            path: "a.rs".into(),
            line: 3,
            column: 4,
            length: 6,
            line_text: "let needle = 1;".into(),
            is_definition: false,
        };
        assert!(view.apply(
            2,
            SearchEvent::Batch {
                matches: vec![found],
                scanned: 4,
                total: 10,
            }
        ));
        assert_eq!(
            view.status_line(),
            "Searching 10 files — 4 read · 1 match so far"
        );
        assert_eq!(view.selected_match().unwrap().path, "a.rs");
        view.move_selection(5);
        assert_eq!(view.selected, 0, "the cursor stays inside the list");
        assert!(view.apply(
            2,
            SearchEvent::Finished {
                scanned: 10,
                total: 10,
                capped: true,
                files_cut: true,
                listing_capped: false,
                limited: false,
                elapsed_ms: 3,
            }
        ));
        assert!(!view.running);
        let status = view.status_line();
        assert!(status.starts_with("1 match in 10 files · 3 ms"));
        assert!(status.contains("capped"), "{status}");
    }

    #[test]
    fn a_reference_list_is_labelled_as_textual() {
        let view = SearchView::references(1, "alpha", None);
        assert!(!view.is_text());
        assert!(view.heading().contains(REFERENCES_LABEL));
        assert!(view.heading().contains("alpha"), "{}", view.heading());
        assert_eq!(view.request.pattern(), "alpha");
    }

    #[test]
    fn a_run_streams_matches_and_finishes_last() {
        let (_dir, repo, context) =
            repo_with(&[("src/a.txt", "needle\n"), ("src/b.txt", "needle\n")]);
        let run = SearchRun::start(
            repo,
            context,
            DiffTarget::BranchAndWorkingTree,
            DiffSide::New,
            SearchRequest::Text(SearchQuery::new("needle")),
            7,
            None,
        );
        assert_eq!(run.seq(), 7);
        let events = run.wait();
        assert!(
            matches!(events.first(), Some(SearchEvent::Started { total: 2 })),
            "the listing size comes before any match: {events:?}"
        );
        assert!(events.last().unwrap().is_finished());
        let found: Vec<SearchMatch> = events
            .iter()
            .flat_map(|event| match event {
                SearchEvent::Batch { matches, .. } => matches.clone(),
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(found.len(), 2);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, SearchEvent::Finished { .. }))
        );
    }
}
