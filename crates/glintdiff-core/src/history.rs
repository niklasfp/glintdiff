//! Repo View's history: the commit log, one commit in full, the history of one file, and the
//! dossier of a file, all read live from the object database with `gix`.
//!
//! Nothing here indexes, caches or watches anything: a page is walked when it is asked for,
//! within the bounds below, and the walk ends with the call. The module is strictly
//! read-only, reads no network and starts no process.
//!
//! One place decides what a commit subject names (a pull request, an issue) for both
//! frontends and both views: [`LinkResolver::merge_request_reference`] and the
//! [`LinkResolver`] the caller hands in.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::Arc;

use gix::bstr::ByteSlice;
use serde::{Deserialize, Serialize};

use crate::ReviewWorkspace;
use crate::ast::AstLanguage;
use crate::classify::{GitAttributes, TriageBucket, classify_change, classify_path};
use crate::error::{CoreError, Result};
use crate::git::{DiffTarget, FileChangeKind, FileChangeStat, GitRepository, RepoContext};
use crate::references::{LinkResolver, Reference};

/// Commits one page of the commit log holds.
pub const COMMIT_PAGE_SIZE: usize = 200;
/// Commits one page of a file's history holds.
pub const FILE_HISTORY_PAGE_SIZE: usize = 50;
/// How far a commit log walk reads before it stops and says the log is cut.
pub const MAX_LOG_SCAN: usize = 5_000;
/// The base of a press's file-history budget: how far one page reads before it hands over.
/// A page reads [`FILE_HISTORY_SCAN_BUDGET`], a few times this, so a file touched long ago
/// is reached without many presses.
pub const MAX_HISTORY_SCAN: usize = 2_000;
/// Files one commit's detail lists. A commit that changes more is shown up to this count.
pub const MAX_COMMIT_FILES: usize = 2_000;
/// Trailers one commit message is read for.
pub const MAX_TRAILERS: usize = 32;
/// Bytes kept of one trailer's value.
pub const MAX_TRAILER_VALUE_BYTES: usize = 512;
/// Bytes kept of a commit message in a detail.
pub const MAX_COMMIT_MESSAGE_BYTES: usize = 64 * 1024;
/// Bytes kept of a commit subject.
pub const MAX_SUBJECT_BYTES: usize = 512;
/// Commits a file dossier lists.
pub const MAX_DOSSIER_COMMITS: usize = 5;
/// Contributors a file dossier lists.
pub const MAX_DOSSIER_CONTRIBUTORS: usize = 5;
/// Refs read for the decorations of one page.
pub const MAX_REFS: usize = 5_000;
/// Decorations one commit row shows.
pub const MAX_DECORATIONS: usize = 4;
/// Commits a resumed walk keeps queued; more than this and the next page re-walks from the
/// start instead (the frontier would grow without bound on a repository with many tips).
pub const MAX_FRONTIER: usize = 64;
/// Commits one file-history press reads before it stops and says the history continues.
/// A few times [`MAX_HISTORY_SCAN`], so that a file touched long ago is reached in one press.
pub const FILE_HISTORY_SCAN_BUDGET: usize = 4 * MAX_HISTORY_SCAN;
/// Bytes the walk's object cache may hold: a commit is read once for its time and once when
/// it is visited, and a page visits many.
const HISTORY_OBJECT_CACHE_BYTES: usize = 4 * 1024 * 1024;

/// Which list Repo View's navigator shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HistorySubView {
    #[default]
    Files,
    Commits,
    /// The repository's worktrees, local and remote branches, and tags.
    Branches,
}

impl HistorySubView {
    pub fn label(self) -> &'static str {
        match self {
            Self::Files => "Files",
            Self::Commits => "Commits",
            Self::Branches => "Branches",
        }
    }

    /// The next sub-view `H` (or `gc`) goes to: `Files`, then `Commits`, then `Branches`.
    pub fn toggled(self) -> Self {
        match self {
            Self::Files => Self::Commits,
            Self::Commits => Self::Branches,
            Self::Branches => Self::Files,
        }
    }
}

/// Which commits a log lists.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "scope", content = "ref", rename_all = "snake_case")]
pub enum CommitScope {
    /// The review's head (`HEAD`, or the head of a pull request review).
    #[default]
    Head,
    /// Every local and remote branch.
    AllBranches,
    /// One branch, tag or other revision, as it was resolved when the scope was chosen.
    Ref(String),
    /// The commits `head` has and `base` does not: what a branch or a pull request adds.
    Added { head: String, base: String },
    /// The commits `head` shares with `base`, from their merge bases on: what it builds on.
    Shared { head: String, base: String },
}

impl CommitScope {
    /// What the scope is called in the filter bar. A ref is shown without its namespace;
    /// the walk resolves the full name.
    pub fn label(&self) -> String {
        match self {
            Self::Head => "HEAD".to_string(),
            Self::AllBranches => "All branches".to_string(),
            Self::Ref(name) | Self::Added { head: name, .. } | Self::Shared { head: name, .. } => {
                name.strip_prefix("refs/heads/")
                    .or_else(|| name.strip_prefix("refs/remotes/"))
                    .or_else(|| name.strip_prefix("refs/tags/"))
                    .unwrap_or(name)
                    .to_string()
            }
        }
    }

    /// The scope `a` goes to next: the review's head and every branch. A single ref is set
    /// by the Branches view, from a ref's full name, and is left alone here.
    pub fn cycled(&self) -> Self {
        match self {
            Self::AllBranches => Self::Head,
            _ => Self::AllBranches,
        }
    }
}

/// Where the next page of a walk begins.
///
/// A walk is saved, not re-read: [`frontier`](Self::frontier) holds the commits that were
/// still queued when the page ended, so the next page continues the same
/// newest-first walk without reading the history again. When the frontier is empty (it grew
/// past [`MAX_FRONTIER`], or a tip no longer resolves), the page re-walks from the start and
/// [`skip`](Self::skip) says how many rows were already shown. The cursor is read-only data:
/// both fields of a page are filled by the walk, never stored anywhere.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HistoryCursor {
    /// Rows already shown: the re-walk skips them, and every page counts them on.
    pub skip: usize,
    /// Commits the walk has read so far: a log stops at [`MAX_LOG_SCAN`], and a re-walk
    /// reads this deep before it hands the page its budget.
    #[serde(default)]
    pub depth: usize,
    /// The commits still queued when the page ended, in the order they would be visited.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frontier: Vec<String>,
    /// The path a file's history had reached, after the renames already applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracked: Option<String>,
    /// The tips the walk started from, so a resumed page knows it is the same walk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
}

/// What the commit log shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitLogQuery {
    pub scope: CommitScope,
    /// A substring of the subject, the message body, the author's name or their email,
    /// matched without regard to case. Empty: every commit.
    pub text: String,
    /// Leave merge commits out.
    pub hide_merges: bool,
    /// Where this page begins; `None` for the first.
    pub cursor: Option<HistoryCursor>,
}

impl CommitLogQuery {
    /// The query of a first page.
    pub fn first(scope: CommitScope) -> Self {
        Self {
            scope,
            ..Self::default()
        }
    }

    /// Whether `text` narrows the query at all.
    pub fn filters_text(&self) -> bool {
        !self.text.trim().is_empty()
    }

    /// Whether two queries select the same rows: the same scope, the same text, the same
    /// merge rule. The page cursor is not part of it.
    pub fn same_filters(&self, other: &Self) -> bool {
        self.scope == other.scope
            && self.text.trim() == other.text.trim()
            && self.hide_merges == other.hide_merges
    }
}

/// What kind of ref a decoration is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefKind {
    /// The branch `HEAD` is on.
    Head,
    LocalBranch,
    RemoteBranch,
    Tag,
}

impl RefKind {
    /// The word the decoration tooltip shows.
    pub fn label(self) -> &'static str {
        match self {
            Self::Head => "HEAD",
            Self::LocalBranch => "branch",
            Self::RemoteBranch => "remote branch",
            Self::Tag => "tag",
        }
    }

    fn rank(self) -> u8 {
        match self {
            Self::Head => 0,
            Self::LocalBranch => 1,
            Self::RemoteBranch => 2,
            Self::Tag => 3,
        }
    }
}

