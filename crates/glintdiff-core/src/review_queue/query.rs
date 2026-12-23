//! The Review Queue's view query language: parsing, the three-valued evaluator and the
//! planner that decides what a view fetches from a host.
//!
//! Terms are separated by whitespace and combined with AND. A leading `-` negates a term and
//! a value with spaces is quoted. A fact that is not known is [`Tri::Unknown`], so a row whose
//! facts could not be fetched stays visible instead of being hidden by a filter.

use std::fmt;

use crate::review_queue::text::clipped_line;
use crate::review_queue::{
    CiRollup, Known, QueueItem, QueueRow, Reviewer, ThreadCount, changed_since_opened,
    viewer_involvement,
};

/// The parsed form of a view query.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewQuery {
    /// The text it was parsed from, so a planner error can name a span.
    text: String,
    terms: Vec<Term>,
    sort: (SortKey, bool),
    /// The text has a `sort:` term; without one, `sort` is the default.
    sort_named: bool,
}

/// A query that could not be parsed, with the byte span of the offending term in the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryError {
    pub start: usize,
    pub end: usize,
    pub message: String,
}

impl QueryError {
    fn new(start: usize, end: usize, message: impl Into<String>) -> Self {
        Self {
            start,
            end,
            message: message.into(),
        }
    }
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for QueryError {}

/// The three-valued answer of a term, or of the whole query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tri {
    Yes,
    No,
    Unknown,
}

impl Tri {
    fn of(value: bool) -> Self {
        if value { Self::Yes } else { Self::No }
    }

    fn not(self) -> Self {
        match self {
            Self::Yes => Self::No,
            Self::No => Self::Yes,
            Self::Unknown => Self::Unknown,
        }
    }
}

/// What a view lists: the shared involvement set, a host search of its own, or the rows the
/// queue already holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Involvement,
    Search(HostSearch),
    /// Every row of every listing the queue holds, each once, and no host is asked: a view
    /// of snoozed pull requests (`is:snoozed` with nothing else that lists), whose rows can
    /// come from any view.
    Held,
}

/// The terms a custom-search view sends to its host. The local pass still applies the whole
/// query, so the host only narrows what is fetched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostSearch {
    pub terms: Vec<HostTerm>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostTerm {
    pub negated: bool,
    pub kind: HostTermKind,
}

