//! Issue references: finding tracker keys and GitHub issue or pull request numbers in a branch
//! name, commit messages and pull request text, working out which issue a review belongs to,
//! and turning every reference into a link.
//!
//! Matching is pure string work on text the caller already holds: nothing here reads the
//! network or the repository. A reference gets a URL only from a stored autolink pattern, from
//! the repository's GitHub remote, or from an issue that was fetched before; it is never
//! guessed.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::autolinks::{self, Autolink};
use crate::issue_links::{IssueLinks, PatternSource};
use crate::providers::github::GitHubRepoRef;

/// Most references reported for one review. A branch that mentions more is still reviewed; the
/// rest are left out of the list.
pub const MAX_REFERENCES: usize = 50;

/// Longest reference part (the text after a prefix) that is matched.
const MAX_REFERENCE_CHARS: usize = 64;

/// Longest owner and repository name GitHub allows, which bounds how far a scan for
/// `owner/repo#37` reads: every scan here looks at a bounded stretch of text, so matching
/// stays linear in the text however it is written.
const MAX_GITHUB_OWNER_CHARS: usize = 39;
const MAX_GITHUB_REPO_CHARS: usize = 100;

/// Where a reference was found. The order is the priority order: a key in the branch name
/// names the review's issue before one in a commit message does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceSource {
    Branch,
    PrTitle,
    PrDescription,
    CommitSubject,
    CommitBody,
}

impl ReferenceSource {
    pub const ALL: [Self; 5] = [
        Self::Branch,
        Self::PrTitle,
        Self::PrDescription,
        Self::CommitSubject,
        Self::CommitBody,
    ];

    /// Short text for "found in the …".
    pub fn label(self) -> &'static str {
        match self {
            Self::Branch => "branch name",
            Self::PrTitle => "PR title",
            Self::PrDescription => "PR description",
            Self::CommitSubject => "commit subject",
            Self::CommitBody => "commit message",
        }
    }
}

/// What recognised a reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceKind {
    /// A stored autolink pattern.
    Pattern,
    /// An issue or pull request of a GitHub repository.
    GitHub,
    /// A `PROJ-123` shaped key, recognised only while no pattern is stored.
    Heuristic,
}

/// One reference: its display key and, when one is known, its link.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    pub key: String,
    pub url: Option<String>,
    pub kind: ReferenceKind,
}

/// A reference found in a piece of text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReferenceMatch {
    /// Byte range of the reference in the text it was found in.
    pub range: Range<usize>,
    pub reference: Reference,
    /// Preceded by a keyword such as `Fixes`, `Closes`, `Resolves` or `Refs`.
    pub keyword: bool,
    /// The text is itself a URL (an issue link pasted in full), not a short reference.
    pub is_url: bool,
}

/// A reference of the review, with every place it was found in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueReference {
    pub key: String,
    pub url: Option<String>,
    pub kind: ReferenceKind,
    /// Where it was found, highest priority first.
    pub sources: Vec<ReferenceSource>,
    /// Whoever wrote it said that the change belongs to it: a word such as `Fixes` or `Refs`
    /// stands before it somewhere, or it is an issue tracker's key that a commit's subject
    /// starts with or has as its scope.
    #[serde(default)]
    pub named: bool,
}

impl IssueReference {
    /// Whether this reference can be the issue of the review without the reviewer saying so.
    ///
    /// The branch name and the pull request are about the review as a whole. A commit message
    /// is not: the number a host puts at the end of a squash merge (`Title (#177)`) is the
    /// pull request that was merged, and a key mentioned in passing can be anything. There
    /// only what ties the change to the issue counts ([`Self::named`]).
    pub fn can_be_primary(&self) -> bool {
        self.named
            || self.sources.iter().any(|source| match source {
                ReferenceSource::Branch
                | ReferenceSource::PrTitle
                | ReferenceSource::PrDescription => true,
                ReferenceSource::CommitSubject | ReferenceSource::CommitBody => false,
            })
    }

    /// Whether it was found in commit messages only.
    pub fn only_in_commits(&self) -> bool {
        self.sources.iter().all(|source| {
            matches!(
                source,
                ReferenceSource::CommitSubject | ReferenceSource::CommitBody
            )
        })
    }

    /// "branch name, commit subject".
    pub fn sources_label(&self) -> String {
        self.sources
            .iter()
            .map(|s| s.label())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The reviewer's own choice of primary issue for a review session.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "key", rename_all = "snake_case")]
pub enum IssuePin {
    /// No choice made: the primary issue is the highest-priority reference that can be one
    /// ([`IssueReference::can_be_primary`]).
    #[default]
    Auto,
    /// This key is the primary issue, whatever was found.
    Pinned(String),
    /// The review has no primary issue, whatever was found.
    Cleared,
}

/// The issue a review belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrimaryIssue {
    pub key: String,
    pub url: Option<String>,
    /// Chosen by the reviewer rather than deduced.
    pub pinned: bool,
    /// Where the key was found; empty for a pinned key that appears nowhere.
    pub sources: Vec<ReferenceSource>,
}

impl PrimaryIssue {
    /// "pinned by you", or "from the branch name".
    pub fn origin_label(&self) -> String {
        if self.pinned {
            "pinned by you".to_string()
        } else {
            match self.sources.first() {
                Some(source) => format!("from the {}", source.label()),
                None => "deduced".to_string(),
            }
        }
    }
}

/// The primary issue of a review: the pinned key, nothing when cleared, otherwise the first
/// (highest-priority) reference that can be one. A review without such a reference has no
/// primary issue; none is guessed.
pub fn primary_issue(
    references: &[IssueReference],
    pin: &IssuePin,
    resolver: &LinkResolver,
) -> Option<PrimaryIssue> {
    match pin {
        IssuePin::Cleared => None,
        IssuePin::Pinned(key) => {
            let found = references.iter().find(|r| r.key.eq_ignore_ascii_case(key));
            let (key, url, sources) = match found {
                Some(r) => (r.key.clone(), r.url.clone(), r.sources.clone()),
                None => {
                    let resolved = resolver.resolve_key(key);
                    (resolved.key, resolved.url, Vec::new())
                }
            };
            Some(PrimaryIssue {
                key,
                url,
                pinned: true,
                sources,
            })
        }
        IssuePin::Auto => references
            .iter()
            .find(|r| r.can_be_primary())
            .map(|r| PrimaryIssue {
                key: r.key.clone(),
                url: r.url.clone(),
                pinned: false,
                sources: r.sources.clone(),
            }),
    }
}

/// A run of display text that is plain or one link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkSegment<'a> {
    pub text: &'a str,
    pub url: Option<String>,
}

/// A link found in plain text: a reference that has a URL, or an http(s) URL written out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextLink {
    /// Byte range of the link text in the text it was found in.
    pub range: Range<usize>,
    /// Where it points: the reference's link, or the URL as it is written.
    pub url: String,
    /// The text is itself a URL, not a short reference.
    pub is_url: bool,
}

/// Recognises references and gives them their links.
///
/// Built from the issue link patterns that pass validation and the repository's GitHub remote,
/// if it has one. Cheap to clone; carried next to the review context so both frontends link
/// text the same way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkResolver {
    patterns: Arc<Patterns>,
    /// Whether the repository has patterns of its own, which say which prefixes are real. With
    /// none, a `PROJ-123` shaped key counts as a reference.
    has_own_patterns: bool,
    github: Option<GitHubRepoRef>,
    /// Links of keys that were fetched before (a `PROJ-123` key has no pattern to build one).
    known_urls: HashMap<String, String>,
}

/// The patterns of a resolver, found by how a text goes on instead of one after the other: a
/// repository can have hundreds, and every word of a text is looked at.
#[derive(Debug, Default, PartialEq, Eq)]
struct Patterns {
    /// Valid patterns, longest prefix first so `PROJ-X-` wins over `PROJ-`.
    links: Vec<Autolink>,
    /// Where a prefix is in `links`, by the prefix with its case folded.
    by_prefix: StartIndex,
    /// The same by what a template has before its placeholder, for those with one placeholder.
    by_template: StartIndex,
}

impl Patterns {
    fn new(links: Vec<Autolink>) -> Self {
        let mut links: Vec<Autolink> = links.into_iter().filter(autolinks::is_valid).collect();
        links.sort_by(|a, b| {
            b.key_prefix
                .len()
                .cmp(&a.key_prefix.len())
                .then_with(|| a.key_prefix.cmp(&b.key_prefix))
        });
        let prefixes = links.iter().map(|link| folded(&link.key_prefix).collect());
        let templates = links.iter().map(|link| {
            let (before, _) = template_parts(&link.url_template)?;
            Some(before.chars().collect())
        });
        Self {
            by_prefix: StartIndex::new(prefixes.map(Some)),
            by_template: StartIndex::new(templates),
            links,
        }
    }

    /// The patterns whose prefix `rest` starts with, ignoring case, in the order they count.
    fn at(&self, rest: &str) -> impl Iterator<Item = &Autolink> {
        let found = self.by_prefix.starts_of(folded(rest));
        found.into_iter().map(|at| &self.links[at])
    }

    /// The patterns whose template can have produced `url`, in the order they count.
    fn of_url(&self, url: &str) -> impl Iterator<Item = &Autolink> {
        let found = self.by_template.starts_of(url.chars());
        found.into_iter().map(|at| &self.links[at])
    }
}