/// A branch, tag or `HEAD` that points at a commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefDecoration {
    /// The ref's name without its namespace: `main`, `origin/main`, `v1.0.0`.
    pub name: String,
    pub kind: RefKind,
}

/// One commit of the log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitLogEntry {
    pub oid: String,
    pub short_oid: String,
    pub author_name: String,
    pub author_email: String,
    /// Seconds since the Unix epoch, from the author line.
    pub authored_at: i64,
    pub subject: String,
    /// The parents' full ids, nearest first.
    pub parents: Vec<String>,
    pub refs: Vec<RefDecoration>,
    /// The pull or merge request the subject names, if it names one.
    pub pull_request: Option<Reference>,
}

impl CommitLogEntry {
    /// Whether this is a merge commit.
    pub fn is_merge(&self) -> bool {
        self.parents.len() > 1
    }
}

/// One page of the commit log.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitLogPage {
    pub entries: Vec<CommitLogEntry>,
    /// Where the next page begins; `None` at the end of the log, or when the walk was cut.
    pub next: Option<HistoryCursor>,
    /// The walk stopped at [`MAX_LOG_SCAN`] before it reached the end.
    pub truncated: bool,
}

/// A page of the commit log, for the navigator's `Commits` view: the query, the rows shown
/// so far, and where the next page begins.
#[derive(Clone, Debug)]
pub struct CommitLog {
    pub query: CommitLogQuery,
    pub entries: Vec<CommitLogEntry>,
    pub next: Option<HistoryCursor>,
    /// The walk stopped at [`MAX_LOG_SCAN`].
    pub truncated: bool,
    /// A page is on its way.
    pub loading: bool,
}

impl Default for CommitLog {
    fn default() -> Self {
        Self::new(CommitScope::Head)
    }
}

impl CommitLog {
    /// An empty log of `scope`.
    pub fn new(scope: CommitScope) -> Self {
        Self {
            query: CommitLogQuery::first(scope),
            entries: Vec::new(),
            next: None,
            truncated: false,
            loading: false,
        }
    }

    /// The first page of the query as it is now.
    pub fn request(&self) -> CommitLogQuery {
        CommitLogQuery {
            cursor: None,
            ..self.query.clone()
        }
    }

    /// The next page, when there is one and nothing is on its way.
    pub fn more(&self) -> Option<CommitLogQuery> {
        if self.loading {
            return None;
        }
        self.next.clone().map(|cursor| CommitLogQuery {
            cursor: Some(cursor),
            ..self.query.clone()
        })
    }

    /// Replaces the rows with the first page of a query.
    pub fn replace(&mut self, page: CommitLogPage) {
        self.entries = page.entries;
        self.next = page.next;
        self.truncated = page.truncated;
        self.loading = false;
    }

    /// Adds the next page below the rows shown. A row already listed (a clock-skewed walk
    /// can hand one over again) is dropped, so no commit is shown twice.
    pub fn append(&mut self, page: CommitLogPage) {
        let known: HashSet<String> = self.entries.iter().map(|entry| entry.oid.clone()).collect();
        self.entries.extend(
            page.entries
                .into_iter()
                .filter(|entry| !known.contains(&entry.oid)),
        );
        self.next = page.next;
        self.truncated |= page.truncated;
        self.loading = false;
    }

    pub fn can_load_more(&self) -> bool {
        self.next.is_some()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&CommitLogEntry> {
        self.entries.get(index)
    }
}

/// A file's history, one page at a time.
#[derive(Clone, Debug)]
pub struct FileHistory {
    pub path: String,
    pub entries: Vec<FileHistoryEntry>,
    pub next: Option<HistoryCursor>,
    pub truncated: bool,
    pub loading: bool,
}

impl FileHistory {
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            entries: Vec::new(),
            next: None,
            truncated: false,
            loading: false,
        }
    }

    pub fn more(&self) -> Option<HistoryCursor> {
        self.next.clone()
    }

    pub fn replace(&mut self, page: FileHistoryPage) {
        self.path = page.path;
        self.entries = page.entries;
        self.next = page.next;
        self.truncated = page.truncated;
        self.loading = false;
    }

    pub fn append(&mut self, page: FileHistoryPage) {
        let known: HashSet<String> = self.entries.iter().map(|entry| entry.oid.clone()).collect();
        self.entries.extend(
            page.entries
                .into_iter()
                .filter(|entry| !known.contains(&entry.oid)),
        );
        self.next = page.next;
        self.truncated |= page.truncated;
        self.loading = false;
    }

    pub fn can_load_more(&self) -> bool {
        self.next.is_some()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&FileHistoryEntry> {
        self.entries.get(index)
    }
}

/// The heading of the contributors in [`dossier_rows`].
pub const CONTRIBUTORS_HEADING: &str = "Contributors";

/// The rows a file's dossier adds to the `File Info` tab, below the rows the source file
/// itself gives (`workspace_view::file_info_rows`). The commit rows open their commit.
pub fn dossier_rows(dossier: &FileDossier) -> Vec<crate::workspace_view::FileInfoRow> {
    use crate::workspace_view::FileInfoRow;
    let mut rows = vec![
        FileInfoRow::new(
            "Language",
            dossier
                .language
                .clone()
                .unwrap_or_else(|| "unknown".to_string()),
        ),
        FileInfoRow::new("Triage", dossier.bucket.label().to_string()),
        FileInfoRow::file_history("open"),
    ];
    let blame_row =
        FileInfoRow::blame("Blame", "Show who last changed each line of the source (B)");
    if dossier.commits.is_empty() {
        rows.push(FileInfoRow::new(
            "History",
            if dossier.commits_truncated {
                "the history walk was cut before a commit touched this file"
            } else {
                "no commits touch this file"
            },
        ));
    } else {
        rows.push(FileInfoRow::heading("Recent commits"));
        for entry in &dossier.commits {
            rows.push(FileInfoRow::commit(
                "Commit",
                format!("{} {}", entry.short_oid, entry.subject),
                entry.oid.clone(),
            ));
        }
        if dossier.commits_truncated {
            rows.push(FileInfoRow::new("History", "the newest commits are shown"));
        }
        rows.push(FileInfoRow::heading(CONTRIBUTORS_HEADING));
        for contributor in &dossier.contributors {
            rows.push(FileInfoRow::new(
                "Author",
                format!(
                    "{} · {} {}",
                    contributor.name,
                    contributor.commits,
                    if contributor.commits == 1 {
                        "commit"
                    } else {
                        "commits"
                    }
                ),
            ));
        }
    }
    rows.push(blame_row);
    rows
}

/// A trailer at the end of a commit message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trailer {
    /// The token as written, without its colon: `Co-authored-by`, `Fixes`.
    pub token: String,
    /// The value with continuation lines joined by a space.
    pub value: String,
}

impl Trailer {
    /// Whether the trailer is one Git writes for a person, whose value is `Name <email>`.
    pub fn is_person(&self) -> bool {
        self.token.eq_ignore_ascii_case("Co-authored-by")
    }
}

/// One commit in full.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitDetail {
    pub oid: String,
    pub short_oid: String,
    pub subject: String,
    /// The whole message, cut at [`MAX_COMMIT_MESSAGE_BYTES`] on a word boundary.
    pub message: String,
    pub author_name: String,
    pub author_email: String,
    pub authored_at: i64,
    /// The parents' full ids, nearest first.
    pub parents: Vec<String>,
    pub refs: Vec<RefDecoration>,
    /// The pull or merge request the subject names, if it names one.
    pub pull_request: Option<Reference>,
    /// The trailers of the message, in the order they are written.
    pub trailers: Vec<Trailer>,
    /// The files the commit changes against its first parent.
    pub files: Vec<FileChangeStat>,
    /// The triage group of each of [`Self::files`].
    pub groups: Vec<TriageBucket>,
    /// The commit changes more files than [`MAX_COMMIT_FILES`].
    pub files_truncated: bool,
}

impl CommitDetail {
    /// Whether this is a merge commit.
    pub fn is_merge(&self) -> bool {
        self.parents.len() > 1
    }
}