/// A term a custom-search view sends to its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostTermKind {
    Repo(String),
    Org(String),
    Author(UserRef),
    Assignee(UserRef),
    Label(String),
    Base(String),
    /// Whether the pull request is a draft (`is:draft` is `true`, `is:ready` is `false`).
    Draft(bool),
    ReviewRequestedMe,
    UserReviewRequestedMe,
    TeamReviewRequested(String),
    ReviewedByMe,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UserRef {
    Me,
    Login(String),
    App(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortKey {
    Updated,
    Created,
    Size,
    Repo,
}

/// One filter a term applies to a row.
#[derive(Clone, Debug, PartialEq)]
enum Filter {
    Bare(String),
    ReviewRequestedMe,
    UserReviewRequestedMe,
    TeamReviewRequested(String),
    ReviewedByMe,
    InQueue,
    Author(UserRef),
    Assignee(UserRef),
    Repo(String),
    Org(String),
    Label(String),
    Base(String),
    Draft(bool),
    Bot,
    /// `is:snoozed`: the reviewer snoozed the pull request here.
    Snoozed,
    /// `true` for `threads:resolved`, `false` for `threads:unresolved`.
    ThreadsResolved(bool),
    /// `true` for `re-review:yes`, `false` for `re-review:no`.
    ReReview(bool),
    Ci(CiRollup),
    Size(NumberRange),
    Files(NumberRange),
    Why(Why),
    Local(LocalKind),
}

#[derive(Clone, Debug, PartialEq)]
struct Term {
    filter: Filter,
    negated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum NumberRange {
    Less(u64),
    Greater(u64),
    Between(u64, u64),
}

impl NumberRange {
    fn contains(self, value: u64) -> bool {
        match self {
            Self::Less(limit) => value < limit,
            Self::Greater(limit) => value > limit,
            Self::Between(low, high) => (low..=high).contains(&value),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    Me,
    Team,
    CodeOwner,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LocalKind {
    Cloned,
    Started,
    Drafts,
    /// The pull request's head moved since its review was last opened here.
    Changed,
}

impl Filter {
    /// The host term this filter can be sent as, if any.
    fn host_kind(&self) -> Option<HostTermKind> {
        Some(match self {
            Self::Repo(path) => HostTermKind::Repo(path.clone()),
            Self::Org(owner) => HostTermKind::Org(owner.clone()),
            Self::Author(who) => HostTermKind::Author(who.clone()),
            Self::Assignee(who) => HostTermKind::Assignee(who.clone()),
            Self::Label(name) => HostTermKind::Label(name.clone()),
            Self::Base(branch) => HostTermKind::Base(branch.clone()),
            Self::Draft(draft) => HostTermKind::Draft(*draft),
            Self::ReviewRequestedMe => HostTermKind::ReviewRequestedMe,
            Self::UserReviewRequestedMe => HostTermKind::UserReviewRequestedMe,
            Self::TeamReviewRequested(team) => HostTermKind::TeamReviewRequested(team.clone()),
            Self::ReviewedByMe => HostTermKind::ReviewedByMe,
            _ => return None,
        })
    }

    fn evaluate(&self, row: &QueueRow, viewer: &str, snoozed: bool) -> Tri {
        let item = &row.item;
        match self {
            Self::Bare(text) => Tri::of(bare_matches(item, text)),
            Self::ReviewRequestedMe => Tri::of(item.involvement.review_requested),
            Self::UserReviewRequestedMe => {
                Tri::of(viewer_involvement(item, viewer).directly_requested)
            }
            Self::TeamReviewRequested(team) => Tri::of(item.requested.iter().any(|request| {
                matches!(&request.who, Reviewer::Team(name) if name.eq_ignore_ascii_case(team))
            })),
            Self::ReviewedByMe => Tri::of(item.involvement.reviewed || item.my_review.is_some()),
            Self::InQueue => Tri::Yes,
            Self::Author(who) => Tri::of(match who {
                UserRef::Me => item.author.login.eq_ignore_ascii_case(viewer),
                UserRef::Login(login) => item.author.login.eq_ignore_ascii_case(login),
                UserRef::App(name) => {
                    item.author.is_bot && item.author.login.eq_ignore_ascii_case(name)
                }
            }),
            Self::Assignee(who) => {
                let login = match who {
                    UserRef::Me => viewer,
                    UserRef::Login(login) => login.as_str(),
                    UserRef::App(name) => name.as_str(),
                };
                Tri::of(
                    item.assignees
                        .iter()
                        .any(|assignee| assignee.eq_ignore_ascii_case(login)),
                )
            }
            Self::Repo(path) => Tri::of(item.key.repo_path.eq_ignore_ascii_case(path)),
            Self::Org(owner) => {
                let prefix = format!("{owner}/");
                Tri::of(
                    item.key
                        .repo_path
                        .get(..prefix.len())
                        .is_some_and(|start| start.eq_ignore_ascii_case(&prefix)),
                )
            }
            Self::Label(name) => Tri::of(
                item.labels
                    .iter()
                    .any(|label| label.eq_ignore_ascii_case(name)),
            ),
            Self::Base(branch) => Tri::of(item.base_ref == *branch),
            Self::Draft(draft) => Tri::of(item.is_draft == *draft),
            Self::Bot => Tri::of(item.author.is_bot),
            Self::Snoozed => Tri::of(snoozed),
            Self::ThreadsResolved(resolved) => match item.threads {
                Known::Unknown => Tri::Unknown,
                Known::Known(ThreadCount { unresolved, .. }) => {
                    Tri::of(if *resolved {
                        unresolved == 0
                    } else {
                        unresolved > 0
                    })
                }
            },
            Self::ReReview(yes) => {
                let answer = re_review(item, viewer);
                if *yes { answer } else { answer.not() }
            }
            Self::Ci(rollup) => match item.ci {
                Known::Unknown => Tri::Unknown,
                Known::Known(ci) => Tri::of(ci == *rollup),
            },
            Self::Size(range) => item.size.map_or(Tri::Unknown, |size| {
                Tri::of(range.contains(u64::from(size.additions) + u64::from(size.deletions)))
            }),
            Self::Files(range) => item.size.map_or(Tri::Unknown, |size| {
                Tri::of(range.contains(u64::from(size.changed_files)))
            }),
            Self::Why(why) => {
                let involvement = viewer_involvement(item, viewer);
                Tri::of(match why {
                    Why::Me => involvement.directly_requested,
                    Why::Team => involvement.team_requested,
                    Why::CodeOwner => involvement.code_owner,
                })
            }
            Self::Local(kind) => match (kind, &row.local) {
                (LocalKind::Changed, _) => changed_since_opened(row).map_or(Tri::Unknown, Tri::of),
                (_, Known::Unknown) => Tri::Unknown,
                (LocalKind::Cloned, Known::Known(local)) => Tri::of(local.clone.is_some()),
                (LocalKind::Started, Known::Known(local)) => Tri::of(
                    local.reviewed_files > 0 || local.flagged_files > 0 || local.open_comments > 0,
                ),
                (LocalKind::Drafts, Known::Known(local)) => {
                    Tri::of(local.unpublished_comments > 0)
                }
            },
        }
    }
}

impl Term {
    fn evaluate(&self, row: &QueueRow, viewer: &str, snoozed: bool) -> Tri {
        let value = self.filter.evaluate(row, viewer, snoozed);
        if self.negated { value.not() } else { value }
    }
}

impl ViewQuery {
    pub fn parse(text: &str) -> std::result::Result<Self, QueryError> {
        let mut parser = Parser {
            text,
            bytes: text.as_bytes(),
            pos: 0,
        };
        parser.run()
    }

    /// Whether the row belongs in the view, given who is looking, for a row that is not
    /// snoozed.
    pub fn matches(&self, row: &QueueRow, viewer: &str) -> Tri {
        self.matches_with(row, viewer, false)
    }

    /// Whether the row belongs in the view, given who is looking and whether the row is
    /// snoozed (`is:snoozed`). Whether a snoozed row is shown at all is
    /// [`Self::shows_snoozed`]'s answer, not this one's.
    pub fn matches_with(&self, row: &QueueRow, viewer: &str, snoozed: bool) -> Tri {
        let mut answer = Tri::Yes;
        for term in &self.terms {
            match term.evaluate(row, viewer, snoozed) {
                Tri::No => return Tri::No,
                Tri::Unknown => answer = Tri::Unknown,
                Tri::Yes => {}
            }
        }
        answer
    }

    /// What the planner fetches for this view.
    pub fn source(&self) -> std::result::Result<Source, QueryError> {
        let involvement = self.terms.iter().any(|term| {
            !term.negated
                && matches!(
                    term.filter,
                    Filter::InQueue
                        | Filter::ReviewRequestedMe
                        | Filter::UserReviewRequestedMe
                        | Filter::ReviewedByMe
                        | Filter::ReReview(true)
                )
        });
        if involvement {
            return Ok(Source::Involvement);
        }

        let terms: Vec<HostTerm> = self
            .terms
            .iter()
            .filter_map(|term| {
                term.filter.host_kind().map(|kind| HostTerm {
                    negated: term.negated,
                    kind,
                })
            })
            .collect();
        if !terms.iter().any(|term| !term.negated) {
            if self.shows_snoozed() {
                return Ok(Source::Held);
            }
            return Err(QueryError::new(
                0,
                self.text.len(),
                "Say which pull requests to list, for example with author:, repo:, org: or \
                 review-requested:@me.",
            ));
        }
        Ok(Source::Search(HostSearch { terms }))
    }

    /// Whether the query asks for snoozed pull requests (`is:snoozed`, not negated). Every
    /// other query leaves them out.
    pub fn shows_snoozed(&self) -> bool {
        self.terms
            .iter()
            .any(|term| !term.negated && term.filter == Filter::Snoozed)
    }

    /// The sort key and whether it descends.
    pub fn sort(&self) -> (SortKey, bool) {
        self.sort
    }

    /// The order the text asks for with a `sort:` term, or `None` when it names none.
    pub fn named_sort(&self) -> Option<(SortKey, bool)> {
        self.sort_named.then_some(self.sort)
    }

    /// The text the query was parsed from. A custom-search view's listing is kept under it.
    pub fn text(&self) -> &str {
        &self.text
    }
}

fn bare_matches(item: &QueueItem, text: &str) -> bool {
    let needle = text.to_lowercase();
    item.title.to_lowercase().contains(&needle)
        || item.key.repo_path.to_lowercase().contains(&needle)
        || item.author.login.to_lowercase().contains(&needle)
        || format!("#{}", item.key.number).contains(&needle)
}

fn re_review(item: &QueueItem, viewer: &str) -> Tri {
    let Some(review) = &item.my_review else {
        return Tri::No;
    };
    if item.author.login.eq_ignore_ascii_case(viewer) {
        return Tri::No;
    }
    match &review.commit_oid {
        Some(oid) => Tri::of(*oid != item.head_oid),
        None => Tri::Unknown,
    }
}

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn run(&mut self) -> std::result::Result<ViewQuery, QueryError> {
        let mut terms = Vec::new();
        let mut sort = (SortKey::Updated, true);
        let mut sort_named = false;
        loop {
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
            if self.pos >= self.bytes.len() {
                break;
            }
            match self.term()? {
                ParsedTerm::Filter(term) => terms.push(term),
                ParsedTerm::Sort(chosen) => {
                    sort = chosen;
                    sort_named = true;
                }
            }
        }
        Ok(ViewQuery {
            text: self.text.to_string(),
            terms,
            sort,
            sort_named,
        })
    }

    fn term(&mut self) -> std::result::Result<ParsedTerm, QueryError> {
        let start = self.pos;
        let mut negated = false;
        if self.bytes[self.pos] == b'-' {
            negated = true;
            self.pos += 1;
        }
        if self.pos >= self.bytes.len() || self.bytes[self.pos].is_ascii_whitespace() {
            return Err(QueryError::new(
                start,
                self.pos,
                "A filter cannot be empty.",
            ));
        }

        let content_start = self.pos;
        let mut in_quote = false;
        let mut quote_start = None;
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'"' => {
                    if in_quote {
                        in_quote = false;
                    } else {
                        in_quote = true;
                        quote_start = Some(self.pos);
                    }
                    self.pos += 1;
                }
                byte if byte.is_ascii_whitespace() && !in_quote => break,
                _ => self.pos += 1,
            }
        }
        if in_quote {
            return Err(QueryError::new(
                quote_start.unwrap_or(content_start),
                self.text.len(),
                "A quoted value is not closed.",
            ));
        }
        let end = self.pos;
        let raw = &self.text[content_start..end];

        let Some(colon) = qualifier_colon(raw) else {
            let value = unquote(raw);
            if value.is_empty() {
                return Err(QueryError::new(start, end, "A filter cannot be empty."));
            }
            return Ok(ParsedTerm::Filter(Term {
                filter: Filter::Bare(value.to_string()),
                negated,
            }));
        };

        let qualifier = raw[..colon].to_ascii_lowercase();
        let value = unquote(&raw[colon + 1..]);
        let span = start..end;

        if qualifier == "sort" {
            if negated {
                return Err(QueryError::new(
                    span.start,
                    span.end,
                    "\"sort:\" cannot be negated.",
                ));
            }
            return Ok(ParsedTerm::Sort(parse_sort(value, span)?));
        }

        let filter = parse_filter(&qualifier, value, span)?;
        Ok(ParsedTerm::Filter(Term { filter, negated }))
    }
}

enum ParsedTerm {
    Filter(Term),
    Sort((SortKey, bool)),
}

fn qualifier_colon(raw: &str) -> Option<usize> {
    let mut in_quote = false;
    for (index, byte) in raw.bytes().enumerate() {
        match byte {
            b'"' => in_quote = !in_quote,
            b':' if !in_quote => return Some(index),
            _ => {}
        }
    }
    None
}

fn unquote(raw: &str) -> &str {
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        &raw[1..raw.len() - 1]
    } else {
        raw
    }
}

fn parse_sort(
    value: &str,
    span: std::ops::Range<usize>,
) -> std::result::Result<(SortKey, bool), QueryError> {
    let lower = value.to_ascii_lowercase();
    let (name, descending) = if lower.ends_with("-asc") {
        (&value[..value.len() - 4], false)
    } else if lower.ends_with("-desc") {
        (&value[..value.len() - 5], true)
    } else {
        (value, true)
    };
    let key = match name.to_ascii_lowercase().as_str() {
        "updated" => SortKey::Updated,
        "created" => SortKey::Created,
        "size" => SortKey::Size,
        "repo" => SortKey::Repo,
        _ => {
            return Err(QueryError::new(
                span.start,
                span.end,
                format!(
                    "\"{}\" is not a sort. The keys are updated, created, size and repo.",
                    echo(value)
                ),
            ));
        }
    };
    Ok((key, descending))
}

/// A value echoed in an error sentence: one short line, never the whole of a long token.
const MAX_ERROR_ECHO_CHARS: usize = 60;

fn echo(text: &str) -> String {
    clipped_line(text, MAX_ERROR_ECHO_CHARS)
}

fn parse_filter(
    qualifier: &str,
    value: &str,
    span: std::ops::Range<usize>,
) -> std::result::Result<Filter, QueryError> {
    let error = |message: String| QueryError::new(span.start, span.end, message);
    let unknown_value = |values: &str| {
        error(format!(
            "\"{}\" is not a value for {}:. The values are {values}.",
            echo(value),
            echo(qualifier)
        ))
    };

    Ok(match qualifier {
        "review-requested" => {
            require_me(qualifier, value, &span)?;
            Filter::ReviewRequestedMe
        }
        "user-review-requested" => {
            require_me(qualifier, value, &span)?;
            Filter::UserReviewRequestedMe
        }
        "team-review-requested" => {
            if value
                .split_once('/')
                .is_none_or(|(org, team)| org.is_empty() || team.is_empty())
            {
                return Err(error(format!(
                    "\"{qualifier}:\" takes a team written as org/team."
                )));
            }
            Filter::TeamReviewRequested(value.to_string())
        }
        "reviewed-by" => {
            require_me(qualifier, value, &span)?;
            Filter::ReviewedByMe
        }
        "in" => {
            if !value.eq_ignore_ascii_case("queue") {
                return Err(error(format!(
                    "\"{}\" is not a value for in:. The only value is queue.",
                    echo(value)
                )));
            }
            Filter::InQueue
        }
        "author" => Filter::Author(user_ref(qualifier, value, &span)?),
        "assignee" => {
            let who = user_ref(qualifier, value, &span)?;
            if matches!(who, UserRef::App(_)) {
                return Err(error(format!(
                    "\"{}\" is not a value for assignee:. Use a login or @me.",
                    echo(value)
                )));
            }
            Filter::Assignee(who)
        }
        "repo" => {
            if value
                .split_once('/')
                .is_none_or(|(owner, repo)| owner.is_empty() || repo.is_empty())
            {
                return Err(error(format!(
                    "\"{}\" is not a repository; write it as owner/name.",
                    echo(value)
                )));
            }
            Filter::Repo(value.to_string())
        }
        "org" => non_empty(qualifier, value, &span, Filter::Org)?,
        "label" => non_empty(qualifier, value, &span, Filter::Label)?,
        "base" => non_empty(qualifier, value, &span, Filter::Base)?,
        "is" => match value.to_ascii_lowercase().as_str() {
            "draft" => Filter::Draft(true),
            "ready" => Filter::Draft(false),
            "bot" => Filter::Bot,
            "snoozed" => Filter::Snoozed,
            _ => return Err(unknown_value("draft, ready, bot and snoozed")),
        },
        "threads" => match value.to_ascii_lowercase().as_str() {
            "resolved" => Filter::ThreadsResolved(true),
            "unresolved" => Filter::ThreadsResolved(false),
            _ => return Err(unknown_value("resolved and unresolved")),
        },
        "re-review" => match value.to_ascii_lowercase().as_str() {
            "yes" => Filter::ReReview(true),
            "no" => Filter::ReReview(false),
            _ => return Err(unknown_value("yes and no")),
        },
        "ci" => Filter::Ci(match value.to_ascii_lowercase().as_str() {
            "passing" => CiRollup::Passing,
            "failing" => CiRollup::Failing,
            "pending" => CiRollup::Pending,
            "none" => CiRollup::None,
            _ => return Err(unknown_value("passing, failing, pending and none")),
        }),
        "size" => Filter::Size(number_range(qualifier, value, &span)?),
        "files" => Filter::Files(number_range(qualifier, value, &span)?),
        "why" => Filter::Why(match value.to_ascii_lowercase().as_str() {
            "me" => Why::Me,
            "team" => Why::Team,
            "codeowner" => Why::CodeOwner,
            _ => return Err(unknown_value("me, team and codeowner")),
        }),
        "local" => Filter::Local(match value.to_ascii_lowercase().as_str() {
            "cloned" => LocalKind::Cloned,
            "started" => LocalKind::Started,
            "drafts" => LocalKind::Drafts,
            "changed" => LocalKind::Changed,
            _ => return Err(unknown_value("cloned, started, drafts and changed")),
        }),
        _ => {
            return Err(error(format!(
                "\"{}:\" is not a filter GlintDiff knows.",
                echo(qualifier)
            )));
        }
    })
}

fn non_empty(
    qualifier: &str,
    value: &str,
    span: &std::ops::Range<usize>,
    build: impl FnOnce(String) -> Filter,
) -> std::result::Result<Filter, QueryError> {
    if value.is_empty() {
        return Err(QueryError::new(
            span.start,
            span.end,
            format!("\"{}:\" needs a value.", echo(qualifier)),
        ));
    }
    Ok(build(value.to_string()))
}

fn require_me(
    qualifier: &str,
    value: &str,
    span: &std::ops::Range<usize>,
) -> std::result::Result<(), QueryError> {
    if value.eq_ignore_ascii_case("@me") {
        return Ok(());
    }
    Err(QueryError::new(
        span.start,
        span.end,
        format!(
            "\"{}:\" accepts only @me, not \"{}\".",
            echo(qualifier),
            echo(value)
        ),
    ))
}

fn user_ref(
    qualifier: &str,
    value: &str,
    span: &std::ops::Range<usize>,
) -> std::result::Result<UserRef, QueryError> {
    if value.eq_ignore_ascii_case("@me") {
        return Ok(UserRef::Me);
    }
    if let Some(name) = value.strip_prefix("app/") {
        if name.is_empty() {
            return Err(QueryError::new(
                span.start,
                span.end,
                format!("\"{}:\" needs an app name after app/.", echo(qualifier)),
            ));
        }
        return Ok(UserRef::App(name.to_string()));
    }
    if let Some(login) = value.strip_prefix('@') {
        if login.is_empty() {
            return Err(QueryError::new(
                span.start,
                span.end,
                format!("\"{}:\" needs a login or @me.", echo(qualifier)),
            ));
        }
        return Ok(UserRef::Login(login.to_string()));
    }
    if value.is_empty() {
        return Err(QueryError::new(
            span.start,
            span.end,
            format!("\"{}:\" needs a login or @me.", echo(qualifier)),
        ));
    }
    Ok(UserRef::Login(value.to_string()))
}

fn number_range(
    qualifier: &str,
    value: &str,
    span: &std::ops::Range<usize>,
) -> std::result::Result<NumberRange, QueryError> {
    let number = |text: &str| {
        if text.starts_with('+') || text.starts_with('-') {
            return Err(QueryError::new(
                span.start,
                span.end,
                format!(
                    "\"{}:\" needs a number, not \"{}\".",
                    echo(qualifier),
                    echo(text)
                ),
            ));
        }
        text.parse::<u64>().map_err(|_| {
            QueryError::new(
                span.start,
                span.end,
                format!(
                    "\"{}:\" needs a number, not \"{}\".",
                    echo(qualifier),
                    echo(text)
                ),
            )
        })
    };
    if let Some(rest) = value.strip_prefix('<') {
        return Ok(NumberRange::Less(number(rest)?));
    }
    if let Some(rest) = value.strip_prefix('>') {
        return Ok(NumberRange::Greater(number(rest)?));
    }
    if let Some((low, high)) = value.split_once("..") {
        let low = number(low)?;
        let high = number(high)?;
        if low > high {
            return Err(QueryError::new(
                span.start,
                span.end,
                format!(
                    "\"{}:\" needs a range whose first number is not larger than its second, \
                     not \"{}\".",
                    echo(qualifier),
                    echo(value)
                ),
            ));
        }
        return Ok(NumberRange::Between(low, high));
    }
    Err(QueryError::new(
        span.start,
        span.end,
        format!(
            "\"{}:\" needs a range written <N, >N or N..M, not \"{}\".",
            echo(qualifier),
            echo(value)
        ),
    ))
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::*;
    use crate::providers::ReviewState;
    use crate::review_queue::{
        DiffSize, Involvement, MyReview, QueueAuthor, QueueItemKey, RequestedReviewer,
    };

    const VIEWER: &str = "acme-reviewer";

    fn base_item() -> QueueItem {
        let at = Utc.with_ymd_and_hms(2026, 12, 8, 9, 30, 0).unwrap();
        QueueItem {
            key: QueueItemKey {
                host: "github.com".to_string(),
                repo_path: "acme/app".to_string(),
                number: 412,
            },
            node_id: "PR_node".to_string(),
            url: "https://github.com/acme/app/pull/412".to_string(),
            title: "Fix token refresh race".to_string(),
            author: QueueAuthor {
                login: "maria".to_string(),
                is_bot: false,
            },
            is_draft: false,
            created_at: at,
            updated_at: at,
            base_ref: "main".to_string(),
            head_oid: "abc123".to_string(),
            labels: vec!["needs review".to_string(), "backend".to_string()],
            assignees: vec!["acme-reviewer".to_string()],
            size: Some(DiffSize {
                additions: 182,
                deletions: 40,
                changed_files: 6,
            }),
            review_decision: None,
            requested: vec![
                RequestedReviewer {
                    who: Reviewer::User("acme-reviewer".to_string()),
                    code_owner: true,
                },
                RequestedReviewer {
                    who: Reviewer::Team("acme/platform".to_string()),
                    code_owner: false,
                },
            ],
            involvement: Involvement {
                review_requested: true,
                reviewed: true,
            },
            my_review: Some(MyReview {
                state: ReviewState::Commented,
                submitted_at: at,
                commit_oid: Some("def456".to_string()),
            }),
            threads: Known::Known(ThreadCount {
                unresolved: 2,
                total: 4,
            }),
            ci: Known::Known(CiRollup::Passing),
        }
    }

    fn base_row() -> QueueRow {
        QueueRow {
            item: base_item(),
            local: Known::Known(crate::review_queue::LocalFacts {
                clone: Some(std::path::PathBuf::from("/repos/app")),
                remote: Some("origin".to_string()),
                repository: None,
                reviewed_files: 3,
                flagged_files: 0,
                open_comments: 1,
                unpublished_comments: 2,
                last_opened_head: Some("abc123".to_string()),
            }),
        }
    }

    fn filters(text: &str) -> Vec<(Filter, bool)> {
        let query = ViewQuery::parse(text).unwrap();
        query
            .terms
            .iter()
            .map(|term| (term.filter.clone(), term.negated))
            .collect()
    }

    fn one(text: &str) -> (Filter, bool) {
        let mut all = filters(text);
        assert_eq!(all.len(), 1, "{text}");
        all.remove(0)
    }

    #[test]
    fn parse_table_covers_every_qualifier() {
        assert_eq!(
            one("review-requested:@me"),
            (Filter::ReviewRequestedMe, false)
        );
        assert_eq!(
            one("user-review-requested:@me"),
            (Filter::UserReviewRequestedMe, false)
        );
        assert_eq!(
            one("team-review-requested:acme/platform"),
            (
                Filter::TeamReviewRequested("acme/platform".to_string()),
                false
            )
        );
        assert_eq!(one("reviewed-by:@me"), (Filter::ReviewedByMe, false));
        assert_eq!(one("in:queue"), (Filter::InQueue, false));
        assert_eq!(
            one("author:maria"),
            (Filter::Author(UserRef::Login("maria".to_string())), false)
        );
        assert_eq!(
            one("author:@maria"),
            (Filter::Author(UserRef::Login("maria".to_string())), false)
        );
        assert_eq!(one("author:@me"), (Filter::Author(UserRef::Me), false));
        assert_eq!(
            one("author:app/dependabot"),
            (
                Filter::Author(UserRef::App("dependabot".to_string())),
                false
            )
        );
        assert_eq!(
            one("assignee:maria"),
            (Filter::Assignee(UserRef::Login("maria".to_string())), false)
        );
        assert_eq!(one("assignee:@me"), (Filter::Assignee(UserRef::Me), false));
        assert_eq!(
            one("repo:acme/app"),
            (Filter::Repo("acme/app".to_string()), false)
        );
        assert_eq!(one("org:acme"), (Filter::Org("acme".to_string()), false));
        assert_eq!(
            one("label:backend"),
            (Filter::Label("backend".to_string()), false)
        );
        assert_eq!(one("base:main"), (Filter::Base("main".to_string()), false));
        assert_eq!(one("is:draft"), (Filter::Draft(true), false));
        assert_eq!(one("is:ready"), (Filter::Draft(false), false));
        assert_eq!(one("is:bot"), (Filter::Bot, false));
        assert_eq!(
            one("threads:resolved"),
            (Filter::ThreadsResolved(true), false)
        );
        assert_eq!(
            one("threads:unresolved"),
            (Filter::ThreadsResolved(false), false)
        );
        assert_eq!(one("re-review:yes"), (Filter::ReReview(true), false));
        assert_eq!(one("re-review:no"), (Filter::ReReview(false), false));
        assert_eq!(one("ci:passing"), (Filter::Ci(CiRollup::Passing), false));
        assert_eq!(one("ci:failing"), (Filter::Ci(CiRollup::Failing), false));
        assert_eq!(one("ci:pending"), (Filter::Ci(CiRollup::Pending), false));
        assert_eq!(one("ci:none"), (Filter::Ci(CiRollup::None), false));
        assert_eq!(
            one("size:<200"),
            (Filter::Size(NumberRange::Less(200)), false)
        );
        assert_eq!(
            one("size:>200"),
            (Filter::Size(NumberRange::Greater(200)), false)
        );
        assert_eq!(
            one("size:10..20"),
            (Filter::Size(NumberRange::Between(10, 20)), false)
        );
        assert_eq!(
            one("files:<7"),
            (Filter::Files(NumberRange::Less(7)), false)
        );
        assert_eq!(
            one("files:>7"),
            (Filter::Files(NumberRange::Greater(7)), false)
        );
        assert_eq!(
            one("files:2..9"),
            (Filter::Files(NumberRange::Between(2, 9)), false)
        );
        assert_eq!(one("why:me"), (Filter::Why(Why::Me), false));
        assert_eq!(one("why:team"), (Filter::Why(Why::Team), false));
        assert_eq!(one("why:codeowner"), (Filter::Why(Why::CodeOwner), false));
        assert_eq!(
            one("local:cloned"),
            (Filter::Local(LocalKind::Cloned), false)
        );
        assert_eq!(
            one("local:started"),
            (Filter::Local(LocalKind::Started), false)
        );
        assert_eq!(
            one("local:drafts"),
            (Filter::Local(LocalKind::Drafts), false)
        );
    }

    #[test]
    fn parse_table_covers_negation_quotes_and_bare_words() {
        assert_eq!(
            one("-label:backend"),
            (Filter::Label("backend".to_string()), true)
        );
        assert_eq!(
            one("label:\"needs review\""),
            (Filter::Label("needs review".to_string()), false)
        );
        assert_eq!(
            one("-\"needs review\""),
            (Filter::Bare("needs review".to_string()), true)
        );
        assert_eq!(one("token"), (Filter::Bare("token".to_string()), false));
        assert_eq!(
            one("\"token refresh\""),
            (Filter::Bare("token refresh".to_string()), false)
        );
        assert_eq!(
            filters("author:maria -label:wip is:ready"),
            vec![
                (Filter::Author(UserRef::Login("maria".to_string())), false),
                (Filter::Label("wip".to_string()), true),
                (Filter::Draft(false), false),
            ]
        );
        // An empty query parses; the planner is what refuses it.
        let empty = ViewQuery::parse("   ").unwrap();
        assert!(empty.terms.is_empty());
    }

    #[test]
    fn parse_table_covers_sorting() {
        let default = ViewQuery::parse("").unwrap();
        assert_eq!(default.sort(), (SortKey::Updated, true));
        assert_eq!(
            ViewQuery::parse("sort:created").unwrap().named_sort(),
            Some((SortKey::Created, true))
        );
        assert_eq!(default.named_sort(), None);
        assert_eq!(
            ViewQuery::parse("sort:size-asc").unwrap().sort(),
            (SortKey::Size, false)
        );
        assert_eq!(
            ViewQuery::parse("sort:repo-desc").unwrap().sort(),
            (SortKey::Repo, true)
        );
        assert_eq!(
            ViewQuery::parse("sort:updated-ASC").unwrap().sort(),
            (SortKey::Updated, false)
        );
        assert_eq!(
            ViewQuery::parse("sort:repo sort:updated-asc")
                .unwrap()
                .sort(),
            (SortKey::Updated, false)
        );
        // A sort term is ordering only and never filters.
        let query = ViewQuery::parse("author:maria sort:repo").unwrap();
        assert_eq!(query.matches(&base_row(), VIEWER), Tri::Yes);
    }

    #[test]
    fn unknown_qualifier_reports_the_term() {
        let error = ViewQuery::parse("milestone:done").unwrap_err();
        assert_eq!(
            error,
            QueryError {
                start: 0,
                end: 14,
                message: "\"milestone:\" is not a filter GlintDiff knows.".to_string(),
            }
        );
    }

    #[test]
    fn unknown_value_reports_the_term() {
        let error = ViewQuery::parse("is:merged").unwrap_err();
        assert_eq!(
            error,
            QueryError {
                start: 0,
                end: 9,
                message: "\"merged\" is not a value for is:. The values are draft, ready, bot and snoozed."
                    .to_string(),
            }
        );
    }

    #[test]
    fn malformed_number_reports_the_term() {
        let error = ViewQuery::parse("size:<abc").unwrap_err();
        assert_eq!(
            error,
            QueryError {
                start: 0,
                end: 9,
                message: "\"size:\" needs a number, not \"abc\".".to_string(),
            }
        );
    }

    #[test]
    fn a_signed_number_is_not_a_number() {
        let error = ViewQuery::parse("size:<+5").unwrap_err();
        assert_eq!(
            error,
            QueryError {
                start: 0,
                end: 8,
                message: "\"size:\" needs a number, not \"+5\".".to_string(),
            }
        );
    }

    #[test]
    fn unterminated_quote_reports_its_span() {
        let text = "label:\"needs review";
        let error = ViewQuery::parse(text).unwrap_err();
        assert_eq!(error.start, 6);
        assert_eq!(error.end, text.len());
        assert_eq!(error.message, "A quoted value is not closed.");
    }

    #[test]
    fn a_me_only_qualifier_says_so() {
        let error = ViewQuery::parse("review-requested:maria").unwrap_err();
        assert_eq!(
            error.message,
            "\"review-requested:\" accepts only @me, not \"maria\"."
        );
    }

    #[test]
    fn every_error_reports_its_span_and_sentence_after_multibyte_text() {
        // The prefix is five characters (six bytes), so every span is neither at zero nor at
        // a character boundary a caller could get by counting characters.
        let prefix = "café ";
        let cases = [
            ("-", "A filter cannot be empty."),
            ("\"\"", "A filter cannot be empty."),
            ("author:", "\"author:\" needs a login or @me."),
            ("label:", "\"label:\" needs a value."),
            (
                "size:10..5",
                "\"size:\" needs a range whose first number is not larger than its second, not \"10..5\".",
            ),
            (
                "files:abc",
                "\"files:\" needs a range written <N, >N or N..M, not \"abc\".",
            ),
            ("-sort:repo", "\"sort:\" cannot be negated."),
            (
                "sort:stars",
                "\"stars\" is not a sort. The keys are updated, created, size and repo.",
            ),
            (
                "team-review-requested:platform",
                "\"team-review-requested:\" takes a team written as org/team.",
            ),
            (
                "repo:acme",
                "\"acme\" is not a repository; write it as owner/name.",
            ),
            ("author:app/", "\"author:\" needs an app name after app/."),
            (
                "reviewed-by:me",
                "\"reviewed-by:\" accepts only @me, not \"me\".",
            ),
            (
                "ci:green",
                "\"green\" is not a value for ci:. The values are passing, failing, pending and none.",
            ),
            (
                "in:reviewed",
                "\"reviewed\" is not a value for in:. The only value is queue.",
            ),
            ("size:<x", "\"size:\" needs a number, not \"x\"."),
            ("size:<+5", "\"size:\" needs a number, not \"+5\"."),
            (
                "assignee:app/x",
                "\"app/x\" is not a value for assignee:. Use a login or @me.",
            ),
            (
                "milestone:done",
                "\"milestone:\" is not a filter GlintDiff knows.",
            ),
        ];
        for (term, message) in cases {
            let text = format!("{prefix}{term}");
            let error = ViewQuery::parse(&text).unwrap_err();
            assert_eq!(error.start, prefix.len(), "{term}");
            assert_eq!(error.end, prefix.len() + term.len(), "{term}");
            assert_eq!(error.message, message, "{term}");
        }

        let quote = "label:\"needs review";
        let text = format!("{prefix}{quote}");
        let error = ViewQuery::parse(&text).unwrap_err();
        assert_eq!(error.start, prefix.len() + "label:".len());
        assert_eq!(error.end, text.len());
        assert_eq!(error.message, "A quoted value is not closed.");
    }

    #[test]
    fn a_long_value_in_an_error_is_cut_to_one_short_line() {
        let value = format!("a\n{}", "a".repeat(300));
        let error = ViewQuery::parse(&format!("is:\"{value}\"")).unwrap_err();
        assert!(error.message.chars().count() < 160, "{}", error.message);
        assert!(!error.message.contains('\n'), "{}", error.message);
        assert!(error.message.contains('…'), "{}", error.message);
    }

    #[test]
    fn matches_reads_every_known_fact() {
        let row = base_row();
        for text in [
            "in:queue",
            "review-requested:@me",
            "user-review-requested:@me",
            "team-review-requested:acme/platform",
            "reviewed-by:@me",
            "author:maria",
            "assignee:@me",
            "repo:acme/app",
            "org:acme",
            "label:\"NEEDS REVIEW\"",
            "base:main",
            "is:ready",
            "-is:draft",
            "threads:unresolved",
            "re-review:yes",
            "ci:passing",
            "size:<500",
            "size:100..300",
            "files:6..6",
            "why:me",
            "why:codeowner",
            "local:cloned",
            "local:started",
            "local:drafts",
            "token",
            "#412",
            "acme",
            "MarIA",
        ] {
            assert_eq!(
                ViewQuery::parse(text).unwrap().matches(&row, VIEWER),
                Tri::Yes,
                "{text}"
            );
        }

        for text in [
            "-in:queue",
            "author:alice",
            "author:@me",
            "author:app/maria",
            "assignee:maria",
            "repo:other/app",
            "org:other",
            "label:frontend",
            "base:release",
            "is:draft",
            "is:bot",
            "threads:resolved",
            "re-review:no",
            "ci:failing",
            "size:>500",
            "files:1..5",
            "why:team",
            "-token",
        ] {
            assert_eq!(
                ViewQuery::parse(text).unwrap().matches(&row, VIEWER),
                Tri::No,
                "{text}"
            );
        }
    }

    #[test]
    fn bot_and_app_author_terms_are_evaluated() {
        let mut row = base_row();
        assert_eq!(
            ViewQuery::parse("is:bot").unwrap().matches(&row, VIEWER),
            Tri::No
        );
        assert_eq!(
            ViewQuery::parse("author:app/maria")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::No
        );

        row.item.author = QueueAuthor {
            login: "dependabot".to_string(),
            is_bot: true,
        };
        assert_eq!(
            ViewQuery::parse("is:bot").unwrap().matches(&row, VIEWER),
            Tri::Yes
        );
        assert_eq!(
            ViewQuery::parse("author:app/dependabot")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::Yes
        );
        assert_eq!(
            ViewQuery::parse("author:@me")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::No
        );

        row.item.author.login = VIEWER.to_string();
        assert_eq!(
            ViewQuery::parse("author:@me")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::Yes
        );
    }

    #[test]
    fn local_terms_have_no_cases() {
        let mut row = base_row();
        row.local = Known::Known(crate::review_queue::LocalFacts {
            clone: None,
            remote: None,
            repository: None,
            reviewed_files: 0,
            flagged_files: 0,
            open_comments: 0,
            unpublished_comments: 0,
            last_opened_head: None,
        });
        assert_eq!(
            ViewQuery::parse("local:cloned")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::No
        );
        assert_eq!(
            ViewQuery::parse("local:started")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::No
        );
        assert_eq!(
            ViewQuery::parse("local:drafts")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::No
        );
    }

    #[test]
    fn why_terms_count_only_the_viewers_own_requests() {
        let mut row = base_row();
        // A team request on a row that is not requested of the viewer is not theirs.
        row.item.requested = vec![RequestedReviewer {
            who: Reviewer::Team("acme/platform".to_string()),
            code_owner: false,
        }];
        row.item.involvement.review_requested = false;
        assert_eq!(
            ViewQuery::parse("why:team").unwrap().matches(&row, VIEWER),
            Tri::No
        );
        assert_eq!(
            ViewQuery::parse("why:codeowner")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::No
        );

        // Another person's code-owner request is not the viewer's either.
        row.item.requested = vec![RequestedReviewer {
            who: Reviewer::User("alice".to_string()),
            code_owner: true,
        }];
        assert_eq!(
            ViewQuery::parse("why:codeowner")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::No
        );

        // The viewer's own direct request carries its code-owner flag.
        row.item.requested = vec![RequestedReviewer {
            who: Reviewer::User(VIEWER.to_string()),
            code_owner: true,
        }];
        row.item.involvement.review_requested = true;
        assert_eq!(
            ViewQuery::parse("why:me").unwrap().matches(&row, VIEWER),
            Tri::Yes
        );
        assert_eq!(
            ViewQuery::parse("why:codeowner")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::Yes
        );

        // A code-owner request on another user does not leak into the viewer's direct one.
        row.item.requested = vec![
            RequestedReviewer {
                who: Reviewer::User(VIEWER.to_string()),
                code_owner: false,
            },
            RequestedReviewer {
                who: Reviewer::User("alice".to_string()),
                code_owner: true,
            },
        ];
        assert_eq!(
            ViewQuery::parse("why:codeowner")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::No
        );
    }

    #[test]
    fn why_codeowner_is_yes_through_a_team_request() {
        let mut row = base_row();
        row.item.requested = vec![RequestedReviewer {
            who: Reviewer::Team("acme/platform".to_string()),
            code_owner: true,
        }];
        assert_eq!(
            ViewQuery::parse("why:team").unwrap().matches(&row, VIEWER),
            Tri::Yes
        );
        assert_eq!(
            ViewQuery::parse("why:codeowner")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::Yes
        );
    }

    #[test]
    fn why_team_is_a_request_that_is_not_direct() {
        let mut row = base_row();
        row.item.requested = vec![RequestedReviewer {
            who: Reviewer::Team("acme/platform".to_string()),
            code_owner: false,
        }];
        assert_eq!(
            ViewQuery::parse("why:team").unwrap().matches(&row, VIEWER),
            Tri::Yes
        );
        assert_eq!(
            ViewQuery::parse("why:me").unwrap().matches(&row, VIEWER),
            Tri::No
        );

        row.item.requested.push(RequestedReviewer {
            who: Reviewer::User(VIEWER.to_string()),
            code_owner: false,
        });
        assert_eq!(
            ViewQuery::parse("why:team").unwrap().matches(&row, VIEWER),
            Tri::No
        );
    }

    #[test]
    fn the_author_of_their_own_pull_request_is_never_re_review() {
        let mut row = base_row();
        row.item.author.login = VIEWER.to_string();
        assert_eq!(
            ViewQuery::parse("re-review:yes")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::No
        );
        assert_eq!(
            ViewQuery::parse("re-review:no")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::Yes
        );
    }

    #[test]
    fn each_unknown_fact_is_unknown_and_negation_keeps_it_unknown() {
        let mut row = base_row();
        row.item.threads = Known::Unknown;
        row.item.ci = Known::Unknown;
        row.item.size = None;
        row.item.my_review = Some(MyReview {
            state: ReviewState::Commented,
            submitted_at: Utc.with_ymd_and_hms(2026, 12, 8, 9, 30, 0).unwrap(),
            commit_oid: None,
        });
        row.local = Known::Unknown;

        for text in [
            "threads:resolved",
            "-threads:resolved",
            "threads:unresolved",
            "ci:passing",
            "-ci:none",
            "size:<500",
            "-files:2..9",
            "re-review:yes",
            "re-review:no",
            "local:cloned",
            "-local:drafts",
        ] {
            assert_eq!(
                ViewQuery::parse(text).unwrap().matches(&row, VIEWER),
                Tri::Unknown,
                "{text}"
            );
        }
    }

    #[test]
    fn and_rule_prefers_no_then_unknown() {
        let mut row = base_row();
        row.item.ci = Known::Unknown;
        // A known No beats an Unknown.
        assert_eq!(
            ViewQuery::parse("ci:passing threads:resolved")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::No
        );
        // An Unknown beats a Yes.
        assert_eq!(
            ViewQuery::parse("ci:passing review-requested:@me")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::Unknown
        );
        // All Yes stays Yes.
        assert_eq!(
            ViewQuery::parse("review-requested:@me threads:unresolved")
                .unwrap()
                .matches(&row, VIEWER),
            Tri::Yes
        );
    }

    #[test]
    fn the_planner_uses_the_involvement_set_for_its_qualifiers() {
        for text in [
            "in:queue",
            "review-requested:@me",
            "user-review-requested:@me",
            "reviewed-by:@me",
            "re-review:yes",
            "review-requested:@me author:maria",
        ] {
            assert_eq!(
                ViewQuery::parse(text).unwrap().source().unwrap(),
                Source::Involvement,
                "{text}"
            );
        }
        for text in [
            "-in:queue author:maria",
            "re-review:no author:maria",
            "author:@me",
        ] {
            assert!(
                matches!(
                    ViewQuery::parse(text).unwrap().source().unwrap(),
                    Source::Search(_)
                ),
                "{text}"
            );
        }
    }

    #[test]
    fn a_custom_search_carries_all_eleven_host_term_kinds() {
        let source = ViewQuery::parse(
            "author:alice assignee:bob repo:acme/app org:acme label:wip base:main is:draft \
             team-review-requested:acme/platform -review-requested:@me \
             -user-review-requested:@me -reviewed-by:@me sort:size-asc",
        )
        .unwrap()
        .source()
        .unwrap();
        let Source::Search(search) = source else {
            panic!("expected a search");
        };
        assert_eq!(
            search.terms,
            vec![
                HostTerm {
                    negated: false,
                    kind: HostTermKind::Author(UserRef::Login("alice".to_string())),
                },
                HostTerm {
                    negated: false,
                    kind: HostTermKind::Assignee(UserRef::Login("bob".to_string())),
                },
                HostTerm {
                    negated: false,
                    kind: HostTermKind::Repo("acme/app".to_string()),
                },
                HostTerm {
                    negated: false,
                    kind: HostTermKind::Org("acme".to_string()),
                },
                HostTerm {
                    negated: false,
                    kind: HostTermKind::Label("wip".to_string()),
                },
                HostTerm {
                    negated: false,
                    kind: HostTermKind::Base("main".to_string()),
                },
                HostTerm {
                    negated: false,
                    kind: HostTermKind::Draft(true),
                },
                HostTerm {
                    negated: false,
                    kind: HostTermKind::TeamReviewRequested("acme/platform".to_string()),
                },
                HostTerm {
                    negated: true,
                    kind: HostTermKind::ReviewRequestedMe,
                },
                HostTerm {
                    negated: true,
                    kind: HostTermKind::UserReviewRequestedMe,
                },
                HostTerm {
                    negated: true,
                    kind: HostTermKind::ReviewedByMe,
                },
            ]
        );
    }

    #[test]
    fn a_query_without_a_host_term_says_what_to_name() {
        let error = ViewQuery::parse("threads:resolved")
            .unwrap()
            .source()
            .unwrap_err();
        assert_eq!(
            error.message,
            "Say which pull requests to list, for example with author:, repo:, org: or \
             review-requested:@me."
        );
        // A negated host term alone is not enough either.
        let error = ViewQuery::parse("-author:alice")
            .unwrap()
            .source()
            .unwrap_err();
        assert_eq!(error.start, 0);
        assert_eq!(error.end, "-author:alice".len());
        assert!(error.message.starts_with("Say which pull requests to list"));
    }

    #[test]
    fn every_builtin_view_parses_and_has_a_source() {
        use crate::review_queue::builtin_views;

        let expected = [
            Source::Involvement,
            Source::Involvement,
            Source::Involvement,
            Source::Involvement,
            Source::Search(HostSearch {
                terms: vec![HostTerm {
                    negated: false,
                    kind: HostTermKind::Author(UserRef::Me),
                }],
            }),
            Source::Held,
        ];
        let views = builtin_views();
        assert_eq!(views.len(), expected.len());
        for (view, expected) in views.iter().zip(expected) {
            let query = ViewQuery::parse(&view.query)
                .unwrap_or_else(|error| panic!("{}: {error}", view.name));
            assert_eq!(query.source().unwrap(), expected, "{}", view.name);
        }
    }

    #[test]
    fn local_changed_compares_the_head_last_opened_here_with_the_hosts() {
        let changed = ViewQuery::parse("local:changed").unwrap();
        let unchanged = ViewQuery::parse("-local:changed").unwrap();
        let facts = |last_opened_head: Option<&str>| {
            Known::Known(crate::review_queue::LocalFacts {
                clone: Some(std::path::PathBuf::from("/repos/app")),
                remote: Some("origin".to_string()),
                repository: None,
                reviewed_files: 0,
                flagged_files: 0,
                open_comments: 0,
                unpublished_comments: 0,
                last_opened_head: last_opened_head.map(str::to_string),
            })
        };
        let mut row = base_row();

        // Opened here at the head the host lists: not changed.
        row.local = facts(Some(&row.item.head_oid.clone()));
        assert_eq!(changed.matches(&row, VIEWER), Tri::No);
        assert_eq!(unchanged.matches(&row, VIEWER), Tri::Yes);

        // Opened at an older head: changed since.
        row.local = facts(Some("0000000"));
        assert_eq!(changed.matches(&row, VIEWER), Tri::Yes);
        assert_eq!(unchanged.matches(&row, VIEWER), Tri::No);

        // No local session, a row not looked up, or a head the host did not say: unknown.
        for local in [facts(None), Known::Unknown] {
            row.local = local;
            assert_eq!(changed.matches(&row, VIEWER), Tri::Unknown);
            assert_eq!(unchanged.matches(&row, VIEWER), Tri::Unknown);
        }
        row.local = facts(Some("0000000"));
        row.item.head_oid.clear();
        assert_eq!(changed.matches(&row, VIEWER), Tri::Unknown);
    }

    #[test]
    fn is_snoozed_asks_whether_the_row_is_snoozed_and_lists_what_the_queue_holds() {
        let row = base_row();
        let snoozed = ViewQuery::parse("is:snoozed").unwrap();
        assert!(snoozed.shows_snoozed());
        assert_eq!(snoozed.matches_with(&row, VIEWER, true), Tri::Yes);
        assert_eq!(snoozed.matches_with(&row, VIEWER, false), Tri::No);
        // `matches` is for a row that is not snoozed.
        assert_eq!(snoozed.matches(&row, VIEWER), Tri::No);
        let not = ViewQuery::parse("-is:snoozed").unwrap();
        assert!(!not.shows_snoozed());
        assert_eq!(not.matches_with(&row, VIEWER, true), Tri::No);
        assert!(!ViewQuery::parse("in:queue").unwrap().shows_snoozed());

        // Alone it lists the rows the queue holds; with what lists, that listing.
        assert_eq!(snoozed.source().unwrap(), Source::Held);
        assert_eq!(
            ViewQuery::parse("is:snoozed ci:failing")
                .unwrap()
                .source()
                .unwrap(),
            Source::Held
        );
        assert_eq!(
            ViewQuery::parse("in:queue is:snoozed")
                .unwrap()
                .source()
                .unwrap(),
            Source::Involvement
        );
        assert!(matches!(
            ViewQuery::parse("author:@me is:snoozed")
                .unwrap()
                .source()
                .unwrap(),
            Source::Search(_)
        ));
        assert!(ViewQuery::parse("-is:snoozed").unwrap().source().is_err());
    }

    #[test]
    fn reviewed_by_me_matches_involvement_reviewed_even_when_my_review_is_none() {
        let query = ViewQuery::parse("reviewed-by:@me").unwrap();
        let mut row = base_row();
        row.item.my_review = None;
        row.item.involvement.reviewed = false;
        assert_eq!(query.matches(&row, VIEWER), Tri::No);

        // Pending draft review on GitHub maps `viewerLatestReview` to `None`, while the
        // `reviewed-by:@me` search still sets `involvement.reviewed = true`.
        row.item.involvement.reviewed = true;
        assert_eq!(query.matches(&row, VIEWER), Tri::Yes);
    }
}