/// `text` with the case taken out of it, a character at a time.
fn folded(text: &str) -> impl Iterator<Item = char> {
    text.chars().flat_map(char::to_lowercase)
}

/// Finds which of a set of texts another text starts with, in a time that hardly grows with
/// the set.
#[derive(Debug, Default, PartialEq, Eq)]
struct StartIndex {
    /// Each text with its place in the set, in the order of the texts.
    sorted: Vec<(Vec<char>, usize)>,
}

impl StartIndex {
    /// `texts` in the order of the set; one that is `None` is never found.
    fn new(texts: impl Iterator<Item = Option<Vec<char>>>) -> Self {
        let mut sorted: Vec<(Vec<char>, usize)> = texts
            .enumerate()
            .filter_map(|(at, text)| Some((text?, at)))
            .collect();
        sorted.sort();
        Self { sorted }
    }

    /// The places of the texts that `text` starts with, lowest first. Reads no more of `text`
    /// than the longest of them has.
    fn starts_of(&self, text: impl Iterator<Item = char>) -> Vec<usize> {
        let mut found = Vec::new();
        // The texts that agree with `text` as far as it was read. Those that end there are the
        // first of them.
        let mut left = &self.sorted[..];
        for (depth, c) in text.enumerate() {
            let has = |entry: Option<&(Vec<char>, usize)>| {
                entry.is_some_and(|(start, _)| start.get(depth) == Some(&c))
            };
            if !(has(left.first()) && has(left.last())) {
                let from = left.partition_point(|(start, _)| start.get(depth) < Some(&c));
                let to = left.partition_point(|(start, _)| start.get(depth) <= Some(&c));
                left = &left[from..to];
            }
            if left.is_empty() {
                break;
            }
            let ending = left
                .iter()
                .take_while(|(start, _)| start.len() == depth + 1);
            found.extend(ending.map(|(_, at)| *at));
        }
        found.sort_unstable();
        found
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Text,
    Branch,
}

enum Hit {
    Reference {
        len: usize,
        reference: Reference,
        is_url: bool,
    },
    /// Text that is not a reference and must not be searched for one (another URL).
    Skip(usize),
}

impl LinkResolver {
    /// The resolver of a repository whose own patterns are `autolinks`; those that fail
    /// validation are dropped here.
    pub fn new(autolinks: Vec<Autolink>, github: Option<GitHubRepoRef>) -> Self {
        let patterns = Patterns::new(autolinks);
        Self {
            has_own_patterns: !patterns.links.is_empty(),
            patterns: Arc::new(patterns),
            github,
            known_urls: HashMap::new(),
        }
    }

    /// The resolver of a repository with the patterns that count in it. The ones of its host
    /// and the ones for all repositories say nothing about which other prefixes are real here,
    /// so only patterns of its own end the guess at `PROJ-123`.
    pub fn of(links: &IssueLinks, github: Option<GitHubRepoRef>) -> Self {
        let mut has_own_patterns = false;
        let patterns = links.counting().into_iter().map(|pattern| {
            has_own_patterns |= pattern.source == PatternSource::Repository;
            pattern.link
        });
        Self {
            patterns: Arc::new(Patterns::new(patterns.collect())),
            has_own_patterns,
            github,
            known_urls: HashMap::new(),
        }
    }

    /// The same patterns for the repository `github`.
    pub fn in_repository(&self, github: Option<GitHubRepoRef>) -> Self {
        Self {
            github,
            known_urls: HashMap::new(),
            ..self.clone()
        }
    }

    /// Remembers the link of a key that has no pattern (from a fetched issue).
    pub fn remember_url(&mut self, key: &str, url: &str) {
        if is_http_url(url) {
            self.known_urls.insert(key.to_string(), url.to_string());
        }
    }

    pub fn patterns(&self) -> &[Autolink] {
        &self.patterns.links
    }

    /// The pattern a key was matched by.
    pub fn pattern_for_key(&self, key: &str) -> Option<&Autolink> {
        self.patterns()
            .iter()
            .find(|link| key.starts_with(link.key_prefix.as_str()))
    }

    /// The GitHub repository whose issues `#123` refers to.
    pub fn github(&self) -> Option<&GitHubRepoRef> {
        self.github.as_ref()
    }

    /// References in commit messages, pull request text and other prose. Prefixes match
    /// exactly.
    pub fn find_in_text(&self, text: &str) -> Vec<ReferenceMatch> {
        self.scan(text, Mode::Text)
    }

    /// References in a branch name. Prefixes match ignoring case, and a leading number
    /// (`37-render-images`) is a GitHub reference.
    pub fn find_in_branch(&self, branch: &str) -> Vec<ReferenceMatch> {
        self.scan(branch, Mode::Branch)
    }

    /// The reference a whole key stands for, as typed by the reviewer. A key nothing
    /// recognises stays a plain key without a link.
    pub fn resolve_key(&self, key: &str) -> Reference {
        let key = key.trim();
        for mode in [Mode::Text, Mode::Branch] {
            if let Some(m) = self
                .scan(key, mode)
                .into_iter()
                .find(|m| m.range == (0..key.len()))
            {
                return m.reference;
            }
        }
        Reference {
            key: key.to_string(),
            url: self.known_urls.get(key).cloned(),
            kind: ReferenceKind::Heuristic,
        }
    }