/// One commit that touches a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHistoryEntry {
    pub oid: String,
    pub short_oid: String,
    pub author_name: String,
    pub author_email: String,
    pub authored_at: i64,
    pub subject: String,
    /// What happened to the path in this commit, as the row of its change says it.
    pub kind: FileChangeKind,
    /// The path as it is at this commit, and at its parent when it was renamed.
    pub path: String,
    pub old_path: Option<String>,
    /// The pull or merge request the subject names, if it names one.
    pub pull_request: Option<Reference>,
}

/// One page of a file's history.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHistoryPage {
    pub path: String,
    pub entries: Vec<FileHistoryEntry>,
    /// Where the next page begins; `None` at the beginning of the file.
    pub next: Option<HistoryCursor>,
    /// The press spent its commit budget ([`FILE_HISTORY_SCAN_BUDGET`]) before it reached
    /// the root commit: the history shown so far is not all of it.
    pub truncated: bool,
}

/// One person a file dossier names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contributor {
    pub name: String,
    pub email: String,
    /// How many of the dossier's commits they authored or co-authored.
    pub commits: usize,
}

/// What a file is, read on demand for the `File Info` tab.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDossier {
    pub path: String,
    /// The language as a reader knows it, when the path names one.
    pub language: Option<String>,
    /// Lines of the file as it is in the review, when it is text that was read whole.
    pub lines: Option<usize>,
    pub bytes: u64,
    pub binary: bool,
    /// The file is over the read cap, so its lines are not counted.
    pub truncated: bool,
    pub bucket: TriageBucket,
    /// The commits that touched the file, newest first.
    pub commits: Vec<FileHistoryEntry>,
    pub commits_truncated: bool,
    pub contributors: Vec<Contributor>,
}

/// Parses the trailers at the end of a commit message: the last block of `Token: value`
/// lines, with lines that begin with whitespace continuing the value above them.
///
/// A block is read only when every line of it is a trailer or its continuation, so a
/// message that ends in prose has none. Nothing is resolved: a trailer is the text it is
/// written as.
pub fn parse_trailers(message: &str) -> Vec<Trailer> {
    let lines: Vec<&str> = message.lines().collect();
    let mut end = lines.len();
    while end > 0 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    if end == 0 {
        return Vec::new();
    }
    // The trailer block is the last paragraph. A trailer may be continued on a line that
    // starts with whitespace, which does not begin a paragraph of its own.
    let mut start = end;
    while start > 0 {
        let line = lines[start - 1];
        if line.trim().is_empty() {
            break;
        }
        if trailer_token(line).is_none() && !continues_trailer(line) {
            return Vec::new();
        }
        start -= 1;
    }
    // A trailer block follows a blank line: the first paragraph is the subject and prose.
    if start == 0 {
        return Vec::new();
    }
    let mut trailers: Vec<Trailer> = Vec::new();
    for line in &lines[start..end] {
        if let Some((token, value)) = trailer_token(line) {
            trailers.push(Trailer {
                token: token.to_string(),
                value: clip_bytes(value.trim(), MAX_TRAILER_VALUE_BYTES),
            });
        } else if let Some(last) = trailers.last_mut() {
            let text = line.trim();
            if !text.is_empty() {
                if !last.value.is_empty() {
                    last.value.push(' ');
                }
                last.value.push_str(text);
                last.value = clip_bytes(&last.value, MAX_TRAILER_VALUE_BYTES);
            }
        }
        if trailers.len() >= MAX_TRAILERS {
            break;
        }
    }
    trailers
}

/// The lines of a commit message below its subject, without the block [`parse_trailers`] reads
/// and without blank lines around them.
pub fn message_body(message: &str) -> Vec<&str> {
    let blank = |line: &&str| line.trim().is_empty();
    let mut lines: Vec<&str> = message
        .trim_end()
        .lines()
        .skip_while(blank)
        .skip(1)
        .collect();
    if !parse_trailers(message).is_empty() {
        // The trailers are the last paragraph.
        let start = lines.iter().rposition(|line| line.trim().is_empty());
        let start = start.unwrap_or(0);
        lines.truncate(start);
    }
    while lines.last().is_some_and(blank) {
        lines.pop();
    }
    lines.into_iter().skip_while(blank).collect()
}

/// `Token: value` when `line` is a trailer line: a token of ASCII letters, digits and hyphens,
/// which starts with a letter or a digit.
fn trailer_token(line: &str) -> Option<(&str, &str)> {
    let (token, value) = line.split_once(':')?;
    let mut chars = token.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphanumeric() {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    // `Note: this` in prose is not a trailer; Git requires a trailer block whose tokens
    // carry a value, which the caller checks by the whole block. A bare URL is prose too:
    // its `https:` would otherwise read as a token with a value.
    let value = value.trim();
    if value.is_empty() || value.starts_with("//") {
        return None;
    }
    Some((token, value))
}

/// Whether `line` continues the trailer above it.
fn continues_trailer(line: &str) -> bool {
    line.starts_with(' ') || line.starts_with('\t')
}

/// Cuts `text` to at most `max` bytes on a word boundary, at a character boundary.
pub fn clip_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut cut = max;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let clipped = match text[..cut].rfind(char::is_whitespace) {
        Some(space) if space > 0 => &text[..space],
        _ => &text[..cut],
    };
    clipped.trim_end().to_string()
}

/// The language a path names, as a reader knows it.
pub fn language_label(path: &str) -> Option<&'static str> {
    if let Some(language) = AstLanguage::from_path(path) {
        return Some(language.label());
    }
    let name = path.rsplit(['/', '\\']).next()?;
    let extension = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match extension.as_str() {
        "md" | "markdown" | "mdx" => "Markdown",
        "json" | "jsonc" | "json5" => "JSON",
        "yaml" | "yml" => "YAML",
        "toml" => "TOML",
        "xml" | "svg" => "XML",
        "html" | "htm" => "HTML",
        "css" | "scss" | "sass" | "less" => "CSS",
        "sql" => "SQL",
        "proto" => "Protocol Buffers",
        "diff" | "patch" => "Diff",
        "txt" => "Text",
        _ => return None,
    })
}

/// One commit still to visit: its commit time and id. Newest first; two commits of the same
/// second are ordered by id, so a page boundary always falls in the same place and a resumed
/// page visits the commits in the same order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WalkEntry {
    time: i64,
    oid: gix::ObjectId,
}

impl Ord for WalkEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.time
            .cmp(&other.time)
            .then_with(|| self.oid.cmp(&other.oid))
    }
}

impl PartialOrd for WalkEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A newest-first walk that a page can hand over: the commits still queued and the ids it
/// has queued already, so no commit is visited twice. `read` is cheap: a commit is opened
/// for its time and again when it is visited, and the handle's object cache keeps both.
struct CommitWalk {
    queue: BinaryHeap<WalkEntry>,
    seen: HashSet<gix::ObjectId>,
}

impl CommitWalk {
    fn new() -> Self {
        Self {
            queue: BinaryHeap::new(),
            seen: HashSet::new(),
        }
    }

    /// Queues `oid` with its commit time. A commit that cannot be read is not queued: a
    /// parent the clone does not hold (a shallow boundary) ends the walk there.
    fn push(&mut self, repo: &gix::Repository, oid: gix::ObjectId) {
        if !self.seen.insert(oid) {
            return;
        }
        let Ok(commit) = repo.find_commit(oid) else {
            return;
        };
        let time = commit
            .committer()
            .ok()
            .and_then(|committer| committer.time().ok())
            .map_or(0, |time| time.seconds);
        self.queue.push(WalkEntry { time, oid });
    }

    /// Visits the newest queued commit and queues its parents; `None` when nothing is queued
    /// any more, and `Some(None)` for a commit that cannot be read.
    fn next<'repo>(
        &mut self,
        repo: &'repo gix::Repository,
    ) -> Option<Option<(gix::ObjectId, gix::Commit<'repo>)>> {
        let entry = self.queue.pop()?;
        let Ok(commit) = repo.find_commit(entry.oid) else {
            return Some(None);
        };
        for parent in commit.parent_ids() {
            self.push(repo, parent.detach());
        }
        Some(Some((entry.oid, commit)))
    }

    fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// The ids still queued, in the order they would be visited, when there are few enough to
    /// save. A frontier that grew past [`MAX_FRONTIER`] is not saved: the next page re-walks.
    fn frontier(&self) -> Option<Vec<String>> {
        (self.queue.len() <= MAX_FRONTIER).then(|| {
            let mut entries = self.queue.clone().into_sorted_vec();
            entries.reverse();
            entries.iter().map(|entry| entry.oid.to_string()).collect()
        })
    }
}