    /// Splits plain text into runs that are plain or a link. Text without a linkable reference
    /// comes back as one plain run.
    pub fn segments<'a>(&self, text: &'a str) -> Vec<LinkSegment<'a>> {
        let mut out = Vec::new();
        let mut at = 0;
        for m in self.find_in_text(text) {
            let Some(url) = m.reference.url else { continue };
            if m.range.start > at {
                out.push(LinkSegment {
                    text: &text[at..m.range.start],
                    url: None,
                });
            }
            out.push(LinkSegment {
                text: &text[m.range.clone()],
                url: Some(url),
            });
            at = m.range.end;
        }
        if at < text.len() || out.is_empty() {
            out.push(LinkSegment {
                text: &text[at..],
                url: None,
            });
        }
        out
    }

    /// Every link in a piece of plain text, in order: the references [`Self::segments`] links,
    /// and every other http(s) URL written out in it. A URL always points where it says, also
    /// when it is an issue link.
    pub fn links_in_text(&self, text: &str) -> Vec<TextLink> {
        let mut out = Vec::new();
        let mut i = 0;
        let mut prev: Option<char> = None;
        while i < text.len() {
            let Some(ch) = text[i..].chars().next() else {
                break;
            };
            let (len, link) = match self.hit_at(text, i, prev, Mode::Text) {
                Some(Hit::Reference {
                    len, is_url: true, ..
                })
                | Some(Hit::Skip(len)) => (len, Some((text[i..i + len].to_string(), true))),
                Some(Hit::Reference { len, reference, .. }) => {
                    (len, reference.url.map(|url| (url, false)))
                }
                None => {
                    prev = Some(ch);
                    i += ch.len_utf8();
                    continue;
                }
            };
            if let Some((url, is_url)) = link {
                out.push(TextLink {
                    range: i..i + len,
                    url,
                    is_url,
                });
            }
            i += len;
            prev = text[..i].chars().next_back();
        }
        out
    }

    /// Rewrites references in Markdown into `[text](url)` links. Code spans, fenced code,
    /// existing links and bare URLs are left as they are.
    pub fn linkify_markdown(&self, markdown: &str) -> String {
        let mut out = String::with_capacity(markdown.len());
        let mut fence: Option<(char, usize)> = None;
        for line in markdown.split_inclusive('\n') {
            let trimmed = line.trim_start();
            let marker = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'));
            let run = marker.map_or(0, |c| trimmed.chars().take_while(|&x| x == c).count());
            match (fence, marker) {
                (Some((open, len)), Some(c)) if c == open && run >= len => {
                    fence = None;
                    out.push_str(line);
                    continue;
                }
                (None, Some(c)) if run >= 3 => {
                    fence = Some((c, run));
                    out.push_str(line);
                    continue;
                }
                _ => {}
            }
            // An indented code block (four spaces or a tab) is code as well.
            if fence.is_some() || line.starts_with("    ") || line.starts_with('\t') {
                out.push_str(line);
                continue;
            }
            self.linkify_markdown_line(line, &mut out);
        }
        out
    }

    fn linkify_markdown_line(&self, line: &str, out: &mut String) {
        let protected = markdown_protected_ranges(line);
        let mut at = 0;
        for m in self.find_in_text(line) {
            let Some(url) = m.reference.url.as_deref() else {
                continue;
            };
            if m.is_url
                || protected
                    .iter()
                    .any(|p| p.start < m.range.end && m.range.start < p.end)
            {
                continue;
            }
            out.push_str(&line[at..m.range.start]);
            out.push('[');
            out.push_str(&line[m.range.clone()]);
            out.push_str("](");
            out.push_str(url);
            out.push(')');
            at = m.range.end;
        }
        out.push_str(&line[at..]);
    }

    fn scan(&self, text: &str, mode: Mode) -> Vec<ReferenceMatch> {
        let mut out = Vec::new();
        let mut i = 0;
        let mut prev: Option<char> = None;
        while i < text.len() {
            let Some(ch) = text[i..].chars().next() else {
                break;
            };
            match self.hit_at(text, i, prev, mode) {
                Some(Hit::Reference {
                    len,
                    reference,
                    is_url,
                }) => {
                    out.push(ReferenceMatch {
                        range: i..i + len,
                        reference,
                        keyword: mode == Mode::Text && keyword_before(&text[..i]),
                        is_url,
                    });
                    i += len;
                    prev = text[..i].chars().next_back();
                }
                Some(Hit::Skip(len)) => {
                    i += len;
                    prev = text[..i].chars().next_back();
                }
                None => {
                    prev = Some(ch);
                    i += ch.len_utf8();
                }
            }
        }
        out
    }

    fn hit_at(&self, text: &str, i: usize, prev: Option<char>, mode: Mode) -> Option<Hit> {
        let rest = &text[i..];
        if mode == Mode::Text
            && let Some(url) = url_at(rest, prev)
        {
            return Some(match self.reference_for_url(url) {
                Some(reference) => Hit::Reference {
                    len: url.len(),
                    reference,
                    is_url: true,
                },
                None => Hit::Skip(url.len()),
            });
        }
        let hit = |(len, reference): (usize, Reference)| Hit::Reference {
            len,
            reference,
            is_url: false,
        };
        self.pattern_at(rest, prev, mode)
            .or_else(|| self.github_at(rest, prev, mode))
            .or_else(|| self.heuristic_at(rest, prev))
            .map(hit)
    }

    /// A pattern's prefix followed by a reference.
    fn pattern_at(&self, rest: &str, prev: Option<char>, mode: Mode) -> Option<(usize, Reference)> {
        // No prefix starts inside a word.
        if prev.is_some_and(char::is_alphanumeric) {
            return None;
        }
        for link in self.patterns.at(rest) {
            let first = link.key_prefix.chars().next()?;
            if !boundary_before(prev, first) {
                continue;
            }
            let Some(prefix_len) = prefix_len_at(rest, &link.key_prefix, mode) else {
                continue;
            };
            let tail = &rest[prefix_len..];
            let Some(reference) = reference_part(tail, link.is_alphanumeric, mode) else {
                continue;
            };
            return Some((
                prefix_len + reference.len(),
                Reference {
                    key: format!("{}{reference}", link.key_prefix),
                    url: Some(link.url_for(reference)),
                    kind: ReferenceKind::Pattern,
                },
            ));
        }
        None
    }

    /// `#37`, `GH-37`, `owner/repo#37`, and a branch name's leading number.
    fn github_at(&self, rest: &str, prev: Option<char>, mode: Mode) -> Option<(usize, Reference)> {
        let repo = self.github.as_ref()?;
        let word_start = prev.is_none_or(|c| !c.is_alphanumeric());

        if let Some(tail) = rest.strip_prefix('#') {
            let ok_before = prev.is_none_or(|c| !c.is_alphanumeric() && !matches!(c, '#' | '&'))
                && (mode == Mode::Branch || prev != Some('/'));
            if ok_before && let Some(digits) = issue_number(tail) {
                return Some((1 + digits.len(), self.github_reference(repo, None, digits)));
            }
            return None;
        }
        if !word_start {
            return None;
        }
        if rest.len() >= 3
            && rest.is_char_boundary(3)
            && rest[..3].eq_ignore_ascii_case("gh-")
            && let Some(digits) = issue_number(&rest[3..])
        {
            return Some((3 + digits.len(), self.github_reference(repo, None, digits)));
        }
        match mode {
            Mode::Text => {
                // owner/repo#37
                let owner_len = rest
                    .bytes()
                    .take(MAX_GITHUB_OWNER_CHARS + 1)
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
                    .count();
                if owner_len == 0 || owner_len > MAX_GITHUB_OWNER_CHARS || prev == Some('/') {
                    return None;
                }
                let after_owner = rest[owner_len..].strip_prefix('/')?;
                let repo_len = after_owner
                    .bytes()
                    .take(MAX_GITHUB_REPO_CHARS + 1)
                    .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
                    .count();
                if repo_len == 0 || repo_len > MAX_GITHUB_REPO_CHARS {
                    return None;
                }
                let digits = issue_number(after_owner[repo_len..].strip_prefix('#')?)?;
                let len = owner_len + 1 + repo_len + 1 + digits.len();
                let other = (&rest[..owner_len], &after_owner[..repo_len]);
                Some((len, self.github_reference(repo, Some(other), digits)))
            }
            Mode::Branch => {
                // 37-render-images, feat/37-render-images
                if !prev.is_none_or(|c| c == '/') {
                    return None;
                }
                let digits = issue_number_prefix(rest)?;
                let mut after = rest[digits.len()..].chars();
                let sep = after.next()?;
                let next = after.next()?;
                (digits.len() <= 7 && matches!(sep, '-' | '_') && next.is_ascii_alphabetic())
                    .then(|| (digits.len(), self.github_reference(repo, None, digits)))
            }
        }
    }

    fn github_reference(
        &self,
        own: &GitHubRepoRef,
        other: Option<(&str, &str)>,
        digits: &str,
    ) -> Reference {
        let (owner, repo, is_own) = match other {
            Some((o, r))
                if !(o.eq_ignore_ascii_case(&own.owner) && r.eq_ignore_ascii_case(&own.repo)) =>
            {
                (o, r, false)
            }
            _ => (own.owner.as_str(), own.repo.as_str(), true),
        };
        Reference {
            key: if is_own {
                format!("#{digits}")
            } else {
                format!("{owner}/{repo}#{digits}")
            },
            // GitHub redirects `/issues/N` to the pull request when N is one.
            url: Some(format!(
                "https://{}/{owner}/{repo}/issues/{digits}",
                own.host
            )),
            kind: ReferenceKind::GitHub,
        }
    }

    /// A `PROJ-123` shaped key, while the repository has no patterns of its own, which would
    /// say which prefixes are real.
    fn heuristic_at(&self, rest: &str, prev: Option<char>) -> Option<(usize, Reference)> {
        if self.has_own_patterns || prev.is_some_and(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        let len = jira_shaped_len(rest.as_bytes())?;
        let key = &rest[..len];
        Some((
            len,
            Reference {
                key: key.to_string(),
                url: self.known_urls.get(key).cloned(),
                kind: ReferenceKind::Heuristic,
            },
        ))
    }

    /// A full URL that is an issue link: one a pattern's template produces, or an issue or
    /// pull request of a GitHub repository on the remote's host.
    fn reference_for_url(&self, url: &str) -> Option<Reference> {
        for link in self.patterns.of_url(url) {
            if let Some(reference) = template_reference(&link.url_template, url)
                && reference_part(reference, link.is_alphanumeric, Mode::Text) == Some(reference)
            {
                return Some(Reference {
                    key: format!("{}{reference}", link.key_prefix),
                    url: Some(link.url_for(reference)),
                    kind: ReferenceKind::Pattern,
                });
            }
        }
        let own = self.github.as_ref()?;
        let rest = url.split_once("://")?.1;
        let (host, path) = rest.split_once('/')?;
        if !host.eq_ignore_ascii_case(&own.host) {
            return None;
        }
        let mut parts = path.split(['/', '#', '?']);
        let (owner, repo, kind, number) =
            (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        // The same characters a short `owner/repo#N` reference may hold: what is pasted
        // into commit text is not trusted to be a well-formed address.
        if !is_github_owner(owner)
            || !is_github_repo_name(repo)
            || !matches!(kind, "issues" | "pull")
            || issue_number(number) != Some(number)
        {
            return None;
        }
        let mut reference = self.github_reference(own, Some((owner, repo)), number);
        if kind == "pull" {
            let issues = format!("/issues/{number}");
            reference.url = reference.url.and_then(|u| {
                u.strip_suffix(&issues)
                    .map(|base| format!("{base}/pull/{number}"))
            });
        }
        Some(reference)
    }
}

fn is_github_owner(owner: &str) -> bool {
    !owner.is_empty()
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn is_github_repo_name(repo: &str) -> bool {
    !repo.is_empty()
        && repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
}

/// Cuts `text` to at most `max_bytes`, ending on a word boundary so the cut never leaves part
/// of an issue key behind (`PROJ-1234` cut to `PROJ-12` would name another issue). Text that
/// fits comes back whole.
pub fn clip_at_word(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    match text[..end].rfind(char::is_whitespace) {
        Some(space) => text[..space].trim_end(),
        // One unbroken word longer than the limit: nothing of it is safe to keep.
        None => "",
    }
}

/// Collects the references of a review from its sources, highest priority first: branch name,
/// PR title, PR description, commit subjects, commit bodies. `commits` are `(subject, body)`
/// pairs, oldest first. `own_pr` is the review's own pull request number, which is not an
/// issue of the review.
pub fn collect_references(
    resolver: &LinkResolver,
    branch: &str,
    pr_title: Option<&str>,
    pr_description: Option<&str>,
    commits: &[(&str, &str)],
    own_pr: Option<u64>,
) -> Vec<IssueReference> {
    let own_pr_key = own_pr.map(|n| format!("#{n}"));
    let mut out: Vec<IssueReference> = Vec::new();
    // `keyword` is widened here to whatever ties the change to a reference.
    let mut add = |source: ReferenceSource, mut matches: Vec<ReferenceMatch>| {
        // Such a reference says more than one mentioned in passing.
        matches.sort_by_key(|m| !m.keyword);
        for m in matches {
            let named = m.keyword;
            let mut r = m.reference;
            if r.kind == ReferenceKind::GitHub && Some(&r.key) == own_pr_key.as_ref() {
                continue;
            }
            // Keys and links are shown in terminals and handed to browsers: whatever the
            // matchers let through, a key holds no control character and a link is http(s).
            if r.key.chars().any(char::is_control) {
                continue;
            }
            r.url = r.url.filter(|u| is_http_url(u));
            if let Some(existing) = out.iter_mut().find(|e| is_same_issue(e, &r)) {
                existing.named |= named;
                // A pattern knows how the key is written and where it leads; a guess does not.
                if existing.kind == ReferenceKind::Heuristic && r.kind == ReferenceKind::Pattern {
                    existing.kind = r.kind;
                    existing.key = r.key;
                    existing.url = r.url.take().or(existing.url.take());
                }
                if !existing.sources.contains(&source) {
                    existing.sources.push(source);
                }
                if existing.url.is_none() {
                    existing.url = r.url;
                }
            } else if out.len() < MAX_REFERENCES {
                out.push(IssueReference {
                    key: r.key,
                    url: r.url,
                    kind: r.kind,
                    sources: vec![source],
                    named,
                });
            }
        }
    };

    add(ReferenceSource::Branch, resolver.find_in_branch(branch));
    if let Some(title) = pr_title {
        add(ReferenceSource::PrTitle, resolver.find_in_text(title));
    }
    if let Some(description) = pr_description {
        add(
            ReferenceSource::PrDescription,
            resolver.find_in_text(description),
        );
    }
    for (subject, _) in commits {
        let mut found = resolver.find_in_text(subject);
        for m in &mut found {
            m.keyword |= heads_subject(subject, m);
        }
        add(ReferenceSource::CommitSubject, found);
    }
    for (_, body) in commits {
        add(ReferenceSource::CommitBody, resolver.find_in_text(body));
    }
    out
}

/// Whether `listed` is the issue `found` names. Keys are written in either case (`PROJ-12`,
/// `proj-12`); only the ids of a pattern can tell two issues apart by it.
fn is_same_issue(listed: &IssueReference, found: &Reference) -> bool {
    let both_of_patterns =
        listed.kind == ReferenceKind::Pattern && found.kind == ReferenceKind::Pattern;
    listed.key == found.key || !both_of_patterns && listed.key.eq_ignore_ascii_case(&found.key)
}

/// Whether the commit subject `subject` is headed by the issue tracker key `m`: `PROJ-1: …`,
/// `PROJ-1 …`, `[PROJ-1] …` or `feat(PROJ-1): …`. A GitHub number never is: hosts write
/// those into subjects themselves. A key that no pattern vouches for (`UTF-8`) is one only with
/// the punctuation.
fn heads_subject(subject: &str, m: &ReferenceMatch) -> bool {
    if m.is_url || m.reference.kind == ReferenceKind::GitHub {
        return false;
    }
    let (before, after) = (&subject[..m.range.start], &subject[m.range.end..]);
    match before.trim_start() {
        "" => {
            after.starts_with(':')
                || (m.reference.kind == ReferenceKind::Pattern
                    && (after.is_empty() || after.starts_with(char::is_whitespace)))
        }
        "[" => after.starts_with(']'),
        "(" => after.starts_with(')'),
        before => {
            // `type(scope): …`, `type(scope)!: …`
            let Some((kind, scope)) = before.split_once('(') else {
                return false;
            };
            let Some((rest, title)) = after.split_once(')') else {
                return false;
            };
            !kind.is_empty()
                && kind.chars().all(|c| c.is_alphanumeric() || c == '-')
                && !scope.contains(')')
                && !rest.contains('(')
                && title.strip_prefix('!').unwrap_or(title).starts_with(':')
        }
    }
}

/// The issue number of a `#37` key of the repository's own GitHub remote.
pub fn github_issue_number(key: &str) -> Option<u64> {
    let digits = key.strip_prefix('#')?;
    (issue_number(digits) == Some(digits))
        .then(|| digits.parse().ok())
        .flatten()
}

impl LinkResolver {
    /// The pull or merge request a commit message names, when it names one: the subject a
    /// host writes when it merges (`Merge pull request #123 from owner/branch`) and the one
    /// it writes when it squashes (`Title (#123)`).
    ///
    /// The whole message is read, so a host that writes the number in the body is found too.
    /// The reference is host-neutral: its key is the number as the repository writes it, and
    /// its link is built by the resolver's own link building from the remote it knows. This
    /// is the one place a commit message is read for a merge request, so another host's
    /// forms (`!123`, `See merge request group/project!123`) are added here without changing
    /// a caller.
    pub fn merge_request_reference(&self, message: &str) -> Option<Reference> {
        let number = merge_request_number(message)?;
        // Without a remote there is no host to claim: the form is not linked. (A host-neutral
        // reference kind arrives with the multi-provider work.)
        self.github()
            .map(|own| self.github_reference(own, None, &number))
    }
}

/// The number in a host's merge or squash message, from any line.
fn merge_request_number(message: &str) -> Option<String> {
    for line in message.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Merge pull request #")
            && let Some(number) = number_prefix(rest)
        {
            return Some(number);
        }
        // A squash subject ends with the pull request it came from: `Title (#123)`.
        if let Some(rest) = line.strip_suffix(')')
            && let Some((_, number)) = rest.rsplit_once("(#")
            && let Some(number) = number_prefix(number)
        {
            return Some(number);
        }
    }
    None
}

/// A whole pull request number at the start of `text`.
fn number_prefix(text: &str) -> Option<String> {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() || digits.len() > 9 || digits.starts_with('0') {
        return None;
    }
    Some(digits)
}

/// Which provider can fetch the details of a reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueRoute {
    /// An issue or pull request number of the repository's own GitHub remote.
    GitHub,
    /// A key of the configured Jira site.
    Atlassian,
    /// A link and nothing more: no provider knows this tracker.
    LinkOnly,
}