/// Starts the walk of `tips`, or resumes the one a cursor saved. A cursor whose tips differ,
/// or whose frontier holds a commit that no longer resolves, is not resumed: the walk starts
/// over and the cursor's `skip` says where it was.
fn start_walk(
    repo: &gix::Repository,
    tips: &[gix::ObjectId],
    start: &str,
    cursor: Option<&HistoryCursor>,
) -> (CommitWalk, bool) {
    if let Some(cursor) = cursor
        && cursor.start.as_deref() == Some(start)
        && !cursor.frontier.is_empty()
    {
        let mut walk = CommitWalk::new();
        let mut resumed = true;
        for id in &cursor.frontier {
            match id.parse::<gix::ObjectId>() {
                Ok(oid) if repo.find_commit(oid).is_ok() => walk.push(repo, oid),
                _ => {
                    resumed = false;
                    break;
                }
            }
        }
        if resumed {
            return (walk, true);
        }
    }
    let mut walk = CommitWalk::new();
    for tip in tips {
        walk.push(repo, *tip);
    }
    (walk, false)
}

/// The cursor for the page after this one: the walk's queue, or the row count that lets a
/// re-walk skip what was shown.
fn next_cursor(
    walk: &CommitWalk,
    start: &str,
    scanned: usize,
    shown: usize,
    tracked: Option<String>,
) -> HistoryCursor {
    match walk.frontier() {
        Some(frontier) if !frontier.is_empty() => HistoryCursor {
            skip: shown,
            depth: scanned,
            frontier,
            tracked,
            start: Some(start.to_string()),
        },
        _ => HistoryCursor {
            skip: shown,
            depth: scanned,
            frontier: Vec::new(),
            tracked,
            start: None,
        },
    }
}

/// The stable name of a walk's tips, saved so a resumed page can tell it is the same walk.
fn walk_start(tips: &[gix::ObjectId]) -> String {
    let mut ids: Vec<String> = tips.iter().map(|tip| tip.to_string()).collect();
    ids.sort();
    ids.dedup();
    ids.join(",")
}

/// The commits reachable from `head` that a log shows, one page at a time.
pub fn commit_log(
    git: &GitRepository,
    head_oid: Option<&str>,
    query: &CommitLogQuery,
    links: &LinkResolver,
) -> Result<CommitLogPage> {
    log_page(git, head_oid, query, links, MAX_LOG_SCAN, None)
}

/// [`commit_log`] with an explicit scan cap, for a test of the cut list.
#[doc(hidden)]
pub fn commit_log_capped(
    git: &GitRepository,
    head_oid: Option<&str>,
    query: &CommitLogQuery,
    links: &LinkResolver,
    max_scan: usize,
) -> Result<CommitLogPage> {
    log_page(git, head_oid, query, links, max_scan, None)
}

/// A page of a log; `names` are the refs that point at commits when they have been read.
fn log_page(
    git: &GitRepository,
    head_oid: Option<&str>,
    query: &CommitLogQuery,
    links: &LinkResolver,
    max_scan: usize,
    names: Option<Arc<RefNames>>,
) -> Result<CommitLogPage> {
    let mut repo = git.handle();
    repo.object_cache_size_if_unset(HISTORY_OBJECT_CACHE_BYTES);
    if let CommitScope::Added { head, base } = &query.scope {
        return added_log(&repo, head, base, query, links, max_scan, names);
    }
    let tips = match (&query.scope, query.cursor.as_ref()) {
        // The merge bases a walk started from are in its cursor.
        (
            CommitScope::Shared { .. },
            Some(HistoryCursor {
                start: Some(start), ..
            }),
        ) => start.split(',').filter_map(|id| id.parse().ok()).collect(),
        _ => scope_tips(&repo, head_oid, &query.scope)?,
    };
    if tips.is_empty() {
        return Ok(CommitLogPage::default());
    }
    let start = walk_start(&tips);
    let reader = LogReader::new(&repo, query, links, names);
    let (mut walk, resumed) = start_walk(&repo, &tips, &start, query.cursor.as_ref());

    // A resumed page continues the saved walk; a re-walk starts over and skips the rows that
    // were shown. `scanned` counts what the walk has read, for the log's own cap.
    let shown = query.cursor.as_ref().map_or(0, |cursor| cursor.skip);
    let mut skip = if resumed { 0 } else { shown };
    let mut scanned = if resumed {
        query.cursor.as_ref().map_or(0, |cursor| cursor.depth)
    } else {
        0
    };
    let mut entries = Vec::new();
    let mut cut = false;
    loop {
        if scanned >= max_scan {
            cut = !walk.is_empty();
            break;
        }
        let Some(commit) = walk.next(&repo) else {
            break;
        };
        scanned += 1;
        let Some(entry) = commit.and_then(|(id, commit)| reader.entry(id, &commit)) else {
            continue;
        };
        if skip > 0 {
            skip -= 1;
            continue;
        }
        entries.push(entry);
        if entries.len() == COMMIT_PAGE_SIZE {
            break;
        }
    }
    let next = (!cut && !walk.is_empty())
        .then(|| next_cursor(&walk, &start, scanned, shown + entries.len(), None));
    Ok(CommitLogPage {
        entries,
        next,
        truncated: cut,
    })
}

/// Reads commits as the rows of one log: with the refs that point at them, and only those its
/// filters let through.
struct LogReader<'a> {
    decorations: Arc<RefNames>,
    mailmap: gix::mailmap::Snapshot,
    head_name: Option<gix::refs::FullName>,
    head_id: Option<gix::ObjectId>,
    text: String,
    hide_merges: bool,
    links: &'a LinkResolver,
}

impl<'a> LogReader<'a> {
    fn new(
        repo: &gix::Repository,
        query: &CommitLogQuery,
        links: &'a LinkResolver,
        names: Option<Arc<RefNames>>,
    ) -> Self {
        Self {
            decorations: names.unwrap_or_else(|| Arc::new(ref_decorations(repo))),
            mailmap: repo.open_mailmap(),
            head_name: repo.head_name().ok().flatten(),
            head_id: repo.head_id().ok().map(|id| id.detach()),
            text: query.text.trim().to_lowercase(),
            hide_merges: query.hide_merges,
            links,
        }
    }

    /// The row of a commit; `None` when a filter leaves it out.
    fn entry(&self, id: gix::ObjectId, commit: &gix::Commit<'_>) -> Option<CommitLogEntry> {
        let parents: Vec<String> = commit.parent_ids().map(|id| id.to_string()).collect();
        if self.hide_merges && parents.len() > 1 {
            return None;
        }
        let message = clip_bytes(
            commit.message_raw_sloppy().to_str_lossy().as_ref(),
            MAX_COMMIT_MESSAGE_BYTES,
        );
        let (subject, body) = split_subject(&message);
        let (author_name, author_email, authored_at) = author_of(commit, &self.mailmap);
        if !self.text.is_empty()
            && !matches_text(&self.text, &subject, &body, &author_name, &author_email)
        {
            return None;
        }
        let oid = id.to_string();
        let refs = decorate(
            self.decorations.get(&id).map_or(&[][..], Vec::as_slice),
            id,
            self.head_name.as_ref(),
            self.head_id,
        );
        Some(CommitLogEntry {
            short_oid: short_id(&oid),
            oid,
            author_name,
            author_email,
            authored_at,
            pull_request: self.links.merge_request_reference(&message),
            subject,
            parents,
            refs,
        })
    }
}