/// Decides where the details of a reference come from. `jira_host` is the host of the
/// configured Jira site, when one is configured by address.
///
/// A key matched by a pattern goes to Jira when the pattern's template points at that host.
/// When Jira is reached without an address (an MCP server), a pattern key goes there if it is
/// shaped like a Jira key. A `PROJ-123` key found without any pattern goes to Jira as before.
pub fn issue_route(
    resolver: &LinkResolver,
    key: &str,
    kind: ReferenceKind,
    jira_host: Option<&str>,
) -> IssueRoute {
    match kind {
        ReferenceKind::GitHub if github_issue_number(key).is_some() => IssueRoute::GitHub,
        ReferenceKind::GitHub => IssueRoute::LinkOnly,
        ReferenceKind::Heuristic => IssueRoute::Atlassian,
        ReferenceKind::Pattern => {
            let Some(link) = resolver.pattern_for_key(key) else {
                return IssueRoute::LinkOnly;
            };
            let to_jira = match jira_host {
                Some(host) => autolinks::template_host(&link.url_template)
                    .is_some_and(|h| h.eq_ignore_ascii_case(host)),
                None => is_jira_shaped(key),
            };
            if to_jira {
                IssueRoute::Atlassian
            } else {
                IssueRoute::LinkOnly
            }
        }
    }
}

/// Whether `key` is shaped like a Jira key (`PROJ-123`).
pub fn is_jira_shaped(key: &str) -> bool {
    jira_shaped_len(key.as_bytes()) == Some(key.len())
}

/// Whether `host` is GitHub: github.com, a `github.` host of GitHub Enterprise Server, or the
/// host the user configured as theirs.
pub fn is_github_host(host: &str, configured: Option<&str>) -> bool {
    let host = host.to_ascii_lowercase();
    host == "github.com"
        || host.starts_with("github.")
        || configured.is_some_and(|c| c.trim().trim_end_matches('/').eq_ignore_ascii_case(&host))
}

/// The command that opens `url` in the system browser, or `None` for anything but a plain
/// http(s) URL. The URL is passed as one argument and never through a shell.
pub fn open_url_command(url: &str) -> Option<(String, Vec<String>)> {
    if !is_http_url(url) {
        return None;
    }
    let (program, args): (&str, Vec<&str>) = if cfg!(target_os = "macos") {
        ("open", vec![url])
    } else if cfg!(target_os = "windows") {
        ("rundll32", vec!["url.dll,FileProtocolHandler", url])
    } else {
        ("xdg-open", vec![url])
    };
    Some((
        program.to_string(),
        args.into_iter().map(str::to_string).collect(),
    ))
}

/// Whether `url` is an http(s) URL without whitespace or control characters.
pub fn is_http_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// A prefix may follow anything but a letter or digit; one that starts with a symbol (`#`)
/// must also not follow itself or `&` (`&#39;`).
fn boundary_before(prev: Option<char>, first: char) -> bool {
    match prev {
        None => true,
        Some(c) if c.is_alphanumeric() => false,
        Some(c) => first.is_alphanumeric() || (c != first && c != '&'),
    }
}