/// A page of [`CommitScope::Added`]: the walk that tells these commits from the shared ones is
/// made again for each page, bounded like the count of commits ahead, because a page of it is
/// rarely more than one.
fn added_log(
    repo: &gix::Repository,
    head: &str,
    base: &str,
    query: &CommitLogQuery,
    links: &LinkResolver,
    max_scan: usize,
    names: Option<Arc<RefNames>>,
) -> Result<CommitLogPage> {
    let of = |rev: &str| resolve_commit(repo, rev).ok_or(CoreError::InvalidRef(rev.to_string()));
    let budget = crate::refs::AHEAD_BEHIND_POP_BUDGET.min(max_scan);
    let (added, truncated) = crate::refs::commits_added(repo, of(head)?, of(base)?, budget);
    let reader = LogReader::new(repo, query, links, names);
    let shown = query.cursor.as_ref().map_or(0, |cursor| cursor.skip);
    // One row more than a page says whether there is another page.
    let mut entries: Vec<CommitLogEntry> = added
        .iter()
        .filter_map(|id| reader.entry(*id, &repo.find_commit(*id).ok()?))
        .skip(shown)
        .take(COMMIT_PAGE_SIZE + 1)
        .collect();
    let more = entries.len() > COMMIT_PAGE_SIZE;
    entries.truncate(COMMIT_PAGE_SIZE);
    let next = more.then(|| HistoryCursor {
        skip: shown + entries.len(),
        ..HistoryCursor::default()
    });
    Ok(CommitLogPage {
        truncated: truncated && next.is_none(),
        entries,
        next,
    })
}

/// One commit in full, with the files it changes against its first parent.
pub fn commit_detail(
    git: &GitRepository,
    context: &RepoContext,
    rev: &str,
    links: &LinkResolver,
) -> Result<CommitDetail> {
    detail_of(git, context, rev, links, &git.load_gitattributes(), None)
}

fn detail_of(
    git: &GitRepository,
    context: &RepoContext,
    rev: &str,
    links: &LinkResolver,
    attrs: &GitAttributes,
    names: Option<Arc<RefNames>>,
) -> Result<CommitDetail> {
    let repo = git.handle();
    let id = repo
        .rev_parse_single(rev)
        .and_then(|spec| spec.object())
        .map_err(|_| CoreError::InvalidRef(rev.to_string()))?
        .peel_to_commit()
        .map_err(|_| CoreError::InvalidRef(rev.to_string()))?
        .id;
    let commit = repo
        .find_commit(id)
        .map_err(|e| CoreError::Git(format!("find commit {rev}: {e}")))?;
    let parents: Vec<String> = commit.parent_ids().map(|id| id.to_string()).collect();
    let message = clip_bytes(
        commit.message_raw_sloppy().to_str_lossy().as_ref(),
        MAX_COMMIT_MESSAGE_BYTES,
    );
    let (subject, _) = split_subject(&message);
    let (author_name, author_email, authored_at) = author_of(&commit, &repo.open_mailmap());
    let decorations = names.unwrap_or_else(|| Arc::new(ref_decorations(&repo)));
    let refs = decorate(
        decorations.get(&id).map_or(&[][..], Vec::as_slice),
        id,
        repo.head_name().ok().flatten().as_ref(),
        repo.head_id().ok().map(|head| head.detach()),
    );

    let mut file_context = context.clone();
    file_context.merge_base_oid = first_parent_of(&repo, &commit).map(|id| id.to_string());
    file_context.head_oid = Some(id.to_string());
    // The part of the review that is shown says nothing about this commit.
    file_context.part = crate::review_scope::ResolvedPart::All;
    let mut files = git.list_change_rows(&file_context, &DiffTarget::CommittedOnly, None)?;
    let files_truncated = files.len() > MAX_COMMIT_FILES;
    files.truncate(MAX_COMMIT_FILES);
    let computed = {
        let pending: Vec<&FileChangeStat> = files.iter().filter(|f| f.stats_pending).collect();
        if pending.is_empty() {
            Vec::new()
        } else {
            git.compute_stats(&pending)
        }
    };
    for (row, stats) in files
        .iter_mut()
        .filter(|row| row.stats_pending)
        .zip(computed)
    {
        if let Ok(stats) = stats {
            row.apply_stats(stats.stats);
        }
    }

    let trailers = parse_trailers(&message);
    let pull_request = links.merge_request_reference(&message);
    Ok(CommitDetail {
        short_oid: short_id(&id.to_string()),
        oid: id.to_string(),
        subject: subject.clone(),
        message,
        author_name,
        author_email,
        authored_at,
        pull_request,
        parents,
        refs,
        trailers,
        groups: files
            .iter()
            .map(|file| classify_change(file, attrs))
            .collect(),
        files,
        files_truncated,
    })
}

/// The commits that touched `path`, newest first, following renames back through the history.
pub fn file_history(
    git: &GitRepository,
    head_oid: Option<&str>,
    path: &str,
    cursor: Option<HistoryCursor>,
    links: &LinkResolver,
) -> Result<FileHistoryPage> {
    file_history_capped(git, head_oid, path, cursor, links, FILE_HISTORY_SCAN_BUDGET)
}

/// [`file_history`] with an explicit scan cap, for a test of the cut list.
#[doc(hidden)]
pub fn file_history_capped(
    git: &GitRepository,
    head_oid: Option<&str>,
    path: &str,
    cursor: Option<HistoryCursor>,
    links: &LinkResolver,
    max_scan: usize,
) -> Result<FileHistoryPage> {
    let mut repo = git.handle();
    repo.object_cache_size_if_unset(HISTORY_OBJECT_CACHE_BYTES);
    let Some(head) = head_oid.and_then(|rev| resolve_commit(&repo, rev)) else {
        return Ok(FileHistoryPage {
            path: path.to_string(),
            ..FileHistoryPage::default()
        });
    };
    let mailmap = repo.open_mailmap();
    let start = head.to_string();
    let (mut walk, resumed) = start_walk(&repo, &[head], &start, cursor.as_ref());

    // A resumed page continues the saved walk; a re-walk starts over and skips the rows that
    // were shown. Each press reads at most `max_scan` commits, and a re-walk reaches the
    // commits the earlier pages read before it spends that budget.
    let shown = cursor.as_ref().map_or(0, |cursor| cursor.skip);
    let mut skip = if resumed { 0 } else { shown };
    let base = cursor.as_ref().map_or(0, |cursor| cursor.depth);
    let budget = max_scan.max(1);
    let scan_limit = if resumed { budget } else { base + budget };
    let mut tracked = if resumed {
        cursor
            .as_ref()
            .and_then(|cursor| cursor.tracked.clone())
            .unwrap_or_else(|| path.to_string())
    } else {
        path.to_string()
    };
    let mut scanned = 0usize;
    let mut entries = Vec::new();
    loop {
        if scanned >= scan_limit {
            break;
        }
        let Some(commit) = walk.next(&repo) else {
            break;
        };
        scanned += 1;
        let Some((id, commit)) = commit else {
            continue;
        };
        let parent_ids: Vec<gix::ObjectId> = commit.parent_ids().map(|id| id.detach()).collect();
        let Ok(tree) = commit.tree() else {
            continue;
        };
        let new_entry = entry_id(&tree, &tracked);
        // A merge that leaves the file as one of its parents has did not touch it: the side
        // branch that did is listed on its own.
        if parent_ids.len() > 1
            && parent_ids.iter().any(|parent| {
                repo.find_commit(*parent)
                    .ok()
                    .and_then(|parent| parent.tree().ok())
                    .is_some_and(|tree| entry_id(&tree, &tracked) == new_entry)
            })
        {
            continue;
        }
        let first_parent = parent_ids.first().copied();
        let parent_tree = first_parent
            .and_then(|parent| repo.find_commit(parent).ok())
            .and_then(|parent| parent.tree().ok());
        let old_entry = parent_tree
            .as_ref()
            .and_then(|tree| entry_id(tree, &tracked));
        let (kind, old_path) = match (&new_entry, &old_entry) {
            (Some(new), Some(old)) => {
                if new == old {
                    continue;
                }
                (FileChangeKind::Modified, None)
            }
            (None, Some(_)) => (FileChangeKind::Deleted, None),
            (Some(_), None) => {
                // The path appears in this commit: it was created, or renamed into from a
                // name it had before. The commit's own change row names the old path, and
                // only such a commit reads the whole tree. A parent the clone does not hold
                // is the shallow boundary: there is no older name to find, and the row is
                // the file's addition.
                let renamed = if parent_tree.is_some() {
                    change_of(git, context_of(git, first_parent, Some(id)), &tracked)
                        .ok()
                        .flatten()
                        .filter(|row| matches!(row.kind, FileChangeKind::Renamed { .. }))
                } else {
                    None
                };
                match renamed {
                    Some(row) => {
                        let from = row.old_path.clone().unwrap_or_else(|| tracked.clone());
                        (row.kind, Some(from))
                    }
                    None => (FileChangeKind::Added, None),
                }
            }
            (None, None) => continue,
        };
        let message = commit.message_raw_sloppy().to_str_lossy();
        let (subject, _) = split_subject(&message);
        let (author_name, author_email, authored_at) = author_of(&commit, &mailmap);
        let oid = id.to_string();
        let pull_request = links.merge_request_reference(&message);
        let next_path = old_path.clone();
        if skip > 0 {
            skip -= 1;
        } else {
            entries.push(FileHistoryEntry {
                short_oid: short_id(&oid),
                oid,
                author_name,
                author_email,
                authored_at,
                pull_request,
                subject,
                kind,
                path: tracked.clone(),
                old_path,
            });
        }
        if let Some(from) = next_path {
            tracked = from;
        }
        if entries.len() == FILE_HISTORY_PAGE_SIZE {
            break;
        }
    }
    let budget_spent = scanned >= scan_limit && !walk.is_empty();
    let depth = if resumed { base } else { 0 } + scanned;
    let next = (!walk.is_empty())
        .then(|| next_cursor(&walk, &start, depth, shown + entries.len(), Some(tracked)));
    Ok(FileHistoryPage {
        path: path.to_string(),
        entries,
        next,
        truncated: budget_spent,
    })
}

/// What a file is, and the commits and people that shaped it, read on demand.
pub fn file_dossier(
    ws: &ReviewWorkspace,
    path: &str,
    rev: Option<&str>,
    links: &LinkResolver,
) -> Result<FileDossier> {
    let blob = match rev {
        Some(rev) => ws.git.read_repo_file_at_rev(path, rev, false)?,
        None => (ws.git).read_repo_file(&ws.context, &ws.target, path, false)?,
    };
    let head = rev.or(ws.context.head_oid.as_deref());
    let lines = (!blob.is_binary && !blob.truncated).then(|| blob.text.lines().count());
    let history = file_history_capped(&ws.git, head, path, None, links, MAX_HISTORY_SCAN)?;
    let mut contributors: HashMap<(String, String), usize> = HashMap::new();
    let repo = ws.git.handle();
    let mailmap = repo.open_mailmap();
    for entry in history.entries.iter().take(MAX_DOSSIER_COMMITS) {
        // One person counts once per commit, whether they are the author or a co-author.
        let mut people = std::collections::HashSet::new();
        people.insert((entry.author_name.clone(), entry.author_email.clone()));
        for person in co_authors(entry, &repo, &mailmap) {
            people.insert(person);
        }
        for person in people {
            *contributors.entry(person).or_default() += 1;
        }
    }
    let mut contributors: Vec<Contributor> = contributors
        .into_iter()
        .map(|((name, email), commits)| Contributor {
            name,
            email,
            commits,
        })
        .collect();
    contributors.sort_by(|a, b| {
        b.commits
            .cmp(&a.commits)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.email.cmp(&b.email))
    });
    contributors.truncate(MAX_DOSSIER_CONTRIBUTORS);

    let commits_truncated =
        history.entries.len() > MAX_DOSSIER_COMMITS || history.next.is_some() || history.truncated;
    Ok(FileDossier {
        path: path.to_string(),
        language: language_label(path).map(str::to_string),
        lines,
        bytes: blob.size,
        binary: blob.is_binary,
        truncated: blob.truncated,
        bucket: classify_path(path, blob.is_binary, &ws.attrs),
        commits: history
            .entries
            .into_iter()
            .take(MAX_DOSSIER_COMMITS)
            .collect(),
        commits_truncated,
        contributors,
    })
}

impl ReviewWorkspace {
    /// A page of the commit log, for the navigator's `Commits` view. `rev` is the revision
    /// the log is of; `None` is the review's head (Browse-at-Ref names another one).
    pub fn commit_log(
        &self,
        query: &CommitLogQuery,
        rev: Option<&str>,
        links: &LinkResolver,
    ) -> Result<CommitLogPage> {
        log_page(
            &self.git,
            rev.or(self.context.head_oid.as_deref()),
            query,
            links,
            MAX_LOG_SCAN,
            Some(self.ref_names()),
        )
    }

    /// The branches and tags by the commit they point at. Reading them takes as long as there
    /// are refs, so it is done once for all the pages and commits that are asked for after
    /// each other, until the review is read again ([`Self::forget_ref_names`]).
    fn ref_names(&self) -> Arc<RefNames> {
        let mut kept = match self.ref_names.0.lock() {
            Ok(kept) => kept,
            Err(poisoned) => poisoned.into_inner(),
        };
        let read = || Arc::new(ref_decorations(&self.git.handle()));
        Arc::clone(kept.get_or_insert_with(read))
    }

    /// Branches and tags are read again for the next commit that is asked for.
    pub fn forget_ref_names(&mut self) {
        self.ref_names = Default::default();
    }

    /// One commit in full, for the commit inspector.
    pub fn commit_detail(&self, rev: &str, links: &LinkResolver) -> Result<CommitDetail> {
        let names = Some(self.ref_names());
        detail_of(&self.git, &self.context, rev, links, &self.attrs, names)
    }

    /// A page of the commits that touched `path`. `rev` is the revision the history is of;
    /// `None` is the review's head.
    pub fn file_history(
        &self,
        path: &str,
        cursor: Option<HistoryCursor>,
        rev: Option<&str>,
        links: &LinkResolver,
    ) -> Result<FileHistoryPage> {
        file_history(
            &self.git,
            rev.or(self.context.head_oid.as_deref()),
            path,
            cursor,
            links,
        )
    }

    /// The dossier of `path`, for the `File Info` tab. `rev` is the revision it is
    /// of; `None` is the review's head.
    pub fn file_dossier(
        &self,
        path: &str,
        rev: Option<&str>,
        links: &LinkResolver,
    ) -> Result<FileDossier> {
        file_dossier(self, path, rev, links)
    }
}

/// The tips of a scope.
fn scope_tips(
    repo: &gix::Repository,
    head_oid: Option<&str>,
    scope: &CommitScope,
) -> Result<Vec<gix::ObjectId>> {
    match scope {
        CommitScope::Head => Ok(head_oid
            .and_then(|rev| resolve_commit(repo, rev))
            .into_iter()
            .collect()),
        CommitScope::Ref(name) => {
            let spec = repo
                .rev_parse_single(name.as_str())
                .map_err(|_| CoreError::InvalidRef(name.clone()))?;
            let id = spec
                .object()
                .map_err(|_| CoreError::InvalidRef(name.clone()))?
                .peel_to_commit()
                .map_err(|_| CoreError::InvalidRef(name.clone()))?
                .id;
            Ok(vec![id])
        }
        CommitScope::Added { head, .. } => Ok(resolve_commit(repo, head).into_iter().collect()),
        CommitScope::Shared { head, base } => {
            let of = |rev: &str| {
                resolve_commit(repo, rev).ok_or_else(|| CoreError::InvalidRef(rev.to_string()))
            };
            let (head, base) = (of(head)?, of(base)?);
            // All of them: branches that merged each other have several, and each has commits
            // below it that the others do not. Two histories with nothing in common share
            // nothing.
            let shared = repo.merge_bases_many(head, &[base]).unwrap_or_default();
            Ok(shared.into_iter().map(|id| id.detach()).collect())
        }
        CommitScope::AllBranches => {
            let mut tips = Vec::new();
            let mut seen = std::collections::HashSet::new();
            let references = repo
                .references()
                .map_err(|e| CoreError::Git(format!("list refs: {e}")))?;
            for prefix in ["refs/heads/", "refs/remotes/"] {
                let Ok(iter) = references.prefixed(prefix) else {
                    continue;
                };
                for reference in iter.take(MAX_REFS) {
                    let Ok(mut reference) = reference else {
                        continue;
                    };
                    let name = reference.name().as_bstr().to_str_lossy();
                    if name.ends_with("/HEAD") {
                        continue;
                    }
                    let Ok(id) = reference.peel_to_id() else {
                        continue;
                    };
                    if seen.insert(id.detach()) {
                        tips.push(id.detach());
                    }
                }
            }
            Ok(tips)
        }
    }
}