/// Byte length of `prefix` at the start of `rest`: exact in text, ignoring case in a branch.
fn prefix_len_at(rest: &str, prefix: &str, mode: Mode) -> Option<usize> {
    match mode {
        Mode::Text => rest.starts_with(prefix).then_some(prefix.len()),
        Mode::Branch => {
            let mut chars = rest.char_indices();
            let mut end = 0;
            for want in prefix.chars() {
                let (at, got) = chars.next()?;
                if !got.to_lowercase().eq(want.to_lowercase()) {
                    return None;
                }
                end = at + got.len_utf8();
            }
            Some(end)
        }
    }
}

/// The reference at the start of `tail`: digits for a numeric pattern, letters and digits for
/// an alphanumeric one. It must hold a digit and must not run into a further letter or digit.
///
/// In text an alphanumeric reference may contain dashes, as on GitHub. A branch name uses
/// dashes between words, so there the reference ends at the first one
/// (`proj-1234-fix-login` is `1234`).
fn reference_part(tail: &str, alphanumeric: bool, mode: Mode) -> Option<&str> {
    let run = tail
        .bytes()
        .take(MAX_REFERENCE_CHARS + 1)
        .take_while(|b| {
            if alphanumeric {
                b.is_ascii_alphanumeric() || (*b == b'-' && mode == Mode::Text)
            } else {
                b.is_ascii_digit()
            }
        })
        .count();
    if run > MAX_REFERENCE_CHARS {
        // Longer than any reference: not read to its end.
        return None;
    }
    if tail[run..]
        .chars()
        .next()
        .is_some_and(char::is_alphanumeric)
    {
        return None;
    }
    let reference = tail[..run].trim_end_matches('-');
    (!reference.is_empty()
        && reference.len() <= MAX_REFERENCE_CHARS
        && reference.bytes().any(|b| b.is_ascii_digit()))
    .then_some(reference)
}

/// Digits of an issue number that is not followed by a letter or digit.
fn issue_number(tail: &str) -> Option<&str> {
    let digits = issue_number_prefix(tail)?;
    (!tail[digits.len()..]
        .chars()
        .next()
        .is_some_and(char::is_alphanumeric))
    .then_some(digits)
}

/// Leading digits that can be an issue number: 1 to 9 of them, not starting with zero.
fn issue_number_prefix(tail: &str) -> Option<&str> {
    let len = tail.bytes().take(10).take_while(u8::is_ascii_digit).count();
    ((1..=9).contains(&len) && !tail.starts_with('0')).then(|| &tail[..len])
}

/// Length of a `PROJ-123` shaped key at the start of `bytes`: 2 to 10 uppercase letters or
/// digits with at least one letter, a dash, 1 to 8 digits, then no letter or digit.
fn jira_shaped_len(bytes: &[u8]) -> Option<usize> {
    if !bytes.first()?.is_ascii_uppercase() {
        return None;
    }
    let prefix = bytes
        .iter()
        .take(11)
        .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        .count();
    if !(2..=10).contains(&prefix) || bytes.get(prefix) != Some(&b'-') {
        return None;
    }
    let digits = bytes[prefix + 1..]
        .iter()
        .take(9)
        .take_while(|b| b.is_ascii_digit())
        .count();
    let end = prefix + 1 + digits;
    ((1..=8).contains(&digits) && !bytes.get(end).is_some_and(u8::is_ascii_alphanumeric))
        .then_some(end)
}

/// The byte ranges of the http(s) URLs written out in plain text, in order. A URL ends at
/// whitespace or closing punctuation and does not start inside a word.
pub fn urls_in_text(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(found) = text[at..].find(['h', 'H']) {
        let start = at + found;
        let prev = text[..start].chars().next_back();
        match url_at(&text[start..], prev) {
            Some(url) => {
                out.push(start..start + url.len());
                at = start + url.len();
            }
            None => at = start + 1,
        }
    }
    out
}

/// A URL at the start of `rest`, up to whitespace or closing punctuation.
fn url_at(rest: &str, prev: Option<char>) -> Option<&str> {
    if prev.is_some_and(char::is_alphanumeric) {
        return None;
    }
    let scheme = ["https://", "http://"].into_iter().find(|s| {
        rest.len() >= s.len()
            && rest.is_char_boundary(s.len())
            && rest[..s.len()].eq_ignore_ascii_case(s)
    })?;
    // A control character ends a URL as whitespace does: nothing after it is part of one.
    let end = rest
        .find(|c: char| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '<' | '>' | '"' | '\'' | '`' | ')' | ']')
        })
        .unwrap_or(rest.len());
    let url = rest[..end].trim_end_matches(['.', ',', ';', ':', '!', '?']);
    (url.len() > scheme.len()).then_some(url)
}

/// What a template has before and after its placeholder; `None` when it has several.
fn template_parts(template: &str) -> Option<(&str, &str)> {
    let (before, after) = template.split_once(autolinks::NUM)?;
    (!after.contains(autolinks::NUM)).then_some((before, after))
}

/// The reference `url` carries when it is what `template` produces. Only templates with one
/// placeholder are matched.
fn template_reference<'a>(template: &str, url: &'a str) -> Option<&'a str> {
    let (before, after) = template_parts(template)?;
    url.strip_prefix(before)?.strip_suffix(after)
}

/// Whether the text before a reference ends in a keyword that ties a change to an issue:
/// `Fixes #37`, `Closes: PROJ-12`, `Refs PROJ-12`.
fn keyword_before(before: &str) -> bool {
    const KEYWORDS: [&str; 12] = [
        "fix",
        "fixes",
        "fixed",
        "close",
        "closes",
        "closed",
        "resolve",
        "resolves",
        "resolved",
        "ref",
        "refs",
        "references",
    ];
    let trimmed = before.trim_end_matches([' ', '\t']);
    if trimmed.len() == before.len() && !before.ends_with(':') {
        // A keyword is a word of its own: something must separate it from the reference.
        return false;
    }
    let trimmed = trimmed.strip_suffix(':').unwrap_or(trimmed);
    let word_start = trimmed
        .char_indices()
        .rev()
        .find(|(_, c)| !c.is_alphabetic())
        .map_or(0, |(i, c)| i + c.len_utf8());
    let word = &trimmed[word_start..];
    KEYWORDS.iter().any(|k| word.eq_ignore_ascii_case(k))
}