/// The names of refs by the commit they point at.
type RefNames = HashMap<gix::ObjectId, Vec<RefDecoration>>;

/// The names of refs a review keeps from the first commit it was asked for until it is read
/// again ([`ReviewWorkspace::forget_ref_names`]). Empty at first.
#[derive(Debug, Default)]
pub struct KeptRefNames(std::sync::Mutex<Option<Arc<RefNames>>>);

/// The decorations of every ref, by the commit each one points at. Each namespace is read
/// on its own, so refs that are not heads, remotes or tags (a review server's
/// `refs/changes/…`) never crowd them out of the bound.
fn ref_decorations(repo: &gix::Repository) -> RefNames {
    let mut out = RefNames::new();
    let Ok(references) = repo.references() else {
        return out;
    };
    for (prefix, kind) in [
        ("refs/heads/", RefKind::LocalBranch),
        ("refs/remotes/", RefKind::RemoteBranch),
        ("refs/tags/", RefKind::Tag),
    ] {
        let Ok(iter) = references.prefixed(prefix) else {
            continue;
        };
        for reference in iter.take(MAX_REFS) {
            let Ok(mut reference) = reference else {
                continue;
            };
            let name = reference.name().as_bstr().to_str_lossy().into_owned();
            let Ok(short) = name.strip_prefix(prefix).ok_or(()) else {
                continue;
            };
            if kind == RefKind::RemoteBranch && short.ends_with("/HEAD") {
                continue;
            }
            let Ok(id) = reference.peel_to_id() else {
                continue;
            };
            out.entry(id.detach()).or_default().push(RefDecoration {
                name: short.to_string(),
                kind,
            });
        }
    }
    out
}

/// The commit `rev` names: an object id, or a ref such as `refs/heads/main`.
fn resolve_commit(repo: &gix::Repository, rev: &str) -> Option<gix::ObjectId> {
    if let Ok(id) = rev.parse::<gix::ObjectId>()
        && repo.find_commit(id).is_ok()
    {
        return Some(id);
    }
    repo.rev_parse_single(rev)
        .ok()
        .and_then(|spec| spec.object().ok())
        .and_then(|object| object.peel_to_commit().ok())
        .map(|commit| commit.id)
}

/// The decorations of one commit, `HEAD` first and each kind by name.
fn decorate(
    refs: &[RefDecoration],
    one_commit_is: gix::ObjectId,
    head_name: Option<&gix::refs::FullName>,
    head_id: Option<gix::ObjectId>,
) -> Vec<RefDecoration> {
    let head_short = head_name.map(|name| {
        name.as_bstr()
            .to_str_lossy()
            .strip_prefix("refs/heads/")
            .unwrap_or_default()
            .to_string()
    });
    let mut out: Vec<RefDecoration> = refs
        .iter()
        .map(|reference| {
            if head_short.as_deref() == Some(reference.name.as_str())
                && reference.kind == RefKind::LocalBranch
            {
                RefDecoration {
                    name: format!("HEAD → {}", reference.name),
                    kind: RefKind::Head,
                }
            } else {
                reference.clone()
            }
        })
        .collect();
    out.sort_by(|a, b| {
        a.kind
            .rank()
            .cmp(&b.kind.rank())
            .then_with(|| a.name.cmp(&b.name))
    });
    // A detached HEAD is on no branch: the commit it points at is decorated with HEAD.
    if head_name.is_none() && head_id.is_some_and(|head| head == one_commit_is) {
        out.insert(
            0,
            RefDecoration {
                name: "HEAD".to_string(),
                kind: RefKind::Head,
            },
        );
    }
    out.truncate(MAX_DECORATIONS);
    out
}

/// The object id of `path` in `tree`, when it is a file.
fn entry_id(tree: &gix::Tree<'_>, path: &str) -> Option<gix::ObjectId> {
    let entry = tree.lookup_entry_by_path(path).ok().flatten()?;
    (!entry.mode().is_tree() && !entry.mode().is_commit()).then(|| entry.object_id())
}

/// Where the file `path` of commit `rev` was before that commit: its first parent, and the path
/// it had there, which is another one when the commit renamed it. `None` for the first commit
/// and for a file the commit added.
pub(crate) fn in_first_parent(
    git: &GitRepository,
    rev: &str,
    path: &str,
) -> Option<(String, String)> {
    let repo = git.handle();
    let commit = repo.find_commit(resolve_commit(&repo, rev)?).ok()?;
    let id = commit.id;
    let parent = commit.parent_ids().next()?.detach();
    let before = repo.find_commit(parent).ok()?.tree().ok()?;
    let was = match entry_id(&before, path) {
        Some(_) => path.to_string(),
        // Only such a commit reads the whole tree, as in `file_history`.
        None => {
            change_of(git, context_of(git, Some(parent), Some(id)), path)
                .ok()??
                .old_path?
        }
    };
    Some((parent.to_string(), was))
}

/// The commit the files of `commit` are compared with, as `git show` does: its first parent. One
/// the clone does not hold (a shallow boundary) is no parent, so the comparison does not fail.
fn first_parent_of(repo: &gix::Repository, commit: &gix::Commit<'_>) -> Option<gix::ObjectId> {
    let parent = commit.parent_ids().next()?.detach();
    repo.find_commit(parent).is_ok().then_some(parent)
}

/// The commit `rev` against its first parent, as a context whose committed changes are the ones
/// of that commit alone.
pub(crate) fn context_of_commit(git: &GitRepository, rev: &str) -> Result<RepoContext> {
    let repo = git.handle();
    let id = resolve_commit(&repo, rev).ok_or_else(|| CoreError::InvalidRef(rev.to_string()))?;
    let commit = repo
        .find_commit(id)
        .map_err(|e| CoreError::Git(format!("find commit {rev}: {e}")))?;
    Ok(context_of(git, first_parent_of(&repo, &commit), Some(id)))
}

/// The change row of `path` in `context`, when the commit changes it.
pub(crate) fn change_of(
    git: &GitRepository,
    context: RepoContext,
    path: &str,
) -> Result<Option<FileChangeStat>> {
    let rows = git.list_change_rows(&context, &DiffTarget::CommittedOnly, None)?;
    Ok(rows.into_iter().find(|row| row.path == path))
}

/// A context whose range is `parent -> commit`.
fn context_of(
    git: &GitRepository,
    parent: Option<gix::ObjectId>,
    commit: Option<gix::ObjectId>,
) -> RepoContext {
    RepoContext {
        workdir: git.workdir().to_path_buf(),
        git_dir: git.git_dir().to_path_buf(),
        git_common_dir: git.git_common_dir().to_path_buf(),
        branch_name: String::new(),
        head_branch: None,
        head_oid: commit.map(|id| id.to_string()),
        base_ref: String::new(),
        base_oid: None,
        merge_base_oid: parent.map(|id| id.to_string()),
        on_base_branch: false,
        commits: Vec::new(),
        commits_cut: false,
        part: crate::review_scope::ResolvedPart::All,
    }
}

/// The author of a commit, canonicalized through the repository's `.mailmap`.
pub(crate) fn author_of(
    commit: &gix::Commit<'_>,
    mailmap: &gix::mailmap::Snapshot,
) -> (String, String, i64) {
    let Ok(author) = commit.author() else {
        return (String::new(), String::new(), 0);
    };
    let resolved = mailmap.resolve(author);
    let name = resolved.name.to_str_lossy().into_owned();
    let email = resolved.email.to_str_lossy().into_owned();
    (
        name,
        email,
        author.time().map(|time| time.seconds).unwrap_or(0),
    )
}