/// Byte ranges of a Markdown line that must stay as written: inline code, links and images,
/// and autolinks in angle brackets.
fn markdown_protected_ranges(line: &str) -> Vec<Range<usize>> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'`' => {
                let ticks = bytes[i..].iter().take_while(|b| **b == b'`').count();
                let fence = &line[i..i + ticks];
                match line[i + ticks..].find(fence) {
                    Some(close) => {
                        let end = i + ticks + close + ticks;
                        out.push(i..end);
                        i = end;
                    }
                    None => i += ticks,
                }
            }
            b'[' => {
                let end = line[i..]
                    .find(']')
                    .map(|close| i + close + 1)
                    .and_then(|after| {
                        let (open, shut) = match bytes.get(after)? {
                            b'(' => (b'(', b')'),
                            b'[' => (b'[', b']'),
                            _ => return None,
                        };
                        let mut depth = 0usize;
                        for (offset, b) in bytes[after..].iter().enumerate() {
                            if *b == open {
                                depth += 1;
                            } else if *b == shut {
                                depth -= 1;
                                if depth == 0 {
                                    return Some(after + offset + 1);
                                }
                            }
                        }
                        None
                    });
                match end {
                    Some(end) => {
                        out.push(i..end);
                        i = end;
                    }
                    None => i += 1,
                }
            }
            b'<' => match line[i..].find('>') {
                Some(close) if !line[i..i + close].contains(' ') => {
                    out.push(i..i + close + 1);
                    i += close + 1;
                }
                _ => i += 1,
            },
            _ => i += 1,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::slice;

    use super::*;
    use crate::autolinks::link;
    use crate::issue_links::{HostPatterns, HostSide, IssueLinksConfig};

    fn github() -> GitHubRepoRef {
        GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            repo: "widgets".into(),
        }
    }

    fn proj_pattern() -> Autolink {
        link("PROJ-", "https://jira.example.com/browse/PROJ-<num>", false)
    }

    fn resolver() -> LinkResolver {
        LinkResolver::new(vec![proj_pattern()], Some(github()))
    }

    fn keys(matches: &[ReferenceMatch]) -> Vec<&str> {
        matches.iter().map(|m| m.reference.key.as_str()).collect()
    }

    #[test]
    fn a_branch_matches_prefixes_ignoring_case() {
        let r = resolver();
        let found = r.find_in_branch("feature/proj-1234-fix-login");
        assert_eq!(keys(&found), ["PROJ-1234"]);
        assert_eq!(
            found[0].reference.url.as_deref(),
            Some("https://jira.example.com/browse/PROJ-1234")
        );
        assert_eq!(found[0].range, 8..17);
        assert_eq!(keys(&r.find_in_branch("feat/PROJ-7_tidy")), ["PROJ-7"]);
        // Not at a word start, and not a number.
        assert!(r.find_in_branch("feat/subproj-12").is_empty());
        assert!(r.find_in_branch("feat/proj-fix-login").is_empty());
    }

    #[test]
    fn text_matches_prefixes_exactly() {
        let r = resolver();
        assert_eq!(
            keys(&r.find_in_text("Fix login (PROJ-1234).")),
            ["PROJ-1234"]
        );
        assert!(r.find_in_text("see proj-1234").is_empty());
        assert!(r.find_in_text("XPROJ-1234 and PROJ-12ab").is_empty());
    }

    #[test]
    fn an_alphanumeric_reference_ends_at_a_dash_in_a_branch_only() {
        let r = LinkResolver::new(vec![link("T-", "https://t.example.com/<num>", true)], None);
        assert_eq!(keys(&r.find_in_branch("fix/t-12ab-crash")), ["T-12ab"]);
        assert_eq!(keys(&r.find_in_text("T-12ab-9 broke")), ["T-12ab-9"]);
        assert_eq!(keys(&r.find_in_text("T-12- then")), ["T-12"]);
        // A reference needs a digit: a word after the prefix is not an issue.
        assert!(r.find_in_text("T-shirt sizes").is_empty());
        assert!(r.find_in_branch("fix/t-shirt").is_empty());
    }

    #[test]
    fn the_longest_prefix_wins() {
        let r = LinkResolver::new(
            vec![
                link("PROJ-", "https://a.example.com/<num>", true),
                link("PROJ-X-", "https://b.example.com/<num>", false),
            ],
            None,
        );
        let found = r.find_in_text("PROJ-X-12 and PROJ-9");
        assert_eq!(keys(&found), ["PROJ-X-12", "PROJ-9"]);
        assert_eq!(
            found[0].reference.url.as_deref(),
            Some("https://b.example.com/12")
        );
    }

    #[test]
    fn github_references_need_no_configuration() {
        let r = LinkResolver::new(Vec::new(), Some(github()));
        let found = r.find_in_text("Fixes #37, GH-38, gh-39, acme/widgets#40 and other/repo#41.");
        assert_eq!(keys(&found), ["#37", "#38", "#39", "#40", "other/repo#41"]);
        assert_eq!(
            found[0].reference.url.as_deref(),
            Some("https://github.com/acme/widgets/issues/37")
        );
        assert_eq!(
            found[4].reference.url.as_deref(),
            Some("https://github.com/other/repo/issues/41")
        );
        assert!(found[0].keyword);
        assert!(!found[1].keyword);
        assert!(
            found
                .iter()
                .all(|m| m.reference.kind == ReferenceKind::GitHub)
        );
    }

    #[test]
    fn github_references_have_boundaries() {
        let r = LinkResolver::new(Vec::new(), Some(github()));
        for text in [
            "color #fff",
            "abc#12",
            "&#39;",
            "##12",
            "#12abc",
            "#0",
            "#1234567890",
            "page/#12",
            "mgh-12",
        ] {
            assert!(r.find_in_text(text).is_empty(), "{text}");
        }
        assert_eq!(keys(&r.find_in_text("(#12)")), ["#12"]);
        assert_eq!(keys(&r.find_in_text("#12: title")), ["#12"]);
    }

    #[test]
    fn a_leading_branch_number_is_a_github_reference() {
        let r = LinkResolver::new(Vec::new(), Some(github()));
        assert_eq!(keys(&r.find_in_branch("37-render-images")), ["#37"]);
        assert_eq!(keys(&r.find_in_branch("feat/37_render")), ["#37"]);
        assert_eq!(keys(&r.find_in_branch("fix/gh-12-crash")), ["#12"]);
        for branch in [
            "release/2026-12",
            "v2-rewrite",
            "feat/x-37-y",
            "37",
            "12345678-x",
        ] {
            assert!(r.find_in_branch(branch).is_empty(), "{branch}");
        }
    }

    #[test]
    fn without_a_github_remote_a_number_is_not_a_reference() {
        let r = LinkResolver::new(Vec::new(), None);
        assert!(
            r.find_in_text("Fixes #37 and gh-38, acme/widgets#4")
                .is_empty()
        );
        assert!(r.find_in_branch("37-render-images").is_empty());
    }

    #[test]
    fn issue_urls_are_references() {
        let r = resolver();
        let found = r.find_in_text(
            "See https://github.com/acme/widgets/issues/37, \
             https://github.com/acme/widgets/pull/38#discussion_r1 and \
             https://jira.example.com/browse/PROJ-55. Not https://example.com/PROJ-56 \
             or https://gitlab.com/acme/widgets/issues/9",
        );
        assert_eq!(keys(&found), ["#37", "#38", "PROJ-55"]);
        assert!(found.iter().all(|m| m.is_url));
        assert_eq!(
            found[1].reference.url.as_deref(),
            Some("https://github.com/acme/widgets/pull/38")
        );
        assert_eq!(found[2].reference.kind, ReferenceKind::Pattern);
    }

    #[test]
    fn with_patterns_only_configured_prefixes_count() {
        let r = resolver();
        assert!(r.find_in_text("Decode UTF-8 and SHA-256 input").is_empty());
        assert_eq!(keys(&r.find_in_text("PROJ-1: decode UTF-8")), ["PROJ-1"]);
    }

    #[test]
    fn without_patterns_the_jira_shape_still_counts() {
        let r = LinkResolver::new(Vec::new(), None);
        let found = r.find_in_text("feat/PROJ-123-fix-auth-and-ENG2-45_not_a-1_or_ABC-999");
        assert_eq!(keys(&found), ["PROJ-123", "ENG2-45", "ABC-999"]);
        assert!(found.iter().all(|m| m.reference.url.is_none()));
        assert!(
            found
                .iter()
                .all(|m| m.reference.kind == ReferenceKind::Heuristic)
        );
        assert!(r.find_in_text("feat/proj-123 fooBAR-99 A-1").is_empty());
        // The shape's limits: 2 to 10 letters or digits, a dash, 1 to 8 digits.
        assert_eq!(
            keys(&r.find_in_text("PROJ-1 x ENG-22")),
            ["PROJ-1", "ENG-22"]
        );
        assert_eq!(keys(&r.find_in_text("UTF-8")), ["UTF-8"]);
        assert_eq!(keys(&r.find_in_text("A1-2 B2B-3")), ["A1-2", "B2B-3"]);
        for text in ["AB-123456789", "A-1", "ABCDEFGHIJK-1", "xAB-1", "AB-1x"] {
            assert!(r.find_in_text(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn only_patterns_of_the_repository_end_the_guess() {
        let unrelated = link("TICKET-", "https://t.example.com/<num>", false);
        let read = |link: &Autolink| {
            HostSide::Read(HostPatterns {
                links: vec![link.clone()],
                ..HostPatterns::default()
            })
        };
        let of = |own: &[Autolink], host: HostSide, all: &[Autolink]| {
            let mut config = IssueLinksConfig::default();
            config.import(all, false).unwrap();
            let links = IssueLinks {
                repository: own.to_vec(),
                host,
                all: config,
            };
            LinkResolver::of(&links, None)
        };
        let found = |r: &LinkResolver| {
            let found = r.find_in_text("PROJ-12 and TICKET-3").into_iter();
            let found = found.map(|m| (m.reference.key, m.reference.url));
            found.collect::<Vec<_>>()
        };
        let ticket = (
            "TICKET-3".to_string(),
            Some("https://t.example.com/3".into()),
        );
        let guessed = [("PROJ-12".to_string(), None), ticket.clone()];
        let own = slice::from_ref(&unrelated);
        assert_eq!(found(&of(&[], read(&unrelated), &[])), guessed);
        assert_eq!(found(&of(&[], HostSide::NoHost, own)), guessed);
        assert_eq!(
            found(&of(own, HostSide::NoHost, &[])),
            slice::from_ref(&ticket)
        );
        // One of its own that cannot be used says nothing.
        let broken = link("NO-", "ftp://t.example.com/<num>", false);
        assert_eq!(found(&of(&[broken], HostSide::NoHost, own)), guessed);

        // Where a pattern matches there is no guess, whatever source it has.
        let linked = [(
            "PROJ-12".to_string(),
            Some("https://jira.example.com/browse/PROJ-12".into()),
        )];
        for r in [
            of(&[], read(&proj_pattern()), &[]),
            of(&[], HostSide::NoHost, &[proj_pattern()]),
        ] {
            assert_eq!(found(&r)[..1], linked);
            assert_eq!(
                r.find_in_branch("feature/PROJ-12-links")[0].reference.kind,
                ReferenceKind::Pattern
            );
        }
    }

    #[test]
    fn a_key_written_in_another_case_is_the_same_issue() {
        let mut config = IssueLinksConfig::default();
        let pattern = link("proj-", "https://jira.example.com/browse/<num>", false);
        config.import(&[pattern], false).unwrap();
        let links = IssueLinks {
            all: config,
            ..IssueLinks::default()
        };
        let r = LinkResolver::of(&links, Some(github()));
        let listed = |branch: &str, commits: &[(&str, &str)]| {
            let found = collect_references(&r, branch, None, None, commits, None).into_iter();
            let found = found.map(|f| (f.key, f.url, f.kind, f.sources));
            found.collect::<Vec<_>>()
        };
        let both = vec![ReferenceSource::Branch, ReferenceSource::CommitSubject];
        let url = Some("https://jira.example.com/browse/12".to_string());
        let one = ("proj-12".to_string(), url.clone(), ReferenceKind::Pattern);
        assert_eq!(
            listed("feature/PROJ-12-links", &[("PROJ-12: add links", "")]),
            [(one.0.clone(), one.1.clone(), one.2, both)]
        );
        // The guess came first: the pattern still says what the key is and where it leads.
        assert_eq!(
            listed("main", &[("PROJ-12: add links", "Refs proj-12")]),
            [(
                one.0,
                one.1,
                one.2,
                vec![ReferenceSource::CommitSubject, ReferenceSource::CommitBody]
            )]
        );
        let other = listed("main", &[("See Acme/Lib#3", "and acme/lib#3")]);
        assert_eq!(other.len(), 1, "{other:?}");

        // What a pattern takes letters for can tell one issue from another by their case.
        let r = LinkResolver::new(vec![link("TK-", "https://t.example.com/<num>", true)], None);
        let commits = [("TK-aB1", "TK-Ab1")];
        let found = collect_references(&r, "main", None, None, &commits, None);
        assert_eq!(found.len(), 2, "{found:?}");
    }

    /// Patterns are found through an index; this compares it with trying each of them.
    #[test]
    fn a_pattern_is_found_as_if_each_was_tried_in_turn() {
        let prefixes = [
            "PROJ-",
            "PROJ-X-",
            "PROJ-X",
            "proj-",
            "P",
            "#",
            "GH-",
            "É-",
            "éa-",
            "İ-",
            "ß",
            "ſ-",
            "S-",
            "K-",
            "\u{212a}-",
            "A",
            "AB",
            "ABC-",
            "日本-",
            "日-",
            "7-",
            "$",
        ];
        let template = |at: usize| match at % 4 {
            0 => format!("https://t.example.com/{at}/<num>"),
            1 => "https://t.example.com/<num>/x".to_string(),
            2 => format!("https://t.example.com/<num>?p={at}"),
            _ => format!("https://t.example.com/{at}/<num>/<num>"),
        };
        let links: Vec<Autolink> = prefixes
            .iter()
            .enumerate()
            .map(|(at, prefix)| link(prefix, &template(at), at % 2 == 0))
            .collect();
        let r = LinkResolver::new(links, None);
        let mut texts: Vec<String> = Vec::new();
        for prefix in prefixes {
            for text in [
                prefix.to_string(),
                prefix.to_lowercase(),
                prefix.to_uppercase(),
            ] {
                texts.extend(["12", "x1", "-1", ""].map(|rest| format!("{text}{rest}")));
            }
        }
        for text in &texts {
            for mode in [Mode::Text, Mode::Branch] {
                let slow = r.patterns().iter().find_map(|link| {
                    let len = prefix_len_at(text, &link.key_prefix, mode)?;
                    let part = reference_part(&text[len..], link.is_alphanumeric, mode)?;
                    Some((len + part.len(), format!("{}{part}", link.key_prefix)))
                });
                let fast = r.pattern_at(text, None, mode).map(|(len, r)| (len, r.key));
                assert_eq!(fast, slow, "{text:?}");
            }
        }
        for at in 0..prefixes.len() {
            let url = template(at).replace(autolinks::NUM, "12");
            let slow = r.patterns().iter().find_map(|link| {
                let part = template_reference(&link.url_template, &url)?;
                (reference_part(part, link.is_alphanumeric, Mode::Text) == Some(part))
                    .then(|| format!("{}{part}", link.key_prefix))
            });
            assert_eq!(r.reference_for_url(&url).map(|r| r.key), slow, "{url}");
        }
    }

    #[test]
    fn control_characters_in_commit_text_never_reach_a_key_or_a_link() {
        let r = resolver();
        // An "issue address" carrying a terminal escape sequence, as a hostile commit might.
        let hostile = "See https://github.com/\x1b]0;pwned\x07/x/issues/1 and \
                       https://github.com/acme/wid\x1bgets/issues/2 and \
                       https://github.com/ac me/widgets/issues/3";
        assert!(
            r.find_in_text(hostile).is_empty(),
            "{:?}",
            r.find_in_text(hostile)
        );
        let refs = collect_references(&r, "main", None, None, &[("x", hostile)], None);
        assert!(refs.is_empty(), "{refs:?}");
        for segment in r.segments(hostile) {
            assert_eq!(segment.url, None);
        }
        // A well-formed address still resolves, and `issues` as a name is not rewritten.
        let ok = r.find_in_text("https://github.com/issues/issues/pull/9");
        assert_eq!(keys(&ok), ["issues/issues#9"]);
        assert_eq!(
            ok[0].reference.url.as_deref(),
            Some("https://github.com/issues/issues/pull/9")
        );
    }

    #[test]
    fn text_is_cut_on_a_word_boundary() {
        assert_eq!(clip_at_word("short", 10), "short");
        assert_eq!(clip_at_word("fixes PROJ-1234 today", 13), "fixes");
        assert_eq!(clip_at_word("fixes PROJ-1234 today", 15), "fixes");
        assert_eq!(clip_at_word("fixes PROJ-1234 today", 16), "fixes PROJ-1234");
        assert_eq!(clip_at_word("PROJ-1234", 7), "");
        assert_eq!(clip_at_word("héllo wörld", 8), "héllo");
        // Whatever survives the cut names the same issues as the full text.
        let r = resolver();
        let text = "See PROJ-1234 and #5678 for details";
        for max in 0..text.len() {
            for found in r.find_in_text(clip_at_word(text, max)) {
                assert!(
                    ["PROJ-1234", "#5678"].contains(&found.reference.key.as_str()),
                    "cut at {max}: {}",
                    found.reference.key
                );
            }
        }
    }

    #[test]
    fn a_heuristic_key_links_only_when_its_url_is_known() {
        let mut r = LinkResolver::new(Vec::new(), None);
        assert_eq!(r.segments("PROJ-1 done").len(), 1);
        r.remember_url("PROJ-1", "https://jira.example.com/browse/PROJ-1");
        r.remember_url("PROJ-2", "javascript:alert(1)");
        let segs = r.segments("PROJ-1 and PROJ-2 done");
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].text, "PROJ-1");
        assert_eq!(
            segs[0].url.as_deref(),
            Some("https://jira.example.com/browse/PROJ-1")
        );
        assert_eq!(segs[1].url, None);
    }

    #[test]
    fn keywords_mark_a_reference() {
        let r = resolver();
        let marked = |text: &str| r.find_in_text(text)[0].keyword;
        assert!(marked("Fixes #37"));
        assert!(marked("closes: #37"));
        assert!(marked("Resolved PROJ-1"));
        assert!(marked("Refs: PROJ-1"));
        assert!(marked("this fixes  #37"));
        assert!(marked("é fixes #37"));
        assert!(!marked("éfixes #37"));
        assert!(!marked("prefixes #37"));
        assert!(!marked("Fixes(#37)"));
        assert!(!marked("about #37"));
    }

    #[test]
    fn sources_are_collected_in_priority_order() {
        let r = resolver();
        let refs = collect_references(
            &r,
            "feature/proj-1234-fix-login",
            Some("Fix login (#42)"),
            Some("Mentions PROJ-9.\n\nCloses #37 and relates to PROJ-1234."),
            &[
                ("PROJ-1234: fix login", "Refs: PROJ-77\nSee #37"),
                ("tidy UTF-8 handling (#5)", ""),
            ],
            Some(42),
        );
        let listed: Vec<(&str, Vec<ReferenceSource>)> = refs
            .iter()
            .map(|r| (r.key.as_str(), r.sources.clone()))
            .collect();
        use ReferenceSource::*;
        assert_eq!(
            listed,
            vec![
                ("PROJ-1234", vec![Branch, PrDescription, CommitSubject]),
                // After a keyword, so ahead of PROJ-9 from the same source.
                ("#37", vec![PrDescription, CommitBody]),
                ("PROJ-9", vec![PrDescription]),
                ("#5", vec![CommitSubject]),
                ("PROJ-77", vec![CommitBody]),
            ]
        );
        assert_eq!(
            refs[0].sources_label(),
            "branch name, PR description, commit subject"
        );
    }

    #[test]
    fn the_primary_issue_follows_priority_unless_pinned_or_cleared() {
        let r = resolver();
        let refs = collect_references(
            &r,
            "feature/proj-1234-fix-login",
            None,
            None,
            &[("x", "Fixes #37")],
            None,
        );
        let auto = primary_issue(&refs, &IssuePin::Auto, &r).unwrap();
        assert_eq!(auto.key, "PROJ-1234");
        assert_eq!(auto.origin_label(), "from the branch name");

        let pinned = primary_issue(&refs, &IssuePin::Pinned("#37".into()), &r).unwrap();
        assert_eq!(pinned.key, "#37");
        assert!(pinned.pinned);
        assert_eq!(pinned.sources, vec![ReferenceSource::CommitBody]);
        assert_eq!(pinned.origin_label(), "pinned by you");

        // A pinned key that appears nowhere still gets its link from the patterns.
        let other = primary_issue(&refs, &IssuePin::Pinned("proj-5".into()), &r).unwrap();
        assert_eq!(other.key, "PROJ-5");
        assert_eq!(
            other.url.as_deref(),
            Some("https://jira.example.com/browse/PROJ-5")
        );
        let unknown = primary_issue(&refs, &IssuePin::Pinned("WHAT-1".into()), &r).unwrap();
        assert_eq!((unknown.key.as_str(), unknown.url), ("WHAT-1", None));

        assert_eq!(primary_issue(&refs, &IssuePin::Cleared, &r), None);
        assert_eq!(primary_issue(&[], &IssuePin::Auto, &r), None);
    }

    #[test]
    fn a_commit_message_names_the_issue_only_with_a_word() {
        let r = resolver();
        let primary = |commits: &[(&str, &str)]| {
            let refs = collect_references(&r, "tidy-up", None, None, commits, None);
            (
                refs.len(),
                primary_issue(&refs, &IssuePin::Auto, &r).map(|p| p.key),
            )
        };
        // The pull request a squash merge or a merge came from is not an issue.
        assert_eq!(primary(&[("feat: new pane (#177)", "")]), (1, None));
        assert_eq!(
            primary(&[("Merge pull request #177 from acme/pane", "")]),
            (1, None)
        );
        // Neither is a key somebody mentions.
        assert_eq!(primary(&[("like PROJ-9 did", "See #37")]), (2, None));
        // A word that says so makes it one, also when others were mentioned before it.
        assert_eq!(
            primary(&[("feat: new pane (#177)", "Fixes #12")]),
            (2, Some("#12".to_string()))
        );
        // An issue tracker's key at the head of a subject, or as its scope, is one.
        for subject in [
            "PROJ-9: harden auth",
            "PROJ-9 harden auth",
            "[PROJ-9] harden auth",
            "feat(PROJ-9): harden auth",
            "feat(auth/PROJ-9)!: harden auth",
        ] {
            let found = primary(&[(subject, "")]);
            assert_eq!(found, (1, Some("PROJ-9".to_string())), "{subject}");
        }
        for subject in [
            "revert(auth): undo (PROJ-9): again",
            "harden auth (PROJ-9)",
            "as (PROJ-9) said: harden auth",
            "#37: harden auth",
            "[#37] harden auth",
            "feat(#37): harden auth",
        ] {
            assert_eq!(primary(&[(subject, "")]), (1, None), "{subject}");
        }
        // Without a pattern the punctuation has to say it: `UTF-8` is no key.
        let guess = LinkResolver::new(Vec::new(), None);
        for (subject, named) in [("UTF-8 names", false), ("PROJ-9: names", true)] {
            let refs = collect_references(&guess, "tidy", None, None, &[(subject, "")], None);
            assert_eq!(refs[0].can_be_primary(), named, "{subject}");
        }
        // The same key mentioned first and named later is one reference that is named.
        assert_eq!(
            primary(&[("PROJ-9 again", ""), ("done", "Refs: PROJ-9")]),
            (1, Some("PROJ-9".to_string()))
        );
        // A pull request that mentions an issue is enough.
        let refs = collect_references(
            &r,
            "tidy-up",
            Some("New pane for PROJ-4"),
            None,
            &[("x", "Fixes #12")],
            None,
        );
        assert_eq!(
            primary_issue(&refs, &IssuePin::Auto, &r).map(|p| p.key),
            Some("PROJ-4".to_string())
        );
        assert!(!refs[0].only_in_commits());
        assert!(refs[1].only_in_commits());
    }

    #[test]
    fn an_invalid_stored_pattern_never_links() {
        let r = LinkResolver::new(
            vec![
                link("BAD-", "javascript:alert(<num>)", false),
                proj_pattern(),
            ],
            None,
        );
        assert_eq!(r.patterns().len(), 1);
        assert_eq!(keys(&r.find_in_text("BAD-1 PROJ-2")), ["PROJ-2"]);
    }

    #[test]
    fn segments_split_text_into_links() {
        let r = resolver();
        let segs = r.segments("Fix PROJ-12 (see #3)");
        let shown: Vec<(&str, Option<&str>)> =
            segs.iter().map(|s| (s.text, s.url.as_deref())).collect();
        assert_eq!(
            shown,
            vec![
                ("Fix ", None),
                ("PROJ-12", Some("https://jira.example.com/browse/PROJ-12")),
                (" (see ", None),
                ("#3", Some("https://github.com/acme/widgets/issues/3")),
                (")", None),
            ]
        );
        assert_eq!(r.segments("nothing here").len(), 1);
        assert_eq!(r.segments("").len(), 1);
    }

    #[test]
    fn a_scan_reads_a_bounded_stretch_of_text() {
        let r = resolver();
        // The longest names GitHub allows still match; anything longer is not a name.
        let owner = "o".repeat(39);
        let repo = "r".repeat(100);
        assert_eq!(
            keys(&r.find_in_text(&format!("see {owner}/{repo}#7"))),
            [format!("{owner}/{repo}#7")]
        );
        assert!(r.find_in_text(&format!("see o{owner}/{repo}#7")).is_empty());
        assert!(r.find_in_text(&format!("see {owner}/r{repo}#7")).is_empty());
        // Runs that look like the start of a reference at every character are read once,
        // not once per character.
        let started = std::time::Instant::now();
        for unit in ["-", "-b", "PROJ-", "A-", "#1", "/"] {
            let text = format!("a{}", unit.repeat(200_000 / unit.len()));
            let _ = r.find_in_text(&text);
            let _ = r.links_in_text(&text);
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn links_in_text_are_the_references_and_every_written_url() {
        let r = resolver();
        let text = "Fix PROJ-12, see https://example.com/a?b=1. and \
                    https://github.com/acme/widgets/pull/7 (ENG-9 has no link)";
        let links = r.links_in_text(text);
        let found: Vec<(&str, &str, bool)> = links
            .iter()
            .map(|l| (&text[l.range.clone()], l.url.as_str(), l.is_url))
            .collect();
        assert_eq!(
            found,
            vec![
                ("PROJ-12", "https://jira.example.com/browse/PROJ-12", false),
                (
                    "https://example.com/a?b=1",
                    "https://example.com/a?b=1",
                    true
                ),
                (
                    "https://github.com/acme/widgets/pull/7",
                    "https://github.com/acme/widgets/pull/7",
                    true
                ),
            ]
        );
        assert!(r.links_in_text("nothing here").is_empty());
    }

    #[test]
    fn markdown_is_linked_outside_code_and_links() {
        let r = resolver();
        let md = "Fixes #3 and PROJ-12.\n\
                  `PROJ-13` and [PROJ-14](https://x.example) stay, <https://x.example/#5> too.\n\
                  ```\nPROJ-15\n```\n\
                  \x20   PROJ-16 indented\n\
                  https://github.com/acme/widgets/issues/7 stays, héllo #8 links.\n";
        let out = r.linkify_markdown(md);
        assert_eq!(
            out,
            "Fixes [#3](https://github.com/acme/widgets/issues/3) and \
             [PROJ-12](https://jira.example.com/browse/PROJ-12).\n\
             `PROJ-13` and [PROJ-14](https://x.example) stay, <https://x.example/#5> too.\n\
             ```\nPROJ-15\n```\n\
             \x20   PROJ-16 indented\n\
             https://github.com/acme/widgets/issues/7 stays, héllo \
             [#8](https://github.com/acme/widgets/issues/8) links.\n"
        );
        assert_eq!(r.linkify_markdown("plain"), "plain");
    }

    #[test]
    fn details_come_from_the_provider_a_reference_belongs_to() {
        let r = LinkResolver::new(
            vec![
                proj_pattern(),
                link("T-", "https://tickets.example.com/<num>", true),
            ],
            Some(github()),
        );
        let jira = Some("jira.example.com");
        use IssueRoute::{Atlassian, LinkOnly};
        use ReferenceKind::{Heuristic, Pattern};
        let gh = ReferenceKind::GitHub;
        assert_eq!(issue_route(&r, "#37", gh, jira), IssueRoute::GitHub);
        assert_eq!(issue_route(&r, "other/repo#37", gh, jira), LinkOnly);
        assert_eq!(issue_route(&r, "PROJ-12", Pattern, jira), Atlassian);
        assert_eq!(issue_route(&r, "T-12", Pattern, jira), LinkOnly);
        assert_eq!(
            issue_route(&r, "PROJ-12", Pattern, Some("other.example.com")),
            LinkOnly
        );
        // Jira behind an MCP server has no address to compare: the key's shape decides.
        assert_eq!(issue_route(&r, "PROJ-12", Pattern, None), Atlassian);
        assert_eq!(issue_route(&r, "T-12ab", Pattern, None), LinkOnly);
        assert_eq!(issue_route(&r, "ENG-1", Heuristic, None), Atlassian);
        assert_eq!(issue_route(&r, "GONE-1", Pattern, jira), LinkOnly);
    }

    #[test]
    fn only_http_urls_are_opened() {
        let (_, args) = open_url_command("https://x.example/a?b=1&c=2").unwrap();
        assert_eq!(args.last().unwrap(), "https://x.example/a?b=1&c=2");
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://x.example/a b",
            "",
        ] {
            assert_eq!(open_url_command(bad), None, "{bad}");
        }
    }

    #[test]
    fn github_hosts_are_recognised() {
        assert!(is_github_host("github.com", None));
        assert!(is_github_host("GitHub.corp.example.com", None));
        assert!(is_github_host(
            "git.corp.example.com",
            Some("git.corp.example.com")
        ));
        assert!(!is_github_host("gitlab.com", None));
        assert!(!is_github_host(
            "git.corp.example.com",
            Some("other.example.com")
        ));
        assert_eq!(github_issue_number("#37"), Some(37));
        assert_eq!(github_issue_number("acme/widgets#37"), None);
        assert_eq!(github_issue_number("PROJ-37"), None);
    }
}