/// The co-authors of a history entry's commit, one per person the message writes.
fn co_authors(
    entry: &FileHistoryEntry,
    repo: &gix::Repository,
    mailmap: &gix::mailmap::Snapshot,
) -> Vec<(String, String)> {
    let Some(oid) = entry.oid.parse::<gix::ObjectId>().ok() else {
        return Vec::new();
    };
    let Some(commit) = repo.find_commit(oid).ok() else {
        return Vec::new();
    };
    let message = commit.message_raw_sloppy().to_str_lossy();
    let mut seen = std::collections::HashSet::new();
    parse_trailers(&message)
        .into_iter()
        .filter(|trailer| trailer.is_person())
        .filter_map(|trailer| parse_identity(&trailer.value))
        .filter_map(|(name, email)| {
            let signature = gix::actor::SignatureRef {
                name: name.as_bytes().into(),
                email: email.as_bytes().into(),
                time: "",
            };
            let resolved = mailmap.resolve(signature);
            let person = (
                resolved.name.to_str_lossy().into_owned(),
                resolved.email.to_str_lossy().into_owned(),
            );
            seen.insert(person.clone()).then_some(person)
        })
        .collect()
}

/// `Name <email>` as a trailer writes a person.
fn parse_identity(text: &str) -> Option<(String, String)> {
    let (name, rest) = text.rsplit_once('<')?;
    let email = rest.strip_suffix('>')?.trim();
    let name = name.trim();
    (!name.is_empty() && email.contains('@')).then(|| (name.to_string(), email.to_string()))
}

/// The subject and the body of a message.
pub(crate) fn split_subject(message: &str) -> (String, String) {
    let (subject, body) = message.split_once('\n').unwrap_or((message, ""));
    (
        clip_bytes(subject.trim(), MAX_SUBJECT_BYTES),
        body.trim().to_string(),
    )
}

/// Whether the lowercased `needle` is in any of the text a filter reads.
fn matches_text(needle: &str, subject: &str, body: &str, name: &str, email: &str) -> bool {
    subject.to_lowercase().contains(needle)
        || body.to_lowercase().contains(needle)
        || name.to_lowercase().contains(needle)
        || email.to_lowercase().contains(needle)
}

/// The start of a commit id, as Git abbreviates it.
pub fn short_id(oid: &str) -> String {
    oid.chars().take(8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailers_are_read_from_the_last_block_only() {
        let message = "Fix the thing\n\nSome prose about it.\n\nCo-authored-by: Ada <ada@example.com>\nSigned-off-by: Alan <alan@example.com>\n";
        let trailers = parse_trailers(message);
        assert_eq!(trailers.len(), 2);
        assert_eq!(trailers[0].token, "Co-authored-by");
        assert_eq!(trailers[0].value, "Ada <ada@example.com>");
        assert_eq!(trailers[1].token, "Signed-off-by");
    }

    #[test]
    fn a_message_that_ends_in_prose_has_no_trailers() {
        let message = "Subject\n\nThis paragraph mentions Fixes: nothing.";
        assert!(parse_trailers(message).is_empty());
        assert!(parse_trailers("").is_empty());
        assert!(parse_trailers("Subject only").is_empty());
        // The first paragraph is the subject, whatever it looks like.
        assert!(parse_trailers("docs: update the readme").is_empty());
    }

    #[test]
    fn a_trailer_continuation_joins_its_value() {
        let message = "Subject\n\nFixes: PROJ-1,\n  PROJ-2\n";
        let trailers = parse_trailers(message);
        assert_eq!(trailers.len(), 1);
        assert_eq!(trailers[0].value, "PROJ-1, PROJ-2");
    }

    #[test]
    fn a_squash_and_a_merge_subject_name_their_pull_request() {
        let resolver = LinkResolver::new(
            Vec::new(),
            Some(crate::providers::github::GitHubRepoRef {
                host: "github.com".into(),
                owner: "acme".into(),
                repo: "platform".into(),
            }),
        );
        assert_eq!(
            resolver
                .merge_request_reference("Title (#123)")
                .map(|reference| reference.key),
            Some("#123".into())
        );
        assert_eq!(
            resolver
                .merge_request_reference("Merge pull request #77 from acme/topic")
                .map(|reference| reference.key),
            Some("#77".into())
        );
        assert!(
            resolver
                .merge_request_reference("No pull request here")
                .is_none()
        );
    }

    #[test]
    fn a_merge_request_needs_a_remote_to_be_linked() {
        let resolver = LinkResolver::default();
        assert!(
            resolver
                .merge_request_reference("Add the thing (#12)")
                .is_none()
        );
        assert!(resolver.merge_request_reference("Add the thing").is_none());
    }

    #[test]
    fn the_scope_cycles_through_the_head_and_all_branches() {
        let mut scope = CommitScope::Head;
        scope = scope.cycled();
        assert_eq!(scope, CommitScope::AllBranches);
        scope = scope.cycled();
        assert_eq!(scope, CommitScope::Head);
        assert_eq!(
            CommitScope::Ref("refs/heads/main".into()).cycled(),
            CommitScope::AllBranches
        );
    }

    #[test]
    fn a_clip_keeps_characters_whole() {
        assert_eq!(clip_bytes("héllo world", 6), "héllo");
        assert_eq!(clip_bytes("short", 99), "short");
    }

    #[test]
    fn the_language_of_a_path_is_named_as_a_reader_knows_it() {
        assert_eq!(language_label("src/lib.rs"), Some("Rust"));
        assert_eq!(language_label("README.md"), Some("Markdown"));
        assert_eq!(language_label("Cargo.toml"), Some("TOML"));
        assert_eq!(language_label("data.unknownext"), None);
    }

    #[test]
    fn the_dossier_rows_extend_the_file_info_model_with_its_commits() {
        let dossier = FileDossier {
            path: "src/lib.rs".into(),
            language: Some("Rust".into()),
            lines: Some(3),
            bytes: 42,
            binary: false,
            truncated: false,
            bucket: TriageBucket::Source,
            commits: vec![FileHistoryEntry {
                oid: "0123456789abcdef".into(),
                short_oid: "01234567".into(),
                author_name: "Ada".into(),
                author_email: "ada@example.com".into(),
                authored_at: 0,
                subject: "Add it".into(),
                kind: FileChangeKind::Added,
                path: "src/lib.rs".into(),
                old_path: None,
                pull_request: None,
            }],
            commits_truncated: false,
            contributors: Vec::new(),
        };
        let rows = dossier_rows(&dossier);
        assert!(
            rows.iter()
                .any(|row| row.heading && row.value == "Recent commits")
        );
        let commit = rows.iter().find(|row| row.commit.is_some()).unwrap();
        assert_eq!(commit.commit.as_deref(), Some("0123456789abcdef"));
        assert!(commit.value.contains("Add it"));
    }

    #[test]
    fn a_cut_walk_with_no_commits_says_it_was_cut() {
        let dossier = FileDossier {
            path: "src/lib.rs".into(),
            language: None,
            lines: None,
            bytes: 0,
            binary: false,
            truncated: false,
            bucket: TriageBucket::Source,
            commits: Vec::new(),
            commits_truncated: true,
            contributors: Vec::new(),
        };
        let rows = dossier_rows(&dossier);
        let history = rows
            .iter()
            .find(|row| row.label == "History")
            .expect("a history row");
        assert!(history.value.contains("cut"), "{}", history.value);
    }

    #[test]
    fn two_queries_with_the_same_filters_are_the_same_rows() {
        let a = CommitLogQuery {
            scope: CommitScope::AllBranches,
            text: "fix".into(),
            hide_merges: true,
            cursor: None,
        };
        let b = CommitLogQuery {
            cursor: Some(HistoryCursor {
                skip: 200,
                ..HistoryCursor::default()
            }),
            ..a.clone()
        };
        assert!(a.same_filters(&b));
        let c = CommitLogQuery {
            text: "feat".into(),
            ..a.clone()
        };
        assert!(!a.same_filters(&c));
    }

    #[test]
    fn an_identity_is_read_from_a_person_trailer() {
        assert_eq!(
            parse_identity("Ada Lovelace <ada@example.com>"),
            Some(("Ada Lovelace".into(), "ada@example.com".into()))
        );
        assert!(parse_identity("nobody").is_none());
        assert!(parse_identity("<not-an-email>").is_none());
    }
}
